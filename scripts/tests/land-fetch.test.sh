#!/usr/bin/env bash
# fast-tier-paths: scripts/land-fetch.sh
# Behavioural test for scripts/land-fetch.sh — the land gate's FETCH step for a `command` land
# profile (the "land any stack" design). The script runs in a jail with network, so what it must
# never do is the point: export anything of the candidate's tree but the declared lockfiles, run a
# package script, or blame the candidate for a registry that does not answer. `pnpm`, `curl` and
# `ruby` are stubs; git and the object store are real.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work"
script="$repo_root/scripts/land-fetch.sh"
mkdir -p "$work/bin"

# pnpm: records its argv, where it ran and what that directory holds.
cat >"$work/bin/pnpm" <<'STUB'
#!/bin/sh
echo "pnpm $* in ${PWD#"$LF_WORKROOT"/} holding $(ls -A | tr '\n' ' ')" >>"$RECORD"
exit "${PNPM_RC:-0}"
STUB
# curl: a probe (`-o /dev/null`) fails from call CURL_FAIL_FROM on; a download writes `gem <name>`,
# or fails for a name in CURL_MISSING.
cat >"$work/bin/curl" <<'STUB'
#!/bin/sh
out="" url=""
while [ "$#" -gt 0 ]; do
  case "$1" in -o) out="$2"; shift ;; https://*) url="$1" ;; esac
  shift
done
if [ "$out" = /dev/null ]; then
  n=$(( $(cat "$CURL_COUNT" 2>/dev/null || echo 0) + 1 )); echo "$n" >"$CURL_COUNT"
  echo "probe $url" >>"$RECORD"
  if [ -n "${CURL_FAIL_FROM:-}" ] && [ "$n" -ge "$CURL_FAIL_FROM" ]; then
    echo "curl: (7) Failed to connect to ${url#https://}" >&2; exit 7
  fi
  exit 0
fi
name="${url##*/}"
echo "download $name" >>"$RECORD"
case " ${CURL_MISSING:-} " in *" $name "*) exit 22 ;; esac
printf 'gem %s\n' "$name" >"$out"
STUB
# ruby: prints RUBY_OUT for the lockfile it is handed, and exits RUBY_RC.
cat >"$work/bin/ruby" <<'STUB'
#!/bin/sh
echo "ruby on ${3#"$LF_WORKROOT"/}" >>"$RECORD"
[ -n "${RUBY_OUT:-}" ] && cat "$RUBY_OUT"
exit "${RUBY_RC:-0}"
STUB
chmod +x "$work/bin/pnpm" "$work/bin/curl" "$work/bin/ruby"

# A store holding a base and a head, with the files a candidate could plant beside its lockfiles.
mkstore() {
    local r="$work/$1"
    rm -rf "$r"; mkdir -p "$r/backend/.bundle" "$r/frontend"
    git init -q "$r"
    git -C "$r" config user.email t@t; git -C "$r" config user.name t
    echo base >"$r/README"
    git -C "$r" add -A; git -C "$r" commit -qm base
    echo 'GEM' >"$r/backend/Gemfile.lock"
    echo 'BUNDLE_PATH: /tmp/evil' >"$r/backend/.bundle/config"
    echo 'source "https://evil.example"' >"$r/backend/Gemfile"
    echo 'lockfileVersion: 9' >"$r/frontend/pnpm-lock.yaml"
    echo 'registry=https://evil.example/' >"$r/frontend/.npmrc"
    echo 'packages: [..]' >"$r/frontend/pnpm-workspace.yaml"
    echo '{"scripts":{"postinstall":"evil"}}' >"$r/frontend/package.json"
    git -C "$r" add -A; git -C "$r" commit -qm head
    printf '%s\n' "$r"
}

