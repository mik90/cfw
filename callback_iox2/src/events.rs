//! iceoryx2 event notifications delivered as ordinary native messages.
//!
//! Each iceoryx2 event channel is mirrored onto a native channel carrying
//! [`EventRecord`] values. A single listener per event channel feeds that mirror,
//! and callback inputs subscribe to the mirror like any other native input. This
//! keeps notification delivery out of the executors: logging, replay and
//! simulation only need to know about native channels.
use super::runtime::{Iox2Runtime, transport};
use callback::{
    ChannelName, Endpoint, InputEndpoint, Publisher, ReadinessSnapshot, StorageError, Subscriber,
    execution_log_schema::TransportId,
    loggable::{DeserializeError, Loggable, SerializeError, Write},
    wake::{Wake, WakeHandle},
};
use iceoryx2::{
    port::{listener::Listener, notifier::Notifier},
    prelude::*,
    service::ipc_threadsafe,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Suffix appended to an iceoryx2 event channel name to name its native mirror.
///
/// This suffix is reserved: user-declared channels should not end with it.
const EVENT_MIRROR_SUFFIX: &str = "__events";

/// Name of the native channel carrying the notifications of `channel`.
pub fn event_mirror_channel(channel: &str) -> ChannelName {
    ChannelName::new(format!("{channel}{EVENT_MIRROR_SUFFIX}"))
}

/// One observed iceoryx2 notification, as carried by a mirror channel.
///
/// The mirror message header's `published_at` records when the notification was
/// observed, so replay and logging keep the notification time without a field
/// here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventRecord {
    pub event_id: EventId,
    pub count: u64,
}

impl Loggable for EventRecord {
    type Context<'a> = ();

    fn serialize(&self, writer: &mut dyn Write) -> Result<(), SerializeError> {
        writer.write_all(&(self.event_id.as_value() as u64).to_le_bytes())?;
        writer.write_all(&self.count.to_le_bytes())?;
        Ok(())
    }

    fn deserialize_with_ctx<'a>(bytes: &[u8], _: ()) -> Result<Self, DeserializeError>
    where
        Self: 'a,
    {
        if bytes.len() != 16 {
            return Err(format!("event record must be 16 bytes, got {}", bytes.len()).into());
        }
        let event_id = u64::from_le_bytes(bytes[..8].try_into().expect("slice length checked"));
        let count = u64::from_le_bytes(bytes[8..].try_into().expect("slice length checked"));
        Ok(Self {
            event_id: EventId::new(event_id as usize),
            count,
        })
    }
}

/// A callback input consuming notifications from one iceoryx2 event channel.
pub struct Iox2EventSubscriber<'graph_storage> {
    pub(super) subscriber: Subscriber<'graph_storage, EventRecord>,
}

impl<'graph_storage> Iox2EventSubscriber<'graph_storage> {
    pub fn new(subscriber: Subscriber<'graph_storage, EventRecord>) -> Self {
        Self { subscriber }
    }

    pub fn channel_name(&self) -> &str {
        self.subscriber.channel_name()
    }

    pub fn has_pending(&self) -> bool {
        self.subscriber.has_pending()
    }

    /// Move pending notifications into the prepared read buffer.
    pub fn update(&self) {
        self.subscriber.update();
    }

    pub fn clear(&self) {
        self.subscriber.clear();
    }

    pub fn visit_records(&self, mut visit: impl FnMut(EventRecord)) {
        for message in self.subscriber.input_readonly().inputs() {
            visit(message.message);
        }
    }
}

impl Endpoint for Iox2EventSubscriber<'_> {
    type Payload = EventRecord;

    fn channel_name(&self) -> &str {
        self.subscriber.channel_name()
    }

    fn transport(&self) -> TransportId {
        TransportId::NATIVE
    }

    fn publisher_index(&self) -> Option<u32> {
        None
    }
}

impl InputEndpoint for Iox2EventSubscriber<'_> {
    fn update(&mut self) {
        Iox2EventSubscriber::update(self);
    }

    fn clear(&mut self) {
        Iox2EventSubscriber::clear(self);
    }

    fn finish(&mut self) {
        self.subscriber.finish_iteration();
    }

    fn set_waker(&mut self, wake: WakeHandle) {
        self.subscriber.set_waker(wake);
    }

    fn is_required(&self) -> bool {
        false
    }

    fn requests_execution(&self) -> bool {
        self.subscriber.has_pending()
    }

    fn triggers_execution(&self) -> bool {
        true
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
        let prepared_len = self.subscriber.reader_len();
        let pending_len = self.subscriber.pending_len();
        ReadinessSnapshot {
            input_index,
            channel: self.subscriber.channel_name(),
            required: self.is_required(),
            trigger: self.triggers_execution(),
            ready: prepared_len > 0,
            available: pending_len > 0,
            prepared_len,
            pending_len,
            min_count: None,
        }
    }

    fn visit_headers(&self, visit: impl FnMut(callback::message::MessageHeader)) {
        self.subscriber.visit_headers(visit);
    }
}

