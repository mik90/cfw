use callback::callback;
use callback::{
    InputSpan, Output, OutputSpan,
    loggable::{DeserializeError, Loggable, SerializeError},
    time::FrameworkTime,
};
use callback_graph::{CallbackRegistration, CallbackSchedule, GraphPlan, ThreadPoolConfigList};
use logging::{CaptureOptions, GraphCapturePlan};
use logging::{GraphReplayPlan, ReplayOptions};

struct Value(u64);
impl Loggable for Value {
    type Context<'a> = ();
    fn serialize(
        &self,
        _serializer: &callback::loggable::LogSerializer,
        writer: &mut dyn std::io::Write,
    ) -> Result<(), SerializeError> {
        writer.write_all(&self.0.to_le_bytes())?;
        Ok(())
    }
    fn deserialize_with_ctx<'a>(
        _serializer: &callback::loggable::LogSerializer,
        bytes: &[u8],
        _: (),
    ) -> Result<Self, DeserializeError>
    where
        Self: 'a,
    {
        Ok(Self(u64::from_le_bytes(bytes.try_into()?)))
    }
}
struct Hidden;
struct Contextual;
impl Loggable for Contextual {
    type Context<'a> = &'a u64;
    fn serialize(
        &self,
        _serializer: &callback::loggable::LogSerializer,
        writer: &mut dyn std::io::Write,
    ) -> Result<(), SerializeError> {
        writer.write_all(b"contextual")?;
        Ok(())
    }
    fn deserialize_with_ctx<'a>(
        _serializer: &callback::loggable::LogSerializer,
        _: &[u8],
        _: &'a u64,
    ) -> Result<Self, DeserializeError>
    where
        Self: 'a,
    {
        Ok(Self)
    }
}
struct Source(u64);
#[callback]
impl Source {
    fn run(&self, #[cfw(capacity = 2)] output: OutputSpan<Value>, hidden: Output<Hidden>) {
        let first = output.take_entry(Value(self.0)).unwrap();
        let second = output.take_entry(Value(self.0 + 1)).unwrap();
        second.send();
        first.send();
        hidden.write(Hidden).send();
    }
}
struct Sum;
#[callback]
impl Sum {
    fn run(
        &self,
        #[cfw(capacity = 4, trigger = true)] input: InputSpan<Value>,
        summary: Output<Value>,
    ) {
        summary
            .write(Value(input.inputs().map(|m| m.message.0).sum()))
            .send();
    }
}

#[test]
fn discovers_custom_loggable_channels_deduplicates_and_applies_resolved_exclusions() {
    let mut plan = GraphPlan::default();
    let mut a = CallbackRegistration::new("a", Source(10), CallbackSchedule::input_triggered());
    a.output_channel("output", "wire");
    a.register(&mut plan).unwrap();
    let mut b = CallbackRegistration::new("b", Source(20), CallbackSchedule::input_triggered());
    b.output_channel("output", "wire");
    b.register(&mut plan).unwrap();
    let mut sum = CallbackRegistration::new("sum", Sum, CallbackSchedule::input_triggered());
    sum.input_channel("input", "wire")
        .output_channel("summary", "totals");
    sum.register(&mut plan).unwrap();
    assert_eq!(
        plan.loggable_channels().collect::<Vec<_>>(),
        ["totals", "wire"]
    );
    let captures = GraphCapturePlan::declare(
        &mut plan,
        &CaptureOptions::new(4)
            .exclude("totals")
            .exclude("unmatched"),
    )
    .unwrap();
    assert_eq!(captures.channels(), ["wire"]);
    assert_eq!(
        plan.loggable_channels().collect::<Vec<_>>(),
        ["totals", "wire"]
    );
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut captures = captures.bind(&bindings).unwrap();
    let mut graph = storage.build_with(&bindings).unwrap();
    graph.configure_schedules(|_, schedule| {
        *schedule = CallbackSchedule::on_start()
            .with_execution_duration(std::time::Duration::from_nanos(1));
    });
    let mut graph = testing::UnitTestExecutor::new_with_graph(
        graph,
        testing::UnitTestExecutorConfig {
            start_time: FrameworkTime::from_nanos(7),
            virtual_pool_threads: ThreadPoolConfigList::try_from([2]).unwrap(),
            ..Default::default()
        },
    );
    graph.run_until_idle(16).unwrap();
    let messages = captures[0].drain_to_vec().unwrap();
    assert_eq!(
        messages
            .iter()
            .map(
                |(_, bytes)| Value::deserialize(&callback::loggable::LogSerializer::Json, bytes)
                    .unwrap()
                    .0
            )
            .collect::<Vec<_>>(),
        [11, 10, 21, 20]
    );
    assert_eq!(
        messages
            .iter()
            .map(|(h, _)| (h.publisher_index, h.batch_index))
            .collect::<Vec<_>>(),
        [(0, 0), (0, 1), (1, 0), (1, 1)]
    );
    assert!(
        messages
            .iter()
            .all(|(h, _)| h.published_at == FrameworkTime::from_nanos(7))
    );
}

