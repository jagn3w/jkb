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

# _jkb_target_dir_arg [cargo args…] — the target directory the ARGUMENTS name (`--target-dir`, or a
# `--config build.target-dir=`), in cargo's order, or nothing when they name none; returns 2, saying
# why, when they name one without a value.
_jkb_target_dir_arg() {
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
    printf '%s\n' "${dir:-$config}"
}

# _jkb_target_dir [cargo args…] — the target directory cargo would use, in cargo's order; returns 2,
# saying why, when the arguments name one without a value.
_jkb_target_dir() {
    local dir
    dir="$(_jkb_target_dir_arg "$@")" || return 2
    if [ -z "$dir" ]; then dir="${CARGO_TARGET_DIR:-${CARGO_BUILD_TARGET_DIR:-}}"; fi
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

# _jkb_pool_clean <pool> — remove <pool>'s CONTENTS (never the directory: `~/.cargo/target` is a
# volume's mount point) and drop its lease. Refused (2) unless <pool> is non-empty, one of the computed pool dirs, and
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
    # The lease goes with the contents: a cleaned pool is cold for every checkout. The build that
    # cleaned it writes its own lease after the clean.
    rm -f "$(_jkb_pool_state_dir)/${pool##*/}.size" "$(_jkb_pool_state_dir)/${pool##*/}.lease"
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

# _jkb_pool_budget <pool> [fresh-reason] — hold <pool>'s lock shared on fd 8 for the rest of this
# shell (and every process it starts), cleaning the pool first when it is over JKB_POOL_BUDGET_GB and
# nobody else holds the lock. With a <fresh-reason>, a pool that holds anything is emptied first
# whatever its size, and the build is refused when that cannot be done (another build is using it).
# Returns 2, saying why, when the lock cannot be taken.
_jkb_pool_budget() {
    local pool="$1" fresh="${2:-}" budget="${JKB_POOL_BUDGET_GB:-40}" state lock kb gb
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
    if [ -n "$fresh" ] && [ -n "$(ls -A "$pool" 2>/dev/null)" ]; then
        if flock -n -x 8 && _jkb_cargo_idle "$pool"; then
            echo "cargo-env: emptying $pool before this build: $fresh." >&2
            _jkb_pool_clean "$pool" || return 2
            _JKB_POOL_CLEANED=1
        else
            echo "refusing to build: $fresh, so $pool must be emptied first, and another build is using it (lock $lock). Let the chooser pick a pool (leave CARGO_TARGET_DIR at $HOME/.cargo/target), or wait for that build to finish." >&2
            return 2
        fi
    fi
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
                    _JKB_POOL_CLEANED=1; _JKB_POOL_FREED_GB="$gb"
                else
                    echo "warning: build pool $pool holds $gb GB, over its $budget GB budget, and was not cleaned (above): building without cleaning." >&2
                fi
            else
                echo "warning: build pool $pool holds $gb GB, over its $budget GB budget, but another build is using it (lock $lock): building without cleaning; the first build to find it idle cleans it." >&2
            fi
        fi
    fi
    # How long the shared lock took (a clean or an exclusive holder ahead of it): agent tracing's
    # `pool_lock_wait_ms`, kept in a variable and never a reason to fail.
    local waited_from
    waited_from="$(_jkb_trace_now_ms 2>/dev/null)" || waited_from=""
    flock -s 8 || {
        echo "refusing to build: could not take the build pool's lock $lock" >&2
        return 2
    }
    if _jkb_is_count "$waited_from"; then
        _JKB_POOL_LOCK_WAIT_MS=$(($(_jkb_trace_now_ms) - waited_from))
    fi
    return 0
}

# --- AFFINITY (cargo-env.sh's header, item 4, says why) ---------------------------------------------

# _jkb_git <args…> — git with the caller's repository selection dropped: an exported GIT_DIR or
# GIT_WORK_TREE outranks `-C`, and would key the lease on another repository.
_jkb_git() {
    env -u GIT_DIR -u GIT_WORK_TREE -u GIT_COMMON_DIR \
        -u GIT_INDEX_FILE -u GIT_OBJECT_DIRECTORY -u GIT_ALTERNATE_OBJECT_DIRECTORIES \
        git "$@"
}

# _jkb_this_checkout — the physical top level of the checkout cargo compiles: the cwd's, since cargo
# reads the cwd's `.cargo/config.toml`, so that checkout's linker path is the one in every
# fingerprint. Returns 1 outside a git work tree.
_jkb_this_checkout() {
    local top
    top="$(_jkb_git -C "$PWD" rev-parse --show-toplevel 2>/dev/null)" && [ -n "$top" ] \
        && top="$(cd "$top" 2>/dev/null && pwd -P)" || return 1
    printf '%s\n' "$top"
}

# _jkb_manifest_arg [cargo args…] — the `--manifest-path` the arguments name (before a bare `--`),
# or nothing; returns 2, saying why, when it is given no value.
_jkb_manifest_arg() {
    local m="" a next=""
    for a in "$@"; do
        if [ -n "$next" ]; then m="$a"; next=""; continue; fi
        case "$a" in
            --) break ;;
            --manifest-path) next=1 ;;
            --manifest-path=*) m="${a#--manifest-path=}" ;;
        esac
    done
    if [ -n "$next" ]; then
        echo "refusing to build: --manifest-path is given no value" >&2
        return 2
    fi
    printf '%s\n' "$m"
}

# _jkb_host_triple — the triple cargo builds for by default: JKB_HOST_TRIPLE when set (tests),
# else read from `uname`. Only the one this file asks about is named exactly; any other prints
# what uname said.
_jkb_host_triple() {
    if [ -n "${JKB_HOST_TRIPLE:-}" ]; then
        printf '%s\n' "$JKB_HOST_TRIPLE"
        return 0
    fi
    case "$(uname -s 2>/dev/null)/$(uname -m 2>/dev/null)" in
        Linux/aarch64 | Linux/arm64) echo aarch64-unknown-linux-gnu ;;
        *) echo "$(uname -m 2>/dev/null)-$(uname -s 2>/dev/null)" ;;
    esac
}

# _jkb_switch_guarded <checkout> [cargo args…] — whether a build of <checkout> carries a per-checkout
# input in every unit's fingerprint, so a pool that changes hands rebuilds in full rather than
# reusing another checkout's output. That input is the linker's per-checkout absolute path, which
# <checkout>'s `.cargo/config.toml` names for aarch64-unknown-linux-gnu ONLY: so every triple built
# (the host's, and each `--target`/CARGO_BUILD_TARGET) must be that one, and the config must still
# name `scripts/link-lld.sh` for it. Anything else (the amd64 image, a cross build, a config that
# lost the line) is unguarded, and cargo's mtime freshness then reuses another checkout's rlibs.
_jkb_switch_guarded() {
    local co="$1" t a next="" want=aarch64-unknown-linux-gnu
    shift
    [ "$(_jkb_host_triple)" = "$want" ] || return 1
    case "${CARGO_BUILD_TARGET:-$want}" in "$want") ;; *) return 1 ;; esac
    for a in "$@"; do
        if [ -n "$next" ]; then t="$a"; next=""
        else
            case "$a" in
                --) break ;;
                --target) next=1; continue ;;
                --target=*) t="${a#--target=}" ;;
                *) continue ;;
            esac
        fi
        [ "$t" = "$want" ] || return 1
    done
    [ -f "$co/.cargo/config.toml" ] || return 1
    awk -v want="[target.$want]" '
        /^[[:space:]]*\[/ { sect = $0; gsub(/[[:space:]]/, "", sect); next }
        sect == want && /^[[:space:]]*linker[[:space:]]*=[[:space:]]*"scripts\/link-lld\.sh"[[:space:]]*$/ { found = 1 }
        END { exit found ? 0 : 1 }' "$co/.cargo/config.toml"
}

