//! Live execution logging through the graph's pub/sub channels.
//!
//! Each recorded callback owns a publisher. A logging scope consumes the matching
//! captures; there is no shared recorder queue or cross-thread drain.
use crate::BuiltGraph;
use callback::{
    Callback, CallbackInfo, CallbackName, Context, LoanError, Publisher,
    execution_log_schema::{
        CallbackDescriptor, Direction, EndpointDescriptor, ExecutionDescriptor, ExecutionLogMode,
        ExecutionLogModes, ExecutionRecord, InternTables, LoggedMessage, MAX_RECORDED_MESSAGES,
        Outcome, TransportKind,
    },
    message::MessageHeader,
    string_interner::CallbackId,
    time::FrameworkTime,
};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

/// Publishers for every callback with execution logging enabled.
pub struct ExecutionLogPublishers<'graph_storage> {
    pub records: HashMap<CallbackName, Box<dyn ExecutionLogPublisher + 'graph_storage>>,
}

/// Transport-neutral sink for one callback's completed execution records.
pub trait ExecutionLogPublisher: Send {
    /// Channel-local index stamped into each published record header.
    fn publisher_index(&self) -> u32;
    /// Publish one completed record, returning false if it was dropped.
    fn publish_with_header(&mut self, header: MessageHeader, record: ExecutionRecord) -> bool;
}

impl ExecutionLogPublisher for Publisher<'_, ExecutionRecord> {
    fn publisher_index(&self) -> u32 {
        Publisher::publisher_index(self)
    }

    fn publish_with_header(&mut self, header: MessageHeader, record: ExecutionRecord) -> bool {
        Publisher::publish_with_header(self, header, record).is_ok()
    }
}

/// Persisted execution-log metadata. Contains no live records.
#[derive(Clone)]
pub struct ExecutionLogMetadata {
    descriptor: ExecutionDescriptor,
    intern_tables: InternTables,
    dropped_records: Arc<AtomicUsize>,
}
impl ExecutionLogMetadata {
    pub fn descriptor(&self) -> &ExecutionDescriptor {
        &self.descriptor
    }
    pub fn intern_tables(&self) -> &InternTables {
        &self.intern_tables
    }
    pub fn dropped_records(&self) -> usize {
        self.dropped_records.load(Ordering::Relaxed)
    }
}

impl<'graph_storage> BuiltGraph<'graph_storage> {
    /// Wrap callbacks so their execution records are published instead of
    /// collected in a shared queue.
    pub fn with_execution_log<'publishers>(
        self,
        modes: ExecutionLogModes,
        publishers: ExecutionLogPublishers<'publishers>,
    ) -> Result<(Self, ExecutionLogMetadata), String>
    where
        'publishers: 'graph_storage,
    {
        let metadata = prepare_execution_log_metadata(&self, &modes, [])?;
        let graph = self.with_execution_log_prepared(metadata.clone(), publishers)?;
        Ok((graph, metadata))
    }

    /// Wrap callbacks using metadata prepared for this graph, optionally
    /// including planned callbacks that were appended after preparation.
    pub fn with_execution_log_prepared<'publishers>(
        self,
        metadata: ExecutionLogMetadata,
        mut publishers: ExecutionLogPublishers<'publishers>,
    ) -> Result<Self, String>
    where
        'publishers: 'graph_storage,
    {
        let callbacks: Vec<_> = self.callback_infos().collect();
        let descriptors = &metadata.descriptor.callbacks;
        if descriptors.len() != callbacks.len() {
            return Err("execution log metadata does not match graph callbacks".into());
        }
        let mut callback_ids = Vec::with_capacity(callbacks.len());
        for (index, (descriptor, (name, info))) in
            descriptors.iter().zip(callbacks.iter()).enumerate()
        {
            if descriptor.name.as_str() != name.as_str() {
                return Err(format!(
                    "execution log descriptor '{}' does not match callback '{name}'",
                    descriptor.name
                ));
            }
            if descriptor.endpoints != info.recording_endpoints {
                return Err(format!(
                    "execution log endpoints for callback '{name}' do not match graph metadata"
                ));
            }
            if descriptor.mode == ExecutionLogMode::Full {
                validate_record_capacity(name, &info.recording_endpoints)?;
            }
            let callback_id = CallbackId::from_index(index)
                .ok_or_else(|| format!("execution log callback ID overflow for '{name}'"))?;
            if metadata
                .intern_tables
                .callbacks
                .try_lookup_by_id(callback_id)
                != Some(name.as_str())
            {
                return Err(format!(
                    "callback '{name}' does not match execution log intern table ID {index}"
                ));
            }
            for endpoint in &info.recording_endpoints {
                if metadata
                    .intern_tables
                    .channels
                    .lookup_by_value(endpoint.channel.as_str())
                    .is_none()
                {
                    return Err(format!(
                        "channel '{}' is absent from execution log intern tables",
                        endpoint.channel
                    ));
                }
            }
            callback_ids.push(callback_id);
        }
        let dropped_records = Arc::clone(&metadata.dropped_records);
        let graph = self.try_map_callbacks(|index, name, _info, callback| {
            let descriptor = &descriptors[index];
            let mode = descriptor.mode;
            if mode == ExecutionLogMode::Off {
                return Ok(callback);
            }
            let record_publisher = publishers
                .records
                .remove(name)
                .ok_or_else(|| format!("missing execution log publisher for '{name}'"))?;
            Ok::<_, String>(Box::new(ExecutionLogRecorded {
                callback,
                record_publisher,
                dropped_records: Arc::clone(&dropped_records),
                callback_id: callback_ids[index],
                mode,
                active: None,
            }) as Box<dyn Callback + 'graph_storage>)
        })?;
        if !publishers.records.is_empty() {
            return Err("execution log publishers do not match graph callbacks".into());
        }
        Ok(graph)
    }
}

