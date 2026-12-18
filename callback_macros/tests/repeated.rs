use callback::{
    Output, RepeatedInput, RepeatedOutput, RepeatedOutputDefault, RepeatedRequiredInput,
    RequiredInput,
};
use callback_macros::callback;
use std::time::Duration;

struct FanIn;

#[callback]
impl FanIn {
    fn run(
        &self,
        #[cfw(capacity = 2, trigger = true)] inputs: RepeatedRequiredInput<u64>,
        #[cfw(capacity = 2)] mut outputs: RepeatedOutput<u64>,
    ) {
        for (input, output) in inputs.iter().zip(outputs.iter_mut()) {
            output.write(*input + 1).send();
        }
    }
}

#[test]
fn repeated_required_inputs_wait_for_every_channel_and_output_to_every_channel() {
    let mut builder = testing::UnitTestExecutorBuilder::new();
    let registration = builder.add_callback("fan-in", FanIn, Duration::from_nanos(1));
    registration.input_channels("inputs", ["in-a", "in-b"]);
    registration.output_channels("outputs", ["out-a", "out-b"]);

    let mut input_a = builder.add_test_publisher::<u64>("in-a");
    let mut input_b = builder.add_test_publisher::<u64>("in-b");
    let output_a = builder.add_test_subscriber::<u64>("out-a");
    let output_b = builder.add_test_subscriber::<u64>("out-b");

    builder.run(|mut executor| {
        input_a.send(1);
        executor.step();
        assert_eq!(output_a.consume(&executor, |_, _| panic!("not ready")), 0);
        assert_eq!(output_b.consume(&executor, |_, _| panic!("not ready")), 0);

        input_b.send(10);
        executor.step();
        assert_eq!(
            output_a.consume(&executor, |_, message| assert_eq!(message.message, 2)),
            1
        );
        assert_eq!(
            output_b.consume(&executor, |_, message| assert_eq!(message.message, 11)),
            1
        );

        input_a.send(3);
        input_a.send(4);
        input_b.send(20);
        executor.step();
        assert_eq!(
            output_a.consume(&executor, |_, message| assert_eq!(message.message, 4)),
            1
        );
        assert_eq!(
            output_b.consume(&executor, |_, message| assert_eq!(message.message, 21)),
            1
        );

        executor.step();
        assert_eq!(
            output_a.consume(&executor, |_, _| panic!("still waiting")),
            0
        );
        assert_eq!(
            output_b.consume(&executor, |_, _| panic!("still waiting")),
            0
        );
    });
}

struct OptionalFanIn;

#[callback]
impl OptionalFanIn {
    fn run(
        &self,
        #[cfw(capacity = 2, trigger = true)] inputs: RepeatedInput<u64>,
        #[cfw(capacity = 2)] mut outputs: RepeatedOutput<u64>,
    ) {
        for (input, output) in inputs.iter().zip(outputs.iter_mut()) {
            if let Some(value) = input.value() {
                output.write(*value).send();
            }
        }
    }
}

#[test]
fn repeated_optional_inputs_run_on_any_channel_and_do_not_wait_for_missing_ones() {
    let mut builder = testing::UnitTestExecutorBuilder::new();
    let registration =
        builder.add_callback("optional-fan-in", OptionalFanIn, Duration::from_nanos(1));
    registration.input_channels("inputs", ["optional-a", "optional-b"]);
    registration.output_channels("outputs", ["result-a", "result-b"]);

    let mut input_b = builder.add_test_publisher::<u64>("optional-b");
    let result_a = builder.add_test_subscriber::<u64>("result-a");
    let result_b = builder.add_test_subscriber::<u64>("result-b");

    builder.run(|mut executor| {
        input_b.send(7);
        executor.step();
        assert_eq!(
            result_a.consume(&executor, |_, _| panic!("wrong channel")),
            0
        );
        assert_eq!(
            result_b.consume(&executor, |_, message| assert_eq!(message.message, 7)),
            1
        );
    });
}

struct Mixed;

#[callback]
impl Mixed {
    fn run(
        &self,
        #[cfw(channel = "trigger", trigger = true)] trigger: RequiredInput<u64>,
        inputs: RepeatedRequiredInput<u64>,
        #[cfw(channel = "summary")] summary: Output<u64>,
        mut copies: RepeatedOutputDefault<u64>,
    ) {
        let total = *trigger + inputs.iter().map(|input| *input).sum::<u64>();
        summary.write(total).send();
        for mut copy in copies.iter_mut() {
            *copy = total;
            copy.send();
        }
    }
}

#[test]
fn repeated_endpoints_mix_with_scalar_endpoints() {
    let mut builder = testing::UnitTestExecutorBuilder::new();
    let registration = builder.add_callback("mixed", Mixed, Duration::from_nanos(1));
    registration.input_channels("inputs", ["left", "right"]);
    registration.output_channels("copies", ["copy-a", "copy-b"]);

    let mut trigger = builder.add_test_publisher::<u64>("trigger");
    let mut left = builder.add_test_publisher::<u64>("left");
    let mut right = builder.add_test_publisher::<u64>("right");
    let summary = builder.add_test_subscriber::<u64>("summary");
    let copy_a = builder.add_test_subscriber::<u64>("copy-a");
    let copy_b = builder.add_test_subscriber::<u64>("copy-b");

    builder.run(|mut executor| {
        left.send(10);
        right.send(20);
        trigger.send(5);
        executor.step();
        assert_eq!(
            summary.consume(&executor, |_, message| assert_eq!(message.message, 35)),
            1
        );
        assert_eq!(
            copy_a.consume(&executor, |_, message| assert_eq!(message.message, 35)),
            1
        );
        assert_eq!(
            copy_b.consume(&executor, |_, message| assert_eq!(message.message, 35)),
            1
        );
    });
}

struct MissingConfig;

#[callback]
impl MissingConfig {
    fn run(&self, inputs: RepeatedRequiredInput<u64>) {
        let _ = inputs;
    }
}

#[test]
fn repeated_endpoints_require_explicit_channel_lists() {
    let mut builder = testing::UnitTestExecutorBuilder::new();
    builder.add_callback("missing-config", MissingConfig, Duration::from_nanos(1));
    let error = builder.try_allocate().err().unwrap().to_string();
    assert!(
        error.contains("repeated input endpoint 'inputs' is missing its channel list"),
        "{error}"
    );

    let mut builder = testing::UnitTestExecutorBuilder::new();
    builder
        .add_callback(
            "single-channel-config",
            MissingConfig,
            Duration::from_nanos(1),
        )
        .input_channel("inputs", "only");
    let error = builder.try_allocate().err().unwrap().to_string();
    assert!(
        error.contains("endpoint 'inputs' is repeated; use input_channels"),
        "{error}"
    );

    let mut builder = testing::UnitTestExecutorBuilder::new();
    builder
        .add_callback(
            "wrong-direction-config",
            MissingConfig,
            Duration::from_nanos(1),
        )
        .output_channels("inputs", ["only"]);
    let error = builder.try_allocate().err().unwrap().to_string();
    assert!(
        error.contains("endpoint 'inputs' is an input, not an output"),
        "{error}"
    );
}
