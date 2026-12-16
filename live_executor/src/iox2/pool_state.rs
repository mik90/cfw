//! iceoryx2 readiness polling and external-stop scheduling.
use crate::pool_state::Scheduler;
use callback::wake::WakeHandle;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
pub(crate) struct SchedulerState {
    pub(crate) poll_requested: AtomicUsize,
    pub(crate) poll_completed: AtomicUsize,
}

impl Scheduler {
    pub fn request_poll(&self) -> usize {
        let ticket = self.iox2.poll_requested.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(wake) = self.external_stop.get() {
            wake.wake();
        } else {
            self.iox2
                .poll_completed
                .fetch_max(ticket, Ordering::Release);
        }
        ticket
    }

    pub fn poll_request(&self) -> usize {
        self.iox2.poll_requested.load(Ordering::Acquire)
    }

    pub fn acknowledge_poll(&self, ticket: usize) {
        self.iox2
            .poll_completed
            .fetch_max(ticket, Ordering::Release);
    }

    pub fn polled(&self, ticket: usize) -> bool {
        self.iox2.poll_completed.load(Ordering::Acquire) >= ticket
    }

    /// Install the wake used to interrupt the shared readiness waitset.
    /// Can be set at most once.
    pub fn set_external_stop(&self, wake: WakeHandle) {
        assert!(self.external_stop.set(wake).is_ok());
        if self.is_stopped() {
            self.external_stop.get().unwrap().wake();
        }
    }
}
