"""Bazel helpers for cfw C++ callback bridges."""

load("@bazel_skylib//rules:run_binary.bzl", "run_binary")
load("@rules_cc//cc:defs.bzl", "cc_library")
load(
    "//bazel:rust.bzl",
    "RUST_SOURCE_TOOLCHAINS",
    "render_rust_source",
    "rust_library",
    "rust_source_attrs",
)
load("//bazel_callback_graph:callback.bzl", "cfw_callback_meta", "cfw_schedule_bridge")
load("//bazel_callback_graph:labels.bzl", "field_name", "info_label")
load("//bazel_callback_graph:publisher.bzl", "CfwPublisherInfo")
load("//bazel_callback_graph:schedule.bzl", "CfwCallbackScheduleInfo")
load("//bazel_callback_graph:subscriber.bzl", "CfwSubscriberInfo")

_CXX_SUBSCRIBER_KINDS = {
    "required": "RequiredInput",
    "optional": "Input",
    "span": "InputSpan",
    "required_span": "RequiredSpan",
    "repeated_required": "RepeatedRequiredInput",
    "repeated_optional": "RepeatedInput",
    "iox2_input": "Iox2OptionalInput",
    "iox2_repeated_input": "Iox2RepeatedInput",
    "iox2_event": "Iox2Event",
}

_CXX_PUBLISHER_KINDS = {
    "output": "Output",
    "output_span": "OutputSpan",
    "uninit": "OutputUninit",
    "repeated_output": "RepeatedOutput",
    "iox2_output": "Iox2Output",
    "iox2_repeated_output": "Iox2RepeatedOutput",
    "iox2_notifier": "Iox2NotifyOutput",
}

def _include_kwargs(include_prefix):
    if not include_prefix:
        return {}
    return {"include_prefix": include_prefix}

def _generated_library_kwargs(kwargs):
    tags = list(kwargs.get("tags", []))
    if "no-lint" not in tags:
        tags.append("no-lint")
    kwargs["tags"] = tags
    return kwargs

def _cxx_bridge_library(name, source, header, shim_header, include_prefix, deps, visibility = None, **kwargs):
    cc_library(
        name = "%s/include" % name,
        hdrs = [header, shim_header],
        deps = ["@cxx.rs//:core"],
        visibility = visibility,
        **_include_kwargs(include_prefix)
    )
    cc_library(
        name = name,
        srcs = [source],
        deps = deps + [
            ":%s/include" % name,
            "//bazel:cxx_runtime",
        ],
        visibility = visibility,
        **_generated_library_kwargs(kwargs)
    )

def _cfw_cxx_bridge(name, src, deps = [], include_prefix = "", output_prefix = "gen/", visibility = None, **kwargs):
    """Generates a callback bridge from `define_cxx_callback!` declarations and compiles it.

    Internal helper for `cfw_cxx_callback`; not part of the public callback-graph API.

    Args:
      name: Name of the generated `cc_library`.
      src: Rust source file containing only the callback declarations.
      deps: Additional C++ dependencies for the generated bridge.
      include_prefix: Optional crate-name prefix for the generated header.
      output_prefix: Directory prefix for the generated Rust and C++ files.
      visibility: Visibility of the generated targets.
      **kwargs: Forwarded to the generated `cc_library`.
    """
    bridge = output_prefix + "%s.rs" % name
    combined = output_prefix + "%s_lib.rs" % name
    header = bridge + ".h"
    shim_header = output_prefix + "%s.h" % name
    source = bridge + ".cc"
    bridge_include = (include_prefix + "/" if include_prefix else "") + header

    run_binary(
        name = "%s/generate" % name,
        srcs = [src],
        outs = [
            bridge,
            combined,
            shim_header,
        ],
        args = [
            "--callbacks",
            "$(location %s)" % src,
            "--bridge-out",
            "$(location %s)" % bridge,
            "--combined-out",
            "$(location %s)" % combined,
            "--shim-out",
            "$(location %s)" % shim_header,
            "--bridge-include",
            bridge_include,
        ],
        tool = "//callback_cxx_codegen:callback_cxx_bridge_gen",
    )

    run_binary(
        name = "%s/codegen" % name,
        srcs = [":%s" % bridge],
        outs = [
            header,
            source,
        ],
        args = [
            "$(location :%s)" % bridge,
            "-o",
            "$(location %s)" % header,
            "-o",
            "$(location %s)" % source,
        ],
        tool = "@cxx.rs//:codegen",
    )

    native.alias(
        name = "%s/rust" % name,
        actual = ":%s" % combined,
        visibility = visibility,
    )
    native.alias(
        name = "%s/header" % name,
        actual = ":%s" % header,
        visibility = visibility,
    )

    _cxx_bridge_library(
        name,
        source,
        header,
        shim_header,
        include_prefix,
        deps + [
            "//callback_cxx:bridge/include",
            "//callback_cxx:output_headers",
        ],
        visibility = visibility,
        **kwargs
    )

