#!/usr/bin/env bash
# fast-tier-paths: scripts/cargo-pool.sh scripts/cargo-env.sh scripts/harness-env.sh scripts/lib.sh scripts/check.sh scripts/test.sh scripts/build.sh scripts/clippy.sh scripts/test-count.sh scripts/fix.sh
# Agent tracing's dev-script half: the span helpers in cargo-pool.sh's last section, which every
# cargo wrapper runs through, and which write one `proc` record per wrapper run into the trace spool.
#
# What is pinned here, each against the real wrappers in a planted checkout with a fake cargo:
#   - one `proc` record carrying every field the read side folds, the pool's included;
#   - the wrapper's exit status is cargo's and its output is cargo's, byte for byte: tracing must
#     never change what a build says or how it ends;
#   - test binaries become `step` records, and cargo's lock line becomes `lock_wait_ms`;
#   - tracing is fail-open: an unwritable spool, no pressure accounting or JKB_TRACE=0 leave the
#     build exactly as it was;
#   - a dead build's live marker is not counted as a running build;
#   - check.sh's steps are `gate:` steps under its own record; the pool report is a `pool` sample;
#   - with no harness mapping the record is written without a session.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work/gitenv"

if ! command -v python3 >/dev/null 2>&1 || ! command -v flock >/dev/null 2>&1; then
    skip "agent tracing: python3 and flock are needed to read the records and hold the locks"
    ok "agent tracing: skipped as a whole on a machine without python3 or flock"
    finish
    exit 0
fi

h="$work/home"
r="$work/repo"
bin="$work/bin"
pool="$h/.cargo/target-pool-1"
mkdir -p "$pool" "$h/repos" "$bin" "$h/.cache/jkb-pools"
: >"$work/marker"

# THE FAKE CARGO. Its output is the canned shape of a `cargo test` run: two test binaries and a
# doctest started on stderr, a result per binary on stdout, and cargo's lock line held for a moment
# so the filter measures a wait. The last stdout line has no newline, which must survive the filter.
cat >"$bin/cargo" <<'CARGO'
#!/bin/sh
# FAKE_CARGO_MODE=interleave: 30 test binaries, each a `Running` line on stderr then its result on
# stdout with no pause between, the shape whose order two independent filters used to scramble.
if [ "${FAKE_CARGO_MODE:-}" = interleave ]; then
    i=1
    while [ "$i" -le 30 ]; do
        printf '     Running tests/t%s.rs (target/debug/deps/b%s-0123456789abcdef)\n' "$i" "$i" >&2
        printf 'test result: ok. %s passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n' "$i"
        i=$((i + 1))
    done
    exit "${FAKE_CARGO_RC:-0}"
fi
printf '   Compiling jkb-core v0.1.0 (/x)\n' >&2
printf '    Blocking waiting for file lock on build directory\n' >&2
sleep 0.4
printf '    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.00s\n' >&2
printf '     Running unittests src/lib.rs (target/debug/deps/jkb_core-0123456789abcdef)\n' >&2
printf '\nrunning 3 tests\ntest a ... ok\n\ntest result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.25s\n\n'
printf '     Running tests/cli.rs (target/debug/deps/cli-fedcba9876543210)\n' >&2
printf 'running 5 tests\ntest result: FAILED. 4 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.5s\n'
printf '   Doc-tests jkb_core\n' >&2
printf 'tail with no newline'
exit "${FAKE_CARGO_RC:-0}"
CARGO
# df: both disks have 200 GB free. du: refuses to be called unless a case gives it a number, so a
# case reading the size cache proves it never measured.
cat >"$bin/df" <<'DF'
#!/bin/sh
echo "Filesystem 1024-blocks Used Available Capacity Mounted"
echo "fake 1 1 209715200 1% /"
DF
cat >"$bin/du" <<DU
#!/bin/sh
echo "\$*" >>"$work/du.calls"
[ -f "$work/du.kb" ] || exit 1
printf '%s\t%s\n' "\$(cat "$work/du.kb")" "\$2"
DU
chmod +x "$bin/cargo" "$bin/df" "$bin/du"

