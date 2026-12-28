//! Statically dispatched traversal of heterogeneous callback endpoints.
use alloc::sync::Arc;

use crate::{
    ChannelName, Publisher, Subscriber,
    execution_log_schema::{TransportId, TransportKind},
    message::MessageHeader,
    readiness::CallbackReadiness,
    readiness_snapshot::ReadinessSnapshot,
    time::FrameworkTime,
    wake::WakeHandle,
};

pub trait Endpoint {
    type Payload;
    fn channel_name(&self) -> &ChannelName;
    fn transport(&self) -> TransportId;
    fn transport_kind(&self) -> TransportKind {
        TransportKind::Message
    }
    fn publisher_index(&self) -> Option<u32>;
    fn payload_type(&self) -> &'static str;
    fn capacity(&self) -> Option<usize>;
}

pub trait InputEndpoint: Endpoint {
    fn update(&mut self);
    fn clear(&mut self);
    fn finish(&mut self);
    fn set_waker(&mut self, wake: WakeHandle);
    /// Whether this input gates its callback's scheduling readiness.
    fn is_required(&self) -> bool;
    /// Attach a readiness slot to a gating input.
    fn set_required_waker(
        &mut self,
        wake: WakeHandle,
        _tracker: Arc<CallbackReadiness>,
        _slot: usize,
    ) {
        self.set_waker(wake);
    }
    fn requests_execution(&self) -> bool;
    /// Whether this input can request execution independent of its buffered contents.
    fn triggers_execution(&self) -> bool;
    /// Readiness of the prepared snapshot, excluding subsequent arrivals.
    fn required_ready(&self) -> bool;
    /// Non-consuming preflight check that may include queued arrivals.
    fn required_available(&self) -> bool;
    /// Buffered message count for a required input.
    fn required_pending_len(&self) -> Option<usize>;
    /// Snapshot this input's current state for diagnostics.
    fn input_snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_>;
    fn visit_headers(&self, visit: impl FnMut(MessageHeader));
}

pub trait OutputEndpoint: Endpoint {
    /// True when committing this output cannot publish to an external transport.
    fn is_local(&self) -> bool;
    fn flush(&mut self, timestamp: FrameworkTime);
    fn discard(&mut self);
    fn visit_headers(&self, _visit: impl FnMut(MessageHeader)) {}
    fn visit_events(&self, _visit: impl FnMut(usize, u64)) {}
}

/// Object-safe view of an input endpoint used by callback-level introspection.
pub trait InputEndpointView {
    fn channel_name(&self) -> &ChannelName;
    fn payload_type(&self) -> &'static str;
    fn transport(&self) -> TransportId;
    fn transport_kind(&self) -> TransportKind;
    fn publisher_index(&self) -> Option<u32>;
    /// Declared subscriber capacity when the view knows it.
    fn capacity(&self) -> Option<usize>;
    /// Whether this input gates its callback's scheduling readiness.
    fn is_required(&self) -> bool;
    /// Whether this input can request execution independent of its buffered contents.
    fn triggers_execution(&self) -> bool;
    /// Snapshot this input's current state for diagnostics.
    fn snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_>;
}

/// Wraps any [`InputEndpoint`] as an object-safe [`InputEndpointView`].
pub struct InputEndpointRef<'a, P>(pub &'a P);

impl<P: InputEndpoint> InputEndpointView for InputEndpointRef<'_, P> {
    fn channel_name(&self) -> &ChannelName {
        Endpoint::channel_name(self.0)
    }
    fn payload_type(&self) -> &'static str {
        Endpoint::payload_type(self.0)
    }
    fn transport(&self) -> TransportId {
        Endpoint::transport(self.0)
    }
    fn transport_kind(&self) -> TransportKind {
        Endpoint::transport_kind(self.0)
    }
    fn publisher_index(&self) -> Option<u32> {
        Endpoint::publisher_index(self.0)
    }
    fn capacity(&self) -> Option<usize> {
        Endpoint::capacity(self.0)
    }
    fn is_required(&self) -> bool {
        InputEndpoint::is_required(self.0)
    }
    fn triggers_execution(&self) -> bool {
        InputEndpoint::triggers_execution(self.0)
    }
    fn snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_> {
        InputEndpoint::input_snapshot(self.0, input_index)
    }
}

