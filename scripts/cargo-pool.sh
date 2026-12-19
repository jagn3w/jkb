# The dev container's build-directory pool: definitions only, nothing runs when this is sourced.
#
# Sourced by `cargo-env.sh` (every cargo wrapper, which then calls `jkb_target_guard "$@" || exit 2`)
# and by `merge-queue.sh` (which calls the guard itself, before it moves anything, and reports a
# refusal as a stall rather than exiting). The rules the functions below enforce are written once, in
# `cargo-env.sh`'s header; this file says how.
#
# Bash 3.2-clean (the Mac sources cargo-env.sh too, where every function below is a no-op), and safe
# under a caller's `set -euo pipefail`: every command that may fail is guarded.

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

# _jkb_in_container — whether this is the dev container (`/.dockerenv`, or JKB_CONTAINER_MARKER's
# file in tests).
_jkb_in_container() {
    [ -e "${JKB_CONTAINER_MARKER:-/.dockerenv}" ]
}

# _jkb_host_disk — the directory whose filesystem is the HOST's disk: the repos mount,
# `${JKB_HOST_DISK_PATH:-$HOME/repos}`. A FIXED path, never this checkout's: a worktree under
# `~/.cache/jkb-wt` lives on the container's overlay, so measuring the checkout measured Docker's VM
# disk twice and called one of the answers the host's. Returns 1 when it is not a directory.
_jkb_host_disk() {
    local d="${JKB_HOST_DISK_PATH:-$HOME/repos}"
    [ -d "$d" ] || return 1
    printf '%s\n' "$d"
}

# _jkb_checkout — this checkout's root, physical: on the repository mount, so its filesystem is the
# host's disk. `BASH_SOURCE[0]` inside a function names the file that defined it, this one.
_jkb_checkout() {
    (cd "$(dirname "${BASH_SOURCE[0]}")/.." 2>/dev/null && pwd -P)
}

# _jkb_pools — every pool directory, physical, one per line: `$HOME/.cargo/target` and
# `$HOME/.cargo/target-pool-1..JKB_TARGET_POOL_SIZE`. The size must already be validated.
_jkb_pools() {
    local n=1 p
    p="$(_jkb_physical "$HOME/.cargo/target")" && printf '%s\n' "$p"
    while [ "$n" -le "${JKB_TARGET_POOL_SIZE:-3}" ]; do
        p="$(_jkb_physical "$HOME/.cargo/target-pool-$n")" && printf '%s\n' "$p"
        n=$((n + 1))
    done
    return 0
}

# _jkb_target_dir [cargo args…] — the target directory cargo would use, in cargo's order; returns 2,
# saying why, when the arguments name one without a value.
_jkb_target_dir() {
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
        top="$(_jkb_checkout)" || {
            echo "refusing to build: cannot resolve this checkout to find cargo's default target directory" >&2
            return 2
        }
        dir="$top/target"
    fi
    printf '%s\n' "$dir"
}

# _jkb_free_gb <path> — whole GB free on the filesystem <path> (or its nearest existing ancestor) is
# on; returns 1, printing what df said, when that cannot be read.
_jkb_free_gb() {
    local at kb
    at="$(_jkb_existing "$1")"
    kb="$(df -Pk "$at" 2>/dev/null | awk 'NR == 2 { print $4 }')" || true
    case "$kb" in '' | *[!0-9]*)
        printf '%s\n' "$kb"
        return 1 ;;
    esac
    printf '%s\n' "$((kb / 1024 / 1024))"
}

# _jkb_is_count <s> — whether <s> is a non-empty run of digits.
_jkb_is_count() {
    case "$1" in '' | *[!0-9]*) return 1 ;; esac
    return 0
}

# _jkb_pool_state_dir — where each pool's lock and size cache live: OUTSIDE every pool, so a clean
# never deletes the lock it is holding.
_jkb_pool_state_dir() {
    printf '%s\n' "${XDG_CACHE_HOME:-$HOME/.cache}/jkb-pools"
}

# _jkb_pool_size <pool> [fresh] — the KB <pool> holds: `du -sk`, its total read whatever its exit
# status (a cargo deleting files under it makes du exit 1 with a correct total). Cached for 600 s in
# the state dir, so a burst of wrapper calls runs du once; `fresh` measures anyway and refreshes the
# cache. Returns 1, printing nothing, when there is no number.
_jkb_pool_size() {
    local pool="$1" fresh="${2:-}" state cache now at="" kb="" tmp
    # Not made yet (cargo creates it): it holds nothing, which is a measurement, not a failure.
    if [ ! -e "$pool" ]; then
        printf '0\n'
        return 0
    fi
    state="$(_jkb_pool_state_dir)"
    cache="$state/${pool##*/}.size"
    now="$(date +%s)"
    if [ -z "$fresh" ] && [ -f "$cache" ]; then
        read -r at kb <"$cache" 2>/dev/null || true
        if _jkb_is_count "$at" && _jkb_is_count "$kb" \
            && [ "$at" -le "$now" ] && [ $((now - at)) -lt 600 ]; then
            printf '%s\n' "$kb"
            return 0
        fi
    fi
    kb="$(du -sk "$pool" 2>/dev/null | awk 'END { print $1 }')" || true
    case "$kb" in '' | *[!0-9]*) return 1 ;; esac
    if mkdir -p "$state" 2>/dev/null; then
        tmp="$cache.$$"
        printf '%s %s\n' "$now" "$kb" >"$tmp" 2>/dev/null && mv -f "$tmp" "$cache" 2>/dev/null || rm -f "$tmp"
    fi
    printf '%s\n' "$kb"
}

