use crate::once::OnceLock;
use alloc::sync::Arc;

/// A lifetime-independent scheduling notification. Implementations must not own
/// borrowed callbacks or arena storage and must support concurrent publications.
pub trait Wake: Send + Sync {
    /// Notify scheduler that something has happened
    fn wake(&self);

    /// Reconsider a previously requested invocation without creating a new one.
    fn readiness_changed(&self);

    /// Request execution only when every required input is ready.
    fn trigger_if_ready(&self) {
        self.wake();
    }

    /// Record that a required input slot has data available.
    fn required_input_arrived(&self, _slot: usize, trigger: bool) {
        if trigger {
            self.wake();
        } else {
            self.readiness_changed();
        }
    }

    /// Clear trigger-style required slots before preparing their next snapshot.
    fn required_inputs_prepared(&self, _slot_mask: usize) {}

    /// Clear a required input slot after the callback prepared or discarded it.
    fn required_input_cleared(&self, _slot: usize) {}
}

/// Number of low bits reserved for scheduler state in a shared readiness word.
pub const SCHEDULER_STATE_BITS: u32 = 3;
/// Maximum required inputs a callback can gate through one shared readiness word.
pub const MAX_REQUIRED_INPUTS: usize = usize::BITS as usize - SCHEDULER_STATE_BITS as usize;

pub(crate) enum InputWake {
    Plain(WakeHandle),
    Required { wake: WakeHandle, slot: usize },
}

struct GatedWake {
    inner: WakeHandle,
}

impl Wake for GatedWake {
    fn wake(&self) {
        self.inner.trigger_if_ready();
    }

    fn readiness_changed(&self) {
        self.inner.readiness_changed();
    }
}

pub(crate) fn gated_wake(inner: WakeHandle) -> WakeHandle {
    alloc::sync::Arc::new(GatedWake { inner })
}

pub type WakeHandle = Arc<dyn Wake>;
// Installed once by an executor before workers start. See `crate::once` for
// why this uses a local publish-once cell instead of `std::sync::OnceLock`.
pub(crate) type WakeRegistration = Arc<OnceLock<InputWake>>;
