# Shared shell helpers. Sourced, never executed (no shebang, not +x).
#
#   . "$repo_root/scripts/lib.sh"
#
# TWO RULES HOLD FOR EVERY FUNCTION HERE.
#
# 1. `install_exec` is the only function permitted to write an executable destination.
#    `cp` and `> "$dest"` truncate and rewrite the destination's inode in place, and the
#    destination is routinely a script that is currently executing — see below. The primitive
#    having a test is not enough: the mutation that matters is at a CALL SITE, so each
#    replacement arm is pinned by asserting the destination's inode changed (`inode_of` in
#    scripts/tests/harness.sh), which a rename does and an in-place rewrite does not.
#
# 2. Every function behaves identically whether or not the caller ran `set -e`. A function
#    that REPORTS (install_chainer, reconcile_exclude, install_git_hooks on any path that has
#    already printed a line) returns 0 and speaks entirely through its printed words:
#    `failed` is an outcome, not an exit status. Every fallible command sits in a branch
#    (`if` / `||` / `&&`), never as a bare statement. This is not style. setup.sh's report
#    used to survive only because the call happened to be written `… || true`, which disables
#    `set -e` for the whole function body; without that the subshell died inside
#    `install_chainer`, and setup.sh printed the repo hook and nothing else while
#    `core.hooksPath` was set and that hook was therefore dead.

# warn <message> — a warning on stderr. Here rather than in setup.sh because
# `render_git_hooks_report` is here, and two copies of one line drift.
warn() { printf '\033[33mwarning:\033[0m %s\n' "$*" >&2; }

# This file's own path, so `_override_statuses` can derive a list from the source rather than
# from a copy of it kept beside the test.
_JKB_LIB_SELF="${BASH_SOURCE[0]}"

# _git … — git, with the caller's repository selection stripped out.
#
# EVERY git call in this file goes through it. `GIT_DIR`, `GIT_WORK_TREE` and
# `GIT_COMMON_DIR` outrank `-C`, so with `GIT_WORK_TREE` exported — the standard bare-dotfiles
# shell recipe — `rev-parse --show-toplevel` answered somebody else's tree, and
# `install_git_hooks` then created `.githooks/` INSIDE that unrelated repository and reported
# `dispatch=chained`, the good verdict, while the repo it was actually asked about kept a dead
# hook. Measured on git 2.51.1.
#
# jkb runs inside other people's professional repositories and must not decorate them; that is
# the same rule that keeps it from writing a git ref (D46). A wrapper rather than a note at
# each of the six call sites, because the next one added would forget.
#
# It stops at this file's boundary, deliberately, and the REASON matters because it has been
# stated wrongly twice. A HOOK must honour the environment git hands it — not because a linked
# worktree needs `GIT_DIR` (it does not; git chdirs to the working tree top first, so discovery
# from the cwd answers the same), but because `GIT_DIR` is the only thing naming WHICH
# REPOSITORY the merge was about. A round stripped it on the worktree argument and measured the
# result: `ORIG_HEAD` stopped resolving, and a pull that changed `crates/` reported "no
# build-affecting changes pulled" — the failure the strip was written to prevent, caused by the
# strip. So `scripts/hooks/post-merge` and the `chainer_body` heredoc use bare `git`, and the
# hook detects a redirected working tree instead of fighting it (it cannot win: with `GIT_DIR`
# set and `GIT_WORK_TREE` unset, git regards the CWD as the work-tree top, and git has already
# chdir'd to the redirected one).
#
# Every caller HERE passes `-C "$repo_root"`, so stripping the inherited selection loses
# nothing: this file is asked ABOUT a repository, a hook is run BY one.
# SIX, not three — the same set `gitrepo::REPO_SELECTION_VARS` drops. The three that say WHICH
# repository were here from the start; the three that say which PART of one were added in round 28,
# after `jkb task work` was measured rewriting a foreign repository's index through an inherited
# `GIT_INDEX_FILE`. This wrapper is the shell half of that rule and was left at three for a round.
_git() {
    env -u GIT_DIR -u GIT_WORK_TREE -u GIT_COMMON_DIR \
        -u GIT_INDEX_FILE -u GIT_OBJECT_DIRECTORY -u GIT_ALTERNATE_OBJECT_DIRECTORIES \
        git "$@"
}

# install_exec <dest> — install stdin as an executable file at <dest>, ATOMICALLY.
#
# Writes a temp file in <dest>'s own directory and `mv`s it into place. This is
# load-bearing, not tidiness: `mv` within a directory is a rename, which swaps the
# directory entry and leaves the old inode alone, so a process **currently executing**
# the old file keeps reading the bytes it started with.
#
# `cp`/`> "$dest"` instead truncate and rewrite that inode in place. Bash reads a script
# lazily, by byte offset — so overwriting a running script with one of a different length
# makes the shell resume at an offset that no longer means what it meant, and execute
# whatever fragment it lands on. Observed on the 2026-08-21 pull, where the post-merge
# hook ran setup.sh, setup.sh `cp`d a 2-byte-longer hook over it, and the hook died with
#
#     .git/hooks/post-merge: line 35: i: command not found
#
# on a line that is blank in both versions. That failure was harmless by luck; the same
# shift could silently skip the rest of the hook, which is why the burden belongs here, in
# the one installer, rather than on every script that might be replaced while it runs.
#
# A partial write is also impossible to observe: on any failure the temp file is removed
# and <dest> is left exactly as it was.
install_exec() {
    local dest="$1" dir tmp
    dir="$(dirname "$dest")"
    # `mv file dir` does not fail — it moves the file INSIDE the directory. So without this
    # a <dest> that is a directory (a directory-style hook manager keeps `post-merge/` as a
    # folder of scripts) installs nothing, strands a hidden temp file in there, and returns
    # success. Refuse before writing; the Rust twin `jkb_cli::atomic::write` errors here
    # because `fs::rename` does, and the two must agree.
    if [ -e "$dest" ] && [ ! -f "$dest" ]; then
        printf 'install_exec: %s exists and is not a regular file\n' "$dest" >&2
        return 1
    fi
    # The temp name is deliberately unrelated to <dest> (and hidden) so a half-written file
    # is never mistaken for the thing being installed — e.g. a git hook.
    tmp="$(mktemp "$dir/.jkb-install.XXXXXX")" || return 1
    if cat >"$tmp" && chmod 755 "$tmp" && mv -f "$tmp" "$dest"; then
        return 0
    fi
    rm -f "$tmp"
    return 1
}

# git_hooks_dir <repo_root> — print the directory git runs hooks from. Fails if <repo_root>
# is not a git repo.
#
# NOT `--git-dir`. In a linked worktree that is `<repo>/.git/worktrees/<name>`, which holds
# no hooks: git resolves `hooks/` against the COMMON dir, so a hook installed under
# `--git-dir` goes where git never looks, the installer reports success, and the stale hook
# keeps running. `jkb task work` puts every session in a worktree, so that is the normal
# case here rather than a corner one. `git rev-parse --git-path hooks/post-merge` is the
# authority, and scripts/tests/git-hooks.test.sh checks this against it.
#
# The path comes back relative to <repo_root> for an ordinary checkout (`.git`) and absolute
# for a worktree, so it is normalised here rather than at each call site.
git_hooks_dir() {
    local repo_root="$1" common
    common="$(_git -C "$repo_root" rev-parse --git-common-dir 2>/dev/null)" || return 1
    [ -n "$common" ] || return 1
    case "$common" in /*) ;; *) common="$repo_root/$common" ;; esac
    # `--git-common-dir` answers `.` in a bare repo, which made every reported path read
    # `<repo>/./hooks/post-merge`.
    printf '%s\n' "$(_real_dir "$common")/hooks"
}

# is_linked_worktree <repo_root> — rc 0 when <repo_root> is a LINKED worktree (`git worktree add`),
# rc 1 for a main checkout, and rc 2 outside a repository. Decided by --git-dir against
# --git-common-dir, which differ only in a linked worktree. Taking the common dir's parent as the
# main checkout misread a `--separate-git-dir` clone as a linked worktree, so setup.sh never
# installed the kit there (review round 15).
is_linked_worktree() {
    local gd cd
    gd="$(_git -C "$1" rev-parse --path-format=absolute --git-dir 2>/dev/null)" || return 2
    cd="$(_git -C "$1" rev-parse --path-format=absolute --git-common-dir 2>/dev/null)" || return 2
    [ "$(_real_dir "$gd")" != "$(_real_dir "$cd")" ]
}

# kit_decision <repo_root> — whether setup.sh may refresh the shared dev container kit from here:
# `install` in a main checkout, `worktree` in a linked one, `undecided` when git would not say (an old
# git without --path-format, a safe.directory refusal, a lock). setup.sh's `&& is_linked_worktree` read
# that third answer as "main checkout" and refreshed the kit from what may be a task branch (review
# round 23) -- so the three answers are spelled out here, in the callee, where no caller can fold two.
kit_decision() {
    local rc=0
    is_linked_worktree "$1" || rc=$?
    case "$rc" in
        0) printf 'worktree\n' ;;
        1) printf 'install\n' ;;
        *) printf 'undecided\n' ;;
    esac
}

# main_checkout_of <repo_root> — the MAIN checkout of the repository <repo_root> is in: itself when
# it is not a linked worktree, else the first entry `git worktree list` gives. Taking the common
# dir's parent named a --separate-git-dir checkout's git-dir parent instead (review round 17). setup.sh decides with is_linked_worktree and uses this
# only to name the main checkout in its message.
main_checkout_of() {
    local m rc=0
    is_linked_worktree "$1" || rc=$?
    case "$rc" in
        # Not a linked worktree: it IS the main checkout. Its toplevel, not `worktree list`, which
        # names the git dir itself for a --separate-git-dir checkout (measured on git 2.51.1).
        1) m="$(_git -C "$1" rev-parse --show-toplevel 2>/dev/null)" ;;
        # A linked worktree: git's own answer, the first `worktree list` entry. For a worktree of a
        # --separate-git-dir checkout that answer is the git dir, and there is no better one: git
        # records no path for that main checkout, neither in the list nor as core.worktree
        # (measured on git 2.51.1, review round 18). setup.sh only names it in a message.
        0) m="$(_git -C "$1" worktree list --porcelain 2>/dev/null | sed -n '1s/^worktree //p')" ;;
        *) return 1 ;;
    esac
    [ -n "$m" ] || return 1
    _real_dir "$m"
}

# _real_dir <path> — a directory's physical path, or the path itself when it does not exist.
# Two spellings of one directory (a trailing slash, a symlink, a `..`) must compare equal.
_real_dir() {
    if [ -d "$1" ]; then (cd "$1" 2>/dev/null && pwd -P) || printf '%s\n' "$1"
    else printf '%s\n' "$1"; fi
}

# _hooks_path_read <repo_root> — the ONE read of `core.hooksPath`, and it reads the
# REPOSITORY'S OWN value.
#
# Prints the value and returns 0; returns 1 when the repository stores none, 2 when git will not
# expand the value this repository would actually use, 5 when THIS GIT could not be asked at all
# (it answered 129, unknown option, to every scope) — which is a fact about the binary, not about
# the value — and 6 when THIS MACHINE could not be asked, because the temporary file the
# expansion probe needs could not be created or written. Three different facts with three
# different remedies. Listed here and not only at the arms that return them: the header is what
# a reader consults, and one that stopped at 2 told them a 5 could not happen. Both consumers — `git_hooks_override`, which resolves it to a directory,
# and `git_hooks_exclude_pattern`, which needs the raw string — go through here, because they
# need DIFFERENT things from the SAME fact and reading it twice is how they came to disagree
# about it. They did, measurably: the override refused an environment-injected value while the
# derivation happily used it, so the derivation had the last word and jkb RETRACTED the
# legitimate exclude block for the repository's own chainer.
#
# **`--get-all`, and `command` scope is skipped.** `--get` reports only the WINNING value, and
# a `-c core.hooksPath=X` on the command line — or `GIT_CONFIG_COUNT`/`GIT_CONFIG_PARAMETERS`,
# which `git pull` exports into the hook environment — wins over everything stored. That value
# is the calling process's, not the repository's, and a chainer belongs where the NEXT pull
# will look. Reading only the winner meant a healthy repo pulled with `-c core.hooksPath=…`
# printed three warnings and advised storing a value it had already stored; a repo storing
# none was told to set one, which would have killed `.git/hooks` dispatch outright. Skipping
# those entries answers both correctly with no warning at all: nothing stored reads as
# `dispatch=direct`, and a stored value gets its chainer refreshed as usual.
#
# `--show-scope` is git >= 2.26. An older git exits 129 for the unknown option, which is not
# "cannot expand", so the read falls back to asking each STORED scope BY NAME — never to a
# plain `--get`, which reports the winner and so hands back precisely the environment-injected
# value the scope skip exists to ignore. (It did: chainer installed at the injected path,
# exclude rule written for it, `dispatch=chained` reported, while the repository's own path
# kept none.) Same answer on every git, not a degraded one on an old git.
#
# `|| rc=$?`, never a bare assignment: exit 1 here is the commonest case and a bare one aborts
# an `set -e` shell.
_hooks_path_read() {
    local rc=0 scoped line found=1 value=""
    scoped="$(_git -C "$1" config --show-scope --get-all --path core.hooksPath 2>/dev/null)" || rc=$?
    if [ "$rc" -eq 0 ]; then
        # Precedence order, lowest first, `command` last — so the last entry that is not
        # `command` is the repository's own winning value.
        while IFS= read -r line; do
            [ -n "$line" ] || continue
            case "${line%%$'\t'*}" in command) continue ;; esac
            value="${line#*$'\t'}"
            found=0
        done <<EOF
$scoped
EOF
        [ "$found" -eq 0 ] || return 1
        printf '%s' "$value"
        return 0
    fi
    [ "$rc" -eq 1 ] && return 1
    # No `--show-scope` (git < 2.26). Ask each STORED scope by name instead of falling back to
    # `--get`, which reports the WINNER — i.e. hands back exactly the environment-injected value
    # the scope skip above exists to ignore, so an old git would install the chainer at
    # `-c core.hooksPath=X`, write an exclude rule for it and report `dispatch=chained`, while
    # the repository's own path kept none. `--local`/`--global`/`--system` predate `--show-scope`
    # by a decade, so this is the same question on every git rather than a degraded answer on an
    # old one. (An earlier version of this paragraph went on to say that "an unsupported or
    # unusable `--worktree` just fails and is skipped". It did not — see directly below, which
    # is the correction; the claim is deleted rather than left standing above its own refutation.)
    #
    # `--worktree` is a DISTINCT scope only when `extensions.worktreeConfig` is on. With it off
    # git aliases it to `--local`, already asked — and, measured on 2.51.1, it hard-fails 128
    # ("cannot be used with multiple working trees") in any repo with more than one working
    # tree, which D36 makes the NORMAL state: this checkout has four. Read unconditionally, that
    # layout fact reached the `*)` arm below as "cannot be expanded", discarded the good value
    # `--local` had already found, wrote no chainer, and sent the operator to
    # `--show-origin --get core.hooksPath`, which prints a perfectly normal path — the
    # self-refuting remedy `--show-origin` exists to avoid.
    #
    # `--includes` because a scope flag turns include resolution OFF by default, while
    # `--show-scope --get-all` above leaves it ON. Without it a `core.hooksPath` reached through
    # `[include] path = …` or `includeIf` — the standard split-gitconfig recipe — reads as
    # "the repository stores none", which the caller renders as `dispatch=direct` and prints
    # nothing for, while git itself resolves the hook and jkb writes no chainer. The two
    # branches of this one function have to answer the same question about the same repository.
    # `broken` is THREE-VALUED, and one variable rather than two on purpose. It was a pair —
    # `broken` plus `unprobeable` — and a pair has a state neither arm means: a lower scope
    # setting `unprobeable=1` and a higher one then setting `broken=1` for a genuinely
    # unexpandable winner left the stale 1 standing, and the read returned 6 ("this machine
    # could not be asked") for a value git itself refuses. That is the wrong fact and the wrong
    # remedy — the exact class this file keeps producing — and it was reachable because two
    # flags must be assigned TOGETHER at five sites and one of them assigned only one. One
    # variable makes each arm a single write, so the stale combination cannot be spelled.
    #   0  this scope answered; nothing is broken
    #   1  git will not expand the value this scope resolves  -> rc 2
    #   2  jkb could not build the probe to find out          -> rc 6
    local scope out found2=1 value2="" wtc="" unsupported=0 asked=0 broken=0
    local raw last probe
    # `--local`, because `extensions.worktreeConfig` is a LOCAL-ONLY repository extension: git
    # stores it per repository, so a global one — or a `-c` on the command line, which this
    # function refuses for `core.hooksPath` three lines up — is not this repository's answer.
    # Read with full precedence, a stray global `true` sends the loop into `git config
    # --worktree`, which then exits 128 in any repo with more than one working tree and collapses
    # the whole read to `dispatch=unreadable` with no chainer written. The flag deciding HOW to
    # read must come from the same place as the value.
    wtc="$(_git -C "$1" config --local --bool extensions.worktreeConfig 2>/dev/null)" || wtc=false
    for scope in system global local worktree; do
        if [ "$scope" = worktree ] && [ "$wtc" != true ]; then continue; fi
        asked=$((asked + 1))
        rc=0
        out="$(_git -C "$1" config --"$scope" --includes --get-all --path core.hooksPath 2>/dev/null)" || rc=$?
        # Measured on git 2.51.1: 1 is "not set in this scope", 128 is "set, and git will not
        # expand it" (`~someuser/` for an absent account). 129 is an unknown OPTION, which is
        # how a git predating `--worktree` answers — a fact about the git, not about the value.
        # Anything else is unestablished and must not be spelled as "stores none", which the
        # caller renders as `dispatch=direct` and prints nothing for.
        case "$rc" in
            0) broken=0 ;;
            1) continue ;;
            # 129 is an unknown OPTION — a fact about this git, not about the value. It is how a
            # git predating `--worktree` answers, and it is ALSO how one predating `--includes`
            # would answer: absorbed into "not set in this scope", every scope reads empty and a
            # repo with a stored `core.hooksPath` gets `dispatch=direct`, which prints nothing.
            # So it is counted: all four scopes refusing means the read failed, not that nothing
            # is stored.
            129) unsupported=$((unsupported + 1)); continue ;;
            # 128 is "git will not expand SOMETHING in this scope" — which is not the same as
            # "this scope's answer is unusable". `--path` expands EVERY value it returns, not
            # just the winning one, so ONE broken line anywhere in the file fails the whole
            # read. Measured on 2.51.1 with the split-config recipe `--includes` exists for:
            # `~/.gitconfig` carrying `hooksPath = ~nosuchuser42/hooks` and then an
            # `[include]` whose file sets a good one. `rev-parse --git-path hooks/post-merge`
            # answers `/good/hooks/post-merge` — git resolves it and will run hooks there —
            # while this scope read exits 128 and the repository was reported
            # `dispatch=unreadable` with no chainer. The losing-scope fix one round ago named
            # this same harm one scope out and left it standing one scope in.
            #
            # So the scope is re-asked RAW, and only its LAST value — the one git would
            # actually use from here — is put back to git for expansion. Broken lines that are
            # not the scope's answer are as irrelevant as a broken value in a losing scope.
            128)
                raw="$(_git -C "$1" config --"$scope" --includes --get-all core.hooksPath 2>/dev/null)" \
                    || { broken=1; continue; }
                # The scope's winner, by the same last-entry-wins rule used below.
                last="${raw##*$'\n'}"
                # Asked of GIT, not modelled: `~/` and `~user/` differ only by whether the
                # account exists on THIS machine, which is not a thing to reimplement. A
                # one-key file is the narrowest way to ask about exactly one value.
                #
                # git WRITES the probe as well as reading it, because config values are not
                # plain text and hand-writing `hooksPath = $last` corrupts them. Measured on
                # 2.51.1, `printf` into the file: `/a/b#c` and `/a/b;c` came back truncated at
                # the comment character, leading whitespace was eaten, and `/a/back\slash`
                # exited 128 — a value git resolves perfectly well, reported by THIS arm as
                # unexpandable, which is the exact defect the arm exists to remove. `git config
                # --file <f> <key> <value>` quotes on the way in (`hooksPath = "/a/b#c"`), and
                # all six round-tripped, tilde expansion included.
                #
                # A probe we could not BUILD is its own fact, and rc 6 not rc 2. Both failures
                # here are about this machine — a full disk, a read-only or `noexec` temp mount,
                # a sandbox with a scoped `TMPDIR` — and reporting them as "git will not expand
                # this value" reverts the whole arm to the wrong answer it was added to remove,
                # with a remedy (`--show-origin`) that prints a perfectly ordinary path. `setup.sh`
                # runs unattended from `post-merge`, so the warning is all anyone sees.
                probe="$(mktemp "${TMPDIR:-/tmp}/.jkb-hookspath.XXXXXX")" \
                    || { broken=2; continue; }
                if ! _git config --file "$probe" core.hooksPath "$last" 2>/dev/null; then
                    rm -f "$probe"; broken=2; continue
                fi
                if out="$(_git config --file "$probe" --path --get core.hooksPath 2>/dev/null)"; then
                    rm -f "$probe"
                    broken=0
                else
                    rm -f "$probe"
                    # THIS scope's answer is the unexpandable one, so a lower scope's value is
                    # not what git would use either.
                    broken=1
                    continue
                fi
                ;;
            *) broken=1; continue ;;
        esac
        # Last entry within a scope wins, as git itself resolves it. Command substitution has
        # already eaten the trailing newline, so a single empty value arrives as "" — which is
        # `core.hooksPath` set to the empty string, a state `git_hooks_override` reports as
        # rc 3 and must not be confused with "no value here".
        value2="${out##*$'\n'}"
        found2=0
    done
    # Every scope we asked refused the options: we did not establish "stores none", we failed to
    # ask. Spelling that as "not set" is the one answer the caller renders silently.
    # rc 5, not 2. Both are "unestablished", but they are different facts with different
    # remedies: 2 is a VALUE this machine cannot expand (`~someuser/` for an absent account),
    # whose refusal sends the operator to `--show-origin` to find it; 5 is a GIT too old to be
    # asked, where `--show-origin` would print something perfectly normal and the only remedy is
    # a newer git. A refusal must name a remedy that is true of the thing refused.
    if [ "$found2" -ne 0 ] && [ "$asked" -gt 0 ] && [ "$unsupported" -eq "$asked" ]; then
        return 5
    fi
    # A break at the highest-precedence scope that answered: git would fail here too — unless
    # what broke was OUR probe rather than git's expansion, which is a different fact (6).
    # Read from the ONE variable the loop wrote, so the last scope to break is the one answered
    # for; a second flag read alongside it is what let a lower scope's failure win.
    case "$broken" in
        0) ;;
        2) return 6 ;;
        *) return 2 ;;
    esac
    [ "$found2" -eq 0 ] || return 1
    printf '%s' "$value2"
    return 0
}

# git_hooks_override <repo_root> — print the absolute `core.hooksPath` in effect for
# <repo_root>, or nothing when there is none. Returns 0 for both of those — "no override" is
# an answer, not a failure. The OTHER codes each name a way the setting yields no one hooks
# directory, and each is its own code because each needs its own sentence and its own repair —
# codes 2, 3 and 4 are ways the VALUE is unusable, code 5 is this git being unable to say:
#
#   2  git will not expand it (`~someuser` for an account this machine does not have)
#   3  it is set to the empty string (git resolves it to `/post-merge` and finds nothing)
#   4  it is relative and this repository has no working tree, so git anchors it on the
#      INVOKING PROCESS'S current directory and there is no one place at all
#   5  this git answered 129 (unknown option) to every scope we could ask, so nothing about
#      the repository's own value was established — a fact about the GIT, not about the value,
#      and the two need different remedies
#
# One code for all of them sent the operator a check that prints a perfectly normal value for
# code 4, which is the same failure `--show-origin` was introduced to fix for code 3 — and the
# same reason code 5 is not code 2: `--show-origin` prints something perfectly normal there too.
#
# Both halves are corrections of a cwd-scoped read, and both fail silently:
#
#   * `git config --get core.hooksPath` answers for whatever repository the CALLER happens to
#     be standing in. Read from another project, setup.sh wrote jkb's chainer into *that*
#     project's hooks directory; missed because the caller stood outside jkb while jkb itself
#     sets the key, it wrote no chainer at all — leaving the repo hook dead, which is the one
#     thing the chainer exists to prevent, under a success message.
#   * a relative value is resolved by git against the top of <repo_root>'s working tree
#     (githooks(5): git chdirs there before running a hook), NOT against `$PWD` — so letting
#     `mkdir -p` resolve it put the chainer one directory per subdirectory you ran from.
#
# `git rev-parse --git-path hooks/post-merge` honours this setting, which is what lets
# scripts/tests/git-hooks.test.sh check the result against git's own answer.
git_hooks_override() {
    local repo_root="$1" configured top
    # `--path` makes git do its own expansion: `~/x` via $HOME and `~user/x` via passwd,
    # which a hand-rolled `${v/#\~/$HOME}` gets wrong for the second form — it produced
    # `/Users/opop/hooks` for `~op/hooks`, a directory git never looks in, and
    # setup.sh then created it and reported success. A relative value stays relative, so the
    # branch below is unaffected.
    # `git config --get` exits 1 for "not set" and something else for "could not read it" —
    # a `~someuser/hooks` for an account absent on this machine exits 128 (`failed to expand
    # user dir`), which is the ordinary state of a dotfiles-shared ~/.gitconfig. Folding the
    # second into the first reported the BEST verdict (`dispatch=direct`, rendered silently)
    # for a repo in which git cannot resolve its hooks path at all. `dispatch` is three-valued
    # exactly so an unestablished answer is not spelled as the good one.
    # `|| rc=$?`, never a bare assignment. A bare `x="$(cmd)"` is a simple command, so under
    # `set -e` a non-zero substitution aborts the shell — and exit 1 here is the COMMONEST
    # case, `core.hooksPath` not set at all. This file's header promises every function
    # behaves the same with `set -e` on or off; that promise was being kept only by how the
    # one caller happens to spell the call. Same shape as the ERR-trap lesson in D50.
    local rc=0
    configured="$(_hooks_path_read "$repo_root")" || rc=$?
    case "$rc" in
        0) ;;
        1) return 0 ;;      # the repository stores none
        5) return 5 ;;      # this git could not be asked at all (see `_hooks_path_read`)
        6) return 6 ;;      # this MACHINE could not be asked: the expansion probe needs a temp file
        *) return 2 ;;      # set, and git will not expand it
    esac
    # Set to the empty string is NOT "not set". Measured: `config --get --path` exits 0
    # printing nothing, `rev-parse --git-path hooks/post-merge` answers `/post-merge`, and
    # `git hook run post-merge` says "cannot find a hook named post-merge" — the repo hook is
    # dead. Folded into "not set", the caller reported `dispatch=direct`, which the renderer
    # prints nothing for: the D34 post-merge automation silently off, which is the exact harm
    # `dispatch` was made many-valued to surface.
    [ -n "$configured" ] || return 3
    case "$configured" in
        /*) ;;
        *)
            # A relative value is anchored at the WORKING TREE TOP. With no working tree there
            # is no anchor at all: git resolves it against the invoking process's current
            # directory, so `git --git-dir=B rev-parse --git-path hooks/post-merge` answers
            # `<cwd>/.githooks/post-merge` and `git hook run post-merge` executes whatever
            # copy is under the cwd it happens to be run from. Measured on git 2.51.1 from
            # three different directories.
            #
            # A previous round called the git dir "git's own rule" for that case, on a
            # measurement taken with the cwd SET TO the git dir — which cannot tell the two
            # apart. jkb then installed a chainer there and reported the good verdict, while a
            # `git pull` in a linked worktree ran `<worktree>/.githooks/post-merge`, which did
            # not exist. There is nothing to resolve to, so rc 2 and say so; running setup.sh
            # against a worktree instead resolves normally and installs the chainer where that
            # worktree's pulls will find it.
            top="$(_git -C "$repo_root" rev-parse --show-toplevel 2>/dev/null)" || return 4
            [ -n "$top" ] || return 4
            configured="$top/$configured"
            ;;
    esac
    printf '%s\n' "$configured"
}

# --- the hooks jkb installs, and their chainers -------------------------------------------
# jkb installs exactly two repo hooks, from `scripts/hooks/<name>`: `post-merge` (D34.5: re-run
# setup.sh and close merged tasks after a pull) and `pre-push` (refuse to publish history that
# does not descend from the public root). Every helper below that names a hook takes the name
# as an argument and refuses any other, so a third hook is a deliberate edit to this list rather
# than a path a typo can reach.
jkb_hook_names="post-merge pre-push"

# jkb_hook_name_ok <name> — rc 0 when <name> is one of `jkb_hook_names`.
jkb_hook_name_ok() {
    local n
    for n in $jkb_hook_names; do
        [ "$1" = "$n" ] && return 0
    done
    return 1
}

# `core.hooksPath` REPLACES .git/hooks, so a repo-local hook is silently dead whenever one is
# configured. setup.sh therefore also installs a chainer there that dispatches back to the
# repo hook. Both the body and the install arms live here, not inline in setup.sh, so
# scripts/tests/chainer.test.sh can drive them: while they were a heredoc plus three inline
# arms, reverting the dispatch line below to `--git-dir` left the entire gate green — and
# check.sh and ci.yml both justify the shell-test stage on exactly that reachability claim.

# chainer_body <name> — the chainer jkb installs today for hook <name>.
#
# ONE TEMPLATE, the name substituted. For `post-merge` it is byte-for-byte the body shipped
# before `pre-push` existed — chainer.test.sh keeps that body as a fixture and compares — so
# every chainer already installed stays `up-to-date` and no frozen `_v2` was needed. The `exec`
# keeps stdin, which `pre-push` reads its refs from.
#
# The template is cat'd by its own function and captured, never a heredoc inside `$( )`: macOS
# /bin/bash 3.2 scans `$( )` for its paren without honouring heredoc bodies, so the apostrophe
# below opened a quote and lib.sh failed to parse (dev-scripts.test.sh case34 guards it).
chainer_body() {
    local name="$1" body
    jkb_hook_name_ok "$name" || return 1
    body="$(_chainer_template)"
    printf '%s\n' "${body//@HOOK@/$name}"
}

# _chainer_template — `chainer_body`'s text, with `@HOOK@` where the hook name goes.
_chainer_template() {
    cat <<'CHAIN'
#!/bin/sh
# Global @HOOK@ chainer. `core.hooksPath` bypasses .git/hooks, so dispatch to the
# repo-local hook if one exists (mirrors the commit-msg chainer).
#
# `--git-common-dir`, not `--git-dir`: in a linked worktree the latter is the per-worktree
# directory, which holds no hooks. Git resolves `hooks/` against the common dir.
#
# Written by jkb's scripts/setup.sh. Edit it and jkb will stop updating it — by design: it
# can only recognise its own work byte-for-byte, and refuses to overwrite anything else.
common_dir="$(git rev-parse --git-common-dir 2>/dev/null)" || exit 0
[ -n "$common_dir" ] || exit 0
repo_hook="$common_dir/hooks/@HOOK@"
[ -x "$repo_hook" ] && exec "$repo_hook" "$@"
exit 0
CHAIN
}

# chainer_body_v1 — FROZEN. The post-merge chainer shipped before the `--git-common-dir` fix;
# it dispatches to `--git-dir`, so under it a pull inside any worktree finds no repo hook.
# Kept verbatim so `install_chainer` can recognise one and upgrade it. POST-MERGE ONLY: an old
# body can only be recognised under the name it shipped for, and `pre-push` never had one.
#
# Changing `chainer_body` means adding the outgoing body here as the next `_vN`, and to
# `chainer_known_bodies`. Skipping that step is not silent: the old chainer stops being
# recognised and is reported as foreign — it is never overwritten.
chainer_body_v1() {
    cat <<'CHAIN'
#!/bin/sh
# Global post-merge chainer. `core.hooksPath` bypasses .git/hooks, so dispatch to the
# repo-local hook if one exists (mirrors the commit-msg chainer).
repo_hook="$(git rev-parse --git-dir 2>/dev/null)/hooks/post-merge"
[ -x "$repo_hook" ] && exec "$repo_hook" "$@"
exit 0
CHAIN
}

# chainer_known_bodies <name> — every body jkb has written for <name>, current first. Each is a
# command line (function and argument) printed one per line.
chainer_known_bodies() {
    printf 'chainer_body %s\n' "$1"
    case "$1" in post-merge) printf 'chainer_body_v1\n' ;; esac
}

# install_chainer <path> — install/refresh the chainer at <path>, printing exactly one word:
#
#   installed   there was nothing there
#   up-to-date  already byte-identical to chainer_body
#   refreshed   byte-identical to a KNOWN OLDER body, so jkb wrote it and upgraded it
#   foreign     anything else — left completely alone
#   failed      we should have written it and could not
#
# `failed` is a WORD, not an exit status, and this function always returns 0. See the
# `set -e` rule in this file's header: a reporter that dies mid-report takes its own report
# with it, and the caller then prints a success line and nothing else.
#
# Ownership is byte equality against a body jkb actually wrote, never a marker inside the
# file. A grep for the comment line was the first attempt and it is a proxy for the claim
# rather than the claim: a user who adds a line to *our* chainer still matches it, and the
# refresh arm then replaced their file, unattended, on an ordinary `git pull`, with no
# backup and the same "(refreshed)" message as the intended upgrade. Byte equality IS the
# claim "we wrote every byte of this", so it cannot be satisfied by a file we did not write.
#
# The hook it chains is the path's own basename — a chainer lives at `<core.hooksPath>/<name>`,
# which is the fact git itself goes by — so there is no second argument to disagree with it. A
# basename that is not one of `jkb_hook_names` is `failed`: nothing was written.
install_chainer() {
    local dest="$1" name body
    name="${dest##*/}"
    jkb_hook_name_ok "$name" || { printf 'failed\n'; return 0; }
    if [ ! -e "$dest" ]; then
        chainer_body "$name" | install_exec "$dest" || { printf 'failed\n'; return 0; }
        printf 'installed\n'
        return 0
    fi
    if [ ! -f "$dest" ]; then
        printf 'foreign\n'
        return 0
    fi
    # `-x` as well as the bytes: git skips a hook that is not executable, so "the bytes match"
    # is not the claim being made — "git will run our chainer" is. This is the only arm that
    # skips install_exec, so it is the only one where the mode is not set as a side effect;
    # a restore from backup or an `rsync` without `-p` lands here at mode 644 and would be
    # reported healthy while the repo hook silently never runs.
    if [ -x "$dest" ] && chainer_body "$name" | cmp -s - "$dest"; then
        printf 'up-to-date\n'
        return 0
    fi
    # Anything else that is byte-for-byte a body jkb has written — the CURRENT one at the
    # wrong mode included, since `chainer_body` heads this list and the arm above required
    # `-x` as well as the bytes. There is deliberately no separate wrong-mode arm: it ran the
    # identical comparison and took the identical branch, so the `-x` distinction was
    # expressed in two places that had to agree, in the one function whose whole value is
    # that its ownership rule is legible.
    while IFS= read -r body; do
        # Word-split on purpose: each entry is a function and its argument, neither with a space.
        # shellcheck disable=SC2086
        if $body | cmp -s - "$dest"; then
            chainer_body "$name" | install_exec "$dest" || { printf 'failed\n'; return 0; }
            printf 'refreshed\n'
            return 0
        fi
    done <<EOF
