//! `callback_graph::CallbackDefinition` implementation generation.

use quote::quote;
use syn::visit_mut::VisitMut;

use crate::endpoint::{Endpoint, EndpointKind, ForwardedFamily};
use crate::forwarding::{Borrowed, canonical_type, forwarded_family};

pub fn generate_registration(
    self_ty: &proc_macro2::TokenStream,
    declaration: &syn::Ident,
    endpoints: &[Endpoint],
    schedule_method: Option<proc_macro2::TokenStream>,
) -> proc_macro2::TokenStream {
    for endpoint in endpoints {
        let mut endpoint_borrowed = Borrowed(false);
        endpoint_borrowed.visit_type_mut(&mut endpoint.payload.clone());
        if endpoint_borrowed.0
            && endpoint.forwarded.is_none()
            && forwarded_family(&endpoint.payload).is_none()
        {
            return quote!();
        }
    }
    let mut channel_lists = Vec::new();
    let mut keys = Vec::new();
    let mut bindings = Vec::new();
    let mut schema = Vec::new();
    let mut captures = Vec::new();
    let mut rebuilt_keys = Vec::new();
    let mut mappings = Vec::new();
    for (index, endpoint) in endpoints.iter().enumerate() {
        let Endpoint {
            name,
            payload,
            capacity,
            trigger,
            keep,
            forwardable,
            ..
        } = endpoint;
        let direction = if matches!(
            endpoint.kind,
            EndpointKind::Input
                | EndpointKind::Required
                | EndpointKind::RequiredSpan
                | EndpointKind::IoxInput
                | EndpointKind::IoxRequired
                | EndpointKind::IoxSpan
                | EndpointKind::IoxRequiredSpan
                | EndpointKind::IoxEvent
        ) {
            quote!(Input)
        } else {
            quote!(Output)
        };
        let multiplicity = if endpoint.repeated {
            quote!(Repeated)
        } else {
            quote!(Single)
        };
        schema.push(quote!((
            stringify!(#name),
            ::callback_graph::EndpointDirection::#direction,
            ::callback_graph::EndpointMultiplicity::#multiplicity
        )));
        if endpoint.repeated {
            channel_lists.push(quote!(
                __cfw_overrides.resolve_repeated(
                    stringify!(#name),
                    ::callback_graph::EndpointDirection::#direction,
                )?
            ));
        } else {
            let channel = endpoint
                .channel
                .as_ref()
                .map(|c| quote!(#c))
                .unwrap_or_else(|| quote!(stringify!(#name)));
            channel_lists.push(quote!(vec![__cfw_overrides.resolve(
                stringify!(#name),
                ::callback_graph::EndpointDirection::#direction,
                || {
                    let value = #channel;
                    ::callback_graph::ChannelName::new(::core::convert::AsRef::<str>::as_ref(&value))
                }
            )?]));
        }
        let family = endpoint
            .forwarded
            .clone()
            .or_else(|| forwarded_family(payload));
        let channel_ref = if endpoint.repeated {
            quote!(__cfw_channel)
        } else {
            quote!(&__cfw_channels[#index][0])
        };
        let plan_call = |channel: proc_macro2::TokenStream| {
            if let Some(ForwardedFamily { message, sources }) = &family {
                match endpoint.kind {
                    EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan => {
                        quote!(__cfw_plan.bundle_subscriber::<#message,#sources>(#channel, #capacity, ::callback::SubscriberPolicy { trigger: #trigger, keep_across_runs: #keep }))
                    }
                    _ => {
                        quote!(__cfw_plan.bundle_publisher::<#message,#sources>(#channel, #capacity))
                    }
                }
            } else {
                match endpoint.kind {
                    EndpointKind::IoxInput
                    | EndpointKind::IoxRequired
                    | EndpointKind::IoxSpan
                    | EndpointKind::IoxRequiredSpan => {
                        quote!(::callback_iox2::Iox2GraphPlanExt::ipc_subscriber_with_keep::<#payload>(__cfw_plan, #channel, #capacity, #keep))
                    }
                    EndpointKind::IoxOutput | EndpointKind::IoxOutputSpan => {
                        quote!(::callback_iox2::Iox2GraphPlanExt::ipc_publisher::<#payload>(__cfw_plan, #channel, #capacity))
                    }
                    EndpointKind::IoxEvent => {
                        quote!(::callback_iox2::Iox2GraphPlanExt::event(__cfw_plan, #channel, #capacity))
                    }
                    EndpointKind::IoxNotifier => {
                        quote!(::callback_iox2::Iox2GraphPlanExt::notifier(__cfw_plan, #channel))
                    }
                    EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan => {
                        quote!(__cfw_plan.subscriber::<#payload>(#channel, #capacity, ::callback::SubscriberPolicy { trigger: #trigger, keep_across_runs: #keep }))
                    }
                    _ => {
                        quote!(__cfw_plan.publisher::<#payload>(#channel, #capacity))
                    }
                }
            }
        };
        if endpoint.repeated {
            let call = plan_call(quote!(__cfw_channel.as_str()));
            keys.push(quote!({
                let __cfw_field_channels = &__cfw_channels[#index];
                let mut __cfw_keys = ::std::vec::Vec::with_capacity(__cfw_field_channels.len());
                for (__cfw_slot, __cfw_channel) in __cfw_field_channels.iter().enumerate() {
                    let __cfw_slot_name = format!("{}[{}]", stringify!(#name), __cfw_slot);
                    let __cfw_key = #call.map_err(|error| ::callback_graph::BuildError(format!("endpoint '{}': {}", __cfw_slot_name, error)))?;
                    __cfw_plan.annotate_last_endpoint(&__cfw_slot_name, #forwardable);
                    __cfw_keys.push(__cfw_key);
                }
                __cfw_keys
            }));
        } else {
            let call = plan_call(channel_ref.clone());
            keys.push(quote!({
                let key = #call.map_err(|error| ::callback_graph::BuildError(format!("endpoint '{}': {}", stringify!(#name), error)))?;
                __cfw_plan.annotate_last_endpoint(stringify!(#name), #forwardable);
                key
            }));
        }
        let binding = if endpoint.repeated {
            if matches!(
                endpoint.kind,
                EndpointKind::IoxInput | EndpointKind::IoxOutput
            ) {
                quote!({
                    let mut __cfw_bindings_for_endpoint = ::std::vec::Vec::with_capacity(__cfw_channels[#index].len());
                    for __cfw_channel in &__cfw_channels[#index] {
                        __cfw_bindings_for_endpoint.push(
                            ::callback_iox2::Iox2GraphBindingsExt::ipc::<#payload>(__cfw_bindings, __cfw_channel)?
                        );
                    }
                    __cfw_bindings_for_endpoint
                })
            } else {
                quote!({
                    let mut __cfw_bindings_for_endpoint = ::std::vec::Vec::with_capacity(__cfw_channels[#index].len());
                    for __cfw_channel in &__cfw_channels[#index] {
                        __cfw_bindings_for_endpoint.push(__cfw_bindings.native::<#payload>(__cfw_channel)?);
                    }
                    __cfw_bindings_for_endpoint
                })
            }
        } else if let Some(ForwardedFamily { message, sources }) = &family {
            match endpoint.kind {
                EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan => {
                    quote!(__cfw_bindings.bundle::<#message,#sources>(#channel_ref)?)
                }
                EndpointKind::IoxInput
                | EndpointKind::IoxRequired
                | EndpointKind::IoxSpan
                | EndpointKind::IoxRequiredSpan
                | EndpointKind::IoxOutput
                | EndpointKind::IoxOutputSpan
                | EndpointKind::IoxEvent
                | EndpointKind::IoxNotifier => return quote!(),
                _ => quote!(__cfw_bindings.bundle::<#message,#sources>(#channel_ref)?),
            }
        } else {
            match endpoint.kind {
                EndpointKind::IoxInput
                | EndpointKind::IoxRequired
                | EndpointKind::IoxSpan
                | EndpointKind::IoxRequiredSpan => {
                    quote!(::callback_iox2::Iox2GraphBindingsExt::ipc::<#payload>(__cfw_bindings, #channel_ref)?)
                }
                EndpointKind::IoxOutput | EndpointKind::IoxOutputSpan => {
                    quote!(::callback_iox2::Iox2GraphBindingsExt::ipc::<#payload>(__cfw_bindings, #channel_ref)?)
                }
                EndpointKind::IoxEvent => {
                    quote!(::callback_iox2::Iox2GraphBindingsExt::events(__cfw_bindings, #channel_ref)?)
                }
                EndpointKind::IoxNotifier => {
                    quote!(::callback_iox2::Iox2GraphBindingsExt::events(__cfw_bindings, #channel_ref)?)
                }
                EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan => {
                    quote!(__cfw_bindings.native::<#payload>(#channel_ref)?)
                }
                _ => quote!(__cfw_bindings.native::<#payload>(#channel_ref)?),
            }
        };
        bindings.push(binding);
        if let Some(ForwardedFamily { message, sources }) = &family {
            let retype = if matches!(
                endpoint.kind,
                EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan
            ) {
                quote!(subscriber_key)
            } else {
                quote!(publisher_key)
            };
            rebuilt_keys.push(
                quote!(::callback_graph::bundle::#retype::<#message,#sources>(__cfw_declaration.#name)),
            );
        } else {
            rebuilt_keys.push(quote!(__cfw_declaration.#name));
        }
        if let Some(ForwardedFamily { message, sources }) = &family {
            captures.push(quote!(::callback_graph::bundle::CaptureProbe::<#message,#sources>::default().register(__cfw_plan, #channel_ref)?;));
        } else {
            let capture_kind = match endpoint.kind {
                EndpointKind::IoxEvent | EndpointKind::IoxNotifier => None,
                EndpointKind::IoxInput
                | EndpointKind::IoxRequired
                | EndpointKind::IoxSpan
                | EndpointKind::IoxRequiredSpan
                | EndpointKind::IoxOutput
                | EndpointKind::IoxOutputSpan => Some(true),
                _ => Some(false),
            };
            if let Some(iox2) = capture_kind {
                if endpoint.repeated {
                    let capture = if iox2 {
                        quote!(
                            ::callback_iox2::CaptureProbe::<#payload>::default().register_iox2(__cfw_plan, __cfw_channel.as_str())?;
                            ::callback_iox2::DecodeProbe::<#payload>::default().register_iox2(__cfw_plan, __cfw_channel.as_str())?;
                        )
                    } else {
                        quote!(
                            ::callback_graph::capture::CaptureProbe::<#payload>::default().register_native(__cfw_plan, __cfw_channel.as_str())?;
                            ::callback_graph::replay::DecodeProbe::<#payload>::default().register_native(__cfw_plan, __cfw_channel.as_str())?;
                        )
                    };
                    captures.push(quote!(
                        for __cfw_channel in &__cfw_channels[#index] {
                            #capture
                        }
                    ));
                } else if iox2 {
                    captures.push(quote!(::callback_iox2::CaptureProbe::<#payload>::default().register_iox2(__cfw_plan, #channel_ref)?;));
                    captures.push(quote!(::callback_iox2::DecodeProbe::<#payload>::default().register_iox2(__cfw_plan, #channel_ref)?;));
                } else {
                    captures.push(quote!(::callback_graph::capture::CaptureProbe::<#payload>::default().register_native(__cfw_plan, #channel_ref)?;));
                    captures.push(quote!(::callback_graph::replay::DecodeProbe::<#payload>::default().register_native(__cfw_plan, #channel_ref)?;));
                }
            }
        }
        if let Some(ForwardedFamily { sources, .. }) = &family
            && !matches!(
                endpoint.kind,
                EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan
            )
        {
            let fields = endpoint.forwards.iter().map(|(field, input)| {
                let (input_index, input_endpoint) = endpoints
                    .iter()
                    .enumerate()
                    .find(|(_, p)| p.name == *input)
                    .unwrap();
                let ty = canonical_type(&input_endpoint.payload);
                quote!((
                    stringify!(#field),
                    stringify!(#input),
                    __cfw_channels[#input_index][0].as_str(),
                    ::std::any::TypeId::of::<#ty>()
                ))
            });
            mappings.push(quote!(
                __cfw_plan.map_forwarding::<#sources>(
                    stringify!(#name),
                    &__cfw_channels[#index][0],
                    &[#(#fields),*]
                )?;
            ));
        }
    }
    let iox2_imports = if endpoints.iter().any(|endpoint| {
        matches!(
            endpoint.kind,
            EndpointKind::IoxInput
                | EndpointKind::IoxRequired
                | EndpointKind::IoxSpan
                | EndpointKind::IoxRequiredSpan
                | EndpointKind::IoxOutput
                | EndpointKind::IoxOutputSpan
                | EndpointKind::IoxEvent
                | EndpointKind::IoxNotifier
        )
    }) {
        quote! {
            use ::callback_iox2::capture::MaybeCapture as _;
            use ::callback_iox2::MaybeDecode as _;
        }
    } else {
        quote!()
    };
    quote! {
        impl ::callback_graph::CallbackDefinition for #self_ty {
            #schedule_method
            fn register(self: Box<Self>, __cfw_plan: &mut ::callback_graph::GraphPlan, __cfw_overrides: &::callback_graph::ChannelOverrides) -> Result<::callback_graph::CallbackBinding, ::callback_graph::BuildError> {
                __cfw_overrides.validate(&[#(#schema),*])?;
                let __cfw_channels: ::std::vec::Vec<::std::vec::Vec<::callback_graph::ChannelName>> = vec![#(#channel_lists),*];
                let __cfw_declaration = #declaration::from_keys(#(#keys),*);
                use ::callback_graph::capture::MaybeCapture as _;
                use ::callback_graph::replay::MaybeDecode as _;
                use ::callback_graph::bundle::MaybeCapture as _;
                #iox2_imports
                #(#captures)*
                #(#mappings)*
                Ok(Box::new(move |__cfw_bindings| {
                    let declaration = #declaration::from_keys(#(#rebuilt_keys),*);
                    Ok(Box::new((*self).bind(declaration, #(#bindings),*)?))
                }))
            }
        }
    }
}
