//! iceoryx2 event endpoints, readiness registrations, and shutdown signalling.
use super::{
    publisher::OutputDelivery,
    runtime::{Iox2Runtime, transport},
};
use crate::{
    LoanError, StorageError,
    time::FrameworkTime,
    wake::{Wake, WakeHandle},
};
use iceoryx2::{
    port::{listener::Listener, notifier::Notifier},
    prelude::*,
    service::ipc_threadsafe,
};
use std::{
    cell::{RefCell, RefMut},
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Clone, Copy, Debug)]
pub struct EventRecord {
    pub event_id: EventId,
    pub count: u64,
}
pub struct Iox2EventSubscriber {
    pub(super) channel: String,
    pub(super) capacity: usize,
    pub(super) listener: Option<Listener<ipc_threadsafe::Service>>,
    pub(super) staging: Arc<base::MpscQueue<EventRecord>>,
    pub(super) read: RefCell<VecDeque<EventRecord>>,
    pub(super) wake: Option<WakeHandle>,
    pub(super) runtime: Arc<Iox2Runtime>,
}
impl Iox2EventSubscriber {
    pub fn clear(&self) {
        self.read.borrow_mut().clear();
        while self.staging.pop().is_some() {}
    }
    pub fn stage_replay(&self, event_id: usize, count: u64) -> Result<(), LoanError> {
        if count != 0 {
            if self.staging.len() >= self.capacity {
                return Err(LoanError::LoanCapacityReached);
            }
            self.staging.push(EventRecord {
                event_id: EventId::new(event_id),
                count,
            });
        }
        Ok(())
    }
    pub fn visit_records(&self, mut visit: impl FnMut(EventRecord)) {
        for record in self.read.borrow().iter() {
            visit(*record);
        }
    }
    pub fn channel_name(&self) -> &str {
        &self.channel
    }
    pub fn set_waker(&mut self, wake: WakeHandle) {
        self.wake = Some(wake);
    }
    pub fn has_pending(&self) -> bool {
        !self.staging.is_empty() || !self.read.borrow().is_empty()
    }
    pub fn update(&self) {
        let mut read = self.read.borrow_mut();
        for _ in 0..self.capacity {
            if let Some(event) = self.staging.pop() {
                if read.len() == self.capacity {
                    read.pop_front();
                }
                read.push_back(event);
            } else {
                break;
            }
        }
    }
    pub fn take_registration(&mut self) -> Option<Iox2EventRegistration<'static>> {
        Some(Iox2EventRegistration {
            observer: None,
            channel: self.channel.clone().into(),
            listener: self.listener.take()?,
            staging: self.staging.clone(),
            wake: self
                .wake
                .clone()
                .expect("executor must bind wake before taking events"),
            _runtime: self.runtime.clone(),
        })
    }
}
pub struct Iox2Event<'a> {
    read: RefMut<'a, VecDeque<EventRecord>>,
}
impl Drop for Iox2Event<'_> {
    fn drop(&mut self) {
        // A gated callback never constructs this view, so its events remain
        // available until the required inputs permit an actual invocation.
        self.read.clear();
    }
}
impl<'a> Iox2Event<'a> {
    pub fn new(subscriber: &'a Iox2EventSubscriber) -> Self {
        Self {
            read: subscriber.read.borrow_mut(),
        }
    }
    pub fn events(&self) -> impl Iterator<Item = &EventRecord> {
        self.read.iter()
    }
    pub fn count(&self) -> u64 {
        self.read
            .iter()
            .fold(0_u64, |count, record| count.saturating_add(record.count))
    }
    pub fn records(&self) -> impl Iterator<Item = (EventId, u64)> + '_ {
        self.read
            .iter()
            .map(|record| (record.event_id, record.count))
    }
}
pub struct Iox2EventRegistration<'a> {
    pub observer: Option<EventObserver<'a>>,
    pub channel: crate::channel_name::ChannelName,
    pub listener: Listener<ipc_threadsafe::Service>,
    pub staging: Arc<base::MpscQueue<EventRecord>>,
    pub wake: WakeHandle,
    _runtime: Arc<Iox2Runtime>,
}
/// Observer callback for a registration; supports `Debug` printing of its address.
#[derive(Clone)]
pub struct EventObserver<'a>(Arc<dyn Fn(FrameworkTime, EventRecord) + Send + Sync + 'a>);
impl<'a> EventObserver<'a> {
    pub fn new(f: impl Fn(FrameworkTime, EventRecord) + Send + Sync + 'a) -> Self {
        Self(Arc::new(f))
    }
}
impl<'a> core::ops::Deref for EventObserver<'a> {
    type Target = dyn Fn(FrameworkTime, EventRecord) + Send + Sync + 'a;
    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

impl core::fmt::Debug for EventObserver<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("EventObserver")
            .field(&format_args!("{:p}", &**self))
            .finish()
    }
}

