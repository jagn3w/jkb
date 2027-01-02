#!/usr/bin/env bash
# fast-tier-paths: scripts/* .claude/hooks/* .container/* crates/*.rs crates/fast-tier-inputs
# Every script here that invokes `cargo` must make the toolchain reachable first.
#
# The bug it exists for: scripts/check.sh — the gate CLAUDE.md tells you to run before every
# commit — called `cargo fmt` without sourcing `~/.cargo/env`, alone among the cargo wrappers.
# rustup does not install into a system PATH; it writes a line into the interactive shell rc
# files. So in ANY non-interactive shell — an agent's, a hook's, a `sh -c`, CI without a
# toolchain action — check.sh exited 127 at its first cargo line with `cargo: command not
# found`, and everything after the shell-syntax step never ran: rustfmt, clippy, the shell
# tests, `cargo test`, cargo-deny, the ui build.
#
# Measured cost: two review rounds were reported green over a `clippy -D warnings` that was
# already failing, because the gate never reached clippy to say so. That is the exact failure
# check.sh's own comments were written to prevent — "a header followed by nothing, then All
# checks passed, reads exactly like a gate that ran" — one step earlier than they were looking.
#
# So the rule is machine-checked rather than remembered at each site (seven today), and case2
# pins the SYMPTOM rather than the spelling: a wrapper that finds its toolchain some other way
# is fine, one that cannot is not.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"
# ...and lib.sh, for `shell_sources` — the ONE file list `check.sh` and `ci.yml` already share.
# A second glob here would be a second answer to "which files are scripts", and the defect the
# newest case exists for lived in a directory the other scan's glob did not reach. Sourcing it is
# definitions plus two harmless assignments; `git-hooks.test.sh` already does the same.
# shellcheck source=scripts/lib.sh
. "$repo_root/scripts/lib.sh"

new_workdir
# THIS SUITE BUILDS GIT REPOSITORIES, so it isolates git exactly as the other four that do.
# case9 plants a repo with `git init` and drives `git -C` at it, and every one of those calls is
# outranked by an exported `GIT_DIR`/`GIT_WORK_TREE`: measured, the victim repository is re-inited,
# `git config user.email/user.name` overwrite the operator's identity, and `git add -A; git commit`
# commits their in-progress working tree under the message `plant`. That is the harm this whole
# branch cluster exists to prevent, introduced in a test written for it.
#
# The second half needs no exported selection at all: a `GIT_CONFIG_GLOBAL` setting
# `commit.gpgsign = true` makes the planted commit fail, HEAD never exists, `_suite_floor HEAD`
# answers 0, and case9 reddens. That suite runs inside the merge queue's gate, so on such a
# machine every queued branch ejects and every group burns its retries to `open`.
isolate_git "$work/home"
w9="$work/queue-gate"

# --- 1. no script calls cargo before it has arranged to have one ---------------------------
# Line-ordered, not merely "mentions it somewhere": a source line BELOW the first invocation
# reads as compliant and is not.
#
# `cargo` is found at a COMMAND POSITION, not anywhere on the line. The first version keyed on
# `^[[:space:]]*(\(cd [^)]*&&[[:space:]]*)?cargo[[:space:]]`, and a script whose spelling it
# could not parse fell out through `[ -n "$first_call" ] || continue` — SILENTLY EXEMPTED. Four
# forms already in this repository or its container missed it: `( cd "$r" && cargo … )` with a
# space after the paren, `RUSTFLAGS=… cargo build`, `exec cargo test`, and `if cargo build; then`.
# The guard was therefore off for exactly the author who did not already know the house idiom,
# which is the failure it exists to catch. It also failed in the other direction, matching
# `cargo` inside an `echo` string.
#
# So the line is split at command separators and each fragment is asked whether it BEGINS with
# cargo, after leading keywords and environment assignments. case0 drives that detector against
# every spelling above, both the six it must find and three it must not — because a detector
# nothing tests is the same silent exemption one level up.
_first_cargo_line() {
    # The env-assignment pattern is built at run time so it can name both quote characters
    # without fighting the shell over the single one. A QUOTED value with a space in it —
    # `RUSTFLAGS="-C link-arg=-s" cargo build`, which is how anyone sets more than one flag —
    # is not `[^[:space:]]*`, so the unquoted-only version stopped stripping there and the
    # line fell out as "mentions cargo, invokes nothing": silently exempt, the exact failure
    # case0 exists for. `env` joins the leading keywords for the same reason.
    awk '
        BEGIN {
            q = sprintf("%c", 39)
            envre = "^[A-Za-z_][A-Za-z0-9_]*=(\"[^\"]*\"|" q "[^" q "]*" q "|[^[:space:]]*)[[:space:]]+"
        }
        /^[[:space:]]*#/ { next }
        {
            line = $0
            gsub(/[;&|()]/, "\n", line)
            n = split(line, parts, "\n")
            for (i = 1; i <= n; i++) {
                p = parts[i]
                sub(/^[[:space:]]+/, "", p)
                while (p ~ /^(if|then|do|else|elif|exec|time|env)[[:space:]]/) {
                    sub(/^[A-Za-z]+[[:space:]]+/, "", p)
                }
                while (p ~ envre) { sub(envre, "", p) }
                # jkb_trace_cargo (cargo-env.sh) is cargo with its output traced: a call all the same.
                if (p ~ /^(jkb_trace_)?cargo([[:space:]]|$)/) { print NR; exit }
            }
        }' "$1"
}

# THE ONE CARGO CALL THAT IS NOT A WRAPPER'S: merge-queue.sh's `cargo fetch --locked`
# (`_fetch_crates`), which runs only when jkb runs the queue (`MQ_RECORDS=caller`), inside the land
# gate's jail. There the jail's own environment is the toolchain (the root-owned `cargo/bin` first on
# its PATH, the land area's CARGO_HOME), the queue's copy runs with no sibling script to source, and a
# fetch builds nothing a pool would guard. `_first_cargo_line` of <file> with exactly those lines
# blanked (numbering kept): so any OTHER cargo call the queue grows is still asked both questions.
_first_cargo_line_but_the_jailed_fetch() {
    if [ "$(basename "$1")" = merge-queue.sh ]; then
        sed 's/^.*cargo fetch --locked.*$//' "$1" >"$work/mq-no-fetch.sh"
        _first_cargo_line "$work/mq-no-fetch.sh"
    else
        _first_cargo_line "$1"
    fi
}

# The toolchain may be arranged ANY way that works — this suite's header says so, and case2
# pins the symptom rather than the spelling. Sourcing `~/.cargo/env` is the house idiom; a
# `PATH` export naming `.cargo/bin` or `$CARGO_HOME`, or `rustup run`, is equally fine. An
# earlier version accepted only the first and would have hard-failed the others.
_first_toolchain_line() {
    grep -nE '(\.|source)[[:space:]]+"?(~|\$HOME|\$\{HOME\})/\.cargo/env|(\.|source)[[:space:]]+.*cargo-env\.sh|PATH=[^#]*(\.cargo/bin|CARGO_HOME)|rustup[[:space:]]+run' "$1" \
        | grep -vE '^[0-9]+:[[:space:]]*#' | head -1 | cut -d: -f1
}

# --- 0. the detector itself, against every spelling it has to be right about ----------------
case0() {
    local probe="$work/forms.sh" n hit want_hit want_miss
    cat >"$probe" <<'FORMS'
( cd "$repo" && cargo install --path x )
RUSTFLAGS=-x cargo build
RUSTFLAGS="-C link-arg=-s" cargo build
env CARGO_TERM_COLOR=always cargo test
exec cargo test
if cargo build; then
(cd "$r" && cargo fmt)
    cargo clippy
jkb_trace_cargo test --all
echo "install it with: cargo install --path crates/jkb-cli"
if ! command -v cargo >/dev/null 2>&1; then
echo "(build the crate first so cargo extracts its source)" >&2
FORMS
    # Lines 1-9 are invocations; 10-12 mention cargo and invoke nothing. Asked one line at a
    # time, because `_first_cargo_line` stops at the first hit and would otherwise report only
    # line 1 whatever the other ten do.
    want_hit=""; want_miss=""
    n=0
    while IFS= read -r line; do
        n=$((n + 1))
        printf '%s\n' "$line" >"$work/one.sh"
        hit="$(_first_cargo_line "$work/one.sh")"
        if [ "$n" -le 9 ]; then
            [ -n "$hit" ] || want_hit="$want_hit $n"
        else
            [ -z "$hit" ] || want_miss="$want_miss $n"
        fi
    done <"$probe"
    [ "$n" -eq 12 ] || fail "toolchain: forms-premise" "read $n form(s), expected 12"
    if [ -n "$want_hit" ]; then
        fail "toolchain: forms-miss" "these real invocation spellings are not seen as cargo \
calls, so a script using one is silently exempted:$want_hit"
    elif [ -n "$want_miss" ]; then
        fail "toolchain: forms-false" "these lines invoke nothing and were read as calls:$want_miss"
    else
        ok "the cargo detector sees every invocation spelling in use, and no mere mention"
    fi
}

case1() {
    local f base first_call first_src bad="" seen=0
    for f in "$repo_root"/scripts/*.sh; do
        [ -f "$f" ] || continue
        base="$(basename "$f")"
        first_call="$(_first_cargo_line_but_the_jailed_fetch "$f")"
        [ -n "$first_call" ] || continue
        seen=$((seen + 1))
        first_src="$(_first_toolchain_line "$f")"
        if [ -z "$first_src" ]; then
            bad="$bad $base(never arranges one)"
        elif [ "$first_src" -gt "$first_call" ]; then
            bad="$bad $base(arranges at $first_src, calls at $first_call)"
        fi
    done
    # A FLOOR, because a loop that inspected nothing prints the same "ok" as one that inspected
    # everything — the shape this suite is here to remove. Seven scripts call cargo today; the
    # floor is lower so ordinary churn does not trip it, and a broken glob or detector does.
    if [ "$seen" -lt 5 ]; then
        fail "toolchain: coverage" "only $seen script(s) were inspected, so this case asserts \
almost nothing — the glob or the detector has regressed"
    elif [ -n "$bad" ]; then
        fail "toolchain: order" "script(s) call cargo without a toolchain first:$bad"
    else
        ok "every script that invokes cargo arranges a toolchain before it does ($seen inspected)"
    fi
}

# --- 2. and check.sh actually gets past its first cargo line in a bare environment ---------
# The symptom, not the spelling. `env -i` with a PATH that has no cargo, and a HOME whose
# `.cargo/env` puts a STUB cargo on PATH: if check.sh sources it, the stub runs and check.sh
# dies on the stub's own exit status; if it does not, bash says `command not found` (127).
# Every cargo call fails on the stub, and the gate now reports every step rather than stopping at its
# first failure, so it is run from a PLANTED repository holding only check.sh and the two files it
# sources: the steps after the cargo ones find nothing to run and fail at once, nothing expensive
# runs, and this suite does not re-enter itself. Both tiers, the fast one against a real merge-base.
#
# _plant_gate_repo <dir> — a repository holding scripts/{check,lib,cargo-env,cargo-pool}.sh and the
# scanner check.sh runs (scrub-scan.sh and its allow file), committed on `main`, then a branch `work`
# whose commit changes docs/x.md.
_plant_gate_repo() {
    local r="$1" f
    rm -rf "$r"
    mkdir -p "$r/scripts" "$r/docs" "$r/ui"
    for f in check.sh lib.sh cargo-env.sh cargo-pool.sh scrub-scan.sh scrub-scan.allow; do
        cp "$repo_root/scripts/$f" "$r/scripts/$f"
    done
    printf 'one\n' >"$r/docs/x.md"
    # check.sh reads the ui step's inputs outside ui/ from it, and fails the step when it is missing.
    printf '# no ui test here reads outside ui/\n' >"$r/ui/fast-tier-inputs"
    # And the crate selection reads crates/fast-tier-inputs, which is ALL for any change when missing.
    mkdir -p "$r/crates"
    printf '# no crate here reads outside its directory\n' >"$r/crates/fast-tier-inputs"
    git_q -C "$r" init -q -b main && git_q -C "$r" add -A && git_q -C "$r" commit -qm base \
        && git_q -C "$r" checkout -qb work && printf 'two\n' >"$r/docs/x.md" \
        && git_q -C "$r" commit -qam change
}

case2() {
    local h="$work/home2" r="$work/gate2" out status args
    mkdir -p "$h/.cargo" "$work/bin"
    printf '%s\n' '#!/bin/sh' 'echo "STUB-CARGO $*" >&2' 'exit 1' >"$work/bin/cargo"
    chmod +x "$work/bin/cargo"
    printf 'export PATH="%s:$PATH"\n' "$work/bin" >"$h/.cargo/env"
    if ! _plant_gate_repo "$r" >/dev/null 2>&1; then
        fail "toolchain: plant" "could not plant a repository under $r"
        return
    fi
    for args in "" "--fast --base main"; do
        # Not the dev container, whatever this runs in: the build-directory pool (case13) is not
        # this case's subject, and a bare environment names no pool directory.
        # shellcheck disable=SC2086
        out="$(cd "$r" && env -i HOME="$h" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/not-a-container" \
            bash "$r/scripts/check.sh" $args 2>&1)"
        status=$?
        case "$out" in
            *"cargo: command not found"*|*"cargo: No such file"*)
                fail "toolchain: check.sh $args" "check.sh cannot find cargo in a non-interactive shell (127)" ;;
            *"STUB-CARGO"*)
                ok "and check.sh ${args:-(full)} reaches cargo itself when only ~/.cargo/env provides it" ;;
            *)
                fail "toolchain: premise ${args:-(full)}" \
                     "check.sh neither found nor missed the stub (status=$status): $(printf '%s' "$out" | tr '\n' '|' | tail -c 300)" ;;
        esac
        # ...and a failing cargo no longer hides what follows: the last step still ran and was
        # reported, and the run failed.
        case "$status:$out" in
            1:*"==> link-claude-memory self-test"*"steps failed:"*)
                ok "check.sh ${args:-(full)} reports every step after a failing one, and fails" ;;
            *)
                fail "gate: report-all ${args:-(full)}" \
                     "status=$status, wanted 1 and every step reported: $(printf '%s' "$out" | tr '\n' '|' | tail -c 300)" ;;
        esac
    done
}

# --- 15. check.sh's arguments are strict --------------------------------------------------------
# It once took none and ignored any it was given, so `check.sh -p jkb-core` ran the whole gate while
# reading like a one-crate check. An argument it does not know is refused with usage (2) BEFORE any
# cargo runs: a stub cargo records every call it gets.
case15() {
    local h="$work/home15" out rc a bad=""
    mkdir -p "$h/.cargo" "$work/bin15"
    printf '%s\n' '#!/bin/sh' "echo \"\$*\" >>\"$work/cargo15.log\"" 'exit 1' >"$work/bin15/cargo"
    chmod +x "$work/bin15/cargo"
    printf 'export PATH="%s:$PATH"\n' "$work/bin15" >"$h/.cargo/env"
    for a in "-p jkb-core" "--base main" "--bogus" "--fast --base" "--fast extra"; do
        # shellcheck disable=SC2086
        out="$(env -i HOME="$h" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/not-a-container" \
            bash "$repo_root/scripts/check.sh" $a 2>&1)"
        rc=$?
        case "$rc:$out" in
            2:*"usage: scripts/check.sh"*) ;;
            *) bad="$bad [$a: exit $rc: $(printf '%s' "$out" | head -c 200)]" ;;
        esac
    done
    [ ! -e "$work/cargo15.log" ] || bad="$bad [cargo was called: $(tr '\n' '|' <"$work/cargo15.log")]"
    out="$(env -i HOME="$h" PATH="/usr/bin:/bin" bash "$repo_root/scripts/check.sh" --help 2>&1)"
    rc=$?
    case "$rc:$out" in
        0:*"usage: scripts/check.sh"*) ;;
        *) bad="$bad [--help: exit $rc: $(printf '%s' "$out" | head -c 200)]" ;;
    esac
    if [ -z "$bad" ]; then
        ok "check.sh refuses an unknown argument (and --base without --fast) with usage, before any cargo; --help is 0"
    else
        fail "gate: arguments" "$bad"
    fi
}

# --- 24. fix.sh: rustfmt, then the fast tier; its arguments are strict ----------------------------
# It dropped its arguments and ran the FULL gate, so `fix.sh -p jkb-cli` ran every step, the
# `--all-features` clippy included. Driven from a planted scripts/ whose check.sh is a stub recording
# its arguments, with a stub cargo recording its own: `--base` reaches the fast tier, anything else is
# refused with usage (2) before cargo runs.
case24() {
    local h="$work/home24" s="$work/fix24/scripts" out rc a bad=""
    mkdir -p "$h/.cargo" "$work/bin24" "$s"
    printf '%s\n' '#!/bin/sh' "echo \"cargo \$*\" >>\"$work/fix24.log\"" 'exit 0' >"$work/bin24/cargo"
    printf '%s\n' '#!/bin/sh' "echo \"check.sh \$*\" >>\"$work/fix24.log\"" 'exit 0' >"$s/check.sh"
    chmod +x "$work/bin24/cargo" "$s/check.sh"
    printf 'export PATH="%s:$PATH"\n' "$work/bin24" >"$h/.cargo/env"
    for a in fix.sh cargo-env.sh cargo-pool.sh; do cp "$repo_root/scripts/$a" "$s/$a"; done
    _fix24() {
        rm -f "$work/fix24.log"
        # shellcheck disable=SC2086
        out="$(env -i HOME="$h" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/not-a-container" \
            bash "$s/fix.sh" $1 2>&1)"
        rc=$?
    }
    for a in "-p jkb-cli" "--bogus" "--base" "--fast"; do
        _fix24 "$a"
        case "$rc:$out" in
            2:*"usage: scripts/fix.sh"*) [ ! -e "$work/fix24.log" ] || bad="$bad [$a: ran $(tr '\n' '|' <"$work/fix24.log")]" ;;
            *) bad="$bad [$a: exit $rc: $(printf '%s' "$out" | head -c 200)]" ;;
        esac
    done
    _fix24 ""
    [ "$rc:$(tr '\n' '|' <"$work/fix24.log" 2>/dev/null)" = "0:cargo fmt --all|check.sh --fast|" ] \
        || bad="$bad [no arguments: exit $rc: $(tr '\n' '|' <"$work/fix24.log" 2>/dev/null) $out]"
    _fix24 "--base fleet/x"
    [ "$rc:$(tr '\n' '|' <"$work/fix24.log" 2>/dev/null)" = "0:cargo fmt --all|check.sh --fast --base fleet/x|" ] \
        || bad="$bad [--base: exit $rc: $(tr '\n' '|' <"$work/fix24.log" 2>/dev/null) $out]"
    _fix24 "--base=fleet/y"
    [ "$rc:$(tr '\n' '|' <"$work/fix24.log" 2>/dev/null)" = "0:cargo fmt --all|check.sh --fast --base=fleet/y|" ] \
        || bad="$bad [--base=: exit $rc: $(tr '\n' '|' <"$work/fix24.log" 2>/dev/null) $out]"
    if [ -z "$bad" ]; then
        ok "fix.sh runs rustfmt then check.sh --fast, passes --base through, and refuses any other argument before cargo"
    else
        fail "fix.sh: arguments" "$bad"
    fi
}

# --- 16. gate_base: a base that cannot be measured from is a refusal ---------------------------
case16() {
    local r="$work/base16" out rc bad=""
    rm -rf "$r"
    mkdir -p "$r"
    if ! { git_q -C "$r" init -q -b main && printf 'a\n' >"$r/a" && git_q -C "$r" add a \
        && git_q -C "$r" commit -qm a && git_q -C "$r" checkout -q --orphan lone \
        && git_q -C "$r" commit -qm lone; } >/dev/null 2>&1; then
        fail "gate base: plant" "could not plant $r"
        return
    fi
    out="$(gate_base "$r" no-such-ref 2>&1)"; rc=$?
    case "$rc:$out" in 2:*"'no-such-ref'"*) ;; *) bad="$bad [unresolvable: $rc: $out]" ;; esac
    out="$(gate_base "$r" main 2>&1)"; rc=$?
    case "$rc:$out" in 2:*"'main'"*"no merge-base"*) ;; *) bad="$bad [no merge-base: $rc: $out]" ;; esac
    out="$(gate_base "$r" --all 2>&1)"; rc=$?
    case "$rc" in 2) ;; *) bad="$bad [an option as the ref: $rc: $out]" ;; esac
    git_q -C "$r" checkout -q main >/dev/null 2>&1
    out="$(gate_base "$r" main 2>/dev/null)"; rc=$?
    [ "$rc:$out" = "0:$(git -C "$r" rev-parse main)" ] || bad="$bad [a real base: $rc: $out]"
    if [ -z "$bad" ]; then
        ok "gate_base refuses (2, naming the ref) a ref that resolves to nothing or shares no history"
    else
        fail "gate base" "$bad"
    fi
}

# --- 17. gate_changed_paths: everything the change touches, and nothing else --------------------
case17() {
    local r="$work/changed17" other="$work/other17" got want rc
    rm -rf "$r" "$other"
    mkdir -p "$r" "$other"
    if ! { git_q -C "$r" init -q -b main && printf 'ignored.log\n' >"$r/.gitignore" \
        && for f in a.txt old.txt keep.txt; do printf '%s\n' "$f" >"$r/$f"; done \
        && git_q -C "$r" add -A && git_q -C "$r" commit -qm base \
        && git_q -C "$r" checkout -qb work && printf 'changed\n' >>"$r/a.txt" \
        && git_q -C "$r" mv old.txt new.txt && git_q -C "$r" commit -qam committed \
        && printf 'uncommitted\n' >>"$r/keep.txt" && printf 'u\n' >"$r/u.txt" \
        && printf 'i\n' >"$r/ignored.log" \
        && git_q -C "$other" init -q && printf 'z\n' >"$other/zzz" && git_q -C "$other" add zzz; } \
        >/dev/null 2>&1; then
        fail "gate changed: plant" "could not plant $r"
        return
    fi
    want="a.txt keep.txt new.txt old.txt u.txt "
    got="$(gate_changed_paths "$r" main | tr '\n' ' ')"; rc=$?
    if [ "$rc" = 0 ] && [ "$got" = "$want" ]; then
        ok "gate_changed_paths: committed, uncommitted, untracked and both sides of a rename; not an ignored file"
    else
        fail "gate changed: paths" "rc=$rc got [$got] wanted [$want]"
    fi
    got="$(GIT_DIR="$other/.git" GIT_WORK_TREE="$other" GIT_INDEX_FILE="$other/.git/index" \
        gate_changed_paths "$r" main | tr '\n' ' ')"
    if [ "$got" = "$want" ]; then
        ok "gate_changed_paths ignores an inherited GIT_DIR naming another repository"
    else
        fail "gate changed: selection" "with GIT_DIR at $other: got [$got] wanted [$want]"
    fi
}

# --- 18. gate_affected_crates: a change, and every crate depending on it -----------------------
# A fixture shaped like this workspace: types; core on types; index on types with a DEV edge to core;
# cli on index; and core-extra, whose directory shares core's prefix. jkb-core's tests scan every
# crate, so it joins every non-empty selection. A path outside crates/ reaches the crates the
# workspace's crates/fast-tier-inputs names for it (and their dependents), none when it names none,
# and ALL for a build input or a list that cannot be trusted.
case18() {
    local ws="$work/ws18" m="$work/meta18.json" bad="" got
    mkdir -p "$ws/crates"
    sed "s#/ws#$ws#g" >"$m" <<'META'
{"workspace_root":"/ws","packages":[
 {"name":"jkb-types","manifest_path":"/ws/crates/jkb-types/Cargo.toml","dependencies":[{"name":"serde","kind":null}]},
 {"name":"jkb-core","manifest_path":"/ws/crates/jkb-core/Cargo.toml","dependencies":[{"name":"jkb-types","path":"/ws/crates/jkb-types","kind":null}]},
 {"name":"jkb-index","manifest_path":"/ws/crates/jkb-index/Cargo.toml","dependencies":[{"name":"jkb-types","path":"/ws/crates/jkb-types","kind":null},{"name":"jkb-core","path":"/ws/crates/jkb-core","kind":"dev"}]},
 {"name":"jkb-cli","manifest_path":"/ws/crates/jkb-cli/Cargo.toml","dependencies":[{"name":"jkb-index","path":"/ws/crates/jkb-index","kind":null}]},
 {"name":"jkb-core-extra","manifest_path":"/ws/crates/jkb-core-extra/Cargo.toml","dependencies":[]}
]}
META
    cat >"$ws/crates/fast-tier-inputs" <<'LIST'
# what the fixture's crates read
jkb-index ui/fixture.json
jkb-types scripts/embedded.sh

jkb-cli .claude/
jkb-core-extra .claude/commands/review.md
jkb-core-extra crates/jkb-index/src/
LIST
    # expect <wanted, space-separated> <changed path>…
    expect() {
        local want="$1"
        shift
        got="$(gate_affected_crates "$@" <"$m" 2>/dev/null | tr '\n' ' ')"
        [ "$got" = "$want" ] || bad="$bad [$*: got '$got', wanted '$want']"
    }
    expect "jkb-cli jkb-core " crates/jkb-cli/src/main.rs
    expect "jkb-cli jkb-core jkb-index jkb-types " crates/jkb-types/src/lib.rs
    expect "jkb-cli jkb-core jkb-index " crates/jkb-core/src/item.rs
    expect "jkb-core jkb-core-extra " crates/jkb-core-extra/src/lib.rs
    expect "jkb-cli jkb-core jkb-core-extra " crates/jkb-cli/src/main.rs crates/jkb-core-extra/x.rs docs/y.md
    expect "ALL " crates/jkb-gone/x.rs
    # The build inputs, and the list itself (under crates/, owned by no crate).
    expect "ALL " Cargo.lock
    expect "ALL " Cargo.toml
    expect "ALL " rust-toolchain.toml
    expect "ALL " crates/jkb-cli/src/main.rs .cargo/config.toml
    expect "ALL " clippy.toml
    expect "ALL " crates/fast-tier-inputs
    # A declared input reaches its crate and every crate depending on it, a file entry only that
    # file, a directory entry everything under it.
    expect "jkb-cli jkb-core jkb-index " ui/fixture.json
    expect "jkb-cli jkb-core jkb-index jkb-types " scripts/embedded.sh
    expect "jkb-cli jkb-core " .claude/hooks/x.sh
    expect "jkb-cli jkb-core jkb-core-extra " .claude/commands/review.md
    expect "jkb-cli jkb-core jkb-index " ui/fixture.json ui/app/src/x.ts
    # Another crate's file a crate reads as a file reaches the reader too, past the dependency
    # closure (jkb-core-extra depends on nothing); a file of the crate outside the entry does not.
    expect "jkb-cli jkb-core jkb-core-extra jkb-index " crates/jkb-index/src/lib.rs
    expect "jkb-cli jkb-core jkb-index " crates/jkb-index/Cargo.toml
    # A path no crate reads selects nothing, as the prefixes no crate may read always have.
    expect "" ui/app/src/x.ts scripts/other.sh ui/fixture.json.bak scripts/embedded.sh.d/x
    expect "" docs/x.md .github/workflows/ci.yml macos/notifier/main.swift
    got="$(gate_affected_crates ui/fixture.json <"$m" 2>&1 >/dev/null)"
    case "$got" in
        *"jkb-index (reads ui/fixture.json)"*"jkb-cli (depends on jkb-index)"* | \
            *"jkb-cli (depends on jkb-index)"*"jkb-index (reads ui/fixture.json)"*) ;;
        *) bad="$bad [a declared input's reasons: '$got']" ;;
    esac
    got="$(gate_affected_crates ui/app/src/x.ts <"$m" 2>&1 >/dev/null)"
    case "$got" in
        *"no crate reads ui/app/src/x.ts"*) ;;
        *) bad="$bad [an unread path's reason: '$got']" ;;
    esac
    got="$(gate_affected_crates crates/jkb-cli/src/main.rs <"$m" 2>&1 >/dev/null)"
    case "$got" in
        *"jkb-cli (changed)"*"jkb-core (scans every crate's sources)"*) ;;
        *) bad="$bad [the scanner's reason: '$got']" ;;
    esac
    got="$(gate_affected_crates crates/jkb-core/src/item.rs <"$m" 2>&1 >/dev/null)"
    case "$got" in
        *"jkb-core (changed)"*"jkb-index (depends on jkb-core)"*) ;;
        *) bad="$bad [the reasons: '$got']" ;;
    esac
    got="$(gate_affected_crates crates/jkb-index/src/lib.rs <"$m" 2>&1 >/dev/null)"
    case "$got" in
        *"jkb-core-extra (reads crates/jkb-index/src/lib.rs)"*) ;;
        *) bad="$bad [a cross-crate reader's reason: '$got']" ;;
    esac
    # A list that cannot be trusted is ALL for any path but the unread prefixes: missing, a line that
    # is not two fields, or a crate that is no member. A path under crates/ included, since the list
    # also names the crates reading another's files. GATE_CRATE_INPUTS overrides the workspace's.
    got="$(GATE_CRATE_INPUTS="$work/none18" gate_affected_crates scripts/other.sh <"$m" 2>/dev/null)"
    [ "$got" = ALL ] || bad="$bad [a missing list: got '$got']"
    got="$(GATE_CRATE_INPUTS="$work/none18" gate_affected_crates crates/jkb-cli/x.rs docs/y.md <"$m" 2>/dev/null | tr '\n' ' ')"
    [ "$got" = "ALL " ] || bad="$bad [a missing list, a path under crates/: got '$got']"
    got="$(GATE_CRATE_INPUTS="$work/none18" gate_affected_crates docs/y.md <"$m" 2>/dev/null | tr '\n' ' ')"
    [ -z "$got" ] || bad="$bad [a missing list, only an unread path: got '$got']"
    printf 'jkb-cli ui/a.json extra\n' >"$work/bad18"
    got="$(GATE_CRATE_INPUTS="$work/bad18" gate_affected_crates ui/b.json <"$m" 2>/dev/null)"
    [ "$got" = ALL ] || bad="$bad [a three-field line: got '$got']"
    printf 'jkb-cli\n' >"$work/bad18"
    got="$(GATE_CRATE_INPUTS="$work/bad18" gate_affected_crates ui/b.json <"$m" 2>/dev/null)"
    [ "$got" = ALL ] || bad="$bad [a one-field line: got '$got']"
    printf 'jkb-gone ui/a.json\n' >"$work/bad18"
    got="$(GATE_CRATE_INPUTS="$work/bad18" gate_affected_crates ui/a.json <"$m" 2>/dev/null)"
    [ "$got" = ALL ] || bad="$bad [a list naming no member: got '$got']"
    printf 'jkb-cli ui/a.json' >"$work/bad18"
    got="$(GATE_CRATE_INPUTS="$work/bad18" gate_affected_crates ui/a.json <"$m" 2>/dev/null | tr '\n' ' ')"
    [ "$got" = "jkb-cli jkb-core " ] || bad="$bad [a last line without a newline: got '$got']"
    mkdir -p "$work/nojq"
    got="$(PATH="$work/nojq" gate_affected_crates crates/jkb-cli/src/main.rs <"$m" 2>"$work/nojq.err" | tr '\n' ' ')"
    [ "$got" = "ALL " ] || bad="$bad [without jq: got '$got', wanted 'ALL']"
    grep -q 'jq not found: every crate treated as affected' "$work/nojq.err" \
        || bad="$bad [without jq it did not say so: $(cat "$work/nojq.err")]"
    if [ -z "$bad" ]; then
        ok "gate_affected_crates: a change, the crates reading a changed path outside their directory, their reverse dependencies and the every-crate scanner; build inputs, unknown crates, an untrustworthy input list and no jq mean ALL"
    else
        fail "gate affected" "$bad"
    fi
}

# --- 19. gate_select_suites: which shell suites the fast tier runs -----------------------------
case19() {
    local d="$work/suites19/scripts/tests" bad="" got
    mkdir -p "$d"
    printf '#!/bin/sh\n# no header here\n' >"$d/none.test.sh"
    printf '#!/bin/sh\n# fast-tier-paths: docs/* crates/jkb-cli/*\n' >"$d/hit.test.sh"
    printf '#!/bin/sh\n# fast-tier-paths: ui/x.ts\n' >"$d/ui.test.sh"
    # expect <wanted basenames, space-separated> <changed path>…
    expect() {
        local want="$1" t
        shift
        got=""
        while IFS= read -r t; do
            [ -n "$t" ] && got="$got${t##*/} "
        done <<<"$(gate_select_suites "$d" "$@")"
        [ "$got" = "$want" ] || bad="$bad [$*: got '$got', wanted '$want']"
    }
    expect "hit.test.sh none.test.sh " docs/a.md
    expect "hit.test.sh none.test.sh " crates/jkb-cli/src/deep/x.rs
    expect "none.test.sh ui.test.sh " ui/x.ts
    expect "none.test.sh " ui/y.ts crates/jkb-core/src/x.rs
    expect "none.test.sh " docs
    expect "hit.test.sh none.test.sh " scripts/tests/hit.test.sh
    expect "hit.test.sh none.test.sh ui.test.sh " scripts/lib.sh
    expect "hit.test.sh none.test.sh ui.test.sh " scripts/tests/harness.sh
    if [ -z "$bad" ]; then
        ok "gate_select_suites: no header always runs; a header glob (crossing /) selects; the suite itself, lib.sh and harness.sh select"
    else
        fail "gate suites" "$bad"
    fi
}

# --- 20. the runner reports every step ----------------------------------------------------------
# The gate stopped at its first failure under `set -e`, so a failing doctest hid every step after
# it. gate_step is driven here under `set -e`, as check.sh runs it: a failing step first, then a
# passing one, one needing the failed one, and a skipping one. Remove the continue-on-failure from
# gate_step (return the step's status) and the steps after the first are never reached.
#
# _gate_run <dir> <script> — run <script> in a fresh shell with lib.sh sourced and a ledger opened
# in <dir>, its stdout and status the case's to judge. The fixture never sees the caller's
# $JKB_CHECK_STEPS: under `jkb check run` that names the real run's steps file, and these ledgers,
# several failing on purpose, would write their steps into it, so jkb refused the passing run as
# one with a failing step. A case that wants the export names its file in $_GATE_STEPS (case26).
_gate_run() {
    local d="$1" steps="${_GATE_STEPS:-}"
    rm -rf "$d"
    mkdir -p "$d"
    env -u JKB_CHECK_STEPS ${steps:+"JKB_CHECK_STEPS=$steps"} \
        bash -c '. "$1/scripts/lib.sh"; gate_init "$2"; eval "$3"' _ "$repo_root" "$d" "$2" 2>/dev/null
}

