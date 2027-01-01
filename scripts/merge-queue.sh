#!/usr/bin/env bash
# Deterministic merge-queue step (design D27.6): integrate ONE reviewer-approved branch
# into the base feature branch by replaying its commits onto the base (a rebase built in the
# object database, see step 1) + fast-forward (linear history, no merge commit, no branch-name
# artifact), then run the gate. NO agent, NO reasoning — a merge train.
#
#   ./scripts/merge-queue.sh [--gate fast|full|recorded] <branch> <base> <worktree>
#
# --gate (default `full`) chooses the gate step 2 runs on the graft: `full` is the build, every test,
# every shell suite and the ui half; `fast` is `check.sh --fast --base <the pre-graft base tip>` (this
# landing's own diff) plus the shell-suite floor COUNT, with the full set left to CI on the staging
# branch (the session toggle's `ci` gate). Only a session the operator set to `ci`, or the operator,
# lands on `fast`: jkb's land runner passes the tier jkb wrote at admission, and on the run-request path
# `jkb task landed --check --gate fast` refuses a fast landing onto a staging branch whose CI is red
# (exit 9 below) however this argv was written.
#
# `recorded` runs no build or test: jkb admitted it on a recorded, passing fast-tier run of exactly the
# approved head, whose base the land gate checked. The queue grafts, counts the shell-suite floor and
# fast-forwards. It is honoured only with `MQ_RECORDS=caller`.
#
# Run inside the integration worktree (checked out to <base>). Exit codes:
#   0  landed  — either <base> was fast-forwarded onto the gated commit, or <base> already had
#               every byte the branch adds (its commits dropped as empty, or empty to begin
#               with) and is reported as such. BOTH arms call `jkb task landed`, because in
#               both the content the tasks asked for is in <base>.
#   1  eject   — the implementer's to fix: a conflict replaying the branch onto <base>, or a
#               branch that DIVERGED from <base> and still changes nothing against it, however
#               many commits it carries. Both are handed back.
#   2  eject   — gate failed on the integrated result; <base> never moved.
#   3  error   — setup problem: a worktree or branch the queue cannot use (including a worktree
#               with tracked changes, or an untracked file the graft would overwrite), a graft git
#               could not build, a branch with no common ancestor with <base> at all, or (in the dev
#               container) too little free disk to build, or a build pool the guard refuses
#               (`stall: not enough disk to gate …`). Nothing changed.
#   5  stall   — <branch> is already an ancestor of <base>, and the graph cannot say whether an
#               earlier entry landed its work or it was never committed to. A person decides.
#   6  stall   — no reviewer approved <branch>'s head: `jkb task landed --check` found no clean
#               review round recorded against exactly that commit on the branch's tasks (and no
#               operator waiver of it). Asked BEFORE anything moves, because the landing is
#               recorded only after the graft, and a refusal then would leave unapproved work on
#               <base> with its tasks open. Who may RECORD the landing is not asked: where only the
#               operator lands, the queue grafts and the operator records it afterwards. Not an
#               eject: the implementer has nothing to fix, and the reviewer's verdict is what is
#               missing — a person (or the coordinator's next review pass) supplies it. When jkb runs
#               the queue (`MQ_APPROVED_HEAD`, below), the same stall says the branch's head moved
#               after jkb admitted the landing.
#   4  stall   — this worktree needs a human. Three arms reach it, and they do NOT all mean the
#               graft passed, so every message says which: (a) the gate passed but <base> could
#               not be checked out again, (b) the gate passed but the fast-forward was refused,
#               (c) THE GATE FAILED and the worktree could not be returned to <base>, leaving it
#               detached at an UNGATED commit. An operator told "the graft passed" in case (c)
#               would fast-forward <base> onto commits that failed — the ungated landing this
#               file's reorder exists to prevent — so the distinction is in the text, not only
#               here. Not the implementer's problem in any of the three, which is why it is not
#               1: the swarm hands 1 back as "rebase and fix your branch".
#   8  stall   — the gate could not run its ui half HERE: `scripts/ui-gate.sh` refused with its exit 3
#               ("cannot run here" — no display, no Electron or one other than the lockfile's, the wrong
#               pnpm). The worktree is returned to <base> as on an eject, and nothing moved. Not an
#               eject: the implementer has nothing to fix; a stale image or a missing display is a
#               person's. The message is ui-gate's own reason.
#   9  stall   — the staging branch's CI is red and this is a `fast` landing: `jkb task landed --check
#               --gate fast` refused it (its exit 4), before anything moved. Fast landings onto <base>
#               are paused until CI is green again or the operator waives the failure; the fix lands
#               with `--gate full`. Not an eject: this branch did not break CI.
#   7  stall   — another merge-queue run holds this repository's queue: one landing at a time, held by
#               a lock (`flock`, below) rather than by the caller remembering not to file two. Nothing
#               was read or moved. Not an eject: the implementer has nothing to fix; the branch is
#               filed again once the holder's result arrives. The run REFUSES rather than waits: a
#               waiting run holds a run-request slot, and its timeout would race the holder's gate.
#   10 stall   — the gate could not reach crates.io to fetch the graft's crates (only when jkb runs the
#               queue, `MQ_RECORDS=caller`: `_fetch_crates`, below). The offline fetch from the land
#               area's cache missed, and index.crates.io or static.crates.io did not accept a
#               connection, before or after the bounded network fetch. The worktree is returned to
#               <base> and nothing was judged: not an eject, the candidate is not blamed. jkb's land
#               gate reads it as a refusal (its 125), in its own words.
#
# THE GATE A LAND PROFILE NAMES (the "land any stack" design), honoured only when jkb runs the queue
# (`MQ_RECORDS=caller`; set without it, a usage error, exit 3). jkb's land gate sets them from the
# repository's stored land profile; with none of them set the gate is jkb's own, exactly as below.
#   MQ_KIND=command  the repository's stored gate replaces the fast and the full gate alike (a
#                    repository has one gate): step `prepare` (`bundle install --local` in each
#                    `MQ_PREPARE` directory, offline against the gems the fetch jail downloaded), then
#                    step `check`, `bash -c "$MQ_GATE_CMD"` in the work tree. A failure is an eject
#                    (2) at the step that failed.
#   MQ_KIND=none     no gate at all: the graft lands deliberately UNVERIFIED, as the operator's
#                    profile says, and the landed line says so.
#   MQ_FETCHED=1     the land gate's fetch jail already filled the caches: `_fetch_crates` is skipped.
#
# THIS LIST IS THE CONTRACT, and `queue_outcome` below is its ONE classification: on every exit the
# script prints `merge-queue: <landed|eject|stall> (exit <n>)` as its LAST line (or, killed or ended
# without deciding, `merge-queue: stall: <why>`), and the swarm's
# coordinator acts on that word, never on the code. A code the function does not know stalls rather
# than being sorted into the nearest bucket. Adding a code here means adding an arm there — the
# mistake made once already, when 4 was added to this header and its consumer still enumerated
# 0/1/2/3 and asked an agent to guess. The classification lived in the swarm's workflow script
# (`classifyMerge`) until coordinator sessions replaced it; a coordinator that is itself a model,
# reading raw codes, would be that same guess, so the script names its own outcome.
#
# THE GATE RUNS BEFORE <base> MOVES, which is why 2 no longer says "reset to pre-graft": there is
# nothing to reset. It used to fast-forward first and roll back on red, and the window between
# those was minutes — long enough for a concurrent implementer, told to cut from the integration
# branch, to branch from commits that had passed nothing and carry them back in under its own
# name.
#
# Because the gate runs against the LIVE base tip, a branch green in isolation can still
# fail once an earlier queue entry landed — exactly the semantic/textual conflict the
# serial one-at-a-time queue exists to catch. The fix is the implementer rebasing on the
# new base, never a merger reconciling blind.
set -uo pipefail

# THE CALLER'S REPOSITORY SELECTION, DROPPED ONCE, BEFORE ANY GIT RUNS. This script is spawned by
# the swarm as `cd $INTEGRATION_WT && ./scripts/merge-queue.sh …`, inheriting the developer's
# environment whole, and every git call below is BARE — no `-C`, no `--git-dir`. An exported
# `GIT_WORK_TREE` outranks the working directory, so the `git switch` below checks the base branch
# out over whatever that variable names — and when this file still rolled the base back, the two
# `git reset --hard "$PRE"` calls it carried then forced that tree to a commit.
#
# Measured on git 2.51.1, from inside a real repository with `GIT_WORK_TREE=<victim>` exported:
# `git switch feature` wrote the repository's tracked files INTO <victim>, and `git reset --hard`
# replaced a file there whose name collided with a tracked one — "MY UNSAVED WORK" became the
# repository's content, silently. That is somebody's home directory under the
# `export GIT_WORK_TREE=$HOME` dotfiles recipe this whole cluster (D46) exists for.
#
# ONCE, AT THE TOP, rather than `-C` on each of the call sites below (fourteen when this was
# written, counted, not estimated — it read "nine" for a round; the graft's plumbing added a dozen
# more since): a rule every call site has to remember is the defect this repository keeps
# rediscovering, and the next git call added below does not have to remember this one. The six names are `gitrepo::REPO_SELECTION_VARS` — which
# repository, and which parts of one — kept in step with it by
# `dev-scripts.test.sh`'s case6, which reads the six names out of `REPO_SELECTION_VARS` itself.
# (Not `git-hooks.test.sh`'s bare-git scan, which this line used to name: that one reads only
# `scripts/lib.sh` and knows nothing about variable NAMES — it checks that calls go through the
# wrapper, not what the wrapper strips.)
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR \
      GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES

# This script's own directory, resolved before the `cd` below: cargo-pool.sh is its sibling.
_here="$(cd "$(dirname "$0")" 2>/dev/null && pwd -P)" || _here=""

# THE TEST STEP'S RUNNER: `merge-queue.sh --run-test-binary <limit> <quiet> <test binary> [args…]`,
# which the gate below hands cargo as the target runner, so cargo starts every test binary through
# it. ONE HUNG TEST USED TO HOLD THE QUEUE: a test joining a thread that never ended kept the gate's
# test step, and with it this repository's queue lock, for half an hour, every landing behind it
# stalling on exit 7, until the operator found the pid by hand and killed it.
#
# A HANG IS DETECTED, NOT ONLY TIMED OUT. A slow binary that keeps printing is working; a silent one
# whose test libtest has already reported as "running for over 60 seconds" is not. So the runner
# watches the binary's output: once a test has that line and has not finished, and the output then
# stays silent for <quiet> seconds, it is a hang. The runner prints the binary's process group (the
# record of what was stuck), stops that group (TERM, then KILL), and prints
# `merge-queue: test hung: <binary> <test>…` for the eject line to read. <limit> is a backstop on the
# whole binary, for a hang libtest never named: `timeout` enforces it, and prints
# `merge-queue: test binary timed out after <limit>s: <binary>`.
#
# ONLY THE GATE'S OWN PROCESSES ARE STOPPED, never anything matched by name: `timeout` puts itself
# and the binary in a new process group, and that group, the one this runner started, is what is
# signalled. The output goes to a file and is copied on to cargo's as it grows, so a person reading
# the gate's log still sees it live. This is this file and not a sibling script, because jkb's land
# gate runs its own copy of this file alone (`MQ_RECORDS=caller`, below), with no scripts beside it.
#
# THE RUNNER IS FOR THE TEST BINARY, NOT FOR WHAT IT STARTS. Cargo hands a test binary its own
# environment, runner variables included, and a test that spawns a built binary through
# `assert_cmd`'s `cargo_bin` reads `CARGO_TARGET_<triple>_RUNNER` and wraps that binary in the
# runner too: its stderr merged into stdout, its stdin /dev/null, a second added — about 127 of
# jkb-cli's integration tests failed so. So every such variable is unset here, by name pattern
# rather than a list of triples, before the binary starts.
#
# DOCTESTS GO THROUGH THE RUNNER TOO (measured on this toolchain: rustdoc honours the target
# runner), but the hang detector cannot see them: rustdoc's own harness prints the "running for
# over 60 seconds" line on its own output, never on the doctest binary's, which is all this runner
# reads. So a hung doctest is stopped only by the <limit> backstop, never by the quiet detector.
if [ "${1:-}" = --run-test-binary ]; then
  _limit="$2"; _quiet="$3"; shift 3
  while IFS= read -r _v; do
    unset "$_v"
  done < <(compgen -v | grep -E '^CARGO_TARGET_[A-Z0-9_]+_RUNNER$')
  # No file to watch through is no reason to fail the candidate: the binary runs unwatched.
  _out="$(mktemp 2>/dev/null)" || exec "$@"
  _t0="$(date +%s)"
  timeout -k 10 "$_limit" "$@" >"$_out" 2>&1 &
  _pid=$!
  _stop() { kill -TERM -- "-$_pid" 2>/dev/null; sleep 2; kill -KILL -- "-$_pid" 2>/dev/null; }
  trap '_stop; rm -f "$_out"; exit 143' TERM INT HUP
  _sent=0; _quiet_since="$_t0"; _hung=""
  # _flush — copy what the binary wrote since the last call on to cargo's output.
  _flush() {
    local size; size="$(wc -c <"$_out" | tr -d ' ')"
    if [ "$size" -gt "$_sent" ]; then
      tail -c +"$(( _sent + 1 ))" "$_out" | head -c "$(( size - _sent ))"
      _sent="$size"; _quiet_since="$(date +%s)"
    fi
  }
  # _stuck — the tests libtest said had run over a minute and that have not finished.
  _stuck() {
    local t
    sed -n 's/^test \(.*\) has been running for over 60 seconds$/\1/p' "$_out" | while IFS= read -r t; do
      grep -qF "test $t ... " "$_out" || printf ' %s' "$t"
    done
  }
  while kill -0 "$_pid" 2>/dev/null; do
    sleep 1
    _flush
    if [ $(( $(date +%s) - _quiet_since )) -ge "$_quiet" ]; then
      _hung="$(_stuck)"
      if [ -n "$_hung" ]; then
        echo "merge-queue: the test binary's processes when it was stopped:" >&2
        ps -eo pid,ppid,pgid,etime,args 2>/dev/null | awk -v g="$_pid" 'NR == 1 || $3 == g' >&2
        _stop
        break
      fi
    fi
  done
  wait "$_pid"
  _rc=$?
  _flush
  rm -f "$_out"
  if [ -n "$_hung" ]; then
    echo "merge-queue: test hung: $1$_hung" >&2
    exit 125
  fi
  # 124 is timeout's TERM, 137 its KILL; a binary that died of either on its own, early, is not a
  # timeout, so the elapsed time decides.
  if { [ "$_rc" -eq 124 ] || [ "$_rc" -eq 137 ]; } && [ $(( $(date +%s) - _t0 )) -ge "$_limit" ]; then
    echo "merge-queue: test binary timed out after ${_limit}s: $1" >&2
  fi
  exit "$_rc"
