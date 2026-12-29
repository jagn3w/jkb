#!/usr/bin/env bash
# fast-tier-paths: scripts/scrub-scan* scripts/tests/scrub-scan.test.sh
# scripts/scrub-scan.sh: the guard that keeps personal identifiers out of a public repository.
#
# Every value here is a stand-in, planted in a throwaway repository. THIS FILE IS ITSELF SCANNED (the
# gate runs `scrub-scan.sh --tree` over the whole repository), so each value a structural rule must
# catch is written in two pieces and joined at run time: written whole, the stand-in would be a
# finding in this file.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work/home"
unset JKB_SCRUB_DENYLIST

# The stand-ins, one per kind the 2026-12-18 audit found.
s_email="zed.qux""@""gmail.com"
s_home="/Use""rs/zedka"
s_host="Zeds-M""BP.local"
s_user="zedkaq"

# mkrepo <name> — a repository holding the scanner and its allow file, its path in $r.
mkrepo() {
    r="$work/$1"
    rm -rf "$r"
    mkdir -p "$r/scripts"
    cp "$repo_root/scripts/scrub-scan.sh" "$repo_root/scripts/scrub-scan.allow" "$r/scripts/"
    git_q -C "$r" init -q -b main
}

commit_all() {
    git_q -C "$r" add -A && git_q -C "$r" commit -qm "${1:-plant}"
}

# scan <arg>… — run the planted scanner in $r; stdout in $out, stderr in $err, exit status in $rc.
scan() {
    out="$(cd "$r" && bash scripts/scrub-scan.sh "$@" 2>"$work/err")"
    rc=$?
    err="$(cat "$work/err")"
}

plant_audit_kinds() {
    mkrepo "$1"
    mkdir -p "$r/src" "$r/crates/notify" "$r/tests"
    printf '[package]\nname = "x"\nauthors = ["Zed Qux <%s>"]\n' "$s_email" >"$r/Cargo.toml"
    printf 'const P: &str = "%s/repos";\n' "$s_home" >"$r/src/paths.rs"
    printf '#[test]\nfn host() { let h = "%s"; }\n' "$s_host" >"$r/crates/notify/tests.rs"
    printf '{"branch": "%s/feature"}\n' "$s_user" >"$r/tests/fixture.json"
    printf '# the stand-ins\n%s\n' "$s_user" >"$work/deny-audit"
    commit_all
}

case_audit_kinds_caught() {
    local want mode bad=""
    plant_audit_kinds audit
    want="$(printf '%s\n' "Cargo.toml:3: email" "crates/notify/tests.rs:2: mac-hostname" \
        "src/paths.rs:1: home-path" "tests/fixture.json:1: denylist entry #2")"
    for mode in "--tree HEAD" "--tree"; do
        # shellcheck disable=SC2086
        JKB_SCRUB_DENYLIST="$work/deny-audit" scan $mode
        [ "$rc" = 1 ] || bad="$bad [$mode: exit $rc, wanted 1]"
        [ "$out" = "$want" ] || bad="$bad [$mode: findings were: $(tr '\n' '|' <<<"$out")]"
        case "$err" in *"4 finding(s)"*) ;; *) bad="$bad [$mode: no count on stderr: $err]" ;; esac
    done
    [ -z "$bad" ] && ok "each kind the audit found is one <path>:<line>: <kind> finding, exit 1" \
        || fail "audit kinds" "$bad"
}

