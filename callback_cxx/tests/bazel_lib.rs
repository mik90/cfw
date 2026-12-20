//! Bazel-facing re-exports for the generated C++ callback crate.

pub use input_span_probe::InputSpanProbe;
pub use iox2_observer::Iox2Observer;
pub use iox2_probe::Iox2Probe;
pub use iox2_repeated_probe::Iox2RepeatedProbe;
pub use iox2_required_probe::Iox2RequiredProbe;
pub use iox2_span_probe::Iox2SpanProbe;
pub use repeated_probe::RepeatedProbe;
pub use required_span_probe::RequiredSpanProbe;
pub use stop_probe::StopProbe;

pub const INPUT_SPAN_IN_CHANNEL: &str = "input_span_in";
pub const INPUT_SPAN_OUT_CHANNEL: &str = "input_span_out";
pub const REQUIRED_SPAN_IN_CHANNEL: &str = "required_span_in";
pub const REQUIRED_SPAN_OUT_CHANNEL: &str = "required_span_out";
pub const IOX2_IN_CHANNEL: &str = "iox2_in";
pub const IOX2_OUT_CHANNEL: &str = "iox2_out";
pub const IOX2_EVENT_CHANNEL: &str = "iox2_events";
pub const IOX2_NOTIFY_SEEN_CHANNEL: &str = "iox2_notify_seen";
pub const IOX2_REPEATED_IN_A: &str = "iox2_rep_in_a";
pub const IOX2_REPEATED_IN_B: &str = "iox2_rep_in_b";
pub const IOX2_REPEATED_EVENT: &str = "iox2_rep_events";
pub const IOX2_REPEATED_OUT_A: &str = "iox2_rep_out_a";
pub const IOX2_REPEATED_OUT_B: &str = "iox2_rep_out_b";
pub const IOX2_REQUIRED_IN_CHANNEL: &str = "iox2_required_in";
pub const IOX2_REQUIRED_EVENT_CHANNEL: &str = "iox2_required_events";
pub const IOX2_REQUIRED_OUT_CHANNEL: &str = "iox2_required_out";
pub const IOX2_SPAN_IN_CHANNEL: &str = "iox2_span_in";
pub const IOX2_REQUIRED_SPAN_IN_CHANNEL: &str = "iox2_required_span_in";
pub const IOX2_SPAN_EVENT_CHANNEL: &str = "iox2_span_events";
pub const IOX2_SPAN_OUT_CHANNEL: &str = "iox2_span_out";
