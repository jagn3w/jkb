-- A landing's third tier, `recorded` (the "land on a recorded fast-tier pass" design): a landing jkb
-- admitted on a recorded, passing fast-tier check run of exactly its head, whose gate ran no build or
-- test. And the check run that vouched for it.
--
-- `gate` (V047) cannot take the new word: its CHECK admits `fast` and `full` only, and SQLite cannot
-- alter a CHECK. A rebuild of `task_transitions` is not this sequence's to make: layering's T6
-- refuses DDL on a table no extension owns, which the rebuild's scratch copy is. So the tier gets a
-- column of its own, added (the design's named fallback):
--
-- `gate_tier`: the tier the landing ran, on every landing row written from here on; NULL on every
-- row before it, whose tier is `gate`'s (and NULL there too reads as `full`). A reader takes
-- `coalesce(gate_tier, gate)`. A recorded landing writes `gate = 'fast'`, the nearest word the old
-- column takes: a build that reads only `gate` then still sees a landing that ran less than the full
-- gate, so its CI ledger keeps the landing among the suspects and pauses while staging is red.
-- `check_run`: the `check_runs` id that vouched for a recorded landing; on no other row. Labels, like
-- the columns beside them: nothing is keyed by either. Each CHECK compares with `IS`, since a CHECK
-- that reads NULL passes.
ALTER TABLE task_transitions ADD COLUMN gate_tier TEXT
    CHECK (gate_tier IS NULL OR gate_tier IS gate OR (gate_tier = 'recorded' AND gate IS 'fast'));
ALTER TABLE task_transitions ADD COLUMN check_run INTEGER
    CHECK (check_run IS NULL OR (check_run > 0 AND gate_tier IS 'recorded'));
