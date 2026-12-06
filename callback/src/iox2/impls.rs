//! Integrations between core callback/message types and iceoryx2 endpoints.
use super::{
    Iox2EventRegistration, Iox2EventSubscriber, Iox2Notifier, Iox2Publisher, Iox2Subscriber,
    OutputDelivery,
};
use crate::{
    CallbackError,
    callback::{Endpoint, InputEndpoint, OutputEndpoint},
    execution_log_schema::Transport,
    message::{Message, MessageHeader},
    time::FrameworkTime,
    wake::WakeHandle,
};
use core::fmt::Debug;
use iceoryx2::prelude::ZeroCopySend;

impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Endpoint for Iox2Subscriber<T> {
    type Payload = T;
    fn channel_name(&self) -> &str {
        self.channel_name()
    }
    fn transport(&self) -> Transport {
        Transport::Iox2Data
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> InputEndpoint for Iox2Subscriber<T> {
    fn update(&mut self) {
        Iox2Subscriber::update(self);
    }
    fn clear(&mut self) {
        Iox2Subscriber::clear(self);
    }
    fn finish(&mut self) {
        self.finish_iteration();
    }
    fn visit_headers(&self, visit: impl FnMut(MessageHeader)) {
        self.visit_headers(visit);
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Endpoint for Iox2Publisher<T> {
    type Payload = T;
    fn channel_name(&self) -> &str {
        self.channel_name()
    }
    fn transport(&self) -> Transport {
        Transport::Iox2Data
    }
    fn publisher_index(&self) -> Option<u32> {
        Some(self.publisher_index())
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> OutputEndpoint for Iox2Publisher<T> {
    fn is_local(&self) -> bool {
        self.delivery() == OutputDelivery::Local
    }
    fn flush(&mut self, timestamp: FrameworkTime) {
        self.flush(timestamp);
    }
    fn discard(&mut self) {
        self.discard_pending();
    }
    fn visit_headers(&self, visit: impl FnMut(MessageHeader)) {
        self.visit_pending_headers(visit);
    }
    fn visit_events(&self, mut visit: impl FnMut(usize, u64)) {
        self.visit_pending_headers(|_| visit(0, 1));
    }
}
impl Endpoint for Iox2EventSubscriber {
    type Payload = ();
    fn channel_name(&self) -> &str {
        self.channel_name()
    }
    fn transport(&self) -> Transport {
        Transport::Iox2Event
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
}
impl InputEndpoint for Iox2EventSubscriber {
    fn update(&mut self) {
        Iox2EventSubscriber::update(self);
    }
    fn clear(&mut self) {
        Iox2EventSubscriber::clear(self);
    }
    fn set_waker(&mut self, wake: WakeHandle) {
        self.set_waker(wake);
    }
    fn requests_execution(&self) -> bool {
        self.has_pending()
    }
    fn triggers_execution(&self) -> bool {
        true
    }
    fn visit_events(&self, mut visit: impl FnMut(usize, u64)) {
        self.visit_records(|event| visit(event.event_id.as_value(), event.count));
    }
    fn stage_event(&mut self, id: usize, count: u64) -> Result<(), CallbackError> {
        self.stage_replay(id, count)
            .map_err(CallbackError::EventStaging)
    }
    fn take_registration(&mut self) -> Option<Iox2EventRegistration<'static>> {
        self.take_registration()
    }
}
impl Endpoint for Iox2Notifier {
    type Payload = ();
    fn channel_name(&self) -> &str {
        self.channel_name()
    }
    fn transport(&self) -> Transport {
        Transport::Iox2Event
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
}
impl OutputEndpoint for Iox2Notifier {
    fn is_local(&self) -> bool {
        self.delivery() == OutputDelivery::Local
    }
    fn flush(&mut self, timestamp: FrameworkTime) {
        self.flush(timestamp);
    }
    fn discard(&mut self) {
        self.discard_pending();
    }
    fn visit_events(&self, mut visit: impl FnMut(usize, u64)) {
        if let Some(event) = self.pending_event() {
            visit(event.event_id.as_value(), event.count);
        }
    }
}

// SAFETY: `Message<T>` is `#[repr(C)]` under this feature; its only fields are
// `MessageHeader` (`repr(C)`, `ZeroCopySend`) and `T` (`ZeroCopySend` via the
// bound), so the layout is uniform and self-contained exactly when `T` is.
unsafe impl<T: ZeroCopySend + Debug> ZeroCopySend for Message<T> {}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[repr(C)]
    #[repr(align(16))]
    #[derive(Debug, iceoryx2::prelude::ZeroCopySend)]
    struct Align16 {
        data: [u8; 16],
    }

    fn assert_zero_copy<T: ZeroCopySend>() {}

    #[test]
    fn wire_layout_is_stable() {
        assert_eq!(size_of::<FrameworkTime>(), 8);
        assert_eq!(align_of::<FrameworkTime>(), 8);
        assert_eq!(size_of::<MessageHeader>(), 16);
        assert_eq!(offset_of!(MessageHeader, published_at), 0);
        assert_eq!(offset_of!(MessageHeader, publisher_index), 8);
        assert_eq!(offset_of!(MessageHeader, batch_index), 12);
        assert_eq!(offset_of!(Message<u64>, message), 16);
        assert_eq!(size_of::<Message<u64>>(), 24);
        assert_eq!(offset_of!(Message<Align16>, message), 16);
        assert_eq!(size_of::<Message<Align16>>(), 32);
        assert_zero_copy::<Message<Align16>>();
    }
}
