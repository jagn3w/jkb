#!/usr/bin/env bash
# The gates we hold the codebase to, in two tiers (docs/foundation.md, "Cargo goes through the
# wrappers"):
#
#   ./scripts/check.sh                       the FULL gate: every step below. `jkb task land` runs
#                                            it, the operator runs it before a PR, and CI runs the
#                                            same steps in its own jobs.
#   ./scripts/check.sh --fast [--base <ref>] the FAST tier: only what the change since its
#                                            merge-base with <ref> can reach. An implementer runs it
#                                            before review, and the reviewer on the branch.
#
# <ref> is `--base`, else JKB_CHECK_BASE, else `main`. Any other argument is refused (exit 2): this
# script once took no arguments and silently ignored them, so `check.sh -p jkb-core` ran the whole
# gate while reading like a one-crate check.
#
# Both tiers run EVERY step and report each one (PASS, FAIL or SKIP, with its time) in a summary,
# then exit 1 if any step failed. The runner is lib.sh's gate_step.
set -euo pipefail

usage() {
    cat <<'USAGE'
usage: scripts/check.sh                        the full gate
       scripts/check.sh --fast [--base <ref>]  the fast pre-review tier: what the change since
                                               the merge-base with <ref> (default: $JKB_CHECK_BASE,
                                               else main) can reach
       scripts/check.sh -h | --help
USAGE
}

mode=full
base_ref=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --fast) mode=fast ;;
        --base)
            if [ "$#" -lt 2 ]; then
                echo "check.sh: --base needs a ref" >&2
                usage >&2
                exit 2
            fi
            base_ref="$2"
            shift ;;
        --base=*) base_ref="${1#--base=}" ;;
        -h | --help) usage; exit 0 ;;
        *)
            echo "check.sh: unknown argument '$1'" >&2
            usage >&2
            exit 2 ;;
    esac
    shift
done
if [ "$mode" = full ] && [ -n "$base_ref" ]; then
    echo "check.sh: --base only means something with --fast; the full gate checks everything" >&2
    usage >&2
    exit 2
fi

# shellcheck source=scripts/lib.sh
. "$(dirname "$0")/lib.sh"

# THE SCOPE, as a plan, when `jkb check run` or `jkb check reuse` asks for one (lib.sh's gate_plan_to):
# $JKB_CHECK_PLAN names the file, and $JKB_CHECK_PLAN_ONLY=1 makes this run write it and nothing else.
# Read HERE, before the toolchain below, because a plan-only run is a read: `jkb check reuse` runs it
# in a reviewer's checkout. cargo-env.sh ends in the build pool's guard, which picks a pool, writes
# this checkout's lease on it (displacing the warm lease of the checkout that built there), may clean
# a pool over its budget, waits up to $JKB_POOL_WAIT_SECS when every pool is busy, and refuses below
# the disk floor. A plan-only run touches none of that: it sources only the toolchain (`cargo
# metadata --offline` is all it runs) and the pool's definitions, never its guard or its trace span.
# Unset after, so no step's child writes into the plan.
plan_file="${JKB_CHECK_PLAN:-}"
plan_only="${JKB_CHECK_PLAN_ONLY:-}"
unset JKB_CHECK_PLAN JKB_CHECK_PLAN_ONLY
if [ -n "$plan_only" ] && [ -z "$plan_file" ]; then
    echo "check.sh: JKB_CHECK_PLAN_ONLY is set but JKB_CHECK_PLAN names no file to write the plan to" >&2
    exit 2
fi

# The toolchain, the same way every other cargo wrapper here gets it. THIS SCRIPT DID NOT, and it is
# the one CLAUDE.md names as the gate: in a non-interactive shell — an agent's, a hook's, a `sh -c` —
# `cargo` is not on PATH, so it exited 127 at its first cargo line and NOTHING after the shell-syntax
# step ran. Measured: two review rounds were reported green over a `clippy -D warnings` that was
# already failing, which is precisely the "a header followed by nothing reads exactly like a gate
# that ran" failure the comments here were written to prevent.
#
# cargo-env.sh sources `~/.cargo/env` only when present (CI images install rust system-wide), and
# holds a dev-container build to the shared build-directory pool. It is sourced with NO arguments:
# the tier flags are not cargo arguments, and the pool guard must not read them.
if [ -n "$plan_only" ]; then
    if [ -f "$HOME/.cargo/env" ]; then
        # shellcheck disable=SC1091
        . "$HOME/.cargo/env"
    fi
    # Definitions only (jkb_trace_end, which the EXIT trap below calls, is a no-op with no span open).
    # shellcheck source=scripts/cargo-pool.sh
    . "$(dirname "$0")/cargo-pool.sh" || exit 2
else
    # shellcheck source=scripts/cargo-env.sh
    source "$(dirname "$0")/cargo-env.sh"
