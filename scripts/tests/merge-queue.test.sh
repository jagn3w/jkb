#!/usr/bin/env bash
# fast-tier-paths: scripts/merge-queue.sh scripts/build.sh scripts/test.sh scripts/cargo-env.sh scripts/cargo-pool.sh
# Behavioural regression test for scripts/merge-queue.sh — the swarm's landing step.
#
# WHY THIS FILE EXISTS. Every behaviour below was verified by hand, in scratch repositories, at
# the moment it was written — and none of it was written down. A review then observed that both
# behavioural fixes in that commit could be DELETED with every committed suite still green:
# nothing anywhere asserted the script's exit codes or whether the base ref actually moved. A
# verification you ran once and did not commit is a verification the next person does not have.
#
# The two questions asked of every case are the two the swarm acts on: WHAT CODE did it exit, and
# DID $BASE MOVE. Those together are the whole contract — the swarm's coordinator reads the
# script's outcome line to decide whether a task group landed, and the base moving is what "landed"
# is supposed to mean. Every case also checks that the outcome line is printed, last, naming the
# code the script exited with; `dev-scripts.test.sh`'s case10 holds the other half of that seam,
# that every code the header documents is classified as this test expects.
#
# The gate is stubbed to exit codes we choose, because this suite is about the QUEUE, not about
# cargo: `build.sh`, `test.sh` and the planted suites read BUILD_RC/TEST_RC/SUITE_RC. `jkb` is
# stubbed too — the real one would write a landing into a live knowledge base.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work"
# The queue's lock and logs live under the cache directory: the suite's own, never the machine's.
export XDG_CACHE_HOME="$work/cache"
# NOT THE DEV CONTAINER, whatever this runs in: the queue asks the build-pool guard before it moves
# anything, and that guard is case_disk's subject. Elsewhere it would read the machine's real disks.
export JKB_CONTAINER_MARKER="$work/not-a-container"

# A repository with the queue in it, a stubbed gate, and a stubbed jkb on PATH.
mkrepo() {
    local r="$work/$1" i
    rm -rf "$r"; mkdir -p "$r/scripts/tests"
    git init -q "$r"
    git -C "$r" config user.email t@t; git -C "$r" config user.name t
    cp "$repo_root/scripts/merge-queue.sh" "$repo_root/scripts/cargo-pool.sh" "$r/scripts/"
    # Each stub records that it ran, and prints its fixture (BUILD_OUT, TEST_OUT, CHECK_OUT, SUITE_OUT,
    # UI_OUT) when one is named, so a case can hand the queue a log shaped like the real step's.
    printf '#!/bin/sh\necho build >>"${GATE_RECORD:-/dev/null}"\n[ -n "${BUILD_OUT:-}" ] && cat "$BUILD_OUT"\nexit ${BUILD_RC:-0}\n' >"$r/scripts/build.sh"
    printf '#!/bin/sh\necho test >>"${GATE_RECORD:-/dev/null}"\n[ -n "${TEST_OUT:-}" ] && cat "$TEST_OUT"\nexit ${TEST_RC:-0}\n'  >"$r/scripts/test.sh"
    # The fast tier: records its argv and exits CHECK_RC.
    printf '#!/bin/sh\necho "check.sh $*" >>"${GATE_RECORD:-/dev/null}"\n[ -n "${CHECK_OUT:-}" ] && cat "$CHECK_OUT"\nexit ${CHECK_RC:-0}\n' >"$r/scripts/check.sh"
    # The ui half: records what the queue handed it, makes the screenshot directory it was given,
    # says why when it cannot run, and exits UI_RC.
    cat >"$r/scripts/ui-gate.sh" <<'UIGATE'
#!/bin/sh
printf 'require=%s commit=%s shots=%s args=%s\n' "${JKB_REQUIRE_ELECTRON_SMOKE:-}" "${JKB_GATE_COMMIT:-}" "${JKB_SMOKE_SHOTS:-}" "$*" >>"${UI_RECORD:-/dev/null}"
[ -n "${JKB_SMOKE_SHOTS:-}" ] && mkdir -p "$JKB_SMOKE_SHOTS"
[ -n "${UI_OUT:-}" ] && cat "$UI_OUT"
[ "${UI_RC:-0}" = 3 ] && echo "ui-gate: cannot run here: no display: DISPLAY is unset and there is no Xvfb"
exit "${UI_RC:-0}"
UIGATE
    chmod +x "$r/scripts/build.sh" "$r/scripts/test.sh" "$r/scripts/check.sh" "$r/scripts/ui-gate.sh"
    # As many planted suites as the base will carry, so `_suite_floor` is satisfiable. SUITE_ONLY, when
    # set, names the one suite that prints SUITE_OUT and exits SUITE_RC; the others print PASS_OUT and pass.
    for i in 1 2 3 4 5; do
        printf '#!/bin/sh\nif [ -z "${SUITE_ONLY:-}" ] || [ "$SUITE_ONLY" = s%s ]; then\n  [ -n "${SUITE_OUT:-}" ] && cat "$SUITE_OUT"\n  exit ${SUITE_RC:-0}\nfi\n[ -n "${PASS_OUT:-}" ] && cat "$PASS_OUT"\nexit 0\n' "$i" >"$r/scripts/tests/s$i.test.sh"
        chmod +x "$r/scripts/tests/s$i.test.sh"
    done
    echo base >"$r/f"
    git -C "$r" add -A; git -C "$r" commit -qm base
    git -C "$r" branch -M trunk
    printf '%s\n' "$r"
}

# queue <repo> [VAR=VAL …] — run the queue over branch `feat`, print "<exit> <moved> <lastline>".
queue() {
    local r="$1"; shift
    local pre post rc out
    # THE BRANCH, NOT WHATEVER `trunk` RESOLVES TO: a bare name prefers a same-named tag, and the
    # tag cases below plant exactly that.
    pre="$(git -C "$r" rev-parse refs/heads/trunk)"
    : >"$r/.jkb-calls"
    # The queue's worktree: the repo's main checkout, unless the case sets QUEUE_WT — run from
    # there, with the repo's own copy of the script, as the coordinator runs it.
    local wt="${QUEUE_WT:-$r}"
    # AWK_DIR, when set, puts the awk under test first on PATH (`case_eject_under_each_awk`).
    out="$( cd "$wt" && PATH="${AWK_DIR:+$AWK_DIR:}$work/bin:$PATH" JKB=jkb JKB_CALLS="$r/.jkb-calls" env "$@" \
        bash "$r/scripts/merge-queue.sh" ${QUEUE_GATE:+--gate "$QUEUE_GATE"} feat trunk "$wt" 2>&1 )"
    rc=$?
    # The whole output, kept beside the repo for `queue_detail`; what this prints is unchanged.
    printf '%s\n' "$out" >"$r.out"
    post="$(git -C "$r" rev-parse refs/heads/trunk)"
    # `grep -c` PRINTS ITS ZERO AND THEN EXITS 1, so `|| echo 0` appends a second zero and every
    # field after it shifts. `|| true` keeps the count grep already printed.
    local calls detail
    # The landing records only: `--check` is the approval question asked before the graft.
    calls="$(grep -v -e '--check' "$r/.jkb-calls" 2>/dev/null | grep -c 'task landed' || true)"
    # ...and git's own text is multi-line, so the detail is flattened rather than trusted to be
    # one field — this harness is parsing it positionally.
    detail="$(tail -1 <<<"$out" | tr '\n' ' ')"
    printf '%s|%s|%s|%s\n' "$rc" "$([ "$pre" = "$post" ] && echo still || echo moved)" \
        "${calls:-0}" "$detail"
}

# queue_detail <repo> — the line before the outcome line of the last `queue` over <repo>: the
# detail a coordinator reports, which `queue`'s positional format does not carry.
queue_detail() { tail -2 "$1.out" | sed -n 1p; }

# check <label> <repo> <want-exit> <want-moved> <want-landed-calls> [VAR=VAL …]
check() {
    local label="$1${AWK_TAG:+ [$AWK_TAG]}" r="$2" want_rc="$3" want_mv="$4" want_jkb="$5"; shift 5
    local got rc mv jkb
    got="$(queue "$r" "$@")"
    IFS='|' read -r rc mv jkb detail <<<"$got"
    # THE OUTCOME LINE, ON EVERY PATH. The coordinator acts on it, so an exit that skips it (a
    # trap lost, an `exec` added) leaves it nothing to act on but a guess.
    if ! [[ "${detail% }" =~ ^merge-queue:\ (landed|eject|stall)\ \(exit\ $rc\)$ ]]; then
        fail "queue: $label outcome line" "the last line is not \`merge-queue: <outcome> (exit $rc)\`: ${detail}"
    fi
    if [ "$rc" = "$want_rc" ] && [ "$mv" = "$want_mv" ] && [ "$jkb" = "$want_jkb" ]; then
        ok "$label → exit $rc, base $mv, $jkb landing record(s)"
    else
        fail "queue: $label" "wanted exit $want_rc with the base $want_mv and $want_jkb \
\`jkb task landed\` call(s); got exit $rc, base $mv, $jkb call(s). A landing recorded over a base \
that did not move closes the whole group. Last line: $(cut -d' ' -f4- <<<"$got")"
    fi
}

# --- the seven states the queue can reach ---------------------------------------------------
case_land() {       # the ordinary path: green gate, base advances
    local r; r="$(mkrepo land)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    check "a green branch lands" "$r" 0 moved 1
}

# THE COORDINATOR'S OWN CLAUDE CODE WORKTREE IS THE QUEUE'S WORKTREE. Inside the agent sandbox
# `git worktree add` cannot run, so there is no `.swarm/integration` to make: the coordinator puts
# the integration branch in the worktree Claude Code gave it, under `.claude/worktrees/`, and the
# queue must land from there exactly as from anywhere else.
case_claude_code_worktree() {
    local r wt; r="$(mkrepo ccwt)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q --detach trunk
    wt="$r/.claude/worktrees/agent-coord"
    git -C "$r" worktree add -q "$wt" trunk
    QUEUE_WT="$wt" check "a branch lands from a Claude Code worktree" "$r" 0 moved 1
    [ "$(git -C "$wt" rev-parse HEAD)" = "$(git -C "$r" rev-parse refs/heads/trunk)" ] \
        || fail "queue: claude code worktree" "the coordinator's worktree is not on the advanced base"
}

# NO REVIEWER'S APPROVAL, NO GRAFT. jkb is asked before anything moves, because the landing is
# recorded only after the graft — refused then, the work would sit on the base with its tasks open.
case_unapproved() {
    local r; r="$(mkrepo unapproved)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    check "a head no reviewer approved stalls, and the base never moves" "$r" 6 still 0 APPROVE_RC=1
    local tip; tip="$(git -C "$r" rev-parse refs/heads/feat)"
    grep -qx "task landed feat --onto trunk --head $tip --gate full --check" "$r/.jkb-calls" \
        && ok "the queue asks jkb about exactly the branch, base, commit and gate it would graft" \
        || fail "queue: approval question" "jkb was not asked \`task landed feat --onto trunk --head $tip --gate full --check\`: $(cat "$r/.jkb-calls")"
}

# THE HEAD IS READ ONCE. A commit the implementer makes after the approval question is not grafted:
# the stub's approval answer commits to the branch, as an implementer racing the queue would.
case_moved_after_approval() {
    local r tip; r="$(mkrepo moved)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    check "a commit made after the approval question is not what lands" "$r" 0 moved 1 \
        RACE_REPO="$r"
    if git -C "$r" cat-file -e refs/heads/trunk:late 2>/dev/null; then
        fail "queue: head read once" "the commit made after the approval question was grafted"
    elif grep -q "^task landed feat --onto trunk --head $tip --gate full --post [0-9a-f]\{40\} --gate-secs [0-9][0-9]*\$" "$r/.jkb-calls"; then
        ok "the landing is recorded at the commit that was asked about and grafted"
    else
        fail "queue: head read once" "the landing was not recorded at $tip: $(cat "$r/.jkb-calls")"
    fi
}

# WHEN jkb RUNS THE QUEUE (`staging.land`): jkb admitted one head and records the landing itself, and
# the jail it runs in has no credential, so the script must call no `jkb` at all. The stub named as
# JKB fails if it is called, and every call is still recorded.
forbidden_jkb() {
    printf '%s\n' '#!/bin/sh' 'printf "FORBIDDEN %s\n" "$*" >> "$JKB_CALLS"' 'exit 99' \
        >"$work/bin/jkb-forbidden"
    chmod +x "$work/bin/jkb-forbidden"
}

case_caller_records() {
    local r tip pre post tips; r="$(mkrepo caller)"
    forbidden_jkb
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    pre="$(git -C "$r" rev-parse refs/heads/trunk)"
    check "an admitted head lands with no jkb call" "$r" 0 moved 0 \
        JKB="$work/bin/jkb-forbidden" MQ_APPROVED_HEAD="$tip" MQ_RECORDS=caller
    [ -s "$r/.jkb-calls" ] \
        && fail "queue: caller records" "the script called jkb: $(cat "$r/.jkb-calls")" \
        || ok "the script called no jkb at all"
    post="$(git -C "$r" rev-parse refs/heads/trunk)"
    tips="$(grep '^merge-queue: tips ' "$r.out")"
    [ "$tips" = "merge-queue: tips $pre $post" ] \
        && ok "it prints the base's tips before and after, once" \
        || fail "queue: caller tips" "wanted \`merge-queue: tips $pre $post\`, got: $tips"
    case "$(queue_detail "$r")" in
        landed:*) ok "the detail line is still the line before the outcome" ;;
        *) fail "queue: caller detail" "the detail is: $(queue_detail "$r")" ;;
    esac
}

# THE QUEUE'S CONTROLS DO NOT REACH THE GATE. The land gate's jail sets MQ_APPROVED_HEAD,
# MQ_RECORDS=caller and JKB=/bin/false for the queue, and this suite's own inner queues read them
# from the environment they inherited: 135 failures in one land gate, every inner queue stalling on
# "feat's head moved after admission (jkb admitted <the real landing's head>)". Run here as the jail
# runs it, with every control set, a planted suite and the build step record what they were handed.
case_caller_controls_do_not_reach_the_gate() {
    local r tip seen; r="$(mkrepo callerenv)"
    forbidden_jkb
    local probe='env | grep -E "^(MQ_[A-Z_]*|JKB)=" >>"$ENV_RECORD"'
    printf '#!/bin/sh\n%s\nexit 0\n' "$probe" >"$r/scripts/tests/s1.test.sh"
    printf '#!/bin/sh\necho build >>"${GATE_RECORD:-/dev/null}"\n%s\nexit 0\n' "$probe" >"$r/scripts/build.sh"
    git -C "$r" commit -qam "the probes"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    : >"$r.env"
    check "a landing run with the land gate's controls lands" "$r" 0 moved 0 \
        JKB="$work/bin/jkb-forbidden" MQ_APPROVED_HEAD="$tip" MQ_RECORDS=caller \
        MQ_FETCH_PAUSES="0 0" MQ_TEST_QUIET=60 MQ_TEST_TIMEOUT=600 ENV_RECORD="$r.env" GATE_RECORD="$r.gate"
    seen="$(tr '\n' ' ' <"$r.env")"
    if grep -q '^build$' "$r.gate" 2>/dev/null && [ -z "$seen" ]; then
        ok "...and neither the build nor a shell suite saw MQ_* or JKB"
    else
        fail "queue: controls leak" "the gate saw: [$seen]; the gate ran: [$(tr '\n' ' ' <"$r.gate" 2>/dev/null)]"
    fi
}

