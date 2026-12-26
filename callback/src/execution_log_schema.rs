//! Persisted execution-log schema shared by logging and replay.
use crate::{
    LoanError, StaticVec, callback_name::CallbackName, channel_name::ChannelName,
    message::MessageHeader, time::FrameworkTime,
};
use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
pub const EXECUTION_LOG_CHANNEL: &str = "execution_log";
/// Maximum number of input/output messages recorded per execution.
pub const MAX_RECORDED_MESSAGES: usize = 16;
pub const EXECUTION_LOG_DESCRIPTOR_ARTIFACT: &str = "execution_log_descriptor";
pub const INTERN_TABLES_ARTIFACT: &str = "intern_tables";

/// Persisted ID space shared by execution records and logging diagnostics.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InternTables {
    pub channels: crate::string_interner::ChannelNameInterner,
    pub callbacks: crate::string_interner::CallbackNameInterner,
}

impl InternTables {
    /// Extend both tables additively, preserving existing IDs.
    pub fn extend_from(&mut self, other: &Self) {
        self.channels.extend_from(&other.channels);
        self.callbacks.extend_from(&other.callbacks);
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ExecutionLogMode {
    /// Execute normally without logging invocations or iox2 event records.
    Off,
    /// Record callback identity, execution time, body duration and outcome only.
    DurationOnly,
    /// Also record input/output identities and inline iox2 events for exact replay.
    #[default]
    Full,
}
/// Per-callback execution-log mode selection.
#[derive(Debug, Clone, Default)]
pub struct ExecutionLogModes {
    pub default_mode: ExecutionLogMode,
    pub callbacks: BTreeMap<CallbackName, ExecutionLogMode>,
}
impl ExecutionLogModes {
    pub fn new(default_mode: ExecutionLogMode) -> Self {
        Self {
            default_mode,
            callbacks: BTreeMap::new(),
        }
    }
    pub fn with_callback(mut self, name: impl Into<CallbackName>, mode: ExecutionLogMode) -> Self {
        self.callbacks.insert(name.into(), mode);
        self
    }

    /// `CallbackName` borrows as `str`, so both `&CallbackName` and `&str`
    /// can be looked up without allocating.
    pub fn mode_for(&self, name: impl AsRef<str>) -> ExecutionLogMode {
        self.callbacks
            .get(name.as_ref())
            .copied()
            .unwrap_or(self.default_mode)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Direction {
    Received,
    Published,
}
/// Stable transport identifier owned by the transport plugin.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransportId(Cow<'static, str>);

impl TransportId {
    pub const NATIVE: Self = Self(Cow::Borrowed("Native"));

    pub const fn from_static(id: &'static str) -> Self {
        Self(Cow::Borrowed(id))
    }

    pub fn new(id: impl Into<String>) -> Self {
        Self(Cow::Owned(id.into()))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_ref()
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for TransportId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for TransportId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

/// Whether an endpoint carries framework messages or triggers a foreign system.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TransportKind {
    #[default]
    Message,
    ForeignTrigger,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EndpointDescriptor {
    pub ordinal: usize,
    pub channel: ChannelName,
    pub direction: Direction,
    pub transport: TransportId,
    #[cfg_attr(feature = "serde", serde(default))]
    pub kind: TransportKind,
    pub payload_type: String,
    /// Channel-local publisher storage index; absent on input and foreign-trigger endpoints.
    pub publisher_index: Option<u32>,
}
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CallbackDescriptor {
    pub name: CallbackName,
    /// Mode used when this descriptor was written.
    #[cfg_attr(feature = "serde", serde(default, alias = "recording_mode"))]
    pub mode: ExecutionLogMode,
    pub endpoints: Vec<EndpointDescriptor>,
    /// Infrastructure callbacks are recorded for timing but skipped by replay.
    #[cfg_attr(feature = "serde", serde(default))]
    pub skip_replay: bool,
}
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExecutionDescriptor {
    pub callbacks: Vec<CallbackDescriptor>,
    pub logged_channels: Vec<ChannelName>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LoggedMessage {
    pub ordinal: usize,
    pub header: MessageHeader,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Outcome {
    Committed,
    BodyError(LoanError),
    BodyPanicked,
    Cancelled,
    /// Some publications may already have escaped. Outputs list attempts; they
    /// are not a complete publication ledger. Payload captures retain the prefix.
    CommitPanicked,
}
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExecutionRecord {
    pub callback_id: crate::string_interner::CallbackId,
    pub execution_time: FrameworkTime,
    /// Measured body runtime, not simulator modeled occupancy.
    pub body_duration_ns: u64,
    pub inputs: StaticVec<LoggedMessage, MAX_RECORDED_MESSAGES>,
    /// Committed outputs for Committed, attempts for CommitPanicked, otherwise empty.
    pub outputs: StaticVec<LoggedMessage, MAX_RECORDED_MESSAGES>,
    pub outcome: Outcome,
    /// Entries dropped because a recorded group reached its capacity.
    #[cfg_attr(feature = "serde", serde(default))]
    pub truncated: u16,
}
