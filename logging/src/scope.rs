//! Scoped logger callbacks. Declare captures before allocating storage, build the
//! workload graph, then attach logging callbacks. Each callback owns its shard's
//! captures and session.
use crate::callback::{LoggingCallback, ShardCompletion};
use crate::diagnostics::LogStatus;
#[cfg(feature = "serde")]
use crate::execution_log::BoundExecutionLog;
use crate::flush::FlushTrigger;
use crate::session::LogSession;
use crate::{BoxedLogError, Capture, LogFileWriter, SharedLogFileWriter};
#[cfg(feature = "serde")]
use callback::{Callback, CallbackInfo};
use callback::{CallbackName, ChannelName, loggable::LogSerializer};
#[cfg(all(feature = "serde", feature = "testing"))]
use callback_graph::execution_log::ExecutionLogMetadata;
#[cfg(feature = "serde")]
use callback_graph::execution_log::ExecutionLogPublishers;
use callback_graph::{BuiltGraph, CallbackSchedule, PoolIndex, ScheduledCallback};
use std::{sync::Arc, time::Duration};

/// Prefix of logger callbacks appended by [`LoggingScope::attach_periodic`],
/// [`LoggingScope::attach_event`], and [`LoggingScope::attach_simulation`].
pub const LOGGING_CALLBACK_PREFIX: &str = "LoggingCallback[";

pub fn is_logging_callback(name: &str) -> bool {
    name.starts_with(LOGGING_CALLBACK_PREFIX)
}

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

struct Shard<'graph_storage> {
    session: LogSession,
    captures: Vec<Capture<'graph_storage>>,
}

