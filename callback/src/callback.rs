use core::fmt::Debug;

use crate::execution_log_schema::LoggedMessage;
use crate::time::FrameworkTime;
use crate::wake::WakeHandle;
use crate::{Context, LoanError};
mod endpoints;
mod inspect;
mod node;
pub use endpoints::*;
pub use inspect::*;
pub use node::CallbackNode;

/// Traverse callback inputs for the pending/triggering check.
pub fn inputs_have_pending_trigger(inputs: &impl Inputs) -> bool {
    struct Pending(bool);
    impl InputVisitor for Pending {
        fn visit(&mut self, endpoint: &impl InputEndpoint) {
            self.0 |= endpoint.requests_execution();
        }
    }
    let mut pending = Pending(false);
    inputs.visit(&mut pending);
    pending.0
}

/// Traverse callback inputs for required readiness.
pub fn inputs_are_ready(inputs: &impl Inputs, available: bool) -> bool {
    struct Ready {
        ready: bool,
        available: bool,
    }
    impl InputVisitor for Ready {
        fn visit(&mut self, endpoint: &impl InputEndpoint) {
            self.ready &= if self.available {
                endpoint.required_available()
            } else {
                endpoint.required_ready()
            };
        }
    }
    let mut ready = Ready {
        ready: true,
        available,
    };
    inputs.visit(&mut ready);
    ready.ready
}

pub fn update_inputs(inputs: &mut impl Inputs) {
    struct Update;
    impl InputVisitorMut for Update {
        fn visit(&mut self, endpoint: &mut impl InputEndpoint) {
            endpoint.update();
        }
    }
    inputs.visit_mut(&mut Update);
}

pub fn finish_inputs(inputs: &mut impl Inputs) {
    struct Finish;
    impl InputVisitorMut for Finish {
        fn visit(&mut self, endpoint: &mut impl InputEndpoint) {
            endpoint.finish();
        }
    }
    inputs.visit_mut(&mut Finish);
}

pub fn clear_inputs(inputs: &mut impl Inputs) {
    struct Clear;
    impl InputVisitorMut for Clear {
        fn visit(&mut self, endpoint: &mut impl InputEndpoint) {
            endpoint.clear();
        }
    }
    inputs.visit_mut(&mut Clear);
}

pub fn set_input_wakers(inputs: &mut impl Inputs, wake: WakeHandle) {
    struct Wake {
        wake: WakeHandle,
    }
    impl InputVisitorMut for Wake {
        fn visit(&mut self, endpoint: &mut impl InputEndpoint) {
            endpoint.set_waker(self.wake.clone());
        }
    }
    inputs.visit_mut(&mut Wake { wake });
}

pub fn visit_input_endpoints(inputs: &impl Inputs, visitor: &mut dyn CallbackEndpointVisitor) {
    struct VisitInputs<'a>(&'a mut dyn CallbackEndpointVisitor);
    impl InputVisitor for VisitInputs<'_> {
        fn visit(&mut self, endpoint: &impl InputEndpoint) {
            self.0.input(&InputEndpointRef(endpoint));
        }
    }
    inputs.visit(&mut VisitInputs(visitor));
}

pub fn visit_output_endpoints(outputs: &impl Outputs, visitor: &mut dyn CallbackEndpointVisitor) {
    struct VisitOutputs<'a>(&'a mut dyn CallbackEndpointVisitor);
    impl OutputVisitor for VisitOutputs<'_> {
        fn visit(&mut self, endpoint: &impl OutputEndpoint) {
            self.0.output(&OutputEndpointRef(endpoint));
        }
    }
    outputs.visit(&mut VisitOutputs(visitor));
}

pub fn visit_input_messages(inputs: &impl Inputs, visit: &mut dyn FnMut(LoggedMessage)) {
    struct Messages<'a> {
        visit: &'a mut dyn FnMut(LoggedMessage),
        ordinal: usize,
    }
    impl InputVisitor for Messages<'_> {
        fn visit(&mut self, endpoint: &impl InputEndpoint) {
            endpoint.visit_headers(|header| {
                (self.visit)(LoggedMessage {
                    ordinal: self.ordinal,
                    header,
                });
            });
            self.ordinal += 1;
        }
    }
    inputs.visit(&mut Messages { visit, ordinal: 0 });
}

