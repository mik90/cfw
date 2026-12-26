use crate::once::OnceLock;
use crate::readiness::CallbackReadiness;
use alloc::sync::Arc;

/// A lifetime-independent scheduling notification. Implementations must not own
/// borrowed callbacks or arena storage and must support concurrent publications.
pub trait Wake: Send + Sync {
    /// Notify scheduler that something has happened
    fn wake(&self);

    /// Reconsider a previously requested invocation without creating a new one.
    fn readiness_changed(&self);
}

pub(crate) enum InputWake {
    Plain(WakeHandle),
    Required {
        wake: WakeHandle,
        tracker: Arc<CallbackReadiness>,
        slot: usize,
    },
}

struct GatedWake {
    inner: WakeHandle,
    tracker: Arc<CallbackReadiness>,
}

impl Wake for GatedWake {
    fn wake(&self) {
        if self.tracker.is_ready() {
            self.inner.wake();
        }
    }

    fn readiness_changed(&self) {
        if self.tracker.is_ready() {
            self.inner.readiness_changed();
        }
    }
}

pub(crate) fn gated_wake(inner: WakeHandle, tracker: Arc<CallbackReadiness>) -> WakeHandle {
    alloc::sync::Arc::new(GatedWake { inner, tracker })
}

pub type WakeHandle = Arc<dyn Wake>;
// Installed once by an executor before workers start. See `crate::once` for
// why this uses a local publish-once cell instead of `std::sync::OnceLock`.
pub(crate) type WakeRegistration = Arc<OnceLock<InputWake>>;
