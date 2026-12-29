-- Indexes for the reads Code Factory polls (`session.summary`, `task.board`, `task.unplanned`,
-- `mq.poll`), each named by a `slow_sql` line in `jkb serve`'s op log on 2026-12-25.
--
-- Every task's graph and board facts. The design graph's node read
-- (`design::snapshot::Snapshot::read_graph`) selected, for every task, columns stored after `content`
-- and `metadata` (`created_at`, `resolution`), so SQLite walked each long task body's overflow chain
-- only for the statement to drop the body; the board's card read (`board::rows`: `updated_at` and
-- the claim columns) and the queue's findings read (`queue::facts`: `priority`) did the same. This
-- partial index holds every column those reads take, so each plans as
-- `SCAN items USING COVERING INDEX idx_items_task_graph` and never reads a task's row. About 170
-- bytes a task.
CREATE INDEX IF NOT EXISTS idx_items_task_graph
    ON items (id, uid, status, priority, created_at, resolution, updated_at, claimant_id, claimed_at)
    WHERE kind = 'task';

-- The running run requests a work state reads (`work_state::read_evidence`). No index served
-- `state` alone, so the read scanned every run request ever filed. The statement repeats this
-- predicate word for word and names the index (`INDEXED BY`), so dropping it fails loudly.
CREATE INDEX IF NOT EXISTS idx_exec_requests_running_task
    ON exec_requests (task_id)
    WHERE state = 'running' AND task_id IS NOT NULL;

-- A claimed task's newest run request by session (`work_state::idle_since`'s run arm:
-- `task_id IN (…) GROUP BY task_id, session`, `max(created_at)`). With no index on `task_id` it
-- scanned the whole ledger; this one answers it as a covering search.
CREATE INDEX IF NOT EXISTS idx_exec_requests_task
    ON exec_requests (task_id, session, created_at)
    WHERE task_id IS NOT NULL;
