//! Bazel-facing re-exports for the generated C++ callback crate.

pub use input_span_probe::InputSpanProbe;
pub use repeated_probe::RepeatedProbe;
pub use stop_probe::StopProbe;

pub const INPUT_SPAN_IN_CHANNEL: &str = "input_span_in";
pub const INPUT_SPAN_OUT_CHANNEL: &str = "input_span_out";
