#!/usr/bin/env bash
# jkb's land FETCH step: fill the land area's dependency caches for a `command` land profile, from the
# declared lockfiles alone, before the gate runs offline (the "land any stack" design).
#
#   land-fetch.sh <objects.git> <workdir> <pre> <head>
#
# jkb's land gate embeds this file (`jkb_types::exec::land::FETCH_SCRIPT`), writes its own copy 0444
# and hash-checks it, and runs it in the FETCH jail: network bounded by the container's egress
# firewall, the object store read-only, and only <workdir> (scratch, removed after), the gems cache,
# the pnpm store and this landing's pnpm cache writable. It never runs the candidate's code: no
# Gemfile is evaluated, no package script runs, and nothing in the candidate's tree configures a
# fetch tool.
#
# The environment (the gate's jail builds it from an allowlist):
#   LF_FETCH   the declared fetchers, space-separated: `bundler:<dir>` and `pnpm:<dir>` (`.` the root)
#   LF_GEMS    the gems cache (absolute): the bundler fetcher's downloads, `<full_name>.gem`
#   LF_PAUSES  the pauses between a tool's tries, in seconds (default `10 30`)
#   pnpm's settings in both spellings, `npm_config_*` for pnpm 10 and `pnpm_config_*` for pnpm 11
#   (which reads no other): the store, the registry and never switching pnpm
#   (`npm_config_manage_package_manager_versions` / `pnpm_config_pm_on_fail`), and
#   `pnpm_config_cache_dir`, this landing's pnpm cache, where pnpm 11 records the supply-chain
#   verdict (`lockfile-verified.jsonl`) its offline gate looks up by the lockfile's content
#
# Exit codes, which the gate maps in its own words (never from this script's text):
#   0   fetched
#   10  a registry did not accept a connection: refused, nothing judged, the candidate not blamed
#   11  a lockfile names a source other than https://rubygems.org/ (GIT, PATH, another remote)
#   2   a fetch failed with the registries answering: the candidate's lockfile (an eject at `fetch`)
#   3   this script could not use what it was given
set -u

# THE CALLER'S REPOSITORY SELECTION, DROPPED BEFORE ANY GIT RUNS (`gitrepo::REPO_SELECTION_VARS`, as
# merge-queue.sh drops them): the fetch jail's environment is an allowlist already, and this holds
# the script to the same rule when it is run anywhere else.
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR \
      GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES

OBJ="${1:?usage: land-fetch.sh <objects.git> <workdir> <pre> <head>}"
WORK="${2:?missing <workdir>}"
PRE="${3:?missing <pre>}"
HEAD="${4:?missing <head>}"
FETCH="${LF_FETCH:-}"
GEMS="${LF_GEMS:-}"
PAUSES="${LF_PAUSES:-10 30}"
case "$PAUSES" in *[!0-9\ ]*) PAUSES="10 30" ;; esac
ATTEMPTS=3

say() { echo "land-fetch: $*"; }
die() { say "$2"; exit "$1"; }

for oid in "$PRE" "$HEAD"; do
  case "$oid" in *[!0-9a-f]* | '') die 3 "not a commit id: $oid" ;; esac
done
case "$GEMS" in /*) ;; *) [ -z "$GEMS" ] || die 3 "LF_GEMS is not absolute: $GEMS" ;; esac
[ -d "$WORK" ] || die 3 "no work directory $WORK"

# git on the object store alone: no hooks, no transport, no config of anyone's.
_git() {
  env -u GIT_DIR -u GIT_WORK_TREE -u GIT_COMMON_DIR \
      -u GIT_INDEX_FILE -u GIT_OBJECT_DIRECTORY -u GIT_ALTERNATE_OBJECT_DIRECTORIES \
      GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null \
      git -c core.hooksPath=/dev/null -c protocol.allow=never --git-dir="$OBJ" "$@"
}

# The declared fetchers, each checked as the profile's parser checks a directory: `.` alone is the
# repository's root (`./`, `./x`, `x/.` stay refused, so a directory has one spelling).
BUNDLER_DIRS=()
PNPM_DIRS=()
for spec in $FETCH; do
  dir="${spec#*:}"
  case "$dir" in
    .) ;;
    '' | /* | -* | *..* | *//* | */ | */./* | ./* | */. | *[!A-Za-z0-9._/-]*)
      die 3 "the fetch directory \`$dir\` is not a plain relative path" ;;
  esac
  case "$spec" in
    bundler:*) BUNDLER_DIRS+=("$dir") ;;
    pnpm:*) PNPM_DIRS+=("$dir") ;;
    *) die 3 "unknown fetcher \`$spec\`" ;;
  esac
