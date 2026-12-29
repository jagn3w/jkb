#!/usr/bin/env bash
# fast-tier-paths: scripts/setup.sh scripts/lib.sh scripts/hooks/*
# Regression test for scripts/lib.sh's global post-merge chainer: `install_chainer`'s four
# outcomes, and the installed chainer's actual dispatch.
#
# Why it exists: while the body and the three install arms were a heredoc inline in setup.sh,
# nothing could execute them. Reverting the dispatch line to `--git-dir` left the whole gate
# green while every `git pull` inside a worktree silently stopped running the repo hook —
# and check.sh and ci.yml both justify the shell-test stage on the claim that setup.sh's
# installs are not reachable from a Rust test. They were not reachable from anything.
#
# Case 4 is the must-fix from review pass 3: ownership used to be `grep -q` for a comment
# line, so a user's edits to jkb's own chainer still matched and the refresh arm replaced
# their file unattended, with no backup, on an ordinary `git pull`.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/lib.sh
. "$repo_root/scripts/lib.sh"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work/home"

# --- 1. install, then re-install ---------------------------------------------------------
case1() {
    local d="$work/fresh" got
    mkdir -p "$d"
    got="$(install_chainer "$d/post-merge")"
    if [ "$got" = "installed" ] && [ -x "$d/post-merge" ]; then
        ok "a fresh directory: installed"
    else
        fail "fresh: outcome" "got '$got', executable=$([ -x "$d/post-merge" ] && echo yes || echo no)"
    fi
    got="$(install_chainer "$d/post-merge")"
    [ "$got" = "up-to-date" ] \
        && ok "running it again: up-to-date" \
        || fail "fresh: idempotence" "second run reported '$got'"
}

# --- 1b. right bytes, wrong mode ----------------------------------------------------------
# `up-to-date` is the only arm that skips install_exec, so it is the only one where the mode
# is not set as a side effect. A restore from backup or an `rsync` without `-p` lands here at
# 644; git skips a non-executable hook, so reporting "up to date" would mean the repo hook
# silently never runs — the exact failure the chainer exists to prevent.
case1b() {
    local d="$work/mode" got before
    mkdir -p "$d"
    chainer_body post-merge >"$d/post-merge"
    chmod 644 "$d/post-merge"
    before="$(inode_of "$d/post-merge")"
    got="$(install_chainer "$d/post-merge")"
    # The replacement must be a rename. `cp`/`> "$dest"` leave the inode alone and rewrite it
    # underneath whoever is reading — or executing — the old file, and the mode and content
    # assertions below pass either way, which is how every call-site mutation survived.
    if [ -n "$before" ] && [ "$(inode_of "$d/post-merge")" != "$before" ]; then
        ok "the re-install replaced it by rename, not in place"
    else
        fail "mode: inode" "the destination kept inode $before — it was rewritten in place"
    fi
    if [ "$got" = "up-to-date" ]; then
        fail "mode: outcome" "reported up-to-date for a chainer git will not execute"
    else
        ok "a non-executable chainer is not reported healthy"
    fi
    [ -x "$d/post-merge" ] \
        && ok "and it is made executable" \
        || fail "mode: still 644" "the chainer is still not executable after install_chainer"
}

# --- 2. a chainer from before the worktree fix is upgraded -------------------------------
case2() {
    local d="$work/legacy" got before
    mkdir -p "$d"
    chainer_body_v1 >"$d/post-merge"
    chmod 755 "$d/post-merge"
    before="$(inode_of "$d/post-merge")"
    got="$(install_chainer "$d/post-merge")"
    if [ -n "$before" ] && [ "$(inode_of "$d/post-merge")" != "$before" ]; then
        ok "the upgrade replaced it by rename, not in place"
    else
        fail "legacy: inode" "the destination kept inode $before — it was rewritten in place"
    fi
    if [ "$got" = "refreshed" ] && chainer_body post-merge | cmp -s - "$d/post-merge"; then
        ok "a known older body: refreshed to the current one"
    else
        fail "legacy: outcome" "got '$got'; body updated=$(chainer_body post-merge | cmp -s - "$d/post-merge" && echo yes || echo no)"
    fi
}

# --- 3. somebody else's file is never touched --------------------------------------------
case3() {
    local d="$work/stranger" got before
    mkdir -p "$d"
    printf '#!/bin/sh\n# my own hook\necho mine\n' >"$d/post-merge"
    before="$(cat "$d/post-merge")"
    got="$(install_chainer "$d/post-merge")"
    if [ "$got" = "foreign" ] && [ "$(cat "$d/post-merge")" = "$before" ]; then
        ok "a stranger's chainer: foreign, untouched"
    else
        fail "stranger: outcome" "got '$got'; file changed=$([ "$(cat "$d/post-merge")" = "$before" ] && echo no || echo YES)"
    fi
}

# --- 4. OUR chainer WITH THE USER'S EDITS IN IT is never touched either -------------------
# The must-fix. `grep -q 'Global post-merge chainer'` matched this file, because the comment
# it looked for is still there — so the refresh arm replaced it and printed success.
case4() {
    local d="$work/edited" got before
    mkdir -p "$d"
    { chainer_body post-merge | sed '$d'; printf 'direnv reload 2>/dev/null || true\nexit 0\n'; } >"$d/post-merge"
    chmod 755 "$d/post-merge"
    before="$(cat "$d/post-merge")"
    got="$(install_chainer "$d/post-merge")"
    if [ "$got" != "foreign" ]; then
        fail "edited: outcome" "our body plus a user's line reported '$got' — it is not ours to replace"
    elif [ "$(cat "$d/post-merge")" != "$before" ]; then
        fail "edited: destructive" "the user's edits were overwritten"
    else
        ok "our body with a user's edits: foreign, their line survives"
    fi
    grep -q 'direnv reload' "$d/post-merge" \
        || fail "edited: lost" "the user's line is gone from the file"
}

# --- 5. a destination that is a directory -------------------------------------------------
# A directory-style hook manager keeps `post-merge/` as a folder of scripts. `mv` would move
# our temp file inside it and report success.
case5() {
    local d="$work/dirdest" got
    mkdir -p "$d/post-merge"
    got="$(install_chainer "$d/post-merge" 2>/dev/null)"
    if [ "$got" = "foreign" ] && [ -z "$(ls -A "$d/post-merge")" ]; then
        ok "a directory where the chainer goes: foreign, nothing written into it"
    else
        fail "dirdest: outcome" "got '$got'; directory now holds: $(ls -A "$d/post-merge" | tr '\n' ' ')"
    fi
}

# --- 6. the installed chainer really dispatches, including from a worktree -----------------
# The dispatch line itself: `--git-dir` here is the pass-2 bug, and in a worktree it resolves
# to a directory that holds no hooks.
case6() {
    local d="$work/dispatch" hooks main wt out
    mkdir -p "$d"
    hooks="$d/globalhooks"; mkdir -p "$hooks"
    install_chainer "$hooks/post-merge" >/dev/null

    main="$d/main"
    git_q init -q "$main" >/dev/null 2>&1
    git_q -C "$main" commit -q --allow-empty -m init
    # The repo hook the chainer must find, in the directory git actually runs hooks from.
    printf '#!/bin/sh\necho REPO-HOOK-RAN\n' >"$(git_hooks_dir "$main")/post-merge"
    chmod 755 "$(git_hooks_dir "$main")/post-merge"

    out="$(cd "$main" && "$hooks/post-merge" 2>&1)"
    [ "$out" = "REPO-HOOK-RAN" ] \
        && ok "the installed chainer dispatches to the repo hook" \
        || fail "dispatch: checkout" "expected REPO-HOOK-RAN, got '$out'"

    wt="$d/wt"
    git_q -C "$main" worktree add -q "$wt" -b side >/dev/null 2>&1
    # git runs a hook from the top of the working tree, so that is where the chainer runs.
    out="$(cd "$wt" && "$hooks/post-merge" 2>&1)"
    [ "$out" = "REPO-HOOK-RAN" ] \
        && ok "the installed chainer dispatches from inside a worktree" \
        || fail "dispatch: worktree" "expected REPO-HOOK-RAN, got '$out'"
}

# --- 7. install_git_hooks: the whole block setup.sh runs, in a worktree ------------------
# Pass 4's coverage gap: every test drove the helpers, nothing drove the block that calls
# them, so reverting the hooks directory to `--git-dir` left the entire gate green while the
# headline fix was undone. The oracle is git's own answer.
case7() {
    local d="$work/block" main wt out hook before
    mkdir -p "$d"
    main="$d/main"
    git_q init -q "$main" >/dev/null 2>&1
    git_q -C "$main" commit -q --allow-empty -m init
    git_q -C "$main" worktree add -q "$d/wt" -b side >/dev/null 2>&1
    wt="$d/wt"
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    # An EXISTING hook, so the install is a replacement and the inode assertion below has a
    # "before". This is the headline bug's own call site: a pull runs the hook, the hook runs
    # setup.sh, and setup.sh installs that hook — `cp` there rewrites the running script's
    # inode and the shell resumes at a byte offset that no longer means what it meant.
    printf '#!/bin/sh\necho OLD\n' >"$(git_hooks_dir "$wt")/post-merge"
    chmod 755 "$(git_hooks_dir "$wt")/post-merge"
    before="$(inode_of "$(git_hooks_dir "$wt")/post-merge")"

    # Run it the way a session does: against the WORKTREE, which is where the bug lived.
    out="$(install_git_hooks "$wt" "$d/src/post-merge")"
    hook="${out#repo-hook=}"; hook="${hook%%$'\n'*}"
    if [ "$hook" = "$(git -C "$wt" rev-parse --git-path hooks/post-merge)" ]; then
        ok "install_git_hooks puts the hook where git runs hooks from, from a worktree"
    else
        fail "block: path" "installed at '$hook', git runs '$(git -C "$wt" rev-parse --git-path hooks/post-merge)'"
    fi
    [ -x "$hook" ] && ok "and it is executable" || fail "block: mode" "$hook is not executable"

    if [ -n "$before" ] && [ "$(inode_of "$hook")" != "$before" ]; then
        ok "and replaced the old hook by rename, not in place"
    else
        fail "block: inode" "the hook kept inode $before — it was rewritten under any process running it"
    fi

    # No core.hooksPath here, so git reads .git/hooks itself: no chainer to install. There IS
    # an exclude= line — the sweep runs on every path, which is what stops a block outliving
    # the setting that created it — and it must report nothing to hide.
    case "$out" in
        *chainer=*) fail "block: extra" "reported a chainer with no core.hooksPath: $out" ;;
        *) ok "with no core.hooksPath it installs only the repo hook" ;;
    esac
    case "$out" in
        *"exclude=none (no core.hooksPath"*) ok "and says there is nothing of ours to hide" ;;
        *) fail "block: exclude" "expected exclude=none (no core.hooksPath…), got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$out" in
        *"dispatch=direct"*) ok "and the verdict is that git runs it directly" ;;
        *) fail "block: verdict" "expected dispatch=direct, got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
}

