#!/usr/bin/env bash
# fast-tier-paths: .container/mutate-verify.sh .container/lib.sh
# .container/mutate-verify.sh's offline preflight: with no usable docker it runs no container guard,
# and it must then exit 77 with a summary saying nothing was tested -- never 0, which read as a pass
# to everything that ran it (exec-164).
#
# Only the preflight is reachable without a Docker host; the mutation run itself is CI's.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir

script="$repo_root/.container/mutate-verify.sh"
bash_bin="$(command -v bash)"

# A PATH holding only what the preflight needs before it asks for docker, so `command -v docker`
# cannot find one wherever this runs.
bare="$work/bare-bin"
mkdir -p "$bare"
ln -s "$(command -v dirname)" "$bare/dirname"

# expect_untested <label> <PATH> -- the run exits 77 and says nothing was tested.
expect_untested() {
    local label="$1" path="$2" out rc
    out="$(PATH="$path" "$bash_bin" "$script" 2>&1)"
    rc=$?
    if [ "$rc" -eq 77 ]; then
        ok "$label: exits 77"
    else
        fail "$label: exits 77" "got exit $rc: $out"
    fi
    case "$out" in
        *"NOTHING WAS TESTED"*) ok "$label: says nothing was tested" ;;
        *) fail "$label: says nothing was tested" "$out" ;;
    esac
}

case1_no_docker_on_path_is_not_a_pass() {
    expect_untested "docker not on PATH" "$bare"
}

case2_unreachable_daemon_is_not_a_pass() {
    local stub="$work/stub-bin"
    mkdir -p "$stub"
    ln -s "$(command -v dirname)" "$stub/dirname"
    # A docker that is installed but whose daemon does not answer: every call fails.
    printf '#!%s\nexit 1\n' "$bash_bin" > "$stub/docker"
    chmod +x "$stub/docker"
    expect_untested "daemon unreachable" "$stub"
}

run_cases case1_no_docker_on_path_is_not_a_pass case2_unreachable_daemon_is_not_a_pass
finish
