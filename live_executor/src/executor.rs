use crate::clock::WallClock;
#[cfg(feature = "iceoryx2")]
use callback::CallbackName;
use callback::executor::TimeSource;
use callback_graph::{
    BuiltGraph, GraphMetadata, ScheduledCallback, ThreadPoolConfig, ThreadPoolConfigList,
};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::pool_state::Scheduler;
use crate::{
    LiveExecutorError, LiveExecutorStartError, StopSignal, ThreadFailure, pool_worker::work,
};

/// Native live execution borrowing externally owned graph storage. `run_with`
/// owns the thread scope and joins all workers before returning or unwinding.
pub struct LiveExecutor<'graph_storage, T: TimeSource = WallClock> {
    nodes: Vec<ScheduledCallback<'graph_storage>>,
    metadata: GraphMetadata,
    scheduler: Arc<Scheduler>,
    #[cfg(feature = "iceoryx2")]
    events: Arc<std::sync::OnceLock<crate::stop_signal::EventRouter<'graph_storage>>>,
    clock: T,
}

impl<'graph_storage> LiveExecutor<'graph_storage, WallClock> {
    pub fn new(
        config: ThreadPoolConfig,
        graph: BuiltGraph<'graph_storage>,
    ) -> Result<Self, LiveExecutorStartError> {
        Self::new_multi_pool_with_time(ThreadPoolConfigList::from(config), graph, WallClock)
    }

    pub fn new_multi_pool(
        pools: ThreadPoolConfigList,
        graph: BuiltGraph<'graph_storage>,
    ) -> Result<Self, LiveExecutorStartError> {
        Self::new_multi_pool_with_time(pools, graph, WallClock)
    }
}

impl<'graph_storage, T: TimeSource> LiveExecutor<'graph_storage, T> {
    pub fn new_multi_pool_with_time(
        pools: ThreadPoolConfigList,
        graph: BuiltGraph<'graph_storage>,
        clock: T,
    ) -> Result<Self, LiveExecutorStartError> {
        if pools.is_empty() {
            return Err(LiveExecutorStartError {
                reason: "at least one executor pool is required".into(),
            });
        }
        graph
            .validate_runnable()
            .map_err(|error| LiveExecutorStartError {
                reason: error.to_string(),
            })?;
        let (nodes, metadata) = graph.into_parts();
        if let Some(node) = nodes
            .iter()
            .find(|node| !pools.contains(node.schedule.pool))
        {
            return Err(LiveExecutorStartError {
                reason: format!(
                    "callback '{}' refers to missing pool {}",
                    node.name, node.schedule.pool
                ),
            });
        }
        #[cfg(not(feature = "iceoryx2"))]
        if let Some(node) = nodes.iter().find(|node| node.callback.has_iox2_endpoints()) {
            return Err(LiveExecutorStartError {
                reason: format!(
                    "callback '{}' uses iceoryx2 endpoints but live_executor was built without the iceoryx2 feature",
                    node.name
                ),
            });
        }
        let schedules: Vec<_> = nodes.iter().map(|node| node.schedule.clone()).collect();
        let scheduler = Scheduler::new(&schedules, &pools);
        Ok(Self {
            nodes,
            metadata,
            scheduler,
            #[cfg(feature = "iceoryx2")]
            events: Arc::new(std::sync::OnceLock::new()),
            clock,
        })
    }

