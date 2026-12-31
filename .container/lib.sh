#!/usr/bin/env bash
# Shared by verify.sh (inside the container) and check-config.sh (on the host, in ./scripts/
# check.sh). It exists for one reason: the mount boundary must be READ THE SAME WAY by the runtime
# check and the gate that reviews it. check-config.sh's stated job is "the derivation verify.sh
# depends on still yields the right mounts", and it was doing that against its own verbatim copy
# of the jq — so it would have gone on passing while verify.sh's copy was broken or deleted.
#
# Sourced, never executed: no `set -e` here, so a caller's own shell options are left alone.

# container.json permits // comments; strip them the way the spec's parsers do.
dc_strip() { sed 's://.*$::' "$1"; }

# Dev Containers' variable syntax, with ONE deliberate difference: an unset ${localEnv:VAR} is a
# hard error here, where Dev Containers substitutes the empty string. That default is how
# `source=${localEnv:HOME}/repos` quietly becomes `source=/repos` — a different host directory,
# mounted into the container, with nothing to notice it. A boundary must not be able to move
# because a variable was not set.
#
# It RETURNS 1 rather than calling `die`, which is run.sh's and does not exist here: lib.sh is
# sourced by scripts with and without `set -e`, so a helper that exits would take a caller's shell
# down with it. run.sh wraps its calls with `|| die`.
dc_subst() { # dc_subst <string> <repo-root>
    local s="$1" root="$2" var val
    s="${s//\$\{localWorkspaceFolderBasename\}/$(basename "$root")}"
    s="${s//\$\{localWorkspaceFolder\}/$root}"
    while [[ "$s" =~ \$\{localEnv:([A-Za-z_][A-Za-z0-9_]*)\} ]]; do
        var="${BASH_REMATCH[1]}"
        if [ -z "${!var+set}" ]; then
            printf 'container.json references ${localEnv:%s}, which is not set\n' "$var" >&2
            return 1
        fi
        val="${!var}"
        s="${s//\$\{localEnv:$var\}/$val}"
    done
    printf '%s' "$s"
}

# THE DOCKER SECURITY FLAGS THE CONTAINER DECLARES, substituted, one argument per line (D52.6).
#
# container.json's `runArgs` is the declaration; run.sh has always derived from it, and
# mutate-verify.sh's HEALTHY re-typed it by hand. That is what let commit 8266a2b add
# `systempaths=unconfined` to the declaration while the harness went on starting — and certifying —
# a container without it, under a step named "The container is what it claims to be". It had
# silently omitted `--pids-limit 4096` since the day that was declared, which nobody had noticed at
# all.
#
# So the control's flags are READ from the declaration. `--user` comes with it (dc_remote_user)
# because it is the same kind of fact and run.sh already derives it: bubblewrap cannot create a
# namespace as root, so a harness running as a different user from the real container is not a
# control either. What mutate-verify.sh still spells by hand is only its own scratch binds, which
# are deliberately NOT container.json's mounts.
# EMPTY IS A REFUSAL, AND IT LIVES HERE rather than in a caller. A `while` loop that never runs its
# body exits 0, so an absent or unreadable `runArgs` used to leave this function reporting success
# with no output — and run.sh's `|| die` therefore could not fire, so the launcher that starts the
# container people attach to would build a `docker run` line with no seccomp profile, no
# `systempaths=unconfined`, no `NET_ADMIN` and no pid limit, and say nothing was wrong.
# mutate-verify.sh refused that state and run.sh did not, which is a rule two callers had to
# remember and one did. There is no legitimate empty here: `runArgs` IS this container's security
# configuration.
#
# The jq is read through `$( )` too, so "container.json does not parse" and "it declares no
# runArgs" arrive as different messages instead of as one empty stream — inside the very function
# the rule above is written over. (A malformed container.json also empties the mount and env
# readers, and there is still no single `jq empty` above `docker_args`' dispatch to catch all
# three at once; that is filed, not fixed here.)
dc_run_args() { # dc_run_args <container.json> <repo-root>  -> one docker argument per line
    local raw line sub
    [ -r "$1" ] || { printf 'container.json is not readable: %s\n' "$1" >&2; return 1; }
    raw="$(dc_strip "$1" | jq -r '(.runArgs // [])[]' 2>/dev/null)" \
        || { printf 'container.json does not parse: %s\n' "$1" >&2; return 1; }
    if [ -z "$raw" ]; then
        printf 'container.json declares no runArgs: %s\n' "$1" >&2
        return 1
    fi
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        sub="$(dc_subst "$line" "$2")" || return 1
        printf '%s\n' "$sub"
    done <<<"$raw"
}

# The environment the container declares, substituted, one `KEY=VALUE` per line.
#
# It is on the DECLARATION side of the line that decides what a control container must copy. The
# control copies everything that is a property of the declaration — `runArgs`, `remoteUser`,
# `containerEnv` — and supplies its own only for what is a property of the HOST'S DATA, which is
# the mount sources: the real ~/repos and ~/.jkb become the harness's scratch binds. `containerEnv`
# names container paths, never host ones, so there is nothing about it for a harness to substitute.
#
# Unlike runArgs, empty is legitimate: a container may declare no environment. Unreadable is not.
dc_container_env() { # dc_container_env <container.json> <repo-root>  -> one KEY=VALUE per line
    local raw line sub
    [ -r "$1" ] || { printf 'container.json is not readable: %s\n' "$1" >&2; return 1; }
    raw="$(dc_strip "$1" | jq -r '(.containerEnv // {}) | to_entries[] | "\(.key)=\(.value)"' 2>/dev/null)" \
        || { printf 'container.json does not parse: %s\n' "$1" >&2; return 1; }
    [ -n "$raw" ] || return 0
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        sub="$(dc_subst "$line" "$2")" || return 1
        printf '%s\n' "$sub"
    done <<<"$raw"
}

# dc_protected_env <Dockerfile> <container.json> -> every environment NAME the container sets, one per
# line: the Dockerfile's ENV keys and container.json's containerEnv keys. Claude Code puts a settings
# file's `env` into every session's environment, OVER these, and a repo's .claude/settings*.json is in
# the checkout the host shares: an `env.PATH` written for the Mac replaced the image's PATH in every
# container session, so `jkb` stopped resolving by name and the attest hook, which approves only the
# bare `jkb` word, asked about every call (2026-10-02, measured by another session). verify.sh and
# check-config.sh refuse a settings `env` that names one of these, or one of the floor of names the
# transcript hook reads its boundary from (HOME, TMPDIR, CLAUDE_CONFIG_DIR, CLAUDE_PROJECT_DIR). Refuses (rc 1) when either file
# yields nothing, so a broken parse is not read as "nothing to protect".
dc_protected_env() { # dc_protected_env <Dockerfile> <container.json>
    local names
    # Readable first, like dc_remote_user: without pipefail an unreadable file reached jq as empty
    # input, which answers 0 (review round 17).
    [ -r "$1" ] && [ -r "$2" ] || { echo "dc_protected_env: cannot read $1 or $2" >&2; return 1; }
    names="$( { awk '
        /^ENV[[:space:]]/ { on = 1; sub(/^ENV[[:space:]]+/, "") }
        on {
            line = $0; cont = (line ~ /\\[[:space:]]*$/); sub(/\\[[:space:]]*$/, "", line)
            n = split(line, w, /[[:space:]]+/)
            for (i = 1; i <= n; i++) if (w[i] ~ /^[A-Za-z_][A-Za-z0-9_]*=/) { sub(/=.*/, "", w[i]); print w[i] }
            if (!cont) on = 0
        }' "$1"
        } 2>/dev/null | sort -u)"
    # The containerEnv half read ON ITS OWN, with its status: piped into the same list, a container.json
    # that did not parse dropped every one of its names and the whole still answered 0 (review round 16).
    local ce
    ce="$(dc_strip "$2" | jq -r '(.containerEnv // {}) | keys[]' 2>/dev/null)" \
        || { echo "dc_protected_env: $2 does not parse, so its containerEnv names could not be derived" >&2; return 1; }
    # ...AND A FLOOR the image never declares, because the transcript hook and the sweep take their
    # boundary from these: a settings env.TMPDIR=$HOME made the home a temp root in the write allow
    # list, and env.CLAUDE_CONFIG_DIR moved the transcript tree the hook guards (review round 22).
    names="$(printf '%s\n%s\nHOME\nTMPDIR\nCLAUDE_CONFIG_DIR\nCLAUDE_PROJECT_DIR\n' "$names" "$ce" | grep -v '^$' | sort -u)"
    grep -qx PATH <<<"$names" || { echo "dc_protected_env: no ENV PATH found in $1, so the protected names could not be derived" >&2; return 1; }
    printf '%s\n' "$names"
}

# Which settings files set an `env` key the container itself sets, one `<file>\t<KEY>` per line.
# <names> is dc_protected_env's list. ONE copy, here, for verify.sh's runtime check and check-config's
# review-time one (review round 20: check-config had re-spelt it inline). A file that is not valid JSON is skipped, as Claude Code skips
# it; its key is not in force.
settings_env_shadows() { # settings_env_shadows <names, one per line> <settings file>...
    local names="$1" f k; shift
    for f in "$@"; do
        [ -f "$f" ] || continue
        while IFS= read -r k; do
            [ -n "$k" ] && grep -qxF -- "$k" <<<"$names" && printf '%s\t%s\n' "$f" "$k"
        done <<<"$(HOME=/dev/null jq -r '(.env // {}) | keys[]?' "$f" 2>/dev/null)"
    done
}

# READ A REFUSING PRODUCER THROUGH `$( )`, NEVER THROUGH `< <( )`. `dc_subst`, `dc_run_args`,
# `dc_container_env` and run.sh's `docker_args` all REFUSE — that is the whole point of the unset-${localEnv:…} error
# above — and bash discards a process substitution's exit status, so a refusal inside one kills
# only the subshell while the reading loop keeps whatever was emitted before it. These producers
# emit as they go, so what the caller is left holding is not nothing (which every caller checks
# for) but a TRUNCATED list: a container started without the mounts or the security flags it
# declares, a fingerprint taken over half a declaration, a control certified without the flag it
# was assembled to carry. Command substitution propagates the status; check-config.sh fails the
# gate on a `< <(` reading any of the three, so this is a rule the checker keeps rather than one
# each call site has to remember.

