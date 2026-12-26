#![cfg(feature = "log_simulation")]
use callback::callback;
use callback::{ChannelPlan, InputSpan, OutputSpan, message::MessageHeader, time::FrameworkTime};
use callback_graph::{CallbackSchedule, GraphBuilder};
use logging::{CapturePlan, OwnedLogEntry, ReplaySourcePlan, SortedLogStreamReader};
use simulation_executor::{LogSimulation, LogSimulationOptions, SimulationConfig, StepError};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

fn at(n: i64) -> FrameworkTime {
    FrameworkTime::from_nanos(n)
}
fn entry(n: i64, channel: &str, body: &[u8]) -> OwnedLogEntry {
    OwnedLogEntry {
        header: MessageHeader::new(at(n)),
        channel_name: channel.into(),
        serialized_body: body.into(),
    }
}
fn reader(entries: Vec<OwnedLogEntry>) -> SortedLogStreamReader {
    SortedLogStreamReader::from_entries(entries, HashMap::new()).unwrap()
}
struct Double;
#[callback]
impl Double {
    fn run(
        &self,
        #[cfw(capacity = 8, trigger = true)] mut input: InputSpan<u64>,
        #[cfw(capacity = 8)] output: OutputSpan<u64>,
    ) {
        for value in input.drain() {
            output.take_entry(value.message * 2).unwrap().send();
        }
    }
}

#[test]
fn streaming_deadlines_prevent_skipping_inputs_and_eof_drains_downstream_work() {
    let mut input = ChannelPlan::new("input");
    let mut output = ChannelPlan::new("output");
    let declaration = Double::declare(&mut input, &mut output).unwrap();
    let source = ReplaySourcePlan::declare(&mut input, 1);
    let capture = CapturePlan::declare(&mut output, 8);
    let storage = (input.allocate().unwrap(), output.allocate().unwrap());
    let input = storage.0.bind();
    let output = storage.1.bind();
    let mut graph = GraphBuilder::with_channel_names([storage.0.name(), storage.1.name()]);
    graph.add_scheduled_callback(
        "double",
        CallbackSchedule::input_triggered().with_execution_duration(Duration::from_nanos(100)),
        || Ok(Double.bind(declaration, &input, &output)?),
    );
    let options = LogSimulationOptions {
        denylist: HashSet::from(["output".into()]),
        ..Default::default()
    };
    let log = reader(vec![
        entry(5, "input", b"3"),
        entry(0, "input", b"1"),
        entry(0, "output", b"999"),
        entry(0, "input", b"2"),
    ]);
    let mut simulation = LogSimulation::with_options(
        graph.build().unwrap(),
        log,
        [source.bind(&input).unwrap()],
        options,
    )
    .unwrap();
    let first = simulation.step().unwrap();
    assert_eq!(first.executed, [0]);
    assert_eq!(first.after, at(5));
    assert!(!simulation.input_exhausted());
    let second = simulation.step().unwrap();
    assert!(second.executed.is_empty());
    assert_eq!(second.after, at(100));
    assert!(!second.idle);
    assert!(simulation.input_exhausted());
    let steps = simulation.run_until_idle(4).unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].executed, [0]);
    assert_eq!(simulation.current_time(), at(200));
    let messages = capture.bind(&output).unwrap().drain_to_vec().unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|(h, b)| (h.published_at, serde_json::from_slice::<u64>(b).unwrap()))
            .collect::<Vec<_>>(),
        [(at(0), 2), (at(0), 4), (at(100), 6)]
    );
}

#[test]
fn missing_sources_past_inputs_and_bad_payloads_are_reported() {
    assert!(
        LogSimulation::new(
            GraphBuilder::new().build().unwrap(),
            reader(vec![entry(0, "missing", b"1")]),
            []
        )
        .err()
        .unwrap()
        .to_string()
        .contains("no replay source")
    );
    for (body, start) in [
        (b"invalid".as_slice(), None),
        (b"1".as_slice(), Some(at(11))),
    ] {
        let mut input = ChannelPlan::<u64>::new("input");
        let source = ReplaySourcePlan::declare(&mut input, 1);
        let storage = input.allocate().unwrap();
        let bindings = storage.bind();
        let options = LogSimulationOptions {
            simulation: start.map(|start_time| SimulationConfig {
                start_time,
                ..Default::default()
            }),
            ..Default::default()
        };
        let result = LogSimulation::with_options(
            GraphBuilder::with_channel_names([storage.name()])
                .build()
                .unwrap(),
            reader(vec![entry(10, "input", body)]),
            [source.bind(&bindings).unwrap()],
            options,
        );
        if start.is_some() {
            assert!(result.is_err());
        } else {
            let mut simulation = result.unwrap();
            assert_eq!(simulation.current_time(), at(10));
            assert!(
                matches!(simulation.step(), Err(StepError::Action(reason)) if reason.contains("input"))
            );
            assert!(matches!(simulation.step(), Err(StepError::Poisoned)));
            assert!(!simulation.input_exhausted());
        }
    }
}

