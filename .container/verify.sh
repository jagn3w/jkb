#!/usr/bin/env bash
# Assert the container is what it claims to be (design D49). Run inside the container.
#
# A configuration nobody checks is a configuration nobody knows the state of, and every property
# here is one somebody could remove by editing a single line of container.json — a mount added,
# `remoteUser` dropped, the seccomp profile path typo'd (Docker fails loudly on a missing profile,
# but not on one that no longer contains what it should). Each assertion below fails for exactly
# one such edit.
set -uo pipefail
# EVERY jq HERE RUNS WITH HOME WHERE NO FILE CAN BE, the lib.sh functions this script calls
# included: jq sources $HOME/.jq into every program, and the agent can write $HOME. One wrapper,
# so no call site has to remember a prefix -- round 8 required the prefix per call and round 9
# found lib.sh's calls, which no per-call scan of this file could see. check-config.sh requires
# this line to be the file's first mention of jq.
jq() { HOME=/dev/null command jq "$@"; }

# The egress verdict path, its `key=value` parser and the verdict-state vocabulary come from here.
# This script runs from the checkout (`./.container/verify.sh`), which carries egress-lib.sh beside
# it, so the same `dirname $0` idiom the installed scripts use reaches it here too (D52.5).
# shellcheck source=egress-lib.sh
. "$(dirname "$0")/egress-lib.sh"

pass=0; fail=0; accepted_failure=0
ok()  { pass=$((pass+1)); printf '  \033[32mok\033[0m   %s\n' "$1"; }
bad() { fail=$((fail+1)); printf '  \033[31mFAIL\033[0m %s\n' "$1"; }
# A failure this container TOLERATES rather than one that means its boundary is broken. It was
# "a condition this container was configured to accept", which was true while the unfiltered-egress
# override was the only producer and became false the moment the transcript deny list joined it:
# nobody CONFIGURES a container to accumulate 199 workflow run journals, and telling an operator
# they chose a state they did not choose about the one exit-3 producer with a concrete remedy is
# worse than saying nothing. Reported
# at full volume like any other -- what it changes is the exit code, so a caller can tell "this
# container is misconfigured" from "this container is in a state its operator chose".
#
# It is a COUNT, and that is the fix. `accepted_failure` used to be a flag set to 1, compared
# against `fail` at the end -- but arming the egress override produces THREE failures (the
# disarmed-gate notice, the unfiltered chain, and the reachability check that follows from having
# no firewall), so `fail` was 3 against an accepted count of 1 and the exit-3 branch could never be
# taken. The one state exit 3 exists for was the one state it could not report, and run.sh's
# handler for it was dead code.
accept_bad() { bad "$1"; accepted_failure=$((accepted_failure+1)); }
note() { printf '  \033[33mnote\033[0m %s\n' "$1"; }
assert() { if [ "$2" = yes ]; then ok "$1"; else bad "$1"; fi; }

# `--declare <mount-point>`: a mount point the CALLER declares, for the one case container.json
# cannot express — a bind NESTED inside a declared target. `mutate-verify.sh` is that case: it
# spells its own docker flags, and it must mount the repo at /home/vscode/repos/jkb because in a
# `jkb task work` session the repo's parent directory is `.jkb/work`, not a repos dir, so mounting
# the parent would put the checkout at /home/vscode/repos/<session>.
#
# Nesting is NOT granted automatically, and that is the whole design decision here. A mount point
# and a mount SOURCE are independent: `-v ~/.ssh:/home/vscode/repos/jkb/secrets` sits inside a
# declared region and is still exfiltration. Nor can the source be checked from in here — on
# Docker Desktop for macOS /proc/self/mountinfo reports the path inside the VM, not the host path,
# which is why lib.sh's `dc_mount_sources` is used only by check-config.sh, on the host, where the
# sources are literal strings in the JSON.
#
# So the exception is NAMED rather than inferred, and it is bounded two ways. It only ADDS to the
# derived set, so it can never switch a check off; and it is refused unless the value is a strict
# descendant of a target container.json declares AS A BIND — not a volume, which reaches no
# host filesystem and is therefore a region nobody reviewed sources for — so `--declare /host`,
# `--declare /var/run/docker.sock` and `--declare /home/vscode/.claude/settings.json` — the exact
# mutations mutate-verify.sh exists to catch — cannot be waved through by it. The count is printed
# in the ok line below, because an override nobody can see is indistinguishable from a rule that
# does not exist (D38).
DECLARED_EXTRA=()
SELF_TEST=no
while [ $# -gt 0 ]; do
    case "$1" in
        --declare)   shift; [ $# -gt 0 ] || { echo "verify.sh: --declare needs a mount point" >&2; exit 2; }
                     DECLARED_EXTRA+=("$1"); shift ;;
        --declare=*) DECLARED_EXTRA+=("${1#--declare=}"); shift ;;
        --self-test) SELF_TEST=yes; shift ;;
        *)           echo "usage: verify.sh [--declare <mount-point>]... | --self-test" >&2; exit 2 ;;
    esac
done

# What every container has regardless of configuration. Anything outside this and EXPECTED is
# something a human added to container.json and must be looked at.
#
# Anchored at a component boundary — `(/|$)` — not as bare prefixes. `^/dev` also matched
# `/devtools`, `^/proc` matched `/procdata` and `^/sys` matched `/sysroot`, so a host mount at any
# of those was silently dropped from the set this check calls exhaustive. A list of exclusions
# that quietly grows is the shape this assertion exists to avoid having.
#
# `/vscode` is the one entry here the CONTAINER RUNTIME does not own: VS Code's remote launcher
# mounts a named volume there to hold the server, unpacks it, and symlinks ~/.vscode-server/bin at
# it. It comes from the launcher's own docker flags, so it is expressible neither in
# container.json (which would be a false claim: we do not create it, and under `run.sh` or a plain
# docker run it is simply absent) nor as `--declare` (refused for anything not nested inside a
# declared bind). Without this entry the container failed outright on `UNDECLARED mounts:
# /vscode`, which is why the supported path was the one path nothing had exercised.
#
# It is kept now that the container is started by `run.sh` and ATTACHED to rather than created by
# Dev Containers, because whether a given VS Code version stages its server through that volume is
# the launcher's business and not something this file should have an opinion about. An exclusion
# for a mount that never appears costs nothing; its absence costs a container that cannot start.
#
# Anchored `^/vscode$`, deliberately not `(/|$)`: only the mount point itself is the launcher's.
# A bind at /vscode/anything is somebody putting a host path inside it, and must still fail.
# The cost, stated rather than hidden: from in here a volume and a bind are indistinguishable, so
# this one path is a spot where a host bind would pass. Bounded to one path, and it is not the
# threat this check is for — a careless line in container.json is, and that is still covered.
RUNTIME_OWNED='^/$|^/proc(/|$)|^/sys(/|$)|^/dev(/|$)|^/etc/hosts$|^/etc/hostname$|^/etc/resolv\.conf$|^/run/\.containerenv$|^/var/run/secrets(/|$)|^/vscode$'

# Which declared extension ids are absent from a `code-server --list-extensions` listing.
#
# Pure, and separated from the call for one reason: in EVERY harness this repo has there is no VS
# Code server — `run.sh`, a plain docker run and mutate-verify.sh all build a correct
# container with no VS Code in it — so the only arm of assertion 7 that can run there is the skip.
# Left inline, its FAIL arm would be unreachable code wearing the costume of a guard, in a change
# whose entire subject is a check that could not fire.
#
# Case-insensitive: the marketplace treats extension ids that way, and `--list-extensions` prints
# the publisher's own casing rather than the casing container.json happens to use.
missing_extensions() { # missing_extensions <declared, one per line> <installed, one per line>
    local declared="$1" installed="$2" ext id out=""
    while read -r ext; do
        [ -n "$ext" ] || continue
        id="${ext%@*}"
        grep -qiFx "$id" <<<"$installed" || out="$out $id"
    done <<<"$declared"
    printf '%s' "$out"
}

# WHICH LINKER PRODUCED A BINARY, from the probe build's exit code and `readelf -p .comment`.
# Pure for assertion 9's sake: its `other` arm is the one a correctly built container never
# reaches, so only --self-test can show it firing. lld stamps `Linker: LLD <ver>`, and Ubuntu's
# build `Linker: Ubuntu LLD <ver>`; GNU ld writes no Linker line at all, so its absence is `other`.
linker_verdict() { # linker_verdict <build rc> <.comment text> -> lld | other | unbuilt
    [ "$1" -eq 0 ] || { echo unbuilt; return; }
    # `LLD` as a whole word after `Linker:` — `(.* )?` makes the preceding character a space.
    if grep -qE 'Linker:(.* )?LLD ' <<<"$2"; then
        echo lld
    else
        echo other
    fi
}

# WHAT AN ORPHAN'S FATE MEANS. Pure, taking its observations as arguments, for the reason
# settle_step is (D52.4): the arm that matters most here is the one no healthy container can
# reach, and a decision reachable only by running a container is a decision nothing in the gate
# checks. Gathering the observations needs /proc; judging them does not.
#
# THE PROPERTY IS MEASURED, NOT THE NAME. `--init` makes PID 1 `docker-init`, which IS tini and
# DOES reap, so "PID 1 is /usr/bin/tini" would fail a correct container; and "PID 1 is not sleep"
# would pass any non-reaping program that is not sleep. What leaked was that PID 1 did not wait()
# on what it adopted, so that is what is asked. A zombie is removed from /proc by nothing but a
# wait, so `reaped` cannot be produced by a PID 1 that does not reap: no false pass exists.
#
# Everything that is not an observation of reaping is its own verdict and none of them is `ok` --
# an unobtainable measurement must never be spelled as a definite answer.
# /proc/<pid>/stat, split at the LAST ") ". comm is arbitrary — it can contain spaces and
# parentheses — so splitting at the first is wrong for any process that chooses to be awkward.
#
# starttime (field 22 overall, position 20 after the comm) is what gives the orphan an IDENTITY.
# Gating on comm being `(sleep)` would defeat pid recycling, but it also fails for the window
# between fork() and execve() when the child's comm is still `bash` — so a healthy container would
# report `vanished`. Identity by construction plus starttime removes the window instead of sizing
# it: the pid is our own child, forked milliseconds ago; a DIFFERENT starttime on it later means
# the pid was recycled, which can only happen after the original was reaped.
proc_stat_fields() { # proc_stat_fields <stat line> -> sets PS_STATE PS_PPID PS_START; 1 if short
    local rest
    rest="${1##*) }"
    # Deliberate word splitting: every field after the comm is a single token.
    # shellcheck disable=SC2086
    set -- $rest
    [ "$#" -ge 20 ] || return 1
    PS_STATE="$1"; PS_PPID="$2"; PS_START="${20}"
}

# AS FEW FORKS AS THE MEASUREMENT CAN BE MADE WITH -- not none, and the comment used to say none.
# `mktemp`, the subshell, the orphan itself and the two `sleep`s all fork; what went is the
# previous version's poll, which read through `$( )` sixty times with `sleep 0.1` for up to ~120
# forks inside a probe whose own premise is that fork may be failing at the --pids-limit. Every
# one of the remaining forks fails into `fork-failed`, which is a refusal, so the count is a cost
# rather than a correctness argument. Worse, it spelled four different unobtainable observations (process gone, fork
# failed, /proc unreadable, a line too short to parse) as `gone`, which reaper_verdict reads as
# `reaped`: the PASS direction. So a container near the limit could be leaking and be certified.
#
# This sets globals and returns three ways instead: 0 present, 1 GONE, 2 UNREADABLE. `gone` is
# claimed only when the process directory is observably absent -- an absence is proof only where
# the place it would be is visible, which is the archive sweep's rule one level down. A read that
# fails with the directory still there establishes nothing and must not pass.
# ONE SPELLING, AND NOT AN ENVIRONMENT OVERRIDE. This used to read `${JKB_PROC:-/proc}` under a
# comment claiming `--self-test` drove every arm below through it. It did not: the self-test exits
# ~60 lines above the gathering block, so the variable was never a test seam at runtime -- only a
# live override that could point the one assertion this file exists for at a fabricated /proc. The
# self-test injects by assigning PROC directly, which is what it already did.
PROC=/proc

PS_STATE=""; PS_PPID=""; PS_START=""
pstat() { # pstat <pid> -> 0 present (sets PS_*) | 1 gone | 2 unreadable
    local l=""
    # NOT `if read`: read returns non-zero at EOF WITHOUT a trailing newline while still having
    # set the variable, so its exit code is not "did I get a line". The content is.
    # 2>/dev/null FIRST: redirections are processed left to right, so with the input redirect
    # first the shell reports "No such file or directory" on the REAL stderr before stderr is
    # suppressed. An absent stat file is this function's ordinary GONE answer — it happens on every
    # healthy run, the moment the orphan is reaped — so the wrong order printed a scary line under
    # a passing check, which is how people learn to ignore warnings.
    IFS= read -r l 2>/dev/null <"$PROC/$1/stat"
    if [ -n "$l" ]; then
        proc_stat_fields "$l" || return 2
        return 0
    fi
    # `gone` is claimed ONLY where the place it would be is observably absent.
    [ -d "$PROC/$1" ] && return 2
    return 1
}

# WHOSE NAMESPACES IS THIS /proc AND THIS MOUNT TABLE FROM? Every assertion in this file is about
# THE CONTAINER, and two of them -- the mount boundary and PID 1 reaping -- read /proc/self/mountinfo
# and /proc/1. Claude Code's sandbox wraps a Bash tool call in `bwrap --new-session --die-with-parent
# --unshare-net --bind / / --dev /dev --unshare-pid --unshare-user --cap-drop ALL --proc /proc`
# (bwrap-probe.sh records the invocation). `--proc /proc` mounts a FRESH procfs, so inside it
# /proc/1 is bwrap's init and mountinfo is bwrap's table -- and bwrap's init reaps unconditionally,
# so the reaping assertion PASSES on a container that does not reap. Measured, and reproduced
# against the pre-refusal commit (README.md).
#
# THE QUESTION IS ASKED OF THE KERNEL, NOT INFERRED FROM PROCESS TOPOLOGY. `/proc/self/ns/pid` and
# `/proc/self/ns/mnt` resolve to nsfs inodes that ARE those namespaces' identities; entrypoint.sh
# records the container's own pair immediately before handing over, and this compares. Equality is
# namespace identity by definition, so there is no polarity to get backwards and no premise about
# who started whom.
#
# TWO EARLIER DISCRIMINATORS INFERRED, AND BOTH WERE WRONG -- recorded because the next reader will
# reach for one of them:
#   * A PPID WALK ("PID 1 is an ancestor => nested"). True for `docker exec`, whose parent is
#     outside the namespace and reads as ppid 0; FALSE for the container's own main command, which
#     is a direct child of PID 1. mutate-verify.sh runs verify.sh exactly that way, so the walk
#     refused its control and all sixteen mutations, and CI with them. It also refuses on any
#     ordinary Linux host, where systemd is an ancestor of every shell.
#   * PID 1's STARTTIME, compared against a recorded one. Sound on the pid axis (starttime survives
#     exec, so entrypoint.sh's and tini's are the same), and BLIND on the mount axis: a sandbox that
#     mounts a fresh /proc WITHOUT unsharing pid leaves /proc/1 as the real tini -- starttime
#     matches, the gate opens -- while mountinfo is still the sandbox's. A pid-only test guarding a
#     mount-table assertion is the same mistake one axis over, which is why BOTH ids are recorded.
#
# Pure, taking its four observations as arguments, for the reason settle_step and reaper_verdict are:
# the arm that matters most is the one no healthy container can reach.
ns_verdict() { # ns_verdict <recorded-pid> <recorded-mnt> <observed-pid> <observed-mnt>
    # THE OBSERVATION IS TESTED FIRST, AND THE ORDER IS THE WHOLE OF IT. Both reads are forks --
    # `readlink` for the observation, `cat` for the record -- so a container that cannot fork
    # returns EMPTY FOR BOTH, and whichever test runs first decides what such a container is told.
    # That is not a corner case: it is the measured end state of the leak the reaping assertion
    # below exists to name, ~4083 of 4096 pids spent on zombies (README.md).
    #
    # Asked record-first, it answered `no-marker` and sent the operator to rebuild the image, while
    # this arm's own comment claimed -- in so many words -- that a pid-exhausted container lands
    # HERE, and its `docker stats` remedy was unreachable. A comment asserting what the code beside
    # it does not do, in the file whose subject is guards that cannot fire. `reaper_verdict` below
    # has always had this precedence right, which is what makes the disagreement a defect rather
    # than a choice.
    #
    # It is also right on its own terms: whether our own namespaces are readable is a fact about
    # THIS process, and it dominates whatever a file on disk says. A record can only be interpreted
    # by something that knows what it is holding.
    { [ -n "$3" ] && [ -n "$4" ]; } || { printf 'unreadable'; return; }
    # Absence of the record is not evidence of anything. entrypoint.sh deletes the marker on entry
    # and writes it only on reaching the handover, so absence means this container did not start
    # through entrypoint.sh (`--entrypoint bash`) or did not finish starting -- never "it matches".
    # Reached only once the observation IS readable, which is the ordinary Linux host case: /proc
    # is there, /run/jkb/ns is not, and "no marker" is the honest answer.
    { [ -n "$1" ] && [ -n "$2" ]; } || { printf 'no-marker'; return; }
    { [ "$1" = "$3" ] && [ "$2" = "$4" ]; } || { printf 'nested'; return; }
    printf 'ours'
}

# WHETHER A DENY RULE SWALLOWS AUTO-MEMORY -- a pure function, because the two halves it compares
# are decided in different files by people solving different problems, and nothing else looks at
# both. `link-claude-memory.sh` MUST put the link at ~/.claude/projects/<slug>/memory: that is
# where Claude Code reads memory from, it is not negotiable, and the block further down this file
# treats "not linked" as FATAL. The pressure on that same tree comes from the other side: keeping
# one session out of another's transcripts, which is deny-transcripts.sh's job now and was a deny
# rule's before it. Any rule someone writes to cover transcripts covers memory as well, and
# NOTHING SAYS SO: memory does not error when it is denied, it
# goes quiet -- MEMORY.md simply stops arriving in context, which reads like an agent that forgot
# rather than like a broken container.
#
# THE SHAPES ARE ONE CHARACTER APART, which is the whole reason this is checked and not reasoned
# about. `projects/**/*.jsonl` cannot match `<slug>/memory/MEMORY.md` -- it must end in .jsonl.
# `projects/**` matches it. The second form is the one that keeps the sandbox argv O(1) (see
# check-config.sh and the README section on the deny list), so the pressure to write it is real
# and will recur.
#
# Bash's `case` lets `*` cross `/`, so `**` and `*` behave the same here, which over-reports rather
# than misses. What it does NOT model is spelling, and it once missed for exactly that reason: the
# claim here used to be "never miss one", and `Read(~/.claude/projects/)` (trailing slash) missed
# until the shared reader learned to canonicalise. Spellings it knows: `~/`, `//`, a single leading
# `/` (relative to the settings file), trailing and repeated slashes. A cwd-relative rule cannot be
# resolved statically and matches nothing absolute.
#
# A RULE COVERS ITS SUBTREE, which is Claude Code's semantics and not bash's -- hence `$pat/*` beside
# `$pat`. This matched the bare pattern only, so `Read(~/.claude/projects)` -- an exact-path rule
# added as "the belt to the hook's brace" on the theory that naming a directory names only the
# directory -- read as clear. Measured in the rebuilt container on 2026-09-30, it is not: a Read of
# <slug>/memory/MEMORY.md came back "File is in a directory that is denied by your permission
# settings" while the hook in front of it had ALLOWED the same path. The guard shared the exact
# wrong belief it existed to catch, which is the one way a guard cannot fail.
# THE ONE DENY-RULE READER, loaded from sweep-transcripts.sh by name (it is this file's sibling,
# which the transcript-budget check below already relies on). This used to match with its own `case`
# and parse rules with its own jq+sed, which missed Claude Code's `//path` spelling exactly as
# check-config.sh's copy did -- the same defect in two places, needing two fixes. One definition now.
# EVERY posture_* FUNCTION, by one pattern -- not a hand-kept list of names. The list form missed
# posture_canon when posture_rule_path began calling it: posture_rule_path then printed nothing, an
# empty pattern "covered" everything, and every rule read as swallowing auto-memory. Loud that time;
# the same miss elsewhere could be quiet. The `declare -F` guard below names what this file USES.
eval "$(sed -n '/^posture_[a-z_]*() {/,/^}/p' "$(dirname "$0")/sweep-transcripts.sh")"
memory_shadow() { # memory_shadow <memory path> <deny paths, one per line> -> clear|shadowed:<pattern>
    local mem="$1" pat
    while IFS= read -r pat; do
        [ -n "$pat" ] || continue
        posture_rule_covers "$pat" "$mem" && { printf 'shadowed:%s\n' "$pat"; return; }
    done <<<"$2"
    printf 'clear\n'
}

# What is wrong with the container kit's mirror, one clause per problem, or nothing. A FUNCTION so
# --self-test drives every arm: mutate-verify.sh runs against a bare image with no mirror, where only
# the "not started by run.sh" note is reachable (review round 10). <root-uid> is the uid that must own
# it -- 0, and the self-test passes its own; <self-kit> is the kit this verify.sh runs from, and
# <launched> is non-empty when run.sh started it, which is when it must be the mirror.
kit_mirror_problems() { # kit_mirror_problems <dir> <root-uid> <marker> <self-kit> <launched>
    local d="$1" p out=""
    if [ ! -d "$d" ]; then
        printf '%s does not exist -- run.sh mirrors it in on every start;' "$d"; return
    fi
    [ -L "$d" ] && out="$out it is a symlink;"
    [ "$(stat -c %u "$d" 2>/dev/null || stat -f %u "$d" 2>/dev/null)" = "$2" ] || out="$out it is not owned by uid $2;"
    [ -f "$d/$3" ] || out="$out it carries no $3;"
    for p in "$d" "$d/.container" "$d/.container/verify.sh" "$d/.container/lib.sh" "$d/scripts"; do
        [ -w "$p" ] && out="$out $p is writable by $(id -un);"
    done
    [ -n "$5" ] && [ "$4" != "$d" ] && out="$out this verify.sh runs from $4, not from the mirror;"
    printf '%s' "$out"
}