# THE GRAFT IS NAMED BEFORE THE GATE RUNS. jkb's land gate takes the commit to move in from the FIRST
# `merge-queue: graft` line, because everything after it is printed by the candidate's own gate; so
# the line must already be on the queue's stdout when the first gate command starts. The stub
# `build.sh` looks at the live output file and records what it saw.
case_caller_graft_line_precedes_the_gate() {
    local r tip pre graft rc; r="$(mkrepo callergraft)"
    forbidden_jkb
    printf '#!/bin/sh\nif grep -q "^merge-queue: graft " "$LIVE"; then echo seen; else echo unseen; fi >"$SAW"\nexit 0\n' \
        >"$r/scripts/build.sh"
    git -C "$r" commit -qam "a build stub that looks at the queue's output"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    pre="$(git -C "$r" rev-parse refs/heads/trunk)"
    ( cd "$r" && PATH="$work/bin:$PATH" JKB="$work/bin/jkb-forbidden" JKB_CALLS="$r/.jkb-calls" \
        LIVE="$r.live" SAW="$r.saw" MQ_APPROVED_HEAD="$tip" MQ_RECORDS=caller \
        bash "$r/scripts/merge-queue.sh" feat trunk "$r" >"$r.live" 2>&1 )
    rc=$?
    [ "$rc" = 0 ] || fail "queue: caller graft line" "the landing exited $rc: $(tail -2 "$r.live")"
    [ "$(cat "$r.saw" 2>/dev/null)" = seen ] \
        && ok "the graft line is on stdout before the first gate command runs" \
        || fail "queue: caller graft line" "build.sh saw [$(cat "$r.saw" 2>/dev/null)] in the queue's output"
    graft="$(git -C "$r" rev-parse refs/heads/trunk)"
    [ "$(grep -c '^merge-queue: graft ' "$r.live")" = 1 ] \
        && [ "$(grep '^merge-queue: graft ' "$r.live")" = "merge-queue: graft $pre $graft" ] \
        && ok "...naming the base before and the commit the gate passed, once" \
        || fail "queue: caller graft line" "wanted \`merge-queue: graft $pre $graft\` once: $(grep '^merge-queue: graft' "$r.live")"
    # Without the variables the line is not printed: the queue an operator runs is unchanged.
    r="$(mkrepo callergraft2)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    check "a run without the variables lands as before" "$r" 0 moved 1
    grep -q '^merge-queue: graft ' "$r.out" \
        && fail "queue: graft line without caller" "a run without MQ_RECORDS=caller printed it" \
        || ok "...printing no graft line"
}

# THE UI HALF IS THE FOURTH GATE STEP, and its "cannot run here" is a stall of its own (exit 8), not an
# eject: the implementer has nothing to fix in a stale image or a missing display.
case_ui_gate() {
    local r; r="$(mkrepo uigate)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    check "a ui half that cannot run here stalls with exit 8, and the base never moves" "$r" 8 still 0 \
        UI_RC=3 UI_RECORD="$r.ui"
    grep -q 'could not run its ui half here.*no display' "$r.out" \
        && ok "...naming ui-gate's own reason" \
        || fail "queue: ui stall" "the stall does not carry ui-gate's reason: $(tail -2 "$r.out")"
    [ "$(git -C "$r" symbolic-ref --short HEAD 2>/dev/null)" = trunk ] \
        && ok "...and the worktree is back on the base" \
        || fail "queue: ui stall" "the worktree is not on trunk: $(git -C "$r" status | head -1)"
    grep -q '^require=1 ' "$r.ui" \
        && ok "the queue requires the Electron smokes of its ui half (JKB_REQUIRE_ELECTRON_SMOKE=1)" \
        || fail "queue: ui require" "the ui half was not told the smokes are required: $(cat "$r.ui")"
    grep -q ' args=--export ' "$r.ui" \
        && ok "...and runs it on an export of the gated commit" \
        || fail "queue: ui export" "the ui half did not get --export: $(cat "$r.ui")"
    check "a ui half that fails ejects, and the base never moves" "$r" 2 still 0 UI_RC=1
    check "a green ui half lands" "$r" 0 moved 1 UI_RECORD="$r.ui2"
    local graft; graft="$(git -C "$r" rev-parse refs/heads/trunk)"
    grep -q "^merge-queue: screenshots .*/screenshots/$graft\$" "$r.out" \
        && [ "$(tail -1 "$r.out" | cut -c1-21)" = "merge-queue: landed (" ] \
        && ok "the screenshots line names the graft's directory, and the outcome line is still last" \
        || fail "queue: screenshots" "$(tail -3 "$r.out")"
    grep -q "commit=$graft " "$r.ui2" \
        && ok "...and the ui half was told the commit it gates" \
        || fail "queue: ui commit" "$(cat "$r.ui2")"
}

case_ui_gate_missing() {
    local r; r="$(mkrepo uimissing)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" rm -q scripts/ui-gate.sh
    git -C "$r" commit -qam "work, and no ui half"
    git -C "$r" checkout -q trunk
    check "a candidate without scripts/ui-gate.sh ejects, and the base never moves" "$r" 2 still 0
    grep -q 'no scripts/ui-gate.sh' "$r.out" \
        && ok "...naming the missing file" \
        || fail "queue: ui missing" "$(tail -2 "$r.out")"
}

case_caller_moved_head() {
    local r; r="$(mkrepo callermoved)"
    forbidden_jkb
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    check "a head other than the admitted one stalls, and the base never moves" "$r" 6 still 0 \
        JKB="$work/bin/jkb-forbidden" MQ_APPROVED_HEAD="$(printf 'ab%.0s' $(seq 20))" \
        MQ_RECORDS=caller
    [ -s "$r/.jkb-calls" ] \
        && fail "queue: caller moved head" "the script called jkb: $(cat "$r/.jkb-calls")" \
        || ok "...and calls no jkb"
    grep -q '^merge-queue: tips ' "$r.out" \
        && fail "queue: caller moved head" "a stall printed a tips line" \
        || ok "...and prints no tips line"
}

case_caller_half() {
    local r tip; r="$(mkrepo callerhalf)"
    forbidden_jkb
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    check "MQ_APPROVED_HEAD alone is a usage error" "$r" 3 still 0 \
        JKB="$work/bin/jkb-forbidden" MQ_APPROVED_HEAD="$tip"
    check "MQ_RECORDS=caller alone is a usage error" "$r" 3 still 0 \
        JKB="$work/bin/jkb-forbidden" MQ_RECORDS=caller
    check "an abbreviated head is a usage error" "$r" 3 still 0 \
        JKB="$work/bin/jkb-forbidden" MQ_APPROVED_HEAD="${tip:0:12}" MQ_RECORDS=caller
    check "MQ_RECORDS other than caller is a usage error" "$r" 3 still 0 \
        JKB="$work/bin/jkb-forbidden" MQ_APPROVED_HEAD="$tip" MQ_RECORDS=yes
    [ -s "$r/.jkb-calls" ] \
        && fail "queue: caller half" "the script called jkb: $(cat "$r/.jkb-calls")" \
        || ok "...and none of them calls jkb"
}

case_red_gate() {   # THE HEADLINE: a red gate must not have moved the base
    local r; r="$(mkrepo red)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    check "a red cargo gate ejects and the base never moves" "$r" 2 still 0 TEST_RC=1
}

case_red_suite() {  # the half of the gate that could not fail before this file's rework
    local r; r="$(mkrepo suite)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    check "a red shell suite ejects and the base never moves" "$r" 2 still 0 SUITE_RC=1
}

# --- the eject line names the step that failed and quotes its failure ----------------------
# The coordinator and swarm-status.sh read the line before the outcome as the run's detail. It used
# to be `gate failed after Ns (see the logs in …)`, which named neither the step nor the failure, so a
# branch's defect and a load-sensitive timing check read the same. Each fixture is a short excerpt
# shaped like the real step's output.

# detail_is <label> <repo> <want>… — the detail of the last `queue` over <repo> is ONE eject line
# with no control character, and each <want> holds: `^text` starts it, `!text` is absent, and any
# other text is contained (all literal).
detail_is() {
    local label="$1${AWK_TAG:+ [$AWK_TAG]}" r="$2" d w bad=""; shift 2
    d="$(queue_detail "$r")"
    for w in "$@"; do
        case "$w" in
          ^*) [[ "$d" == "${w#^}"* ]] || bad="$bad [does not start \`${w#^}\`]" ;;
          !*) [[ "$d" != *"${w#!}"* ]] || bad="$bad [holds \`${w#!}\`]" ;;
          *)  [[ "$d" == *"$w"* ]] || bad="$bad [no \`$w\`]" ;;
        esac
    done
    LC_ALL=C grep -q '[[:cntrl:]]' <<<"$d" && bad="$bad [a control character]"
    [ "$(grep -c '^eject: ' "$r.out")" = 1 ] || bad="$bad [not exactly one eject line: $(grep '^eject: ' "$r.out" | tr '\n' '|')]"
    [ -z "$bad" ] && ok "$label" || fail "queue: eject detail: $label" "$bad — the detail: $d"
}

mkrepo_eject() {
    local r; r="$(mkrepo "$1")"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    mkdir -p "$work/fx"
    printf '%s\n' "$r"
}

eject_build() {
    local r fx="$work/fx/build.log"; r="$(mkrepo_eject ej-build)"
    cat >"$fx" <<'LOG'
   Compiling jkb-core v0.1.0 (/w/crates/jkb-core)
error[E0425]: cannot find value `widget` in this scope
  --> crates/jkb-core/src/file.rs:12:5
   |
12 |     widget
   |     ^^^^^^ not found in this scope
error[E0308]: mismatched types
 --> crates/jkb-core/src/other.rs:3:9
error: could not compile `jkb-core` (lib) due to 2 previous errors
LOG
    check "a red build ejects" "$r" 2 still 0 BUILD_RC=101 BUILD_OUT="$fx"
    detail_is "a red build's eject names the step, its first error and where" "$r" \
        "^eject: the full gate failed at build after " 'error[E0425]: cannot find value `widget` in this scope' \
        "at crates/jkb-core/src/file.rs:12:5" "(+1 more)" "/build.log)" "!a timing check"
    # The step's name lands inside swarm-status.sh's 60-character column.
    [[ "$(queue_detail "$r" | cut -c1-60)" == *"failed at build"* ]] \
        && ok "the step is named inside the first 60 characters" \
        || fail "queue: eject detail" "the first 60 characters do not name the step: $(queue_detail "$r" | cut -c1-60)"
    printf 'something odd happened\nthe last words\n\n' >"$fx"
    check "a red build with no error line ejects" "$r" 2 still 0 BUILD_RC=1 BUILD_OUT="$fx"
    detail_is "an unrecognised log quotes its last non-empty line" "$r" \
        "^eject: the full gate failed at build after " "s: no failure line recognised; its last line: the last words (see "
}

eject_test() {
    local r fx="$work/fx/test.log"; r="$(mkrepo_eject ej-test)"
    cat >"$fx" <<'LOG'
     Running unittests src/lib.rs (target/debug/deps/jkb_core-1)
test store::a_failed_write_is_rolled_back ... ok
test store::second_writer_waits ... FAILED
test src/lib.rs - Db::open (line 40) ... FAILED

failures:

---- store::second_writer_waits stdout ----

thread 'store::second_writer_waits' (4242) panicked at crates/jkb-core/src/store.rs:88:9:
assertion `left == right` failed: the writer did not wait
  left: 1
 right: 2

test result: FAILED. 1 passed; 2 failed; 0 ignored
error: test failed, to rerun pass `-p jkb-core --lib`
LOG
    check "a red test step ejects" "$r" 2 still 0 TEST_RC=101 TEST_OUT="$fx"
    detail_is "a red test's eject names its first failed test and the panic" "$r" \
        "^eject: the full gate failed at test after " \
        "store::second_writer_waits FAILED: assertion \`left == right\` failed: the writer did not wait at crates/jkb-core/src/store.rs:88:9" \
        "(+1 more)" "/test.log)" "!a_failed_write"
    printf '   Compiling jkb-core v0.1.0\nerror[E0599]: no method named `frob` found\n  --> crates/jkb-core/tests/t.rs:7:3\nerror: could not compile `jkb-core` (test "t") due to 1 previous error\n' >"$fx"
    check "a test target that does not compile ejects" "$r" 2 still 0 TEST_RC=101 TEST_OUT="$fx"
    detail_is "a test.log with no FAILED line falls back to the compile error" "$r" \
        "^eject: the full gate failed at test after " 'error[E0599]: no method named `frob` found at crates/jkb-core/tests/t.rs:7:3' "!(+"
}

eject_shell() {
    local r fx="$work/fx/shell.log" big; r="$(mkrepo_eject ej-shell)"
    printf '  ok   one passes\n  FAIL the rename keeps the bytes\n     wanted abc, got abd\n  ok   another passes\n' >"$fx"
    check "a red shell suite ejects" "$r" 2 still 0 SUITE_RC=1 SUITE_ONLY=s3 SUITE_OUT="$fx"
    detail_is "a red suite's eject names the suite and its FAIL" "$r" \
        "^eject: the full gate failed at shell after " "s3.test.sh: the rename keeps the bytes — wanted abc, got abd (see " \
        "/shell.log)" "!a timing check" "!(+"

    # The hook self-test's wall-clock row, coloured as it prints it: a timing check, and said so.
    printf '  ok   one passes\n  \033[31mFAIL\033[0m timing: ...took 12000ms against a 1s deadline and a 20s judge\n  ok   another passes\n' >"$fx"
    check "a suite failing only its timing row ejects" "$r" 2 still 0 SUITE_RC=1 SUITE_ONLY=s3 SUITE_OUT="$fx"
    detail_is "a timing-only failure is named a timing check, with its colour stripped" "$r" \
        "^eject: the full gate failed at shell after " "s, a timing check: s3.test.sh: timing: ...took 12000ms against" "![31m"

    # A real defect beside a flaky timing row is the defect, never a timing check.
    printf '  \033[31mFAIL\033[0m timing: ...took 12000ms\n  FAIL the real defect\n     it broke\n' >"$fx"
    check "a suite failing a timing row and a real one ejects" "$r" 2 still 0 SUITE_RC=1 SUITE_ONLY=s3 SUITE_OUT="$fx"
    detail_is "a real failure beside a timing row is quoted, with no timing marker" "$r" \
        "s3.test.sh: the real defect — it broke (+1 more)" "!a timing check"

    # container-hooks.test.sh case37/38 fold the self-test's FAIL rows into ONE harness detail
    # (`grep -A1 FAIL | head -6 | tr '\n' ' '`): a real row aggregated beside the timing row is a real
    # failure, so the detail holding `timing:` does not make it a timing check.
    printf '  FAIL the hook'"'"'s self-test passes with DT_SELFTEST_AS_INSTALLED set\n     rc=1: 2 FAIL lines:   \033[31mFAIL\033[0m round 9: a real deny row is allowed          got allow, wanted deny --   \033[31mFAIL\033[0m timing: ...took 12000ms against a 1s deadline \n' >"$fx"
    check "a suite whose aggregated detail holds a real row and a timing row ejects" "$r" 2 still 0 SUITE_RC=1 SUITE_ONLY=s3 SUITE_OUT="$fx"
    detail_is "an aggregated detail with a real row beside a timing row is no timing check" "$r" \
        "^eject: the full gate failed at shell after " "s: s3.test.sh: the hook's self-test passes" "round 9: a real deny row" "!a timing check"
    # ...and one whose every inner row is the timing row is one.
    printf '  FAIL the hook'"'"'s self-test passes with DT_SELFTEST_AS_INSTALLED set\n     rc=1: 1 FAIL lines:   \033[31mFAIL\033[0m timing: ...took 12000ms against a 1s deadline \n' >"$fx"
    check "a suite whose aggregated detail holds only a timing row ejects" "$r" 2 still 0 SUITE_RC=1 SUITE_ONLY=s3 SUITE_OUT="$fx"
    detail_is "an aggregated detail whose every inner row is a timing row is a timing check" "$r" \
        "^eject: the full gate failed at shell after " "s, a timing check: s3.test.sh: the hook's self-test passes"
    # A detail merely mentioning `timing:` mid-text is no timing check.
    printf '  FAIL the cache keeps its entries\n     wanted 3, got 2 (timing: not involved)\n' >"$fx"
    check "a suite whose detail mentions timing: ejects" "$r" 2 still 0 SUITE_RC=1 SUITE_ONLY=s3 SUITE_OUT="$fx"
    detail_is "a detail holding timing: mid-text is no timing check" "$r" \
        "s3.test.sh: the cache keeps its entries — wanted 3, got 2" "!a timing check"

    # A suite that fails without a FAIL line: the gate's own line.
    printf 'set -u tripped somewhere\n' >"$fx"
    check "a suite failing with no FAIL line ejects" "$r" 2 still 0 SUITE_RC=1 SUITE_ONLY=s3 SUITE_OUT="$fx"
    detail_is "a suite with no FAIL line quotes the gate's own line" "$r" \
        "^eject: the full gate failed at shell after " "gate: shell suite ./scripts/tests/s3.test.sh failed (exit 1) (see "

    # A 1000-byte FAIL detail is clipped, and the line stays one line.
    big="$(printf 'x%.0s' $(seq 1000))"
    printf '  FAIL a long one\n     %s\n' "$big" >"$fx"
    check "a suite with a huge FAIL detail ejects" "$r" 2 still 0 SUITE_RC=1 SUITE_ONLY=s3 SUITE_OUT="$fx"
    detail_is "a 1000-byte FAIL detail is clipped with an ellipsis" "$r" "xxx… (see " "s3.test.sh: a long one — "
    [ "$(queue_detail "$r" | LC_ALL=C wc -c)" -lt 600 ] \
        && ok "...to well under the 1000 bytes it was" \
        || fail "queue: eject clip" "the detail is $(queue_detail "$r" | LC_ALL=C wc -c) bytes"
    # Passing suites' FAIL lines (one asserting a failure in its own output) are not quoted.
    printf '  FAIL the real one\n     here\n' >"$fx"
    printf '  ok   a check of a failure\n  FAIL quoted from a passing suite\n     not a failure\n' >"$work/fx/pass.log"
    check "only the failed suite's section is read" "$r" 2 still 0 SUITE_RC=1 SUITE_ONLY=s3 SUITE_OUT="$fx" \
        PASS_OUT="$work/fx/pass.log"
    detail_is "a FAIL line in a passing suite's output is neither quoted nor counted" "$r" \
        "s3.test.sh: the real one — here" "!(+" "!passing suite"
}