#[test]
fn empty_logs_and_infinite_timers_have_explicit_completion_semantics() {
    let mut empty =
        LogSimulation::new(GraphBuilder::new().build().unwrap(), reader(vec![]), []).unwrap();
    assert!(empty.input_exhausted());
    assert!(empty.step().unwrap().idle);
    let mut graph = GraphBuilder::new();
    graph.add_scheduled_callback(
        "periodic",
        CallbackSchedule::periodic(Duration::from_nanos(5))
            .with_execution_duration(Duration::from_nanos(1)),
        || Ok(|_| Ok(())),
    );
    let mut simulation = LogSimulation::with_options(
        graph.build().unwrap(),
        reader(vec![]),
        [],
        LogSimulationOptions {
            eof: simulation_executor::EofPolicy::Continue,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(
        simulation.run_until_idle(4),
        Err(StepError::StepLimitExceeded)
    ));
}

#[test]
fn eof_drain_tail_and_cancellation_bound_periodic_work() {
    use simulation_executor::{CompletionReason, EofPolicy};
    for policy in [
        EofPolicy::Drain,
        EofPolicy::Tail(Duration::from_nanos(12)),
        EofPolicy::Continue,
    ] {
        let observed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = observed.clone();
        let mut graph = GraphBuilder::new();
        graph.add_scheduled_callback(
            "timer",
            CallbackSchedule::periodic(Duration::from_nanos(5))
                .with_execution_duration(Duration::from_nanos(1)),
            || {
                Ok(move |time| {
                    seen.lock().unwrap().push(time);
                    Ok(())
                })
            },
        );
        let mut replay = LogSimulation::with_options(
            graph.build().unwrap(),
            reader(vec![]),
            [],
            LogSimulationOptions {
                eof: policy,
                ..Default::default()
            },
        )
        .unwrap();
        let completion = replay.run_until(20, || true).unwrap();
        assert!(completion.input_exhausted);
        match policy {
            EofPolicy::Drain => {
                assert_eq!(completion.reason, CompletionReason::Drained);
                assert!(observed.lock().unwrap().is_empty());
            }
            EofPolicy::Tail(_) => {
                assert_eq!(completion.reason, CompletionReason::TailDrained);
                assert!(completion.at >= at(12));
                let observed = observed.lock().unwrap();
                assert!(!observed.is_empty());
                assert!(observed.iter().all(|time| *time < at(12)));
            }
            EofPolicy::Continue => {
                assert_eq!(completion.reason, CompletionReason::StepBudgetExhausted);
                assert_eq!(
                    replay.run_until(20, || false).unwrap().reason,
                    CompletionReason::Cancelled
                );
            }
        }
    }
}

#[test]
fn eof_drain_finishes_inflight_work_and_bounds_feedback_cycles() {
    use simulation_executor::{CompletionReason, EofPolicy};
    let mut graph = GraphBuilder::new();
    graph.add_scheduled_callback(
        "slow",
        CallbackSchedule::periodic(Duration::from_nanos(5))
            .with_execution_duration(Duration::from_nanos(20)),
        || Ok(|_| Ok(())),
    );
    let mut replay = LogSimulation::with_options(
        graph.build().unwrap(),
        reader(vec![]),
        [],
        LogSimulationOptions {
            eof: EofPolicy::Tail(Duration::from_nanos(10)),
            ..Default::default()
        },
    )
    .unwrap();
    let completion = replay.run_until(20, || true).unwrap();
    assert_eq!(completion.reason, CompletionReason::TailDrained);
    assert_eq!(completion.at, at(20));

    let mut plan = callback_graph::GraphPlan::default();
    let mut callback = callback_graph::CallbackRegistration::new(
        "feedback",
        Double,
        CallbackSchedule::input_triggered().with_execution_duration(Duration::from_nanos(1)),
    );
    callback
        .input_channel("input", "loop")
        .output_channel("output", "loop");
    callback.register(&mut plan).unwrap();
    let source = ReplaySourcePlan::declare(plan.native::<u64>("loop").unwrap(), 1);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut replay = LogSimulation::new(
        storage.build_with(&bindings).unwrap(),
        reader(vec![entry(0, "loop", b"1")]),
        [source
            .bind(bindings.native::<u64>("loop").unwrap())
            .unwrap()],
    )
    .unwrap();
    let completion = replay.run_until(16, || true).unwrap();
    assert!(completion.input_exhausted);
    assert_eq!(completion.reason, CompletionReason::StepBudgetExhausted);
}

#[test]
fn stream_action_errors_and_nonadvancing_deadlines_poison_the_session() {
    let mut simulation =
        simulation_executor::SimulationState::new(GraphBuilder::new().build().unwrap()).unwrap();
    simulation
        .schedule_stream(at(0), |time| Ok(Some(time)))
        .unwrap();
    assert!(matches!(simulation.step(), Err(StepError::Action(_))));
    assert!(matches!(simulation.step(), Err(StepError::Poisoned)));
}

fn with_graph<R>(
    run: impl for<'a> FnOnce(
        callback_graph::BuiltGraph<'a>,
        logging::ReplaySource<'a>,
        logging::Capture<'a>,
        logging::Capture<'a>,
    ) -> R,
) -> R {
    let mut input = ChannelPlan::new("input");
    let mut output = ChannelPlan::new("output");
    let declaration = Double::declare(&mut input, &mut output).unwrap();
    let source = ReplaySourcePlan::declare(&mut input, 1);
    let input_capture = CapturePlan::declare(&mut input, 8);
    let output_capture = CapturePlan::declare(&mut output, 8);
    let storage = (input.allocate().unwrap(), output.allocate().unwrap());
    let input = storage.0.bind();
    let output = storage.1.bind();
    let mut graph = GraphBuilder::with_channel_names([storage.0.name(), storage.1.name()]);
    graph.add_scheduled_callback(
        "double",
        CallbackSchedule::input_triggered().with_execution_duration(Duration::from_nanos(3)),
        || Ok(Double.bind(declaration, &input, &output)?),
    );
    run(
        graph.build().unwrap(),
        source.bind(&input).unwrap(),
        input_capture.bind(&input).unwrap(),
        output_capture.bind(&output).unwrap(),
    )
}

