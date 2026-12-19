"""Publisher endpoint targets for cfw callbacks.

Each publisher creates a tiny Rust re-export crate so payload dependencies flow
through the Bazel dependency graph.
"""

load("//bazel:rust.bzl", "rust_library")
load("//bazel_callback_graph:channel.bzl", "CfwChannelInfo", "payload_alias_src")
load(
    "//bazel_callback_graph:endpoint_common.bzl",
    "endpoint_default_capacity",
    "validate_endpoint_transport",
)
load("//bazel_callback_graph:labels.bzl", "field_name", "info_label")

CfwPublisherInfo = provider(
    doc = "A configured cfw publisher endpoint.",
    fields = {
        "capacity": "Queue capacity.",
        "channel_name": "Framework channel name for scalar endpoints.",
        "channel_names": "Framework channel names for repeated endpoints.",
        "crate_name": "Rust crate that re-exports Payload.",
        "field": "Callback output field name.",
        "forwarded": "Whether the endpoint carries a forwarded payload.",
        "forwards": "Forwarded source field to callback input field mapping.",
        "has_payload": "Whether the endpoint carries a payload type.",
        "kind": "Endpoint kind.",
        "payload_type": "Rust payload type path, or empty for iox2 event endpoints.",
        "repeated": "Whether this is a repeated endpoint group.",
    },
)

def _publisher_info_impl(ctx):
    repeated = ctx.attr.kind in [
        "repeated_output",
        "repeated_output_default",
        "iox2_repeated_output",
    ]
    if repeated:
        if not ctx.attr.channels:
            fail("%s: repeated kind '%s' requires a non-empty channels list" % (ctx.label.name, ctx.attr.kind))
        channels = [channel[CfwChannelInfo] for channel in ctx.attr.channels]
        first = channels[0]
        iox2 = ctx.attr.kind.startswith("iox2_")
        for channel in channels:
            if channel.kind != "data":
                fail("%s: repeated kind '%s' requires data channels" % (ctx.label.name, ctx.attr.kind))
            if iox2:
                if channel.transport != "iceoryx2":
                    fail("%s: repeated kind '%s' requires iceoryx2 data channels" % (ctx.label.name, ctx.attr.kind))
            elif channel.transport != "native":
                fail("%s: repeated kind '%s' requires native data channels" % (ctx.label.name, ctx.attr.kind))
            if channel.payload_type != first.payload_type:
                fail("%s: repeated channel payload types must match" % ctx.label.name)
        validate_endpoint_transport(ctx.label.name, ctx.attr.kind, first)
        channel_name = ""
        channel_names = [channel.channel_name for channel in channels]
        payload_type = first.payload_type
        forwarded = False
    else:
        channel = ctx.attr.channel[CfwChannelInfo]
        validate_endpoint_transport(ctx.label.name, ctx.attr.kind, channel)
        if ctx.attr.forwards and channel.kind != "forwarded":
            fail(
                "%s: forwards requires a forwarded channel" % ctx.label.name,
            )
        channel_name = channel.channel_name
        channel_names = [channel.channel_name]
        payload_type = channel.payload_type
        forwarded = channel.kind == "forwarded"
    return [
        CfwPublisherInfo(
            capacity = ctx.attr.capacity,
            channel_name = channel_name,
            channel_names = channel_names,
            crate_name = ctx.attr.crate_name,
            field = ctx.attr.field,
            forwarded = forwarded,
            forwards = ctx.attr.forwards,
            has_payload = ctx.attr.kind != "iox2_notifier",
            kind = ctx.attr.kind,
            payload_type = payload_type,
            repeated = repeated,
        ),
    ]

_publisher_info = rule(
    implementation = _publisher_info_impl,
    attrs = {
        "capacity": attr.int(mandatory = True),
        "channel": attr.label(
            providers = [CfwChannelInfo],
        ),
        "channels": attr.label_list(
            default = [],
            providers = [CfwChannelInfo],
        ),
        "crate_name": attr.string(mandatory = True),
        "field": attr.string(mandatory = True),
        "forwards": attr.string_dict(),
        "kind": attr.string(mandatory = True),
    },
)

def _publisher_impl(
        name,
        visibility,
        channel = None,
        channels = [],
        field = "",
        kind = "output",
        queue_capacity = 0,
        forwards = {},
        **kwargs):
    if kind not in [
        "output",
        "output_span",
        "uninit",
        "repeated_output",
        "repeated_output_default",
        "publisher",
        "iox2_output",
        "iox2_repeated_output",
        "iox2_notifier",
    ]:
        fail(
            "publisher '%s': kind must be output, output_span, uninit, repeated_output, repeated_output_default, publisher, iox2_output, iox2_repeated_output, or iox2_notifier" % name,
        )
    repeated = kind in [
        "repeated_output",
        "repeated_output_default",
        "iox2_repeated_output",
    ]
    if repeated:
        if channel != None:
            fail("publisher '%s': repeated kinds must use channels instead of channel" % name)
        if not channels:
            fail("publisher '%s': repeated kinds require a non-empty channels list" % name)
        payload_channel = channels[0]
    else:
        if channel == None:
            fail("publisher '%s': requires channel" % name)
        if channels:
            fail("publisher '%s': channels applies to repeated kinds only" % name)
        payload_channel = channel
    if forwards and kind not in [
        "output",
        "output_span",
        "uninit",
        "repeated_output",
        "repeated_output_default",
        "publisher",
    ]:
        fail(
            "publisher '%s': forwards applies to native outputs only" % name,
        )
    payload_alias_src(
        name = name + "_src",
        channel = info_label(payload_channel),
    )
    rust_library(
        name = name,
        srcs = [":" + name + "_src"],
        deps = [payload_channel],
        visibility = visibility,
        **kwargs
    )
    _publisher_info(
        name = name + "_info",
        capacity = endpoint_default_capacity(name, kind, queue_capacity),
        channel = info_label(payload_channel),
        channels = [info_label(channel_target) for channel_target in channels],
        crate_name = field_name(name),
        field = field or field_name(name),
        forwards = forwards,
        kind = kind,
        visibility = visibility,
    )

cfw_publisher = macro(
    attrs = {
        "channel": attr.label(
            configurable = False,
            doc = "Channel target produced by cfw_channel().",
        ),
        "channels": attr.label_list(
            default = [],
            configurable = False,
            doc = "Channel targets for repeated endpoint kinds.",
        ),
        "field": attr.string(
            default = "",
            configurable = False,
            doc = "Callback output field name. Defaults to the target name.",
        ),
        "kind": attr.string(
            default = "output",
            values = [
                "output",
                "output_span",
                "uninit",
                "repeated_output",
                "repeated_output_default",
                "publisher",
                "iox2_output",
                "iox2_repeated_output",
                "iox2_notifier",
            ],
            configurable = False,
            doc = "Publisher endpoint kind.",
        ),
        "queue_capacity": attr.int(
            default = 0,
            configurable = False,
            doc = "Queue capacity. Required for span kinds; zero uses the default for other kinds.",
        ),
        "forwards": attr.string_dict(
            default = {},
            configurable = False,
            doc = "Forwarded source field to callback input field mapping.",
        ),
    },
    implementation = _publisher_impl,
    inherit_attrs = "common",
)