# --- 8. install_git_hooks does not hide a chainer it does not own -------------------------
# Two adjacent statements used to take opposite positions: `foreign` says the file is not
# ours to touch, and the exclude ran anyway — hiding the user's own hook from `git status`
# and `git add -A` permanently.
case8() {
    local d="$work/foreignblock" repo out
    mkdir -p "$d"
    repo="$d/repo"
    git_q init -q "$repo" >/dev/null 2>&1
    git_q -C "$repo" commit -q --allow-empty -m init
    git_q -C "$repo" config core.hooksPath .githooks
    mkdir -p "$repo/.githooks"
    printf '#!/bin/sh\n# my own hook\n' >"$repo/.githooks/post-merge"
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"

    out="$(install_git_hooks "$repo" "$d/src/post-merge")"
    case "$out" in
        *"chainer=foreign"*) ok "a foreign chainer is reported as foreign" ;;
        *) fail "foreign: outcome" "expected chainer=foreign, got: $out" ;;
    esac
    # `exclude=added`/`kept` here would take the opposite position on ownership from the line
    # above: jkb declaring the file not its to touch and then writing a permanent ignore rule
    # for it. Matched on the states, not on the ABSENCE of a key — `exclude=` is emitted on
    # every run that reaches a chainer, so "no exclude line" would be a guard that cannot fire.
    case "$out" in
        *"exclude=added"*|*"exclude=kept"*)
            fail "foreign: excluded" "jkb hid a chainer it had just declared not its own" ;;
        *exclude=*) ok "and it is not added to .git/info/exclude" ;;
        *) fail "foreign: no verdict" "no exclude= line at all: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    grep -q 'my own hook' "$repo/.githooks/post-merge" \
        && ok "the user's hook is untouched" \
        || fail "foreign: clobbered" "the user's hook was overwritten"
}

# --- 9. install_git_hooks outside a git repo ---------------------------------------------
# setup.sh renders `error=` as a warning and carries on. Untested, that arm was a branch
# wearing the costume of a safeguard.
case9() {
    local d="$work/norepo" out status
    mkdir -p "$d/plain"
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    out="$(install_git_hooks "$d/plain" "$d/src/post-merge" 2>/dev/null)"; status=$?
    if [ "$status" -ne 0 ]; then
        ok "outside a git repo it fails"
    else
        fail "norepo: status" "reported success outside a repo"
    fi
    case "$out" in
        error=*) ok "and says why, in the form setup.sh renders" ;;
        *) fail "norepo: output" "expected an error= line, got: '$out'" ;;
    esac
    [ -e "$d/plain/hooks" ] \
        && fail "norepo: wrote" "it created a hooks directory outside a repo" \
        || ok "and writes nothing"
}


# --- 10. the ordinary path, end to end: install -> up-to-date -> refresh -> foreign --------
# Pass 5's must-fix twice over. Nothing drove `install_git_hooks` down the arm that INSTALLS
# a chainer — case 7 has no core.hooksPath, case 8 starts foreign, case 9 is not a repo — so
# mutating lib.sh's `installed|up-to-date|refreshed)` to `never-matches-this)` left 40/40
# assertions ok. That arm is the whole exclusion composition, on the ordinary configuration
# of every machine that sets core.hooksPath globally.
#
# And step 4 is the other must-fix: the exclude rule was written once and never revisited, so
# a user who replaced jkb's chainer with their own hook had it git-ignored for ever — run 2
# said `foreign`, left run 1's rule in place, and `git status` went silent.
#
# Each step also pipes its own report through `render_git_hooks_report`, so the arms setup.sh
# used to hold inline are executed rather than re-parsed by the test.
case10() {
    local d="$work/lifecycle" r out rendered chainer before
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    # RELATIVE, so git resolves the chainer inside the working tree and exclusion is in play.
    git_q -C "$r" config core.hooksPath .githooks
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    chainer="$r/.githooks/post-merge"

    # 1. first run — installs the chainer and hides it.
    out="$(install_git_hooks "$r" "$d/src/post-merge")"
    case "$out" in
        *"chainer=installed $chainer"*) ok "an ordinary core.hooksPath: the chainer is installed" ;;
        *) fail "life: install" "got: $(printf '%s' "$out" | tr '\n' '|')"; return ;;
    esac
    case "$out" in
        *"exclude=added /.githooks/post-merge"*) ok "and hidden from git status" ;;
        *) fail "life: exclude" "expected exclude=added, got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$out" in
        *"dispatch=chained"*) ok "and the verdict is that the repo hook will run" ;;
        *) fail "life: verdict" "expected dispatch=chained, got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    [ -z "$(git_q -C "$r" status --porcelain)" ] \
        && ok "so the tree is clean and a session can land" \
        || fail "life: dirty" "still dirty: $(git_q -C "$r" status --porcelain | tr '\n' ' ')"
    rendered="$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)"
    case "$rendered" in
        *"core.hooksPath is set, so this is required"*"added to .git/info/exclude"*)
            ok "and setup.sh's rendering of it says both" ;;
        *) fail "life: render install" "rendered: $(printf '%s' "$rendered" | tr '\n' '|')" ;;
    esac

    # 2. second run — idempotent, and the rule is not duplicated.
    out="$(install_git_hooks "$r" "$d/src/post-merge")"
    case "$out" in
        *"chainer=up-to-date"*"exclude=kept /.githooks/post-merge"*)
            ok "running it again: up-to-date, rule kept" ;;
        *) fail "life: idempotent" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    [ "$(grep -c '^/\.githooks/post-merge$' "$r/.git/info/exclude")" = "1" ] \
        && ok "and the pattern appears exactly once" \
        || fail "life: duplicate" "appears $(grep -c '^/\.githooks/post-merge$' "$r/.git/info/exclude") times"

    # 3. a chainer from before the worktree fix — the `refreshed` outcome word, by rename.
    chainer_body_v1 >"$chainer"; chmod 755 "$chainer"
    before="$(inode_of "$chainer")"
    out="$(install_git_hooks "$r" "$d/src/post-merge")"
    case "$out" in
        *"chainer=refreshed"*) ok "an older chainer is refreshed through the block" ;;
        *) fail "life: refresh" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    [ -n "$before" ] && [ "$(inode_of "$chainer")" != "$before" ] \
        && ok "and by rename, so a running chainer keeps its bytes" \
        || fail "life: refresh inode" "the chainer kept inode $before"

    # 4. the user replaces it with their own hook. jkb must stop hiding it.
    printf '#!/bin/sh\n# my own post-merge\ndirenv reload\n' >"$chainer"
    out="$(install_git_hooks "$r" "$d/src/post-merge")"
    case "$out" in
        *"chainer=foreign"*"exclude=retracted /.githooks/post-merge"*)
            ok "replacing the chainer: foreign, and the exclude rule is retracted" ;;
        *) fail "life: retract" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    if [ -n "$(git_q -C "$r" status --porcelain)" ]; then
        ok "so the user's own hook is visible to git again"
    else
        fail "life: still hidden" "the user's hook is still hidden by a rule jkb wrote"
    fi
    grep -q 'direnv reload' "$chainer" \
        && ok "and their file was not touched" \
        || fail "life: clobbered" "the user's hook was overwritten"
    # Exactly one exclude line: the retraction. Falling through to the "is anything else
    # hiding it?" question after retracting our own block would add a second, contradictory
    # line about the same pattern.
    [ "$(printf '%s\n' "$out" | grep -c '^exclude=')" = "1" ] \
        && ok "and says one thing about that pattern, not two" \
        || fail "life: two exclude lines" "$(printf '%s\n' "$out" | grep '^exclude=' | tr '\n' '|')"
    case "$out" in
        *"dispatch=unknown"*) ok "and the verdict is unknown, not dead — a foreign chainer may dispatch" ;;
        *) fail "life: foreign verdict" "expected dispatch=unknown, got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    rendered="$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)"
    case "$rendered" in
        *"was not written by jkb"*"dropped from .git/info/exclude"*"the repo hook never runs"*)
            ok "and the rendering says all three" ;;
        *) fail "life: render foreign" "rendered: $(printf '%s' "$rendered" | tr '\n' '|')" ;;
    esac
}

# --- 10c. the sweep: a block is reconciled wherever core.hooksPath goes next ---------------
# Reconciling only the path being installed was not reconciliation. Change `core.hooksPath`
# and the old block stayed for ever; unset it and the early return meant no `exclude=` line
# was emitted at all, so nothing was ever retracted. A hook the user later wrote at either
# old path was then invisible to `git status` with nothing attributing that to jkb — which is
# the harm the whole function exists to end.
case10c() {
    local d="$work/sweep" r out
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"

    git_q -C "$r" config core.hooksPath .githooks
    install_git_hooks "$r" "$d/src/post-merge" >/dev/null

    # Moved.
    git_q -C "$r" config core.hooksPath .otherhooks
    out="$(install_git_hooks "$r" "$d/src/post-merge")"
    case "$out" in
        *"exclude=retracted /.githooks/post-merge"*) ok "moving core.hooksPath retracts the old block" ;;
        *) fail "sweep: move" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$out" in
        *"exclude=added /.otherhooks/post-merge"*) ok "and adds the new one" ;;
        *) fail "sweep: new" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    [ "$(grep -c '^/\.githooks/post-merge$' "$r/.git/info/exclude")" = "0" ] \
        && ok "and the old pattern is gone from the file" \
        || fail "sweep: stale" "file: $(tr '\n' '|' <"$r/.git/info/exclude")"

    # Unset entirely: git reads .git/hooks itself, so nothing of ours should remain.
    git_q -C "$r" config --unset core.hooksPath
    out="$(install_git_hooks "$r" "$d/src/post-merge")"
    case "$out" in
        *"exclude=retracted /.otherhooks/post-merge"*) ok "unsetting it retracts the last block too" ;;
        *) fail "sweep: unset" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    if ! grep -q '^# jkb:' "$r/.git/info/exclude"; then
        ok "and no marker of ours is left in the file"
    else
        fail "sweep: marker" "file: $(tr '\n' '|' <"$r/.git/info/exclude")"
    fi
    # A hook the user now writes at an old path must be visible to them. Asserted against
    # `check-ignore` on THAT path, not against `git status` being non-empty: step 2 left
    # `.otherhooks/` untracked, so the porcelain output was already non-empty and the
    # assertion could not have failed.
    mkdir -p "$r/.githooks"; printf '#!/bin/sh\ndirenv reload\n' >"$r/.githooks/post-merge"
    if git_q -C "$r" check-ignore -q .githooks/post-merge; then
        fail "sweep: hidden" "a hook at the old path is still ignored"
    else
        ok "so a hook they write at an old path is visible to git again"
    fi
}