case_placeholders_pass() {
    mkrepo placeholders
    cat >"$r/fixtures.txt" <<'EOF'
/Users/me/repos/jkb and /Users/meme
/Users/opop/repos
/Users/a--b/x
/Users/u and /Users/j and /Users/o/x
/Users/runner/work and /Users/someonesomeone
https://api.github.com/users/octocat and /USERS/me
mail x@example.com and a@b.example and c@d.invalid and e@f.test and g@h.localhost
remote git@github.com:o/r.git
url https://user:pw@github.com/o/r and https://user@pipelines.actions.githubusercontent.com/x
Co-Authored-By: Claude <noreply@anthropic.com>
1+octo@users.noreply.github.com
"# mine\ngit@github.com:me/a.git\n"
h.local and myhost.local
EOF
    commit_all
    scan --tree HEAD
    [ "$rc" = 0 ] && [ -z "$out" ] && ok "the design's placeholders and allowlisted addresses pass" \
        || fail "placeholders" "exit $rc: $(tr '\n' '|' <<<"$out")"
}

case_output_never_prints_value() {
    local all v bad=""
    plant_audit_kinds noprint
    git_q -C "$r" commit -q --allow-empty -m "fix $s_user via $s_email on $s_host"
    JKB_SCRUB_DENYLIST="$work/deny-audit" scan --tree HEAD --messages HEAD~1..HEAD
    all="$out$err"
    [ "$rc" = 1 ] || bad="$bad [exit $rc, wanted 1]"
    for v in "$s_user" "$s_email" "$s_host" "zedka" "Zed Qux"; do
        grep -qiF -e "$v" <<<"$all" && bad="$bad [the output prints a planted value]"
    done
    case "$out" in *"commit "*": denylist entry #2"*) ;; *) bad="$bad [no message finding]" ;; esac
    [ -z "$bad" ] && ok "no finding, count or message prints a matched value" \
        || fail "output never prints a value" "$bad"
}

case_denylist_hygiene() {
    local bad=""
    mkrepo hygiene
    # The comment's own text is in the tree, so a comment read as an entry is a finding.
    printf 'line one\nline two # a comment\n\n  indented\n' >"$r/notes.txt"
    commit_all
    printf '\n# a comment\n   \n\t\n%s\n' "$s_user" >"$work/deny-blank"
    JKB_SCRUB_DENYLIST="$work/deny-blank" scan --tree HEAD
    [ "$rc" = 0 ] && [ -z "$out" ] || bad="$bad [blank or comment lines matched: exit $rc, $(tr '\n' '|' <<<"$out")]"

    printf '%s\nabc\n' "$s_user" >"$work/deny-short"
    JKB_SCRUB_DENYLIST="$work/deny-short" scan --tree HEAD
    [ "$rc" = 2 ] || bad="$bad [a 3-character entry: exit $rc, wanted 2]"
    case "$err" in *"line 2"*) ;; *) bad="$bad [the short entry's refusal names no line 2: $err]" ;; esac
    grep -qF abc <<<"$err" && bad="$bad [the refusal prints the short entry]"

    mkdir -p "$work/deny-dir"
    JKB_SCRUB_DENYLIST="$work/deny-dir" scan --tree HEAD
    [ "$rc" = 2 ] || bad="$bad [a directory as the denylist: exit $rc, wanted 2]"
    if [ "$(id -u)" != 0 ]; then
        printf '%s\n' "$s_user" >"$work/deny-locked"
        chmod 000 "$work/deny-locked"
        JKB_SCRUB_DENYLIST="$work/deny-locked" scan --tree HEAD
        [ "$rc" = 2 ] || bad="$bad [an unreadable denylist: exit $rc, wanted 2]"
        chmod 600 "$work/deny-locked"
    fi
    JKB_SCRUB_DENYLIST="$work/no-such-file" scan --tree HEAD
    [ "$rc" = 2 ] || bad="$bad [JKB_SCRUB_DENYLIST naming no file: exit $rc, wanted 2]"

    # No denylist at all: the skip is said, and the structural rules still run.
    printf 'author %s\n' "$s_email" >"$r/author.txt"
    commit_all
    scan --tree HEAD
    [ "$rc" = 1 ] && [ "$out" = "author.txt:1: email" ] || bad="$bad [no denylist: exit $rc, $(tr '\n' '|' <<<"$out")]"
    case "$err" in *"no denylist; value rules skipped (structural rules only)"*) ;; *) bad="$bad [no skip line: $err]" ;; esac

    # The default path is ~/.jkb/scrub-denylist.
    printf '%s\n' "$s_user" >"$r/user.txt"
    commit_all
    mkdir -p "$HOME/.jkb"
    printf '%s\n' "$s_user" >"$HOME/.jkb/scrub-denylist"
    scan --tree HEAD
    rm -f "$HOME/.jkb/scrub-denylist"
    case "$out" in *"user.txt:1: denylist entry #1"*) ;; *) bad="$bad [~/.jkb/scrub-denylist not read: $(tr '\n' '|' <<<"$out")]" ;; esac

    [ -z "$bad" ] && ok "denylist: blank and comment lines ignored, short or unreadable refused, none is a stated skip" \
        || fail "denylist hygiene" "$bad"
}

