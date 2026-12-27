//! iceoryx2 graph planning plugin and extension traits.
use crate::channel::{
    Iox2Bindings, Iox2ChannelPlan, Iox2ChannelStorage, Iox2EventBindings, Iox2EventKey,
    Iox2NotifierKey, Iox2PublisherKey, Iox2SubscriberKey,
};
use crate::events::{EventRecord, event_mirror_channel};
use crate::runtime::Iox2Runtime;
use crate::types::Iox2ChannelConfig;
use crate::types::OutputDelivery;
use crate::{IOX2_DATA, IOX2_EVENT, IOX2_TRANSPORTS};
use callback::execution_log_schema::TransportId;
use callback::{ChannelName, SubscriberPolicy};
use callback_graph::endpoints::PlannedEndpoint;
use callback_graph::plugin::{AllocateContext, GraphPlugin, PluginBindings, PluginStorage};
use callback_graph::{BuildError, BuiltGraph, ChannelKind, GraphBindings, GraphPlan};
use iceoryx2::prelude::ZeroCopySend;
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;

#[derive(Default)]
pub struct Iox2Plugin {
    runtime: Option<Arc<Iox2Runtime>>,
    ipc_limits: BTreeMap<ChannelName, Iox2ChannelConfig>,
    events: BTreeMap<ChannelName, EventChannelPlan>,
}

impl Iox2Plugin {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_runtime(runtime: Arc<Iox2Runtime>) -> Self {
        Self {
            runtime: Some(runtime),
            ..Self::default()
        }
    }

    fn runtime(&mut self) -> Result<Arc<Iox2Runtime>, BuildError> {
        if self.runtime.is_none() {
            self.runtime = Some(Iox2Runtime::new()?);
        }
        Ok(self.runtime.as_ref().unwrap().clone())
    }
}

