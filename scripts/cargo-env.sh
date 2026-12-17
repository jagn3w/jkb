# Sourced, never run, by every cargo wrapper under scripts/ (build, test, clippy, fix, check,
# test-count), with the wrapper's own arguments:
#
#   source "$(dirname "$0")/cargo-env.sh" "$@"
#
# It does two things, so no wrapper has to remember either:
#
# 1. THE TOOLCHAIN. rustup writes `~/.cargo/env` into the interactive shell rc files only, so in a
#    non-interactive shell (an agent's, a hook's, `sh -c`) cargo is not on PATH until it is sourced.
#    Sourced only when present: CI images install rust system-wide.
#
# 2. THE BUILD-DIRECTORY POOL, in the dev container only. Every build there shares one of a few
#    target directories: `$HOME/.cargo/target` (the container's default) or
#    `$HOME/.cargo/target-pool-<n>`, 1 <= n <= `${JKB_TARGET_POOL_SIZE:-3}`. A private target
#    directory per agent filled roughly 500 GB overnight and crashed the container, which then had
#    to be rebuilt; the rule lived in a prompt ("<a build-pool dir>") that nothing checked. cargo
#    already locks a build directory ("Blocking waiting for file lock"), so builders beyond the
#    pool's size queue on cargo's own lock: that is the pool's cap, by construction.
#
#    The target directory checked is the one cargo would use, in cargo's order: `--target-dir <d>`
#    or `--target-dir=<d>` among the arguments (before a bare `--`), else a `--config
#    build.target-dir=<d>` there, else `CARGO_TARGET_DIR`, else `CARGO_BUILD_TARGET_DIR`, else
#    cargo's default `<checkout>/target` — which is refused too: it is private to each worktree,
#    and on the repository mount. A `build.target-dir` in a cargo config FILE (or a `--config
#    <file>`) is not read; this repository's `.cargo/config.toml` sets none. Paths are compared
#    physically, so a link into a pool directory passes and a link out of one does not.
#
#    And free space, on the filesystem that directory is on: below `${JKB_MIN_FREE_GB:-20}` GB the
#    build is refused, and below `${JKB_WARN_FREE_GB:-150}` GB it warns. The refusal floor is low
#    on purpose: it is there to prevent the crash, not to fail one build early.
#
#    FAILS CLOSED in the container (a guard that cannot decide refuses, saying why), because the
#    mistake costs a crashed container. A NO-OP outside it: a laptop's or CI's disk is not this
#    rule's subject. The container is recognised by `/.dockerenv`, the same test as jkb's
#    `session::in_container`; `JKB_CONTAINER_MARKER` names another file in its place, for tests.
#    `JKB_ALLOW_PRIVATE_TARGET=1` skips the pool check (never the free-space floor): it guards a
#    mistake, not an adversary.

if [ -f "$HOME/.cargo/env" ]; then
    # shellcheck disable=SC1091
    . "$HOME/.cargo/env"
fi

# _jkb_physical <path> — <path> resolved physically. A path that does not exist yet (cargo creates
# its target directory) is resolved through its nearest existing ancestor.
_jkb_physical() {
    local p="$1" rest=""
    case "$p" in /*) ;; *) p="$PWD/$p" ;; esac
    while [ ! -d "$p" ]; do
        rest="/${p##*/}$rest"
        p="${p%/*}"
        [ -n "$p" ] || p=/
    done
    p="$(cd "$p" 2>/dev/null && pwd -P)" || return 1
    [ "$p" = / ] && p=""
    printf '%s%s\n' "$p" "$rest"
}

# _jkb_existing <path> — <path>, or its nearest existing ancestor: what `df` can be asked about.
_jkb_existing() {
    local p="$1"
    while [ ! -e "$p" ]; do p="${p%/*}"; [ -n "$p" ] || p=/; done
    printf '%s\n' "$p"
}

