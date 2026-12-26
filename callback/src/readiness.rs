//! Callback-owned readiness state for native required inputs.
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

/// Maximum required inputs one callback can track in a single readiness word.
pub const MAX_REQUIRED_INPUTS: usize = usize::BITS as usize;

/// Shared readiness bits for a callback's native required inputs.
#[doc(hidden)]
pub struct CallbackReadiness {
    ready: AtomicUsize,
    required_mask: usize,
    trigger_mask: usize,
}

impl CallbackReadiness {
    pub(crate) fn new(required: usize, trigger_mask: usize) -> Arc<Self> {
        assert!(
            required <= MAX_REQUIRED_INPUTS,
            "Graph build should prevent us from going beyond max required inputs"
        );
        let required_mask = if required == 0 {
            0
        } else if required == MAX_REQUIRED_INPUTS {
            usize::MAX
        } else {
            (1usize << required) - 1
        };
        Arc::new(Self {
            ready: AtomicUsize::new(0),
            required_mask,
            trigger_mask,
        })
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire) & self.required_mask == self.required_mask
    }

    /// Set a slot and report whether this completed readiness for the first time.
    pub(crate) fn arrived(&self, slot: usize) -> bool {
        let bit = 1usize << slot;
        let previous = self.ready.fetch_or(bit, Ordering::AcqRel);
        let was_ready = previous & self.required_mask == self.required_mask;
        let is_ready = (previous | bit) & self.required_mask == self.required_mask;
        is_ready && !was_ready
    }

    /// Clear trigger-style slots before preparing their next snapshot.
    pub(crate) fn prepared(&self) {
        if self.trigger_mask != 0 {
            self.ready.fetch_and(!self.trigger_mask, Ordering::AcqRel);
        }
    }

    pub(crate) fn set(&self, slot: usize) {
        self.ready.fetch_or(1usize << slot, Ordering::AcqRel);
    }

    pub(crate) fn clear(&self, slot: usize) {
        self.ready.fetch_and(!(1usize << slot), Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_transitions_once_when_every_slot_is_present() {
        let status = CallbackReadiness::new(2, 0b11);
        assert!(!status.arrived(0));
        assert!(!status.is_ready());
        assert!(status.arrived(1));
        assert!(!status.arrived(1));
        assert!(status.is_ready());
        status.prepared();
        assert!(!status.is_ready());
        status.set(0);
        assert!(!status.is_ready());
        status.set(1);
        assert!(status.is_ready());
        status.clear(0);
        assert!(!status.is_ready());
    }
}