$(chainer_known_bodies "$name")
EOF
    printf 'foreign\n'
}

# --- hiding the chainer from `git status` -------------------------------------------------
# A RELATIVE `core.hooksPath` (`core.hooksPath = .githooks`) resolves inside the working tree,
# so the chainer is an untracked file there: every `jkb task work` session reads dirty, and
# `jkb task land` refuses a dirty target — recreated by the next pull, so deleting it does not
# help. `.git/info/exclude` is the local, unpushed write the project already sanctions for
# exactly this (D36 does it for `.jkb/`); editing the tracked `.gitignore` of someone's repo
# is not.
#
# The rule is RECONCILED on every run, not written once. Adding it on the run that installs a
# chainer and never revisiting it meant a user who later replaced that chainer with their own
# hook had their file git-ignored for ever: run 2 reported `chainer=foreign`, left run 1's
# rule in place, and `git status` went silent with nothing attributing it to jkb.
#
# Ownership is the chainer lesson applied a second time. jkb writes a MARKED two-line block,
# and only ever retracts that exact adjacent pair — so a bare pattern, which may be a rule the
# user wrote themselves, is reported and never deleted. Byte identity is the claim "we wrote
# this"; a pattern on its own cannot make it.

# exclude_marker <name> — the comment line jkb writes above the exclude pattern for hook <name>.
#
# It names its PURPOSE as well as its author, because jkb is not the only writer of marked
# blocks in this file: `session::ensure_excluded` (crates/jkb-cli/src/session.rs) writes
# `# jkb task sessions (git worktrees)` + `/.jkb/` from Rust. That block survives every sweep
# here precisely because its marker is not in `exclude_known_markers` — never add it.
#
# Changing it means adding the outgoing text as the next `exclude_marker_vN` AND to
# `exclude_known_markers`, exactly as `chainer_body_v1` does. Forgetting is not silent: the
# old block stops being recognised, so it is reported as unowned rather than retracted.
#
# THE NAME IS IN THE MARKER, and that is what keeps the two hooks' blocks apart: a reconcile for
# one hook recognises, sweeps and rewrites only blocks carrying its own name. Were it to sweep
# every jkb block, installing `pre-push` would retract `post-merge`'s block as stale on every run
# and the next post-merge install would add it back — two installers undoing each other in the
# user's file. For `post-merge` the text is byte-for-byte the marker shipped before the name was
# a parameter, so existing blocks stay recognised.
exclude_marker() {
    jkb_hook_name_ok "$1" || return 1
    printf '# jkb: the %s chainer, which core.hooksPath resolves inside this working tree\n' "$1"
}

# Every marker generator jkb has ever shipped; each is called with the hook name.
exclude_known_markers="exclude_marker"

# _exclude_line <raw line> — the line as GIT reads it.
#
# git trims one trailing CR from every line of an ignore/exclude file (`dir.c`), so a CRLF
# file is perfectly functional to git and our own comparisons must agree with it. They did
# not: on such a file nothing matched, so `reconcile_exclude` neither recognised its own block
# nor saw the pattern at all, and appended a fresh one on EVERY qualifying pull — unbounded
# growth in a file of the user's rules, which is the harm this whole reconciliation exists to
# avoid. Comparisons are trimmed; what gets written back is the untrimmed original, so a CRLF
# file is not silently converted.
_exclude_line() { printf '%s' "${1%$'\r'}"; }

# _is_exclude_marker <line> <name> — is this one of the marker lines jkb has ever written for
# hook <name>? Another hook's marker is NOT one: see `exclude_marker`.
_is_exclude_marker() {
    local line marker
    line="$(_exclude_line "$1")"
    for marker in $exclude_known_markers; do
        [ "$line" = "$("$marker" "$2")" ] && return 0
    done
    return 1
}

# _exclude_mentions <file> <pattern> — does any line of <file> exclude <pattern>?
#
# Not `grep -qxF`: that is a second way of asking the question `_exclude_without_our_block`
# already asks, and the two came apart on exactly the input where it matters. One reading
# rule, applied by both.
_exclude_mentions() {
    local file="$1" pattern="$2" line
    [ -f "$file" ] || return 1
    while IFS= read -r line || [ -n "$line" ]; do
        [ "$(_exclude_line "$line")" = "$pattern" ] && return 0
    done <"$file"
    return 1
}

# _exposure_answer <absolute dir> <tops> <skip, or empty> — the one answer for "this path is
# not anchorable to the main checkout": `exposed …` if it is inside some working tree anyway,
# `none …` if it is inside none.
#
# One function because there are two branches that ask it — bare and non-bare — and two copies
# of a four-line answer are two answers waiting to drift. The distinction they carry is the one
# this area keeps getting wrong: `none` is proven absence and licenses the sweep to retract;
# `exposed` is a real untracked file in a real tree that jkb is declining to hide.
_exposure_answer() {
    local dir="$1" tops="$2" skip="$3" hit
    hit="$(_worktree_containing "$dir" "$tops" "$skip")" || hit=""
    if [ -n "$hit" ]; then
        printf 'exposed (the chainer is inside the worktree at %s; an anchored rule would hide that path in every worktree, so it is left visible)\n' "$hit"
    else
        printf 'none (core.hooksPath is outside every working tree, so nothing of ours is hidden)\n'
    fi
}

# git_hooks_exclude_pattern <repo_root> <name> — the ONE exclude pattern jkb wants in this
# repository for hook <name>, as exactly one of FOUR lines:
#
#   pattern <glob>       this is what must be excluded
#   none <reason>        PROVEN absence: nothing of ours is inside any working tree
#   exposed <reason>     ours IS inside a working tree and an anchored rule cannot hide it
#   undecided <reason>   git would not answer; nothing was established, so change nothing
#
# The last three are not interchangeable and the caller must not collapse them: `none` licenses
# the sweep to retract, `undecided` must not, and `exposed` is a warning. Reading two shapes
# from a header that described two is how `undecided` came to be spelled `none` in the first
# place.
#
# THE RULE THIS FUNCTION EXISTS FOR: the desired state is a pure function of facts every
# worktree shares — the raw `core.hooksPath` value, the common dir, the main checkout — and
# never of the worktree that happens to be running. `.git/info/exclude` lives in the common
# dir and applies to every worktree at once, so a desired state computed from
# `--show-toplevel` differs per run, and a sweep that enforces it turns that disagreement
# into a flip-flop: a main-checkout run added the block, the next run from a `jkb task work`
# session retracted it, and the main checkout read dirty in between — which is exactly the
# state `jkb task land` refuses. D36 makes that the normal case, not a corner one.
#
# So the pattern comes from the CONFIG STRING, not from resolving a path and stripping a
# toplevel back off it. A relative `core.hooksPath` is resolved by git against each
# worktree's own top (githooks(5)), so one anchored pattern is simultaneously right for all
# of them. An absolute one is inside at most one tree, and is only hidden when that tree is
# the main checkout: an anchored pattern applies to every worktree, so hiding a path that
# exists only inside one linked session would hide any same-named path in all the others.
#
# Residual, stated rather than detected: `extensions.worktreeConfig` can make
# `core.hooksPath` genuinely per-worktree, and then no shared desired state exists. Nothing
# here detects that; the failure is a pattern computed for one worktree's value, which is the
# pre-existing behaviour rather than a new one.
git_hooks_exclude_pattern() {
    local repo_root="$1" name="${2:-}" configured scoped rc rel line wt hit=""
    local tops="" main_top="" bare=0 rec=0
    if ! jkb_hook_name_ok "$name"; then
        printf 'undecided (no hook named %s is installed by jkb)\n' "${name:-<none>}"
        return 0
    fi
    # Every worktree's top, main first, and whether the main entry is BARE. Asked of the
    # repository through the porcelain rather than `--is-bare-repository` of `$repo_root`:
    # in a bare-repo-plus-worktrees layout that question answers `false` from a worktree, the
    # bare git dir became the "main checkout", and a pattern derived from it marked the user's
    # own untracked file ignored while hiding nothing — and gave two different answers from
    # two places, falsifying this function's whole claim.
    # A worktree path containing a newline would break this parse; `--porcelain -z` is the
    # cure and needs git 2.36 plus `read -d ''`. Stated rather than built: the failure is a
    # wrong `none`, which hides nothing and destroys nothing.
    while IFS= read -r line; do
        case "$line" in
            "worktree "*)
                rec=$((rec + 1))
                wt="$(_real_dir "${line#worktree }")"
                if [ "$rec" -eq 1 ]; then main_top="$wt"; fi
                tops="$tops$wt
"
                ;;
            # Only the FIRST record's `bare`. The guard here used to test `first -eq 0`, true
            # of every record after the first, and a `$hit` that is always empty at this point.
            bare) if [ "$rec" -eq 1 ]; then bare=1; fi ;;
        esac
    done <<EOF
