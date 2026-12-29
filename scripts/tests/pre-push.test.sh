#!/usr/bin/env bash
# fast-tier-paths: scripts/hooks/pre-push
# Regression test for scripts/hooks/pre-push: the guard that refuses to publish history that does
# not descend from the public root.
#
# Every case pushes for real, from a scratch clone to a scratch bare remote, with the hook
# installed where git runs it. The hook is ARMED by copying it with its `public_root` constant
# substituted — the same one-line edit the fresh-start runbook makes — so what runs is the shipped
# file plus that line, never a reimplementation of it.
#
# The fixture history has two roots: `old` (the history before the fresh start) and `new` (the
# public history, whose root is the one the guard is armed with).
#
# Measured on git 2.51.1, for cases 13 and 14: a replace ref (`git replace --graft`) makes
# `rev-list --max-parents=0` report the public root for an old branch unless `--no-replace-objects`
# is passed; a grafts file (`info/grafts`) is NOT disabled by `--no-replace-objects` — the old
# root still disappears behind the graft — which is why the hook refuses a grafts file outright
# rather than trusting the flag to cover it. Time: the hook's whole run against this repository's
# own history (1673 commits, one ref) took 0.15 s wall on the dev container.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
hook_src="$repo_root/scripts/hooks/pre-push"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work/home"

# --- the fixture -----------------------------------------------------------------------------
src="$work/src"
git_q init -q -b old "$src" >/dev/null 2>&1
git_q -C "$src" commit -q --allow-empty -m old1
git_q -C "$src" commit -q --allow-empty -m old2
old_root="$(git -C "$src" rev-list --max-parents=0 old)"
old_tip="$(git -C "$src" rev-parse old)"
git_q -C "$src" checkout -q --orphan new
git_q -C "$src" commit -q --allow-empty -m new1
git_q -C "$src" commit -q --allow-empty -m new2
new_root="$(git -C "$src" rev-list --max-parents=0 new)"
new_tip="$(git -C "$src" rev-parse new)"

# arm <public root, or empty> <dest> — install the hook at <dest> with that constant.
arm() {
    sed "s/^public_root=\"\"/public_root=\"$1\"/" "$hook_src" >"$2" && chmod 755 "$2"
}

# pusher <name> [root] — clone the fixture to $work/<name>, armed with [root] (default: the
# public root; pass "" for the unarmed hook as shipped), with an empty bare remote `dest`.
# Sets $p (the clone) and $remote.
pusher() {
    local name="$1" root="${2-$new_root}"
    p="$work/$name"
    remote="$work/$name-remote.git"
    git clone -q "$src" "$p" >/dev/null 2>&1
    git -C "$p" branch -q old origin/old
    git init -q --bare "$remote" >/dev/null 2>&1
    git -C "$p" remote add dest "$remote"
    arm "$root" "$p/.git/hooks/pre-push"
}

# remote_ref <ref> — what the remote holds for <ref>, or `absent`.
remote_ref() { git -C "$remote" rev-parse -q --verify "$1" 2>/dev/null || printf 'absent'; }

# A premise every armed case leans on: the substitution really landed, so "armed" is not a hook
# that is silently still unarmed and passing everything.
case_premise() {
    arm "$new_root" "$work/armed-check"
    if grep -qxF "public_root=\"$new_root\"   # armed by the fresh-start runbook; 40 or 64 lower-case hex, or empty" \
        "$work/armed-check" && grep -qxF 'public_root=""   # armed by the fresh-start runbook; 40 or 64 lower-case hex, or empty' "$hook_src"; then
        ok "premise: the hook ships unarmed, and arming it is the one-line edit the runbook makes"
    else
        fail "premise: arm" "the public_root line in scripts/hooks/pre-push is not the shape this suite substitutes"
    fi
}

# --- 1. unarmed: everything pushes, silently ---------------------------------------------------
case1() {
    local out rc=0
    pusher unarmed ""
    out="$(git -C "$p" push -q dest old:refs/heads/old 2>&1)" || rc=$?
    if [ "$rc" -eq 0 ] && [ "$(remote_ref refs/heads/old)" = "$old_tip" ]; then
        ok "unarmed: an old-history push succeeds"
    else
        fail "unarmed: push" "rc=$rc out=$out"
    fi
    case "$out" in
        *"jkb pre-push"*) fail "unarmed: silent" "the unarmed guard printed: $out" ;;
        *) ok "and the unarmed guard prints nothing" ;;
    esac
}

