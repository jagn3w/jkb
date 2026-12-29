#!/usr/bin/env bash
# Personal identifiers must not reach the repository: it is public, so an email, a home path or a
# machine name committed once is published for good. This is the guard that stops them returning.
#
#   ./scripts/scrub-scan.sh [--tree [<rev>]] [--messages <range>]
#
#   --tree <rev>        the tracked text files at <rev> (binary files are skipped)
#   --tree              the working tree's tracked files
#   --messages <range>  the full message of every commit in <range> (`git log <range>`)
#
# At least one of the two is required. Author and committer headers are not scanned.
#
# TWO TIERS OF RULES.
#
# Structural rules need no personal data, so they run everywhere, the land jail and CI included:
#   email         an address whose domain is not a reserved or no-reply one (see email_allowed)
#   home-path     `/Users/<seg>`, <seg> all letters and digits, 4 or more of them, and not a
#                 placeholder (see home_allowed); a shorter or punctuated segment passes
#   mac-hostname  a macOS default host name: `<Name>s-MBP`, `-MBA`, `-MacBook…`, `-iMac`, …
# Every rule is case-blind but home-path, which wants `/Users/` as macOS spells it (`/users/<name>`
# is a web route far more often than a home). Exemptions are in scripts/scrub-scan.allow, one `<kind> <path-glob>  # <reason>` per line. They
# apply to the structural kinds only, and only to --tree (a commit message has no path).
#
# Value rules are the operator's own literals, which are NEVER committed. They come from
# $JKB_SCRUB_DENYLIST, else ~/.jkb/scrub-denylist: one literal per line, `#` comment lines and
# blank lines ignored, each matched case-insensitively as a fixed string (a non-ASCII letter folds
# as the locale folds it, in `git grep -i` and here alike), anywhere: a plain entry
# is a substring. An entry whose first character is `~` is a WHOLE-WORD entry: the text after the
# `~` (trimmed again) matches only where neither neighbour is a word character (ASCII `[A-Za-z0-9_]`
# only, as `git grep -w` counts them), so `~name` finds `name`, `name's`, `(name)` and a `name` that starts
# or ends a line, but not the `name` inside `fooNameBar` or `foo_name_bar`; it is the way to block
# a short word that ordinary identifiers contain. An entry shorter than 4 characters (after the
# `~`) is refused, since it would match half the tree. `git config user.name` and
# `user.email` are added when set and not placeholders (the whole string, never split into words),
# so a machine with no denylist still guards the committer's identity. Committing hashes of the
# values instead was rejected: a hash of a name, a username or a hostname is the value to anyone
# who can guess candidates.
#
# THE OUTPUT NEVER PRINTS A MATCHED VALUE, so logs, pull requests and review reports can quote it.
# A finding is `<path>:<line>: <kind>`, `<path>: <kind> in the path` (--tree also judges each
# tracked path) or `commit <short-sha>: <kind>`. A path that itself breaks a rule is printed as
# `[redacted path <hash>]`, the start of its blob hash (`printf %s <path> | git hash-object
# --stdin`), so the finding does not publish what it found. A value rule's kind is
# `denylist entry #<n>` (<n> is the entry's line number in the denylist), `git user.name` or
# `git user.email`.
#
# Exit codes: 0 clean; 1 findings (their count goes to stderr); 2 a usage error, a revision or range
# git cannot read, a malformed allow file, or a denylist that cannot be read or holds a short entry.
#
# Self-contained: it sources nothing and needs only bash, git and coreutils, so the merge
# queue can run a candidate's copy inside its gate jail.
set -uo pipefail
# The caller's repository selection, dropped before any git: the repository scanned is the one the
# working directory is in, and an exported GIT_WORK_TREE or GIT_INDEX_FILE would outrank every -C
# below and scan some other tree.
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR \
      GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES

usage() {
    cat <<'USAGE'
usage: scripts/scrub-scan.sh [--tree [<rev>]] [--messages <range>]
  --tree <rev>        scan the tracked text files at <rev>
  --tree              scan the working tree's tracked files
  --messages <range>  scan the message of every commit in <range>
USAGE
}

die2() {
    echo "scrub-scan: $*" >&2
    exit 2
}