reaper_verdict() { # reaper_verdict <pid1-argv> <orphan-pid> <adopted-by-pid> <final-state>
    [ -n "$1" ] || { printf 'pid1-unreadable'; return; }
    # A container at its --pids-limit fails exactly here -- which is the SYMPTOM of a PID 1 that
    # does not reap, so this arm is not noise on the machine this assertion exists for.
    [ -n "$2" ] || { printf 'fork-failed'; return; }
    [ -n "$3" ] || { printf 'vanished'; return; }
    [ "$3" = 1 ] || { printf 'not-adopted'; return; }
    case "$4" in
        gone)             printf 'reaped' ;;
        Z)                printf 'not-reaped' ;;
        proc-unreadable)  printf 'proc-unreadable' ;;
        unreadable)       printf 'orphan-unreadable' ;;
        *)                printf 'never-exited' ;;
    esac
}
# THE RUN-REQUEST FORWARDER, gathered: how many processes in $PROC are `<bin> exec forward`, and how
# many of those descend from PID 1 -- the entrypoint's supervise loop is forked before the handover, so
# its forwarder is a grandchild of the reaper; one started by hand from `docker exec` has a parent
# outside the namespace (ppid 0) and does not. Builtins only (`read`), no forks, and it reads $PROC so
# --self-test can hand it a fabricated tree. Sets FW_RUNNING and FW_ROOTED.
# The land runner (`<bin> exec land-runner`) is gathered the same way, naming its verb.
forwarder_count() { # forwarder_count <bin> [verb, default forward]
    local d argv w p n
    FW_RUNNING=0; FW_ROOTED=0
    for d in "$PROC"/[0-9]*; do
        [ -r "$d/cmdline" ] || continue
        argv=""
        while IFS= read -r -d '' w; do argv="$argv$w "; done 2>/dev/null <"$d/cmdline"
        [ "$argv" = "$1 exec ${2:-forward} " ] || continue
        FW_RUNNING=$((FW_RUNNING+1))
        p="${d##*/}"; n=0
        while [ "$p" != 1 ] && [ "$n" -lt 64 ] && pstat "$p"; do p="$PS_PPID"; n=$((n+1)); done
        [ "$p" = 1 ] && FW_ROOTED=$((FW_ROOTED+1))
    done
}
# ...judged: <pinned yes|no> <running> <rooted> -> one word. Pure, so --self-test reaches every arm.
#   unpinned  setup has not pinned the binary yet: the loop is waiting for it, and nothing is wrong
#   ours      exactly one, under PID 1
#   none      pinned, and no forwarder runs: results wait for each session's next event
#   many      more than one: the lock should have stopped the second
#   unrooted  one runs, but not under PID 1 -- started by hand, not supervised
forwarder_verdict() { # forwarder_verdict <pinned> <running> <rooted>
    [ "$1" = yes ] || { printf 'unpinned'; return; }
    case "$2" in
        0) printf 'none' ;;
        1) if [ "$3" = 1 ]; then printf 'ours'; else printf 'unrooted'; fi ;;
        *) printf 'many' ;;
    esac
}
# The landing jail and the container credential, judged: <readable outside the jail yes|no> <what
# `exec land-runner --jail-check` printed> -> one word. Pure, so --self-test reaches every arm.
#   hidden    the credential is readable here, and a process in the jail could read neither it nor a
#             file in the home directory outside what the jail binds back
#   exposed   a process in the jail read the credential
#   home-shown it read the home-directory file: the jail is not the allowlist it must be
#   no-jail   the jail did not start (its control read failed): the runner refuses every landing
#   untested  the credential is not readable here, so a refusal inside the jail proves nothing
#   unknown   anything else
jail_verdict() { # jail_verdict <readable-outside> <check-word>
    [ "$1" = yes ] || { printf 'untested'; return; }
    case "$2" in
        unreadable)    printf 'hidden' ;;
        readable)      printf 'exposed' ;;
        home-readable) printf 'home-shown' ;;
        no-jail)       printf 'no-jail' ;;
        *)             printf 'unknown' ;;
    esac
}
# One login file's state, for assertion 3c: <link> <file in the state volume> -> one word.
#   linked     a link to the volume file (it may still dangle: nobody has logged in yet)
#   pending    a regular file: a login or refresh replaced the link, and run.sh has not yet moved it
#   elsewhere  a link to anywhere else
#   notfile    exists but is neither (a directory): dc_persist_login refuses it
#   missing    nothing there at all: setup never linked it
# A function rather than inline so that --self-test reaches every arm; no container harness can
# produce most of them on purpose.
login_link_state() { # login_link_state <link> <want>
    if [ -L "$1" ]; then
        if [ "$(readlink "$1")" = "$2" ]; then printf 'linked'; else printf 'elsewhere'; fi
    elif [ -f "$1" ]; then printf 'pending'
    elif [ -e "$1" ]; then printf 'notfile'
    else printf 'missing'
    fi
}
# Where git in here looks for hooks, for assertion 3e. Pure over the facts the caller gathers, so
# --self-test reaches every arm:
#   <read>      set | unset | unreadable: what lib.sh's dc_global_hooks_path answered
#   <raw>       the value as stored;  <expanded> git's own expansion of it ("" if it has none)
#   <mount>     bind | volume | none: lib.sh's dc_hooks_mount_verdict for the expanded path
#   <root-uid>  the uid that must own the mirror (0; the self-test passes its own)
# ->
#   unset       no global value: each repository's own .git/hooks runs
#   unreadable  git could not read the global config at all
#   empty       set to "": git reads that as "/", and runs no hooks from there
#   in-repo     relative: git resolves it inside each repository, which is mounted too
#   shared      inside a bind: the host's own directory, live. Nothing is copied, nothing is wrong
#               with it, and it is writable wherever that bind is
#   in-volume   inside one of the container's volumes: not the host's hooks, and never mirrored
#   unexpandable git cannot expand it in here (~user, with no such user)
#   missing     nothing there: git runs NO hooks, silently (the defect this exists for)
#   unmarked    a directory run.sh did not make (no marker, or a symlink)
#   not-root    carries the marker but is not owned by root: a marker can be written by anyone who
#               can write the directory, so this is a forgery or a copy that lost its owner
#   writable    the mirror, but writable from here
#   mirrored    the host's hooks, copied in by run.sh, owned by root and read-only here
hooks_dir_state() { # hooks_dir_state <read> <raw> <expanded> <mount> <root-uid>
    case "$1" in unset) printf 'unset'; return ;; set) ;; *) printf 'unreadable'; return ;; esac
    case "$2" in
        "")       printf 'empty'; return ;;
        /*|"~"*)  ;;   # ~user too: git expands it or fails, and either way the arms below answer
        *)        printf 'in-repo'; return ;;
    esac
    case "$4" in bind) printf 'shared'; return ;; volume) printf 'in-volume'; return ;; esac
    if [ -z "$3" ]; then printf 'unexpandable'
    elif [ ! -d "$3" ]; then printf 'missing'
    elif [ -L "$3" ] || [ ! -e "$3/$DC_HOOKS_MIRROR_MARKER" ]; then printf 'unmarked'
    elif [ "$(stat -c %u "$3" 2>/dev/null || stat -f %u "$3")" != "$5" ]; then printf 'not-root'
    elif [ -w "$3" ]; then printf 'writable'
    else printf 'mirrored'
    fi
}
# What git in here uses, against what run.sh recorded APPLYING, for assertion 3e. run.sh sets
# core.hooksPath in ~/.config/git/config on every start, and the record says to what (<applied>);
# VS Code's copy of ~/.gitconfig names the same thing while it is current, and wins when present.
#   <host-state> none | unset | unreadable | value (lib.sh's dc_read_host_record)
#   <applied>    what run.sh set (`-` when it set nothing)
#   <read> <raw> what git in here answered (set | unset | unreadable) and its raw value
#   <actual>     git's expansion in here, trailing slashes dropped
# An absolute <applied> is compared with <actual> (the copy may spell the same place ~/...); any
# other value is compared raw. Round 5 found a relative host value applied as nothing, and this
# function reading "nothing expected" as agreement.
# ->
#   none         nothing to compare against (no record from this start, the host could not read,
#                or its value means nothing in here)
#   agree        git in here uses what run.sh applied
#   not-applied  run.sh applied a value and git in here reads NONE. A FAILURE whose remedy is
#                always open: re-run run.sh.
#   apply-failed run.sh could not set the key at all (round 6: a leftover config.lock). A FAILURE:
#                git in here may run no hooks, and before this word it read as "the host sets none".
#   stale        the host sets none, and git in here still reads one: VS Code's copy predates that
#   diverged     git in here reads something else: VS Code's copy predates a change on the host
# `stale` and `diverged` run hooks the host ran until recently and heal without a restart, so they
# are reported, not failed: a failure would make `run.sh --open` refuse the window you fix them in.
# Rounds 3 and 4 found the states before these (`awaiting`, `not-seen`) failing on every fresh
# container and on a copy that merely predated a host edit, each with a remedy run.sh --open refused.
hooks_host_compare() { # hooks_host_compare <host-state> <applied> <read> <raw> <actual>
    case "$1" in none|unreadable) printf 'none'; return ;; esac
    case "$3" in set|unset) ;; *) printf 'none'; return ;; esac
    if [ "$1" = unset ]; then
        if [ "$3" = unset ]; then printf 'agree'; else printf 'stale'; fi
        return
    fi
    case "$2" in -|kept) printf 'none'; return ;; failed) printf 'apply-failed'; return ;; esac
    [ "$3" = set ] || { printf 'not-applied'; return; }
    case "$2" in
        /*) [ "$5" = "$2" ] && printf 'agree' || printf 'diverged' ;;
        *)  [ "$4" = "$2" ] && printf 'agree' || printf 'diverged' ;;
    esac
}
# hooks_record_verdict <record> <start marker> <read> <raw> <actual> -- the record read and the
# comparison together, as 3e uses them: prints <verdict> <host> <origin> <mirror> <applied>,
# separated by 0x1f (lib.sh's dc_read_host_record says why not tabs). ONE function, so --self-test
# drives the whole path from a real record file to a verdict: round 6 found the live glue (the field
# order of the read, the variable names) exercised by nothing, since no test container starts
# through run.sh and so none has a record.
hooks_record_verdict() { # hooks_record_verdict <record> <marker> <read> <raw> <actual>
    local state host origin mirror applied
    IFS="$(printf '\037')" read -r state host origin mirror applied <<REC
$(dc_read_host_record "$1" "$2")
REC
    printf '%s\037%s\037%s\037%s\037%s\n' \
        "$(hooks_host_compare "$state" "$applied" "$3" "$4" "$5")" "$host" "$origin" "$mirror" "$applied"
}
# identity_record_verdict <record> <start marker> <author ident> <committer ident> -- assertion 3h's
# decision: run.sh's git-identity record (lib.sh's dc_apply_git_identity writes it) against the
# identity git in here would put on a commit. The idents are `git var GIT_AUTHOR_IDENT` and
# `GIT_COMMITTER_IDENT` with the timestamp dropped, `Name <email>`, or empty when git refuses (no
# identity and user.useConfigOnly). Prints <verdict> and <detail>, separated by 0x1f:
#   ok          state=set, and both idents are the kit's
#   mismatch    state=set, and one differs; <detail> lists which, e.g. `author email,committer name`
#   failed      run.sh could not apply it (a leftover config.lock)
#   invalid     the kit's file is not a valid identity
#   unreadable  the kit's file could not be read
#   unset       no kit identity is configured (a note, not a failure)
#   stale       the record predates this start (a start that bypassed run.sh)
#   missing     there is no record
# The record counts only if it is newer than the start marker, the /run/jkb/ns rule the hooks record
# follows. A FUNCTION, defined above the self-test, so --self-test drives it from real record files.
identity_record_verdict() { # identity_record_verdict <record> <marker> <author ident> <committer ident>
    local rec="$1" marker="$2" state applied kname kemail detail="" who ident
    if [ ! -f "$rec" ]; then printf 'missing\037\n'; return 0; fi
    if [ -e "$marker" ] && [ ! "$rec" -nt "$marker" ]; then printf 'stale\037\n'; return 0; fi
    state="$(sed -n 's/^state=//p' "$rec" | head -1)"
    applied="$(sed -n 's/^applied=//p' "$rec" | head -1)"
    if [ "$applied" = failed ]; then printf 'failed\037\n'; return 0; fi
    case "$state" in
        set) ;;
        invalid|unreadable|unset) printf '%s\037\n' "$state"; return 0 ;;
        *) printf 'missing\037\n'; return 0 ;;
    esac
    kname="$(sed -n 's/^name=//p' "$rec" | head -1)"
    kemail="$(sed -n 's/^email=//p' "$rec" | head -1)"
    for who in author committer; do
        if [ "$who" = author ]; then ident="$3"; else ident="$4"; fi
        case "$ident" in
            *" <"*">") ;;
            *) detail="$detail${detail:+,}$who name,$who email"; continue ;;
        esac
        [ "${ident% <*}" = "$kname" ] || detail="$detail${detail:+,}$who name"
        ident="${ident##* <}"
        [ "${ident%>}" = "$kemail" ] || detail="$detail${detail:+,}$who email"
    done
    if [ -z "$detail" ]; then printf 'ok\037\n'; else printf 'mismatch\037%s\n' "$detail"; fi
}
# --self-test: the exclusion list, exercised with no container. Run by ./scripts/check.sh.
#
# It is the one part of the mount boundary that widens by a TYPO rather than by an edit anyone
# reviews: every entry is an exclusion, so a pattern matching more than it names silently stops
# the exhaustive check from being exhaustive, and the assertion still prints `ok`. That is not
# hypothetical — the `^/dev` / `/devtools` class above is the same file's own history.
# mutate-verify.sh would catch it, but mutate-verify.sh needs a Docker host and is not in the
# gate. This is, and it costs nothing.
# DEFINED ABOVE THE SELF-TEST, which exits before anything below it is read. Bash resolves a
# function at call time, so a use above its definition is not an error but an EMPTY result --
# and the rows would have passed nothing while printing five failures about a correct file.
# check-config.sh records making this exact mistake three times with one helper.
# WHICH VERDICT A SWEEP RUN DESERVES — a pure function of its exit code and its output, because
# this decision drives what `run.sh` SAYS (exit 3 changes the refusal's wording and its advice;
# it does NOT open a window — run.sh's `verify_rc -ne 0` gate refuses on any non-zero) and nothing
# executed it. Five arms, each a one-token flip away from the wrong container behaviour, and the
# static guards can only see that the arms exist. Defined before its caller and driven by
# `--self-test`, which needs no container.
sweep_verdict() { # sweep_verdict <rc> <output> -> unmeasured|healthy|beyond|over|unanswerable
    case "$2" in
        # A root that is not there was never measured; one that is there and EMPTY was — zero bytes,
        # and that is every freshly created container.
        *"does not exist"*) printf 'unmeasured\n'; return ;;
    esac
    [ "$1" -eq 0 ] && { printf 'healthy\n'; return; }
    case "$2" in
        # Beyond any sweep is a condition to act on, not a broken boundary: exit 3, not exit 1.
        *"cannot bring this tree under it"*) printf 'beyond\n'; return ;;
        # The sweep names E2BIG only when it is giving a BUDGET verdict. Anything else non-zero is
        # the sweep failing to answer at all — a containment refusal, a resolver failure with no
        # output, a syntax error — and reporting that as "over budget" asserts a pass that never ran.
        *"E2BIG"*) printf 'over\n'; return ;;
    esac
    printf 'unanswerable\n'
}

if [ "$SELF_TEST" = yes ]; then
    st_fail=0
    st() { # st <mount point> <owned|checked>
        if grep -Eq "$RUNTIME_OWNED" <<<"$1"; then got=owned; else got=checked; fi
        if [ "$got" = "$2" ]; then printf '  \033[32mok\033[0m   %-24s %s\n' "$1" "$2"
        else printf '  \033[31mFAIL\033[0m %-24s is %s, wanted %s\n' "$1" "$got" "$2"; st_fail=$((st_fail+1)); fi
    }
    echo "==> verify.sh self-test: RUNTIME_OWNED"
    for p in / /proc /proc/sys /sys /sys/fs/cgroup /dev /dev/shm /dev/pts \
             /etc/hosts /etc/hostname /etc/resolv.conf /run/.containerenv \
             /var/run/secrets /var/run/secrets/kubernetes.io /vscode; do
        st "$p" owned
    done
    # Every one of these is a real mount point somebody could add, and each is a near-miss for an
    # entry above. A regex that swallows one of them is a hole with no symptom.
    for p in /vscodex /vscode-evil /vscode/secrets /devtools /procdata /sysroot /etchosts \
             /etc/hostnamex /etc/resolv.conf.bak /run/containerenv /var/run/secretsx \
             /home/vscode/repos /home/vscode/.jkb /host; do
        st "$p" checked
    done

    echo "==> verify.sh self-test: the container kit's mirror"
    km="$(mktemp -d)"; mkdir -p "$km/kit/.container" "$km/kit/scripts"
    : >"$km/kit/.container/verify.sh"; : >"$km/kit/.container/lib.sh"; : >"$km/kit/.jkb-host-mirror"
    kmu="$(id -u)"
    kmr() { # kmr <label> <got> <want: "" for clean, or a fragment>
        if { [ -z "$3" ] && [ -z "$2" ]; } || { [ -n "$3" ] && [ "${2#*"$3"}" != "$2" ]; }; then
            printf '  \033[32mok\033[0m   %s\n' "$1"
        else printf '  \033[31mFAIL\033[0m %s\n         got: [%s]\n' "$1" "$2"; st_fail=$((st_fail+1)); fi
    }
    kmr "a writable mirror is refused" "$(kit_mirror_problems "$km/kit" "$kmu" .jkb-host-mirror "$km/kit" x)" "is writable by"
    chmod -R a-w "$km/kit"
    kmr "a root-owned, read-only, marked mirror that verify.sh runs from is clean" \
        "$(kit_mirror_problems "$km/kit" "$kmu" .jkb-host-mirror "$km/kit" x)" ""
    kmr "...owned by anyone else, it is refused" "$(kit_mirror_problems "$km/kit" 99999 .jkb-host-mirror "$km/kit" x)" "not owned by uid 99999"
    kmr "...without its marker, it is refused" "$(kit_mirror_problems "$km/kit" "$kmu" .no-such-marker "$km/kit" x)" "carries no .no-such-marker"
    kmr "...started by run.sh from somewhere else, it is refused" \
        "$(kit_mirror_problems "$km/kit" "$kmu" .jkb-host-mirror /home/vscode/repos/jkb x)" "not from the mirror"
    kmr "...but run by hand from a checkout, where it is" \
        "$(kit_mirror_problems "$km/kit" "$kmu" .jkb-host-mirror /home/vscode/repos/jkb "")" ""
    kmr "a missing mirror is named" "$(kit_mirror_problems "$km/none" "$kmu" .jkb-host-mirror "$km/kit" x)" "does not exist"
    chmod -R u+w "$km"; rm -rf "$km"

    echo "==> verify.sh self-test: a settings env that replaces the container's own"
    se="$(mktemp -d)"
    printf '%s\n' '{"env":{"PATH":"/Users/me/.cargo/bin:/usr/bin","FOO":"1"}}' >"$se/a.json"
    printf '%s\n' '{"env":{"FOO":"1"},"permissions":{}}' >"$se/b.json"
    printf '%s\n' 'not json {' >"$se/c.json"
    se_got="$(. "$(dirname "$0")/lib.sh" && settings_env_shadows "$(printf 'PATH\nJKB_REMOTE\n')" "$se/a.json" "$se/b.json" "$se/c.json" "$se/missing.json")"
    if [ "$se_got" = "$se/a.json	PATH" ]; then printf '  \033[32mok\033[0m   %s\n' "a settings env.PATH is named with its file; other keys, other files, unparseable and missing files are not"
    else printf '  \033[31mFAIL\033[0m settings_env_shadows\n         got: [%s]\n' "$se_got"; st_fail=$((st_fail+1)); fi
    se_names="$(. "$(dirname "$0")/lib.sh" && dc_protected_env "$(dirname "$0")/Dockerfile" "$(dirname "$0")/container.json")"
    if grep -qx PATH <<<"$se_names" && grep -qx JKB_REMOTE <<<"$se_names" && grep -qx JKB_NS_MARKER <<<"$se_names" \
       && grep -qx HOME <<<"$se_names" && grep -qx TMPDIR <<<"$se_names" && grep -qx CLAUDE_CONFIG_DIR <<<"$se_names" && grep -qx CLAUDE_PROJECT_DIR <<<"$se_names"; then
        printf '  \033[32mok\033[0m   %s\n' "the protected names come from the Dockerfile's ENV and containerEnv (PATH, JKB_NS_MARKER, JKB_REMOTE among them), plus the floor the hook reads: HOME, TMPDIR, CLAUDE_CONFIG_DIR, CLAUDE_PROJECT_DIR"
    else printf '  \033[31mFAIL\033[0m dc_protected_env derived [%s]\n' "$(tr '\n' ' ' <<<"$se_names")"; st_fail=$((st_fail+1)); fi
    printf '{bad' > "$se/bad.json"
    if ! (. "$(dirname "$0")/lib.sh" && dc_protected_env "$(dirname "$0")/Dockerfile" "$se/bad.json") >/dev/null 2>&1 \
       && ! (. "$(dirname "$0")/lib.sh" && dc_protected_env "$(dirname "$0")/Dockerfile" "$se/missing.json") >/dev/null 2>&1; then
        printf '  \033[32mok\033[0m   %s\n' "dc_protected_env refuses a container.json that does not parse, and one that is missing"
    else printf '  \033[31mFAIL\033[0m dc_protected_env answered for an unparseable or missing container.json\n'; st_fail=$((st_fail+1)); fi
    rm -rf "$se"

    echo "==> verify.sh self-test: does a deny rule swallow auto-memory"
    # Literal inputs on both sides, so this needs no container and no Claude Code. The point of
    # the rows is the PAIR: the same memory path against the two rule shapes, one of which is the
    # shape the argv budget pushes everyone towards.
    MEMP=/home/vscode/.claude/projects/-home-vscode-repos-jkb/memory/MEMORY.md
    ms() { # ms <label> <memory path> <deny paths> <want prefix>
        got="$(memory_shadow "$2" "$3")"
        case "$got" in
            "$4"*) printf '  \033[32mok\033[0m   %s\n' "$1" ;;
            *) printf '  \033[31mFAIL\033[0m %s\n         got:  %s\n         want: %s...\n' "$1" "$got" "$4"; st_fail=$((st_fail+1)) ;;
        esac
    }
    ms "the .jsonl rule cannot reach memory — it must end in .jsonl" \
       "$MEMP" '/home/vscode/.claude/projects/**/*.jsonl' clear
    ms "the subtree rule DOES reach memory, which is the trap" \
       "$MEMP" '/home/vscode/.claude/projects/**' shadowed
    ms "...and it is caught whichever spelling of the tree is used" \
       "/home/vscode/.claude-state/projects/-home-vscode-repos-jkb/memory/MEMORY.md" \
       '/home/vscode/.claude-state/projects/**' shadowed
    # THE SHAPE THAT ACTUALLY SHIPPED AND BROKE: a bare directory, no wildcard at all. Claude Code
    # applies it to the whole subtree -- measured, not inferred: in the rebuilt container this
    # rule denied a Read of <slug>/memory/MEMORY.md that the hook had allowed. This row read
    # `clear` until the matcher learned `$pat/*`.
    ms "a bare directory rule covers its subtree, memory included" \
       "$MEMP" '/home/vscode/.claude/projects' shadowed
    ms "...but a bare rule on a SIBLING directory does not" \
       "$MEMP" '/home/vscode/.claude/projects-archive' clear
    # Claude Code's ABSOLUTE spelling is `//path`; the pattern is what the shared reader makes of the
    # RULE. Both old copies rewrote `~` and nothing else, so this exact rule read as clear.
    ms "a //absolute bare-directory rule covers memory too" \
       "$MEMP" "$(posture_rule_path 'Read(//home/vscode/.claude/projects)' /home/vscode /etc/claude-code)" shadowed
    ms "a rule about another tree leaves memory alone" \
       "$MEMP" '/home/vscode/repos/**/*.env' clear
    # REVIEW ROUND 8. A RELATIVE rule, resolved against its layer's base by the shared reader.
    ms "a project's relative rule climbing into the tree covers memory" "$MEMP" \
       "$(posture_rule_path 'Read(../../.claude/projects)' /home/vscode /home/vscode/repos/jkb/.claude \
           "$(posture_layer_base /home/vscode/repos/jkb/.claude/settings.local.json /etc/claude-code/managed-settings.json /home/vscode)")" shadowed
    # ...and only a project layer's: elsewhere a relative rule meets a session's cwd, a repo here, and
    # the arm passes no base (round 9), which is what these two rows hand the reader.
    ms "a user layer's relative rule, given no base, does not read as covering memory" "$MEMP" \
       "$(posture_rule_path 'Read(.claude/projects)' /home/vscode /home/vscode/.claude "")" clear
    ms "...nor does a user layer's Edit(**/*.md)" "$MEMP" \
       "$(posture_rule_path 'Edit(**/*.md)' /home/vscode /home/vscode/.claude "")" clear
    lk="$(CLAUDE_CONFIG_DIR='' posture_layer_kind /home/vscode/.claude/settings.json /etc/claude-code/managed-settings.json /home/vscode)"
    if [ "$lk" = user ]; then printf '  \033[32mok\033[0m   %s\n' "the arm's layer test reads user settings as a user layer, not a project"
    else printf '  \033[31mFAIL\033[0m the arm'"'"'s layer test read user settings as [%s]\n' "$lk"; st_fail=$((st_fail+1)); fi
    ms "...while Claude Code's documented ./.env example stays clear" "$MEMP" \
       "$(posture_rule_path 'Read(./.env)' /home/vscode /home/vscode/repos/jkb/.claude \
           "$(posture_layer_base /home/vscode/repos/jkb/.claude/settings.local.json /etc/claude-code/managed-settings.json /home/vscode)")" clear
    # The scan must read EVERY rule, not just the first: a shadowing rule added below a harmless
    # one is the realistic way this arrives.
    ms "a shadowing rule is found when it is not the first" "$MEMP" \
       '/home/vscode/.ssh
