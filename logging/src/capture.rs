use crate::BoxedLogError;
use callback::{
    ChannelBindings, ChannelName, ChannelPlan, InputEndpointView, ReadinessSnapshot, Subscriber,
    SubscriberKey, SubscriberPolicy,
    execution_log_schema::{TransportId, TransportKind},
    loggable::{LogSerializer, Loggable},
    message::MessageHeader,
};

/// Register before allocating storage so capture buffers are budgeted in arenas.
pub struct CapturePlan<T> {
    key: SubscriberKey<T>,
}
impl<T> CapturePlan<T> {
    pub fn declare(plan: &mut ChannelPlan<T>, capacity: usize) -> Self {
        Self {
            key: plan.subscriber_with_policy(
                capacity,
                SubscriberPolicy {
                    trigger: false,
                    keep_across_runs: true,
                },
            ),
        }
    }
    pub fn bind<'a>(
        self,
        bindings: &ChannelBindings<'a, T>,
    ) -> Result<Capture<'a>, callback::EndpointError>
    where
        T: Loggable + Send + Sync + 'a,
    {
        Ok(Capture::native(bindings.take_subscriber(&self.key)?))
    }
}
/// Type-erased capture retaining the storage lifetime, never requiring Clone or Any.
pub struct Capture<'a> {
    drain: Box<dyn callback_graph::capture::SerializedCapture + 'a>,
}
impl<'a> Capture<'a> {
    pub fn native<T: Loggable + Send + Sync + 'a>(subscriber: Subscriber<'a, T>) -> Self {
        Self::from_serialized(Box::new(callback_graph::capture::NativeCapture::new(
            subscriber,
        )))
    }
    pub fn from_serialized(
        drain: Box<dyn callback_graph::capture::SerializedCapture + 'a>,
    ) -> Self {
        Self { drain }
    }
    pub fn channel_name(&self) -> &ChannelName {
        self.drain.channel_name()
    }
    pub fn channel(&self) -> &str {
        self.drain.channel()
    }
    pub fn set_serializer(&mut self, serializer: LogSerializer) {
        self.drain.set_serializer(serializer);
    }
    #[cfg(feature = "serde")]
    pub(crate) fn loss(&self) -> crate::incompleteness::CaptureLoss {
        let (writer_drops, reader_drops, receive_errors) = self.drain.loss_counts();
        crate::incompleteness::CaptureLoss {
            channel: self.channel().into(),
            writer_drops: writer_drops as u64,
            reader_drops: reader_drops as u64,
            receive_errors: receive_errors as u64,
        }
    }
    pub fn drain(
        &mut self,
        mut visit: impl FnMut(MessageHeader, &[u8]) -> Result<(), BoxedLogError>,
    ) -> Result<(), BoxedLogError> {
        self.drain.drain(&mut visit)
    }
    pub fn drain_to_vec(&mut self) -> Result<Vec<(MessageHeader, Vec<u8>)>, BoxedLogError> {
        let mut messages = Vec::new();
        self.drain(|header, body| {
            messages.push((header, body.to_vec()));
            Ok(())
        })?;
        Ok(messages)
    }
}

impl InputEndpointView for Capture<'_> {
    fn channel_name(&self) -> &ChannelName {
        self.drain.channel_name()
    }
    fn payload_type(&self) -> &'static str {
        self.drain.payload_type()
    }
    fn transport(&self) -> TransportId {
        self.drain.transport()
    }
    fn transport_kind(&self) -> TransportKind {
        TransportKind::Message
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn capacity(&self) -> Option<usize> {
        Some(self.drain.capacity())
    }
    fn is_required(&self) -> bool {
        false
    }
    fn triggers_execution(&self) -> bool {
        false
    }
    fn snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_> {
        let prepared_len = self.drain.reader_len();
        let pending_len = self.drain.pending_len();
        ReadinessSnapshot {
            input_index,
            channel: self.drain.channel_name(),
            required: false,
            trigger: false,
            ready: prepared_len > 0,
            available: pending_len > 0,
            prepared_len,
            pending_len,
            min_count: None,
        }
    }
}