fi

root="$(cd "$(dirname "$0")/.." && pwd)"

# THE GATE'S OWN COPY OF jkb. The docs check, the shell tests and the ui's yjs-wire test all run the
# jkb the build step makes, and its uplifted path, <target>/debug/jkb, is overwritten by every
# worktree that builds into the same shared pool directory: another agent's build could replace it
# in the middle of this run, and the later steps would then judge a different tree. So the build step
# copies it straight away into a directory private to this run, removed on exit, and JKB_CHECK_BIN
# names the copy. JKB_CHECK_BIN is a name only this gate sets: the shell tests must not adopt an
# ambient JKB_BIN built from some other checkout. JKB_REQUIRE_BUILT_JKB makes a missing binary a
# failure there.
#
# The same private directory holds the run's ledger (lib.sh's gate_init), which every step records
# into, whatever process it runs in.
gate_run_dir="$(mktemp -d)"
# Replaces cargo-env.sh's EXIT trap, so it closes the agent-tracing span itself.
trap 'check_rc=$?; rm -rf "$gate_run_dir"; jkb_trace_end "$check_rc"' EXIT
gate_init "$gate_run_dir"
if [ -n "$plan_file" ]; then
    gate_plan_to "$plan_file" ${plan_only:+only}
fi
JKB_CHECK_BIN="$gate_run_dir/jkb"
JKB_REQUIRE_BUILT_JKB=1
export JKB_CHECK_BIN JKB_REQUIRE_BUILT_JKB

# --- what the fast tier covers ---------------------------------------------------------------------
# changed: every path the change touches since the merge-base. crates: the workspace crates it
# reaches (the ones holding a changed path or reading one, as crates/fast-tier-inputs declares,
# every crate depending on those, and the crates whose tests scan every crate), `ALL` (a build input
# every crate compiles from, or a selection that cannot be trusted), or nothing.
# container_inputs: what the container and self-test group reads (lib.sh's gate_container_inputs).
container_inputs=()
while IFS= read -r p; do
    [ -n "$p" ] && container_inputs+=("$p")
done <<<"$(gate_container_inputs "$root")"
changed=()
crates=""
if [ "$mode" = fast ]; then
    ref="${base_ref:-${JKB_CHECK_BASE:-main}}"
    if ! base_commit="$(gate_base "$root" "$ref")"; then
        exit 2
    fi
    echo "==> fast tier: the change since $ref (merge-base $base_commit)"
    if ! changed_list="$(gate_changed_paths "$root" "$base_commit")"; then
        echo "check.sh: could not list what changed since $base_commit" >&2
        exit 2
    fi
    while IFS= read -r p; do
        [ -n "$p" ] && changed+=("$p")
    done <<<"$changed_list"
    echo "   ${#changed[@]} changed path(s)"
    echo "   crates this change reaches:"
    if metadata="$(cargo metadata --no-deps --format-version 1 --offline 2>/dev/null)"; then
        crates="$(gate_affected_crates ${changed[@]+"${changed[@]}"} <<<"$metadata")"
    else
        echo "   cargo metadata failed: every crate treated as affected"
        crates=ALL
    fi
    [ -n "$crates" ] || echo "   (none)"
    [ "$crates" != ALL ] || echo "   ALL"
fi

