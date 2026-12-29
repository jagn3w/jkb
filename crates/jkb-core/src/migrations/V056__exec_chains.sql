-- Chains of run requests (the Executions design, "chain related run requests"): a session files
-- several run requests in one call, the operator sees them as one card listing every step, and one
-- Run approves them all. Each step stays an ordinary `exec_requests` row — its own pin, state, log,
-- tail and topic — and `exec/chain.rs`, the only writer of `exec_chains`, holds the chain's order,
-- its stop-on-failure rule and its expiry.
--
--   * `exec_chains`: one row per chain, changelogged (`Entity::ExecChains`) and refused by name by
--     `jkb undo`, as `exec_requests` is. The CHECKs tie each state to the columns it implies, as
--     V031's do; the partial unique index folds an identical re-filed chain (same session, same
--     steps' digest) into the pending one.
--   * `exec_requests` gains `chain_id`/`chain_pos` (both or neither, unique per chain), `pin_mode`
--     (`filed` or `base`, a chain step's only), and the state `not_run`: a step a stopped chain
--     never reached, with no start, end or outcome. A landing is never in a chain. The table is
--     rebuilt (V010/V050's way: create, copy with the ids kept, drop, rename, recreate the indexes)
--     because the state CHECK gains a value, and SQLite cannot alter a CHECK. `sqlite_sequence` is
--     carried over explicitly, so no request id is ever issued twice.
--   * The run-request fold index gains `chain_id IS NULL`: a chain step never folds into a
--     standalone request, nor one into it.
--   * `exec_delivery` gains the kind `exec_chain_result`, keyed by a UNIQUE `chain_id`. A chain's
--     steps get NO `exec_result` rows — the one exception to "one delivery row per request": the
--     chain's row is due only once the chain has ended, so its session hears once, at the end or on
--     a stop. Rebuilt for its kind CHECK, ids kept.
--
-- IMMUTABILITY IS A SCHEMA FACT. Nothing can be added to a chain after the transaction that filed
-- it, let alone after it is approved:
--
--   * a chain is inserted `sealed = 0`, its steps are inserted, and the same transaction seals it.
--     `exec_chain_steps_sealed` refuses a step whose chain is sealed, not pending, or whose position
--     is past `step_count`; `exec_chain_sealed_whole` refuses sealing a chain whose step count is not
--     `step_count`; `exec_chain_shape_fixed` refuses any change to `step_count` or `digest` and any
--     unsealing. With UNIQUE(chain_id, chain_pos) and positions 1..step_count, a sealed chain's
--     positions are full.
--   * `exec_chain_step_fixed` refuses moving a row into or out of a chain, re-positioning it, and any
--     change to a step's argv, directory, side, target, timeout or pin mode;
--     `exec_chain_pin_once` lets a step's pin change only from none, on a `base` step, while it and
--     its chain are still pending: the pin the operator's approval records.

-- The sequence of `exec_requests`, kept across the rebuild.
CREATE TABLE exec_requests_seq_v056 AS
    SELECT seq FROM sqlite_sequence WHERE name = 'exec_requests';

CREATE TABLE exec_chains (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at     INTEGER NOT NULL,
    expires_at     INTEGER NOT NULL,
    session        TEXT NOT NULL CHECK (length(session) > 0),
    agent_type     TEXT,
    role           TEXT NOT NULL CHECK (length(role) > 0),
    task_id        INTEGER,
    reason         TEXT NOT NULL,
    step_count     INTEGER NOT NULL CHECK (step_count BETWEEN 2 AND 8),
    digest         TEXT NOT NULL CHECK (length(digest) = 64),
    sealed         INTEGER NOT NULL DEFAULT 0 CHECK (sealed IN (0, 1)),
    state          TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'finished', 'stopped',
                                                  'declined', 'expired')),
    approved_at    INTEGER,
    approver       TEXT,
    base_sha       TEXT CHECK (base_sha IS NULL OR length(base_sha) IN (40, 64)),
    ended_at       INTEGER,
    stopped_at_pos INTEGER,
    stop_reason    TEXT CHECK (stop_reason IN ('step_failed', 'step_refused', 'step_interrupted',
                                               'operator_stopped', 'gap_exceeded')),
    note           TEXT,
    expire_reason  TEXT CHECK (expire_reason IN ('unanswered', 'session_ended', 'withdrawn',
                                                 'superseded')),
    CHECK (state = 'pending' OR sealed = 1),
    CHECK ((state IN ('approved', 'finished', 'stopped'))
           = (approved_at IS NOT NULL AND approver IS NOT NULL)),
    CHECK (base_sha IS NULL OR state IN ('approved', 'finished', 'stopped')),
    CHECK ((state IN ('pending', 'approved')) = (ended_at IS NULL)),
    CHECK ((state = 'stopped') = (stop_reason IS NOT NULL AND stopped_at_pos IS NOT NULL)),
    CHECK (stopped_at_pos IS NULL OR stopped_at_pos BETWEEN 1 AND step_count),
    CHECK ((state = 'expired') = (expire_reason IS NOT NULL))
);
CREATE UNIQUE INDEX exec_chains_pending_fold ON exec_chains (session, digest)
    WHERE state = 'pending';
