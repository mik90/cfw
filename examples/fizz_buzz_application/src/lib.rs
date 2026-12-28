use std::path::Path;

use callback_graph::{ApplicationBuilder, BuiltGraph};
use exact_replay_executor::{ExactReplayConfig, ExactReplayExecutor, ExactReplayPlan, ReplayLog};
use logging::{
    CaptureOptions, ExecutionLogOptions, ExecutionLogPlan, GraphCapturePlan, GraphReplayPlan,
    LogFileFormat, LoggingScope, ReplayOptions, ReplaySource,
};
use test_callbacks::{
    FIZZ_BUZZ_STRING_CHANNEL, FizzBuzzCalculator, INTEGER_CHANNEL, IncrementingIntegerPublisher,
    StringCollector,
};

pub type BuildError = Box<dyn std::error::Error + Send + Sync>;
const CAPACITY: usize = 64;
pub const PRODUCER: &str = "integer_publisher";
pub const CALCULATOR: &str = "fizz_buzz";
pub const COLLECTOR: &str = "string_collector";

fn application(
    producer: bool,
    calculator: bool,
    collected: &StringCollector,
) -> ApplicationBuilder {
    let mut app = ApplicationBuilder::new();
    if producer {
        app.add_callback(PRODUCER, IncrementingIntegerPublisher::default());
    }
    if calculator {
        app.add_callback(CALCULATOR, FizzBuzzCalculator);
    }
    app.add_callback(COLLECTOR, collected.clone());
    app
}

pub fn replay_denylist(strings_only: bool) -> std::collections::HashSet<callback::ChannelName> {
    [if strings_only {
        INTEGER_CHANNEL
    } else {
        FIZZ_BUZZ_STRING_CHANNEL
    }
    .into()]
    .into()
}

pub const LOG_PERIOD: std::time::Duration = std::time::Duration::from_millis(100);

/// Storage belongs to this application scope; callbacks and log captures borrow it.
/// A scheduled logger callback flushes captures for the duration of the run.
pub fn with_recording<R>(
    path: &Path,
    format: LogFileFormat,
    log_integer: bool,
    log_period: std::time::Duration,
    run: impl for<'s> FnOnce(BuiltGraph<'s>, StringCollector) -> Result<R, BuildError>,
) -> Result<R, BuildError> {
    let collected = StringCollector::default();
    let mut plan = application(true, true, &collected).plan()?;
    let mut options = CaptureOptions::new(CAPACITY);
    if !log_integer {
        options = options.exclude(INTEGER_CHANNEL);
    }
    let captures = GraphCapturePlan::declare(&mut plan, &options)?;
    let storage = plan.allocate()?;
    let (graph, bindings) = storage.bind_and_build()?;
    let captures = captures.bind(&bindings)?;
    let log_storage;
    let (writer, serializer) = format.create_writer(path)?;
    let logger = LoggingScope::new(writer, captures, 1).with_serializer(serializer);
    let graph = logger.attach_periodic(graph, log_period)?;
    let execution_log = ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(CAPACITY))?;
    log_storage = execution_log.allocate()?;
    let (graph, metadata, execution_captures) = log_storage.attach(graph)?;
    logger.attach_execution_log(metadata, execution_captures)?;
    let result = run(graph, collected);
    logger.finish()?;
    result
}

/// Topology of the final recording graph, including logging support callbacks.
pub fn recording_topology(
    path: &Path,
    format: LogFileFormat,
    log_integer: bool,
    log_period: std::time::Duration,
) -> Result<String, BuildError> {
    with_recording(path, format, log_integer, log_period, |graph, _| {
        Ok(graph.topology().to_string())
    })
}

/// Record a bounded simulation, including explicit modeled callback durations.
pub fn record_simulation(
    path: &Path,
    format: LogFileFormat,
    log_integer: bool,
    log_period: std::time::Duration,
    count: usize,
    mut on_step: impl FnMut(&simulation_executor::SimulationState<'_>),
) -> Result<Vec<String>, BuildError> {
    with_recording(path, format, log_integer, log_period, |graph, collected| {
        let mut simulation = simulation_executor::SimulationState::new(graph)?;
        while collected.len() < count {
            simulation.step()?;
            on_step(&simulation);
        }
        Ok(collected.stored_strings())
    })
}

pub fn with_exact_replay<R>(
    path: &Path,
    format: LogFileFormat,
    config: ExactReplayConfig,
    run: impl for<'s> FnOnce(ExactReplayExecutor<'s>, StringCollector) -> Result<R, BuildError>,
) -> Result<R, BuildError> {
    let log = ReplayLog::from_sorted(logging::SortedLogStreamReader::from_path_with_format(
        path, format, 1024,
    )?)?;
    with_exact_replay_log(log, config, run)
}

pub fn with_exact_replay_log<R>(
    log: ReplayLog,
    config: ExactReplayConfig,
    run: impl for<'s> FnOnce(ExactReplayExecutor<'s>, StringCollector) -> Result<R, BuildError>,
) -> Result<R, BuildError> {
    let collected = StringCollector::default();
    let mut plan = application(true, true, &collected).plan()?;
    let replay = ExactReplayPlan::declare(&mut plan, &log)?;
    let storage = plan.allocate()?;
    let endpoints = storage.bind()?;
    let bindings = replay.bind(&endpoints)?;
    let graph = storage.build_with(&endpoints)?;
    run(
        ExactReplayExecutor::with_config(graph, log, bindings, config)?,
        collected,
    )
}

/// Replay integers through the calculator, or recorded strings directly to the collector.
pub fn with_replay_graph<R>(
    strings_only: bool,
    run: impl for<'s> FnOnce(
        BuiltGraph<'s>,
        Vec<ReplaySource<'s>>,
        StringCollector,
    ) -> Result<R, BuildError>,
) -> Result<R, BuildError> {
    let collected = StringCollector::default();
    let mut plan = application(false, !strings_only, &collected).plan()?;
    let channel = if strings_only {
        FIZZ_BUZZ_STRING_CHANNEL
    } else {
        INTEGER_CHANNEL
    };
    let replay = GraphReplayPlan::declare(&mut plan, [channel], &ReplayOptions::new(CAPACITY))?;
    let storage = plan.allocate()?;
    let (graph, bindings) = storage.bind_and_build()?;
    run(graph, replay.bind(&bindings)?, collected)
}

/// Topology of the final replay graph, including any support callbacks.
pub fn replay_topology(strings_only: bool) -> Result<String, BuildError> {
    with_replay_graph(strings_only, |graph, _, _| Ok(graph.topology().to_string()))
}

/// Topology of the final exact-replay graph, including any support callbacks.
pub fn exact_replay_topology(path: &Path, format: LogFileFormat) -> Result<String, BuildError> {
    let log = ReplayLog::from_sorted(logging::SortedLogStreamReader::from_path_with_format(
        path, format, 1024,
    )?)?;
    let collected = StringCollector::default();
    let mut plan = application(true, true, &collected).plan()?;
    let replay = ExactReplayPlan::declare(&mut plan, &log)?;
    let storage = plan.allocate()?;
    let endpoints = storage.bind()?;
    let bound = replay.bind(&endpoints)?;
    let graph = storage.build_with(&endpoints)?;
    drop(bound);
    Ok(graph.topology().to_string())
}