pub(crate) struct EventChannelPlan {
    pub(crate) plan: Iox2ChannelPlan<()>,
    pub(crate) endpoints: usize,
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

fn resolve_limits(
    plan: &GraphPlan,
    plugin: &Iox2Plugin,
) -> Result<BTreeMap<ChannelName, Iox2ChannelConfig>, BuildError> {
    let mut requirements = BTreeMap::new();
    for (name, requirement) in plan.channel_requirements()? {
        let config = requirement
            .downcast::<Iox2ChannelConfig>()
            .map_err(|_| BuildError("unexpected channel requirement type".into()))?;
        requirements.insert(name, *config);
    }
    for (name, event) in &plugin.events {
        let events = event.plan.required_config()?;
        match requirements.entry(name.clone()) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(events);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                entry.get_mut().merge_event_requirements(&events)?;
            }
        }
    }
    for name in plugin.ipc_limits.keys() {
        if !requirements.contains_key(name) {
            return Err(BuildError(format!(
                "IPC limits configured for unknown/non-IPC channel '{name}'"
            )));
        }
    }
    let mut resolved = BTreeMap::new();
    for (name, required) in requirements {
        let limits = match plugin.ipc_limits.get(&name) {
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

impl GraphPlugin for Iox2Plugin {
    fn transport_ids(&self) -> &'static [TransportId] {
        &IOX2_TRANSPORTS
    }

    fn topology(&self, _plan: &GraphPlan) -> Vec<callback::channel::ChannelTopology> {
        self.events
            .values()
            .map(|event| {
                let mut channel = event.plan.topology();
                channel.transport = IOX2_EVENT.clone();
                channel
            })
            .collect()
    }

    fn prepare(&mut self, plan: &mut GraphPlan) -> Result<(), BuildError> {
        let limits = resolve_limits(plan, self)?;
        for (name, event) in &mut self.events {
            if let Some(config) = limits.get(name) {
                event.plan.set_config(config.clone());
                event.plan.validate()?;
            }
        }
        plan.apply_prepared_to_channels(&limits)?;
        Ok(())
    }

    fn allocate(
        self: Box<Self>,
        ctx: &mut AllocateContext<'_>,
    ) -> Result<Box<dyn PluginStorage>, BuildError> {
        let mut events = BTreeMap::new();
        for (name, event) in self.events {
            ctx.intern(name.as_str());
            events.insert(name, event.plan.allocate()?);
        }
        Ok(Box::new(Iox2PluginStorage { events }))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

struct Iox2PluginStorage {
    events: BTreeMap<ChannelName, Iox2ChannelStorage<()>>,
}
impl PluginStorage for Iox2PluginStorage {
    fn bind(&self) -> Result<Box<dyn PluginBindings>, BuildError> {
        let runtime = self.events.values().next().map(|storage| storage.runtime());
        let events = self
            .events
            .iter()
            .map(|(name, storage)| Ok((name.clone(), storage.bind()?)))
            .collect::<Result<BTreeMap<_, _>, callback::StorageError>>()?;
        Ok(Box::new(Iox2BindingsState { events, runtime }))
    }
}

pub(crate) struct Iox2BindingsState {
    events: BTreeMap<ChannelName, Iox2Bindings<()>>,
    runtime: Option<Arc<Iox2Runtime>>,
}

impl Iox2BindingsState {
    fn runtime(&self) -> Result<Arc<Iox2Runtime>, BuildError> {
        self.runtime
            .clone()
            .ok_or_else(|| BuildError("event bindings have no runtime".into()))
    }
}

impl PluginBindings for Iox2BindingsState {
    fn build<'a>(
        &self,
        bindings: &GraphBindings<'a>,
        graph: &mut BuiltGraph<'a>,
    ) -> Result<(), BuildError> {
        let mut sources = Vec::new();
        for name in self.events.keys() {
            let mirror = event_mirror_channel(name.as_str());
            if bindings.native::<EventRecord>(mirror.as_str()).is_err() {
                continue;
            }
            let mirror_binding = bindings.native::<EventRecord>(mirror.as_str())?;
            let service = self.events.get(name).unwrap();
            let event_bindings =
                Iox2EventBindings::new(service, Some(mirror_binding), self.runtime()?);
            sources.push(event_bindings.take_source(name.clone())?);
        }
        if !sources.is_empty() {
            graph.push_runtime(Box::new(crate::resource::Iox2RuntimeResource::new(sources)));
        }
        Ok(())
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn set_output_local(
        &self,
        channel: &str,
        index: usize,
        notifier: bool,
    ) -> Result<bool, BuildError> {
        if !notifier {
            return Ok(false);
        }
        let Some(service) = self.events.get(channel) else {
            return Ok(false);
        };
        service
            .set_output_delivery(index, true, OutputDelivery::Local)
            .map_err(BuildError::from)?;
        Ok(true)
    }
}

pub trait Iox2GraphPlanExt: Sized {
    fn with_iox2_runtime(runtime: Arc<Iox2Runtime>) -> Self;
    fn iox2<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
    ) -> Result<&mut Iox2ChannelPlan<T>, BuildError>;
    fn ipc_workload_publishers<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
    ) -> Result<Vec<Iox2PublisherKey<T>>, BuildError>;
    fn set_ipc_service_limits(
        &mut self,
        channel: impl Into<ChannelName>,
        limits: Iox2ChannelConfig,
    );
    fn ipc_service_limits(&self) -> Result<BTreeMap<ChannelName, Iox2ChannelConfig>, BuildError>;
    fn ipc_publisher<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
    ) -> Result<Iox2PublisherKey<T>, BuildError>;
    fn ipc_subscriber<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
    ) -> Result<Iox2SubscriberKey<T>, BuildError>;
    fn ipc_subscriber_with_keep<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
        keep_across_runs: bool,
    ) -> Result<Iox2SubscriberKey<T>, BuildError>;
    fn event(&mut self, name: &str, capacity: usize) -> Result<Iox2EventKey, BuildError>;
    fn notifier(&mut self, name: &str) -> Result<Iox2NotifierKey, BuildError>;
    fn notifier_with_id(
        &mut self,
        name: &str,
        event_id: usize,
    ) -> Result<Iox2NotifierKey, BuildError>;
    fn require_event(&self, name: &str) -> Result<(), BuildError>;
    fn ipc_input_key<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<Iox2SubscriberKey<T>, BuildError>;
    fn ipc_output_key<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<Iox2PublisherKey<T>, BuildError>;
}

fn ensure_plugin(plan: &mut GraphPlan) {
    if !plan.has_plugin::<Iox2Plugin>() {
        plan.install_plugin(Iox2Plugin::default());
    }
}

impl Iox2GraphPlanExt for GraphPlan {
    fn with_iox2_runtime(runtime: Arc<Iox2Runtime>) -> Self {
        let mut plan = Self::default();
        plan.install_plugin(Iox2Plugin::with_runtime(runtime));
        plan
    }

