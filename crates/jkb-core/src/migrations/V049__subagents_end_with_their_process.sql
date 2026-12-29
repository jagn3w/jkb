-- A subagent never outlives its process (claude_session::end_open_subagents). Before this rule, a
-- process's end ended the session's open subagents only when no other row of the session was live,
-- so a coordinator resumed after a container rebuild (a new live row) kept the agents that died with
-- the old container running for ever. This applies the same rule once to the rows already recorded:
-- an open subagent (no end at or after its last activity) of a session whose every live row is named
-- and has a recorded process start, all later than the subagent's last activity, has ended at the
-- first end of one of the session's named processes after that activity — the process that ran it.
-- Observation tables, not changelogged, as claude_subagent_ends already is.
INSERT INTO claude_subagent_ends (session, agent_id, ended_at)
SELECT a.session, a.agent_id,
       (SELECT min(s.ended_at) FROM claude_sessions s
         WHERE s.session = a.session AND s.pid <> '' AND s.ended_at IS NOT NULL
           AND s.ended_at >= a.last_active)
  FROM claude_subagent_activity a
 WHERE NOT EXISTS (SELECT 1 FROM claude_subagent_ends e
                    WHERE e.session = a.session AND e.agent_id = a.agent_id
                      AND e.ended_at >= a.last_active)
   AND EXISTS (SELECT 1 FROM claude_sessions l
                WHERE l.session = a.session AND l.ended_at IS NULL)
   AND NOT EXISTS (SELECT 1 FROM claude_sessions l
                    WHERE l.session = a.session AND l.ended_at IS NULL
                      AND (l.pid = '' OR l.process_started_at IS NULL))
   AND a.last_active < (SELECT min(l.process_started_at) FROM claude_sessions l
                         WHERE l.session = a.session AND l.ended_at IS NULL)
   AND EXISTS (SELECT 1 FROM claude_sessions s
                WHERE s.session = a.session AND s.pid <> '' AND s.ended_at IS NOT NULL
                  AND s.ended_at >= a.last_active)
ON CONFLICT(session, agent_id) DO UPDATE
    SET ended_at = max(claude_subagent_ends.ended_at, excluded.ended_at);
