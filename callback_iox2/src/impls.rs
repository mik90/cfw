//! Integrations between core callback/message types and iceoryx2 endpoints.
use super::types::OutputDelivery;
use super::{IOX2_DATA, IOX2_EVENT};
use super::{Iox2Notifier, Iox2Publisher, Iox2Subscriber};
use callback::{
    Endpoint, InputEndpoint, OutputEndpoint,
    execution_log_schema::{TransportId, TransportKind},
    message::MessageHeader,
    time::FrameworkTime,
};
use core::fmt::Debug;
use iceoryx2::prelude::ZeroCopySend;

impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Endpoint for Iox2Subscriber<T> {
    type Payload = T;
    fn channel_name(&self) -> &str {
        self.channel_name()
    }
    fn transport(&self) -> TransportId {
        IOX2_DATA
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
    fn transport(&self) -> TransportId {
        IOX2_DATA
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
impl Endpoint for Iox2Notifier {
    type Payload = ();
    fn channel_name(&self) -> &str {
        self.channel_name()
    }
    fn transport(&self) -> TransportId {
        IOX2_EVENT
    }
    fn transport_kind(&self) -> TransportKind {
        TransportKind::ForeignTrigger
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