fi

# Every `scripts/tests/*.test.sh`, derived rather than listed: a suite added to that directory and
# not to a hand-written list here would be a guard the queue silently does not run.
# _suite_floor <ref> — how many shell suites the given commit carries. The number the gate must
# still find, read from the tree rather than written down here.
#
# A LITERAL FLOOR ROTS. This was `4` with a comment explaining that four was "low enough that
# ordinary churn does not trip it": true when there were five suites, and quietly weaker with
# every suite added since — by the time there are nine, a branch may delete five and still pass.
# The base's own count is the number that cannot drift, and it says the right thing in both
# directions: adding suites is fine, deleting one is a decision somebody has to make deliberately
# rather than a number nobody re-reads.
# ONE QUESTION, ASKED THE SAME WAY IN BOTH PLACES. This counted recursively (`ls-tree -r`) while
# the runner below uses the flat glob `./scripts/tests/*.test.sh`, so a single suite added in a
# SUBDIRECTORY raised the floor by one that the runner could never reach — and every branch queued
# after it would eject on a gate that was working correctly. Anchored to the flat directory, which
# is the set the runner actually runs.
_suite_floor() {
    git ls-tree -r --name-only "$1" -- scripts/tests 2>/dev/null \
        | grep -cE '^scripts/tests/[^/]+\.test\.sh$' || true
}

# _graft <onto> <head> — replay <head>'s commits onto <onto> in the object database, and print the
# new tip. Nothing here reads or writes the worktree or the index: every step is `merge-tree`,
# which reads objects, and `commit-tree`, which writes them. Step 1 below says why.
#
#   exit 0  stdout is the new tip (== <onto> when every commit dropped as empty)
#   exit 1  a real conflict; stdout is `<short sha> <subject>: <first conflicted path>`, and
#           merge-tree's own report of it is in $LOGS/graft.log
#   exit 3  git could not do it; stdout is git's first line
#
# THE COMMIT LIST IS THE ONE `git rebase` REPLAYS: the commits on <head>'s side only, merges
# flattened (`--no-merges`), and a commit whose patch <onto> already carries skipped
# (`--cherry-pick`) -- rebase's default without `--reapply-cherry-picks` or `--rebase-merges`.
#
# A COMMIT ALREADY ON THE TIP IS REUSED, as rebase's fast-forward reuses it (below).
#
# THE EMPTY-COMMIT RULE IS REBASE'S, EXACTLY: a commit that STARTED empty is kept, and one that
# BECOMES empty against <onto> is dropped. The entry checks and the tree check after the gate both
# rest on that asymmetry ("rebase drops what BECOMES empty, not what starts empty"), and
# merge-queue.test.sh's case_parity holds this function to git's own rebase on the same inputs.
#
# THE COMMITS ARE UNREACHABLE until step 3 fast-forwards onto them, so a run killed in here leaves
# nothing behind. A kill mid-`git rebase` left `.git/rebase-merge` in the worktree and wedged the
# next run.
#
# Author name, email and date are the original's, and the message bytes are carried verbatim
# (commit-tree does no stripspace). The author is the raw one, never mailmapped. A commit's
# `encoding` header is not carried: this repository's commits are UTF-8, and case_parity compares
# the message bytes.
#
# THE COMMITTER OF EVERY REWRITTEN COMMIT IS THE QUEUE, set explicitly as GRAFT_COMMITTER_*: never
# whoever runs it, read from their git config. The dev container once had no `user.name`/`user.email`,
# so commit-tree refused with "Committer identity unknown" and every landing that needed a rewrite
# stalled with exit 3, while fast-forward landings (which write no commit) passed. The kit now sets
# the operator's identity in there (.container/lib.sh's dc_apply_git_identity), and with no kit file
# it still has none and refuses (user.useConfigOnly). Either way this stays explicit, for a reason
# that does not depend on the container: the identity is the land runner's (`jkb-land-trust`'s `jail::COMMITTER`), so a landing records the same committer
# whichever of the two wrote it. merge-queue.test.sh's case_no_git_identity holds it.
GRAFT_COMMITTER_NAME="jkb merge-queue"
GRAFT_COMMITTER_EMAIL="merge-queue@jkb.invalid"
_graft() {
    local onto="$1" head="$2" list c tip tree rc out raw author
    list="$(git rev-list --reverse --topo-order --no-merges --right-only --cherry-pick \
                "$onto...$head" 2>&1)" || { sed -n 1p <<<"$list"; return 3; }
    tip="$(git rev-parse --verify --quiet "$onto^{commit}")" || { echo "cannot resolve $onto"; return 3; }
    for c in $list; do
        # ALREADY ON THE TIP: reused, not rewritten. Rebase fast-forwards a pick whose parent is
        # the current tip (without `--force-rebase`), so a branch cut from the base tip lands as
        # its own commits -- same ids, committer and signature -- and stays an ancestor of <base>.
        # Rewriting it would land a copy. Measured on git 2.51.1 against the rebase this replaced:
        # a branch cut from the base tip landed with its original committer, and without this arm
        # the graft landed it with the queue's. merge-queue.test.sh's case_parity_ff holds it.
        if [ "$(git rev-parse "$c~1" 2>&1)" = "$tip" ]; then
            tip="$c"; continue
        fi
        if [ "$(git rev-parse "$c^{tree}" 2>&1)" = "$(git rev-parse "$c~1^{tree}" 2>&1)" ]; then
            # Started empty: kept, on <tip>'s tree, as rebase keeps it.
            tree="$(git rev-parse "$tip^{tree}" 2>&1)" || { sed -n 1p <<<"$tree"; return 3; }
        else
            out="$(git merge-tree --write-tree --name-only --merge-base "$c~1" "$tip" "$c" 2>&1)"
            rc=$?
            case "$rc" in
                0) tree="$(sed -n 1p <<<"$out")" ;;
                1)
                    { printf 'conflict replaying %s\n' "$(git log -1 --format='%h %s' "$c")"
                      printf '%s\n' "$out"; } >"$LOGS/graft.log"
                    printf '%s: %s\n' "$(git log -1 --format='%h %s' "$c")" "$(sed -n 2p <<<"$out")"
                    return 1 ;;
                *) sed -n 1p <<<"$out"; return 3 ;;
            esac
            # Became empty: dropped, as rebase drops it.
            [ "$tree" = "$(git rev-parse "$tip^{tree}")" ] && continue
        fi
        # The author is read off the commit object's own `author` line -- `NAME <EMAIL> SECONDS TZ`,
        # where git forbids `<` and `>` in the name -- rather than through `git log`'s formatting,
        # which config (mailmap, `log.showSignature`) can reach.
        # The date goes in as `@SECONDS TZ`: bare, commit-tree refuses an epoch before 1973 as an
        # unparseable date (measured, review round 1).
        raw="$(git cat-file commit "$c" 2>&1)" || { sed -n 1p <<<"$raw"; return 3; }
        author="$(sed -n '1,/^$/s/^author //p' <<<"$raw")"
        # The MESSAGE is piped straight from the object, never through a variable: `$( )` strips
        # trailing newlines, and the bytes are meant to arrive verbatim.
        out="$(git cat-file commit "$c" | sed '1,/^$/d' \
            | GIT_AUTHOR_NAME="${author%% <*}" \
              GIT_AUTHOR_EMAIL="$(sed 's/^[^<]*<\([^>]*\)>.*$/\1/' <<<"$author")" \
              GIT_AUTHOR_DATE="@${author##*> }" \
              GIT_COMMITTER_NAME="$GRAFT_COMMITTER_NAME" \
              GIT_COMMITTER_EMAIL="$GRAFT_COMMITTER_EMAIL" \
              git commit-tree "$tree" -p "$tip" -F - 2>&1)" || { sed -n 1p <<<"$out"; return 3; }
        tip="$out"
    done
    printf '%s\n' "$tip"
}

