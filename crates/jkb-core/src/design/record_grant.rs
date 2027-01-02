//! A record edit's grant: a recorded tie of one task to one design, which admits the task's held
//! designer to that design's text though the design is not its sprint's (the agents-and-roles design,
//! "a record edit is a recorded grant").
//!
//! **A grant is a row, never a tag.** A `record=` tag is content any writer sets — quick-add, the
//! sync engine, MCP, a held designer tagging its own task — so a tag that admitted would let a
//! designer grant itself any design. The row is written by [`grant`] alone, reached through
//! `design.grant_record`, whose target is shared: the one dispatch refuses it to every principal
//! held to a task, so no held designer grants itself, or any task, a design.
//!
//! **What it admits, and no more** ([`super::authorship`]): exactly the granted design (not its
//! descendants, not its parent) as one of the task's designs, and in it the words that are approved
//! — replaced or removed as an ordinary pending change, which the span's reviewer settles. Another
//! task's pending change, and unapproved words with no author, stay refused, and a retraction is
//! still the author's own alone.

use rusqlite::{params, Connection};
use serde_json::json;

use super::{design_id, export, invalid, retired_item, DESIGN_RECORD_GRANTS};
use crate::store::WriteMeta;
use crate::{changelog, item, tag, Result};
use jkb_types::ItemId;

/// The tag facet a grant sets on its task, for reading and for the duplicate query. It confers
/// nothing: only a grant row admits.
pub const RECORD_FACET: &str = "record";

/// What [`grant`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granted {
    /// The grant was written.
    New,
    /// The task already held it: nothing was written.
    Already,
}

/// Grant task `task` a record edit of design `design`: its held designer may then write the design,
/// replacing or removing its approved words as pending changes. Idempotent: a second grant writes no
/// row and no changelog entry. Sets the task's `record=<design uid>` tag when absent, in the same
/// transaction, so tag and grant agree for tasks filed this way.
///
/// **Not authorization**: who may grant is the dispatch's (`design.grant_record` is a shared op, so
/// a principal held to a task is refused before this runs).
///
/// # Errors
/// An unknown or non-task `task`; an unknown, retired or history `design`; a design whose
/// repository is not the task's (both named); or a database error.
pub fn grant(conn: &Connection, meta: &WriteMeta, task: &str, design: &str) -> Result<Granted> {
    let design_item = design_id(conn, design)?;
    let task_item = task_id(conn, task)?;
    if retired_item(conn, design_item)? {
        return Err(invalid(format!(
            "design {design} is retired, so no task records an edit to it — restore it first (`jkb \
             design restore {design}`)"
        )));
    }
    if export::history_item(conn, design_item)? {
        return Err(invalid(format!(
            "design {design} is flagged history and is never exported, so there is no record to edit \
             — grant the design that holds the passage instead"
        )));
    }
    let design_repo = export::repo_of(conn, design_item)?;
    let task_repo = super::authorship::repo_of_task(&crate::Conn::of(conn, meta), task_item)?;
    if design_repo.is_none() || design_repo != task_repo {
        return Err(invalid(format!(
            "design {design} is a design of {}, and task {task} is a task of {}: a record edit is \
             granted only within one repository",
            design_repo.map_or_else(|| "no repository".to_owned(), |r| format!("`{r}`")),
            task_repo.map_or_else(|| "no repository".to_owned(), |r| format!("`{r}`")),
        )));
    }
    let wrote = conn
        .prepare_cached(
            "INSERT INTO design_record_grants (task_id, design_id) VALUES (?1, ?2)
             ON CONFLICT (task_id, design_id) DO NOTHING
             RETURNING rowid",
        )?
        .query_map(params![task_item.get(), design_item.get()], |r| {
            r.get::<_, i64>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let Some(rowid) = wrote.first() else {
        return Ok(Granted::Already);
    };
    changelog::upsert(
        conn,
        meta,
        DESIGN_RECORD_GRANTS,
        &rowid.to_string(),
        None,
        Some(&json!({ "task_id": task_item.get(), "design_id": design_item.get() })),
    )?;
    let tagged = tag::applications(conn, task_item)?
        .iter()
        .any(|(f, v)| f == RECORD_FACET && v == design);
    if !tagged {
        tag::apply(conn, meta, task_item, RECORD_FACET, design)?;
    }
    Ok(Granted::New)
}

/// The task `uid` names, refusing an unknown uid and an item that is not a task.
fn task_id(conn: &Connection, uid: &str) -> Result<ItemId> {
    let Some(id) = item::id_for_uid(conn, uid)? else {
        return Err(super::not_found(format!("no task `{uid}`")));
    };
    match item::get(conn, id)?.map(|m| m.kind) {
        Some(kind) if kind == "task" => Ok(id),
        Some(kind) => Err(invalid(format!("`{uid}` is a {kind}, not a task"))),
        None => Err(super::not_found(format!("no task `{uid}`"))),
    }
}

/// The designs granted to `task` as record edits, and those granted to a task in its scope
/// ([`super::authorship::TaskPassage::in_scope`]), as the designs made for a task are counted. Each
/// design once, in grant order.
///
/// # Errors
/// A database error.
pub fn granted_for(conn: &crate::Conn<'_>, task: ItemId) -> Result<Vec<ItemId>> {
    let mut stmt =
        conn.prepare_cached("SELECT task_id, design_id FROM design_record_grants ORDER BY rowid")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (t, design) in rows {
        let (t, design) = (ItemId::new(t), ItemId::new(design));
        if out.contains(&design) {
            continue;
        }
        if t == task || super::authorship::in_scope(conn, task, t)? {
            out.push(design);
        }
    }
    Ok(out)
}

/// The uids of the designs granted to `task` itself as record edits, in grant order: what `jkb task
/// show` lists as `record edit:`.
///
/// # Errors
/// A database error.
pub fn grants_of(conn: &Connection, task: ItemId) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT i.uid FROM design_record_grants g JOIN items i ON i.id = g.design_id
          WHERE g.task_id = ?1 ORDER BY g.rowid",
    )?;
    let rows = stmt
        .query_map([task.get()], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