done
[ "${#BUNDLER_DIRS[@]}" -eq 0 ] || [ -n "$GEMS" ] || die 3 "a bundler fetch needs LF_GEMS"

# 1. EXPORT ONLY THE DECLARED LOCKFILES, from PRE and from HEAD, and on pnpm 11 their clean three-way
# merge when both changed a pnpm lockfile (below): every line of the graft's textually merged
# lockfile comes from one of these. Each is read as a blob and written as a regular file, so
# a symlink in the tree is its link text and no `.npmrc`, `pnpm-workspace.yaml` or `.bundle/config`
# is ever beside it. A lockfile the head lacks is the candidate's (exit 2); one the base lacks is new.
# rel_lock <dir> <lockfile name>: the lockfile's path in the tree, the bare name at the root. Never
# `./<name>`: `<rev>:./x` is git's path relative to the CURRENT directory, not the tree's root.
rel_lock() { if [ "$1" = . ]; then printf '%s' "$2"; else printf '%s/%s' "$1" "$2"; fi; }
export_lock() { # <side> <oid> <dir> <lockfile name>
  local side="$1" oid="$2" dir="$3" name="$4" out rel
  rel="$(rel_lock "$dir" "$name")"
  _git cat-file -e "$oid:$rel" 2>/dev/null || return 1
  out="$WORK/$side/$dir"
  mkdir -p "$out" || die 3 "cannot make $out"
  _git cat-file blob "$oid:$rel" >"$out/$name" || die 3 "cannot export $rel from $oid"
  return 0
}
for dir in ${BUNDLER_DIRS[@]+"${BUNDLER_DIRS[@]}"}; do
  export_lock head "$HEAD" "$dir" Gemfile.lock || die 2 "the head has no $(rel_lock "$dir" Gemfile.lock), which the land profile declares"
  export_lock pre "$PRE" "$dir" Gemfile.lock || true
done
for dir in ${PNPM_DIRS[@]+"${PNPM_DIRS[@]}"}; do
  export_lock head "$HEAD" "$dir" pnpm-lock.yaml || die 2 "the head has no $(rel_lock "$dir" pnpm-lock.yaml), which the land profile declares"
  export_lock pre "$PRE" "$dir" pnpm-lock.yaml || true
done

# The MERGED pnpm lockfile, on pnpm 11 only. pnpm 11 verifies a frozen install's lockfile against
# its supply-chain policy, and offline the gate passes only on a verdict cached for that lockfile's
# content. When the base and the candidate both changed a lockfile since their merge base, the
# graft's lockfile is a third text with no verdict, and the offline gate would eject a clean merge.
# So its clean three-way merge (`git merge-file`, no config of anyone's) is fetched too, kept only if
# it differs from both sides; a conflict is the graft step's to rule on. pnpm 10 has no verdict cache
# and is left as it was. A graft that replays to another text still fails the gate, closed.
pnpm_major() { # the pinned pnpm's major version, empty when it cannot say ($WORK has no package.json)
  local v
  v="$(cd "$WORK" && pnpm --version 2>/dev/null)" || return 0
  v="${v%%.*}"
  case "$v" in '' | *[!0-9]*) return 0 ;; esac
  printf '%s' "$v"
}
merged_lock() { # <dir>
  local dir="$1" rel bases base oid m out
  rel="$(rel_lock "$dir" pnpm-lock.yaml)"
  bases="$(_git merge-base --all "$PRE" "$HEAD" 2>/dev/null)" || return 0
  [ -n "$bases" ] && [ "$(printf '%s\n' "$bases" | wc -l)" -eq 1 ] || return 0
  base="$bases"
  for oid in "$base" "$PRE" "$HEAD"; do
    _git cat-file -e "$oid:$rel" 2>/dev/null || return 0
  done
  m="$WORK/.merge/$dir"
  mkdir -p "$m" || die 3 "cannot make $m"
  _git cat-file blob "$base:$rel" >"$m/base" || die 3 "cannot export $rel from $base"
  _git cat-file blob "$PRE:$rel" >"$m/pre" || die 3 "cannot export $rel from $PRE"
  _git cat-file blob "$HEAD:$rel" >"$m/head" || die 3 "cannot export $rel from $HEAD"
  if ! _git merge-file -p "$m/pre" "$m/base" "$m/head" >"$m/merged" 2>/dev/null \
      || cmp -s "$m/merged" "$m/pre" || cmp -s "$m/merged" "$m/head"; then
    rm -f "$m/merged"
    return 0
  fi
  out="$WORK/merged/$dir"
  mkdir -p "$out" || die 3 "cannot make $out"
  mv -f "$m/merged" "$out/pnpm-lock.yaml" || die 3 "cannot keep the merged $rel"
}
PNPM_MAJOR=""
[ "${#PNPM_DIRS[@]}" -eq 0 ] || PNPM_MAJOR="$(pnpm_major)"
if [ -n "$PNPM_MAJOR" ] && [ "$PNPM_MAJOR" -ge 11 ]; then
  for dir in "${PNPM_DIRS[@]}"; do
    merged_lock "$dir"
  done
