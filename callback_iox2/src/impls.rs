//! Integrations between core callback/message types and iceoryx2 endpoints.
use super::types::OutputDelivery;
use super::{IOX2_DATA, IOX2_EVENT};
use super::{
    Iox2Notifier, Iox2Optional, Iox2Publisher, Iox2Required, Iox2RequiredSpan, Iox2Subscriber,
};
use callback::{
    ChannelName, Endpoint, InputEndpoint, OutputEndpoint,
    execution_log_schema::{TransportId, TransportKind},
    message::MessageHeader,
    readiness_snapshot::ReadinessSnapshot,
    time::FrameworkTime,
    wake::WakeHandle,
};
use core::fmt::Debug;
use iceoryx2::prelude::ZeroCopySend;

impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Endpoint for Iox2Subscriber<T> {
    type Payload = T;
    fn channel_name(&self) -> &ChannelName {
        self.channel_name()
    }
    fn transport(&self) -> TransportId {
        IOX2_DATA
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(Iox2Subscriber::capacity(self))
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
    fn set_waker(&mut self, _wake: WakeHandle) {}
    fn is_required(&self) -> bool {
        false
    }
    fn requests_execution(&self) -> bool {
        false
    }
    fn triggers_execution(&self) -> bool {
        false
    }
    fn required_ready(&self) -> bool {
        true
    }
    fn required_available(&self) -> bool {
        true
    }
    fn required_pending_len(&self) -> Option<usize> {
        None
    }
    fn input_snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_> {
        let prepared_len = self.reader_len();
        let pending_len = self.pending_len();
        ReadinessSnapshot {
            input_index,
            channel: self.channel_name(),
            required: self.is_required(),
            trigger: self.triggers_execution(),
            ready: prepared_len > 0,
            available: pending_len > 0,
            prepared_len,
            pending_len,
            min_count: None,
        }
    }
    fn visit_headers(&self, visit: impl FnMut(MessageHeader)) {
        self.visit_headers(visit);
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Endpoint for Iox2Optional<T> {
    type Payload = T;

    fn channel_name(&self) -> &ChannelName {
        self.0.channel_name()
    }

    fn transport(&self) -> TransportId {
        IOX2_DATA
    }

    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(Iox2Subscriber::capacity(&self.0))
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> InputEndpoint for Iox2Optional<T> {
    fn update(&mut self) {
        Iox2Subscriber::update(&self.0);
    }
    fn clear(&mut self) {
        Iox2Subscriber::clear(&self.0);
    }
    fn finish(&mut self) {
        self.0.finish_required_iteration();
    }
    fn set_waker(&mut self, _wake: WakeHandle) {}
    fn is_required(&self) -> bool {
        false
    }
    fn requests_execution(&self) -> bool {
        false
    }
    fn triggers_execution(&self) -> bool {
        false
    }
    fn required_ready(&self) -> bool {
        true
    }
    fn required_available(&self) -> bool {
        true
    }
    fn required_pending_len(&self) -> Option<usize> {
        None
    }
    fn input_snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_> {
        let prepared_len = self.0.reader_len();
        let pending_len = self.0.pending_len();
        ReadinessSnapshot {
            input_index,
            channel: self.0.channel_name(),
            required: false,
            trigger: self.triggers_execution(),
            ready: prepared_len > 0,
            available: pending_len > 0,
            prepared_len,
            pending_len,
            min_count: None,
        }
    }
    fn visit_headers(&self, visit: impl FnMut(MessageHeader)) {
        self.0.visit_headers(visit);
    }
}

impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Endpoint for Iox2Required<T> {
    type Payload = T;

    fn channel_name(&self) -> &ChannelName {
        self.0.channel_name()
    }

    fn transport(&self) -> TransportId {
        IOX2_DATA
    }

    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(Iox2Subscriber::capacity(&self.0))
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> InputEndpoint for Iox2Required<T> {
    fn update(&mut self) {
        Iox2Subscriber::update(&self.0);
    }
    fn clear(&mut self) {
        Iox2Subscriber::clear(&self.0);
    }
    fn finish(&mut self) {
        self.0.finish_required_iteration();
    }
    fn set_waker(&mut self, _wake: WakeHandle) {}
    fn is_required(&self) -> bool {
        false
    }
    fn requests_execution(&self) -> bool {
        false
    }
    fn triggers_execution(&self) -> bool {
        false
    }
    fn required_ready(&self) -> bool {
        self.0.is_ready()
    }
    fn required_available(&self) -> bool {
        self.0.is_available()
    }
    fn required_pending_len(&self) -> Option<usize> {
        Some(self.0.pending_len())
    }
    fn input_snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_> {
        let required = self.is_required();
        let prepared_len = self.0.reader_len();
        let pending_len = self.0.pending_len();
        ReadinessSnapshot {
            input_index,
            channel: self.0.channel_name(),
            required,
            trigger: self.triggers_execution(),
            ready: self.required_ready(),
            available: self.required_available(),
            prepared_len,
            pending_len,
            min_count: required.then_some(1),
        }
    }
    fn visit_headers(&self, visit: impl FnMut(MessageHeader)) {
        self.0.visit_front_header(visit);
    }
}

impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Endpoint for Iox2RequiredSpan<T> {
    type Payload = T;

    fn channel_name(&self) -> &ChannelName {
        self.subscriber().channel_name()
    }

    fn transport(&self) -> TransportId {
        IOX2_DATA
    }

    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(Iox2Subscriber::capacity(self.subscriber()))
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> InputEndpoint for Iox2RequiredSpan<T> {
    fn update(&mut self) {
        self.subscriber().update();
    }
    fn clear(&mut self) {
        self.subscriber().clear();
    }
    fn finish(&mut self) {
        self.subscriber().finish_iteration();
    }
    fn set_waker(&mut self, _wake: WakeHandle) {}
    fn is_required(&self) -> bool {
        false
    }
    fn requests_execution(&self) -> bool {
        false
    }
    fn triggers_execution(&self) -> bool {
        false
    }
    fn required_ready(&self) -> bool {
        self.subscriber().reader_len() >= self.min_count()
    }
    fn required_available(&self) -> bool {
        self.subscriber().update();
        self.subscriber().reader_len() >= self.min_count()
    }
    fn required_pending_len(&self) -> Option<usize> {
        self.subscriber().update();
        Some(self.subscriber().reader_len())
    }
    fn input_snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_> {
        let required = self.is_required();
        let prepared_len = self.subscriber().reader_len();
        let pending_len = self.subscriber().pending_len();
        ReadinessSnapshot {
            input_index,
            channel: self.subscriber().channel_name(),
            required,
            trigger: self.triggers_execution(),
            ready: self.required_ready(),
            available: pending_len >= self.min_count(),
            prepared_len,
            pending_len,
            min_count: required.then_some(self.min_count()),
        }
    }
    fn visit_headers(&self, visit: impl FnMut(MessageHeader)) {
        self.subscriber().visit_headers(visit);
    }
}

impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Endpoint for Iox2Publisher<T> {
    type Payload = T;
    fn channel_name(&self) -> &ChannelName {
        self.channel_name()
    }
    fn transport(&self) -> TransportId {
        IOX2_DATA
    }
    fn publisher_index(&self) -> Option<u32> {
        Some(self.publisher_index())
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(Iox2Publisher::capacity(self))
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
    fn channel_name(&self) -> &ChannelName {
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
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<()>()
    }
    fn capacity(&self) -> Option<usize> {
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
