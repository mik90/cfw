use callback::string_interner::{CallbackId, CallbackNameInterner, ChannelNameInterner};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use callback::time::FrameworkTime;
use callback::{Callback, CallbackInfo, CallbackName, ChannelName, Context, ForeignInputSource};

use crate::topology::TopologyMetadata;
use crate::{BuildError, GraphBindings, PoolIndex, Topology};

pub type FactoryError = Box<dyn std::error::Error + Send + Sync>;
type StoredCallback<'graph_storage> = Box<dyn Callback + 'graph_storage>;
type Factory<'build, 'graph_storage> =
    Box<dyn FnOnce() -> Result<StoredCallback<'graph_storage>, FactoryError> + 'build>;

#[derive(Debug)]
pub enum GraphBuildError {
    DuplicateCallback(CallbackName),
    ZeroPeriod(CallbackName),
    NeverRuns(CallbackName),
    TooManyRequiredInputs {
        callback: CallbackName,
        count: usize,
        max: usize,
    },
    Factory {
        callback: CallbackName,
        source: FactoryError,
    },
}

impl std::fmt::Display for GraphBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateCallback(name) => {
                write!(f, "callback '{name}' is declared more than once")
            }
            Self::ZeroPeriod(name) => write!(f, "callback '{name}' has a zero period"),
            Self::NeverRuns(name) => write!(
                f,
                "callback '{name}' has no triggering inputs and no time-based execution"
            ),
            Self::TooManyRequiredInputs {
                callback,
                count,
                max,
            } => write!(
                f,
                "callback '{callback}' has {count} required inputs; the maximum is {max}"
            ),
            Self::Factory { callback, source } => {
                write!(f, "callback '{callback}' failed to construct: {source}")
            }
        }
    }
}

impl std::error::Error for GraphBuildError {}

/// Deferred callback construction after storage and typed bindings exist.
/// Factories can borrow temporary bindings for `'build`; returned callbacks only
/// retain their storage borrows for `'graph_storage` and can move to scoped workers.
pub struct GraphBuilder<'build, 'graph_storage> {
    factories: Vec<(
        CallbackName,
        CallbackSchedule,
        Factory<'build, 'graph_storage>,
    )>,
    channel_names: Arc<ChannelNameInterner>,
}

impl<'build, 'graph_storage> Default for GraphBuilder<'build, 'graph_storage> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'build, 'graph_storage> GraphBuilder<'build, 'graph_storage> {
    pub fn new() -> Self {
        Self {
            factories: Vec::new(),
            channel_names: Arc::new(ChannelNameInterner::new()),
        }
    }

    /// Include channels without callback endpoints, such as fixture-only channels.
    /// Names are sorted to keep their IDs independent of declaration order.
    pub fn with_channel_names(names: impl IntoIterator<Item = impl Into<ChannelName>>) -> Self {
        let mut names: Vec<ChannelName> = names.into_iter().map(|name| name.into()).collect();
        names.sort();
        names.dedup();
        let mut channel_names = ChannelNameInterner::new();
        for name in names {
            channel_names.intern(&name);
        }
        channel_names.shrink_to_fit();
        Self {
            factories: Vec::new(),
            channel_names: Arc::new(channel_names),
        }
    }

    pub fn add_callback<F, C>(&mut self, name: impl Into<CallbackName>, factory: F)
    where
        F: FnOnce() -> Result<C, FactoryError> + 'build,
        C: Callback + 'graph_storage,
    {
        self.add_scheduled_callback(name, CallbackSchedule::input_triggered(), factory);
    }

    pub fn add_scheduled_callback<F, C>(
        &mut self,
        name: impl Into<CallbackName>,
        schedule: CallbackSchedule,
        factory: F,
    ) where
        F: FnOnce() -> Result<C, FactoryError> + 'build,
        C: Callback + 'graph_storage,
    {
        self.factories.push((
            name.into(),
            schedule,
            Box::new(move || {
                factory().map(|callback| Box::new(callback) as StoredCallback<'graph_storage>)
            }),
        ));
    }

    /// Validate names before running factories. Failure drops all successfully
    /// constructed callbacks and the unexecuted factories by normal destruction.
    pub fn build(self) -> Result<BuiltGraph<'graph_storage>, GraphBuildError> {
        validate_callbacks(
            self.factories
                .iter()
                .map(|(name, schedule, _)| (name.as_str(), schedule)),
        )?;
        let mut callbacks = Vec::with_capacity(self.factories.len());
        for (name, schedule, factory) in self.factories {
            let callback = factory().map_err(|source| GraphBuildError::Factory {
                callback: name.clone(),
                source,
            })?;
            callbacks.push(ScheduledCallback::new(Arc::new(name), callback, schedule));
        }
        Ok(BuiltGraph::from_callbacks(
            callbacks,
            self.channel_names,
            TopologyMetadata::default(),
        ))
    }
}

