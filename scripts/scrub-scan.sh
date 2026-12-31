#!/usr/bin/env bash
# Personal identifiers must not reach the repository: it is public, so an email, a home path or a
# machine name committed once is published for good. This is the guard that stops them returning.
#
#   ./scripts/scrub-scan.sh [--tree [<rev>]] [--messages <commits>] [--diffs <commits>]
#                           [--allow-file <path>] [--require-denylist] [--redact-entries]
#
#   --tree <rev>          the tracked text files at <rev> (binary files are skipped)
#   --tree                the working tree's tracked files
#   --messages <commits>  the full message of every commit named
#   --diffs <commits>     the lines every commit named ADDS, and the paths it adds, renames or copies:
#                         `--tree` reads only the tip, so a value added in one commit and removed in a
#                         later one is still published by the history while the tip reads clean
#   <commits>             a range (`git log <range>`), or `@<file>`: commit ids, one per line. An
#                         empty file names no commit and scans nothing (never HEAD)
#   --allow-file <path>   the exemptions, in place of the scrub-scan.allow beside this script; a named
#                         file that is missing is an error
#   --require-denylist    a denylist that is missing, or holds no entry, is an error (exit 2) rather
#                         than "value rules skipped"
#   --redact-entries      print every value rule's kind as `a denylist entry`, never its number
#
# At least one of --tree, --messages and --diffs is required. Author and committer headers are not
# scanned. --diffs reads each merge against its first parent, which over-scans what the merge
# brings from its other parents rather than miss a line its resolution wrote.
#
# ATTRIBUTES ARE IGNORED. Every `git grep` and `git log -p` runs with `--attr-source=<the empty
# tree>` and `-c core.attributesFile=/dev/null`, so a `.gitattributes` saying `* -diff` or `binary`
# cannot make a text file read as binary and skip the scan (measured on git 2.51.1: a worktree `*
# -diff` hid a text file from `git grep -I`, and these two settings restored it). `--attr-source`
# needs git 2.40 or later; an older git exits 2. A repository's own `info/attributes` is reachable by
# no flag: `jkb scrub` scans through a view that has none.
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
# apply to the structural kinds only, and only to --tree and --diffs (a commit message has no path).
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
# tracked path), `commit <short-sha>: <kind>` (a message), or `commit <short-sha> <path>:<line>:
# <kind>` and `commit <short-sha> <path>: <kind> in the path` (--diffs, the line in the new file). A path that itself breaks a rule is printed as
# `[redacted path <hash>]`, the start of its blob hash (`printf %s <path> | git hash-object
# --stdin`), so the finding does not publish what it found. A value rule's kind is
# `denylist entry #<n>` (<n> is the entry's line number in the denylist), `git user.name` or
# `git user.email` — or, with --redact-entries, `a denylist entry` for all three, because an output
# an agent can read must not let it confirm which entry a guess matched.
#
# Exit codes: 0 clean; 1 findings (their count goes to stderr); 2 a usage error, a revision or range
# git cannot read, a malformed allow file, or a denylist that cannot be read or holds a short entry.
#
# ITS OWN GIT SETTINGS, NEVER THE CALLER'S. A finding must not become exit 0 because of how the
# machine running the scan is set up: `color.ui=always` coloured `git grep`'s path and line fields,
# so --tree printed escape codes and --diffs matched no added line to its file and lost every
# finding; `log.showRoot=false` skipped a root commit's diff; `diff.submodule=log` printed a
# submodule's change as a summary the patch reader refused (each measured on git 2.51.1, against
# the scanner before it pinned them). So every git
# call goes through `gitp`, which reads no global or system file, no settings from the environment
# and no external diff or pager, and pins on its command line, where it outranks the repository's
# own config, every setting that changes what a read prints. The caller's settings are read once,
# by `caller_config`, for the three it may supply: user.name and user.email (values to scan for)
# and safe.directory (which repositories git may open, passed back on the command line).
#
# Self-contained: it sources nothing and needs only bash, git and coreutils, so the merge
# queue can run a candidate's copy inside its gate jail.
set -uo pipefail
# The caller's repository selection, dropped before any git: the repository scanned is the one the
# working directory is in, and an exported GIT_WORK_TREE or GIT_INDEX_FILE would outrank every -C
# below and scan some other tree.
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR \
      GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES

# caller_config — the only reads of the caller's own git settings, before any of them is dropped:
# user.name and user.email into git_name and git_email, and every safe.directory from a scope git
# honours it in (system, global, command line) into caller_safe as `-c` pairs, in order, so an
# entry that resets the list still resets it. A repository git will not open (another owner) is
# read as no repository, so its own user.name is not taken, as git itself would not take it.
git_name=""
git_email=""
caller_safe=()
caller_config() {
    local scope value
    git_name="$(git config --get user.name 2>/dev/null)" || git_name=""
    git_email="$(git config --get user.email 2>/dev/null)" || git_email=""
    while IFS= read -r -d '' scope && IFS= read -r -d '' value; do
        case "$scope" in
            system | global | command) caller_safe+=(-c "safe.directory=$value") ;;
        esac
    done < <(git config -z --show-scope --get-all safe.directory 2>/dev/null)
}
caller_config
# Every variable that feeds git settings, by its prefix (GIT_CONFIG, _PARAMETERS, _COUNT, _KEY_<n>,
# _VALUE_<n>, _GLOBAL, _SYSTEM, _NOSYSTEM), then those that run a program or change what is shown.
for v in ${!GIT_CONFIG@}; do unset "$v"; done
unset GIT_EXTERNAL_DIFF GIT_DIFF_OPTS GIT_PAGER PAGER GIT_NOTES_REF GIT_NOTES_DISPLAY_REF \
      GIT_ATTR_SOURCE GIT_REPLACE_REF_BASE GIT_SHALLOW_FILE

# gitp … — git under the scan's own settings: every git call below goes through it. No global or
# system file; no replace refs, grafts or lazy fetch (which would let a ref, a file or a promisor
# remote change what an object id reads as); no system attributes file; the caller's safe.directory
# entries; then the pins, which outrank the repository's own config. Each pin is a setting that,
# set otherwise, changes what a read prints: colour codes before `+`, a root commit or a submodule
# shown otherwise, a quoted path, a signature or a column number in the output, context lines
# between hunks, a file read as binary for its size, a grep that walks into submodules, a message
# re-encoded, and a monitor program run on index reads. The per-call flags stay as well.
gitp() {
    GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_ATTR_NOSYSTEM=1 \
        GIT_NO_REPLACE_OBJECTS=1 GIT_NO_LAZY_FETCH=1 GIT_GRAFT_FILE=/dev/null/jkb-no-grafts \
        GIT_TERMINAL_PROMPT=0 \
        git ${caller_safe[@]+"${caller_safe[@]}"} \
        -c color.ui=never -c color.diff=never -c color.grep=never \
        -c log.showRoot=true -c log.showSignature=false -c diff.submodule=short \
        -c core.quotePath=false -c diff.relative=false -c diff.interHunkContext=0 \
        -c grep.column=false -c grep.fullName=false -c submodule.recurse=false \
        -c core.bigFileThreshold=512m -c core.fsmonitor=false \
        -c i18n.logOutputEncoding=UTF-8 "$@"
}

usage() {
    cat <<'USAGE'
usage: scripts/scrub-scan.sh [--tree [<rev>]] [--messages <commits>] [--diffs <commits>]
                             [--allow-file <path>] [--require-denylist] [--redact-entries]
  --tree <rev>          scan the tracked text files at <rev>
  --tree                scan the working tree's tracked files
  --messages <commits>  scan the message of every commit named
  --diffs <commits>     scan the lines and paths every commit named adds
  <commits>             a range, or @<file> of commit ids (an empty file scans nothing)
  --allow-file <path>   read the exemptions from <path>
  --require-denylist    exit 2 when the denylist is missing or empty
  --redact-entries      print a value rule's kind as `a denylist entry`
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
diff_range=""
want_diffs=""
allow_arg=""
require_denylist=""
redact_entries=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --tree)
            want_tree=1
            if [ "$#" -ge 2 ] && [ -n "$2" ] && [ "${2#-}" = "$2" ]; then
                tree_rev="$2"
                shift
            fi ;;
        --messages)
            [ "$#" -ge 2 ] && [ -n "$2" ] || { usage >&2; die2 "--messages needs a range or @<file>"; }
            want_msgs=1
            msg_range="$2"
            shift ;;
        --diffs)
            [ "$#" -ge 2 ] && [ -n "$2" ] || { usage >&2; die2 "--diffs needs a range or @<file>"; }
            want_diffs=1
            diff_range="$2"
            shift ;;
        --allow-file)
            [ "$#" -ge 2 ] && [ -n "$2" ] || { usage >&2; die2 "--allow-file needs a path"; }
            allow_arg="$2"
            shift ;;
        --require-denylist) require_denylist=1 ;;
        --redact-entries) redact_entries=1 ;;
        -h | --help) usage; exit 0 ;;
        *) usage >&2; die2 "unknown argument '$1'" ;;
    esac
    shift