case20() {
    local out rc bad="" form
    out="$(_gate_run "$work/g20a" '
        set -e
        s_fail() { false; echo "after-false"; }
        s_pass() { echo "passing"; }
        s_skip() { gate_skip "a reason"; echo "after-skip"; }
        gate_step "build" s_fail
        gate_step "one" s_pass
        gate_step --needs build "needs build" s_pass
        gate_step "two" s_skip
        gate_summary')"
    rc=$?
    [ "$rc" = 1 ] || bad="$bad [exit $rc, wanted 1]"
    case "$out" in *"after-false"*) bad="$bad [a step ran on past its own failing command]" ;; esac
    case "$out" in *"after-skip"*) bad="$bad [gate_skip did not end its step]" ;; esac
    case "$out" in *"All checks passed."*) bad="$bad [a failing run said All checks passed]" ;; esac
    for want in "FAIL  build" "PASS  one" "FAIL  needs build" "SKIP  two" "(exit 1)" \
        "(not run: needs build, which failed)" "(a reason)" "2 of 4 steps failed: build, needs build"; do
        case "$out" in *"$want"*) ;; *) bad="$bad [no '$want']" ;; esac
    done
    if [ -z "$bad" ]; then
        ok "gate_step runs every step under set -e and gate_summary lists each verdict and fails"
    else
        fail "gate runner: report-all" "$bad: $(printf '%s' "$out" | tr '\n' '|' | tail -c 600)"
    fi

    out="$(_gate_run "$work/g20b" '
        set -e
        s_pass() { :; }
        gate_step "a" s_pass
        gate_step --needs a "b" s_pass
        gate_summary')"
    rc=$?
    case "$rc:$out" in
        0:*"PASS  b"*"All checks passed.") ok "an all-passing run exits 0 and says All checks passed." ;;
        *) fail "gate runner: all pass" "rc=$rc: $out" ;;
    esac

    # A step's FAIL survives whatever process it ran in: the records are a file, not variables
    # that die with a pipe's, a subshell's, a `$(…)`'s or a background job's copy of the shell.
    bad=""
    for form in 'gate_step "b" s_fail | cat' '( gate_step "b" s_fail )' \
        'x="$(gate_step "b" s_fail)"' 'gate_step "b" s_fail & wait'; do
        out="$(_gate_run "$work/g20c" "
            set -e
            s_fail() { false; }
            s_pass() { :; }
            gate_step \"a\" s_pass
            $form
            gate_summary")"
        rc=$?
        case "$rc:$out" in
            1:*"FAIL  b"*"1 of 2 steps failed: b"*) ;;
            *) bad="$bad [$form: rc=$rc: $(printf '%s' "$out" | tr '\n' '|' | tail -c 200)]" ;;
        esac
    done
    if [ -z "$bad" ]; then
        ok "a step failing in a pipe, a subshell, a \$(…) or a background job still fails the run"
    else
        fail "gate runner: lost result" "$bad"
    fi

    out="$(_gate_run "$work/g20d" '
        s_pass() { :; }
        gate_step "a" s_pass
        _gate_line start killed-id "killed"
        gate_summary')"
    rc=$?
    case "$rc:$out" in
        1:*"FAIL  killed"*"started but never recorded a result"*)
            ok "a step that started and never recorded a result is a failure" ;;
        *) fail "gate runner: unfinished" "rc=$rc: $out" ;;
    esac

    out="$(_gate_run "$work/g20e" '
        s_pass() { :; }
        if gate_step "in a condition" s_pass; then :; fi
        gate_summary')"
    rc=$?
    case "$rc:$out" in
        1:*"FAIL  in a condition"*"called inside a condition"*)
            ok "a step started inside a condition, where set -e is ignored, is refused as a failure" ;;
        *) fail "gate runner: condition" "rc=$rc: $out" ;;
    esac

    out="$(_gate_run "$work/g20f" 'gate_summary')"
    rc=$?
    [ "$rc" = 1 ] && ok "a run of no steps is a failure" || fail "gate runner: empty" "rc=$rc: $out"
    out="$(env -u JKB_CHECK_STEPS bash -c '. "$1/scripts/lib.sh"; s() { :; }; gate_step a s; echo "rc=$?"; gate_summary; echo "rc=$?"' \
        _ "$repo_root" 2>/dev/null)"
    case "$out" in
        rc=1*rc=1) ok "with no ledger, gate_step refuses and gate_summary fails" ;;
        *) fail "gate runner: no ledger" "$out" ;;
    esac
    if (gate_skip "outside" >/dev/null 2>&1); then
        fail "gate runner: stray skip" "gate_skip outside a step returned 0"
    else
        ok "gate_skip outside a step is refused"
    fi
}
# --- 26. gate_summary hands `jkb check run` the steps ------------------------------------------
# With $JKB_CHECK_STEPS set, gate_summary appends one JSON line per ledger step to that file, in the
# order they started, with its status, seconds and detail; unset, it writes nothing anywhere. A name
# or a detail carrying a quote or a backslash still makes a JSON string that reads back as itself.
case26() {
    local out steps normalized bad="" want
    steps="$work/g26.steps"
    : >"$steps"
    out="$(_GATE_STEPS="$steps" _gate_run "$work/g26a" '
        s_pass() { :; }
        s_fail() { false; }
        s_skip() { gate_skip "pnpm not found"; }
        s_odd() { gate_skip "say \"hi\" \\ there"; }
        gate_step "rustfmt (check)" s_pass
        gate_step "tests" s_fail
        gate_step "ui" s_skip
        gate_step "a \"quoted\" step" s_odd
        _gate_line start killed-id "killed"
        gate_summary')"
    # A step's seconds are whatever the clock said; that they are a number is what is checked.
    normalized=$(sed 's/"secs":[0-9][0-9]*,/"secs":N,/' "$steps")
    for want in \
        '{"name":"rustfmt (check)","status":"pass","secs":N,"detail":null}' \
        '{"name":"tests","status":"fail","secs":N,"detail":"exit 1"}' \
        '{"name":"ui","status":"skip","secs":N,"detail":"pnpm not found"}' \
        '{"name":"a \"quoted\" step","status":"skip","secs":N,"detail":"say \"hi\" \\ there"}' \
        '{"name":"killed","status":"fail","secs":null,"detail":"started but never recorded a result"}'; do
        grep -qxF "$want" <<<"$normalized" || bad="$bad [no line $want]"
    done
    [ "$(wc -l <"$steps" | tr -d ' ')" = 5 ] || bad="$bad [$(wc -l <"$steps") lines, wanted 5]"
    if command -v jq >/dev/null 2>&1 && ! jq -e . "$steps" >/dev/null 2>&1; then
        bad="$bad [a line is not JSON]"
    fi
    case "$out" in *"FAIL  tests"*) ;; *) bad="$bad [the summary table is gone]" ;; esac
    if [ -z "$bad" ]; then
        ok "gate_summary writes one JSON step line per ledger step to \$JKB_CHECK_STEPS"
    else
        fail "gate runner: steps export" "$bad: $(tr '\n' '|' <"$steps")"
    fi
    mkdir -p "$work/g26b"
    out="$(env -u JKB_CHECK_STEPS bash -c '. "$1/scripts/lib.sh"; gate_init "$2"; s() { :; }; gate_step a s; gate_summary; ls "$2"' \
        _ "$repo_root" "$work/g26b" 2>/dev/null)"
    case "$out" in
        *"PASS  a"*) [ "$(printf '%s\n' "$out" | tail -n1)" = gate-ledger ] &&
            ok "without \$JKB_CHECK_STEPS gate_summary writes no steps" ||
            fail "gate runner: no export" "$out" ;;
        *) fail "gate runner: no export" "$out" ;;
    esac
    # And a fixture never writes into the steps file of the run it is part of: under `jkb check
    # run` the caller's $JKB_CHECK_STEPS is the real run's, and a fixture's failing step there made
    # jkb refuse the passing run.
    steps="$work/g26c.steps"
    : >"$steps"
    out="$(JKB_CHECK_STEPS="$steps" _gate_run "$work/g26c" 's() { false; }; gate_step t s; gate_summary')"
    case "$out" in
        *"FAIL  t"*) [ ! -s "$steps" ] &&
            ok "a gate fixture does not inherit the caller's \$JKB_CHECK_STEPS" ||
            fail "gate runner: steps leak" "the fixture wrote $(tr '\n' '|' <"$steps")" ;;
        *) fail "gate runner: steps leak" "$out" ;;
    esac
}
# --- 28. the scope is written as a plan, and a plan-only run runs nothing ---------------------
# `jkb check reuse` grants a recorded run only when it covered what the ASKING checkout's change
# reaches, and asks the gate itself for that scope (lib.sh's gate_plan_to): a run's tree is not its
# scope, because the fast tier measures the change from a --base ref that moves. First the runner:
# a scope function's gate_skip is a scope skip (the body never runs), its output otherwise is the
# plan's detail, and a failing one fails the step. Then check.sh, in a planted repository, measured
# the way review #68 was not: ui/ changed, so the plan runs the ui and names the path; ui/ unchanged,
# so it skips it — and a plan-only run calls no cargo but `cargo metadata`.
case28() {
    local out plan="$work/g28.plan" bad="" want h="$work/home28" r="$work/gate28" log="$work/g28.cargo"
    : >"$plan"
    out="$(_gate_run "$work/g28a" '
        gate_plan_to "'"$plan"'"
        sc_skip() { gate_skip "ui/ unchanged"; }
        sc_runs() { gate_paths_phrase ui/a.ts ui/b.ts; }
        sc_fail() { false; }
        body() { echo "BODY-$1"; }
        b1() { body 1; }; b2() { body 2; }; b3() { body 3; }; b4() { body 4; }
        gate_step --scope sc_skip "skipped by scope" b1
        gate_step --scope sc_runs "needed" b2
        gate_step --scope sc_fail "broken scope" b3
        gate_step "unscoped" b4
        gate_summary')"
    case "$out" in *BODY-1*|*BODY-3*) bad="$bad [a body ran past its scope]" ;; esac
    case "$out" in *BODY-2*BODY-4*) ;; *) bad="$bad [a needed body did not run]" ;; esac
    for want in "SKIP  skipped by scope" "PASS  needed" "FAIL  broken scope" "PASS  unscoped" "(ui/ unchanged)"; do
        case "$out" in *"$want"*) ;; *) bad="$bad [no '$want']" ;; esac
    done
    for want in \
        '{"name":"skipped by scope","status":"skip","secs":null,"detail":"ui/ unchanged"}' \
        '{"name":"needed","status":"pass","secs":null,"detail":"changes ui/a.ts, ui/b.ts"}' \
        '{"name":"broken scope","status":"fail","secs":null,"detail":"scope check exit 1"}' \
        '{"name":"unscoped","status":"pass","secs":null,"detail":null}'; do
        grep -qxF "$want" "$plan" || bad="$bad [no plan line $want]"
    done
    [ -z "$bad" ] && ok "gate_step --scope: a scope skip runs no body, and every step writes its plan line" \
        || fail "gate runner: scope" "$bad: $(tr '\n' '|' <"$plan")"
    bad=""
    : >"$plan"
    out="$(_gate_run "$work/g28b" '
        gate_plan_to "'"$plan"'" only
        sc_runs() { echo "changes x"; }
        b() { echo BODY; }
        gate_step --scope sc_runs "a" b
        gate_step "b" b
        gate_planning_only && echo PLANNING')"
    case "$out" in *BODY*) bad="$bad [a plan-only run ran a body]" ;; esac
    case "$out" in *PLANNING*) ;; *) bad="$bad [gate_planning_only said no]" ;; esac
    [ "$(wc -l <"$plan" | tr -d ' ')" = 2 ] || bad="$bad [$(wc -l <"$plan") plan lines, wanted 2]"
    case "$(_gate_run "$work/g28c" 'gate_plan_to "" only && echo ACCEPTED')" in
        *ACCEPTED*) bad="$bad [plan-only with no file was accepted]" ;;
    esac
    [ -z "$bad" ] && ok "gate_plan_to … only writes every plan line and runs no step" \
        || fail "gate runner: plan only" "$bad"
    # check.sh itself, planted, against a stub cargo that logs what it is asked.
    # The stub answers `cargo metadata` with a workspace of three crates (jkb-cli on jkb-types, and
    # jkb-core), so the crate steps' reach is a real selection, and fails anything else.
    mkdir -p "$h/.cargo" "$work/bin28"
    cat >"$work/meta28.json" <<META
{"workspace_root":"$r","packages":[
 {"name":"jkb-types","manifest_path":"$r/crates/jkb-types/Cargo.toml","dependencies":[]},
 {"name":"jkb-core","manifest_path":"$r/crates/jkb-core/Cargo.toml","dependencies":[]},
 {"name":"jkb-cli","manifest_path":"$r/crates/jkb-cli/Cargo.toml","dependencies":[{"name":"jkb-types","path":"$r/crates/jkb-types","kind":null}]}
]}
META
    printf '%s\n' '#!/bin/sh' "echo \"\$*\" >>'$log'" \
        "[ \"\$1\" = metadata ] && { cat '$work/meta28.json'; exit 0; }" 'exit 1' >"$work/bin28/cargo"
    chmod +x "$work/bin28/cargo"
    printf 'export PATH="%s:$PATH"\n' "$work/bin28" >"$h/.cargo/env"
    if ! _plant_gate_repo "$r" >/dev/null 2>&1; then
        fail "scope plan: plant" "could not plant a repository under $r"
        return
    fi
    _plan28() {
        : >"$plan"
        : >"$log"
        (cd "$r" && env -i HOME="$h" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/not-a-container" \
            JKB_CHECK_PLAN="$plan" JKB_CHECK_PLAN_ONLY=1 bash "$r/scripts/check.sh" --fast --base main >/dev/null 2>&1)
    }
    bad=""
    _plan28 || bad="$bad [plan-only exited $?]"
    grep -qF '{"name":"ui (typecheck + build + tests)","status":"skip","secs":null,"detail":"ui/ unchanged"}' "$plan" \
        || bad="$bad [docs-only: ui not skipped as unchanged]"
    grep -qF '{"name":"migration numbers (against the base'"'"'s tip)","status":"skip","secs":null,"detail":"crates/jkb-core/src/migrations/ unchanged"}' "$plan" \
        || bad="$bad [docs-only: the migration-numbers step not skipped as unchanged]"
    grep -vqE '^metadata ' "$log" && bad="$bad [plan-only ran cargo $(grep -vE '^metadata ' "$log" | head -n1)]"
    mkdir -p "$r/ui/app" && printf 'x\n' >"$r/ui/app/x.ts" && git_q -C "$r" add -A && git_q -C "$r" commit -qm ui
    _plan28 || bad="$bad [plan-only exited $?]"
    grep -qF '{"name":"ui (typecheck + build + tests)","status":"pass","secs":null,"detail":"changes ui/app/x.ts"}' "$plan" \
        || bad="$bad [ui changed: ui not planned to run with its path]"
    [ "$(wc -l <"$plan" | tr -d ' ')" = "$(grep -cE '^ *gate_step ' "$repo_root/scripts/check.sh" | awk '{print $1 - 4}')" ] \
        || bad="$bad [$(wc -l <"$plan") plan lines for the fast tier]"
    out="$(cd "$r" && env -i HOME="$h" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/not-a-container" \
        JKB_CHECK_PLAN_ONLY=1 bash "$r/scripts/check.sh" --fast --base main 2>&1)"
    [ "$?" = 2 ] || bad="$bad [plan-only with no plan file was not refused]"
    [ -z "$bad" ] && ok "check.sh plans the ui by what the change since --base touches, and a plan-only run builds nothing" \
        || fail "scope plan: check.sh" "$bad: $(tr '\n' '|' <"$plan" | tail -c 600)"
    # REACH, as data. A change to jkb-cli alone reaches jkb-cli (and jkb-core, which scans every
    # crate); the same tree measured from an older merge-base that also changed jkb-types reaches
    # jkb-types and its dependents too. Both plan the crate steps as `pass`, so only the reach tells
    # them apart — and `jkb check reuse` refuses the narrower run for the wider checkout on it
    # (check_run::cover). The shell tests' reach is the suites they select, by name.
    # The base moves to here first, so ui/ and the suites planted now are not part of the change.
    bad=""
    local step
    mkdir -p "$r/crates/jkb-cli/src" "$r/crates/jkb-types/src" "$r/scripts/tests"
    printf '# fast-tier-paths: crates/jkb-cli/*\n' >"$r/scripts/tests/cli.test.sh"
    printf '# fast-tier-paths: crates/jkb-types/*\n' >"$r/scripts/tests/types.test.sh"
    git_q -C "$r" add -A && git_q -C "$r" commit -qm suites && git_q -C "$r" branch -f main HEAD
    printf 'a\n' >"$r/crates/jkb-cli/src/a.rs" && git_q -C "$r" add -A && git_q -C "$r" commit -qm cli
    _plan28 || bad="$bad [plan-only exited $?]"
    want='"status":"pass","secs":null,"detail":"changes crates/jkb-cli/src/a.rs","reach":["jkb-cli","jkb-core"]}'
    for step in "clippy, default features (warnings are errors)" "tests (unit and integration, affected crates)"; do
        grep -qxF "{\"name\":\"$step\",$want" "$plan" || bad="$bad [narrow: no '$step' reaching jkb-cli and jkb-core]"
    done
    grep -qF '"name":"shell tests (scripts/tests)","status":"pass","secs":null,"detail":"changes crates/jkb-cli/src/a.rs (selects 1 suite(s))","reach":["cli.test.sh"]}' "$plan" \
        || bad="$bad [narrow: the shell tests do not reach cli.test.sh alone]"
    grep -q '"name":"clippy, the land runner in the release profile".*"reach"' "$plan" \
        && bad="$bad [the land clippy, whose reach is fixed, states one]"
    printf 'b\n' >"$r/crates/jkb-types/src/b.rs" && git_q -C "$r" add -A && git_q -C "$r" commit -qm types
    _plan28 || bad="$bad [plan-only exited $?]"
    for step in "clippy, default features (warnings are errors)" "tests (unit and integration, affected crates)"; do
        grep -qE "^\{\"name\":\"${step//[()]/.}\",\"status\":\"pass\".*\"reach\":\[\"jkb-cli\",\"jkb-core\",\"jkb-types\"\]\}\$" "$plan" \
            || bad="$bad [wide: '$step' does not reach jkb-cli, jkb-core and jkb-types]"
    done
    grep -qE '"name":"shell tests \(scripts/tests\)","status":"pass".*"reach":\["cli.test.sh","types.test.sh"\]\}$' "$plan" \
        || bad="$bad [wide: the shell tests do not reach both suites]"
    [ -z "$bad" ] && ok "check.sh states each crate step's reach as its crate list, and a wider change states a wider one" \
        || fail "scope plan: reach" "$bad: $(tr '\n' '|' <"$plan" | tail -c 900)"
    # A PLAN-ONLY RUN IS A READ, in the dev container too: the container marker present, every pool
    # holding a build and another checkout's warm lease on pool-2. The pool guard would write this
    # checkout's lease (displacing that one), may clean a pool over budget, waits when every pool is
    # busy and refuses below the disk floor; a plan-only run must reach none of it, whether the argv
    # names a pool or leaves the chooser to pick one.
    bad=""
    local ph="$work/home28c" n before after
    mkdir -p "$ph/.cargo" "$ph/.cache/jkb-pools" "$ph/repos"
    cp "$h/.cargo/env" "$ph/.cargo/env"
    : >"$work/marker28"
    for n in "" -pool-1 -pool-2 -pool-3; do
        mkdir -p "$ph/.cargo/target$n/debug" && printf 'warm\n' >"$ph/.cargo/target$n/debug/built"
    done
    printf '%s\t%s\t%s\n' "$(date +%s)" /elsewhere/checkout other-branch >"$ph/.cache/jkb-pools/target-pool-2.lease"
    before="$(cd "$ph" && find .cache .cargo -print0 | LC_ALL=C sort -z | xargs -0 ls -ld --time-style=+%s 2>/dev/null; cat .cache/jkb-pools/*)"
    # The default dir is what the chooser picks a pool for; the repos dir is the host disk it measures.
    for n in "CARGO_TARGET_DIR=$ph/.cargo/target-pool-2" "CARGO_TARGET_DIR=$ph/.cargo/target"; do
        : >"$plan"
        (cd "$r" && env -i HOME="$ph" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/marker28" "$n" \
            JKB_HOST_DISK_PATH="$ph/repos" JKB_POOL_WAIT_SECS=0 \
            JKB_CHECK_PLAN="$plan" JKB_CHECK_PLAN_ONLY=1 bash "$r/scripts/check.sh" --fast --base main \
            >"$work/g28c.out" 2>&1) || bad="$bad [$n: plan-only exited $?: $(tail -c 300 "$work/g28c.out")]"
        [ -s "$plan" ] || bad="$bad [$n: no plan written]"
        grep -qE 'refusing to build|waiting for|\blease|cleaning' "$work/g28c.out" \
            && bad="$bad [$n: the pool guard spoke: $(grep -E 'refusing to build|waiting for|\blease|cleaning' "$work/g28c.out" | head -n1)]"
    done
    after="$(cd "$ph" && find .cache .cargo -print0 | LC_ALL=C sort -z | xargs -0 ls -ld --time-style=+%s 2>/dev/null; cat .cache/jkb-pools/*)"
    [ "$before" = "$after" ] || bad="$bad [the pools or their leases changed: $(diff <(echo "$before") <(echo "$after") | head -n4 | tr '\n' '|')]"
    [ -z "$bad" ] && ok "a plan-only check.sh in the dev container touches no pool, lease or lock, and waits for none" \
        || fail "scope plan: the pool guard" "$bad"
}
# --- 21. every suite names its fast-tier paths, spelled right -----------------------------------
# A suite without the header always runs in the fast tier, and a misspelt header is no header: a
# suite would silently become always-run, or never be selected for the paths it meant. So every
# suite carries exactly one `# fast-tier-paths:` line, and a near-miss spelling is named.
#
# _tier_header_faults <file> — `missing`, `near-miss:<line>` or `duplicate`, or nothing.
_tier_header_faults() {
    local n
    n="$(grep -c '^# fast-tier-paths:' "$1")"
    grep -niE '^#[[:space:]]*fast[-_ ]?tier' "$1" | grep -vE '^[0-9]+:# fast-tier-paths:( |$)' \
        | sed 's/^/near-miss:/' || true
    case "$n" in
        0) echo missing ;;
        1) ;;
        *) echo duplicate ;;
    esac
}

case21() {
    local f faults bad="" seen=0 probe="$work/probe21.test.sh"
    printf '#!/bin/sh\n# fast-tier-path: docs/*\n' >"$probe"
    faults="$(_tier_header_faults "$probe" | tr '\n' ' ')"
    case "$faults" in
        *near-miss:2*missing*) ;;
        *) fail "tier header: detector" "a misspelt header read as [$faults], wanted a near-miss and missing"
           return ;;
    esac
    for f in "$repo_root"/scripts/tests/*.test.sh; do
        seen=$((seen + 1))
        faults="$(_tier_header_faults "$f" | tr '\n' ' ')"
        [ -z "$faults" ] || bad="$bad ${f##*/}: $faults;"
    done
    if [ "$seen" -lt 10 ]; then
        fail "tier header: coverage" "only $seen suite(s) found under scripts/tests"
    elif [ -n "$bad" ]; then
        fail "tier header: suites" "each suite needs exactly one '# fast-tier-paths: <glob>…' line:$bad"
    else
        ok "every shell suite carries one correctly spelt fast-tier-paths header ($seen)"
    fi
}

# --- a pipe into a quiet grep, under pipefail ----------------------------------------------
# `grep -q` exits at its FIRST match. A producer with more to write then dies on EPIPE, and
# `set -o pipefail` makes the pipeline report THAT — so a SUCCESSFUL match comes back as a failed
# test. Every occurrence is an inverted answer waiting for its input to grow.
#
# Two real instances, in two directories, found six days apart:
#
#   .container/run.sh          CI reported "run.sh no longer runs verify.sh" about a file that
#                              did, the invocation sitting at byte 23501 of 25810.
#   scripts/hooks/post-merge   announced "no build-affecting changes pulled — skipping setup.sh"
#                              on a pull that changed every crate in the repository.
#
# The first was fixed with a scan local to `.container/*.sh` matching only the
# `dc_strip_comments | grep -q` spelling. It could not have found the second: different spelling,
# different directory. Two half-guards with the bug in the gap between them is the shape this
# repository's own doc rules name as the defect, so there is ONE home, ONE glob and one message,
# and the container-local copy is gone (a pointer stands where it was).
#
# MEASURED, bash 5.2.21 on Linux, 30 trials per cell, match on the first line:
#
#                    4 KB   8 KB   16 KB   32 KB   64 KB   82 KB
#     pipefail       0/30   0/30    0/30   28/30   30/30   30/30
#     no pipefail    0/30   0/30    0/30    0/30    0/30    0/30
#
# Three things follow, and each shapes the rule. It is PROBABILISTIC — a band, not a threshold —
# so "our producer is small" is a claim about today's input. It is governed by the 64 KiB pipe
# buffer rather than by write sizes: `printf` writes in 120-290 byte pieces, and what decides it
# is whether the producer must BLOCK. And `pipefail` is the whole hazard: without it the
# producer's death changes nothing, because `grep -q`'s own status is what the shell reports.
#
# So the rule is conditioned on `pipefail` rather than blanket. That is not a softening — it is
# what makes the guard SELF-MAINTAINING. The three sites that survive it, both `.claude/hooks`
# scripts, are safe only because those files set no shell options, and the day somebody adds
# `set -o pipefail` to one this case fails and names the line. A blanket rule would have had to
# exempt them by directory instead, which is the same fact written where nothing checks it.
#
# The fix is always a here-string. `<<<` is a pipe at or below 65536 bytes and a temp file above
# (measured — the switch lands exactly on the pipe buffer), and it is safe either way for a reason
# unrelated to which: the shell finishes the write before the consumer is exec'd, and there is ONE
# command in the pipeline, so `pipefail` has no second status to take.
# ANCHORED TO A `set` COMMAND. Unanchored (`\<set\>[^#]*pipefail`) this matched PROSE: a comment
# reading "...because every caller happens to set `pipefail` --" satisfied it, which is how
# `.container/lib.sh` — shebang'd, sourced, and setting no options of its own — appeared to be in
# scope for a reason that had nothing to do with the code. Over-inclusion is the safe direction,
# so nothing was wrong; but the file was in scope by accident, and fixing the accident without
# fixing the rule would have dropped it out.
#
# It matches a line that BEGINS with `set`, which is not the same as "a `set` command": one inside
# a here-doc body or a quoted `bash -c '…'` script still counts. That is over-inclusion and so
# safe — the file is scanned, nothing is exempted — but it is not what the word "sets" suggests,
# and reading it that way is what produced the wrong account further down.
_sets_pipefail() { grep -qE '^[[:space:]]*set[[:space:]]+[^#]*pipefail' "$1"; }

# ASSEMBLED FROM HALVES so this file cannot match its own detector. A check that fails on an
# unmutated tree is the first thing a reader deletes, and this file has to spell the shape in
# order to look for it.
_racy_re() {
    printf '%s%s' '(^|[^|])\|&?[[:space:]]*(command[[:space:]]+)?[ef]?g' \
                  'rep([[:space:]]+-(-[a-z-]+|[A-Za-z]+))*[[:space:]]+(-[A-Za-z]*q[A-Za-z]*|--quiet|--silent)([[:space:]]|$)'
}

# The files the rule applies to: those that set `pipefail`, plus every SOURCED library, which runs
# under its caller's options and sets none of its own. `scripts/lib.sh` and
# `scripts/tests/harness.sh` are both in that second group and both are sourced by every suite
# here — a racy line added to either would run under pipefail while a file-local check saw a file
# with no `set` line at all. Membership is asserted by name below, because this half was wrong
# once already and nothing noticed.
# A file with NO SHEBANG cannot be run as a program — it can only be sourced, so it executes
# under its caller's shell options and is in scope whatever it does or does not `set` itself.
# That is a property of the file rather than a fact about who sources it, which is the whole
# reason to test it this way: the first version of this function parsed the `.`/`source` lines of
# every pipefail script to collect library basenames, and on
#
#     . "$(dirname "$0")/harness.sh"
#
# — how all five suites source the harness — it captured `$(dirname` as the filename. So
# `harness.sh` was outside the scope of the guard that names it, while the doc claimed the
# opposite and a planted line in `lib.sh` (sourced by an absolute path, hence parsed correctly)
# made it look verified. `shell_sources` already distinguishes the two kinds of file, so ask it
# rather than re-deriving the answer from a path.
_has_shebang() { case "$(head -c 2 "$1" 2>/dev/null)" in "#!") return 0 ;; *) return 1 ;; esac; }

# ...AND A SOURCED FILE THAT HAS ONE. "No shebang" identifies the libraries meant only to be
# sourced, but it is not the whole set: `.container/lib.sh` and `egress-lib.sh` carry a shebang
# (they are `--self-test`-able) and are sourced by scripts that set `pipefail`, so they run under
# it too. That is the dangerous direction — a racy line there would go unreported — and the earlier
# attempt at it is what shipped the `$(dirname` bug, so this time the basename is taken off the
# WHOLE argument rather than the first quote-free run, and the result is checked by name below.
#
# BY BASENAME, which over-includes and does not follow a variable. `lib.sh` and `setup.sh` each
# name two files in `shell_sources`, so sourcing either puts both in scope — the safe direction, a
# file scanned for nothing costs nothing. A source written through a variable cannot be followed at
# all; the one in this tree, `egress-lib.sh`'s `LIB="${BASH_SOURCE[0]}"`, is the file re-sourcing
# ITSELF in a child shell, so there is no second hop to miss.
#
# ONE of the four libraries rests on THIS CLAUSE ALONE: `.container/lib.sh`. Settled by running
# the code rather than reading it — disabling the clause and re-running names exactly that file
# and no other — because this sentence has now been wrong twice in opposite directions. It first
# said `egress-lib.sh` sets `pipefail` itself (it does not, in any sense that matters); corrected,
# it then said BOTH container libraries rest on this clause (they do not).
#
# The truth is stranger than either: `egress-lib.sh` IS admitted by the first clause, on a match
# its author never wrote as a shell option — line 366's `set -euo pipefail` inside a single-quoted
# `bash -c '…'` body in `under_trap`, which is script TEXT. So the file is in scope for a reason
# unrelated to what it does, and the clause that would cover it properly never gets consulted.
# Over-inclusion, therefore safe, and left alone — but not something to write down as though the
# detector understood the file.
#
# What made both wrong answers possible: I checked each with `_sets_pipefail`, the function under
# discussion. Verifying a claim about a detector with that detector is how the prose match two
# paragraphs up survived as long as it did, and it is why the claim above cites a command to run.
_sourced_by_scope() {
    local root="$1" f
    while IFS= read -r f; do
        _sets_pipefail "$f" || ! _has_shebang "$f" || continue
        # `-E`, BECAUSE THE ALTERNATION IS NOT PORTABLE IN A BASIC REGEX. This was written as a
        # BRE with an escaped alternation, and that is a GNU extension: BSD sed — every macOS
        # developer, and any BSD CI runner — reads it as a literal and the expression matches
        # NOTHING. `_sourced_by_scope` then returns the empty set, and every sourced library that
        # has a shebang and does not set `pipefail` itself silently leaves the racy-grep scan.
        #
        # MEASURED with GNU sed 4.9 `--posix`, which disables exactly the extensions BSD lacks:
        # the BRE form matched 0 of 3 real source lines, the `-E` form 3 of 3 both with and
        # without the flag. Found by `./scripts/check.sh` on macOS reporting `.container/lib.sh`
        # as outside the scan — and ONLY that file, because it is the one library of the four
        # that depends on this extraction: `scripts/lib.sh` and `harness.sh` have no shebang and
        # `.container/egress-lib.sh` sets `pipefail` itself, so all three stay in scope by other
        # arms. The membership assertion below is what caught it; the count floor could not.
        sed -E -n 's/^[[:space:]]*(\.|source)[[:space:]]+(.*)/\2/p' "$f" 2>/dev/null \
            | sed 's/[[:space:]]*#.*//; s/.*\///; s/["'"'"']*[[:space:]]*$//'
    done < <(shell_sources "$root") | grep -E '^[A-Za-z0-9._-]+$' | sort -u
}

_pipefail_scope() {
    local root="$1" f libs
    libs="$(_sourced_by_scope "$root")"
    while IFS= read -r f; do
        if _sets_pipefail "$f" || ! _has_shebang "$f" \
           || grep -qxF "${f##*/}" <<<"$libs"; then
            printf '%s\n' "$f"
        fi
    done < <(shell_sources "$root")
}

# A pipeline may be broken across lines in EITHER direction, and a line-oriented match sees only
# one of them. `  | grep -q x` on a continuation line is caught by the `(^|[^|])` alternation;
# `cat f |` followed by `    grep -q x` is the same pipeline written the other way and was not.
# So lines are joined on a trailing `|` before matching, and the reported number is the line the
# pipeline STARTS on, which is the one a reader has to go and edit.
_joined() {
    # A COMMENT NEVER JOINS, and this is not tidiness. `scripts/lib.sh` — in scope, no shebang —
    # has two comment lines ending in `|` at 1191 and 1201, the exclude and dispatch vocabulary
    # lists, in the very file whose code those comments describe. A racy pipeline written under one
    # of them would be joined into the comment, and the joined record then STARTS with `#`, so the
    # comment filter downstream drops both: the line-joining added to WIDEN this detector would
    # have narrowed it instead.
    #
    # Dropped rather than flushed, because bash allows a comment BETWEEN the halves of a continued
    # pipeline and the pipeline really does continue past it. Skipping keeps `cat f |` / `# why` /
    # `grep -q x` joined; flushing would break it in two and miss the hit. A comment can never be a
    # racy site itself, so losing it costs nothing.
    awk '
        /^[ \t]*#/ { next }
        {
            if (held == "") { ln = NR; cur = $0 } else { cur = held " " $0 }
            if (cur ~ /\|[ \t]*$/) { held = cur; next }
            held = ""
            printf "%d:%s\n", ln, cur
        }
        END { if (held != "") printf "%d:%s\n", ln, held }' "$1"
}

# One file, so case3 can drive it with a multi-line probe — a form the per-line loop cannot express.
_racy_in_file() {
    local re
    re="$(_racy_re)"
    # No trailing comment filter: `_joined`'s own `/^[ \t]*#/ { next }` already guarantees that no
    # emitted record begins with one, so the filter that used to sit here could not fire — measured
    # by deleting it, every assertion including the two comment FORMS still passed. Two
    # implementations of "a comment is not code", one unreachable, is one more than the next reader
    # should have to reason about.
    _joined "$1" 2>/dev/null | grep -E "$re"
}

_racy_sites() {
    local f
    while IFS= read -r f; do
        _racy_in_file "$f" | sed "s|^|${f}:|"
    done < <(_pipefail_scope "$1")
}

