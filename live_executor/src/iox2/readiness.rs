use crate::{ThreadFailure, pool_state::Scheduler};
use callback::iox2::{EventRecord, Iox2EventSource, Iox2Shutdown};
use crossbeam::channel::Sender;
use iceoryx2::prelude::*;
use std::time::Duration;

/// Drain every ready event listener and publish the notifications onto their
/// native mirror channels. The mirror channels carry timestamps and are logged
/// like any other native channel.
pub(crate) fn run<T: callback::executor::TimeSource>(
    sources: Vec<Iox2EventSource<'_>>,
    shutdown: Iox2Shutdown,
    scheduler: &Scheduler,
    ready: Sender<Result<(), String>>,
    clock: &T,
) -> Result<(), ThreadFailure> {
    // Guards borrow their listener, so listeners and publishers live in separate
    // vectors: attaching borrows listeners immutably while draining needs mutable
    // publishers.
    let mut listeners = Vec::with_capacity(sources.len());
    let mut sinks = Vec::with_capacity(sources.len());
    for source in sources {
        let Iox2EventSource { listener, sink, .. } = source;
        listeners.push(listener);
        sinks.push(sink);
    }

    let waitset = match WaitSetBuilder::new()
        .signal_handling_mode(SignalHandlingMode::Disabled)
        .create::<ipc_threadsafe::Service>()
    {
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
                        // A full mirror arena drops the newest record, matching the
                        // native publication path. The next activation still wakes
                        // every subscriber.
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
                // The shutdown notification normally wakes immediately. The timeout
                // bounds joining even if a transport-level notification fails.
            },
            Duration::from_millis(100),
        );
        result.map_err(|error| ThreadFailure::Readiness {
            reason: error.to_string(),
        })?;
        if let Some(reason) = failure {
            return Err(ThreadFailure::Readiness { reason });
        }
    }
    Ok(())
}

fn setup_failed(
    ready: &Sender<Result<(), String>>,
    error: impl std::fmt::Display,
) -> Result<(), ThreadFailure> {
    let reason = error.to_string();
    let _ = ready.send(Err(reason.clone()));
    Err(ThreadFailure::Readiness { reason })
}
