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

# --diffs: a value added in one commit and removed in the next is found though the tip is clean;
# each finding names the commit, the path and the line in the new file; a value in an added PATH is
# a path finding; a merge is read against its first parent; a binary file is skipped.
case_diffs() {
    local bad="" base add rm_ added_path merge_c
    mkrepo diffs
    printf 'x\n' >"$r/a.txt"
    commit_all
    base="$(git -C "$r" rev-parse HEAD)"
    printf 'one\ntwo\nby %s\n' "$s_user" >"$r/b.txt"
    commit_all
    add="$(git -C "$r" rev-parse --short HEAD)"
    printf 'one\ntwo\n' >"$r/b.txt"
    commit_all
    touch "$r/notes-$s_user.txt"
    commit_all
    added_path="$(git -C "$r" rev-parse --short HEAD)"
    printf '%s\n' "$s_user" >"$work/deny-diffs"
    JKB_SCRUB_DENYLIST="$work/deny-diffs" scan --tree HEAD
    case "$out" in *"b.txt"*) bad="$bad [the tip still holds the line]" ;; esac
    JKB_SCRUB_DENYLIST="$work/deny-diffs" scan --diffs "$base..HEAD"
    [ "$rc" = 1 ] || bad="$bad [exit $rc, wanted 1]"
    case "$out" in *"commit $add b.txt:3: denylist entry #1"*) ;; *) bad="$bad [no line finding: $(tr '\n' '|' <<<"$out")]" ;; esac
    case "$out" in *"commit $added_path [redacted path "*"]: denylist entry #1 in the path"*) ;; *) bad="$bad [no path finding: $(tr '\n' '|' <<<"$out")]" ;; esac
    grep -qiF "$s_user" <<<"$out$err" && bad="$bad [the output prints the value]"
    # A merge: its first-parent diff carries the side branch's added line.
    git_q -C "$r" checkout -q -b side "$base"
    printf 'side %s\n' "$s_email" >"$r/side.txt"
    commit_all
    git_q -C "$r" checkout -q main
    git_q -C "$r" merge -q --no-ff -m merge side
    merge_c="$(git -C "$r" rev-parse --short HEAD)"
    git -C "$r" rev-parse HEAD >"$work/merge-list"
    scan --diffs "@$work/merge-list"
    [ "$rc" = 1 ] && [ "$out" = "commit $merge_c side.txt:1: email" ] \
        || bad="$bad [a merge: exit $rc, $(tr '\n' '|' <<<"$out")]"
    # A binary file is skipped, as --tree skips it.
    printf 'bin\000%s\n' "$s_email" >"$r/blob.bin"
    commit_all
    scan --diffs HEAD~1..HEAD
    [ "$rc" = 0 ] && [ -z "$out" ] || bad="$bad [a binary file: exit $rc, $(tr '\n' '|' <<<"$out")]"
    # An added line that itself looks like a header is content.
    printf '+++ b/%s\n@@ -1 +1 @@ %s\n' "$s_email" "$s_email" >"$r/hdr.txt"
    commit_all
    scan --diffs HEAD~1..HEAD
    [ "$out" = "$(printf '%s\n' "commit $(git -C "$r" rev-parse --short HEAD) hdr.txt:1: email" \
        "commit $(git -C "$r" rev-parse --short HEAD) hdr.txt:2: email")" ] \
        || bad="$bad [header-like lines: $(tr '\n' '|' <<<"$out")]"
    scan --diffs no-such-ref..HEAD
    [ "$rc" = 2 ] || bad="$bad [an unreadable range: exit $rc, wanted 2]"
    [ -z "$bad" ] && ok "--diffs finds added lines and paths per commit, merges by first parent, skips binaries" \
        || fail "diffs" "$bad"
}