# The user the container runs as, or empty when it declares none.
dc_remote_user() { # dc_remote_user <container.json>
    # REFUSES IN ITS OWN RIGHT, like dc_container_env beside it. This was a bare pipe with both
    # errors suppressed, which refuses only because every caller happens to set `pipefail` -- and
    # THIS FILE SETS NO SHELL OPTIONS, so that is a rule every present and future caller has to
    # remember, in a reader whose empty output is a legitimate answer ("declares no remoteUser").
    # Sourced into a shell without pipefail it answered 0-with-no-output for a file it could not
    # read, i.e. "could not tell" spelled exactly like "declares nothing".
    #
    # (The claim first written here -- that verify.sh's refusal branch was already unreachable --
    # was WRONG: verify.sh sets pipefail too. What is true is that nothing in the reader made it
    # so, and the two siblings that do this explicitly are the ones to match.)
    [ -r "$1" ] || { printf 'container.json is not readable: %s\n' "$1" >&2; return 1; }
    local out
    out="$(dc_strip "$1" | jq -r '.remoteUser // empty' 2>/dev/null)" \
        || { printf 'container.json does not parse: %s\n' "$1" >&2; return 1; }
    printf '%s' "$out"
}

# Every mount point the container declares, one per line, sorted.
#
# The devcontainer spec allows a mount as either a comma-separated string or an object, and the
# two are interchangeable at any time, so both are read — handling only strings would turn a
# purely cosmetic edit of container.json into a container that cannot verify itself.
dc_mount_targets() { # dc_mount_targets <container.json>
    dc_strip "$1" 2>/dev/null \
      | jq -r '(.mounts // [])
               | .[]
               | if type == "string" then capture("target=(?<t>[^,]+)").t else .target end' \
        2>/dev/null | sort -u
}

