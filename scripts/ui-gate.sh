#!/usr/bin/env bash
# The ui half of the gate, defined once: install (on an export), type-check and build, then every ui/
# test, with the Electron smokes REQUIRED where the caller asks (the "landing gate runs the Electron
# smoke tests" design). check.sh calls it in the checkout; the merge queue calls it on an export of
# exactly the commit it gates; CI runs the same smokes in its ui job.
#
#   ./scripts/ui-gate.sh [--export <dir>]
#
# From the environment:
#   JKB_REQUIRE_ELECTRON_SMOKE=1  the smokes must run, as the land gate and CI run them: anything that
#                                 would skip them, or run them with Chromium's sandbox off, is a
#                                 refusal here (exit 3, "cannot run here") before anything is
#                                 installed, and a failing test inside
#   JKB_UI_SMOKE_REQUIRED=1       the smokes must run (check.sh, where the image's Electron is
#                                 present): a skip is a failing test, as above, but none of the land
#                                 gate's preflight applies (no pnpm version pin, and the sandbox may
#                                 be off)
#   JKB_BIN                       the jkb the wire test measures against (then required)
#   JKB_SMOKE_SHOTS               where the smokes put their screenshots (unset: none)
#   JKB_UI_DISPLAY=1              start a display even when the smokes are not required
#   JKB_ELECTRON_BINARY           the image's Electron (root-owned, checksum-pinned at image build)
#   JKB_UI_LOGS                   a directory beside the caller's log for what a failed run needs:
#                                 crash-dumps/ (emptied first), memory.log, test.log (what `pnpm run
#                                 test` printed) and electron-smokes (the smokes' one summary line)
#                                 (unset: the memory samples and the test log go to temporary files,
#                                 and the smokes' crash dumps to the harness's own directory under
#                                 the temp directory)
#   JKB_UI_GATE_PROBE_SECS        the bound on `pnpm --version` (default 30; the tests shorten it)
#   npm_config_nodedir            the headers node-gyp builds node-pty against. Set (either case):
#                                 used as is; unset: the running node's prefix when it ships headers
#
# Exit codes: 0 green; 1 a build or test failed (the candidate's to fix); 3 cannot run here — no
# pnpm or the wrong one, no Electron or the wrong one, no display — which the merge queue reports as a
# stall (exit 8), never an eject: the implementer has nothing to fix.
#
# THE DISPLAY IS STARTED HERE, NOT BY xvfb-run. In the land runner's jail /tmp is private, so
# `xvfb-run -a`'s lock-file search always picks the same number, while the X server's abstract socket
# lives in the NETWORK namespace the jail shares with the container: two gates would collide.
# `Xvfb -displayfd` reports a number it actually bound, `-nolisten tcp` keeps it off the network, and
# a trap stops it on every exit path.
#
# WHERE UNIX SOCKETS ARE REFUSED, AND ONLY LOOPBACK IS UP, THE DISPLAY IS ON TCP, WITH A COOKIE.
# Measured 2026-12-24 in the agent sandbox: its seccomp filter refuses socket(AF_UNIX), so that Xvfb
# exits with "Cannot establish any listening sockets", while `-listen tcp -nolisten unix -nolisten
# local` binds. Xvfb has no option to bind one address: it listens on port 6000+<n> of EVERY address
# (0.0.0.0 and ::). So the gate tries TCP only when the first Xvfb exited without reporting a number
# AND no interface but a loopback one is up in this process's network namespace, which is what the
# agent sandbox gives each command (only `lo`); then every address Xvfb binds is a loopback one, and
# nothing outside the command can reach it. Anywhere else (an interface is up, or it cannot be told)
# it stays exit 3. The interfaces are asked of the kernel through netlink (`ip -o link show up`), never
# /sys/class/net: sysfs shows the namespace it was mounted in, and measured in the agent sandbox it
# listed the container's eth0 as up while `ip` listed only lo. The display has a fresh MIT-MAGIC-COOKIE
# (xauth, in a private directory the exit trap removes) and is DISPLAY=127.0.0.1:<n>; the cookie keeps
# out anything inside the namespace that does not hold it. The fallback is keyed on what Xvfb and the
# kernel said, never on an environment variable: where unix sockets work (the land jail, CI, a
# container shell) nothing changes, and the jail's TCP collision above never arises.
#
# CHROMIUM'S SANDBOX IS TURNED OFF ONLY WHERE THE SMOKES ARE NOT REQUIRED. Measured 2026-12-24 in the
# agent sandbox: with no user namespaces (/proc/sys/user/max_user_namespaces is 0) and a chrome-sandbox
# that is not setuid root, every Electron launch dies of SIGTRAP (exit 133) in setuid_sandbox_host.
# Where the smokes are not required (the fast tier), the gate then sets ELECTRON_DISABLE_SANDBOX=1 and
# says so; where they are (the land gate, CI) it refuses (exit 3, a stall) and never runs them with
# the sandbox off. The harness cannot tell the two apart, which is why the decision is here.
#
# WHAT A CRASH NEEDS IS KEPT. Measured 2026-12-21 in the merge queue: a smoke's renderer and another
# smoke's Electron main process both died of SIGTRAP, Chromium's deliberate crash (a CHECK failure, or
# an allocator out of memory), and nothing printed said which. So while the tests run, the free
# memory, /dev/shm's use and the cgroup's charge are sampled every 2 s into memory.log, and the lowest
# and highest are printed after; and the smokes keep their crash dumps (uploads off) in crash-dumps/,
# listed after. Both beside the caller's log (JKB_UI_LOGS), so they outlive the export.
#
# NODE-GYP BUILDS AGAINST THE RUNNING NODE'S OWN HEADERS, NEVER A DOWNLOAD. Where node-pty ships no
# prebuild (Linux), its install script compiles with node-gyp, which fetches Node's headers from
# nodejs.org unless npm_config_nodedir names local ones. Measured 2026-12-24 in the dev container
# (Node v22.23.4 at /usr/bin/node, pnpm 11.17.0): with the store's side-effects cache missed
# (pnpm_config_side_effects_cache=false), the install failed with `gyp http GET
# https://nodejs.org/...-headers.tar.gz` and `Request was cancelled.`, the sandbox denying
# nodejs.org; with npm_config_nodedir=/usr it built pty.node. A fresh store, a node-pty bump or a
# Node bump misses that cache. So the gate points node-gyp at the prefix of the node on PATH (the one
# pnpm runs under, so the headers match the Node compiled for), when that prefix holds
# include/node/node_version.h. A caller's own setting always wins (the land runner's jail sets /usr);
# with no node or no headers nothing is set (macOS uses node-pty's prebuilds, and CI reaches
# nodejs.org).
set -uo pipefail