$(_git -C "$repo_root" worktree list --porcelain 2>/dev/null)
EOF
    if [ -z "$main_top" ]; then
        printf 'undecided (the repository'"'"'s worktrees could not be listed)\n'
        return 0
    fi
    # The SAME read `git_hooks_override` makes, because it is the same fact — including its
    # skip of `command` scope. Reading it separately is what let this function derive a pattern
    # from an environment-injected path while the override refused it; an empty answer here
    # becomes `want=no` at the caller, so the derivation swept away the block for the
    # repository's own chainer.
    rc=0
    configured="$(_hooks_path_read "$repo_root")" || rc=$?
    case "$rc" in
        0) ;;
        1) printf 'none (no core.hooksPath, so nothing of ours is inside the tree)\n'; return 0 ;;
        # `undecided`, not `none`: `none` means PROVEN absence, and the caller turns that
        # into want=no — so a transient git failure swept jkb's own block away and reported
        # "jkb no longer stands behind hiding it", which is false. jkb could not check.
        # `git_hooks_override` already answers rc 2 and `dispatch=unreadable` for this exact
        # condition; one fact must not have two verdicts.
        *) printf 'undecided (core.hooksPath could not be read)\n'; return 0 ;;
    esac
    [ -n "$configured" ] || { printf 'none (core.hooksPath is empty)\n'; return 0; }

    case "$configured" in
        /*)
            configured="$(_real_dir "$configured")"
            # Bare-ness disqualifies THIS branch only, and that is the whole of what it means
            # here: a bare repository has no checkout to anchor an absolute path against, so
            # `$main_top` is the bare git dir. Asked at the top of the function it answered for
            # every branch — and a RELATIVE `core.hooksPath` in a bare-repo-plus-worktrees
            # layout needs no main checkout at all. It resolves inside each linked worktree,
            # exactly as it does anywhere else, so returning `none` there dropped a working
            # exclusion and made jkb retract the block it had written itself.
            if [ "$bare" -eq 1 ]; then
                # Skip the main entry: `worktree list` reports the bare git dir as a record,
                # and it is not a working tree — naming it as one told the user their chainer
                # was inside a tree that does not exist.
                _exposure_answer "$configured" "$tops" "$main_top"
                return 0
            fi
            if [ "$configured" = "$main_top" ]; then
                rel=""
            else
                case "$configured/" in
                    "$main_top"/*) rel="${configured#"$main_top"/}" ;;
                    *)
                        # Not in the main checkout. If it is inside SOME other worktree the
                        # chainer is a real untracked file in a real tree, and saying `none`
                        # — which the renderer prints nothing for — left that tree dirty for
                        # ever with nothing attributing the file to jkb. An anchored rule
                        # applies to every tree at once, so hiding it is not available; being
                        # quiet about it is not the same trade.
                        # No skip: this arm is reached only when `$configured` did NOT
                        # match `"$main_top"/*`, so main cannot match here either.
                        _exposure_answer "$configured" "$tops" ""
                        return 0 ;;
                esac
            fi
            ;;
        *)
            rel="$(_normalize_rel "$configured")" \
                || { printf 'none (core.hooksPath resolves above the working tree)\n'; return 0; }
            ;;
    esac
    # An empty `rel` is the tree root, which is a real place to hide something, not a reason
    # to give up: `core.hooksPath = .` puts the chainer at `<root>/<name>`.
    printf 'pattern /%s\n' "${rel:+$rel/}$name"
}

# _worktree_containing <absolute dir> <tops, newline-separated> <skip, or empty> — print the
# working tree that contains <absolute dir>, if any.
#
# A `read` loop, never `for x in $tops`: that word-splits on spaces, and a checkout under
# `~/My Projects/` is not exotic. One implementation because there are two callers — the bare
# and non-bare branches — and two would be two ideas of what "contains" means.
_worktree_containing() {
    local dir="$1" tops="$2" skip="$3" wt
    while IFS= read -r wt; do
        [ -n "$wt" ] || continue
        [ -n "$skip" ] && [ "$wt" = "$skip" ] && continue
        case "$dir/" in "$wt"/*) printf '%s' "$wt"; return 0 ;; esac
    done <<EOF
$tops
EOF
    return 1
}

# _normalize_rel <relative path> — the path as a clean sequence of segments, or non-zero if
# it escapes the tree. Empty output means "the tree root itself".
#
# Segment-wise, not a couple of prefix strips: `.`, `a/.`, `a//b`, `.//x` and `hooks/./x` are
# all legal `core.hooksPath` values that a pair of strips turns into `/./post-merge`,
# `/a/./post-merge`, `/a//b/post-merge` … — patterns git does not match. Nothing is destroyed,
# but the chainer stays visible and the tree reads dirty for ever, which is the whole failure
# this exclusion exists to prevent, arrived at quietly.
_normalize_rel() {
    local rest="$1" out="" seg
    while [ -n "$rest" ]; do
        seg="${rest%%/*}"
        case "$rest" in */*) rest="${rest#*/}" ;; *) rest="" ;; esac
        case "$seg" in
            ''|.) continue ;;
            ..)
                # An INTERIOR `..` resolves: `x/../y` is `y`, plainly inside the tree.
                # Refusing every `..` reported "escapes the working tree" for a path that
                # does not, and the reason was printed as a silent `none` — so the chainer
                # stayed visible and the tree read dirty, which is the failure this exists
                # to prevent, under a message that was false about why.
                [ -n "$out" ] || return 1
                # Pop one segment. `${out%/*}` alone is a no-op when `out` holds a single
                # segment with no `/` in it, which left `x/../y` as `x/y`.
                case "$out" in
                    */*) out="${out%/*}" ;;
                    *) out="" ;;
                esac
                continue
                ;;
        esac
        out="${out:+$out/}$seg"
    done
    printf '%s' "$out"
}

# _is_exclude_pattern_line <line> <name> — can this line be the pattern half of a jkb block for
# hook <name>?
#
# Positive definition, so every bad shape follows from it instead of being a case to
# remember: non-empty, not itself a marker, and not a comment. A marker paired with a marker
# used to be read as a block whose "pattern" was the marker's own text — so jkb retracted
# BOTH marker lines, printed `retracted # jkb: …`, and left a bare pattern it would then
# report `unowned` and refuse to touch for ever. That is the silent-and-permanent harm the
# marked-block rule exists to end, caused by the parser.
_is_exclude_pattern_line() {
    local line
    line="$(_exclude_line "$1")"
    [ -n "$line" ] || return 1
    _is_exclude_marker "$line" "$2" && return 1
    case "$line" in '#'*) return 1 ;; esac
    return 0
}

# _exclude_write <file> [line…] — replace <file> with the given lines, atomically.
#
# THE ONLY writer of `.git/info/exclude` in this file, used by the sweep and by the append
# alike. The append used to go straight in with two `>>` redirections — a separator newline,
# then marker+pattern — which is two writes with no rollback: a disk that fills between them
# leaves the user's file with a stray newline and half a marker line, under a report saying
# the step did not land. Through here that report is true of every failure.
#
# `cp -p` first so the replacement inherits the destination's mode rather than a fresh file's,
# and the write status is CHECKED — `printf` to a full disk fails after emitting part of its
# output, and dropping that status once renamed a truncated file over every rule the user owns
# under the word `retracted`.
_exclude_write() {
    local file="$1" tmp
    shift
    tmp="$file.jkb.$$"
    if [ -e "$file" ]; then
        cp -p "$file" "$tmp" 2>/dev/null || { rm -f "$tmp"; return 1; }
    fi
    if [ "$#" -eq 0 ]; then
        : >"$tmp" || { rm -f "$tmp"; return 1; }
    elif ! printf '%s\n' "$@" >"$tmp"; then
        rm -f "$tmp"
        return 1
    fi
    mv -f "$tmp" "$file" || { rm -f "$tmp"; return 1; }
}

# reconcile_exclude <repo_root> <name> <pattern, or empty> <want> [empty_report] [undecided_reason]
# — make `.git/info/exclude` agree with the desired state for hook <name>, printing complete
# report lines:
#
#   exclude=added <pattern>          we wrote our marked block
#   exclude=kept <pattern>           a rule already excludes it (ours, or the user's)
#   exclude=retracted <pattern>      a block of ours was there and should not be; it is gone
#   exclude=deduplicated <pattern>   extra copies of the block we are keeping were removed
#   exclude=tidied <n> marker(s)     orphaned jkb marker lines were removed
#   exclude=unowned <pattern>        a rule excludes it that jkb cannot prove it wrote — kept
#   exclude=exposed <reason>         ours IS inside a working tree and cannot be hidden there
#   exclude=undecided <reason>       nothing was decided about THIS pattern
#   exclude=none <reason>            nothing to do
#   exclude=failed <reason>          a write was attempted and did not land — or was refused
#                                    before anything was read or written, which is the same
#                                    thing from the caller's side: the file is as it was
#
# <want> is four-valued, because there are two different unknowns here and sharing one word
# for them cost a stranded block. `yes` — we own this pattern and it must be excluded. `no` —
# nothing of ours may hide it. `undecided` — the chainer install failed, so nothing is known
# about THIS pattern and its block is left as found, while every other block is still swept.
# `unknown` — the derivation itself could not answer, so nothing at all is touched. Anything
# else is refused rather than falling through to a branch that sweeps.
#
# So the sweep of every OTHER jkb block runs on three of the four — `yes`, `no` and
# `undecided` — and not on `unknown`. It does not depend on the undecided fact: it is the
# condition, and a condition must dominate every arm rather than have one that opts out.
#
# WHAT JKB SWEEPS is only blocks bearing a marker in `exclude_known_markers` FOR <name> — its
# own, by byte identity. The other hook's blocks are as foreign here as the user's lines: each
# hook's install reconciles its own blocks and nothing else (see `exclude_marker`).
# `session::ensure_excluded` (crates/jkb-cli/src/session.rs) writes a DIFFERENT marked block
# into this same file for `/.jkb/`, and it survives untouched precisely because its marker is
# not in that list. Every other line — bare patterns, other writers' blocks,
# the user's comments — belongs to the user and is never removed.
#
# THE SCOPE RULE. Every line above describes only its own STEP or its own PATTERN. Exactly one
# line describes the FILE, and it is emitted once per run, below every arm:
#
#   exclude-file=changed | unchanged | unknown   whether `.git/info/exclude` differs from
#                                     before this run; `unknown` when it could not be measured
#
# That key exists because three separate must-fixes were one shape: a per-pattern or per-step
# arm asserting a run-level fact it could not see. The clincher is that the report word
# `undecided` has TWO producers with opposite file semantics — `want=unknown` returns early and
# touches nothing, `want=undecided` runs the sweep first — so no wording of that arm could ever
# have been right. Rewording removed one false sentence and left the vacuum that invited it.
#
# It is measured, not bookkept: the wrapper fingerprints the file either side of the decision,
# so a write that some future arm forgets to record is still reported truthfully. Same rule as
# `dispatch=` — a claim about a file is asked of the file.
#
# Always returns 0 — `failed` is a word, not an exit status (see the header's `set -e` rule).
reconcile_exclude() {
    local repo_root="$1" before after path brc=0 arc=0 prc=0
    path="$(_exclude_path "$1")" || prc=$?
    [ "$prc" -eq 0 ] || brc=1     # could not even locate the file: nothing is established
    before="$(_exclude_fingerprint "$path")" || brc=$?
    # Contractually rc 0, so this wrapper behaves identically with `set -e` on or off.
    _reconcile_exclude_decide "$@"
    after="$(_exclude_fingerprint "$path")" || arc=$?
    # Below every arm, not inside one: the decision body has a dozen `return 0`s and none of
    # them can skip this. The property is structural, exactly as `install_git_hooks`' own
    # funnel is, so a new arm cannot forget to report what it did to the file.
    #
    # Three-valued, because either measurement can fail and a comparison of two failures is
    # not evidence of anything. `unknown` is never spelled `unchanged`.
    if [ "$brc" -ne 0 ] || [ "$arc" -ne 0 ]; then
        printf 'exclude-file=unknown\n'
    elif [ "$before" = "$after" ]; then
        printf 'exclude-file=unchanged\n'
    else
        printf 'exclude-file=changed\n'
    fi
    return 0
}

# _override_verdict <rc> / _override_why <rc> — how `git_hooks_override`'s refusal codes are
# reported. Extracted from `install_git_hooks` so the mapping can be CALLED with a status that
# does not exist yet: inline, the `*)` arm was behaviourally identical to `4)` — there is no
# fifth code today — so no test could tell an honest catch-all from an absorbing one, and a
# mutation reverting it stayed green.
#
# `*)` names an unrecognised status rather than absorbing it into a definite `unanchored`,
# whose remedy is about working trees and would be false of whatever the new code means. That
# is this project's house rule in miniature: an unestablished answer is never spelled as a
# definite one. The number is carried so a new code is diagnosable rather than anonymous.
# _override_statuses — the refusal codes `_override_verdict` maps, derived from its own `case`.
#
# Derived so a test cannot enumerate a stale list: the hand-written one omitted the status added
# by the very commit that added it.
_override_statuses() {
    _override_verdict --list
}

_override_verdict() {
    if [ "$1" = --list ]; then
        # Every numeric arm of THIS function's own case, in order. Scoped to the function by
        # awk rather than grepped file-wide: a file-wide pattern also matched the `0)`/`1)`
        # arms of unrelated `case "$rc"` blocks and `_override_why`'s duplicate arms, and the
        # test consuming it passed anyway — a derived list that derives the wrong thing is no
        # better than the stale hand-written one it replaced.
        #
        # The arm pattern is deliberately loose about LAYOUT and strict about POSITION: any
        # indentation, and no requirement that `printf` share the line. Pinned to eight spaces
        # plus a same-line `printf`, a reindented or wrapped arm dropped silently out of the
        # list — and a status missing from the list is a status nothing checks has a render
        # arm, which is the whole point of deriving it. The `case` line below it is what makes
        # the position unambiguous: only the arms of this one `case` are at this depth.
        awk '/^_override_verdict\(\) \{/ { inside = 1; next }
             inside && /^\}/             { exit }
             inside && /^[[:space:]]*[0-9|]+\)/ {
                 arm = $0; sub(/^[[:space:]]*/, "", arm); sub(/\).*/, "", arm)
                 n = split(arm, alts, "|")
                 for (i = 1; i <= n; i++) print alts[i]
             }' "$_JKB_LIB_SELF"
        return 0
    fi

    case "$1" in
        2) printf 'unreadable core.hooksPath cannot be expanded on this machine' ;;
        3) printf 'unreadable core.hooksPath is set to the empty string' ;;
        4) printf 'unanchored core.hooksPath' ;;
        5) printf 'unaskable core.hooksPath could not be read from this git' ;;
        6) printf 'unprobeable core.hooksPath could not be tested for expansion on this machine' ;;
        *) printf 'unreadable core.hooksPath could not be resolved (unrecognised status %s)' "$1" ;;
    esac
}

_override_why() {
    case "$1" in
        2) printf 'core.hooksPath cannot be expanded' ;;
        3) printf 'core.hooksPath is empty' ;;
        4) printf 'core.hooksPath is relative and this repository has no working tree' ;;
        5) printf 'this git is too old to report where core.hooksPath is set' ;;
        6) printf 'no temporary file could be created to ask git about core.hooksPath' ;;
        *) printf 'core.hooksPath could not be resolved' ;;
    esac
}

