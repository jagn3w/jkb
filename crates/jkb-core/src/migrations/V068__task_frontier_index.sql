-- The ready frontier's own rows (`Query::evaluate` with `kind:task is:ready`, behind `task.ready`,
-- `jkb task next` and every frontier read of the swarm coordinator): the tasks that are unclaimed
-- and not terminal, the only ones the frontier can return. Before, the read searched
-- `idx_items_kind_status` for every task ever filed, done ones included, and read each one's row
-- to test its claim, so its cost grew with history rather than with the open work. This partial
-- index holds only those rows, with every column the frontier's filter and its order read (`kind`,
-- `status` and `claimant_id` too, since `SQLite` does not count a column as covered because the
-- index's predicate fixes it), so the read plans as
-- `SCAN i USING COVERING INDEX idx_items_ready` and reads no task's row to find the candidates or
-- to order them; only each candidate's dependencies and subtasks are looked up, by key. Measured on
-- 4,000 tasks, 600 of them open and unclaimed, beside 20,000 chunks (release build), `task.ready`'s two
-- statements took 4.1 ms (52,754 VM steps) before and 0.96 ms (28,553) after; scoped to the tasks'
-- namespaces, 6.8 ms and 2.4 ms.
--
-- The frontier's statements repeat this predicate word for word (`query::TASK_FRONTIER_ROWS`) and
-- name the index (`INDEXED BY`), so dropping it fails loudly rather than reading every task again.
-- One entry per open, unclaimed task.
CREATE INDEX IF NOT EXISTS idx_items_ready
    ON items (id, priority, due, kind, status, claimant_id)
    WHERE kind = 'task' AND claimant_id IS NULL AND status IS NOT 'done' AND status IS NOT 'cancelled';
