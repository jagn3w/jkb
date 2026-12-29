-- A session's strategy for its new work (the Sessions design, "A session has a strategy for its new
-- work, and the operator sets it here"; `jkb_core::claude_session::strategy`).
--
-- One row per SESSION the operator chose a strategy for; no row is "app default". `strategy` is the
-- name as chosen (a preset, or a definition's bare name), resolved again whenever it is pinned to a
-- task, so a task filed later runs the definition's version current then, like any first pin.
--
-- Unlike `claude_session_names` beside it, this IS changelogged: it is the operator's decision, not
-- observation, so `jkb undo` takes it back like any other. What it pinned to tasks at the time is a
-- `workflow_transitions` row (event `session_strategy`), which is an append-only log and is not
-- undone with it (V022): choosing again re-pins them.
--
-- AUTOINCREMENT so an undone insert's id is never reissued to another session's row. Not pruned with
-- the session's registry rows: a choice is a few bytes, and deleting it unlogged would leave the
-- changelog naming a row nothing removed.

CREATE TABLE claude_session_strategies (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    session  TEXT NOT NULL UNIQUE CHECK (length(session) > 0),
    strategy TEXT NOT NULL CHECK (length(strategy) > 0),
    set_at   TEXT NOT NULL
);
