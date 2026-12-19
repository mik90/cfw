"""Helpers for building and running aarch64 binaries under hermetic QEMU."""

load("@rules_qemu//qemu:qemu_binary.bzl", "qemu_binary")
load("@rules_shell//shell:sh_test.bzl", "sh_test")

# musl is statically linked, so QEMU can run the binary without a target sysroot.
ARM_TARGET_PLATFORM = "@rules_rs//rs/platforms:aarch64-unknown-linux-musl"

def qemu_arm_binary(name, binary, testonly = False, **kwargs):
    """Wraps an executable in a hermetic aarch64 QEMU launcher.

    Args:
      name: Name of the wrapper target.
      binary: Executable built for aarch64 and run under QEMU.
      testonly: Whether the wrapper is test-only.
      **kwargs: Extra attributes forwarded to the QEMU binary rule.
    """
    qemu_binary(
        name = name,
        binary = binary,
        target_platform = ARM_TARGET_PLATFORM,
        testonly = testonly,
        **kwargs
    )

def qemu_arm_test(name, binary, **kwargs):
    """Runs a test executable under QEMU as a Bazel test target.

    Args:
      name: Name of the test target.
      binary: Test executable built for aarch64 and run under QEMU.
      **kwargs: Extra attributes forwarded to the shell test rule.
    """
    inner = name + "_bin"
    qemu_binary(
        name = inner,
        binary = binary,
        target_platform = ARM_TARGET_PLATFORM,
        testonly = True,
    )

    tags = list(kwargs.pop("tags", []))
    if "arm" not in tags:
        tags.append("arm")

    sh_test(
        name = name,
        srcs = ["//bazel:qemu_exec_test.sh"],
        args = ["$(rootpath :%s)" % inner],
        data = [":%s" % inner],
        tags = tags,
        **kwargs
    )
