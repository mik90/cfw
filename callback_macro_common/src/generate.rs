//! Typed declarations, endpoint collections, and method invocation adapters.
use crate::endpoint::{CallbackSpec, Endpoint, EndpointKind};
use crate::registration::generate_registration;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

pub fn callback(callback: &CallbackSpec, schedule_method: TokenStream) -> TokenStream {
    let item = callback
        .item
        .as_ref()
        .expect("callback always has an impl item");
    let declaration_name = format_ident!("{}Declaration", callback.name);
    let inputs_name = format_ident!("{}Inputs", callback.name);
    let outputs_name = format_ident!("{}Outputs", callback.name);
    let declaration = declaration(callback, &declaration_name);
    let registration = generate_registration(
        &callback.self_ty,
        &declaration_name,
        &callback.endpoints,
        Some(schedule_method),
    );
    let inputs = collection(&callback.endpoints, &inputs_name, true);
    let outputs = collection(&callback.endpoints, &outputs_name, false);
    let invocation = invocation(callback);
    let binding = binding(
        callback,
        &declaration_name,
        &inputs_name,
        &outputs_name,
        &invocation,
    );
    quote! { #item #declaration #registration #inputs #outputs #binding }
}

pub fn bazel_api(
    callback: &CallbackSpec,
    api: &syn::Path,
    payloads_module: &syn::Ident,
    payloads: &[(syn::Ident, syn::Path)],
) -> TokenStream {
    let input_fields = callback
        .endpoints
        .iter()
        .filter(|endpoint| endpoint.is_input())
        .map(|endpoint| {
            let name = &endpoint.name;
            let ty = endpoint.user_arg_type(true);
            quote!(pub #name: #ty)
        });
    let output_fields = callback
        .endpoints
        .iter()
        .filter(|endpoint| !endpoint.is_input())
        .map(|endpoint| {
            let name = &endpoint.name;
            let ty = endpoint.user_arg_type(false);
            quote!(pub #name: #ty)
        });
    let payload_aliases = payloads.iter().map(|(field, path)| {
        let crate_ident = path
            .segments
            .first()
            .expect("payload path must start with a crate")
            .ident
            .clone();
        quote!(pub use #crate_ident as #field;)
    });
    let impl_body = bazel_impl(callback, api);
    let use_module = if payloads.is_empty() {
        quote!()
    } else {
        quote!(use #api::#payloads_module as #payloads_module;)
    };
    quote! {
        #[doc(hidden)]
        pub mod #payloads_module {
            #(#payload_aliases)*
        }

        pub struct Inputs<'input, 'graph_storage> {
            #(#input_fields,)*
            #[doc(hidden)]
            pub __lifetime: ::core::marker::PhantomData<(&'input (), &'graph_storage ())>,
        }

        pub struct Outputs<'output, 'graph_storage> {
            #(#output_fields,)*
            #[doc(hidden)]
            pub __lifetime: ::core::marker::PhantomData<(&'output (), &'graph_storage ())>,
        }

        pub trait Run: ::core::default::Default + 'static {
            fn run<'graph_storage>(
                &mut self,
                inputs: Inputs<'_, 'graph_storage>,
                outputs: Outputs<'_, 'graph_storage>,
                context: &::callback::Context,
            );
        }

        #[macro_export]
        macro_rules! impl_callback {
            ($ty:ty) => {
                #use_module
                #impl_body
            };
        }
    }
}

fn bazel_impl(callback: &CallbackSpec, api: &syn::Path) -> TokenStream {
    let declaration_name = format_ident!("{}Declaration", callback.name);
    let inputs_name = format_ident!("{}Inputs", callback.name);
    let outputs_name = format_ident!("{}Outputs", callback.name);
    let declaration = declaration(callback, &declaration_name);
    let registration = generate_registration(
        &callback.self_ty,
        &declaration_name,
        &callback.endpoints,
        None,
    );
    let inputs = collection(&callback.endpoints, &inputs_name, true);
    let outputs = collection(&callback.endpoints, &outputs_name, false);
    let invocation = bazel_invocation(callback, api);
    let binding = binding(
        callback,
        &declaration_name,
        &inputs_name,
        &outputs_name,
        &invocation,
    );
    quote! { #declaration #registration #inputs #outputs #binding }
}

fn bazel_invocation(callback: &CallbackSpec, api: &syn::Path) -> TokenStream {
    let input_fields = callback
        .endpoints
        .iter()
        .filter(|endpoint| endpoint.is_input())
        .map(|endpoint| {
            let name = &endpoint.name;
            let argument = endpoint.argument();
            quote!(#name: #argument)
        });
    let output_fields = callback
        .endpoints
        .iter()
        .filter(|endpoint| !endpoint.is_input())
        .map(|endpoint| {
            let name = &endpoint.name;
            let argument = endpoint.argument();
            quote!(#name: #argument)
        });
    let self_ty = &callback.self_ty;
    quote! {
        let __cfw_user_inputs = #api::Inputs {
            #(#input_fields,)*
            __lifetime: ::core::marker::PhantomData,
        };
        let __cfw_user_outputs = #api::Outputs {
            #(#output_fields,)*
            __lifetime: ::core::marker::PhantomData,
        };
        <#self_ty as #api::Run>::run(
            &mut __cfw_user,
            __cfw_user_inputs,
            __cfw_user_outputs,
            __cfw_context,
        );
        ::core::result::Result::Ok(())
    }
}

pub fn arity(count: usize) -> TokenStream {
    if count > 7 {
        quote!(#[expect(clippy::too_many_arguments, reason = "one typed argument per declared endpoint")])
    } else {
        quote!()
    }
}

pub fn declaration(callback: &CallbackSpec, declaration: &syn::Ident) -> TokenStream {
    let self_ty = &callback.self_ty;
    let fields: Vec<_> = callback
        .endpoints
        .iter()
        .map(|p| {
            let name = &p.name;
            let key = p.key_type();
            quote!(#name: #key)
        })
        .collect();
    let accessors = callback.endpoints.iter().map(|p| {
        let name = &p.name;
        let accessor = format_ident!("{}_key", name);
        let key = p.key_type();
        quote!(#[cfg(test)] pub(crate) fn #accessor(&self) -> &#key { &self.#name })
    });
    let names = callback.endpoints.iter().map(|p| &p.name);
    let params = callback.endpoints.iter().map(|p| {
        let name = &p.name;
        let plan = p.plan_type();
        quote!(#name: #plan)
    });
    let validation = callback.endpoints.iter().filter_map(|p| {
        if matches!(p.kind, EndpointKind::IoxEvent | EndpointKind::IoxNotifier) {
            return None;
        }
        let channel = p.channel.as_ref()?;
        let name = &p.name;
        Some(quote! {
            {
                let expected_value = #channel;
                let expected: &str = ::core::convert::AsRef::<str>::as_ref(&expected_value);
                if #name.name() != expected {
                    return Err(::callback::DeclarationError { field: stringify!(#name), expected: expected.into(), actual: #name.name().into() });
                }
            }
        })
    });
    let endpoints = callback.endpoints.iter().map(Endpoint::declare);
    let arity = arity(callback.endpoints.len());
    let has_events = callback
        .endpoints
        .iter()
        .any(|p| matches!(p.kind, EndpointKind::IoxEvent | EndpointKind::IoxNotifier));
    // Event endpoints are declared through `GraphPlan`, which owns the mirror
    // channel, so the test-only direct declaration helper is not generated.
    let declare_helper = if has_events {
        quote!()
    } else {
        quote! {
            impl #self_ty {
                #[cfg(test)]
                #[allow(dead_code)]
                #arity
                pub(crate) fn declare<'graph_storage>(#(#params),*) -> Result<#declaration<'graph_storage>, ::callback::DeclarationError> {
                    #(#validation)*
                    Ok(#declaration { #(#endpoints,)* __cfw_lifetime: ::core::marker::PhantomData })
                }
            }
        }
    };
    quote! {
        pub(crate) struct #declaration<'graph_storage> {
            #(#fields,)*
            __cfw_lifetime: ::core::marker::PhantomData<&'graph_storage ()>,
        }
        #[allow(dead_code)]
        impl<'graph_storage> #declaration<'graph_storage> {
            #(#accessors)*
            #arity
            pub(crate) fn from_keys(#(#fields),*) -> Self {
                Self { #(#names,)* __cfw_lifetime: ::core::marker::PhantomData }
            }
        }
        #declare_helper
    }
}

pub fn collection(endpoints: &[Endpoint], name: &syn::Ident, input: bool) -> TokenStream {
    let endpoints: Vec<_> = endpoints.iter().filter(|p| p.is_input() == input).collect();
    let fields = endpoints.iter().map(|p| {
        let name = &p.name;
        let endpoint = p.endpoint_type();
        quote!(#name: #endpoint)
    });
    let names: Vec<_> = endpoints.iter().map(|p| &p.name).collect();
    let repeats: Vec<_> = endpoints.iter().map(|p| p.repeated).collect();
    let (set, visitor, visitor_mut) = if input {
        (
            quote!(Inputs),
            quote!(InputVisitor),
            quote!(InputVisitorMut),
        )
    } else {
        (
            quote!(Outputs),
            quote!(OutputVisitor),
            quote!(OutputVisitorMut),
        )
    };
    let visits = names.iter().zip(&repeats).map(|(name, repeated)| {
        if *repeated {
            quote!(for __cfw_endpoint in &self.#name { visitor.visit(__cfw_endpoint); })
        } else {
            quote!(visitor.visit(&self.#name);)
        }
    });
    let visits_mut = names.iter().zip(&repeats).map(|(name, repeated)| {
        if *repeated {
            quote!(for __cfw_endpoint in &mut self.#name { visitor.visit(__cfw_endpoint); })
        } else {
            quote!(visitor.visit(&mut self.#name);)
        }
    });
    quote! {
        pub(crate) struct #name<'graph_storage> {
            #(#fields,)*
            __cfw_lifetime: ::core::marker::PhantomData<&'graph_storage ()>,
        }
        impl ::callback::#set for #name<'_> {
            fn visit(&self, visitor: &mut impl ::callback::#visitor) {
                #(#visits)*
            }
            fn visit_mut(&mut self, visitor: &mut impl ::callback::#visitor_mut) {
                #(#visits_mut)*
            }
        }
    }
}

pub fn binding(
    callback: &CallbackSpec,
    declaration: &syn::Ident,
    inputs: &syn::Ident,
    outputs: &syn::Ident,
    invocation: &TokenStream,
) -> TokenStream {
    let self_ty = &callback.self_ty;
    let params = callback.endpoints.iter().map(|p| {
        let name = &p.name;
        let bindings = p.bindings_type();
        quote!(#name: #bindings)
    });
    let input_fields = callback
        .endpoints
        .iter()
        .filter(|p| p.is_input())
        .map(Endpoint::bind);
    let output_fields = callback
        .endpoints
        .iter()
        .filter(|p| !p.is_input())
        .map(Endpoint::bind);
    let arity = arity(callback.endpoints.len() + 2);
    let guards: Vec<_> = callback
        .injections
        .iter()
        .enumerate()
        .map(|(index, injection)| {
            let guard = format_ident!("__cfw_guard_{index}");
            quote! {
                let #guard = <#injection as ::callback::CallbackInjection>::enter(__cfw_context);
            }
        })
        .collect();
    let drops: Vec<_> = (0..callback.injections.len())
        .rev()
        .map(|index| {
            let guard = format_ident!("__cfw_guard_{index}");
            quote!(::core::mem::drop(#guard);)
        })
        .collect();
    quote! {
        impl #self_ty {
            #arity
            pub(crate) fn bind<'graph_storage>(self, __cfw_declaration: #declaration<'graph_storage>, #(#params),*) -> Result<impl ::callback::Callback + 'graph_storage + use<'graph_storage>, ::callback::EndpointError> {
                let __cfw_inputs = #inputs { #(#input_fields,)* __cfw_lifetime: ::core::marker::PhantomData };
                let __cfw_outputs = #outputs { #(#output_fields,)* __cfw_lifetime: ::core::marker::PhantomData };
                #[allow(unused_mut)]
                let mut __cfw_user = self;
                Ok(::callback::CallbackNode::new(__cfw_inputs, __cfw_outputs,
                    move |__cfw_inputs: &#inputs<'graph_storage>, __cfw_outputs: &mut #outputs<'graph_storage>, __cfw_context: &::callback::Context| {
                        #(#guards)*
                        let __cfw_result = { #invocation };
                        #(#drops)*
                        __cfw_result
                    }
                ))
            }
        }
    }
}

pub fn invocation(callback: &CallbackSpec) -> TokenStream {
    let arguments = callback.arguments.iter().map(|arg| match arg {
        Some(index) => callback.endpoints[*index].argument(),
        None => quote!(__cfw_context),
    });
    quote! { __cfw_user.run(#(#arguments),*); Ok(()) }
}

impl Endpoint {
    pub fn is_input(&self) -> bool {
        matches!(
            self.kind,
            EndpointKind::Input
                | EndpointKind::Required
                | EndpointKind::RequiredSpan
                | EndpointKind::IoxInput
                | EndpointKind::IoxRequired
                | EndpointKind::IoxSpan
                | EndpointKind::IoxRequiredSpan
                | EndpointKind::IoxEvent
        )
    }
    pub fn key_type(&self) -> TokenStream {
        let payload = &self.payload;
        let key = match self.kind {
            EndpointKind::IoxInput
            | EndpointKind::IoxRequired
            | EndpointKind::IoxSpan
            | EndpointKind::IoxRequiredSpan => {
                quote!(::callback_iox2::Iox2SubscriberKey<#payload>)
            }
            EndpointKind::IoxOutput | EndpointKind::IoxOutputSpan => {
                quote!(::callback_iox2::Iox2PublisherKey<#payload>)
            }
            EndpointKind::IoxEvent => quote!(::callback_iox2::Iox2EventKey),
            EndpointKind::IoxNotifier => quote!(::callback_iox2::Iox2NotifierKey),
            EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan => {
                quote!(::callback::SubscriberKey<#payload>)
            }
            _ => quote!(::callback::PublisherKey<#payload>),
        };
        if self.repeated {
            quote!(::std::vec::Vec<#key>)
        } else {
            key
        }
    }
    pub fn plan_type(&self) -> TokenStream {
        let payload = &self.payload;
        if self.repeated {
            return match self.kind {
                EndpointKind::IoxInput | EndpointKind::IoxOutput => {
                    quote!(&mut [::callback_iox2::Iox2ChannelPlan<#payload>])
                }
                _ => quote!(&mut [::callback::ChannelPlan<#payload>]),
            };
        }
        match self.kind {
            EndpointKind::IoxInput
            | EndpointKind::IoxRequired
            | EndpointKind::IoxSpan
            | EndpointKind::IoxRequiredSpan
            | EndpointKind::IoxOutput
            | EndpointKind::IoxOutputSpan => {
                quote!(&mut ::callback_iox2::Iox2ChannelPlan<#payload>)
            }
            // Event endpoints are declared through the graph plan, so the
            // test-only `declare` helper cannot build them directly.
            EndpointKind::IoxEvent | EndpointKind::IoxNotifier => quote!(&mut ()),
            _ => quote!(&mut ::callback::ChannelPlan<#payload>),
        }
    }
    pub fn bindings_type(&self) -> TokenStream {
        let payload = &self.payload;
        if self.repeated {
            return match self.kind {
                EndpointKind::IoxInput | EndpointKind::IoxOutput => quote!(
                    ::std::vec::Vec<&::callback_iox2::Iox2Bindings<#payload>>
                ),
                _ => quote!(
                    ::std::vec::Vec<&::callback::ChannelBindings<'graph_storage, #payload>>
                ),
            };
        }
        match self.kind {
            EndpointKind::IoxInput
            | EndpointKind::IoxRequired
            | EndpointKind::IoxSpan
            | EndpointKind::IoxRequiredSpan
            | EndpointKind::IoxOutput
            | EndpointKind::IoxOutputSpan => {
                quote!(&::callback_iox2::Iox2Bindings<#payload>)
            }
            EndpointKind::IoxEvent | EndpointKind::IoxNotifier => {
                quote!(::callback_iox2::Iox2EventBindings<'_, 'graph_storage>)
            }
            _ => quote!(&::callback::ChannelBindings<'graph_storage, #payload>),
        }
    }
    pub fn endpoint_type(&self) -> TokenStream {
        let payload = &self.payload;
        let endpoint = match self.kind {
            EndpointKind::Input if self.single_message => {
                quote!(::callback::Optional<::callback::Subscriber<'graph_storage, #payload>>)
            }
            EndpointKind::Input => quote!(::callback::Subscriber<'graph_storage, #payload>),
            EndpointKind::Required => {
                quote!(::callback::Required<::callback::Subscriber<'graph_storage, #payload>>)
            }
            EndpointKind::RequiredSpan => {
                quote!(::callback::RequiredSpanEndpoint<::callback::Subscriber<'graph_storage, #payload>>)
            }
            EndpointKind::IoxInput if self.single_message => {
                quote!(::callback_iox2::Iox2Optional<#payload>)
            }
            EndpointKind::IoxInput | EndpointKind::IoxSpan => {
                quote!(::callback_iox2::Iox2Subscriber<#payload>)
            }
            EndpointKind::IoxRequired => {
                quote!(::callback_iox2::Iox2Required<#payload>)
            }
            EndpointKind::IoxRequiredSpan => {
                quote!(::callback_iox2::Iox2RequiredSpan<#payload>)
            }
            EndpointKind::IoxOutput | EndpointKind::IoxOutputSpan => {
                quote!(::callback_iox2::Iox2Publisher<#payload>)
            }
            EndpointKind::IoxEvent => {
                quote!(::callback_iox2::Iox2EventSubscriber<'graph_storage>)
            }
            EndpointKind::IoxNotifier => quote!(::callback_iox2::Iox2Notifier),
            _ => quote!(::callback::Publisher<'graph_storage, #payload>),
        };
        if self.repeated {
            quote!(::std::vec::Vec<#endpoint>)
        } else {
            endpoint
        }
    }
    pub fn user_arg_type(&self, input: bool) -> TokenStream {
        let payload = &self.payload;
        let lifetime = if input {
            quote!('input)
        } else {
            quote!('output)
        };
        if self.repeated {
            return match self.kind {
                EndpointKind::Input => {
                    quote!(::callback::RepeatedInput<#lifetime, 'graph_storage, #payload>)
                }
                EndpointKind::Required => {
                    quote!(::callback::RepeatedRequiredInput<#lifetime, 'graph_storage, #payload>)
                }
                EndpointKind::Output | EndpointKind::Uninit => {
                    quote!(::callback::RepeatedOutput<#lifetime, 'graph_storage, #payload>)
                }
                EndpointKind::OutputDefault => {
                    quote!(::callback::RepeatedOutputDefault<#lifetime, 'graph_storage, #payload>)
                }
                EndpointKind::IoxInput => {
                    quote!(::callback_iox2::Iox2RepeatedInput<#lifetime, #payload>)
                }
                EndpointKind::IoxOutput => {
                    quote!(::callback_iox2::Iox2RepeatedOutput<#lifetime, #payload>)
                }
                _ => quote!(()),
            };
        }
        match self.kind {
            EndpointKind::Input if self.forwardable => {
                quote!(::callback::Input<#lifetime, 'graph_storage, #payload, ::callback::Forwardable>)
            }
            EndpointKind::Input => {
                quote!(::callback::Input<#lifetime, 'graph_storage, #payload>)
            }
            EndpointKind::Required if self.forwardable => {
                quote!(::callback::RequiredInput<#lifetime, 'graph_storage, #payload, ::callback::Forwardable>)
            }
            EndpointKind::Required => {
                quote!(::callback::RequiredInput<#lifetime, 'graph_storage, #payload>)
            }
            EndpointKind::RequiredSpan if self.forwardable => {
                quote!(::callback::RequiredSpan<#lifetime, 'graph_storage, #payload, ::callback::Forwardable>)
            }
            EndpointKind::RequiredSpan => {
                quote!(::callback::RequiredSpan<#lifetime, 'graph_storage, #payload>)
            }
            EndpointKind::Output | EndpointKind::Uninit => {
                quote!(::callback::Output<#lifetime, 'graph_storage, #payload>)
            }
            EndpointKind::OutputDefault => {
                quote!(::callback::OutputDefault<#lifetime, 'graph_storage, #payload>)
            }
            EndpointKind::OutputSpan => {
                quote!(::callback::OutputSpan<#lifetime, 'graph_storage, #payload>)
            }
            EndpointKind::IoxInput => {
                quote!(::callback_iox2::Iox2OptionalInput<#lifetime, #payload>)
            }
            EndpointKind::IoxRequired => {
                quote!(::callback_iox2::Iox2RequiredInput<#lifetime, #payload>)
            }
            EndpointKind::IoxSpan => {
                quote!(::callback_iox2::Iox2SpanInput<#lifetime, #payload>)
            }
            EndpointKind::IoxRequiredSpan => {
                quote!(::callback_iox2::Iox2RequiredSpanInput<#lifetime, #payload>)
            }
            EndpointKind::IoxOutput => {
                quote!(::callback_iox2::Iox2Output<#lifetime, #payload>)
            }
            EndpointKind::IoxOutputSpan => {
                quote!(::callback_iox2::Iox2OutputSpan<#lifetime, #payload>)
            }
            EndpointKind::IoxEvent => {
                quote!(::callback_iox2::Iox2Event<#lifetime, 'graph_storage>)
            }
            EndpointKind::IoxNotifier => {
                quote!(::callback_iox2::Iox2NotifyOutput<#lifetime>)
            }
        }
    }
    pub fn declare(&self) -> TokenStream {
        let Self {
            name,
            capacity,
            trigger,
            keep,
            ..
        } = self;
        if self.repeated {
            let expression = match self.kind {
                EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan => {
                    quote!(__cfw_plan.subscriber_with_policy(#capacity, ::callback::SubscriberPolicy { trigger: #trigger, keep_across_runs: #keep }))
                }
                EndpointKind::Output | EndpointKind::OutputDefault => {
                    quote!(__cfw_plan.publisher(#capacity))
                }
                EndpointKind::IoxInput => {
                    quote!(__cfw_plan.subscriber_with_keep(#capacity, #keep))
                }
                EndpointKind::IoxOutput => quote!(__cfw_plan.publisher(#capacity)),
                _ => quote!(unimplemented!("unsupported repeated endpoint")),
            };
            return quote!(#name: {
                let mut __cfw_keys = ::std::vec::Vec::with_capacity(#name.len());
                for __cfw_plan in #name.iter_mut() {
                    __cfw_keys.push(#expression);
                }
                __cfw_keys
            });
        }
        let expression = match self.kind {
            EndpointKind::IoxEvent | EndpointKind::IoxNotifier => {
                quote!(unimplemented!(
                    "event endpoints are declared through GraphPlan"
                ))
            }
            EndpointKind::IoxInput
            | EndpointKind::IoxRequired
            | EndpointKind::IoxSpan
            | EndpointKind::IoxRequiredSpan => {
                quote!(#name.subscriber_with_keep(#capacity, #keep))
            }
            EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan => {
                quote!(#name.subscriber_with_policy(#capacity, ::callback::SubscriberPolicy { trigger: #trigger, keep_across_runs: #keep }))
            }
            _ => quote!(#name.publisher(#capacity)),
        };
        quote!(#name: #expression)
    }
    pub fn bind(&self) -> TokenStream {
        let name = &self.name;
        if self.repeated {
            let take = if self.is_input() {
                quote!(take_subscriber)
            } else {
                quote!(take_publisher)
            };
            let endpoint = quote!(__cfw_binding.#take(__cfw_key)?);
            let endpoint = if matches!(self.kind, EndpointKind::Required) {
                quote!(::callback::Required(#endpoint))
            } else {
                endpoint
            };
            return quote!(#name: {
                let __cfw_keys = &__cfw_declaration.#name;
                assert_eq!(
                    __cfw_keys.len(),
                    #name.len(),
                    "repeated endpoint binding count mismatch"
                );
                let mut __cfw_endpoints = ::std::vec::Vec::with_capacity(__cfw_keys.len());
                for (__cfw_key, __cfw_binding) in __cfw_keys.iter().zip(#name.iter()) {
                    __cfw_endpoints.push(#endpoint);
                }
                __cfw_endpoints
            });
        }
        let take = match self.kind {
            EndpointKind::IoxEvent => quote!(take_event),
            EndpointKind::IoxNotifier => quote!(take_notifier),
            _ if self.is_input() => quote!(take_subscriber),
            _ => quote!(take_publisher),
        };
        let endpoint = quote!(#name.#take(&__cfw_declaration.#name)?);
        if matches!(self.kind, EndpointKind::Required) {
            quote!(#name: ::callback::Required(#endpoint))
        } else if matches!(self.kind, EndpointKind::Input) && self.single_message {
            quote!(#name: ::callback::Optional(#endpoint))
        } else if matches!(self.kind, EndpointKind::IoxRequired) {
            quote!(#name: ::callback_iox2::Iox2Required(#endpoint))
        } else if matches!(self.kind, EndpointKind::IoxInput) && self.single_message {
            quote!(#name: ::callback_iox2::Iox2Optional(#endpoint))
        } else if matches!(self.kind, EndpointKind::RequiredSpan) {
            let min_count = self
                .min_count
                .as_ref()
                .expect("RequiredSpan requires min_count");
            quote!(#name: ::callback::RequiredSpanEndpoint::new(#endpoint, #min_count))
        } else if matches!(self.kind, EndpointKind::IoxRequiredSpan) {
            let min_count = self
                .min_count
                .as_ref()
                .expect("Iox2RequiredSpanInput requires min_count");
            quote!(#name: ::callback_iox2::Iox2RequiredSpan::new(#endpoint, #min_count))
        } else {
            quote!(#name: #endpoint)
        }
    }
    pub fn argument(&self) -> TokenStream {
        let name = &self.name;
        if self.repeated {
            return match self.kind {
                EndpointKind::Input => quote!(::callback::RepeatedInput::new(&__cfw_inputs.#name)),
                EndpointKind::Required => {
                    quote!(::callback::RepeatedRequiredInput::new(&__cfw_inputs.#name))
                }
                EndpointKind::Output | EndpointKind::Uninit => {
                    quote!(::callback::RepeatedOutput::new(&mut __cfw_outputs.#name))
                }
                EndpointKind::OutputDefault => {
                    quote!(::callback::RepeatedOutputDefault::new(&mut __cfw_outputs.#name))
                }
                EndpointKind::IoxInput => {
                    quote!(::callback_iox2::Iox2RepeatedInput::new(&__cfw_inputs.#name))
                }
                EndpointKind::IoxOutput => {
                    quote!(::callback_iox2::Iox2RepeatedOutput::new(&mut __cfw_outputs.#name))
                }
                _ => quote!(()),
            };
        }
        match self.kind {
            EndpointKind::Input if self.single_message && self.forwardable => {
                quote!(__cfw_inputs.#name.0.input_forwardable())
            }
            EndpointKind::Input if self.single_message => {
                quote!(__cfw_inputs.#name.0.input_readonly())
            }
            EndpointKind::Input if self.forwardable => {
                quote!(__cfw_inputs.#name.input_forwardable())
            }
            EndpointKind::Input => quote!(__cfw_inputs.#name.input_readonly()),
            EndpointKind::Required if self.forwardable => {
                quote!(::callback::RequiredInput::new_forwardable(&__cfw_inputs.#name.0))
            }
            EndpointKind::Required => quote!(::callback::RequiredInput::new(&__cfw_inputs.#name.0)),
            EndpointKind::RequiredSpan if self.forwardable => {
                quote!(::callback::RequiredSpan::new_forwardable(
                    __cfw_inputs.#name.subscriber(),
                    __cfw_inputs.#name.min_count(),
                ))
            }
            EndpointKind::RequiredSpan => {
                quote!(::callback::RequiredSpan::new(
                    __cfw_inputs.#name.subscriber(),
                    __cfw_inputs.#name.min_count(),
                ))
            }
            EndpointKind::Output | EndpointKind::Uninit => {
                quote!(__cfw_outputs.#name.loan_uninit().expect("callback output loan failed"))
            }
            EndpointKind::OutputDefault => {
                quote!(__cfw_outputs.#name.loan(::core::default::Default::default()).expect("callback output loan failed"))
            }
            EndpointKind::OutputSpan | EndpointKind::IoxOutputSpan => {
                quote!(__cfw_outputs.#name.span())
            }
            EndpointKind::IoxInput if self.single_message => {
                quote!(::callback_iox2::Iox2OptionalInput::new(&__cfw_inputs.#name.0))
            }
            EndpointKind::IoxInput => {
                quote!(::callback_iox2::Iox2OptionalInput::new(&__cfw_inputs.#name))
            }
            EndpointKind::IoxRequired => {
                quote!(::callback_iox2::Iox2RequiredInput::new(&__cfw_inputs.#name.0))
            }
            EndpointKind::IoxSpan => {
                quote!(::callback_iox2::Iox2SpanInput::new(&__cfw_inputs.#name))
            }
            EndpointKind::IoxRequiredSpan => {
                quote!(::callback_iox2::Iox2RequiredSpanInput::new(
                    __cfw_inputs.#name.subscriber(),
                    __cfw_inputs.#name.min_count(),
                ))
            }
            EndpointKind::IoxEvent => quote!(::callback_iox2::Iox2Event::new(&__cfw_inputs.#name)),
            EndpointKind::IoxOutput => {
                quote!(::callback_iox2::Iox2Output::new_default(&mut __cfw_outputs.#name).expect("callback output loan failed"))
            }
            EndpointKind::IoxNotifier => {
                quote!(::callback_iox2::Iox2NotifyOutput::new(&mut __cfw_outputs.#name))
            }
        }
    }
}
