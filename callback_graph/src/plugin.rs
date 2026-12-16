//! Public extension points for transport plugins.

use crate::{BuildError, BuiltGraph, GraphBindings, GraphPlan};
use callback::{execution_log_schema::TransportId, time::FrameworkTime};
use std::{any::Any, sync::Arc};

/// A transport plugin participating in graph planning and lifecycle.
pub trait GraphPlugin: Any + 'static {
    fn transport_ids(&self) -> &'static [TransportId] {
        &[]
    }

    fn topology(&self, _plan: &GraphPlan) -> Vec<callback::channel::ChannelTopology> {
        Vec::new()
    }

    fn prepare(&mut self, _plan: &mut GraphPlan) -> Result<(), BuildError> {
        Ok(())
    }

    fn allocate(
        self: Box<Self>,
        ctx: &mut AllocateContext<'_>,
    ) -> Result<Box<dyn PluginStorage>, BuildError>;

    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

pub type ChannelRequirement = (callback::ChannelName, Box<dyn Any>);

pub struct AllocateContext<'a> {
    pub(crate) names: &'a mut callback::ChannelNameInterner,
}
impl AllocateContext<'_> {
    pub fn intern(&mut self, name: &str) {
        self.names.intern(name);
    }
}

pub struct PlanContext<'a> {
    pub(crate) plugins: &'a mut Vec<Box<dyn GraphPlugin>>,
}
impl PlanContext<'_> {
    pub fn plugin_mut<P: GraphPlugin>(&mut self) -> Option<&mut P> {
        self.plugins
            .iter_mut()
            .find_map(|plugin| plugin.as_any_mut().downcast_mut::<P>())
    }
    pub fn require_plugin_mut<P: GraphPlugin>(&mut self) -> Result<&mut P, BuildError> {
        self.plugin_mut::<P>().ok_or_else(|| {
            BuildError(format!(
                "required transport plugin '{}' is not installed",
                std::any::type_name::<P>()
            ))
        })
    }
}

/// Plugin-owned storage after allocation.
pub trait PluginStorage {
    fn bind(&self) -> Result<Box<dyn PluginBindings>, BuildError>;
}

/// Plugin-owned bindings available while callbacks are bound and built.
pub trait PluginBindings {
    fn build<'a>(
        &self,
        bindings: &GraphBindings<'a>,
        graph: &mut BuiltGraph<'a>,
    ) -> Result<(), BuildError>;
    fn as_any(&self) -> Option<&dyn Any> {
        None
    }
    fn set_output_local(
        &self,
        _channel: &str,
        _index: usize,
        _notifier: bool,
    ) -> Result<bool, BuildError> {
        Ok(false)
    }
}

/// One channel plan implementation supplied by a transport plugin.
pub trait ChannelPlanExt: Any {
    fn forwarding_slots(&self) -> Result<usize, BuildError> {
        Err(BuildError(
            "this transport cannot support forwarding".into(),
        ))
    }
    fn reserve_forwarding(&mut self, _capacity: usize) -> Result<(), BuildError> {
        Err(BuildError(
            "this transport cannot support forwarding".into(),
        ))
    }
    fn topology(&self) -> callback::channel::ChannelTopology;
    fn validate(&self) -> Result<(), BuildError>;
    fn payload_type(&self) -> &'static str;
    fn requirements(&self) -> Result<Option<Box<dyn Any>>, BuildError> {
        Ok(None)
    }
    fn prepare(&mut self, _ctx: &mut PlanContext<'_>) -> Result<(), BuildError> {
        Ok(())
    }
    fn apply_prepared(&mut self, _prepared: &dyn Any) -> Result<(), BuildError> {
        Ok(())
    }
    fn allocate(self: Box<Self>) -> Result<Box<dyn ChannelStorageExt>, BuildError>;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// One allocated plugin channel.
pub trait ChannelStorageExt {
    fn bind(&self) -> Result<Box<dyn ChannelBindingExt + '_>, BuildError>;
}

/// One bound plugin channel.
pub trait ChannelBindingExt {
    fn payload(&self) -> std::any::TypeId;
    fn pointer(&self) -> Option<*const ()> {
        None
    }
    fn as_any(&self) -> Option<&dyn Any> {
        None
    }
    fn configure(&self, _config: &dyn Any) -> Result<(), BuildError> {
        Err(BuildError(
            "unsupported channel binding configuration".into(),
        ))
    }
    fn set_output_local(&self, _index: usize, _notifier: bool) -> Result<(), BuildError> {
        Ok(())
    }
}

/// Runtime resources handed from the graph to an executor.
pub trait RuntimeResource: Send {
    fn start_live<'scope>(
        self: Box<Self>,
        host: &mut dyn LiveRuntimeHost<'scope>,
    ) -> Result<(), String>
    where
        Self: 'scope;

    fn simulation(&mut self) -> Option<&mut dyn SimulationExtension> {
        None
    }
}

/// Scheduling operations exposed to live runtime plugins.
pub trait LiveScheduler: Send + Sync {
    fn is_stopped(&self) -> bool;
    fn request_poll(&self) -> usize;
    fn poll_request(&self) -> usize;
    fn acknowledge_poll(&self, ticket: usize);
    fn polled(&self, ticket: usize) -> bool;
    fn set_external_wake(&self, wake: callback::wake::WakeHandle);
}

/// Live executor context for spawning scoped plugin threads.
pub trait LiveRuntimeHost<'scope> {
    fn spawn(
        &mut self,
        name: &str,
        run: Box<dyn FnOnce() -> Result<(), String> + Send + 'scope>,
    ) -> Result<(), String>;
    fn scheduler(&self) -> Arc<dyn LiveScheduler>;
    fn clock(&self) -> Arc<dyn callback::executor::TimeSource + Send + Sync + 'scope>;
}

/// Simulation extension exposed by a runtime resource.
pub trait SimulationExtension: Send {
    fn key(&self) -> &'static str;
    fn inject_due(&mut self, _now: FrameworkTime) -> Result<(), String> {
        Ok(())
    }
    fn poll_external(&mut self, _now: FrameworkTime) -> Result<(), String> {
        Ok(())
    }
    /// Type-erased mutable pointer used by the owning plugin to recover its state.
    fn as_mut_ptr(&mut self) -> *mut ();
}