# --- a script that runs git must drop the caller's repository selection first ---------------
# `-C` DOES NOT PROTECT YOU, and that is the whole reason this case exists. An exported
# `GIT_WORK_TREE` outranks the working directory AND `-C`, so a script that carefully passes
# `-C "$REPO"` is still pointed wherever the caller's environment says.
#
# Measured on git 2.51.1, from inside a real repository with `GIT_WORK_TREE=<victim>` exported:
# `git switch feature` wrote the repository's tracked files into <victim>, and `git reset --hard`
# replaced a colliding file there — "MY UNSAVED WORK" became the repository's content, silently.
#
# `scripts/merge-queue.sh` had exactly that: nine bare git calls including two `reset --hard`,
# spawned by the swarm with the developer's environment inherited whole. Six review rounds of this
# branch went past it, because the only guard on this rule scanned `lib.sh` alone and matched only
# the spelling `git -C`. One home, one glob — the same correction the quiet-grep rule needed.
#
# A file satisfies the rule by dropping the selection itself (`unset`/`env -u`), by calling
# `isolate_git`, or by routing every git call through `lib.sh`'s `_git`. Those are the three
# spellings in the tree; a fourth would fail here and should, until somebody adds it deliberately.
_runs_git() {
    # COMMAND SUBSTITUTIONS ARE NOT QUOTED SPANS. The first version stripped `"[^"]*"` before
    # splitting, which removes `x="$(git rev-parse …)"` whole — so a script whose every git call is
    # written that way ran none, as far as this case could tell. MEASURED: a planted
    # `scripts/release.sh` doing `root="$(git rev-parse --show-toplevel)"` then
    # `rm -rf "$root/dist"` — two git calls, no scrub, a destructive operation on git's answer —
    # passed, and the `seen` floor did not move. The form is not exotic: `swarm-status.sh`'s
    # `REPO="$(git rev-parse …)"`, the very line the previous round scrubbed that file FOR, is
    # written exactly like it.
    #
    # So `$(`, backticks and `{` open a fragment before quotes are considered, and only then are
    # the remaining quoted spans blanked — which is still needed for the JSON string in
    # `auto-mode-test.sh`. The keyword strip covers the loop and grouping words, a leading
    # `VAR=value` assignment prefix, and the runners that take a command as an argument.
    #
    # A WRAPPER COUNTS AS AN INVOCATION. `harness.sh`'s `git_q() { git -c … "$@"; }` is how the
    # whole shell-test tree runs git, and by function-name alone that file looked like it never
    # touched git — exempting any future suite that used only the wrapper.
    local out rc
    out="$(awk '
        BEGIN { q = sprintf("%c", 39) }
        /^[[:space:]]*#/ { next }
        {
            # A TRAILING COMMENT IS NOT CODE, and it has to go before the backtick split. These
            # files are dense with prose about git, and a line ending
            #   echo done   # the tree comes from `git rev-parse --show-toplevel`
            # made `scripts/build.sh` — which runs no git and scrubs nothing — fail this case.
            # A false positive here reddens `check.sh` and CI for a comment, and will eject a
            # branch from the merge queue for one once the queue runs these suites.
            #
            # Quote-aware, because a pattern like grep -qE (caret)# is an ordinary line in this
            # tree and cutting at the first # anywhere would truncate it into nonsense. Walk the
            # line, track the quote state, cut at the first # outside quotes. `q` is built with
            # sprintf because this program is itself inside single quotes.
            cut = 0; inq = ""
            for (k = 1; k <= length($0); k++) {
                ch = substr($0, k, 1)
                if (inq == "") {
                    if (ch == "\"" || ch == q) { inq = ch }
                    else if (ch == "#" && (k == 1 || substr($0, k - 1, 1) ~ /[ \t]/)) {
                        cut = k; break
                    }
                } else if (ch == inq) { inq = "" }
            }
            if (cut > 0) { $0 = substr($0, 1, cut - 1) }

            # THREE PASSES, and the order is the whole trick. A command substitution opens a new
            # command CONTEXT while sitting inside quotes, so it must be split out BEFORE quoted
            # spans are blanked; but a JSON string like "Bash(git diff *)" must be blanked before
            # `(` is treated as a separator, or it becomes a fragment beginning `git `. Splitting
            # on `(` first breaks the second; blanking quotes first breaks the first.
            line = $0
            gsub(/\$\(/, "\n", line)
            gsub(/`/, "\n", line)
            n = split(line, outer, "\n")
            for (i = 1; i <= n; i++) {
                frag = outer[i]
                gsub(/"[^"]*"/, "", frag)
                gsub(/'"'"'[^'"'"']*'"'"'/, "", frag)
                gsub(/[;&|(){}]/, "\n", frag)
                m = split(frag, parts, "\n")
                for (j = 1; j <= m; j++) {
                    p = parts[j]
                    sub(/^[[:space:]]+/, "", p)
                    while (p ~ /^(if|then|do|done|else|elif|while|until|exec|time|env|sudo|command|xargs|!)[[:space:]]/) {
                        sub(/^[A-Za-z!]+[[:space:]]+/, "", p)
                        # `env` TAKES OPTIONS, and this loop used to stop at the first one.
                        # After the keyword is stripped from
                        # `env -u GIT_DIR -u GIT_INDEX_FILE git rev-parse`, what is left begins
                        # with `-u`, which is neither a keyword nor `git` — so a one-line
                        # scrubbed call was not a git call as far as this scan could tell, and
                        # its whole file was skipped before any verdict was reached: the
                        # file-level silent exemption this case has now closed three times.
                        # Nothing had shown it because the tree writes the multi-line form
                        # today, where `git` opens a line of its own. The `oneline` probe in
                        # case7 holds it. NO APOSTROPHES IN THIS BLOCK: the awk program around
                        # it is single-quoted, and one ends it.
                        while (p ~ /^-[uiS][[:space:]]+[A-Za-z_][A-Za-z0-9_]*[[:space:]]+/) {
                            sub(/^-[uiS][[:space:]]+[A-Za-z_][A-Za-z0-9_]*[[:space:]]+/, "", p)
                        }
                    }
                    while (p ~ /^[A-Za-z_][A-Za-z0-9_]*=[^[:space:]]*[[:space:]]+/) {
                        sub(/^[A-Za-z_][A-Za-z0-9_]*=[^[:space:]]*[[:space:]]+/, "", p)
                    }
                    if (p ~ /^git([[:space:]]|$)/) { print NR; exit }
                }
            }
        }' "$1")"
    rc=$?
    # A FILE THIS CANNOT READ IS NOT A FILE WITHOUT GIT. Every other arm of case6 keys off an
    # empty answer meaning "runs no git, nothing to check", so an awk that never ran produced
    # the most permissive verdict there is: a silent, file-level exemption from the only check
    # that asks this question at all. Measured on mawk 1.3.4: a file that cannot be opened exits 2
    # with an empty stdout, indistinguishable from a clean parse finding nothing. Binary content
    # is NOT this case; mawk reads it without complaint and returns 0.
    #
    # ONE ARRIVAL PATH, not the three an earlier version of this comment listed. `shell_sources`
    # guards every candidate with `[ -f "$f" ] || continue`, and `-f` follows symlinks, so a
    # dangling symlink never gets here; an extensionless file is opened again by the shebang
    # sniff. A name ending `.sh` short-circuits ahead of that sniff and is emitted unopened, so an
    # unreadable one is the single shape that reaches this function — and the one case7 probes.
    #
    # Reported as its own word rather than as "runs git", so the failure names the real problem
    # instead of sending somebody to add a scrub to a file they cannot open.
    if [ "$rc" -ne 0 ]; then printf 'unreadable\n'; return 0; fi
    printf '%s\n' "$out"
}

# The file must KNOW about the selection, by any of the three spellings the tree uses. Deliberately
# file-level and not per-call: `scripts/hooks/post-merge` makes BOTH kinds of ask on purpose — an
# ambient `git rev-parse --show-toplevel` to learn what tree it is standing in, and a scrubbed
# `env -u …` one to learn which repository that tree belongs to — and telling those apart is the
# entire subject of that file. A check that demanded every call be scrubbed would be wrong about
# the one script that has thought hardest about this.
# EVERY NAME, not one token. This asked only for `GIT_WORK_TREE`, so the six-name widening that
# round 30 made in three production shell files was pinned by nothing: measured, reverting it in
# `merge-queue.sh`, `swarm-status.sh` and `lib.sh`'s `_git` all at once left all five suites at 0
# FAIL. The three that say which PART of a repository are exactly the ones round 28 measured
# rewriting a victim's index, so a check that stops at the first name is a check for the harm this
# rule no longer considers the whole harm.
#
# The set is read from `gitrepo::REPO_SELECTION_VARS` rather than written here, so a seventh name
# added in Rust makes these shell files fail until they carry it too — the cross-language relation
# `case_rust_twin` gives the fixtures, applied to the production scripts.
_selection_vars() {
    sed -n '/^pub(crate) const REPO_SELECTION_VARS/,/^\];/p' \
        "$repo_root/crates/jkb-cli/src/gitrepo.rs" | grep -oE '"GIT_[A-Z_]+"' | tr -d '"'
}

# A COUNT PREMISE, because an empty extraction is a PASS here and not a failure. `_selection_vars`
# reads a Rust constant with a `sed` range anchored on `^pub(crate) const REPO_SELECTION_VARS`; a
# visibility change to `pub`, a rename, a module move or an attribute line above it makes that
# range match nothing, `_first_scrub_line`'s name loop runs zero times, its `END` block finds
# nothing missing and prints `0`, and every file scrubs "at line 0" — above its first git call,
# whatever that is. Measured: with that one-word edit and this guard removed, case6 reports
# "ok … (8)" while `merge-queue.sh` carries no scrub at all.
#
# The sibling `case_rust_twin` got exactly this premise in the same commit, for exactly this
# reason, and this one did not. It is no longer the only thing holding it: case7 builds its
# probes from the same extraction, so an empty one also makes `late.sh` and `bare.sh` report
# `scrubbed` and fails there too. Measured, with this guard disabled — two assertions red, not
# eight files silently exempt.
_require_selection_vars() {
    local n
    n="$(_selection_vars | grep -c .)"
    [ "$n" -ge 6 ] && return 0
    fail "gitenv: vars-premise" "read $n name(s) from REPO_SELECTION_VARS in gitrepo.rs, expected \
at least 6 — the extraction is broken, not the code, and an empty list would make every script \
below comply vacuously"
    return 1
}

# THE LINE BY WHICH THE SCRUB IS COMPLETE, or `none` if it never is. Prints the LAST of the six
# names' drop lines, because six names dropped is one event and it has not happened until the
# sixth one has: a file that drops one name at the top and the other five below its first git
# call is `late`, and taking the first line would call it scrubbed.
#
# CONTINUATIONS ARE JOINED, because `unset A B C \` + newline + `D E F` is how all three
# production scripts spell it and the second physical line carries no `unset` keyword — unjoined,
# five of the six names are never seen at all and the file reads as `exposed`. Measured: deleting
# the join line turns case7's `cont.sh` probe from `scrubbed` into `exposed`.
#
# The number reported for a joined line is where it BEGAN, and the previous answer — where it ends
# — was wrong in the one shape that matters most. I dismissed the distinction on the grounds that
# "a git call cannot sit between the two halves of a continuation". It can BE the second half:
#
#     root="$(env -u GIT_DIR ... \
#             -u GIT_INDEX_FILE ... \
#             git rev-parse --show-toplevel)"
#
# is the canonical inline scrub, and `_runs_git` reports the git call on the line the command
# appears on, which is also the line the joined scrub ends on. `[ n -lt n ]` is false, so a fully
# scrubbed call verdicts `late` — reported as exposed for scrubbing correctly. `scripts/lib.sh`'s
# `_git` and `post-merge`'s `common_of` are both this shape and escaped only because they reach an
# earlier arm. Taking the START line is right on its own terms too: the drop is what the reader is
# being asked about, and it starts where the `unset`/`env -u` keyword is.
#
# Comments are skipped where they are read, not by filtering the file first, because a filtered
# file has no line numbers and a line number is the entire point of this helper.
_first_scrub_line() {
    awk -v names="$(_selection_vars | tr '\n' ' ')" '
        BEGIN { nn = split(names, N, " ") }
        {
            if (acc == "" && $0 ~ /^[[:space:]]*#/) { next }
            if (acc == "") { start = NR }
            line = (acc == "") ? $0 : acc " " $0
            if (line ~ /\\$/) { sub(/\\$/, "", line); acc = line; next }
            acc = ""
            for (i = 1; i <= nn; i++) {
                if (i in seen) { continue }
                re = "(^|[ \t])(unset|-u)([ \t]+[A-Za-z_]+)*[ \t]+" N[i] "([ \t]|$)"
                if (line ~ re) { seen[i] = start }
            }
        }
        END {
            mx = 0
            for (i = 1; i <= nn; i++) {
                if (!(i in seen)) { print "none"; exit }
                if (seen[i] > mx) { mx = seen[i] }
            }
            print mx
        }' "$1"
}

# THE VERDICT, as a word, because "compliant" was hiding three different things and two of them
# were not compliance. `$2` is the line of the file's first git call, from `_runs_git`.
#
#   wrapper    the file defines `_git()` and that definition drops all six, or it routes its
#              calls through a wrapper checked elsewhere; ordering is not the question
#   leaky-wrapper  the file defines `_git()` and that definition does NOT drop all six — the one
#              failure every caller of it inherits silently
#   scrubbed   the file drops all six names itself, and does it BEFORE its first git call
#   ambient    the file declares that git itself hands it the selection and reading it is the job
#   late       drops all six, but only after a git call has already run under the caller's
#   exposed    never drops them at all
#
# `late` is the arm this was missing. The check asked whether the six names appear ANYWHERE, so a
# script that ran `git rev-parse --show-toplevel` at line 10 and scrubbed at line 200 passed — and
# line 10 is the call whose answer everything downstream is scoped to. case1 has made exactly this
# correction for `cargo` already ("a source line BELOW the first invocation reads as compliant and
# is not"); this is the same rule, arrived at from the other end.
# THE FILE THAT DEFINES THE WRAPPER IS THE ONE FILE THAT MUST NOT BE TAKEN ON TRUST. `wrapper`
# used to be granted by grepping for the wrapper's NAME, which is the proxy-versus-claim mistake
# `install_chainer` documents at length one directory over: matching `^_git()` says a wrapper is
# here, not that it scrubs. MEASURED: strip five of the six names from `scripts/lib.sh`'s `_git`
# and this whole suite stayed green — the one wrapper every other shell call site routes through
# was the only file nothing asked. That is exactly the round-30 drift this case exists to close,
# and the comment above claiming a seventh name "makes these shell files fail until they carry it
# too" was false of the most important one.
#
# So the definition is asked the same question every other file is asked: does it drop all six?
# `isolate_git` keeps the name-grep because its own scrub IS pinned, by `harness.test.sh`'s
# `case_rust_twin`, against Rust's `MUST_DROP`. A file that merely CALLS either wrapper is taken
# on trust deliberately — the trust is now backed by a check on the thing being trusted.
_defines_git_wrapper() { grep -qE '^_git\(\)' <<<"$(grep -vE '^[[:space:]]*#' "$1")"; }

_wrapper_scrubs() {
    local f="$1" body rc
    body="$work/wrapper-body.$$"
    sed -n '/^_git()/,/^}/p' "$f" >"$body"
    [ "$(_first_scrub_line "$body")" != none ]; rc=$?
    rm -f "$body"
    return "$rc"
}

_selection_verdict() {
    local f="$1" gitline="$2" scrubline
    # A LINE NUMBER OR NOTHING DOING. The order comparison below is `[ "$scrubline" -lt
    # "$gitline" ]`, and `test` handed a non-numeric operand writes to stderr and returns 2 —
    # which `&&`/`||` reads as false, so the file would be reported `late` on the strength of a
    # bad argument rather than a bad scrub. `_runs_git` answers with a number, an empty string
    # (no git here) or `unreadable`, and only the first is a question this function can answer.
    case "$gitline" in
        ''|*[!0-9]*) printf 'no-git-line\n'; return 0 ;;
    esac
    # A wrapper that scrubs, or a suite-wide isolation call, satisfies it for the whole file —
    # but only as CODE. Grepping the raw file meant a comment mentioning `isolate_git` or
    # `_git -C` exempted a script from the six-name requirement, and every one of these files is
    # heavily commented about exactly those names.
    if _defines_git_wrapper "$f"; then
        _wrapper_scrubs "$f" && printf 'wrapper\n' || printf 'leaky-wrapper\n'
        return 0
    fi
    # A CALL, NOT A MENTION — AND NOT THIS FILE'S OWN PATTERN. The exemption matched the literal
    # names anywhere in a file's code, and the code that does the matching is itself a file with
    # those names in it: `dev-scripts.test.sh` certified ITSELF as scrubbed, which is how case9's
    # unscrubbed `git init` sat under a green case6. The names are assembled from pieces so this
    # file never contains either literal, and the shapes required are call shapes — the wrapper at
    # the start of a command, or `isolate_git` followed by an argument — so naming one in prose or
    # in a pattern is not a claim to route through it.
    local _iso _gitw
    _iso="isolate""_git"
    _gitw="_git""[[:space:]]+-C"
    if grep -qE "(^|[;&|(){}[:space:]])($_iso[[:space:]]+[^[:space:]]|$_gitw)" \
        <<<"$(grep -vE '^[[:space:]]*#' "$f")"; then printf 'wrapper\n'; return 0; fi
    scrubline="$(_first_scrub_line "$f")"
    [ "$scrubline" != none ] || { printf 'exposed\n'; return 0; }
    # THE ONE DECLARED EXCEPTION, and it has to be declared. `scripts/hooks/post-merge` is
    # INVOKED BY GIT with the repository selection already set, and reading it is that file's
    # whole subject: it makes an ambient ask to learn what tree it was handed and a scrubbed one
    # to learn which repository that tree belongs to. Scrubbing at its top would delete the first
    # question. It passed this case anyway — on the strength of `common_of`'s `env -u` list, a
    # helper that has nothing to do with its earlier bare calls — so the file was credited for a
    # scrub that covers one call site out of many, by accident rather than by decision.
    #
    # The marker exempts a file from the ORDER rule only. The six names must still all be
    # dropped somewhere in it, which is what keeps `post-merge` in step when a seventh name is
    # added to `REPO_SELECTION_VARS`. case6 counts these and says how many there are, so a second
    # file quietly acquiring the marker is visible in the ok line rather than inside the check.
    if grep -qE '^[[:space:]]*#[[:space:]]*case6-ambient:' "$f"; then printf 'ambient\n'; return 0; fi
    [ "$scrubline" -lt "$gitline" ] && { printf 'scrubbed\n'; return 0; }
    # SAME LINE IS NOT LATE, when the scrub is part of the call. `env -u GIT_DIR … git rev-parse`
    # written on one line puts both on line n, and strict `<` called it `late` — a call scrubbed
    # in the strongest way there is, reported as exposed. But the line number alone cannot settle
    # it, because `git rev-parse; unset GIT_DIR` is also one line and is genuinely late. So for
    # this one case the position within the line decides: the scrub must appear before the git
    # token with no command separator between them, which is the difference between `env -u X git`
    # and `git …; unset X`. Both spellings are probed in case7.
    [ "$scrubline" -eq "$gitline" ] && _scrub_precedes_on_line "$f" "$gitline" \
        && printf 'scrubbed\n' || printf 'late\n'
    return 0
}

# _scrub_precedes_on_line <file> <line> — true when, on that line, a selection drop appears to the
# left of the git token and nothing separates the two into different commands.
_scrub_precedes_on_line() {
    awk -v ln="$2" '
        NR != ln { next }
        {
            gp = match($0, /(^|[^A-Za-z_-])git[[:space:]]/)
            if (gp == 0) { exit 1 }
            pre = substr($0, 1, gp)
            if (pre !~ /(unset|-u)[ \t]+GIT_[A-Z_]+/) { exit 1 }
            if (pre ~ /[;&|]/) { exit 1 }      # a separator means a different command
            exit 0
        }
        END { if (NR < ln) exit 1 }' "$1"
}

# THE FILES ALLOWED TO DECLARE THEMSELVES AMBIENT, written down here rather than counted.
#
# The marker was introduced with a count in the ok line as its only control, and I claimed in a
# comment that the count WAS the control. It is not: a number in a string no assertion reads is
# not a check. MEASURED — move `merge-queue.sh`'s `unset` block to the end of the file, leave a
# `# case6-ambient:` line where it was, and the suite stays green printing "(8 script(s), 2
# declared ambient)". That file runs git against whatever branch and worktree the swarm hands it,
# and its whole trace of opting out would be one digit nobody diffs.
#
# So the exemption set is pinned the way this tree pins its other cross-file lists: literally, and
# by equality, so ACQUIRING the marker fails as loudly as losing it. Adding a file here is a
# deliberate edit in a review, which is the only way an exemption should ever be granted.
# `scripts/hooks/pre-push` is here for the reason `post-merge` is: git runs it with the selection
# already set, and its one ambient ask (`--git-common-dir`) is how it learns which repository is
# pushing. Everything after that ask drops all six names, in its `g` helper.
AMBIENT_ALLOWED="scripts/hooks/post-merge scripts/hooks/pre-push"

case6() {
    local f bad="" unread="" ambient="" seen=0 ordered=0 wrapped=0 gitline verdict
    _require_selection_vars || return
    while IFS= read -r f; do
        gitline="$(_runs_git "$f")"
        if [ "$gitline" = unreadable ]; then
            unread="$unread ${f#"$repo_root"/}"
            continue
        fi
        [ -n "$gitline" ] || continue
        seen=$((seen + 1))
        verdict="$(_selection_verdict "$f" "$gitline")"
        case "$verdict" in
            wrapper) wrapped=$((wrapped + 1)) ;;
            scrubbed) ordered=$((ordered + 1)) ;;
            ambient) ambient="$ambient ${f#"$repo_root"/}" ;;
            *) bad="$bad ${f#"$repo_root"/}:$gitline($verdict)" ;;
        esac
    done < <(shell_sources "$repo_root")
    if [ -n "$unread" ]; then
        fail "gitenv: unreadable" "these files are in the gate's own file list and could not be \
read, so every check below skipped them silently rather than failing:$unread"
    elif [ "$seen" -lt 5 ]; then
        fail "gitenv: coverage" "only $seen script(s) were found to run git at all, so this case \
asserts almost nothing — the glob or the git detector has regressed"
    elif [ -n "$bad" ]; then
        fail "gitenv: unscrubbed" "these scripts run git at the line shown without the caller's \
repository selection having been dropped first, so an exported GIT_WORK_TREE redirects them. A -C \
flag does not help, it is outranked. \`exposed\` never drops the six names; \`late\` drops them, but \
below a git call that has already answered about the wrong repository; \`leaky-wrapper\` means the \
file DEFINES _git and that definition does not drop all six, which every caller of it inherits \
without knowing. Move the unset above the first call, fix the wrapper where it is defined, or — \
if git itself hands this file the selection and reading it is the point — say so with a \
\`# case6-ambient:\` line and add the file to AMBIENT_ALLOWED:$bad"
    elif [ "${ambient# }" != "$AMBIENT_ALLOWED" ]; then
        fail "gitenv: ambient-set" "the files declaring \`# case6-ambient:\` are '${ambient# }' \
but the reviewed set is '$AMBIENT_ALLOWED'. That marker exempts a file from the ordering rule, so \
acquiring one is a decision, not a detail — add it to AMBIENT_ALLOWED in the same change that \
adds it to the file, and say in docs/git-hooks-installer.md why that file reads the selection git \
hands it"
    else
        # THE SENTENCE CLAIMS ONLY WHAT WAS ASKED. It used to say every script "drops the caller's
        # repository selection first, above that call" over a population of which most were never
        # order-checked at all — 5 of 8 satisfy the rule through a wrapper and 1 is ambient, so
        # the ordering comparison ran on two files while the sentence spoke for eight. The
        # breakdown is the honest form, and it also makes the shape visible: if `ordered` ever
        # reaches 0 because everything routed through `_git`, the line says so instead of reading
        # exactly as it does today. The arms stay covered either way — case7 drives each of them
        # against a planted file, which is where the logic is pinned, not here.
        ok "every script that runs git drops the caller's repository selection first ($seen: \
$wrapped via a checked wrapper, $ordered scrubbed above the call, $(printf '%s' "$ambient" | wc -w) \
declared ambient)"
    fi
}

# --- 7. every verdict case6 can reach, driven against a file that produces it ---------------
# Same reasoning as case0, which says it for the cargo detector: a detector nothing tests is a
# silent exemption one level up. case6 grew from a boolean to five words and three of those words
# are new, so three arms of it had never been observed to fire. `late` in particular was written
# to catch a shape no file in the tree has, which is exactly the arm that rots.
#
# The marker is spelled with a placeholder and substituted in, so this suite's own source never
# contains the literal — the same reason case3 writes `PIPE` where the pipe belongs. Without that,
# a file explaining the marker would claim it, which is the comment-versus-code confusion
# `_selection_verdict` already had to be corrected for once.
#
# The six names come from `_selection_vars`, not from a list written here: a probe that drops a
# hard-coded six would stop being a `scrubbed` probe the day a seventh name is added, and would
# fail as `late` while telling the reader nothing about ordering.
case7() {
    local d="$work/verdicts" names first_git v got want bad=""
    mkdir -p "$d"
    names="$(_selection_vars | tr '\n' ' ')"

    local g
    g="$(printf 'g%sit' '')"          # never the literal, for the reason in the header above
    # THE WRAPPER PROBE DEFINES THE WRAPPER, because a file that only CALLS `_git` and never
    # spells the command has no first-git line at all, and case6 skips it before any verdict is
    # reached — the first version of this probe was that file, and `_selection_verdict`'s refusal
    # of a missing line number is what said so. `lib.sh` is the real shape: it defines the
    # wrapper, so the bare call inside the definition is what the scan finds.
    #
    # AND IT SCRUBS, because the second version of this probe did not — `_git() { command git
    # "$@"; }` — and case7 asserted its verdict was `wrapper`, which pinned the hole that let a
    # `lib.sh` stripped to one name pass. A probe is an assertion about what is correct, so a
    # permissive probe does not merely miss a defect, it certifies one. Its leaky sibling below
    # is the same file with the scrub removed, and it must NOT come back `wrapper`.
    {
        printf '#!/bin/sh\n_%s() {\n    env \\\n' "$g"
        _selection_vars | sed 's/^/        -u /;s/$/ \\/'
        printf '        %s "$@"\n}\n_%s -C "$r" rev-parse --show-toplevel\n' "$g" "$g"
    } >"$d/wrap.sh"
    printf '#!/bin/sh\n_%s() { command %s "$@"; }\n_%s -C "$r" rev-parse --show-toplevel\n' \
        "$g" "$g" "$g" >"$d/wrap-leaky.sh"
    printf '#!/bin/sh\nunset %s\n%s rev-parse --show-toplevel\n' "$names" "$g" >"$d/top.sh"
    printf '#!/bin/sh\n%s rev-parse --show-toplevel\nunset %s\n' "$g" "$names" >"$d/late.sh"
    printf '#!/bin/sh\n%s rev-parse --show-toplevel\n' "$g" >"$d/bare.sh"
    sed -e 's/MARK/case6-ambient/' -e 's/GITCMD/git/' >"$d/amb.sh" <<'AMB'
#!/bin/sh
# MARK: GITCMD hands this one its selection on purpose.
GITCMD rev-parse --show-toplevel
AMB
    printf 'unset %s\n' "$names" >>"$d/amb.sh"
    # The marker excuses the ORDER and nothing else: a file claiming it while dropping none of
    # the names is still exposed. Otherwise the marker would be a way to turn the case off.
    sed -e 's/MARK/case6-ambient/' -e 's/GITCMD/git/' >"$d/amb-bare.sh" <<'AMBBARE'
#!/bin/sh
# MARK: claims the exemption but drops nothing.
GITCMD rev-parse --show-toplevel
AMBBARE
    # A CONTINUATION IS ONE EVENT, and the second line of one carries no `unset` keyword. This is
    # how all three production scripts spell the drop, so without the join five of the six names
    # go unseen and every one of them reads as `exposed`. Split at the name that must land last.
    {
        printf '#!/bin/sh\nunset %s \\\n' "${names%% *}"
        printf '      %s\n' "${names#* }"
        printf '%s rev-parse --show-toplevel\n' "$g"
    } >"$d/cont.sh"

    # THE INLINE SCRUB, where the git command IS the continuation's second half. This is the
    # shape `lib.sh`'s `_git` and `post-merge`'s `common_of` are both written in, and with
    # `_first_scrub_line` reporting the END of a joined line it verdicted `late` — a correctly
    # scrubbed call reported as exposed. Neither real file showed it, because both reach an
    # earlier arm; nothing covered it until this probe.
    {
        printf '#!/bin/sh\nroot="$(env \\\n'
        _selection_vars | sed 's/^/    -u /;s/$/ \\/'
        printf '    %s rev-parse --show-toplevel)"\n' "$g"
    } >"$d/inline.sh"

    # ...and the same scrub written on ONE line, which `_runs_git` did not see as a git call at
    # all until the `env -u NAME` strip above. Its verdict is not the point; that it reaches a
    # verdict is.
    printf '#!/bin/sh\nroot="$(env %s %s rev-parse --show-toplevel)"\n' \
        "$(_selection_vars | sed 's/^/-u /' | tr '\n' ' ')" "$g" >"$d/oneline.sh"

    # ...and the one-line form where the scrub comes AFTER the call, which is genuinely late and
    # must not be rescued by sharing a line number with it.
    printf '#!/bin/sh\n%s rev-parse --show-toplevel; unset %s\n' "$g" "$names" >"$d/sameline-after.sh"

    for v in wrap:wrapper wrap-leaky:leaky-wrapper top:scrubbed late:late bare:exposed \
             amb:ambient amb-bare:exposed cont:scrubbed inline:scrubbed oneline:scrubbed \
             sameline-after:late; do
        want="${v#*:}"
        first_git="$(_runs_git "$d/${v%%:*}.sh")"
        got="$(_selection_verdict "$d/${v%%:*}.sh" "$first_git")"
        [ "$got" = "$want" ] || bad="$bad ${v%%:*}.sh(want=$want got=$got)"
    done
    if [ -n "$bad" ]; then
        fail "gitenv: verdicts" "case6's verdict for these planted files is not the one the file \
was written to produce, so an arm of this check is not the arm it reports:$bad"
    else
        ok "every verdict case6 reaches is produced by a file written to produce it"
    fi

    # ...and the answer for a file that cannot be read at all, which used to be "runs no git".
    #
    # A `*.sh` AT MODE 000, which is the only shape that can actually arrive. The first version of
    # this probe used a dangling symlink, and `shell_sources` never emits one: every candidate is
    # guarded by `[ -f "$f" ] || continue` and `-f` follows symlinks. For an extensionless file
    # the shebang sniff opens it too, so that is filtered as well. What is NOT filtered is a file
    # ending `.sh` — the extension short-circuits ahead of the sniff and emits it unopened — so an
    # unreadable one reaches `_runs_git` and nothing else. Driving the arm with a file the gate
    # drops proved the arm worked on an input it will never see.
    #
    # Skipped as root, which can read a 000 file, so the probe would silently assert nothing.
    printf '#!/bin/sh\n%s status\n' "$g" >"$d/locked.sh"
    chmod 000 "$d/locked.sh"
    if [ "$(id -u)" = 0 ]; then
        ok "(skipped as root: mode 000 does not stop root reading, so this arm cannot be probed here)"
    else
        got="$(_runs_git "$d/locked.sh" 2>/dev/null)"
        if [ "$got" = unreadable ]; then
            ok "and a file the scan cannot open is named, not silently exempted"
        else
            fail "gitenv: unreadable-arm" "an unreadable .sh in the file list answered '$got', \
which case6 reads as 'runs no git' and skips — the file-level exemption this arm exists to close"
        fi
    fi
    chmod 644 "$d/locked.sh"
}

# --- 3. the detector, against every spelling it has to be right about ----------------------
# Same reasoning as case0: a detector nothing tests is a silent exemption one level up. The probe
# is written with `PIPE` where the character belongs and substituted in, so this suite's own source
# never contains the shape and the real scan can never report this file.
case3() {
    local probe="$work/racy.sh" n hit want_hit want_miss re
    re="$(_racy_re)"
    sed 's/PIPE/|/g' >"$probe" <<'FORMS'
  PIPE grep -qE 'x'
printf '%s' "$1" PIPE grep -Eq "$RE"
docker inspect x 2>/dev/null PIPE grep -q true
cat f PIPEgrep -q x
cat f PIPE egrep -q x
cat f PIPE fgrep -q x
cat f PIPE command grep -q x
cat f PIPE& grep -q x
cat f PIPE grep --quiet x
cat f PIPE grep --silent x
printf '%s' "${a[@]}" PIPE grep -qxF -- "$w"
sed -n 1p f PIPE grep -q -- --flag
grep -qE 'x' <<<"$changed"
  PIPEPIPE grep -qF -- "$b" <<<"$(cat x)"
procsub_safe='jqPIPEsedPIPEawkPIPEgrepPIPEcat'
grep -q -- '--print-target' "$gen"
  PIPE grep -vE '^[0-9]+:' PIPE head -1
cat f PIPE grep -c .
cat f PIPE grep -E 'x'
# a comment about PIPE grep -q here
  # PIPE grep -qE 'indented comment'
cat f PIPE sed -n 1p
FORMS
    want_hit=""; want_miss=""
    n=0
    while IFS= read -r line; do
        n=$((n + 1))
        printf '%s\n' "$line" >"$work/one.sh"
        hit="$(_racy_in_file "$work/one.sh")"
        if [ "$n" -le 12 ]; then
            [ -n "$hit" ] || want_hit="$want_hit $n"
        else
            [ -z "$hit" ] || want_miss="$want_miss $n"
        fi
    done <"$probe"
    [ "$n" -eq 22 ] || fail "pipefail: forms-premise" "read $n form(s), expected 22"
    if [ -n "$want_hit" ]; then
        fail "pipefail: forms-miss" "these real spellings of the idiom are not seen, so a script \
using one is silently exempted:$want_hit"
    elif [ -n "$want_miss" ]; then
        fail "pipefail: forms-false" "these safe lines were read as the idiom, which is how a \
guard gets deleted:$want_miss"
    else
        ok "the quiet-grep detector sees every spelling of the idiom, and no safe neighbour"
    fi

    # ...and BOTH continuation directions, which the per-line loop above cannot express.
    # PIPE placeholders here too, for the same reason the FORMS heredoc uses them — and not as
    # hypothetical caution: writing these three probes with literal pipes made the joined detector
    # report THIS FILE, which is the "a check that fails on an unmutated tree" failure the
    # placeholder exists to prevent, arriving the moment the detector got strong enough to see it.
    sed 's/PIPE/|/g' >"$work/two.sh" <<'TWO'
cat f PIPE
    grep -q x
TWO
    sed 's/PIPE/|/g' >"$work/two2.sh" <<'TWO2'
cat f \
    PIPE grep -q x
TWO2
    sed 's/PIPE/|/g' >"$work/two3.sh" <<'TWO3'
cat f PIPE
    sed -n 1p
TWO3
    # A COMMENT ENDING IN `|` DIRECTLY ABOVE A RACY LINE. lib.sh has two such comments, in scope,
    # and the line-joining added this round would have swallowed the code beneath them into a
    # record starting with `#` — narrowing the detector while claiming to widen it.
    sed 's/PIPE/|/g' >"$work/two4.sh" <<'TWO4'
#   states: added PIPE kept PIPE retracted PIPE
cat f PIPE grep -q x
TWO4
    # ...and a comment BETWEEN the halves of a continued pipeline, which bash permits and which a
    # rule that FLUSHED on comments rather than skipping them would break in two and miss.
    sed 's/PIPE/|/g' >"$work/two5.sh" <<'TWO5'
cat f PIPE
    # why we do this
    grep -q x
TWO5
    if [ -z "$(_racy_in_file "$work/two.sh")" ]; then
        fail "pipefail: forms-multiline" "a pipeline whose \`|\` ends the line is not seen, so the \
same pipeline written the other way is exempt"
    elif [ -z "$(_racy_in_file "$work/two2.sh")" ]; then
        fail "pipefail: forms-multiline" "a pipeline continued with a backslash is not seen"
    elif [ -n "$(_racy_in_file "$work/two3.sh")" ]; then
        fail "pipefail: forms-multiline-false" "joining lines made a safe two-line pipeline match"
    elif [ -z "$(_racy_in_file "$work/two4.sh")" ]; then
        fail "pipefail: forms-comment-above" "a racy line under a comment ending in a pipe is not \
seen — the comment swallows it and the record reads as a comment"
    elif [ -z "$(_racy_in_file "$work/two5.sh")" ]; then
        fail "pipefail: forms-comment-within" "a comment between the halves of a continued \
pipeline breaks the join, so the pipeline is not seen"
    else
        ok "and a pipeline split across lines, whichever side of the break the pipe sits on"
    fi
}