# THE CALLER'S REPOSITORY SELECTION, DROPPED BEFORE ANY GIT RUNS (as merge-queue.sh does, and for the
# same reason): `git archive` below must read the repository this script sits in, never one an
# exported GIT_DIR or GIT_WORK_TREE names. The six names are `gitrepo::REPO_SELECTION_VARS`.
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR \
      GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES

here="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=scripts/lib.sh
. "$here/lib.sh"

EXPORT=""
while [ $# -gt 0 ]; do
    case "$1" in
        --export) EXPORT="${2:?--export takes a directory}"; shift 2 ;;
        *) echo "ui-gate: unknown argument $1" >&2; exit 64 ;;
    esac
done

REQUIRE="${JKB_REQUIRE_ELECTRON_SMOKE:-}"
cannot() { echo "ui-gate: cannot run here: $*"; exit 3; }

repo="$(cd "$here/.." && pwd)"
ui="$repo/ui"
if [ -n "$EXPORT" ]; then
    # An export of exactly the commit being gated: never the checkout's own node_modules, which on the
    # repos bind are the host's install, and never untracked files the worktree last held.
    rm -rf "$EXPORT" && mkdir -p "$EXPORT" || cannot "could not empty $EXPORT"
    git -C "$repo" archive HEAD | tar -x -C "$EXPORT" || cannot "could not export HEAD into $EXPORT"
    ui="$EXPORT/ui"
    trap 'rm -rf "$EXPORT"' EXIT
fi
[ -d "$ui" ] || cannot "there is no ui/ in $repo"

# The versions this commit asks for: pnpm from ui/package.json's packageManager, Electron from the
# lockfile.
want_pnpm="$(sed -n 's/^[[:space:]]*"packageManager": "pnpm@\([0-9.]*\)".*/\1/p' "$ui/package.json")"
want_electron="$(awk '/^  electron@[0-9]/{sub(/^  electron@/,""); sub(/:.*$/,""); print; exit}' "$ui/pnpm-lock.yaml")"

