//! Graph planning for owned payloads and storage-borrowing Forwarded source bundles.
//! Storage remains externally owned; only the construction metadata is erased.
use crate::{
    BuiltGraph, ScheduledCallback, bundle, capture, endpoints, plugin, replay, topology, transport,
};
use callback::{
    Callback, CallbackName, ChannelBindings, ChannelName, ChannelPlan, ChannelStorage,
    SubscriberPolicy,
};
use std::{
    any::{Any, TypeId},
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    marker::PhantomData,
    ops::Range,
    sync::Arc,
    time::Duration,
};

#[derive(Debug)]
pub struct BuildError(pub String);
impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for BuildError {}
impl From<callback::EndpointError> for BuildError {
    fn from(e: callback::EndpointError) -> Self {
        Self(e.to_string())
    }
}
impl From<callback::StorageError> for BuildError {
    fn from(e: callback::StorageError) -> Self {
        Self(format!("{e:?}"))
    }
}

pub trait CallbackDefinition {
    /// Default schedule used by high-level builders when a registration does not override it.
    fn schedule() -> crate::CallbackSchedule
    where
        Self: Sized,
    {
        crate::CallbackSchedule::input_triggered().with_execution_duration(Duration::ZERO)
    }

    fn register(
        self: Box<Self>,
        channels: &mut GraphPlan,
        overrides: &ChannelOverrides,
    ) -> Result<CallbackBinding, BuildError>;
}
/// A single-use binding operation valid for any borrow of the allocated storage.
pub type CallbackBinding = Box<
    dyn for<'graph_storage> FnOnce(
        &GraphBindings<'graph_storage>,
    ) -> Result<Box<dyn Callback + 'graph_storage>, BuildError>,
