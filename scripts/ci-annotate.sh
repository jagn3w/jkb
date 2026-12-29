#!/usr/bin/env bash
# ci-annotate.sh <log> <title> — print one GitHub Actions error annotation carrying the last 60 lines
# of <log>, so the failure text reaches the check run's annotations: the one place GitHub serves a
# public repository's failure without a credential (its job logs need one). jkb's CI poller (`jkb serve`)
# reads that annotation into the failing check run's excerpt.
#
# A workflow step runs it with `if: failure()` after a step that tee'd its output to <log>. An empty
# or missing log still prints the annotation, naming that it had nothing to quote, so the failing job
# always carries a named line.
#
# GitHub's workflow-command encoding: in the message, `%` → `%25`, CR → `%0D`, LF → `%0A`; in the
# title property also `:` → `%3A` and `,` → `%2C`.
set -uo pipefail

if [ "$#" -ne 2 ]; then
    echo "usage: ci-annotate.sh <log> <title>" >&2
    exit 2
fi
log="$1"
title="$2"

# _encode_message — stdin, encoded as a workflow command's message, on one line.
_encode_message() {
    # Every LF becomes %0A, including the one after the last line, which is then dropped.
    sed -e 's/%/%25/g' -e 's/\r/%0D/g' | awk 'BEGIN { ORS = "%0A" } { print }' | sed -e 's/%0A$//'
}

_encode_property() {
    printf '%s' "$1" | sed -e 's/%/%25/g' -e 's/\r/%0D/g' -e 's/:/%3A/g' -e 's/,/%2C/g' \
        | awk 'BEGIN { ORS = "%0A" } { print }' | sed -e 's/%0A$//'
}

if [ -s "$log" ]; then
    message="$(tail -n 60 "$log" | _encode_message)"
else
    message="$(printf '%s had no output to quote (%s)' "$title" \
        "$([ -e "$log" ] && echo "the log is empty" || echo "no log was written")" | _encode_message)"
fi
printf '::error title=%s::%s\n' "$(_encode_property "$title")" "$message"