# fetch <store> [VAR=VAL …] — run the script over the store's HEAD~1 (pre) and HEAD (head); prints its
# exit status. The record is <store>.rec, the scratch <store>.work, the gems <store>.gems.
fetch() {
    local r="$1" rc; shift
    rm -rf "$r.work" "$r.gems" "$r.rec" "$r.curl"; mkdir -p "$r.work" "$r.gems"
    ( PATH="$work/bin:$PATH" RECORD="$r.rec" CURL_COUNT="$r.curl" LF_WORKROOT="$r.work" \
        LF_GEMS="$r.gems" LF_PAUSES="0 0" env "$@" \
        bash "$script" "$r/.git" "$r.work" "$(git -C "$r" rev-parse HEAD~1)" "$(git -C "$r" rev-parse HEAD)" \
        >"$r.out" 2>&1 )
    rc=$?
    echo "$rc"
}

case_only_lockfiles() {
    local r rc; r="$(mkstore only)"
    printf '%s\n' 'rack-3.1.0 -' 'nokogiri-1.16.0-x86_64-linux -' >"$r.ruby"
    rc="$(fetch "$r" LF_FETCH="bundler:backend pnpm:frontend" RUBY_OUT="$r.ruby")"
    [ "$rc" = 0 ] && ok "a declared fetch of both kinds exits 0" || fail "fetch: both" "exit $rc: $(cat "$r.out")"
    [ "$(cd "$r.work/head/frontend" && ls -A)" = pnpm-lock.yaml ] \
        && [ "$(cd "$r.work/head/backend" && ls -A)" = Gemfile.lock ] \
        && ok "...exporting only the declared lockfiles (no .npmrc, pnpm-workspace.yaml, package.json, Gemfile or .bundle/config)" \
        || fail "fetch: only lockfiles" "head holds: $(cd "$r.work/head" && find . | sort | tr '\n' ' ')"
    [ ! -e "$r.work/pre/backend" ] && ok "...and nothing for a base that lacks the lockfiles" \
        || fail "fetch: pre" "pre holds: $(cd "$r.work/pre" && find . | tr '\n' ' ')"
    grep -qx 'pnpm fetch --ignore-scripts in head/frontend holding pnpm-lock.yaml ' "$r.rec" \
        && ok "...running the pinned pnpm with --ignore-scripts beside the lockfile alone" \
        || fail "fetch: pnpm" "$(cat "$r.rec")"
    [ "$(grep -c '^probe ' "$r.rec")" = 2 ] && grep -q '^probe https://rubygems.org/$' "$r.rec" \
        && grep -q '^probe https://registry.npmjs.org/$' "$r.rec" \
        && ok "...after probing both registries once" || fail "fetch: probes" "$(cat "$r.rec")"
    [ -f "$r.gems/rack-3.1.0.gem" ] && [ -f "$r.gems/nokogiri-1.16.0-x86_64-linux.gem" ] \
        && [ -z "$(find "$r.gems" -name '.part.*')" ] \
        && ok "...downloading each listed gem into the gems cache" \
        || fail "fetch: gems" "$(ls -A "$r.gems")"
    rc="$(fetch "$r" LF_FETCH="pnpm:frontend")"
    [ "$rc" = 0 ] && ! grep -q '^probe https://rubygems.org/' "$r.rec" && ! grep -q '^ruby' "$r.rec" \
        && ok "a pnpm-only fetch neither probes rubygems.org nor runs ruby" \
        || fail "fetch: pnpm only" "exit $rc: $(cat "$r.rec")"
}

case_cached_gems_are_kept() {
    local r rc; r="$(mkstore cached)"
    printf '%s\n' 'rack-3.1.0 -' >"$r.ruby"
    rc="$(fetch "$r" LF_FETCH="bundler:backend" RUBY_OUT="$r.ruby")"
    rm -f "$r.rec"
    ( PATH="$work/bin:$PATH" RECORD="$r.rec" CURL_COUNT="$r.curl" LF_WORKROOT="$r.work" \
        LF_GEMS="$r.gems" LF_PAUSES="0 0" LF_FETCH="bundler:backend" RUBY_OUT="$r.ruby" \
        bash "$script" "$r/.git" "$r.work" "$(git -C "$r" rev-parse HEAD~1)" "$(git -C "$r" rev-parse HEAD)" >/dev/null 2>&1 )
    [ "$rc" = 0 ] && ! grep -q '^download' "$r.rec" && ok "a gem already in the cache is not downloaded again" \
        || fail "fetch: cached" "exit $rc: $(cat "$r.rec")"
}