# _exclude_path <repo_root> — where `.git/info/exclude` is, or empty outside a repository.
#
# One derivation shared by the wrapper and the decision body. Two copies would drift, and the
# wrapper fingerprinting a different file from the one the body writes is a lie that reads
# exactly like the truth.
_exclude_path() {
    local common rc=0
    common="$(_git -C "$1" rev-parse --git-common-dir 2>/dev/null)" || rc=$?
    if [ "$rc" -ne 0 ] || [ -z "$common" ]; then
        # 128 is git's own "not a git repository" — an ESTABLISHED answer, and the one the
        # caller turns into `exclude=none`. Anything else (127: no git on PATH; a signal; a
        # broken object store) means we could not ask, which is a different fact: spelled the
        # same, a transient failure made both fingerprints `no-repo`, they compared equal, and
        # the run reported `exclude-file=unchanged` over whatever it had just done.
        [ "$rc" -eq 128 ] && return 0
        return 1
    fi
    case "$common" in /*) ;; *) common="$1/$common" ;; esac
    printf '%s/info/exclude' "$common"
}

# _exclude_fingerprint <path> — a value that changes whenever the file's CONTENT does.
#
# Existence is part of it: `absent` is a distinct fingerprint, so creating or removing the file
# both register — that is an ESTABLISHED state, and it returns 0.
#
# It returns **1 when it could not measure**: the path exists but cannot be read, or `cksum`
# will not run. That is not the same as `absent`, and folding the two together is the defect
# this whole key exists to prevent, reintroduced inside its own measurement. Measured: with
# `cksum` unavailable both calls answered `absent`, they compared equal, and jkb reported
# `exclude-file=unchanged` over a real write — the false reassurance, one level down.
#
# `set -e`-safe: every failure is consumed by `||` or by an explicit `return`.
_exclude_fingerprint() {
    [ -n "$1" ] || { printf 'no-repo'; return 0; }
    [ -e "$1" ] || { printf 'absent'; return 0; }
    # GROUPED. `cksum <"$1" 2>/dev/null` redirects cksum's stderr, but a failure to OPEN the
    # file is reported by the shell before cksum runs, so an unreadable exclude file leaked two
    # raw `bash: …: Permission denied` lines per run into setup.sh's output. The group's
    # redirection covers the open as well.
    { cksum <"$1"; } 2>/dev/null || return 1
}

# The decision half — everything the wrapper above measures. Its report words are unchanged.
_reconcile_exclude_decide() {
    local repo_root="$1" name="$2" pattern="$3" want="$4" empty_report="${5:-}" why="${6:-the chainer install failed}"
    local common exclude tmp line nxt cur keep=""
    local -a lines=() out=() removed=() deduped=()
    local i n seen_keep=0 changed=0 probe_retracted=0 tidied=0

    # THE SAME derivation the wrapper fingerprints, called rather than copied. Two copies of
    # it would drift, and a wrapper measuring a different file from the one this body writes is
    # a lie that reads exactly like the truth — it would report `unchanged` over a real write,
    # which is the whole class `exclude-file=` was added to end.
    local prc=0
    exclude="$(_exclude_path "$repo_root")" || prc=$?
    if [ "$prc" -ne 0 ]; then
        printf 'exclude=failed (could not locate .git/info/exclude)\n'
        return 0
    fi
    if [ -z "$exclude" ]; then
        printf 'exclude=none (not a git repository)\n'
        return 0
    fi
    common="${exclude%/info/exclude}"

    # An unrecognised hook name refuses, for the same reason an unrecognised `want` does below: a
    # name with no marker matches no block, so the sweep would keep everything and the append
    # would write an unmarked rule jkb could never retract.
    if ! jkb_hook_name_ok "$name"; then
        printf 'exclude=failed (unrecognised hook name %s; nothing was changed)\n' "${name:-<none>}"
        return 0
    fi

    # An unrecognised `want` refuses. The fall-through was the `no` branch, which SWEEPS: a
    # caller typo, or a fifth word added at one site and forgotten here, silently retracted
    # every block jkb owns and then printed a line the renderer reads as "nothing was changed".
    # This very change added a fourth word at the caller and a matching arm here; had that arm
    # been missed, that is what it would have done, unattended, from the post-merge hook. Every
    # renderer in this file has a warning default arm; the one consumer that can destroy the
    # user's file had none.
    case "$want" in
        yes|no|undecided|unknown) ;;
        *) printf 'exclude=failed (unrecognised want %s; nothing was changed)\n' "$want"; return 0 ;;
    esac

    # `unknown` — the DERIVATION could not establish anything — touches nothing at all:
    # sweeping with `keep=""` would retract every block jkb owns on the strength of an answer
    # git refused to give. It is its own word rather than a second meaning for `undecided`,
    # which says only "nothing is decided about THIS pattern" and must still sweep the others;
    # sharing one word made a failed chainer install with a decidably-empty pattern skip the
    # sweep too, stranding a stale block permanently.
    if [ "$want" = unknown ]; then
        printf 'exclude=%s\n' "${empty_report:-undecided (nothing could be established)}"
        return 0
    fi
    # `yes` and `undecided` both preserve this pattern's block; only `yes` may add or dedupe.
    case "$want" in yes|undecided) keep="$pattern" ;; esac

    if [ -f "$exclude" ]; then
        while IFS= read -r line || [ -n "$line" ]; do lines+=("$line"); done <"$exclude"
    fi
    n=${#lines[@]}
    i=0
    while [ "$i" -lt "$n" ]; do
        cur="${lines[$i]}"
        if _is_exclude_marker "$cur" "$name"; then
            nxt=""
            if [ "$((i + 1))" -lt "$n" ] && _is_exclude_pattern_line "${lines[$((i + 1))]}" "$name"; then
                nxt="$(_exclude_line "${lines[$((i + 1))]}")"
            fi
            if [ -n "$nxt" ]; then
                if [ -n "$keep" ] && [ "$nxt" = "$keep" ]; then
                    if [ "$seen_keep" -eq 0 ] || [ "$want" != yes ]; then
                        seen_keep=1
                        out+=("$cur" "${lines[$((i + 1))]}")
                    else
                        deduped+=("$nxt")
                        changed=1
                    fi
                else
                    removed+=("$nxt")
                    [ "$nxt" = "$pattern" ] && probe_retracted=1
                    changed=1
                fi
                i=$((i + 2))
                continue
            fi
            # An orphaned marker: ours by byte identity, inert to git (it is a comment), and
            # the seed of the mis-pairing above if it is left to meet a future block.
            tidied=$((tidied + 1))
            changed=1
            i=$((i + 1))
            continue
        fi
        out+=("$cur")
        i=$((i + 1))
    done

    if [ "$changed" -eq 1 ]; then
        # Through a temp file: this holds the USER'S rules and a partial in-place rewrite
        # destroys them. `cp -p` first so the replacement inherits the destination's mode.
        if ! _exclude_write "$exclude" ${out[@]+"${out[@]}"}; then
            printf 'exclude=failed (cannot write %s)\n' "$exclude"
            return 0
        fi
        # Guarded: `"${arr[@]}"` on an EMPTY array under `set -u` is an unbound-variable error
        # on bash before 4.4, which is what macOS ships as /bin/bash.
        if [ "${#removed[@]}" -gt 0 ]; then
            for line in "${removed[@]}"; do printf 'exclude=retracted %s\n' "$line"; done
        fi
        if [ "${#deduped[@]}" -gt 0 ]; then
            for line in "${deduped[@]}"; do printf 'exclude=deduplicated %s\n' "$line"; done
        fi
        [ "$tidied" -eq 0 ] || printf 'exclude=tidied %s orphaned marker(s)\n' "$tidied"
    fi

    if [ -z "$pattern" ]; then
        printf 'exclude=%s\n' "${empty_report:-none (nothing of ours is inside the tree)}"
        return 0
    fi
    if [ "$want" = undecided ]; then
        # `undecided`, like the other way of reaching this: one condition, one word. It said
        # `none` — proven absence — for a situation whose whole point is that nothing was
        # established.
        # The caller supplies the reason: `undecided` has two producers now — a chainer
        # install that failed, and a `core.hooksPath` the caller refused to anchor — and
        # naming the first for both reported a step that never ran.
        printf 'exclude=undecided (%s; nothing was decided about %s)\n' "$why" "$pattern"
        return 0
    fi
    if [ "$want" = yes ]; then
        if [ "$seen_keep" -eq 1 ] || _exclude_mentions "$exclude" "$pattern"; then
            printf 'exclude=kept %s\n' "$pattern"
            return 0
        fi
        mkdir -p "$common/info" 2>/dev/null \
            || { printf 'exclude=failed (cannot create %s/info)\n' "$common"; return 0; }
        # Appended through the SAME atomic rewrite the sweep uses, not with `>>`. Two direct
        # appends — a separator newline, then marker+pattern — are two writes with no rollback,
        # so a disk that fills between them leaves the user's file with a stray newline and
        # half a marker line, under a report claiming the step did not land. One write path
        # means the claim is true of every failure, and the separator special case disappears:
        # the file is rebuilt from lines that each end in one.
        #
        # (That special case existed because an exclude file not ending in a newline — a
        # hand-edited one often does not — had its last rule fused with our marker. Rebuilding
        # cannot produce that. `session::ensure_excluded` still appends and still needs its own
        # `sep`; the rule is one rule, with an implementation in each language.)
        out+=("$(exclude_marker "$name")" "$pattern")
        if ! _exclude_write "$exclude" "${out[@]}"; then
            printf 'exclude=failed (cannot write %s)\n' "$exclude"
            return 0
        fi
        printf 'exclude=added %s\n' "$pattern"
        return 0
    fi

    # want=no. Our own block, if there was one, was already reported `retracted`.
    [ "$probe_retracted" -eq 1 ] && return 0
    if _exclude_mentions "$exclude" "$pattern"; then
        # The one case this cannot repair: something hides the file and jkb cannot prove it
        # put it there, so it says so rather than deleting a rule that may be the user's.
        printf 'exclude=unowned %s\n' "$pattern"
    else
        printf 'exclude=none (nothing is hiding it)\n'
    fi
}

# install_git_hooks <repo_root> <hooks_src> — install one repo hook, plus a chainer when
# `core.hooksPath` redirects git away from it. The hook's NAME is `basename <hooks_src>` and must
# be one of `jkb_hook_names`; anything else is refused with `error=` before a byte is written.
# Every fact below is about that one hook — setup.sh calls this once per hook. Prints one
# `key=value` line per fact:
#
#   repo-hook=<path>          the hook, installed where git actually runs hooks from
#   chainer=<outcome> <path>  installed | up-to-date | refreshed | foreign | failed
#   exclude=<state> <detail>  added | kept | retracted | deduplicated | tidied | unowned |
#                             exposed | undecided | none | failed  (repeatable: the sweep
#                             reports one line per block). Three are easy to confuse: `none` is
#                             PROVEN absence, `exposed` means ours IS in a working tree and jkb
#                             is declining to hide it, and `undecided` means jkb could not
#                             establish anything and therefore changed nothing.
#   exclude-file=<state>      changed | unchanged | unknown — whether `.git/info/exclude`
#                             differs from before this run. The ONLY line that describes the
#                             file; every other line describes one step or one pattern. Emitted
#                             once per run by `reconcile_exclude`, below every arm.
#   dispatch=<verdict> [detail] direct | chained | unknown | dead | unreadable | unanchored |
#                             unaskable | unprobeable — `chainer.test.sh` case14 checks this
#                             list against the RENDERER's own arms, because a header that lags
#                             says a verdict the code emits cannot happen. Against the renderer
#                             and not `_override_verdict`, which maps refusal codes and so knows
#                             only the four `un*` words: derived from that, the check let
#                             `unknown | dead` be deleted here with every suite still green.
#   error=<reason>            nothing was done; ALWAYS the only line, and the only rc 1
#
# Each key reports a STATE, not an action taken. That distinction is the whole design: while
# the keys were actions, every state that arises from *not* acting had no key, no render arm
# and no test — a stale exclude rule, a hook installed where git will never run it, an
# exclusion attempted and failed. Three review findings were that one shape.
#
# `dispatch=` is emitted on EVERY successful run and answers the only question this feature
# exists for: will git run the repo hook? It is derived from the world rather than from the
# chainer outcome word — `[ -x "$chainer" ]` — because `foreign` and `failed` each cover both
# a file that will dispatch and one that will not. `unknown` exists on purpose: a foreign
# chainer may dispatch perfectly well and we cannot know, so it is never spelled `dead`. Nor
# is `unreadable` (a `core.hooksPath` that names no one hooks directory) nor `unanchored` (a
# relative one in a repository with no working tree) — and neither of those claims that no hook
# runs anywhere, because a worktree of such a repository resolves the value normally and does
# run one.
#
# `error=` means nothing was done, so it is never printed after another key. The chainer half
# failing is not that: the repo hook WAS installed, and saying "skipping hook install" under a
# line that just reported installing it is two lies in three lines.
#
# `render_git_hooks_report` renders this; both halves live here so a shell test can drive the
# pair. Inline in setup.sh nothing could execute either — reverting the hooks directory to
# `--git-dir` left the whole gate green while every pull inside a worktree stopped running the
# repo hook, and check.sh and ci.yml both justify the shell-test stage on that reachability.
install_git_hooks() {
    local repo_root="$1" hooks_src="$2" name
    local hooks_dir chainer="" outcome override override_rc=0
    local want=no ours=unknown verdict="" pat_line pattern="" pattern_reason="" undecided_why=""

    # The `error=` arms stay AHEAD of the funnel below: `error=` means nothing was done,
    # it is contractually the only line, and there is no exclude question to answer before a
    # repo hook exists at all. Each names the hook, because setup.sh renders two reports in a
    # row and "not a git repo" twice says nothing about which install it was.
    name="${hooks_src##*/}"
    jkb_hook_name_ok "$name" || {
        printf 'error=%s is not a hook jkb installs (only: %s)\n' "$name" "$jkb_hook_names"; return 1; }
    hooks_dir="$(git_hooks_dir "$repo_root")" || { printf 'error=not a git repo (%s hook)\n' "$name"; return 1; }
    mkdir -p "$hooks_dir" || { printf 'error=cannot create %s (%s hook)\n' "$hooks_dir" "$name"; return 1; }
    # `install_exec`, never `cp`: the hook being replaced is very often the process that
    # invoked us, and `cp` rewrites its inode underneath the running shell.
    install_exec "$hooks_dir/$name" <"$hooks_src" || {
        printf 'error=could not install %s/%s\n' "$hooks_dir" "$name"; return 1; }
    printf 'repo-hook=%s\n' "$hooks_dir/$name"

    # --- plan: decide `want` and the dispatch verdict, and print the chainer line ----------
    # Every arm here SETS variables; none of them returns. The reconcile below is not inside
    # any of them, so a fifth arm added later cannot skip it — the property lives in the
    # structure rather than in each arm's memory. It had to: the `chainer install failed` arm
    # returned early, and a stale block therefore survived for ever whenever the failing
    # precondition was itself persistent.
    override="$(git_hooks_override "$repo_root")" || override_rc=$?
    if [ "$override_rc" -ge 2 ]; then
        # `undecided` — nothing is known about THIS pattern — because that is the one thing
        # this branch does know: no chainer was attempted, so jkb cannot say whether its own
        # is at the derived path. The derivation still has the last word through the funnel
        # below, and every cause that reaches this branch then lands where it should:
        #
        #   unexpandable value  derivation says `undecided …` → want=unknown → touch nothing
        #   empty value         derivation says `none …`, no pattern → want=no → sweep, which
        #                       is right: nothing of ours is anywhere
        #   relative, no tree   derivation still yields a pattern (it is correct inside every
        #                       worktree of a bare repo), and `undecided` keeps that block
        #                       while sweeping the others
        #   unaskable git (5)   `_hooks_path_read` refuses there too, so the derivation says
        #                       `undecided …` → want=unknown → touch nothing, which is the
        #                       only honest move when the value was never established
        #
        # Leaving `want` at its `no` default made the third sweep the block a run from a
        # worktree had just added — the same configuration answering two ways depending on
        # which directory setup.sh was pointed at, which is the flip-flop the whole derivation
        # exists to prevent.
        want=undecided
        # The reason comes from the CALLER, which knows which cause fired. `reconcile_exclude`
        # used to word `undecided` as "the chainer install failed" — its only producer when
        # that text was written — so this path, where no chainer is attempted at all, reported
        # a step that never ran, on the exact configuration the refusal exists for.
        verdict="$(_override_verdict "$override_rc")"
        undecided_why="$(_override_why "$override_rc")"
    elif [ -z "$override" ]; then
        verdict="direct"
    elif [ "$(_real_dir "$override")" = "$(_real_dir "$hooks_dir")" ]; then
        # `core.hooksPath` may legitimately point AT the directory git would have used anyway,
        # and then there is nothing to chain to: the hook just installed IS the one git runs.
        # Resolved directories, not literal strings — a trailing slash, a symlink and a `..`
        # are three spellings of one directory, and literal equality put back the warning that
        # jkb had not written its own hook.
        verdict="direct"
    else
        chainer="$override/$name"
        if mkdir -p "$override" 2>/dev/null; then
            outcome="$(install_chainer "$chainer")"
            [ -n "$outcome" ] || outcome=failed
        else
            outcome=failed
        fi
        printf 'chainer=%s %s\n' "$outcome" "$chainer"
        case "$outcome" in
            # `ours` is the ownership fact on its own, because `want` answers a different
            # question and gets collapsed on its way to the funnel. THREE-valued, like every
            # other answer here: a failed install leaves a file that may well be one jkb
            # wrote — three lines down this arm says exactly that — and spelling that unknown
            # as a definite `no` dropped the dirty-worktree warning and asserted "the file at
            # that path is not one jkb wrote" about a file jkb did write.
            installed|up-to-date|refreshed) want=yes; ours=yes ;;
            foreign) want=no; ours=no ;;
            # A failed install decides nothing about THIS pattern — the file there may be a
            # chainer jkb wrote before the refresh failed — but it decides nothing about the
            # other blocks either, and they need no decision.
            *) want=undecided ;;
        esac
        # Derived from the world, not from the outcome word: `foreign` and `failed` each cover
        # a file that will dispatch and one that will not. `-f` as well as `-x`, because a
        # directory is executable to `test` and unrunnable to git.
        # `ours`, not `want`: the same three outcomes, but `want` is collapsed to `no` by the
        # pattern-empty rule in the funnel, so reading it here is correct only because this
        # block happens to run first. Two live names for one fact, one carrying an unstated
        # ordering requirement — move this below the funnel and a healthy jkb chainer on an
        # `exposed` path reports `dispatch=unknown`, whose renderer warns that jkb's own
        # working chainer may never run.
        if [ "$ours" = yes ]; then
            verdict="chained $chainer"
        elif [ -f "$chainer" ] && [ -x "$chainer" ]; then
            verdict="unknown $chainer"
        else
            verdict="dead $chainer"
        fi
    fi

    # --- the funnel: unconditional, on every path above -----------------------------------
    pat_line="$(git_hooks_exclude_pattern "$repo_root" "$name")"
    case "$pat_line" in
        "pattern "*) pattern="${pat_line#pattern }" ;;
        # The derivation could not establish anything. `unknown`, not `undecided`: those are
        # two different unknowns and `reconcile_exclude` treats them differently — this one
        # touches nothing at all, rather than sweeping on the strength of an answer git
        # refused to give.
        "undecided "*) pattern=""; pattern_reason="$pat_line"; want=unknown ;;
        # The helper already worded the whole report line.
        "none "*|"exposed "*) pattern=""; pattern_reason="$pat_line" ;;
        # A word this caller does not know. `want=unknown` — touch nothing — because the
        # default here used to be `pattern=""`, which the funnel then collapsed to a perfectly
        # recognised `want=no`, so the callee's refusal never saw it and the sweep ran anyway:
        # jkb's own block retracted, and the renderer warning about the unknown state AFTER
        # the file had been changed. Adding a fifth word to the derivation is exactly the edit
        # made two rounds ago, so this is not hypothetical.
        *) pattern=""; pattern_reason="$pat_line"; want=unknown ;;
    esac
    # `exposed` says "the chainer JKB INSTALLED is visible in that tree". The derivation knows
    # only the path, so it cannot tell whether jkb wrote the file there — and for a `foreign`
    # chainer it warned, on every unattended pull, that jkb's file was dirtying a tree, about a
    # file the user wrote and jkb had refused to touch three lines earlier.
    #
    # Gated on `$ours`, NOT on `$want`: `want` is collapsed to `no` by the pattern-empty rule
    # below, and an exposed line is by definition pattern-empty — so reading `want` here made
    # the downgrade unconditional and the state unreachable. jkb's own chainer in a worktree
    # went back to being reported as nothing at all, which is what `exposed` was added to stop.
    # This runs BEFORE that rule, and asks the question it actually means.
    case "$pat_line" in
        "exposed "*)
            # TWO questions, and both must be yes. Ownership: suppressed on a PROVEN
            # `foreign`, which is the user's own file and none of jkb's business. And
            # EXISTENCE, asked of the world the way the dispatch verdict asks it — because
            # this is a claim about a file. A failed install can leave nothing at that path at
            # all, and then the report said "the chainer there is not hidden … that working
            # tree will read dirty" beside `dispatch=dead` ("nothing runnable is at …") about
            # an empty directory in a clean tree: two contradictory statements in one report.
            # The comment that used to sit here asserted the premise — "the file is untracked
            # in a real tree either way" — that is false in exactly that case.
            if [ "$ours" = no ]; then
                pattern_reason="none (the file at that path is not one jkb wrote)"
            elif [ ! -e "$chainer" ]; then
                pattern_reason="none (nothing was installed at that path, so nothing of ours is visible there)"
            fi
            ;;
    esac
    # Nothing to own means nothing to want, whatever the chainer did — unless the derivation
    # said it could not tell, in which case not knowing is the answer.
    if [ -z "$pattern" ] && [ "$want" != unknown ]; then want=no; fi
    reconcile_exclude "$repo_root" "$name" "$pattern" "$want" "$pattern_reason" "$undecided_why"

    printf 'dispatch=%s\n' "$verdict"
    return 0
}

# render_git_hooks_report — turn install_git_hooks' report on stdin into what a person reads.
#
# It lives here, not inline in setup.sh, for the reason the installer itself moved: nothing
# runs setup.sh, so an inline arm is reachable from no test. Leaving the rendering behind was
# drawing the seam one level too low — two of pass 3's findings were in these arms, and
# reverting either left the whole gate green.
#
# Every `case` has a default arm that WARNS. A key added to the producer with no arm here then
# surfaces at runtime instead of vanishing, which is how an `error=` line contradicting the
# line above it stayed invisible.
#
# THE HOOK IS NAMED BY THE PATHS, not by an argument. Every line that needs the name carries a
# path ending in it — `repo-hook=<dir>/<name>`, `chainer=<outcome> <hooksPath>/<name>`,
# `dispatch=unknown|dead <hooksPath>/<name>` — so the name is read from the line it describes and
# a caller cannot pass one that disagrees with it.
render_git_hooks_report() {
    local line rest state detail hook
    while IFS= read -r line; do
        # `${rest#* }` returns `$rest` unchanged when there is no space, which would make the
        # detail a copy of the state. Split explicitly.
        rest="${line#*=}"
        state="${rest%% *}"
        case "$rest" in *' '*) detail="${rest#* }" ;; *) detail="" ;; esac
        case "$line" in
            repo-hook=*) printf '  • repo hook:  %s\n' "$rest" ;;
            chainer=*)
                case "$state" in
                    installed)  printf '  • chainer:    %s (core.hooksPath is set, so this is required)\n' "$detail" ;;
                    up-to-date) printf '  • chainer:    %s (up to date)\n' "$detail" ;;
                    refreshed)  printf '  • chainer:    %s (refreshed)\n' "$detail" ;;
                    # Not byte-for-byte something jkb wrote, so it is not ours to replace — it
                    # may be your own file, or ours with your edits in it.
                    foreign)    warn "$detail was not written by jkb (or has been edited) — left untouched." ;;
                    failed)     warn "could not install the chainer at $detail" ;;
                    *)          warn "unrecognised chainer outcome: $line" ;;
                esac ;;
            exclude=*)
                case "$state" in
                    added)      printf '  • excluded:   %s (inside the working tree; added to .git/info/exclude)\n' "$detail" ;;
                    kept)       printf '  • excluded:   %s (already in .git/info/exclude)\n' "$detail" ;;
                    # One true sentence for all three causes — the chainer went foreign,
                    # core.hooksPath moved, core.hooksPath was unset. The old parenthetical
                    # named only the first and was false on the other two.
                    retracted)  printf '  • excluded:   %s dropped from .git/info/exclude (jkb no longer stands behind hiding it)\n' "$detail" ;;
                    # Not a retraction: extra copies of the block being KEPT. Reporting it as
                    # one printed `retracted P` and `kept P` about the same pattern.
                    deduplicated) printf '  • excluded:   duplicate jkb entries for %s removed\n' "$detail" ;;
                    tidied)     printf '  • excluded:   %s removed from .git/info/exclude\n' "$detail" ;;
                    unowned)    warn "$detail is excluded by a rule in .git/info/exclude that jkb cannot prove it wrote."
                                warn "  it is hiding that file from \`git status\` — remove the line yourself if you did not add it." ;;
                    none)       : ;;   # nothing to hide, and so nothing worth a line
                    # ONE line, and it is a claim about this pattern only. The second line
                    # used to say "nothing in .git/info/exclude was changed" — which is false
                    # whenever `want=undecided`, because that want still sweeps every OTHER
                    # jkb block and writes the file. It printed directly beneath
                    # `excluded: X dropped from .git/info/exclude`: two lines about one file
                    # stating opposite facts, unattended, from the post-merge hook.
                    #
                    # No wording could have been right. This report word has two producers
                    # with opposite file semantics (`want=unknown` touches nothing;
                    # `want=undecided` sweeps first), so the fact belongs to `exclude-file=`,
                    # which is measured.
                    #
                    # A remedy usually rides on a sibling key — `chainer=failed` for one
                    # producer, `dispatch=unreadable|unanchored` for another. NOT ALWAYS: a
                    # derivation that could not list the worktrees emits this beside a
                    # perfectly healthy `dispatch=chained`, which renders nothing, so this line
                    # is on its own. It is why the reason is carried in `$detail` rather than
                    # left to a neighbour: the sentence has to stand alone.
                    undecided)  warn "could not work out what to hide from git: $detail" ;;
                    exposed)    warn "the chainer there is not hidden from git: $detail"
                                warn "  that working tree will read dirty, and \`jkb task land\` refuses a dirty target." ;;
                    # Only what is true of EVERY `failed`. The second line used to name the
                    # untracked-chainer consequence, which holds for the append-side failure
                    # and is false for a failed sweep (the block is still there, and the
                    # chainer may be nowhere near a working tree) and vacuous for a refusal
                    # that never opened the file. A false diagnosis handed to an operator on
                    # an unattended pull is worse than a vaguer true one.
                    # Scoped to the STEP, because `failed` is a per-step word and this
                    # function reports several lines per run. `reconcile_exclude` can retract
                    # (committed by `mv`) and then fail the append, so a whole-file claim of
                    # "nothing was changed" printed directly beneath `retracted …` — two lines
                    # about one file stating opposite facts. It is also untrue of a partial
                    # append, which writes to the user's file with no rollback.
                    failed)     warn "could not update .git/info/exclude $detail"
                                warn "  that step did not land; anything reported above it did." ;;
                    *)          warn "unrecognised exclude state: $line" ;;
                esac ;;
            # The ONLY line that describes the file. Both values render nothing: every
            # mutation is already itemised by its own `retracted`/`added`/`tidied` line, and
            # silence is not a claim — the same reason `dispatch=direct|chained` print
            # nothing. It exists so that no OTHER arm has to guess, and so that a reassurance,
            # if one is ever wanted again, has exactly one legal home where it is true by
            # measurement. The default arm warns, so a third value added at the producer
            # surfaces instead of vanishing.
            exclude-file=*)
                case "$state" in
                    changed|unchanged) : ;;
                    # The one value worth a line. Silence here would say "nothing to report
                    # about the file", which is exactly what could not be established — and
                    # the itemised lines above may or may not have landed.
                    unknown) warn "could not tell whether .git/info/exclude changed — check it by hand if a line above says one was added or dropped." ;;
                    *) warn "unrecognised exclude-file state: $line" ;;
                esac ;;
            dispatch=*)
                case "$state" in
                    # Both good outcomes: git reads .git/hooks itself, or our chainer sends it
                    # there. The lines above have already said so.
                    direct|chained) : ;;
                    # The pre-push guard says so in its own words: a foreign file there means
                    # pushes are not being checked, which is a different harm from a missed chore.
                    unknown) hook="${detail##*/}"
                             if [ "$hook" = pre-push ]; then
                                 warn "the pre-push guard is NOT active: $detail is not jkb's chainer; it must exec \"\$(git rev-parse --git-common-dir)/hooks/pre-push\"."
                             fi
                             warn "  if $detail does not exec \"\$(git rev-parse --git-common-dir)/hooks/$hook\", the repo hook never runs." ;;
                    dead)    warn "core.hooksPath is set and nothing runnable is at $detail — git will NOT run the repo hook above."
                             if [ "${detail##*/}" = pre-push ]; then
                                 warn "  the pre-push guard is NOT active."
                             fi ;;
                    # True of both causes that reach here: a value git cannot expand (it
                    # fatals), and a value set to the empty string (git resolves it to
                    # `/post-merge` and finds nothing). It used to also cover a relative path
                    # in a repo with no working tree — which has no anchor at all and now has
                    # its own arm above, because git resolves it against the pulling process's
                    # cwd and this sentence was false of it.
                    # Its OWN arm and its own repair. Sharing `unreadable`'s sentence sent the
                    # operator to `git config --show-origin --get core.hooksPath`, which for
                    # this cause prints a perfectly normal `.githooks` and appears to refute
                    # the warning — the same failure `--show-origin` was introduced to fix one
                    # cause over.
                    unanchored)
                             warn "core.hooksPath is relative and this repository has no working tree, so git resolves it against whatever directory the pulling process is in — there is no one place to install a chainer."
                             warn "  run setup.sh from a working tree of this repository, or set an absolute core.hooksPath." ;;
                    unreadable)
                             warn "$detail, so git will not reliably run the repo hook above."
                             # `--show-origin`, because `--get` prints one empty line for an
                             # empty value and nothing for an unset one — visually identical,
                             # so the operator's own check appeared to refute the warning.
                             warn "  check it with: git config --show-origin --get core.hooksPath" ;;
                    # Its own arm, because the REMEDY differs — which is the whole reason code 5
                    # is not code 2. Sharing `unreadable`'s sentence sent the operator to
                    # `git config --show-origin --get core.hooksPath`, which on the very git
                    # that cannot be asked prints a perfectly normal `file:.git/config .githooks`
                    # and appears to refute the warning, with nothing pointing at the git binary.
                    # Measured under the all-refusing shim. A refusal must name a remedy that is
                    # true of the thing refused, and the thing refused here is the git.
                    unaskable)
                             warn "$detail, so jkb could not tell where git will look for hooks."
                             # ONE remedy, because the other one was false. It used to end "or
                             # set core.hooksPath yourself and re-run", which cannot change the
                             # answer: rc 5 is raised from the OPTION's 129, so `unsupported ==
                             # asked` holds whatever the repository stores. Measured — set it,
                             # re-ask, byte-identical warning. A half-true remedy is worse than
                             # a short one: the operator disproves the half they can test and
                             # stops trusting the half they cannot.
                             warn "  this git is too old to report where core.hooksPath is set (it needs --show-scope, or per-scope --includes); upgrade git — setting core.hooksPath will not change this answer." ;;
                    # Its own arm for its own remedy, again — and this one is about the MACHINE,
                    # not the git and not the value. jkb could not create the temporary file the
                    # expansion probe needs, so it never found out whether git would expand the
                    # value, and `--show-origin` would print a perfectly ordinary path here too.
                    # It sits BELOW `unaskable` because the six lines above belong to that arm:
                    # inserted between them and it, this arm wore code 5's rationale.
                    unprobeable)
                             warn "$detail, so jkb could not tell where git will look for hooks."
                             warn "  jkb could not create a temporary file (\$TMPDIR is ${TMPDIR:-/tmp}); free space or point TMPDIR at a writable directory and re-run." ;;
                    *)       warn "unrecognised dispatch verdict: $line" ;;
                esac ;;
            error=*) warn "$rest; skipping hook install" ;;
            '') : ;;
            *) warn "unrecognised report line: $line" ;;
        esac
    done
}

# install_repo_hooks <repo_root> — setup.sh's git-hooks step: install every hook in
# `jkb_hook_names` from `<repo_root>/scripts/hooks/<name>`, in that fixed order, each as its own
# `install_git_hooks` call rendered by `render_git_hooks_report`. A missing source warns for
# that hook and the next one is still installed.
#
# Here and not in setup.sh for the reason the installer and its renderer moved: nothing runs
# setup.sh, so a loop written there is reachable from no test, and "setup installs both hooks"
# would be a claim nothing checks.
#
# `< <(…)`, not a pipe and not `|| true`: a process substitution's exit status is never
# checked, so a failing installer cannot kill the caller, and nothing here is load-bearing for
# the report arriving. `install_git_hooks` is itself `set -e`-safe (see this file's header).
install_repo_hooks() {
    local repo_root="$1" name src
    for name in $jkb_hook_names; do
        src="$repo_root/scripts/hooks/$name"
        if [ -f "$src" ]; then
            render_git_hooks_report < <(install_git_hooks "$repo_root" "$src")
        else
            # A header followed by nothing reads exactly like a stage that ran. This is the one
            # stage a partial setup must reach, so it may not be the one that disappears quietly.
            warn "no hook source at $src — the $name hook was NOT installed."
        fi
    done
    return 0
}

