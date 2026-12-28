//! Owned, deterministic inspection of the final built graph.
use crate::PoolIndex;
use callback::{
    CallbackInfo, CallbackName, ChannelName,
    execution_log_schema::{Direction, TransportId},
};
use std::collections::BTreeMap;
use std::time::Duration;

pub use callback::channel::ChannelTopology;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduleValue {
    Fixed(Duration),
    Custom,
}
impl std::fmt::Display for ScheduleValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fixed(duration) => write!(f, "{duration:?}"),
            Self::Custom => f.write_str("custom"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct EndpointTopology {
    pub channel: ChannelName,
    pub transport: TransportId,
    /// Rust type of the payload
    pub payload_type: &'static str,
    pub capacity: usize,
    pub forwardable: bool,
    pub triggering: bool,
}

#[derive(Clone, Debug)]
pub struct CallbackTopology {
    pub name: CallbackName,
    pub pool: PoolIndex,
    pub inputs: Vec<EndpointTopology>,
    pub outputs: Vec<EndpointTopology>,
    pub periodic: Option<ScheduleValue>,
    pub estimated_execution_duration: Option<ScheduleValue>,
}

#[derive(Clone, Debug)]
pub(crate) struct PlannedEndpointTopology {
    pub(crate) output: bool,
    pub(crate) endpoint: EndpointTopology,
}

/// Immutable planning facts needed to describe the final graph.
#[derive(Clone, Debug, Default)]
pub(crate) struct TopologyMetadata {
    pub(crate) forwarding: Vec<crate::bundle::ForwardingEdge>,
    pub(crate) channels: Vec<ChannelTopology>,
    pub(crate) planned_endpoints: BTreeMap<CallbackName, Vec<PlannedEndpointTopology>>,
}

#[derive(Clone, Debug, Default)]
pub struct Topology {
    pub forwarding: Vec<crate::bundle::ForwardingEdge>,
    pub callbacks: Vec<CallbackTopology>,
}
impl Topology {
    pub(crate) fn from_graph(
        metadata: &TopologyMetadata,
        callbacks: &[crate::ScheduledCallback<'_>],
    ) -> Self {
        let callbacks = callbacks
            .iter()
            .map(|node| {
                let name = node.name.as_ref().clone();
                let schedule = &node.schedule;
                let periodic = if schedule.next_execution_time_callback.is_some() {
                    Some(ScheduleValue::Custom)
                } else {
                    schedule.period.map(ScheduleValue::Fixed)
                };
                let estimated_execution_duration = if schedule.execution_duration_callback.is_some()
                {
                    Some(ScheduleValue::Custom)
                } else {
                    schedule.execution_duration.map(ScheduleValue::Fixed)
                };
                let mut callback = CallbackTopology {
                    name: name.clone(),
                    pool: schedule.pool,
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    periodic,
                    estimated_execution_duration,
                };
                if let Some(planned) = metadata.planned_endpoints.get(&name) {
                    for endpoint in planned {
                        if endpoint.output {
                            callback.outputs.push(endpoint.endpoint.clone());
                        } else {
                            callback.inputs.push(endpoint.endpoint.clone());
                        }
                    }
                    let triggers = node
                        .info
                        .recording_endpoints
                        .iter()
                        .zip(&node.info.endpoint_details)
                        .filter(|(endpoint, _)| endpoint.direction == Direction::Received)
                        .map(|(_, details)| details.triggers_execution);
                    for (input, triggering) in callback.inputs.iter_mut().zip(triggers) {
                        input.triggering = triggering;
                    }
                } else {
                    add_callback_info(&mut callback, &node.info, &metadata.channels);
                }
                callback
            })
            .collect();
        Self {
            forwarding: metadata.forwarding.clone(),
            callbacks,
        }
    }
}

impl Topology {
    fn callbacks_by_pool(&self) -> BTreeMap<PoolIndex, Vec<&CallbackTopology>> {
        let mut pools: BTreeMap<PoolIndex, Vec<&CallbackTopology>> = BTreeMap::new();
        for callback in &self.callbacks {
            pools.entry(callback.pool).or_default().push(callback);
        }
        pools
    }
}

fn add_callback_info(
    callback: &mut CallbackTopology,
    info: &CallbackInfo,
    channels: &[ChannelTopology],
) {
    for (endpoint, details) in info.recording_endpoints.iter().zip(&info.endpoint_details) {
        let output = endpoint.direction == Direction::Published;
        let channel = channels
            .iter()
            .find(|channel| channel.name == endpoint.channel);
        let capacity = details.capacity.unwrap_or_else(|| {
            if output {
                let index = endpoint
                    .publisher_index
                    .map(|index| index as usize)
                    .unwrap_or(endpoint.ordinal);
                channel
                    .and_then(|channel| channel.publishers.get(index))
                    .copied()
                    .unwrap_or(0)
            } else {
                channel
                    .and_then(|channel| channel.subscribers.get(endpoint.ordinal))
                    .copied()
                    .unwrap_or(0)
            }
        });
        let endpoint = EndpointTopology {
            channel: endpoint.channel.clone(),
            transport: endpoint.transport.clone(),
            payload_type: details.payload_type,
            capacity,
            forwardable: false,
            triggering: details.triggers_execution,
        };
        if output {
            callback.outputs.push(endpoint);
        } else {
            callback.inputs.push(endpoint);
        }
    }
}

fn endpoint_label(endpoint: &EndpointTopology) -> String {
    let mut label = format!("capacity={}", endpoint.capacity);
    if endpoint.forwardable {
        label.push_str(" forwardable");
    }
    if endpoint.triggering {
        label.push_str(" triggering");
    }
    label
}

impl std::fmt::Display for Topology {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (pool, callbacks) in self.callbacks_by_pool() {
            writeln!(f, "pool_{}:", pool.as_usize())?;
            for callback in callbacks {
                writeln!(f, "  - {}", callback.name)?;
                if !callback.inputs.is_empty() {
                    writeln!(f, "    - inputs:")?;
                    for endpoint in &callback.inputs {
                        writeln!(
                            f,
                            "      - {}: {}",
                            endpoint.channel.as_str(),
                            endpoint_label(endpoint)
                        )?;
                    }
                }
                if !callback.outputs.is_empty() {
                    writeln!(f, "    - outputs:")?;
                    for endpoint in &callback.outputs {
                        writeln!(
                            f,
                            "      - {}: {}",
                            endpoint.channel.as_str(),
                            endpoint_label(endpoint)
                        )?;
                    }
                }
                if let Some(periodic) = &callback.periodic {
                    writeln!(f, "    - periodic: {periodic}")?;
                }
                if let Some(duration) = &callback.estimated_execution_duration {
                    writeln!(f, "    - estimated_execution_duration: {duration}")?;
                }
            }
        }
        Ok(())
    }
}
impl Topology {
    /// Render without side effects. Quoted DOT IDs keep arbitrary names distinct.
    pub fn dot(&self) -> String {
        use std::fmt::Write;
        let mut text = String::from("digraph workload {\n");
        let mut channels: Vec<ChannelName> = Vec::new();
        let mut add_channel = |channel: &ChannelName| {
            if !channels.contains(channel) {
                channels.push(channel.clone());
            }
        };
        for callback in &self.callbacks {
            for endpoint in callback.inputs.iter().chain(&callback.outputs) {
                add_channel(&endpoint.channel);
            }
        }
        for edge in &self.forwarding {
            add_channel(&edge.source_channel);
            add_channel(&edge.output_channel);
        }
        channels.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        for edge in &self.forwarding {
            writeln!(
                text,
                "  {:?} -> {:?} [style=dashed,label={:?}];",
                format!("channel:{}", edge.source_channel.as_str()),
                format!("channel:{}", edge.output_channel.as_str()),
                format!(
                    "{}.{}.{}",
                    edge.callback.as_deref().unwrap_or("?"),
                    edge.output,
                    edge.field
                )
            )
            .unwrap();
        }
        for (pool, callbacks) in self.callbacks_by_pool() {
            writeln!(
                text,
                "  subgraph {:?} {{",
                format!("cluster_pool_{}", pool.as_usize())
            )
            .unwrap();
            writeln!(text, "    label={:?};", format!("pool_{}", pool.as_usize())).unwrap();
            for callback in callbacks {
                let mut label = callback.name.to_string();
                if let Some(periodic) = &callback.periodic {
                    label.push_str(&format!("\nperiodic: {periodic}"));
                }
                if let Some(duration) = &callback.estimated_execution_duration {
                    label.push_str(&format!("\nestimated_execution_duration: {duration}"));
                }
                writeln!(
                    text,
                    "    {:?} [shape=box,label={:?}];",
                    format!("callback:{}", callback.name.as_str()),
                    label
                )
                .unwrap();
            }
            writeln!(text, "  }}").unwrap();
        }
        for channel in &channels {
            writeln!(
                text,
                "  {:?} [shape=ellipse,label={:?}];",
                format!("channel:{}", channel.as_str()),
                channel.as_str()
            )
            .unwrap();
        }
        for callback in &self.callbacks {
            let callback_id = format!("callback:{}", callback.name.as_str());
            for endpoint in &callback.inputs {
                let channel = format!("channel:{}", endpoint.channel.as_str());
                writeln!(
                    text,
                    "  {channel:?} -> {callback_id:?} [label={:?}];",
                    endpoint_label(endpoint)
                )
                .unwrap();
            }
            for endpoint in &callback.outputs {
                let channel = format!("channel:{}", endpoint.channel.as_str());
                writeln!(
                    text,
                    "  {callback_id:?} -> {channel:?} [label={:?}];",
                    endpoint_label(endpoint)
                )
                .unwrap();
            }
        }
        text.push_str("}\n");
        text
    }
}
