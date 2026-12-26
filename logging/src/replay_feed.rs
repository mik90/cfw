//! Shared streaming input selection for simulated and wall-clock-paced replay.
use crate::{BoxedLogError, OwnedLogEntry, ReplaySource, SortedLogStreamReader};
use callback::{ChannelName, execution_log_schema::*, time::FrameworkTime};
use std::collections::{BTreeMap, HashSet};
pub struct ReplayFeed<'a> {
    reader: SortedLogStreamReader,
    sources: BTreeMap<ChannelName, ReplaySource<'a>>,
    descriptor: Option<ExecutionDescriptor>,
    denied: HashSet<ChannelName>,
    pending: Option<OwnedLogEntry>,
    exhausted: bool,
    failed: bool,
    last_time: Option<FrameworkTime>,
}
impl<'a> ReplayFeed<'a> {
    pub fn new(
        reader: SortedLogStreamReader,
        sources: impl IntoIterator<Item = ReplaySource<'a>>,
        denied: HashSet<ChannelName>,
    ) -> Result<Self, BoxedLogError> {
        crate::incompleteness::reject_incomplete_recording(
            reader.artifact(crate::incompleteness::RECORDING_INCOMPLETENESS_ARTIFACT),
        )?;
        let serializer = reader.serializer();
        let mut map = BTreeMap::new();
        for mut source in sources {
            let name = ChannelName::new(source.channel());
            if name.as_str() == EXECUTION_LOG_CHANNEL {
                return Err(format!("reserved replay source channel '{name}'").into());
            }
            source.set_serializer(serializer);
            if map.insert(name.clone(), source).is_some() {
                return Err(format!("duplicate replay source for '{name}'").into());
            }
        }
        for channel in reader.channel_names() {
            if channel.as_str() != EXECUTION_LOG_CHANNEL
                && !denied.contains(channel)
                && !map.contains_key(channel)
            {
                return Err(format!(
                    "no replay source for channel '{channel}' (add a source or explicitly deny it)"
                )
                .into());
            }
        }
        let descriptor = reader
            .artifact(EXECUTION_LOG_DESCRIPTOR_ARTIFACT)
            .map(|bytes| serializer.deserialize::<ExecutionDescriptor>(bytes))
            .transpose()?;
        if let Some(descriptor) = &descriptor {
            let tables = crate::intern_tables::decode_intern_tables(
                &serializer,
                reader.artifact(crate::INTERN_TABLES_ARTIFACT),
            )?;
            crate::intern_tables::validate_descriptor_tables(&tables, descriptor)?;
            let mut names = HashSet::new();
            for callback in &descriptor.callbacks {
                if !names.insert(&callback.name) {
                    return Err(
                        format!("duplicate recorded callback name '{}'", callback.name).into(),
                    );
                }
                let mut endpoints = HashSet::new();
                for endpoint in &callback.endpoints {
                    if !endpoints
                        .insert((endpoint.direction == Direction::Received, endpoint.ordinal))
                    {
                        return Err(
                            format!("duplicate endpoint ordinal on '{}'", callback.name).into()
                        );
                    }
                }
            }
        }
        let mut feed = Self {
            reader,
            sources: map,
            descriptor,
            denied,
            pending: None,
            exhausted: false,
            failed: false,
            last_time: None,
        };
        feed.advance(&mut || true)?;
        Ok(feed)
    }
    pub fn next_time(&self) -> Option<FrameworkTime> {
        self.pending.as_ref().map(|entry| entry.header.published_at)
    }
    pub fn exhausted(&self) -> bool {
        self.exhausted
    }
    pub fn last_time(&self) -> Option<FrameworkTime> {
        self.last_time
    }
    fn advance(&mut self, running: &mut impl FnMut() -> bool) -> Result<(), BoxedLogError> {
        self.pending = None;
        while running() {
            let Some(entry) = self.reader.next_entry()? else {
                self.exhausted = true;
                break;
            };
            self.last_time = Some(entry.header.published_at);
            if self.denied.contains(&entry.channel_name) {
                continue;
            }
            if entry.channel_name.as_str() == EXECUTION_LOG_CHANNEL {
                let record: ExecutionRecord = self
                    .reader
                    .serializer()
                    .deserialize(&entry.serialized_body)?;
                let descriptor = self
                    .descriptor
                    .as_ref()
                    .ok_or("execution record has no descriptor")?;
                if record.callback_id.index() >= descriptor.callbacks.len()
                    || record.execution_time != entry.header.published_at
                {
                    return Err("invalid execution record index or timestamp".into());
                }
                continue;
            }
            self.pending = Some(entry);
            return Ok(());
        }
        Ok(())
    }
    /// Publish all selected entries through `time`, preserving stable log order.
    pub fn inject_due(
        &mut self,
        time: FrameworkTime,
    ) -> Result<Option<FrameworkTime>, BoxedLogError> {
        self.inject_due_while(time, || true)
    }
    /// Interruptible between entries, including skipped metadata. None may mean
    /// paused scanning rather than EOF; inspect exhausted() to distinguish them.
    pub fn inject_due_while(
        &mut self,
        time: FrameworkTime,
        mut running: impl FnMut() -> bool,
    ) -> Result<Option<FrameworkTime>, BoxedLogError> {
        if self.failed {
            return Err("replay feed failed previously".into());
        }
        let result = (|| {
            if self.pending.is_none() && !self.exhausted {
                self.advance(&mut running)?;
            }
            while self
                .pending
                .as_ref()
                .is_some_and(|entry| entry.header.published_at <= time)
                && running()
            {
                let entry = self.pending.take().expect("checked a pending entry");
                self.sources
                    .get_mut(&entry.channel_name)
                    .expect("every captured channel has a replay source")
                    .inject(entry.header, &entry.serialized_body)
                    .map_err(|e| {
                        format!(
                            "replay channel '{}' at {}: {e}",
                            entry.channel_name, entry.header.published_at
                        )
                    })?;
                self.advance(&mut running)?;
            }
            Ok(self.next_time())
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}
