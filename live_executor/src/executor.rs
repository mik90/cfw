use crate::clock::WallClock;
use callback::executor::TimeSource;
use callback::string_interner::CallbackId;
use callback::wake::WakeHandle;
use callback_graph::plugin::{LiveRuntimeHost, LiveScheduler, RuntimeResource};
use callback_graph::{
    BuiltGraph, GraphMetadata, ScheduledCallback, ThreadPoolConfig, ThreadPoolConfigList,
};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::pool_state::Scheduler;
use crate::snapshot::LiveSnapshotConfig;
use crate::{
    LiveExecutorError, LiveExecutorStartError, StopSignal, ThreadFailure, pool_worker::work,
};

/// Native live execution borrowing externally owned graph storage. `run_with`
/// owns the thread scope and joins all workers before returning or unwinding.
pub struct LiveExecutor<'graph_storage, T: TimeSource = WallClock> {
    nodes: Vec<ScheduledCallback<'graph_storage>>,
    metadata: GraphMetadata,
    callback_ids: Vec<CallbackId>,
    scheduler: Arc<Scheduler>,
    runtimes: Vec<Box<dyn RuntimeResource + 'graph_storage>>,
    foreign_sources: Vec<Box<dyn callback::ForeignInputSource + 'graph_storage>>,
    clock: T,
    snapshot: Option<LiveSnapshotConfig>,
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

