#!/usr/bin/env bash
# fast-tier-paths: scripts/ui-gate.sh
# scripts/ui-gate.sh: where the Electron smokes are REQUIRED, a missing display, a missing or
# mismatched Electron and a mismatched pnpm are refusals (exit 3, "cannot run here") before anything
# is installed, never a silent skip; where they are not required nothing changes. The display it
# starts itself (`Xvfb -displayfd`, over loopback TCP with a cookie where unix sockets are refused) is
# gone after every exit, the cookie with it. Chromium's sandbox is turned off only where the smokes
# are not required, and one line says whether the smokes ran. pnpm is only ever run from ui/, where
# packageManager pins it, with corepack's network and prompts off, CI=true and stdin from /dev/null:
# run anywhere else, corepack fetched the latest pnpm and the gate hung (2026-12-21), so the stub
# pnpm blocks there, and the version probe is bounded.
#
# Everything is a stub — pnpm, Electron, Xvfb — on a PATH that holds only the tools the script needs,
# so an Xvfb the image installs cannot stand in for one a case takes away.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work"

# The tools the script uses, linked one by one: nothing else is on PATH.
sysbin="$work/sysbin"; mkdir -p "$sysbin"
for t in bash sh sed awk cat mkfifo mktemp rm mkdir uname dirname tar git sleep kill printf tr env grep head readlink ls touch date df find sort timeout od tee; do
    p="$(command -v "$t" 2>/dev/null)" && ln -sf "$p" "$sysbin/$t"
done
# `unshare --user true` is how the gate asks whether Chromium's sandbox can start: a stub, so a case
# decides (UNSHARE_RC), and the machine running the suite does not.
printf '#!/bin/sh\nexit "${UNSHARE_RC:-0}"\n' >"$sysbin/unshare"; chmod +x "$sysbin/unshare"

# A repository holding the script, a ui/ asking for pnpm 11.17.0 and Electron 44.5.1.
mkrepo() {
    local r="$work/$1"
    rm -rf "$r"; mkdir -p "$r/scripts" "$r/ui/app/test"
    cp "$repo_root/scripts/ui-gate.sh" "$repo_root/scripts/lib.sh" "$r/scripts/"
    # Two smoke files and one other test, which the smokes' summary line counts.
    : >"$r/ui/app/test/a-smoke.test.mjs"; : >"$r/ui/app/test/b-smoke.test.mjs"; : >"$r/ui/app/test/other.test.mjs"
    printf '{\n  "name": "ui",\n  "packageManager": "pnpm@11.17.0"\n}\n' >"$r/ui/package.json"
    printf 'packages:\n\n  electron@44.5.1:\n    resolution: {integrity: sha512-x}\n' >"$r/ui/pnpm-lock.yaml"
    printf '%s\n' "$r"
}

# Stubs. pnpm records every call but `--version`, with the DISPLAY it saw, and its `run test` writes a
# crash dump where the gate says (UIG_DUMP) and takes TEST_SLEEP seconds; every call, `--version`
# included, also records what corepack would see (its network and prompt switches, CI, and whether
# stdin had anything to read) in UIG_ENV, and the npm_config_nodedir it inherited in UIG_NODEDIR (a
# file of its own, because the lines of the other two are matched whole). Run outside a directory whose package.json names a
# packageManager, it is corepack fetching the latest pnpm through a firewall that drops it: it records
# that in UIG_OUTSIDE and blocks. PNPM_STUB_HANG makes `--version` block even in ui/. Xvfb reports a
# display (unless XVFB_SILENT) and records its pid; the Electron is a script beside a `version` file.
stubs() {
    local s="$work/stub"
    rm -rf "$s"; mkdir -p "$s/pnpm" "$s/x" "$s/electron"
    cat >"$s/pnpm/pnpm" <<'EOF'
#!/bin/sh
if ! grep -q '"packageManager"' package.json 2>/dev/null; then
    echo "$(pwd): $*" >>"$UIG_OUTSIDE"
    exec sleep 599
fi
read -r line || line=EOF
printf '%s NET=%s PROMPT=%s CI=%s STDIN=%s\n' "$1" "${COREPACK_ENABLE_NETWORK:-}" \
    "${COREPACK_ENABLE_DOWNLOAD_PROMPT:-}" "${CI:-}" "$line" >>"$UIG_ENV"
echo "$* nodedir=${npm_config_nodedir-<unset>}" >>"${UIG_NODEDIR:-/dev/null}"
if [ "$1" = --version ]; then
    [ -n "${PNPM_STUB_HANG:-}" ] && exec sleep 600
    echo "${PNPM_STUB_VERSION:-11.17.0}"; exit 0
fi
printf '%s DISPLAY=%s REQUIRE=%s\n' "$*" "${DISPLAY:-}" "${JKB_REQUIRE_ELECTRON_SMOKE:-}" >>"$UIG_CALLS"
if [ -n "${XAUTHORITY:-}" ] && [ -s "$XAUTHORITY" ]; then cookie=present; else cookie=absent; fi
printf '%s XAUTHORITY=%s cookie=%s SANDBOX_OFF=%s\n' "$*" "${XAUTHORITY:-}" "$cookie" \
    "${ELECTRON_DISABLE_SANDBOX:-}" >>"${UIG_XENV:-/dev/null}"
if [ "$*" = "run test" ]; then
    # What the tests print: TEST_OUT when set (empty included), else each fixture smoke's running mark,
    # as node --test and pnpm -r relay it.
    if [ -n "${TEST_OUT+set}" ]; then
        printf '%s\n' "$TEST_OUT"
    else
        echo 'app test: # \# Electron smoke running: a-smoke.test.mjs'
        echo 'app test: # \# Electron smoke running: b-smoke.test.mjs'
    fi
    if [ -n "${UIG_DUMP:-}" ]; then
        mkdir -p "$JKB_SMOKE_CRASH_DUMPS/completed" && echo MDMP >"$JKB_SMOKE_CRASH_DUMPS/completed/a.dmp"
    fi
    sleep "${TEST_SLEEP:-0}"
    exit "${TEST_RC:-0}"
fi
exit 0
EOF
    cat >"$s/x/Xvfb" <<'EOF'
#!/bin/sh
echo $$ >>"$UIG_XVFB"
echo "$*" >>"${UIG_XVFB_ARGS:-/dev/null}"
n=42
case " $* " in
    *" -nolisten tcp "*)
        if [ -n "${XVFB_NO_UNIX:-}" ]; then
            echo "_XSERVTransSocketUNIXCreateListener: ...SocketCreateListener() failed" >&2
            echo "Fatal server error: Cannot establish any listening sockets" >&2
            exit 1
        fi ;;
    *" -listen tcp "*)
        if [ -n "${XVFB_NO_TCP:-}" ]; then
            echo "Fatal server error: tcp refused too" >&2
            exit 1
        fi
        auth="$(echo " $* " | sed 's/.* -auth \([^ ]*\) .*/\1/')"
        [ -s "$auth" ] || { echo "no cookie at $auth" >&2; exit 1; }
        n=43 ;;