#[test]
#[cfg_attr(miri, ignore = "sorted JSON reader requires filesystem")]
fn record_sort_and_simulate_current_format_end_to_end() {
    use std::{
        io::Write,
        sync::{Arc, Mutex},
    };
    #[derive(Clone, Default)]
    struct Bytes(Arc<Mutex<Vec<u8>>>);
    impl Write for Bytes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let bytes = Bytes::default();
    with_graph(|graph, source, input_capture, output_capture| {
        let log_plan =
            logging::ExecutionLogPlan::for_graph(&graph, logging::ExecutionLogOptions::new(8))
                .unwrap();
        let log_storage = log_plan.allocate().unwrap();
        let (graph, metadata, log_captures) = log_storage.attach(graph).unwrap();
        let mut captures = vec![input_capture, output_capture];
        captures.extend(log_captures);
        let log = logging::LoggingScope::new(
            logging::log_file_json::JsonLogFileWriter::new(bytes.clone()),
            captures,
            1,
        )
        .with_execution_log(metadata)
        .unwrap();
        let mut simulation = simulation_executor::SimulationState::with_config(
            graph,
            SimulationConfig {
                start_time: at(10),
                ..Default::default()
            },
        )
        .unwrap();
        let source = Arc::new(Mutex::new(source));
        for (time, body) in [(10, b"2".as_slice()), (20, b"3".as_slice())] {
            let source = source.clone();
            simulation
                .schedule_at(at(time), move |stamp| {
                    source
                        .lock()
                        .unwrap()
                        .inject(MessageHeader::new(stamp), body)
                        .map_err(|e| e.to_string())
                })
                .unwrap();
        }
        simulation.run_until_idle(10).unwrap();
        log.finish().unwrap();
    });
    let log = SortedLogStreamReader::from_reader(bytes.0.lock().unwrap().as_slice(), 1).unwrap();
    with_graph(|graph, source, _input_capture, mut output_capture| {
        let mut simulation = LogSimulation::with_options(
            graph,
            log,
            [source],
            LogSimulationOptions {
                denylist: HashSet::from(["output".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        simulation.run_until_idle(10).unwrap();
        assert!(simulation.input_exhausted());
        let messages = output_capture.drain_to_vec().unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|(h, b)| (h.published_at, serde_json::from_slice::<u64>(b).unwrap()))
                .collect::<Vec<_>>(),
            [(at(10), 4), (at(20), 6)]
        );
    });
}