#[test]
fn capture_subscribers_do_not_satisfy_callback_wiring_requirements_and_can_rebind() {
    let mut plan = GraphPlan::default();
    let publisher = plan.publisher::<Value>("manual", 1).unwrap();
    plan.register_loggable_native::<Value>("manual").unwrap();
    plan.register_loggable_native::<Value>("manual").unwrap();
    assert!(plan.register_loggable_native::<Value>("unknown").is_err());
    plan.publisher::<Hidden>("opaque", 1).unwrap();
    assert!(plan.register_loggable_native::<Value>("opaque").is_err());
    assert!(GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(0)).is_err());
    let first = GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(1)).unwrap();
    let second = GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(1)).unwrap();
    assert!(plan.require("manual", false).is_err());
    assert!(plan.require("manual", true).is_ok());
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut a = first.bind(&bindings).unwrap();
    let mut b = second.bind(&bindings).unwrap();
    let mut publisher = bindings
        .native::<Value>("manual")
        .unwrap()
        .take_publisher(&publisher)
        .unwrap();
    publisher.publish(Value(42)).unwrap();
    publisher.flush(FrameworkTime::from_nanos(0));
    assert_eq!(a[0].drain_to_vec().unwrap(), b[0].drain_to_vec().unwrap());
    drop((a, b, publisher, bindings));
    assert!(storage.bind().is_ok());
}

#[test]
fn nonloggable_only_graph_has_no_automatic_captures() {
    struct HiddenCallback;
    #[callback]
    impl HiddenCallback {
        fn run(&self, output: Output<Hidden>) {
            output.write(Hidden).send();
        }
    }
    let mut plan = GraphPlan::default();
    CallbackRegistration::new(
        "hidden",
        HiddenCallback,
        CallbackSchedule::input_triggered(),
    )
    .register(&mut plan)
    .unwrap();
    let captures = GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(1)).unwrap();
    assert!(captures.channels().is_empty());
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    assert!(captures.bind(&bindings).unwrap().is_empty());
    let mut graph = storage.build_with(&bindings).unwrap();
    graph.configure_schedules(|_, schedule| {
        *schedule = CallbackSchedule::on_start().with_execution_duration(std::time::Duration::ZERO);
    });
    testing::UnitTestExecutor::new_with_graph(graph, Default::default())
        .run_until_idle(8)
        .unwrap();
}

#[test]
fn automatic_replay_preserves_headers_fanout_and_callback_publisher_accounting() {
    let mut plan = GraphPlan::default();
    for name in ["first", "second"] {
        let mut callback =
            CallbackRegistration::new(name, Sum, CallbackSchedule::input_triggered());
        callback
            .input_channel("input", "wire")
            .output_channel("summary", format!("{name}_result"));
        callback.register(&mut plan).unwrap();
    }
    let replay = GraphReplayPlan::declare(
        &mut plan,
        ["wire", "wire", "unknown"],
        &ReplayOptions::new(1).exclude("unknown"),
    )
    .unwrap();
    assert_eq!(replay.channels(), ["wire"]);
    assert!(plan.require("wire", true).is_err());
    let captures = GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(4)).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut sources = replay.bind(&bindings).unwrap();
    let mut captures = captures.bind(&bindings).unwrap();
    let mut graph = storage.build_with(&bindings).unwrap();
    graph.configure_schedules(|_, schedule| {
        *schedule = CallbackSchedule::on_start()
            .with_execution_duration(std::time::Duration::from_nanos(1));
    });
    let mut graph = testing::UnitTestExecutor::new_with_graph(
        graph,
        testing::UnitTestExecutorConfig {
            start_time: FrameworkTime::from_nanos(10),
            virtual_pool_threads: ThreadPoolConfigList::try_from([2]).unwrap(),
            ..Default::default()
        },
    );
    let header = callback::message::MessageHeader {
        published_at: FrameworkTime::from_nanos(9),
        publisher_index: 12,
        batch_index: 3,
    };
    sources[0].inject(header, &10_u64.to_le_bytes()).unwrap();
    sources[0]
        .inject(
            callback::message::MessageHeader {
                batch_index: 4,
                ..header
            },
            &20_u64.to_le_bytes(),
        )
        .unwrap();
    assert!(sources[0].inject(header, b"bad").is_err());
    graph.run_until_idle(8).unwrap();
    for capture in &mut captures {
        let messages = capture.drain_to_vec().unwrap();
        if capture.channel() == "wire" {
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].0, header);
            assert_eq!(messages[1].0.batch_index, 4);
        } else {
            assert_eq!(
                Value::deserialize(&callback::loggable::LogSerializer::Json, &messages[0].1)
                    .unwrap()
                    .0,
                30
            );
        }
    }
}