eject_ui() {
    local r fx="$work/fx/ui.log"; r="$(mkrepo_eject ej-ui)"
    cat >"$fx" <<'LOG'
app test: TAP version 13
app test: # Subtest: sessions tab
app test:     not ok 1 - shows the dot
app test:       ---
app test:       error: 'expected true'
app test:       ...
app test: not ok 3 - sessions tab
app test: ok 4 - the explorer
LOG
    check "a red ui half ejects" "$r" 2 still 0 UI_RC=1 UI_OUT="$fx"
    detail_is "a red ui half's eject quotes the top-level not ok with its package" "$r" \
        "^eject: the full gate failed at ui after " "s: app: not ok 3 - sessions tab (see " "/ui.log)" "!(+"
    printf 'app build: src/x.ts(3,5): error TS2322: Type number is not assignable\napp build: done\n' >"$fx"
    check "a ui half that does not typecheck ejects" "$r" 2 still 0 UI_RC=1 UI_OUT="$fx"
    detail_is "with no not ok line the first TypeScript error is quoted" "$r" \
        "^eject: the full gate failed at ui after " "src/x.ts(3,5): error TS2322: Type number is not assignable"
}

# THE FAST GATE IS ONE STEP, check.sh --fast, so its eject names the check.sh step that failed (from
# the summary's FAIL rows) and reads that step's `==> <step>` section with the matcher of its kind.
eject_fast() {
    local r fx="$work/fx/check-fast.log"; r="$(mkrepo_eject ej-fast)"
    { printf '==> clippy, default features (warnings are errors)\n    Checking jkb-core v0.1.0\n'
      printf '==> shell tests (scripts/tests)\n   2 suite(s) selected\n'
      printf -- '--- /w/scripts/tests/hooks.test.sh\n  \033[31mFAIL\033[0m timing: ...took 12000ms against a 1s deadline\n'
      printf -- '--- /w/scripts/tests/other.test.sh\n  ok   fine\n'
      printf '   shell test file(s) failed: /w/scripts/tests/hooks.test.sh (exit 1)\n'
      printf '==> tests (unit and integration, affected crates)\ntest store::a_failed_write_is_fine ... ok\ntest store::waits ... FAILED\n'
      printf "thread 'store::waits' panicked at crates/jkb-core/src/store.rs:88:9:\nthe writer did not wait\n"
      printf '\n==> summary\n'
      printf 'PASS  clippy, default features (warnings are errors)    62s\n'
      printf 'FAIL  shell tests (scripts/tests)                     61s  (exit 1)\n'
      printf 'FAIL  tests (unit and integration, affected crates)   322s  (exit 1)\n'
      printf '2 of 3 steps failed: shell tests (scripts/tests), tests (unit and integration, affected crates)\n'
    } >"$fx"
    QUEUE_GATE=fast check "a red fast tier ejects" "$r" 2 still 0 CHECK_RC=1 CHECK_OUT="$fx"
    detail_is "a fast eject names the failed check.sh step that is not a timing check, and its failure" "$r" \
        "^eject: the fast gate failed at tests (unit and integration, affected crates) after " \
        "s: store::waits FAILED: the writer did not wait at crates/jkb-core/src/store.rs:88:9 (+1 more) (see " \
        "/check-fast.log)" "!a timing check"
    # Only the timing row failing: the shell step, said to be a timing check.
    { printf '==> shell tests (scripts/tests)\n'
      printf -- '--- /w/scripts/tests/hooks.test.sh\n  \033[31mFAIL\033[0m timing: ...took 12000ms against a 1s deadline\n'
      printf '   shell test file(s) failed: /w/scripts/tests/hooks.test.sh (exit 1)\n'
      printf '==> summary\nFAIL  shell tests (scripts/tests)                     61s  (exit 1)\n'
    } >"$fx"
    QUEUE_GATE=fast check "a fast tier failing only a timing row ejects" "$r" 2 still 0 CHECK_RC=1 CHECK_OUT="$fx"
    detail_is "a fast eject on a timing row alone says so" "$r" \
        "^eject: the fast gate failed at shell tests (scripts/tests) after " \
        "s, a timing check: hooks.test.sh: timing: ...took 12000ms against a 1s deadline (see " "![31m" "!(+"
    # A step with no kind (container config runs the hook self-test) quotes its harness FAIL row,
    # and the timing rule applies to it: the self-test's timing row alone is a timing check...
    { printf '==> container config\n  \033[32mok\033[0m   a deny row\n'
      printf '  \033[31mFAIL\033[0m timing: ...took 12000ms against a 1s deadline and a 20s judge\n'
      printf '\033[31mdeny-transcripts self-test: 1 failed\033[0m\n'
      printf '==> summary\nFAIL  container config                               40s  (exit 1)\n'
    } >"$fx"
    QUEUE_GATE=fast check "a fast tier failing the container config's timing row ejects" "$r" 2 still 0 CHECK_RC=1 CHECK_OUT="$fx"
    detail_is "a kind-less step's timing row is quoted and called a timing check" "$r" \
        "^eject: the fast gate failed at container config after " \
        "s, a timing check: timing: ...took 12000ms against a 1s deadline and a 20s judge (see " "![31m" "!(+" "!last line"
    # ...and a real row beside it is the defect, with its detail.
    { printf '==> container config\n  \033[31mFAIL\033[0m timing: ...took 12000ms against a 1s deadline\n'
      printf '  \033[31mFAIL\033[0m round 9: a real deny row is allowed\n         got allow, wanted deny\n'
      printf '\033[31mdeny-transcripts self-test: 2 failed\033[0m\n'
      printf '==> summary\nFAIL  container config                               40s  (exit 1)\n'
    } >"$fx"
    QUEUE_GATE=fast check "a fast tier failing a container config row beside its timing row ejects" "$r" 2 still 0 CHECK_RC=1 CHECK_OUT="$fx"
    detail_is "a kind-less step's real row beside a timing row is quoted, no timing marker" "$r" \
        "^eject: the fast gate failed at container config after " \
        "s: round 9: a real deny row is allowed — got allow, wanted deny (+1 more) (see " "!a timing check"
    # A step whose failure no matcher knows quotes its section's last line.
    printf '==> rustfmt (check)\nDiff in /w/crates/a/src/lib.rs:3:\n==> summary\nFAIL  rustfmt (check)                                2s  (exit 1)\n' >"$fx"
    QUEUE_GATE=fast check "a fast tier failing rustfmt ejects" "$r" 2 still 0 CHECK_RC=1 CHECK_OUT="$fx"
    detail_is "an unrecognised check.sh step quotes its section's last line" "$r" \
        "^eject: the fast gate failed at rustfmt (check) after " \
        "s: no failure line recognised; its last line: Diff in /w/crates/a/src/lib.rs:3: (see "
    # No summary at all (check.sh died early): the log's last line.
    printf 'check.sh: something broke early\n' >"$fx"
    QUEUE_GATE=fast check "a fast tier with no summary ejects" "$r" 2 still 0 CHECK_RC=2 CHECK_OUT="$fx"
    detail_is "a fast log with no summary quotes its last line" "$r" \
        "^eject: the fast gate failed at fast after " "its last line: check.sh: something broke early (see "
}

# THE EJECT PARSER UNDER EVERY AWK THIS MACHINE HAS. The parser kept its timing flags in an array
# named `RT`: mawk, the dev container's awk, accepts that, and gawk, the GitHub runner's, does not (its
# `RT` is the built-in record terminator), so every eject that had found a failure read "(the log is
# empty)" on CI while this suite passed here. Each awk found is put first on the queue's PATH and the
# eject cases run under it; one reached under two names (`nawk` is mawk in the dev container) runs once.
case_eject_under_each_awk() {
    local name path real seen=" " ran="" c
    for name in gawk mawk nawk original-awk busybox awk; do
        path="$(command -v "$name" 2>/dev/null)" || continue
        real="$(readlink -f "$path" 2>/dev/null || printf '%s' "$path")"
        case "$seen" in *" $real "*) continue ;; esac
        seen="$seen$real "
        mkdir -p "$work/awk/$name"
        if [ "$name" = busybox ]; then
            printf '#!/bin/sh\nexec "%s" awk "$@"\n' "$path" >"$work/awk/$name/awk"
        else
            printf '#!/bin/sh\nexec "%s" "$@"\n' "$path" >"$work/awk/$name/awk"
        fi
        chmod +x "$work/awk/$name/awk"
        for c in eject_build eject_test eject_shell eject_ui eject_fast; do
            AWK_DIR="$work/awk/$name" AWK_TAG="$name" "$c"
        done
        ran="$ran $name"
    done
    [ -n "$ran" ] && ok "the eject cases ran under:$ran" \
        || fail "queue: eject under each awk" "no awk found on PATH"
    command -v gawk >/dev/null 2>&1 \
        || skip "gawk is not installed here, so the eject cases did not run under CI's awk"
}

# AN AWK THAT FAILS IS NAMED, never read as an empty log: the failure that hid the `RT` defect was
# an eject line saying the log was empty when the parser had died.
case_eject_parser_fails_loudly() {
    local r fx="$work/fx/build.log"; r="$(mkrepo_eject ej-awkfail)"
    printf 'error[E0425]: cannot find value `widget` in this scope\n  --> crates/a/src/lib.rs:1:1\n' >"$fx"
    mkdir -p "$work/awk/broken" "$work/awk/silent"
    printf '#!/bin/sh\necho "awk: syntax error at source line 3" >&2\nexit 2\n' >"$work/awk/broken/awk"
    printf '#!/bin/sh\nexit 1\n' >"$work/awk/silent/awk"
    chmod +x "$work/awk/broken/awk" "$work/awk/silent/awk"
    AWK_DIR="$work/awk/broken" check "a red build whose eject parser fails ejects" "$r" 2 still 0 BUILD_RC=101 BUILD_OUT="$fx"
    detail_is "a failing parser is named with its exit and first error line" "$r" \
        "^eject: the full gate failed at build after " \
        "s: the eject parser failed (awk exit 2: awk: syntax error at source line 3) (see " \
        "/build.log and " "/eject-parser.log)" "!no failure line recognised" "!the log is empty"
    AWK_DIR="$work/awk/silent" check "a red build whose eject parser fails silently ejects" "$r" 2 still 0 BUILD_RC=101 BUILD_OUT="$fx"
    detail_is "a parser failing with no message is still named" "$r" \
        "s: the eject parser failed (awk exit 1: it printed nothing) (see " "!the log is empty"
    AWK_DIR="" check "the same build under the real awk ejects" "$r" 2 still 0 BUILD_RC=101 BUILD_OUT="$fx"
    detail_is "...and, with a working awk, quotes the error" "$r" \
        'error[E0425]: cannot find value `widget` in this scope at crates/a/src/lib.rs:1:1' "!eject parser"
}

# A HUNG TEST EJECTS INSTEAD OF HOLDING THE QUEUE. One test joining a thread that never ended kept
# the gate's test step, and with it the queue lock, for half an hour. The queue hands cargo a target
# runner that watches each test binary: a test libtest reports as running over a minute, then
# MQ_TEST_QUIET seconds of silence, is a hang; MQ_TEST_TIMEOUT bounds the whole binary. The stubbed
# test.sh does what cargo does with a runner: starts each test binary through it, and fails at the
# first binary that fails. The fake binaries print what libtest prints; a hanging one leaves a child,
# which must be stopped with it.
mkrepo_tests() {
    local r; r="$(mkrepo "$1")"
    mkdir -p "$r/fake-tests"
    cat >"$r/scripts/test.sh" <<'CARGO'
#!/usr/bin/env bash
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) v=CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER ;;
  Linux-aarch64) v=CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER ;;
  Darwin-x86_64) v=CARGO_TARGET_X86_64_APPLE_DARWIN_RUNNER ;;
  *) v=CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER ;;