CREATE INDEX exec_chains_open ON exec_chains (state) WHERE state IN ('pending', 'approved');
CREATE INDEX exec_chains_session ON exec_chains (session, state);

CREATE TABLE exec_requests_v056 (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at    INTEGER NOT NULL,
    expires_at    INTEGER NOT NULL,
    session       TEXT NOT NULL CHECK (length(session) > 0),
    agent_type    TEXT,
    role          TEXT NOT NULL CHECK (length(role) > 0),
    task_id       INTEGER,
    target        TEXT NOT NULL CHECK (target IN ('host', 'container')),
    dir           TEXT NOT NULL CHECK (substr(dir, 1, 1) = '/'),
    dir_side      TEXT NOT NULL CHECK (dir_side IN ('host', 'container')),
    argv          TEXT NOT NULL CHECK (json_valid(argv) AND json_type(argv) = 'array'
                                       AND json_array_length(argv) >= 1),
    reason        TEXT NOT NULL,
    pin_head      TEXT,
    pin_changes   TEXT,
    timeout_ms    INTEGER NOT NULL CHECK (timeout_ms > 0),
    state         TEXT NOT NULL CHECK (state IN ('pending', 'running', 'finished', 'declined',
                                                 'refused', 'expired', 'not_run')),
    refuse_reason TEXT CHECK (refuse_reason IN ('tree_changed', 'audit_refused', 'dir_gone')),
    note          TEXT,
    runner        TEXT,
    started_at    INTEGER,
    ended_at      INTEGER,
    exit_status   INTEGER,
    outcome       TEXT CHECK (outcome IN ('exited', 'signalled', 'timed_out', 'interrupted')),
    kind          TEXT NOT NULL DEFAULT 'run' CHECK (kind IN ('run', 'land')),
    land          TEXT
        CHECK ((kind = 'land') = (land IS NOT NULL))
        CHECK (land IS NULL OR (json_valid(land)
                                AND coalesce(json_type(land), '') = 'object'
                                AND coalesce(json_type(land, '$.repo'), '') = 'text')),
    expire_reason TEXT
        CHECK (expire_reason IN ('unanswered', 'session_ended', 'withdrawn', 'superseded'))
        CHECK (expire_reason IS NULL OR state = 'expired'),
    chain_id      INTEGER REFERENCES exec_chains(id),
    chain_pos     INTEGER CHECK (chain_pos IS NULL OR chain_pos BETWEEN 1 AND 8),
    pin_mode      TEXT CHECK (pin_mode IN ('filed', 'base')),
    CHECK ((pin_head IS NULL) = (pin_changes IS NULL)),
    CHECK (state NOT IN ('running', 'finished') OR (started_at IS NOT NULL AND runner IS NOT NULL)),
    CHECK (state <> 'finished' OR (outcome IS NOT NULL AND ended_at IS NOT NULL)),
    CHECK (outcome IS NULL OR state = 'finished'),
    CHECK (outcome NOT IN ('exited', 'signalled') OR exit_status IS NOT NULL),
    CHECK ((state = 'refused') = (refuse_reason IS NOT NULL)),
    CHECK (state <> 'pending' OR (started_at IS NULL AND ended_at IS NULL)),
    -- A chain step is a position in a chain, with a pin mode; nothing else has either.
    CHECK ((chain_id IS NULL) = (chain_pos IS NULL)),
    CHECK ((chain_id IS NULL) = (pin_mode IS NULL)),
    CHECK (kind = 'run' OR chain_id IS NULL),
    -- The first step is pinned when it is filed: a `base` step follows a step that changes the tree.
    CHECK (chain_pos IS NOT 1 OR pin_mode = 'filed'),
    -- A `base` step runs only on the pin its approval recorded.
    CHECK (pin_mode IS NOT 'base' OR state NOT IN ('running', 'finished') OR pin_head IS NOT NULL),
    -- A step a stopped chain never reached: no start, no end, no outcome.
    CHECK (state <> 'not_run' OR (chain_id IS NOT NULL AND started_at IS NULL
                                  AND ended_at IS NULL AND outcome IS NULL)),
    UNIQUE (chain_id, chain_pos)
);