esac
[ -n "${XVFB_SILENT:-}" ] || echo "$n" >&9
exec sleep 600
EOF
    # xauth -q -f <file> add <display> . <key>: the entry is a line of <file>, and every call a line of
    # UIG_XAUTH.
    cat >"$s/x/xauth" <<'EOF'
#!/bin/sh
f=""
while [ $# -gt 0 ]; do
    case "$1" in -q) shift ;; -f) f="$2"; shift 2 ;; *) break ;; esac
done
echo "$*" >>"${UIG_XAUTH:-/dev/null}"
[ "$1" = add ] && [ -n "$f" ] && echo "$2 $4" >>"$f"
EOF
    # `ip -o link show up`: only lo, as the agent sandbox's namespace has it, unless IP_LINKS says
    # otherwise; IP_RC fails it.
    cat >"$s/x/ip" <<'EOF'
#!/bin/sh
[ "$*" = "-o link show up" ] || exit 2
[ -n "${IP_RC:-}" ] && exit "$IP_RC"
printf '%s\n' "${IP_LINKS-1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536 qdisc noqueue state UNKNOWN mode DEFAULT}"
EOF
    chmod +x "$s/x/ip"
    printf '#!/bin/sh\nexit 0\n' >"$s/electron/electron"
    printf 'v%s\n' "${ELECTRON_STUB_VERSION:-44.5.1}" >"$s/electron/version"
    # A chrome-sandbox as an unprivileged checkout has it: not setuid root.
    printf '#!/bin/sh\nexit 0\n' >"$s/electron/chrome-sandbox"
    chmod +x "$s/pnpm/pnpm" "$s/x/Xvfb" "$s/x/xauth" "$s/electron/electron" "$s/electron/chrome-sandbox"
}

