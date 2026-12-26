use callback::execute_callback;
use callback::executor::TimeSource;
use callback::string_interner::CallbackId;
use callback_graph::{GraphMetadata, ScheduledCallback};
use std::sync::Mutex;

use crate::StopSignal;
use crate::ThreadFailure;
use crate::pool_state::{PoolState, Scheduler};

pub(crate) struct WorkerContext<'a, 'execution> {
    pub pool: &'a PoolState,
    pub scheduler: &'a Scheduler,
    pub nodes: &'a [Mutex<ScheduledCallback<'execution>>],
    pub callback_ids: &'a [CallbackId],
    pub metadata: &'a GraphMetadata,
    pub stop_signal: &'a StopSignal,
}

pub(crate) fn work<T: TimeSource>(
    id: usize,
    context: WorkerContext<'_, '_>,
    clock: &T,
) -> Result<(), ThreadFailure> {
    let WorkerContext {
        pool,
        scheduler,
        nodes,
        callback_ids,
        metadata,
        stop_signal,
    } = context;
    while !scheduler.is_stopped() {
        crossbeam::select! {
            recv(scheduler.stop_rx) -> _ => return Ok(()),
            recv(pool.work_rx) -> work => {
                let index = work.expect("scheduler owns work sender");
                if scheduler.is_stopped() { return Ok(()); }
                scheduler.claim(index);
                let (executed, requeue) = {
                    let mut node = nodes[index].lock().unwrap();
                    let ScheduledCallback { name, callback, schedule, .. } = &mut *node;
                    let context =
                        metadata.context(clock.now(), name, callback_ids[index], stop_signal);
                    let executed = execute_callback(callback.as_mut(), &context).map_err(|source| ThreadFailure::Callback {
                        worker: id, callback: name.as_ref().clone(), source,
                    })?;
                    let requeue = executed
                        && callback.has_pending_triggering_inputs()
                        && callback.required_inputs_available();
                    if executed && schedule.is_timed() {
                        let next = schedule.next_after(clock.now()).map_err(|source| ThreadFailure::Timing { callback: name.as_ref().clone(), source })?;
                        scheduler.set_deadline(index, next);
                    }
                    (executed, requeue)
                };
                scheduler.finish(index, executed);
                if requeue {
                    scheduler.trigger(index);
                }
            }
        }
    }
    Ok(())
}
