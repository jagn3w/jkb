-- Why a run request expired, as a word rather than a note (the Executions design: a request jkb
-- already knows is out of date is retired by jkb, never declined by the operator). Four reasons,
-- each written by one function of `exec.rs`:
--
--   * `unanswered`    — `exec::settle`: nobody answered it in a day;
--   * `session_ended` — `exec::expire_session`: the requesting session ended;
--   * `withdrawn`     — `exec::withdraw`: the session that asked withdrew it;
--   * `superseded`    — `exec::request`: the same session asked for the same command again, with
--                       another pin or timeout, and the new request replaces this one.
--
-- The result message (`exec/text.rs`) picks its words by this column. It used to pick them by a
-- substring of the note, which every writer of an expiry had to remember to spell.
--
-- The CHECK runs one way only: a reason implies `expired`. "Expired implies a reason" cannot be a
-- column CHECK added here, because SQLite tests an added column's CHECK against the rows already in
-- the table (since 3.37.0), and an expired row has no reason until the backfill below runs.
-- Measured on the bundled SQLite 3.54.1: `ALTER TABLE … ADD COLUMN r TEXT CHECK (state <> 'expired'
-- OR r IS NOT NULL)` over a table holding an expired row fails with "CHECK constraint failed"
-- (`migrate::tests::v053_backfills_each_expiry_s_reason`). The writers hold that direction:
-- every `UPDATE … SET state = 'expired'` in `exec.rs` sets the reason in the same statement.
--
-- The column is part of the changelogged row (`exec::row_json`), and `jkb undo` still refuses every
-- entry of `exec_requests` by name.

ALTER TABLE exec_requests ADD COLUMN expire_reason TEXT
    CHECK (expire_reason IN ('unanswered', 'session_ended', 'withdrawn', 'superseded'))
    CHECK (expire_reason IS NULL OR state = 'expired');

UPDATE exec_requests
   SET expire_reason = CASE WHEN note LIKE '%session ended%' THEN 'session_ended'
                            ELSE 'unanswered' END
 WHERE state = 'expired';
