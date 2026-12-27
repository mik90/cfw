use callback::RequiredInput;
use callback::callback;
use callback_iox2::*;
use callback_iox2::{Iox2Event, Iox2OptionalInput, Iox2Output, Iox2Runtime};
use iceoryx2::prelude::{EventId, ZeroCopySend};
use plugin_iox2::*;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use testing::UnitTestExecutorBuilder;
use testing_iox2::Iox2TestingBuilderExt;

fn channel() -> String {
    format!("builder_fixture_input_{}", std::process::id())
}
fn result() -> String {
    format!("builder_fixture_output_{}", std::process::id())
}
type Observations = Arc<Mutex<Vec<(u64, i64, Vec<(usize, u64)>)>>>;
struct Observe {
    observations: Observations,
}
#[repr(C)]
#[derive(Debug, Default, iceoryx2::prelude::ZeroCopySend)]
struct NonClonePayload {
    value: u64,
}
#[callback]
impl Observe {
    fn run(
        &self,
        #[cfw(channel = channel())] events: Iox2Event,
        #[cfw(channel = channel())] input: Iox2OptionalInput<u64>,
        #[cfw(trigger = false)] gate: RequiredInput<u64>,
        #[cfw(channel = result())] mut output: Iox2Output<NonClonePayload>,
    ) {
        self.observations.lock().unwrap().push((
            *input.value().unwrap(),
            input.header().unwrap().published_at.to_nanoseconds(),
            events
                .records()
                .map(|(id, count)| (id.as_value(), count))
                .collect(),
        ));
        output.value = input.value().unwrap() + *gate;
        output.send();
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn ipc_fixtures_event_first_binding_gating_and_send_timestamps() {
    let mut builder = UnitTestExecutorBuilder::new().with_iox2_runtime(Iox2Runtime::new().unwrap());
    let observations = Arc::new(Mutex::new(Vec::new()));
    builder.add_callback(
        "observe",
        Observe {
            observations: observations.clone(),
        },
        Duration::from_nanos(10),
    );
    let mut input = builder.add_iox2_test_publisher::<u64>(&channel());
    let mut events = builder.add_iox2_test_notifier(&channel());
    let mut gate = builder.add_test_publisher::<u64>("gate");
    let output = builder.add_iox2_test_subscriber::<NonClonePayload>(&result());
    builder.run(|mut executor| {
        input.send(77);
        events.notify(EventId::new(9), 5);
        assert!(executor.step().executed.is_empty());
        gate.send(11);
        assert_eq!(executor.step().executed, [0]);
        assert_eq!(executor.current_time().to_nanoseconds(), 10);
        assert_eq!(output.message_count(&executor), 1);
        assert_eq!(
            output.peek(&executor, |index, message| assert_eq!(
                (
                    index,
                    message.message.value,
                    message.header.published_at.to_nanoseconds()
                ),
                (0, 88, 0)
            )),
            1
        );
        // Peeking stages the batch without consuming it.
        assert_eq!(output.message_count(&executor), 1);
        assert_eq!(
            output.consume(&executor, |i, m| assert_eq!(
                (i, m.message.value, m.header.published_at.to_nanoseconds()),
                (0, 88, 0)
            )),
            1
        );
        assert_eq!(
            output.consume(&executor, |_, _| panic!("already consumed")),
            0
        );
        assert!(
            executor.step().executed.is_empty(),
            "silent publication must not duplicate event notifications"
        );
        let deadline = callback::time::FrameworkTime::from_nanos(20);
        input.send_at(deadline, 78);
        events.notify_at(deadline, EventId::new(4), 2);
        executor.run_until(deadline, 8).unwrap();
        assert_eq!(
            output.consume(&executor, |_, _| panic!("published early")),
            0
        );
        executor.run_until_idle(8).unwrap();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| output.consume(
                &executor,
                |i, m| {
                    assert_eq!(
                        (i, m.message.value, m.header.published_at.to_nanoseconds()),
                        (0, 89, 20)
                    );
                    panic!("inspection failed");
                }
            )))
            .is_err()
        );
        assert_eq!(
            output.consume(&executor, |_, _| panic!("panic must consume batch")),
            0
        );
    });
    assert_eq!(
        *observations.lock().unwrap(),
        [(77, 0, vec![(9, 5)]), (78, 20, vec![(4, 2)])]
    );
    assert!(input.try_send(0).is_err());
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn ipc_fixture_mismatches_fail_during_allocation() {
    for case in 0..4 {
        let mut builder = UnitTestExecutorBuilder::new();
        let configuration = builder.add_callback(
            "observe",
            Observe {
                observations: Default::default(),
            },
            Duration::from_nanos(1),
        );
        if case == 3 {
            configuration.input_channel("input", "gate");
        }
        match case {
            0 => {
                builder.add_iox2_test_publisher::<u32>(&channel());
            }
            1 => {
                builder.add_test_publisher::<u64>(&channel());
            }
            2 => {
                builder.add_iox2_test_notifier("missing");
            }
            _ => {}
        }
        let error = builder.try_allocate().err().unwrap().to_string();
        assert!(
            error.contains(if case == 2 {
                "no callback event subscriber"
            } else {
                "transport"
            }),
            "{error}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn ipc_service_limits_cover_large_captures_and_explicit_limits_are_checked() {
    use callback_graph::GraphPlan;
    use callback_iox2::{Iox2ChannelConfig, Iox2Notification};
    let name = format!("fixture_limits_{}", std::process::id());
    let mut plan = GraphPlan::default();
    let publisher = plan
        .iox2::<u64>(&name)
        .unwrap()
        .publisher_with_notification(1, Iox2Notification::Silent);
    let subscriber = plan.iox2::<u64>(&name).unwrap().subscriber(1024);
    let limits = plan.ipc_service_limits().unwrap();
    assert_eq!(limits[name.as_str()].buffer_capacity, 1024);
    assert_eq!(limits[name.as_str()].max_borrowed_samples, 2048);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let endpoints = bindings.ipc::<u64>(&name).unwrap();
    let publisher = endpoints.take_publisher(&publisher).unwrap();
    let subscriber = endpoints.take_subscriber(&subscriber).unwrap();
    for value in 0..1024 {
        publisher
            .publish_with_header(
                callback::message::MessageHeader::new(callback::time::FrameworkTime::from_nanos(
                    value,
                )),
                value as u64,
            )
            .unwrap();
    }
    subscriber.update();
    assert_eq!(
        subscriber.inspect_messages(|index, message| assert_eq!(message.message, index as u64)),
        1024
    );

    let mut plan = GraphPlan::default();
    plan.iox2::<u64>("too-small").unwrap().subscriber(2048);
    assert_eq!(
        plan.ipc_service_limits().unwrap()["too-small"].buffer_capacity,
        2048
    );
    plan.set_ipc_service_limits("too-small", Iox2ChannelConfig::default());
    let error = plan.allocate().err().unwrap().to_string();
    assert!(
        error.contains("too-small") && error.contains("requires 2048, configured 1024"),
        "{error}"
    );
    let mut counts = GraphPlan::default();
    for _ in 0..20 {
        counts.iox2::<u64>("counts").unwrap().subscriber(1);
    }
    for _ in 0..10 {
        counts.iox2::<u64>("counts").unwrap().publisher(1);
    }
    counts.notifier("counts").unwrap();
    counts.event("counts", 1).unwrap();
    let limits = counts.ipc_service_limits().unwrap();
    assert_eq!(limits["counts"].max_subscribers, 20);
    assert_eq!(limits["counts"].max_publishers, 10);
    assert_eq!(limits["counts"].max_notifiers, 11);

    let mut builder = UnitTestExecutorBuilder::new();
    builder
        .add_callback("feedback", Feedback, Duration::from_nanos(1))
        .input_channel("input", "limited")
        .output_channel("output", "limited");
    builder.add_iox2_test_publisher::<u64>("limited");
    builder.add_iox2_test_subscriber::<u64>("limited");
    builder.set_ipc_service_limits(
        "limited",
        Iox2ChannelConfig {
            buffer_capacity: 16,
            max_borrowed_samples: 32,
            ..Default::default()
        },
    );
    let error = builder.try_allocate().err().unwrap().to_string();
    assert!(error.contains("requires 1024, configured 16"), "{error}");
}

struct Feedback;
#[callback]
impl Feedback {
    fn run(&self, input: Iox2OptionalInput<u64>, mut output: Iox2Output<u64>) {
        if let Some(value) = input.value() {
            *output = value * 2;
            output.send();
        }
    }
}
#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn ipc_fixture_captures_distinguish_injection_from_feedback() {
    let name = format!("fixture_feedback_{}", std::process::id());
    let mut builder = UnitTestExecutorBuilder::new();
    builder
        .add_scheduled_callback(
            "feedback",
            Feedback,
            Duration::from_nanos(1),
            callback_graph::CallbackSchedule::periodic(Duration::from_nanos(1)),
        )
        .input_channel("input", &name)
        .output_channel("output", &name);
    let mut input = builder.add_iox2_test_publisher::<u64>(&name);
    let output = builder.add_iox2_test_subscriber::<u64>(&name);
    let all = builder.add_iox2_test_subscriber_with_sources::<u64>(
        &name,
        1024,
        testing::CaptureSources::AllPublishers,
    );
    builder.run(|mut executor| {
        input.send(3);
        for _ in 0..2 {
            executor.step();
        }
        let mut outputs = Vec::new();
        output.consume(&executor, |_, message| outputs.push(message.message));
        assert!(!outputs.is_empty());
        assert!(outputs.iter().all(|value| *value >= 6));
        let mut seen = Vec::new();
        all.consume(&executor, |_, message| seen.push(message.message));
        assert!(seen.contains(&3));
        let mut count = 0;
        for _ in 0..3 {
            executor.step();
            count += output.consume(&executor, |_, message| assert!(message.message >= 12));
        }
        assert!(count > 0);
    });
}

struct Signal;
#[callback]
impl Signal {
    fn run(&self, notify: callback_iox2::Iox2NotifyOutput) {
        notify.send();
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn overrides_bind_ipc_data_events_notifiers_and_native_gates() {
    let data_channel = format!("override_data_{}", std::process::id());
    let event_channel = format!("override_events_{}", std::process::id());
    let output_channel = format!("override_output_{}", std::process::id());
    let observations = Arc::new(Mutex::new(Vec::new()));
    let mut builder = UnitTestExecutorBuilder::new();
    builder
        .add_callback(
            "observe",
            Observe {
                observations: observations.clone(),
            },
            Duration::from_nanos(3),
        )
        .input_channel("input", &data_channel)
        .input_channel("events", &event_channel)
        .input_channel("gate", "custom_gate")
        .output_channel("output", &output_channel);
    builder
        .add_scheduled_callback(
            "signal",
            Signal,
            Duration::from_nanos(1),
            callback_graph::CallbackSchedule::on_start(),
        )
        .output_channel("notify", &event_channel);
    let mut input = builder.add_iox2_test_publisher::<u64>(&data_channel);
    let mut gate = builder.add_test_publisher::<u64>("custom_gate");
    let output = builder.add_iox2_test_subscriber::<NonClonePayload>(&output_channel);
    builder.run(|mut executor| {
        input.send(77);
        gate.send(11);
        assert_eq!(executor.step().executed, [1]);
        assert_eq!(executor.step().executed, [0]);
        assert_eq!(
            output.consume(&executor, |_, message| {
                assert_eq!(message.message.value, 88);
                assert_eq!(message.header.published_at.to_nanoseconds(), 1);
            }),
            1
        );
    });
    assert_eq!(*observations.lock().unwrap(), [(77, 0, vec![(0, 1)])]);
}

fn repeated_event_channel() -> String {
    format!("rust_repeated_events_{}", std::process::id())
}

type RepeatedObservations = Arc<Mutex<Vec<(Vec<u64>, Vec<u64>)>>>;

struct RepeatedObserve {
    observations: RepeatedObservations,
}

#[callback]
impl RepeatedObserve {
    fn run(
        &self,
        inputs: Iox2RepeatedInput<u64>,
        mut outputs: Iox2RepeatedOutput<u64>,
        #[cfw(channel = repeated_event_channel())] events: Iox2Event,
    ) {
        let _ = events.count();
        let mut seen = Vec::new();
        for mut slot in inputs.iter() {
            if let Some(&value) = slot.value() {
                seen.push(value);
                slot.pop();
            }
        }
        let sum = seen.iter().sum::<u64>();
        let mut sent = Vec::new();
        for (index, mut slot) in outputs.iter_mut().enumerate() {
            *slot = sum + index as u64;
            sent.push(*slot);
            slot.send();
        }
        self.observations.lock().unwrap().push((seen, sent));
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn repeated_iox2_inputs_and_outputs_use_channel_overrides() {
    let prefix = format!("rust_repeated_{}", std::process::id());
    let in_a = format!("{prefix}_in_a");
    let in_b = format!("{prefix}_in_b");
    let out_a = format!("{prefix}_out_a");
    let out_b = format!("{prefix}_out_b");
    let observations = Arc::new(Mutex::new(Vec::new()));
    let mut builder = UnitTestExecutorBuilder::new().with_iox2_runtime(Iox2Runtime::new().unwrap());
    builder
        .add_callback(
            "repeated_observe",
            RepeatedObserve {
                observations: observations.clone(),
            },
            Duration::from_nanos(1),
        )
        .input_channels("inputs", [&in_a, &in_b])
        .output_channels("outputs", [&out_a, &out_b]);
    let mut input_a = builder.add_iox2_test_publisher::<u64>(&in_a);
    let mut input_b = builder.add_iox2_test_publisher::<u64>(&in_b);
    let mut events = builder.add_iox2_test_notifier(&repeated_event_channel());
    let output_a = builder.add_iox2_test_subscriber::<u64>(&out_a);
    let output_b = builder.add_iox2_test_subscriber::<u64>(&out_b);
    let mut received_a = Vec::new();
    let mut received_b = Vec::new();
    builder.run(|mut executor| {
        input_a.send(4);
        input_b.send(5);
        events.notify(EventId::new(0), 1);
        for _ in 0..8 {
            executor.step();
        }
        output_a.consume(&executor, |_, message| received_a.push(message.message));
        output_b.consume(&executor, |_, message| received_b.push(message.message));
    });
    assert_eq!(*observations.lock().unwrap(), [(vec![4, 5], vec![9, 10])]);
    assert_eq!(received_a, [9]);
    assert_eq!(received_b, [10]);
}
