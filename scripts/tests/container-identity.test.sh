#!/usr/bin/env bash
# fast-tier-paths: .container/*
# The dev container's git identity (.container/lib.sh's dc_read_kit_identity and
# dc_apply_git_identity, run.sh's "git identity" step), against a stub `docker` that runs the
# container-side script locally under a scratch root, as container-hooks.test.sh does for the hooks.
#
# Why it exists: the container had no git identity of its own, so every brief had to pass
# `-c user.name/-c user.email`, and VS Code's copy of the host's ~/.gitconfig carried the personal
# email whenever it arrived. The kit now sets the operator's chosen identity from a file in the kit
# home, and strips what in VS Code's copy would override it. These cases pin that, and pin the
# git precedence the design rests on (measured on git 2.51.1).
#
# A FAKE IDENTITY THROUGHOUT, `Kit Test <kit@example.invalid>`: check-config.sh refuses any other
# email-shaped literal under .container/, and no real one belongs in a test either.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=.container/lib.sh
. "$repo_root/.container/lib.sh"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir
isolate_git "$work/home"
# lib.sh computed the kit's home from the REAL HOME when it was sourced above, and the identity file
# from that: both are pointed into the scratch home before any case runs.
DC_KIT_HOME="$HOME/.local/share/jkb-container-kit"; DC_KIT_DIR="$DC_KIT_HOME/kit"
DC_GIT_IDENTITY_FILE="$DC_KIT_HOME/git-identity"

KIT_NAME="Kit Test"
KIT_EMAIL="kit@example.invalid"
# Every case's step output is appended here, and case 8 greps it for the name and the email.
ALL_OUT="$work/all-output"; : > "$ALL_OUT"

# A stub `docker` for `exec`. Every absolute path argument after the program is re-rooted under
# $CTR_ROOT, so "the container" is a scratch directory. `-u root` runs with a `chown` shim that
# succeeds (the test is not root, and the root step chowns its directory to 0:0). The caller's
# repository selection is dropped, because a real `docker exec` does not carry the host's
# environment in. Each call is logged as its user, the program as spelled, and whether PATH was
# pinned.
make_stub() {
    stub_dir="$work/stub-$RANDOM"; mkdir -p "$stub_dir/bin" "$stub_dir/shim" "$stub_dir/root"
    stub_dir="$(cd "$stub_dir" && pwd -P)"
    printf '#!/bin/sh\nexit 0\n' > "$stub_dir/shim/chown"; chmod +x "$stub_dir/shim/chown"
    cat > "$stub_dir/bin/docker" <<'STUB'
#!/usr/bin/env bash
[ "$1" = exec ] || { echo "stub docker: only exec" >&2; exit 2; }
shift; user=vscode; pinned=no
while [ $# -gt 0 ]; do
    case "$1" in
        -i) shift ;;
        -u) user="$2"; shift 2 ;;
        -e) [ "$2" = PATH=/usr/bin:/bin ] && pinned=yes; shift 2 ;;
        *)  break ;;
    esac