/home/vscode/repos/**/*.env
/home/vscode/.claude/projects/**' shadowed
    ms "no rules at all is clear, not an error" "$MEMP" "" clear

    echo "==> verify.sh self-test: the transcript-budget verdict"
    # THE DECISION run.sh READS. Both codes refuse a window — its gate tests `verify_rc -ne 0` — and what
    # exit 3 changes is WHICH REFUSAL the operator is given, which for the transcript floor is the
    # difference between a remedy that applies and three that do not. A one-token flip in
    # any arm changes what the container does — and until this existed the whole five-way chain was
    # executed by nothing, with the static guards able to see only that the arms were present.
    # Literal inputs, so no container and no Docker are needed.
    sv() { # sv <label> <rc> <output> <want>
        got="$(sweep_verdict "$2" "$3")"
        if [ "$got" = "$4" ]; then printf '  \033[32mok\033[0m   %s\n' "$1"
        else printf '  \033[31mFAIL\033[0m %s\n         got:  %s\n         want: %s\n' "$1" "$got" "$4"; st_fail=$((st_fail+1)); fi
    }
    sv "a tree under budget is healthy" 0 \
       "transcript sweep: 4100 deny bytes projected, budget 65536 — nothing to archive" healthy
    # An EMPTY root has been measured — zero bytes — and that is every fresh container. Failing it
    # reddens the happy path, and a gate that cries there is one people learn to skip.
    sv "an empty but existing tree is healthy, not unmeasured" 0 \
       "transcript sweep: no transcripts under /home/vscode/.claude/projects" healthy
    sv "a root that is not there was never measured" 0 \
       "transcript sweep: /x does not exist — nothing to sweep" unmeasured
    # ...and that beats the exit code, because the sweep exits 0 when it found nothing to look at.
    sv "...whatever the exit code says" 1 \
       "transcript sweep: /x does not exist — nothing to sweep" unmeasured
    sv "over budget is a budget verdict" 1 \
       "transcript sweep: 80092 deny bytes remain after this sweep, over the 65536 byte budget — Bash may still fail at spawn with E2BIG" over
    # BEYOND ANY SWEEP is exit 3, not exit 1: a condition to act on rather than a broken boundary.
    # It must win over the over-budget arm, since the sweep prints both lines in that state.
    sv "beyond any sweep outranks merely over budget" 1 \
       "transcript sweep: 90000 deny bytes are in files no sweep can remove right now — archiving every transcript cannot bring this tree under it
transcript sweep: 90000 deny bytes are projected and none of them can be archived, over the 65536 byte budget — Bash may still fail at spawn with E2BIG" beyond
    # Everything else non-zero is the sweep not answering at all. Reported as "over budget" it
    # asserted an archiving pass that never happened.
    sv "a containment refusal is not a budget verdict" 1 \
       "transcript sweep: archive /x is inside /y — each sweep would re-enumerate what the last one moved" unanswerable
    sv "a sweep that printed nothing is not a budget verdict" 1 "" unanswerable
    sv "a broken script is not a budget verdict" 2 \
       "/usr/bin/bash: line 9: syntax error near unexpected token" unanswerable

    # Assertion 7's judgement, whose FAIL arm no container harness can reach (see
    # missing_extensions). `st` compares strings, so these read as the mount cases do.
    echo "==> verify.sh self-test: missing_extensions"
    declared="$(printf 'rust-lang.rust-analyzer@0.3.3025\nanthropic.claude-code@2.1.250\n')"
    st2() { # st2 <label> <got> <want>
        if [ "$2" = "$3" ]; then printf '  \033[32mok\033[0m   %s\n' "$1"
        else printf '  \033[31mFAIL\033[0m %s\n         got:  [%s]\n         want: [%s]\n' "$1" "$2" "$3"; st_fail=$((st_fail+1)); fi
    }
    st2 "both installed is nothing missing" \
        "$(missing_extensions "$declared" "$(printf 'rust-lang.rust-analyzer\nanthropic.claude-code\n')")" ""
    st2 "the one this container exists for, absent, is named" \
        "$(missing_extensions "$declared" "rust-lang.rust-analyzer")" " anthropic.claude-code"
    st2 "an empty listing names every declared one" \
        "$(missing_extensions "$declared" "")" " rust-lang.rust-analyzer anthropic.claude-code"
    # The version suffix is ours, not the listing's: `--list-extensions` prints bare ids, so
    # comparing the pinned string would report every extension missing, always.
    st2 "the @version pin is stripped before comparing" \
        "$(missing_extensions "anthropic.claude-code@2.1.250" "anthropic.claude-code")" ""
    st2 "publisher casing does not decide the answer" \
        "$(missing_extensions "$declared" "$(printf 'rust-lang.rust-analyzer\nAnthropic.Claude-Code\n')")" ""
    # A DIFFERENT extension whose id contains this one must not satisfy it. The direction matters
    # and the first version of this case had it backwards — it asked whether a listing SHORTER
    # than the id matched, which no grep would have said yes to, so it passed with the anchoring
    # deleted. Caught by mutating the guard rather than by reading it.
    st2 "a longer id containing this one is not a match" \
        "$(missing_extensions "anthropic.claude-code@2.1.250" "anthropic.claude-code-preview")" " anthropic.claude-code"
    # The dot in an extension id is a literal. Unfixed, `anthropic.claude-code` is a pattern whose
    # `.` matches any character, so an unrelated id differing only there would read as installed.
    st2 "the dot in an id is literal, not a wildcard" \
        "$(missing_extensions "anthropic.claude-code@2.1.250" "anthropicXclaude-code")" " anthropic.claude-code"

    # THE STAT PARSER, against real-shaped lines. It splits at the LAST ") " because comm is
    # arbitrary; the pre-exec row is the one that matters, since gating on comm being `(sleep)`
    # would make a healthy container report `vanished` between fork() and execve().
    echo "==> verify.sh self-test: proc_stat_fields"
    st_line() { printf '%s (%s) %s 1 1 1 0 -1 4194304 1 0 0 0 0 0 0 0 20 0 1 0 %s 0 0\n' "$1" "$2" "$3" "$4"; }
    psf() { PS_STATE=; PS_PPID=; PS_START=; proc_stat_fields "$1" || return 1; printf '%s %s %s' "$PS_STATE" "$PS_PPID" "$PS_START"; }
    st2 "a sleeping orphan yields state, ppid and starttime" \
        "$(psf "$(st_line 42 sleep S 987654)")" "S 1 987654"
    st2 "a pre-exec child still named bash parses identically — no comm gate" \
        "$(psf "$(st_line 42 bash R 987654)")" "R 1 987654"
    st2 "a zombie is read as such" \
        "$(psf "$(st_line 42 sleep Z 987654)")" "Z 1 987654"
    st2 "a comm containing a space and a paren does not shift the fields" \
        "$(psf "$(st_line 42 'we (ird) name' S 987654)")" "S 1 987654"
    st2 "a truncated line is refused rather than answered from short fields" \
        "$(psf '42 (sleep) S 1 1' >/dev/null 2>&1; echo $?)" "1"

    # pstat's THREE-WAY RETURN, which is the whole of finding 2's fix: `gone` is claimed only where
    # the process directory is observably absent, and a read that fails with the directory still
    # there establishes nothing. Spelling those the same is what let a leaking container be
    # certified as reaping. /proc is injected, so all three are reachable on a host without one.
    echo "==> verify.sh self-test: pstat's three-way return"
    PROC="$(mktemp -d)"
    mkdir -p "$PROC/100" "$PROC/101" "$PROC/102"
    st_line 100 sleep S 555 > "$PROC/100/stat"
    printf '101 (sleep) S 1 1' > "$PROC/101/stat"          # too short to parse
    # 102 has a directory and no stat file at all.
    pstat 100; st2 "a readable stat is present (0)"            "$?" "0"
    st2 "...and its fields are set"                            "$PS_STATE $PS_PPID $PS_START" "S 1 555"
    pstat 101; st2 "an unparseable stat is UNREADABLE (2), not gone" "$?" "2"
    pstat 102; st2 "a directory with no stat is UNREADABLE (2), not gone" "$?" "2"
    pstat 999; st2 "an absent process directory is GONE (1)"   "$?" "1"
    rm -rf "$PROC"; PROC=/proc

    # WHOSE NAMESPACES, as a literal table. This is the guard that decides whether any assertion in
    # this file means anything -- so it is pinned against fixture values rather than reasoned about,
    # and every arm including the ones no healthy container reaches. The two rows that matter most
    # are the two topologies the PREVIOUS discriminator got wrong: `docker exec` (how run.sh runs
    # this) and the container's own main command (how mutate-verify.sh does). Under a namespace-id
    # comparison they are the SAME case -- both are in the container's namespaces -- which is the
    # point: the question stopped depending on who started the process.
    echo "==> verify.sh self-test: whose namespaces are these?"
    P='pid:[4026531836]'; M='mnt:[4026532999]'
    st2 "the container's own namespaces are recognised (docker exec, and its own command alike)" \
        "$(ns_verdict "$P" "$M" "$P" "$M")" "ours"
    st2 "a nested sandbox's fresh procfs is REFUSED, not trusted" \
        "$(ns_verdict "$P" "$M" 'pid:[4026533111]' 'mnt:[4026533112]')" "nested"
    st2 "...and so is a fresh MOUNT namespace alone, which a pid-only test cannot see" \
        "$(ns_verdict "$P" "$M" "$P" 'mnt:[4026533112]')" "nested"
    st2 "...and a fresh pid namespace alone" \
        "$(ns_verdict "$P" "$M" 'pid:[4026533111]' "$M")" "nested"
    st2 "no marker establishes nothing — it is not a match" \
        "$(ns_verdict "" "" "$P" "$M")" "no-marker"
    st2 "a half-written marker is no marker" \
        "$(ns_verdict "$P" "" "$P" "$M")" "no-marker"
    st2 "an unreadable observation establishes nothing either" \
        "$(ns_verdict "$P" "$M" "" "")" "unreadable"
    st2 "...including when only one of the two could be read" \
        "$(ns_verdict "$P" "$M" "$P" "")" "unreadable"
    # THE ROW THAT PINS THE PRECEDENCE, and its absence is why the table was satisfied by either
    # order. A container that cannot fork fails BOTH reads, so this is the only input that
    # distinguishes record-first from observation-first — and it is the input a pid-exhausted
    # container actually produces, which is the state the reaping assertion exists to name.
    st2 "a container that cannot fork fails BOTH reads, and is told THAT — not to rebuild" \
        "$(ns_verdict "" "" "" "")" "unreadable"

    # Assertion 1b's judgement. Only ONE of these arms is reachable in a healthy container, so
    # without this the rest are unreachable code in a change whose whole subject is a check that
    # could not fire. A literal table, not a re-derivation of the conditions.
    echo "==> verify.sh self-test: reaper_verdict"
    st2 "a reaped orphan is the only ok arm" \
        "$(reaper_verdict '/usr/bin/tini -- sleep infinity' 42 1 gone)" "reaped"
    st2 "docker-init reaps too — the verdict is the property, not the name" \
        "$(reaper_verdict '/sbin/docker-init -- /usr/local/bin/entrypoint.sh sleep infinity' 42 1 gone)" "reaped"
    st2 "a lingering zombie is the leak itself" \
        "$(reaper_verdict 'sleep infinity' 42 1 Z)" "not-reaped"
    st2 "an unreadable PID 1 establishes nothing" \
        "$(reaper_verdict '' 42 1 gone)" "pid1-unreadable"
    st2 "a failed fork establishes nothing (and is the leak's own symptom)" \
        "$(reaper_verdict 'sleep infinity' '' '' '')" "fork-failed"
    st2 "an unreadable /proc establishes nothing — it must not read as a reap" \
        "$(reaper_verdict 'sleep infinity' 42 1 proc-unreadable)" "proc-unreadable"
    st2 "an orphan whose entry cannot be read establishes nothing either" \
        "$(reaper_verdict '/usr/bin/tini -- sleep infinity' 42 1 unreadable)" "orphan-unreadable"
    st2 "an orphan that vanished before it was observed establishes nothing" \
        "$(reaper_verdict '/usr/bin/tini -- sleep infinity' 42 '' '')" "vanished"
    st2 "an orphan a subreaper took establishes nothing about PID 1" \
        "$(reaper_verdict '/usr/bin/tini -- sleep infinity' 42 77 gone)" "not-adopted"
    st2 "an orphan still running was never there to be reaped" \
        "$(reaper_verdict '/usr/bin/tini -- sleep infinity' 42 1 S)" "never-exited"


    echo "==> verify.sh self-test: the run-request forwarder"
    st2 "an unpinned binary is not a failure: the loop waits for it" "$(forwarder_verdict no 0 0)" "unpinned"
    st2 "one supervised forwarder is the only ok arm"   "$(forwarder_verdict yes 1 1)" "ours"
    st2 "pinned with none running"                     "$(forwarder_verdict yes 0 0)" "none"
    st2 "two running"                                  "$(forwarder_verdict yes 2 2)" "many"
    st2 "one started by hand, outside the loop"        "$(forwarder_verdict yes 1 0)" "unrooted"
    # The gathering, over a fabricated /proc: PID 1 the reaper, the loop (2) under it, its forwarder (3)
    # under that, a hand-started one (4) whose parent is outside the namespace, and a process (5)
    # whose argv merely contains the words.
    ft="$(mktemp -d)"
    fproc() { # fproc <pid> <ppid> <argv...>
        local pid="$1" ppid="$2"; shift 2; mkdir -p "$ft/$pid"
        printf '%s (x) S %s 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 7 0 0\n' "$pid" "$ppid" > "$ft/$pid/stat"
        printf '%s\0' "$@" > "$ft/$pid/cmdline"
    }
    fproc 1 0 /usr/bin/tini -- sleep infinity
    fproc 2 1 bash /usr/local/bin/entrypoint.sh
    fproc 3 2 /usr/local/lib/jkb-hook/jkb exec forward
    fproc 5 1 grep /usr/local/lib/jkb-hook/jkb exec forward
    saved_proc="$PROC"; PROC="$ft"
    forwarder_count /usr/local/lib/jkb-hook/jkb
    st2 "the supervised forwarder is counted, under PID 1" "$FW_RUNNING $FW_ROOTED" "1 1"
    fproc 4 0 /usr/local/lib/jkb-hook/jkb exec forward
    forwarder_count /usr/local/lib/jkb-hook/jkb
    st2 "a hand-started one is counted, and not as supervised" "$FW_RUNNING $FW_ROOTED" "2 1"
    forwarder_count /home/vscode/.cargo/bin/jkb
    st2 "another binary's forwarder is not the pinned one" "$FW_RUNNING" "0"
    # The land runner, gathered by its own verb: the forwarder is not a land runner, nor the reverse.
    fproc 6 2 /usr/local/lib/jkb-hook/jkb exec land-runner
    forwarder_count /usr/local/lib/jkb-hook/jkb land-runner
    st2 "the supervised land runner is counted by its verb, under PID 1" "$FW_RUNNING $FW_ROOTED" "1 1"
    forwarder_count /usr/local/lib/jkb-hook/jkb
    st2 "...and the land runner is not counted as a forwarder" "$FW_RUNNING" "2"
    st2 "a jail that hides the file is the only ok arm" "$(jail_verdict yes unreadable)" "hidden"
    st2 "a jail that shows it"                            "$(jail_verdict yes readable)" "exposed"
    st2 "a jail that shows the rest of the home directory" "$(jail_verdict yes home-readable)" "home-shown"
    st2 "a jail that did not start establishes nothing"   "$(jail_verdict yes no-jail)" "no-jail"
    st2 "no file to hide establishes nothing"             "$(jail_verdict no unreadable)" "untested"
    st2 "a word nobody taught this is not a pass"         "$(jail_verdict yes '')" "unknown"
    PROC="$saved_proc"; rm -rf "$ft"

    echo "==> verify.sh self-test: login_link_state"
    lt="$(mktemp -d)"; want="$lt/volume/.credentials.json"; mkdir -p "$lt/volume"
    ln -s "$want" "$lt/linked";            st2 "a link to the volume file, even dangling" "$(login_link_state "$lt/linked" "$want")" linked
    printf x > "$lt/pending";              st2 "a regular file"                           "$(login_link_state "$lt/pending" "$want")" pending
    ln -s "$lt/other" "$lt/elsewhere";     st2 "a link to anywhere else"                  "$(login_link_state "$lt/elsewhere" "$want")" elsewhere
    mkdir "$lt/dir";                       st2 "a directory"                              "$(login_link_state "$lt/dir" "$want")" notfile
                                           st2 "nothing at all"                           "$(login_link_state "$lt/none" "$want")" missing
    rm -rf "$lt"

    echo "==> verify.sh self-test: hooks_dir_state"
    # shellcheck source=lib.sh
    . "$(dirname "$0")/lib.sh"   # the marker's name; the main path sources it further down
    ht="$(mktemp -d)"; me="$(id -u)"
    mkdir -p "$ht/mirror" "$ht/bare"; : > "$ht/mirror/$DC_HOOKS_MIRROR_MARKER"; ln -s "$ht/mirror" "$ht/link"
    hs() { hooks_dir_state "$@"; }
    st2 "no global hooksPath"                    "$(hs unset "" "" none 0)" unset
    st2 "git could not read the global config"   "$(hs unreadable "" "" none 0)" unreadable
    st2 "set to the empty string"                "$(hs set "" "" none 0)" empty
    st2 "a relative hooksPath"                   "$(hs set .githooks "" none 0)" in-repo
    st2 "inside a bind: the host's own"          "$(hs set /home/vscode/repos/d/h /home/vscode/repos/d/h bind 0)" shared
    st2 "inside a volume"                        "$(hs set ~/.claude-state/h /home/vscode/.claude-state/h volume 0)" in-volume
    st2 "another user's home, unexpandable"      "$(hs set "~nosuchuser/hooks" "" none 0)" unexpandable
    st2 "a path with nothing there"              "$(hs set "$ht/none" "$ht/none" none "$me")" missing
    st2 "a directory run.sh did not make"        "$(hs set "$ht/bare" "$ht/bare" none "$me")" unmarked
    st2 "a symlink to a marked directory"        "$(hs set "$ht/link" "$ht/link" none "$me")" unmarked
    if [ "$me" = 0 ]; then
        printf '  \033[33mskip\033[0m a marker in a directory root does not own (running as root: every directory is root'"'"'s)\n'
    else
        st2 "a marker in a directory root does not own" "$(hs set "$ht/mirror" "$ht/mirror" none 0)" not-root
    fi
    st2 "the mirror, writable from here"         "$(hs set "$ht/mirror" "$ht/mirror" none "$me")" writable
    chmod 555 "$ht/mirror"
    if [ -w "$ht/mirror" ]; then
        printf '  \033[33mskip\033[0m the mirror, read-only (running as root: nothing is unwritable)\n'
    else
        st2 "the mirror, read-only from here"    "$(hs set "$ht/mirror" "$ht/mirror" none "$me")" mirrored
    fi
    chmod 755 "$ht/mirror"; rm -rf "$ht"

    echo "==> verify.sh self-test: hooks_host_compare"
    hc() { hooks_host_compare "$@"; }
    st2 "no record from this start"              "$(hc none - set /h /h)" none
    st2 "the host could not read its own"        "$(hc unreadable - unset "" "")" none
    st2 "neither side sets one"                  "$(hc unset - unset "" "")" agree
    st2 "the host dropped it, the copy has it"   "$(hc unset - set /h /h)" stale
    st2 "a value that means nothing in here"     "$(hc value - unset "" "")" none
    st2 "applied, and git reads none"            "$(hc value /U/h unset "" "")" not-applied
    st2 "a relative value, applied and read"     "$(hc value .githooks set .githooks "")" agree
    st2 "a relative value, applied but not read" "$(hc value .githooks unset "" "")" not-applied
    st2 "an empty value, applied and read"       "$(hc value "" set "" "")" agree
    st2 "the same directory, spelled ~/ here"    "$(hc value /home/vscode/h set "~/h" /home/vscode/h)" agree
    st2 "the copy predates a host change"        "$(hc value /U/new set /U/old /U/old)" diverged
    st2 "a relative value that differs"          "$(hc value .githooks set .hooks "")" diverged
    st2 "the write failed"                       "$(hc value failed unset "" "")" apply-failed
    st2 "the key was kept (host unknown)"        "$(hc value kept set /h /h)" none

    echo "==> verify.sh self-test: hooks_record_verdict (a real record file, end to end)"
    rt="$(mktemp -d)"; : > "$rt/marker"; sleep 1
    rv() { hooks_record_verdict "$rt/rec" "$rt/marker" "$@" | tr '\037' '|'; }
    printf 'state=value\nvalue=~/h\norigin=/U/.gitconfig\nmirror=ok\napplied=/home/vscode/h\n' > "$rt/rec"
    st2 "a mirrored ~/ value, read back in here"  "$(rv set "~/h" /home/vscode/h)" "agree|~/h|/U/.gitconfig|ok|/home/vscode/h"
    st2 "the same record, git reads none"          "$(rv unset "" "")" "not-applied|~/h|/U/.gitconfig|ok|/home/vscode/h"
    printf 'state=value\nvalue=/U/h\norigin=\nmirror=failed\napplied=failed\n' > "$rt/rec"
    st2 "a failed write, empty origin kept in place" "$(rv unset "" "")" "apply-failed|/U/h||failed|failed"
    sleep 1; : > "$rt/marker"
    st2 "a record from before this start"          "$(rv set /x /x)" "none||||-"
    rm -rf "$rt"

    echo "==> verify.sh self-test: identity_record_verdict (a real record file, end to end)"
    it="$(mktemp -d)"; : > "$it/marker"; sleep 1
    iv() { identity_record_verdict "$it/rec" "$it/marker" "$@" | tr '\037' '|'; }
    kit='Kit Test <kit@example.invalid>'
    printf 'state=set\nname=Kit Test\nemail=kit@example.invalid\nstripped=-\napplied=ok\n' > "$it/rec"
    st2 "both idents are the kit's"                 "$(iv "$kit" "$kit")" "ok|"
    st2 "the author email differs"                  "$(iv 'Kit Test <other@example.invalid>' "$kit")" "mismatch|author email"
    st2 "the committer name differs"                "$(iv "$kit" 'Someone <kit@example.invalid>')" "mismatch|committer name"
    st2 "git refuses: no ident at all"              "$(iv "" "")" "mismatch|author name,author email,committer name,committer email"
    printf 'state=set\nname=Kit Test\nemail=kit@example.invalid\nstripped=-\napplied=failed\n' > "$it/rec"
    st2 "the write failed"                          "$(iv "$kit" "$kit")" "failed|"
    printf 'state=invalid\nstripped=-\napplied=kept\n' > "$it/rec"
    st2 "the kit file is invalid"                   "$(iv "$kit" "$kit")" "invalid|"
    printf 'state=unreadable\nstripped=-\napplied=kept\n' > "$it/rec"
    st2 "the kit file is unreadable"                "$(iv "$kit" "$kit")" "unreadable|"
    printf 'state=unset\nstripped=-\napplied=ok\n' > "$it/rec"
    st2 "no kit identity is configured"             "$(iv "" "")" "unset|"
    printf 'state=unset\nstripped=-\napplied=failed\n' > "$it/rec"
    st2 "unset, and even useConfigOnly failed"      "$(iv "" "")" "failed|"
    sleep 1; : > "$it/marker"
    st2 "a record from before this start"           "$(iv "$kit" "$kit")" "stale|"
    rm -f "$it/rec"
    st2 "no record at all"                          "$(iv "$kit" "$kit")" "missing|"
    rm -rf "$it"

    # Assertion 8's judgement and install-extensions.sh's merge, which share lib.sh's definitions.
    # Like assertion 7, its FAIL arm needs a VS Code server no harness has, so it is reached here.
    echo "==> verify.sh self-test: machine settings (merge and missing)"
    mt="$(mktemp -d)"; shipped="$(dirname "$0")/vscode-machine-settings.json"
    printf '{"files.exclude":{"**/target":true},"search.followSymlinks":false}\n' > "$mt/want"
    mm() { dc_merge_machine_settings "$@" | HOME=/dev/null jq -cS .; }
    ms() { dc_machine_settings_missing "$@" | tr '\n' ' '; }
    # The shipped file is what every other case stands in for, so an empty or broken one must not
    # leave them passing: `{}` would make assertion 8 print `ok` having checked nothing.
    st2 "the shipped settings are a non-empty object" \
        "$(HOME=/dev/null jq -e 'type == "object" and length > 0' "$shipped" 2>/dev/null)" true
    st2 "no file yet: the merge is exactly what we want" \
        "$(mm "$mt/none" "$mt/want")" "$(HOME=/dev/null jq -cS . "$mt/want")"
    st2 "no file yet: every key is missing" "$(ms "$mt/none" "$mt/want")" "files.exclude search.followSymlinks "
    : > "$mt/empty"
    st2 "an empty file reads as no settings" "$(ms "$mt/empty" "$mt/want")" "files.exclude search.followSymlinks "
    printf '{"files.exclude":{"**/dist":true},"editor.tabSize":2}\n' > "$mt/user"
    st2 "a user's own exclude and unrelated keys survive the merge" \
        "$(mm "$mt/user" "$mt/want")" \
        '{"editor.tabSize":2,"files.exclude":{"**/dist":true,"**/target":true},"search.followSymlinks":false}'
    mm "$mt/user" "$mt/want" > "$mt/merged"
    st2 "after the merge nothing is missing" "$(ms "$mt/merged" "$mt/want")" ""
    mm "$mt/user" "$shipped" > "$mt/merged-shipped"
    st2 "after merging the SHIPPED file nothing is missing" "$(ms "$mt/merged-shipped" "$shipped")" ""
    printf '{"files.exclude":{"**/target":false,"**/dist":true},"search.followSymlinks":false}\n' > "$mt/off"
    st2 "an exclude turned back off is missing, not satisfied" "$(ms "$mt/off" "$mt/want")" "files.exclude "
    printf '{"search.followSymlinks":true,"files.exclude":{"**/target":true}}\n' > "$mt/follow"
    st2 "a scalar with the other value is missing" "$(ms "$mt/follow" "$mt/want")" "search.followSymlinks "
    printf '{\n  // mine\n  "editor.tabSize": 2\n}\n' > "$mt/jsonc"
    st2 "a file with comments is refused by the merge, not rewritten" \
        "$(dc_merge_machine_settings "$mt/jsonc" "$mt/want" >/dev/null 2>&1; echo $?)" 1
    st2 "...and is unreadable to the check, not 'everything missing'" \
        "$(dc_machine_settings_missing "$mt/jsonc" "$mt/want" >/dev/null 2>&1; echo $?)" 1
    printf '[1]\n' > "$mt/array"
    st2 "a non-object file is refused" \
        "$(dc_merge_machine_settings "$mt/array" "$mt/want" >/dev/null 2>&1; echo $?)" 1
    rm -rf "$mt"

    echo "==> verify.sh self-test: linker_verdict"
    # Real .comment shapes: rust-lld (measured 2026-10-01 in jkb-dev), Ubuntu's lld, and a GNU-ld
    # binary, which carries GCC's stamp and no Linker line.
    gcc_line='  [     0]  GCC: (Ubuntu 13.3.0-6ubuntu2~24.04) 13.3.0'
    st2 "rust-lld's stamp is lld" \
        "$(linker_verdict 0 '  [     0]  Linker: LLD 22.1.2 (/checkout/src/llvm-project/llvm 1cb4e38)')" lld
    st2 "Ubuntu's lld stamp is lld" \
        "$(linker_verdict 0 "$(printf '%s\n  [    2b]  Linker: Ubuntu LLD 18.1.3\n' "$gcc_line")")" lld
    st2 "GNU ld — a GCC stamp and no Linker line — is other" "$(linker_verdict 0 "$gcc_line")" other
    st2 "no .comment at all is other, not lld"                "$(linker_verdict 0 '')" other
    st2 "a word merely ending in LLD is not lld"              "$(linker_verdict 0 '  [ 0]  Linker: XLLD 1.0')" other
    st2 "a failed build is unbuilt, whatever the stamp says"  "$(linker_verdict 101 '  [ 0]  Linker: LLD 22.1.2')" unbuilt

    echo
    [ "$st_fail" -eq 0 ] || { printf '\033[31m%d failed\033[0m\n' "$st_fail"; exit 1; }
    printf '\033[32mverify.sh self-test passed\033[0m\n'
    exit 0
fi

# INSIDE THE CONTAINER, OR NOT AT ALL. Every assertion below is about a Linux container's kernel
# state, and run anywhere else they do not fail — they answer about a machine that was never the
# subject. On the macOS host this printed fourteen confident FAILs (no `~/.claude` links, sudo
# wants a password, the knowledge base "not mounted") and, worse, two `ok` lines: `/proc/self/
# mountinfo` does not exist there, so the mount-boundary check compared an EMPTY set and passed.
# A report an operator could act on, about nothing.
#
# The mount table is the load-bearing input rather than a proxy for the platform: if it cannot be
# read, the one assertion this file exists for cannot mean anything, whatever else is true.
if [ ! -r /proc/self/mountinfo ]; then
    echo "verify.sh asserts what a running container is, and must run INSIDE one." >&2
    echo "  /proc/self/mountinfo is not readable here, so the mount boundary — the assertion this" >&2
    echo "  file exists for — could not be checked at all." >&2
    echo >&2
    echo "  In VS Code:  ~/.local/share/jkb-container-kit/kit/.container/run.sh, attach to the container, then run this" >&2
    echo "  With Docker: ./.container/mutate-verify.sh --control   (one healthy run)" >&2
    echo "               ./.container/mutate-verify.sh             (every guard, watched failing)" >&2
    echo >&2
    echo "  Do NOT hand-roll the docker run: it needs the seccomp profile, NET_ADMIN, both binds" >&2
    echo "  and a preamble that raises the firewall and installs the posture. A command missing" >&2
    echo "  any of those prints a dozen FAILs that read as a broken container." >&2
    exit 2
fi

# ...AND THEY MUST BE THIS CONTAINER'S NAMESPACES, WHICH IS A SECOND QUESTION. The refusal above
# establishes that a container is the subject; this establishes that THIS one is. See ns_verdict
# for what is compared and for the two inferred discriminators that were wrong before it.
#
# IT DOMINATES EVERY ASSERTION BELOW rather than living inside one of them -- the rule this repo
# keeps arriving at (D45.5): a condition that applies to every arm belongs above the dispatch. Both
# the mount boundary and PID 1 reaping depend on it, so siting it inside either would leave the
# other unguarded, and inside the reaping `case` it would be one more verdict word to forget.
#
# THE REFUSAL PRINTS A `FAIL` LINE, WHICH IS NOT COSMETIC. mutate-verify.sh's `judge` reports a
# mutation CAUGHT only on a non-zero exit AND a line carrying both the expected text and `FAIL`.
# A refusal that only wrote to stderr would be invisible to the harness -- so the two mutations
# that break this marker could never be watched firing, in the guard whose whole subject is checks
# that cannot fire. `bad` is what every other failure here uses; the guidance goes to stderr after.
# NO SECOND SPELLING OF THE PATH. `${JKB_NS_MARKER:-/run/jkb/ns}` would put it in two files again,
# which is the duplication this branch deleted for JKB_REAPER rather than guarded. Unset is not an
# error here either: `cat ""` fails quietly and lands on `no-marker`, whose message is the right one
# for a plain Linux host — where the variable is absent precisely because there is no container.
ns_rec="$(cat "${JKB_NS_MARKER:-}" 2>/dev/null)" || ns_rec=""
rec_pid="$(kv_field pid "$ns_rec")"; rec_mnt="$(kv_field mnt "$ns_rec")"
# ns_pair is egress-lib.sh's, shared with the entrypoint that WRITES the record this reads, so the
# two halves cannot drift. Its own self-test covers the transposition a single `readlink a b` can
# produce; this gathering is otherwise exercised only by running it in a container.
ns_pair "$PROC/self/ns"; obs_pid="$NS_PID"; obs_mnt="$NS_MNT"

case "$(ns_verdict "$rec_pid" "$rec_mnt" "$obs_pid" "$obs_mnt")" in
    ours) ;;
    nested)
        bad "these are NOT this container's namespaces — every assertion below would describe a nested sandbox instead, and the PID-1 reaping check would PASS on a container that does not reap, because the sandbox's own init does"
        {
            echo
            echo "  recorded by the container's entrypoint:  pid=$rec_pid  mnt=$rec_mnt"
            echo "  observed by this process:                pid=$obs_pid  mnt=$obs_mnt"
            echo
            echo "  You are almost certainly inside Claude Code's own sandbox, which wraps a Bash"
            echo "  tool call in \`bwrap --bind / / --unshare-pid --unshare-user --proc /proc\`."
            echo "  The fresh procfs is why /proc/1 and the mount table are not this container's."
            echo
            echo "  Run it from a plain terminal in the attached container, or from the host:"
            echo "    ~/.local/share/jkb-container-kit/kit/.container/run.sh                       (runs this for you, via docker exec)"
            echo "    ./.container/mutate-verify.sh --control   (one healthy run)"
        } >&2
        exit 2
        ;;
    no-marker)
        bad "this container recorded no namespace identity, so verify.sh cannot tell whether what it is about to measure is this container at all"
        {
            echo
            echo "  ${JKB_NS_MARKER:-(JKB_NS_MARKER is not set)} is absent or incomplete. entrypoint.sh"
            echo "  deletes it on entry and writes it only on reaching its handover, so this means"
            echo "  one of:"
            echo "    * the container was started with --entrypoint, bypassing entrypoint.sh;"
            echo "    * its start did not finish (check \`docker logs\`);"
            echo "    * the image predates the marker — rebuild: ~/.local/share/jkb-container-kit/kit/.container/run.sh --rm && ~/.local/share/jkb-container-kit/kit/.container/run.sh --build"
            echo
            echo "  On an ordinary Linux host there is no marker either, and that is the honest"
            echo "  answer: this script asserts what a CONTAINER is and has no subject here."
        } >&2
        exit 2
        ;;
    unreadable)
        bad "verify.sh could not read its own namespace ids from $PROC/self/ns, so whether these are this container's namespaces is unknown — and every assertion below depends on the answer"
        {
            echo
            echo "  \`readlink\` is a fork, so this is also where a container that cannot fork lands —"
            echo "  which is the end state of a PID 1 that does not reap, every one of its pids spent"
            echo "  on zombies. Tell them apart from OUTSIDE the container:"
            echo
            echo "    docker stats --no-stream <name>   # PIDS = the counter --pids-limit bounds"
            echo
            echo "  If that is near the limit, recreate it:"
            echo "    ~/.local/share/jkb-container-kit/kit/.container/run.sh --rm && ~/.local/share/jkb-container-kit/kit/.container/run.sh --build"
        } >&2
        exit 2
        ;;
    # A VERDICT WITH NO ARM MUST NOT OPEN THE GATE. `set -uo pipefail` is on and `set -e` is not, so
    # an unmatched `case` is a no-op returning 0 -- which here means falling through into every
    # assertion below with the subject UNVERIFIED, the one failure direction this gate exists to
    # prevent. The verdict words and these arms are two lists, and the next edit to ns_verdict is
    # the one that forgets this one. reaper_verdict's `case` carries the identical arm for the
    # identical reason; this one was missing it, found by asking who else implements the rule.
    *)
        bad "could not establish whose namespaces these are: unrecognised verdict '$(ns_verdict "$rec_pid" "$rec_mnt" "$obs_pid" "$obs_mnt")' — ns_verdict gained a word this case has no arm for, and an unhandled verdict must refuse rather than let every assertion below run against an unverified subject"
        exit 2
        ;;