# `<source>|<type>` for every declared mount, so a caller can tell a host bind (which reaches the
# host filesystem and must be reviewed) from a named volume (which cannot).
dc_mount_sources() { # dc_mount_sources <container.json>
    dc_strip "$1" 2>/dev/null \
      | jq -r '(.mounts // [])
               | .[]
               | if type == "string"
                 then (capture("source=(?<s>[^,]+)").s + "|" + ((capture("type=(?<t>[^,]+)") // {t:"bind"}).t))
                 else ((.source // "") + "|" + (.type // "bind")) end' \
        2>/dev/null
}

# Every declared mount as ONE docker `--mount` spec per line. The string form already IS that
# syntax (comma-separated key=value), so it passes through; the object form is joined into it.
#
# It lives here beside the other three readers of `.mounts` rather than in run.sh, which is the
# only caller: all four have to agree about the string-vs-object spelling the spec allows at any
# time, and a fourth private copy of that rule is how the thing that APPLIES the mount list comes
# to disagree with the thing that VERIFIES it.
# The declaration's human name, and the Dockerfile it names. Both exist so that `name` and `build`
# are keys something actually READS — they were listed as consumed while nothing looked at either,
# which made "every key in container.json is applied by run.sh" a true sentence about two inert
# declarations. Each falls back to what run.sh used to hard-code, so a file omitting them behaves
# exactly as before rather than breaking.
dc_name() { # dc_name <container.json>
    local n; n="$(dc_strip "$1" 2>/dev/null | jq -r '.name // empty' 2>/dev/null)"
    printf '%s' "${n:-jkb dev container}"
}

dc_dockerfile() { # dc_dockerfile <container.json>
    local f; f="$(dc_strip "$1" 2>/dev/null | jq -r '.build.dockerfile // empty' 2>/dev/null)"
    printf '%s' "${f:-Dockerfile}"
}

dc_mount_specs() { # dc_mount_specs <container.json>
    dc_strip "$1" 2>/dev/null \
      | jq -r '(.mounts // [])[]
               | if type == "string" then .
                 else ([to_entries[] | "\(.key)=\(.value)"] | join(",")) end' \
        2>/dev/null
}

# The declared type for one target, or empty if it is not declared.
dc_type_for_target() { # dc_type_for_target <container.json> <target>
    dc_strip "$1" 2>/dev/null \
      | jq -r --arg want "$2" '(.mounts // [])
               | .[]
               | if type == "string"
                 then {t: capture("target=(?<t>[^,]+)").t, k: ((capture("type=(?<k>[^,]+)") // {k:"bind"}).k)}
                 else {t: (.target // ""), k: (.type // "bind")} end
               | select(.t == $want) | .k' \
        2>/dev/null | head -1
}

# Every VS Code extension the container declares, one per line, exactly as written — normally
# `publisher.name@version`.
#
# ONE list, read four times: the Dockerfile fetches these at build time, setup.sh installs them
# from disk, check-config.sh asserts each is version-pinned, and verify.sh asserts each is
# actually present. Restating it in any of those would be the two-lists-that-must-agree defect
# that already went stale once in verify.sh's mount set.
dc_extensions() { # dc_extensions <container.json>
    dc_strip "$1" 2>/dev/null \
      | jq -r '(.customizations.vscode.extensions // [])[]' 2>/dev/null
}

# `<publisher>.<name>` and `<version>` for one declared entry, tab-separated; empty if it carries
# no `@version`. An unpinned entry is a hard error at every call site rather than a default,
# because the fallback for "no matching local VSIX" is a marketplace download, and that download
# is refused by the egress firewall — silently, as a non-fatal log line nothing gates on.
dc_extension_split() { # dc_extension_split <publisher.name@version>
    case "$1" in
        *@*) printf '%s\t%s\n' "${1%@*}" "${1##*@}" ;;
        *)   return 1 ;;
    esac
}

# The `publisher.name` of the extension this repo BUILDS ITSELF, or nothing when it has none.
# It is deliberately NOT in container.json: that list is what VS Code downloads from the
# marketplace, and this extension is not published there. Which is exactly why the jkb side panel
# was absent from every container ever built — nothing installed it, nothing declared it, and so
# nothing could assert it either. setup.sh builds and installs it; verify.sh asserts the result;
# both ask HERE, so neither can drift from the package that defines the id.
dc_local_extension() { # dc_local_extension <repo-root>
    local pkg="$1/ui/vscode/package.json" publisher name
    [ -f "$pkg" ] || return 1
    publisher="$(jq -r '.publisher // empty' "$pkg" 2>/dev/null)"
    name="$(jq -r '.name // empty' "$pkg" 2>/dev/null)"
    [ -n "$publisher" ] && [ -n "$name" ] || return 1
    printf '%s.%s\n' "$publisher" "$name"
}

# The VS Code server's MACHINE settings: the scope that applies to every folder opened in this
# container and to nothing on the host. It is where vscode-machine-settings.json lands, because
# `customizations.vscode.settings` in container.json would be read by nothing — attaching ignores
# `customizations` (see the extension list's comment there).
#
# WHY THOSE SETTINGS EXIST, measured 2026-10-01: the host's "Virtual Machine Service for Docker"
# sat at 100% of a core while `docker stats` showed jkb-dev at ~4%. The culprit was a 25-minute-old
# `rg --files --hidden --no-ignore --follow -g **/package.json ...` spawned by the VS Code server
# (an extension's `workspaceContains` probe); its one open directory was
# ~/repos/jkb/target/debug/deps, the HOST's build output, reachable only through the bind mount.
# Killing it dropped the host CPU at once. The cost is invisible to `docker stats` because a bind
# mount is VirtioFS, whose host half runs inside the VM service process, not in the container.
# The search's `-g !` list was exactly VS Code's default `files.exclude`, and the workspace's
# `search.exclude` (which does list `**/target`) was absent from it — so `files.exclude` is the
# knob that reaches it, and `--no-ignore` is why .gitignore did not.
dc_machine_settings_path() { # dc_machine_settings_path [home]
    printf '%s/.vscode-server/data/Machine/settings.json\n' "${1:-$HOME}"
}

# The current settings with <want> merged in, on stdout. <have> may be absent or empty (an
# unconfigured server has no file); anything else must be a plain-JSON object, and if it is not —
# VS Code allows comments there — this returns 1 rather than guess, because the caller writes the
# result over the file and a guess would destroy settings somebody wrote by hand. Objects merge
# recursively (jq `*`), so a user's own `files.exclude` entries survive beside ours; a key we set
# wins over theirs.
dc_merge_machine_settings() { # dc_merge_machine_settings <have-file> <want-file>
    local have='{}'
    if [ -s "$1" ]; then
        have="$(jq -e 'if type == "object" then . else error("not an object") end' "$1" 2>/dev/null)" || return 1
    fi
    jq -e 'type == "object"' "$2" >/dev/null 2>&1 || return 1
    jq -n --argjson have "$have" --slurpfile want "$2" '$have * $want[0]'
}

# The top-level keys of <want> that <have> does not already satisfy, one per line; nothing when
# every one is in force. "Satisfied" is exactly "merging <want> in would not change it", so this
# cannot disagree with dc_merge_machine_settings about what applying would do. Returns 1 when
# <have> cannot be read as a JSON object, so an unreadable file is not reported as "all missing".
dc_machine_settings_missing() { # dc_machine_settings_missing <have-file> <want-file>
    local have='{}'
    if [ -s "$1" ]; then
        have="$(jq -e 'if type == "object" then . else error("not an object") end' "$1" 2>/dev/null)" || return 1
    fi
    jq -r --argjson h "$have" \
       'to_entries[] | select(({(.key): $h[.key]} * {(.key): .value}) != {(.key): $h[.key]}) | .key' "$2"
}

# Link Claude Code's state out of ~/.claude into the .claude-state volume, so sessions, memory and
# the login survive a rebuild without anything of the host's being mounted in.
#
# Shared because verify.sh ASSERTS the result: a harness that runs verify.sh without doing this
# would fail for a reason that is not the property under test, and the obvious repair — teaching
# the harness its own copy of the loop — is the duplication this file exists to remove.
dc_link_state() { # dc_link_state [home]
    local h="${1:-/home/vscode}"
    mkdir -p "$h/.claude-state" "$h/.claude" || return 1
    local d
    for d in projects sessions history file-history shell-snapshots todos statsig; do
        mkdir -p "$h/.claude-state/$d"
        # `ln -sfn` REPLACES a regular file but silently declines a real directory, leaving that
        # state in the container layer to die with the next rebuild — and nothing noticed, because
        # only the two file links were asserted. Migrate anything already there into the volume
        # first, so the link can be made and no data is dropped to achieve it.
        if [ -d "$h/.claude/$d" ] && [ ! -L "$h/.claude/$d" ]; then
            # `.` glob so dotfiles come too; a failure here must not silently lose the directory.
            if ! (shopt -s dotglob nullglob 2>/dev/null || setopt dotglob 2>/dev/null || true
                  mv "$h/.claude/$d"/* "$h/.claude-state/$d"/ 2>/dev/null); then :; fi
            rmdir "$h/.claude/$d" 2>/dev/null || {
                echo "dc_link_state: $h/.claude/$d is a non-empty directory that could not be migrated;" >&2
                echo "  leaving it alone — this state will NOT survive a rebuild." >&2
                continue
            }
        fi
        ln -sfn "$h/.claude-state/$d" "$h/.claude/$d" 2>/dev/null || true
    done
    # The two whole-file pieces of login state. Not fatal here, as the links above are not:
    # verify.sh reports what state they were left in.
    dc_persist_login "$h" || true
}

# THE LOGIN FILES, one statement of them: "<link in the home>:<file in the state volume>" per line.
# dc_persist_login makes them and verify.sh asserts them, so the two cannot disagree about which
# files a login is.
dc_login_files() { # dc_login_files [home]
    local h="${1:-/home/vscode}"
    printf '%s:%s\n' "$h/.claude/.credentials.json" "$h/.claude-state/.credentials.json" \
                     "$h/.claude.json"              "$h/.claude-state/claude.json"
}

# Put the login back in the state volume, and link it there again.
#
# THE LINK DOES NOT SURVIVE A LOGIN. Each file is linked while it still dangles, on the theory that
# Claude Code creates it on first write by following the link into the volume. For the credential
# file it does not: after an in-container login, verify.sh found a REGULAR FILE at
# ~/.claude/.credentials.json (observed 2026-09-18, Claude Code 2.1.276). The write replaced the
# link instead of following it, and the saver writes a temporary file first, so a rename over the
# link is the likely mechanism. Reading, by contrast, follows the link: `claude auth status`
# reported `loggedIn: true` through a symlinked credential file (measured the same day, with dummy
# credentials in a scratch CLAUDE_CONFIG_DIR). So every login and every token refresh moves the
# credentials out of the volume and into the container's writable layer, and a rebuild loses them.
#
# So this does not rely on the link surviving. It runs at the moments that matter, and moves a
# regular file found at a link site back into the volume. The file in the home is always the newer
# one: it exists only because something replaced the link after the volume copy was last written.
# setup.sh runs it through dc_link_state, run.sh runs it on every start and before `--stop` and
# `--rm`, so a rebuild through run.sh carries the newest token. The residual is stated in README.md.
#
# WHICH COPY IS NEWER is decided by whether this container has linked the file before, and that is
# recorded in DC_LOGIN_LINKED, a marker in ~/.claude, which is the writable layer, not the volume:
#   - marker PRESENT: a link was made here and something replaced it. That can only be a Claude Code
#     write, so the home file is newer, and it moves into the volume.
#   - marker ABSENT: nothing here has linked it yet (a fresh container at setup). A regular file now
#     came with the image or predates setup. If the volume already holds a copy, that copy is the
#     login carried from the last container, and it wins. The home file is set aside as
#     `<file>.pre-link` rather than deleted, because it could be a login made before setup
#     finished. Only when the volume has no copy does the home file move in.
# "The home file is always newer" was the first version of this rule. It is false at setup: moving
# an image-shipped ~/.claude.json over the volume's would lose the carried account state on every
# rebuild, where the plain `ln -sfn` it replaced had kept it.
#
# A FAILED MOVE IS RECORDED in DC_LOGIN_CARRY_FAILED (also in the layer) and cleared by the next
# clean run, so verify.sh can tell a file waiting to be carried from one that could not be.
#
# Prints one line per file moved or set aside. Returns 1 if any file could not be moved or linked.
dc_persist_login() { # dc_persist_login [home]
    local h="${1:-/home/vscode}" pair link want rc=0 errs=""
    local linked="$h/$DC_LOGIN_LINKED" failed="$h/$DC_LOGIN_CARRY_FAILED"
    mkdir -p "$h/.claude-state" "$h/.claude" || return 1
    while IFS= read -r pair; do
        link="${pair%%:*}"; want="${pair##*:}"
        if [ -d "$link" ] && [ ! -L "$link" ]; then
            # `ln -sfn` onto a real directory makes a link INSIDE it and succeeds, so this would
            # otherwise report the file linked while nothing was.
            errs="$errs$link is a directory, not a file; left alone. "
            rc=1; continue
        fi
        if [ -f "$link" ] && [ ! -L "$link" ]; then
            if [ ! -e "$linked" ] && [ -f "$want" ]; then
                if ! mv -f "$link" "$link.pre-link"; then
                    errs="${errs}could not set $link aside. "
                    rc=1; continue
                fi
                echo "kept the state volume's $want; set aside $link as $link.pre-link"
            elif ! mv -f "$link" "$want"; then
                errs="${errs}could not move $link into the state volume. "
                rc=1; continue
            else
                echo "moved $link into the state volume"
            fi
        fi
        ln -sfn "$want" "$link" 2>/dev/null || { errs="${errs}could not link $link. "; rc=1; }
    done <<EOF
$(dc_login_files "$h")
EOF
    if [ "$rc" -eq 0 ]; then
        : > "$linked" || rc=1
        rm -f "$failed"
    else
        echo "dc_persist_login: $errs" >&2
        printf '%s\n' "$errs" > "$failed" 2>/dev/null || true
    fi
    return "$rc"
}

# The two markers above, relative to the home, named once for lib.sh and verify.sh.
DC_LOGIN_LINKED=".claude/.jkb-login-linked"
DC_LOGIN_CARRY_FAILED=".claude/.jkb-login-carry-failed"

# THE SETUP-COMPLETE MARKER, named once for the two scripts that use it (D52.5).
#
# setup.sh `touch`es it inside the container as its LAST act, so its presence means "setup
# finished" and not "setup started"; run.sh probes for it from the host to decide whether a
# container still needs setting up. Those are two different processes on two sides of a container
# boundary, which is why check-config.sh carried a guard comparing the two spellings, justified as
# "they cannot share a variable".
#
# They can: run.sh sources this file on the host, and setup.sh sources it inside the container from
# the same bind-mounted checkout. So there is one spelling and the guard goes with the duplication.
#
# In the writable layer deliberately, not a volume: `run.sh --rm` must genuinely redo setup, and a
# volume would carry the marker into a container that had never been set up.
JKB_SETUP_MARKER="/home/vscode/.jkb-container-setup-complete"

# THE CONTAINER KIT. Every script that runs OUTSIDE the agent's sandbox -- run.sh and this file on
# the host; the sweep, setup.sh and verify.sh in the container, and the scripts they execute -- used
# to run from the checkout, which the sandbox can write. Editing one was as good as planting a
# binary: an agent's edit to run.sh ran as you on the host at the next start (found in review round
# 8's self-review). So they run from a KIT instead:
#   on the host,       $DC_KIT_DIR, a copy of exactly these paths, where NO agent can write it:
#                      outside every container bind, and outside the host auto-mode posture's
#                      allowWrite, with an Edit deny for the in-process tools. It was under ~/.jkb
#                      first, which that posture lets every sandboxed host agent write, so the
#                      kit's run.sh was the round-8 failure in a new directory (review round 10).
#                      check-config.sh holds all three;
#   in the container,  $DC_CTR_KIT, the same tree mirrored in root-owned on every start
#                      (dc_mirror_hooks), so nothing the agent can write is ever what runs.
# The kit changes only by `run.sh --install-kit`, an explicit step that COPIES the checkout and
# executes none of it. Run from the kit, it refreshes from the checkout recorded at install.
# check-config.sh requires every file verify.sh and setup.sh execute from scripts/ to be listed.
# ONE PROTECTED PARENT, and the kit inside it. Everything the kit's machinery writes on the host --
# the kit, the staging and old copies dc_install_kit swaps through, the archive dc_mirror_hooks
# builds before root extracts it in the container -- lives under $DC_KIT_HOME, which is what the
# posture's Edit deny and check-config's reach test cover. Staged in ${TMPDIR:-/tmp} or beside the
# kit, a same-uid agent could swap the archive in the window before root extracted it, and become the
# mirror that runs unsandboxed in the container (review round 11).
# NOT OVERRIDABLE FROM THE ENVIRONMENT: JKB_CONTAINER_KIT_HOME let a launching terminal's env (a committed
# terminal.integrated.env) choose where --install-kit put the kit (review round 22). Nothing set it.
DC_KIT_HOME="$HOME/.local/share/jkb-container-kit"
DC_KIT_DIR="$DC_KIT_HOME/kit"
DC_CTR_KIT=/usr/local/lib/jkb-container
DC_KIT_MARKER=".jkb-container-kit"
dc_kit_paths() { # one path per line, relative to a checkout
    printf '%s\n' .container scripts/lib.sh scripts/link-claude-memory.sh scripts/auto-mode.sh scripts/auto-mode-posture.json
}

# dc_repo_root <kit dir> -> the checkout a script running from <kit dir> serves. ONE derivation for
# setup.sh, verify.sh and install-extensions.sh, which each spelled it, and two of them took the kit
# mirror itself for the checkout when run there by hand (review round 18):
#   JKB_REPO_ROOT, which run.sh names, when it is set;
#   the checkout you stand in, when <kit dir> is the root-owned mirror;
#   <kit dir> itself otherwise -- a script run from a checkout serves that checkout.
dc_repo_root() { # dc_repo_root <kit dir>
    if [ -n "${JKB_REPO_ROOT:-}" ]; then printf '%s\n' "$JKB_REPO_ROOT"; return 0; fi
    if [ "$(cd "$1" 2>/dev/null && pwd -P)" = "$DC_CTR_KIT" ]; then
        # The caller's repository selection dropped first: an exported GIT_WORK_TREE outranks the cwd.
        ( unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
          git rev-parse --show-toplevel 2>/dev/null ) || pwd
        return 0
    fi
    printf '%s\n' "$1"
}

# dc_unsafe_entries <path> -> up to three entries under <path> that could carry a host file into the
# kit, or nothing: a symlink, a special file, or a regular file with a second hard link. A find error
# prints too, so an unreadable tree is not read as clean. ONE predicate for the three places that
# ask -- the checkout before the copy, the staged copy after it, and run.sh before it mirrors a kit.
dc_unsafe_entries() { # dc_unsafe_entries <path>
    find "$1" \( ! -type f ! -type d \) -o \( -type f -links +1 \) 2>&1 | head -3
}

# dc_install_kit <checkout> <kit dir> -- copy the kit's paths from <checkout> into <kit dir>, whole
# or not at all: assembled beside it, then swapped in by rename, so a failed copy leaves the old kit
# in place and a half-copied one is never what runs. Records <checkout> in the marker, which is how
# the kit's run.sh finds the repository it starts a container for. Nothing in <checkout> is run.
# REGULAR FILES AND DIRECTORIES ONLY, copied with -P. It dereferenced (-L), so a link the agent
# planted in an untracked corner of .container/ (`.container/.jkb/k -> ~/.ssh/id_ed25519`) copied
# the HOST file into the kit, and every start then mirrored it, world-readable, into the container
# (review round 10, reproduced). A symlink, fifo, socket or device anywhere under the kit's paths
# is now a refusal that names it, and the kit is left as it was.
dc_install_kit() { # dc_install_kit <checkout> <kit dir>
    local src="$1" kit="${2%/}" new old p
    [ -n "$kit" ] && [ "$kit" != / ] || { echo "dc_install_kit: refusing kit directory '$2'" >&2; return 1; }
    src="$(cd "$src" 2>/dev/null && pwd -P)" || { echo "dc_install_kit: no checkout at $1" >&2; return 1; }
    local odd
    while IFS= read -r p; do
        [ -e "$src/$p" ] || { echo "dc_install_kit: $src has no $p, so it is not a checkout this kit can come from" >&2; return 1; }
        # ...nor a regular file with a second hard link: `ln ~/.jkb-container/credential .container/k`
        # passes the type test and copies the credential's bytes (review round 15). Measured in the
        # container: the sandbox cannot even see a read-denied file there, so `ln` fails; on the macOS
        # host that is unmeasured, which is why this is checked rather than assumed.
        odd="$(dc_unsafe_entries "$src/$p")"
        [ -z "$odd" ] || { echo "dc_install_kit: refusing $p: it holds something that is not a plain file or directory -- a symlink, a special file, or a file with a second hard link, any of which could copy a host file into the kit: $odd" >&2; return 1; }
    done <<EOF
$(dc_kit_paths)
EOF
    # The kit's home is the user's alone: the staging and old copies sit in it beside the kit.
    mkdir -p "$(dirname "$kit")" && chmod 0700 "$(dirname "$kit")" || return 1
    new="$(mktemp -d "$kit.new.XXXXXX")" || { echo "dc_install_kit: could not make a staging directory beside $kit" >&2; return 1; }
    while IFS= read -r p; do
        mkdir -p "$new/$(dirname "$p")" && cp -RP "$src/$p" "$new/$p" \
            || { echo "dc_install_kit: could not copy $p; the kit is unchanged" >&2; rm -rf "$new"; return 1; }
    done <<EOF
$(dc_kit_paths)
EOF
    # ...AND THE COPY IS CHECKED, not only the source: the source check runs before the copy, and a
    # link the agent made between the two landed in the kit (review round 14, reproduced in 6 of 40
    # runs with a toggling link). Nothing but this function writes $new, so this answer holds -- FOR
    # SYMLINKS AND SPECIAL FILES. A HARD LINK IT CANNOT SEE: cp writes a fresh file with one link
    # whatever it read (review round 23). So the SOURCE is checked again after the copy, which catches
    # a hard link still in place; one made before cp reached the file and removed before this second
    # look is not caught. That residual needs a lost race AND a hard link to a host secret, which the
    # container cannot make (above) and which is unmeasured on the macOS host; .container/README.md
    # records it.
    odd="$(dc_unsafe_entries "$new")"
    [ -z "$odd" ] || { echo "dc_install_kit: refusing: the copy holds something that is not a regular file or a directory (it appeared in the checkout during the copy): $odd" >&2; rm -rf "$new"; return 1; }
    while IFS= read -r p; do
        odd="$(dc_unsafe_entries "$src/$p")"
        [ -z "$odd" ] || { echo "dc_install_kit: refusing: $p changed during the copy and now holds a link, a special file or a second hard link: $odd" >&2; rm -rf "$new"; return 1; }
    done <<EOF
$(dc_kit_paths)
EOF
    printf 'checkout=%s\n' "$src" > "$new/$DC_KIT_MARKER" || { rm -rf "$new"; return 1; }
    # ...AND THE COMMIT AND BRANCH IT STOOD ON, which the image is labelled with when it is built from
    # this kit (D53.8). The checkout's HEAD at the copy: an uncommitted edit to a kit path rides along
    # in the copy and is not in that commit, which .container/README.md states beside the labels.
    local src_head
    if src_head="$(dc_git_head "$src")"; then
        printf 'commit=%s\nbranch=%s\n' "${src_head%%$'\t'*}" "${src_head#*$'\t'}" >> "$new/$DC_KIT_MARKER" \
            || { rm -rf "$new"; return 1; }
    fi
    chmod -R go-w "$new" && chmod 0755 "$new" || { rm -rf "$new"; return 1; }
    old=""
    if [ -e "$kit" ] || [ -L "$kit" ]; then
        old="$kit.old.$$"
        mv "$kit" "$old" || { echo "dc_install_kit: could not move the old kit aside; it is unchanged" >&2; rm -rf "$new"; return 1; }
    fi
    if ! mv "$new" "$kit"; then
        [ -n "$old" ] && mv "$old" "$kit"
        echo "dc_install_kit: could not put the new kit in place; the old one is back" >&2
        rm -rf "$new"; return 1
    fi
    [ -n "$old" ] && rm -rf "$old"
    # A KIT IN THE FLAT LAYOUT ROUND 10 INSTALLED -- the kit's paths and marker directly in its home,
    # before kit/ existed -- is removed: its run.sh staged in TMPDIR and had no PATH filter, and its
    # --install-kit would move this home aside, new kit and all (review round 12). Only our own
    # names, and only beside the marker that says it is one.
    local home_dir; home_dir="$(dirname "$kit")"
    if [ -f "$home_dir/$DC_KIT_MARKER" ]; then
        rm -rf "${home_dir:?}/.container" "${home_dir:?}/scripts" "${home_dir:?}/$DC_KIT_MARKER" \
            && echo "removed the older kit left directly in $home_dir"
    fi
    echo "installed the container kit from $src to $kit"
}

# dc_kit_checkout <kit dir> -> the checkout recorded at install, or rc 1.
dc_kit_checkout() { # dc_kit_checkout <kit dir>
    local c
    c="$(sed -n 's/^checkout=//p' "$1/$DC_KIT_MARKER" 2>/dev/null | head -1)"
    [ -n "$c" ] || return 1
    printf '%s\n' "$c"
}

# How long a host-side read of an agent-writable file may take, in seconds (dc_bounded). A plain
# assignment, never read from the environment; the tests set it lower after sourcing this file.
DC_READ_BOUND=10

# dc_bounded <seconds> <command>... -> the command's status, or 124 when it ran past <seconds> and
# was killed. For a host-side read of a file the agent can replace: a type check before the open
# cannot hold, since a regular file swapped for a FIFO between the check and the open blocks the
# reader (`diff`, `head`) for good (review s8 round 3). `timeout` is not on a stock Mac, where run.sh
# runs, so this is bash's own: the command in the background, polled fifty times a second (a read
# that answers at once costs one poll).
dc_bounded() { # dc_bounded <seconds> <command>...
    local limit=$(( $1 * 50 )) pid i=0
    shift
    "$@" &
    pid=$!
    while kill -0 "$pid" 2>/dev/null; do
        if [ "$i" -ge "$limit" ]; then kill -9 "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; return 124; fi
        sleep 0.02; i=$((i + 1))
    done
    wait "$pid"
}

# dc_line1 <file> -> the file's first line, or rc 1 when it is a link, not a regular file, or does
# not answer within DC_READ_BOUND (a FIFO swapped in after the check).
dc_regular() { # dc_regular <path> -> rc 0 for a regular file that is not a link
    [ ! -L "$1" ] && [ -f "$1" ]
}
dc_line1() { # dc_line1 <file>
    dc_regular "$1" || return 1
    dc_bounded "$DC_READ_BOUND" head -1 "$1" 2>/dev/null
}

# THE COMMIT AND BRANCH A CHECKOUT STANDS ON, READ FROM ITS FILES -- NEVER BY RUNNING GIT (D53.8).
# The image's `jkb.source-commit`/`jkb.source-branch` labels come from here, and this runs on the host,
# unsandboxed, against a checkout the agent can write: git there reads the repository's own config,
# whose `core.fsmonitor` is a program git runs. Every other host-side git call in this directory runs
# from `/` for the same reason (dc_global_hooks_path). So HEAD is read as git stores it: `.git` is the
# directory, or a `gitdir:` file for a worktree; a worktree's branches live in its `commondir`; a
# branch is a loose ref or a `packed-refs` line. A reftable repository, a symbolic ref that is not a
# branch, or anything that does not end in a full hex object name is rc 1 -- "unknown", never a guess.
# NO LINK IS FOLLOWED AND NO REF LEAVES refs/heads (review s8 round 3). The agent writes .git, and the
# line read lands in the kit marker and an image label, both of which reach the container: `HEAD ->
# ~/<a file whose first line is hex>`, or `ref: refs/heads/../../../<that file>`, made the host read
# a file of the agent's choosing into them. So .git, HEAD, commondir, the ref file and packed-refs must
# be regular files (or directories) that are not links, a branch name with a `..` segment is refused,
# and the ref file's directory must resolve, physically, inside the common directory's refs/heads.
# Every read is bounded (dc_line1). Residual, stated: a `gitdir:`/`commondir` line still names the
# directories read, and those may be anywhere; what is read there is only a HEAD-shaped file and a ref
# under its refs/heads, and only a full hex name passes.
# Prints `<commit>\t<branch>`, the branch empty when HEAD is detached.
dc_git_head() { # dc_git_head <checkout>
    local root="$1" gd common head ref sha="" branch="" c heads dir
    if [ -d "$root/.git" ]; then gd="$root/.git"
    elif [ -f "$root/.git" ]; then
        gd="$(dc_line1 "$root/.git")" || return 1
        gd="${gd#gitdir: }"
        case "$gd" in "") return 1 ;; /*) ;; *) gd="$root/$gd" ;; esac
    else return 1
    fi
    # The git directory itself is not a link: this also refuses a `.git` that is one.
    [ -d "$gd" ] && [ ! -L "$gd" ] || return 1
    common="$gd"
    if [ -e "$gd/commondir" ] || [ -L "$gd/commondir" ]; then
        c="$(dc_line1 "$gd/commondir")" || return 1
        case "$c" in "") ;; /*) common="$c" ;; *) common="$gd/$c" ;; esac
    fi
    head="$(dc_line1 "$gd/HEAD")" || return 1
    case "$head" in
        "ref: refs/heads/"*)
            ref="${head#ref: }"; branch="${ref#refs/heads/}"
            case "/$branch/" in */../*|*/./*|//) return 1 ;; esac
            # The common directory resolved, refs/heads NOT: a refs/heads that is itself a link
            # resolves elsewhere, so the ref file's directory is not under this.
            heads="$(cd "$common" 2>/dev/null && pwd -P)/refs/heads" || heads=""
            dir="$(cd "$(dirname "$common/$ref")" 2>/dev/null && pwd -P)" || dir=""
            if [ -n "$heads" ] && [ -n "$dir" ] && [ -e "$common/$ref" -o -L "$common/$ref" ]; then
                case "$dir/" in "$heads"/*) ;; *) return 1 ;; esac
                sha="$(dc_line1 "$common/$ref")" || return 1
            elif [ -e "$common/packed-refs" ] || [ -L "$common/packed-refs" ]; then
                dc_regular "$common/packed-refs" || return 1
                sha="$(dc_bounded "$DC_READ_BOUND" awk -v r="$ref" '$2 == r { print $1; exit }' "$common/packed-refs" 2>/dev/null)" || return 1
            fi ;;
        "ref: "*) return 1 ;;
        *) sha="$head" ;;
    esac
    case "$sha" in ""|*[!0-9a-f]*) return 1 ;; esac
    [ "${#sha}" -eq 40 ] || [ "${#sha}" -eq 64 ] || return 1
    # A branch name goes into the kit marker (one line per field) and a docker label: git refuses
    # whitespace and control characters in a ref name, so one that has them was not written by git.
    case "$branch" in *[[:space:][:cntrl:]]*) return 1 ;; esac
    printf '%s\t%s\n' "$sha" "$branch"
}

# dc_kit_source <kit dir> -> `<commit>\t<branch>` the kit was copied from, as dc_install_kit recorded
# them, or rc 1 when it recorded none (a kit installed before it did, or from a checkout whose HEAD
# could not be read).
dc_kit_source() { # dc_kit_source <kit dir>
    local commit branch
    commit="$(sed -n 's/^commit=//p' "$1/$DC_KIT_MARKER" 2>/dev/null | head -1)"
    branch="$(sed -n 's/^branch=//p' "$1/$DC_KIT_MARKER" 2>/dev/null | head -1)"
    [ -n "$commit" ] || return 1
    printf '%s\t%s\n' "$commit" "$branch"
}

# dc_source_labels [<commit>\t<branch>] -> the `jkb.source-commit`/`jkb.source-branch` label values,
# `<commit>\t<branch>`: a detached HEAD (empty branch) is `(detached)`, and no source at all is
# `unknown` for both. The ONE place that mapping is written: build_image labels with it and the tests
# expect what it says, so a detached CI checkout cannot make the two disagree.
dc_source_labels() { # dc_source_labels [<commit>\t<branch>]
    local commit=unknown branch=unknown
    if [ -n "${1:-}" ]; then
        commit="${1%%$'\t'*}"; branch="${1#*$'\t'}"
        [ -n "$branch" ] || branch="(detached)"
    fi
    printf '%s\t%s\n' "$commit" "$branch"
}

# dc_kit_changes <kit dir> <checkout> -> every FILE that differs between the kit and the checkout,
# one per line, relative to the checkout: what a refresh will copy in. dc_kit_stale below answers
# per kit path (`.container`), which named one directory for ~25 files (review round 17).
dc_kit_changes() { # dc_kit_changes <kit dir> <checkout>
    # BY WALKING BOTH TREES, file by file, not by parsing `diff -rq`: its messages missed a file that
    # became a directory, a path absent from the old kit (diff's complaint went to stderr), and named
    # a new subdirectory as one line (review round 18). A file that cannot be compared says so.
    local p f kfiles cfiles
    while IFS= read -r p; do
        # STATUS-SAFE: run.sh calls this under `set -euo pipefail`, and `[ -e ] && ...` answering 1
        # for a path missing on one side ended --install-kit silently, before it installed anything
        # (review round 19). A find error prints into the list, so it is seen, not fatal.
        kfiles=""; cfiles=""
        # Said, not walked: dc_install_kit refuses it, and this list is what --install-kit prints first.
        if ! dc_plain_path "$2/$p"; then printf '%s (not a regular file or directory)\n' "$p"; continue; fi
        if [ -e "$1/$p" ]; then kfiles="$( (cd "$1" && find "$p" -type f 2>&1) | sort || true)"; fi
        if [ -e "$2/$p" ]; then cfiles="$( (cd "$2" && find "$p" -type f 2>&1) | sort || true)"; fi
        while IFS= read -r f; do
            [ -n "$f" ] || continue
            if ! grep -qxF -- "$f" <<<"$kfiles"; then printf '%s (new)\n' "$f"
            elif ! dc_bounded "$DC_READ_BOUND" cmp -s -- "$1/$f" "$2/$f"; then printf '%s\n' "$f"
            fi
        done <<<"$cfiles"
        while IFS= read -r f; do
            [ -n "$f" ] || continue
            grep -qxF -- "$f" <<<"$cfiles" || printf '%s (removed)\n' "$f"
        done <<<"$kfiles"
    done <<EOF
$(dc_kit_paths)
EOF
}

# dc_plain_path <path> -> rc 0 when <path> is absent, a regular file or a directory, and not a link.
# What may be handed to a program that OPENS it on the host: `diff -rq` given a FIFO as an argument
# blocks reading it (measured: `timeout 3 diff -rq <file> <fifo>` exits 124), and the checkout's kit
# paths are the agent's to replace -- the hang dc_git_head refuses for HEAD (review s8 round 2). Inside
# a directory diff only reports a special file ("... is a fifo"), so the top level is what needs this.
dc_plain_path() { # dc_plain_path <path>
    [ -L "$1" ] && return 1
    [ -e "$1" ] || return 0
    [ -f "$1" ] || [ -d "$1" ]
}

# dc_kit_stale <kit dir> <checkout> -> the kit paths that differ from the checkout, one per line. A
# path that is not plain on either side differs, without being opened.
dc_kit_stale() { # dc_kit_stale <kit dir> <checkout>
    local p
    while IFS= read -r p; do
        if ! dc_plain_path "$1/$p" || ! dc_plain_path "$2/$p"; then printf '%s\n' "$p"; continue; fi
        # BOUNDED, because the check above cannot hold: a file swapped for a FIFO after it still blocks
        # diff's open (review s8 round 3). Past the bound, the path is stale -- never a hang.
        dc_bounded "$DC_READ_BOUND" diff -rq "$1/$p" "$2/$p" >/dev/null 2>&1 || printf '%s\n' "$p"
    done <<EOF
$(dc_kit_paths)
EOF
}

# EVERY PATH THE DOCKERFILE INSTALLS AS ROOT, derived from its own COPY lines (D52.5).
#
# verify.sh asserts at runtime that these cannot be replaced by the agent -- the sudoers grant runs
# one of them as root, so a writable copy of it is a root shell. That list was hand-written and
# named only init-firewall.sh, so the three scripts added since (entrypoint.sh, egress-status.sh
# and egress-lib.sh -- the last of which init-firewall.sh SOURCES as root) had no ownership check
# at all, while the Dockerfile's own comment claimed "verify.sh asserts the result at runtime".
#
# A list every new COPY has to be remembered into is the defect. Derived, a fourth installed script
# is covered by existing.
dc_root_installed() { # dc_root_installed <Dockerfile> -> one absolute container path per line
    grep -E '^COPY[[:space:]]+--chown=root:root[[:space:]]' "$1" 2>/dev/null \
        | awk '{print $NF}' | grep '^/' | sort -u
}

# THE APPARMOR PROFILE'S NAME, read out of the profile itself (D52.5). run.sh passes it to docker,
# mutate-verify.sh passes the same, verify.sh checks the profile in force against it, and ci.yml
# names it in its probe -- five spellings of one fact, and a mismatch means a container silently
# started under docker-default, which is precisely the state that made bubblewrap fail. The file
# that DECLARES the profile is the one place it cannot be wrong.
dc_require_apparmor_profile() { # dc_require_apparmor_profile <profile file> -> the name, or exits
    # THE CHECK LIVES HERE BECAUSE EVERY CALLER THAT SPENDS THE ANSWER ON DOCKER MUST MAKE IT, and
    # two of the three did not. `dc_apparmor_profile` answers empty when the file's `profile …`
    # line does not match (a reformat, a regenerated header) and fails outright when the file is
    # unreadable -- and an empty name reaches docker as `--security-opt apparmor=`, which docker
    # reads as its DEFAULT profile. That is docker-default, whose `mount` denial is precisely the
    # silent state the refusal at the call site exists to prevent: the container starts, the nested
    # sandbox does not, and nothing says so. Returning the name or exiting means no future caller
    # can forget, which a comment beside each call site could not achieve.
    local name
    name="$(dc_apparmor_profile "$1" 2>/dev/null)" || name=""
    if [ -z "$name" ]; then
        printf 'cannot read an AppArmor profile name from %s.\n' "$1" >&2
        printf 'Its `profile <name> flags=(...)` line is missing or unreadable, and an empty name\n' >&2
        printf 'reaches docker as the DEFAULT profile -- which is docker-default, whose `mount`\n' >&2
        printf 'denial is the thing this profile exists to lift. Regenerate it:\n\n' >&2
        printf '    ./.container/generate-apparmor.sh\n' >&2
        exit 1
    fi
    printf '%s' "$name"
}

# DOES APPARMOR MEDIATE ON THIS HOST? One definition, for the same reason the profile NAME has one.
#
# It was hand-written in four places -- run.sh's `aa_enabled` (which decides whether to pass
# `--security-opt` at all), mutate-verify.sh, ci.yml, and verify.sh's `aa_mediates` -- and the
# fourth was not the same rule as the other three: it preferred `/proc/self/attr/apparmor/current`,
# so the VERIFIER and the LAUNCHER could answer one question from different primary evidence about
# the same host, which is precisely the disagreement verify.sh's own comment says its copy was
# added to avoid. Nothing compared them.
#
# The kernel parameter is the answer here, not the attr file: the question is whether the LSM
# mediates at all, which is a property of the host, while an attr file is a property of one
# process's label. verify.sh still reads the attr file -- to learn WHICH profile is in force -- but
# it asks this first, so the two scripts start from the same fact.
dc_apparmor_mediates() { # -> 0 if AppArmor mediates on this host
    [ -r /sys/module/apparmor/parameters/enabled ] \
        && grep -qi '^Y' /sys/module/apparmor/parameters/enabled
}

dc_apparmor_profile() { # dc_apparmor_profile <profile file> -> the declared profile name
    # The name may be quoted -- moby's template writes `profile "{{.Name}}" flags=(...)`, and an
    # unquoted pattern silently returned NOTHING against a correctly generated profile, which
    # callers spend on `docker run --security-opt apparmor=`. Quotes optional, never captured.
    sed -n 's/^profile[[:space:]]\{1,\}"\{0,1\}\([A-Za-z0-9_.-]\{1,\}\)"\{0,1\}[[:space:]].*/\1/p' "$1" 2>/dev/null | head -1
}

# ---------------------------------------------------------------------------------------------
# THE HOST'S GLOBAL GIT HOOKS, MIRRORED INTO THE CONTAINER
# ---------------------------------------------------------------------------------------------
# VS Code copies the host's ~/.gitconfig into the container on every attach, `core.hooksPath`
# included. When that names a global hooks directory (the Mac's is /Users/<you>/.config/git/hooks),
# the path does not exist in here, and git treats a missing hooks directory as an empty one: no
# error, and no hook runs. Observed 2026-09-18: in here `core.hooksPath` named
# /Users/me/.config/git/hooks, which does not exist, so commits made here carried a trailer the
# host's hooks stop, and `post-merge` never ran on a pull. So run.sh copies the host's directory to
# the path git in here will resolve, on every start.
#
# A COPY, NOT A BIND MOUNT. The mount list is the security boundary and verify.sh asserts it
# exactly. A mount whose source is missing is a hard error that stops the container starting, and
# not every host has a global hooks directory. A copy needs neither, and cannot write back to the
# host. The cost is staleness: a hook edited on the host arrives at the next run.sh start.
#
# ROOT-OWNED AND READ-ONLY. A hook runs whenever git does, including from the terminal you attach,
# which is not sandboxed. A hooks directory the agent could write would let a sandboxed command
# plant code that runs outside the sandbox on your next commit. verify.sh asserts the owner is root
# and that it is not writable here.
#
# ONLY ITS OWN DIRECTORY IS EVER REPLACED: one carrying DC_HOOKS_MIRROR_MARKER, owned by root, and
# not a symlink. The marker alone is not enough, because a sandboxed command can write a file of
# that name anywhere it may write (a review found the forgery: marker plus `chmod 555` in a
# directory under ~/repos read as the mirror, and root would then have deleted and re-owned it).
# A directory that fails any of the three is refused and reported, never touched.
DC_HOOKS_MIRROR_MARKER=".jkb-host-mirror"

# WHAT GIT IN THE CONTAINER USES IS WRITTEN BY run.sh, NOT LEFT TO VS CODE'S COPY. Four review
# rounds found the same shape: the copied ~/.gitconfig arrives only on ATTACH (after run.sh
# verifies), never carries an `[include]`d file, and goes stale when the host changes. So every
# start sets `core.hooksPath` in the container's ~/.config/git/config. Git reads that file whenever
# ~/.gitconfig does not set the key, and lets ~/.gitconfig win when it does, which with VS Code's
# copy names the same path. Measured on git 2.51.1, 2026-09-18: with only the XDG file setting it,
# the effective read and `rev-parse --git-path hooks` in a repository both answer its value,
# including when a ~/.gitconfig without the key exists; when both set it, ~/.gitconfig wins.
#
# ONE KEY, SET AS THE CONTAINER USER, never the file replaced as root. The first version wrote the
# whole file root-owned, and a review measured what git then does to it: with no ~/.gitconfig (every
# container before its first attach), `git config --global user.email ...` writes THIS file, through
# a lock file and a rename, so it came back owned by the container user, run.sh refused it on every
# later start as "not written by run.sh", and the hooks path froze with no remedy that worked.
# Root ownership bought nothing here: the threat is a sandboxed command redirecting the hooks path,
# and the sandbox's posture already denies writes to ~/.config (and to ~/.gitconfig). So the key is
# set with `git config --file`, which edits one key and keeps everything else in the file.
DC_HOOKS_XDG_CONFIG="/home/vscode/.config/git/config"

# The command that shows where git's hooks setting comes from, for every message that suggests it:
# outside any repository and without `--global`, for the reason dc_global_hooks_path gives.
DC_HOOKS_SHOW_ORIGIN="(cd / && git config --includes --show-origin --get-all core.hooksPath)"

# WHAT THE HOST RESOLVED, and what this start did with it, recorded by the ROOT step in a ROOT-OWNED
# directory, so nothing running as the container user can forge or delete it (round 4 found the
# /run/jkb copy, which that user owns, could hide a failure by writing `unset`). verify.sh reads it
# with dc_read_host_record. The format has one writer and one reader, both here.
DC_HOST_HOOKS_RECORD="/run/jkb-host/hookspath"

# dc_global_hooks_path [--path|--show-origin] -- THE ONE READER of the hooks setting, for run.sh on
# the host and verify.sh in the container: the value git uses OUTSIDE ANY REPOSITORY, i.e. from the
# system, ~/.gitconfig and ~/.config/git/config files together, includes followed.
# NOT `--global`, which is narrower than it looks. Measured on git 2.51.1: once ~/.gitconfig exists,
# `git config --global` stops reading ~/.config/git/config at all, so a host keeping the value there
# read as unset, and the container's XDG file (above) would have been invisible to verify.sh.
# Asked from / so no repository's own value answers instead.
# Prints the value. rc 0: set (the value may be EMPTY, which git reads as "/" and so runs nothing);
# rc 1: not set; rc 2: git could not answer (a malformed file, or a value `--path` cannot expand).
# A subshell function, so the scrub of the caller's repository selection (the rule every script
# that runs git follows, docs/git-hooks-installer.md) cannot leak into the caller.
dc_global_hooks_path() ( # dc_global_hooks_path [--path|--show-origin]
    unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
    cd / || exit 2
    out="$(git config --includes "$@" --get core.hooksPath 2>/dev/null)"; rc=$?
    case "$rc" in
        0) printf '%s' "$out" ;;
        1) exit 1 ;;
        *) exit 2 ;;
    esac
)

# dc_read_host_record <record> <start marker> -- the record's fields on one line, separated by the
# ASCII unit separator (0x1f), for `IFS=$'\x1f' read`:
#   <state> <value> <origin> <mirror> <applied>
# <applied> is what this start did to core.hooksPath in DC_HOOKS_XDG_CONFIG: the value it set, `-`
# when it removed it (the host sets none, or a value no container path can mean, such as
# ~otheruser/), `kept` when it left it alone (the host's answer was unknown), or `failed`.
# NOT tabs: tab is IFS whitespace, so `read` merges consecutive ones and an empty field (an empty
# value, an unknown origin) shifts every later field left. Measured: `value<TAB><TAB>/origin<TAB>ok`
# read as value=/origin, origin=ok.
# state: none | unset | unreadable | value.  mirror: ok | failed | skipped | "" (not attempted).
# `none` when there is no record, or when it is not newer than <start marker>: the entrypoint
# rewrites JKB_NS_MARKER on every start and run.sh writes the record after it, so an older record is
# from a start that bypassed run.sh (docker start, Docker Desktop) and describes a host that may
# have changed since.
dc_read_host_record() { # dc_read_host_record <record> <start marker>
    local rec="$1" marker="$2" first
    if [ ! -f "$rec" ] || { [ -e "$marker" ] && [ ! "$rec" -nt "$marker" ]; }; then
        printf 'none\037\037\037\037-\n'; return 0
    fi
    first="$(head -1 "$rec")"
    printf '%s\037%s\037%s\037%s\037%s\n' "${first#state=}" \
        "$(sed -n 's/^value=//p' "$rec" | head -1)" \
        "$(sed -n 's/^origin=//p' "$rec" | head -1)" \
        "$(sed -n 's/^mirror=//p' "$rec" | head -1)" \
        "$(grep -q '^applied=' "$rec" && sed -n 's/^applied=//p' "$rec" | head -1 || printf -- -)"
}

# dc_container_hooks_dir <raw core.hooksPath> -> the absolute path git in the container resolves it
# to, or nothing (rc 1) when there is nothing to mirror. The value is taken RAW, as the host stores
# it, because the container's ~/.gitconfig is a byte copy and git in here expands it for itself:
#   /abs/path    -> /abs/path, the same path in here
#   ~/rel        -> /home/vscode/rel, because git expands ~ against the container's HOME
#   ~user/...    -> nothing: user `user` has no home in here
#   relative     -> nothing: git resolves it inside each repository, which is already mounted
#   empty        -> nothing: git reads that as "/", and there is nothing to mirror
# TRAILING SLASHES ARE DROPPED. `~/.config/git/hooks/` is what tab completion writes and git
# accepts it, and a review reproduced what it did here: the staging directory, spelled "$dst" plus
# a suffix, landed INSIDE the target, was deleted with it, and every start left no hooks at all.
dc_container_hooks_dir() { # dc_container_hooks_dir <raw>
    local p
    case "$1" in
        /*)    p="$1" ;;
        "~")   p=/home/vscode ;;
        "~/"*) p="/home/vscode/${1#\~/}" ;;
        *)     return 1 ;;
    esac
    dc_strip_slashes "$p"
}

# dc_strip_slashes <path> -- the path without trailing slashes ("/" stays "/"). ONE normaliser, used
# by the mirror and by verify.sh: a review found verify.sh classifying `hooks/` while run.sh acted on
# `hooks`, and `[ -L hooks/ ]` is false for a symlink, so the two disagreed about the same directory.
dc_strip_slashes() { # dc_strip_slashes <path>
    local p="$1"
    while [ "${#p}" -gt 1 ] && [ "${p%/}" != "$p" ]; do p="${p%/}"; done
    printf '%s' "$p"
}

# dc_hooks_mount_verdict <container dir> <container.json> -> `bind`, `volume` or `none`: whether the
# directory sits in a mount. Under a BIND it already IS the host's directory, live, so there is
# nothing to copy, and copying would mean root deleting and re-owning the host's own files through
# the bind. Under a VOLUME it is container state no host path feeds. Either way the mirror stays
# out.
# The DEEPEST containing target decides, since mounts nest (a volume inside a bound directory).
dc_hooks_mount_verdict() { # dc_hooks_mount_verdict <dir> <container.json>
    local dir="$1" t best=""
    while IFS= read -r t; do
        [ -n "$t" ] || continue
        case "$dir/" in
            "$t"/*) [ "${#t}" -gt "${#best}" ] && best="$t" ;;
        esac
    done <<EOF
$(dc_mount_targets "$2")
EOF
    if [ -n "$best" ]; then dc_type_for_target "$2" "$best"; else printf 'none'; fi
}

# dc_mirror_hooks <host dir> <container dir> <container name> [docker command] [what]
# Copy <host dir> into the running container at <container dir>, root-owned and not writable by
# anyone else, with the marker added. Prints one line saying what it did. Returns 1 when it did not
# mirror, with the reason on stderr, and then the container is left exactly as it was. The docker
# command is a parameter so a test can stub it. <what> names the copy in that line: the host's git
# hooks by default, and run.sh's container kit (dc_install_kit) is the other user.
# EVERY EXEC NAMES ITS PROGRAM ABSOLUTELY AND PINS PATH. The image's PATH begins with ~/.local/bin and
# ~/.cargo/bin, which the sandbox writes, and docker exec hands that PATH to `-u root` as well: a
# planted ~/.cargo/bin/sh ran AS ROOT here on every start, and so would a planted tar, chown or
# mkdir inside the step (found in review round 8's self-review). check-config.sh scans these execs
# with run.sh's.
dc_mirror_hooks() {
    local src="$1" dst="$2" name="$3" docker="${4:-docker}" what="${5:-}" parent archive rc=0
    # Not `${5:-the host's ...}`: an apostrophe inside a quoted default opens a quote to bash.
    [ -n "$what" ] || what="the host's git hooks"
    [ -d "$src" ] || { echo "dc_mirror_hooks: $src is not a directory on the host" >&2; return 1; }
    case "$dst" in /?*) ;; *) echo "dc_mirror_hooks: '$dst' is not an absolute directory" >&2; return 1 ;; esac
    parent="$(dirname "$dst")"
    # A parent under the container user's home is created AS that user, so a later `git config
    # --global` or a tool writing ~/.config still owns its own directory. Elsewhere (/Users/...),
    # only root can create it, and the root step below does.
    case "$parent" in
        /home/vscode/*) "$docker" exec -e PATH=/usr/bin:/bin "$name" /bin/mkdir -p "$parent" >/dev/null 2>&1 || true ;;
    esac
    # THE ARCHIVE IS BUILT WHOLE BEFORE ANYTHING IS SENT. Streamed, a tar that failed part way (a
    # hook that is a dangling symlink, measured) still delivered what it had, the container side
    # installed that partial copy, and the two ends then reported opposite things about one
    # directory. So tar's status is checked first, and a failed build sends nothing.
    # -h: a hook that is a symlink on the host would dangle in here, so its target is copied.
    # COPYFILE_DISABLE and --no-xattrs keep macOS metadata out of the archive, which GNU tar
    # would otherwise warn about, file by file, on every start.
    # Under $DC_KIT_HOME, not ${TMPDIR:-/tmp}: an agent can write the temp roots, and this file is what
    # root extracts in the container (lib.sh's DC_KIT_HOME says why).
    archive="$(mkdir -p "$DC_KIT_HOME" && chmod 0700 "$DC_KIT_HOME" && mktemp "$DC_KIT_HOME/stage.XXXXXX")" \
        || { echo "dc_mirror_hooks: could not make a staging file under $DC_KIT_HOME on the host" >&2; return 1; }
    if ! (cd "$src" && COPYFILE_DISABLE=1 tar -h --no-xattrs -cf - .) > "$archive"; then
        rm -f "$archive"
        echo "dc_mirror_hooks: could not read all of $src on the host (tar above says which file); nothing was copied" >&2
        return 1
    fi
    # THE ROOT STEP. Everything it trusts is checked, because it runs as root in a directory tree the
    # container user can partly write:
    #   - the parent is built ONE COMPONENT AT A TIME, refusing any component that is a symlink, and
    #     never with `mkdir -p`, which follows a planted symlink (/home/vscode/.config -> /etc)
    #     before any check could see it;
    #   - the step then works FROM INSIDE the parent: it `cd`s there, confirms the directory it is
    #     in is the one it checked, and acts on the bare name. A cwd is pinned to a directory, so
    #     swapping a component for a symlink after the check (a review's race) moves nothing;
    #   - the new copy is assembled in a fresh root-only mktemp directory, never beside the target,
    #     where a planted symlink could steer the extraction and the chmod elsewhere;
    #   - an existing target is replaced only when it is a real directory, owned by root, carrying
    #     the marker (see the section header for why the marker alone is not proof);
    #   - `mv -T` replaces the target NAME, so a symlink raced into its place is not followed.
    # GNU tools (`stat -c`, `mv -T`, `tar --warning`): this runs in the container, which is Ubuntu.
    # shellcheck disable=SC2016
    "$docker" exec -i -u root -e PATH=/usr/bin:/bin "$name" /bin/sh -c '
        set -e
        dst="$1"; marker="$2"; parent="$(dirname "$dst")"; base="$(basename "$dst")"
        refuse() { echo "dc_mirror_hooks: $*; not writing through it" >&2; exit 3; }
        rest="${parent#/}"; cur=""
        while [ -n "$rest" ]; do
            c="${rest%%/*}"
            case "$rest" in */*) rest="${rest#*/}" ;; *) rest="" ;; esac
            cur="$cur/$c"
            [ ! -L "$cur" ] || refuse "$cur is a symlink"
            [ -d "$cur" ] || mkdir "$cur"
        done
        cd "$parent"
        [ "$(pwd -P)" = "$parent" ] || refuse "$parent is reached through a symlink"
        if [ -e "$base" ] || [ -L "$base" ]; then
            if [ -L "$base" ] || [ ! -d "$base" ] || [ ! -e "$base/$marker" ] || [ "$(stat -c %u "$base")" != 0 ]; then
                echo "dc_mirror_hooks: $dst exists and was not made by this mirror (it must be a root-owned directory carrying $marker); left alone" >&2
                exit 3
            fi
        fi
        new="$(mktemp -d)"   # root-only, 0700; /tmp in here, since docker exec passes no TMPDIR
        trap "rm -rf \"\$new\"" EXIT
        tar -C "$new" -xf - --no-same-owner --warning=no-unknown-keyword
        printf "%s\n" "Copied from the host by .container/run.sh on every start. Edit the host copy." > "$new/$marker"
        chown -R 0:0 "$new"
        chmod -R u+rwX,go+rX,go-w "$new"
        rm -rf "./$base"
        mv -T "$new" "./$base"
        trap - EXIT
    ' sh "$dst" "$DC_HOOKS_MIRROR_MARKER" < "$archive" || rc=$?
    rm -f "$archive"
    if [ "$rc" -ne 0 ]; then
        echo "dc_mirror_hooks: could not copy $src into $name at $dst" >&2
        return 1
    fi
    echo "mirrored $what ($src) to $dst"
}

# _dc_apply_host_hooks <name> <docker> <set|unset|keep> <value> <record text> -- set core.hooksPath
# in the container's ~/.config/git/config to <value> (set), remove it (unset), or leave it exactly as
# it is (keep: the host's answer is unknown, and "unknown" must not become "no hooks" in there, which
# round 6 found the unreadable arm doing). Done AS THE CONTAINER USER with `git config --file`, so one
# key changes and nothing else in the file does. Then the record is written, as ROOT, into a
# root-owned directory, with what was applied appended: the value, `-` for nothing, `kept`, or
# `failed` when the write did not happen. `failed` is its own word because `-` also means "the host
# sets none", and round 6 found a failed write (a leftover config.lock) reading as that, and passing.
# The value travels on stdin, not as an argument: every argument here names a place to act on.
_dc_apply_host_hooks() { # _dc_apply_host_hooks <name> <docker> <set|unset|keep> <value> <record>
    local name="$1" docker="$2" mode="$3" value="$4" record="$5" applied
    case "$mode" in set) applied="$value" ;; unset) applied=- ;; *) applied=kept ;; esac
    # shellcheck disable=SC2016
    if [ "$mode" != keep ] && ! printf '%s\n' "$value" | "$docker" exec -i -e PATH=/usr/bin:/bin "$name" /bin/sh -c '
        IFS= read -r v || v=""
        mkdir -p "$(dirname "$1")" || exit 1
        if [ "$2" = unset ]; then
            git config --file "$1" --unset-all core.hooksPath 2>/dev/null; rc=$?
            [ "$rc" -eq 0 ] || [ "$rc" -eq 5 ]   # 5: there was nothing to unset
        else
            git config --file "$1" core.hooksPath "$v"
        fi
    ' sh "$DC_HOOKS_XDG_CONFIG" "$mode" >/dev/null 2>&1; then
        applied=failed
        echo "warning: could not set core.hooksPath in $DC_HOOKS_XDG_CONFIG in $name (a leftover config.lock beside it is one cause); verify.sh reports it" >&2
    fi
    printf '%s\napplied=%s\n' "$record" "$applied" | _dc_write_host_record "$name" "$docker" "$DC_HOST_HOOKS_RECORD" \
        || echo "warning: could not record the host's hooks path in $name; verify.sh then has nothing to compare against" >&2
}

# _dc_write_host_record <name> <docker> <path> -- THE ONE ROOT WRITE of a host record: stdin becomes
# <path> in the container, written AS ROOT into a root-owned directory (/run/jkb-host), through a
# temporary file and a rename, so nothing running as the container user can forge, half-write or
# delete it. The hooks record and the git-identity record both go through here, so there are not two
# copies of the root step to keep in step. rc is docker's.
_dc_write_host_record() { # _dc_write_host_record <name> <docker> <path>  (record text on stdin)
    local name="$1" docker="$2"
    # shellcheck disable=SC2016
    "$docker" exec -i -u root -e PATH=/usr/bin:/bin "$name" /bin/sh -c '
        set -e
        mkdir -p "$(dirname "$1")"; chown 0:0 "$(dirname "$1")"; chmod 755 "$(dirname "$1")"
        cat > "$1.new"; chmod 644 "$1.new"; mv -f "$1.new" "$1"
    ' sh "$3"
}

# dc_mirror_host_hooks <container name> <container.json> [docker command] -- run.sh's step, ON THE
# HOST: read the hooks path git on the host uses outside any repository, mirror that directory in,
# point the container's ~/.config/git/config at it, and record what happened. Prints what happened;
# always returns 0, because a start must not stop over hooks. verify.sh reports what git in there
# ends up using.
#
# A repository's own core.hooksPath is not this step's business: it travels with the repository,
# which is mounted, and a relative one resolves inside it.
dc_mirror_host_hooks() { # dc_mirror_host_hooks <name> <container.json> [docker]
    local name="$1" config="$2" docker="${3:-docker}" raw src dst="" rc=0 origin="" mirror="" mode
    raw="$(dc_global_hooks_path)" || rc=$?
    case "$rc" in
        0) ;;
        1) _dc_apply_host_hooks "$name" "$docker" unset "" "state=unset"
           echo "no core.hooksPath on the host; git in the container uses each repository's .git/hooks"; return 0 ;;
        *) _dc_apply_host_hooks "$name" "$docker" keep "" "state=unreadable"
           echo "warning: git on the host could not read its core.hooksPath, so no hooks were mirrored (run: $DC_HOOKS_SHOW_ORIGIN)" >&2; return 0 ;;
    esac
    origin="$(dc_global_hooks_path --show-origin 2>/dev/null)" || origin=""
    origin="${origin%%$'\t'*}"; origin="${origin#file:}"
    # What git in the container is told: the mirror's path for an absolute or ~/ value, the value
    # itself when it means the same thing in there (relative: resolved in each repository; empty:
    # "/", i.e. no hooks, as on the host), and nothing for ~otheruser/, which has no home in here.
    # Round 5 found a relative value applied as nothing while 3e read that as agreement.
    local applied=-
    if [ -z "$raw" ]; then
        applied=""
        echo "warning: the host's core.hooksPath is set to the empty string, which git reads as '/': it runs no hooks there, and there is nothing to mirror" >&2
    elif ! dst="$(dc_container_hooks_dir "$raw")"; then
        dst=""
        case "$raw" in "~"*) applied=- ;; *) applied="$raw" ;; esac
        echo "the host's core.hooksPath ($raw) needs no mirror, or cannot have one: git resolves it inside each repository, or it names another user's home"
    else
        applied="$dst"
        case "$(dc_hooks_mount_verdict "$dst" "$config")" in
            bind)   mirror=skipped
                    echo "the host's core.hooksPath ($raw) is inside a directory the container mounts from the host, so git in there already runs the host's own copy; nothing to mirror" ;;
            volume) mirror=skipped; dst=""; applied=-
                    echo "warning: the host's core.hooksPath ($raw) lands inside one of the container's volumes in there, so it is not mirrored, and git in the container runs whatever that volume holds" >&2 ;;
            *)
                # The HOST's expansion of the same value is where the files are.
                if ! src="$(dc_global_hooks_path --path)" || [ ! -d "$src" ]; then
                    mirror=failed
                    echo "warning: the host's core.hooksPath ($raw) is not a directory here, so there is nothing to mirror. Whatever an earlier start mirrored stays in the container and keeps running" >&2
                elif dc_mirror_hooks "$src" "$dst" "$name" "$docker"; then
                    mirror=ok
                else
                    mirror=failed
                    echo "warning: the host's git hooks were not mirrored into $name; git in there runs whatever was there before (see above)" >&2
                fi ;;
        esac
    fi
    if [ "$applied" = - ]; then mode=unset; else mode=set; fi
    _dc_apply_host_hooks "$name" "$docker" "$mode" "$applied" \
        "$(printf 'state=value\nvalue=%s\norigin=%s\nmirror=%s' "$raw" "$origin" "$mirror")"
    return 0
}