    fn iox2<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
    ) -> Result<&mut Iox2ChannelPlan<T>, BuildError> {
        ensure_plugin(self);
        let runtime = self.plugin_mut::<Iox2Plugin>().unwrap().runtime()?;
        self.channel_plan_or_insert::<Iox2ChannelPlan<T>>(name, || {
            Iox2ChannelPlan::<T>::new(name, &runtime)
        })?;
        self.set_transport(&name.into(), ChannelKind::Data, IOX2_DATA.clone());
        self.channel_plan_mut::<Iox2ChannelPlan<T>>(name)
    }

    fn ipc_workload_publishers<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
    ) -> Result<Vec<Iox2PublisherKey<T>>, BuildError> {
        let indices: Vec<_> = self
            .endpoints()
            .iter()
            .filter(|endpoint| {
                endpoint.channel == name && endpoint.is_output() && endpoint.transport == IOX2_DATA
            })
            .map(|endpoint| endpoint.index)
            .collect();
        let plan = self.iox2::<T>(name)?;
        Ok(indices
            .into_iter()
            .map(|index| plan.publisher_key(index))
            .collect())
    }

    fn set_ipc_service_limits(
        &mut self,
        channel: impl Into<ChannelName>,
        limits: Iox2ChannelConfig,
    ) {
        ensure_plugin(self);
        self.plugin_mut::<Iox2Plugin>()
            .unwrap()
            .ipc_limits
            .insert(channel.into(), limits);
    }

    fn ipc_service_limits(&self) -> Result<BTreeMap<ChannelName, Iox2ChannelConfig>, BuildError> {
        let plugin = self
            .plugin::<Iox2Plugin>()
            .ok_or_else(|| BuildError("iox2 plugin is not installed".into()))?;
        resolve_limits(self, plugin)
    }

    fn ipc_publisher<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
    ) -> Result<Iox2PublisherKey<T>, BuildError> {
        let key = self.iox2::<T>(name)?.publisher(capacity);
        self.push_endpoint(PlannedEndpoint::new::<T>(
            name,
            callback::Direction::Published,
            IOX2_DATA.clone(),
            key.index(),
            capacity,
        ));
        self.note_publisher(name);
        Ok(key)
    }

    fn ipc_subscriber<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
    ) -> Result<Iox2SubscriberKey<T>, BuildError> {
        self.ipc_subscriber_with_keep(name, capacity, true)
    }

    fn ipc_subscriber_with_keep<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        name: &str,
        capacity: usize,
        keep_across_runs: bool,
    ) -> Result<Iox2SubscriberKey<T>, BuildError> {
        let key = self
            .iox2::<T>(name)?
            .subscriber_with_keep(capacity, keep_across_runs);
        self.push_endpoint(PlannedEndpoint::new::<T>(
            name,
            callback::Direction::Received,
            IOX2_DATA.clone(),
            key.index(),
            capacity,
        ));
        self.note_subscriber(name);
        Ok(key)
    }

    fn event(&mut self, name: &str, capacity: usize) -> Result<Iox2EventKey, BuildError> {
        ensure_plugin(self);
        let runtime = self.plugin_mut::<Iox2Plugin>().unwrap().runtime()?;
        if self.is_native_channel(name) {
            return Err(BuildError(format!(
                "channel '{name}': mixes native and IPC transports"
            )));
        }
        self.set_transport(
            &name.into(),
            ChannelKind::ForeignTrigger,
            IOX2_EVENT.clone(),
        );
        let entry = self
            .plugin_mut::<Iox2Plugin>()
            .unwrap()
            .events
            .entry(name.into())
            .or_insert_with(|| EventChannelPlan::new(name, &runtime));
        if !entry.listener {
            entry.plan.listener();
            entry.listener = true;
        }
        entry.endpoints += 1;

        let mirror_name = event_mirror_channel(name);
        let declare_bridge = self.channel_publishers(mirror_name.as_str()) == 0;
        if declare_bridge {
            self.native::<EventRecord>(mirror_name.as_str())?
                .publisher(capacity);
            self.note_publisher(mirror_name.as_str());
            callback_graph::capture::CaptureProbe::<EventRecord>::default()
                .register_native(self, mirror_name.as_str())?;
            callback_graph::replay::DecodeProbe::<EventRecord>::default()
                .register_native(self, mirror_name.as_str())?;
        }
        let subscriber = self
            .native::<EventRecord>(mirror_name.as_str())?
            .subscriber_with_policy(
                capacity,
                SubscriberPolicy {
                    trigger: true,
                    keep_across_runs: false,
                },
            );
        self.note_subscriber(mirror_name.as_str());
        self.push_endpoint(PlannedEndpoint::new::<EventRecord>(
            mirror_name.as_str(),
            callback::Direction::Received,
            callback::TransportId::NATIVE,
            subscriber.index(),
            capacity,
        ));
        Ok(Iox2EventKey::new(name.into(), subscriber))
    }

    fn notifier(&mut self, name: &str) -> Result<Iox2NotifierKey, BuildError> {
        self.notifier_with_id(name, 0)
    }

    fn notifier_with_id(
        &mut self,
        name: &str,
        event_id: usize,
    ) -> Result<Iox2NotifierKey, BuildError> {
        ensure_plugin(self);
        let runtime = self.plugin_mut::<Iox2Plugin>().unwrap().runtime()?;
        if self.is_native_channel(name) {
            return Err(BuildError(format!(
                "channel '{name}': mixes native and IPC transports"
            )));
        }
        self.set_transport(
            &name.into(),
            ChannelKind::ForeignTrigger,
            IOX2_EVENT.clone(),
        );
        let entry = self
            .plugin_mut::<Iox2Plugin>()
            .unwrap()
            .events
            .entry(name.into())
            .or_insert_with(|| EventChannelPlan::new(name, &runtime));
        let key = entry.plan.notifier_with_id(event_id);
        self.push_endpoint(
            PlannedEndpoint::new::<()>(
                name,
                callback::Direction::Published,
                IOX2_EVENT.clone(),
                key.index(),
                1,
            )
            .with_kind(callback::TransportKind::ForeignTrigger),
        );
        Ok(key)
    }

    fn require_event(&self, name: &str) -> Result<(), BuildError> {
        let plugin = self
            .plugin::<Iox2Plugin>()
            .ok_or_else(|| BuildError("iox2 plugin is not installed".into()))?;
        if plugin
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

    fn ipc_input_key<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<Iox2SubscriberKey<T>, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, false)?;
        if endpoint.transport != IOX2_DATA {
            return Err(BuildError("expected IPC data input".into()));
        }
        Ok(self
            .iox2::<T>(&endpoint.channel)?
            .subscriber_key(endpoint.index))
    }

    fn ipc_output_key<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<Iox2PublisherKey<T>, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, true)?;
        if endpoint.transport != IOX2_DATA {
            return Err(BuildError("expected IPC data output".into()));
        }
        Ok(self
            .iox2::<T>(&endpoint.channel)?
            .publisher_key(endpoint.index))
    }
}

