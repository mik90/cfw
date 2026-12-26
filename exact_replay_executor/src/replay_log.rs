use crate::ExactReplayStepError;
use callback::{
    execution_log_schema::*, loggable::LogSerializer, message::MessageHeader,
    string_interner::CallbackId, time::FrameworkTime,
};
use logging::{LogFileReader, SortedLogStreamReader};
use std::collections::{HashMap, HashSet};

pub(crate) type Identity = (callback::ChannelName, MessageHeader);

pub struct ReplayLog {
    pub(crate) intern_tables: InternTables,
    pub(crate) descriptor: ExecutionDescriptor,
    pub(crate) executions: Vec<ExecutionRecord>,
    pub(crate) payloads: HashMap<Identity, Vec<u8>>,
    pub(crate) logged: HashSet<callback::ChannelName>,
    skipped_callbacks: HashSet<CallbackId>,
    serializer: LogSerializer,
}
impl ReplayLog {
    pub fn from_reader(reader: &dyn LogFileReader) -> Result<Self, ExactReplayStepError> {
        let serializer = reader.serializer();
        logging::incompleteness::reject_incomplete_recording(
            reader.artifact(logging::incompleteness::RECORDING_INCOMPLETENESS_ARTIFACT),
        )
        .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        let mut log = Self::descriptor(
            serializer,
            reader.artifact(EXECUTION_LOG_DESCRIPTOR_ARTIFACT),
        )?;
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
        let serializer = reader.serializer();
        logging::incompleteness::reject_incomplete_recording(
            reader.artifact(logging::incompleteness::RECORDING_INCOMPLETENESS_ARTIFACT),
        )
        .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        let mut log = Self::descriptor(
            serializer,
            reader.artifact(EXECUTION_LOG_DESCRIPTOR_ARTIFACT),
        )?;
        let tables = logging::intern_tables::decode_intern_tables(
            &serializer,
            reader.artifact(INTERN_TABLES_ARTIFACT),
        )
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
    fn descriptor(
        serializer: LogSerializer,
        bytes: Option<&[u8]>,
    ) -> Result<Self, ExactReplayStepError> {
        let descriptor: ExecutionDescriptor = serializer
            .deserialize(bytes.ok_or_else(|| {
                ExactReplayStepError::InvalidLog("execution descriptor is required".into())
            })?)
            .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
        let mut names = HashSet::new();
        let mut publishers = HashSet::new();
        for callback in &descriptor.callbacks {
            if !names.insert(&callback.name) {
                return Err(ExactReplayStepError::InvalidLog(
                    "duplicate callback name".into(),
                ));
            }
            let mut endpoints = HashSet::new();
            for endpoint in &callback.endpoints {
                let data_output = endpoint.direction == Direction::Published
                    && endpoint.kind != TransportKind::ForeignTrigger;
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
        let skipped_callbacks = descriptor
            .callbacks
            .iter()
            .enumerate()
            .filter(|(_, callback)| logging::is_logging_callback(callback.name.as_str()))
            .filter_map(|(index, _)| CallbackId::from_index(index))
            .collect();
        Ok(Self {
            intern_tables: InternTables::default(),
            descriptor,
            executions: vec![],
            payloads: HashMap::new(),
            logged,
            skipped_callbacks,
            serializer,
        })
    }
    pub fn serializer(&self) -> LogSerializer {
        self.serializer
    }
    /// Add callbacks matching `skip` to the default logging skiplist.
    pub fn with_skipped_callbacks(mut self, skip: impl Fn(&str) -> bool) -> Self {
        for (index, callback) in self.descriptor.callbacks.iter().enumerate() {
            if skip(callback.name.as_str())
                && let Some(id) = CallbackId::from_index(index)
            {
                self.skipped_callbacks.insert(id);
            }
        }
        self
    }
    /// Clear all replay skips, including the default logging skiplist.
    pub fn clear_skiplist(mut self) -> Self {
        self.skipped_callbacks.clear();
        self
    }
    /// Callbacks excluded from replay.
    pub fn skipped_callbacks(&self) -> &HashSet<CallbackId> {
        &self.skipped_callbacks
    }
    pub(crate) fn is_skipped_index(&self, index: usize) -> bool {
        CallbackId::from_index(index).is_some_and(|id| self.skipped_callbacks.contains(&id))
    }
    pub(crate) fn is_replayed_index(&self, index: usize) -> bool {
        CallbackId::from_index(index).is_some_and(|id| !self.skipped_callbacks.contains(&id))
    }
    pub(crate) fn replayed_callback_count(&self) -> usize {
        (0..self.descriptor.callbacks.len())
            .filter(|index| self.is_replayed_index(*index))
            .count()
    }
    pub(crate) fn validate_replayed(&self) -> Result<(), ExactReplayStepError> {
        for (index, callback) in self.descriptor.callbacks.iter().enumerate() {
            if self.is_replayed_index(index) && callback.mode != ExecutionLogMode::Full {
                return Err(ExactReplayStepError::InvalidLog(format!(
                    "callback '{}' was not fully recorded",
                    callback.name
                )));
            }
        }
        self.validate_replayed_executions()
    }
    fn validate_replayed_executions(&self) -> Result<(), ExactReplayStepError> {
        let mut produced = HashSet::new();
        for record in &self.executions {
            if self.is_skipped_index(record.callback_id.index()) {
                continue;
            }
            let mut batch_indices = HashMap::<usize, u32>::new();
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
                    let endpoint =
                        self.endpoint(record.callback_id.index(), direction, message.ordinal)?;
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
        }
        Ok(())
    }
    pub(crate) fn retain_replayed_executions(&mut self) {
        let skipped = &self.skipped_callbacks;
        self.executions.retain(|record| {
            CallbackId::from_index(record.callback_id.index())
                .is_none_or(|id| !skipped.contains(&id))
        });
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
                let record: ExecutionRecord = self
                    .serializer
                    .deserialize(bytes)
                    .map_err(|e| ExactReplayStepError::InvalidLog(e.to_string()))?;
                if record.execution_time != header.published_at {
                    return Err(ExactReplayStepError::InvalidLog(
                        "execution timestamp differs from header".into(),
                    ));
                }
                self.descriptor
                    .callbacks
                    .get(record.callback_id.index())
                    .ok_or_else(|| {
                        ExactReplayStepError::InvalidLog("unknown callback index".into())
                    })?;
                self.executions.push(record);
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
    ) -> Result<&EndpointDescriptor, ExactReplayStepError> {
        self.descriptor
            .callbacks
            .get(callback)
            .and_then(|c| {
                c.endpoints
                    .iter()
                    .find(|p| p.direction == direction && p.ordinal == ordinal)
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
        self.validate_replayed()
    }
    pub fn execution_count(&self) -> usize {
        self.executions.len()
    }
    /// Upper bound for a source cache when reproducing this trace without extra
    /// publications. Includes logged source values and unlogged output identities.
    pub fn source_capacity(&self, channel: &str) -> usize {
        let mut headers: HashSet<_> = self
            .payloads
            .keys()
            .filter(|(name, _)| name == channel)
            .map(|(_, header)| *header)
            .collect();
        for record in &self.executions {
            if self.is_skipped_index(record.callback_id.index()) {
                continue;
            }
            for output in record.outputs.iter() {
                if self
                    .endpoint(
                        record.callback_id.index(),
                        Direction::Published,
                        output.ordinal,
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
            let log = ReplayLog::descriptor(LogSerializer::Json, Some(&bytes)).unwrap();
            let result = log.validate_replayed();
            assert_eq!(result.is_ok(), mode == ExecutionLogMode::Full);
            if let Err(error) = result {
                assert!(error.to_string().contains("not fully recorded"));
            }
        }
    }

    #[test]
    fn logging_callbacks_are_skipped_by_default_and_can_be_overridden() {
        let descriptor = ExecutionDescriptor {
            callbacks: vec![
                CallbackDescriptor {
                    name: "LoggingCallback[0]".into(),
                    mode: ExecutionLogMode::DurationOnly,
                    endpoints: vec![],
                },
                CallbackDescriptor {
                    name: "work".into(),
                    mode: ExecutionLogMode::Full,
                    endpoints: vec![],
                },
                CallbackDescriptor {
                    name: "metrics".into(),
                    mode: ExecutionLogMode::Full,
                    endpoints: vec![],
                },
            ],
            logged_channels: vec![],
        };
        let bytes = serde_json::to_vec(&descriptor).unwrap();
        let mut log = ReplayLog::descriptor(LogSerializer::Json, Some(&bytes))
            .unwrap()
            .with_skipped_callbacks(|name| name == "metrics");
        assert!(log.is_skipped_index(0));
        assert!(!log.is_skipped_index(1));
        assert!(log.is_skipped_index(2));
        assert_eq!(log.skipped_callbacks().len(), 2);
        log.executions = (0..3)
            .map(|index| ExecutionRecord {
                callback_id: CallbackId::from_index(index).unwrap(),
                execution_time: FrameworkTime::from_nanos(0),
                body_duration_ns: 0,
                inputs: Default::default(),
                outputs: Default::default(),
                outcome: Outcome::Committed,
                truncated: 0,
            })
            .collect();
        log.retain_replayed_executions();
        assert_eq!(log.execution_count(), 1);
        assert_eq!(log.executions[0].callback_id.index(), 1);
        let log = log.clear_skiplist();
        assert!(log.skipped_callbacks().is_empty());
        assert!(log.validate_replayed().is_err());
    }
}