esac
for bin in "$PWD"/fake-tests/*; do
  echo "     Running unittests src/main.rs ($bin)"
  ${!v:-} "$bin" --test-threads=4 || { echo "error: test failed"; exit 101; }
done
CARGO
    cat >"$r/fake-tests/a-quick" <<'BIN'
#!/bin/sh
printf '%s\n' "$*" >"${ARGS_SEEN:-/dev/null}"
env | grep -E '^CARGO_TARGET_[A-Z0-9_]+_RUNNER=' >"${RUNNER_SEEN:-/dev/null}"
echo "test quick::one ... ok"
BIN
    # MODE=hang: a test named as over a minute, then silence. MODE=slow: the same line, then output
    # every second for longer than the quiet window, then done. MODE=silent: silence, never named.
    cat >"$r/fake-tests/b-slow" <<'BIN'
#!/bin/sh
case "${MODE:-}" in
  hang|silent)
    [ "$MODE" = hang ] && echo "test slow::finishes has been running for over 60 seconds" \
      && echo "test slow::finishes ... ok" \
      && echo "test slow::hangs has been running for over 60 seconds"
    sleep 300 &
    echo $! >"$CHILD"
    wait ;;
  slow)
    echo "test slow::steady has been running for over 60 seconds"
    for i in 1 2 3 4 5 6; do echo "step $i"; sleep 1; done
    echo "test slow::steady ... ok" ;;
esac
BIN
    chmod +x "$r/scripts/test.sh" "$r/fake-tests/a-quick" "$r/fake-tests/b-slow"
    git -C "$r" add -A; git -C "$r" commit -qm "fake test binaries"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    printf '%s\n' "$r"
}

# no_child <label> — the fake binary's child, whose pid it wrote to $work/child.pid, is gone.
no_child() {
    local pid; pid="$(cat "$work/child.pid" 2>/dev/null)"
    if [ -z "$pid" ]; then
        fail "queue: $1" "the fake binary never started its child"
    elif kill -0 "$pid" 2>/dev/null; then
        kill "$pid" 2>/dev/null
        fail "queue: $1" "the stopped binary's child $pid outlived it"
    else
        ok "$1: the stopped binary's child went with it"
    fi
    rm -f "$work/child.pid"
}

case_hung_test() {
    local r t0 took detail
    r="$(mkrepo_tests hung)"
    t0=$SECONDS
    check "a hung test ejects and the base never moves" "$r" 2 still 0 \
        MODE=hang CHILD="$work/child.pid" MQ_TEST_QUIET=2 MQ_TEST_TIMEOUT=600
    took=$(( SECONDS - t0 ))
    [ "$took" -lt 60 ] || fail "queue: hung test" "the queue took ${took}s with 2s of quiet allowed"
    detail="$(queue_detail "$r")"
    case "$detail" in
      "eject: test hung: $r/fake-tests/b-slow slow::hangs ("*) ok "the eject says hung, naming the binary and the test" ;;
      *) fail "queue: hung test detail" "wanted \`eject: test hung: <binary> slow::hangs\`: $detail" ;;
    esac
    grep -q "the test binary's processes when it was stopped" "$work/cache/jkb/merge-queue/"*/test.log \
        && grep -q "sleep 300" "$work/cache/jkb/merge-queue/"*/test.log \
        && ok "the hung binary's process tree is in the log" \
        || fail "queue: hung test tree" "the log has no process listing naming the stuck child"
    no_child "a hung test"

    # Slow but printing is working: past the quiet window in all, never silent for it, it lands.
    r="$(mkrepo_tests slow)"
    check "a slow test that keeps printing lands" "$r" 0 moved 1 \
        MODE=slow MQ_TEST_QUIET=3 MQ_TEST_TIMEOUT=600 ARGS_SEEN="$work/args.seen"
    [ "$(cat "$work/args.seen" 2>/dev/null)" = "--test-threads=4" ] \
        || fail "queue: runner arguments" "the binary was handed '$(cat "$work/args.seen" 2>/dev/null)'"

    # The runner is the test binary's alone: a test spawning a built binary through assert_cmd's
    # cargo_bin reads CARGO_TARGET_<triple>_RUNNER and would wrap that binary in the runner too. So
    # the binary starts with none set, whatever triple the caller named (one the queue does not set
    # included).
    rm -f "$work/runner.seen"
    r="$(mkrepo_tests runnerenv)"
    check "a test binary started through the runner lands" "$r" 0 moved 1 \
        MQ_TEST_QUIET=600 MQ_TEST_TIMEOUT=600 RUNNER_SEEN="$work/runner.seen" \
        CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_GNU_RUNNER=/bin/false
    if [ ! -f "$work/runner.seen" ]; then
        fail "queue: runner env" "the fake binary never ran"
    elif [ -s "$work/runner.seen" ]; then
        fail "queue: runner env" "the test binary inherited: $(tr '\n' ' ' <"$work/runner.seen")"
    else
        ok "the test binary starts with no CARGO_TARGET_*_RUNNER set"
    fi

    # A silent binary libtest never named is stopped by the backstop.
    r="$(mkrepo_tests silent)"
    t0=$SECONDS
    check "a binary past the backstop ejects" "$r" 2 still 0 \
        MODE=silent CHILD="$work/child.pid" MQ_TEST_QUIET=600 MQ_TEST_TIMEOUT=2
    took=$(( SECONDS - t0 ))
    [ "$took" -lt 60 ] || fail "queue: backstop" "the queue took ${took}s with a 2s backstop"
    detail="$(queue_detail "$r")"
    case "$detail" in
      "eject: test timed out: $r/fake-tests/b-slow ran past 2s"*) ok "the eject says timed out, naming the binary" ;;
      *) fail "queue: backstop detail" "wanted \`eject: test timed out: <binary> ran past 2s\`: $detail" ;;
    esac
    no_child "the backstop"

    # A limit that is not a number of seconds is refused before anything moves.
    r="$(mkrepo_tests badlimit)"
    check "a malformed MQ_TEST_QUIET is refused" "$r" 3 still 0 MQ_TEST_QUIET=5m
    check "a malformed MQ_TEST_TIMEOUT is refused" "$r" 3 still 0 MQ_TEST_TIMEOUT=0
}

case_nothing_ahead() {
    local r; r="$(mkrepo ahead)"
    git -C "$r" branch feat
    check "a branch with no commits ahead of the base stalls for a person" "$r" 5 still 0
}

case_empty_work() { # commits, but a net diff of nothing: the phantom landing
    local r; r="$(mkrepo empty)"
    git -C "$r" checkout -qb feat
    git -C "$r" commit -q --allow-empty -m nothing
    echo g >"$r/g"; git -C "$r" add g; git -C "$r" commit -qm add
    git -C "$r" revert --no-edit HEAD >/dev/null
    git -C "$r" checkout -q trunk
    check "a diverged branch whose net diff is empty is handed back, not landed" "$r" 1 still 0
}

case_conflict() {
    local r; r="$(mkrepo conflict)"
    git -C "$r" checkout -qb feat; echo THEIRS >"$r/f"; git -C "$r" commit -qam theirs
    git -C "$r" checkout -q trunk; echo OURS >"$r/f"; git -C "$r" commit -qam ours
    check "a rebase conflict is handed back and the base never moves" "$r" 1 still 0
    # ...NAMING THE COMMIT AND THE PATH, and leaving nothing behind: the graft is built in the object
    # database, so there is no half-done rebase to abort and no switch back that could fail.
    local d bad=""; d="$(queue_detail "$r")"
    local log=""
    if [[ "$d" =~ ^eject:\ rebase\ conflict\ onto\ trunk\ —\ [0-9a-f]+\ theirs:\ f\ \(see\ (.+/jkb/merge-queue/[0-9a-f]{64}/graft\.log)\)$ ]]; then
        log="${BASH_REMATCH[1]}"
    else
        bad="$bad the detail does not name the commit, the path and the repository's own log: $d;"
    fi
    # ...and the log it names is this repository's, under the cache directory, holding merge-tree's
    # report: the fixed /tmp name it replaced was shared by every queue run of every repository.
    [ -z "$log" ] || { [ "${log#"$XDG_CACHE_HOME/"}" != "$log" ] && grep -q '^conflict replaying' "$log"; } \
        || bad="$bad the log it names ($log) is not under the cache directory or holds no conflict report;"
    [ "$(git -C "$r" symbolic-ref -q --short HEAD)" = trunk ] || bad="$bad the worktree is not on trunk;"
    [ -z "$(git -C "$r" status --porcelain --untracked-files=no)" ] || bad="$bad the worktree is not clean;"
    [ ! -e "$(git -C "$r" rev-parse --absolute-git-dir)/rebase-merge" ] || bad="$bad a rebase-merge directory was left;"
    [ -z "$bad" ] && ok "a conflict names the commit and the path, and leaves the worktree on trunk, clean" \
        || fail "queue: conflict detail" "$bad"
}

# THE REGRESSION: a pick that refuses a CLEAN tree. On the container's virtiofs repo mount, rebase's
# pick said "Your local changes ... would be overwritten" for exactly the files the commit changed
# (exec-99, exec-101). The shim makes every porcelain replay refuse that way, so a branch lands only
# if the queue never asks rebase, cherry-pick or am to touch the worktree.
case_phantom() {
    local r shim; r="$(mkrepo phantom)"; shim="$work/phantom-bin"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    mkdir -p "$shim"
    cat >"$shim/git" <<SHIM
#!/bin/sh
case "\$1" in rebase | cherry-pick | am)
    echo "error: Your local changes to the following files would be overwritten by merge:" >&2
    printf '\tf\n' >&2
    exit 1 ;;
esac
exec "$(command -v git)" "\$@"
SHIM
    chmod +x "$shim/git"
    check "a clean branch lands when every porcelain replay refuses a clean tree" "$r" 0 moved 1 \
        PATH="$shim:$work/bin:$PATH"
}

# PARITY WITH GIT'S OWN REBASE, on the inputs where a hand-written graft could differ: a normal edit,
# a commit that STARTED empty (rebase keeps it), one that BECOMES empty against the base (dropped),
# one whose patch the base already carries and that would conflict if replayed (skipped by
# --cherry-pick), an evil merge of a side branch (flattened, its own change lost, as rebase loses
# it), and a message whose bytes `git commit` would
# have cleaned up. The base moves on meanwhile. What `git rebase` makes of the same commits, in a
# scratch worktree, is the expectation, commit by commit.
case_parity() {
    local r rb pre want got i n bad=""; r="$(mkrepo parity)"
    printf 'one\n' >"$r/g"; git -C "$r" add g; git -C "$r" commit -qm "g"
    git -C "$r" checkout -qb feat
    # An author date before 1973, which commit-tree refuses as a bare epoch (review round 1).
    echo a >>"$r/f"; GIT_AUTHOR_DATE="@86400 +0000" git -C "$r" commit -qam "edit one"
    git -C "$r" commit -q --allow-empty -m "started empty"
    echo same >"$r/dup"; git -C "$r" add dup; git -C "$r" commit -qm "dup, which the base gets too"
    printf 'one\nX\n' >"$r/g"; git -C "$r" commit -qam "X, a patch the base carries"
    git -C "$r" checkout -qb side
    echo s >"$r/s"; git -C "$r" add s; git -C "$r" commit -qm "side work"
    # An EVIL merge: it adds a line no parent has. Rebase without --rebase-merges drops the merge
    # and that line with it, and so must the queue -- this is what makes --no-merges observable.
    git -C "$r" checkout -q feat; git -C "$r" merge -q --no-ff --no-commit side >/dev/null 2>&1
    echo evil >>"$r/s"; git -C "$r" add s; git -C "$r" commit -qm "merge side"
    echo b >>"$r/f"; git -C "$r" add f
    printf 'edit two  \n\n\nbody\t\n\n' | git -C "$r" commit -q --cleanup=verbatim -F -
    git -C "$r" checkout -q trunk; git -C "$r" branch -qD side
    echo u >"$r/u"; git -C "$r" add u; git -C "$r" commit -qm "unrelated"
    echo same >"$r/dup"; echo o >"$r/other"; git -C "$r" add dup other; git -C "$r" commit -qm "dup and other"
    printf 'one\nX\n' >"$r/g"; git -C "$r" commit -qam "X on the base"
    printf 'one\nY\n' >"$r/g"; git -C "$r" commit -qam "X becomes Y"
    pre="$(git -C "$r" rev-parse refs/heads/trunk)"
    rb="$work/parity-rebase"
    git -C "$r" worktree add -q --detach "$rb" refs/heads/feat
    if ! git -C "$rb" rebase -q refs/heads/trunk >/dev/null 2>&1; then
        fail "queue: parity" "git's own rebase of the parity branch failed, so there is nothing to compare against"
        return
    fi
    want="$(git -C "$rb" rev-parse HEAD)"
    git -C "$r" worktree remove --force "$rb"
    check "a branch of edits, empty commits, a cherry-pick and a merge lands" "$r" 0 moved 1
    # tree, author and raw message of each commit, oldest first
    describe() {
        local c
        for c in $(git -C "$r" rev-list --reverse "$pre..$1"); do
            printf '%s|%s|' "$(git -C "$r" rev-parse "$c^{tree}")" \
                "$(git -C "$r" cat-file commit "$c" | sed -n '1,/^$/s/^author //p')"
            git -C "$r" cat-file commit "$c" | sed '1,/^$/d' | od -An -c | tr -s ' \n' ' '
            echo
        done
    }
    want="$(describe "$want")"; got="$(describe refs/heads/trunk)"
    n="$(grep -c . <<<"$want")"
    [ "$n" -eq 4 ] || bad="$bad git's rebase made $n commits, where this case expects 4 (edit one, started empty, side work, edit two);"
    [ "$want" = "$got" ] || bad="$bad the queue's commits differ from git's rebase:
       rebase: $(tr '\n' '~' <<<"$want")
       queue:  $(tr '\n' '~' <<<"$got");"
    [ -z "$bad" ] && ok "the queue's graft is git's rebase, commit for commit: tree, author and message bytes" \
        || fail "queue: parity" "$bad"
}

# ...AND A BRANCH ALREADY ON THE BASE TIP LANDS AS ITS OWN COMMITS. Rebase fast-forwards a pick
# whose parent is the current tip, so the commits keep their ids, committer and signature, and the
# branch is an ancestor of the base afterwards. A graft that rewrote them would land copies.
case_parity_ff() {
    local r tip; r="$(mkrepo parity-ff)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam one
    git -C "$r" commit -q --allow-empty -m "started empty"
    echo y >>"$r/f"; git -C "$r" commit -qam two
    git -C "$r" checkout -q trunk
    git -C "$r" config user.name Queue; git -C "$r" config user.email queue@example.com
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    check "a branch cut from the base tip lands" "$r" 0 moved 1
    [ "$(git -C "$r" rev-parse refs/heads/trunk)" = "$tip" ] \
        && ok "a branch cut from the base tip lands as its own commits, as rebase leaves them" \
        || fail "queue: parity ff" "the base is at $(git -C "$r" rev-parse refs/heads/trunk), not the branch's own $tip: its commits were rewritten"
}

# A DIRTY QUEUE WORKTREE IS A STALL THAT NAMES THE FILE. `reset --hard` would discard the change
# silently; the rebase used to carry it into the gate, or eject it as the implementer's conflict.
case_dirty_tracked() {
    local r; r="$(mkrepo dirty)"
    git -C "$r" checkout -qb feat; echo w >"$r/work"; git -C "$r" add work; git -C "$r" commit -qm work
    git -C "$r" checkout -q trunk; echo dirty >>"$r/f"
    check "a tracked change in the queue's worktree stalls, and the base never moves" "$r" 3 still 0
    if [ "$(tail -1 "$r/f")" != dirty ]; then
        fail "queue: dirty tracked" "the tracked change in the queue's worktree was discarded"
    elif [[ "$(queue_detail "$r")" != "error: the queue's worktree has tracked changes (f);"* ]]; then
        fail "queue: dirty tracked detail" "the detail does not name the file: $(queue_detail "$r")"
    else
        ok "the tracked change is still there, and the stall names it"
    fi
}

# AN UNTRACKED FILE AT A PATH THE GRAFT ADDS. `reset --hard` would overwrite it, where checkout refused.
case_untracked_collision() {
    local r; r="$(mkrepo untracked)"
    git -C "$r" checkout -qb feat; echo branch >"$r/new.txt"; git -C "$r" add new.txt; git -C "$r" commit -qm new
    git -C "$r" checkout -q trunk; echo mine >"$r/new.txt"
    check "an untracked file the graft would overwrite stalls, and the base never moves" "$r" 3 still 0
    if [ "$(cat "$r/new.txt")" != mine ]; then
        fail "queue: untracked collision" "the untracked new.txt was overwritten: $(cat "$r/new.txt")"
    elif [[ "$(queue_detail "$r")" != "error: the queue's worktree has an untracked new.txt,"* ]]; then
        fail "queue: untracked collision detail" "the detail does not name the file: $(queue_detail "$r")"
    else
        ok "the untracked file is untouched, and the stall names it"
    fi
}