pub trait Iox2GraphBindingsExt<'a>: Sized {
    fn ipc<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &self,
        name: &str,
    ) -> Result<&Iox2Bindings<T>, BuildError>;
    fn events(&self, name: &str) -> Result<Iox2EventBindings<'_, 'a>, BuildError>;
    fn set_ipc_output_delivery(
        &self,
        channel: &str,
        index: usize,
        notifier: bool,
        delivery: OutputDelivery,
    ) -> Result<(), BuildError>;
}

impl<'a> Iox2GraphBindingsExt<'a> for GraphBindings<'a> {
    fn ipc<T: Debug + ZeroCopySend + Send + Sync + 'static>(
        &self,
        name: &str,
    ) -> Result<&Iox2Bindings<T>, BuildError> {
        self.channel_binding(name)?
            .as_any()
            .and_then(|any| any.downcast_ref::<Iox2Bindings<T>>())
            .ok_or_else(|| BuildError(format!("channel '{name}': IPC type/transport mismatch")))
    }

    fn events(&self, name: &str) -> Result<Iox2EventBindings<'_, 'a>, BuildError> {
        let state = self.plugin_bindings::<Iox2BindingsState>()?;
        let service = state
            .events
            .get(name)
            .ok_or_else(|| BuildError(format!("channel '{name}': no event bindings")))?;
        let mirror_name = event_mirror_channel(name);
        let mirror = self.native::<EventRecord>(mirror_name.as_str()).ok();
        Ok(Iox2EventBindings::new(service, mirror, state.runtime()?))
    }

    fn set_ipc_output_delivery(
        &self,
        channel: &str,
        index: usize,
        notifier: bool,
        delivery: OutputDelivery,
    ) -> Result<(), BuildError> {
        if notifier {
            let state = self.plugin_bindings::<Iox2BindingsState>()?;
            let service = state
                .events
                .get(channel)
                .ok_or_else(|| BuildError(format!("unknown event channel '{channel}'")))?;
            service
                .set_output_delivery(index, true, delivery)
                .map_err(Into::into)
        } else {
            let config = crate::channel::Iox2DeliveryConfig {
                index,
                notifier: false,
                delivery,
            };
            self.channel_binding(channel)?.configure(&config)
        }
    }
}

pub use crate::capture::Iox2CapturePlanExt;
pub use crate::replay::Iox2ReplayPlanExt;