esac

echo "==> container posture"

# READ ONCE, AND AN EMPTY TABLE IS NOT A ZERO. This count feeds a pass/fail verdict below, and it
# used to be a byte-identical second copy of the diagnostic beside bwrap's error — two copies of one
# predicate, free to drift. Worse, it spelled a readable-but-empty /proc/self/mountinfo as "no
# submounts", i.e. as a PASS, while this file's other mountinfo consumer calls that same state
# unreadable and reports "the mount boundary was not checked, which is not the same as finding it
# clean". One run, two readers, opposite verdicts about one observation. The empty case is what the
# comment there records as having already shipped here once.
if proc_mountinfo="$(cat /proc/self/mountinfo 2>/dev/null)" && [ -n "$proc_mountinfo" ]; then
    proc_submounts="$(awk '$5 ~ "^/proc/" {n++} END {print n+0}' <<<"$proc_mountinfo")"
else
    proc_submounts=""
fi

# 1. Non-root. Load-bearing, not hygiene: root in a container cannot create a mount namespace
#    directly even with seccomp relaxed, so bubblewrap fails and the nested sandbox with it.
assert "runs as a non-root user (uid $(id -u))" "$([ "$(id -u)" -ne 0 ] && echo yes || echo no)"

# 1b. PID 1 REAPS WHAT IT ADOPTS. run.sh keeps this container alive with `sleep infinity`, and a
#     bare `exec "$@"` in entrypoint.sh made THAT PID 1 -- `sleep` never wait()s, so every orphan
#     reparented to it stayed a zombie for ever — see README.md, "The measurements this is
#     built on", for the numbers and the date they were taken.
#
#     WHY IT IS ASSERTED HERE AND NOT ONLY AT BUILD. The fix is an IMAGE change, and nothing else
#     observes the running container: `config_hash` covers the derived docker arguments and the
#     seccomp profile's content, not entrypoint.sh or the Dockerfile, and the container.json edit
#     that carried the fix was comment-only, which `dc_strip` removes before it is hashed. So
#     `run.sh` without `--build` finds the args-hash and the image id both matching, starts the
#     PRE-TINI container, settle() reads `sleep infinity` and returns settled, and the run reports
#     "running and attachable" while the leak continues. This is the assertion that goes red there.
#     The self-test proves the SCRIPT execs its reaper and the Dockerfile proves the reaper existed
#     AT BUILD TIME; neither is an observation of the container you are about to attach to.
#
#     SO THIS IS THE IMAGE-STALENESS CHECK, re-entering as a direct measurement — worth saying
#     because a separate branch was built to compare image inputs against a fingerprint, and the
#     next person to notice the gap will reach for that again. Measuring the property the stale
#     image LACKS beats comparing ids: it needs no fingerprint to keep current, it cannot be
#     defeated by an input nobody thought to hash (the container.json edit that carried this fix
#     was comment-only, which `dc_strip` removes before hashing), and what it reports is the thing
#     that is actually wrong rather than a hash mismatch the reader has to interpret.
# WHAT IS AND IS NOT COVERED BY `--self-test`, said plainly because the previous wording claimed
# more than it delivered: the JUDGEMENT is covered -- proc_stat_fields, pstat's three-way return,
# ns_verdict and reaper_verdict all run against fixtures, which is where the arms no
# healthy container can reach live. The GATHERING below is not: it is exercised only by running it
# in a container, and only ever takes its healthy path there.
pid1_argv=""
while IFS= read -r -d '' w; do pid1_argv="$pid1_argv$w "; done 2>/dev/null <"$PROC/1/cmdline"
pid1_argv="${pid1_argv% }"


# THE PREMISE, ESTABLISHED BEFORE IT IS USED: if our own stat is unreadable then nothing below
# observes anything, and every later "gone" would be a fact about /proc rather than about PID 1.
orphan=""; adopted=""; final=""; born=""
if ! pstat "$$"; then
    final=proc-unreadable
else
    # The pid comes back through a FILE, not a command substitution: `$( )` would fork again, and
    # the substitution also has to wait for the subshell. These two forks (the subshell and the
    # orphan) are the only ones before the measurement, and a failure of either shows up as an
    # empty pid, which reaper_verdict reads as fork-failed -- the leak's own end state.
    pidfile="$(mktemp)"
    ( sleep 1 >/dev/null 2>&1 </dev/null & echo $! >"$pidfile" ) 2>/dev/null
    IFS= read -r orphan 2>/dev/null <"$pidfile" || orphan=""
    rm -f "$pidfile"
    case "$orphan" in ''|*[!0-9]*) orphan="" ;; esac

    if [ -n "$orphan" ] && pstat "$orphan"; then
        adopted="$PS_PPID"; born="$PS_START"
        # ONE WAIT, NOT A POLL. The orphan lives 1s; three seconds is well past it, and a `sleep`
        # that cannot fork is itself the answer rather than sixty chances to be wrong.
        if sleep 3; then
            pstat "$orphan"; rc=$?
            case "$rc" in
                # A DIFFERENT starttime on the same pid is a recycled pid, and a pid is recycled
                # only after the process holding it was reaped -- evidence of a reap, not a miss.
                0) if [ "$PS_START" != "$born" ]; then final=gone; else final="$PS_STATE"; fi ;;
                2) final=unreadable ;;
                *) final=gone ;;
            esac
        else
            orphan=""     # fork-failed
        fi
    fi
    # THERE IS DELIBERATELY NO ARM FOR A FAILED FIRST OBSERVATION. Whether the orphan was already
    # gone or its entry could not be read, `adopted` is unset -- and reaper_verdict answers
    # `vanished` on that before it ever reads the final state. An arm setting `final` here would be
    # dead code: there is nothing to say without an adopter, because we do not know whether PID 1
    # was ever in the picture. The `vanished` message names both.
fi

case "$(reaper_verdict "$pid1_argv" "$orphan" "$adopted" "$final")" in
    reaped)     ok  "PID 1 reaps the orphans it adopts (PID 1 is: $pid1_argv)" ;;
    not-reaped) bad "PID 1 does not reap: an orphan it adopted is still a zombie (PID 1 is: $pid1_argv) — so every orphan becomes one and ordinary use spends the --pids-limit. This container predates the tini handover; recreate it: ~/.local/share/jkb-container-kit/kit/.container/run.sh --rm && ~/.local/share/jkb-container-kit/kit/.container/run.sh --build" ;;
    fork-failed)      bad "could not establish whether PID 1 reaps: the fork for the test orphan failed, which is how a container at its --pids-limit fails — the end state of a PID 1 that does not reap (PID 1 is: $pid1_argv)" ;;
    pid1-unreadable)  bad "could not establish whether PID 1 reaps: $PROC/1/cmdline could not be read, so nothing here observed what PID 1 even is" ;;
    proc-unreadable)  bad "could not establish whether PID 1 reaps: this process's own $PROC entry is unreadable, so an absent orphan would say nothing about reaping" ;;
    orphan-unreadable) bad "could not establish whether PID 1 reaps: the test orphan's $PROC entry exists but could not be read or parsed (PID 1 is: $pid1_argv)" ;;
    not-adopted)      bad "could not establish whether PID 1 reaps: the test orphan was adopted by pid $adopted rather than PID 1, so a subreaper is in the way (PID 1 is: $pid1_argv)" ;;
    vanished)         bad "could not establish whether PID 1 reaps: the test orphan could not be observed after being spawned — it was already gone, or its $PROC entry could not be read (PID 1 is: $pid1_argv)" ;;
    never-exited)     bad "could not establish whether PID 1 reaps: the test orphan is still in state '$final' after 3s, so it never exited to be reaped (PID 1 is: $pid1_argv)" ;;
    # A VERDICT WITH NO ARM MUST NOT BE SILENCE. `set -uo pipefail` is on and `set -e` is not, so
    # an unmatched `case` is a no-op returning 0: neither `pass` nor `fail` would move, no line
    # would print, and verify would report every check passed having asserted NOTHING about PID 1.
    # The verdict words and these arms are two lists, and the next edit to reaper_verdict is the
    # one that forgets this one.
    *)                bad "could not establish whether PID 1 reaps: unrecognised verdict '$(reaper_verdict "$pid1_argv" "$orphan" "$adopted" "$final")' — reaper_verdict gained a word this case has no arm for" ;;
esac

# 2. THE NESTED SANDBOX'S MECHANISM, measured by the one probe (D54.3).
#
# `bwrap-probe.sh` runs Claude Code's own bubblewrap invocation in two steps -- namespaces and
# filesystem, then the /proc mount -- and prints three lines. It is a separate script because
# ci.yml needed the same measurement and had its own copy of it: the two were byte-equivalent
# until this branch strengthened one, after which CI's "why bubblewrap can or cannot start" table
# reported the mechanism working in exactly the state the gate beside it was failing on. See that
# script's header for whose invocation it is and what is not enforced about it.
#
# THE ERROR IS REPORTED, NOT DISCARDED. This used to send stderr to /dev/null and advise "check the
# seccomp profile is applied" -- one cause among several, and the wrong one wherever the profile
# demonstrably IS applied, which docker guarantees by failing outright on a missing profile file. A
# remedy that does not fit the failure is worse than no remedy (D48).
probe_out="$("$(dirname "$0")/bwrap-probe.sh" 2>&1)"
bwrap_ns="$(printf '%s\n' "$probe_out"   | sed -n 's/^BWRAP-NS=//p')"
bwrap_proc="$(printf '%s\n' "$probe_out" | sed -n 's/^BWRAP-PROC=//p')"
bwrap_err="$(printf '%s\n' "$probe_out"  | sed -n 's/^BWRAP-WHY=//p')"

if [ "$bwrap_ns" = OK ] && [ "$bwrap_proc" = OK ]; then
    ok "bubblewrap creates its namespaces and mounts /proc (the nested sandbox's mechanism works)"
elif [ -z "$bwrap_ns" ]; then
    # THE PROBE ITSELF DID NOT ANSWER, which is not a measurement of the kernel. Reported as a bad
    # rather than folded into the refusal below, or "the probe is missing" reads as "the sandbox
    # cannot start" and sends a reader to audit the host.
    bad "the bubblewrap probe produced no verdict -- nothing establishes whether the nested sandbox can start"
    [ -n "$probe_out" ] && printf '       it said: %s\n' "$(printf '%s' "$probe_out" | head -2 | tr '\n' ' ')"
else
    # ACCEPTED ONLY WHEN AN OPERATOR SAID SO, by name, for this host class. Still reported at full
    # volume and still naming the reason -- what changes is the exit code, so a caller can tell a
    # container whose nested sandbox is broken by surprise from one running on a host where it is
    # known not to start. Never inferred from the AppArmor setting: a check that quietly excused
    # itself whenever it found the condition it suspects would be assuming the answer.
    bw_bad=bad; [ "${JKB_ACCEPT_NO_BWRAP:-0}" = 1 ] && bw_bad=accept_bad
    $bw_bad "bubblewrap cannot create namespaces or mount /proc — the nested sandbox cannot start"
    printf '       namespaces: %s, /proc mount: %s\n' "$bwrap_ns" "$bwrap_proc"
    [ -n "$bwrap_err" ] && printf '       bwrap said: %s\n' "$bwrap_err"
    # THE CAUSE THAT IS VISIBLE FROM INSIDE. The two sysctls below explain a refusal to create the
    # user namespace; a submount over /proc explains a refusal to mount proc INSIDE one, which is
    # what `systempaths=unconfined` removes. Counted rather than asserted: a container legitimately
    # has some, and what matters is that a reader sees the number beside bwrap's own message
    # rather than being sent to audit two sysctls when neither is the cause.
    [ -n "$proc_submounts" ] \
        && printf '       submounts under /proc = %s (any at all defeat the proc mount; see systempaths=unconfined)\n' "$proc_submounts"
    # Reported as facts, with no cause asserted. `apparmor_restrict_unprivileged_userns=1` is the
    # Ubuntu 24.04+ default and restricts exactly this; `max_user_namespaces=0` disables it
    # outright. Neither is fixable from inside the container — they are the host's.
    for f in kernel/apparmor_restrict_unprivileged_userns user/max_user_namespaces; do
        v="$(cat "/proc/sys/$f" 2>/dev/null)" \
            && printf '       host %s = %s\n' "$(basename "$f")" "$v"
    done
    # The profile confining THIS process, the one AppArmor fact observable from in here.
    # `docker-default (enforce)` means a profile is mediating our syscalls; `unconfined` rules
    # AppArmor out and leaves seccomp or the kernel as the remaining candidates.
    v="$(cat /proc/self/attr/current 2>/dev/null)" \
        && printf '       apparmor profile in force: %s\n' "$v"
    printf '       the seccomp profile is applied by the run flags, so it is not usually the cause;\n'
    printf '       for the flag-by-flag discrimination run, from the host:\n'
    printf '           ./.container/mutate-verify.sh --ladder\n'
fi

# 2b. WHICH AppArmor PROFILE IS IN FORCE, and that relaxing one rule did not relax the rest.
#
# docker-default denies `mount`, which is why bubblewrap could not start; the answer was a profile
# that is docker-default with that ONE rule allowed, rather than `apparmor=unconfined`. That choice
# is worth nothing unless it is checked, and it fails silently in the direction that matters: a
# container started without the security-opt gets docker-default and simply cannot run the nested
# sandbox, while one started with `unconfined` runs it with no profile at all.
#
# So this asserts the profile by NAME, and then asserts that a restriction the relaxed profile is
# supposed to have KEPT still bites. Reading the name alone would pass for a profile called
# jkb-dev that had been edited into permitting everything -- the name is a label, not the policy.
# lib.sh FIRST: the mediation predicate and the profile name both live there, and this block needs
# the first of them. It used to be sourced six lines below, which is why the predicate got written
# out again here -- and the copy was not the same rule as run.sh's, so the launcher deciding whether
# to pass `--security-opt` and the verifier deciding what it should see disagreed about one host.
. "$(dirname "$0")/lib.sh" 2>/dev/null || true

# 2c. THE DECLARED /proc UNMASK IS IN FORCE — asserted as the flag's DIRECT EFFECT, which is the
# whole point of this assertion existing (D53.1).
#
# `systempaths=unconfined` does exactly one thing: it removes docker's submounts over /proc, and
# that is observable from in here on EVERY host. Whether the kernel then refuses a nested proc
# mount is a CONSEQUENCE, mediated by mount_too_revealing(), and assertion 2 above is what measures
# it. Splitting them is the point: the mutation that removes this flag used to be judged on the
# consequence, and a probe too weak to see the consequence then reported the flag as inert.
#
# DERIVED FROM THE DECLARATION, never assumed, so it follows container.json rather than having to
# be remembered: a declaration that stops carrying the flag makes this a note asserting nothing
# instead of a failure on every run.
# READ THROUGH `$( )` FIRST. Piping the reader into grep discards its refusal, so an unreadable or
# unparseable container.json -- or a jq that is not installed -- would take the `else` branch and
# print a note, asserting nothing: "the declaration could not be read" spelled the same as "the
# declaration says no". Same rule as lib.sh's, one file along.
if ! declared_run_args="$(dc_run_args "$(dirname "$0")/container.json" "$(cd "$(dirname "$0")/.." && pwd)" 2>/dev/null)"; then
    bad "container.json's runArgs could not be read from inside the container — nothing establishes whether the declared /proc unmask is in force (${proc_submounts:-an unreadable count of} submounts under /proc)"
elif grep -qxF 'systempaths=unconfined' <<<"$declared_run_args"; then
    if [ -z "$proc_submounts" ]; then
        bad "/proc/self/mountinfo could not be read, so whether the declared /proc unmask is in force was not established — which is not the same as finding it in force"
    elif [ "$proc_submounts" -eq 0 ]; then
        ok "the declared /proc unmask is in force (no submounts under /proc)"
    else
        bad "the declared /proc unmask is not in force: $proc_submounts submounts under /proc — container.json passes systempaths=unconfined and this container did not get it, so bubblewrap may be unable to mount proc"
    fi
else
    note "container.json declares no /proc unmask; $proc_submounts submounts under /proc (asserting nothing)"
fi

# 2d. THE DECLARATION'S OTHER TWO READERS, asserted the same way (D54.2).
#
# container.json is read by three declaration readers -- runArgs (2c above), remoteUser and
# containerEnv -- and until now only the first had any evidence that its effect reached the running
# container. That asymmetry was load-bearing: the static gate compared the harness's control
# against the declaration for all three, so the effects of the other two were "checked" only by a
# guard over a copy, and dropping `--user` or the environment from the assembly left every check
# green. The guard over the copy is gone (D54.1) and the copy with it; these are what replace it,
# and they are evidence of a different kind -- what the container IS, not what a flag list SAYS.
#
# Each derives from the declaration, so a declaration that stops saying something makes the
# assertion a note rather than a failure nobody can clear.
cfg_path="$(dirname "$0")/container.json"
cfg_root="$(cd "$(dirname "$0")/.." && pwd)"

# Read through `$( )` so the reader's refusal reaches this branch: piping into a comparison would
# spell "the declaration could not be read" exactly like "the declaration says nothing".
if ! declared_user="$(dc_remote_user "$cfg_path" 2>/dev/null)"; then
    bad "container.json's remoteUser could not be read from inside the container — nothing establishes which user this container runs as"
elif [ -z "$declared_user" ]; then
    note "container.json declares no remoteUser (asserting nothing about the running user)"
elif [ "$(id -un)" = "$declared_user" ]; then
    ok "running as the declared user ($declared_user)"
else
    # Not the same assertion as #1 above, which asks only for non-root. A container running as some
    # OTHER non-root user passes that and is still not the container that was declared: the state
    # volumes, the cargo caches and ~/.jkb are all owned by the declared user, so it would fail on
    # first write with an error naming a path rather than a user.
    bad "this container runs as '$(id -un)', but container.json declares remoteUser '$declared_user' — the volumes and caches are owned by the declared user"
fi

if ! declared_env="$(dc_container_env "$cfg_path" "$cfg_root" 2>/dev/null)"; then
    bad "container.json's containerEnv could not be read from inside the container — nothing establishes that its environment reached this container"
elif [ -z "$declared_env" ]; then
    note "container.json declares no containerEnv (asserting nothing about the environment)"
else
    env_missing=""; env_wrong=""; env_armed=""; env_n=0
    while IFS= read -r decl; do
        [ -n "$decl" ] || continue
        env_n=$((env_n+1))
        k="${decl%%=*}"; want="${decl#*=}"
        # `printenv` rather than `[ -z "${!k}" ]`: an empty declared value is a legitimate
        # declaration, and indirect expansion cannot tell it from an unset name.
        if ! got="$(printenv "$k")"; then env_missing="$env_missing $k"
        elif [ "$k" = JKB_EGRESS_ACCEPT_UNFILTERED ] && [ "$got" = 1 ]; then
            # The documented escape (D50.6) is armed at `docker run`, which is the only way to arm
            # it: an ACCEPTED failure, like the disarmed boot gate it causes, or a container run
            # with the override exits 1 and is told to fix the condition it chose.
            env_armed="$env_armed $k(=$got, declared $want)"
        elif [ "$got" != "$want" ]; then env_wrong="$env_wrong $k(=$got, declared $want)"
        fi
    done <<<"$declared_env"
    if [ -n "$env_missing" ]; then
        bad "container.json declares these environment entries and this container does not carry them:$env_missing — it was not started from the declaration"
    elif [ -n "$env_wrong" ]; then
        # JKB_EGRESS_ACCEPT_UNFILTERED is the entry that will not stay at its default (D50.6), and
        # an override set at `docker run` beats containerEnv silently. Reported as a difference
        # rather than as an absence, because those have different causes and different repairs.
        bad "container.json's environment reached this container with different values:$env_wrong — something overrode the declaration at run time"
    elif [ -z "$env_armed" ]; then
        ok "every declared environment entry reached this container ($env_n checked)"
    fi
    # Reported beside a real difference as well as alone, so arming the override never hides one.
    if [ -n "$env_armed" ]; then
        accept_bad "container.json's environment reached this container with different values:$env_armed — the egress override was armed at run time"
    fi
fi

# WHETHER APPARMOR MEDIATES IS ASKED FIRST, of the host, via the one shared predicate. Only then is
# the process label read -- and only to learn WHICH profile is in force, which is a different
# question from whether the LSM is active at all.
#
# Prefer the AppArmor-specific attr file where the kernel offers it: it cannot return another LSM's
# label, so there is nothing to misread. `/proc/self/attr/current` is the GENERIC LSM interface and
# on Fedora/RHEL returns an SELinux context like `system_u:system_r:container_t:s0:c103,c771`,
# which matched no arm below and FAILed with "an unexpected AppArmor profile is in force" -- a
# confident wrong verdict on a correctly configured container, after which run.sh declines to open
# a window.
if ! dc_apparmor_mediates; then
    aa_profile="__no_apparmor__"
elif [ -r /proc/self/attr/apparmor/current ]; then
    aa_profile="$(sed 's/ (.*//' /proc/self/attr/apparmor/current 2>/dev/null)"
else
    aa_profile="$(sed 's/ (.*//' /proc/self/attr/current 2>/dev/null)"
fi
# The name below is derived from the profile file in the checkout, never a literal here: that
# comparison is the whole assertion, and a name that drifted from the file would check the wrong
# thing.
aa_want="$(dc_apparmor_profile "$(dirname "$0")/apparmor-jkb-dev" 2>/dev/null)"
# NO LITERAL FALLBACK. This used to be `[ -n "$aa_want" ] || aa_want=jkb-dev`, which turns "I could
# not read the profile's name" into "the name is jkb-dev" -- an unestablished answer spelled as a
# definite one, two lines under a comment saying never to use a literal here. It also MASKED a real
# defect: dc_apparmor_profile could not read upstream's quoted `profile "jkb-dev"` form and returned
# empty, so the assertion below was comparing against the fallback and passing for the wrong reason.
if [ -z "$aa_want" ]; then
    bad "cannot read the profile name from .container/apparmor-jkb-dev — every AppArmor assertion below compares against it, and run.sh passes it to \`docker run --security-opt apparmor=\`"
fi
case "$aa_profile" in
    __no_apparmor__)
                   note "AppArmor is not the mediating LSM on this host (SELinux, or none) — the container correctly declares no AppArmor profile, and there is nothing here to check" ;;
    # REACHED ONLY WHEN APPARMOR DOES MEDIATE AND THE LABEL WOULD NOT READ -- a host without it is
    # `__no_apparmor__` above. So this says what was OBSERVED and claims nothing about the host:
    # the macOS example this used to carry now belongs to the arm above, and printing it here
    # spelled an unread label as a definite answer, in the file whose whole subject is that those
    # are different things.
    "")            note "AppArmor mediates on this host, but this process's profile label could not be read — nothing was established about what is confining the container" ;;
    unconfined)    bad "AppArmor is not confining this container (unconfined) — the container ships a profile that keeps every docker-default restriction except \`mount\`; running unconfined discards all of them" ;;
    docker-default)
                   bad "AppArmor is applying docker-default, which denies \`mount\` — bubblewrap cannot start under it, so the nested sandbox is not running. Load the container's profile from the kit, which agents cannot write: sudo apparmor_parser -r -W ~/.local/share/jkb-container-kit/kit/.container/apparmor-jkb-dev" ;;
    "$aa_want")
        # THE POLICY, NOT THE LABEL -- a name is a label, and a profile called jkb-dev that had
        # been edited into permitting everything would pass a name check.
        #
        # THE PREVIOUS PROBE COULD NOT FIRE, and its own comment contained the refutation: it wrote
        # to /proc/sysrq-trigger, "root-writable, and this container is not root". A write that is
        # refused by the permission bits is refused whether or not AppArmor is loaded, so the
        # strongest assurance in this file was printed for a gutted profile. The rule the whole
        # directory keeps relearning: assert on a signal that DISCRIMINATES, and a denial only
        # discriminates when nothing else could have produced it.
        #
        # /proc/kcore does. Docker masks it by bind-mounting /dev/null over it, so under a
        # permissive profile the read SUCCEEDS (0 bytes from a world-readable char device), while
        # docker-default's `deny @{PROC}/kcore rwklx` -- which this profile keeps verbatim --
        # refuses it. Two things are established before the answer is believed:
        #
        #   the mask   `-c` says it is the char device runc substituted. Without the mask (a
        #              `systempaths=unconfined` container) the real /proc/kcore is 0400 root:root
        #              and DAC would refuse it, which is the old defect exactly.
        #   a control  a read that must succeed. If reads are failing wholesale the denial says
        #              nothing about policy, so that is reported as unestablished, not as a pass.
        # NOW PERMANENTLY THE FIRST ARM, because container.json passes `systempaths=unconfined` --
        # the nested sandbox cannot start without it. The mask was what made this profile testable:
        # docker-default's denials otherwise overlap what DAC already restricts to root, so a
        # denial discriminates nothing. Kept rather than deleted so the check returns if the mask
        # ever does. What replaces it is the bwrap probe above, which now mounts `proc`:
        # docker-default denies `mount`, so on an AppArmor host a pass there separates this profile
        # from the stock one. Named residual: it does NOT separate this profile from
        # `apparmor=unconfined`, which passes the same probe, so an edited profile that still
        # allows `mount` is undetectable from in here.
        if [ ! -c /proc/kcore ]; then
            note "cannot check the profile's POLICY: /proc/kcore is not the masked char device this probe needs, so a denial could come from the permission bits rather than from AppArmor ($aa_want is in force by name)"
        elif ! head -c1 /proc/self/cmdline >/dev/null 2>&1; then
            note "cannot check the profile's POLICY: the control read failed too, so a denial here would establish nothing ($aa_want is in force by name)"
        elif head -c1 /proc/kcore >/dev/null 2>&1; then
            bad "the AppArmor profile $aa_want is in force but a docker-default restriction it is supposed to keep (deny @{PROC}/kcore) did not apply — /proc/kcore was readable, so the loaded profile is not the one in this repo"
        else
            ok "AppArmor is applying the container's own profile ($aa_want), and a restriction it keeps (deny @{PROC}/kcore) still bites while a control read succeeds"
        fi ;;
    *)             bad "an unexpected AppArmor profile is in force ($aa_profile) — this container declares $aa_want" ;;