# ...INCLUDING A PATH THE BRANCH ADDS BY A RENAME. Porcelain diff reports a `git mv` as R, not A, so
# a filter on A never listed it and the untracked file was overwritten (review round 1).
case_untracked_rename_collision() {
    local r; r="$(mkrepo untracked-rename)"
    echo old >"$r/old"; git -C "$r" add old; git -C "$r" commit -qm old
    git -C "$r" checkout -qb feat; git -C "$r" mv old new; git -C "$r" commit -qm "rename old to new"
    git -C "$r" checkout -q trunk; echo mine >"$r/new"
    check "an untracked file at a path the branch renames into stalls, and the base never moves" "$r" 3 still 0
    [ "$(cat "$r/new")" = mine ] \
        && ok "the untracked file at the rename's target is untouched" \
        || fail "queue: untracked rename collision" "the untracked new was overwritten: $(cat "$r/new")"
}

# ...AND AN UNTRACKED FILE WHERE THE GRAFT PUTS A DIRECTORY. The branch adds `d/x`; reset would
# replace an untracked file `d` with the directory (review round 1). A TRACKED `d` that the branch
# replaces is reset's to replace, and must not stall.
case_untracked_prefix_collision() {
    local r; r="$(mkrepo untracked-prefix)"
    git -C "$r" checkout -qb feat; mkdir -p "$r/d/e"; echo x >"$r/d/e/x"; git -C "$r" add d
    git -C "$r" commit -qm "add d/e/x"
    git -C "$r" checkout -q trunk; mkdir -p "$r/d"; echo mine >"$r/d/e"
    check "an untracked file where the graft puts a directory stalls, and the base never moves" "$r" 3 still 0
    [ -f "$r/d/e" ] && [ "$(cat "$r/d/e")" = mine ] \
        && ok "the untracked file in the directory's place is untouched" \
        || fail "queue: untracked prefix collision" "the untracked d/e was replaced"
    r="$(mkrepo tracked-prefix)"
    echo was-a-file >"$r/d"; git -C "$r" add d; git -C "$r" commit -qm "d is a file"
    git -C "$r" checkout -qb feat; git -C "$r" rm -q d; mkdir "$r/d"; echo x >"$r/d/x"
    git -C "$r" add d; git -C "$r" commit -qm "d becomes a directory"
    git -C "$r" checkout -q trunk
    check "a tracked file the branch turns into a directory is not mistaken for a collision" "$r" 0 moved 1
    # ...and an untracked DIRECTORY at a path the graft adds as a file is a collision too.
    r="$(mkrepo untracked-dir)"
    git -C "$r" checkout -qb feat; echo x >"$r/n"; git -C "$r" add n; git -C "$r" commit -qm "add n"
    git -C "$r" checkout -q trunk; mkdir "$r/n"; echo mine >"$r/n/keep"
    check "an untracked directory at a path the graft adds as a file stalls" "$r" 3 still 0
    [ "$(cat "$r/n/keep" 2>/dev/null)" = mine ] \
        && ok "the untracked directory in the file's place is untouched" \
        || fail "queue: untracked dir collision" "the untracked n/keep was lost"
}

# THE AUTHOR IS KEPT, THE COMMITTER IS THE QUEUE: what rebase did, and what `git blame` relies on.
case_multi_author() {
    local r got; r="$(mkrepo author)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"
    GIT_AUTHOR_NAME="Other Person" GIT_AUTHOR_EMAIL=other@example.com \
        GIT_AUTHOR_DATE="981173106 +0130" git -C "$r" commit -qam "someone else's work"
    # The base moves on, so the commit is replayed rather than fast-forwarded (case_parity_ff).
    git -C "$r" checkout -q trunk; echo u >"$r/u"; git -C "$r" add u; git -C "$r" commit -qm unrelated
    git -C "$r" config user.name Queue; git -C "$r" config user.email queue@example.com
    check "a branch authored by someone else lands" "$r" 0 moved 1
    got="$(git -C "$r" log -1 --format='%an <%ae> %ad|%cn <%ce>' --date=raw refs/heads/trunk)"
    # The runner's own `user.*` (Queue) is set and is NOT the committer: the queue names itself.
    [ "$got" = "Other Person <other@example.com> 981173106 +0130|jkb merge-queue <merge-queue@jkb.invalid>" ] \
        && ok "the landed commit keeps its author and date, and the queue is its committer" \
        || fail "queue: multi author" "the landed commit reads: $got"
}

# A RUNNER WITH NO GIT IDENTITY STILL LANDS A REWRITE. The dev container has no `user.name` or
# `user.email`, and the graft's commit-tree took its committer from config: two reviewed landings
# stalled with exit 3, "Committer identity unknown", while fast-forwards (no commit written) passed.
# HOME is already an empty directory (isolate_git); the repo's own identity is removed, and
# `user.useConfigOnly` stops git guessing one from the hostname -- which it does on some machines and
# not the container's, so without it this case would pass or fail by where it runs.
case_no_git_identity() {
    local r got; r="$(mkrepo no-identity)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam "work"
    # The base moves on, so the commit is replayed rather than fast-forwarded (case_parity_ff).
    git -C "$r" checkout -q trunk; echo u >"$r/u"; git -C "$r" add u; git -C "$r" commit -qm unrelated
    git -C "$r" config --unset user.name; git -C "$r" config --unset user.email
    git -C "$r" config user.useConfigOnly true
    if git -C "$r" var GIT_COMMITTER_IDENT >/dev/null 2>&1; then
        fail "queue: no git identity" "git still finds a committer identity, so this case tests nothing: $(git -C "$r" var GIT_COMMITTER_IDENT)"
        return
    fi
    check "a branch that needs a rewrite lands with no git identity configured" "$r" 0 moved 1
    got="$(git -C "$r" log -1 --format='%s|%cn <%ce>' refs/heads/trunk)"
    [ "$got" = "work|jkb merge-queue <merge-queue@jkb.invalid>" ] \
        && ok "the rewritten commit is committed by the queue, not by the runner's config" \
        || fail "queue: no git identity" "the landed commit reads: $got"
}

# GIT'S REASON WHEN THE BASE CANNOT BE SWITCHED TO. This said only "cannot switch to base", and a
# container run request stalled with "dubious ownership" swallowed (exec-97). A second worktree
# holding the base is the refusal reachable without another uid.
case_base_unswitchable() {
    local r d; r="$(mkrepo unswitchable)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" worktree add -q "$work/holder" trunk
    check "a base held by another worktree stalls, and the base never moves" "$r" 3 still 0
    d="$(queue_detail "$r")"
    [[ "$d" =~ ^error:\ cannot\ switch\ to\ base\ trunk\ —\ git\ said:\ fatal:\  ]] && [[ "$d" == *"$work/holder"* ]] \
        && ok "the stall carries git's own reason, naming the worktree that holds the base" \
        || fail "queue: base unswitchable detail" "the detail does not carry git's reason: $d"
    git -C "$r" worktree remove --force "$work/holder"
}

case_already_landed() {   # real content, already in the base under somebody else's commit
    local r; r="$(mkrepo already)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam mine
    git -C "$r" checkout -q trunk; echo x >>"$r/f"; git -C "$r" commit -qam theirs
    check "content already in the base is reported without moving it" "$r" 0 still 1
}

# --- and the one that wedges the worktree ---------------------------------------------------
# A RED GATE THAT ALSO DIRTIES THE TREE. The gate runs for minutes in this worktree, so a tracked
# file left modified is ordinary — an interrupted build, an operator opening a file to read the
# logs the eject message points at. `git switch` then refuses rather than overwriting it, and that
# refusal used to be swallowed by `|| true`: HEAD stayed detached at the gated commit and the NEXT
# run died at startup with the setup-error code, which the swarm reads as the implementer's fault.
# Every branch behind it would then eject for a wedged worktree.
#
# It must be 4, not 2: 2 says "your gate failed, fix it", and this worktree needs a person before
# anything else can run at all.
case_wedged() {
    local r; r="$(mkrepo wedged)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    # A gate that fails AND leaves a tracked file modified, which is what blocks the switch back.
    printf '#!/bin/sh\necho dirtied >> f\nexit 1\n' >"$r/scripts/test.sh"
    chmod +x "$r/scripts/test.sh"
    git -C "$r" add scripts/test.sh; git -C "$r" commit -qm "a gate that dirties the tree"
    git -C "$r" checkout -q feat; git -C "$r" rebase -q trunk >/dev/null 2>&1
    git -C "$r" checkout -q trunk
    check "a red gate that also wedges the worktree stalls for a human" "$r" 4 still 0
}

# --- the branch whose work is already in the base ------------------------------------------
# THE ONE THE GRAPH CANNOT ANSWER. An earlier entry landed this branch's content and the
# implementer then did exactly what the eject path tells them to — rebased onto the base — so the
# branch is now an ancestor of it. Indistinguishable, from the graph alone, from an implementer
# who reported ready and never committed. It must not be closed (that would mark a group done for
# work that may never have been written) and must not be handed back (that sends someone to fix a
# branch whose work is already in), so it stalls with no landing record.
case_already_merged() {
    local r; r="$(mkrepo merged)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk; git -C "$r" merge -q --ff-only feat
    echo y >>"$r/f"; git -C "$r" commit -qam "the base moved on"
    check "a branch already merged into the base stalls rather than closing or ejecting" "$r" 5 still 0
}

# --- a tag named like either branch -------------------------------------------------------
# BARE NAMES RESOLVE A TAG FIRST. git's DWIM order tries `refs/tags/<name>` before
# `refs/heads/<name>`, so while the queue read its two arguments bare, a tag named like the work
# branch was what it grafted, and a tag named like the base was what it rebased onto. Each tag below
# points at a DECOY commit carrying a file of its own, so the question is not only the exit code but
# WHAT landed: the branch's work on the base branch, and no decoy anywhere in it.
#
# landed_tree <label> <repo> — the base branch holds the work and the base's own commit, no decoy.
landed_tree() {
    local label="$1" r="$2" want=""
    git -C "$r" cat-file -e refs/heads/trunk:work 2>/dev/null || want="$want the branch's work is missing;"
    git -C "$r" cat-file -e refs/heads/trunk:later 2>/dev/null || want="$want the base's own later commit is missing;"
    ! git -C "$r" cat-file -e refs/heads/trunk:decoy 2>/dev/null || want="$want the tag's decoy commit landed;"
    if [ -z "$want" ]; then
        ok "$label: the base branch holds the branch's work and nothing from the tag"
    else
        fail "queue: $label tree" "after the queue ran, refs/heads/trunk is wrong:$want"
    fi
}

# mktagged <name> — trunk is base→later, feat is base→work, and a decoy commit off base adds
# `decoy`. The caller tags the decoy with the name it is testing.
mktagged() {
    local r; r="$(mkrepo "$1")"
    git -C "$r" switch -qc decoy-src; echo d >"$r/decoy"; git -C "$r" add decoy
    git -C "$r" commit -qm decoy
    git -C "$r" switch -q trunk; git -C "$r" switch -qc feat
    echo w >"$r/work"; git -C "$r" add work; git -C "$r" commit -qm work
    git -C "$r" switch -q trunk; echo l >"$r/later"; git -C "$r" add later; git -C "$r" commit -qm later
    printf '%s\n' "$r"
}

# THE WORK BRANCH'S TAG DECIDES THE ENTRY CHECKS, not the graft: `checkout --detach <name>` picks
# the branch, but `rev-parse`, `merge-base --is-ancestor` and `diff` all read the tag. So the two
# shapes that fail are the ones where the tag and the branch answer those checks differently.
#
# A stale tag at an ancestor of the base (a release tag, an earlier landing's marker): bare, the
# queue saw "already an ancestor" and stalled a branch with real work in it.
case_tag_like_branch() {
    local r; r="$(mktagged tag-branch)"
    git -C "$r" tag feat refs/heads/trunk~1; git -C "$r" branch -qD decoy-src
    check "a stale tag named like the work branch does not stall real work" "$r" 0 moved 1
    landed_tree "a tag named like the work branch" "$r"
}

# ...and the reverse, which is the phantom landing: the BRANCH is already an ancestor of the base
# (nothing to land — exit 5, a person decides) while a diverged tag of the same name carries work.
# Bare, the entry checks passed on the tag, the graft rebased the branch to a no-op, and the queue
# printed `landed:` and called `jkb task landed` with nothing of the branch's in the base.
case_tag_like_ancestor_branch() {
    local r; r="$(mktagged tag-ancestor)"
    git -C "$r" branch -qf feat refs/heads/trunk~1
    git -C "$r" tag feat decoy-src; git -C "$r" branch -qD decoy-src
    check "a diverged tag named like an already-merged branch does not close it" "$r" 5 still 0
}

case_tag_like_base() {     # bare, the queue rebased onto the tag and the fast-forward then failed
    local r; r="$(mktagged tag-base)"
    git -C "$r" tag trunk decoy-src; git -C "$r" branch -qD decoy-src
    check "a tag named like the base is not what the branch is grafted onto" "$r" 0 moved 1
    landed_tree "a tag named like the base" "$r"
}

# THE SUITE FLOOR IS READ FROM THE BASE BRANCH. A tag named like the base on a commit carrying
# FEWER suites lowered the floor the gate holds the integrated tree to: here the tag has four, the
# base branch five, and the branch deletes one, so only a floor read from the branch catches it.
# Bare, the floor was four, the deletion passed, and the queue landed it.
case_tag_like_base_suite_floor() {
    local r; r="$(mkrepo tag-floor)"
    git -C "$r" switch -qc d; git -C "$r" rm -q scripts/tests/s5.test.sh; git -C "$r" commit -qm "fewer suites"
    git -C "$r" switch -q trunk; git -C "$r" tag trunk d; git -C "$r" branch -qD d
    git -C "$r" switch -qc feat; git -C "$r" rm -q scripts/tests/s4.test.sh
    echo w >"$r/work"; git -C "$r" add work; git -C "$r" commit -qm "work, one suite fewer"
    git -C "$r" switch -q trunk 2>/dev/null     # picks the branch; the "ambiguous" warning is dropped
    check "a tag named like the base does not lower the suite floor" "$r" 2 still 0
}

# THE MERGE BASE IS ASKED OF THE BASE BRANCH. A tag named like the base on an ORPHAN commit shares
# no history with the work branch, so bare, `merge-base` found no common ancestor and the queue
# refused an ordinary branch as a setup error (exit 3).
case_tag_like_base_orphan() {
    local r; r="$(mkrepo tag-orphan)"
    git -C "$r" switch -q --orphan o; echo o >"$r/orphan"; git -C "$r" add orphan
    git -C "$r" commit -qm orphan
    # `switch` takes only branches, so it picks the branch; its "ambiguous" warning is dropped.
    git -C "$r" tag trunk o; git -C "$r" switch -qf trunk 2>/dev/null; git -C "$r" branch -qD o
    git -C "$r" switch -qc feat; echo w >"$r/work"; git -C "$r" add work; git -C "$r" commit -qm work
    git -C "$r" switch -q trunk 2>/dev/null
    check "a tag named like the base on an unrelated commit does not hide the merge base" "$r" 0 moved 1
}

echo "==> scripts/merge-queue.sh: what it exits, and whether the base moved"
# THE STUB RECORDS. Asserting the exit code and the base ref leaves out the half of a phantom
# landing that does the damage: `jkb task landed` is what closes every task in the group and
# unblocks its dependents. A run can report the right code, leave the base alone, and still have
# made that call — so the call is now evidence the cases check.
mkdir -p "$work/bin"
# A MACHINE WITH NO flock (macOS ships none) gets a stand-in, so the queue's cases still run there:
# the queue refuses to run unlocked, which case_no_flock pins. Perl's `flock` takes the same lock
# util-linux's does — on the open file description the shell's fd 9 names, which outlives the
# helper — for `flock [-n] [-s|-x] <fd>`, the forms the queue, the build-pool guard and this suite use.
# MQ_TEST_FLOCK_SHIM=1 installs it where a real flock exists too, so the stand-in can be exercised.
if ! command -v flock >/dev/null 2>&1 || [ -n "${MQ_TEST_FLOCK_SHIM:-}" ]; then
    cat >"$work/bin/flock" <<'SHIM'
