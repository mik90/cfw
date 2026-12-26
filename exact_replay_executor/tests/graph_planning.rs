use callback::callback;
use callback::loggable::Loggable;
use callback::{InputSpan, Output, OutputSpan, time::FrameworkTime};
use callback_graph::{CallbackRegistration, CallbackSchedule, GraphPlan};
use exact_replay_executor::{ExactReplayExecutor, ExactReplayPlan, OutputCapture, ReplayLog};
use logging::{
    CaptureOptions, ExecutionLogOptions, ExecutionLogPlan, GraphCapturePlan, LoggingScope,
};
use std::{
    io::Write,
    sync::{Arc, Mutex},
};
type SourcePtr<'a, T> = callback::ArenaReaderPtr<'a, callback::message::Message<T>>;

#[derive(Clone, Default)]
struct Bytes(Arc<Mutex<Vec<u8>>>);
impl Write for Bytes {
    fn write(&mut self, value: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(value);
        Ok(value.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Value(u64);
struct Source(u64);
#[callback]
impl Source {
    fn run(&mut self, #[cfw(capacity = 2)] output: OutputSpan<Value>) {
        let a = output.take_entry(Value(self.0)).unwrap();
        let b = output.take_entry(Value(self.0 + 1)).unwrap();
        b.send();
        a.send();
        self.0 += 2;
    }
}
struct Sum;
#[callback]
impl Sum {
    fn run(
        &self,
        #[cfw(capacity = 4, trigger = true)] first: InputSpan<Value>,
        #[cfw(capacity = 2, trigger = true)] second: InputSpan<Value>,
        output: Output<u64>,
    ) {
        output
            .write(
                first.inputs().map(|m| m.message.0).sum::<u64>()
                    + second.inputs().map(|m| m.message.0).sum::<u64>(),
            )
            .send();
    }
}
fn source(plan: &mut GraphPlan, name: &str, value: u64) {
    let mut registration =
        CallbackRegistration::new(name, Source(value), CallbackSchedule::input_triggered());
    registration.output_channel("output", "shared");
    registration.register(plan).unwrap()
}
fn sum(plan: &mut GraphPlan) {
    let mut registration =
        CallbackRegistration::new("sum", Sum, CallbackSchedule::input_triggered());
    registration
        .input_channel("first", "shared")
        .input_channel("second", "shared");
    registration.register(plan).unwrap()
}
fn recorded(logged: bool) -> ReplayLog {
    let bytes = Bytes::default();
    {
        let mut plan = GraphPlan::default();
        source(&mut plan, "a", 10);
        source(&mut plan, "b", 20);
        sum(&mut plan);
        let options = if logged {
            CaptureOptions::new(8)
        } else {
            CaptureOptions::new(8).exclude("shared")
        };
        let capture = GraphCapturePlan::declare(&mut plan, &options).unwrap();
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let graph = storage.build_with(&bindings).unwrap();
        let log_plan = ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(6)).unwrap();
        let log_storage = log_plan.allocate().unwrap();
        let (mut graph, metadata, log_captures) = log_storage.attach(graph).unwrap();
        graph.configure_schedules(|_, schedule| {
            *schedule = CallbackSchedule {
                run_on_start: true,
                ..CallbackSchedule::periodic(std::time::Duration::from_nanos(10))
                    .with_execution_duration(std::time::Duration::ZERO)
            };
        });
        let mut graph = testing::UnitTestExecutor::new_with_graph(graph, Default::default());
        let mut captures = capture.bind(&bindings).unwrap();
        captures.extend(log_captures);
        let session = LoggingScope::new(
            logging::log_file_json::JsonLogFileWriter::new(bytes.clone()),
            captures,
            1,
        )
        .with_execution_log(metadata)
        .unwrap();
        graph.run_until(FrameworkTime::from_nanos(11), 32).unwrap();
        session.finish().unwrap();
    }
    ReplayLog::from_reader(
        &logging::log_file_json::JsonLogFileReader::from_reader(bytes.0.lock().unwrap().as_slice())
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn automatic_exact_bindings_restore_distinct_windows_and_reordered_publishers() {
    for logged in [false, true] {
        let log = recorded(logged);
        let mut plan = GraphPlan::default();
        sum(&mut plan);
        source(&mut plan, "b", 20);
        source(&mut plan, "a", 10);
        let cache = ExactReplayPlan::source_cache::<Value>(&mut plan, &log, "shared").unwrap();
        let replay = ExactReplayPlan::declare(&mut plan, &log).unwrap();
        assert!(ExactReplayPlan::declare(&mut plan, &log).is_err());
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let mut replay = replay.bind(&bindings).unwrap();
        let cache = cache.bind(&bindings, &mut replay).unwrap();
        let report = ExactReplayExecutor::new(storage.build_with(&bindings).unwrap(), log, replay)
            .unwrap()
            .run()
            .unwrap();
        assert!(report.is_exact(), "{report:?}");
        assert_eq!(report.consumed_executions(), 6);
        let forwarded = callback::Forwarded::<bool,SourcePtr<'_,Value>>::deserialize_with_ctx(&callback::loggable::LogSerializer::Json, &serde_json::to_vec(&serde_json::json!([
            true, [["source", { "published_at": { "nanoseconds": 0 }, "publisher_index": 0, "batch_index": 0 }]]
        ])).unwrap(), &cache).unwrap();
        assert_eq!(forwarded.forwarded_messages.message.0, 11);
    }
}