# _jkb_this_branch — the cwd's branch, `HEAD` when detached, `-` outside a git work tree. Only a
# label: the lease is keyed on the checkout.
_jkb_this_branch() {
    local b
    b="$(_jkb_git -C "$PWD" rev-parse --abbrev-ref HEAD 2>/dev/null)" || b=""
    printf '%s\n' "${b:--}"
}

# _jkb_lease_fields <lease> — split a lease line into _JKB_L_AT, _JKB_L_CO and _JKB_L_BR.
_jkb_lease_fields() {
    _JKB_L_AT=""; _JKB_L_CO=""; _JKB_L_BR=""
    IFS=$'\t' read -r _JKB_L_AT _JKB_L_CO _JKB_L_BR <<LEASE || true
$1
LEASE
}

# _jkb_pool_lease_read <pool> — <pool>'s lease, `<epoch> <tab> <checkout> <tab> <branch>`, from
# `jkb-pools/<pool>.lease`; returns 1, printing nothing, when there is none or it is malformed.
_jkb_pool_lease_read() {
    local f line=""
    f="$(_jkb_pool_state_dir)/${1##*/}.lease"
    [ -f "$f" ] || return 1
    IFS= read -r line <"$f" 2>/dev/null || [ -n "$line" ] || return 1
    _jkb_lease_fields "$line"
    _jkb_is_count "$_JKB_L_AT" && [ -n "$_JKB_L_CO" ] || return 1
    printf '%s\t%s\t%s\n' "$_JKB_L_AT" "$_JKB_L_CO" "${_JKB_L_BR:--}"
}

# _jkb_pool_lease_write <pool> <checkout> <branch> — record that <checkout> builds in <pool> now:
# atomically (a temporary file, then `mv`), so a reader never sees half a lease. Best effort: a lease
# that cannot be written costs warmth, never correctness, so it warns and returns 0.
_jkb_pool_lease_write() {
    local state f tmp=""
    state="$(_jkb_pool_state_dir)"
    f="$state/${1##*/}.lease"
    # mktemp, not `$f.$$`: in the agents' sandbox every command is PID 2 or 3 of its own namespace.
    if mkdir -p "$state" 2>/dev/null && tmp="$(mktemp "$f.XXXXXX" 2>/dev/null)" \
        && printf '%s\t%s\t%s\n' "$(date +%s)" "$2" "$3" >"$tmp" 2>/dev/null \
        && mv -f "$tmp" "$f" 2>/dev/null; then
        return 0
    fi
    [ -z "$tmp" ] || rm -f "$tmp" 2>/dev/null
    echo "warning: could not write the build pool's lease $f; the pool is not kept warm for this checkout" >&2
    return 0
}

# _jkb_pool_idle <pool> — whether no wrapper's build is using <pool>: its lock taken exclusively
# without waiting, on a descriptor of its own that `flock` closes at once. Never blocks, so it never
# holds up a builder taking fd 8.
_jkb_pool_idle() {
    local state
    state="$(_jkb_pool_state_dir)"
    mkdir -p "$state" 2>/dev/null || return 1
    flock -n -x "$state/${1##*/}.lock" true 2>/dev/null
}

# _jkb_pool_holders <pool> — how many locks are held on <pool>'s lock file (`/proc/locks`, matched by
# inode): about how many builds are running in it. 0 when that cannot be read, which includes a
# process in a PID namespace of its own (the agents' sandbox), where `/proc/locks` lists nothing:
# there the oldest lease alone decides a share.
_jkb_pool_holders() {
    local ino
    ino="$(stat -c %i "$(_jkb_pool_state_dir)/${1##*/}.lock" 2>/dev/null)" || ino=""
    if ! _jkb_is_count "$ino" || [ ! -r /proc/locks ]; then
        echo 0
        return 0
    fi
    awk -v ino="$ino" '{ for (i = 1; i <= NF; i++) if ($i ~ /^[0-9a-f]+:[0-9a-f]+:[0-9]+$/) {
        n = split($i, f, ":"); if (f[n] == ino) c++ } } END { print c + 0 }' /proc/locks 2>/dev/null \
        || echo 0
}

# _jkb_ago <seconds> — a duration in words, for the lines below.
_jkb_ago() {
    if [ "$1" -lt 3600 ]; then
        echo "$(($1 / 60)) min"
    else
        echo "$(($1 / 3600)) h $((($1 % 3600) / 60)) min"
    fi
}

# _jkb_pool_pick <checkout> <now> <ttl> — one pass of the chooser's order (cargo-env.sh, item 4), over
# target-pool-1..JKB_TARGET_POOL_SIZE only. Sets _JKB_POOL_PICK (the pool), _JKB_POOL_WHY (what the
# stderr line says of it) and _JKB_POOL_FOREIGN (set when the pool is not this checkout's own), or
# returns 1 when every pool is busy and none is this checkout's.
_jkb_pool_pick() {
    local me="$1" now="$2" ttl="$3" n=1 p at co age tier
    local warm="" warm_at=-1 best="" best_tier=9 best_at=0 best_co=""
    _JKB_POOL_PICK=""; _JKB_POOL_WHY=""; _JKB_POOL_FOREIGN=""
    while [ "$n" -le "${JKB_TARGET_POOL_SIZE:-3}" ]; do
        p="$(_jkb_physical "$HOME/.cargo/target-pool-$n")" || { n=$((n + 1)); continue; }
        n=$((n + 1))
        at=0; co=""
        if _jkb_lease_fields "$(_jkb_pool_lease_read "$p")" && [ -n "$_JKB_L_CO" ]; then
            at="$_JKB_L_AT"; co="$_JKB_L_CO"
        fi
        # 1. AFFINITY: this checkout's pool, busy or not: a build there is this checkout's own, so
        #    this one queues on cargo's lock and then finds it warm. The newest lease, if two.
        if [ -n "$co" ] && [ "$co" = "$me" ]; then
            if [ "$at" -gt "$warm_at" ]; then warm="$p"; warm_at="$at"; fi
            continue
        fi
        # 2. A FREE POOL, by tier: no lease or a checkout that is gone (0), an expired lease (1), a
        #    live lease (2), which is a steal; the oldest first within a tier, the lowest number on a
        #    tie.
        _jkb_pool_idle "$p" || continue
        if [ -z "$co" ] || [ ! -d "$co" ]; then
            tier=0; at=0
        elif [ $((now - at)) -ge "$ttl" ]; then
            tier=1
        else
            tier=2
        fi
        if [ "$tier" -lt "$best_tier" ] || { [ "$tier" -eq "$best_tier" ] && [ "$at" -lt "$best_at" ]; }; then
            best="$p"; best_tier="$tier"; best_at="$at"; best_co="$co"
        fi
    done
    if [ -n "$warm" ]; then
        _JKB_POOL_PICK="$warm"; _JKB_POOL_WHY="warm for this checkout"
        return 0
    fi
    [ -n "$best" ] || return 1
    _JKB_POOL_PICK="$best"; _JKB_POOL_FOREIGN=1
    age=$((now - best_at)); [ "$age" -ge 0 ] || age=0
    case "$best_tier" in
        0) _JKB_POOL_WHY="free" ;;
        1) _JKB_POOL_WHY="free: the lease of $best_co expired, idle $(_jkb_ago "$age"): this build is cold, about 2 min" ;;
        *) _JKB_POOL_WHY="taken from $best_co, idle $(_jkb_ago "$age"): this build is cold, about 2 min" ;;
    esac
    return 0
}