case_messages() {
    local bad="" base inside outside
    mkrepo messages
    printf 'x\n' >"$r/a.txt"
    commit_all
    git_q -C "$r" commit -q --allow-empty -m "outside the range: $s_user"
    outside="$(git -C "$r" rev-parse --short HEAD)"
    base="$(git -C "$r" rev-parse HEAD)"
    git_q -C "$r" commit -q --allow-empty -m "$(printf 'inside the range\n\nbranch %s/x\n\nCo-Authored-By: Claude <noreply@anthropic.com>' "$s_user")"
    inside="$(git -C "$r" rev-parse --short HEAD)"
    git_q -C "$r" commit -q --allow-empty -m "$(printf 'a clean one\n\nsee x@example.com')"
    printf '%s\n' "$s_user" >"$work/deny-msg"
    JKB_SCRUB_DENYLIST="$work/deny-msg" scan --messages "$base..HEAD"
    [ "$rc" = 1 ] || bad="$bad [exit $rc, wanted 1]"
    [ "$out" = "commit $inside: denylist entry #1" ] || bad="$bad [findings were: $(tr '\n' '|' <<<"$out")]"
    grep -qF "$outside" <<<"$out" && bad="$bad [a commit outside the range was reported]"
    # An allowed address first on the line must not hide the one after it.
    git_q -C "$r" commit -q --allow-empty -m "mail x@example.com, then $s_email"
    JKB_SCRUB_DENYLIST="$work/deny-msg" scan --messages HEAD~1..HEAD
    [ "$out" = "commit $(git -C "$r" rev-parse --short HEAD): email" ] || bad="$bad [a structural kind in a message: $(tr '\n' '|' <<<"$out")]"
    scan --messages no-such-ref..HEAD
    [ "$rc" = 2 ] || bad="$bad [an unreadable range: exit $rc, wanted 2]"
    [ -z "$bad" ] && ok "--messages reports commit <sha>: <kind> for the range, and nothing outside it" \
        || fail "messages" "$bad"
}

