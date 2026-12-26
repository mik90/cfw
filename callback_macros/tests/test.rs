use callback::time::FrameworkTime;
use callback::{
    ChannelPlan, Context, Input, InputSpan, LoanError, Output, OutputDefault, OutputSpan,
    RequiredInput, RequiredSpan,
};
use callback_graph::GraphBuilder;
use callback_macros::callback;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Increment;

#[callback]
impl Increment {
    fn run(
        &self,
        #[cfw(channel = "in", trigger = true)] mut input: RequiredInput<i32>,
        #[cfw(channel = "out")] mut output: OutputDefault<i32>,
        ctx: &Context,
    ) {
        assert_eq!(ctx.now(), FrameworkTime::from_nanos(10));
        *output = *input + 10;
        input.clear();
        output.send();
    }
}

#[test]
fn generated_callback_declares_then_binds_and_runs_with_executor_owned_io() {
    let mut input = ChannelPlan::new("in");
    let mut output = ChannelPlan::new("out");
    let declaration = Increment::declare(&mut input, &mut output).unwrap();
    let source_key = input.publisher(1);
    let capture_key = output.subscriber(1);
    let storage = (input.allocate().unwrap(), output.allocate().unwrap());
    let (mut graph, mut source, capture) = {
        let input = storage.0.bind();
        let output = storage.1.bind();
        let source = input.take_publisher(&source_key).unwrap();
        let capture = output.take_subscriber(&capture_key).unwrap();
        let mut builder = GraphBuilder::new();
        builder.add_callback("increment", || {
            Ok(Increment.bind(declaration, &input, &output)?)
        });
        let mut graph = builder.build().unwrap();
        graph.configure_schedules(|_, schedule| {
            *schedule = callback_graph::CallbackSchedule::on_start()
                .with_execution_duration(std::time::Duration::ZERO);
        });
        (
            testing::UnitTestExecutor::new_with_graph(
                graph,
                testing::UnitTestExecutorConfig {
                    start_time: FrameworkTime::from_nanos(10),
                    ..Default::default()
                },
            ),
            source,
            capture,
        )
    };
    let time = FrameworkTime::from_nanos(10);
    graph.run_until_idle(8).unwrap(); // Required input is empty; no output is loaned.
    capture.update();
    assert!(capture.input_forwardable().pop().is_none());
    source.publish(32).unwrap();
    source.flush(time);
    std::thread::scope(|scope| {
        scope
            .spawn(move || graph.run_until_idle(8).unwrap())
            .join()
            .unwrap();
    });
    capture.update();
    let retained = capture.input_forwardable().pop().unwrap();
    drop((source, capture));
    assert_eq!(retained.message, 42);
    assert_eq!(retained.header.published_at, time);
}

struct OptionalBatch {
    seen: Arc<std::sync::Mutex<Vec<u32>>>,
}
#[callback]
impl OptionalBatch {
    fn run(
        &mut self,
        #[cfw(channel = "in", capacity = 4, trigger = true)] input: callback::OptionalInput<u32>,
    ) {
        self.seen
            .lock()
            .unwrap()
            .push(*input.value().expect("optional input"));
    }
}

#[test]
fn optional_input_consumes_one_message_per_run() {
    use callback::Callback;
    use callback::execute_callback;

    let mut input = ChannelPlan::new("in");
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let declaration = OptionalBatch::declare(&mut input).unwrap();
    let source_key = input.publisher(4);
    let storage = input.allocate().unwrap();
    let bindings = storage.bind();
    let mut source = bindings.take_publisher(&source_key).unwrap();
    let mut callback = OptionalBatch { seen: seen.clone() }
        .bind(declaration, &bindings)
        .unwrap();

    for value in 1..=3 {
        source.publish(value).unwrap();
    }
    source.flush(FrameworkTime::from_nanos(1));
    let callback_name = Arc::new(callback::CallbackName::from("optional"));
    let channel_names = Default::default();
    let mut callback_names = callback::CallbackNameInterner::default();
    let callback_id = callback_names.intern(callback_name.as_str());
    let context = Context::new(
        FrameworkTime::from_nanos(2),
        &callback_name,
        callback_id,
        &channel_names,
        &callback_names,
        &callback::executor::NoopStopSignal,
    );
    while callback.has_pending_triggering_inputs() {
        assert!(execute_callback(&mut callback, &context).unwrap());
    }
    assert_eq!(*seen.lock().unwrap(), [1, 2, 3]);
}

