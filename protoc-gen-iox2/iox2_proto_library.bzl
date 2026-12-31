"""
Proto library with generated iox2 from a .proto file.
"""

load("@rules_proto//proto:defs.bzl", "ProtoInfo", "proto_common")
load("//bazel:rust.bzl", "rust_library")

_IOX2_DEPS = [
    "@crates//:iceoryx2",
    "@crates//:iceoryx2-bb-container",
]

def _iox2_proto_library_rule_impl(ctx):
    proto_info = ctx.attr.proto[ProtoInfo]

    # One output file per .proto in the proto_library.
    generated_files = proto_common.declare_generated_files(
        ctx.actions,
        proto_info,
        ".iox2.rs",
    )

    proto_lang_toolchain_info = proto_common.ProtoLangToolchainInfo(
        out_replacement_format_flag = "--iox2_out=%s",
        # Although it's just one file, this allows for an output directory
        output_files = "multiple",
        plugin_format_flag = "--plugin=protoc-gen-iox2=%s",
        plugin = ctx.attr._iox2_plugin[DefaultInfo].files_to_run,
        # No runtime dep during execution since we're not java
        runtime = None,
        provided_proto_sources = [],
        proto_compiler = ctx.attr._protoc[DefaultInfo].files_to_run,
        protoc_opts = [],
        progress_message = "Generating iox2 Rust for %{label}",
        mnemonic = "Iox2GenProto",
    )
    proto_common.compile(
        actions = ctx.actions,
        proto_info = proto_info,
        proto_lang_toolchain_info = proto_lang_toolchain_info,
        generated_files = generated_files,
    )

    # Then write your crate-root .rs and return files, or hand off to rust_library.
    return [DefaultInfo(files = depset(generated_files))]

_iox2_proto_library_rule = rule(
    implementation = _iox2_proto_library_rule_impl,
    attrs = {
        "proto": attr.label(providers = [ProtoInfo], mandatory = True),
        "_iox2_plugin": attr.label(
            executable = True,
            cfg = "exec",
            default = "//protoc-gen-iox2:protoc-gen-iox2",
        ),
        "_protoc": attr.label(
            executable = True,
            cfg = "exec",
            default = "@protobuf//:protoc",
        ),
    },
)

def _iox2_proto_library_impl(name, visibility, proto, **kwargs):
    generated_code_src = name + "_srcs"
    _iox2_proto_library_rule(
        name = generated_code_src,
        proto = proto,
        visibility = visibility,
        **kwargs
    )
    rust_library(
        name = name,
        srcs = [":" + generated_code_src],
        visibility = visibility,
        deps = _IOX2_DEPS,
        **kwargs
    )

iox2_proto_library = macro(
    implementation = _iox2_proto_library_impl,
    attrs = {
        "proto": attr.label(configurable = False, mandatory = True),
    },
    inherit_attrs = "common",
)