# _shell_suites_pass <floor> — run every shell suite, and refuse if fewer than <floor> were found.
#
# The floor is an ARGUMENT so this function can be driven by a test against a planted directory;
# it had none, which is what made the whole shell half of the gate revertible without reddening
# anything in the repo. `dev-scripts.test.sh`'s case9 now holds it.
#
# THE SUITES RUN AT ONCE, as lib.sh's run_shell_tests runs them for check.sh and CI: each makes its
# own `mktemp -d` work directory and HOME, so they are independent, and one after another was most of
# the gate's non-cargo time (measured 2026-12-03: 88 s serial, 23 s parallel). A copy of that runner,
# not a call to it: this script runs from a copy outside the repository too, so it reads no sibling
# beyond cargo-pool.sh. The same rules: started by `xargs -P`, never `&` (a shell without job control
# starts `&` children with SIGINT ignored, beyond their power to undo, which broke
# app-install.test.sh's Ctrl-C case); every suite runs whatever another does; each one's output is
# printed whole, in glob order, once all have exited; a missing status is a failure. No stdin.
_shell_suites_pass() {
    local floor="$1" t rc=0 n=0 i st logs suites=()
    for t in ./scripts/tests/*.test.sh; do
        [ -f "$t" ] || continue
        suites+=("$t")
    done
    n="${#suites[@]}"
    if [ "$n" -gt 0 ]; then
        logs="$(mktemp -d)" || { echo "gate: mktemp -d failed, so no shell suite ran" >&2; return 1; }
        i=0
        for t in "${suites[@]}"; do
            printf '%s\0%s\0' "$i" "$t"
            i=$((i + 1))
        done | xargs -0 -n 2 -P "$n" bash -c \
            'bash "$2" </dev/null >"$0/$1.out" 2>&1; echo "$?" >"$0/$1.rc"' "$logs" || true
        i=0
        for t in "${suites[@]}"; do
            st="$(cat "$logs/$i.rc" 2>/dev/null)" || st="never ran"
            echo "--- $t"
            cat "$logs/$i.out" 2>/dev/null || true
            if [ "$st" != 0 ]; then
                echo "gate: shell suite $t failed (exit $st)" >&2
                rc=1
            fi
            i=$((i + 1))
        done
        rm -rf "$logs"
    fi
    # AN EMPTY GLOB IS NOT A PASS. Deriving the list from the directory means a branch that moves,
    # renames or deletes `scripts/tests/` silently restores the cargo-only gate this half exists
    # to replace — and it would do it by landing, which is the one moment nobody is watching.
    if [ "$n" -lt "$floor" ]; then
        echo "gate: found $n shell suite(s) under scripts/tests; ${BASE:-the base} carries $floor." >&2
        echo "      Suites were moved or deleted, so this half of the gate checked less than the" >&2
        echo "      base already guarantees. THE QUEUE WILL NOT LAND A SUITE DELETION: the floor is" >&2
        echo "      read from the base, so a branch that removes one can never satisfy it, and" >&2
        echo "      'land the deletion on its own' — which this message used to advise — hits the" >&2
        echo "      identical comparison. Removing a suite is an operator action, outside the queue." >&2
        return 1
    fi
    return "$rc"
}

# The gate tier, before the positionals. A usage error prints no outcome line (the coordinator reads
# that as a stall), and exits 2 before the trap below exists.
GATE=full
if [ "${1:-}" = --gate ]; then
  case "${2:-}" in
    fast | full | recorded) GATE="$2"; shift 2 ;;
    *) echo "usage: merge-queue.sh [--gate fast|full|recorded] <branch> <base> <worktree> (got --gate '${2:-}')" >&2
       exit 2 ;;
  esac
fi
BRANCH="${1:?usage: merge-queue.sh [--gate fast|full|recorded] <branch> <base> <worktree>}"
BASE="${2:?missing <base>}"
WT="${3:?missing <worktree>}"

# BOTH NAMES ARE LOCAL BRANCHES, AND EVERY READ SAYS SO. A bare name is resolved by git's DWIM
# order, which tries `refs/tags/<name>` BEFORE `refs/heads/<name>`: measured on git 2.51.1, with a
# branch and a tag both named `trunk`, `git rev-parse --verify trunk` answers the TAG's commit (with
# an "ambiguous" warning this script discards), and `merge-base`, `diff`, `rebase` and `ls-tree`
# resolve the same way (`checkout --detach` alone prefers the branch). So a tag named like the work
# branch answered the entry checks in the branch's place — a stale tag at an old base commit
# stalled real work as "already an ancestor", and a diverged tag on a merged branch let it through
# to a no-op graft reported as `landed:` — and a tag named like the base was what the branch was
# rebased onto and the suite floor read from, while `git switch`, which takes only branches, put
# the real base back. The Rust twin `gitrepo::graft` qualifies the same two names the same way.
#
# Neither argument can legitimately be anything but a local branch: the one caller (the swarm
# coordinator's template in `workflow/agents.json`) passes its group branch and its local
# integration branch, and `git switch "$BASE"` below already refuses a tag, a remote-tracking ref
# or a bare commit. So these are the only spellings any READ uses. `git switch` keeps the bare name
# (measured: it rejects `refs/heads/<name>` with "a branch is expected", and never picks a tag),
# and so do the messages and `jkb task landed`, which key on the branch NAME.
BRANCH_REF="refs/heads/$BRANCH"
BASE_REF="refs/heads/$BASE"

# The one reading of the codes above. Set after the arguments are read, so a usage error prints no
# outcome line — which the coordinator treats as a stall, the same as an unknown code.
queue_outcome() {
  case "$1" in
    0) echo landed ;;
    1 | 2) echo eject ;;
    3 | 4 | 5 | 6 | 7 | 8 | 9 | 10) echo stall ;;
    *) echo "stall: unknown exit $1" ;;
  esac
}
# AN OUTCOME IS ONLY WHAT THE SCRIPT DECIDED. Bash runs the EXIT trap on a fatal signal with `$?`
# still holding the last command's status — measured: TERM, PIPE, ALRM and USR1 mid-gate each printed
# `merge-queue: landed (exit 0)` while the base never moved. So every deliberate exit goes through
# `finish`, which records its code, and an exit that did not is a stall whatever `$?` says.
#
# The signals a person or a timeout sends are still trapped by name, for two reasons: bash runs a
# trapped signal's handler only once the foreground command returns, so the gate finishes instead of
# being orphaned in the worktree the next run will check out (measured: untrapped, the script died at
# once and its gate ran on), and the stall can name the signal. Any other signal ends it at once,
# still as a stall.
DECIDED=""
SIGNAL=""
finish() { DECIDED="$1"; exit "$1"; }
trap 'SIGNAL=HUP; exit 129' HUP
trap 'SIGNAL=INT; exit 130' INT
trap 'SIGNAL=TERM; exit 143' TERM
trap 'rc=$?
if [ -z "$SIGNAL" ] && [ "$DECIDED" = "$rc" ]; then
  echo "merge-queue: $(queue_outcome "$rc") (exit $rc)"
elif [ -n "$SIGNAL" ]; then
  echo "merge-queue: stall: killed by $SIGNAL, after the step it was running finished — check \`git -C $WT status\` and \`git log -1 $BASE_REF\` before anything else: $BASE may already have advanced (owing \`jkb task landed\`), or this worktree may be detached at a commit the gate never passed; never fast-forward onto that"
else
  echo "merge-queue: stall: ended without an outcome"
fi' EXIT

# WHICH jkb, AND WHICH STORE. This script writes to the knowledge base (step 3 records the
# landing), and a swarm run can be configured with its own binary (`cfg.jkb`) and its own database
# (`cfg.db`). A bare `jkb` resolves neither: the landing event would be written into the user's
# PRODUCTION store under a `(repo, branch)` key nothing there asks about, while every task in the
# run's own database silently got none.
#
# Taken from the environment rather than as a fourth positional argument, so the caller sets it
# once for the whole invocation and `jkb`'s own `$JKB_DB` fallback does the rest -- there is no
# `--db` to thread through, and no second place for a future jkb call in this script to forget.
: "${JKB:=jkb}"

# WHEN jkb ITSELF RUNS THE QUEUE (`staging.land`, the "landing on a staging branch" design), it has
# already asked both questions this script otherwise asks jkb, and the jail it runs in holds no
# credential to ask with: `MQ_APPROVED_HEAD=<sha>` is the head jkb admitted (a reviewer's clean last
# round of exactly it), and `MQ_RECORDS=caller` says jkb records the landing itself, from the graft
# line printed before the gate (step 2) and the exit status. HONOURED ONLY TOGETHER: one without the other is a usage error, because half of it
# would either skip the approval with nobody recording, or record nothing with nobody approving.
# Without either, this script behaves exactly as it always has.
APPROVED="${MQ_APPROVED_HEAD:-}"
RECORDS="${MQ_RECORDS:-}"
if [ -n "$APPROVED" ] || [ -n "$RECORDS" ]; then
  if [ -z "$APPROVED" ] || [ "$RECORDS" != caller ]; then
    echo "error: MQ_APPROVED_HEAD=<sha> and MQ_RECORDS=caller are honoured only together (got MQ_APPROVED_HEAD='$APPROVED' MQ_RECORDS='$RECORDS')"
    finish 3
  fi
  case "$APPROVED" in
    *[!0-9a-f]*) echo "error: MQ_APPROVED_HEAD is not a full lower-case commit id"; finish 3 ;;
  esac
  [ "${#APPROVED}" -eq 40 ] || [ "${#APPROVED}" -eq 64 ] \
    || { echo "error: MQ_APPROVED_HEAD is not a full lower-case commit id"; finish 3; }
fi
# A LAND PROFILE'S GATE (the header above): honoured only with `MQ_RECORDS=caller`, the jail's.
KIND="${MQ_KIND:-}"
GATE_CMD="${MQ_GATE_CMD:-}"
PREPARE="${MQ_PREPARE:-}"
FETCHED="${MQ_FETCHED:-}"
if [ -n "$KIND" ] || [ -n "$GATE_CMD" ] || [ -n "$PREPARE" ] || [ -n "$FETCHED" ]; then
  if [ "$RECORDS" != caller ]; then
    echo "error: MQ_KIND, MQ_GATE_CMD, MQ_PREPARE and MQ_FETCHED are honoured only with MQ_RECORDS=caller (got MQ_KIND='$KIND' MQ_RECORDS='$RECORDS')"
    finish 3
  fi
  case "$KIND" in
    command) [ -n "$GATE_CMD" ] || { echo "error: MQ_KIND=command needs MQ_GATE_CMD, the stored gate"; finish 3; } ;;
    none) [ -z "$GATE_CMD$PREPARE" ] || { echo "error: MQ_KIND=none runs no gate, so it takes no MQ_GATE_CMD or MQ_PREPARE"; finish 3; } ;;
    '') [ -z "$GATE_CMD$PREPARE" ] || { echo "error: MQ_GATE_CMD and MQ_PREPARE need MQ_KIND=command"; finish 3; } ;;
    *) echo "error: MQ_KIND is command or none (got '$KIND')"; finish 3 ;;
  esac
  case "$FETCHED" in '' | 1) ;; *) echo "error: MQ_FETCHED is 1 or unset (got '$FETCHED')"; finish 3 ;; esac
  case "$GATE_CMD" in *$'\n'* | *$'\r'*) echo "error: MQ_GATE_CMD is not one line"; finish 3 ;; esac
  IFS=',' read -ra _PREPARE_DIRS <<<"$PREPARE"
  for _p in ${_PREPARE_DIRS[@]+"${_PREPARE_DIRS[@]}"}; do
    case "$_p" in
      bundler:*) ;;
      *) echo "error: MQ_PREPARE names \`$_p\`, not \`bundler:<dir>\`"; finish 3 ;;
    esac
    case "${_p#bundler:}" in
      .) ;; # the repository's root: its one spelling (`./`, `./x`, `x/.` stay refused)
      '' | /* | -* | *..* | *//* | */ | ./* | */./* | */. | *[!A-Za-z0-9._/-]*)
        echo "error: MQ_PREPARE's directory \`${_p#bundler:}\` is not a plain relative path"; finish 3 ;;
    esac
  done
fi
[ "$GATE" = recorded ] && { [ "$RECORDS" = caller ] && [ -z "$KIND" ] || { echo "error: --gate recorded is honoured only when jkb runs the queue (MQ_RECORDS=caller) with jkb's own profile"; finish 3; }; }
# THE TEST STEP'S TWO LIMITS, in seconds (the runner above). MQ_TEST_QUIET: how long a binary with a
# test libtest has reported as running over a minute may then stay silent before it is a hang; a
# passing run prints every few seconds, so five minutes of silence after that line is not slowness.
# MQ_TEST_TIMEOUT: the backstop on one whole binary, for a hang libtest never names. The longest
# binary takes a minute or two on a loaded machine (the jkb binary's 529 unit tests, 2026-12-20).
TEST_QUIET="${MQ_TEST_QUIET:-300}"
TEST_LIMIT="${MQ_TEST_TIMEOUT:-1800}"
for _v in "MQ_TEST_QUIET=$TEST_QUIET" "MQ_TEST_TIMEOUT=$TEST_LIMIT"; do
  case "${_v#*=}" in
    '' | *[!0-9]* | 0) echo "error: ${_v%%=*} is not a whole number of seconds above 0 (got '${_v#*=}')"; finish 3 ;;
  esac
done
# The pauses between the crates fetch's network tries (`_fetch_crates`, below), read here with the
# other controls so the scrub after them can drop the variable.
FETCH_PAUSES="${MQ_FETCH_PAUSES:-10 30}"
# THIS RUN'S CONTROLS ARE THIS RUN'S, NOT THE GATE'S. Every one is read above, so none is needed in
# the environment again, and anything left exported reaches everything the gate starts: the build,
# the tests and every shell suite. The land gate's jail sets MQ_APPROVED_HEAD (the head jkb admitted),
# MQ_RECORDS=caller and JKB=/bin/false for THIS script, and merge-queue.test.sh's inner queues then
# read them as their own: every one stalled on "feat's head moved after admission (jkb admitted
# <the real landing's head>)", 135 failures in one land gate (2026-12-23), while the same suite was
# green in a queue run with none of them set. ci-bisect.sh honours $JKB too, so its suite's stubbed
# jkb was passed over for /bin/false. So the controls are unset, and $JKB, which this script still
# calls, stays a variable of this shell and is no longer exported.
unset MQ_APPROVED_HEAD MQ_RECORDS MQ_TEST_QUIET MQ_TEST_TIMEOUT MQ_FETCH_PAUSES \
  MQ_KIND MQ_GATE_CMD MQ_PREPARE MQ_FETCHED