# --- 10d. an unresolvable core.hooksPath is not reported as the good verdict ---------------
# `git config --get` exits 1 for "not set" and 128 for "set to something I cannot expand" —
# a `~someuser/hooks` for an account absent on this machine, the ordinary state of a shared
# ~/.gitconfig. Folding the second into the first reported `dispatch=direct`, which the
# renderer prints nothing for: a clean bill of health for a repo in which git resolves no
# hooks path at all.
case10d() {
    local d="$work/unreadable" r out rendered user
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    user="jkb-no-such-account-$$"
    # A jkb block already in the file. The end-to-end halves of the `undecided` fix — the
    # helper's word and the caller's mapping arm — were both revertible with the whole gate
    # green, because the only case that drove `undecided` called `reconcile_exclude` by hand,
    # which is the half that was never wrong. With either reverted, this repo has every jkb
    # block retracted on an unattended post-merge run.
    printf '%s\n/.githooks/post-merge\n' "$(exclude_marker post-merge)" >>"$r/.git/info/exclude"
    git_q -C "$r" config core.hooksPath "~$user/hooks"
    if git -C "$r" config --get --path core.hooksPath >/dev/null 2>&1; then
        skip "this git expands ~$user without failing"
        return
    fi

    out="$(install_git_hooks "$r" "$d/src/post-merge" 2>/dev/null)"
    case "$out" in
        *"dispatch=unreadable"*) ok "a core.hooksPath git cannot resolve: reported unreadable" ;;
        *) fail "unreadable: verdict" "got: $(printf '%s' "$out" | tr '\n' '|')"; return ;;
    esac
    case "$out" in
        *"dispatch=direct"*) fail "unreadable: direct" "reported the good verdict for a repo git runs no hooks in" ;;
        *) ok "and not as direct, which is rendered silently" ;;
    esac
    rendered="$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)"
    case "$rendered" in
        *"cannot be expanded on this machine"*) ok "and the rendering names this cause" ;;
        *) fail "unreadable: render" "rendered: $(printf '%s' "$rendered" | tr '\n' '|')" ;;
    esac

    # And nothing was swept on the strength of an answer git refused to give.
    case "$out" in
        *"exclude=undecided"*) ok "the exclude decision is reported undecided, not none" ;;
        *) fail "unreadable: exclude" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$out" in
        *"exclude=retracted"*) fail "unreadable: swept" "it retracted a block it could not decide about" ;;
        *) ok "and no block is reported as retracted" ;;
    esac
    grep -qxF '/.githooks/post-merge' "$r/.git/info/exclude" \
        && ok "and the block that was there is still there" \
        || fail "unreadable: gone" "file: $(tr '\n' '|' <"$r/.git/info/exclude")"
}

# --- 10e. the same directory, spelled differently -----------------------------------------
# "core.hooksPath points at git's own hooks directory" was literal string equality, so a
# trailing slash — or a symlink, or a `..` — put back the message this guard was added to
# remove: jkb calling the hook it wrote microseconds earlier foreign, and warning that the
# repo hook may never run, about a configuration whose true verdict is `direct`.
case10e() {
    local d="$work/spelling" r out
    mkdir -p "$d"
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    for spelling in trailing-slash dotdot; do
        r="$d/$spelling"
        git_q init -q "$r" >/dev/null 2>&1
        git_q -C "$r" commit -q --allow-empty -m init
        case "$spelling" in
            trailing-slash) git_q -C "$r" config core.hooksPath "$(git_hooks_dir "$r")/" ;;
            dotdot)         git_q -C "$r" config core.hooksPath "$(git_hooks_dir "$r")/../hooks" ;;
        esac
        out="$(install_git_hooks "$r" "$d/src/post-merge" 2>/dev/null)"
        case "$out" in
            *"dispatch=direct"*) ok "core.hooksPath as $spelling: still direct" ;;
            *) fail "spelling: $spelling" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
        esac
        case "$out" in
            *chainer=foreign*) fail "spelling: $spelling foreign" "it called its own hook foreign" ;;
            *) ok "and it does not call its own hook foreign" ;;
        esac
    done
}

# --- 10f. `exposed` is a claim about OUR file, so a foreign chainer may not make it ---------
# The derivation knows only the path, so it cannot tell that jkb installed nothing there. For
# a `foreign` chainer it warned — on every unattended pull — that jkb's chainer was dirtying a
# tree, about a file the user wrote and jkb had refused to touch three lines earlier. It also
# took the opposite position from the pattern branch, which for `foreign` sets want=no and
# stays silent.
case10f() {
    local d="$work/foreignexposed" m out
    mkdir -p "$d"
    m="$d/main"
    git_q init -q "$m" >/dev/null 2>&1
    git_q -C "$m" commit -q --allow-empty -m init
    git_q -C "$m" worktree add -q "$d/wt" -b side >/dev/null 2>&1
    mkdir -p "$d/wt/.githooks"
    git_q -C "$m" config core.hooksPath "$d/wt/.githooks"

    # THE POSITIVE HALF FIRST. Asserting only that `exposed` is absent passes just as well
    # when the gate suppresses it unconditionally — which is the state the code was in: the
    # downgrade read `want`, which the pattern-empty rule had already collapsed to `no`, so
    # `exposed` was unreachable and jkb's own chainer in a worktree went back to being
    # reported as nothing at all.
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    rm -f "$d/wt/.githooks/post-merge"
    out="$(install_git_hooks "$m" "$d/src/post-merge")"
    case "$out" in
        *"chainer=installed"*"exclude=exposed"*)
            ok "jkb's OWN chainer in a linked worktree is reported exposed" ;;
        *) fail "foreignexposed: positive" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)" in
        *"chainer there is not hidden"*"$d/wt"*)
            ok "and the warning names the tree that will read dirty" ;;
        *) fail "foreignexposed: positive render" "$(printf '%s\n' "$out" | render_git_hooks_report 2>&1 | tr '\n' '|')" ;;
    esac

    # Now the user's own file at the same path.
    printf '#!/bin/sh\n# my own hook\ndirenv reload\n' >"$d/wt/.githooks/post-merge"
    out="$(install_git_hooks "$m" "$d/src/post-merge")"
    case "$out" in
        *"chainer=foreign"*) ok "a foreign chainer in a linked worktree is reported foreign" ;;
        *) fail "foreignexposed: premise" "got: $(printf '%s' "$out" | tr '\n' '|')"; return ;;
    esac
    case "$out" in
        *"exclude=exposed"*)
            fail "foreignexposed: claim" "jkb claimed its own chainer is exposed, about a file it refused to touch" ;;
        *) ok "and jkb does not claim the file there is one it installed" ;;
    esac
    # And the same run must not warn about a tree it did not dirty.
    case "$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)" in
        *"chainer there is not hidden"*)
            fail "foreignexposed: render" "it warned about jkb's chainer dirtying the tree" ;;
        *) ok "nor warn about dirtying a tree with it" ;;
    esac
    grep -q 'direnv reload' "$d/wt/.githooks/post-merge" \
        && ok "and the user's hook is untouched" \
        || fail "foreignexposed: clobbered" "the user's hook was overwritten"
}

# --- 10g. a failed install is unknown ownership, not proven not-ours -----------------------
# `ours` was two-valued, so a chainer install that FAILED counted as proven not-jkb's: the run
# asserted "the file at that path is not one jkb wrote" about a file jkb had written, and
# dropped the dirty-worktree warning with it. Three lines up, the `failed` arm's own comment
# says the file there may well be a chainer jkb wrote — the code spelled that unknown as a
# definite no.
case10g() {
    local d="$work/failedowner" m out
    if [ "$(id -u)" = "0" ]; then
        skip "an unwritable directory cannot be simulated as root"
        return
    fi
    mkdir -p "$d"
    m="$d/main"
    git_q init -q "$m" >/dev/null 2>&1
    git_q -C "$m" commit -q --allow-empty -m init
    git_q -C "$m" worktree add -q "$d/wt" -b side >/dev/null 2>&1
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    # jkb's own OLD chainer body in a linked worktree, in a directory it cannot rewrite: the
    # refresh fails, so ownership is unknown rather than disproven.
    mkdir -p "$d/wt/.githooks"
    chainer_body_v1 >"$d/wt/.githooks/post-merge"; chmod 755 "$d/wt/.githooks/post-merge"
    git_q -C "$m" config core.hooksPath "$d/wt/.githooks"
    chmod 555 "$d/wt/.githooks"

    out="$(install_git_hooks "$m" "$d/src/post-merge" 2>/dev/null)"
    chmod 755 "$d/wt/.githooks"

    case "$out" in
        *"chainer=failed"*) ok "a chainer jkb cannot refresh is reported failed" ;;
        *) fail "failedowner: premise" "got: $(printf '%s' "$out" | tr '\n' '|')"; return ;;
    esac
    case "$out" in
        *"not one jkb wrote"*)
            fail "failedowner: claim" "it asserted the file is not jkb's, about one jkb wrote" ;;
        *) ok "and jkb does not claim the file is not its own" ;;
    esac
    case "$out" in
        *"exclude=exposed"*) ok "and the dirty-worktree warning still stands" ;;
        *) fail "failedowner: silent" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac

    # THE OTHER HALF OF `failed`, where the claim is wrong: an install that leaves NOTHING at
    # the path. `exposed` is a claim about a file, so it must be asked of the file — otherwise
    # the report says "the chainer there is not hidden … that working tree will read dirty"
    # beside `dispatch=dead` ("nothing runnable is at …") about an empty directory in a clean
    # tree. Reproduced end to end before the fix.
    local e="$d/empty"
    git_q init -q "$e/main" >/dev/null 2>&1
    git_q -C "$e/main" commit -q --allow-empty -m init
    git_q -C "$e/main" worktree add -q "$e/wt" -b side >/dev/null 2>&1
    mkdir -p "$e/wt/.githooks"                       # exists, EMPTY, unwritable
    git_q -C "$e/main" config core.hooksPath "$e/wt/.githooks"
    chmod 555 "$e/wt/.githooks"
    out="$(install_git_hooks "$e/main" "$d/src/post-merge" 2>/dev/null)"
    chmod 755 "$e/wt/.githooks"

    case "$out" in
        *"chainer=failed"*"dispatch=dead"*) ok "an install that leaves nothing is failed and dead" ;;
        *) fail "empty: premise" "got: $(printf '%s' "$out" | tr '\n' '|')"; return ;;
    esac
    case "$out" in
        *"exclude=exposed"*)
            fail "empty: contradiction" "it claimed a chainer is visible in a tree that is clean and a path that is empty" ;;
        *) ok "and does not also claim a chainer is visible there" ;;
    esac
    [ -z "$(git_q -C "$e/wt" status --porcelain)" ] \
        && ok "the worktree really is clean, so there was nothing to warn about" \
        || fail "empty: dirty" "$(git_q -C "$e/wt" status --porcelain | tr '\n' ' ')"
    # The POSITIVE half. Asserting only the absence of `exposed` leaves three other words that
    # would keep the suite green — `undecided` among them, which warns "could not work out what
    # to hide … nothing was changed" on every pull in a clean tree.
    case "$out" in
        *"exclude=none (nothing was installed at that path"*)
            ok "and reports none, naming why there is nothing of ours there" ;;
        *) fail "empty: word" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)" in
        *"could not work out what to hide"*|*"not hidden from git"*)
            fail "empty: render" "it warned about hiding, in a clean tree with an empty path" ;;
        *) ok "and the rendering says nothing about hiding at all" ;;
    esac
}