# EVERY pnpm THE GATE RUNS goes through gate_pnpm, which can neither download nor ask. With the
# `pnpm` on PATH being corepack's shim, a pnpm version that is not already in corepack's cache is
# fetched from the registry, and where the egress firewall DROPS that fetch (the dev container) it
# hung until the land runner's 90-minute timeout (measured 2026-12-21: from the repo root, which has
# no packageManager, corepack asked for the latest pnpm, 12.30.1). COREPACK_ENABLE_NETWORK=0 makes that
# an immediate failure instead, COREPACK_ENABLE_DOWNLOAD_PROMPT=0 and stdin from /dev/null leave
# nothing to answer, and CI=true is pnpm's own setting for "nobody is there": without it a modules
# directory pnpm must recreate (an install, or the install `pnpm run` does first when node_modules is
# stale) aborts with ERR_PNPM_ABORTED_REMOVE_MODULES_DIR_NO_TTY (seen 2026-12-20). pnpm 11 does not
# read confirmModulesPurge from the environment (measured on 11.17.0), so CI=true is the setting that
# reaches every pnpm, the nested `pnpm -r` ones included. CI's ui job runs with CI=true already.
gate_pnpm() {
    COREPACK_ENABLE_NETWORK=0 COREPACK_ENABLE_DOWNLOAD_PROMPT=0 CI=true pnpm "$@" </dev/null
}

# pnpm_version -- the pnpm this checkout's ui/ gets, asked FROM ui/, where packageManager pins it
# (asked anywhere else, corepack answers for some other version, and fetches it), and bounded, so a
# pnpm that does not answer is named rather than waited on. Sets have_pnpm; on failure, exits 3.
probe_secs="${JKB_UI_GATE_PROBE_SECS:-30}"
pnpm_version() {
    local err rc
    err="$(mktemp "${TMPDIR:-/tmp}/ui-gate-pnpm.XXXXXX")" || cannot "could not make a temporary file"
    if command -v timeout >/dev/null 2>&1; then
        have_pnpm="$(cd "$ui" && timeout "$probe_secs" env COREPACK_ENABLE_NETWORK=0 \
            COREPACK_ENABLE_DOWNLOAD_PROMPT=0 CI=true pnpm --version </dev/null 2>"$err")"
    else
        # No timeout(1) (a Mac without coreutils): the network is still off, so it cannot hang there.
        have_pnpm="$(cd "$ui" && gate_pnpm --version 2>"$err")"
    fi
    rc=$?
    local why; why="$(head -n 3 "$err")"; rm -f "$err"
    [ "$rc" = 124 ] && cannot "\`pnpm --version\` in $ui did not answer within ${probe_secs} s (ui/package.json asks for pnpm $want_pnpm)"
    [ "$rc" = 0 ] || cannot "\`pnpm --version\` in $ui failed (exit $rc), and the gate never downloads one (ui/package.json asks for pnpm $want_pnpm): ${why:-no output}"
}

# node_headers_onto_env -- export npm_config_nodedir as the prefix of the node on PATH (symlinks
# resolved), when that prefix ships Node's headers, and say so; leave a caller's setting (either
# spelling) alone. Before the first pnpm, so every pnpm the gate runs inherits it.
node_headers_onto_env() {
    if [ -n "${npm_config_nodedir:-}" ] || [ -n "${NPM_CONFIG_NODEDIR:-}" ]; then return 0; fi
    local node real prefix
    node="$(command -v node 2>/dev/null)" || return 0
    [ -n "$node" ] || return 0
    real="$(readlink -f "$node" 2>/dev/null)" || real=""
    [ -n "$real" ] || real="$node"
    prefix="$(dirname "$(dirname "$real")")"
    [ -f "$prefix/include/node/node_version.h" ] || return 0
    export npm_config_nodedir="$prefix"
    echo "ui-gate: node-gyp builds against the headers in $prefix (npm_config_nodedir), never a download"
}
node_headers_onto_env