mkdir -p "$r/scripts" "$r/docs"
for f in check.sh lib.sh cargo-env.sh cargo-pool.sh harness-env.sh test.sh build.sh; do
    cp "$repo_root/scripts/$f" "$r/scripts/$f"
done
printf 'one\n' >"$r/docs/x.md"
if ! { git_q -C "$r" init -q -b main && git_q -C "$r" add -A && git_q -C "$r" commit -qm base \
    && git_q -C "$r" checkout -qb work && printf 'two\n' >"$r/docs/x.md" \
    && git_q -C "$r" commit -qam change; } >/dev/null 2>&1; then
    fail "agent tracing: plant" "could not plant a checkout under $r"
    finish
fi

mkdir -p "$work/psi"
printf 'some avg10=0.00 avg60=0.00 avg300=0.00 total=1000000\n' >"$work/psi/cpu"
printf 'some avg10=0.00 avg60=0.00 avg300=0.00 total=2000000\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=500000\n' >"$work/psi/io"

# seed_size <kb> — the pool's size cache, fresh, so the guard reads it rather than running du.
seed_size() {
    printf '%s %s\n' "$(date +%s)" "$1" >"$h/.cache/jkb-pools/target-pool-1.size"
}

# run <spool> <script> [VAR=VAL…] [-- args…] — the wrapper in the planted checkout, in the container,
# into target-pool-1, its stdout in $work/out, its stderr in $work/err, its status in $rc.
run() {
    local spool="$1" script="$2"; shift 2
    local envs=()
    while [ "$#" -gt 0 ] && [ "$1" != -- ]; do envs+=("$1"); shift; done
    [ "${1:-}" != -- ] || shift
    (cd "$r" && env -i HOME="$h" PATH="$bin:/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/marker" \
        CARGO_TARGET_DIR="$pool" JKB_HOST_DISK_PATH="$h/repos" JKB_HOST_TRIPLE=aarch64-unknown-linux-gnu \
        XDG_CACHE_HOME="$h/.cache" JKB_TRACE_DIR="$spool" JKB_TRACE_PSI_DIR="$work/psi" \
        ${envs[@]+"${envs[@]}"} bash "scripts/$script" "$@" >"$work/out" 2>"$work/err")
    rc=$?
}