INSERT INTO exec_requests_v056 (id, created_at, expires_at, session, agent_type, role, task_id,
                                target, dir, dir_side, argv, reason, pin_head, pin_changes,
                                timeout_ms, state, refuse_reason, note, runner, started_at, ended_at,
                                exit_status, outcome, kind, land, expire_reason)
SELECT id, created_at, expires_at, session, agent_type, role, task_id, target, dir, dir_side, argv,
       reason, pin_head, pin_changes, timeout_ms, state, refuse_reason, note, runner, started_at,
       ended_at, exit_status, outcome, kind, land, expire_reason
  FROM exec_requests;

DROP TABLE exec_requests;
ALTER TABLE exec_requests_v056 RENAME TO exec_requests;

UPDATE sqlite_sequence
   SET seq = max(seq, coalesce((SELECT max(seq) FROM exec_requests_seq_v056), 0))
 WHERE name = 'exec_requests';
INSERT INTO sqlite_sequence (name, seq)
SELECT 'exec_requests', seq FROM exec_requests_seq_v056
 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'exec_requests');
DROP TABLE exec_requests_seq_v056;

CREATE UNIQUE INDEX exec_requests_pending_fold ON exec_requests (
    session, argv, dir, dir_side, target, ifnull(pin_head, ''), ifnull(pin_changes, ''), timeout_ms
) WHERE state = 'pending' AND kind = 'run' AND chain_id IS NULL;
CREATE INDEX exec_requests_pending ON exec_requests (expires_at) WHERE state = 'pending';
CREATE INDEX exec_requests_session ON exec_requests (session, state);
CREATE UNIQUE INDEX exec_land_one_per_repo ON exec_requests (json_extract(land, '$.repo'))
    WHERE kind = 'land' AND state IN ('pending', 'running');

CREATE TRIGGER exec_chain_steps_sealed BEFORE INSERT ON exec_requests
WHEN NEW.chain_id IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'exec chain: a step is added only in the transaction that files its chain')
     WHERE NOT EXISTS (SELECT 1 FROM exec_chains c
                        WHERE c.id = NEW.chain_id AND c.state = 'pending' AND c.sealed = 0
                          AND NEW.chain_pos <= c.step_count);
END;

CREATE TRIGGER exec_chain_sealed_whole BEFORE UPDATE OF sealed ON exec_chains
WHEN OLD.sealed = 0 AND NEW.sealed = 1
 AND (SELECT count(*) FROM exec_requests WHERE chain_id = NEW.id) <> NEW.step_count
BEGIN
    SELECT RAISE(ABORT, 'exec chain: a chain is sealed only with every one of its steps');
END;

CREATE TRIGGER exec_chain_shape_fixed BEFORE UPDATE OF step_count, digest, sealed ON exec_chains
WHEN NEW.step_count IS NOT OLD.step_count OR NEW.digest IS NOT OLD.digest
  OR (OLD.sealed = 1 AND NEW.sealed IS NOT 1)
