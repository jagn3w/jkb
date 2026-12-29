-- `session.list` pages the session registry, keyset-ordered on (seen_at, session, pid, instance):
-- the live rows least recently seen first (the SessionStart sweep's order), or every row most
-- recently seen first (`--all`). `claude_sessions` (V019) had only its primary key, so every page was
-- a scan of the whole registry and a sort of its top 1001 rows, on the writer, and the old statement's
-- `?1 = 0 OR (row value) > (...)` escape would have kept an index from being range-sought anyway.
-- Measured on the operator's `jkb serve` op log (2026-12-24): 50-115 ms with nothing contending, and
-- 0.4-8.3 s under a land run's load, with the watchdog reporting the writer stalled behind it. On a
-- scratch copy of the schema (60,000 rows, half live, SQLite 3.45.1) a deep live page cost 83 ms as
-- written, 12.8 ms with an index but the disjunction kept, and 0.69 ms with an index and a range seek.
-- The listing now runs one of four texts (`claude_session::list_sql`), each a range seek on one of
-- these, which a test pins with EXPLAIN QUERY PLAN. The partial index serves the live order (its
-- filter is repeated verbatim in the statement); the full one serves `--all`, walked backwards.
-- Additive indexes on an ordinary table.
CREATE INDEX IF NOT EXISTS idx_claude_sessions_live_seen
    ON claude_sessions (seen_at, session, pid, instance) WHERE ended_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_claude_sessions_seen
    ON claude_sessions (seen_at, session, pid, instance);