#[test]
fn replay_planning_rejects_missing_and_contextual_decoders_without_mutating_publishers() {
    struct Consumer;
    #[callback]
    impl Consumer {
        fn run(
            &self,
            #[cfw(capacity = 4, trigger = true)] input: InputSpan<Value>,
            #[cfw(capacity = 4, trigger = true)] opaque: InputSpan<Hidden>,
            #[cfw(capacity = 4, trigger = true)] contextual: InputSpan<Contextual>,
        ) {
            let _ = (input, opaque, contextual);
        }
    }
    let mut plan = GraphPlan::default();
    CallbackRegistration::new("consumer", Consumer, CallbackSchedule::input_triggered())
        .register(&mut plan)
        .unwrap();
    assert_eq!(plan.replayable_channels().collect::<Vec<_>>(), ["input"]);
    assert_eq!(
        plan.loggable_channels().collect::<Vec<_>>(),
        ["contextual", "input"]
    );
    for channel in [
        "opaque",
        "contextual",
        "missing",
        callback::execution_log_schema::EXECUTION_LOG_CHANNEL,
    ] {
        assert!(
            GraphReplayPlan::declare(&mut plan, ["input", channel], &ReplayOptions::new(1))
                .is_err()
        );
    }
    assert!(GraphReplayPlan::declare(&mut plan, ["input"], &ReplayOptions::new(0)).is_err());
    let key = plan.native::<Value>("input").unwrap().publisher(1);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    assert_eq!(
        bindings
            .native::<Value>("input")
            .unwrap()
            .take_publisher(&key)
            .unwrap()
            .publisher_index(),
        0
    );
}

#[cfg(feature = "serde")]
#[test]
fn log_driven_source_selection_carries_exclusions_into_replay_feed() {
    use logging::{OwnedLogEntry, SortedLogStreamReader};
    use std::collections::HashMap;
    let mut plan = GraphPlan::default();
    CallbackRegistration::new("sum", Sum, CallbackSchedule::input_triggered())
        .register(&mut plan)
        .unwrap();
    let header = callback::message::MessageHeader {
        published_at: FrameworkTime::from_nanos(5),
        publisher_index: 2,
        batch_index: 1,
    };
    let reader = SortedLogStreamReader::from_entries(
        vec![
            OwnedLogEntry {
                channel_name: "input".into(),
                header,
                serialized_body: 42_u64.to_le_bytes().to_vec(),
            },
            OwnedLogEntry {
                channel_name: "excluded".into(),
                header,
                serialized_body: vec![],
            },
        ],
        HashMap::new(),
    )
    .unwrap();
    let replay = GraphReplayPlan::from_log(
        &mut plan,
        &reader,
        &ReplayOptions::new(1).exclude("excluded"),
    )
    .unwrap();
    assert_eq!(replay.channels(), ["input"]);
    let captures =
        GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(1).exclude("summary")).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut captures = captures.bind(&bindings).unwrap();
    let mut feed = replay.bind_feed(&bindings, reader).unwrap();
    feed.inject_due_while(header.published_at, || true).unwrap();
    assert!(feed.exhausted());
    assert_eq!(
        captures[0].drain_to_vec().unwrap(),
        [(header, 42_u64.to_le_bytes().to_vec())]
    );
}

#[cfg(feature = "serde")]
#[test]
fn log_driven_planning_rejects_incomplete_logs_before_allocating_sources() {
    let mut plan = GraphPlan::default();
    plan.native::<Value>("data").unwrap();
    plan.register_replay_native::<Value>("data").unwrap();
    let reader = logging::SortedLogStreamReader::from_entries(
        vec![],
        std::collections::HashMap::from([(
            logging::incompleteness::RECORDING_INCOMPLETENESS_ARTIFACT.into(),
            b"null".to_vec(),
        )]),
    )
    .unwrap();
    assert!(
        matches!(GraphReplayPlan::from_log(&mut plan, &reader, &ReplayOptions::new(1)), Err(e) if e.to_string().contains("incomplete"))
    );
}

