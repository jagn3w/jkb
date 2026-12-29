//! A repository's land profile ([`jkb_types::exec::land::LandProfile`]): which gate a landing runs and
//! what its jails get, declared by the operator alone (`jkb repo land-profile`, the
//! `repo.land_profile` op) and kept in the repository namespace's metadata (`repos/<key>`, key
//! [`METADATA_KEY`]) beside its stored gate and its protected branches, so every change is
//! changelogged and undoable as any metadata write is.
//!
//! The repository key is resolved as [`protected::resolve_repo`] resolves it, in any ASCII case.
//! Storing validates with [`LandProfile::parse`], the one parser admission and the land gate apply
//! too, and a `command` profile is refused while the repository stores no gate: `kind: command`
//! means "the stored `metadata.gate`", so the command keeps one source.

use jkb_types::exec::land::{LandProfile, ProfileKind};
use rusqlite::Connection;
use serde_json::{json, Value};

use crate::{ns, protected, Result, WriteMeta};

/// The metadata key on `repos/<key>` holding the land profile.
pub const METADATA_KEY: &str = "land_profile";

/// The metadata key on `repos/<key>` holding the stored gate (`jkb task gate`).
pub const GATE_KEY: &str = "gate";

fn validation(why: impl Into<String>) -> crate::Error {
    jkb_types::Error::Validation(why.into()).into()
}

/// What `repos/<repo>` stores: its land profile, and its gate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stored {
    /// The land profile, if one is stored. `Err` when what is stored does not parse: never read as
    /// `jkb`, so a broken profile refuses landings rather than silently changing their gate.
    pub profile: Option<std::result::Result<LandProfile, String>>,
    /// The stored gate command, if any.
    pub gate: Option<String>,
}

fn stored_in(metadata: Option<&Value>) -> Stored {
    Stored {
        profile: metadata
            .and_then(|m| m.get(METADATA_KEY))
            .map(LandProfile::parse),
        gate: metadata
            .and_then(|m| m.get(GATE_KEY))
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

/// What `repo` stores ([`protected::resolve_repo`]: in any ASCII case, the registered repository's).
///
/// # Errors
/// A malformed or ambiguous repository key; a database error.
pub fn get(conn: &Connection, repo: &str) -> Result<Stored> {
    let Some(id) = protected::repo_namespace(conn, repo)? else {
        return Ok(Stored::default());
    };
    Ok(stored_in(ns::get_metadata(conn, id)?.as_ref()))
}

/// Store `profile` as `repo`'s land profile, or, with `None`, clear it (an absent profile is `jkb`),
/// answering what `repo` stores now. Merges into the namespace's metadata, as [`protected::set`]
/// does. Run only by the `repo.land_profile` op, which is the operator's.
///
/// # Errors
/// A validation error for a profile that does not parse, or a `command` profile while the repository
/// stores no gate; a malformed key; a database error.
pub fn set(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    profile: Option<&LandProfile>,
) -> Result<Stored> {
    if let Some(p) = profile {
        p.validate().map_err(validation)?;
    }
    let id = protected::ensure_repo_namespace(conn, meta, repo)?;
    let mut metadata = ns::get_metadata(conn, id)?.unwrap_or_else(|| json!({}));
    if !metadata.is_object() {
        metadata = json!({});
    }
    let has_gate = metadata
        .get(GATE_KEY)
        .and_then(Value::as_str)
        .is_some_and(|g| !g.trim().is_empty());
    let Some(obj) = metadata.as_object_mut() else {
        return Err(validation("a namespace's metadata is an object"));
    };
    match profile {
        None => {
            if obj.remove(METADATA_KEY).is_none() {
                return Ok(stored_in(Some(&metadata)));
            }
        }
        Some(p) => {
            if p.kind == ProfileKind::Command && !has_gate {
                return Err(validation(format!(
                    "a `command` land profile runs {repo}'s stored gate, and {repo} stores none: \
                     store it first (`jkb task gate`)"
                )));
            }
            obj.insert(METADATA_KEY.to_owned(), p.as_json());
        }
    }
    ns::set_metadata(conn, meta, id, &metadata)?;
    Ok(stored_in(Some(&metadata)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    fn command() -> LandProfile {
        LandProfile::parse(&json!({
            "kind": "command",
            "fetch": [{ "with": "bundler", "dir": "backend" }],
            "pins": [{ "tool": "ruby", "file": "backend/.ruby-version" }],
            "needs": ["postgres"]
        }))
        .unwrap()
    }

    #[test]
    fn a_profile_is_stored_beside_the_gate_and_cleared_back_to_none() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            let id = ns::ensure(c, m, "repos/mono")?;
            ns::set_metadata(
                c,
                m,
                id,
                &json!({ "gate": "bin/check", "protected_branches": ["r"] }),
            )
        })
        .unwrap();
        let stored = db
            .write_txn("t", |c, m| set(c, m, "MONO", Some(&command())))
            .unwrap();
        assert_eq!(stored.profile, Some(Ok(command())));
        assert_eq!(stored.gate.as_deref(), Some("bin/check"));
        db.read(|c| {
            assert_eq!(get(c, "mono")?.profile, Some(Ok(command())));
            let id = ns::get(c, "repos/mono")?.unwrap();
            let md = ns::get_metadata(c, id)?.unwrap();
            assert_eq!(
                md["protected_branches"],
                json!(["r"]),
                "the other keys are kept"
            );
            Ok(())
        })
        .unwrap();
        let cleared = db.write_txn("t", |c, m| set(c, m, "mono", None)).unwrap();
        assert_eq!(cleared.profile, None);
        assert_eq!(cleared.gate.as_deref(), Some("bin/check"));
        // Undoable as any metadata write is.
        db.write_txn("t", |c, m| set(c, m, "mono", Some(&command())))
            .unwrap();
        db.write_txn("t", crate::undo::undo_last).unwrap();
        db.read(|c| {
            assert_eq!(get(c, "mono")?.profile, None);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_command_profile_needs_a_stored_gate_and_a_none_profile_does_not() {
        let db = Db::open_in_memory().unwrap();
        let e = db
            .write_txn("t", |c, m| set(c, m, "docs", Some(&command())))
            .unwrap_err();
        assert!(e.to_string().contains("stores none"), "{e}");
        let none = || LandProfile::parse(&json!({ "kind": "none" })).unwrap();
        let stored = db
            .write_txn("t", move |c, m| set(c, m, "docs", Some(&none())))
            .unwrap();
        assert_eq!(stored.profile, Some(Ok(none())));
    }

    #[test]
    fn a_stored_profile_that_does_not_parse_reads_as_an_error_never_as_jkb() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            let id = ns::ensure(c, m, "repos/r")?;
            ns::set_metadata(c, m, id, &json!({ "land_profile": { "kind": "rails" } }))
        })
        .unwrap();
        db.read(|c| {
            assert!(matches!(get(c, "r")?.profile, Some(Err(_))));
            assert_eq!(get(c, "unknown")?, Stored::default());
            Ok(())
        })
        .unwrap();
    }
}