/// Object-safe view of an output endpoint used by callback-level introspection.
pub trait OutputEndpointView {
    fn channel_name(&self) -> &ChannelName;
    fn payload_type(&self) -> &'static str;
    fn transport(&self) -> TransportId;
    fn transport_kind(&self) -> TransportKind;
    fn publisher_index(&self) -> Option<u32>;
    /// Declared publisher capacity when the view knows it.
    fn capacity(&self) -> Option<usize>;
    /// True when committing this output cannot publish to an external transport.
    fn is_local(&self) -> bool;
}

/// Wraps any [`OutputEndpoint`] as an object-safe [`OutputEndpointView`].
pub struct OutputEndpointRef<'a, P>(pub &'a P);

impl<P: OutputEndpoint> OutputEndpointView for OutputEndpointRef<'_, P> {
    fn channel_name(&self) -> &ChannelName {
        Endpoint::channel_name(self.0)
    }
    fn payload_type(&self) -> &'static str {
        Endpoint::payload_type(self.0)
    }
    fn transport(&self) -> TransportId {
        Endpoint::transport(self.0)
    }
    fn transport_kind(&self) -> TransportKind {
        Endpoint::transport_kind(self.0)
    }
    fn publisher_index(&self) -> Option<u32> {
        Endpoint::publisher_index(self.0)
    }
    fn capacity(&self) -> Option<usize> {
        Endpoint::capacity(self.0)
    }
    fn is_local(&self) -> bool {
        OutputEndpoint::is_local(self.0)
    }
}

/// Receives callback endpoints for build-time metadata and diagnostics.
pub trait CallbackEndpointVisitor {
    fn input(&mut self, input: &dyn InputEndpointView);
    fn output(&mut self, output: &dyn OutputEndpointView);
    /// Report a channel used without a typed input or output endpoint.
    fn channel(&mut self, channel: &ChannelName);
}

pub trait InputVisitor {
    fn visit(&mut self, endpoint: &impl InputEndpoint);
}
pub trait InputVisitorMut {
    fn visit(&mut self, endpoint: &mut impl InputEndpoint);
}
pub trait OutputVisitor {
    fn visit(&mut self, endpoint: &impl OutputEndpoint);
}
pub trait OutputVisitorMut {
    fn visit(&mut self, endpoint: &mut impl OutputEndpoint);
}

/// Visit each input exactly once, in the same declaration order on every traversal.
pub trait Inputs {
    fn visit(&self, visitor: &mut impl InputVisitor);
    fn visit_mut(&mut self, visitor: &mut impl InputVisitorMut);
}
/// Visit each output exactly once, in the same declaration order on every traversal.
pub trait Outputs {
    fn visit(&self, visitor: &mut impl OutputVisitor);
    fn visit_mut(&mut self, visitor: &mut impl OutputVisitorMut);
}
impl<P: InputEndpoint> Inputs for P {
    fn visit(&self, visitor: &mut impl InputVisitor) {
        visitor.visit(self);
    }
    fn visit_mut(&mut self, visitor: &mut impl InputVisitorMut) {
        visitor.visit(self);
    }
}
impl<P: OutputEndpoint> Outputs for P {
    fn visit(&self, visitor: &mut impl OutputVisitor) {
        visitor.visit(self);
    }
    fn visit_mut(&mut self, visitor: &mut impl OutputVisitorMut) {
        visitor.visit(self);
    }
}
impl Inputs for () {
    fn visit(&self, _: &mut impl InputVisitor) {}
    fn visit_mut(&mut self, _: &mut impl InputVisitorMut) {}
}
impl Outputs for () {
    fn visit(&self, _: &mut impl OutputVisitor) {}
    fn visit_mut(&mut self, _: &mut impl OutputVisitorMut) {}
}
impl<A: Inputs, B: Inputs> Inputs for (A, B) {
    fn visit(&self, visitor: &mut impl InputVisitor) {
        self.0.visit(visitor);
        self.1.visit(visitor);
    }
    fn visit_mut(&mut self, visitor: &mut impl InputVisitorMut) {
        self.0.visit_mut(visitor);
        self.1.visit_mut(visitor);
    }
}
impl<A: Outputs, B: Outputs> Outputs for (A, B) {
    fn visit(&self, visitor: &mut impl OutputVisitor) {
        self.0.visit(visitor);
        self.1.visit(visitor);
    }
    fn visit_mut(&mut self, visitor: &mut impl OutputVisitorMut) {
        self.0.visit_mut(visitor);
        self.1.visit_mut(visitor);
    }
}