/// Prepare metadata for existing graph callbacks plus callbacks that will be
/// appended before [`BuiltGraph::with_execution_log_prepared`] is called.
pub fn prepare_execution_log_metadata(
    graph: &BuiltGraph<'_>,
    modes: &ExecutionLogModes,
    extra_callbacks: impl IntoIterator<Item = (CallbackName, CallbackInfo)>,
) -> Result<ExecutionLogMetadata, String> {
    let extra_callbacks: Vec<_> = extra_callbacks.into_iter().collect();
    let mut known: std::collections::HashSet<CallbackName> = graph
        .callback_infos()
        .map(|(name, _)| name.clone())
        .collect();
    for (name, _) in &extra_callbacks {
        if !known.insert(name.clone()) {
            return Err(format!("duplicate planned execution log callback '{name}'"));
        }
    }
    for name in modes.callbacks.keys() {
        if !known.contains(name) {
            return Err(format!("unknown execution log callback '{name}'"));
        }
    }
    let mut intern_tables = graph.metadata().intern_tables();
    let mut descriptors = Vec::with_capacity(known.len());
    for (name, info) in graph
        .callback_infos()
        .chain(extra_callbacks.iter().map(|(name, info)| (name, info)))
    {
        let mode = modes.mode_for(name.as_str());
        let endpoints = info.recording_endpoints.clone();
        descriptors.push(CallbackDescriptor {
            name: name.clone(),
            mode,
            endpoints,
        });
        if intern_tables
            .callbacks
            .lookup_by_value(name.as_str())
            .is_none()
        {
            intern_tables.callbacks.intern(name.as_str());
        }
        for channel in &info.channel_names {
            if !channel.as_str().is_empty()
                && intern_tables
                    .channels
                    .lookup_by_value(channel.as_str())
                    .is_none()
            {
                intern_tables.channels.intern(channel.as_str());
            }
        }
    }
    Ok(ExecutionLogMetadata {
        descriptor: ExecutionDescriptor {
            callbacks: descriptors,
            logged_channels: Vec::new(),
        },
        intern_tables,
        dropped_records: Arc::new(AtomicUsize::new(0)),
    })
}

/// Reject endpoint layouts whose recorded groups exceed the record capacity.
fn validate_record_capacity(name: &str, endpoints: &[EndpointDescriptor]) -> Result<(), String> {
    let count = |direction| {
        endpoints
            .iter()
            .filter(|endpoint| {
                endpoint.direction == direction && endpoint.kind != TransportKind::ForeignTrigger
            })
            .count()
    };
    for (group, direction) in [
        ("received message", Direction::Received),
        ("published message", Direction::Published),
    ] {
        let count = count(direction);
        if count > MAX_RECORDED_MESSAGES {
            return Err(format!(
                "callback '{name}' has {count} {group} endpoints; execution log records at most {MAX_RECORDED_MESSAGES}"
            ));
        }
    }
    Ok(())
}

struct ExecutionLogRecorded<'graph_storage, 'publishers> {
    callback: Box<dyn Callback + 'graph_storage>,
    record_publisher: Box<dyn ExecutionLogPublisher + 'publishers>,
    dropped_records: Arc<AtomicUsize>,
    callback_id: callback::string_interner::CallbackId,
    mode: ExecutionLogMode,
    active: Option<ActiveExecution>,
}

struct ActiveExecution {
    record: ExecutionRecord,
    /// Wall-clock body start, cleared once the body returns normally.
    body_started: Option<Instant>,
}

