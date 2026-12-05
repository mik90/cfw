use callback::{Output, RequiredInput, execution_log_schema::Direction};
use callback_graph::{CallbackDefinition, CallbackSchedule, GraphPlan};
use callback_macros::callback;
use logging::{ExecutionLogOptions, ExecutionLogPlan};
use std::time::Duration;
use testing::UnitTestExecutorBuilder;

struct Scale;
#[callback]
impl Scale {
    fn run(
        &self,
        #[trigger(true)]
        #[channel("sensor")]
        input: RequiredInput<u64>,
        #[trigger(false)] gain: RequiredInput<u64>,
        #[channel("results")] output: Output<u64>,
    ) {
        output.write(*input * *gain).send();
    }
}
#[test]
fn overrides_are_per_instance_and_preserve_annotation_and_argument_defaults() {
    let mut builder = UnitTestExecutorBuilder::new();
    builder
        .add_callback("left", Scale, Duration::from_nanos(1))
        .input_channel("input", String::from("left_sensor"))
        .input_channel("gain", "left_gain")
        .output_channel("output", "left_results");
    builder.add_callback("default", Scale, Duration::from_nanos(1));
    let mut left = builder.add_test_publisher::<u64>("left_sensor");
    let mut left_gain = builder.add_test_publisher::<u64>("left_gain");
    let left_result = builder.add_test_subscriber::<u64>("left_results");
    let mut default = builder.add_test_publisher::<u64>("sensor");
    let mut default_gain = builder.add_test_publisher::<u64>("gain");
    let default_result = builder.add_test_subscriber::<u64>("results");
    builder.run(|mut executor| {
        left.send(21);
        left_gain.send(2);
        executor.step();
        assert_eq!(
            left_result.consume(&executor, |_, m| assert_eq!(m.message, 42)),
            1
        );
        assert_eq!(
            default_result.consume(&executor, |_, _| panic!("wrong callback instance")),
            0
        );
        default.send(7);
        default_gain.send(3);
        executor.step();
        assert_eq!(
            default_result.consume(&executor, |_, m| assert_eq!(m.message, 21)),
            1
        );
        assert_eq!(
            left_result.consume(&executor, |_, _| panic!("globally renamed channel")),
            0
        );
    });
}

fn unused_default() -> &'static str {
    panic!("overridden default evaluated")
}
struct Lazy;
#[callback]
impl Lazy {
    fn run(
        &self,
        #[trigger(true)]
        #[channel(unused_default())]
        input: RequiredInput<u64>,
        output: Output<u64>,
    ) {
        output.write(*input).send();
    }
}
#[test]
fn shared_registration_resolves_once_and_keeps_callback_ordinals_independent() {
    let mut plan = GraphPlan::default();
    let extra_sub = plan.native::<u64>("chosen").unwrap().subscriber(1);
    let mut app = callback_graph::ApplicationBuilder::new();
    let callback = app.add_callback(
        "lazy",
        Lazy,
        CallbackSchedule::input_triggered().with_execution_duration(Duration::from_nanos(1)),
    );
    callback
        .input_channel("input", "unused")
        .input_channel("input", "chosen")
        .output_channel("output", "answer");
    let mut plan = app.plan_with(plan).unwrap();
    assert!(plan.require("unused", false).is_err());
    assert!(plan.require("output", true).is_err());
    let sender = plan.native::<u64>("chosen").unwrap().publisher(1);
    let capture = plan.native::<u64>("answer").unwrap().subscriber(1);
    let storage = plan.allocate().unwrap();
    let (graph, bindings) = storage.bind_and_build().unwrap();
    assert!(storage.build().is_err());
    let log_plan = ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(1, 1)).unwrap();
    let log_storage = log_plan.allocate().unwrap();
    let (graph, metadata, mut log_captures) = log_storage.attach(graph).unwrap();
    let mut graph = testing::UnitTestExecutor::new_with_graph(graph, Default::default());
    let descriptor = metadata.descriptor.clone();
    let endpoints = &descriptor.callbacks[0].endpoints;
    assert_eq!(
        (
            endpoints[0].ordinal,
            endpoints[0].channel.as_str(),
            endpoints[0].direction
        ),
        (0, "chosen", Direction::Received)
    );
    assert_eq!(
        (
            endpoints[1].ordinal,
            endpoints[1].channel.as_str(),
            endpoints[1].direction
        ),
        (0, "answer", Direction::Published)
    );
    let mut sender = bindings
        .native::<u64>("chosen")
        .unwrap()
        .take_publisher(&sender)
        .unwrap();
    let extra = bindings
        .native::<u64>("chosen")
        .unwrap()
        .take_subscriber(&extra_sub)
        .unwrap();
    let capture = bindings
        .native::<u64>("answer")
        .unwrap()
        .take_subscriber(&capture)
        .unwrap();
    sender.publish(42).unwrap();
    sender.flush(callback::time::FrameworkTime::from_nanos(0));
    graph.run_until_idle(8).unwrap();
    capture.update();
    assert_eq!(capture.input_forwardable().value(), Some(&42));
    extra.update();
    assert_eq!(extra.input_forwardable().value(), Some(&42));
    let rows = log_captures[0].drain_to_vec().unwrap();
    let record: callback::execution_log_schema::ExecutionRecord =
        serde_json::from_slice(&rows[0].1).unwrap();
    assert_eq!(record.inputs[0].ordinal, 0);
}

#[test]
fn invalid_endpoint_overrides_fail_before_defaults_or_registration() {
    for (endpoint, output) in [("typo", false), ("input", true), ("output", false)] {
        let mut overrides = callback_graph::ChannelOverrides::default();
        if output {
            overrides.output_channel(endpoint, "chosen");
        } else {
            overrides.input_channel(endpoint, "chosen");
        }
        let mut plan = GraphPlan::default();
        let error = Box::new(Lazy)
            .register(&mut plan, &overrides)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains(endpoint));
        assert!(plan.require("output", true).is_err());
    }
    let mut builder = UnitTestExecutorBuilder::new();
    builder
        .add_callback("named", Scale, Duration::from_nanos(1))
        .output_channel("input", "wrong");
    let error = builder.try_allocate().err().unwrap().to_string();
    assert!(
        error.contains("named") && error.contains("input"),
        "{error}"
    );
}

#[test]
fn incompatible_channel_types_are_rejected_before_allocation() {
    struct Text;
    #[callback]
    impl Text {
        fn run(&self, #[trigger(true)] input: RequiredInput<String>) {
            let _ = input;
        }
    }
    let mut builder = UnitTestExecutorBuilder::new();
    builder
        .add_callback("numbers", Scale, Duration::from_nanos(1))
        .input_channel("input", "shared");
    builder
        .add_callback("text", Text, Duration::from_nanos(1))
        .input_channel("input", "shared");
    let error = builder.try_allocate().err().unwrap().to_string();
    assert!(
        error.contains("text") && error.contains("shared") && error.contains("payload"),
        "{error}"
    );
}
