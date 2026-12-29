-- The exec extension's first migration: its tables were created by the frozen legacy kernel
-- sequence, and what it adds to them since is the extension's own DDL.
--
-- A request re-pinned at Run (the Executions design, "the tree pin"): a standalone run request whose
-- directory changed since it was filed, but is now exactly a clean checkout of the verified base the
-- operator's review showed (`jkb exec pin --commit`, the rule a chain's `base` step already runs on),
-- is begun on that pin instead of refused `tree_changed`. A clean checkout of a verified commit holds
-- no container-written byte the pin covers, so the run executes strictly less unreviewed code than
-- the filed one. `exec::begin` is the only writer, in the transaction that moves the request to
-- `running`: it records the re-pin on the run's `exec_output` row, then moves the request's own
-- `pin_head` / `pin_changes` onto the pin it runs on.
--
--   * `exec_output.filed_pin_head` / `filed_pin_changes`: the pin the request was filed with.
--   * `exec_output.repin_base`: the verified base commit it was re-pinned onto.
--
-- On `exec_output`, not `exec_requests`: that table is named by pinned cross-layer reads
-- (layering's T6), which no migration may alter until each is replaced with a slot. The run's
-- output row is the one exec table written in the same `begin`. It is not changelogged, but the
-- re-pin is: the request's update entry carries the filed pin as its before-state and the base's
-- pin as its after.
--
-- THE SHAPE IS A SCHEMA FACT, as far as triggers can hold it:
--
--   * `exec_repin_pin`: a pinned standalone request's pin changes only as it moves from `pending`
--     to `running`, onto a pin labelled with the base of the re-pin recorded on its output row for
--     exactly the pin it was filed with. A chain step's pin keeps V056's rule
--     (`exec_chain_pin_once`); an unpinned request's keeps the table's CHECKs.
--   * `exec_repin_recorded` / `exec_repin_set`: a re-pin is recorded whole, only for a pending
--     standalone request, and never for a chain step (whose tree an earlier step of its chain may
--     have changed).
--   * `exec_repin_fixed`: once recorded, a re-pin never changes. (The output row itself is
--     removed only with its request, by V031's cascade.)
ALTER TABLE exec_output ADD COLUMN filed_pin_head TEXT
    CHECK (filed_pin_head IS NULL OR length(filed_pin_head) IN (40, 64));
ALTER TABLE exec_output ADD COLUMN filed_pin_changes TEXT
    CHECK (filed_pin_changes IS NULL OR length(filed_pin_changes) = 64);
ALTER TABLE exec_output ADD COLUMN repin_base TEXT
    CHECK (repin_base IS NULL OR length(repin_base) IN (40, 64));

CREATE TRIGGER exec_repin_pin BEFORE UPDATE OF pin_head, pin_changes ON exec_requests
WHEN OLD.chain_id IS NULL AND OLD.pin_head IS NOT NULL
 AND (NEW.pin_head IS NOT OLD.pin_head OR NEW.pin_changes IS NOT OLD.pin_changes)
BEGIN
    SELECT RAISE(ABORT, 'exec repin: a standalone request''s pin changes only as it is re-pinned onto its base, moving from pending to running')
     WHERE NOT (OLD.state = 'pending' AND NEW.state = 'running' AND NEW.chain_id IS NULL
                AND EXISTS (SELECT 1 FROM exec_output o
                             WHERE o.request_id = OLD.id
                               AND o.filed_pin_head IS OLD.pin_head
                               AND o.filed_pin_changes IS OLD.pin_changes
                               AND o.repin_base IS NEW.pin_head));
END;

CREATE TRIGGER exec_repin_recorded BEFORE INSERT ON exec_output
WHEN NEW.filed_pin_head IS NOT NULL OR NEW.filed_pin_changes IS NOT NULL OR NEW.repin_base IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'exec repin: a re-pin is recorded whole')
     WHERE NEW.filed_pin_head IS NULL OR NEW.filed_pin_changes IS NULL OR NEW.repin_base IS NULL;
    SELECT RAISE(ABORT, 'exec repin: only a pending standalone request is re-pinned, never a chain step')
     WHERE NOT EXISTS (SELECT 1 FROM exec_requests q
                        WHERE q.id = NEW.request_id AND q.chain_id IS NULL AND q.state = 'pending'
                          AND q.pin_head IS NEW.filed_pin_head
                          AND q.pin_changes IS NEW.filed_pin_changes);
END;

CREATE TRIGGER exec_repin_set BEFORE UPDATE OF filed_pin_head, filed_pin_changes, repin_base
    ON exec_output
WHEN OLD.repin_base IS NULL
 AND (NEW.filed_pin_head IS NOT NULL OR NEW.filed_pin_changes IS NOT NULL OR NEW.repin_base IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'exec repin: a re-pin is recorded only as its request begins, never on a run already under way');
END;

CREATE TRIGGER exec_repin_fixed BEFORE UPDATE OF filed_pin_head, filed_pin_changes, repin_base
    ON exec_output
WHEN OLD.repin_base IS NOT NULL
 AND (NEW.filed_pin_head IS NOT OLD.filed_pin_head OR NEW.filed_pin_changes IS NOT OLD.filed_pin_changes
      OR NEW.repin_base IS NOT OLD.repin_base)
BEGIN
    SELECT RAISE(ABORT, 'exec repin: a recorded re-pin never changes');
END;