# _jkb_pool_share — every pool stayed busy: share the one with the fewest builds running in it, then
# the oldest lease. Sets _JKB_POOL_PICK and _JKB_POOL_WHY, and warns, naming the checkout it now
# shares with.
_jkb_pool_share() {
    local n=1 p at co h best="" best_h=0 best_at=0 best_co=""
    while [ "$n" -le "${JKB_TARGET_POOL_SIZE:-3}" ]; do
        p="$(_jkb_physical "$HOME/.cargo/target-pool-$n")" || { n=$((n + 1)); continue; }
        n=$((n + 1))
        at=0; co=""
        if _jkb_lease_fields "$(_jkb_pool_lease_read "$p")" && [ -n "$_JKB_L_CO" ]; then
            at="$_JKB_L_AT"; co="$_JKB_L_CO"
        fi
        h="$(_jkb_pool_holders "$p")"
        if [ -z "$best" ] || [ "$h" -lt "$best_h" ] || { [ "$h" -eq "$best_h" ] && [ "$at" -lt "$best_at" ]; }; then
            best="$p"; best_h="$h"; best_at="$at"; best_co="$co"
        fi
    done
    _JKB_POOL_PICK="$best"
    _JKB_POOL_WHY="shared with ${best_co:-another build}"
    # A busy pool has a holder, so a count of 0 is one that could not be read: say nothing of it.
    [ "$best_h" -gt 0 ] && h=" ($best_h build(s) running in it)" || h=""
    echo "warning: every build pool stayed busy for ${JKB_POOL_WAIT_SECS:-300} s (JKB_POOL_WAIT_SECS): sharing ${best##*/} with ${best_co:-another build}$h; both checkouts now rebuild in full, about 2 min each" >&2
}

# jkb_pool_choose <checkout> [unguarded] — choose <checkout>'s pool (cargo-env.sh, item 4), holding
# `jkb-pools/choose.lock` EXCLUSIVELY on fd 6, so two builds starting together never take the same
# idle pool. Returns 0 with that lock still held and _JKB_POOL_PICK set: the caller keeps it until it
# holds the pool's own lock (fd 8) and has written the lease, then closes fd 6. While every pool is
# busy it polls WITHOUT the lock, so a checkout whose pool is warm is never held up behind a waiter.
# With `unguarded` (a build with no per-checkout fingerprint input: _jkb_switch_guarded) it never
# shares a busy pool, since sharing would reuse the other checkout's output: when the wait runs out
# it refuses. Returns 2, saying why, when it cannot lock or refuses.
jkb_pool_choose() {
    local me="$1" unguarded="${2:-}" state now waited=0 said=""
    local ttl="${JKB_POOL_LEASE_TTL:-10800}" wait="${JKB_POOL_WAIT_SECS:-300}" poll="${JKB_POOL_POLL_SECS:-5}"
    state="$(_jkb_pool_state_dir)"
    if ! mkdir -p "$state" 2>/dev/null || ! exec 6>>"$state/choose.lock"; then
        echo "refusing to build: cannot open the build pool chooser's lock $state/choose.lock" >&2
        return 2
    fi
    while :; do
        flock -x 6 || {
            echo "refusing to build: could not take the build pool chooser's lock $state/choose.lock" >&2
            exec 6>&-
            return 2
        }
        now="$(date +%s)"
        _jkb_pool_pick "$me" "$now" "$ttl" && return 0
        if [ "$waited" -ge "$wait" ]; then
            if [ -n "$unguarded" ]; then
                echo "refusing to build: every build pool stayed busy for $wait s (JKB_POOL_WAIT_SECS), and this build cannot share one: it builds for a triple other than aarch64-unknown-linux-gnu (or its .cargo/config.toml no longer names scripts/link-lld.sh for it), so nothing in cargo's fingerprints tells this checkout's output from another's, and a shared pool would reuse the other's stale rlibs. Run it again when a build has finished." >&2
                exec 6>&-
                return 2
            fi
            _jkb_pool_share
            return 0
        fi
        flock -u 6
        if [ -z "$said" ]; then
            echo "build pool: every pool is busy; waiting up to $wait s (JKB_POOL_WAIT_SECS) for one to go idle" >&2
            said=1
        fi
        sleep "$poll"
        waited=$((waited + poll))
    done
}

# jkb_pool_lookup — the pool leased to this checkout (the cwd's), the newest if two, on stdout;
# returns 1 when none is. Takes no lock: it is for a reader of a build's output (`<pool>/debug/jkb`)
# run after the build and outside it.
jkb_pool_lookup() {
    local me n=1 p found="" at=-1
    _jkb_is_count "${JKB_TARGET_POOL_SIZE:-3}" || return 1
    me="$(_jkb_this_checkout)" || return 1
    while [ "$n" -le "${JKB_TARGET_POOL_SIZE:-3}" ]; do
        p="$(_jkb_physical "$HOME/.cargo/target-pool-$n")" || { n=$((n + 1)); continue; }
        n=$((n + 1))
        _jkb_lease_fields "$(_jkb_pool_lease_read "$p")"
        if [ -n "$_JKB_L_CO" ] && [ "$_JKB_L_CO" = "$me" ] && [ "$_JKB_L_AT" -gt "$at" ]; then
            found="$p"; at="$_JKB_L_AT"
        fi
    done
    [ -n "$found" ] || return 1
    printf '%s\n' "$found"
}

# _jkb_pool_leasable <pool> — whether <pool> is one of target-pool-1..JKB_TARGET_POOL_SIZE, the pools
# that carry leases. `~/.cargo/target` carries none: it is rust-analyzer's and bare cargo's.
_jkb_pool_leasable() {
    case "${1##*/}" in target-pool-[0-9]*) return 0 ;; esac
    return 1
}

# jkb_target_guard [cargo args…] — refuse (return 2, saying why on stderr) a build the rules in
# cargo-env.sh's header refuse; return 0 otherwise. In the container, a build into a pool also leaves
# this shell holding the pool's lock shared on fd 8, and a build the chooser placed leaves
# CARGO_TARGET_DIR exported to its pool.
jkb_target_guard() {
    _jkb_in_container || return 0
    local rc=0
    _JKB_CHOOSE_HELD=""
    _jkb_target_guard_in "$@" || rc=$?
    # The chooser's lock (fd 6), if it took it, on every path: held past the pool's own lock and the
    # lease, and never into cargo.
    if [ -n "$_JKB_CHOOSE_HELD" ]; then
        exec 6>&-
        _JKB_CHOOSE_HELD=""
    fi
    return "$rc"
}