esac

# 3. THE MOUNT BOUNDARY IS THE POINT, so assert it EXHAUSTIVELY rather than by listing paths
#    that ought to be absent. A list of absences can never be complete — it is the same
#    "enumerate the secrets" shape the host posture has to settle for because permission rules
#    cannot express default-deny. Here the kernel can, so ask it: every host path mounted in shows
#    up in /proc/self/mountinfo, and the set must be exactly what container.json declares.
#    A mount added in a hurry fails this line by name, including one nobody thought to forbid.
# EVERY mount point the kernel reports, minus the runtime's own fixed set — NOT the ones that
# happen to live under /home/vscode. Filtering by target prefix made this a list of absences with
# two entries: mounting /var/run/docker.sock (root on the host) or $HOME at /host passed cleanly.
#
# The expected set is DERIVED from container.json rather than transcribed beside it. A
# hand-kept copy went stale the first time the mounts changed: renaming the cargo target volume
# deleted the registry line with it, so a correctly-built container failed this very assertion
# after a full toolchain build. Two lists that must agree is the defect; there is now one list.
# Deriving does not weaken it — the question this asks is "does the running container match what
# it declares", and editing the declaration changes nothing until a human rebuilds.
# Derived through .container/lib.sh, the SAME function check-config.sh uses on the host, so
# the gate that reviews the boundary and the check that enforces it cannot read it differently.
here_dc="$(cd "$(dirname "$0")" && pwd)"
DC="$here_dc/container.json"
# The checkout being verified: the one run.sh names in JKB_REPO_ROOT, since this script runs from
# the root-owned kit mirror rather than from the checkout (lib.sh's DC_KIT_DIR); run by hand from a
# checkout, the one it is in. Every assertion below that used to name /home/vscode/repos/jkb reads
# this instead. `kit_dc` is where the scripts this RUNS come from: the kit, never the checkout.
kit_dc="$(cd "$here_dc/.." && pwd)"
# shellcheck source=/dev/null
. "$here_dc/lib.sh"
mem_repo="$(dc_repo_root "$kit_dc")"

# THE KIT MIRROR IS ROOT'S, and this script runs from it. Everything run.sh starts in here runs
# unsandboxed and comes from $DC_CTR_KIT; a mirror the container user could write would put the
# agent's code back in that position, which is the whole of what the kit closed.
kit_wrong="$(kit_mirror_problems "$DC_CTR_KIT" 0 "$DC_HOOKS_MIRROR_MARKER" "$kit_dc" "${JKB_REPO_ROOT:-}")"
# A FAILURE WHEN run.sh STARTED THIS (it names JKB_REPO_ROOT, and it mirrors the kit first). Run by
# hand, or by mutate-verify.sh against a bare image no run.sh ever touched, a missing mirror is a
# note: nothing in that container was started from it.
if [ -n "$kit_wrong" ] && [ -z "${JKB_REPO_ROOT:-}" ] && [ ! -d "$DC_CTR_KIT" ]; then
    note "no container kit at $DC_CTR_KIT -- this verify.sh was not started by run.sh, which mirrors one in first"
elif [ -n "$kit_wrong" ]; then
    bad "the container kit is not what runs unsandboxed in here:$kit_wrong rerun the kit's run.sh"
else
    ok "the container kit at $DC_CTR_KIT is root-owned and not writable here$([ -n "${JKB_REPO_ROOT:-}" ] && echo ", and this verify.sh runs from it")"
fi
EXPECTED="$(dc_mount_targets "$DC")"
# RUNTIME_OWNED — the exclusion list — is defined at the top of this file, above the
# inside-the-container refusal, so `--self-test` can exercise it on a host with no Docker.
# The READ is kept separate from the result, because "there were no mounts" and "the table could
# not be read" are different facts and the second must never be spelled like the first. `EXPECTED`
# has been guarded that way since it was derived; `actual` was not, so an unreadable table made
# the boundary check pass having compared nothing.
if mountinfo="$(cat /proc/self/mountinfo 2>/dev/null)" && [ -n "$mountinfo" ]; then
    mounts_readable=yes
    actual="$(awk '{print $5}' <<<"$mountinfo" | sort -u | grep -Ev "$RUNTIME_OWNED" || true)"
else
    mounts_readable=no
    actual=""
fi
# A failed derivation would make every real mount look undeclared — a true failure, but reported
# as the wrong thing. Say which it is, so the fix is not looked for in container.json's mounts.
#
# The caller's own declarations are folded in HERE, after the derivation and never instead of it,
# and each is refused unless it is strictly inside something already derived. `$d/*` is a strict
# descendant test on purpose: `--declare` cannot restate a declared target (which would be a
# no-op) and cannot name one of its ancestors (which would widen the set upwards).
extra=0
for t in ${DECLARED_EXTRA[@]+"${DECLARED_EXTRA[@]}"}; do
    nested=no
    while IFS= read -r d; do
        [ -n "$d" ] || continue
        case "$t" in "$d"/?*) ;; *) continue ;; esac
        # ...and only inside a BIND. A named volume is container-managed and reaches no host
        # filesystem, which is exactly why check-config.sh reviews bind sources and waves volumes
        # through — so "inside a declared region" cannot mean inside a volume: a bind nested under
        # ~/.cargo/target would be a host mount at a place nobody reviewed. `dc_type_for_target`
        # is lib.sh's own answer to that question, used here rather than derived a second way.
        [ "$(dc_type_for_target "$DC" "$d")" = bind ] || continue
        nested=yes; break
    done <<<"$EXPECTED"
    if [ "$nested" = yes ]; then
        EXPECTED="$(printf '%s\n%s\n' "$EXPECTED" "$t" | sort -u)"
        extra=$((extra+1))
    else
        bad "--declare $t is not inside any host BIND $DC declares — only a mount nested in a declared bind may be named here (a named volume reaches no host filesystem, so nothing under one is reviewable this way)"
    fi
done
# THE GENERATED READ-ONLY GIT BINDS (design D52.11). run.sh binds every repository's .git/config and
# .git/hooks read-only over the ~/repos bind; container.json cannot list repositories, so they are
# declared here, by shape — and ONLY read-only: a writable bind at the same path is exactly what H5
# is, so it stays undeclared and fails the boundary check below.
git_ro_binds=0; git_rw_binds=()
while IFS=' ' read -r _ _ _ _ mp opts _; do
    case "$mp" in
        /home/vscode/repos/*/.git/config|/home/vscode/repos/*/.git/hooks) ;;
        *) continue ;;
    esac
    case ",$opts," in
        *,ro,*) EXPECTED="$(printf '%s\n%s\n' "$EXPECTED" "$mp" | sort -u)"; git_ro_binds=$((git_ro_binds+1)) ;;
        *) git_rw_binds+=("$mp") ;;
    esac
done <<<"$mountinfo"
if [ ${#git_rw_binds[@]} -gt 0 ]; then
    bad "a repository's git config or hooks is bound WRITABLE: ${git_rw_binds[*]} — the host's git runs what those name (D52.11)"
fi
if [ "$mounts_readable" != yes ]; then
    bad "could not read /proc/self/mountinfo — the mount boundary was not checked, which is not the same as finding it clean"
elif [ -z "$EXPECTED" ]; then
    bad "could not derive the declared mounts from $DC — the check below cannot mean anything"
else
    unexpected="$(comm -23 <(printf '%s\n' "$actual") <(printf '%s\n' "$EXPECTED"))"
    if [ -z "$unexpected" ]; then
        ok "every mount point is declared or runtime-owned ($(printf '%s\n' "$actual" | grep -c . ) checked against $(printf '%s\n' "$EXPECTED" | grep -c . ) declared$([ "$extra" -gt 0 ] && printf ', %s of them nested and named with --declare' "$extra"))"
    else
        bad "UNDECLARED mounts: $(tr '\n' ' ' <<<"$unexpected")"
    fi
fi

#    ...and the one that would quietly undo the whole posture: ~/.claude must NOT be a host mount.
#    The container writes its own settings.json there (that is the posture, installed by setup.sh);
#    what must never appear is the HOST's, which the agent would then be able to read and which is
#    the file that decides whether it is sandboxed at all. Nothing under ~/.claude is mounted from
#    the host at all — not even the credential file, which is why you log in inside the container.
#    Matched as a PREFIX, not for equality: a bind at ~/.claude/settings.json is the posture file
#    itself and an equality test waves it through, which is the one mount that matters most here.
# From the table read ONCE and guarded above, not a second open: re-reading it here meant an
# unreadable mountinfo printed `ok  nothing under ~/.claude is a host mount` having compared
# nothing — the same defect fixed one assertion over, still live in its neighbour.
claude_mounts="$(awk '$5 == "/home/vscode/.claude" || index($5, "/home/vscode/.claude/") == 1 {print $5}' <<<"$mountinfo")"
assert "nothing under ~/.claude is a host mount${claude_mounts:+ (found: $(tr '\n' ' ' <<<"$claude_mounts"))}" \
    "$([ -z "$claude_mounts" ] && echo yes || echo no)"

# 3b. ROOT IS REACHABLE OR IT IS NOT, and everything above depends on which. The mount boundary,
#     the root-owned firewall, its allowlist snapshot and the pinned sudoers argument are all
#     protections against a process that cannot become root — and the devcontainers base image
#     ships /etc/sudoers.d/vscode granting `NOPASSWD:ALL`, so until that is removed the agent can
#     undo every one of them with a single sudo. Asked of sudo itself rather than of the file,
#     because what matters is the policy in force: every command vscode may run as root must be
#     the firewall. A blanket grant re-added by any route fails here.
#     The grant is only as good as the file it names. Replacing the script, or the snapshot beside
#     it, is a root shell by the sudoers entry's own permission — and unlink/replace is governed by
#     the containing DIRECTORY, so the directories are asserted, not just the files.
unwritable_ok=1
# /usr/local is in the list because it governs REPLACING bin and share: `mv /usr/local/bin aside
# && mkdir /usr/local/bin && cp evil .../init-firewall.sh` needs write on the PARENT, not on the
# two directories, and every path below would still test unwritable while the sudoers entry ran the
# agent's script as root. Debian ships /usr/local as root:staff drwxrwsr-x, so this is one group
# membership away on a floating base tag.
# The FILES come from the Dockerfile's own root-owned COPY lines, so a script added there is
# covered without being remembered into this list -- which is how entrypoint.sh, egress-status.sh
# and egress-lib.sh came to have no ownership check while the Dockerfile claimed they did. The
# DIRECTORIES stay explicit below: they are not COPY targets, and they are what governs replacing
# the files inside them.
root_installed="$(dc_root_installed "$here_dc/Dockerfile")"
# PINNED AGAINST AN EMPTY DERIVATION, like every other derived list here. A grep that silently
# matched nothing would leave this loop checking only the directories and still print its ok --
# a guard reporting success having examined none of the files it exists for.
if [ -z "$root_installed" ]; then
    bad "no root-owned COPY targets could be derived from the Dockerfile — the check that the agent cannot replace the scripts sudo runs as root is examining nothing"
    unwritable_ok=0
fi
for path in /usr/local /usr/local/bin /usr/local/share \
            /usr/local/share/jkb-egress-allowlist.json /etc/sudoers.d $root_installed \
            /usr/local/lib /usr/local/lib/jkb-hook /usr/local/lib/jkb-hook/jkb; do
    # A path that does not exist yet (the snapshot, before the first raise) cannot be replaced
    # either, so absence is fine; what must never be true is that it exists AND is writable.
    if [ -e "$path" ] && [ -w "$path" ]; then
        bad "$path is writable by $(id -un) — the firewall sudo runs as root can be replaced"
        unwritable_ok=0
    fi
done
[ "$unwritable_ok" -eq 1 ] && ok "the root-owned firewall and its allowlist cannot be replaced from here"
# The binary the managed hooks run (D52.9) is there once setup has pinned it — absent, every hook
# fails and every `jkb` a tool call makes goes unattested and refused.
# JKB_SETUP_MARKER is lib.sh's, sourced above with `|| true`: unset, this would skip in silence.
if [ -z "${JKB_SETUP_MARKER:-}" ]; then
    bad "lib.sh did not load, so whether the harness hooks' binary is pinned cannot be checked"
elif [ -f "$JKB_SETUP_MARKER" ] && [ ! -x /usr/local/lib/jkb-hook/jkb ]; then
    bad "setup finished but /usr/local/lib/jkb-hook/jkb is missing — the harness hooks have nothing to run (run: sudo -n /usr/local/bin/pin-jkb-hook.sh)"
fi
# THE POSTURE IN FORCE delivers a run request's result (check-config.sh pins the repo's copy; this
# reads what Claude Code loaded): the attest hook on every tool call's PostToolUse/PostToolUseFailure,
# and on UserPromptSubmit and SessionStart. An image built before them leaves results unheard until
# the operator relays them.
rr_managed=/etc/claude-code/managed-settings.json
if [ ! -f "$rr_managed" ] || ! command -v jq >/dev/null 2>&1; then
    bad "cannot read $rr_managed with jq, so whether run-request results reach their session is unchecked"
else
    rr_bad=""
    for rr_ev in PostToolUse PostToolUseFailure; do
        rr_m="$(jq -r --arg e "$rr_ev" '.hooks[$e][]? | select([.hooks[]?.command] | index("/usr/local/lib/jkb-hook/jkb attest hook")) | .matcher // ""' "$rr_managed" 2>/dev/null)"
        [ "$rr_m" = ".*" ] || rr_bad="$rr_bad $rr_ev(matcher [$rr_m])"
    done
    for rr_ev in UserPromptSubmit SessionStart; do
        jq -e --arg e "$rr_ev" '[.hooks[$e][]?.hooks[]?.command] | index("/usr/local/lib/jkb-hook/jkb attest hook")' "$rr_managed" >/dev/null 2>&1 \
            || rr_bad="$rr_bad $rr_ev(no attest hook)"
    done
    if [ -z "$rr_bad" ]; then
        ok "the managed attest hook hands sessions their run-request results on every tool call, prompt and start"
    else
        bad "run-request results would go unheard — $rr_managed:$rr_bad (rebuild the image)"
    fi
    [ "$(jq -r '.crossSessionInbound // ""' "$rr_managed" 2>/dev/null)" = accept ] \
        || bad "$rr_managed does not set crossSessionInbound to accept — the forwarder's pushes would be held (rebuild the image)"
fi
# THE FORWARDER RUNS, supervised: one `$JKB_HOOK_BIN exec forward` under PID 1 once setup has pinned
# the binary (the loop retries every 10s, so a verify run within seconds of the pin can be early).
if [ -z "${JKB_HOOK_BIN:-}" ]; then
    bad "JKB_HOOK_BIN is not set — the image predates the run-request forwarder, so idle sessions hear results only on their next prompt (rebuild the image)"
else
    forwarder_count "$JKB_HOOK_BIN"
    fw_pinned=no; [ -x "$JKB_HOOK_BIN" ] && fw_pinned=yes
    case "$(forwarder_verdict "$fw_pinned" "$FW_RUNNING" "$FW_ROOTED")" in
        unpinned) ;;
        ours)     ok "one run-request forwarder runs, supervised by the entrypoint's loop under PID 1" ;;
        none)     bad "no run-request forwarder runs although $JKB_HOOK_BIN is pinned — see ~/.jkb/logs/exec-forward.log" ;;
        many)     bad "$FW_RUNNING run-request forwarders run — its lock should admit one" ;;
        unrooted) bad "the run-request forwarder that runs is not under PID 1 — it was started by hand, and nothing restarts it" ;;
        *)        bad "could not judge the run-request forwarder: forwarder_verdict gave a word this case has no arm for" ;;
    esac
    # THE LAND RUNNER RUNS the same way: exactly one `$JKB_HOOK_BIN exec land-runner` under PID 1.
    forwarder_count "$JKB_HOOK_BIN" land-runner
    case "$(forwarder_verdict "$fw_pinned" "$FW_RUNNING" "$FW_ROOTED")" in
        unpinned) ;;
        ours)     ok "one land runner runs, supervised by the entrypoint's loop under PID 1" ;;
        none)     bad "no land runner runs although $JKB_HOOK_BIN is pinned — admitted landings wait until they expire; see docker logs" ;;
        many)     bad "$FW_RUNNING land runners run — its lock should admit one" ;;
        unrooted) bad "the land runner that runs is not under PID 1 — it was started by hand, and nothing restarts it" ;;
        *)        bad "could not judge the land runner: forwarder_verdict gave a word this case has no arm for" ;;
    esac
    # ...AND ITS JAIL HIDES THE CREDENTIAL, MEASURED: a process in the very jail a landing runs in tries
    # to read the credential, beside a control read every jail can make. The candidate's gate runs in
    # there; were the credential readable, a misled review would cost the container's whole ceiling.
    if [ "$fw_pinned" = yes ]; then
        jv_cred="$HOME/.jkb-container/credential"
        jv_out=yes; [ -r "$jv_cred" ] || jv_out=no
        # The probe names no path: `credential` reads the image's credential, the one file it may.
        jv_word="$("$JKB_HOOK_BIN" exec land-runner --jail-check credential 2>/dev/null)"
        case "$(jail_verdict "$jv_out" "$jv_word")" in
            hidden)   ok "a process in the landing jail cannot read the container credential, nor the rest of the home directory (measured)" ;;
            exposed)  bad "a process in the landing jail READ the container credential — the jail does not hide it" ;;
            home-shown) bad "a process in the landing jail read a home-directory file it is not given — the jail is not an allowlist" ;;
            no-jail)  bad "the landing jail does not start here (bwrap) — the land runner refuses every landing; see docker logs" ;;
            untested) bad "the container credential is not readable at $jv_cred, so whether the landing jail hides it was not established" ;;
            *)        bad "could not judge the landing jail: \`exec land-runner --jail-check\` said [$jv_word]" ;;
        esac
        # ...A NESTED USER NAMESPACE STARTS IN IT, MEASURED: the gate's Electron smoke runs Chromium's
        # renderer sandbox, which needs one. Without it the runner refuses every landing, rather than
        # ejecting every candidate whose smoke could not start.
        jv_userns="$("$JKB_HOOK_BIN" exec land-runner --jail-check userns 2>/dev/null)"
        if [ "$jv_userns" = ok ]; then
            ok "a nested user namespace starts inside the landing jail (measured)"
        else
            bad "a nested user namespace does not start inside the landing jail ([$jv_userns]) — the land runner refuses every landing until it does"
        fi
        # ...AND EVERY PATH ITS TRUST BASE RESTS ON IS ONE NO AGENT CAN WRITE, asked of the real
        # filesystem by the runner's own `Trusted::check`.
        jv_trust="$("$JKB_HOOK_BIN" exec land-runner --jail-check trust 2>/dev/null)"
        if [ "$jv_trust" = ok ]; then
            ok "every path the land runner trusts is one no agent can write (Trusted::check on this image)"
        else
            bad "the land runner's trust base has paths an agent can write: $(tr '\n' ';' <<<"$jv_trust")"
        fi
        # ...a symlink planted where the old runner kept its landing build directory is refused, as
        # anything under the home directory is.
        jv_plant="$HOME/.cache/jkb/land-target-verify.$$"
        mkdir -p "$HOME/.cache/jkb" 2>/dev/null
        ln -sfn /var/lib/jkb-land "$jv_plant" 2>/dev/null
        jv_planted="$("$JKB_HOOK_BIN" exec land-runner --jail-check "trust:$jv_plant" 2>/dev/null)"
        rm -f "$jv_plant"
        case "$jv_planted" in
            untrusted:*) ok "a symlink planted under the home cache directory is refused by the trust check" ;;
            *)           bad "a symlink planted at $jv_plant was not refused by the trust check: [$jv_planted]" ;;
        esac
    fi
    # THE LANDING GATE'S DISPLAY (README.md, "The landing gate's display"): Xvfb, xauth and the image's
    # Electron are root's and not this user's to replace, the Electron is the pinned version, and —
    # MEASURED — it opens a sandboxed window on an Xvfb display inside a gate-shaped jail.
    for ui_tool in /usr/bin/Xvfb /usr/bin/xauth "${JKB_ELECTRON_BINARY:-/opt/jkb-land/electron/dist/electron}"; do
        if [ -x "$ui_tool" ] && [ "$(stat -c %u "$ui_tool" 2>/dev/null)" = 0 ] && [ ! -w "$ui_tool" ]; then
            ok "$ui_tool is installed, root's, and not writable by this user"
        else
            bad "$ui_tool is missing, not root's, or writable by this user — the gate's ui half cannot be trusted to run"
        fi
    done
    ui_ver="$(sed 's/^v//' "$(dirname "${JKB_ELECTRON_BINARY:-/opt/jkb-land/electron/dist/electron}")/version" 2>/dev/null)"
    ui_pin="$(sed -n 's/^ARG JKB_ELECTRON_VERSION=//p' /home/vscode/repos/jkb/.container/Dockerfile 2>/dev/null)"
    if [ -n "$ui_ver" ] && { [ -z "$ui_pin" ] || [ "$ui_ver" = "$ui_pin" ]; }; then
        ok "the image's Electron is $ui_ver${ui_pin:+, the pin}"
    else
        bad "the image's Electron is [${ui_ver:-unknown}], not the pin [$ui_pin] — rebuild the container from the kit"
    fi
    if [ "$fw_pinned" = yes ]; then
        ui_word="$("$JKB_HOOK_BIN" exec land-runner --jail-check ui 2>/dev/null)"
        case "$ui_word" in
            ok)          ok "the image's Electron opens a sandboxed window on an Xvfb display inside the landing jail (measured)" ;;
            no-display*) bad "no display starts inside the landing jail (Xvfb) — every landing's ui half would stall [$ui_word]" ;;
            no-electron) bad "the landing jail finds no Electron at JKB_ELECTRON_BINARY — every landing's ui half would stall" ;;
            no-sandbox)  bad "Electron did not open a sandboxed window inside the landing jail — Chromium's sandbox needs a nested user namespace there" ;;
            *)           bad "could not judge the landing jail's display: \`exec land-runner --jail-check ui\` said [$ui_word]" ;;
        esac
        # A `command` LAND PROFILE'S GATE JAIL HAS NO NETWORK (README.md, "Land profiles"), MEASURED:
        # loopback works in it (both stored gates start their own PostgreSQL on 127.0.0.1), an
        # allowlisted registry the shared jail reaches is NOT reachable from it, and the image's
        # PostgreSQL makes, starts and stops a cluster in it with no unix socket, as a non-root user.
        lp_loop="$("$JKB_HOOK_BIN" exec land-runner --jail-check loopback 2>/dev/null)"
        case "$lp_loop" in
            ok) ok "a no-network landing jail listens on and connects to 127.0.0.1 (measured)" ;;
            *)  bad "a no-network landing jail cannot use loopback ([$lp_loop]) — every \`command\` profile's gate that starts its own PostgreSQL would fail" ;;
        esac
        lp_net="$("$JKB_HOOK_BIN" exec land-runner --jail-check nonetwork 2>/dev/null)"
        case "$lp_net" in
            ok)         ok "a no-network landing jail cannot reach an allowlisted registry the shared jail reaches (measured)" ;;
            reachable)  bad "a no-network landing jail REACHED an allowlisted registry — a \`command\` profile's gate would judge online, running the candidate's code with network" ;;
            no-control) bad "the shared landing jail could not reach the allowlisted registry either, so the no-network jail's refusal proves nothing (is the egress firewall up?)" ;;
            *)          bad "could not judge the no-network landing jail: \`exec land-runner --jail-check nonetwork\` said [$lp_net]" ;;
        esac
        lp_pg="$("$JKB_HOOK_BIN" exec land-runner --jail-check postgres 2>/dev/null)"
        case "$lp_pg" in
            ok)          ok "the image's PostgreSQL starts a throwaway cluster on 127.0.0.1 inside a no-network landing jail (measured)" ;;
            # An image built without the Ruby/PostgreSQL layer (CI's, JKB_WITH_RUBY=0) has no /opt/ruby
            # and is meant to carry no PostgreSQL; any other image that lacks it is broken.
            no-postgres) if [ -e /opt/ruby ]; then
                             bad "the image carries no initdb, pg_ctl and postgres under /usr/lib/postgresql — a \`command\` profile needing postgres is refused"
                         else
                             ok "this image was built without its Ruby/PostgreSQL layer (JKB_WITH_RUBY=0), so it carries no PostgreSQL for a \`command\` profile to need"
                         fi ;;
            *)           bad "PostgreSQL did not start inside a no-network landing jail: [$lp_pg]" ;;
        esac
    fi
    # THE GATE'S USER AND ITS TWO AREAS, as the image made them: jkb-land exists, and this user can
    # write neither the toolchain nor the land area.
    if id jkb-land >/dev/null 2>&1; then
        ok "the land gate's user jkb-land exists"
    else
        bad "there is no jkb-land user — the land gate cannot run, and nothing else may own its area"
    fi
    # ...and the runner's lock is a regular file in a directory root owns, so no agent can swap it for
    # a link or a FIFO.
    if [ "$(stat -c %u /run/jkb-land 2>/dev/null)" = 0 ] && [ ! -w /run/jkb-land ] \
       && [ -f /run/jkb-land/exec-land.lock ] && [ ! -L /run/jkb-land/exec-land.lock ]; then
        ok "the land runner's lock is a regular file in the root-owned /run/jkb-land"
    else
        bad "/run/jkb-land is not root's, is writable by this user, or holds no regular exec-land.lock — the runner's lock could be replaced"
    fi
    for lw in /opt/jkb-land /var/lib/jkb-land; do
        if ( : >"$lw/.verify-write.$$" ) 2>/dev/null; then
            rm -f "$lw/.verify-write.$$"
            bad "this user can write $lw — what a landing's verdict rests on is agent-writable"
        else
            ok "this user cannot write $lw"
        fi
    done
fi

#     `sudo -n -l` failing and `sudo -n -l` listing nothing are different facts, and collapsing
#     them reported the friendliest one: sudo missing, PAM broken or sudoers unparseable all
#     produced an empty list and read as "no passwordless root". Worse, an unparseable sudoers is
#     a state in which the FIREWALL cannot run either, so silence there is the wrong direction.
sudo_raw="$(sudo -n -l 2>&1)"; sudo_rc=$?
sudo_entries="$(grep -E '^[[:space:]]*\(' <<<"$sudo_raw" || true)"
if [ "$sudo_rc" -ne 0 ] && [ -z "$sudo_entries" ]; then
    # `sudo -n -l` exits non-zero when the user may run NOTHING, which is a legitimate hardened
    # state — but only if sudo is actually working. Tell that apart from a broken sudo.
    if grep -qiE 'not allowed to run sudo|may not run sudo' <<<"$sudo_raw"; then
        ok "sudo works and grants this user nothing at all"
    else
        bad "sudo -n -l failed for a reason that is not 'nothing granted' (rc $sudo_rc): $(head -1 <<<"$sudo_raw") — the firewall cannot run either"
    fi
elif [ -z "$sudo_entries" ]; then
    bad "sudo -n -l succeeded but listed no grants — cannot establish what this user may run as root"
