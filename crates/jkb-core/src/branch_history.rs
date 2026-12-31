//! Whether a branch shares history with its repository's trunk, as git last said (the sessions
//! extension's `V3__branch_history.sql`).
//!
//! `jkb serve` runs no git, so the daemon cannot tell a staging branch cut before trunk's history
//! was rewritten from a current one. The CLI can, and does on every staging listing
//! (`staging::collect`); it hands the answers to `staging.history`, which records them here, and
//! [`crate::work_floor`] files a lane whose branch is recorded [`History::Unrelated`] under its
//! repository's retired branches, never as a live lane.
//!
//! **The rules live here, in the callee**, so no reader or writer has one to remember:
//!
//! - [`record`] writes only when the answer (or the trunk it was measured against) changed, so a
//!   listing that redraws on every write leaves the changelog, and the floor's `seq`, alone.
//! - A branch whose history could not be read is never recorded: no row reads as "not known", and
//!   the floor keeps such a lane current.
//!
//! Every write is changelogged against [`BRANCH_HISTORY`], irreversible and passed over by a bare
//! undo: it records what git said, which an undo cannot make untrue.

use std::collections::BTreeMap;

use rusqlite::{params, Connection, OptionalExtension as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::changelog::{self, Entity};
use crate::{Result, WriteMeta};

/// A branch's recorded history, keyed by its rowid: never undone, and passed over by a bare
/// `jkb undo`, since a listing writes it as it reads.
pub static BRANCH_HISTORY_SPEC: changelog::EntitySpec = changelog::EntitySpec {
    table: "branch_history",
    insert_inverse: changelog::InsertInverse::Irreversible,
    inverses: &[],
    selection: changelog::Selection::PassedOver,
    bookkeeping: &[],
};
/// [`BRANCH_HISTORY_SPEC`]'s entity.
pub const BRANCH_HISTORY: Entity = Entity::new(&BRANCH_HISTORY_SPEC);

/// What git said of a branch against trunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum History {
    /// The branch and trunk have a merge base.
    Shared,
    /// They have none: the branch was cut before trunk's history was rewritten.
    Unrelated,
}

impl History {
    /// The stored string.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Unrelated => "unrelated",
        }
    }
}

/// Record that `branch` of `repo` has `history` against `trunk`, read at `read_at` (ms since the
/// epoch). Answers whether anything was written: nothing is when the stored answer, against the
/// same trunk, is already this one.
///
/// # Errors
/// [`crate::Error::Types`] for an empty repo, branch or trunk; a database error.
pub fn record(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    branch: &str,
    trunk: &str,
    history: History,
    read_at: i64,
) -> Result<bool> {
    for (what, v) in [("repo", repo), ("branch", branch), ("trunk", trunk)] {
        if v.trim().is_empty() {
            return Err(
                jkb_types::Error::Validation(format!("a branch history names its {what}")).into(),
            );
        }
    }
    let stored: Option<(i64, String, String)> = conn
        .prepare_cached(
            "SELECT id, history, trunk FROM branch_history WHERE repo = ?1 AND branch = ?2",
        )?
        .query_row(params![repo, branch], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((id, was, was_trunk)) = stored else {
        let id: i64 = conn
            .prepare_cached(
                "INSERT INTO branch_history (repo, branch, history, trunk, read_at)
                 VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
            )?
            .query_row(
                params![repo, branch, history.as_str(), trunk, read_at],
                |r| r.get(0),
            )?;
        let after = row_json(conn, id)?;
        changelog::upsert(
            conn,
            meta,
            BRANCH_HISTORY,
            &id.to_string(),
            None,
            Some(&after),
        )?;
        return Ok(true);
    };
    if was == history.as_str() && was_trunk == trunk {
        return Ok(false);
    }
    let before = row_json(conn, id)?;
    conn.prepare_cached(
        "UPDATE branch_history SET history = ?2, trunk = ?3, read_at = ?4 WHERE id = ?1",
    )?
    .execute(params![id, history.as_str(), trunk, read_at])?;
    let after = row_json(conn, id)?;
    changelog::upsert(
        conn,
        meta,
        BRANCH_HISTORY,
        &id.to_string(),
        Some(&before),
        Some(&after),
    )?;
    Ok(true)
}

/// Every branch recorded [`History::Unrelated`], keyed `(repo, branch)`, with when it was read.
///
/// # Errors
/// A database error.
pub fn unrelated(conn: &Connection) -> Result<BTreeMap<(String, String), i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT repo, branch, read_at FROM branch_history WHERE history = 'unrelated'",
    )?;
    let rows = stmt.query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (k, at) = row?;
        out.insert(k, at);
    }
    Ok(out)
}

fn row_json(conn: &Connection, id: i64) -> Result<Value> {
    let text: String = conn
        .prepare_cached(
            "SELECT json_object('id', id, 'repo', repo, 'branch', branch, 'history', history, \
                    'trunk', trunk, 'read_at', read_at) \
             FROM branch_history WHERE id = ?1",
        )?
        .query_row([id], |r| r.get(0))?;
    serde_json::from_str(&text).map_err(|e| {
        jkb_types::Error::Validation(format!("branch history {id} as JSON: {e}")).into()
    })
}

#[cfg(test)]
mod tests;
