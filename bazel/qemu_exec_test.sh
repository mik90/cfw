#!/usr/bin/env bash
# Runs the QEMU launcher passed as the first argument and forwards its exit code.
set -euo pipefail

exec "$@"
