//! Scheduled callback that flushes one logging shard.
use crate::flush::FlushTrigger;
use crate::session::LogSession;
use callback::{Callback, Context, LoanError};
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

impl Callback for LoggingCallback<'_, '_> {
    fn outputs_are_local(&self) -> bool {
        true
    }
    fn reset_inputs(&mut self) -> Result<(), callback::CallbackError> {
        Err(callback::CallbackError::ResetUnsupported)
    }
    fn has_triggering_inputs(&self) -> bool {
        self.trigger.is_some()
    }
    fn required_input_slots(&self) -> usize {
        0
    }
    fn recording_endpoints(
        &self,
    ) -> Option<Vec<callback::execution_log_schema::EndpointDescriptor>> {
        Some(Vec::new())
    }
    fn skip_replay(&self) -> bool {
        true
    }
    fn visit_prepared_messages(
        &self,
        _visit: &mut dyn FnMut(callback::execution_log_schema::LoggedMessage),
    ) {
    }
    fn visit_pending_messages(
        &self,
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
    fn visit_channel_names(&self, visit: &mut dyn FnMut(&str)) {
        if let Some(trigger) = &self.trigger {
            visit(trigger.channel());
        }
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
    fn required_input_count(&self) -> Option<usize> {
        None
    }
    fn visit_readiness_snapshots(&self, _visit: &mut dyn FnMut(callback::ReadinessSnapshot<'_>)) {}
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
