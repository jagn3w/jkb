-- A check run is an allocated row that `check.finish` (or the daemon, collecting a dropped result)
-- fills: `check.begin` inserts it `running`, holding the hash of a single-use finish key, and the
-- fill turns it `finished` in one conditional update that clears the hash. A row never filled
-- within a day of its start is swept to `abandoned`, and is never filled afterwards.
--
-- Why the row and not memory: the record credential used to live in `jkb serve`'s memory, so a
-- daemon restart, or the end of the agent that began the run, lost the run's record. With the key's
-- hash on the row the run survives both; the key can finish only its own row, once, within a day.
--
-- The table is rebuilt because V045 made `outcome` NOT NULL with a CHECK, and a running row has no
-- outcome. Every column is kept (V057's `scope`, V063's `run_id`/`run_attempt`), every existing row
-- copies across as `finished`, and `sqlite_sequence` is carried so an id is never reused. No table
-- references `check_runs`. Runs inside the harness's one `foreign_keys = OFF` window.

CREATE TABLE check_runs_new (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    repo            TEXT NOT NULL CHECK (length(repo) > 0),
    source          TEXT NOT NULL CHECK (source IN ('local', 'ci')),
    command         TEXT NOT NULL CHECK (length(command) > 0),
    cwd             TEXT NOT NULL DEFAULT '',
    commit_sha      TEXT NOT NULL,
    tree            TEXT,
    base            TEXT,
    -- A running row: clean at its start. A finished one: clean at start AND end.
    clean           INTEGER NOT NULL CHECK (clean IN (0, 1)),
    -- NULL exactly while the row is not finished.
    outcome         TEXT CHECK (outcome IS NULL OR outcome IN ('pass', 'fail', 'cancelled', 'skip')),
    exit_code       INTEGER,
    duration_ms     INTEGER CHECK (duration_ms IS NULL OR duration_ms >= 0),
    steps           TEXT CHECK (steps IS NULL OR (json_valid(steps) AND json_type(steps) = 'array')),
    excerpt         TEXT CHECK (excerpt IS NULL OR length(CAST(excerpt AS BLOB)) <= 8192),
    url             TEXT,
    forge           TEXT,
    artifacts       TEXT CHECK (artifacts IS NULL OR (json_valid(artifacts) AND json_type(artifacts) = 'array')),
    task_id         INTEGER,
    recorder        TEXT NOT NULL,
    recorder_role   TEXT NOT NULL CHECK (recorder_role IN ('operator', 'coordinator', 'implementer', 'reviewer', 'land_runner')),
    started_at      TEXT NOT NULL,
    -- A running row: when it was allocated. A finished or abandoned one: when it became so.
    recorded_at     TEXT NOT NULL,
    waived_by       TEXT,
    waived_at       TEXT,
    scope           TEXT CHECK (scope IS NULL OR (json_valid(scope) AND json_type(scope) = 'array')),
    run_id          INTEGER CHECK (run_id IS NULL OR run_id > 0),
    run_attempt     INTEGER CHECK (run_attempt IS NULL OR run_attempt > 0),
    state           TEXT NOT NULL DEFAULT 'finished'
                        CHECK (state IN ('running', 'finished', 'abandoned')),
    -- `roles::token_hash` of the finish key, while the row is running.
    finish_key_hash TEXT,
    -- How a finished row allocated by `check.begin` was filled: posted by its run, collected from
    -- its drop file, or recorded from `jkb check record --file`. NULL for a row recorded whole.
    finished_via    TEXT CHECK (finished_via IN ('post', 'drop', 'file')),
    CHECK (source = 'ci' OR (url IS NULL AND forge IS NULL AND artifacts IS NULL)),
    CHECK (source = 'local' OR (exit_code IS NULL AND cwd = '')),
    CHECK (source = 'ci' OR tree IS NOT NULL),
    CHECK ((waived_by IS NULL) = (waived_at IS NULL)),
    CHECK ((state = 'finished') = (outcome IS NOT NULL)),
    CHECK (state = 'finished' OR source = 'local'),
    CHECK (finish_key_hash IS NULL OR state = 'running'),
    CHECK (finished_via IS NULL OR state = 'finished')
);

INSERT INTO check_runs_new (id, repo, source, command, cwd, commit_sha, tree, base, clean, outcome,
        exit_code, duration_ms, steps, excerpt, url, forge, artifacts, task_id, recorder,
        recorder_role, started_at, recorded_at, waived_by, waived_at, scope, run_id, run_attempt,
        state)
    SELECT id, repo, source, command, cwd, commit_sha, tree, base, clean, outcome, exit_code,
        duration_ms, steps, excerpt, url, forge, artifacts, task_id, recorder, recorder_role,
        started_at, recorded_at, waived_by, waived_at, scope, run_id, run_attempt, 'finished'
    FROM check_runs;

-- Carry the high-water mark: a deleted top row's id must not come back.
DELETE FROM sqlite_sequence WHERE name = 'check_runs_new';
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'check_runs_new', seq FROM sqlite_sequence WHERE name = 'check_runs';

DROP TABLE check_runs;
ALTER TABLE check_runs_new RENAME TO check_runs;

CREATE INDEX idx_check_runs_tree   ON check_runs (repo, tree, id);
CREATE INDEX idx_check_runs_commit ON check_runs (repo, commit_sha, id);
CREATE UNIQUE INDEX idx_check_runs_ci_job ON check_runs (repo, url) WHERE source = 'ci';
-- The abandon sweep and the running cap read only running rows.
CREATE INDEX idx_check_runs_running ON check_runs (started_at) WHERE state = 'running';