# chromium_sandbox_possible [<electron>] -- whether Chromium's sandbox can start here: always off
# Linux (macOS's is the system's own), and on Linux when an unprivileged user namespace can be made
# (`unshare --user`), or when <electron>'s chrome-sandbox is setuid root. When it cannot, sets
# sandbox_why to what was found.
sandbox_why=""
chromium_sandbox_possible() {
    [ "$(uname -s)" = Linux ] || return 0
    unshare --user true >/dev/null 2>&1 && return 0
    local helper=""
    [ -n "${1:-}" ] && helper="$(dirname "$1")/chrome-sandbox"
    if [ -n "$helper" ] && [ -u "$helper" ] && [ -n "$(find "$helper" -maxdepth 0 -user 0 2>/dev/null)" ]; then
        return 0
    fi
    if [ -z "$helper" ]; then
        sandbox_why="no user namespaces; no Electron named to find its chrome-sandbox"
    elif [ -e "$helper" ]; then
        sandbox_why="no user namespaces; chrome-sandbox not setuid root"
    else
        sandbox_why="no user namespaces; no chrome-sandbox beside $1"
    fi
    return 1
}

if [ "$REQUIRE" = 1 ]; then
    pnpm_onto_path || cannot "no pnpm (ui/package.json asks for pnpm $want_pnpm)"
    pnpm_version
    [ "$have_pnpm" = "$want_pnpm" ] \
        || cannot "pnpm is $have_pnpm here and ui/package.json asks for $want_pnpm: rebuild the container from the kit"
    bin="${JKB_ELECTRON_BINARY:-}"
    [ -n "$bin" ] && [ -x "$bin" ] \
        || cannot "no Electron: JKB_ELECTRON_BINARY is [${bin}], not an executable (the image provides it)"
    have_electron="$(cat "$(dirname "$bin")/version" 2>/dev/null)"
    have_electron="${have_electron#v}"
    [ "$have_electron" = "$want_electron" ] \
        || cannot "the image's Electron is ${have_electron:-unknown} and the lockfile's is $want_electron: rebuild the container from the kit"
    # Required, the smokes run with Chromium's sandbox on or not at all: a caller's switch is dropped.
    unset ELECTRON_DISABLE_SANDBOX
    chromium_sandbox_possible "$bin" \
        || cannot "Chromium's sandbox cannot start here ($sandbox_why), and where the smokes are required they never run with it off"
fi

# Not required, a sandbox that cannot start is turned off, and said: the smokes still run.
if [ "$REQUIRE" != 1 ] && ! chromium_sandbox_possible "${JKB_ELECTRON_BINARY:-}"; then
    export ELECTRON_DISABLE_SANDBOX=1
    echo "ui-gate: Chromium's sandbox cannot start here ($sandbox_why): the smokes run with it off; the land gate and CI run them sandboxed"
fi

XVFB_PID=""
CHILD=""
MEM_PID=""
MEM_TMP=""
TEST_TMP=""
X_TMP=""
stop_display() { [ -n "$XVFB_PID" ] && kill "$XVFB_PID" 2>/dev/null; XVFB_PID=""; }
stop_sampler() { [ -n "$MEM_PID" ] && kill "$MEM_PID" 2>/dev/null; MEM_PID=""; }
# A signal stops the step that is running and the display with it: bash runs a trap only once the
# foreground command returns, so every step runs in the background and is waited for (`step`), which a
# signal interrupts.
trap 'stop_sampler; stop_display; [ -n "$MEM_TMP" ] && rm -f "$MEM_TMP"; [ -n "$TEST_TMP" ] && rm -f "$TEST_TMP"; [ -n "$X_TMP" ] && rm -rf "$X_TMP"; [ -n "$EXPORT" ] && rm -rf "$EXPORT"; true' EXIT
trap '[ -n "$CHILD" ] && kill "$CHILD" 2>/dev/null; exit 143' TERM
trap '[ -n "$CHILD" ] && kill "$CHILD" 2>/dev/null; exit 130' INT
step() { "$@" & CHILD=$!; wait "$CHILD"; local rc=$?; CHILD=""; return "$rc"; }