# --- 4. ...and the glob reaches all five script directories --------------------------------
# A FLOOR plus a planted file per directory. The floor alone is the mistake case1 already made
# once: a scan pointed at the wrong list reports the same clean result as one pointed at
# everything. `scripts/hooks/` held the real defect and is the directory the container-local scan
# could not see, so "it reaches every directory" is the premise that matters here.
case4() {
    local fake="$work/fake" d n planted found
    for d in scripts scripts/tests scripts/hooks .claude/hooks .container; do
        mkdir -p "$fake/$d"
        printf '%s\n' '#!/usr/bin/env bash' 'set -uo pipefail' \
            "cat f $(printf '%s' '|') grep -q x" >"$fake/$d/planted.sh"
    done
    planted=5
    # ...and one racy file per directory that sets NO shell options, which must NOT be reported.
    # The rule's whole condition is `pipefail`, and a condition nothing tests is the way this
    # guard would quietly become the blanket rule it deliberately is not — or, worse, stay
    # blanket-shaped while reading as conditional. Today's three surviving sites are both
    # `.claude/hooks` scripts, safe for exactly this reason.
    for d in scripts scripts/tests scripts/hooks .claude/hooks .container; do
        printf '%s\n' '#!/usr/bin/env bash' 'set -u' \
            "cat f $(printf '%s' '|') grep -q x" >"$fake/$d/nopipefail.sh"
    done
    found="$(_racy_sites "$fake" | grep -c . || true)"
    [ "$found" = "$planted" ] \
        && ok "and the scan reaches all five script directories, and only where pipefail is set" \
        || fail "pipefail: reach" "planted $planted racy files under pipefail (one per directory) \
and $planted more without it, and the scan found $found rather than $planted — either the glob \
does not cover what this rule claims to, or the pipefail condition is not being applied"

    n="$(_pipefail_scope "$repo_root" | grep -c . || true)"
    [ "$n" -ge 30 ] \
        || fail "pipefail: coverage" "only $n file(s) are in scope, so the scan below asserts \
almost nothing — shell_sources or the pipefail detection has regressed"

    # MEMBERSHIP BY NAME for the sourced half. The floor above is cleared by the three dozen files
    # that declare `pipefail` themselves, so it said nothing at all about the libraries — and that
    # half was broken and silent: it parsed `. "$(dirname "$0")/harness.sh"` down to `$(dirname`,
    # leaving `harness.sh` outside the guard while the doc said otherwise. A floor cannot notice a
    # missing member; only naming it can.
    local missing="" want scope
    scope="$(_pipefail_scope "$repo_root")"
    for want in scripts/lib.sh scripts/tests/harness.sh .container/lib.sh .container/egress-lib.sh; do
        grep -qxF "$repo_root/$want" <<<"$scope" || missing="$missing $want"
    done
    [ -z "$missing" ] \
        && ok "and the sourced libraries are in scope, which is the half that was silently absent" \
        || fail "pipefail: sourced" "these sourced libraries are outside the scan, so a racy line \
in one would run under every suite's pipefail and go unreported:$missing"

    # THE ONE WAY THE CONDITION CAN BE WRONG, checked rather than trusted. An executed script does
    # not inherit its parent's shell options — measured: a `set -uo pipefail` parent running
    # `./child.sh` leaves the child with pipefail OFF — which is what lets this rule exempt the
    # two `.claude/hooks` scripts. But `export SHELLOPTS` propagates them, measured on the same
    # bash: the child then reports pipefail ON. Nothing here exports it and the hooks are invoked
    # as `bash "<path>"`, so the exemption is sound today; a single `export SHELLOPTS` anywhere
    # would make it wrong everywhere at once, silently. That is the shape this whole round is
    # about, so it is a check and not a sentence.
    # PORTABLE BOUNDARIES. This was `\<(SHELL|BASH)OPTS\>`, which is a GNU extension: POSIX ERE
    # leaves a backslash before an ordinary character undefined, and the BSD regex macOS grep uses
    # spells boundaries `[[:<:]]`/`[[:>:]]` and reads `\<` as a literal `<`. The pattern would
    # therefore match nothing on the platform this repo is developed on — and because this guard is
    # satisfied by ABSENCE, matching nothing is indistinguishable from passing. Pattern 8 in this
    # file's own record, paid for three times before; the sibling `_sets_pipefail` was rewritten
    # away from `\<set\>` in this same range, and this was the one that got left.
    #
    # So it is also DRIVEN, against a planted export, rather than only asked. A check whose green
    # is the absence of a match must be shown capable of a match, or it is a guard that cannot
    # fire — which is what the whole of round 24 was about.
    local exporters miss="" false_hit="" n=0 form want
    # `export` IS NOT THE ONLY SPELLING — but only two of the other three actually leak, and the
    # difference was measured rather than assumed the second time. `bash -c 'set -uo pipefail;
    # <spelling>; ./child.sh'`, asking the child whether `pipefail` is on:
    #
    #     export SHELLOPTS       ON        readonly SHELLOPTS     off
    #     declare -x SHELLOPTS   ON        declare SHELLOPTS      off
    #     typeset -x SHELLOPTS   ON
    #
    # The first version of this paragraph said all four "set the export attribute identically —
    # measured", having measured `declare -x` alone and generalised. `readonly` sets no export
    # attribute at all.
    #
    # The pattern still matches all four keywords, DELIBERATELY: it is a line-shaped check, the
    # cost of a match is one loud failure a reader can dismiss in a second, and the cost of a miss
    # is an exemption that quietly stops being true. So the table below asserts what the PATTERN
    # does, not what leaks — `readonly SHELLOPTS` is a hit here and harmless in reality, and that
    # is written down rather than left for the next reader to re-derive.
    #
    # Still LINE-INITIAL, and that bound is stated rather than hidden: `[ -n "$x" ] && export
    # SHELLOPTS` is not matched. Widening to "anywhere on the line" would match the word inside
    # this very comment and inside the spellings table below, which is the self-matching problem
    # the PIPE placeholder exists for one guard over — so the bound is the honest trade, and the
    # message says what is detected instead of claiming completeness.
    # QUOTES AROUND THE NAME. `export "SHELLOPTS"` exports exactly as the bare form does —
    # measured, child pipefail ON for both `"` and `'` — and the prefix group must end in
    # whitespace, so a quote sitting immediately before the name could not be absorbed and the
    # spelling walked past. The round that added `readonly`, which measurably does NOT leak, left
    # one that does outside.
    #
    # The line-continuation form (`export FOO \` / newline / `SHELLOPTS`) also leaks and is still
    # not matched; that is stated in the ok message rather than papered over, because this guard's
    # green is an absence and an overstated claim about it is worth more than the gap.
    _shellopts_re() {
        printf '%s%s' '^[[:space:]]*(export|declare|typeset|readonly)[[:space:]]+' \
                      '([^#]*[[:space:]])?["'"'"']?(SHELL|BASH)OPTS["'"'"']?([[:space:]=]|$)'
    }
    # DRIVEN ON BOTH SIDES, like the grep detector above. One planted spelling proved the pattern
    # was not inert, which is what it was added for — but six of the seven forms it was rewritten
    # to classify, and every must-NOT-match case, could still break with that premise green. This
    # is the one pattern in this file that has already been broken twice: once by the GNU-only
    # `\<`/`\>` boundaries, and once by my own portable rewrite putting `[^#]*` where the variable
    # name starts. A guard satisfied by ABSENCE cannot report its own deadness, so it is the one
    # that most needs its pattern exercised rather than trusted.
    while IFS='|' read -r want form; do
        [ -n "$form" ] || continue
        n=$((n + 1))
        printf '%s\n' "$form" >"$fake/scripts/exporter.sh"
        if [ -n "$(grep -rlE "$(_shellopts_re)" "$fake/scripts/exporter.sh" 2>/dev/null)" ]; then
            [ "$want" = hit ] || false_hit="$false_hit [$form]"
        else
            [ "$want" = miss ] || miss="$miss [$form]"
        fi
    done <<'SPELLINGS'
hit|export SHELLOPTS
hit|export BASHOPTS
hit|  export SHELLOPTS
hit|export SHELLOPTS=posix
hit|export FOO SHELLOPTS
hit|declare -x SHELLOPTS
hit|typeset -x BASHOPTS
hit|readonly SHELLOPTS
hit|declare SHELLOPTS
hit|export "SHELLOPTS"
hit|export 'SHELLOPTS'
miss|export FOO  # SHELLOPTS mentioned only in a trailing comment
miss|export MYSHELLOPTS
miss|export SHELLOPTSFOO
miss|# export SHELLOPTS
miss|echo export SHELLOPTS
SPELLINGS
    rm -f "$fake/scripts/exporter.sh"
    if [ "$n" -ne 16 ]; then
        fail "pipefail: shellopts-premise" "read $n spelling(s), expected 16"
    elif [ -n "$miss" ]; then
        fail "pipefail: shellopts-premise" "the SHELLOPTS pattern does not match these spellings it is \
meant to classify, and a guard satisfied by absence cannot tell that from a clean tree:$miss"
    elif [ -n "$false_hit" ]; then
        fail "pipefail: shellopts-false" "these lines export nothing and were read as doing so, \
which is how a guard gets loosened until it means nothing:$false_hit"
    fi

    # ...over `shell_sources`, the ONE file list this suite already uses. A hand-written list of
    # three directories is a second answer to "which files are scripts" — sitting beside the guard
    # that exists because two half-lists once disagreed with the defect in the gap. They agree
    # today; they stop agreeing the moment a sixth directory joins `shell_sources`, and this
    # guard's silence would then mean "not looked at" rather than "nothing found".
    exporters=""
    while IFS= read -r form; do
        grep -qE "$(_shellopts_re)" "$form" 2>/dev/null \
            && exporters="$exporters $form"
    done < <(shell_sources "$repo_root")
    [ -z "$exporters" ] \
        && ok "and no line-initial, single-line export/declare/typeset/readonly gives it away" \
        || fail "pipefail: shellopts" "these files match the line-initial \
export/declare/typeset/readonly + SHELLOPTS shape. If it really exports (bare \`readonly\` and \
\`declare\` without -x do NOT), every script they run inherits pipefail and the per-file \
condition above is no longer the right question:$exporters"
}

# --- 5. the rule itself --------------------------------------------------------------------
case5() {
    local sites count
    sites="$(_racy_sites "$repo_root")"
    count="$(grep -c . <<<"$sites" || true)"
    [ -n "$sites" ] || count=0
    if [ "$count" = 0 ]; then
        ok "no script running under pipefail pipes into a quiet grep"
    else
        fail "pipefail: quiet grep" "$count site(s) feed a quiet grep through a pipe: it exits at \
its first match, the producer dies on the unwritten tail, and pipefail reports the FOUND match as \
a failure (28/30 at 32 KB; scripts/hooks/post-merge shipped it as 'no build-affecting changes'). \
Match a here-string instead: $(sed "s|^$repo_root/||" <<<"$sites" | tr '\n' ' ')"
    fi
}

# --- 8. no BASIC regex leans on a GNU extension --------------------------------------------
# The defect this exists for shipped on this branch and could only be found ON macOS:
# `_sourced_by_scope` extracted `source` lines with a BRE alternation, which is a GNU extension.
# BSD sed reads it as a literal, the expression matches nothing, `_sourced_by_scope` returns the
# empty set — so on every macOS machine the sourced-library half of the pipefail scan covered
# nothing at all, while this suite stayed green on Linux for four rounds.
#
# MEASURED with GNU sed 4.9 `--posix`, which turns off exactly the extensions BSD lacks: the BRE
# form matched 0 of 3 real source lines, the `-E` form 3 of 3 with and without the flag.
#
# A GUARD RATHER THAN A CORRECTED SITE, because the property is "this tree means the same thing
# on both seds" and one fixed expression does not hold it — the next person writing a basic
# regex has no way to know. The other two GNU-only constructs are flagged with it. A line that
# asks for an extended or Perl regex is exempt: there the escaped plus is a literal plus, which
# is legitimate and is what `.claude/hooks/block-raw-cargo.sh` uses. `grep -F` is exempt for the
# same reason — its backslash is data, and over-refusing innocent code is how a guard gets
# deleted rather than obeyed.
#
# Every construct is built from a variable rather than written, so this file never contains the
# shapes it scans for — case3's PIPE rule, applied again.
_gnu_bre_sites() {
    local root="$1" f
    while IFS= read -r f; do
        awk -v name="${f#"$root"/}" '
            /^[ \t]*#/ { next }
            {
                if ($0 !~ /(^|[^A-Za-z_-])(sed|grep)[ \t]/) { next }
                if ($0 ~ /(^|[^A-Za-z_-])(sed|grep)[ \t]+(-[A-Za-z]*[ErPF])/) { next }
                bs = sprintf("%c", 92)
                for (k = 1; k < length($0); k++) {
                    if (substr($0, k, 1) == bs) {
                        c = substr($0, k + 1, 1)
                        if (c == "|" || c == "+" || c == "?") { printf "%s:%d\n", name, NR; next }
                    }
                }
            }' "$f"
    done < <(shell_sources "$root")
}

case8() {
    local probe="$work/bre" sites n hit miss
    mkdir -p "$probe/scripts"
    # The detector first, against the spellings it has to be right about. BS is substituted in, so
    # this suite's own source carries none of them.
    sed 's/BS/\\/g' >"$probe/scripts/hits.sh" <<'HITS'
sed -n 's/^\(aBS|b\)/x/p' f
grep -n 'aBS|b' f
sed 's/xBS+/y/' f
sed -n 's/xBS?/y/p' f
HITS
    sed 's/BS/\\/g' >"$probe/scripts/miss.sh" <<'MISS'
sed -E -n 's/^(a|b)/x/p' f
grep -qE '(a|b)BS+c' f
grep -F 'aBS|b' f
sed -n 's/xBS{1,BS}/y/p' f
echo 'no command here at all'
MISS
    hit="$(_gnu_bre_sites "$probe" | grep -c 'hits\.sh' || true)"
    miss="$(_gnu_bre_sites "$probe" | grep -c 'miss\.sh' || true)"
    if [ "$hit" -lt 4 ]; then
        fail "bre: forms-miss" "the detector saw $hit of the 4 GNU-only spellings, so a basic \
regex that matches nothing on BSD sed would ship unreported"
    elif [ "$miss" != 0 ]; then
        fail "bre: forms-false" "$miss portable line(s) were read as GNU-only, which is how a \
guard gets deleted rather than obeyed"
    else
        ok "the GNU-extension detector sees every unportable spelling, and no portable neighbour"
    fi

    # ...and then the tree it is here to hold.
    sites="$(_gnu_bre_sites "$repo_root")"
    n="$(grep -c . <<<"$sites" || true)"
    [ -n "$sites" ] || n=0
    if [ "$n" = 0 ]; then
        ok "no basic regex in this tree depends on a GNU extension, so every scan means the same under BSD sed"
    else
        fail "bre: gnu-only" "$n site(s) use a GNU-only construct in a BASIC regex. BSD sed and \
BSD grep read it as a literal, so the expression matches nothing and whatever it feeds silently \
covers nothing — green on Linux, blind on macOS. Ask for an extended regex with -E: $(tr '\n' ' ' <<<"$sites")"
    fi
}

# --- 9. the gate half that had no oracle ----------------------------------------------------
# `merge-queue.sh`'s `_shell_suites_pass` is what makes a red shell suite able to block a landing
# — and nothing anywhere exercised it. `grep -rn merge-queue scripts/tests/` returned only case6's
# comments about the environment scrub. So a branch reverting the queue's gate to
# `build.sh && test.sh` passed every check in this repository and would have landed, restoring
# the cargo-only gate that function exists to replace. That is the same "guard with no oracle"
# this tree has already paid for once, in cb3254a.
#
# The functions are read out of the script rather than duplicated here, for the reason
# `_selection_vars` reads REPO_SELECTION_VARS out of the Rust: a copy is a second answer that
# drifts. Extraction is by name, so renaming either function reddens this case rather than
# silently exempting it — which is the premise `_require_selection_vars` exists to hold for case6,
# applied here.
_queue_fn() { sed -n "/^$1() {/,/^}/p" "$repo_root/scripts/merge-queue.sh"; }

case9() {
    local d="$w9" src bad=""
    # A LITERAL NEWLINE. `$(printf '\n')` is not one: command substitution strips trailing
    # newlines, so the two extracted functions were joined into `}_suite_floor() {` on one line
    # and the eval defined neither.
    src="$(_queue_fn _shell_suites_pass)
$(_queue_fn _suite_floor)"
    case "$src" in
        *_shell_suites_pass*_suite_floor*) ;;
        *) fail "queue-gate: premise" "could not read _shell_suites_pass and _suite_floor out of \
scripts/merge-queue.sh — they were renamed or moved, and everything below would pass vacuously"
           return ;;
    esac
    eval "$src"

    plant() {   # plant <dir> <count> <failing-index|0>
        local root="$1" n="$2" bad_i="$3" i
        rm -rf "$root"; mkdir -p "$root/scripts/tests"
        for i in $(seq 1 "$n"); do
            if [ "$i" = "$bad_i" ]; then printf '#!/bin/sh\nexit 1\n' > "$root/scripts/tests/s$i.test.sh"
            else printf '#!/bin/sh\nexit 0\n' > "$root/scripts/tests/s$i.test.sh"; fi
        done
    }
    try() {     # try <label> <count> <failing> <floor> <want-rc>
        local got
        plant "$d/$1" "$2" "$3" >/dev/null 2>&1
        ( cd "$d/$1" && _shell_suites_pass "$4" ) >/dev/null 2>&1
        got=$?
        [ "$got" = "$5" ] || bad="$bad $1(want=$5 got=$got)"
    }
    try all-green 5 0 5 0      # every suite passes and the floor is met
    try one-red   5 3 5 1      # a single red suite fails the gate — the whole point
    try too-few   3 0 5 1      # suites deleted: refused even though every one that ran passed
    try empty     0 0 1 1      # an empty glob is not a pass
    # STRICTLY BETWEEN THE OLD LITERAL AND THE PASSED FLOOR. Every arm above also passes with
    # `local floor=4` substituted for `local floor="$1"` — the exact hardcoded floor the change
    # abolished — because 3 and 0 are below 4 as well. So the argument could be ignored entirely
    # and this case stayed green: it certified the hole it was written to close. Four suites
    # against a floor of five is the one shape that tells the two apart.
    try ignores-arg 4 0 5 1

    # THE SUITES RUN AT ONCE. Four suites that each wait (5 s at most) for all four to have started:
    # run one after another, the first one's wait runs out and the gate fails; run together, it passes
    # at once. And each suite's output is still printed whole, in glob order.
    local r="$d/parallel" out i
    rm -rf "$r"; mkdir -p "$r/scripts/tests"
    for i in 1 2 3 4; do
        printf '%s\n' "echo s$i-one; : >\"$r/started.$i\"; n=0" \
            "while [ \"\$(ls \"$r\"/started.* 2>/dev/null | wc -l | tr -d ' ')\" -lt 4 ]; do" \
            "  n=\$((n + 1)); [ \"\$n\" -lt 100 ] || { echo s$i-alone; exit 1; }; sleep 0.05" \
            "done; echo s$i-two" >"$r/scripts/tests/s$i.test.sh"
    done
    out="$( cd "$r" && _shell_suites_pass 4 2>&1 )" || bad="$bad parallel(the suites ran one at a time: $(tr '\n' '|' <<<"$out"))"
    case "$out" in
        *"--- ./scripts/tests/s1.test.sh"$'\n'"s1-one"$'\n'"s1-two"$'\n'"--- ./scripts/tests/s2.test.sh"$'\n'"s2-one"$'\n'"s2-two"$'\n'*) ;;
        *) bad="$bad parallel-output($(tr '\n' '|' <<<"$out"))" ;;
    esac

    if [ -n "$bad" ]; then
        fail "queue-gate: arms" "_shell_suites_pass did not answer as written for:$bad"
    else
        ok "the merge queue's shell-suite gate passes green, fails red, refuses a thinned directory, and runs the suites at once"
    fi

    # ...AND THE GATE ACTUALLY CALLS IT, which the arms above do not establish. Everything so far
    # would still pass with the invocation deleted from the gate conjunction and the function left
    # sitting there unused — which is precisely the revert this case exists to make impossible:
    # the gate back to `build.sh && test.sh`, cargo-only, with every guard in the repo green.
    # The step may open its brace first, as `&& { _step=shell; _shell_suites_pass …; }` (the step
    # it records names the eject line); it is still a conjunct of the gate.
    if grep -qE '&&[[:space:]]*(\{[[:space:]]*_step=[a-z]+;[[:space:]]*)?_shell_suites_pass[[:space:]]' \
        <<<"$(grep -vE '^[[:space:]]*#' "$repo_root/scripts/merge-queue.sh")"; then
        ok "and the queue's gate conjunction actually invokes it, so the shell half can fail a landing"
    else
        fail "queue-gate: uncalled" "scripts/merge-queue.sh defines _shell_suites_pass but its gate \
does not run it, so the landing gate is cargo-only again and nothing under scripts/tests can block \
a landing"
    fi

    # ...and the floor is COUNTED, against a tree whose answer is known. `-ge 4` against the live
    # repository passed with `_suite_floor`'s body replaced by `echo 4` — the literal the change
    # exists to abolish — so it asserted nothing about the derivation. A planted repository with a
    # count nobody can guess, checked for equality, is what makes the read real.
    #
    # The subdirectory arm is the second question: `_shell_suites_pass` runs the FLAT glob
    # `./scripts/tests/*.test.sh`, so a floor that counted recursively would be permanently
    # unreachable and would eject every branch queued after a suite was nested.
    local g="$w9/floorrepo" got want
    rm -rf "$g"; mkdir -p "$g/scripts/tests/nested"
    git init -q "$g" 2>/dev/null
    git -C "$g" config user.email t@t; git -C "$g" config user.name t
    : >"$g/scripts/tests/a.test.sh"; : >"$g/scripts/tests/b.test.sh"; : >"$g/scripts/tests/c.test.sh"
    : >"$g/scripts/tests/helper.sh"            # not a suite
    : >"$g/scripts/tests/nested/d.test.sh"     # a suite the flat runner cannot reach
    git -C "$g" add -A >/dev/null 2>&1; git -C "$g" commit -qm plant >/dev/null 2>&1
    want=3
    got="$(cd "$g" && _suite_floor HEAD)"
    if [ "$got" = "$want" ]; then
        ok "and its floor counts exactly the suites the runner can run ($want of 5 planted files)"
    else
        fail "queue-gate: floor" "_suite_floor counted '$got' where the planted tree has $want \
runnable suites (plus one helper and one nested). Counting the helper or the nested file makes the \
floor unreachable by the flat glob the gate actually runs, and every branch after it ejects"
    fi
}

# --- 10. the merge queue names its own outcome, and it must know every code it documents -------
# THE DEFECT THIS EXISTS FOR SHIPPED ONCE. `merge-queue.sh` grew exit 4; the only thing that read
# it — the swarm's workflow script — still enumerated 0/1/2/3 in a prompt and asked an agent to map
# the result to a boolean. Both answers it could give were wrong: one marks a whole task group done
# with the base never advanced, the other sends the implementer to fix a branch the script's own
# header says is not at fault. Coordinator sessions replaced that script, and a coordinator is a
# model too, so the classification now lives in the script (`queue_outcome`), printed as its last line.
#
# So the relation, not the function, is what is held here: every code the script DOCUMENTS must be
# one `queue_outcome` CLASSIFIES, and a code it does not document must fall to the unknown arm. Both
# sides are read from the one file — the header legend and the function — so adding a code to one
# without the other reddens this case. That is `_selection_vars` reading `REPO_SELECTION_VARS` out of
# the Rust, applied within one script.
_queue_exit_codes() {
    sed -n '/^# Run inside the integration worktree/,/^set /p' "$repo_root/scripts/merge-queue.sh" \
        | grep -E '^#   [0-9]+ ' | sed -E 's/^#   ([0-9]+) .*/\1/'
}

_queue_outcome_src() {
    sed -n '/^queue_outcome() {/,/^}/p' "$repo_root/scripts/merge-queue.sh"
}

case10() {
    local codes src n bad="" out code
    codes="$(_queue_exit_codes)"
    src="$(_queue_outcome_src)"
    n="$(grep -c . <<<"$codes" || true)"
    if [ "$n" -lt 4 ] || [ -z "$src" ]; then
        fail "queue-contract: premise" "read $n exit code(s) from merge-queue.sh's header and \
$( [ -n "$src" ] && echo "found" || echo "did NOT find") queue_outcome in it — one of the two \
extractions is broken, and everything below would pass vacuously"
        return
    fi

    # Every documented code must reach a real arm, not the default.
    while IFS= read -r code; do
        [ -n "$code" ] || continue
        out="$(bash -c "$src
queue_outcome $code" 2>&1)"
        case "$out" in
            *unknown\ exit*) bad="$bad $code(falls-to-default)" ;;
            landed|eject|stall) ;;
            *) bad="$bad $code(bad-shape:$out)" ;;
        esac
    done <<<"$codes"

    # ...and a code the script does NOT document must stall as unknown, rather than being sorted
    # into the nearest bucket. This is the arm that makes the next code safe.
    out="$(bash -c "$src
queue_outcome 99" 2>&1)"
    case "$out" in
        stall:\ unknown\ exit\ 99) ;;
        *) bad="$bad 99(undocumented-code-not-stalled:$out)" ;;
    esac

    if [ -n "$bad" ]; then
        fail "queue-contract: codes" "merge-queue.sh documents $n exit codes and queue_outcome \
does not classify them all:$bad. A code nobody has classified decides whether a task group lands"
    else
        ok "every exit code the merge queue documents is classified by queue_outcome ($n), and an unknown one stalls"
    fi

    # EVERY DOCUMENTED CODE HAS A NAMED EXPECTED OUTCOME, not just "reaches some arm". The first
    # version named 0/1/2/4 and omitted 3 — so the classifier still passed with exit 3 remapped to
    # `landed`, which is the exact harm this case's own failure message spells out. The expectation
    # is written down here and checked against the codes read from the header, so a code the header
    # grows arrives as a missing expectation rather than as silence.
    local want_map="0=landed 1=eject 2=eject 3=stall 4=stall 5=stall 6=stall 7=stall 8=stall 9=stall 10=stall"
    local code want got routing_bad=""
    while IFS= read -r code; do
        [ -n "$code" ] || continue
        want="$(tr ' ' '\n' <<<"$want_map" | sed -n "s/^$code=//p")"
        if [ -z "$want" ]; then
            routing_bad="$routing_bad $code(no-expectation-written-down)"
            continue
        fi
        got="$(bash -c "$src
queue_outcome $code" 2>&1)"
        [ "$got" = "$want" ] || routing_bad="$routing_bad $code(want=$want got=$got)"
    done <<<"$codes"
    if [ -z "$routing_bad" ]; then
        ok "and every documented code routes where this test says it must ($n checked)"
    else
        fail "queue-contract: routing" "queue_outcome sends these codes somewhere this test does \
not expect:$routing_bad. A landing reported as an eject burns the group's retry budget; an eject \
reported as a landing closes the group with nothing in the base; and a code with no expectation \
here means the header grew one and nobody decided what it means"
    fi

    # ...AND THE SECOND COPY OF THE MAPPING. `swarm-status.sh` classifies the same exit codes in
    # its own embedded python, so the tree holds the rule twice and nothing compared them: a future
    # edit to `queue_outcome` would leave the status view quietly reporting a different outcome
    # than the coordinator acted on, with case10 green. Both are driven from the same expectation
    # here, which is the cross-file relation this case already holds for the header.
    local py bad2=""
    py="$(sed -n '/^def merge_outcome(r):/,/^    return "stall"/p' "$repo_root/scripts/swarm-status.sh")"
    if [ -z "$py" ]; then
        fail "queue-contract: status-premise" "could not read merge_outcome out of \
scripts/swarm-status.sh — it was renamed or moved, and the comparison below would pass vacuously"
        return
    fi
    while IFS= read -r code; do
        [ -n "$code" ] || continue
        want="$(tr ' ' '\n' <<<"$want_map" | sed -n "s/^$code=//p")"
        got="$(python3 -c "$py
print(merge_outcome({'exit': $code, 'detail': ''}))" 2>&1)"
        [ "$got" = "$want" ] || bad2="$bad2 $code(want=$want got=$got)"
    done <<<"$codes"
    if [ -z "$bad2" ]; then
        ok "and swarm-status.sh classifies every one of them the same way the queue does"
    else
        fail "queue-contract: status-drift" "scripts/swarm-status.sh reports a different outcome \
than the queue names, for:$bad2. The status view is how a person finds out a group stalled, \
so a disagreement here is invisible exactly when it matters"
    fi
}

# --- 11. no database is opened on a filesystem shared with another kernel ---------------------
# `sqlite3` opens read-write and checkpoints on close, so a script "only reading" jkb.db from the dev
# container truncates a WAL the host is writing: measured, a process on each side of the bind
# corrupted a database within 38 commits (.container/sqlite-share-probe.py). The rule lives in one
# wrapper (`jkb_sqlite`, scripts/lib.sh) and this case fails on a call that bypasses it, on the
# wrapper's magic set drifting from the Rust one (crates/jkb-core/src/shared_fs.rs), and — where the
# suite runs inside the container — on the live bind not being refused.
#
# The command name is assembled from pieces so this file never contains the shape it scans for.
# THE ONE FILE ALLOWED TO NAME IT, pinned by equality like AMBIENT_ALLOWED: the PreToolUse hook that
# denies the database shell has to spell the command in its matcher and its deny message.
SQLITE_NAMING_ALLOWED=".claude/hooks/block-raw-sqlite.sh"

_bare_sqlite_sites() {
    local root="$1" f cmd rel
    cmd="sqli""te3"
    while IFS= read -r f; do
        rel="${f#"$root"/}"
        [ "$rel" = "$SQLITE_NAMING_ALLOWED" ] && continue
        # The wrapper's own body is the sanctioned call, and ONLY in scripts/lib.sh: a copy of the
        # function pasted into another script, without the refusal, is exactly what this is for.
        awk -v cmd="$cmd" -v allow_wrapper="$([ "$rel" = scripts/lib.sh ] && echo 1 || echo 0)" '
            allow_wrapper == 1 && /^jkb_sqlite\(\) \{/ { inwrap = 1 }
            inwrap && /^\}/ { inwrap = 0; next }
            inwrap { next }
            /^[[:space:]]*#/ { next }
            {
                line = $0
                sub(/[[:space:]]#.*$/, "", line)
                # Command position, a path prefix (/usr/bin/…), or quoted; followed by anything
                # that ends the word — space, quote, redirection, paren or end of line.
                if (match(line, "(^|[;&|({`$[:space:]/\"'"'"'=:-])" cmd "([[:space:]\"'"'"'<>);}]|$)")) {
                    print FILENAME ":" NR
                }
            }' "$f"
    done < <(shell_sources "$root")
}

# The one sanctioned call, counted: an empty scan (a broken file list, a renamed wrapper) must not
# read as "no bare calls".
_wrapper_calls() {
    local cmd
    cmd="sqli""te3"
    sed -n '/^jkb_sqlite() {/,/^}/p' "$repo_root/scripts/lib.sh" \
        | grep -cE "^[[:space:]]+$cmd[[:space:]]" || true
}

# The wrapper's ORDER: a refusal that RETURNS, strictly before the one call. Exempting the body from
# the bare-call scan meant deleting the refusal — or moving the call above it — stayed green.
_wrapper_refuses_first() {
    local cmd body refuse_ln call_ln
    cmd="sqli""te3"
    body="$(sed -n '/^jkb_sqlite() {/,/^}/p' "$repo_root/scripts/lib.sh")"
    refuse_ln="$(grep -nE '^[[:space:]]+if ! refuse_shared_db "\$db"; then return [1-9]; fi' <<<"$body" | head -1 | cut -d: -f1)"
    call_ln="$(grep -nE "$cmd" <<<"$body" | grep -v '^[0-9]*:[[:space:]]*#' | head -1 | cut -d: -f1)"
    [ -n "$refuse_ln" ] && [ -n "$call_ln" ] && [ "$refuse_ln" -lt "$call_ln" ]
}

# Only the `const SHARED … ];` block, and every entry line must be a hex tuple: an entry spelled any
# other way would drop out of both extractions and leave the two sets comparing equal.
_rust_shared_block() {
    sed -n '/^const SHARED: /,/^\];/p' "$repo_root/crates/jkb-core/src/shared_fs.rs" | sed '1d;$d'
}

_rust_shared_magics() {
    _rust_shared_block | grep -oE '^[[:space:]]*\(0x[0-9A-Fa-f_]+, "' \
        | sed -E 's/^[[:space:]]*\(0x//; s/, "$//; s/_//g' | tr 'A-F' 'a-f' | sed -E 's/^0+//' | sort
}

_rust_shared_odd_entries() {
    _rust_shared_block | grep -vE '^[[:space:]]*\(0x[0-9A-Fa-f_]+, "[^"]+"\),[[:space:]]*$' || true
}

_shell_shared_magics() {
    sed -n '/^shared_fs_kind() {/,/^}/p' "$repo_root/scripts/lib.sh" \
        | grep -oE '^[[:space:]]+[0-9a-f]+\)' | tr -d ' )' | sort
}

# _jkb_host_share <dir> [mountinfo] — print the mount point of a filesystem shared INTO <dir> from
# elsewhere: <dir> itself or any mount beneath it whose VISIBLE entry is on a device other than `/`'s.
# Visible = the last entry for that mount point; a later mount on the same path shadows an earlier
# one, and the bubblewrap sandbox stacks exactly such entries.
#
# "A mount point at <dir>" was the test, and it held only while the container bound the host's whole
# ~/.jkb. Two things broke it. The mount list narrowed to ~/.jkb/{logs,claude-memory} (D52.8), so
# ~/.jkb stopped being a share and the assertion stopped checking one. And Claude Code's bubblewrap
# sandbox re-binds every allowed path into its own namespace: measured in the dev container,
# /proc/self/mountinfo lists /home/vscode/.jkb as a mount on device 0:54 — the device `/` is on —
# while the real shares are virtiofs on 0:45. Read as the host's share, that local overlay failed
# case11 on trunk and made merge-queue.sh eject every candidate.
#
# A different device is necessary for a share, not sufficient (a Linux host's separate /home has
# its own device too). So this only FINDS the candidate, only inside the dev container, and case11
# then asks lib.sh's shared_fs_kind whether it is a filesystem shared with another kernel — the one
# rule verify.sh applies to the same bind.
_jkb_host_share() {
    awk -v want="$1" '
        $5 == "/" { root = $3 }
        $5 == want || index($5, want "/") == 1 {
            if (!($5 in last)) order[++n] = $5
            last[$5] = $3
        }
        END {
            for (i = 1; i <= n; i++) if (last[order[i]] != root) { print order[i]; exit 0 }
            exit 1
        }' "${2:-/proc/self/mountinfo}" 2>/dev/null
}

case11() {
    local sites rust shell odd m probe_dir rc=0 real_home share kind calls
    sites="$(_bare_sqlite_sites "$repo_root")"
    calls="$(_wrapper_calls)"
    if [ "$calls" != 1 ]; then
        fail "shared-db: wrapper" "scripts/lib.sh's jkb_sqlite should hold exactly one call to the \
database shell and holds $calls — the scan below is not looking at what it thinks it is"
    elif [ -z "$sites" ]; then
        ok "every database read under scripts/ goes through jkb_sqlite (the wrapper's one call found)"
    else
        fail "shared-db: bare call" "these run the database shell directly, so the shared-filesystem \
refusal never runs for them — use jkb_sqlite from scripts/lib.sh: $(sed "s|^$repo_root/||" <<<"$sites" | tr '\n' ' ')"
    fi

    if _wrapper_refuses_first; then
        ok "jkb_sqlite refuses, and returns, before it calls the database shell"
    else
        fail "shared-db: wrapper order" "scripts/lib.sh's jkb_sqlite must run \`if ! refuse_shared_db \"\$db\"; \
then return N; fi\` before its one call, or the refusal guards nothing"
    fi
    # ...and behaviourally: a shim shell on PATH records whether the wrapper reached it for a path the
    # guard refuses. A URI is refused on every platform, so this runs everywhere.
    mkdir -p "$work/shim"
    printf '#!/bin/sh\necho called >> "%s"\n' "$work/shim.calls" > "$work/shim/sqli""te3"
    chmod +x "$work/shim/sqli""te3"
    : > "$work/shim.calls"
    (PATH="$work/shim:$PATH" jkb_sqlite "file:/refused/jkb.db" "select 1" 2>/dev/null); rc=$?
    if [ "$rc" != 0 ] && [ ! -s "$work/shim.calls" ]; then
        ok "jkb_sqlite on a refused path never starts the database shell"
    else
        fail "shared-db: wrapper ran" "jkb_sqlite returned $rc and the shim recorded \
$(grep -c . "$work/shim.calls" || true) call(s) for a path the guard refuses"
    fi

    rust="$(_rust_shared_magics)"
    shell="$(_shell_shared_magics)"
    odd="$(_rust_shared_odd_entries)"
    if [ -n "$odd" ]; then
        fail "shared-db: unparseable entry" "shared_fs.rs SHARED has an entry that is not a hex tuple, \
so the drift check below cannot see it: $odd"
    elif [ -n "$rust" ] && [ "$rust" = "$shell" ]; then
        ok "the shell and Rust refuse the same $(grep -c . <<<"$rust") filesystem magics"
    else
        fail "shared-db: drift" "shared_fs.rs refuses [$(tr '\n' ' ' <<<"$rust")] but lib.sh's \
shared_fs_kind refuses [$(tr '\n' ' ' <<<"$shell")] — two copies of one rule, and a script and \
the CLI would disagree about the same directory"
    fi
    for m in $rust; do
        [ -n "$(shared_fs_kind "$m")" ] || fail "shared-db: unmapped $m" "shared_fs_kind names nothing for $m"
    done
    [ -z "$(shared_fs_kind ef53)" ] && ok "a local filesystem (ext4) is not refused" \
        || fail "shared-db: ext4 refused" "shared_fs_kind named ext4 as shared"

    # From a LOCAL directory: judged as a relative path, the URI would ask about the working
    # directory — and from inside the checkout that is itself the shared bind, so the test passed
    # with the URI rule deleted. Asserted BEFORE the platform skip, because the rule is not Linux-only.
    (cd "$work" && refuse_shared_db "file:/anything/jkb.db" 2>/dev/null); rc=$?
    [ "$rc" != 0 ] && ok "a file: URI is refused rather than judged as a relative path" \
        || fail "shared-db: URI allowed" "refuse_shared_db accepted a file: URI, which the database \
shell opens as a URI while the guard judged the working directory"
    if [ "$(uname -s)" != Linux ]; then
        skip "live refusal (not Linux)"
        return 0
    fi

    # The per-file asks and the fail-closed branch, driven through a stub `stat` because no test can
    # mount a single-file bind. The stub reports FUSE for the database FILE only and ext4 for its
    # directory — the shape of a file bind-mounted into a local directory.
    mkdir -p "$work/statstub" "$work/filebind"
    cat > "$work/statstub/stat" <<'STUB'
#!/bin/sh
for last; do :; done
# STAT_VANISHES: the file is deleted under the guard, as SQLite deletes -shm when a connection closes.
if [ -n "${STAT_VANISHES:-}" ] && [ "$last" != "${last%-shm}" ]; then rm -f -- "$last"; exit 1; fi
[ -n "${STAT_FAILS:-}" ] && exit 1
case "$last" in
    */jkb.db) echo 65735546 ;;
    *) echo ef53 ;;
