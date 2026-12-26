use callback::time::FrameworkTime;
use callback::{
    Callback, CallbackNode, ChannelPlan, Context, LoanError, Publisher, execute_callback,
};
use simulation_executor::callback_execution::{
    BatchExecutionError, BatchFailure, execute_callback_batch,
};
use std::sync::Arc;

#[test]
fn rejected_batch_commit_cancels_outputs_before_single_callback_reuse() {
    let mut plan = ChannelPlan::<u64>::new("output");
    let source = plan.publisher(1);
    let capture = plan.subscriber(1);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind();
    let capture = bindings.take_subscriber(&capture).unwrap();
    let mut callback = CallbackNode::new(
        (),
        bindings.take_publisher(&source).unwrap(),
        |_: &(), output: &mut Publisher<'_, u64>, _: &Context| output.publish(42),
    );
    let channels = Default::default();
    let mut callbacks = callback::CallbackNameInterner::default();
    let callback_name = Arc::new(callback::CallbackName::from("output"));
    let callback_id = callbacks.intern(callback_name.as_str());
    let context = Context::new(
        FrameworkTime::from_nanos(7),
        &callback_name,
        callback_id,
        &channels,
        &callbacks,
        &callback::executor::NoopStopSignal,
    );
    let result = execute_callback_batch(
        [(17, context.clone(), &mut callback as &mut dyn Callback)],
        std::num::NonZeroUsize::new(1).unwrap(),
        |executed| {
            assert_eq!(executed, [17]);
            capture.update();
            assert!(capture.input_forwardable().pop().is_none());
            Err::<(), _>("timing rejected")
        },
    );
    assert!(matches!(
        result,
        Err(BatchExecutionError::BeforeCommit("timing rejected"))
    ));
    capture.update();
    assert!(capture.input_forwardable().pop().is_none());
    assert!(execute_callback(&mut callback, &context).unwrap());
    capture.update();
    let retained = capture.input_forwardable().pop().unwrap();
    drop(callback);
    assert_eq!(retained.message, 42);
    assert_eq!(retained.header.published_at, context.now());
}

#[test]
fn batch_failure_reports_the_supplied_id_after_skipping_unready_callbacks() {
    let mut gated = callback::testing::FakeCallback {
        required_inputs_ready: false,
        run_hook: Box::new(|_| panic!("gated body must not run")),
        ..Default::default()
    };
    let mut failing = |_| Err(LoanError::ArenaExhausted);
    let channels = Default::default();
    let mut callbacks = callback::CallbackNameInterner::default();
    let callback_name = Arc::new(callback::CallbackName::from("batch"));
    let callback_id = callbacks.intern(callback_name.as_str());
    let context = Context::new(
        FrameworkTime::from_nanos(0),
        &callback_name,
        callback_id,
        &channels,
        &callbacks,
        &callback::executor::NoopStopSignal,
    );
    let result = execute_callback_batch(
        [
            (10, context.clone(), &mut gated as &mut dyn Callback),
            (99, context, &mut failing as &mut dyn Callback),
        ],
        std::num::NonZeroUsize::new(2).unwrap(),
        |_| -> Result<(), ()> { panic!("failed bodies must not reach commit validation") },
    );
    assert!(matches!(
        result,
        Err(BatchExecutionError::Callback {
            index: 99,
            failure: BatchFailure::Callback(LoanError::ArenaExhausted)
        })
    ));
}
