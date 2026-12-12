-- When a session's subagent finished (the Sessions design, "A helper agent counts while it runs;
-- finished ones fold away"): Claude Code's `SubagentStop`, which `attest.release` already hears to
-- drop the subagent's tickets and hand its run-request results to the session
-- (`exec_delivery.agent_gone_at`), is recorded here against the session, for every subagent and not
-- only those that filed a request. That hook is fail-open, so a stop can be lost: the end of the
-- session's last live process, a named one (`claude_session::ended`, `gone`), also writes a row for
-- every subagent the session's records name that has none, since a subagent never outlives the
-- process that ran it. While any row of the session, pid-less included, is live, nothing is written,
-- and a pid-less row's own end writes nothing (`claude_session::end_open_subagents`). A
-- row is never taken back, so no resume brings a subagent back. The session card counts a subagent as
-- running until it has a row here or its session has ended (`jkb_core::timeline::summary`).
--
-- One row per (session, subagent): a later stop moves its end forward, and a process end fills in
-- only a subagent with none. Observation, like `claude_sessions` beside
-- it: not changelogged, and `jkb undo` never reaches it. Pruned with its session.

CREATE TABLE claude_subagent_ends (
    session  TEXT NOT NULL CHECK (length(session) > 0),
    agent_id TEXT NOT NULL CHECK (length(agent_id) > 0),
    ended_at INTEGER NOT NULL,
    PRIMARY KEY (session, agent_id)
) WITHOUT ROWID;