esac
STUB
    chmod +x "$work/statstub/stat"
    : > "$work/filebind/jkb.db"
    (PATH="$work/statstub:$PATH" refuse_shared_db "$work/filebind/jkb.db" 2>/dev/null); rc=$?
    [ "$rc" = 3 ] && ok "a database FILE on a shared filesystem is refused though its directory is local" \
        || fail "shared-db: file bind allowed" "refuse_shared_db returned $rc when only the file itself \
reported a shared filesystem — a single-file bind mount"
    rm -f "$work/filebind/jkb.db"
    (PATH="$work/statstub:$PATH" refuse_shared_db "$work/filebind/jkb.db" 2>/dev/null); rc=$?
    [ "$rc" = 0 ] && ok "and once the file is gone, its local directory alone is allowed" \
        || fail "shared-db: stub control" "refuse_shared_db returned $rc with no file present — the \
per-file assertion above proves nothing if this refuses too"
    (PATH="$work/statstub:$PATH" STAT_FAILS=1 refuse_shared_db "$work/filebind/jkb.db" 2>/dev/null); rc=$?
    [ "$rc" = 2 ] && ok "an unanswerable stat refuses rather than reading as local" \
        || fail "shared-db: fail-open" "refuse_shared_db returned $rc when stat could not answer"
    : > "$work/filebind/other.db"
    : > "$work/filebind/other.db-shm"
    (PATH="$work/statstub:$PATH" STAT_VANISHES=1 refuse_shared_db "$work/filebind/other.db" 2>/dev/null); rc=$?
    [ "$rc" = 0 ] && ok "a -shm deleted between listing and asking is skipped, as shared_fs.rs skips it" \
        || fail "shared-db: vanished sibling" "refuse_shared_db returned $rc when -shm was deleted under \
it — another process closing its last connection made every open beside it refuse"

    probe_dir="$work/local-db"
    mkdir -p "$probe_dir"
    refuse_shared_db "$probe_dir/fresh/jkb.db" 2>/dev/null; rc=$?
    [ "$rc" = 0 ] && ok "a database in a local temp directory is allowed" \
        || fail "shared-db: local refused" "refuse_shared_db returned $rc for $probe_dir"

    # The REAL home, not $HOME: the harness points HOME at a scratch directory, which is how this
    # assertion first skipped inside the very container it exists for.
    real_home="$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f6)"
    # The share finder's three mountinfo shapes, pinned everywhere rather than only where a real
    # sandbox stacks them: the root re-bind does not count, a share beneath it does unless a later
    # root-device mount shadows it, and a sibling sharing the prefix (~/.jkb-container) is not under it.
    mkdir -p "$work/mi"
    printf '%s\n' '1 0 0:54 / / rw - overlay o rw' '2 1 0:54 /h/.jkb /h/.jkb rw - overlay o rw' \
        '3 1 0:45 /s /h/.jkb-container ro - virtiofs v rw' > "$work/mi/rebind"
    { cat "$work/mi/rebind"; echo '4 2 0:45 /s/logs /h/.jkb/logs rw - virtiofs v rw'; } > "$work/mi/share"
    { cat "$work/mi/share"; echo '5 4 0:54 /h/x /h/.jkb/logs rw - overlay o rw'; } > "$work/mi/shadowed"
    if ! _jkb_host_share /h/.jkb "$work/mi/rebind" >/dev/null \
        && [ "$(_jkb_host_share /h/.jkb "$work/mi/share")" = /h/.jkb/logs ] \
        && ! _jkb_host_share /h/.jkb "$work/mi/shadowed" >/dev/null; then
        ok "the share finder skips the root re-bind, the prefix sibling and a shadowed share, and finds a share"
    else
        fail "shared-db: share finder" "_jkb_host_share misread a mountinfo fixture under $work/mi \
(rebind: $(_jkb_host_share /h/.jkb "$work/mi/rebind"); share: $(_jkb_host_share /h/.jkb "$work/mi/share"); \
shadowed: $(_jkb_host_share /h/.jkb "$work/mi/shadowed"))"
    fi

    # Inside the dev container, by the evidence verify.sh uses: the image sets JKB_NS_MARKER and the
    # entrypoint writes the record. A set variable with no record is a container started past its
    # entrypoint, which verify.sh fails too; reading it as "not a container" would skip the
    # assertion exactly where it runs.
    if [ -z "${JKB_NS_MARKER:-}" ]; then
        skip "live bind refusal (not inside the dev container)"
    elif [ ! -s "$JKB_NS_MARKER" ]; then
        fail "shared-db: no namespace record" "JKB_NS_MARKER=$JKB_NS_MARKER is set but holds no record — \
the container was started past its entrypoint, so this cannot tell what it is running inside"
    elif ! share="$(_jkb_host_share "${real_home:-/nonexistent}/.jkb")"; then
        fail "shared-db: no live share" "inside the dev container, nothing under ${real_home:-<no home>}/.jkb \
is on a device other than /'s — the mount list changed and this assertion no longer exercises a share"
    elif ! kind="$(shared_fs_kind "$(stat -f -c %t "$share" 2>/dev/null)")" || [ -z "$kind" ]; then
        # verify.sh's rule, for the same reason: on a native Linux Docker host the bind is
        # same-kernel ext4, where opening is correct and refusing would be the bug. The magic is
        # printed, so a cross-kernel backend the list does not know shows up here, not nowhere.
        skip "live bind refusal ($share is magic $(stat -f -c %t "$share" 2>/dev/null), not a filesystem shared with another kernel)"
    else
        refuse_shared_db "$share/jkb.db" 2>/dev/null; rc=$?
        [ "$rc" = 3 ] && ok "inside the container, a database on the host's $kind share ($share) is refused" \
            || fail "shared-db: live bind allowed" "refuse_shared_db returned $rc for $share/jkb.db \
although shared_fs_kind names $share $kind — the refusal itself is broken, not the magic list"
        ln -s "$share/refusal-probe-missing.db" "$probe_dir/dangling.db"
        refuse_shared_db "$probe_dir/dangling.db" 2>/dev/null; rc=$?
        [ "$rc" = 3 ] && ok "a dangling link from a local directory into the share is refused" \
            || fail "shared-db: dangling link allowed" "refuse_shared_db returned $rc for a dangling \
link into $share — SQLite would create the database at the link's target"
    fi
}

# --- 12. the shell-test runner: every file runs, a failure is named, output stays whole ----------
# lib.sh's run_shell_tests replaced check.sh's serial `bash "$t"` loop and ci.yml's copy of it. What
# the loop guaranteed, asked of fixture files rather than the real suites (which would re-enter this
# one): a failing file fails the run and is named with its status, a file after it still runs, each
# file's output is shown as one block, a missing file fails, and no files at all is a failure. And
# the reason it uses xargs rather than `&`: a file's children can still be interrupted — started with
# `&`, they ignored SIGINT and app-install.test.sh's Ctrl-C case failed.
case12() {
    local d="$work/runner" out rc
    mkdir -p "$d"
    printf '%s\n' 'echo "a: one"; sleep 0.3; echo "a: two"' >"$d/a.test.sh"
    printf '%s\n' 'echo "b: before"; exit 3' >"$d/b.test.sh"
    printf '%s\n' 'echo "c: one"; sleep 0.2; echo "c: two"; touch "$(dirname "$0")/c.ran"' >"$d/c.test.sh"
    # Interrupts a child of its own and passes only when the interrupt ends it. The child is started
    # under `set -m`, as app-install.test.sh starts its build, because a plain `&` would itself
    # ignore SIGINT; under job control it ignores it only if this file already did on entry.
    printf '%s\n' 'set -m; sleep 5 & k=$!; set +m; sleep 0.2; kill -INT "$k"; wait "$k"; [ "$?" -gt 128 ] || { echo "SIGINT ignored"; exit 1; }' \
        >"$d/d.test.sh"
    out="$(run_shell_tests "$d/a.test.sh" "$d/b.test.sh" "$d/c.test.sh" "$d/d.test.sh" 2>&1)"; rc=$?
    [ "$rc" -ne 0 ] && ok "runner: a failing file fails the run" \
        || fail "runner: failure swallowed" "rc=$rc: $out"
    case "$out" in
        *"$d/b.test.sh (exit 3)"*) ok "runner: the failing file is named with its status" ;;
        *) fail "runner: failure not named" "$out" ;;
    esac
    case "$out" in
        *"$d/a.test.sh (exit"*|*"$d/c.test.sh (exit"*|*"$d/d.test.sh (exit"*)
            fail "runner: a passing file named as failed" "$out" ;;
        *) ok "runner: only the failing file is named" ;;
    esac
    [ -e "$d/c.ran" ] && ok "runner: a file after a failing one still runs" \
        || fail "runner: stopped at the first failure" "$out"
    case "$out" in
        *"--- $d/a.test.sh"$'\n'"a: one"$'\n'"a: two"$'\n'"--- $d/b.test.sh"$'\n'"b: before"$'\n'"--- $d/c.test.sh"$'\n'"c: one"$'\n'"c: two"$'\n'"--- $d/d.test.sh"$'\n'*)
            ok "runner: each file's output is one block, in the order given" ;;
        *) fail "runner: output interleaved or reordered" "$out" ;;
    esac
    case "$out" in
        *"SIGINT ignored"*) fail "runner: a file's children ignore SIGINT" "$out" ;;
        *) ok "runner: a file's children can be interrupted" ;;
    esac
    out="$(run_shell_tests "$d/a.test.sh" "$d/no-such.test.sh" 2>&1)"; rc=$?
    [ "$rc" -ne 0 ] && case "$out" in *"$d/no-such.test.sh (exit"*) true ;; *) false ;; esac \
        && ok "runner: a missing file fails, named (CI's unmatched glob)" \
        || fail "runner: missing file" "rc=$rc: $out"
    out="$(run_shell_tests 2>&1)"; rc=$?
    [ "$rc" -ne 0 ] && ok "runner: no files at all is a failure" \
        || fail "runner: ran nothing and passed" "$out"
    out="$(run_shell_tests "$d/a.test.sh" "$d/c.test.sh" 2>&1)"; rc=$?
    [ "$rc" -eq 0 ] && case "$out" in *"2 shell test file(s) passed"*) true ;; *) false ;; esac \
        && ok "runner: all passing passes, and says how many ran" \
        || fail "runner: passing run" "rc=$rc: $out"
}

# --- 13. the dev container's build-directory pool ---------------------------------------------
# A private target directory per agent filled ~500 GB overnight and crashed the container. The rule
# lived in a prompt; cargo-env.sh, sourced by every cargo wrapper, now refuses a build outside the
# pool. The guard is driven here in a subshell, with a fake HOME, a container marker standing in for
# /.dockerenv, and a stub `df`, so the case means the same on any machine.
#
# _pool_guard <df-kb> [VAR=VAL…] -- [cargo args…] — the guard's exit status, its stderr in
# $work/pool.err. The stub `df` answers <df-kb> for every path, except that this checkout (what the
# guard measures as the host disk) gets `$pool_host_kb` when that is set. The stub `du` records each
# call in $work/pool-du.calls and answers the KB in $work/pool-du.kb, or nothing when that file is
# absent.
_pool_guard() {
    local kb="$1"; shift
    local envs=() a
    while [ "$#" -gt 0 ]; do
        a="$1"; shift
        [ "$a" = -- ] && break
        envs+=("$a")
    done
    _pool_stubs "$kb"
    (
        _pool_env
        [ "${#envs[@]}" -eq 0 ] || export "${envs[@]}"
        # shellcheck source=scripts/cargo-env.sh
        source "$repo_root/scripts/cargo-env.sh" "$@"
    ) 2>"$work/pool.err"
}

# _pool_stubs <df-kb> — write the stub `df` and `du` _pool_guard describes.
# The repos mount the guard measures as the host disk is $work/pool-repos (JKB_HOST_DISK_PATH). This
# checkout is deliberately NOT on it, and its own filesystem answers 1 GB: a guard that measured the
# checkout instead of the repos mount (a worktree under ~/.cache/jkb-wt is on the overlay) would
# refuse every build here.
_pool_stubs() {
    local host="${pool_host_kb:-$1}" top
    top="$(cd "$repo_root" && pwd -P)"
    mkdir -p "$work/pool-repos"
    cat >"$work/pool-bin/df" <<STUB
#!/bin/sh
echo "Filesystem 1024-blocks Used Available Capacity Mounted"
for p; do :; done
case "\$p" in
    "$work/pool-repos"|"$work/pool-repos"/*) echo "fake 1 1 $host 1% /" ;;
    "$top"|"$top"/*) echo "fake 1 1 1048576 1% /" ;;
    *) echo "fake 1 1 $1 1% /" ;;
esac
STUB
    cat >"$work/pool-bin/du" <<STUB
#!/bin/sh
echo "\$*" >>"$work/pool-du.calls"
[ -f "$work/pool-du.kb" ] && printf '%s\t%s\n' "\$(cat "$work/pool-du.kb")" "\$2"
exit 0
STUB
    chmod +x "$work/pool-bin/df" "$work/pool-bin/du"
}

# _pool_env — the environment every pool case runs the guard in (in its own subshell): a fake HOME,
# the container marker, the stubs first on PATH, the arm64 host whose linker path guards a pool
# switch (so a case means the same on an amd64 runner), and nothing the caller exported about pools.
_pool_env() {
    export HOME="$work/pool-home" JKB_CONTAINER_MARKER="$work/pool-marker" PATH="$work/pool-bin:$PATH" \
           JKB_HOST_DISK_PATH="$work/pool-repos" JKB_HOST_TRIPLE=aarch64-unknown-linux-gnu
    unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_TARGET JKB_TARGET_POOL_SIZE JKB_ALLOW_PRIVATE_TARGET \
          JKB_MIN_FREE_GB JKB_WARN_FREE_GB JKB_POOL_BUDGET_GB XDG_CACHE_HOME JKB_TARGET_POOL \
          JKB_POOL_LEASE_TTL JKB_POOL_WAIT_SECS JKB_POOL_POLL_SECS
}

case13() {
    local h="$work/pool-home" big=209715200 bad="" rc
    mkdir -p "$h/.cargo/target" "$h/.cargo/target-pool-1" "$h/.cargo/target-pool-2" \
        "$h/.cargo/target-pool-3" "$h/.cargo/target-pool-4" "$h/.cargo/target-agent7" "$work/pool-bin"
    ln -sfn "$h/.cargo/target-pool-2" "$h/pool-link"
    : >"$work/pool-marker"
    # Every pool holds 1 GB, well under its budget: the budget is case13_budget's subject.
    echo 1048576 >"$work/pool-du.kb"
    # expect <want-status> <label> <df-kb> [VAR=VAL…] -- [cargo args…]
    expect() {
        local want="$1" label="$2"; shift 2
        _pool_guard "$@"; rc=$?
        [ "$rc" = "$want" ] || bad="$bad [$label: exit $rc, wanted $want: $(head -c 300 "$work/pool.err")]"
    }
    expect 0 "the container default" "$big" CARGO_TARGET_DIR="$h/.cargo/target" --
    expect 0 "a pool dir" "$big" CARGO_TARGET_DIR="$h/.cargo/target-pool-2" --
    expect 0 "CARGO_BUILD_TARGET_DIR at a pool dir" "$big" CARGO_BUILD_TARGET_DIR="$h/.cargo/target-pool-1" --
    expect 0 "a link into a pool dir" "$big" CARGO_TARGET_DIR="$h/pool-link" --
    expect 2 "a private dir" "$big" CARGO_TARGET_DIR="$h/.cargo/target-agent7" --
    grep -q "refusing to build into $h/.cargo/target-agent7: in the dev container every build shares one of the pool dirs" \
        "$work/pool.err" || bad="$bad [the refusal does not name the dir and the pool: $(cat "$work/pool.err")]"
    expect 2 "--target-dir=<private> beside a pool CARGO_TARGET_DIR" "$big" \
        CARGO_TARGET_DIR="$h/.cargo/target-pool-1" -- -p x --target-dir=/x
    expect 2 "--target-dir <private>" "$big" CARGO_TARGET_DIR="$h/.cargo/target-pool-1" -- --target-dir /x
    expect 0 "--target-dir <pool> beside a private CARGO_TARGET_DIR" "$big" \
        CARGO_TARGET_DIR=/x -- --target-dir "$h/.cargo/target-pool-3"
    expect 2 "--config build.target-dir=<private> beside a pool CARGO_TARGET_DIR" "$big" \
        CARGO_TARGET_DIR="$h/.cargo/target-pool-1" -- --config build.target-dir=/x
    expect 2 "--config=build.target-dir=\"<private>\"" "$big" \
        CARGO_TARGET_DIR="$h/.cargo/target-pool-1" -- '--config=build.target-dir="/x"'
    expect 0 "--config build.target-dir=\"<pool>\" beside a private CARGO_TARGET_DIR" "$big" \
        CARGO_TARGET_DIR=/x -- --config "build.target-dir=\"$h/.cargo/target-pool-2\""
    expect 2 "--config build.target-dir=<private> beside a pool CARGO_BUILD_TARGET_DIR" "$big" \
        CARGO_BUILD_TARGET_DIR="$h/.cargo/target-pool-1" -- --config build.target-dir=/x
    expect 2 "CARGO_BUILD_TARGET_DIR at a private dir" "$big" CARGO_BUILD_TARGET_DIR=/x --
    expect 0 "a --target-dir after -- is the test binary's, not cargo's" "$big" \
        CARGO_TARGET_DIR="$h/.cargo/target-pool-1" -- -p x -- --target-dir=/x
    expect 2 "target-pool-4 at the default size" "$big" CARGO_TARGET_DIR="$h/.cargo/target-pool-4" --
    expect 0 "target-pool-4 with a pool of 4" "$big" CARGO_TARGET_DIR="$h/.cargo/target-pool-4" JKB_TARGET_POOL_SIZE=4 --
    expect 2 "nothing set: cargo's <checkout>/target" "$big" --
    expect 0 "the operator's escape" "$big" CARGO_TARGET_DIR="$h/.cargo/target-agent7" JKB_ALLOW_PRIVATE_TARGET=1 --
    expect 0 "outside the container, anything" "$big" CARGO_TARGET_DIR=/x JKB_CONTAINER_MARKER="$work/no-marker" --
    # Free space: refused below the floor (the escape does not lift it), warned below 150 GB.
    expect 2 "10 GB free" 10485760 CARGO_TARGET_DIR="$h/.cargo/target-pool-1" --
    grep -q "only 10 GB free" "$work/pool.err" || bad="$bad [the floor's refusal does not say how much is free: $(cat "$work/pool.err")]"
    expect 2 "10 GB free with the escape" 10485760 CARGO_TARGET_DIR="$h/.cargo/target-agent7" JKB_ALLOW_PRIVATE_TARGET=1 --
    expect 0 "100 GB free" 104857600 CARGO_TARGET_DIR="$h/.cargo/target-pool-1" --
    grep -q "^warning: only 100 GB free" "$work/pool.err" || bad="$bad [100 GB free did not warn: $(cat "$work/pool.err")]"
    expect 0 "200 GB free" "$big" CARGO_TARGET_DIR="$h/.cargo/target-pool-1" --
    [ ! -s "$work/pool.err" ] || bad="$bad [200 GB free was not silent: $(cat "$work/pool.err")]"
    expect 2 "df answers nothing" "" CARGO_TARGET_DIR="$h/.cargo/target-pool-1" --
    if [ -z "$bad" ]; then
        ok "in the container, a build outside the pool, or with too little disk, is refused (and nothing outside it)"
    else
        fail "build pool: guard" "$bad"
    fi

    # ...and every wrapper that builds sources it, before its first cargo call. setup.sh is exempt:
    # its `cargo install` is the host installer, and it builds in cargo's own temporary directory.
    local f first_call first_src seen=0 missing=""
    for f in "$repo_root"/scripts/*.sh; do
        case "$(basename "$f")" in setup.sh | cargo-env.sh) continue ;; esac
        first_call="$(_first_cargo_line_but_the_jailed_fetch "$f")"
        [ -n "$first_call" ] || continue
        seen=$((seen + 1))
        first_src="$(grep -nE '^[[:space:]]*(\.|source)[[:space:]]+"\$\(dirname "\$0"\)/cargo-env\.sh"' "$f" | head -1 | cut -d: -f1)"
        if [ -z "$first_src" ] || [ "$first_src" -gt "$first_call" ]; then
            missing="$missing $(basename "$f")"
        fi
    done
    if [ "$seen" -lt 6 ]; then
        fail "build pool: coverage" "only $seen cargo wrapper(s) were found; build, test, clippy, fix, check and test-count all run cargo"
    elif [ -n "$missing" ]; then
        fail "build pool: wrappers" "these run cargo without sourcing scripts/cargo-env.sh first, so the pool guard never runs for them:$missing"
    else
        ok "every cargo wrapper sources cargo-env.sh before its first cargo call ($seen)"
    fi
}

# --- 13b. the pool's size budget and its lock ----------------------------------------------------
# One pool reached 303 GB in about 24 days: cargo never cleans a target directory. Over
# JKB_POOL_BUDGET_GB, a build that finds the pool idle empties it; one that finds it in use (the
# pool's lock held shared) builds without cleaning. The stub `du` stands in for the pool's size.
#
# _pool_sentinels <pool> — plant what a build leaves, so a clean can be seen to have removed it.
_pool_sentinels() {
    mkdir -p "$1/debug/deps" "$1/release"
    : >"$1/debug/deps/sentinel"; : >"$1/release/sentinel"; : >"$1/.rustc_info.json"
}

# _pool_reset — no size cache, no du calls recorded.
_pool_reset() {
    rm -rf "$work/pool-home/.cache/jkb-pools"
    rm -f "$work/pool-du.calls"
}

# _du_calls — how many times the stub du ran since the last _pool_reset.
_du_calls() {
    if [ -f "$work/pool-du.calls" ]; then wc -l <"$work/pool-du.calls" | tr -d ' '; else echo 0; fi
}

# _pool_wait <file> — wait (up to 5 s) for a background step to create <file>.
_pool_wait() {
    local i=0
    while [ ! -f "$1" ] && [ "$i" -lt 100 ]; do sleep 0.05; i=$((i + 1)); done
}

case13_budget() {
    local h="$work/pool-home" big=209715200 p1 p2 lock bad="" rc holder
    p1="$h/.cargo/target-pool-1"; p2="$h/.cargo/target-pool-2"
    lock="$h/.cache/jkb-pools/target-pool-1.lock"
    mkdir -p "$p1" "$p2" "$h/.cargo/target-agent7" "$work/pool-bin"
    : >"$work/pool-marker"

    # Under budget: silent, and nothing removed.
    _pool_reset; _pool_sentinels "$p1"; echo 1048576 >"$work/pool-du.kb"
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" --; rc=$?
    { [ "$rc" = 0 ] && [ ! -s "$work/pool.err" ] && [ -f "$p1/debug/deps/sentinel" ]; } \
        || bad="$bad [under budget: exit $rc: $(head -c 300 "$work/pool.err")]"

    # Over budget and idle: the pool's contents go, the pool and its lock stay, and both lines say so.
    _pool_reset; _pool_sentinels "$p1"; _pool_sentinels "$p2"; echo $((41 * 1048576)) >"$work/pool-du.kb"
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" --; rc=$?
    [ "$rc" = 0 ] || bad="$bad [over budget, idle: exit $rc: $(head -c 300 "$work/pool.err")]"
    [ -z "$(ls -A "$p1")" ] || bad="$bad [over budget, idle: the pool still holds $(ls -A "$p1" | tr '\n' ' ')]"
    [ -d "$p1" ] || bad="$bad [over budget, idle: the pool directory itself was removed]"
    [ -f "$lock" ] || bad="$bad [over budget, idle: the lock file outside the pool is gone]"
    [ -f "$p2/debug/deps/sentinel" ] || bad="$bad [over budget: a sibling pool was cleaned too]"
    [ ! -f "$h/.cache/jkb-pools/target-pool-1.size" ] || bad="$bad [over budget, idle: the size cache was not reset]"
    grep -qF "cargo-env: build pool $p1 holds 41 GB, over its 40 GB budget (JKB_POOL_BUDGET_GB), and no other build is using it: cleaning it now" "$work/pool.err" \
        && grep -qF "cargo-env: cleaned $p1 (41 GB freed)." "$work/pool.err" \
        || bad="$bad [over budget, idle: not both messages: $(cat "$work/pool.err")]"

    # Over budget while another build holds the lock shared: nothing removed, a warning, exit 0.
    _pool_reset; _pool_sentinels "$p1"; mkdir -p "$(dirname "$lock")"
    rm -f "$work/pool-holder.ready"
    ( exec 7>>"$lock"; flock -s 7; : >"$work/pool-holder.ready"; sleep 5 ) &
    holder=$!
    _pool_wait "$work/pool-holder.ready"
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" --; rc=$?
    kill "$holder" 2>/dev/null; wait "$holder" 2>/dev/null
    { [ "$rc" = 0 ] && [ -f "$p1/debug/deps/sentinel" ] \
        && grep -qF "warning: build pool $p1 holds 41 GB, over its 40 GB budget, but another build is using it (lock $lock): building without cleaning" "$work/pool.err"; } \
        || bad="$bad [over budget, in use: exit $rc, sentinel $([ -f "$p1/debug/deps/sentinel" ] && echo kept || echo gone): $(head -c 300 "$work/pool.err")]"

    # Over budget while a cargo outside the wrappers holds cargo's own lock in the pool (rust-analyzer's
    # flycheck takes no pool lock): nothing removed, a warning, exit 0.
    _pool_reset; _pool_sentinels "$p1"; : >"$p1/debug/.cargo-lock"; rm -f "$work/pool-holder.ready"
    ( exec 7>>"$p1/debug/.cargo-lock"; flock -x 7; : >"$work/pool-holder.ready"; sleep 5 ) &
    holder=$!
    _pool_wait "$work/pool-holder.ready"
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" --; rc=$?
    kill "$holder" 2>/dev/null; wait "$holder" 2>/dev/null
    { [ "$rc" = 0 ] && [ -f "$p1/debug/deps/sentinel" ] \
        && grep -qF "but a cargo outside the wrappers (rust-analyzer's check, a bare cargo) holds its lock: building without cleaning" "$work/pool.err"; } \
        || bad="$bad [over budget, cargo's lock held: exit $rc, sentinel $([ -f "$p1/debug/deps/sentinel" ] && echo kept || echo gone): $(head -c 300 "$work/pool.err")]"

    # A pool that is a link to somewhere outside ~/.cargo, over budget, is never cleaned and never
    # refuses the build: it warns and builds.
    local p3="$h/.cargo/target-pool-3" away="$work/pool-away"
    rm -rf "$p3" "$away"; mkdir -p "$away"; ln -s "$away" "$p3"; _pool_sentinels "$away"; _pool_reset
    _pool_guard "$big" CARGO_TARGET_DIR="$p3" --; rc=$?
    { [ "$rc" = 0 ] && [ -f "$away/debug/deps/sentinel" ] \
        && grep -qF "and was not cleaned (above): building without cleaning" "$work/pool.err"; } \
        || bad="$bad [a linked pool outside ~/.cargo over budget: exit $rc: $(head -c 300 "$work/pool.err")]"
    rm -f "$p3"; mkdir -p "$p3"

    # A private dir under the escape, over budget, is never measured.
    _pool_reset
    _pool_guard "$big" CARGO_TARGET_DIR="$h/.cargo/target-agent7" JKB_ALLOW_PRIVATE_TARGET=1 --; rc=$?
    { [ "$rc" = 0 ] && [ "$(_du_calls)" = 0 ]; } || bad="$bad [a private dir: exit $rc, du ran $(_du_calls) time(s)]"

    # The budget must be a whole number; 0 turns it off without measuring anything.
    _pool_reset
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" JKB_POOL_BUDGET_GB=abc --; rc=$?
    { [ "$rc" = 2 ] && grep -qF "JKB_POOL_BUDGET_GB is 'abc'" "$work/pool.err"; } \
        || bad="$bad [JKB_POOL_BUDGET_GB=abc: exit $rc: $(head -c 300 "$work/pool.err")]"
    _pool_reset; _pool_sentinels "$p1"
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" JKB_POOL_BUDGET_GB=0 --; rc=$?
    { [ "$rc" = 0 ] && [ "$(_du_calls)" = 0 ] && [ -f "$p1/debug/deps/sentinel" ]; } \
        || bad="$bad [JKB_POOL_BUDGET_GB=0: exit $rc, du ran $(_du_calls) time(s)]"

    # A size du does not give warns, and the free-space floor still holds.
    _pool_reset; rm -f "$work/pool-du.kb"
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" --; rc=$?
    { [ "$rc" = 0 ] && grep -qF "warning: could not measure the build pool $p1; its budget is not enforced this build" "$work/pool.err"; } \
        || bad="$bad [du says nothing: exit $rc: $(head -c 300 "$work/pool.err")]"
    _pool_guard 10485760 CARGO_TARGET_DIR="$p1" --; rc=$?
    [ "$rc" = 2 ] || bad="$bad [du says nothing, 10 GB free: exit $rc, wanted the floor's 2]"

    # Two builds within 600 s measure once.
    _pool_reset; echo 1048576 >"$work/pool-du.kb"
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" --
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" --
    [ "$(_du_calls)" = 1 ] || bad="$bad [two builds ran du $(_du_calls) time(s), wanted 1]"

    # The shared lock is held for as long as the sourcing shell lives, and no longer.
    _pool_reset; rm -f "$work/pool-sourcer.ready"
    (
        _pool_env
        export CARGO_TARGET_DIR="$p1"
        # shellcheck source=scripts/cargo-env.sh
        source "$repo_root/scripts/cargo-env.sh"
        : >"$work/pool-sourcer.ready"
        sleep 2
    ) 2>/dev/null &
    holder=$!
    _pool_wait "$work/pool-sourcer.ready"
    if flock -n -x "$lock" true; then
        bad="$bad [a live wrapper's shell does not hold the pool's lock]"
    fi
    wait "$holder"
    flock -n -x "$lock" true || bad="$bad [the pool's lock outlived the wrapper that took it]"

    # Outside the container: no du, and no lock file made.
    _pool_reset; rm -rf "$h/.cache"
    _pool_guard "$big" CARGO_TARGET_DIR="$p1" JKB_CONTAINER_MARKER="$work/no-marker" --; rc=$?
    { [ "$rc" = 0 ] && [ "$(_du_calls)" = 0 ] && [ ! -e "$lock" ]; } \
        || bad="$bad [outside the container: exit $rc, du ran $(_du_calls) time(s), lock $([ -e "$lock" ] && echo made || echo absent)]"

    # The clean is never handed a path the pool rule did not derive.
    mkdir -p "$work/not-a-pool"; : >"$work/not-a-pool/keep"
    ( _pool_env; . "$repo_root/scripts/cargo-pool.sh"; _jkb_pool_clean "$work/not-a-pool" ) 2>"$work/pool.err"; rc=$?
    { [ "$rc" = 2 ] && [ -f "$work/not-a-pool/keep" ]; } || bad="$bad [cleaning a non-pool dir: exit $rc]"
    ( _pool_env; . "$repo_root/scripts/cargo-pool.sh"; _jkb_pool_clean "" ) 2>"$work/pool.err"; rc=$?
    [ "$rc" = 2 ] || bad="$bad [cleaning an empty path: exit $rc]"
    mkdir -p "$h/.cargo/target-pool-4"; : >"$h/.cargo/target-pool-4/keep"
    ( _pool_env; . "$repo_root/scripts/cargo-pool.sh"; _jkb_pool_clean "$h/.cargo/target-pool-4" ) 2>"$work/pool.err"; rc=$?
    { [ "$rc" = 2 ] && [ -f "$h/.cargo/target-pool-4/keep" ]; } \
        || bad="$bad [cleaning a pool beyond JKB_TARGET_POOL_SIZE: exit $rc]"

    if [ -z "$bad" ]; then
        ok "a pool over its budget is emptied when idle and only warned about when in use, under a lock every wrapper holds"
    else
        fail "build pool: budget" "$bad"
    fi
}

# --- 13e. pool affinity: each pool stays warm for the checkout that last built there -------------
# A checkout switch in a shared pool recompiled all 321 packages, about 126 s, every time: the
# per-checkout linker path (scripts/link-lld.sh) is in every fingerprint, and it stays there as the
# guard that keeps a switch correct. So the guard chooses the pool instead: the checkout's own
# (its lease), then a free one, then the least recently used, then a wait, then sharing. Driven in
# the pool cases' fake container, in git-initialised checkouts, with the image's default
# CARGO_TARGET_DIR (`~/.cargo/target`) unless a case overrides it.
#
# _aff <checkout> [VAR=VAL…] [-- cargo args…] — the guard, run in <checkout>; prints the basename of
# the CARGO_TARGET_DIR it leaves exported, and exits with the guard's status. Its stderr goes to
# ${AFF_ERR:-$work/aff.err}.
_aff() {
    local co="$1"; shift
    local envs=() a
    while [ "$#" -gt 0 ]; do a="$1"; shift; [ "$a" = -- ] && break; envs+=("$a"); done
    (
        _pool_env
        export CARGO_TARGET_DIR="$HOME/.cargo/target"
        [ "${#envs[@]}" -eq 0 ] || export "${envs[@]}"
        cd "$co" || exit 9
        # shellcheck source=scripts/cargo-env.sh
        source "$repo_root/scripts/cargo-env.sh" "$@"
        printf '%s\n' "$PWD" >"$work/aff.pwd"
        printf '%s\n' "${CARGO_TARGET_DIR##*/}"
    ) 2>"${AFF_ERR:-$work/aff.err}"
}

# _aff_lease <n> <age-seconds> <checkout> — plant target-pool-<n>'s lease, <age> seconds old.
_aff_lease() {
    mkdir -p "$work/pool-home/.cache/jkb-pools"
    printf '%s\t%s\t%s\n' "$(($(date +%s) - $2))" "$3" main >"$work/pool-home/.cache/jkb-pools/target-pool-$1.lease"
}

# _aff_leased <n> — the checkout target-pool-<n>'s lease names, or nothing.
_aff_leased() {
    cut -f2 "$work/pool-home/.cache/jkb-pools/target-pool-$1.lease" 2>/dev/null
}

# _aff_hold <n> [tag] — hold target-pool-<n>'s lock shared in the background, as a running build
# does, until $work/aff-release-<n><tag> appears.
_aff_hold() {
    local lock="$work/pool-home/.cache/jkb-pools/target-pool-$1.lock" t="$1${2:-}"
    mkdir -p "${lock%/*}"
    rm -f "$work/aff-release-$t" "$work/aff-held-$t"
    ( exec 7>>"$lock"; flock -s 7; : >"$work/aff-held-$t"
      while [ ! -f "$work/aff-release-$t" ]; do sleep 0.05; done ) &
    _pool_wait "$work/aff-held-$t"
}

# _aff_setup — the pools, the stubs, and checkouts A..E (git-initialised, physical paths assigned to
# the CALLER's A..E). Each checkout carries this repository's .cargo/config.toml: its per-checkout
# linker path is what lets a pool change hands by rebuilding (13f is the case without it).
_aff_setup() {
    local h="$work/pool-home" c
    mkdir -p "$h/.cargo/target" "$h/.cargo/target-pool-1" "$h/.cargo/target-pool-2" \
        "$h/.cargo/target-pool-3" "$work/pool-bin" "$work/aff-bin"
    : >"$work/pool-marker"
    _pool_stubs 209715200
    echo 1048576 >"$work/pool-du.kb"
    for c in A B C D E; do
        rm -rf "$work/aff-$c"; git init -q "$work/aff-$c"
        mkdir -p "$work/aff-$c/.cargo"; cp "$repo_root/.cargo/config.toml" "$work/aff-$c/.cargo/"
        eval "$c=\"\$(cd \"\$work/aff-$c\" && pwd -P)\""
    done
}

