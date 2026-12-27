//! Declares and binds the execution-log channel before allocation.
use crate::Capture;
use callback::{
    CallbackName, ChannelPlan, ChannelStorage, PublisherKey, SubscriberKey,
    execution_log_schema::{
        EXECUTION_LOG_CHANNEL, ExecutionLogMode, ExecutionLogModes, ExecutionRecord,
    },
};
use callback_graph::{
    BuildError, BuiltGraph,
    execution_log::{ExecutionLogMetadata, ExecutionLogPublisher, ExecutionLogPublishers},
};
use std::{collections::HashMap, fmt, sync::Arc};

/// Pluggable backend for the execution-log channel.
///
/// The native backend is used by default; transport plugins can provide their own
/// implementation through [`ExecutionLogOptions::with_transport`].
pub trait ExecutionLogTransport: Send + Sync {
    fn plan(
        &self,
        publishers: &[CallbackName],
        capacity: usize,
    ) -> Result<Box<dyn ExecutionLogChannelPlan>, BuildError>;
}

/// One planned execution-log channel, ready to allocate.
pub trait ExecutionLogChannelPlan {
    fn allocate(self: Box<Self>) -> Result<Box<dyn ExecutionLogChannelStorage>, BuildError>;
}

/// One allocated execution-log channel, ready to bind publishers and the capture.
pub trait ExecutionLogChannelStorage {
    fn bind<'storage>(&'storage self) -> Result<ExecutionLogBinding<'storage>, BuildError>;
}

/// Typed publishers and captures produced by binding one execution-log channel.
pub struct ExecutionLogBinding<'storage> {
    pub publishers: ExecutionLogPublishers<'storage>,
    pub captures: Vec<Capture<'storage>>,
}

/// Configuration for execution logging.
///
/// The capacity is the capture subscriber depth. Publisher loan capacity is one
/// message per publisher, so the channel arena is derived by the normal pub/sub
/// planner. Records store messages inline with a fixed cap.
#[derive(Clone)]
pub struct ExecutionLogOptions {
    pub modes: ExecutionLogModes,
    pub execution_log_capacity: usize,
    transport: Arc<dyn ExecutionLogTransport>,
}
impl fmt::Debug for ExecutionLogOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecutionLogOptions")
            .field("modes", &self.modes)
            .field("execution_log_capacity", &self.execution_log_capacity)
            .finish_non_exhaustive()
    }
}
impl ExecutionLogOptions {
    pub fn new(execution_log_capacity: usize) -> Self {
        Self {
            modes: ExecutionLogModes::default(),
            execution_log_capacity,
            transport: Arc::new(NativeExecutionLogTransport),
        }
    }
    pub fn with_modes(mut self, modes: ExecutionLogModes) -> Self {
        self.modes = modes;
        self
    }
    /// Select the channel transport. Defaults to the native channel.
    pub fn with_transport(mut self, transport: Arc<dyn ExecutionLogTransport>) -> Self {
        self.transport = transport;
        self
    }
    fn validate(&self) -> Result<(), BuildError> {
        if self.execution_log_capacity == 0 {
            return Err(BuildError("execution log capacity must be nonzero".into()));
        }
        Ok(())
    }
}

struct NativeExecutionLogTransport;

impl ExecutionLogTransport for NativeExecutionLogTransport {
    fn plan(
        &self,
        publishers: &[CallbackName],
        capacity: usize,
    ) -> Result<Box<dyn ExecutionLogChannelPlan>, BuildError> {
        let mut record_plan = ChannelPlan::<ExecutionRecord>::new(EXECUTION_LOG_CHANNEL);
        let mut record_publishers = HashMap::with_capacity(publishers.len());
        for name in publishers {
            record_publishers.insert(name.clone(), record_plan.publisher(1));
        }
        let policy = callback::SubscriberPolicy {
            trigger: false,
            keep_across_runs: true,
        };
        let record_capture = record_plan.subscriber_with_policy(capacity, policy);
        Ok(Box::new(NativeExecutionLogPlan {
            record_plan,
            record_publishers,
            record_capture,
        }))
    }
}