done
if [ -z "$want_tree" ] && [ -z "$want_msgs" ] && [ -z "$want_diffs" ]; then
    usage >&2
    die2 "nothing to scan: pass --tree, --messages and/or --diffs"
fi

top="$(gitp rev-parse --show-toplevel 2>/dev/null)" || die2 "not inside a git work tree"
# The empty tree, in this repository's hash: the attribute source every read below names, so no
# `.gitattributes` (committed or in the work tree) and no `core.attributesFile` takes part.
empty_tree="$(gitp -C "$top" hash-object -t tree /dev/null 2>/dev/null)" \
    || die2 "git could not name the empty tree"
# gitn … — git in the scanned repository, reading no attributes. Every read of file content goes
# through it.
gitn() {
    gitp --attr-source="$empty_tree" -c core.attributesFile=/dev/null -C "$top" "$@"
}
gitn rev-parse --git-dir >/dev/null 2>&1 \
    || die2 "this git cannot ignore attributes (\`--attr-source\` needs git 2.40 or later)"
if [ -n "$tree_rev" ]; then
    gitp -C "$top" rev-parse --verify --quiet "$tree_rev^{tree}" >/dev/null \
        || die2 "--tree: '$tree_rev' names no tree"
fi

# check_commits <option> <commits> — die unless git can read every commit <commits> names.
check_commits() {
    local file
    case "$2" in
        @*)
            file="${2#@}"
            [ -f "$file" ] && [ -r "$file" ] || die2 "$1: cannot read the commit list $file"
            [ -s "$file" ] || return 0
            gitp -C "$top" rev-list --no-walk --stdin -- <"$file" >/dev/null 2>&1 \
                || die2 "$1: git cannot read every commit in $file"
            ;;
        *)
            gitp -C "$top" rev-list "$2" -- >/dev/null 2>&1 \
                || die2 "$1: git cannot read the range '$2'"
            ;;
    esac
}
[ -z "$want_msgs" ] || check_commits --messages "$msg_range"
[ -z "$want_diffs" ] || check_commits --diffs "$diff_range"

# commits_log <commits> <git log option>… — `git log` over <commits> (a range, or @<file> read with
# --no-walk --stdin), attribute-free. An empty @<file> logs nothing: `git log` given no revision would
# read HEAD.
commits_log() {
    local commits="$1"
    shift
    case "$commits" in
        @*)
            [ -s "${commits#@}" ] || return 0
            gitn log --no-walk --stdin "$@" -- <"${commits#@}" ;;
        *) gitn log "$@" "$commits" -- ;;
    esac
}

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
if [ -n "$allow_arg" ]; then
    # Named, so it must be there: a copy of this script with no directory of its own (the one jkb
    # compiles in) always names one, and a typo must not read as "no exemptions".
    [ -e "$allow_arg" ] || die2 "--allow-file names no file"
    allow_file="$allow_arg"
    allow_name="the allow file"
else
    allow_file="$(cd "$(dirname "$0")" && pwd -P)/scrub-scan.allow"
    # Errors name it relative to the repository (an absolute path is the home directory it sits in,
    # which this script exists to keep out of logs); a copy outside the repository keeps its own name.
    allow_name="${allow_file#"$top/"}"
fi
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
# value_label <kind> — <kind> as a finding prints it: `a denylist entry` under --redact-entries.
value_label() {
    if [ -n "$redact_entries" ]; then
        printf '%s' "a denylist entry"
    else
        printf '%s' "$1"
    fi
}
# 1 for a whole-word entry (`~` in the denylist), empty for a substring one.
value_words=()
denylist="${JKB_SCRUB_DENYLIST:-}"
explicit="${denylist:+1}"
if [ -z "$denylist" ] && [ -n "${HOME:-}" ]; then
    denylist="$HOME/.jkb/scrub-denylist"