export -n JKB
# _TEST_ENV — the target-runner variables the candidate's `test.sh` runs with, so cargo starts its
# test binaries through the runner above. Every triple the dev container, the land gate's jail and a
# Mac build for gets the variable, since setting one for a triple cargo is not building for does
# nothing. Without `timeout`, or with this file at a path cargo would split (it splits a runner on
# whitespace), there are none and the step runs unwatched, as it always did. Handed to `env`, never
# exported here: nothing else the gate runs is started through the runner, and `test.sh` stays a
# direct child of this shell, as it always was.
_TEST_ENV=()
_self="$_here/$(basename "$0")"
if command -v timeout >/dev/null 2>&1 && [ -n "$_here" ] && [[ "$_self" != *[[:space:]]* ]]; then
  for _t in X86_64_UNKNOWN_LINUX_GNU AARCH64_UNKNOWN_LINUX_GNU X86_64_APPLE_DARWIN AARCH64_APPLE_DARWIN; do
    _TEST_ENV+=("CARGO_TARGET_${_t}_RUNNER=bash $_self --run-test-binary $TEST_LIMIT $TEST_QUIET")
  done
else
  echo "merge-queue: the test step will run unwatched (no \`timeout\`, or a path with a space: $_self)"
fi
# _test_eject — the eject line when the runner stopped a test binary: `eject: test hung: <binary>
# <test>…` for a detected hang, `eject: test timed out: …` for the backstop. Nothing otherwise, and
# the gate's ordinary eject line is printed instead.
_test_eject() {
  local hung bin t stuck=""
  hung="$(sed -n 's/^merge-queue: test hung: //p' "$LOGS/test.log" 2>/dev/null | head -1)"
  if [ -n "$hung" ]; then
    printf 'eject: test hung: %s (silent %ss after libtest named it; its processes are in %s)\n' \
      "$hung" "$TEST_QUIET" "$LOGS/test.log"
    return 0
  fi
  bin="$(sed -n 's/^merge-queue: test binary timed out after [0-9]*s: //p' "$LOGS/test.log" 2>/dev/null | head -1)"
  [ -n "$bin" ] || return 1
  while IFS= read -r t; do
    grep -qF "test $t ... " "$LOGS/test.log" || stuck="${stuck:+$stuck, }$t"
  done < <(sed -n 's/^test \(.*\) has been running for over 60 seconds$/\1/p' "$LOGS/test.log")
  printf 'eject: test timed out: %s ran past %ss (still running: %s; see the logs in %s)\n' \
    "$bin" "$TEST_LIMIT" "${stuck:-no test had reported running over a minute}" "$LOGS"
}
# _gate_eject <elapsed> — the eject line of a red gate that `_test_eject` had nothing to say about:
#
#   eject: the <gate> gate failed at <step> after <N>s[, a timing check]: <failure>[ (+<K> more)] (see <log>)
#   eject: the <gate> gate failed at <step> after <N>s: no failure line recognised; its last line: <line> (see <log>)
#
# IT NAMES THE STEP AND QUOTES THE FAILURE. The line used to be `gate failed after Ns (see the logs
# in $LOGS)`, which named neither, so whoever read an eject (the coordinator, swarm-status.sh's
# 60-character column) could not tell a branch's defect from a load-sensitive timing check without
# opening the logs. <step> is `_step`, which each gate step sets as it starts, and it falls inside the
# first 60 characters. The full gate's steps are build, test, shell and ui, each with its own log. The
# fast gate is one step whose log is check.sh's output, so there <step> is the check.sh step that
# failed (from its summary's FAIL rows, or the suite floor), and its `==> <step>` section is read by the
# matcher of that kind of step. An empty `_step` keeps the old line.
#
# ONE ANCHORED MATCHER PER STEP, never one grep for `FAIL|error|failed`: passing output is full of
# test names holding "failed" (`a_failed_write_…`), which a generic grep would quote. The matchers,
# in `_EJECT_AWK` below:
#   build  the first `error[E…]: ` line, with the `--> file:line:col` within the next 4 lines; K
#          counts the further `error` lines, leaving out cargo's closing `error: could not compile`.
#   test   the first `test <name> ... FAILED` (doctests included) with the line after its
#          `thread '<name>' panicked at <loc>:`, as `<name> FAILED: <message> at <loc>`; K counts the
#          further FAILED names. No FAILED line (a test target that does not compile): the build matcher.
#   shell  a harness `FAIL <label>` line and its detail line (indented 4 or more; the harness uses 5),
#          inside the section (`--- <suite>`) of a suite the runner named failed, as
#          `<suite>: <label> — <detail>`; else the floor refusal; else the `gate: shell suite … failed` line.
#   ui     the first `<pkg> test: not ok N - <name>` at that package's lowest indentation (a failing
#          subtest fails its parents too, so only the top level is counted), as `<pkg>: not ok …`; else
#          the first `error TS…` or `error` line.
#   (none) a fast-gate check.sh step of no kind above (container config, rustfmt, shell syntax,
#          generated docs, the self-tests): every `FAIL <label>` line in its section with its detail,
#          as the shell matcher reads them, so the container config step's self-test row is quoted
#          rather than the section's closing line; else that last line.
# A TIMING CHECK is a harness failure whose label or detail STARTS `timing:` (the hook self-test's
# wall-clock row starts its FAIL so), or whose detail aggregates the self-test's own FAIL rows
# (container-hooks.test.sh case37/38 fold them into one detail) when every one of them starts so.
# Containment is not enough: an aggregated detail holding a real FAIL row beside the timing row is a
# real failure. The first failure that is NOT a timing check is quoted; only when every failure is one
# is the first quoted and `, a timing check` added, so a real defect beside a flaky timing row is
# never shown as timing. In the fast gate the same rule picks among the failed check.sh steps, and K
# also counts the other failed steps. Every line is first stripped of ANSI SGR escapes (the self-test
# colours its FAIL) and of control characters, and each quoted piece is clipped to 240 bytes with `…`,
# so the line stays ONE line, far under jkb-land's 4096-byte detail.
#
# POSIX AWK ONLY, AND EVERY AWK THE GATE MAY MEET. The timing flags were an array named `RT`, which
# mawk (the dev container's awk) accepts and gawk (the GitHub ubuntu-24.04 runner's) does not: there
# `RT` is the built-in record terminator, a scalar, and the first `add` was fatal. Every eject that
# had found a failure then read "no failure line recognised; its last line: (the log is empty)" on CI
# while the same suite passed here; only the cases that found nothing (so never called `add`) passed.
# Keep identifiers clear of gawk's built-ins (RT, FPAT, FIELDWIDTHS, IGNORECASE, PROCINFO, SYMTAB,
# FUNCTAB, ERRNO, ARGIND, BINMODE, LINT, PREC, ROUNDMODE, TEXTDOMAIN). merge-queue.test.sh runs the
# eject cases under each awk it finds, and an awk that fails is named in the eject line (below), never
# read as an empty log.
_EJECT_AWK='
function clip(s,   n, c, k) {
  if (length(s) <= 240) return s
  s = substr(s, 1, 237)
  n = 0
  while (n < 3 && n < length(s) && index(CONT, substr(s, length(s) - n, 1)) > 0) n++
  c = substr(s, length(s) - n, 1)
  k = index(LEAD, c)
  if (k > 0) {
    if ((k <= 32 && n < 1) || (k > 32 && k <= 48 && n < 2) || (k > 48 && n < 3)) n++
    else n = 0
  }
  return substr(s, 1, length(s) - n) "…"
}
# add <r> [<t>] — record a failure; <t> is 1 when it is a timing check (see `is_timing`).
function add(r, t) { rec[++nrec] = r; TM[nrec] = (t ? 1 : 0) }
# inner — how many harness FAIL rows <s> holds after its start (a row its harness indents by two
# spaces, as an aggregated detail keeps them once its lines are joined), the timing ones counted
# in IT.
function inner(s,   k, rest) {
  k = 0; IT = 0
  while (match(s, /  FAIL /)) {
    rest = substr(s, RSTART + RLENGTH); sub(/^ +/, "", rest)
    k++; if (index(rest, "timing:") == 1) IT++
    s = substr(s, RSTART + RLENGTH)
  }
  return k
}
# starts_timing — <s>, stripped of leading spaces and an optional `FAIL `, starts `timing:`.
function starts_timing(s) { sub(/^ */, "", s); sub(/^FAIL +/, "", s); return index(s, "timing:") == 1 }
# is_timing <label> <detail> — a harness failure is a timing check when its label or detail starts
# `timing:`, or its detail aggregates inner FAIL rows that all do; never when any inner row is
# something else, so a real defect folded into one detail beside a timing row is the defect.
function is_timing(label, detail,   k) {
  k = inner(" " label " " detail)
  if (k > IT) return 0
  return starts_timing(label) || starts_timing(detail) || k > 0
}
# fail_rec — the harness `FAIL <label>` line L[i] and the detail line after it (indented 4 or more,
# up to <hi>), as `<prefix><label> — <detail>`, its timing flag set by `is_timing`.
function fail_rec(i, hi, prefix,   l, label, detail) {
  l = L[i]
  label = l; sub(/^ *FAIL /, "", label)
  detail = ""
  if (i < hi && L[i + 1] ~ /^    / && L[i + 1] !~ /^ *(ok|FAIL|skip) /) {
    detail = L[i + 1]; sub(/^ */, "", detail)
  }
  add(prefix clip(label) (detail != "" ? " — " clip(detail) : ""), is_timing(label, detail))
}
# fail_recs — every harness FAIL line in [lo, hi]: the matcher of a check.sh step with no kind.
function fail_recs(lo, hi,   i) {
  for (i = lo; i <= hi; i++) if (L[i] ~ /^ *FAIL /) fail_rec(i, hi, "")
}
function build_recs(lo, hi,   i, j, l, loc) {
  for (i = lo; i <= hi; i++) {
    l = L[i]
    if (l !~ /^error(\[E[0-9]+\])?: / || l ~ /^error: could not compile /) continue
    loc = ""
    for (j = i + 1; j <= i + 4 && j <= hi; j++)
      if (L[j] ~ /^ *--> /) { loc = L[j]; sub(/^ *--> /, "", loc); break }
    add(clip(l) (loc != "" ? " at " clip(loc) : ""))
  }
}
function test_recs(lo, hi,   i, j, l, name, nn, names, pre, loc, msg) {
  nn = 0
  for (i = lo; i <= hi; i++) {
    l = L[i]
    if (l !~ /^test .* \.\.\. FAILED/) continue
    name = substr(l, 6); sub(/ \.\.\. FAILED.*$/, "", name)
    names[++nn] = name
  }
  if (nn == 0) { build_recs(lo, hi); return }
  for (i = 1; i <= nn; i++) {
    pre = "thread '\''" names[i] "'\'' "
    msg = ""
    for (j = lo; j < hi; j++) {
      l = L[j]
      if (index(l, pre) != 1 || l !~ / panicked at .*:$/) continue
      loc = l; sub(/^.* panicked at /, "", loc); sub(/:$/, "", loc)
      msg = ": " clip(L[j + 1]) " at " clip(loc)
      break
    }
    add(clip(names[i]) " FAILED" msg)
  }
}
# The failed suites come from either runner: the queue'\''s `gate: shell suite <t> failed (exit N)`,
# or lib.sh'\''s `shell test file(s) failed: <t> (exit N) <t> (exit N)…` (check.sh).
function shell_recs(lo, hi,   i, l, s, cur, failed, base) {
  for (i = lo; i <= hi; i++) {
    l = L[i]
    if (l ~ /^gate: shell suite .* failed \(exit /) {
      s = substr(l, 19); sub(/ failed \(exit [^)]*\)$/, "", s)
      failed[s] = 1
    } else if (l ~ /^ *shell test file\(s\) failed:/) {
      s = l; sub(/^ *shell test file\(s\) failed:/, "", s)
      while (match(s, / \(exit [^)]*\)/)) {
        cur = substr(s, 1, RSTART - 1); sub(/^ +/, "", cur)
        failed[cur] = 1
        s = substr(s, RSTART + RLENGTH)
      }
    }
  }
  cur = ""
  for (i = lo; i <= hi; i++) {
    l = L[i]
    if (l ~ /^--- .*\.test\.sh$/) { cur = substr(l, 5); continue }
    if (cur == "" || !(cur in failed) || l !~ /^ *FAIL /) continue
    base = cur; sub(/.*\//, "", base)
    fail_rec(i, hi, base ": ")
  }
  if (nrec > 0) return
  for (i = lo; i <= hi; i++) if (L[i] ~ /^gate: found [0-9]+ shell suite/) { add(clip(L[i])); return }
  for (i = lo; i <= hi; i++) if (L[i] ~ /^gate: shell suite .* failed/) { add(clip(L[i])); return }
}
function ui_recs(lo, hi,   i, l, pkg, rest, ind, k, P, I, T, low) {
  k = 0
  for (i = lo; i <= hi; i++) {
    l = L[i]
    if (l !~ /^[^ ]+ test: *not ok [0-9]+ - /) continue
    pkg = l; sub(/ test: .*$/, "", pkg)
    rest = l; sub(/^[^ ]+ test: /, "", rest)
    ind = length(rest); sub(/^ */, "", rest); ind -= length(rest)
    k++; P[k] = pkg; I[k] = ind; T[k] = rest
    if (!(pkg in low) || ind < low[pkg]) low[pkg] = ind
  }
  for (i = 1; i <= k; i++) if (I[i] == low[P[i]]) add(P[i] ": " clip(T[i]))
  if (nrec > 0) return
  for (i = lo; i <= hi; i++) {
    l = L[i]; sub(/^[^ ]+ [a-z][a-z-]*: /, "", l)
    if (l ~ /error TS[0-9]+/ || l ~ /^error/) add(clip(l))
  }
}
# fetch_recs — the first `error` line of the last network try (`==> cargo fetch --locked (try …)`),
# else of the whole log: the `fetch` step, `_fetch_crates`, whose log opens with the offline try.
function fetch_recs(lo, hi,   i, from) {
  from = lo
  for (i = lo; i <= hi; i++) if (L[i] ~ /^==> cargo fetch --locked /) from = i
  for (i = from; i <= hi; i++) if (L[i] ~ /^error/) { add(clip(L[i])); return }
}
# cmd_recs — a stored gate'\''s step (`prepare`, `check`): the last line holding FAIL (a bin/check
# summary'\''s row), else the last non-empty line.
function cmd_recs(lo, hi,   i, l) {
  for (i = hi; i >= lo; i--) if (L[i] ~ /FAIL/) { l = L[i]; sub(/^ */, "", l); add(clip(l)); return }
  l = lastline(lo, hi)
  if (l != "") add(l)
}
function step_recs(kind, lo, hi) {
  nrec = 0
  if (kind == "fetch") fetch_recs(lo, hi)
  else if (kind == "prepare" || kind == "check") cmd_recs(lo, hi)
  else if (kind == "build") build_recs(lo, hi)
  else if (kind == "test") test_recs(lo, hi)
  else if (kind == "shell") shell_recs(lo, hi)
  else if (kind == "ui") ui_recs(lo, hi)
  else if (kind == "") fail_recs(lo, hi)
}
# choose — of rec[1..nrec], the first that is not a timing check (else the first, as one): sets
# CQ (the quote), CT (1 when it is a timing check) and CK (how many others). 0 when there is none.
function choose(   i) {
  if (nrec == 0) return 0
  CT = 1; CQ = rec[1]
  for (i = 1; i <= nrec; i++) if (!TM[i]) { CT = 0; CQ = rec[i]; break }
  CK = nrec - 1
  return 1
}
function lastline(lo, hi,   i, l) {
  for (i = hi; i >= lo; i--) if (L[i] ~ /[^ ]/) { l = L[i]; sub(/^ */, "", l); return clip(l) }
  return ""
}
function kind_of(name) {
  if (name ~ /^shell tests/) return "shell"
  if (name ~ /^(tests|doctests)/) return "test"
  if (name ~ /^(build|clippy)/) return "build"
  if (name ~ /^ui/) return "ui"
  return ""
}
function out(k, more, at, q) { printf "%s\t%d\t%s\t%s\n", k, more, at, q }
# The fast gate: the suite floor _fast_gate counts, else the FAIL rows of check.sh'\''s summary, each
# read in its own `==> <step>` section.
function fast(   i, j, s, nf, name, lo, hi, FQ, FT, FK, pick) {
  for (i = 1; i <= n; i++)
    if (L[i] ~ /^gate: found [0-9]+ shell suite/) { out("N", 0, "the shell-suite floor", clip(L[i])); return }
  s = 0
  for (i = n; i >= 1; i--) if (L[i] == "==> summary") { s = i; break }
  nf = 0
  if (s) for (i = s + 1; i <= n; i++) {
    if (L[i] !~ /^FAIL  /) continue
    name = substr(L[i], 7); sub(/ +[0-9?]+s(  \(.*\))?$/, "", name)
    nf++; FN[nf] = name
  }
  if (nf == 0) { out("U", 0, "fast", lastline(1, n)); return }
  for (j = 1; j <= nf; j++) {
    lo = 0
    for (i = 1; i < s; i++) if (L[i] == "==> " FN[j]) { lo = i + 1; break }
    if (!lo) { FQ[j] = "no output section"; FT[j] = 0; FK[j] = 0; continue }
    for (hi = lo; hi < s && L[hi] !~ /^==> /; hi++) ;
    hi--
    step_recs(kind_of(FN[j]), lo, hi)
    if (choose()) { FQ[j] = CQ; FT[j] = CT; FK[j] = CK }
    else { FQ[j] = "no failure line recognised; its last line: " lastline(lo, hi); FT[j] = 0; FK[j] = 0 }
  }
  pick = 1
  for (j = 1; j <= nf; j++) if (!FT[j]) { pick = j; break }
  out(FT[pick] ? "T" : "N", FK[pick] + nf - 1, clip(FN[pick]), FQ[pick])
}
BEGIN {
  for (i = 128; i < 192; i++) CONT = CONT sprintf("%c", i)
  for (i = 192; i < 248; i++) LEAD = LEAD sprintf("%c", i)
}
{ L[++n] = $0 }
END {
  if (step == "fast" || step == "recorded") { fast(); exit }
  step_recs(step, 1, n)
  if (!choose()) { out("U", 0, step, lastline(1, n)); exit }
  out(CT ? "T" : "N", CK, step, CQ)
}'
_gate_eject() {
  local elapsed="$1" log esc res kind more at quote errlog rc why
  if [ -z "${_step:-}" ]; then
    echo "eject: the $GATE gate failed after ${elapsed}s (see the logs in $LOGS)"
    return 0
  fi
  log="$LOGS/$_step.log"
  [ "$_step" = fast ] && log="$LOGS/check-fast.log"
  [ "$_step" = recorded ] && log="$LOGS/check-recorded.log"
  # The parser's own stderr, and its exit status as the substitution's last line: AN AWK THAT FAILS
  # IS NAMED, never read as an empty log (see `_EJECT_AWK`). `pipefail` cannot give it, as `sed` on a
  # missing log fails too; PIPESTATUS[3] is the awk alone.
  errlog="$LOGS/eject-parser.log"
  esc="$(printf '\033')"
  res="$(LC_ALL=C sed "s/$esc\[[0-9;]*m//g" "$log" 2>/dev/null | LC_ALL=C tr '\t' ' ' \
         | LC_ALL=C tr -d '\000-\010\013-\037\177' \
         | LC_ALL=C awk -v step="$_step" "$_EJECT_AWK" 2>"$errlog"; printf '\n%s' "${PIPESTATUS[3]}")"
  rc="${res##*$'\n'}"; res="${res%$'\n'*}"
  if [ "$rc" != 0 ]; then
    why="$(head -1 "$errlog" 2>/dev/null | LC_ALL=C tr -d '\000-\037\177' | cut -c1-240)"
    printf 'eject: the %s gate failed at %s after %ss: the eject parser failed (awk exit %s: %s) (see %s and %s)\n' \
      "$GATE" "$_step" "$elapsed" "$rc" "${why:-it printed nothing}" "$log" "$errlog"
    return 0
  fi
  IFS=$'\t' read -r kind more at quote <<<"$res"
  case "$kind" in
    N|T)
      printf 'eject: the %s gate failed at %s after %ss%s: %s%s (see %s)\n' "$GATE" "${at:-$_step}" \
        "$elapsed" "$([ "$kind" = T ] && echo ', a timing check')" "$quote" \
        "$([ "${more:-0}" -gt 0 ] 2>/dev/null && echo " (+$more more)")" "$log" ;;
    *)
      printf 'eject: the %s gate failed at %s after %ss: no failure line recognised; its last line: %s (see %s)\n' \
        "$GATE" "${at:-$_step}" "$elapsed" "${quote:-(the log is empty)}" "$log" ;;
  esac
}
# _record <note> <post> — record the landing with `jkb task landed`, with the gate it ran, the commit
# <base> was left at and the gate's time, printing <note> if that fails; nothing at all when the caller
# records (`MQ_RECORDS=caller`), which instead reads the tips line `_tips` prints.
_record() {
  [ "$RECORDS" = caller ] && return 0
  "$JKB" task landed "$BRANCH" --onto "$BASE" --head "$HEAD_SHA" --gate "$GATE" --post "$2" \
    --gate-secs "${GATE_SECS:-0}" >/dev/null || echo "$1"
}
# The landed line's note on the tier.
_tier_note() {
  if [ "$KIND" = none ]; then
    printf ' (gate: none — UNVERIFIED, as the land profile says)'
    return 0
  fi
  [ "$GATE" = fast ] && printf ' (gate: fast; the full set is CI'"'"'s)'
  [ "$GATE" = recorded ] && printf ' (gate: recorded — a fast-tier pass on the head; the full set is CI'"'"'s)'
}
# _tips — for a caller that records: the base tip before the graft and after, on one line, printed
# before the detail line so the detail stays the line before the outcome. For a person reading the
# output: jkb's land gate reads the graft line printed before the gate (below), never this one.
_tips() {
  [ "$RECORDS" = caller ] || return 0
  echo "merge-queue: tips $PRE $(git rev-parse --verify --quiet "$BASE_REF^{commit}")"
}

