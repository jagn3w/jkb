-- The operator decisions a design declares it touches (the operator-only design kinds): which kinds
-- of decision a submitted design reaches into that only the operator may approve, whatever the task's
-- strategy lets the coordinator do (`workflow::decisions`).
--
-- A JSON array of kind names on the row that declared them: `submit_design` (`--decisions`) or a
-- later `declare`, which can only add. `[]` is a declaration of none; NULL is no declaration at all,
-- which counts as touching them, so a forgotten flag fails toward the operator.
--
-- Kept in the workflow log rather than as tags because the log is append-only and never changelogged
-- (V022): no `task_write` holder can strip a kind, and `jkb undo` cannot take one back. Rows written
-- before this column read NULL, so a design already waiting in `design_review` counts as undeclared.
ALTER TABLE workflow_transitions
    ADD COLUMN decisions TEXT CHECK (decisions IS NULL OR json_valid(decisions));

-- The approvals feed (`workflow::approvals`) reads every `approve_design` row, newest first, for each
-- session's card: a partial index keeps that a walk of the approvals alone.
CREATE INDEX idx_workflow_transitions_approvals ON workflow_transitions (id)
    WHERE event = 'approve_design';
