-- What a Claude Code session is called, beside the registry that says whether it runs (the Sessions
-- design, "A session is named by what you called it, its work, or what Claude calls it";
-- `jkb_core::claude_session::names`).
--
-- One row per SESSION, not per process: a name belongs to the session, whichever process holds it.
-- Three of the name ladder's rungs live here:
--   * `operator_name`: what the operator called it (`session.rename`), the ladder's first rung;
--   * `claude_title`: Claude Code's own title for it, as the hook last read it — the operator's
--     `/rename` inside Claude, else the title Claude generated (the one `claude --resume` lists);
--   * `first_message`: the first line of the operator's first message, recorded once and never
--     overwritten by a later one.
-- A rung that is not known is NULL, never ''.
--
-- Not changelogged, like `claude_sessions` beside it: two of the three are observation, and the third
-- is undone by renaming again (an empty name clears it). A row is pruned with its session: a start
-- that deletes sessions unseen for 90 days deletes their names too.

CREATE TABLE claude_session_names (
    session       TEXT PRIMARY KEY CHECK (length(session) > 0),
    operator_name TEXT CHECK (operator_name IS NULL OR length(operator_name) > 0),
    claude_title  TEXT CHECK (claude_title IS NULL OR length(claude_title) > 0),
    first_message TEXT CHECK (first_message IS NULL OR length(first_message) > 0),
    updated_at    INTEGER NOT NULL
);
