use crate::ExactReplayStepError;
use callback::{execution_log_schema::*, message::MessageHeader, time::FrameworkTime};
use logging::{LogFileReader, SortedLogStreamReader};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub(crate) type Identity = (callback::ChannelName, MessageHeader);

pub struct ReplayLog {
    pub(crate) intern_tables: InternTables,
    pub(crate) descriptor: ExecutionDescriptor,
    pub(crate) executions: Vec<ExecutionRecord>,
    pub(crate) payloads: BTreeMap<Identity, Vec<u8>>,
    pub(crate) logged: HashSet<callback::ChannelName>,
}
impl ReplayLog {
    pub fn from_reader(reader: &dyn LogFileReader) -> Result<Self, ExactReplayStepError> {
        logging::incompleteness::reject_incomplete_recording(
            reader.artifact(logging::incompleteness::RECORDING_INCOMPLETENESS_ARTIFACT),
        )
        .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        let mut log = Self::descriptor(reader.artifact(EXECUTION_LOG_DESCRIPTOR_ARTIFACT))?;
        let tables = logging::read_intern_tables(reader)
            .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        logging::intern_tables::validate_descriptor_tables(&tables, &log.descriptor)
            .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        log.intern_tables = tables;
        for index in 0..reader.len() {
            let entry = reader.entry(index).ok_or_else(|| {
                ExactReplayStepError::InvalidLog("reader length/entry mismatch".into())
            })?;
            log.push(entry.channel_name, entry.header, entry.serialized_body)?;
        }
        log.finish()?;
        Ok(log)
    }
    pub fn from_sorted(mut reader: SortedLogStreamReader) -> Result<Self, ExactReplayStepError> {
        logging::incompleteness::reject_incomplete_recording(
            reader.artifact(logging::incompleteness::RECORDING_INCOMPLETENESS_ARTIFACT),
        )
        .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        let mut log = Self::descriptor(reader.artifact(EXECUTION_LOG_DESCRIPTOR_ARTIFACT))?;
        let tables =
            logging::intern_tables::decode_intern_tables(reader.artifact(INTERN_TABLES_ARTIFACT))
                .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        logging::intern_tables::validate_descriptor_tables(&tables, &log.descriptor)
            .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        log.intern_tables = tables;
        while let Some(entry) = reader
            .next_entry()
            .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?
        {
            log.push(&entry.channel_name, entry.header, &entry.serialized_body)?;
        }
        log.finish()?;
        Ok(log)
    }
    fn descriptor(bytes: Option<&[u8]>) -> Result<Self, ExactReplayStepError> {
        let descriptor: ExecutionDescriptor = serde_json::from_slice(bytes.ok_or_else(|| {
            ExactReplayStepError::InvalidLog("execution descriptor is required".into())
        })?)
        .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        let mut names = HashSet::new();
        let mut publishers = HashSet::new();
        for callback in &descriptor.callbacks {
            if callback.mode != ExecutionLogMode::Full {
                return Err(ExactReplayStepError::InvalidLog(format!(
                    "callback '{}' was not fully recorded",
                    callback.name
                )));
            }
            if !names.insert(&callback.name) {
                return Err(ExactReplayStepError::InvalidLog(
                    "duplicate callback name".into(),
                ));
            }
            let mut endpoints = HashSet::new();
            for endpoint in &callback.endpoints {
                let data_output = endpoint.direction == Direction::Published
                    && endpoint.transport != Transport::Iox2Event;
                if data_output != endpoint.publisher_index.is_some() {
                    return Err(ExactReplayStepError::InvalidLog(
                        "publisher index must identify a data output endpoint".into(),
                    ));
                }
                if let Some(index) = endpoint.publisher_index
                    && !publishers.insert((endpoint.channel.clone(), index))
                {
                    return Err(ExactReplayStepError::InvalidLog(format!(
                        "duplicate publisher index on '{}'",
                        endpoint.channel
                    )));
                }
                if !endpoints.insert((endpoint.direction == Direction::Received, endpoint.ordinal))
                {
                    return Err(ExactReplayStepError::InvalidLog(format!(
                        "duplicate ordinal on '{}'",
                        callback.name
                    )));
                }
            }
        }
        let logged = descriptor.logged_channels.iter().cloned().collect();
        Ok(Self {
            intern_tables: InternTables::default(),
            descriptor,
            executions: vec![],
            payloads: BTreeMap::new(),
            logged,
        })
    }
    fn push(
        &mut self,
        channel: &str,
        header: MessageHeader,
        bytes: &[u8],
    ) -> Result<(), ExactReplayStepError> {
        if header.published_at == FrameworkTime::INVALID {
            return Err(ExactReplayStepError::InvalidLog("invalid timestamp".into()));
        }
        match channel {
            EXECUTION_LOG_CHANNEL => {
                let record: ExecutionRecord = serde_json::from_slice(bytes)
                    .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
                if record.execution_time != header.published_at {
                    return Err(ExactReplayStepError::InvalidLog(
                        "execution timestamp differs from header".into(),
                    ));
                }
                self.executions.push(record);
            }
            IOX2_EVENT_RECORD_CHANNEL => {
                // Exact replay restores prepared event snapshots, not arrivals.
                let event: Iox2EventRecord = serde_json::from_slice(bytes)
                    .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
                if event.observed_at != header.published_at {
                    return Err(ExactReplayStepError::InvalidLog(
                        "event timestamp differs from header".into(),
                    ));
                }
                if self
                    .endpoint(
                        event.callback_id.index(),
                        Direction::Received,
                        event.iox2_event.ordinal,
                        true,
                    )?
                    .transport
                    != Transport::Iox2Event
                {
                    return Err(ExactReplayStepError::InvalidLog(
                        "observed event is not addressed to an event endpoint".into(),
                    ));
                }
            }
            _ => {
                if !self.logged.contains(channel) {
                    return Err(ExactReplayStepError::InvalidLog(format!(
                        "payload channel '{channel}' is not declared logged"
                    )));
                }
                let key = (channel.into(), header);
                if self.payloads.insert(key, bytes.to_vec()).is_some() {
                    return Err(ExactReplayStepError::InvalidLog(format!(
                        "ambiguous payload identity on '{channel}': {header:?}"
                    )));
                }
            }
        }
        Ok(())
    }
    pub(crate) fn endpoint(
        &self,
        callback: usize,
        direction: Direction,
        ordinal: usize,
        event: bool,
    ) -> Result<&EndpointDescriptor, ExactReplayStepError> {
        self.descriptor
            .callbacks
            .get(callback)
            .and_then(|c| {
                c.endpoints.iter().find(|p| {
                    p.direction == direction
                        && p.ordinal == ordinal
                        && (if event {
                            p.transport != Transport::Native
                        } else {
                            p.transport != Transport::Iox2Event
                        })
                })
            })
            .ok_or_else(|| {
                ExactReplayStepError::InvalidLog(format!(
                    "unknown {:?} endpoint {ordinal} on callback {callback}",
                    direction
                ))
            })
    }
    fn finish(&mut self) -> Result<(), ExactReplayStepError> {
        self.executions.sort_by_key(|record| record.execution_time);
        let mut produced = BTreeSet::new();
        for record in &self.executions {
            let mut batch_indices = BTreeMap::<usize, u32>::new();
            if record.outcome != Outcome::Committed {
                return Err(ExactReplayStepError::InvalidLog(format!(
                    "cannot exactly replay {:?} execution",
                    record.outcome
                )));
            }
            if record.callback_id.index() >= self.descriptor.callbacks.len() {
                return Err(ExactReplayStepError::InvalidLog(
                    "unknown callback index".into(),
                ));
            }
            for (direction, messages) in [
                (Direction::Received, &record.inputs[..]),
                (Direction::Published, &record.outputs[..]),
            ] {
                for message in messages {
                    let endpoint = self.endpoint(
                        record.callback_id.index(),
                        direction,
                        message.ordinal,
                        false,
                    )?;
                    if message.header.published_at == FrameworkTime::INVALID {
                        return Err(ExactReplayStepError::InvalidLog(
                            "invalid message reference".into(),
                        ));
                    }
                    if direction == Direction::Published {
                        if !produced.insert((endpoint.channel.clone(), message.header)) {
                            return Err(ExactReplayStepError::InvalidLog(format!(
                                "ambiguous publication identity on '{}': {:?}",
                                endpoint.channel, message.header
                            )));
                        }
                        let next = batch_indices.entry(message.ordinal).or_default();
                        if endpoint.publisher_index != Some(message.header.publisher_index)
                            || message.header.batch_index != *next
                            || message.header.published_at != record.execution_time
                        {
                            return Err(ExactReplayStepError::InvalidLog(
                                "output header differs from publisher/batch metadata".into(),
                            ));
                        }
                        *next = next.checked_add(1).ok_or_else(|| {
                            ExactReplayStepError::InvalidLog(
                                "publisher batch index overflow".into(),
                            )
                        })?;
                    }
                }
            }
            for event in record.iox2_events.iter() {
                if self
                    .endpoint(
                        record.callback_id.index(),
                        Direction::Received,
                        event.ordinal,
                        true,
                    )?
                    .transport
                    != Transport::Iox2Event
                {
                    return Err(ExactReplayStepError::InvalidLog(
                        "input event ordinal is not an event endpoint".into(),
                    ));
                }
            }
            for event in record.output_iox2_events.iter() {
                self.endpoint(
                    record.callback_id.index(),
                    Direction::Published,
                    event.ordinal,
                    true,
                )?;
            }
        }
        Ok(())
    }
    pub fn execution_count(&self) -> usize {
        self.executions.len()
    }
    /// Upper bound for a source cache when reproducing this trace without extra
    /// publications. Includes logged source values and unlogged output identities.
    pub fn source_capacity(&self, channel: &str) -> usize {
        let mut headers: BTreeSet<_> = self
            .payloads
            .keys()
            .filter(|(name, _)| name == channel)
            .map(|(_, header)| *header)
            .collect();
        for record in &self.executions {
            for output in record.outputs.iter() {
                if self
                    .endpoint(
                        record.callback_id.index(),
                        Direction::Published,
                        output.ordinal,
                        false,
                    )
                    .is_ok_and(|endpoint| endpoint.channel == channel)
                {
                    headers.insert(output.header);
                }
            }
        }
        headers.len()
    }
    pub fn descriptor_ref(&self) -> &ExecutionDescriptor {
        &self.descriptor
    }
}

#[cfg(test)]
mod execution_log_mode_tests {
    use super::*;
    #[test]
    fn reduced_logging_is_not_an_exact_trace() {
        for mode in [
            ExecutionLogMode::Off,
            ExecutionLogMode::DurationOnly,
            ExecutionLogMode::Full,
        ] {
            let descriptor = ExecutionDescriptor {
                callbacks: vec![CallbackDescriptor {
                    name: "work".into(),
                    mode,
                    endpoints: vec![],
                }],
                logged_channels: vec![],
            };
            let bytes = serde_json::to_vec(&descriptor).unwrap();
            let result = ReplayLog::descriptor(Some(&bytes));
            assert_eq!(result.is_ok(), mode == ExecutionLogMode::Full);
            if let Err(error) = result {
                assert!(error.to_string().contains("not fully recorded"));
            }
        }
    }
}