pub fn visit_output_messages(outputs: &impl Outputs, visit: &mut dyn FnMut(LoggedMessage)) {
    struct Messages<'a> {
        visit: &'a mut dyn FnMut(LoggedMessage),
        ordinal: usize,
    }
    impl OutputVisitor for Messages<'_> {
        fn visit(&mut self, endpoint: &impl OutputEndpoint) {
            endpoint.visit_headers(|header| {
                (self.visit)(LoggedMessage {
                    ordinal: self.ordinal,
                    header,
                });
            });
            self.ordinal += 1;
        }
    }
    outputs.visit(&mut Messages { visit, ordinal: 0 });
}

/// Failure while resetting callback inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallbackError {
    /// The callback cannot discard its buffered inputs.
    ResetUnsupported,
}
impl core::fmt::Display for CallbackError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::ResetUnsupported => f.write_str("callback cannot reset buffered inputs"),
        }
    }
}
impl core::error::Error for CallbackError {}

/// Which callback messages to visit for execution logging and replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessagePhase {
    /// Prepared input messages for the current invocation.
    PreparedInputs,
    /// Pending output messages before commit.
    PendingOutputs,
}

/// Callback body and IO lifecycle, shared by live and deterministic executors.
/// Executors invoke `execute_callback` or `execute_callback_batch` rather than
/// calling `run` directly.
pub trait Callback: Send {
    /// Discard prepared and buffered inputs so an external snapshot can be injected.
    fn reset_inputs(&mut self) -> Result<(), CallbackError>;
    /// Visit prepared inputs or pending outputs in declaration order.
    fn visit_messages(
        &self,
        phase: MessagePhase,
        visit: &mut dyn FnMut(crate::execution_log_schema::LoggedMessage),
    );
    fn set_waker(&mut self, wake: crate::wake::WakeHandle);
    /// Whether a triggering input has new data, or unconsumed auto-clearing
    /// data that still needs a run. Retained inputs do not count.
    fn has_pending_triggering_inputs(&self) -> bool;
    fn update_inputs(&mut self);
    /// Preflight readiness may include incoming queues. It must not consume them.
    fn required_inputs_available(&self) -> bool;
    /// Readiness of the prepared read buffers, excluding later publications.
    fn required_inputs_ready(&self) -> bool;
    /// Visit every input and output for build metadata and diagnostics.
    fn visit_endpoints(&self, visitor: &mut dyn CallbackEndpointVisitor);
    fn run(&mut self, context: &Context) -> Result<(), LoanError>;
    fn finish_inputs(&mut self);
    fn flush_outputs(&mut self, timestamp: FrameworkTime);
    fn discard_outputs(&mut self);
}

impl<F> Callback for F
where
    F: FnMut(FrameworkTime) -> Result<(), LoanError> + Send,
{
    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        self(context.now())
    }
    fn reset_inputs(&mut self) -> Result<(), CallbackError> {
        Err(CallbackError::ResetUnsupported)
    }
    fn visit_messages(
        &self,
        _phase: MessagePhase,
        _visit: &mut dyn FnMut(crate::execution_log_schema::LoggedMessage),
    ) {
    }
    fn set_waker(&mut self, _wake: crate::wake::WakeHandle) {}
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
    fn visit_endpoints(&self, _visitor: &mut dyn CallbackEndpointVisitor) {}
    fn finish_inputs(&mut self) {}
    fn flush_outputs(&mut self, _timestamp: FrameworkTime) {}
    fn discard_outputs(&mut self) {}
}

/// Visit prepared input messages for execution logging and replay.
pub fn visit_prepared_messages(
    callback: &dyn Callback,
    visit: &mut dyn FnMut(crate::execution_log_schema::LoggedMessage),
) {
    callback.visit_messages(MessagePhase::PreparedInputs, visit);
}