#[test]
fn annotation_mismatch_is_reported_before_registering_any_ports() {
    let mut input = ChannelPlan::new("in");
    let mut output = ChannelPlan::new("wrong");
    let probe = input.publisher(1);
    let before = input.publisher_capacity(&probe).unwrap();
    let error = Increment::declare(&mut input, &mut output).err().unwrap();
    assert_eq!(error.field, "output");
    assert_eq!(error.expected, "out");
    assert_eq!(error.actual, "wrong");
    assert_eq!(input.publisher_capacity(&probe).unwrap(), before);
}

#[test]
fn arrival_after_input_snapshot_does_not_make_an_empty_required_view_ready() {
    struct LateArrival<C, F> {
        inner: C,
        publish: F,
    }
    impl<C: callback::Callback, F: FnMut() + Send> callback::Callback for LateArrival<C, F> {
        fn reset_inputs(&mut self) -> Result<(), callback::CallbackError> {
            self.inner.reset_inputs()
        }
        fn visit_messages(
            &self,
            phase: callback::MessagePhase,
            visit: &mut dyn FnMut(callback::execution_log_schema::LoggedMessage),
        ) {
            self.inner.visit_messages(phase, visit);
        }
        fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
            self.inner.set_waker(wake);
        }
        fn has_pending_triggering_inputs(&self) -> bool {
            self.inner.has_pending_triggering_inputs()
        }
        fn update_inputs(&mut self) {
            self.inner.update_inputs();
            (self.publish)();
        }
        fn required_inputs_available(&self) -> bool {
            self.inner.required_inputs_available()
        }
        fn required_inputs_ready(&self) -> bool {
            self.inner.required_inputs_ready()
        }
        fn visit_endpoints(&self, visitor: &mut dyn callback::CallbackEndpointVisitor) {
            self.inner.visit_endpoints(visitor);
        }
        fn run(&mut self, ctx: &Context) -> Result<(), LoanError> {
            self.inner.run(ctx)
        }
        fn finish_inputs(&mut self) {
            self.inner.finish_inputs();
        }
        fn flush_outputs(&mut self, time: FrameworkTime) {
            self.inner.flush_outputs(time);
        }
        fn discard_outputs(&mut self) {
            self.inner.discard_outputs();
        }
    }
    let mut input = ChannelPlan::new("in");
    let mut output = ChannelPlan::new("out");
    let declaration = Increment::declare(&mut input, &mut output).unwrap();
    let source_key = input.publisher(1);
    let capture_key = output.subscriber(1);
    let storage = (input.allocate().unwrap(), output.allocate().unwrap());
    let input = storage.0.bind();
    let output = storage.1.bind();
    let mut source = input.take_publisher(&source_key).unwrap();
    let capture = output.take_subscriber(&capture_key).unwrap();
    let mut callback = LateArrival {
        inner: Increment.bind(declaration, &input, &output).unwrap(),
        publish: move || {
            source.publish(32).unwrap();
            source.flush(FrameworkTime::from_nanos(0));
        },
    };
    let callback_name = Arc::new(callback::CallbackName::from("increment"));
    let channels = Default::default();
    let mut callbacks = callback::CallbackNameInterner::default();
    let callback_id = callbacks.intern(callback_name.as_str());
    let context = Context::new(
        FrameworkTime::from_nanos(10),
        &callback_name,
        callback_id,
        &channels,
        &callbacks,
        &callback::executor::NoopStopSignal,
    );
    assert!(!callback::execute_callback(&mut callback, &context).unwrap());
    assert!(callback::Callback::required_inputs_available(&callback));
    assert!(!callback::Callback::required_inputs_ready(&callback));
    assert!(callback::execute_callback(&mut callback, &context).unwrap());
    capture.update();
    assert_eq!(capture.input_forwardable().pop().unwrap().message, 42);
}

