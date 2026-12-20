"""Subscriber endpoint targets for cfw callbacks.

Each subscriber creates a tiny Rust re-export crate so payload dependencies flow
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

CfwSubscriberInfo = provider(
    doc = "A configured cfw subscriber endpoint.",
    fields = {
        "capacity": "Queue capacity.",
        "channel_name": "Framework channel name for scalar endpoints.",
        "channel_names": "Framework channel names for repeated endpoints.",
        "crate_name": "Rust crate that re-exports Payload.",
        "field": "Callback input field name.",
        "forwardable": "Whether the input supports forwarding.",
        "forwarded": "Whether the endpoint carries a forwarded payload.",
        "has_payload": "Whether the endpoint carries a payload type.",
        "keep_across_runs": "Whether the input is retained across runs.",
        "kind": "Endpoint kind.",
        "min_count": "Minimum prepared messages required for a required span.",
        "payload_type": "Rust payload type path, or empty for iox2 event endpoints.",
        "repeated": "Whether this is a repeated endpoint group.",
        "trigger": "Whether the input triggers execution. Native only.",
    },
)

def _repeated_endpoint_info(label, channels, kind):
    if not channels:
        fail("%s: repeated kind '%s' requires a non-empty channels list" % (label, kind))
    infos = [channel[CfwChannelInfo] for channel in channels]
    first = infos[0]
    iox2 = kind.startswith("iox2_")
    for channel in infos:
        if channel.kind != "data":
            fail("%s: repeated kind '%s' requires data channels" % (label, kind))
        if iox2:
            if channel.transport != "iceoryx2":
                fail("%s: repeated kind '%s' requires iceoryx2 data channels" % (label, kind))
        elif channel.transport != "native":
            fail("%s: repeated kind '%s' requires native data channels" % (label, kind))
        if channel.payload_type != first.payload_type:
            fail("%s: repeated channel payload types must match" % label)
    validate_endpoint_transport(label, kind, first)
    return infos

def _subscriber_info_impl(ctx):
    repeated = ctx.attr.kind in [
        "repeated_required",
        "repeated_optional",
        "iox2_repeated_input",
    ]
    if repeated:
        channels = _repeated_endpoint_info(ctx.label.name, ctx.attr.channels, ctx.attr.kind)
        first = channels[0]
        channel_names = [channel.channel_name for channel in channels]
        channel_name = ""
        payload_type = first.payload_type
        forwarded = False
    else:
        channel = ctx.attr.channel[CfwChannelInfo]
        validate_endpoint_transport(ctx.label.name, ctx.attr.kind, channel)
        channel_names = [channel.channel_name]
        channel_name = channel.channel_name
        payload_type = channel.payload_type
        forwarded = channel.kind == "forwarded"
    if ctx.attr.forwardable and ctx.attr.kind not in ["required", "optional", "required_span"]:
        fail(
            "%s: forwardable applies to required, optional, or required_span inputs only" % ctx.label.name,
        )
    return [
        CfwSubscriberInfo(
            capacity = ctx.attr.capacity,
            channel_name = channel_name,
            channel_names = channel_names,
            crate_name = ctx.attr.crate_name,
            field = ctx.attr.field,
            forwardable = ctx.attr.forwardable,
            forwarded = forwarded,
            has_payload = ctx.attr.kind != "iox2_event",
            keep_across_runs = ctx.attr.keep_across_runs,
            kind = ctx.attr.kind,
            min_count = ctx.attr.min_count,
            payload_type = payload_type,
            repeated = repeated,
            trigger = ctx.attr.trigger,
        ),
    ]

_subscriber_info = rule(
    implementation = _subscriber_info_impl,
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
        "forwardable": attr.bool(mandatory = True),
        "keep_across_runs": attr.bool(mandatory = True),
        "kind": attr.string(mandatory = True),
        "min_count": attr.int(mandatory = True),
        "trigger": attr.bool(mandatory = True),
    },
)

def _subscriber_impl(
        name,
        visibility,
        channel = None,
        channels = [],
        field = "",
        kind = "required",
        queue_capacity = 0,
        trigger = False,
        keep_across_runs = True,
        min_count = 0,
        forwardable = False,
        **kwargs):
    if kind not in [
        "required",
        "optional",
        "span",
        "required_span",
        "repeated_required",
        "repeated_optional",
        "iox2_input",
        "iox2_required_input",
        "iox2_repeated_input",
        "iox2_span",
        "iox2_event",
    ]:
        fail(
            "subscriber '%s': kind must be required, optional, span, required_span, repeated_required, repeated_optional, iox2_input, iox2_required_input, iox2_repeated_input, iox2_span, or iox2_event" % name,
        )
    if kind == "required_span":
        if min_count <= 0:
            fail("subscriber '%s': required_span requires a positive min_count" % name)
    elif min_count != 0:
        fail("subscriber '%s': min_count applies to required_span only" % name)
    repeated = kind in [
        "repeated_required",
        "repeated_optional",
        "iox2_repeated_input",
    ]
    if repeated:
        if channel != None:
            fail("subscriber '%s': repeated kinds must use channels instead of channel" % name)
        if not channels:
            fail("subscriber '%s': repeated kinds require a non-empty channels list" % name)
        payload_channel = channels[0]
    else:
        if channel == None:
            fail("subscriber '%s': requires channel" % name)
        if channels:
            fail("subscriber '%s': channels applies to repeated kinds only" % name)
        payload_channel = channel
    if forwardable and kind not in ["required", "optional", "required_span"]:
        fail(
            "subscriber '%s': forwardable applies to required, optional, or required_span inputs only" % name,
        )
    capacity = endpoint_default_capacity(name, kind, queue_capacity)
    if kind == "required_span" and min_count > capacity:
        fail(
            "subscriber '%s': min_count (%d) cannot exceed queue_capacity (%d)" % (
                name,
                min_count,
                capacity,
            ),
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
    _subscriber_info(
        name = name + "_info",
        capacity = capacity,
        channel = info_label(payload_channel),
        channels = [info_label(channel_target) for channel_target in channels],
        crate_name = field_name(name),
        field = field or field_name(name),
        forwardable = forwardable,
        keep_across_runs = keep_across_runs,
        kind = kind,
        min_count = min_count,
        trigger = trigger,
        visibility = visibility,
    )

cfw_subscriber = macro(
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
            doc = "Callback input field name. Defaults to the target name.",
        ),
        "kind": attr.string(
            default = "required",
            values = [
                "required",
                "optional",
                "span",
                "required_span",
                "repeated_required",
                "repeated_optional",
                "iox2_input",
                "iox2_required_input",
                "iox2_repeated_input",
                "iox2_span",
                "iox2_event",
            ],
            configurable = False,
            doc = "Subscriber endpoint kind.",
        ),
        "queue_capacity": attr.int(
            default = 0,
            configurable = False,
            doc = "Queue capacity. Required for span kinds; zero uses the default for other kinds.",
        ),
        "trigger": attr.bool(
            default = False,
            configurable = False,
            doc = "Whether input arrival triggers execution. Native only.",
        ),
        "keep_across_runs": attr.bool(
            default = True,
            configurable = False,
            doc = "Whether the input is retained across runs. Native and Iox2 data only.",
        ),
        "min_count": attr.int(
            default = 0,
            configurable = False,
            doc = "Minimum prepared messages required for a required_span input.",
        ),
        "forwardable": attr.bool(
            default = False,
            configurable = False,
            doc = "Whether the input can be claimed as a forwarding source. Native only.",
        ),
    },
    implementation = _subscriber_impl,
    inherit_attrs = "common",
)
