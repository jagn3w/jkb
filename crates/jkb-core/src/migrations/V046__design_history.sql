-- A design flagged history: its text stays in jkb (the Design tab shows it), but it is left out of
-- its parent's export, together with every design under it, so the files agents load carry the
-- current state only (`design::export::tree_text`).
--
-- One row per fact, as V026 does for doc targets: flagging writes the row and clearing deletes it,
-- each logged and each undone on its own. `design_id` is the rowid, so the changelog keys the flag by
-- its design. The table is in `design::DESIGN_OWNED`, so `jkb undo` of a design's creation is
-- refused while a later transaction's flag would cascade away with it; `txn_id` is the transaction
-- that wrote the row, which is how that guard tells a later one.
CREATE TABLE design_history (
    design_id INTEGER PRIMARY KEY REFERENCES items (id) ON DELETE CASCADE,
    txn_id    INTEGER NOT NULL
);