    pub fn stop_signal(&self) -> StopSignal<'graph_storage> {
        #[cfg(feature = "iceoryx2")]
        return StopSignal::new(self.scheduler.clone(), Arc::clone(&self.events));
        #[cfg(not(feature = "iceoryx2"))]
        return StopSignal::new(self.scheduler.clone());
    }

    /// Wait for an external stop request or a worker failure.
    pub fn run(self) -> Result<(), LiveExecutorError> {
        self.run_with(|stop| stop.wait())
    }

    /// Run the controller on the calling thread while scoped workers execute.
    /// Returning from the controller requests shutdown. Controllers blocking on
    /// external signals should also observe `stop.receiver()` for worker failures.
    /// A controller panic is resumed only after all threads have joined.
    pub fn run_with<R>(
        self,
        controller: impl FnOnce(&StopSignal<'graph_storage>) -> R,
    ) -> Result<R, LiveExecutorError> {
        self.run_checked(controller, |_| Ok(()))
    }

    fn run_checked<R>(
        self,
        controller: impl FnOnce(&StopSignal<'graph_storage>) -> R,
        mut before_spawn: impl FnMut(usize) -> std::io::Result<()>,
    ) -> Result<R, LiveExecutorError> {
        let Self {
            mut nodes,
            metadata,
            scheduler,
            #[cfg(feature = "iceoryx2")]
            events,
            clock,
        } = self;
        #[cfg(feature = "iceoryx2")]
        let stop = StopSignal::new(scheduler.clone(), Arc::clone(&events));
        #[cfg(not(feature = "iceoryx2"))]
        let stop = StopSignal::new(scheduler.clone());
        let _stop_on_exit = StopOnExit(stop.clone());
        let started = clock.now();
        let mut periodic = Vec::new();
        #[cfg(feature = "iceoryx2")]
        let mut registrations = Vec::new();
        #[cfg(feature = "iceoryx2")]
        let mut event_targets = std::collections::BTreeMap::<
            CallbackName,
            std::collections::BTreeMap<usize, callback::iox2::Iox2EventTarget<'graph_storage>>,
        >::new();
        for (index, node) in nodes.iter_mut().enumerate() {
            if node.schedule.is_timed() {
                let next = if node.schedule.run_on_start {
                    None
                } else {
                    node.schedule.next_after(started).map_err(|error| {
                        LiveExecutorError::Start(LiveExecutorStartError {
                            reason: format!("invalid timing for '{}': {error:?}", node.name),
                        })
                    })?
                };
                scheduler.set_deadline(index, next);
                periodic.push(index);
            }
            node.callback.set_waker(scheduler.waker(index));
            #[cfg(feature = "iceoryx2")]
            {
                let mut registrations_for_node = Vec::new();
                node.callback.take_iox2_events(&mut |registration| {
                    registrations_for_node.push(registration)
                });
                let targets = callback::iox2::event_targets(
                    &registrations_for_node,
                    node.callback.recording_endpoints(),
                )
                .map_err(|error| {
                    LiveExecutorError::Start(LiveExecutorStartError {
                        reason: format!("callback '{}': {error}", node.name),
                    })
                })?;
                event_targets
                    .entry(node.name.clone())
                    .or_default()
                    .extend(targets);
                registrations.extend(registrations_for_node);
            }
        }
        #[cfg(feature = "iceoryx2")]
        let shutdown = if registrations.is_empty() {
            None
        } else {
            let shutdown = callback::iox2::Iox2Shutdown::new().map_err(|error| {
                LiveExecutorError::Start(LiveExecutorStartError {
                    reason: format!("{error:?}"),
                })
            })?;
            scheduler.set_external_stop(shutdown.wake.clone());
            Some(shutdown)
        };
        #[cfg(feature = "iceoryx2")]
        events
            .set(crate::stop_signal::EventRouter {
                targets: event_targets,
            })
            .expect("Event router storage was already set!");
        let initial: Vec<_> = nodes
            .iter()
            .enumerate()
            .filter_map(|(i, node)| {
                (node.schedule.run_on_start || node.callback.has_pending_inputs()).then_some(i)
            })
            .collect();
        let nodes: Vec<_> = nodes.into_iter().map(Mutex::new).collect();

        thread::scope(|scope| {
            // This guard must unwind inside the scope, before scope's implicit
            // joins, including a panic during thread setup or initial scheduling.
            let _scope_stop = StopOnExit(stop.clone());
            let mut handles = Vec::new();
            let mut spawn_index = 0;
            let mut startup_error = None;
            #[cfg(feature = "iceoryx2")]
            if let Some(shutdown) = shutdown {
                let (ready, attached) = crossbeam::channel::bounded(1);
                let stop = stop.clone();
                let scheduler = &scheduler;
                let clock = &clock;
                let spawn = before_spawn(spawn_index).and_then(|()| {
                    thread::Builder::new()
                        .name("cfw_iox2_readiness".into())
                        .spawn_scoped(scope, move || {
                            let _stop_on_exit = StopOnExit(stop);
                            crate::iox2::readiness::run(
                                registrations,
                                shutdown,
                                scheduler,
                                ready,
                                clock,
                            )
                        })
                });
                match spawn {
                    Ok(handle) => {
                        handles.push(("cfw_iox2_readiness".into(), handle));
                        match attached.recv() {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => startup_error = Some(std::io::Error::other(error)),
                            Err(error) => startup_error = Some(std::io::Error::other(error)),
                        }
                    }
                    Err(error) => startup_error = Some(error),
                }
                spawn_index += 1;
            }
            if startup_error.is_none() {
                'pools: for (pool_index, pool) in scheduler.pools.iter().enumerate() {
                    for worker_index in 0..pool.config.thread_count().get() {
                        let name = format!("cfw_pool_{pool_index}_t_{worker_index}");
                        let id = spawn_index;
                        let stop = stop.clone();
                        let nodes = &nodes;
                        let metadata = &metadata;
                        let clock = &clock;
                        let scheduler = &scheduler;
                        let spawn = before_spawn(spawn_index).and_then(|()| {
                            thread::Builder::new().name(name.clone()).spawn_scoped(
                                scope,
                                move || {
                                    let _stop_on_exit = StopOnExit(stop);
                                    work(id, pool, scheduler, nodes, metadata, clock)
                                },
                            )
                        });
                        match spawn {
                            Ok(handle) => handles.push((name, handle)),
                            Err(error) => {
                                startup_error = Some(error);
                                break 'pools;
                            }
                        }
                        spawn_index += 1;
                    }
                }
            }
            if startup_error.is_none() && !periodic.is_empty() {
                let scheduler = &scheduler;
                let stop = stop.clone();
                let clock = &clock;
                let spawn = before_spawn(spawn_index).and_then(|()| {
                    thread::Builder::new()
                        .name("cfw_periodic".into())
                        .spawn_scoped(scope, move || {
                            let _stop_on_exit = StopOnExit(stop);
                            crate::periodic::run(scheduler, periodic, clock);
                            Ok(())
                        })
                });
                match spawn {
                    Ok(handle) => handles.push(("cfw_periodic".into(), handle)),
                    Err(error) => startup_error = Some(error),
                }
            }
            let result = if startup_error.is_none() {
                for index in initial {
                    scheduler.trigger(index);
                }
                Some(catch_unwind(AssertUnwindSafe(|| controller(&stop))))
            } else {
                None
            };
            stop.request_stop();
            let mut failures = Vec::new();
            for (name, handle) in handles {
                match handle.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(failure)) => failures.push(failure),
                    Err(_) => failures.push(ThreadFailure::Panic { thread: name }),
                }
            }
            if let Some(error) = startup_error {
                return Err(LiveExecutorError::Start(LiveExecutorStartError {
                    reason: error.to_string(),
                }));
            }
            match result.expect("controller runs after successful startup") {
                Err(payload) => resume_unwind(payload),
                Ok(value) if failures.is_empty() => Ok(value),
                Ok(_) => Err(LiveExecutorError::Threads(failures)),
            }
        })
    }
}