# warn_stale_installed_hooks <repo_root> — warn, per hook, when the copy installed in the
# shared `<git-common-dir>/hooks` is not the one checked out now. For remote mode, where this
# side installs nothing and the host's own pull finds nothing to merge in the shared checkout,
# so both sides run the old hook until the host runs setup.sh. Compared with what the chainer
# dispatches to. For `pre-push` this is what catches an ARMED source beside an unarmed
# installed copy — the guard reviewed and merged, and not yet guarding anything.
warn_stale_installed_hooks() {
    local repo_root="$1" common name
    common="$(_git -C "$repo_root" rev-parse --git-common-dir 2>/dev/null)" || common=""
    case "$common" in ""|/*) ;; *) common="$repo_root/$common" ;; esac
    [ -n "$common" ] || return 0
    for name in $jkb_hook_names; do
        [ -f "$repo_root/scripts/hooks/$name" ] || continue
        if ! cmp -s "$repo_root/scripts/hooks/$name" "$common/hooks/$name"; then
            warn "the $name hook installed in $common/hooks is not scripts/hooks/$name as checked"
            warn "out now, and only setup.sh on the machine serving the knowledge base installs it: run"
            warn "./scripts/setup.sh there."
        fi
    done
    return 0
}

# --- what setup.sh finished with ----------------------------------------------------------
# render_setup_summary — turn setup.sh's closing `key=state [detail]` report on stdin into the
# lines a person reads.
#
# Here, not inline in setup.sh, for the third time and the same reason: NOTHING executes
# setup.sh, so an arm written there is reachable from no test. That is not a hypothetical cost
# — the summary has now produced a finding in three consecutive review rounds (the watcher line
# claiming "running" after activation failed, the roots line asserting roots the scaffold had
# just failed to create, the extension line telling you to reload for a build that was never
# made), and each was invisible to a green gate. `install_git_hooks` and
# `render_git_hooks_report` moved here for exactly this; the summary is the last block that
# had not.
#
# The protocol, closed:
#
#   jkb=<path>                 where the binary is
#   database=<path>            the db this run used
#   scaffold=<state> [detail]  created | untouched | skipped | failed
#   extension=<state>          installed | skipped | failed
#   watcher=<state>            running | skipped | failed
#   serve=<state>              up | refusing | undecided | failed | unchecked | skipped
#   topic=<state> <name>       ready | conflict | unnamed | failed
#   notifier=<state> [pid]     subscribed | not-subscribed | not-running | not-loaded | no-topic |
#                              undecided | skipped | not-macos
#
# Every `case` has a default arm that warns, so a state added to the producer with no arm here
# surfaces at runtime instead of vanishing.
render_setup_summary() {
    local line rest state detail
    while IFS= read -r line; do
        rest="${line#*=}"
        state="${rest%% *}"
        case "$rest" in *' '*) detail="${rest#* }" ;; *) detail="" ;; esac
        case "$line" in
            jkb=*)      printf '  • jkb:        %s\n' "$rest" ;;
            database=*) printf '  • database:   %s\n' "$rest" ;;
            scaffold=*)
                case "$state" in
                    created)   printf '  • roots:      repos/ tasks/ media/ references/ memory/ (+ _sys/)\n' ;;
                    # NOT an assertion that the roots exist. The database was already there, so
                    # this run created nothing and checked nothing — and the previous wording
                    # asserted five roots for a KB some other command may have made with one.
                    untouched) printf '  • roots:      not verified (an existing KB was left untouched)\n'
                               printf '                run: jkb --db '"'"'%s'"'"' ns mk repos tasks media references memory\n' "$detail" ;;
                    skipped)   printf '  • roots:      skipped (--no-scaffold)\n' ;;
                    # The remedy is the command that repairs it, not "re-run setup.sh": the
                    # failure leaves the db file behind, so a re-run takes the `existing KB —
                    # left untouched` arm and never retries.
                    failed)    printf '  • roots:      NOT created — run: jkb --db '"'"'%s'"'"' ns mk repos tasks media references memory\n' "$detail" ;;
                    *)         warn "unrecognised scaffold state: $line" ;;
                esac ;;
            extension=*)
                case "$state" in
                    installed) printf '  • extension:  reload VS Code ('"'"'Developer: Reload Window'"'"') to activate\n' ;;
                    skipped)   printf '  • extension:  skipped (--no-extension)\n' ;;
                    failed)    printf '  • extension:  NOT installed; see the warnings above\n' ;;
                    *)         warn "unrecognised extension state: $line" ;;
                esac ;;
            watcher=*)
                case "$state" in
                    running) printf '  • watcher:    running; file edits under mounts auto-sync\n' ;;
                    skipped) printf '  • watcher:    skipped (--no-service)\n' ;;
                    failed)  printf '  • watcher:    NOT running; see the warnings above to activate it\n' ;;
                    *)       warn "unrecognised watcher state: $line" ;;
                esac ;;
            serve=*)
                case "$state" in
                    up)        printf '  • jkb serve:  up; the dev container reaches the knowledge base through it\n' ;;
                    skipped)   printf '  • jkb serve:  skipped (--no-service)\n' ;;
                    # Not "failed": nothing was activated, so there was nothing to check.
                    unchecked) printf '  • jkb serve:  not checked (no unit was activated; see the warnings above)\n' ;;
                    refusing)  printf '  • jkb serve:  listening but REFUSING every request (a newer jkb migrated the database; see the warnings above)\n' ;;
                    undecided) printf '  • jkb serve:  listening; could not confirm it serves (see the warnings above)\n' ;;
                    failed)    printf '  • jkb serve:  NOT up; its log is serve.log beside the database (macOS) or journalctl --user -u com.jkb.serve (Linux)\n' ;;
                    *)         warn "unrecognised serve state: $line" ;;
                esac ;;
            kit=*)
                case "$state" in
                    installed) printf '  • container:  start the dev container from the kit: %s/.container/run.sh\n' "$detail" ;;
                    unchanged) printf '  • container:  the kit already matched this checkout; start it from %s/.container/run.sh\n' "$detail" ;;
                    skipped)   printf '  • container:  kit skipped (--no-kit)\n' ;;
                    worktree)  printf '  • container:  kit left alone: this is a linked worktree, and the kit follows the main checkout\n' ;;
                    undecided) printf '  • container:  kit left alone: git would not say whether this is a linked worktree (see the warnings above)\n' ;;
                    failed)    printf '  • container:  kit NOT installed; see the warnings above\n' ;;
                    *)         warn "unrecognised kit state: $line" ;;
                esac ;;
            app=*)
                case "$state" in
                    installed)  printf '  • app:        Code Factory installed at %s; it updates itself (jkb ▸ Update from main…)\n' "$detail" ;;
                    unchanged)  printf '  • app:        Code Factory at %s is already main'"'"'s tip\n' "$detail" ;;
                    no-builder) printf '  • app:        NOT installed: origin/main has no scripts/build-app.sh yet\n' ;;
                    running)    printf '  • app:        NOT updated: quit Code Factory (running from %s) and re-run setup.sh to update it, or use its jkb ▸ Update from main…\n' "$detail" ;;
                    busy)       printf '  • app:        NOT updated: another build or install of Code Factory holds its lock (see the warnings above)\n' ;;
                    skipped)    printf '  • app:        skipped (--no-app)\n' ;;
                    failed)     printf '  • app:        NOT installed; see the warnings above (an installed copy is unchanged)\n' ;;
                    *)          warn "unrecognised app state: $line" ;;
                esac ;;
            topic=*)
                case "$state" in
                    ready)    printf '  • topic:      %s ready\n' "$detail" ;;
                    conflict) printf '  • topic:      %s exists with different limits; used as it is\n' "$detail" ;;
                    unnamed)  printf '  • topic:      NOT created — this jkb cannot name it; notifications will not be sent\n' ;;
                    failed)   printf '  • topic:      NOT created; notifications will not be sent (see the warnings above)\n' ;;
                    *)        warn "unrecognised topic state: $line" ;;
                esac ;;
            notifier=*)
                case "$state" in
                    subscribed)     printf '  • notifier:   running (pid %s); its macos-notifier group is on the topic\n' "$detail" ;;
                    not-subscribed) printf '  • notifier:   running, but its macos-notifier group is NOT on the topic; nothing is shown (see notifier.log)\n' ;;
                    not-running)    printf '  • notifier:   loaded but NOT running; nothing is shown (see notifier.log)\n' ;;
                    not-loaded)     printf '  • notifier:   NOT loaded; nothing is shown (see the warnings above)\n' ;;
                    no-topic)       printf '  • notifier:   running (pid %s); not checked further — this jkb cannot name the topic\n' "$detail" ;;
                    undecided)      printf '  • notifier:   running; could not read whether it subscribed (see the warnings above)\n' ;;
                    skipped)        printf '  • notifier:   skipped (--no-service)\n' ;;
                    not-macos)      printf '  • notifier:   none on this platform; a Mac running com.jkb.notifier shows them\n' ;;
                    *)              warn "unrecognised notifier state: $line" ;;
                esac ;;
            '') : ;;
            *) warn "unrecognised summary line: $line" ;;
        esac
    done
}

# --- notifications: the queue topic and its consumer -----------------------------------------
# Both halves of setup.sh's notification section, here rather than inline for the reason every
# section of setup.sh has moved here: nothing executes setup.sh, so an arm written there is reachable
# from no test (scripts/tests/services.test.sh drives these against stubs).

# provision_notify_topic <db> — create the topic the notification machine sends on. Sets
# `notify_topic` (its name, asked of jkb so it is spelled once, in jkb_core::notify::TOPIC) and
# `notify_topic_state`:
#   ready     created now, or already there with these limits
#   conflict  already there with different limits — it is USED as it is, so notifications still flow
#   unnamed   this jkb cannot name it (older than the checkout)
#   failed    anything else; nothing is sent while the topic is missing
provision_notify_topic() {
    local db="$1" out
    notify_topic=""
    notify_topic_state=failed
    if ! notify_topic="$(jkb notify topic 2>/dev/null)" || [ -z "$notify_topic" ]; then
        notify_topic_state=unnamed
        warn "this jkb does not name the notification topic (jkb notify topic) — notifications will not be sent"
        return 0
    fi
    # --json, so a refusal arrives as a code rather than as prose to match.
    if out="$(jkb --db "$db" --json mq topic create "$notify_topic" 2>/dev/null)"; then
        notify_topic_state=ready
        return 0
    fi
    case "$out" in
        *'"code":"topic_conflict"'*)
            notify_topic_state=conflict
            warn "$notify_topic already exists with different limits; it is used as it is" ;;
        *)
            warn "could not create the $notify_topic topic — notifications will not be sent: $out" ;;
    esac
}

# build_notifier <build-notifier.sh> <db> <do_service> — build the notifier and install its agent.
# --jkb and --db, because the agent (com.jkb.notifier) subscribes with this jkb, to this database —
# the one every other service was installed against. With do_service=0 (`setup.sh --no-service`)
# the agent is left off like every other background service: it keeps a subscription open against
# the database for as long as it runs, and the post-merge hook would recreate it on every pull.
build_notifier() {
    local builder="$1" db="$2" do_service="$3"
    local -a flags=(--jkb "$(command -v jkb)" --db "$db")
    [ "$do_service" = 1 ] || flags+=(--no-agent)
    "$builder" "${flags[@]}"
}

# report_notifier <db> <topic-state> <topic> <label> <do_service> — on macOS, what can be established
# about the notifier that displays notifications, stated no stronger than it was checked. Sets
# `notifier_state` and `notifier_pid`:
#   subscribed      its launchd agent has a running process (a PID), and the topic has the notifier's group
#   not-subscribed  running, but the topic has no `macos-notifier` group — nothing will be shown
#   not-running     loaded, with no process (crash-looping, or exited)
#   not-loaded      no agent — nothing will be shown, however authorized the bundle is
#   no-topic        running, but this jkb cannot name the topic, so there is nothing to ask
#   undecided       running, but the group list could not be read, or the topic not confirmed
#   skipped         --no-service
# `subscribed` is NOT "notifications are shown": a group outlives its consumer by the idle period
# (7 days), and a running notifier may have a failing subscription (its notifier.log says). What it
# rules out is the two states setup used to report as healthy — a bundle with no agent, and an agent
# loaded but not running (both stage-5 reviews). The notifier's OWN group by name (`macos-notifier`,
# main.swift's default, which the agent setup installs does not override): any group used to do, and
# Code Factory's `code-factory` group, left on the topic by an app that quit, then made a notifier
# whose subscription never joined read as subscribed (D53.9 review).
report_notifier() {
    local db="$1" topic_state="$2" topic="$3" label="$4" do_service="$5"
    local listing waited=0 wait_for="${JKB_NOTIFIER_READY_WAIT:-10}" groups rc group=macos-notifier
    notifier_pid=""
    if [ "$do_service" != 1 ]; then notifier_state=skipped; return 0; fi
    # The agent's own state first: it does not depend on the topic, and a topic create that failed
    # this run (a lock timeout) must not hide a notifier that is not running (stage-5 review).
    if ! listing="$(launchctl list "$label" 2>/dev/null)"; then
        notifier_state=not-loaded
        warn "the $label agent is not loaded — permission notifications will not be shown"
        return 0
    fi
    notifier_pid="$(sed -n 's/^[[:space:]]*"PID" = \([0-9][0-9]*\);$/\1/p' <<<"$listing" | head -1)"
    if [ -z "$notifier_pid" ]; then
        notifier_state=not-running
        warn "$label is loaded but not running — see notifier.log beside the database"
        return 0
    fi
    case "$topic_state" in
        ready|conflict) ;;
        # Nothing to ask the group list about: this jkb cannot name the topic.
        unnamed) notifier_state=no-topic; return 0 ;;
        # The topic may well exist — only its create failed this run — so this is an unknown, not "no".
        *) notifier_state=undecided
           warn "the notification topic could not be confirmed this run, so whether the notifier subscribed is unknown"
           return 0 ;;
    esac
    while :; do
        groups="$(jkb --db "$db" --json mq group ls "$topic" 2>/dev/null)" && rc=0 || rc=$?
        if [ "$rc" -ne 0 ]; then
            notifier_state=undecided
            warn "could not list the consumer groups of $topic, so whether the notifier subscribed is unknown: $groups"
            return 0
        fi
        # `--json` pretty-prints, so the name follows `"name": `; tolerate any spacing.
        if grep -Eq '"name"[[:space:]]*:[[:space:]]*"'"$group"'"' <<<"$groups"; then
            notifier_state=subscribed; return 0
        fi
        [ "$waited" -ge "$wait_for" ] && break
        sleep 1; waited=$((waited + 1))
    done
    notifier_state=not-subscribed
    warn "$label is running but its group $group has not joined $topic within ${wait_for}s — see notifier.log beside the database"
}

# --- a database on a shared filesystem ------------------------------------------------------
# The shell half of `crates/jkb-core/src/shared_fs.rs`, and the same rule. `sqlite3` opens a
# database read-write and checkpoints on close, so a script that "only reads" jkb.db from inside the
# dev container truncates a WAL the host is still writing — measured, a process on each side of the
# bind corrupted a database within 38 commits (.container/sqlite-share-probe.py). EVERY `sqlite3`
# under scripts/ goes through `jkb_sqlite`, which refuses first; case11 of dev-scripts.test.sh fails
# on a bare one, because the next script added would otherwise forget.

# Activate every unit `jkb service install` wrote. Sets `watcher_state` (`running`/`failed`) for the
# watcher units, and `serve_state` for the daemon's: `up`; `refusing` (listening, and answering that a
# newer jkb migrated the database — which the watcher, the same binary, cannot open either, so it is
# marked failed too); `undecided` (listening, but its answer was neither — the reason is warned);
# `failed` (its unit did not start, or it wrote no token); `unchecked` (nothing was activated to
# check). Two words, each judged by its own units, because a daemon that could not bind is not a
# file-sync watcher that is not running.
#
# EVERY unit, as the binary lists them (`jkb service units`: label, installed path, role) — not a copy
# of the list here, which is how a third unit came to be written on both platforms and restarted on
# one; and not a path derived here either, for the same reason. The reaper is what finishes a landing
# whose session could not archive its own worktree, so a unit written and never loaded means those
# worktrees accumulate for ever — visible only as `jkb doctor` output nobody reads.
#
# `enable` then `restart` on systemd, not `enable --now`: that leaves an already-running unit on the
# OLD binary, and a daemon older than the database it serves refuses every request (schema_newer).
# launchd's unload/load restarts each one already.
#
# Then it waits for `jkb serve` to prove it came up: the daemon writes its token (at `jkb service
# token-path`) only once its port is bound, so a token newer than a marker taken before activation is
# that proof. A unit that loads and then exits (the port taken) would otherwise read "loaded" and fail
# every container request. JKB_SERVE_READY_WAIT (seconds, default 10) bounds the wait.
activate_services() {
    local db="$1" units label path role serve_token serve_url started_marker waited=0 tab serve_started=0
    local wait_for="${JKB_SERVE_READY_WAIT:-10}"
    tab="$(printf '\t')"
    watcher_state=running
    serve_state=unchecked
    if ! units="$(jkb --db "$db" service units)" || [ -z "$units" ] \
        || ! serve_token="$(jkb --db "$db" service token-path)" || [ -z "$serve_token" ] \
        || ! serve_url="$(jkb --db "$db" service serve-url)" || [ -z "$serve_url" ]; then
        warn "could not list the service units (jkb service units / token-path / serve-url)"
        watcher_state=failed
        return 0
    fi
    started_marker="$(mktemp "${TMPDIR:-/tmp}/jkb-setup.XXXXXX")" || { watcher_state=failed; return 0; }
    # A token written within this second must still read as newer on a filesystem with 1 s mtimes.
    sleep 1
    case "$(uname -s)" in
        Darwin)
            while IFS="$tab" read -r label path role; do
                [ -n "$label" ] || continue
                launchctl unload "$path" 2>/dev/null || true   # idempotent reload
                if launchctl load "$path"; then
                    echo "$label loaded (launchd)"
                    [ "$role" = serve ] && serve_started=1
                else
                    warn "could not load $label; activate manually: launchctl unload $path; launchctl load $path"
                    if [ "$role" = serve ]; then serve_state=failed; else watcher_state=failed; fi
                fi
            done <<<"$units" ;;
        Linux)
            if command -v systemctl >/dev/null 2>&1; then
                systemctl --user daemon-reload || true
                while IFS="$tab" read -r label path role; do
                    [ -n "$label" ] || continue
                    if systemctl --user enable "$label" && systemctl --user restart "$label"; then
                        echo "$label enabled (systemd)"
                        [ "$role" = serve ] && serve_started=1
                    else
                        warn "could not start $label; activate manually: systemctl --user enable $label && systemctl --user restart $label"
                        if [ "$role" = serve ]; then serve_state=failed; else watcher_state=failed; fi
                    fi
                done <<<"$units"
            else
                warn "systemctl not found; activate the printed units manually."
                watcher_state=failed
            fi ;;
        # Reachable only after `jkb service install` succeeded, and that refuses any platform but
        # macOS and Linux — so "unsupported OS" was the wrong diagnosis for the one state that gets
        # here: `uname` said something the two arms above did not recognise.
        *) warn "unrecognised platform '$(uname -s)'; the units were written — activate them manually."
           watcher_state=failed ;;
    esac
    if [ "$serve_started" = 1 ]; then
        until [ "$serve_token" -nt "$started_marker" ] || [ "$waited" -ge "$wait_for" ]; do
            sleep 1; waited=$((waited + 1))
        done
        if ! [ "$serve_token" -nt "$started_marker" ]; then
            warn "jkb serve did not come up within ${wait_for}s (no new token at $serve_token)"
            serve_state=failed
        # A fresh token proves the daemon is LISTENING, not that it can serve: one that cannot open
        # the database still binds and writes its token, and refuses every request. So ask IT — through
        # remote mode, as the container does — and judge by the code it answers. An open by this shell
        # would measure a different process (another user's permissions, a lock of its own), and a
        # failure that is neither a success nor `schema_newer` decides nothing.
        else
            local answer probe_home
            probe_home="$(mktemp -d "${TMPDIR:-/tmp}/jkb-setup-home.XXXXXX")" || probe_home=""
            # A private HOME: remote mode's 5 s "unreachable" marker must not answer for the daemon.
            if answer="$(env -u JKB_DB HOME="${probe_home:-$HOME}" JKB_REMOTE="$serve_url" \
                    JKB_REMOTE_TOKEN_FILE="$serve_token" jkb --json mq topic ls 2>&1)"; then
                echo "jkb serve is up (token rotated, and it answered)"
                serve_state=up
            else
                case "$answer" in
                    *'"code":"schema_newer"'*)
                        warn "jkb serve is listening but refuses every request: a newer jkb migrated $db. The watcher runs this same jkb and cannot open it either."
                        serve_state=refusing
                        watcher_state=failed ;;
                    *)
                        warn "jkb serve is listening, but asking it failed: $answer"
                        serve_state=undecided ;;
                esac
            fi
            [ -z "$probe_home" ] || rm -rf "$probe_home"
        fi
    fi
    rm -f "$started_marker"
}

# shared_fs_kind <hex-magic> — the filesystem name when `stat -f -c %t` names one a database must not
# live on, empty otherwise. The same set as SHARED in shared_fs.rs: FUSE (measured on the container's
# binds), 9p, NFS, SMB2, CIFS.
shared_fs_kind() {
    case "$1" in
        65735546) printf 'FUSE (virtiofs, gRPC-FUSE, sshfs)\n' ;;
        1021997) printf '9p\n' ;;
        6969) printf 'NFS\n' ;;
        fe534d42) printf 'SMB2\n' ;;
        ff534d42) printf 'CIFS\n' ;;
        *) : ;;
    esac
    return 0
}

# refuse_shared_db <db-path> — 0 when the database may be opened here, non-zero (with the reason on
# stderr) when it, one of its files, or the directory that will hold them is on a shared filesystem,
# or that cannot be established. The same judgement as shared_fs.rs:
#   - a `file:` URI is refused outright: the database shell accepts one, and judging it as a relative
#     path would ask about the working directory instead of the database;
#   - symlinks are followed, DANGLING ones included (`readlink -m`), because SQLite creates the
#     database at the far end of a dangling link;
#   - the nearest existing ancestor of the resolved path is asked, and so are the file and its
#     -wal/-shm/-journal when they exist — a single file bind-mounted from the host into a local
#     directory is invisible to statfs of that directory.
# The filesystem half is Linux only — the host side of the boundary is a local disk.
refuse_shared_db() {
    local db="$1" target dir at magic kind asks=()
    # Before the platform check: shared_fs.rs refuses a URI on every platform, and two copies of one
    # rule that disagree on macOS are the defect this pair exists to avoid.
    case "$db" in
        file:*)
            printf 'refusing to open %s: a URI is not a path this guard can judge\n' "$db" >&2
            return 2 ;;
        *) : ;;
    esac
    if [ "$(uname -s)" != Linux ]; then return 0; fi
    if ! target="$(readlink -m -- "$db" 2>/dev/null)" || [ -z "$target" ]; then
        printf 'refusing to open %s: cannot resolve where it points\n' "$db" >&2
        return 2
    fi
    dir="$(dirname "$target")"
    while [ ! -d "$dir" ] && [ "$dir" != / ]; do
        dir="$(dirname "$dir")"
    done
    asks+=("$dir")
    for at in "$target" "$target-wal" "$target-shm" "$target-journal"; do
        if [ -e "$at" ]; then asks+=("$at"); fi
    done
    for at in "${asks[@]}"; do
        if ! magic="$(stat -f -c %t -- "$at" 2>/dev/null)"; then
            # A file listed a moment ago and gone now was deleted by SQLite as another process closed
            # its last connection; its directory, asked first, still judges. Only a file that is still
            # there, or the directory itself, failing to answer refuses — as shared_fs.rs does.
            if [ "$at" != "$dir" ] && [ ! -e "$at" ]; then continue; fi
            printf 'refusing to open %s: cannot tell what filesystem %s is on\n' "$db" "$at" >&2
            return 2
        fi
        kind="$(shared_fs_kind "$magic")"
        if [ -n "$kind" ]; then
            printf 'refusing to open %s: %s is on a %s filesystem shared with another kernel, ' \
                "$db" "$at" "$kind" >&2
            printf 'where SQLite locks and WAL do not work (see .container/sqlite-share-probe.py)\n' >&2
            return 3
        fi
    done
    return 0
}

# jkb_sqlite <db> <sql> [sqlite3 options…] — `sqlite3 [options] <db> <sql>`, after refuse_shared_db.
# Returns 3 when the database is refused, 127 (with the reason on stderr) when the database shell is
# not installed, and otherwise the shell's own status. A caller must treat any non-zero as "could
# not read", never as an empty answer: swarm-status once reported a missing shell as "file not yet
# synced" with every task unbound — a missing tool presented as a fact about the data.
jkb_sqlite() {
    local db="$1" sql="$2"
    shift 2
    if ! refuse_shared_db "$db"; then return 3; fi
    if ! command -v sqlite3 >/dev/null 2>&1; then
        printf 'cannot read %s: the SQLite shell (sqlite3) is not installed\n' "$db" >&2
        return 127
    fi
    sqlite3 "$@" "$db" "$sql"
}

# --- the repo's shell -----------------------------------------------------------------------
# shell_sources — every shell file in the repo, one per line.
#
# ONE list, because it is consumed by `scripts/check.sh` and by `.github/workflows/ci.yml` and
# a hand-written copy in each drifted the moment one gained a `*.md` skip the other lacked:
# green locally, red in CI, on the same tree. CI sources this file and calls the function.
#
# A shebang test, not a denylist of extensions: `scripts/hooks/post-merge` has no `.sh`, and
# `*.md|*.json` only names the two non-shell things that happen to be there today — the next
# `.txt` dropped into `.claude/hooks/` would be handed to `bash -n` and reported as a syntax
# error it does not have.
shell_sources() {
    local root="$1" f head
    # Every glob is `*`. Two of them were still `*.sh`, so an extensionless shell script in
    # `scripts/` or `.container/` — the exact shape that motivated selecting by shebang —
    # fell outside the gate. The `*.sh` short-circuit stays for the two files that ARE shell
    # and have no shebang, being sourced rather than run (`lib.sh`, `harness.sh`).
    for f in "$root"/scripts/* "$root"/scripts/tests/* "$root"/scripts/hooks/* \
             "$root"/.claude/hooks/* "$root"/.container/*; do
        [ -f "$f" ] || continue
        case "$f" in
            *.sh) printf '%s\n' "$f"; continue ;;
        esac
        # `read` returns non-zero at EOF on a file whose last line has no newline — and it
        # has ALREADY assigned. `|| head=""` therefore wiped the shebang of any one-line file
        # saved without a trailing newline, dropping it out of the gate silently, which is
        # precisely the class of file this gate exists for.
        head=""
        IFS= read -r head <"$f" || :
        case "$head" in
            # `zsh` is excluded on purpose: `bash -n` cannot parse it, so accepting it would
            # turn a valid script into a red gate — and a false red blocks a landing and
            # points at innocent code, which is worse here than a missed file.
            '#!'*zsh|'#!'*zsh\ *) : ;;
            '#!'*sh|'#!'*sh\ *) printf '%s\n' "$f" ;;
        esac
    done
}

# check_shell_syntax <repo root> — parse every shell file; fail if any does not, or if none
# was found.
#
# "None was found" is a failure, not a fact about the machine: the list is a fixed repo layout,
# so an empty match means the gate is broken. Unmatched globs were swallowed by the `[ -f ]`
# guard, so a zero-coverage run printed its header and then "All checks passed" — the vacuity
# the shell-tests stage grew a counter for, in the same file, one stage below.
check_shell_syntax() {
    local root="$1" f n=0
    while IFS= read -r f; do
        [ -n "$f" ] || continue
        bash -n "$f" || { echo "   $f does not parse" >&2; return 1; }
        n=$((n + 1))
    done <<EOF
$(shell_sources "$root")
EOF
    if [ "$n" -eq 0 ]; then
        echo "   (no shell files found — this gate is broken, not idle)" >&2
        return 1
    fi
    echo "   $n shell file(s) parse"
}

# run_shell_tests <file>… — run each scripts/tests/*.test.sh file at once, then show every file's
# output whole, in the order given, and fail naming each file that failed. check.sh and ci.yml both
# call this, so the two cannot drift into different runners.
#
# In parallel because the files are independent — each makes its own `mktemp -d` work directory and
# points HOME into it (harness.sh's new_workdir/isolate_git), and none listens on a port — and the
# serial loop was most of the gate's non-cargo time: measured 2026-12-03 in the arm64 dev container,
# 88 s one after another, 23 s fourteen at a time, every file passing both ways.
#
# Each file writes to its own log, printed only once all have exited, so two files' lines never
# interleave. Every file runs even when an earlier one fails (the serial loop under `set -e` stopped
# at the first, hiding the rest). A file is given no stdin.
#
# Started by `xargs -P`, NOT by `bash "$t" &`. A shell without job control starts an `&` command
# with SIGINT and SIGQUIT ignored, the child inherits that, and a signal ignored on entry cannot be
# trapped or reset — so app-install.test.sh's Ctrl-C case, which interrupts a build it started and
# expects it to stop, saw the build run to completion and failed (measured: every parallel run with
# `&`, never serially or under xargs). xargs runs in the foreground, so its children keep the
# default dispositions, and Ctrl-C still reaches every file, all being in the gate's process group.
#
# A file's exit status is written by the wrapper beside its log; a missing status (the wrapper never
# ran) counts as a failure. Called with no files, it fails: a runner that ran nothing must not read
# as one that passed.
run_shell_tests() {
    local logs t i rc failed=""
    if [ "$#" -eq 0 ]; then
        echo "   (no shell tests given — this gate is broken, not idle)" >&2
        return 1
    fi
    logs="$(mktemp -d)" || { echo "   run_shell_tests: mktemp -d failed" >&2; return 1; }
    i=0
    for t in "$@"; do
        printf '%s\0%s\0' "$i" "$t"
        i=$((i + 1))
    done | xargs -0 -n 2 -P "$#" bash -c \
        'bash "$2" </dev/null >"$0/$1.out" 2>&1; echo "$?" >"$0/$1.rc"' "$logs" || true
    i=0
    for t in "$@"; do
        rc="$(cat "$logs/$i.rc" 2>/dev/null)" || rc="never ran"
        echo "--- $t"
        cat "$logs/$i.out" 2>/dev/null || true
        [ "$rc" = 0 ] || failed="$failed $t (exit $rc)"
        i=$((i + 1))
    done
    rm -rf "$logs"
    if [ -n "$failed" ]; then
        echo "   shell test file(s) failed:$failed" >&2
        return 1
    fi
    echo "   $# shell test file(s) passed"
}

# --- the gate: what changed, what it reaches, and a runner that reports every step --------------
# check.sh has two tiers: the full gate (no arguments), run by `jkb task land`, by the operator
# before a PR and, in pieces, by CI; and `check.sh --fast`, run by an implementer before review and
# by the reviewer, which checks only what the change can reach. Both go through the runner below.
# The selection lives here rather than in check.sh so scripts/tests/dev-scripts.test.sh can drive it
# against planted repositories and fixtures.

# gate_base <repo root> <ref> — the merge-base of HEAD and <ref>, which the fast tier measures the
# change from. A ref that names no commit, or one with no history in common with HEAD, is a refusal
# (2, naming the ref), never "nothing changed": a tier that silently checked nothing would read
# exactly like one that checked everything and found it clean.
gate_base() {
    local root="$1" ref="$2" commit base
    case "$ref" in
        '' | -*)
            echo "check.sh: '$ref' is not a ref to measure the change from; pass --base <the branch this work lands on>" >&2
            return 2 ;;
    esac
    if ! commit="$(_git -C "$root" rev-parse --verify --quiet "$ref^{commit}")"; then
        echo "check.sh: the base '$ref' names no commit in $root; pass --base <the branch this work lands on> (or set JKB_CHECK_BASE)" >&2
        return 2
    fi
    if ! base="$(_git -C "$root" merge-base HEAD "$commit")"; then
        echo "check.sh: the base '$ref' ($commit) has no merge-base with HEAD, so what changed cannot be told" >&2
        return 2
    fi
    printf '%s\n' "$base"
}

# gate_changed_paths <repo root> <base commit> — every path the change touches, relative to the
# root, sorted and de-duplicated: committed and uncommitted changes to tracked files since <base
# commit> (both sides of a rename: `--no-renames` reports one as a deletion and an addition), plus
# untracked files that are not ignored. Through `_git`, so an inherited GIT_DIR cannot answer for
# some other repository.
gate_changed_paths() {
    local root="$1" base="$2" tracked untracked
    tracked="$(_git -C "$root" -c core.quotePath=false diff --name-only --no-renames "$base" --)" || return 1
    untracked="$(_git -C "$root" -c core.quotePath=false ls-files --others --exclude-standard)" || return 1
    printf '%s\n%s\n' "$tracked" "$untracked" | sed '/^$/d' | LC_ALL=C sort -u
}

# _gate_migration_version <file name> — the version of a `V<n>__<name>.sql` migration, as a plain
# decimal (V058 is 58); fails for any other name, which refinery's embed would skip as well.
_gate_migration_version() {
    local n
    case "$1" in V[0-9]*__*.sql) ;; *) return 1 ;; esac
    n="${1#V}"
    n="${n%%__*}"
    case "$n" in '' | *[!0-9]*) return 1 ;; esac
    printf '%d\n' "$((10#$n))"
}

# gate_migration_order <repo root> <ref> — refuse (1) this checkout's added migrations unless they
# continue <ref>'s TIP: the migrations under crates/jkb-core/src/migrations/ that the tip lacks must
# be exactly V<tip max + 1>…V<tip max + k>. Each one that is not is named, with the tip's file that
# holds its number and the number to use; 2 when <ref>'s tree cannot be listed.
#
# THE TIP, NOT THE MERGE-BASE. The tip is where this branch will land. Two branches cut from one
# base each add the next number; once one lands, the other's migration repeats a version on the
# integration branch while its own tree, and its change since the merge-base, still look fine. The
# tip is the only place that collision exists before the land. jkb-core's migrate::check_numbering
# refuses the same tree at every Db::open; this is the earlier, named catch.
gate_migration_order() {
    local root="$1" ref="$2" dir="crates/jkb-core/src/migrations" listing path name v
    local tip=() added="" tip_max=0 expected k=0 lines="" holder t
    if ! listing="$(_git -C "$root" ls-tree --name-only "$ref" -- "$dir/")"; then
        echo "check.sh: could not list $dir at $ref" >&2
        return 2
    fi
    while IFS= read -r path; do
        [ -n "$path" ] || continue
        name="${path##*/}"
        v="$(_gate_migration_version "$name")" || continue
        tip+=("$name")
        [ "$v" -le "$tip_max" ] || tip_max="$v"
    done <<<"$listing"
    for path in "$root/$dir"/*; do
        name="${path##*/}"
        v="$(_gate_migration_version "$name")" || continue
        case " ${tip[*]-} " in *" $name "*) continue ;; esac
        added="$added$v $name"$'\n'
    done
    expected=$((tip_max + 1))
    while read -r v name; do
        [ -n "$name" ] || continue
        k=$((k + 1))
        if [ "$v" -eq "$expected" ]; then
            expected=$((expected + 1))
            continue
        fi
        if [ "$v" -le "$tip_max" ]; then
            holder=""
            for t in ${tip[@]+"${tip[@]}"}; do
                [ "$(_gate_migration_version "$t")" = "$v" ] && holder="$t" && break
            done
            lines="$lines$(printf '   %s: V%03d is taken on %s by %s' "$name" "$v" "$ref" "$holder")"$'\n'
        elif [ "$v" -lt "$expected" ]; then
            lines="$lines$(printf '   %s: V%03d repeats another of this branch'"'"'s migrations' "$name" "$v")"$'\n'
        else
            lines="$lines$(printf '   %s: %s ends at V%03d, so V%03d is next' "$name" "$ref" "$tip_max" "$expected")"$'\n'
            expected=$((v + 1))
        fi
    done <<<"$(printf '%s' "$added" | LC_ALL=C sort -n -k1,1 -k2,2)"
    [ -n "$lines" ] || return 0
    echo "this branch's migrations do not continue $ref's:"
    printf '%s' "$lines"
    printf "   renumber this branch's migrations to V%03d…V%03d, in order (a database this branch's build already migrated will need the old row removed or to be rebuilt)\n" \
        "$((tip_max + 1))" "$((tip_max + k))"
    return 1
}

