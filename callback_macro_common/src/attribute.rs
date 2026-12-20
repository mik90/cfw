//! `#[callback]` attribute-macro expansion.

use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::visit_mut::VisitMut;
use syn::{
    FnArg, GenericArgument, Ident, ItemImpl, Pat, PathArguments, ReturnType, Token, Type,
    parenthesized, parse_quote,
};

use crate::endpoint::{
    CallbackSpec, Endpoint, EndpointKind, default_keep, span_endpoint, validate_endpoint_policies,
    validate_endpoints,
};
use crate::generate;

struct StorageLifetimes;
impl VisitMut for StorageLifetimes {
    fn visit_lifetime_mut(&mut self, lifetime: &mut syn::Lifetime) {
        if lifetime.ident != "static" {
            *lifetime = parse_quote!('graph_storage);
        }
    }
}

#[derive(Default)]
struct EndpointArgs {
    channel: Option<syn::Expr>,
    capacity: Option<syn::Expr>,
    trigger: Option<syn::Expr>,
    keep: Option<syn::Expr>,
    min_count: Option<syn::Expr>,
    forwards: Option<Vec<(Ident, Ident)>>,
}

impl Parse for EndpointArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut args = Self::default();
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            match key.to_string().as_str() {
                "channel" => parse_option(input, &key, &mut args.channel)?,
                "capacity" => parse_option(input, &key, &mut args.capacity)?,
                "trigger" => parse_option(input, &key, &mut args.trigger)?,
                "keep_across_runs" => parse_option(input, &key, &mut args.keep)?,
                "min_count" => parse_option(input, &key, &mut args.min_count)?,
                "forwards" => {
                    if args.forwards.is_some() {
                        return Err(syn::Error::new_spanned(key, "duplicate endpoint option"));
                    }
                    let mappings;
                    parenthesized!(mappings in input);
                    let mut forwards = Vec::new();
                    while !mappings.is_empty() {
                        let field: Ident = mappings.parse()?;
                        mappings.parse::<Token![=]>()?;
                        let source: Ident = mappings.parse()?;
                        forwards.push((field, source));
                        if mappings.peek(Token![,]) {
                            mappings.parse::<Token![,]>()?;
                        } else {
                            break;
                        }
                    }
                    if !mappings.is_empty() {
                        return Err(mappings.error("expected `,`"));
                    }
                    args.forwards = Some(forwards);
                }
                _ => {
                    return Err(syn::Error::new_spanned(
                        key,
                        "expected channel, capacity, trigger, keep_across_runs, min_count, or forwards",
                    ));
                }
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            } else if !input.is_empty() {
                return Err(input.error("expected `,`"));
            }
        }
        Ok(args)
    }
}

fn parse_option(input: ParseStream, key: &Ident, slot: &mut Option<syn::Expr>) -> syn::Result<()> {
    if slot.is_some() {
        return Err(syn::Error::new_spanned(key, "duplicate endpoint option"));
    }
    input.parse::<Token![=]>()?;
    *slot = Some(input.parse()?);
    Ok(())
}

fn int_literal(expr: &syn::Expr) -> Option<usize> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Int(lit),
            ..
        }) => lit.base10_parse().ok(),
        _ => None,
    }
}

#[derive(Default)]
struct CallbackArgs {
    schedule: Option<syn::Expr>,
    execution_duration: Option<syn::Expr>,
    injections: Vec<Type>,
}

impl Parse for CallbackArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut args = Self::default();
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            match key.to_string().as_str() {
                "schedule" => parse_callback_option(input, &key, &mut args.schedule)?,
                "execution_duration" => {
                    parse_callback_option(input, &key, &mut args.execution_duration)?
                }
                "inject" => {
                    input.parse::<Token![=]>()?;
                    args.injections.push(input.parse()?);
                }
                _ => {
                    return Err(syn::Error::new_spanned(
                        key,
                        "expected schedule, execution_duration, or inject",
                    ));
                }
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            } else if !input.is_empty() {
                return Err(input.error("expected `,`"));
            }
        }
        Ok(args)
    }
}