def _rust_ident(name):
    parts = [part for part in name.replace("-", "_").split("_") if part]
    return "".join([part[:1].upper() + part[1:] for part in parts])

def _bool_literal(value):
    return "true" if value else "false"

def _string_literal(value):
    return '"%s"' % value.replace("\\", "\\\\").replace('"', '\\"')

def _string_list_literal(values):
    return ", ".join([_string_literal(value) for value in values])

def _normalize_path(path):
    path = path.replace(" ", "")
    if path.startswith("::"):
        return path[2:]
    return path

CfwCxxPayloadInfo = provider(
    doc = "A Rust payload type exposed through a C++ callback bridge.",
    fields = {
        "cxx_type": "Alias name used in the cxx bridge.",
        "header": "C++ header that declares the payload type.",
        "namespace": "C++ namespace of the payload type.",
        "rust_path": "Fully qualified Rust path of the payload type.",
    },
)

def _cxx_payload_impl(ctx):
    return [
        CfwCxxPayloadInfo(
            cxx_type = ctx.attr.cxx_type,
            header = ctx.attr.header,
            namespace = ctx.attr.namespace,
            rust_path = ctx.attr.rust_path,
        ),
    ]

cfw_cxx_payload = rule(
    implementation = _cxx_payload_impl,
    attrs = {
        "cxx_type": attr.string(mandatory = True),
        "header": attr.string(mandatory = True),
        "namespace": attr.string(mandatory = True),
        "rust_path": attr.string(mandatory = True),
    },
)

def _endpoint_lines(endpoint, wrapper, type_name, input):
    type_expr = "%s<%s>" % (wrapper, type_name) if endpoint.has_payload else wrapper
    lines = [
        "        %s: %s {" % (
            endpoint.field,
            type_expr,
        ),
    ]
    if not endpoint.repeated:
        lines.append("            channel: %s," % _string_literal(endpoint.channel_name))
    if endpoint.kind != "iox2_notifier":
        lines.append("            capacity: %d," % endpoint.capacity)
    if input:
        if endpoint.kind == "required_span":
            lines.append("            min_count: %d," % endpoint.min_count)
        if not endpoint.kind.startswith("iox2_"):
            lines.append("            trigger: %s," % _bool_literal(endpoint.trigger))
        if endpoint.kind != "iox2_event":
            lines.append(
                "            keep_across_runs: %s," % _bool_literal(endpoint.keep_across_runs),
            )
    lines.append("        },")
    return lines

