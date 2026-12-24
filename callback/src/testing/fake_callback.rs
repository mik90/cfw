//! Test doubles for callbacks.

use crate::execution_log_schema::{Direction, EndpointDescriptor, LoggedMessage, TransportKind};
use crate::publisher::Publisher;
use crate::time::FrameworkTime;
use crate::wake::WakeHandle;
use crate::{Callback, CallbackError, Context, LoanError};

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
    /// Reported by [`Callback::outputs_are_local`].
    pub outputs_are_local: bool,
    /// Reported by [`Callback::required_inputs_ready`].
    pub required_inputs_ready: bool,
    /// Reported by [`Callback::required_inputs_available`]. `None` mirrors
    /// [`Self::required_inputs_ready`].
    pub required_inputs_available: Option<bool>,
    /// Reported by [`Callback::has_pending_triggering_inputs`].
    pub has_pending_triggering_inputs: bool,
    /// Names yielded by [`Callback::visit_channel_names`], in order.
    pub channel_names: Vec<String>,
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
            outputs_are_local: true,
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
    fn outputs_are_local(&self) -> bool {
        self.outputs_are_local
    }
    fn reset_inputs(&mut self) -> Result<(), CallbackError> {
        Err(CallbackError::ResetUnsupported)
    }
    fn has_triggering_inputs(&self) -> bool {
        false
    }
    fn required_input_slots(&self) -> usize {
        0
    }
    fn recording_endpoints(&self) -> Option<Vec<EndpointDescriptor>> {
        None
    }
    fn visit_prepared_messages(&self, _visit: &mut dyn FnMut(LoggedMessage)) {
        assert!(
            !self.panic_on_prepared_visit,
            "prepared payload visitation disabled"
        );
    }
    fn visit_pending_messages(&self, _visit: &mut dyn FnMut(LoggedMessage)) {}
    fn set_waker(&mut self, _wake: WakeHandle) {}
    fn has_pending_triggering_inputs(&self) -> bool {
        self.has_pending_triggering_inputs
    }
    fn visit_channel_names(&self, visit: &mut dyn FnMut(&str)) {
        for name in &self.channel_names {
            visit(name);
        }
    }
    fn update_inputs(&mut self) {}
    fn required_inputs_available(&self) -> bool {
        self.required_inputs_available
            .unwrap_or(self.required_inputs_ready)
    }
    fn required_inputs_ready(&self) -> bool {
        self.required_inputs_ready
    }
    fn required_input_count(&self) -> Option<usize> {
        None
    }
    fn visit_readiness_snapshots(
        &self,
        _visit: &mut dyn FnMut(crate::readiness_snapshot::ReadinessSnapshot<'_>),
    ) {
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
    fn outputs_are_local(&self) -> bool {
        true
    }

    fn reset_inputs(&mut self) -> Result<(), CallbackError> {
        Ok(())
    }

    fn has_triggering_inputs(&self) -> bool {
        false
    }

    fn required_input_slots(&self) -> usize {
        0
    }

    fn recording_endpoints(&self) -> Option<Vec<EndpointDescriptor>> {
        Some(vec![EndpointDescriptor {
            ordinal: self.ordinal,
            channel: self.publisher.channel_name().into(),
            direction: Direction::Published,
            transport: crate::execution_log_schema::TransportId::NATIVE,
            kind: TransportKind::Message,
            payload_type: core::any::type_name::<T>().into(),
            publisher_index: Some(self.publisher.publisher_index()),
        }])
    }

    fn visit_prepared_messages(&self, _visit: &mut dyn FnMut(LoggedMessage)) {}

    fn visit_pending_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        let ordinal = self.ordinal;
        self.publisher.visit_pending_headers(|header| {
            visit(LoggedMessage { ordinal, header });
        });
    }

    fn set_waker(&mut self, _wake: WakeHandle) {}

    fn has_pending_triggering_inputs(&self) -> bool {
        false
    }

    fn visit_channel_names(&self, _visit: &mut dyn FnMut(&str)) {}

    fn update_inputs(&mut self) {}

    fn required_inputs_available(&self) -> bool {
        self.required_inputs_ready()
    }

    fn required_inputs_ready(&self) -> bool {
        true
    }

    fn required_input_count(&self) -> Option<usize> {
        None
    }

    fn visit_readiness_snapshots(
        &self,
        _visit: &mut dyn FnMut(crate::readiness_snapshot::ReadinessSnapshot<'_>),
    ) {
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