else
# THE ALLOWED SET IS NAMED, and it is exactly three: the firewall, which raises the rules, the
# status probe, which reads them (D51.1), and the hook pin, which copies ~/.cargo/bin/jkb to the
# root-owned binary the managed hooks run (D52.9). Each is a grant to justify: the probe is
# read-only; the pin takes no input but the binary it copies, which is the one the container's own
# `jkb` already is. All three are pinned to no arguments. Anything else at all fails here, whatever
# added it — this list missed the pin when D52 added it, and the first rebuilt container failed here.
# THE FOURTH IS NOT TO ROOT: the land runner may start exactly the pinned binary's `exec land-gate` as
# jkb-land (README.md, "The land runner"), and that grant is matched whole, so a wider one fails here.
sudo_extra="$(grep -vE '/usr/local/bin/(init-firewall|egress-status|pin-jkb-hook)\.sh' <<<"$sudo_entries" \
    | grep -vxE '[[:space:]]*\(jkb-land\) NOPASSWD: /usr/local/lib/jkb-hook/jkb exec land-gate' || true)"
if [ -z "$sudo_extra" ]; then
    ok "the only commands permitted are the firewall, the egress probe and the hook pin as root, and the land gate as jkb-land ($(grep -c . <<<"$sudo_entries") grant(s))"
else
    bad "vscode may run more than the firewall, the egress probe, the hook pin and the land gate: $(tr -s ' ' <<<"$sudo_extra" | tr '\n' ';')"
fi
fi

# 3c. The login-state links. container.json and the README both promise a login survives a
#     rebuild, and that promise is entirely these two symlinks — without them the credentials sit
#     in the writable layer and go with it. A promise made in two documents and checked nowhere is
#     the shape this change keeps finding, so it is checked here.
links_ok=1
#     Every link, not only the two whole-file ones. A real directory at a link site is silently
#     declined by `ln -sfn`, so asserting the files alone left seven ways for state to stay in the
#     container layer and vanish on rebuild with nothing reporting it.
for d in projects sessions history file-history shell-snapshots todos statsig; do
    if [ ! -L "/home/vscode/.claude/$d" ]; then
        bad "~/.claude/$d is not a link into the state volume — that state would not survive a rebuild"
        links_ok=0
    fi
done
#     The two whole-file ones come from lib.sh, the same list dc_persist_login links.
#     A REGULAR FILE at a link site is NOT a failure, and that was a reversal. Claude Code replaces
#     the credential link when it saves a login or a refreshed token (see dc_persist_login), so
#     after any login this state is the normal one, and failing it meant every healthy container
#     failed this check once someone logged in. The login is not lost: run.sh moves the file back
#     into the volume on its next start, `--stop` and `--rm`. What stays a failure is state that
#     will not be carried: a link missing entirely, a directory, or a link to anywhere else.
login_pending=""
while IFS= read -r pair; do
    link="${pair%%:*}"; want="${pair##*:}"
    case "$(login_link_state "$link" "$want")" in
        linked)    ;;
        pending)   login_pending="$login_pending $link" ;;
        elsewhere) bad "$link points at $(readlink "$link"), not $want"; links_ok=0 ;;
        notfile)   bad "$link is not a file or a link — dc_persist_login cannot carry it into the state volume"; links_ok=0 ;;
        *)         bad "$link is missing, not a link into the state volume — a login here would not survive a rebuild"; links_ok=0 ;;
    esac
done <<LOGIN_FILES
$(dc_login_files /home/vscode)
LOGIN_FILES
#     ...but "pending" is only true while the mover can still move it. dc_persist_login records
#     a failed move, so a file it could not carry is reported as the failure it is, and not as a
#     note that repeats, green, on every start.
if [ -f "/home/vscode/$DC_LOGIN_CARRY_FAILED" ]; then
    bad "the last attempt to move the login into the state volume failed: $(tr '\n' ' ' < "/home/vscode/$DC_LOGIN_CARRY_FAILED")— it stays in the writable layer until that is fixed"
    links_ok=0
elif [ -n "$login_pending" ]; then
    note "written since this container started, so not yet in the state volume:$login_pending — run.sh moves it there on its next start, --stop or --rm; removing the container any other way loses it"
fi
[ "$links_ok" -eq 1 ] && ok "login state is linked into the persistent volume${login_pending:+, or waiting for run.sh to move it there}"

# 3d. Auto-memory reaches the host, and the state volume does NOT give you this: Claude Code keys
#     memory by the project's ABSOLUTE PATH, so this container's /home/vscode/repos/jkb is a
#     different key from the host's, and widening the workspace mount does not change that. The
#     shared store lives inside the ~/.jkb bind that already exists, so nothing under ~/.claude is
#     mounted and the assertion above still holds. Asserted here for the reason 3c is: it is a
#     promise the README makes, and a promise checked nowhere is how this one would rot.
#     The slug comes from the linking script itself rather than being spelled again here — one
#     guess about another program's private encoding is enough.
#     ASKED OF THE LINKER, not inferred from the link's absence. The linker deliberately leaves
#     the link absent in states it recognises — a name that exists on both sides is a collision it
#     refuses to resolve, and a store holding a symlink is one it refuses to follow — so reading
#     "no link" as "the mechanism is broken" made a state its own design calls normal fail this
#     check, and with it postCreate, and with that the container. One rule, stated in one place.
# ASKED LIVE, EVERY TIME — and the create-time record is an ADDITIONAL alarm, never a substitute.
#
# It used to be the other way round, and that made the store guard unfirable after `postCreate`:
# the record says `linked`, so a redirect planted in the store the next day — the only time that
# state can arise, and exactly the sequence `link_one`'s comment describes — reported `ok`. The
# mirror case was a false FAIL that could not be cleared: after an `exposed` create, the printed
# remedy is a hand re-run of the linker, which writes no status file, so verify.sh kept reading
# `exposed` until a full rebuild.
#
# The record still earns its place: `link_one` REPAIRS, removing a live link into a poisoned store,
# so a live question asked afterwards sees the harmless `unsafe` and not the `exposed` that was
# true at create. So both are consulted, the worse one decides, and an `exposed` record is
# consumed once reported — which is what makes the documented remedy actually clear it.
mem_key="$(basename "$mem_repo")"
mem_status_file=/home/vscode/.claude-state/memory-status
mem_live="$("$kit_dc/scripts/link-claude-memory.sh" --status "$mem_repo" 2>/dev/null)"
mem_recorded="$(awk -v k="$mem_key" '$1 == k { print $2 }' "$mem_status_file" 2>/dev/null | tail -1)"
# The two states ONLY THE RUN can know, so only the record can carry them. `exposed` because the
# repair clears its own alarm; `error` because it means the run stopped part-way — a migration that
# moved some files and then failed leaves a directory the live observer reads as an ordinary
# `unlinked`, and this check then blamed "the linker did not run", the one cause it is not. The
# `error)` arm below was unreachable until now: `status_of` never emits that word.
case "$mem_recorded" in
    exposed|error)
        mem_state="$mem_recorded"
        # Consumed: the alarm describes one create, and leaving it makes the remedy — a hand
        # re-run, which writes no status file — unable to clear it.
        if [ -w "$mem_status_file" ]; then
            awk -v k="$mem_key" '$1 != k' "$mem_status_file" > "$mem_status_file.new" 2>/dev/null \
                && mv "$mem_status_file.new" "$mem_status_file" 2>/dev/null || true
        fi ;;
    *)  mem_state="$mem_live" ;;
esac
case "$mem_state" in
    linked)
        ok "auto-memory is shared with the host through ~/.jkb" ;;
    exposed)
        # A live redirect out of the store, which the linker has just broken. FATAL: the container
        # is not in a state its own design permits, and saying so on the create that discovers it
        # is the only moment anyone reads this.
        bad "auto-memory was pointing into a store holding something that is not a plain file — the link has been removed; clean ~/.jkb/claude-memory and re-run scripts/link-claude-memory.sh" ;;
    unmanaged)
        # Not a FAIL, and distinct from `unlinked` on purpose: the linker walks `~/repos/*/`, so it
        # never visited this path — it did not fail at anything, it was never asked. Reporting that
        # as `unlinked` (which is fatal, and rightly) said the linker had broken.
        #
        # This became reachable when the container stopped being opened by Dev Containers: that
        # could only open a top-level repo, so every workspace was managed by construction. Now a
        # `jkb task work` session is an ordinary thing to open, and its memory really is its own —
        # on the host too, because Claude Code keys memory by absolute path. Whether a worktree's
        # memory should be merged into its repo's single store, where several sessions would then
        # collide on MEMORY.md, is filed as a decision rather than guessed at here.
        ok "auto-memory is not shared for $(basename "$mem_repo") (a session worktree, not a top-level repo under ~/repos) — memory written here stays in this workspace"
        ;;
    collision|unsafe|foreign)
        # Not a FAIL: the container works, one repo's memory just is not shared until a person
        # settles it. Said plainly, because a state nobody is told about is one nobody fixes.
        ok "auto-memory is not shared for $(basename "$mem_repo") ($mem_state) — run scripts/link-claude-memory.sh to see what it wants"
        ;;
    broken)
        # The link is live and points at a store directory that is GONE, so every memory write
        # into it fails. Not one of the declining states: nothing here wants a decision, the
        # linker recreates the directory. FATAL because until it is re-run, memory is silently
        # not being recorded — the failure mode with no symptom.
        bad "auto-memory points at a store directory that no longer exists — re-run scripts/link-claude-memory.sh" ;;
    error)
        # The linker ran and could not finish for this repo — from the RECORD, since a live
        # observation cannot see a run that stopped part-way. Distinct from `unlinked`, which is
        # "no link and nothing recorded", and from the declining states above, which want a person.
        bad "auto-memory could not be linked (state: error) — see scripts/link-claude-memory.sh's output in the create log" ;;
    unlinked|"")
        # FATAL, and setup.sh's comment now says the same. `unlinked` is not the linker declining
        # — a collision and a poisoned store have their own words above and pass — it means the
        # linker did not run or could not answer, and the README promises this works. The two
        # files used to state opposite rules about the same state.
        # Says what was OBSERVED, not why. The previous wording asserted "the linker did not run",
        # which this cannot establish: a hand re-run that fails part-way writes no status file and
        # lands here too.
        bad "auto-memory is not linked into the shared store (state: ${mem_state:-unknown}) — memory written in here would be invisible on the host; run scripts/link-claude-memory.sh and read what it says" ;;
    *)
        bad "scripts/link-claude-memory.sh --status answered '$mem_state', which this check does not recognise" ;;
esac

# ...AND NOTHING IN THE POSTURE MAY SWALLOW THE PLACE THE BLOCK ABOVE INSISTS ON. The two are
# decided in different files: the block above FAILS unless memory is linked at
# ~/.claude/projects/<slug>/memory, and keeping sessions out of each other's transcripts pushes
# rules onto that same tree (the posture carries none now; deny-transcripts.sh holds that line). A
# rule written for the second reason covers the first, and the failure has no symptom -- denied memory does not error, MEMORY.md just stops
# arriving, which reads as an agent that forgot. Checked here rather than reasoned about, because
# the two rule shapes are one character apart and the argv budget actively pushes towards the
# dangerous one (see the README's deny-list section).
#
# READ FROM THE POSTURE IN FORCE, not from the repo's copy: this runs inside the container, so
# /etc/claude-code is what Claude Code actually loaded. A repo file that disagrees with it is a
# different failure, and check-config.sh owns that one.
mem_managed=/etc/claude-code/managed-settings.json
# THE SHARED READER MUST HAVE LOADED. If a function it uses were missing, posture_rule_covers would
# be "command not found", memory_shadow would answer `clear`, and this whole block would pass on
# nothing -- the quiet direction. check-config.sh guards its own load the same way.
if ! declare -F posture_canon posture_deny_rules posture_rule_is_path posture_rule_path posture_rule_covers posture_layer_files posture_layer_kind posture_layer_base posture_hook_matcher posture_transcript_roots >/dev/null; then
    bad "the deny-rule reader could not be loaded from sweep-transcripts.sh beside this script, so whether any settings layer swallows auto-memory, or whether the hook is wired, is unchecked"
elif [ ! -f "$mem_managed" ]; then
    bad "there are no managed settings at $mem_managed, so nothing here establishes that the posture leaves auto-memory readable"
else
    # EVERY LAYER, read the way Claude Code reads it: managed, its drop-ins, the user's settings and
    # every repo's. A memory-swallowing rule in a project's settings.local.json breaks memory exactly
    # as one in the image would, and this used to read the managed file alone.
    mem_deny=""; mem_unread=""; mem_skipped=""; mem_where=""
    while IFS= read -r mem_f; do
        mem_rules="$(posture_deny_rules "$mem_f" . perm 2>/dev/null)" || {
            # The MANAGED file unreadable is fatal: it is the posture, and nothing else holds the line.
            # Any other layer that will not parse is one Claude Code skips as well, so a rule in it is
            # not in force -- and refusing the whole container over a trailing comma in an unrelated
            # repo's settings.local.json is the wrong cost (review round 5). Named, not hidden.
            if [ "$mem_f" = "$mem_managed" ]; then mem_unread="$mem_unread $mem_f"; else mem_skipped="$mem_skipped $mem_f"; fi
            continue; }
        # A PROJECT layer's relative rule is resolved against that project, by the shared reader:
        # read as written it covered nothing here while Claude Code resolved it into the tree
        # (review round 8). Any other layer's relative rule is left as written, which covers no
        # absolute path. It meets whatever cwd a session starts in -- a repo, in this container --
        # and resolving it from the home made `Edit(**/*.md)` in user settings refuse the whole
        # container over a reading Claude Code would not take (round 9). The sweep, which only has
        # to err towards sweeping, keeps the home reading.
        mem_base=""
        [ "$(posture_layer_kind "$mem_f" "$mem_managed" "$HOME")" = project ] \
            && mem_base="$(posture_layer_base "$mem_f" "$mem_managed" "$HOME")"
        while IFS= read -r mem_r; do
            [ -n "$mem_r" ] || continue
            posture_rule_is_path "$mem_r" || continue
            mem_p="$(posture_rule_path "$mem_r" "$HOME" "$(dirname "$mem_f")" "$mem_base")"
            mem_deny="$mem_deny$mem_p
"
            # Remembered with its LAYER, so the failure can say which file to edit.
            mem_where="$mem_where$mem_p	$mem_r in $mem_f
"
        done <<<"$mem_rules"
    done <<<"$(posture_layer_files "$mem_managed")"
    # A SYNTHETIC SLUG, deliberately. The question is whether the TREE is covered, and no rule
    # names a slug; a probe path is therefore faithful for every repo at once and saves this file
    # from carrying a second copy of the linker's slugify -- two spellings of one rule being the
    # defect this record keeps rediscovering. A rule that did name one slug is caught by the live
    # scan below instead.
    mem_shadowed=""
    for mem_root in "$HOME/.claude/projects" "$HOME/.claude-state/projects"; do
        mem_probe="$mem_root/-probe-repo/memory/MEMORY.md"
        mem_v="$(memory_shadow "$mem_probe" "$mem_deny")"
        case "$mem_v" in shadowed:*) mem_shadowed="$mem_shadowed ${mem_v#shadowed:}" ;; esac
    done
    # And every link that actually exists, which is what catches a slug-specific rule.
    for mem_link in "$HOME"/.claude/projects/*/memory "$HOME"/.claude-state/projects/*/memory; do
        [ -e "$mem_link" ] || [ -L "$mem_link" ] || continue
        mem_v="$(memory_shadow "$mem_link/MEMORY.md" "$mem_deny")"
        case "$mem_v" in shadowed:*) mem_shadowed="$mem_shadowed ${mem_v#shadowed:}" ;; esac
    done
    if [ -n "$mem_unread" ]; then
        bad "a settings layer could not be parsed, so whether it swallows auto-memory is unknown:$mem_unread"
    elif [ -z "$mem_deny" ]; then
        bad "no permissions.deny rules could be read from any settings layer — the check that none of them swallows auto-memory examined nothing"
    elif [ -n "$mem_shadowed" ]; then
        # FATAL. The container runs, every other check passes, and memory silently stops working
        # -- which is the exact failure profile this file exists to convert into a sentence.
        mem_src="$(printf '%s' "$mem_shadowed" | tr ' ' '\n' | sort -u | while IFS= read -r q; do
            [ -n "$q" ] && awk -F'\t' -v q="$q" '$1 == q { print "         " $2 }' <<<"$mem_where"; done | sort -u)"
        bad "a deny rule covers the auto-memory location, so MEMORY.md will stop reaching context with no error anywhere:
$mem_src
       REMOVE it. Auto-memory has to live at ~/.claude/projects/<slug>/memory — Claude Code decides
       that — and transcripts are already kept from the file tools by
       /usr/local/bin/deny-transcripts.sh, which can tell memory from a transcript and costs no
       argv. Do not narrow it to the transcripts as a per-file glob instead: that is the O(files)
       rule check-config.sh refuses, for blowing the Bash sandbox argv."
    else
        ok "no deny rule in any settings layer covers the auto-memory location${mem_skipped:+ (skipped, unparseable, as Claude Code skips them:$mem_skipped)}"
    fi
fi

# NO SETTINGS FILE REPLACES THE CONTAINER'S OWN ENVIRONMENT. Claude Code puts a settings file's `env`
# into every session, over the image's ENV and containerEnv, and a repo's .claude/settings*.json is
# in the checkout the HOST shares. An `env.PATH` written for the Mac in settings.local.json replaced
# the image's PATH in every container session: `jkb` stopped resolving by name, and the attest hook,
# which approves only the bare `jkb` word, then asked about every call (2026-10-02). The agent cannot
# fix a hit -- those files are write-denied to it -- so the failure names the file and the key for a
# person. This cannot ask a SESSION's PATH (it runs through docker exec, with the image's); a session
# whose PATH arrives by another route is not caught here.
# ...and ONLY WITH THE LAYER LIST IN HAND: without posture_layer_files (the sweep's reader failed to
# load) it checked no file and still printed ok (review round 22).
if ! declare -F posture_layer_files >/dev/null; then
    bad "the settings-layer reader (posture_layer_files, from sweep-transcripts.sh) is not loaded, so whether a Claude settings file replaces the container's environment is unchecked"
elif ! envp_names="$(dc_protected_env "$here_dc/Dockerfile" "$DC" 2>&1)"; then
    bad "the environment names the container sets could not be derived ($envp_names), so whether a Claude settings file replaces one is unchecked"
else
    envp_files=()
    while IFS= read -r envp_f; do [ -n "$envp_f" ] && envp_files+=("$envp_f"); done <<<"$(posture_layer_files "$mem_managed")"
    envp_hits="$(settings_env_shadows "$envp_names" ${envp_files[@]+"${envp_files[@]}"})"
    if [ -n "$envp_hits" ]; then
        bad "a Claude settings file sets an environment variable the container itself sets, and every session here gets the file's value instead: $(printf '%s' "$envp_hits" | awk -F'\t' '{printf "%s in %s; ", $2, $1}')remove that key from the file -- the agent cannot, it is write-denied to it. A repo's .claude/settings*.json is SHARED with the host; if the host needs the value, set it in the host's own ~/.claude/settings.json, which this container does not load"
    else
        ok "no Claude settings file a session here loads replaces an environment variable the container sets ($(grep -c . <<<"$envp_names") names, PATH among them)"
    fi
fi

# ...AND THE HOOK THAT NOW CARRIES THE TRANSCRIPT DENY IS PRESENT AND ROOT-OWNED. check-config.sh
# asks whether the repo WIRES it; this asks whether the running container HAS it, which is a
# different question and the one that matters after a rebuild from a stale image or a hand-edited
# /etc/claude-code. With the per-file globs gone (they cost 52% of MAX_ARG_STRLEN in argv), this
# script is the only thing keeping a file tool out of another session's transcript, and its
# absence is silent: every tool call simply succeeds.
mem_hook=/usr/local/bin/deny-transcripts.sh
if [ ! -x "$mem_hook" ]; then
    bad "$mem_hook is missing or not executable, so nothing stops a file tool reading another session's transcript — rebuild the image"
elif [ "$(stat -c '%U' "$mem_hook" 2>/dev/null)" != root ] || [ -w "$mem_hook" ]; then
    bad "$mem_hook is not root-owned-and-read-only to this user — the hook that confines the agent is writable by it"
# NOT ITS SELF-TEST: this runs unsandboxed, and the self-test executes copies of the hook staged in
# /tmp and ~/.cache, which sandboxed agents write -- a swapped copy would run outside the sandbox
# (review round 34). The checkout's self-test runs in check.sh and CI; here the INSTALLED copy is
# probed directly, below, under every spelling of the tree.
else
    # ASKED OF THE INSTALLED COPY, not of a fixture, and under EVERY spelling of the tree. This
    # probed ~/.claude/projects alone, so a hook that had lost its ~/.claude-state/projects root
    # still passed here while that whole spelling was readable. The spellings are THIS file's own
    # list -- what the hook is required to cover -- not the hook's, so a hook that drops one cannot
    # agree with itself. Verdict by exit too: rc 2 is the hook refusing, and anything else non-zero
    # would let the call through.
    mem_probe_hook() { # mem_probe_hook <path> -> deny|allow|broken
        local out rc=0
        out="$(printf '{"tool_name":"Read","cwd":"%s","tool_input":{"file_path":"%s"}}' "$HOME" "$1" | "$mem_hook" 2>/dev/null)" || rc=$?
        case "$rc:$out" in
            0:*'"permissionDecision":"deny"'*|2:*) echo deny ;;
            0:*) echo allow ;;
            *) echo broken ;;
        esac
    }
    mem_hook_wrong=""
    # EVERY ROOT in the shared list, the archive included (review round 11: this probed the two
    # spellings of the tree, so a hook that lost the archive root passed). Auto-memory lives only
    # under the tree, so only those two are asked about it.
    for mem_root in $(posture_transcript_roots); do
        mem_root="$HOME/${mem_root#\~/}"
        [ "$(mem_probe_hook "$mem_root/-probe/x.jsonl")" = deny ] \
            || mem_hook_wrong="$mem_hook_wrong a transcript under $mem_root is NOT denied;"
        case "$mem_root" in */projects)
            [ "$(mem_probe_hook "$mem_root/-probe/memory/MEMORY.md")" = allow ] \
                || mem_hook_wrong="$mem_hook_wrong auto-memory under $mem_root is NOT allowed;" ;;
        esac
    done
    [ -n "$(posture_transcript_roots 2>/dev/null)" ] \
        || mem_hook_wrong="$mem_hook_wrong the shared root list could not be loaded, so no root was probed;"
    # ...AND IT HOLDS THE FILE TOOLS TO THE SANDBOX'S BOUNDARY (design A, after review round 15): with
    # the sandbox enabled in this container's settings, a Write outside every allowWrite path -- the
    # home itself -- is refused, and one inside the workspace is not.
    # ASKED OF THE HOOK, which merges the layers in Claude Code's precedence: reading the user layer
    # here was a second copy of that rule, wrong whenever managed or local set `enabled` (round 17).
    # ...BUT THE HOOK DOES NOT GET TO DECIDE WHETHER IT IS TESTED: an answer other than 0 or 1 (an
    # image whose hook predates the query prints nothing) is a finding, and so is a 0 while this
    # container's user settings enable the sandbox, the regression that would skip exactly the
    # probe below (review round 18).
    mem_sb="$(cd "$mem_repo" 2>/dev/null && CLAUDE_PROJECT_DIR="$mem_repo" "$mem_hook" --sandbox-enabled 2>/dev/null)"
    # ...AND THE IMAGE PINS THE SANDBOX ON in its managed settings (the user's decision after review round
    # 36). A container still on an older image has no pin, so a worktree's own settings.local.json can
    # switch Bash's sandbox off, and nothing said so (round 37). The remedy is a rebuild.
    [ "$(HOME=/dev/null jq -r '.sandbox.enabled' "$mem_managed" 2>/dev/null)" = true ] \
      && [ "$(HOME=/dev/null jq -r '.sandbox.failIfUnavailable' "$mem_managed" 2>/dev/null)" = true ] \
      && [ "$(HOME=/dev/null jq -r '.sandbox.allowUnsandboxedCommands' "$mem_managed" 2>/dev/null)" = false ] \
      || mem_hook_wrong="$mem_hook_wrong $mem_managed does not pin sandbox.enabled:true, failIfUnavailable:true and allowUnsandboxedCommands:false, so a worktree's own settings file can switch Bash's sandbox off -- this image predates the pin; rebuild it (run.sh --rm, then run.sh --build);"
    case "$mem_sb" in
        0) mem_hook_wrong="$mem_hook_wrong it says the sandbox is disabled, though the image's managed settings pin it on, so the file tools are not held to its boundary;" ;;
        1) ;;
        *) mem_hook_wrong="$mem_hook_wrong it did not answer --sandbox-enabled with 0 or 1 ([$mem_sb]) -- an image older than the boundary; rebuild it;" ;;
    esac
    if [ "$mem_sb" = 1 ]; then
        mem_probe_write() { # mem_probe_write <path> -> deny|allow|broken
            local out rc=0
            out="$(printf '{"tool_name":"Write","cwd":"%s","tool_input":{"file_path":"%s","content":""}}' "$mem_repo" "$1" \
                   | CLAUDE_PROJECT_DIR="$mem_repo" "$mem_hook" 2>/dev/null)" || rc=$?
            case "$rc:$out" in 0:*'"permissionDecision":"deny"'*|2:*) echo deny ;; 0:*) echo allow ;; *) echo broken ;; esac
        }
        [ "$(mem_probe_write "$HOME/.jkb-boundary-probe")" = deny ] \
            || mem_hook_wrong="$mem_hook_wrong a Write to the home, outside every allowWrite path, is NOT refused;"
        [ "$(mem_probe_write "$mem_repo/.jkb-boundary-probe")" = allow ] \
            || mem_hook_wrong="$mem_hook_wrong a Write inside the workspace is refused;"
    fi
    # ...AND THE INSTALLED SETTINGS MUST ACTUALLY RUN IT. A present, correct hook that no PreToolUse
    # entry names guards nothing, and every probe above still passes -- the stale-image and
    # hand-edited /etc/claude-code cases this block exists for. The matcher must EQUAL the shared
    # definition (`.*`, every tool) -- a token list let unlisted built-ins such as Artifact skip it.
    mem_match="$(HOME=/dev/null jq -r --arg h "$mem_hook" '.hooks.PreToolUse[]? | select([.hooks[]?.command] | index($h)) | .matcher' "$mem_managed" 2>/dev/null)"
    if [ -z "$mem_match" ]; then
        mem_hook_wrong="$mem_hook_wrong the installed $mem_managed has no PreToolUse entry running it;"
    elif [ "$mem_match" != "$(posture_hook_matcher)" ]; then
        mem_hook_wrong="$mem_hook_wrong its installed matcher is [$mem_match], not [$(posture_hook_matcher)], so a tool it does not match never reaches it;"
    fi
    if [ -n "$mem_hook_wrong" ]; then
        bad "the installed transcript hook is present but wrong:$mem_hook_wrong"
    else
        ok "the transcript hook is installed root-owned and reached by every tool call, denies a transcript under every root (archive included) and allows auto-memory"
    fi
fi