# The jq half of gate_affected_crates: cargo metadata on stdin, the changed paths under crates/ as
# arguments, and `$named`, the `{name, why}` of each crate a changed path outside crates/ reaches
# through crates/fast-tier-inputs. Prints `ALL` when a path belongs to no workspace member (a crate
# added or removed) or a named crate is none, and otherwise `<name>\t<reason>` for each member the
# change reaches: the members whose directory holds a changed path and the named ones, closed under
# reverse dependency (normal, dev and build edges alike, read from each package's path dependencies).
# shellcheck disable=SC2016
_GATE_AFFECTED_JQ='
def close($edges):
  . as $s
  | [ $edges[]
      | select(.dep as $d | $s | any(.[]; .name == $d))
      | select(.user as $u | $s | all(.[]; .name != $u))
      | {name: .user, why: ("depends on " + .dep)} ]
  | unique_by(.name) as $new
  | if $new == [] then $s else ($s + $new | close($edges)) end;
.workspace_root as $root
| [ .packages[]
    | { name,
        dir: (.manifest_path | rtrimstr("/Cargo.toml")),
        deps: [ .dependencies[] | select(.path != null) | .path ] } ] as $m
| [ $ARGS.positional[]
    | . as $p
    | (first($m[] | (.dir | ltrimstr($root + "/")) as $rel | select($p | startswith($rel + "/")) | .name)
       // "ALL") ]
  as $seeds
| if ($seeds | any(.[]; . == "ALL")) or ($named | any(.[]; .name as $n | $m | all(.[]; .name != $n)))
  then "ALL"
  else
    [ $m[] | .name as $u | .deps[] as $d | $m[] | select(.dir == $d) | {dep: .name, user: $u} ] as $edges
    | [ $seeds | unique[] | {name: ., why: "changed"} ] as $changed
    | ($changed + [ $named[] | select(.name as $n | $changed | all(.[]; .name != $n)) ] | unique_by(.name))
    | close($edges)
    | sort_by(.name)[]
    | "\(.name)\t\(.why)"
  end
'

# The paths outside crates/ that no crate reads, at build or test time: a change under them selects
# no crate, and crates/fast-tier-inputs may not name a path under them. dev-scripts.test.sh case22
# greps crates/ for every read of a path outside it and fails if one lands under a prefix here.
_GATE_UNREAD_BY_CRATES="docs/ .github/ macos/"

# The paths outside crates/ that every crate builds from: the workspace manifest and lockfile, the
# toolchain pin, cargo's own config, and the lint and format configs (the ones that do not exist yet
# included, so adding one is a change to every crate the day it lands). A change to one is `ALL`.
_GATE_BUILD_INPUTS="Cargo.toml Cargo.lock rust-toolchain.toml .cargo/ deny.toml clippy.toml .clippy.toml rustfmt.toml .rustfmt.toml"

# The crates whose tests scan EVERY crate's sources (jkb-core's db.rs and lib.rs walk crates/), so a
# change to any crate is a change they check. Added to every non-empty selection. dev-scripts.test.sh
# case22 holds this equal to the crates that define `crates_scan()`, the one named way to walk
# crates/, and lets no other crate define it.
_GATE_SCANS_EVERY_CRATE="jkb-core"

# _gate_input_covers <entry> <path> — whether a crates/fast-tier-inputs entry names <path>: the same
# path, or, for an entry ending in `/` (a directory), any path under it.
_gate_input_covers() {
    case "$1" in
        */) case "$2" in "$1"*) return 0 ;; esac ;;
        *) [ "$1" = "$2" ] && return 0 ;;
    esac
    return 1
}

# gate_crate_input_owners <inputs file> <path> — the crates crates/fast-tier-inputs says read <path>,
# one `<crate>\t<entry>` per line; nothing when none does. Each line of the file is `<crate> <path>`,
# `#` starts a comment, and a path ending in `/` is a directory. Exits 2, printing nothing, when the
# file cannot be read or a line is not two fields.
gate_crate_input_owners() {
    local list="$1" p="$2" crate entry extra out=""
    [ -r "$list" ] || return 2
    while read -r crate entry extra || [ -n "$crate" ]; do
        case "$crate" in '' | '#'*) continue ;; esac
        [ -n "$entry" ] && [ -z "$extra" ] || return 2
        ! _gate_input_covers "$entry" "$p" || out="$out$crate"$'\t'"$entry"$'\n'
    done <"$list"
    printf '%s' "$out"
}

# gate_affected_crates <changed path>… — `cargo metadata --no-deps --format-version 1` on stdin;
# prints the workspace crates the change reaches, one per line and sorted, or the single word `ALL`.
# Nothing at all when no crate is reached. Each crate's reason ("changed", "reads ui/x.json",
# "depends on jkb-core", "scans every crate's sources") goes to stderr, so the caller shows what the
# tier covered.
#
# A path outside crates/ reaches the crates crates/fast-tier-inputs says read it (and, like a change
# to the crate itself, every crate depending on them), and no crate when the file names no crate for
# it: dev-scripts.test.sh case22 fails when a crate's Rust reads a path outside its directory that
# its entries do not cover, so a narrowing the file allows is one the guard checked. A path under
# crates/ reaches its own crate and, the same way, the crates the file says read it as a file (a
# test walking another crate's source). The file is GATE_CRATE_INPUTS when set (the tests'
# fixture), else crates/fast-tier-inputs in the metadata's workspace root.
#
# Fails toward more testing, never less: a build input above, a path under crates/ that no member
# owns (crates/fast-tier-inputs itself included), an inputs file that is missing or malformed or
# names a crate that is no member, metadata jq cannot read, or no jq at all, each make it `ALL`.
gate_affected_crates() {
    local p out name why prefix unread input crate_paths=() names="" scanner meta list owners
    local named="[]" unread_paths=() hit crate entry seen=" "
    if ! command -v jq >/dev/null 2>&1; then
        echo "   jq not found: every crate treated as affected" >&2
        echo ALL
        return 0
    fi
    meta="$(cat)"
    if ! list="${GATE_CRATE_INPUTS:-$(jq -r '.workspace_root + "/crates/fast-tier-inputs"' <<<"$meta" 2>/dev/null)}" \
        || [ -z "$list" ]; then
        echo "   jq could not read cargo metadata: every crate treated as affected" >&2
        echo ALL
        return 0
    fi
    for p in "$@"; do
        case "$p" in
            crates/*)
                crate_paths+=("$p")
                if ! owners="$(gate_crate_input_owners "$list" "$p")"; then
                    echo "   $list is missing or malformed, so $p may be read by any crate: every crate treated as affected" >&2
                    echo ALL
                    return 0
                fi
                while IFS=$'\t' read -r crate entry; do
                    [ -n "$crate" ] || continue
                    case "$seen" in *" $crate "*) continue ;; esac
                    seen="$seen$crate "
                    hit="$(jq -cn --arg n "$crate" --arg w "reads $p" '{name: $n, why: $w}')"
                    named="$(jq -c --argjson h "$hit" '. + [$h]' <<<"$named")"
                done <<<"$owners"
                continue
                ;;
        esac
        unread=""
        for prefix in $_GATE_UNREAD_BY_CRATES; do
            case "$p" in "$prefix"*) unread=1 ;; esac
        done
        [ -z "$unread" ] || continue
        for input in $_GATE_BUILD_INPUTS; do
            if _gate_input_covers "$input" "$p"; then
                echo "   $p is a build input of every crate: every crate treated as affected" >&2
                echo ALL
                return 0
            fi
        done
        if ! owners="$(gate_crate_input_owners "$list" "$p")"; then
            echo "   $list is missing or malformed, so $p may be read by any crate: every crate treated as affected" >&2
            echo ALL
            return 0
        fi
        if [ -z "$owners" ]; then
            unread_paths+=("$p")
            continue
        fi
        while IFS=$'\t' read -r crate entry; do
            [ -n "$crate" ] || continue
            case "$seen" in *" $crate "*) continue ;; esac
            seen="$seen$crate "
            hit="$(jq -cn --arg n "$crate" --arg w "reads $p" '{name: $n, why: $w}')"
            named="$(jq -c --argjson h "$hit" '. + [$h]' <<<"$named")"
        done <<<"$owners"
    done
    if [ "${#unread_paths[@]}" -gt 0 ]; then
        echo "   no crate reads $(gate_paths_phrase "${unread_paths[@]}" | sed 's/^changes //') (crates/fast-tier-inputs)" >&2
    fi
    [ "${#crate_paths[@]}" -gt 0 ] || [ "$named" != "[]" ] || return 0
    if ! out="$(jq -r --argjson named "$named" --args "$_GATE_AFFECTED_JQ" ${crate_paths[@]+"${crate_paths[@]}"} <<<"$meta")"; then
        echo "   jq could not read cargo metadata: every crate treated as affected" >&2
        echo ALL
        return 0
    fi
    if [ "$out" = ALL ]; then
        echo "   a changed path under crates/ belongs to no workspace member (a crate added or removed), or crates/fast-tier-inputs names a crate that is none: every crate treated as affected" >&2
        echo ALL
        return 0
    fi
    for scanner in $_GATE_SCANS_EVERY_CRATE; do
        case "$(printf '\n%s' "$out" | cut -f1 | tr '\n' ' ') " in
            *" $scanner "*) ;;
            *) out="$out"$'\n'"$scanner"$'\t'"scans every crate's sources" ;;
        esac
    done
    while IFS=$'\t' read -r name why; do
        [ -n "$name" ] || continue
        printf '   %s (%s)\n' "$name" "$why" >&2
        names="$names$name"$'\n'
    done <<<"$out"
    printf '%s' "$names" | LC_ALL=C sort
}

# gate_container_inputs <repo root> — the path prefixes whose change makes the fast tier run the
# static container and self-test group, one per line: .container/, scripts/ and .claude/, plus every
# file outside them that a .container/ script reads as `$here/../<path>` (check-config.sh reads
# .github/workflows/ci.yml, crates/jkb-cli/src/transcripts.rs and ui/vscode/package.json). Derived
# from the scripts, so a new input is covered the day a check starts reading it.
gate_container_inputs() {
    local root="$1" f
    printf '%s\n' .container/ scripts/ .claude/
    for f in "$root"/.container/*.sh; do
        [ -f "$f" ] || continue
        grep -oE '\$\{?here\}?/\.\./[A-Za-z0-9_./-]+' "$f" || true
    done | sed -e 's#^[^/]*/\.\./##' -e 's#/*$##' | LC_ALL=C sort -u
}

