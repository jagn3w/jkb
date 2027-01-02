#!/usr/bin/env bash
# fast-tier-paths: scripts/* .github/workflows/* .claude/hooks/* .container/*
# Every script run as ./scripts/<name>.sh is executable in the index.
#
# A commit once dropped scripts/scrub-scan.sh from 100755 to 100644, and PR CI then failed with
# "./scripts/scrub-scan.sh: Permission denied" at .github/workflows/ci.yml. Nothing before CI saw
# it: the land gate and scrub-scan.test.sh both run the scanner through `bash`, which does not need
# the bit. This suite reads the mode git records, which is the one a fresh checkout gets, for every
# script a workflow, another script or a hook invokes by path.
#
# A sourced file (lib.sh, cargo-env.sh, harness.sh) is 100644 and is never named as ./scripts/…, so
# it is not held to the rule. A reference to a path the index does not hold is a fixture name planted
# inside a test, not a script, and is skipped.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

# The places a script is invoked from by path.
ref_roots=(.github/workflows scripts .claude/hooks .container)

# script_refs <repo> — every tracked ./scripts/…sh path the index's content names, one per line,
# each as "<mode> <path>". An untracked match is skipped with an if, not `[ … ] && printf`: as the
# loop's last command, a false test would be the pipeline's exit status, so an untracked LAST match
# (a fixture literal sorting after every real script) would fail the scan.
script_refs() {
    local repo="$1" ref path mode
    git -C "$repo" grep --cached -hoE '\./scripts/[A-Za-z0-9_./-]+\.sh' -- "${ref_roots[@]}" \
        | sort -u | while IFS= read -r ref; do
            path="${ref#./}"
            mode="$(git -C "$repo" ls-files -s -- "$path" | awk '{ print $1 }')"
            if [ -n "$mode" ]; then
                printf '%s %s\n' "$mode" "$path"
            fi
        done
}

# unexecutable <script_refs output> — the lines whose mode is not 100755.
unexecutable() {
    printf '%s\n' "$1" | awk 'NF && $1 != "100755"'
}

# Read the real repository BEFORE isolating git: isolate_git drops the caller's safe.directory
# grants, without which git refuses a checkout owned by another user (the dev container's).
real_refs="$(script_refs "$repo_root")"
real_rc=$?

new_workdir
isolate_git "$work/home"

case_repo_scripts_executable() {
    local bad n
    if [ "$real_rc" -ne 0 ] || [ -z "$real_refs" ]; then
        fail "repo: references" "no tracked ./scripts/*.sh reference found (exit $real_rc): the scan is broken"
        return
    fi
    n="$(printf '%s\n' "$real_refs" | wc -l | tr -d ' ')"
    grep -q ' scripts/scrub-scan\.sh$' <<<"$real_refs" \
        && ok "the scan sees scripts/scrub-scan.sh, which ci.yml runs by path" \
        || fail "repo: scrub-scan" "scripts/scrub-scan.sh is not among the references: $real_refs"
    bad="$(unexecutable "$real_refs")"
    if [ -z "$bad" ]; then
        ok "all $n script(s) run as ./scripts/<name>.sh are 100755 in the index"
    else
        fail "repo: modes" "not executable in the index (fix: git update-index --chmod=+x <path>):
$bad"
    fi
}

# A throwaway repository whose workflow, script and hook each run a script by path, one of them
# committed at 100644, and a sourced file and a fixture name that must not be reported.
case_dropped_bit_caught() {
    local r="$work/plant" refs bad s
    mkdir -p "$r/scripts/tests" "$r/.github/workflows" "$r/.claude/hooks"
    git_q -C "$r" init -q -b main
    printf '#!/bin/sh\n' >"$r/scripts/mode-probe-a.sh"
    printf '#!/bin/sh\n' >"$r/scripts/mode-probe-b.sh"
    printf '#!/bin/sh\n' >"$r/scripts/mode-probe-c.sh"
    printf 'x=1\n' >"$r/scripts/mode-probe-lib.sh"
    printf 'steps:\n  - run: ./scripts/mode-probe-a.sh --flag\n' >"$r/.github/workflows/ci.yml"
    printf '. scripts/mode-probe-lib.sh\n./scripts/mode-probe-b.sh\n' >"$r/scripts/mode-probe-c.sh"
    printf '#!/bin/sh\nexec ./scripts/mode-probe-c.sh "$@"\n' >"$r/.claude/hooks/h.sh"
    printf 'planted ./scripts/tests/mode-probe-absent.sh\n' >"$r/scripts/tests/t.test.sh"
    git_q -C "$r" add -A
    git_q -C "$r" update-index --chmod=+x scripts/mode-probe-a.sh scripts/mode-probe-b.sh \
        scripts/mode-probe-c.sh
    git_q -C "$r" commit -qm plant

    refs="$(script_refs "$r")"
    bad="$(unexecutable "$refs")"
    [ -z "$bad" ] && [ "$(printf '%s\n' "$refs" | wc -l | tr -d ' ')" = 3 ] \
        && ok "three executable scripts referenced from a workflow, a script and a hook pass" \
        || fail "plant: clean" "refs: $refs / bad: $bad"
    case "$refs" in
        *mode-probe-lib* | *mode-probe-absent*)
            fail "plant: scope" "a sourced file or an untracked fixture name was checked: $refs" ;;
        *) ok "a sourced file and an untracked fixture name are not held to the rule" ;;
    esac

    for s in a b c; do
        git_q -C "$r" update-index --chmod=-x "scripts/mode-probe-$s.sh"
        bad="$(unexecutable "$(script_refs "$r")")"
        [ "$bad" = "100644 scripts/mode-probe-$s.sh" ] \
            && ok "dropping mode-probe-$s.sh to 100644 is reported" \
            || fail "plant: drop $s" "got: '$bad'"
        git_q -C "$r" update-index --chmod=+x "scripts/mode-probe-$s.sh"
    done
}

# A throwaway repository whose LAST sorted reference names a path the index does not hold: the scan
# still exits 0 and reports only the tracked script.
case_untracked_last_match() {
    local r="$work/untracked-last" refs rc
    mkdir -p "$r/scripts"
    git_q -C "$r" init -q -b main
    printf '#!/bin/sh\n' >"$r/scripts/mode-probe-a.sh"
    printf './scripts/mode-probe-a.sh\n./scripts/zz-mode-probe-absent.sh\n' >"$r/scripts/run.sh"
    git_q -C "$r" add -A
    git_q -C "$r" update-index --chmod=+x scripts/mode-probe-a.sh scripts/run.sh
    git_q -C "$r" commit -qm plant

    refs="$(script_refs "$r")"
    rc=$?
    [ "$rc" -eq 0 ] \
        && ok "an untracked last match leaves the scan's exit status 0" \
        || fail "untracked-last: exit" "script_refs exited $rc (refs: $refs)"
    [ "$refs" = "100755 scripts/mode-probe-a.sh" ] \
        && ok "an untracked last match is skipped and the tracked script reported" \
        || fail "untracked-last: refs" "got: '$refs'"
}

run_cases case_repo_scripts_executable case_dropped_bit_caught case_untracked_last_match

finish
