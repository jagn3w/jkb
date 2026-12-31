//! Whether `staging.land` scans what a landing brings for personal identifiers, per repository: the
//! operator's setting alone (`jkb repo scrub`, the `repo.scrub` op), kept in the repository
//! namespace's metadata (`repos/<key>`, key [`METADATA_KEY`]) beside its protected branches, so every
//! change is changelogged and undoable as any metadata write is.
//!
//! **Off by default.** A client repository holds real contact addresses legitimately, and the scan's
//! denylist is the operator's own. The scan it switches on is an advisory early warning (the push
//! scan is the guarantee): it saves rewriting history under several landings, and nothing relies on
//! it. A setting kept in the tree was rejected: a branch could switch off the scan of its own landing.
//!
//! The repository key is resolved as [`protected::resolve_repo`] resolves it, in any ASCII case.

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::{ns, protected, Result, WriteMeta};

/// The metadata key on `repos/<key>` holding the setting (a bool).
pub const METADATA_KEY: &str = "scrub_on_land";

fn on_in(metadata: Option<&Value>) -> bool {
    metadata
        .and_then(|m| m.get(METADATA_KEY))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Whether `repo` ([`protected::resolve_repo`]: in any ASCII case) scans its landings.
///
/// # Errors
/// A malformed or ambiguous repository key; a database error.
pub fn get(conn: &Connection, repo: &str) -> Result<bool> {
    let Some(id) = protected::repo_namespace(conn, repo)? else {
        return Ok(false);
    };
    Ok(on_in(ns::get_metadata(conn, id)?.as_ref()))
}

/// Switch `repo`'s landing scan on or off, answering the setting as it now stands. Merges into the
/// namespace's metadata, as [`protected::set`] does; off removes the key. Run only by the
/// `repo.scrub` op, which is the operator's.
///
/// # Errors
/// A malformed or ambiguous repository key; a database error.
pub fn set(conn: &Connection, meta: &WriteMeta, repo: &str, on: bool) -> Result<bool> {
    let id = protected::ensure_repo_namespace(conn, meta, repo)?;
    let mut metadata = ns::get_metadata(conn, id)?.unwrap_or_else(|| json!({}));
    if !metadata.is_object() {
        metadata = json!({});
    }
    if let Some(obj) = metadata.as_object_mut() {
        if on {
            obj.insert(METADATA_KEY.to_owned(), json!(true));
        } else {
            obj.remove(METADATA_KEY);
        }
    }
    ns::set_metadata(conn, meta, id, &metadata)?;
    Ok(on)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    #[test]
    fn the_setting_is_off_by_default_kept_beside_the_others_and_undoable() {
        let db = Db::open_in_memory().unwrap();
        db.read(|c| {
            assert!(!get(c, "jkb")?);
            Ok(())
        })
        .unwrap();
        db.write_txn("t", |c, m| protected::set(c, m, "jkb", "release", true))
            .unwrap();
        assert!(db.write_txn("t", |c, m| set(c, m, "JKB", true)).unwrap());
        db.read(|c| {
            assert!(get(c, "jkb")?, "in any case");
            assert_eq!(
                protected::protected(c, "jkb")?,
                ["release"],
                "the others are kept"
            );
            assert!(
                ns::get(c, "repos/JKB")?.is_none(),
                "no case-variant namespace"
            );
            Ok(())
        })
        .unwrap();
        db.write_txn("t", crate::undo::undo_last).unwrap();
        db.read(|c| {
            assert!(!get(c, "jkb")?, "undo takes it back");
            Ok(())
        })
        .unwrap();
        db.write_txn("t", |c, m| set(c, m, "jkb", true)).unwrap();
        assert!(!db.write_txn("t", |c, m| set(c, m, "jkb", false)).unwrap());
        db.read(|c| {
            assert!(!get(c, "jkb")?);
            let id = ns::get(c, "repos/jkb")?.unwrap();
            assert!(ns::get_metadata(c, id)?
                .unwrap()
                .get(METADATA_KEY)
                .is_none());
            Ok(())
        })
        .unwrap();
        for bad in ["", "a/b", ".."] {
            assert!(db.write_txn("t", |c, m| set(c, m, bad, true)).is_err());
        }
    }
}