struct StopOnExit<'graph_storage>(StopSignal<'graph_storage>);
impl Drop for StopOnExit<'_> {
    fn drop(&mut self) {
        self.0.request_stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use callback_graph::{CallbackSchedule, GraphBuilder};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct Clock;
    impl TimeSource for Clock {
        fn now(&self) -> callback::time::FrameworkTime {
            callback::time::FrameworkTime::from_nanos(0)
        }
    }
    struct Probe(Arc<AtomicUsize>);
    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    #[cfg(not(feature = "iceoryx2"))]
    fn rejects_ipc_endpoints_without_iceoryx2_feature() {
        struct IpcCallback;
        impl callback::Callback for IpcCallback {
            fn has_iox2_endpoints(&self) -> bool {
                true
            }
            fn has_triggering_inputs(&self) -> bool {
                true
            }
            fn run(&mut self, _: &callback::Context) -> Result<(), callback::LoanError> {
                Ok(())
            }
        }

        let mut builder = GraphBuilder::new();
        builder.add_callback("ipc", || Ok(IpcCallback));
        let error = LiveExecutor::new_multi_pool_with_time(
            ThreadPoolConfigList::try_from([1]).unwrap(),
            builder.build().unwrap(),
            Clock,
        )
        .err()
        .expect("IPC graph should be rejected without iceoryx2");
        assert!(error.reason.contains("iceoryx2"));
    }

    #[test]
    fn rejects_callbacks_without_triggers_or_timers() {
        let mut builder = GraphBuilder::new();
        builder.add_callback("dead", || Ok(|_| Ok(())));
        let error = LiveExecutor::new_multi_pool_with_time(
            ThreadPoolConfigList::try_from([1]).unwrap(),
            builder.build().unwrap(),
            Clock,
        )
        .err()
        .expect("graph should be rejected");
        assert!(error.reason.contains("no triggering inputs"));
    }

    #[test]
    #[cfg(feature = "iceoryx2")]
    #[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
    fn worker_spawn_failure_joins_already_attached_readiness_thread() {
        use callback::iox2::{
            Iox2ChannelPlan, Iox2EventBindings, Iox2EventSubscriber, Iox2Runtime,
        };
        struct EventCallback(Iox2EventSubscriber);
        impl callback::Callback for EventCallback {
            fn outputs_are_local(&self) -> bool {
                true
            }
            fn has_triggering_inputs(&self) -> bool {
                true
            }
            fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
                self.0.set_waker(wake);
            }
            fn take_iox2_events<'a>(
                &mut self,
                visit: &mut dyn FnMut(callback::iox2::Iox2EventRegistration<'a>),
            ) where
                Self: 'a,
            {
                if let Some(registration) = self.0.take_registration() {
                    visit(registration);
                }
            }
            fn run(&mut self, _: &callback::Context) -> Result<(), callback::LoanError> {
                Ok(())
            }
        }
        let runtime = Iox2Runtime::new().unwrap();
        let mut plan = Iox2ChannelPlan::<u64>::new(
            format!("cfw_startup_ipc_{}", std::process::id()),
            &runtime,
        );
        let event = plan.events(1);
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let mut builder = GraphBuilder::new();
        builder.add_callback("events", || Ok(EventCallback(bindings.take_event(&event)?)));
        let executor = LiveExecutor::new_multi_pool_with_time(
            ThreadPoolConfigList::try_from([1]).unwrap(),
            builder.build().unwrap(),
            Clock,
        )
        .unwrap();
        let stop = executor.stop_signal();
        let result = executor.run_checked(
            |_| panic!("startup should have failed"),
            |index| {
                if index == 1 {
                    Err(std::io::Error::other(
                        "worker spawn failed after readiness attached",
                    ))
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(result, Err(LiveExecutorError::Start(_))));
        assert!(stop.is_stopped());
    }

    #[test]
    fn startup_failure_or_panic_joins_partial_worker_set() {
        for (periodic, panic) in [(false, false), (true, false), (false, true)] {
            let drops = Arc::new(AtomicUsize::new(0));
            let probe = Probe(drops.clone());
            let mut builder = GraphBuilder::new();
            let schedule = if periodic {
                CallbackSchedule::periodic(Duration::from_secs(3600))
            } else {
                CallbackSchedule::on_start()
            };
            builder.add_scheduled_callback("probe", schedule, || {
                Ok(move |_| {
                    let _ = &probe;
                    Ok(())
                })
            });
            let executor = LiveExecutor::new_multi_pool_with_time(
                ThreadPoolConfigList::try_from([if periodic { 1 } else { 2 }]).unwrap(),
                builder.build().unwrap(),
                Clock,
            )
            .unwrap();
            let stop = executor.stop_signal();
            let result = catch_unwind(AssertUnwindSafe(|| {
                executor.run_checked(
                    |_| panic!("controller must not run after startup failure"),
                    |index| {
                        if index == 1 {
                            assert!(!panic, "injected startup panic");
                            return Err(std::io::Error::other("injected spawn failure"));
                        }
                        Ok(())
                    },
                )
            }));
            if panic {
                assert!(result.is_err());
            } else {
                assert!(matches!(result.unwrap(), Err(LiveExecutorError::Start(_))));
            }
            assert!(stop.is_stopped());
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }
}