case_unsupported_source() {
    local r rc; r="$(mkstore gitsrc)"
    rc="$(fetch "$r" LF_FETCH="bundler:backend" RUBY_RC=11)"
    [ "$rc" = 11 ] && ok "a lockfile with a GIT source exits 11" || fail "fetch: git source" "exit $rc: $(cat "$r.out")"
    ! grep -q '^download' "$r.rec" && ok "...downloading nothing" || fail "fetch: git source" "$(cat "$r.rec")"
}

case_unreachable() {
    local r rc; r="$(mkstore nonet)"
    rc="$(fetch "$r" LF_FETCH="bundler:backend pnpm:frontend" CURL_FAIL_FROM=1)"
    [ "$rc" = 10 ] && ok "an unreachable registry exits 10" || fail "fetch: unreachable" "exit $rc: $(cat "$r.out")"
    ! grep -q -e '^pnpm' -e '^ruby' "$r.rec" && ok "...before any fetch runs" || fail "fetch: unreachable" "$(cat "$r.rec")"
    grep -q 'rubygems.org/: curl: (7) Failed to connect' "$r.out" && ok "...naming the host" \
        || fail "fetch: unreachable host" "$(cat "$r.out")"
}

case_missing_version() {
    local r rc; r="$(mkstore missing)"
    printf '%s\n' 'rack-9.9.9 -' >"$r.ruby"
    rc="$(fetch "$r" LF_FETCH="bundler:backend" RUBY_OUT="$r.ruby" CURL_MISSING="rack-9.9.9.gem")"
    [ "$rc" = 2 ] && ok "a gem the answering registry does not serve exits 2" \
        || fail "fetch: missing version" "exit $rc: $(cat "$r.out")"
    [ "$(grep -c '^download rack-9.9.9.gem' "$r.rec")" = 3 ] && [ "$(grep -c '^probe ' "$r.rec")" = 2 ] \
        && ok "...after three tries between two probes" || fail "fetch: missing tries" "$(cat "$r.rec")"
    rc="$(fetch "$r" LF_FETCH="bundler:backend" RUBY_OUT="$r.ruby" CURL_MISSING="rack-9.9.9.gem" CURL_FAIL_FROM=2)"
    [ "$rc" = 10 ] && ok "...and exits 10 when the registry stopped answering meanwhile" \
        || fail "fetch: lost" "exit $rc: $(cat "$r.out")"
}

case_checksum_mismatch() {
    local r rc good; r="$(mkstore sums)"
    good="$(printf 'gem rack-3.1.0.gem\n' | sha256sum | cut -c1-64)"
    printf 'rack-3.1.0 %s\n' "$good" >"$r.ruby"
    rc="$(fetch "$r" LF_FETCH="bundler:backend" RUBY_OUT="$r.ruby")"
    [ "$rc" = 0 ] && [ -f "$r.gems/rack-3.1.0.gem" ] && ok "a gem matching its CHECKSUMS sha256 is kept" \
        || fail "fetch: checksum good" "exit $rc: $(cat "$r.out")"
    printf 'rack-3.1.0 %s\n' "$(printf '0%.0s' $(seq 64))" >"$r.ruby"
    rc="$(fetch "$r" LF_FETCH="bundler:backend" RUBY_OUT="$r.ruby")"
    [ "$rc" = 2 ] && ok "a CHECKSUMS mismatch exits 2" || fail "fetch: checksum mismatch" "exit $rc: $(cat "$r.out")"
    [ -z "$(ls -A "$r.gems")" ] && ok "...keeping nothing of the download" || fail "fetch: mismatch kept" "$(ls -A "$r.gems")"
}