fi
if [ -z "$denylist" ] || { [ ! -e "$denylist" ] && [ -z "$explicit" ]; }; then
    [ -z "$require_denylist" ] \
        || die2 "no denylist at ~/.jkb/scrub-denylist, and --require-denylist was given"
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
        if [ "${#entry}" -lt 4 ]; then
            # Under --redact-entries the line is not named either: its number is the entry's.
            [ -z "$redact_entries" ] \
                || die2 "a denylist entry is shorter than 4 characters, so it would match half the tree"
            die2 "denylist line $n is shorter than 4 characters, so it would match half the tree"
        fi
        value_labels+=("$(value_label "denylist entry #$n")")
        value_literals+=("$entry")
        value_words+=("$word")
    done <"$denylist" || die2 "the denylist exists but cannot be read"
    [ -z "$require_denylist" ] || [ "${#value_literals[@]}" -gt 0 ] \
        || die2 "the denylist holds no entry, and --require-denylist was given"
fi
if [ "${#git_name}" -ge 4 ] && ! [[ "$git_name" =~ $PLACEHOLDER_RE ]]; then
    value_labels+=("$(value_label "git user.name")")
    value_literals+=("$git_name")
    value_words+=("")
fi
if [ "${#git_email}" -ge 4 ] && ! email_allowed "$git_email"; then
    value_labels+=("$(value_label "git user.email")")
    value_literals+=("$git_email")
    value_words+=("")
fi

# --- the scan ------------------------------------------------------------------------------------
found="$(mktemp)" || die2 "mktemp failed"
hits="$(mktemp)" || die2 "mktemp failed"
diff_dir=""
trap 'rm -f "$found" "$hits"; [ -z "$diff_dir" ] || rm -rf "$diff_dir"' EXIT

# tree_grep <git grep option>… — `git grep -z -n` over the scanned tree into $hits, as
# `<path>\0<line>\0<text>\n` records (`git grep <rev>` prefixes each path with `<rev>:`; the reader
# takes it off). A file rather than a pipe, so a failing git grep stops the scan here.
tree_grep() {
    local status
    gitn grep --no-color -z -n -I "$@" ${tree_rev:+"$tree_rev"} -- >"$hits"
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

# escaped_path <path> — sets `shown` to <path> spelled `$'…'`, as bash's printf %q spells it: a name
# holding a newline would otherwise print as two finding lines (which the sort then separates), and
# one holding an escape sequence would reach the reader's terminal. Byte by byte, so bash 3.2 and
# every locale spell it alike.
escaped_path() {
    local LC_ALL=C s="$1" c o out=""
    while [ -n "$s" ]; do
        c="${s:0:1}"
        s="${s:1}"
        case "$c" in
            $'\n') out+='\n' ;;
            $'\t') out+='\t' ;;
            $'\r') out+='\r' ;;
            \\) out+='\\' ;;
            \') out+="\\'" ;;
            [[:cntrl:]])
                printf -v o '\\%03o' "'$c"
                out+="$o" ;;
            *) out+="$c" ;;
        esac
    done
    shown="\$'$out'"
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
        [[ "$1" != *[[:cntrl:]]* ]] || escaped_path "$1"
    else
        shown="[redacted path $(printf '%s' "$1" | gitp hash-object --stdin | cut -c1-12)]"
    fi
}

# tree_paths — every tracked path in the scanned tree, NUL-separated, into $hits.
tree_paths() {
    if [ -n "$tree_rev" ]; then
        gitp -C "$top" ls-tree -r -z --name-only "$tree_rev" >"$hits"
    else
        gitp -C "$top" ls-files -z >"$hits"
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
    if ! commits_log "$msg_range" --format="${marker}%h%n%B" >"$log"; then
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

# --- --diffs -------------------------------------------------------------------------------------
# One `git log -p -U0` over the commits, split ONCE into the added lines (a file, one line each) and
# a side table naming each one's commit, path and line in the new file. The added lines are then
# matched by the same `git grep` passes, with the same options, as --tree's files, so the two modes
# cannot come to disagree about what a value looks like; only the split is a shell loop.
#
# NO PATH IS EVER READ FROM PATCH TEXT. git C-quotes a header path holding a tab, a newline, a quote
# or a backslash, whatever core.quotePath says, so a path taken from `+++ ` was printed and redacted
# as its quoted spelling: a whole-word entry after `\t` was printed, and reading the quoting back
# was a second parser of git's escapes, wrong the first time it was written. Instead a second
# `git log -z --raw`, with the same diff options, lists every file pair NUL-separated, and the
# patch's `diff --git ` headers are only counted: a commit's Nth header is its Nth raw entry. A
# typechange is the one pair the patch prints twice (a deletion, then a creation). A commit whose
# header and entry counts differ refuses the scan rather than pairing a line with the wrong file.
diff_sha=()
diff_path=()
diff_line=()
# The raw entries in order: the commit (full id) and the new-side path of each `diff --git` header.
raw_commit=()
raw_path=()
# The options both passes take, so they list the same pairs in the same order.
diff_pairs=(--root --no-relative --diff-merges=first-parent)

# read_raw <raw> — `git log -z --raw --no-abbrev --format=%x01%H` into raw_commit/raw_path.
read_raw() {
    local tok sha="" status k=0
    while IFS= read -r -d '' tok; do
        tok="${tok#$'\n'}"
        case "$tok" in
            $'\001'*) sha="${tok#?}"; continue ;;
            :*) ;;
            *) die2 "--diffs: git log --raw printed an entry this cannot read" ;;
        esac
        [ -n "$sha" ] || die2 "--diffs: git log --raw printed an entry before its commit"
        status="${tok##* }"
        IFS= read -r -d '' tok || die2 "--diffs: git log --raw ended inside an entry"
        case "$status" in
            R* | C*) IFS= read -r -d '' tok || die2 "--diffs: git log --raw ended inside a rename" ;;
        esac
        raw_commit[k]="$sha"
        raw_path[k]="$tok"
        k=$((k + 1))
        if [ "${status:0:1}" = T ]; then
            raw_commit[k]="$sha"
            raw_path[k]="$tok"
            k=$((k + 1))
        fi
    done <"$1"
}

