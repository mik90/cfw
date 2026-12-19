"""Shared helpers for Bazel rules."""

def no_lint_library(kwargs):
    """Adds the no-lint tag to kwargs without mutating the input.

    Args:
      kwargs: Keyword arguments forwarded to a bazel target.

    Returns:
      A copy of kwargs whose tags list contains "no-lint" exactly once.
    """
    result = dict(kwargs)
    tags = list(result.get("tags", []))
    if "no-lint" not in tags:
        tags.append("no-lint")
    result["tags"] = tags
    return result
