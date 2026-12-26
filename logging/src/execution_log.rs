//! Declares and binds the execution-log channel before allocation.
use crate::Capture;
use callback::{
    ChannelPlan, ChannelStorage, PublisherKey, SubscriberKey,
    execution_log_schema::{
        EXECUTION_LOG_CHANNEL, ExecutionLogMode, ExecutionLogModes, ExecutionRecord,
    },
};
use callback_graph::{
    BuildError, BuiltGraph,
    execution_log::{ExecutionLogMetadata, ExecutionLogPublishers},
};
use std::collections::BTreeMap;

/// Configuration for execution logging.
///
/// The capacity is the capture subscriber depth. Publisher loan capacity is one
/// message per publisher, so the channel arena is derived by the normal pub/sub
/// planner. Records store messages inline with a fixed cap.
#[derive(Clone, Debug)]
pub struct ExecutionLogOptions {
    pub modes: ExecutionLogModes,
    pub execution_log_capacity: usize,
}
impl ExecutionLogOptions {
    pub fn new(execution_log_capacity: usize) -> Self {
        Self {
            modes: ExecutionLogModes::default(),
            execution_log_capacity,
        }
    }
    pub fn with_modes(mut self, modes: ExecutionLogModes) -> Self {
        self.modes = modes;
        self
    }
    fn validate(&self) -> Result<(), BuildError> {
        if self.execution_log_capacity == 0 {
            return Err(BuildError("execution log capacity must be nonzero".into()));
        }
        Ok(())
    }
}

/// Pre-allocation declaration of execution-log publishers and captures.
///
/// Execution-log channels are independent of workload storage. Build the graph
/// first, then create this plan from its callback metadata.
pub struct ExecutionLogPlan {
    modes: ExecutionLogModes,
    record_plan: ChannelPlan<ExecutionRecord>,
    record_publishers: BTreeMap<String, PublisherKey<ExecutionRecord>>,
    record_capture: SubscriberKey<ExecutionRecord>,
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

        let mut record_plan = ChannelPlan::<ExecutionRecord>::new(EXECUTION_LOG_CHANNEL);
        let mut record_publishers = BTreeMap::new();
        for name in graph.metadata().callback_names.names() {
            if options.modes.mode_for(name) == ExecutionLogMode::Off {
                continue;
            }
            record_publishers.insert(name.to_owned(), record_plan.publisher(1));
        }
        let policy = callback::SubscriberPolicy {
            trigger: false,
            keep_across_runs: true,
        };
        let record_capture =
            record_plan.subscriber_with_policy(options.execution_log_capacity, policy);
        Ok(Self {
            modes: options.modes,
            record_plan,
            record_publishers,
            record_capture,
        })
    }

    pub fn allocate(self) -> Result<ExecutionLogStorage, BuildError> {
        Ok(ExecutionLogStorage {
            records: self.record_plan.allocate()?,
            modes: self.modes,
            record_publishers: self.record_publishers,
            record_capture: self.record_capture,
        })
    }
}

/// Allocated execution-log storage plus its publisher and capture keys.
///
/// Keep this alive while the attached graph and log session borrow it.
pub struct ExecutionLogStorage {
    records: ChannelStorage<ExecutionRecord>,
    modes: ExecutionLogModes,
    record_publishers: BTreeMap<String, PublisherKey<ExecutionRecord>>,
    record_capture: SubscriberKey<ExecutionRecord>,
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
        let records = self.records.bind();
        let mut record_publishers = BTreeMap::new();
        for (name, key) in &self.record_publishers {
            record_publishers.insert(name.into(), records.take_publisher(key)?);
        }
        let record_capture = Capture::native(records.take_subscriber(&self.record_capture)?);
        let (graph, metadata) = graph
            .with_execution_log(
                self.modes.clone(),
                ExecutionLogPublishers {
                    records: record_publishers,
                },
            )
            .map_err(BuildError)?;
        Ok((graph, metadata, vec![record_capture]))
    }
}
