use exact_replay_executor::ReplayLog;
use live_executor::StopSignal;
use logging::{OwnedLogEntry, SortedLogStreamReader, testing::LoggedData};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Debug, PartialEq, Eq)]
pub enum SinkWait {
    Completed,
    TimedOut { completed: usize },
    Disconnected { completed: usize },
    ExecutorStopped { completed: usize },
}

/// Wait for a sink to report all results, resetting the idle timeout whenever
/// another result arrives or the executor stops.
pub fn wait_for_sink(
    progress: &crossbeam::channel::Receiver<usize>,
    stop: &StopSignal,
    expected: usize,
    idle_timeout: Duration,
) -> SinkWait {
    let mut completed = 0;
    let stop_rx = stop.receiver();
    loop {
        crossbeam::channel::select! {
            recv(stop_rx) -> _ => return SinkWait::ExecutorStopped { completed },
            recv(progress) -> count => match count {
                Ok(count) => {
                    completed = count;
                    if completed >= expected {
                        return SinkWait::Completed;
                    }
                }
                Err(_) => return SinkWait::Disconnected { completed },
            },
            default(idle_timeout) => return SinkWait::TimedOut { completed },
        }
    }
}

pub fn replay_log_from_recorded_data(data: &Arc<Mutex<LoggedData>>) -> ReplayLog {
    let data = data.lock().unwrap();
    let entries = data
        .messages()
        .iter()
        .map(|message| OwnedLogEntry {
            header: *message.header(),
            channel_name: message.channel().clone(),
            serialized_body: message.body().to_vec(),
        })
        .collect();
    let artifacts = data
        .artifacts()
        .iter()
        .map(|artifact| (artifact.name().to_owned(), artifact.body().to_vec()))
        .collect();
    let reader = SortedLogStreamReader::from_entries(entries, artifacts).unwrap();
    ReplayLog::from_sorted(reader).unwrap()
}
