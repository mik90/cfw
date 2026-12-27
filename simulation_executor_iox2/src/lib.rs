//! iceoryx2 simulation event scheduling extension.
use callback::execution_log_schema::Direction;
use callback::{message::MessageHeader, time::FrameworkTime};
use callback_iox2::{EventRecord, Iox2Publisher, event_mirror_channel};
use iceoryx2::prelude::EventId;
use plugin_iox2::{IOX2_SIMULATION_KEY, Iox2RuntimeResource};
use simulation_executor::{SimulationState, StepError};
use std::sync::{Arc, Mutex};

pub trait Iox2SimulationExt {
    fn schedule_event_for(
        &mut self,
        at: FrameworkTime,
        callback: &str,
        ordinal: usize,
        id: EventId,
        count: u64,
    ) -> Result<(), StepError>;
    fn schedule_event(
        &mut self,
        at: FrameworkTime,
        channel: &str,
        id: EventId,
        count: u64,
    ) -> Result<(), StepError>;
    fn schedule_iox2_input<
        T: std::fmt::Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static,
    >(
        &mut self,
        at: FrameworkTime,
        publisher: Arc<Mutex<Iox2Publisher<T>>>,
        value: T,
    ) -> Result<(), StepError>;
}

fn state_mut<'a, 'g>(
    simulation: &'a mut SimulationState<'g>,
) -> Result<&'a mut Iox2RuntimeResource<'g>, StepError> {
    let extension = simulation
        .extension_mut_by_key(IOX2_SIMULATION_KEY)
        .ok_or_else(|| StepError::InvalidConfig("iox2 simulation state is unavailable".into()))?;
    let pointer = extension.as_mut_ptr();
    // SAFETY: the extension registered under this key is always Iox2RuntimeResource.
    Ok(unsafe { &mut *pointer.cast::<Iox2RuntimeResource<'g>>() })
}

impl Iox2SimulationExt for SimulationState<'_> {
    fn schedule_event_for(
        &mut self,
        at: FrameworkTime,
        callback: &str,
        ordinal: usize,
        id: EventId,
        count: u64,
    ) -> Result<(), StepError> {
        let endpoints = self.callback_endpoints(callback).ok_or_else(|| {
            StepError::InvalidConfig(format!("unknown event recipient '{callback}'"))
        })?;
        let mirror = endpoints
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
            })?;
        self.schedule_event(at, mirror.as_str(), id, count)
    }

    fn schedule_event(
        &mut self,
        at: FrameworkTime,
        channel: &str,
        id: EventId,
        count: u64,
    ) -> Result<(), StepError> {
        let failed = self.is_failed();
        let now = self.current_time();
        if failed {
            return Err(StepError::Poisoned);
        }
        if at < now {
            return Err(StepError::PastAction);
        }
        if count == 0 {
            return Ok(());
        }
        let mirror = event_mirror_channel(channel);
        let state = state_mut(self).map_err(|_| StepError::UnknownEventChannel(channel.into()))?;
        if !state.has_event_source(&mirror) {
            return Err(StepError::UnknownEventChannel(channel.into()));
        }
        state
            .queue_event(
                at,
                mirror,
                EventRecord {
                    event_id: id,
                    count,
                },
            )
            .map_err(StepError::InvalidConfig)
    }

    fn schedule_iox2_input<
        T: std::fmt::Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static,
    >(
        &mut self,
        at: FrameworkTime,
        publisher: Arc<Mutex<Iox2Publisher<T>>>,
        value: T,
    ) -> Result<(), StepError> {
        self.schedule_at(at, move |time| {
            let publisher = publisher.lock().map_err(|e| e.to_string())?;
            let mut header = MessageHeader::new(time);
            header.publisher_index = publisher.publisher_index();
            publisher
                .publish_with_header(header, value)
                .map_err(|e| format!("{e:?}"))
        })
    }
}
