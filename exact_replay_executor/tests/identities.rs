use callback::callback;
use callback::loggable::{LogSerializer, Loggable};
use callback::{ChannelPlan, Forwarded, Input, InputSpan, Output, OutputSpan, time::FrameworkTime};
use callback_graph::GraphBuilder;
use exact_replay_executor::{
    ExactReplayExecutor, OutputCapture, ReplayBindings, ReplayInputPlan, ReplayLog, SourceCachePlan,
};
use logging::{CapturePlan, ExecutionLogOptions, ExecutionLogPlan, LoggingScope};
use std::{
    io::Write,
    sync::{Arc, Mutex},
};
type SourcePtr<'a> = callback::ArenaReaderPtr<'a, callback::message::Message<Value>>;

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

#[derive(serde::Serialize, serde::Deserialize)]
struct Value(u64);
struct Source(u64);
#[callback]
impl Source {
    fn run(&mut self, #[cfw(capacity = 2)] output: OutputSpan<Value>) {
        let first = output.take_entry(Value(self.0)).unwrap();
        let second = output.take_entry(Value(self.0 + 1)).unwrap();
        second.send();
        first.send();
        self.0 += 2;
    }
}
struct Forward;
#[callback]
impl Forward {
    fn run<'graph_storage>(
        &self,
        #[cfw(capacity = 8, trigger = true)] mut input: Input<
            '_,
            'graph_storage,
            Value,
            callback::Forwardable,
        >,
        #[cfw(capacity = 4, forwards(source = input))] output: OutputSpan<
            '_,
            'graph_storage,
            Forwarded<bool, SourcePtr<'graph_storage>>,
        >,
    ) {
        for value in input.drain() {
            output
                .take_entry(Forwarded::new(true, value))
                .unwrap()
                .send();
        }
    }
}
struct Observe;
#[callback]
impl Observe {
    fn run(
        &self,
        #[cfw(capacity = 8, trigger = true)] input: InputSpan<Value>,
        output: Output<Vec<u64>>,
    ) {
        output
            .write(input.inputs().map(|m| m.message.0).collect())
            .send();
    }
}
struct Consume;
#[callback]
impl Consume {
    fn run(
        &self,
        #[cfw(capacity = 8, trigger = true)] input: InputSpan<Forwarded<bool, SourcePtr<'_>>>,
        output: Output<Vec<u64>>,
    ) {
        output
            .write(
                input
                    .inputs()
                    .map(|m| m.message.forwarded_messages.message.0)
                    .collect(),
            )
            .send();
    }
}

fn replay_batches(logged_source: bool, logged_forward: bool) {
    replay_batches_with(logged_source, logged_forward, LogSerializer::Json);
    replay_batches_with(logged_source, logged_forward, LogSerializer::Postcard);
}