# _jkb_target_guard_in [cargo args…] — jkb_target_guard's body, in the container.
_jkb_target_guard_in() {
    local dir real budget="${JKB_POOL_BUDGET_GB:-40}" size="${JKB_TARGET_POOL_SIZE:-3}" pool="" p
    local mode="${JKB_TARGET_POOL:-auto}" v me branch arg why="" chosen="" manifest mco cur
    local guarded="" fresh=""
    case "$budget" in '' | *[!0-9]*)
        echo "refusing to build: JKB_POOL_BUDGET_GB is '$budget', not a whole number of GB (0 turns the budget off)" >&2
        return 2 ;;
    esac
    case "$size" in '' | *[!0-9]*)
        echo "refusing to build: JKB_TARGET_POOL_SIZE is '$size', not a number" >&2
        return 2 ;;
    esac
    case "$mode" in
        auto | off) ;;
        *)
            if ! _jkb_is_count "$mode" || [ "$mode" -lt 1 ] || [ "$mode" -gt "$size" ]; then
                echo "refusing to build: JKB_TARGET_POOL is '$mode': it is auto (the default), off, or a pool's number, 1..$size" >&2
                return 2
            fi ;;
    esac
    for v in JKB_POOL_LEASE_TTL JKB_POOL_WAIT_SECS JKB_POOL_POLL_SECS; do
        eval "p=\"\${$v:-1}\""
        if ! _jkb_is_count "$p" || { [ "$v" = JKB_POOL_POLL_SECS ] && [ "$p" -lt 1 ]; }; then
            echo "refusing to build: $v is '$p', not a whole number of seconds$([ "$v" = JKB_POOL_POLL_SECS ] && echo ' of at least 1')" >&2
            return 2
        fi
    done
    if [ -z "$HOME" ]; then
        echo "refusing to build: HOME is not set, so the build-directory pool cannot be found" >&2
        return 2
    fi
    # THE CHECKOUT CARGO COMPILES. cargo reads `.cargo/config.toml` (and so the per-checkout linker
    # path in every fingerprint) from the directory it runs in, but the sources from
    # `--manifest-path`. With the two in different checkouts (a run request runs from ~/repos/jkb
    # with `--manifest-path` into a worktree), the lease and the linker path would name one checkout
    # and the sources another, and a pool could reuse a build of different sources. So the build
    # moves into the manifest's checkout first: this file is sourced, so the `cd` is the wrapper's,
    # and cargo runs there. A RELATIVE manifest path would then name another file, so that one is
    # refused instead. Done before the target directory is read, so a relative one is resolved
    # where cargo will resolve it.
    manifest="$(_jkb_manifest_arg "$@")" || return 2
    if [ -n "$manifest" ]; then
        mco="$(cd "$(dirname "$manifest")" 2>/dev/null && _jkb_this_checkout)" || {
            echo "refusing to build: --manifest-path $manifest is in no git checkout; in the dev container a build into a pool must come from a checkout, whose lease and linker path key the pool" >&2
            return 2
        }
        cur="$(_jkb_this_checkout)" || cur=""
        if [ "$mco" != "$cur" ]; then
            case "$manifest" in
                /*) ;;
                *)
                    echo "refusing to build: the relative --manifest-path $manifest names the checkout $mco, not the one this runs in (${cur:-none}), so the wrong checkout's .cargo/config.toml would be read. cd into $mco, or give the manifest's absolute path." >&2
                    return 2 ;;
            esac
            cd "$mco" || {
                echo "refusing to build: cannot cd into $mco, the checkout --manifest-path names" >&2
                return 2
            }
            echo "build pool: building from $mco, the checkout --manifest-path names: its .cargo/config.toml is the one read, from the directory the build runs in" >&2
        fi
    fi
    arg="$(_jkb_target_dir_arg "$@")" || return 2
    dir="$(_jkb_target_dir "$@")" || return 2
    real="$(_jkb_physical "$dir")" || {
        echo "refusing to build: cannot resolve the target directory $dir" >&2
        return 2
    }
    me="$(_jkb_this_checkout)" || me=""
    branch="$(_jkb_this_branch)"
    # WHETHER A POOL MAY CHANGE HANDS by rebuilding (item 4): only where the linker's per-checkout
    # path is in every fingerprint. Elsewhere a pool this checkout did not build last is emptied
    # before the build, and a busy one is never shared.
    if [ -n "$me" ] && _jkb_switch_guarded "$me" "$@"; then guarded=1; fi
    # THE CHOOSER (item 4): only for the image's default, inherited from the environment. An explicit
    # pool (a CARGO_TARGET_DIR naming a pool, --target-dir, --config) is never redirected, and
    # JKB_TARGET_POOL=off keeps the default where it is.
    if [ -z "$arg" ] && [ "$mode" != off ] \
        && [ "$real" = "$(_jkb_physical "$HOME/.cargo/target" 2>/dev/null)" ]; then
        if [ -z "$me" ]; then
            echo "refusing to build: $PWD is in no git checkout, and a build pool is keyed on the checkout it builds. cd into the checkout (or pass --manifest-path with its absolute path)." >&2
            return 2
        fi
        if [ "$mode" = auto ]; then
            if ! command -v flock >/dev/null 2>&1; then
                echo "refusing to build: flock not found, so the build pool cannot be chosen and locked" >&2
                return 2
            fi
            if [ -n "$guarded" ]; then jkb_pool_choose "$me" || return 2
            else jkb_pool_choose "$me" unguarded || return 2
            fi
            _JKB_CHOOSE_HELD=1
            chosen="$_JKB_POOL_PICK"; why="$_JKB_POOL_WHY"
            if [ -z "$guarded" ] && [ -n "$_JKB_POOL_FOREIGN" ]; then
                fresh="this build has no per-checkout input in cargo's fingerprints (it builds for a triple other than aarch64-unknown-linux-gnu), and the pool's last build was by another checkout, whose output cargo would reuse"
            fi
        else
            chosen="$(_jkb_physical "$HOME/.cargo/target-pool-$mode")" || {
                echo "refusing to build: cannot resolve $HOME/.cargo/target-pool-$mode" >&2
                return 2
            }
            why="JKB_TARGET_POOL=$mode"
        fi
        echo "build pool: ${chosen##*/} ($why)" >&2
        export CARGO_TARGET_DIR="$chosen"
        dir="$chosen"; real="$chosen"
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
    _JKB_HOST_FREE_GB="$host"; _JKB_VM_FREE_GB="$vm"
    if [ "$low" -lt "$warn" ]; then
        echo "warning: only ${low} GB free ${low_where} (below ${warn} GB; ${host} GB on the host disk, ${vm} GB in Docker's VM disk): start no more builders until space is freed (du -sh ~/.cargo/target*)" >&2
    fi
    if [ -n "$pool" ] && [ -z "$me" ] && _jkb_pool_leasable "$pool"; then
        echo "refusing to build into $pool: $PWD is in no git checkout, and a build pool is keyed on the checkout it builds. cd into the checkout (or pass --manifest-path with its absolute path)." >&2
        return 2
    fi
    # A DISPLACED LEASE, for a pool chosen explicitly (JKB_TARGET_POOL=<n> included): where a switch
    # rebuilds in full, say whose warm build this one costs; where it would not, empty the pool
    # first, since its output is another checkout's (or nobody's known). Read before the budget,
    # whose clean drops the lease.
    if [ -n "$pool" ] && [ -z "$_JKB_CHOOSE_HELD" ] && _jkb_pool_leasable "$pool"; then
        _jkb_lease_fields "$(_jkb_pool_lease_read "$pool")"
        if [ -z "$guarded" ] && [ "$_JKB_L_CO" != "$me" ]; then
            p="an unknown checkout"; [ -z "$_JKB_L_CO" ] || p="$_JKB_L_CO"
            fresh="this build has no per-checkout input in cargo's fingerprints (it builds for a triple other than aarch64-unknown-linux-gnu), and the pool's last build was by $p, whose output cargo would reuse"
        elif [ -n "$_JKB_L_CO" ] && [ "$_JKB_L_CO" != "$me" ] && [ -d "$_JKB_L_CO" ] \
            && [ $(($(date +%s) - _JKB_L_AT)) -lt "${JKB_POOL_LEASE_TTL:-10800}" ]; then
            p=$(($(date +%s) - _JKB_L_AT)); [ "$p" -ge 0 ] || p=0
            echo "warning: build pool ${pool##*/} is warm for $_JKB_L_CO ($_JKB_L_BR, last built $(_jkb_ago "$p") ago); building this checkout there, chosen explicitly, makes both rebuild in full (about 2 min each)" >&2
        fi
    fi
    # THE BUDGET AFTER THE FLOOR: a build the floor refuses takes no lock and cleans nothing.
    if [ -n "$pool" ]; then
        _jkb_pool_budget "$pool" "$fresh" || return 2
        # THE LEASE, on every build into a pool, after its lock (and after a clean, which drops it):
        # inside the chooser's lock when it chose, so the next chooser sees it.
        if [ -n "$me" ] && _jkb_pool_leasable "$pool"; then
            _jkb_pool_lease_write "$pool" "$me" "$branch"
        fi
    fi
    return 0
}

