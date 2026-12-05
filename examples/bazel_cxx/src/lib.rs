//! Bazel example for the C++ callback API.
//!
//! Each callback is generated as its own crate by `cfw_cxx_callback`; this crate
//! re-exports them for the integration tests.

pub use fizz_buzz_calculator::FizzBuzzCalculator;
pub use norm_calculator::NormCalculator;
pub use optional_probe::OptionalProbe;
pub use span_probe::SpanProbe;

include!("callbacks_tests.rs");
