#!/usr/bin/env bash
# Format the tree, then run the fast tier of the gate (`scripts/check.sh --fast`). One command so it
# can be allowlisted without chaining. Use during development; commit only when it's green.
#
#   ./scripts/fix.sh [--base <ref>]   rustfmt (write), then `check.sh --fast [--base <ref>]`
#
# It takes only `--base`, which it hands to the fast tier, and REFUSES anything else (exit 2). It
# used to take no arguments and drop whatever it was given, then run the FULL gate: so
# `./scripts/fix.sh -p jkb-cli`, which reads like a one-crate check, ran every step, including the
# `--all-features` clippy that cannot finish in the sandbox. The full gate is `./scripts/check.sh`.
set -euo pipefail

usage() {
    cat <<'USAGE'
usage: scripts/fix.sh [--base <ref>]   rustfmt (write), then the fast tier: check.sh --fast [--base <ref>]
       scripts/fix.sh -h | --help
The full gate is scripts/check.sh, with no arguments.
USAGE
}

check_args=(--fast)
while [ "$#" -gt 0 ]; do
    case "$1" in
        --base)
            if [ "$#" -lt 2 ]; then
                echo "fix.sh: --base needs a ref" >&2
                usage >&2
                exit 2
            fi
            check_args+=(--base "$2")
            shift ;;
        --base=*) check_args+=("$1") ;;
        -h | --help) usage; exit 0 ;;
        *)
            echo "fix.sh: unknown argument '$1' (it is not passed to cargo)" >&2
            usage >&2
            exit 2 ;;
    esac
    shift
done

# The toolchain, and the dev container's build-directory pool (cargo-env.sh says which). Sourced
# with NO arguments, as check.sh does: --base is not a cargo argument.
# shellcheck source=scripts/cargo-env.sh
source "$(dirname "$0")/cargo-env.sh"

echo "==> rustfmt (write)"
cargo fmt --all

# exec runs no EXIT trap: close this run's agent-tracing span first (cargo-pool.sh).
jkb_trace_end 0 || true
exec "$(dirname "$0")/check.sh" "${check_args[@]}"
