#!/usr/bin/env bash
# ci-bisect.sh <branch> -- <command…> — find which landing on a staging branch broke <command>.
#
# When CI is red on a staging branch that took several fast landings, the failing commit is CI's
# post, and any of the landings since the last green one can be the cause. This walks their posts
# oldest first — read from `jkb staging ls --json`, so a landing is the unit, never a commit inside
# one — runs <command> in a throwaway detached worktree at each, and names the first landing at which
# it fails. Exit 125 from <command> means "cannot test this one" (git bisect's convention) and the
# landing is skipped.
#
# Exit: 0 — a first failing landing was named; 1 — <command> passes at every landing ("does not
# reproduce locally": the failure is CI's environment, not a landing); 2 — usage, or nothing to walk.
#
# The worktree lives under ~/.cache/jkb-wt/ (never /tmp, which dies with the container) and git runs
# hooks-off in it, so checking a landing out never runs that landing's own hooks.
set -uo pipefail
# The caller's repository selection, dropped before any git: an exported GIT_WORK_TREE would outrank
# every -C below and check landings out over some other tree.
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR \
      GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES

usage() { echo "usage: ci-bisect.sh <branch> -- <command…>" >&2; exit 2; }
[ "$#" -ge 3 ] && [ "$2" = "--" ] || usage
branch="$1"; shift 2
JKB="${JKB:-jkb}"

command -v jq >/dev/null 2>&1 || { echo "ci-bisect: jq is required to read jkb's JSON" >&2; exit 2; }
root="$(git rev-parse --show-toplevel 2>/dev/null)" || { echo "ci-bisect: not inside a git checkout" >&2; exit 2; }

# The landings since the last one CI verified, oldest first: "<seq> <post> <branch>".
listing="$("$JKB" staging ls --json)" || { echo "ci-bisect: \`jkb staging ls --json\` failed" >&2; exit 2; }
landings="$(jq -r --arg b "$branch" '
    .[] | select(.branch == $b) | .ci // empty | .landings[]
    | select(.verified | not) | select(.post != null)
    | "\(.seq) \(.post) \(.branch // "-")"' <<<"$listing")"
if [ -z "$landings" ]; then
    echo "ci-bisect: $branch has no landing CI has not verified, so there is nothing to walk" >&2
    exit 2
fi

wt_root="${XDG_CACHE_HOME:-$HOME/.cache}/jkb-wt"
mkdir -p "$wt_root"
wt="$(mktemp -d "$wt_root/ci-bisect.XXXXXX")"
rmdir "$wt"
git_nohooks() { git -c core.hooksPath=/dev/null "$@"; }
cleanup() { git_nohooks -C "$root" worktree remove --force "$wt" >/dev/null 2>&1 || rm -rf "$wt"; }
trap cleanup EXIT

first=""
while read -r seq post from; do
    [ -n "$seq" ] || continue
    if [ ! -d "$wt" ]; then
        git_nohooks -C "$root" worktree add -q --detach "$wt" "$post" || { echo "ci-bisect: could not check out $post" >&2; exit 2; }
    else
        git_nohooks -C "$wt" checkout -q --detach "$post" || { echo "ci-bisect: could not check out $post" >&2; exit 2; }
    fi
    ( cd "$wt" && "$@" ) >"$wt.log" 2>&1
    rc=$?
    case "$rc" in
        0) echo "landing $seq ($from) at ${post:0:12}: passes" ;;
        125) echo "landing $seq ($from) at ${post:0:12}: skipped (the command could not test it)" ;;
        *) echo "landing $seq ($from) at ${post:0:12}: FAILS (exit $rc)"
           first="$seq $post $from"
           tail -n 20 "$wt.log" | sed 's/^/    /'
           break ;;
    esac
done <<<"$landings"
rm -f "$wt.log"

if [ -n "$first" ]; then
    read -r seq post from <<<"$first"
    echo "first failing landing: $seq ($from) at $post"
    exit 0
fi
echo "does not reproduce locally: the command passes at every landing CI has not verified on $branch"
exit 1