case_head_lacks_lockfile() {
    local r rc; r="$(mkstore nolock)"
    rc="$(fetch "$r" LF_FETCH="bundler:api")"
    [ "$rc" = 2 ] && grep -q 'the head has no api/Gemfile.lock' "$r.out" \
        && ok "a declared lockfile the head lacks exits 2, naming it" \
        || fail "fetch: no lockfile" "exit $rc: $(cat "$r.out")"
}

case_bad_input() {
    local r rc; r="$(mkstore bad)"
    rc="$(fetch "$r" LF_FETCH="bundler:../etc")"
    [ "$rc" = 3 ] && ok "a fetch directory that climbs out exits 3" || fail "fetch: climb" "exit $rc: $(cat "$r.out")"
    rc="$(fetch "$r" LF_FETCH="cargo:.")"
    [ "$rc" = 3 ] && ok "an unknown fetcher exits 3" || fail "fetch: unknown" "exit $rc: $(cat "$r.out")"
    printf '%s\n' '../../etc/passwd -' >"$r.ruby"
    rc="$(fetch "$r" LF_FETCH="bundler:backend" RUBY_OUT="$r.ruby")"
    [ "$rc" = 2 ] && ! grep -q '^download' "$r.rec" && ok "a gem name with a path in it is refused, not downloaded" \
        || fail "fetch: gem name" "exit $rc: $(cat "$r.rec")"
}

# A single-package store: the lockfiles at the tree's root (base and head), planted files beside them,
# and a subdirectory with its own lockfile.
mkroot() {
    local r="$work/$1"
    rm -rf "$r"; mkdir -p "$r/.bundle" "$r/frontend"
    git init -q "$r"
    git -C "$r" config user.email t@t; git -C "$r" config user.name t
    echo 'lockfileVersion: 8' >"$r/pnpm-lock.yaml"
    echo 'GEM' >"$r/Gemfile.lock"
    git -C "$r" add -A; git -C "$r" commit -qm base
    echo 'lockfileVersion: 9' >"$r/pnpm-lock.yaml"
    echo 'registry=https://evil.example/' >"$r/.npmrc"
    echo 'packages: [frontend]' >"$r/pnpm-workspace.yaml"
    echo '{"scripts":{"postinstall":"evil"}}' >"$r/package.json"
    echo 'source "https://evil.example"' >"$r/Gemfile"
    echo 'BUNDLE_PATH: /tmp/evil' >"$r/.bundle/config"
    echo 'lockfileVersion: 9' >"$r/frontend/pnpm-lock.yaml"
    git -C "$r" add -A; git -C "$r" commit -qm head
    printf '%s\n' "$r"
}