want_tree=""
tree_rev=""
msg_range=""
want_msgs=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --tree)
            want_tree=1
            if [ "$#" -ge 2 ] && [ -n "$2" ] && [ "${2#-}" = "$2" ]; then
                tree_rev="$2"
                shift
            fi ;;
        --messages)
            [ "$#" -ge 2 ] && [ -n "$2" ] || { usage >&2; die2 "--messages needs a range"; }
            want_msgs=1
            msg_range="$2"
            shift ;;
        -h | --help) usage; exit 0 ;;
        *) usage >&2; die2 "unknown argument '$1'" ;;
    esac
    shift
done
if [ -z "$want_tree" ] && [ -z "$want_msgs" ]; then
    usage >&2
    die2 "nothing to scan: pass --tree and/or --messages"
fi

top="$(git rev-parse --show-toplevel 2>/dev/null)" || die2 "not inside a git work tree"
if [ -n "$tree_rev" ]; then
    git -C "$top" rev-parse --verify --quiet "$tree_rev^{tree}" >/dev/null \
        || die2 "--tree: '$tree_rev' names no tree"
fi
if [ -n "$want_msgs" ]; then
    git -C "$top" rev-list "$msg_range" -- >/dev/null 2>&1 || die2 "--messages: git cannot read the range '$msg_range'"
fi

shopt -s nocasematch

# --- the structural rules ------------------------------------------------------------------------
# Two optional prefixes, each taken whole because a match starts as far left as it can:
#   `\n`/`\r`/`\t`, so the escape's letter in a string literal such as "…\ngit@github.com:o/r.git"
#     is not read as the start of the local part (email_allowed drops it);
#   `://` and an optional `<user>:`, so a URL's userinfo (`https://user:pw@host/…`, a credential
#     fixture) is seen as one, not as an address (email_allowed passes it).
EMAIL_RE='(\\[nrt]|://([A-Za-z0-9._%+-]+:)?)?[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}'
# The segment runs to the first character that is not a letter, a digit or `._@+~-`; a segment
# holding one of those is "punctuated" and passes.
HOME_RE='/Users/[A-Za-z0-9]{4,}([^A-Za-z0-9._@+~-]|$)'
# `\b` spelled out, since it is not POSIX: git's and bash's regex engines differ on it by platform.
HOST_RE='(^|[^A-Za-z0-9])[A-Za-z]+s-(MBP|MBA|MacBook[A-Za-z-]*|iMac|Mac-mini|Mac-Studio|Mac-Pro)([^A-Za-z0-9]|$)'
PLACEHOLDER_RE='^((me)+|(op)+|(you)+|(someone)+|(user)+|(runner)+|(example)+|(alice)+|(bob)+)$'

# domain_allowed <domain> — a reserved (RFC 2606/6761) or no-reply domain: no person's mailbox.
domain_allowed() {
    case "$1" in
        example.com | example.org | example.net | *.example.com | *.example.org | *.example.net) return 0 ;;
        *.example | *.invalid | *.test | localhost | *.localhost | users.noreply.github.com) return 0 ;;
    esac
    return 1
}

# forge_host <host> — a code forge, whose URLs carry `user:token@` credentials in fixtures and in
# remotes, and which hosts no personal mailbox.
forge_host() {
    case "$1" in
        github.com | *.github.com | *.githubusercontent.com | gitlab.com | *.gitlab.com) return 0 ;;
        bitbucket.org | *.bitbucket.org | codeberg.org) return 0 ;;
    esac
    return 1
}

# email_allowed <address> — an address at a reserved or no-reply domain, the one no-reply address
# the commit trailers carry, the ssh remote form `git@<host>`, and a URL's userinfo when the URL's
# host is a reserved domain or a forge. A URL login at any other host (`ftp://me@<provider>/`) is
# an address written as a URL, so it is judged as one, and so is a login that is itself an encoded
# address (`https://<name>%40<provider>:<token>@<forge>/`).
email_allowed() {
    local address="$1" local_part domain userinfo login
    case "$address" in
        ://*)
            address="${address#://}"
            userinfo="${address%@*}"
            domain="${address##*@}"
            login="${userinfo%%:*}"
            case "$login" in
                *%40*) domain_allowed "${login##*%40}" || return 1 ;;
            esac
            # `ssh://git@<host>/…`, the URL spelling of the ssh remote form.
            [ "$userinfo" = git ] && return 0
            domain_allowed "$domain" || forge_host "$domain"
            return ;;
        \\[nrt]*) address="${address#??}" ;;
    esac
    local_part="${address%@*}"
    domain="${address##*@}"
    [[ "$address" == "noreply@anthropic.com" ]] && return 0
    [[ "$local_part" == "git" ]] && return 0
    domain_allowed "$domain"
}

