//! iceoryx2 graph plugin, runtime resource, capture/replay, and logging integration.
pub mod capture;
mod execution_log;
mod live;
mod logging_plugin;
pub mod plan;
pub mod replay;
mod resource;
mod shutdown;

pub use capture::{CaptureProbe, Iox2CapturePlanExt, IpcCapture, MaybeCapture, observe_ipc};
pub use execution_log::Iox2ExecutionLogOptionsExt;
pub use logging_plugin::{Iox2FlushTriggerExt, Iox2LoggingCaptureExt};
pub use plan::{Iox2GraphBindingsExt, Iox2GraphPlanExt, Iox2Plugin};
pub use replay::{DecodeProbe, Iox2ReplayPlanExt, Iox2ReplaySourceExt, MaybeDecode};
pub use resource::Iox2RuntimeResource;

pub const IOX2_SIMULATION_KEY: &str = "iox2";
