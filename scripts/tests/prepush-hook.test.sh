#!/usr/bin/env bash
# fast-tier-paths: scripts/hooks/* scripts/scrub-scan.sh
# scripts/hooks/pre-push's second check: every push hands git's own hook arguments and ref lines to
# `jkb scrub pre-push`, and is refused unless that passes.
#
# The hook is the scrub's trust boundary, so what it passes is pinned exactly: `$1` and `$2` as git
# gave them, and git's stdin byte for byte, and NOTHING else — no range, branch or checkout a caller
# could choose. A fake `jkb` first on PATH records its argv and stdin, then exits with the status the
# case sets. Every push is real: a scratch repository pushing to a scratch bare remote, with the hook
# installed where git runs it, as shipped (`public_root=""`, the root guard unarmed). What `jkb scrub
# pre-push` itself does is `crates/jkb-cli/src/scrub/tests.rs`'s.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
hook_src="$repo_root/scripts/hooks/pre-push"
# shellcheck source=scripts/lib.sh
. "$repo_root/scripts/lib.sh"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work/home"

# The fake jkb, ahead of the harness's stub: it writes its argv one per line to $work/jkb-argv and
# its stdin to $work/jkb-stdin, then exits with $work/jkb-status (0 when absent).
fake="$work/fakebin"
mkdir -p "$fake"
cat >"$fake/jkb" <<EOF
#!/bin/sh
: >"$work/jkb-argv"
for a in "\$@"; do printf '%s\n' "\$a" >>"$work/jkb-argv"; done
cat >"$work/jkb-stdin"
[ -f "$work/jkb-status" ] && exit "\$(cat "$work/jkb-status")"
exit 0
EOF
chmod 755 "$fake/jkb"
export PATH="$fake:$PATH"

# pusher <name> — a repository with two commits on main and an empty bare remote `dest`, the hook
# installed in its .git/hooks as shipped. Sets $p and $remote.
pusher() {
    p="$work/$1"
    remote="$work/$1-remote.git"
    git_q init -q -b main "$p" >/dev/null 2>&1
    git_q -C "$p" commit -q --allow-empty -m one
    git_q -C "$p" commit -q --allow-empty -m two
    git init -q --bare "$remote" >/dev/null 2>&1
    git -C "$p" remote add dest "$remote"
    cp "$hook_src" "$p/.git/hooks/pre-push" && chmod 755 "$p/.git/hooks/pre-push"
    rm -f "$work/jkb-argv" "$work/jkb-stdin" "$work/jkb-status"
}

# capture_stdin <repo> — install, beside the real hook, a probe that records git's own stdin for
# the same push, so the case compares what jkb received with what git wrote.
capture_stdin() {
    mv "$1/.git/hooks/pre-push" "$1/.git/hooks/pre-push.real"
    cat >"$1/.git/hooks/pre-push" <<EOF
#!/bin/sh
tee "$work/git-stdin" | "\$(dirname "\$0")/pre-push.real" "\$@"
EOF
    chmod 755 "$1/.git/hooks/pre-push"
}

case_passes_git_s_inputs_and_nothing_else() {
    local bad="" want rc=0 out
    pusher exact
    capture_stdin "$p"
    git -C "$p" branch -q side
    out="$(git -C "$p" push dest main side:refs/heads/other 2>&1)" || rc=$?
    [ "$rc" = 0 ] || bad="$bad [the push failed: $out]"
    want="$(printf '%s\n' scrub pre-push dest "$remote")"
    [ "$(cat "$work/jkb-argv" 2>/dev/null)" = "$want" ] \
        || bad="$bad [argv was: $(tr '\n' '|' <"$work/jkb-argv" 2>/dev/null)]"
    cmp -s "$work/git-stdin" "$work/jkb-stdin" \
        || bad="$bad [stdin differs: git wrote $(tr '\n' '|' <"$work/git-stdin"), jkb read $(tr '\n' '|' <"$work/jkb-stdin" 2>/dev/null)]"
    [ "$(grep -c '' "$work/jkb-stdin" 2>/dev/null)" = 2 ] || bad="$bad [not both ref lines]"
    # A pushurl differs from the fetch URL: $2 is the URL git pushes to.
    git init -q --bare "$work/exact-push.git" >/dev/null 2>&1
    git -C "$p" config remote.dest.pushurl "$work/exact-push.git"
    git -C "$p" push -q dest main >/dev/null 2>&1
    [ "$(sed -n 4p "$work/jkb-argv")" = "$work/exact-push.git" ] \
        || bad="$bad [the pushurl was not \$2: $(tr '\n' '|' <"$work/jkb-argv")]"
    [ -z "$bad" ] && ok "the hook runs jkb scrub pre-push with git's \$1 \$2 and stdin, byte for byte, and nothing else" \
        || fail "hook inputs" "$bad"
}

