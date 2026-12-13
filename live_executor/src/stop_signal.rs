use crate::pool_state::Scheduler;
use callback::wake::WakeHandle;
use crossbeam::channel::Receiver;
use std::sync::Arc;
use std::time::Duration;

/// Stop and drain controls shared with the running executor.
#[derive(Clone)]
pub struct StopSignal {
    scheduler: Arc<Scheduler>,
}

impl StopSignal {
    pub(crate) fn new(scheduler: Arc<Scheduler>) -> Self {
        Self { scheduler }
    }

    /// Stop generating timer work after dispatching currently due timers, then
    /// wait for queued/running work and pending IPC readiness to drain. Gated
    /// callbacks awaiting absent inputs are idle. Future external input is outside
    /// this boundary; the caller should stop its producers first.
    pub fn drain(&self, now: callback::time::FrameworkTime, timeout: std::time::Duration) -> bool {
        self.scheduler.quiesce_timers(now);
        let started = std::time::Instant::now();
        loop {
            if self.is_stopped() || started.elapsed() >= timeout {
                return false;
            }
            let generation = self.scheduler.completion_epoch();
            if self.scheduler.is_idle() {
                #[cfg(feature = "iceoryx2")]
                {
                    let ticket = self.scheduler.request_poll();
                    while !self.scheduler.polled(ticket) {
                        if self.is_stopped() || started.elapsed() >= timeout {
                            return false;
                        }
                        let _ = self
                            .scheduler
                            .stop_rx
                            .recv_timeout(std::time::Duration::from_millis(1));
                    }
                }
                if self.scheduler.is_idle() && generation == self.scheduler.completion_epoch() {
                    return true;
                }
            }
            let _ = self
                .scheduler
                .stop_rx
                .recv_timeout(std::time::Duration::from_millis(1));
        }
    }

    pub fn request_stop(&self) {
        self.scheduler.request_stop();
    }

    /// Register a wakeup invoked when shutdown is requested. Foreign input
    /// sources that block on a file descriptor can use this to unblock without
    /// polling. Registering after shutdown wakes immediately.
    pub fn on_stop(&self, wake: WakeHandle) {
        self.scheduler.on_stop(wake);
    }

    pub fn is_stopped(&self) -> bool {
        self.scheduler.is_stopped()
    }

    /// True when no callback is queued or running.
    pub fn is_idle(&self) -> bool {
        self.scheduler.is_idle()
    }

    /// Block until shutdown is requested, including a worker failure.
    pub fn wait(&self) {
        let _ = self.scheduler.stop_rx.recv();
    }

    /// Disconnection signals shutdown to every receiver. A main-thread signal
    /// loop can select on this alongside its OS-signal/event receiver.
    pub fn receiver(&self) -> Receiver<()> {
        self.scheduler.stop_rx.clone()
    }
}

impl callback::executor::ExecutorStopSignal for StopSignal {
    fn request_stop(&self) {
        StopSignal::request_stop(self);
    }
}

impl callback::executor::ExecutorStopToken for StopSignal {
    fn is_stopped(&self) -> bool {
        StopSignal::is_stopped(self)
    }

    fn on_stop(&self, wake: WakeHandle) {
        StopSignal::on_stop(self, wake);
    }

    fn wait(&self) {
        StopSignal::wait(self);
    }

    fn wait_timeout(&self, timeout: Duration) -> bool {
        let _ = self.scheduler.stop_rx.recv_timeout(timeout);
        self.is_stopped()
    }
}
