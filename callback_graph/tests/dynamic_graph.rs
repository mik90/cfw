use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use callback::time::FrameworkTime;
use callback::{ChannelPlan, EndpointError, Forwarded, LoanError, StorageError};
use callback_graph::{GraphBuildError, GraphBuilder, ThreadPoolConfigList};

fn timestamp() -> FrameworkTime {
    FrameworkTime::from_nanos(100)
}

#[test]
fn appending_callbacks_preserves_existing_ids_and_registers_infrastructure_names() {
    fn infrastructure() -> callback::testing::FakeCallback {
        callback::testing::FakeCallback {
            channel_names: vec!["flush".into()],
            run_hook: Box::new(|context| {
                assert!(context.channel_names().lookup_by_value("flush").is_some());
                assert!(context.callback_names().lookup_by_value("logger").is_some());
                Ok(())
            }),
            ..Default::default()
        }
    }
    let mut builder = GraphBuilder::new();
    builder.add_callback("workload", || Ok(|_: FrameworkTime| Ok(())));
    let graph = builder.build().unwrap();
    let id = graph
        .metadata()
        .callback_names
        .lookup_by_value("workload")
        .unwrap();
    let mut graph = graph
        .append_callbacks([callback_graph::ScheduledCallback::new(
            std::sync::Arc::new("logger".into()),
            Box::new(infrastructure()),
            callback_graph::CallbackSchedule::input_triggered(),
        )])
        .unwrap();
    assert_eq!(
        graph
            .metadata()
            .callback_names
            .lookup_by_value("workload")
            .unwrap(),
        id
    );
    let topology = graph.topology();
    let callbacks: Vec<_> = topology
        .callbacks
        .iter()
        .map(|callback| callback.name.as_str())
        .collect();
    assert_eq!(callbacks, ["workload", "logger"]);
    graph.configure_schedules(|_, schedule| {
        *schedule = callback_graph::CallbackSchedule::on_start()
            .with_execution_duration(std::time::Duration::ZERO);
    });
    testing::UnitTestExecutor::new_with_graph(
        graph,
        testing::UnitTestExecutorConfig {
            start_time: timestamp(),
            ..Default::default()
        },
    )
    .run_until_idle(8)
    .unwrap();
    let mut builder = GraphBuilder::new();
    builder.add_callback("logger", || Ok(infrastructure()));
    let graph = builder.build().unwrap();
    assert!(matches!(
        graph.append_callbacks([callback_graph::ScheduledCallback::new(
            std::sync::Arc::new("logger".into()),
            Box::new(infrastructure()),
            callback_graph::CallbackSchedule::input_triggered(),
        )]),
        Err(GraphBuildError::DuplicateCallback(_))
    ));
    assert!(matches!(
        GraphBuilder::new().build().unwrap().append_callbacks([
            callback_graph::ScheduledCallback::new(
                std::sync::Arc::new("logger".into()),
                Box::new(infrastructure()),
                callback_graph::CallbackSchedule::periodic(std::time::Duration::ZERO),
            )
        ]),
        Err(GraphBuildError::ZeroPeriod(_))
    ));
}

