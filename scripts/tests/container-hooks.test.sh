#!/usr/bin/env bash
# fast-tier-paths: .container/* scripts/setup.sh scripts/cargo-pool.sh scripts/auto-mode.sh scripts/link-claude-memory.sh scripts/hooks/*
# The host's global git hooks reaching the dev container (.container/lib.sh's dc_container_hooks_dir,
# dc_mirror_hooks, dc_mirror_host_hooks), and setup.sh's remote-mode profile.
#
# Why it exists: VS Code copies the host's ~/.gitconfig into the container, and its global
# core.hooksPath names a host directory the container cannot see. Git treats a missing hooks
# directory as an empty one, so no hook ran in there and nothing said so: commits skipped the
# host's hooks and post-merge never fired. These cases pin the mirror that fixes it, against a stub
# `docker` that runs the container-side script locally under a scratch root, and pin setup.sh
# stopping after the binary when post-merge runs it in the container.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=.container/lib.sh
. "$repo_root/.container/lib.sh"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work/home"
# lib.sh computed the kit's home from the REAL HOME when it was sourced above; the mirror stages its
# archive there, so it is pointed into the scratch home before any case runs.
DC_KIT_HOME="$HOME/.local/share/jkb-container-kit"; DC_KIT_DIR="$DC_KIT_HOME/kit"

# A stub `docker` for `exec`. Every absolute path argument is re-rooted under $CTR_ROOT, so "the
# container" is a scratch directory. `-u root` runs the script with three tools shimmed to behave
# as they do for root, because the test is not root:
#   chown  records the inode of every file it would have given to root (mv keeps an inode);
#   stat   answers uid 0 for exactly those inodes, and the real uid for everything else, so a
#          directory the mirror did not make still reads as not root's (the forged-marker case);
#   tar    extracts keeping each mode exactly (-p). As a normal user GNU tar applies the umask,
#          which silently did the mirror's chmod for it: with the chmod deleted, this stayed green.
# Each call is logged to $DOCKER_LOG as its user and verb.
# THE ROOT STEP IS GNU CODE: it runs in the container, which is Ubuntu, and uses `mv -T`, `stat -c`
# and `tar --warning`, none of which BSD's tools accept. So the stub hands it GNU's, found as
# gmv/gstat/gtar (Homebrew's coreutils and gnu-tar) or as the plain names where those ARE GNU. On a
# machine with neither, every case that reaches the root step SKIPS, loudly and with the reason,
# instead of failing on a flag the container never lacks. A review found this suite red on the Mac,
# where check.sh runs it, for exactly that. STUB_FORCE_NO_GNU=1 takes that arm on purpose.
gnu_tool() { # gnu_tool <name> -> the path of a GNU build of it
    local c p
    [ "${STUB_FORCE_NO_GNU:-0}" = 1 ] && return 1
    for c in "g$1" "$1"; do
        p="$(command -v "$c" 2>/dev/null)" || continue
        grep -q GNU <<<"$("$p" --version 2>/dev/null | head -1)" && { printf '%s' "$p"; return 0; }
    done
    return 1
}
gnu_mv="$(gnu_tool mv)" && gnu_stat="$(gnu_tool stat)" && gnu_tar="$(gnu_tool tar)" && have_gnu=1 || have_gnu=0
# need_gnu -- first line of every case that reaches the root step.
need_gnu() {
    [ "$have_gnu" = 1 ] && return 0
    skip "${FUNCNAME[1]}: the container's root step needs GNU mv, stat and tar (brew install coreutils gnu-tar); Linux CI runs it"
    return 1
}

