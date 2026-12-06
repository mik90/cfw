//! Live execution logging through the graph's pub/sub channels.
//!
//! Each recorded callback owns a publisher. `LogSession` consumes the matching
//! captures; there is no shared recorder queue or cross-thread drain.
use crate::BuiltGraph;
use callback::{
    Callback, CallbackName, Context, LoanError, Publisher,
    execution_log_schema::{
        CallbackDescriptor, Direction, EndpointDescriptor, ExecutionDescriptor, ExecutionLogMode,
        ExecutionLogModes, ExecutionRecord, InternTables, Iox2EventRecord, LoggedIox2Event,
        LoggedMessage, MAX_RECORDED_EVENTS, MAX_RECORDED_MESSAGES, Outcome, Transport,
    },
    message::MessageHeader,
    time::FrameworkTime,
};
#[cfg(feature = "iceoryx2")]
use callback::iox2::EventObserver;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

/// Publishers for every callback with execution logging enabled.
pub struct ExecutionLogPublishers<'graph_storage> {
    pub records: BTreeMap<CallbackName, Publisher<'graph_storage, ExecutionRecord>>,
    pub iox2_events: BTreeMap<CallbackName, Publisher<'graph_storage, Iox2EventRecord>>,
}

/// Persisted execution-log metadata. Contains no live records.
#[derive(Clone)]
pub struct ExecutionLogMetadata {
    pub descriptor: ExecutionDescriptor,
    pub intern_tables: InternTables,
    dropped_records: Arc<AtomicUsize>,
    dropped_iox2_event_records: Arc<AtomicUsize>,
}
impl ExecutionLogMetadata {
    pub fn dropped(&self) -> usize {
        self.dropped_records.load(Ordering::Relaxed)
            + self.dropped_iox2_event_records.load(Ordering::Relaxed)
    }
    pub fn dropped_records(&self) -> usize {
        self.dropped_records.load(Ordering::Relaxed)
    }
    pub fn dropped_iox2_event_records(&self) -> usize {
        self.dropped_iox2_event_records.load(Ordering::Relaxed)
    }
}

impl<'graph_storage> BuiltGraph<'graph_storage> {
    /// Wrap callbacks so their execution records and observed iox2 events are
    /// published instead of collected in a shared queue.
    pub fn with_execution_log(
        self,
        modes: ExecutionLogModes,
        mut publishers: ExecutionLogPublishers<'graph_storage>,
    ) -> Result<(Self, ExecutionLogMetadata), String> {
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
        let dropped_iox2_event_records = Arc::new(AtomicUsize::new(0));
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
            });
            if mode == ExecutionLogMode::Off {
                return Ok(callback);
            }
            let record_publisher = publishers
                .records
                .remove(name)
                .ok_or_else(|| format!("missing execution log publisher for '{name}'"))?;
            let event_publisher = publishers
                .iox2_events
                .remove(name)
                .ok_or_else(|| format!("missing iox2 event publisher for '{name}'"))?;
            let callback_id = intern_tables
                .callbacks
                .lookup_by_value(name)
                .expect("callback must be interned");
            let event_endpoints = endpoints
                .iter()
                .filter(|endpoint| {
                    endpoint.direction == Direction::Received
                        && endpoint.transport == Transport::Iox2Event
                })
                .cloned()
                .collect();
            Ok::<_, String>(Box::new(ExecutionLogRecorded {
                callback,
                record_publisher,
                event_publisher: Arc::new(Mutex::new(event_publisher)),
                dropped_records: Arc::clone(&dropped_records),
                dropped_iox2_event_records: Arc::clone(&dropped_iox2_event_records),
                event_endpoints,
                callback_id,
                mode,
                active: None,
            }) as Box<dyn Callback + 'graph_storage>)
        })?;
        if !publishers.records.is_empty() || !publishers.iox2_events.is_empty() {
            return Err("execution log publishers do not match graph callbacks".into());
        }
        let metadata = ExecutionLogMetadata {
            descriptor: ExecutionDescriptor {
                callbacks: descriptors,
                logged_channels: Vec::new(),
            },
            intern_tables,
            dropped_records,
            dropped_iox2_event_records,
        };
        Ok((graph, metadata))
    }
}

/// Reject endpoint layouts whose recorded groups exceed the record capacity.
fn validate_record_capacity(name: &str, endpoints: &[EndpointDescriptor]) -> Result<(), String> {
    let count = |direction, events: bool| {
        endpoints
            .iter()
            .filter(|endpoint| {
                endpoint.direction == direction
                    && (endpoint.transport == Transport::Iox2Event) == events
            })
            .count()
    };
    let groups = [
        (
            "received message",
            count(Direction::Received, false),
            MAX_RECORDED_MESSAGES,
        ),
        (
            "published message",
            count(Direction::Published, false),
            MAX_RECORDED_MESSAGES,
        ),
        (
            "received event",
            count(Direction::Received, true),
            MAX_RECORDED_EVENTS,
        ),
        (
            "published event",
            count(Direction::Published, true),
            MAX_RECORDED_EVENTS,
        ),
    ];
    for (group, count, cap) in groups {
        if count > cap {
            return Err(format!(
                "callback '{name}' has {count} {group} endpoints; execution log records at most {cap}"
            ));
        }
    }
    Ok(())
}

