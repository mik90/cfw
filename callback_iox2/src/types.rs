//! iceoryx2 configuration types available without the optional runtime dependency.
use callback::StorageError;
use std::{borrow::ToOwned, format, string::String, vec::Vec};

/// Whether bound outputs reach IPC services or only local observation hooks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputDelivery {
    #[default]
    Iox2,
    Local,
}

/// Service-wide iceoryx2 channel limits.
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
