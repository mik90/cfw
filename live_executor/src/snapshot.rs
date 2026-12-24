//! Periodic combined executor and callback diagnostics for live execution.
use std::fmt::Write as _;
use std::sync::Mutex;
use std::time::Duration;

use callback::executor::TimeSource;
use callback::time::FrameworkTime;
use callback_graph::ScheduledCallback;
use crossbeam::channel::RecvTimeoutError;

use crate::StopSignal;
use crate::pool_state::{NodeSchedulingState, NodeSnapshot, Scheduler};

/// Periodic live snapshot output.
///
/// Optional inputs and queue usage are included by default. Enabling this spawns
/// a dedicated thread that periodically locks each callback to read its input
/// queues. Snapshotting can delay callback execution and is intended for verbose
/// diagnostics, not regular execution.
pub struct LiveSnapshotConfig {
    pub(crate) period: Duration,
    include_optional_inputs: bool,
    include_queue_usage: bool,
    color: bool,
    output: Box<dyn FnMut(&str) + Send>,
}

impl LiveSnapshotConfig {
    /// Emit a snapshot every `period` to `output`.
    pub fn new(period: Duration, output: impl FnMut(&str) + Send + 'static) -> Self {
        Self {
            period,
            include_optional_inputs: true,
            include_queue_usage: true,
            color: true,
            output: Box::new(output),
        }
    }

    /// Emit snapshots to standard output.
    pub fn stdout(period: Duration) -> Self {
        Self::new(period, |snapshot| {
            use std::io::Write;
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(snapshot.as_bytes());
        })
    }

    /// Include callback inputs that do not gate scheduling readiness.
    pub fn include_optional_inputs(mut self, include: bool) -> Self {
        self.include_optional_inputs = include;
        self
    }

    /// Show prepared and pending message counts for each callback input.
    pub fn include_queue_usage(mut self, include: bool) -> Self {
        self.include_queue_usage = include;
        self
    }

    /// Enable or disable ANSI colors in callback names.
    pub fn color(mut self, color: bool) -> Self {
        self.color = color;
        self
    }
}

fn state_name(state: NodeSchedulingState) -> &'static str {
    match state {
        NodeSchedulingState::Idle => "idle",
        NodeSchedulingState::Queued => "queued",
        NodeSchedulingState::Running => "running",
        NodeSchedulingState::RunningRetriggered => "running_retriggered",
        NodeSchedulingState::RunningReadinessChanged => "running_readiness_changed",
        NodeSchedulingState::WaitingForInputs => "waiting_for_inputs",
    }
}

fn write_callback_header(
    buffer: &mut String,
    index: usize,
    info: &NodeSnapshot<'_>,
    snapshot_time: FrameworkTime,
    style: callback::SnapshotStyle,
) {
    write!(buffer, "  [{index}] ").expect("writing a snapshot to a String cannot fail");
    style
        .write_callback_name(buffer, info.name)
        .expect("writing a snapshot to a String cannot fail");
    buffer.push_str(" pool=");
    style
        .write_value(buffer, info.pool.as_usize())
        .expect("writing a snapshot to a String cannot fail");
    buffer.push_str(" state=");
    style
        .write_value(buffer, state_name(info.state))
        .expect("writing a snapshot to a String cannot fail");
    match info.next_requested {
        Some(time) => {
            buffer.push_str(" next_requested_in=");
            style
                .write_relative_time(buffer, snapshot_time, time)
                .expect("writing a snapshot to a String cannot fail");
            buffer.push('\n');
        }
        None => {
            buffer.push_str(" next_requested_in=");
            style
                .write_value(buffer, "none")
                .expect("writing a snapshot to a String cannot fail");
            buffer.push('\n');
        }
    }
}