pub(crate) fn validate_callbacks<'a>(
    callbacks: impl IntoIterator<Item = (&'a str, &'a CallbackSchedule)>,
) -> Result<(), GraphBuildError> {
    let mut names = HashSet::new();
    for (name, schedule) in callbacks {
        if schedule.period.is_some_and(|period| period.is_zero()) {
            return Err(GraphBuildError::ZeroPeriod(name.into()));
        }
        if !names.insert(name) {
            return Err(GraphBuildError::DuplicateCallback(name.into()));
        }
    }
    Ok(())
}

/// Callbacks and their metadata, ready to hand to an executor. Typed endpoints
/// retain their storage borrows independently of temporary construction bindings.
pub struct BuiltGraph<'graph_storage> {
    callbacks: Vec<ScheduledCallback<'graph_storage>>,
    metadata: GraphMetadata,
    topology_metadata: Arc<TopologyMetadata>,
    /// Runtime resources owned by the graph until an executor takes them.
    runtimes: Vec<Box<dyn crate::plugin::RuntimeResource + 'graph_storage>>,
    /// Live producers for foreign input channels, run by the live executor.
    foreign_sources: Vec<Box<dyn ForeignInputSource + 'graph_storage>>,
}

/// Detached graph contents.
pub struct GraphParts<'graph_storage> {
    pub callbacks: Vec<ScheduledCallback<'graph_storage>>,
    pub metadata: GraphMetadata,
    pub runtimes: Vec<Box<dyn crate::plugin::RuntimeResource + 'graph_storage>>,
    pub foreign_sources: Vec<Box<dyn ForeignInputSource + 'graph_storage>>,
}

impl<'graph_storage> BuiltGraph<'graph_storage> {
    /// Names and schedules must be validated before constructing callbacks.
    pub(crate) fn from_callbacks(
        callbacks: Vec<ScheduledCallback<'graph_storage>>,
        channel_names: Arc<ChannelNameInterner>,
        topology_metadata: TopologyMetadata,
    ) -> Self {
        let mut graph = Self {
            callbacks: Vec::new(),
            metadata: GraphMetadata {
                channel_names,
                callback_names: Arc::new(CallbackNameInterner::new()),
            },
            topology_metadata: Arc::new(topology_metadata),
            runtimes: Vec::new(),
            foreign_sources: Vec::new(),
        };
        graph.extend(callbacks);
        Arc::make_mut(&mut graph.metadata.callback_names).shrink_to_fit();
        graph
    }

    fn extend(&mut self, callbacks: Vec<ScheduledCallback<'graph_storage>>) {
        for node in &callbacks {
            Arc::make_mut(&mut self.metadata.callback_names).intern(node.name.as_str());
            for channel in &node.info.channel_names {
                if !channel.as_str().is_empty()
                    && self
                        .metadata
                        .channel_names
                        .lookup_by_value(channel.as_str())
                        .is_none()
                {
                    Arc::make_mut(&mut self.metadata.channel_names).intern(channel.as_str());
                }
            }
        }
        self.callbacks.extend(callbacks);
    }