# THE CONTAINER'S GIT IDENTITY COMES FROM THE KIT HOME, NOT FROM VS CODE'S COPY (README, "Git commits
# as the kit's identity, which beats VS Code's copy"). An operator-written file in git-config format,
#   git config --file ~/.local/share/jkb-container-kit/git-identity user.name "<name>"
#   git config --file ~/.local/share/jkb-container-kit/git-identity user.email "<email>"
# in the 0700 kit home, which the auto-mode posture Edit-denies and the sandbox cannot write: no
# agent can choose whose name a commit carries. The value is never in the repository, the image,
# container.json or anything run.sh or verify.sh prints. NEVER DERIVED from the host's own
# ~/.gitconfig, which holds the personal email this exists to keep out.
DC_GIT_IDENTITY_FILE="$DC_KIT_HOME/git-identity"
# What this start did with it, written by the same root step as the hooks record (/run/jkb-host is
# root-owned). verify.sh's 3h reads it with identity_record_verdict.
DC_HOST_IDENTITY_RECORD="/run/jkb-host/git-identity"
# VS Code's container-local copy of the host's ~/.gitconfig. Git lets it beat ~/.config/git/config,
# so its identity keys are what the kit's value has to win over.
DC_CTR_GITCONFIG="/home/vscode/.gitconfig"

