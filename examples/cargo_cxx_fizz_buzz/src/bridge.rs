//! C++ callback bridge for the example callbacks.
//!
//! `build.rs` generates the literal `#[cxx::bridge]` module into
//! `gen/bridge.rs` from the `define_cxx_callback!` declarations in `callbacks.rs`, then
//! cxx compiles it. The generated module and the callback declarations share one
//! endpoint spec, so they cannot drift.

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/gen/bridge.rs"));
include!("callbacks.rs");
