-- A branch's landings (`staging::ci_state`: every `land` and `observed_landed` transition onto it,
-- oldest first), read by every CI-state poll of a staging branch and by the work floor. No index
-- served `onto`, so the read scanned every transition ever logged, starts, claims and notes of
-- every task included, for the few rows that land. This partial index holds only the landing rows,
-- keyed by the branch they land onto; with `id` the rowid, each branch's rows are already in id
-- order. The statement repeats this predicate word for word and names the index (`INDEXED BY`), so
-- dropping it fails loudly rather than scanning again. One entry per landing.
--
-- The first of work's own sequence: `task_transitions` is work's table, and the kernel's sequence
-- may touch only the kernel's (layering's T6).
CREATE INDEX IF NOT EXISTS idx_task_transitions_landings
    ON task_transitions (onto)
    WHERE event IN ('land', 'observed_landed');