def _cxx_callback_src_impl(ctx):
    subscribers = [subscriber[CfwSubscriberInfo] for subscriber in ctx.attr.subscribers]
    publishers = [publisher[CfwPublisherInfo] for publisher in ctx.attr.publishers]
    if not ctx.attr.iox2 and any([
        endpoint.kind.startswith("iox2_")
        for endpoint in subscribers + publishers
    ]):
        fail(
            "C++ callback '%s': iceoryx2 endpoints require iox2 = True" % ctx.attr.rust_name,
        )

    payloads_by_path = {}
    for payload in [payload[CfwCxxPayloadInfo] for payload in ctx.attr.payloads]:
        path = _normalize_path(payload.rust_path)
        if path in payloads_by_path:
            fail(
                "C++ callback '%s': payload '%s' is declared more than once" % (
                    ctx.attr.rust_name,
                    payload.rust_path,
                ),
            )
        payloads_by_path[path] = payload

    used_payloads = {}

    def endpoint_type(endpoint):
        payload = payloads_by_path.get(_normalize_path(endpoint.payload_type))
        if payload == None:
            return endpoint.payload_type
        existing = used_payloads.get(payload.cxx_type)
        if existing != None and (
            existing.namespace != payload.namespace or
            existing.header != payload.header or
            existing.rust_path != payload.rust_path
        ):
            fail(
                "C++ callback '%s': payload alias '%s' has conflicting declarations" % (
                    ctx.attr.rust_name,
                    payload.cxx_type,
                ),
            )
        used_payloads[payload.cxx_type] = payload
        return payload.cxx_type

    subscriber_lines = []
    for endpoint in subscribers:
        wrapper = _CXX_SUBSCRIBER_KINDS.get(endpoint.kind)
        if wrapper == None:
            fail(
                "C++ callback '%s': subscriber kind '%s' is not supported" % (
                    ctx.attr.rust_name,
                    endpoint.kind,
                ),
            )
        if endpoint.forwarded or endpoint.forwardable:
            fail(
                "C++ callback '%s': forwarding is not supported on subscribers" % ctx.attr.rust_name,
            )
        if endpoint.kind != "iox2_event" and (
            not endpoint.has_payload or not endpoint.payload_type
        ):
            fail(
                "C++ callback '%s': subscriber '%s' requires a data payload" % (
                    ctx.attr.rust_name,
                    endpoint.field,
                ),
            )
        type_name = endpoint_type(endpoint) if endpoint.has_payload else ""
        subscriber_lines.extend(_endpoint_lines(endpoint, wrapper, type_name, True))

    publisher_lines = []
    for endpoint in publishers:
        wrapper = _CXX_PUBLISHER_KINDS.get(endpoint.kind)
        if wrapper == None:
            fail(
                "C++ callback '%s': publisher kind '%s' is not supported" % (
                    ctx.attr.rust_name,
                    endpoint.kind,
                ),
            )
        if endpoint.forwarded or endpoint.forwards:
            fail(
                "C++ callback '%s': forwarding is not supported on publishers" % ctx.attr.rust_name,
            )
        if endpoint.kind != "iox2_notifier" and (
            not endpoint.has_payload or not endpoint.payload_type
        ):
            fail(
                "C++ callback '%s': publisher '%s' requires a data payload" % (
                    ctx.attr.rust_name,
                    endpoint.field,
                ),
            )
        type_name = endpoint_type(endpoint) if endpoint.has_payload else ""
        publisher_lines.extend(_endpoint_lines(endpoint, wrapper, type_name, False))

    use_lines = []
    payload_lines = []
    for cxx_type in sorted(used_payloads.keys()):
        payload = used_payloads[cxx_type]
        rust_path = _normalize_path(payload.rust_path)
        if rust_path.split("::")[-1] == cxx_type:
            use_lines.append("use %s;" % payload.rust_path)
        else:
            use_lines.append("use %s as %s;" % (payload.rust_path, payload.cxx_type))
        payload_lines.extend([
            "        %s: {" % payload.cxx_type,
            "            namespace: %s," % _string_literal(payload.namespace),
            "            header: %s," % _string_literal(payload.header),
            "            rust_path: %s," % payload.rust_path,
            "        },",
        ])
    payload_block = "{\n%s\n    }" % "\n".join(payload_lines) if payload_lines else "{}"

    content = """%scallback_cxx_macros::define_cxx_bridge! {
    namespace: %s,
    headers: [%s],
    payloads: %s,
}

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: %s,
    cxx_type: %s,
    factory: %s,
    subscribers: {
%s
    },
    publishers: {
%s
    },
}
""" % (
        "\n".join(use_lines) + "\n" if use_lines else "",
        _string_literal(ctx.attr.namespace),
        _string_list_literal(ctx.attr.headers),
        payload_block,
        ctx.attr.rust_name,
        ctx.attr.cxx_type,
        ctx.attr.factory,
        "\n".join(subscriber_lines),
        "\n".join(publisher_lines),
    )
    output = render_rust_source(ctx, content)
    return [DefaultInfo(files = depset([output]))]