/// Visit pending output messages for execution logging.
pub fn visit_pending_messages(
    callback: &dyn Callback,
    visit: &mut dyn FnMut(crate::execution_log_schema::LoggedMessage),
) {
    callback.visit_messages(MessagePhase::PendingOutputs, visit);
}

/// Update inputs, check required inputs, execute, and publish successful outputs.
/// Returns false when required inputs are missing. Error/panic paths discard
/// pending outputs. Publications from earlier callbacks remain committed.
///
/// Replay harnesses may instead drive [`prepare_callback`] and the phase handles
/// directly to inspect snapshots between phases.
pub fn execute_callback(callback: &mut dyn Callback, context: &Context) -> Result<bool, LoanError> {
    let Some(prepared) = prepare_callback(callback) else {
        return Ok(false);
    };
    prepared.run(context)?.commit();
    Ok(true)
}

pub struct Invocation<'a> {
    callback: &'a mut dyn Callback,
    ran: bool,
}

impl<'a> core::fmt::Debug for Invocation<'a> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Invocation")
            .field("ran", &self.ran)
            .finish()
    }
}

impl Drop for Invocation<'_> {
    fn drop(&mut self) {
        self.callback.discard_outputs();
        if self.ran {
            self.callback.finish_inputs();
        }
    }
}

/// Exclusive, prepared input snapshot. Dropping it cancels pending outputs.
#[derive(Debug)]
#[must_use]
pub struct PreparedCallback<'a>(Invocation<'a>);

/// Completed body with unpublished outputs. Drop cancels; commit publishes at
/// the invocation timestamp. The callback cannot be reused while this exists.
#[derive(Debug)]
#[must_use]
pub struct CompletedCallback<'a> {
    invocation: Invocation<'a>,
    timestamp: FrameworkTime,
}

pub fn prepare_callback(callback: &mut dyn Callback) -> Option<PreparedCallback<'_>> {
    let invocation = Invocation {
        callback,
        ran: false,
    };
    invocation.callback.update_inputs();
    invocation
        .callback
        .required_inputs_ready()
        .then_some(PreparedCallback(invocation))
}

impl PreparedCallback<'_> {
    pub fn visit_prepared_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        visit_prepared_messages(self.0.callback, visit);
    }
    pub fn required_inputs_ready(&self) -> bool {
        self.0.callback.required_inputs_ready()
    }
}
impl<'a> PreparedCallback<'a> {
    pub fn run(mut self, context: &Context) -> Result<CompletedCallback<'a>, LoanError> {
        self.0.ran = true;
        self.0.callback.run(context)?;
        Ok(CompletedCallback {
            invocation: self.0,
            timestamp: context.now(),
        })
    }
}
impl CompletedCallback<'_> {
    pub fn commit(self) {
        self.invocation.callback.flush_outputs(self.timestamp);
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::testing::FakeCallback;
    use googletest::prelude::*;

    #[gtest]
    fn callback_transition() {
        let mut fake_callback = FakeCallback {
            required_inputs_ready: true,
            ..Default::default()
        };

        let prepared_callback = {
            let prepared_callback = prepare_callback(&mut fake_callback);
            assert_true!(prepared_callback.is_some());
            prepared_callback.unwrap()
        };

        let completed_callback = {
            let context_builder = crate::context::testing::ContextBuilder {
                now: FrameworkTime::from_nanos(42),
                ..Default::default()
            };

            let completed_callback = prepared_callback.run(&context_builder.build());

            assert_true!(completed_callback.is_ok());

            completed_callback.unwrap()
        };
        expect_that!(
            completed_callback.timestamp,
            eq(FrameworkTime::from_nanos(42))
        );

        let invocation = &completed_callback.invocation;
        expect_true!(invocation.ran);

        completed_callback.commit();

        expect_that!(
            fake_callback.output_flush_timestamps,
            container_eq(vec![FrameworkTime::from_nanos(42)]),
            "One a callback has been committed, we should see the flushed outputs that we queued up"
        );
    }
}
