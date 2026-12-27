//! iceoryx2 unit-test builder and executor extensions.
use ::testing::{
    CaptureSources, FixtureDeclaration, InputPump, TestInput, TestOutput, TestPlugin, TimeSource,
    UnitTestExecutor, UnitTestExecutorBuilder,
};
use callback::message::{Message, MessageHeader};
use callback_graph::{BuildError, GraphPlan};
use callback_iox2::{
    EventRecord, Iox2ChannelConfig, Iox2LoanError, Iox2OptionalInput, Iox2Publisher, Iox2Runtime,
    Iox2SpanInput, Iox2Subscriber,
};
use iceoryx2::prelude::{EventId, ZeroCopySend};
use plugin_iox2::{Iox2GraphBindingsExt, Iox2GraphPlanExt, Iox2Plugin};
use simulation_executor_iox2::Iox2SimulationExt;
use std::{
    any::Any,
    collections::VecDeque,
    fmt::Debug,
    sync::{Arc, Mutex, Weak},
};

#[derive(Default)]
pub struct Iox2BuilderState {
    runtime: Option<Arc<Iox2Runtime>>,
    ipc_limits: std::collections::BTreeMap<String, Iox2ChannelConfig>,
}

impl TestPlugin for Iox2BuilderState {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn configure_plan(&self, plan: &mut GraphPlan) -> Result<(), BuildError> {
        if let Some(runtime) = &self.runtime {
            plan.install_plugin(Iox2Plugin::with_runtime(runtime.clone()));
        }
        for (channel, limits) in &self.ipc_limits {
            plan.set_ipc_service_limits(channel.clone(), limits.clone());
        }
        Ok(())
    }
}

pub const DEFAULT_IPC_TEST_SUBSCRIBER_CAPACITY: usize = 1024;

pub struct TestNotifier {
    input: TestInput<EventRecord>,
}
impl TestNotifier {
    pub fn try_notify(&mut self, event_id: EventId, count: u64) -> Result<(), BuildError> {
        self.input.try_send(EventRecord { event_id, count })
    }
    pub fn notify(&mut self, event_id: EventId, count: u64) {
        self.try_notify(event_id, count)
            .expect("test event notification failed");
    }
    pub fn try_notify_at(
        &mut self,
        at: callback::time::FrameworkTime,
        event_id: EventId,
        count: u64,
    ) -> Result<(), BuildError> {
        self.input.try_send_at(at, EventRecord { event_id, count })
    }
    pub fn notify_at(&mut self, at: callback::time::FrameworkTime, event_id: EventId, count: u64) {
        self.try_notify_at(at, event_id, count)
            .expect("test event scheduling failed");
    }
}

struct IpcPump<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    publisher: Arc<Mutex<Iox2Publisher<T>>>,
    queue: testing::Queue<T>,
}
impl<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> InputPump<'a> for IpcPump<T> {
    fn schedule(
        &mut self,
        simulation: &mut simulation_executor::SimulationState<'a>,
    ) -> Result<(), simulation_executor::StepError> {
        let batch = std::mem::take(&mut *self.queue.lock().unwrap());
        for (at, value) in batch {
            simulation.schedule_iox2_input(at, self.publisher.clone(), value)?;
        }
        Ok(())
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Drop for IpcPump<T> {
    fn drop(&mut self) {
        let pending = std::mem::take(&mut *self.queue.lock().unwrap_or_else(|p| p.into_inner()));
        drop(pending);
    }
}

fn input_fixture<T: Debug + ZeroCopySend + Send + Sync + 'static>(
    channel: String,
    queue: testing::Queue<T>,
) -> FixtureDeclaration {
    Box::new(move |plan| {
        plan.require(&channel, false)?;
        let key = plan.iox2::<T>(&channel)?.publisher(1);
        Ok(Box::new(move |bindings, executor| {
            executor.push_input(Box::new(IpcPump {
                publisher: Arc::new(Mutex::new(
                    bindings.ipc::<T>(&channel)?.take_publisher(&key)?,
                )),
                queue,
            }));
            Ok(())
        }))
    })
}

fn output_fixture<T: Debug + ZeroCopySend + Send + Sync + 'static>(
    channel: String,
    capacity: usize,
    capture_sources: CaptureSources,
) -> FixtureDeclaration {
    Box::new(move |plan| {
        plan.require(&channel, true)?;
        let sources = plan.ipc_workload_publishers::<T>(&channel)?;
        let key = plan.iox2::<T>(&channel)?.subscriber(capacity);
        if capture_sources == CaptureSources::CallbackOutputs {
            plan.iox2::<T>(&channel)?
                .restrict_subscriber_sources(&key, &sources)?;
        }
        Ok(Box::new(move |bindings, executor| {
            executor.push_capture(Box::new(Iox2Capture(
                bindings.ipc::<T>(&channel)?.take_subscriber(&key)?,
            )));
            Ok(())
        }))
    })
}

