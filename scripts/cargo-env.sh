# Sourced, never run, by every cargo wrapper under scripts/ (build, test, clippy, fix, check,
# test-count), with the wrapper's own arguments:
#
#   source "$(dirname "$0")/cargo-env.sh" "$@"
#
# It does three things, so no wrapper has to remember any of them:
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

jkb_target_guard "$@" || exit 2
