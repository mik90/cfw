mod callback;
pub mod capture;
pub mod capture_plan;
pub mod replay_plan;
pub use capture_plan::{CaptureOptions, GraphCapturePlan};
pub use replay_plan::{GraphReplayPlan, ReplayOptions};
#[cfg(feature = "serde")]
pub mod incompleteness;
pub mod log_file;
#[cfg(feature = "serde")]
pub mod log_file_json;
#[cfg(feature = "serde")]
pub mod log_file_postcard;
#[cfg(feature = "serde")]
pub mod replay_feed;
pub mod replay_source;
#[cfg(feature = "serde")]
pub use replay_feed::ReplayFeed;
pub mod diagnostics;
#[cfg(feature = "serde")]
pub mod execution_log;
pub mod intern_tables;
#[cfg(feature = "serde")]
pub use intern_tables::read_intern_tables;
pub use intern_tables::{INTERN_TABLES_ARTIFACT, InternTables};
pub mod flush;
pub mod scope;
mod session;
pub use diagnostics::{DiagnosticKind, DiagnosticPolicy, LogDiagnostic};
pub use flush::{FlushEventPlan, FlushTrigger};
pub use scope::{LOGGING_CALLBACK_PREFIX, LoggingScope, LoggingStatus, is_logging_callback};
#[cfg(feature = "serde")]
pub mod sorted_log_stream;
#[cfg(feature = "serde")]
pub use sorted_log_stream::{LogReadError, OwnedLogEntry, SortedLogStreamReader};
#[cfg(feature = "testing")]
pub mod testing;

pub use ::callback::execution_log_schema::{
    ExecutionDescriptor, ExecutionLogMode, ExecutionLogModes, ExecutionRecord,
};
pub use ::callback::loggable::LogSerializer;
#[cfg(feature = "serde")]
pub use callback_graph::execution_log::ExecutionLogMetadata;
pub use capture::{Capture, CapturePlan};
#[cfg(feature = "serde")]
pub use execution_log::{
    BoundExecutionLog, ExecutionLogOptions, ExecutionLogPlan, ExecutionLogStorage,
};
pub use replay_source::{ReplaySource, ReplaySourcePlan};
#[cfg(feature = "testing")]
pub use testing::InMemoryWriter;

pub const RECORDING_COMPLETE_ARTIFACT: &str = "recording_complete";

pub use log_file::{
    BoxedLogError, LogEntry, LogEntryIter, LogFileReader, LogFileWriter, SharedLogFileWriter,
};
#[cfg(feature = "serde")]
pub use log_file::{LogFileFormat, create_log_reader, create_log_writer};