fn replay_batches_with(logged_source: bool, logged_forward: bool, serializer: LogSerializer) {
    let bytes = Bytes::default();
    {
        let mut source = ChannelPlan::new("source");
        let mut forward = ChannelPlan::new("forward");
        let mut observed = ChannelPlan::new("observed");
        let mut result = ChannelPlan::new("result");
        let a = Source::declare(&mut source).unwrap();
        let b = Source::declare(&mut source).unwrap();
        let f = Forward::declare(&mut source, &mut forward).unwrap();
        let o = Observe::declare(&mut source, &mut observed).unwrap();
        let c = Consume::declare(&mut forward, &mut result).unwrap();
        for key in [a.output_key(), b.output_key()] {
            source.reserve_retained(key, 8).unwrap();
        }
        let source_log = logged_source.then(|| CapturePlan::declare(&mut source, 8));
        let forward_log = logged_forward.then(|| CapturePlan::declare(&mut forward, 8));
        let observed_log = CapturePlan::declare(&mut observed, 2);
        let result_log = CapturePlan::declare(&mut result, 2);
        let storage = (
            source.allocate().unwrap(),
            forward.allocate().unwrap(),
            observed.allocate().unwrap(),
            result.allocate().unwrap(),
        );
        let source = storage.0.bind();
        let forward = storage.1.bind();
        let observed = storage.2.bind();
        let result = storage.3.bind();
        let mut graph = GraphBuilder::with_channel_names([
            storage.0.name(),
            storage.1.name(),
            storage.2.name(),
            storage.3.name(),
        ]);
        graph.add_callback("a", || Ok(Source(10).bind(a, &source)?));
        graph.add_callback("b", || Ok(Source(20).bind(b, &source)?));
        graph.add_callback("forward", || Ok(Forward.bind(f, &source, &forward)?));
        graph.add_callback("observe", || Ok(Observe.bind(o, &source, &observed)?));
        graph.add_callback("consume", || Ok(Consume.bind(c, &forward, &result)?));
        let graph = graph.build().unwrap();
        let log_plan = ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(10)).unwrap();
        let log_storage = log_plan.allocate().unwrap();
        let (mut graph, metadata, log_captures) = log_storage.attach(graph).unwrap();
        let descriptor = metadata.descriptor.clone();
        graph.configure_schedules(|name, schedule| {
            *schedule = if matches!(name, "a" | "b") {
                callback_graph::CallbackSchedule {
                    run_on_start: true,
                    ..callback_graph::CallbackSchedule::periodic(std::time::Duration::from_nanos(9))
                }
            } else {
                callback_graph::CallbackSchedule::input_triggered()
                    .in_pool(callback_graph::PoolIndex::new(1))
            }
            .with_execution_duration(std::time::Duration::from_nanos(1));
        });
        // Both sources publish at the same time. The downstream pool has room
        // for the forwarding/observation stage and its dependent consumer.
        let mut graph = testing::UnitTestExecutor::new_with_graph(
            graph,
            testing::UnitTestExecutorConfig {
                virtual_pool_threads: callback_graph::ThreadPoolConfigList::try_from([2, 3])
                    .unwrap(),
                ..Default::default()
            },
        );
        let mut captures = vec![
            observed_log.bind(&observed).unwrap(),
            result_log.bind(&result).unwrap(),
        ];
        if let Some(log) = source_log {
            captures.push(log.bind(&source).unwrap());
        }
        if let Some(log) = forward_log {
            captures.push(log.bind(&forward).unwrap());
        }
        captures.extend(log_captures);
        let session = match serializer {
            LogSerializer::Json => LoggingScope::new(
                logging::log_file_json::JsonLogFileWriter::new(bytes.clone()),
                captures,
                1,
            ),
            LogSerializer::Postcard => LoggingScope::new(
                logging::log_file_postcard::PostcardLogFileWriter::new(bytes.clone()),
                captures,
                1,
            )
            .with_serializer(serializer),
        }
        .with_execution_log(metadata)
        .unwrap();
        graph.run_until(FrameworkTime::from_nanos(11), 32).unwrap();
        assert_eq!(
            descriptor.callbacks[0].endpoints[0].publisher_index,
            Some(0)
        );
        assert_eq!(
            descriptor.callbacks[1].endpoints[0].publisher_index,
            Some(1)
        );
        session.finish().unwrap();
    }
    let bytes_guard = bytes.0.lock().unwrap();
    let reader: Box<dyn logging::LogFileReader> = match serializer {
        LogSerializer::Json => Box::new(
            logging::log_file_json::JsonLogFileReader::from_reader(bytes_guard.as_slice()).unwrap(),
        ),
        LogSerializer::Postcard => Box::new(
            logging::log_file_postcard::PostcardLogFileReader::from_reader(bytes_guard.as_slice())
                .unwrap(),
        ),
    };
    let log = ReplayLog::from_reader(reader.as_ref()).unwrap();
    drop(bytes_guard);
    assert_eq!(log.source_capacity("source"), 8);
    assert_eq!(log.source_capacity("forward"), 8);

    let mut source = ChannelPlan::new("source");
    let mut forward = ChannelPlan::new("forward");
    let mut observed = ChannelPlan::new("observed");
    let mut result = ChannelPlan::new("result");
    // Extra replay-only publishers and reversed declarations change storage indices.
    let reader_serializer = log.serializer();
    let cache = SourceCachePlan::declare(&mut source, log.source_capacity("source")).unwrap();
    let b = Source::declare(&mut source).unwrap();
    let a = Source::declare(&mut source).unwrap();
    let f = Forward::declare(&mut source, &mut forward).unwrap();
    let o = Observe::declare(&mut source, &mut observed).unwrap();
    let c = Consume::declare(&mut forward, &mut result).unwrap();
    let hydrate_f = ReplayInputPlan::declare(&mut source, f.input_key()).unwrap();
    let hydrate_o = ReplayInputPlan::declare(&mut source, o.input_key()).unwrap();
    let hydrate_c = ReplayInputPlan::declare(&mut forward, c.input_key()).unwrap();
    let storage = (
        source.allocate().unwrap(),
        forward.allocate().unwrap(),
        observed.allocate().unwrap(),
        result.allocate().unwrap(),
    );
    let source = storage.0.bind();
    let forward = storage.1.bind();
    let observed = storage.2.bind();
    let result = storage.3.bind();
    let cache = cache.bind(&source).unwrap();
    let captured_indices = Arc::new(Mutex::new(Vec::new()));
    let mut endpoints = ReplayBindings::new();
    let loader = cache.clone();
    endpoints
        .add_cache("source", move |serializer, h, b| {
            loader.load(serializer, h, b)
        })
        .unwrap();
    endpoints
        .add_input("forward", 0, hydrate_f.bind(&source).unwrap())
        .unwrap();
    endpoints
        .add_input("observe", 0, hydrate_o.bind(&source).unwrap())
        .unwrap();
    endpoints
        .add_input(
            "consume",
            0,
            hydrate_c
                .bind_with_decoder(&forward, move |bytes| {
                    Forwarded::<bool, SourcePtr<'_>>::deserialize_with_ctx(
                        &reader_serializer,
                        bytes,
                        &cache,
                    )
                })
                .unwrap(),
        )
        .unwrap();
    for (name, key) in [("a", a.output_key()), ("b", b.output_key())] {
        let indices = captured_indices.clone();
        endpoints
            .add_output(
                name,
                0,
                source
                    .configure_publisher(key, |p| {
                        p.observe(move |message| {
                            indices
                                .lock()
                                .unwrap()
                                .push((message.header.publisher_index, message.header.batch_index))
                        });
                        OutputCapture::native(p, 2)
                    })
                    .unwrap(),
            )
            .unwrap();
    }
    endpoints
        .add_output(
            "forward",
            0,
            forward
                .configure_publisher(f.output_key(), |p| OutputCapture::native(p, 4))
                .unwrap(),
        )
        .unwrap();
    endpoints
        .add_output(
            "observe",
            0,
            observed
                .configure_publisher(o.output_key(), |p| OutputCapture::native(p, 1))
                .unwrap(),
        )
        .unwrap();
    endpoints
        .add_output(
            "consume",
            0,
            result
                .configure_publisher(c.output_key(), |p| OutputCapture::native(p, 1))
                .unwrap(),
        )
        .unwrap();
    let mut graph = GraphBuilder::with_channel_names([
        storage.0.name(),
        storage.1.name(),
        storage.2.name(),
        storage.3.name(),
    ]);
    graph.add_callback("consume", || Ok(Consume.bind(c, &forward, &result)?));
    graph.add_callback("observe", || Ok(Observe.bind(o, &source, &observed)?));
    graph.add_callback("forward", || Ok(Forward.bind(f, &source, &forward)?));
    graph.add_callback("b", || Ok(Source(20).bind(b, &source)?));
    graph.add_callback("a", || Ok(Source(10).bind(a, &source)?));
    let report = ExactReplayExecutor::new(graph.build().unwrap(), log, endpoints)
        .unwrap()
        .run()
        .unwrap();
    assert!(report.is_exact(), "{report:?}");
    assert_eq!(report.consumed_executions(), 10);
    assert_eq!(
        *captured_indices.lock().unwrap(),
        [
            (2, 0),
            (2, 1),
            (1, 0),
            (1, 1),
            (2, 0),
            (2, 1),
            (1, 0),
            (1, 1)
        ]
    );
}

#[test]
fn same_timestamp_batches_with_logged_sources_and_forwards() {
    replay_batches(true, true);
}

#[test]
fn same_timestamp_batches_with_logged_sources_and_reproduced_forwards() {
    replay_batches(true, false);
}

#[test]
fn same_timestamp_batches_with_reproduced_sources_and_logged_forwards() {
    replay_batches(false, true);
}

#[test]
fn same_timestamp_batches_with_reproduced_sources_and_forwards() {
    replay_batches(false, false);
}