/// Owned event staging state, independent of callback and arena borrows.
#[derive(Clone)]
pub struct Iox2EventTarget<'a> {
    pub channel: crate::channel_name::ChannelName,
    staging: Arc<base::MpscQueue<EventRecord>>,
    wake: WakeHandle,
    observer: Option<EventObserver<'a>>,
}
impl<'a> Iox2EventTarget<'a> {
    pub fn inject(&self, at: FrameworkTime, event_id: EventId, count: u64) {
        if count != 0 {
            let record = EventRecord { event_id, count };
            if let Some(observer) = &self.observer {
                observer(at, record);
            }
            self.staging.push(record);
            self.wake.wake();
        }
    }
}

impl core::fmt::Debug for Iox2EventTarget<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Iox2EventTarget")
            .field("channel", &self.channel)
            .field("staging", &self.staging)
            .field("wake", &format_args!("{:p}", self.wake))
            .field("observer", &self.observer)
            .finish()
    }
}

impl<'a> Iox2EventRegistration<'a> {
    pub fn target(&self) -> Iox2EventTarget<'a> {
        Iox2EventTarget {
            channel: self.channel.clone(),
            staging: self.staging.clone(),
            wake: self.wake.clone(),
            observer: self.observer.clone(),
        }
    }
}

/// Match received event endpoints to registrations before executor-specific dispatch.
pub fn event_targets<'a>(
    events: &[Iox2EventRegistration<'a>],
    endpoints: Option<Vec<crate::execution_log_schema::EndpointDescriptor>>,
) -> Result<std::collections::BTreeMap<usize, Iox2EventTarget<'a>>, String> {
    use crate::execution_log_schema::{Direction, Transport};
    let mut targets = std::collections::BTreeMap::new();
    if let Some(endpoints) = endpoints {
        let endpoints: Vec<_> = endpoints
            .into_iter()
            .filter(|endpoint| {
                endpoint.direction == Direction::Received
                    && endpoint.transport == Transport::Iox2Event
            })
            .collect();
        if endpoints.len() != events.len()
            || endpoints
                .iter()
                .zip(events)
                .any(|(endpoint, event)| endpoint.channel != event.channel)
        {
            return Err("event registrations do not match endpoint metadata".into());
        }
        for (endpoint, event) in endpoints.into_iter().zip(events) {
            if targets.insert(endpoint.ordinal, event.target()).is_some() {
                return Err("duplicate event ordinal".into());
            }
        }
    }
    Ok(targets)
}

pub struct Iox2Notifier {
    pub(super) channel: String,
    pub(super) port: Notifier<ipc_threadsafe::Service>,
    pub(super) pending: bool,
    pub(super) event_id: usize,
    pub(super) delivery: OutputDelivery,
    pub(super) _runtime: Arc<Iox2Runtime>,
}
impl Iox2Notifier {
    pub fn delivery(&self) -> OutputDelivery {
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
    pub fn flush(&mut self, _timestamp: FrameworkTime) {
        if core::mem::take(&mut self.pending) && self.delivery == OutputDelivery::Transport {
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
        // no-op, shutdown gets ready/notified once
    }
}
