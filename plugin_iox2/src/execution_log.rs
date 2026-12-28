//! iceoryx2 execution-log transport and zero-copy record mirror.
use callback::{
    CallbackName, LoanError, StaticVec as RecordStaticVec,
    execution_log_schema::{
        EXECUTION_LOG_CHANNEL, ExecutionRecord, LoggedMessage, MAX_RECORDED_MESSAGES, Outcome,
    },
    loggable::{LogSerializer, Loggable},
    message::MessageHeader,
    string_interner::CallbackId,
    time::FrameworkTime,
};
use callback_graph::{
    BuildError,
    capture::{CaptureError, CaptureFailureKind, CaptureVisitor, SerializedCapture, failure},
    execution_log::{ExecutionLogPublisher, ExecutionLogPublishers},
};
use callback_iox2::{
    Iox2ChannelConfig, Iox2ChannelPlan, Iox2ChannelStorage, Iox2Notification, Iox2Publisher,
    Iox2PublisherKey, Iox2Runtime, Iox2Subscriber, Iox2SubscriberKey, WireHeader,
};
use iceoryx2::prelude::ZeroCopySend;
use iceoryx2_bb_container::vector::{StaticVec as Iox2StaticVec, Vector};
use logging::{
    Capture,
    execution_log::{
        ExecutionLogBinding, ExecutionLogChannelPlan, ExecutionLogChannelStorage,
        ExecutionLogTransport,
    },
};
use std::{collections::HashMap, sync::Arc};

const OUTCOME_COMMITTED: u32 = 0;
const OUTCOME_BODY_ERROR: u32 = 1;
const OUTCOME_BODY_PANICKED: u32 = 2;
const OUTCOME_CANCELLED: u32 = 3;
const OUTCOME_COMMIT_PANICKED: u32 = 4;

const LOAN_CAPACITY_REACHED: u32 = 0;
const ARENA_EXHAUSTED: u32 = 1;
const PENDING_BATCH_NOT_EMPTY: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, ZeroCopySend)]
struct Iox2LoggedMessage {
    ordinal: u64,
    header: WireHeader,
}

impl Iox2LoggedMessage {
    fn from_message(message: &LoggedMessage) -> Self {
        Self {
            ordinal: u64::try_from(message.ordinal).expect("execution log ordinal fits u64"),
            header: WireHeader::from_header(message.header),
        }
    }

