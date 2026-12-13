//! Graph planning for owned payloads and storage-borrowing Forwarded source bundles.
//! Storage remains externally owned; only the construction metadata is erased.
use crate::{BuiltGraph, ScheduledCallback, bundle, capture, endpoints, replay, topology};
use callback::{
    Callback, CallbackName, ChannelBindings, ChannelName, ChannelPlan, ChannelStorage,
    SubscriberPolicy,
};
use std::{
    any::{Any, TypeId},
    cell::RefCell,
    collections::BTreeMap,
    marker::PhantomData,
    ops::Range,
    sync::Arc,
};
use topology::Topology;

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

/// Overrides refer to callback argument names, not to default channel names or
/// channel endpoint indices. Resolution precedes all endpoint registration.
#[derive(Debug, Clone, Default)]
pub struct ChannelOverrides {
    channels: BTreeMap<(EndpointDirection, String), ChannelName>,
}
impl ChannelOverrides {
    pub fn input_channel(
        &mut self,
        endpoint: impl Into<String>,
        channel: impl Into<ChannelName>,
    ) -> &mut Self {
        self.channels
            .insert((EndpointDirection::Input, endpoint.into()), channel.into());
        self
    }
    pub fn output_channel(
        &mut self,
        endpoint: impl Into<String>,
        channel: impl Into<ChannelName>,
    ) -> &mut Self {
        self.channels
            .insert((EndpointDirection::Output, endpoint.into()), channel.into());
        self
    }
    pub fn validate(&self, endpoints: &[(&str, EndpointDirection)]) -> Result<(), BuildError> {
        for ((direction, name), channel) in &self.channels {
            let (_, actual) = endpoints
                .iter()
                .find(|(endpoint, _)| *endpoint == name)
                .ok_or_else(|| {
                    BuildError(format!("unknown {} endpoint '{name}'", direction.name()))
                })?;
            if actual != direction {
                return Err(BuildError(format!(
                    "endpoint '{name}' is an {}, not an {}",
                    actual.name(),
                    direction.name()
                )));
            }
            if channel.as_str().is_empty() {
                return Err(BuildError(format!(
                    "endpoint '{name}' has an empty channel override"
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
        let name = self
            .channels
            .get(&(direction, endpoint.to_owned()))
            .cloned()
            .unwrap_or_else(default);
        if name.as_str().is_empty() {
            return Err(BuildError(format!(
                "endpoint '{endpoint}' has an empty channel name"
            )));
        }
        Ok(name)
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

pub(crate) trait Plan {
    fn forwarding_slots(&self) -> Result<usize, BuildError>;
    fn reserve_forwarding(&mut self, _: usize) -> Result<(), BuildError>;
    fn topology(&self) -> topology::ChannelTopology;
    fn validate(&self) -> Result<(), BuildError>;
    fn payload_type(&self) -> &'static str;
    fn any_mut(&mut self) -> &mut dyn Any;
    fn allocate(self: Box<Self>) -> Result<Box<dyn Stored>, BuildError>;
    #[cfg(feature = "iceoryx2")]
    fn is_iox2(&self) -> bool {
        false
    }
    #[cfg(feature = "iceoryx2")]
    fn iox2_requirements(&self) -> Result<Option<callback::iox2::Iox2ChannelConfig>, BuildError> {
        Ok(None)
    }
    #[cfg(feature = "iceoryx2")]
    fn set_iox2_config(&mut self, _: callback::iox2::Iox2ChannelConfig) {}
}
pub(crate) trait Stored {
    fn bind(&self) -> Result<Box<dyn Binding<'_> + '_>, BuildError>;
}
// This private, closed family provides lifetime-preserving type erasure. Any is
// used for payload identity, never for borrowed endpoints or lifetime extension.
pub(crate) trait Binding<'a> {
    fn payload(&self) -> TypeId;
    fn pointer(&self) -> Option<*const ()> {
        None
    }
    #[cfg(feature = "iceoryx2")]
    fn iox2_any(&self) -> Option<&dyn Any> {
        None
    }
    #[cfg(feature = "iceoryx2")]
    fn set_output_delivery(
        &self,
        _index: usize,
        _notifier: bool,
        _delivery: callback::iox2::OutputDelivery,
    ) -> Result<(), BuildError> {
        Err(BuildError("expected IPC output binding".into()))
    }
}
impl<T: Send + Sync + 'static> Plan for ChannelPlan<T> {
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
    fn any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn allocate(self: Box<Self>) -> Result<Box<dyn Stored>, BuildError> {
        Ok(Box::new(ChannelPlan::allocate(*self)?))
    }
}
impl<T: Send + Sync + 'static> Stored for ChannelStorage<T> {
    fn bind(&self) -> Result<Box<dyn Binding<'_> + '_>, BuildError> {
        Ok(Box::new(self.bind()))
    }
}
impl<'a, T: 'static> Binding<'a> for ChannelBindings<'a, T> {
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
    pub(crate) plan: Box<dyn Plan>,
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
    #[cfg(feature = "iceoryx2")]
    pub(crate) events: BTreeMap<ChannelName, crate::iox2::EventChannelPlan>,
    #[cfg(feature = "iceoryx2")]
    pub(crate) runtime: Option<Arc<callback::iox2::Iox2Runtime>>,
    #[cfg(feature = "iceoryx2")]
    pub(crate) ipc_limits: BTreeMap<ChannelName, callback::iox2::Iox2ChannelConfig>,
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
    pub fn topology(&self) -> Topology {
        let mut snapshot = Topology {
            forwarding: self.forwarding_edges.clone(),
            callbacks: self.callbacks_to_endpoints.keys().cloned().collect(),
            channels: self
                .channels
                .values()
                .map(|channel| channel.plan.topology())
                .collect(),
            endpoints: vec![],
        };
        #[cfg(feature = "iceoryx2")]
        for (name, event) in &self.events {
            if !self.channels.contains_key(name) {
                let mut channel = event.plan.topology();
                channel.transport = callback::execution_log_schema::Transport::Iox2Event;
                snapshot.channels.push(channel);
            }
        }
        snapshot.channels.sort_by(|a, b| a.name.cmp(&b.name));
        for (callback, endpoints) in &self.callbacks_to_endpoints {
            let mut ordinals = [0, 0];
            for endpoint in &self.endpoints[endpoints.clone()] {
                let ordinal = ordinals[usize::from(endpoint.is_output())];
                ordinals[usize::from(endpoint.is_output())] += 1;
                snapshot.endpoints.push(topology::EndpointTopology {
                    forwardable: endpoint.forwardable,
                    callback: callback.clone(),
                    name: endpoint.name.clone().unwrap_or_else(|| ordinal.to_string()),
                    ordinal,
                    output: endpoint.is_output(),
                    channel: endpoint.channel.clone(),
                    transport: endpoint.transport,
                    payload_type: endpoint.payload_type,
                    capacity: endpoint.capacity,
                    endpoint_index: endpoint.index,
                });
            }
        }
        snapshot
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
                    && endpoint.transport == callback::execution_log_schema::Transport::Native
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
        #[cfg(feature = "iceoryx2")]
        if self.events.contains_key(name) {
            return Err(BuildError(format!(
                "channel '{name}': mixes native and IPC transports"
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
        entry.plan.any_mut().downcast_mut().ok_or_else(|| {
            BuildError(format!(
                "channel '{name}': incompatible payload type or transport (first declared by '{origin}' as {existing}, requested native {})",
                std::any::type_name::<T>()
            ))
        })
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
            callback::Transport::Native,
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
            callback::Transport::Native,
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
        let topology = self.topology();
        let mut names = callback::ChannelNameInterner::new();
        let mut channels: BTreeMap<ChannelName, Box<dyn Stored>> = BTreeMap::new();
        for (name, channel) in self.channels {
            names.intern(&name);
            channels.insert(name, channel.plan.allocate()?);
        }
        #[cfg(feature = "iceoryx2")]
        let events = self
            .events
            .into_iter()
            .map(|(name, event)| {
                names.intern(&name);
                Ok((name, Box::new(event.plan).allocate()?))
            })
            .collect::<Result<_, BuildError>>()?;
        Ok(GraphStorage {
            pending_callbacks: RefCell::new(Some(self.pending_callbacks)),
            topology,
            channels,
            names: Arc::new(names),
            #[cfg(feature = "iceoryx2")]
            events,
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
        #[cfg(feature = "iceoryx2")]
        for (name, config) in self.ipc_service_limits()? {
            if let Some(channel) = self.channels.get_mut(name.as_str()) {
                channel.plan.set_iox2_config(config.clone());
            }
            if let Some(event) = self.events.get_mut(name.as_str()) {
                event.plan.set_config(config);
                event.plan.validate()?;
            }
        }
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
///     let storage = ApplicationBuilder::new().allocate().unwrap();
///     storage.build().unwrap()
/// };
/// drop(graph);
/// ```
pub struct GraphStorage {
    pending_callbacks: RefCell<Option<Vec<PendingCallback>>>,
    topology: Topology,
    channels: BTreeMap<callback::ChannelName, Box<dyn Stored>>,
    names: Arc<callback::ChannelNameInterner>,
    #[cfg(feature = "iceoryx2")]
    events: BTreeMap<ChannelName, Box<dyn Stored>>,
}
impl GraphStorage {
    pub fn topology(&self) -> &Topology {
        &self.topology
    }
    pub fn bind(&self) -> Result<GraphBindings<'_>, BuildError> {
        Ok(GraphBindings {
            channels: self
                .channels
                .iter()
                .map(|(name, storage)| Ok((name.clone(), storage.bind()?)))
                .collect::<Result<_, BuildError>>()?,
            #[cfg(feature = "iceoryx2")]
            iox2_events: self
                .events
                .iter()
                .map(|(name, storage)| Ok((name.clone(), storage.bind()?)))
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
                Ok(ScheduledCallback {
                    name,
                    schedule,
                    callback,
                })
            })
            .collect::<Result<_, BuildError>>()?;
        let graph = BuiltGraph::from_callbacks(callbacks, self.names.clone());
        #[cfg(feature = "iceoryx2")]
        let graph = {
            let mut sources = Vec::new();
            for name in self.events.keys() {
                let mirror = callback::iox2::event_mirror_channel(name.as_str());
                if bindings.channels.contains_key(&mirror) {
                    sources.push(bindings.events(name.as_str())?.take_source(name.clone())?);
                }
            }
            graph.with_sources(sources)
        };
        Ok(graph)
    }
}
pub struct GraphBindings<'a> {
    pub(crate) channels: BTreeMap<ChannelName, Box<dyn Binding<'a> + 'a>>,
    #[cfg(feature = "iceoryx2")]
    pub(crate) iox2_events: BTreeMap<ChannelName, Box<dyn Binding<'a> + 'a>>,
}
impl<'a> GraphBindings<'a> {
    /// Select delivery for one IPC output before its endpoint is taken by a callback.
    #[cfg(feature = "iceoryx2")]
    pub fn set_ipc_output_delivery(
        &self,
        channel: &str,
        index: usize,
        notifier: bool,
        delivery: callback::iox2::OutputDelivery,
    ) -> Result<(), BuildError> {
        let binding = if notifier {
            self.iox2_events
                .get(channel)
                .or_else(|| self.channels.get(channel))
        } else {
            self.channels.get(channel)
        }
        .ok_or_else(|| BuildError(format!("unknown channel '{channel}'")))?;
        binding.set_output_delivery(index, notifier, delivery)
    }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "iceoryx2")]
    #[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
    fn native_and_ipc_channels_cannot_claim_the_same_name() {
        let mut plan = GraphPlan::default();
        plan.native::<u64>("shared").unwrap();
        assert!(plan.iox2::<u64>("shared").is_err());
    }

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