# dc_read_kit_identity [file] -- ON THE HOST: the kit's user.name and user.email, one per line.
#   rc 0  set: exactly one of each, neither empty nor holding a control character (a newline
#         included), and the email with exactly one @
#   rc 1  unset: there is no file
#   rc 2  invalid: the file is there and is not such an identity (nothing is printed)
#   rc 3  unreadable: the file is there and git cannot read it
# A subshell function that drops the caller's repository selection, the rule every git call in these
# scripts follows (docs/git-hooks-installer.md); `--file` reads that one file and nothing else.
# Read NUL-separated (`--null`) and turned into 0x1e, a control character: a value spelled with an
# escaped newline stays one value and fails the control-character test, and a second value puts a
# separator between the two, which fails the same test.
dc_read_kit_identity() ( # dc_read_kit_identity [file]
    unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
    f="${1:-$DC_GIT_IDENTITY_FILE}"
    { [ -e "$f" ] || [ -L "$f" ]; } || exit 1
    { [ -f "$f" ] && [ -r "$f" ]; } || exit 3
    cd / || exit 3
    out=""
    for key in user.name user.email; do
        git config --file "$f" --get-all "$key" >/dev/null 2>&1; rc=$?
        case "$rc" in 0) ;; 1) exit 2 ;; *) exit 3 ;; esac
        vals="$(git config --file "$f" --null --get-all "$key" 2>/dev/null | tr '\000' '\036')"
        v="${vals%$'\036'}"
        case "$v" in ""|*[[:cntrl:]]*) exit 2 ;; esac
        if [ "$key" = user.email ]; then
            at="${v//[^@]/}"
            [ "${#at}" -eq 1 ] || exit 2
        fi
        out="$out$v"$'\n'
    done
    printf '%s' "$out"
)

