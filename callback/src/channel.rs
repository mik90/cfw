use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::marker::PhantomData;

use super::{Publisher, Subscriber};
use crate::{
    ChannelName,
    storage::{PublisherStorage, PublisherStoragePlan, StorageError},
};

struct Key<T> {
    channel: Arc<ChannelName>,
    index: usize,
    payload: PhantomData<fn(T) -> T>,
}

impl<T> Clone for Key<T> {
    fn clone(&self) -> Self {
        Self {
            channel: self.channel.clone(),
            index: self.index,
            payload: PhantomData,
        }
    }
}

/// Typed declaration handle: channel name and index within its endpoint list.
pub struct PublisherKey<T>(Key<T>);
pub struct SubscriberKey<T>(Key<T>);
impl<T> PublisherKey<T> {
    pub(crate) fn retype<U>(self) -> PublisherKey<U> {
        PublisherKey(Key {
            channel: self.0.channel,
            index: self.0.index,
            payload: PhantomData,
        })
    }
    /// Index within the channel's publisher declarations.
    pub fn index(&self) -> usize {
        self.0.index
    }
}
impl<T> SubscriberKey<T> {
    pub(crate) fn retype<U>(self) -> SubscriberKey<U> {
        SubscriberKey(Key {
            channel: self.0.channel,
            index: self.0.index,
            payload: PhantomData,
        })
    }
    /// Index within the channel's subscriber declarations.
    pub fn index(&self) -> usize {
        self.0.index
    }
}

impl<T> Clone for PublisherKey<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Clone for SubscriberKey<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

struct PublisherSpec {
    loan_capacity: usize,
    retained_capacity: usize,
}

#[derive(Debug)]
struct SubscriberSpec {
    capacity: usize,
    policy: crate::SubscriberPolicy,
    sources: Option<Vec<usize>>,
}

/// Owned metadata for one channel's endpoint declarations.
#[derive(Clone, Debug)]
pub struct ChannelTopology {
    pub forwarding_retention_per_publisher: usize,
    pub name: ChannelName,
    pub payload_type: &'static str,
    pub transport: crate::execution_log_schema::TransportId,
    /// Per-publisher loan capacities, in declaration order.
    pub publishers: Vec<usize>,
    /// Per-subscriber retained window capacities, in declaration order.
    pub subscribers: Vec<usize>,
    /// Allowed publisher indices for each subscriber; None accepts every source.
    pub sources: Vec<Option<Vec<usize>>>,
}

/// Runtime endpoint declarations for one channel.
///
/// Endpoints may belong to different callbacks. Every publisher connects to every
/// subscriber in this plan and gets its own arena. Distinct channel names can
/// carry the same T, including borrowed types, without connecting to each other.
/// Declare all endpoints before allocating the graph.
/// Keys address endpoints by channel name and declaration-order index; names
/// must be unique within the graph.
pub struct ChannelPlan<T> {
    forwarding_retention: usize,
    name: Arc<ChannelName>,
    publishers: Vec<PublisherSpec>,
    subscribers: Vec<SubscriberSpec>,
    payload: PhantomData<fn(T) -> T>,
}

