//! iceoryx2 notification playback and scheduled data injection.
use crate::{FrameworkTime, SimulationState, StepError};
use callback::{execution_log_schema::Direction, iox2::EventRecord};
use std::sync::Arc;

impl<'graph_storage> SimulationState<'graph_storage> {
    /// Inject one recorded activation into the mirror channel of a callback's
    /// event input. Ordinals come from callback endpoint metadata.
    #[cfg(feature = "iceoryx2")]
    pub fn schedule_event_for(
        &mut self,
        at: FrameworkTime,
        callback: &str,
        ordinal: usize,
        id: iceoryx2::prelude::EventId,
        count: u64,
    ) -> Result<(), StepError> {
        let channel = self.event_channel_for(callback, ordinal)?;
        self.queue_event(
            at,
            channel,
            EventRecord {
                event_id: id,
                count,
            },
        )
    }

    /// Inject one notification on an iceoryx2 event channel. Every subscriber of
    /// its native mirror channel is woken.
    #[cfg(feature = "iceoryx2")]
    pub fn schedule_event(
        &mut self,
        at: FrameworkTime,
        channel: &str,
        id: iceoryx2::prelude::EventId,
        count: u64,
    ) -> Result<(), StepError> {
        let mirror = callback::iox2::event_mirror_channel(channel);
        if !self.sources.iter().any(|source| source.mirror == mirror) {
            return Err(StepError::UnknownEventChannel(channel.into()));
        }
        self.queue_event(
            at,
            mirror,
            EventRecord {
                event_id: id,
                count,
            },
        )
    }

    #[cfg(feature = "iceoryx2")]
    fn queue_event(
        &mut self,
        at: FrameworkTime,
        mirror: callback::ChannelName,
        record: EventRecord,
    ) -> Result<(), StepError> {
        if self.failed {
            return Err(StepError::Poisoned);
        }
        if at < self.time {
            return Err(StepError::PastAction);
        }
        if record.count == 0 {
            return Ok(());
        }
        let sequence = self.pending_event_sequence;
        self.pending_event_sequence = sequence
            .checked_add(1)
            .ok_or_else(|| StepError::InvalidConfig("event sequence exhausted".into()))?;
        self.pending_events.insert((at, sequence), (mirror, record));
        Ok(())
    }

    /// Find the mirror channel feeding a callback's event input.
    #[cfg(feature = "iceoryx2")]
    fn event_channel_for(
        &self,
        callback: &str,
        ordinal: usize,
    ) -> Result<callback::ChannelName, StepError> {
        let index = self
            .names
            .iter()
            .position(|name| name == callback)
            .ok_or_else(|| {
                StepError::InvalidConfig(format!("unknown event recipient '{callback}'"))
            })?;
        let endpoints = self.callbacks[index].recording_endpoints().ok_or_else(|| {
            StepError::InvalidConfig(format!("callback '{callback}' has no endpoint metadata"))
        })?;
        endpoints
            .into_iter()
            .find(|endpoint| {
                endpoint.direction == Direction::Received
                    && endpoint.ordinal == ordinal
                    && endpoint.payload_type == std::any::type_name::<EventRecord>()
            })
            .map(|endpoint| endpoint.channel)
            .ok_or_else(|| {
                StepError::InvalidConfig(format!(
                    "unknown event recipient '{callback}' subscriber {ordinal}"
                ))
            })
    }

    /// Inject data without an implicit notification; schedule its event separately
    /// when replaying counted events so one input cannot generate two activations.
    #[cfg(feature = "iceoryx2")]
    pub fn schedule_iox2_input<
        T: std::fmt::Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static,
    >(
        &mut self,
        at: FrameworkTime,
        publisher: Arc<std::sync::Mutex<callback::iox2::Iox2Publisher<T>>>,
        value: T,
    ) -> Result<(), StepError> {
        self.schedule_at(at, move |time| {
            let publisher = publisher.lock().map_err(|e| e.to_string())?;
            let mut header = callback::message::MessageHeader::new(time);
            header.publisher_index = publisher.publisher_index();
            publisher
                .publish_with_header(header, value)
                .map_err(|e| format!("{e:?}"))
        })
    }
}