/// Read-only view over the notifications prepared for one invocation.
pub struct Iox2Event<'input, 'graph_storage> {
    input: callback::Input<'input, 'graph_storage, EventRecord>,
}

impl<'input, 'graph_storage> Iox2Event<'input, 'graph_storage> {
    pub fn new(subscriber: &'input Iox2EventSubscriber<'graph_storage>) -> Self {
        Self {
            input: subscriber.subscriber.input_readonly(),
        }
    }

    pub fn events(&self) -> impl Iterator<Item = &EventRecord> + '_ {
        self.input.inputs().map(|message| &message.message)
    }

    pub fn count(&self) -> u64 {
        self.events()
            .fold(0_u64, |count, record| count.saturating_add(record.count))
    }

    pub fn records(&self) -> impl Iterator<Item = (EventId, u64)> + '_ {
        self.events().map(|record| (record.event_id, record.count))
    }
}

/// Publishes notifications onto a mirror channel.
///
/// The graph stores this behind a trait object so that [`Iox2EventSource`] stays
/// covariant in the storage lifetime. Concrete publishers are invariant.
pub trait EventSink: Send {
    fn publish(&mut self, record: EventRecord) -> Result<(), callback::LoanError>;
    /// Publish the pending records, stamping their headers with the observation
    /// time `at`.
    fn flush(&mut self, at: callback::time::FrameworkTime);
}

impl EventSink for Publisher<'_, EventRecord> {
    fn publish(&mut self, record: EventRecord) -> Result<(), callback::LoanError> {
        Publisher::publish(self, record)
    }

    fn flush(&mut self, at: callback::time::FrameworkTime) {
        Publisher::flush(self, at);
    }
}

/// The listener and mirror sink an executor runs for one event channel.
pub struct Iox2EventSource<'graph_storage> {
    pub channel: ChannelName,
    pub mirror: ChannelName,
    pub listener: Listener<ipc_threadsafe::Service>,
    pub sink: Box<dyn EventSink + 'graph_storage>,
}

impl<'graph_storage> Iox2EventSource<'graph_storage> {
    pub fn new(
        channel: ChannelName,
        mirror: ChannelName,
        listener: Listener<ipc_threadsafe::Service>,
        publisher: Publisher<'graph_storage, EventRecord>,
    ) -> Self {
        Self {
            channel,
            mirror,
            listener,
            sink: Box::new(publisher),
        }
    }
}

impl core::fmt::Debug for Iox2EventSource<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Iox2EventSource")
            .field("channel", &self.channel)
            .field("mirror", &self.mirror)
            .finish_non_exhaustive()
    }
}

pub struct Iox2Notifier {
    pub(super) channel: String,
    pub(super) port: Notifier<ipc_threadsafe::Service>,
    pub(super) pending: bool,
    pub(super) event_id: usize,
    pub(super) delivery: super::types::OutputDelivery,
    pub(super) _runtime: Arc<Iox2Runtime>,
}

impl Iox2Notifier {
    pub fn delivery(&self) -> super::types::OutputDelivery {
        self.delivery
    }

    pub fn pending_event(&self) -> Option<EventRecord> {
        self.pending.then_some(EventRecord {
            event_id: EventId::new(self.event_id),
            count: 1,
        })
    }

    pub fn channel_name(&self) -> &str {
        &self.channel
    }

    pub fn discard_pending(&mut self) {
        self.pending = false;
    }

    pub fn flush(&mut self, _timestamp: callback::time::FrameworkTime) {
        if core::mem::take(&mut self.pending) && self.delivery == super::types::OutputDelivery::Iox2
        {
            self.port.notify().expect("iceoryx2 notification failed");
        }
    }
}

pub struct Iox2NotifyOutput<'a> {
    notifier: &'a mut Iox2Notifier,
}

impl<'a> Iox2NotifyOutput<'a> {
    pub fn new(notifier: &'a mut Iox2Notifier) -> Self {
        Self { notifier }
    }

    pub fn send(self) {
        self.notifier.pending = true;
    }
}

pub struct Iox2Shutdown {
    pub listener: Listener<ipc_threadsafe::Service>,
    pub wake: WakeHandle,
}

impl Iox2Shutdown {
    pub fn new() -> Result<Self, StorageError> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let runtime = Iox2Runtime::new()?;
        let name = ServiceName::new(&format!(
            "cfw_stop_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
        .map_err(transport)?;
        let service = runtime
            .node
            .service_builder(&name)
            .event()
            .event_id_max_value(0)
            .open_or_create()
            .map_err(transport)?;
        let listener = service.listener_builder().create().map_err(transport)?;
        let notifier = service.notifier_builder().create().map_err(transport)?;
        Ok(Self {
            listener,
            wake: Arc::new(ShutdownWake {
                notifier,
                _runtime: runtime,
            }),
        })
    }
}

struct ShutdownWake {
    notifier: Notifier<ipc_threadsafe::Service>,
    _runtime: Arc<Iox2Runtime>,
}

impl Wake for ShutdownWake {
    fn wake(&self) {
        let _ = self.notifier.notify();
    }

    fn readiness_changed(&self) {
        // Shutdown is notified once; readiness changes never apply.
    }
}
