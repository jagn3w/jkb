-- The operator's changes reach the sessions they affect (the "tell the coordinator when the operator
-- approves or rejects a design" design, with its storage amendment): an operator write that alters
-- how a running session works — a workflow fire on a task, a task's or a session's strategy, its
-- autonomy, its landing gate, the agent-type map, an agent template — makes one `operator_notices`
-- row per session it affects, in the write's own transaction (`jkb_core::operator_notice`, which
-- fills the `OPERATOR_CHANGES` slot work declares). It is then handed over like a run request's
-- result: by the forwarder's socket or the attest hook, to the main agent, by the same functions of
-- `exec_delivery.rs`, as `notice-<n>`.
--
-- Its own table, not a fifth kind of `exec_delivery`: that table is named by pinned cross-layer
-- reads (layering's T6), so no migration may rebuild it to widen its kind CHECK. Those reads join
-- `exec_delivery` on its request, and a notice has none, so they must never see a notice anyway.
--
-- The lifecycle is `exec_delivery`'s, column for column, and so are its two state CHECKs (a test
-- compares them): `waiting` -> `sending` under a lease -> `delivered` by `socket` or `hook`, or
-- `failed` after a socket attempt. There is no `backfill`: no notice predates delivery.
--
-- `id` is AUTOINCREMENT: rows are pruned (`exec_delivery::due` deletes a delivered or lapsed notice
-- once it is past its time to live), and an id is never reissued, so a stale `notice-<n>` ack can
-- never settle a newer row.
--
-- Observation, like `exec_delivery`: not changelogged, and `jkb undo` never reaches it.
CREATE TABLE operator_notices (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    session         TEXT NOT NULL CHECK (length(session) > 0),
    change          TEXT NOT NULL CHECK (change IN ('workflow', 'task_strategy', 'session_autonomy',
                                                    'session_strategy', 'session_gate',
                                                    'agent_template', 'role_map')),
    body            TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    state           TEXT NOT NULL CHECK (state IN ('waiting', 'sending', 'delivered', 'failed')),
    lease_until     INTEGER,
    via             TEXT CHECK (via IN ('socket', 'hook')),
    delivered_at    INTEGER,
    attempts        INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_attempt_at INTEGER,
    last_error      TEXT,
    CHECK ((state = 'sending') = (lease_until IS NOT NULL)),
    CHECK ((state = 'delivered') = (delivered_at IS NOT NULL AND via IS NOT NULL))
);

CREATE INDEX operator_notices_open ON operator_notices (session, created_at)
    WHERE state <> 'delivered';