# --- 10h. an unrecognised `want` refuses instead of sweeping -------------------------------
# The fall-through was the `no` branch, which SWEEPS. A caller typo — or a fifth word added at
# one site and forgotten at the other, which is exactly the edit two rounds ago made — would
# silently retract every block jkb owns and then print a line the renderer reads as "nothing
# was changed". Every renderer here has a warning default arm; the one consumer that can
# destroy the user's file had none.
case10h() {
    local d="$work/badwant" r got
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    printf '%s\n/.githooks/post-merge\n' "$(exclude_marker post-merge)" >>"$r/.git/info/exclude"

    got="$(reconcile_exclude "$r" post-merge "" Unknown "undecided (x)")"
    case "$got" in
        "exclude=failed (unrecognised want"*) ok "an unrecognised want is refused" ;;
        *) fail "badwant: state" "got: $(printf '%s' "$got" | tr '\n' '|')" ;;
    esac
    grep -qxF '/.githooks/post-merge' "$r/.git/info/exclude" \
        && ok "and nothing of the user's file is touched" \
        || fail "badwant: swept" "the block was retracted: $(tr '\n' '|' <"$r/.git/info/exclude")"
    case "$got" in
        *retracted*) fail "badwant: retracted" "it reported a retraction" ;;
        *) ok "and no retraction is reported" ;;
    esac
}

# --- 10i. a derivation word the caller does not know must not sweep -----------------------
# The refusal added for this lives in `reconcile_exclude`, at the one point that cannot see the
# failure it was written for: the caller's `*)` arm set `pattern=""`, the funnel collapsed that
# to a perfectly recognised `want=no`, and the callee's guard never ran — so jkb's own block
# was retracted and the renderer warned about the unknown word AFTER the file had changed.
# Adding a fifth word to the derivation is exactly the edit made two rounds ago.
case10i() {
    local d="$work/fifthword" r out ex
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath .githooks
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    ex="$r/.git/info/exclude"
    printf '%s\n/.githooks/post-merge\n' "$(exclude_marker post-merge)" >>"$ex"

    # A word nobody taught the caller, supplied the way a future edit would supply it.
    out="$(
        git_hooks_exclude_pattern() { printf 'refused (a word nobody taught the caller)\n'; }
        install_git_hooks "$r" "$d/src/post-merge" 2>/dev/null
    )"
    grep -qxF '/.githooks/post-merge' "$ex" \
        && ok "an unrecognised derivation word does not sweep jkb's own block" \
        || fail "fifthword: swept" "the block is gone: $(tr '\n' '|' <"$ex")"
    case "$out" in
        *"exclude=retracted"*) fail "fifthword: retracted" "it reported a retraction" ;;
        *) ok "and reports no retraction" ;;
    esac
    case "$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)" in
        *unrecognised*) ok "and the renderer surfaces the word it does not know" ;;
        *) fail "fifthword: silent" "$(printf '%s\n' "$out" | render_git_hooks_report 2>&1 | tr '\n' '|')" ;;
    esac
}

# --- 10j. a relative core.hooksPath with no working tree has no anchor at all --------------
# MEASURED FROM THREE DIRECTORIES on git 2.51.1: with no working tree git resolves a relative
# value against the INVOKING PROCESS'S cwd — `git --git-dir=B rev-parse --git-path
# hooks/post-merge` answers `<cwd>/.githooks/post-merge`, and `git hook run` executes whatever
# copy is under that cwd. A round called the git dir "git's own rule" here, on a measurement
# taken with the cwd SET TO the git dir, which cannot tell the two apart; jkb then installed a
# chainer there and reported the good verdict while a pull in a linked worktree ran a path that
# did not exist. There is nothing to resolve to, so jkb refuses and names the repair.
case10j() {
    local d="$work/norelbase" out
    mkdir -p "$d"
    git_q init -q --bare "$d/b.git" >/dev/null 2>&1
    git_q -C "$d/b.git" config core.hooksPath .githooks
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    # A live block a worktree run would have added, plus a stale sibling. Leaving `want` at
    # its `no` default here retracts the live one — so the same configuration answers two ways
    # depending on which directory setup.sh was pointed at, which is the flip-flop the
    # derivation exists to prevent. The stale one must still go.
    printf '%s\n/.githooks/post-merge\n%s\n/.old/post-merge\n' \
        "$(exclude_marker post-merge)" "$(exclude_marker post-merge)" >>"$d/b.git/info/exclude"
    out="$(install_git_hooks "$d/b.git" "$d/src/post-merge" 2>/dev/null)"

    # Measured from three cwds on git 2.51.1: with no working tree a relative value follows
    # the invoking process's directory, so there is no one place to install a chainer. jkb
    # guessed the git dir for one round — on a measurement taken with the cwd set to the git
    # dir, which cannot tell the two apart — and reported the good verdict while a `git pull`
    # in a linked worktree ran a path that did not exist.
    case "$out" in
        *chainer=*) fail "norelbase: guessed" "it installed a chainer at a path git does not fix" ;;
        *) ok "a relative hooksPath with no working tree: no chainer is guessed at" ;;
    esac
    case "$out" in
        *"dispatch=unanchored"*) ok "and the verdict names the reason: there is no anchor" ;;
        *) fail "norelbase: verdict" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    # The reason must not name a step that never ran. `undecided`'s text was written when a
    # failed chainer install was its only producer, so this path — where no chainer is
    # attempted at all — sent the operator hunting an install failure that did not happen.
    case "$out" in
        *"the chainer install failed"*)
            fail "norelbase: wrong reason" "it blamed a chainer install that never ran" ;;
        *"no working tree; nothing was decided"*) ok "and the exclude reason names this cause, not a chainer install" ;;
        *) fail "norelbase: reason" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)" in
        *"whatever directory the pulling process is in"*"run setup.sh from a working tree"*)
            ok "and the rendering states the cause and its repair" ;;
        *) fail "norelbase: render" "$(printf '%s\n' "$out" | render_git_hooks_report 2>&1 | tr '\n' '|')" ;;
    esac
    [ -z "$(ls -A "$d/b.git/.githooks" 2>/dev/null)" ] \
        && ok "and nothing was written where it might not be looked for" \
        || fail "norelbase: wrote" "$(ls -A "$d/b.git/.githooks" | tr '\n' ' ')"
    grep -qxF '/.githooks/post-merge' "$d/b.git/info/exclude" \
        && ok "a block a worktree run added survives a run against the bare dir" \
        || fail "norelbase: flip" "it retracted the block: $(tr '\n' '|' <"$d/b.git/info/exclude")"
    grep -qxF '/.old/post-merge' "$d/b.git/info/exclude" \
        && fail "norelbase: stale" "the stale sibling survived" \
        || ok "while the stale sibling is still swept"
}

# --- 10k. core.hooksPath set to the empty string is not "not set" --------------------------
# Measured: `config --get --path` exits 0 printing nothing, git resolves the hook to
# `/post-merge`, and `git hook run post-merge` answers "cannot find a hook named post-merge" —
# the repo hook is dead. Folded into "not set", the run reported `dispatch=direct`, which the
# renderer prints nothing for: the post-merge automation silently off.
case10k() {
    local d="$work/emptyhooks" r out empty_out ex
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath ""
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    ex="$r/.git/info/exclude"
    printf '%s\n/.githooks/post-merge\n' "$(exclude_marker post-merge)" >>"$ex"

    out="$(install_git_hooks "$r" "$d/src/post-merge" 2>/dev/null)"
    empty_out="$out"          # the sibling block below reassigns `out`
    case "$out" in
        *"dispatch=direct"*) fail "empty: direct" "it reported the silent good verdict for a dead hook" ;;
        *"dispatch=unreadable"*) ok "an empty core.hooksPath is not reported as no override" ;;
        *) fail "empty: verdict" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    # `dispatch=unreadable` covers TWO causes that differ on exactly the question the sweep
    # asks, so the verdict must not decide it. An EMPTY value establishes a great deal —
    # nothing of ours is anywhere — so a stale block is swept, which is the whole point of the
    # sweep. Deciding `want` from the verdict instead of from the derivation would be right
    # for the sibling cause and would strand this one for ever: round 4's original harm,
    # restored while fixing round 12's.
    case "$out" in
        *"exclude=retracted /.githooks/post-merge"*) ok "a stale block is swept: nothing of ours is anywhere" ;;
        *) fail "empty: not swept" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    grep -qxF '/.githooks/post-merge' "$ex" \
        && fail "empty: still there" "the stale block survived" \
        || ok "and it is gone from the file"

    # The SIBLING cause, which establishes nothing and must therefore touch nothing.
    local u="$d/unexpandable"
    git_q init -q "$u" >/dev/null 2>&1
    git_q -C "$u" commit -q --allow-empty -m init
    printf '%s\n/.githooks/post-merge\n' "$(exclude_marker post-merge)" >>"$u/.git/info/exclude"
    git_q -C "$u" config core.hooksPath "~jkb-no-such-account-$$/hooks"
    if git -C "$u" config --get --path core.hooksPath >/dev/null 2>&1; then
        skip "this git expands ~jkb-no-such-account-$$ without failing"
    else
        out="$(install_git_hooks "$u" "$d/src/post-merge" 2>/dev/null)"
        case "$out" in
            *"exclude=undecided"*) ok "an unexpandable value establishes nothing and says so" ;;
            *) fail "unexp: state" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
        esac
        grep -qxF '/.githooks/post-merge' "$u/.git/info/exclude" \
            && ok "and its block is left exactly where it was" \
            || fail "unexp: swept" "the block was retracted under an unestablished answer"
    fi
    # `$empty_out`, not `$out`: the sibling block reassigned it, so this asserted the OTHER
    # repo's report under this label — and both causes render through the same arm, so it
    # passed either way.
    case "$(printf '%s\n' "$empty_out" | render_git_hooks_report 2>&1)" in
        *"set to the empty string"*"--show-origin"*) ok "and the operator is told why, with a check that can show it" ;;
        *) fail "empty: render" "$(printf '%s\n' "$empty_out" | render_git_hooks_report 2>&1 | tr '\n' '|')" ;;
    esac
}

