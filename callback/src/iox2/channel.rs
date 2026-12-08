//! iceoryx2 channel configuration, planning, storage, and endpoint bindings.
use super::{
    events::{EventRecord, Iox2EventSource, Iox2Notifier},
    publisher::{Iox2Publisher, OutputDelivery},
    runtime::{Iox2Runtime, transport},
    subscriber::{Iox2ReplayInput, Iox2Subscriber},
};
use crate::{
    ChannelBindings, ChannelName, EndpointError, Publisher, StorageError, SubscriberKey,
    message::Message,
};
use iceoryx2::port::listener::Listener;
use iceoryx2::{
    prelude::*,
    service::{
        ipc_threadsafe,
        port_factory::{
            event::PortFactory as EventService, publish_subscribe::PortFactory as DataService,
        },
    },
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fmt::Debug,
    marker::PhantomData,
    sync::{Arc, Mutex, atomic::AtomicUsize},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Iox2ChannelConfig {
    pub buffer_capacity: usize,
    pub max_borrowed_samples: usize,
    pub max_publishers: usize,
    pub max_subscribers: usize,
    pub max_nodes: usize,
    pub max_listeners: usize,
    pub max_notifiers: usize,
    pub event_id_max_value: usize,
}
impl Default for Iox2ChannelConfig {
    fn default() -> Self {
        Self {
            buffer_capacity: 1024,
            max_borrowed_samples: 2048,
            max_publishers: 8,
            max_subscribers: 16,
            max_nodes: 8,
            max_listeners: 16,
            max_notifiers: 8,
            event_id_max_value: 0,
        }
    }
}

impl Iox2ChannelConfig {
    /// Raise every limit to at least the corresponding requirement.
    pub fn grow_to_cover(&mut self, required: &Self) {
        self.buffer_capacity = self.buffer_capacity.max(required.buffer_capacity);
        self.max_borrowed_samples = self.max_borrowed_samples.max(required.max_borrowed_samples);
        self.max_publishers = self.max_publishers.max(required.max_publishers);
        self.max_subscribers = self.max_subscribers.max(required.max_subscribers);
        self.max_nodes = self.max_nodes.max(required.max_nodes);
        self.max_listeners = self.max_listeners.max(required.max_listeners);
        self.max_notifiers = self.max_notifiers.max(required.max_notifiers);
        self.event_id_max_value = self.event_id_max_value.max(required.event_id_max_value);
    }

    /// Add the event-port requirements for a service sharing these limits.
    pub fn merge_event_requirements(&mut self, events: &Self) -> Result<(), StorageError> {
        self.max_listeners = self
            .max_listeners
            .checked_add(events.max_listeners)
            .ok_or(StorageError::CapacityOverflow)?;
        self.max_notifiers = self
            .max_notifiers
            .checked_add(events.max_notifiers)
            .ok_or(StorageError::CapacityOverflow)?;
        self.event_id_max_value = self.event_id_max_value.max(events.event_id_max_value);
        Ok(())
    }

    /// Every reason these limits cannot satisfy `required`.
    ///
    /// Includes per-field shortfalls and service-wide invariants.
    pub fn errors_against(&self, required: &Self) -> Result<Vec<String>, StorageError> {
        let mut errors = Vec::new();

        if self.max_listeners == 0 || self.max_notifiers == 0 {
            errors
                .push("max_listeners and max_notifiers must be positive service limits".to_owned());
        }

        for (field, configured, required) in [
            (
                "buffer_capacity",
                self.buffer_capacity,
                required.buffer_capacity,
            ),
            (
                "max_borrowed_samples",
                self.max_borrowed_samples,
                required.max_borrowed_samples,
            ),
            (
                "max_publishers",
                self.max_publishers,
                required.max_publishers,
            ),
            (
                "max_subscribers",
                self.max_subscribers,
                required.max_subscribers,
            ),
            ("max_nodes", self.max_nodes, required.max_nodes),
            ("max_listeners", self.max_listeners, required.max_listeners),
            ("max_notifiers", self.max_notifiers, required.max_notifiers),
            (
                "event_id_max_value",
                self.event_id_max_value,
                required.event_id_max_value,
            ),
        ] {
            if configured < required {
                errors.push(format!(
                    "{field} requires {required}, configured {configured}"
                ));
            }
        }

        let required_borrowed = self
            .buffer_capacity
            .checked_mul(2)
            .ok_or(StorageError::CapacityOverflow)?;
        if self.max_borrowed_samples < required_borrowed {
            errors.push("max_borrowed_samples must cover twice buffer_capacity".to_owned());
        }

        Ok(errors)
    }
}

#[derive(Clone)]
struct Key {
    channel: Arc<str>,
    index: usize,
}
pub struct Iox2PublisherKey<T>(Key, PhantomData<fn(T) -> T>);
pub struct Iox2SubscriberKey<T>(Key, PhantomData<fn(T) -> T>);
impl<T> Clone for Iox2PublisherKey<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), PhantomData)
    }
}
impl<T> Clone for Iox2SubscriberKey<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), PhantomData)
    }
}
impl<T> Iox2PublisherKey<T> {
    /// Index within the channel's publisher declarations.
    pub fn index(&self) -> usize {
        self.0.index
    }
}
impl<T> Iox2SubscriberKey<T> {
    /// Index within the channel's subscriber declarations.
    pub fn index(&self) -> usize {
        self.0.index
    }
}
/// A low-level listener declaration, used by direct iceoryx2 plans and tests.
#[derive(Clone)]
pub struct Iox2ListenerKey(Key);
/// A graph-level event input: a native mirror subscriber plus its event channel.
#[derive(Clone)]
pub struct Iox2EventKey {
    channel: ChannelName,
    subscriber: SubscriberKey<EventRecord>,
}
#[derive(Clone)]
pub struct Iox2NotifierKey(Key);
impl Iox2ListenerKey {
    pub fn index(&self) -> usize {
        self.0.index
    }
}
impl Iox2EventKey {
    pub fn new(channel: ChannelName, subscriber: SubscriberKey<EventRecord>) -> Self {
        Self {
            channel,
            subscriber,
        }
    }
    pub fn channel(&self) -> &ChannelName {
        &self.channel
    }
    pub(crate) fn subscriber(&self) -> &SubscriberKey<EventRecord> {
        &self.subscriber
    }
}
impl Iox2NotifierKey {
    pub fn index(&self) -> usize {
        self.0.index
    }
}

