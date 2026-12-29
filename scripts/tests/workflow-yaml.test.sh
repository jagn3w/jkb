#!/usr/bin/env bash
# fast-tier-paths: .github/workflows/* scripts/tests/workflow-yaml.test.sh
# Every .github/workflows/*.yml parses as YAML, with a real parser, and none runs its jobs twice for
# one push to a pull request's branch.
#
# GitHub rejects a workflow file that does not parse, and then runs NOTHING from it: no job, no
# failed check, only "Invalid workflow file" on the Actions page. Three `run:` lines written as plain
# scalars with a double-quoted `"check: test"` argument did exactly that — `: ` inside a plain
# scalar reads as a mapping — and every push went without CI. No grep can tell YAML's plain-scalar
# rules apart, so this parses each file.
#
# The parsers are ones already on the machine, so the suite needs no network: js-yaml from ui's
# installed dependencies (in the lockfile as a transitive dependency) when they are installed, and
# Ruby's bundled Psych (libyaml) otherwise, which the CI runner image ships. Every parser found
# checks every file, and each is first shown rejecting the defect above, so a parser too lenient to
# catch it cannot pass the suite.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

new_workdir

# parse_with <parser> <file>: exit 0 when the file parses, nonzero with the parser's error otherwise.
parse_with() {
    case "$1" in
        js-yaml)
            node -e 'require(process.argv[1]).load(require("fs").readFileSync(process.argv[2], "utf8"))' \
                "$js_yaml" "$2" 2>&1 | head -5
            return "${PIPESTATUS[0]}"
            ;;
        psych)
            ruby -ryaml -e 'YAML.safe_load(File.read(ARGV[0]), aliases: true)' "$2" 2>&1 | head -5
            return "${PIPESTATUS[0]}"
            ;;
    esac
}

parsers=()
js_yaml=""
if command -v node >/dev/null 2>&1; then
    for d in "$repo_root"/ui/node_modules/.pnpm/js-yaml@*/node_modules/js-yaml; do
        [ -f "$d/package.json" ] && js_yaml="$d" && break
    done
    [ -n "$js_yaml" ] && parsers+=(js-yaml)
fi
if command -v ruby >/dev/null 2>&1 && ruby -ryaml -e '' >/dev/null 2>&1; then
    parsers+=(psych)
fi

case_a_parser_exists() {
    if [ "${#parsers[@]}" -gt 0 ]; then
        ok "YAML parser(s) available: ${parsers[*]}"
    else
        fail "workflow yaml: parser" \
            "neither js-yaml (ui/node_modules; run pnpm install in ui/) nor Ruby's yaml is available"
    fi
}

# The defect that kept CI from running, verbatim in shape: each parser must reject it, or a green
# result below would mean nothing.
case_parser_rejects_the_defect() {
    local bad="$work/bad.yml" good="$work/good.yml" p out
    cat >"$bad" <<'EOF'
jobs:
  check:
    steps:
      - name: annotate test
        if: failure()
        run: ./scripts/ci-annotate.sh "$RUNNER_TEMP/test.log" "check: test"
EOF
    cat >"$good" <<'EOF'
jobs:
  check:
    steps:
      - name: annotate test
        if: failure()
        run: |
          ./scripts/ci-annotate.sh "$RUNNER_TEMP/test.log" "check: test"
EOF
    for p in "${parsers[@]}"; do
        if parse_with "$p" "$bad" >/dev/null; then
            fail "workflow yaml: $p rejects" "$p accepted a plain-scalar run: line holding ': '"
        else
            ok "$p rejects a plain-scalar run: line holding ': '"
        fi
        if out="$(parse_with "$p" "$good")"; then
            ok "$p accepts the same line as a block scalar"
        else
            fail "workflow yaml: $p accepts" "$out"
        fi
    done
}