fn parse_callback_option(
    input: ParseStream,
    key: &Ident,
    slot: &mut Option<syn::Expr>,
) -> syn::Result<()> {
    if slot.is_some() {
        return Err(syn::Error::new_spanned(key, "duplicate callback option"));
    }
    input.parse::<Token![=]>()?;
    *slot = Some(input.parse()?);
    Ok(())
}

fn schedule_method(args: &CallbackArgs) -> proc_macro2::TokenStream {
    let schedule = match &args.schedule {
        Some(schedule) => quote!(#schedule),
        None => quote!(::callback_graph::CallbackSchedule::input_triggered()),
    };
    let body = match &args.execution_duration {
        Some(duration) => quote! {
            (#schedule).with_execution_duration(#duration)
        },
        None => quote! {
            {
                let __cfw_schedule = #schedule;
                if __cfw_schedule.has_execution_duration() {
                    __cfw_schedule
                } else {
                    __cfw_schedule.with_execution_duration(::core::time::Duration::ZERO)
                }
            }
        },
    };
    quote! {
        fn schedule() -> ::callback_graph::CallbackSchedule {
            #body
        }
    }
}

pub fn expand(
    attr: proc_macro2::TokenStream,
    item: ItemImpl,
) -> syn::Result<proc_macro2::TokenStream> {
    let mut args = syn::parse2::<CallbackArgs>(attr)?;
    let mut callback = parse_callback(item)?;
    callback.injections = core::mem::take(&mut args.injections);
    validate_endpoints(&callback.endpoints)?;
    Ok(generate::callback(&callback, schedule_method(&args)))
}

fn parse_callback(mut item: ItemImpl) -> syn::Result<CallbackSpec> {
    if item.trait_.is_some() || !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item,
            "callback requires a non-generic inherent impl",
        ));
    }
    let Type::Path(self_ty) = item.self_ty.as_ref() else {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "expected a callback type",
        ));
    };
    let Some(callback_name) = self_ty.path.get_ident().cloned() else {
        return Err(syn::Error::new_spanned(
            self_ty,
            "expected a simple callback type",
        ));
    };
    let run = item
        .items
        .iter_mut()
        .find_map(|item| match item {
            syn::ImplItem::Fn(method) if method.sig.ident == "run" => Some(method),
            _ => None,
        })
        .ok_or_else(|| syn::Error::new_spanned(&callback_name, "expected a run method"))?;
    if run.sig.asyncness.is_some()
        || run.sig.unsafety.is_some()
        || run.sig.generics.type_params().next().is_some()
        || run.sig.generics.const_params().next().is_some()
    {
        return Err(syn::Error::new_spanned(
            &run.sig,
            "run must be synchronous, safe, and have no type or const parameters",
        ));
    }
    if !matches!(run.sig.inputs.first(), Some(FnArg::Receiver(r)) if r.reference.is_some()) {
        return Err(syn::Error::new_spanned(
            &run.sig,
            "run must take &self or &mut self",
        ));
    }

    let mut endpoints = Vec::new();
    let mut arguments = Vec::new();
    for arg in run.sig.inputs.iter_mut().skip(1) {
        let FnArg::Typed(arg) = arg else {
            unreachable!()
        };
        let Pat::Ident(pattern) = arg.pat.as_ref() else {
            return Err(syn::Error::new_spanned(
                &arg.pat,
                "endpoint argument must have a name",
            ));
        };
        let name = pattern.ident.clone();
        if name.to_string().starts_with("__cfw_") {
            return Err(syn::Error::new_spanned(
                name,
                "endpoint names beginning with __cfw_ are reserved",
            ));
        }
        let (ty, reference) = match arg.ty.as_ref() {
            Type::Reference(r) => (r.elem.as_ref(), Some(r)),
            ty => (ty, None),
        };
        let Type::Path(path) = ty else {
            return Err(syn::Error::new_spanned(
                ty,
                "expected a typed input or output endpoint",
            ));
        };
        let segment = path.path.segments.last().unwrap();
        if segment.ident == "Context" {
            if !matches!(reference, Some(r) if r.mutability.is_none()) {
                return Err(syn::Error::new_spanned(&arg.ty, "context must be &Context"));
            }
            if arg.attrs.iter().any(|a| a.path().is_ident("cfw")) {
                return Err(syn::Error::new_spanned(
                    arg,
                    "context is not a channel endpoint",
                ));
            }
            arguments.push(None);
            continue;
        }
        let (kind, repeated) = match segment.ident.to_string().as_str() {
            "Input" | "OptionalInput" | "InputSpan" if reference.is_none() => {
                (EndpointKind::Input, false)
            }
            "RepeatedInput" if reference.is_none() => (EndpointKind::Input, true),
            "RequiredInput" if reference.is_none() => (EndpointKind::Required, false),
            "RequiredSpan" if reference.is_none() => (EndpointKind::RequiredSpan, false),
            "RepeatedRequiredInput" if reference.is_none() => (EndpointKind::Required, true),
            "Output" if reference.is_none() => (EndpointKind::Output, false),
            "RepeatedOutput" if reference.is_none() => (EndpointKind::Output, true),
            "OutputDefault" if reference.is_none() => (EndpointKind::OutputDefault, false),
            "RepeatedOutputDefault" if reference.is_none() => (EndpointKind::OutputDefault, true),
            "OutputUninit" if reference.is_none() => (EndpointKind::Uninit, false),
            "OutputSpan" if reference.is_none() => (EndpointKind::OutputSpan, false),
            "Iox2OptionalInput" if reference.is_none() => (EndpointKind::IoxInput, false),
            "Iox2RequiredInput" if reference.is_none() => (EndpointKind::IoxRequired, false),
            "Iox2RepeatedInput" if reference.is_none() => (EndpointKind::IoxInput, true),
            "Iox2SpanInput" if reference.is_none() => (EndpointKind::IoxSpan, false),
            "Iox2Output" if reference.is_none() => (EndpointKind::IoxOutput, false),
            "Iox2RepeatedOutput" if reference.is_none() => (EndpointKind::IoxOutput, true),
            "Iox2Event" if reference.is_none() => (EndpointKind::IoxEvent, false),
            "Iox2NotifyOutput" if reference.is_none() => (EndpointKind::IoxNotifier, false),
            _ => {
                return Err(syn::Error::new_spanned(
                    &arg.ty,
                    "expected Input, RequiredInput, OptionalInput, InputSpan, RequiredSpan, RepeatedInput, RepeatedRequiredInput, Output, OutputDefault, OutputUninit, OutputSpan, RepeatedOutput, RepeatedOutputDefault, Iox2OptionalInput, Iox2RequiredInput, Iox2RepeatedInput, Iox2SpanInput, Iox2Output, Iox2RepeatedOutput, Iox2Event, Iox2NotifyOutput, or &Context",
                ));
            }
        };
        let mut forwardable = false;
        let mut payload = if matches!(kind, EndpointKind::IoxEvent | EndpointKind::IoxNotifier) {
            if let PathArguments::AngleBracketed(args) = &segment.arguments
                && args
                    .args
                    .iter()
                    .any(|a| !matches!(a, GenericArgument::Lifetime(_)))
            {
                return Err(syn::Error::new_spanned(
                    &arg.ty,
                    "event endpoints take no payload type",
                ));
            }
            parse_quote!(())
        } else {
            let PathArguments::AngleBracketed(generics) = &segment.arguments else {
                return Err(syn::Error::new_spanned(
                    &arg.ty,
                    "endpoint requires one payload type",
                ));
            };
            let payloads: Vec<_> = generics
                .args
                .iter()
                .filter_map(|a| match a {
                    GenericArgument::Type(t) => Some(t),
                    _ => None,
                })
                .collect();
            if payloads.len() == 2
                && matches!(
                    kind,
                    EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan
                )
            {
                match payloads[1] {
                    Type::Path(path)
                        if path.path.segments.last().unwrap().ident == "Forwardable" =>
                    {
                        forwardable = true
                    }
                    Type::Path(path) if path.path.segments.last().unwrap().ident == "ReadOnly" => {}
                    _ => {
                        return Err(syn::Error::new_spanned(
                            payloads[1],
                            "expected Forwardable or ReadOnly input capability",
                        ));
                    }
                }
            } else if payloads.len() != 1 {
                return Err(syn::Error::new_spanned(
                    &arg.ty,
                    "endpoint requires one payload type",
                ));
            }
            payloads[0].clone()
        };
        StorageLifetimes.visit_type_mut(&mut payload);
        let mut endpoint_args = None;
        for attr in &arg.attrs {
            if attr.path().is_ident("cfw") {
                if endpoint_args.is_some() {
                    return Err(syn::Error::new_spanned(attr, "duplicate cfw attribute"));
                }
                endpoint_args = Some(attr.parse_args::<EndpointArgs>()?);
            }
        }
        let EndpointArgs {
            channel,
            capacity,
            trigger,
            keep,
            min_count,
            forwards,
        } = endpoint_args.unwrap_or_default();
        let forwards = forwards.unwrap_or_default();
        validate_endpoint_policies(
            kind,
            trigger.is_some(),
            keep.is_some(),
            min_count.is_some(),
            &arg.ty,
        )?;
        if matches!(kind, EndpointKind::RequiredSpan) && min_count.is_none() {
            return Err(syn::Error::new_spanned(
                &arg.ty,
                "RequiredSpan requires an explicit #[cfw(min_count = ...)]",
            ));
        }
        if let Some(min_count) = &min_count {
            if let Some(0) = int_literal(min_count) {
                return Err(syn::Error::new_spanned(
                    min_count,
                    "min_count must be positive",
                ));
            }
            if let (Some(min_value), Some(capacity_value)) = (
                int_literal(min_count),
                capacity.as_ref().and_then(int_literal),
            ) && min_value > capacity_value
            {
                return Err(syn::Error::new_spanned(
                    min_count,
                    "min_count cannot exceed capacity",
                ));
            }
        }
        arg.attrs.retain(|a| !a.path().is_ident("cfw"));
        let span = span_endpoint(segment);
        let capacity = match capacity {
            Some(capacity) => capacity,
            None if span => {
                return Err(syn::Error::new_spanned(
                    &arg.ty,
                    "span endpoints require an explicit #[cfw(capacity = ...)]",
                ));
            }
            None => parse_quote!(1),
        };
        arguments.push(Some(endpoints.len()));
        let trigger: syn::Expr = trigger.unwrap_or_else(|| parse_quote!(false));
        let keep = keep.unwrap_or_else(|| default_keep(&trigger));
        endpoints.push(Endpoint {
            forwardable,
            forwards,
            forwarded: None,
            repeated,
            name,
            payload,
            kind,
            channel,
            capacity,
            trigger,
            keep,
            min_count,
        });
    }
    if !matches!(run.sig.output, ReturnType::Default) {
        return Err(syn::Error::new_spanned(
            &run.sig.output,
            "run must not declare a return type; communicate results through input and output endpoints",
        ));
    }

    Ok(CallbackSpec {
        item: Some(item),
        name: callback_name.clone(),
        self_ty: quote!(#callback_name),
        endpoints,
        arguments,
        injections: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::ToTokens;

    #[test]
    fn accepts_combined_endpoint_options() {
        let callback = parse_callback(
            syn::parse_str(
                r#"impl Callback {
                    fn run(
                        &mut self,
                        #[cfw(channel = "in", capacity = 3, trigger = true, keep_across_runs = true)]
                        input: InputSpan<u64>,
                        #[cfw(forwards(source = input), capacity = 2)]
                        output: OutputSpan<u64>,
                    ) {}
                }"#,
            )
            .unwrap(),
        )
        .unwrap();
        let input = &callback.endpoints[0];
        assert_eq!(
            input
                .channel
                .as_ref()
                .unwrap()
                .to_token_stream()
                .to_string(),
            "\"in\""
        );
        assert_eq!(input.capacity.to_token_stream().to_string(), "3");
        assert_eq!(input.trigger.to_token_stream().to_string(), "true");
        assert_eq!(input.keep.to_token_stream().to_string(), "true");
        assert_eq!(callback.endpoints[1].forwards.len(), 1);
        assert_eq!(callback.endpoints[1].forwards[0].0.to_string(), "source");
        assert_eq!(callback.endpoints[1].forwards[0].1.to_string(), "input");
    }

    #[test]
    fn rejects_unsupported_endpoints_and_duplicate_attributes() {
        for source in [
            "impl Callback { fn run(&mut self, input: Unsupported<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(capacity = 1, capacity = 2)] input: Input<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(channel = \"a\")] #[cfw(capacity = 1)] input: Input<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(unknown = 1)] input: Input<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(forwards(source = input), forwards(source = input))] input: Input<u64>) {} }",
            "impl Callback { fn run(&mut self, input: Input<u64, u32>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(trigger = false)] output: Output<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(keep_across_runs = false)] context: &Context) {} }",
            "impl Callback { fn run(&self, input: Input<u64>, #[cfw(forwards(source = input))] output: Output<u64>) {} }",
            "impl Callback { fn run(&self, input: Input<u64,Forwardable>, #[cfw(forwards(source = missing))] output: Output<u64>) {} }",
            "impl Callback { fn run(&self, input: Input<u64,Forwardable>, #[cfw(forwards(source = input))] output: Output<u64>) {} }",
            "impl Callback { fn run(&mut self, input: InputSpan<u64>) {} }",
            "impl Callback { fn run(&mut self, output: OutputSpan<u64>) {} }",
            "impl Callback { fn run(&mut self, input: Iox2SpanInput<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(capacity = 4)] input: RequiredSpan<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(capacity = 4, min_count = 0)] input: RequiredSpan<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(capacity = 4, min_count = 5)] input: RequiredSpan<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(capacity = 4, min_count = 2)] input: InputSpan<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(capacity = 4, min_count = 2)] input: RequiredInput<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(channel = \"x\")] input: RepeatedInput<u64>) {} }",
            "impl Callback { fn run(&mut self, input: RepeatedInput<u64, Forwardable>) {} }",
            "impl Callback { fn run(&mut self, input: RepeatedInput<u64>, #[cfw(forwards(source = input))] output: Output<u64>) {} }",
            "impl Callback { fn run(&mut self, #[cfw(trigger = true)] output: RepeatedOutput<u64>) {} }",
        ] {
            assert!(
                expand(
                    proc_macro2::TokenStream::new(),
                    syn::parse_str(source).unwrap()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn accepts_required_span_min_count() {
        let callback = parse_callback(
            syn::parse_str(
                r#"impl Callback {
                    fn run(
                        &mut self,
                        #[cfw(capacity = 4, trigger = true, min_count = 2)]
                        input: RequiredSpan<u64, Forwardable>,
                    ) {}
                }"#,
            )
            .unwrap(),
        )
        .unwrap();
        let input = &callback.endpoints[0];
        assert!(matches!(input.kind, EndpointKind::RequiredSpan));
        assert!(input.forwardable);
        assert_eq!(
            input
                .min_count
                .as_ref()
                .unwrap()
                .to_token_stream()
                .to_string(),
            "2"
        );
    }

    #[test]
    fn rejects_declared_return_types() {
        for source in [
            "impl Callback { fn run(&mut self) -> Result<(), callback::LoanError> {} }",
            "impl Callback { fn run(&mut self) -> () {} }",
        ] {
            assert!(
                expand(
                    proc_macro2::TokenStream::new(),
                    syn::parse_str(source).unwrap()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn accepts_repeated_injection_types() {
        let args: CallbackArgs = syn::parse_str("inject = First, inject = org::Second").unwrap();
        assert_eq!(args.injections.len(), 2);
        assert_eq!(
            args.injections[1].to_token_stream().to_string(),
            "org :: Second"
        );
    }

    #[test]
    fn rejects_invalid_callback_options() {
        let source: ItemImpl = syn::parse_str("impl Callback { fn run(&self) {} }").unwrap();
        for attr in [
            "schedule = CallbackSchedule::on_start(), schedule = CallbackSchedule::on_start()",
            "execution_duration = Duration::ZERO, execution_duration = Duration::ZERO",
            "unknown = 1",
            "schedule",
        ] {
            let parsed = syn::parse_str(attr).unwrap();
            assert!(expand(parsed, source.clone()).is_err(), "accepted {attr}");
        }
    }
}