struct ExecutionLogRecorded<'graph_storage> {
    callback: Box<dyn Callback + 'graph_storage>,
    record_publisher: Publisher<'graph_storage, ExecutionRecord>,
    event_publisher: Arc<Mutex<Publisher<'graph_storage, Iox2EventRecord>>>,
    dropped_records: Arc<AtomicUsize>,
    dropped_iox2_event_records: Arc<AtomicUsize>,
    event_endpoints: Vec<EndpointDescriptor>,
    callback_id: callback::string_interner::CallbackId,
    mode: ExecutionLogMode,
    active: Option<ActiveExecution>,
}

struct ActiveExecution {
    record: ExecutionRecord,
    /// Wall-clock body start, cleared once the body returns normally.
    body_started: Option<Instant>,
}

impl ExecutionLogRecorded<'_> {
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
impl Callback for ExecutionLogRecorded<'_> {
    fn outputs_are_local(&self) -> bool {
        self.callback.outputs_are_local()
    }
    fn reset_inputs(&mut self) -> Result<(), callback::CallbackError> {
        self.callback.reset_inputs()
    }
    fn stage_iox2_event(
        &mut self,
        ordinal: usize,
        event_id: usize,
        count: u64,
    ) -> Result<(), callback::CallbackError> {
        self.callback.stage_iox2_event(ordinal, event_id, count)
    }
    fn recording_endpoints(&self) -> Option<Vec<EndpointDescriptor>> {
        self.callback.recording_endpoints()
    }
    fn has_iox2_endpoints(&self) -> bool {
        self.callback.has_iox2_endpoints()
    }
    fn has_triggering_inputs(&self) -> bool {
        self.callback.has_triggering_inputs()
    }
    fn visit_prepared_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        self.callback.visit_prepared_messages(visit);
    }
    fn visit_pending_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        self.callback.visit_pending_messages(visit);
    }
    fn visit_prepared_iox2_events(&self, visit: &mut dyn FnMut(LoggedIox2Event)) {
        self.callback.visit_prepared_iox2_events(visit);
    }
    fn visit_pending_iox2_events(&self, visit: &mut dyn FnMut(LoggedIox2Event)) {
        self.callback.visit_pending_iox2_events(visit);
    }
    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        self.callback.set_waker(wake);
    }
    fn has_pending_inputs(&self) -> bool {
        self.callback.has_pending_inputs()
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
    fn finish_inputs(&mut self) {
        self.callback.finish_inputs();
    }
    #[cfg(feature = "iceoryx2")]
    fn take_iox2_events<'a>(
        &mut self,
        visit: &mut dyn FnMut(callback::iox2::Iox2EventRegistration<'a>),
    ) where
        Self: 'a,
    {
        let mut registrations = Vec::new();
        self.callback
            .take_iox2_events(&mut |registration| registrations.push(registration));
        if self.mode != ExecutionLogMode::Full {
            for registration in registrations {
                visit(registration);
            }
            return;
        }
        assert_eq!(
            self.event_endpoints.len(),
            registrations.len(),
            "event registrations must match execution log metadata"
        );
        for (mut registration, endpoint) in registrations.into_iter().zip(&self.event_endpoints) {
            assert_eq!(
                registration.channel, endpoint.channel,
                "event registration order must match metadata"
            );
            let previous = registration.observer.take();
            let publisher = Arc::clone(&self.event_publisher);
            let dropped = Arc::clone(&self.dropped_iox2_event_records);
            let callback_id = self.callback_id;
            let ordinal = endpoint.ordinal;
            registration.observer = Some(EventObserver::new(move |observed_at, event| {
                if let Some(previous) = &previous {
                    previous(observed_at, event);
                }
                let mut publisher = publisher.lock().unwrap_or_else(|p| p.into_inner());
                let mut header = MessageHeader::new(observed_at);
                header.publisher_index = publisher.publisher_index();
                let record = Iox2EventRecord {
                    callback_id,
                    observed_at,
                    iox2_event: LoggedIox2Event {
                        ordinal,
                        event_id: event.event_id.as_value(),
                        count: event.count,
                    },
                };
                if publisher.publish_with_header(header, record).is_err() {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            }));
            visit(registration);
        }
    }
    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        let mut record = ExecutionRecord {
            callback_id: self.callback_id,
            execution_time: context.now(),
            body_duration_ns: 0,
            inputs: Default::default(),
            iox2_events: Default::default(),
            output_iox2_events: Default::default(),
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
            self.callback.visit_prepared_iox2_events(&mut |event| {
                if !record.iox2_events.push(event) {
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
                self.callback.visit_pending_iox2_events(&mut |event| {
                    if !active.record.output_iox2_events.push(event) {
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
                active.record.output_iox2_events.clear();
            }
            self.publish_record(active.record);
        }
        self.callback.discard_outputs();
    }
}
