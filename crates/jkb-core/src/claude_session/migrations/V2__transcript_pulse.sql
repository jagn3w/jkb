-- Whether each live agent's transcript is growing (the Work floor's signal C): the size and
-- modification time of the file, sampled where the transcripts are (`jkb attest pulse`) and sent
-- only when the file's growing-or-quiet reading changes, plus at most one heartbeat a minute while
-- it grows. No line of any transcript is read: these two numbers are all that cross.
--
-- `agent_id` is '' for the session's main agent. `grew_at_ms` is when the sampler last saw the file
-- grow (NULL until it has), which is what the floor reads; `seen_at_ms` is when the row was last
-- written, so a pruned or stale sampler is visible.
--
-- One row per (session, agent). Observation, like the subagent activity beside it: not
-- changelogged, never reached by `jkb undo`, and pruned with its session. Its rowid moves forward on
-- every write (`ON CONFLICT ... DO UPDATE SET rowid = ...`), so `max(rowid)` is the floor's
-- "anything changed" lookup.
CREATE TABLE session_transcript_pulse (
    session     TEXT NOT NULL CHECK (length(session) > 0),
    agent_id    TEXT NOT NULL,
    size        INTEGER NOT NULL CHECK (size >= 0),
    mtime_ms    INTEGER NOT NULL,
    grew_at_ms  INTEGER,
    seen_at_ms  INTEGER NOT NULL,
    UNIQUE (session, agent_id)
);