/// Owns shard sessions until the callbacks are attached. Attaching consumes the
/// scope and moves each session into its logging callback.
pub struct LoggingScope<'graph_storage> {
    registry: crate::intern_tables::Registry,
    shards: Vec<Shard<'graph_storage>>,
    status: LoggingStatus,
    channels: Vec<ChannelName>,
    pool: PoolIndex,
    #[cfg(feature = "serde")]
    pending_execution_log: Option<(
        callback::execution_log_schema::ExecutionLogModes,
        ExecutionLogPublishers<'graph_storage>,
    )>,
}
impl<'graph_storage> LoggingScope<'graph_storage> {
    /// Compute before allocation when reserving FlushEventPlan subscribers.
    pub fn planned_shard_count(captured_channels: usize, requested_shards: usize) -> usize {
        requested_shards.max(1).min(captured_channels.max(1))
    }
    /// Round-robin channels across shards; clamp to at least one and at most the
    /// number of captured channels.
    pub fn new(
        writer: impl LogFileWriter + 'static,
        captures: Vec<Capture<'graph_storage>>,
        shards: usize,
    ) -> Self {
        let count = Self::planned_shard_count(captures.len(), shards);
        let channels: Vec<ChannelName> = captures
            .iter()
            .map(|capture| ChannelName::new(capture.channel()))
            .collect();
        let mut groups: Vec<Vec<_>> = (0..count).map(|_| Vec::new()).collect();
        for (index, capture) in captures.into_iter().enumerate() {
            groups[index % count].push(capture);
        }
        let writer = SharedLogFileWriter::new(Box::new(writer));
        let registry = crate::intern_tables::Registry::new(channels.iter().map(|c| c.as_str()));
        let shards: Vec<_> = groups
            .into_iter()
            .map(|captures| Shard {
                session: LogSession::with_registry(writer.clone(), registry.clone()),
                captures,
            })
            .collect();
        let status = LoggingStatus {
            shards: shards.iter().map(|shard| shard.session.status()).collect(),
        };
        Self {
            registry,
            shards,
            status,
            channels,
            pool: PoolIndex::new(0),
            #[cfg(feature = "serde")]
            pending_execution_log: None,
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
        self.shards.len()
    }
    pub fn channels(&self) -> &[ChannelName] {
        &self.channels
    }
    /// Names of the callbacks that will be appended for each shard.
    pub fn callback_names(&self) -> Vec<CallbackName> {
        (0..self.shards.len())
            .map(|index| format!("{LOGGING_CALLBACK_PREFIX}{index}]").into())
            .collect()
    }
    pub fn status(&self) -> LoggingStatus {
        self.status.clone()
    }
    pub fn in_pool(mut self, pool: PoolIndex) -> Self {
        self.pool = pool;
        self
    }
    pub fn with_diagnostic_policy(mut self, policy: crate::DiagnosticPolicy) -> Self {
        for shard in &mut self.shards {
            shard.session.set_diagnostic_policy(policy);
        }
        self
    }
    pub fn with_serializer(mut self, serializer: LogSerializer) -> Self {
        for shard in &mut self.shards {
            shard.session.set_serializer(serializer);
            for capture in &mut shard.captures {
                capture.set_serializer(serializer);
            }
        }
        self
    }
    /// Add bound execution-log captures to the first shard and remember the
    /// publishers to wrap the graph after logger callbacks are appended.
    #[cfg(feature = "serde")]
    pub fn with_execution_log_bound(
        mut self,
        bound: BoundExecutionLog<'graph_storage>,
    ) -> Result<Self, BoxedLogError> {
        if self.pending_execution_log.is_some() {
            return Err("execution log is already bound to this logging scope".into());
        }
        let BoundExecutionLog {
            modes,
            publishers,
            captures,
        } = bound;
        let serializer = self.shards[0].session.serializer();
        for mut capture in captures {
            capture.set_serializer(serializer);
            self.shards[0].captures.push(capture);
        }
        self.pending_execution_log = Some((modes, publishers));
        Ok(self)
    }
    /// Attach prebuilt execution-log metadata to the first shard. Used by
    /// standalone test sessions when the graph was already wrapped.
    #[cfg(all(feature = "serde", feature = "testing"))]
    pub fn with_execution_log(
        mut self,
        metadata: ExecutionLogMetadata,
    ) -> Result<Self, BoxedLogError> {
        self.shards[0]
            .session
            .attach_execution_log_for(metadata, self.channels.clone())?;
        Ok(self)
    }
    /// Attach periodic logger callbacks with zero modeled occupancy.
    pub fn attach_periodic<'scope>(
        self,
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
        schedule.run_on_start = false;
        let triggers = (0..self.shards.len()).map(|_| None).collect();
        self.attach(graph, schedule, triggers)
    }
    /// Attach input-triggered logger callbacks for simulation. Triggering captures
    /// wake their shard; loopback captures are drained only when another capture
    /// triggers the shard or at finish. Zero occupancy runs in `self.pool`; give
    /// that pool at least one virtual thread per shard.
    pub fn attach_simulation<'scope>(
        self,
        graph: BuiltGraph<'scope>,
    ) -> Result<BuiltGraph<'scope>, BoxedLogError>
    where
        'graph_storage: 'scope,
    {
        let triggers = (0..self.shards.len()).map(|_| None).collect();
        self.attach(graph, CallbackSchedule::input_triggered(), triggers)
    }
    /// Explicit events, not captured data arrivals, request event-mode flushes.
    pub fn attach_event<'scope>(
        self,
        graph: BuiltGraph<'scope>,
        triggers: Vec<FlushTrigger<'graph_storage>>,
    ) -> Result<BuiltGraph<'scope>, BoxedLogError>
    where
        'graph_storage: 'scope,
    {
        if triggers.len() != self.shards.len() {
            return Err("one flush trigger is required per logger shard".into());
        }
        self.attach(
            graph,
            CallbackSchedule::input_triggered(),
            triggers.into_iter().map(Some).collect(),
        )
    }
    fn attach<'scope>(
        mut self,
        graph: BuiltGraph<'scope>,
        schedule: CallbackSchedule,
        triggers: Vec<Option<FlushTrigger<'graph_storage>>>,
    ) -> Result<BuiltGraph<'scope>, BoxedLogError>
    where
        'graph_storage: 'scope,
    {
        if triggers.len() != self.shards.len() {
            return Err("one flush trigger is required per logger shard".into());
        }
        let completion = ShardCompletion::new(self.shards.len());
        let names = (0..self.shards.len())
            .map(|index| CallbackName::new(format!("{LOGGING_CALLBACK_PREFIX}{index}]")))
            .collect::<Vec<_>>();
        let shards = std::mem::take(&mut self.shards);
        let callbacks: Vec<LoggingCallback<'graph_storage>> = shards
            .into_iter()
            .zip(triggers)
            .map(|(shard, trigger)| {
                LoggingCallback::new(
                    crate::capture::CaptureSet::new(shard.captures),
                    shard.session,
                    trigger,
                    Arc::clone(&completion),
                )
            })
            .collect();
        #[cfg(feature = "serde")]
        let mut callbacks = callbacks;
        #[cfg(feature = "serde")]
        let prepared_execution_log = match self.pending_execution_log.take() {
            Some((modes, publishers)) => {
                let extra = callbacks
                    .iter()
                    .zip(&names)
                    .map(|(callback, name)| {
                        (
                            name.clone(),
                            CallbackInfo::collect(callback as &dyn Callback),
                        )
                    })
                    .collect::<Vec<_>>();
                let metadata = callback_graph::execution_log::prepare_execution_log_metadata(
                    &graph, &modes, extra,
                )?;
                callbacks[0].attach_execution_log(metadata.clone(), self.channels.clone())?;
                Some((metadata, publishers))
            }
            None => None,
        };
        let scheduled = callbacks.into_iter().zip(names).map(|(callback, name)| {
            ScheduledCallback::new(
                Arc::new(name),
                Box::new(callback),
                schedule
                    .clone()
                    .with_execution_duration(Duration::ZERO)
                    .in_pool(self.pool),
            )
        });
        let graph = graph
            .append_callbacks(scheduled)
            .map_err(|error| -> BoxedLogError {
                format!("logging attachment: {error:?}").into()
            })?;
        #[cfg(feature = "serde")]
        if let Some((metadata, publishers)) = prepared_execution_log {
            let graph = graph
                .with_execution_log_prepared(metadata, publishers)
                .map_err(|error| -> BoxedLogError {
                    format!("execution logging attachment: {error}").into()
                })?;
            completion.mark_attached();
            return Ok(graph);
        }
        self.registry.configure(graph.metadata().intern_tables())?;
        completion.mark_attached();
        Ok(graph)
    }
    /// Finalize standalone test sessions without callbacks.
    #[cfg(feature = "testing")]
    pub fn finish(mut self) -> Result<(), BoxedLogError> {
        let mut first_error = None;
        for shard in &mut self.shards {
            if let Err(error) = shard.session.finish(&mut shard.captures) {
                first_error.get_or_insert(error);
            }
        }
        if first_error.is_none()
            && let Err(error) = self.shards[0].session.write_clean_exit_artifact()
        {
            first_error = Some(error);
        }
        first_error.map_or(Ok(()), Err)
    }
}