case_allow_file() {
    local bad=""
    mkrepo allow
    mkdir -p "$r/vendor"
    printf 'by %s\n' "$s_email" >"$r/vendor/a.txt"
    printf 'by %s\n' "$s_user" >"$r/vendor/b.txt"
    printf 'by %s\n' "$s_email" >"$r/c.txt"
    printf 'email vendor/*  # third-party authors\n' >>"$r/scripts/scrub-scan.allow"
    commit_all
    printf '%s\n' "$s_user" >"$work/deny-allow"
    JKB_SCRUB_DENYLIST="$work/deny-allow" scan --tree HEAD
    [ "$out" = "$(printf '%s\n' "c.txt:1: email" "vendor/b.txt:1: denylist entry #1")" ] \
        || bad="$bad [findings were: $(tr '\n' '|' <<<"$out")]"
    printf 'denylist vendor/*  # not a structural kind\n' >>"$r/scripts/scrub-scan.allow"
    scan --tree HEAD
    [ "$rc" = 2 ] || bad="$bad [an exemption for a value rule: exit $rc, wanted 2]"
    # Errors name the allow file relative to the repository, never by an absolute path (which holds
    # the home directory this guard keeps out of logs).
    case "$err" in "scrub-scan: scripts/scrub-scan.allow:6: "*) ;; *) bad="$bad [the error does not name scripts/scrub-scan.allow:6: $err]" ;; esac
    grep -qF "$work" <<<"$err" && bad="$bad [the error prints an absolute path]"
    printf 'email vendor/*\n' >"$r/scripts/scrub-scan.allow"
    scan --tree HEAD
    [ "$rc" = 2 ] || bad="$bad [an exemption with no reason: exit $rc, wanted 2]"
    case "$err" in "scrub-scan: scripts/scrub-scan.allow:1: "*) ;; *) bad="$bad [the error does not name scripts/scrub-scan.allow:1: $err]" ;; esac
    if [ "$(id -u)" != 0 ]; then
        chmod 000 "$r/scripts/scrub-scan.allow"
        scan --tree HEAD
        chmod 644 "$r/scripts/scrub-scan.allow"
        [ "$rc" = 2 ] && [ "$err" = "scrub-scan: cannot read scripts/scrub-scan.allow" ] \
            || bad="$bad [an unreadable allow file: exit $rc, $err]"
    fi
    [ -z "$bad" ] && ok "an allow entry exempts its structural kind under its glob, never a value rule" \
        || fail "allow file" "$bad"
}

case_case_insensitive() {
    local bad="" upper
    upper="$(tr '[:lower:]' '[:upper:]' <<<"$s_user")"
    mkrepo nocase
    printf 'on %s\n' "$upper" >"$r/a.txt"
    commit_all "branch $upper/x"
    printf 'ZedKaQ\n' >"$work/deny-case"
    JKB_SCRUB_DENYLIST="$work/deny-case" scan --tree HEAD --messages HEAD
    [ "$rc" = 1 ] && [ "$out" = "$(printf '%s\n' "a.txt:1: denylist entry #1" \
        "commit $(git -C "$r" rev-parse --short HEAD): denylist entry #1")" ] \
        || bad="$bad [the denylist: exit $rc, $(tr '\n' '|' <<<"$out")]"
    mkrepo nocase-host
    printf 'host %s\n' "$(tr '[:upper:]' '[:lower:]' <<<"$s_host")" >"$r/a.txt"
    commit_all "on $(tr '[:upper:]' '[:lower:]' <<<"$s_host")"
    scan --tree HEAD --messages HEAD
    [ "$rc" = 1 ] && [ "$out" = "$(printf '%s\n' "a.txt:1: mac-hostname" \
        "commit $(git -C "$r" rev-parse --short HEAD): mac-hostname")" ] \
        || bad="$bad [a lower-case host name: exit $rc, $(tr '\n' '|' <<<"$out")]"
    [ -z "$bad" ] && ok "the rules match whatever the case, in the tree and in messages" \
        || fail "case-insensitive" "$bad"
}

case_git_identity() {
    local bad=""
    mkrepo identity
    printf 'by Zed Quxley\n' >"$r/a.txt"
    commit_all
    git -C "$r" config user.name "Zed Quxley"
    git -C "$r" config user.email "t@example.com"
    scan --tree HEAD
    [ "$rc" = 1 ] && [ "$out" = "a.txt:1: git user.name" ] || bad="$bad [user.name: exit $rc, $(tr '\n' '|' <<<"$out")]"
    grep -qF "Quxley" <<<"$out$err" && bad="$bad [the output prints user.name]"
    git -C "$r" config user.name "me"
    scan --tree HEAD
    [ "$rc" = 0 ] || bad="$bad [a placeholder user.name was matched: exit $rc]"
    [ -z "$bad" ] && ok "git user.name is a value rule when it is set and not a placeholder" \
        || fail "git identity" "$bad"
}

