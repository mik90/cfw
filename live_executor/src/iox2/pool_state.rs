//! iceoryx2 readiness polling and external-stop scheduling.
use crate::pool_state::Scheduler;
use callback::wake::WakeHandle;
use std::sync::atomic::Ordering;

impl Scheduler {
    #[cfg(feature = "iceoryx2")]
    pub fn request_poll(&self) -> usize {
        let ticket = self.poll_requested.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(wake) = self.external_stop.get() {
            wake.wake();
        } else {
            self.poll_completed.fetch_max(ticket, Ordering::Release);
        }
        ticket
    }
    #[cfg(feature = "iceoryx2")]
    pub fn poll_request(&self) -> usize {
        self.poll_requested.load(Ordering::Acquire)
    }
    #[cfg(feature = "iceoryx2")]
    pub fn acknowledge_poll(&self, ticket: usize) {
        self.poll_completed.fetch_max(ticket, Ordering::Release);
    }
    #[cfg(feature = "iceoryx2")]
    pub fn polled(&self, ticket: usize) -> bool {
        self.poll_completed.load(Ordering::Acquire) >= ticket
    }

    #[cfg(feature = "iceoryx2")]
    pub fn set_external_stop(&self, wake: WakeHandle) {
        assert!(self.external_stop.set(wake).is_ok());
        if self.is_stopped() {
            self.external_stop.get().unwrap().wake();
        }
    }
}
