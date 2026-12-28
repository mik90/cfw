//! Scheduled callback that owns and flushes one logging shard.
use crate::capture::CaptureSet;
use crate::flush::FlushTrigger;
use crate::session::LogSession;
use callback::{
    Callback, CallbackEndpointVisitor, CallbackError, ChannelName, Context, InputEndpointView,
    LoanError, MessagePhase, ReadinessSnapshot, TransportId, TransportKind, finish_inputs,
    inputs_have_pending_trigger, set_input_wakers, update_inputs, visit_input_endpoints,
    visit_input_messages,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

pub(crate) struct ShardCompletion {
    remaining: AtomicUsize,
    failed: AtomicBool,
    attached: AtomicBool,
}
impl ShardCompletion {
    pub(crate) fn new(shards: usize) -> Arc<Self> {
        Arc::new(Self {
            remaining: AtomicUsize::new(shards),
            failed: AtomicBool::new(false),
            attached: AtomicBool::new(false),
        })
    }
    pub(crate) fn mark_attached(&self) {
        self.attached.store(true, Ordering::Release);
    }
    fn finish_shard(&self, failed: bool) -> bool {
        if failed {
            self.failed.store(true, Ordering::Release);
        }
        self.remaining.fetch_sub(1, Ordering::AcqRel) == 1
    }
    fn can_write_complete_artifact(&self) -> bool {
        self.attached.load(Ordering::Acquire) && !self.failed.load(Ordering::Acquire)
    }
}

pub(crate) struct LoggingCallback<'graph_storage> {
    captures: CaptureSet<'graph_storage>,
    session: LogSession,
    trigger: Option<FlushTrigger<'graph_storage>>,
    completion: Arc<ShardCompletion>,
}

impl<'graph_storage> LoggingCallback<'graph_storage> {
    pub(crate) fn new(
        captures: CaptureSet<'graph_storage>,
        session: LogSession,
        trigger: Option<FlushTrigger<'graph_storage>>,
        completion: Arc<ShardCompletion>,
    ) -> Self {
        Self {
            captures,
            session,
            trigger,
            completion,
        }
    }
    #[cfg(feature = "serde")]
    pub(crate) fn attach_execution_log(
        &mut self,
        metadata: callback_graph::execution_log::ExecutionLogMetadata,
        channels: Vec<ChannelName>,
    ) -> Result<(), crate::BoxedLogError> {
        self.session.attach_execution_log_for(metadata, channels)
    }
}

impl Drop for LoggingCallback<'_> {
    fn drop(&mut self) {
        let failed = self
            .session
            .finish_best_effort(self.captures.as_mut_slice())
            .is_err();
        if self.completion.finish_shard(failed) && self.completion.can_write_complete_artifact() {
            let _ = self.session.write_clean_exit_artifact();
        }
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

impl Callback for LoggingCallback<'_> {
    fn reset_inputs(&mut self) -> Result<(), CallbackError> {
        Err(CallbackError::ResetUnsupported)
    }
    fn visit_messages(
        &self,
        phase: MessagePhase,
        visit: &mut dyn FnMut(callback::execution_log_schema::LoggedMessage),
    ) {
        if phase == MessagePhase::PreparedInputs {
            visit_input_messages(&self.captures, visit);
        }
    }
    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        if let Some(trigger) = &mut self.trigger {
            trigger.set_waker(wake.clone());
        }
        set_input_wakers(&mut self.captures, wake);
    }
    fn has_pending_triggering_inputs(&self) -> bool {
        self.trigger.as_ref().is_some_and(FlushTrigger::pending)
            || inputs_have_pending_trigger(&self.captures)
    }
    fn update_inputs(&mut self) {
        if let Some(trigger) = &self.trigger {
            trigger.update();
        }
        update_inputs(&mut self.captures);
    }
    fn required_inputs_available(&self) -> bool {
        self.trigger.as_ref().is_none_or(FlushTrigger::pending)
    }
    fn required_inputs_ready(&self) -> bool {
        self.trigger.as_ref().is_none_or(FlushTrigger::ready)
    }
    fn visit_endpoints(&self, visitor: &mut dyn CallbackEndpointVisitor) {
        visit_input_endpoints(&self.captures, visitor);
        if let Some(trigger) = &self.trigger {
            visitor.input(&TriggerView(trigger));
        }
    }
    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        if let Some(trigger) = &self.trigger {
            trigger.clear();
        }
        // LogSession records and persists failures. Error policies are separate
        // from scheduling; a recoverable sink failure does not stop the workload.
        let _ = self
            .session
            .flush_at(self.captures.as_mut_slice(), context.now);
        Ok(())
    }
    fn finish_inputs(&mut self) {
        finish_inputs(&mut self.captures);
    }
    fn flush_outputs(&mut self, _timestamp: callback::time::FrameworkTime) {}
    fn discard_outputs(&mut self) {}
}