# split_patch <patch> — the added lines of <patch> on stdout; the side table into diff_*, indexed by
# the line's number in that output. A hunk is read by its header's counts, so an added line that
# itself starts with `diff --git `, `+++ ` or `@@ ` is content, never a header. Each file's path is
# the raw entry its header stands for.
split_patch() {
    local line sha="" short="" path="" in_hunk=0 old_left=0 new_left=0 at=0 n=0 k=0
    while IFS= read -r line || [ -n "$line" ]; do
        if [ "$in_hunk" -eq 1 ]; then
            case "$line" in
                +*)
                    n=$((n + 1))
                    printf '%s\n' "${line#+}"
                    diff_sha[n]="$short"
                    diff_path[n]="$path"
                    diff_line[n]="$at"
                    at=$((at + 1))
                    new_left=$((new_left - 1)) ;;
                -*) old_left=$((old_left - 1)) ;;
                " "*)
                    at=$((at + 1))
                    old_left=$((old_left - 1))
                    new_left=$((new_left - 1)) ;;
            esac
            [ "$old_left" -gt 0 ] || [ "$new_left" -gt 0 ] || in_hunk=0
            continue
        fi
        case "$line" in
            $'\001'*)
                line="${line#?}"
                sha="${line%% *}"
                short="${line#* }"
                path="" ;;
            "diff --git "*)
                [ "$k" -lt "${#raw_commit[@]}" ] && [ "${raw_commit[k]}" = "$sha" ] \
                    || die2 "--diffs: commit $short lists its files differently in its patch and in --raw"
                path="${raw_path[k]}"
                k=$((k + 1)) ;;
            "@@ "*)
                [[ "$line" =~ ^@@\ -[0-9]+(,([0-9]+))?\ \+([0-9]+)(,([0-9]+))?\ @@ ]] \
                    || die2 "--diffs: git log printed a hunk header this cannot read"
                [ -n "$path" ] || die2 "--diffs: a hunk came before any file header"
                old_left="${BASH_REMATCH[2]:-1}"
                at="${BASH_REMATCH[3]}"
                new_left="${BASH_REMATCH[5]:-1}"
                [ "$old_left" -eq 0 ] && [ "$new_left" -eq 0 ] || in_hunk=1 ;;
        esac
    done <"$1"
    [ "$k" -eq "${#raw_commit[@]}" ] \
        || die2 "--diffs: the patch lists fewer files than --raw (${k} of ${#raw_commit[@]})"
}

# added_grep <git grep option>… — `git grep` over the added lines into $hits, as tree_grep does. In
# a repository of its own, empty but for the file: `--attr-source` is refused outside a repository,
# and inside one it is what keeps an enclosing work tree's `.gitattributes` out.
added_grep() {
    local status
    gitp --attr-source="$diff_empty" -c core.attributesFile=/dev/null -C "$diff_dir/r" \
        grep --no-color --no-index -z -n -I "$@" -- added >"$hits"
    status=$?
    [ "$status" -le 1 ] || die2 "git grep failed on the added lines (exit $status)"
}

# diff_finding <line number in the added lines> <kind> — print one --diffs line finding.
diff_finding() {
    shown_path "${diff_path[$1]}"
    printf 'commit %s %s:%s: %s\n' "${diff_sha[$1]}" "$shown" "${diff_line[$1]}" "$2" >>"$found"
}

