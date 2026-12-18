#!/usr/bin/env bash
# Build, passing through extra args (e.g. `./scripts/build.sh -p jkb-cli`).
# Defaults to the whole workspace when given no args.
set -euo pipefail

# The toolchain, and the dev container's build-directory pool (cargo-env.sh says which).
# shellcheck source=scripts/cargo-env.sh
source "$(dirname "$0")/cargo-env.sh" "$@"

if [ "$#" -eq 0 ]; then
    cargo build --all
else
    cargo build "$@"
fi
