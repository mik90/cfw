//! Shared parsing and code generation for cfw's callback proc macros.
//!
//! `callback_macros` and `callback_cxx_macros` are thin proc-macro facades over this
//! crate; the public surface here is what they consume.

mod attribute;
mod declared;
mod endpoint;
mod forwarding;
pub mod generate;
mod registration;
mod sources;

pub use attribute::expand;
pub use declared::{DeclaredCallback, declared_endpoint, expand_declared, parse_endpoint_block};
pub use endpoint::{
    CallbackSpec, Endpoint, EndpointKind, EndpointSpec, EndpointTypeSpec, ForwardedFamily,
    endpoint_type_names, validate_endpoints,
};
pub use registration::generate_registration;
pub use sources::derive_sources;