case13_affinity() {
    local h="$work/pool-home" bad="" A B C D E out rc p1 p2 p3 at
    _aff_setup
    p1="$(cd "$h/.cargo/target-pool-1" && pwd -P)"
    p3="$(cd "$h/.cargo/target-pool-3" && pwd -P)"

    # 1. AFFINITY: A and B get pools of their own, and A's next build finds its own again, warm.
    _pool_reset
    out="$(_aff "$A")$(_aff "$B")"
    [ "$out" = "target-pool-1target-pool-2" ] || bad="$bad [first builds of A and B got: $out: $(cat "$work/aff.err")]"
    out="$(_aff "$A")"
    [ "$out" = target-pool-1 ] && grep -qxF "build pool: target-pool-1 (warm for this checkout)" "$work/aff.err" \
        || bad="$bad [A's second build got $out: $(cat "$work/aff.err")]"
    [ "$(_aff_leased 1)" = "$A" ] && [ "$(_aff_leased 2)" = "$B" ] \
        || bad="$bad [the leases name [$(_aff_leased 1)] and [$(_aff_leased 2)], not A and B]"
    if [ -z "$bad" ]; then ok "affinity: each checkout gets a pool of its own, and finds it warm next time"
    else fail "pool affinity: lease" "$bad"; fi

    # 2. THE FREE-POOL ORDER: a gone checkout's lease or none, then an expired one, then the least
    #    recently used live one, which is a steal and says from whom.
    bad=""
    _pool_reset; _aff_lease 1 100 "$A"; _aff_lease 2 50 "$work/aff-gone"
    out="$(_aff "$D")"
    [ "$out" = target-pool-2 ] && grep -qxF "build pool: target-pool-2 (free)" "$work/aff.err" \
        || bad="$bad [a gone checkout's lease: got $out: $(cat "$work/aff.err")]"
    out="$(_aff "$E")"
    [ "$out" = target-pool-3 ] || bad="$bad [the unleased pool: got $out]"
    _pool_reset; _aff_lease 1 20000 "$A"; _aff_lease 3 60 "$C"
    out="$(_aff "$D")"
    [ "$out" = target-pool-2 ] || bad="$bad [unleased before expired: got $out: $(cat "$work/aff.err")]"
    _pool_reset; _aff_lease 1 20000 "$A"; _aff_lease 2 100 "$B"; _aff_lease 3 200 "$C"
    out="$(_aff "$D")"
    [ "$out" = target-pool-1 ] && grep -qF "build pool: target-pool-1 (free: the lease of $A expired, idle 5 h 33 min: this build is cold" "$work/aff.err" \
        || bad="$bad [an expired lease: got $out: $(cat "$work/aff.err")]"
    _pool_reset; _aff_lease 1 100 "$A"; _aff_lease 2 300 "$B"; _aff_lease 3 200 "$C"
    out="$(_aff "$D")"
    [ "$out" = target-pool-2 ] && grep -qF "build pool: target-pool-2 (taken from $B, idle 5 min: this build is cold" "$work/aff.err" \
        || bad="$bad [the least recently used: got $out: $(cat "$work/aff.err")]"
    _pool_reset; _aff_lease 1 100 "$A"; _aff_lease 2 300 "$B"; _aff_lease 3 200 "$C"
    out="$(_aff "$D" JKB_POOL_LEASE_TTL=150)"
    [ "$out" = target-pool-2 ] && grep -qF "(free: the lease of $B expired, idle 5 min" "$work/aff.err" \
        || bad="$bad [JKB_POOL_LEASE_TTL: got $out: $(cat "$work/aff.err")]"
    if [ -z "$bad" ]; then ok "a free pool: none or a gone checkout's first, then an expired lease, then the least recently used, which says whose it took"
    else fail "pool affinity: order" "$bad"; fi

    # 3. EVERY POOL BUSY: wait, and take the first to go idle; with the wait spent, share the pool
    #    with the oldest lease, warning and naming its checkout. A checkout whose pool is busy with its
    #    own build does not wait.
    bad=""
    _pool_reset; _aff_lease 1 300 "$A"; _aff_lease 2 200 "$B"; _aff_lease 3 100 "$C"
    _aff_hold 1; _aff_hold 2; _aff_hold 3
    out="$(_aff "$A" JKB_POOL_WAIT_SECS=1 JKB_POOL_POLL_SECS=1)"
    [ "$out" = target-pool-1 ] && grep -qxF "build pool: target-pool-1 (warm for this checkout)" "$work/aff.err" \
        || bad="$bad [A, its own pool busy: got $out: $(cat "$work/aff.err")]"
    rm -f "$work/aff-d.out"
    ( AFF_ERR="$work/aff-d.err" _aff "$D" JKB_POOL_WAIT_SECS=20 JKB_POOL_POLL_SECS=1 >"$work/aff-d.out" ) &
    sleep 1.5
    : >"$work/aff-release-2"
    wait "$!"
    out="$(cat "$work/aff-d.out")"
    [ "$out" = target-pool-2 ] && grep -qF "build pool: every pool is busy; waiting up to 20 s" "$work/aff-d.err" \
        || bad="$bad [the wait: got $out: $(cat "$work/aff-d.err")]"
    # Sharing: the oldest lease (pool 3's here, not the lowest number) among the pools with the
    # fewest builds running. New leases without a _pool_reset, which would delete the lock files the
    # holders hold, so that fresh ones read idle.
    _aff_hold 2; _aff_lease 1 100 "$A"; _aff_lease 2 200 "$B"; _aff_lease 3 300 "$C"
    out="$(_aff "$D" JKB_POOL_WAIT_SECS=1 JKB_POOL_POLL_SECS=1)"; rc=$?
    [ "$rc" = 0 ] && [ "$out" = target-pool-3 ] \
        && grep -qF "warning: every build pool stayed busy for 1 s (JKB_POOL_WAIT_SECS): sharing target-pool-3 with $C" "$work/aff.err" \
        || bad="$bad [sharing the oldest: exit $rc, got $out: $(cat "$work/aff.err")]"
    # ...and a second build in pool 3 sends the share to the next oldest, pool 2, where only one runs.
    # Counted from /proc/locks, which a PID namespace of its own (the agents' sandbox) shows empty:
    # there every count is 0 and the oldest lease decides alone, so this is asserted only where the
    # count can be read.
    _aff_hold 3 b; _aff_lease 1 100 "$A"; _aff_lease 2 200 "$B"; _aff_lease 3 300 "$C"
    if [ "$( _pool_env; . "$repo_root/scripts/cargo-pool.sh"; _jkb_pool_holders "$p3")" = 2 ]; then
        out="$(_aff "$D" JKB_POOL_WAIT_SECS=1 JKB_POOL_POLL_SECS=1)"
        [ "$out" = target-pool-2 ] && grep -qF "sharing target-pool-2 with $B (1 build(s) running in it)" "$work/aff.err" \
            || bad="$bad [sharing the least used: got $out: $(cat "$work/aff.err")]"
    else
        skip "sharing prefers the pool with the fewest builds: /proc/locks shows no lock here (a PID namespace of its own)"
    fi
    : >"$work/aff-release-3b"
    : >"$work/aff-release-1"; : >"$work/aff-release-2"; : >"$work/aff-release-3"
    wait
    if [ -z "$bad" ]; then ok "every pool busy: the chooser waits for one to go idle, and shares the oldest, warning, when the wait runs out"
    else fail "pool affinity: busy" "$bad"; fi

    # 4. NO RACE: two builds starting together, with a slow `du` between the choice and the pool's
    #    lock, never get the same free pool. The second starts 0.3 s after the first, inside that
    #    window: started at the same instant, their idle probes can collide and send one elsewhere
    #    by luck, which passed with the chooser's lock removed.
    bad=""
    printf '#!/bin/sh\nsleep 1\nprintf "1048576\\t%%s\\n" "$2"\n' >"$work/aff-bin/du"
    chmod +x "$work/aff-bin/du"
    _pool_reset
    ( AFF_ERR="$work/aff-b.err" _aff "$B" PATH="$work/aff-bin:$work/pool-bin:$PATH" >"$work/aff-b.out" ) &
    sleep 0.3
    ( AFF_ERR="$work/aff-c.err" _aff "$C" PATH="$work/aff-bin:$work/pool-bin:$PATH" >"$work/aff-c.out" ) &
    wait
    out="$(cat "$work/aff-b.out") $(cat "$work/aff-c.out")"
    case "$out" in
        "target-pool-1 target-pool-2" | "target-pool-2 target-pool-1") ;;
        *) bad="$bad [two choosers at once got: $out: $(cat "$work/aff-b.err" "$work/aff-c.err")]" ;;
    esac
    if [ -z "$bad" ]; then ok "two builds starting together get different pools"
    else fail "pool affinity: race" "$bad"; fi

    # 5. EXPLICIT CHOICES are never redirected; one that displaces another checkout's live lease
    #    warns, naming it, and one by the same checkout does not. JKB_TARGET_POOL=off is the old way.
    bad=""
    _pool_reset
    out="$(_aff "$A" CARGO_TARGET_DIR="$h/.cargo/target-pool-3")"
    [ "$out" = target-pool-3 ] && ! grep -q '^build pool:' "$work/aff.err" && [ "$(_aff_leased 3)" = "$A" ] \
        || bad="$bad [CARGO_TARGET_DIR=pool-3: got $out, lease [$(_aff_leased 3)]: $(cat "$work/aff.err")]"
    out="$(_aff "$A" -- --target-dir "$h/.cargo/target-pool-3")"
    [ "$out" = target ] && ! grep -q '^build pool:' "$work/aff.err" \
        || bad="$bad [--target-dir pool-3: got $out: $(cat "$work/aff.err")]"
    # --target-dir naming the image's default itself: cargo honours the argument over any export, so
    # choosing here would lock one pool and build in another.
    out="$(_aff "$A" -- --target-dir "$h/.cargo/target")"
    [ "$out" = target ] && ! grep -q '^build pool:' "$work/aff.err" \
        || bad="$bad [--target-dir <the default>: got $out: $(cat "$work/aff.err")]"
    out="$(_aff "$A" -- --config "build.target-dir=$h/.cargo/target-pool-2")"
    [ "$out" = target ] && ! grep -q '^build pool:' "$work/aff.err" \
        || bad="$bad [--config build.target-dir: got $out: $(cat "$work/aff.err")]"
    _pool_reset; _aff_lease 3 60 "$B"
    out="$(_aff "$A" CARGO_TARGET_DIR="$h/.cargo/target-pool-3")"
    [ "$out" = target-pool-3 ] && grep -qF "warning: build pool target-pool-3 is warm for $B (main, last built 1 min ago)" "$work/aff.err" \
        && [ "$(_aff_leased 3)" = "$A" ] \
        || bad="$bad [a displacing explicit pool: got $out, lease [$(_aff_leased 3)]: $(cat "$work/aff.err")]"
    out="$(_aff "$A" CARGO_TARGET_DIR="$h/.cargo/target-pool-3")"
    [ "$out" = target-pool-3 ] && [ ! -s "$work/aff.err" ] \
        || bad="$bad [the same checkout again warned: $(cat "$work/aff.err")]"
    _aff_lease 3 20000 "$B"
    out="$(_aff "$A" CARGO_TARGET_DIR="$h/.cargo/target-pool-3")"
    [ "$out" = target-pool-3 ] && [ ! -s "$work/aff.err" ] \
        || bad="$bad [displacing an expired lease warned: $(cat "$work/aff.err")]"
    _pool_reset
    out="$(_aff "$A" JKB_TARGET_POOL=off)"
    [ "$out" = target ] && [ ! -s "$work/aff.err" ] && [ -z "$(ls "$h/.cache/jkb-pools/"*.lease 2>/dev/null)" ] \
        || bad="$bad [JKB_TARGET_POOL=off: got $out: $(cat "$work/aff.err")]"
    out="$(_aff "$A" JKB_TARGET_POOL=2)"
    [ "$out" = target-pool-2 ] && [ "$(_aff_leased 2)" = "$A" ] \
        || bad="$bad [JKB_TARGET_POOL=2: got $out: $(cat "$work/aff.err")]"
    out="$(_aff "$A" JKB_TARGET_POOL=4)"; rc=$?
    [ "$rc" = 2 ] && grep -qF "refusing to build: JKB_TARGET_POOL is '4'" "$work/aff.err" \
        || bad="$bad [JKB_TARGET_POOL=4 with 3 pools: exit $rc: $(cat "$work/aff.err")]"
    if [ -z "$bad" ]; then ok "an explicit pool is honoured (and warns when it displaces another checkout); JKB_TARGET_POOL=off chooses nothing"
    else fail "pool affinity: explicit" "$bad"; fi

    # 6. INHERITANCE: a child wrapper inherits the chosen pool and does not choose again, and the
    #    doctests build in that pool's own directory.
    bad=""
    mkdir -p "$work/aff-cargo"
    printf '#!/bin/sh\necho "target=$CARGO_TARGET_DIR args=$*" >>"%s"\n' "$work/aff-cargo.log" >"$work/aff-cargo/cargo"
    chmod +x "$work/aff-cargo/cargo"
    _pool_reset; rm -f "$work/aff-cargo.log"; _aff_lease 1 60 "$B"
    (
        _pool_env
        export CARGO_TARGET_DIR="$HOME/.cargo/target" PATH="$work/aff-cargo:$PATH"
        cd "$A" || exit 9
        # shellcheck source=scripts/cargo-env.sh
        source "$repo_root/scripts/cargo-env.sh"
        bash "$repo_root/scripts/build.sh" -p x
        jkb_doctests -p x
    ) >/dev/null 2>"$work/aff.err"
    p2="$(cd "$h/.cargo/target-pool-2" && pwd -P)"
    [ "$(cat "$work/aff-cargo.log" 2>/dev/null)" = "target=$p2 args=build -p x"$'\n'"target=$p2/doctests args=test --doc -p x" ] \
        || bad="$bad [the builds went to: $(cat "$work/aff-cargo.log" 2>/dev/null)]"
    [ "$(grep -c '^build pool:' "$work/aff.err")" = 1 ] || bad="$bad [chosen more than once: $(cat "$work/aff.err")]"
    if [ -z "$bad" ]; then ok "a child wrapper inherits the chosen pool, and the doctests build in <pool>/doctests"
    else fail "pool affinity: inheritance" "$bad"; fi

    # 7. A CLEAN DROPS THE LEASE, and the build that cleaned writes its own.
    bad=""
    _pool_reset; _aff_lease 1 60 "$B"
    ( _pool_env; . "$repo_root/scripts/cargo-pool.sh"; _jkb_pool_clean "$p1" )
    [ ! -f "$h/.cache/jkb-pools/target-pool-1.lease" ] || bad="$bad [the clean left the lease: $(_aff_leased 1)]"
    _pool_reset; _aff_lease 1 60 "$A"; echo $((41 * 1048576)) >"$work/pool-du.kb"
    at="$(date +%s)"
    out="$(_aff "$A")"
    echo 1048576 >"$work/pool-du.kb"
    [ "$out" = target-pool-1 ] && grep -qF "cargo-env: cleaned $p1" "$work/aff.err" && [ "$(_aff_leased 1)" = "$A" ] \
        && [ "$(cut -f1 "$h/.cache/jkb-pools/target-pool-1.lease")" -ge "$at" ] \
        || bad="$bad [the cleaning build: got $out, lease [$(cat "$h/.cache/jkb-pools/target-pool-1.lease" 2>/dev/null)]: $(cat "$work/aff.err")]"
    if [ -z "$bad" ]; then ok "a clean drops the pool's lease, and the cleaning build writes its own"
    else fail "pool affinity: clean" "$bad"; fi

    # 8. OUTSIDE THE CONTAINER: no choice, no lease, no lock.
    bad=""
    _pool_reset
    out="$(_aff "$A" JKB_CONTAINER_MARKER="$work/no-marker")"
    [ "$out" = target ] && [ ! -e "$h/.cache/jkb-pools" ] \
        || bad="$bad [got $out, and $(ls "$h/.cache/jkb-pools" 2>/dev/null | tr '\n' ' ')]"
    # ...and the lookup a reader of a built binary uses names the checkout's leased pool.
    _pool_reset; _aff_lease 3 60 "$A"; _aff_lease 1 60 "$B"
    out="$( _pool_env; cd "$A" && . "$repo_root/scripts/cargo-pool.sh" && jkb_pool_lookup)"
    [ "$out" = "$p3" ] || bad="$bad [jkb_pool_lookup in A printed [$out], not $p3]"
    out="$( _pool_env; cd "$C" && . "$repo_root/scripts/cargo-pool.sh" && jkb_pool_lookup)"; rc=$?
    [ "$rc" = 1 ] && [ -z "$out" ] || bad="$bad [jkb_pool_lookup for an unleased checkout: exit $rc, [$out]]"
    if [ -z "$bad" ]; then ok "outside the container nothing is chosen or leased; jkb_pool_lookup names the checkout's pool"
    else fail "pool affinity: outside, lookup" "$bad"; fi
    _pool_reset
}

# --- 13f. a pool changes hands only where a switch rebuilds ------------------------------------
# The per-checkout linker path is named for aarch64-unknown-linux-gnu only (.cargo/config.toml), and
# the image is built for amd64 too. Without it nothing in cargo's fingerprints tells one checkout's
# output from another's, and mtime freshness reuses the other's rlibs (the design's run 8). So on
# any other triple a pool this checkout did not build last is EMPTIED before the build (a steal costs
# a full build anyway), and a busy pool is never shared: the chooser waits, then refuses.
case13_unguarded() {
    local h="$work/pool-home" bad="" A B C D E out rc p1 p2 x86=JKB_HOST_TRIPLE=x86_64-unknown-linux-gnu
    _aff_setup
    p1="$(cd "$h/.cargo/target-pool-1" && pwd -P)"
    p2="$(cd "$h/.cargo/target-pool-2" && pwd -P)"

    # A steal on amd64: the pool is emptied first, and the line says why.
    _pool_reset; _aff_lease 1 100 "$A"; _aff_lease 2 300 "$B"; _aff_lease 3 200 "$C"; _pool_sentinels "$p2"
    out="$(_aff "$D" "$x86")"
    [ "$out" = target-pool-2 ] && [ ! -e "$p2/debug/deps/sentinel" ] \
        && grep -qF "cargo-env: emptying $p2 before this build: this build has no per-checkout input" "$work/aff.err" \
        || bad="$bad [amd64 steal: got $out, sentinel $([ -e "$p2/debug/deps/sentinel" ] && echo kept || echo gone): $(cat "$work/aff.err")]"
    # ...and the same on arm64 when the target is amd64 (CARGO_BUILD_TARGET, or --target).
    _pool_reset; _aff_lease 1 100 "$A"; _aff_lease 2 300 "$B"; _aff_lease 3 200 "$C"; _pool_sentinels "$p2"
    out="$(_aff "$D" CARGO_BUILD_TARGET=x86_64-unknown-linux-gnu)"
    [ "$out" = target-pool-2 ] && [ ! -e "$p2/debug/deps/sentinel" ] \
        || bad="$bad [CARGO_BUILD_TARGET=x86_64 steal kept the pool: $(cat "$work/aff.err")]"
    _pool_reset; _aff_lease 1 100 "$A"; _aff_lease 2 300 "$B"; _aff_lease 3 200 "$C"; _pool_sentinels "$p2"
    out="$(_aff "$D" -- --target x86_64-unknown-linux-gnu)"
    [ "$out" = target-pool-2 ] && [ ! -e "$p2/debug/deps/sentinel" ] \
        || bad="$bad [--target x86_64 steal kept the pool: $(cat "$work/aff.err")]"
    # ...and on arm64 when the checkout's config no longer names the linker.
    _pool_reset; _aff_lease 1 100 "$A"; _aff_lease 2 300 "$B"; _aff_lease 3 200 "$C"; _pool_sentinels "$p2"
    rm -f "$E/.cargo/config.toml"
    out="$(_aff "$E")"
    [ "$out" = target-pool-2 ] && [ ! -e "$p2/debug/deps/sentinel" ] \
        || bad="$bad [no linker in the config: the steal kept the pool: $(cat "$work/aff.err")]"
    # The control: a guarded steal on arm64 keeps the contents (the linker path forces the rebuild).
    _pool_reset; _aff_lease 1 100 "$A"; _aff_lease 2 300 "$B"; _aff_lease 3 200 "$C"; _pool_sentinels "$p2"
    out="$(_aff "$D")"
    [ "$out" = target-pool-2 ] && [ -e "$p2/debug/deps/sentinel" ] && ! grep -q emptying "$work/aff.err" \
        || bad="$bad [arm64 steal emptied the pool: $(cat "$work/aff.err")]"
    # This checkout's own pool is never emptied on amd64.
    _pool_reset; _aff_lease 1 100 "$A"; _pool_sentinels "$p1"
    out="$(_aff "$A" "$x86")"
    [ "$out" = target-pool-1 ] && [ -e "$p1/debug/deps/sentinel" ] \
        || bad="$bad [amd64 affinity emptied its own pool: $(cat "$work/aff.err")]"
    if [ -z "$bad" ]; then ok "on a triple with no per-checkout linker path, a pool taken from another checkout is emptied first; arm64 keeps it"
    else fail "pool unguarded: steal" "$bad"; fi

    # Every pool busy on amd64: no share. The chooser waits, then refuses, saying why.
    bad=""
    _pool_reset; _aff_lease 1 100 "$A"; _aff_lease 2 200 "$B"; _aff_lease 3 300 "$C"
    _aff_hold 1; _aff_hold 2; _aff_hold 3
    out="$(_aff "$D" "$x86" JKB_POOL_WAIT_SECS=1 JKB_POOL_POLL_SECS=1)"; rc=$?
    [ "$rc" = 2 ] && [ -z "$out" ] && grep -qF "refusing to build: every build pool stayed busy for 1 s (JKB_POOL_WAIT_SECS), and this build cannot share one" "$work/aff.err" \
        && ! grep -q sharing "$work/aff.err" \
        || bad="$bad [amd64, all busy: exit $rc, got [$out]: $(cat "$work/aff.err")]"
    # An explicit pool on amd64 that another checkout is using: refused, not shared.
    _pool_sentinels "$p2"
    out="$(_aff "$D" "$x86" CARGO_TARGET_DIR="$h/.cargo/target-pool-2")"; rc=$?
    [ "$rc" = 2 ] && [ -e "$p2/debug/deps/sentinel" ] \
        && grep -qF "so $p2 must be emptied first, and another build is using it" "$work/aff.err" \
        || bad="$bad [amd64 explicit, busy: exit $rc: $(cat "$work/aff.err")]"
    : >"$work/aff-release-1"; : >"$work/aff-release-2"; : >"$work/aff-release-3"
    wait
    # ...and idle: emptied, then built, with the lease now this checkout's.
    out="$(_aff "$D" "$x86" CARGO_TARGET_DIR="$h/.cargo/target-pool-2")"; rc=$?
    [ "$rc" = 0 ] && [ ! -e "$p2/debug/deps/sentinel" ] && [ "$(_aff_leased 2)" = "$D" ] \
        || bad="$bad [amd64 explicit, idle: exit $rc: $(cat "$work/aff.err")]"
    if [ -z "$bad" ]; then ok "on a triple with no per-checkout linker path a busy pool is never shared: the chooser refuses, and an explicit one is refused or emptied"
    else fail "pool unguarded: share" "$bad"; fi
    _pool_reset
}

# --- 13g. the checkout cargo compiles is the manifest's -------------------------------------------
# cargo reads `.cargo/config.toml` (the linker path in the fingerprints) from the directory it runs
# in, and the sources from --manifest-path. A run request runs from ~/repos/jkb with
# --manifest-path into a worktree, so the guard moves the build into the manifest's checkout, and
# keys the pool on it.
case13_manifest() {
    local h="$work/pool-home" bad="" A B C D E out rc nogit="$work/aff-nogit"
    _aff_setup
    mkdir -p "$nogit"
    _pool_reset; _aff_lease 2 60 "$B"
    out="$(_aff "$A" -- --manifest-path "$B/Cargo.toml")"; rc=$?
    [ "$rc" = 0 ] && [ "$out" = target-pool-2 ] && [ "$(cat "$work/aff.pwd")" = "$B" ] \
        && grep -qxF "build pool: target-pool-2 (warm for this checkout)" "$work/aff.err" \
        && grep -qF "build pool: building from $B, the checkout --manifest-path names" "$work/aff.err" \
        || bad="$bad [an absolute manifest in B from A: exit $rc, got $out in $(cat "$work/aff.pwd"): $(cat "$work/aff.err")]"
    out="$(_aff "$A" -- "--manifest-path=$B/Cargo.toml")"
    [ "$out" = target-pool-2 ] && [ "$(cat "$work/aff.pwd")" = "$B" ] \
        || bad="$bad [--manifest-path=: got $out in $(cat "$work/aff.pwd")]"
    # The same checkout's manifest moves nothing.
    out="$(_aff "$B" -- --manifest-path "$B/Cargo.toml")"
    [ "$out" = target-pool-2 ] && ! grep -q "building from" "$work/aff.err" \
        || bad="$bad [B's own manifest: $(cat "$work/aff.err")]"
    # A relative path to another checkout would name another file after the cd: refused.
    out="$(_aff "$A" -- --manifest-path ../aff-B/Cargo.toml)"; rc=$?
    [ "$rc" = 2 ] && grep -qF "refusing to build: the relative --manifest-path ../aff-B/Cargo.toml names the checkout $B" "$work/aff.err" \
        || bad="$bad [a relative manifest in another checkout: exit $rc: $(cat "$work/aff.err")]"
    # A manifest in no checkout, and a cwd in none with no manifest: refused.
    out="$(_aff "$A" -- --manifest-path "$nogit/Cargo.toml")"; rc=$?
    [ "$rc" = 2 ] && grep -qF "is in no git checkout" "$work/aff.err" \
        || bad="$bad [a manifest in no checkout: exit $rc: $(cat "$work/aff.err")]"
    out="$(_aff "$nogit")"; rc=$?
    [ "$rc" = 2 ] && grep -qF "refusing to build: $nogit is in no git checkout" "$work/aff.err" \
        || bad="$bad [a cwd in no checkout: exit $rc: $(cat "$work/aff.err")]"
    out="$(_aff "$nogit" CARGO_TARGET_DIR="$h/.cargo/target-pool-3")"; rc=$?
    [ "$rc" = 2 ] || bad="$bad [an explicit pool from no checkout: exit $rc: $(cat "$work/aff.err")]"
    # ...but from no checkout with an absolute manifest, the build moves into its checkout.
    out="$(_aff "$nogit" -- --manifest-path "$B/Cargo.toml")"; rc=$?
    [ "$rc" = 0 ] && [ "$out" = target-pool-2 ] && [ "$(cat "$work/aff.pwd")" = "$B" ] \
        || bad="$bad [from no checkout with B's manifest: exit $rc, got $out: $(cat "$work/aff.err")]"
    if [ -z "$bad" ]; then ok "a --manifest-path into another checkout builds from that checkout; a relative one, or no checkout at all, is refused"
    else fail "pool manifest" "$bad"; fi
    _pool_reset
}

# --- 13d. check.sh says how full the pool is -----------------------------------------------------
# After the steps and before the summary, in the container only, as an information line.
case13_report() {
    local h="$work/report-home" r="$work/gate13" out marker line_pool line_sum lease
    mkdir -p "$h/.cargo/target-pool-1" "$work/report-bin" "$work/pool-bin"
    printf '%s\n' '#!/bin/sh' 'exit 1' >"$work/report-bin/cargo"
    chmod +x "$work/report-bin/cargo"
    _pool_stubs 209715200
    echo 1048576 >"$work/pool-du.kb"
    : >"$work/pool-marker"
    if ! _plant_gate_repo "$r" >/dev/null 2>&1; then
        fail "build pool: report plant" "could not plant a repository under $r"
        return
    fi
    # The gate's build leases the pool to the planted checkout, and the line names it.
    lease="; warm for $(cd "$r" && pwd -P) ($(git -C "$r" rev-parse --abbrev-ref HEAD)) since its last build 0 min ago"
    for marker in "$work/pool-marker" "$work/no-marker"; do
        out="$(cd "$r" && env -i HOME="$h" PATH="$work/pool-bin:$work/report-bin:/usr/bin:/bin" \
            JKB_CONTAINER_MARKER="$marker" CARGO_TARGET_DIR="$h/.cargo/target-pool-1" \
            JKB_HOST_DISK_PATH="$work/pool-repos" \
            bash "$r/scripts/check.sh" --fast --base main 2>&1)"
        line_pool="$(printf '%s\n' "$out" | grep -n '^build pool: ' | head -1 | cut -d: -f1)"
        line_sum="$(printf '%s\n' "$out" | grep -n '^==> summary' | head -1 | cut -d: -f1)"
        if [ "$marker" = "$work/no-marker" ]; then
            [ -z "$line_pool" ] && ok "outside the container check.sh prints no build-pool line" \
                || fail "build pool: report outside" "a build-pool line outside the container: $(printf '%s' "$out" | grep '^build pool: ')"
        elif [ -n "$line_pool" ] && [ -n "$line_sum" ] && [ "$line_pool" -lt "$line_sum" ] \
            && [ "$(sed -n "${line_pool}p" <<<"$out")" = "build pool: $h/.cargo/target-pool-1 holds 1 GB of its 40 GB budget; free: 200 GB on the host disk, 200 GB in Docker's VM disk$lease" ] \
            && [ -z "$(sed -n "$((line_pool + 1)),\$p" <<<"$out" | grep '^==> ' | grep -v '^==> summary')" ]; then
            ok "check.sh prints the pool's size, both disks' free space and its lease after its steps, before its summary"
        else
            fail "build pool: report" "line $line_pool vs summary $line_sum: $(printf '%s' "$out" | tail -40 | tr '\n' '|' | tail -c 600)"
        fi
    done
}

# --- 13c. free space on both disks ------------------------------------------------------------
# Docker's VM disk is a sparse file on the host's disk and reported 849 GB free while the Mac had
# 519 GB and was filling: the guard measures the checkout's filesystem (the host disk) too, and acts
# on the smaller.
case13_disks() {
    local h="$work/pool-home" p1 bad="" rc top
    top="$(cd "$repo_root" && pwd -P)"
    p1="$h/.cargo/target-pool-1"
    mkdir -p "$p1" "$work/pool-bin"
    : >"$work/pool-marker"
    echo 1048576 >"$work/pool-du.kb"
    pool_host_kb=10485760 _pool_guard 838860800 CARGO_TARGET_DIR="$p1" --; rc=$?
    { [ "$rc" = 2 ] && grep -qF "only 10 GB free on the host disk (seen through $work/pool-repos)" "$work/pool.err"; } \
        || bad="$bad [host 10, VM 800: exit $rc: $(head -c 300 "$work/pool.err")]"
    pool_host_kb=838860800 _pool_guard 10485760 CARGO_TARGET_DIR="$p1" --; rc=$?
    { [ "$rc" = 2 ] && grep -qF "only 10 GB free in Docker's VM disk" "$work/pool.err"; } \
        || bad="$bad [host 800, VM 10: exit $rc: $(head -c 300 "$work/pool.err")]"
    pool_host_kb=209715200 _pool_guard 209715200 CARGO_TARGET_DIR="$p1" --; rc=$?
    { [ "$rc" = 0 ] && [ ! -s "$work/pool.err" ]; } || bad="$bad [both 200: exit $rc: $(head -c 300 "$work/pool.err")]"
    pool_host_kb=104857600 _pool_guard 838860800 CARGO_TARGET_DIR="$p1" --; rc=$?
    { [ "$rc" = 0 ] && grep -qF "only 100 GB free on the host disk (seen through $work/pool-repos) (below 150 GB; 100 GB on the host disk, 800 GB in Docker's VM disk)" "$work/pool.err"; } \
        || bad="$bad [host 100: exit $rc: $(head -c 300 "$work/pool.err")]"
    # With no repos mount to measure, the floor cannot be read for the host: refused, saying so.
    pool_host_kb=209715200 _pool_guard 209715200 CARGO_TARGET_DIR="$p1" JKB_HOST_DISK_PATH="$work/no-such-mount" --; rc=$?
    { [ "$rc" = 2 ] && grep -qF "$work/no-such-mount is not a directory, so the host disk's free space cannot be measured" "$work/pool.err"; } \
        || bad="$bad [no repos mount: exit $rc: $(head -c 300 "$work/pool.err")]"
    # The land gate's jail, shaped as `gate_env` builds it: HOME is /tmp/home with no repos mount, and
    # it builds only into its area's target, which JKB_HOST_DISK_PATH names. Without that variable the
    # first landing through the land runner was refused at its first build (exec-527).
    local gate_home="$work/gate-home" gate_target="$work/land-area/jkb/target"
    mkdir -p "$gate_home" "$gate_target"
    pool_host_kb=209715200 _pool_guard 209715200 HOME="$gate_home" CARGO_TARGET_DIR="$gate_target" \
        JKB_ALLOW_PRIVATE_TARGET=1 JKB_HOST_DISK_PATH="$gate_target" --; rc=$?
    [ "$rc" = 0 ] || bad="$bad [the gate's env: exit $rc: $(head -c 300 "$work/pool.err")]"
    pool_host_kb=209715200 _pool_guard 209715200 HOME="$gate_home" CARGO_TARGET_DIR="$gate_target" \
        JKB_ALLOW_PRIVATE_TARGET=1 JKB_HOST_DISK_PATH="$gate_home/repos" --; rc=$?
    { [ "$rc" = 2 ] && grep -qF "$gate_home/repos is not a directory" "$work/pool.err"; } \
        || bad="$bad [the gate's env without its disk path: exit $rc: $(head -c 300 "$work/pool.err")]"
    if [ -z "$bad" ]; then
        ok "the free-space floor reads the host disk as well as Docker's VM disk, and names the one that is short"
    else
        fail "build pool: two disks" "$bad"
    fi
}

# --- 23. doctests build where no other build rewrites them --------------------------------------
# cargo releases its build lock before it runs anything, and rustdoc compiles each doctest at run time
# against rlibs in the pool's `deps/` that another worktree's build rewrites: the full gate and the
# merge queue (test.sh's default) failed with `can't find crate`. cargo-env.sh's jkb_doctests runs
# them in `<pool>/doctests` under an exclusive lock. Driven with a stub cargo that records where it
# was pointed and whether that lock was held, in the pool cases' fake container.
#
# _doc_stub — a `cargo` in $work/doc-bin appending `start <tag> target=<dir> lock=<held|free|none>
# args=<args>` and `end <tag>` to $work/doc.log, sleeping DOC_SLEEP between, and exiting DOC_RC_DOC
# for a `--doc` run and DOC_RC_TEST otherwise; like cargo, it refuses `--lib` with `-p nolib` (101).
_doc_stub() {
    mkdir -p "$work/doc-bin"
    cat >"$work/doc-bin/cargo" <<'STUB'
#!/usr/bin/env bash
lock="$HOME/.cache/jkb-pools/target-pool-1.doctests.lock"
if [ ! -f "$lock" ]; then held=none
elif flock -n -s "$lock" true; then held=free
else held=held; fi
echo "start ${DOC_TAG:-x} target=${CARGO_TARGET_DIR:-} lock=$held args=$*" >>"$DOC_LOG"
sleep "${DOC_SLEEP:-0}"
echo "end ${DOC_TAG:-x}" >>"$DOC_LOG"
# Like cargo, refuse `--lib` for a package with no library (`nolib` here, jkb-cli for real).
case " $* " in *" -p nolib "*)
    case " $* " in *" --lib "*)
        echo "error: no library targets found in package \`nolib\`" >&2; exit 101 ;;
    esac ;;
esac
case " $* " in *" --doc "*) exit "${DOC_RC_DOC:-0}" ;; *) exit "${DOC_RC_TEST:-0}" ;; esac
STUB
    chmod +x "$work/doc-bin/cargo"
}

# _doc_run [VAR=VAL…] -- <command…> — <command> after sourcing cargo-env.sh, in the fake container
# with the stub cargo first on PATH; its exit status.
_doc_run() {
    local envs=() a
    while [ "$#" -gt 0 ]; do a="$1"; shift; [ "$a" = -- ] && break; envs+=("$a"); done
    (
        _pool_env
        export PATH="$work/doc-bin:$PATH" DOC_LOG="$work/doc.log"
        [ "${#envs[@]}" -eq 0 ] || export "${envs[@]}"
        # shellcheck source=scripts/cargo-env.sh
        source "$repo_root/scripts/cargo-env.sh"
        "$@"
    ) >"$work/doc.out" 2>&1
}

