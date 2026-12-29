-- The "work autonomously" toggle (the Sessions design, "jkb nudges an idle session"): while the
-- operator has it on for a session, each sweep of the container's forwarder asks whether the session
-- sits idle with ready work, and jkb hands it one reminder through the run-request inbox
-- (`jkb_core::claude_session::autonomy`).
--
--   * `claude_session_autonomy`: one row per SESSION the operator switched on; no row is off. The
--     operator's decision, so changelogged (`Entity::ClaudeSessionAutonomy`) and undone like any
--     other, as `claude_session_strategies` is: AUTOINCREMENT so an undone insert's id is never
--     reissued, and not pruned with the session (deleting it unlogged would leave the changelog naming
--     a row nothing removed). `since` is when it was last turned on: the toggle's epoch, so a nudge
--     made before an off/on cycle is never handed over.
--   * `claude_session_turns`: when the session's main agent last took a prompt and last ended a turn
--     (`UserPromptSubmit`, `Stop`); a turn is open while `prompt_at > stop_at`. Observation, not
--     changelogged, pruned with the session.
--   * `autonomy_nudges`: each nudge made, with the frontier it was made on. Observation, not
--     changelogged, pruned with the session and to the newest 200 per session.
--   * `exec_delivery` gains the kind `autonomy_nudge`, which carries `session`/`body`/`created_at` as
--     an operator request does. Rebuilt for its kind CHECK (V050/V056's way), ids kept.

CREATE TABLE claude_session_autonomy (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    session       TEXT NOT NULL UNIQUE CHECK (length(session) > 0),
    repo          TEXT NOT NULL CHECK (length(repo) > 0),
    idle_after_ms INTEGER NOT NULL CHECK (idle_after_ms BETWEEN 300000 AND 14400000),
    since         INTEGER NOT NULL,
    set_by        TEXT NOT NULL
);

CREATE TABLE claude_session_turns (
    session   TEXT PRIMARY KEY CHECK (length(session) > 0),
    prompt_at INTEGER,
    stop_at   INTEGER
);

CREATE TABLE autonomy_nudges (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    session     TEXT NOT NULL CHECK (length(session) > 0),
    epoch       INTEGER NOT NULL,
    created_at  INTEGER NOT NULL,
    idle_since  INTEGER NOT NULL,
    fingerprint TEXT NOT NULL CHECK (length(fingerprint) = 64),
    ready_count INTEGER NOT NULL CHECK (ready_count > 0),
    delivery_id INTEGER
);
CREATE INDEX autonomy_nudges_session ON autonomy_nudges (session, created_at);

CREATE TABLE exec_delivery_v059 (
    id              INTEGER PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('exec_result', 'operator_request',
                                                  'exec_chain_result', 'autonomy_nudge')),
    -- exec_result: the request whose result this is.
    request_id      INTEGER UNIQUE REFERENCES exec_requests(id) ON DELETE CASCADE,
    -- exec_chain_result: the chain whose result this is.
    chain_id        INTEGER UNIQUE REFERENCES exec_chains(id) ON DELETE CASCADE,
    -- operator_request, autonomy_nudge: the session it is for, its text, and when it was made.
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
    CHECK ((kind IN ('operator_request', 'autonomy_nudge'))
           = (session IS NOT NULL AND body IS NOT NULL AND created_at IS NOT NULL)),
    -- A nudge is never handed over by the hook: it goes out only on the session's socket.
    CHECK (kind <> 'autonomy_nudge' OR via IS NULL OR via = 'socket'),
    CHECK ((state = 'sending') = (lease_until IS NOT NULL)),
    CHECK ((state = 'delivered') = (delivered_at IS NOT NULL AND via IS NOT NULL))
);

INSERT INTO exec_delivery_v059 (id, kind, request_id, chain_id, session, body, created_at, agent_id,
                                agent_gone_at, state, lease_until, via, delivered_at, attempts,
                                last_attempt_at, last_error)
SELECT id, kind, request_id, chain_id, session, body, created_at, agent_id, agent_gone_at, state,
       lease_until, via, delivered_at, attempts, last_attempt_at, last_error
  FROM exec_delivery;

DROP TABLE exec_delivery;
ALTER TABLE exec_delivery_v059 RENAME TO exec_delivery;
CREATE INDEX exec_delivery_open ON exec_delivery (state) WHERE state <> 'delivered';
CREATE INDEX exec_delivery_requests ON exec_delivery (session)
    WHERE kind = 'operator_request' AND state <> 'delivered';
CREATE INDEX exec_delivery_nudges ON exec_delivery (session)
    WHERE kind = 'autonomy_nudge' AND state <> 'delivered';
