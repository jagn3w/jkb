//! A session's landing gate (V047): which gate the merge queue runs for the landings a coordinator
//! session asks for — `local`, the full gate (the default, and what no row means), or `ci`, the fast
//! gate with the full set left to CI on the staging branch.
//!
//! **Permission is checked here, in the callee**, as [`crate::claude_session::strategy::set`] checks
//! it: `ci` weakens the local landing gate, so no op or verb can set it without the operator's role,
//! and a coordinator cannot weaken its own gate.

use jkb_types::{Error as TypeError, SessionGate};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use crate::changelog::{self, Entity};
use crate::notify::check_session;
use crate::roles::Role;
use crate::workflow::store::Actor;
use crate::{Error, Result, WriteMeta};

/// A session's landing gate (V047), keyed by the row's `id`: the operator's choice, undone like any
/// other — chosen again is an update, and its insert is undone by deleting the row.
pub static SESSION_GATES_SPEC: changelog::EntitySpec = changelog::EntitySpec {
    table: "session_gates",
    insert_inverse: changelog::InsertInverse::DeleteRow,
    inverses: &[(changelog::Op::Update, changelog::Inverse::Columns)],
    selection: changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`SESSION_GATES_SPEC`]'s entity.
pub const SESSION_GATES: Entity = Entity::new(&SESSION_GATES_SPEC);

/// `session`'s landing gate: what the operator set, or [`SessionGate::Local`] when nothing was.
///
/// # Errors
/// A database error, or a stored value this binary does not know.
pub fn get(conn: &Connection, session: &str) -> Result<SessionGate> {
    let stored: Option<String> = conn
        .prepare_cached("SELECT gate FROM session_gates WHERE session = ?1")?
        .query_row([session], |r| r.get(0))
        .optional()?;
    match stored {
        None => Ok(SessionGate::Local),
        Some(s) => SessionGate::parse(&s).ok_or_else(|| {
            Error::Types(TypeError::Validation(format!(
                "session {session}'s stored landing gate `{s}` is not one this binary knows"
            )))
        }),
    }
}

/// The operator sets `session`'s landing gate. Changelogged, so `jkb undo` takes it back. Setting
/// what is already set writes nothing.
///
/// # Errors
/// [`Error::Types`] for a caller without the operator's role or a malformed session id; a database
/// error.
pub fn set(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    gate: SessionGate,
    actor: &Actor,
) -> Result<SessionGate> {
    if !actor.roles.contains(&Role::Operator) {
        return Err(Error::Types(TypeError::Validation(
            "only the operator sets a session's landing gate — `ci` lands on the fast gate alone, and \
             a session weakening its own landing gate is what the setting exists to prevent"
                .to_owned(),
        )));
    }
    check_session(session)?;
    let before: Option<(String, String)> = conn
        .prepare_cached("SELECT gate, set_at FROM session_gates WHERE session = ?1")?
        .query_row([session], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if before.as_ref().is_some_and(|(g, _)| g == gate.as_str()) {
        return Ok(gate);
    }
    // What the session ran before: no row is `local`, as [`get`] reads it.
    let old = match &before {
        None => SessionGate::Local,
        Some((g, _)) => SessionGate::parse(g).unwrap_or(SessionGate::Local),
    };
    let (id, at): (i64, String) = conn
        .prepare_cached(
            "INSERT INTO session_gates (session, gate, set_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             ON CONFLICT(session) DO UPDATE SET gate = excluded.gate, set_at = excluded.set_at
             RETURNING id, set_at",
        )?
        .query_row(params![session, gate.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let before = before.map(|(g, at)| json!({ "gate": g, "set_at": at }));
    changelog::upsert(
        conn,
        meta,
        SESSION_GATES,
        &id.to_string(),
        before.as_ref(),
        Some(&json!({ "gate": gate.as_str(), "set_at": at })),
    )?;
    crate::workflow::notice::post(
        conn,
        meta,
        crate::mq::now_ms(),
        &actor.principal,
        &crate::workflow::notice::Change::SessionGate {
            session: session.to_owned(),
            old,
            new: gate,
        },
    )?;
    Ok(gate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    const S: &str = "0b9a3c1e-2d4f-4a6b-8c7d-9e0f1a2b3c4d";

    fn coordinator() -> Actor {
        Actor {
            roles: vec![Role::Coordinator],
            principal: "coordinator@x".to_owned(),
            session: None,
        }
    }

    #[test]
    fn no_row_reads_as_local() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.read(|c| get(c, S)).unwrap(), SessionGate::Local);
    }

    #[test]
    fn the_operator_sets_it_and_undo_takes_it_back() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            set(c, m, S, SessionGate::Ci, &Actor::operator())
        })
        .unwrap();
        assert_eq!(db.read(|c| get(c, S)).unwrap(), SessionGate::Ci);
        db.write_txn("t", |c, m| {
            set(c, m, S, SessionGate::Local, &Actor::operator())
        })
        .unwrap();
        assert_eq!(db.read(|c| get(c, S)).unwrap(), SessionGate::Local);
        // Undo the second write: back to `ci`. Undo the first: no row, `local`.
        db.write_txn("t", crate::undo::undo_last).unwrap();
        assert_eq!(db.read(|c| get(c, S)).unwrap(), SessionGate::Ci);
        db.write_txn("t", crate::undo::undo_last).unwrap();
        assert_eq!(db.read(|c| get(c, S)).unwrap(), SessionGate::Local);
        let rows: i64 = db
            .read(|c| Ok(c.query_row("SELECT count(*) FROM session_gates", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn a_coordinator_or_worker_is_refused() {
        let db = Db::open_in_memory().unwrap();
        for actor in [
            coordinator(),
            Actor {
                roles: vec![Role::Implementer],
                principal: "w".to_owned(),
                session: None,
            },
        ] {
            let err = db
                .write_txn("t", move |c, m| set(c, m, S, SessionGate::Ci, &actor))
                .unwrap_err();
            assert!(err.to_string().contains("only the operator"), "{err}");
        }
        assert_eq!(db.read(|c| get(c, S)).unwrap(), SessionGate::Local);
    }

    #[test]
    fn a_malformed_session_is_refused() {
        let db = Db::open_in_memory().unwrap();
        assert!(db
            .write_txn("t", |c, m| set(
                c,
                m,
                "",
                SessionGate::Ci,
                &Actor::operator()
            ))
            .is_err());
    }
}
