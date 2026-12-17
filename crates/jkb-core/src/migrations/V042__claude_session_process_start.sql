-- When each registry row's PROCESS started (the Sessions design: a hold is earlier work only when
-- nothing happened on it since the session's current process started; `timeline::summary`).
--
-- `started_at` is the row's LAST `SessionStart`: the hook sends one for every source, and a
-- compaction or a `/clear` is a new start from the same process, so `started_at` moves to it. Judged
-- by that, a long session that compacts would drop everything its process did before the compaction
-- into "earlier". `process_started_at` is set when the row is made by a start, and kept by every later
-- start of the same pid, so it is the process's first start. It is taken anew only when the row cannot
-- name its process: an untrusted (empty) pid starting other than by `compact` or `clear`, or a row a
-- sweep proved gone (its pid can be reused). NULL when the process was first seen by another event
-- than its start, until it sends one.
--
-- Observation, not changelogged, like the rest of `claude_sessions` (V019).

ALTER TABLE claude_sessions ADD COLUMN process_started_at INTEGER;

-- An existing row's first start is not recorded; its last one is the best there is.
UPDATE claude_sessions SET process_started_at = started_at;
