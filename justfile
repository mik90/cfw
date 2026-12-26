set positional-arguments

lint:
    #!/usr/bin/env bash
    set -euo pipefail
    export RUSTFLAGS="-D warnings"
    cargo check --workspace --all-targets --all-features
    cargo clippy --fix --workspace --all-targets --all-features --allow-dirty --allow-staged
    cargo fmt

test *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    export RUSTFLAGS="-D warnings"
    cargo nextest run --all-features "$@"

miri *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    export RUSTFLAGS="-D warnings"
    # Won't work with cxx since miri can't handle ffi
    cargo +nightly miri nextest run --all-features "$@"

miri-arm *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    export RUSTFLAGS="-D warnings"
    # Won't work with cxx since miri can't handle ffi
    cargo +nightly miri nextest run --target aarch64-unknown-linux-gnu --all-features "$@"

no-default-features:
    #!/usr/bin/env bash
    set -euo pipefail
    export RUSTFLAGS="-D warnings"
    # Check packages one at a time. A workspace-wide check unifies features
    # across siblings, which can silently re-enable the defaults we're testing without.
    for package in $(cargo metadata --no-deps --format-version 1 | jq -r '.packages[].name'); do
        cargo check --quiet --no-default-features -p "$package"
    done

coverage *flags:
    #!/usr/bin/env bash
    # Doctest coverage (--doctests/--doc) and branch coverage (--branch) are
    # unstable cargo-llvm-cov/rustc features that require nightly, so they are
    # not enabled here. To run them manually:
    #   cargo +nightly llvm-cov --doctests
    #   cargo +nightly llvm-cov --branch
    set -euo pipefail
    export RUSTFLAGS="-D warnings"
    cargo llvm-cov clean --workspace
    cargo llvm-cov nextest --workspace --all-features --no-report "$@"
    cargo llvm-cov report
    cargo llvm-cov report --html
    cargo llvm-cov report --lcov --output-path target/llvm-cov/lcov.info

bazel-lint:
    #!/usr/bin/env bash
    set -euo pipefail
    buildifier -r --lint=fix .
    buildifier -r -mode=check --lint=warn .

bazel-test *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    bazel test --test_tag_filters=-arm //... "$@"

# Runs the aarch64 QEMU test suite.
bazel-arm-test *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    bazel test --test_tag_filters=arm //... "$@"

# Avoids tests tagged as slow. I have better tagging in bazel than cargo.
bazel-miri *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    bazel test --test_tag_filters=-slow //:miri "$@"

bazel-miri-full *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    bazel test //:miri "$@"

cxx-compile-commands:
    bazel run @wolfd_bazel_compile_commands//:generate_compile_commands -- //...

# Configures VS Code rust-analyzer for Bazel builds.
rust-analyzer-bazel:
    bazel run @rules_rust//tools/rust_analyzer:setup -- vscode

# Removes the Bazel rust-analyzer setup so VS Code falls back to Cargo.
rust-analyzer-cargo:
    #!/usr/bin/env bash
    set -euo pipefail
    rm -rf .vscode/.rules_rust_analyzer
    rm -f rust-project.json
    if [[ -f .vscode/settings.json ]]; then
        tmp=".vscode/settings.json.tmp"
        trap 'rm -f "$tmp"' EXIT
        had_newline=0
        if [[ "$(tail -c 1 .vscode/settings.json | wc -l)" -eq 1 ]]; then
            had_newline=1
        fi
        jq --indent 4 '
            del(
                ."rust-analyzer.workspace.discoverConfig",
                ."rust-analyzer.server.path",
                ."rust-analyzer.procMacro.server",
                ."rust-analyzer.rustfmt.overrideCommand",
                ."rust-analyzer.check.overrideCommand"
            )
            | if .["files.watcherExclude"] then del(.["files.watcherExclude"]["**/bazel-*/**"]) else . end
            | if .["files.watcherExclude"] == {} then del(.["files.watcherExclude"]) else . end
            | if .["search.exclude"] then del(.["search.exclude"]["**/bazel-*/**"]) else . end
            | if .["search.exclude"] == {} then del(.["search.exclude"]) else . end
        ' .vscode/settings.json > "$tmp"
        if [[ "$had_newline" -eq 0 ]]; then
            truncate -s -1 "$tmp"
        fi
        if ! cmp -s "$tmp" .vscode/settings.json; then
            mv "$tmp" .vscode/settings.json
        else
            rm -f "$tmp"
        fi
        trap - EXIT
    fi

cxx-format:
    #!/usr/bin/env bash
    set -euo pipefail
    git ls-files -z --cached --others --exclude-standard -- '*.cpp' '*.hpp' '*.cc' '*.h' \
        | xargs -0 --no-run-if-empty clang-format -i

cxx-format-check:
    #!/usr/bin/env bash
    set -euo pipefail
    git ls-files -z --cached --others --exclude-standard -- '*.cpp' '*.hpp' '*.cc' '*.h' \
        | xargs -0 --no-run-if-empty clang-format --dry-run --Werror

cxx-tidy:
    #!/usr/bin/env bash
    set -euo pipefail
    mapfile -t targets < <(bazel query 'kind("cc_.*", //...) except attr(tags, "manual", //...)')
    bazel build --config=cxx-lint "${targets[@]}"

cxx-check: cxx-format-check cxx-tidy

no-std:
    cargo check -p base -p callback --no-default-features --target thumbv7em-none-eabihf

# Little bit of everything
mini-ci: lint bazel-lint test bazel-test bazel-miri no-std no-default-features cxx-format cxx-format-check cxx-check
