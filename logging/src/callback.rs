//! Scheduled callback that flushes one logging shard.
use crate::flush::FlushTrigger;
use crate::session::LogSession;
use callback::{
    Callback, CallbackEndpointVisitor, ChannelName, Context, InputEndpointView, LoanError,
    MessagePhase, ReadinessSnapshot, TransportId, TransportKind,
};
use std::sync::Mutex;

pub(crate) struct LoggingCallback<'scope, 'graph_storage> {
    session: &'scope Mutex<Option<LogSession<'graph_storage>>>,
    trigger: Option<FlushTrigger<'graph_storage>>,
}

impl<'scope, 'graph_storage> LoggingCallback<'scope, 'graph_storage> {
    pub(crate) fn new(
        session: &'scope Mutex<Option<LogSession<'graph_storage>>>,
        trigger: Option<FlushTrigger<'graph_storage>>,
    ) -> Self {
        Self { session, trigger }
    }
}

struct TriggerView<'a, 'graph_storage>(&'a FlushTrigger<'graph_storage>);

impl InputEndpointView for TriggerView<'_, '_> {
    fn channel_name(&self) -> &ChannelName {
        self.0.channel()
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<()>()
    }
    fn transport(&self) -> TransportId {
        TransportId::NATIVE
    }
    fn transport_kind(&self) -> TransportKind {
        TransportKind::Message
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn capacity(&self) -> Option<usize> {
        Some(self.0.capacity())
    }
    fn is_required(&self) -> bool {
        false
    }
    fn triggers_execution(&self) -> bool {
        true
    }
    fn snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_> {
        let ready = self.0.ready();
        let pending = self.0.pending();
        ReadinessSnapshot {
            input_index,
            channel: self.0.channel(),
            required: false,
            trigger: true,
            ready,
            available: pending,
            prepared_len: usize::from(ready),
            pending_len: usize::from(pending),
            min_count: None,
        }
    }
}

impl Callback for LoggingCallback<'_, '_> {
    fn reset_inputs(&mut self) -> Result<(), callback::CallbackError> {
        Err(callback::CallbackError::ResetUnsupported)
    }
    fn visit_messages(
        &self,
        _phase: MessagePhase,
        _visit: &mut dyn FnMut(callback::execution_log_schema::LoggedMessage),
    ) {
    }
    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        if let Some(trigger) = &mut self.trigger {
            trigger.set_waker(wake);
        }
    }
    fn has_pending_triggering_inputs(&self) -> bool {
        self.trigger.as_ref().is_some_and(FlushTrigger::pending)
    }
    fn update_inputs(&mut self) {
        if let Some(trigger) = &self.trigger {
            trigger.update();
        }
    }
    fn required_inputs_available(&self) -> bool {
        self.trigger.as_ref().is_none_or(FlushTrigger::pending)
    }
    fn required_inputs_ready(&self) -> bool {
        self.trigger.as_ref().is_none_or(FlushTrigger::ready)
    }
    fn visit_endpoints(&self, visitor: &mut dyn CallbackEndpointVisitor) {
        let session = self.session.lock().expect("logging session poisoned");
        if let Some(session) = session.as_ref() {
            for capture in session.captures() {
                visitor.input(capture);
            }
        }
        if let Some(trigger) = &self.trigger {
            visitor.input(&TriggerView(trigger));
        }
    }
    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        if let Some(trigger) = &self.trigger {
            trigger.clear();
        }
        let mut session = self.session.lock().expect("logging session poisoned");
        // LogSession records and persists failures. Error policies are separate
        // from scheduling; a recoverable sink failure does not stop the workload.
        let _ = session
            .as_mut()
            .expect("logging session must outlive its graph")
            .flush_at(context.now);
        Ok(())
    }
    fn finish_inputs(&mut self) {}
    fn flush_outputs(&mut self, _timestamp: callback::time::FrameworkTime) {}
    fn discard_outputs(&mut self) {}
}
