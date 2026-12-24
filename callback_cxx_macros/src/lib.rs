//! C++ callback adapter generation.
//!
//! `define_cxx_callback!` consumes a declarative endpoint list, reuses the shared
//! registration/collection generators from [`callback_macro_common`], and emits:
//!
//! - the callback struct holding a C++ object behind [`callback_cxx::SendCallback`]
//! - lifetime-erased input/output view types (declared by the user bridge as
//!   `extern "Rust"` opaque types)
//! - the `callback_graph::CallbackDefinition` adapter that loans inputs/outputs and calls the
//!   C++ `run` method through the cxx bridge
//!
//! The literal `#[cxx::bridge]` module is generated from these declarations by
//! [`callback_cxx_codegen`] in `build.rs` before cxx compiles the crate, so the
//! bridge methods and the generated views share one endpoint spec.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{Ident, Result};

use callback_cxx_codegen::CxxCallbackSpec;
use callback_macro_common::{
    CallbackSpec, Endpoint, EndpointKind, generate, generate_registration,
};

/// Declare the bridge-level configuration for C++ callbacks.
///
/// This block lives in the same source file as the `define_cxx_callback!`
/// declarations. It is parsed by `callback_cxx_codegen` in `build.rs` (and by the
/// Bazel generator) and expands to nothing at compile time. The proc macro
/// still parses it so malformed config blocks fail during compilation.
///
/// ```ignore
/// define_cxx_bridge! {
///     namespace: "cfw::fizz_buzz",
///     headers: ["example/src/callbacks.hpp"],
///     payloads: {
///         Vec3: {
///             namespace: "cfw::messages",
///             header: "messages/src/lib.rs.h",
///             rust_path: ::messages::Vec3,
///         },
///     },
/// }
/// ```
#[proc_macro]
pub fn define_cxx_bridge(input: TokenStream) -> TokenStream {
    let _ = syn::parse_macro_input!(input as callback_cxx_codegen::CxxBridgeSpec);
    TokenStream::new()
}