# 3e. Git runs the hooks the host runs. VS Code copies the host's ~/.gitconfig in on attach, so a
#     global core.hooksPath names a host directory; run.sh mirrors it (lib.sh's
#     dc_mirror_host_hooks). If the mirror is missing, git runs NO hooks and says nothing, which is
#     how commits made in here slipped past the host's hooks for as long as nobody looked. Asked of
#     git, not of a file: whatever ~/.gitconfig says, `--path` is where git will look.
# The reads go through lib.sh's dc_global_hooks_path, which run.sh's mirror uses too, so the two
# cannot disagree about what the setting is (a review found them reading it differently: this one
# without `--includes`). It scrubs the caller's repository selection itself.
hooks_read=set
hooks_raw="$(dc_global_hooks_path)" || { [ $? -eq 1 ] && hooks_read=unset || hooks_read=unreadable; }
hooks_dir="$(dc_global_hooks_path --path 2>/dev/null)" || hooks_dir=""
hooks_dir="$(dc_strip_slashes "$hooks_dir")"   # the mirror acts on the stripped path; so must this
# What run.sh recorded the host using, and what this start did with it, compared with what git in
# here reads (hooks_record_verdict; the record counts only if written since this start).
IFS="$(printf '\037')" read -r hooks_cmp hooks_host hooks_origin hooks_mirror hooks_applied <<HOOKREC
$(hooks_record_verdict "$DC_HOST_HOOKS_RECORD" "${JKB_NS_MARKER:-}" "$hooks_read" "$hooks_raw" "$hooks_dir")
HOOKREC
case "$hooks_cmp" in
    apply-failed) bad "run.sh could not set core.hooksPath in $DC_HOOKS_XDG_CONFIG (the host's is $hooks_host), so git in here may run none of the host's hooks — a leftover $DC_HOOKS_XDG_CONFIG.lock is one cause; remove it if no git is running, then re-run run.sh" ;;
    not-applied) bad "the host sets core.hooksPath ($hooks_host, from ${hooks_origin:-an unknown file}) and run.sh set it to '$hooks_applied' in $DC_HOOKS_XDG_CONFIG, but git in here uses none — re-run run.sh and read its 'git hooks' step" ;;
    stale)       note "the host no longer sets core.hooksPath, but git in here still reads $hooks_raw from the ~/.gitconfig VS Code copied: it runs hooks the host has retired. To stop now: git config --global --unset core.hooksPath (in here); a reattach also refreshes the copy" ;;
    diverged)    note "the host's core.hooksPath is $hooks_host, but git in here reads $hooks_raw from the ~/.gitconfig VS Code copied, which predates the change. To use the host's now: git config --global --unset core.hooksPath (in here), and the value run.sh wrote to $DC_HOOKS_XDG_CONFIG applies; a reattach also refreshes the copy" ;;
esac
hooks_mount=none
[ -n "$hooks_dir" ] && hooks_mount="$(dc_hooks_mount_verdict "$hooks_dir" "$DC")"
case "$(hooks_dir_state "$hooks_read" "$hooks_raw" "$hooks_dir" "$hooks_mount" 0)" in
    unset)      ok "no global core.hooksPath: each repository's own .git/hooks runs" ;;
    in-repo)    ok "the global core.hooksPath ($hooks_raw) resolves inside each repository, which is mounted" ;;
    mirrored)   ok "git's hooks directory ($hooks_dir) is the host's, mirrored, owned by root and read-only here"
                # Mirrored by SOME start. When this one's refresh failed, it is an earlier copy.
                [ "$hooks_mirror" != failed ] \
                    || note "this start's mirror did not refresh it (see run.sh's 'git hooks' step), so it is an earlier start's copy of the host's hooks"
                # Read-only is only as strong as its PARENT: whoever can write that (and it is not
                # sticky) can rename the mirror away and put another directory in its place. That is
                # the container user for a ~/ path. The sandbox can do it only where its posture
                # grants writes, which ~/.config does not; said, since it cannot be fixed from here.
                hooks_parent="$(dirname "$hooks_dir")"
                if [ -w "$hooks_parent" ] && [ ! -k "$hooks_parent" ]; then
                    note "$hooks_parent is writable by $(id -un), so anything running as $(id -un) could replace the mirror; the sandbox can only where its posture grants writes to that directory"
                fi ;;
    shared)     ok "git's hooks directory ($hooks_dir) is inside a bind: the host's own, live"
                note "it is as writable in here as that bind is, so a sandboxed command can change hooks the host also runs — that is the host's configuration, not the mirror's" ;;
    unreadable) bad "git could not read its config, so which hooks run in here is unknown — run: $DC_HOOKS_SHOW_ORIGIN" ;;
    empty)      bad "git runs NO hooks in here: the global core.hooksPath is the empty string, which git reads as '/' — fix it on the host" ;;
    in-volume)  bad "the global core.hooksPath ($hooks_raw) is inside one of the container's volumes, so it is not the host's hooks and run.sh does not mirror it — point it elsewhere on the host" ;;
    unexpandable) bad "git cannot expand the global core.hooksPath ($hooks_raw) in here, so it runs NO hooks — use an absolute path or ~/ on the host" ;;
    missing)    if [ "$hooks_cmp" = diverged ]; then
                    bad "git runs NO hooks in here: the ~/.gitconfig VS Code copied says $hooks_raw, where nothing exists, and overrides the host's $hooks_host — run: git config --global --unset core.hooksPath (in here), and the mirror run.sh made applies"
                else
                    bad "git runs NO hooks in here: core.hooksPath is $hooks_raw and $hooks_dir does not exist, and run.sh mirrors the host's on start — re-run it, and read its 'git hooks' step"
                fi ;;
    unmarked)   if [ "$hooks_cmp" = diverged ]; then
                    bad "$hooks_dir is not the host's hooks: the ~/.gitconfig VS Code copied points there, overriding the host's $hooks_host — run: git config --global --unset core.hooksPath (in here), and the mirror run.sh made applies"
                else
                    bad "$hooks_dir is not the host's hooks: run.sh did not put it there, so it refuses to replace it — move it aside and re-run run.sh"
                fi ;;
    not-root)   bad "$hooks_dir carries the mirror's marker but is not owned by root, so it is not the mirror: a marker can be forged by anything that can write there — move it aside and re-run run.sh" ;;
    writable)   bad "$hooks_dir is writable from here, so a sandboxed command could plant a hook that runs unsandboxed on your next commit — re-run run.sh, which makes it root-owned" ;;
    *)          bad "the hooks-directory check answered something it does not recognise" ;;
esac

# 3f. GIT TRUSTS THE REPOS BIND, from the image's root-owned system config, and nothing wider
#     (README, "Git trusts the repos bind"). check-config.sh asks whether the Dockerfile grants it;
#     this asks whether the running container has it, which a stale image or a hand edit can make
#     untrue. Three facts, each its own way to lose or widen the grant: the value, who can write
#     the file, and the one variable that makes git skip the system config altogether.
#     The caller's repository selection is dropped, as for every git call in these scripts: the
#     system config names no repository, but the scan in dev-scripts.test.sh asks it of every call
#     rather than of the ones that look like they need it.
sd_got="$(env -u GIT_DIR -u GIT_WORK_TREE -u GIT_COMMON_DIR \
    -u GIT_INDEX_FILE -u GIT_OBJECT_DIRECTORY -u GIT_ALTERNATE_OBJECT_DIRECTORIES \
    git config --system --get-all safe.directory 2>/dev/null)"
if [ "$sd_got" = '/home/vscode/repos/*' ]; then
    ok "git's system config trusts exactly /home/vscode/repos/*"
else
    bad "git's system safe.directory is [$(tr '\n' ' ' <<<"$sd_got")], not exactly /home/vscode/repos/* — a container run request fails 'dubious ownership', or git's check is dropped beyond the repos bind"
fi
if [ -f /etc/gitconfig ] && [ "$(stat -c '%U' /etc/gitconfig 2>/dev/null)" = root ] && [ ! -w /etc/gitconfig ]; then
    ok "/etc/gitconfig is root-owned and read-only to $(id -un)"
else
    bad "/etc/gitconfig is not root-owned-and-read-only to $(id -un) — the grant of git's trust can be widened from here"
fi
if [ -z "${GIT_CONFIG_NOSYSTEM+set}" ]; then
    ok "GIT_CONFIG_NOSYSTEM is unset, so git reads the system config"
else
    bad "GIT_CONFIG_NOSYSTEM is set in the container's environment — git skips /etc/gitconfig, and with it the repos bind's safe.directory grant"
fi

# 3g. ONE GIT ON EVERY PATH (README, "One git on every path"). Claude Code spawns git with PATH
#     /usr/bin:/bin, so the git there must read a repo with extensions.relativeWorktrees, or its
#     worktree creation refuses ("Could not read the repository git config"). Asked of a probe
#     repo, the way the Dockerfile asks it, and with that PATH and nothing else.
#     The probe is built with an emptied environment too, so a caller's GIT_DIR cannot redirect it.
rw_probe="$(mktemp -d)"
if env -i HOME="$HOME" PATH="$PATH" git init -q "$rw_probe" 2>/dev/null \
    && env -i HOME="$HOME" PATH="$PATH" git -C "$rw_probe" config core.repositoryformatversion 1 \
    && env -i HOME="$HOME" PATH="$PATH" git -C "$rw_probe" config extensions.relativeWorktrees true \
    && env -i HOME="$HOME" PATH=/usr/bin:/bin git -C "$rw_probe" config --local --list >/dev/null 2>&1; then
    ok "the git on Claude Code's PATH (/usr/bin:/bin) reads a repo with extensions.relativeWorktrees"
else
    bad "the git on /usr/bin:/bin ($(env -i PATH=/usr/bin:/bin git --version 2>&1)) cannot read a repo with extensions.relativeWorktrees — Claude Code's worktrees fail here (rebuild the image)"
fi
rm -rf "$rw_probe"

# 3h. GIT COMMITS AS THE KIT'S IDENTITY (README, "Git commits as the kit's identity, which beats VS
#     Code's copy"). Asked of git, not of a file: `git var` answers what a commit made outside any
#     repository would carry, author.* and the environment included, from / and with the caller's
#     repository selection dropped. identity_record_verdict decides; it compares against run.sh's
#     record of this start. NOTHING HERE PRINTS THE NAME OR THE EMAIL: this output can reach Code
#     Factory's terminal and a jkb execution record.
id_ident() ( # id_ident <AUTHOR|COMMITTER> -> "Name <email>", or nothing when git refuses
    unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
    cd / || exit 0
    i="$(git var "GIT_$1_IDENT" 2>/dev/null)" || exit 0
    printf '%s' "${i% * *}"
)
# id_origin <author|committer> <name|email> -> "<where><TAB><key>" for the setting git took that half
# of the ident from: the environment variable when one is set, else the file holding <who>.<field>,
# else the one holding user.<field>. rc 1 when nothing sets it.
id_origin() ( # id_origin <author|committer> <name|email>
    unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
    ev="GIT_$(printf '%s_%s' "$1" "$2" | tr '[:lower:]' '[:upper:]')"
    if [ -n "$(printenv "$ev")" ]; then printf 'the environment\t%s' "$ev"; exit 0; fi
    cd / || exit 1
    for k in "$1.$2" "user.$2"; do
        if o="$(git config --includes --show-origin --get "$k" 2>/dev/null)"; then
            o="${o%%$'\t'*}"; printf '%s\t%s' "${o#file:}" "$k"; exit 0
        fi
    done
    exit 1
)
IFS="$(printf '\037')" read -r id_verdict id_detail <<IDREC
$(identity_record_verdict "$DC_HOST_IDENTITY_RECORD" "${JKB_NS_MARKER:-}" "$(id_ident AUTHOR)" "$(id_ident COMMITTER)")
IDREC
case "$id_verdict" in
    ok)       ok "git commits in here as the kit's identity (from the kit home's git-identity)" ;;
    mismatch)
        id_where=""
        IFS=, read -r -a id_fields <<<"$id_detail"
        for id_f in "${id_fields[@]}"; do
            if id_o="$(id_origin "${id_f% *}" "${id_f#* }")"; then
                if [ "${id_o%%$'\t'*}" = "the environment" ]; then
                    id_where="$id_where $id_f, from the environment's ${id_o#*$'\t'} (unset it);"
                else
                    id_where="$id_where $id_f, from ${id_o#*$'\t'} in ${id_o%%$'\t'*} (in a container terminal: git config --file ${id_o%%$'\t'*} --unset ${id_o#*$'\t'});"
                fi
            else
                id_where="$id_where $id_f, which nothing sets;"
            fi
        done
        bad "git in here does not commit as the kit's identity:$id_where re-run run.sh, which sets the kit's and strips what overrides it" ;;
    failed)   bad "run.sh could not set git's identity in $DC_HOOKS_XDG_CONFIG — a leftover $DC_HOOKS_XDG_CONFIG.lock (or $DC_CTR_GITCONFIG.lock) is one cause; remove it if no git is running, then re-run run.sh" ;;
    invalid)  bad "the kit's git-identity file is not a valid identity (~/.local/share/jkb-container-kit/git-identity on the host: one user.name and one user.email, no control characters, the email with exactly one @) — fix it there and re-run run.sh" ;;
    unreadable) bad "the kit's git-identity file could not be read on the host (~/.local/share/jkb-container-kit/git-identity) — fix it there and re-run run.sh" ;;
    unset)    note "no kit identity configured, so git in here commits only as its own config says and refuses when that is nothing. To set one, on the host: git config --file ~/.local/share/jkb-container-kit/git-identity user.name \"<name>\" and the same with user.email \"<email>\", then re-run run.sh" ;;
    stale)    bad "run.sh's git-identity record predates this start (a start that bypassed run.sh), so whose identity git commits as here is unchecked — re-run run.sh" ;;
    missing)
        # NOT STARTED BY run.sh AT ALL (no JKB_REPO_ROOT, no kit mirror): run by hand, or by
        # mutate-verify.sh against a bare image, where no record can exist -- the kit mirror's rule.
        if [ -z "${JKB_REPO_ROOT:-}" ] && [ ! -d "$DC_CTR_KIT" ]; then
            note "no git-identity record at $DC_HOST_IDENTITY_RECORD -- this container was not started by run.sh, which writes one"
        else
            bad "there is no git-identity record at $DC_HOST_IDENTITY_RECORD, so whose identity git commits as here is unchecked — re-run run.sh and read its 'git identity' step"
        fi ;;
    *)        bad "the git-identity check answered something it does not recognise" ;;
esac

# 4. ...and these must be present, or the container is merely empty rather than confined.
# THE MOUNT, asked of the kernel — and asked about THIS checkout rather than about a path.
#
# Three versions of this, and the middle two are why the wording matters. A hard-coded
# /home/vscode/repos/jkb asserted something about whichever checkout sat there once ~/repos is
# mounted whole. Deriving it from where this script lives went too far the other way and asserted
# that the directory containing the running script contains a Cargo.toml — true by construction on
# every path that can execute this. Then requiring the DECLARED target to itself appear in
# mountinfo failed the harness outright: mutate-verify.sh mounts the repo AT
# /home/vscode/repos/jkb (it cannot mount the parent — in a `jkb task work` session $REPO's parent
# is `.jkb/work`), so /home/vscode/repos is never a mount point there. Measured: every mutation
# reported CAUGHT and then the control failed, so the harness judged nothing.
#
# What actually has to hold is that this checkout sits inside a mount point that is BOTH really
# mounted and declared. Both halves carry weight: mounted, so a repo baked into the image layer
# with the bind dropped fails rather than passing as "confined"; declared, so it is a mount the
# boundary knows about. `EXPECTED` is used deliberately — it has `--declare` folded in by now,
# which is the one mechanism that exists to name exactly this nested case.
ws_mounted=no
while IFS= read -r m; do
    [ -n "$m" ] || continue
    grep -qx "$m" <<<"$EXPECTED" || continue
    case "$mem_repo" in "$m"|"$m"/?*) ws_mounted=yes; break ;; *) ;; esac
done <<<"$actual"
assert "$mem_repo is inside a declared mount point" "$ws_mounted"
# ASKED OF THE KERNEL TOO, with the table already in hand. `[ -d /home/vscode/.jkb ]` was a test
# that `jkb` itself satisfies: `create_dir_all` runs on the parent of JKB_DB at three sites in
# main.rs, so any verb materialises the directory and this printed `ok` in a container where the
# bind was simply absent — a container-local database, a container-local memory store the linker
# happily reports `linked` for, and every write lost on the next rebuild. The boundary check above
# cannot cover it either: `comm -23 actual EXPECTED` reports mounts that are EXTRA, never a
# declared one that is missing.
mem_mounted=no; logs_mounted=no
while IFS= read -r m; do
    [ "$m" = /home/vscode/.jkb/claude-memory ] && mem_mounted=yes
    [ "$m" = /home/vscode/.jkb/logs ] && logs_mounted=yes
done <<<"$actual"
assert "auto-memory and the hook logs are mounted from the host" \
    "$([ "$mem_mounted$logs_mounted" = yesyes ] && echo yes || echo no)"
# ...and NOTHING ELSE of the host's ~/.jkb (D52.8): not its database, not its backups, not the
# daemon's root token. Asked of the filesystem, so a whole-~/.jkb bind that slipped back in fails
# here whatever the mount table is made to say.
kb_hidden=yes; kb_seen=()
for f in /home/vscode/.jkb/jkb.db /home/vscode/.jkb/jkb.db-wal /home/vscode/.jkb/daemon /home/vscode/.jkb/backups; do
    [ -e "$f" ] && { kb_hidden=no; kb_seen+=("$f"); }
done
assert "the operator's database and root token are not in the container${kb_seen[*]:+ (found: ${kb_seen[*]})}" "$kb_hidden"
# NO FORGE TOKEN IS IN THE CONTAINER. The host's CI poller reads GitHub with read-only tokens, one per
# owner under ~/.jkb/github-tokens and the fallback ~/.jkb/github-token, and only on the host: the
# container names a repo key and a commit, never a credential. Asked of the filesystem (-L too, so a
# dangling link counts), whatever bind put it there.
gh_hidden=yes; gh_seen=()
for f in /home/vscode/.jkb/github-token /home/vscode/.jkb/github-tokens; do
    { [ -e "$f" ] || [ -L "$f" ]; } && { gh_hidden=no; gh_seen+=("$f"); }
done
assert "no GitHub token path exists in the container${gh_seen[*]:+ (found: ${gh_seen[*]})}" "$gh_hidden"
# THE CONTAINER CREDENTIAL IS BOUND READ-ONLY (D52.3). Its content is the host's to write.
cred_ro=no
while IFS=' ' read -r _ _ _ _ mp opts _; do
    [ "$mp" = /home/vscode/.jkb-container ] || continue
    case ",$opts," in *,ro,*) cred_ro=yes ;; esac
done <<<"$mountinfo"
assert "the container credential is bound read-only" "$cred_ro"
# THE DROPPED-IMAGES FOLDER IS BOUND FROM THE HOST, READ-ONLY. The Code Factory app copies an image
# dropped or pasted on a terminal into the host's ~/.jkb/drops and types its path here; a session in
# here reads it and never writes it. Asked of the kernel, like the binds above: the boundary check
# reports mounts that are EXTRA, never a declared one that is missing, and a missing one would leave
# every dropped image a path that does not exist in here.
drops_ro=no
while IFS=' ' read -r _ _ _ _ mp opts _; do
    [ "$mp" = /home/vscode/.jkb/drops ] || continue
    case ",$opts," in *,ro,*) drops_ro=yes ;; esac
done <<<"$mountinfo"
assert "the dropped-images folder is bound from the host, read-only" "$drops_ro"
note "$git_ro_binds repository git config/hooks path(s) are bound read-only (D52.11)"

# REMOTE MODE, NOT A DATABASE OF ITS OWN (tasks S6.5). The container reaches the knowledge base only
# through jkb serve on the host. It had its own once — JKB_DB on the jkb-kb-local volume, which
# came up root-owned the first time so every `jkb` verb died creating it — and before that JKB_DB
# pointed through the ~/.jkb bind at the host's database, which a process on each kernel corrupts
# (.container/sqlite-share-probe.py). Both are gone; what is left to hold is that nothing brought
# either back. Remote mode refuses JKB_DB outright, so one set here fails every command anyway —
# asserted by name so the failure says why.
assert "JKB_REMOTE names the host daemon (${JKB_REMOTE:-unset})" \
    "$([ -n "${JKB_REMOTE:-}" ] && echo yes || echo no)"
assert "JKB_DB is not set (the container has no database of its own)" \
    "$([ -z "${JKB_DB:-}" ] && echo yes || echo no)"
# Behind remote mode, jkb-core's own refusals. Asked of the INSTALLED jkb, not of a third copy of
# the filesystem rule: jkb-core refuses a database on a filesystem shared with another kernel and
# any `file:` URI (crates/jkb-core/src/shared_fs.rs). A binary built before a given refusal still
# opens the host's database from in here — a review measured one — so the binary itself is asked.
# Those two probes run with remote mode off for that one process (`env -u JKB_REMOTE`): with it on,
# `--db` is refused before jkb-core sees the path, and they would pass testing nothing.
#
# Two things are conditional, and each for a stated reason:
#   - no `jkb` on PATH is a NOTE: the image does not install one (setup.sh does), and the mutation
#     harness runs this file against that bare image, where two FAILs made its control fail;
#   - the bind refusal is required only when the bind IS a shared filesystem, asked of lib.sh's
#     `shared_fs_kind` (the list shared_fs.rs is checked against). On a native Linux Docker host the
#     bind is same-kernel ext4, where opening is correct and refusing would be the bug.
# The `file:` refusal is required everywhere, because Rust refuses URIs on every filesystem.
kb_lib="$(cd "$(dirname "$0")/.." && pwd)/scripts/lib.sh"
# On the logs bind: a HOST bind, which is what the shared-filesystem refusal is about. ~/.jkb itself is
# no longer one (D52.8).
kb_probe_dir="/home/vscode/.jkb/logs/.verify-refusal-probe-$$"
if ! command -v jkb >/dev/null 2>&1; then
    note "no jkb installed here, so the installed-binary refusal checks did not run (setup.sh installs it)"
else
    kb_uri_refused=no
    if ! kb_out="$(env -u JKB_REMOTE jkb --db "file:$kb_probe_dir/uri.db" ns ls 2>&1)" \
        && grep -q "never \`file:\` URIs" <<<"$kb_out"; then
        kb_uri_refused=yes
    fi
    assert "the installed jkb refuses a file: URI database (rebuild it if not: setup.sh)" "$kb_uri_refused"

    kb_magic="$(stat -f -c %t /home/vscode/.jkb/logs 2>/dev/null || true)"
    kb_kind="$(bash -c '. "$1" && shared_fs_kind "$2"' _ "$kb_lib" "$kb_magic" 2>/dev/null || true)"
    if [ -n "$kb_kind" ]; then
        kb_refused=no
        if ! kb_out="$(env -u JKB_REMOTE jkb --db "$kb_probe_dir/jkb.db" ns ls 2>&1)" \
            && grep -q "refusing to open a database" <<<"$kb_out" \
            && [ ! -e "$kb_probe_dir/jkb.db" ]; then
            kb_refused=yes
        fi
        assert "the installed jkb refuses a database on the $kb_kind host bind (rebuild it if not: setup.sh)" "$kb_refused"
    else
        note "the ~/.jkb/logs bind is not a shared filesystem here (magic ${kb_magic:-unreadable}), so there is nothing for jkb to refuse on it"
    fi
    # ...and the installed jkb is in remote mode: it refuses to name a database at all. Asked without
    # the daemon, which this check must not need (mutate-verify.sh's containers have none).
    # Only with JKB_REMOTE set and JKB_DB unset (asserted above; `env -u` besides): otherwise this jkb
    # is not in remote mode, and the probe would open a database rather than be refused.
    kb_remote=no
    if [ -n "${JKB_REMOTE:-}" ] \
        && ! kb_out="$(env -u JKB_DB jkb --db "$kb_probe_dir/remote.db" ns ls 2>&1)" \
        && grep -q "refused with JKB_REMOTE set" <<<"$kb_out" \
        && [ ! -e "$kb_probe_dir/remote.db" ]; then
        kb_remote=yes
    fi
    assert "the installed jkb is in remote mode and refuses to open a database (rebuild it if not: setup.sh)" "$kb_remote"
fi
rm -rf -- "$kb_probe_dir" "$PWD/file:"

# 5. Egress default-deny. Asserted in BOTH directions: a firewall that blocks everything passes a
#    one-sided test while having broken the container.
# WHAT THE KERNEL HOLDS RIGHT NOW, not what egress happens to do and not what some past raise
# recorded. The two curl probes below both resolve a name, so a dead resolver produces the same
# answers as a deny-all — which is why this does not infer the boundary from them. And it no longer
# reads the RECORD for the state either (D51.1): a record is an event, this is a present-tense
# question, and the file outlives the rules it describes — `docker stop` destroys every chain while
# the file survives, so a container restarted without a successful raise reported the previous
# start's `allowlisted` as healthy. The probe reads the live chains and cannot be stale.
#
# The record still supplies the REASON, which the kernel cannot: that DNS failed, that the snapshot
# was truncated.
# The path and the parser come from egress-lib.sh, which sits beside this script in the checkout
# it runs from (D52.5). Spelling the path here ALSO meant this file ignored the
# JKB_EGRESS_VERDICT override the writer and the other reader both honour.
eg_probe="$(sudo -n /usr/local/bin/egress-status.sh 2>/dev/null)" || eg_probe=""
eg_state="$(kv_field state "$eg_probe")"
eg_v6="$(kv_field v6 "$eg_probe")"
eg_reason="$(verdict_field reason)"
[ -n "$eg_reason" ] || eg_reason="(the raise left no reason)"

# THE OVERRIDE IS READ, NEVER INFERRED (D51.4). This used to be deduced from an `unfiltered` state
# on the reasoning that the entrypoint refuses that state otherwise — which failed both ways. An
# operator who armed it to get past a refusal, then fixed the host, got `allowlisted` and silence:
# nothing reported that the boot gate was still disarmed, which is exactly the condition the
# override's own justification says must never be invisible. And an `unfiltered` state reached by
# any other route (a re-raise on a running container) was BLAMED on a variable that may be 0.
# `docker exec` inherits containerEnv, so the value is right here to be read.
eg_accept="${JKB_EGRESS_ACCEPT_UNFILTERED:-0}"
if [ "$eg_accept" = 1 ]; then
    accept_bad "the egress boot gate is DISARMED: JKB_EGRESS_ACCEPT_UNFILTERED=1, so this container will
       start even with unfiltered egress. Reported every run for as long as it is set — an override
       nobody can see is indistinguishable from a rule that does not exist. Unset it in
       container.json and recreate. (--open will not open a window while this holds.)"
fi

case "$eg_state" in
    allowlisted) ok "the firewall has an allowlist in the live chain (IPv4 bounded, IPv6 $eg_v6)" ;;
    denied)      bad "the live chain denies everything and has no allowlist: $eg_reason" ;;
    # Worded from the evidence this has, not from a cause it assumed. Whether the override is set is
    # reported separately, above, because it is a separate fact.
    # Accepted only when the override is what let it run: without it the entrypoint would have
    # refused, so an unfiltered chain HERE is the operator's stated choice rather than a defect.
    # With the override unset it stays an ordinary failure.
    unfiltered)  eg_bad=bad; [ "$eg_accept" = 1 ] && eg_bad=accept_bad
                 $eg_bad "egress is UNFILTERED in the live chain (IPv6 $eg_v6) and this container is
       running anyway: $eg_reason" ;;
    # No answer at all. The probe reads the live chains, so producing nothing means it could not
    # run — which says nothing about the network and is never read as bounded. This is also what a
    # container started with --entrypoint bash looks like, which is exactly when you most want to
    # be told the firewall's state is unestablished.
    *)           bad "could not establish whether egress is bounded (state=${eg_state:-<none>}).
       egress-status.sh reads the live chains; no answer means it could not run — sudo, the
       sudoers grant, or the image. Last recorded reason: $eg_reason" ;;
esac