>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EndpointDirection {
    Input,
    Output,
}
impl EndpointDirection {
    fn name(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointMultiplicity {
    Single,
    Repeated,
}

#[derive(Debug, Clone)]
enum EndpointChannels {
    Single(ChannelName),
    Repeated(Vec<ChannelName>),
}

/// Overrides refer to callback argument names, not to default channel names or
/// channel endpoint indices. Resolution precedes all endpoint registration.
#[derive(Debug, Clone, Default)]
pub struct ChannelOverrides {
    channels: BTreeMap<(EndpointDirection, String), EndpointChannels>,
}
impl ChannelOverrides {
    fn insert_single(
        &mut self,
        direction: EndpointDirection,
        endpoint: impl Into<String>,
        channel: impl Into<ChannelName>,
    ) -> &mut Self {
        self.channels.insert(
            (direction, endpoint.into()),
            EndpointChannels::Single(channel.into()),
        );
        self
    }

    fn insert_repeated(
        &mut self,
        direction: EndpointDirection,
        endpoint: impl Into<String>,
        channels: impl IntoIterator<Item = impl Into<ChannelName>>,
    ) -> &mut Self {
        self.channels.insert(
            (direction, endpoint.into()),
            EndpointChannels::Repeated(channels.into_iter().map(Into::into).collect()),
        );
        self
    }

    pub fn input_channel(
        &mut self,
        endpoint: impl Into<String>,
        channel: impl Into<ChannelName>,
    ) -> &mut Self {
        self.insert_single(EndpointDirection::Input, endpoint, channel)
    }
    pub fn output_channel(
        &mut self,
        endpoint: impl Into<String>,
        channel: impl Into<ChannelName>,
    ) -> &mut Self {
        self.insert_single(EndpointDirection::Output, endpoint, channel)
    }
    pub fn input_channels(
        &mut self,
        endpoint: impl Into<String>,
        channels: impl IntoIterator<Item = impl Into<ChannelName>>,
    ) -> &mut Self {
        self.insert_repeated(EndpointDirection::Input, endpoint, channels)
    }
    pub fn output_channels(
        &mut self,
        endpoint: impl Into<String>,
        channels: impl IntoIterator<Item = impl Into<ChannelName>>,
    ) -> &mut Self {
        self.insert_repeated(EndpointDirection::Output, endpoint, channels)
    }

    pub fn validate(
        &self,
        endpoints: &[(&str, EndpointDirection, EndpointMultiplicity)],
    ) -> Result<(), BuildError> {
        for ((direction, name), channels) in &self.channels {
            let (_, actual_direction, multiplicity) = endpoints
                .iter()
                .find(|(endpoint, _, _)| *endpoint == name)
                .ok_or_else(|| {
                    BuildError(format!("unknown {} endpoint '{name}'", direction.name()))
                })?;
            if actual_direction != direction {
                return Err(BuildError(format!(
                    "endpoint '{name}' is an {}, not an {}",
                    actual_direction.name(),
                    direction.name()
                )));
            }
            match (multiplicity, channels) {
                (EndpointMultiplicity::Single, EndpointChannels::Single(channel)) => {
                    if channel.as_str().is_empty() {
                        return Err(BuildError(format!(
                            "endpoint '{name}' has an empty channel override"
                        )));
                    }
                }
                (EndpointMultiplicity::Repeated, EndpointChannels::Repeated(channels)) => {
                    if channels.iter().any(|channel| channel.as_str().is_empty()) {
                        return Err(BuildError(format!(
                            "repeated endpoint '{name}' has an empty channel name"
                        )));
                    }
                }
                (EndpointMultiplicity::Single, EndpointChannels::Repeated(_)) => {
                    return Err(BuildError(format!(
                        "endpoint '{name}' is a single endpoint; use {}_channel instead of {}_channels",
                        direction.name(),
                        direction.name()
                    )));
                }
                (EndpointMultiplicity::Repeated, EndpointChannels::Single(_)) => {
                    return Err(BuildError(format!(
                        "endpoint '{name}' is repeated; use {}_channels to configure its channel list",
                        direction.name()
                    )));
                }
            }
        }
        for (name, direction, multiplicity) in endpoints {
            if *multiplicity == EndpointMultiplicity::Repeated
                && !self
                    .channels
                    .contains_key(&(*direction, (*name).to_owned()))
            {
                return Err(BuildError(format!(
                    "repeated {} endpoint '{name}' is missing its channel list",
                    direction.name()
                )));
            }
        }
        Ok(())
    }
    pub fn resolve(
        &self,
        endpoint: &str,
        direction: EndpointDirection,
        default: impl FnOnce() -> ChannelName,
    ) -> Result<ChannelName, BuildError> {
        let name = match self.channels.get(&(direction, endpoint.to_owned())) {
            Some(EndpointChannels::Single(name)) => name.clone(),
            Some(EndpointChannels::Repeated(_)) => {
                return Err(BuildError(format!(
                    "repeated endpoint '{endpoint}' cannot be resolved as a single channel"
                )));
            }
            None => default(),
        };
        if name.as_str().is_empty() {
            return Err(BuildError(format!(
                "endpoint '{endpoint}' has an empty channel name"
            )));
        }
        Ok(name)
    }
    pub fn resolve_repeated(
        &self,
        endpoint: &str,
        direction: EndpointDirection,
    ) -> Result<Vec<ChannelName>, BuildError> {
        match self.channels.get(&(direction, endpoint.to_owned())) {
            Some(EndpointChannels::Repeated(channels)) => {
                if channels.iter().any(|channel| channel.as_str().is_empty()) {
                    return Err(BuildError(format!(
                        "repeated endpoint '{endpoint}' has an empty channel name"
                    )));
                }
                Ok(channels.clone())
            }
            Some(EndpointChannels::Single(_)) => Err(BuildError(format!(
                "endpoint '{endpoint}' is repeated; use {}_channels",
                direction.name()
            ))),
            None => Err(BuildError(format!(
                "repeated {} endpoint '{endpoint}' is missing its channel list",
                direction.name()
            ))),
        }
    }
}

/// An unbound callback and its per-instance configuration, reusable by executor and
/// test graph construction. Channel wiring becomes fixed during registration.
pub struct CallbackRegistration {
    name: CallbackName,
    schedule: crate::CallbackSchedule,
    callback: Box<dyn CallbackDefinition>,
    channels: ChannelOverrides,
}
impl CallbackRegistration {
    pub fn new(
        name: impl Into<CallbackName>,
        callback: impl CallbackDefinition + 'static,
        schedule: crate::CallbackSchedule,
    ) -> Self {
        Self {
            name: name.into(),
            callback: Box::new(callback),
            schedule,
            channels: ChannelOverrides::default(),
        }
    }
    pub fn schedule(&mut self, schedule: crate::CallbackSchedule) -> &mut Self {
        self.schedule = schedule;
        self
    }
    pub fn input_channel(
        &mut self,
        endpoint: impl Into<String>,
        channel: impl Into<ChannelName>,
    ) -> &mut Self {
        self.channels.input_channel(endpoint, channel);
        self
    }
    pub fn output_channel(
        &mut self,
        endpoint: impl Into<String>,
        channel: impl Into<ChannelName>,
    ) -> &mut Self {
        self.channels.output_channel(endpoint, channel);
        self
    }
    pub fn input_channels(
        &mut self,
        endpoint: impl Into<String>,
        channels: impl IntoIterator<Item = impl Into<ChannelName>>,
    ) -> &mut Self {
        self.channels.input_channels(endpoint, channels);
        self
    }
    pub fn output_channels(
        &mut self,
        endpoint: impl Into<String>,
        channels: impl IntoIterator<Item = impl Into<ChannelName>>,
    ) -> &mut Self {
        self.channels.output_channels(endpoint, channels);
        self
    }
    pub fn register(self, plan: &mut GraphPlan) -> Result<(), BuildError> {
        if plan.callbacks_to_endpoints.contains_key(self.name.as_str()) {
            return Err(BuildError(format!("duplicate callback '{}'", self.name)));
        }
        let start = plan.endpoints.len();
        plan.active_callback = Some(self.name.clone());
        let binding = self
            .callback
            .register(plan, &self.channels)
            .map_err(|e| BuildError(format!("callback '{}': {e}", self.name)));
        plan.active_callback = None;
        let binding = binding?;
        plan.callbacks_to_endpoints
            .insert(self.name.clone(), start..plan.endpoints.len());
        plan.pending_callbacks
            .push((self.name, self.schedule, binding));
        Ok(())
    }
}

type PendingCallback = (CallbackName, crate::CallbackSchedule, CallbackBinding);

impl<T: Send + Sync + 'static> plugin::ChannelPlanExt for ChannelPlan<T> {
    fn forwarding_slots(&self) -> Result<usize, BuildError> {
        self.total_publisher_capacity().map_err(Into::into)
    }
    fn reserve_forwarding(&mut self, capacity: usize) -> Result<(), BuildError> {
        self.set_forwarding_retention(capacity);
        Ok(())
    }
    fn topology(&self) -> topology::ChannelTopology {
        self.topology()
    }
    fn validate(&self) -> Result<(), BuildError> {
        ChannelPlan::validate(self).map_err(Into::into)
    }
    fn payload_type(&self) -> &'static str {
        std::any::type_name::<T>()
    }
    fn allocate(self: Box<Self>) -> Result<Box<dyn plugin::ChannelStorageExt>, BuildError> {
        Ok(Box::new(ChannelPlan::allocate(*self)?))
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
impl<T: Send + Sync + 'static> plugin::ChannelStorageExt for ChannelStorage<T> {
    fn bind(&self) -> Result<Box<dyn plugin::ChannelBindingExt + '_>, BuildError> {
        Ok(Box::new(self.bind()))
    }
}
impl<'a, T: 'static> plugin::ChannelBindingExt for ChannelBindings<'a, T> {
    fn payload(&self) -> TypeId {
        TypeId::of::<T>()
    }
    fn pointer(&self) -> Option<*const ()> {
        Some((self as *const Self).cast())
    }
}

