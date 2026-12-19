//! Thin proc-macro entry points over [`callback_macro_common`].

use proc_macro::TokenStream;
use syn::parse_macro_input;

/// Derive a lifetime-indexed bundle of named ArenaReaderPtr<Message<T>> fields.
/// There is no field-count limit. Every field uses the struct's single lifetime;
/// nested forwarded payloads may use that lifetime as well.
///
/// Bound endpoints cannot promote source handles to static:
/// ```compile_fail
/// use callback::{ArenaReaderPtr, Forwarded, Subscriber, SubscriberKey, message::Message};
/// use callback_graph::GraphBindings;
/// use callback_macros::ForwardedSources;
/// #[derive(ForwardedSources)]
/// struct Sources<'s> { source: ArenaReaderPtr<'s,Message<u64>> }
/// fn extend<'a>(bindings: &GraphBindings<'a>, key: SubscriberKey<Forwarded<bool,Sources<'static>>>)
///     -> Subscriber<'a,Forwarded<bool,Sources<'static>>> {
///     bindings.bundle::<bool,Sources<'static>>("output").unwrap()
///         .take_subscriber(&callback_graph::bundle::subscriber_key::<bool,Sources<'static>>(key)).unwrap()
/// }
/// ```
#[proc_macro_derive(ForwardedSources)]
pub fn forwarded_sources(item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as syn::DeriveInput);
    callback_macro_common::derive_sources(item)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Generate declaration-driven registration and a storage-borrowing callback.
/// Register callbacks through `ApplicationBuilder` or `CallbackRegistration`; channel
/// annotations supply default wiring and registrations support per-instance overrides.
/// `schedule = <CallbackSchedule expression>` and `execution_duration = <Duration
/// expression>` configure the callback's default schedule; omitted durations default to
/// zero. Repeatable `inject = <Type>` arguments install `CallbackInjection` guards for
/// the duration of each `run`. Typed binding details stay within the declaring crate.
/// Tests additionally get `declare` and key accessors for checking low-level endpoint
/// behavior.
/// Generated registration requires direct dependencies on `callback` and `callback_graph`.
#[proc_macro_attribute]
pub fn callback(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as syn::ItemImpl);
    callback_macro_common::expand(attr.into(), item)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Generate a Bazel-facing callback API crate: user-facing `Inputs`/`Outputs`,
/// a `Run` trait, and an exported `impl_callback!` macro that implements
/// `callback_graph::CallbackDefinition` for the user's concrete callback type.
#[proc_macro]
pub fn define_callback(input: TokenStream) -> TokenStream {
    let spec = parse_macro_input!(input as callback_macro_common::DeclaredCallback);
    callback_macro_common::expand_declared(spec)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
