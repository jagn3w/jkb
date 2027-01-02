-- A record edit's grant: task `task_id` may edit design `design_id` as a record edit, though the
-- design is not its sprint's (`design::record_grant`). Written only by `design.grant_record`, whose
-- target is shared, so a principal held to a task never writes one; a `record=` tag confers nothing.
--
-- One row per (task, design). Who granted it is the changelog's actor, so no column holds it. The
-- rowid is the changelog key, so `jkb undo` of the grant deletes exactly this row. There is no revoke:
-- a grant on a finished task admits nothing, since a design text write is held to the task's phase.
-- Both ends cascade: a grant whose task or design is gone admits nothing.
--
-- The first of design's own sequence: the table is design's, and the kernel's sequence may touch
-- only the kernel's (layering's T6).
CREATE TABLE design_record_grants (
    task_id   INTEGER NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    design_id INTEGER NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    PRIMARY KEY (task_id, design_id)
);