# jkb_pool_report — one line, in the container only, saying how full this build's pool is, how much
# both disks have free, and which checkout the pool is warm for (its lease). Measured fresh (and the
# cache refreshed). Information, never a verdict: it always returns 0.
jkb_pool_report() {
    _jkb_in_container || return 0
    local dir real kb gb="?" budget="${JKB_POOL_BUDGET_GB:-40}" top host="?" vm="?" lease age
    dir="$(_jkb_target_dir 2>/dev/null)" || return 0
    real="$(_jkb_physical "$dir" 2>/dev/null)" || real="$dir"
    kb="$(_jkb_pool_size "$real" fresh)" && gb=$((kb / 1024 / 1024))
    top="$(_jkb_host_disk)" && { host="$(_jkb_free_gb "$top")" || host="?"; }
    vm="$(_jkb_free_gb "$real")" || vm="?"
    lease=""
    _jkb_lease_fields "$(_jkb_pool_lease_read "$real")"
    if [ -n "$_JKB_L_CO" ]; then
        age=$(($(date +%s) - _JKB_L_AT)); [ "$age" -ge 0 ] || age=0
        lease="; warm for $_JKB_L_CO ($_JKB_L_BR) since its last build $(_jkb_ago "$age") ago"
    fi
    echo "build pool: $real holds $gb GB of its $budget GB budget; free: $host GB on the host disk, $vm GB in Docker's VM disk$lease"
    # The same reading as an agent-tracing `pool` sample, so the pool's growth is a time series.
    jkb_trace_pool_sample "${real##*/}" "${kb:-}" "$budget" "$host" "$vm" || true
    return 0
}

# _jkb_under_merge_queue — whether an ANCESTOR of this shell (from $PPID up to pid 1) runs
# `merge-queue.sh`: an argument of its /proc/<pid>/cmdline whose basename is that name. The parent is
# read from /proc/<pid>/stat's fourth field, after the last `)` (the command name may hold spaces or
# parentheses). Returns 1 where /proc cannot be read: priority is housekeeping, not a guard.
_jkb_under_merge_queue() {
    local pid="${PPID:-}" stat rest arg n=0
    while _jkb_is_count "$pid" && [ "$pid" -gt 1 ] && [ "$n" -lt 256 ]; do
        n=$((n + 1))
        while IFS= read -r -d '' arg; do
            [ "${arg##*/}" = merge-queue.sh ] && return 0
        done <"/proc/$pid/cmdline" 2>/dev/null || true
        stat="$(cat "/proc/$pid/stat" 2>/dev/null)" || return 1
        rest="${stat##*) }"
        # <state> <ppid> …
        rest="${rest#* }"
        pid="${rest%% *}"
    done
    return 1
}

# jkb_lower_priority [cargo args…] — PRIORITY (cargo-env.sh's header, item 5): in the container, for
# a build into a pool, not under merge-queue.sh, with JKB_BUILD_PRIORITY `low` (the default), lower
# this shell to niceness 10 and the idle IO class, so everything it starts inherits both. Never
# raises a niceness (util-linux `renice -n` sets an absolute value, and lowering it is refused), and
# never fails a build: a missing or refusing renice/ionice is skipped. Returns 2, saying why, only for
# an unknown JKB_BUILD_PRIORITY. Silent when it acts.
jkb_lower_priority() {
    _jkb_in_container || return 0
    case "${JKB_BUILD_PRIORITY:-low}" in
        low) ;;
        normal) return 0 ;;
        *)
            echo "refusing to build: JKB_BUILD_PRIORITY is '${JKB_BUILD_PRIORITY}': it is low (the default: nice 10, idle IO) or normal (unchanged)" >&2
            return 2 ;;
    esac
    local dir real p pool="" cur
    dir="$(_jkb_target_dir "$@" 2>/dev/null)" || return 0
    real="$(_jkb_physical "$dir" 2>/dev/null)" || return 0
    while IFS= read -r p; do
        [ -n "$p" ] && [ "$real" = "$p" ] && pool="$p"
    done <<EOF
$(_jkb_pools)
EOF
    [ -n "$pool" ] || return 0
    _jkb_under_merge_queue && return 0
    if command -v renice >/dev/null 2>&1; then
        cur="$(nice 2>/dev/null)" || cur=""
        # A negative niceness is below 10 too.
        case "$cur" in -[0-9]*) cur=0 ;; esac
        if _jkb_is_count "$cur" && [ "$cur" -lt 10 ]; then
            renice -n 10 -p "$$" >/dev/null 2>&1 || true
        fi
    fi
    if command -v ionice >/dev/null 2>&1; then
        ionice -c3 -p "$$" >/dev/null 2>&1 || true
    fi
    return 0
}

# --- AGENT TRACING: the dev scripts' build records (docs/daemon-and-messaging.md, "Agent tracing") ---
#
# Every cargo wrapper sources cargo-env.sh, which calls jkb_trace_begin BEFORE the pool's guard (so the
# guard's lock wait and any budget clean fall inside the span) and jkb_trace_mark after it. The
# wrapper runs cargo through jkb_trace_cargo, which passes its output through unchanged while timing
# cargo's own lock wait and each test binary. An EXIT trap writes one `proc` record per wrapper run,
# with its gate steps and test binaries as `step` records under it, to the NDJSON spool
# `${JKB_TRACE_DIR:-$HOME/.jkb/logs/trace}/<day>/script.<pid>.<start_ms>.ndjson`, one file per writer.
#
# FAIL-OPEN, the opposite of the pool guard's fail-closed rule: tracing is observation, and it must
# never cost a build. Every write is `|| true`; an unwritable spool, a missing /proc/pressure, an old
# bash or `JKB_TRACE=0` drops the record, never the build; the wrapper's exit status is always cargo's.
#
# What a record carries: no command text, no argument but a crate name, no path. Strings pass through
# _jkb_trace_s, which keeps only [A-Za-z0-9._:/+-].

# The harness's own names for the session, mapped to jkb's (an adapter-owned file).
# shellcheck source=scripts/harness-env.sh
. "$(dirname "${BASH_SOURCE[0]}")/harness-env.sh" 2>/dev/null || true

# _jkb_trace_now_ms — Unix ms: $EPOCHREALTIME (bash 5, no fork), else whole seconds from date.
_jkb_trace_now_ms() {
    if [ -n "${EPOCHREALTIME:-}" ]; then
        local t="${EPOCHREALTIME/[.,]/}"
        printf '%s\n' "$((10#${t:0:${#t}-3}))"
    else
        printf '%s000\n' "$(date +%s)"
    fi
}

# _jkb_trace_id — 16 hex digits.
_jkb_trace_id() {
    printf '%04x%04x%04x%04x\n' "$RANDOM" "$RANDOM" "$RANDOM" "$RANDOM"
}

# _jkb_trace_s <s> — <s> with anything but [A-Za-z0-9._:/+-] made `_`, at most 200 bytes: safe inside
# a JSON string with no escaping, and nothing smuggled.
_jkb_trace_s() {
    local s="${1//[^A-Za-z0-9._:\/+-]/_}"
    printf '%s' "${s:0:200}"
}

# _jkb_trace_num <s> — <s> if it is a whole number, else nothing.
_jkb_trace_num() {
    case "$1" in '' | *[!0-9]*) return 0 ;; esac
    printf '%s' "$1"
}

_jkb_trace_dir() {
    printf '%s\n' "${JKB_TRACE_DIR:-$HOME/.jkb/logs/trace}"
}

# _jkb_trace_common <kind> <id> <parent> <start_ms> [end_ms] — the fields every record shares, as the
# start of a JSON object (no closing brace).
_jkb_trace_common() {
    local out="{\"v\":1,\"kind\":\"$1\",\"id\":\"$2\""
    [ -z "$3" ] || out="$out,\"parent\":\"$3\""
    if [ -n "${JKB_HARNESS_SESSION:-}" ]; then
        out="$out,\"session\":\"$(_jkb_trace_s "$JKB_HARNESS_SESSION")\""
        [ -z "${JKB_HARNESS:-}" ] || out="$out,\"harness\":\"$(_jkb_trace_s "$JKB_HARNESS")\""
    fi
    local x
    x="$(_jkb_trace_num "${JKB_EXEC_REQUEST:-}")"
    [ -z "$x" ] || out="$out,\"exec_request\":$x"
    out="$out,\"start_ms\":$4"
    [ -z "${5:-}" ] || out="$out,\"end_ms\":$5"
    printf '%s' "$out"
}