# gate_ci_only_paths — the path prefixes only CI checks, one per line: ui/ (the Electron smokes, which
# the local fast gate does not run) and .container/ (the image build and mutate-verify). A landing that
# changes one of them on a `ci` session's staging branch is pushed at once rather than with the next
# batch, so CI sees it before later landings build on it. The same prefixes as `jkb_core::staging`'s
# CI_ONLY_AREAS, which maps a failing CI job to the area it blames; dev-scripts.test.sh holds the two
# equal.
gate_ci_only_paths() {
    printf '%s\n' ui/ .container/
}

# gate_touches_ci_only <changed path>… — exit 0 when any path starts with a gate_ci_only_paths prefix.
gate_touches_ci_only() {
    local p pre
    for p in "$@"; do
        while IFS= read -r pre; do
            case "$p" in "$pre"*) return 0 ;; esac
        done < <(gate_ci_only_paths)
    done
    return 1
}

# gate_select_suites <tests dir> <changed path>… — the `*.test.sh` files under <tests dir> the fast
# tier runs, one per line. A suite names what it exercises in ONE header line,
#
#     # fast-tier-paths: <glob> <glob> …
#
# bash `case` patterns relative to the repository root, where `*` crosses `/`. A suite runs when a
# changed path matches one of them, when the suite itself changed, or when scripts/lib.sh or
# scripts/tests/harness.sh did (every suite sources them). A suite WITHOUT the header always runs, so
# a new suite is covered before anybody annotates it; dev-scripts.test.sh lists the suites that lack
# it and flags a near-miss spelling, which would otherwise turn a suite always-run without a word.
gate_select_suites() {
    local dir="$1" t rel line p g hit every="" globs=()
    shift
    for p in "$@"; do
        case "$p" in scripts/lib.sh | scripts/tests/harness.sh) every=1 ;; esac
    done
    for t in "$dir"/*.test.sh; do
        [ -f "$t" ] || continue
        rel="scripts/tests/${t##*/}"
        if [ -n "$every" ] || ! line="$(grep -m1 '^# fast-tier-paths:' "$t")"; then
            printf '%s\n' "$t"
            continue
        fi
        globs=()
        read -r -a globs <<<"${line#\# fast-tier-paths:}"
        hit=""
        for p in "$@"; do
            if [ "$p" = "$rel" ]; then hit=1; break; fi
            for g in ${globs[@]+"${globs[@]}"}; do
                # shellcheck disable=SC2254
                case "$p" in $g) hit=1; break 2 ;; esac
            done
        done
        [ -z "$hit" ] || printf '%s\n' "$t"
    done
}

# The runner: gate_init opens a run's ledger, gate_step runs one step and records it there, and
# gate_summary prints every step's verdict and fails if any failed. It REPORTS EVERY STEP. The gate
# used to stop at its first failure under `set -e`, so one failing doctest hid cargo-deny, the ui and
# every container check behind it, and each of five doctest failures on 2026-12-18 cost a whole
# re-run to see what came next.
#
# THE RECORDS ARE A FILE, not shell variables. Kept in bash arrays, a step run in a pipe, a subshell,
# a `$(…)` or a background job recorded its FAIL in a copy of the arrays that died with it, and the
# summary printed "All checks passed." over it. The ledger is one line per event, each appended by a
# single short write (atomic under O_APPEND), so every process the run starts writes to the same
# record. A step logs `start` before it runs and `end` after; one that started and never ended (its
# shell was killed) is a FAILURE in the summary.
#
#   start <TAB> <id> <TAB> <name>
#   end   <TAB> <id> <TAB> <PASS|FAIL|SKIP> <TAB> <seconds> <TAB> <detail>
_GATE_LEDGER=""
_GATE_SKIP_FILE=""
_GATE_NOTE_FILE=""
_GATE_PLAN=""
_GATE_PLAN_ONLY=""
_GATE_REACH_FILE=""

# gate_init <dir> — start a run whose ledger lives in <dir> (the caller's private temp directory,
# removed by its own EXIT trap). Every gate_step and gate_summary after it, in any process the
# caller starts, records into and reads from that one file.
gate_init() {
    _GATE_LEDGER="$1/gate-ledger"
    : >"$_GATE_LEDGER"
}

# THE SCOPE, written as a plan. A change-scoped step decides whether this change needs it in a
# separate scope function (gate_step --scope), which runs before the step and either ends it with
# gate_skip (a scope skip: "ui/ unchanged") or prints why the change needs it ("changes ui/x.ts").
# gate_plan_to <file> makes every gate_step after it append one JSON line to <file> saying what its
# scope decided — `{"name":…,"status":"pass"|"skip"|"fail","secs":null,"detail":…}`, where `pass`
# means "runs", plus `"reach":[…]` when the scope function said what the step reaches (gate_reach) —
# and, with `only`, run nothing else: no step body, no ledger entry.
#
# `jkb check run` names the file in $JKB_CHECK_PLAN, so a recorded run carries the scope it was run
# with; `jkb check reuse` names one with $JKB_CHECK_PLAN_ONLY=1 too, and holds the recorded run to
# what the asking checkout's change needs. A run's tree is not its scope: the fast tier measures the
# change from the merge-base with a --base REF, which moves, so the same tree once reached ui/ when
# the recorded run had skipped it as unchanged, and the grant let a review pass on a check that
# never ran the changed code. The scope rule stays here, in one place; jkb never copies it.
#
# check.sh calls gate_plan_to itself and unsets both variables, so no step's child — a shell suite's
# fixture calling gate_step — writes into the run's plan.
gate_plan_to() {
    _GATE_PLAN="$1"
    _GATE_PLAN_ONLY=""
    case "${2:-}" in
        '') ;;
        only)
            if [ -z "$_GATE_PLAN" ]; then
                echo "gate_plan_to: a plan-only run needs a file to write the plan to" >&2
                return 1
            fi
            _GATE_PLAN_ONLY=1 ;;
        *)
            echo "gate_plan_to: unknown mode '$2'" >&2
            return 1 ;;
    esac
}

# gate_planning_only — whether this run only writes its plan (gate_plan_to … only).
gate_planning_only() {
    [ -n "$_GATE_PLAN_ONLY" ]
}

# The awk function that makes a JSON string body of a value, character by character, so no awk's
# `gsub` backslash rules decide what a name or a detail becomes. Shared by the steps export and the
# plan.
# shellcheck disable=SC2016
_GATE_AWK_ESC='
function esc(s,    i, c, r) {
    r = ""
    for (i = 1; i <= length(s); i++) {
        c = substr(s, i, 1)
        if (c == "\\") r = r "\\\\"
        else if (c == "\"") r = r "\\\""
        else if (c < " ") r = r " "
        else r = r c
    }
    return r
}'

# _gate_plan_line <name> <status> <detail> [<reach file>] — append one plan line (an empty <detail> is
# null). A non-empty <reach file> (gate_reach's words, one per line) becomes the line's `reach`
# array; with none the line has no `reach`. The values go through the environment, not `awk -v`,
# which would read their backslashes as escapes.
_gate_plan_line() {
    [ -n "$_GATE_PLAN" ] || return 0
    local reach="${4:-}"
    [ -n "$reach" ] && [ -s "$reach" ] || reach=/dev/null
    _GATE_N="$1" _GATE_S="$2" _GATE_D="$3" awk "$_GATE_AWK_ESC"'
        NF { words[++n] = $0 }
        END {
            d = (ENVIRON["_GATE_D"] == "") ? "null" : "\"" esc(ENVIRON["_GATE_D"]) "\""
            r = ""
            if (n > 0) {
                r = ",\"reach\":["
                for (i = 1; i <= n; i++) r = r (i > 1 ? "," : "") "\"" esc(words[i]) "\""
                r = r "]"
            }
            printf "{\"name\":\"%s\",\"status\":\"%s\",\"secs\":null,\"detail\":%s%s}\n", esc(ENVIRON["_GATE_N"]), ENVIRON["_GATE_S"], d, r
        }' "$reach" >>"$_GATE_PLAN"
}

# gate_reach <word>… — called INSIDE a scope function (gate_step --scope): what the step reaches when
# it runs, as data the plan line carries in `reach` — the crates its cargo selection names (or the
# single word `ALL`), the shell suites it selects. `jkb check reuse` grants a recorded run's step for
# an asking one only when the recorded reach holds every word of the asking reach (`ALL` holds
# them all): a run that tested fewer crates than this checkout's change reaches covers nothing it
# did not test. A scope function that reaches the same thing whatever the change calls none.
gate_reach() {
    if [ -z "$_GATE_REACH_FILE" ] || [ "${BASH_SUBSHELL:-0}" -eq 0 ]; then
        echo "gate_reach: called outside a gate_step scope function" >&2
        return 1
    fi
    local w
    for w in "$@"; do
        [ -n "$w" ] && printf '%s\n' "$w" >>"$_GATE_REACH_FILE"
    done
    return 0
}

# gate_paths_phrase <path>… — "changes <p1>, <p2>, …", at most five named and the rest counted:
# what a scope function prints for why the change needs its step. Nothing when no path is given.
gate_paths_phrase() {
    local out="" n=0 p
    [ "$#" -gt 0 ] || return 0
    for p in "$@"; do
        n=$((n + 1))
        [ "$n" -le 5 ] || continue
        out="$out${out:+, }$p"
    done
    [ "$n" -le 5 ] || out="$out and $((n - 5)) more"
    printf 'changes %s\n' "$out"
}

# _gate_line <field>… — append one ledger line; tabs and newlines inside a field become spaces.
_gate_line() {
    local f line=""
    for f in "$@"; do
        f="${f//$'\t'/ }"
        f="${f//$'\n'/ }"
        line="$line${line:+$'\t'}$f"
    done
    printf '%s\n' "$line" >>"$_GATE_LEDGER"
}

# _gate_verdict_of <name> — the verdict last recorded for step <name>, or nothing if none ended.
_gate_verdict_of() {
    awk -F '\t' -v n="$1" '
        $1 == "start" && $3 == n { want[$2] = 1 }
        $1 == "end" && want[$2] { v = $3 }
        END { if (v != "") print v }
    ' "$_GATE_LEDGER"
}

# gate_skip <reason> — called INSIDE a step: end it, recorded as SKIP with <reason>. A skip is a
# fact about the change or the machine ("no crate affected by this change", "pnpm not found"), said
# out loud, never silence.
gate_skip() {
    if [ -z "$_GATE_SKIP_FILE" ] || [ "${BASH_SUBSHELL:-0}" -eq 0 ]; then
        echo "gate_skip: called outside a gate_step" >&2
        return 1
    fi
    printf '%s\n' "$*" >"$_GATE_SKIP_FILE"
    echo "   (skipped: $*)"
    exit 0
}

# gate_note <text> — called INSIDE a step: a note the step's summary row carries beside its verdict,
# `PASS  ui …  65s  (<text>)`, so a step that passed while leaving something out (the ui step whose
# Electron smokes skipped) never shows as a bare PASS. The step goes on; several notes are joined
# with "; ". A failing step keeps its `exit <n>` first.
gate_note() {
    if [ -z "$_GATE_NOTE_FILE" ] || [ "${BASH_SUBSHELL:-0}" -eq 0 ]; then
        echo "gate_note: called outside a gate_step" >&2
        return 1
    fi
    printf '%s\n' "$*" >>"$_GATE_NOTE_FILE"
}

# gate_step [--needs <step>] [--scope <fn>] <name> <function> — announce <name>, run <function> in a subshell under
# `set -euo pipefail` (so a step of several commands still stops at its own first failure), stream
# its output, and record PASS, FAIL (with the exit status) or SKIP (with gate_skip's reason) and the
# elapsed seconds in the ledger, a PASS or FAIL carrying any gate_note the step left. Always returns
# 0: the next step runs whatever this one did.
#
# --needs: a step that uses an earlier step's result (the jkb binary the build step made) is not run
# when that step did not pass, and is recorded as a FAILURE, never a skip, so a broken build can
# never produce a green summary.
#
# --scope: <fn> decides whether this change needs the step (see gate_plan_to). It runs first, in a
# subshell under `set -euo pipefail`; gate_skip there is a scope skip, recorded as SKIP with its
# reason without running <function>, and its output otherwise is the plan's detail. A scope function
# that fails fails the step. A step without one always runs as far as the scope is concerned.
#
# CALL IT AS A PLAIN STATEMENT. Inside `if`, `while`, `!`, `&&` or `||` bash ignores `set -e` for
# everything beneath, the step's subshell included, so a step that failed half-way would run on and
# report the status of its LAST command. That is detected rather than only documented: a step
# started there is not run and is recorded as FAIL.
gate_step() {
    local needs="" scope="" name fn rc start had_e="" dep skip_reason note id
    local scope_out="" scope_skip="" scope_rc=0
    while :; do
        case "${1:-}" in
            --needs) needs="$2"; shift 2 ;;
            --scope) scope="$2"; shift 2 ;;
            *) break ;;
        esac
    done
    name="$1"
    fn="$2"
    if [ -z "$_GATE_LEDGER" ] || [ ! -f "$_GATE_LEDGER" ]; then
        echo "gate_step: no ledger: call gate_init <dir> first; step '$name' not run" >&2
        return 1
    fi
    echo "==> $name"
    id="$$.${BASHPID:-0}.$RANDOM.$RANDOM.$SECONDS"
    _gate_line start "$id" "$name"
    case "$-" in *e*) had_e=1; set +e ;; esac
    ( set -e; false; exit 0 )
    if [ "$?" -eq 0 ]; then
        echo "   (not run: gate_step was called inside a condition, where set -e cannot stop a failing step)" >&2
        _gate_line end "$id" FAIL 0 "not run: gate_step called inside a condition"
        [ -z "$had_e" ] || set -e
        return 0
    fi
    if [ -n "$scope" ]; then
        if ! _GATE_SKIP_FILE="$(mktemp)"; then
            _gate_line end "$id" FAIL 0 "mktemp failed"
            [ -z "$had_e" ] || set -e
            return 0
        fi
        if ! _GATE_REACH_FILE="$(mktemp)"; then
            rm -f "$_GATE_SKIP_FILE"
            _GATE_SKIP_FILE=""
            _GATE_REACH_FILE=""
            _gate_line end "$id" FAIL 0 "mktemp failed"
            [ -z "$had_e" ] || set -e
            return 0
        fi
        scope_out="$( set -euo pipefail; "$scope" )"
        scope_rc=$?
        scope_skip="$(cat "$_GATE_SKIP_FILE" 2>/dev/null)"
        rm -f "$_GATE_SKIP_FILE"
        _GATE_SKIP_FILE=""
        scope_out="$(printf '%s' "$scope_out" | tr '\n' ' ' | sed -e 's/^ *//' -e 's/ *$//')"
    fi
    if [ "$scope_rc" -ne 0 ]; then
        _gate_plan_line "$name" fail "scope check exit $scope_rc"
    elif [ -n "$scope_skip" ]; then
        _gate_plan_line "$name" skip "$scope_skip"
    else
        _gate_plan_line "$name" pass "$scope_out" "$_GATE_REACH_FILE"
    fi
    if [ -n "$_GATE_REACH_FILE" ]; then
        rm -f "$_GATE_REACH_FILE"
        _GATE_REACH_FILE=""
    fi
    if [ -n "$_GATE_PLAN_ONLY" ]; then
        # Planning only: the ledger opened with this step's start is closed as a skip, so nothing
        # reads the step as started and never ended.
        _gate_line end "$id" SKIP 0 "planning only"
        [ -z "$had_e" ] || set -e
        return 0
    fi
    if [ -n "$needs" ]; then
        dep="$(_gate_verdict_of "$needs")"
        if [ "$dep" != PASS ]; then
            echo "   (not run: needs $needs, which ${dep:+did not pass}${dep:-never ran})"
            _gate_line end "$id" FAIL 0 "not run: needs $needs, which failed"
            [ -z "$had_e" ] || set -e
            return 0
        fi
    fi
    if [ "$scope_rc" -ne 0 ]; then
        echo "   (scope check failed: exit $scope_rc)" >&2
        _gate_line end "$id" FAIL 0 "scope check exit $scope_rc"
        [ -z "$had_e" ] || set -e
        return 0
    fi
    if [ -n "$scope_skip" ]; then
        echo "   (skipped: $scope_skip)"
        _gate_line end "$id" SKIP 0 "$scope_skip"
        [ -z "$had_e" ] || set -e
        return 0
    fi
    if ! _GATE_SKIP_FILE="$(mktemp)"; then
        _gate_line end "$id" FAIL 0 "mktemp failed"
        [ -z "$had_e" ] || set -e
        return 0
    fi
    if ! _GATE_NOTE_FILE="$(mktemp)"; then
        rm -f "$_GATE_SKIP_FILE"
        _GATE_SKIP_FILE=""
        _GATE_NOTE_FILE=""
        _gate_line end "$id" FAIL 0 "mktemp failed"
        [ -z "$had_e" ] || set -e
        return 0
    fi
    start="$SECONDS"
    # The step as an agent-tracing `gate:<name>` step, under check.sh's span, when the trace helpers
    # (cargo-pool.sh) are loaded; fail-open.
    local trace_from=""
    if command -v jkb_trace_step >/dev/null 2>&1; then
        trace_from="$(_jkb_trace_now_ms 2>/dev/null)" || trace_from=""
    fi
    ( set -euo pipefail; "$fn" )
    rc=$?
    if [ -n "$trace_from" ]; then
        jkb_trace_step "gate:$name" "$trace_from" "$(_jkb_trace_now_ms 2>/dev/null)" "$rc" || true
    fi
    skip_reason="$(cat "$_GATE_SKIP_FILE" 2>/dev/null)"
    note="$(awk 'NF { printf "%s%s", (n++ ? "; " : ""), $0 }' "$_GATE_NOTE_FILE" 2>/dev/null)"
    rm -f "$_GATE_SKIP_FILE" "$_GATE_NOTE_FILE"
    _GATE_SKIP_FILE=""
    _GATE_NOTE_FILE=""
    if [ "$rc" -ne 0 ]; then
        _gate_line end "$id" FAIL "$((SECONDS - start))" "exit $rc${note:+; $note}"
    elif [ -n "$skip_reason" ]; then
        _gate_line end "$id" SKIP "$((SECONDS - start))" "$skip_reason"
    else
        _gate_line end "$id" PASS "$((SECONDS - start))" "$note"
    fi
    [ -z "$had_e" ] || set -e
    return 0
}

# gate_export_steps <file> — append one JSON line per ledger step to <file>, in the order the steps
# started: `{"name":…,"status":"pass"|"fail"|"skip","secs":<n>|null,"detail":…|null}`. The shape
# `jkb check run` reads from the file it names in $JKB_CHECK_STEPS, so a recorded run of this gate
# carries its per-step results and a reviewer sees what it skipped. A step that started and never
# ended is a fail, as in gate_summary. This is the only jkb-specific piece of the check-run record:
# jkb the tool parses no ledger. Escaped by hand, character by character, so no awk's `gsub`
# backslash rules decide what a name or a detail becomes.
gate_export_steps() {
    local out="$1"
    [ -n "$_GATE_LEDGER" ] && [ -f "$_GATE_LEDGER" ] || return 0
    awk -F '\t' "$_GATE_AWK_ESC"'
        $1 == "start" { order[++n] = $2; name[$2] = $3 }
        $1 == "end" { verdict[$2] = $3; secs[$2] = $4; detail[$2] = $5 }
        END {
            for (i = 1; i <= n; i++) {
                id = order[i]
                if (!(id in verdict)) {
                    verdict[id] = "FAIL"; secs[id] = ""; detail[id] = "started but never recorded a result"
                }
                st = tolower(verdict[id])
                sec = (secs[id] ~ /^[0-9]+$/) ? secs[id] : "null"
                d = (detail[id] == "") ? "null" : "\"" esc(detail[id]) "\""
                printf "{\"name\":\"%s\",\"status\":\"%s\",\"secs\":%s,\"detail\":%s}\n", esc(name[id]), st, sec, d
            }
        }' "$_GATE_LEDGER" >>"$out"
}

# gate_summary [<passed line>] — a table of every step in the ledger, in the order they started,
# `PASS|FAIL|SKIP  <name>  <s>s`, then <passed line> (default "All checks passed.") and 0 when none
# failed, or "N of M steps failed: …" and 1. A step that started and never ended is a FAIL. No ledger,
# or no steps in it, is a failure: a runner that ran nothing must not read as one that passed.
gate_summary() {
    local ok_line="${1:-All checks passed.}" table
    echo
    echo "==> summary"
    if [ -z "$_GATE_LEDGER" ] || [ ! -f "$_GATE_LEDGER" ]; then
        echo "no gate ledger: this gate is broken, not idle" >&2
        return 1
    fi
    # Run under `jkb check run`: hand it the steps. A failed export only costs the run its per-step
    # detail, never the verdict.
    if [ -n "${JKB_CHECK_STEPS:-}" ]; then
        gate_export_steps "$JKB_CHECK_STEPS" || echo "gate_summary: could not write the steps to \$JKB_CHECK_STEPS" >&2
    fi
    if ! table="$(awk -F '\t' '
        $1 == "start" { order[++n] = $2; name[$2] = $3 }
        $1 == "end" { verdict[$2] = $3; secs[$2] = $4; detail[$2] = $5 }
        END {
            failed = 0; names = ""
            for (i = 1; i <= n; i++) {
                id = order[i]
                if (!(id in verdict)) {
                    verdict[id] = "FAIL"; secs[id] = "?"; detail[id] = "started but never recorded a result"
                }
                d = detail[id] == "" ? "" : "  (" detail[id] ")"
                printf "%-4s  %-44s %5ss%s\n", verdict[id], name[id], secs[id], d
                if (verdict[id] == "FAIL") { failed++; names = names (names == "" ? "" : ", ") name[id] }
            }
            if (n == 0) { print "no steps ran: this gate is broken, not idle"; exit 1 }
            if (failed > 0) { printf "%d of %d steps failed: %s\n", failed, n, names; exit 1 }
        }' "$_GATE_LEDGER")"; then
        printf '%s\n' "$table"
        return 1
    fi
    printf '%s\n' "$table"
    echo "$ok_line"
    return 0
}

# --- Code Factory: the installed copy (docs/code-factory.md, D53.3) -------------------------------
# The desktop app runs unsandboxed on the host and opens host terminals, so it is never run from a
# checkout an agent can write. It is built from a CLEAN CLONE of origin/main under the account's
# ~/.local/share/jkb-app (which the dev container does not mount), by that clone's own
# scripts/build-app.sh into a staging directory, and swapped into place by the clone's
# scripts/install-app.sh only while no copy is running (see "staging, and the one install step"
# below). Here rather than inline for the reason every setup.sh section moved here:
# scripts/tests/app-install.test.sh drives these against real repositories.