# @<file>: commit ids one per line; an EMPTY file names no commit and scans nothing, never HEAD.
case_commit_list() {
    local bad="" want
    mkrepo commitlist
    printf 'by %s\n' "$s_email" >"$r/a.txt"
    commit_all "with $s_email"
    : >"$work/empty-list"
    scan --diffs "@$work/empty-list" --messages "@$work/empty-list"
    [ "$rc" = 0 ] && [ -z "$out" ] || bad="$bad [an empty list scanned something: exit $rc, $(tr '\n' '|' <<<"$out")]"
    git -C "$r" rev-parse HEAD >"$work/one-list"
    want="$(git -C "$r" rev-parse --short HEAD)"
    scan --diffs "@$work/one-list" --messages "@$work/one-list"
    [ "$rc" = 1 ] && [ "$out" = "$(printf '%s\n' "commit $want a.txt:1: email" "commit $want: email")" ] \
        || bad="$bad [a listed commit: exit $rc, $(tr '\n' '|' <<<"$out")]"
    printf 'nope\n' >"$work/bad-list"
    scan --diffs "@$work/bad-list"
    [ "$rc" = 2 ] || bad="$bad [an unreadable id: exit $rc, wanted 2]"
    scan --messages "@$work/no-such-list"
    [ "$rc" = 2 ] || bad="$bad [a missing list: exit $rc, wanted 2]"
    [ -z "$bad" ] && ok "@<file> scans the commits listed, and an empty list scans nothing" \
        || fail "commit list" "$bad"
}

# --allow-file replaces the allow file beside the script; a named file that is missing exits 2.
case_allow_file_flag() {
    local bad=""
    mkrepo allowflag
    mkdir -p "$r/vendor"
    printf 'by %s\n' "$s_email" >"$r/vendor/a.txt"
    commit_all
    printf 'email vendor/*  # third-party authors\n' >"$work/allow-flag"
    scan --tree HEAD --allow-file "$work/allow-flag"
    [ "$rc" = 0 ] && [ -z "$out" ] || bad="$bad [the named file's exemption: exit $rc, $(tr '\n' '|' <<<"$out")]"
    scan --diffs HEAD --allow-file "$work/allow-flag"
    [ "$rc" = 0 ] && [ -z "$out" ] || bad="$bad [the exemption under --diffs: exit $rc, $(tr '\n' '|' <<<"$out")]"
    scan --tree HEAD
    [ "$rc" = 1 ] || bad="$bad [the default allow file exempted it: exit $rc]"
    scan --tree HEAD --allow-file "$work/no-such-allow"
    [ "$rc" = 2 ] || bad="$bad [a missing named allow file: exit $rc, wanted 2]"
    [ -z "$bad" ] && ok "--allow-file replaces the allow file, and a missing one exits 2" \
        || fail "allow-file flag" "$bad"
}

# --require-denylist: a missing denylist and an empty one exit 2 instead of skipping the value rules.
case_require_denylist() {
    local bad=""
    mkrepo requiredeny
    printf 'x\n' >"$r/a.txt"
    commit_all
    HOME="$work/no-home" scan --tree HEAD --require-denylist
    [ "$rc" = 2 ] || bad="$bad [no denylist: exit $rc, wanted 2]"
    case "$err" in *"~/.jkb/scrub-denylist"*) ;; *) bad="$bad [the refusal does not name ~/.jkb/scrub-denylist: $err]" ;; esac
    printf '# only a comment\n\n' >"$work/deny-empty"
    JKB_SCRUB_DENYLIST="$work/deny-empty" scan --tree HEAD --require-denylist
    [ "$rc" = 2 ] || bad="$bad [an empty denylist: exit $rc, wanted 2]"
    JKB_SCRUB_DENYLIST=/dev/null scan --tree HEAD --require-denylist
    [ "$rc" = 2 ] || bad="$bad [/dev/null as the denylist: exit $rc, wanted 2]"
    HOME="$work/no-home" scan --tree HEAD
    [ "$rc" = 0 ] || bad="$bad [without the flag, no denylist still passes: exit $rc]"
    printf '%s\n' "$s_user" >"$work/deny-one"
    JKB_SCRUB_DENYLIST="$work/deny-one" scan --tree HEAD --require-denylist
    [ "$rc" = 0 ] || bad="$bad [a denylist with an entry: exit $rc, wanted 0]"
    [ -z "$bad" ] && ok "--require-denylist refuses a missing or empty denylist" \
        || fail "require denylist" "$bad"
}