    /// Reject callbacks with no triggering input, timer, or startup invocation.
    pub fn validate_runnable(&self) -> Result<(), GraphBuildError> {
        for node in &self.callbacks {
            let required = node.info.required_input_slots;
            if required > callback::MAX_REQUIRED_INPUTS {
                return Err(GraphBuildError::TooManyRequiredInputs {
                    callback: node.name.as_ref().clone(),
                    count: required,
                    max: callback::MAX_REQUIRED_INPUTS,
                });
            }
            if !node
                .schedule
                .is_ever_runnable(node.info.has_triggering_inputs)
            {
                return Err(GraphBuildError::NeverRuns(node.name.as_ref().clone()));
            }
        }
        Ok(())
    }
    /// Append infrastructure callbacks without changing existing callback indices.
    pub fn append_callbacks(
        mut self,
        callbacks: impl IntoIterator<Item = ScheduledCallback<'graph_storage>>,
    ) -> Result<Self, GraphBuildError> {
        let callbacks: Vec<_> = callbacks.into_iter().collect();
        validate_callbacks(
            self.callbacks
                .iter()
                .chain(&callbacks)
                .map(|node| (node.name.as_str(), &node.schedule)),
        )?;
        self.extend(callbacks);
        Ok(self)
    }
    /// Apply a callback decorator. The original endpoint metadata is preserved,
    /// so mapped callbacks must keep the wrapped callback's endpoint layout.
    pub fn try_map_callbacks<E>(
        self,
        mut map: impl FnMut(
            usize,
            &CallbackName,
            &CallbackInfo,
            Box<dyn Callback + 'graph_storage>,
        ) -> Result<Box<dyn Callback + 'graph_storage>, E>,
    ) -> Result<Self, E> {
        let callbacks = self
            .callbacks
            .into_iter()
            .enumerate()
            .map(|(index, node)| {
                Ok(ScheduledCallback {
                    callback: map(index, node.name.as_ref(), &node.info, node.callback)?,
                    name: node.name,
                    schedule: node.schedule,
                    info: node.info,
                })
            })
            .collect::<Result<_, E>>()?;
        Ok(Self {
            callbacks,
            metadata: self.metadata,
            topology_metadata: self.topology_metadata,
            runtimes: self.runtimes,
            foreign_sources: self.foreign_sources,
        })
    }
    /// Attach one live foreign input source.
    /// Bindings are provides so that the closure can create as many publishers as needed.
    pub fn with_foreign_input_source<S>(
        mut self,
        bindings: &GraphBindings<'graph_storage>,
        make: impl FnOnce(&GraphBindings<'graph_storage>) -> Result<S, BuildError>,
    ) -> Result<Self, BuildError>
    where
        S: ForeignInputSource + 'graph_storage,
    {
        let source = make(bindings)?;
        self.foreign_sources.push(Box::new(source));
        Ok(self)
    }
    pub fn metadata(&self) -> &GraphMetadata {
        &self.metadata
    }
    /// Callback names and endpoint metadata in graph order.
    pub fn callback_infos(&self) -> impl Iterator<Item = (&CallbackName, &CallbackInfo)> {
        self.callbacks
            .iter()
            .map(|node| (node.name.as_ref(), &node.info))
    }
    /// Structure of the final graph, including callbacks appended after planning.
    pub fn topology(&self) -> Topology {
        Topology::from_graph(&self.topology_metadata, &self.callbacks)
    }
    pub fn push_runtime(
        &mut self,
        runtime: Box<dyn crate::plugin::RuntimeResource + 'graph_storage>,
    ) {
        self.runtimes.push(runtime);
    }
    pub fn runtimes(&self) -> &[Box<dyn crate::plugin::RuntimeResource + 'graph_storage>] {
        &self.runtimes
    }
    /// Override scheduling policy by callback name before handing off to an executor.
    pub fn configure_schedules(&mut self, mut configure: impl FnMut(&str, &mut CallbackSchedule)) {
        for callback in &mut self.callbacks {
            configure(callback.name.as_str(), &mut callback.schedule);
        }
    }
    pub fn into_parts(self) -> GraphParts<'graph_storage> {
        GraphParts {
            callbacks: self.callbacks,
            metadata: self.metadata,
            runtimes: self.runtimes,
            foreign_sources: self.foreign_sources,
        }
    }
}

#[derive(Clone)]
pub struct CallbackSchedule {
    pub pool: PoolIndex,
    pub run_on_start: bool,
    pub period: Option<Duration>,
    /// Explicit simulated pool occupancy. Simulation rejects an unspecified
    /// duration; live execution measures actual completion instead.
    pub execution_duration: Option<Duration>,
    pub execution_duration_callback: Option<Arc<dyn Fn() -> Duration + Send + Sync>>,
    pub next_execution_time_callback:
        Option<Arc<dyn Fn(FrameworkTime) -> Option<FrameworkTime> + Send + Sync>>,
}