# xvfb_try <log> <arg>… -- start Xvfb with <arg>… (its stderr to <log>), and set num to the display
# number it reports, waited for at most 10 s, or until it exits without one. Returns 1 with num
# empty when it reported none; XVFB_PID is then still running only if it is alive but silent.
xvfb_try() {
    local log="$1" fifo i=0
    shift
    num=""
    fifo="$(mktemp -u "${TMPDIR:-/tmp}/ui-gate-display.XXXXXX")"
    mkfifo "$fifo" || cannot "could not make a pipe for Xvfb's display number"
    # The pipe is opened read-write HERE, before Xvfb starts, and Xvfb gets that descriptor, never the
    # path: a child opening the path could lose the race with the `rm` below and create a plain file
    # in its place (seen once in the full gate, as a display that never reported). Read-write, too,
    # so the read cannot block for ever on an Xvfb that died first.
    exec 8<>"$fifo"; rm -f "$fifo"
    # -noreset: by default Xvfb resets when its last client disconnects, and the reset closes every
    # connection still in its setup handshake, so an Electron starting as another quits dies with
    # "Missing X server or $DISPLAY". Measured on another repo's gate (2026-12-27): 1 in 570 suite
    # launches failed by default, 0 in 684 with -noreset; a raw-socket probe lost 23/900 vs 0/900.
    Xvfb -displayfd 9 -noreset "$@" -screen 0 1600x1000x24 9>&8 8<&- >/dev/null 2>"$log" &
    XVFB_PID=$!
    while [ "$i" -lt 50 ]; do
        read -r -t 0.2 num <&8 && break
        num=""
        if ! kill -0 "$XVFB_PID" 2>/dev/null; then
            # Gone: whatever it wrote before it went is still in the pipe.
            read -r -t 0.2 num <&8 || num=""
            break
        fi
        i=$((i + 1))
    done
    exec 8<&-
    [ -n "$num" ]
}
# only_loopback_up -- whether no interface but a loopback one is up in this process's own network
# namespace, asked of the kernel through netlink (`ip -o link show up`; /sys/class/net shows the
# namespace sysfs was mounted in, which in the agent sandbox is not this one). When some other one is
# up, or it cannot be told, returns 1 with net_why saying which.
net_why=""
only_loopback_up() {
    local links others
    if ! command -v ip >/dev/null 2>&1; then
        net_why="there is no ip(8) to tell which interfaces are up"
        return 1
    fi
    if ! links="$(ip -o link show up 2>/dev/null)"; then
        net_why="\`ip -o link show up\` failed"
        return 1
    fi
    # `<n>: <name>[@<peer>]: <FLAGS> …`, one line per interface that is up.
    others="$(awk -F': ' 'NF >= 3 && $3 !~ /^<([^>]*,)?LOOPBACK[,>]/ { sub(/@.*/, "", $2); printf "%s%s", (n++ ? ", " : ""), $2 }' <<<"$links")"
    if [ -n "$others" ]; then
        net_why="an interface other than loopback is up ($others), and Xvfb's TCP listener binds every address"
        return 1
    fi
    return 0
}
# The last three lines of <file>, on one line.
log_tail() { awk '{ l[NR] = $0 } END { s = NR > 3 ? NR - 2 : 1; for (i = s; i <= NR; i++) printf "%s%s", (i > s ? " | " : ""), l[i] }' "$1" 2>/dev/null; }

if [ "$(uname -s)" = Linux ] && [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ] \
   && { [ "$REQUIRE" = 1 ] || [ "${JKB_UI_DISPLAY:-}" = 1 ] || [ "${JKB_UI_SMOKE_REQUIRED:-}" = 1 ]; }; then
    command -v Xvfb >/dev/null 2>&1 || cannot "no display: DISPLAY is unset and there is no Xvfb"
    X_TMP="$(mktemp -d "${TMPDIR:-/tmp}/ui-gate-x.XXXXXX")" || cannot "could not make a directory for the display"
    if xvfb_try "$X_TMP/unix.log" -nolisten tcp; then
        export DISPLAY=":$num"
    else
        kill -0 "$XVFB_PID" 2>/dev/null && cannot "no display: Xvfb reported no display within 10 s"
        XVFB_PID=""
        unix_why="$(log_tail "$X_TMP/unix.log")"
        only_loopback_up \
            || cannot "no display: Xvfb on a unix socket exited without a display (${unix_why:-no output}), and a TCP display is taken only where nothing but loopback is up: $net_why"
        command -v xauth >/dev/null 2>&1 \
            || cannot "no display: Xvfb on a unix socket exited without a display (${unix_why:-no output}), and there is no xauth to make the cookie a display on 127.0.0.1 needs"
        key="$(od -An -N16 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n')"
        [ "${#key}" = 32 ] || cannot "no display: could not read a cookie from /dev/urandom"
        cookie="$X_TMP/cookie"
        # The server takes every cookie in its -auth file, whatever display it names; the client looks
        # its display's up, so that entry is added once the number is known.
        xauth -q -f "$cookie" add :0 . "$key" >/dev/null 2>&1 || cannot "no display: xauth could not write $cookie"
        if ! xvfb_try "$X_TMP/tcp.log" -auth "$cookie" -listen tcp -nolisten unix -nolisten local; then
            cannot "no display: Xvfb on a unix socket exited without a display (${unix_why:-no output}), and Xvfb on 127.0.0.1 reported none either ($(log_tail "$X_TMP/tcp.log" | grep . || echo "no output"))"
        fi
        xauth -q -f "$cookie" add ":$num" . "$key" >/dev/null 2>&1 || cannot "no display: xauth could not add display $num to $cookie"
        export DISPLAY="127.0.0.1:$num" XAUTHORITY="$cookie"
        echo "ui-gate: display: unix sockets refused here and only loopback is up; Xvfb on TCP port $((6000 + num)) of every address, all loopback, as DISPLAY=127.0.0.1:$num, cookie-authenticated"
    fi
