#!/usr/bin/env bash
# Format the tree, then run every gate (scripts/check.sh). One command so it can be
# allowlisted without chaining. Use during development; commit only when it's green.
set -euo pipefail

# The toolchain, and the dev container's build-directory pool (cargo-env.sh says which).
# shellcheck source=scripts/cargo-env.sh
source "$(dirname "$0")/cargo-env.sh" "$@"

echo "==> rustfmt (write)"
cargo fmt --all

exec "$(dirname "$0")/check.sh"
