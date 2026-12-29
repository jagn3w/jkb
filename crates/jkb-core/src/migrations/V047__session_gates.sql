-- A session's landing gate (the "session toggle: run the full landing gate locally or on CI" design;
-- `jkb_core::session_gate`), and what each landing ran.
--
-- `session_gates`: one row per SESSION the operator chose a gate for. No row reads as `local` (the
-- full gate, locally), so nothing changes until the operator flips a session. `ci` gives the
-- session's landings the merge queue's fast gate, with the full set left to CI on the staging branch.
-- Named for the session, not the harness: a session id is any harness's.
--
-- Changelogged, like `claude_session_strategies` beside it: it is the operator's decision, and it
-- weakens the local landing gate, so `jkb undo` takes it back like any other. AUTOINCREMENT so an
-- undone insert's id is never reissued to another session's row. Not pruned with the session's
-- registry rows.
CREATE TABLE session_gates (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    session TEXT NOT NULL UNIQUE CHECK (length(session) > 0),
    gate    TEXT NOT NULL CHECK (gate IN ('local', 'ci')),
    set_at  TEXT NOT NULL
);

-- A landing's tier, the commit it produced and how long its gate ran: on the `land` and
-- `observed_landed` rows that record a graft. NULL on every row written before this (a landing then
-- ran the full gate, and a reader takes an absent tier as `full`) and on every other event. Labels,
-- like the columns beside them: what the staging branch's CI ledger reads, never a key.
ALTER TABLE task_transitions ADD COLUMN gate TEXT CHECK (gate IS NULL OR gate IN ('fast', 'full'));
ALTER TABLE task_transitions ADD COLUMN post TEXT;
ALTER TABLE task_transitions ADD COLUMN gate_secs INTEGER CHECK (gate_secs IS NULL OR gate_secs >= 0);
