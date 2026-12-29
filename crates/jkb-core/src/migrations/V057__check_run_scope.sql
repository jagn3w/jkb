-- A check run's scope: what the command's change-scoping decided to run and to skip on the tree it
-- ran on, as the command wrote it to `$JKB_CHECK_PLAN` — a JSON array of {name, status, secs, detail}
-- whose `pass` means "runs" — or NULL when it wrote none.
--
-- Recorded because a run's tree is not its scope. The fast tier measures the change from the
-- merge-base with a `--base` REF, and a ref moves: run #68 skipped the ui step as "ui/ unchanged",
-- and a later checkout of the very same tree, measured against the same ref after it moved, changed
-- ui/. `check_run::reusable` matched on tree, command, directory and base and granted it, so a review
-- passed on a check that never ran the changed code. With the scope recorded, `jkb check reuse` asks
-- the command for the asking checkout's own scope and refuses a run that skipped a step it needs
-- (`check_run::cover`).
ALTER TABLE check_runs ADD COLUMN scope TEXT
    CHECK (scope IS NULL OR (json_valid(scope) AND json_type(scope) = 'array'));