# The ref an install builds from, and the refspec that fetches main into it (app_clone_refresh,
# build-app.sh --update-to). The app's plan fetches main elsewhere (ui/core's UPDATE_SHOWN_REF), so
# it never moves this one.
APP_UPDATE_REF=refs/remotes/origin/main
APP_UPDATE_REFSPEC="+refs/heads/main:$APP_UPDATE_REF"

# app_installed_commit <app-home> — the commit install-app.sh stamped as installed, or nothing.
app_installed_commit() {
    local line
    [ -f "$1/installed" ] || return 0
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in
            commit=*) printf '%s\n' "${line#commit=}"; return 0 ;;
        esac
    done <"$1/installed"
}

# app_clone_refresh <checkout> <src> — make <src> a clone of <checkout>'s origin, moved to the tip
# of origin/main with nothing else in its tree. Creates the clone on first use, from the URL of the
# checkout's `origin`; after that the clone's own `origin` is what it fetches, so nothing a checkout
# says later redirects it. Returns non-zero, saying why on stderr, when it cannot.
#
# GIT_TERMINAL_PROMPT=0: the post-merge hook runs setup.sh, and a credential prompt there would hang
# the pull rather than fail it.
app_clone_refresh() {
    local checkout="$1" src="$2" url
    if [ ! -e "$src/.git" ]; then
        if ! url="$(_git -C "$checkout" config --get remote.origin.url)" || [ -z "$url" ]; then
            warn "$checkout has no origin remote to clone the app's source from"
            return 1
        fi
        # Not over a directory that holds something else: that is not ours to replace.
        if [ -e "$src" ] && [ -n "$(ls -A "$src" 2>/dev/null)" ]; then
            warn "$src exists and is not a git clone; move it aside and re-run"
            return 1
        fi
        if ! mkdir -p "$(dirname "$src")" \
           || ! GIT_TERMINAL_PROMPT=0 _git clone --quiet --no-checkout "$url" "$src"; then
            warn "could not clone $url into $src"
            return 1
        fi
    fi
    if ! GIT_TERMINAL_PROMPT=0 _git -C "$src" fetch --quiet --no-tags origin "$APP_UPDATE_REFSPEC"; then
        warn "could not fetch main into $src"
        return 1
    fi
    if ! _git -C "$src" checkout --quiet --detach --force "$APP_UPDATE_REF" \
       || ! _git -C "$src" clean -ffdq; then
        warn "could not move $src to origin/main"
        return 1
    fi
}

# app_clone_check <src> — whether <src> is exactly origin/main: HEAD at its tip, and no tracked
# change or untracked file (ignored ones — node_modules, build output — are allowed). What
# build-app.sh refuses to build anything else on. Says why on stderr.
app_clone_check() {
    local src="$1" head tip dirty
    if ! head="$(_git -C "$src" rev-parse --verify --quiet HEAD)" \
       || ! tip="$(_git -C "$src" rev-parse --verify --quiet "$APP_UPDATE_REF^{commit}")"; then
        warn "$src has no HEAD or no origin/main"
        return 1
    fi
    if [ "$head" != "$tip" ]; then
        warn "$src is at ${head:0:12}, not origin/main (${tip:0:12}); the app is built from main and nothing else"
        return 1
    fi
    if ! dirty="$(_git -C "$src" status --porcelain --untracked-files=all)"; then
        warn "git could not say whether $src is clean"
        return 1
    fi
    if [ -n "$dirty" ]; then
        warn "$src has changes that are not on main:"
        printf '%s\n' "$dirty" | sed -n '1,10p' >&2
        return 1
    fi
}

# app_built_product <dist> <uname -s> — the one packaged app electron-builder left in <dist>:
# `mac*/Code Factory.app` on macOS (mac, mac-arm64, …), `linux*-unpacked` elsewhere. Fails unless
# there is exactly one, so a stale product of another architecture is never the one installed.
app_built_product() {
    local dist="$1" os="$2" found="" n=0 p
    for p in "$dist"/mac*/"Code Factory.app" "$dist"/linux*-unpacked; do
        [ -d "$p" ] || continue
        case "$os:$p" in
            Darwin:*.app|Linux:*-unpacked) found="$p"; n=$((n + 1)) ;;
        esac
    done
    if [ "$n" -ne 1 ]; then
        warn "expected one packaged app in $dist for $os, found $n"
        return 1
    fi
    printf '%s\n' "$found"
}

# app_default_dest <uname -s> <home> <app-home> — where the installed app goes: ~/Applications on
# macOS, <app-home>/app elsewhere.
app_default_dest() {
    case "$1" in
        Darwin) printf '%s\n' "$2/Applications/Code Factory.app" ;;
        *)      printf '%s\n' "$3/app" ;;
    esac
}
# app_account_home — the account's home directory from the user database (passwd), NOT $HOME: the
# app finds its installed copy from the same place (main's `accountHome()`, `os.userInfo().homedir`),
# whatever HOME a shell or wrapper exported, so the two cannot disagree. The tests point it elsewhere
# with JKB_APP_ACCOUNT_HOME, honoured only with JKB_APP_BUILD_TEST=1.
app_account_home() {
    local u h=""
    if [ "${JKB_APP_BUILD_TEST:-}" = 1 ] && [ -n "${JKB_APP_ACCOUNT_HOME:-}" ]; then
        printf '%s\n' "$JKB_APP_ACCOUNT_HOME"
        return 0
    fi
    u="$(id -un 2>/dev/null)" || u=""
    case "$u" in
        ''|*[!A-Za-z0-9._-]*) ;;
        # ~user is expanded from the user database (getpwnam), not from HOME.
        *) eval "h=~$u" ;;
    esac
    case "$h" in
        /*) printf '%s\n' "$h" ;;
        *)  warn "could not read $u's home from the user database; using HOME ($HOME)"; printf '%s\n' "$HOME" ;;
    esac
}

# app_default_home — the app's home: the clone, the stamp, staging, the lock, under the account's
# home. ui/core's APP_HOME_IN_HOME names the same place; the app identifies its installed copy by it.
app_default_home() {
    printf '%s\n' "$(app_account_home)/.local/share/jkb-app"
}

# app_check_home <app-home> — whether build-app.sh / install-app.sh may use <app-home>: absolute,
# and the default unless JKB_APP_BUILD_TEST=1 (the tests). Anywhere else, the app installed there
# would refuse to start and the stamp would vouch for a place no update installs to.
app_check_home() {
    case "$1" in /*) ;; *) warn "--app-home must be an absolute path: $1"; return 1 ;; esac
    if [ "$1" != "$(app_default_home)" ] && [ "${JKB_APP_BUILD_TEST:-}" != 1 ]; then
        warn "--app-home other than $(app_default_home) is for the tests: the app runs only from there"
        return 1
    fi
}

# app_scrub_env — drop git's repository selection and Electron's variables from this shell, for
# every step it runs: the post-merge hook hands setup.sh a GIT_DIR naming the merged repository,
# which pnpm's lifecycle scripts and git-hosted dependencies would act on, and an ELECTRON_* from the
# app would make a child Electron run as Node.
# APP_GIT_SELECTION is the list; the app's machineEnv drops the same (a test holds them equal).
APP_GIT_SELECTION="GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES"
app_scrub_env() {
    local v
    # shellcheck disable=SC2086
    unset $APP_GIT_SELECTION
    for v in $(compgen -e); do
        case "$v" in ELECTRON_*) unset "$v" ;; esac
    done
}

# pnpm_onto_path — put pnpm on PATH, for the scripts a GUI app, a hook or a non-interactive shell
# starts (build-app.sh, check.sh, install-extension.sh): pnpm lives under PNPM_HOME, which ~/.zshrc
# exports only for interactive shells. 0 when pnpm is then on PATH, 1 when it is nowhere.
# Its home has two layouts: pnpm's current standalone installer puts the binary (and the node that
# `pnpm env use` installs) in PNPM_HOME/bin, older ones in PNPM_HOME itself. build-app.sh looked only
# in the second, check.sh only in the first, so Code Factory's update stopped at "pnpm not found" on
# a machine where check.sh found it. One lookup, both layouts, every caller.
# Order: a PNPM_HOME the caller set wins over PATH (the tests point it at a stub pnpm, and CI has a
# real one on PATH); then PATH; then the default homes and Homebrew's prefixes.
pnpm_onto_path() {
    local home dir
    for home in ${PNPM_HOME:+"$PNPM_HOME"}; do
        for dir in "$home/bin" "$home"; do
            if [ -x "$dir/pnpm" ]; then export PATH="$dir:$PATH"; return 0; fi
        done
    done
    if command -v pnpm >/dev/null 2>&1; then return 0; fi
    for home in "$HOME/Library/pnpm" "$HOME/.local/share/pnpm"; do
        for dir in "$home/bin" "$home"; do
            if [ -x "$dir/pnpm" ]; then
                export PNPM_HOME="$home" PATH="$dir:$PATH"
                return 0
            fi
        done
    done
    for dir in /opt/homebrew/bin /usr/local/bin; do
        if [ -x "$dir/pnpm" ]; then export PATH="$dir:$PATH"; return 0; fi
    done
    return 1
}

# app_executable <uname -s> <dest> — the program a running copy of the app installed at <dest> is:
# what `ps` shows for it, and what the app compares its own executable with (ui/core/src/update.ts,
# `installedExecutable`, names the same two).
app_executable() {
    case "$1" in
        Darwin) printf '%s\n' "$2/Contents/MacOS/Code Factory" ;;
        *)      printf '%s\n' "$2/code-factory" ;;
    esac
}

# app_running <uname -s> <dest> — whether any process is running from the app bundle at <dest>: 0
# yes, 1 no, 2 cannot tell (no `ps`). It matches the bundle's prefix (`<dest>/`), not only the main
# executable, so Electron's helpers count too — on macOS they run from
# `Contents/Frameworks/Code Factory Helper*.app/…`, not `Contents/MacOS/`. `-ww`: BSD ps cuts `args`
# to the terminal's width otherwise, and the path is long. (<uname -s> is kept for the callers' sake.)
app_running() {
    local procs
    procs="$(ps -ww -A -o args= 2>/dev/null)" || return 2
    case "$procs" in
        *"$2/"*) return 0 ;;
    esac
    return 1
}

# --- staging, and the one install step ------------------------------------------------------------
# A running app is NEVER swapped under: Electron loads its helpers from the bundle by path, so the
# old process would run the new bundle's. So building and installing are two steps:
#   build-app.sh     builds main into <app-home>/staged ({app/, commit}); touches nothing installed
#   install-app.sh   the ONE place that swaps: only when no copy is running, staged -> dest, stamp
# setup.sh runs both when the app is not running (`install_app`); the app's *Update from main…* runs
# the build, then on quit starts install-app.sh detached to wait for it to exit, swap and relaunch.
#
# The staging lock: both steps, and setup.sh's clone refresh, act on the clone and the staging dir,
# so they hold `<app-home>/lock`, a plain `mkdir` lock. Its holder hands its `token` to the step it
# runs in JKB_APP_LOCK_TOKEN, and that step proceeds under it instead of taking it again. There is
# no stale-lock breaking: a lock left by a run that died is reported with its path, to remove by hand.
# So the RELEASE is app_lock's own job, not its callers': taking the lock installs the shell's
# EXIT/INT/TERM/HUP traps that release it, however the holder ends (a `set -e` failure, Ctrl-C, a
# TERM). Only SIGKILL can leave it behind (or a signal in the instant between the mkdir and the
# statement after it that marks the lock as this shell's).
APP_LOCK_IN_APP_HOME=lock
APP_STAGED_IN_APP_HOME=staged

# The exit statuses past plain failure, of both steps (@jkb/core's BUILD_EXIT names the same):
# another build or install holds the lock; a copy of the app is running, so nothing was swapped.
APP_EXIT_BUSY=75
APP_EXIT_RUNNING=76

# app_lock <app-home> — take the lock, or proceed under the caller's (its token in
# JKB_APP_LOCK_TOKEN). Sets `app_lock_token`, and `app_lock_taken` (1 when this call took it). Returns
# 1 when another run holds it (saying which, and where), 2 on any other error.
#
# When it takes the lock it OWNS this shell's EXIT, INT, TERM, HUP and PIPE traps: INT/TERM/HUP exit
# (130/143/129), PIPE is ignored, and EXIT releases the lock and then calls `app_on_exit <status>` if the script
# defines one. So call it in a process or subshell of its own — a script, or `( … )`.
app_lock() {
    local lock="$1/$APP_LOCK_IN_APP_HOME"
    _app_lock_home="$1"
    app_lock_taken=0
    app_lock_token="${JKB_APP_LOCK_TOKEN:-}"
    if [ -n "$app_lock_token" ] && [ "$(cat "$lock/token" 2>/dev/null)" = "$app_lock_token" ]; then
        return 0
    fi
    mkdir -p "$1" || { warn "could not create $1"; return 2; }
    app_lock_token="$$.$RANDOM.$RANDOM.$(date +%s)"
    # The traps go in BEFORE the mkdir, so the lock is covered from the statement after it; the EXIT
    # trap releases only once `app_lock_taken` says the lock is this shell's.
    trap '_app_lock_exit' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    trap 'exit 129' HUP
    # A write to a closed pipe then fails (and `set -e` exits through the trap) instead of killing
    # the holder outright with SIGPIPE, which no trap sees.
    trap '' PIPE
    if ! mkdir "$lock" 2>/dev/null; then
        if [ -d "$lock" ]; then
            warn "another build or install of Code Factory holds $lock (pid $(cat "$lock/pid" 2>/dev/null || echo '?')); if none is running, remove it"
            return 1
        fi
        warn "could not create $lock"
        return 2
    fi
    app_lock_taken=1
    if ! printf '%s\n' "$app_lock_token" >"$lock/token" || ! printf '%s\n' "$$" >"$lock/pid"; then
        app_unlock "$1"
        warn "could not write $lock"
        return 2
    fi
}

_app_lock_exit() {
    local rc=$?
    app_unlock "$_app_lock_home"
    if declare -F app_on_exit >/dev/null; then app_on_exit "$rc"; fi
    exit "$rc"
}

# app_unlock <app-home> — release the lock, if app_lock took it.
app_unlock() {
    local token
    [ "${app_lock_taken:-0}" = 1 ] || return 0
    app_lock_taken=0
    # This shell made the directory; its token is ours, or not written yet (a signal between the
    # mkdir and the write).
    token="$(cat "$1/$APP_LOCK_IN_APP_HOME/token" 2>/dev/null)" || token=""
    case "$token" in ''|"$app_lock_token") rm -rf "${1:?}/$APP_LOCK_IN_APP_HOME" ;; esac
    return 0
}

# app_staged_commit <app-home> — the commit staged for install, or nothing.
app_staged_commit() {
    local c
    [ -d "$1/$APP_STAGED_IN_APP_HOME/app" ] || return 0
    c="$(cat "$1/$APP_STAGED_IN_APP_HOME/commit" 2>/dev/null)" || return 0
    case "$c" in *[!0-9a-f]*|'') return 0 ;; esac
    [ "${#c}" -eq 40 ] && printf '%s\n' "$c"
    return 0
}

# install_app <checkout> <app-home> — setup.sh's app step, under the lock: move the clone to
# origin/main, then run THE CLONE'S build-app.sh and install-app.sh (never <checkout>'s). Reports, so
# it returns 0 and sets `app_state`:
#   installed   built and installed origin/main's tip now
#   unchanged   that tip is already installed (stamped, and the app is where it was put)
#   running     Code Factory is running: nothing is built or swapped; quit it and re-run setup.sh
#               (or use its own *Update from main…*, which installs on quit)
#   busy        another build or install holds the lock
#   no-builder  origin/main has no scripts/build-app.sh + install-app.sh yet
#   failed      anything else, said on stderr; an installed app is left as it was
# The unchanged arm is what keeps this cheap: setup.sh runs after every pull that touches ui/.
install_app() {
    local checkout="$1" app_home="$2" rc=0
    app_state=failed
    # In a subshell of its own, so app_lock's traps release the lock however it ends (Ctrl-C during
    # the build included) without touching setup.sh's traps. Its status carries the state out.
    ( _install_app_locked "$checkout" "$app_home" ) || rc=$?
    case "$rc" in
        0)  app_state=installed ;;
        10) app_state=unchanged ;;
        11) app_state=no-builder ;;
        "$APP_EXIT_BUSY") app_state=busy ;;
        "$APP_EXIT_RUNNING") app_state=running ;;
    esac
    return 0
}

# _install_app_locked <checkout> <app-home> — install_app's body, in its subshell: exits 0 installed,
# 10 unchanged, 11 no builder, 75 busy, 76 running, anything else failed.
_install_app_locked() {
    local checkout="$1" app_home="$2" src tip os dest rc=0
    app_lock "$app_home" || rc=$?
    case "$rc" in
        0) ;;
        1) exit "$APP_EXIT_BUSY" ;;
        *) exit 1 ;;
    esac
    src="$app_home/src"
    os="$(uname -s)"
    dest="$(app_default_dest "$os" "$(app_account_home)" "$app_home")"
    app_clone_refresh "$checkout" "$src" || exit 1
    tip="$(_git -C "$src" rev-parse --verify --quiet HEAD)" || exit 1
    if [ "$(app_installed_commit "$app_home")" = "$tip" ] && [ -d "$dest" ]; then
        exit 10
    fi
    if [ ! -f "$src/scripts/build-app.sh" ] || [ ! -f "$src/scripts/install-app.sh" ]; then
        exit 11
    fi
    # Not even built while it runs: install-app.sh would refuse the swap anyway.
    if app_running "$os" "$dest"; then
        exit "$APP_EXIT_RUNNING"
    fi
    JKB_APP_LOCK_TOKEN="$app_lock_token" /bin/bash "$src/scripts/build-app.sh" --app-home "$app_home" || exit 1
    JKB_APP_LOCK_TOKEN="$app_lock_token" /bin/bash "$src/scripts/install-app.sh" --app-home "$app_home" || exit $?
    exit 0
}

# app_installed_dest <app-home> — where the stamp says jkb installed the app, or nothing.
app_installed_dest() {
    local line
    [ -f "$1/installed" ] || return 0
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in
            dest=*) printf '%s\n' "${line#dest=}"; return 0 ;;
        esac
    done <"$1/installed"
}

# app_stamp <app-home> <commit> <dest> — write <app-home>/installed whole (`commit=`, `dest=`).
app_stamp() {
    { printf '%s\n' "commit=$2" "dest=$3" >"$1/installed.tmp" && mv -f "$1/installed.tmp" "$1/installed"; } 2>/dev/null
}

# app_swap <built> <dest> <app-home> — install the directory <built> at <dest>; returns 76
# (APP_EXIT_RUNNING) without swapping if a copy is running from <dest> when it comes to move it aside.
# install-app.sh is the one caller.
#
# Only over what jkb installed: something already at <dest> is replaced only when <app-home>'s stamp
# says jkb installed the app there. Anything else (a hand-built app, a copy from elsewhere) refuses,
# so jkb never moves aside — and later deletes — what it cannot show it wrote. Before anything moves,
# the stamp is rewritten to name <dest> (keeping the commit it named), so that if the stamp cannot be
# completed after the swap, it still vouches for <dest> and the next install replaces it.
#
# Copied beside <dest> first, so a failed copy leaves the installed app as it was; then the installed
# one is MOVED to <app-home>/previous (replacing the older one there, which an earlier stamped swap
# put there) and the copy renamed into place. <previous> is the one-step rollback. If the final rename
# fails, the old app is moved back.
app_swap() {
    local built="$1" dest="$2" app_home="$3" prev trash new moved=0 had_stamp=0 old_stamp=""
    prev="$app_home/previous"
    trash="$prev.trash"
    # A fixed name, so an interrupted run's half copy is cleared by the next one.
    new="$dest.new"
    if [ ! -d "$built" ]; then
        warn "nothing to install: $built is not a directory"
        return 1
    fi
    if { [ -e "$dest" ] || [ -L "$dest" ]; } && [ "$(app_installed_dest "$app_home")" != "$dest" ]; then
        warn "$dest exists and jkb's stamp ($app_home/installed) does not say jkb installed it; move it aside and re-run"
        return 1
    fi
    # The stamp is made to name <dest> before anything moves (see above), and put back as it was on
    # every failure below: a failed first install must not leave it vouching for a <dest> jkb never
    # filled, or a later install would move aside — and delete — whatever app is put there.
    if [ -f "$app_home/installed" ]; then
        had_stamp=1
        old_stamp="$(cat "$app_home/installed")" || { warn "could not read $app_home/installed"; return 1; }
    fi
    if ! app_stamp "$app_home" "$(app_installed_commit "$app_home")" "$dest"; then
        warn "could not write $app_home/installed; nothing was installed"
        return 1
    fi
    if ! mkdir -p "$(dirname "$dest")" || ! rm -rf "$new" "$trash" || ! cp -pR "$built" "$new"; then
        rm -rf "$new"
        _app_swap_unstamp "$app_home" "$had_stamp" "$old_stamp"
        warn "could not copy $built beside $dest"
        return 1
    fi
    if [ -e "$dest" ] || [ -L "$dest" ]; then
        # The old previous/ goes aside by one rename (deleting a bundle takes seconds), so that the
        # running-copy check below is the last thing before the old bundle is renamed away: a copy
        # started during the copy above (the Dock, a relaunch) must not lose its bundle.
        if [ -e "$prev" ] && ! mv "$prev" "$trash"; then
            rm -rf "$new"
            _app_swap_unstamp "$app_home" "$had_stamp" "$old_stamp"
            warn "could not move $prev aside"
            return 1
        fi
        if app_running "$(uname -s)" "$dest"; then
            rm -rf "$new"
            if [ -e "$trash" ]; then mv "$trash" "$prev" || :; fi
            _app_swap_unstamp "$app_home" "$had_stamp" "$old_stamp"
            warn "Code Factory was started from $dest during the install; nothing was swapped"
            return "$APP_EXIT_RUNNING"
        fi
        if ! mkdir -p "$(dirname "$prev")" || ! mv "$dest" "$prev"; then
            rm -rf "$new"
            if [ -e "$trash" ]; then mv "$trash" "$prev" || :; fi
            _app_swap_unstamp "$app_home" "$had_stamp" "$old_stamp"
            warn "could not move the installed app at $dest aside"
            return 1
        fi
        moved=1
    fi
    if ! mv "$new" "$dest"; then
        if [ "$moved" = 1 ]; then mv "$prev" "$dest" || warn "the previous app is at $prev; move it back to $dest"; fi
        if [ -e "$trash" ]; then mv "$trash" "$prev" || :; fi
        rm -rf "$new"
        _app_swap_unstamp "$app_home" "$had_stamp" "$old_stamp"
        warn "could not move the new app into $dest"
        return 1
    fi
    rm -rf "$trash"
}

# _app_swap_unstamp <app-home> <had-stamp> <old-stamp> — put the stamp back as app_swap found it.
_app_swap_unstamp() {
    if [ "$2" = 1 ]; then
        { printf '%s\n' "$3" >"$1/installed.tmp" && mv -f "$1/installed.tmp" "$1/installed"; } 2>/dev/null \
            || warn "could not restore $1/installed"
    else
        rm -f "$1/installed"
    fi
}