fn format_snapshot(
    config: &LiveSnapshotConfig,
    scheduler: &Scheduler,
    nodes: &[Mutex<ScheduledCallback<'_>>],
    time: FrameworkTime,
    buffer: &mut String,
) {
    buffer.clear();
    let style = callback::SnapshotStyle::new(config.color);
    buffer.push_str("live snapshot time=");
    style
        .write_value(buffer, time)
        .expect("writing a snapshot to a String cannot fail");
    buffer.push_str(" active=");
    style
        .write_value(buffer, scheduler.active_count())
        .expect("writing a snapshot to a String cannot fail");
    buffer.push_str(" completed=");
    style
        .write_value(buffer, scheduler.completion_epoch())
        .expect("writing a snapshot to a String cannot fail");
    buffer.push_str(" stopped=");
    style
        .write_value(buffer, scheduler.is_stopped())
        .expect("writing a snapshot to a String cannot fail");
    buffer.push('\n');
    for (index, callback) in nodes.iter().enumerate() {
        match callback.try_lock() {
            Ok(node) => {
                let info = scheduler.node_snapshot(index);
                write_callback_header(buffer, index, &info, time, style);
                writeln!(
                    buffer,
                    "{}",
                    callback::readiness_snapshot(node.callback.as_ref())
                        .include_optional_inputs(config.include_optional_inputs)
                        .include_queue_usage(config.include_queue_usage)
                        .color(config.color)
                        .indent(4),
                )
                .expect("writing a snapshot to a String cannot fail");
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                let info = scheduler.node_snapshot(index);
                write_callback_header(buffer, index, &info, time, style);
                buffer.push_str(
                    "    inputs not inspected: ready for active invocation (mutex held while running)\n",
                );
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                panic!("callback mutex poisoned");
            }
        }
    }
}

pub(crate) fn run_snapshot_thread<T: TimeSource>(
    mut config: LiveSnapshotConfig,
    scheduler: &Scheduler,
    nodes: &[Mutex<ScheduledCallback<'_>>],
    clock: &T,
    stop: &StopSignal,
) {
    let stop_rx = stop.receiver();
    let mut buffer = String::with_capacity(4096);
    loop {
        match stop_rx.recv_timeout(config.period) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
        }
        let time = clock.now();
        format_snapshot(&config, scheduler, nodes, time, &mut buffer);
        (config.output)(&buffer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LiveExecutor;
    use callback::{CallbackName, LoanError};
    use callback_graph::{CallbackSchedule, GraphBuilder, ScheduledCallback, ThreadPoolConfigList};
    use std::sync::Arc;
    use std::time::Duration;

    struct FixedClock;
    impl TimeSource for FixedClock {
        fn now(&self) -> FrameworkTime {
            FrameworkTime::from_secs(3)
        }
    }

    fn test_node(
        name: &str,
        schedule: CallbackSchedule,
    ) -> (Arc<CallbackName>, ScheduledCallback<'static>) {
        let name = Arc::new(CallbackName::from(name));
        let callback = Box::new(|_: FrameworkTime| -> Result<(), LoanError> { Ok(()) });
        (
            name.clone(),
            ScheduledCallback {
                name,
                callback,
                schedule,
            },
        )
    }

    fn test_config() -> LiveSnapshotConfig {
        LiveSnapshotConfig::new(Duration::from_secs(1), |_| {}).color(false)
    }

    #[test]
    fn formats_combined_executor_and_callback_state() {
        let schedule = CallbackSchedule::input_triggered();
        let (name, node) = test_node("alpha", schedule.clone());
        let nodes = [Mutex::new(node)];
        let names = [name];
        let schedules = [schedule];
        let pools = ThreadPoolConfigList::try_from([1]).unwrap();
        let scheduler = Scheduler::new(&names, &schedules, &pools);
        scheduler.trigger(0);
        scheduler.set_deadline(0, Some(FrameworkTime::from_secs(4)));
        let mut buffer = String::new();
        format_snapshot(
            &test_config(),
            &scheduler,
            &nodes,
            FrameworkTime::from_secs(3),
            &mut buffer,
        );
        assert_eq!(
            buffer,
            "live snapshot time=3 active=1 completed=0 stopped=false\n  [0] \"alpha\" pool=0 state=queued next_requested_in=1\n    ready (no inputs)\n"
        );
    }

    #[test]
    fn reports_locked_callbacks_without_waiting() {
        let schedule = CallbackSchedule::input_triggered();
        let (name, node) = test_node("alpha", schedule.clone());
        let nodes = [Mutex::new(node)];
        let names = [name];
        let schedules = [schedule];
        let pools = ThreadPoolConfigList::try_from([1]).unwrap();
        let scheduler = Scheduler::new(&names, &schedules, &pools);
        scheduler.trigger(0);
        scheduler.claim(0);
        let guard = nodes[0].lock().unwrap();
        let mut buffer = String::new();
        format_snapshot(
            &test_config(),
            &scheduler,
            &nodes,
            FrameworkTime::from_secs(3),
            &mut buffer,
        );
        drop(guard);
        assert_eq!(
            buffer,
            "live snapshot time=3 active=1 completed=0 stopped=false\n  [0] \"alpha\" pool=0 state=running next_requested_in=none\n    inputs not inspected: ready for active invocation (mutex held while running)\n"
        );
    }

    #[test]
    fn snapshot_thread_emits_and_stops() {
        let schedule = CallbackSchedule::input_triggered();
        let (name, node) = test_node("alpha", schedule.clone());
        let nodes = [Mutex::new(node)];
        let names = [name];
        let schedules = [schedule];
        let pools = ThreadPoolConfigList::try_from([1]).unwrap();
        let scheduler = Scheduler::new(&names, &schedules, &pools);
        let stop = StopSignal::new(scheduler.clone());
        let (sender, receiver) = crossbeam::channel::unbounded();
        let config = LiveSnapshotConfig::new(Duration::from_millis(1), move |snapshot| {
            sender.send(snapshot.to_owned()).unwrap();
        })
        .color(false);
        std::thread::scope(|scope| {
            let handle = scope.spawn(|| {
                run_snapshot_thread(config, &scheduler, &nodes, &FixedClock, &stop);
            });
            let snapshot = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            stop.request_stop();
            handle.join().unwrap();
            assert!(snapshot.contains("[0] \"alpha\" pool=0 state=idle"));
            assert!(snapshot.contains("ready (no inputs)"));
        });
    }

    #[test]
    fn colors_callback_names_when_enabled() {
        let schedule = CallbackSchedule::input_triggered();
        let (name, node) = test_node("alpha", schedule.clone());
        let nodes = [Mutex::new(node)];
        let names = [name];
        let schedules = [schedule];
        let pools = ThreadPoolConfigList::try_from([1]).unwrap();
        let scheduler = Scheduler::new(&names, &schedules, &pools);
        let mut buffer = String::new();
        format_snapshot(
            &LiveSnapshotConfig::new(Duration::from_secs(1), |_| {}).color(true),
            &scheduler,
            &nodes,
            FrameworkTime::from_secs(3),
            &mut buffer,
        );
        assert!(buffer.contains(
            "  [0] \"\x1b[1m\x1b[33malpha\x1b[0m\" pool=\x1b[1m0\x1b[0m state=\x1b[1midle\x1b[0m"
        ));
    }

    #[test]
    fn executor_spawns_configured_snapshot_thread() {
        let mut builder = GraphBuilder::new();
        builder.add_scheduled_callback(
            "tick",
            CallbackSchedule::on_start().with_execution_duration(Duration::ZERO),
            || Ok(|_: FrameworkTime| Ok(())),
        );
        let executor = LiveExecutor::new_multi_pool_with_time(
            ThreadPoolConfigList::try_from([1]).unwrap(),
            builder.build().unwrap(),
            FixedClock,
        )
        .unwrap();
        let (sender, receiver) = crossbeam::channel::unbounded();
        let config = LiveSnapshotConfig::new(Duration::from_millis(1), move |snapshot| {
            let _ = sender.send(snapshot.to_owned());
        })
        .color(false);
        let executor = executor.with_snapshot(config).unwrap();
        let snapshot = executor
            .run_with(|stop| {
                let snapshot = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
                stop.request_stop();
                snapshot
            })
            .unwrap();
        assert!(snapshot.starts_with("live snapshot time=3 "));
        assert!(snapshot.contains("[0] \"tick\" pool=0 state="));
    }
}
