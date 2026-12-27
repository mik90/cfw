//! Shared iceoryx2 node ownership and transport error conversion.
use callback::StorageError;
use iceoryx2::{
    node::Node,
    port::{listener::Listener, notifier::Notifier},
    prelude::*,
    service::ipc_threadsafe,
};
use std::sync::Arc;

/// Owns the graph's transport node. Bound endpoints and readiness sources retain it.
pub struct Iox2Runtime {
    pub(super) node: Node<ipc_threadsafe::Service>,
}
impl Iox2Runtime {
    pub fn new() -> Result<Arc<Self>, StorageError> {
        Self::with_config(Config::global_config())
    }
    pub fn with_config(config: &Config) -> Result<Arc<Self>, StorageError> {
        Ok(Arc::new(Self {
            node: NodeBuilder::new()
                .config(config)
                .signal_handling_mode(SignalHandlingMode::Disabled)
                .create::<ipc_threadsafe::Service>()
                .map_err(transport)?,
        }))
    }
    /// Create a waitset builder using this runtime's node.
    pub fn waitset_builder(&self) -> WaitSetBuilder<ipc_threadsafe::Service> {
        self.node.waitset_builder()
    }
    /// Create the listener and notifier pair for an event service.
    pub fn create_event_ports(
        &self,
        name: &ServiceName,
    ) -> Result<
        (
            Listener<ipc_threadsafe::Service>,
            Notifier<ipc_threadsafe::Service>,
        ),
        StorageError,
    > {
        let service = self
            .node
            .service_builder(name)
            .event()
            .event_id_max_value(0)
            .open_or_create()
            .map_err(transport)?;
        let listener = service.listener_builder().create().map_err(transport)?;
        let notifier = service.notifier_builder().create().map_err(transport)?;
        Ok((listener, notifier))
    }
}
pub(super) fn transport(error: impl core::fmt::Display) -> StorageError {
    StorageError::Transport(error.to_string())
}
