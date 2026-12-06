//! iceoryx2 event target lookup and scheduled event/data injection.
use crate::{FrameworkTime, SimulationState, StepError, state::EventTarget};
use std::{collections::BTreeMap, sync::Arc};

impl<'graph_storage> SimulationState<'graph_storage> {
    #[cfg(feature = "iceoryx2")]
    pub(crate) fn event_target(
        &self,
        callback: &str,
        ordinal: usize,
    ) -> Result<EventTarget<'graph_storage>, StepError> {
        self.event_targets
            .get(&(callback.into(), ordinal))
            .cloned()
            .ok_or_else(|| {
                StepError::InvalidConfig(format!(
                    "unknown event recipient '{callback}' subscriber {ordinal}"
                ))
            })
    }
    #[cfg(feature = "iceoryx2")]
    pub(crate) fn replay_event_targets(
        &self,
    ) -> BTreeMap<(String, usize), EventTarget<'graph_storage>> {
        self.event_targets.clone()
    }

    /// Inject one recorded listener activation without broadcasting to the other
    /// listeners on its channel. Ordinals come from callback endpoint metadata.
    #[cfg(feature = "iceoryx2")]
    pub fn schedule_event_for(
        &mut self,
        at: FrameworkTime,
        callback: &str,
        ordinal: usize,
        id: iceoryx2::prelude::EventId,
        count: u64,
    ) -> Result<(), StepError> {
        let target = self.event_target(callback, ordinal)?;
        self.schedule_at(at, move |time| {
            target.inject(time, id, count);
            Ok(())
        })
    }

    #[cfg(feature = "iceoryx2")]
    pub fn schedule_event(
        &mut self,
        at: FrameworkTime,
        channel: &str,
        id: iceoryx2::prelude::EventId,
        count: u64,
    ) -> Result<(), StepError> {
        let recipients: Vec<_> = self
            .events
            .iter()
            .filter(|event| event.channel == channel)
            .map(callback::iox2::Iox2EventRegistration::target)
            .collect();
        if recipients.is_empty() {
            return Err(StepError::UnknownEventChannel(channel.into()));
        }
        self.schedule_at(at, move |observed_at| {
            for target in recipients {
                target.inject(observed_at, id, count);
            }
            Ok(())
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