# Attributes cannot blind the scan: a committed `secret.txt -diff`, a worktree `* -diff` and a global
# core.attributesFile `* binary` each leave the value found, by --tree and by --diffs.
case_attribute_neutrality() {
    local bad="" mode
    mkrepo attrs
    printf 'by %s\n' "$s_user" >"$r/secret.txt"
    printf 'secret.txt -diff\n' >"$r/.gitattributes"
    commit_all
    # And the work tree's copy says every file is binary, uncommitted.
    printf '* -diff\n' >"$r/.gitattributes"
    printf '%s\n' "$s_user" >"$work/deny-attrs"
    for mode in "--tree HEAD" "--tree" "--diffs HEAD"; do
        # shellcheck disable=SC2086
        JKB_SCRUB_DENYLIST="$work/deny-attrs" scan $mode
        case "$out" in *"secret.txt"*"denylist entry #1"*) ;; *) bad="$bad [committed -diff, $mode: exit $rc, $(tr '\n' '|' <<<"$out")]" ;; esac
    done
    printf '* binary\n' >"$work/global-attrs"
    git config --global core.attributesFile "$work/global-attrs"
    for mode in "--tree HEAD" "--diffs HEAD"; do
        # shellcheck disable=SC2086
        JKB_SCRUB_DENYLIST="$work/deny-attrs" scan $mode
        case "$out" in *"secret.txt"*"denylist entry #1"*) ;; *) bad="$bad [global attributes, $mode: exit $rc, $(tr '\n' '|' <<<"$out")]" ;; esac
    done
    git config --global --unset core.attributesFile
    [ -z "$bad" ] && ok "a committed, worktree or global attribute cannot hide a text file from --tree or --diffs" \
        || fail "attribute neutrality" "$bad"
}

# One value placed once in a file gives the same kinds from --tree and from --diffs.
case_tree_diffs_parity() {
    local bad="" tree_kinds diff_kinds
    mkrepo parity
    git_q -C "$r" commit -q --allow-empty -m base
    printf 'a %s b %s c %s d %s\n' "$s_email" "$s_home/x" "$s_host" "$s_user" >"$r/all.txt"
    commit_all
    printf '~%s\n' "$s_user" >"$work/deny-parity"
    JKB_SCRUB_DENYLIST="$work/deny-parity" scan --tree HEAD
    tree_kinds="$(sed 's/^all.txt:1: //' <<<"$out")"
    JKB_SCRUB_DENYLIST="$work/deny-parity" scan --diffs HEAD~1..HEAD
    diff_kinds="$(sed 's/^commit [0-9a-f]* all.txt:1: //' <<<"$out")"
    [ -n "$tree_kinds" ] && [ "$tree_kinds" = "$diff_kinds" ] \
        || bad="$bad [--tree: $(tr '\n' '|' <<<"$tree_kinds") --diffs: $(tr '\n' '|' <<<"$diff_kinds")]"
    [ "$(grep -c '' <<<"$diff_kinds")" = 4 ] || bad="$bad [not all four kinds: $(tr '\n' '|' <<<"$diff_kinds")]"
    [ -z "$bad" ] && ok "--tree and --diffs give the same kinds for the same text" \
        || fail "tree/diffs parity" "$bad"
}