#[test]
fn mismatched_layout_is_rejected_before_hydration_publishers_are_declared() {
    let log = recorded(true);
    let mut plan = GraphPlan::default();
    source(&mut plan, "a", 10);
    source(&mut plan, "b", 20);
    let mut registration =
        CallbackRegistration::new("sum", Sum, CallbackSchedule::input_triggered());
    registration
        .input_channel("first", "shared")
        .input_channel("second", "wrong");
    registration.register(&mut plan).unwrap();
    assert!(ExactReplayPlan::declare(&mut plan, &log).is_err());
    let key = plan.native::<Value>("shared").unwrap().publisher(1);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    assert_eq!(
        bindings
            .native::<Value>("shared")
            .unwrap()
            .take_publisher(&key)
            .unwrap()
            .publisher_index(),
        2
    );
}

#[test]
fn explicit_custom_endpoints_can_be_combined_with_automatic_bindings() {
    use exact_replay_executor::{ExplicitReplayEndpoint, ReplayInputPlan};
    let log = recorded(true);
    let mut plan = GraphPlan::default();
    source(&mut plan, "a", 10);
    source(&mut plan, "b", 20);
    sum(&mut plan);
    assert!(plan.native_input_key::<u64>("sum", 1).is_err());
    let input_key = plan.native_input_key::<Value>("sum", 1).unwrap();
    let output_key = plan.native_output_key::<Value>("a", 0).unwrap();
    assert!(
        ExactReplayPlan::declare_with_explicit(
            &mut plan,
            &log,
            &std::collections::BTreeSet::from([ExplicitReplayEndpoint::input("missing", 0)])
        )
        .is_err()
    );
    let explicit = std::collections::BTreeSet::from([
        ExplicitReplayEndpoint::input("sum", 1),
        ExplicitReplayEndpoint::output("a", 0),
    ]);
    let manual =
        ReplayInputPlan::declare(plan.native::<Value>("shared").unwrap(), &input_key).unwrap();
    let automatic = ExactReplayPlan::declare_with_explicit(&mut plan, &log, &explicit).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut replay = automatic.bind(&bindings).unwrap();
    replay
        .add_input(
            "sum",
            1,
            manual
                .bind_with_decoder(bindings.native::<Value>("shared").unwrap(), |bytes| {
                    Ok(serde_json::from_slice(bytes)?)
                })
                .unwrap(),
        )
        .unwrap();
    replay
        .add_output(
            "a",
            0,
            bindings
                .native::<Value>("shared")
                .unwrap()
                .configure_publisher(&output_key, |publisher| OutputCapture::native(publisher, 2))
                .unwrap(),
        )
        .unwrap();
    assert!(
        ExactReplayExecutor::new(storage.build_with(&bindings).unwrap(), log, replay)
            .unwrap()
            .run()
            .unwrap()
            .is_exact()
    );
}

struct Contextual(u64);

