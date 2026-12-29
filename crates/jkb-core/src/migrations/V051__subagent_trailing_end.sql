-- The call that ends a subagent's run is its end, not a sign of life. V039 recorded every tool
-- call's `PostToolUse` (`exec.inbox.take`) as activity, and the `PostToolUse` of a subagent's
-- `SubagentHandback` arrives after its `SubagentStop`: measured 2026-12-21 on Claude Code 2.1.353,
-- 82 of the 89 subagents since 2026-12-19 with no visible end had one that this trailing event hid,
-- so they read running. The attest hook now sends that event as the agent's end
-- (`exec.inbox.take` with `ends_run`, the same `claude_session::subagent_ended` as its stop) and
-- never as activity; V039's rule is otherwise unchanged: any other hook event after the latest end
-- reopens the subagent.
--
-- The backfill ends every subagent whose end a later activity hid at that activity: for such a row,
-- `last_active` is the first activity after the end, which `subagent_active` moves once and then
-- leaves. A genuine resume still running is safe: with its end equal to its `last_active`, its next
-- tool call reopens it within seconds, so a misread heals itself. Rows with activity and no end at all
-- (a lost stop) are untouched. Observation, like the tables it updates: not changelogged.

UPDATE claude_subagent_ends
   SET ended_at = (SELECT a.last_active FROM claude_subagent_activity a
                    WHERE a.session = claude_subagent_ends.session
                      AND a.agent_id = claude_subagent_ends.agent_id)
 WHERE ended_at < (SELECT a.last_active FROM claude_subagent_activity a
                    WHERE a.session = claude_subagent_ends.session
                      AND a.agent_id = claude_subagent_ends.agent_id);
