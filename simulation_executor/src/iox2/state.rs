//! iceoryx2 notification playback and scheduled data injection.
use crate::{FrameworkTime, SimulationState, StepError};
use callback::{execution_log_schema::Direction, iox2::EventRecord};
use std::{collections::BTreeMap, sync::Arc};

pub(crate) struct State<'graph_storage> {
    pub(crate) sources: Vec<callback::iox2::Iox2EventSource<'graph_storage>>,
    pub(crate) pending_events:
        BTreeMap<(FrameworkTime, usize), (callback::ChannelName, EventRecord)>,
    pub(crate) pending_event_sequence: usize,
}

impl<'graph_storage> State<'graph_storage> {
    pub(crate) fn new(sources: Vec<callback::iox2::Iox2EventSource<'graph_storage>>) -> Self {
        Self {
            sources,
            pending_events: BTreeMap::new(),
            pending_event_sequence: 0,
        }
    }
}

impl<'graph_storage> SimulationState<'graph_storage> {
    pub(crate) fn process_iox2_events(&mut self, inject_due: bool) -> Result<(), StepError> {
        if inject_due {
            self.inject_due_events()?;
        }
        self.poll_events()
    }

    fn poll_events(&mut self) -> Result<(), StepError> {
        if self.polls_external_events() {
            let now = self.time;
            for source in &mut self.iox2.sources {
                let mut observed = false;
                source
                    .listener
                    .try_wait(|activation| {
                        let _ = source.sink.publish(EventRecord {
                            event_id: activation.id,
                            count: activation.count,
                        });
                        observed = true;
                    })
                    .map_err(|e| StepError::Iox2Event(e.to_string()))?;
                if observed {
                    source.sink.flush(now);
                }
            }
        }
        Ok(())
    }

    /// Play back notifications queued by `schedule_event` at their due time.
    fn inject_due_events(&mut self) -> Result<(), StepError> {
        while self
            .iox2
            .pending_events
            .first_key_value()
            .is_some_and(|((at, _), _)| *at <= self.time)
        {
            let ((at, _), (channel, record)) = self
                .iox2
                .pending_events
                .pop_first()
                .expect("checked a pending event exists");
            let source = self
                .iox2
                .sources
                .iter_mut()
                .find(|source| source.mirror == channel)
                .ok_or_else(|| StepError::UnknownEventChannel(channel.to_string()))?;
            let _ = source.sink.publish(record);
            source.sink.flush(at);
        }
        Ok(())
    }

    /// Inject one recorded activation into the mirror channel of a callback's
    /// event input. Ordinals come from callback endpoint metadata.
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
    pub fn schedule_event(
        &mut self,
        at: FrameworkTime,
        channel: &str,
        id: iceoryx2::prelude::EventId,
        count: u64,
    ) -> Result<(), StepError> {
        let mirror = callback::iox2::event_mirror_channel(channel);
        if !self
            .iox2
            .sources
            .iter()
            .any(|source| source.mirror == mirror)
        {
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
        let sequence = self.iox2.pending_event_sequence;
        self.iox2.pending_event_sequence = sequence
            .checked_add(1)
            .ok_or_else(|| StepError::InvalidConfig("event sequence exhausted".into()))?;
        self.iox2
            .pending_events
            .insert((at, sequence), (mirror, record));
        Ok(())
    }

    /// Find the mirror channel feeding a callback's event input.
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
