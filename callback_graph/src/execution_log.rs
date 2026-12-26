//! Live execution logging through the graph's pub/sub channels.
//!
//! Each recorded callback owns a publisher. A logging scope consumes the matching
//! captures; there is no shared recorder queue or cross-thread drain.
use crate::BuiltGraph;
use callback::{
    Callback, CallbackName, Context, LoanError, Publisher,
    execution_log_schema::{
        CallbackDescriptor, Direction, EndpointDescriptor, ExecutionDescriptor, ExecutionLogMode,
        ExecutionLogModes, ExecutionRecord, InternTables, LoggedMessage, MAX_RECORDED_MESSAGES,
        Outcome, TransportKind,
    },
    message::MessageHeader,
    time::FrameworkTime,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

/// Publishers for every callback with execution logging enabled.
pub struct ExecutionLogPublishers<'graph_storage> {
    pub records: BTreeMap<CallbackName, Publisher<'graph_storage, ExecutionRecord>>,
}

/// Persisted execution-log metadata. Contains no live records.
#[derive(Clone)]
pub struct ExecutionLogMetadata {
    pub descriptor: ExecutionDescriptor,
    pub intern_tables: InternTables,
    dropped_records: Arc<AtomicUsize>,
}
impl ExecutionLogMetadata {
    pub fn dropped(&self) -> usize {
        self.dropped_records.load(Ordering::Relaxed)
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
        mut publishers: ExecutionLogPublishers<'publishers>,
    ) -> Result<(Self, ExecutionLogMetadata), String>
    where
        'publishers: 'graph_storage,
    {
        for name in modes.callbacks.keys() {
            if self
                .metadata()
                .callback_names
                .lookup_by_value(name)
                .is_none()
            {
                return Err(format!("unknown execution log callback '{name}'"));
            }
        }
        let intern_tables = self.metadata().intern_tables();
        let dropped_records = Arc::new(AtomicUsize::new(0));
        let mut descriptors = Vec::new();
        let graph = self.try_map_callbacks(|_index, name, callback| {
            let mode = modes.mode_for(name);
            let endpoints = match (mode, callback.recording_endpoints()) {
                (ExecutionLogMode::Full, None) => {
                    return Err(format!(
                        "callback '{name}' does not implement execution log metadata"
                    ));
                }
                (_, endpoints) => endpoints.unwrap_or_default(),
            };
            if mode == ExecutionLogMode::Full {
                validate_record_capacity(name, &endpoints)?;
            }
            descriptors.push(CallbackDescriptor {
                name: name.clone(),
                mode,
                endpoints: endpoints.clone(),
                skip_replay: callback.skip_replay(),
            });
            if mode == ExecutionLogMode::Off {
                return Ok(callback);
            }
            let record_publisher = publishers
                .records
                .remove(name)
                .ok_or_else(|| format!("missing execution log publisher for '{name}'"))?;
            let callback_id = intern_tables
                .callbacks
                .lookup_by_value(name)
                .expect("callback must be interned");
            Ok::<_, String>(Box::new(ExecutionLogRecorded {
                callback,
                record_publisher,
                dropped_records: Arc::clone(&dropped_records),
                callback_id,
                mode,
                active: None,
            }) as Box<dyn Callback + 'graph_storage>)
        })?;
        if !publishers.records.is_empty() {
            return Err("execution log publishers do not match graph callbacks".into());
        }
        let metadata = ExecutionLogMetadata {
            descriptor: ExecutionDescriptor {
                callbacks: descriptors,
                logged_channels: Vec::new(),
            },
            intern_tables,
            dropped_records,
        };
        Ok((graph, metadata))
    }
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
    record_publisher: Publisher<'publishers, ExecutionRecord>,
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
        if self
            .record_publisher
            .publish_with_header(header, record)
            .is_err()
        {
            self.dropped_records.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Callback for ExecutionLogRecorded<'_, '_> {
    fn outputs_are_local(&self) -> bool {
        self.callback.outputs_are_local()
    }

    fn reset_inputs(&mut self) -> Result<(), callback::CallbackError> {
        self.callback.reset_inputs()
    }

    fn recording_endpoints(
        &self,
    ) -> Option<Vec<callback::execution_log_schema::EndpointDescriptor>> {
        self.callback.recording_endpoints()
    }

    fn skip_replay(&self) -> bool {
        self.callback.skip_replay()
    }

    fn has_triggering_inputs(&self) -> bool {
        self.callback.has_triggering_inputs()
    }

    fn required_input_slots(&self) -> usize {
        self.callback.required_input_slots()
    }

    fn visit_prepared_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        self.callback.visit_prepared_messages(visit);
    }

    fn visit_pending_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        self.callback.visit_pending_messages(visit);
    }

    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        self.callback.set_waker(wake);
    }

    fn has_pending_triggering_inputs(&self) -> bool {
        self.callback.has_pending_triggering_inputs()
    }

    fn visit_channel_names(&self, visit: &mut dyn FnMut(&str)) {
        self.callback.visit_channel_names(visit);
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

    fn required_input_count(&self) -> Option<usize> {
        self.callback.required_input_count()
    }

    fn visit_readiness_snapshots(&self, visit: &mut dyn FnMut(callback::ReadinessSnapshot<'_>)) {
        self.callback.visit_readiness_snapshots(visit);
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
            self.callback.visit_prepared_messages(&mut |message| {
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
                self.callback.visit_pending_messages(&mut |mut message| {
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