case23() {
    local h="$work/pool-home" p1 bad="" rc log
    p1="$h/.cargo/target-pool-1"
    mkdir -p "$p1" "$h/.cargo/target-agent7" "$work/pool-bin"
    : >"$work/pool-marker"
    _pool_stubs 209715200
    _doc_stub

    # In a pool: one `cargo test --doc`, into <pool>/doctests, with the doctests' lock held.
    _pool_reset; rm -f "$work/doc.log"
    _doc_run CARGO_TARGET_DIR="$p1" -- jkb_doctests --all; rc=$?
    log="$(cat "$work/doc.log" 2>/dev/null)"
    [ "$rc" = 0 ] && [ "$log" = "start x target=$p1/doctests lock=held args=test --doc --all"$'\n'"end x" ] \
        || bad="$bad [pool: exit $rc, log: $log, out: $(head -c 300 "$work/doc.out")]"

    # Two at once in one pool: the second waits for the first, so no doctest run overlaps another.
    _pool_reset; rm -f "$work/doc.log"
    _doc_run CARGO_TARGET_DIR="$p1" DOC_TAG=a DOC_SLEEP=0.6 -- jkb_doctests --all &
    _doc_run CARGO_TARGET_DIR="$p1" DOC_TAG=b DOC_SLEEP=0.6 -- jkb_doctests --all
    wait
    log="$(sed 's/ .*//' "$work/doc.log" 2>/dev/null | tr '\n' ' ')"
    [ "$log" = "start end start end " ] || bad="$bad [contention: runs overlapped: $(cat "$work/doc.log")]"

    # A failing doctest is the step's failure.
    _pool_reset; rm -f "$work/doc.log"
    _doc_run CARGO_TARGET_DIR="$p1" DOC_RC_DOC=101 -- jkb_doctests --all; rc=$?
    [ "$rc" = 101 ] || bad="$bad [a failing doctest returned $rc, not cargo's 101]"

    # Outside the container, and in a private target dir, nothing else builds there: plain cargo.
    _pool_reset; rm -f "$work/doc.log"
    _doc_run CARGO_TARGET_DIR="$work/elsewhere" JKB_CONTAINER_MARKER="$work/no-marker" -- jkb_doctests --all; rc=$?
    log="$(head -1 "$work/doc.log" 2>/dev/null)"
    [ "$rc" = 0 ] && [ "$log" = "start x target=$work/elsewhere lock=none args=test --doc --all" ] \
        || bad="$bad [off the container: exit $rc, log: $log]"
    _pool_reset; rm -f "$work/doc.log"
    _doc_run CARGO_TARGET_DIR="$h/.cargo/target-agent7" JKB_ALLOW_PRIVATE_TARGET=1 -- jkb_doctests --all; rc=$?
    log="$(head -1 "$work/doc.log" 2>/dev/null)"
    [ "$rc" = 0 ] && [ "$log" = "start x target=$h/.cargo/target-agent7 lock=none args=test --doc --all" ] \
        || bad="$bad [private dir: exit $rc, log: $log]"

    # test.sh's whole-suite default, which the merge queue runs: the tests in the pool, then the
    # doctests through jkb_doctests; a red first half still runs the second, and fails the run.
    _pool_reset; rm -f "$work/doc.log"
    _doc_run CARGO_TARGET_DIR="$p1" DOC_RC_TEST=1 -- bash "$repo_root/scripts/test.sh"; rc=$?
    log="$(grep '^start' "$work/doc.log" 2>/dev/null)"
    [ "$rc" != 0 ] && [ "$log" = "start x target=$p1 lock=none args=test --all --lib --bins --tests"$'\n'"start x target=$p1/doctests lock=held args=test --doc --all" ] \
        || bad="$bad [test.sh: exit $rc, log: $log, out: $(head -c 300 "$work/doc.out")]"

    # test.sh with arguments never runs a doctest in the shared pool: a plain `cargo test -p x`
    # would. _doc_t <expected exit> <expected log> <test.sh args…> checks one invocation.
    _doc_t() {
        local want_rc="$1" want_log="$2" got_rc got_log
        shift 2
        _pool_reset; rm -f "$work/doc.log"
        _doc_run CARGO_TARGET_DIR="$p1" ${DOC_ENV:+"$DOC_ENV"} -- bash "$repo_root/scripts/test.sh" "$@"; got_rc=$?
        got_log="$(grep '^start' "$work/doc.log" 2>/dev/null)"
        [ "$got_rc" = "$want_rc" ] && [ "$got_log" = "$want_log" ] \
            || bad="$bad [test.sh $*: exit $got_rc (want $want_rc), log: $got_log (want $want_log), out: $(head -c 300 "$work/doc.out")]"
    }
    local DOC_ENV=""
    _doc_t 0 "start x target=$p1 lock=none args=test -p x --all-targets" -p x
    grep -q '^test.sh: doctests skipped; run ./scripts/test.sh -p x --doc for them' "$work/doc.out" \
        || bad="$bad [test.sh -p x did not name the doctest skip: $(head -c 300 "$work/doc.out")]"
    _doc_t 0 "start x target=$p1 lock=none args=test -p x --all-targets -- some_filter" -p x -- some_filter
    _doc_t 0 "start x target=$p1/doctests lock=held args=test --doc -p x" -p x --doc
    _doc_t 0 "start x target=$p1/doctests lock=held args=test --doc -p x -- some_filter" -p x --doc -- some_filter
    _doc_t 0 "start x target=$p1 lock=none args=test -p x --tests" -p x --tests
    # A package with no library: the stub refuses `--lib` for it, as cargo does for jkb-cli.
    _doc_t 0 "start x target=$p1 lock=none args=test -p nolib --all-targets" -p nolib
    _doc_t 0 "start x target=$p1 lock=none args=test --all-targets" --all-targets
    _doc_t 0 "start x target=$p1 lock=none args=test -p x --test=e2e" -p x --test=e2e
    grep -q 'doctests skipped' "$work/doc.out" && bad="$bad [test.sh --test=e2e claimed a doctest skip]"
    # A `--doc` after `--` is a test-name filter, not a selector.
    _doc_t 0 "start x target=$p1 lock=none args=test -p x --all-targets -- --doc" -p x -- --doc
    # A failing cargo is test.sh's failure, in each branch.
    DOC_ENV=DOC_RC_TEST=3
    _doc_t 3 "start x target=$p1 lock=none args=test -p x --all-targets" -p x
    _doc_t 3 "start x target=$p1 lock=none args=test -p x --tests" -p x --tests
    DOC_ENV=DOC_RC_DOC=101
    _doc_t 101 "start x target=$p1/doctests lock=held args=test --doc -p x" -p x --doc
    unset -f _doc_t

    if [ -z "$bad" ]; then
        ok "doctests build in <pool>/doctests under an exclusive lock, one run at a time; plain cargo off the pool; test.sh's default and --doc use it, and test.sh with other args skips them"
    else
        fail "doctests" "$bad"
    fi

    # And no script runs a doctest any other way: check.sh's step calls it, and `--doc` appears in a
    # cargo line only inside cargo-env.sh.
    local step strays
    step="$(sed -n '/^step_doctests() {/,/^}/p' "$repo_root/scripts/check.sh" | grep -vE '^[[:space:]]*#')"
    strays="$(grep -nE 'cargo[[:space:]]+test[^#]*--doc' "$repo_root"/scripts/*.sh | grep -v '/cargo-env.sh:' \
        | grep -vE '^[^:]+:[0-9]+:[[:space:]]*#' || true)"
    if grep -qE '^[[:space:]]*jkb_doctests[[:space:]]' <<<"$step" && [ -z "$strays" ]; then
        ok "check.sh's doctest step goes through jkb_doctests, and no other script runs doctests"
    else
        fail "doctests: callers" "check.sh step_doctests is [$step]; cargo --doc lines elsewhere: [$strays]"
    fi
}

# --- 14. no script writes a fixed name directly under /tmp or $TMPDIR ---------------------------
# Every command of every agent in the dev container shares one TMPDIR, and /tmp is shared by every
# run of every script on the machine: merge-queue.sh's fixed `/tmp/merge-queue-*.log` were written
# by every queue run of every repository. A name there must be unique to its writer — `mktemp`, a
# `$$`, or a directory keyed by what owns it — so a FIXED name directly under either is refused.
#
# _fixed_tmp_names <file> — each non-comment line naming `/tmp/<name>`, `$TMPDIR/<name>`,
# `${TMPDIR}/<name>` or `${TMPDIR:-…}/<name>` where <name> carries no `$`, outside a `mktemp` line.
_fixed_tmp_names() {
    grep -nE '(/tmp|\$TMPDIR|\$\{TMPDIR(:-[^}]*)?\})/[A-Za-z0-9._-]+([^A-Za-z0-9._$-]|$)' "$1" \
        | grep -vE '^[0-9]+:[[:space:]]*#' | grep -v 'mktemp' || true
}

case14() {
    local f hits bad="" probe="$work/tmp-names.sh"
    cat >"$probe" <<'PROBE'
echo x >/tmp/merge-queue.log
cp a "$TMPDIR/review.json"
echo x >"${TMPDIR:-/tmp}/fixed.txt"
echo x >"${TMPDIR:-/tmp}/run-$$"
d="$(mktemp -d "${TMPDIR:-/tmp}/x.XXXXXX")"
# echo x >/tmp/in-a-comment
PROBE
    if [ "$(_fixed_tmp_names "$probe" | cut -d: -f1 | tr '\n' ' ')" != "1 2 3 " ]; then
        fail "tmp names: detector" "the detector read the probe as [$(_fixed_tmp_names "$probe" | tr '\n' '|')], wanted lines 1, 2 and 3 only"
        return
    fi
    for f in "$repo_root"/scripts/*.sh; do
        hits="$(_fixed_tmp_names "$f")"
        [ -z "$hits" ] || bad="$bad $(basename "$f"): $(tr '\n' ' ' <<<"$hits");"
    done
    [ -z "$bad" ] && ok "no script writes a fixed name directly under /tmp or \$TMPDIR" \
        || fail "tmp names: fixed" "use mktemp, a \$\$, or a directory keyed by its owner instead:$bad"
}


# --- 22. what the fast tier's selection rests on ------------------------------------------------
# gate_affected_crates sends a changed path to the crates crates/fast-tier-inputs says read it, and
# a path outside crates/ to no crate when the file names none: a path a crate's tests read and the
# file leaves out would be a change the fast tier tests nothing for. So this case finds every read a
# crate's Rust makes outside its own directory and fails unless one of that crate's entries covers
# it, and fails on an entry no read needs, so the file says what the crates read and nothing more. A
# read under a prefix _GATE_UNREAD_BY_CRATES exempts fails as well: a test starting to read docs/
# must take docs/ out of that list in the same change.
#
# The finding is scripts/tests/crate-reads.py's, which lexes the Rust (comments and string literals
# apart) and holds every crate to a small set of forms: a read outside the crate's directory is an
# include_str!/include_bytes! of a `../` literal or `repo_file("<path from the root>")` called with
# a literal; the crates in _GATE_SCANS_EVERY_CRATE walk crates/ through `crates_scan()`, and a git
# working directory is `git_checkout()`, each helper in its one canonical body. Any other way to
# reach the root is refused, not modelled: a `..` literal building a path, a `..` constant,
# `.parent()`/`.ancestors()`/`.pop()`/`ParentDir` in a statement naming a helper or
# CARGO_MANIFEST_DIR, a bare `manifest_dir()`, CARGO_MANIFEST_DIR read outside `manifest_dir()`, a
# helper with another body, `repo_file` given anything but a literal. A line carrying a
# `// fast-tier-inputs: <reason>` comment may build a `..` path from a base that is no crate's (a
# traversal test's temporary directory), never on a line naming a helper. What it cannot see, and
# the record says so: a path built from `std::env::current_dir()` or `file!()`, and a climb taken in
# a later statement on a value an earlier one bound.
#
# One crate is held the older way: _CASE22_OPERATOR_GATED, whose Rust is the operator's to change
# and not this case's to reshape. crate-reads.py reads its `../` literals (and, in a file resolving
# the root, every literal naming a top-level entry), and its reads must still be declared; this case
# pins that its Dockerfile read is found and declared, so the exception cannot hide the crate.
_CASE22_OPERATOR_GATED="jkb-land-trust"

# _crate_reads <repo root> <scanner crates> <exempt crates> — crate-reads.py's findings, sorted:
# `read\t<crate>\t<path>` and `refused\t<crate>\t<why>`.
_crate_reads() {
    python3 -B "$repo_root/scripts/tests/crate-reads.py" "$1" "$2" "$3" | LC_ALL=C sort -u
}

# _unread_violations <reads file> — each read (`<crate>\t<path>`) under (or containing) an exempt
# prefix.
_unread_violations() {
    local c r prefix
    while IFS=$'\t' read -r c r; do
        [ -n "$r" ] || continue
        r="${r%/}"
        for prefix in $_GATE_UNREAD_BY_CRATES; do
            prefix="${prefix%/}"
            case "$r" in "$prefix" | "$prefix"/*) printf '%s (%s, under %s/)\n' "$r" "$c" "$prefix" ;; esac
            case "$prefix" in "$r"/*) printf '%s (%s, contains %s/)\n' "$r" "$c" "$prefix" ;; esac
        done
    done <"$1"
}

# _undeclared_reads <repo root> <reads file> <inputs file> — each read (`<crate>\t<path>`) no entry
# of its crate covers (a build input every crate is tested for is covered already), and each entry
# that covers no read of its crate, names no crate under crates/, or sits under an exempt prefix or
# a build input: one finding per line.
_undeclared_reads() {
    local root="$1" reads="$2" list="$3" dir name c r entry entry_crate extra covered input names=" " prefix
    for dir in "$root"/crates/*/; do
        [ -f "$dir/Cargo.toml" ] || continue
        name="$(sed -n 's/^name = "\(.*\)"$/\1/p' "$dir/Cargo.toml" | head -1)"
        names="$names$name "
    done
    while IFS=$'\t' read -r c r; do
        [ -n "$r" ] || continue
        covered=""
        for input in $_GATE_BUILD_INPUTS; do
            ! _gate_input_covers "$input" "$r" || covered=1
        done
        while read -r entry_crate entry extra || [ -n "$entry_crate" ]; do
            case "$entry_crate" in '' | '#'*) continue ;; esac
            [ "$entry_crate" = "$c" ] || continue
            ! _gate_input_covers "$entry" "$r" || covered=1
        done <"$list"
        [ -n "$covered" ] || printf '%s reads %s, which none of its entries covers\n' "$c" "$r"
    done <"$reads"
    while read -r entry_crate entry extra || [ -n "$entry_crate" ]; do
        case "$entry_crate" in '' | '#'*) continue ;; esac
        if [ -z "$entry" ] || [ -n "$extra" ]; then
            printf 'the line `%s %s %s` is not `<crate> <path>`\n' "$entry_crate" "$entry" "$extra"
            continue
        fi
        case "$names" in
            *" $entry_crate "*) ;;
            *)
                printf '%s names %s, which is no crate under crates/\n' "$entry" "$entry_crate"
                continue
                ;;
        esac
        for prefix in $_GATE_UNREAD_BY_CRATES $_GATE_BUILD_INPUTS; do
            case "$entry" in "$prefix"*) printf '%s %s is under %s, which the selection never reads this file for\n' "$entry_crate" "$entry" "$prefix" ;; esac
        done
        covered=""
        while IFS=$'\t' read -r c r; do
            [ "$c" = "$entry_crate" ] || continue
            ! _gate_input_covers "$entry" "$r" || covered=1
        done <"$reads"
        [ -n "$covered" ] || printf '%s %s covers no read of %s: take it out\n' "$entry_crate" "$entry" "$entry_crate"
    done <"$list"
}

# _plant22 <workspace> <crate> <file under src/> — the Rust on stdin, as <file> of a crate named
# <crate>, with the canonical manifest_dir() in its lib.rs.
_plant22() {
    mkdir -p "$1/crates/$2/src/$(dirname "$3")"
    [ -f "$1/crates/$2/Cargo.toml" ] || printf '[package]\nname = "%s"\n' "$2" >"$1/crates/$2/Cargo.toml"
    cat >"$1/crates/$2/src/$3"
}

case22() {
    local reads="$work/reads22" found="$work/found22" probe="$work/probe22" refuse="$work/refuse22"
    local bad="" want got scanners p
    if ! command -v python3 >/dev/null 2>&1; then
        fail "crate reads" "python3 is not installed, and crate-reads.py is what this case checks with"
        return
    fi

    # The detector, against planted crates. x reads through every allowed form: an include_str! of
    # docs/ from src/, repo_file() of a file, of a directory, of another crate's file and of its
    # own, a manifest_dir().join() inside the crate, a `..` comparison, a marked traversal line,
    # and a repo_file() that sits in a comment and in a raw string (neither a read). s is a scanner,
    # whose crates/ reads need no line. y is held the operator-gated way: a root reader's literals
    # and a `../` include.
    rm -rf "$probe" "$refuse"
    mkdir -p "$probe/docs" "$probe/ui" "$probe/scripts" "$probe/.claude/commands" "$probe/.container" \
        "$probe/crates/y" "$refuse/scripts"
    : >"$probe/CLAUDE.md"
    printf '[package]\nname = "%s"\n' jkb-y >"$probe/crates/y/Cargo.toml"
    # An include! of the crate's own source from its tests/ is no read and no refusal.
    mkdir -p "$probe/crates/x/tests"
    printf 'include!("../src/x.rs");\n' >"$probe/crates/x/tests/it.rs"
    _plant22 "$probe" x lib.rs <<'RS'
const A: &str = include_str!("../../../docs/x.md");
pub(crate) fn manifest_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"))
}
pub(crate) fn repo_file(path: &str) -> std::path::PathBuf {
    manifest_dir().join("../..").join(path)
}
fn f() { let p = repo_file("ui/fixture.json"); let q = crate::repo_file(".claude/commands/"); }
fn g() { let p = repo_file("crates/y/src/lib.rs"); let own = repo_file("crates/x/src/lib.rs"); }
fn h() { let s = manifest_dir().join("src/lib.rs"); if seg == ".." { return; } }
fn i() { assert!(ok, "scripts/setup.sh does not map"); read(repo_file("CLAUDE.md")); }
fn j() {
    let t = tmp.join(".."); // fast-tier-inputs: climbs out of a temporary directory
}
// let commented = repo_file("commented.md");
fn k() { let raw = r#"repo_file("in-a-string.md")"#; }
RS
    _plant22 "$probe" s lib.rs <<'RS'
fn manifest_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"))
}
fn crates_scan() -> std::path::PathBuf {
    manifest_dir().join("..")
}
fn git_checkout() -> std::path::PathBuf {
    manifest_dir()
}
fn repo_file(path: &str) -> std::path::PathBuf {
    manifest_dir().join("../..").join(path)
}
fn t() { walk(&crates_scan()); git(&git_checkout()); read(repo_file("crates/x/src/lib.rs")); }
RS
    _plant22 "$probe" y root.rs <<'RS'
fn h() { let root = manifest_dir().join("../.."); read(root.join("CLAUDE.md")); let s = "not a path"; }
fn i() { walk(root.join("scripts")); let d = include_str!("../../../.container/Dockerfile"); }
RS
    got="$(_crate_reads "$probe" s jkb-y | tr '\t\n' ': ')"
    want="read:jkb-y:.container/Dockerfile read:jkb-y:CLAUDE.md read:jkb-y:scripts/ read:x:.claude/commands/ \
read:x:CLAUDE.md read:x:crates/y/src/lib.rs read:x:docs/x.md read:x:ui/fixture.json "
    [ "$got" = "$want" ] || {
        fail "crate reads: detector" "the planted crates' reads came out as [$got], wanted [$want]"
        return
    }

    # Every other way to reach the repository root is refused, each planted in a crate of its own.
    # p01-p03 are review's planted forms: a crates directory joined with a `../` literal (A, built
    # with `..` and with `.parent()`), and `.parent()` climbing from it (B); p04-p05 its root helper
    # defined in one file and called from another (C). p17 is no refusal: a relative `../` path
    # `cargo test` resolves against the crate is a read, which must then be declared.
    for p in p01 p02 p03 p04 p05 p06 p07 p08 p09 p10 p11 p12 p13 p14 p15 p16 p17 p18 p19 p20 p21 p22 \
        p23 p24 p25 p26 p27 p28 p29 p30 p31 p32 p33 p34 p35 p36; do
        printf 'pub(crate) fn manifest_dir() -> std::path::PathBuf {\n    std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set"))\n}\n' \
            | _plant22 "$refuse" "$p" lib.rs
    done
    cat >>"$refuse/crates/p01/src/lib.rs" <<'RS'
fn crates_dir() -> PathBuf { manifest_dir().join("..") }
fn t() { read(crates_dir().join("../scripts/merge-queue.sh")); }
RS
    cat >>"$refuse/crates/p02/src/lib.rs" <<'RS'
fn crates_dir() -> PathBuf { manifest_dir().parent().unwrap().to_owned() }
fn t() { read(crates_dir().join("../scripts/merge-queue.sh")); }
RS
    cat >>"$refuse/crates/p03/src/lib.rs" <<'RS'
fn crates_dir() -> PathBuf {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set"));
    dir.parent().unwrap().to_owned()
}
fn t() { read(crates_dir().parent().unwrap().join("scripts/merge-queue.sh")); }
RS
    printf 'mod a;\nfn t() { read(a::root().join("scripts/merge-queue.sh")); }\n' >>"$refuse/crates/p04/src/lib.rs"
    _plant22 "$refuse" p04 a.rs <<'RS'
pub fn root() -> PathBuf { crate::manifest_dir().join("../..") }
RS
    printf 'mod a;\nfn t() { read(a::root().join("scripts/merge-queue.sh")); }\n' >>"$refuse/crates/p05/src/lib.rs"
    _plant22 "$refuse" p05 a.rs <<'RS'
pub fn root() -> PathBuf { crate::manifest_dir().ancestors().nth(2).unwrap().to_owned() }
RS
    cat >>"$refuse/crates/p06/src/lib.rs" <<'RS'
fn crates_scan() -> std::path::PathBuf { manifest_dir().join("..") }
fn t() { read(crates_scan().parent().unwrap().join("scripts/merge-queue.sh")); }
RS
    cat >>"$refuse/crates/p07/src/lib.rs" <<'RS'
fn repo_file(path: &str) -> std::path::PathBuf { manifest_dir().join("../..").join(path) }
const NAME: &str = "scripts/merge-queue.sh";
fn t() { read(repo_file(NAME)); }
RS
    cat >>"$refuse/crates/p08/src/lib.rs" <<'RS'
fn repo_file(path: &str) -> std::path::PathBuf { manifest_dir().join("../../..").join(path) }
RS
    cat >>"$refuse/crates/p09/src/lib.rs" <<'RS'
fn t() { let d = manifest_dir(); read(d.join("x")); }
RS
    cat >>"$refuse/crates/p10/src/lib.rs" <<'RS'
const UP: &str = "..";
RS
    cat >>"$refuse/crates/p11/src/lib.rs" <<'RS'
fn t() { read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("x")); }
RS
    cat >>"$refuse/crates/p12/src/lib.rs" <<'RS'
fn t() { let up = tmp.join(".."); // fast-tier-inputs:
}
RS
    cat >>"$refuse/crates/p13/src/lib.rs" <<'RS'
fn t() { read(manifest_dir().join("../../scripts/merge-queue.sh")); } // fast-tier-inputs: no
RS
    cat >>"$refuse/crates/p14/src/lib.rs" <<'RS'
fn crates_scan() -> std::path::PathBuf { manifest_dir().join("..") }
RS
    cat >>"$refuse/crates/p15/src/lib.rs" <<'RS'
fn t() { read(manifest_dir().join("x").join(std::path::Component::ParentDir)); }
RS
    cat >>"$refuse/crates/p17/src/lib.rs" <<'RS'
fn t() { read(std::fs::read_to_string("../../scripts/merge-queue.sh")); }
RS
    # Review's round-2 forms: a helper renamed or passed as a value (p18-p21), include! and an
    # include_str! of a concat! (p22-p23, reads a change to scripts/ must reach), and what climbs
    # above the repository root (p24-p25), a CARGO_MANIFEST_DIR name held in a constant (p26), and an
    # include of something no literal names (p27).
    cat >>"$refuse/crates/p18/src/lib.rs" <<'RS'
use crate::repo_file as rf;
fn t() { read(rf("scripts/merge-queue.sh")); }
RS
    cat >>"$refuse/crates/p19/src/lib.rs" <<'RS'
fn t() { let f = repo_file; read(f("scripts/merge-queue.sh")); }
RS
    cat >>"$refuse/crates/p20/src/lib.rs" <<'RS'
fn t() { let v: Vec<_> = NAMES.iter().copied().map(repo_file).collect(); }
RS
    cat >>"$refuse/crates/p21/src/lib.rs" <<'RS'
use crate::git_checkout as gc;
fn t() { git(&gc()); }
RS
    cat >>"$refuse/crates/p22/src/lib.rs" <<'RS'
include!("../../../scripts/x.rs");
RS
    cat >>"$refuse/crates/p23/src/lib.rs" <<'RS'
const S: &str = include_str!(concat!("../../../", "scripts/x"));
RS
    cat >>"$refuse/crates/p24/src/lib.rs" <<'RS'
const S: &str = include_str!("../../../../../etc/passwd");
RS
    cat >>"$refuse/crates/p25/src/lib.rs" <<'RS'
fn t() { read(std::fs::read_to_string("../../../etc/passwd")); }
RS
    cat >>"$refuse/crates/p26/src/lib.rs" <<'RS'
const K: &str = "CARGO_MANIFEST_DIR";
fn t() { read(std::path::PathBuf::from(std::env::var_os(K).unwrap()).join("x")); }
RS
    cat >>"$refuse/crates/p27/src/lib.rs" <<'RS'
include!(FILE);
RS
    # Round 3's: a `../` literal naming the repository root or crates/ itself, a base a path is
    # built from at run time (p28-p33). A bare `..` stays data (x's comparison above).
    printf 'fn t() { std::env::set_current_dir(std::env::current_dir().unwrap().join("x")); cd("../.."); }\n' \
        >>"$refuse/crates/p28/src/lib.rs"
    printf 'fn t() { git(["-C", "../..", "ls-files"]); }\n' >>"$refuse/crates/p29/src/lib.rs"
    printf 'fn t() { std::fs::read_dir("../../").unwrap(); }\n' >>"$refuse/crates/p30/src/lib.rs"
    printf 'fn t() { walk("../../crates/"); }\n' >>"$refuse/crates/p31/src/lib.rs"
    printf 'fn t() { walk("../../."); }\n' >>"$refuse/crates/p32/src/lib.rs"
    printf 'fn t() { walk("../e1/../.."); }\n' >>"$refuse/crates/p33/src/lib.rs"
    # Round 4's: the same climbs spelled with a leading `./` (p34-p35), and one that reads a file
    # (p36, a read that must be declared like p17's).
    printf 'fn t() { foo("./../.."); }\n' >>"$refuse/crates/p34/src/lib.rs"
    printf 'fn t() { std::env::set_current_dir(".//./../.."); }\n' >>"$refuse/crates/p35/src/lib.rs"
    printf 'fn t() { read(std::fs::read_to_string("./../../scripts/merge-queue.sh")); }\n' >>"$refuse/crates/p36/src/lib.rs"
    _crate_reads "$refuse" "p06 p16" "" >"$found"
    for p in p01 p02 p03 p04 p05 p06 p07 p08 p09 p10 p11 p12 p13 p14 p15 p16 p18 p19 p20 p21 p24 p25 \
        p26 p27 p28 p29 p30 p31 p32 p33 p34 p35; do
        grep -q "^refused"$'\t'"$p"$'\t' "$found" || bad="$bad $p"
    done
    for want in "p17 scripts/merge-queue.sh" "p22 scripts/x.rs" "p23 scripts/x" "p36 scripts/merge-queue.sh"; do
        grep -qx "read"$'\t'"${want/ /$'\t'}" "$found" || bad="$bad [${want%% *} read]"
    done
    if [ -n "$bad" ]; then
        fail "crate reads: refused forms" "these planted ways to reach the root drew no finding:$bad \
(crate-reads.py said: $(tr '\t\n' ': ' <"$found"))"
        return
    fi
    ok "crate-reads.py refuses every planted way to reach the repository root but repo_file()"

    # An entry the repository ignores is no top-level entry: a default cargo build leaves an ignored
    # target/ at the root (CI's checkout, never the dev container's, which builds elsewhere), and
    # the exempt crate's `at("target")` read as a read of it on CI alone. A planted repository with
    # an ignored target/ and an untracked keep/: the exempt crate naming both reads keep/ only.
    local ign="$work/ignored22"
    rm -rf "$ign"
    mkdir -p "$ign/target/debug" "$ign/keep"
    : >"$ign/target/debug/jkb"
    : >"$ign/keep/x"
    printf '/target/\n' >"$ign/.gitignore"
    git -C "$ign" init -q
    mkdir -p "$ign/crates/z"
    printf '[package]\nname = "%s"\n' jkb-z >"$ign/crates/z/Cargo.toml"
    _plant22 "$ign" z root.rs <<'RS'
fn h() { let root = manifest_dir().join("../.."); at("target"); read(root.join("keep/x")); }
RS
    got="$(_crate_reads "$ign" "" jkb-z | tr '\t\n' ': ')"
    [ "$got" = "read:jkb-z:keep/x " ] || {
        fail "crate reads: ignored entries" "the exempt crate's reads in a repository ignoring \
target/ came out as [$got], wanted [read:jkb-z:keep/x ]"
        return
    }
    ok "crate-reads.py counts no top-level entry the repository ignores (a build's target/)"

    _crate_reads "$repo_root" "$_GATE_SCANS_EVERY_CRATE" "$_CASE22_OPERATOR_GATED" >"$found"
    if grep -q '^refused' "$found"; then
        fail "crate reads: forms" "crates/' Rust reaches outside a crate in a way the guard cannot \
follow (read through repo_file(\"<path from the root>\") instead):
$(grep '^refused' "$found" | cut -f2- | tr '\t' ' ')"
        return
    fi
    grep '^read' "$found" | cut -f2- >"$reads"
    for want in "jkb-cli AGENTS.md" "jkb-core CLAUDE.md" "jkb-core scripts/setup.sh" \
        "jkb-cli .claude/commands/review.md" "jkb-cli .container/sweep-transcripts.sh" \
        "jkb-api ui/core/test/fixtures/board-wire.json" "jkb-cli crates/jkb-land/" \
        "jkb-land crates/jkb-cli/" "jkb-types scripts/merge-queue.sh"; do
        grep -qxF "${want/ /$'\t'}" "$reads" || bad="$bad [$want not found]"
    done
    if [ -n "$bad" ]; then
        fail "crate reads: coverage" "reads every crate test is known to make were not found, so this \
case asserts less than it says:$bad (found: $(tr '\t\n' ': ' <"$reads"))"
    elif got="$(_unread_violations "$reads")" && [ -n "$got" ]; then
        fail "crate reads: exempt prefix read" "these paths are read by crates/' Rust but sit under a \
prefix _GATE_UNREAD_BY_CRATES (scripts/lib.sh) exempts, so a change to them would select no crate: \
$(tr '\n' ' ' <<<"$got")— take the prefix out of the list"
    else
        ok "every crate reaches outside itself through the forms the guard follows, and none reads a path under _GATE_UNREAD_BY_CRATES ($(grep -c . "$reads") reads checked)"
    fi

    # The operator-gated crate is held the older way, and that way still finds its reads, each of
    # which the list declares: the exception narrows how its Rust is read, never whether.
    if [ ! -f "$repo_root/crates/$_CASE22_OPERATOR_GATED/Cargo.toml" ]; then
        fail "crate reads: operator-gated" "_CASE22_OPERATOR_GATED names $_CASE22_OPERATOR_GATED, \
which is no crate: take the exception out"
    elif ! grep -qxF "$_CASE22_OPERATOR_GATED"$'\t'".container/Dockerfile" "$reads"; then
        fail "crate reads: operator-gated" "$_CASE22_OPERATOR_GATED's read of .container/Dockerfile \
(jail/tests.rs) was not found, so its exception hides what it reads"
    elif ! grep -qxF "$_CASE22_OPERATOR_GATED .container/Dockerfile" "$repo_root/crates/fast-tier-inputs"; then
        fail "crate reads: operator-gated" "crates/fast-tier-inputs does not declare \
$_CASE22_OPERATOR_GATED's read of .container/Dockerfile"
    else
        ok "$_CASE22_OPERATOR_GATED, the operator-gated exception, still has its reads found and declared"
    fi

    # Every read is declared in crates/fast-tier-inputs under its crate, and every entry there is a
    # read. First the checker itself, against the probe: a missing entry, a stale one, a crate that
    # does not exist, and an entry under an exempt prefix are each a finding, and a full list none.
    _crate_reads "$probe" s jkb-y | grep '^read' | grep -v 'docs/' | cut -f2- >"$work/probe22.reads"
    printf '%s\n' '# a comment' 'x ui/fixture.json' 'x CLAUDE.md' 'x .claude/commands/' 'x crates/y/' \
        'jkb-y CLAUDE.md' 'jkb-y scripts/' 'jkb-y .container/Dockerfile' >"$work/probe22.full"
    got="$(_undeclared_reads "$probe" "$work/probe22.reads" "$work/probe22.full")"
    if [ -n "$got" ]; then
        fail "crate inputs: checker" "a list naming every planted read drew findings: $got"
        return
    fi
    printf '%s\n' 'x ui/fixture.json' 'x CLAUDE.md' 'x .claude/commands/' 'jkb-y CLAUDE.md' \
        'jkb-y scripts/setup.sh' 'jkb-y .container/Dockerfile' 'jkb-y ui/' 'nobody scripts/' 'x docs/x.md' \
        'x Cargo.lock' >"$work/probe22.short"
    got="$(_undeclared_reads "$probe" "$work/probe22.reads" "$work/probe22.short")"
    for want in 'jkb-y reads scripts/, which none of its entries covers' 'jkb-y ui/ covers no read of jkb-y' \
        'x reads crates/y/src/lib.rs, which none of its entries covers' \
        'scripts/ names nobody' 'x docs/x.md is under docs/' 'x Cargo.lock is under Cargo.lock'; do
        grep -qF "$want" <<<"$got" || bad="$bad [$want]"
    done
    if [ -n "$bad" ]; then
        fail "crate inputs: checker" "these findings were missing:$bad (it said: $got)"
        return
    fi
    if [ ! -f "$repo_root/crates/fast-tier-inputs" ]; then
        fail "crate inputs" "crates/fast-tier-inputs is missing, so every change selects ALL"
    elif got="$(_undeclared_reads "$repo_root" "$reads" "$repo_root/crates/fast-tier-inputs")" && [ -n "$got" ]; then
        fail "crate inputs" "crates/fast-tier-inputs does not say what the crates read:
$got"
    else
        ok "crates/fast-tier-inputs names every path outside its directory a crate reads, and nothing else"
    fi

    # The crates that define `crates_scan()`, the one way to walk every crate, are exactly
    # _GATE_SCANS_EVERY_CRATE, which gate_affected_crates adds to every selection. (crate-reads.py
    # refuses a definition elsewhere; this says so in the scanners' own words.)
    scanners="$(grep -rlE 'fn crates_scan\(' "$repo_root"/crates --include='*.rs' \
        | sed "s#^$repo_root/crates/##; s#/.*##" | LC_ALL=C sort -u | tr '\n' ' ')"
    if [ "$scanners" = "$_GATE_SCANS_EVERY_CRATE " ]; then
        ok "the crates that scan every crate's sources are exactly _GATE_SCANS_EVERY_CRATE ($scanners)"
    else
        fail "crate reads: scanners" "crates defining crates_scan() are [$scanners] but \
_GATE_SCANS_EVERY_CRATE in scripts/lib.sh is [$_GATE_SCANS_EVERY_CRATE]"
    fi

    # The container group's trigger paths include every input check-config.sh reads outside .container/.
    got="$(gate_container_inputs "$repo_root" | tr '\n' ' ')"
    bad=""
    for want in .container/ .github/workflows/ci.yml crates/jkb-cli/src/transcripts.rs ui/vscode/package.json; do
        case " $got" in *" $want "*) ;; *) bad="$bad $want" ;; esac
    done
    if [ -z "$bad" ]; then
        ok "the container group triggers on every file its checks read outside .container/"
    else
        fail "container inputs" "gate_container_inputs is missing:$bad (it said: $got)"
    fi

    # This case reads every crate's Rust, so the fast tier must run this suite when any of it
    # changes. It did not: the header named two .rs files, a test literal starting `docs/` in another
    # passed the fast tier, and the merge queue's full gate was the first to fail on it.
    for want in crates/jkb-core/src/workflow/agents/tests.rs crates/fast-tier-inputs scripts/tests/crate-reads.py; do
        got="$(gate_select_suites "$repo_root/scripts/tests" "$want")"
        if grep -qx "$repo_root/scripts/tests/dev-scripts.test.sh" <<<"$got"; then
            ok "a change to $want selects this suite in the fast tier"
        else
            fail "crate reads: tier" "a change to $want does not select dev-scripts.test.sh, so the \
fast tier skips the crate-reads check: widen its fast-tier-paths header"
        fi
    done
}
# ONE `run_cases`, because the harness requires the call to name every defined case — which is how
# it catches a case written and never wired up.
echo "==> scripts/*.sh: a reachable toolchain, and no pipe into a quiet grep"
# THE GATE'S UI HALF IS ONE SCRIPT (scripts/ui-gate.sh), and check.sh calls it the way the design says:
# in the checkout (no `--export`, which would install into an export of HEAD), without the land gate's
# JKB_REQUIRE_ELECTRON_SMOKE (whose preflight refuses the sandbox-off run the agent sandbox needs; the
# smokes are required through JKB_UI_SMOKE_REQUIRED instead, case32), and with the jkb this gate built
# as the wire test's JKB_BIN. The merge queue is the caller that exports and requires.
case25() {
    local code call
    code="$(sed 's/[[:space:]]#.*$//; s/^[[:space:]]*#.*$//' "$repo_root/scripts/check.sh")"
    call="$(grep -n 'ui-gate\.sh' <<<"$code" || true)"
    if [ -z "$call" ]; then
        fail "check.sh: ui half" "check.sh does not call scripts/ui-gate.sh"
        return
    fi
    if grep -q -- '--export' <<<"$call"; then
        fail "check.sh: ui half" "check.sh runs ui-gate.sh with --export: $call"
    elif grep -q 'JKB_REQUIRE_ELECTRON_SMOKE' <<<"$code"; then
        fail "check.sh: ui half" "check.sh sets the land gate's JKB_REQUIRE_ELECTRON_SMOKE, whose preflight refuses the agent sandbox"
    elif ! grep -q 'JKB_BIN="\$JKB_CHECK_BIN"' <<<"$code"; then
        fail "check.sh: ui half" "check.sh does not hand ui-gate.sh the jkb it built as JKB_BIN"
    else
        ok "check.sh runs the ui half through ui-gate.sh, in the checkout, without the land gate's preflight, with its own jkb"
    fi
}

