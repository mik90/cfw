"""Bazel helpers for cxx bridges."""

load("@bazel_skylib//rules:run_binary.bzl", "run_binary")
load("@rules_cc//cc:defs.bzl", "cc_library")
load("//bazel:common.bzl", "no_lint_library")

def include_kwargs(include_prefix):
    """Builds cc_library kwargs for an optional include prefix.

    Args:
      include_prefix: Prefix added to virtual include paths, or an empty string to omit it.

    Returns:
      A dictionary with include_prefix set, or an empty dictionary when no prefix is given.
    """
    if not include_prefix:
        return {}
    return {"include_prefix": include_prefix}

def _cxx_bridge_library(name, source, header, include_prefix, deps, **kwargs):
    cc_library(
        name = "%s/include" % name,
        hdrs = [header],
        deps = ["@cxx.rs//:core"],
        **include_kwargs(include_prefix)
    )
    cc_library(
        name = name,
        srcs = [source],
        deps = deps + [
            ":%s/include" % name,
            "//bazel:cxx_runtime",
        ],
        **no_lint_library(kwargs)
    )

def rust_cxx_bridge(name, src, deps = [], include_prefix = "", **kwargs):
    """Generates and compiles the C++ side of a literal `#[cxx::bridge]`.

    Args:
      name: Name of the generated `cc_library`.
      src: Rust source file containing the bridge.
      deps: Additional C++ dependencies for the generated bridge.
      include_prefix: Optional crate-name prefix for the generated header.
      **kwargs: Forwarded to the generated `cc_library`.
    """
    header = src + ".h"
    source = src + ".cc"

    native.alias(
        name = "%s/header" % name,
        actual = header,
    )

    run_binary(
        name = "%s/generated" % name,
        srcs = [src],
        outs = [
            header,
            source,
        ],
        args = [
            "$(location %s)" % src,
            "-o",
            "$(location %s)" % header,
            "-o",
            "$(location %s)" % source,
        ],
        tool = "@cxx.rs//:codegen",
    )

    _cxx_bridge_library(name, source, header, include_prefix, deps, **kwargs)
