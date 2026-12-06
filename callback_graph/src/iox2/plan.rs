//! iceoryx2 channel planning, storage, and endpoint bindings.
use crate::{
    BuildError, GraphBindings, GraphPlan, endpoints,
    plan::{Binding, Channel, Plan, Stored},
    topology,
};
use callback::{ChannelName, iox2::*};
use iceoryx2::prelude::ZeroCopySend;
use std::{
    any::{Any, TypeId},
    collections::{BTreeMap, btree_map::Entry},
    fmt::Debug,
    sync::Arc,
};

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
    fn is_iox2(&self) -> bool {
        true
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
        self.ipc_limits.insert(channel.into(), limits);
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
        for (name, (plan, _)) in &self.events {
            let events = plan.required_config()?;
            match requirements.entry(name.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(events);
                }
                Entry::Occupied(mut entry) => {
                    entry.get_mut().merge_event_requirements(&events)?;
                }
            }
        }
        for name in self.ipc_limits.keys() {
            if !requirements.contains_key(name) {
                return Err(BuildError(format!(
                    "IPC limits configured for unknown/non-IPC channel '{name}'"
                )));
            }
        }

        let mut resolved = BTreeMap::new();
        for (name, required) in requirements {
            let limits = match self.ipc_limits.get(&name) {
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
        plan.runtime = Some(runtime);
        plan
    }
    fn runtime(&mut self) -> Result<Arc<Iox2Runtime>, BuildError> {
        if self.runtime.is_none() {
            self.runtime = Some(Iox2Runtime::new()?);
        }
        Ok(self.runtime.as_ref().unwrap().clone())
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
        channel.plan.any_mut().downcast_mut().ok_or_else(|| {
            BuildError(format!(
                "channel '{name}': incompatible payload type or transport (first declared by '{origin}' as {existing}, requested IPC {})", std::any::type_name::<T>()
            ))
        })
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
    fn event_plan(&mut self, name: &str) -> Result<&mut (Iox2ChannelPlan<()>, usize), BuildError> {
        if self.channels.get(name).is_some_and(|c| !c.plan.is_iox2()) {
            return Err(BuildError(format!(
                "channel '{name}': mixes native and IPC transports"
            )));
        }
        let runtime = self.runtime()?;
        Ok(self
            .events
            .entry(name.into())
            .or_insert_with(|| (Iox2ChannelPlan::new(name, &runtime), 0)))
    }
    pub fn event(&mut self, name: &str, capacity: usize) -> Result<Iox2EventKey, BuildError> {
        let entry = self.event_plan(name)?;
        entry.1 += 1;
        let key = entry.0.events(capacity);
        self.endpoints.push(endpoints::PlannedEndpoint::new::<()>(
            name,
            callback::Direction::Received,
            callback::Transport::Iox2Event,
            key.index(),
            capacity,
        ));
        Ok(key)
    }
    pub fn notifier(&mut self, name: &str) -> Result<Iox2NotifierKey, BuildError> {
        let key = self.event_plan(name)?.0.notifier();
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
        if self.events.get(name).is_some_and(|(_, count)| *count > 0) {
            Ok(())
        } else {
            Err(BuildError(format!(
                "channel '{name}': no callback event subscriber"
            )))
        }
    }
}
impl GraphBindings<'_> {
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
    pub fn events(&self, name: &str) -> Result<&Iox2Bindings<()>, BuildError> {
        self.events
            .get(name)
            .and_then(|b| b.iox2_any())
            .and_then(|a| a.downcast_ref())
            .ok_or_else(|| BuildError(format!("channel '{name}': no event bindings")))
    }
}