fi

# 2. THE REGISTRIES ANSWER, before any fetch: a connection is the question, not the status (no -f).
# `-q` first, so no .curlrc is read.
HOSTS=()
[ "${#BUNDLER_DIRS[@]}" -gt 0 ] && HOSTS+=("https://rubygems.org/")
[ "${#PNPM_DIRS[@]}" -gt 0 ] && HOSTS+=("https://registry.npmjs.org/")
reachable() {
  local url msg
  for url in ${HOSTS[@]+"${HOSTS[@]}"}; do
    if ! msg="$(curl -q -sS -o /dev/null --connect-timeout 10 --max-time 20 "$url" 2>&1)"; then
      msg="$(printf '%s' "$msg" | head -1 | LC_ALL=C tr -d '\000-\037\177' | cut -c1-200)"
      say "${url#https://}: ${msg:-curl failed}"
      return 1
    fi
  done
  return 0
}
reachable || die 10 "a registry did not accept a connection; nothing was fetched"

# tries <what> <command…> — up to $ATTEMPTS tries, $PAUSES apart; then the registries are asked
# again: unreachable is 10, answering is the candidate's (2).
tries() {
  local what="$1" i=0 pauses
  shift
  read -ra pauses <<<"$PAUSES"
  while [ "$i" -lt "$ATTEMPTS" ]; do
    i=$((i + 1))
    say "$what (try $i of $ATTEMPTS)"
    "$@" && return 0
    [ "$i" -lt "$ATTEMPTS" ] && sleep "${pauses[$((i - 1))]:-0}"
  done
  reachable || die 10 "a registry stopped accepting connections during $what"
  die 2 "$what failed with the registries answering"
}

# 3. pnpm: the PINNED pnpm (first on PATH), scripts off by flag so nothing outranks it, in each
# exported lock directory alone: the base's, the head's and the merged one's, when there is one.
pnpm_fetch() { (cd "$1" && pnpm fetch --ignore-scripts); }
for side in pre head merged; do
  for dir in ${PNPM_DIRS[@]+"${PNPM_DIRS[@]}"}; do
    [ -f "$WORK/$side/$dir/pnpm-lock.yaml" ] || continue
    tries "pnpm fetch of $(rel_lock "$dir" pnpm-lock.yaml) ($side)" pnpm_fetch "$WORK/$side/$dir"
  done
done

# 4. bundler: the lockfile PARSED (Bundler::LockfileParser reads data; no Gemfile is evaluated), every
# source refused but https://rubygems.org/ (exit 11), and each spec for this platform listed as
# `<full_name> <sha256 or ->`, the sha256 from a CHECKSUMS section when the lockfile has one.
# shellcheck disable=SC2016 # Ruby, not shell
RUBY_LIST='
require "bundler"
text = File.read(ARGV[0])
# Every top-level section is classified BEFORE the parser sees it: a PATH source makes the parser ask
# for a Gemfile above the working directory (Bundler::GemfileNotFound) and a PLUGIN SOURCE raises
# Bundler::Plugin::UnknownSourceError, either of which would otherwise exit 1 and read as the
# candidate broken lockfile. Only rubygems.org sources and bookkeeping are fetched.
known = ["GEM", "PLATFORMS", "DEPENDENCIES", "CHECKSUMS", "RUBY VERSION", "BUNDLED WITH"]
text.each_line do |l|
  next unless l =~ /\A[A-Z]/
  section = l.strip
  next if known.include?(section)
  warn "land-fetch: unsupported lockfile section: #{section[0, 200]}"
  exit 11