_cxx_callback_src = rule(
    implementation = _cxx_callback_src_impl,
    attrs = rust_source_attrs({
        "cxx_type": attr.string(mandatory = True),
        "factory": attr.string(mandatory = True),
        "headers": attr.string_list(),
        "iox2": attr.bool(default = False),
        "namespace": attr.string(mandatory = True),
        "payloads": attr.label_list(
            default = [],
            providers = [CfwCxxPayloadInfo],
        ),
        "publishers": attr.label_list(
            default = [],
            providers = [CfwPublisherInfo],
        ),
        "subscribers": attr.label_list(
            default = [],
            providers = [CfwSubscriberInfo],
        ),
        "rust_name": attr.string(mandatory = True),
    }),
    toolchains = RUST_SOURCE_TOOLCHAINS,
)

def _cxx_callback_impl(
        name,
        visibility,
        implementation,
        cxx_type,
        factory,
        namespace,
        headers,
        payloads,
        subscribers,
        publishers,
        schedule,
        callback_name,
        include_prefix,
        deps,
        rust_deps,
        input_channels,
        input_channel_lists,
        output_channels,
        output_channel_lists,
        iox2,
        **kwargs):
    if not headers:
        fail("C++ callback '%s' requires at least one C++ header" % name)
    if not cxx_type:
        fail("C++ callback '%s' requires cxx_type" % name)
    if not factory:
        fail("C++ callback '%s' requires factory" % name)
    if not namespace:
        fail("C++ callback '%s' requires a C++ namespace" % name)

    bridge = name + "_cxx_bridge"
    rust_crate = name + "_rust"
    rust_name = _rust_ident(name)
    crate_name = field_name(name)
    subscriber_info = [info_label(subscriber) for subscriber in subscribers]
    publisher_info = [info_label(publisher) for publisher in publishers]

    _cxx_callback_src(
        name = name + "_cxx_decl",
        cxx_type = cxx_type,
        factory = factory,
        headers = headers,
        iox2 = iox2,
        namespace = namespace,
        payloads = payloads,
        publishers = publisher_info,
        subscribers = subscriber_info,
        rust_name = rust_name,
        visibility = visibility,
    )
    _cfw_cxx_bridge(
        name = bridge,
        src = ":" + name + "_cxx_decl",
        deps = [implementation] + deps,
        include_prefix = include_prefix or native.package_name(),
        output_prefix = name + "_gen/",
        visibility = visibility,
    )
    native.alias(
        name = name + "_include",
        actual = ":" + bridge + "/include",
        visibility = visibility,
    )
    rust_library(
        name = rust_crate,
        srcs = [":" + bridge + "/rust"],
        crate_root = ":" + bridge + "/rust",
        crate_name = crate_name,
        crate_features = ["cxx"],
        include_default_features = False,
        deps = subscribers + publishers + [
            ":" + bridge,
            implementation,
            "//callback:callback",
            "//callback_graph:callback_graph",
            "//callback_cxx:callback_cxx",
            "@crates//:cxx-1.0.205",
        ] + (["//callback_iox2"] if iox2 else []) + rust_deps,
        proc_macro_deps = ["//callback_cxx_macros:callback_cxx_macros"],
        visibility = visibility,
        **kwargs
    )
    cfw_schedule_bridge(
        name = name,
        schedule = schedule,
        visibility = visibility,
        **kwargs
    )
    cfw_callback_meta(
        name = name,
        callback_name = callback_name or name,
        implementation = ":" + rust_crate,
        input_channels = input_channels,
        input_channel_lists = input_channel_lists,
        output_channels = output_channels,
        output_channel_lists = output_channel_lists,
        publishers = publisher_info,
        rust_type = "::%s::%s" % (crate_name, rust_name),
        schedule = "::%s::__cfw_schedule()" % field_name(name + "_schedule_bridge"),
        subscribers = subscriber_info,
        visibility = visibility,
    )