# --redact-entries: a denylist value and the git user.name each print `a denylist entry`, with no
# number; without the flag the numbered kinds are unchanged.
case_redact_entries() {
    local bad="" all
    mkrepo redact
    printf 'by %s\n' "$s_user" >"$r/a.txt"
    printf 'by Zed Quxley\n' >"$r/b.txt"
    commit_all
    git -C "$r" config user.name "Zed Quxley"
    printf '# one\n%s\n' "$s_user" >"$work/deny-redact"
    JKB_SCRUB_DENYLIST="$work/deny-redact" scan --tree HEAD --redact-entries
    [ "$rc" = 1 ] && [ "$out" = "$(printf '%s\n' "a.txt:1: a denylist entry" "b.txt:1: a denylist entry")" ] \
        || bad="$bad [redacted: exit $rc, $(tr '\n' '|' <<<"$out")]"
    all="$out$err"
    grep -qE 'denylist entry #[0-9]|user\.name' <<<"$all" && bad="$bad [a number or kind leaked: $(tr '\n' '|' <<<"$all")]"
    JKB_SCRUB_DENYLIST="$work/deny-redact" scan --tree HEAD
    [ "$out" = "$(printf '%s\n' "a.txt:1: denylist entry #2" "b.txt:1: git user.name")" ] \
        || bad="$bad [unredacted: $(tr '\n' '|' <<<"$out")]"
    [ -z "$bad" ] && ok "--redact-entries prints every value kind as 'a denylist entry'; without it, numbers stay" \
        || fail "redact entries" "$bad"
}

# --diffs over the names git C-quotes in a patch header (a backslash, a tab, a double quote, a
# newline) and one it does not under core.quotePath=false (non-ASCII bytes): no path comes from patch
# text, so each finding prints the real name, a name holding a made-up whole-word entry is redacted to
# the hash of its real bytes, and each line number is the line in that file. A rename, a binary file,
# a mode-only change and a typechange (two patch headers, one raw entry) in the same commit pin the
# pairing of each patch header with its raw entry: one header out of step would print a line under
# its neighbour's name. A name holding a control character prints as `$'…'`, one line. An exemption
# glob matches a backslash path as the shell spells it. The names are built by printf, so this file
# holds none.
case_quoted_diff_paths() {
    local bad="" c name hidden short all
    mkrepo quoted
    printf 'x\n' >"$r/a.txt"
    printf '1\n2\n3\n' >"$r/old.txt"
    printf 'x\n' >"$r/m.sh"
    printf 'x\n' >"$r/link"
    commit_all
    rm "$r/link"
    ln -s a.txt "$r/link"
    for c in '\' $'\t' '"' $'\n' $'\xc3\xa9'; do
        printf 'one\nby Zorblax\n' >"$r/d${c}Zorblax"
        printf 'one\ntwo\nby Zorblax\n' >"$r/p${c}q.txt"
    done
    git_q -C "$r" mv old.txt r.txt
    printf '1\n2\n3\n4\nby Zorblax\n' >"$r/r.txt"
    printf 'bin\000by Zorblax\n' >"$r/b.bin"
    chmod +x "$r/m.sh"
    mkdir -p "$r/ven\\dor"
    printf 'by %s\n' "$s_email" >"$r/ven\\dor/a.txt"
    commit_all
    short="$(git -C "$r" rev-parse --short HEAD)"
    printf '~Zorblax\n' >"$work/deny-quoted"
    JKB_SCRUB_DENYLIST="$work/deny-quoted" scan --diffs HEAD --redact-entries
    all="$out$err"
    [ "$rc" = 1 ] || bad="$bad [exit $rc, wanted 1: $(tr '\n\t' '|~' <<<"$all")]"
    grep -qi 'zorblax' <<<"$all" && bad="$bad [the whole-word entry was printed: $(tr '\n\t' '|~' <<<"$all")]"
    for c in '\' $'\t' '"' $'\n' $'\xc3\xa9'; do
        name="p${c}q.txt"
        case "$c" in $'\t') name="\$'p\\tq.txt'" ;; $'\n') name="\$'p\\nq.txt'" ;; esac
        case "$out" in
            *"commit $short $name:3: a denylist entry"*) ;;
            *) bad="$bad [$(printf %q "$name") is not printed by its name at line 3: $(tr '\n\t' '|~' <<<"$out")]" ;;
        esac
        hidden="[redacted path $(printf '%s' "d${c}Zorblax" | git hash-object --stdin | cut -c1-12)]"
        case "$out" in
            *"commit $short $hidden:2: a denylist entry"*) ;;
            *) bad="$bad [$(printf %q "d${c}Zorblax")'s line is not under its redacted real name]" ;;
        esac
        case "$out" in
            *"commit $short $hidden: a denylist entry in the path"*) ;;
            *) bad="$bad [$(printf %q "d${c}Zorblax") is not a path finding]" ;;
        esac
    done
    case "$out" in *"commit $short r.txt:5: a denylist entry"*) ;; *) bad="$bad [the rename's line]" ;; esac
    case "$out" in *"b.bin"* | *"m.sh"*) bad="$bad [a binary or mode-only file got a line]" ;; esac
    case "$out" in *'commit '"$short"' ven\dor/a.txt:1: email'*) ;; *) bad="$bad [the unexempted email]" ;; esac
    printf '%s\n' 'email ven\\dor/*' >"$work/allow-quoted"
    JKB_SCRUB_DENYLIST="$work/deny-quoted" scan --diffs HEAD --redact-entries --allow-file "$work/allow-quoted"
    case "$out" in *'ven\dor'*) bad="$bad [an exemption glob missed a backslash path: $(tr '\n\t' '|~' <<<"$out")]" ;; esac
    [ -z "$bad" ] && ok "--diffs names each file from --raw, never the patch: quoted and non-ASCII names print, redact and exempt by their real bytes" \
        || fail "quoted diff paths" "$bad"
}