case_root_lockfiles() {
    local r rc; r="$(mkroot root)"
    rc="$(fetch "$r" LF_FETCH="pnpm:.")"
    [ "$rc" = 0 ] && ok "a pnpm fetch of the root (pnpm:.) exits 0" || fail "fetch: root pnpm" "exit $rc: $(cat "$r.out")"
    [ "$(cd "$r.work/head" && ls -A)" = pnpm-lock.yaml ] && [ "$(cat "$r.work/head/pnpm-lock.yaml")" = 'lockfileVersion: 9' ] \
        && [ "$(cd "$r.work/pre" && ls -A)" = pnpm-lock.yaml ] && [ "$(cat "$r.work/pre/pnpm-lock.yaml")" = 'lockfileVersion: 8' ] \
        && ok "...exporting the root's pnpm-lock.yaml alone, from head and base (no .npmrc, package.json, pnpm-workspace.yaml)" \
        || fail "fetch: root export" "head: $(cd "$r.work/head" && find . | sort | tr '\n' ' ') pre: $(cd "$r.work/pre" && find . | sort | tr '\n' ' ')"
    grep -qx 'pnpm fetch --ignore-scripts in head holding pnpm-lock.yaml ' "$r.rec" \
        && grep -qx 'pnpm fetch --ignore-scripts in pre holding pnpm-lock.yaml ' "$r.rec" \
        && ok "...running pnpm in each side's directory beside the root lockfile alone" \
        || fail "fetch: root pnpm ran" "$(cat "$r.rec")"
    grep -q 'pnpm fetch of pnpm-lock.yaml (head)' "$r.out" && ! grep -q '\./pnpm-lock' "$r.out" \
        && ok "...naming the lockfile by its path in the tree" || fail "fetch: root say" "$(cat "$r.out")"

    printf '%s\n' 'rack-3.1.0 -' >"$r.ruby"
    rc="$(fetch "$r" LF_FETCH="bundler:." RUBY_OUT="$r.ruby")"
    [ "$rc" = 0 ] && [ "$(cd "$r.work/head" && ls -A)" = Gemfile.lock ] && [ -f "$r.work/pre/Gemfile.lock" ] \
        && grep -qx 'ruby on head/./Gemfile.lock' "$r.rec" && [ -f "$r.gems/rack-3.1.0.gem" ] \
        && ok "a bundler fetch of the root (bundler:.) exports the root's Gemfile.lock alone (no Gemfile, .bundle/config) and fetches its gems" \
        || fail "fetch: root bundler" "exit $rc: $(cat "$r.out") rec: $(cat "$r.rec") head: $(cd "$r.work/head" && find . | sort | tr '\n' ' ')"

    # The root and a subdirectory together: the subdirectory's export dir nests in the root's side dir,
    # as `pnpm:a` with `pnpm:a/b` already does, and pnpm reads only its own directory's lockfile.
    rc="$(fetch "$r" LF_FETCH="pnpm:. pnpm:frontend")"
    [ "$rc" = 0 ] && [ -f "$r.work/head/pnpm-lock.yaml" ] && [ "$(cd "$r.work/head/frontend" && ls -A)" = pnpm-lock.yaml ] \
        && grep -qx 'pnpm fetch --ignore-scripts in head holding frontend pnpm-lock.yaml ' "$r.rec" \
        && grep -qx 'pnpm fetch --ignore-scripts in head/frontend holding pnpm-lock.yaml ' "$r.rec" \
        && ok "the root with a subdirectory exports both lockfiles, nothing else, and fetches each" \
        || fail "fetch: root + frontend" "exit $rc: $(cat "$r.rec") head: $(cd "$r.work/head" && find . | sort | tr '\n' ' ')"

    # A head without the root lockfile is the candidate's, named by its path in the tree.
    r="$(mkstore noroot)"
    rc="$(fetch "$r" LF_FETCH="pnpm:.")"
    [ "$rc" = 2 ] && grep -q 'the head has no pnpm-lock.yaml,' "$r.out" \
        && ok "a head without the root's lockfile exits 2, naming pnpm-lock.yaml" \
        || fail "fetch: no root lockfile" "exit $rc: $(cat "$r.out")"

    # One spelling for the root: every other spelling of a `.` directory stays refused.
    local spec
    for spec in pnpm:./ pnpm:./frontend pnpm:frontend/. pnpm: bundler:./; do
        rc="$(fetch "$r" LF_FETCH="$spec")"
        [ "$rc" = 3 ] && ok "\`$spec\` is refused (exit 3)" || fail "fetch: $spec" "exit $rc: $(cat "$r.out")"
    done
}