impl<T> Endpoint for Subscriber<'_, T> {
    type Payload = T;
    fn channel_name(&self) -> &ChannelName {
        self.channel_name()
    }
    fn transport(&self) -> TransportId {
        TransportId::NATIVE
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(Subscriber::capacity(self))
    }
}

impl<T> InputEndpoint for Subscriber<'_, T> {
    fn update(&mut self) {
        Subscriber::update(self);
    }
    fn clear(&mut self) {
        Subscriber::clear(self);
    }
    fn finish(&mut self) {
        self.finish_iteration();
    }
    fn set_waker(&mut self, wake: WakeHandle) {
        Subscriber::set_waker(self, wake);
    }
    fn is_required(&self) -> bool {
        false
    }
    fn requests_execution(&self) -> bool {
        self.requests_execution()
    }
    fn triggers_execution(&self) -> bool {
        Subscriber::triggers_execution(self)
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

/// A native optional single-message input. It consumes one prepared message per run.
pub struct Optional<P>(pub P);
impl<T> Endpoint for Optional<Subscriber<'_, T>> {
    type Payload = T;
    fn channel_name(&self) -> &ChannelName {
        self.0.channel_name()
    }
    fn transport(&self) -> TransportId {
        TransportId::NATIVE
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(self.0.capacity())
    }
}
impl<T> InputEndpoint for Optional<Subscriber<'_, T>> {
    fn update(&mut self) {
        self.0.update();
    }
    fn clear(&mut self) {
        self.0.clear();
    }
    fn finish(&mut self) {
        self.0.finish_required_iteration();
    }
    fn set_waker(&mut self, wake: WakeHandle) {
        self.0.set_waker(wake);
    }
    fn is_required(&self) -> bool {
        false
    }
    fn requests_execution(&self) -> bool {
        self.0.requests_execution()
    }
    fn triggers_execution(&self) -> bool {
        self.0.triggers_execution()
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

/// A native input whose prepared snapshot must contain a message before invocation.
pub struct Required<P>(pub P);
impl<T> Endpoint for Required<Subscriber<'_, T>> {
    type Payload = T;
    fn channel_name(&self) -> &ChannelName {
        self.0.channel_name()
    }
    fn transport(&self) -> TransportId {
        TransportId::NATIVE
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(self.0.capacity())
    }
}
impl<T> InputEndpoint for Required<Subscriber<'_, T>> {
    fn update(&mut self) {
        self.0.update();
    }
    fn clear(&mut self) {
        self.0.clear();
    }
    fn finish(&mut self) {
        self.0.finish_required_iteration();
    }
    fn set_waker(&mut self, wake: WakeHandle) {
        self.0.set_waker(wake);
    }
    fn is_required(&self) -> bool {
        true
    }
    fn set_required_waker(
        &mut self,
        wake: WakeHandle,
        tracker: Arc<CallbackReadiness>,
        slot: usize,
    ) {
        self.0.set_required_waker(wake, tracker, slot);
    }
    fn requests_execution(&self) -> bool {
        self.0.requests_execution()
    }
    fn triggers_execution(&self) -> bool {
        self.0.triggers_execution()
    }
    fn required_ready(&self) -> bool {
        !self.0.is_empty()
    }
    fn required_available(&self) -> bool {
        self.0.has_pending()
    }
    fn required_pending_len(&self) -> Option<usize> {
        Some(self.0.pending_len())
    }
    fn input_snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_> {
        let prepared_len = self.0.reader_len();
        let pending_len = self.0.pending_len();
        ReadinessSnapshot {
            input_index,
            channel: self.0.channel_name(),
            required: self.is_required(),
            trigger: self.triggers_execution(),
            ready: self.required_ready(),
            available: self.required_available(),
            prepared_len,
            pending_len,
            min_count: Some(1),
        }
    }
    fn visit_headers(&self, visit: impl FnMut(MessageHeader)) {
        self.0.visit_front_header(visit);
    }
}