fi

cd "$ui" || cannot "cannot enter $ui"
pnpm_onto_path || { echo "ui-gate: pnpm not found"; exit 3; }
# Not required, the version is not checked, but a pnpm that cannot run here at all is still a refusal.
[ "$REQUIRE" = 1 ] || pnpm_version
if [ -n "$EXPORT" ]; then
    ELECTRON_SKIP_BINARY_DOWNLOAD=1 step gate_pnpm install --frozen-lockfile || exit 1
fi
step gate_pnpm run build || exit 1
# What the node tests see: required where the caller requires the smokes, as the land gate, or asks
# only that they run (JKB_UI_SMOKE_REQUIRED), which turns a skip into a failing test and nothing more.
smoke_require="$REQUIRE"
[ "${JKB_UI_SMOKE_REQUIRED:-}" = 1 ] && smoke_require=1
export JKB_REQUIRE_ELECTRON_SMOKE="$smoke_require"
[ -n "$smoke_require" ] || unset JKB_REQUIRE_ELECTRON_SMOKE
if [ -n "${JKB_BIN:-}" ]; then
    export JKB_REQUIRE_WIRE=1
fi

# The memory samples: one line every 2 s, `time MemAvailable-kB shm-used-kB cgroup-bytes` (`-` for
# what this machine does not have). Linux only: without /proc/meminfo there is nothing to sample.
sample_memory() {
    echo "# every 2 s: time (UTC), MemAvailable kB, /dev/shm used kB, cgroup memory.current bytes; MemTotal $(awk '/^MemTotal:/{print $2}' /proc/meminfo) kB"
    while :; do
        printf '%s %s %s %s\n' "$(date -u +%H:%M:%S)" \
            "$(awk '/^MemAvailable:/{print $2}' /proc/meminfo)" \
            "$(df -Pk /dev/shm 2>/dev/null | awk 'NR==2{print $3}' | grep . || echo -)" \
            "$(cat /sys/fs/cgroup/memory.current 2>/dev/null || echo -)"
        sleep 2
    done
}
# The lowest free memory and the highest /dev/shm and cgroup use in the samples `$1`, on one line.
memory_summary() {
    awk -v f="$1" '
        /^#/ { next }
        { n++ }
        n == 1 || $2 < low { low = $2; at = $1 }
        $3 != "-" && $3 > shm { shm = $3; shm_at = $1 }
        $4 != "-" && $4 > cg { cg = $4; cg_at = $1 }
        END {
            if (n == 0) exit
            printf "ui-gate: memory: lowest MemAvailable %d MiB at %s", low / 1024, at
            if (shm_at != "") printf ", /dev/shm peak %d MiB at %s", shm / 1024, shm_at
            if (cg_at != "") printf ", cgroup peak %d MiB at %s", cg / 1048576, cg_at
            printf " (%d samples in %s)\n", n, f
        }' "$1"
}

LOGS_DIR="${JKB_UI_LOGS:-}"
MEMLOG=""
TESTLOG=""
SMOKES_FILE=""
if [ -n "$LOGS_DIR" ]; then
    { mkdir -p "$LOGS_DIR" && rm -rf "$LOGS_DIR/crash-dumps" && mkdir -p "$LOGS_DIR/crash-dumps"; } \
        || cannot "could not make $LOGS_DIR/crash-dumps"
    export JKB_SMOKE_CRASH_DUMPS="$LOGS_DIR/crash-dumps"
    MEMLOG="$LOGS_DIR/memory.log"
    TESTLOG="$LOGS_DIR/test.log"
    SMOKES_FILE="$LOGS_DIR/electron-smokes"
    rm -f "$SMOKES_FILE"
