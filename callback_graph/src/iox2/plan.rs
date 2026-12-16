//! iceoryx2 channel planning, storage, and endpoint bindings.
use crate::{
    BuildError, BuiltGraph, GraphBindings, GraphPlan, endpoints,
    plan::{Binding, Channel, Plan, Stored},
    topology,
    transport::{ChannelKind, ChannelTransport},
};
use callback::{ChannelName, iox2::*};
use iceoryx2::prelude::ZeroCopySend;
use std::{
    any::{Any, TypeId},
    collections::{BTreeMap, btree_map::Entry},
    fmt::Debug,
    sync::Arc,
};

#[derive(Default)]
pub(crate) struct PlanState {
    pub(crate) events: BTreeMap<ChannelName, EventChannelPlan>,
    pub(crate) runtime: Option<Arc<Iox2Runtime>>,
    pub(crate) ipc_limits: BTreeMap<ChannelName, Iox2ChannelConfig>,
}

impl PlanState {
    pub(crate) fn allocate(
        self,
        names: &mut callback::ChannelNameInterner,
    ) -> Result<StorageState, BuildError> {
        let events = self
            .events
            .into_iter()
            .map(|(name, event)| {
                names.intern(&name);
                Ok((name, Box::new(event.plan).allocate()?))
            })
            .collect::<Result<_, BuildError>>()?;
        Ok(StorageState { events })
    }
}

pub(crate) struct StorageState {
    pub(crate) events: BTreeMap<ChannelName, Box<dyn Stored>>,
}

impl StorageState {
    pub(crate) fn bind(&self) -> Result<BindingsState<'_>, BuildError> {
        let events = self
            .events
            .iter()
            .map(|(name, storage)| Ok((name.clone(), storage.bind()?)))
            .collect::<Result<_, BuildError>>()?;
        Ok(BindingsState { events })
    }
}

pub(crate) struct BindingsState<'a> {
    pub(crate) events: BTreeMap<ChannelName, Box<dyn Binding<'a> + 'a>>,
}

impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Plan for Iox2ChannelPlan<T> {
    fn forwarding_slots(&self) -> Result<usize, BuildError> {
        Err(BuildError(
            "Iox2ChannelPlan cannot support forwarding, this is only supported on native transports".into(),
        ))
    }
    fn reserve_forwarding(&mut self, _: usize) -> Result<(), BuildError> {
        Err(BuildError(
            "Iox2ChannelPlan cannot support forwarding, this is only supported on native transports".into(),
        ))
    }
    fn topology(&self) -> topology::ChannelTopology {
        self.topology()
    }
    fn validate(&self) -> Result<(), BuildError> {
        Iox2ChannelPlan::validate(self).map_err(Into::into)
    }
    fn payload_type(&self) -> &'static str {
        std::any::type_name::<T>()
    }
    fn iox2_requirements(&self) -> Result<Option<Iox2ChannelConfig>, BuildError> {
        Ok(Some(self.required_config()?))
    }
    fn set_iox2_config(&mut self, config: Iox2ChannelConfig) {
        self.set_config(config);
    }
    fn any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn allocate(self: Box<Self>) -> Result<Box<dyn Stored>, BuildError> {
        Ok(Box::new(Iox2ChannelPlan::allocate(*self)?))
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Stored for Iox2ChannelStorage<T> {
    fn bind(&self) -> Result<Box<dyn Binding<'_> + '_>, BuildError> {
        Ok(Box::new(self.bind()?))
    }
}
impl<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> Binding<'a> for Iox2Bindings<T> {
    fn set_output_delivery(
        &self,
        index: usize,
        notifier: bool,
        delivery: OutputDelivery,
    ) -> Result<(), BuildError> {
        Iox2Bindings::set_output_delivery(self, index, notifier, delivery).map_err(Into::into)
    }
    fn payload(&self) -> TypeId {
        TypeId::of::<T>()
    }
    fn iox2_any(&self) -> Option<&dyn Any> {
        Some(self)
    }
}
impl GraphPlan {
    pub fn ipc_workload_publishers<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
    ) -> Result<Vec<Iox2PublisherKey<T>>, BuildError> {
        let indices: Vec<_> = self
            .endpoints
            .iter()
            .filter(|endpoint| {
                endpoint.channel == name
                    && endpoint.is_output()
                    && endpoint.transport == callback::execution_log_schema::Transport::Iox2Data
            })
            .map(|endpoint| endpoint.index)
            .collect();
        let plan = self.iox2::<T>(name)?;
        Ok(indices
            .into_iter()
            .map(|index| plan.publisher_key(index))
            .collect())
    }
    /// Explicit limits are hard bounds; automatic limits otherwise grow from
    /// the defaults to cover every callback, capture and fixture endpoint.
    pub fn set_ipc_service_limits(
        &mut self,
        channel: impl Into<ChannelName>,
        limits: Iox2ChannelConfig,
    ) {
        self.iox2.ipc_limits.insert(channel.into(), limits);
    }
    pub fn ipc_service_limits(
        &self,
    ) -> Result<BTreeMap<ChannelName, Iox2ChannelConfig>, BuildError> {
        let mut requirements = BTreeMap::new();
        for (name, channel) in &self.channels {
            if let Some(config) = channel.plan.iox2_requirements()? {
                requirements.insert(name.clone(), config);
            }
        }
        for (name, event) in &self.iox2.events {
            let events = event.plan.required_config()?;
            match requirements.entry(name.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(events);
                }
                Entry::Occupied(mut entry) => {
                    entry.get_mut().merge_event_requirements(&events)?;
                }
            }
        }
        for name in self.iox2.ipc_limits.keys() {
            if !requirements.contains_key(name) {
                return Err(BuildError(format!(
                    "IPC limits configured for unknown/non-IPC channel '{name}'"
                )));
            }
        }

        let mut resolved = BTreeMap::new();
        for (name, required) in requirements {
            let limits = match self.iox2.ipc_limits.get(&name) {
                Some(explicit) => explicit.clone(),
                None => {
                    let mut limits = Iox2ChannelConfig::default();
                    limits.grow_to_cover(&required);
                    limits
                }
            };

            let problems = limits.errors_against(&required)?;
            if !problems.is_empty() {
                return Err(BuildError(format!(
                    "IPC service '{name}': {}",
                    problems.join(", ")
                )));
            }
            resolved.insert(name, limits);
        }
        Ok(resolved)
    }
    pub fn with_iox2_runtime(runtime: Arc<Iox2Runtime>) -> Self {
        let mut plan = Self::default();
        plan.iox2.runtime = Some(runtime);
        plan
    }
    fn runtime(&mut self) -> Result<Arc<Iox2Runtime>, BuildError> {
        if self.iox2.runtime.is_none() {
            self.iox2.runtime = Some(Iox2Runtime::new()?);
        }
        Ok(self.iox2.runtime.as_ref().unwrap().clone())
    }
    pub fn iox2<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
    ) -> Result<&mut Iox2ChannelPlan<T>, BuildError> {
        let runtime = self.runtime()?;
        let channel = self.channels.entry(name.into()).or_insert_with(|| Channel {
            capture: None,
            replay: None,
            origin: self.active_callback.clone(),
            plan: Box::new(Iox2ChannelPlan::<T>::new(name, &runtime)),
            publishers: 0,
            subscribers: 0,
        });
        let existing = channel.plan.payload_type();
        let origin = channel
            .origin
            .as_ref()
            .map(|callback| callback.as_str())
            .unwrap_or("direct declaration");
        let plan = channel.plan.any_mut().downcast_mut().ok_or_else(|| {
            BuildError(format!(
                "channel '{name}': incompatible payload type or transport (first declared by '{origin}' as {existing}, requested IPC {})", std::any::type_name::<T>()
            ))
        })?;
        self.transports
            .insert(name.into(), ChannelKind::Data, ChannelTransport::Iox2PubSub);
        Ok(plan)
    }
    pub fn ipc_publisher<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
    ) -> Result<Iox2PublisherKey<T>, BuildError> {
        let key = self.iox2::<T>(name)?.publisher(capacity);
        self.endpoints.push(endpoints::PlannedEndpoint::new::<T>(
            name,
            callback::Direction::Published,
            callback::Transport::Iox2Data,
            key.index(),
            capacity,
        ));
        self.channels.get_mut(name).unwrap().publishers += 1;
        Ok(key)
    }
    pub fn ipc_subscriber<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
    ) -> Result<Iox2SubscriberKey<T>, BuildError> {
        self.ipc_subscriber_with_keep(name, capacity, true)
    }
    pub fn ipc_subscriber_with_keep<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
        keep_across_runs: bool,
    ) -> Result<Iox2SubscriberKey<T>, BuildError> {
        let key = self
            .iox2::<T>(name)?
            .subscriber_with_keep(capacity, keep_across_runs);
        self.endpoints.push(endpoints::PlannedEndpoint::new::<T>(
            name,
            callback::Direction::Received,
            callback::Transport::Iox2Data,
            key.index(),
            capacity,
        ));
        self.channels.get_mut(name).unwrap().subscribers += 1;
        Ok(key)
    }
    fn event_plan(&mut self, name: &str) -> Result<&mut EventChannelPlan, BuildError> {
        if self.transports.is_native(name) {
            return Err(BuildError(format!(
                "channel '{name}': mixes native and IPC transports"
            )));
        }
        let runtime = self.runtime()?;
        self.transports
            .insert(name.into(), ChannelKind::Event, ChannelTransport::Iox2Event);
        Ok(self
            .iox2
            .events
            .entry(name.into())
            .or_insert_with(|| EventChannelPlan::new(name, &runtime)))
    }

    /// Declare one callback event input.
    ///
    /// The event service gets a single listener per channel. Callbacks consume the
    /// notifications through a native mirror channel named by
    /// [`callback::iox2::event_mirror_channel`], which lets logging, replay and
    /// simulation treat them like any other native message.
    pub fn event(&mut self, name: &str, capacity: usize) -> Result<Iox2EventKey, BuildError> {
        let entry = self.event_plan(name)?;
        if !entry.listener {
            entry.plan.listener();
            entry.listener = true;
        }
        entry.endpoints += 1;

        let mirror_name = callback::iox2::event_mirror_channel(name);
        let declare_bridge = self
            .channels
            .get(mirror_name.as_str())
            .is_none_or(|channel| channel.publishers == 0);
        if declare_bridge {
            self.native::<callback::iox2::EventRecord>(mirror_name.as_str())?
                .publisher(capacity);
            self.channels
                .get_mut(mirror_name.as_str())
                .expect("mirror channel was just declared")
                .publishers += 1;
            crate::capture::CaptureProbe::<callback::iox2::EventRecord>::default()
                .register_native(self, mirror_name.as_str())?;
            crate::replay::DecodeProbe::<callback::iox2::EventRecord>::default()
                .register_native(self, mirror_name.as_str())?;
        }

        let subscriber = self
            .native::<callback::iox2::EventRecord>(mirror_name.as_str())?
            .subscriber_with_policy(
                capacity,
                callback::SubscriberPolicy {
                    trigger: true,
                    keep_across_runs: false,
                },
            );
        self.channels
            .get_mut(mirror_name.as_str())
            .expect("mirror channel was just declared")
            .subscribers += 1;
        self.endpoints.push(
            endpoints::PlannedEndpoint::new::<callback::iox2::EventRecord>(
                mirror_name.as_str(),
                callback::Direction::Received,
                callback::Transport::Native,
                subscriber.index(),
                capacity,
            ),
        );
        Ok(Iox2EventKey::new(name.into(), subscriber))
    }

    pub fn notifier(&mut self, name: &str) -> Result<Iox2NotifierKey, BuildError> {
        self.notifier_with_id(name, 0)
    }

    pub fn notifier_with_id(
        &mut self,
        name: &str,
        event_id: usize,
    ) -> Result<Iox2NotifierKey, BuildError> {
        let entry = self.event_plan(name)?;
        let key = entry.plan.notifier_with_id(event_id);
        self.endpoints.push(endpoints::PlannedEndpoint::new::<()>(
            name,
            callback::Direction::Published,
            callback::Transport::Iox2Event,
            key.index(),
            1,
        ));
        Ok(key)
    }

    pub fn require_event(&self, name: &str) -> Result<(), BuildError> {
        if self
            .iox2
            .events
            .get(name)
            .is_some_and(|event| event.endpoints > 0)
        {
            Ok(())
        } else {
            Err(BuildError(format!(
                "channel '{name}': no callback event subscriber"
            )))
        }
    }
}