#[derive(callback::ForwardedSources)]
struct PairSources<'s> {
    left: callback::ArenaReaderPtr<'s, callback::message::Message<u64>>,
    right: callback::ArenaReaderPtr<'s, callback::message::Message<u32>>,
}
struct PairProducer;
#[callback]
impl PairProducer {
    fn run(&self, left: Output<u64>, right: Output<u32>) {
        left.write(7).send();
        right.write(5).send();
    }
}
struct PairForward;
#[callback]
impl PairForward {
    fn run<'s>(
        &self,
        #[cfw(trigger = true)] mut left: callback::RequiredInput<
            '_,
            's,
            u64,
            callback::Forwardable,
        >,
        #[cfw(trigger = true)] mut right: callback::RequiredInput<
            '_,
            's,
            u32,
            callback::Forwardable,
        >,
        #[cfw(forwards(left = left, right = right))] pair: callback::Output<
            '_,
            's,
            callback::Forwarded<bool, PairSources<'s>>,
        >,
    ) {
        pair.write(callback::Forwarded::new(
            true,
            PairSources {
                left: left.forward().unwrap(),
                right: right.forward().unwrap(),
            },
        ))
        .send();
    }
}
struct PairSink;
#[callback]
impl PairSink {
    fn run<'s>(
        &self,
        #[cfw(trigger = true)] pair: callback::RequiredInput<
            '_,
            's,
            callback::Forwarded<bool, PairSources<'s>>,
        >,
        result: Output<u64>,
    ) {
        result
            .write(
                pair.forwarded_messages.left.message
                    + u64::from(pair.forwarded_messages.right.message),
            )
            .send();
    }
}
fn pair_callbacks(plan: &mut GraphPlan, reverse: bool) {
    let mut callbacks = vec![
        CallbackRegistration::new(
            "producer",
            PairProducer,
            CallbackSchedule::input_triggered(),
        ),
        CallbackRegistration::new("forward", PairForward, CallbackSchedule::input_triggered()),
        CallbackRegistration::new("sink", PairSink, CallbackSchedule::input_triggered()),
    ];
    if reverse {
        callbacks.reverse();
    }
    for callback in callbacks {
        callback.register(plan).unwrap();
    }
}
#[test]
fn heterogeneous_bundles_replay_logged_and_reproduced_sources() {
    use callback::loggable::Loggable;
    use exact_replay_executor::{BundleReplayInputPlan, ExplicitReplayEndpoint};
    for logged in [false, true] {
        let bytes = Bytes::default();
        {
            let mut plan = GraphPlan::default();
            pair_callbacks(&mut plan, false);
            let options = if logged {
                CaptureOptions::new(16)
            } else {
                CaptureOptions::new(16).exclude("left").exclude("right")
            };
            let capture = GraphCapturePlan::declare(&mut plan, &options).unwrap();
            let storage = plan.allocate().unwrap();
            let bindings = storage.bind().unwrap();
            let graph = storage.build_with(&bindings).unwrap();
            let log_plan =
                ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(12)).unwrap();
            let log_storage = log_plan.allocate().unwrap();
            let (mut graph, metadata, log_captures) = log_storage.attach(graph).unwrap();
            graph.configure_schedules(|_, schedule| {
                *schedule = CallbackSchedule {
                    run_on_start: true,
                    ..CallbackSchedule::periodic(std::time::Duration::from_nanos(1))
                        .with_execution_duration(std::time::Duration::ZERO)
                };
            });
            let mut graph = testing::UnitTestExecutor::new_with_graph(graph, Default::default());
            let mut captures = capture.bind(&bindings).unwrap();
            captures.extend(log_captures);
            let session = LoggingScope::new(
                logging::log_file_json::JsonLogFileWriter::new(bytes.clone()),
                captures,
                1,
            )
            .with_execution_log(metadata)
            .unwrap();
            graph.run_until(FrameworkTime::from_nanos(4), 32).unwrap();
            session.finish().unwrap();
        }
        let log = ReplayLog::from_reader(
            &logging::log_file_json::JsonLogFileReader::from_reader(
                bytes.0.lock().unwrap().as_slice(),
            )
            .unwrap(),
        )
        .unwrap();
        let mut plan = GraphPlan::default();
        pair_callbacks(&mut plan, true);
        let left = ExactReplayPlan::source_cache::<u64>(&mut plan, &log, "left").unwrap();
        let right = ExactReplayPlan::source_cache::<u32>(&mut plan, &log, "right").unwrap();
        let key = plan
            .bundle_input_key::<bool, PairSources<'static>>("sink", 0)
            .unwrap();
        let manual = BundleReplayInputPlan::<bool, PairSources<'static>>::declare(
            plan.bundle::<bool, PairSources<'static>>("pair").unwrap(),
            &key,
        )
        .unwrap();
        let automatic = ExactReplayPlan::declare_with_explicit(
            &mut plan,
            &log,
            &std::collections::BTreeSet::from([ExplicitReplayEndpoint::input("sink", 0)]),
        )
        .unwrap();
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let mut replay = automatic.bind(&bindings).unwrap();
        let left = left.bind(&bindings, &mut replay).unwrap();
        let right = right.bind(&bindings, &mut replay).unwrap();
        replay
            .add_input(
                "sink",
                0,
                manual
                    .bind_with_decoder(
                        bindings
                            .bundle::<bool, PairSources<'static>>("pair")
                            .unwrap(),
                        move |bytes| {
                            callback::Forwarded::<bool, PairSources<'_>>::deserialize_with_ctx(
                                &callback::loggable::LogSerializer::Json,
                                bytes,
                                (&left, &right),
                            )
                        },
                    )
                    .unwrap(),
            )
            .unwrap();
        assert!(
            ExactReplayExecutor::new(storage.build_with(&bindings).unwrap(), log, replay)
                .unwrap()
                .run()
                .unwrap()
                .is_exact()
        );
    }
}
struct ForwardSource(u64);
#[callback]
impl ForwardSource {
    fn run(&mut self, output: Output<u64>) {
        output.write(self.0).send();
        self.0 += 1;
    }
}
struct ForwardCallback;
#[callback]
impl ForwardCallback {
    fn run<'graph_storage>(
        &self,
        #[cfw(trigger = true)] mut input: callback::Input<
            '_,
            'graph_storage,
            u64,
            callback::Forwardable,
        >,
        #[cfw(capacity = 1, forwards(source = input))] output: OutputSpan<
            '_,
            'graph_storage,
            callback::Forwarded<bool, SourcePtr<'graph_storage, u64>>,
        >,
    ) {
        for source in input.drain() {
            output
                .take_entry(callback::Forwarded::new(true, source))
                .unwrap()
                .send();
        }
    }
}
struct ForwardSink;
#[callback]
impl ForwardSink {
    fn run<'graph_storage>(
        &self,
        #[cfw(trigger = true)] mut input: callback::Input<
            '_,
            'graph_storage,
            callback::Forwarded<bool, SourcePtr<'graph_storage, u64>>,
        >,
        #[cfw(capacity = 1)] output: OutputSpan<u64>,
    ) {
        for forwarded in input.drain() {
            output
                .take_entry(forwarded.message.forwarded_messages.message + 1)
                .unwrap()
                .send();
        }
    }
}
fn forwarding_callbacks(plan: &mut GraphPlan, reverse: bool) {
    let mut source = CallbackRegistration::new(
        "source",
        ForwardSource(10),
        CallbackSchedule::input_triggered(),
    );
    source.output_channel("output", "source-values");
    let mut forward = CallbackRegistration::new(
        "forward",
        ForwardCallback,
        CallbackSchedule::input_triggered(),
    );
    forward
        .input_channel("input", "source-values")
        .output_channel("output", "forwarded");
    let mut sink =
        CallbackRegistration::new("sink", ForwardSink, CallbackSchedule::input_triggered());
    sink.input_channel("input", "forwarded")
        .output_channel("output", "result");
    let callbacks = if reverse {
        vec![sink, forward, source]
    } else {
        vec![source, forward, sink]
    };
    for callback in callbacks {
        callback.register(plan).unwrap();
    }
}
#[test]
fn borrowed_forwarding_replays_logged_and_reproduced_source_caches() {
    use exact_replay_executor::{BundleReplayInputPlan, ExplicitReplayEndpoint};
    for logged in [false, true] {
        let bytes = Bytes::default();
        {
            let mut plan = GraphPlan::default();
            forwarding_callbacks(&mut plan, false);
            let options = if logged {
                CaptureOptions::new(8)
            } else {
                CaptureOptions::new(8).exclude("source-values")
            };
            let capture = GraphCapturePlan::declare(&mut plan, &options).unwrap();
            let storage = plan.allocate().unwrap();
            let bindings = storage.bind().unwrap();
            let graph = storage.build_with(&bindings).unwrap();
            let log_plan =
                ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(9)).unwrap();
            let log_storage = log_plan.allocate().unwrap();
            let (mut graph, metadata, log_captures) = log_storage.attach(graph).unwrap();
            graph.configure_schedules(|_, schedule| {
                *schedule = CallbackSchedule {
                    run_on_start: true,
                    ..CallbackSchedule::periodic(std::time::Duration::from_nanos(1))
                        .with_execution_duration(std::time::Duration::ZERO)
                };
            });
            let mut graph = testing::UnitTestExecutor::new_with_graph(graph, Default::default());
            let mut captures = capture.bind(&bindings).unwrap();
            captures.extend(log_captures);
            let log = LoggingScope::new(
                logging::log_file_json::JsonLogFileWriter::new(bytes.clone()),
                captures,
                1,
            )
            .with_execution_log(metadata)
            .unwrap();
            graph.run_until(FrameworkTime::from_nanos(3), 32).unwrap();
            log.finish().unwrap();
        }
        let log = ReplayLog::from_reader(
            &logging::log_file_json::JsonLogFileReader::from_reader(
                bytes.0.lock().unwrap().as_slice(),
            )
            .unwrap(),
        )
        .unwrap();
        let mut plan = GraphPlan::default();
        forwarding_callbacks(&mut plan, true);
        let cache = ExactReplayPlan::source_cache::<u64>(&mut plan, &log, "source-values").unwrap();
        let input = plan
            .bundle_input_key::<bool, SourcePtr<'static, u64>>("sink", 0)
            .unwrap();
        let manual = BundleReplayInputPlan::<bool, SourcePtr<'static, u64>>::declare(
            plan.bundle::<bool, SourcePtr<'static, u64>>("forwarded")
                .unwrap(),
            &input,
        )
        .unwrap();
        let automatic = ExactReplayPlan::declare_with_explicit(
            &mut plan,
            &log,
            &std::collections::BTreeSet::from([ExplicitReplayEndpoint::input("sink", 0)]),
        )
        .unwrap();
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let mut replay = automatic.bind(&bindings).unwrap();
        let cache = cache.bind(&bindings, &mut replay).unwrap();
        replay
            .add_input(
                "sink",
                0,
                manual
                    .bind_with_decoder(
                        bindings
                            .bundle::<bool, SourcePtr<'static, u64>>("forwarded")
                            .unwrap(),
                        move |bytes| {
                            callback::Forwarded::<bool, SourcePtr<'_, u64>>::deserialize_with_ctx(
                                &callback::loggable::LogSerializer::Json,
                                bytes,
                                &cache,
                            )
                        },
                    )
                    .unwrap(),
            )
            .unwrap();
        assert!(
            ExactReplayExecutor::new(storage.build_with(&bindings).unwrap(), log, replay)
                .unwrap()
                .run()
                .unwrap()
                .is_exact()
        );
    }
}
impl callback::loggable::Loggable for Contextual {
    type Context<'a> = &'a u64;
    fn serialize(
        &self,
        _serializer: &callback::loggable::LogSerializer,
        writer: &mut dyn Write,
    ) -> Result<(), callback::loggable::SerializeError> {
        write!(writer, "{}", self.0)?;
        Ok(())
    }
    fn deserialize_with_ctx<'a>(
        _serializer: &callback::loggable::LogSerializer,
        _: &[u8],
        value: &'a u64,
    ) -> Result<Self, callback::loggable::DeserializeError>
    where
        Self: 'a,
    {
        Ok(Self(*value))
    }
}
struct ContextualSource;
#[callback]
impl ContextualSource {
    fn run(&self, output: Output<Contextual>) {
        output.write(Contextual(42)).send();
    }
}
#[test]
fn contextual_output_capture_does_not_require_a_context_free_decoder() {
    let bytes = Bytes::default();
    {
        let mut plan = GraphPlan::default();
        CallbackRegistration::new(
            "source",
            ContextualSource,
            CallbackSchedule::input_triggered(),
        )
        .register(&mut plan)
        .unwrap();
        assert!(plan.replayable_channels().next().is_none());
        let capture = GraphCapturePlan::declare(&mut plan, &CaptureOptions::new(1)).unwrap();
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let graph = storage.build_with(&bindings).unwrap();
        let log_plan = ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(1)).unwrap();
        let log_storage = log_plan.allocate().unwrap();
        let (mut graph, metadata, log_captures) = log_storage.attach(graph).unwrap();
        graph.configure_schedules(|_, schedule| {
            *schedule =
                CallbackSchedule::on_start().with_execution_duration(std::time::Duration::ZERO);
        });
        let mut graph = testing::UnitTestExecutor::new_with_graph(graph, Default::default());
        let mut captures = capture.bind(&bindings).unwrap();
        captures.extend(log_captures);
        let session = LoggingScope::new(
            logging::log_file_json::JsonLogFileWriter::new(bytes.clone()),
            captures,
            1,
        )
        .with_execution_log(metadata)
        .unwrap();
        graph.run_until_idle(8).unwrap();
        session.finish().unwrap();
    }
    let log = ReplayLog::from_reader(
        &logging::log_file_json::JsonLogFileReader::from_reader(bytes.0.lock().unwrap().as_slice())
            .unwrap(),
    )
    .unwrap();
    let mut plan = GraphPlan::default();
    CallbackRegistration::new(
        "source",
        ContextualSource,
        CallbackSchedule::input_triggered(),
    )
    .register(&mut plan)
    .unwrap();
    let replay = ExactReplayPlan::declare(&mut plan, &log).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let replay = replay.bind(&bindings).unwrap();
    assert!(
        ExactReplayExecutor::new(storage.build_with(&bindings).unwrap(), log, replay)
            .unwrap()
            .run()
            .unwrap()
            .is_exact()
    );
}