#!/usr/bin/env perl
use Fcntl qw(:flock);
my $nb = 0; my $mode = LOCK_EX;
while (@ARGV && $ARGV[0] =~ /^-[nsx]$/) {
    my $o = shift @ARGV;
    $nb = 1 if $o eq '-n'; $mode = LOCK_SH if $o eq '-s'; $mode = LOCK_EX if $o eq '-x';
}
my $fd = $ARGV[0];
exit 64 unless defined $fd && $fd =~ /^\d+$/;
open(my $fh, '>&=', $fd) or exit 1;
flock($fh, $mode | ($nb ? LOCK_NB : 0)) or exit 1;
exit 0;
SHIM
    chmod +x "$work/bin/flock"
fi
# `task landed --check` answers APPROVE_RC: whether jkb finds a reviewer's approval of the head.
# With RACE_REPO set, answering the question also commits to the branch, as a racing implementer.
cat >"$work/bin/jkb" <<'STUB'
#!/bin/sh
printf "%s\n" "$*" >> "$JKB_CALLS"
# `check run [--base <ref>] -- <argv>` runs the argv, as the real one does, and exits with its status.
case "$*" in "check run "*)
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
    shift
    exec "$@" ;;
esac
case "$*" in *--check*)
    # A staging branch whose CI is red refuses a fast landing with jkb's own exit 4.
    case "$*" in *"--gate fast"*) [ -n "${RED:-}" ] && exit 4 ;; esac
    if [ -n "${RACE_REPO:-}" ]; then
        git -C "$RACE_REPO" worktree add -q "$RACE_REPO.race" feat >/dev/null 2>&1
        echo late >"$RACE_REPO.race/late"; git -C "$RACE_REPO.race" add late
        git -C "$RACE_REPO.race" commit -qm late >/dev/null 2>&1
    fi
    exit "${APPROVE_RC:-0}" ;;
esac
exit 0
STUB
chmod +x "$work/bin/jkb"
# THE CRATE FETCH'S NETWORK, stubbed: no case touches crates.io. `cargo` records each call to
# FETCH_RECORD; `fetch --offline` exits CARGO_OFFLINE_RC; an online fetch fails its first
# CARGO_ONLINE_FAILS tries (counted in CARGO_ONLINE_COUNT). `curl` records each call and fails from its
# CURL_FAIL_FROM-th call on (counted in CURL_COUNT), as an unreachable host does.
cat >"$work/bin/cargo" <<'STUB'
#!/bin/sh
echo "cargo $*" >>"${FETCH_RECORD:-/dev/null}"
case " $* " in *" --offline "*)
    [ "${CARGO_OFFLINE_RC:-0}" = 0 ] && exit 0
    echo "error: failed to download \`serde v1.0.0\` (offline)"
    exit "${CARGO_OFFLINE_RC}" ;;
esac
n=$(( $(cat "${CARGO_ONLINE_COUNT:-/dev/null}" 2>/dev/null || echo 0) + 1 ))
[ -n "${CARGO_ONLINE_COUNT:-}" ] && echo "$n" >"$CARGO_ONLINE_COUNT"
if [ "$n" -le "${CARGO_ONLINE_FAILS:-0}" ]; then
    echo "error: failed to get \`serde\` as a dependency of package \`t v0.1.0\`"
    exit 101
fi
echo "Downloaded 3 crates (1.0 MB) in 0.50s"
exit 0
STUB
cat >"$work/bin/curl" <<'STUB'
#!/bin/sh
echo "curl $*" >>"${FETCH_RECORD:-/dev/null}"
n=$(( $(cat "${CURL_COUNT:-/dev/null}" 2>/dev/null || echo 0) + 1 ))
[ -n "${CURL_COUNT:-}" ] && echo "$n" >"$CURL_COUNT"
if [ -n "${CURL_FAIL_FROM:-}" ] && [ "$n" -ge "$CURL_FAIL_FROM" ]; then
    echo "curl: (7) Failed to connect to the host port 443 after 3 ms: Could not connect to server" >&2
    exit 7
fi
exit 0
STUB
chmod +x "$work/bin/cargo" "$work/bin/curl"
case_signalled() {   # killed mid-gate by any signal: never `landed`, and the base never moves
    local r pid out sig pre bad="" want; r="$(mkrepo signalled)"
    printf '#!/bin/sh\nsleep 4\ntouch "$(dirname "$0")/../gate.done"\nexit 0\n' >"$r/scripts/build.sh"
    printf 'gate.done\n' >"$r/.gitignore"
    git -C "$r" add -A; git -C "$r" commit -qm slow-gate
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    pre="$(git -C "$r" rev-parse trunk)"
    # TERM and HUP are what a timeout or a closed terminal sends, and are trapped: the gate finishes
    # first (no orphan in the worktree) and the stall names them. USR1 and USR2 are ones nothing
    # names, which is the point: the outcome must not depend on which signals someone trapped. Not
    # INT, and not PIPE: a signal ignored when bash starts can be neither trapped nor delivered, and
    # a non-interactive shell starts background jobs with SIGINT ignored, while some CI runners start
    # every job with SIGPIPE ignored (seen on CI: the PIPE case ran the queue to a real landing). Either
    # way the queue runs to its real end and the case tests nothing.
    for sig in TERM HUP USR1 USR2; do
        git -C "$r" checkout -q trunk 2>/dev/null; git -C "$r" reset -q --hard "$pre"; rm -f "$r/gate.done"
        ( cd "$r" && PATH="$work/bin:$PATH" JKB=jkb JKB_CALLS="$r/.jkb-calls" \
            exec bash scripts/merge-queue.sh feat trunk "$r" >"$work/signalled.out" 2>&1 ) &
        pid=$!
        sleep 2; kill -s "$sig" "$pid"; wait "$pid" 2>/dev/null
        out="$(tail -1 "$work/signalled.out")"
        case "$sig" in
            TERM | HUP) want="merge-queue: stall: killed by $sig, after the step it was running finished" ;;
            *) want="merge-queue: stall: ended without an outcome" ;;
        esac
        if [ "${out#"$want"}" = "$out" ]; then
            bad=1; fail "queue: signalled $sig" "a $sig mid-gate ended with: $out"; continue
        fi
        case "$sig" in TERM | HUP)
            [ -e "$r/gate.done" ] \
                || { bad=1; fail "queue: signalled $sig gate" "the queue exited on $sig before its gate finished, leaving it running in the worktree"; } ;;
        esac
        [ "$(git -C "$r" rev-parse trunk)" = "$pre" ] \
            || { bad=1; fail "queue: signalled $sig base" "a queue killed by $sig mid-gate moved the base"; }
    done
    sleep 3   # let an untrapped run's orphaned gate finish before the next case
    [ -n "$bad" ] || ok "a queue killed mid-gate by TERM, HUP, USR1 or USR2 reports a stall and leaves the base (TERM/HUP after the gate)"
}

# --- one landing at a time: the lock ----------------------------------------------------------
# lock_of <repo> — the lock file the queue takes for <repo>: keyed by the physical path of the
# repository's common git directory, so every worktree of one repository shares it.
lock_of() {
    local common key
    common="$(cd "$1" && cd "$(git rev-parse --git-common-dir)" && pwd -P)"
    if command -v sha256sum >/dev/null 2>&1; then
        key="$(printf '%s' "$common" | sha256sum | cut -c1-64)"
    else
        key="$(printf '%s' "$common" | shasum -a 256 | cut -c1-64)"
    fi
    printf '%s\n' "$XDG_CACHE_HOME/jkb/merge-queue/$key.lock"
}

# A HELD LOCK IS A STALL, AND NOTHING IS READ OR MOVED. The rule was a sentence in the coordinator's
# prompt; two runs in one repository gate a mixed tree and move the base under each other's gate.
case_lock_busy() {
    local r lock d holder i; r="$(mkrepo lock-busy)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    lock="$(lock_of "$r")"; mkdir -p "$(dirname "$lock")"
    printf '4242 other-branch trunk 1700000000\n' >"$lock"
    rm -f "$work/lock-held"
    ( flock 9; : >"$work/lock-held"; exec sleep 30 ) 9>>"$lock" &
    holder=$!
    for i in $(seq 50); do [ -e "$work/lock-held" ] && break; sleep 0.1; done
    check "a run while another holds the repository's queue stalls, and the base never moves" "$r" 7 still 0 \
        JKB_TRACE_DIR="$work/lock-busy-trace"
    kill "$holder" 2>/dev/null; wait "$holder" 2>/dev/null
    # The stall is an agent-tracing `wait` mark naming the holder's branch.
    grep -q '"kind":"wait".*"wait_kind":"land_lock_busy","holder_branch":"other-branch"' \
        <<<"$(cat "$work/lock-busy-trace"/2*/mq.*.ndjson 2>/dev/null)" \
        && ok "a stalled run writes a land_lock_busy wait mark naming the holder's branch" \
        || fail "queue: lock busy trace" "no wait mark: $(cat "$work/lock-busy-trace"/*/* 2>&1)"
    d="$(queue_detail "$r")"
    [[ "$d" == "stall: another merge-queue run holds this repository's queue (pid 4242, landing other-branch onto trunk since "* ]] \
        && ok "the stall names the holder's pid, branch and base" \
        || fail "queue: lock busy detail" "the detail does not name the holder: $d"
    [ ! -s "$r/.jkb-calls" ] \
        && ok "a stalled run asks jkb nothing" \
        || fail "queue: lock busy jkb" "the run asked jkb before taking the lock: $(cat "$r/.jkb-calls")"
    [ ! -e "${lock%.lock}" ] \
        && ok "a stalled run writes no log, so the holder's logs are its own" \
        || fail "queue: lock busy logs" "a run that never held the lock wrote ${lock%.lock}: $(ls "${lock%.lock}")"
    [ "$(cat "$lock")" = "4242 other-branch trunk 1700000000" ] \
        && ok "a stalled run leaves the holder's note intact" \
        || fail "queue: lock busy note" "the contender rewrote the holder's note: $(cat "$lock")"
}

# A KILLED HOLDER RELEASES THE LOCK, with no stale-lock arm: the kernel drops a flock with the last
# descriptor. The gate's children must not inherit the descriptor either — a gate orphaned by
# `kill -9` keeps running, and holding the lock it would stall every run after it.
case_lock_released_on_kill() {
    local r pid i gate; r="$(mkrepo lock-kill)"
    printf '#!/bin/sh\nif [ -n "${SLOW_PID:-}" ]; then echo $$ >"$SLOW_PID"; exec sleep 30; fi\nexit 0\n' \
        >"$r/scripts/build.sh"
    git -C "$r" add -A; git -C "$r" commit -qm slow-gate
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    rm -f "$work/gate.pid"
    ( cd "$r" && PATH="$work/bin:$PATH" JKB=jkb JKB_CALLS="$r/.jkb-calls" SLOW_PID="$work/gate.pid" \
        exec bash scripts/merge-queue.sh feat trunk "$r" >/dev/null 2>&1 ) &
    pid=$!
    for i in $(seq 100); do [ -s "$work/gate.pid" ] && break; sleep 0.1; done
    gate="$(cat "$work/gate.pid" 2>/dev/null)"
    kill -9 "$pid" 2>/dev/null; wait "$pid" 2>/dev/null
    if [ -z "$gate" ]; then
        fail "queue: lock kill premise" "the slow gate never started, so nothing was killed mid-run"
        return
    fi
    # The killed run left the worktree detached at its graft; the next run switches back on its own.
    check "a run after a holder died by kill -9, its gate still running, takes the lock and lands" "$r" 0 moved 1
    kill "$gate" 2>/dev/null
}