#[test]
fn runtime_declarations_wire_fanin_and_fanout_before_factories_run() {
    let mut declarations = [ChannelPlan::<u64>::new("a"), ChannelPlan::<u64>::new("b")];
    let first_input = declarations[0].subscriber(4);
    let source_channels = [0, 1, 0];
    let sources: Vec<_> = source_channels
        .iter()
        .map(|&index| declarations[index].publisher(1))
        .collect();
    // Declarations can be expanded after publishers have been described.
    let second_input = declarations[1].subscriber(2);
    let fanout = declarations[0].subscriber(1);
    assert_eq!(declarations[0].publisher_capacity(&sources[0]).unwrap(), 13);
    assert_eq!(declarations[1].publisher_capacity(&sources[1]).unwrap(), 6);
    let [a, b] = declarations;
    let storage = (a.allocate().unwrap(), b.allocate().unwrap());
    assert_eq!(storage.0.name(), "a");
    assert_eq!(storage.1.name(), "b");

    let (mut graph, first, second, fanout) = {
        let bindings = [storage.0.bind(), storage.1.bind()];
        let mut builder = GraphBuilder::new();
        for (index, key) in sources.iter().enumerate() {
            let bindings = &bindings[source_channels[index]];
            builder.add_callback(format!("source-{index}"), move || {
                let mut publisher = bindings.take_publisher(key)?;
                Ok(move |timestamp| {
                    publisher.publish(index as u64 + 1)?;
                    publisher.flush(timestamp);
                    Ok(())
                })
            });
        }
        let first = bindings[0].take_subscriber(&first_input).unwrap();
        let second = bindings[1].take_subscriber(&second_input).unwrap();
        let fanout = bindings[0].take_subscriber(&fanout).unwrap();
        let mut graph = builder.build().unwrap();
        graph.configure_schedules(|_, schedule| {
            *schedule = callback_graph::CallbackSchedule::on_start()
                .with_execution_duration(std::time::Duration::from_nanos(1));
        });
        (
            testing::UnitTestExecutor::new_with_graph(
                graph,
                testing::UnitTestExecutorConfig {
                    start_time: timestamp(),
                    virtual_pool_threads: ThreadPoolConfigList::try_from([3]).unwrap(),
                    ..Default::default()
                },
            ),
            first,
            second,
            fanout,
        )
    }; // Bindings and factory borrows end before graph execution.

    std::thread::scope(|scope| {
        scope
            .spawn(move || graph.run_until_idle(8).unwrap())
            .join()
            .unwrap();
    }); // Callback graph and publishers have been destroyed on the worker.
    first.update();
    second.update();
    fanout.update();
    assert_eq!(
        first
            .input_forwardable()
            .drain()
            .map(|p| p.message)
            .collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(second.input_forwardable().pop().unwrap().message, 2);
    assert_eq!(fanout.writer_drops(), 1);
    let retained = fanout.input_forwardable().pop().unwrap();
    drop((first, second, fanout));
    assert_eq!(retained.message, 3);
    assert_eq!(retained.header.published_at, timestamp());
}

#[test]
fn factories_connect_borrowed_forwarding_across_channels() {
    let mut sources = ChannelPlan::<u64>::new("source");
    let source_key = sources.publisher(1);
    let forward_input = sources.subscriber(1);
    let mut forwards = ChannelPlan::new("forwarded");
    let forward_key = forwards.publisher(1);
    let fixture_key = forwards.subscriber(1);
    sources
        .reserve_retained(
            &source_key,
            forwards.publisher_capacity(&forward_key).unwrap(),
        )
        .unwrap();
    let storage = (sources.allocate().unwrap(), forwards.allocate().unwrap());

    let (mut graph, fixture) = {
        let source_bindings = storage.0.bind();
        let forward_bindings = storage.1.bind();
        let mut builder = GraphBuilder::new();
        builder.add_callback("source", || {
            let mut publisher = source_bindings.take_publisher(&source_key)?;
            Ok(move |timestamp| {
                publisher.publish(42)?;
                publisher.flush(timestamp);
                Ok(())
            })
        });
        builder.add_callback("forward", || {
            let input = source_bindings.take_subscriber(&forward_input)?;
            let mut publisher = forward_bindings.take_publisher(&forward_key)?;
            Ok(move |timestamp| {
                input.update();
                for message in input.input_forwardable().drain() {
                    publisher.publish(Forwarded::new(String::from("forwarded"), message))?;
                }
                publisher.flush(timestamp);
                Ok(())
            })
        });
        let fixture = forward_bindings.take_subscriber(&fixture_key).unwrap();
        let mut graph = builder.build().unwrap();
        graph.configure_schedules(|_, schedule| {
            *schedule = callback_graph::CallbackSchedule::on_start()
                .with_execution_duration(std::time::Duration::ZERO);
        });
        (
            testing::UnitTestExecutor::new_with_graph(
                graph,
                testing::UnitTestExecutorConfig {
                    start_time: timestamp(),
                    ..Default::default()
                },
            ),
            fixture,
        )
    };
    graph.run_until_idle(8).unwrap();
    fixture.update();
    let retained = fixture.input_forwardable().pop().unwrap();
    drop((graph, fixture));
    assert_eq!(retained.message.message, "forwarded");
    assert_eq!(retained.message.forwarded_messages.message, 42);
}

#[test]
fn keys_check_channel_names_and_single_endpoint_ownership() {
    let mut first = ChannelPlan::<u64>::new("first");
    let publisher = first.publisher(1);
    let subscriber = first.subscriber(1);
    let mut second = ChannelPlan::<u64>::new("second");
    let foreign_pub = second.publisher(1);
    let foreign_sub = second.subscriber(1);
    assert_eq!(
        first.reserve_retained(&foreign_pub, 1),
        Err(StorageError::ForeignPublisherKey)
    );
    let storage = (first.allocate().unwrap(), second.allocate().unwrap());
    let bindings = storage.0.bind();
    assert!(matches!(
        bindings.take_publisher(&foreign_pub),
        Err(EndpointError::WrongChannel)
    ));
    assert!(matches!(
        bindings.take_subscriber(&foreign_sub),
        Err(EndpointError::WrongChannel)
    ));
    let _publisher = bindings.take_publisher(&publisher).unwrap();
    assert!(matches!(
        bindings.take_publisher(&publisher.clone()),
        Err(EndpointError::AlreadyTaken)
    ));
    let _subscriber = bindings.take_subscriber(&subscriber).unwrap();
    assert!(matches!(
        bindings.take_subscriber(&subscriber.clone()),
        Err(EndpointError::AlreadyTaken)
    ));
}

#[test]
fn disconnected_subscriber_capacity_is_validated_before_allocation() {
    let mut disconnected = ChannelPlan::<u64>::new("no-publisher");
    disconnected.subscriber(0);
    assert!(matches!(
        disconnected.allocate(),
        Err(StorageError::ZeroSubscriberCapacity)
    ));
}

struct Counted(Arc<AtomicUsize>);
impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn factory_failure_drops_already_built_callbacks_and_their_pending_loans() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut declarations = ChannelPlan::<Counted>::new("pending");
    let key = declarations.publisher(1);
    let storage = declarations.allocate().unwrap();
    let bindings = storage.bind();
    let mut builder = GraphBuilder::new();
    builder.add_callback("first", || {
        let mut publisher = bindings.take_publisher(&key)?;
        publisher.publish(Counted(drops.clone())).unwrap();
        Ok(move |timestamp| {
            publisher.flush(timestamp);
            Ok(())
        })
    });
    builder.add_callback("second", || {
        let _duplicate = bindings.take_publisher(&key)?;
        Ok(|_| Ok(()))
    });
    match builder.build() {
        Err(GraphBuildError::Factory { callback, source }) => {
            assert_eq!(callback, "second");
            assert_eq!(
                source.downcast_ref::<EndpointError>(),
                Some(&EndpointError::AlreadyTaken)
            );
        }
        _ => panic!("expected a factory failure"),
    }
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    let rebuilt = storage.bind();
    rebuilt
        .take_publisher(&key)
        .unwrap()
        .publish(Counted(drops.clone()))
        .unwrap();
    assert_eq!(drops.load(Ordering::Relaxed), 2);
}

