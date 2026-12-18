use crate::time::FrameworkTime;
use crate::wake::WakeHandle;
use core::time::Duration;

pub trait ExecutorStopSignal: Send + Sync {
    fn request_stop(&self);
}

/// Stop signal for executors that cannot be stopped from a callback, and tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopStopSignal;

impl ExecutorStopSignal for NoopStopSignal {
    fn request_stop(&self) {}
}

/// Waiting side of an executor's stop signal. Foreign input sources use it to
/// observe shutdown and to register a wakeup for their blocking primitive.
pub trait ExecutorStopToken: Send + Sync {
    fn is_stopped(&self) -> bool;
    /// Register a wakeup invoked when shutdown is requested. Registering after
    /// shutdown wakes immediately.
    fn on_stop(&self, wake: WakeHandle);
    /// Block until shutdown is requested.
    fn wait(&self);
    /// Block up to `timeout`; returns true when shutdown was requested.
    fn wait_timeout(&self, timeout: Duration) -> bool;
}

pub trait TimeSource: Send + Sync {
    fn now(&self) -> FrameworkTime;
}
