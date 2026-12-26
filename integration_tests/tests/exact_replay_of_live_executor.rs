use callback::callback;
use callback::{OutputDefault, RequiredInput};
use callback_graph::{
    ApplicationBuilder, CallbackSchedule, GraphPlan, PoolIndex, ThreadPoolConfigList,
};
use exact_replay_executor::{ExactReplayExecutor, ExactReplayPlan, ReplayLog};
use live_executor::{LiveExecutor, clock::WallClock};
use logging::{
    CaptureOptions, ExecutionLogOptions, ExecutionLogPlan, GraphCapturePlan, LoggingScope,
    testing::InMemoryWriter,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

mod common;

const SOURCE_COUNT: usize = 4;
const MESSAGES_PER_SOURCE: u64 = 16;
const RESULT_COUNT: usize = MESSAGES_PER_SOURCE as usize;
const SOURCE_PUBLISH_PERIOD: Duration = Duration::from_micros(250);
const SOURCE_POOL_THREADS: usize = 4;
const PAYLOAD_CAPTURE_CAPACITY: usize = 256;
const EXECUTION_LOG_CAPACITY: usize = 512;
const SINK_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

type CalculationResults = Arc<Mutex<Vec<u64>>>;

#[derive(Clone, Copy)]
struct SourceCallbackConfig {
    base: u64,
    step: u64,
}
const SOURCE_CONFIGS: [SourceCallbackConfig; SOURCE_COUNT] = [
    SourceCallbackConfig { base: 1, step: 1 },
    SourceCallbackConfig { base: 100, step: 2 },
    SourceCallbackConfig {
        base: 1000,
        step: 3,
    },
    SourceCallbackConfig { base: 1, step: 1 },
];

struct SourceCallback {
    value: u64,
    step: u64,
    remaining: Arc<AtomicU64>,
}
#[callback]
impl SourceCallback {
    fn run(&mut self, mut output: OutputDefault<u64>) {
        let remaining = self.remaining.load(Ordering::Acquire);
        if remaining == 0 {
            return;
        }
        *output = self.value;
        output.send();
        self.value += self.step;
        self.remaining.store(remaining - 1, Ordering::Release);
    }
}

struct AddCallback;
#[callback]
impl AddCallback {
    fn run(
        &self,
        #[cfw(capacity = 64, trigger = true)] a: RequiredInput<u64>,
        #[cfw(capacity = 64, trigger = true)] b: RequiredInput<u64>,
        mut output: OutputDefault<u64>,
    ) {
        *output = *a + *b;
        output.send();
    }
}

struct SubtractCallback;
#[callback]
impl SubtractCallback {
    fn run(
        &self,
        #[cfw(capacity = 64, trigger = true)] a: RequiredInput<u64>,
        #[cfw(capacity = 64, trigger = true)] b: RequiredInput<u64>,
        mut output: OutputDefault<u64>,
    ) {
        *output = *a - *b;
        output.send();
    }
}

struct AddSubtractMergerCallback {
    values: CalculationResults,
    progress: Option<crossbeam::channel::Sender<usize>>,
}
#[callback]
impl AddSubtractMergerCallback {
    fn run(
        &self,
        #[cfw(capacity = 64, trigger = true)] add: RequiredInput<u64>,
        #[cfw(capacity = 64, trigger = true)] sub: RequiredInput<u64>,
        mut output: OutputDefault<u64>,
    ) {
        let result = *add + *sub;
        *output = result;
        output.send();
        let completed = {
            let mut values = self.values.lock().unwrap();
            values.push(result);
            values.len()
        };
        if let Some(progress) = &self.progress {
            let _ = progress.send(completed);
        }
    }
}

fn build_plan(
    progress: Option<crossbeam::channel::Sender<usize>>,
    values: CalculationResults,
) -> GraphPlan {
    let mut app = ApplicationBuilder::new();
    for (index, spec) in SOURCE_CONFIGS.iter().enumerate() {
        let raw = format!("raw_{index}");
        let remaining = Arc::new(AtomicU64::new(MESSAGES_PER_SOURCE));
        let scheduled_remaining = remaining.clone();
        app.add_callback(
            format!("source_{index}"),
            SourceCallback {
                value: spec.base,
                step: spec.step,
                remaining,
            },
        )
        .schedule(
            CallbackSchedule::periodic(SOURCE_PUBLISH_PERIOD)
                .in_pool(PoolIndex::new(0))
                .with_execution_duration(Duration::from_micros(1))
                .with_next_execution_time_callback(move |now| {
                    if scheduled_remaining.load(Ordering::Acquire) == 0 {
                        None
                    } else {
                        now.checked_add_duration(SOURCE_PUBLISH_PERIOD)
                    }
                }),
        )
        .output_channel("output", raw);
    }
    app.add_callback("add", AddCallback)
        .schedule(
            CallbackSchedule::input_triggered()
                .in_pool(PoolIndex::new(0))
                .with_execution_duration(Duration::from_micros(10)),
        )
        .input_channel("a", "raw_0")
        .input_channel("b", "raw_1")
        .output_channel("output", "add");
    app.add_callback("sub", SubtractCallback)
        .schedule(
            CallbackSchedule::input_triggered()
                .in_pool(PoolIndex::new(0))
                .with_execution_duration(Duration::from_micros(12)),
        )
        .input_channel("a", "raw_2")
        .input_channel("b", "raw_3")
        .output_channel("output", "sub");
    app.add_callback("sink", AddSubtractMergerCallback { values, progress })
        .schedule(
            CallbackSchedule::input_triggered()
                .in_pool(PoolIndex::new(1))
                .with_execution_duration(Duration::from_micros(50)),
        )
        .input_channel("add", "add")
        .input_channel("sub", "sub")
        .output_channel("output", "result");
    app.plan().unwrap()
}

fn source_sequence(index: usize) -> Vec<u64> {
    let spec = SOURCE_CONFIGS[index];
    (0..MESSAGES_PER_SOURCE)
        .map(|offset| spec.base + offset * spec.step)
        .collect()
}

fn expected_combined_results() -> Vec<u64> {
    let first = source_sequence(0);
    let second = source_sequence(1);
    let third = source_sequence(2);
    let fourth = source_sequence(3);
    (0..RESULT_COUNT)
        .map(|index| (first[index] + second[index]) + (third[index] - fourth[index]))
        .collect()
}

fn sorted(mut values: Vec<u64>) -> Vec<u64> {
    values.sort_unstable();
    values
}

fn run_live() -> (ReplayLog, Vec<u64>) {
    let values: CalculationResults = Default::default();
    let (progress_tx, progress_rx) = crossbeam::channel::unbounded();
    let mut plan = build_plan(Some(progress_tx), values.clone());
    let captures =
        GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(PAYLOAD_CAPTURE_CAPACITY))
            .unwrap();
    let storage = plan.allocate().unwrap();
    let (graph, bindings) = storage.bind_and_build().unwrap();
    let execution_log =
        ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(EXECUTION_LOG_CAPACITY))
            .unwrap();
    let log_storage = execution_log.allocate().unwrap();
    let (graph, metadata, execution_captures) = log_storage.attach(graph).unwrap();
    let mut captures = captures.bind(&bindings).unwrap();
    captures.extend(execution_captures);

    let writer = InMemoryWriter::new();
    let logged_data = writer.logged_data();
    let session = LoggingScope::new(writer, captures, 1)
        .with_execution_log(metadata)
        .unwrap();

    let executor = LiveExecutor::new_multi_pool_with_time(
        ThreadPoolConfigList::try_from([SOURCE_POOL_THREADS, 1]).unwrap(),
        graph,
        WallClock,
    )
    .unwrap();
    let outcome = executor
        .run_with(|stop| {
            let outcome =
                common::wait_for_sink(&progress_rx, stop, RESULT_COUNT, SINK_IDLE_TIMEOUT);
            stop.request_stop();
            outcome
        })
        .unwrap();
    let status = session.status();
    session.finish().unwrap();
    if outcome != common::SinkWait::Completed {
        let data = logged_data.lock().unwrap();
        let mut counts = BTreeMap::new();
        for message in data.messages() {
            *counts
                .entry(message.channel().as_str().to_owned())
                .or_insert(0usize) += 1;
        }
        panic!(
            "live executor stopped before the sink finished: {outcome:?}; logging errors: {:?}; messages: {counts:?}",
            status.errors()
        );
    }

    let live_values = values.lock().unwrap().clone();
    assert_eq!(live_values.len(), RESULT_COUNT);
    assert_eq!(
        sorted(live_values.clone()),
        sorted(expected_combined_results())
    );
    assert_eq!(
        logged_data
            .lock()
            .unwrap()
            .messages()
            .iter()
            .filter(|message| message.channel() == "result")
            .count(),
        RESULT_COUNT
    );

    let log = common::replay_log_from_recorded_data(&logged_data);
    (log, live_values)
}