cd "$WT" 2>/dev/null || { echo "error: cannot cd to worktree $WT"; finish 3; }

# ONE LANDING AT A TIME, PER REPOSITORY, HELD BY THE KERNEL. Two runs in one repository gate a mixed
# tree and move <base> under each other's gate — the defect the gate-before-advance order exists to
# prevent. This was only a rule in the coordinator's prompt ("never file a merge-queue request while
# another is pending or running"): a rule every caller must remember. The lock is the callee's.
#
# `flock -n` on a file keyed by the repository's COMMON git directory (its physical path, hashed), so
# every worktree of one repository shares one lock and two repositories never do. It lives under
# `${XDG_CACHE_HOME:-$HOME/.cache}` — local in the dev container — and not in the repository's own
# directory on the virtiofs mount, where flock semantics were never measured. FLOCK, NOT A MKDIR
# LOCK: the kernel releases it when the holder dies, `kill -9` included, so there is no stale-lock
# arm to get wrong (the app install's PID lock cost three diverging review rounds in exactly that arm).
#
# FAILS CLOSED: no `flock` (macOS ships none) or no cache directory is a setup error, because a run
# that cannot lock must not run. Busy is exit 7, naming the holder's pid, branch and start time.
#
# The fd is opened for APPEND, so a contender never truncates the holder's note; the holder rewrites
# the note through the path once it holds the lock. The gate's children get the fd closed (`9>&-`), so
# a gate orphaned by a killed run never keeps the lock after the run that took it is gone.
command -v flock >/dev/null 2>&1 \
  || { echo "error: flock not found: the merge queue will not run unlocked"; finish 3; }
_common="$(git rev-parse --git-common-dir 2>/dev/null)" \
  && _common="$(cd "$_common" 2>/dev/null && pwd -P)" \
  || { echo "error: $WT is not a git worktree the queue can lock"; finish 3; }
if command -v sha256sum >/dev/null 2>&1; then
  _key="$(printf '%s' "$_common" | sha256sum | cut -c1-64)"
else
  _key="$(printf '%s' "$_common" | shasum -a 256 | cut -c1-64)"
fi
[ "${#_key}" -eq 64 ] || { echo "error: could not hash $_common to key the queue's lock"; finish 3; }
QUEUE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/jkb/merge-queue"
mkdir -p "$QUEUE_DIR" 2>/dev/null \
  || { echo "error: cannot create $QUEUE_DIR for the queue's lock: the merge queue will not run unlocked"; finish 3; }
LOCK="$QUEUE_DIR/$_key.lock"
# This run's logs: one directory per repository, written only by the lock's holder, emptied when it
# takes the lock, and kept after the run so the operator can read the last run's logs. They were
# fixed names directly under /tmp, shared by every queue run of every repository on the machine.
LOGS="$QUEUE_DIR/$_key"
exec 9>>"$LOCK" \
  || { echo "error: cannot open $LOCK: the merge queue will not run unlocked"; finish 3; }
