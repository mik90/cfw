use callback::executor::NoopStopSignal;
use callback::time::FrameworkTime;
use callback::{Context, SubscriberPolicy, execute_callback, readiness_snapshot};
use callback_graph::ApplicationBuilder;
use fizz_buzz_application::CALCULATOR;
use test_callbacks::{FIZZ_BUZZ_STRING_CHANNEL, FizzBuzzCalculator, INTEGER_CHANNEL};

#[test]
fn reports_fizz_buzz_calculator_input_state() {
    let mut app = ApplicationBuilder::new();
    app.add_callback(CALCULATOR, FizzBuzzCalculator);
    let mut plan = app.plan().unwrap();
    let input_key = plan.publisher::<u64>(INTEGER_CHANNEL, 2).unwrap();
    let output_key = plan
        .subscriber::<String>(
            FIZZ_BUZZ_STRING_CHANNEL,
            4,
            SubscriberPolicy {
                trigger: false,
                keep_across_runs: true,
            },
        )
        .unwrap();

    let storage = plan.allocate().unwrap();
    let (graph, bindings) = storage.bind_and_build().unwrap();
    let mut input = bindings
        .native::<u64>(INTEGER_CHANNEL)
        .unwrap()
        .take_publisher(&input_key)
        .unwrap();
    let output = bindings
        .native::<String>(FIZZ_BUZZ_STRING_CHANNEL)
        .unwrap()
        .take_subscriber(&output_key)
        .unwrap();
    let metadata = graph.metadata().clone();
    let mut callbacks = graph.into_parts().callbacks;
    let node = callbacks
        .iter_mut()
        .find(|node| node.name.as_str() == CALCULATOR)
        .expect("calculator callback must exist");
    let callback_name = node.name.clone();
    let callback_id = metadata
        .callback_names
        .lookup_by_value(callback_name.as_str())
        .expect("graph interns callback names");
    let callback = node.callback.as_mut();
    let context = Context::new(
        FrameworkTime::from_nanos(10),
        &callback_name,
        callback_id,
        &metadata.channel_names,
        &metadata.callback_names,
        &NoopStopSignal,
    );

    assert_eq!(
        format!("{}", readiness_snapshot(callback).color(false)),
        "not ready\n  [0] channel=\"integer\" required=yes trigger=yes prepared=0/1 available=no pending=0"
    );

    input.publish(15).unwrap();
    input.flush(FrameworkTime::from_nanos(10));
    assert_eq!(
        format!("{}", readiness_snapshot(callback).color(false)),
        "not ready\n  [0] channel=\"integer\" required=yes trigger=yes prepared=0/1 available=yes pending=1"
    );

    callback.update_inputs();
    assert_eq!(
        format!("{}", readiness_snapshot(callback).color(false)),
        "ready\n  [0] channel=\"integer\" required=yes trigger=yes prepared=1/1 available=yes pending=1"
    );
    assert!(execute_callback(callback, &context).unwrap());
    assert_eq!(
        format!("{}", readiness_snapshot(callback).color(false)),
        "not ready\n  [0] channel=\"integer\" required=yes trigger=yes prepared=0/1 available=no pending=0"
    );

    output.update();
    assert_eq!(
        output.input_forwardable().pop().unwrap().message,
        "FizzBuzz"
    );
}