end
begin
  lf = Bundler::LockfileParser.new(text)
rescue Bundler::GemfileNotFound, Bundler::PathError, Bundler::GitError => e
  warn "land-fetch: unsupported lockfile source: #{e.class}"
  exit 11
rescue StandardError => e
  raise unless defined?(Bundler::Plugin::UnknownSourceError) && e.is_a?(Bundler::Plugin::UnknownSourceError)
  warn "land-fetch: unsupported lockfile source: #{e.class}"
  exit 11
end
lf.sources.each do |s|
  ok = s.is_a?(Bundler::Source::Rubygems) &&
       s.remotes.all? { |r| r.to_s.sub(%r{/+\z}, "/") == "https://rubygems.org/" }
  unless ok
    where = s.respond_to?(:remotes) ? s.remotes.map(&:to_s).join(", ") : (s.options["uri"] || s.options["path"]).to_s
    warn "land-fetch: unsupported lockfile source: #{s.class.name.split("::").last} #{where[0, 200]}"
    exit 11
  end
end
sums = {}
in_sums = false
text.each_line do |l|
  if l =~ /\A[A-Z]/
    in_sums = l.strip == "CHECKSUMS"
    next
  end
  next unless in_sums
  if (m = l.match(/\A {2,4}([^ ]+) \(([^)]+)\)(?: sha256=([0-9a-f]{64}))?/))
    sums["#{m[1]}-#{m[2]}"] = m[3] if m[3]
  end
end
local = Gem::Platform.local
lf.specs.each do |s|
  pl = s.platform.to_s
  next unless pl == "ruby" || Gem::Platform.new(pl) === local
  full = s.full_name
  puts "#{full} #{sums[full] || "-"}"
end
'
gem_get() { # <full_name> <sha256 or ->
  local full="$1" sum="$2" tmp got
  tmp="$GEMS/.part.$full.$$"
  rm -f "$tmp"
  curl -q -fsSL --proto '=https' --connect-timeout 10 --max-time 300 -o "$tmp" \
    "https://rubygems.org/gems/$full.gem" || { rm -f "$tmp"; return 1; }
  if [ "$sum" != - ]; then
    got="$(sha256sum "$tmp" | cut -c1-64)"
    if [ "$got" != "$sum" ]; then
      rm -f "$tmp"
      die 2 "$full.gem's sha256 is $got, not the $sum its lockfile's CHECKSUMS records"
    fi
  fi
  mv -f "$tmp" "$GEMS/$full.gem"
}
for side in pre head; do
  for dir in ${BUNDLER_DIRS[@]+"${BUNDLER_DIRS[@]}"}; do
    lock="$WORK/$side/$dir/Gemfile.lock"
    [ -f "$lock" ] || continue
    rel="$(rel_lock "$dir" Gemfile.lock)"
    list="$(ruby -e "$RUBY_LIST" "$lock")"
    rc=$?
    [ "$rc" -eq 11 ] && die 11 "$rel ($side) names a source other than https://rubygems.org/"
    [ "$rc" -eq 0 ] || die 2 "$rel ($side) could not be parsed (ruby exited $rc)"
    while read -r full sum; do
      [ -n "$full" ] || continue
      case "$full" in
        *[!A-Za-z0-9._-]* | .* | -*) die 2 "$rel ($side) names a gem \`$full\` jkb will not fetch" ;;
      esac
      case "$sum" in - | [0-9a-f]*) ;; *) die 2 "a malformed checksum for $full" ;; esac
      if [ -f "$GEMS/$full.gem" ]; then
        if [ "$sum" != - ] && [ "$(sha256sum "$GEMS/$full.gem" | cut -c1-64)" != "$sum" ]; then
          rm -f "$GEMS/$full.gem"
        else
          continue
        fi
      fi
      tries "download of $full.gem" gem_get "$full" "$sum"
    done <<<"$list"
  done
done
say "fetched"
exit 0
