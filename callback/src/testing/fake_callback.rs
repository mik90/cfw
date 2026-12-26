//! Test doubles for callbacks.

use crate::execution_log_schema::LoggedMessage;
use crate::publisher::Publisher;
use crate::time::FrameworkTime;
use crate::wake::WakeHandle;
use crate::{
    Callback, CallbackEndpointVisitor, CallbackError, ChannelName, Context, LoanError, MessagePhase,
};

/// Body invoked by [`Callback::run`] on a [`FakeCallback`].
pub type FakeBody = Box<dyn FnMut(&Context) -> Result<(), LoanError> + Send>;

/// Configurable callback for tests that need no real endpoints. This is in callback since
/// it's used both internally and externally so we have to define it here to avoid the cyclic dep.
///
/// Every [`Callback`] method is implemented explicitly; the public fields
/// express the behaviors that tests commonly override.
pub struct FakeCallback {
    /// Body invoked by [`Callback::run`]. Defaults to returning `Ok(())`.
    pub run_hook: FakeBody,
    /// Reported by [`Callback::required_inputs_ready`].
    pub required_inputs_ready: bool,
    /// Reported by [`Callback::required_inputs_available`]. `None` mirrors
    /// [`Self::required_inputs_ready`].
    pub required_inputs_available: Option<bool>,
    /// Reported by [`Callback::has_pending_triggering_inputs`].
    pub has_pending_triggering_inputs: bool,
    /// Channel names reported by endpoint visitation, in order.
    pub channel_names: Vec<ChannelName>,
    /// Timestamps recorded by [`Callback::flush_outputs`], in commit order.
    pub output_flush_timestamps: Vec<FrameworkTime>,
    /// Panic from [`Callback::visit_prepared_messages`].
    pub panic_on_prepared_visit: bool,
    /// Panic from [`Callback::flush_outputs`] after recording the timestamp.
    pub panic_on_flush: bool,
}

impl Default for FakeCallback {
    fn default() -> Self {
        Self {
            run_hook: Box::new(|_| Ok(())),
            required_inputs_ready: true,
            required_inputs_available: None,
            has_pending_triggering_inputs: false,
            channel_names: Vec::new(),
            output_flush_timestamps: Vec::new(),
            panic_on_prepared_visit: false,
            panic_on_flush: false,
        }
    }
}

impl Callback for FakeCallback {
    fn reset_inputs(&mut self) -> Result<(), CallbackError> {
        Err(CallbackError::ResetUnsupported)
    }
    fn visit_messages(&self, phase: MessagePhase, _visit: &mut dyn FnMut(LoggedMessage)) {
        if phase == MessagePhase::PreparedInputs {
            assert!(
                !self.panic_on_prepared_visit,
                "prepared payload visitation disabled"
            );
        }
    }
    fn set_waker(&mut self, _wake: WakeHandle) {}
    fn has_pending_triggering_inputs(&self) -> bool {
        self.has_pending_triggering_inputs
    }
    fn update_inputs(&mut self) {}
    fn required_inputs_available(&self) -> bool {
        self.required_inputs_available
            .unwrap_or(self.required_inputs_ready)
    }
    fn required_inputs_ready(&self) -> bool {
        self.required_inputs_ready
    }
    fn visit_endpoints(&self, visitor: &mut dyn CallbackEndpointVisitor) {
        for name in &self.channel_names {
            visitor.channel(name);
        }
    }
    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        (self.run_hook)(context)
    }
    fn finish_inputs(&mut self) {}
    fn flush_outputs(&mut self, timestamp: FrameworkTime) {
        self.output_flush_timestamps.push(timestamp);
        assert!(!self.panic_on_flush, "flush failed");
    }
    fn discard_outputs(&mut self) {}
}

/// Body invoked by [`Callback::run`] on a [`FakePublisherCallback`].
pub type FakePublisherBody<'a, T> =
    Box<dyn FnMut(&mut Publisher<'a, T>, &Context) -> Result<(), LoanError> + Send + 'a>;

/// Configurable callback backed by one real publisher. Useful for tests that
/// need raw publisher control, such as header injection or publisher indices.
pub struct FakePublisherCallback<'a, T> {
    /// Publisher used by this callback.
    pub publisher: Publisher<'a, T>,
    /// Body invoked by [`Callback::run`].
    pub body: FakePublisherBody<'a, T>,
    /// Endpoint ordinal reported to execution logging.
    pub ordinal: usize,
    /// Panic from [`Callback::flush_outputs`] instead of flushing.
    pub panic_on_flush: bool,
}

impl<T: Send + Sync> Callback for FakePublisherCallback<'_, T> {
    fn reset_inputs(&mut self) -> Result<(), CallbackError> {
        Ok(())
    }
    fn visit_messages(&self, phase: MessagePhase, visit: &mut dyn FnMut(LoggedMessage)) {
        if phase == MessagePhase::PendingOutputs {
            let ordinal = self.ordinal;
            self.publisher.visit_pending_headers(|header| {
                visit(LoggedMessage { ordinal, header });
            });
        }
    }
    fn set_waker(&mut self, _wake: WakeHandle) {}
    fn has_pending_triggering_inputs(&self) -> bool {
        false
    }
    fn update_inputs(&mut self) {}
    fn required_inputs_available(&self) -> bool {
        self.required_inputs_ready()
    }
    fn required_inputs_ready(&self) -> bool {
        true
    }
    fn visit_endpoints(&self, visitor: &mut dyn CallbackEndpointVisitor) {
        visitor.output(&crate::OutputEndpointRef(&self.publisher));
    }
    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        (self.body)(&mut self.publisher, context)
    }
    fn finish_inputs(&mut self) {}
    fn flush_outputs(&mut self, timestamp: FrameworkTime) {
        assert!(!self.panic_on_flush, "flush failed");
        self.publisher.flush(timestamp);
    }
    fn discard_outputs(&mut self) {
        self.publisher.discard_pending();
    }
}