    fn to_message(self) -> LoggedMessage {
        LoggedMessage {
            ordinal: usize::try_from(self.ordinal).expect("execution log ordinal fits usize"),
            header: self.header.to_header(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, ZeroCopySend)]
struct Iox2Outcome {
    tag: u32,
    loan_error: u32,
}

impl Iox2Outcome {
    fn from_outcome(outcome: &Outcome) -> Self {
        let (tag, loan_error) = match outcome {
            Outcome::Committed => (OUTCOME_COMMITTED, 0),
            Outcome::BodyError(error) => {
                let code = match error {
                    LoanError::LoanCapacityReached => LOAN_CAPACITY_REACHED,
                    LoanError::ArenaExhausted => ARENA_EXHAUSTED,
                    LoanError::PendingBatchNotEmpty => PENDING_BATCH_NOT_EMPTY,
                };
                (OUTCOME_BODY_ERROR, code)
            }
            Outcome::BodyPanicked => (OUTCOME_BODY_PANICKED, 0),
            Outcome::Cancelled => (OUTCOME_CANCELLED, 0),
            Outcome::CommitPanicked => (OUTCOME_COMMIT_PANICKED, 0),
        };
        Self { tag, loan_error }
    }

    fn to_outcome(self) -> Outcome {
        match self.tag {
            OUTCOME_COMMITTED => Outcome::Committed,
            OUTCOME_BODY_ERROR => Outcome::BodyError(match self.loan_error {
                LOAN_CAPACITY_REACHED => LoanError::LoanCapacityReached,
                ARENA_EXHAUSTED => LoanError::ArenaExhausted,
                PENDING_BATCH_NOT_EMPTY => LoanError::PendingBatchNotEmpty,
                _ => panic!("invalid iox2 execution log loan error"),
            }),
            OUTCOME_BODY_PANICKED => Outcome::BodyPanicked,
            OUTCOME_CANCELLED => Outcome::Cancelled,
            OUTCOME_COMMIT_PANICKED => Outcome::CommitPanicked,
            _ => panic!("invalid iox2 execution log outcome"),
        }
    }
}

/// Shared-memory mirror of [`ExecutionRecord`].
///
/// `sequence` is transport metadata: iceoryx2 does not account for samples
/// overwritten by safe overflow, so the capture tracks per-publisher sequences
/// to report missing records.
#[repr(C)]
#[derive(Debug, ZeroCopySend)]
struct Iox2ExecutionRecord {
    sequence: u64,
    callback_id: u32,
    execution_time_ns: i64,
    body_duration_ns: u64,
    inputs: Iox2StaticVec<Iox2LoggedMessage, MAX_RECORDED_MESSAGES>,
    outputs: Iox2StaticVec<Iox2LoggedMessage, MAX_RECORDED_MESSAGES>,
    outcome: Iox2Outcome,
    truncated: u16,
}

impl Iox2ExecutionRecord {
    fn from_record(record: ExecutionRecord, sequence: u64) -> Self {
        let mut inputs = Iox2StaticVec::new();
        for message in record.inputs.iter() {
            inputs
                .push(Iox2LoggedMessage::from_message(message))
                .expect("execution log input count fits record capacity");
        }
        let mut outputs = Iox2StaticVec::new();
        for message in record.outputs.iter() {
            outputs
                .push(Iox2LoggedMessage::from_message(message))
                .expect("execution log output count fits record capacity");
        }
        Self {
            sequence,
            callback_id: u32::try_from(record.callback_id.index())
                .expect("execution log callback id fits u32"),
            execution_time_ns: record.execution_time.to_nanoseconds(),
            body_duration_ns: record.body_duration_ns,
            inputs,
            outputs,
            outcome: Iox2Outcome::from_outcome(&record.outcome),
            truncated: record.truncated,
        }
    }

    fn to_record(&self) -> ExecutionRecord {
        let mut inputs = RecordStaticVec::new();
        for message in self.inputs.iter() {
            assert!(
                inputs.push(message.to_message()),
                "execution log input count fits record capacity"
            );
        }
        let mut outputs = RecordStaticVec::new();
        for message in self.outputs.iter() {
            assert!(
                outputs.push(message.to_message()),
                "execution log output count fits record capacity"
            );
        }
        ExecutionRecord {
            callback_id: CallbackId::from_index(
                usize::try_from(self.callback_id).expect("callback id fits usize"),
            )
            .expect("execution log callback id is valid"),
            execution_time: FrameworkTime::from_nanos(self.execution_time_ns),
            body_duration_ns: self.body_duration_ns,
            inputs,
            outputs,
            outcome: self.outcome.to_outcome(),
            truncated: self.truncated,
        }
    }
}

/// Select the iceoryx2 transport for the execution-log channel.
pub trait Iox2ExecutionLogOptionsExt {
    fn with_iox2_execution_log(self, runtime: Arc<Iox2Runtime>) -> Self;
}

impl Iox2ExecutionLogOptionsExt for logging::ExecutionLogOptions {
    fn with_iox2_execution_log(self, runtime: Arc<Iox2Runtime>) -> Self {
        self.with_transport(Arc::new(Iox2ExecutionLogTransport { runtime }))
    }
}

struct Iox2ExecutionLogTransport {
    runtime: Arc<Iox2Runtime>,
}

impl ExecutionLogTransport for Iox2ExecutionLogTransport {
    fn plan(
        &self,
        publishers: &[CallbackName],
        capacity: usize,
    ) -> Result<Box<dyn ExecutionLogChannelPlan>, BuildError> {
        let mut plan =
            Iox2ChannelPlan::<Iox2ExecutionRecord>::new(EXECUTION_LOG_CHANNEL, &self.runtime);
        let mut publisher_keys = HashMap::with_capacity(publishers.len());
        for name in publishers {
            let key = plan.publisher_with_notification(1, Iox2Notification::Silent);
            publisher_keys.insert(name.clone(), key);
        }
        let capture_key = plan.subscriber_with_keep(capacity, true);
        let required = plan.required_config()?;
        let mut config = Iox2ChannelConfig::default();
        config.grow_to_cover(&required);
        plan.set_config(config);
        plan.validate()?;
        Ok(Box::new(Iox2ExecutionLogPlan {
            plan,
            publisher_keys,
            capture_key,
        }))
    }
}

struct Iox2ExecutionLogPlan {
    plan: Iox2ChannelPlan<Iox2ExecutionRecord>,
    publisher_keys: HashMap<CallbackName, Iox2PublisherKey<Iox2ExecutionRecord>>,
    capture_key: Iox2SubscriberKey<Iox2ExecutionRecord>,
}

impl ExecutionLogChannelPlan for Iox2ExecutionLogPlan {
    fn allocate(self: Box<Self>) -> Result<Box<dyn ExecutionLogChannelStorage>, BuildError> {
        let publisher_count = self.publisher_keys.len();
        Ok(Box::new(Iox2ExecutionLogStorage {
            storage: self.plan.allocate()?,
            publisher_keys: self.publisher_keys,
            capture_key: self.capture_key,
            publisher_count,
        }))
    }
}

struct Iox2ExecutionLogStorage {
    storage: Iox2ChannelStorage<Iox2ExecutionRecord>,
    publisher_keys: HashMap<CallbackName, Iox2PublisherKey<Iox2ExecutionRecord>>,
    capture_key: Iox2SubscriberKey<Iox2ExecutionRecord>,
    publisher_count: usize,
}

impl ExecutionLogChannelStorage for Iox2ExecutionLogStorage {
    fn bind<'storage>(&'storage self) -> Result<ExecutionLogBinding<'storage>, BuildError> {
        let bindings = self.storage.bind()?;
        let mut publishers = HashMap::with_capacity(self.publisher_keys.len());
        for (name, key) in &self.publisher_keys {
            let publisher = bindings.take_publisher(key)?;
            publishers.insert(
                name.clone(),
                Box::new(Iox2ExecutionLogPublisher::new(publisher))
                    as Box<dyn ExecutionLogPublisher>,
            );
        }
        let subscriber = bindings.take_subscriber(&self.capture_key)?;
        let capture = Capture::from_serialized(Box::new(Iox2ExecutionLogCapture::new(
            subscriber,
            self.publisher_count,
        )));
        Ok(ExecutionLogBinding {
            publishers: ExecutionLogPublishers {
                records: publishers,
            },
            captures: vec![capture],
        })
    }
}