if ! flock -n 9; then
  read -r _hpid _hbranch _hbase _hsince _ <"$LOCK" 2>/dev/null
  _hwhen="$(date -d "@${_hsince:-0}" '+%Y-%m-%d %H:%M:%S' 2>/dev/null || printf '%s' "${_hsince:-?}")"
  echo "stall: another merge-queue run holds this repository's queue (pid ${_hpid:-?}, landing ${_hbranch:-?} onto ${_hbase:-?} since $_hwhen); file this branch again after that request's result arrives"
  # An agent-tracing `wait` mark (cargo-pool.sh's last section): fail-open, and silent.
  if [ -n "${_here:-}" ] && . "$_here/cargo-pool.sh" 2>/dev/null; then
    jkb_trace_wait land_lock_busy "${_hbranch:-}" >/dev/null 2>&1 || true
  fi
  finish 7
fi
printf '%s %s %s %s\n' "$$" "$BRANCH" "$BASE" "$(date +%s)" >"$LOCK"
mkdir -p "$LOGS" 2>/dev/null \
  || { echo "error: cannot create the queue's log directory $LOGS"; finish 3; }
rm -f "$LOGS"/*.log
# ENOUGH DISK, AND THE BUILD POOL, BEFORE ANYTHING MOVES. build.sh would refuse a full disk too, but
# only after the graft, where its exit 2 reads as a red gate: an eject blaming the implementer for a
# full disk. So the same guard (cargo-pool.sh, cargo-env.sh's rules) is asked here, in this shell:
# a refusal is a stall with nothing changed, and a pass leaves this run holding the pool's lock
# shared on fd 8, inherited by build.sh and test.sh, so no build cleans the pool between them.
# Outside the dev container it is a no-op — and so is it in jkb's own copy, run by the land gate
# (`MQ_RECORDS=caller`, which only the gate's environment sets): that copy runs alone in the land
# area with no sibling scripts, builds into the land area's own target, never the pool, and the gate
# refused the landing before it ran if the land area was short of disk.
if [ "$RECORDS" != caller ]; then
  # shellcheck source=scripts/cargo-pool.sh
  if [ -z "$_here" ] || ! . "$_here/cargo-pool.sh"; then
    echo "error: cannot read ${_here:-.}/cargo-pool.sh, which holds the build guard"
    finish 3
  fi
  if ! jkb_target_guard 2>"$LOGS/guard.log"; then
    _why="$(tr '\n' ' ' <"$LOGS/guard.log")"
    case "$_why" in
      *"GB free"*) echo "stall: not enough disk to gate $BRANCH: $_why" ;;
      *) echo "stall: the build-pool guard refused to gate $BRANCH: $_why" ;;
    esac
    finish 3
  fi
  [ -s "$LOGS/guard.log" ] && cat "$LOGS/guard.log"
  # HOW FULL THE BUILD POOL IS (dev container only), so its growth shows in every queue run's
  # output. Here, at the start, and not beside the outcome line: the coordinator reads the line
  # BEFORE the outcome line as the run's detail (workflow/agents.json), so nothing may come between
  # them. In a subshell and `|| true`, so it cannot change the outcome.
  (jkb_pool_report) 2>/dev/null || true
fi
# The ui half's screenshots, one directory per graft under the logs, the last ten kept: pruned here,
# oldest first, before this run adds its own.
if [ -d "$LOGS/screenshots" ]; then
  ls -1t "$LOGS/screenshots" 2>/dev/null | tail -n +10 | while IFS= read -r _old; do
    [ -n "$_old" ] && rm -rf "${LOGS:?}/screenshots/$_old"
  done
fi
# GIT'S REASON, NOT OURS, here as at every later switch. This line discarded git's output and said
# only "cannot switch to base", so exec-97 (a container run request, 2026-11-25) stalled with its
# cause swallowed: git had refused the repository as "dubious ownership", and the operator was left
# to guess between that, a base held by another worktree and a tracked change the switch would
# overwrite. Git's first line names each of them. ITS OWN LOG FILE, truncated by `>`, so line 1 is
# this switch's and not a leftover of an earlier run's.
if ! git switch "$BASE" >"$LOGS/switch.log" 2>&1; then
  echo "error: cannot switch to base $BASE — git said: $(sed -n 1p "$LOGS/switch.log")"
  finish 3
fi
HEAD_SHA="$(git rev-parse --verify --quiet "$BRANCH_REF^{commit}" 2>/dev/null)" || HEAD_SHA=""
[ -n "$HEAD_SHA" ] || { echo "error: no such branch $BRANCH"; finish 3; }
# THE BRANCH IS READ ONCE. Every step below — the approval question, the entry checks, the graft and
# the landing record — uses this commit, never the branch name again: an implementer committing
# while the queue ran would otherwise have its unreviewed commit grafted, and then refused as the
# recorded head after the base had already moved.
# A REVIEWER'S VERDICT, RECORDED IN jkb, NOT THE CALLER'S WORD FOR IT. This header called its input
# "ONE reviewer-approved branch" while nothing here asked: the swarm coordinator's prompt was the only
# thing between an unreviewed head and the base, and `jkb task landed` below records what it is told.
# jkb answers now, from the rounds the reviewer recorded against the branch's head.
#
# Or, when jkb runs the queue, jkb already answered at admission, for one head: a commit since is a
# head no reviewer saw, and it stalls the same way, before anything moves.
if [ -n "$APPROVED" ]; then
  if [ "$HEAD_SHA" != "$APPROVED" ]; then
    echo "stall: $BRANCH's head moved after admission (jkb admitted $APPROVED; the branch is at $HEAD_SHA), so nothing was grafted — review this head and land it again"
    finish 6
  fi
else
  "$JKB" task landed "$BRANCH" --onto "$BASE" --head "$HEAD_SHA" --gate "$GATE" --check >"$LOGS/approval.log" 2>&1
  case $? in
    0) ;;
    # jkb's own status for a fast landing onto a staging branch whose CI is red.
    4) echo "stall: $BASE's CI is red, so fast landings onto it are paused and nothing was grafted — land the fix with --gate full, or the operator waives the failure. jkb said: $(tr '\n' ' ' <"$LOGS/approval.log")"
       finish 9 ;;
    *) echo "stall: no reviewer approved $BRANCH's head, so nothing was grafted — run a review round of this head (or the operator waives it). jkb said: $(tr '\n' ' ' <"$LOGS/approval.log")"
       finish 6 ;;
  esac
fi
# AND IT MUST HAVE SOMETHING TO GRAFT. A branch sitting at the base tip rebases to a no-op, and
# `merge --ff-only` then answers "Already up to date." with exit 0 — so the queue printed `landed:`
# and called `jkb task landed`, which drives every task recording that branch to done with
# `landed_elsewhere: Fact::Yes`. A whole group closed, dependents unblocked, and not one commit in
# the base. Measured: base and branch at the same commit, the full step-1/step-2 sequence, exit 0,
# base tip unchanged.
#
# Reachable two ways. An IMPLEMENTER that reports `outcome: ready` without committing leaves the
# branch at the base tip and `rev-parse --verify` still succeeds, because the branch exists. And a
# branch whose commits the rebase drops as empty — the case step 1's own comment says it accepts —
# arrives here the same way, though that one has genuinely landed its content via an earlier entry
# and is reported separately below rather than refused.
# THE QUESTION IS WHAT THE BRANCH CONTRIBUTES, and a commit count does not answer it. Measured on
# git 2.51.1: a branch of three commits — `--allow-empty`, add a file, `git revert` it — has a
# count of 3 and a net diff against its merge-base of nothing. It cleared this check, the rebase
# kept all three (rebase drops what BECOMES empty, not what starts empty), and the tree check
# further down then matched, so the queue printed `landed:`, called `jkb task landed`, and closed
# the whole group with the base untouched. That is the phantom landing this file exists to
# abolish, arriving through the arm added to abolish it.
#
# Asked against the MERGE-BASE, which is what separates the two branches that reach an identical
# tree. Empty here means this branch never wrote anything. Non-empty with an identical tree means
# it wrote something an earlier queue entry already landed — a real landing of that content, and
# it is reported as such after the rebase rather than refused.
#
# EJECT, NOT ERROR. This was exit 3 alongside "bad worktree", and the two have opposite remedies:
# a worktree the queue cannot use needs a person, while an implementer who reported ready without
# committing needs to go back and implement. Since the consumer now stalls deterministically on 3,
# leaving it there would have stopped the retryable case from ever retrying.
_merge_base="$(git merge-base "$BASE_REF" "$HEAD_SHA" 2>/dev/null)" || _merge_base=""
if [ -z "$_merge_base" ]; then
  echo "error: $BRANCH and $BASE have no common ancestor"
  finish 3
fi

# AN ANCESTOR IS A QUESTION THE GRAPH CANNOT ANSWER, so it is the one case that goes to a person.
#
# When $BRANCH is already an ancestor of $BASE, two histories are indistinguishable from here:
# its commits were landed by an earlier entry and it was then rebased onto $BASE — which is
# exactly what this queue's own eject message tells implementers to do — or the implementer
# reported ready without ever committing, leaving the branch at a base tip. The first has landed
# its work and its tasks should close; the second has done nothing and must not close anything.
# Nothing in the commit graph separates them.
#
# So it is neither exit 0 nor exit 1. An earlier draft of this check called it exit 1 with
# "Implement it, commit, and resubmit" — which sends an implementer whose work IS in the base
# round a retry loop with nothing to fix, until the group resets to `open` with its tasks never
# closed. Stalling says the true thing: somebody has to look.
if git merge-base --is-ancestor "$HEAD_SHA" "$BASE_REF" 2>/dev/null; then
  echo "stall: $BRANCH is already an ancestor of $BASE — either an earlier entry landed its work and it was rebased since, or it was never committed to. The graph cannot tell those apart; close it with \`jkb task landed\` if the work is in, or send it back if it is not."
  finish 5
fi

# ...AND OTHERWISE, WHAT THE BRANCH CONTRIBUTES. A commit count does not answer that: measured on
# git 2.51.1, a branch of three commits — `--allow-empty`, add a file, revert it — has a count of
# 3 and a net diff against its merge-base of nothing. It cleared a count check, the rebase kept
# all three (rebase drops what BECOMES empty, not what starts empty), and the queue closed the
# whole group with the base untouched.
#
# EJECT, NOT ERROR: an implementer who diverged and contributed nothing needs to go back and
# implement, and exit 3 now stalls for a human. The `rev-list --count` check that used to sit
# here is gone rather than kept as a belt — it was unreachable, because a branch with no commits
# ahead is an ancestor and is answered above.
if git diff --quiet "$_merge_base" "$HEAD_SHA"; then
  echo "eject: $BRANCH diverged from $BASE but changes nothing against it — no work to land, however many commits it carries. Implement it, commit, and resubmit."
  finish 1
fi

PRE=$(git rev-parse HEAD)   # the base tip before this graft: what the gated result is compared
                            # against, and what step 3 refuses to advance past silently. NOT "for
                            # a clean rollback" as this line read for one commit — the reorder
                            # below deleted both rollbacks, which is its whole point.

# 1. Replay the branch's commits onto the CURRENT base tip WITHOUT moving the branch ref, then put
#    the worktree on the result.
#
# THE GRAFT IS BUILT IN THE OBJECT DATABASE, and the worktree moves once, by `reset --hard`. This
# was `git checkout --detach "$HEAD_SHA"` + `git rebase "$BASE_REF"`, and on the dev container's
# virtiofs repo mount that ejected CLEAN branches as conflicts: rebase's pick refused with "Your
# local changes to the following files would be overwritten" for exactly the files the commit
# changes, in a clean worktree, while `git merge-tree --write-tree` of the same commits showed no
# conflict (exec-99 and exec-101, 2026-11-25; reproduced in the sandbox in both task worktrees;
# `git update-index --refresh` beforehand did not help, and the hand workaround needed a refresh
# between every pick). The cause is not measured: bumping tracked files' mtimes before a rebase on
# ext4 (git 2.51.1) did not reproduce it, because rebase refreshes the index first, so it is
# probably not plain stat drift. Nothing here depends on which it is -- `merge-tree` reads only
# objects, and `reset --hard` performs no "would be overwritten" check, which is the check that
# misfires. A real conflict is still an eject: merge-tree reports it, and the worktree has not
# been touched, so there is no `rebase --abort` and no switch back to fail.
#
# The scar this step's comment used to carry stays true: `git rebase <base> <branch>` checks the
# branch out, which git refuses while it is checked out in the implementer's worktree, and the
# old code misreported that as a content conflict. Nothing here checks the branch out at all.
#
# Rejected: a retry loop around rebase (it hides a real conflict behind N attempts, and the
# phantom persisted across attempts in both runs); a throwaway worktree off the mount (a cold
# target/ per land, and /tmp dies with docker); keeping rebase and falling back to this on failure
# (two graft algorithms, where the fallback is the one that always works).
#
# 1a. Build it. No worktree writes.
GRAFT="$(_graft "$BASE_REF" "$HEAD_SHA")"
case $? in
  0) ;;
  1) echo "eject: rebase conflict onto $BASE — $GRAFT (see $LOGS/graft.log)"
     finish 1 ;;
  *) echo "error: could not build the graft of $BRANCH onto $BASE — git said: $GRAFT"
     finish 3 ;;
esac
# 1b. Put the worktree on it. HEAD is on $BASE at $PRE here.
#
# A CLEAN WORKTREE FIRST, because `reset --hard` discards a tracked change silently where the
# rebase used to refuse it -- and misreport it as the implementer's conflict. The queue's worktree
# is the queue's: a stall that names the file beats both. Refreshed first, so the comparison is of
# content and not of stat data.
git update-index -q --refresh >/dev/null 2>&1
if ! git diff-index --quiet HEAD -- 2>/dev/null; then
  echo "error: the queue's worktree has tracked changes ($(git diff-index --name-only HEAD -- 2>/dev/null | sed -n 1p)); it must be clean before $BRANCH can be grafted"
  finish 3
fi
# ...AND NO UNTRACKED FILE IN THE WAY. `reset --hard` overwrites an untracked file where checkout
# refused, in two places. At a path the graft ADDS: absent from $PRE's tree, so anything on disk
# there is untracked, a directory included. And at a LEADING
# COMPONENT of one: a branch adding `d/x` turns an untracked FILE `d` into a directory, deleting
# it. A component that exists, is not a directory or is a symlink, and is not tracked in $PRE (a
# tracked `d` is reset's to replace) is that file.
#
# PLUMBING, RENAMES OFF. This was porcelain `git diff --diff-filter=A`, which detects renames, so a
# path the branch added by `git mv` was status R and never listed: measured, an untracked `new`
# under a branch renaming `old` to `new` was overwritten and the queue landed (review round 1).
# `diff-tree` never detects renames unless asked, and `--no-renames` says so anyway.
#
# The list is read into a variable first, not through a process substitution, which would discard
# git's refusal and leave an empty list that passes; `-z` so a name is never C-quoted.
if ! _added="$(git diff-tree -r -z --no-renames --name-only --diff-filter=A "$PRE" "$GRAFT" | tr '\0' '\n')"; then
  echo "error: could not list the paths the graft of $BRANCH adds"
  finish 3
fi
while IFS= read -r _path; do
  [ -n "$_path" ] || continue
  if [ -e "$_path" ] || [ -L "$_path" ]; then
    echo "error: the queue's worktree has an untracked $_path, which grafting $BRANCH would overwrite; move it out of the way"
    finish 3
  fi
  _prefix=""
  _rest="$_path"
  while [ "${_rest#*/}" != "$_rest" ]; do
    _prefix="${_prefix:+$_prefix/}${_rest%%/*}"
    _rest="${_rest#*/}"
    if { [ -L "$_prefix" ] || { [ -e "$_prefix" ] && [ ! -d "$_prefix" ]; }; } \
       && ! git cat-file -e "$PRE:$_prefix" 2>/dev/null; then
      echo "error: the queue's worktree has an untracked $_prefix where grafting $BRANCH puts a directory ($_path), which would delete it; move it out of the way"
      finish 3
    fi
  done
