# Sourced, never run, by every cargo wrapper under scripts/ (build, test, clippy, fix, check,
# test-count), with the wrapper's own arguments:
#
#   source "$(dirname "$0")/cargo-env.sh" "$@"
#
# It does five things, so no wrapper has to remember any of them (and defines jkb_doctests, below,
# for the two that run doctests):
#
# 1. THE TOOLCHAIN. rustup writes `~/.cargo/env` into the interactive shell rc files only, so in a
#    non-interactive shell (an agent's, a hook's, `sh -c`) cargo is not on PATH until it is sourced.
#    Sourced only when present: CI images install rust system-wide.
#
# 2. THE BUILD-DIRECTORY POOL, in the dev container only. Every build there shares one of a few
#    target directories: `$HOME/.cargo/target` (the container's default) or
#    `$HOME/.cargo/target-pool-<n>`, 1 <= n <= `${JKB_TARGET_POOL_SIZE:-3}` (item 4 says which a
#    build gets). A private target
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
#    And free space, on TWO filesystems, acting on the smaller: the target directory's (Docker's VM
#    disk) and this checkout's (the repository mount, which reports the host's disk). The VM disk is
#    a sparse file on the host's disk and reports more free space than the host has, so asking it
#    alone read "849 GB free" while the Mac filled (2026-12-19). Below `${JKB_MIN_FREE_GB:-20}` GB
#    the build is refused, naming the disk, and below `${JKB_WARN_FREE_GB:-150}` GB it warns with
#    both numbers. The refusal floor is low on purpose: it is there to prevent the crash, not to fail
#    one build early. The host disk is measured at a FIXED path on the repos mount,
#    `${JKB_HOST_DISK_PATH:-$HOME/repos}`, never at this checkout: a worktree under `~/.cache/jkb-wt`
#    is on the overlay, and measuring it read the VM disk twice. No such directory refuses the build.
#
# 3. A SIZE BUDGET PER POOL, in the container only. cargo never garbage-collects a target directory,
#    and one pool reached 303 GB in about 24 days. Before each build into a pool, its size (`du -sk`,
#    cached 600 s under `${XDG_CACHE_HOME:-$HOME/.cache}/jkb-pools`) is compared with
#    `${JKB_POOL_BUDGET_GB:-40}` GB (a whole number; 0 turns it off, anything else refuses). Over
#    it, and with no other build using the pool, the pool's CONTENTS are removed (never the
#    directory: `~/.cargo/target` is a volume's mount point) and this build starts cold; with
#    another build using it, it warns and builds. A size that cannot be measured warns: the budget
#    is housekeeping, the free-space floor is the guard. A private dir under
#    JKB_ALLOW_PRIVATE_TARGET=1 is never measured or cleaned.
#
#    "Using it" is a reader/writer lock, `flock` on `jkb-pools/<pool>.lock` (outside the pool, so a
#    clean never deletes it), held on fd 8: every wrapper takes it SHARED for its whole run, and its
#    children inherit it, so check.sh and the merge queue hold it across all their cargo calls; a
#    clean takes it EXCLUSIVE and never waits for it. cargo's own lock is not enough: it is held only
#    while cargo runs, so the gaps between one script's cargo calls are open. No `flock` in the
#    container refuses the build. A leftover process that inherited fd 8 keeps the pool from being
#    cleaned; it fails safe, warning each build and naming the lock file (`fuser` finds the holder).
#    The container's `setup.sh` takes the same lock before its `cargo install`.
#
#    NOT PROTECTED: a cargo that does not come through a wrapper takes no pool lock. That is chiefly
#    rust-analyzer's flycheck (`cargo check` into the container's default pool, `~/.cargo/target`),
#    and any bare `cargo`. A clean therefore first takes each of cargo's OWN locks in the pool
#    (`<profile>/.cargo-lock`, `.cargo-build-lock`, `.cargo-artifact-lock`) without waiting, and skips
#    the clean, warning, when one is held. flock is the kernel's, so this sees a cargo in another PID
#    namespace. It covers only a cargo running at that moment: one that starts during the clean can
#    fail on missing files, and a re-run rebuilds them.
#
#    Incremental compilation stays ON. Measured 2026-12-19 in the container (10 cores), into an
#    empty pool: a cold `test.sh --all --no-run` took 141 s and left 9.5 GB with incremental (3.1 GB
#    of it `debug/incremental`), 103 s and 6.2 GB without; but a one-line change in
#    `jkb-core/src/item.rs` rebuilt by `test.sh -p jkb-core --no-run` took a median 3.9 s with it and
#    23.0 s without, 5.9x slower — past the 2x the design allowed. The budget bounds the size either
#    way; incremental only makes a busy pool reach it sooner.
#
#    FAILS CLOSED in the container (a guard that cannot decide refuses, saying why), because the
#    mistake costs a crashed container. A NO-OP outside it: a laptop's or CI's disk is not this
#    rule's subject. The container is recognised by `/.dockerenv`, the same test as jkb's
#    `session::in_container`; `JKB_CONTAINER_MARKER` names another file in its place, for tests.
#    `JKB_ALLOW_PRIVATE_TARGET=1` skips the pool check (never the free-space floor): it guards a
#    mistake, not an adversary.
#
# 4. AFFINITY, in the container only: each pool stays warm for the one checkout that last built in
#    it, and the scripts, not prompts, choose the pool. Measured 2026-12-19 (10 cores, 1.96.1, two
#    clones of one commit, `test.sh --all --no-run` into one pool): a CHECKOUT SWITCH recompiled all
#    321 packages, 126 s, every time, registry crates included; the same checkout again took 0.5 s
#    with nothing changed, 7 s after a one-line `jkb-cli` edit and 28 s after one in `jkb-core`.
#
#    Why a switch is a full build, and why that STAYS: the linker is named by a per-checkout
#    absolute path (`.cargo/config.toml` -> `scripts/link-lld.sh`), which is in every unit's
#    fingerprint. With it made constant, a second checkout reused the first's `libjkb_types` rlib
#    after changing `jkb-types`: cargo's mtime freshness and checkout-independent file names make a
#    shared pool silently STALE. So the per-checkout path is the correctness guard for every case
#    where a pool changes hands (a steal, a share, an explicit choice), and affinity only makes
#    those cases rare.
#
#    THAT GUARD EXISTS ON ONE TRIPLE ONLY. `.cargo/config.toml` names the linker for
#    aarch64-unknown-linux-gnu alone, and the image is built for amd64 too. A build counts as
#    guarded only when the host (`uname`) and every target it builds (`--target`,
#    CARGO_BUILD_TARGET) are that triple AND the checkout's config still names
#    `scripts/link-lld.sh` for it. An UNGUARDED build never reuses another checkout's output: a pool
#    that is not this checkout's own (by its lease: another checkout's, or none) is EMPTIED before
#    the build, which costs nothing a steal does not already cost (every unit rebuilds either way),
#    and a busy pool is never shared: the chooser waits, then refuses; an explicit busy one is
#    refused. Rejected: a per-checkout input that works on every triple (a `--cfg` in RUSTFLAGS
#    keyed on the checkout). It would be sound, but it changes every unit's flags, and whether
#    1.96's cargo puts RUSTFLAGS in the file names (a full copy per checkout in each pool) was not
#    measured; emptying needs no new mechanism, only the budget's existing clean.
#
#    THE CHECKOUT is the one cargo reads `.cargo/config.toml` from, the directory it runs in, and
#    its sources must be that checkout's. So a `--manifest-path` into another checkout (a run
#    request runs from ~/repos/jkb with one into a worktree) moves the build into the manifest's
#    checkout first: the guard `cd`s, in the wrapper's shell, before it reads anything else. A
#    RELATIVE one naming another checkout is refused (after the `cd` it would name another file),
#    and so is a build into a target-pool-<n> from a directory in no checkout.
#
#    The lease: `jkb-pools/target-pool-<n>.lease` (beside the lock, outside the pool), one line,
#    `<epoch> <tab> <checkout> <tab> <branch>`. <checkout> is the physical top level of the
#    checkout cargo runs in (THE CHECKOUT, above); the guard writes it atomically on every build into target-pool-<n>, after the
#    pool's lock and after a clean, which drops it. `~/.cargo/target` carries no lease and is never
#    chosen: it is left to rust-analyzer's flycheck, a bare cargo and setup.sh's `cargo install`,
#    so the operator's editor and the agents' builds no longer evict each other.
#
#    The chooser runs when `JKB_TARGET_POOL` is `auto` (the default) and the target directory is
#    the image's default, `~/.cargo/target`, inherited from CARGO_TARGET_DIR or
#    CARGO_BUILD_TARGET_DIR (not named by `--target-dir` or `--config`). Under `jkb-pools/choose.lock`,
#    held exclusively so two builds starting together never take the same idle pool, over
#    target-pool-1..JKB_TARGET_POOL_SIZE, in this order:
#      1. this checkout's leased pool, even with a build running in it (that build is this
#         checkout's own: this one queues on cargo's lock and finds it warm);
#      2. an idle pool (its lock taken exclusively without waiting, on a descriptor of its own):
#         one with no lease or a lease whose checkout is gone, then one whose lease is older than
#         `${JKB_POOL_LEASE_TTL:-10800}` s, then the least recently used live lease, a steal;
#      3. with every pool busy, it polls every `${JKB_POOL_POLL_SECS:-5}` s, without the chooser's
#         lock, for up to `${JKB_POOL_WAIT_SECS:-300}` s, then shares the pool with the fewest
#         builds running and the oldest lease, warning. A full build is about 126 s, so waiting up
#         to 300 s is not worse than sharing. A GUARDED share is never wrong, only slow; an
#         unguarded build never shares (above).
#    The choice is EXPORTED as CARGO_TARGET_DIR, so cargo, jkb_doctests, the shell suites and every
#    child wrapper (which then sees an explicit pool and does not choose again) build there, and
#    one stderr line says which and why: `build pool: target-pool-2 (warm for this checkout)`,
#    `(free)`, or `(taken from <checkout>, idle 41 min: …)`.
#
#    An EXPLICIT pool is always honoured: a CARGO_TARGET_DIR naming a pool, `--target-dir`,
#    `--config build.target-dir`, `JKB_TARGET_POOL=<n>`, or `JKB_TARGET_POOL=off` (the default dir,
#    unchosen). Its lease is still written, and displacing another checkout's live lease warns,
#    naming it (or, unguarded, empties the pool first). A reader of a build's output after the build (`<pool>/debug/jkb`) asks
#    `jkb_pool_lookup` for this checkout's pool. How many checkouts build at once is the
#    coordinator's to keep at or under the pool count; where each builds is this file's.
#
# 5. PRIORITY, in the container only: a build into a pool runs at niceness 10 and in the idle IO
#    class, so interactive work in the container (the agents' CLIs, jkb clients, rust-analyzer, a
#    terminal) wins when it competes with three pools' builds; at a load average of 15-27 even an
#    indexed `jkb` point lookup took 450-900 ms. `jkb_lower_priority`, called once right after the
#    guard has chosen the pool, renices and ionices this wrapper's own shell (`$$`), so everything it
#    starts afterwards inherits both: cargo, rustc, the linker, the test binaries, jkb_doctests'
#    subshell, check.sh's steps (ui-gate.sh, pnpm, node and Electron included) and any step added
#    later. No call site carries a `nice` prefix. All four must hold, else it does nothing:
#      1. this is the container (`_jkb_in_container`);
#      2. the target directory cargo will use is a pool (`~/.cargo/target` or `target-pool-<n>`);
#      3. no ancestor process runs `scripts/merge-queue.sh` (walked through /proc from $PPID to pid
#         1): a landing keeps normal priority and wins over the pool builds it competes with
#         (land > review > build). The land gate's jail builds into `/var/lib/jkb-land/jkb/target`,
#         not a pool, so condition 2 leaves it alone too; merge-queue.sh and jkb-land-trust are
#         unchanged;
#      4. `JKB_BUILD_PRIORITY` is `low` (the default). `normal` leaves the priority unchanged, for an
#         A/B measurement or if idle IO ever starves a build; any other value refuses the build.
#    It NEVER RAISES a priority: util-linux 2.39's `renice -n` sets an absolute value, and lowering
#    a niceness is refused ("Permission denied", measured in the container setting 5, then 3), so it
#    renices only a shell below 10; one at 15 stays at 15, and a child wrapper already at 10 (check.sh
#    starting build.sh) does nothing. It never fails a build: a missing or refusing renice/ionice is
#    skipped. Silent; `ps -o ni,pid,cmd` and `ionice -p <pid>` show the state.
#    WHAT IT CANNOT DO: `jkb serve` runs on the host, and nice/ionice reorder work inside Docker's VM
#    only. Niced builds still keep every vCPU busy when nothing in the VM wants them, so the host sees
#    the same VM load, and the idle IO class is honoured only against other IO from inside the guest.
#    The lever that frees host CPU is fewer build jobs, not this.

