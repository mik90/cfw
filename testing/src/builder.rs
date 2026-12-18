//! High-level test construction with scoped, externally owned arena storage.
use crate::{
    DEFAULT_TEST_SUBSCRIBER_CAPACITY, DroppedMessages, TestSubscriber, TimeSource,
    UnitTestExecutor, UnitTestExecutorConfig,
};
use callback::{Publisher, SubscriberPolicy, message::Message, time::FrameworkTime};
use callback_graph::{
    ApplicationBuilder, BuildError, CallbackDefinition, CallbackSchedule, GraphBindings, GraphPlan,
    GraphStorage,
};
use std::{
    any::Any,
    cell::RefCell,
    collections::VecDeque,
    marker::PhantomData,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

/// Required modeled duration. Zero is supported only when explicitly supplied.
pub enum ExecutionDuration {
    Fixed(Duration),
    Dynamic(Arc<dyn Fn() -> Duration + Send + Sync>),
}
impl From<Duration> for ExecutionDuration {
    fn from(value: Duration) -> Self {
        Self::Fixed(value)
    }
}
impl ExecutionDuration {
    pub fn dynamic(f: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        Self::Dynamic(Arc::new(f))
    }
    fn apply(self, schedule: CallbackSchedule) -> CallbackSchedule {
        match self {
            Self::Fixed(value) => schedule.with_execution_duration(value),
            Self::Dynamic(f) => schedule.with_execution_duration_callback(move || f()),
        }
    }
}

struct Session {
    phase: AtomicU8,
    time: Arc<TimeSource>,
}
impl Session {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            phase: AtomicU8::new(0),
            time: Arc::new(TimeSource::new(FrameworkTime::from_nanos(0))),
        })
    }
    fn check(&self) -> Result<(), BuildError> {
        match self.phase.load(Ordering::Acquire) {
            1 => Ok(()),
            0 => Err(BuildError(
                "test input is not active until build/run completes construction".into(),
            )),
            _ => Err(BuildError("test session is closed".into())),
        }
    }
}
pub(crate) struct SessionGuard(Arc<Session>);
impl SessionGuard {
    pub(crate) fn close(&self) {
        self.0.phase.store(2, Ordering::Release);
    }
}
impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.close();
    }
}
pub type Queue<T> = Arc<Mutex<VecDeque<(FrameworkTime, T)>>>;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureSources {
    #[default]
    CallbackOutputs,
    AllPublishers,
}

/// Owned injection handle, freely movable into the test closure. Values are
/// scheduled on send and published at their simulated input boundary.
pub struct TestInput<T> {
    queue: Queue<T>,
    session: Arc<Session>,
}
impl<T> TestInput<T> {
    pub fn try_send(&mut self, value: T) -> Result<(), BuildError> {
        self.try_send_at(self.session.time.get(), value)
    }
    /// Publish when simulated time reaches `at`, before selecting ready callbacks.
    pub fn try_send_at(&mut self, at: FrameworkTime, value: T) -> Result<(), BuildError> {
        let mut queue = self.queue.lock().unwrap();
        self.session.check()?;
        if at == FrameworkTime::INVALID || at < self.session.time.get() {
            return Err(BuildError(
                "test publication requires a valid present or future time".into(),
            ));
        }
        queue.push_back((at, value));
        Ok(())
    }
    pub fn send_at(&mut self, at: FrameworkTime, value: T) {
        self.try_send_at(at, value)
            .expect("test input scheduling failed");
    }
    pub fn send(&mut self, value: T) {
        self.try_send(value).expect("test input send failed");
    }
    pub fn send_copied(&mut self, value: &T)
    where
        T: Clone,
    {
        self.send(value.clone());
    }
}