struct NativeExecutionLogPlan {
    record_plan: ChannelPlan<ExecutionRecord>,
    record_publishers: HashMap<CallbackName, PublisherKey<ExecutionRecord>>,
    record_capture: SubscriberKey<ExecutionRecord>,
}

impl ExecutionLogChannelPlan for NativeExecutionLogPlan {
    fn allocate(self: Box<Self>) -> Result<Box<dyn ExecutionLogChannelStorage>, BuildError> {
        let Self {
            record_plan,
            record_publishers,
            record_capture,
        } = *self;
        Ok(Box::new(NativeExecutionLogStorage {
            records: record_plan.allocate()?,
            record_publishers,
            record_capture,
        }))
    }
}

struct NativeExecutionLogStorage {
    records: ChannelStorage<ExecutionRecord>,
    record_publishers: HashMap<CallbackName, PublisherKey<ExecutionRecord>>,
    record_capture: SubscriberKey<ExecutionRecord>,
}

impl ExecutionLogChannelStorage for NativeExecutionLogStorage {
    fn bind<'storage>(&'storage self) -> Result<ExecutionLogBinding<'storage>, BuildError> {
        let records = self.records.bind();
        let mut record_publishers = HashMap::with_capacity(self.record_publishers.len());
        for (name, key) in &self.record_publishers {
            record_publishers.insert(
                name.clone(),
                Box::new(records.take_publisher(key)?) as Box<dyn ExecutionLogPublisher>,
            );
        }
        let record_capture = Capture::native(records.take_subscriber(&self.record_capture)?);
        Ok(ExecutionLogBinding {
            publishers: ExecutionLogPublishers {
                records: record_publishers,
            },
            captures: vec![record_capture],
        })
    }
}

/// Pre-allocation declaration of execution-log publishers and captures.
///
/// Execution-log channels are independent of workload storage. Build the graph
/// first, then create this plan from its callback metadata.
pub struct ExecutionLogPlan {
    modes: ExecutionLogModes,
    backend: Box<dyn ExecutionLogChannelPlan>,
}

impl ExecutionLogPlan {
    /// Build a plan from the graph's callback metadata.
    pub fn for_graph(
        graph: &BuiltGraph<'_>,
        options: ExecutionLogOptions,
    ) -> Result<Self, BuildError> {
        options.validate()?;
        for name in options.modes.callbacks.keys() {
            if graph
                .metadata()
                .callback_names
                .lookup_by_value(name)
                .is_none()
            {
                return Err(BuildError(format!(
                    "unknown execution log callback '{name}'"
                )));
            }
        }

        let callbacks: Vec<CallbackName> = graph
            .metadata()
            .callback_names
            .names()
            .filter(|name| options.modes.mode_for(name) != ExecutionLogMode::Off)
            .map(CallbackName::new)
            .collect();
        let ExecutionLogOptions {
            modes,
            execution_log_capacity,
            transport,
        } = options;
        let backend = transport.plan(&callbacks, execution_log_capacity)?;
        Ok(Self { modes, backend })
    }

    pub fn allocate(self) -> Result<ExecutionLogStorage, BuildError> {
        Ok(ExecutionLogStorage {
            modes: self.modes,
            backend: self.backend.allocate()?,
        })
    }
}

/// Allocated execution-log storage plus its publisher and capture keys.
///
/// Keep this alive while the attached graph and log session borrow it.
pub struct ExecutionLogStorage {
    modes: ExecutionLogModes,
    backend: Box<dyn ExecutionLogChannelStorage>,
}

impl ExecutionLogStorage {
    pub fn attach<'graph, 'storage: 'graph>(
        &'storage self,
        graph: BuiltGraph<'graph>,
    ) -> Result<
        (
            BuiltGraph<'graph>,
            ExecutionLogMetadata,
            Vec<Capture<'storage>>,
        ),
        BuildError,
    > {
        let binding = self.backend.bind()?;
        let (graph, metadata) = graph
            .with_execution_log(self.modes.clone(), binding.publishers)
            .map_err(BuildError)?;
        Ok((graph, metadata, binding.captures))
    }
}