if [ -f "$HOME/.cargo/env" ]; then
    # shellcheck disable=SC1091
    . "$HOME/.cargo/env"
fi

# The pool's functions live in cargo-pool.sh, definitions only, so merge-queue.sh can call the same
# guard without this file's `exit`.
# shellcheck source=scripts/cargo-pool.sh
. "$(dirname "${BASH_SOURCE[0]}")/cargo-pool.sh" || {
    echo "refusing to build: cannot read $(dirname "${BASH_SOURCE[0]}")/cargo-pool.sh, which holds the build pool's guard" >&2
    exit 2
}

# jkb_trace_cargo <cargo args…> — `cargo <args>`, its exit status returned, its output passed through
# cargo-pool.sh's trace filter (_jkb_trace_filter) unchanged. Plain cargo when tracing is off or this
# bash has no $EPOCHREALTIME. With a terminal on stderr and no CARGO_TERM_COLOR, colour stays on.
# Defined here, after the toolchain, for jkb_doctests' reason: cargo-pool.sh runs no cargo.
#
# THE ORDER IS CARGO'S. Two filters, one per stream, each wrote its own stream in order but nothing
# kept the two in step: under `2>&1`, at load, 15 of 30 `test result` lines came out under the wrong
# `Running` header (review), which breaks test-count.sh and points a reader at the wrong binary. So
# when stdout and stderr are one file, cargo's two streams are merged where cargo writes them and pass
# through ONE filter; when they are two, stdout is never touched and only stderr is filtered (each
# binary then timed from its `Running` line to the next, without its counts).
jkb_trace_cargo() {
    if [ -z "${_JKB_TRACE_ACTIVE:-}" ] || [ -z "${EPOCHREALTIME:-}" ]; then
        cargo "$@"
        return
    fi
    if [ -t 2 ] && [ -z "${CARGO_TERM_COLOR:-}" ]; then
        export CARGO_TERM_COLOR=always
    fi
    local ev="$_JKB_TRACE_TMP/events" rcf="$_JKB_TRACE_TMP/rc.$RANDOM" rc
    rm -f "$rcf"
    if [ /dev/stdout -ef /dev/stderr ]; then
        { cargo "$@" 2>&1; printf '%s' "$?" >"$rcf"; } | _jkb_trace_filter both "$ev"
    else
        { { cargo "$@" 2>&1 1>&3 3>&-; printf '%s' "$?" >"$rcf"; } | _jkb_trace_filter err "$ev" >&2; } 3>&1
    fi
    printf 'exit %s\n' "$(_jkb_trace_now_ms)" >>"$ev" 2>/dev/null || true
    rc="$(cat "$rcf" 2>/dev/null)" || rc=""
    rm -f "$rcf" 2>/dev/null || true
    _jkb_is_count "$rc" || rc=1
    return "$rc"
}

