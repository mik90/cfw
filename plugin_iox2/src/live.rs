//! iceoryx2 live readiness loop.
use crate::shutdown::Iox2Shutdown;
use callback::executor::TimeSource;
use callback_graph::plugin::{LiveRuntimeHost, LiveScheduler};
use callback_iox2::{EventRecord, Iox2EventSource};
use iceoryx2::prelude::*;
use std::sync::{Arc, mpsc};
use std::time::Duration;

pub(crate) fn start<'scope, 'graph>(
    sources: Vec<Iox2EventSource<'graph>>,
    host: &mut dyn LiveRuntimeHost<'scope>,
) -> Result<(), String>
where
    'graph: 'scope,
{
    if sources.is_empty() {
        return Ok(());
    }
    let runtime = sources[0].runtime().clone();
    let shutdown = Iox2Shutdown::new(runtime).map_err(|error| format!("{error:?}"))?;
    let scheduler = host.scheduler();
    scheduler.set_external_wake(shutdown.wake.clone());
    let clock = host.clock();
    let (ready, attached) = mpsc::sync_channel(1);
    host.spawn(
        "cfw_iox2_readiness",
        Box::new(move || run(sources, shutdown, scheduler, ready, clock)),
    )?;
    match attached.recv() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(error),
        Err(error) => Err(error.to_string()),
    }
}

fn run<'graph>(
    sources: Vec<Iox2EventSource<'graph>>,
    shutdown: Iox2Shutdown,
    scheduler: Arc<dyn LiveScheduler>,
    ready: mpsc::SyncSender<Result<(), String>>,
    clock: Arc<dyn TimeSource + Send + Sync + '_>,
) -> Result<(), String> {
    let mut listeners = Vec::with_capacity(sources.len());
    let mut sinks = Vec::with_capacity(sources.len());
    for source in sources {
        let Iox2EventSource { listener, sink, .. } = source;
        listeners.push(listener);
        sinks.push(sink);
    }
    let waitset = match shutdown.runtime.waitset_builder().create() {
        Ok(waitset) => waitset,
        Err(error) => return setup_failed(&ready, error),
    };
    let mut guards = Vec::with_capacity(listeners.len());
    for listener in &listeners {
        match waitset.attach_notification(listener) {
            Ok(guard) => guards.push(guard),
            Err(error) => return setup_failed(&ready, error),
        }
    }
    let shutdown_guard = match waitset.attach_notification(&shutdown.listener) {
        Ok(guard) => guard,
        Err(error) => return setup_failed(&ready, error),
    };
    let _ = ready.send(Ok(()));
    while !scheduler.is_stopped() {
        let mut failure = None;
        let result = waitset.wait_and_process_once_with_timeout(
            |attachment| {
                if attachment.has_event_from(&shutdown_guard) {
                    if scheduler.is_stopped() {
                        return CallbackProgression::Stop;
                    }
                    if let Err(error) = shutdown.listener.try_wait(|_| {}) {
                        failure = Some(error.to_string());
                        return CallbackProgression::Stop;
                    }
                }
                let ticket = scheduler.poll_request();
                let poll_all =
                    attachment.has_event_from(&shutdown_guard) || !scheduler.polled(ticket);
                for (index, guard) in guards.iter().enumerate() {
                    if !poll_all && !attachment.has_event_from(guard) {
                        continue;
                    }
                    let mut observed = false;
                    if let Err(error) = listeners[index].try_wait(|event| {
                        let _ = sinks[index].publish(EventRecord {
                            event_id: event.id,
                            count: event.count,
                        });
                        observed = true;
                    }) {
                        failure = Some(error.to_string());
                        return CallbackProgression::Stop;
                    }
                    if observed {
                        sinks[index].flush(clock.now());
                    }
                }
                if poll_all {
                    scheduler.acknowledge_poll(ticket);
                }
                CallbackProgression::Continue
            },
            Duration::from_millis(100),
        );
        result.map_err(|error| error.to_string())?;
        if let Some(reason) = failure {
            return Err(reason);
        }
    }
    Ok(())
}

fn setup_failed(
    ready: &mpsc::SyncSender<Result<(), String>>,
    error: impl std::fmt::Display,
) -> Result<(), String> {
    let reason = error.to_string();
    let _ = ready.send(Err(reason.clone()));
    Err(reason)
}