BEGIN
    SELECT RAISE(ABORT, 'exec chain: a filed chain''s steps never change');
END;

CREATE TRIGGER exec_chain_step_fixed
BEFORE UPDATE OF chain_id, chain_pos, pin_mode, argv, dir, dir_side, target, timeout_ms
ON exec_requests
WHEN NEW.chain_id IS NOT OLD.chain_id OR NEW.chain_pos IS NOT OLD.chain_pos
  OR NEW.pin_mode IS NOT OLD.pin_mode
  OR (OLD.chain_id IS NOT NULL
      AND (NEW.argv IS NOT OLD.argv OR NEW.dir IS NOT OLD.dir OR NEW.dir_side IS NOT OLD.dir_side
           OR NEW.target IS NOT OLD.target OR NEW.timeout_ms IS NOT OLD.timeout_ms))
BEGIN
    SELECT RAISE(ABORT, 'exec chain: a chain step never changes what it runs, or its place');
END;

CREATE TRIGGER exec_chain_pin_once BEFORE UPDATE OF pin_head, pin_changes ON exec_requests
WHEN OLD.chain_id IS NOT NULL
 AND (NEW.pin_head IS NOT OLD.pin_head OR NEW.pin_changes IS NOT OLD.pin_changes)
 AND NOT (OLD.pin_mode = 'base' AND OLD.pin_head IS NULL AND OLD.state = 'pending'
          AND (SELECT state FROM exec_chains WHERE id = OLD.chain_id) = 'pending')
BEGIN
    SELECT RAISE(ABORT, 'exec chain: a step''s pin is recorded once, by its chain''s approval');
END;

CREATE TABLE exec_delivery_v056 (
    id              INTEGER PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('exec_result', 'operator_request',
                                                  'exec_chain_result')),
    -- exec_result: the request whose result this is.
    request_id      INTEGER UNIQUE REFERENCES exec_requests(id) ON DELETE CASCADE,
    -- exec_chain_result: the chain whose result this is.
    chain_id        INTEGER UNIQUE REFERENCES exec_chains(id) ON DELETE CASCADE,
    -- operator_request: the session it is for, its text, and when it was sent (Unix ms).
    session         TEXT,
    body            TEXT,
    created_at      INTEGER,
    agent_id        TEXT,
    agent_gone_at   INTEGER,
    state           TEXT NOT NULL CHECK (state IN ('waiting', 'sending', 'delivered', 'failed')),
    lease_until     INTEGER,
    via             TEXT CHECK (via IN ('socket', 'hook', 'backfill')),
    delivered_at    INTEGER,
    attempts        INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_attempt_at INTEGER,
    last_error      TEXT,
    CHECK ((kind = 'exec_result') = (request_id IS NOT NULL)),
    CHECK ((kind = 'exec_chain_result') = (chain_id IS NOT NULL)),
    CHECK ((kind = 'operator_request')
           = (session IS NOT NULL AND body IS NOT NULL AND created_at IS NOT NULL)),
    CHECK ((state = 'sending') = (lease_until IS NOT NULL)),
    CHECK ((state = 'delivered') = (delivered_at IS NOT NULL AND via IS NOT NULL))
);

INSERT INTO exec_delivery_v056 (id, kind, request_id, session, body, created_at, agent_id,
                                agent_gone_at, state, lease_until, via, delivered_at, attempts,
                                last_attempt_at, last_error)
SELECT id, kind, request_id, session, body, created_at, agent_id, agent_gone_at, state,
       lease_until, via, delivered_at, attempts, last_attempt_at, last_error
  FROM exec_delivery;

DROP TABLE exec_delivery;
ALTER TABLE exec_delivery_v056 RENAME TO exec_delivery;
CREATE INDEX exec_delivery_open ON exec_delivery (state) WHERE state <> 'delivered';
CREATE INDEX exec_delivery_requests ON exec_delivery (session)
    WHERE kind = 'operator_request' AND state <> 'delivered';
