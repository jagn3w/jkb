#!/usr/bin/env bash
# Run the test suite, passing through extra args (e.g. `./scripts/test.sh -p jkb-sync`).
# Defaults to the whole workspace when given no args.
set -euo pipefail

# The toolchain, and the dev container's build-directory pool (cargo-env.sh says which).
# shellcheck source=scripts/cargo-env.sh
source "$(dirname "$0")/cargo-env.sh" "$@"

if [ "$#" -eq 0 ]; then
    cargo test --all
else
    cargo test "$@"
fi