# --- 2. armed: a branch descending from the root pushes ---------------------------------------
case2() {
    local out rc=0
    pusher good
    out="$(git -C "$p" push -q dest origin/new:refs/heads/main 2>&1)" || rc=$?
    if [ "$rc" -eq 0 ] && [ "$(remote_ref refs/heads/main)" = "$new_tip" ]; then
        ok "armed: a branch descending from the public root pushes"
    else
        fail "armed: good push" "rc=$rc out=$out"
    fi
}

# --- 3. an old-history branch is refused, by name, with the remedy -----------------------------
case3() {
    local out rc=0
    pusher refuse
    git -C "$p" push -q dest origin/new:refs/heads/x >/dev/null 2>&1
    out="$(git -C "$p" push -f dest old:refs/heads/x 2>&1)" || rc=$?
    [ "$rc" -ne 0 ] && ok "old history: the push exits non-zero" || fail "old: rc" "the push succeeded: $out"
    case "$out" in
        *"jkb pre-push: refusing refs/heads/old -> refs/heads/x"*)
            ok "and the refusal names the local and the remote ref" ;;
        *) fail "old: names" "$out" ;;
    esac
    case "$out" in
        *"git rebase --onto origin/main refs/archive/heads/main old"*"git push --no-verify"*)
            ok "and it names the remedy and the bypass" ;;
        *) fail "old: remedy" "$out" ;;
    esac
    case "$out" in
        *"$old_root"*) ok "and it names the foreign root" ;;
        *) fail "old: root" "$out" ;;
    esac
    [ "$(remote_ref refs/heads/x)" = "$new_tip" ] \
        && ok "and the remote ref is unchanged" \
        || fail "old: remote" "the remote ref moved to $(remote_ref refs/heads/x)"
}

# --- 4. a merge that brings old history in has a second root ----------------------------------
case4() {
    local out rc=0
    pusher merge
    git_q -C "$p" checkout -q -b mixed origin/new
    git_q -C "$p" merge -q --allow-unrelated-histories -m mix old >/dev/null 2>&1
    out="$(git -C "$p" push dest mixed 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && [ "$(remote_ref refs/heads/mixed)" = absent ]; then
        ok "a merge of old history into a new branch is refused"
    else
        fail "merge: refused" "rc=$rc out=$out"
    fi
    case "$out" in
        *"Foreign root(s): $old_root"*) ok "and only the old root is named foreign, not the public one" ;;
        *) fail "merge: roots" "$out" ;;
    esac
}

# --- 5. an orphan branch ----------------------------------------------------------------------
case5() {
    local out rc=0
    pusher orphan
    git_q -C "$p" checkout -q --orphan stray
    git_q -C "$p" commit -q --allow-empty -m stray
    out="$(git -C "$p" push dest stray 2>&1)" || rc=$?
    [ "$rc" -ne 0 ] && [ "$(remote_ref refs/heads/stray)" = absent ] \
        && ok "an orphan branch is refused" \
        || fail "orphan: refused" "rc=$rc out=$out"
}

# --- 6. tags on an old commit, lightweight and annotated ---------------------------------------
case6() {
    local out rc=0 out2 rc2=0
    pusher tags
    git -C "$p" tag light "$old_tip"
    git_q -C "$p" tag -a -m annotated heavy "$old_tip"
    out="$(git -C "$p" push dest refs/tags/light 2>&1)" || rc=$?
    out2="$(git -C "$p" push dest refs/tags/heavy 2>&1)" || rc2=$?
    if [ "$rc" -ne 0 ] && [ "$(remote_ref refs/tags/light)" = absent ]; then
        ok "a lightweight tag on an old commit is refused"
    else
        fail "tags: light" "rc=$rc out=$out"
    fi
    if [ "$rc2" -ne 0 ] && [ "$(remote_ref refs/tags/heavy)" = absent ]; then
        ok "an annotated tag on an old commit is refused"
    else
        fail "tags: annotated" "rc=$rc2 out=$out2"
    fi
}