/// Typed capture identity. Message references are borrowed only during inspection;
/// payloads need not be Clone and no arena reference is stored in this handle.
pub struct TestOutput<T> {
    index: usize,
    session: Arc<Session>,
    payload: PhantomData<fn(T) -> T>,
}
impl<T: 'static> TestOutput<T> {
    fn capture<'a>(&self, executor: &'a UnitTestExecutor<'_>) -> &'a dyn Capture {
        assert!(
            executor
                .session
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(&s.0, &self.session)),
            "test output belongs to another executor"
        );
        &*executor.captures[self.index]
    }
    pub fn try_consume(
        &self,
        executor: &UnitTestExecutor<'_>,
        mut inspect: impl FnMut(usize, &Message<T>),
    ) -> (usize, DroppedMessages) {
        self.capture(executor).try_consume(&mut |index, value| {
            inspect(
                index,
                value.downcast_ref().expect("capture payload identity"),
            )
        })
    }
    pub fn consume(
        &self,
        executor: &UnitTestExecutor<'_>,
        inspect: impl FnMut(usize, &Message<T>),
    ) -> usize {
        let (count, drops) = self.try_consume(executor, inspect);
        assert!(!drops.any(), "test output overflow: {drops:?}");
        count
    }
    /// Inspect the next batch without consuming it.
    pub fn try_peek(
        &self,
        executor: &UnitTestExecutor<'_>,
        mut inspect: impl FnMut(usize, &Message<T>),
    ) -> (usize, DroppedMessages) {
        self.capture(executor).try_peek(&mut |index, value| {
            inspect(
                index,
                value.downcast_ref().expect("capture payload identity"),
            )
        })
    }
    pub fn peek(
        &self,
        executor: &UnitTestExecutor<'_>,
        inspect: impl FnMut(usize, &Message<T>),
    ) -> usize {
        let (count, drops) = self.try_peek(executor, inspect);
        assert!(!drops.any(), "test output overflow: {drops:?}");
        count
    }
    /// Messages currently available to `consume`.
    pub fn message_count(&self, executor: &UnitTestExecutor<'_>) -> usize {
        self.capture(executor).message_count()
    }
}
pub trait InputPump<'graph_storage>: Send {
    fn schedule(
        &mut self,
        simulation: &mut simulation_executor::SimulationState<'graph_storage>,
    ) -> Result<(), simulation_executor::StepError>;
}
pub trait Capture: Send {
    /// Move the next batch out of the backend reader and report it. Dropped
    /// counts are returned instead of asserted so callers choose the policy.
    fn try_consume(&self, inspect: &mut dyn FnMut(usize, &dyn Any)) -> (usize, DroppedMessages);

    fn try_peek(&self, inspect: &mut dyn FnMut(usize, &dyn Any)) -> (usize, DroppedMessages);

    /// Count of messages already staged in the reader buffer, after moving
    /// pending writer-side or middleware samples into it.
    fn message_count(&self) -> usize;
}
impl<T: Send + Sync + 'static> Capture for TestSubscriber<'_, T> {
    fn try_consume(&self, inspect: &mut dyn FnMut(usize, &dyn Any)) -> (usize, DroppedMessages) {
        TestSubscriber::try_consume(self, |i, message| inspect(i, message))
    }

    fn try_peek(&self, inspect: &mut dyn FnMut(usize, &dyn Any)) -> (usize, DroppedMessages) {
        TestSubscriber::try_peek(self, |i, message| inspect(i, message))
    }

    fn message_count(&self) -> usize {
        TestSubscriber::message_count(self)
    }
}
pub(crate) struct NativePump<'a, T> {
    pub(crate) publisher: Arc<Mutex<Publisher<'a, T>>>,
    pub(crate) queue: Queue<T>,
}
impl<'a, T: Send + Sync + 'a> InputPump<'a> for NativePump<'a, T> {
    fn schedule(
        &mut self,
        simulation: &mut simulation_executor::SimulationState<'a>,
    ) -> Result<(), simulation_executor::StepError> {
        let batch = std::mem::take(&mut *self.queue.lock().unwrap());
        for (at, value) in batch {
            let publisher = self.publisher.clone();
            simulation.schedule_at(at, move |at| {
                let mut publisher = publisher.lock().unwrap();
                publisher.publish(value).map_err(|e| format!("{e:?}"))?;
                publisher.flush(at);
                Ok(())
            })?;
        }
        Ok(())
    }
}
impl<T> Drop for NativePump<'_, T> {
    fn drop(&mut self) {
        let pending = std::mem::take(&mut *self.queue.lock().unwrap_or_else(|p| p.into_inner()));
        drop(pending);
    }
}

pub type FixtureDeclaration = Box<dyn FnOnce(&mut GraphPlan) -> Result<FixtureBinding, BuildError>>;
pub type FixtureBinding = Box<
    dyn for<'a> FnOnce(&GraphBindings<'a>, &mut UnitTestExecutor<'a>) -> Result<(), BuildError>,
>;

/// Plugin-owned builder state applied during graph planning.
pub trait TestPlugin: Any {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn configure_plan(&self, _plan: &mut GraphPlan) -> Result<(), BuildError> {
        Ok(())
    }
}