struct Iox2Capture<T: Debug + ZeroCopySend + Send + Sync + 'static>(Iox2Subscriber<T>);
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> testing::Capture for Iox2Capture<T> {
    fn try_consume(
        &self,
        inspect: &mut dyn FnMut(usize, &dyn Any),
    ) -> (usize, testing::DroppedMessages) {
        self.0.update();
        assert_eq!(self.0.receive_errors(), 0, "IPC capture receive failed");
        let count = self.0.inspect_messages(|i, message| inspect(i, message));
        (count, testing::DroppedMessages::default())
    }
    fn try_peek(
        &self,
        inspect: &mut dyn FnMut(usize, &dyn Any),
    ) -> (usize, testing::DroppedMessages) {
        self.0.update();
        assert_eq!(self.0.receive_errors(), 0, "IPC capture receive failed");
        let input = Iox2SpanInput::new(&self.0);
        for (index, message) in input.inputs().enumerate() {
            inspect(index, message);
        }
        (input.len(), testing::DroppedMessages::default())
    }
    fn message_count(&self) -> usize {
        self.0.update();
        Iox2SpanInput::new(&self.0).len()
    }
}

struct EventPump {
    channel: String,
    queue: testing::Queue<EventRecord>,
}
impl<'a> InputPump<'a> for EventPump {
    fn schedule(
        &mut self,
        simulation: &mut simulation_executor::SimulationState<'a>,
    ) -> Result<(), simulation_executor::StepError> {
        let batch = std::mem::take(&mut *self.queue.lock().unwrap());
        for (at, record) in batch {
            simulation.schedule_event(at, &self.channel, record.event_id, record.count)?;
        }
        Ok(())
    }
}

pub trait Iox2TestingBuilderExt {
    fn set_ipc_service_limits(
        &mut self,
        channel: impl Into<String>,
        limits: Iox2ChannelConfig,
    ) -> &mut Self;
    fn with_iox2_runtime(self, runtime: Arc<Iox2Runtime>) -> Self;
    fn add_iox2_test_publisher<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
    ) -> TestInput<T>;
    fn add_iox2_test_subscriber<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
    ) -> TestOutput<T>;
    fn add_iox2_test_subscriber_with_capacity<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
        capacity: usize,
    ) -> TestOutput<T>;
    fn add_iox2_test_subscriber_with_sources<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
        capacity: usize,
        sources: CaptureSources,
    ) -> TestOutput<T>;
    fn add_iox2_test_notifier(&mut self, channel: &str) -> TestNotifier;
}

impl Iox2TestingBuilderExt for UnitTestExecutorBuilder {
    fn set_ipc_service_limits(
        &mut self,
        channel: impl Into<String>,
        limits: Iox2ChannelConfig,
    ) -> &mut Self {
        self.plugin_mut::<Iox2BuilderState>()
            .ipc_limits
            .insert(channel.into(), limits);
        self
    }
    fn with_iox2_runtime(mut self, runtime: Arc<Iox2Runtime>) -> Self {
        self.plugin_mut::<Iox2BuilderState>().runtime = Some(runtime);
        self
    }
    fn add_iox2_test_publisher<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
    ) -> TestInput<T> {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let fixture = input_fixture(channel.into(), queue.clone());
        self.register_test_input(queue, fixture)
    }
    fn add_iox2_test_subscriber<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
    ) -> TestOutput<T> {
        self.add_iox2_test_subscriber_with_capacity(channel, DEFAULT_IPC_TEST_SUBSCRIBER_CAPACITY)
    }
    fn add_iox2_test_subscriber_with_capacity<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
        capacity: usize,
    ) -> TestOutput<T> {
        self.add_iox2_test_subscriber_with_sources(
            channel,
            capacity,
            CaptureSources::CallbackOutputs,
        )
    }
    fn add_iox2_test_subscriber_with_sources<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
        capacity: usize,
        sources: CaptureSources,
    ) -> TestOutput<T> {
        let fixture = output_fixture::<T>(channel.into(), capacity, sources);
        self.register_test_output(fixture)
    }
    fn add_iox2_test_notifier(&mut self, channel: &str) -> TestNotifier {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let pump_queue = queue.clone();
        let channel = channel.to_owned();
        let fixture: FixtureDeclaration = Box::new(move |plan| {
            plan.require_event(&channel)?;
            let channel = channel.clone();
            Ok(Box::new(move |_, executor| {
                executor.push_input(Box::new(EventPump {
                    channel: channel.clone(),
                    queue: pump_queue.clone(),
                }));
                Ok(())
            }))
        });
        let input = self.register_test_input(queue, fixture);
        TestNotifier { input }
    }
}

