-- Indexes for the reads every delivery sweep runs (`exec_delivery::due`, and `exec::settle`, which
-- it and every exec op taking a write run first), each found planned as a scan by the suite-wide
-- plan audit (`plan_audit::suite`). The forwarder sweeps once a second or so, and each of these read
-- every run request or delivery row ever filed.
--
-- The running requests `exec::settle` ends as interrupted once past their timeout and grace
-- (`exec::OVERDUE_SQL`). No index served `state = 'running'` without a task, so the read scanned the
-- request ledger. This partial index holds the running rows only, in id order (the read's order,
-- so it needs no sort, which is what made the table's own rowid order the cheaper plan) with both
-- columns the deadline sum reads, so the read plans as a covering scan of just those rows.
CREATE INDEX IF NOT EXISTS idx_exec_requests_running_deadline
    ON exec_requests (id, started_at, timeout_ms)
    WHERE state = 'running';

-- The results due to a session's socket (`exec_delivery::due_results_sql`): a terminal request
-- ended within the delivery window. `r.ended_at IS NOT NULL AND r.ended_at > ?1 - ?2` is a range
-- on this index, whose predicate the statement repeats, so the read searches the window's rows,
-- never the ledger. The statement orders by `+r.id`, the same order but one no index gives, so every
-- plan sorts and the window's search is the cheapest: by plain `r.id` the planner walked every
-- undelivered row of `exec_delivery_open` instead.
CREATE INDEX IF NOT EXISTS idx_exec_requests_ended
    ON exec_requests (ended_at)
    WHERE ended_at IS NOT NULL;

-- The undelivered rows of one kind by age: the operator requests due to a socket and the nudges
-- (`exec_delivery::due_requests_sql`, `due_nudges_sql`, `d.kind = … AND d.created_at > ?1 - ?2`),
-- and the operator requests lapsed undelivered whose tasks are withdrawn
-- (`assignments::EXPIRED_SENDS_SQL`, `d.created_at <= ?1 - ?2`). Each statement repeats
-- `d.state <> 'delivered'`, this index's predicate, word for word. The lapsed read's range is every
-- operator request that lapsed undelivered (withdrawing its tasks leaves the row undelivered), a
-- rare row, where the scan read every delivery row of every kind.
CREATE INDEX IF NOT EXISTS idx_exec_delivery_open_kind
    ON exec_delivery (kind, created_at)
    WHERE state <> 'delivered';