done <<<"$_added"
# Detached at the current commit first (writes no files), so the reset moves HEAD and not $BASE.
# HOOKS OFF on the reset: it runs none today, and the flag matches the fast-forward's below.
if ! git switch --detach -q >"$LOGS/switch.log" 2>&1; then
  echo "error: could not detach the queue's worktree to graft $BRANCH — git said: $(sed -n 1p "$LOGS/switch.log")"
  finish 3
fi
if ! git -c core.hooksPath=/dev/null reset --hard -q "$GRAFT" >"$LOGS/reset.log" 2>&1; then
  echo "error: could not move the queue's worktree onto the graft of $BRANCH ($BASE has not moved) — git said: $(sed -n 1p "$LOGS/reset.log")"
  finish 3
fi

# THE GRAFT, NAMED BEFORE ANY CANDIDATE CODE RUNS. When jkb runs the queue (`MQ_RECORDS=caller`), its
# land gate reads the commit to move in from THIS line, and from the FIRST such line only: everything
# printed after it is the gate's, which is the candidate's own code and could print a line of the same
# shape. So it is printed here, after the graft is built and the worktree is on it, and before the
# first gate command. The trailing tips line below stays for a person and is read by nothing.
if [ "$RECORDS" = caller ]; then
  echo "merge-queue: graft $PRE $GRAFT"
fi

# 2. GATE THE GRAFT WHILE IT IS STILL DETACHED, before $BASE is allowed to move.
#
# The order used to be ff-then-gate, and the window between them is minutes: build.sh, test.sh and
# now the shell suites, with a container-wide CARGO_TARGET_DIR. task-swarm.js serialises only the
# merge stage, so Implement and Review run throughout it — and it tells each implementer to cut
# from the integration branch. So a group could branch from commits that had passed nothing, the
# gate could then go red, step 4 would `reset --hard "$PRE"`, and those commits would live on in
# somebody else's history and be carried back in under their name: the second group ejects for a
# defect it did not write, and if the first failure was intermittent the rejected code lands
# silently.
#
# The worktree at $GRAFT is byte-identical to what $BASE becomes, so gating here tests exactly the
# same thing and $BASE only ever advances to a commit that has already passed. That also deletes
# both `git reset --hard "$PRE"` rollbacks: there is nothing to roll back, because nothing moved.
# A rollback that never runs cannot fail silently, which is one of the two ways the old shape went
# wrong (the other was that its status was discarded).
#
# THE SHELL SUITES ARE PART OF IT. It was `build.sh && test.sh` — cargo only — so nothing under
# `scripts/tests/` could block a landing, which is most of what this branch built. NOT `check.sh`:
# that also runs `clippy --all-features` and `cargo deny`, both of which fetch crates, and the
# swarm runs behind an egress firewall where they cannot complete, so it would eject every
# candidate for a fact about the network. Those two stay CI's job.
#
# THE CRATES, FETCHED FIRST, WHEN jkb RUNS THE QUEUE (`MQ_RECORDS=caller`), for both gates. The land
# gate's CARGO_HOME is the land area's own `cargo/`, which starts empty after any landing that did not
# land (the cache rule), and its jail reaches the network only through the container's egress
# firewall. So before any step builds: (a) `cargo fetch --locked --offline` — once a landing has
# landed, the cache holds everything and the network is never touched; (b) else PROBE both crates.io
# hosts, before any network fetch, and exit 10 when either does not accept a connection; (c) else
# `cargo fetch --locked`, up to three tries; (d) after three failures, probe again: both hosts
# reachable means the failure is the candidate's (a stale lockfile under --locked, a version crates.io
# does not serve, a cargo config that repoints the source), an eject at `fetch`; either unreachable,
# exit 10. On the graft, so it fetches exactly the lockfile the gate builds. Outside caller mode (the
# swarm's queue in the dev container, an operator's `jkb task land`) nothing changes: those build from
# the container's ~/.cargo, offline, and this is not called. The pauses between the network tries
# are MQ_FETCH_PAUSES (seconds); in caller mode the jail's allowlisted environment is the only one,
# so only this suite's runs set it. CARGO_NET_OFFLINE is not set after: a later need of the network
# would then be an eject blamed on the candidate, where online it would most likely succeed.
FETCH_ATTEMPTS=3
case "$FETCH_PAUSES" in *[!0-9\ ]*) FETCH_PAUSES="10 30" ;; esac
# _crates_reachable — whether both crates.io hosts accept a connection; when one does not, prints
# `<host>: <curl's message>`. A connection is the question, not the status that comes back (no -f).
# `-q` first, so no .curlrc is read.
_crates_reachable() {
  local url host msg
  for url in https://index.crates.io/config.json https://static.crates.io/; do
    host="${url#https://}"; host="${host%%/*}"
    if ! msg="$(curl -q -sS -o /dev/null --connect-timeout 10 --max-time 20 "$url" 2>&1)"; then
      msg="$(printf '%s' "$msg" | head -1 | LC_ALL=C tr -d '\000-\037\177' | cut -c1-200)"
      echo "$host: ${msg:-curl failed}"
      return 1
    fi
  done
  return 0
}
# _no_network <why> — back to $BASE, and exit 10: nothing was judged.
_no_network() {
  if ! git switch "$BASE" >"$LOGS/switch.log" 2>&1; then
    echo "stall: the gate could not reach crates.io ($1), and this worktree could not be returned to $BASE — it is left detached at $GRAFT, which nothing judged. Clear it by hand. git said: $(sed -n 1p "$LOGS/switch.log")"
    finish 4
  fi
  echo "stall: the gate could not reach crates.io ($1); nothing was judged"
  finish 10
}
_fetch_crates() {
  local t0 i pause why
  t0=$(date +%s)
  if cargo fetch --locked --offline >"$LOGS/fetch.log" 2>&1 9>&-; then
    echo "gate: fetch took $(( $(date +%s) - t0 ))s (offline, from the land area's cache)"
    return 0
  fi
  why="$(_crates_reachable)" || _no_network "$why"
  # shellcheck disable=SC2086 # the pauses are words, split on purpose
  set -- $FETCH_PAUSES
  i=0
  while [ "$i" -lt "$FETCH_ATTEMPTS" ]; do
    i=$((i + 1))
    echo "==> cargo fetch --locked (try $i of $FETCH_ATTEMPTS)" >>"$LOGS/fetch.log"
    if cargo fetch --locked >>"$LOGS/fetch.log" 2>&1 9>&-; then
      echo "gate: fetch took $(( $(date +%s) - t0 ))s"
      return 0
    fi
    if [ "$i" -lt "$FETCH_ATTEMPTS" ]; then
      pause="${1:-0}"; [ "$#" -gt 0 ] && shift
      sleep "$pause"
    fi
  done
  why="$(_crates_reachable)" || _no_network "$why"
  # Both hosts answer, so the fetch's failure is the candidate's: an eject at `fetch`, read from
  # fetch.log like any step's.
  _step=fetch
  if ! git switch "$BASE" >"$LOGS/switch.log" 2>&1; then
    echo "stall: THE GATE FAILED at fetch after $(( $(date +%s) - t0 ))s (these commits did NOT pass) and this worktree could not be returned to $BASE — it is left detached at $GRAFT and the next run will fail at startup. Do NOT fast-forward $BASE onto it: the commits are ungated. Clear it by hand. git said: $(sed -n 1p "$LOGS/switch.log")"
    finish 4
  fi
  _gate_eject "$(( $(date +%s) - t0 ))"
  finish 2
}
if [ "$RECORDS" = caller ] && [ "$FETCHED" != 1 ] && [ "$GATE" != recorded ]; then
  _fetch_crates