# --- 11. the report survives `set -e`, and never claims a hook was skipped -----------------
# Two findings. The report used to reach setup.sh only because the call happened to be
# written `… || true`, which disables `set -e` for the whole function body; without it the
# subshell died inside `install_chainer` and setup.sh printed the repo hook and nothing else,
# while core.hooksPath was set and that hook was therefore dead. And the failure was reported
# as `error=`, which setup.sh renders "skipping hook install" — directly under the line
# saying the hook was installed.
case11() {
    local d="$work/seterr" r out rendered
    if [ "$(id -u)" = "0" ]; then
        skip "an unwritable directory cannot be simulated as root"
        return
    fi
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    mkdir -p "$d/ro"
    git_q -C "$r" config core.hooksPath "$d/ro"
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    # Exists, so `mkdir -p` succeeds; unwritable, so install_exec's mktemp fails.
    chmod 555 "$d/ro"

    # A CHILD shell with `set -euo pipefail`, which is what setup.sh runs under. Sourcing the
    # harness under `set -e` is not an option — `fail` increments and continues by design —
    # so the difference is covered here rather than assumed.
    out="$(bash -euo pipefail -c '. "$1/scripts/lib.sh"; install_git_hooks "$2" "$3"' _ \
        "$repo_root" "$r" "$d/src/post-merge" 2>/dev/null)"
    chmod 755 "$d/ro"

    case "$out" in
        *repo-hook=*) ok "under set -e the repo hook is still reported" ;;
        *) fail "seterr: hook" "got: $(printf '%s' "$out" | tr '\n' '|')"; return ;;
    esac
    case "$out" in
        *"chainer=failed"*) ok "and so is the chainer failure, instead of the shell dying on it" ;;
        *) fail "seterr: chainer" "the report stopped early: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$out" in
        *"dispatch=dead"*) ok "and the verdict says the hook just installed will not run" ;;
        *) fail "seterr: verdict" "expected dispatch=dead, got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    # `error=` means nothing was done, so it must never follow a line saying something was.
    case "$out" in
        *error=*) fail "seterr: error=" "a chainer failure was reported as error=, which renders 'skipping hook install'" ;;
        *) ok "and it is not reported as error=, which would say the install was skipped" ;;
    esac
    rendered="$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)"
    case "$rendered" in
        *"skipping hook install"*)
            fail "seterr: render" "the rendering says the hook install was skipped, under a line saying it was installed" ;;
        *"git will NOT run the repo hook above"*)
            ok "and the rendering states the consequence" ;;
        *) fail "seterr: render" "rendered: $(printf '%s' "$rendered" | tr '\n' '|')" ;;
    esac
}

# --- 10b. the two verdicts the world can contradict ---------------------------------------
# `dispatch=` is derived from what is actually at the chainer path, and both of these were
# wrong when first written. `core.hooksPath` pointing at the directory git would have used
# anyway is not a chainer situation — the hook just installed is the one git runs — and
# reporting it as `foreign` warns that a file jkb wrote seconds earlier was not written by
# jkb. And `[ -x ]` is true of a DIRECTORY, so a directory-style hook manager's `post-merge/`
# was called `unknown` ("this may well dispatch") when it is the one case that provably
# cannot.
case10b() {
    local d="$work/verdicts" r out
    mkdir -p "$d"

    r="$d/selfpath"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    git_q -C "$r" config core.hooksPath "$(git_hooks_dir "$r")"
    out="$(install_git_hooks "$r" "$d/src/post-merge")"
    case "$out" in
        *"dispatch=direct"*) ok "core.hooksPath aimed at git's own hooks directory: direct" ;;
        *) fail "verdict: selfpath" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$out" in
        *chainer=*) fail "verdict: selfpath chainer" "it reported a chainer against the hook it had just installed" ;;
        *) ok "and no chainer is claimed against the hook it just installed" ;;
    esac

    r="$d/dirchainer"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath .githooks
    mkdir -p "$r/.githooks/post-merge"      # a directory-style hook manager owns the path
    out="$(install_git_hooks "$r" "$d/src/post-merge" 2>/dev/null)"
    case "$out" in
        *"dispatch=dead"*) ok "a directory where the chainer goes: dead, not unknown" ;;
        *) fail "verdict: dirchainer" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
}

# --- 11b. the override directory itself cannot be created ---------------------------------
# Concern 4's own reproduction (`core.hooksPath=/etc/githooks-nope`, a root-owned parent).
# This arm printed `error=cannot create …` AFTER `repo-hook=`, and setup.sh renders `error=`
# as "skipping hook install" — so it said the hook was installed and then that the install
# was skipped, while the state that actually mattered (core.hooksPath is set, no chainer
# exists, so git will never run the hook just reported) was stated nowhere.
case11b() {
    local d="$work/nomkdir" r out rendered
    if [ "$(id -u)" = "0" ]; then
        skip "an uncreatable directory cannot be simulated as root"
        return
    fi
    mkdir -p "$d/parent"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath "$d/parent/githooks"
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    chmod 555 "$d/parent"

    out="$(install_git_hooks "$r" "$d/src/post-merge" 2>/dev/null)"
    chmod 755 "$d/parent"

    case "$out" in
        *repo-hook=*"chainer=failed"*) ok "an uncreatable hooks directory: the chainer is reported failed" ;;
        *) fail "nomkdir: report" "got: $(printf '%s' "$out" | tr '\n' '|')"; return ;;
    esac
    case "$out" in
        *error=*) fail "nomkdir: error=" "reported error= after repo-hook=, which renders 'skipping hook install'" ;;
        *) ok "and not as error=, which claims nothing was done" ;;
    esac
    case "$out" in
        *"dispatch=dead"*) ok "and the verdict says the repo hook will not run" ;;
        *) fail "nomkdir: verdict" "expected dispatch=dead, got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    rendered="$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)"
    case "$rendered" in
        *"skipping hook install"*) fail "nomkdir: render" "the rendering contradicts the line above it" ;;
        *"git will NOT run the repo hook above"*) ok "and the rendering says so where a person reads it" ;;
        *) fail "nomkdir: render" "rendered: $(printf '%s' "$rendered" | tr '\n' '|')" ;;
    esac
}

# --- 11c. the SUCCESS path under `set -e` too ---------------------------------------------
# case11 and case11b both make `install_chainer` fail, so `install_git_hooks` takes
# `want=skip` and never calls `reconcile_exclude` at all — including its retraction, which
# `cp -p`s and `mv`s over a file of the user's rules and is the newest, most write-dangerous
# code here. The parity case11's own comment claims ("covered here rather than assumed") did
# not cover it.
case11c() {
    local d="$work/seterrok" r out
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath .githooks
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"

    out="$(bash -euo pipefail -c '
        . "$1/scripts/lib.sh"
        install_git_hooks "$2" "$3"                       # install + add
        install_git_hooks "$2" "$3"                       # up-to-date + kept
        printf "#!/bin/sh\ndirenv reload\n" >"$2/.githooks/post-merge"
        install_git_hooks "$2" "$3"                       # foreign + RETRACTION
    ' _ "$repo_root" "$r" "$d/src/post-merge" 2>/dev/null)"

    case "$out" in
        *"exclude=added"*"exclude=kept"*"exclude=retracted"*)
            ok "the whole lifecycle runs to completion under set -euo pipefail" ;;
        *) fail "seterrok: lifecycle" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    [ "$(printf '%s\n' "$out" | grep -c '^dispatch=')" = "3" ] \
        && ok "and every run emits its verdict rather than dying part-way" \
        || fail "seterrok: verdicts" "got $(printf '%s\n' "$out" | grep -c '^dispatch=') verdicts from 3 runs"
}

# --- 11d. a failed chainer install still sweeps the blocks it is not undecided about -------
# MF3. The `want=skip` arm returned without reconciling at all, so a stale block for a path
# that is no longer the chainer's survived for ever — and the failing precondition is itself
# persistent, so "the next successful run reconciles it" never comes. A failed install decides
# nothing about THIS pattern; it decides nothing about the others either, and they need no
# decision. The reconcile now sits below every arm rather than inside one.
case11d() {
    local d="$work/skipsweep" r out
    if [ "$(id -u)" = "0" ]; then
        skip "an unwritable directory cannot be simulated as root"
        return
    fi
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    # A stale block from a hooksPath that is no longer in use.
    printf '%s\n/.oldhooks/post-merge\n' "$(exclude_marker post-merge)" >>"$r/.git/info/exclude"
    # A core.hooksPath INSIDE the tree — so there is a pattern, and `undecided` is reachable
    # — whose directory exists but cannot be written, so install_chainer fails.
    git_q -C "$r" config core.hooksPath .githooks
    mkdir -p "$r/.githooks"; chmod 555 "$r/.githooks"

    out="$(install_git_hooks "$r" "$d/src/post-merge" 2>/dev/null)"
    chmod 755 "$r/.githooks"

    case "$out" in
        *"chainer=failed"*) ok "a chainer that cannot be installed is still reported failed" ;;
        *) fail "skipsweep: chainer" "got: $(printf '%s' "$out" | tr '\n' '|')"; return ;;
    esac
    case "$out" in
        *"exclude=retracted /.oldhooks/post-merge"*) ok "and the stale block is swept anyway" ;;
        *) fail "skipsweep: sweep" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case "$out" in
        *"exclude=undecided (the chainer install failed; nothing was decided about /.githooks/post-merge)"*)
            ok "while this run's own pattern is left undecided, not retracted" ;;
        *) fail "skipsweep: undecided" "got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    grep -qxF '/.oldhooks/post-merge' "$r/.git/info/exclude" \
        && fail "skipsweep: file" "the stale rule is still in the file" \
        || ok "and it is gone from the file"
}

# --- 12. an exclusion that could not be written says so -----------------------------------
# It used to return success with no output — a failed exclusion spelled exactly like "nothing
# needed". The tree then read dirty, `jkb task land` refused it, and nothing attributed the
# dirt to jkb. `Unknown` is never spelled `no`, and neither is `failed`.
case12() {
    local d="$work/excludefail" r out out2 rendered
    if [ "$(id -u)" = "0" ]; then
        skip "an unwritable file cannot be simulated as root"
        return
    fi
    mkdir -p "$d"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath .githooks
    mkdir -p "$d/src" && printf '#!/bin/sh\necho HOOK\n' >"$d/src/post-merge"
    : >"$r/.git/info/exclude"
    chmod 444 "$r/.git/info/exclude"

    out="$(install_git_hooks "$r" "$d/src/post-merge" 2>/dev/null)"
    chmod 644 "$r/.git/info/exclude"

    # And again with content and NO trailing newline, so the write that fails is the separator
    # rather than the block — a different arm, and the one that would otherwise fuse the
    # user's last rule with our marker if it silently carried on.
    printf '# my rules\n*.log' >"$r/.git/info/exclude"
    chmod 444 "$r/.git/info/exclude"
    out2="$(install_git_hooks "$r" "$d/src/post-merge" 2>/dev/null)"
    chmod 644 "$r/.git/info/exclude"
    case "$out2" in
        *"exclude=failed"*) ok "and so is one whose separator cannot be written" ;;
        *) fail "excludefail: separator" "got: $(printf '%s' "$out2" | tr '\n' '|')" ;;
    esac
    [ "$(cat "$r/.git/info/exclude")" = "$(printf '# my rules\n*.log')" ] \
        && ok "and the user's rules are exactly as they were" \
        || fail "excludefail: damaged" "file is now: $(tr '\n' '|' <"$r/.git/info/exclude")"

    case "$out" in
        *"exclude=failed"*) ok "an exclude file that cannot be written is reported as failed" ;;
        *) fail "excludefail: state" "got: $(printf '%s' "$out" | tr '\n' '|')"; return ;;
    esac
    rendered="$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)"
    case "$rendered" in
        *"could not update .git/info/exclude"*"did not land"*)
            ok "and the rendering says only what is true of every failure" ;;
        *) fail "excludefail: render" "rendered: $(printf '%s' "$rendered" | tr '\n' '|')" ;;
    esac
}