# --- 7. an annotated tag of a blob is not a commit at all --------------------------------------
case7() {
    local out rc=0 blob
    pusher blob
    blob="$(printf 'loose\n' | git -C "$p" hash-object -w --stdin)"
    git_q -C "$p" tag -a -m blob blobtag "$blob"
    out="$(git -C "$p" push dest refs/tags/blobtag 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && [ "$(remote_ref refs/tags/blobtag)" = absent ]; then
        ok "an annotated tag of a blob is refused"
    else
        fail "blob: refused" "rc=$rc out=$out"
    fi
    case "$out" in
        *"is not a commit"*) ok "and the refusal says it is not a commit" ;;
        *) fail "blob: reason" "$out" ;;
    esac
}

# --- 8. a deletion carries no history ----------------------------------------------------------
case8() {
    local out rc=0
    pusher delete
    git -C "$p" push -q --no-verify dest old:refs/heads/stale >/dev/null 2>&1
    [ "$(remote_ref refs/heads/stale)" = "$old_tip" ] \
        || { fail "delete: premise" "the bypassed push did not land"; return; }
    out="$(git -C "$p" push -q dest :refs/heads/stale 2>&1)" || rc=$?
    if [ "$rc" -eq 0 ] && [ "$(remote_ref refs/heads/stale)" = absent ]; then
        ok "a deletion passes, even of a ref holding old history"
    else
        fail "delete: passes" "rc=$rc out=$out"
    fi
}

# --- 9. one bad ref sends nothing -------------------------------------------------------------
case9() {
    local out rc=0
    pusher mixedrefs
    out="$(git -C "$p" push dest origin/new:refs/heads/good old:refs/heads/bad 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && [ "$(remote_ref refs/heads/good)" = absent ] \
        && [ "$(remote_ref refs/heads/bad)" = absent ]; then
        ok "a two-ref push with one bad ref sends neither ref"
    else
        fail "two refs: atomic" "rc=$rc good=$(remote_ref refs/heads/good) bad=$(remote_ref refs/heads/bad) out=$out"
    fi
}

# --- 10. a shallow clone cannot be trusted ----------------------------------------------------
case10() {
    local out rc=0
    p="$work/shallow"
    remote="$work/shallow-remote.git"
    git clone -q --depth 1 --branch new "file://$src" "$p" >/dev/null 2>&1
    git init -q --bare "$remote" >/dev/null 2>&1
    git -C "$p" remote add dest "$remote"
    # Armed with the TIP, which is what a depth-1 clone's only commit looks like: a root. Armed
    # with the real root instead, the root-missing refusal would fire and prove nothing here.
    arm "$new_tip" "$p/.git/hooks/pre-push"
    [ "$(git -C "$p" rev-parse --is-shallow-repository)" = true ] \
        || { fail "shallow: premise" "the clone is not shallow"; return; }
    out="$(git -C "$p" push dest HEAD:refs/heads/main 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && [ "$(remote_ref refs/heads/main)" = absent ]; then
        ok "a shallow clone is refused, even when its boundary is the armed root"
    else
        fail "shallow: refused" "rc=$rc out=$out"
    fi
    case "$out" in
        *"jkb pre-push: this clone is shallow"*) ok "and it says why" ;;
        *) fail "shallow: reason" "$out" ;;
    esac
}

# --- 11. the root is not in this clone ----------------------------------------------------------
case11() {
    local out rc=0
    p="$work/noroot"
    remote="$work/noroot-remote.git"
    # `file://`, because a local-path clone copies the whole object store, public root included.
    git clone -q --single-branch --branch old "file://$src" "$p" >/dev/null 2>&1
    git init -q --bare "$remote" >/dev/null 2>&1
    git -C "$p" remote add dest "$remote"
    arm "$new_root" "$p/.git/hooks/pre-push"
    git -C "$p" cat-file -e "$new_root" 2>/dev/null \
        && { fail "noroot: premise" "the clone has the public root after all"; return; }
    out="$(git -C "$p" push dest old 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && [ "$(remote_ref refs/heads/old)" = absent ]; then
        ok "a root missing from the clone is refused"
    else
        fail "noroot: refused" "rc=$rc out=$out"
    fi
    case "$out" in
        *"is not in this clone. Fetch the new origin first"*) ok "and it says to fetch the new origin" ;;
        *) fail "noroot: reason" "$out" ;;
    esac
}

