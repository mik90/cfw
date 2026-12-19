"""Linter aspects configured for cfw."""

load("@aspect_rules_lint//lint:clang_tidy.bzl", "lint_clang_tidy_aspect")

clang_tidy = lint_clang_tidy_aspect(
    binary = Label("//tools/lint:clang-tidy"),
    global_config = [Label("//:.clang-tidy")],
    rule_kinds = ["cc_binary", "cc_library", "cc_test"],
)