# --- 12b. the other two write failures, on both sides of the reconciliation ---------------
# The add side has a second failure (the `.git/info` directory itself) and the retract side
# has its own (the temp copy it rewrites through). Both were arms nothing drove. The retract
# one matters most: it rewrites a file full of the USER'S rules, so "it did not land" and "it
# landed halfway" must be distinguishable, and only the first is acceptable.
case12b() {
    local d="$work/writefail" r got before_entries before_inode
    if [ "$(id -u)" = "0" ]; then
        skip "unwritable paths cannot be simulated as root"
        return
    fi
    mkdir -p "$d"

    # add side: .git/info is not a directory, so it cannot be created or written into.
    r="$d/noinfo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath .githooks
    mkdir -p "$r/.githooks"; printf '#!/bin/sh\nexit 0\n' >"$r/.githooks/post-merge"
    rm -rf "$r/.git/info"; : >"$r/.git/info"
    got="$(reconcile_exclude "$r" post-merge "/.githooks/post-merge" yes 2>/dev/null)"
    case "$got" in
        exclude=failed*) ok "an exclude directory that cannot be created is reported as failed" ;;
        *) fail "writefail: add" "expected a failed state, got '$got'" ;;
    esac

    # retract side, the write itself: the directory is writable and the FILE is not, so
    # `cp -p` succeeds and hands the temp its 444 mode, and the `printf` that fills it fails.
    # That is the exact line whose status used to be dropped — a partial write (a full disk,
    # a quota) was renamed over every rule the user owns, under the word `retracted`.
    r="$d/rofile"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath .githooks
    mkdir -p "$r/.githooks"; printf '#!/bin/sh\nexit 0\n' >"$r/.githooks/post-merge"
    reconcile_exclude "$r" post-merge "/.githooks/post-merge" yes >/dev/null
    before_entries="$(entries_in "$r/.git/info")"
    before_inode="$(inode_of "$r/.git/info/exclude")"
    chmod 444 "$r/.git/info/exclude"
    got="$(reconcile_exclude "$r" post-merge "/.githooks/post-merge" no 2>/dev/null)"
    chmod 644 "$r/.git/info/exclude"
    case "$got" in
        exclude=failed*) ok "a rewrite whose write fails is reported as failed, not retracted" ;;
        *) fail "writefail: rewrite" "expected a failed state, got '$got'" ;;
    esac
    # NOT "the file still holds every rule": `cp -p` fills the temp with the old content, so
    # a dropped status would `mv` that same content back and the file would look untouched
    # either way. The state word is the assertion that can fail here, and it does — reverting
    # the checked write reports `retracted` above. What is asserted instead is the property
    # this fixture CAN establish: the destination was not replaced at all.
    [ "$before_inode" = "$(inode_of "$r/.git/info/exclude")" ] \
        && ok "and the destination was not replaced" \
        || fail "writefail: replaced" "the exclude file was swapped despite the failed write"
    [ "$(entries_in "$r/.git/info")" = "$before_entries" ] \
        && ok "and no temp file survives that either" \
        || fail "writefail: rewrite temp" "left: $(entries_in "$r/.git/info" | tr '\n' ' ')"

    # retract side, the copy: our block is there, and the directory is read-only.
    r="$d/roinfo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath .githooks
    mkdir -p "$r/.githooks"; printf '#!/bin/sh\nexit 0\n' >"$r/.githooks/post-merge"
    reconcile_exclude "$r" post-merge "/.githooks/post-merge" yes >/dev/null
    before_entries="$(entries_in "$r/.git/info")"
    chmod 555 "$r/.git/info"
    got="$(reconcile_exclude "$r" post-merge "/.githooks/post-merge" no 2>/dev/null)"
    chmod 755 "$r/.git/info"
    case "$got" in
        exclude=failed*) ok "a retraction that cannot be written is reported as failed" ;;
        *) fail "writefail: retract" "expected a failed state, got '$got'" ;;
    esac
    if grep -qxF '/.githooks/post-merge' "$r/.git/info/exclude"; then
        ok "and the rule is left whole rather than half-removed"
    else
        fail "writefail: partial" "the file was rewritten anyway: $(tr '\n' '|' <"$r/.git/info/exclude")"
    fi
    # The directory's WHOLE contents, not a search for the template `reconcile_exclude`
    # happens to use — an assertion that knows the temp name passes however many files are
    # stranded once the name changes. harness.sh:88 records this exact lesson.
    [ "$(entries_in "$r/.git/info")" = "$before_entries" ] \
        && ok "and no temp file is left beside it" \
        || fail "writefail: temp" "before: $(printf '%s' "$before_entries" | tr '\n' ' ')/ after: $(entries_in "$r/.git/info" | tr '\n' ' ')"
}

# --- 13. a key with no render arm is not swallowed ----------------------------------------
# The default arms. A key added to the producer without an arm here used to vanish, which is
# how an `error=` line contradicting the line above it stayed invisible for three passes.
case13() {
    local rendered entry line want ok_all=1 missing=""
    # EVERY default arm, one per key. Covering only the outer one left three inner arms that
    # could be deleted with the suites green — which is the shape of the defect this whole
    # change is about, reintroduced in the guard against it.
    local -a table=(
        'invented=1|unrecognised report line: invented=1'
        'chainer=sideways /x|unrecognised chainer outcome'
        'exclude=sideways /x|unrecognised exclude state'
        'dispatch=sideways /x|unrecognised dispatch verdict'
        'exclude-file=sideways|unrecognised exclude-file state'
    )
    for entry in "${table[@]}"; do
        line="${entry%%|*}"; want="${entry#*|}"
        rendered="$(printf '%s\n' "$line" | render_git_hooks_report 2>&1)"
        case "$rendered" in
            *"$want"*) ;;
            *) ok_all=0; missing="$missing [$line -> '$rendered']" ;;
        esac
    done
    [ "$ok_all" = 1 ] \
        && ok "an unknown key or value is warned about on every arm, not swallowed" \
        || fail "render: defaults" "swallowed:$missing"
}

# --- 14. every state in the protocol renders something that names it ----------------------
# The producer emits states the end-to-end cases above cannot all reach in one run — a `kept`
# rule, an `unowned` one, an `error=`. An arm nothing drives is a branch wearing the costume
# of a safeguard, and the whole reason both halves moved into lib.sh was that setup.sh's arms
# were reachable from nothing. Driven as a table so the closed protocol and the closed set of
# render arms are asserted to be the same set.
case14() {
    local line want rendered lib_path
    lib_path="$(cd "$(dirname "$0")/../.." && pwd)/scripts/lib.sh"
    # Each entry is `<report line>|<a phrase only that arm produces>`.
    local -a table=(
        'repo-hook=/r/.git/hooks/post-merge|repo hook:  /r/.git/hooks/post-merge'
        'chainer=installed /c|core.hooksPath is set, so this is required'
        'chainer=up-to-date /c|(up to date)'
        'chainer=refreshed /c|(refreshed)'
        'chainer=foreign /c|was not written by jkb'
        'chainer=failed /c|could not install the chainer at /c'
        'exclude=added /p|added to .git/info/exclude'
        'exclude=kept /p|already in .git/info/exclude'
        'exclude=retracted /p|dropped from .git/info/exclude'
        'exclude=deduplicated /p|duplicate jkb entries for /p removed'
        'exclude=tidied 1 orphaned marker(s)|1 orphaned marker(s) removed from .git/info/exclude'
        'exclude=exposed (inside the worktree at /w)|that working tree will read dirty'
        'exclude=undecided (core.hooksPath could not be read)|could not work out what to hide'
        'exclude=unowned /p|cannot prove it wrote'
        'exclude=failed (cannot write /e)|could not update .git/info/exclude'
        'dispatch=unknown /c|the repo hook never runs'
        'dispatch=dead /c|will NOT run the repo hook above'
        'dispatch=unreadable core.hooksPath is empty|is empty, so git will not reliably run'
        'dispatch=unanchored core.hooksPath|whatever directory the pulling process is in'
        # Its own row because it is its own remedy: `unaskable` is "this git could not be
        # asked", where `--show-origin` prints a perfectly normal value and only a newer git
        # helps. Sharing `unreadable`'s row would have re-asserted exactly the confusion the
        # separate code exists to end.
        'dispatch=unaskable core.hooksPath could not be read from this git|upgrade git'
        # ...and so is `unprobeable`: the MACHINE could not be asked, because the expansion
        # probe needs a temporary file. Not the git, and not the value.
        'dispatch=unprobeable core.hooksPath could not be tested for expansion on this machine|point TMPDIR at a writable directory'
        'exclude-file=unknown|could not tell whether .git/info/exclude changed'
        'error=not a git repo|not a git repo; skipping hook install'
    )
    local entry ok_all=1 missing=""
    for entry in "${table[@]}"; do
        line="${entry%%|*}"; want="${entry#*|}"
        rendered="$(printf '%s\n' "$line" | render_git_hooks_report 2>&1)"
        case "$rendered" in
            *"$want"*) ;;
            *) ok_all=0; missing="$missing [$line -> '$rendered']" ;;
        esac
    done
    [ "$ok_all" = 1 ] \
        && ok "every state the producer can emit has a render arm that names it" \
        || fail "render: table" "no distinctive output for:$missing"

    # ...and the table above is HAND-WRITTEN, so a refusal code added to `_override_verdict`
    # arrives with no row and nothing notices. Measured: code 6 `unprobeable` was added with no
    # render arm at all and this case still passed — one round after `unaskable` was caught here
    # only because somebody had remembered to write its row. The set is derived instead, from
    # `_override_statuses`, which derives itself from `_override_verdict`'s own arms; a verdict
    # that renders nothing is as bad as one that renders the catch-all, since `dispatch=direct`
    # is the silent verdict and silence would read as "the hook will run".
    local st verdict rend uncovered_status="" hdr
    # ...and the PROTOCOL HEADER is a third hand-kept copy of the same vocabulary. `case10k`
    # checks that every emitted KEY is documented and stops there, so the words after
    # `dispatch=` went unchecked: code 6 shipped with `unprobeable` absent from the header,
    # which tells a reader auditing the protocol that a verdict the code emits cannot happen.
    #
    # COMPARED AGAINST THE RENDERER, not against `_override_verdict`, and the difference is four
    # of the eight words. `_override_verdict` maps REFUSAL CODES, so it yields only the four
    # `un*` verdicts; `direct`, `chained`, `unknown` and `dead` are assigned as literals inside
    # `install_git_hooks` and pass through it at no point. Derived from the refusal mapping, this
    # guard let `unknown | dead` be deleted from the header with every suite still green — half a
    # documented vocabulary unchecked by the check written to stop exactly that. The renderer's
    # own `case` arms ARE the complete set and are already derived below as `declared`, so the
    # comparison waits until that array exists rather than keeping a second derivation here.
    hdr="$(sed -n '/^#   dispatch=<verdict>/,/^#   error=/p' "$repo_root/scripts/lib.sh" \
        | sed 's/^#[[:space:]]*//' | tr '\n' ' ')"
    # THE VOCABULARY ONLY, not the prose beside it. The range has to reach `error=` to pick up
    # the continuation line the list wraps onto, so it also swallows the sentences explaining
    # where the list comes from — and a plain substring test over prose would accept a future
    # verdict called `list` or `code` because the explanation happens to contain the word. Cut
    # at the em dash the prose starts with, drop the key itself, and split the list on `|`.
    hdr="${hdr%%—*}"
    hdr="${hdr#dispatch=<verdict> [detail]}"
    hdr=" $(printf '%s' "$hdr" | tr '|' ' ' | tr -s ' ' | sed 's/^ //;s/ $//') "
    # A premise, because the two ways this extraction can fail are not equally loud. Cutting too
    # LITTLE is silent — every word passes — while cutting too much fails everything. Today's
    # list is eight words; anything past a dozen means the prose came with it.
    local nwords
    nwords="$(printf '%s' "$hdr" | wc -w | tr -d ' ')"
    if [ "$nwords" -lt 1 ] || [ "$nwords" -gt 12 ]; then
        fail "render: header-premise" "the verdict vocabulary could not be isolated from the \
prose around it ($nwords words), so the check below asserts nothing: $hdr"
    fi
    for st in $(_override_statuses); do
        verdict="$(_override_verdict "$st")"
        rend="$(printf 'dispatch=%s\n' "$verdict" | render_git_hooks_report 2>&1)"
        case "$rend" in
            "") uncovered_status="$uncovered_status $st(silent)" ;;
            *"unrecognised dispatch verdict"*) uncovered_status="$uncovered_status $st(no arm)" ;;
        esac
    done
    [ -z "$uncovered_status" ] \
        && ok "and every refusal code the mapping can emit reaches a render arm, derived not listed" \
        || fail "render: status-arm" "refusal codes with no render arm:$uncovered_status"

    # The two silent verdicts are silent ON PURPOSE — the lines above them already said the
    # hook will run — so assert the silence rather than leaving it unstated. Its OWN
    # accumulators: sharing the pair above meant one table failure also fired a second,
    # bogus "expected silence" failure listing arms that had behaved exactly as required.
    #
    # ONE list, used by the silence assertion and by the coverage assertion below it. Written
    # twice, a state added to one copy would be "covered" while nothing asserted its silence.
    local -a quiet=(
        'dispatch=direct'
        'dispatch=chained /c'
        'exclude=none (nothing is hiding it)'
        # Both real values of exclude-file render nothing on purpose: the mutations are already
        # itemised by their own lines, and silence is not a claim. Only `unknown` gets a line.
        'exclude-file=changed'
        'exclude-file=unchanged'
    )
    local quiet_ok=1 noisy=""
    for line in "${quiet[@]}"; do
        rendered="$(printf '%s\n' "$line" | render_git_hooks_report 2>&1)"
        [ -z "$rendered" ] || { quiet_ok=0; noisy="$noisy [$line said '$rendered']"; }
    done
    [ "$quiet_ok" = 1 ] \
        && ok "and the states with nothing to report say nothing" \
        || fail "render: silence" "expected silence:$noisy"

    # ...AND THE TABLE IS THE WHOLE SET. Both lists above are hand-written, so a state word
    # added to the renderer with no row here is a render arm nothing drives — the exact thing
    # this case exists to prevent, one level up, and invisible because a shorter table passes
    # just as happily. So the set is DERIVED from the renderer's own nested `case` arms and
    # every one must appear in the table or in the silence list. `*)` arms are skipped: they
    # are the catch-alls case13 drives.
    local -a declared=()
    local key state
    while IFS=' ' read -r key state; do
        [ -n "$state" ] || continue
        declared+=("$key=$state")
    done <<EOF