# --- 12. a malformed constant fails closed ----------------------------------------------------
case12() {
    local bad out rc bad_ok=1 detail=""
    for bad in "$(printf %s "$new_root" | tr a-f A-F)" "${new_root:0:39}" "${new_root}0" "zz${new_root:2}"; do
        pusher "malformed-$RANDOM" "$bad"
        rc=0
        out="$(git -C "$p" push dest origin/new:refs/heads/main 2>&1)" || rc=$?
        case "$rc:$out" in
            0:*) bad_ok=0; detail="$detail [$bad pushed]" ;;
            *"jkb pre-push: the guard is misconfigured"*) ;;
            *) bad_ok=0; detail="$detail [$bad: $out]" ;;
        esac
        [ "$(remote_ref refs/heads/main)" = absent ] || { bad_ok=0; detail="$detail [$bad: ref landed]"; }
    done
    [ "$bad_ok" = 1 ] \
        && ok "a malformed constant (upper case, too short, too long, not hex) refuses every push" \
        || fail "malformed: refused" "$detail"
}

# --- 13. a replace ref cannot launder old history ----------------------------------------------
case13() {
    local out rc=0
    pusher replace
    git -C "$p" replace --graft "$old_root" "$new_root"
    # The premise: WITHOUT --no-replace-objects the old branch's only root reads as the public one.
    [ "$(git -C "$p" rev-list --max-parents=0 old)" = "$new_root" ] \
        || { fail "replace: premise" "the replace ref did not make the old root look like a descendant"; return; }
    out="$(git -C "$p" push dest old 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && [ "$(remote_ref refs/heads/old)" = absent ]; then
        ok "a replace ref that grafts the old root onto the public one is still refused"
    else
        fail "replace: refused" "rc=$rc out=$out"
    fi
}

# --- 14. a grafts file fails closed ------------------------------------------------------------
case14() {
    local out rc=0
    pusher grafts
    printf '%s %s\n' "$old_root" "$new_root" >"$p/.git/info/grafts"
    out="$(git -C "$p" push dest origin/new:refs/heads/main 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && [ "$(remote_ref refs/heads/main)" = absent ]; then
        ok "a grafts file refuses the push, even of good history"
    else
        fail "grafts: refused" "rc=$rc out=$out"
    fi
    case "$out" in
        *"jkb pre-push: a grafts file exists"*) ok "and it says why" ;;
        *) fail "grafts: reason" "$out" ;;
    esac
}

# --- 14b. a grafts file named by GIT_GRAFT_FILE, relative or absolute --------------------------
# Git resolves a RELATIVE `GIT_GRAFT_FILE` against the pusher's working directory, so a check that
# looked for it under the repository found nothing and passed, while the walk followed the graft
# and laundered the old root onto the public one. Both spellings are refused outright.
case14b() {
    local out rc spelling bad=""
    pusher graftenv
    printf '%s %s\n' "$old_root" "$new_root" >"$p/gfrel"
    # The premise: with the variable set, git really does follow the graft from this directory.
    [ "$(cd "$p" && GIT_GRAFT_FILE=gfrel git rev-list --max-parents=0 old 2>/dev/null)" = "$new_root" ] \
        || { fail "graftenv: premise" "a relative GIT_GRAFT_FILE did not graft the old root"; return; }
    for spelling in gfrel "$p/gfrel"; do
        rc=0
        out="$(cd "$p" && GIT_GRAFT_FILE="$spelling" git push dest old 2>&1)" || rc=$?
        case "$rc:$out" in
            0:*) bad="$bad [$spelling pushed]" ;;
            *"jkb pre-push: GIT_GRAFT_FILE is set"*) ;;
            *) bad="$bad [$spelling: $out]" ;;
        esac
    done
    [ "$(remote_ref refs/heads/old)" = absent ] || bad="$bad [the old branch landed]"
    [ -z "$bad" ] \
        && ok "a GIT_GRAFT_FILE, relative or absolute, refuses the push and says why" \
        || fail "graftenv: refused" "$bad"
}

