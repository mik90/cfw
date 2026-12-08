#![cfg(feature = "log_simulation")]
use callback::{ChannelPlan, InputSpan, OutputSpan, message::MessageHeader, time::FrameworkTime};
use callback_graph::{CallbackSchedule, GraphBuilder, ThreadPoolConfigList};
use callback_macros::callback;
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
        #[trigger(true)]
        #[capacity(8)]
        mut input: InputSpan<u64>,
        #[capacity(8)] output: OutputSpan<u64>,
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
        let log = logging::LogSession::new(
            logging::log_file_json::JsonLogFileWriter::new(bytes.clone()),
            captures,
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

fn event_reader(channel: &str, ordinal: usize) -> SortedLogStreamReader {
    use callback::execution_log_schema::*;
    let mirror = callback::iox2::event_mirror_channel(channel);
    let descriptor = ExecutionDescriptor {
        callbacks: vec![CallbackDescriptor {
            mode: ExecutionLogMode::Full,
            name: "absent".into(),
            endpoints: vec![EndpointDescriptor {
                ordinal,
                channel: mirror.clone(),
                direction: Direction::Received,
                transport: Transport::Native,
                payload_type: std::any::type_name::<callback::iox2::EventRecord>().into(),
                publisher_index: None,
            }],
        }],
        logged_channels: vec![mirror.clone()],
    };
    let event = callback::iox2::EventRecord {
        event_id: iceoryx2::prelude::EventId::new(10),
        count: 1,
    };
    let bytes = [10_u64.to_le_bytes(), 1_u64.to_le_bytes()].concat();
    let _ = event;
    SortedLogStreamReader::from_entries(
        vec![entry(10, mirror.as_str(), &bytes)],
        descriptor_artifacts(&descriptor),
    )
    .unwrap()
}
fn descriptor_artifacts(
    descriptor: &callback::execution_log_schema::ExecutionDescriptor,
) -> HashMap<String, Vec<u8>> {
    let mut tables = logging::InternTables::default();
    for callback in &descriptor.callbacks {
        tables.callbacks.intern(&callback.name);
        for endpoint in &callback.endpoints {
            tables.channels.intern(&endpoint.channel);
        }
    }
    HashMap::from([
        (
            callback::execution_log_schema::EXECUTION_LOG_DESCRIPTOR_ARTIFACT.into(),
            serde_json::to_vec(descriptor).unwrap(),
        ),
        (
            logging::INTERN_TABLES_ARTIFACT.into(),
            serde_json::to_vec(&tables).unwrap(),
        ),
    ])
}
#[test]
fn events_validate_descriptors_targets_and_channel_filters() {
    let empty = || GraphBuilder::new().build().unwrap();
    // Without a replay source the feed refuses to construct.
    assert!(
        LogSimulation::new(empty(), event_reader("events", 9), [])
            .err()
            .unwrap()
            .to_string()
            .contains("no replay source")
    );
    let mirror = callback::iox2::event_mirror_channel("events");
    let mut denied = LogSimulation::with_options(
        empty(),
        event_reader("events", 0),
        [],
        LogSimulationOptions {
            denylist: HashSet::from([mirror]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(denied.input_exhausted());
    assert!(denied.step().unwrap().idle);
}

#[cfg(feature = "iceoryx2")]
mod ipc {
    use super::*;
    use callback::{
        Context, RequiredInput,
        execution_log_schema::*,
        iox2::{EventRecord, Iox2Event, Iox2OptionalInput, Iox2Runtime},
    };
    use callback_graph::GraphPlan;
    use std::sync::{Arc, Mutex};
    type Trace = Arc<Mutex<Vec<(&'static str, FrameworkTime, u64, u64)>>>;
    struct Observe {
        name: &'static str,
        trace: Trace,
    }
    #[callback]
    impl Observe {
        fn run(
            &self,
            event: Iox2Event,
            #[trigger(false)] gate: RequiredInput<u64>,
            data: Iox2OptionalInput<u64>,
            context: &Context,
        ) {
            assert_eq!(data.value(), Some(&42));
            self.trace
                .lock()
                .unwrap()
                .push((self.name, context.now(), event.count(), *gate));
        }
    }
    #[test]
    #[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
    fn mirrored_events_survive_gating_and_broadcast_to_every_subscriber() {
        let runtime = Iox2Runtime::new().unwrap();
        let name = format!("log_sim_recipients_{}", std::process::id());
        let mirror = callback::iox2::event_mirror_channel(&name);
        let mut plan = GraphPlan::with_iox2_runtime(runtime);
        let event_a = plan.event(&name, 4).unwrap();
        let event_b = plan.event(&name, 4).unwrap();
        let gate_a = plan.native::<u64>("gate").unwrap().subscriber(1);
        let gate_b = plan.native::<u64>("gate").unwrap().subscriber(1);
        let data_a = plan.ipc_subscriber::<u64>(&name, 1).unwrap();
        let data_b = plan.ipc_subscriber::<u64>(&name, 1).unwrap();
        let data_source = plan.ipc_publisher::<u64>(&name, 1).unwrap();
        let event_injection = plan.native::<EventRecord>(&mirror).unwrap().publisher(1);
        let source = ReplaySourcePlan::declare(plan.native::<u64>("gate").unwrap(), 1);
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let trace: Trace = Default::default();
        let mut graph = GraphBuilder::with_channel_names([name.as_str(), mirror.as_str(), "gate"]);
        // Current graph indices differ from the log: resolve by callback name.
        for (callback, event, gate, data) in [
            ("b", event_b, gate_b, data_b),
            ("a", event_a, gate_a, data_a),
        ] {
            let name = name.clone();
            let trace = trace.clone();
            let bindings = &bindings;
            graph.add_scheduled_callback(
                callback,
                CallbackSchedule::input_triggered()
                    .with_execution_duration(Duration::from_nanos(2)),
                move || {
                    let declaration = ObserveDeclaration::from_keys(event, gate, data);
                    Ok(Observe {
                        name: callback,
                        trace: trace.clone(),
                    }
                    .bind(
                        declaration,
                        bindings.events(&name)?,
                        bindings.native::<u64>("gate")?,
                        bindings.ipc::<u64>(&name)?,
                    )?)
                },
            );
        }
        let graph = graph
            .build()
            .unwrap()
            .with_sources(bindings.take_event_sources().unwrap());
        let descriptor = ExecutionDescriptor {
            callbacks: ["a", "b"]
                .into_iter()
                .map(|callback| CallbackDescriptor {
                    mode: ExecutionLogMode::Full,
                    name: callback.into(),
                    endpoints: vec![
                        EndpointDescriptor {
                            ordinal: 0,
                            channel: mirror.clone(),
                            direction: Direction::Received,
                            transport: Transport::Native,
                            payload_type: std::any::type_name::<EventRecord>().into(),
                            publisher_index: None,
                        },
                        EndpointDescriptor {
                            ordinal: 1,
                            channel: "gate".into(),
                            direction: Direction::Received,
                            transport: Transport::Native,
                            payload_type: "u64".into(),
                            publisher_index: None,
                        },
                        EndpointDescriptor {
                            ordinal: 2,
                            channel: name.clone().into(),
                            direction: Direction::Received,
                            transport: Transport::Iox2Data,
                            payload_type: "u64".into(),
                            publisher_index: None,
                        },
                    ],
                })
                .collect(),
            logged_channels: vec!["gate".into(), name.clone().into(), mirror.clone()],
        };
        let event_bytes = [0_u64.to_le_bytes(), 3_u64.to_le_bytes()].concat();
        let rows = vec![
            entry(10, &name, b"42"),
            entry(10, &mirror, &event_bytes),
            entry(15, "gate", b"7"),
        ];
        let log =
            SortedLogStreamReader::from_entries(rows, descriptor_artifacts(&descriptor)).unwrap();
        let mut simulation = LogSimulation::with_options(
            graph,
            log,
            [
                source
                    .bind(bindings.native::<u64>("gate").unwrap())
                    .unwrap(),
                logging::ReplaySource::iox2(
                    bindings
                        .ipc::<u64>(&name)
                        .unwrap()
                        .take_publisher(&data_source)
                        .unwrap(),
                ),
                logging::ReplaySource::native(
                    bindings
                        .native::<EventRecord>(&mirror)
                        .unwrap()
                        .take_publisher(&event_injection)
                        .unwrap(),
                ),
            ],
            LogSimulationOptions {
                simulation: Some(SimulationConfig {
                    start_time: at(10),
                    virtual_pool_threads: ThreadPoolConfigList::try_from([2]).unwrap(),
                    node_executor_thread_count: std::num::NonZeroUsize::new(2).unwrap(),
                    poll_external_events: false,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(simulation.step().unwrap().executed.is_empty());
        assert_eq!(simulation.current_time(), at(15));
        assert!(trace.lock().unwrap().is_empty());
        simulation.run_until_idle(5).unwrap();
        let mut actual = trace.lock().unwrap().clone();
        actual.sort_by_key(|value| value.0);
        assert_eq!(actual, [("a", at(15), 3, 7), ("b", at(15), 3, 7)]);
    }
}