# _jkb_trace_write <producer> <line> — append <line> to this process's spool file. Fail-open.
_jkb_trace_write() {
    {
        if [ -z "${_JKB_TRACE_FILE:-}" ] || [ "${_JKB_TRACE_FILE_PID:-}" != "$$" ]; then
            local day
            day="$(date -u +%Y-%m-%d)" || return 0
            _JKB_TRACE_FILE="$(_jkb_trace_dir)/$day/$1.$$.$(_jkb_trace_now_ms).ndjson"
            _JKB_TRACE_FILE_PID="$$"
            mkdir -p "${_JKB_TRACE_FILE%/*}" || return 0
        fi
        printf '%s\n' "$2" >>"$_JKB_TRACE_FILE"
    } 2>/dev/null || true
    return 0
}

# _jkb_trace_cpu_ms — this shell's reaped children's user + system CPU time (ms), from /proc.
_jkb_trace_cpu_ms() {
    local stat rest
    stat="$(cat "/proc/$$/stat" 2>/dev/null)" || { printf '0\n'; return 0; }
    rest="${stat##*) }"
    # Fields after the command: state(3) ... cutime(16) cstime(17) — 14th and 15th after ")".
    set -- $rest
    local cu="${14:-0}" cs="${15:-0}"
    case "$cu$cs" in *[!0-9]*) printf '0\n'; return 0 ;; esac
    printf '%s\n' "$(((cu + cs) * 10))"
}

# _jkb_trace_psi — `<cpu some> <io some> <io full>` total stall time (µs), or nothing without
# pressure accounting (`JKB_TRACE_PSI_DIR` names another directory, for tests).
_jkb_trace_psi() {
    local dir="${JKB_TRACE_PSI_DIR:-/proc/pressure}" cpu io_some io_full
    [ -r "$dir/cpu" ] && [ -r "$dir/io" ] || return 0
    cpu="$(awk '/^some/ { for (i = 1; i <= NF; i++) if ($i ~ /^total=/) print substr($i, 7) }' "$dir/cpu" 2>/dev/null)"
    io_some="$(awk '/^some/ { for (i = 1; i <= NF; i++) if ($i ~ /^total=/) print substr($i, 7) }' "$dir/io" 2>/dev/null)"
    io_full="$(awk '/^full/ { for (i = 1; i <= NF; i++) if ($i ~ /^total=/) print substr($i, 7) }' "$dir/io" 2>/dev/null)"
    _jkb_is_count "$cpu" && _jkb_is_count "$io_some" || return 0
    _jkb_is_count "$io_full" || io_full=0
    printf '%s %s %s\n' "$cpu" "$io_some" "$io_full"
}

# THE LIVE MARKERS: `<spool>/live/<start_ms>.<pid>.<id>`, one per running wrapper, held SHARED on fd 5
# for the wrapper's whole run (its children inherit the descriptor). A build is live while some
# process holds its marker: flock is the kernel's, so this holds across the PID namespaces the
# agents' sandboxes run in, where a pid read from a file means nothing (two sandboxes' wrappers both
# ran as pid 4 when this was measured).

# _jkb_trace_live — `<all> <same-pool>`: the builds running now by their live markers, this one
# excluded; a marker nobody holds is a dead build's, and is removed.
_jkb_trace_live() {
    local all=0 same=0 f pool
    command -v flock >/dev/null 2>&1 || { printf '0 0\n'; return 0; }
    for f in "$(_jkb_trace_dir)/live"/*; do
        [ -f "$f" ] || continue
        [ "$f" = "${_JKB_TRACE_LIVE:-}" ] && continue
        if flock -n -x "$f" true 2>/dev/null; then
            rm -f "$f" 2>/dev/null || true
            continue
        fi
        all=$((all + 1))
        pool="$(cut -f2 "$f" 2>/dev/null)"
        [ -n "$pool" ] && [ "$pool" = "${_JKB_TRACE_POOL:-}" ] && same=$((same + 1))
    done
    printf '%s %s\n' "$all" "$same"
}

# _jkb_trace_marker — (re)write this build's live marker, `<start_ms> <TAB> <pool> <TAB> <session>
# <TAB> <branch> <TAB> <script>`, and hold it on fd 5 the first time.
_jkb_trace_marker() {
    {
        command -v flock >/dev/null 2>&1 || return 0
        mkdir -p "$(_jkb_trace_dir)/live" || return 0
        [ -n "${_JKB_TRACE_LIVE:-}" ] ||
            _JKB_TRACE_LIVE="$(_jkb_trace_dir)/live/$_JKB_TRACE_START.$$.$_JKB_TRACE_ID"
        printf '%s\t%s\t%s\t%s\t%s\n' "$_JKB_TRACE_START" "${_JKB_TRACE_POOL:-}" \
            "$(_jkb_trace_s "${JKB_HARNESS_SESSION:-}")" "$(_jkb_trace_s "$_JKB_TRACE_BRANCH")" \
            "$_JKB_TRACE_SCRIPT" >"$_JKB_TRACE_LIVE" || return 0
        if [ -z "${_JKB_TRACE_LIVE_HELD:-}" ]; then
            exec 5>>"$_JKB_TRACE_LIVE" && flock -s 5 && _JKB_TRACE_LIVE_HELD=1
        fi
    } 2>/dev/null || true
    return 0
}

# _jkb_trace_branch — the checkout's branch from its HEAD file, with no subprocess.
_jkb_trace_branch() {
    local top head gitdir line
    top="$PWD"
    while [ -n "$top" ] && [ ! -e "$top/.git" ]; do top="${top%/*}"; done
    [ -n "$top" ] || return 0
    if [ -f "$top/.git" ]; then
        read -r line <"$top/.git" 2>/dev/null || return 0
        gitdir="${line#gitdir: }"
        case "$gitdir" in /*) ;; *) gitdir="$top/$gitdir" ;; esac
    else
        gitdir="$top/.git"
    fi
    read -r head <"$gitdir/HEAD" 2>/dev/null || return 0
    case "$head" in "ref: refs/heads/"*) printf '%s' "${head#ref: refs/heads/}" ;; esac
}

# jkb_trace_begin [wrapper args…] — open this wrapper's span. Called by cargo-env.sh before the guard.
jkb_trace_begin() {
    _JKB_TRACE_ACTIVE=""
    [ "${JKB_TRACE:-1}" != 0 ] || return 0
    [ -n "${HOME:-}" ] || return 0
    _JKB_TRACE_ID="$(_jkb_trace_id)"
    _JKB_TRACE_PARENT_IN="${JKB_TRACE_PARENT:-}"
    _JKB_TRACE_START="$(_jkb_trace_now_ms)"
    _JKB_TRACE_SCRIPT="$(_jkb_trace_s "${0##*/}")"
    _JKB_TRACE_BRANCH="$(_jkb_trace_branch 2>/dev/null)" || _JKB_TRACE_BRANCH=""
    _JKB_TRACE_PKGS=""
    local a next=""
    for a in "$@"; do
        if [ -n "$next" ]; then _JKB_TRACE_PKGS="$_JKB_TRACE_PKGS $a"; next=""; continue; fi
        case "$a" in
            --) break ;;
            -p | --package) next=1 ;;
            --package=*) _JKB_TRACE_PKGS="$_JKB_TRACE_PKGS ${a#--package=}" ;;
            -p?*) _JKB_TRACE_PKGS="$_JKB_TRACE_PKGS ${a#-p}" ;;
        esac
    done
    _JKB_TRACE_CPU0="$(_jkb_trace_cpu_ms)"
    _JKB_TRACE_PSI0="$(_jkb_trace_psi)"
    _JKB_TRACE_LOAD="$(cut -d' ' -f1 /proc/loadavg 2>/dev/null)" || _JKB_TRACE_LOAD=""
    case "$_JKB_TRACE_LOAD" in '' | *[!0-9.]*) _JKB_TRACE_LOAD="" ;; esac
    _JKB_TRACE_LIVE=""; _JKB_TRACE_LIVE_HELD=""
    _JKB_TRACE_TMP="$(mktemp -d 2>/dev/null)" || return 0
    : >"$_JKB_TRACE_TMP/events" 2>/dev/null || return 0
    _JKB_POOL_LOCK_WAIT_MS=""; _JKB_POOL_CLEANED=""; _JKB_POOL_FREED_GB=""
    _JKB_TRACE_POOL=""; _JKB_HOST_FREE_GB=""; _JKB_VM_FREE_GB=""
    export JKB_TRACE_PARENT="$_JKB_TRACE_ID"
    _JKB_TRACE_ACTIVE=1
    _jkb_trace_marker
    trap '_jkb_trace_on_exit' EXIT
    return 0
}