impl ExecutionLogRecorded<'_, '_> {
    fn publish_record(&mut self, record: ExecutionRecord) {
        let mut header = MessageHeader::new(record.execution_time);
        header.publisher_index = self.record_publisher.publisher_index();
        if !self.record_publisher.publish_with_header(header, record) {
            self.dropped_records.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Callback for ExecutionLogRecorded<'_, '_> {
    fn reset_inputs(&mut self) -> Result<(), callback::CallbackError> {
        self.callback.reset_inputs()
    }

    fn visit_messages(&self, phase: callback::MessagePhase, visit: &mut dyn FnMut(LoggedMessage)) {
        self.callback.visit_messages(phase, visit);
    }

    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        self.callback.set_waker(wake);
    }

    fn has_pending_triggering_inputs(&self) -> bool {
        self.callback.has_pending_triggering_inputs()
    }

    fn update_inputs(&mut self) {
        self.callback.update_inputs();
    }

    fn required_inputs_available(&self) -> bool {
        self.callback.required_inputs_available()
    }

    fn required_inputs_ready(&self) -> bool {
        self.callback.required_inputs_ready()
    }

    fn visit_endpoints(&self, visitor: &mut dyn callback::CallbackEndpointVisitor) {
        self.callback.visit_endpoints(visitor);
    }

    fn finish_inputs(&mut self) {
        self.callback.finish_inputs();
    }

    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        let mut record = ExecutionRecord {
            callback_id: self.callback_id,
            execution_time: context.now(),
            body_duration_ns: 0,
            inputs: Default::default(),
            outputs: Default::default(),
            // Pessimistic until the body returns; a panic leaves this outcome
            // for the drop path to publish.
            outcome: Outcome::BodyPanicked,
            truncated: 0,
        };
        if self.mode == ExecutionLogMode::Full {
            callback::visit_prepared_messages(self.callback.as_ref(), &mut |message| {
                if !record.inputs.push(message) {
                    record.truncated += 1;
                }
            });
        }
        self.active = Some(ActiveExecution {
            record,
            body_started: Some(Instant::now()),
        });
        let result = self.callback.run(context);
        if let Some(active) = &mut self.active {
            let started = active
                .body_started
                .take()
                .expect("body must still be active");
            active.record.body_duration_ns =
                started.elapsed().as_nanos().try_into().unwrap_or(u64::MAX);
            active.record.outcome = match &result {
                Ok(()) => Outcome::Cancelled,
                Err(error) => Outcome::BodyError(*error),
            };
        }
        result
    }

    fn flush_outputs(&mut self, time: FrameworkTime) {
        if let Some(active) = &mut self.active {
            active.record.outcome = Outcome::CommitPanicked;
            if self.mode == ExecutionLogMode::Full {
                callback::visit_pending_messages(self.callback.as_ref(), &mut |mut message| {
                    message.header.published_at = time;
                    if !active.record.outputs.push(message) {
                        active.record.truncated += 1;
                    }
                });
            }
        }
        self.callback.flush_outputs(time);
        if let Some(mut active) = self.active.take() {
            active.record.outcome = Outcome::Committed;
            self.publish_record(active.record);
        }
    }

    fn discard_outputs(&mut self) {
        if let Some(mut active) = self.active.take() {
            if let Some(started) = active.body_started.take() {
                active.record.body_duration_ns =
                    started.elapsed().as_nanos().try_into().unwrap_or(u64::MAX);
            }
            if active.record.outcome != Outcome::CommitPanicked {
                active.record.outputs.clear();
            }
            self.publish_record(active.record);
        }
        self.callback.discard_outputs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GraphBuilder;
    use callback::execution_log_schema::{
        CallbackDescriptor, Direction, EndpointDescriptor, TransportId,
    };

    #[test]
    fn prepared_execution_log_rejects_descriptor_endpoint_mismatch() {
        let mut builder = GraphBuilder::new();
        builder.add_callback("work", || Ok(|_: FrameworkTime| Ok(())));
        let graph = builder.build().unwrap();

        let mut intern_tables = InternTables::default();
        intern_tables.callbacks.intern("work");
        intern_tables.channels.intern("bogus");
        let metadata = ExecutionLogMetadata {
            descriptor: ExecutionDescriptor {
                callbacks: vec![CallbackDescriptor {
                    name: CallbackName::new("work"),
                    mode: ExecutionLogMode::Full,
                    endpoints: vec![EndpointDescriptor {
                        ordinal: 0,
                        channel: "bogus".into(),
                        direction: Direction::Received,
                        transport: TransportId::NATIVE,
                        kind: TransportKind::Message,
                        payload_type: "u64".into(),
                        publisher_index: None,
                    }],
                }],
                logged_channels: Vec::new(),
            },
            intern_tables,
            dropped_records: Arc::new(AtomicUsize::new(0)),
        };
        let error = match graph.with_execution_log_prepared(
            metadata,
            ExecutionLogPublishers {
                records: HashMap::new(),
            },
        ) {
            Ok(_) => panic!("endpoint mismatch must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("endpoints"));
    }
}
