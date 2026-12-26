//! Exact per-endpoint bindings planned before allocating graph storage.
//!
//! ```no_run
//! use exact_replay_executor::{ExactReplayPlan, ExactReplayExecutor, ReplayLog};
//! use callback_graph::{GraphPlan, CallbackRegistration};
//! fn replay(callbacks: Vec<CallbackRegistration>, log: ReplayLog) -> Result<(), Box<dyn std::error::Error>> {
//!     let mut plan = GraphPlan::default();
//!     for callback in callbacks { callback.register(&mut plan)?; }
//!     let replay = ExactReplayPlan::declare(&mut plan, &log)?;
//!     let storage = plan.allocate()?;
//!     let bindings = storage.bind()?;
//!     let replay = replay.bind(&bindings)?;
//!     let graph = storage.build_with(&bindings)?;
//!     let report = ExactReplayExecutor::new(graph, log, replay)?.run()?;
//!     assert!(report.is_exact());
//!     Ok(())
//! }
//! ```
use crate::{
    ExactReplayStepError, OutputCapture, ReplayBindings, ReplayLog, SourceCache, SourceCachePlan,
};
use callback::execution_log_schema::{Direction, TransportId, TransportKind};
use callback_graph::{GraphBindings, GraphPlan, capture::OutputBinding, replay::SourceBinding};
use std::collections::{BTreeSet, HashMap, HashSet};

enum EndpointBinding {
    Input(SourceBinding),
    Output {
        binding: OutputBinding,
        channel: callback::ChannelName,
        payload_type: String,
        capacity: usize,
    },
}

enum Request {
    Input {
        name: callback::CallbackName,
        ordinal: usize,
    },
    Output {
        name: callback::CallbackName,
        ordinal: usize,
        channel: callback::ChannelName,
        payload_type: String,
        capacity: usize,
    },
}

/// A caller-supplied endpoint binding, omitted from inferred wiring.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExplicitReplayEndpoint {
    callback: callback::CallbackName,
    output: bool,
    ordinal: usize,
}
impl ExplicitReplayEndpoint {
    pub fn input(callback: impl Into<callback::CallbackName>, ordinal: usize) -> Self {
        Self {
            callback: callback.into(),
            output: false,
            ordinal,
        }
    }
    pub fn output(callback: impl Into<callback::CallbackName>, ordinal: usize) -> Self {
        Self {
            callback: callback.into(),
            output: true,
            ordinal,
        }
    }
}

