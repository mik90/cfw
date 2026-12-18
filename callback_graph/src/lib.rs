//! Callback registration, graph construction, and capture/replay planning.
mod application;
pub mod bundle;
pub mod capture;
pub mod endpoints;
pub mod execution_log;
pub mod graph;
pub mod plan;
pub mod plugin;
pub mod pool;
pub mod replay;
pub mod topology;
mod transport;

pub use application::ApplicationBuilder;
pub use callback::ChannelName;
pub use graph::{
    BuiltGraph, CallbackSchedule, FactoryError, GraphBuildError, GraphBuilder, GraphMetadata,
    GraphParts, ScheduledCallback, TimingError,
};
pub use plan::{
    BuildError, CallbackBinding, CallbackDefinition, CallbackRegistration, ChannelOverrides,
    EndpointDirection, EndpointMultiplicity, ForeignInputKey, GraphBindings, GraphPlan,
    GraphStorage,
};
pub use pool::{PoolIndex, ThreadPoolConfig, ThreadPoolConfigList};
pub use topology::Topology;
pub use transport::ChannelKind;