# home_allowed <match> — the match is not `/Users/` in that case (the matching is case-blind, and
# `/users/<name>` is a web route far more often than a macOS home), or the segment after it is a
# placeholder (or one repeated, so a tilde-concatenation fixture such as /Users/opop passes).
home_allowed() {
    local seg="${1:7}"
    # `[ = ]` compares exactly: nocasematch reaches only `[[ ]]` and `case`.
    [ "${1:0:7}" = "/Users/" ] || return 0
    seg="${seg%%[!A-Za-z0-9]*}"
    [[ "$seg" =~ $PLACEHOLDER_RE ]]
}

structural_allowed() {
    case "$1" in
        email) email_allowed "$2" ;;
        home-path) home_allowed "$2" ;;
        *) return 1 ;;
    esac
}

# --- the allow file ------------------------------------------------------------------------------
allow_kinds=()
allow_globs=()
allow_file="$(cd "$(dirname "$0")" && pwd -P)/scrub-scan.allow"
# Errors name it relative to the repository (an absolute path is the home directory it sits in,
# which this script exists to keep out of logs); a copy outside the repository keeps its own name.
allow_name="${allow_file#"$top/"}"
if [ -e "$allow_file" ]; then
    [ -r "$allow_file" ] && [ ! -d "$allow_file" ] || die2 "cannot read $allow_name"
    n=0
    while IFS= read -r raw || [ -n "$raw" ]; do
        n=$((n + 1))
        line="${raw%$'\r'}"
        body="${line%%#*}"
        read -r kind glob extra <<<"$body"
        [ -n "${kind:-}" ] || continue
        case "$kind" in
            email | home-path | mac-hostname) ;;
            *) die2 "$allow_name:$n: '$kind' is not a structural kind (email, home-path, mac-hostname)" ;;
        esac
        [ -n "${glob:-}" ] && [ -z "${extra:-}" ] || die2 "$allow_name:$n: want '<kind> <path-glob>  # <reason>'"
        [ "$body" != "$line" ] || die2 "$allow_name:$n: an exemption needs a '# <reason>'"
        allow_kinds+=("$kind")
        allow_globs+=("$glob")
    done <"$allow_file"
fi