# An allowed address or URL login must not hide a Mac host name inside it, in the tree or in a
# message: a single combined grep yields one match per stretch, so these three passed unseen.
case_host_inside_allowed_match() {
    local bad="" sha
    mkrepo inside
    printf 'remote git@%s:repo\n' "$s_host" >"$r/a.txt"
    printf 'remote ssh://git@%s/repo\n' "$s_host" >"$r/b.txt"
    printf 'mirror http://u:pw@%s:8080/\n' "$s_host" >"$r/c.txt"
    commit_all "$(printf 'remotes\n\ngit@%s:repo\nssh://git@%s/repo' "$s_host" "$s_host")"
    sha="$(git -C "$r" rev-parse --short HEAD)"
    scan --tree HEAD --messages HEAD
    [ "$rc" = 1 ] || bad="$bad [exit $rc, wanted 1]"
    # The http form is also an email finding: its host is no forge and no reserved domain.
    [ "$out" = "$(printf '%s\n' "a.txt:1: mac-hostname" "b.txt:1: mac-hostname" "c.txt:1: email" \
        "c.txt:1: mac-hostname" "commit $sha: mac-hostname")" ] || bad="$bad [findings were: $(tr '\n' '|' <<<"$out")]"
    [ -z "$bad" ] && ok "a host name inside an allowed address or URL login is still a finding" \
        || fail "host inside an allowed match" "$bad"
}

# A URL login is allowed only at a forge or a reserved host, and never when the login is itself an
# encoded address.
case_url_login() {
    local bad="" provider="gmail"".com"
    mkrepo urllogin
    printf 'ftp://zed.qux@%s/x\n' "$provider" >"$r/a.txt"
    printf 'https://zed.qux%%40%s:tok@''github.com/o/r\n' "$provider" >"$r/b.txt"
    printf 'https://user:tok@github.com/o/r and https://u@x.example.com/ and ssh://git@gitlab.com/o/r\n' >"$r/c.txt"
    commit_all
    scan --tree HEAD
    [ "$rc" = 1 ] && [ "$out" = "$(printf '%s\n' "a.txt:1: email" "b.txt:1: email")" ] \
        || bad="$bad [exit $rc: $(tr '\n' '|' <<<"$out")]"
    [ -z "$bad" ] && ok "a URL login at a mail provider, or encoding an address, is an email finding" \
        || fail "URL login" "$bad"
}

# A path that itself breaks a rule is redacted in every finding, and is a finding of its own.
case_path_redacted() {
    local bad="" p1 p2 h1 h2 want
    mkrepo paths
    p1="notes-$s_user.md"
    p2="$s_email.txt"
    printf 'by %s\n' "$s_email" >"$r/$p1"
    printf 'nothing here\n' >"$r/$p2"
    commit_all
    h1="$(printf '%s' "$p1" | git hash-object --stdin | cut -c1-12)"
    h2="$(printf '%s' "$p2" | git hash-object --stdin | cut -c1-12)"
    printf '%s\n' "$s_user" >"$work/deny-paths"
    for mode in "--tree HEAD" "--tree"; do
        # shellcheck disable=SC2086
        JKB_SCRUB_DENYLIST="$work/deny-paths" scan $mode
        want="$(printf '%s\n' "[redacted path $h1]: denylist entry #1 in the path" \
            "[redacted path $h1]:1: email" "[redacted path $h2]: email in the path" | LC_ALL=C sort)"
        [ "$rc" = 1 ] && [ "$out" = "$want" ] || bad="$bad [$mode: exit $rc: $(tr '\n' '|' <<<"$out")]"
        grep -qiF -e "$s_user" -e "$s_email" <<<"$out$err" && bad="$bad [$mode: a path's value was printed]"
    done
    [ -z "$bad" ] && ok "a path holding a value is redacted to its hash and reported as a finding" \
        || fail "path redaction" "$bad"
}