# DRIFT between the two is worth saying and is never acted on. The record is what a past raise
# concluded; the chain is what is there. They disagree when a raise died after recording, when two
# raises fought, or when something changed the chain afterwards — each of which an operator wants
# to know about, and none of which changes the answer above.
eg_recorded="$(verdict_field state)"
if [ -n "$eg_recorded" ] && [ -n "$eg_state" ] && [ "$eg_recorded" != "$eg_state" ]; then
    note "the last raise recorded '$eg_recorded' but the live chain is '$eg_state' — the chain
       decides; the record is stale or something changed it afterwards"
fi
if curl -sS -m 6 -o /dev/null https://example.com 2>/dev/null; then
    reach_bad=bad; [ "$eg_accept" = 1 ] && reach_bad=accept_bad
    $reach_bad "egress to a NON-allowlisted host was permitted (example.com)"
else
    ok "egress to a non-allowlisted host is refused"
fi
if curl -sS -m 15 -o /dev/null https://api.anthropic.com/ 2>/dev/null \
   || [ "$(curl -sS -m 15 -o /dev/null -w '%{http_code}' https://api.anthropic.com/ 2>/dev/null)" != "000" ]; then
    ok "egress to an allowlisted host still works"
else
    bad "egress to an allowlisted host is blocked — the firewall is too tight to work in"
fi

# 5b. The one opening to the host: `jkb serve` (design r3.2 H5). The kernel's answer first, for the
#     same reason as above: a daemon that is down and a rule that is missing look identical from a
#     curl.
#
# `wide` is the one that matters most and the one no curl to the daemon's port can see: the daemon
# answers either way, and every OTHER port on the host's loopback answers too. That is also why
# there is no "another host port is refused" probe here. One was written (curl to :7118 expecting a
# refusal) and could not be shown to fire: on a Linux engine a closed host port answers with a
# refusal whether or not the rule is wide, so it passed in exactly the state it existed for. The
# other direction is asserted where it can be — the `wide` state, read from the live sets.
#
# WHERE THE IMAGE SAYS THE DAEMON IS. egress-status.sh runs the image's egress-lib.sh, and this
# script runs the checkout's; after a pull without a rebuild the two can name different ports, and a
# probe of the checkout's port would then blame com.jkb.serve for a rule on another one. So the
# address probed below is the one the kernel's answer was about.
eg_daemon="$(kv_field daemon "$eg_probe")"
daemon_at="$(kv_field daemon_at "$eg_probe")"
[ -n "$daemon_at" ] || daemon_at="$DAEMON_HOST:$DAEMON_PORT"

# THE OVERRIDE, AGAIN (D51.5). With JKB_EGRESS_ACCEPT_UNFILTERED=1 and no firewall at all there is no
# daemon rule either, and that absence is a consequence of the state the operator accepted — so it is
# an accepted failure like the reachability check above, or verify.sh exits 1 and run.sh tells the
# operator to fix something they chose.
dm_bad=bad; [ "$eg_accept" = 1 ] && [ "$eg_state" = unfiltered ] && dm_bad=accept_bad
case "$eg_daemon" in
    port)       ok "the firewall opens the host daemon's port ($daemon_at) and no other host port beyond DNS" ;;
    unresolved) $dm_bad "${daemon_at%:*} did not resolve when the firewall was raised, so no address is open for jkb serve on the host — re-run init-firewall.sh; on Linux add --add-host=${daemon_at%:*}:host-gateway" ;;
    absent)     $dm_bad "the firewall has no rule for jkb serve on the host ($daemon_at), so this container cannot reach the knowledge base" ;;
    wide)       $dm_bad "the host's address is in the egress allowlist, which opens EVERY port on the host's loopback to this container — jkb serve must be reached through its port-only rule alone" ;;
    *)          $dm_bad "could not establish the firewall's opening for jkb serve on the host (daemon=${eg_daemon:-<none>}) — egress-status.sh did not report it; an image built before the opening existed does not, so rebuild: ~/.local/share/jkb-container-kit/kit/.container/run.sh --rm && ~/.local/share/jkb-container-kit/kit/.container/run.sh --build" ;;
esac

# ...and what actually answers. The token is the container credential from the read-only
# ~/.jkb-container bind (D52.8; ~/.jkb holds no token), which is also what the container's `jkb` in
# remote mode will read — so this is the
# whole path a client takes, not just the port. `--noproxy '*'`: this runs outside the nested
# sandbox, and a proxy variable in the environment would test the proxy instead of the rule.
# The header goes through a file descriptor so the token is never in this process's argv.
# The container's own credential (D52.8), on its read-only bind — no longer the host daemon's token
# under ~/.jkb, which the container does not see.
daemon_token="${JKB_REMOTE_TOKEN_FILE:-$HOME/.jkb-container/credential}"
# NO TOKEN IS A FAILURE since the cutover (tasks S6.5): every jkb command in here goes to the daemon,
# so a container that cannot authenticate to it has no knowledge base at all. The one exception is
# a harness that builds a correct container with no host daemon behind it — mutate-verify.sh's
# scratch ~/.jkb, a CI runner — which says so with JKB_VERIFY_NO_DAEMON=1; the kernel's answer
# above is still asserted there. A NOTE then, never silence.
#
# ABSENT, not unreadable. A token that exists but this user cannot read (a uid mismatch across the
# bind) is a failure either way: remote mode cannot authenticate.
if [ ! -e "$daemon_token" ] && [ "${JKB_VERIFY_NO_DAEMON:-0}" = 1 ]; then
    note "there is no daemon token at $daemon_token and JKB_VERIFY_NO_DAEMON=1 says no host daemon is expected, so jkb serve was not asked"
elif [ ! -e "$daemon_token" ]; then
    bad "there is no container credential at $daemon_token, so no jkb command in this container can reach the knowledge base — run ./scripts/setup.sh on the host (it installs com.jkb.serve and writes the credential)"
elif [ ! -r "$daemon_token" ]; then
    bad "the daemon token at $daemon_token exists but this user cannot read it, so remote mode could not authenticate to jkb serve on the host ($(stat -c '%U:%G %a' "$daemon_token" 2>/dev/null || echo 'owner unreadable'))"
else
    daemon_hello="$(curl -sS --noproxy '*' -m 5 \
        -H @<(printf 'Authorization: Bearer %s\n' "$(cat "$daemon_token" 2>/dev/null)") \
        "http://$daemon_at/v1/hello" 2>/dev/null)" || daemon_hello=""
    case "$daemon_hello" in
        *'"protocol"'*)
            ok "jkb serve on the host answers this container, authenticated by the container credential"
            # ...and the INSTALLED jkb gets there too. curl proves the path, not the binary: one built
            # before `JKB_REMOTE` accepted bare host:port reads the address as a URL scheme and fails
            # every command, while the `--db` refusal above passes on it. A read no database is needed
            # for, as setup.sh's activation asks it.
            # Never without JKB_REMOTE: this jkb would then open the database behind the bind — the
            # host's live one, on a native-Linux engine where nothing refuses it. And JKB_REMOTE must
            # name the address curl just reached: the firewall's opening is the IMAGE's, the variable
            # the checkout's, and after a port change without a rebuild they differ — which a
            # reinstall of jkb does not fix.
            jkb_remote_at="${JKB_REMOTE:-}"; jkb_remote_at="${jkb_remote_at#http://}"; jkb_remote_at="${jkb_remote_at%/}"
            if [ -z "$jkb_remote_at" ] || ! command -v jkb >/dev/null 2>&1; then
                :   # asserted above: remote mode unset fails there, no jkb is a note there
            elif [ "$jkb_remote_at" != "$daemon_at" ]; then
                $dm_bad "JKB_REMOTE (${JKB_REMOTE}) is not the address this image's firewall opens ($daemon_at) — the checkout and the image disagree; rebuild the image: ~/.local/share/jkb-container-kit/kit/.container/run.sh --rm && ~/.local/share/jkb-container-kit/kit/.container/run.sh --build"
            else
                if jkb_answer="$(env -u JKB_DB jkb --json mq topic ls 2>&1)"; then
                    ok "the installed jkb reaches jkb serve through JKB_REMOTE"
                else
                    $dm_bad "the installed jkb cannot reach jkb serve through JKB_REMOTE=${JKB_REMOTE:-unset} although curl can — rebuild it (setup.sh): $(head -c 300 <<<"$jkb_answer")"
                fi
            fi
            ;;
        *) $dm_bad "jkb serve on the host does not answer at http://$daemon_at with the token from $daemon_token — is com.jkb.serve running there? Its log is ~/.jkb/serve.log on the host; a VS Code port forward holding ${daemon_at##*:} on the host is one measured cause" ;;
    esac
fi

# 6. The inner posture. `check` is the drift rule from D48; here it also proves the posture
#    survived being installed into a fresh container HOME.
if "$kit_dc/scripts/auto-mode.sh" check >/dev/null 2>&1; then
    ok "Claude Code posture is intact"
else
    bad "Claude Code posture is NOT intact (scripts/auto-mode.sh check)"
fi

# 7. The declared extensions are actually installed. This is the assertion the failure that
#    prompted it did not have: VS Code's own install failed with ECONNREFUSED against the egress
#    firewall, logged it, and carried on — so `postCreate` went green with neither extension
#    present and the Claude Code extension, which is most of what this container is for, simply
#    absent. A non-fatal log line is not a guard.
#
#    Asked of the server, not of a directory listing: `--list-extensions` is what VS Code itself
#    considers installed, where a directory can be left behind by a failed install.
#
#    SKIPPED where there is no VS Code server — `run.sh`, a plain docker run and
#    mutate-verify.sh all build a correct container with no VS Code in it. The skip is printed
#    rather than silent.
#
#    THE TWO CONDITIONS ARE NOT THE SAME ONE, and the comment here used to claim they were. That
#    was true under Dev Containers, where the server was unpacked BEFORE postCreate. Now VS Code
#    installs its server when you ATTACH, which is after setup.sh has run — so setup.sh legitimately
#    finds no server and installs nothing, and by the time this runs on a later `run.sh` the server
#    exists and has nothing in it. They evaluate at different times and routinely disagree, which is
#    the ordinary state of every container between attaching and running install-extensions.sh.
#    Failing there aborted `run.sh` under `set -e` and printed "rebuild the container" — advice that
#    returns you to exactly that state. So the never-installed case REPORTS; a server that has
#    extensions but is missing a declared one is still a failure, because that is the original bug.
code_server="$(ls -d "$HOME"/.vscode-server/bin/*/bin/code-server 2>/dev/null | head -1 || true)"
if [ -z "$code_server" ]; then
    echo "  skip no VS Code server in this container — extensions not checked (not a VS Code launch)"
else
    installed="$("$code_server" --server-data-dir "$HOME/.vscode-server" --list-extensions 2>/dev/null || true)"
    declared="$(dc_extensions "$here_dc/container.json")"
    # ...plus the extension this repo builds itself, which is not in that list and cannot be: it is
    # not on the marketplace. It was absent from every container ever built precisely because
    # nothing declared it, so nothing checked it. Appended rather than checked separately so the
    # one matcher the self-test exercises covers it too.
    if local_ext="$(dc_local_extension "$mem_repo")"; then
        declared="$declared"$'\n'"$local_ext"
    fi
    missing="$(missing_extensions "$declared" "$installed")"
    present="$(printf '%s\n' "$installed" | grep -c . || true)"
    if [ -z "$missing" ]; then
        ok "every declared VS Code extension is installed ($present present)"
    elif [ "$present" -eq 0 ]; then
        # Nothing at all has been installed into this server, which is what attaching leaves behind
        # — not a broken install. The remedy is a command, and it is the command that exists for it.
        echo "  note this VS Code server has no extensions yet — attaching does not install them."
        echo "       Run  /usr/local/lib/jkb-container/.container/install-extensions.sh (from the repo)  from a terminal in the attached window."
    else
        bad "declared extensions are not installed:$missing — $present other(s) are, so this is not the
       never-installed state. Run /usr/local/lib/jkb-container/.container/install-extensions.sh (from the repo) from an attached terminal; if it
       reports one was not staged into the image, rebuild: ~/.local/share/jkb-container-kit/kit/.container/run.sh --rm && ~/.local/share/jkb-container-kit/kit/.container/run.sh --build"
    fi
fi

# 8. The server's Machine settings carry vscode-machine-settings.json — above all `files.exclude`
#    for `target/`, without which an extension's `workspaceContains` probe walks the host's build
#    output over VirtioFS and holds the host VM at 100% of a core while `docker stats` reads ~4%
#    (measured; see dc_machine_settings_path in lib.sh). Same skip and same never-installed note as
#    assertion 7, for the same reason: both are written by install-extensions.sh, after attach.
if [ -n "$code_server" ]; then
    machine_settings="$(dc_machine_settings_path)"
    if ! unset_keys="$(dc_machine_settings_missing "$machine_settings" "$here_dc/vscode-machine-settings.json")"; then
        bad "$machine_settings is not plain JSON, so whether it carries vscode-machine-settings.json cannot be read.
       Merge that file into it by hand (Preferences: Open Remote Settings), removing comments."
    elif [ -z "$unset_keys" ]; then
        ok "VS Code machine settings carry vscode-machine-settings.json"
    elif [ ! -s "$machine_settings" ]; then
        echo "  note this VS Code server has no machine settings yet — attaching does not write them."
        echo "       Run  /usr/local/lib/jkb-container/.container/install-extensions.sh (from the repo)  from a terminal in the attached window."
    else
        bad "VS Code machine settings are missing or override: $(printf '%s' "$unset_keys" | tr '\n' ' ')— run
       /usr/local/lib/jkb-container/.container/install-extensions.sh (from the repo) from an attached terminal, then Developer: Reload Window"
    fi
fi

# 9. Cargo links with lld (the Dockerfile's CARGO_TARGET_*_RUSTFLAGS; measurement and reasons
#    there). Asserted on a LINKED BINARY rather than on the environment, because the ways this
#    fails are all silent: a RUSTFLAGS or CARGO_ENCODED_RUSTFLAGS export overrides the per-target
#    flags and cargo quietly links with GNU ld, and an image built without the ENV does the same.
#    The binary's .comment section says which linker actually ran. A probe crate with no
#    dependencies, built offline into its own target dir so it touches neither the network nor the
#    shared target volume, under the pinned toolchain (rust-toolchain.toml copied in) with
#    auto-install off, so a container whose toolchain is not installed yet skips instead of
#    reaching for the network the firewall refuses.
lld_repo="$(cd "$here_dc/.." && pwd)"
if ! command -v cargo >/dev/null 2>&1 || ! command -v readelf >/dev/null 2>&1; then
    echo "  skip no cargo or readelf here — the linker was not checked"
elif ! (cd "$lld_repo" && RUSTUP_AUTO_INSTALL=0 rustc --version) >/dev/null 2>&1; then
    echo "  skip the pinned Rust toolchain is not installed yet — the linker was not checked"
else
    lld_probe="$(mktemp -d)"
    mkdir -p "$lld_probe/src"
    printf '[package]\nname = "lldprobe"\nversion = "0.0.0"\nedition = "2021"\n' > "$lld_probe/Cargo.toml"
    printf 'fn main() {}\n' > "$lld_probe/src/main.rs"
    cp "$lld_repo/rust-toolchain.toml" "$lld_probe/"
    lld_rc=0
    lld_err="$(cd "$lld_probe" && RUSTUP_AUTO_INSTALL=0 CARGO_TARGET_DIR="$lld_probe/target" \
               cargo build --offline -q 2>&1)" || lld_rc=$?
    lld_comment="$(readelf -p .comment "$lld_probe/target/debug/lldprobe" 2>/dev/null || true)"
    case "$(linker_verdict "$lld_rc" "$lld_comment")" in
        lld)     ok "cargo links with lld ($(printf '%s\n' "$lld_comment" | grep -o 'Linker:.*' | head -1 | cut -c1-40))" ;;
        other)   bad "cargo linked the probe crate WITHOUT lld — check for RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS
       overriding CARGO_TARGET_*_RUSTFLAGS, or an image built before the Dockerfile set them
       (rebuild: ~/.local/share/jkb-container-kit/kit/.container/run.sh --rm && ~/.local/share/jkb-container-kit/kit/.container/run.sh --build)" ;;
        *)       bad "the probe crate did not build, so no link here works either:
       $(printf '%s' "$lld_err" | tail -3)" ;;
    esac
    rm -rf "$lld_probe"
fi

# 10. pnpm's store is on the repos mount (the Dockerfile's pnpm_config_store_dir; measurement and
#     reasons there). Asserted on pnpm's OWN ANSWER rather than on the environment: a spelling pnpm
#     ignores leaves the variable set and every worktree copying its packages again, silently. Asked
#     in the checkout's ui/, whose package.json pins the pnpm version corepack runs; a container that
#     cannot run that pnpm yet (corepack has not fetched it) skips rather than failing.
pnpm_want="/home/vscode/repos/.pnpm-store"
pnpm_ui="$(cd "$here_dc/.." && pwd)/ui"
if [ "${pnpm_config_store_dir:-}" != "$pnpm_want" ]; then
    bad "pnpm_config_store_dir is [${pnpm_config_store_dir:-}], not $pnpm_want — every worktree's node_modules is a full copy
       (rebuild: ~/.local/share/jkb-container-kit/kit/.container/run.sh --rm && ~/.local/share/jkb-container-kit/kit/.container/run.sh --build)"
elif ! command -v pnpm >/dev/null 2>&1 || [ ! -f "$pnpm_ui/package.json" ]; then
    echo "  skip no pnpm or no ui/ checkout here — pnpm's store was not checked"
elif ! pnpm_store="$(cd "$pnpm_ui" && COREPACK_ENABLE_DOWNLOAD_PROMPT=0 pnpm store path 2>/dev/null)"; then
    echo "  skip pnpm did not run here (corepack may not have fetched the pinned version) — its store was not checked"
else
    case "$pnpm_store" in
        "$pnpm_want" | "$pnpm_want"/*) ok "pnpm's store is on the repos mount ($pnpm_store), so worktrees hard-link their packages" ;;
        *) bad "pnpm store path is $pnpm_store, not under $pnpm_want — pnpm ignored pnpm_config_store_dir, so every worktree copies its packages" ;;
    esac
fi

# THE DENY LIST STILL FITS IN ONE ARGV. This is the container's health report, and it said nothing
# about the one state in which NO Bash tool call works: Claude Code's sandbox profile enumerates
# every session transcript into a single argv, Linux caps one argument at MAX_ARG_STRLEN, and a
# container over that limit fails every Bash call at spawn with E2BIG and nothing in the message
# naming transcripts. run.sh sweeps before getting here -- and discards the result with `|| true`,
# deliberately, because a deny list slightly too long must not abort a start. So the sweep's warning
# scrolls past several steps earlier and the operator reads a green verify. The question belongs
# where the operator is looking.
#
# ASKED BY RUNNING THE SWEEP'S OWN DRY RUN, never by re-deriving the arithmetic here: `--dry-run`
# moves nothing, and since round 3 it returns non-zero when the tree AS IT STANDS is over budget
# — not when the plan would fail to reach it, which is a verdict about a tree that does not exist. One definition of the budget, one of the projection, and this file asks rather than
# answers.
#
# `accept_bad`, NOT `bad`, for the unreclaimable floor. The workflow harness's run journals are
# never archived and .claude-state is a volume, so past roughly 199 of them no sweep can bring the
# tree under budget -- that is a condition to report and act on, not a broken boundary, and this
# file's two exit codes exist to tell those apart.
# `dirname "$0"`, the same idiom the egress-lib source at the top of this file uses: the sweep is
# this script's sibling, and asking for it through a repo root this file does not otherwise compute
# is one more thing to get wrong.
sweep_sh="$(dirname "$0")/sweep-transcripts.sh"
if [ -f "$sweep_sh" ]; then
    # THE KEEP LIST IS AN INPUT TO THIS MEASUREMENT, not a detail of the caller. `--dry-run` asks the
    # real sweep what it WOULD do, and what it would do depends on which sessions it must not touch:
    # protected files cannot be archived, so a missing keep list makes the tree look more reclaimable
    # than it is. The verdict flips with it -- `beyond` (live sessions hold this down, waiting is the
    # remedy) becomes `over` (archive harder) -- and `over`'s text then rules out the floor BY NAME
    # while the floor is the actual cause. run.sh exports it; a hand-run inside the container, which
    # is the route run.sh's own failure text recommends, had nothing to export it.
    #
    # SET-BUT-EMPTY IS AN ANSWER. run.sh passes an empty list on purpose for a container that was not
    # running -- nothing inside it can be live -- so `set` and `unset` cannot be collapsed, and the
    # test is `${VAR+set}` rather than `-n "$VAR"`.
    #
    # ASKED THE SAME WAY run.sh ASKS. `--live-ids` applies one rule in one place
    # (crates/jkb-cli/src/transcripts.rs); deriving the list here by any other route would be a third
    # answer to "which sessions are live" with nothing keeping the three in step.
    sweep_keep_note=""
    if [ -n "${JKB_KEEP_SESSIONS+set}" ]; then
        : # supplied by our caller, and authoritative even when empty
    # THE PINNED, ROOT-OWNED jkb, not whatever is first on PATH: this runs unsandboxed, and the jkb
    # on PATH lives in ~/.cargo/bin, which the sandbox can write (review round 7). The pinned copy is
    # the one the harness hooks run, for the same reason.
    elif sweep_live="$(/usr/local/lib/jkb-hook/jkb notify sessions --live-ids 2>/dev/null)"; then
        JKB_KEEP_SESSIONS="$(printf '%s' "$sweep_live" | tr '\n' ' ')"
        export JKB_KEEP_SESSIONS
    else
        sweep_keep_note="
       NOTE: no keep list. Nobody passed \$JKB_KEEP_SESSIONS and jkb could not be asked which
       sessions are live, so this measurement archives files the real sweep protects and reads
       MORE reclaimable than the container is. A binding floor can reach this arm in that state."
    fi
    sweep_dry="$(bash "$sweep_sh" --dry-run 2>&1)"; sweep_dry_rc=$?
    # THE LAST LINE, not the whole of it. The sweep says several things on the way to its verdict and
    # the verdict is the last of them; flattening all of it into one `ok`/`FAIL` produced a line
    # nobody finishes reading, which for an operator-facing report is the same as saying nothing.
    sweep_tail="$(tail -n 1 <<<"$sweep_dry")"
    # CLASSIFIED ON WHAT THE SWEEP SAID, not on the fact that it said something. Every arm below
    # used to hang off `rc != 0` meaning "over budget", and the sweep returns non-zero for things
    # that are not about the budget at all: an archive that resolves inside the root (rc 1, and the
    # only line is the containment refusal), a `transcript_resolve` failure (rc 1, no output at all,
    # so `sweep_tail` is empty), a syntax error or an unreadable file (rc 2, bash's own message).
    # Each of those printed "the transcript deny list is over budget — <unrelated text or nothing>"
    # followed by a sentence asserting an archiving pass that never happened.
    sweep_v="$(sweep_verdict "$sweep_dry_rc" "$sweep_dry")"
    if [ "$sweep_v" = healthy ]; then
        ok "the transcript deny list fits in one argv — $sweep_tail"
    elif [ "$sweep_v" = unmeasured ]; then
        # A SWEEP THAT FOUND NO TREE IS NOT A MEASURED PASS. It exits 0 for "nothing to sweep", and
        # the arm above printed `ok the transcript deny list fits in one argv` over a budget nobody
        # measured — the exact rule the sweep's own header states and that broke: a sweep that
        # cannot find its subject must not look successful. Reachable when `$CLAUDE_BASE/projects`
        # is missing AND a settings layer enumerates transcripts: on the shipped posture the sweep
        # stands down before it looks for the tree, and a missing default link is caught instead
        # by the ~/.claude/projects link check earlier in this file (review round 12).
        #
        # "DOES NOT EXIST" ONLY, and not "no transcripts". A root that exists and is EMPTY has been
        # measured: the deny list is zero bytes and Bash can spawn — which is every freshly created
        # container. Failing that too, as the first version of this arm did, reddens the verify on
        # a healthy new container, and a gate that cries on the happy path is a gate people learn
        # to skip. The difference is whether there was a subject, not whether it had anything in it.
        bad "the transcript deny list was never measured — $sweep_tail
       The sweep found no tree to look at, so nothing here says whether Bash can spawn. Check that
       ~/.claude/projects exists and points into the state volume."
    elif [ "$sweep_v" = unanswerable ]; then
        bad "the transcript sweep could not answer whether the deny list fits in one argv (exit $sweep_dry_rc) — ${sweep_tail:-it printed nothing}
       This is not a budget verdict: the sweep did not get far enough to give one. Run
       .container/sweep-transcripts.sh --dry-run by hand and read what it says."
    elif [ "$sweep_v" = beyond ]; then
        # THE SWEEP'S OWN SENTENCE, not a second copy of it. This kept its own enumeration of what
        # cannot be reclaimed, and went stale the moment a third term was added: it told the
        # operator to delete run journals when the real answer, half an hour after a swarm, is to
        # wait for the recency window to lapse.
        accept_bad "the transcript deny list cannot be brought under budget by archiving at all
       $(printf '%s' "$sweep_dry" | grep -F 'no sweep can remove' | head -1)
       Nothing this sweep can do changes that. If the reason given above lapses, waiting is the
       remedy; otherwise remove finished runs' journal.jsonl by hand or widen the budget —
       .container/README.md has the numbers."
    else
        bad "the transcript deny list is over budget — $sweep_tail$sweep_keep_note
       Every Bash tool call in this container may fail at spawn with E2BIG, with nothing in the
       message naming transcripts. This is a --dry-run, so it says what IS there and not what the
       start sweep managed. With a keep list, a binding floor is NOT among the causes — that
       produces the arm above, not this one — so what is left is a start sweep that could not write its archive (look for
       \`could not create\` in the scroll-back), an archive refusing colliding destinations
       (\`mv: not replacing\`), and transcripts arriving since the sweep ran. Check
       ~/.claude-state/transcript-archive is writable and holds no entry with the same relative path
       as a live session's transcript."
    fi
else
    bad "there is no sweep-transcripts.sh beside this script, so nothing bounds the Bash sandbox deny list"
fi

echo
echo "  note: that the sandbox actually ENGAGES for a tool call is not asserted here — it needs a"
echo "  live session. Inside one, run:  ./scripts/auto-mode.sh sandboxed   (control + canary, no"
echo "  cost; do NOT use printenv CLAUDE_CODE_SANDBOXED, which was unset on a host whose sandbox"
echo "  was provably enforcing), or"
echo "  ./scripts/auto-mode.sh probe   for the full write/egress/credential probe."
echo
# TWO KINDS OF FAILURE, TWO EXIT CODES (D51.5). One code meant both "the boundary is broken" and
# "this container is in a state you deliberately configured", and run.sh gated --open on it — so a
# host using the documented escape could never open a window, and the message told it to fix a
# condition the design REQUIRES to keep failing. The failure is still reported every run, at full
# volume; what changes is that a caller can tell the two apart.
#   1  a real failure
#   3  the only failures are ones this container tolerates rather than a broken boundary
if [ "$fail" -ne 0 ]; then
    printf '\033[31m%d failed\033[0m, %d passed\n' "$fail" "$pass"
    if [ "$accepted_failure" -ne 0 ] && [ "$fail" -eq "$accepted_failure" ]; then
        printf 'every failure above is one this container tolerates rather than a broken boundary.\n' 
        exit 3
    fi
    exit 1
fi
printf '\033[32mall %d container checks passed\033[0m\n' "$pass"
