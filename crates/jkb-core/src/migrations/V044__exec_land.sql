-- Landing on a staging branch is a typed jkb op (the "landing on a staging branch" design): a
-- principal asks jkb to land one reviewed branch on one staging branch (`staging.land`), the daemon
-- admits it by strategy, review and target, and a jkb-owned runner in the dev container runs jkb's own
-- copy of the merge queue. The landing is a run-request row of a second KIND, so its output, its
-- delivery to the requesting session, its history and its listing need no second path.
--
--   * `kind` is `run` for every request made so far and every `exec.request`; `land` only through
--     `exec::land::request`, which writes `land` with it. The CHECK ties the two: a land row carries
--     its landing, a run row none.
--   * `land` is the landing as admitted — `{repo, branch, onto, worktree, head, tasks, script_blake3,
--     pre, post, ...}` — written by jkb, never by the requester's argv.
--   * ONE LANDING PER REPOSITORY is the schema's, not a call site's: a second pending or running land
--     row for the same repository is refused by the unique index below, as the merge queue's own lock
--     refuses a second run (exit 7). A row that ended frees the slot.
--
-- Both columns are part of the changelogged row (`exec::row_json`), and `jkb undo` still refuses every
-- entry of `exec_requests` by name.

ALTER TABLE exec_requests ADD COLUMN kind TEXT NOT NULL DEFAULT 'run'
    CHECK (kind IN ('run', 'land'));
-- `coalesce`, because `json_type` of a missing path is NULL and a CHECK that evaluates to NULL passes.
ALTER TABLE exec_requests ADD COLUMN land TEXT
    CHECK ((kind = 'land') = (land IS NOT NULL))
    CHECK (land IS NULL OR (json_valid(land)
                            AND coalesce(json_type(land), '') = 'object'
                            AND coalesce(json_type(land, '$.repo'), '') = 'text'));

CREATE UNIQUE INDEX exec_land_one_per_repo ON exec_requests (json_extract(land, '$.repo'))
    WHERE kind = 'land' AND state IN ('pending', 'running');

-- The fold is a run request's: an identical pending request from the same session is the same
-- request. A landing never folds — its slot is the repository's, above — so the fold index is remade
-- over run requests alone, and two landings in two repositories with the same branch names are two.
DROP INDEX exec_requests_pending_fold;
CREATE UNIQUE INDEX exec_requests_pending_fold ON exec_requests (
    session, argv, dir, dir_side, target, ifnull(pin_head, ''), ifnull(pin_changes, ''), timeout_ms
) WHERE state = 'pending' AND kind = 'run';
