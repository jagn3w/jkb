-- CI verdicts by run (the "coordinator reads forge CI results" design, revision 6, section 4).
--
-- A commit's CI verdict is no longer derived from job rows alone. The host poller records every run
-- GitHub reports for a watched commit in `ci_runs`, one row per run id (its newest attempt
-- supersedes the earlier ones), and the commit's settle in `ci_commits`. The verdict is derived on
-- every read (`jkb_core::staging::verdict_of`) from those rows plus the waivers on the run's own
-- check rows; nothing stores it.
--
--   * `ci_runs.status` is GitHub's run status (`queued`, `in_progress`, `completed`, ...), or
--     `unaccountable` for a returned run whose head commit or repository id is not the watched one,
--     with `reason` saying which. Such a row is never green, and it clears only when a later poll
--     accounts for the same run id.
--   * `jobs_complete` is 1 only when every page of the run's latest attempt's jobs was fetched; a
--     new attempt resets it to 0 (`jkb_core::ci_ledger::observe_run`).
--   * `ci_commits.settled_at` is set when a watch closes with the run set complete and unchanged
--     for the settle window; `polled_at` is the time of the last successful runs query. Both are
--     the poller's clock, in ms since the epoch. Every watch open first clears `settled_at`.
--
-- Only the poller (actor `ci-poll`) writes these tables, and `ci.watch`'s clear. Their changelog
-- entries are irreversible: `jkb undo` reaches past them and refuses one by name.
CREATE TABLE ci_runs (
    repo          TEXT    NOT NULL,
    commit_sha    TEXT    NOT NULL,
    run_id        INTEGER NOT NULL CHECK (run_id > 0),
    attempt       INTEGER NOT NULL CHECK (attempt > 0),
    workflow      TEXT,
    event         TEXT,
    status        TEXT    NOT NULL CHECK (length(status) > 0),
    conclusion    TEXT,
    jobs_complete INTEGER NOT NULL CHECK (jobs_complete IN (0, 1)),
    reason        TEXT,
    seen_at       INTEGER NOT NULL,
    PRIMARY KEY (repo, commit_sha, run_id)
);

CREATE TABLE ci_commits (
    repo       TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    settled_at INTEGER,
    polled_at  INTEGER,
    PRIMARY KEY (repo, commit_sha)
);

-- Each CI check row names its run, so a waiver is judged per run: NULL on a local row.
ALTER TABLE check_runs ADD COLUMN run_id INTEGER CHECK (run_id IS NULL OR run_id > 0);
ALTER TABLE check_runs ADD COLUMN run_attempt INTEGER CHECK (run_attempt IS NULL OR run_attempt > 0);

-- A CI row recorded before this names its run only in its page,
-- `https://github.com/<owner>/<name>/actions/runs/<run_id>/job/<job_id>`: read the id back from it,
-- so its waiver still counts for its run. A page that names no run id keeps NULL (never waivable).
UPDATE check_runs
   SET run_id = CAST(substr(url, instr(url, '/actions/runs/') + 14) AS INTEGER)
 WHERE source = 'ci' AND url IS NOT NULL AND instr(url, '/actions/runs/') > 0
   AND CAST(substr(url, instr(url, '/actions/runs/') + 14) AS INTEGER) > 0;
