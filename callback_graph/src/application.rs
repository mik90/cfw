//! Declaration-driven construction with externally owned channel storage.
use callback::CallbackName;

use crate::{
    BuildError, CallbackDefinition, CallbackRegistration, CallbackSchedule, GraphPlan, GraphStorage,
};

/// Collect callbacks whose channel annotations provide the default wiring.
#[derive(Default)]
pub struct ApplicationBuilder {
    callbacks: Vec<CallbackRegistration>,
}

impl ApplicationBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Configure per-instance wiring through the returned registration.
    pub fn add_callback(
        &mut self,
        name: impl Into<CallbackName>,
        callback: impl CallbackDefinition + 'static,
        schedule: CallbackSchedule,
    ) -> &mut CallbackRegistration {
        self.callbacks
            .push(CallbackRegistration::new(name, callback, schedule));
        self.callbacks.last_mut().unwrap()
    }

    pub fn plan(self) -> Result<GraphPlan, BuildError> {
        self.plan_with(GraphPlan::default())
    }

    /// Use a preconfigured plan, for example to supply IPC service limits.
    pub fn plan_with(self, mut channels: GraphPlan) -> Result<GraphPlan, BuildError> {
        for callback in self.callbacks {
            callback.register(&mut channels)?;
        }
        Ok(channels)
    }

    pub fn allocate(self) -> Result<GraphStorage, BuildError> {
        self.plan()?.allocate()
    }
}
