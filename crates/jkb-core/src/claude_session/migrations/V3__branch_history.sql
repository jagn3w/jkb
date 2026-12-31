-- Whether a branch shares history with its repository's trunk, as git last said (`branch_history`),
-- the sessions extension's: the staging listing writes it and the Work floor reads it.
--
-- `jkb serve` runs no git, so `work.floor` cannot ask whether a staging branch was cut before
-- trunk's history was rewritten. A branch that shares no history with trunk is retired, never a
-- current lane; without this fact the floor drew such branches as live lanes with building and
-- review cards. The fact is recorded where git does run: `jkb staging ls` (and every other reader
-- of `staging::collect`) reports each staging branch's history to `staging.history` after reading
-- it, and `jkb_core::branch_history::record` writes a row only when the answer changed, so a
-- listing that redraws on every write adds nothing to the changelog in the steady state.
--
--   * `history` is `shared` or `unrelated`; a branch whose history could not be read is not
--     recorded at all (no row reads as "not known", which the floor treats as current).
--   * `trunk` is the trunk the answer was measured against.
--   * `read_at` is when the read that produced the current answer ran (ms since the epoch).
--
-- A recycled branch name is measured again by the next listing and its row overwritten. Every
-- write is changelogged; the entries are irreversible (they record what git said) and a bare
-- `jkb undo` passes over them.
CREATE TABLE branch_history (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    repo     TEXT    NOT NULL CHECK (length(repo) > 0),
    branch   TEXT    NOT NULL CHECK (length(branch) > 0),
    history  TEXT    NOT NULL CHECK (history IN ('shared', 'unrelated')),
    trunk    TEXT    NOT NULL CHECK (length(trunk) > 0),
    read_at  INTEGER NOT NULL,
    UNIQUE (repo, branch)
);