$(awk '/^render_git_hooks_report\(\) \{/ { inside = 1 }
       !inside { next }
       /^\}/ { exit }
       /^            [a-z-]+=\*\)/ { key = $0; sub(/^ +/, "", key); sub(/=\*\).*/, "", key); next }
       key && /^                    [a-z|-]+\)/ {
           arm = $0; sub(/^ +/, "", arm); sub(/\).*/, "", arm)
           n = split(arm, alts, "|")
           for (i = 1; i <= n; i++) if (alts[i] != "*") print key, alts[i]
       }
       /^                esac ;;/ { key = "" }' "$lib_path")
EOF
    # PER KEY, not one total. The awk pass is keyed on exact indentation inside
    # `render_git_hooks_report`, and a single total floor is cleared by whichever keys survived:
    # measured, dedenting the `dispatch=*)` inner case by two spaces in lib.sh — still valid under
    # `bash -n` — dropped all eight dispatch arms, and this case printed `ok … has 18 entries`
    # (chainer 5 + exclude 10 + exclude-file 3) and then `ok` for the header check below, with the
    # entire dispatch vocabulary unchecked. Both derived checks go vacuous together and both say
    # so in the past tense. A floor over a SUM cannot notice that one summand went to zero.
    local key derived_keys missing_key=""
    derived_keys="$(printf '%s\n' "${declared[@]}" | cut -d= -f1 | sort -u)"
    for key in chainer exclude exclude-file dispatch; do
        grep -qxF "$key" <<<"$derived_keys" || missing_key="$missing_key $key"
    done
    if [ -n "$missing_key" ]; then
        fail "render: derived" "the derivation found no arms at all for:$missing_key — every check \
below that consumes them is asserting nothing, and would say ok"
    elif [ "${#declared[@]}" -lt 12 ]; then
        fail "render: derived" "derived ${#declared[@]} states; the derivation is broken, not the code"
    else
        ok "the renderer's state vocabulary is derived from it, every key present, ${#declared[@]} entries"
    fi

    # ...and now the protocol header, against that complete set rather than against the quarter
    # of it the refusal mapping can reach. `$hdr` was extracted above; every `dispatch=` word the
    # RENDERER knows must appear in the sentence a reader audits the protocol by.
    local dword undocumented=""
    for want in "${declared[@]}"; do
        case "$want" in dispatch=*) dword="${want#dispatch=}" ;; *) continue ;; esac
        case "$hdr" in *" $dword "*) ;; *) undocumented="$undocumented $dword" ;; esac
    done
    [ -n "$undocumented" ] && fail "render: status-header" \
        "verdict words the protocol header does not list:$undocumented" \
        || ok "and every verdict word the renderer knows is in the protocol header a reader audits"

    local want covered uncovered=""
    for want in "${declared[@]}"; do
        covered=0
        for entry in "${table[@]}"; do
            case "${entry%%|*}" in "$want"|"$want "*) covered=1; break ;; esac
        done
        if [ "$covered" = 0 ]; then
            for line in "${quiet[@]}"; do
                case "$line" in "$want"|"$want "*) covered=1; break ;; esac
            done
        fi
        [ "$covered" = 1 ] || uncovered="$uncovered $want"
    done
    [ -z "$uncovered" ] \
        && ok "and every state the renderer declares is driven by one of the two lists" \
        || fail "render: uncovered" "render arms no row drives:$uncovered"
}

# --- 15. setup.sh's closing summary says what happened, in every state --------------------
# It sits in lib.sh for the third time and the same reason: NOTHING executes setup.sh, so an
# arm written there is reachable from no test. That is a measured cost, not a hypothetical —
# the summary produced a finding in three consecutive review rounds (the watcher line claiming
# "running" after activation had failed and said so; the roots line asserting five roots the
# scaffold had just failed to create; the extension line telling you to reload for a build
# that was never made), each invisible to a green gate.
case15() {
    local entry line want rendered ok_all=1 bad=""
    local -a table=(
        'jkb=/usr/local/bin/jkb|jkb:        /usr/local/bin/jkb'
        'database=/h/.jkb/jkb.db|database:   /h/.jkb/jkb.db'
        'scaffold=created /db|roots:      repos/ tasks/ media/ references/ memory/'
        'scaffold=untouched /db|not verified'
        'scaffold=skipped /db|skipped (--no-scaffold)'
        'scaffold=failed /db|NOT created'
        'extension=installed|reload VS Code'
        'extension=skipped|skipped (--no-extension)'
        'extension=failed|NOT installed'
        'watcher=running|running; file edits'
        'watcher=skipped|skipped (--no-service)'
        'watcher=failed|NOT running'
        'serve=up|jkb serve:  up'
        'serve=skipped|jkb serve:  skipped'
        'serve=unchecked|jkb serve:  not checked'
        'serve=failed|jkb serve:  NOT up'
        'serve=refusing|REFUSING every request'
        'serve=undecided|could not confirm it serves'
        'topic=ready claude/notify|topic:      claude/notify ready'
        'topic=conflict claude/notify|different limits; used as it is'
        'topic=unnamed |cannot name it'
        'topic=failed claude/notify|NOT created'
        'notifier=subscribed 4321|running (pid 4321); its macos-notifier group is on the topic'
        'notifier=not-subscribed |its macos-notifier group is NOT on the topic'
        'notifier=not-running |loaded but NOT running'
        'notifier=not-loaded |NOT loaded'
        'notifier=no-topic 4321|cannot name the topic'
        'notifier=undecided |could not read whether it subscribed'
        'notifier=skipped|skipped (--no-service)'
        'notifier=not-macos|none on this platform'
        'kit=installed /h/.local/share/jkb-container-kit/kit|from the kit: /h/.local/share/jkb-container-kit/kit/.container/run.sh'
        'kit=unchanged /h/.local/share/jkb-container-kit/kit|already matched this checkout'
        'kit=skipped /h/k|kit skipped (--no-kit)'
        'kit=worktree /h/k|kit left alone: this is a linked worktree'
        'kit=undecided /h/k|git would not say whether this is a linked worktree'
        'kit=failed /h/k|kit NOT installed'
    )
    for entry in "${table[@]}"; do
        line="${entry%%|*}"; want="${entry#*|}"
        rendered="$(printf '%s\n' "$line" | render_setup_summary 2>&1)"
        case "$rendered" in
            *"$want"*) ;;
            *) ok_all=0; bad="$bad [$line -> '$rendered']" ;;
        esac
    done
    [ "$ok_all" = 1 ] \
        && ok "every state setup.sh can report renders something that names it" \
        || fail "summary: table" "wrong:$bad"

    # The two arms that must NOT assert what they cannot know. `untouched` created nothing and
    # checked nothing, and `failed` left the db file behind — so "re-run setup.sh" takes the
    # `existing KB — left untouched` arm and repairs nothing. Both must name the command that
    # does.
    for line in 'scaffold=untouched /h/kb.db' 'scaffold=failed /h/kb.db'; do
        rendered="$(printf '%s\n' "$line" | render_setup_summary 2>&1)"
        case "$rendered" in
            *"ns mk repos tasks media references memory"*) ;;
            *) ok_all=0; bad="$bad [$line gave no repair command]" ;;
        esac
        case "$rendered" in
            *"repos/ tasks/ media/ references/ memory/ (+ _sys/)"*)
                ok_all=0; bad="$bad [$line asserted the roots exist]" ;;
        esac
    done
    [ "$ok_all" = 1 ] \
        && ok "and the two that created nothing name the repair instead of asserting roots" \
        || fail "summary: honesty" "wrong:$bad"

    # The PRODUCER's vocabulary, read out of setup.sh. Only the rendering moved into lib.sh;
    # the arms deciding WHICH word each section reports still live in setup.sh, which no test
    # executes — and those arms are where all three prior findings were. Renaming
    # `watcher_state=failed` to `watcher_state=failure` leaves the gate green, and the
    # unattended run then prints no watcher line at all, just a warning on stderr: a summary
    # section vanishing, which is the silent-omission mode this block keeps producing.
    local setup="$repo_root/scripts/setup.sh" word key states_ok=1 unknown=""
    while IFS= read -r word; do
        key="${word%%_state=*}"
        rendered="$(printf '%s=%s x\n' "$key" "${word#*=}" | render_setup_summary 2>&1)"
        case "$rendered" in
            *unrecognised*) states_ok=0; unknown="$unknown [$word]" ;;
        esac
    done <<EOF
