#!/usr/bin/env bash
# Run the test suite, passing through extra args (e.g. `./scripts/test.sh -p jkb-sync`).
# Defaults to the whole workspace when given no args.
#
# The whole-workspace default is two cargo runs: the unit and integration tests, then the doctests
# through cargo-env.sh's jkb_doctests, which gives them a target directory no other build rewrites
# while they run (its header says why a shared pool fails them). The merge queue's gate runs this
# default.
#
# With arguments they pass through to `cargo test`, except that a doctest runs only through
# jkb_doctests or not at all:
#   - `--doc` among them: `jkb_doctests <args>` (cargo refuses `--doc` beside any other selector).
#   - a target selector (`--lib`, `--tests`, `--all-targets`, …) among them: `cargo test <args>`, as
#     written; none of those runs a doctest.
#   - neither: `cargo test <args> --all-targets`, the selector placed before any `--` so a test-name
#     filter after it still works, and one stderr line says the doctests were skipped. A plain
#     `cargo test -p <crate>` would run that crate's doctests in the shared pool, outside
#     jkb_doctests's lock: the race its header describes. `--all-targets` and not `--lib --bins
#     --tests`: cargo refuses `--lib` for a package with no library (`-p jkb-cli` exited 101), while
#     `--all-targets` takes whatever targets each package has and runs no doctest. The workspace
#     has no benches or examples, so it builds nothing more than those three would.
# Only the args before `--` are scanned, so a filter that reads `--doc` is not a selector.
set -euo pipefail

# The toolchain, and the dev container's build-directory pool (cargo-env.sh says which).
# shellcheck source=scripts/cargo-env.sh
source "$(dirname "$0")/cargo-env.sh" "$@"

if [ "$#" -eq 0 ]; then
    # Both run, and the second's failure is not hidden by the first's: a red unit test must not
    # leave the doctests unreported.
    rc=0
    jkb_trace_cargo test --all --lib --bins --tests || rc=$?
    jkb_doctests --all || rc=$?
    exit "$rc"
fi

# The args split at the first `--`: `before` are cargo's (without `--doc`, which jkb_doctests adds),
# `after` go to the test binaries. `${a[@]+"${a[@]}"}` expands an empty array under `set -u` in the
# bash 3.2 that macOS ships as well.
before=() after=() seen_sep=0 doc=0 selected=0
for a in "$@"; do
    if [ "$seen_sep" = 1 ]; then
        after+=("$a")
        continue
    fi
    case "$a" in
        --) seen_sep=1 ;;
        --doc) doc=1 ;;
        --lib | --bins | --tests | --examples | --benches | --all-targets \
            | --bin | --bin=* | --test | --test=* | --example | --example=* | --bench | --bench=*)
            selected=1; before+=("$a") ;;
        *) before+=("$a") ;;
    esac
done
sep=()
[ "$seen_sep" = 0 ] || sep=(--)

if [ "$doc" = 1 ]; then
    jkb_doctests ${before[@]+"${before[@]}"} ${sep[@]+"${sep[@]}"} ${after[@]+"${after[@]}"}
elif [ "$selected" = 1 ]; then
    jkb_trace_cargo test "$@"
else
    echo "test.sh: doctests skipped; run ./scripts/test.sh ${before[*]+${before[*]} }--doc for them (they build through jkb_doctests, in <pool>/doctests)" >&2
    jkb_trace_cargo test ${before[@]+"${before[@]}"} --all-targets ${sep[@]+"${sep[@]}"} ${after[@]+"${after[@]}"}
fi