#[derive(Default)]
struct Counted(Option<Arc<AtomicUsize>>);
impl Drop for Counted {
    fn drop(&mut self) {
        if let Some(count) = &self.0 {
            count.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[test]
fn pending_outputs_are_discarded_on_error_and_panic() {
    let callback_name = Arc::new(callback::CallbackName::from("callback"));
    let mut callback_names = callback::CallbackNameInterner::default();
    let callback_id = callback_names.intern(callback_name.as_str());
    for panic in [false, true] {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut output = ChannelPlan::new("output");
        let publisher_key = output.publisher(1);
        let capture_key = output.subscriber(1);
        let storage = output.allocate().unwrap();
        let bindings = storage.bind();
        let capture = bindings.take_subscriber(&capture_key).unwrap();
        let mut callback = callback::testing::FakePublisherCallback {
            publisher: bindings.take_publisher(&publisher_key).unwrap(),
            body: Box::new({
                let drops = drops.clone();
                move |publisher: &mut callback::Publisher<'_, Counted>, _: &Context| {
                    publisher.publish(Counted(Some(drops.clone())))?;
                    assert!(!panic, "callback failed");
                    Err(LoanError::LoanCapacityReached)
                }
            }),
            ordinal: 0,
            panic_on_flush: false,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            callback::execute_callback(
                &mut callback,
                &Context::new(
                    FrameworkTime::from_nanos(0),
                    &callback_name,
                    callback_id,
                    &Default::default(),
                    &callback_names,
                    &callback::executor::NoopStopSignal,
                ),
            )
        }));
        if panic {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap(), Err(LoanError::LoanCapacityReached));
        }
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        capture.update();
        assert!(capture.input_forwardable().pop().is_none());
        // A second invocation also reaches user code; the pending loan was released.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            callback::execute_callback(
                &mut callback,
                &Context::new(
                    FrameworkTime::from_nanos(1),
                    &callback_name,
                    callback_id,
                    &Default::default(),
                    &callback_names,
                    &callback::executor::NoopStopSignal,
                ),
            )
        }));
        assert_eq!(drops.load(Ordering::Relaxed), 2);
    }
}

struct InPlace;

// Intentionally neither Clone nor Default: spans inspect/initialize real payloads.
struct SpanValue(u64);
struct SpanTransform {
    runs: usize,
}
#[callback]
impl SpanTransform {
    fn run(
        &mut self,
        #[cfw(
            channel = "span_in",
            capacity = 3,
            trigger = true,
            keep_across_runs = true
        )]
        mut input: InputSpan<SpanValue>,
        #[cfw(channel = "span_out", capacity = 3)] output: OutputSpan<SpanValue>,
    ) {
        self.runs += 1;
        if self.runs == 3 {
            assert!(input.is_empty());
            return;
        }
        assert_eq!(input.len(), 3);
        for _ in 0..2 {
            assert_eq!(
                input
                    .inputs()
                    .map(|m| (m.message.0, m.header.published_at.to_nanoseconds()))
                    .collect::<Vec<_>>(),
                [(5, 100), (7, 101), (11, 102)]
            );
        }
        let mut loans = Vec::new();
        for message in input.inputs() {
            let loan = output.take_entry_uninit().unwrap();
            loans.push(loan.write(SpanValue(message.message.0 * 2)));
        }
        assert!(output.take_entry_uninit().is_none());
        for loan in loans.into_iter().rev() {
            loan.send();
        }
        if self.runs == 2 {
            assert_eq!(input.drain().count(), 3);
        }
    }
}

#[test]
fn generated_input_and_output_spans_retain_inputs_and_commit_in_send_order() {
    let mut input = ChannelPlan::new("span_in");
    let mut output = ChannelPlan::new("span_out");
    let declaration = SpanTransform::declare(&mut input, &mut output).unwrap();
    let source_key = input.publisher(1);
    let capture_key = output.subscriber(3);
    let storage = (input.allocate().unwrap(), output.allocate().unwrap());
    let input = storage.0.bind();
    let output = storage.1.bind();
    let mut source = input.take_publisher(&source_key).unwrap();
    let capture = output.take_subscriber(&capture_key).unwrap();
    let mut graph = GraphBuilder::with_channel_names([storage.0.name(), storage.1.name()]);
    graph.add_callback("spans", || {
        Ok(SpanTransform { runs: 0 }.bind(declaration, &input, &output)?)
    });
    let mut graph = graph.build().unwrap();
    graph.configure_schedules(|_, schedule| {
        *schedule = callback_graph::CallbackSchedule::periodic(std::time::Duration::from_nanos(1))
            .with_execution_duration(std::time::Duration::ZERO);
    });
    let mut graph = testing::UnitTestExecutor::new_with_graph(
        graph,
        testing::UnitTestExecutorConfig {
            start_time: FrameworkTime::from_nanos(200),
            ..Default::default()
        },
    );
    for (index, value) in [5, 7, 11].into_iter().enumerate() {
        source.publish(SpanValue(value)).unwrap();
        source.flush(FrameworkTime::from_nanos(100 + index as i64));
    }
    assert!(capture.input_forwardable().is_empty());
    for time in [200, 201] {
        assert_eq!(graph.step().before, FrameworkTime::from_nanos(time));
        capture.update();
        let values: Vec<_> = capture
            .input_forwardable()
            .drain()
            .map(|m| (m.message.0, m.header.published_at.to_nanoseconds()))
            .collect();
        assert_eq!(values, [(22, time), (14, time), (10, time)]);
    }
    graph.step();
    capture.update();
    assert!(capture.input_forwardable().is_empty());
}