# NO flock, NO RUN. macOS ships none, and a queue that cannot lock must not run unlocked.
case_no_flock() {
    local r nf d p f; r="$(mkrepo no-flock)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    nf="$work/no-flock-bin"; mkdir -p "$nf"
    # Every program on PATH but flock, first one of each name winning, as PATH would pick it.
    local IFS=:
    for d in $work/bin:$PATH; do
        for f in "$d"/*; do
            p="$(basename "$f")"
            [ "$p" = flock ] || [ -e "$nf/$p" ] || [ ! -x "$f" ] || ln -s "$f" "$nf/$p"
        done
    done
    unset IFS
    check "a queue with no flock refuses to run, and the base never moves" "$r" 3 still 0 PATH="$nf"
    d="$(queue_detail "$r")"
    [ "$d" = "error: flock not found: the merge queue will not run unlocked" ] \
        && ok "the refusal says the queue will not run unlocked" \
        || fail "queue: no flock detail" "the detail is: $d"
}

# NO FIXED NAME UNDER /tmp. The logs were `/tmp/merge-queue-*.log`, shared by every queue run of every
# repository, so one repository's run overwrote another's evidence.
case_no_tmp_paths() {
    local hits
    hits="$(grep -n '/tmp/' "$repo_root/scripts/merge-queue.sh" || true)"
    [ -z "$hits" ] \
        && ok "merge-queue.sh names no path under /tmp" \
        || fail "queue: tmp paths" "merge-queue.sh still names /tmp paths: $hits"
}

# NOT ENOUGH DISK IS A STALL, NOT AN EJECT. build.sh refuses a full disk too, but only after the
# graft, where its exit reads as a red gate and blames the implementer. The queue asks the same guard
# before it moves anything. Run as the dev container, with a stub `df` and `du`.
case_disk() {
    local r pre_head d out bad="" h="$work/disk-home" bin="$work/disk-bin"
    mkdir -p "$h/.cargo/target-pool-1" "$h/repos" "$bin"
    : >"$work/disk-marker"
    printf '#!/bin/sh\necho "Filesystem 1024-blocks Used Available Capacity Mounted"\necho "fake 1 1 ${DF_KB:-10485760} 1%% /"\n' >"$bin/df"
    printf '#!/bin/sh\nprintf "1048576\\t%%s\\n" "$2"\n' >"$bin/du"
    chmod +x "$bin/df" "$bin/du"
    r="$(mkrepo disk)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    pre_head="$(git -C "$r" rev-parse HEAD)"
    check "too little disk stalls before anything moves" "$r" 3 still 0 \
        PATH="$bin:$work/bin:$PATH" JKB_CONTAINER_MARKER="$work/disk-marker" \
        HOME="$h" CARGO_TARGET_DIR="$h/.cargo/target-pool-1" DF_KB=10485760
    d="$(queue_detail "$r")"
    case "$d" in "stall: not enough disk to gate feat: refusing to build: only 10 GB free"*) ;;
        *) bad="$bad [the detail is: $d]" ;; esac
    [ "$(git -C "$r" rev-parse HEAD)" = "$pre_head" ] || bad="$bad [the queue's worktree moved]"
    grep -q 'task landed feat --onto trunk' "$r/.jkb-calls" && bad="$bad [jkb was asked about the branch: $(cat "$r/.jkb-calls")]"
    check "with enough disk the queue lands, and says how full the pool is" "$r" 0 moved 1 \
        PATH="$bin:$work/bin:$PATH" JKB_CONTAINER_MARKER="$work/disk-marker" \
        HOME="$h" CARGO_TARGET_DIR="$h/.cargo/target-pool-1" DF_KB=209715200
    grep -qxF "build pool: $h/.cargo/target-pool-1 holds 1 GB of its 40 GB budget; free: 200 GB on the host disk, 200 GB in Docker's VM disk; warm for $(cd "$r" && pwd -P) (trunk) since its last build 0 min ago" "$r.out" \
        || bad="$bad [no build-pool line: $(tr '\n' '|' <"$r.out")]"
    # ...never between the detail and the outcome line: the coordinator reads the line before the
    # outcome as the run's detail.
    case "$(queue_detail "$r")" in "build pool:"*) bad="$bad [the pool line took the detail's place]" ;; esac
    [ -z "$bad" ] && ok "the queue's disk refusal is a stall that names the disk, and its pool line never displaces the detail" \
        || fail "queue: disk" "$bad"
}

# THE QUEUE'S POOL IS CHOSEN FOR ITS WORKTREE. The coordinator names no build directory: the guard,
# asked in the queue's worktree, chooses the pool leased to that worktree (cargo-env.sh, AFFINITY), and
# build.sh, test.sh and the suites inherit it, so landings stay warm from one to the next.
case_pool_affinity() {
    local r d bad="" h="$work/aff-home" bin="$work/aff-bin" p2 rp
    mkdir -p "$h/.cargo/target" "$h/.cargo/target-pool-1" "$h/.cargo/target-pool-2" \
        "$h/.cargo/target-pool-3" "$h/repos" "$h/.cache/jkb-pools" "$bin"
    : >"$work/aff-marker"
    printf '#!/bin/sh\necho "Filesystem 1024-blocks Used Available Capacity Mounted"\necho "fake 1 1 209715200 1%% /"\n' >"$bin/df"
    printf '#!/bin/sh\nprintf "1048576\\t%%s\\n" "$2"\n' >"$bin/du"
    chmod +x "$bin/df" "$bin/du"
    r="$(mkrepo pool-affinity)"
    rp="$(cd "$r" && pwd -P)"
    # build.sh and test.sh record the pool they were given.
    printf '#!/bin/sh\necho "build $CARGO_TARGET_DIR" >>"%s"\n' "$work/aff-seen" >"$r/scripts/build.sh"
    printf '#!/bin/sh\necho "test $CARGO_TARGET_DIR" >>"%s"\n' "$work/aff-seen" >"$r/scripts/test.sh"
    git -C "$r" add -A; git -C "$r" commit -qm "record the pool"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    # Pool 2 is the queue worktree's already; pool 1 is free and lower, so only the lease picks 2.
    printf '%s\t%s\t%s\n' "$(($(date +%s) - 600))" "$rp" trunk >"$h/.cache/jkb-pools/target-pool-2.lease"
    rm -f "$work/aff-seen"
    check "with the image's default target dir the queue lands in its worktree's pool" "$r" 0 moved 1 \
        PATH="$bin:$work/bin:$PATH" JKB_CONTAINER_MARKER="$work/aff-marker" \
        HOME="$h" XDG_CACHE_HOME="$h/.cache" CARGO_TARGET_DIR="$h/.cargo/target"
    p2="$(cd "$h/.cargo/target-pool-2" && pwd -P)"
    [ "$(cat "$work/aff-seen" 2>/dev/null)" = "build $p2"$'\n'"test $p2" ] \
        || bad="$bad [build.sh and test.sh saw: $(tr '\n' '|' <"$work/aff-seen" 2>/dev/null)]"
    grep -qxF "build pool: target-pool-2 (warm for this checkout)" "$r.out" \
        || bad="$bad [no choice line: $(tr '\n' '|' <"$r.out")]"
    [ "$(cut -f2 "$h/.cache/jkb-pools/target-pool-2.lease")" = "$rp" ] \
        || bad="$bad [the lease names $(cut -f2 "$h/.cache/jkb-pools/target-pool-2.lease"), not the queue's worktree]"
    [ -z "$bad" ] && ok "the queue's guard keys the pool on its worktree, and build.sh and test.sh build there" \
        || fail "queue: pool affinity" "$bad"
}

# --- the gate tier (the session toggle) --------------------------------------------------------
# `--gate fast` runs only the candidate's `check.sh --fast` against the pre-graft base, after the suite
# floor COUNT; `--gate full` is today's set. The landing records the tier, the commit the base was
# left at and the gate's time.
case_fast_gate() {
    local r pre graft calls; r="$(mkrepo fastgate)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    pre="$(git -C "$r" rev-parse refs/heads/trunk)"
    rm -f "$r.gate"
    QUEUE_GATE=fast check "a fast landing lands on check.sh --fast alone" "$r" 0 moved 1 \
        GATE_RECORD="$r.gate" UI_RECORD="$r.ui"
    [ "$(cat "$r.gate" 2>/dev/null)" = "check.sh --fast --base $pre" ] \
        && ok "...which ran exactly \`check.sh --fast --base <pre-graft base>\`, and no build, test or suite" \
        || fail "queue: fast gate" "the gate ran: [$(tr '\n' '|' <"$r.gate" 2>/dev/null)]"
    [ -s "$r.ui" ] && fail "queue: fast gate" "the fast gate ran the ui half: $(cat "$r.ui")"
    graft="$(git -C "$r" rev-parse refs/heads/trunk)"
    grep -q "^task landed feat --onto trunk --head [0-9a-f]* --gate fast --post $graft --gate-secs [0-9][0-9]*\$" "$r/.jkb-calls" \
        && ok "...and recorded the landing with its tier, the post commit and the gate's time" \
        || fail "queue: fast record" "$(cat "$r/.jkb-calls")"
    grep -q "^check run --base $pre -- ./scripts/check.sh --fast --base $pre\$" "$r/.jkb-calls" \
        && ok "...and ran the fast tier through \`jkb check run\`, so it is recorded as a check run" \
        || fail "queue: fast check run" "$(cat "$r/.jkb-calls")"
    grep -q "^landed: .*(gate: fast; the full set is CI's)\$" "$r.out" \
        && ok "...and the landed line names the tier" \
        || fail "queue: fast landed line" "$(queue_detail "$r")"
    # A red fast tier ejects; the base never moves.
    git -C "$r" checkout -qb feat2 2>/dev/null; git -C "$r" branch -qf feat trunk
    git -C "$r" checkout -q feat; echo y >>"$r/f"; git -C "$r" commit -qam more
    git -C "$r" checkout -q trunk
    QUEUE_GATE=fast check "a fast tier that fails ejects, and the base never moves" "$r" 2 still 0 CHECK_RC=1
    # Full runs today's set and never check.sh.
    rm -f "$r.gate"
    QUEUE_GATE=full check "a full landing runs the build, the tests and the suites" "$r" 0 moved 1 \
        GATE_RECORD="$r.gate"
    [ "$(tr '\n' ' ' <"$r.gate")" = "build test " ] \
        && ok "...and not check.sh" \
        || fail "queue: full gate" "the gate ran: [$(tr '\n' '|' <"$r.gate")]"
}

case_fast_gate_suite_deleted() {
    local r; r="$(mkrepo fastsuite)"
    git -C "$r" checkout -qb feat; git -C "$r" rm -q scripts/tests/s5.test.sh
    echo x >>"$r/f"; git -C "$r" commit -qam "work, and one suite fewer"
    git -C "$r" checkout -q trunk
    QUEUE_GATE=fast check "a fast landing that deletes a suite ejects at the count" "$r" 2 still 0 \
        GATE_RECORD="$r.gate"
    [ -s "$r.gate" ] && fail "queue: fast suite floor" "check.sh ran after the count failed: $(cat "$r.gate")" \
        || ok "...before check.sh runs"
    detail_is "...and its eject names the suite floor" "$r" \
        "^eject: the fast gate failed at the shell-suite floor after " "gate: found 4 shell suite(s)"
}

case_staging_red() {
    local r; r="$(mkrepo stagingred)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    QUEUE_GATE=fast check "a fast landing onto a red staging branch stalls with exit 9" "$r" 9 still 0 RED=1
    grep -q "^stall: trunk's CI is red" "$r.out" \
        && ok "...saying the staging branch's CI is red" \
        || fail "queue: staging red" "$(queue_detail "$r")"
    QUEUE_GATE=full check "a full landing (the fix) onto the red branch still lands" "$r" 0 moved 1 RED=1
}

case_gate_usage() {
    local r out rc; r="$(mkrepo gateusage)"
    out="$(cd "$r" && PATH="$work/bin:$PATH" JKB=jkb JKB_CALLS="$r/.jkb-calls" \
        bash scripts/merge-queue.sh --gate quick feat trunk "$r" 2>&1)"; rc=$?
    if [ "$rc" = 2 ] && grep -q '^usage: merge-queue.sh \[--gate fast|full|recorded\]' <<<"$out" \
        && ! grep -q '^merge-queue: ' <<<"$out"; then
        ok "an unknown --gate value is a usage error, with no outcome line"
    else
        fail "queue: gate usage" "exit $rc: $out"
    fi
}

# THE CRATES ARE FETCHED FIRST WHEN jkb RUNS THE QUEUE (`_fetch_crates`), and a network that does not
# answer is exit 10 — nothing judged — never an eject. `cargo` and `curl` are this suite's stubs.
_fetch_repo() {
    local r; r="$(mkrepo "$1")"
    forbidden_jkb
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    printf '%s\n' "$r"
}
# fetch_check <label> <repo> <exit> <moved> [VAR=VAL …] — `check` in caller mode, the fetch recorded
# to <repo>.fetch and the gate's steps to <repo>.gate, with no pause between the network tries.
fetch_check() {
    local label="$1" r="$2" rc="$3" mv="$4" tip; shift 4
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    rm -f "$r.fetch" "$r.gate" "$r.online" "$r.curl"
    check "$label" "$r" "$rc" "$mv" 0 JKB="$work/bin/jkb-forbidden" MQ_APPROVED_HEAD="$tip" \
        MQ_RECORDS=caller MQ_FETCH_PAUSES="0 0" FETCH_RECORD="$r.fetch" GATE_RECORD="$r.gate" \
        CARGO_ONLINE_COUNT="$r.online" CURL_COUNT="$r.curl" "$@"
}
_count() { grep -c -- "$1" "$2" 2>/dev/null || true; }
_on_base() {
    [ "$(git -C "$1" symbolic-ref --short HEAD 2>/dev/null)" = trunk ] \
        && ok "$2" || fail "queue: fetch on base" "$2: $(git -C "$1" status | head -1)"
}

case_fetch_offline() {   # (1) a warm cache: no probe, no network fetch, and the build runs
    local r; r="$(_fetch_repo fetchoff)"
    fetch_check "an offline fetch from the cache lands" "$r" 0 moved
    [ "$(_count '^curl ' "$r.fetch")" = 0 ] && [ "$(_count '^cargo fetch --locked$' "$r.fetch")" = 0 ] \
        && [ "$(_count '^cargo fetch --locked --offline$' "$r.fetch")" = 1 ] \
        && ok "...with one offline fetch, no probe and no network fetch" \
        || fail "queue: fetch offline" "$(cat "$r.fetch" 2>/dev/null)"
    grep -q '^build$' "$r.gate" 2>/dev/null && ok "...and the build step ran" \
        || fail "queue: fetch offline" "the build did not run: $(cat "$r.gate" 2>/dev/null)"
    grep -q '^gate: fetch took [0-9]*s (offline' "$r.out" && ok "...and the fetch is timed" \
        || fail "queue: fetch timed" "$(grep 'fetch' "$r.out")"
}

case_fetch_unreachable() {   # (2) a cold cache and no network: exit 10, before any network fetch
    local r; r="$(_fetch_repo fetchnonet)"
    fetch_check "a cold cache with crates.io unreachable stalls with exit 10" "$r" 10 still \
        CARGO_OFFLINE_RC=101 CURL_FAIL_FROM=1 XDG_CACHE_HOME="$r.cache"
    [ "$(tail -1 "$r.out")" = "merge-queue: stall (exit 10)" ] && ok "...printing \`merge-queue: stall (exit 10)\`" \
        || fail "queue: fetch exit 10" "$(tail -1 "$r.out")"
    case "$(queue_detail "$r")" in
        "stall: the gate could not reach crates.io (index.crates.io: curl: (7) Failed to connect"*"); nothing was judged")
            ok "...naming the host and curl's message" ;;
        *) fail "queue: fetch exit 10 detail" "$(queue_detail "$r")" ;;
    esac
    [ "$(_count '^cargo fetch --locked$' "$r.fetch")" = 0 ] && ok "...with no network fetch" \
        || fail "queue: fetch unreachable" "a network fetch ran: $(cat "$r.fetch")"
    [ ! -s "$r.gate" ] && ok "...and no gate step ran" || fail "queue: fetch unreachable" "$(cat "$r.gate")"
    [ -n "$(find "$r.cache" -name fetch.log 2>/dev/null)" ] && [ -z "$(find "$r.cache" -name build.log 2>/dev/null)" ] \
        && ok "...and no build.log beside its fetch.log" \
        || fail "queue: fetch unreachable" "the logs: $(find "$r.cache" -name '*.log')"
    _on_base "$r" "...and the worktree is back on the base"
}

case_fetch_candidate_fails() {   # (3) the network answers and the fetch still fails: the candidate's
    local r; r="$(_fetch_repo fetcheject)"
    fetch_check "a fetch that fails three times with crates.io reachable ejects" "$r" 2 still \
        CARGO_OFFLINE_RC=101 CARGO_ONLINE_FAILS=3
    case "$(queue_detail "$r")" in
        "eject: the full gate failed at fetch after "*"s: error: failed to get \`serde\`"*"(see "*/fetch.log")")
            ok "...at fetch, quoting cargo's error and naming fetch.log" ;;
        *) fail "queue: fetch eject" "$(queue_detail "$r")" ;;
    esac
    [ "$(_count '^cargo fetch --locked$' "$r.fetch")" = 3 ] && [ "$(_count '^curl ' "$r.fetch")" = 4 ] \
        && ok "...after three network fetches between two probes of both hosts" \
        || fail "queue: fetch eject" "$(cat "$r.fetch")"
    [ ! -s "$r.gate" ] && ok "...and no gate step ran" || fail "queue: fetch eject" "$(cat "$r.gate")"
    _on_base "$r" "...and the worktree is back on the base"
}

case_fetch_network_lost() {   # (4) as (3), but the second probe fails: the network's, exit 10
    local r; r="$(_fetch_repo fetchlost)"
    fetch_check "a fetch that fails three times and then crates.io is unreachable stalls with exit 10" \
        "$r" 10 still CARGO_OFFLINE_RC=101 CARGO_ONLINE_FAILS=3 CURL_FAIL_FROM=3
    [ "$(_count '^cargo fetch --locked$' "$r.fetch")" = 3 ] && ok "...after the three network fetches" \
        || fail "queue: fetch lost" "$(cat "$r.fetch")"
    grep -q '^stall: the gate could not reach crates.io (index.crates.io: ' "$r.out" \
        && ok "...naming the network, not the candidate" || fail "queue: fetch lost" "$(queue_detail "$r")"
    _on_base "$r" "...and the worktree is back on the base"
}

case_fetch_retried() {   # (5) two failed network fetches, then one that succeeds: the gate builds
    local r; r="$(_fetch_repo fetchretry)"
    fetch_check "a network fetch that succeeds on its third try lands" "$r" 0 moved \
        CARGO_OFFLINE_RC=101 CARGO_ONLINE_FAILS=2
    [ "$(_count '^cargo fetch --locked$' "$r.fetch")" = 3 ] && [ "$(_count '^curl ' "$r.fetch")" = 2 ] \
        && ok "...after one probe and three tries" || fail "queue: fetch retried" "$(cat "$r.fetch")"
    grep -q '^build$' "$r.gate" 2>/dev/null && ok "...and the build step ran" \
        || fail "queue: fetch retried" "the build did not run: $(cat "$r.gate" 2>/dev/null)"
    grep -q '^gate: fetch took [0-9]*s$' "$r.out" && ok "...and the fetch is timed" \
        || fail "queue: fetch retried" "$(grep 'fetch' "$r.out")"
}

case_fetch_not_outside_caller() {   # (6) the swarm's and an operator's queue never fetch
    local r; r="$(mkrepo fetchnocaller)"
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    rm -f "$r.fetch"
    check "a queue run without MQ_RECORDS=caller lands with no fetch" "$r" 0 moved 1 \
        FETCH_RECORD="$r.fetch" CARGO_OFFLINE_RC=101 CURL_FAIL_FROM=1
    [ ! -s "$r.fetch" ] && ok "...and cargo fetch and curl were never invoked" \
        || fail "queue: fetch outside caller" "$(cat "$r.fetch")"
}

