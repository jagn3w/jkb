-- The check-run record: "this command ran on this exact tree, by this recorder, with this result".
--
-- Local runs (`jkb check run`, by an implementer, reviewer, coordinator or the operator) and CI jobs
-- (fetched by the operator's host) share this one table, so a reviewer can reuse the run the
-- implementer made on the same tree (`check_run::reusable`) and the staging branch's CI state reads
-- the same rows. Keyed by tree, not branch or task: a rebase that changes no file keeps the tree,
-- and any content change makes a new one, so a stale run can never match. `task_id` is provenance.
--
-- Inserts are append-only facts and are not changelogged, like `reviews`: a run happened. The
-- operator's waiver of a failing CI row is a changelogged update, so it can be undone.
--
-- A local row is advisory: nothing that decides a landing reads one. The merge queue and the land
-- runner always run their own gate.

CREATE TABLE check_runs (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    -- The onboarded repo key (`repos/<key>`).
    repo          TEXT NOT NULL CHECK (length(repo) > 0),
    source        TEXT NOT NULL CHECK (source IN ('local', 'ci')),
    -- Local: the argv, shell-quoted and joined. CI: `<workflow>/<job>`.
    command       TEXT NOT NULL CHECK (length(command) > 0),
    -- Local: the run directory relative to the checkout root ('' = root). CI: ''.
    cwd           TEXT NOT NULL DEFAULT '',
    -- The full hex object id (40 or 64).
    commit_sha    TEXT NOT NULL,
    -- `<commit>^{tree}`; NULL only for a CI row whose commit the host cannot resolve.
    tree          TEXT,
    -- The merge-base of HEAD and `--base`, or NULL when none was given.
    base          TEXT,
    -- Local: no tracked or untracked-unignored change at start AND end. CI: 1.
    clean         INTEGER NOT NULL CHECK (clean IN (0, 1)),
    outcome       TEXT NOT NULL CHECK (outcome IN ('pass', 'fail', 'cancelled', 'skip')),
    -- Local only; 128+n when killed by signal n.
    exit_code     INTEGER,
    duration_ms   INTEGER CHECK (duration_ms IS NULL OR duration_ms >= 0),
    -- A JSON array of {name, status, secs, detail}, or NULL: "no per-step detail".
    steps         TEXT CHECK (steps IS NULL OR (json_valid(steps) AND json_type(steps) = 'array')),
    -- Failing rows: at most 8192 bytes, the tail of the output.
    excerpt       TEXT CHECK (excerpt IS NULL OR length(CAST(excerpt AS BLOB)) <= 8192),
    -- CI: the job's page. Local: NULL.
    url           TEXT,
    -- CI: the forge adapter's name ('github'). Local: NULL.
    forge         TEXT,
    -- CI: a JSON array of {name, url}, or NULL.
    artifacts     TEXT CHECK (artifacts IS NULL OR (json_valid(artifacts) AND json_type(artifacts) = 'array')),
    -- Provenance only; no cascade from `items`, like `reviews`.
    task_id       INTEGER,
    -- The principal's label, set by the daemon, never by the request.
    recorder      TEXT NOT NULL,
    recorder_role TEXT NOT NULL CHECK (recorder_role IN ('operator', 'coordinator', 'implementer', 'reviewer', 'land_runner')),
    started_at    TEXT NOT NULL,
    recorded_at   TEXT NOT NULL,
    -- The operator's label; failing CI rows only (checked by the callee).
    waived_by     TEXT,
    waived_at     TEXT,
    CHECK (source = 'ci' OR (url IS NULL AND forge IS NULL AND artifacts IS NULL)),
    CHECK (source = 'local' OR (exit_code IS NULL AND cwd = '')),
    CHECK (source = 'ci' OR tree IS NOT NULL),
    CHECK ((waived_by IS NULL) = (waived_at IS NULL))
);
CREATE INDEX idx_check_runs_tree   ON check_runs (repo, tree, id);
CREATE INDEX idx_check_runs_commit ON check_runs (repo, commit_sha, id);
CREATE UNIQUE INDEX idx_check_runs_ci_job ON check_runs (repo, url) WHERE source = 'ci';
