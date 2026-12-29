#!/usr/bin/env bash
# Run the whole test suite and print the per-binary counts plus a grand total of
# non-doc tests (handy for keeping the count in CLAUDE.md accurate).
set -euo pipefail

# The toolchain, and the dev container's build-directory pool (cargo-env.sh says which).
# shellcheck source=scripts/cargo-env.sh
source "$(dirname "$0")/cargo-env.sh" "$@"

# No doctests: they are not counted, and in a shared build pool they are the one run another
# worktree's build can break (cargo-env.sh's jkb_doctests).
jkb_trace_cargo test --all --lib --bins --tests 2>&1 \
    | grep -E "Running|test result: ok" \
    | awk '
        /Running/ { name=$0 }
        /test result: ok/ {
            n=$4; total+=n;
            if (n+0 > 0) print n, "\t", name;
        }
        END { print "----"; print total, "\ttotal non-doc tests" }'