/// Declare a C++-backed callback.
///
/// ```ignore
/// define_cxx_callback! {
///     bridge: ffi,
///     name: FizzBuzzCalculator,
///     cxx_type: FizzBuzzCallback,
///     factory: make_fizz_buzz_callback,
///     subscribers: {
///         integer: RequiredInput<u64> { channel: "integer", trigger: true },
///     },
///     publishers: {
///         fizz_buzz_string: Output<String> { channel: "fizz_buzz_string" },
///     },
/// }
/// ```
///
/// Bridge method convention for an endpoint named `foo` with payload `T`
/// (`run` receives `Pin<&mut CxxCallback>`, `&mut Inputs`, `&mut Outputs`, `&Context`;
/// inputs are mutable so queue operations can drain prepared messages):
///
/// - required input: `unsafe fn foo(self: &FooCxxInputs) -> &T;`
/// - optional input: `foo_has_value(&self) -> bool`, `foo_len(&self) -> usize`,
///   `unsafe fn foo_value(&self) -> &T`, `unsafe fn foo_at(&self, usize) -> &T`,
///   `foo_try_value(&self) -> *const T`, `foo_pop(&mut self) -> bool`,
///   `foo_clear(&mut self)`
/// - input span (`InputSpan`, requires `capacity`): the same methods as an
///   optional input
/// - required input span (`RequiredSpan`, requires `capacity` and `min_count`):
///   the same methods as an input span; the callback only runs once at least
///   `min_count` messages are prepared
/// - default-initialized output (`Output`/`OutputDefault`):
///   `unsafe fn foo_value(&mut self) -> &mut T`, `foo_send(&mut self)`
/// - in-place output (`OutputUninit`): `fn foo_uninit(&mut self) -> OutputUninit`
///   (C++ calls `cfw::OutputUninit::init<T>(...)` to construct, send, or drop
///   the payload through the owning `cfw::Output<T>` handle)
/// - span output (`OutputSpan`, requires `capacity`):
///   `fn foo_span(&mut self) -> SpanHandle`; C++ calls
///   `span.take_entry_uninit()` or `span.take_entry(value)`, and each returned
///   `cfw::Output<T>` sends or releases only its own slot
/// - repeated inputs (`RepeatedInput` / `RepeatedRequiredInput`): the same
///   input methods with an extra leading `slot: usize` parameter, plus
///   `foo_count(&self) -> usize` for the configured channel count
/// - repeated outputs (`RepeatedOutput` / `RepeatedOutputDefault`):
///   `foo_count(&self) -> usize`, `unsafe fn foo_value(&mut self, slot: usize)
///   -> &mut T`, and `foo_send(&mut self, slot: usize)`
/// - iceoryx2 data endpoints (`Iox2OptionalInput`, `Iox2Output`,
///   `Iox2RepeatedInput`, `Iox2RepeatedOutput`): the same methods as their
///   native optional/default-initialized counterparts
/// - required iceoryx2 input (`Iox2RequiredInput`): the same methods as
///   `RequiredInput`
/// - iceoryx2 spans (`Iox2SpanInput` / `Iox2RequiredSpanInput`, requiring
///   `capacity` and, for required spans, `min_count`): the same methods as
///   their native span counterparts
/// - iceoryx2 span output (`Iox2OutputSpan`, requiring `capacity`): the same
///   `SpanHandle` methods as `OutputSpan`
/// - iceoryx2 event input (`Iox2Event`): `foo_count(&self) -> u64`,
///   `foo_len(&self) -> usize`, `foo_event_id(&self, index: usize) -> u64`,
///   and `foo_record_count(&self, index: usize) -> u64`
/// - iceoryx2 notification output (`Iox2NotifyOutput`):
///   `foo_send(&mut self)`
///
/// Generated C++ shim headers wrap repeated methods in per-field `View` and
/// `Slot` proxy classes so user C++ code does not need to include the cxx
/// bridge header before the proxy definitions.
///
/// Both input kinds also expose `foo_header(&self) -> MessageHeader`, where the
/// bridge aliases `type MessageHeader = ::callback_cxx::ffi::MessageHeader`.
///
/// The bridge always declares `run` as returning `Result<()>` so cxx catches
/// C++ exceptions. C++ still implements `run` with no return type. Exceptions
/// surface as callback panics (`BatchFailure::Panic` to executors, like any
/// panicking callback) instead of terminating the process.
#[proc_macro]
pub fn define_cxx_callback(input: TokenStream) -> TokenStream {
    let spec = syn::parse_macro_input!(input as CxxCallbackSpec);
    expand(spec)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand(spec: CxxCallbackSpec) -> Result<TokenStream2> {
    let CxxCallbackSpec {
        bridge,
        name,
        cxx_type,
        factory,
        subscribers,
        publishers,
    } = spec;

    let endpoints = callback_cxx_codegen::callback_endpoints(&subscribers, &publishers)?;

    let declaration = format_ident!("{name}Declaration");
    let inputs = format_ident!("{name}Inputs");
    let outputs = format_ident!("{name}Outputs");
    let view_inputs = format_ident!("{name}CxxInputs");
    let view_outputs = format_ident!("{name}CxxOutputs");

    let callback = CallbackSpec {
        item: None,
        name: name.clone(),
        self_ty: quote!(#name),
        endpoints,
        arguments: Vec::new(),
        injections: Vec::new(),
    };
    let endpoints = &callback.endpoints;

    let declaration_tokens = generate::declaration(&callback, &declaration);
    let registration = generate_registration(&quote!(#name), &declaration, endpoints, None);
    let input_collection = generate::collection(endpoints, &inputs, true);
    let output_collection = generate::collection(endpoints, &outputs, false);
    let views = view_definitions(&name, &view_inputs, &view_outputs, endpoints);
    let invocation = invocation(&name, &view_inputs, &view_outputs, endpoints);
    let binding = generate::binding(&callback, &declaration, &inputs, &outputs, &invocation);

    let callback_struct = quote! {
        /// C++-backed callback generated by `define_cxx_callback!`.
        pub struct #name {
            callback: ::callback_cxx::SendCallback<#bridge::#cxx_type>,
        }

        impl #name {
            pub fn new() -> Self {
                Self {
                    callback: ::callback_cxx::SendCallback::new(#bridge::#factory()),
                }
            }
        }

        impl ::core::default::Default for #name {
            fn default() -> Self {
                Self::new()
            }
        }
    };

    Ok(quote! {
        #callback_struct
        #declaration_tokens
        #registration
        #input_collection
        #output_collection
        #views
        #binding
    })
}

fn view_definitions(
    callback_ident: &Ident,
    view_inputs: &Ident,
    view_outputs: &Ident,
    endpoints: &[Endpoint],
) -> TokenStream2 {
    let input_endpoints: Vec<_> = endpoints.iter().filter(|e| e.is_input()).collect();
    let output_endpoints: Vec<_> = endpoints.iter().filter(|e| !e.is_input()).collect();

    let input_fields = input_endpoints.iter().map(|endpoint| {
        let name = &endpoint.name;
        let payload = &endpoint.payload;
        if endpoint.repeated {
            return match endpoint.kind {
                EndpointKind::Required => quote!(
                    #name: *const ::callback::RepeatedRequiredInput<'static, 'static, #payload>
                ),
                EndpointKind::IoxInput => quote!(
                    #name: *const ::callback_iox2::Iox2RepeatedInput<'static, #payload>
                ),
                _ => quote!(
                    #name: *const ::callback::RepeatedInput<'static, 'static, #payload>
                ),
            };
        }
        match endpoint.kind {
            EndpointKind::Required => quote!(
                #name: *const ::callback::RequiredInput<'static, 'static, #payload>
            ),
            EndpointKind::RequiredSpan => quote!(
                #name: *mut ::callback::RequiredSpan<'static, 'static, #payload>
            ),
            EndpointKind::IoxEvent => quote!(
                #name: *const ::callback_iox2::Iox2EventSubscriber<'static>
            ),
            EndpointKind::IoxInput => quote!(
                #name: *mut ::callback_iox2::Iox2OptionalInput<'static, #payload>
            ),
            EndpointKind::IoxRequired => quote!(
                #name: *const ::callback_iox2::Iox2RequiredInput<'static, #payload>
            ),
            EndpointKind::IoxSpan => quote!(
                #name: *mut ::callback_iox2::Iox2SpanInput<'static, #payload>
            ),
            EndpointKind::IoxRequiredSpan => quote!(
                #name: *mut ::callback_iox2::Iox2RequiredSpanInput<'static, #payload>
            ),
            _ => quote!(#name: *mut ::callback::Input<'static, 'static, #payload>),
        }
    });
    let input_params = input_endpoints.iter().map(|endpoint| {
        let name = &endpoint.name;
        let payload = &endpoint.payload;
        if endpoint.repeated {
            return match endpoint.kind {
                EndpointKind::Required => {
                    quote!(#name: &::callback::RepeatedRequiredInput<'_, '_, #payload>)
                }
                EndpointKind::IoxInput => {
                    quote!(#name: &::callback_iox2::Iox2RepeatedInput<'_, #payload>)
                }
                _ => quote!(#name: &::callback::RepeatedInput<'_, '_, #payload>),
            };
        }
        match endpoint.kind {
            EndpointKind::Required => quote!(#name: &::callback::RequiredInput<'_, '_, #payload>),
            EndpointKind::RequiredSpan => {
                quote!(#name: &mut ::callback::RequiredSpan<'_, '_, #payload>)
            }
            EndpointKind::IoxEvent => {
                quote!(#name: &::callback_iox2::Iox2EventSubscriber<'_>)
            }
            EndpointKind::IoxInput => {
                quote!(#name: &mut ::callback_iox2::Iox2OptionalInput<'_, #payload>)
            }
            EndpointKind::IoxRequired => {
                quote!(#name: &::callback_iox2::Iox2RequiredInput<'_, #payload>)
            }
            EndpointKind::IoxSpan => {
                quote!(#name: &mut ::callback_iox2::Iox2SpanInput<'_, #payload>)
            }
            EndpointKind::IoxRequiredSpan => {
                quote!(#name: &mut ::callback_iox2::Iox2RequiredSpanInput<'_, #payload>)
            }
            _ => quote!(#name: &mut ::callback::Input<'_, '_, #payload>),
        }
    });
    let input_inits = input_endpoints.iter().map(|endpoint| {
        let name = &endpoint.name;
        let payload = &endpoint.payload;
        if endpoint.repeated {
            return match endpoint.kind {
                EndpointKind::Required => quote!(
                    #name: #name as *const ::callback::RepeatedRequiredInput<'_, '_, #payload>
                        as *const ::callback::RepeatedRequiredInput<'static, 'static, #payload>
                ),
                EndpointKind::IoxInput => quote!(
                    #name: #name as *const ::callback_iox2::Iox2RepeatedInput<'_, #payload>
                        as *const ::callback_iox2::Iox2RepeatedInput<'static, #payload>
                ),
                _ => quote!(
                    #name: #name as *const ::callback::RepeatedInput<'_, '_, #payload>
                        as *const ::callback::RepeatedInput<'static, 'static, #payload>
                ),
            };
        }
        match endpoint.kind {
            EndpointKind::Required => quote!(
                #name: #name as *const ::callback::RequiredInput<'_, '_, #payload>
                    as *const ::callback::RequiredInput<'static, 'static, #payload>
            ),
            EndpointKind::RequiredSpan => quote!(
                #name: #name as *mut ::callback::RequiredSpan<'_, '_, #payload>
                    as *mut ::callback::RequiredSpan<'static, 'static, #payload>
            ),
            EndpointKind::IoxEvent => quote!(
                #name: #name as *const ::callback_iox2::Iox2EventSubscriber<'_>
                    as *const ::callback_iox2::Iox2EventSubscriber<'static>
            ),
            EndpointKind::IoxInput => quote!(
                #name: #name as *mut ::callback_iox2::Iox2OptionalInput<'_, #payload>
                    as *mut ::callback_iox2::Iox2OptionalInput<'static, #payload>
            ),
            EndpointKind::IoxRequired => quote!(
                #name: #name as *const ::callback_iox2::Iox2RequiredInput<'_, #payload>
                    as *const ::callback_iox2::Iox2RequiredInput<'static, #payload>
            ),
            EndpointKind::IoxSpan => quote!(
                #name: #name as *mut ::callback_iox2::Iox2SpanInput<'_, #payload>
                    as *mut ::callback_iox2::Iox2SpanInput<'static, #payload>
            ),
            EndpointKind::IoxRequiredSpan => quote!(
                #name: #name as *mut ::callback_iox2::Iox2RequiredSpanInput<'_, #payload>
                    as *mut ::callback_iox2::Iox2RequiredSpanInput<'static, #payload>
            ),
            _ => quote!(
                #name: #name as *mut ::callback::Input<'_, '_, #payload>
                    as *mut ::callback::Input<'static, 'static, #payload>
            ),
        }
    });
    let input_methods = input_endpoints.iter().map(|endpoint| {
        let name = &endpoint.name;
        let payload = &endpoint.payload;
        if endpoint.repeated {
            return repeated_input_methods(endpoint);
        }
        let header = format_ident!("{name}_header");
        match endpoint.kind {
            EndpointKind::Required | EndpointKind::IoxRequired => quote! {
                /// # Safety
                /// The returned reference is only valid for the duration of the C++ `run` call.
                pub unsafe fn #name(&self) -> &#payload {
                    // SAFETY: view construction guarantees the endpoint outlives the view,
                    // which never escapes the C++ `run` call.
                    unsafe { &*self.#name }.value()
                }

                pub fn #header(&self) -> ::callback_cxx::ffi::MessageHeader {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    ::callback_cxx::message_header(unsafe { &*self.#name }.header())
                }
            },
            EndpointKind::IoxEvent => event_input_methods(endpoint),
            _ => optional_input_methods(endpoint),
        }
    });

    let output_fields = output_endpoints.iter().map(|endpoint| {
        let name = &endpoint.name;
        let ty = &endpoint.payload;
        if endpoint.repeated {
            let slots = repeated_output_slots_ident(endpoint);
            return match endpoint.kind {
                EndpointKind::Output | EndpointKind::OutputDefault => quote!(
                    #slots: *mut ::std::vec::Vec<
                        ::core::option::Option<::callback::OutputDefault<'static, 'static, #ty>>
                    >
                ),
                EndpointKind::IoxOutput => quote!(
                    #slots: *mut ::std::vec::Vec<
                        ::core::option::Option<::callback_iox2::Iox2Output<'static, #ty>>
                    >
                ),
                _ => quote!(),
            };
        }
        match endpoint.kind {
            EndpointKind::Output | EndpointKind::OutputDefault => quote!(
                #name: *mut ::core::option::Option<
                    ::callback::OutputDefault<'static, 'static, #ty>
                >
            ),
            EndpointKind::IoxOutput => quote!(
                #name: *mut ::core::option::Option<
                    ::callback_iox2::Iox2Output<'static, #ty>
                >
            ),
            EndpointKind::Uninit => quote!(
                #name: *mut ::core::option::Option<
                    ::callback::Output<'static, 'static, #ty>
                >
            ),
            EndpointKind::OutputSpan | EndpointKind::IoxOutputSpan => {
                let slot = span_slot_ident(callback_ident, endpoint);
                let entries = span_entries_ident(endpoint);
                let span_ty = match endpoint.kind {
                    EndpointKind::OutputSpan => {
                        quote!(::callback::OutputSpan<'static, 'static, #ty>)
                    }
                    EndpointKind::IoxOutputSpan => {
                        quote!(::callback_iox2::Iox2OutputSpan<'static, #ty>)
                    }
                    _ => unreachable!(),
                };
                quote!(
                    #name: *mut #span_ty,
                    #entries: ::std::vec::Vec<#slot>
                )
            }
            EndpointKind::IoxNotifier => quote!(
                #name: *mut ::callback_iox2::Iox2Notifier
            ),
            _ => quote!(),
        }
    });
    let output_params = output_endpoints.iter().map(|endpoint| {
        let name = &endpoint.name;
        let ty = &endpoint.payload;
        if endpoint.repeated {
            let slots = repeated_output_slots_ident(endpoint);
            return match endpoint.kind {
                EndpointKind::Output | EndpointKind::OutputDefault => quote!(
                    #slots: &mut ::std::vec::Vec<
                        ::core::option::Option<::callback::OutputDefault<'_, '_, #ty>>
                    >
                ),
                EndpointKind::IoxOutput => quote!(
                    #slots: &mut ::std::vec::Vec<
                        ::core::option::Option<::callback_iox2::Iox2Output<'_, #ty>>
                    >
                ),
                _ => quote!(),
            };
        }
        match endpoint.kind {
            EndpointKind::Output | EndpointKind::OutputDefault => quote!(
                #name: &mut ::core::option::Option<::callback::OutputDefault<'_, '_, #ty>>
            ),
            EndpointKind::IoxOutput => quote!(
                #name: &mut ::core::option::Option<::callback_iox2::Iox2Output<'_, #ty>>
            ),
            EndpointKind::Uninit => quote!(
                #name: &mut ::core::option::Option<::callback::Output<'_, '_, #ty>>
            ),
            EndpointKind::OutputSpan | EndpointKind::IoxOutputSpan => {
                let span_ty = match endpoint.kind {
                    EndpointKind::OutputSpan => {
                        quote!(::callback::OutputSpan<'_, '_, #ty>)
                    }
                    EndpointKind::IoxOutputSpan => {
                        quote!(::callback_iox2::Iox2OutputSpan<'_, #ty>)
                    }
                    _ => unreachable!(),
                };
                quote!(#name: &mut #span_ty)
            }
            EndpointKind::IoxNotifier => quote!(
                #name: &mut ::callback_iox2::Iox2Notifier
            ),
            _ => quote!(),
        }
    });
    let output_inits = output_endpoints.iter().map(|endpoint| {
        let name = &endpoint.name;
        let ty = &endpoint.payload;
        if endpoint.repeated {
            let slots = repeated_output_slots_ident(endpoint);
            return match endpoint.kind {
                EndpointKind::Output | EndpointKind::OutputDefault => quote!(
                    #slots: #slots as *mut ::std::vec::Vec<
                        ::core::option::Option<::callback::OutputDefault<'_, '_, #ty>>
                    > as *mut ::std::vec::Vec<
                        ::core::option::Option<::callback::OutputDefault<'static, 'static, #ty>>
                    >
                ),
                EndpointKind::IoxOutput => quote!(
                    #slots: #slots as *mut ::std::vec::Vec<
                        ::core::option::Option<::callback_iox2::Iox2Output<'_, #ty>>
                    > as *mut ::std::vec::Vec<
                        ::core::option::Option<::callback_iox2::Iox2Output<'static, #ty>>
                    >
                ),
                _ => quote!(),
            };
        }
        match endpoint.kind {
            EndpointKind::Output | EndpointKind::OutputDefault => quote!(
                #name: #name as *mut ::core::option::Option<
                    ::callback::OutputDefault<'_, '_, #ty>
                > as *mut ::core::option::Option<
                    ::callback::OutputDefault<'static, 'static, #ty>
                >
            ),
            EndpointKind::IoxOutput => quote!(
                #name: #name as *mut ::core::option::Option<
                    ::callback_iox2::Iox2Output<'_, #ty>
                > as *mut ::core::option::Option<
                    ::callback_iox2::Iox2Output<'static, #ty>
                >
            ),
            EndpointKind::Uninit => quote!(
                #name: #name as *mut ::core::option::Option<
                    ::callback::Output<'_, '_, #ty>
                > as *mut ::core::option::Option<
                    ::callback::Output<'static, 'static, #ty>
                >
            ),
            EndpointKind::OutputSpan | EndpointKind::IoxOutputSpan => {
                let entries = span_entries_ident(endpoint);
                let (from_ty, to_ty) = match endpoint.kind {
                    EndpointKind::OutputSpan => (
                        quote!(::callback::OutputSpan<'_, '_, #ty>),
                        quote!(::callback::OutputSpan<'static, 'static, #ty>),
                    ),
                    EndpointKind::IoxOutputSpan => (
                        quote!(::callback_iox2::Iox2OutputSpan<'_, #ty>),
                        quote!(::callback_iox2::Iox2OutputSpan<'static, #ty>),
                    ),
                    _ => unreachable!(),
                };
                quote!(
                    #name: #name as *mut #from_ty
                        as *mut #to_ty,
                    #entries: ::std::vec::Vec::new()
                )
            }
            EndpointKind::IoxNotifier => quote!(
                #name: #name as *mut ::callback_iox2::Iox2Notifier
            ),
            _ => quote!(),
        }
    });
    let output_methods = output_endpoints.iter().map(|endpoint| {
        let name = &endpoint.name;
        let ty = &endpoint.payload;
        if endpoint.repeated {
            return repeated_output_methods(endpoint);
        }
        match endpoint.kind {
            EndpointKind::Output | EndpointKind::OutputDefault | EndpointKind::IoxOutput => {
                let value = format_ident!("{name}_value");
                let send = format_ident!("{name}_send");
                quote! {
                    /// # Safety
                    /// The returned reference is only valid until the next `#send` call and
                    /// must not escape the C++ `run` call.
                    pub unsafe fn #value(&mut self) -> &mut #ty {
                        // SAFETY: view construction guarantees the slot outlives the view;
                        // the `&mut self` borrow makes access exclusive for its duration.
                        let slot = unsafe { &mut *self.#name };
                        slot.as_mut()
                            .expect("output value accessed after send")
                            .value_mut()
                    }

                    pub fn #send(&mut self) {
                        // SAFETY: view construction guarantees the slot outlives the view;
                        // the `&mut self` borrow makes access exclusive for its duration.
                        if let ::core::option::Option::Some(output) =
                            unsafe { &mut *self.#name }.take()
                        {
                            output.send();
                        }
                    }
                }
            }
            EndpointKind::Uninit => {
                let uninit = format_ident!("{name}_uninit");
                let (send_thunk, discard_thunk) = uninit_thunk_idents(callback_ident, endpoint);
                quote! {
                    /// Returns a descriptor for in-place construction. Feed it to
                    /// `cfw::OutputUninit::init<T>(...)` in C++ to get an owning
                    /// output handle. Null payload means no slot was available.
                    pub fn #uninit(&mut self) -> ::callback_cxx::OutputUninit {
                        // SAFETY: view construction guarantees the slot outlives the view;
                        // the `&mut self` borrow makes access exclusive for its duration.
                        let slot = unsafe { &mut *self.#name };
                        let payload = slot.as_mut().map_or(
                            ::core::ptr::null_mut(),
                            |output| {
                                output.payload_uninit().as_mut_ptr()
                                    as *mut ::core::ffi::c_void
                            },
                        );
                        ::callback_cxx::OutputUninit {
                            payload,
                            context: self as *mut Self as *mut ::core::ffi::c_void,
                            send: #send_thunk,
                            discard: #discard_thunk,
                            index: 0,
                        }
                    }
                }
            }
            EndpointKind::OutputSpan | EndpointKind::IoxOutputSpan => {
                span_output_methods(callback_ident, endpoint)
            }
            EndpointKind::IoxNotifier => {
                let send = format_ident!("{name}_send");
                quote! {
                    pub fn #send(&mut self) {
                        // SAFETY: view construction guarantees the notifier outlives the view;
                        // the `&mut self` borrow makes access exclusive for its duration.
                        ::callback_iox2::Iox2NotifyOutput::new(unsafe { &mut *self.#name }).send();
                    }
                }
            }
            _ => quote!(),
        }
    });

    let uninit_thunks = output_endpoints
        .iter()
        .filter(|endpoint| matches!(endpoint.kind, EndpointKind::Uninit))
        .map(|endpoint| {
            let name = &endpoint.name;
            let (send_thunk, discard_thunk) = uninit_thunk_idents(callback_ident, endpoint);
            quote! {
                #[allow(non_snake_case)]
                unsafe extern "C" fn #send_thunk(
                    context: *mut ::core::ffi::c_void,
                    _index: usize,
                ) {
                    // SAFETY: context is the live view for the duration of `run`.
                    let view = unsafe { &mut *(context as *mut #view_outputs) };
                    if let ::core::option::Option::Some(output) =
                        unsafe { &mut *view.#name }.take()
                    {
                        // SAFETY: C++ initialized the payload before sending.
                        unsafe { output.assume_init() }.send();
                    }
                }

                #[allow(non_snake_case)]
                unsafe extern "C" fn #discard_thunk(
                    context: *mut ::core::ffi::c_void,
                    _index: usize,
                ) {
                    // SAFETY: context is the live view for the duration of `run`.
                    let view = unsafe { &mut *(context as *mut #view_outputs) };
                    let _ = unsafe { &mut *view.#name }.take();
                }
            }
        });

    let span_thunks = output_endpoints
        .iter()
        .filter(|endpoint| {
            matches!(
                endpoint.kind,
                EndpointKind::OutputSpan | EndpointKind::IoxOutputSpan
            )
        })
        .map(|endpoint| {
            let name = &endpoint.name;
            let ty = &endpoint.payload;
            let take_entry_uninit_inner = format_ident!("{name}_span_take_entry_uninit_inner");
            let take_entry_inner = format_ident!("{name}_span_take_entry_inner");
            let send_inner = format_ident!("{name}_span_send_inner");
            let discard_inner = format_ident!("{name}_span_discard_inner");
            let (take_entry_uninit_thunk, take_entry_thunk, send_thunk, discard_thunk) =
                span_thunk_idents(callback_ident, endpoint);
            quote! {
                #[allow(non_snake_case)]
                unsafe extern "C" fn #take_entry_uninit_thunk(
                    context: *mut ::core::ffi::c_void,
                ) -> ::callback_cxx::SpanEntryOutcome {
                    // SAFETY: context is the live view for the duration of `run`.
                    let view = unsafe { &mut *(context as *mut #view_outputs) };
                    view.#take_entry_uninit_inner()
                }

                #[allow(non_snake_case)]
                unsafe extern "C" fn #take_entry_thunk(
                    context: *mut ::core::ffi::c_void,
                    value: *mut ::core::ffi::c_void,
                ) -> ::callback_cxx::SpanEntryOutcome {
                    // SAFETY: C++ always passes a live, moved-in payload pointer.
                    let value = unsafe { value.cast::<#ty>().read() };
                    // SAFETY: context is the live view for the duration of `run`.
                    let view = unsafe { &mut *(context as *mut #view_outputs) };
                    view.#take_entry_inner(value)
                }

                #[allow(non_snake_case)]
                unsafe extern "C" fn #send_thunk(
                    context: *mut ::core::ffi::c_void,
                    index: usize,
                ) {
                    // SAFETY: context is the live view for the duration of `run`.
                    let view = unsafe { &mut *(context as *mut #view_outputs) };
                    view.#send_inner(index);
                }

                #[allow(non_snake_case)]
                unsafe extern "C" fn #discard_thunk(
                    context: *mut ::core::ffi::c_void,
                    index: usize,
                ) {
                    // SAFETY: context is the live view for the duration of `run`.
                    let view = unsafe { &mut *(context as *mut #view_outputs) };
                    view.#discard_inner(index);
                }
            }
        });

    let span_slots = output_endpoints
        .iter()
        .filter(|endpoint| {
            matches!(
                endpoint.kind,
                EndpointKind::OutputSpan | EndpointKind::IoxOutputSpan
            )
        })
        .map(|endpoint| {
            let slot = span_slot_ident(callback_ident, endpoint);
            let ty = &endpoint.payload;
            let (uninit_ty, entry_ty) = match endpoint.kind {
                EndpointKind::OutputSpan => (
                    quote!(::callback::OutputSpanEntryUninit<'static, 'static, 'static, #ty>),
                    quote!(::callback::OutputSpanEntry<'static, 'static, 'static, #ty>),
                ),
                EndpointKind::IoxOutputSpan => (
                    quote!(::callback_iox2::Iox2OutputSpanEntryUninit<'static, 'static, #ty>),
                    quote!(::callback_iox2::Iox2OutputSpanEntry<'static, 'static, #ty>),
                ),
                _ => unreachable!(),
            };
            quote! {
                #[doc(hidden)]
                enum #slot {
                    Uninit(#uninit_ty),
                    Written(#entry_ty),
                    Sent,
                }
            }
        });

    quote! {
        #(#uninit_thunks)*
        #(#span_thunks)*
        #(#span_slots)*

        #[doc(hidden)]
        pub struct #view_inputs {
            #(#input_fields,)*
        }

        impl #view_inputs {
            #[doc(hidden)]
            pub fn new(#(#input_params),*) -> Self {
                Self { #(#input_inits,)* }
            }

            #(#input_methods)*
        }

        #[doc(hidden)]
        pub struct #view_outputs {
            #(#output_fields,)*
        }

        impl #view_outputs {
            #[doc(hidden)]
            pub fn new(#(#output_params),*) -> Self {
                Self { #(#output_inits,)* }
            }

            #(#output_methods)*
        }
    }
}

fn optional_input_methods(endpoint: &Endpoint) -> TokenStream2 {
    let name = &endpoint.name;
    let payload = &endpoint.payload;
    let has_value = format_ident!("{name}_has_value");
    let len = format_ident!("{name}_len");
    let value = format_ident!("{name}_value");
    let try_value = format_ident!("{name}_try_value");
    let at = format_ident!("{name}_at");
    let pop = format_ident!("{name}_pop");
    let clear = format_ident!("{name}_clear");
    let header = format_ident!("{name}_header");
    let iox = matches!(
        endpoint.kind,
        EndpointKind::IoxInput | EndpointKind::IoxSpan | EndpointKind::IoxRequiredSpan
    );
    let pop_check = if iox {
        quote!(unsafe { &mut *self.#name }.pop())
    } else {
        quote!(unsafe { &mut *self.#name }.pop().is_some())
    };
    let clear_loop = if iox {
        quote!(while input.pop() {})
    } else {
        quote!(while input.pop().is_some() {})
    };
    quote! {
        pub fn #has_value(&self) -> bool {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            unsafe { &*self.#name }.value().is_some()
        }

        pub fn #len(&self) -> usize {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            unsafe { &*self.#name }.len()
        }

        /// # Safety
        /// The returned reference is only valid for the duration of the C++ `run` call.
        pub unsafe fn #value(&self) -> &#payload {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            unsafe { &*self.#name }
                .value()
                .expect("input value accessed while empty")
        }

        /// Returns null when the input queue is empty. The pointer is only
        /// valid for the duration of the C++ `run` call.
        pub fn #try_value(&self) -> *const #payload {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            unsafe { &*self.#name }
                .value()
                .map_or(::core::ptr::null(), |value| value as *const #payload)
        }

        /// # Safety
        /// The returned reference is only valid for the duration of the C++ `run` call.
        pub unsafe fn #at(&self, index: usize) -> &#payload {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            unsafe { &*self.#name }
                .inputs()
                .nth(index)
                .map(|message| &message.message)
                .expect("input index out of range")
        }

        /// Drops the front message and reports whether one existed.
        pub fn #pop(&mut self) -> bool {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            #pop_check
        }

        /// Drops every queued message.
        pub fn #clear(&mut self) {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            let input = unsafe { &mut *self.#name };
            #clear_loop
        }

        pub fn #header(&self) -> ::callback_cxx::ffi::MessageHeader {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            let header = unsafe { &*self.#name }
                .header()
                .expect("input header accessed while empty");
            ::callback_cxx::message_header(header)
        }
    }
}

fn event_input_methods(endpoint: &Endpoint) -> TokenStream2 {
    let name = &endpoint.name;
    let count = format_ident!("{name}_count");
    let len = format_ident!("{name}_len");
    let event_id = format_ident!("{name}_event_id");
    let record_count = format_ident!("{name}_record_count");
    quote! {
        pub fn #count(&self) -> u64 {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            ::callback_iox2::Iox2Event::new(unsafe { &*self.#name }).count()
        }

        pub fn #len(&self) -> usize {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            ::callback_iox2::Iox2Event::new(unsafe { &*self.#name })
                .events()
                .count()
        }

        pub fn #event_id(&self, index: usize) -> u64 {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            let event = ::callback_iox2::Iox2Event::new(unsafe { &*self.#name });
            event
                .events()
                .nth(index)
                .expect("event index out of range")
                .event_id
                .as_value() as u64
        }

        pub fn #record_count(&self, index: usize) -> u64 {
            // SAFETY: view construction guarantees the endpoint outlives the view.
            let event = ::callback_iox2::Iox2Event::new(unsafe { &*self.#name });
            event
                .events()
                .nth(index)
                .expect("event index out of range")
                .count
        }
    }
}

fn repeated_output_slots_ident(endpoint: &Endpoint) -> Ident {
    let name = &endpoint.name;
    format_ident!("{name}_slots")
}

fn repeated_input_methods(endpoint: &Endpoint) -> TokenStream2 {
    let name = &endpoint.name;
    let payload = &endpoint.payload;
    let count = format_ident!("{name}_count");
    let header = format_ident!("{name}_header");
    match endpoint.kind {
        EndpointKind::Required => quote! {
            pub fn #count(&self) -> usize {
                // SAFETY: view construction guarantees the endpoint outlives the view.
                unsafe { &*self.#name }.len()
            }

            /// # Safety
            /// The returned reference is only valid for the duration of the C++ `run` call.
            pub unsafe fn #name(&self, slot: usize) -> &#payload {
                // SAFETY: view construction guarantees the endpoint outlives the view.
                let input = unsafe { &*self.#name }
                    .get(slot)
                    .expect("repeated input index out of range");
                let value = input.value() as *const #payload;
                // SAFETY: the slot buffer is retained for the duration of the `run` call.
                unsafe { &*value }
            }

            pub fn #header(&self, slot: usize) -> ::callback_cxx::ffi::MessageHeader {
                // SAFETY: view construction guarantees the endpoint outlives the view.
                let input = unsafe { &*self.#name }
                    .get(slot)
                    .expect("repeated input index out of range");
                ::callback_cxx::message_header(input.header())
            }
        },
        _ => {
            let has_value = format_ident!("{name}_has_value");
            let len = format_ident!("{name}_len");
            let value = format_ident!("{name}_value");
            let try_value = format_ident!("{name}_try_value");
            let at = format_ident!("{name}_at");
            let pop = format_ident!("{name}_pop");
            let clear = format_ident!("{name}_clear");
            let iox = matches!(
                endpoint.kind,
                EndpointKind::IoxInput | EndpointKind::IoxSpan | EndpointKind::IoxRequiredSpan
            );
            let pop_check = if iox {
                quote!(input.pop())
            } else {
                quote!(input.pop().is_some())
            };
            let clear_loop = if iox {
                quote!(while input.pop() {})
            } else {
                quote!(while input.pop().is_some() {})
            };
            quote! {
                pub fn #count(&self) -> usize {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    unsafe { &*self.#name }.len()
                }

                pub fn #has_value(&self, slot: usize) -> bool {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    unsafe { &*self.#name }
                        .get(slot)
                        .expect("repeated input index out of range")
                        .value()
                        .is_some()
                }

                pub fn #len(&self, slot: usize) -> usize {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    unsafe { &*self.#name }
                        .get(slot)
                        .expect("repeated input index out of range")
                        .len()
                }

                /// # Safety
                /// The returned reference is only valid for the duration of the C++ `run` call.
                pub unsafe fn #value(&self, slot: usize) -> &#payload {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    let input = unsafe { &*self.#name }
                        .get(slot)
                        .expect("repeated input index out of range");
                    let value = input
                        .value()
                        .expect("input value accessed while empty") as *const #payload;
                    // SAFETY: the slot buffer is retained for the duration of the `run` call.
                    unsafe { &*value }
                }

                /// Returns null when the input queue is empty. The pointer is only
                /// valid for the duration of the C++ `run` call.
                pub fn #try_value(&self, slot: usize) -> *const #payload {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    unsafe { &*self.#name }
                        .get(slot)
                        .expect("repeated input index out of range")
                        .value()
                        .map_or(::core::ptr::null(), |value| value as *const #payload)
                }

                /// # Safety
                /// The returned reference is only valid for the duration of the C++ `run` call.
                pub unsafe fn #at(&self, slot: usize, index: usize) -> &#payload {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    let input = unsafe { &*self.#name }
                        .get(slot)
                        .expect("repeated input index out of range");
                    let value = input
                        .inputs()
                        .nth(index)
                        .map(|message| &message.message)
                        .expect("input index out of range") as *const #payload;
                    // SAFETY: the slot buffer is retained for the duration of the `run` call.
                    unsafe { &*value }
                }

                /// Drops the front message in a slot and reports whether one existed.
                pub fn #pop(&mut self, slot: usize) -> bool {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    let mut input = unsafe { &*self.#name }
                        .get(slot)
                        .expect("repeated input index out of range");
                    #pop_check
                }

                /// Drops every queued message in a slot.
                pub fn #clear(&mut self, slot: usize) {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    let mut input = unsafe { &*self.#name }
                        .get(slot)
                        .expect("repeated input index out of range");
                    #clear_loop
                }

                pub fn #header(&self, slot: usize) -> ::callback_cxx::ffi::MessageHeader {
                    // SAFETY: view construction guarantees the endpoint outlives the view.
                    let input = unsafe { &*self.#name }
                        .get(slot)
                        .expect("repeated input index out of range");
                    ::callback_cxx::message_header(
                        input
                            .header()
                            .expect("input header accessed while empty"),
                    )
                }
            }
        }
    }
}

fn repeated_output_methods(endpoint: &Endpoint) -> TokenStream2 {
    let name = &endpoint.name;
    let ty = &endpoint.payload;
    let slots = repeated_output_slots_ident(endpoint);
    let count = format_ident!("{name}_count");
    let value = format_ident!("{name}_value");
    let send = format_ident!("{name}_send");
    quote! {
        pub fn #count(&self) -> usize {
            // SAFETY: view construction guarantees the slots outlive the view.
            unsafe { &*self.#slots }.len()
        }

        /// # Safety
        /// The returned reference is only valid until the next `#send` call and
        /// must not escape the C++ `run` call.
        pub unsafe fn #value(&mut self, slot: usize) -> &mut #ty {
            // SAFETY: view construction guarantees the slots outlive the view;
            // the `&mut self` borrow makes access exclusive for its duration.
            let slots = unsafe { &mut *self.#slots };
            slots
                .get_mut(slot)
                .expect("repeated output index out of range")
                .as_mut()
                .expect("output value accessed after send")
                .value_mut()
        }

        pub fn #send(&mut self, slot: usize) {
            // SAFETY: view construction guarantees the slots outlive the view;
            // the `&mut self` borrow makes access exclusive for its duration.
            let slots = unsafe { &mut *self.#slots };
            if let ::core::option::Option::Some(output) = slots
                .get_mut(slot)
                .expect("repeated output index out of range")
                .take()
            {
                output.send();
            }
        }
    }
}

fn uninit_thunk_idents(callback_ident: &Ident, endpoint: &Endpoint) -> (Ident, Ident) {
    let name = &endpoint.name;
    (
        format_ident!("__cfw_{callback_ident}_{name}_uninit_send"),
        format_ident!("__cfw_{callback_ident}_{name}_uninit_discard"),
    )
}

fn span_output_methods(callback_ident: &Ident, endpoint: &Endpoint) -> TokenStream2 {
    let name = &endpoint.name;
    let ty = &endpoint.payload;
    let slot = span_slot_ident(callback_ident, endpoint);
    let entries = span_entries_ident(endpoint);
    let span = format_ident!("{name}_span");
    let take_entry_uninit_inner = format_ident!("{name}_span_take_entry_uninit_inner");
    let take_entry_inner = format_ident!("{name}_span_take_entry_inner");
    let send_inner = format_ident!("{name}_span_send_inner");
    let discard_inner = format_ident!("{name}_span_discard_inner");
    let (take_entry_uninit_thunk, take_entry_thunk, send_thunk, discard_thunk) =
        span_thunk_idents(callback_ident, endpoint);
    quote! {
        /// Returns a span proxy. Each take returns an owning handle
        /// that sends or releases only its own slot.
        pub fn #span(&mut self) -> ::callback_cxx::SpanHandle {
            ::callback_cxx::SpanHandle {
                context: self as *mut Self as *mut ::core::ffi::c_void,
                take_entry_uninit_fn: #take_entry_uninit_thunk,
                take_entry_fn: #take_entry_thunk,
            }
        }

        fn #take_entry_uninit_inner(&mut self) -> ::callback_cxx::SpanEntryOutcome {
            // SAFETY: view construction guarantees the span outlives the view.
            let span = unsafe { &*self.#name };
            match span.try_take_entry_uninit() {
                ::callback::TakeEntry::Taken(mut entry) => {
                    let payload = entry.payload_uninit().as_mut_ptr()
                        as *mut ::core::ffi::c_void;
                    let index = self.#entries.len();
                    self.#entries.push(#slot::Uninit(entry));
                    ::callback_cxx::SpanEntryOutcome {
                        output: ::callback_cxx::OutputUninit {
                            payload,
                            context: self as *mut Self as *mut ::core::ffi::c_void,
                            send: #send_thunk,
                            discard: #discard_thunk,
                            index,
                        },
                        status: ::callback_cxx::SpanEntryStatus::Taken,
                    }
                }
                ::callback::TakeEntry::Full => {
                    ::callback_cxx::SpanEntryOutcome {
                        output: ::callback_cxx::OutputUninit {
                            payload: ::core::ptr::null_mut(),
                            context: self as *mut Self as *mut ::core::ffi::c_void,
                            send: #send_thunk,
                            discard: #discard_thunk,
                            index: 0,
                        },
                        status: ::callback_cxx::SpanEntryStatus::Full,
                    }
                }
                ::callback::TakeEntry::ArenaExhausted => {
                    ::callback_cxx::SpanEntryOutcome {
                        output: ::callback_cxx::OutputUninit {
                            payload: ::core::ptr::null_mut(),
                            context: self as *mut Self as *mut ::core::ffi::c_void,
                            send: #send_thunk,
                            discard: #discard_thunk,
                            index: 0,
                        },
                        status: ::callback_cxx::SpanEntryStatus::ArenaExhausted,
                    }
                }
            }
        }

        fn #take_entry_inner(&mut self, value: #ty) -> ::callback_cxx::SpanEntryOutcome {
            // SAFETY: view construction guarantees the span outlives the view.
            let span = unsafe { &*self.#name };
            match span.try_take_entry(value) {
                ::callback::TakeEntry::Taken(mut entry) => {
                    let payload = entry.value_mut() as *mut #ty
                        as *mut ::core::ffi::c_void;
                    let index = self.#entries.len();
                    self.#entries.push(#slot::Written(entry));
                    ::callback_cxx::SpanEntryOutcome {
                        output: ::callback_cxx::OutputUninit {
                            payload,
                            context: self as *mut Self as *mut ::core::ffi::c_void,
                            send: #send_thunk,
                            discard: #discard_thunk,
                            index,
                        },
                        status: ::callback_cxx::SpanEntryStatus::Taken,
                    }
                }
                ::callback::TakeEntry::Full => {
                    ::callback_cxx::SpanEntryOutcome {
                        output: ::callback_cxx::OutputUninit {
                            payload: ::core::ptr::null_mut(),
                            context: self as *mut Self as *mut ::core::ffi::c_void,
                            send: #send_thunk,
                            discard: #discard_thunk,
                            index: 0,
                        },
                        status: ::callback_cxx::SpanEntryStatus::Full,
                    }
                }
                ::callback::TakeEntry::ArenaExhausted => {
                    ::callback_cxx::SpanEntryOutcome {
                        output: ::callback_cxx::OutputUninit {
                            payload: ::core::ptr::null_mut(),
                            context: self as *mut Self as *mut ::core::ffi::c_void,
                            send: #send_thunk,
                            discard: #discard_thunk,
                            index: 0,
                        },
                        status: ::callback_cxx::SpanEntryStatus::ArenaExhausted,
                    }
                }
            }
        }

        fn #send_inner(&mut self, index: usize) {
            let ::core::option::Option::Some(slot) =
                self.#entries.get_mut(index)
            else {
                return;
            };
            let slot = ::core::mem::replace(slot, #slot::Sent);
            match slot {
                // SAFETY: C++ initialized the payload in place.
                #slot::Uninit(entry) => unsafe { entry.assume_init() }.send(),
                #slot::Written(entry) => entry.send(),
                #slot::Sent => {}
            }
        }

        fn #discard_inner(&mut self, index: usize) {
            let ::core::option::Option::Some(slot) =
                self.#entries.get_mut(index)
            else {
                return;
            };
            let _ = ::core::mem::replace(slot, #slot::Sent);
        }
    }
}

fn span_thunk_idents(callback_ident: &Ident, endpoint: &Endpoint) -> (Ident, Ident, Ident, Ident) {
    let name = &endpoint.name;
    (
        format_ident!("__cfw_{callback_ident}_{name}_span_take_entry_uninit"),
        format_ident!("__cfw_{callback_ident}_{name}_span_take_entry"),
        format_ident!("__cfw_{callback_ident}_{name}_span_send"),
        format_ident!("__cfw_{callback_ident}_{name}_span_discard"),
    )
}

fn span_slot_ident(callback_ident: &Ident, endpoint: &Endpoint) -> Ident {
    let name = &endpoint.name;
    format_ident!("{callback_ident}{name}SpanSlot")
}

fn span_entries_ident(endpoint: &Endpoint) -> Ident {
    let name = &endpoint.name;
    format_ident!("{name}_entries")
}

fn invocation(
    name: &Ident,
    view_inputs: &Ident,
    view_outputs: &Ident,
    endpoints: &[Endpoint],
) -> TokenStream2 {
    let mut prelude = Vec::new();
    let mut input_args = Vec::new();
    let mut output_args = Vec::new();
    for endpoint in endpoints {
        let endpoint_name = &endpoint.name;
        if endpoint.is_input() {
            if endpoint.repeated {
                match endpoint.kind {
                    EndpointKind::Required => {
                        prelude.push(quote!(
                            let #endpoint_name = ::callback::RepeatedRequiredInput::new(&__cfw_inputs.#endpoint_name);
                        ));
                    }
                    EndpointKind::IoxInput => {
                        prelude.push(quote!(
                            let #endpoint_name = ::callback_iox2::Iox2RepeatedInput::new(&__cfw_inputs.#endpoint_name);
                        ));
                    }
                    _ => {
                        prelude.push(quote!(
                            let #endpoint_name = ::callback::RepeatedInput::new(&__cfw_inputs.#endpoint_name);
                        ));
                    }
                }
                input_args.push(quote!(&#endpoint_name));
                continue;
            }
            match endpoint.kind {
                EndpointKind::Required => {
                    prelude.push(quote!(
                        let #endpoint_name = ::callback::RequiredInput::new(&__cfw_inputs.#endpoint_name.0);
                    ));
                    input_args.push(quote!(&#endpoint_name));
                }
                EndpointKind::IoxRequired => {
                    prelude.push(quote!(
                        let #endpoint_name = ::callback_iox2::Iox2RequiredInput::new(&__cfw_inputs.#endpoint_name.0);
                    ));
                    input_args.push(quote!(&#endpoint_name));
                }
                EndpointKind::RequiredSpan => {
                    prelude.push(quote!(
                        let mut #endpoint_name = ::callback::RequiredSpan::new(
                            __cfw_inputs.#endpoint_name.subscriber(),
                            __cfw_inputs.#endpoint_name.min_count(),
                        );
                    ));
                    input_args.push(quote!(&mut #endpoint_name));
                }
                EndpointKind::IoxInput => {
                    let subscriber = if endpoint.single_message {
                        quote!(&__cfw_inputs.#endpoint_name.0)
                    } else {
                        quote!(&__cfw_inputs.#endpoint_name)
                    };
                    prelude.push(quote!(
                        let mut #endpoint_name = ::callback_iox2::Iox2OptionalInput::new(#subscriber);
                    ));
                    input_args.push(quote!(&mut #endpoint_name));
                }
                EndpointKind::IoxSpan => {
                    prelude.push(quote!(
                        let mut #endpoint_name = ::callback_iox2::Iox2SpanInput::new(&__cfw_inputs.#endpoint_name);
                    ));
                    input_args.push(quote!(&mut #endpoint_name));
                }
                EndpointKind::IoxRequiredSpan => {
                    prelude.push(quote!(
                        let mut #endpoint_name = ::callback_iox2::Iox2RequiredSpanInput::new(
                            __cfw_inputs.#endpoint_name.subscriber(),
                            __cfw_inputs.#endpoint_name.min_count(),
                        );
                    ));
                    input_args.push(quote!(&mut #endpoint_name));
                }
                EndpointKind::IoxEvent => {
                    input_args.push(quote!(&__cfw_inputs.#endpoint_name));
                }
                _ => {
                    let input = if endpoint.single_message {
                        quote!(__cfw_inputs.#endpoint_name.0.input_readonly())
                    } else {
                        quote!(__cfw_inputs.#endpoint_name.input_readonly())
                    };
                    prelude.push(quote!(
                        let mut #endpoint_name = #input;
                    ));
                    input_args.push(quote!(&mut #endpoint_name));
                }
            }
        } else if endpoint.repeated {
            let slots = repeated_output_slots_ident(endpoint);
            match endpoint.kind {
                EndpointKind::Output | EndpointKind::OutputDefault => {
                    prelude.push(quote! {
                        let mut #slots = ::std::vec::Vec::with_capacity(__cfw_outputs.#endpoint_name.len());
                        for __cfw_publisher in &mut __cfw_outputs.#endpoint_name {
                            #slots.push(::core::option::Option::Some(
                                __cfw_publisher.loan(::core::default::Default::default())?
                            ));
                        }
                    });
                    output_args.push(quote!(&mut #slots));
                }
                EndpointKind::IoxOutput => {
                    prelude.push(quote! {
                        let mut #slots = ::std::vec::Vec::with_capacity(__cfw_outputs.#endpoint_name.len());
                        for __cfw_publisher in &mut __cfw_outputs.#endpoint_name {
                            #slots.push(::core::option::Option::Some(
                                ::callback_iox2::Iox2Output::new_default(__cfw_publisher)
                                    .expect("callback output loan failed")
                            ));
                        }
                    });
                    output_args.push(quote!(&mut #slots));
                }
                _ => {}
            }
        } else {
            match endpoint.kind {
                EndpointKind::Output | EndpointKind::OutputDefault => {
                    let slot = format_ident!("{endpoint_name}_slot");
                    prelude.push(quote! {
                        let mut #slot = ::core::option::Option::Some(
                            __cfw_outputs.#endpoint_name.loan(::core::default::Default::default())?
                        );
                    });
                    output_args.push(quote!(&mut #slot));
                }
                EndpointKind::IoxOutput => {
                    let slot = format_ident!("{endpoint_name}_slot");
                    prelude.push(quote! {
                        let mut #slot = ::core::option::Option::Some(
                            ::callback_iox2::Iox2Output::new_default(&mut __cfw_outputs.#endpoint_name)
                                .expect("callback output loan failed")
                        );
                    });
                    output_args.push(quote!(&mut #slot));
                }
                EndpointKind::IoxNotifier => {
                    output_args.push(quote!(&mut __cfw_outputs.#endpoint_name));
                }
                EndpointKind::Uninit => {
                    let slot = format_ident!("{endpoint_name}_slot");
                    prelude.push(quote! {
                        let mut #slot = ::core::option::Option::Some(
                            __cfw_outputs.#endpoint_name.loan_uninit()?
                        );
                    });
                    output_args.push(quote!(&mut #slot));
                }
                EndpointKind::OutputSpan | EndpointKind::IoxOutputSpan => {
                    // The span is declared before the view, so the view's entries
                    // (which borrow it) drop first on both normal and unwinding exits.
                    prelude.push(quote! {
                        let mut #endpoint_name = __cfw_outputs.#endpoint_name.span();
                    });
                    output_args.push(quote!(&mut #endpoint_name));
                }
                _ => {}
            }
        }
    }
    let call = quote! {
        if let ::core::result::Result::Err(error) = __cfw_user
            .callback
            .pin_mut()
            .run(&mut __cfw_cxx_inputs, &mut __cfw_cxx_outputs, &__cfw_cxx_context)
        {
            ::std::panic!("{} failed: {error}", ::core::stringify!(#name));
        }
    };
    quote! {
        #(#prelude)*
        let mut __cfw_cxx_inputs = #view_inputs::new(#(#input_args),*);
        let mut __cfw_cxx_outputs = #view_outputs::new(#(#output_args),*);
        let __cfw_cxx_context = ::callback_cxx::context(__cfw_context);
        #call
        ::core::result::Result::Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand_source(source: &str) -> Result<TokenStream2> {
        expand(syn::parse_str::<CxxCallbackSpec>(source)?)
    }

    #[test]
    fn generates_documented_view_conventions() {
        let tokens = expand_source(
            r#"
            bridge: ffi,
            name: Probe,
            cxx_type: ProbeCallback,
            factory: make_probe_callback,
            subscribers: {
                integer: RequiredInput<u64> { channel: "integer", trigger: true },
                gain: OptionalInput<f64> { channel: "gain", capacity: 4 },
                span_in: InputSpan<u64> { channel: "span_in", capacity: 4 },
                required_span: RequiredSpan<u64> { channel: "required_span", capacity: 8, trigger: true, min_count: 2 },
            },
            publishers: {
                report: Output<String> { channel: "report" },
                raw: OutputUninit<String> { channel: "raw" },
                numbers: OutputSpan<u64> { channel: "numbers", capacity: 4 },
            },
            "#,
        )
        .unwrap()
        .to_string();
        for expected in [
            "pub unsafe fn integer",
            "pub fn integer_header",
            "pub fn gain_has_value",
            "pub fn gain_len",
            "pub unsafe fn gain_value",
            "pub fn gain_try_value",
            "pub unsafe fn gain_at",
            "pub fn gain_pop",
            "pub fn gain_clear",
            "pub fn gain_header",
            "pub fn required_span_has_value",
            "pub fn required_span_len",
            "pub unsafe fn required_span_value",
            "pub fn required_span_pop",
            "pub fn required_span_clear",
            "pub fn required_span_header",
            "pub unsafe fn report_value",
            "pub fn report_send",
            "pub fn raw_uninit",
            "pub fn numbers_span",
            "ProbenumbersSpanSlot",
        ] {
            assert!(
                tokens.contains(expected),
                "missing `{expected}` in generated tokens:\n{tokens}"
            );
        }
    }

    #[test]
    fn generates_repeated_endpoint_views() {
        let tokens = expand_source(
            r#"
            bridge: ffi,
            name: Probe,
            cxx_type: ProbeCallback,
            factory: make_probe_callback,
            subscribers: {
                required: RepeatedRequiredInput<u64> { capacity: 4, trigger: true },
                optional: RepeatedInput<f64> { capacity: 4 },
            },
            publishers: {
                results: RepeatedOutput<String> { capacity: 2 },
            },
            "#,
        )
        .unwrap()
        .to_string();
        for expected in [
            "pub fn required_count",
            "pub unsafe fn required",
            "pub fn required_header",
            "pub fn optional_count",
            "pub fn optional_has_value",
            "pub unsafe fn optional_value",
            "pub fn optional_try_value",
            "pub unsafe fn optional_at",
            "pub fn optional_pop",
            "pub fn optional_clear",
            "pub fn results_count",
            "pub unsafe fn results_value",
            "pub fn results_send",
            "RepeatedRequiredInput",
            "RepeatedInput",
        ] {
            assert!(
                tokens.contains(expected),
                "missing `{expected}` in generated tokens:\n{tokens}"
            );
        }
    }

    #[test]
    fn generates_iox2_endpoint_views() {
        let tokens = expand_source(
            r#"
            bridge: ffi,
            name: Probe,
            cxx_type: ProbeCallback,
            factory: make_probe_callback,
            subscribers: {
                input: Iox2OptionalInput<u64> { channel: "in", capacity: 4, keep_across_runs: false },
                required: Iox2RequiredInput<u64> { channel: "required", capacity: 4, keep_across_runs: false },
                span: Iox2SpanInput<u64> { channel: "span", capacity: 4, keep_across_runs: false },
                required_span: Iox2RequiredSpanInput<u64> { channel: "required_span", capacity: 4, min_count: 2, keep_across_runs: false },
                events: Iox2Event { channel: "events", capacity: 4 },
                repeated: Iox2RepeatedInput<u64> { capacity: 4 },
            },
            publishers: {
                output: Iox2Output<u64> { channel: "out" },
                span_output: Iox2OutputSpan<u64> { channel: "span_out", capacity: 4 },
                notify: Iox2NotifyOutput { channel: "notify" },
                results: Iox2RepeatedOutput<u64> { capacity: 2 },
            },
            "#,
        )
        .unwrap()
        .to_string();
        for expected in [
            "pub fn input_has_value",
            "pub fn input_pop",
            "pub fn input_clear",
            "pub unsafe fn required",
            "pub fn required_header",
            "pub fn span_has_value",
            "pub unsafe fn span_value",
            "pub fn span_pop",
            "pub fn span_header",
            "pub fn required_span_has_value",
            "pub fn required_span_len",
            "pub unsafe fn required_span_value",
            "pub fn required_span_pop",
            "pub fn required_span_header",
            "pub fn events_count",
            "pub fn events_len",
            "pub fn events_event_id",
            "pub fn events_record_count",
            "pub fn repeated_count",
            "pub fn repeated_has_value",
            "pub fn results_count",
            "pub unsafe fn results_value",
            "pub fn results_send",
            "pub fn span_output_span",
            "Iox2OptionalInput",
            "Iox2RequiredInput",
            "Iox2SpanInput",
            "Iox2RequiredSpanInput",
            "Iox2Event",
            "Iox2RepeatedInput",
            "Iox2Output",
            "Iox2OutputSpan",
            "Iox2NotifyOutput",
        ] {
            assert!(
                tokens.contains(expected),
                "missing `{expected}` in generated tokens:\n{tokens}"
            );
        }
    }

    #[test]
    fn run_errors_map_to_panics() {
        let tokens = expand_source(
            r#"
            bridge: ffi,
            name: Probe,
            cxx_type: ProbeCallback,
            factory: make_probe_callback,
            subscribers: {
                integer: RequiredInput<u64> { channel: "integer" },
            },
            publishers: {},
            "#,
        )
        .unwrap()
        .to_string();
        assert!(tokens.contains("panic !"), "{tokens}");
        assert!(tokens.contains("stringify ! (Probe)"), "{tokens}");
    }

    #[test]
    fn rejects_unsupported_endpoints() {
        for source in [
            r#"
            bridge: ffi, name: Probe, cxx_type: T, factory: make,
            subscribers: {},
            publishers: { value: OutputSpan<u64> { channel: "out" } },
            "#,
            r#"
            bridge: ffi, name: Probe, cxx_type: T, factory: make,
            subscribers: { value: RequiredInput<u64, Forwardable> { channel: "in" } },
            publishers: {},
            "#,
            r#"
            bridge: ffi, name: Probe, cxx_type: T, factory: make,
            subscribers: { value: RequiredInput<u64, Forwardable> { channel: "in" } },
            publishers: {},
            "#,
        ] {
            assert!(expand_source(source).is_err(), "{source}");
        }
    }
}