struct Iox2ExecutionLogPublisher {
    publisher: Iox2Publisher<Iox2ExecutionRecord>,
    // iceoryx2 does not report samples overwritten by safe overflow. The
    // capture uses sequence gaps to report records evicted before draining.
    next_sequence: u64,
}

impl Iox2ExecutionLogPublisher {
    fn new(publisher: Iox2Publisher<Iox2ExecutionRecord>) -> Self {
        Self {
            publisher,
            next_sequence: 0,
        }
    }
}

impl ExecutionLogPublisher for Iox2ExecutionLogPublisher {
    fn publisher_index(&self) -> u32 {
        self.publisher.publisher_index()
    }

    fn publish_with_header(&mut self, header: MessageHeader, record: ExecutionRecord) -> bool {
        let sequence = self.next_sequence;
        let wire_record = Iox2ExecutionRecord::from_record(record, sequence);
        match self
            .publisher
            .publish_with_header_count(header, wire_record)
        {
            Ok(0) | Err(_) => false,
            Ok(_) => {
                self.next_sequence = sequence.wrapping_add(1);
                true
            }
        }
    }
}

struct Iox2ExecutionLogCapture {
    subscriber: Iox2Subscriber<Iox2ExecutionRecord>,
    expected_sequences: Vec<u64>,
    missing_records: usize,
    serializer: LogSerializer,
    scratch: Vec<u8>,
}

impl Iox2ExecutionLogCapture {
    fn new(subscriber: Iox2Subscriber<Iox2ExecutionRecord>, publisher_count: usize) -> Self {
        Self {
            subscriber,
            expected_sequences: vec![0; publisher_count],
            missing_records: 0,
            serializer: LogSerializer::default(),
            scratch: Vec::new(),
        }
    }
}

impl SerializedCapture for Iox2ExecutionLogCapture {
    fn channel_name(&self) -> &callback::ChannelName {
        self.subscriber.channel_name()
    }

    fn channel(&self) -> &str {
        self.subscriber.channel_name().as_str()
    }

