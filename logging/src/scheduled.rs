//! Scoped periodic and explicitly event-triggered logging, independent of callback macros.
//!
//! Declare captures and flush-event subscribers before allocating storage. Build
//! the workload graph, create a LoggingScope, and append periodic or event logger
//! callbacks before planning execution logging so the logger callbacks themselves
//! are recorded and marked to be skipped by replay. Release the graph or executor
//! before calling LoggingScope::finish. Keeping a LoggingStatus clone also makes
//! final best-effort cleanup errors observable after scope destruction.
//!
//! Logger callbacks run in an ordinary pool with zero simulated occupancy.
//! Periodic mode keeps a timer active until execution stops; it does not imply EOF.
use crate::diagnostics::LogStatus;
use crate::session::LogSession;
use crate::{BoxedLogError, Capture, LogFileWriter, SharedLogFileWriter};
use callback::{
    Callback, ChannelBindings, ChannelPlan, Context, LoanError, Subscriber, SubscriberKey,
    SubscriberPolicy,
};
#[cfg(feature = "serde")]
use callback_graph::execution_log::ExecutionLogMetadata;
use callback_graph::{BuiltGraph, CallbackSchedule, PoolIndex, ScheduledCallback};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone)]
pub struct LoggingStatus {
    shards: Vec<LogStatus>,
}
impl LoggingStatus {
    pub fn intern_tables(&self) -> crate::InternTables {
        self.shards[0].intern_tables()
    }
    pub fn diagnostics(&self) -> Vec<(usize, crate::LogDiagnostic)> {
        self.shards
            .iter()
            .enumerate()
            .flat_map(|(index, status)| {
                status
                    .diagnostics()
                    .into_iter()
                    .map(move |diagnostic| (index, diagnostic))
            })
            .collect()
    }
    pub fn errors(&self) -> Vec<String> {
        self.shards
            .iter()
            .enumerate()
            .flat_map(|(index, status)| {
                status
                    .errors()
                    .into_iter()
                    .map(move |error| format!("logger shard {index}: {error}"))
            })
            .collect()
    }
}

/// Declare one native flush-event subscriber per logger shard before allocation.
/// Pulses may coalesce; one invocation drains every pending captured message.
pub struct FlushEventPlan {
    keys: Vec<SubscriberKey<()>>,
}
impl FlushEventPlan {
    pub fn declare(plan: &mut ChannelPlan<()>, shards: usize) -> Self {
        Self {
            keys: (0..shards)
                .map(|_| {
                    plan.subscriber_with_policy(
                        1,
                        SubscriberPolicy {
                            trigger: true,
                            keep_across_runs: false,
                        },
                    )
                })
                .collect(),
        }
    }
    pub fn bind<'a>(
        self,
        bindings: &ChannelBindings<'a, ()>,
    ) -> Result<Vec<FlushTrigger<'a>>, callback::EndpointError> {
        self.keys
            .into_iter()
            .map(|key| Ok(FlushTrigger::native(bindings.take_subscriber(&key)?)))
            .collect()
    }
}

pub struct FlushTrigger<'a>(pub(crate) Box<dyn FlushBackend + 'a>);

pub trait FlushBackend: Send {
    fn channel(&self) -> &str;
    fn pending(&self) -> bool;
    fn ready(&self) -> bool;
    fn update(&self);
    fn clear(&self);
    fn set_waker(&mut self, wake: callback::wake::WakeHandle);
}

impl FlushBackend for Subscriber<'_, ()> {
    fn channel(&self) -> &str {
        self.channel_name()
    }
    fn pending(&self) -> bool {
        self.has_pending()
    }
    fn ready(&self) -> bool {
        !self.is_empty()
    }
    fn update(&self) {
        Subscriber::update(self);
    }
    fn clear(&self) {
        Subscriber::clear(self);
    }
    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        Subscriber::set_waker(self, wake);
    }
}