cfw_cxx_callback = macro(
    attrs = {
        "implementation": attr.label(
            mandatory = True,
            configurable = False,
            doc = "C++ cc_library that defines the callback class and factory.",
        ),
        "cxx_type": attr.string(
            mandatory = True,
            configurable = False,
            doc = "C++ callback class name, e.g. 'FizzBuzzTask'.",
        ),
        "factory": attr.string(
            mandatory = True,
            configurable = False,
            doc = "C++ factory function name, e.g. 'make_fizz_buzz_task'.",
        ),
        "namespace": attr.string(
            mandatory = True,
            configurable = False,
            doc = "C++ namespace of the callback class and factory.",
        ),
        "headers": attr.string_list(
            mandatory = True,
            configurable = False,
            doc = "C++ headers that declare the callback class and factory.",
        ),
        "payloads": attr.label_list(
            default = [],
            configurable = False,
            providers = [CfwCxxPayloadInfo],
            doc = "Payload aliases produced by cfw_cxx_payload().",
        ),
        "subscribers": attr.label_list(
            default = [],
            configurable = False,
            doc = "Subscriber targets produced by cfw_subscriber().",
        ),
        "publishers": attr.label_list(
            default = [],
            configurable = False,
            doc = "Publisher targets produced by cfw_publisher().",
        ),
        "schedule": attr.label(
            default = None,
            providers = [CfwCallbackScheduleInfo],
            configurable = False,
            doc = "Schedule target produced by cfw_fixed_schedule() or cfw_custom_schedule().",
        ),
        "callback_name": attr.string(
            default = "",
            configurable = False,
            doc = "Override the callback name used by ApplicationBuilder.",
        ),
        "include_prefix": attr.string(
            default = "",
            configurable = False,
            doc = "Include prefix for the generated bridge header. Defaults to the package path.",
        ),
        "deps": attr.label_list(
            default = [],
            configurable = False,
            doc = "Additional C++ dependencies for the generated bridge.",
        ),
        "rust_deps": attr.label_list(
            default = [],
            configurable = False,
            doc = "Additional Rust dependencies for the generated callback crate.",
        ),
        "iox2": attr.bool(
            default = False,
            configurable = False,
            doc = "Whether the callback declares iceoryx2 endpoints.",
        ),
        "input_channels": attr.string_dict(
            default = {},
            configurable = False,
            doc = "Per-instance input channel overrides.",
        ),
        "input_channel_lists": attr.string_list_dict(
            default = {},
            configurable = False,
            doc = "Per-instance channel lists for repeated input endpoints.",
        ),
        "output_channels": attr.string_dict(
            default = {},
            configurable = False,
            doc = "Per-instance output channel overrides.",
        ),
        "output_channel_lists": attr.string_list_dict(
            default = {},
            configurable = False,
            doc = "Per-instance channel lists for repeated output endpoints.",
        ),
    },
    implementation = _cxx_callback_impl,
    inherit_attrs = "common",
)
