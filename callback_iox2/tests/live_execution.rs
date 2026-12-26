use callback::callback;
use callback::time::FrameworkTime;
use callback_graph::{GraphBuilder, GraphPlan};
use callback_iox2::*;
use callback_iox2::{Iox2ChannelConfig, Iox2Event, Iox2NotifyOutput};
use callback_iox2::{Iox2OptionalInput, Iox2Runtime};
use crossbeam::channel::Sender;
use live_executor::LiveExecutor;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn name() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "cfw_live_ipc_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

struct ReceiverCallback {
    index: usize,
    received: Sender<(usize, u64, FrameworkTime, u64)>,
}
#[callback]
impl ReceiverCallback {
    fn run(&mut self, input: Iox2OptionalInput<u64>, event: Iox2Event) {
        if let Some(&value) = input.value() {
            let count = event.events().map(|record| record.count).sum();
            self.received
                .send((
                    self.index,
                    value,
                    input.header().unwrap().published_at,
                    count,
                ))
                .unwrap();
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn pre_start_notification_wakes_each_listener_without_periodic_polling() {
    let runtime = Iox2Runtime::new().unwrap();
    let channel = name();
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let first = plan.ipc_subscriber::<u64>(&channel, 1).unwrap();
    let second = plan.ipc_subscriber::<u64>(&channel, 1).unwrap();
    let publisher_key = plan.ipc_publisher::<u64>(&channel, 1).unwrap();
    let first_event = plan.event(&channel, 1).unwrap();
    let second_event = plan.event(&channel, 1).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut publisher = bindings
        .ipc::<u64>(&channel)
        .unwrap()
        .take_publisher(&publisher_key)
        .unwrap();
    let (sent, received) = crossbeam::channel::bounded(2);
    let mut graph = GraphBuilder::with_channel_names([channel.as_str()]);
    graph.add_callback("first", || {
        let declaration =
            ReceiverCallbackDeclaration::from_keys(first.clone(), first_event.clone());
        Ok(ReceiverCallback {
            index: 0,
            received: sent.clone(),
        }
        .bind(
            declaration,
            bindings.ipc::<u64>(&channel)?,
            bindings.events(&channel)?,
        )?)
    });
    graph.add_callback("second", || {
        let declaration =
            ReceiverCallbackDeclaration::from_keys(second.clone(), second_event.clone());
        Ok(ReceiverCallback {
            index: 1,
            received: sent.clone(),
        }
        .bind(
            declaration,
            bindings.ipc::<u64>(&channel)?,
            bindings.events(&channel)?,
        )?)
    });
    let mut graph = graph.build().unwrap();
    bindings.build_plugin_runtimes(&mut graph).unwrap();
    let stamp = FrameworkTime::from_nanos(77);
    publisher.loan(42).unwrap().send();
    publisher.flush(stamp);
    let executor = LiveExecutor::new(
        callback_graph::ThreadPoolConfig::try_from(2).unwrap(),
        graph,
    )
    .unwrap();
    let stop = executor.stop_signal();
    let mut messages = executor
        .run_with(|_| {
            (0..2)
                .map(|_| received.recv_timeout(Duration::from_secs(20)).unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap();
    messages.sort_by_key(|m| m.0);
    assert_eq!(
        messages.iter().map(|m| (m.0, m.1, m.2)).collect::<Vec<_>>(),
        [(0, 42, stamp), (1, 42, stamp)]
    );
    assert!(messages.iter().all(|m| m.3 >= 1));
    assert!(stop.is_stopped());
    stop.request_stop();
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn controller_panic_wakes_and_joins_an_idle_readiness_thread() {
    let runtime = Iox2Runtime::new().unwrap();
    let channel = name();
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let input = plan.ipc_subscriber::<u64>(&channel, 1).unwrap();
    let event = plan.event(&channel, 1).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let (sent, _) = crossbeam::channel::bounded(1);
    let mut graph = GraphBuilder::with_channel_names([channel.as_str()]);
    graph.add_callback("idle", || {
        let declaration = ReceiverCallbackDeclaration::from_keys(input.clone(), event.clone());
        Ok(ReceiverCallback {
            index: 0,
            received: sent,
        }
        .bind(
            declaration,
            bindings.ipc::<u64>(&channel)?,
            bindings.events(&channel)?,
        )?)
    });
    let mut graph = graph.build().unwrap();
    bindings.build_plugin_runtimes(&mut graph).unwrap();
    let executor = LiveExecutor::new(
        callback_graph::ThreadPoolConfig::try_from(2).unwrap(),
        graph,
    )
    .unwrap();
    let stop = executor.stop_signal();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        executor.run_with(|_| panic!("controller failed"))
    }));
    assert!(result.is_err());
    assert!(stop.is_stopped());
}

struct Notify;
#[callback]
impl Notify {
    fn run(&self, output: Iox2NotifyOutput) {
        output.send();
    }
}
struct Events {
    sent: Sender<usize>,
}
#[callback]
impl Events {
    fn run(&self, input: Iox2Event) {
        for record in input.events() {
            self.sent.send(record.event_id.as_value()).unwrap();
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn standalone_notifier_dispatches_configured_event_id() {
    let runtime = Iox2Runtime::new().unwrap();
    let channel = name();
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    plan.set_ipc_service_limits(
        &channel,
        Iox2ChannelConfig {
            event_id_max_value: 3,
            ..Default::default()
        },
    );
    let notifier = plan.notifier_with_id(&channel, 3).unwrap();
    let event = plan.event(&channel, 1).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let (sent, received) = crossbeam::channel::bounded(1);
    let mut builder = GraphBuilder::with_channel_names([channel.as_str()]);
    builder.add_scheduled_callback(
        "notify",
        callback_graph::CallbackSchedule::on_start(),
        || {
            Ok(Notify.bind(
                NotifyDeclaration::from_keys(notifier.clone()),
                bindings.events(&channel)?,
            )?)
        },
    );
    builder.add_callback("events", || {
        Ok(Events { sent }.bind(
            EventsDeclaration::from_keys(event.clone()),
            bindings.events(&channel)?,
        )?)
    });
    let mut graph = builder.build().unwrap();
    bindings.build_plugin_runtimes(&mut graph).unwrap();
    let executor = LiveExecutor::new(
        callback_graph::ThreadPoolConfig::try_from(2).unwrap(),
        graph,
    )
    .unwrap();
    let id = executor
        .run_with(|_| received.recv_timeout(Duration::from_secs(20)).unwrap())
        .unwrap();
    assert_eq!(id, 3);
}

struct Gated {
    sent: Sender<u64>,
}
#[callback]
impl Gated {
    fn run(
        &self,
        #[cfw(trigger = true)] mut required: callback::RequiredInput<u64>,
        event: Iox2Event,
    ) {
        required.clear();
        self.sent.send(event.count()).unwrap();
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn event_is_retained_until_required_native_input_allows_execution() {
    struct Noop;
    impl callback::wake::Wake for Noop {
        fn wake(&self) {}
        fn readiness_changed(&self) {}
    }
    let runtime = Iox2Runtime::new().unwrap();
    let channel = name();
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let mut input = callback::ChannelPlan::<u64>::new("required");
    let input_subscriber = input.subscriber(1);
    let input_publisher = input.publisher(1);
    let event = plan.event(&channel, 1).unwrap();
    let input_storage = input.allocate().unwrap();
    let event_storage = plan.allocate().unwrap();
    let input_bindings = input_storage.bind();
    let graph_bindings = event_storage.bind().unwrap();
    let declaration = GatedDeclaration::from_keys(input_subscriber, event.clone());
    let (sent, received) = crossbeam::channel::bounded(2);
    let mut callback = Gated { sent }
        .bind(
            declaration,
            &input_bindings,
            graph_bindings.events(&channel).unwrap(),
        )
        .unwrap();
    callback::Callback::set_waker(&mut callback, std::sync::Arc::new(Noop));
    let mut source = input_bindings.take_publisher(&input_publisher).unwrap();
    let mut event_source = graph_bindings
        .events(&channel)
        .unwrap()
        .take_publisher()
        .unwrap();
    let callback_name = Arc::new(callback::CallbackName::from("gated"));
    let channels = Default::default();
    let mut callbacks = callback::CallbackNameInterner::default();
    let callback_id = callbacks.intern(callback_name.as_str());
    let context = callback::Context::new(
        FrameworkTime::from_nanos(0),
        &callback_name,
        callback_id,
        &channels,
        &callbacks,
        &callback::executor::NoopStopSignal,
    );
    event_source
        .publish(callback_iox2::EventRecord {
            event_id: iceoryx2::prelude::EventId::new(0),
            count: 3,
        })
        .unwrap();
    event_source.flush(context.now());
    assert!(!callback::execute_callback(&mut callback, &context).unwrap());
    for expected in [3, 0] {
        source.publish(1).unwrap();
        source.flush(context.now());
        assert!(callback::execute_callback(&mut callback, &context).unwrap());
        assert_eq!(received.recv().unwrap(), expected);
    }
}