impl std::fmt::Debug for CallbackSchedule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackSchedule")
            .field("pool", &self.pool)
            .field("run_on_start", &self.run_on_start)
            .field("period", &self.period)
            .field("execution_duration", &self.execution_duration)
            .field(
                "custom_duration",
                &self.execution_duration_callback.is_some(),
            )
            .field(
                "custom_next_time",
                &self.next_execution_time_callback.is_some(),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingError {
    MissingDuration,
    Overflow,
    PastDeadline,
}

impl CallbackSchedule {
    pub fn with_execution_duration(mut self, duration: Duration) -> Self {
        self.execution_duration = Some(duration);
        self.execution_duration_callback = None;
        self
    }
    pub fn with_execution_duration_callback(
        mut self,
        duration: impl Fn() -> Duration + Send + Sync + 'static,
    ) -> Self {
        self.execution_duration_callback = Some(Arc::new(duration));
        self
    }
    pub fn with_next_execution_time_callback(
        mut self,
        next: impl Fn(FrameworkTime) -> Option<FrameworkTime> + Send + Sync + 'static,
    ) -> Self {
        self.next_execution_time_callback = Some(Arc::new(next));
        self.period = None;
        self
    }
    pub fn has_execution_duration(&self) -> bool {
        self.execution_duration.is_some() || self.execution_duration_callback.is_some()
    }
    pub fn duration(&self) -> Result<Duration, TimingError> {
        self.execution_duration_callback
            .as_ref()
            .map(|duration| duration())
            .or(self.execution_duration)
            .ok_or(TimingError::MissingDuration)
    }
    pub fn is_timed(&self) -> bool {
        self.period.is_some() || self.next_execution_time_callback.is_some()
    }
    /// Whether this schedule can ever invoke a callback, given whether any input
    /// can trigger it. A startup-only schedule is ever-runnable even though it
    /// executes only once.
    pub fn is_ever_runnable(&self, has_triggering_inputs: bool) -> bool {
        has_triggering_inputs || self.run_on_start || self.is_timed()
    }
    /// Compute a deadline from completion time, or from start time for the first
    /// invocation. A custom callback returning None disables its timer until an
    /// input-triggered invocation computes another deadline.
    pub fn next_after(&self, now: FrameworkTime) -> Result<Option<FrameworkTime>, TimingError> {
        let next = if let Some(next) = &self.next_execution_time_callback {
            next(now)
        } else if let Some(period) = self.period {
            Some(
                now.checked_add_duration(period)
                    .ok_or(TimingError::Overflow)?,
            )
        } else {
            None
        };
        if next.is_some_and(|next| next < now) {
            return Err(TimingError::PastDeadline);
        }
        Ok(next)
    }
    /// Runs only when inputs are pending or another callback wakes it.
    pub fn input_triggered() -> Self {
        Self {
            pool: PoolIndex::new(0),
            run_on_start: false,
            period: None,
            execution_duration: None,
            execution_duration_callback: None,
            next_execution_time_callback: None,
        }
    }
    /// Runs once at start, then only when triggered.
    pub fn on_start() -> Self {
        Self {
            run_on_start: true,
            ..Self::input_triggered()
        }
    }
    /// Runs at start, then again after each period.
    pub fn periodic(period: Duration) -> Self {
        Self {
            period: Some(period),
            ..Self::on_start()
        }
    }
    pub fn in_pool(mut self, pool: PoolIndex) -> Self {
        self.pool = pool;
        self
    }
}

pub struct ScheduledCallback<'graph_storage> {
    pub name: Arc<CallbackName>,
    pub callback: Box<dyn Callback + 'graph_storage>,
    pub schedule: CallbackSchedule,
    pub info: CallbackInfo,
}

impl<'graph_storage> ScheduledCallback<'graph_storage> {
    /// Box a callback and capture its endpoint metadata once at graph build.
    pub fn new(
        name: Arc<CallbackName>,
        callback: Box<dyn Callback + 'graph_storage>,
        schedule: CallbackSchedule,
    ) -> Self {
        let info = CallbackInfo::collect(callback.as_ref());
        Self {
            name,
            callback,
            schedule,
            info,
        }
    }
}

/// Frozen name tables shared by every invocation and executor thread.
#[derive(Clone)]
pub struct GraphMetadata {
    pub channel_names: Arc<ChannelNameInterner>,
    pub callback_names: Arc<CallbackNameInterner>,
}

impl GraphMetadata {
    /// Clone the frozen ID space for recording and logging metadata.
    pub fn intern_tables(&self) -> callback::execution_log_schema::InternTables {
        callback::execution_log_schema::InternTables {
            channels: (*self.channel_names).clone(),
            callbacks: (*self.callback_names).clone(),
        }
    }

    pub fn context<'execution>(
        &'execution self,
        now: FrameworkTime,
        callback_name: &'execution Arc<CallbackName>,
        callback_id: CallbackId,
        stop_signal: &'execution dyn callback::executor::ExecutorStopSignal,
    ) -> Context<'execution> {
        Context::new(
            now,
            callback_name,
            callback_id,
            &self.channel_names,
            &self.callback_names,
            stop_signal,
        )
    }
}
