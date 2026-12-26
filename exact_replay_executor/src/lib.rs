//! Deterministic recorded-execution replay over externally owned graph storage.
//! Plan isolated hydration publishers before allocation, install per-endpoint captures
//! before binding callbacks, and step recorded input snapshots in timestamp order.
mod channel_plan;
mod layout;
mod output_capture;
mod plan;
pub use channel_plan::{
    BundleReplayInputPlan, ReplayBindings, ReplayInputPlan, SourceCache, SourceCachePlan,
};
pub use output_capture::OutputCapture;
pub use plan::{ExactReplayPlan, ExplicitReplayEndpoint, GraphSourceCachePlan};
mod replay;
mod replay_log;
pub mod report;
pub use replay::{
    DivergencePolicy, ExactReplayConfig, ExactReplayExecutor, ExactReplayStepError, ReplayStep,
    StopSignal,
};
pub use replay_log::ReplayLog;
pub use report::{ChannelStats, ReplayDetail, ReplayDetailKind, ReplayReport};