/// Planning state for one iceoryx2 event service.
pub(crate) struct EventChannelPlan {
    pub(crate) plan: Iox2ChannelPlan<()>,
    /// Number of callback event inputs, used by `require_event`.
    pub(crate) endpoints: usize,
    /// Whether the single service listener has been declared.
    pub(crate) listener: bool,
}

impl EventChannelPlan {
    fn new(name: &str, runtime: &Arc<Iox2Runtime>) -> Self {
        Self {
            plan: Iox2ChannelPlan::new(name, runtime),
            endpoints: 0,
            listener: false,
        }
    }
}
impl<'a> GraphBindings<'a> {
    pub fn ipc<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &self,
        name: &str,
    ) -> Result<&Iox2Bindings<T>, BuildError> {
        self.channels
            .get(name)
            .and_then(|b| b.iox2_any())
            .and_then(|a| a.downcast_ref())
            .ok_or_else(|| BuildError(format!("channel '{name}': IPC type/transport mismatch")))
    }
    /// Take the listener and mirror publisher for every event channel that has
    /// callbacks consuming its notifications.
    pub fn take_event_sources(&self) -> Result<Vec<Iox2EventSource<'a>>, BuildError> {
        let mut sources = Vec::new();
        for name in self.iox2.events.keys() {
            let mirror = callback::iox2::event_mirror_channel(name.as_str());
            if self.channels.contains_key(&mirror) {
                sources.push(self.events(name.as_str())?.take_source(name.clone())?);
            }
        }
        Ok(sources)
    }

    /// Select delivery for one IPC output before its endpoint is taken by a callback.
    pub fn set_ipc_output_delivery(
        &self,
        channel: &str,
        index: usize,
        notifier: bool,
        delivery: callback::iox2::OutputDelivery,
    ) -> Result<(), BuildError> {
        let binding = if notifier {
            self.iox2
                .events
                .get(channel)
                .or_else(|| self.channels.get(channel))
        } else {
            self.channels.get(channel)
        }
        .ok_or_else(|| BuildError(format!("unknown channel '{channel}'")))?;
        binding.set_output_delivery(index, notifier, delivery)
    }

    pub fn events(&self, name: &str) -> Result<Iox2EventBindings<'_, 'a>, BuildError> {
        let service = self
            .iox2
            .events
            .get(name)
            .and_then(|b| b.iox2_any())
            .and_then(|a| a.downcast_ref::<Iox2Bindings<()>>())
            .ok_or_else(|| BuildError(format!("channel '{name}': no event bindings")))?;
        let mirror_name = callback::iox2::event_mirror_channel(name);
        let mirror = if self.channels.contains_key(&mirror_name) {
            Some(self.native::<callback::iox2::EventRecord>(mirror_name.as_str())?)
        } else {
            None
        };
        Ok(Iox2EventBindings::new(service, mirror))
    }
}