# changed_paths_under <prefix>… — the fast tier's changed paths that are <prefix> itself or under it
# (a trailing `/` on <prefix> is optional), one per line.
changed_paths_under() {
    local p prefix
    for p in ${changed[@]+"${changed[@]}"}; do
        for prefix in "$@"; do
            prefix="${prefix%/}"
            case "$p" in "$prefix" | "$prefix"/*) printf '%s\n' "$p"; break ;; esac
        done
    done
}

# changed_under <prefix>… — whether the fast tier's change touches <prefix> itself or a path under it.
changed_under() {
    [ -n "$(changed_paths_under "$@")" ]
}

# phrase_changed_under <prefix>… — gate_paths_phrase of the changed paths under <prefix>: what a scope
# function prints for why the change needs its step.
phrase_changed_under() {
    local p hits=()
    while IFS= read -r p; do
        [ -n "$p" ] && hits+=("$p")
    done <<<"$(changed_paths_under "$@")"
    gate_paths_phrase ${hits[@]+"${hits[@]}"}
}

# phrase_crate_paths — the changed paths that reach a crate: those under crates/, the build inputs
# (lib.sh's _GATE_BUILD_INPUTS), and those crates/fast-tier-inputs names (every path outside crates/
# and the prefixes no crate reads when that file cannot be read, as the selection then treats them).
phrase_crate_paths() {
    local p input owners reach hits=() list="${GATE_CRATE_INPUTS:-$root/crates/fast-tier-inputs}"
    for p in ${changed[@]+"${changed[@]}"}; do
        reach=""
        case "$p" in crates/*) reach=1 ;; esac
        for input in $_GATE_BUILD_INPUTS; do
            ! _gate_input_covers "$input" "$p" || reach=1
        done
        for input in $_GATE_UNREAD_BY_CRATES; do
            case "$p" in "$input"*) continue 2 ;; esac
        done
        if [ -z "$reach" ] && { ! owners="$(gate_crate_input_owners "$list" "$p")" || [ -n "$owners" ]; }; then
            reach=1
        fi
        [ -z "$reach" ] || hits+=("$p")
    done
    gate_paths_phrase ${hits[@]+"${hits[@]}"}
}

# The cargo package selection for the fast tier's clippy and tests.
pkg_args=()
if [ "$crates" = ALL ]; then
    pkg_args=(--workspace)
elif [ -n "$crates" ]; then
    while IFS= read -r c; do
        pkg_args+=(-p "$c")
    done <<<"$crates"
fi

# --- the steps -----------------------------------------------------------------------------------
# Each is a function run by gate_step in a subshell under `set -euo pipefail`. gate_skip ends a step
# with a named reason: a skip is said out loud, never silence.
#
# WHAT THE CHANGE REACHES is decided apart from the step, by its `scope_*` function (gate_step
# --scope), so the scope can be written as a plan without running anything (lib.sh's gate_plan_to).
# A scope function skips the step when the fast tier's change does not need it, and otherwise prints
# which changed paths do. What the MACHINE lacks (pnpm, jq, swiftc) stays a skip inside the step: it
# is a fact about where the check ran, not about the change.

# Parse every shell file in the repo before running anything. NOTHING executes setup.sh, so a
# control-flow edit there reached the gate unchecked — and setup.sh is what the post-merge hook runs
# unattended after a pull. The same is true of the PreToolUse hooks, and there it is sharper: bash
# exits 2 on a syntax error, and a PreToolUse hook exiting 2 reads as DENY, so a broken hook does not
# fail open the way its header promises — it blocks every Bash tool call for everyone after a pull.
# First, because it needs no toolchain and takes a second. The list and the loop both live in
# lib.sh, so CI runs this exact code rather than a second hand-written copy of it.
step_shell_syntax() {
    check_shell_syntax "$root"
}

# PERSONAL IDENTIFIERS. The repository is public, and an email, a home path or a machine name
# committed once is published for good. scripts/scrub-scan.sh scans the working tree's tracked files,
# and the message and added lines of every commit since the merge-base with the tier's base
# (`--base`, else JKB_CHECK_BASE, else main) — a value added in one commit and removed in a later one
# is published by the history though the tree is clean — with the structural rules and, where the
# machine has one, the operator's denylist. In both tiers and unscoped: it takes about two seconds, and a value can arrive
# in any file. It never prints a matched value, so its output can be quoted anywhere.
#
# Its reach is the commits it scans, by full id. Reuse is keyed on the tree, and this step reads
# history the tree does not fix: a reworded commit, or a rebase that keeps the tip's tree, is a new
# id, so `jkb check reuse` does not let a run that scanned other messages stand in for this one.
#
# scrub_from — the commit the step scans the history from: the fast tier's merge-base, the full
# tier's merge-base with JKB_CHECK_BASE (else main), or nothing when that names no merge-base here.
# The step and its scope both ask it, so what is scanned and what the plan says was scanned agree.
scrub_from() {
    if [ "$mode" = fast ]; then
        printf '%s\n' "$base_commit"
    else
        gate_base "$root" "${JKB_CHECK_BASE:-main}" 2>/dev/null || true
    fi
}

#
# A recorded step's reach holds at most 500 words (jkb-types' MAX_REACH; a run over more is refused
# at recording), so past that many commits the reach is the one word `<base>..<tip>`, full ids: it
# covers exactly the same range, and any other asking reach reruns.
scope_scrub() {
    local from ids n id
    from="$(scrub_from)"
    [ -n "$from" ] || return 0
    ids="$(_git -C "$root" rev-list "$from..HEAD")"
    n="$(sed '/^$/d' <<<"$ids" | wc -l | tr -d ' ')"
    [ "$n" -gt 0 ] || return 0
    if [ "$n" -gt 500 ]; then
        gate_reach "$from..$(_git -C "$root" rev-parse HEAD)"
    else
        while IFS= read -r id; do
            [ -z "$id" ] || gate_reach "$id"
        done <<<"$ids"
    fi
    printf 'scans the messages and added lines of %s commit(s) since %s\n' "$n" "${from:0:12}"
}

step_scrub() {
    local from
    from="$(scrub_from)"
    if [ -z "$from" ]; then
        echo "   the base '${JKB_CHECK_BASE:-main}' names no commit with a merge-base here: commit messages not scanned"
        (cd "$root" && bash ./scripts/scrub-scan.sh --tree)
        return
    fi
    (cd "$root" && bash ./scripts/scrub-scan.sh --tree --messages "$from..HEAD" --diffs "$from..HEAD")
}

# `macos/notifier/main.swift` is code no other gate reaches — `cargo` does not know it exists and CI
# runs on Ubuntu, where swiftc does not. This is the same trap the `ui` gate exists for (esbuild
# strips types without checking them), with one difference worth stating: that one is covered by a
# CI job, and this one CANNOT be, because there is no macOS runner. So it is a local-only gate, and a
# broken notifier reaches CI green. Anyone touching main.swift is running macOS by definition.
scope_notifier() {
    [ "$mode" = fast ] || return 0
    changed_under macos/notifier/ || gate_skip "macos/notifier/ unchanged"
    phrase_changed_under macos/notifier/
}

step_notifier() {
    if [ "$(uname -s)" != Darwin ] || ! command -v swiftc >/dev/null 2>&1; then
        gate_skip "needs macOS + swiftc; CI has no macOS runner, so nothing else covers this"
    fi
    swiftc -typecheck -swift-version 5 "$root/macos/notifier/main.swift"
}

step_fmt() {
    cargo fmt --all -- --check
}

# The branch's new migrations must continue the base's TIP (lib.sh's gate_migration_order): two
# branches that each picked the next number collide only once one lands, and the change since the
# merge-base cannot see that. Fast tier only, as the full gate has no base; it needs no jkb binary.
scope_migration_order() {
    changed_under crates/jkb-core/src/migrations/ || gate_skip "crates/jkb-core/src/migrations/ unchanged"
    phrase_changed_under crates/jkb-core/src/migrations/
}

step_migration_order() {
    gate_migration_order "$root" "$ref"
}

step_clippy_full() {
    cargo clippy --all-targets --all-features -- -D warnings
}

# The fast tier lints with DEFAULT features: `--all-features` pulls ort-sys, which downloads a
# prebuilt binary, and the fastembed graph is the full gate's.
# The fast tier's clippy and tests: the crates the change reaches.
# Its reach is the crate selection itself, as data: the crates, or ALL.
scope_crates() {
    [ "${#pkg_args[@]}" -gt 0 ] || gate_skip "no crate affected by this change"
    [ "$mode" = fast ] || return 0
    local c
    while IFS= read -r c; do
        gate_reach "$c"
    done <<<"$crates"
    phrase_crate_paths
}

step_clippy_fast() {
    cargo clippy --all-targets "${pkg_args[@]}" -- -D warnings
}

# THE LAND RUNNER IS ALSO LINTED AS IT SHIPS: the release profile, and without the `testing` feature.
# Its boundary is clippy's disallow lists (crates/jkb-land/clippy.toml), and code a profile does not
# build is code the lint never reads — `#[cfg(not(debug_assertions))]` is invisible to the dev lint.
# `jkb-land`'s boundary test refuses such a cfg outright; this is the second lock on the same door.
# The fast tier runs it when the change reaches either land crate (a change to `jkb-types`, which
# both depend on, reaches them).
scope_land_release() {
    [ "$mode" = fast ] || return 0
    if [ "$crates" != ALL ] && ! grep -qxE 'jkb-land|jkb-land-trust|jkb-land-host' <<<"$crates"; then
        gate_skip "the change reaches neither land crate"
    fi
    phrase_crate_paths
}

step_clippy_land_release() {
    cargo clippy -p jkb-land -p jkb-land-trust -p jkb-land-host --release --all-targets -- -D warnings
}

# The later steps ask the jkb this tree builds (notify-hook.test.sh diffs its `notify events`
# against the hook), and nothing above builds it: clippy writes metadata only. In `jkb task land`'s
# base checkout that binary was whatever the TARGET branch last built — one with no `notify` at all
# — so the gate failed on the integrated result while the same tree passed in the session, whose
# binary was fresh (measured on the Mac, 2026-09-17). Built here, in BOTH tiers and whatever changed:
# the docs check always runs and needs it.
#
# Where the build put it is cargo's own answer (cargo metadata's target directory), so a
# `build.target-dir` in a cargo config is followed. It is copied at once into this run's private
# directory (JKB_CHECK_BIN, above), through install_exec.
step_build_jkb() {
    local target_dir
    jkb_trace_cargo build -p jkb-cli --bin jkb
    target_dir="$(cargo metadata --no-deps --format-version 1 | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
    if [ -z "$target_dir" ]; then
        echo "cargo metadata named no target directory" >&2
        return 1
    fi
    install_exec "$JKB_CHECK_BIN" <"$target_dir/debug/jkb"
    echo "   $target_dir/debug/jkb copied to this run's $JKB_CHECK_BIN"
}

# docs/ is generated from jkb designs (design D55.6). A generated file is one whose first line is the
# `generated from jkb design <uid>` header, and that header records the blake3 of the body below it:
# a body that no longer matches is a hand edit. The check opens NO database and reaches no daemon —
# it reads only this checkout's docs/ — so it neither migrates, depends on nor is refused by the
# operator's store, and it is the same gate here, in CI (ci.yml runs it too) and in a fresh clone.
# Whether a design has moved on since its export is a database question, asked by hand with
# `jkb design export --check --against-db`. Hand-written docs carry no header and are not checked.
step_docs() {
    cd "$root"
    "$JKB_CHECK_BIN" design export --check
}

# The shell under scripts/ is part of the codebase too, and setup.sh's installs are not reachable
# from a Rust test. Each *.test.sh is self-contained and runs in a temp dir, so they run in
# parallel: lib.sh's run_shell_tests, which CI calls too. The fast tier runs the suites whose
# `# fast-tier-paths:` header matches the change (lib.sh's gate_select_suites).
#
# Say it when there are none. A header followed by nothing, then "All checks passed", reads exactly
# like a gate that ran — which is what this file exists to stop. In the full gate that is a failure,
# as it is in CI: the list is a fixed layout, so an empty one means the gate is broken.
# fast_suites — the suites the fast tier's change selects, one per line.
fast_suites() {
    gate_select_suites "$root/scripts/tests" ${changed[@]+"${changed[@]}"}
}

# Its reach is the suites it selects, by file name.
scope_shell_tests() {
    [ "$mode" = fast ] || return 0
    local n t
    n="$(fast_suites | sed '/^$/d' | wc -l | tr -d ' ')"
    [ "$n" -gt 0 ] || gate_skip "no suite's fast-tier-paths match this change"
    while IFS= read -r t; do
        [ -z "$t" ] || gate_reach "${t##*/}"
    done <<<"$(fast_suites)"
    printf '%s (selects %s suite(s))\n' "$(gate_paths_phrase ${changed[@]+"${changed[@]}"})" "$n"
}