#[test]
fn span_outputs_cancel_sent_and_unsent_loans_on_failure() {
    let callback_name = Arc::new(callback::CallbackName::from("callback"));
    let mut callback_names = callback::CallbackNameInterner::default();
    let callback_id = callback_names.intern(callback_name.as_str());
    for panic in [false, true] {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut plan = ChannelPlan::new("span");
        let publisher_key = plan.publisher(3);
        let capture_key = plan.subscriber(3);
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind();
        let capture = bindings.take_subscriber(&capture_key).unwrap();
        let mut callback = callback::testing::FakePublisherCallback {
            publisher: bindings.take_publisher(&publisher_key).unwrap(),
            body: Box::new({
                let drops = drops.clone();
                move |publisher: &mut callback::Publisher<'_, Counted>, _: &Context| {
                    let span = publisher.span();
                    let first = span.take_entry_uninit().unwrap();
                    let _unsent = span.take_entry(Counted(Some(drops.clone()))).unwrap();
                    first.write(Counted(Some(drops.clone()))).send();
                    let _uninitialized = span.take_entry_uninit().unwrap();
                    assert!(!panic, "span callback failed");
                    Err(LoanError::LoanCapacityReached)
                }
            }),
            ordinal: 0,
            panic_on_flush: false,
        };
        for invocation in 1..=2 {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                callback::execute_callback(
                    &mut callback,
                    &Context::new(
                        FrameworkTime::from_nanos(invocation),
                        &callback_name,
                        callback_id,
                        &Default::default(),
                        &callback_names,
                        &callback::executor::NoopStopSignal,
                    ),
                )
            }));
            if panic {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), Err(LoanError::LoanCapacityReached));
            }
            assert_eq!(drops.load(Ordering::Relaxed), invocation as usize * 2);
            capture.update();
            assert!(capture.input_forwardable().is_empty());
        }
    }
}

#[callback]
impl InPlace {
    fn run(&mut self, mut output: Output<String>) {
        output.payload_uninit().write(String::from("initialized"));
        // SAFETY: The payload was initialized above; the loan initialized its header.
        unsafe { output.assume_init() }.send();
    }
}

#[test]
fn generated_uninitialized_output_publishes_on_success() {
    let mut plan = ChannelPlan::new("text");
    let declaration = InPlace::declare(&mut plan).unwrap();
    let capture_key = plan.subscriber(1);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind();
    let capture = bindings.take_subscriber(&capture_key).unwrap();
    let mut callback = InPlace.bind(declaration, &bindings).unwrap();
    let callback_name = Arc::new(callback::CallbackName::from("callback"));
    let mut callback_names = callback::CallbackNameInterner::default();
    let callback_id = callback_names.intern(callback_name.as_str());
    callback::execute_callback(
        &mut callback,
        &Context::new(
            FrameworkTime::from_nanos(3),
            &callback_name,
            callback_id,
            &Default::default(),
            &callback_names,
            &callback::executor::NoopStopSignal,
        ),
    )
    .unwrap();
    capture.update();
    assert_eq!(
        capture.input_forwardable().pop().unwrap().message,
        "initialized"
    );
}

struct Forward;
type SourcePtr<'a> = callback::ArenaReaderPtr<'a, callback::message::Message<u64>>;
#[callback]
impl Forward {
    fn run<'graph_storage>(
        &mut self,
        #[cfw(capacity = 2, trigger = true)] mut input: Input<
            '_,
            'graph_storage,
            u64,
            callback::Forwardable,
        >,
        #[cfw(capacity = 2, forwards(source = input))] output: OutputSpan<
            '_,
            'graph_storage,
            callback::Forwarded<bool, SourcePtr<'graph_storage>>,
        >,
    ) {
        for ptr in input.drain() {
            output
                .take_entry(callback::Forwarded::new(true, ptr))
                .unwrap()
                .send();
        }
    }
}