impl GraphPlan {
    pub fn ipc_input_key<T: Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<Iox2SubscriberKey<T>, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, false)?;
        if endpoint.transport != callback::Transport::Iox2Data {
            return Err(BuildError("expected IPC data input".into()));
        }
        Ok(self
            .iox2::<T>(&endpoint.channel)?
            .subscriber_key(endpoint.index))
    }

    pub fn ipc_output_key<T: Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<Iox2PublisherKey<T>, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, true)?;
        if endpoint.transport != callback::Transport::Iox2Data {
            return Err(BuildError("expected IPC data output".into()));
        }
        Ok(self
            .iox2::<T>(&endpoint.channel)?
            .publisher_key(endpoint.index))
    }

    pub(crate) fn prepare_iox2(&mut self) -> Result<(), BuildError> {
        let limits = self.ipc_service_limits()?;
        for (name, config) in limits {
            if let Some(channel) = self.channels.get_mut(name.as_str()) {
                channel.plan.set_iox2_config(config.clone());
            }
            if let Some(event) = self.iox2.events.get_mut(name.as_str()) {
                event.plan.set_config(config);
                event.plan.validate()?;
            }
        }
        Ok(())
    }
}

impl<'graph_storage> BuiltGraph<'graph_storage> {
    /// Attach event listeners and mirror sinks to a graph built without storage.
    pub fn with_sources(
        mut self,
        sources: Vec<callback::iox2::Iox2EventSource<'graph_storage>>,
    ) -> Self {
        self.sources = sources;
        self
    }
}

pub(crate) fn attach_event_sources<'a>(
    bindings: &GraphBindings<'a>,
    graph: BuiltGraph<'a>,
) -> Result<BuiltGraph<'a>, BuildError> {
    let mut sources = Vec::new();
    for name in bindings.iox2.events.keys() {
        let mirror = callback::iox2::event_mirror_channel(name.as_str());
        if bindings.channels.contains_key(&mirror) {
            sources.push(bindings.events(name.as_str())?.take_source(name.clone())?);
        }
    }
    Ok(graph.with_sources(sources))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
    fn native_and_ipc_channels_cannot_claim_the_same_name() {
        let mut plan = GraphPlan::default();
        plan.native::<u64>("shared").unwrap();
        assert!(plan.iox2::<u64>("shared").is_err());
    }
}
