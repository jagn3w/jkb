-- Send to a running session (the Tasks tab's "Send to…"): the operator hands tasks to a session that
-- is already running, instead of starting a second one on them.
--
-- 1. Deliveries generalize from run-request results to two kinds, on ONE state machine
--    (`exec_delivery.rs`): `exec_result`, a run request's result as before, keyed by its request;
--    and `operator_request`, the operator's request that a session take some tasks, whose text jkb
--    built at the send and whose session is the one it was sent to. Same states, same leases, same
--    socket forwarder and the same hook path. The table is rebuilt because its key was the request's
--    id; every existing row is copied as an `exec_result`, with its id kept as the delivery's id.
--    Observation, as before: not changelogged, and `jkb undo` never reaches it.
--
-- 2. `task_assignments`: one row per task sent. `sent` until the session claims the task (`taken`,
--    written by the claim itself, in its own transaction), its agents decline it (`declined`), or it
--    is withdrawn (a claim by anyone else, an undelivered request, a session that ended). At most one
--    `sent` row per task. Changelogged: `jkb undo` of a send deletes its rows, which withdraws it,
--    and its delivery is then never handed over (a request is due only while a row of it is `sent`).

CREATE TABLE exec_delivery_v050 (
    id              INTEGER PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('exec_result', 'operator_request')),
    -- exec_result: the request whose result this is.
    request_id      INTEGER UNIQUE REFERENCES exec_requests(id) ON DELETE CASCADE,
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
    CHECK ((kind = 'operator_request')
           = (session IS NOT NULL AND body IS NOT NULL AND created_at IS NOT NULL)),
    CHECK ((state = 'sending') = (lease_until IS NOT NULL)),
    CHECK ((state = 'delivered') = (delivered_at IS NOT NULL AND via IS NOT NULL))
);

INSERT INTO exec_delivery_v050 (id, kind, request_id, agent_id, agent_gone_at, state, lease_until,
                                via, delivered_at, attempts, last_attempt_at, last_error)
SELECT request_id, 'exec_result', request_id, agent_id, agent_gone_at, state, lease_until,
       via, delivered_at, attempts, last_attempt_at, last_error
  FROM exec_delivery;

DROP TABLE exec_delivery;
ALTER TABLE exec_delivery_v050 RENAME TO exec_delivery;
CREATE INDEX exec_delivery_open ON exec_delivery (state) WHERE state <> 'delivered';
CREATE INDEX exec_delivery_requests ON exec_delivery (session)
    WHERE kind = 'operator_request' AND state <> 'delivered';

CREATE TABLE task_assignments (
    id          INTEGER PRIMARY KEY,
    task_id     INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    session     TEXT NOT NULL CHECK (length(session) > 0),
    assigned_at INTEGER NOT NULL,
    assigned_by TEXT NOT NULL CHECK (length(assigned_by) > 0),
    state       TEXT NOT NULL CHECK (state IN ('sent', 'taken', 'declined', 'withdrawn')),
    -- Why it was declined or withdrawn.
    reason      TEXT,
    -- The operator's note, as sent.
    note        TEXT,
    -- The request that carries it to the session.
    delivery_id INTEGER REFERENCES exec_delivery(id) ON DELETE SET NULL
);
CREATE UNIQUE INDEX task_assignments_one_sent ON task_assignments (task_id) WHERE state = 'sent';
CREATE INDEX task_assignments_delivery ON task_assignments (delivery_id) WHERE state = 'sent';