# records <spool> <kind> — that kind's records in every spool file, one JSON object per line.
records() {
    cat "$1"/2*/*.ndjson 2>/dev/null | python3 -c '
import json, sys
for line in sys.stdin:
    r = json.loads(line)
    if r["kind"] == sys.argv[1]:
        print(json.dumps(r, sort_keys=True))
' "$2"
}

# newest <spool> <kind> — that kind's record that started last (the spool's file order is by pid).
newest() {
    records "$1" "$2" | python3 -c '
import json, sys
rs = [json.loads(l) for l in sys.stdin if l.strip()]
if rs:
    print(json.dumps(max(rs, key=lambda r: (r["start_ms"], r.get("end_ms", 0))), sort_keys=True))
'
}

# field <json> <python expression over r> — evaluate it.
field() {
    python3 -c 'import json, sys; r = json.loads(sys.argv[1]); print(eval(sys.argv[2]))' "$1" "$2"
}

# What the fake cargo prints when run alone: the wrapper must pass exactly this through.
(cd "$work" && "$bin/cargo" >"$work/cargo.out" 2>"$work/cargo.err")

# --- 1. one proc record with every field ---------------------------------------------------------
case1() {
    local s="$work/s1" p bad="" f
    rm -f "$work/du.calls" "$work/du.kb"
    seed_size 2097152
    run "$s" test.sh JKB_HARNESS_SESSION=11111111-aaaa-4bbb-8ccc-000000000001 JKB_HARNESS=fake -- -p jkb-core
    p="$(records "$s" proc)"
    if [ "$(printf '%s\n' "$p" | grep -c .)" != 1 ]; then
        fail "trace: one proc record" "wanted one, got: $p"
        return
    fi
    for f in id session harness start_ms end_ms script cmd packages workspace target_pool target_fs \
        cwd_fs branch exit cpu_ms psi concurrent rebuilt_units total_units lock_wait_ms pool_kb \
        pool_budget_gb pool_lock_wait_ms pool_cleaned host_free_gb vm_free_gb; do
        [ "$(field "$p" "'$f' in r")" = True ] || bad="$bad [no $f]"
    done
    [ ! -r /proc/loadavg ] || [ "$(field "$p" "'loadavg1' in r")" = True ] || bad="$bad [no loadavg1]"
    [ "$(field "$p" "(r['script'], r['cmd'], r['packages'], r['workspace'], r['target_pool'], r['branch'], r['session'], r['harness'])")" \
        = "('test.sh', 'test', ['jkb-core'], False, 'target-pool-1', 'work', '11111111-aaaa-4bbb-8ccc-000000000001', 'fake')" ] \
        || bad="$bad [identity: $p]"
    [ "$(field "$p" "(r['pool_kb'], r['pool_budget_gb'], r['pool_cleaned'], r['host_free_gb'], r['vm_free_gb'])")" \
        = "(2097152, 40, False, 200, 200)" ] || bad="$bad [pool: $p]"
    [ "$(field "$p" "r['psi'] == {'cpu_some_ms': 0, 'io_some_ms': 0, 'io_full_ms': 0}")" = True ] || bad="$bad [psi: $p]"
    [ ! -e "$work/du.calls" ] || bad="$bad [du ran though the size cache was fresh: $(cat "$work/du.calls")]"
    [ "$(field "$p" "r['lock_wait_ms'] >= 300")" = True ] || bad="$bad [lock_wait_ms below the 400 ms the lock line was held: $p]"
    [ "$(field "$p" "r['end_ms'] - r['start_ms'] >= 400")" = True ] || bad="$bad [span: $p]"
    [ -z "$(ls -A "$s/live" 2>/dev/null)" ] || bad="$bad [the live marker was left behind]"
    if [ -z "$bad" ]; then
        ok "a wrapper run writes one proc record with every field, the pool's read from its size cache"
    else
        fail "trace: proc fields" "$bad"
    fi
}

# --- 2. test binaries and the lock line ---------------------------------------------------------
# With stdout and stderr in two files, only stderr is filtered: each binary is a step from its
# `Running` line to the next, without counts (the results are on the stream left untouched).
case2() {
    local s="$work/s1" steps proc_id want
    steps="$(records "$s" step)"
    proc_id="$(field "$(records "$s" proc)" "r['id']")"
    want="test-binary:jkb_core None None $proc_id
test-binary:cli None None $proc_id
test-binary:jkb_core.doctests None None $proc_id"
    if [ "$(printf '%s\n' "$steps" | while IFS= read -r l; do field "$l" "' '.join(map(str, (r['name'], r.get('passed'), r.get('failed'), r['parent'])))"; done)" = "$want" ]; then
        ok "each test binary cargo ran is a step under the wrapper's record (two files: no counts)"
    else
        fail "trace: test-binary steps" "wanted:
$want
got: $steps"
    fi
}

# --- 3. exit status and output are cargo's, byte for byte ---------------------------------------
case3() {
    local code bad=""
    for code in 0 1 101; do
        seed_size 1048576
        run "$work/s3" test.sh FAKE_CARGO_RC="$code" -- -p jkb-core
        [ "$rc" = "$code" ] || bad="$bad [cargo exited $code, the wrapper $rc]"
        cmp -s "$work/out" "$work/cargo.out" || bad="$bad [stdout differs for $code: $(od -c "$work/out" | tail -3)]"
        [ "$(tail -c "$(wc -c <"$work/cargo.err")" "$work/err")" = "$(cat "$work/cargo.err")" ] \
            || bad="$bad [stderr does not end with cargo's for $code]"
    done
    # The newest run's record by its start, never by file order: the files are named
    # script.<pid>.<start_ms>, so the glob sorts by pid as text, and pid 10123 sorts before 9777.
    [ "$(field "$(newest "$work/s3" proc)" "r['exit']")" = 101 ] || bad="$bad [the record's exit is not cargo's]"
    if [ -z "$bad" ]; then
        ok "the wrapper's exit status is cargo's (0, 1, 101) and its output is cargo's, byte for byte"
    else
        fail "trace: transparency" "$bad"
    fi
}

# --- 4. the pool's lock wait and its clean ------------------------------------------------------
case4() {
    local s="$work/s4" p bad="" holder i
    rm -f "$work/held4"
    seed_size 1048576
    # The holder keeps the lock until the wrapper's live marker exists, which it writes just before
    # it reaches the pool's flock, and then for 3 s more. So the wait it records is at least the
    # time from the marker to the release, whatever the wrapper's startup cost under load; a floor
    # of 1000 ms leaves 2 s for the marker-to-flock step and the holder's own polling.
    ( flock -x 9; : >"$work/held4"
      for i in $(seq 600); do compgen -G "$s/live/*" >/dev/null && break; sleep 0.05; done
      sleep 3 ) 9>>"$h/.cache/jkb-pools/target-pool-1.lock" &
    holder=$!
    for i in $(seq 50); do [ -e "$work/held4" ] && break; sleep 0.05; done
    run "$s" build.sh -- -p jkb-core
    wait "$holder" 2>/dev/null
    p="$(records "$s" proc)"
    [ "$(field "$p" "1000 <= r['pool_lock_wait_ms'] <= 30000")" = True ] \
        || bad="$bad [an exclusive holder for 3 s after the wrapper started, but pool_lock_wait_ms is under 1000: $p]"
    [ "$(field "$p" "r['cmd']")" = build ] || bad="$bad [cmd: $p]"

    # Over a 1 GB budget with nobody else in it: cleaned, and the record says so.
    s="$work/s4b"
    mkdir -p "$pool/debug"; : >"$pool/debug/junk"
    seed_size 3145728
    run "$s" build.sh JKB_POOL_BUDGET_GB=1 -- -p jkb-core
    p="$(records "$s" proc)"
    [ "$(field "$p" "(r['pool_cleaned'], r.get('pool_freed_gb'), r['pool_budget_gb'])")" = "(True, 3, 1)" ] \
        || bad="$bad [an over-budget idle pool was not recorded as cleaned: $p]"
    [ ! -e "$pool/debug/junk" ] || bad="$bad [the pool was not cleaned]"
    if [ -z "$bad" ]; then
        ok "the record carries the pool lock's wait (at least 1 s behind a 3 s holder) and a budget clean"
    else
        fail "trace: pool lock and clean" "$bad"
    fi
}

# --- 5. fail-open ---------------------------------------------------------------------------------
case5() {
    local bad="" p
    seed_size 1048576
    # A file where the spool's directory should be.
    : >"$work/not-a-dir"
    run "$work/not-a-dir" test.sh FAKE_CARGO_RC=1 -- -p jkb-core
    [ "$rc" = 1 ] && cmp -s "$work/out" "$work/cargo.out" || bad="$bad [unwritable spool: exit $rc]"
    # No pressure accounting: the record is written, without psi.
    run "$work/s5" test.sh JKB_TRACE_PSI_DIR="$work/no-psi" -- -p jkb-core
    p="$(records "$work/s5" proc)"
    [ "$rc" = 0 ] && [ "$(field "$p" "'psi' in r")" = False ] || bad="$bad [no psi: exit $rc: $p]"
    # Turned off: nothing written, nothing changed.
    run "$work/s5off" test.sh JKB_TRACE=0 FAKE_CARGO_RC=101 -- -p jkb-core
    [ "$rc" = 101 ] && cmp -s "$work/out" "$work/cargo.out" && [ ! -e "$work/s5off" ] \
        || bad="$bad [JKB_TRACE=0: exit $rc, spool $(ls "$work/s5off" 2>&1)]"
    if [ -z "$bad" ]; then
        ok "an unwritable spool, no pressure accounting and JKB_TRACE=0 leave the build as it was"
    else
        fail "trace: fail-open" "$bad"
    fi
}

# --- 6. the live markers ------------------------------------------------------------------------
case6() {
    local s="$work/s6" p bad="" holder i
    mkdir -p "$s/live"
    printf '1\ttarget-pool-1\t\t\ttest.sh\n' >"$s/live/1.4.dead"
    printf '2\ttarget-pool-1\t\t\ttest.sh\n' >"$s/live/2.4.alive"
    rm -f "$work/held6"
    ( flock -s 9; : >"$work/held6"; sleep 5 ) 9>>"$s/live/2.4.alive" &
    holder=$!
    for i in $(seq 50); do [ -e "$work/held6" ] && break; sleep 0.05; done
    seed_size 1048576
    run "$s" test.sh -- -p jkb-core
    kill "$holder" 2>/dev/null; wait "$holder" 2>/dev/null
    p="$(records "$s" proc)"
    [ "$(field "$p" "r['concurrent']")" = "{'all': 1, 'same_pool': 1}" ] \
        || bad="$bad [wanted the one held marker counted, in the same pool: $p]"
    [ ! -e "$s/live/1.4.dead" ] || bad="$bad [the dead marker was not removed]"
    if [ -z "$bad" ]; then
        ok "a marker nobody holds is a dead build's: not counted, and removed; a held one is counted"
    else
        fail "trace: live markers" "$bad"
    fi
}

# --- 7. check.sh's steps, and the pool report --------------------------------------------------
case7() {
    local s="$work/s7" p bad="" id gates
    seed_size 1048576
    printf '1048576\n' >"$work/du.kb"
    run "$s" check.sh -- --fast --base main
    p="$(records "$s" proc | python3 -c '
import json, sys
for l in sys.stdin:
    r = json.loads(l)
    if r["script"] == "check.sh":
        print(l.strip())')"
    if [ -z "$p" ]; then
        fail "trace: check.sh record" "no record for check.sh: $(records "$s" proc) $(tail -5 "$work/err")"
        return
    fi
    id="$(field "$p" "r['id']")"
    gates="$(records "$s" step | python3 -c '
import json, sys
n = 0
for l in sys.stdin:
    r = json.loads(l)
    if r["name"].startswith("gate:") and r.get("parent") == sys.argv[1] and "exit" in r:
        n += 1
print(n)' "$id")"
    [ "$gates" -ge 3 ] || bad="$bad [wanted check.sh's steps as gate: steps under its record, got $gates]"
    [ "$(records "$s" proc | grep -c '"script": "check.sh"')" = 1 ] || bad="$bad [check.sh wrote more than one record]"
    p="$(records "$s" pool)"
    [ "$(field "$p" "(r['pool'], r['kb'], r['budget_gb'], r['host_free_gb'], r['vm_free_gb'])")" \
        = "('target-pool-1', 1048576, 40, 200, 200)" ] || bad="$bad [the pool report's sample: $p]"
    rm -f "$work/du.kb"
    if [ -z "$bad" ]; then
        ok "check.sh's steps are gate: steps under its own record, and its pool report is a pool sample"
    else
        fail "trace: gate steps" "$bad"
    fi
}

# --- 8. the harness mapping -----------------------------------------------------------------------
case8() {
    local p bad=""
    seed_size 1048576
    run "$work/s8" test.sh -- -p jkb-core
    p="$(records "$work/s8" proc)"
    [ -n "$p" ] && [ "$(field "$p" "'session' in r or 'harness' in r")" = False ] \
        || bad="$bad [no mapping, but: $p]"
    run "$work/s8b" test.sh CLAUDE_CODE_SESSION_ID=22222222-aaaa-4bbb-8ccc-000000000002 -- -p jkb-core
    p="$(records "$work/s8b" proc)"
    [ "$(field "$p" "(r.get('session'), r.get('harness'))")" = "('22222222-aaaa-4bbb-8ccc-000000000002', 'claude-code')" ] \
        || bad="$bad [the harness's session was not mapped: $p]"
    if [ -z "$bad" ]; then
        ok "without a harness mapping the record is written with no session; with one it names it"
    else
        fail "trace: harness mapping" "$bad"
    fi
}

# --- 9. one file: cargo's order, exactly -------------------------------------------------------
# Two filters, one per stream, each kept its own stream's order and nothing kept the two in step: at
# load, 15 of 30 `test result` lines came out under another binary's `Running` header. With stdout and
# stderr one file, the merged output must be what the wrapper prints with tracing off, byte for byte,
# and each binary's step carries its own counts.
case9() {
    local s="$work/s9" code bad="" want got steps
    seed_size 1048576
    for code in 0 1 101; do
        # Once with tracing off first, so the guard's lines (its lease) read the same both times.
        run_merged "$work/s9off" test.sh JKB_TRACE=0 FAKE_CARGO_MODE=interleave FAKE_CARGO_RC="$code" -- -p jkb-core
        run_merged "$work/s9off" test.sh JKB_TRACE=0 FAKE_CARGO_MODE=interleave FAKE_CARGO_RC="$code" -- -p jkb-core
        [ "$rc" = "$code" ] || bad="$bad [tracing off: exit $rc for $code]"
        cp "$work/merged" "$work/merged.off"
        rm -rf "$s"
        run_merged "$s" test.sh FAKE_CARGO_MODE=interleave FAKE_CARGO_RC="$code" -- -p jkb-core
        [ "$rc" = "$code" ] || bad="$bad [traced: exit $rc for $code]"
        cmp -s "$work/merged" "$work/merged.off" \
            || bad="$bad [the merged output differs for $code: $(diff "$work/merged.off" "$work/merged" | head -6 | tr '\n' '|')]"
    done
    want="$(seq 1 30 | while read -r i; do printf 'test-binary:b%s %s 0\n' "$i" "$i"; done)"
    steps="$(records "$s" step)"
    got="$(printf '%s\n' "$steps" | while IFS= read -r l; do field "$l" "' '.join(map(str, (r['name'], r.get('passed'), r.get('failed'))))"; done)"
    [ "$got" = "$want" ] || bad="$bad [steps: $(printf '%s' "$got" | head -5 | tr '\n' '|')]"
    if [ -z "$bad" ]; then
        ok "with stdout and stderr one file, the output is cargo's order byte for byte, and each binary has its counts"
    else
        fail "trace: merged order" "$bad"
    fi
}

# run_merged — `run`, with stdout and stderr one file ($work/merged), as an agent's Bash call reads it.
run_merged() {
    local spool="$1" script="$2"; shift 2
    local envs=()
    while [ "$#" -gt 0 ] && [ "$1" != -- ]; do envs+=("$1"); shift; done
    [ "${1:-}" != -- ] || shift
    (cd "$r" && env -i HOME="$h" PATH="$bin:/usr/bin:/bin" JKB_CONTAINER_MARKER="$work/marker" \
        CARGO_TARGET_DIR="$pool" JKB_HOST_DISK_PATH="$h/repos" JKB_HOST_TRIPLE=aarch64-unknown-linux-gnu \
        XDG_CACHE_HOME="$h/.cache" JKB_TRACE_DIR="$spool" JKB_TRACE_PSI_DIR="$work/psi" \
        ${envs[@]+"${envs[@]}"} bash "scripts/$script" "$@" >"$work/merged" 2>&1)
    rc=$?
}

echo "==> agent tracing: the dev scripts' span helpers"
run_cases case1 case2 case3 case4 case5 case6 case7 case8 case9
finish