done
shift   # the container name
printf '%s %s pinned=%s\n' "$user" "$1" "$pinned" >> "$DOCKER_LOG"
prog="$1"; shift
args=("$prog")
for a in "$@"; do case "$a" in /*) args+=("$CTR_ROOT$a") ;; *) args+=("$a") ;; esac; done
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
if [ "$user" = root ]; then PATH="$ROOT_SHIM:$PATH" exec "${args[@]}"; fi
exec "${args[@]}"
STUB
    chmod +x "$stub_dir/bin/docker"
    export CTR_ROOT="$stub_dir/root" ROOT_SHIM="$stub_dir/shim" DOCKER_LOG="$stub_dir/log"
    : > "$DOCKER_LOG"
    docker_cmd="$stub_dir/bin/docker"
    xdg="$CTR_ROOT$DC_HOOKS_XDG_CONFIG"; gc="$CTR_ROOT$DC_CTR_GITCONFIG"; rec="$CTR_ROOT$DC_HOST_IDENTITY_RECORD"
    ctrhome="$CTR_ROOT/home/vscode"
}

# kit_file -- the operator's file, written the way the README tells them to.
kit_file() {
    rm -f "$DC_GIT_IDENTITY_FILE"; mkdir -p "$DC_KIT_HOME"
    git config --file "$DC_GIT_IDENTITY_FILE" user.name "$KIT_NAME"
    git config --file "$DC_GIT_IDENTITY_FILE" user.email "$KIT_EMAIL"
}

# step -- run the step; its combined output in $out, also kept for case 8.
step() {
    out="$(dc_apply_git_identity ctr "$docker_cmd" 2>&1)"
    printf '%s\n' "$out" >> "$ALL_OUT"
}

# ident <AUTHOR|COMMITTER> -- what git in the scratch container home would put on a commit made
# outside any repository, the timestamp dropped; empty when git refuses.
ident() {
    local i
    i="$(cd / && HOME="$ctrhome" git var "GIT_$1_IDENT" 2>/dev/null)" || return 0
    printf '%s' "${i% * *}"
}

case1_the_kit_identity_reaches_the_xdg_config() {
    make_stub; kit_file
    mkdir -p "$(dirname "$xdg")"; git config --file "$xdg" core.hooksPath /home/vscode/.config/git/hooks
    step
    local want="$KIT_NAME <$KIT_EMAIL>" bad=""
    [ "$(git config --file "$xdg" --get user.name)" = "$KIT_NAME" ] || bad="$bad [xdg user.name]"
    [ "$(git config --file "$xdg" --get user.email)" = "$KIT_EMAIL" ] || bad="$bad [xdg user.email]"
    [ "$(git config --file "$xdg" --get user.useConfigOnly)" = true ] || bad="$bad [useConfigOnly]"
    [ "$(git config --file "$xdg" --get core.hooksPath)" = /home/vscode/.config/git/hooks ] || bad="$bad [core.hooksPath lost]"
    [ "$(cat "$rec" 2>/dev/null)" = "$(printf 'state=set\nname=%s\nemail=%s\nstripped=-\napplied=ok' "$KIT_NAME" "$KIT_EMAIL")" ] || bad="$bad [record: $(tr '\n' ' ' < "$rec" 2>/dev/null)]"
    [ "$(ident AUTHOR)" = "$want" ] && [ "$(ident COMMITTER)" = "$want" ] || bad="$bad [git var answers something else]"
    [ ! -e "$gc" ] || bad="$bad [a ~/.gitconfig was created]"
    if [ -z "$bad" ]; then ok "with no ~/.gitconfig, the kit's identity and useConfigOnly land in the XDG config beside core.hooksPath, and git commits as it"
    else fail "with no ~/.gitconfig, the kit's identity and useConfigOnly land in the XDG config beside core.hooksPath, and git commits as it" "$bad out=$out"; fi
}

case2_conflicting_keys_in_vscodes_copy_are_stripped() {
    make_stub; kit_file
    mkdir -p "$ctrhome"
    git config --file "$gc" user.name "$KIT_NAME"
    git config --file "$gc" user.email other@example.invalid
    git config --file "$gc" author.email author@example.invalid
    git config --file "$gc" alias.st status
    git config --file "$gc" core.hooksPath /home/vscode/.config/git/hooks
    step
    local want="$KIT_NAME <$KIT_EMAIL>" bad=""
    ! git config --file "$gc" --get user.email >/dev/null || bad="$bad [user.email kept]"
    ! git config --file "$gc" --get author.email >/dev/null || bad="$bad [author.email kept]"
    [ "$(git config --file "$gc" --get user.name)" = "$KIT_NAME" ] || bad="$bad [an agreeing user.name was removed]"
    [ "$(git config --file "$gc" --get alias.st)" = status ] || bad="$bad [alias lost]"
    [ "$(git config --file "$gc" --get core.hooksPath)" = /home/vscode/.config/git/hooks ] || bad="$bad [core.hooksPath lost]"
    grep -qx 'stripped=user.email,author.email' "$rec" || bad="$bad [record: $(tr '\n' ' ' < "$rec")]"
    [ "$(ident AUTHOR)" = "$want" ] && [ "$(ident COMMITTER)" = "$want" ] || bad="$bad [git var: $(ident AUTHOR) / $(ident COMMITTER)]"
    [[ "$out" == *"removed user.email,author.email"* ]] || bad="$bad [the removal was not said]"
    if [ -z "$bad" ]; then ok "VS Code's copy loses the identity keys that differ, keeps everything else, and the record names what was removed"
    else fail "VS Code's copy loses the identity keys that differ, keeps everything else, and the record names what was removed" "$bad out=$out"; fi
}

case3_an_agreeing_copy_is_left_byte_for_byte() {
    make_stub; kit_file
    mkdir -p "$ctrhome"
    printf '[user]\n\tname = %s\n\temail = %s\n[alias]\n\tst = status\n' "$KIT_NAME" "$KIT_EMAIL" > "$gc"
    cp "$gc" "$work/gc-before"
    local ino; ino="$(inode_of "$gc")"
    step
    if [ "$(inode_of "$gc")" = "$ino" ] && cmp -s "$gc" "$work/gc-before" && grep -qx 'stripped=-' "$rec"; then
        ok "a ~/.gitconfig that already agrees is not rewritten (same inode, same bytes)"
    else
        fail "a ~/.gitconfig that already agrees is not rewritten (same inode, same bytes)" "inode $ino -> $(inode_of "$gc") rec=$(tr '\n' ' ' < "$rec")"
    fi
}

case4_no_kit_file_leaves_the_identity_and_sets_use_config_only() {
    make_stub; rm -f "$DC_GIT_IDENTITY_FILE"
    mkdir -p "$(dirname "$xdg")"
    git config --file "$xdg" user.name Mine; git config --file "$xdg" user.email mine@example.invalid
    mkdir -p "$ctrhome"; git config --file "$gc" author.email author@example.invalid
    step
    local bad=""
    [ "$(git config --file "$xdg" --get user.name)" = Mine ] && [ "$(git config --file "$xdg" --get user.email)" = mine@example.invalid ] || bad="$bad [XDG identity changed]"
    [ "$(git config --file "$xdg" --get user.useConfigOnly)" = true ] || bad="$bad [useConfigOnly not set]"
    [ "$(git config --file "$gc" --get author.email)" = author@example.invalid ] || bad="$bad [~/.gitconfig stripped with no kit value]"
    [ "$(head -1 "$rec")" = state=unset ] && grep -qx applied=ok "$rec" && ! grep -qE '^(name|email)=' "$rec" || bad="$bad [record: $(tr '\n' ' ' < "$rec")]"
    [[ "$out" == *"git config --file $DC_GIT_IDENTITY_FILE user.name \"<name>\""* ]] \
        && [[ "$out" == *"git config --file $DC_GIT_IDENTITY_FILE user.email \"<email>\""* ]] || bad="$bad [the commands were not named]"
    if [ -z "$bad" ]; then ok "with no kit file, the container's identity is left alone, useConfigOnly is set, the record says unset and the step names the two commands"
    else fail "with no kit file, the container's identity is left alone, useConfigOnly is set, the record says unset and the step names the two commands" "$bad out=$out"; fi
}

case5_an_invalid_kit_file_applies_nothing() {
    local bad="" label
    for label in empty-name newline no-at two-at two-emails; do
        make_stub; rm -f "$DC_GIT_IDENTITY_FILE"; mkdir -p "$DC_KIT_HOME"
        case "$label" in
            empty-name) printf '[user]\n\tname =\n\temail = %s\n' "$KIT_EMAIL" ;;
            newline)    printf '[user]\n\tname = "Kit\\nTest"\n\temail = %s\n' "$KIT_EMAIL" ;;
            no-at)      printf '[user]\n\tname = %s\n\temail = kit.example.invalid\n' "$KIT_NAME" ;;
            two-at)     printf '[user]\n\tname = %s\n\temail = kit@@example.invalid\n' "$KIT_NAME" ;;
            two-emails) printf '[user]\n\tname = %s\n\temail = %s\n\temail = %s\n' "$KIT_NAME" "$KIT_EMAIL" "$KIT_EMAIL" ;;
        esac > "$DC_GIT_IDENTITY_FILE"
        step
        [ ! -e "$xdg" ] || bad="$bad [$label: the XDG config was written]"
        [ "$(cat "$rec" 2>/dev/null)" = "$(printf 'state=invalid\nstripped=-\napplied=kept')" ] || bad="$bad [$label: record $(tr '\n' ' ' < "$rec" 2>/dev/null)]"
        [[ "$out" == *"$DC_GIT_IDENTITY_FILE is not a valid git identity"* ]] || bad="$bad [$label: not said]"
        [ "$(grep -c '^vscode ' "$DOCKER_LOG")" = 0 ] || bad="$bad [$label: the container user's step ran]"
    done
    if [ -z "$bad" ]; then ok "an empty name, a newline, no @, two @ or two emails is refused as invalid, nothing is applied, and the file is named"
    else fail "an empty name, a newline, no @, two @ or two emails is refused as invalid, nothing is applied, and the file is named" "$bad"; fi
}

case5b_an_unreadable_kit_file_applies_nothing() {
    make_stub; kit_file; chmod 000 "$DC_GIT_IDENTITY_FILE"
    if [ -r "$DC_GIT_IDENTITY_FILE" ]; then
        chmod 600 "$DC_GIT_IDENTITY_FILE"; skip "${FUNCNAME[0]}: running as root, nothing is unreadable"; return 0
    fi
    step
    chmod 600 "$DC_GIT_IDENTITY_FILE"
    if [ ! -e "$xdg" ] && [ "$(head -1 "$rec")" = state=unreadable ] && grep -qx applied=kept "$rec"; then
        ok "an unreadable kit file applies nothing and is recorded as unreadable"
    else
        fail "an unreadable kit file applies nothing and is recorded as unreadable" "rec=$(tr '\n' ' ' < "$rec") out=$out"
    fi
}

case6_a_leftover_lock_is_recorded_as_failed() {
    make_stub; kit_file
    mkdir -p "$(dirname "$xdg")"; : > "$xdg.lock"
    step
    if grep -qx applied=failed "$rec" && grep -qx state=set "$rec" && [[ "$out" == *"could not set git's identity"* ]]; then
        ok "a write blocked by a leftover config.lock is recorded as applied=failed, and said"
    else
        fail "a write blocked by a leftover config.lock is recorded as applied=failed, and said" "rec=$(tr '\n' ' ' < "$rec") out=$out"
    fi
}

case7_the_host_read_ignores_the_callers_repository() {
    make_stub; kit_file
    local r="$work/repo-$RANDOM"; git init -q "$r"
    out="$(GIT_DIR="$r/.git" GIT_WORK_TREE="$r" dc_apply_git_identity ctr "$docker_cmd" 2>&1)"
    printf '%s\n' "$out" >> "$ALL_OUT"
    if grep -qx state=set "$rec" && grep -qx applied=ok "$rec"; then
        ok "with the caller's GIT_DIR and GIT_WORK_TREE set, the host still reads the kit file"
    else
        fail "with the caller's GIT_DIR and GIT_WORK_TREE set, the host still reads the kit file" "rec=$(tr '\n' ' ' < "$rec") out=$out"
    fi
}

case7b_every_exec_names_its_program_and_pins_path() {
    make_stub; kit_file
    step
    local want; want="$(printf 'vscode /bin/sh pinned=yes\nroot /bin/sh pinned=yes')"
    if [ "$(cat "$DOCKER_LOG")" = "$want" ]; then
        ok "the step runs the config as the container user and the record as root, each /bin/sh with PATH pinned"
    else
        fail "the step runs the config as the container user and the record as root, each /bin/sh with PATH pinned" "$(tr '\n' ';' < "$DOCKER_LOG")"
    fi
}

# A SYMLINKED ~/.gitconfig IS NEVER WRITTEN THROUGH. `git config --file <link> --unset-all` edits
# the link's target (measured, git 2.51.1), which could be any file the container user can write.
case7c_a_symlinked_gitconfig_is_not_written_through() {
    make_stub; kit_file
    mkdir -p "$ctrhome"
    local target="$work/target-$RANDOM"
    printf '[user]\n\temail = other@example.invalid\n[author]\n\temail = author@example.invalid\n' > "$target"
    cp "$target" "$work/target-before"
    ln -s "$target" "$gc"
    step
    if cmp -s "$target" "$work/target-before" && [ -L "$gc" ] && grep -qx 'stripped=-' "$rec" && grep -qx applied=ok "$rec"; then
        ok "a ~/.gitconfig that is a symlink is left alone: its target is byte for byte untouched and nothing is recorded as stripped"
    else
        fail "a ~/.gitconfig that is a symlink is left alone: its target is byte for byte untouched and nothing is recorded as stripped" "target=$(tr '\n' ' ' < "$target") rec=$(tr '\n' ' ' < "$rec")"
    fi
}

# A MULTI-VALUED XDG user.email (two `git config --add` runs, say) ends as the kit's single value,
# rather than failing every start with git's exit 5.
case7d_a_multi_valued_xdg_identity_ends_as_the_kits() {
    make_stub; kit_file
    mkdir -p "$(dirname "$xdg")"
    printf '[user]\n\temail = one@example.invalid\n\temail = two@example.invalid\n\tname = A\n\tname = B\n' > "$xdg"
    step
    if [ "$(git config --file "$xdg" --get-all user.email)" = "$KIT_EMAIL" ] \
       && [ "$(git config --file "$xdg" --get-all user.name)" = "$KIT_NAME" ] && grep -qx applied=ok "$rec"; then
        ok "an XDG config holding two user.email and two user.name values ends with the kit's single value of each"
    else
        fail "an XDG config holding two user.email and two user.name values ends with the kit's single value of each" "xdg=$(tr '\n' ' ' < "$xdg") rec=$(tr '\n' ' ' < "$rec") out=$out"
    fi
}

# Last: it reads what every case above printed.
case8_no_output_carries_the_name_or_the_email() {
    if [ ! -s "$ALL_OUT" ]; then fail "no output from the step carries the kit's name or email" "no output was captured"; return; fi
    if grep -qF -e "$KIT_NAME" -e "$KIT_EMAIL" "$ALL_OUT"; then
        fail "no output from the step carries the kit's name or email" "$(grep -F -e "$KIT_NAME" -e "$KIT_EMAIL" "$ALL_OUT" | head -3)"
    else
        ok "no output from the step carries the kit's name or email ($(grep -c . "$ALL_OUT") lines read)"
    fi
}

# THE PRECEDENCE THE DESIGN RESTS ON, pinned with real git (measured on git 2.51.1).
case10_git_precedence_the_design_rests_on() {
    local h="$work/prec-$RANDOM" bad="" a c
    mkdir -p "$h/.config/git"
    git config --file "$h/.config/git/config" user.name "$KIT_NAME"
    git config --file "$h/.config/git/config" user.email "$KIT_EMAIL"
    : > "$h/.gitconfig"
    a="$(cd / && HOME="$h" git var GIT_AUTHOR_IDENT 2>/dev/null)"
    [ "${a% * *}" = "$KIT_NAME <$KIT_EMAIL>" ] || bad="$bad [an empty ~/.gitconfig hid the XDG user.*: $a]"
    git config --file "$h/.gitconfig" author.email author@example.invalid
    a="$(cd / && HOME="$h" git var GIT_AUTHOR_IDENT 2>/dev/null)"; c="$(cd / && HOME="$h" git var GIT_COMMITTER_IDENT 2>/dev/null)"
    [ "${a% * *}" = "$KIT_NAME <author@example.invalid>" ] || bad="$bad [author.email did not beat XDG user.email for the author: $a]"
    [ "${c% * *}" = "$KIT_NAME <$KIT_EMAIL>" ] || bad="$bad [author.email reached the committer: $c]"
    rm -rf "$h"; mkdir -p "$h/.config/git"
    git config --file "$h/.config/git/config" user.useConfigOnly true
    (cd / && HOME="$h" EMAIL='' git var GIT_AUTHOR_IDENT >/dev/null 2>&1); a=$?
    [ "$a" = 128 ] || bad="$bad [useConfigOnly with no identity: git var exited $a, not 128]"
    if [ -z "$bad" ]; then ok "git: an empty ~/.gitconfig lets the XDG user.* through, author.email beats it for the author only, useConfigOnly with none refuses"
    else fail "git: an empty ~/.gitconfig lets the XDG user.* through, author.email beats it for the author only, useConfigOnly with none refuses" "$bad"; fi
}

run_cases case1_the_kit_identity_reaches_the_xdg_config \
          case2_conflicting_keys_in_vscodes_copy_are_stripped \
          case3_an_agreeing_copy_is_left_byte_for_byte \
          case4_no_kit_file_leaves_the_identity_and_sets_use_config_only \
          case5_an_invalid_kit_file_applies_nothing \
          case5b_an_unreadable_kit_file_applies_nothing \
          case6_a_leftover_lock_is_recorded_as_failed \
          case7_the_host_read_ignores_the_callers_repository \
          case7b_every_exec_names_its_program_and_pins_path \
          case7c_a_symlinked_gitconfig_is_not_written_through \
          case7d_a_multi_valued_xdg_identity_ends_as_the_kits \
          case8_no_output_carries_the_name_or_the_email \
          case10_git_precedence_the_design_rests_on
finish