/// Notification accompanying each committed data sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Iox2Notification {
    Silent,
    /// Event with ID
    Event(usize),
}

struct PublisherSpec {
    capacity: usize,
    notification: Iox2Notification,
}

struct SubscriberSpec {
    capacity: usize,
    keep_across_runs: bool,
    sources: Option<Vec<u32>>,
}

/// One IPC channel, with data and optional event-trigger endpoints.
pub struct Iox2ChannelPlan<T> {
    name: Arc<str>,
    runtime: Arc<Iox2Runtime>,
    config: Iox2ChannelConfig,
    publishers: Vec<PublisherSpec>,
    subscribers: Vec<SubscriberSpec>,
    events: Vec<usize>,
    notifiers: Vec<usize>,
    payload: PhantomData<fn(T) -> T>,
}
impl<T> Iox2ChannelPlan<T> {
    pub fn topology(&self) -> crate::channel::ChannelTopology {
        crate::channel::ChannelTopology {
            forwarding_retention_per_publisher: 0,
            name: crate::ChannelName::new(&*self.name),
            payload_type: core::any::type_name::<T>(),
            transport: crate::execution_log_schema::Transport::Iox2Data,
            publishers: self
                .publishers
                .iter()
                .map(|endpoint| endpoint.capacity)
                .collect(),
            subscribers: self
                .subscribers
                .iter()
                .map(|subscriber| subscriber.capacity)
                .collect(),
            sources: self
                .subscribers
                .iter()
                .map(|subscriber| {
                    subscriber
                        .sources
                        .as_ref()
                        .map(|ids| ids.iter().map(|id| *id as usize).collect())
                })
                .collect(),
        }
    }
    pub fn config(&self) -> &Iox2ChannelConfig {
        &self.config
    }
    pub fn set_config(&mut self, config: Iox2ChannelConfig) {
        self.config = config;
    }
    /// Minimum local service limits from the completed endpoint declarations.
    pub fn required_config(&self) -> Result<Iox2ChannelConfig, StorageError> {
        let buffer_capacity = self
            .subscribers
            .iter()
            .map(|subscriber| subscriber.capacity)
            .max()
            .unwrap_or(1);
        let event_ids = self.publishers.iter().filter_map(|p| match p.notification {
            Iox2Notification::Silent => None,
            Iox2Notification::Event(id) => Some(id),
        });
        Ok(Iox2ChannelConfig {
            buffer_capacity,
            max_borrowed_samples: buffer_capacity
                .checked_mul(2)
                .ok_or(StorageError::CapacityOverflow)?,
            max_publishers: self.publishers.len().max(1),
            max_subscribers: self.subscribers.len().max(1),
            max_nodes: 1,
            max_listeners: self.events.len(),
            max_notifiers: self
                .publishers
                .iter()
                .filter(|p| matches!(p.notification, Iox2Notification::Event(_)))
                .count()
                .checked_add(self.notifiers.len())
                .ok_or(StorageError::CapacityOverflow)?,
            event_id_max_value: event_ids
                .chain(self.notifiers.iter().copied())
                .max()
                .unwrap_or(0),
        })
    }
    /// Look up an existing publisher declaration. Panics for an invalid index.
    pub fn publisher_key(&self, index: usize) -> Iox2PublisherKey<T> {
        assert!(index < self.publishers.len());
        Iox2PublisherKey(
            Key {
                channel: self.name.clone(),
                index,
            },
            PhantomData,
        )
    }
    /// Look up an existing subscriber declaration. Panics for an invalid index.
    pub fn subscriber_key(&self, index: usize) -> Iox2SubscriberKey<T> {
        assert!(index < self.subscribers.len());
        Iox2SubscriberKey(
            Key {
                channel: self.name.clone(),
                index,
            },
            PhantomData,
        )
    }
    pub fn new(name: impl Into<String>, runtime: &Arc<Iox2Runtime>) -> Self {
        Self {
            name: name.into().into(),
            runtime: runtime.clone(),
            config: Iox2ChannelConfig::default(),
            publishers: Vec::new(),
            subscribers: Vec::new(),
            events: Vec::new(),
            notifiers: Vec::new(),
            payload: PhantomData,
        }
    }
    pub fn with_config(mut self, config: Iox2ChannelConfig) -> Self {
        self.config = config;
        self
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn publisher(&mut self, capacity: usize) -> Iox2PublisherKey<T> {
        self.publisher_with_notification(capacity, Iox2Notification::Event(0))
    }
    /// Event IDs must fit the channel's configured event_id_max_value.
    pub fn publisher_with_notification(
        &mut self,
        capacity: usize,
        notification: Iox2Notification,
    ) -> Iox2PublisherKey<T> {
        let index = self.publishers.len();
        self.publishers.push(PublisherSpec {
            capacity,
            notification,
        });
        Iox2PublisherKey(
            Key {
                channel: self.name.clone(),
                index,
            },
            PhantomData,
        )
    }
    /// Configure a declared publisher before allocating storage (including keys
    /// obtained from a generated callback declaration).
    pub fn set_publisher_notification(
        &mut self,
        key: &Iox2PublisherKey<T>,
        notification: Iox2Notification,
    ) -> Result<(), EndpointError> {
        if self.name != key.0.channel {
            return Err(EndpointError::WrongChannel);
        }
        self.publishers
            .get_mut(key.0.index)
            .ok_or(EndpointError::InvalidIndex(key.0.index))?
            .notification = notification;
        Ok(())
    }
    pub fn subscriber(&mut self, capacity: usize) -> Iox2SubscriberKey<T> {
        self.subscriber_with_keep(capacity, true)
    }
    /// Declare a data subscriber with explicit retention across callback runs.
    pub fn subscriber_with_keep(
        &mut self,
        capacity: usize,
        keep_across_runs: bool,
    ) -> Iox2SubscriberKey<T> {
        let index = self.subscribers.len();
        self.subscribers.push(SubscriberSpec {
            capacity,
            keep_across_runs,
            sources: None,
        });
        Iox2SubscriberKey(
            Key {
                channel: self.name.clone(),
                index,
            },
            PhantomData,
        )
    }
    /// Filter publications by plan-local publisher identity before retention.
    pub fn restrict_subscriber_sources(
        &mut self,
        subscriber: &Iox2SubscriberKey<T>,
        publishers: &[Iox2PublisherKey<T>],
    ) -> Result<(), EndpointError> {
        if subscriber.0.channel != self.name
            || publishers.iter().any(|key| key.0.channel != self.name)
        {
            return Err(EndpointError::WrongChannel);
        }
        for key in publishers {
            if key.0.index >= self.publishers.len() {
                return Err(EndpointError::InvalidIndex(key.0.index));
            }
        }
        self.subscribers
            .get_mut(subscriber.0.index)
            .ok_or(EndpointError::InvalidIndex(subscriber.0.index))?
            .sources = Some(publishers.iter().map(|key| key.0.index as u32).collect());
        Ok(())
    }
    /// Declare one event listener for this channel. Graph-level event inputs use
    /// the single listener per channel and a native mirror channel instead.
    pub fn listener(&mut self) -> Iox2ListenerKey {
        let index = self.events.len();
        self.events.push(1);
        Iox2ListenerKey(Key {
            channel: self.name.clone(),
            index,
        })
    }
    pub fn notifier(&mut self) -> Iox2NotifierKey {
        self.notifier_with_id(0)
    }
    pub fn notifier_with_id(&mut self, event_id: usize) -> Iox2NotifierKey {
        let index = self.notifiers.len();
        self.notifiers.push(event_id);
        Iox2NotifierKey(Key {
            channel: self.name.clone(),
            index,
        })
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2ChannelPlan<T> {
    pub fn validate(&self) -> Result<(), StorageError> {
        u32::try_from(self.publishers.len()).map_err(|_| StorageError::CapacityOverflow)?;
        for publisher in &self.publishers {
            u32::try_from(publisher.capacity).map_err(|_| StorageError::CapacityOverflow)?;
        }
        if self
            .publishers
            .iter()
            .map(|publisher| publisher.capacity)
            .chain(
                self.subscribers
                    .iter()
                    .map(|subscriber| subscriber.capacity),
            )
            .chain(self.events.iter().copied())
            .any(|capacity| capacity == 0)
        {
            return Err(transport(format!(
                "endpoint capacities must be positive on '{}'",
                self.name
            )));
        }

        let required = self.required_config()?;
        let problems = self.config.errors_against(&required)?;
        if !problems.is_empty() {
            return Err(transport(format!(
                "invalid endpoint/service capacities on '{}': {}",
                self.name,
                problems.join(", ")
            )));
        }
        Ok(())
    }
    /// Validate endpoint and service requirements before opening any IPC service.
    pub fn allocate(self) -> Result<Iox2ChannelStorage<T>, StorageError> {
        self.validate()?;
        let name = ServiceName::new(&self.name).map_err(transport)?;
        let data = if self.publishers.is_empty() && self.subscribers.is_empty() {
            None
        } else {
            Some(
                self.runtime
                    .node
                    .service_builder(&name)
                    .publish_subscribe::<Message<T>>()
                    .subscriber_max_buffer_size(self.config.buffer_capacity)
                    .subscriber_max_borrowed_samples(self.config.max_borrowed_samples)
                    .history_size(0)
                    .enable_safe_overflow(true)
                    .max_publishers(self.config.max_publishers)
                    .max_subscribers(self.config.max_subscribers)
                    .max_nodes(self.config.max_nodes)
                    .open_or_create()
                    .map_err(|error| {
                        transport(format!(
                            "IPC data service '{}', requested {:?}: {error:?}",
                            self.name, self.config
                        ))
                    })?,
            )
        };
        let event = self
            .runtime
            .node
            .service_builder(&name)
            .event()
            .max_listeners(self.config.max_listeners)
            .max_notifiers(self.config.max_notifiers)
            .max_nodes(self.config.max_nodes)
            .event_id_max_value(self.config.event_id_max_value)
            .open_or_create()
            .map_err(|error| {
                transport(format!(
                    "IPC event service '{}', requested {:?}: {error:?}",
                    self.name, self.config
                ))
            })?;
        Ok(Iox2ChannelStorage {
            plan: self,
            data,
            event,
        })
    }
}

pub struct Iox2ChannelStorage<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    data: Option<DataService<ipc_threadsafe::Service, Message<T>, ()>>,
    event: EventService<ipc_threadsafe::Service>,
    // Keep the node alive until both service factories have been released.
    plan: Iox2ChannelPlan<T>,
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2ChannelStorage<T> {
    pub fn name(&self) -> &str {
        self.plan.name()
    }
    pub fn bind(&self) -> Result<Iox2Bindings<T>, StorageError> {
        self.bind_with_delivery(OutputDelivery::Transport)
    }

    /// Bind outputs with their delivery policy fixed before callbacks take ownership.
    pub fn bind_with_delivery(
        &self,
        delivery: OutputDelivery,
    ) -> Result<Iox2Bindings<T>, StorageError> {
        let mut publishers = Vec::new();
        for (index, spec) in self.plan.publishers.iter().enumerate() {
            let capacity = spec.capacity;
            publishers.push(RefCell::new(Some(Iox2Publisher {
                channel: self.plan.name.to_string(),
                publisher_index: u32::try_from(index).map_err(transport)?,
                capacity,
                port: self
                    .data
                    .as_ref()
                    .expect("publisher has a data service")
                    .publisher_builder()
                    .max_loaned_samples(capacity)
                    .create()
                    .map_err(transport)?,
                notifier: match spec.notification {
                    Iox2Notification::Silent => None,
                    Iox2Notification::Event(id) => Some(
                        self.event
                            .notifier_builder()
                            .default_event_id(EventId::new(id))
                            .create()
                            .map_err(transport)?,
                    ),
                },
                pending: Vec::with_capacity(capacity),
                observers: Vec::new(),
                delivery,
                runtime: self.plan.runtime.clone(),
            })));
        }
        let mut subscribers = Vec::new();
        for subscriber in &self.plan.subscribers {
            let capacity = subscriber.capacity;
            subscribers.push(RefCell::new(Some(Iox2Subscriber {
                channel: self.plan.name.to_string(),
                capacity,
                keep_across_runs: subscriber.keep_across_runs,
                port: self
                    .data
                    .as_ref()
                    .expect("subscriber has a data service")
                    .subscriber_builder()
                    .buffer_size(capacity)
                    .create()
                    .map_err(transport)?,
                read: RefCell::new(VecDeque::with_capacity(capacity)),
                receive_errors: AtomicUsize::new(0),
                replay: None,
                sources: subscriber.sources.clone(),
                _runtime: self.plan.runtime.clone(),
            })));
        }
        let mut listeners = Vec::new();
        for _ in &self.plan.events {
            listeners.push(RefCell::new(Some(
                self.event.listener_builder().create().map_err(transport)?,
            )));
        }
        let mut notifiers = Vec::new();
        for &id in &self.plan.notifiers {
            notifiers.push(RefCell::new(Some(Iox2Notifier {
                channel: self.plan.name.to_string(),
                pending: false,
                event_id: id,
                delivery,
                port: self
                    .event
                    .notifier_builder()
                    .default_event_id(EventId::new(id))
                    .create()
                    .map_err(transport)?,
                _runtime: self.plan.runtime.clone(),
            })));
        }
        Ok(Iox2Bindings {
            channel: self.plan.name.clone(),
            publishers,
            subscribers,
            listeners,
            notifiers,
        })
    }
}

pub struct Iox2Bindings<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    channel: Arc<str>,
    publishers: Vec<RefCell<Option<Iox2Publisher<T>>>>,
    subscribers: Vec<RefCell<Option<Iox2Subscriber<T>>>>,
    listeners: Vec<RefCell<Option<Listener<ipc_threadsafe::Service>>>>,
    notifiers: Vec<RefCell<Option<Iox2Notifier>>>,
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2Bindings<T> {
    /// Configure an output slot before it is consumed by a callback binding.
    pub fn set_output_delivery(
        &self,
        index: usize,
        notifier: bool,
        delivery: OutputDelivery,
    ) -> Result<(), EndpointError> {
        if notifier {
            self.notifiers
                .get(index)
                .ok_or(EndpointError::InvalidIndex(index))?
                .borrow_mut()
                .as_mut()
                .ok_or(EndpointError::AlreadyTaken)?
                .delivery = delivery;
        } else {
            self.publishers
                .get(index)
                .ok_or(EndpointError::InvalidIndex(index))?
                .borrow_mut()
                .as_mut()
                .ok_or(EndpointError::AlreadyTaken)?
                .delivery = delivery;
        }
        Ok(())
    }
    pub fn configure_publisher<R>(
        &self,
        key: &Iox2PublisherKey<T>,
        configure: impl FnOnce(&mut Iox2Publisher<T>) -> R,
    ) -> Result<R, EndpointError> {
        if self.channel != key.0.channel {
            return Err(EndpointError::WrongChannel);
        }
        let mut slot = self
            .publishers
            .get(key.0.index)
            .ok_or(EndpointError::InvalidIndex(key.0.index))?
            .borrow_mut();
        Ok(configure(slot.as_mut().ok_or(EndpointError::AlreadyTaken)?))
    }
    pub fn replay_input(
        &self,
        key: &Iox2SubscriberKey<T>,
    ) -> Result<Iox2ReplayInput<T>, EndpointError> {
        if self.channel != key.0.channel {
            return Err(EndpointError::WrongChannel);
        }
        let mut slot = self
            .subscribers
            .get(key.0.index)
            .ok_or(EndpointError::InvalidIndex(key.0.index))?
            .borrow_mut();
        let subscriber = slot.as_mut().ok_or(EndpointError::AlreadyTaken)?;
        if subscriber.replay.is_some() {
            return Err(EndpointError::AlreadyTaken);
        }
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        subscriber.replay = Some(queue.clone());
        Ok(Iox2ReplayInput {
            channel: self.channel.to_string(),
            capacity: subscriber.capacity,
            queue,
        })
    }
    pub fn take_publisher(
        &self,
        key: &Iox2PublisherKey<T>,
    ) -> Result<Iox2Publisher<T>, EndpointError> {
        if self.channel != key.0.channel {
            return Err(EndpointError::WrongChannel);
        }
        self.publishers
            .get(key.0.index)
            .ok_or(EndpointError::InvalidIndex(key.0.index))?
            .borrow_mut()
            .take()
            .ok_or(EndpointError::AlreadyTaken)
    }
    pub fn take_subscriber(
        &self,
        key: &Iox2SubscriberKey<T>,
    ) -> Result<Iox2Subscriber<T>, EndpointError> {
        if self.channel != key.0.channel {
            return Err(EndpointError::WrongChannel);
        }
        self.subscribers
            .get(key.0.index)
            .ok_or(EndpointError::InvalidIndex(key.0.index))?
            .borrow_mut()
            .take()
            .ok_or(EndpointError::AlreadyTaken)
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2Bindings<T> {
    pub fn take_notifier(&self, key: &Iox2NotifierKey) -> Result<Iox2Notifier, EndpointError> {
        if self.channel != key.0.channel {
            return Err(EndpointError::WrongChannel);
        }
        self.notifiers
            .get(key.0.index)
            .ok_or(EndpointError::InvalidIndex(key.0.index))?
            .borrow_mut()
            .take()
            .ok_or(EndpointError::AlreadyTaken)
    }

    /// Take the listener declared by [`Iox2ChannelPlan::listener`].
    pub fn take_listener(
        &self,
        key: &Iox2ListenerKey,
    ) -> Result<Listener<ipc_threadsafe::Service>, EndpointError> {
        if self.channel != key.0.channel {
            return Err(EndpointError::WrongChannel);
        }
        self.listeners
            .get(key.0.index)
            .ok_or(EndpointError::InvalidIndex(key.0.index))?
            .borrow_mut()
            .take()
            .ok_or(EndpointError::AlreadyTaken)
    }
}

/// Bound event channel: the iceoryx2 listener/notifiers and the native mirror.
///
/// Generated callbacks and the live executor both receive this handle. Callbacks
/// take mirrored subscribers and notifiers; the executor takes the listener and
/// the mirror publisher.
pub struct Iox2EventBindings<'bind, 'graph_storage> {
    service: &'bind Iox2Bindings<()>,
    /// Present only when the channel has notification consumers.
    mirror: Option<&'bind ChannelBindings<'graph_storage, EventRecord>>,
}

impl<'bind, 'graph_storage> Iox2EventBindings<'bind, 'graph_storage> {
    pub fn new(
        service: &'bind Iox2Bindings<()>,
        mirror: Option<&'bind ChannelBindings<'graph_storage, EventRecord>>,
    ) -> Self {
        Self { service, mirror }
    }

    fn mirror(&self) -> Result<&'bind ChannelBindings<'graph_storage, EventRecord>, EndpointError> {
        self.mirror.ok_or(EndpointError::WrongChannel)
    }

    pub fn take_event(
        &self,
        key: &Iox2EventKey,
    ) -> Result<super::events::Iox2EventSubscriber<'graph_storage>, EndpointError> {
        Ok(super::events::Iox2EventSubscriber::new(
            self.mirror()?.take_subscriber(key.subscriber())?,
        ))
    }

    pub fn take_notifier(&self, key: &Iox2NotifierKey) -> Result<Iox2Notifier, EndpointError> {
        self.service.take_notifier(key)
    }

    /// Take the single iceoryx2 listener feeding the mirror channel.
    pub fn take_listener(&self) -> Result<Listener<ipc_threadsafe::Service>, EndpointError> {
        let mut slot = self
            .service
            .listeners
            .first()
            .ok_or(EndpointError::InvalidIndex(0))?
            .borrow_mut();
        slot.take().ok_or(EndpointError::AlreadyTaken)
    }

    /// Take the mirror publisher reserved for the executor by the graph plan.
    pub fn take_publisher(&self) -> Result<Publisher<'graph_storage, EventRecord>, EndpointError> {
        self.mirror()?.take_publisher_at(0)
    }

    /// Build the live executor source for this event channel.
    pub fn take_source(
        &self,
        channel: ChannelName,
    ) -> Result<Iox2EventSource<'graph_storage>, EndpointError> {
        Ok(Iox2EventSource::new(
            channel,
            self.mirror()?.channel_name().clone(),
            self.take_listener()?,
            self.take_publisher()?,
        ))
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    #[test]
    fn ipc_keys_check_names_and_all_four_endpoint_indices_without_transport_io() {
        let bindings = Iox2Bindings::<u64> {
            channel: Arc::from("channel"),
            publishers: vec![],
            subscribers: vec![],
            listeners: vec![],
            notifiers: vec![],
        };
        for (name, expected) in [
            ("channel", EndpointError::InvalidIndex(3)),
            ("other", EndpointError::WrongChannel),
        ] {
            let key = || Key {
                channel: Arc::from(name),
                index: 3,
            };
            assert!(
                matches!(bindings.take_publisher(&Iox2PublisherKey(key(), PhantomData)), Err(error) if error == expected)
            );
            assert!(
                matches!(bindings.take_subscriber(&Iox2SubscriberKey(key(), PhantomData)), Err(error) if error == expected)
            );
            assert!(
                matches!(bindings.take_listener(&Iox2ListenerKey(key())), Err(error) if error == expected)
            );
            assert!(
                matches!(bindings.take_notifier(&Iox2NotifierKey(key())), Err(error) if error == expected)
            );
        }
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    fn required_config() -> Iox2ChannelConfig {
        Iox2ChannelConfig {
            buffer_capacity: 2048,
            max_borrowed_samples: 4096,
            max_publishers: 20,
            max_subscribers: 30,
            max_nodes: 16,
            max_listeners: 32,
            max_notifiers: 24,
            event_id_max_value: 7,
        }
    }

    #[test]
    fn grow_to_cover_raises_every_limit() {
        let required = required_config();
        let mut limits = Iox2ChannelConfig::default();
        limits.grow_to_cover(&required);
        assert_eq!(limits, required);
    }

    #[test]
    fn grow_to_cover_preserves_larger_limits() {
        let mut limits = Iox2ChannelConfig {
            max_publishers: 100,
            ..Iox2ChannelConfig::default()
        };
        limits.grow_to_cover(&required_config());
        assert_eq!(limits.max_publishers, 100);
        assert_eq!(limits.buffer_capacity, 2048);
    }

    #[test]
    fn errors_against_reports_shortfalls_and_service_invariants() {
        let required = required_config();
        let limits = Iox2ChannelConfig {
            buffer_capacity: 4096,
            max_borrowed_samples: 1024,
            max_listeners: 0,
            max_notifiers: 0,
            ..Iox2ChannelConfig::default()
        };
        let errors = limits.errors_against(&required).unwrap();

        assert!(errors.iter().any(|error| {
            error == "max_listeners and max_notifiers must be positive service limits"
        }));
        assert!(
            errors
                .iter()
                .any(|error| { error == "max_borrowed_samples requires 4096, configured 1024" })
        );
        assert!(
            errors
                .iter()
                .any(|error| { error == "max_listeners requires 32, configured 0" })
        );
        assert!(
            errors
                .iter()
                .any(|error| error == "max_borrowed_samples must cover twice buffer_capacity")
        );
        assert!(
            errors
                .iter()
                .all(|error| !error.starts_with("buffer_capacity"))
        );
    }

    #[test]
    fn grown_limits_have_no_errors() {
        let required = required_config();
        let mut limits = Iox2ChannelConfig::default();
        limits.grow_to_cover(&required);
        assert!(limits.errors_against(&required).unwrap().is_empty());
    }

    #[test]
    fn merge_event_requirements_adds_ports_and_maxes_event_ids() {
        let events = Iox2ChannelConfig {
            max_listeners: 4,
            max_notifiers: 5,
            event_id_max_value: 9,
            ..Iox2ChannelConfig::default()
        };
        let mut limits = Iox2ChannelConfig {
            max_listeners: 2,
            max_notifiers: 1,
            event_id_max_value: 3,
            ..Iox2ChannelConfig::default()
        };
        limits.merge_event_requirements(&events).unwrap();
        assert_eq!(limits.max_listeners, 6);
        assert_eq!(limits.max_notifiers, 6);
        assert_eq!(limits.event_id_max_value, 9);
    }

    #[test]
    fn merge_event_requirements_reports_overflow() {
        let events = Iox2ChannelConfig {
            max_listeners: 1,
            ..Iox2ChannelConfig::default()
        };
        let mut limits = Iox2ChannelConfig {
            max_listeners: usize::MAX,
            ..Iox2ChannelConfig::default()
        };
        assert_eq!(
            limits.merge_event_requirements(&events),
            Err(StorageError::CapacityOverflow)
        );
    }
}
