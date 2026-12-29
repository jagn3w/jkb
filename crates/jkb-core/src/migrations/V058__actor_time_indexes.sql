-- `session.summary` (and the sessions overview) find each actor's newest event with a grouped read of
-- the whole status and workflow logs: `SELECT agent_id, max(at) ... GROUP BY agent_id`. With no index
-- on the actor, each was a sort of the whole table with `julianday()` evaluated on every row.
-- Measured on the operator's database (2026-12-24, `jkb serve` op log): a one-session summary cost
-- about 360 ms of its own time with nothing contending, most of it in these scans and the whole-graph
-- work-state read, and 10-28 s under a land run's load, holding the reader every other client queued
-- on. The reads now convert the time once per group (`ms(max(at))`), and these indexes make the
-- grouped scans index-only: ordered by the actor, carrying the time and the item the read joins on.
-- Additive indexes on ordinary tables; no `reviews` index, since its actor is a CASE over a join.
CREATE INDEX IF NOT EXISTS idx_task_transitions_agent_at
    ON task_transitions (agent_id, at, item_id);
CREATE INDEX IF NOT EXISTS idx_workflow_transitions_actor_at
    ON workflow_transitions (actor, at, item_id);