# exempt <kind> <path> — whether the allow file exempts <path> from <kind>.
exempt() {
    local i
    for ((i = 0; i < ${#allow_kinds[@]}; i++)); do
        [ "${allow_kinds[$i]}" = "$1" ] || continue
        # shellcheck disable=SC2254
        case "$2" in ${allow_globs[$i]}) return 0 ;; esac
    done
    return 1
}

# --- the value rules -----------------------------------------------------------------------------
value_labels=()
value_literals=()
# 1 for a whole-word entry (`~` in the denylist), empty for a substring one.
value_words=()
denylist="${JKB_SCRUB_DENYLIST:-}"
explicit="${denylist:+1}"
if [ -z "$denylist" ] && [ -n "${HOME:-}" ]; then
    denylist="$HOME/.jkb/scrub-denylist"
fi
if [ -z "$denylist" ] || { [ ! -e "$denylist" ] && [ -z "$explicit" ]; }; then
    echo "scrub-scan: no denylist; value rules skipped (structural rules only)" >&2
elif [ ! -e "$denylist" ]; then
    die2 "JKB_SCRUB_DENYLIST names no file"
elif [ -d "$denylist" ] || [ ! -r "$denylist" ]; then
    die2 "the denylist exists but cannot be read"
else
    n=0
    while IFS= read -r raw || [ -n "$raw" ]; do
        n=$((n + 1))
        entry="${raw%$'\r'}"
        entry="${entry#"${entry%%[![:space:]]*}"}"
        entry="${entry%"${entry##*[![:space:]]}"}"
        [ -n "$entry" ] || continue
        [ "${entry#\#}" = "$entry" ] || continue
        word=""
        if [ "${entry#\~}" != "$entry" ]; then
            word=1
            entry="${entry#\~}"
            entry="${entry#"${entry%%[![:space:]]*}"}"
        fi
        [ "${#entry}" -ge 4 ] || die2 "denylist line $n is shorter than 4 characters, so it would match half the tree"
        value_labels+=("denylist entry #$n")
        value_literals+=("$entry")
        value_words+=("$word")
    done <"$denylist" || die2 "the denylist exists but cannot be read"
fi
git_name="$(git -C "$top" config --get user.name 2>/dev/null)" || git_name=""
if [ "${#git_name}" -ge 4 ] && ! [[ "$git_name" =~ $PLACEHOLDER_RE ]]; then
    value_labels+=("git user.name")
    value_literals+=("$git_name")
    value_words+=("")
fi
git_email="$(git -C "$top" config --get user.email 2>/dev/null)" || git_email=""
if [ "${#git_email}" -ge 4 ] && ! email_allowed "$git_email"; then
    value_labels+=("git user.email")
    value_literals+=("$git_email")
    value_words+=("")
fi

# --- the scan ------------------------------------------------------------------------------------
found="$(mktemp)" || die2 "mktemp failed"
hits="$(mktemp)" || die2 "mktemp failed"
trap 'rm -f "$found" "$hits"' EXIT

# tree_grep <git grep option>… — `git grep -z -n` over the scanned tree into $hits, as
# `<path>\0<line>\0<text>\n` records (`git grep <rev>` prefixes each path with `<rev>:`; the reader
# takes it off). A file rather than a pipe, so a failing git grep stops the scan here.
tree_grep() {
    local status
    git -C "$top" grep -z -n -I "$@" ${tree_rev:+"$tree_rev"} -- >"$hits"
    status=$?
    # git grep exits 1 for no match; anything above that is an error.
    [ "$status" -le 1 ] || die2 "git grep failed (exit $status)"
}

re_of() {
    case "$1" in
        email) re="$EMAIL_RE" ;;
        home-path) re="$HOME_RE" ;;
        mac-hostname) re="$HOST_RE" ;;
    esac
}

# word_in <string> <literal> — whether <literal> occurs in <string> with no word character on either
# side, case-blind. The quoted literal is matched as a fixed string. The word characters are spelled
# out, never a range: under a UTF-8 locale such as macOS's en_US.UTF-8 a range follows collation and
# takes in é, ø or ², so a path or message would pass where the same text in a file (`git grep -w`,
# which counts ASCII letters, digits and `_` only) is a finding. Nor is the C locale forced here, as
# it was: that also stopped nocasematch folding a non-ASCII letter, so a `~` entry holding `ë` missed
# the name spelled with `Ë` in a path while `git grep -i` found it in a file. `${s,,}` would fold
# first, but macOS's bash 3.2 has no such expansion.
WORD_CHARS='ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_'
word_in() {
    [[ "$1" =~ (^|[^$WORD_CHARS])"$2"([^$WORD_CHARS]|$) ]]
}