#[test]
fn generated_forwarding_retains_storage_without_static_payload_bounds() {
    let mut source = ChannelPlan::new("source");
    let mut destination = ChannelPlan::new("destination");
    let declaration = Forward::declare(&mut source, &mut destination).unwrap();
    let input_key = source.publisher(2);
    let capture_key = destination.subscriber(2);
    source.reserve_retained(&input_key, 8).unwrap();
    let source_storage = source.allocate().unwrap();
    let destination_storage = destination.allocate().unwrap();
    let source = source_storage.bind();
    let destination = destination_storage.bind();
    let mut fixture = source.take_publisher(&input_key).unwrap();
    let capture = destination.take_subscriber(&capture_key).unwrap();
    let mut callback = Forward.bind(declaration, &source, &destination).unwrap();
    fixture.publish(42).unwrap();
    fixture.flush(FrameworkTime::from_nanos(0));
    let callback_name = Arc::new(callback::CallbackName::from("callback"));
    let mut callback_names = callback::CallbackNameInterner::default();
    let callback_id = callback_names.intern(callback_name.as_str());
    callback::execute_callback(
        &mut callback,
        &Context::new(
            FrameworkTime::from_nanos(1),
            &callback_name,
            callback_id,
            &Default::default(),
            &callback_names,
            &callback::executor::NoopStopSignal,
        ),
    )
    .unwrap();
    capture.update();
    let retained = capture.input_forwardable().pop().unwrap();
    drop((callback, fixture, capture, source, destination));
    assert_eq!(retained.message.forwarded_messages.message, 42);
}

#[test]
fn forwarding_retention_fanout_and_rebinding_preserve_source_lifetimes() {
    use callback_graph::{CallbackRegistration, GraphPlan};
    let mut plan = GraphPlan::default();
    let mut registration = CallbackRegistration::new(
        "forward",
        Forward,
        callback_graph::CallbackSchedule::input_triggered(),
    );
    registration
        .input_channel("input", "source")
        .output_channel("output", "forwarded");
    registration.register(&mut plan).unwrap();
    let injection = plan.native::<u64>("source").unwrap().publisher(1);
    let capture = plan
        .bundle::<bool, SourcePtr<'static>>("forwarded")
        .unwrap()
        .subscriber(32);
    let fanout = plan
        .bundle::<bool, SourcePtr<'static>>("forwarded")
        .unwrap()
        .subscriber(32);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    assert!(
        bindings
            .native::<callback::Forwarded<bool, SourcePtr<'static>>>("forwarded")
            .is_err()
    );
    let mut source = bindings
        .native::<u64>("source")
        .unwrap()
        .take_publisher(&injection)
        .unwrap();
    let capture = bindings
        .bundle::<bool, SourcePtr<'static>>("forwarded")
        .unwrap()
        .take_subscriber(&callback_graph::bundle::subscriber_key::<
            bool,
            SourcePtr<'static>,
        >(capture))
        .unwrap();
    let fanout = bindings
        .bundle::<bool, SourcePtr<'static>>("forwarded")
        .unwrap()
        .take_subscriber(&callback_graph::bundle::subscriber_key::<
            bool,
            SourcePtr<'static>,
        >(fanout))
        .unwrap();
    let mut graph = storage.build_with(&bindings).unwrap();
    graph.configure_schedules(|_, schedule| {
        *schedule = callback_graph::CallbackSchedule::input_triggered()
            .with_execution_duration(std::time::Duration::from_nanos(1));
    });
    let mut graph = testing::UnitTestExecutor::new_with_graph(graph, Default::default());
    for value in 0..32 {
        source.publish(value).unwrap();
        source.flush(FrameworkTime::from_nanos(value as i64));
        assert_eq!(graph.step().before, FrameworkTime::from_nanos(value as i64));
        capture.update();
        fanout.update();
    }
    let retained: Vec<_> = capture.input_forwardable().drain().collect();
    assert_eq!(retained.len(), 32);
    let shared: Vec<_> = fanout.input_forwardable().drain().collect();
    drop((graph, source, capture, fanout, bindings));
    let second = storage.bind().unwrap();
    assert!(
        second
            .bundle::<bool, SourcePtr<'static>>("forwarded")
            .is_ok()
    );
    drop(second);
    for (index, message) in retained.iter().enumerate() {
        assert_eq!(message.message.forwarded_messages.message, index as u64);
        assert_eq!(
            shared[index].message.forwarded_messages.message,
            index as u64
        );
    }
}