impl<T> ChannelPlan<T> {
    pub fn topology(&self) -> ChannelTopology {
        ChannelTopology {
            forwarding_retention_per_publisher: self.forwarding_retention,
            name: self.name.as_ref().clone(),
            payload_type: core::any::type_name::<T>(),
            transport: crate::execution_log_schema::TransportId::NATIVE,
            publishers: self
                .publishers
                .iter()
                .map(|endpoint| endpoint.loan_capacity)
                .collect(),
            subscribers: self
                .subscribers
                .iter()
                .map(|endpoint| endpoint.capacity)
                .collect(),
            sources: self
                .subscribers
                .iter()
                .map(|endpoint| endpoint.sources.clone())
                .collect(),
        }
    }
    /// Look up an existing publisher declaration. Panics for an invalid index.
    pub fn publisher_key(&self, index: usize) -> PublisherKey<T> {
        assert!(index < self.publishers.len());
        PublisherKey(Key {
            channel: self.name.clone(),
            index,
            payload: PhantomData,
        })
    }
    /// Look up an existing subscriber declaration. Panics for an invalid index.
    pub fn subscriber_key(&self, index: usize) -> SubscriberKey<T> {
        assert!(index < self.subscribers.len());
        SubscriberKey(Key {
            channel: self.name.clone(),
            index,
            payload: PhantomData,
        })
    }
    pub fn new(name: impl Into<ChannelName>) -> Self {
        Self {
            forwarding_retention: 0,
            name: name.into().into(),
            publishers: Vec::new(),
            subscribers: Vec::new(),
            payload: PhantomData,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn publisher(&mut self, loan_capacity: usize) -> PublisherKey<T> {
        let index = self.publishers.len();
        self.publishers.push(PublisherSpec {
            loan_capacity,
            retained_capacity: 0,
        });
        PublisherKey(Key {
            channel: self.name.clone(),
            index,
            payload: PhantomData,
        })
    }

    pub fn subscriber(&mut self, capacity: usize) -> SubscriberKey<T> {
        self.subscriber_with_policy(capacity, crate::SubscriberPolicy::default())
    }

    pub fn subscriber_with_policy(
        &mut self,
        capacity: usize,
        policy: crate::SubscriberPolicy,
    ) -> SubscriberKey<T> {
        let index = self.subscribers.len();
        self.subscribers.push(SubscriberSpec {
            capacity,
            policy,
            sources: None,
        });
        SubscriberKey(Key {
            channel: self.name.clone(),
            index,
            payload: PhantomData,
        })
    }

    pub fn reserve_retained(
        &mut self,
        publisher: &PublisherKey<T>,
        additional: usize,
    ) -> Result<(), StorageError> {
        if self.name != publisher.0.channel {
            return Err(StorageError::ForeignPublisherKey);
        }
        let spec = self
            .publishers
            .get_mut(publisher.0.index)
            .ok_or(StorageError::InvalidPublisherIndex(publisher.0.index))?;
        spec.retained_capacity = spec
            .retained_capacity
            .checked_add(additional)
            .ok_or(StorageError::CapacityOverflow)?;
        Ok(())
    }

    /// Restrict a subscriber to specified publishers before allocation. Ordinary
    /// channel subscribers receive from every publisher. Capacity budgeting stays
    /// conservative across the channel even for restricted connections.
    pub fn restrict_subscriber_sources(
        &mut self,
        subscriber: &SubscriberKey<T>,
        publishers: &[PublisherKey<T>],
    ) -> Result<(), StorageError> {
        if subscriber.0.channel != self.name {
            return Err(StorageError::InvalidConnection(
                "subscriber names another channel".into(),
            ));
        }
        for publisher in publishers {
            if publisher.0.channel != self.name {
                return Err(StorageError::ForeignPublisherKey);
            }
            if publisher.0.index >= self.publishers.len() {
                return Err(StorageError::InvalidPublisherIndex(publisher.0.index));
            }
        }
        let spec = self
            .subscribers
            .get_mut(subscriber.0.index)
            .ok_or_else(|| {
                StorageError::InvalidConnection("subscriber index is out of range".into())
            })?;
        if spec.sources.is_some() {
            return Err(StorageError::InvalidConnection(
                "subscriber sources already restricted".into(),
            ));
        }
        spec.sources = Some(publishers.iter().map(|key| key.0.index).collect());
        Ok(())
    }

    /// Query after declaring downstream subscribers when budgeting forwarding.
    pub fn publisher_capacity(&self, publisher: &PublisherKey<T>) -> Result<usize, StorageError> {
        if self.name != publisher.0.channel {
            return Err(StorageError::ForeignPublisherKey);
        }
        self.publisher_plan(
            self.publishers
                .get(publisher.0.index)
                .ok_or(StorageError::InvalidPublisherIndex(publisher.0.index))?,
        )?
        .capacity()
    }

    fn publisher_plan(
        &self,
        publisher: &PublisherSpec,
    ) -> Result<PublisherStoragePlan<T>, StorageError> {
        let mut plan = PublisherStoragePlan::new(publisher.loan_capacity).with_retained_capacity(
            publisher
                .retained_capacity
                .checked_add(self.forwarding_retention)
                .ok_or(StorageError::CapacityOverflow)?,
        );
        for subscriber in &self.subscribers {
            plan = plan.with_subscriber(subscriber.capacity);
        }
        Ok(plan)
    }
    /// Set the additional retained slots reserved per publisher for forwarding.
    pub fn set_forwarding_retention(&mut self, capacity: usize) {
        self.forwarding_retention = capacity;
    }
    /// Sum fully budgeted publisher storage capacities, reporting arithmetic overflow.
    pub fn total_publisher_capacity(&self) -> Result<usize, StorageError> {
        self.publishers.iter().try_fold(0usize, |sum, publisher| {
            sum.checked_add(self.publisher_plan(publisher)?.capacity()?)
                .ok_or(StorageError::CapacityOverflow)
        })
    }
}

impl<T> ChannelPlan<T> {
    pub fn validate(&self) -> Result<(), StorageError> {
        u32::try_from(self.publishers.len()).map_err(|_| StorageError::CapacityOverflow)?;
        // Validate disconnected subscribers too; they still own bounded queues.
        if self.subscribers.iter().any(|s| s.capacity == 0) {
            return Err(StorageError::ZeroSubscriberCapacity);
        }
        for publisher in &self.publishers {
            self.publisher_plan(publisher)?.capacity()?;
        }
        Ok(())
    }

    /// Validate every endpoint before allocating any publisher arena.
    pub fn allocate(self) -> Result<ChannelStorage<T>, StorageError> {
        self.validate()?;
        let publishers = self
            .publishers
            .iter()
            .map(|spec| self.publisher_plan(spec)?.allocate())
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ChannelStorage {
            name: self.name,
            publishers,
            subscribers: self.subscribers,
        })
    }
}

/// Fixed arenas and endpoint configuration for one channel.
#[derive(Debug)]
pub struct ChannelStorage<T> {
    name: Arc<ChannelName>,
    publishers: Vec<PublisherStorage<T>>,
    subscribers: Vec<SubscriberSpec>,
}

impl<T> ChannelStorage<T> {
    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    /// Allocated arena capacity for a declared publisher, for budgeting checks.
    pub fn publisher_capacity(&self, publisher: &PublisherKey<T>) -> Result<usize, StorageError> {
        if self.name != publisher.0.channel {
            return Err(StorageError::ForeignPublisherKey);
        }
        self.publishers
            .get(publisher.0.index)
            .map(PublisherStorage::capacity)
            .ok_or(StorageError::InvalidPublisherIndex(publisher.0.index))
    }