# dc_apply_git_identity <container name> [docker command] [kit file] -- run.sh's "git identity" step,
# ON THE HOST. Never fatal (always rc 0), like the hooks step: verify.sh's 3h reports what git in
# there ends up using. Its messages name the kit file and key names, NEVER the name or the email: a
# kit button's or a run request's output can end up in Code Factory's terminal or a jkb execution
# record.
#   1. read the kit file here (dc_read_kit_identity);
#   2. AS THE CONTAINER USER, in one exec, with the values on stdin (never argv, the hooks step's
#      rule): set user.name, user.email and user.useConfigOnly=true in ~/.config/git/config with
#      `git config --file`, so core.hooksPath and every other line survive -- the fallthrough git
#      reads whenever ~/.gitconfig does not set the key. Then strip from ~/.gitconfig (VS Code's
#      container-local copy; the host's file is never touched), only when it is a regular file, the
#      user.name/user.email that differ from the kit's and every author.*/committer.* name and email,
#      which beat user.* for the ident they name (measured, git 2.51.1). A file with nothing to strip
#      is left byte for byte alone. With no kit file, the XDG identity keys are left as they are (they
#      may be the operator's own `git config --global` from a container with no ~/.gitconfig) and
#      only useConfigOnly is set, so a container with no identity anywhere refuses to commit rather
#      than committing as a guessed vscode@<hostname>. An invalid or unreadable file applies nothing;
#   3. AS ROOT, the record (_dc_write_host_record):
#        state=set|unset|invalid|unreadable
#        name=<kit name>  email=<kit email>   (state=set only)
#        stripped=<comma list of key names>|-
#        applied=ok|failed|kept
#      `failed` is its own word for the hooks record's reason: a leftover config.lock must not read
#      as "nothing to do".
dc_apply_git_identity() { # dc_apply_git_identity <name> [docker] [kit file]
    local name="$1" docker="${2:-docker}" file="${3:-$DC_GIT_IDENTITY_FILE}" ident rc=0 state mode
    local kname="" kemail="" stripped=- applied=kept out
    ident="$(dc_read_kit_identity "$file")" || rc=$?
    case "$rc" in
        0) state=set; mode=set; kname="${ident%%$'\n'*}"; kemail="${ident#*$'\n'}"; kemail="${kemail%$'\n'}" ;;
        1) state=unset; mode=unset ;;
        2) state=invalid; mode="" ;;
        *) state=unreadable; mode="" ;;
    esac
    if [ -n "$mode" ]; then
        # shellcheck disable=SC2016
        if out="$(printf '%s\n%s\n%s\n' "$mode" "$kname" "$kemail" | "$docker" exec -i -e PATH=/usr/bin:/bin "$name" /bin/sh -c '
            IFS= read -r mode; IFS= read -r want_name; IFS= read -r want_email
            xdg="$1"; gc="$2"
            mkdir -p "$(dirname "$xdg")" || exit 1
            # --replace-all: a key already holding two values makes a plain set exit 5, which would
            # record applied=failed on every start with a config.lock remedy that is not the cause.
            if [ "$mode" = set ]; then
                git config --file "$xdg" --replace-all user.name "$want_name" || exit 1
                git config --file "$xdg" --replace-all user.email "$want_email" || exit 1
            fi
            git config --file "$xdg" --replace-all user.useConfigOnly true || exit 1
            stripped=""
            if [ "$mode" = set ] && [ -f "$gc" ] && [ ! -L "$gc" ]; then
                for k in user.name user.email author.name author.email committer.name committer.email; do
                    have="$(git config --file "$gc" --get-all "$k" 2>/dev/null)" || continue
                    case "$k" in
                        user.name)  [ "$have" = "$want_name" ] && continue ;;
                        user.email) [ "$have" = "$want_email" ] && continue ;;
                    esac
                    git config --file "$gc" --unset-all "$k" || exit 1
                    stripped="$stripped${stripped:+,}$k"
                done
            fi
            printf "%s\n" "${stripped:--}"
        ' sh "$DC_HOOKS_XDG_CONFIG" "$DC_CTR_GITCONFIG" 2>/dev/null)"; then
            applied=ok; stripped="${out:--}"
        else
            applied=failed
            echo "warning: could not set git's identity in $DC_HOOKS_XDG_CONFIG in $name (a leftover config.lock beside it, or beside $DC_CTR_GITCONFIG, is one cause); verify.sh reports it" >&2
        fi
    fi
    if [ "$state" = set ]; then
        printf 'state=set\nname=%s\nemail=%s\nstripped=%s\napplied=%s\n' "$kname" "$kemail" "$stripped" "$applied"
    else
        printf 'state=%s\nstripped=%s\napplied=%s\n' "$state" "$stripped" "$applied"
    fi | _dc_write_host_record "$name" "$docker" "$DC_HOST_IDENTITY_RECORD" \
        || echo "warning: could not record git's identity in $name; verify.sh then reports the record missing" >&2
    case "$state" in
        set)    [ "$applied" = failed ] || echo "git in the container commits as the kit's identity (from $file)"
                [ "$stripped" = - ] || echo "removed $stripped from the container's $DC_CTR_GITCONFIG (VS Code's copy), which would have overridden it" ;;
        unset)  echo "no kit git identity at $file, so git in the container commits only as what its own config says, and refuses when that is nothing. To set one, on the host:"
                echo "  git config --file $file user.name \"<name>\""
                echo "  git config --file $file user.email \"<email>\"" ;;
        invalid) echo "warning: $file is not a valid git identity (one user.name and one user.email, no control characters, the email with exactly one @), so nothing was applied" >&2 ;;
        *)      echo "warning: $file could not be read, so no git identity was applied" >&2 ;;
    esac
    return 0
}

# fetch_upstream <url> <dest> [retry-delay-seconds] — the one fetch every generate-*.sh makes.
# A transient failure is retried: four more attempts, five seconds apart, each bounded to a minute.
# A single `curl -fsSL` failed CI's drift check on one 503 from raw.githubusercontent.com, and
# check-drift.sh rightly reports that as UNCHECKED -- a red build for a blip nobody can fix. It is
# still a failure when every attempt fails: curl's exit status is returned, so a generator under
# `set -e` stops and the drift check still says UNCHECKED rather than "no drift".
# `--retry-all-errors` because curl's own `--retry` treats a refused or reset connection as final.
# The delay is an argument only so check-drift.sh --self-test can drive the real flags quickly.
fetch_upstream() {
    curl -fsSL --retry 4 --retry-delay "${3:-5}" --retry-all-errors --max-time 60 -o "$2" "$1"
}
