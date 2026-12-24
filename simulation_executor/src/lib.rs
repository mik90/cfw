//! Borrowed discrete-event simulation. Each step prepares a runnable batch,
//! executes it with bounded parallelism, and commits outputs in scheduling order.
//! Modeled durations occupy virtual pool slots; output timestamps are invocation
//! times. Ready work runs before advancing to the next future event.
//!
//! Every callback must explicitly configure its modeled execution duration, using
//! `CallbackSchedule::with_execution_duration` or a duration callback. Construction
//! rejects missing durations; explicitly selected zero durations are supported.
//!
//! Real worker batches are scoped to individual steps. A single real worker runs
//! inline, independently of how many virtual threads the simulation models.
pub mod callback_execution;
#[cfg(feature = "log_simulation")]
pub mod log_simulation;
pub mod snapshot;
pub mod state;
pub use callback::time::FrameworkTime;
use callback_graph::{ThreadPoolConfig, ThreadPoolConfigList};
#[cfg(feature = "log_simulation")]
pub use log_simulation::{
    CompletionReason, EofPolicy, LogSimulation, LogSimulationCompletion, LogSimulationOptions,
};
pub use snapshot::{SimulationCallbackSnapshot, SimulationCallbackState, SimulationSnapshot};
pub use state::{SimulationState, StepError, StepResult};

/// Simulated pool sizes are independent of the real workers executing a batch.
#[derive(Clone, Debug)]
pub struct SimulationConfig {
    pub start_time: FrameworkTime,
    pub virtual_pool_threads: ThreadPoolConfigList,
    pub node_executor_thread_count: std::num::NonZeroUsize,
    /// Poll real IPC event listeners at step boundaries. Disable this when
    /// scheduled injections are the authoritative source of simulation events.
    pub poll_external_events: bool,
}

impl Default for SimulationConfig {
    fn default() -> Self {
        Self {
            start_time: FrameworkTime::from_nanos(0),
            virtual_pool_threads: ThreadPoolConfigList::from(ThreadPoolConfig::new(
                std::num::NonZeroUsize::MIN,
            )),
            node_executor_thread_count: std::num::NonZeroUsize::MIN,
            poll_external_events: true,
        }
    }
}
