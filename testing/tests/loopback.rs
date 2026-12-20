use callback::callback;
use callback::{
    CallbackNode, ChannelPlan, Context, Input, Output, Publisher, Subscriber, SubscriberPolicy,
    time::FrameworkTime,
};
use callback_graph::{CallbackSchedule, GraphBuilder};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use testing::{CaptureSources, UnitTestExecutor, UnitTestExecutorBuilder, UnitTestExecutorConfig};

fn at(n: i64) -> FrameworkTime {
    FrameworkTime::from_nanos(n)
}
fn ns(n: u64) -> Duration {
    Duration::from_nanos(n)
}

#[derive(Debug, PartialEq, Eq)]
struct LoopbackObservation {
    value: u64,
    published_at: FrameworkTime,
    run_at: FrameworkTime,
}

struct Loopback {
    observations: Arc<Mutex<Vec<LoopbackObservation>>>,
}
#[callback]
impl Loopback {
    fn run(
        &mut self,
        #[cfw(trigger = true, capacity = 4)] mut input: Input<u64>,
        output: Output<u64>,
        context: &Context,
    ) {
        let Some(message) = input.pop() else {
            return;
        };
        let value = message.message;
        let published_at = message.header.published_at;
        drop(message);
        self.observations.lock().unwrap().push(LoopbackObservation {
            value,
            published_at,
            run_at: context.now(),
        });
        if value < 3 {
            output.write(value + 1).send();
        }
    }
}

#[test]
fn loopback_messages_are_visible_on_the_next_run_with_preserved_headers() {
    let observations = Arc::new(Mutex::new(Vec::new()));
    let mut builder = UnitTestExecutorBuilder::with_config(UnitTestExecutorConfig {
        start_time: at(10),
        ..Default::default()
    });
    builder
        .add_callback(
            "loopback",
            Loopback {
                observations: observations.clone(),
            },
            ns(5),
        )
        .input_channel("input", "loop")
        .output_channel("output", "loop");
    let mut input = builder.add_test_publisher::<u64>("loop");
    let outputs = builder.add_test_subscriber::<u64>("loop");
    let all =
        builder.add_test_subscriber_with_sources::<u64>("loop", 8, CaptureSources::AllPublishers);
    let steps = builder.run(|mut executor| {
        input.send(1);
        let steps = executor.run_until_idle(8).unwrap();
        let idle_step = executor.step();
        assert!(idle_step.executed.is_empty());
        assert!(idle_step.idle);

        let mut outputs_seen = Vec::new();
        assert_eq!(
            outputs.consume(&executor, |index, message| {
                assert_eq!(index, outputs_seen.len());
                outputs_seen.push((message.message, message.header.published_at));
            }),
            2
        );
        assert_eq!(outputs_seen, [(2, at(10)), (3, at(15))]);

        let mut all_seen = Vec::new();
        assert_eq!(
            all.consume(&executor, |_, message| {
                all_seen.push((message.message, message.header.published_at));
            }),
            3
        );
        assert_eq!(all_seen, [(1, at(10)), (2, at(10)), (3, at(15))]);
        steps
    });

    assert_eq!(steps.len(), 3);
    assert_eq!(
        steps
            .iter()
            .map(|step| (step.before, step.after, step.executed.clone()))
            .collect::<Vec<_>>(),
        [
            (at(10), at(15), vec![0]),
            (at(15), at(20), vec![0]),
            (at(20), at(25), vec![0]),
        ]
    );
    assert_eq!(
        *observations.lock().unwrap(),
        [
            LoopbackObservation {
                value: 1,
                published_at: at(10),
                run_at: at(10),
            },
            LoopbackObservation {
                value: 2,
                published_at: at(10),
                run_at: at(15),
            },
            LoopbackObservation {
                value: 3,
                published_at: at(15),
                run_at: at(20),
            },
        ]
    );
}

#[derive(Debug, PartialEq, Eq)]
struct OverflowObservation {
    front: Option<u64>,
    reader_len: usize,
    writer_drops: usize,
    reader_drops: usize,
}

