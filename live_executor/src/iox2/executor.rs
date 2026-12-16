//! iceoryx2 executor state and readiness-thread startup.
use crate::{StopSignal, ThreadFailure, pool_state::Scheduler};
use callback::executor::TimeSource;
use callback::iox2::{Iox2EventSource, Iox2Shutdown};
use std::{sync::Arc, thread};

pub(crate) struct ExecutorState<'graph_storage> {
    sources: Vec<Iox2EventSource<'graph_storage>>,
}

impl<'graph_storage> ExecutorState<'graph_storage> {
    pub(crate) fn new(sources: Vec<Iox2EventSource<'graph_storage>>) -> Self {
        Self { sources }
    }
}

pub(crate) fn spawn_readiness<'scope, 'graph_storage: 'scope, T: TimeSource + Sync>(
    scope: &'scope thread::Scope<'scope, '_>,
    state: ExecutorState<'graph_storage>,
    scheduler: &'scope Arc<Scheduler>,
    clock: &'scope T,
    before_spawn: &mut impl FnMut(usize) -> std::io::Result<()>,
    spawn_index: &mut usize,
    handles: &mut Vec<(
        String,
        thread::ScopedJoinHandle<'scope, Result<(), ThreadFailure>>,
    )>,
) -> std::io::Result<()> {
    if state.sources.is_empty() {
        return Ok(());
    }
    let shutdown =
        Iox2Shutdown::new().map_err(|error| std::io::Error::other(format!("{error:?}")))?;
    scheduler.set_external_stop(shutdown.wake.clone());
    let (ready, attached) = crossbeam::channel::bounded(1);
    let stop = StopSignal::new(scheduler.clone());
    let spawn = before_spawn(*spawn_index).and_then(|()| {
        thread::Builder::new()
            .name("cfw_iox2_readiness".into())
            .spawn_scoped(scope, move || {
                let _stop_on_exit = crate::executor::StopOnExit(stop);
                crate::iox2::readiness::run(
                    state.sources,
                    shutdown,
                    scheduler.as_ref(),
                    ready,
                    clock,
                )
            })
    });
    let result = match spawn {
        Ok(handle) => {
            handles.push(("cfw_iox2_readiness".into(), handle));
            match attached.recv() {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(std::io::Error::other(error)),
                Err(error) => Err(std::io::Error::other(error)),
            }
        }
        Err(error) => Err(error),
    };
    *spawn_index += 1;
    result
}
