use callback::execute_callback;
use callback::executor::TimeSource;
use callback_graph::{GraphMetadata, ScheduledCallback};
use std::sync::Mutex;

use crate::StopSignal;
use crate::ThreadFailure;
use crate::pool_state::{PoolState, Scheduler};

pub(crate) fn work<T: TimeSource>(
    id: usize,
    pool: &PoolState,
    scheduler: &Scheduler,
    nodes: &[Mutex<ScheduledCallback<'_>>],
    metadata: &GraphMetadata,
    clock: &T,
    stop_signal: &StopSignal,
) -> Result<(), ThreadFailure> {
    while !scheduler.is_stopped() {
        crossbeam::select! {
            recv(scheduler.stop_rx) -> _ => return Ok(()),
            recv(pool.work_rx) -> work => {
                let index = work.expect("scheduler owns work sender");
                if scheduler.is_stopped() { return Ok(()); }
                scheduler.claim(index);
                let (executed, requeue) = {
                    let mut node = nodes[index].lock().unwrap();
                    let ScheduledCallback { name, callback, schedule } = &mut *node;
                    let context = metadata.context(clock.now(), name, stop_signal);
                    let before = callback.required_input_count();
                    let executed = execute_callback(callback.as_mut(), &context).map_err(|source| ThreadFailure::Callback {
                        worker: id, callback: name.as_ref().clone(), source,
                    })?;
                    let after = callback.required_input_count();
                    let progressed = matches!(
                        (before, after),
                        (Some(before), Some(after)) if after < before
                    );
                    let requeue = executed
                        && progressed
                        && callback.has_triggering_inputs()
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