make_stub() {
    stub_dir="$work/stub-$RANDOM"; mkdir -p "$stub_dir/bin" "$stub_dir/shim" "$stub_dir/root/tmp"
    # Resolved, because the root step refuses a parent reached through a symlink, and on macOS the
    # temp directory itself is one (/var -> /private/var).
    stub_dir="$(cd "$stub_dir" && pwd -P)"
    : > "$stub_dir/root-inodes"
    cat > "$stub_dir/shim/chown" <<SHIM
#!/bin/sh
for a in "\$@"; do case "\$a" in /*) find "\$a" -exec ${gnu_stat:-stat} -c %i {} + >> "$stub_dir/root-inodes" ;; esac; done
exit 0
SHIM
    cat > "$stub_dir/shim/stat" <<SHIM
#!/bin/sh
real=${gnu_stat:-stat}
if [ "\$1" = -c ] && [ "\$2" = %u ]; then
    ino="\$("\$real" -c %i "\$3")" || exit 1
    grep -qx "\$ino" "$stub_dir/root-inodes" && { echo 0; exit 0; }
fi
exec "\$real" "\$@"
SHIM
    # ...and records the directory it extracts into, so a case can assert WHERE the copy is staged.
    printf '#!/bin/sh\nprintf "%%s\\n" "$*" >> "%s"\nexec %s -p "$@"\n' "$stub_dir/tar-log" "${gnu_tar:-tar}" > "$stub_dir/shim/tar"
    printf '#!/bin/sh\nexec %s "$@"\n' "${gnu_mv:-mv}" > "$stub_dir/shim/mv"
    chmod +x "$stub_dir/shim/chown" "$stub_dir/shim/stat" "$stub_dir/shim/tar" "$stub_dir/shim/mv"
    cat > "$stub_dir/bin/docker" <<'STUB'
#!/usr/bin/env bash
[ "$1" = exec ] || { echo "stub docker: only exec" >&2; exit 2; }
shift; user=vscode; pinned=no
while [ $# -gt 0 ]; do
    case "$1" in
        -i) shift ;;
        -u) user="$2"; shift 2 ;;
        -e) [ "$2" = PATH=/usr/bin:/bin ] && pinned=yes; shift 2 ;;
        *)  break ;;
    esac
done
shift   # the container name
# Logged by the program's NAME, so the cases read `root sh` whether it was spelled `sh` or `/bin/sh`;
# how it was spelled, and whether PATH was pinned, go to a second log a case asserts on.
printf '%s %s\n' "$user" "${1##*/}" >> "$DOCKER_LOG"
printf '%s %s pinned=%s\n' "$user" "$1" "$pinned" >> "$DOCKER_LOG.exec"
# THE PROGRAM IS NOT RE-ROOTED: it is the container's /bin/sh, which the scratch root does not hold.
# Every other absolute argument names a place to act on, and is.
prog="$1"; shift
args=("$prog")
for a in "$@"; do case "$a" in /*) args+=("$CTR_ROOT$a") ;; *) args+=("$a") ;; esac; done
# TMPDIR inside the scratch root, so the root step's staging directory is on the same filesystem
# as its target and a move keeps inodes, as it does in the container (/tmp there).
if [ "$user" = root ]; then PATH="$ROOT_SHIM:$PATH" TMPDIR="$CTR_ROOT/tmp" exec "${args[@]}"; fi
exec "${args[@]}"
STUB
    chmod +x "$stub_dir/bin/docker"
    export CTR_ROOT="$stub_dir/root" ROOT_SHIM="$stub_dir/shim" DOCKER_LOG="$stub_dir/log" TAR_LOG="$stub_dir/tar-log"
    : > "$DOCKER_LOG"; : > "$DOCKER_LOG.exec"
    docker_cmd="$stub_dir/bin/docker"
}

# host_hooks — a host hooks directory: an executable hook, a symlinked hook, a non-hook file.
host_hooks() {
    src="$work/host-$RANDOM/hooks"; mkdir -p "$src" "${src%/hooks}/real"
    # Group-writable on purpose: the mirror must not carry a write bit for anyone but root.
    printf '#!/bin/sh\necho commit-msg ran\n' > "$src/commit-msg"; chmod 775 "$src/commit-msg"
    printf '#!/bin/sh\necho post-merge ran\n' > "${src%/hooks}/real/post-merge"; chmod 755 "${src%/hooks}/real/post-merge"
    ln -s "${src%/hooks}/real/post-merge" "$src/post-merge"
}

case1_the_container_path_is_what_git_in_there_resolves() {
    local bad="" got
    for pair in "/Users/me/.config/git/hooks=/Users/me/.config/git/hooks" \
                "~/.config/git/hooks=/home/vscode/.config/git/hooks" "~=/home/vscode" \
                "~/.config/git/hooks/=/home/vscode/.config/git/hooks" "/Users/me/hooks//=/Users/me/hooks" "/=/"; do
        got="$(dc_container_hooks_dir "${pair%%=*}")" || got="(rc $?)"
        [ "$got" = "${pair#*=}" ] || bad="$bad [${pair%%=*} -> $got]"
    done
    for raw in "~other/hooks" ".githooks" "hooks" ""; do
        if got="$(dc_container_hooks_dir "$raw")"; then bad="$bad [$raw -> $got, wanted nothing]"; fi
    done
    if [ -z "$bad" ]; then ok "absolute and ~/ paths map to where git in the container looks, trailing slashes dropped; ~user, relative and empty map to nothing"
    else fail "absolute and ~/ paths map to where git in the container looks, trailing slashes dropped; ~user, relative and empty map to nothing" "$bad"; fi
}

# THE CASE THIS EXISTS FOR: the host's hooks arrive, runnable, at the path git resolves, with the
# symlinked one dereferenced (it would dangle in there), marked, and not writable by the group or
# others. The container-side step ran as root, and the parent under the home was made as vscode.
# The copy is STAGED in the root step's private temp directory, never beside the target: beside it,
# in a directory the container user can write, a symlink raced into the staging name would steer
# root's extraction and chmod anywhere. The race itself cannot be staged deterministically, so the
# property that removes it is what is pinned.
case2_a_mirror_arrives_runnable_marked_and_root_side() {
    need_gnu || return 0
    make_stub; host_hooks
    local dst=/home/vscode/.config/git/hooks out rc
    out="$(dc_mirror_hooks "$src" "$dst" ctr "$docker_cmd" 2>&1)"; rc=$?
    local d="$CTR_ROOT$dst" mode
    mode="$(stat -c '%a' "$d/commit-msg" 2>/dev/null || stat -f '%Lp' "$d/commit-msg")"
    if [ "$rc" -eq 0 ] && [ "$("$d/commit-msg")" = "commit-msg ran" ] && [ ! -L "$d/post-merge" ] \
       && [ "$("$d/post-merge")" = "post-merge ran" ] && [ -f "$d/$DC_HOOKS_MIRROR_MARKER" ] \
       && [ "$mode" = 755 ] && grep -q '^root sh$' "$DOCKER_LOG" && grep -q '^vscode mkdir$' "$DOCKER_LOG" \
       && [[ "$(cat "$TAR_LOG")" == "-C $CTR_ROOT/tmp/"* ]]; then
        ok "the host's hooks arrive runnable, symlinks dereferenced, marked, a group-writable hook made 755, written by root"
    else
        fail "the host's hooks arrive runnable, symlinks dereferenced, marked, a group-writable hook made 755, written by root" \
             "rc=$rc out=$out mode=$mode log=$(tr '\n' ';' < "$DOCKER_LOG") tar=$(cat "$TAR_LOG") ls=$(ls -la "$d" 2>&1)"
    fi
}

# Every start re-mirrors: an edited hook arrives, a deleted one goes. A copy that only ever added
# would keep running a hook the host had removed.
case3_a_re_mirror_replaces_rather_than_merges() {
    need_gnu || return 0
    make_stub; host_hooks
    local dst=/Users/me/.config/git/hooks
    dc_mirror_hooks "$src" "$dst" ctr "$docker_cmd" >/dev/null 2>&1
    printf '#!/bin/sh\necho edited\n' > "$src/commit-msg"; rm "$src/post-merge"
    dc_mirror_hooks "$src" "$dst" ctr "$docker_cmd" >/dev/null 2>&1; local rc=$?
    local d="$CTR_ROOT$dst"
    if [ "$rc" -eq 0 ] && [ "$("$d/commit-msg")" = edited ] && [ ! -e "$d/post-merge" ] && [ -z "$(ls -A "$CTR_ROOT/tmp")" ]; then
        ok "a second mirror carries an edit and drops a deleted hook, leaving no staging directory"
    else
        fail "a second mirror carries an edit and drops a deleted hook, leaving no staging directory" "rc=$rc $(ls -la "$d" "$d.jkb-new" 2>&1)"
    fi
}

# A directory at the target that the mirror did not make is somebody's, and is refused untouched.
case4_a_directory_it_did_not_make_is_left_alone() {
    need_gnu || return 0
    make_stub; host_hooks
    local dst=/Users/me/.config/git/hooks d
    d="$CTR_ROOT$dst"; mkdir -p "$d"; printf 'mine\n' > "$d/pre-push"
    local err; err="$(dc_mirror_hooks "$src" "$dst" ctr "$docker_cmd" 2>&1 >/dev/null)"; local rc=$?
    if [ "$rc" -eq 1 ] && [ "$(cat "$d/pre-push")" = mine ] && [ ! -e "$d/commit-msg" ] \
       && [[ "$err" == *"was not made by this mirror"* ]]; then
        ok "a directory the mirror did not make is refused, untouched, with the reason"
    else
        fail "a directory the mirror did not make is refused, untouched, with the reason" "rc=$rc err=$err"
    fi
}

# run.sh's step, reading the host's GLOBAL config. Driven through GIT_CONFIG_GLOBAL so the test's
# git config is its own. Unset and relative values mirror nothing: no archive is ever extracted.
case5_the_host_step_reads_the_global_value() {
    need_gnu || return 0   # every host step ends in the root step that writes the record
    need_gnu || return 0
    make_stub; host_hooks
    local cfg="$HOME/.gitconfig" out
    rm -f "$cfg"
    : > "$cfg"
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"
    local unset_ok=no; [[ "$out" == *"no core.hooksPath on the host"* ]] && [ ! -s "$TAR_LOG" ] && unset_ok=yes
    git config --file "$cfg" core.hooksPath .githooks
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"
    local rel_ok=no; [[ "$out" == *"needs no mirror"* ]] && [ ! -s "$TAR_LOG" ] && rel_ok=yes
    git config --file "$cfg" core.hooksPath "$src"
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"
    local abs_ok=no; [ "$("$CTR_ROOT$src/commit-msg" 2>/dev/null)" = "commit-msg ran" ] && abs_ok=yes
    git config --file "$cfg" core.hooksPath "$work/nowhere"
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"; local rc=$?
    local gone_ok=no; [ "$rc" -eq 0 ] && [[ "$out" == *"not a directory here"* ]] && gone_ok=yes
    if [ "$unset_ok$rel_ok$abs_ok$gone_ok" = yesyesyesyes ]; then
        ok "the host step: unset and relative mirror nothing, an absolute path is mirrored to itself, a missing one warns and does not fail"
    else
        fail "the host step: unset and relative mirror nothing, an absolute path is mirrored to itself, a missing one warns and does not fail" \
             "unset=$unset_ok relative=$rel_ok absolute=$abs_ok missing=$gone_ok out=$out"
    fi
}

# post-merge runs setup.sh after a pull. In the container (JKB_REMOTE set) it must rebuild the
# binary and stop: scaffold and topic need a local database, services a service manager, and the
# git-hooks step would try to write a chainer into the read-only mirror. Stubbed cargo and jkb log
# every call, so "stopped" is observed rather than inferred from the message.
# remote_setup <1 if the stub cargo changes the binary, 0 if not> -- run a COPY of setup.sh in remote
# mode (see CONFINED below) and set $out, $rc, $calls and $d.
remote_setup() { # remote_setup <0|1> [setup.sh flags...]
    local t changes="$1"; shift
    d="$work/setup-$RANDOM"
    mkdir -p "$d/home" "$d/cargo/bin" "$d/repo/scripts/hooks"
    cp "$repo_root/scripts/setup.sh" "$repo_root/scripts/lib.sh" "$repo_root/scripts/cargo-pool.sh" "$d/repo/scripts/"
    cp "$repo_root/scripts/hooks/post-merge" "$d/repo/scripts/hooks/"
    git init -q "$d/repo"
    # REMOTE_HOOK_INSTALLED=1: the shared .git already holds this checkout's post-merge, as it does
    # once the host's setup.sh has run since the last change to the hook.
    [ "${REMOTE_HOOK_INSTALLED:-0}" = 1 ] && cp "$repo_root/scripts/hooks/post-merge" "$d/repo/.git/hooks/post-merge"
    printf '#!/bin/sh\necho "jkb $*" >> "%s"\necho "jkb 0.0.0-stub"\n' "$d/calls" > "$d/cargo/bin/jkb"
    # The stub cargo "installs" by appending to the jkb stub when asked to change it, which is what
    # a rebuild from changed sources does to the binary's bytes.
    if [ -n "${RS_OFFLINE_FAILS:-}" ]; then
        printf '#!/bin/sh\necho "cargo $*" >> "%s"\ncase "$*" in *--offline*) exit 101 ;; esac\necho "# rebuilt" >> "%s"\n' "$d/calls" "$d/cargo/bin/jkb" > "$d/cargo/bin/cargo"
    elif [ "$changes" = 1 ]; then
        printf '#!/bin/sh\necho "cargo $*" >> "%s"\necho "# rebuilt" >> "%s"\n' "$d/calls" "$d/cargo/bin/jkb" > "$d/cargo/bin/cargo"
    else
        printf '#!/bin/sh\necho "cargo $*" >> "%s"\n' "$d/calls" > "$d/cargo/bin/cargo"
    fi
    printf '#!/bin/sh\necho link-claude-memory >> "%s"\n' "$d/calls" > "$d/repo/scripts/link-claude-memory.sh"
    chmod +x "$d/repo/scripts/link-claude-memory.sh"
    for t in systemctl launchctl pnpm code; do
        printf '#!/bin/sh\necho "%s $*" >> "%s"\nexit 1\n' "$t" "$d/calls" > "$d/cargo/bin/$t"
    done
    chmod +x "$d/cargo/bin/"*
    : > "$d/calls"
    rc=0
    # Not the dev container unless the case says so (RS_MARKER): the build pool's guard, which
    # setup.sh asks before its container `cargo install`, is case6c's subject. Nor told a private
    # target dir is allowed, whoever runs this: the land gate's jail sets JKB_ALLOW_PRIVATE_TARGET=1
    # for its own builds, which let case6c's private target past the guard to the free-space floor,
    # where it read the jail's real /tmp instead of being refused for the target dir.
    out="$(HOME="$d/home" CARGO_HOME="$d/cargo" PATH="$d/cargo/bin:$PATH" JKB_REMOTE=host.docker.internal:7117 \
           JKB_CONTAINER_MARKER="${RS_MARKER:-$d/not-a-container}" JKB_ALLOW_PRIVATE_TARGET= \
           bash "$d/repo/scripts/setup.sh" --no-extension --no-service "$@" 2>&1)" || rc=$?
    calls="$(tr '\n' ';' < "$d/calls")"
}

# CONFINED, because the watch-it-fail step deletes the very guard under test, and then setup.sh runs
# its host installer for real (a review found that: services restarted, VS Code's extension
# installed, hooks written into this checkout). So it runs a COPY of setup.sh in a scratch repo, with
# --no-extension --no-service, and with every service manager and installer it could reach on PATH
# as a stub that fails and logs. Mutated, it can only write under $d.
# OFFLINE FIRST IN HERE, online only if that fails: the egress firewall blocks index.crates.io, so
# the post-merge rebuild failed while every dependency was cached (2026-10-03); a cold cache at first
# create still needs the network.
case6b_setup_sh_in_remote_mode_falls_back_online_when_offline_fails() {
    RS_OFFLINE_FAILS=1 remote_setup 1
    if [ "$rc" -eq 0 ] && [[ "$calls" == "cargo install --offline --path crates/jkb-cli --locked --force;cargo install --path crates/jkb-cli --locked --force;"* ]]; then
        ok "setup.sh with JKB_REMOTE builds offline first, and online only when that fails"
    else
        fail "setup.sh with JKB_REMOTE builds offline first, and online only when that fails" "rc=$rc calls=$calls"
    fi
}

# THE CONTAINER'S `cargo install` BUILDS INTO A SHARED POOL, so setup.sh asks the pool's guard first,
# as every cargo wrapper does: a target dir outside the pool is refused before cargo runs.
case6c_setup_sh_in_the_container_asks_the_build_pool_guard() {
    : >"$work/rs-marker"
    RS_MARKER="$work/rs-marker" CARGO_TARGET_DIR="$work/private-target" remote_setup 1
    if [ "$rc" -ne 0 ] && [[ "$calls" != *"cargo install"* ]] && [[ "$out" == *"refusing to build into $work/private-target"* ]]; then
        ok "setup.sh in the container asks the build-pool guard before cargo install"
    else
        fail "setup.sh in the container asks the build-pool guard before cargo install" "rc=$rc calls=$calls out=$(tail -4 <<<"$out")"
    fi
}

case6_setup_sh_in_remote_mode_rebuilds_the_binary_and_stops() {
    remote_setup 1
    if [ "$rc" -eq 0 ] && [[ "$calls" == "cargo install --offline --path crates/jkb-cli --locked --force;"* ]] \
       && [ "$(grep -c '^jkb ' "$d/calls")" = "$(grep -c '^jkb --version$' "$d/calls")" ] \
       && [[ "$out" == *"remote mode"* ]] && [[ "$out" != *"installing git hooks"* ]] \
       && [[ "$out" == *"this jkb changed"* ]] && [[ "$out" == *".container/install-extensions.sh"* ]]; then
        ok "setup.sh with JKB_REMOTE rebuilds the binary, asks jkb nothing but its version, warns when it changed, names the container's extension step, and stops before the hooks"
    else
        fail "setup.sh with JKB_REMOTE rebuilds the binary, asks jkb nothing but its version, warns when it changed, names the container's extension step, and stops before the hooks" \
             "rc=$rc calls=$calls out=$(tail -8 <<<"$out")"
    fi
}

# ...and stays quiet when the rebuild produced the same binary (a pull touching only scripts/):
# a warning on every pull is one nobody reads.
case19_setup_sh_in_remote_mode_is_quiet_when_the_binary_did_not_change() {
    remote_setup 0
    if [ "$rc" -eq 0 ] && [[ "$out" == *"remote mode"* ]] && [[ "$out" != *"this jkb changed"* ]]; then
        ok "setup.sh with JKB_REMOTE does not warn about the server when the rebuild changed nothing"
    else
        fail "setup.sh with JKB_REMOTE does not warn about the server when the rebuild changed nothing" "rc=$rc out=$(tail -8 <<<"$out")"
    fi
}


# THE REVIEW'S MUST-FIX. A trailing slash (tab completion writes one, git accepts it) put the old
# staging directory inside the target, and every start deleted both and left no hooks. Driven
# through the host step, twice, because the second start is the one that replaces.
case7_a_trailing_slash_mirrors_and_re_mirrors() {
    need_gnu || return 0
    make_stub
    local cfg="$HOME/.gitconfig" d="$CTR_ROOT/home/vscode/.config/git/hooks"
    rm -f "$cfg"
    mkdir -p "$HOME/.config/git/hooks"; printf '#!/bin/sh\necho slash ran\n' > "$HOME/.config/git/hooks/commit-msg"
    chmod 755 "$HOME/.config/git/hooks/commit-msg"
    git config --file "$cfg" core.hooksPath "~/.config/git/hooks/"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    local first; first="$("$d/commit-msg" 2>/dev/null)"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    if [ "$first" = "slash ran" ] && [ "$("$d/commit-msg" 2>/dev/null)" = "slash ran" ]; then
        ok "a hooksPath with a trailing slash mirrors, and the next start's replace still leaves the hooks"
    else
        fail "a hooksPath with a trailing slash mirrors, and the next start's replace still leaves the hooks" "first=$first $(ls -la "$d" 2>&1)"
    fi
}

# A hooksPath inside a bind (here ~/repos) IS the host's own directory in there. Nothing is copied,
# nothing is extracted, and nothing says hooks are missing.
case8_a_hooks_path_inside_a_bind_is_left_to_the_bind() {
    need_gnu || return 0   # every host step ends in the root step that writes the record
    make_stub
    local cfg="$HOME/.gitconfig" out
    rm -f "$cfg"
    git config --file "$cfg" core.hooksPath "~/repos/dotfiles/hooks"
    mkdir -p "$HOME/repos/dotfiles/hooks"
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"
    if [ ! -s "$TAR_LOG" ] && [[ "$out" == *"already runs the host's own copy"* ]]; then
        ok "a hooksPath inside a bind mount is left to the bind: nothing copied"
    else
        fail "a hooksPath inside a bind mount is left to the bind: nothing copied" "out=$out log=$(tr '\n' ';' < "$DOCKER_LOG")"
    fi
}

# THE FORGERY. A directory carrying the marker but not owned by root is not the mirror: anything
# that can write a directory can write a file of that name into it. Root must not replace it.
case9_a_forged_marker_is_refused() {
    need_gnu || return 0
    make_stub; host_hooks
    local dst=/Users/me/.config/git/hooks d
    d="$CTR_ROOT$dst"; mkdir -p "$d"; : > "$d/$DC_HOOKS_MIRROR_MARKER"; printf 'mine\n' > "$d/pre-push"
    local err; err="$(dc_mirror_hooks "$src" "$dst" ctr "$docker_cmd" 2>&1 >/dev/null)"; local rc=$?
    if [ "$rc" -eq 1 ] && [ "$(cat "$d/pre-push")" = mine ] && [ ! -e "$d/commit-msg" ] \
       && [[ "$err" == *"root-owned directory carrying"* ]]; then
        ok "a marker in a directory root does not own is refused, and the directory is untouched"
    else
        fail "a marker in a directory root does not own is refused, and the directory is untouched" "rc=$rc err=$err"
    fi
}

# A host directory tar cannot read whole (a dangling symlink, measured) sends NOTHING: the previous
# mirror stays exactly as it was, and no root step runs.
case10_a_partial_archive_is_never_installed() {
    need_gnu || return 0
    make_stub; host_hooks
    local dst=/Users/me/.config/git/hooks d="$CTR_ROOT/Users/me/.config/git/hooks"
    dc_mirror_hooks "$src" "$dst" ctr "$docker_cmd" >/dev/null 2>&1
    : > "$DOCKER_LOG"
    printf '#!/bin/sh\necho new\n' > "$src/commit-msg"; ln -s "$work/does-not-exist" "$src/pre-commit"
    local err; err="$(dc_mirror_hooks "$src" "$dst" ctr "$docker_cmd" 2>&1 >/dev/null)"; local rc=$?
    if [ "$rc" -eq 1 ] && [ "$("$d/commit-msg")" = "commit-msg ran" ] && ! grep -q '^root ' "$DOCKER_LOG" \
       && [[ "$err" == *"nothing was copied"* ]]; then
        ok "an archive that could not be built whole sends nothing: the previous mirror is untouched"
    else
        fail "an archive that could not be built whole sends nothing: the previous mirror is untouched" \
             "rc=$rc err=$err now=$("$d/commit-msg" 2>&1) log=$(tr '\n' ';' < "$DOCKER_LOG")"
    fi
}

# A parent reached through a symlink would carry root's swap somewhere else, so it is refused.
case11_a_symlinked_parent_is_refused() {
    need_gnu || return 0
    make_stub; host_hooks
    mkdir -p "$CTR_ROOT/elsewhere" "$CTR_ROOT/Users"; ln -s "$CTR_ROOT/elsewhere" "$CTR_ROOT/Users/me"
    # Two levels below the symlink, so `mkdir -p` (which follows it) would CREATE elsewhere/deep before
    # any check ran; building the parent one component at a time refuses at /Users/me first.
    local err; err="$(dc_mirror_hooks "$src" /Users/me/deep/hooks ctr "$docker_cmd" 2>&1 >/dev/null)"; local rc=$?
    if [ "$rc" -eq 1 ] && [ -z "$(ls -A "$CTR_ROOT/elsewhere")" ] && [[ "$err" == *"/Users/me is a symlink"* ]]; then
        ok "a target whose parent is reached through a symlink is refused, and nothing is written there"
    else
        fail "a target whose parent is reached through a symlink is refused, and nothing is written there" "rc=$rc err=$err $(ls -la "$CTR_ROOT/elsewhere")"
    fi
}


# A split config: ~/.gitconfig includes another file, and THAT sets core.hooksPath. The effective
# read follows includes; the container cannot see the included file, so the value reaches git in
# there through the key run.sh sets, as the container user, in ~/.config/git/config, not through
# VS Code's copy.
case12_a_hooks_path_set_through_an_include_is_found() {
    need_gnu || return 0
    make_stub; host_hooks
    local cfg="$HOME/.gitconfig" inc="$work/included-$RANDOM" got xdg
    rm -f "$cfg"
    git config --file "$inc" core.hooksPath "$src"
    git config --file "$cfg" include.path "$inc"
    got="$(GIT_CONFIG_GLOBAL="$cfg" dc_global_hooks_path)"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    xdg="$(git config --file "$CTR_ROOT$DC_HOOKS_XDG_CONFIG" --get core.hooksPath 2>/dev/null)"
    if [ "$got" = "$src" ] && [ "$("$CTR_ROOT$src/commit-msg" 2>/dev/null)" = "commit-msg ran" ] \
       && [ "$xdg" = "$src" ] && grep -qx "origin=$inc" "$CTR_ROOT$DC_HOST_HOOKS_RECORD"; then
        ok "a hooksPath from an included file is read, mirrored, recorded with its origin, and written to the container's ~/.config/git/config"
    else
        fail "a hooksPath from an included file is read, mirrored, recorded with its origin, and written to the container's ~/.config/git/config" "got=$got xdg=$xdg record=$(cat "$CTR_ROOT$DC_HOST_HOOKS_RECORD" 2>&1)"
    fi
}

# Set to the empty string, git reads "/" and runs nothing: that is said, and nothing is copied. The
# reader tells it apart from unset by its exit status, which is what verify.sh's `empty` arm needs.
case13_an_empty_value_is_not_unset() {
    need_gnu || return 0   # every host step ends in the root step that writes the record
    make_stub
    local cfg="$HOME/.gitconfig" out rc_empty rc_unset
    rm -f "$cfg"
    : > "$cfg"
    GIT_CONFIG_GLOBAL="$cfg" dc_global_hooks_path >/dev/null; rc_unset=$?
    git config --file "$cfg" core.hooksPath ""
    GIT_CONFIG_GLOBAL="$cfg" dc_global_hooks_path >/dev/null; rc_empty=$?
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"
    if [ "$rc_unset" -eq 1 ] && [ "$rc_empty" -eq 0 ] && [[ "$out" == *"empty string"* ]] && [ ! -s "$TAR_LOG" ]; then
        ok "an empty hooksPath reads as set (rc 0), not unset (rc 1), and is reported without a copy"
    else
        fail "an empty hooksPath reads as set (rc 0), not unset (rc 1), and is reported without a copy" "unset=$rc_unset empty=$rc_empty out=$out"
    fi
}


# A target that is itself a symlink is not the mirror, even when it points at one and is owned by
# root: the swap would be following a name, not replacing a directory it made.
case14_a_symlinked_target_is_refused() {
    need_gnu || return 0
    make_stub; host_hooks
    dc_mirror_hooks "$src" /Users/me/real ctr "$docker_cmd" >/dev/null 2>&1
    ln -s "$CTR_ROOT/Users/me/real" "$CTR_ROOT/Users/me/hooks"
    # Owned by root, as far as the root step can tell. `stat` reads the LINK, so a link the container
    # user made already fails the ownership check; this pins the symlink refusal on its own.
    stat -c %i "$CTR_ROOT/Users/me/hooks" >> "$ROOT_SHIM/../root-inodes"
    local err; err="$(dc_mirror_hooks "$src" /Users/me/hooks ctr "$docker_cmd" 2>&1 >/dev/null)"; local rc=$?
    if [ "$rc" -eq 1 ] && [ -L "$CTR_ROOT/Users/me/hooks" ] && [[ "$err" == *"was not made by this mirror"* ]]; then
        ok "a target that is a symlink is refused, even to a real mirror, and the link is left as it was"
    else
        fail "a target that is a symlink is refused, even to a real mirror, and the link is left as it was" "rc=$rc err=$err"
    fi
}


# Every start rewrites the record, root-owned, and the container's ~/.config/git/config with it: a
# host that drops the setting leaves neither a stale value in the record nor one in that file.
case15_the_host_value_is_recorded_on_every_start() {
    need_gnu || return 0
    make_stub; host_hooks
    local cfg="$HOME/.gitconfig" rec="$CTR_ROOT$DC_HOST_HOOKS_RECORD" xdg="$CTR_ROOT$DC_HOOKS_XDG_CONFIG" set_ok=no unset_ok=no
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath "$src"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    # WHO does each step, which is round 5's fix: the copy as root, the config key as the container
    # user (as root, a later `git config --global` in there handed the file to that user and the
    # next start refused it), the record as root. A review flipped the config step to `-u root` and
    # every case stayed green until this was asserted.
    local order; order="$(tr '\n' ';' < "$DOCKER_LOG")"
    [ "$order" = "root sh;vscode sh;root sh;" ] || { fail "every start records the host's state, value, origin and mirror outcome, and sets or unsets the key in the container's hooks config" "docker calls: $order (wanted the copy as root, the config as vscode, the record as root)"; return; }
    grep -qx "state=value" "$rec" && grep -qx "value=$src" "$rec" && grep -qx "origin=$cfg" "$rec" \
        && grep -qx "mirror=ok" "$rec" && grep -qx "applied=$src" "$rec" \
        && [ "$(git config --file "$xdg" --get core.hooksPath)" = "$src" ] && set_ok=yes
    : > "$cfg"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    [ "$(head -1 "$rec")" = state=unset ] && grep -qx "applied=-" "$rec" \
        && ! git config --file "$xdg" --get core.hooksPath >/dev/null 2>&1 && unset_ok=yes
    if [ "$set_ok$unset_ok" = yesyes ]; then ok "every start records the host's state, value, origin and mirror outcome, and sets or unsets the key in the container's hooks config"
    else fail "every start records the host's state, value, origin and mirror outcome, and sets or unsets the key in the container's hooks config" "set=$set_ok unset=$unset_ok record=$(cat "$rec" 2>&1) xdg=$(cat "$xdg" 2>&1)"; fi
}


# The record's READER, which verify.sh uses, against the format its writer emits. Pure file reads,
# so it runs on a Mac without GNU tools. The round-4 review found nothing covered it: not the -nt
# freshness guard, not the parse.
case16_the_record_reader() {
    local d="$work/rec-$RANDOM" got bad=""
    mkdir -p "$d"; : > "$d/marker"; sleep 1
    printf 'state=value\nvalue=\norigin=/h/.gitconfig\nmirror=failed\n' > "$d/rec"
    got="$(dc_read_host_record "$d/rec" "$d/marker" | tr '\037' '|')"
    [ "$got" = "value||/h/.gitconfig|failed|-" ] || bad="$bad [empty value, no applied line: $got]"
    printf 'state=value\nvalue=.githooks\norigin=/h/.gitconfig\nmirror=\napplied=.githooks\n' > "$d/rec"
    got="$(dc_read_host_record "$d/rec" "$d/marker" | tr '\037' '|')"
    [ "$got" = "value|.githooks|/h/.gitconfig||.githooks" ] || bad="$bad [applied: $got]"
    printf 'state=unset\n' > "$d/rec"
    got="$(dc_read_host_record "$d/rec" "$d/marker" | tr '\037' '|')"
    [ "$got" = "unset||||-" ] || bad="$bad [unset: $got]"
    got="$(dc_read_host_record "$d/rec" "$d/no-marker" | tr '\037' '|')"
    [ "$got" = "unset||||-" ] || bad="$bad [no marker: $got]"
    sleep 1; : > "$d/marker"   # a start after the record was written
    got="$(dc_read_host_record "$d/rec" "$d/marker" | tr '\037' '|')"
    [ "$got" = "none||||-" ] || bad="$bad [older than this start: $got]"
    got="$(dc_read_host_record "$d/absent" "$d/marker" | tr '\037' '|')"
    [ "$got" = "none||||-" ] || bad="$bad [absent: $got]"
    if [ -z "$bad" ]; then ok "the record reader keeps empty fields, and reads a record older than this start, or none, as none"
    else fail "the record reader keeps empty fields, and reads a record older than this start, or none, as none" "$bad"; fi
}

# The container's ~/.config/git/config is SHARED with whatever else lives there: run.sh sets one key
# and leaves every other line as it was.
case17_the_hooks_config_keeps_everything_else() {
    need_gnu || return 0
    make_stub; host_hooks
    local cfg="$HOME/.gitconfig" xdg="$CTR_ROOT$DC_HOOKS_XDG_CONFIG"
    mkdir -p "$(dirname "$xdg")"; printf '[user]\n\tname = mine\n' > "$xdg"
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath "$src"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    if [ "$(git config --file "$xdg" --get user.name)" = mine ] && [ "$(git config --file "$xdg" --get core.hooksPath)" = "$src" ]; then
        ok "the hooks config keeps the other settings in the file and sets only core.hooksPath"
    else
        fail "the hooks config keeps the other settings in the file and sets only core.hooksPath" "$(cat "$xdg")"
    fi
}

# The writer and the reader agree: the root step's real output, read back by the function verify.sh
# uses, yields the fields it was given.
case18_the_writer_and_reader_agree() {
    need_gnu || return 0
    make_stub; host_hooks
    local cfg="$HOME/.gitconfig" got
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath "$src"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    got="$(dc_read_host_record "$CTR_ROOT$DC_HOST_HOOKS_RECORD" "$work/no-marker" | tr '\037' '|')"
    if [ "$got" = "value|$src|$cfg|ok|$src" ]; then ok "the record the root step writes reads back field for field"
    else fail "the record the root step writes reads back field for field" "got=$got"; fi
}


# The reader answers what git uses OUTSIDE any repository, whatever directory it is called from: a
# repository's own core.hooksPath travels with the repository and is not the host's setting.
case20_the_reader_ignores_the_repository_it_is_called_from() {
    local r="$work/repo-$RANDOM" cfg="$HOME/.gitconfig" got
    git init -q "$r"; git -C "$r" config core.hooksPath .local-hooks
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath /global/hooks
    got="$(cd "$r" && GIT_CONFIG_GLOBAL="$cfg" dc_global_hooks_path)"
    if [ "$got" = /global/hooks ]; then ok "the reader answers the setting outside any repository, even when called from inside one that sets its own"
    else fail "the reader answers the setting outside any repository, even when called from inside one that sets its own" "got=$got"; fi
}


# THE ROUND-5 MUST-FIX. In a container with no ~/.gitconfig yet, `git config --global` writes the
# XDG file, rewriting it through a lock and a rename. With the file root-owned, that handed it to the
# container user and every later start refused it. Driven with real git: after the user's write,
# the next start still sets the key, keeps the user's line, and says nothing is wrong.
case21_a_user_write_to_the_config_does_not_freeze_the_hooks_path() {
    need_gnu || return 0
    make_stub; host_hooks
    local cfg="$HOME/.gitconfig" xdg="$CTR_ROOT$DC_HOOKS_XDG_CONFIG" out ctrhome="$CTR_ROOT/home/vscode"
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath "$src"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    # What the user does in there: no ~/.gitconfig, so --global means the XDG file.
    env -u GIT_CONFIG_GLOBAL -u XDG_CONFIG_HOME HOME="$ctrhome" git config --global user.email me@example.com
    printf '#!/bin/sh\necho edited\n' > "$src/commit-msg"
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"
    if [ "$(git config --file "$xdg" --get user.email)" = me@example.com ] \
       && [ "$(git config --file "$xdg" --get core.hooksPath)" = "$src" ] \
       && [ "$("$CTR_ROOT$src/commit-msg")" = edited ] && [[ "$out" != *warning* ]]; then
        ok "after the user's own git config --global in there, the next start still sets the hooks path and keeps their setting"
    else
        fail "after the user's own git config --global in there, the next start still sets the hooks path and keeps their setting" "out=$out xdg=$(cat "$xdg")"
    fi
}

# A relative host value means the same in there (git resolves it in each repository), so it is
# applied as it is, and recorded as applied: round 5 found it applied as nothing, and 3e agreeing.
case22_a_relative_value_is_applied_as_it_is() {
    need_gnu || return 0
    make_stub
    local cfg="$HOME/.gitconfig" xdg="$CTR_ROOT$DC_HOOKS_XDG_CONFIG" rec="$CTR_ROOT$DC_HOST_HOOKS_RECORD"
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath .githooks
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    if [ "$(git config --file "$xdg" --get core.hooksPath)" = .githooks ] && grep -qx "applied=.githooks" "$rec" && [ ! -s "$TAR_LOG" ]; then
        ok "a relative hooks path is applied as it is, recorded as applied, and nothing is copied"
    else
        fail "a relative hooks path is applied as it is, recorded as applied, and nothing is copied" "xdg=$(cat "$xdg" 2>&1) rec=$(cat "$rec" 2>&1)"
    fi
}

# Remote mode honours --link-memory (valid in the container), before it stops.
case23_setup_sh_in_remote_mode_honours_link_memory() {
    remote_setup 0 --link-memory
    if [ "$rc" -eq 0 ] && grep -qx "link-claude-memory" "$d/calls" && [[ "$out" == *"remote mode"* ]] \
       && [[ "$out" != *"installing git hooks"* ]]; then
        ok "setup.sh with JKB_REMOTE and --link-memory links memory, then stops"
    else
        fail "setup.sh with JKB_REMOTE and --link-memory links memory, then stops" "rc=$rc calls=$calls out=$(tail -5 <<<"$out")"
    fi
}


# A host config git cannot read leaves the container's key EXACTLY as the last good start set it:
# "unknown" must not become "no hooks" in there (round 6).
case24_an_unreadable_host_config_keeps_the_container_key() {
    need_gnu || return 0
    make_stub; host_hooks
    local cfg="$HOME/.gitconfig" xdg="$CTR_ROOT$DC_HOOKS_XDG_CONFIG" rec="$CTR_ROOT$DC_HOST_HOOKS_RECORD" out
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath "$src"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    printf '[core\n\thooksPath = broken\n' > "$cfg"   # a syntax error git refuses to read
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"
    # This read ignores the (deliberately broken) global file: git parses it at startup even with --file.
    if [ "$(GIT_CONFIG_GLOBAL=/dev/null git config --file "$xdg" --get core.hooksPath)" = "$src" ] && [ "$(head -1 "$rec")" = state=unreadable ] \
       && grep -qx "applied=kept" "$rec" && [[ "$out" == *"could not read"* ]]; then
        ok "an unreadable host config keeps the container's hooks path, and records the state as unreadable, kept"
    else
        fail "an unreadable host config keeps the container's hooks path, and records the state as unreadable, kept" "out=$out xdg=$(cat "$xdg") rec=$(cat "$rec")"
    fi
}

# A write that did not happen is recorded as `failed`, never as `-`, which means "the host sets
# none" and passed (round 6). A leftover config.lock is the measured cause.
case25_a_failed_config_write_is_recorded_as_failed() {
    need_gnu || return 0
    make_stub; host_hooks
    local cfg="$HOME/.gitconfig" xdg="$CTR_ROOT$DC_HOOKS_XDG_CONFIG" rec="$CTR_ROOT$DC_HOST_HOOKS_RECORD" out
    mkdir -p "$(dirname "$xdg")"; : > "$xdg.lock"
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath "$src"
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"
    if grep -qx "applied=failed" "$rec" && [[ "$out" == *"could not set core.hooksPath"* ]]; then
        ok "a config write blocked by a leftover lock is recorded as applied=failed, and said"
    else
        fail "a config write blocked by a leftover lock is recorded as applied=failed, and said" "out=$out rec=$(cat "$rec")"
    fi
}

# A host path that lands inside one of the container's volumes is not the host's there: nothing is
# copied, the key is removed rather than pointed into the volume, and it is said.
case26_a_hooks_path_inside_a_volume_is_not_mirrored() {
    need_gnu || return 0
    make_stub
    local cfg="$HOME/.gitconfig" rec="$CTR_ROOT$DC_HOST_HOOKS_RECORD" out
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath "~/.claude-state/hooks"
    out="$(GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" 2>&1)"
    if [ ! -s "$TAR_LOG" ] && grep -qx "applied=-" "$rec" && grep -qx "mirror=skipped" "$rec" \
       && [[ "$out" == *"inside one of the container's volumes"* ]]; then
        ok "a hooks path inside a container volume is not mirrored, the key is removed, and it is said"
    else
        fail "a hooks path inside a container volume is not mirrored, the key is removed, and it is said" "out=$out rec=$(cat "$rec" 2>&1)"
    fi
}


# The installed repo hook, the one host artifact a pull changes without changing the binary: said
# when the shared .git holds a different one, quiet when it holds this checkout's (round 6).
case27_setup_sh_in_remote_mode_says_when_the_installed_hook_is_stale() {
    local stale quiet
    REMOTE_HOOK_INSTALLED=0 remote_setup 0; stale="$out"
    REMOTE_HOOK_INSTALLED=1 remote_setup 0; quiet="$out"
    if [[ "$stale" == *"post-merge hook installed in"* ]] && [[ "$quiet" != *"post-merge hook installed in"* ]]; then
        ok "setup.sh with JKB_REMOTE says when the installed post-merge hook differs from the checkout's, and not when it matches"
    else
        fail "setup.sh with JKB_REMOTE says when the installed post-merge hook differs from the checkout's, and not when it matches" "stale=$(tail -4 <<<"$stale") quiet=$(tail -4 <<<"$quiet")"
    fi
}

# EVERY EXEC NAMES ITS PROGRAM ABSOLUTELY AND PINS PATH. The image's PATH begins with directories the
# sandbox writes and docker exec hands it to `-u root` too: a planted ~/.cargo/bin/sh ran as root in
# the copy's root step on every start (review round 8's self-review).
case28_every_exec_names_its_program_and_pins_path() {
    need_gnu || return 0
    make_stub; host_hooks
    local cfg="$HOME/.gitconfig" bad_lines
    # A ~/ path, so the copy lands under /home/vscode and the user-side mkdir runs too: four execs.
    mkdir -p "$HOME/.config/git/hooks"; cp "$src/commit-msg" "$HOME/.config/git/hooks/"
    rm -f "$cfg"; git config --file "$cfg" core.hooksPath "~/.config/git/hooks"
    GIT_CONFIG_GLOBAL="$cfg" dc_mirror_host_hooks ctr "$repo_root/.container/container.json" "$docker_cmd" >/dev/null 2>&1
    bad_lines="$(grep -v '^[a-z]* /[^ ]* pinned=yes$' "$DOCKER_LOG.exec")"
    if [ "$(grep -c . "$DOCKER_LOG.exec")" -eq 4 ] && [ -z "$bad_lines" ]; then
        ok "every docker exec of the hooks step names an absolute program and pins PATH (mkdir, the copy, the config, the record)"
    else
        fail "every docker exec of the hooks step names an absolute program and pins PATH (mkdir, the copy, the config, the record)" "execs: $(tr '\n' ';' < "$DOCKER_LOG.exec")"
    fi
}

# THE KIT: what run.sh, the sweep, setup.sh and verify.sh run from instead of the agent-writable
# checkout. Installed whole or not at all, recording where it came from.
case29_the_kit_installs_whole_and_records_its_checkout() {
    local d="$work/kit-$RANDOM" co kit got p missing=""
    co="$d/checkout"; kit="$d/home/.local/share/jkb-container-kit/kit"
    mkdir -p "$co/scripts"
    cp -R "$repo_root/.container" "$co/.container"
    for p in lib.sh link-claude-memory.sh auto-mode.sh auto-mode-posture.json; do cp "$repo_root/scripts/$p" "$co/scripts/$p"; done
    dc_install_kit "$co" "$kit" >/dev/null 2>&1 || { fail "the kit installs whole and records its checkout" "install failed"; return; }
    while IFS= read -r p; do [ -e "$kit/$p" ] || missing="$missing $p"; done <<<"$(dc_kit_paths)"
    got="$(dc_kit_checkout "$kit")"
    [ -z "$missing" ] && [ "$got" = "$(cd "$co" && pwd -P)" ] && [ -z "$(find "$kit" -perm -o+w ! -type l)" ] \
        || { fail "the kit installs whole and records its checkout" "missing:$missing checkout=$got"; return; }
    # A re-install REPLACES: a file gone from the checkout is gone from the kit, nothing left beside it.
    : > "$kit/.container/stale-file"
    echo '# changed' >> "$co/.container/run.sh"
    dc_install_kit "$co" "$kit" >/dev/null 2>&1
    [ ! -e "$kit/.container/stale-file" ] && [ "$(tail -1 "$kit/.container/run.sh")" = '# changed' ] \
        && [ -z "$(ls -d "$kit".new.* "$kit".old.* 2>/dev/null)" ] \
        || { fail "the kit installs whole and records its checkout" "a re-install did not replace cleanly: $(ls -a "$kit/.container" | tr '\n' ' ') $(ls -d "$kit".* 2>/dev/null)"; return; }
    # A checkout missing a kit path is refused, and the kit is left as it was.
    rm "$co/scripts/auto-mode.sh"
    if ! dc_install_kit "$co" "$kit" >/dev/null 2>&1 && [ -e "$kit/scripts/auto-mode.sh" ]; then
        ok "the kit installs whole, records its checkout, replaces on re-install, and refuses a checkout missing a path"
    else
        fail "the kit installs whole and records its checkout" "an incomplete checkout was installed, or the old kit was lost"
    fi
}

case30_the_kit_says_which_paths_the_checkout_has_changed() {
    local d="$work/stale-$RANDOM" co kit p
    co="$d/checkout"; kit="$d/kit"; mkdir -p "$co/scripts"
    cp -R "$repo_root/.container" "$co/.container"
    for p in lib.sh link-claude-memory.sh auto-mode.sh auto-mode-posture.json; do cp "$repo_root/scripts/$p" "$co/scripts/$p"; done
    dc_install_kit "$co" "$kit" >/dev/null 2>&1
    local before after
    before="$(dc_kit_stale "$kit" "$co")"
    echo '# agent edit' >> "$co/scripts/auto-mode.sh"
    after="$(dc_kit_stale "$kit" "$co")"
    local files; files="$(dc_kit_changes "$kit" "$co")"
    # ...and a new subdirectory is listed FILE BY FILE, a file that became a directory is seen, and a
    # path missing from the old kit is listed (review round 18).
    mkdir -p "$co/.container/sub"; : >"$co/.container/sub/a"; : >"$co/.container/sub/b"
    rm "$co/.container/run.sh"; mkdir "$co/.container/run.sh"; : >"$co/.container/run.sh/x"
    rm -f "$kit/scripts/lib.sh"
    local more; more="$(dc_kit_changes "$kit" "$co" | sort | tr '\n' ';')"
    # ...and under the caller's own options, `set -euo pipefail`, with a kit path missing on one side.
    # A PLAIN STATEMENT, not the left of `&&`: `set -e` is suspended for anything there, the whole
    # function body included, which is how this row first passed against the broken version.
    local strict; strict="$(set -euo pipefail; dc_kit_changes "$kit" "$co" >/dev/null; echo survived)"
    if [ -z "$before" ] && [ "$after" = scripts/auto-mode.sh ] && [ "$files" = scripts/auto-mode.sh ] \
       && [ "$more" = ".container/run.sh (removed);.container/run.sh/x (new);.container/sub/a (new);.container/sub/b (new);scripts/auto-mode.sh;scripts/lib.sh (new);" ] \
       && [ "$strict" = survived ]; then
        ok "the kit names exactly the paths the checkout has changed since it was installed"
    else
        fail "the kit names exactly the paths the checkout has changed since it was installed" "before=[$before] after=[$after] files=[$files] more=[$more] strict=[$strict]"
    fi
}

# A SYMLINK IN THE CHECKOUT IS REFUSED, never followed: copied with -L, a link the agent planted in an
# untracked corner of .container/ put a HOST file into the kit, which every start mirrored into the
# container (review round 10, reproduced).
case31_a_planted_symlink_is_refused_not_followed() {
    local d="$work/link-$RANDOM" co kit p err rc=0
    co="$d/checkout"; kit="$d/kit"; mkdir -p "$co/scripts" "$d/host"
    cp -R "$repo_root/.container" "$co/.container"
    for p in lib.sh link-claude-memory.sh auto-mode.sh auto-mode-posture.json; do cp "$repo_root/scripts/$p" "$co/scripts/$p"; done
    dc_install_kit "$co" "$kit" >/dev/null 2>&1
    printf 'HOST SECRET\n' > "$d/host/id_ed25519"
    mkdir -p "$co/.container/.jkb"; ln -s "$d/host/id_ed25519" "$co/.container/.jkb/k"
    err="$(dc_install_kit "$co" "$kit" 2>&1 >/dev/null)" || rc=$?
    if [ "$rc" -ne 0 ] && grep -q 'not a plain file' <<<"$err" && [ ! -e "$kit/.container/.jkb/k" ] \
       && ! grep -rqs 'HOST SECRET' "$kit"; then
        ok "a symlink planted in the checkout is refused, named, and nothing it points at reaches the kit"
    else
        fail "a symlink planted in the checkout is refused, named, and nothing it points at reaches the kit" "rc=$rc err=$err"
    fi
}

# THE ARCHIVE IS STAGED WHERE NO AGENT CAN WRITE, never in $TMPDIR: an agent could swap it there in
# the window before root extracted it in the container (review round 11). With TMPDIR read-only the
# mirror still succeeds, and the kit's home is the user's alone.
case32_the_mirror_stages_nothing_in_tmpdir() {
    need_gnu || return 0
    make_stub; host_hooks
    local ro="$work/ro-tmp-$RANDOM" out rc mode
    mkdir -p "$ro"; chmod a-w "$ro"
    out="$(TMPDIR="$ro" dc_mirror_hooks "$src" /home/vscode/.config/git/hooks ctr "$docker_cmd" 2>&1)"; rc=$?
    mode="$(stat -c '%a' "$DC_KIT_HOME" 2>/dev/null || stat -f '%Lp' "$DC_KIT_HOME")"
    chmod u+w "$ro"
    if [ "$rc" -eq 0 ] && [ -z "$(ls -A "$ro")" ] && [ "$mode" = 700 ] && [ -z "$(ls -A "$DC_KIT_HOME" | grep '^stage\.')" ]; then
        ok "the mirror stages its archive under the kit's home (0700), never in TMPDIR, and leaves nothing behind"
    else
        fail "the mirror stages its archive under the kit's home (0700), never in TMPDIR, and leaves nothing behind" "rc=$rc mode=$mode out=$out"
    fi
}

# A KIT IN ROUND 10'S FLAT LAYOUT, left directly in the kit's home, is removed by the next install:
# its run.sh had no PATH filter, and its --install-kit moved the whole home aside (review round 12).
case33_an_older_flat_kit_is_removed() {
    local d="$work/flat-$RANDOM" co home p
    co="$d/checkout"; home="$d/home/.local/share/jkb-container-kit"; mkdir -p "$co/scripts" "$home"
    cp -R "$repo_root/.container" "$co/.container"
    for p in lib.sh link-claude-memory.sh auto-mode.sh auto-mode-posture.json; do cp "$repo_root/scripts/$p" "$co/scripts/$p"; done
    cp -R "$repo_root/.container" "$home/.container"; mkdir -p "$home/scripts"; printf 'checkout=%s\n' "$co" > "$home/$DC_KIT_MARKER"
    dc_install_kit "$co" "$home/kit" >/dev/null 2>&1
    if [ -f "$home/kit/.container/run.sh" ] && [ ! -e "$home/.container" ] && [ ! -e "$home/scripts" ] && [ ! -e "$home/$DC_KIT_MARKER" ]; then
        ok "an older kit left directly in the kit's home is removed, and the new one is in kit/"
    else
        fail "an older kit left directly in the kit's home is removed, and the new one is in kit/" "$(ls -a "$home" | tr '\n' ' ')"
    fi
}

# A LINK THAT APPEARS DURING THE COPY is refused too: the source check ran before the copy, and a
# link made in between landed in the kit (review round 14). A `cp` that plants one after copying
# reproduces that race on every run.
case34_a_link_that_appears_during_the_copy_is_refused() {
    local d="$work/race-$RANDOM" co kit p err rc=0 realcp
    co="$d/checkout"; kit="$d/kit"; mkdir -p "$co/scripts" "$d/bin" "$d/host"
    cp -R "$repo_root/.container" "$co/.container"
    for p in lib.sh link-claude-memory.sh auto-mode.sh auto-mode-posture.json; do cp "$repo_root/scripts/$p" "$co/scripts/$p"; done
    printf 'HOST SECRET\n' > "$d/host/key"
    realcp="$(command -v cp)"
    printf '#!/bin/sh\n"%s" "$@" || exit\neval "last=\\${$#}"\n[ -d "$last" ] && ln -s "%s" "$last/zz-raced" 2>/dev/null\nexit 0\n' "$realcp" "$d/host/key" > "$d/bin/cp"
    chmod +x "$d/bin/cp"
    err="$(PATH="$d/bin:$PATH" dc_install_kit "$co" "$kit" 2>&1 >/dev/null)" || rc=$?
    if [ "$rc" -ne 0 ] && grep -q 'appeared in the checkout during the copy' <<<"$err" && [ ! -e "$kit" ]; then
        ok "a link that appears during the copy is refused, and no kit is installed"
    else
        fail "a link that appears during the copy is refused, and no kit is installed" "rc=$rc err=$err kit=$(ls -a "$kit" 2>&1 | tr '\n' ' ')"
    fi
}

# A HARD LINK is refused as a symlink is: it passes a type test and copies the linked file's bytes
# (review round 15).
case35_a_hard_link_in_the_checkout_is_refused() {
    local d="$work/hl-$RANDOM" co kit p err rc=0
    co="$d/checkout"; kit="$d/kit"; mkdir -p "$co/scripts" "$d/host"
    cp -R "$repo_root/.container" "$co/.container"
    for p in lib.sh link-claude-memory.sh auto-mode.sh auto-mode-posture.json; do cp "$repo_root/scripts/$p" "$co/scripts/$p"; done
    printf 'HOST SECRET\n' > "$d/host/key"
    ln "$d/host/key" "$co/.container/k" 2>/dev/null || { skip "case35: cannot make a hard link here"; return 0; }
    err="$(dc_install_kit "$co" "$kit" 2>&1 >/dev/null)" || rc=$?
    if [ "$rc" -ne 0 ] && grep -q 'second hard link' <<<"$err" && [ ! -e "$kit" ]; then
        ok "a hard link in the checkout is refused, and nothing it points at reaches the kit"
    else
        fail "a hard link in the checkout is refused, and nothing it points at reaches the kit" "rc=$rc err=$err"
    fi
}

# A HARD LINK MADE DURING THE COPY: cp writes a fresh one-link file, so the copy check cannot see it,
# and only checking the source again after the copy can (review round 23). The stub cp plants the hard
# link in the SOURCE once it has copied, as a toggling agent would.
case35b_a_hard_link_made_during_the_copy_is_refused() {
    local d="$work/hlr-$RANDOM" co kit p err rc=0 realcp
    co="$d/checkout"; kit="$d/kit"; mkdir -p "$co/scripts" "$d/host" "$d/bin"
    cp -R "$repo_root/.container" "$co/.container"
    for p in lib.sh link-claude-memory.sh auto-mode.sh auto-mode-posture.json; do cp "$repo_root/scripts/$p" "$co/scripts/$p"; done
    printf 'HOST SECRET\n' > "$d/host/key"
    ln "$d/host/key" "$d/probe" 2>/dev/null || { skip "case35b: cannot make a hard link here"; return 0; }
    realcp="$(type -P cp)"
    printf '#!/bin/sh\n"%s" "$@" || exit\nln "%s" "%s/.container/k-raced" 2>/dev/null\nexit 0\n' "$realcp" "$d/host/key" "$co" > "$d/bin/cp"
    chmod +x "$d/bin/cp"
    err="$(PATH="$d/bin:$PATH" dc_install_kit "$co" "$kit" 2>&1 >/dev/null)" || rc=$?
    if [ "$rc" -ne 0 ] && grep -q 'changed during the copy' <<<"$err" && [ ! -e "$kit" ]; then
        ok "a hard link that appears in the checkout during the copy is refused, and no kit is installed"
    else
        fail "a hard link that appears in the checkout during the copy is refused, and no kit is installed" "rc=$rc err=$err"
    fi
}

# ONE derivation of the checkout a kit script serves, for setup.sh, verify.sh and
# install-extensions.sh (review round 18): JKB_REPO_ROOT, else the checkout you stand in when running
# from the mirror, else the script's own checkout.
case36_the_checkout_a_kit_script_serves() {
    local d="$work/rr-$RANDOM" a b c
    mkdir -p "$d/mirror" "$d/co"; git -C "$d/co" init -q 2>/dev/null; mkdir -p "$d/co/sub"
    a="$(JKB_REPO_ROOT=/x/y dc_repo_root "$d/mirror")"
    b="$(cd "$d/co/sub" && DC_CTR_KIT="$(cd "$d/mirror" && pwd -P)" dc_repo_root "$d/mirror")"
    c="$(dc_repo_root "$d/co")"
    # ...an exported GIT_WORK_TREE does not redirect the mirror arm, and outside any repository it
    # falls back to the directory you stand in (review round 19).
    local e f; mkdir -p "$d/plain" "$d/other"; git -C "$d/other" init -q 2>/dev/null
    e="$(cd "$d/co/sub" && GIT_WORK_TREE="$d/other" GIT_DIR="$d/other/.git" DC_CTR_KIT="$(cd "$d/mirror" && pwd -P)" dc_repo_root "$d/mirror")"
    f="$(cd "$d/plain" && DC_CTR_KIT="$(cd "$d/mirror" && pwd -P)" dc_repo_root "$d/mirror")"
    if [ "$a" = /x/y ] && [ "$b" = "$(cd "$d/co" && pwd -P)" ] && [ "$c" = "$d/co" ] \
       && [ "$e" = "$(cd "$d/co" && pwd -P)" ] && [ "$f" = "$(cd "$d/plain" && pwd -P)" ]; then
        ok "dc_repo_root: JKB_REPO_ROOT first, the checkout you stand in from the mirror, else the script's own"
    else
        fail "dc_repo_root: JKB_REPO_ROOT first, the checkout you stand in from the mirror, else the script's own" "a=$a b=$b c=$c e=$e f=$f"
    fi
}

# THE SELF-TEST IS NOT CHANGED BY "BEHAVE AS INSTALLED". Round 33 found its scratch-home rows failing when
# the self-test ran as installed; since round 34 the installed copy refuses --self-test outright (verify
# no longer runs it, unsandboxed, over copies agents can swap), and DT_SELFTEST_AS_INSTALLED is dropped
# for the self-test's own rows. This holds that the self-test passes with it set.
case37_the_installed_hooks_self_test_passes() {
    local out rc=0
    # The ACCOUNT's home, not this harness's scratch one under /tmp: the self-test makes its scratch homes
    # under $HOME/.cache, and inside a temp root every write is allowed, so its deny rows would mean nothing.
    out="$(HOME="$(getent passwd "$(id -u)" | cut -d: -f6)" DT_SELFTEST_AS_INSTALLED=1 bash "$repo_root/.container/deny-transcripts.sh" --self-test 2>&1)" || rc=$?
    if [ "$rc" -eq 0 ] && [[ "$out" == *"self-test passed"* ]]; then
        ok "the hook's self-test passes with DT_SELFTEST_AS_INSTALLED set"
    else
        fail "the hook's self-test passes with DT_SELFTEST_AS_INSTALLED set" "rc=$rc: $(grep -c FAIL <<<"$out") FAIL lines: $(grep -A1 FAIL <<<"$out" | head -6 | tr "\n" " ")"
    fi
}

# THE SELF-TEST DOES NOT DEPEND ON THE MACHINE'S MANAGED SETTINGS. Two rows read /etc/claude-code, and
# once the image pinned the sandbox there they flipped, turning the gate red on every rebuilt image
# (review round 37). Run with the REPO's managed settings as the managed layer -- what a rebuilt image
# carries -- the self-test must still pass.
case38_the_self_test_passes_under_the_pinned_managed_settings() {
    local d="$work/pinmgd-$RANDOM" out rc=0
    mkdir -p "$d"; cp "$repo_root/.container/managed-settings.json" "$d/"
    out="$(HOME="$(getent passwd "$(id -u)" | cut -d: -f6)" DT_SELFTEST_MANAGED_DIR="$d" bash "$repo_root/.container/deny-transcripts.sh" --self-test 2>&1)" || rc=$?
    if [ "$rc" -eq 0 ] && [[ "$out" == *"self-test passed"* ]]; then
        ok "the hook's self-test passes with the image's pinned managed settings in force"
    else
        fail "the hook's self-test passes with the image's pinned managed settings in force" "rc=$rc: $(grep -A1 FAIL <<<"$out" | head -4 | tr '\n' ' ')"
    fi
}

# THE HOOK DECIDES WHEN ITS STDIN IS A SOCKET. Claude Code hands hook input over a socket in the
# container, and the hook read it as `$(</dev/stdin)`: on Linux opening /dev/stdin on a socket fails
# with ENXIO, so the judge exited 3 and EVERY tool call was refused. Every other row feeds a pipe,
# which opens fine, so none saw it. Here stdin is one end of a socketpair; both a deny (a transcript
# Read) and an allow (Bash) must come back as decisions, not the could-not-decide refusal.
# ONLY LINUX CAN FAIL THIS: macOS opens /dev/stdin on a socket without complaint. The Mac-side guard
# is check-config.sh refusing any hook that names /dev/stdin, /dev/fd/0 or /proc/self/fd/0.
case39_the_hook_decides_when_stdin_is_a_socket() {
    # The hook's own pinned PATH, as its self-test probes it: without GNU realpath -m, jq and timeout
    # there, every call is the refusal, and this row would fail -- or pass -- for the wrong reason.
    if ! PATH=/usr/bin:/bin realpath -m / >/dev/null 2>&1 || ! PATH=/usr/bin:/bin type -P jq >/dev/null 2>&1 \
       || [ ! -x /usr/bin/timeout ]; then
        skip "${FUNCNAME[0]}: no GNU realpath -m, jq or timeout in /usr/bin:/bin here, so the hook cannot run (the container and Linux CI have them)"
        return 0
    fi
    command -v python3 >/dev/null 2>&1 || { skip "${FUNCNAME[0]}: no python3 to make a socket with"; return 0; }
    local mgd="$work/sockmgd-$RANDOM" out
    mkdir -p "$mgd"
    # rc, stdout and stderr of one run, the payload written into one end of the pair and that end
    # closed before the hook starts, so the hook sees the whole input and then EOF.
    sock_run() {
        env -u CLAUDE_PROJECT_DIR -u CLAUDE_CONFIG_DIR HOME=/h DT_SELFTEST_MANAGED_DIR="$mgd" python3 - "$repo_root/.container/deny-transcripts.sh" "$1" <<'PY'
import socket, subprocess, sys
a, b = socket.socketpair()
a.sendall(sys.argv[2].encode()); a.close()
p = subprocess.run([sys.argv[1]], stdin=b, capture_output=True)
b.close()
sys.stdout.write("rc=%d out=%s err=%s" % (p.returncode, p.stdout.decode().strip(), p.stderr.decode().strip()))
PY
    }
    out="$(sock_run '{"tool_name":"Read","cwd":"/h/repos/jkb","tool_input":{"file_path":"/h/.claude/projects/-s/e.jsonl"}}')"
    case "$out" in
        'rc=0 out='*'"permissionDecision":"deny"'*' err=') ok "with stdin a socket, a transcript Read is still decided: denied" ;;
        *) fail "with stdin a socket, a transcript Read is still decided: denied" "$out" ;;
    esac
    out="$(sock_run '{"tool_name":"Bash","cwd":"/h","tool_input":{"command":"ls"}}')"
    if [ "$out" = 'rc=0 out= err=' ]; then ok "with stdin a socket, a Bash call is still decided: allowed"
    else fail "with stdin a socket, a Bash call is still decided: allowed" "$out"; fi
}

# THE BOUNDARY ROWS' SCRATCH HOME IS KEPT OUT OF THE TEMP ROOTS, AND SAYS SO WHEN IT CANNOT BE. The land
# gate's jail sets HOME=/tmp/home, and with ~/.cache as the only base 22 boundary rows answered allow
# there: inside a temp root every write is allowed. (a) The jail's shape -- HOME and TMPDIR under /tmp,
# XDG_CACHE_HOME outside it (here under the account home's .cache, as cases 37 and 38 use the account
# home) -- must pass. (b) The same HOME with XDG_CACHE_HOME unset must fail, naming the cause.
case40_the_boundary_rows_scratch_home_is_outside_the_temp_roots() {
    local acct xdg out rc=0
    # Without GNU realpath -m and jq in the hook's pinned PATH the self-test skips its hook-mode rows,
    # these among them, so neither half would mean anything.
    if ! PATH=/usr/bin:/bin realpath -m / >/dev/null 2>&1 || ! PATH=/usr/bin:/bin type -P jq >/dev/null 2>&1; then
        skip "${FUNCNAME[0]}: no GNU realpath -m or jq in /usr/bin:/bin here (the container and Linux CI have them)"
        return 0
    fi
    acct="$(getent passwd "$(id -u)" | cut -d: -f6)"
    mkdir -p "$acct/.cache" "$work/home"
    xdg="$(mktemp -d "$acct/.cache/jkb-case40.XXXXXX")" || { fail "${FUNCNAME[0]}" "could not make a cache dir under $acct/.cache"; return 0; }
    case "$(realpath -m -- "$xdg" 2>/dev/null)" in /tmp|/tmp/*)
        rm -rf -- "$xdg"; skip "${FUNCNAME[0]}: the account home's .cache is under /tmp here, so no base outside /tmp exists"; return 0 ;; esac
    out="$(HOME="$work/home" TMPDIR="$work" XDG_CACHE_HOME="$xdg" bash "$repo_root/.container/deny-transcripts.sh" --self-test 2>&1)" || rc=$?
    if [ "$rc" -eq 0 ] && [[ "$out" == *"self-test passed"* ]]; then
        ok "with HOME under a temp root, the self-test passes on an XDG_CACHE_HOME outside /tmp"
    else
        fail "with HOME under a temp root, the self-test passes on an XDG_CACHE_HOME outside /tmp" "rc=$rc: $(grep -c FAIL <<<"$out") FAIL lines: $(grep -A1 FAIL <<<"$out" | head -4 | tr '\n' ' ')"
    fi
    rm -rf -- "$xdg"
    rc=0
    out="$(env -u XDG_CACHE_HOME HOME="$work/home" TMPDIR="$work" bash "$repo_root/.container/deny-transcripts.sh" --self-test 2>&1)" || rc=$?
    if [ "$rc" -eq 1 ] && [[ "$(grep -m1 FAIL <<<"$out")" == *"need a scratch home outside /tmp"* ]]; then
        ok "with HOME under a temp root and no XDG_CACHE_HOME, the self-test fails first by name"
    else
        fail "with HOME under a temp root and no XDG_CACHE_HOME, the self-test fails first by name" "rc=$rc: $(grep -m1 FAIL <<<"$out")"
    fi
    rm -rf -- "$work/home/.cache"/jkb-boundary.*
}

run_cases case1_the_container_path_is_what_git_in_there_resolves \
          case2_a_mirror_arrives_runnable_marked_and_root_side \
          case3_a_re_mirror_replaces_rather_than_merges \
          case4_a_directory_it_did_not_make_is_left_alone \
          case5_the_host_step_reads_the_global_value \
          case6_setup_sh_in_remote_mode_rebuilds_the_binary_and_stops case6b_setup_sh_in_remote_mode_falls_back_online_when_offline_fails \
          case6c_setup_sh_in_the_container_asks_the_build_pool_guard \
          case7_a_trailing_slash_mirrors_and_re_mirrors \
          case8_a_hooks_path_inside_a_bind_is_left_to_the_bind \
          case9_a_forged_marker_is_refused \
          case10_a_partial_archive_is_never_installed \
          case11_a_symlinked_parent_is_refused \
          case12_a_hooks_path_set_through_an_include_is_found \
          case13_an_empty_value_is_not_unset \
          case14_a_symlinked_target_is_refused \
          case15_the_host_value_is_recorded_on_every_start \
          case16_the_record_reader \
          case17_the_hooks_config_keeps_everything_else \
          case18_the_writer_and_reader_agree \
          case19_setup_sh_in_remote_mode_is_quiet_when_the_binary_did_not_change \
          case20_the_reader_ignores_the_repository_it_is_called_from \
          case21_a_user_write_to_the_config_does_not_freeze_the_hooks_path \
          case22_a_relative_value_is_applied_as_it_is \
          case23_setup_sh_in_remote_mode_honours_link_memory \
          case24_an_unreadable_host_config_keeps_the_container_key \
          case25_a_failed_config_write_is_recorded_as_failed \
          case26_a_hooks_path_inside_a_volume_is_not_mirrored \
          case27_setup_sh_in_remote_mode_says_when_the_installed_hook_is_stale \
          case28_every_exec_names_its_program_and_pins_path \
          case29_the_kit_installs_whole_and_records_its_checkout \
          case30_the_kit_says_which_paths_the_checkout_has_changed \
          case31_a_planted_symlink_is_refused_not_followed \
          case32_the_mirror_stages_nothing_in_tmpdir \
          case33_an_older_flat_kit_is_removed \
          case34_a_link_that_appears_during_the_copy_is_refused \
          case35_a_hard_link_in_the_checkout_is_refused \
          case35b_a_hard_link_made_during_the_copy_is_refused case36_the_checkout_a_kit_script_serves case37_the_installed_hooks_self_test_passes case38_the_self_test_passes_under_the_pinned_managed_settings case39_the_hook_decides_when_stdin_is_a_socket \
          case40_the_boundary_rows_scratch_home_is_outside_the_temp_roots
finish