/// A native input whose prepared snapshot must contain at least `min_count` messages.
pub struct RequiredSpanEndpoint<P> {
    subscriber: P,
    min_count: usize,
}

impl<'graph_storage, T> RequiredSpanEndpoint<Subscriber<'graph_storage, T>> {
    pub fn new(subscriber: Subscriber<'graph_storage, T>, min_count: usize) -> Self {
        assert!(min_count > 0, "required span min_count must be positive");
        assert!(
            min_count <= subscriber.capacity(),
            "required span min_count exceeds subscriber capacity"
        );
        Self {
            subscriber,
            min_count,
        }
    }

    pub fn subscriber(&self) -> &Subscriber<'graph_storage, T> {
        &self.subscriber
    }

    pub fn min_count(&self) -> usize {
        self.min_count
    }
}

impl<T> Endpoint for RequiredSpanEndpoint<Subscriber<'_, T>> {
    type Payload = T;
    fn channel_name(&self) -> &ChannelName {
        self.subscriber.channel_name()
    }
    fn transport(&self) -> TransportId {
        TransportId::NATIVE
    }
    fn publisher_index(&self) -> Option<u32> {
        None
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(self.subscriber.capacity())
    }
}
impl<T> InputEndpoint for RequiredSpanEndpoint<Subscriber<'_, T>> {
    fn update(&mut self) {
        self.subscriber.update();
    }
    fn clear(&mut self) {
        self.subscriber.clear();
    }
    fn finish(&mut self) {
        self.subscriber.finish_iteration();
    }
    fn set_waker(&mut self, wake: WakeHandle) {
        self.subscriber.set_waker(wake);
    }
    fn is_required(&self) -> bool {
        true
    }
    fn set_required_waker(
        &mut self,
        wake: WakeHandle,
        tracker: Arc<CallbackReadiness>,
        slot: usize,
    ) {
        self.subscriber.set_required_waker(wake, tracker, slot);
    }
    fn requests_execution(&self) -> bool {
        self.subscriber.requests_execution()
    }
    fn triggers_execution(&self) -> bool {
        self.subscriber.triggers_execution()
    }
    fn required_ready(&self) -> bool {
        self.subscriber.reader_len() >= self.min_count
    }
    fn required_available(&self) -> bool {
        self.subscriber.pending_len() >= self.min_count
    }
    fn required_pending_len(&self) -> Option<usize> {
        Some(self.subscriber.pending_len())
    }
    fn input_snapshot(&self, input_index: usize) -> ReadinessSnapshot<'_> {
        let prepared_len = self.subscriber.reader_len();
        let pending_len = self.subscriber.pending_len();
        ReadinessSnapshot {
            input_index,
            channel: self.subscriber.channel_name(),
            required: self.is_required(),
            trigger: self.triggers_execution(),
            ready: self.required_ready(),
            available: self.required_available(),
            prepared_len,
            pending_len,
            min_count: Some(self.min_count),
        }
    }
    fn visit_headers(&self, visit: impl FnMut(MessageHeader)) {
        self.subscriber.visit_headers(visit);
    }
}
impl<T> Endpoint for Publisher<'_, T> {
    type Payload = T;
    fn channel_name(&self) -> &ChannelName {
        self.channel_name()
    }
    fn transport(&self) -> TransportId {
        TransportId::NATIVE
    }
    fn publisher_index(&self) -> Option<u32> {
        Some(self.publisher_index())
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn capacity(&self) -> Option<usize> {
        Some(self.loan_capacity())
    }
}
impl<T> OutputEndpoint for Publisher<'_, T> {
    fn is_local(&self) -> bool {
        true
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
}