# A `~` entry matches a whole word only, in file text, paths and messages; a plain one stays a
# substring. The word is made up: no real name belongs in this file.
case_whole_word() {
    local bad="" h want base m1 m2
    mkrepo words
    mkdir -p "$r/src" "$r/notes"
    printf 'zorvik\n' >"$r/bare.txt"
    printf 'see Zorvik'"'"'s notes\n' >"$r/possessive.txt"
    printf 'asked (ZORVIK), then left\n' >"$r/punct.txt"
    printf 'ends with zorvik\nzorvik.starts\n' >"$r/bounds.txt"
    printf 'fooZorvikBar then zorvik\n' >"$r/later.txt"
    printf 'let fooZorvikBar = zorvikEnv;\nfoo_zorvik_bar and zorvik_x and x9zorvik\n' >"$r/src/ident.rs"
    printf 'nothing\n' >"$r/src/fooZorvikBar.rs"
    printf 'nothing\n' >"$r/notes/zorvik-notes.md"
    printf 'an xplainqx here\n' >"$r/plain.txt"
    commit_all
    base="$(git -C "$r" rev-parse HEAD)"
    git_q -C "$r" commit -q --allow-empty -m "fix zorvikEnv and foo_zorvik"
    m1="$(git -C "$r" rev-parse --short HEAD)"
    git_q -C "$r" commit -q --allow-empty -m "thanks to Zorvik's review"
    m2="$(git -C "$r" rev-parse --short HEAD)"
    printf '# words\n  ~zorvik  \nplainq\n' >"$work/deny-words"
    h="$(printf '%s' "notes/zorvik-notes.md" | git hash-object --stdin | cut -c1-12)"
    want="$(printf '%s\n' "bare.txt:1: denylist entry #2" "bounds.txt:1: denylist entry #2" \
        "bounds.txt:2: denylist entry #2" "later.txt:1: denylist entry #2" \
        "plain.txt:1: denylist entry #3" "possessive.txt:1: denylist entry #2" \
        "punct.txt:1: denylist entry #2" "[redacted path $h]: denylist entry #2 in the path" \
        "commit $m2: denylist entry #2" | LC_ALL=C sort)"
    for mode in "--tree HEAD" "--tree"; do
        # shellcheck disable=SC2086
        JKB_SCRUB_DENYLIST="$work/deny-words" scan $mode --messages "$base..HEAD"
        [ "$rc" = 1 ] && [ "$out" = "$want" ] || bad="$bad [$mode: exit $rc: $(tr '\n' '|' <<<"$out")]"
        grep -qiF -e zorvik -e plainq <<<"$out$err" && bad="$bad [$mode: a matched value was printed]"
    done
    [ -n "$m1" ] || bad="$bad [no identifier-only commit]"

    printf '~abc\n' >"$work/deny-word-short"
    JKB_SCRUB_DENYLIST="$work/deny-word-short" scan --tree HEAD
    [ "$rc" = 2 ] || bad="$bad [a 3-character whole-word entry: exit $rc, wanted 2]"
    case "$err" in *"line 1"*) ;; *) bad="$bad [the short entry's refusal names no line 1: $err]" ;; esac
    printf '~ \n' >"$work/deny-word-empty"
    JKB_SCRUB_DENYLIST="$work/deny-word-empty" scan --tree HEAD
    [ "$rc" = 2 ] || bad="$bad [a bare ~ entry: exit $rc, wanted 2]"
    [ -z "$bad" ] && ok "a ~ entry matches whole words in text, paths and messages; a plain one is a substring" \
        || fail "whole-word entries" "$bad"
}