# --redact-entries: a short denylist entry's refusal names no line, since its number is the entry's.
case_short_entry_redacted() {
    local bad=""
    mkrepo shortent
    printf 'x\n' >"$r/a.txt"
    commit_all
    printf '# one\nlongenough\nab\n' >"$work/deny-short"
    JKB_SCRUB_DENYLIST="$work/deny-short" scan --tree HEAD --redact-entries
    [ "$rc" = 2 ] || bad="$bad [redacted: exit $rc, wanted 2]"
    grep -qE 'line [0-9]|#[0-9]' <<<"$err" && bad="$bad [a line number leaked: $err]"
    grep -q 'shorter than 4' <<<"$err" || bad="$bad [the refusal does not say why: $err]"
    JKB_SCRUB_DENYLIST="$work/deny-short" scan --tree HEAD
    [ "$rc" = 2 ] && grep -q 'denylist line 3 is shorter' <<<"$err" || bad="$bad [unredacted: exit $rc, $err]"
    [ -z "$bad" ] && ok "a short entry is refused, by line number only without --redact-entries" \
        || fail "short entry redacted" "$bad"
}

# The caller's git settings cannot change a finding. Each setting below, set otherwise, turned a scan
# that should fail into exit 0 or 2, or changed what it printed (measured on git 2.51.1 before the
# scanner pinned its own settings: color.ui=always dropped every --diffs line finding,
# log.showRoot=false the root commit's, diff.submodule=log refused the submodule commit). They are
# placed where a machine can hold them, one place at a time: the global file (named by
# GIT_CONFIG_GLOBAL, and ~/.gitconfig), the repository's own config, and the environment
# (GIT_CONFIG_COUNT, GIT_CONFIG_PARAMETERS and the diff and pager variables). Each must print exactly what the clean run prints, for --tree (a rev and the working
# tree), --messages and --diffs, over history that starts at a root commit holding values and
# includes a submodule.
hostile_settings=(
    color.ui=always color.diff=always color.grep=always log.showRoot=false diff.submodule=log
    core.quotePath=true diff.relative=true diff.interHunkContext=10 grep.column=true
    grep.fullName=true grep.patternType=fixed grep.lineNumber=false submodule.recurse=true
    core.bigFileThreshold=1 diff.noprefix=true diff.mnemonicPrefix=true log.decorate=full
    i18n.logOutputEncoding=ISO-8859-1 diff.external=/bin/false core.pager=/bin/false
    log.showSignature=true diff.renames=copies
)
# Set only where the scanner reads no settings at all (the global file and the environment):
# core.abbrev is not pinned, since in the repository's own config it changes how long a printed id
# is and never a finding, so it shows whether those two places are read at all.
hostile_unread=(core.abbrev=40)
case_hostile_git_config() {
    local bad="" list kv i want_out want_rc
    mkrepo hostile
    printf 'root by %s at %s\n' "$s_user" "$s_email" >"$r/root.txt"
    git_q -C "$r" add -A && git_q -C "$r" commit -qm "root, from $s_user"
    printf 'one\ntwo %s\nthree\nfour\nfive %s/x\n' "$s_user" "$s_home" >"$r/later.txt"
    git_q -C "$r" update-index --add --cacheinfo "160000,$(printf '1%.0s' {1..40}),sub"
    git_q -C "$r" add later.txt && git_q -C "$r" commit -qm "a submodule, and $s_host"
    printf '~%s\n' "$s_user" >"$work/deny-hostile"
    list="$work/hostile-commits"
    git -C "$r" rev-list HEAD >"$list"

    # hostile_scans — every mode, each run's exit and output appended to $got.
    hostile_scans() {
        local m
        got=""
        for m in "--tree HEAD" "--tree" "--messages @$list" "--diffs @$list" "--diffs HEAD" \
            "--tree HEAD --messages @$list --diffs @$list"; do
            # shellcheck disable=SC2086
            JKB_SCRUB_DENYLIST="$work/deny-hostile" scan $m --redact-entries
            got="$got[$m] exit $rc"$'\n'"$out"$'\n'
        done
    }
    hostile_scans
    want_out="$got"
    for want_rc in "root.txt:1: email" "root.txt:1: a denylist entry" \
        "later.txt:2: a denylist entry" "later.txt:5: home-path"; do
        grep -q "^commit [0-9a-f]* $want_rc$" <<<"$want_out" \
            || bad="$bad [the clean --diffs run misses '$want_rc', so the case proves nothing]"
    done
    grep -q '^commit [0-9a-f]*: mac-hostname$' <<<"$want_out" \
        || bad="$bad [the clean --messages run misses the submodule commit's finding]"

    printf '[%s]\n' core >"$work/hostile-global"
    for kv in "${hostile_settings[@]}" "${hostile_unread[@]}"; do
        git config -f "$work/hostile-global" "${kv%%=*}" "${kv#*=}"
    done
    GIT_CONFIG_GLOBAL="$work/hostile-global" hostile_scans
    [ "$got" = "$want_out" ] || bad="$bad [GIT_CONFIG_GLOBAL changed the scan: $(diff <(printf '%s' "$want_out") <(printf '%s' "$got") | tr '\n' '|')]"
    mkdir -p "$work/hostile-home"
    cp "$work/hostile-global" "$work/hostile-home/.gitconfig"
    HOME="$work/hostile-home" hostile_scans
    [ "$got" = "$want_out" ] || bad="$bad [~/.gitconfig changed the scan: $(diff <(printf '%s' "$want_out") <(printf '%s' "$got") | tr '\n' '|')]"

    i=0
    local -a envs=()
    for kv in "${hostile_settings[@]}" "${hostile_unread[@]}"; do
        envs+=("GIT_CONFIG_KEY_$i=${kv%%=*}" "GIT_CONFIG_VALUE_$i=${kv#*=}")
        i=$((i + 1))
    done
    for kv in "${envs[@]}"; do export "${kv?}"; done
    export GIT_CONFIG_COUNT="$i" GIT_CONFIG_PARAMETERS="'color.ui'='always'" \
        GIT_EXTERNAL_DIFF=/bin/false GIT_DIFF_OPTS=--unified=5 GIT_PAGER=/bin/false \
        GIT_NOTES_REF=refs/notes/hostile
    hostile_scans
    for kv in "${envs[@]}"; do unset "${kv%%=*}"; done
    unset GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS GIT_EXTERNAL_DIFF GIT_DIFF_OPTS GIT_PAGER GIT_NOTES_REF
    [ "$got" = "$want_out" ] || bad="$bad [the environment changed the scan: $(diff <(printf '%s' "$want_out") <(printf '%s' "$got") | tr '\n' '|')]"

    for kv in "${hostile_settings[@]}"; do
        git -C "$r" config "${kv%%=*}" "${kv#*=}"
    done
    hostile_scans
    [ "$got" = "$want_out" ] || bad="$bad [the repository's own config changed the scan: $(diff <(printf '%s' "$want_out") <(printf '%s' "$got") | tr '\n' '|')]"
    [ -z "$bad" ] && ok "git settings in the global file, the repository or the environment change no finding" \
        || fail "hostile git config" "$bad"
}

