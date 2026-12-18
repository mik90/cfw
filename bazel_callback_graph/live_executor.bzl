"""Generate a live-executor binary from one or more cfw pools."""

load(
    "//bazel:rust.bzl",
    "RUST_SOURCE_TOOLCHAINS",
    "render_rust_source",
    "rust_binary",
    "rust_source_attrs",
)
load("//bazel_callback_graph:pools.bzl", "CfwPoolInfo")

def _info_label(label):
    label = str(label)
    package, target = label.rsplit(":", 1)
    return package + ":" + target + "_info"

def _application_src_impl(ctx):
    pools = [pool[CfwPoolInfo] for pool in ctx.attr.pools]
    if not pools:
        fail("live application '%s' requires at least one pool" % ctx.label.name)

    lines = [
        "fn main() -> ::core::result::Result<(), ::std::boxed::Box<dyn ::std::error::Error>> {",
        "    let mut app = ::callback_graph::ApplicationBuilder::new();",
        "    let mut pools = ::callback_graph::ThreadPoolConfigList::new();",
    ]
    for index, pool in enumerate(pools):
        lines.append(
            "    let pool_%d = pools.add_pool(::callback_graph::ThreadPoolConfig::new(::%s::THREADS));" %
            (index, pool.crate_name),
        )
        lines.append("    ::%s::add_to(&mut app, pool_%d);" % (pool.crate_name, index))
    lines.extend([
        "    let storage = app.plan()?.allocate()?;",
        "    let graph = storage.build()?;",
        "    ::live_executor::LiveExecutor::new_multi_pool(",
        "        pools,",
        "        graph,",
        "    )?.run()?;",
        "    Ok(())",
        "}",
        "",
    ])

    output = render_rust_source(ctx, "\n".join(lines))
    return [DefaultInfo(files = depset([output]))]

_application_src = rule(
    implementation = _application_src_impl,
    attrs = rust_source_attrs({
        "pools": attr.label_list(
            mandatory = True,
            providers = [CfwPoolInfo],
        ),
    }),
    toolchains = RUST_SOURCE_TOOLCHAINS,
)

def _live_application_impl(name, visibility, pools, **kwargs):
    if not pools:
        fail("live application '%s' requires at least one pool" % name)
    _application_src(
        name = name + "_src",
        pools = [_info_label(pool) for pool in pools],
    )
    rust_binary(
        name = name,
        srcs = [":" + name + "_src"],
        deps = pools + [
            "//live_executor:live_executor",
            "//callback_graph:callback_graph",
        ],
        visibility = visibility,
        **kwargs
    )

cfw_live_application = macro(
    attrs = {
        "pools": attr.label_list(
            mandatory = True,
            configurable = False,
            doc = "Pool targets produced by cfw_pool().",
        ),
    },
    implementation = _live_application_impl,
    inherit_attrs = "common",
)
