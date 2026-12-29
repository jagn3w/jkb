#!/usr/bin/env bash
# fast-tier-paths: scripts/ci-bisect.sh
# scripts/ci-bisect.sh: walks the landings CI has not verified on a staging branch, oldest first, at
# each landing's post commit (never a commit inside one), and names the first at which the command
# fails; 125 skips a landing; a command that passes everywhere "does not reproduce locally". It runs
# in a throwaway worktree under ~/.cache/jkb-wt/ with hooks off, and leaves nothing behind.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work/home"
export XDG_CACHE_HOME="$work/cache"
command -v jq >/dev/null 2>&1 || { skip "jq not installed; CI runs this suite"; ok "skipped: no jq"; finish; exit 0; }

# A staging branch of three landings, each one commit after an inner commit, and a jkb stub whose
# `staging ls --json` reports them (landing 1 verified, 2 and 3 not).
r="$work/repo"
git init -q "$r"; git -C "$r" config user.email t@t; git -C "$r" config user.name t
echo ok >"$r/state"; git -C "$r" add state; git -C "$r" commit -qm base
posts=()
for n in 1 2 3; do
    echo "inner $n" >"$r/inner"; git -C "$r" add inner; git -C "$r" commit -qm "inner $n"
    [ "$n" = 2 ] && echo broken >"$r/state" && git -C "$r" add state
    echo "landing $n" >"$r/landing"; git -C "$r" add landing; git -C "$r" commit -qm "landing $n"
    posts+=("$(git -C "$r" rev-parse HEAD)")
done
# A hook that would leave a mark if git ran it.
mkdir -p "$r/.git/hooks"
printf '#!/bin/sh\ntouch "%s/hook-ran"\n' "$work" >"$r/.git/hooks/post-checkout"
chmod +x "$r/.git/hooks/post-checkout"

mkdir -p "$work/bin"
cat >"$work/bin/jkb" <<STUB
#!/bin/sh
[ "\$*" = "staging ls --json" ] || exit 9
cat <<JSON
[{"branch":"other","ci":null},
 {"branch":"fleet/x","ci":{"landings":[
   {"seq":1,"post":"${posts[0]}","branch":"w1","verified":true},
   {"seq":2,"post":"${posts[1]}","branch":"w2","verified":false},
   {"seq":3,"post":"${posts[2]}","branch":"w3","verified":false}]}}]
JSON
STUB
chmod +x "$work/bin/jkb"

# The stub by $JKB as well as on PATH: ci-bisect.sh asks $JKB first, and a caller's (the land gate's
# jail sets JKB=/bin/false) would otherwise be asked instead of the stub, and fail every case.
bisect() { ( cd "$r" && PATH="$work/bin:$PATH" JKB="$work/bin/jkb" bash "$repo_root/scripts/ci-bisect.sh" "$@" ) 2>&1; }

case_names_the_first_failing_landing() {
    local out rc
    out="$(bisect fleet/x -- sh -c 'echo "at $(cat landing)" >>"$0"; grep -qx ok state' "$work/seen")"; rc=$?
    if [ "$rc" = 0 ] && grep -qx "first failing landing: 2 (w2) at ${posts[1]}" <<<"$out"; then
        ok "the first landing whose post fails is named"
    else
        fail "bisect: first" "exit $rc: $out"
    fi
    [ "$(tr '\n' '|' <"$work/seen")" = "at landing 2|" ] \
        && ok "...testing only the unverified landings' posts, oldest first, and stopping at the first failure" \
        || fail "bisect: walk" "the command saw: $(tr '\n' '|' <"$work/seen")"
    [ ! -e "$work/hook-ran" ] && ok "...with git's hooks off" || fail "bisect: hooks" "a hook ran"
    [ -z "$(ls -A "$XDG_CACHE_HOME/jkb-wt" 2>/dev/null)" ] && [ "$(git -C "$r" worktree list | wc -l | tr -d ' ')" = 1 ] \
        && ok "...and the throwaway worktree is gone" \
        || fail "bisect: cleanup" "$(ls -A "$XDG_CACHE_HOME/jkb-wt"); $(git -C "$r" worktree list)"
}

case_skip_and_no_repro() {
    local out rc
    out="$(bisect fleet/x -- sh -c 'grep -q "landing 2" landing && exit 125; exit 0')"; rc=$?
    if [ "$rc" = 1 ] && grep -q "landing 2 .*skipped" <<<"$out" && grep -q "^does not reproduce locally" <<<"$out"; then
        ok "125 skips a landing, and a command passing everywhere does not reproduce locally (exit 1)"
    else
        fail "bisect: skip" "exit $rc: $out"
    fi
}

case_usage() {
    local rc
    bisect fleet/x sh >/dev/null; rc=$?
    [ "$rc" = 2 ] && ok "no -- is a usage error" || fail "bisect: usage" "exit $rc"
    bisect other -- true >/dev/null; rc=$?
    [ "$rc" = 2 ] && ok "a branch with nothing unverified has nothing to walk (exit 2)" || fail "bisect: empty" "exit $rc"
}

run_cases case_names_the_first_failing_landing case_skip_and_no_repro case_usage
finish