# A LAND PROFILE'S GATE (`MQ_KIND`, the "land any stack" design): honoured only in caller mode. A
# `command` profile runs `prepare` (bundle install --local per MQ_PREPARE dir) then the stored gate,
# never jkb's build, tests, suites or ui; `none` runs no gate and says the landing is unverified.
cat >"$work/bin/bundle" <<'STUB'
#!/bin/sh
echo "bundle $* in $(basename "$PWD")" >>"${GATE_RECORD:-/dev/null}"
exit "${BUNDLE_RC:-0}"
STUB
chmod +x "$work/bin/bundle"
_cmd_repo() {
    local r; r="$(mkrepo "$1")"
    forbidden_jkb
    mkdir -p "$r/bin" "$r/backend"
    printf '%s\n' '#!/bin/sh' 'echo "check $*" >>"${GATE_RECORD:-/dev/null}"' \
        '[ -n "${CMD_OUT:-}" ] && cat "$CMD_OUT"' 'exit "${CMD_RC:-0}"' >"$r/bin/check"
    chmod +x "$r/bin/check"
    echo gems >"$r/backend/Gemfile.lock"
    git -C "$r" add -A; git -C "$r" commit -qm 'a stored gate'
    git -C "$r" checkout -qb feat; echo x >>"$r/f"; git -C "$r" commit -qam work
    git -C "$r" checkout -q trunk
    printf '%s\n' "$r"
}
# cmd_check <label> <repo> <exit> <moved> [VAR=VAL …] — `check` in caller mode with a command profile.
cmd_check() {
    local label="$1" r="$2" rc="$3" mv="$4" tip; shift 4
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    rm -f "$r.gate" "$r.fetch"
    check "$label" "$r" "$rc" "$mv" 0 JKB="$work/bin/jkb-forbidden" MQ_APPROVED_HEAD="$tip" \
        MQ_RECORDS=caller MQ_FETCHED=1 GATE_RECORD="$r.gate" FETCH_RECORD="$r.fetch" "$@"
}

case_command_gate() {
    local r; r="$(_cmd_repo cmdgate)"
    cmd_check "a command profile's gate that passes lands" "$r" 0 moved \
        MQ_KIND=command MQ_GATE_CMD="bin/check --all" MQ_PREPARE=bundler:backend
    [ "$(cat "$r.gate" 2>/dev/null)" = "$(printf 'bundle install --local in backend\ncheck --all')" ] \
        && ok "...running prepare (bundle install --local in backend), then the stored gate, and nothing of jkb's" \
        || fail "queue: command gate" "the steps: $(cat "$r.gate" 2>/dev/null)"
    [ ! -s "$r.fetch" ] && ok "...and no cargo fetch (MQ_FETCHED)" || fail "queue: command gate fetch" "$(cat "$r.fetch")"
    grep -q 'gate: the candidate changes' "$r.out" \
        && fail "queue: command gate script" "a branch that leaves bin/check alone was said to change it" \
        || ok "...and a gate script the branch leaves alone is not named"
    r="$(_cmd_repo cmdgatefast)"
    QUEUE_GATE=fast cmd_check "...and the fast tier runs the same one gate" "$r" 0 moved \
        MQ_KIND=command MQ_GATE_CMD="bin/check"
    [ "$(cat "$r.gate" 2>/dev/null)" = "check " ] && ok "...with no check.sh --fast" \
        || fail "queue: command gate fast" "the steps: $(cat "$r.gate" 2>/dev/null)"
}

case_command_gate_root() {   # `bundler:.`: the repository's root is the prepare directory
    local r tip; r="$(_cmd_repo cmdroot)"
    cmd_check "a command profile preparing the root (bundler:.) lands" "$r" 0 moved \
        MQ_KIND=command MQ_GATE_CMD="bin/check" MQ_PREPARE=bundler:.
    [ "$(cat "$r.gate" 2>/dev/null)" = "$(printf 'bundle install --local in %s\ncheck ' "$(basename "$r")")" ] \
        && ok "...running bundle install --local at the root, then the stored gate" \
        || fail "queue: command gate root" "the steps: $(cat "$r.gate" 2>/dev/null)"
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    local p
    for p in bundler:./ bundler:./backend bundler:backend/. bundler:; do
        check "the prepare directory \`${p#bundler:}\` is a usage error" "$r" 3 still 0 JKB="$work/bin/jkb-forbidden" \
            MQ_APPROVED_HEAD="$tip" MQ_RECORDS=caller MQ_KIND=command MQ_GATE_CMD=bin/check MQ_PREPARE="$p"
    done
}

case_command_gate_eject() {
    local r; r="$(_cmd_repo cmdeject)"
    printf '%s\n' '==> rspec' '12 examples, 1 failure' 'summary:' 'PASS  lint 3s' 'FAIL  rspec 41s' 'PASS  types 2s' \
        >"$r.cmdout"
    cmd_check "a command profile's gate that fails ejects" "$r" 2 still \
        MQ_KIND=command MQ_GATE_CMD="bin/check" CMD_RC=1 CMD_OUT="$r.cmdout"
    case "$(queue_detail "$r")" in
        "eject: the full gate failed at check after "*"s: FAIL  rspec 41s (see "*/check.log")")
            ok "...at check, quoting its FAIL row" ;;
        *) fail "queue: command eject" "$(queue_detail "$r")" ;;
    esac
    printf '%s\n' 'running' 'it broke' '' >"$r.cmdout"
    cmd_check "...and one with no FAIL row" "$r" 2 still \
        MQ_KIND=command MQ_GATE_CMD="bin/check" CMD_RC=1 CMD_OUT="$r.cmdout"
    case "$(queue_detail "$r")" in
        "eject: the full gate failed at check after "*"s: it broke (see "*/check.log")")
            ok "...quotes its last non-empty line" ;;
        *) fail "queue: command eject last line" "$(queue_detail "$r")" ;;
    esac
    _on_base "$r" "...and the worktree is back on the base"
    cmd_check "a prepare step that fails ejects before the gate" "$r" 2 still \
        MQ_KIND=command MQ_GATE_CMD="bin/check" MQ_PREPARE=bundler:backend BUNDLE_RC=7
    case "$(queue_detail "$r")" in
        "eject: the full gate failed at prepare after "*"(see "*/prepare.log")") ok "...at prepare" ;;
        *) fail "queue: prepare eject" "$(queue_detail "$r")" ;;
    esac
    grep -q '^check' "$r.gate" && fail "queue: prepare eject" "the stored gate ran after prepare failed" \
        || ok "...and the stored gate never ran"
}

case_command_gate_script_changed() {
    local r; r="$(_cmd_repo cmdchanged)"
    git -C "$r" checkout -q feat
    printf '%s\n' '#!/bin/sh' 'exit 0' >"$r/bin/check"; git -C "$r" commit -qam 'loosen the gate'
    git -C "$r" checkout -q trunk
    cmd_check "a branch that changes its own gate script still lands" "$r" 0 moved \
        MQ_KIND=command MQ_GATE_CMD="./bin/check"
    grep -qx 'gate: the candidate changes bin/check' "$r.out" \
        && ok "...and the landing says the candidate changed bin/check" \
        || fail "queue: gate script changed" "$(grep '^gate:' "$r.out")"
}

case_none_gate() {
    local r; r="$(_cmd_repo nonegate)"
    cmd_check "a none profile lands with no gate" "$r" 0 moved MQ_KIND=none
    [ ! -s "$r.gate" ] && ok "...running no step at all" || fail "queue: none gate" "$(cat "$r.gate")"
    grep -qx 'gate: none — this landing is UNVERIFIED (the operator'"'"'s profile)' "$r.out" \
        && ok "...printing that it is unverified" || fail "queue: none gate line" "$(grep '^gate' "$r.out")"
    case "$(queue_detail "$r")" in
        "landed: feat → trunk in "*"s (gate: none — UNVERIFIED, as the land profile says)") ok "...in the landed line too" ;;
        *) fail "queue: none landed line" "$(queue_detail "$r")" ;;
    esac
}

case_kind_needs_caller() {
    local r tip; r="$(_cmd_repo kindusage)"
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    check "MQ_KIND without MQ_RECORDS=caller is a usage error" "$r" 3 still 0 \
        JKB="$work/bin/jkb-forbidden" MQ_KIND=command MQ_GATE_CMD=bin/check
    grep -q '^error: MQ_KIND, MQ_GATE_CMD, MQ_PREPARE and MQ_FETCHED are honoured only with MQ_RECORDS=caller' "$r.out" \
        && ok "...naming the rule" || fail "queue: kind usage" "$(queue_detail "$r")"
    check "an unknown MQ_KIND is a usage error" "$r" 3 still 0 JKB="$work/bin/jkb-forbidden" \
        MQ_APPROVED_HEAD="$tip" MQ_RECORDS=caller MQ_KIND=rails
    check "a command kind with no stored gate is a usage error" "$r" 3 still 0 JKB="$work/bin/jkb-forbidden" \
        MQ_APPROVED_HEAD="$tip" MQ_RECORDS=caller MQ_KIND=command
    check "a prepare directory that climbs out is a usage error" "$r" 3 still 0 JKB="$work/bin/jkb-forbidden" \
        MQ_APPROVED_HEAD="$tip" MQ_RECORDS=caller MQ_KIND=command MQ_GATE_CMD=bin/check MQ_PREPARE=bundler:../x
}

case_fetched_skips_crates() {   # jkb's own gate, told the caches are filled: no cargo fetch at all
    local r; r="$(_fetch_repo fetchedskip)"
    fetch_check "MQ_FETCHED=1 lands jkb's gate with no crates fetch" "$r" 0 moved MQ_FETCHED=1 \
        CARGO_OFFLINE_RC=101 CURL_FAIL_FROM=1
    [ ! -s "$r.fetch" ] && ok "...and cargo fetch and curl were never invoked" \
        || fail "queue: fetched skips" "$(cat "$r.fetch")"
    grep -q '^build$' "$r.gate" 2>/dev/null && ok "...and jkb's build step still ran" \
        || fail "queue: fetched skips" "the build did not run: $(cat "$r.gate" 2>/dev/null)"
}

# `--gate recorded` RUNS NO BUILD OR TEST: jkb admitted the landing on a recorded fast-tier pass of
# the head, and the land gate checked the run's base. Honoured only when jkb runs the queue
# (`MQ_RECORDS=caller`) with its own profile; there it grafts, counts the suite floor, and lands.
recorded_check() {
    local label="$1" r="$2" rc="$3" mv="$4" tip; shift 4
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    rm -f "$r.fetch" "$r.gate" "$r.ui"
    QUEUE_GATE=recorded check "$label" "$r" "$rc" "$mv" 0 JKB="$work/bin/jkb-forbidden" \
        MQ_APPROVED_HEAD="$tip" MQ_RECORDS=caller MQ_FETCH_PAUSES="0 0" FETCH_RECORD="$r.fetch" \
        GATE_RECORD="$r.gate" UI_RECORD="$r.ui" "$@"
}

case_recorded_gate_needs_caller() {
    local r tip; r="$(_fetch_repo recordedusage)"
    tip="$(git -C "$r" rev-parse refs/heads/feat)"
    QUEUE_GATE=recorded check "--gate recorded outside MQ_RECORDS=caller is a usage error" "$r" 3 still 0 \
        GATE_RECORD="$r.gate"
    grep -q '^error: --gate recorded is honoured only when jkb runs the queue (MQ_RECORDS=caller)' "$r.out" \
        && ok "...naming the rule" || fail "queue: recorded usage" "$(queue_detail "$r")"
    [ ! -s "$r.gate" ] && ok "...with nothing run" || fail "queue: recorded usage" "$(cat "$r.gate")"
    recorded_check "--gate recorded with a command profile is a usage error" "$r" 3 still \
        MQ_KIND=command MQ_GATE_CMD=bin/check
    grep -q "with jkb's own profile" "$r.out" \
        && ok "...naming jkb's own profile" || fail "queue: recorded kind" "$(queue_detail "$r")"
    recorded_check "--gate recorded with a none profile is a usage error" "$r" 3 still MQ_KIND=none
}

case_recorded_gate() {
    local r; r="$(_fetch_repo recordedgate)"
    recorded_check "a recorded landing lands on a clean graft" "$r" 0 moved
    [ ! -s "$r.gate" ] && ok "...running no check.sh, build, test or suite" \
        || fail "queue: recorded gate" "the gate ran: [$(tr '\n' '|' <"$r.gate")]"
    [ ! -s "$r.ui" ] && ok "...nor the ui half" || fail "queue: recorded ui" "$(cat "$r.ui")"
    [ ! -s "$r.fetch" ] && ok "...and fetched no crates (no cargo fetch, no probe)" \
        || fail "queue: recorded fetch" "$(cat "$r.fetch")"
    case "$(queue_detail "$r")" in
        "landed: feat → trunk in "*"s (gate: recorded — a fast-tier pass on the head; the full set is CI's)") \
            ok "...and the landed line names the tier" ;;
        *) fail "queue: recorded landed line" "$(queue_detail "$r")" ;;
    esac
}

case_recorded_gate_conflict() {
    local r; r="$(mkrepo recordedconflict)"
    forbidden_jkb
    git -C "$r" checkout -qb feat; echo THEIRS >"$r/f"; git -C "$r" commit -qam theirs
    git -C "$r" checkout -q trunk; echo OURS >"$r/f"; git -C "$r" commit -qam ours
    recorded_check "a recorded landing that conflicts is handed back and the base never moves" "$r" 1 still
    detail_is "...naming the conflict" "$r" "^eject: rebase conflict onto trunk"
}

case_recorded_gate_suite_deleted() {
    local r; r="$(mkrepo recordedsuite)"
    forbidden_jkb
    git -C "$r" checkout -qb feat; git -C "$r" rm -q scripts/tests/s5.test.sh
    echo x >>"$r/f"; git -C "$r" commit -qam "work, and one suite fewer"
    git -C "$r" checkout -q trunk
    recorded_check "a recorded landing that deletes a suite ejects at the count" "$r" 2 still
    [ ! -s "$r.gate" ] && ok "...running nothing" || fail "queue: recorded suite" "$(cat "$r.gate")"
    detail_is "...and its eject names the suite floor" "$r" \
        "^eject: the recorded gate failed at the shell-suite floor after " "gate: found 4 shell suite(s)"
}

run_cases case_fast_gate case_fast_gate_suite_deleted case_staging_red case_gate_usage case_lock_busy case_lock_released_on_kill case_no_flock case_no_tmp_paths case_disk case_pool_affinity \
          case_signalled case_land case_claude_code_worktree case_unapproved case_moved_after_approval \
          case_caller_records case_caller_controls_do_not_reach_the_gate case_caller_graft_line_precedes_the_gate case_ui_gate case_ui_gate_missing case_caller_moved_head case_caller_half case_red_gate case_red_suite case_eject_under_each_awk case_eject_parser_fails_loudly case_hung_test case_nothing_ahead case_empty_work \
          case_conflict case_phantom case_parity case_parity_ff case_dirty_tracked case_untracked_collision \
          case_untracked_rename_collision case_untracked_prefix_collision \
          case_multi_author case_no_git_identity case_base_unswitchable \
          case_already_landed case_wedged case_already_merged \
          case_tag_like_branch case_tag_like_ancestor_branch case_tag_like_base \
          case_tag_like_base_suite_floor case_tag_like_base_orphan \
          case_fetch_offline case_fetch_unreachable case_fetch_candidate_fails case_fetch_network_lost \
          case_fetch_retried case_fetch_not_outside_caller \
          case_command_gate case_command_gate_root case_command_gate_eject case_command_gate_script_changed case_none_gate \
          case_kind_needs_caller case_fetched_skips_crates \
          case_recorded_gate_needs_caller case_recorded_gate case_recorded_gate_conflict \
          case_recorded_gate_suite_deleted

finish