else
    TEST_TMP="$(mktemp)" || cannot "could not make a temporary file"
    TESTLOG="$TEST_TMP"
    SMOKES_FILE=""
fi
if [ -r /proc/meminfo ]; then
    if [ -z "$MEMLOG" ]; then
        MEM_TMP="$(mktemp)" && MEMLOG="$MEM_TMP"
    fi
    if [ -n "$MEMLOG" ]; then
        sample_memory >"$MEMLOG" 2>/dev/null &
        MEM_PID=$!
    fi
fi

# The tests' output is streamed as ever, and kept, so the smokes' summary below can say whether they ran.
run_tests() { gate_pnpm run test | tee "$TESTLOG"; }
step run_tests
rc=$?
stop_sampler

# THE SMOKES' ONE LINE: whether they ran, or why not. A skip says so (`# Electron smoke skipped:`),
# and so does a smoke refused where it is required (a failing test, "cannot run here: …"); the first
# reason given is the one named. "ran" rests only on positive evidence: each smoke file that can run
# prints `# Electron smoke running: <file>` (electron-harness.mjs), and those are counted. None, and
# no skip, is "not reached": `pnpm -r` stops at the first package that fails, before @jkb/app's tests.
# "Chromium sandbox off" whenever ELECTRON_DISABLE_SANDBOX is in the tests' environment, whoever set it.
smokes_line() {
    local why n started off=""
    why="$(sed -n -e 's/.*# Electron smoke skipped: //p' -e 's/.*the Electron smoke cannot run here: //p' "$TESTLOG" 2>/dev/null \
        | head -n 1 | sed "s/[\"']*\$//")"
    if [ -n "$why" ]; then
        echo "ui-gate: Electron smokes: SKIPPED: $why"
        return
    fi
    n="$(find "$ui/app/test" -maxdepth 1 -name '*smoke.test.mjs' 2>/dev/null | grep -c .)"
    started="$(grep -o 'Electron smoke running: [^ "'"'"']*smoke\.test\.mjs' "$TESTLOG" 2>/dev/null | sort -u | grep -c .)"
    [ -n "${ELECTRON_DISABLE_SANDBOX+set}" ] && off=", Chromium sandbox off"
    if [ "$started" -gt 0 ] && [ "$started" -lt "$n" ]; then
        echo "ui-gate: Electron smokes: ran ($started of $n files$off)"
    elif [ "$started" -gt 0 ]; then
        echo "ui-gate: Electron smokes: ran ($started files$off)"
    elif [ "$n" -eq 0 ]; then
        echo "ui-gate: Electron smokes: SKIPPED: there are none (no *smoke.test.mjs in ui/app/test)"
    elif [ "$rc" -ne 0 ]; then
        echo "ui-gate: Electron smokes: SKIPPED: not reached (an earlier package failed)"
    else
        echo "ui-gate: Electron smokes: SKIPPED: no smoke file said it started"
    fi
}
smokes="$(smokes_line)"
echo "$smokes"
if [ -n "$SMOKES_FILE" ]; then
    printf '%s\n' "$smokes" >"$SMOKES_FILE" || echo "ui-gate: could not write $SMOKES_FILE"
fi
if [ -n "$MEMLOG" ] && [ -s "$MEMLOG" ]; then
    memory_summary "$MEMLOG"
fi
if [ -n "${JKB_SMOKE_CRASH_DUMPS:-}" ]; then
    dumps="$(find "$JKB_SMOKE_CRASH_DUMPS" -type f -name '*.dmp' 2>/dev/null | sort)"
    if [ -n "$dumps" ]; then
        echo "ui-gate: crash dumps: $(grep -c . <<<"$dumps") in $JKB_SMOKE_CRASH_DUMPS"
        sed 's/^/ui-gate:   /' <<<"$dumps"
    else
        echo "ui-gate: crash dumps: none in $JKB_SMOKE_CRASH_DUMPS"
    fi
fi
[ "$rc" -eq 0 ] || exit 1
exit 0
