#!/usr/bin/env bash
# Run clippy (warnings-as-errors) across all targets/features. Pass through extra
# args, e.g. `./scripts/clippy.sh -p jkb-sync`. Separate from check.sh so a single
# crate can be linted quickly during development.
set -euo pipefail

# The toolchain, and the dev container's build-directory pool (cargo-env.sh says which).
# shellcheck source=scripts/cargo-env.sh
source "$(dirname "$0")/cargo-env.sh" "$@"

jkb_trace_cargo clippy --all-targets --all-features "$@" -- -D warnings