step_shell_tests() {
    local t tests=()
    if [ "$mode" = fast ]; then
        while IFS= read -r t; do
            [ -n "$t" ] && tests+=("$t")
        done <<<"$(fast_suites)"
        echo "   ${#tests[@]} suite(s) selected"
    else
        for t in "$root"/scripts/tests/*.test.sh; do
            [ -e "$t" ] || break
            tests+=("$t")
        done
        if [ "${#tests[@]}" -eq 0 ]; then
            echo "   no scripts/tests/*.test.sh found — this gate is broken, not idle" >&2
            return 1
        fi
    fi
    run_shell_tests "${tests[@]}"
}

# Today's `cargo test --all`, in two named steps: unit and integration tests, then doctests. A
# doctest failure is then named as one, and with every step reported it no longer hides cargo-deny
# or the ui. (The workspace has no examples or benches, which `--all` would also have built.)
step_tests_full() {
    jkb_trace_cargo test --all --lib --bins --tests
}

# Through cargo-env.sh's jkb_doctests: in the container they build into a directory of their own,
# because rustdoc compiles each doctest after cargo has released its lock, against rlibs that another
# worktree's build into the same pool rewrites (its header has the measurement).
step_doctests() {
    jkb_doctests --all
}

# The fast tier's tests: the crates the change reaches, without doctests (the full gate's).
step_tests_fast() {
    jkb_trace_cargo test "${pkg_args[@]}" --lib --bins --tests
}

step_deny() {
    command -v cargo-deny >/dev/null 2>&1 || gate_skip "cargo-deny not installed — 'cargo install cargo-deny'"
    # --all-features so feature-gated deps (e.g. the `fastembed` graph) are audited too; this matches
    # CI (the cargo-deny action defaults to --all-features). Without it a vuln behind an optional
    # feature is invisible locally.
    cargo deny --all-features check
}

# What the ui step reads: the workspace, the one script that defines the gate's ui half
# (scripts/ui-gate.sh, which sources lib.sh), and each file outside ui/ that a ui test reads, as
# ui/fast-tier-inputs lists them (one repo-relative path a line, `#` comments and blank lines
# skipped) — a change to any of them must run it in the fast tier too. A ui test reads those only
# through ui/test-support/repo-file.mjs, which refuses a path the list does not name, so the list
# is the whole of it. A Rust value the ui copies is not one: jkb-cli's ui_wire test generates it
# into ui/. A missing list, or a listed path that does not exist, fails the ui step by name
# (scope_ui), so the list cannot rot quietly.
#
# crates/jkb-api/src/lib.rs is listed here, not in ui/fast-tier-inputs (which holds no Rust source):
# the smokes' stand-in daemon answers only ops in its `Request::OPS`, so an op renamed there breaks
# the smokes without touching ui/, and the merge queue would be the first to say so.
ui_inputs=(ui/ scripts/ui-gate.sh scripts/lib.sh crates/jkb-api/src/lib.rs)
ui_inputs_file="$root/ui/fast-tier-inputs"
ui_inputs_faults=()
if [ -f "$ui_inputs_file" ]; then
    while IFS= read -r p || [ -n "$p" ]; do
        # Trimmed, as ui/test-support/repo-file.mjs trims it.
        p="${p#"${p%%[![:space:]]*}"}"
        p="${p%"${p##*[![:space:]]}"}"
        case "$p" in "" | "#"*) continue ;; esac
        if [ -e "$root/$p" ]; then
            ui_inputs+=("$p")
        else
            ui_inputs_faults+=("ui/fast-tier-inputs lists $p, which does not exist")
        fi
    done <"$ui_inputs_file"
else
    ui_inputs_faults+=("ui/fast-tier-inputs is missing: it lists the files outside ui/ that ui tests read")
fi

# The `ui/` pnpm workspace is part of the codebase, so it is part of the gate. Each package's `build`
# script type-checks before emitting (the VS Code adapter bundles with esbuild, which strips types
# WITHOUT checking them — so `esbuild` alone would happily ship a type error). `pnpm -r` runs
# topologically, which also guarantees @jkb/core emits its .d.ts before the adapter type-checks
# against it. pnpm lives under PNPM_HOME, which ~/.zshrc only exports for interactive shells —
# lib.sh's pnpm_onto_path puts it on PATH.
scope_ui() {
    if [ "${#ui_inputs_faults[@]}" -gt 0 ]; then
        printf 'check.sh: %s\n' "${ui_inputs_faults[@]}" >&2
        return 1
    fi
    [ "$mode" = fast ] || return 0
    changed_under "${ui_inputs[@]}" || gate_skip "ui/ unchanged"
    phrase_changed_under "${ui_inputs[@]}"
}

step_ui() {
    pnpm_onto_path || gate_skip "pnpm not found — install it, or set PNPM_HOME; CI runs this gate"
    # THE ONE DEFINITION of the gate's ui half (scripts/ui-gate.sh), which the merge queue runs too:
    # build (type-checks first), then every ui/ test. Here in the checkout, with no install and
    # without the land gate's preflight (JKB_REQUIRE_ELECTRON_SMOKE). The Electron smokes still run
    # in both tiers: ui-gate.sh starts a display where there is none (JKB_UI_DISPLAY=1, over loopback
    # TCP where the agent sandbox refuses unix sockets, and with Chromium's sandbox off where it
    # cannot start), and where the image's Electron is present (JKB_ELECTRON_BINARY, the dev
    # container) a smoke that skips is a failing test (JKB_UI_SMOKE_REQUIRED=1). A change that broke
    # tasks-smoke once passed the fast tier and was caught only by the merge queue. Where there is no
    # such Electron (a Mac without a downloaded binary) they skip, and the step's summary row says so.
    # ui-gate.sh also points node-gyp at the running node's local headers, so node-pty never downloads.
    # The jkb built above is what the app's yjs-wire test measures the editor's Yjs updates against
    # (D53.4), handed to it as its JKB_BIN; ui-gate.sh then REQUIRES that test (JKB_REQUIRE_WIRE), so
    # a missing binary fails rather than skipping green. The smokes' screenshots go to the app's
    # ignored test-results/, and what a crash leaves (crash dumps, memory samples) beside them.
    local logs="$root/ui/app/test-results/ui-gate" smoke_required="" smokes
    if [ -n "${JKB_ELECTRON_BINARY:-}" ] && [ -x "$JKB_ELECTRON_BINARY" ]; then
        smoke_required=1
    fi
    JKB_BIN="$JKB_CHECK_BIN" \
        JKB_SMOKE_SHOTS="$root/ui/app/test-results/screenshots" \
        JKB_UI_LOGS="$logs" \
        JKB_UI_DISPLAY=1 \
        JKB_UI_SMOKE_REQUIRED="$smoke_required" \
        "$root/scripts/ui-gate.sh"
    smokes="$(cat "$logs/electron-smokes" 2>/dev/null || true)"
    case "$smokes" in
        "ui-gate: Electron smokes: SKIPPED: "*)
            gate_note "Electron smokes skipped: ${smokes#ui-gate: Electron smokes: SKIPPED: }" ;;
    esac
}

# The static container and self-test group runs in the fast tier only when the change touches what
# it checks.
container_group_unchanged() {
    [ "$mode" = fast ] && ! changed_under "${container_inputs[@]}"
}

# The scope of every step in the group: one predicate, so the group stands or falls together.
scope_container_group() {
    ! container_group_unchanged || gate_skip "nothing this group reads changed (lib.sh gate_container_inputs)"
    [ "$mode" = fast ] || return 0
    phrase_changed_under "${container_inputs[@]}"
}

# The auto-mode posture (design D48) is committed data that a script consumes, so it is part of the
# gate too: the tests are hermetic (a temp CLAUDE_CONFIG_DIR, no session, no network) and they
# generate their drift cases FROM the posture file, so a key added there is covered without anyone
# remembering to add a case.
step_auto_mode() {
    command -v jq >/dev/null 2>&1 || gate_skip "jq not installed — 'brew install jq'; CI runs this gate"
    "$root/scripts/auto-mode-test.sh"
}

# The dev container's configuration (design D49). Static only — no Docker — so it belongs in the
# gate; the parts that need a container are .container/verify.sh and mutate-verify.sh. It mainly
# guards the GENERATED seccomp profile, whose patch silently no-opping against a changed upstream
# yields a profile that parses, applies, and leaves the nested sandbox unable to start.
#
# ONE jq GUARD FOR THE WHOLE GROUP, not one per script. Every check below reads container.json
# through lib.sh's `dc_*` helpers, so they stand or fall together — and they did not: check-config.sh
# announced its own skip while run.sh --self-test went on to die red on the same missing tool, so a
# fact about the machine read as a broken container derivation. A skip decided per-assertion is not
# a skip; it is three different answers to one question.
#
# Every container self-test is spelled `"$(dirname "$0")/../.container/<script>" --self-test`, one per
# line: check-config.sh reads that list out of this file to hold it equal to ci.yml's, and
# mutate-config.sh drops lines of exactly that spelling to prove the comparison can fail.
step_container_config() {
    command -v jq >/dev/null 2>&1 || gate_skip "jq not installed — 'brew install jq'; CI runs these gates"
    "$(dirname "$0")/../.container/check-config.sh"
    # ...and every assertion in it, watched failing. check-config.sh had no such harness while
    # verify.sh did, and three review rounds each found the same defect in it — an assertion that
    # cannot fail. Needs no Docker either, so it belongs in the gate rather than beside mutate-verify.
    "$(dirname "$0")/../.container/mutate-config.sh"
    # ...and the container's argument derivation. run.sh is the ONLY thing that applies
    # container.json now that VS Code does not read it, so a mistake in the derivation is a container
    # built to a different specification than the one every other check reads.
    "$(dirname "$0")/../.container/run.sh" --self-test
    # ...and the marketplace URL derivation: the publisher/name split, the arm64/amd64 platform
    # mapping and the refusal of an unknown architecture were exercised by nothing, so breaking any
    # of them surfaced as a 404 in somebody's `docker build`.
    "$(dirname "$0")/../.container/fetch-extensions.sh" --self-test
    # ...and what the container does when the firewall raise fails. It has three outcomes and getting
    # the two failing ones the wrong way round yields either a container that will not boot or one
    # running unprotected. Exercised against a stubbed sudo, so no Docker and no privileges.
    "$(dirname "$0")/../.container/entrypoint.sh" --self-test
    # ...and the other half of that decision: what the raise RECORDS. Pure and path-injected
    # throughout: no iptables, no root, no /proc.
    "$(dirname "$0")/../.container/init-firewall.sh" --self-test
    # ...and the two halves D51 split that decision into. The library is what "egress is bounded"
    # MEANS — one definition, sourced by the raise and by the probe. The probe is what the entrypoint
    # now boots on: it reads the live chains, so it cannot describe a network that no longer exists.
    "$(dirname "$0")/../.container/egress-lib.sh" --self-test
    "$(dirname "$0")/../.container/deny-transcripts.sh" --self-test
    "$(dirname "$0")/../.container/egress-status.sh" --self-test
    # ...and verify.sh's exclusion list. RUNTIME_OWNED is a regex, and it is the one part of the mount
    # boundary that widens by a typo instead of by an edit somebody reviews.
    "$(dirname "$0")/../.container/verify.sh" --self-test
    # ...and the bubblewrap probe's SHAPE, which is pure and is the one thing about that probe a host
    # with no Docker can establish: that the two rungs differ by the proc mount and by nothing else.
    "$(dirname "$0")/../.container/bwrap-probe.sh" --self-test
}

# The drift check's decision, which is pure. The check ITSELF needs the network — it fetches each
# generator's upstream and regenerates — so it runs in CI, not here: a gate that only works online is
# one that gets skipped. What runs here is the part that decides whether a difference is upstream
# drift, a hand-edit, or unattributable, plus the digest extractor against both artifact formats it
# has to read. Outside the jq group: it reads no container.json.
step_check_drift() {
    "$(dirname "$0")/../.container/check-drift.sh" --self-test
}

# The AppArmor generator's own refusals, driven with fixture templates instead of the network. These
# are what stop a patch silently no-opping against changed upstream, and what it produces is a
# security policy. Guarded on python3, which drives its fixtures: a fact about the machine is a NAMED
# skip rather than a red gate. CI always has python3, so a local skip never becomes a CI skip.
step_apparmor() {
    command -v python3 >/dev/null 2>&1 || gate_skip "python3 not installed; CI runs this gate"
    "$(dirname "$0")/../.container/generate-apparmor.sh" --self-test
}

# The transcript sweep's budget arithmetic. The sweep is the BACKSTOP: .container/deny-transcripts.sh
# keeps transcripts out of the deny list, and the sweep's budget keeps the Bash sandbox's deny list
# inside one argv (MAX_ARG_STRLEN = 131072 bytes) when a rule brings them back. Pure, and its
# filesystem half runs against a scratch tree. GUARDED ON a jq IN /usr/bin OR /bin, not anywhere on
# PATH: the self-test's program rows run the sweep with its real-run PATH pin (/usr/bin:/bin), so a
# Homebrew or nix jq passed a `command -v` gate and then five rows failed (review round 11).
step_sweep() {
    [ -x /usr/bin/jq ] || [ -x /bin/jq ] \
        || gate_skip "no jq in /usr/bin or /bin, where the sweep's pinned PATH looks; CI runs this gate"
    "$(dirname "$0")/../.container/sweep-transcripts.sh" --self-test
}

# The host/container auto-memory link. Its slug rule is a guess about Claude Code's own private path
# encoding and its migration step is the only thing here that can lose a file, so both are exercised
# against a scratch HOME. No container, no Docker, no network, and no container.json.
step_memory_link() {
    "$root/scripts/link-claude-memory.sh" --self-test
}

# --- the run -------------------------------------------------------------------------------------
# Every step runs and is reported, whatever an earlier one did; the steps that need the jkb binary
# say so with --needs, so a failed build makes them failures rather than skips.
gate_step "shell syntax" step_shell_syntax
gate_step --scope scope_scrub "personal identifiers (scripts/scrub-scan.sh)" step_scrub
gate_step --scope scope_notifier "macos notifier (swift typecheck)" step_notifier
gate_step "rustfmt (check)" step_fmt
if [ "$mode" = fast ]; then
    gate_step --scope scope_migration_order "migration numbers (against the base's tip)" step_migration_order
fi
if [ "$mode" = full ]; then
    gate_step "clippy, all features (warnings are errors)" step_clippy_full
else
    gate_step --scope scope_crates "clippy, default features (warnings are errors)" step_clippy_fast
fi
gate_step --scope scope_land_release "clippy, the land runner in the release profile" step_clippy_land_release
gate_step "build jkb (for the steps below)" step_build_jkb
gate_step --needs "build jkb (for the steps below)" "generated docs (jkb design export --check)" step_docs
gate_step --needs "build jkb (for the steps below)" --scope scope_shell_tests "shell tests (scripts/tests)" step_shell_tests
if [ "$mode" = full ]; then
    gate_step "tests (unit and integration)" step_tests_full
    gate_step "tests (doctests)" step_doctests
    gate_step "cargo-deny (advisories, licenses, sources)" step_deny
else
    gate_step --scope scope_crates "tests (unit and integration, affected crates)" step_tests_fast
fi
# The ui needs the binary only when it runs: a fast tier that leaves ui/ alone skips it, and a failed
# build must not turn that skip into a second failure.
ui_needs=(--needs "build jkb (for the steps below)")
if [ "$mode" = fast ] && ! changed_under "${ui_inputs[@]}"; then
    ui_needs=()
fi
gate_step ${ui_needs[@]+"${ui_needs[@]}"} --scope scope_ui "ui (typecheck + build + tests)" step_ui
gate_step --scope scope_container_group "auto-mode posture (scripts/auto-mode.sh)" step_auto_mode
gate_step --scope scope_container_group "container config" step_container_config
gate_step --scope scope_container_group "check-drift self-test" step_check_drift
gate_step --scope scope_container_group "generate-apparmor self-test" step_apparmor
gate_step --scope scope_container_group "sweep-transcripts self-test" step_sweep
gate_step --scope scope_container_group "link-claude-memory self-test" step_memory_link

# Planning only (`jkb check reuse`): every step wrote its scope and ran nothing.
if gate_planning_only; then
    exit 0
fi

# HOW FULL THE BUILD POOL IS, so its growth is visible in every gate's output (cargo-env.sh, item 3).
# An information line, not a step: it can never fail the gate. Nothing outside the dev container.
jkb_pool_report || true

if [ "$mode" = full ]; then
    gate_summary "All checks passed."
else
    echo
    echo "Not in the fast tier: clippy --all-features, doctests, cargo deny, and the tests of crates"
    echo "this change cannot reach. \`jkb task land\` and CI run the full gate; the merge queue runs"
    echo "its own (build, every test including doctests, every shell suite)."
    gate_summary "Fast tier passed (this is not the full gate)."
fi