#[test]
fn duplicate_callback_names_do_not_run_factories() {
    let invoked = AtomicUsize::new(0);
    let mut builder = GraphBuilder::new();
    for _ in 0..2 {
        builder.add_callback("duplicate", || {
            invoked.fetch_add(1, Ordering::Relaxed);
            Ok(|_| Ok(()))
        });
    }
    assert!(
        matches!(builder.build(), Err(GraphBuildError::DuplicateCallback(name)) if name == "duplicate")
    );
    assert_eq!(invoked.load(Ordering::Relaxed), 0);
}

#[test]
fn step_error_preserves_published_messages_and_skips_later_callbacks() {
    let mut declarations = ChannelPlan::<u64>::new("output");
    let publisher = declarations.publisher(1);
    let subscriber = declarations.subscriber(1);
    let storage = declarations.allocate().unwrap();
    let bindings = storage.bind();
    let fixture = bindings.take_subscriber(&subscriber).unwrap();
    let later_calls = Arc::new(AtomicUsize::new(0));
    let mut builder = GraphBuilder::new();
    builder.add_callback("publish", || {
        let mut publisher = bindings.take_publisher(&publisher)?;
        Ok(move |timestamp| {
            publisher.publish(7)?;
            publisher.flush(timestamp);
            Ok(())
        })
    });
    builder.add_callback("fail", || Ok(|_| Err(LoanError::ArenaExhausted)));
    let calls = later_calls.clone();
    builder.add_callback("later", move || {
        Ok(move |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
    });
    let mut graph = builder.build().unwrap();
    graph.configure_schedules(|_, schedule| {
        *schedule = callback_graph::CallbackSchedule::on_start()
            .with_execution_duration(std::time::Duration::ZERO);
    });
    let mut graph = testing::UnitTestExecutor::new_with_graph(
        graph,
        testing::UnitTestExecutorConfig {
            start_time: timestamp(),
            ..Default::default()
        },
    );
    let error = graph.run_until_idle(8).unwrap_err();
    assert!(
        matches!(error, testing::StepError::Callback { callback, failure: testing::BatchFailure::Callback(LoanError::ArenaExhausted) } if callback == "fail")
    );
    assert_eq!(later_calls.load(Ordering::Relaxed), 0);
    drop((graph, bindings));
    fixture.update();
    assert_eq!(fixture.input_forwardable().pop().unwrap().message, 7);
}

#[test]
fn callbacks_without_triggers_or_timers_are_not_runnable() {
    use callback_graph::CallbackSchedule;
    use std::time::Duration;

    let mut builder = GraphBuilder::new();
    builder.add_callback("dead", || Ok(|_: FrameworkTime| Ok(())));
    let dead = builder.build().unwrap();
    assert!(matches!(
        dead.validate_runnable(),
        Err(GraphBuildError::NeverRuns(name)) if name == "dead"
    ));

    let mut builder = GraphBuilder::new();
    builder.add_scheduled_callback("start", CallbackSchedule::on_start(), || {
        Ok(|_: FrameworkTime| Ok(()))
    });
    assert!(builder.build().unwrap().validate_runnable().is_ok());

    let mut builder = GraphBuilder::new();
    builder.add_scheduled_callback(
        "periodic",
        CallbackSchedule::periodic(Duration::from_nanos(1)),
        || Ok(|_: FrameworkTime| Ok(())),
    );
    assert!(builder.build().unwrap().validate_runnable().is_ok());
}

#[test]
fn schedule_constructors_have_explicit_trigger_defaults() {
    use callback_graph::CallbackSchedule;
    use std::time::Duration;

    assert!(!CallbackSchedule::input_triggered().run_on_start);
    assert!(CallbackSchedule::on_start().run_on_start);
    let periodic = CallbackSchedule::periodic(Duration::from_nanos(5));
    assert!(periodic.run_on_start);
    assert_eq!(periodic.period, Some(Duration::from_nanos(5)));
}