fi
start=$(date +%s)
# THE UI HALF IS THE FOURTH STEP (the "landing gate runs the Electron smoke tests" design): the app's
# build, every ui/ test, and the Electron smokes REQUIRED, on an export of exactly this commit
# (`scripts/ui-gate.sh --export`), never in place — a checkout's node_modules on the repos bind are the
# host's. Its status is read on its own: 1 is the candidate's (an eject), 3 is "cannot run here" (exit
# 8, a stall). A candidate without the script is an eject naming it: removing a gate step is an
# operator action, outside the queue, as for the shell-suite floor. The wire test measures the jkb
# `build.sh` just built, where CARGO_TARGET_DIR says it is (the land gate's jail sets it; the dev
# container's pool does); with none set the queue names none, and that test is not required. What a
# crash leaves (the smokes' crash dumps, the memory samples) goes beside ui.log, in $LOGS/ui.
UI_EXPORT="${QUEUE_DIR%/merge-queue}/ui-gate/$_key"
SHOTS="$LOGS/screenshots/$GRAFT"
_ui_rc=0
_ui_missing=""
_fast_missing=""
# THE STEP RUNNING, for the eject line (`_gate_eject`): each step sets it as it starts, in this shell
# (the gate functions run in it, not in a subshell), so after a red gate it names the step that
# failed. The fast gate is one step, `fast`, whose log `_gate_eject` reads by check.sh's own steps.
_step=""
# _fast_gate — the FAST tier (`--gate fast`): first the shell-suite floor as a COUNT, without running
# the suites (a branch that deletes one still ejects: CI would not notice a deletion), then the
# candidate's own `check.sh --fast` against $PRE, so the change it measures is exactly this landing's
# diff. Recorded as a check run through `jkb check run` when jkb is reachable and not the land
# runner's (which records the landing itself and holds no credential); its steps come from check.sh's
# own ledger.
# _suite_floor_check — the shell-suite floor as a COUNT, without running the suites: the first check of
# the fast and the recorded gate alike.
_suite_floor_check() {
  local n=0 floor t
  floor="$(_suite_floor "$BASE_REF")"
  for t in ./scripts/tests/*.test.sh; do [ -f "$t" ] && n=$((n + 1)); done
  if [ "$n" -lt "$floor" ]; then
    echo "gate: found $n shell suite(s) under scripts/tests; ${BASE} carries $floor. Removing a suite is an operator action, outside the queue."
    return 1
  fi
}
_fast_gate() {
  _step=fast
  _suite_floor_check || return 1
  [ -f ./scripts/check.sh ] || { echo "gate: scripts/check.sh is missing"; _fast_missing=1; return 1; }
  if [ "$RECORDS" != caller ] && command -v "$JKB" >/dev/null 2>&1; then
    "$JKB" check run --base "$PRE" -- ./scripts/check.sh --fast --base "$PRE"
  else
    ./scripts/check.sh --fast --base "$PRE"
  fi
}
# _recorded_gate — the RECORDED tier (`--gate recorded`, `MQ_RECORDS=caller` only): jkb admitted the
# landing on a recorded fast-tier pass of exactly this head and the land gate checked its base, so
# nothing builds or runs here; only the shell-suite floor is counted, which a pass measured from an
# older base could not have seen.
_recorded_gate() {
  _step=recorded
  _suite_floor_check
}
_full_gate() {
  { _step=build; ./scripts/build.sh >"$LOGS/build.log" 2>&1 9>&-; } \
       && { _step=test; env ${_TEST_ENV[@]+"${_TEST_ENV[@]}"} ./scripts/test.sh >"$LOGS/test.log" 2>&1 9>&-; } \
       && { _step=shell; _shell_suites_pass "$(_suite_floor "$BASE_REF")" >"$LOGS/shell.log" 2>&1 9>&-; } \
       && { _step=ui; [ -f ./scripts/ui-gate.sh ] || { echo "gate: scripts/ui-gate.sh is missing" >"$LOGS/ui.log"; _ui_rc=1; _ui_missing=1; false; }; } \
       && { JKB_REQUIRE_ELECTRON_SMOKE=1 JKB_GATE_COMMIT="$GRAFT" JKB_SMOKE_SHOTS="$SHOTS" JKB_UI_LOGS="$LOGS/ui" \
              JKB_BIN="${CARGO_TARGET_DIR:+$CARGO_TARGET_DIR/debug/jkb}" \
              bash ./scripts/ui-gate.sh --export "$UI_EXPORT" >"$LOGS/ui.log" 2>&1 9>&-
            _ui_rc=$?; [ "$_ui_rc" -eq 0 ]; }; }
# _command_gate — a `command` land profile's gate (`MQ_KIND=command`, the header), for either tier:
# `prepare`, each MQ_PREPARE bundler directory's `bundle install --local` (the measured offline form:
# gems from $BUNDLE_CACHE_PATH, which the fetch jail filled), then `check`, the stored gate itself.
# pnpm needs no prepare: the command's own `pnpm install` runs offline against the fetched store.
_command_gate() {
  local p dir
  _step=prepare
  : >"$LOGS/prepare.log"
  for p in ${_PREPARE_DIRS[@]+"${_PREPARE_DIRS[@]}"}; do
    dir="${p#bundler:}"
    echo "==> bundle install --local ($dir)" >>"$LOGS/prepare.log"
    (cd "./$dir" && bundle install --local) >>"$LOGS/prepare.log" 2>&1 9>&- || return 1
  done
  _step=check
  bash -c "$GATE_CMD" >"$LOGS/check.log" 2>&1 9>&-
}
# THE GATE'S OWN SCRIPT, WHEN THE CANDIDATE CHANGES IT. A stored gate is the repository's own code, so
# a candidate can edit it to pass: the review is the guard, and this line makes the change visible in
# the landing too. The script is the command's first word, when the graft holds a file there.
if [ "$KIND" = command ]; then
  _gate_script="${GATE_CMD%%[[:space:]]*}"
  _gate_script="${_gate_script#./}"
  if [ -n "$_gate_script" ] && git cat-file -e "$GRAFT:$_gate_script" 2>/dev/null \
     && ! git diff --quiet "$PRE" "$GRAFT" -- "$_gate_script" 2>/dev/null; then
    echo "gate: the candidate changes $_gate_script"
  fi
fi
if [ "$KIND" = command ]; then
  _command_gate
elif [ "$KIND" = none ]; then
  echo "gate: none — this landing is UNVERIFIED (the operator's profile)"
elif [ "$GATE" = recorded ]; then
  _recorded_gate >"$LOGS/check-recorded.log" 2>&1 9>&-
elif [ "$GATE" = fast ]; then
  _fast_gate >"$LOGS/check-fast.log" 2>&1 9>&-
else
  _full_gate
fi
_gate_rc=$?
GATE_SECS=$(( $(date +%s) - start ))
if [ "$_gate_rc" -ne 0 ]; then
  # THE RECOVERY SWITCH IS CHECKED TOO, and this line used to end `|| true`. Step 2's own comment
  # names "its status was discarded" as one of the two ways the old shape went wrong, and then
  # discarded one. A refusal here is not exotic: the gate has just run for minutes in this tree —
  # an interrupted cargo, a file the operator opened to read the logs this message points them
  # at, anything leaving a tracked modification — and `git switch` declines rather than
  # overwriting it. Swallowed, HEAD stays detached at $GRAFT, and the NEXT run dies at step 0's
  # `git switch "$BASE"` with exit 3, which the swarm reads as the implementer's problem. Every
  # branch behind it then ejects for a wedged worktree, and each group burns its retry budget to
  # `open`. Before the reorder the gate ran with HEAD already on $BASE, so there was no switch
  # here to fail; the reorder is what made this reachable.
  # ITS OWN LOG FILE. This appended to the graft's shared log with `>>` while the message read line
  # 1 of it — and `git rebase` wrote there first, so the operator was told `git said: HEAD is up
  # to date.` while the switch's actual refusal sat on lines 2-4 unread. Deterministic: a
  # successful rebase always writes something. The wider rule is that `sed -n 1p` on a shared log
  # is a claim about who wrote it last, and this script has more than one writer.
  if ! git switch "$BASE" >"$LOGS/switch.log" 2>&1; then
    echo "stall: THE GATE FAILED${_step:+ at $_step} after $(( $(date +%s) - start ))s (these commits did NOT pass) and this worktree could not be returned to $BASE — it is left detached at $GRAFT and the next run will fail at startup. Do NOT fast-forward $BASE onto it: the commits are ungated. Clear it by hand. git said: $(sed -n 1p "$LOGS/switch.log")"
    finish 4
  fi
  [ -d "$SHOTS" ] && echo "merge-queue: screenshots $SHOTS"
  if [ "$_ui_rc" -eq 3 ]; then
    echo "stall: the gate could not run its ui half here, so nothing moved — $(grep -m1 '^ui-gate: cannot run here' "$LOGS/ui.log" 2>/dev/null || echo "ui-gate said why in $LOGS/ui.log")"
    finish 8
  fi
  if [ -n "$_fast_missing" ]; then
    echo "eject: the candidate has no scripts/check.sh, so the fast gate cannot run — removing a gate step is an operator action, outside the queue"
    finish 2
  fi
  if [ -n "$_ui_missing" ]; then
    echo "eject: the candidate has no scripts/ui-gate.sh, so the gate's ui half cannot run — removing a gate step is an operator action, outside the queue"
    finish 2
  fi
  _test_eject || _gate_eject "$(( $(date +%s) - start ))"
  finish 2
fi
[ -d "$SHOTS" ] && echo "merge-queue: screenshots $SHOTS"

# 3. Green — put $BASE on the gated commit.
#
# CHECKED. Step 1 detached HEAD, releasing $BASE for the whole gate, so the
# conclusion reached before that — "this worktree holds $BASE" — is long stale. If another
# worktree claimed the branch meanwhile this switch fails, HEAD stays detached AT $GRAFT and the
# fast-forward below trivially succeeds because it is already there: the script would print
# `landed:` and record the landing while $BASE never moved a commit.
# GIT'S REASON, NOT OURS. This message used to assert "another worktree holds it" as fact, and
# that is only one of the causes: `git switch` also refuses a tracked modification the checkout
# would overwrite, and a held `index.lock`. An operator told the wrong cause runs `git worktree
# list`, sees nothing, and concludes the queue is confused — while git's own sentence sits unread
# in the log. So the causes are offered, not asserted, and git's first line is printed.
# ONE LINE, LABEL FIRST. The line before the outcome line is what a coordinator reports as the
# queue's detail, so a message split across several `echo`s hands it — and `swarm-status.sh`, which
# truncates it to 60 characters — whichever fragment happened to be last.
# One of these arms ended on `git said: …`, with no label and no arm, so the sentence
# `classifyMerge` was rewritten to defer to never reached a person at all.
if ! git switch "$BASE" >"$LOGS/switch.log" 2>&1; then
  echo "stall: the graft PASSED the gate, but $BASE could not be checked out again — another worktree may hold it, this tree may have changes the switch would overwrite, or an index.lock is held. git said: $(sed -n 1p "$LOGS/switch.log")"
  finish 4
fi
# NOTHING TO ADD IS ASKED OF THE CONTENT, NOT OF THE COMMIT COUNT — and it is asked HERE, after
# the graft, because at entry the two cases that reach an identical tree cannot be told apart.
#
# The entry check counts commits, and MEASURED on git 2.51.1 that is not the same question:
# `git rebase` drops a commit that BECOMES empty but keeps one that STARTED empty. So a branch
# carrying a single `git commit --allow-empty` passed the entry check, rebased to a commit whose
# tree equals $BASE's, sailed through the gate, fast-forwarded $BASE by a commit that changes
# nothing, missed the HEAD==PRE arm below, and reported an ordinary landing — closing the group
# and unblocking its dependents with nothing implemented.
#
# Comparing TREES catches both arrivals in one question: the commits dropped as empty because an
# earlier entry landed the same content, and the commits that were empty to begin with. Neither
# advances $BASE, and both are reported in the words below rather than as a graft.
if git diff --quiet "$PRE" "$GRAFT"; then
  _record "note: could not record the landing of $BRANCH" "$PRE"
  _tips
  echo "landed: $BRANCH → $BASE (no new content; $BASE already has everything this branch adds)$(_tier_note)"
  finish 0
fi
# HOOKS OFF. A fast-forward fires `post-merge`, which in this repository runs setup.sh —
# cargo-installing the jkb binary, rebuilding the extension, reinstalling the watcher service.
# Measured: the hook fires on `merge --ff-only`, and `-c core.hooksPath=/dev/null` suppresses it
# while the merge still happens. Even now that the gate has already passed, the queue is not the
# place to reinstall an operator's tooling mid-run.
if ! git -c core.hooksPath=/dev/null merge --ff-only "$GRAFT" >"$LOGS/ff.log" 2>&1; then
  echo "stall: the graft PASSED the gate, but the fast-forward of $BASE onto it failed. git said: $(sed -n 1p "$LOGS/ff.log")"
  finish 4
fi
# ...AND THE BASE MUST HAVE MOVED, which after the tree check above should be unreachable: a
# fast-forward that leaves HEAD where it was means $GRAFT was already an ancestor, and then the
# trees were equal and we took that arm. Kept as a belt to the tree check's braces, because the
# thing it is guarding against — printing `landed:` and calling `jkb task landed` over a base
# that never moved — closes a whole group and unblocks its dependents, and a guard that is merely
# redundant costs one comparison.
if [ "$(git rev-parse HEAD)" = "$PRE" ]; then
  _record "note: could not record the landing of $BRANCH" "$PRE"
  _tips
  echo "landed: $BRANCH → $BASE (no new commits; its content was already in $BASE)$(_tier_note)"
  finish 0
fi

# 4. Record that jkb itself grafted this branch (design D48), which is what closes the group's
# tasks and what lets a later `jkb task review record` of $BASE credit them: a landing is an EVENT
# jkb wrote, not something a reader infers from the commit graph.
#
# A failure here is reported and never fails the queue -- the commits ARE in $BASE either way, and
# the repair is one command. stdout is noise; stderr is not: the verb names any task it could not
# close (open subtasks, most often), and swallowing that would leave the caller believing a whole
# group was done.
_record "note: could not record the landing of $BRANCH (the graft itself is done)" "$GRAFT"
_tips
echo "landed: $BRANCH → $BASE in $(( $(date +%s) - start ))s$(_tier_note)"
finish 0