impl<'graph_storage, T: TimeSource + 'static> LiveExecutor<'graph_storage, T> {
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
        let parts = graph.into_parts();
        let foreign_sources = parts.foreign_sources;
        let nodes = parts.callbacks;
        let metadata = parts.metadata;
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
        let names: Vec<_> = nodes.iter().map(|node| node.name.clone()).collect();
        let schedules: Vec<_> = nodes.iter().map(|node| node.schedule.clone()).collect();
        let callback_ids = nodes
            .iter()
            .map(|node| {
                metadata
                    .callback_names
                    .lookup_by_value(node.name.as_str())
                    .expect("built graph interns every callback name")
            })
            .collect();
        let scheduler = Scheduler::new(&names, &schedules, &pools);
        Ok(Self {
            nodes,
            metadata,
            callback_ids,
            scheduler,
            runtimes: parts.runtimes,
            foreign_sources,
            clock,
            snapshot: None,
        })
    }

    pub fn stop_signal(&self) -> StopSignal {
        StopSignal::new(self.scheduler.clone())
    }

    /// Emit periodic combined executor and callback snapshots during the run.
    ///
    /// Snapshots briefly lock each callback's mutex to inspect its inputs, so
    /// enabling this can delay callback execution. It is intended for verbose
    /// diagnostics.
    pub fn with_snapshot(
        mut self,
        config: LiveSnapshotConfig,
    ) -> Result<Self, LiveExecutorStartError> {
        if config.period.is_zero() {
            return Err(LiveExecutorStartError {
                reason: "snapshot period must be nonzero".into(),
            });
        }
        self.snapshot = Some(config);
        Ok(self)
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
        controller: impl FnOnce(&StopSignal) -> R,
    ) -> Result<R, LiveExecutorError> {
        self.run_checked(controller, |_| Ok(()))
    }

    fn run_checked<R>(
        self,
        controller: impl FnOnce(&StopSignal) -> R,
        mut before_spawn: impl FnMut(usize) -> std::io::Result<()>,
    ) -> Result<R, LiveExecutorError> {
        let Self {
            mut nodes,
            metadata,
            callback_ids,
            scheduler,
            runtimes,
            foreign_sources,
            clock,
            snapshot,
        } = self;
        let clock = Arc::new(clock);
        let stop = StopSignal::new(scheduler.clone());
        let _stop_on_exit = StopOnExit(stop.clone());
        let started = clock.now();
        let mut periodic = Vec::new();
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
        }
        let initial: Vec<_> = nodes
            .iter()
            .enumerate()
            .filter_map(|(i, node)| {
                (node.schedule.run_on_start || node.callback.has_pending_triggering_inputs())
                    .then_some(i)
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
            {
                let mut host = LiveHost {
                    scope,
                    scheduler: &scheduler,
                    clock: clock.clone() as Arc<dyn TimeSource + Send + Sync>,
                    before_spawn: &mut before_spawn,
                    spawn_index: &mut spawn_index,
                    handles: &mut handles,
                };
                for runtime in runtimes {
                    if let Err(error) = runtime.start_live(&mut host) {
                        startup_error = Some(std::io::Error::other(error));
                        break;
                    }
                }
            }
            if startup_error.is_none() {
                'pools: for (pool_index, pool) in scheduler.pools.iter().enumerate() {
                    for worker_index in 0..pool.config.thread_count().get() {
                        let name = format!("cfw_pool_{pool_index}_t_{worker_index}");
                        let id = spawn_index;
                        let stop = stop.clone();
                        let nodes = &nodes;
                        let metadata = &metadata;
                        let callback_ids = &callback_ids;
                        let clock = clock.as_ref();
                        let scheduler = &scheduler;
                        let spawn = before_spawn(spawn_index).and_then(|()| {
                            thread::Builder::new().name(name.clone()).spawn_scoped(
                                scope,
                                move || {
                                    let _stop_on_exit = StopOnExit(stop.clone());
                                    work(
                                        id,
                                        crate::pool_worker::WorkerContext {
                                            pool,
                                            scheduler,
                                            nodes,
                                            callback_ids,
                                            metadata,
                                            stop_signal: &stop,
                                        },
                                        clock,
                                    )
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
                let clock = clock.as_ref();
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
            if startup_error.is_none() {
                for source in foreign_sources {
                    let thread_name = format!("cfw_foreign_{}", source.name());
                    let handle_name = thread_name.clone();
                    let stop = stop.clone();
                    let clock = clock.as_ref();
                    let spawn = before_spawn(spawn_index).and_then(|()| {
                        thread::Builder::new()
                            .name(thread_name.clone())
                            .spawn_scoped(scope, move || {
                                let _stop_on_exit = StopOnExit(stop.clone());
                                let mut source = source;
                                let run = source.run(&stop, clock);
                                let stopped = source.stop();
                                match (run, stopped) {
                                    (Err(error), _) => Err(ThreadFailure::ForeignInput {
                                        thread: thread_name,
                                        reason: error.to_string(),
                                    }),
                                    (Ok(()), Err(error)) => Err(ThreadFailure::ForeignInputStop {
                                        thread: thread_name,
                                        reason: error.to_string(),
                                    }),
                                    (Ok(()), Ok(())) => Ok(()),
                                }
                            })
                    });
                    match spawn {
                        Ok(handle) => handles.push((handle_name, handle)),
                        Err(error) => {
                            startup_error = Some(error);
                            break;
                        }
                    }
                    spawn_index += 1;
                }
            }
            if startup_error.is_none()
                && let Some(snapshot) = snapshot
            {
                let handle_name = "cfw_snapshot".to_owned();
                let thread_name = handle_name.clone();
                let stop = stop.clone();
                let scheduler = &scheduler;
                let nodes = &nodes;
                let clock = clock.as_ref();
                let spawn = before_spawn(spawn_index).and_then(|()| {
                    thread::Builder::new()
                        .name(thread_name.clone())
                        .spawn_scoped(scope, move || {
                            let _stop_on_exit = StopOnExit(stop.clone());
                            crate::snapshot::run_snapshot_thread(
                                snapshot, scheduler, nodes, clock, &stop,
                            );
                            Ok(())
                        })
                });
                match spawn {
                    Ok(handle) => handles.push((handle_name, handle)),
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

struct LiveHost<'scope, 'env, 'host> {
    scope: &'scope thread::Scope<'scope, 'env>,
    scheduler: &'host Arc<Scheduler>,
    clock: Arc<dyn TimeSource + Send + Sync>,
    before_spawn: &'host mut dyn FnMut(usize) -> std::io::Result<()>,
    spawn_index: &'host mut usize,
    handles: &'host mut Vec<(
        String,
        thread::ScopedJoinHandle<'scope, Result<(), ThreadFailure>>,
    )>,
}

impl<'scope, 'env, 'host> LiveRuntimeHost<'scope> for LiveHost<'scope, 'env, 'host> {
    fn spawn(
        &mut self,
        name: &str,
        run: Box<dyn FnOnce() -> Result<(), String> + Send + 'scope>,
    ) -> Result<(), String> {
        (self.before_spawn)(*self.spawn_index).map_err(|error| error.to_string())?;
        *self.spawn_index += 1;
        let stop = StopSignal::new(self.scheduler.clone());
        let thread_name = name.to_owned();
        let handle = thread::Builder::new()
            .name(thread_name.clone())
            .spawn_scoped(self.scope, move || {
                let _stop_on_exit = StopOnExit(stop);
                run().map_err(|reason| ThreadFailure::Readiness {
                    reason: format!("{thread_name}: {reason}"),
                })
            })
            .map_err(|error| error.to_string())?;
        self.handles.push((name.to_owned(), handle));
        Ok(())
    }

    fn scheduler(&self) -> Arc<dyn LiveScheduler> {
        self.scheduler.clone() as Arc<dyn LiveScheduler>
    }

    fn clock(&self) -> Arc<dyn TimeSource + Send + Sync + 'scope> {
        self.clock.clone()
    }
}

impl LiveScheduler for Scheduler {
    fn is_stopped(&self) -> bool {
        Scheduler::is_stopped(self)
    }
    fn request_poll(&self) -> usize {
        Scheduler::request_poll(self)
    }
    fn poll_request(&self) -> usize {
        Scheduler::poll_request(self)
    }
    fn acknowledge_poll(&self, ticket: usize) {
        Scheduler::acknowledge_poll(self, ticket)
    }
    fn polled(&self, ticket: usize) -> bool {
        Scheduler::polled(self, ticket)
    }
    fn set_external_wake(&self, wake: WakeHandle) {
        Scheduler::set_external_stop(self, wake)
    }
}

pub(crate) struct StopOnExit(pub(crate) StopSignal);
impl Drop for StopOnExit {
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