# A non-ASCII neighbour is not a word character in any of the three places: `git grep -w` counts
# ASCII alphanumerics and `_` only, and the bash test for paths and messages must agree with it
# under a UTF-8 locale too, where `[A-Za-z]` follows collation and takes in an accented letter.
# A non-ASCII letter in the entry folds as the locale folds it, in all three places alike: in a
# UTF-8 locale `~zo<e-diaeresis>x` finds `ZO<E-diaeresis>X`, and in C it finds it nowhere.
# The non-ASCII bytes are written as escapes so this file stays ASCII.
case_whole_word_locales() {
    local bad="" e lo up loc p q h hq want_c want_utf want base m1 m2 used=""
    e="$(printf '\303\251')"
    lo="$(printf 'zo\303\253x')"
    up="$(printf 'ZO\303\213X')"
    mkrepo wordloc
    mkdir -p "$r/d2" "$r/d3"
    p="d2/zorvik${e}n"
    q="d3/$up.md"
    printf 'caf%s zorvik%sn\n' "$e" "$e" >"$r/c.txt"
    printf 'see %s here\n' "$up" >"$r/u.txt"
    printf 'nothing\n' >"$r/$p"
    printf 'nothing\n' >"$r/$q"
    printf 'foo%sbar\n' "$up" >"$r/ident.txt"
    commit_all
    base="$(git -C "$r" rev-parse HEAD)"
    git_q -C "$r" commit -q --allow-empty -m "caf${e} zorvik${e}n"
    m1="$(git -C "$r" rev-parse --short HEAD)"
    git_q -C "$r" commit -q --allow-empty -m "msg $up here"
    m2="$(git -C "$r" rev-parse --short HEAD)"
    printf '~zorvik\n~%s\n' "$lo" >"$work/deny-wordloc"
    h="$(printf '%s' "$p" | git hash-object --stdin | cut -c1-12)"
    hq="$(printf '%s' "$q" | git hash-object --stdin | cut -c1-12)"
    want_c="$(printf '%s\n' "c.txt:1: denylist entry #1" "[redacted path $h]: denylist entry #1 in the path" \
        "commit $m1: denylist entry #1" | LC_ALL=C sort)"
    want_utf="$(printf '%s\n' "$want_c" "u.txt:1: denylist entry #2" \
        "[redacted path $hq]: denylist entry #2 in the path" "commit $m2: denylist entry #2" | LC_ALL=C sort)"
    for loc in C C.UTF-8 en_US.UTF-8; do
        if [ "$loc" != C ] && ! grep -qix "${loc%%.*}\\.utf-\\{0,1\\}8" <<<"$(locale -a 2>/dev/null)"; then
            skip "whole-word entries under $loc: the locale is not installed here"
            continue
        fi
        used="$used $loc"
        want="$want_utf"
        [ "$loc" = C ] && want="$want_c"
        LC_ALL="$loc" JKB_SCRUB_DENYLIST="$work/deny-wordloc" scan --tree HEAD --messages "$base..HEAD"
        [ "$rc" = 1 ] && [ "$out" = "$want" ] || bad="$bad [$loc: exit $rc: $(tr '\n' '|' <<<"$out")]"
    done
    [ -z "$bad" ] && ok "a non-ASCII neighbour bounds a ~ entry, and a non-ASCII letter folds, alike in text, paths and messages (locales:$used)" \
        || fail "whole-word entries across locales" "$bad"
}

case_usage() {
    local bad=""
    mkrepo usage
    printf 'x\n' >"$r/a.txt"
    commit_all
    scan
    [ "$rc" = 2 ] || bad="$bad [no arguments: exit $rc]"
    scan --tree no-such-rev
    [ "$rc" = 2 ] || bad="$bad [an unknown revision: exit $rc]"
    scan --frobnicate
    [ "$rc" = 2 ] || bad="$bad [an unknown flag: exit $rc]"
    [ -z "$bad" ] && ok "usage errors and unknown revisions exit 2" || fail "usage" "$bad"
}

run_cases case_audit_kinds_caught case_placeholders_pass case_output_never_prints_value \
    case_denylist_hygiene case_messages case_allow_file case_case_insensitive case_git_identity \
    case_host_inside_allowed_match case_url_login case_path_redacted case_whole_word case_whole_word_locales case_usage

finish
