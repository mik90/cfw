"""Compose cfw callbacks into a scheduling pool."""

load(
    "//bazel:rust.bzl",
    "rust_library",
    "rust_test",
)
load("//bazel_callback_graph:callback.bzl", "CfwCallbackInfo")
load("//bazel_callback_graph:labels.bzl", "related_label")
load(
    "//bazel_callback_graph:rust_codegen.bzl",
    "RUST_SOURCE_TOOLCHAINS",
    "render_rust_source",
    "rust_source_attrs",
    "rust_string_list_literal",
    "rust_string_literal",
)

CfwPoolInfo = provider(
    doc = "A cfw scheduling pool.",
    fields = {
        "crate_name": "Rust library crate that exposes add_to and THREADS.",
        "callbacks": "Callbacks that will be executed in the pool.",
        "threads": "Number of executor workers for this pool.",
    },
)

def _absolute_type(rust_type):
    if rust_type.startswith("::"):
        return rust_type
    return "::" + rust_type

def _pool_src_impl(ctx):
    callbacks = [callback[CfwCallbackInfo] for callback in ctx.attr.callbacks]
    names = [callback.callback_name for callback in callbacks]
    seen = {}
    for name in names:
        if name in seen:
            fail("duplicate callback name '%s' in pool '%s'" % (name, ctx.label.name))
        seen[name] = True

    lines = [
        "pub const THREADS: ::core::num::NonZeroUsize = ::core::num::NonZeroUsize::new(%d).expect(\"Compile-time panic is a compile error\");" % ctx.attr.threads,
        "",
        "pub fn add_to(app: &mut ::callback_graph::ApplicationBuilder, pool_index: ::callback_graph::PoolIndex) {",
    ]
    for callback in callbacks:
        lines.extend([
            "    app.add_callback(",
            "        %s," % rust_string_literal(callback.callback_name),
            "        <%s as ::core::default::Default>::default()," % _absolute_type(callback.rust_type),
            "    )",
            "    .schedule((%s).in_pool(pool_index))" % callback.schedule,
        ])
        overrides = []
        for field, channel in callback.input_channels.items():
            overrides.append("        .input_channel(%s, %s)" % (
                rust_string_literal(field),
                rust_string_literal(channel),
            ))
        for field, channels in callback.input_channel_lists.items():
            overrides.append(
                "        .input_channels(%s, [%s])" % (
                    rust_string_literal(field),
                    rust_string_list_literal(channels),
                ),
            )
        for field, channel in callback.output_channels.items():
            overrides.append("        .output_channel(%s, %s)" % (
                rust_string_literal(field),
                rust_string_literal(channel),
            ))
        for field, channels in callback.output_channel_lists.items():
            overrides.append(
                "        .output_channels(%s, [%s])" % (
                    rust_string_literal(field),
                    rust_string_list_literal(channels),
                ),
            )
        if overrides:
            lines.extend(overrides)
        lines[-1] += ";"
    lines.extend([
        "}",
        "",
        "#[cfg(test)]",
        "mod tests {",
        "    #[test]",
        "    fn wiring_builds() {",
        "        let mut app = ::callback_graph::ApplicationBuilder::new();",
        "        super::add_to(&mut app, ::callback_graph::PoolIndex::new(0));",
        "        app.plan().unwrap();",
        "    }",
        "}",
        "",
    ])

    output = render_rust_source(ctx, "\n".join(lines))
    return [
        DefaultInfo(files = depset([output])),
        CfwPoolInfo(
            crate_name = ctx.attr.crate_name,
            callbacks = callbacks,
            threads = ctx.attr.threads,
        ),
    ]

_pool_src = rule(
    implementation = _pool_src_impl,
    attrs = rust_source_attrs({
        "crate_name": attr.string(mandatory = True),
        "callbacks": attr.label_list(
            mandatory = True,
            providers = [CfwCallbackInfo],
        ),
        "threads": attr.int(mandatory = True),
    }),
    toolchains = RUST_SOURCE_TOOLCHAINS,
)

def _pool_impl(name, visibility, callbacks, threads, deps, **kwargs):
    if threads < 1:
        fail("pool '%s' must have at least one thread" % name)
    crate_name = name.replace("-", "_")
    pool_deps = deps + [related_label(callback, "_schedule_bridge") for callback in callbacks] + ["//callback_graph:callback_graph"]
    _pool_src(
        name = name + "_info",
        crate_name = crate_name,
        callbacks = callbacks,
        threads = threads,
        visibility = visibility,
    )
    rust_library(
        name = name,
        srcs = [":" + name + "_info"],
        deps = pool_deps,
        visibility = visibility,
        **kwargs
    )
    rust_test(
        name = name + "_test",
        srcs = [":" + name + "_info"],
        deps = pool_deps,
        visibility = visibility,
        **kwargs
    )

cfw_pool = macro(
    attrs = {
        "callbacks": attr.label_list(
            mandatory = True,
            providers = [CfwCallbackInfo],
            configurable = False,
            doc = "Callback targets produced by cfw_callback().",
        ),
        "threads": attr.int(
            default = 1,
            configurable = False,
            doc = "Number of executor workers for this pool.",
        ),
        "deps": attr.label_list(
            default = [],
            doc = "Rust crates that define the callback types.",
        ),
    },
    implementation = _pool_impl,
    inherit_attrs = "common",
)