# jkb_target_guard [cargo args…] — refuse (return 2, saying why on stderr) a build the rule above
# refuses; return 0 otherwise.
jkb_target_guard() {
    local marker="${JKB_CONTAINER_MARKER:-/.dockerenv}"
    [ -e "$marker" ] || return 0
    local dir="" config="" a next=""
    for a in "$@"; do
        case "$next" in
            dir) dir="$a"; next=""; continue ;;
            config) a="--config=$a"; next="" ;;
        esac
        case "$a" in
            --) break ;;
            --target-dir) next=dir ;;
            --target-dir=*) dir="${a#--target-dir=}" ;;
            --config) next=config ;;
            --config=build.target-dir=*)
                # A TOML value: the quotes are the value's syntax, not part of the path.
                config="${a#--config=build.target-dir=}"
                config="${config#[\"\']}"; config="${config%[\"\']}" ;;
        esac
    done
    if [ -n "$next" ]; then
        echo "refusing to build: --$([ "$next" = dir ] && echo target-dir || echo config) is given no value" >&2
        return 2
    fi
    if [ -z "$dir" ]; then dir="${config:-${CARGO_TARGET_DIR:-${CARGO_BUILD_TARGET_DIR:-}}}"; fi
    if [ -z "$dir" ]; then
        local top
        top="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." 2>/dev/null && pwd -P)" || {
            echo "refusing to build: cannot resolve this checkout to find cargo's default target directory" >&2
            return 2
        }
        dir="$top/target"
    fi
    local real
    real="$(_jkb_physical "$dir")" || {
        echo "refusing to build: cannot resolve the target directory $dir" >&2
        return 2
    }
    if [ -z "$HOME" ]; then
        echo "refusing to build: HOME is not set, so the build-directory pool cannot be found" >&2
        return 2
    fi
    if [ "${JKB_ALLOW_PRIVATE_TARGET:-}" != 1 ]; then
        local size="${JKB_TARGET_POOL_SIZE:-3}" n ok="" pool
        case "$size" in '' | *[!0-9]*)
            echo "refusing to build: JKB_TARGET_POOL_SIZE is '$size', not a number" >&2
            return 2 ;;
        esac
        pool="$(_jkb_physical "$HOME/.cargo/target")" && [ "$real" = "$pool" ] && ok=1
        n=1
        while [ -z "$ok" ] && [ "$n" -le "$size" ]; do
            pool="$(_jkb_physical "$HOME/.cargo/target-pool-$n")" && [ "$real" = "$pool" ] && ok=1
            n=$((n + 1))
        done
        if [ -z "$ok" ]; then
            echo "refusing to build into $dir: in the dev container every build shares one of the pool dirs ($HOME/.cargo/target, $HOME/.cargo/target-pool-1..$size); a private target dir per agent filled ~500 GB and crashed the container. Set CARGO_TARGET_DIR to one of them." >&2
            return 2
        fi
    fi
    local at kb free_gb min="${JKB_MIN_FREE_GB:-20}" warn="${JKB_WARN_FREE_GB:-150}"
    at="$(_jkb_existing "$real")"
    kb="$(df -Pk "$at" 2>/dev/null | awk 'NR == 2 { print $4 }')"
    case "$kb" in '' | *[!0-9]*)
        echo "refusing to build: could not read the free space under $at (df -Pk said '${kb}')" >&2
        return 2 ;;
    esac
    free_gb=$((kb / 1024 / 1024))
    if [ "$free_gb" -lt "$min" ]; then
        echo "refusing to build: only ${free_gb} GB free under $at, below the ${min} GB floor that keeps the container from filling its disk. See what the build dirs hold: du -sh ~/.cargo/target*" >&2
        return 2
    fi
    if [ "$free_gb" -lt "$warn" ]; then
        echo "warning: only ${free_gb} GB free under $at (below ${warn} GB): start no more builders until space is freed (du -sh ~/.cargo/target*)" >&2
    fi
    return 0
}

jkb_target_guard "$@" || exit 2