# Every git call in the scanner goes through gitp, the wrapper that pins its settings; only
# caller_config, which reads the caller's identity and safe.directory, calls git bare. Read from the
# source, so a new call that forgets the wrapper fails here rather than in a hostile machine's push.
# A die2 message names git in prose, so the text after `die2` is not read, nor is a comment; a
# quoted `git` counts only when quoted alone (`"git" log`), not inside a label (`"git user.name"`).
case_every_git_call_is_pinned() {
    local bare
    bare="$(awk '
        /^(gitp|caller_config)\(\) \{/ { skip = 1 }
        skip { if ($0 ~ /^}/) skip = 0; next }
        { line = $0; sub(/die2 .*/, "", line); sub(/^[ \t]*#.*/, "", line); sub(/[ \t]#.*/, "", line) }
        line ~ /(^|[^-_.A-Za-z0-9\/"'"'"'])\\?git[ \t]+[^] \t]/ || line ~ /["'"'"']git["'"'"'][ \t]+[^] \t]/ {
            print NR ": " $0
        }
    ' "$repo_root/scripts/scrub-scan.sh")"
    [ -z "$bare" ] && ok "every git call in the scanner goes through its pinned wrapper" \
        || fail "a bare git call" "$bare"
}

run_cases case_audit_kinds_caught case_placeholders_pass case_output_never_prints_value \
    case_denylist_hygiene case_messages case_allow_file case_case_insensitive case_git_identity \
    case_host_inside_allowed_match case_url_login case_path_redacted case_whole_word case_whole_word_locales case_usage \
    case_diffs case_commit_list case_allow_file_flag case_require_denylist case_attribute_neutrality \
    case_tree_diffs_parity case_redact_entries case_quoted_diff_paths case_short_entry_redacted \
    case_hostile_git_config case_every_git_call_is_pinned

finish
