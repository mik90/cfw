#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

mod callback;
pub mod callback_name;
pub mod channel;
pub mod channel_name;
pub mod context;
pub mod execution_log_schema;
pub mod executor;
pub mod foreign_input;
pub mod forwarded_message;
pub mod input;
pub mod loggable;
pub mod message;
mod once;
pub mod output;
pub mod publisher;
pub mod readiness;
pub mod readiness_snapshot;
pub mod snapshot_style;
pub mod storage;
pub mod string_interner;
pub mod subscriber;
// Either internal or external code can use our testing support
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod time;
pub mod wake;

pub use base::{ArenaReaderPtr, StaticVec};
pub use callback::{
    Callback, CallbackEndpointVisitor, CallbackError, CallbackInfo, CallbackNode,
    CompletedCallback, Endpoint, InputEndpoint, InputEndpointRef, InputEndpointView, InputVisitor,
    InputVisitorMut, Inputs, MessagePhase, Optional, OutputEndpoint, OutputEndpointRef,
    OutputEndpointView, OutputVisitor, OutputVisitorMut, Outputs, PreparedCallback, Required,
    RequiredSpanEndpoint, clear_inputs, execute_callback, finish_inputs, inputs_are_ready,
    inputs_have_pending_trigger, prepare_callback, set_input_wakers, update_inputs,
    visit_input_endpoints, visit_input_messages, visit_output_endpoints, visit_output_messages,
    visit_pending_messages, visit_prepared_messages, visit_readiness_snapshots,
};
#[cfg(feature = "macros")]
pub use callback_macros::{ForwardedSources, callback, define_callback};
pub use callback_name::CallbackName;
pub use channel::{
    ChannelBindings, ChannelPlan, ChannelStorage, DeclarationError, EndpointError, PublisherKey,
    SubscriberKey,
};
pub use channel_name::ChannelName;
pub use context::{CallbackInjection, Context};
pub use execution_log_schema::{Direction, TransportId, TransportKind};
pub use foreign_input::{ForeignInputPublisher, ForeignInputSource};
pub use forwarded_message::{Forwarded, ForwardedSources};
pub use input::{
    Forwardable, Input, InputSpan, OptionalInput, ReadOnly, RepeatedInput, RepeatedRequiredInput,
    RequiredInput, RequiredSpan,
};
pub use output::{
    Output, OutputDefault, OutputInit, OutputSpan, OutputSpanEntry, OutputSpanEntryUninit,
    RepeatedOutput, RepeatedOutputDefault, TakeEntry,
};
pub use publisher::{LoanError, Publisher};
pub use readiness::MAX_REQUIRED_INPUTS;
pub use readiness_snapshot::{CallbackReadinessSnapshot, ReadinessSnapshot, readiness_snapshot};
pub use snapshot_style::SnapshotStyle;
pub use storage::StorageError;
pub use string_interner::{CallbackNameInterner, ChannelNameInterner};
pub use subscriber::{Subscriber, SubscriberPolicy};
