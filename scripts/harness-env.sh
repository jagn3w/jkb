# Sourced, never run (by cargo-pool.sh): the harness's environment mapped to jkb's neutral names,
# for the dev scripts' agent-tracing records. The ONE script that names a harness: owned by its
# adapter (crates/jkb-cli/src/harness/), so the trace helpers stay harness-neutral.
#
#   JKB_HARNESS_SESSION  the session the shell's agent runs in, every record's `session`
#   JKB_HARNESS          the harness's name, every such record's `harness`
#
# Claude Code exports its session id to every shell it runs (measured 2026-12-19:
# CLAUDE_CODE_SESSION_ID). A value already set wins, so a test or another harness can set its own;
# with neither, records are written without a session.
if [ -z "${JKB_HARNESS_SESSION:-}" ] && [ -n "${CLAUDE_CODE_SESSION_ID:-}" ]; then
    JKB_HARNESS_SESSION="$CLAUDE_CODE_SESSION_ID"
    JKB_HARNESS="${JKB_HARNESS:-claude-code}"
fi