    fn payload_type(&self) -> &'static str {
        core::any::type_name::<Iox2ExecutionRecord>()
    }

    fn transport(&self) -> callback::execution_log_schema::TransportId {
        callback_iox2::IOX2_DATA
    }

    fn capacity(&self) -> usize {
        self.subscriber.capacity()
    }

    fn reader_len(&self) -> usize {
        self.subscriber.reader_len()
    }

    fn pending_len(&self) -> usize {
        self.subscriber.pending_len()
    }

    fn set_serializer(&mut self, serializer: LogSerializer) {
        self.serializer = serializer;
    }

    fn loss_counts(&self) -> (usize, usize, usize) {
        (0, self.missing_records, self.subscriber.receive_errors())
    }

    fn update(&mut self) {
        self.subscriber.update();
    }

    fn clear(&mut self) {
        self.subscriber.clear();
    }

    fn finish(&mut self) {
        self.subscriber.finish_iteration();
    }

    fn set_waker(&mut self, _wake: callback::wake::WakeHandle) {}

    fn triggers_execution(&self) -> bool {
        false
    }

    fn requests_execution(&self) -> bool {
        false
    }

    fn visit_headers(&self, visit: &mut dyn FnMut(MessageHeader)) {
        self.subscriber.visit_headers(visit);
    }

    fn drain(&mut self, visit: &mut CaptureVisitor<'_>) -> Result<(), CaptureError> {
        self.subscriber.update();
        let receive_errors = self.subscriber.receive_errors();
        if receive_errors != 0 {
            return Err(failure(
                CaptureFailureKind::Receive,
                None,
                format!("IPC execution log capture receive error ({receive_errors})"),
            ));
        }
        let Self {
            subscriber,
            expected_sequences,
            missing_records,
            serializer,
            scratch,
        } = self;
        let serializer = *serializer;
        let mut missed = false;
        let mut result = Ok(());
        subscriber.inspect_messages(|_, message| {
            if result.is_err() {
                return;
            }
            let publisher_index = message.header.publisher_index as usize;
            let sequence = message.message.sequence;
            let Some(expected) = expected_sequences.get_mut(publisher_index) else {
                *missing_records = missing_records.saturating_add(1);
                result = Err(failure(
                    CaptureFailureKind::Overflow,
                    Some(message.header),
                    format!("execution log publisher index {publisher_index} is out of range"),
                ));
                return;
            };
            let gap = sequence.wrapping_sub(*expected);
            if gap != 0 {
                let gap = usize::try_from(gap).unwrap_or(usize::MAX);
                *missing_records = missing_records.saturating_add(gap);
                missed = true;
            }
            *expected = sequence.wrapping_add(1);
            scratch.clear();
            let record = message.message.to_record();
            if let Err(error) = record.serialize(&serializer, scratch) {
                result = Err(failure(
                    CaptureFailureKind::Serialization,
                    Some(message.header),
                    error,
                ));
                return;
            }
            if let Err(error) = visit(message.header, scratch) {
                result = Err(failure(
                    CaptureFailureKind::Write,
                    Some(message.header),
                    error,
                ));
            }
        });
        result?;
        if missed {
            return Err(failure(
                CaptureFailureKind::Overflow,
                None,
                format!(
                    "execution log capture missed records (total {})",
                    *missing_records
                ),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(outcome: Outcome) -> ExecutionRecord {
        let mut inputs = RecordStaticVec::new();
        assert!(inputs.push(LoggedMessage {
            ordinal: 1,
            header: MessageHeader {
                published_at: FrameworkTime::from_nanos(-7),
                publisher_index: 3,
                batch_index: 4,
            },
        }));
        let mut outputs = RecordStaticVec::new();
        assert!(outputs.push(LoggedMessage {
            ordinal: 2,
            header: MessageHeader {
                published_at: FrameworkTime::from_nanos(11),
                publisher_index: 5,
                batch_index: 6,
            },
        }));
        ExecutionRecord {
            callback_id: CallbackId::from_index(9).unwrap(),
            execution_time: FrameworkTime::from_nanos(12),
            body_duration_ns: 34,
            inputs,
            outputs,
            outcome,
            truncated: 5,
        }
    }

    #[test]
    fn wire_mirror_serializes_identically_to_execution_record() {
        for outcome in [
            Outcome::Committed,
            Outcome::BodyError(LoanError::LoanCapacityReached),
            Outcome::BodyError(LoanError::ArenaExhausted),
            Outcome::BodyError(LoanError::PendingBatchNotEmpty),
            Outcome::BodyPanicked,
            Outcome::Cancelled,
            Outcome::CommitPanicked,
        ] {
            let original = sample_record(outcome);
            let mirror = Iox2ExecutionRecord::from_record(original.clone(), 42);
            assert_eq!(mirror.sequence, 42);
            let roundtrip = mirror.to_record();
            for serializer in [LogSerializer::Json, LogSerializer::Postcard] {
                let mut original_bytes = Vec::new();
                original
                    .serialize(&serializer, &mut original_bytes)
                    .unwrap();
                let mut roundtrip_bytes = Vec::new();
                roundtrip
                    .serialize(&serializer, &mut roundtrip_bytes)
                    .unwrap();
                assert_eq!(original_bytes, roundtrip_bytes);
            }
        }
    }
}