# --- 14c. a pushed object missing from this repository is named as missing ----------------------
# Fed to the hook directly: git never offers a push of an object it does not have.
case14c() {
    local out rc=0 missing
    pusher missing
    missing="0123456789abcdef0123456789abcdef01234567"
    out="$(cd "$p" && printf 'refs/heads/x %s refs/heads/x %s\n' "$missing" \
        0000000000000000000000000000000000000000 | ./.git/hooks/pre-push dest url 2>&1)" || rc=$?
    case "$rc:$out" in
        0:*) fail "missing: refused" "a missing object passed: $out" ;;
        *"$missing was not found in this repository"*) ok "a missing object is refused as not found, not as a non-commit" ;;
        *) fail "missing: reason" "$out" ;;
    esac
}

# --- 15. a linked worktree runs the common hook -------------------------------------------------
case15() {
    local out rc=0 wt
    pusher worktree
    wt="$work/worktree-linked"
    git -C "$p" worktree add -q "$wt" old >/dev/null 2>&1 \
        || { fail "worktree: premise" "could not add a worktree"; return; }
    out="$(git -C "$wt" push dest old 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] && [ "$(remote_ref refs/heads/old)" = absent ]; then
        ok "a push from a linked worktree runs the hook and is refused"
    else
        fail "worktree: refused" "rc=$rc out=$out"
    fi
    rc=0
    out="$(git -C "$wt" push -q dest origin/new:refs/heads/main 2>&1)" || rc=$?
    [ "$rc" -eq 0 ] && [ "$(remote_ref refs/heads/main)" = "$new_tip" ] \
        && ok "and good history still pushes from it" \
        || fail "worktree: good" "rc=$rc out=$out"
}

# --- 16. --no-verify is the documented escape ---------------------------------------------------
case16() {
    local out rc=0
    pusher bypass
    out="$(git -C "$p" push -q --no-verify dest old 2>&1)" || rc=$?
    [ "$rc" -eq 0 ] && [ "$(remote_ref refs/heads/old)" = "$old_tip" ] \
        && ok "--no-verify bypasses the guard, for a push meant to carry the old history" \
        || fail "bypass: pushed" "rc=$rc out=$out"
}

# --- 17. a leaked selection does not send the hook to another repository ------------------------
# The dotfiles shape: `GIT_WORK_TREE` and `GIT_INDEX_FILE` exported, naming an unrelated
# repository. Git still pushes from the repository it was pointed at, and hands the hook that
# selection; the hook must ask THAT repository and touch nothing in the other. The victim holds
# only old history, so a hook that asked it would refuse a good push ("the public root is not in
# this clone") — which is how asking the wrong repository shows up here.
case17() {
    local out rc=0 victim before after
    victim="$work/victim"
    git clone -q --single-branch --branch old "file://$src" "$victim" >/dev/null 2>&1
    git -C "$victim" cat-file -e "$new_root" 2>/dev/null \
        && { fail "leak: premise" "the victim has the public root, so asking it would not show"; return; }
    before="$(cksum <"$victim/.git/index"; git -C "$victim" for-each-ref)"
    pusher leaked
    out="$(GIT_WORK_TREE="$victim" GIT_INDEX_FILE="$victim/.git/index" \
        git -C "$p" push -q dest origin/new:refs/heads/main 2>&1)" || rc=$?
    if [ "$rc" -eq 0 ] && [ "$(remote_ref refs/heads/main)" = "$new_tip" ]; then
        ok "with GIT_WORK_TREE/GIT_INDEX_FILE leaked from another repository, the hook asks the pushing one"
    else
        fail "leak: good push" "rc=$rc out=$out"
    fi
    rc=0
    out="$(GIT_WORK_TREE="$victim" GIT_INDEX_FILE="$victim/.git/index" \
        git -C "$p" push dest old 2>&1)" || rc=$?
    [ "$rc" -ne 0 ] && [ "$(remote_ref refs/heads/old)" = absent ] \
        && ok "and still refuses the pushing repository's old history" \
        || fail "leak: refused" "rc=$rc out=$out"
    after="$(cksum <"$victim/.git/index"; git -C "$victim" for-each-ref)"
    [ "$before" = "$after" ] \
        && ok "and the other repository's index and refs are untouched" \
        || fail "leak: victim" "the victim changed"
}

run_cases case_premise case1 case2 case3 case4 case5 case6 case7 case8 case9 case10 case11 \
    case12 case13 case14 case14b case14c case15 case16 case17

finish
