-- When a session's subagent was last heard from: any hook event of one of its tool calls, refreshed at
-- most once a minute (`claude_session::SUBAGENT_SEEN_REFRESH_MS`). `last_active` (V039) moves only at
-- a start or a resume, so a subagent that died without a stop — its `SubagentStop` lost to an
-- unreachable daemon (the hook is fail-open), or the agent stopped by its parent's `TaskStop`, which
-- sends no stop — kept the reading "running" for ever: measured 2026-12-22, five of the seven
-- subagents a coordinator session drew as running had been gone for between 90 minutes and two days.
-- The session summary reads a subagent quiet for `timeline::SUBAGENT_QUIET_AFTER_MS` with no end as
-- ended at this time, so it is not drawn as running.
--
-- Backfilled with `last_active`: the last activity the table holds for a row written before this
-- column. Observation, like the rest of the table: not changelogged.

ALTER TABLE claude_subagent_activity ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0;

UPDATE claude_subagent_activity SET last_seen = last_active;
