//! Endpoint model shared by the attribute and declared callback APIs.

use quote::ToTokens;
use syn::{Ident, ItemImpl, LitBool, LitInt, LitStr, Type, parse_quote};

#[derive(Clone, Copy)]
pub enum EndpointKind {
    Input,
    Required,
    RequiredSpan,
    Output,
    OutputDefault,
    Uninit,
    OutputSpan,
    IoxInput,
    IoxRequired,
    IoxSpan,
    IoxRequiredSpan,
    IoxOutput,
    IoxOutputSpan,
    IoxEvent,
    IoxNotifier,
}

#[derive(Clone, Copy)]
pub struct EndpointTypeSpec {
    pub name: &'static str,
    pub kind: EndpointKind,
    pub repeated: bool,
    pub input: bool,
}

pub const ENDPOINT_TYPES: &[EndpointTypeSpec] = &[
    EndpointTypeSpec {
        name: "Input",
        kind: EndpointKind::Input,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "RequiredInput",
        kind: EndpointKind::Required,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "OptionalInput",
        kind: EndpointKind::Input,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "InputSpan",
        kind: EndpointKind::Input,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "RequiredSpan",
        kind: EndpointKind::RequiredSpan,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "RepeatedInput",
        kind: EndpointKind::Input,
        repeated: true,
        input: true,
    },
    EndpointTypeSpec {
        name: "RepeatedRequiredInput",
        kind: EndpointKind::Required,
        repeated: true,
        input: true,
    },
    EndpointTypeSpec {
        name: "Output",
        kind: EndpointKind::Output,
        repeated: false,
        input: false,
    },
    EndpointTypeSpec {
        name: "OutputDefault",
        kind: EndpointKind::OutputDefault,
        repeated: false,
        input: false,
    },
    EndpointTypeSpec {
        name: "OutputUninit",
        kind: EndpointKind::Uninit,
        repeated: false,
        input: false,
    },
    EndpointTypeSpec {
        name: "OutputSpan",
        kind: EndpointKind::OutputSpan,
        repeated: false,
        input: false,
    },
    EndpointTypeSpec {
        name: "RepeatedOutput",
        kind: EndpointKind::Output,
        repeated: true,
        input: false,
    },
    EndpointTypeSpec {
        name: "RepeatedOutputDefault",
        kind: EndpointKind::OutputDefault,
        repeated: true,
        input: false,
    },
    EndpointTypeSpec {
        name: "Iox2OptionalInput",
        kind: EndpointKind::IoxInput,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "Iox2RequiredInput",
        kind: EndpointKind::IoxRequired,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "Iox2RepeatedInput",
        kind: EndpointKind::IoxInput,
        repeated: true,
        input: true,
    },
    EndpointTypeSpec {
        name: "Iox2SpanInput",
        kind: EndpointKind::IoxSpan,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "Iox2RequiredSpanInput",
        kind: EndpointKind::IoxRequiredSpan,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "Iox2Output",
        kind: EndpointKind::IoxOutput,
        repeated: false,
        input: false,
    },
    EndpointTypeSpec {
        name: "Iox2RepeatedOutput",
        kind: EndpointKind::IoxOutput,
        repeated: true,
        input: false,
    },
    EndpointTypeSpec {
        name: "Iox2OutputSpan",
        kind: EndpointKind::IoxOutputSpan,
        repeated: false,
        input: false,
    },
    EndpointTypeSpec {
        name: "Iox2Event",
        kind: EndpointKind::IoxEvent,
        repeated: false,
        input: true,
    },
    EndpointTypeSpec {
        name: "Iox2NotifyOutput",
        kind: EndpointKind::IoxNotifier,
        repeated: false,
        input: false,
    },
];

pub fn endpoint_type(name: &str, input: Option<bool>) -> Option<&'static EndpointTypeSpec> {
    ENDPOINT_TYPES
        .iter()
        .find(|spec| spec.name == name && input.is_none_or(|expected| spec.input == expected))
}