case_refuses_on_1_and_2() {
    local bad="" status rc out
    for status in 1 2; do
        pusher "refuse$status"
        echo "$status" >"$work/jkb-status"
        rc=0
        out="$(git -C "$p" push dest main 2>&1)" || rc=$?
        [ "$rc" -ne 0 ] || bad="$bad [exit $status: the push passed]"
        git -C "$remote" rev-parse -q --verify refs/heads/main >/dev/null \
            && bad="$bad [exit $status: the remote got main]"
        case "$out" in *"jkb pre-push: refusing the push: the personal-identifier scan did not pass"*) ;;
            *) bad="$bad [exit $status: no refusal line: $out]" ;; esac
    done
    pusher passes
    echo 0 >"$work/jkb-status"
    git -C "$p" push -q dest main >/dev/null 2>&1 \
        && git -C "$remote" rev-parse -q --verify refs/heads/main >/dev/null \
        || bad="$bad [exit 0: the push did not land]"
    [ -z "$bad" ] && ok "the push is refused when jkb exits 1 or 2, and lands when it exits 0" \
        || fail "refusal" "$bad"
}

case_refuses_without_jkb() {
    local bad="" rc=0 out bin t
    pusher nojkb
    # A PATH holding what the hook and git need, and no jkb.
    bin="$work/nojkb-bin"
    mkdir -p "$bin"
    for t in git mktemp cat rm sh; do
        ln -s "$(command -v "$t")" "$bin/$t"
    done
    out="$(PATH="$bin" git -C "$p" push dest main 2>&1)" || rc=$?
    [ "$rc" -ne 0 ] || bad="$bad [the push passed]"
    git -C "$remote" rev-parse -q --verify refs/heads/main >/dev/null && bad="$bad [the remote got main]"
    case "$out" in *"jkb pre-push: jkb not found: the push cannot be scanned"*) ;;
        *) bad="$bad [no refusal line: $out]" ;; esac
    [ -z "$bad" ] && ok "with no jkb on PATH the push is refused, naming why" || fail "no jkb" "$bad"
}

case_scans_with_the_root_guard_unarmed() {
    local bad=""
    pusher unarmed
    grep -qx 'public_root=""   # armed by the fresh-start runbook; 40 or 64 lower-case hex, or empty' \
        "$p/.git/hooks/pre-push" || bad="$bad [the hook as shipped is armed]"
    git -C "$p" push -q dest main >/dev/null 2>&1
    [ -s "$work/jkb-argv" ] || bad="$bad [jkb was not run]"
    [ -z "$bad" ] && ok "with public_root=\"\" the root guard is skipped and the scan still runs" \
        || fail "unarmed" "$bad"
}

case_scans_through_the_global_chainer() {
    local bad="" hooks rc=0 out
    pusher chained
    hooks="$work/globalhooks"
    mkdir -p "$hooks"
    install_chainer "$hooks/pre-push" >/dev/null
    git config --global core.hooksPath "$hooks"
    echo 1 >"$work/jkb-status"
    out="$(git -C "$p" push dest main 2>&1)" || rc=$?
    git config --global --unset core.hooksPath
    [ "$rc" -ne 0 ] || bad="$bad [the push passed]"
    [ "$(sed -n 1,2p "$work/jkb-argv" 2>/dev/null | tr '\n' ' ')" = "scrub pre-push " ] \
        || bad="$bad [jkb was not run through the chainer: $out]"
    [ "$(grep -c '' "$work/jkb-stdin" 2>/dev/null)" = 1 ] || bad="$bad [the ref line did not reach jkb]"
    [ -z "$bad" ] && ok "a push through the global pre-push chainer is scanned, with git's stdin" \
        || fail "chainer" "$bad"
}

run_cases case_passes_git_s_inputs_and_nothing_else case_refuses_on_1_and_2 case_refuses_without_jkb \
    case_scans_with_the_root_guard_unarmed case_scans_through_the_global_chainer

finish