_jkb_trace_on_exit() {
    local rc=$?
    jkb_trace_end "$rc"
    return "$rc"
}

# jkb_trace_mark — after the guard: the pool it chose, the builds already running, and the marker
# that names the pool. Then the fingerprint stamp, so "newer than it" is what this run rebuilt.
jkb_trace_mark() {
    [ -n "${_JKB_TRACE_ACTIVE:-}" ] || return 0
    local dir real p
    dir="${CARGO_TARGET_DIR:-${CARGO_BUILD_TARGET_DIR:-}}"
    if [ -n "$dir" ] && real="$(_jkb_physical "$dir" 2>/dev/null)"; then
        _JKB_TRACE_TARGET="$real"
        while IFS= read -r p; do
            [ -n "$p" ] && [ "$real" = "$p" ] && _JKB_TRACE_POOL="${p##*/}"
        done <<EOF2
$(_jkb_pools 2>/dev/null)
EOF2
    else
        _JKB_TRACE_TARGET=""
    fi
    _JKB_TRACE_CONC="$(_jkb_trace_live)"
    _jkb_trace_marker
    touch "$_JKB_TRACE_TMP/stamp" 2>/dev/null || true
    return 0
}

# _jkb_trace_strip <line> — <line> without terminal colour sequences, for matching.
_jkb_trace_strip() {
    local s="$1" pre rest
    while [[ "$s" == *$'\e['* ]]; do
        pre="${s%%$'\e['*}"
        rest="${s#*$'\e['}"
        rest="${rest#*[A-Za-z]}"
        s="$pre$rest"
    done
    printf '%s' "$s"
}

# _jkb_trace_filter <err|both> <events file> — copy stdin to stdout byte for byte (a last line with no
# newline keeps none), noting into <events>, each with the time it was seen: `lock <ms>` for each
# "Blocking waiting for file lock" (to the next line), `run <at> <name>` for each test binary or
# doctest cargo starts, and, on `both` (cargo's two streams merged in its own order), `result <at>
# <passed> <failed>` for each `test result:` line. A `Running`/`Doc-tests` line counts only as cargo
# prints it (indented, nothing before the word), so a test that prints one is not taken for cargo.
_jkb_trace_filter() {
    local which="$1" ev="$2" line plain bare nl lock_at="" now name n p f
    while :; do
        line=""; nl=1
        IFS= read -r line || { nl=""; [ -n "$line" ] || break; }
        if [ -n "$nl" ]; then printf '%s\n' "$line"; else printf '%s' "$line"; fi
        if [ -n "$lock_at" ]; then
            now="$(_jkb_trace_now_ms)"
            printf 'lock %s\n' "$((now - lock_at))" >>"$ev" 2>/dev/null || true
            lock_at=""
        fi
        case "$line" in
            *"Blocking waiting for file lock"*) lock_at="$(_jkb_trace_now_ms)" ;;
            *Running*"("*")"* | *Doc-tests*)
                plain="$(_jkb_trace_strip "$line")"
                bare="${plain#"${plain%%[![:space:]]*}"}"
                case "$bare" in
                    "Running "*"("*")")
                        name="${bare##*(}"; name="${name%%)*}"; name="${name##*/}"
                        n="${name##*-}"
                        case "$n" in *[!0-9a-f]* | '') ;; *) [ "${#n}" -eq 16 ] && name="${name%-*}" ;; esac
                        printf 'run %s %s\n' "$(_jkb_trace_now_ms)" "$(_jkb_trace_s "$name")" >>"$ev" 2>/dev/null || true ;;
                    "Doc-tests "*)
                        name="${bare#Doc-tests }"
                        printf 'run %s %s.doctests\n' "$(_jkb_trace_now_ms)" "$(_jkb_trace_s "$name")" >>"$ev" 2>/dev/null || true ;;
                esac ;;
            *"test result: "*)
                [ "$which" = both ] || continue
                plain="$(_jkb_trace_strip "$line")"
                p="${plain#*test result: }"; p="${p#*. }"; p="${p%% passed*}"
                f="${plain#*passed; }"; f="${f%% failed*}"
                _jkb_is_count "$p" || p=0
                _jkb_is_count "$f" || f=0
                printf 'result %s %s %s\n' "$(_jkb_trace_now_ms)" "$p" "$f" >>"$ev" 2>/dev/null || true ;;
        esac
    done
    if [ -n "$lock_at" ]; then
        now="$(_jkb_trace_now_ms)"
        printf 'lock %s\n' "$((now - lock_at))" >>"$ev" 2>/dev/null || true
    fi
    return 0
}

# jkb_trace_step <name> <start_ms> <end_ms> [exit] [passed] [failed] — a `step` record under this
# wrapper's span (a gate step, from lib.sh's gate_step).
jkb_trace_step() {
    [ -n "${_JKB_TRACE_ACTIVE:-}" ] || return 0
    local line
    line="$(_jkb_trace_common step "$(_jkb_trace_id)" "$_JKB_TRACE_ID" "$2" "$3"),\"name\":\"$(_jkb_trace_s "$1")\""
    [ -z "${4:-}" ] || line="$line,\"exit\":$4"
    [ -z "${5:-}" ] || line="$line,\"passed\":$5"
    [ -z "${6:-}" ] || line="$line,\"failed\":$6"
    _jkb_trace_write script "$line}"
}

# jkb_trace_wait <wait_kind> [holder_branch] — a `wait` mark (merge-queue's busy land lock).
jkb_trace_wait() {
    [ "${JKB_TRACE:-1}" != 0 ] && [ -n "${HOME:-}" ] || return 0
    local now line
    now="$(_jkb_trace_now_ms)"
    line="$(_jkb_trace_common wait "$(_jkb_trace_id)" "${JKB_TRACE_PARENT:-}" "$now" "$now"),\"wait_kind\":\"$(_jkb_trace_s "$1")\""
    [ -z "${2:-}" ] || line="$line,\"holder_branch\":\"$(_jkb_trace_s "$2")\""
    _jkb_trace_write mq "$line}"
}

# jkb_trace_pool_sample <pool> <kb> <budget_gb> <host_free_gb> <vm_free_gb> — a `pool` sample.
jkb_trace_pool_sample() {
    [ "${JKB_TRACE:-1}" != 0 ] && [ -n "${HOME:-}" ] || return 0
    _jkb_is_count "$2" && _jkb_is_count "$3" || return 0
    local now line
    now="$(_jkb_trace_now_ms)"
    line="$(_jkb_trace_common pool "$(_jkb_trace_id)" "${JKB_TRACE_PARENT:-}" "$now"),\"pool\":\"$(_jkb_trace_s "$1")\",\"kb\":$2,\"budget_gb\":$3"
    ! _jkb_is_count "${4:-}" || line="$line,\"host_free_gb\":$4"
    ! _jkb_is_count "${5:-}" || line="$line,\"vm_free_gb\":$5"
    _jkb_trace_write pool "$line}"
}

