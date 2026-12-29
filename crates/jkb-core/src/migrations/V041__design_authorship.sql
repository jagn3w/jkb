-- Who wrote each design update, a self-approval's mark, and a session's registered role (the
-- strategy-held design edits design: "Authorship", "Self-approval", "Session roles").
--
-- `design_authorship`: one row per `design_updates` row appended, written by the one writer of that
-- table (`design::store_row`) in the same statement sequence. `design_updates.actor` holds the
-- backend's static actor, never the principal, and compaction deletes update rows, so authorship is a
-- record of its own: it stores the principal label, the task the write was for, and the encoded yrs
-- id sets of the items the update inserted and deleted. A forged Yjs client id therefore only adds
-- the forger as a co-author; it never removes one. Bookkeeping, not changelogged (the update's own
-- entry covers it), and never deleted by a compaction: authorship outlives the updates it describes.
-- An undo is a forward update, so it adds a row and deletes none.
CREATE TABLE design_authorship (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    design_id  INTEGER NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    seq        INTEGER NOT NULL,
    principal  TEXT NOT NULL CHECK (length(principal) > 0),
    task_id    INTEGER REFERENCES items (id) ON DELETE SET NULL,
    inserted   BLOB NOT NULL,
    deleted    BLOB NOT NULL,
    txn_id     INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX design_authorship_design ON design_authorship (design_id, seq);

-- `design_self_approvals`: a change approved by one of its own authors under a `mark` policy. Stored,
-- not derived — an approved removal leaves no span to carry a flag — with a snapshot of the diff for
-- Review changes. Changelogged (`Entity::DesignSelfApprovals`): `jkb undo` of the approval takes its
-- mark away in the same transaction, and a confirmation is an update undone like any other.
-- AUTOINCREMENT so an undone insert's id is never reissued.
CREATE TABLE design_self_approvals (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    design_id    INTEGER NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    handle       TEXT NOT NULL,
    approved_by  TEXT NOT NULL,
    authors      TEXT NOT NULL,
    added        TEXT NOT NULL,
    removed      TEXT NOT NULL,
    context      TEXT NOT NULL,
    txn_id       INTEGER NOT NULL,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    confirmed_by TEXT,
    confirmed_at TEXT
);

CREATE INDEX design_self_approvals_design ON design_self_approvals (design_id, confirmed_by);

-- `claude_session_roles`: the role the operator registered a Claude Code session as — the app's
-- Discuss and New prompt sessions, registered `designer` for their design before they start, and a
-- repo's drafting session, registered `designer` for the repo's designs (`designs/<repo>`, including
-- ones made later). Exactly one scope: a design, or a repo. A main agent's ticket resolves to the
-- role, capped by what the minting credential may grant. Like grants it is NOT changelogged, so
-- `jkb undo` cannot re-arm one. A scope's design deleted leaves the row naming no design, which
-- admits nothing.
CREATE TABLE claude_session_roles (
    session   TEXT PRIMARY KEY CHECK (length(session) > 0),
    role      TEXT NOT NULL CHECK (length(role) > 0),
    design_id INTEGER REFERENCES items (id) ON DELETE SET NULL,
    repo      TEXT CHECK (repo IS NULL OR length(repo) > 0),
    set_at    TEXT NOT NULL
);
