-- When a session's subagent started, and when it was last seen active after its latest end (the
-- Sessions design, "A helper counts from when it starts, not from when it first speaks to jkb"). The
-- attest hook hears Claude Code's `SubagentStart` and every tool call's hook events, each carrying the
-- subagent's id and type: `attest.active` (the start), `attest.mint` (a Bash call's `PreToolUse`) and
-- `exec.inbox.take` (any tool call's `PostToolUse`) record them here
-- (`claude_session::subagent_active`). So a subagent is known, with its type, from its start, not
-- only once it binds to a task, files a run request or is in a jkb call.
--
-- A subagent runs while its `last_active` is later than its latest end (`claude_subagent_ends`): one
-- continued after it finished (a `SendMessage` to a finished agent, which Claude Code resumes from its
-- transcript) runs again from its first activity after that end, until its next stop. `last_active`
-- moves only forward, and only when it would change that reading (no row yet, or none since the
-- latest end), so a subagent's every tool call does not write. The session's last process end ends a
-- running one as it ends a stop-less one (`claude_session::end_open_subagents`).
--
-- One row per (session, subagent). Observation, like `claude_subagent_ends` beside it: not
-- changelogged, and `jkb undo` never reaches it. Pruned with its session.

CREATE TABLE claude_subagent_activity (
    session     TEXT NOT NULL CHECK (length(session) > 0),
    agent_id    TEXT NOT NULL CHECK (length(agent_id) > 0),
    agent_type  TEXT,
    started_at  INTEGER NOT NULL,
    last_active INTEGER NOT NULL,
    PRIMARY KEY (session, agent_id)
) WITHOUT ROWID;