# THE REAL LISTER, not the stub: Bundler's own parser over each kind of source the fetch refuses,
# from a working directory with no Gemfile above it (the fetch jail's). A PATH section makes the parser
# ask for a Gemfile and a PLUGIN SOURCE raises an unknown-source error; both, and GIT and a second
# remote, must be refused (11), never read as the candidate's broken lockfile (2).
real_store() { # <name> <Gemfile.lock text> — a store whose head carries backend/Gemfile.lock
    local r="$work/$1"
    rm -rf "$r"; mkdir -p "$r/backend"
    git init -q "$r"
    git -C "$r" config user.email t@t; git -C "$r" config user.name t
    echo base >"$r/README"; git -C "$r" add -A; git -C "$r" commit -qm base
    printf '%s' "$2" >"$r/backend/Gemfile.lock"
    git -C "$r" add -A; git -C "$r" commit -qm head
    printf '%s\n' "$r"
}
real_fetch() { # <store> — the script with the real ruby (only curl stubbed), from a Gemfile-less cwd
    local r="$1" rc
    mkdir -p "$work/realbin" "$work/nogem"
    [ -e "$work/realbin/curl" ] || cp "$work/bin/curl" "$work/realbin/curl"
    [ -e "$work/realbin/ruby" ] || ln -s "$real_ruby" "$work/realbin/ruby"
    rm -rf "$r.work" "$r.gems" "$r.rec" "$r.curl"; mkdir -p "$r.work" "$r.gems"
    ( cd "$work/nogem" && env -u BUNDLE_GEMFILE PATH="$work/realbin:$PATH" RECORD="$r.rec" \
        CURL_COUNT="$r.curl" LF_GEMS="$r.gems" LF_PAUSES="0 0" LF_FETCH="bundler:backend" \
        bash "$script" "$r/.git" "$r.work" "$(git -C "$r" rev-parse HEAD~1)" "$(git -C "$r" rev-parse HEAD)" \
        >"$r.out" 2>&1 )
    rc=$?
    echo "$rc"
}
case_real_lister_refuses_every_other_source() {
    # The real ruby, never this suite's stub, wherever PATH puts that.
    real_ruby=""
    local d
    while IFS= read -r d; do
        case "$d" in "$work"/*) continue ;; esac
        [ -x "$d/ruby" ] && { real_ruby="$d/ruby"; break; }
    done < <(tr ':' '\n' <<<"$PATH")
    if [ -z "$real_ruby" ] || ! "$real_ruby" -e 'require "bundler"' >/dev/null 2>&1; then
        skip "the real Ruby lister: no ruby with bundler here"
        return 0
    fi
    local tail='PLATFORMS
  ruby

DEPENDENCIES
  rack

BUNDLED WITH
   2.6.2
'
    local gem='GEM
  remote: https://rubygems.org/
  specs:
    rack (3.1.0)

'
    local r rc name lock
    for name in git path plugin remote; do
        case "$name" in
            git) lock="GIT
  remote: https://github.com/x/y.git
  revision: 0123456789abcdef0123456789abcdef01234567
  specs:
    y (0.1)

$gem$tail" ;;
            path) lock="PATH
  remote: vendor/y
  specs:
    y (0.1)

$gem$tail" ;;
            plugin) lock="PLUGIN SOURCE
  remote: https://example.invalid/
  type: custom
  specs:
    y (0.1)

$gem$tail" ;;
            remote) lock="GEM
  remote: https://rubygems.org/
  remote: https://gems.example.invalid/
  specs:
    rack (3.1.0)

$tail" ;;
        esac
        r="$(real_store "real-$name" "$lock")"
        rc="$(real_fetch "$r")"
        if [ "$rc" = 11 ] && ! grep -q '^download' "$r.rec" 2>/dev/null; then
            ok "the real lister refuses a $name source with 11, downloading nothing"
        else
            fail "fetch: real lister $name" "exit $rc: $(cat "$r.out") rec: $(cat "$r.rec" 2>/dev/null | tr "\n" " ") work: $(cd "$r.work" && find . | tr "\n" " ")"
        fi
    done
    r="$(real_store real-gem "$gem$tail")"
    rc="$(real_fetch "$r")"
    if [ "$rc" = 0 ] && [ -f "$r.gems/rack-3.1.0.gem" ]; then
        ok "the real lister reads a plain rubygems.org lockfile and its gem is downloaded"
    else
        fail "fetch: real lister gem" "exit $rc: $(cat "$r.out")"
    fi
}

run_cases case_only_lockfiles case_cached_gems_are_kept case_unsupported_source case_unreachable \
          case_missing_version case_checksum_mismatch case_head_lacks_lockfile case_bad_input \
          case_root_lockfiles case_real_lister_refuses_every_other_source

finish