#[test]
fn loopback_overflow_keeps_newest_and_reports_writer_and_reader_drops() {
    let mut plan = ChannelPlan::<u64>::new("loop");
    let fixture_key = plan.publisher(4);
    let callback_publisher_key = plan.publisher(4);
    let callback_subscriber_key = plan.subscriber_with_policy(
        1,
        SubscriberPolicy {
            trigger: true,
            keep_across_runs: true,
        },
    );
    let capture_key = plan.subscriber(16);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind();

    let observations = Arc::new(Mutex::new(Vec::new()));
    let mut graph = GraphBuilder::with_channel_names([storage.name()]);
    graph.add_scheduled_callback(
        "loopback",
        CallbackSchedule::input_triggered().with_execution_duration(Duration::ZERO),
        {
            let observations = observations.clone();
            || {
                let mut runs = 0u32;
                let input = bindings.take_subscriber(&callback_subscriber_key)?;
                let output = bindings.take_publisher(&callback_publisher_key)?;
                Ok(CallbackNode::new(
                    input,
                    output,
                    move |input: &Subscriber<'_, u64>,
                          output: &mut Publisher<'_, u64>,
                          _context: &Context| {
                        let (front, reader_len) = {
                            let view = input.input_readonly();
                            (view.value().copied(), view.len())
                        };
                        observations.lock().unwrap().push(OverflowObservation {
                            front,
                            reader_len,
                            writer_drops: input.writer_drops(),
                            reader_drops: input.reader_drops(),
                        });
                        match runs {
                            0 => {
                                output.publish(10)?;
                                output.publish(20)?;
                            }
                            1 => output.publish(30)?,
                            _ => {}
                        }
                        runs += 1;
                        Ok(())
                    },
                ))
            }
        },
    );
    let mut executor = UnitTestExecutor::new_with_graph(graph.build().unwrap(), Default::default());
    let mut sender = executor.add_test_publisher(bindings.take_publisher(&fixture_key).unwrap());
    let capture = executor.add_test_subscriber(bindings.take_subscriber(&capture_key).unwrap());

    sender.send(1);
    let steps = [executor.step(), executor.step(), executor.step()];
    assert_eq!(
        steps
            .iter()
            .map(|step| (step.executed.clone(), step.idle))
            .collect::<Vec<_>>(),
        [(vec![0], false), (vec![0], false), (vec![0], true)]
    );

    let mut captured = Vec::new();
    assert_eq!(
        capture.consume(|_, message| captured.push(message.message)),
        4
    );
    assert_eq!(captured, [1, 10, 20, 30]);
    assert_eq!(
        *observations.lock().unwrap(),
        [
            OverflowObservation {
                front: Some(1),
                reader_len: 1,
                writer_drops: 0,
                reader_drops: 0,
            },
            OverflowObservation {
                front: Some(20),
                reader_len: 1,
                writer_drops: 1,
                reader_drops: 1,
            },
            OverflowObservation {
                front: Some(30),
                reader_len: 1,
                writer_drops: 1,
                reader_drops: 2,
            },
        ]
    );
}

#[derive(Debug, PartialEq, Eq)]
struct CycleObservation {
    stage: &'static str,
    value: u64,
    published_at: FrameworkTime,
    run_at: FrameworkTime,
}

struct CycleStage {
    name: &'static str,
    observations: Arc<Mutex<Vec<CycleObservation>>>,
}
#[callback]
impl CycleStage {
    fn run(
        &mut self,
        #[cfw(trigger = true, capacity = 4)] mut input: Input<u64>,
        output: Output<u64>,
        context: &Context,
    ) {
        let Some(message) = input.pop() else {
            return;
        };
        let value = message.message;
        let published_at = message.header.published_at;
        drop(message);
        self.observations.lock().unwrap().push(CycleObservation {
            stage: self.name,
            value,
            published_at,
            run_at: context.now(),
        });
        if value < 5 {
            output.write(value + 1).send();
        }
    }
}

#[test]
fn two_callback_cycle_runs_in_deterministic_order_and_terminates() {
    let observations = Arc::new(Mutex::new(Vec::new()));
    let mut builder = UnitTestExecutorBuilder::new();
    builder
        .add_callback(
            "a",
            CycleStage {
                name: "a",
                observations: observations.clone(),
            },
            ns(1),
        )
        .input_channel("input", "to_a")
        .output_channel("output", "to_b");
    builder
        .add_callback(
            "b",
            CycleStage {
                name: "b",
                observations: observations.clone(),
            },
            ns(1),
        )
        .input_channel("input", "to_b")
        .output_channel("output", "to_a");
    let mut input = builder.add_test_publisher::<u64>("to_a");
    let a_channel =
        builder.add_test_subscriber_with_sources::<u64>("to_a", 8, CaptureSources::AllPublishers);

    let steps = builder.run(|mut executor| {
        input.send(1);
        let steps = executor.run_until_idle(8).unwrap();
        let idle_step = executor.step();
        assert!(idle_step.executed.is_empty());
        assert!(idle_step.idle);

        let mut seen = Vec::new();
        assert_eq!(
            a_channel.consume(&executor, |_, message| {
                seen.push((message.message, message.header.published_at));
            }),
            3
        );
        assert_eq!(seen, [(1, at(0)), (3, at(1)), (5, at(3))]);
        steps
    });

    assert_eq!(
        steps
            .iter()
            .map(|step| (step.before, step.after, step.executed.clone()))
            .collect::<Vec<_>>(),
        [
            (at(0), at(1), vec![0]),
            (at(1), at(2), vec![1]),
            (at(2), at(3), vec![0]),
            (at(3), at(4), vec![1]),
            (at(4), at(5), vec![0]),
        ]
    );
    assert_eq!(
        *observations.lock().unwrap(),
        [
            CycleObservation {
                stage: "a",
                value: 1,
                published_at: at(0),
                run_at: at(0),
            },
            CycleObservation {
                stage: "b",
                value: 2,
                published_at: at(0),
                run_at: at(1),
            },
            CycleObservation {
                stage: "a",
                value: 3,
                published_at: at(1),
                run_at: at(2),
            },
            CycleObservation {
                stage: "b",
                value: 4,
                published_at: at(2),
                run_at: at(3),
            },
            CycleObservation {
                stage: "a",
                value: 5,
                published_at: at(3),
                run_at: at(4),
            },
        ]
    );
}