    /// Bind typed endpoints to this storage. Endpoints and retained messages
    /// borrow the storage and cannot outlive it:
    /// ```compile_fail,E0505
    /// use callback::{ChannelPlan, time::FrameworkTime};
    /// let mut plan = ChannelPlan::<u64>::new("numbers");
    /// let publisher_key = plan.publisher(1);
    /// let subscriber_key = plan.subscriber(1);
    /// let storage = plan.allocate().unwrap();
    /// let bindings = storage.bind();
    /// let mut publisher = bindings.take_publisher(&publisher_key).unwrap();
    /// let subscriber = bindings.take_subscriber(&subscriber_key).unwrap();
    /// publisher.publish(42).unwrap();
    /// publisher.flush(FrameworkTime::from_nanoseconds(1));
    /// subscriber.update();
    /// let message = subscriber.input_forwardable().pop().unwrap();
    /// drop((publisher, subscriber, bindings));
    /// drop(storage);
    /// assert_eq!(message.message, 42);
    /// ```
    pub fn bind(&self) -> ChannelBindings<'_, T> {
        let subscribers: Vec<_> = self
            .subscribers
            .iter()
            .map(|spec| {
                let mut subscriber = Subscriber::with_policy(spec.capacity, spec.policy);
                subscriber.set_channel_name(&self.name);
                subscriber
            })
            .collect();
        let publishers = self
            .publishers
            .iter()
            .enumerate()
            .map(|(index, storage)| {
                let mut publisher = storage.publisher();
                publisher.set_channel_name(&self.name);
                publisher.set_publisher_index(
                    u32::try_from(index).expect("publisher storage index overflow"),
                );
                for (subscriber, spec) in subscribers.iter().zip(&self.subscribers) {
                    if spec
                        .sources
                        .as_ref()
                        .is_none_or(|sources| sources.contains(&index))
                    {
                        publisher.connect(subscriber);
                    }
                }
                RefCell::new(Some(publisher))
            })
            .collect();
        ChannelBindings {
            channel: self.name.clone(),
            publishers,
            subscribers: subscribers
                .into_iter()
                .map(|s| RefCell::new(Some(s)))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointError {
    WrongChannel,
    InvalidIndex(usize),
    AlreadyTaken,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DeclarationError {
    pub field: &'static str,
    pub expected: String,
    pub actual: String,
}

impl core::fmt::Display for DeclarationError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "endpoint '{}' expects channel '{}', got '{}'",
            self.field, self.expected, self.actual
        )
    }
}

impl core::error::Error for DeclarationError {}

impl core::fmt::Display for EndpointError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::WrongChannel => f.write_str("endpoint key names another channel"),
            Self::InvalidIndex(index) => {
                write!(f, "channel endpoint index {index} is out of range")
            }
            Self::AlreadyTaken => f.write_str("endpoint has already been taken by another factory"),
        }
    }
}