# _jkb_pool_clean <pool> — remove <pool>'s CONTENTS, never the directory (`~/.cargo/target` is a
# volume's mount point). Refused (2) unless <pool> is non-empty, one of the computed pool dirs, and
# under `$HOME/.cargo/`: an `rm -rf` is never handed a path this file did not derive. The caller holds
# the pool's lock exclusively.
_jkb_pool_clean() {
    local pool="$1" cargo_home p ok=""
    cargo_home="$(_jkb_physical "$HOME/.cargo" 2>/dev/null)" || cargo_home=""
    if [ -n "$pool" ] && [ -n "$cargo_home" ]; then
        case "$pool" in
            "$cargo_home"/*)
                while IFS= read -r p; do
                    [ "$p" = "$pool" ] && ok=1
                done <<EOF
$(_jkb_pools)
EOF
                ;;
        esac
    fi
    if [ -z "$ok" ]; then
        echo "cargo-env: refusing to clean '$pool': it is not one of the build pool directories under \$HOME/.cargo/" >&2
        return 2
    fi
    find "$pool" -mindepth 1 -maxdepth 1 -exec rm -rf {} + 2>/dev/null || true
    rm -f "$(_jkb_pool_state_dir)/${pool##*/}.size"
    return 0
}

# _jkb_cargo_idle <pool> — whether no cargo holds one of cargo's own locks in <pool>
# (`<profile>/.cargo-lock`, `.cargo-build-lock`, `.cargo-artifact-lock`): asked by taking each
# exclusively without waiting. flock is the kernel's, so this sees a cargo in another PID namespace
# too — rust-analyzer's flycheck, or any cargo not started through a wrapper, which never takes the
# pool's own lock. Only while it runs: one that starts after this check is not protected.
_jkb_cargo_idle() {
    local f
    for f in "$1"/.cargo*lock "$1"/*/.cargo*lock; do
        [ -f "$f" ] || continue
        flock -n -x "$f" true 2>/dev/null || return 1
    done
    return 0
}

# _jkb_pool_budget <pool> — hold <pool>'s lock shared on fd 8 for the rest of this shell (and every
# process it starts), cleaning the pool first when it is over JKB_POOL_BUDGET_GB and nobody else holds
# the lock. Returns 2, saying why, when the lock cannot be taken.
_jkb_pool_budget() {
    local pool="$1" budget="${JKB_POOL_BUDGET_GB:-40}" state lock kb gb
    command -v flock >/dev/null 2>&1 || {
        echo "refusing to build: flock not found, so the build pool $pool cannot be locked against being cleaned under a build" >&2
        return 2
    }
    state="$(_jkb_pool_state_dir)"
    lock="$state/${pool##*/}.lock"
    mkdir -p "$state" 2>/dev/null || {
        echo "refusing to build: cannot create $state for the build pool's lock" >&2
        return 2
    }
    # shellcheck disable=SC2093
    exec 8>>"$lock" || {
        echo "refusing to build: cannot open the build pool's lock $lock" >&2
        return 2
    }
    if [ "$budget" -gt 0 ]; then
        if ! kb="$(_jkb_pool_size "$pool")"; then
            echo "warning: could not measure the build pool $pool; its budget is not enforced this build" >&2
        elif [ "$kb" -gt $((budget * 1024 * 1024)) ]; then
            gb=$((kb / 1024 / 1024))
            if flock -n -x 8; then
                echo "cargo-env: build pool $pool holds $gb GB, over its $budget GB budget (JKB_POOL_BUDGET_GB), and no other build is using it: cleaning it now, so this build starts cold." >&2
                if ! _jkb_cargo_idle "$pool"; then
                    echo "warning: build pool $pool holds $gb GB, over its $budget GB budget, but a cargo outside the wrappers (rust-analyzer's check, a bare cargo) holds its lock: building without cleaning; the first build to find it idle cleans it." >&2
                elif _jkb_pool_clean "$pool"; then
                    echo "cargo-env: cleaned $pool ($gb GB freed)." >&2
                else
                    echo "warning: build pool $pool holds $gb GB, over its $budget GB budget, and was not cleaned (above): building without cleaning." >&2
                fi
            else
                echo "warning: build pool $pool holds $gb GB, over its $budget GB budget, but another build is using it (lock $lock): building without cleaning; the first build to find it idle cleans it." >&2
            fi
        fi
    fi
    flock -s 8 || {
        echo "refusing to build: could not take the build pool's lock $lock" >&2
        return 2
    }
    return 0
}