# gate <repo> [VAR=VAL…] [-- <arg>…] -- run the gate with no display, the stubs, the given
# environment and arguments, and something on stdin, so a pnpm that inherits it reads it.
gate() {
    local r="$1"; shift
    local vars=()
    while [ $# -gt 0 ] && [ "$1" != -- ]; do vars+=("$1"); shift; done
    [ $# -gt 0 ] && shift
    : >"$work/calls"; : >"$work/xvfb"; : >"$work/env"; : >"$work/outside"; : >"$work/nodedir"
    : >"$work/xenv"; : >"$work/xauth"; : >"$work/xvfbargs"
    printf 'fed\n' >"$work/stdin"
    env -i HOME="$work" PATH="$work/stub/x:$sysbin" PNPM_HOME="$work/stub/pnpm" \
        UIG_CALLS="$work/calls" UIG_XVFB="$work/xvfb" UIG_ENV="$work/env" UIG_OUTSIDE="$work/outside" \
        UIG_NODEDIR="$work/nodedir" UIG_XENV="$work/xenv" UIG_XAUTH="$work/xauth" \
        UIG_XVFB_ARGS="$work/xvfbargs" \
        TMPDIR="$work" JKB_ELECTRON_BINARY="$work/stub/electron/electron" JKB_UI_GATE_PROBE_SECS=5 \
        ${vars[@]+"${vars[@]}"} timeout 40 bash "$r/scripts/ui-gate.sh" "$@" <"$work/stdin" >"$work/out" 2>&1
    local rc=$?
    # A gate that ran pnpm outside ui/ left the stub blocking: stop it, and the case fails on UIG_OUTSIDE.
    [ -s "$work/outside" ] && pkill -f 'sleep 599' 2>/dev/null
    return "$rc"
}

# Whether every Xvfb a run started has gone, within 3 s: a signalled process is not gone the instant
# its killer returns, and is reaped only once whatever adopted it gets to it.
xvfb_gone() {
    local p i=0 alive
    while :; do
        alive=0
        while read -r p; do kill -0 "$p" 2>/dev/null && alive=1; done <"$work/xvfb"
        [ "$alive" = 0 ] && return 0
        [ "$i" -ge 30 ] && return 1
        sleep 0.1; i=$((i+1))
    done
}

# Whether every Xvfb a run started (one line of arguments each) was given -noreset, and at least one
# was started: without it Xvfb resets when its last client disconnects, closing every connection
# still in its setup handshake, and an Electron starting as another quits dies "Missing X server".
xvfb_noreset() {
    [ -s "$work/xvfbargs" ] && ! grep -Evq '(^| )-noreset( |$)' "$work/xvfbargs"
}

case_no_display_required() {
    local r; r="$(mkrepo nodisplay)"; stubs
    gate "$r" PATH="$sysbin" JKB_REQUIRE_ELECTRON_SMOKE=1; local rc=$?
    [ "$rc" = 3 ] && grep -q 'no display' "$work/out" \
        && ok "required with no display and no Xvfb is exit 3, naming the display" \
        || fail "ui-gate: no display" "exit $rc: $(cat "$work/out")"
    [ -s "$work/calls" ] && fail "ui-gate: no display" "pnpm ran: $(cat "$work/calls")" \
        || ok "...and pnpm never ran"
}

case_silent_xvfb() {
    local r; r="$(mkrepo silent)"; stubs
    local start=$SECONDS
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 XVFB_SILENT=1; local rc=$?
    [ "$rc" = 3 ] && grep -q 'within 10 s' "$work/out" && [ $((SECONDS - start)) -le 20 ] \
        && ok "required with an Xvfb that reports no display is exit 3, within the bound" \
        || fail "ui-gate: silent Xvfb" "exit $rc after $((SECONDS - start))s: $(cat "$work/out")"
    xvfb_gone && ok "...and the Xvfb it started is gone" || fail "ui-gate: silent Xvfb" "Xvfb still runs"
}

case_not_required() {
    local r; r="$(mkrepo optional)"; stubs
    gate "$r"; local rc=$?
    [ "$rc" = 0 ] && grep -qx 'run test DISPLAY= REQUIRE=' "$work/calls" \
        && ok "not required, with no display, the tests run with no DISPLAY and the smokes skip" \
        || fail "ui-gate: not required" "exit $rc; calls: $(cat "$work/calls"); $(cat "$work/out")"
    [ -s "$work/xvfb" ] && fail "ui-gate: not required" "an Xvfb was started" || ok "...and no Xvfb was started"
}

case_display_set() {
    local r; r="$(mkrepo display)"; stubs
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7; local rc=$?
    [ "$rc" = 0 ] && grep -qx 'run test DISPLAY=:7 REQUIRE=1' "$work/calls" && [ ! -s "$work/xvfb" ] \
        && ok "required with a display already set uses it, starts no Xvfb, and requires the smokes" \
        || fail "ui-gate: display set" "exit $rc; calls: $(cat "$work/calls"); xvfb: $(cat "$work/xvfb")"
}

case_started_display() {
    local r rc; r="$(mkrepo started)"; stubs
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1; rc=$?
    [ "$rc" = 0 ] && grep -qx 'run test DISPLAY=:42 REQUIRE=1' "$work/calls" \
        && ok "required with no display, it starts Xvfb and the tests see the number it bound" \
        || fail "ui-gate: started display" "exit $rc; calls: $(cat "$work/calls"); $(cat "$work/out")"
    xvfb_noreset && ok "...and that Xvfb was started with -noreset" \
        || fail "ui-gate: started display" "Xvfb arguments without -noreset: $(cat "$work/xvfbargs")"
    xvfb_gone && ok "...and the Xvfb is gone after a green run" || fail "ui-gate: started display" "Xvfb survived success"
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 TEST_RC=1; rc=$?
    [ "$rc" = 1 ] && ok "a failing test is exit 1" || fail "ui-gate: failing test" "exit $rc"
    xvfb_gone && ok "...and the Xvfb is gone after a failed run" || fail "ui-gate: failed run" "Xvfb survived failure"
    # SIGTERM mid-test: the stub test sleeps, the gate is killed, the trap stops the display.
    cat >"$work/stub/pnpm/pnpm" <<'EOF'
#!/bin/sh
if [ "$1" = --version ]; then echo 11.17.0; exit 0; fi
[ "$*" = "run test" ] && exec sleep 30
exit 0
EOF
    chmod +x "$work/stub/pnpm/pnpm"
    : >"$work/xvfb"
    env -i HOME="$work" PATH="$work/stub/x:$sysbin" PNPM_HOME="$work/stub/pnpm" UIG_CALLS="$work/calls" \
        UIG_XVFB="$work/xvfb" TMPDIR="$work" JKB_ELECTRON_BINARY="$work/stub/electron/electron" \
        JKB_REQUIRE_ELECTRON_SMOKE=1 bash "$r/scripts/ui-gate.sh" >"$work/out" 2>&1 &
    local pid=$! i=0
    while [ ! -s "$work/xvfb" ] && [ "$i" -lt 50 ]; do sleep 0.1; i=$((i+1)); done
    sleep 0.5
    kill -TERM "$pid"; wait "$pid" 2>/dev/null
    i=0; while ! xvfb_gone && [ "$i" -lt 30 ]; do sleep 0.1; i=$((i+1)); done
    [ -s "$work/xvfb" ] && xvfb_gone && ok "...and the Xvfb is gone after SIGTERM" \
        || fail "ui-gate: SIGTERM" "Xvfb survived SIGTERM (or never started): $(cat "$work/xvfb")"
    pkill -f "sleep 30" 2>/dev/null || true
}

case_electron_mismatch() {
    local r; r="$(mkrepo mismatch)"; ELECTRON_STUB_VERSION=43.0.0 stubs
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7; local rc=$?
    [ "$rc" = 3 ] && grep -q '43.0.0' "$work/out" && grep -q '44.5.1' "$work/out" \
        && ok "an image Electron other than the lockfile's is exit 3, naming both" \
        || fail "ui-gate: electron mismatch" "exit $rc: $(cat "$work/out")"
    [ -s "$work/calls" ] && fail "ui-gate: electron mismatch" "pnpm ran: $(cat "$work/calls")" || ok "...before anything ran"
    stubs
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 JKB_ELECTRON_BINARY="$work/nope"; rc=$?
    [ "$rc" = 3 ] && grep -q 'no Electron' "$work/out" \
        && ok "no Electron at all is exit 3" || fail "ui-gate: no electron" "exit $rc: $(cat "$work/out")"
}

case_pnpm_mismatch() {
    local r; r="$(mkrepo pnpmver)"; stubs
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 PNPM_STUB_VERSION=10.0.0; local rc=$?
    [ "$rc" = 3 ] && grep -q '10.0.0' "$work/out" && grep -q '11.17.0' "$work/out" \
        && ok "a pnpm other than packageManager's is exit 3, naming both" \
        || fail "ui-gate: pnpm mismatch" "exit $rc: $(cat "$work/out")"
}

# WHAT A CRASH NEEDS IS KEPT beside the caller's log (JKB_UI_LOGS): the smokes' crash dumps, emptied
# of the last run's first and listed after, and the memory sampled while the tests ran, its lowest
# printed. Kept on a failing run too, whose status is unchanged; the sampler stops with the tests.
case_artefacts() {
    local r rc logs n1 n2; r="$(mkrepo artefacts)"; stubs
    logs="$work/logs/ui"
    mkdir -p "$logs/crash-dumps/old"; echo stale >"$logs/crash-dumps/old/stale.dmp"
    gate "$r" JKB_UI_LOGS="$logs" UIG_DUMP=1 TEST_SLEEP=3 TEST_RC=1; rc=$?
    [ "$rc" = 1 ] && ok "a failing test is still exit 1 with the artefacts kept" \
        || fail "ui-gate: artefacts" "exit $rc: $(cat "$work/out")"
    [ ! -e "$logs/crash-dumps/old" ] && ok "...the last run's crash dumps are emptied first" \
        || fail "ui-gate: artefacts" "a stale dump survived"
    grep -qxF "ui-gate: crash dumps: 1 in $logs/crash-dumps" "$work/out" \
        && grep -qxF "ui-gate:   $logs/crash-dumps/completed/a.dmp" "$work/out" \
        && [ -s "$logs/crash-dumps/completed/a.dmp" ] \
        && ok "...and the run's crash dump is kept there and listed" \
        || fail "ui-gate: artefacts" "the dump is not listed: $(cat "$work/out")"
    if [ -r /proc/meminfo ]; then
        n1="$(grep -vc '^#' "$logs/memory.log")"
        [ "$n1" -ge 2 ] && grep -q '^# every 2 s: .*MemTotal [0-9]* kB$' "$logs/memory.log" \
            && grep -Eq '^[0-9]{2}:[0-9]{2}:[0-9]{2} [0-9]+ ([0-9]+|-) ([0-9]+|-)$' "$logs/memory.log" \
            && ok "...the memory is sampled every 2 s while the tests run ($n1 samples)" \
            || fail "ui-gate: memory" "samples: $(cat "$logs/memory.log")"
        grep -Eq "^ui-gate: memory: lowest MemAvailable [0-9]+ MiB at [0-9:]{8}.* \($n1 samples in $logs/memory.log\)$" "$work/out" \
            && ok "...and its lowest is printed after" \
            || fail "ui-gate: memory" "no summary: $(cat "$work/out")"
        sleep 2.5
        n2="$(grep -vc '^#' "$logs/memory.log")"
        [ "$n1" = "$n2" ] && ok "...and the sampler stopped with the tests" \
            || fail "ui-gate: memory" "the sampler outlived the gate: $n1 then $n2 samples"
    else
        skip "ui-gate: memory (no /proc/meminfo here)"
    fi
    gate "$r" JKB_UI_LOGS="$logs"; rc=$?
    [ "$rc" = 0 ] && grep -qxF "ui-gate: crash dumps: none in $logs/crash-dumps" "$work/out" \
        && ok "a run with no crash says there are no dumps" \
        || fail "ui-gate: no dumps" "exit $rc: $(cat "$work/out")"
}

# Without JKB_UI_LOGS the samples go to a temporary file, removed on exit, and no dumps are listed.
case_no_logs_dir() {
    local r rc tmp; r="$(mkrepo nologs)"; stubs
    gate "$r" TEST_SLEEP=1; rc=$?
    [ "$rc" = 0 ] && ! grep -q '^ui-gate: crash dumps' "$work/out" \
        && ok "with no logs directory nothing is listed as crash dumps" \
        || fail "ui-gate: no logs dir" "exit $rc: $(cat "$work/out")"
    if [ -r /proc/meminfo ]; then
        tmp="$(sed -n 's/^ui-gate: memory: .* samples in \(.*\))$/\1/p' "$work/out")"
        [ -n "$tmp" ] && [ ! -e "$tmp" ] && ok "...and the memory samples' temporary file is gone after" \
            || fail "ui-gate: no logs dir" "samples file [$tmp]: $(cat "$work/out")"
    fi
}

# Every pnpm the gate ran was in ui/, could neither download nor prompt, and read EOF on stdin; none
# ran outside ui/ (where the stub blocks, so a regression shows as the probe's bound, not a hang).
pnpm_contained() {
    local what="$1" n
    if [ -s "$work/outside" ]; then fail "$what" "pnpm ran outside ui/: $(cat "$work/outside")"; return; fi
    n="$(grep -c . "$work/env")"
    [ "$n" -gt 0 ] && ! grep -qv ' NET=0 PROMPT=0 CI=true STDIN=EOF$' "$work/env" \
        && ok "...and its $n pnpm call(s) ran in ui/, offline, unprompted, with CI=true and no stdin" \
        || fail "$what" "pnpm calls: $(cat "$work/env")"
}

case_pnpm_offline_required() {
    local r rc start; r="$(mkrepo offline)"; stubs
    start=$SECONDS
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7; rc=$?
    [ "$rc" = 0 ] && [ $((SECONDS - start)) -lt 5 ] && grep -q '^--version ' "$work/env" \
        && ok "required: the pnpm version is asked in ui/, and the gate is green at once" \
        || fail "ui-gate: offline (required)" "exit $rc after $((SECONDS - start))s: $(cat "$work/out")"
    pnpm_contained "ui-gate: offline (required)"
}

case_pnpm_offline_optional() {
    local r rc; r="$(mkrepo offlineopt)"; stubs
    gate "$r"; rc=$?
    [ "$rc" = 0 ] && grep -q '^--version ' "$work/env" && grep -q '^run ' "$work/env" \
        && ok "not required: pnpm is still probed in ui/, then builds and tests there" \
        || fail "ui-gate: offline (optional)" "exit $rc: $(cat "$work/out")"
    pnpm_contained "ui-gate: offline (optional)"
}

case_pnpm_export_install() {
    local r rc; r="$(mkrepo exportinst)"; stubs
    git -C "$r" init -q && git -C "$r" add -A \
        && git -C "$r" -c user.name=t -c user.email=t@t commit -qm x \
        || { fail "ui-gate: export install" "could not commit the fixture"; return; }
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 -- --export "$work/exported"; rc=$?
    [ "$rc" = 0 ] && grep -q '^install --frozen-lockfile' "$work/calls" \
        && ok "on an export, the install runs too, in the exported ui/" \
        || fail "ui-gate: export install" "exit $rc; calls: $(cat "$work/calls"); $(cat "$work/out")"
    pnpm_contained "ui-gate: export install"
}

case_pnpm_probe_hangs() {
    local r rc start; r="$(mkrepo hang)"; stubs
    start=$SECONDS
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 PNPM_STUB_HANG=1; rc=$?
    [ "$rc" = 3 ] && grep -q 'did not answer within 5 s' "$work/out" && [ $((SECONDS - start)) -lt 15 ] \
        && ok "a pnpm --version that never answers is exit 3 within the bound, naming what hung" \
        || fail "ui-gate: probe hangs" "exit $rc after $((SECONDS - start))s: $(cat "$work/out")"
    [ -s "$work/calls" ] && fail "ui-gate: probe hangs" "pnpm ran: $(cat "$work/calls")" \
        || ok "...and nothing else ran"
}

case_pnpm_cannot_run() {
    local r rc; r="$(mkrepo cannotrun)"; stubs
    printf '#!/bin/sh\necho "Network access disabled by the environment" >&2\nexit 1\n' >"$work/stub/pnpm/pnpm"
    gate "$r"; rc=$?
    [ "$rc" = 3 ] && grep -q 'Network access disabled' "$work/out" \
        && ok "not required, a pnpm corepack would have to download is exit 3, with corepack's reason" \
        || fail "ui-gate: pnpm cannot run" "exit $rc: $(cat "$work/out")"
}

# NODE-GYP BUILDS AGAINST THE RUNNING NODE'S OWN HEADERS: the gate exports npm_config_nodedir as the
# prefix of the node on PATH (symlinks resolved) when it holds include/node/node_version.h, and every
# pnpm it runs sees it; a caller's setting, in either spelling, stands; no headers, nothing is set.

# nodepfx <dir> [headers] -- a stub node at <dir>/bin/node, with Node's headers under <dir> if asked.
nodepfx() {
    mkdir -p "$1/bin"
    printf '#!/bin/sh\necho v22.0.0\n' >"$1/bin/node"; chmod +x "$1/bin/node"
    if [ "${2:-}" = headers ]; then
        mkdir -p "$1/include/node" && echo '#define NODE_MAJOR_VERSION 22' >"$1/include/node/node_version.h"
    fi
}

# export_repo <name> -- a fixture repository committed, so the gate can export it (and so install).
export_repo() {
    local r; r="$(mkrepo "$1")"
    git -C "$r" init -q && git -C "$r" add -A && git -C "$r" -c user.name=t -c user.email=t@t commit -qm x \
        || return 1
    printf '%s\n' "$r"
}

# nodedir_every <what> <value> -- the gate was green, and each of the four pnpm calls of a required
# export (the probe, the install, the build, the tests) saw npm_config_nodedir=<value>.
nodedir_every() {
    local what="$1" want="$2" c
    for c in '--version' 'install --frozen-lockfile' 'run build' 'run test'; do
        grep -qxF -e "$c nodedir=$want" "$work/nodedir" \
            || { fail "$what" "no [$c nodedir=$want]: $(cat "$work/nodedir"); $(cat "$work/out")"; return; }
    done
    [ "$(grep -c . "$work/nodedir")" = 4 ] \
        && ok "...and all four pnpm calls saw nodedir=$want" \
        || fail "$what" "pnpm ran other than those four: $(cat "$work/nodedir")"
}

case_nodedir_from_node() {
    local r rc; r="$(export_repo nd_node)" || { fail "ui-gate: nodedir" "could not commit the fixture"; return; }
    stubs; nodepfx "$work/nodepfx" headers
    gate "$r" PATH="$work/nodepfx/bin:$work/stub/x:$sysbin" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 \
        -- --export "$work/exported"; rc=$?
    [ "$rc" = 0 ] \
        && grep -qxF "ui-gate: node-gyp builds against the headers in $work/nodepfx (npm_config_nodedir), never a download" "$work/out" \
        && ok "a node whose prefix ships headers: the gate points node-gyp at that prefix, and says so" \
        || fail "ui-gate: nodedir from node" "exit $rc: $(cat "$work/out")"
    nodedir_every "ui-gate: nodedir from node" "$work/nodepfx"
}

case_nodedir_symlinked_node() {
    local r rc; r="$(export_repo nd_link)" || { fail "ui-gate: nodedir" "could not commit the fixture"; return; }
    stubs; nodepfx "$work/real" headers
    mkdir -p "$work/shim/bin" && ln -sf "$work/real/bin/node" "$work/shim/bin/node"
    gate "$r" PATH="$work/shim/bin:$work/stub/x:$sysbin" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 \
        -- --export "$work/exported"; rc=$?
    [ "$rc" = 0 ] && grep -qF "headers in $work/real (npm_config_nodedir)" "$work/out" \
        && ok "a node on PATH that is a symlink: the prefix is the resolved node's, where the headers are" \
        || fail "ui-gate: nodedir symlinked node" "exit $rc: $(cat "$work/out")"
    nodedir_every "ui-gate: nodedir symlinked node" "$work/real"
}

case_nodedir_no_headers() {
    local r rc; r="$(export_repo nd_bare)" || { fail "ui-gate: nodedir" "could not commit the fixture"; return; }
    stubs; nodepfx "$work/bare"
    gate "$r" PATH="$work/bare/bin:$work/stub/x:$sysbin" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 \
        -- --export "$work/exported"; rc=$?
    [ "$rc" = 0 ] && ! grep -q 'npm_config_nodedir' "$work/out" \
        && ok "a node with no headers: nothing is set, and nothing is said" \
        || fail "ui-gate: nodedir no headers" "exit $rc: $(cat "$work/out")"
    nodedir_every "ui-gate: nodedir no headers" "<unset>"
}

case_nodedir_caller_wins() {
    local r rc; r="$(export_repo nd_caller)" || { fail "ui-gate: nodedir" "could not commit the fixture"; return; }
    stubs; nodepfx "$work/hdrs" headers
    gate "$r" PATH="$work/hdrs/bin:$work/stub/x:$sysbin" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 \
        npm_config_nodedir=/elsewhere -- --export "$work/exported"; rc=$?
    [ "$rc" = 0 ] && ! grep -q 'npm_config_nodedir' "$work/out" \
        && ok "the caller's npm_config_nodedir stands, though the node on PATH ships headers" \
        || fail "ui-gate: nodedir caller wins" "exit $rc: $(cat "$work/out")"
    nodedir_every "ui-gate: nodedir caller wins" "/elsewhere"
    gate "$r" PATH="$work/hdrs/bin:$work/stub/x:$sysbin" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 \
        NPM_CONFIG_NODEDIR=/elsewhere -- --export "$work/exported"; rc=$?
    [ "$rc" = 0 ] && ! grep -q 'npm_config_nodedir' "$work/out" \
        && ok "so does the caller's NPM_CONFIG_NODEDIR, with no lowercase one added beside it" \
        || fail "ui-gate: nodedir caller wins (upper case)" "exit $rc: $(cat "$work/out")"
    nodedir_every "ui-gate: nodedir caller wins (upper case)" "<unset>"
}

# WHERE UNIX SOCKETS ARE REFUSED, THE DISPLAY IS ON LOOPBACK TCP, WITH A COOKIE. The stub Xvfb exits
# as the agent sandbox's does when asked for a unix socket (XVFB_NO_UNIX), binds over TCP only with
# an -auth file that holds a cookie, and over TCP reports display 43.

# x_gone <what> -- the run's display directory (the cookie's) and every Xvfb it started are gone.
x_gone() {
    local left
    left="$(find "$work" -maxdepth 1 -name 'ui-gate-x.*' 2>/dev/null)"
    [ -z "$left" ] && xvfb_gone && ok "...and $1, the cookie's directory and the Xvfb are gone" \
        || fail "ui-gate: tcp fallback" "$1: left [$left], xvfb: $(cat "$work/xvfb")"
}

case_tcp_fallback() {
    local r rc cookie; r="$(mkrepo tcp)"; stubs
    gate "$r" XVFB_NO_UNIX=1 JKB_UI_DISPLAY=1; rc=$?
    cookie="$(sed -n 's/^run test XAUTHORITY=\([^ ]*\) cookie=present .*/\1/p' "$work/xenv")"
    [ "$rc" = 0 ] && grep -qx 'run test DISPLAY=127.0.0.1:43 REQUIRE=' "$work/calls" && [ -n "$cookie" ] \
        && grep -qxF "ui-gate: display: unix sockets refused here and only loopback is up; Xvfb on TCP port 6043 of every address, all loopback, as DISPLAY=127.0.0.1:43, cookie-authenticated" "$work/out" \
        && ok "unix sockets refused: the tests see DISPLAY=127.0.0.1:43 and a cookie file, and the fallback is said" \
        || fail "ui-gate: tcp fallback" "exit $rc; calls: $(cat "$work/calls"); xenv: $(cat "$work/xenv"); $(cat "$work/out")"
    grep -q -- '-nolisten tcp' "$work/xvfbargs" && grep -q -- "-auth $cookie -listen tcp -nolisten unix -nolisten local" "$work/xvfbargs" \
        && grep -Eqx 'add :0 \. [0-9a-f]{32}' "$work/xauth" && grep -Eqx 'add :43 \. [0-9a-f]{32}' "$work/xauth" \
        && [ "$(awk '{print $4}' "$work/xauth" | sort -u | grep -c .)" = 1 ] \
        && ok "...unix was tried first, then TCP with the cookie as -auth, one fresh key for the server and display 43" \
        || fail "ui-gate: tcp fallback" "xvfb: $(cat "$work/xvfbargs"); xauth: $(cat "$work/xauth")"
    [ "$(grep -c . "$work/xvfbargs")" = 2 ] && xvfb_noreset \
        && ok "...and both the unix and the TCP Xvfb were started with -noreset" \
        || fail "ui-gate: tcp fallback" "Xvfb arguments without -noreset: $(cat "$work/xvfbargs")"
    x_gone "after a green run"
    gate "$r" XVFB_NO_UNIX=1 JKB_UI_DISPLAY=1 TEST_RC=1; rc=$?
    [ "$rc" = 1 ] && ok "over TCP, a failing test is exit 1" || fail "ui-gate: tcp fallback" "exit $rc"
    x_gone "after a failed run"
    # SIGTERM mid-test.
    : >"$work/xvfb"
    env -i HOME="$work" PATH="$work/stub/x:$sysbin" PNPM_HOME="$work/stub/pnpm" UIG_CALLS="$work/calls" \
        UIG_XVFB="$work/xvfb" UIG_ENV="$work/env" TMPDIR="$work" \
        JKB_ELECTRON_BINARY="$work/stub/electron/electron" XVFB_NO_UNIX=1 JKB_UI_DISPLAY=1 TEST_SLEEP=30 \
        bash "$r/scripts/ui-gate.sh" >"$work/out" 2>&1 </dev/null &
    local pid=$! i=0
    while ! grep -q '^run test' "$work/calls" 2>/dev/null && [ "$i" -lt 100 ]; do sleep 0.1; i=$((i+1)); done
    kill -TERM "$pid"; wait "$pid" 2>/dev/null
    pkill -f "sleep 30" 2>/dev/null || true
    grep -q '^run test DISPLAY=127.0.0.1:43' "$work/calls" && ok "...a run signalled mid-test had the TCP display" \
        || fail "ui-gate: tcp fallback" "never reached the tests: $(cat "$work/out")"
    x_gone "after SIGTERM"
}

case_tcp_fallback_fails() {
    local r rc; r="$(mkrepo tcpfail)"; stubs
    gate "$r" XVFB_NO_UNIX=1 XVFB_NO_TCP=1 JKB_UI_DISPLAY=1; rc=$?
    [ "$rc" = 3 ] && grep -q 'unix socket exited without a display (.*Cannot establish any listening sockets)' "$work/out" \
        && grep -q '127.0.0.1 reported none either (Fatal server error: tcp refused too)' "$work/out" \
        && ok "unix and TCP both failing is exit 3, naming both attempts and what each Xvfb said" \
        || fail "ui-gate: tcp fallback fails" "exit $rc: $(cat "$work/out")"
    [ -s "$work/calls" ] && fail "ui-gate: tcp fallback fails" "pnpm ran: $(cat "$work/calls")" || ok "...and pnpm never ran"
    x_gone "after both failed"
}

# Xvfb's TCP listener binds every address, so it is taken only where nothing but loopback is up, as
# `ip` tells it; an interface up beside lo, a failing `ip` or none at all keep exit 3.
case_tcp_other_interface() {
    local r rc; r="$(mkrepo tcpif)"; stubs
    gate "$r" XVFB_NO_UNIX=1 JKB_UI_DISPLAY=1 IP_LINKS="1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536
2: eth0@if7: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500"; rc=$?
    [ "$rc" = 3 ] && grep -q 'a TCP display is taken only where nothing but loopback is up: an interface other than loopback is up (eth0)' "$work/out" \
        && ! grep -q -- '-listen tcp' "$work/xvfbargs" \
        && ok "unix refused with eth0 up beside lo is exit 3, naming eth0, and no TCP display is started" \
        || fail "ui-gate: tcp with an interface up" "exit $rc; xvfb: $(cat "$work/xvfbargs"); $(cat "$work/out")"
    [ -s "$work/calls" ] && fail "ui-gate: tcp with an interface up" "pnpm ran: $(cat "$work/calls")" || ok "...and pnpm never ran"
    x_gone "with an interface up"
    gate "$r" XVFB_NO_UNIX=1 JKB_UI_DISPLAY=1 IP_RC=1; rc=$?
    [ "$rc" = 3 ] && grep -q 'ip -o link show up` failed' "$work/out" && ! grep -q -- '-listen tcp' "$work/xvfbargs" \
        && ok "...a failing \`ip\` is exit 3 too: an interface it cannot see is not taken to be down" \
        || fail "ui-gate: tcp, ip fails" "exit $rc: $(cat "$work/out")"
    rm -f "$work/stub/x/ip"
    gate "$r" XVFB_NO_UNIX=1 JKB_UI_DISPLAY=1; rc=$?
    [ "$rc" = 3 ] && grep -q 'there is no ip(8)' "$work/out" && ! grep -q -- '-listen tcp' "$work/xvfbargs" \
        && ok "...and so is no \`ip\` at all" \
        || fail "ui-gate: tcp, no ip" "exit $rc: $(cat "$work/out")"
}

case_tcp_no_xauth() {
    local r rc; r="$(mkrepo noxauth)"; stubs
    rm -f "$work/stub/x/xauth"
    gate "$r" XVFB_NO_UNIX=1 JKB_UI_DISPLAY=1; rc=$?
    [ "$rc" = 3 ] && grep -q 'there is no xauth' "$work/out" && ! grep -q -- '-listen tcp' "$work/xvfbargs" \
        && ok "unix refused and no xauth is exit 3, and no TCP display is started without a cookie" \
        || fail "ui-gate: no xauth" "exit $rc; xvfb: $(cat "$work/xvfbargs"); $(cat "$work/out")"
    x_gone "with no xauth"
}

# CHROMIUM'S SANDBOX IS TURNED OFF ONLY WHERE THE SMOKES ARE NOT REQUIRED. The stub chrome-sandbox is
# not setuid root, so `unshare --user` (UNSHARE_RC) decides.
case_sandbox_off_not_required() {
    local r rc; r="$(mkrepo sboff)"; stubs
    gate "$r" UNSHARE_RC=1 DISPLAY=:7; rc=$?
    [ "$rc" = 0 ] && grep -q '^run test .* SANDBOX_OFF=1$' "$work/xenv" && grep -q '^run build .* SANDBOX_OFF=1$' "$work/xenv" \
        && grep -qxF "ui-gate: Chromium's sandbox cannot start here (no user namespaces; chrome-sandbox not setuid root): the smokes run with it off; the land gate and CI run them sandboxed" "$work/out" \
        && grep -qxF "ui-gate: Electron smokes: ran (2 files, Chromium sandbox off)" "$work/out" \
        && ok "not required, a sandbox that cannot start is off (ELECTRON_DISABLE_SANDBOX=1), said, and on the smokes' line" \
        || fail "ui-gate: sandbox off" "exit $rc; xenv: $(cat "$work/xenv"); $(cat "$work/out")"
}

case_sandbox_required_refuses() {
    local r rc; r="$(mkrepo sbreq)"; stubs
    gate "$r" UNSHARE_RC=1 JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 ELECTRON_DISABLE_SANDBOX=1; rc=$?
    [ "$rc" = 3 ] && grep -q "cannot run here: Chromium's sandbox cannot start here (no user namespaces; chrome-sandbox not setuid root)" "$work/out" \
        && ok "required, a sandbox that cannot start is exit 3 (a stall), never a run with it off" \
        || fail "ui-gate: sandbox required" "exit $rc: $(cat "$work/out")"
    [ -s "$work/calls" ] && fail "ui-gate: sandbox required" "pnpm ran: $(cat "$work/calls")" \
        || ok "...before anything was installed, built or tested"
    gate "$r" JKB_REQUIRE_ELECTRON_SMOKE=1 DISPLAY=:7 ELECTRON_DISABLE_SANDBOX=1; rc=$?
    [ "$rc" = 0 ] && grep -q '^run test .* SANDBOX_OFF=$' "$work/xenv" && ! grep -q 'SANDBOX_OFF=1' "$work/xenv" \
        && ok "...and where it can start, a caller's ELECTRON_DISABLE_SANDBOX never reaches a required run" \
        || fail "ui-gate: sandbox required" "exit $rc; xenv: $(cat "$work/xenv")"
}

case_sandbox_possible() {
    local r rc; r="$(mkrepo sbon)"; stubs
    gate "$r" UNSHARE_RC=0 DISPLAY=:7; rc=$?
    [ "$rc" = 0 ] && grep -q '^run test .* SANDBOX_OFF=$' "$work/xenv" && ! grep -q "Chromium's sandbox" "$work/out" \
        && grep -qxF "ui-gate: Electron smokes: ran (2 files)" "$work/out" \
        && ok "where user namespaces work, the sandbox stays on and nothing is said of it" \
        || fail "ui-gate: sandbox possible" "exit $rc; xenv: $(cat "$work/xenv"); $(cat "$work/out")"
}

# JKB_UI_SMOKE_REQUIRED=1 (check.sh, where the image's Electron is) requires the smokes in the node
# tests and nothing else: no pnpm version pin, and the sandbox may still be off.
case_smoke_required() {
    local r rc; r="$(mkrepo smokereq)"; stubs
    gate "$r" JKB_UI_SMOKE_REQUIRED=1 PNPM_STUB_VERSION=10.0.0 UNSHARE_RC=1 DISPLAY=:7; rc=$?
    [ "$rc" = 0 ] && grep -qx 'run test DISPLAY=:7 REQUIRE=1' "$work/calls" && grep -q '^run test .* SANDBOX_OFF=1$' "$work/xenv" \
        && ! grep -q 'cannot run here' "$work/out" \
        && ok "JKB_UI_SMOKE_REQUIRED=1: the tests see JKB_REQUIRE_ELECTRON_SMOKE=1, with no pnpm pin and the sandbox off" \
        || fail "ui-gate: smoke required" "exit $rc; calls: $(cat "$work/calls"); $(cat "$work/out")"
    gate "$r" JKB_UI_SMOKE_REQUIRED=1; rc=$?
    [ "$rc" = 0 ] && grep -qx 'run test DISPLAY=:42 REQUIRE=1' "$work/calls" \
        && ok "...and with no display it starts one" \
        || fail "ui-gate: smoke required" "exit $rc; calls: $(cat "$work/calls"); $(cat "$work/out")"
}

# THE SMOKES' ONE LINE, from what the tests printed, kept beside the caller's log for check.sh.
case_smokes_line() {
    local r rc logs; r="$(mkrepo smokesline)"; stubs; logs="$work/logs/line"
    gate "$r" DISPLAY=:7 JKB_UI_LOGS="$logs" TEST_OUT="app test: # Electron smoke skipped: no display on Linux; run under one"; rc=$?
    [ "$rc" = 0 ] && [ "$(grep -c '^ui-gate: Electron smokes:' "$work/out")" = 1 ] \
        && grep -qxF "ui-gate: Electron smokes: SKIPPED: no display on Linux; run under one" "$work/out" \
        && grep -qxF "ui-gate: Electron smokes: SKIPPED: no display on Linux; run under one" "$logs/electron-smokes" \
        && grep -qF "# Electron smoke skipped" "$logs/test.log" \
        && ok "a skip in the test log is the one SKIPPED line, naming the reason, kept in electron-smokes" \
        || fail "ui-gate: smokes line" "exit $rc: $(cat "$work/out"); file: $(cat "$logs/electron-smokes" 2>&1)"
    gate "$r" DISPLAY=:7 JKB_UI_LOGS="$logs" TEST_RC=1 \
        TEST_OUT="  error: 'JKB_REQUIRE_ELECTRON_SMOKE=1, but the Electron smoke cannot run here: no Electron binary'"; rc=$?
    [ "$rc" = 1 ] && grep -qxF "ui-gate: Electron smokes: SKIPPED: no Electron binary" "$work/out" \
        && ok "...a smoke refused where required is SKIPPED too, never ran" \
        || fail "ui-gate: smokes line" "exit $rc: $(cat "$work/out")"
    gate "$r" DISPLAY=:7 JKB_UI_LOGS="$logs"; rc=$?
    [ "$rc" = 0 ] && grep -qxF "ui-gate: Electron smokes: ran (2 files)" "$logs/electron-smokes" \
        && [ "$(grep -c '^ui-gate: Electron smokes:' "$work/out")" = 1 ] \
        && ok "...both smokes saying they started is \`ran (2 files)\`, the last run's line replaced" \
        || fail "ui-gate: smokes line" "exit $rc: $(cat "$work/out"); file: $(cat "$logs/electron-smokes" 2>&1)"
    gate "$r" DISPLAY=:7 TEST_OUT="app test: # \\# Electron smoke running: a-smoke.test.mjs
app test: # \\# Electron smoke running: a-smoke.test.mjs"; rc=$?
    [ "$rc" = 0 ] && grep -qxF "ui-gate: Electron smokes: ran (1 of 2 files)" "$work/out" \
        && ok "...one of the two, said twice, is \`ran (1 of 2 files)\`" \
        || fail "ui-gate: smokes line" "exit $rc: $(cat "$work/out")"
    # pnpm -r stopped at an earlier package: no smoke said it started, and nothing skipped.
    gate "$r" DISPLAY=:7 TEST_RC=1 TEST_OUT="core test: not ok 3 - something in @jkb/core"; rc=$?
    [ "$rc" = 1 ] && grep -qxF "ui-gate: Electron smokes: SKIPPED: not reached (an earlier package failed)" "$work/out" \
        && ! grep -q 'Electron smokes: ran' "$work/out" \
        && ok "...no smoke started on a failed run is \`SKIPPED: not reached (an earlier package failed)\`, never ran" \
        || fail "ui-gate: smokes line (not reached)" "exit $rc: $(cat "$work/out")"
    gate "$r" DISPLAY=:7 TEST_OUT="ok 1 - everything"; rc=$?
    [ "$rc" = 0 ] && grep -qxF "ui-gate: Electron smokes: SKIPPED: no smoke file said it started" "$work/out" \
        && ok "...and on a green one, nothing said and nothing skipped is still SKIPPED, never ran" \
        || fail "ui-gate: smokes line (silent)" "exit $rc: $(cat "$work/out")"
    # The caller's ELECTRON_DISABLE_SANDBOX is reported too, where the sandbox could have started.
    gate "$r" DISPLAY=:7 UNSHARE_RC=0 ELECTRON_DISABLE_SANDBOX=1; rc=$?
    [ "$rc" = 0 ] && grep -qxF "ui-gate: Electron smokes: ran (2 files, Chromium sandbox off)" "$work/out" \
        && ok "...a caller's ELECTRON_DISABLE_SANDBOX shows as \`Chromium sandbox off\`" \
        || fail "ui-gate: smokes line (caller's sandbox off)" "exit $rc: $(cat "$work/out")"
}

run_cases case_no_display_required case_silent_xvfb case_not_required case_display_set \
    case_started_display case_electron_mismatch case_pnpm_mismatch case_artefacts case_no_logs_dir \
    case_pnpm_offline_required case_pnpm_offline_optional case_pnpm_export_install \
    case_pnpm_probe_hangs case_pnpm_cannot_run \
    case_nodedir_from_node case_nodedir_symlinked_node case_nodedir_no_headers case_nodedir_caller_wins \
    case_tcp_fallback case_tcp_fallback_fails case_tcp_other_interface case_tcp_no_xauth case_sandbox_off_not_required \
    case_sandbox_required_refuses case_sandbox_possible case_smoke_required case_smokes_line
finish