scan_diffs() {
    local patch kind p l m i k sha="" tok
    diff_dir="$(mktemp -d)" || die2 "mktemp failed"
    patch="$diff_dir/patch"
    if ! commits_log "$diff_range" -p -U0 --no-color --no-ext-diff --no-textconv --submodule=short \
        --src-prefix=a/ --dst-prefix=b/ "${diff_pairs[@]}" --format='%x01%H %h' >"$patch"; then
        rm -rf "$diff_dir"
        die2 "--diffs: git log failed for '$diff_range'"
    fi
    if ! commits_log "$diff_range" -z --raw --no-abbrev --no-color "${diff_pairs[@]}" \
        --format='%x01%H' >"$diff_dir/raw"; then
        rm -rf "$diff_dir"
        die2 "--diffs: git log --raw failed for '$diff_range'"
    fi
    read_raw "$diff_dir/raw"
    gitp init -q --template= "$diff_dir/r" >/dev/null 2>&1 || die2 "--diffs: git init failed"
    diff_empty="$(gitp -C "$diff_dir/r" hash-object -t tree /dev/null)" \
        || die2 "--diffs: git could not name the empty tree"
    split_patch "$patch" >"$diff_dir/r/added"
    for kind in email home-path mac-hostname; do
        re_of "$kind"
        added_grep -o -i -E -e "$re"
        while IFS= read -r -d '' p && IFS= read -r -d '' l && IFS= read -r m; do
            structural_allowed "$kind" "$m" && continue
            exempt "$kind" "${diff_path[$l]}" && continue
            diff_finding "$l" "$kind"
        done <"$hits"
    done
    for ((i = 0; i < ${#value_literals[@]}; i++)); do
        added_grep -i -F ${value_words[$i]:+"-w"} -e "${value_literals[$i]}"
        while IFS= read -r -d '' p && IFS= read -r -d '' l && IFS= read -r _; do
            diff_finding "$l" "${value_labels[$i]}"
        done <"$hits"
    done
    # The paths each commit adds, renames or copies: a file named after a value publishes it as
    # surely as a line does. NUL-separated, so no path is quoted or split.
    if ! commits_log "$diff_range" -z "${diff_pairs[@]}" --name-only \
        --diff-filter=ACR --format='%x01%h' >"$hits"; then
        rm -rf "$diff_dir"
        die2 "--diffs: git log failed to list the paths of '$diff_range'"
    fi
    while IFS= read -r -d '' tok; do
        case "$tok" in
            $'\001'*) sha="${tok#?}"; continue ;;
            $'\n'*) tok="${tok#?}" ;;
        esac
        [ -n "$tok" ] && [ -n "$sha" ] || continue
        string_kinds "$tok"
        [ "${#kinds[@]}" -gt 0 ] || continue
        shown_path "$tok"
        for k in "${kinds[@]}"; do
            case "$k" in
                email | home-path | mac-hostname) exempt "$k" "$tok" && continue ;;
            esac
            printf 'commit %s %s: %s in the path\n' "$sha" "$shown" "$k" >>"$found"
        done
    done <"$hits"
    rm -rf "$diff_dir"
}

[ -z "$want_tree" ] || scan_tree
[ -z "$want_msgs" ] || scan_messages
[ -z "$want_diffs" ] || scan_diffs

count=0
if [ -s "$found" ]; then
    LC_ALL=C sort -u "$found" -o "$found"
    count="$(grep -c '' "$found")"
    cat "$found"
fi
# shown_commits <commits> — <commits> as the summary names it: a range as given, a list by its count.
shown_commits() {
    case "$1" in
        @*) printf '%s listed commit(s)' "$(grep -c '' "${1#@}")" ;;
        *) printf '%s' "$1" ;;
    esac
}
parts=()
[ -z "$want_tree" ] || parts+=("the tree${tree_rev:+ at $tree_rev}")
[ -z "$want_msgs" ] || parts+=("the messages in $(shown_commits "$msg_range")")
[ -z "$want_diffs" ] || parts+=("the added lines in $(shown_commits "$diff_range")")
what="${parts[0]}"
for ((i = 1; i < ${#parts[@]}; i++)); do what="$what and ${parts[$i]}"; done
if [ "$count" -gt 0 ]; then
    echo "scrub-scan: $count finding(s) in $what (the values are not printed)" >&2
    exit 1
fi
echo "scrub-scan: no personal identifiers in $what" >&2
exit 0
