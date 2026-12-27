//! Runtime resource handed to executors.
use crate::IOX2_SIMULATION_KEY;
use callback::{ChannelName, time::FrameworkTime};
use callback_graph::plugin::{LiveRuntimeHost, RuntimeResource, SimulationExtension};
use callback_iox2::{EventRecord, Iox2EventSource};
use std::collections::BTreeMap;

pub struct Iox2RuntimeResource<'graph_storage> {
    sources: Vec<Iox2EventSource<'graph_storage>>,
    pending_events: BTreeMap<(FrameworkTime, usize), (ChannelName, EventRecord)>,
    pending_event_sequence: usize,
}

impl<'graph_storage> Iox2RuntimeResource<'graph_storage> {
    pub(crate) fn new(sources: Vec<Iox2EventSource<'graph_storage>>) -> Self {
        Self {
            sources,
            pending_events: BTreeMap::new(),
            pending_event_sequence: 0,
        }
    }

    pub fn has_event_source(&self, mirror: &ChannelName) -> bool {
        self.sources.iter().any(|source| source.mirror == *mirror)
    }

    fn inject_due_events(&mut self, now: FrameworkTime) -> Result<(), String> {
        while self
            .pending_events
            .first_key_value()
            .is_some_and(|((at, _), _)| *at <= now)
        {
            let ((at, _), (channel, record)) = self
                .pending_events
                .pop_first()
                .expect("checked a pending event exists");
            let source = self
                .sources
                .iter_mut()
                .find(|source| source.mirror == channel)
                .ok_or_else(|| format!("unknown event channel '{channel}'"))?;
            let _ = source.sink.publish(record);
            source.sink.flush(at);
        }
        Ok(())
    }

    fn poll_events(&mut self, now: FrameworkTime) -> Result<(), String> {
        for source in &mut self.sources {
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
                .map_err(|error| error.to_string())?;
            if observed {
                source.sink.flush(now);
            }
        }
        Ok(())
    }

    pub fn queue_event(
        &mut self,
        at: FrameworkTime,
        mirror: ChannelName,
        record: EventRecord,
    ) -> Result<(), String> {
        if at == FrameworkTime::INVALID {
            return Err("invalid event time".into());
        }
        let sequence = self.pending_event_sequence;
        self.pending_event_sequence = sequence
            .checked_add(1)
            .ok_or_else(|| "event sequence exhausted".to_string())?;
        self.pending_events.insert((at, sequence), (mirror, record));
        Ok(())
    }
}

impl RuntimeResource for Iox2RuntimeResource<'_> {
    fn start_live<'scope>(
        self: Box<Self>,
        host: &mut dyn LiveRuntimeHost<'scope>,
    ) -> Result<(), String>
    where
        Self: 'scope,
    {
        crate::live::start(self.sources, host)
    }

    fn simulation(&mut self) -> Option<&mut dyn SimulationExtension> {
        Some(self)
    }
}

impl SimulationExtension for Iox2RuntimeResource<'_> {
    fn key(&self) -> &'static str {
        IOX2_SIMULATION_KEY
    }
    fn inject_due(&mut self, now: FrameworkTime) -> Result<(), String> {
        self.inject_due_events(now)
    }
    fn poll_external(&mut self, now: FrameworkTime) -> Result<(), String> {
        self.poll_events(now)
    }
    fn as_mut_ptr(&mut self) -> *mut () {
        (self as *mut Self).cast()
    }
}
