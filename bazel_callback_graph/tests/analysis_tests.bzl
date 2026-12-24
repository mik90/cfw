"""Analysis-phase tests for the cfw Bazel callback graph rules."""

load("@bazel_skylib//lib:unittest.bzl", "analysistest", "asserts")
load(
    "//bazel_callback_graph:defs.bzl",
    "CfwCallbackInfo",
    "CfwChannelInfo",
    "CfwSubscriberInfo",
)

def _channel_info_test_impl(ctx):
    env = analysistest.begin(ctx)
    info = analysistest.target_under_test(env)[CfwChannelInfo]
    asserts.equals(env, "payload", info.channel_name)
    asserts.equals(env, "value_channel", info.crate_name)
    asserts.equals(env, "data", info.kind)
    asserts.equals(env, "u64", info.payload_type)
    asserts.equals(env, "native", info.transport)
    return analysistest.end(env)

channel_info_test = analysistest.make(_channel_info_test_impl)

def _channel_src_actions_test_impl(ctx):
    env = analysistest.begin(ctx)
    outputs = [
        output.basename
        for action in analysistest.target_actions(env)
        for output in action.outputs.to_list()
    ]
    asserts.true(
        env,
        "value_channel_src.rs" in outputs,
        "expected generated source output, got: %s" % ", ".join(outputs),
    )
    return analysistest.end(env)

channel_src_actions_test = analysistest.make(_channel_src_actions_test_impl)

def _subscriber_info_test_impl(ctx):
    env = analysistest.begin(ctx)
    info = analysistest.target_under_test(env)[CfwSubscriberInfo]
    asserts.equals(env, 4, info.capacity)
    asserts.equals(env, "payload", info.channel_name)
    asserts.equals(env, ["payload"], info.channel_names)
    asserts.equals(env, "input", info.crate_name)
    asserts.equals(env, "value", info.field)
    asserts.false(env, info.forwardable)
    asserts.false(env, info.forwarded)
    asserts.true(env, info.has_payload)
    asserts.false(env, info.keep_across_runs)
    asserts.equals(env, "optional", info.kind)
    asserts.equals(env, 0, info.min_count)
    asserts.equals(env, "u64", info.payload_type)
    asserts.false(env, info.repeated)
    asserts.true(env, info.trigger)
    return analysistest.end(env)

subscriber_info_test = analysistest.make(_subscriber_info_test_impl)

def _callback_info_test_impl(ctx):
    env = analysistest.begin(ctx)
    info = analysistest.target_under_test(env)[CfwCallbackInfo]
    asserts.equals(env, "renamed", info.callback_name)
    asserts.equals(env, "::test_callbacks::Example", info.rust_type)
    asserts.equals(env, {"value": "overridden"}, info.input_channels)
    asserts.equals(env, {"value": ["a", "b"]}, info.input_channel_lists)
    asserts.equals(env, {}, info.output_channels)
    asserts.equals(env, {}, info.output_channel_lists)
    asserts.equals(env, "::callback_schedule_bridge::__cfw_schedule()", info.schedule)
    return analysistest.end(env)

callback_info_test = analysistest.make(_callback_info_test_impl)

def _cxx_callback_requires_iox2_test_impl(ctx):
    env = analysistest.begin(ctx)
    asserts.expect_failure(env, "iceoryx2 endpoints require iox2 = True")
    return analysistest.end(env)

cxx_callback_requires_iox2_test = analysistest.make(
    _cxx_callback_requires_iox2_test_impl,
    expect_failure = True,
)