# jkb_doctests [cargo test args…] — `cargo test --doc <args>`, in a target directory no other build
# writes to while the doctests run. Every script that runs doctests comes here: check.sh's doctest
# step, test.sh's whole-suite default, which is what the merge queue runs, and test.sh given `--doc`.
# test.sh with any other arguments runs no doctest at all (it adds `--all-targets` unless the
# arguments already select targets), because a plain `cargo test -p <crate>` runs that crate's
# doctests in the shared pool, outside this lock. Defined here, after
# the toolchain, rather than in cargo-pool.sh, which the merge queue sources and which runs no cargo.
#
# WHY DOCTESTS ARE THE ONE RACE. cargo holds its build lock (`<profile>/.cargo-lock`) while it
# compiles and RELEASES it before running anything: measured 2026-12-19 in the container, a `cargo
# test --all --doc` into target-pool-1 held it for the first 161 s, the whole compile, and not after.
# A test binary is linked, so another build replacing the rlibs under a running one changes nothing.
# A doctest is not: rustdoc compiles each one when it RUNS, against `--extern` rlibs in `deps/` whose
# file names do not depend on which checkout built them, and a second checkout's build into the same
# pool recompiles every unit (all 297, registry crates included, in that measurement) into those
# same names. It takes cargo's lock the moment the first one's compile ends and rewrites the rlibs
# under its doctests, which then fail with `can't find crate for jkb_types` or `extern location for
# serde_json does not exist`: red for a reason that is not in the tree. Two checkouts running
# `cargo test --all --doc` twice each, at once, into one pool: 3 of the 4 runs failed so. It ejected
# merge-queue landings, whose test.sh ran `cargo test --all`, doctests included.
#
# The same race has a second symptom: a rustdoc internal compiler error. On 2026-12-18 a full gate
# in target-pool-2 failed jkb-api's doctests with `can't find crate for jkb_core`, and jkb-core's
# doctests, run alone with `./scripts/test.sh -p jkb-core` (alone, but in the shared pool, which
# other checkouts were building into), hit an ICE on the base64 imports in design/{tree,mod}.rs.
# Measured 2026-12-21 on rustc 1.96.1, with no other cargo, rustc or rustdoc process running
# (pgrep): `./scripts/test.sh -p jkb-core --doc` and `-p jkb-api --doc` both exit 0 in that pool,
# design/ included. Neither crate has a doctest (`running 0 tests`), so the ICE came from rustdoc
# loading the crate's dependencies' metadata, base64's being the first extern those files resolve; a
# metadata file torn by another build's rewrite surfaces as a decoder panic, not as `can't find
# crate`. That it is the race and not a toolchain bug is inferred from it not reproducing alone; it
# was not reproduced under contention. Nothing is pinned or worked around in design/.
#
# So in the container, a build into a pool runs its doctests in `<pool>/doctests`, a directory only
# this function builds into, under an EXCLUSIVE lock on `jkb-pools/<pool>.doctests.lock` held from
# before the compile until the last doctest exits. Two runs of it queue on that lock; nothing else
# touches the directory. Not a retry: a retry re-rolls the race and hides it. The directory is inside
# the pool, so the pool's budget counts it and a clean removes it with the rest.
#
# Outside the container, and for a private target directory (JKB_ALLOW_PRIVATE_TARGET=1), nothing
# else builds into the target directory and this is plain `cargo test --doc`. The caller has passed
# jkb_target_guard (it holds the pool's lock shared on fd 8). <args> must not name a target
# directory: the doctests' own is chosen here.
jkb_doctests() {
    local dir real pool="" p lock
    if _jkb_in_container && dir="$(_jkb_target_dir)" && real="$(_jkb_physical "$dir")"; then
        while IFS= read -r p; do
            [ -n "$p" ] && [ "$real" = "$p" ] && pool="$p"
        done <<EOF
$(_jkb_pools)
EOF
    fi
    if [ -z "$pool" ]; then
        jkb_trace_cargo test --doc "$@"
        return
    fi
    lock="$(_jkb_pool_state_dir)/${pool##*/}.doctests.lock"
    mkdir -p "${lock%/*}" 2>/dev/null || {
        echo "jkb_doctests: cannot create ${lock%/*} for the doctests' lock" >&2
        return 2
    }
    (
        flock -n -x 7 || {
            echo "   waiting for another run's doctests in $pool (lock $lock)"
            flock -x 7
        } || {
            echo "jkb_doctests: could not take the doctests' lock $lock" >&2
            exit 2
        }
        echo "   doctests build into $pool/doctests, under $lock"
        CARGO_TARGET_DIR="$pool/doctests" jkb_trace_cargo test --doc "$@"
    ) 7>>"$lock"
}

# AGENT TRACING (cargo-pool.sh's last section): the span opens BEFORE the guard, so its lock wait and
# any budget clean fall inside it, and is marked with the pool after. Fail-open: neither can stop the
# build.
jkb_trace_begin "$@" || true
jkb_target_guard "$@" || exit 2
jkb_lower_priority "$@" || exit 2
jkb_trace_mark || true