fn input_fixture<T: Send + Sync + 'static>(channel: String, queue: Queue<T>) -> FixtureDeclaration {
    Box::new(move |plan| {
        plan.require(&channel, false)?;
        let key = plan.native::<T>(&channel)?.publisher(1);
        Ok(Box::new(move |bindings, executor| {
            let publisher = bindings.native::<T>(&channel)?.take_publisher(&key)?;
            executor.inputs.push(Box::new(NativePump {
                publisher: Arc::new(Mutex::new(publisher)),
                queue,
            }));
            Ok(())
        }))
    })
}
fn output_fixture<T: Send + Sync + 'static>(
    channel: String,
    capacity: usize,
    capture_sources: CaptureSources,
) -> FixtureDeclaration {
    Box::new(move |plan| {
        plan.require(&channel, true)?;
        let sources = plan.native_workload_publishers::<T>(&channel)?;
        let key = plan.native::<T>(&channel)?.subscriber_with_policy(
            capacity,
            SubscriberPolicy {
                trigger: false,
                keep_across_runs: true,
            },
        );
        if capture_sources == CaptureSources::CallbackOutputs {
            plan.native::<T>(&channel)?
                .restrict_subscriber_sources(&key, &sources)?;
        }
        Ok(Box::new(move |bindings, executor| {
            executor.captures.push(Box::new(TestSubscriber::new(
                bindings.native::<T>(&channel)?.take_subscriber(&key)?,
            )));
            Ok(())
        }))
    })
}