$(grep -hoE '(scaffold|extension|watcher|serve|notify_topic|notifier|kit)_state=[a-z-]+' "$setup" "$repo_root/scripts/lib.sh" \
    | sed 's/^notify_topic_state=/topic_state=/' | sort -u)
EOF
    [ "$states_ok" = 1 ] \
        && ok "every state word setup.sh can assign has a render arm" \
        || fail "summary: vocabulary" "setup.sh emits states lib.sh does not render:$unknown"

    # Default arms, as everywhere else in this protocol.
    local defaults_ok=1 noisy=""
    for line in 'invented=1' 'scaffold=sideways' 'extension=sideways' 'watcher=sideways' 'serve=sideways' 'topic=sideways' 'notifier=sideways' 'kit=sideways'; do
        rendered="$(printf '%s\n' "$line" | render_setup_summary 2>&1)"
        case "$rendered" in
            *unrecognised*) ;;
            *) defaults_ok=0; noisy="$noisy [$line -> '$rendered']" ;;
        esac
    done
    [ "$defaults_ok" = 1 ] \
        && ok "and an unknown key or state is warned about, not swallowed" \
        || fail "summary: defaults" "swallowed:$noisy"
}

# --- 16. the pre-push chainer: one template, post-merge's bytes unchanged ------------------
# `chainer_body` became a template when pre-push needed a chainer too. Its whole safety rests on
# one claim: for `post-merge` it is byte-for-byte the body shipped before, so every chainer
# already installed on an operator's machine stays `up-to-date` instead of turning `foreign` (and
# being left dead-but-reported) or needing a frozen `_v2`. The pre-change body is kept HERE,
# verbatim, as the fixture — not regenerated from the template, which would compare it to itself.
_chainer_body_before_pre_push() {
    cat <<'CHAIN'
#!/bin/sh
# Global post-merge chainer. `core.hooksPath` bypasses .git/hooks, so dispatch to the
# repo-local hook if one exists (mirrors the commit-msg chainer).
#
# `--git-common-dir`, not `--git-dir`: in a linked worktree the latter is the per-worktree
# directory, which holds no hooks. Git resolves `hooks/` against the common dir.
#
# Written by jkb's scripts/setup.sh. Edit it and jkb will stop updating it — by design: it
# can only recognise its own work byte-for-byte, and refuses to overwrite anything else.
common_dir="$(git rev-parse --git-common-dir 2>/dev/null)" || exit 0
[ -n "$common_dir" ] || exit 0
repo_hook="$common_dir/hooks/post-merge"
[ -x "$repo_hook" ] && exec "$repo_hook" "$@"
exit 0
CHAIN
}

case16() {
    local d="$work/prepush-chainer" got
    mkdir -p "$d"
    chainer_body post-merge | cmp -s - <(_chainer_body_before_pre_push) \
        && ok "chainer_body post-merge is byte-for-byte the body shipped before pre-push existed" \
        || fail "template: post-merge bytes" "$(diff <(_chainer_body_before_pre_push) <(chainer_body post-merge) | head -5 | tr '\n' '|')"
    _chainer_body_before_pre_push >"$d/post-merge"; chmod 755 "$d/post-merge"
    got="$(install_chainer "$d/post-merge")"
    [ "$got" = up-to-date ] \
        && ok "so a post-merge chainer installed before this change reports up-to-date" \
        || fail "template: installed" "got '$got'"
    # The pre-push body is the same template with the name substituted, and nothing else.
    diff <(chainer_body post-merge | sed 's/post-merge/NAME/g') \
         <(chainer_body pre-push | sed 's/pre-push/NAME/g') >/dev/null \
        && grep -qxF 'repo_hook="$common_dir/hooks/pre-push"' <<<"$(chainer_body pre-push)" \
        && ok "chainer_body pre-push is the same template, dispatching to hooks/pre-push" \
        || fail "template: pre-push" "$(chainer_body pre-push | tr '\n' '|')"
    got="$(install_chainer "$d/pre-push")"
    [ "$got" = installed ] && chainer_body pre-push | cmp -s - "$d/pre-push" \
        && ok "install_chainer takes the hook from the path's basename" \
        || fail "template: pre-push install" "got '$got'"
    # An old post-merge body is recognised under its own name only.
    chainer_body_v1 >"$d/pre-push"; chmod 755 "$d/pre-push"
    got="$(install_chainer "$d/pre-push")"
    [ "$got" = foreign ] && chainer_body_v1 | cmp -s - "$d/pre-push" \
        && ok "a post-merge v1 body at a pre-push path is foreign, and left alone" \
        || fail "template: v1 name" "got '$got'"
    got="$(install_chainer "$d/commit-msg")"
    [ "$got" = failed ] && [ ! -e "$d/commit-msg" ] \
        && ok "a hook name jkb does not install is refused, and nothing is written" \
        || fail "template: unknown name" "got '$got'"
    chainer_body commit-msg >/dev/null 2>&1 \
        && fail "template: unknown body" "chainer_body produced a body for commit-msg" \
        || ok "and chainer_body refuses it too"
}

# --- 17. a push through the pre-push chainer is checked: stdin reaches the hook ---------------
# The chainer `exec`s the repo hook, which keeps stdin — and pre-push reads every ref it checks
# from stdin. A chainer that lost it would hand the hook nothing to check, and the guard would
# pass everything while installed and armed. Driven as git drives it: a real push, with a global
# `core.hooksPath` (so .git/hooks is bypassed and only the chainer can reach the hook).
case17() {
    local d="$work/prepush-stdin" r remote hooks out rc=0 root old
    mkdir -p "$d"
    hooks="$d/globalhooks"; mkdir -p "$hooks"
    install_chainer "$hooks/pre-push" >/dev/null
    r="$d/repo"
    git_q init -q -b old "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m old
    old="$(git -C "$r" rev-parse old)"
    git_q -C "$r" checkout -q --orphan new
    git_q -C "$r" commit -q --allow-empty -m new
    root="$(git -C "$r" rev-parse new)"
    git_q -C "$r" config core.hooksPath "$hooks"
    sed "s/^public_root=\"\"/public_root=\"$root\"/" "$repo_root/scripts/hooks/pre-push" \
        >"$(git_hooks_dir "$r")/pre-push"
    chmod 755 "$(git_hooks_dir "$r")/pre-push"
    remote="$d/remote.git"
    git init -q --bare "$remote" >/dev/null 2>&1
    out="$(git -C "$r" push "$remote" old 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && ! git -C "$remote" rev-parse -q --verify refs/heads/old >/dev/null; then
        case "$out" in
            *"jkb pre-push: refusing refs/heads/old -> refs/heads/old"*)
                ok "a push through the pre-push chainer reaches the hook with its refs, and is refused" ;;
            *) fail "prepush chainer: reason" "$out" ;;
        esac
    else
        fail "prepush chainer: refused" "rc=$rc out=$out (old=$old)"
    fi
    rc=0
    out="$(git -C "$r" push -q "$remote" new 2>&1)" || rc=$?
    [ "$rc" -eq 0 ] && [ "$(git -C "$remote" rev-parse refs/heads/new)" = "$root" ] \
        && ok "and good history pushes through it" \
        || fail "prepush chainer: good" "rc=$rc out=$out"
}

# --- 18. a foreign file at <hooksPath>/pre-push: untouched, and the guard's absence said ------
case18() {
    local d="$work/prepush-foreign" r out rendered
    mkdir -p "$d/hooks" "$d/src"
    r="$d/repo"
    git_q init -q "$r" >/dev/null 2>&1
    git_q -C "$r" commit -q --allow-empty -m init
    git_q -C "$r" config core.hooksPath "$d/hooks"
    printf '#!/bin/sh\n# my own pre-push\nexit 0\n' >"$d/hooks/pre-push"; chmod 755 "$d/hooks/pre-push"
    cp "$repo_root/scripts/hooks/pre-push" "$d/src/pre-push"
    out="$(install_git_hooks "$r" "$d/src/pre-push")"
    case "$out" in
        *"chainer=foreign $d/hooks/pre-push"*"dispatch=unknown $d/hooks/pre-push"*)
            ok "a foreign <hooksPath>/pre-push is reported foreign, verdict unknown" ;;
        *) fail "prepush foreign: report" "$(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    grep -qxF '# my own pre-push' "$d/hooks/pre-push" \
        && ok "and it is left untouched" \
        || fail "prepush foreign: clobbered" "the user's pre-push was overwritten"
    rendered="$(printf '%s\n' "$out" | render_git_hooks_report 2>&1)"
    case "$rendered" in
        *"the pre-push guard is NOT active: $d/hooks/pre-push is not jkb's chainer; it must exec \"\$(git rev-parse --git-common-dir)/hooks/pre-push\""*)
            ok "and setup.sh warns that the pre-push guard is not active, naming what the file must exec" ;;
        *) fail "prepush foreign: warning" "$(printf '%s' "$rendered" | tr '\n' '|')" ;;
    esac
    # ...and a post-merge foreign chainer keeps its own wording, naming its own hook.
    rendered="$(printf 'dispatch=unknown /h/post-merge\n' | render_git_hooks_report 2>&1)"
    case "$rendered" in
        *"guard is NOT active"*) fail "prepush foreign: post-merge" "the post-merge warning talks about the guard: $rendered" ;;
        *'hooks/post-merge", the repo hook never runs'*) ok "while a foreign post-merge chainer is warned about in its own terms" ;;
        *) fail "prepush foreign: post-merge" "$rendered" ;;
    esac
}

echo "==> scripts/lib.sh::install_chainer"
run_cases case1 case1b case2 case3 case4 case5 case6 case7 case8 case9 case10 case10b case10c case10d case10e case10f case10g case10h case10i case10j case10k case11 case11b case11c case11d case12 case12b case13 case14 case15 case16 case17 case18

finish
