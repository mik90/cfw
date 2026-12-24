"""Shared helpers for generating Rust source from Starlark rules."""

load("//bazel:settings.bzl", "FormatGeneratedRustInfo")

_RUST_TOOLCHAIN = Label("@rules_rust//rust:toolchain_type")
_RUSTFMT_TOOLCHAIN = Label("@rules_rust//rust/rustfmt:toolchain_type")
_FORMAT_GENERATED_RUST = Label("//bazel:format_generated_rust")

RUST_SOURCE_TOOLCHAINS = [
    _RUST_TOOLCHAIN,
    _RUSTFMT_TOOLCHAIN,
]

def rust_source_attrs(attrs):
    """Adds the generated-source formatting setting to a rule's attrs."""
    attrs = dict(attrs)
    attrs["_format_generated_rust"] = attr.label(default = _FORMAT_GENERATED_RUST)
    return attrs

def render_rust_source(ctx, content, edition = "2024"):
    """Writes generated Rust source, formatting it with the Bazel toolchain.

    Args:
      ctx: Rule context.
      content: Rust source text to write.
      edition: Rust edition passed to rustfmt.

    Returns:
      The declared formatted `.rs` file.
    """
    output = ctx.actions.declare_file(ctx.label.name + ".rs")
    if not ctx.attr._format_generated_rust[FormatGeneratedRustInfo].value:
        ctx.actions.write(output, content)
        return output

    unformatted = ctx.actions.declare_file(ctx.label.name + ".unformatted.rs")
    ctx.actions.write(unformatted, content)

    rust = ctx.toolchains[_RUST_TOOLCHAIN]
    rustfmt = ctx.toolchains[_RUSTFMT_TOOLCHAIN]

    args = ctx.actions.args()
    args.add("--stdout-file", output)
    args.add("--")
    args.add(rustfmt.rustfmt)
    args.add("--quiet")
    args.add("--edition", edition)
    args.add("--emit", "stdout")
    args.add(unformatted)

    ctx.actions.run(
        executable = rust.process_wrapper,
        inputs = [unformatted],
        outputs = [output],
        tools = [rustfmt.all_files],
        arguments = [args],
        mnemonic = "RustfmtGenerated",
        progress_message = "Formatting generated Rust for %{label}",
        toolchain = _RUSTFMT_TOOLCHAIN,
    )
    return output

def rust_upper_camel_case(name):
    """Converts a Bazel target name into an upper-camel Rust identifier."""
    parts = [part for part in name.replace("-", "_").split("_") if part]
    return "".join([part[:1].upper() + part[1:] for part in parts])

def rust_bool_literal(value):
    """Renders a Starlark bool as a Rust bool literal."""
    return "true" if value else "false"

def rust_string_literal(value):
    """Renders a Starlark string as a Rust string literal.

    Args:
      value: String to escape and quote.

    Returns:
      A quoted Rust string literal.
    """
    escaped = value.replace("\\", "\\\\")
    escaped = escaped.replace('"', '\\"')
    escaped = escaped.replace("\n", "\\n")
    escaped = escaped.replace("\r", "\\r")
    escaped = escaped.replace("\t", "\\t")
    return '"%s"' % escaped

def rust_string_list_literal(values):
    """Renders a sequence of Starlark strings as Rust string literal elements."""
    return ", ".join([rust_string_literal(value) for value in values])

def rust_endpoint_lines(endpoint, type_expr, input, forwarded_module = None):
    """Renders the fields for one endpoint in a generated Rust struct literal.

    Args:
      endpoint: Endpoint info provider.
      type_expr: Complete Rust type for the endpoint wrapper, including payload.
      input: True for a subscriber, False for a publisher.
      forwarded_module: Module containing forwarded Message/Sources types, or
        None when the endpoint does not support forwarding.

    Returns:
      A list of source lines for the endpoint and its enclosing braces.
    """
    lines = [
        "        %s: %s {" % (endpoint.field, type_expr),
    ]
    if not endpoint.repeated:
        lines.append("            channel: %s," % rust_string_literal(endpoint.channel_name))
    if input or endpoint.kind != "iox2_notifier":
        lines.append("            capacity: %d," % endpoint.capacity)
    if input:
        if endpoint.kind in ["required_span", "iox2_required_span"]:
            lines.append("            min_count: %d," % endpoint.min_count)
        if not endpoint.kind.startswith("iox2_"):
            lines.append("            trigger: %s," % rust_bool_literal(endpoint.trigger))
        if endpoint.kind != "iox2_event":
            lines.append(
                "            keep_across_runs: %s," % rust_bool_literal(endpoint.keep_across_runs),
            )
    if endpoint.forwarded:
        if forwarded_module == None:
            fail("forwarded endpoint '%s' requires a forwarded module" % endpoint.field)
        lines.extend([
            "            forwarded_message: %s::%s::Message," % (
                forwarded_module,
                endpoint.field,
            ),
            "            forwarded_sources: %s::%s::Sources," % (
                forwarded_module,
                endpoint.field,
            ),
        ])
    if input:
        if endpoint.forwardable:
            lines.append("            forwardable: true,")
    elif endpoint.forwards:
        mappings = ", ".join([
            "%s: %s" % (source, target)
            for source, target in sorted(endpoint.forwards.items())
        ])
        lines.append("            forwards: { %s }," % mappings)
    lines.append("        },")
    return lines
