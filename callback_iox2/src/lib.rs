//! iceoryx2 transport plugin for callbacks, graphs, executors, and testing.
pub mod capture;
mod channel;
mod events;
pub mod exact_replay;
mod execution_log;
mod impls;
mod live;
mod logging_plugin;
pub mod plan;
mod publisher;
mod replay;
mod resource;
mod runtime;
pub mod simulation;
mod subscriber;
mod testing_plugin;
mod types;
mod wire;

pub use capture::{CaptureProbe, Iox2CapturePlanExt, IpcCapture, MaybeCapture, observe_ipc};
pub use channel::*;
pub use events::*;
pub use exact_replay::Iox2OutputCaptureExt;
pub use execution_log::Iox2ExecutionLogOptionsExt;
pub use logging_plugin::{Iox2FlushTriggerExt, Iox2LoggingCaptureExt};
pub use plan::{Iox2GraphBindingsExt, Iox2GraphPlanExt, Iox2Plugin};
pub use publisher::*;
pub use replay::{DecodeProbe, Iox2ReplayPlanExt, Iox2ReplaySourceExt, MaybeDecode};
pub use runtime::*;
pub use simulation::Iox2SimulationExt;
pub use subscriber::*;
pub use testing_plugin::{
    DEFAULT_IPC_TEST_SUBSCRIBER_CAPACITY, Iox2BuilderState, Iox2TestNotifier, Iox2TestPublisher,
    Iox2TestSubscriber, Iox2TestingBuilderExt, Iox2TestingExecutorExt, TestNotifier,
};
pub use types::{Iox2ChannelConfig, OutputDelivery};

use callback::execution_log_schema::TransportId;
pub use iceoryx2::prelude::EventId;

pub const IOX2_DATA: TransportId = TransportId::from_static("Iox2Data");
pub const IOX2_EVENT: TransportId = TransportId::from_static("Iox2Event");
pub(crate) static IOX2_TRANSPORTS: [TransportId; 2] = [IOX2_DATA, IOX2_EVENT];
pub(crate) const IOX2_SIMULATION_KEY: &str = "iox2";