pub fn endpoint_type_names(filter: impl Fn(&EndpointTypeSpec) -> bool) -> String {
    ENDPOINT_TYPES
        .iter()
        .filter(|spec| filter(spec))
        .map(|spec| spec.name)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn expected_endpoint_message(include_context: bool) -> String {
    let names = endpoint_type_names(|_| true);
    if include_context {
        format!("expected {names}, or &Context")
    } else {
        format!("expected {names}")
    }
}

#[derive(Clone)]
pub struct ForwardedFamily {
    pub message: Type,
    pub sources: Type,
}

pub struct Endpoint {
    pub forwardable: bool,
    pub forwards: Vec<(syn::Ident, syn::Ident)>,
    pub forwarded: Option<ForwardedFamily>,
    pub repeated: bool,
    pub name: syn::Ident,
    pub payload: Type,
    pub kind: EndpointKind,
    pub single_message: bool,
    pub channel: Option<syn::Expr>,
    pub capacity: syn::Expr,
    pub trigger: syn::Expr,
    pub keep: syn::Expr,
    pub min_count: Option<syn::Expr>,
}

pub struct CallbackSpec {
    pub item: Option<ItemImpl>,
    pub name: syn::Ident,
    pub self_ty: proc_macro2::TokenStream,
    pub endpoints: Vec<Endpoint>,
    pub arguments: Vec<Option<usize>>,
    pub injections: Vec<Type>,
}

#[derive(Clone)]
pub struct EndpointSpec {
    pub name: Ident,
    pub ty: Type,
    pub channel: Option<LitStr>,
    pub capacity: Option<LitInt>,
    pub trigger: Option<LitBool>,
    pub keep_across_runs: Option<LitBool>,
    pub min_count: Option<LitInt>,
    pub forwardable: Option<LitBool>,
    pub forwards: Vec<(Ident, Ident)>,
    pub forwarded: Option<ForwardedFamily>,
}

pub(crate) fn span_endpoint(segment: &syn::PathSegment) -> bool {
    matches!(
        segment.ident.to_string().as_str(),
        "InputSpan"
            | "RequiredSpan"
            | "OutputSpan"
            | "Iox2SpanInput"
            | "Iox2RequiredSpanInput"
            | "Iox2OutputSpan"
    )
}

/// Trigger inputs consume by default so retained messages cannot retrigger them.
pub(crate) fn default_keep(trigger: &syn::Expr) -> syn::Expr {
    parse_quote!(!(#trigger))
}

pub(crate) fn validate_endpoint_policies(
    kind: EndpointKind,
    has_trigger: bool,
    has_keep: bool,
    has_min_count: bool,
    tokens: impl ToTokens,
) -> syn::Result<()> {
    if has_trigger
        && !matches!(
            kind,
            EndpointKind::Input | EndpointKind::Required | EndpointKind::RequiredSpan
        )
    {
        return Err(syn::Error::new_spanned(
            tokens,
            "trigger applies to native inputs only",
        ));
    }
    if has_keep
        && !matches!(
            kind,
            EndpointKind::Input
                | EndpointKind::Required
                | EndpointKind::RequiredSpan
                | EndpointKind::IoxInput
                | EndpointKind::IoxRequired
                | EndpointKind::IoxSpan
                | EndpointKind::IoxRequiredSpan
        )
    {
        return Err(syn::Error::new_spanned(
            tokens,
            "keep_across_runs applies to native or iox2 data inputs only",
        ));
    }
    if has_min_count
        && !matches!(
            kind,
            EndpointKind::RequiredSpan | EndpointKind::IoxRequiredSpan
        )
    {
        return Err(syn::Error::new_spanned(
            tokens,
            "min_count applies to required span inputs only",
        ));
    }
    Ok(())
}

pub fn validate_endpoints(endpoints: &[Endpoint]) -> syn::Result<()> {
    for endpoint in endpoints {
        if endpoint.repeated {
            if endpoint.channel.is_some() {
                return Err(syn::Error::new_spanned(
                    &endpoint.name,
                    "repeated endpoints take channels from graph configuration, not channel annotations",
                ));
            }
            if endpoint.forwardable {
                return Err(syn::Error::new_spanned(
                    &endpoint.name,
                    "repeated inputs are read-only",
                ));
            }
            if !endpoint.forwards.is_empty() || endpoint.forwarded.is_some() {
                return Err(syn::Error::new_spanned(
                    &endpoint.name,
                    "forwarding is not supported on repeated endpoints",
                ));
            }
            if !matches!(
                endpoint.kind,
                EndpointKind::Input
                    | EndpointKind::Required
                    | EndpointKind::Output
                    | EndpointKind::OutputDefault
                    | EndpointKind::IoxInput
                    | EndpointKind::IoxOutput
            ) {
                return Err(syn::Error::new_spanned(
                    &endpoint.name,
                    format!(
                        "repeated endpoints support {} only",
                        endpoint_type_names(|spec| spec.repeated)
                    ),
                ));
            }
        }
        if !endpoint.forwards.is_empty()
            && !matches!(
                endpoint.kind,
                EndpointKind::Output
                    | EndpointKind::OutputDefault
                    | EndpointKind::Uninit
                    | EndpointKind::OutputSpan
            )
        {
            return Err(syn::Error::new_spanned(
                &endpoint.name,
                "forwarding mappings belong to native outputs",
            ));
        }
        if !endpoint.forwards.is_empty()
            && endpoint.forwarded.is_none()
            && !matches!(&endpoint.payload,Type::Path(path) if path.path.segments.last().is_some_and(|s| s.ident == "Forwarded"))
        {
            return Err(syn::Error::new_spanned(
                &endpoint.name,
                "forwarding mappings require a Forwarded output",
            ));
        }
        for (_, input) in &endpoint.forwards {
            if !endpoints.iter().any(|p| p.name == *input && p.forwardable) {
                return Err(syn::Error::new_spanned(
                    input,
                    "forwarding source must name a Forwardable input",
                ));
            }
        }
    }
    Ok(())
}