struct Feedback;
#[callback]
impl Feedback {
    fn run(&self, #[cfw(trigger = true)] mut input: Input<u64>, output: Output<u64>) {
        if let Some(message) = input.pop() {
            output.write(message.message + 1).send();
        }
    }
}

struct RequiredSpanProbe {
    runs: Arc<AtomicUsize>,
    observed: Arc<std::sync::Mutex<Vec<Vec<u64>>>>,
}

#[callback]
impl RequiredSpanProbe {
    fn run(
        &mut self,
        #[cfw(
            channel = "required_span",
            capacity = 10,
            trigger = true,
            min_count = 2
        )]
        input: RequiredSpan<u64>,
    ) {
        self.runs.fetch_add(1, Ordering::Relaxed);
        self.observed.lock().unwrap().push(
            input
                .inputs()
                .map(|message| message.message)
                .collect::<Vec<_>>(),
        );
    }
}

#[test]
fn required_span_waits_for_min_count_before_running() {
    let mut input = ChannelPlan::new("required_span");
    let declaration = RequiredSpanProbe::declare(&mut input).unwrap();
    let source_key = input.publisher(4);
    let storage = input.allocate().unwrap();
    let bindings = storage.bind();
    let mut source = bindings.take_publisher(&source_key).unwrap();
    let runs = Arc::new(AtomicUsize::new(0));
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut callback = RequiredSpanProbe {
        runs: runs.clone(),
        observed: observed.clone(),
    }
    .bind(declaration, &bindings)
    .unwrap();
    let callback_name = Arc::new(callback::CallbackName::from("callback"));
    let channel_names = Default::default();
    let mut callback_names = callback::CallbackNameInterner::default();
    let callback_id = callback_names.intern(callback_name.as_str());
    let context = Context::new(
        FrameworkTime::from_nanos(1),
        &callback_name,
        callback_id,
        &channel_names,
        &callback_names,
        &callback::executor::NoopStopSignal,
    );
    source.publish(10).unwrap();
    source.flush(FrameworkTime::from_nanos(1));
    assert!(!callback::execute_callback(&mut callback, &context).unwrap());
    source.publish(20).unwrap();
    source.flush(FrameworkTime::from_nanos(2));
    assert!(callback::execute_callback(&mut callback, &context).unwrap());
    assert_eq!(runs.load(Ordering::Relaxed), 1);
    assert_eq!(*observed.lock().unwrap(), [vec![10, 20]]);
    assert!(!callback::execute_callback(&mut callback, &context).unwrap());

    for value in [30, 40, 50] {
        source.publish(value).unwrap();
    }
    source.flush(FrameworkTime::from_nanos(3));
    assert!(callback::execute_callback(&mut callback, &context).unwrap());
    assert_eq!(runs.load(Ordering::Relaxed), 2);
    assert_eq!(*observed.lock().unwrap(), [vec![10, 20], vec![30, 40, 50]]);
}

#[test]
fn explicit_keys_allow_input_and_output_on_the_same_channel() {
    let mut plan = ChannelPlan::new("feedback");
    let declaration = FeedbackDeclaration::from_keys(plan.subscriber(1), plan.publisher(1));
    let fixture_key = plan.publisher(1);
    let capture_key = plan.subscriber(2);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind();
    let mut fixture = bindings.take_publisher(&fixture_key).unwrap();
    let capture = bindings.take_subscriber(&capture_key).unwrap();
    let mut callback = Feedback.bind(declaration, &bindings, &bindings).unwrap();
    fixture.publish(1).unwrap();
    fixture.flush(FrameworkTime::from_nanos(0));
    let callback_name = Arc::new(callback::CallbackName::from("callback"));
    let mut callback_names = callback::CallbackNameInterner::default();
    let callback_id = callback_names.intern(callback_name.as_str());
    callback::execute_callback(
        &mut callback,
        &Context::new(
            FrameworkTime::from_nanos(1),
            &callback_name,
            callback_id,
            &Default::default(),
            &callback_names,
            &callback::executor::NoopStopSignal,
        ),
    )
    .unwrap();
    capture.update();
    assert_eq!(
        capture
            .input_forwardable()
            .drain()
            .map(|m| m.message)
            .collect::<Vec<_>>(),
        [1, 2]
    );
}
