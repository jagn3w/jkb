-- Indexes for the landing reads and the trace report's run-request window, each found planned as a
-- scan by the suite-wide plan audit (`plan_audit::suite`).
--
-- The landings by state, in id order: the land runner's poll for the pending ones
-- (`land::PENDING_SQL`), which read every run request ever filed whenever none was pending (the
-- common case, once every few seconds); the running one `land::runner_alive` looks for
-- (`land::RUNNING_SQL`) and the ones a starting runner recovers (`land::RECOVER_SQL`), which walked
-- every running run request; and the Work floor's queued and running landings
-- (`work_floor::LANDINGS_SQL`), which walked the one-per-repository index row by row. Each statement
-- repeats `kind = 'land'`, this index's predicate, and searches it by `state = …`; the id order is
-- the poll's and the runner's, so neither sorts. Landings are a sliver of the ledger.
CREATE INDEX IF NOT EXISTS idx_exec_requests_land_state
    ON exec_requests (state, id)
    WHERE kind = 'land';

-- The run requests asked since a time (`trace::fold::run_requests`, `RunFilter::Since`: the trace
-- report's window). No index served `created_at`, so the report read the whole ledger to keep its
-- window. The rowid this index carries is the read's tiebreak, so the window is a range search in
-- the read's order. The read's other filters order by `+e.created_at`, which no index gives, so each
-- keeps searching its own index: by plain `e.created_at` the pending read walked this one whole.
CREATE INDEX IF NOT EXISTS idx_exec_requests_created
    ON exec_requests (created_at);