/// Validates a recorded callback layout and prepares isolated per-endpoint replay wiring.
pub struct ExactReplayPlan {
    endpoints: Vec<(callback::CallbackName, usize, EndpointBinding)>,
    local_outputs: Vec<(callback::ChannelName, usize, bool)>,
}
impl ExactReplayPlan {
    pub fn declare(plan: &mut GraphPlan, log: &ReplayLog) -> Result<Self, ExactReplayStepError> {
        Self::declare_with_explicit(plan, log, &BTreeSet::new())
    }
    /// Keep selected endpoints explicit for custom/contextual decoders. Add their
    /// bindings to the returned ReplayBindings before constructing the executor.
    pub fn declare_with_explicit(
        plan: &mut GraphPlan,
        log: &ReplayLog,
        endpoints: &std::collections::BTreeSet<ExplicitReplayEndpoint>,
    ) -> Result<Self, ExactReplayStepError> {
        log.validate_replayed()?;
        let descriptor = log.descriptor_ref();
        let replayed = descriptor
            .callbacks
            .iter()
            .enumerate()
            .filter(|(index, _)| log.is_replayed_index(*index))
            .count();
        if plan.callback_names().count() != replayed {
            return Err(ExactReplayStepError::Setup(
                "replay callback count differs from descriptor".into(),
            ));
        }
        let mut requests = Vec::new();
        let mut local_outputs = Vec::new();
        let mut remaining = endpoints.clone();
        let mut names = HashSet::new();
        for (index, callback) in descriptor.callbacks.iter().enumerate() {
            if !names.insert(&callback.name) {
                return Err(ExactReplayStepError::Setup(
                    "duplicate recorded callback name".into(),
                ));
            }
            if log.is_skipped_index(index) {
                continue;
            }
            let actual = plan
                .callback_endpoints(&callback.name)
                .map_err(|e| ExactReplayStepError::Setup(e.to_string()))?;
            if actual.len() != callback.endpoints.len() {
                return Err(ExactReplayStepError::Setup(format!(
                    "endpoint count differs for '{}'",
                    callback.name
                )));
            }
            let mut ordinals = [0, 0];
            let mut mapped = HashMap::new();
            for endpoint in actual {
                let direction = usize::from(endpoint.is_output());
                mapped.insert((endpoint.is_output(), ordinals[direction]), endpoint);
                ordinals[direction] += 1;
            }
            for expected in &callback.endpoints {
                let output = expected.direction == Direction::Published;
                let endpoint = mapped.remove(&(output, expected.ordinal)).ok_or_else(|| {
                    ExactReplayStepError::Setup(format!(
                        "unknown/duplicate endpoint for '{}' ordinal {}",
                        callback.name, expected.ordinal
                    ))
                })?;
                if endpoint.channel != expected.channel.as_str()
                    || endpoint.payload_type != expected.payload_type
                    || endpoint.transport != expected.transport
                    || endpoint.kind != expected.kind
                {
                    return Err(ExactReplayStepError::Setup(format!(
                        "endpoint layout differs for '{}' ordinal {}",
                        callback.name, expected.ordinal
                    )));
                }
                if output && endpoint.transport != TransportId::NATIVE {
                    local_outputs.push((
                        endpoint.channel.clone(),
                        endpoint.index,
                        endpoint.kind == TransportKind::ForeignTrigger,
                    ));
                }
                if endpoint.kind == TransportKind::ForeignTrigger {
                    continue;
                }
                if remaining.remove(&ExplicitReplayEndpoint {
                    callback: callback.name.clone(),
                    output,
                    ordinal: expected.ordinal,
                }) {
                    continue;
                }
                let capable = if output {
                    plan.can_observe_output(&callback.name, expected.ordinal)
                } else {
                    plan.can_inject_input(&callback.name, expected.ordinal)
                }
                .map_err(|e| ExactReplayStepError::Setup(e.to_string()))?;
                if !capable {
                    return Err(ExactReplayStepError::Setup(format!(
                        "channel '{}': missing {} capability; use an explicit endpoint binding",
                        endpoint.channel,
                        if output {
                            "serialization"
                        } else {
                            "context-free decoding"
                        }
                    )));
                }
                if plan
                    .endpoint_is_configured(&callback.name, expected.ordinal, output)
                    .map_err(|e| ExactReplayStepError::Setup(e.to_string()))?
                {
                    return Err(ExactReplayStepError::Setup(format!(
                        "replay endpoint '{}' ordinal {} already configured",
                        callback.name, expected.ordinal
                    )));
                }
                if output {
                    requests.push(Request::Output {
                        name: callback.name.clone(),
                        ordinal: expected.ordinal,
                        channel: endpoint.channel.clone(),
                        payload_type: endpoint.payload_type.to_owned(),
                        capacity: endpoint.capacity,
                    });
                } else {
                    requests.push(Request::Input {
                        name: callback.name.clone(),
                        ordinal: expected.ordinal,
                    });
                }
            }
        }
        if !remaining.is_empty() {
            return Err(ExactReplayStepError::Setup(format!(
                "explicit replay endpoints do not identify data endpoints: {remaining:?}"
            )));
        }
        // Validate the complete descriptor before any endpoints are added or rewired.
        let mut endpoints = Vec::new();
        for request in requests {
            let (name, ordinal, bind) = match request {
                Request::Input { name, ordinal } => {
                    let bind = plan
                        .inject_input(&name, ordinal, 1)
                        .map(EndpointBinding::Input)
                        .map_err(|e| ExactReplayStepError::Setup(e.to_string()))?;
                    (name, ordinal, bind)
                }
                Request::Output {
                    name,
                    ordinal,
                    channel,
                    payload_type,
                    capacity,
                } => {
                    let binding = plan
                        .observe_output(&name, ordinal)
                        .map_err(|e| ExactReplayStepError::Setup(e.to_string()))?;
                    (
                        name,
                        ordinal,
                        EndpointBinding::Output {
                            binding,
                            channel,
                            payload_type,
                            capacity,
                        },
                    )
                }
            };
            endpoints.push((name, ordinal, bind));
        }
        Ok(Self {
            endpoints,
            local_outputs,
        })
    }
    /// Bind before callback factories consume their endpoints. No publisher indices
    /// are changed; the executor translates them into recorded identity space.
    /// IPC publishers and notifiers, including explicit outputs, use local delivery.
    pub fn bind<'a>(
        self,
        bindings: &GraphBindings<'a>,
    ) -> Result<ReplayBindings<'a>, ExactReplayStepError> {
        for (channel, index, notifier) in self.local_outputs {
            bindings
                .set_output_local(channel.as_str(), index, notifier)
                .map_err(|e| ExactReplayStepError::Setup(e.to_string()))?;
        }
        let mut replay = ReplayBindings::new();
        for (name, ordinal, endpoint) in self.endpoints {
            match endpoint {
                EndpointBinding::Input(bind) => replay.add_input(
                    name,
                    ordinal,
                    bind(bindings).map_err(|e| ExactReplayStepError::Setup(e.to_string()))?,
                )?,
                EndpointBinding::Output {
                    binding,
                    channel,
                    payload_type,
                    capacity,
                } => {
                    let capture = OutputCapture::new(channel, payload_type, capacity);
                    binding
                        .attach(bindings, capture.sink())
                        .map_err(|e| ExactReplayStepError::Setup(e.to_string()))?;
                    replay.add_output(name, ordinal, capture)?;
                }
            }
        }
        Ok(replay)
    }
    /// Typed extension for contextual forwarding graphs: reserve source retention
    /// from distinct full-header identities in the log, including reproduced outputs.
    pub fn source_cache<T: Send + Sync + 'static>(
        plan: &mut GraphPlan,
        log: &ReplayLog,
        channel: &str,
    ) -> Result<GraphSourceCachePlan<T>, ExactReplayStepError> {
        let plan = plan
            .native::<T>(channel)
            .map_err(|error| ExactReplayStepError::Setup(error.to_string()))?;
        let cache =
            SourceCachePlan::declare(plan, log.source_capacity(channel)).map_err(|error| {
                ExactReplayStepError::Setup(format!("source cache '{channel}': {error:?}"))
            })?;
        Ok(GraphSourceCachePlan {
            channel: channel.into(),
            cache,
        })
    }
}

/// Typed extension for contextual forwarding graphs: reserve source retention
/// from distinct full-header identities in the log, including reproduced outputs.
pub struct GraphSourceCachePlan<T> {
    channel: callback::ChannelName,
    cache: SourceCachePlan<T>,
}
impl<T: Send + Sync + 'static> GraphSourceCachePlan<T>
where
    for<'ctx> T: callback::loggable::Loggable<Context<'ctx> = ()>,
{
    /// Install the loader automatically; return the typed cache for contextual decoders.
    pub fn bind<'a>(
        self,
        bindings: &GraphBindings<'a>,
        replay: &mut ReplayBindings<'a>,
    ) -> Result<SourceCache<'a, T>, ExactReplayStepError> {
        let cache = self
            .cache
            .bind(
                bindings
                    .native::<T>(&self.channel)
                    .map_err(|error| ExactReplayStepError::Setup(error.to_string()))?,
            )
            .map_err(|error| ExactReplayStepError::Setup(error.to_string()))?;
        let loader = cache.clone();
        replay.add_cache(self.channel, move |serializer, header, bytes| {
            loader.load(serializer, header, bytes)
        })?;
        Ok(cache)
    }
}
