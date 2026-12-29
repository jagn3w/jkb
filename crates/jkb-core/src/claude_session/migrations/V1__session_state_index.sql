-- The sessions extension's first migration: its tables were created by the frozen legacy kernel
-- sequence, and an index on one of them is the extension's own DDL.
--
-- Whether a session is live (`work_state`'s session states, `claude_session::state`, the autonomy
-- watch's EXISTS read): each counted the session's process rows by `ended_at` and `pid`, a search
-- of the primary key that then read one table page per row, since a session's rows sit wherever
-- their insertion put them (`jkb serve`'s op log, 2026-12-26, with the build pools busy). Holding
-- both columns makes each read index-only:
-- `SEARCH claude_sessions USING COVERING INDEX idx_claude_sessions_state (session=?)`. A few bytes a
-- process row.
CREATE INDEX IF NOT EXISTS idx_claude_sessions_state
    ON claude_sessions (session, ended_at, pid);
