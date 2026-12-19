#!/usr/bin/env bash
# Deterministic merge-queue step (design D27.6): integrate ONE reviewer-approved branch
# into the base feature branch by replaying its commits onto the base (a rebase built in the
# object database, see step 1) + fast-forward (linear history, no merge commit, no branch-name
# artifact), then run the gate. NO agent, NO reasoning — a merge train.
#
#   ./scripts/merge-queue.sh <branch> <base> <worktree>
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
#               missing — a person (or the coordinator's next review pass) supplies it.
#   4  stall   — this worktree needs a human. Three arms reach it, and they do NOT all mean the
#               graft passed, so every message says which: (a) the gate passed but <base> could
#               not be checked out again, (b) the gate passed but the fast-forward was refused,
#               (c) THE GATE FAILED and the worktree could not be returned to <base>, leaving it
#               detached at an UNGATED commit. An operator told "the graft passed" in case (c)
#               would fast-forward <base> onto commits that failed — the ungated landing this
#               file's reorder exists to prevent — so the distinction is in the text, not only
#               here. Not the implementer's problem in any of the three, which is why it is not
#               1: the swarm hands 1 back as "rebase and fix your branch".
#   7  stall   — another merge-queue run holds this repository's queue: one landing at a time, held by
#               a lock (`flock`, below) rather than by the caller remembering not to file two. Nothing
#               was read or moved. Not an eject: the implementer has nothing to fix; the branch is
#               filed again once the holder's result arrives. The run REFUSES rather than waits: a
#               waiting run holds a run-request slot, and its timeout would race the holder's gate.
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
# (commit-tree does no stripspace); the committer of every rewritten commit is whoever runs the
# queue, as with rebase. The author is the raw one, never mailmapped. A commit's `encoding` header
# is not carried: this repository's commits are UTF-8, and case_parity compares the message bytes.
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
_shell_suites_pass() {
    local floor="$1" t rc=0 n=0
    for t in ./scripts/tests/*.test.sh; do
        [ -f "$t" ] || continue
        n=$((n + 1))
        bash "$t" || rc=1
    done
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

BRANCH="${1:?usage: merge-queue.sh <branch> <base> <worktree>}"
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
    3 | 4 | 5 | 6 | 7) echo stall ;;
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
# Outside the dev container it is a no-op.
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
# HOW FULL THE BUILD POOL IS (dev container only), so its growth shows in every queue run's output.
# Here, at the start, and not beside the outcome line: the coordinator reads the line BEFORE the
# outcome line as the run's detail (workflow/agents.json), so nothing may come between them. In a
# subshell and `|| true`, so it cannot change the outcome.
(jkb_pool_report) 2>/dev/null || true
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
if ! "$JKB" task landed "$BRANCH" --onto "$BASE" --head "$HEAD_SHA" --check >"$LOGS/approval.log" 2>&1; then
  echo "stall: no reviewer approved $BRANCH's head, so nothing was grafted — run a review round of this head (or the operator waives it). jkb said: $(tr '\n' ' ' <"$LOGS/approval.log")"
  finish 6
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
start=$(date +%s)
if ! { ./scripts/build.sh >"$LOGS/build.log" 2>&1 9>&- \
       && ./scripts/test.sh >"$LOGS/test.log" 2>&1 9>&- \
       && _shell_suites_pass "$(_suite_floor "$BASE_REF")" >"$LOGS/shell.log" 2>&1 9>&-; }; then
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
    echo "stall: THE GATE FAILED after $(( $(date +%s) - start ))s (these commits did NOT pass) and this worktree could not be returned to $BASE — it is left detached at $GRAFT and the next run will fail at startup. Do NOT fast-forward $BASE onto it: the commits are ungated. Clear it by hand. git said: $(sed -n 1p "$LOGS/switch.log")"
    finish 4
  fi
  echo "eject: gate failed after $(( $(date +%s) - start ))s (see the logs in $LOGS)"
  finish 2
fi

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
  "$JKB" task landed "$BRANCH" --onto "$BASE" --head "$HEAD_SHA" >/dev/null \
    || echo "note: could not record the landing of $BRANCH"
  echo "landed: $BRANCH → $BASE (no new content; $BASE already has everything this branch adds)"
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
  "$JKB" task landed "$BRANCH" --onto "$BASE" --head "$HEAD_SHA" >/dev/null \
    || echo "note: could not record the landing of $BRANCH"
  echo "landed: $BRANCH → $BASE (no new commits; its content was already in $BASE)"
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
"$JKB" task landed "$BRANCH" --onto "$BASE" --head "$HEAD_SHA" >/dev/null \
  || echo "note: could not record the landing of $BRANCH (the graft itself is done)"
echo "landed: $BRANCH → $BASE in $(( $(date +%s) - start ))s"
finish 0