pub(crate) struct Channel {
    pub(crate) capture: Option<capture::CaptureDeclaration>,
    pub(crate) replay: Option<replay::SourceDeclaration>,
    pub(crate) origin: Option<CallbackName>,
    pub(crate) plan: Box<dyn plugin::ChannelPlanExt>,
    pub(crate) publishers: usize,
    pub(crate) subscribers: usize,
}
/// Handle for a foreign input publisher declared by [`GraphPlan::foreign_input`].
///
/// The key carries the channel name and publisher index so callers never need
/// to look either up.
pub struct ForeignInputKey<T> {
    channel: ChannelName,
    publisher: usize,
    _payload: PhantomData<fn(T) -> T>,
}

#[derive(Default)]
pub struct GraphPlan {
    pub(crate) forwarding_edges: Vec<bundle::ForwardingEdge>,
    pub(crate) active_callback: Option<CallbackName>,
    pub(crate) channels: BTreeMap<ChannelName, Channel>,
    pub(crate) endpoints: Vec<endpoints::PlannedEndpoint>,
    pub(crate) callbacks_to_endpoints: BTreeMap<CallbackName, Range<usize>>,
    pending_callbacks: Vec<PendingCallback>,
    pub(crate) transports: transport::TransportTable,
    pub(crate) plugins: Vec<Box<dyn plugin::GraphPlugin>>,
}
impl GraphPlan {
    /// Generated registration annotates each endpoint after its checked declaration.
    #[doc(hidden)]
    pub fn annotate_last_endpoint(&mut self, name: &str, forwardable: bool) {
        let endpoint = self
            .endpoints
            .last_mut()
            .expect("endpoint must be declared before annotation");
        endpoint.name = Some(name.into());
        endpoint.forwardable = forwardable;
    }
    pub fn install_plugin<P: plugin::GraphPlugin>(&mut self, plugin: P) -> &mut Self {
        self.plugins.push(Box::new(plugin));
        self
    }
    pub fn has_plugin<P: plugin::GraphPlugin>(&mut self) -> bool {
        self.plugins.iter().any(|plugin| plugin.as_any().is::<P>())
    }
    pub fn plugin<P: plugin::GraphPlugin>(&self) -> Option<&P> {
        self.plugins
            .iter()
            .find_map(|plugin| plugin.as_any().downcast_ref::<P>())
    }
    pub fn plugin_mut<P: plugin::GraphPlugin>(&mut self) -> Option<&mut P> {
        self.plugins
            .iter_mut()
            .find_map(|plugin| plugin.as_any_mut().downcast_mut::<P>())
    }
    pub fn channel_plan_or_insert<P: plugin::ChannelPlanExt>(
        &mut self,
        name: &str,
        create: impl FnOnce() -> P,
    ) -> Result<&mut P, BuildError> {
        let entry = self.channels.entry(name.into()).or_insert_with(|| Channel {
            capture: None,
            replay: None,
            origin: self.active_callback.clone(),
            plan: Box::new(create()),
            publishers: 0,
            subscribers: 0,
        });
        let existing = entry.plan.payload_type();
        let origin = entry
            .origin
            .as_ref()
            .map(|callback| callback.as_str())
            .unwrap_or("direct declaration");
        entry
            .plan
            .as_any_mut()
            .downcast_mut::<P>()
            .ok_or_else(|| {
                BuildError(format!(
                    "channel '{name}': incompatible payload type or transport (first declared by '{origin}' as {existing}, requested {})",
                    std::any::type_name::<P>()
                ))
            })
    }
    pub fn channel_plan_mut<P: plugin::ChannelPlanExt>(
        &mut self,
        name: &str,
    ) -> Result<&mut P, BuildError> {
        self.channels
            .get_mut(name)
            .ok_or_else(|| BuildError(format!("unknown channel '{name}'")))?
            .plan
            .as_any_mut()
            .downcast_mut::<P>()
            .ok_or_else(|| BuildError(format!("channel '{name}': incompatible plan type")))
    }
    pub fn channel_exists(&self, name: &str) -> bool {
        self.channels.contains_key(name)
    }
    pub fn channel_publishers(&self, name: &str) -> usize {
        self.channels
            .get(name)
            .map_or(0, |channel| channel.publishers)
    }
    /// Current topology of one planned channel, before storage allocation.
    pub fn channel_topology(&self, name: &str) -> Option<callback::channel::ChannelTopology> {
        self.channels
            .get(name)
            .map(|channel| channel.plan.topology())
    }
    pub fn note_publisher(&mut self, name: &str) {
        if let Some(channel) = self.channels.get_mut(name) {
            channel.publishers += 1;
        }
    }
    pub fn note_subscriber(&mut self, name: &str) {
        if let Some(channel) = self.channels.get_mut(name) {
            channel.subscribers += 1;
        }
    }
    pub fn push_endpoint(&mut self, endpoint: endpoints::PlannedEndpoint) {
        self.endpoints.push(endpoint);
    }
    pub fn endpoints(&self) -> &[endpoints::PlannedEndpoint] {
        &self.endpoints
    }
    pub fn set_transport(
        &mut self,
        channel: &ChannelName,
        kind: transport::ChannelKind,
        transport: callback::execution_log_schema::TransportId,
    ) {
        self.transports.insert(channel.clone(), kind, transport);
    }
    pub fn transport(
        &self,
        channel: &str,
        kind: transport::ChannelKind,
    ) -> Option<&callback::execution_log_schema::TransportId> {
        self.transports.get(channel, kind)
    }
    pub fn is_native_channel(&self, channel: &str) -> bool {
        self.transports.is_native(channel)
    }
    pub fn has_foreign_trigger_channel(&self, channel: &str) -> bool {
        self.transports.has_foreign_trigger(channel)
    }
    pub fn channel_requirements(&self) -> Result<Vec<plugin::ChannelRequirement>, BuildError> {
        let mut requirements = Vec::new();
        for (name, channel) in &self.channels {
            if let Some(requirement) = channel.plan.requirements()? {
                requirements.push((name.clone(), requirement));
            }
        }
        Ok(requirements)
    }
    pub fn apply_prepared_to_channels(&mut self, prepared: &dyn Any) -> Result<(), BuildError> {
        for channel in self.channels.values_mut() {
            channel.plan.apply_prepared(prepared)?;
        }
        Ok(())
    }
    pub fn register_capture_declaration(
        &mut self,
        channel: &str,
        declaration: capture::CaptureDeclaration,
    ) -> Result<(), BuildError> {
        self.channels
            .get_mut(channel)
            .ok_or_else(|| BuildError(format!("unknown channel '{channel}'")))?
            .capture
            .get_or_insert(declaration);
        Ok(())
    }
    pub fn register_replay_declaration(
        &mut self,
        channel: &str,
        declaration: replay::SourceDeclaration,
    ) -> Result<(), BuildError> {
        self.channels
            .get_mut(channel)
            .ok_or_else(|| BuildError(format!("unknown channel '{channel}'")))?
            .replay
            .get_or_insert(declaration);
        Ok(())
    }
    fn topology_metadata(&self) -> topology::TopologyMetadata {
        let mut channels: Vec<_> = self
            .channels
            .values()
            .map(|channel| channel.plan.topology())
            .collect();
        for plugin in &self.plugins {
            for channel in plugin.topology(self) {
                if !self.channels.contains_key(&channel.name) {
                    channels.push(channel);
                }
            }
        }
        channels.sort_by(|a, b| a.name.cmp(&b.name));
        let planned_endpoints = self
            .callbacks_to_endpoints
            .iter()
            .map(|(callback, endpoints)| {
                let endpoints = self.endpoints[endpoints.clone()]
                    .iter()
                    .map(|endpoint| topology::PlannedEndpointTopology {
                        output: endpoint.is_output(),
                        endpoint: topology::EndpointTopology {
                            forwardable: endpoint.forwardable,
                            channel: endpoint.channel.clone(),
                            transport: endpoint.transport.clone(),
                            payload_type: endpoint.payload_type,
                            capacity: endpoint.capacity,
                            triggering: false,
                        },
                    })
                    .collect();
                (callback.clone(), endpoints)
            })
            .collect();
        topology::TopologyMetadata {
            forwarding: self.forwarding_edges.clone(),
            channels,
            planned_endpoints,
        }
    }
    pub fn native_workload_publishers<T: Send + Sync + 'static>(
        &mut self,
        name: &str,
    ) -> Result<Vec<callback::PublisherKey<T>>, BuildError> {
        let indices: Vec<_> = self
            .endpoints
            .iter()
            .filter(|endpoint| {
                endpoint.channel == name
                    && endpoint.is_output()
                    && endpoint.transport == callback::execution_log_schema::TransportId::NATIVE
            })
            .map(|endpoint| endpoint.index)
            .collect();
        let plan = self.native::<T>(name)?;
        Ok(indices
            .into_iter()
            .map(|index| plan.publisher_key(index))
            .collect())
    }
    pub fn native<T: Send + Sync + 'static>(
        &mut self,
        name: &str,
    ) -> Result<&mut ChannelPlan<T>, BuildError> {
        if self.transports.has_foreign_trigger(name) {
            return Err(BuildError(format!(
                "channel '{name}': mixes native and event transports"
            )));
        }
        let entry = self.channels.entry(name.into()).or_insert_with(|| Channel {
            capture: None,
            replay: None,
            origin: self.active_callback.clone(),
            plan: Box::new(ChannelPlan::<T>::new(name)),
            publishers: 0,
            subscribers: 0,
        });
        let existing = entry.plan.payload_type();
        let origin = entry
            .origin
            .as_ref()
            .map(|callback| callback.as_str())
            .unwrap_or("direct declaration");
        let plan = entry.plan.as_any_mut().downcast_mut().ok_or_else(|| {
            BuildError(format!(
                "channel '{name}': incompatible payload type or transport (first declared by '{origin}' as {existing}, requested native {})",
                std::any::type_name::<T>()
            ))
        })?;
        self.transports.insert(
            name.into(),
            transport::ChannelKind::Data,
            callback::TransportId::NATIVE,
        );
        Ok(plan)
    }
    pub fn publisher<T: Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
    ) -> Result<callback::PublisherKey<T>, BuildError> {
        let key = self.native::<T>(name)?.publisher(capacity);
        self.endpoints.push(endpoints::PlannedEndpoint::new::<T>(
            name,
            callback::Direction::Published,
            callback::TransportId::NATIVE,
            key.index(),
            capacity,
        ));
        self.channels.get_mut(name).unwrap().publishers += 1;
        Ok(key)
    }

    /// Declare a native input channel fed by code outside the graph.
    ///
    /// Callbacks consume the channel as an ordinary [`Input`](callback::Input).
    /// The returned key belongs to the external producer; after binding, take
    /// its publisher with [`GraphBindings::foreign_input`]:
    ///
    /// ```
    /// # use callback_graph::GraphPlan;
    /// # let mut plan = GraphPlan::default();
    /// let key = plan.foreign_input::<u64>("wakeups", 8).unwrap();
    /// # let _ = key;
    /// ```
    ///
    /// Live graphs declare the publisher here. Simulation and replay graphs
    /// omit this call and declare their own publisher on the same channel
    /// instead, so one graph never carries two publishers for one foreign
    /// input.
    pub fn foreign_input<T: Send + Sync + 'static>(
        &mut self,
        name: impl Into<ChannelName>,
        capacity: usize,
    ) -> Result<ForeignInputKey<T>, BuildError> {
        let channel = name.into();
        let key = self.native::<T>(channel.as_str())?.publisher(capacity);
        self.channels
            .get_mut(&channel)
            .expect("channel was just declared")
            .publishers += 1;
        Ok(ForeignInputKey {
            channel,
            publisher: key.index(),
            _payload: PhantomData,
        })
    }
    pub fn subscriber<T: Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
        policy: SubscriberPolicy,
    ) -> Result<callback::SubscriberKey<T>, BuildError> {
        let key = self
            .native::<T>(name)?
            .subscriber_with_policy(capacity, policy);
        self.channels.get_mut(name).unwrap().subscribers += 1;
        self.endpoints.push(endpoints::PlannedEndpoint::new::<T>(
            name,
            callback::Direction::Received,
            callback::TransportId::NATIVE,
            key.index(),
            capacity,
        ));
        Ok(key)
    }
    pub fn require(&self, name: &str, publisher: bool) -> Result<(), BuildError> {
        let found = self.channels.get(name).is_some_and(|c| {
            if publisher {
                c.publishers > 0
            } else {
                c.subscribers > 0
            }
        });
        if found {
            Ok(())
        } else {
            Err(BuildError(format!(
                "channel '{name}': no callback {}",
                if publisher { "publisher" } else { "subscriber" }
            )))
        }
    }
    pub fn allocate(mut self) -> Result<GraphStorage, BuildError> {
        self.prepare()?;
        let topology_metadata = self.topology_metadata();
        let mut names = callback::ChannelNameInterner::new();
        let mut channels: BTreeMap<ChannelName, Box<dyn plugin::ChannelStorageExt>> =
            BTreeMap::new();
        for (name, channel) in std::mem::take(&mut self.channels) {
            names.intern(name.as_str());
            channels.insert(name, channel.plan.allocate()?);
        }
        let mut ctx = plugin::AllocateContext { names: &mut names };
        let plugins = self
            .plugins
            .into_iter()
            .map(|plugin| plugin.allocate(&mut ctx))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(GraphStorage {
            pending_callbacks: RefCell::new(Some(std::mem::take(&mut self.pending_callbacks))),
            topology_metadata,
            channels,
            names: Arc::new(names),
            plugins,
        })
    }
    /// Validate and finalize service budgets before any channel allocation.
    pub fn prepare(&mut self) -> Result<(), BuildError> {
        crate::graph::validate_callbacks(
            self.pending_callbacks
                .iter()
                .map(|(name, schedule, _)| (name.as_str(), schedule)),
        )
        .map_err(|error| BuildError(format!("{error:?}")))?;
        self.prepare_forwarding()?;
        let mut plugins = std::mem::take(&mut self.plugins);
        {
            let mut ctx = plugin::PlanContext {
                plugins: &mut plugins,
            };
            for channel in self.channels.values_mut() {
                channel.plan.prepare(&mut ctx)?;
            }
        }
        for plugin in &mut plugins {
            plugin.prepare(self)?;
        }
        self.plugins = plugins;
        for (name, channel) in &self.channels {
            channel
                .plan
                .validate()
                .map_err(|e| BuildError(format!("channel '{name}': {e}")))?;
        }
        Ok(())
    }
}
/// Owns channel storage and the single-use callback definitions. Graphs, endpoints,
/// and retained messages borrow this owner; endpoint bindings can be rebuilt.
///
/// ```compile_fail,E0597
/// use callback_graph::ApplicationBuilder;
/// let graph = {
///     let storage = ApplicationBuilder::new()
///         .plan()
///         .unwrap()
///         .allocate()
///         .unwrap();
///     storage.build().unwrap()
/// };
/// drop(graph);
/// ```
pub struct GraphStorage {
    pending_callbacks: RefCell<Option<Vec<PendingCallback>>>,
    topology_metadata: topology::TopologyMetadata,
    channels: BTreeMap<callback::ChannelName, Box<dyn plugin::ChannelStorageExt>>,
    names: Arc<callback::ChannelNameInterner>,
    plugins: Vec<Box<dyn plugin::PluginStorage>>,
}
impl GraphStorage {
    pub fn bind(&self) -> Result<GraphBindings<'_>, BuildError> {
        Ok(GraphBindings {
            channels: self
                .channels
                .iter()
                .map(|(name, storage)| Ok((name.clone(), storage.bind()?)))
                .collect::<Result<_, BuildError>>()?,
            plugins: self
                .plugins
                .iter()
                .map(|plugin| plugin.bind())
                .collect::<Result<_, BuildError>>()?,
        })
    }
    pub fn build(&self) -> Result<BuiltGraph<'_>, BuildError> {
        Ok(self.bind_and_build()?.0)
    }
    pub fn bind_and_build(&self) -> Result<(BuiltGraph<'_>, GraphBindings<'_>), BuildError> {
        let bindings = self.bind()?;
        let graph = self.build_with(&bindings)?;
        Ok((graph, bindings))
    }
    /// Construct callbacks in registration order, after configuring any replay hooks.
    pub fn build_with<'a>(
        &'a self,
        bindings: &GraphBindings<'a>,
    ) -> Result<BuiltGraph<'a>, BuildError> {
        let pending = self
            .pending_callbacks
            .borrow_mut()
            .take()
            .ok_or_else(|| BuildError("graph has already been built".into()))?;
        let callbacks = pending
            .into_iter()
            .map(|(name, schedule, bind)| {
                let callback =
                    bind(bindings).map_err(|e| BuildError(format!("callback '{name}': {e}")))?;
                Ok(ScheduledCallback::new(
                    std::sync::Arc::new(name),
                    callback,
                    schedule,
                ))
            })
            .collect::<Result<_, BuildError>>()?;
        let mut graph = BuiltGraph::from_callbacks(
            callbacks,
            self.names.clone(),
            self.topology_metadata.clone(),
        );
        bindings.build_plugin_runtimes(&mut graph)?;
        Ok(graph)
    }
}
pub struct GraphBindings<'a> {
    pub(crate) channels: HashMap<ChannelName, Box<dyn plugin::ChannelBindingExt + 'a>>,
    pub(crate) plugins: Vec<Box<dyn plugin::PluginBindings>>,
}
impl<'a> GraphBindings<'a> {
    pub fn native<T: 'static>(&self, name: &str) -> Result<&ChannelBindings<'a, T>, BuildError> {
        let binding = self
            .channels
            .get(name)
            .ok_or_else(|| BuildError(format!("unknown channel '{name}'")))?;
        if binding.payload() != TypeId::of::<T>() {
            return Err(BuildError(format!("channel '{name}': payload mismatch")));
        }
        let pointer = binding
            .pointer()
            .ok_or_else(|| BuildError(format!("channel '{name}': expected native transport")))?;
        // SAFETY: Binding is private and native entries are exclusively constructed
        // from ChannelBindings<'a, T>. The checked TypeId establishes T. The map
        // owns the boxed value, and this reference borrows the map. 'a is preserved
        // from Stored::bind through the map; no reference is extended to 'static.
        Ok(unsafe { &*pointer.cast::<ChannelBindings<'a, T>>() })
    }

    /// Take the publisher declared by [`GraphPlan::foreign_input`].
    pub fn foreign_input<T: 'static>(
        &self,
        key: &ForeignInputKey<T>,
    ) -> Result<callback::ForeignInputPublisher<'a, T>, BuildError> {
        let publisher = self
            .native::<T>(key.channel.as_str())?
            .take_publisher_at(key.publisher)?;
        Ok(callback::ForeignInputPublisher::new(publisher))
    }
    pub fn channel_binding(
        &self,
        name: &str,
    ) -> Result<&(dyn plugin::ChannelBindingExt + 'a), BuildError> {
        self.channels
            .get(name)
            .map(|binding| binding.as_ref())
            .ok_or_else(|| BuildError(format!("unknown channel '{name}'")))
    }
    pub fn plugin_bindings<P: Any>(&self) -> Result<&P, BuildError> {
        self.plugins
            .iter()
            .find_map(|plugin| plugin.as_any().and_then(|any| any.downcast_ref::<P>()))
            .ok_or_else(|| {
                BuildError(format!(
                    "transport plugin '{}' is not bound",
                    std::any::type_name::<P>()
                ))
            })
    }
    pub fn set_output_local(
        &self,
        channel: &str,
        index: usize,
        notifier: bool,
    ) -> Result<(), BuildError> {
        for plugin in &self.plugins {
            if plugin.set_output_local(channel, index, notifier)? {
                return Ok(());
            }
        }
        self.channel_binding(channel)?
            .set_output_local(index, notifier)
    }
    pub fn build_plugin_runtimes(&self, graph: &mut BuiltGraph<'a>) -> Result<(), BuildError> {
        for plugin in &self.plugins {
            plugin.build(self, graph)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_channels_are_validated_before_any_arena_is_allocated() {
        let mut plan = GraphPlan::default();
        // This valid channel would allocate an enormous arena if validation were interleaved.
        plan.native::<u64>("a-large")
            .unwrap()
            .publisher(u32::MAX as usize);
        plan.native::<u64>("z-invalid").unwrap().subscriber(0);
        let error = plan.allocate().err().expect("invalid subscriber capacity");
        assert!(error.to_string().contains("ZeroSubscriberCapacity"));
        assert!(GraphPlan::default().allocate().unwrap().build().is_ok());
    }

    #[test]
    fn repeated_channel_names_share_declarations_and_reject_conflicting_types() {
        let mut plan = GraphPlan::default();
        let publisher = plan.native::<u64>("shared").unwrap().publisher(1);
        let subscriber = plan.native::<u64>("shared").unwrap().subscriber(1);
        assert!(plan.native::<String>("shared").is_err());
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let channel = bindings.native::<u64>("shared").unwrap();
        let mut publisher = channel.take_publisher(&publisher).unwrap();
        let subscriber = channel.take_subscriber(&subscriber).unwrap();
        publisher.publish(42).unwrap();
        publisher.flush(callback::time::FrameworkTime::from_nanos(1));
        subscriber.update();
        assert_eq!(subscriber.input_forwardable().pop().unwrap().message, 42);
    }
}