fn run_replay(log: ReplayLog) -> Vec<u64> {
    let values: CalculationResults = Default::default();
    let mut plan = build_plan(None, values.clone());
    let replay = ExactReplayPlan::declare(&mut plan, &log).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let replay_bindings = replay.bind(&bindings).unwrap();
    let graph = storage.build_with(&bindings).unwrap();
    let mut executor = ExactReplayExecutor::new(graph, log, replay_bindings).unwrap();
    let report = executor.run().unwrap();
    assert!(report.is_exact(), "{report:?}");
    assert_eq!(report.consumed_executions(), report.total_executions());
    for channel in ["raw_0", "raw_1", "raw_2", "raw_3", "add", "sub", "result"] {
        let stats = &report.channel_stats()[channel];
        assert!(stats.logged > 0, "expected logged messages on '{channel}'");
        assert_eq!(stats.gaps, 0, "unexpected gaps on '{channel}'");
        assert_eq!(stats.mismatches, 0, "unexpected mismatches on '{channel}'");
    }
    values.lock().unwrap().clone()
}

#[test]
#[cfg_attr(miri, ignore = "miri would be very slow")]
fn exact_replay_reproduces_live_multi_threaded_execution() {
    let (log, live_values) = run_live();
    let replayed_values = run_replay(log);
    assert_eq!(replayed_values, live_values);
    assert_eq!(sorted(replayed_values), sorted(expected_combined_results()));
}
