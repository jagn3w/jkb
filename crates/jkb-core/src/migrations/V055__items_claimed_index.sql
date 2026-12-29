-- Every read of the work queue and the task board derives each unfinished task's work state, and
-- that reads the claims held: `items WHERE claimant_id IS NOT NULL`. With no index on the column it
-- was a scan of every item, chunks and documents included, for the handful of rows that hold a
-- claim. Measured on a 200-entry queue in a store of 55,000 chunks and 2,700 tasks (release build):
-- that one statement was 32-38 ms of the 40-48 ms `queue.show` spent in SQL. This partial index
-- holds only the claimed rows, so the read touches only them; `work_state`'s claims statement
-- repeats its WHERE, and a test pins with EXPLAIN QUERY PLAN that the index is used.
CREATE INDEX IF NOT EXISTS idx_items_claimed ON items (claimant_id) WHERE claimant_id IS NOT NULL;