#[cfg(feature = "serde")]
#[test]
fn serde_payloads_are_discovered_without_explicit_codec_registration() {
    struct SerdeSource;
    #[callback]
    impl SerdeSource {
        fn run(&self, output: Output<u64>) {
            output.write(42).send();
        }
    }
    let mut plan = GraphPlan::default();
    CallbackRegistration::new("serde", SerdeSource, CallbackSchedule::input_triggered())
        .register(&mut plan)
        .unwrap();
    let captures = GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(1)).unwrap();
    assert_eq!(captures.channels(), ["output"]);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut captures = captures.bind(&bindings).unwrap();
    let mut graph = storage.build_with(&bindings).unwrap();
    graph.configure_schedules(|_, schedule| {
        *schedule = CallbackSchedule::on_start().with_execution_duration(std::time::Duration::ZERO);
    });
    testing::UnitTestExecutor::new_with_graph(graph, Default::default())
        .run_until_idle(8)
        .unwrap();
    assert_eq!(captures[0].drain_to_vec().unwrap()[0].1, b"42");
}

#[cfg(feature = "serde")]
#[test]
fn automatic_captures_populate_session_descriptor_and_persist_overflow() {
    use logging::{ExecutionLogOptions, ExecutionLogPlan, LogFileWriter, LoggingScope};
    use std::sync::{Arc, Mutex};
    type Messages = Arc<Mutex<Vec<(String, callback::message::MessageHeader, Vec<u8>)>>>;
    type Artifacts = Arc<Mutex<Vec<(String, Vec<u8>)>>>;
    #[derive(Clone, Default)]
    struct Bytes {
        messages: Messages,
        artifacts: Artifacts,
    }
    impl LogFileWriter for Bytes {
        fn store_message(
            &mut self,
            channel_name: &str,
            header: &callback::message::MessageHeader,
            body: &[u8],
        ) -> Result<(), logging::BoxedLogError> {
            self.messages
                .lock()
                .unwrap()
                .push((channel_name.into(), *header, body.to_vec()));
            Ok(())
        }
        fn write_artifact(
            &mut self,
            name: &str,
            body: &[u8],
        ) -> Result<(), logging::BoxedLogError> {
            self.artifacts
                .lock()
                .unwrap()
                .push((name.into(), body.to_vec()));
            Ok(())
        }
    }
    for capacity in [1, 2] {
        let mut plan = GraphPlan::default();
        CallbackRegistration::new("source", Source(5), CallbackSchedule::input_triggered())
            .register(&mut plan)
            .unwrap();
        let captures =
            GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(capacity).triggering(true))
                .unwrap();
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let graph = storage.build_with(&bindings).unwrap();
        let captures = captures.bind(&bindings).unwrap();
        let bytes = Bytes::default();
        let logger = LoggingScope::new(bytes.clone(), captures, 1);
        let status = logger.status();
        let callback_names = logger.callback_names();
        let log_plan = ExecutionLogPlan::for_graph_with_planned_callbacks(
            &graph,
            ExecutionLogOptions::new(8),
            &callback_names,
        )
        .unwrap();
        let log_storage = log_plan.allocate().unwrap();
        let bound = log_storage.bind().unwrap();
        let logger = logger.with_execution_log_bound(bound).unwrap();
        let mut graph = logger.attach_simulation(graph).unwrap();
        graph.configure_schedules(|_, schedule| {
            *schedule =
                CallbackSchedule::on_start().with_execution_duration(std::time::Duration::ZERO);
        });
        let mut executor = testing::UnitTestExecutor::new_with_graph(graph, Default::default());
        executor.run_until_idle(8).unwrap();
        drop(executor);
        assert_eq!(status.errors().is_empty(), capacity == 2);
        let artifacts = bytes.artifacts.lock().unwrap();
        let descriptor_bytes = artifacts
            .iter()
            .find(|(name, _)| {
                name == callback::execution_log_schema::EXECUTION_LOG_DESCRIPTOR_ARTIFACT
            })
            .map(|(_, body)| body.as_slice())
            .unwrap();
        let descriptor: callback::execution_log_schema::ExecutionDescriptor =
            serde_json::from_slice(descriptor_bytes).unwrap();
        assert_eq!(descriptor.logged_channels, ["output"]);
        assert_eq!(
            artifacts
                .iter()
                .any(|(name, _)| name
                    == logging::incompleteness::RECORDING_INCOMPLETENESS_ARTIFACT),
            capacity == 1
        );
    }
}