/// Publishes real middleware samples without implicit event notifications.
pub struct Iox2TestPublisher<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    publisher: Iox2Publisher<T>,
    time: Arc<TimeSource>,
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2TestPublisher<T> {
    pub fn channel(&self) -> &str {
        self.publisher.channel_name()
    }
    pub fn try_send(&self, value: T) -> Result<(), Iox2LoanError> {
        self.publisher
            .publish_with_header(MessageHeader::new(self.time.get()), value)
    }
    pub fn send(&self, value: T) {
        self.try_send(value)
            .expect("iox2 fixture publication failed");
    }
    pub fn send_with_header(&self, header: MessageHeader, value: T) {
        self.publisher
            .publish_with_header(header, value)
            .expect("iox2 fixture publication failed");
    }
}

struct NotifierPump {
    channel: String,
    queue: Arc<Mutex<VecDeque<EventRecord>>>,
}
impl<'a> InputPump<'a> for NotifierPump {
    fn schedule(
        &mut self,
        simulation: &mut simulation_executor::SimulationState<'a>,
    ) -> Result<(), simulation_executor::StepError> {
        let at = simulation.current_time();
        let batch = std::mem::take(&mut *self.queue.lock().unwrap());
        for record in batch {
            simulation.schedule_event(at, &self.channel, record.event_id, record.count)?;
        }
        Ok(())
    }
}

pub struct Iox2TestNotifier {
    channel: String,
    queue: Weak<Mutex<VecDeque<EventRecord>>>,
}
impl Iox2TestNotifier {
    pub fn channel(&self) -> &str {
        &self.channel
    }
    pub fn notify(&self, id: EventId, count: u64) {
        let queue = self.queue.upgrade().expect("unit test executor is closed");
        queue.lock().unwrap().push_back(EventRecord {
            event_id: id,
            count,
        });
    }
}

/// Capture endpoint with middleware-owned samples copied into test-owned values.
pub struct Iox2TestSubscriber<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    subscriber: Iox2Subscriber<T>,
}
impl<T: Debug + ZeroCopySend + Send + Sync + Clone + 'static> Iox2TestSubscriber<T> {
    pub fn try_messages(&self) -> Result<Vec<Message<T>>, &'static str> {
        self.subscriber.update();
        if self.subscriber.receive_errors() != 0 {
            return Err("iox2 fixture receive failed");
        }
        let messages: Vec<_> = Iox2SpanInput::new(&self.subscriber)
            .inputs()
            .cloned()
            .collect();
        let mut input = Iox2OptionalInput::new(&self.subscriber);
        for _ in 0..messages.len() {
            input.clear();
        }
        Ok(messages)
    }
    pub fn messages(&self) -> Vec<Message<T>> {
        self.try_messages().expect("iox2 fixture capture failed")
    }
    pub fn peek(&self, mut inspect: impl FnMut(usize, &Message<T>)) -> usize {
        self.subscriber.update();
        assert_eq!(
            self.subscriber.receive_errors(),
            0,
            "iox2 fixture peek failed"
        );
        let input = Iox2SpanInput::new(&self.subscriber);
        for (index, message) in input.inputs().enumerate() {
            inspect(index, message);
        }
        input.len()
    }
    pub fn message_count(&self) -> usize {
        self.subscriber.update();
        Iox2SpanInput::new(&self.subscriber).len()
    }
}

pub trait Iox2TestingExecutorExt {
    fn add_iox2_test_publisher<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        publisher: Iox2Publisher<T>,
    ) -> Iox2TestPublisher<T>;
    fn add_iox2_test_notifier(&mut self, channel: &str) -> Iox2TestNotifier;
    fn add_iox2_test_subscriber<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        subscriber: Iox2Subscriber<T>,
    ) -> Iox2TestSubscriber<T>;
}
impl Iox2TestingExecutorExt for UnitTestExecutor<'_> {
    fn add_iox2_test_publisher<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        publisher: Iox2Publisher<T>,
    ) -> Iox2TestPublisher<T> {
        Iox2TestPublisher {
            publisher,
            time: self.time_source(),
        }
    }
    fn add_iox2_test_notifier(&mut self, channel: &str) -> Iox2TestNotifier {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        self.push_input(Box::new(NotifierPump {
            channel: channel.to_owned(),
            queue: queue.clone(),
        }));
        Iox2TestNotifier {
            channel: channel.into(),
            queue: Arc::downgrade(&queue),
        }
    }
    fn add_iox2_test_subscriber<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        subscriber: Iox2Subscriber<T>,
    ) -> Iox2TestSubscriber<T> {
        Iox2TestSubscriber { subscriber }
    }
}

// keep imports used by extension API