# jkb_target_guard [cargo args…] — refuse (return 2, saying why on stderr) a build the rules in
# cargo-env.sh's header refuse; return 0 otherwise. In the container, a build into a pool also leaves
# this shell holding the pool's lock shared on fd 8.
jkb_target_guard() {
    _jkb_in_container || return 0
    local dir real budget="${JKB_POOL_BUDGET_GB:-40}" size="${JKB_TARGET_POOL_SIZE:-3}" pool="" p
    case "$budget" in '' | *[!0-9]*)
        echo "refusing to build: JKB_POOL_BUDGET_GB is '$budget', not a whole number of GB (0 turns the budget off)" >&2
        return 2 ;;
    esac
    case "$size" in '' | *[!0-9]*)
        echo "refusing to build: JKB_TARGET_POOL_SIZE is '$size', not a number" >&2
        return 2 ;;
    esac
    dir="$(_jkb_target_dir "$@")" || return 2
    real="$(_jkb_physical "$dir")" || {
        echo "refusing to build: cannot resolve the target directory $dir" >&2
        return 2
    }
    if [ -z "$HOME" ]; then
        echo "refusing to build: HOME is not set, so the build-directory pool cannot be found" >&2
        return 2
    fi
    while IFS= read -r p; do
        [ -n "$p" ] && [ "$real" = "$p" ] && pool="$p"
    done <<EOF
$(_jkb_pools)
EOF
    if [ -z "$pool" ] && [ "${JKB_ALLOW_PRIVATE_TARGET:-}" != 1 ]; then
        echo "refusing to build into $dir: in the dev container every build shares one of the pool dirs ($HOME/.cargo/target, $HOME/.cargo/target-pool-1..$size); a private target dir per agent filled ~500 GB and crashed the container. Set CARGO_TARGET_DIR to one of them." >&2
        return 2
    fi
    # FREE SPACE ON TWO DISKS, acting on the smaller. The target dir is in Docker's VM disk, which is a
    # sparse file on the host's disk and reports more free space than the host has; the checkout is on
    # the repository mount, which reports the host's disk. Asking only the first read "849 GB free"
    # while the Mac filled.
    local top vm host min="${JKB_MIN_FREE_GB:-20}" warn="${JKB_WARN_FREE_GB:-150}" low low_where
    top="$(_jkb_host_disk)" || {
        echo "refusing to build: ${JKB_HOST_DISK_PATH:-$HOME/repos} is not a directory, so the host disk's free space cannot be measured (the repos mount is the host's disk; set JKB_HOST_DISK_PATH to a directory on it)" >&2
        return 2
    }
    vm="$(_jkb_free_gb "$real")" || {
        echo "refusing to build: could not read the free space under $(_jkb_existing "$real") (df -Pk said '$vm')" >&2
        return 2
    }
    host="$(_jkb_free_gb "$top")" || {
        echo "refusing to build: could not read the free space under $top (df -Pk said '$host')" >&2
        return 2
    }
    if [ "$host" -le "$vm" ]; then
        low="$host"; low_where="on the host disk (seen through $top)"
    else
        low="$vm"; low_where="in Docker's VM disk (under $(_jkb_existing "$real"))"
    fi
    if [ "$low" -lt "$min" ]; then
        echo "refusing to build: only ${low} GB free ${low_where}, below the ${min} GB floor. The container's build dirs live in Docker's VM disk, a file on the host disk; when the host disk fills, the VM disk cannot grow and goes read-only, which is how the container was lost on 2026-12-19. Free space first: du -sh ~/.cargo/target*, and \`jkb task reap --agent-worktrees\` on the host." >&2
        return 2
    fi
    if [ "$low" -lt "$warn" ]; then
        echo "warning: only ${low} GB free ${low_where} (below ${warn} GB; ${host} GB on the host disk, ${vm} GB in Docker's VM disk): start no more builders until space is freed (du -sh ~/.cargo/target*)" >&2
    fi
    # THE BUDGET AFTER THE FLOOR: a build the floor refuses takes no lock and cleans nothing.
    if [ -n "$pool" ]; then
        _jkb_pool_budget "$pool" || return 2
    fi
    return 0
}

# jkb_pool_report — one line, in the container only, saying how full this build's pool is and how
# much both disks have free. Measured fresh (and the cache refreshed). Information, never a verdict:
# it always returns 0.
jkb_pool_report() {
    _jkb_in_container || return 0
    local dir real kb gb="?" budget="${JKB_POOL_BUDGET_GB:-40}" top host="?" vm="?"
    dir="$(_jkb_target_dir 2>/dev/null)" || return 0
    real="$(_jkb_physical "$dir" 2>/dev/null)" || real="$dir"
    kb="$(_jkb_pool_size "$real" fresh)" && gb=$((kb / 1024 / 1024))
    top="$(_jkb_host_disk)" && { host="$(_jkb_free_gb "$top")" || host="?"; }
    vm="$(_jkb_free_gb "$real")" || vm="?"
    echo "build pool: $real holds $gb GB of its $budget GB budget; free: $host GB on the host disk, $vm GB in Docker's VM disk"
    return 0
}