# --- 27. the CI-only areas are one list in two languages -----------------------------------------
# lib.sh's gate_ci_only_paths decides which landings a `ci` session pushes at once; jkb_core::staging's
# CI_ONLY_AREAS decides which failing CI job blames which landing. A prefix added to one and not the
# other pushes a change CI is never asked to blame, or blames one that was never pushed early.
case27() {
    local rust shell
    rust="$(grep -E '^pub const CI_ONLY_AREAS' "$repo_root/crates/jkb-core/src/staging.rs" \
        | grep -oE '\("[a-z]+", "[^"]+"\)' | sed -E 's/.*, "([^"]+)"\)/\1/' | sort)"
    shell="$(bash -c ". '$repo_root/scripts/lib.sh'; gate_ci_only_paths" | sort)"
    if [ -z "$rust" ] || [ -z "$shell" ]; then
        fail "ci-only areas: premise" "read [$rust] from staging.rs and [$shell] from lib.sh"
    elif [ "$rust" = "$shell" ]; then
        ok "lib.sh's CI-only prefixes equal jkb_core::staging's CI_ONLY_AREAS ($(tr '\n' ' ' <<<"$shell"))"
    else
        fail "ci-only areas" "staging.rs has [$(tr '\n' ' ' <<<"$rust")], lib.sh has [$(tr '\n' ' ' <<<"$shell")]"
    fi
    bash -c ". '$repo_root/scripts/lib.sh'; gate_touches_ci_only src/a.rs ui/app/x.ts" \
        && ! bash -c ". '$repo_root/scripts/lib.sh'; gate_touches_ci_only src/a.rs docs/ui.md" \
        && ok "...and gate_touches_ci_only matches a prefix, not a substring" \
        || fail "ci-only areas: match" "gate_touches_ci_only misjudged a path"
}

# --- 29. a branch's new migrations continue the base's TIP -----------------------------------------
# Parallel branches each pick the next migration number on their own base; once one lands, the
# other's repeats a version on the integration branch while its own tree and its change since the
# merge-base still look clean. gate_migration_order reads the base's tip, so it names the collision
# (and a gap) the moment the other branch has landed. Each scenario is a branch `work` committed in a
# planted repository whose main holds V001…V003.
_mig29() {
    local r="$1" f
    shift
    mkdir -p "$r/crates/jkb-core/src/migrations"
    for f in "$@"; do
        printf -- '-- %s\n' "$f" >"$r/crates/jkb-core/src/migrations/$f"
    done
    git_q -C "$r" add -A && git_q -C "$r" commit -qm "$*"
}

case29() {
    local r="$work/mig29" out rc bad="" b0
    rm -rf "$r"
    mkdir -p "$r"
    if ! { git_q -C "$r" init -q -b main && _mig29 "$r" V001__init.sql V002__fts.sql \
        && b0="$(git -C "$r" rev-parse HEAD)" && _mig29 "$r" V003__theirs.sql; } >/dev/null 2>&1; then
        fail "migration order: plant" "could not plant $r"
        return
    fi
    _work29() { git_q -C "$r" checkout -q -B work "$1" >/dev/null 2>&1; }

    # Cut before main's V003 landed, the branch adds its own V003: taken on the tip.
    _work29 "$b0" && _mig29 "$r" V003__mine.sql >/dev/null 2>&1
    out="$(gate_migration_order "$r" main 2>&1)"; rc=$?
    case "$rc:$out" in
        1:*"V003__mine.sql: V003 is taken on main by V003__theirs.sql"*"renumber this branch's migrations to V004…V004"*) ;;
        *) bad="$bad [repeat: $rc: $out]" ;;
    esac
    # On the tip, V004 continues it.
    _work29 main && _mig29 "$r" V004__mine.sql >/dev/null 2>&1
    out="$(gate_migration_order "$r" main 2>&1)"; rc=$?
    [ "$rc" = 0 ] || bad="$bad [next number: $rc: $out]"
    # On the tip, V005 leaves a gap at V004.
    _work29 main && _mig29 "$r" V005__mine.sql >/dev/null 2>&1
    out="$(gate_migration_order "$r" main 2>&1)"; rc=$?
    case "$rc:$out" in
        1:*"V005__mine.sql: main ends at V003, so V004 is next"*) ;;
        *) bad="$bad [gap: $rc: $out]" ;;
    esac
    # Cut before V003, then merged main: the branch's V003 is the base's own, and V004 continues it.
    _work29 "$b0" && git_q -C "$r" merge -q --no-ff --no-edit main >/dev/null 2>&1 && _mig29 "$r" V004__mine.sql >/dev/null 2>&1
    out="$(gate_migration_order "$r" main 2>&1)"; rc=$?
    [ "$rc" = 0 ] || bad="$bad [merged base: $rc: $out]"
    # THE INCIDENT: cut from main at V003 and adding V004, while main moved on to its own V004. The
    # merge-base holds V003 alone, so only the tip shows the collision.
    _work29 main && _mig29 "$r" V004__mine.sql >/dev/null 2>&1
    git_q -C "$r" checkout -q main >/dev/null 2>&1 && _mig29 "$r" V004__theirs.sql >/dev/null 2>&1
    git_q -C "$r" checkout -q work >/dev/null 2>&1
    out="$(gate_migration_order "$r" main 2>&1)"; rc=$?
    case "$rc:$out" in
        1:*"V004__mine.sql: V004 is taken on main by V004__theirs.sql"*"to V005…V005"*) ;;
        *) bad="$bad [base moved past the merge-base: $rc: $out]" ;;
    esac
    out="$(gate_migration_order "$r" no-such-ref 2>&1)"; rc=$?
    [ "$rc" = 2 ] || bad="$bad [an unlistable ref: $rc: $out]"
    if [ -z "$bad" ]; then
        ok "gate_migration_order: a branch's migrations must continue the base's tip, naming the tip's file or the gap"
    else
        fail "migration order" "$bad"
    fi
    # check.sh hands it the --base ref (the tip), never the merge-base it measures the change from.
    if grep -qE '^    gate_migration_order "\$root" "\$ref"$' "$repo_root/scripts/check.sh"; then
        ok "check.sh runs gate_migration_order against the --base ref"
    else
        fail "migration order: check.sh" "step_migration_order does not call gate_migration_order \"\$root\" \"\$ref\""
    fi
}

# --- 30. the ui step's inputs outside ui/ are ui/fast-tier-inputs' --------------------------------
# A ui test reads a file outside ui/ only through ui/test-support/repo-file.mjs, which takes only the
# paths ui/fast-tier-inputs lists, and check.sh reads the same list: a change to a listed file alone
# runs the ui step (it once skipped as "ui/ unchanged", and the merge queue found the failure), and a
# listed path that does not exist, or no list at all, fails the step by name. Planned only, against a
# stub cargo, in a planted repository.
case30() {
    local h="$work/home30" r="$work/gate30" plan="$work/g30.plan" bad="" out
    local ui_step='{"name":"ui (typecheck + build + tests)"'
    mkdir -p "$h/.cargo" "$work/bin30"
    cat >"$work/meta30.json" <<META
{"workspace_root":"$r","packages":[
 {"name":"jkb-core","manifest_path":"$r/crates/jkb-core/Cargo.toml","dependencies":[]}
]}
META
    printf '%s\n' '#!/bin/sh' "[ \"\$1\" = metadata ] && { cat '$work/meta30.json'; exit 0; }" 'exit 1' >"$work/bin30/cargo"
    chmod +x "$work/bin30/cargo"
    printf 'export PATH="%s:$PATH"\n' "$work/bin30" >"$h/.cargo/env"
    if ! _plant_gate_repo "$r" >/dev/null 2>&1; then
        fail "ui inputs: plant" "could not plant a repository under $r"
        return
    fi
    _plan30() {
        : >"$plan"
        (cd "$r" && env -i HOME="$h" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/not-a-container" \
            JKB_CHECK_PLAN="$plan" JKB_CHECK_PLAN_ONLY=1 bash "$r/scripts/check.sh" --fast --base main 2>&1 >/dev/null)
    }
    # The base lists data/x.txt, padded and among a comment and a blank line, as repoFile() reads it.
    mkdir -p "$r/data" && printf 'one\n' >"$r/data/x.txt"
    printf '# read by a ui test\n\n  data/x.txt  \n' >"$r/ui/fast-tier-inputs"
    git_q -C "$r" add -A && git_q -C "$r" commit -qm listed && git_q -C "$r" branch -f main HEAD
    printf 'two\n' >"$r/data/x.txt" && git_q -C "$r" commit -qam data
    out="$(_plan30)" || bad="$bad [listed: plan-only exited $?: $out]"
    grep -qxF "$ui_step"',"status":"pass","secs":null,"detail":"changes data/x.txt"}' "$plan" \
        || bad="$bad [a change to a listed file alone did not plan the ui step with its path]"
    # An unlisted file outside ui/ is still no ui input.
    git_q -C "$r" branch -f main HEAD
    printf 'one\n' >"$r/data/y.txt" && git_q -C "$r" add -A && git_q -C "$r" commit -qm unlisted
    out="$(_plan30)" || bad="$bad [unlisted: plan-only exited $?: $out]"
    grep -qxF "$ui_step"',"status":"skip","secs":null,"detail":"ui/ unchanged"}' "$plan" \
        || bad="$bad [an unlisted file planned the ui step]"
    # A listed path that does not exist fails the step, naming it.
    printf 'data/gone.txt\n' >>"$r/ui/fast-tier-inputs" && git_q -C "$r" commit -qam gone
    out="$(_plan30)"
    grep -qxF "$ui_step"',"status":"fail","secs":null,"detail":"scope check exit 1"}' "$plan" \
        || bad="$bad [a listed path that does not exist did not fail the ui step]"
    case "$out" in
        *"ui/fast-tier-inputs lists data/gone.txt, which does not exist"*) ;;
        *) bad="$bad [the missing path was not named: $out]" ;;
    esac
    # And so does no list at all.
    git_q -C "$r" rm -q ui/fast-tier-inputs && git_q -C "$r" commit -qm unlisted-all
    out="$(_plan30)"
    grep -qxF "$ui_step"',"status":"fail","secs":null,"detail":"scope check exit 1"}' "$plan" \
        || bad="$bad [a missing list did not fail the ui step]"
    case "$out" in
        *"ui/fast-tier-inputs is missing"*) ;;
        *) bad="$bad [the missing list was not named: $out]" ;;
    esac
    if [ -z "$bad" ]; then
        ok "check.sh runs the ui step for a change to a file ui/fast-tier-inputs lists, and fails it on a stale list"
    else
        fail "ui inputs" "$bad: $(tr '\n' '|' <"$plan" | tail -c 600)"
    fi
}

# --- 31. a step's note is on its summary row -----------------------------------------------------
# gate_note, inside a step, puts its text on the step's row beside the verdict (and in the exported
# detail), so a PASS that left something out never reads as a bare PASS; a failing step keeps its
# exit status first; outside a step it is refused. Take the note out of gate_step and the rows are bare.
case31() {
    local out steps bad=""
    steps="$work/g31.steps"
    : >"$steps"
    out="$(_GATE_STEPS="$steps" _gate_run "$work/g31" '
        set -e
        s_note() { gate_note "Electron smokes skipped: no display"; gate_note "and another"; echo "went on"; }
        s_fail() { gate_note "half done"; false; }
        s_bare() { :; }
        gate_step "noted" s_note
        gate_step "failed" s_fail
        gate_step "bare" s_bare
        gate_summary')"
    grep -Eq '^PASS  noted +[0-9]+s  \(Electron smokes skipped: no display; and another\)$' <<<"$out" \
        || bad="$bad [no noted PASS row]"
    grep -Eq '^FAIL  failed +[0-9]+s  \(exit 1; half done\)$' <<<"$out" || bad="$bad [no noted FAIL row]"
    grep -Eq '^PASS  bare +[0-9]+s$' <<<"$out" || bad="$bad [a step with no note carried one]"
    case "$out" in *"went on"*) ;; *) bad="$bad [gate_note ended its step]" ;; esac
    grep -qF '"name":"noted","status":"pass"' "$steps" \
        && grep -qF '"detail":"Electron smokes skipped: no display; and another"}' "$steps" \
        || bad="$bad [the note is not the exported detail: $(tr '\n' '|' <"$steps")]"
    if (. "$repo_root/scripts/lib.sh"; gate_note "outside" >/dev/null 2>&1); then
        bad="$bad [gate_note outside a step returned 0]"
    fi
    if [ -z "$bad" ]; then
        ok "gate_note puts its text on the step's summary row and in its exported detail"
    else
        fail "gate runner: note" "$bad: $(printf '%s' "$out" | tr '\n' '|' | tail -c 600)"
    fi
}

# --- 32. check.sh's ui step starts a display, and requires the smokes where the image has Electron --
# step_ui, taken from check.sh as it is and run against a stub ui-gate.sh that records what it was
# given: JKB_UI_DISPLAY=1 always, JKB_UI_SMOKE_REQUIRED=1 only when JKB_ELECTRON_BINARY names an
# executable, and the smokes' SKIPPED line (ui-gate's electron-smokes file) becomes the step's note.
case32() {
    local r="$work/ui32" fn out bad="" bin="$work/ui32-electron"
    rm -rf "$r"; mkdir -p "$r/scripts"
    fn="$(awk '/^step_ui\(\) \{$/,/^\}$/' "$repo_root/scripts/check.sh")"
    if [ -z "$fn" ]; then
        fail "check.sh: ui step" "no step_ui in check.sh"
        return
    fi
    cat >"$r/scripts/ui-gate.sh" <<'EOF'
#!/bin/sh
echo "DISPLAY_WANTED=${JKB_UI_DISPLAY-<unset>} SMOKE_REQUIRED=${JKB_UI_SMOKE_REQUIRED-<unset>}" >"$UI32_SEEN"
mkdir -p "$JKB_UI_LOGS"
[ -n "${UI32_LINE:-}" ] && echo "$UI32_LINE" >"$JKB_UI_LOGS/electron-smokes"
exit 0
EOF
    chmod +x "$r/scripts/ui-gate.sh"
    printf '#!/bin/sh\n' >"$bin"
    _run32() {
        env -u JKB_CHECK_STEPS -u JKB_UI_DISPLAY -u JKB_UI_SMOKE_REQUIRED "$@" UI32_SEEN="$work/ui32.seen" \
            bash -c '. "$1/scripts/lib.sh"; pnpm_onto_path() { :; }; root="$2"; JKB_CHECK_BIN=/nowhere
                eval "$3"; gate_init "$4"; gate_step "ui" step_ui; gate_summary' \
            _ "$repo_root" "$r" "$fn" "$(mkdir -p "$work/g32" && echo "$work/g32")" 2>&1
    }
    chmod -x "$bin"
    out="$(_run32 JKB_ELECTRON_BINARY="$bin")"
    grep -qx 'DISPLAY_WANTED=1 SMOKE_REQUIRED=' "$work/ui32.seen" || bad="$bad [not executable: $(cat "$work/ui32.seen")]"
    out="$(_run32 -u JKB_ELECTRON_BINARY)"
    grep -qx 'DISPLAY_WANTED=1 SMOKE_REQUIRED=' "$work/ui32.seen" || bad="$bad [unset: $(cat "$work/ui32.seen")]"
    grep -Eq '^PASS  ui +[0-9]+s$' <<<"$out" || bad="$bad [no line, yet a note: $out]"
    chmod +x "$bin"
    out="$(_run32 JKB_ELECTRON_BINARY="$bin" UI32_LINE="ui-gate: Electron smokes: SKIPPED: no display on Linux")"
    grep -qx 'DISPLAY_WANTED=1 SMOKE_REQUIRED=1' "$work/ui32.seen" || bad="$bad [executable: $(cat "$work/ui32.seen")]"
    grep -Eq '^PASS  ui +[0-9]+s  \(Electron smokes skipped: no display on Linux\)$' <<<"$out" \
        || bad="$bad [the skip is not on the row: $out]"
    out="$(_run32 JKB_ELECTRON_BINARY="$bin" UI32_LINE="ui-gate: Electron smokes: ran (6 files)")"
    grep -Eq '^PASS  ui +[0-9]+s$' <<<"$out" || bad="$bad [a run carried a note: $out]"
    if [ -z "$bad" ]; then
        ok "check.sh's ui step asks for a display, requires the smokes only with the image's Electron, and notes a skip"
    else
        fail "check.sh: ui step" "$bad"
    fi
}

# --- 33. both tiers run the personal-identifier scan, and a finding fails it ---------------------
# check.sh's `personal identifiers` step runs scripts/scrub-scan.sh over the tree, and the messages
# and added lines since the merge-base, unscoped, in both tiers. Run for real in a planted repository
# (cargo is a failing stub, as in case2): a planted stand-in address fails the step in each tier and
# is named by path and kind only. A later commit removing it still fails, since the branch's commits
# are published with the address in them; with the commit rewritten away the step passes. The
# address is written in two pieces, so this file is not itself a finding.
case33() {
    local h="$work/home33" r="$work/gate33" args out status bad="" addr="zed.qux""@""gmail.com"
    mkdir -p "$h/.cargo" "$work/bin33"
    printf '%s\n' '#!/bin/sh' 'exit 1' >"$work/bin33/cargo"
    chmod +x "$work/bin33/cargo"
    printf 'export PATH="%s:$PATH"\n' "$work/bin33" >"$h/.cargo/env"
    if ! _plant_gate_repo "$r" >/dev/null 2>&1; then
        fail "scrub step: plant" "could not plant a repository under $r"
        return
    fi
    _run33() {
        # shellcheck disable=SC2086
        out="$(cd "$r" && env -i HOME="$h" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/not-a-container" \
            bash "$r/scripts/check.sh" $1 2>&1)"
        status=$?
    }
    printf 'by %s\n' "$addr" >"$r/docs/y.md"
    git_q -C "$r" add -A && git_q -C "$r" commit -qm planted
    for args in "" "--fast --base main"; do
        _run33 "$args"
        grep -qE '^FAIL  personal identifiers \(scripts/scrub-scan\.sh\)' <<<"$out" \
            || bad="$bad [${args:-full}: the step did not fail on a planted address (status $status)]"
        grep -qxF "docs/y.md:1: email" <<<"$out" || bad="$bad [${args:-full}: the finding is not named]"
        grep -qF "$addr" <<<"$out" && bad="$bad [${args:-full}: the gate printed the address]"
    done
    git_q -C "$r" rm -q docs/y.md && git_q -C "$r" commit -qm unplanted
    for args in "" "--fast --base main"; do
        _run33 "$args"
        grep -qE '^FAIL  personal identifiers \(scripts/scrub-scan\.sh\)' <<<"$out" \
            || bad="$bad [${args:-full}: a removal commit hid the address its parent added (status $status)]"
        grep -qF "docs/y.md:1: email" <<<"$out" || bad="$bad [${args:-full}: the added line is not named]"
        grep -qF "$addr" <<<"$out" && bad="$bad [${args:-full}: the gate printed the address]"
    done
    git_q -C "$r" reset -q --hard HEAD~2
    for args in "" "--fast --base main"; do
        _run33 "$args"
        grep -qE '^PASS  personal identifiers \(scripts/scrub-scan\.sh\)' <<<"$out" \
            || bad="$bad [${args:-full}: the step did not pass on a clean tree: $(grep -iE 'personal|scrub' <<<"$out" | tr '\n' '|')]"
    done
    [ -z "$bad" ] && ok "both tiers run the personal-identifier scan, and a planted address fails it, removed or not" \
        || fail "scrub step: check.sh" "$bad"
}

# --- 34. no heredoc inside a command substitution -----------------------------------------------
# setup.sh and build-app.sh run under macOS /bin/bash 3.2, whose `$( )` parser scans for the
# matching paren without honouring heredoc bodies. lib.sh's `chainer_body` once captured
# `body="$(cat <<'CHAIN' ... CHAIN\n)"`, and one apostrophe in that heredoc ("jkb's") opened a
# quote that ran on through the file: bash 3.2 refused lib.sh at line 793, so setup.sh exited 2
# and the Code Factory build failed. bash 5 parses it correctly, so nothing in the container saw it.
# The fix is to cat the heredoc from its own function and capture that function's output.
#
# The files checked are setup.sh, build-app.sh and every file they source as
# `. "$repo_root/scripts/<f>"`, read from their own lines so a newly sourced file is covered.
# KNOWN LIMIT: a `$(` on one line with its heredoc opened on a later line is not caught; nothing
# here is written that way, and catching it would need a real parser.
#
# _heredoc_in_subst <file> — each non-comment line where `$(` is followed, before any `)`, by a
# `<<` heredoc operator (not a `<<<` here-string).
_heredoc_in_subst() {
    grep -nE '\$\(([^)]*[^<)])?<<([^<]|$)' "$1" | grep -vE '^[0-9]+:[[:space:]]*#' || true
}

case34() {
    local f files="" hits bad="" probe="$work/heredoc-subst.sh"
    {
        printf '%s\n' "x=\"\$(cat <<'E'" 'a' 'E' ')"'
        printf '%s\n' 'while read -r l; do :; done <<<"$(printf a)"'
        printf '%s\n' 'while read -r l; do :; done <<EOF' '$(printf b)' 'EOF'
        printf '%s\n' "# y=\"\$(cat <<'E'"
    } >"$probe"
    if [ "$(_heredoc_in_subst "$probe" | cut -d: -f1 | tr '\n' ' ')" != "1 " ]; then
        fail "heredoc in \$( ): detector" "the detector read the probe as [$(_heredoc_in_subst "$probe" | tr '\n' '|')], wanted line 1 only"
        return
    fi
    for f in setup.sh build-app.sh; do
        files="$files $f $(sed -nE 's|^[[:space:]]*\. "\$repo_root/scripts/([^"]+)".*|\1|p' "$repo_root/scripts/$f" | tr '\n' ' ')"
    done
    for f in $(tr ' ' '\n' <<<"$files" | sed '/^$/d' | sort -u); do
        [ -f "$repo_root/scripts/$f" ] || { bad="$bad $f: sourced but missing;"; continue; }
        hits="$(_heredoc_in_subst "$repo_root/scripts/$f")"
        [ -z "$hits" ] || bad="$bad $f: $(tr '\n' ' ' <<<"$hits");"
    done
    case " $files " in *" lib.sh "*) ;; *) bad="$bad [lib.sh is not among the sourced files: $files];" ;; esac
    [ -z "$bad" ] && ok "no heredoc inside a command substitution in setup.sh, build-app.sh or what they source" \
        || fail "heredoc in \$( ): bash 3.2" "cat the heredoc from its own function and capture that:$bad"
}

# --- 35. pool builds run at low CPU and IO priority -------------------------------------------
# cargo-env.sh's item 5: in the container, a build into a pool renices and ionices the wrapper's own
# shell (nice 10, idle IO), so cargo and everything else it starts inherit both; never under
# merge-queue.sh, never for a private target directory or outside the container, never raising a
# niceness, never failing a build. A stub `cargo` records `nice` and `ionice -p $$` as it runs.
#
# Each run first sets its own IO class back to best-effort (allowed unprivileged), so the case means
# the same when this suite itself runs under a niced check.sh. Its niceness cannot be lowered, so the
# niceness half of "unchanged" is checked against the niceness the run started with.
_prio_run() {
    local script="$1"; shift
    local envs=() a
    while [ "$#" -gt 0 ]; do
        a="$1"; shift
        [ "$a" = -- ] && break
        envs+=("$a")
    done
    rm -f "$work/prio.log"
    (
        _pool_env
        export JKB_TRACE=0 PATH="$work/prio-bin:$PATH" PRIO_LOG="$work/prio.log"
        [ "${#envs[@]}" -eq 0 ] || export "${envs[@]}"
        ionice -c2 -n4 -p "$BASHPID" >/dev/null 2>&1 || true
        cd "$repo_root" && "$@" "$script"
    ) >"$work/prio.out" 2>&1
}

case35() {
    local h="$work/pool-home" p1 bad="" rc base log io want s
    if ! command -v renice >/dev/null 2>&1 || ! command -v ionice >/dev/null 2>&1 \
        || [ ! -r "/proc/$$/stat" ]; then
        skip "pool builds' priority: needs renice, ionice and /proc"
        return
    fi
    io="$(command -v ionice)"
    p1="$h/.cargo/target-pool-1"
    mkdir -p "$p1" "$h/.cargo/target-agent7" "$work/pool-bin" "$work/prio-bin" "$work/prio-fail" "$work/prio-mq"
    : >"$work/pool-marker"
    echo 1048576 >"$work/pool-du.kb"
    _pool_stubs 209715200
    _pool_reset
    cat >"$work/prio-bin/cargo" <<STUB
#!/bin/sh
printf '%s %s\n' "\$(nice)" "\$("$io" -p \$\$ 2>/dev/null | cut -d: -f1)" >>"\$PRIO_LOG"
exit 0
STUB
    printf '%s\n' '#!/bin/sh' 'exit 1' >"$work/prio-fail/renice"
    printf '%s\n' '#!/bin/sh' 'exit 1' >"$work/prio-fail/ionice"
    # A merge queue that runs the build through a subshell, a shell that does not exec its command,
    # and an `env` exec: merge-queue.sh is the build's great-grandparent, not its parent.
    printf '%s\n' '#!/usr/bin/env bash' '( sh -c '"'"'"$@"; rc=$?; exit "$rc"'"'"' sh env "$@" )' >"$work/prio-mq/merge-queue.sh"
    chmod +x "$work/prio-bin/cargo" "$work/prio-fail/renice" "$work/prio-fail/ionice" "$work/prio-mq/merge-queue.sh"
    base="$(ionice -c2 -n4 -p "$BASHPID" >/dev/null 2>&1; nice)"
    want=10; [ "$base" -le 10 ] || want="$base"

    # (a) build.sh, test.sh with no arguments (both cargo runs, the doctests' subshell included) and
    # clippy.sh, each into a pool: niceness 10, idle IO, on every cargo call.
    for s in build.sh test.sh clippy.sh; do
        _prio_run "scripts/$s" CARGO_TARGET_DIR="$p1" --; rc=$?
        log="$(sort -u "$work/prio.log" 2>/dev/null | tr '\n' '|')"
        [ "$rc" = 0 ] && [ "$log" = "$want idle|" ] || bad="$bad [(a) $s: exit $rc, saw '$log': $(head -c 300 "$work/prio.out")]"
    done
    [ "$(wc -l <"$work/prio.log" 2>/dev/null | tr -d ' ')" = 1 ] || bad="$bad [(a) clippy.sh ran cargo $(wc -l <"$work/prio.log") times]"
    _prio_run scripts/test.sh CARGO_TARGET_DIR="$p1" --
    [ "$(wc -l <"$work/prio.log" 2>/dev/null | tr -d ' ')" = 2 ] || bad="$bad [(a) test.sh reached $(wc -l <"$work/prio.log" 2>/dev/null) cargo runs, not 2]"

    # (b) JKB_BUILD_PRIORITY=normal, (c) a private target directory, (d) outside the container:
    # unchanged.
    for s in "JKB_BUILD_PRIORITY=normal CARGO_TARGET_DIR=$p1" \
        "JKB_ALLOW_PRIVATE_TARGET=1 CARGO_TARGET_DIR=$h/.cargo/target-agent7" \
        "JKB_CONTAINER_MARKER=$work/no-marker CARGO_TARGET_DIR=$p1"; do
        # shellcheck disable=SC2086
        _prio_run scripts/build.sh $s --; rc=$?
        log="$(cat "$work/prio.log" 2>/dev/null)"
        [ "$rc" = 0 ] && [ "$log" = "$base best-effort" ] || bad="$bad [($s): exit $rc, saw '$log', wanted '$base best-effort': $(head -c 300 "$work/prio.out")]"
    done

    # (e) under merge-queue.sh, an ancestor but not the parent: unchanged.
    _prio_run scripts/build.sh CARGO_TARGET_DIR="$p1" -- "$work/prio-mq/merge-queue.sh"; rc=$?
    log="$(cat "$work/prio.log" 2>/dev/null)"
    [ "$rc" = 0 ] && [ "$log" = "$base best-effort" ] || bad="$bad [(e) under merge-queue.sh: exit $rc, saw '$log': $(head -c 300 "$work/prio.out")]"

    # (f) started at niceness 15 (or higher): never raised.
    if [ "$base" -le 15 ]; then
        _prio_run scripts/build.sh CARGO_TARGET_DIR="$p1" -- nice -n "$((15 - base))"; rc=$?
        log="$(cat "$work/prio.log" 2>/dev/null)"
        [ "$rc" = 0 ] && [ "$log" = "15 idle" ] || bad="$bad [(f) from nice 15: exit $rc, saw '$log']"
    fi

    # (g) an unknown JKB_BUILD_PRIORITY refuses, naming both values, and cargo never runs.
    _prio_run scripts/build.sh JKB_BUILD_PRIORITY=bogus CARGO_TARGET_DIR="$p1" --; rc=$?
    { [ "$rc" = 2 ] && grep -q "JKB_BUILD_PRIORITY is 'bogus'.*low.*normal" "$work/prio.out" && [ ! -e "$work/prio.log" ]; } \
        || bad="$bad [(g) bogus: exit $rc, ran cargo: $([ -e "$work/prio.log" ] && echo yes || echo no): $(head -c 300 "$work/prio.out")]"

    # (h) a renice and an ionice that refuse never fail the build.
    _prio_run scripts/build.sh CARGO_TARGET_DIR="$p1" PATH="$work/prio-fail:$work/prio-bin:$work/pool-bin:$PATH" --; rc=$?
    { [ "$rc" = 0 ] && [ -s "$work/prio.log" ]; } || bad="$bad [(h) refusing renice/ionice: exit $rc: $(head -c 300 "$work/prio.out")]"

    [ -z "$bad" ] && ok "pool builds run at nice 10 and idle IO; not under merge-queue.sh, privately, outside the container, or with JKB_BUILD_PRIORITY=normal; never raised, never fatal" \
        || fail "pool builds' priority" "$bad"
}

# --- 36. the personal-identifier step's reach is the commits it scans ---------------------------
# `jkb check reuse` is keyed on the tree, and this step reads history the tree does not fix, so its
# scope names every commit it scans, by full id, as the plan line's reach: a run that scanned other
# commits (a reworded message, a rebase keeping the tip's tree) then covers nothing here. (a) A
# plan of the quick tier reaches exactly `rev-list main..HEAD`; (b) a reworded HEAD with the same
# tree is a different reach; (c) with HEAD at the merge-base there is no reach; (d) the full tier
# with a base naming no merge-base has no reach and still scans the tree; (e) past jkb-types' MAX_REACH commits
# the reach is the one word `<base>..<tip>`, so a recording is never refused for its size.
case36() {
    local h="$work/home36" r="$work/gate36" plan="$work/g36.plan" bad="" want got before line out
    local step='{"name":"personal identifiers (scripts/scrub-scan.sh)"'
    mkdir -p "$h/.cargo" "$work/bin36"
    printf '%s\n' '#!/bin/sh' 'exit 1' >"$work/bin36/cargo"
    chmod +x "$work/bin36/cargo"
    printf 'export PATH="%s:$PATH"\n' "$work/bin36" >"$h/.cargo/env"
    if ! _plant_gate_repo "$r" >/dev/null 2>&1; then
        fail "scrub reach: plant" "could not plant a repository under $r"
        return
    fi
    _plan36() {
        : >"$plan"
        # shellcheck disable=SC2086
        (cd "$r" && env -i HOME="$h" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/not-a-container" \
            JKB_CHECK_PLAN="$plan" JKB_CHECK_PLAN_ONLY=1 $2 bash "$r/scripts/check.sh" $1 >/dev/null 2>&1)
    }
    # _reach36 — the step's reach from the plan, one id per line, or nothing when it has none.
    _reach36() {
        grep -F "$step" "$plan" | sed -n 's/.*"reach":\[\(.*\)\].*/\1/p' | tr ',' '\n' | tr -d '"'
    }
    printf 'three\n' >"$r/docs/x.md" && git_q -C "$r" commit -qam second
    _plan36 "--fast --base main" "" || bad="$bad [(a) plan-only exited $?]"
    want="$(git -C "$r" rev-list main..HEAD)"
    got="$(_reach36)"
    [ "$(wc -l <<<"$want" | tr -d ' ')" = 2 ] || bad="$bad [(a) premise: $(wc -l <<<"$want") commits]"
    [ -n "$got" ] && [ "$got" = "$want" ] || bad="$bad [(a) reach [$got], wanted [$want]]"
    line="$(grep -F "$step" "$plan")"
    case "$line" in
        *'"status":"pass"'*'"detail":"scans the messages and added lines of 2 commit(s) since '*) ;;
        *) bad="$bad [(a) the plan line does not say what it scans: $line]" ;;
    esac
    before="$got"
    git_q -C "$r" commit -q --amend -m "second, reworded"
    _plan36 "--fast --base main" "" || bad="$bad [(b) plan-only exited $?]"
    got="$(_reach36)"
    { [ -n "$got" ] && [ "$got" != "$before" ] && [ "$got" = "$(git -C "$r" rev-list main..HEAD)" ]; } \
        || bad="$bad [(b) a reworded commit left the reach [$got], was [$before]]"
    # (e) past MAX_REACH commits the reach is the one range word, which only the same range holds;
    # check.sh's cap is jkb-types' own number.
    grep -qxF 'pub const MAX_REACH: usize = 500;' "$repo_root/crates/jkb-types/src/check.rs" \
        || bad="$bad [(e) jkb-types' MAX_REACH is no longer the 500 check.sh's scope_scrub assumes]"
    local tip tree n=0 mb
    tip="$(git -C "$r" rev-parse HEAD)" && tree="$(git -C "$r" rev-parse 'HEAD^{tree}')"
    while [ "$n" -lt 499 ]; do
        tip="$(git -C "$r" -c user.name=t -c user.email=t@t.invalid commit-tree "$tree" -p "$tip" -m "e$n")" || break
        n=$((n + 1))
    done
    git_q -C "$r" reset -q --soft "$tip"
    mb="$(git -C "$r" merge-base HEAD main)"
    _plan36 "--fast --base main" "" || bad="$bad [(e) plan-only exited $?]"
    got="$(_reach36)"
    [ "$got" = "$mb..$tip" ] || bad="$bad [(e) 501 commits: reach [$(head -c 200 <<<"$got")], wanted [$mb..$tip]]"
    grep -qF '"detail":"scans the messages and added lines of 501 commit(s) since ' <<<"$(grep -F "$step" "$plan")" \
        || bad="$bad [(e) the detail does not count 501 commits]"
    git_q -C "$r" branch -f main HEAD
    _plan36 "--fast --base main" "" || bad="$bad [(c) plan-only exited $?]"
    line="$(grep -F "$step" "$plan")"
    [ "$line" = "$step"',"status":"pass","secs":null,"detail":null}' ] \
        || bad="$bad [(c) HEAD at the merge-base: $line]"
    _plan36 "" "JKB_CHECK_BASE=no-such-ref" || bad="$bad [(d) plan-only exited $?]"
    line="$(grep -F "$step" "$plan")"
    [ "$line" = "$step"',"status":"pass","secs":null,"detail":null}' ] \
        || bad="$bad [(d) full tier, no merge-base: $line]"
    out="$(cd "$r" && env -i HOME="$h" PATH="/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/not-a-container" \
        JKB_CHECK_BASE=no-such-ref bash "$r/scripts/check.sh" 2>&1)"
    grep -qE '^PASS  personal identifiers \(scripts/scrub-scan\.sh\)' <<<"$out" \
        && grep -qF "names no commit with a merge-base here: commit messages not scanned" <<<"$out" \
        || bad="$bad [(d) the full tier with no merge-base did not scan the tree alone: $(grep -iE 'personal|scrub|merge-base' <<<"$out" | tr '\n' '|')]"
    [ -z "$bad" ] && ok "the personal-identifier step's reach is the commits it scans, so a reworded history is a new reach" \
        || fail "scrub reach: check.sh" "$bad: $(tr '\n' '|' <"$plan" | tail -c 600)"
}

run_cases case0 case1 case2 case3 case4 case5 case6 case7 case8 case9 case10 case11 case12 case13 case13_budget \
    case13_disks case13_report case13_affinity case13_unguarded case13_manifest case14 \
    case15 case16 case17 case18 case19 case20 case21 case22 case23 case24 case25 case26 case27 case28 case29 \
    case30 case31 case32 case33 case34 case35 case36

finish