impl core::error::Error for EndpointError {}

/// Temporary construction bindings. Taken endpoints borrow storage, not this
/// table, so it can be dropped immediately after building callbacks and fixtures.
pub struct ChannelBindings<'graph_storage, T> {
    channel: Arc<ChannelName>,
    publishers: Vec<RefCell<Option<Publisher<'graph_storage, T>>>>,
    subscribers: Vec<RefCell<Option<Subscriber<'graph_storage, T>>>>,
}

impl<'graph_storage, T> ChannelBindings<'graph_storage, T> {
    pub fn channel_name(&self) -> &ChannelName {
        &self.channel
    }

    /// Declared publisher slots, including ones already taken.
    pub fn publisher_count(&self) -> usize {
        self.publishers.len()
    }

    /// Take a publisher by declaration index when no key was retained.
    pub fn take_publisher_at(
        &self,
        index: usize,
    ) -> Result<Publisher<'graph_storage, T>, EndpointError> {
        self.publishers
            .get(index)
            .ok_or(EndpointError::InvalidIndex(index))?
            .borrow_mut()
            .take()
            .ok_or(EndpointError::AlreadyTaken)
    }

    pub fn configure_publisher<R>(
        &self,
        key: &PublisherKey<T>,
        configure: impl FnOnce(&mut Publisher<'graph_storage, T>) -> R,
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

    pub fn take_publisher(
        &self,
        key: &PublisherKey<T>,
    ) -> Result<Publisher<'graph_storage, T>, EndpointError> {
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
        key: &SubscriberKey<T>,
    ) -> Result<Subscriber<'graph_storage, T>, EndpointError> {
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

#[cfg(test)]
mod tests {
    use super::*;
    fn key<T>(name: &str, index: usize) -> Key<T> {
        Key {
            channel: Arc::new(name.into()),
            index,
            payload: PhantomData,
        }
    }
    #[test]
    fn channel_names_match_by_value_and_indices_are_checked() {
        let mut plan = ChannelPlan::<u64>::new("numbers");
        let original_pub = plan.publisher(1);
        let original_sub = plan.subscriber(1);
        let pub_key = PublisherKey(key("numbers", 0));
        let sub_key = SubscriberKey(key("numbers", 0));
        let invalid_pub = PublisherKey(key("numbers", 9));
        assert_eq!(
            plan.reserve_retained(&invalid_pub, 1),
            Err(StorageError::InvalidPublisherIndex(9))
        );
        assert_eq!(
            plan.publisher_capacity(&invalid_pub),
            Err(StorageError::InvalidPublisherIndex(9))
        );
        plan.reserve_retained(&pub_key, 2).unwrap();
        assert_eq!(plan.publisher_capacity(&pub_key).unwrap(), 6);
        plan.validate().unwrap();
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind();
        assert!(matches!(
            bindings.take_publisher(&invalid_pub),
            Err(EndpointError::InvalidIndex(9))
        ));
        assert!(matches!(
            bindings.take_subscriber(&SubscriberKey(key("numbers", 9))),
            Err(EndpointError::InvalidIndex(9))
        ));
        assert!(matches!(
            bindings.take_subscriber(&SubscriberKey(key("other", 0))),
            Err(EndpointError::WrongChannel)
        ));
        let mut publisher = bindings.take_publisher(&pub_key).unwrap();
        let subscriber = bindings.take_subscriber(&sub_key).unwrap();
        assert!(matches!(
            bindings.take_publisher(&original_pub),
            Err(EndpointError::AlreadyTaken)
        ));
        assert!(matches!(
            bindings.take_subscriber(&original_sub),
            Err(EndpointError::AlreadyTaken)
        ));
        publisher.publish(42).unwrap();
        publisher.flush(crate::time::FrameworkTime::from_nanos(0));
        subscriber.update();
        assert_eq!(subscriber.input_forwardable().value(), Some(&42));
    }
}