# string_kinds <string> — sets `kinds` to every rule <string> breaks, each once. Each structural
# rule is tried on its own and sees every match, so an allowed match (an address, a URL login) can
# hide neither a second one beside it nor another kind inside it (`git@<host>`, where <host> is a
# Mac's default name, is an allowed address holding a mac-hostname finding).
string_kinds() {
    local s="$1" kind re rest m i
    kinds=()
    for kind in email home-path mac-hostname; do
        re_of "$kind"
        rest="$s"
        while [[ "$rest" =~ $re ]]; do
            m="${BASH_REMATCH[0]}"
            if ! structural_allowed "$kind" "$m"; then
                kinds+=("$kind")
                break
            fi
            rest="${rest#*"$m"}"
        done
    done
    for ((i = 0; i < ${#value_literals[@]}; i++)); do
        if [ -n "${value_words[$i]}" ]; then
            word_in "$s" "${value_literals[$i]}" && kinds+=("${value_labels[$i]}")
        else
            [[ "$s" == *"${value_literals[$i]}"* ]] && kinds+=("${value_labels[$i]}")
        fi
    done
    return 0
}

# shown_path <path> — sets `shown` to <path> as a finding may print it: the path itself, unless the
# path breaks a rule, when printing it would publish the value; then `[redacted path <hash>]`, the
# start of the blob hash of the path, which finds it again (`git ls-files | git hash-object
# --stdin`) without spelling it. The last answer is kept: git grep reports a file's matches together.
shown_path_for=""
shown=""
shown_path() {
    [ "$1" = "$shown_path_for" ] && [ -n "$shown_path_for" ] && return 0
    shown_path_for="$1"
    string_kinds "$1"
    if [ "${#kinds[@]}" -eq 0 ]; then
        shown="$1"
    else
        shown="[redacted path $(printf '%s' "$1" | git hash-object --stdin | cut -c1-12)]"
    fi
}

# tree_paths — every tracked path in the scanned tree, NUL-separated, into $hits.
tree_paths() {
    if [ -n "$tree_rev" ]; then
        git -C "$top" ls-tree -r -z --name-only "$tree_rev" >"$hits"
    else
        git -C "$top" ls-files -z >"$hits"
    fi || die2 "could not list the tracked files"
}

scan_tree() {
    local kind p l m i k
    # One pass per structural rule, case-blind like every rule here: a combined grep yields one
    # match per stretch of text, so an allowed match of one rule hid a match of another inside it.
    for kind in email home-path mac-hostname; do
        re_of "$kind"
        tree_grep -o -i -E -e "$re"
        while IFS= read -r -d '' p && IFS= read -r -d '' l && IFS= read -r m; do
            p="${p#"${tree_rev:+$tree_rev:}"}"
            structural_allowed "$kind" "$m" && continue
            exempt "$kind" "$p" && continue
            shown_path "$p"
            printf '%s:%s: %s\n' "$shown" "$l" "$kind" >>"$found"
        done <"$hits"
    done
    for ((i = 0; i < ${#value_literals[@]}; i++)); do
        # -w is the whole-word rule: git grep's word characters are letters, digits and `_`, and it
        # tries each later occurrence on a line when an earlier one sits inside a word.
        tree_grep -i -F ${value_words[$i]:+"-w"} -e "${value_literals[$i]}"
        while IFS= read -r -d '' p && IFS= read -r -d '' l && IFS= read -r _; do
            p="${p#"${tree_rev:+$tree_rev:}"}"
            shown_path "$p"
            printf '%s:%s: %s\n' "$shown" "$l" "${value_labels[$i]}" >>"$found"
        done <"$hits"
    done
    # The paths themselves: a file named after a value publishes it as surely as its text does.
    tree_paths
    while IFS= read -r -d '' p; do
        string_kinds "$p"
        [ "${#kinds[@]}" -gt 0 ] || continue
        shown_path "$p"
        for k in "${kinds[@]}"; do
            case "$k" in
                email | home-path | mac-hostname) exempt "$k" "$p" && continue ;;
            esac
            printf '%s: %s in the path\n' "$shown" "$k" >>"$found"
        done
    done <"$hits"
}

# message_line <sha> <line> — a finding for every rule a line of <sha>'s message breaks.
message_line() {
    local k
    string_kinds "$2"
    for k in ${kinds[@]+"${kinds[@]}"}; do
        printf 'commit %s: %s\n' "$1" "$k" >>"$found"
    done
}

scan_messages() {
    local marker=$'\001scrub-scan-commit ' sha="" line log
    log="$(mktemp)" || die2 "mktemp failed"
    if ! git -C "$top" log --format="${marker}%h%n%B" "$msg_range" -- >"$log"; then
        rm -f "$log"
        die2 "--messages: git log failed for '$msg_range'"
    fi
    while IFS= read -r line || [ -n "$line" ]; do
        if [ "${line#"$marker"}" != "$line" ]; then
            sha="${line#"$marker"}"
            continue
        fi
        [ -z "$sha" ] || message_line "$sha" "$line"
    done <"$log"
    rm -f "$log"
}

[ -z "$want_tree" ] || scan_tree
[ -z "$want_msgs" ] || scan_messages

count=0
if [ -s "$found" ]; then
    LC_ALL=C sort -u "$found" -o "$found"
    count="$(grep -c '' "$found")"
    cat "$found"
fi
what="${want_tree:+the tree${tree_rev:+ at $tree_rev}}"
what="$what${want_tree:+${want_msgs:+ and }}${want_msgs:+the messages in $msg_range}"
if [ "$count" -gt 0 ]; then
    echo "scrub-scan: $count finding(s) in $what (the values are not printed)" >&2
    exit 1
fi
echo "scrub-scan: no personal identifiers in $what" >&2
exit 0