# jkb_trace_end <exit status> — close the span: write the `proc` record and its test binaries, drop
# the live marker. Called once, by the EXIT trap (check.sh calls it from its own).
jkb_trace_end() {
    [ -n "${_JKB_TRACE_ACTIVE:-}" ] || return 0
    _JKB_TRACE_ACTIVE=""
    {
        local rc="${1:-0}" end cpu psi1 line pkgs="" p first=1 cmd ws=false
        local cpu_some="" io_some="" io_full="" rebuilt=0 total=0 kb="" lock_ms=0 any_lock=""
        end="$(_jkb_trace_now_ms)"
        cpu=$(($(_jkb_trace_cpu_ms) - ${_JKB_TRACE_CPU0:-0}))
        [ "$cpu" -ge 0 ] || cpu=0
        psi1="$(_jkb_trace_psi)"
        if [ -n "$psi1" ] && [ -n "${_JKB_TRACE_PSI0:-}" ]; then
            set -- $_JKB_TRACE_PSI0 $psi1
            cpu_some=$((($4 - $1) / 1000)); io_some=$((($5 - $2) / 1000)); io_full=$((($6 - $3) / 1000))
        fi
        if [ -n "${_JKB_TRACE_TARGET:-}" ] && [ -f "$_JKB_TRACE_TMP/stamp" ]; then
            total="$(find "$_JKB_TRACE_TARGET" -mindepth 3 -maxdepth 3 -path '*/.fingerprint/*' 2>/dev/null | wc -l)"
            rebuilt="$(find "$_JKB_TRACE_TARGET" -mindepth 3 -maxdepth 3 -path '*/.fingerprint/*' -newer "$_JKB_TRACE_TMP/stamp" 2>/dev/null | wc -l)"
            total="${total// /}"; rebuilt="${rebuilt// /}"
        fi
        if [ -n "${_JKB_TRACE_POOL:-}" ]; then
            read -r _ kb <"$(_jkb_pool_state_dir)/$_JKB_TRACE_POOL.size" 2>/dev/null || kb=""
        fi
        while read -r p n; do
            [ "$p" = lock ] && _jkb_is_count "$n" && { lock_ms=$((lock_ms + n)); any_lock=1; }
        done <"$_JKB_TRACE_TMP/events"
        for p in $_JKB_TRACE_PKGS; do
            pkgs="$pkgs$([ -n "$first" ] || printf ',')\"$(_jkb_trace_s "$p")\""
            first=""
        done
        [ -n "$_JKB_TRACE_PKGS" ] || ws=true
        case "$_JKB_TRACE_SCRIPT" in
            test.sh | test-count.sh) cmd=test ;;
            build.sh) cmd=build ;;
            clippy.sh) cmd=clippy ;;
            fix.sh) cmd=fmt ;;
            *) cmd=- ;;
        esac
        line="$(_jkb_trace_common proc "$_JKB_TRACE_ID" "${_JKB_TRACE_PARENT_IN:-}" "$_JKB_TRACE_START" "$end")"
        line="$line,\"script\":\"$_JKB_TRACE_SCRIPT\",\"cmd\":\"$cmd\",\"packages\":[$pkgs],\"workspace\":$ws"
        [ -z "${_JKB_TRACE_POOL:-}" ] || line="$line,\"target_pool\":\"$(_jkb_trace_s "$_JKB_TRACE_POOL")\""
        if [ -n "${_JKB_TRACE_TARGET:-}" ]; then
            p="$(stat -f -c %T "$(_jkb_existing "$_JKB_TRACE_TARGET")" 2>/dev/null)" && [ -n "$p" ] &&
                line="$line,\"target_fs\":\"$(_jkb_trace_s "$p")\""
        fi
        p="$(stat -f -c %T . 2>/dev/null)" && [ -n "$p" ] && line="$line,\"cwd_fs\":\"$(_jkb_trace_s "$p")\""
        [ -z "$_JKB_TRACE_BRANCH" ] || line="$line,\"branch\":\"$(_jkb_trace_s "$_JKB_TRACE_BRANCH")\""
        _jkb_is_count "$rc" || rc=1
        line="$line,\"exit\":$rc,\"cpu_ms\":$cpu"
        [ -z "$cpu_some" ] || line="$line,\"psi\":{\"cpu_some_ms\":$cpu_some,\"io_some_ms\":$io_some,\"io_full_ms\":$io_full}"
        [ -z "${_JKB_TRACE_LOAD:-}" ] || line="$line,\"loadavg1\":$_JKB_TRACE_LOAD"
        set -- ${_JKB_TRACE_CONC:-0 0}
        line="$line,\"concurrent\":{\"all\":${1:-0},\"same_pool\":${2:-0}}"
        line="$line,\"rebuilt_units\":${rebuilt:-0},\"total_units\":${total:-0}"
        [ -z "$any_lock" ] || line="$line,\"lock_wait_ms\":$lock_ms"
        if [ -n "${_JKB_TRACE_POOL:-}" ]; then
            ! _jkb_is_count "$kb" || line="$line,\"pool_kb\":$kb"
            line="$line,\"pool_budget_gb\":${JKB_POOL_BUDGET_GB:-40}"
            ! _jkb_is_count "${_JKB_POOL_LOCK_WAIT_MS:-}" || line="$line,\"pool_lock_wait_ms\":$_JKB_POOL_LOCK_WAIT_MS"
            if [ -n "${_JKB_POOL_CLEANED:-}" ]; then
                line="$line,\"pool_cleaned\":true"
                ! _jkb_is_count "${_JKB_POOL_FREED_GB:-}" || line="$line,\"pool_freed_gb\":$_JKB_POOL_FREED_GB"
            else
                line="$line,\"pool_cleaned\":false"
            fi
        fi
        ! _jkb_is_count "${_JKB_HOST_FREE_GB:-}" || line="$line,\"host_free_gb\":$_JKB_HOST_FREE_GB"
        ! _jkb_is_count "${_JKB_VM_FREE_GB:-}" || line="$line,\"vm_free_gb\":$_JKB_VM_FREE_GB"
        _jkb_trace_write script "$line}"
        # Test binaries, in the order cargo ran them: each from its `run` to its `result` (when the
        # streams were merged, so the counts are known), else to the next `run` or the end of that
        # cargo (`exit`).
        local cur="" cur_at="" a b c
        while read -r p a b c; do
            case "$p" in
                run)
                    [ -z "$cur" ] || jkb_trace_step_raw "test-binary:$cur" "$cur_at" "$a" "" ""
                    cur="$b"; cur_at="$a" ;;
                result)
                    [ -z "$cur" ] || jkb_trace_step_raw "test-binary:$cur" "$cur_at" "$a" "$b" "$c"
                    cur="" ;;
                exit)
                    [ -z "$cur" ] || jkb_trace_step_raw "test-binary:$cur" "$cur_at" "$a" "" ""
                    cur="" ;;
            esac
        done <"$_JKB_TRACE_TMP/events"
        [ -z "$cur" ] || jkb_trace_step_raw "test-binary:$cur" "$cur_at" "$end" "" ""
        if [ -n "${_JKB_TRACE_LIVE:-}" ]; then
            rm -f "$_JKB_TRACE_LIVE"
            [ -z "${_JKB_TRACE_LIVE_HELD:-}" ] || exec 5>&-
            _JKB_TRACE_LIVE=""; _JKB_TRACE_LIVE_HELD=""
        fi
        rm -rf "$_JKB_TRACE_TMP"
    } 2>/dev/null || true
    return 0
}

# jkb_trace_step_raw <name> <start> <end> [passed] [failed] — a test binary's step, written even
# after jkb_trace_end has closed the span; its counts only when they are known.
jkb_trace_step_raw() {
    local line
    _jkb_is_count "$2" && _jkb_is_count "$3" || return 0
    line="$(_jkb_trace_common step "$(_jkb_trace_id)" "$_JKB_TRACE_ID" "$2" "$3"),\"name\":\"$(_jkb_trace_s "$1")\""
    ! _jkb_is_count "${4:-}" || line="$line,\"passed\":$4"
    ! _jkb_is_count "${5:-}" || line="$line,\"failed\":$5"
    _jkb_trace_write script "$line}"
}