impl<'a> FlushTrigger<'a> {
    pub fn native(subscriber: Subscriber<'a, ()>) -> Self {
        Self(Box::new(subscriber))
    }
    pub fn from_backend(backend: Box<dyn FlushBackend + 'a>) -> Self {
        Self(backend)
    }
    fn channel(&self) -> &str {
        self.0.channel()
    }
    fn pending(&self) -> bool {
        self.0.pending()
    }
    fn ready(&self) -> bool {
        self.0.ready()
    }
    fn update(&self) {
        self.0.update();
    }
    fn clear(&self) {
        self.0.clear();
    }
    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        self.0.set_waker(wake);
    }
}

/// Own sessions outside the executor so final draining happens after callbacks stop.
/// Graphs attached here borrow the scope and must be released before finish/Drop.
///
/// ```compile_fail
/// use logging::{LogFileWriter, LoggingScope};
/// use callback_graph::GraphBuilder;
/// use std::time::Duration;
/// fn finish_too_early(writer: impl LogFileWriter + 'static) {
///     let logger = LoggingScope::new(writer, vec![], 1);
///     let graph = logger.attach_periodic(
///         GraphBuilder::new().build().unwrap(), Duration::from_secs(1),
///     ).unwrap();
///     logger.finish().unwrap();
///     drop(graph); // The graph still borrows logger.
/// }
/// ```
pub struct LoggingScope<'graph_storage> {
    registry: crate::intern_tables::Registry,
    sessions: Vec<Mutex<Option<LogSession<'graph_storage>>>>,
    status: LoggingStatus,
    channels: Vec<callback::ChannelName>,
    pool: PoolIndex,
    attached: AtomicBool,
    execution_log_attached: AtomicBool,
}
impl<'graph_storage> LoggingScope<'graph_storage> {
    /// Compute before allocation when reserving FlushEventPlan subscribers.
    pub fn planned_shard_count(captured_channels: usize, requested_shards: usize) -> usize {
        requested_shards.max(1).min(captured_channels.max(1))
    }
    /// Round-robin channels across shards; clamp to at least one and at most the
    /// number of captured channels (one empty shard can still drain execution metadata).
    pub fn new(
        writer: impl LogFileWriter + 'static,
        captures: Vec<Capture<'graph_storage>>,
        shards: usize,
    ) -> Self {
        let count = Self::planned_shard_count(captures.len(), shards);
        let channels: Vec<callback::ChannelName> = captures
            .iter()
            .map(|capture| callback::ChannelName::new(capture.channel()))
            .collect();
        let mut groups: Vec<Vec<_>> = (0..count).map(|_| Vec::new()).collect();
        for (index, capture) in captures.into_iter().enumerate() {
            groups[index % count].push(capture);
        }
        let writer = SharedLogFileWriter::new(Box::new(writer));
        let registry = crate::intern_tables::Registry::new(channels.iter().map(|c| c.as_str()));
        let sessions: Vec<_> = groups
            .into_iter()
            .map(|captures| LogSession::with_registry(writer.clone(), captures, registry.clone()))
            .collect();
        let status = LoggingStatus {
            shards: sessions.iter().map(LogSession::status).collect(),
        };
        Self {
            registry,
            sessions: sessions
                .into_iter()
                .map(|session| Mutex::new(Some(session)))
                .collect(),
            status,
            channels,
            pool: PoolIndex::new(0),
            attached: AtomicBool::new(false),
            execution_log_attached: AtomicBool::new(false),
        }
    }
    #[cfg(feature = "serde")]
    pub fn open(
        path: impl AsRef<std::path::Path>,
        captures: Vec<Capture<'graph_storage>>,
        shards: usize,
    ) -> Result<Self, BoxedLogError> {
        let (writer, serializer) = crate::create_log_writer(path.as_ref())?;
        Ok(Self::new(writer, captures, shards).with_serializer(serializer))
    }
    pub fn shard_count(&self) -> usize {
        self.sessions.len()
    }
    pub fn channels(&self) -> &[callback::ChannelName] {
        &self.channels
    }
    pub fn status(&self) -> LoggingStatus {
        self.status.clone()
    }
    pub fn in_pool(mut self, pool: PoolIndex) -> Self {
        self.pool = pool;
        self
    }
    pub fn with_diagnostic_policy(mut self, policy: crate::DiagnosticPolicy) -> Self {
        for session in &mut self.sessions {
            session
                .get_mut()
                .unwrap_or_else(|p| p.into_inner())
                .as_mut()
                .unwrap()
                .set_diagnostic_policy(policy);
        }
        self
    }
    pub fn with_serializer(mut self, serializer: callback::loggable::LogSerializer) -> Self {
        for session in &mut self.sessions {
            session
                .get_mut()
                .unwrap_or_else(|p| p.into_inner())
                .as_mut()
                .unwrap()
                .set_serializer(serializer);
        }
        self
    }
    /// Attach execution-log metadata to the first session. Other shards share
    /// the same registry and write through the same capture.
    #[cfg(feature = "serde")]
    pub fn with_execution_log(self, metadata: ExecutionLogMetadata) -> Result<Self, BoxedLogError> {
        self.attach_execution_log(metadata, Vec::new())?;
        Ok(self)
    }
    /// Attach execution-log metadata after logger callbacks are already in the graph.
    /// Execution captures may be supplied separately when they were planned after
    /// this scope was created. Logger callbacks are recorded like workload callbacks
    /// and marked `skip_replay`.
    #[cfg(feature = "serde")]
    pub fn attach_execution_log(
        &self,
        metadata: ExecutionLogMetadata,
        captures: Vec<Capture<'graph_storage>>,
    ) -> Result<(), BoxedLogError> {
        if self.execution_log_attached.load(Ordering::Acquire) {
            return Err("execution log metadata is already attached".into());
        }
        let mut slot = self.sessions[0].lock().unwrap_or_else(|p| p.into_inner());
        let mut session = slot.take().expect("logging session must be present");
        session.add_captures(captures);
        let result = session.attach_execution_log_for(metadata, self.channels.clone());
        *slot = Some(session);
        if result.is_ok() {
            self.execution_log_attached.store(true, Ordering::Release);
        }
        result
    }
    /// Attach periodic logger callbacks before execution-log planning so the
    /// logger callbacks themselves are recorded and marked to be skipped by replay.
    pub fn attach_periodic<'scope>(
        &'scope self,
        graph: BuiltGraph<'scope>,
        period: Duration,
    ) -> Result<BuiltGraph<'scope>, BoxedLogError>
    where
        'graph_storage: 'scope,
    {
        if period.is_zero() {
            return Err("logging period must be nonzero".into());
        }
        let mut schedule = CallbackSchedule::periodic(period);
        // Loggers flush captured data, so wait one period instead of emitting an
        // empty flush at startup.
        schedule.run_on_start = false;
        self.attach(
            graph,
            schedule,
            (0..self.shard_count()).map(|_| None).collect(),
        )
    }
    /// Explicit events, not captured data arrivals, request event-mode flushes.
    pub fn attach_event<'scope>(
        &'scope self,
        graph: BuiltGraph<'scope>,
        triggers: Vec<FlushTrigger<'graph_storage>>,
    ) -> Result<BuiltGraph<'scope>, BoxedLogError>
    where
        'graph_storage: 'scope,
    {
        if triggers.len() != self.shard_count() {
            return Err("one flush trigger is required per logger shard".into());
        }
        self.attach(
            graph,
            CallbackSchedule::input_triggered(),
            triggers.into_iter().map(Some).collect(),
        )
    }
    fn attach<'scope>(
        &'scope self,
        graph: BuiltGraph<'scope>,
        schedule: CallbackSchedule,
        triggers: Vec<Option<FlushTrigger<'graph_storage>>>,
    ) -> Result<BuiltGraph<'scope>, BoxedLogError>
    where
        'graph_storage: 'scope,
    {
        if self.attached.swap(true, Ordering::AcqRel) {
            return Err("logging scope is already attached".into());
        }
        if self.execution_log_attached.load(Ordering::Acquire) {
            self.attached.store(false, Ordering::Release);
            return Err("attach logger callbacks before execution log metadata".into());
        }
        let callbacks =
            self.sessions
                .iter()
                .zip(triggers)
                .enumerate()
                .map(|(index, (session, trigger))| ScheduledCallback {
                    name: std::sync::Arc::new(format!("LogCallback[{index}]").into()),
                    schedule: schedule
                        .clone()
                        .with_execution_duration(Duration::ZERO)
                        .in_pool(self.pool),
                    callback: Box::new(LogCallback { session, trigger }),
                });
        let result = graph
            .append_callbacks(callbacks)
            .map_err(|error| -> BoxedLogError { format!("logging attachment: {error:?}").into() })
            .and_then(|graph| {
                self.registry.configure(graph.metadata().intern_tables())?;
                Ok(graph)
            });
        if result.is_err() {
            self.attached.store(false, Ordering::Release);
        }
        result
    }
    /// Finish every shard even if an earlier shard fails. Scope Drop performs
    /// best-effort LogSession cleanup when explicit finish is not used.
    pub fn finish(mut self) -> Result<(), BoxedLogError> {
        let mut first_error = None;
        for slot in &mut self.sessions {
            if let Some(session) = slot.get_mut().unwrap_or_else(|p| p.into_inner()).take()
                && let Err(error) = session.finish()
            {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

struct LogCallback<'scope, 'graph_storage> {
    session: &'scope Mutex<Option<LogSession<'graph_storage>>>,
    trigger: Option<FlushTrigger<'graph_storage>>,
}
impl Callback for LogCallback<'_, '_> {
    fn outputs_are_local(&self) -> bool {
        true
    }
    fn reset_inputs(&mut self) -> Result<(), callback::CallbackError> {
        Err(callback::CallbackError::ResetUnsupported)
    }
    fn has_triggering_inputs(&self) -> bool {
        self.trigger.is_some()
    }
    fn required_input_slots(&self) -> usize {
        0
    }
    fn recording_endpoints(
        &self,
    ) -> Option<Vec<callback::execution_log_schema::EndpointDescriptor>> {
        Some(Vec::new())
    }
    fn skip_replay(&self) -> bool {
        true
    }
    fn visit_prepared_messages(
        &self,
        _visit: &mut dyn FnMut(callback::execution_log_schema::LoggedMessage),
    ) {
    }
    fn visit_pending_messages(
        &self,
        _visit: &mut dyn FnMut(callback::execution_log_schema::LoggedMessage),
    ) {
    }
    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        if let Some(trigger) = &mut self.trigger {
            trigger.set_waker(wake);
        }
    }
    fn has_pending_triggering_inputs(&self) -> bool {
        self.trigger.as_ref().is_some_and(FlushTrigger::pending)
    }
    fn visit_channel_names(&self, visit: &mut dyn FnMut(&str)) {
        if let Some(trigger) = &self.trigger {
            visit(trigger.channel());
        }
    }
    fn update_inputs(&mut self) {
        if let Some(trigger) = &self.trigger {
            trigger.update();
        }
    }
    fn required_inputs_available(&self) -> bool {
        self.trigger.as_ref().is_none_or(FlushTrigger::pending)
    }
    fn required_inputs_ready(&self) -> bool {
        self.trigger.as_ref().is_none_or(FlushTrigger::ready)
    }
    fn required_input_count(&self) -> Option<usize> {
        None
    }
    fn visit_readiness_snapshots(&self, _visit: &mut dyn FnMut(callback::ReadinessSnapshot<'_>)) {}
    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        if let Some(trigger) = &self.trigger {
            trigger.clear();
        }
        let mut session = self.session.lock().expect("logging session poisoned");
        // LogSession records and persists failures. Error policies are separate
        // from scheduling; a recoverable sink failure does not stop the workload.
        let _ = session
            .as_mut()
            .expect("logging session must outlive its graph")
            .flush_at(context.now);
        Ok(())
    }
    fn finish_inputs(&mut self) {}
    fn flush_outputs(&mut self, _timestamp: callback::time::FrameworkTime) {}
    fn discard_outputs(&mut self) {}
}