case_every_workflow_parses() {
    local wf p out n=0
    for wf in "$repo_root"/.github/workflows/*.yml "$repo_root"/.github/workflows/*.yaml; do
        [ -e "$wf" ] || continue
        n=$((n + 1))
        for p in "${parsers[@]}"; do
            if out="$(parse_with "$p" "$wf")"; then
                ok "$p parses ${wf#"$repo_root"/}"
            else
                fail "workflow yaml: ${wf#"$repo_root"/} ($p)" "$out"
            fi
        done
    done
    [ "$n" -gt 0 ] || fail "workflow yaml: files" "no .github/workflows/*.yml found"
}

# double_trigger_with <parser> <file>: prints `double` when the workflow runs on both `push` and
# `pull_request` with its `push` not narrowed to named branches, `single` otherwise. Read from the
# parsed document, never the text: `on:` has a list form, a mapping form and a bare-string form.
# YAML 1.1 parsers read the bare key `on` as the boolean true, so both spellings are looked up.
double_trigger_with() {
    case "$1" in
        js-yaml)
            node -e '
                const d = require(process.argv[1]).load(require("fs").readFileSync(process.argv[2], "utf8"));
                let on = d.on !== undefined ? d.on : d.true;
                if (typeof on === "string") on = [on];
                let dbl = false;
                if (Array.isArray(on)) dbl = on.includes("push") && on.includes("pull_request");
                else if (on && typeof on === "object")
                    dbl = "push" in on && "pull_request" in on && !(on.push && on.push.branches);
                console.log(dbl ? "double" : "single");' "$js_yaml" "$2" 2>&1
            ;;
        psych)
            ruby -ryaml -e '
                d = YAML.safe_load(File.read(ARGV[0]), aliases: true)
                on = d.key?("on") ? d["on"] : d[true]
                on = [on] if on.is_a?(String)
                dbl = case on
                      when Array then on.include?("push") && on.include?("pull_request")
                      when Hash then on.key?("push") && on.key?("pull_request") &&
                                     !(on["push"].is_a?(Hash) && on["push"].key?("branches"))
                      else false end
                puts(dbl ? "double" : "single")' "$2" 2>&1
            ;;
    esac
}

# A workflow on both `push` and `pull_request` runs every job twice for each push to a branch with
# an open pull request, and its `${{ github.ref }}` concurrency group cannot cancel either run, since
# the two refs differ. Each parser is first shown flagging both spellings of that shape and passing
# the narrowed one, so a reader that sees nothing cannot pass the suite.
case_no_workflow_runs_twice_per_pr_push() {
    local p wf got
    printf 'on: [push, pull_request]\njobs: {}\n' >"$work/dbl-list.yml"
    printf 'on:\n  push:\n  pull_request:\njobs: {}\n' >"$work/dbl-map.yml"
    printf 'on:\n  push:\n    branches: [main]\n  pull_request:\njobs: {}\n' >"$work/narrow.yml"
    for p in "${parsers[@]}"; do
        for wf in dbl-list dbl-map; do
            got="$(double_trigger_with "$p" "$work/$wf.yml")"
            if [ "$got" = double ]; then ok "$p flags the $wf double trigger"
            else fail "workflow trigger: $p control" "$wf read as [$got], not double"; fi
        done
        got="$(double_trigger_with "$p" "$work/narrow.yml")"
        if [ "$got" = single ]; then ok "$p passes push narrowed to main plus pull_request"
        else fail "workflow trigger: $p control" "the narrowed trigger read as [$got], not single"; fi
        for wf in "$repo_root"/.github/workflows/*.yml "$repo_root"/.github/workflows/*.yaml; do
            [ -e "$wf" ] || continue
            got="$(double_trigger_with "$p" "$wf")"
            if [ "$got" = single ]; then ok "$p: ${wf#"$repo_root"/} runs once per pull request push"
            else fail "workflow trigger: ${wf#"$repo_root"/} ($p)" \
                "runs on push and pull_request with push not narrowed to branches [$got]"; fi
        done
    done
}

run_cases case_a_parser_exists case_parser_rejects_the_defect case_every_workflow_parses \
    case_no_workflow_runs_twice_per_pr_push
finish