/// Plans callback endpoints and fixtures before allocating any native arenas.
/// Generated callbacks supply their declarations through `callback_graph::CallbackDefinition`.
pub struct UnitTestExecutorBuilder {
    callbacks: ApplicationBuilder,
    fixtures: Vec<FixtureDeclaration>,
    captures: usize,
    config: UnitTestExecutorConfig,
    session: SessionGuard,
    plugins: Vec<Box<dyn TestPlugin>>,
}
impl Default for UnitTestExecutorBuilder {
    fn default() -> Self {
        Self::new()
    }
}
impl UnitTestExecutorBuilder {
    pub fn new() -> Self {
        Self::with_config(UnitTestExecutorConfig::default())
    }
    pub fn with_config(config: UnitTestExecutorConfig) -> Self {
        Self {
            callbacks: ApplicationBuilder::new(),
            fixtures: Vec::new(),
            captures: 0,
            config,
            session: SessionGuard(Session::new()),
            plugins: Vec::new(),
        }
    }
    /// Register an input-triggered callback with an explicit modeled duration.
    /// The returned callback registration configures per-instance input/output
    /// channels by callback argument name, before storage planning.
    /// Omitting the duration is a compile error:
    /// ```compile_fail
    /// use testing::UnitTestExecutorBuilder;
    /// use callback::callback;
    /// struct Tick;
    /// #[callback]
    /// impl Tick { fn run(&self) {} }
    /// UnitTestExecutorBuilder::new().add_callback("tick", Tick);
    /// ```
    pub fn add_callback(
        &mut self,
        name: impl Into<String>,
        callback: impl CallbackDefinition + 'static,
        duration: impl Into<ExecutionDuration>,
    ) -> &mut callback_graph::CallbackRegistration {
        let schedule = duration.into().apply(CallbackSchedule::input_triggered());
        self.callbacks
            .add_callback(name.into(), callback)
            .schedule(schedule)
    }
    /// Register timing/pool policies. The required duration argument determines
    /// modeled occupancy, overriding any duration on `schedule`.
    pub fn add_scheduled_callback(
        &mut self,
        name: impl Into<String>,
        callback: impl CallbackDefinition + 'static,
        duration: impl Into<ExecutionDuration>,
        schedule: CallbackSchedule,
    ) -> &mut callback_graph::CallbackRegistration {
        let schedule = duration.into().apply(schedule);
        self.callbacks
            .add_callback(name.into(), callback)
            .schedule(schedule)
    }
    pub fn install_plugin<P: TestPlugin>(&mut self, plugin: P) {
        self.plugins.push(Box::new(plugin));
    }
    pub fn plugin_mut<P: TestPlugin + Default>(&mut self) -> &mut P {
        if !self.plugins.iter().any(|plugin| plugin.as_any().is::<P>()) {
            self.plugins.push(Box::new(P::default()));
        }
        self.plugins
            .iter_mut()
            .find(|plugin| plugin.as_any().is::<P>())
            .unwrap()
            .as_any_mut()
            .downcast_mut::<P>()
            .unwrap()
    }
    pub fn register_test_input<T>(
        &mut self,
        queue: Queue<T>,
        fixture: FixtureDeclaration,
    ) -> TestInput<T> {
        self.fixtures.push(fixture);
        TestInput {
            queue,
            session: self.session.0.clone(),
        }
    }
    pub fn register_test_output<T>(&mut self, fixture: FixtureDeclaration) -> TestOutput<T> {
        let index = self.captures;
        self.captures += 1;
        self.fixtures.push(fixture);
        TestOutput {
            index,
            session: self.session.0.clone(),
            payload: PhantomData,
        }
    }
    pub fn add_test_publisher<T: Send + Sync + 'static>(&mut self, channel: &str) -> TestInput<T> {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        self.fixtures
            .push(input_fixture(channel.into(), queue.clone()));
        TestInput {
            queue,
            session: self.session.0.clone(),
        }
    }
    pub fn add_test_subscriber<T: Send + Sync + 'static>(
        &mut self,
        channel: &str,
    ) -> TestOutput<T> {
        self.add_test_subscriber_with_capacity(channel, DEFAULT_TEST_SUBSCRIBER_CAPACITY)
    }
    pub fn add_test_subscriber_with_capacity<T: Send + Sync + 'static>(
        &mut self,
        channel: &str,
        capacity: usize,
    ) -> TestOutput<T> {
        self.add_test_subscriber_with_sources(channel, capacity, CaptureSources::CallbackOutputs)
    }
    pub fn add_test_subscriber_with_sources<T: Send + Sync + 'static>(
        &mut self,
        channel: &str,
        capacity: usize,
        sources: CaptureSources,
    ) -> TestOutput<T> {
        let index = self.captures;
        self.captures += 1;
        self.fixtures
            .push(output_fixture::<T>(channel.into(), capacity, sources));
        TestOutput {
            index,
            session: self.session.0.clone(),
            payload: PhantomData,
        }
    }
    /// Allocate storage after validating all callback/fixture connections.
    pub fn allocate(self) -> UnitTestStorage {
        self.try_allocate().expect("could not allocate unit test")
    }
    pub fn try_allocate(self) -> Result<UnitTestStorage, BuildError> {
        let mut plan = GraphPlan::default();
        for plugin in &self.plugins {
            plugin.configure_plan(&mut plan)?;
        }
        let mut plan = self.callbacks.plan_with(plan)?;
        let fixtures = self
            .fixtures
            .into_iter()
            .map(|declare| declare(&mut plan))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(UnitTestStorage {
            storage: plan.allocate()?,
            definition: RefCell::new(Some(Definition {
                fixtures,
                config: self.config,
            })),
            session: self.session,
        })
    }
    /// Allocate and build a scoped executor, returning the closure's result.
    /// Assertion panics propagate normally. Storage-borrowing execution state
    /// cannot escape the scope:
    /// ```compile_fail
    /// use testing::UnitTestExecutorBuilder;
    /// let escaped = UnitTestExecutorBuilder::new().run(|executor| executor);
    /// ```
    pub fn run<R>(self, test: impl for<'a> FnOnce(UnitTestExecutor<'a>) -> R) -> R {
        self.try_run(test).expect("could not construct unit test")
    }
    pub fn try_run<R>(
        self,
        test: impl for<'a> FnOnce(UnitTestExecutor<'a>) -> R,
    ) -> Result<R, BuildError> {
        let storage = self.try_allocate()?;
        let executor = storage.try_build()?;
        Ok(test(executor))
    }
}
struct Definition {
    fixtures: Vec<FixtureBinding>,
    config: UnitTestExecutorConfig,
}
/// Owns test storage and the single-use callback/fixture construction state.
/// Builds an executor that borrows the storage owner.
/// Ordinary scope cleanup suffices; retained low-level messages must not outlive
/// the storage owner.
pub struct UnitTestStorage {
    storage: GraphStorage,
    definition: RefCell<Option<Definition>>,
    session: SessionGuard,
}
impl UnitTestStorage {
    pub fn topology(&self) -> &callback_graph::Topology {
        self.storage.topology()
    }
    pub fn build(&self) -> UnitTestExecutor<'_> {
        self.try_build().expect("could not build unit test")
    }
    pub fn try_build(&self) -> Result<UnitTestExecutor<'_>, BuildError> {
        let definition = self
            .definition
            .borrow_mut()
            .take()
            .ok_or_else(|| BuildError("unit test storage has already been built".into()))?;
        let guard = SessionGuard(self.session.0.clone());
        let (graph, bindings) = self.storage.bind_and_build()?;
        let start_time = definition.config.start_time;
        let mut executor = UnitTestExecutor::try_new_with_graph(graph, definition.config)
            .map_err(|e| BuildError(e.to_string()))?;
        for fixture in definition.fixtures {
            fixture(&bindings, &mut executor)?;
        }
        executor.time = self.session.0.time.clone();
        executor.time.set(start_time);
        self.session.0.phase.store(1, Ordering::Release);
        executor.session = Some(guard);
        Ok(executor)
    }
}
