#!/usr/bin/env bash
# fast-tier-paths: scripts/ci-annotate.sh .github/workflows/ci.yml
# scripts/ci-annotate.sh: one GitHub Actions `::error` line carrying the last 60 lines of a log, with
# the workflow-command encoding applied (a raw newline would end the command after its first line,
# and GitHub would show only that). An empty or missing log still names the failing step.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
script="$repo_root/scripts/ci-annotate.sh"

case_last_sixty_lines() {
    local log="$work/long.log" out want
    for i in $(seq 1 100); do echo "line $i"; done >"$log"
    out="$(bash "$script" "$log" "rust tests")"
    want="::error title=rust tests::$(seq 41 100 | sed 's/^/line /' | awk 'BEGIN{ORS="%0A"}{print}' | sed 's/%0A$//')"
    [ "$out" = "$want" ] && ok "the last 60 lines, on one line, joined by %0A" \
        || fail "annotate: tail" "got: ${out:0:200}…"
    [ "$(printf '%s\n' "$out" | wc -l | tr -d ' ')" = 1 ] && ok "...and exactly one line of output" \
        || fail "annotate: one line" "$(printf '%s\n' "$out" | wc -l) lines"
}

case_encoding() {
    local log="$work/enc.log" out
    printf '100%% done\r\nnext: a, b\n' >"$log"
    out="$(bash "$script" "$log" "ui: smoke, 1")"
    [ "$out" = "::error title=ui%3A smoke%2C 1::100%25 done%0D%0Anext: a, b" ] \
        && ok "% CR LF are encoded in the message; : and , too in the title" \
        || fail "annotate: encoding" "got: $out"
}

case_empty_and_missing() {
    local out
    : >"$work/empty.log"
    out="$(bash "$script" "$work/empty.log" "check")"
    [ "$out" = "::error title=check::check had no output to quote (the log is empty)" ] \
        && ok "an empty log still emits a named annotation" || fail "annotate: empty" "got: $out"
    out="$(bash "$script" "$work/nope.log" "check")"
    [ "$out" = "::error title=check::check had no output to quote (no log was written)" ] \
        && ok "a missing log still emits a named annotation" || fail "annotate: missing" "got: $out"
    bash "$script" only-one >/dev/null 2>&1
    [ "$?" = 2 ] && ok "a wrong argument count is a usage error" || fail "annotate: usage" "not exit 2"
}

# THE WORKFLOW CALLS IT AFTER EVERY STEP IT COVERS. A step whose output is not tee'd, or whose
# failure has no annotate step after it, fails in CI with nothing for jkb's CI poller to read.
case_workflow_wires_it() {
    local wf="$repo_root/.github/workflows/ci.yml" n_tee n_ann
    n_tee="$(grep -c 'tee "\$RUNNER_TEMP/' "$wf" || true)"
    n_ann="$(grep -c 'scripts/ci-annotate.sh "\$RUNNER_TEMP/' "$wf" || true)"
    if [ "$n_tee" -ge 2 ] && [ "$n_tee" = "$n_ann" ]; then
        ok "ci.yml tees $n_tee step(s) to a log and annotates each one on failure"
    else
        fail "annotate: workflow" "ci.yml tees $n_tee step(s) and annotates $n_ann"
    fi
}

run_cases case_last_sixty_lines case_encoding case_empty_and_missing case_workflow_wires_it
finish
