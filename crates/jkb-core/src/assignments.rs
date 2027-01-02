//! **Send to a running session** (V050): the operator hands tasks to a session that is already
//! running, instead of starting a second one on them.
//!
//! A send is one `task_assignments` row per task, `sent`, and one operator request delivering them
//! ([`crate::exec_delivery`]'s second kind, whose text jkb builds here — never the app). A row leaves
//! `sent` exactly once:
//!
//! | to | by |
//! |---|---|
//! | `taken` | the assigned session claims the task: [`on_claim`], called by [`crate::claim::claim`] in the claim's own transaction |
//! | `withdrawn` | anyone else claims it ([`on_claim`]); its request fails its last socket attempt ([`withdraw_delivery`]) or lapses undelivered ([`withdraw_expired`]); a new send finds its session ended ([`send`]) |
//! | `declined` | the session's own agents say no: [`decline`] |
//!
//! While a row is `sent`, [`crate::work_state`] reads the task as claimed, "sent to session X, not
//! taken yet", so Execute refuses it and the board shows it as taken. Changelogged: `jkb undo` of a
//! send deletes its rows, which withdraws it, and its request is then never delivered (a request is
//! due only while a row of it is `sent`).

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use jkb_types::ItemId;

use crate::changelog::{self, Entity};
use crate::claude_session::SessionState;
use crate::{Result, WriteMeta};

/// A task sent to a running session (V050), keyed by the row's `id`: a send is undone by deleting
/// its rows, which withdraws it; its later moves (taken, declined, withdrawn) are updates, and the
/// move undone puts it back to `sent`. Owned by `exec` ([`crate::exec::EXTENSION`]).
pub static TASK_ASSIGNMENTS_SPEC: changelog::EntitySpec = changelog::EntitySpec {
    table: "task_assignments",
    insert_inverse: changelog::InsertInverse::DeleteRow,
    inverses: &[(changelog::Op::Update, changelog::Inverse::Columns)],
    selection: changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`TASK_ASSIGNMENTS_SPEC`]'s entity.
pub const TASK_ASSIGNMENTS: Entity = Entity::new(&TASK_ASSIGNMENTS_SPEC);

/// The longest note a send carries, in characters.
pub const MAX_NOTE_CHARS: usize = 2_000;

/// The most tasks one send names.
pub const MAX_TASKS: usize = 100;

/// Where one task's assignment stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignmentState {
    /// Sent, neither taken nor declined yet.
    Sent,
    /// The session claimed it.
    Taken,
    /// The session's agents declined it.
    Declined,
    /// Withdrawn: someone else claimed it, it could not be delivered, or its session ended.
    Withdrawn,
}

impl AssignmentState {
    /// The stored spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Taken => "taken",
            Self::Declined => "declined",
            Self::Withdrawn => "withdrawn",
        }
    }
}

/// A task to send: its id, uid and title (as the request names it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The task.
    pub id: ItemId,
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
}

/// What a send recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// The operator request carrying it (`send-<n>` on the wire).
    pub delivery: i64,
    /// One assignment row per task, in the order sent.
    pub assignments: Vec<i64>,
    /// The request's text, as the session will read it (framed:
    /// [`crate::exec_delivery::frame_request`]).
    pub text: String,
}

/// The longest task title a request quotes, in characters: longer ones are cut, with an ellipsis.
pub const MAX_TITLE_CHARS: usize = 120;

/// The body of an operator request: built here, once, so every surface delivers the same words.
/// Each title is quoted (JSON string syntax) and cut at [`MAX_TITLE_CHARS`], and the note is
/// [`clean_note`]ed; both are [`crate::exec_delivery::defuse`]d. It carries no header: what marks
/// it as the operator's is the frame jkb adds when it hands the request over, from the delivery's
/// kind ([`crate::exec_delivery::frame_request`]), never text stored here — so nothing a title, a
/// note or a peer's `jkb mq` message says can make itself one.
#[must_use]
pub fn request_text(tasks: &[Target], note: Option<&str>) -> String {
    let list = tasks
        .iter()
        .map(|t| format!("{} {}", t.uid, quoted_title(&t.title)))
        .collect::<Vec<_>>()
        .join("; ");
    let note = note
        .map(clean_note)
        .filter(|n| !n.is_empty())
        .map(|n| format!(" Note: {}", crate::exec_delivery::defuse(&n)))
        .unwrap_or_default();
    format!(
        "Operator request from Code Factory: take these tasks — {list}.{note} \
         Run each through your normal path (a designer for a task at design, an implementer \
         otherwise); decline one you cannot take with `jkb task decline <uid> --reason <why>`."
    )
}

/// `title` on one line, cut at [`MAX_TITLE_CHARS`], defused and quoted.
fn quoted_title(title: &str) -> String {
    let line: String = title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = line.trim();
    let mut cut: String = line.chars().take(MAX_TITLE_CHARS).collect();
    if line.chars().count() > MAX_TITLE_CHARS {
        cut.push('…');
    }
    serde_json::to_string(&crate::exec_delivery::defuse(&cut)).unwrap_or_default()
}

/// A note as sent: control characters dropped, at most [`MAX_NOTE_CHARS`], trimmed.
#[must_use]
pub fn clean_note(note: &str) -> String {
    note.chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .take(MAX_NOTE_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn row_json(conn: &Connection, id: i64) -> Result<Value> {
    Ok(conn
        .prepare_cached(
            "SELECT task_id, session, assigned_at, assigned_by, state, reason, note, delivery_id \
             FROM task_assignments WHERE id = ?1",
        )?
        .query_row([id], |r| {
            Ok(json!({
                "task_id": r.get::<_, i64>(0)?,
                "session": r.get::<_, String>(1)?,
                "assigned_at": r.get::<_, i64>(2)?,
                "assigned_by": r.get::<_, String>(3)?,
                "state": r.get::<_, String>(4)?,
                "reason": r.get::<_, Option<String>>(5)?,
                "note": r.get::<_, Option<String>>(6)?,
                "delivery_id": r.get::<_, Option<i64>>(7)?,
            }))
        })?)
}

/// Move assignment `id` out of `sent`, to `to`, with `reason`: one compare-and-set, logged.
fn leave_sent(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    to: AssignmentState,
    reason: Option<&str>,
) -> Result<bool> {
    let before = row_json(conn, id)?;
    let changed = conn
        .prepare_cached(
            "UPDATE task_assignments SET state = ?2, reason = ?3 WHERE id = ?1 AND state = 'sent'",
        )?
        .execute(params![id, to.as_str(), reason])?;
    if changed == 0 {
        return Ok(false);
    }
    let after = row_json(conn, id)?;
    changelog::upsert(
        conn,
        meta,
        TASK_ASSIGNMENTS,
        &id.to_string(),
        Some(&json!({ "state": before["state"], "reason": before["reason"] })),
        Some(&json!({ "state": after["state"], "reason": after["reason"] })),
    )?;
    Ok(true)
}

/// The `sent` assignment of `task`, if any: its id and session.
fn sent_of(conn: &Connection, task: ItemId) -> Result<Option<(i64, String)>> {
    Ok(conn
        .prepare_cached(
            "SELECT id, session FROM task_assignments WHERE task_id = ?1 AND state = 'sent'",
        )?
        .query_row([task.get()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

/// Send `tasks` to `session`, for `by` (the operator), at `now` (Unix ms): one `sent` row per task and
/// one operator request carrying them. A task still `sent` to a session that has ended is withdrawn
/// first ("its session ended"); one still `sent` to a live session is refused — the caller checks the
/// work's state first, and this is the store's own guarantee (one `sent` row per task).
///
/// # Errors
/// A validation error for no tasks, too many, a session that is not live, or a task already sent to
/// a live session; a database error.
pub fn send(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    tasks: &[Target],
    note: Option<&str>,
    by: &str,
    now: i64,
) -> Result<Sent> {
    let refuse = |m: String| -> crate::Error { jkb_types::Error::Validation(m).into() };
    if tasks.is_empty() {
        return Err(refuse("nothing to send: no unfinished task".into()));
    }
    if tasks.len() > MAX_TASKS {
        return Err(refuse(format!(
            "at most {MAX_TASKS} tasks in one send, not {}",
            tasks.len()
        )));
    }
    if crate::claude_session::state(conn, session)? != SessionState::Live {
        return Err(refuse(format!("session {session} is not running")));
    }
    for t in tasks {
        if let Some((id, other)) = sent_of(conn, t.id)? {
            if crate::claude_session::state(conn, &other)? == SessionState::Ended {
                leave_sent(
                    conn,
                    meta,
                    id,
                    AssignmentState::Withdrawn,
                    Some("its session ended"),
                )?;
            } else {
                return Err(refuse(format!(
                    "{} was already sent to session {other}, which has not taken or declined it",
                    t.uid
                )));
            }
        }
    }
    let note = note.map(clean_note).filter(|n| !n.is_empty());
    let body = request_text(tasks, note.as_deref());
    let delivery = crate::exec_delivery::create_request(conn, session, &body, now)?;
    let text = crate::exec_delivery::frame_request(delivery, &body);
    let mut assignments = Vec::with_capacity(tasks.len());
    for t in tasks {
        let id: i64 = conn
            .prepare_cached(
                "INSERT INTO task_assignments \
                     (task_id, session, assigned_at, assigned_by, state, note, delivery_id) \
                 VALUES (?1, ?2, ?3, ?4, 'sent', ?5, ?6) RETURNING id",
            )?
            .query_row(params![t.id.get(), session, now, by, note, delivery], |r| {
                r.get(0)
            })?;
        changelog::upsert(
            conn,
            meta,
            TASK_ASSIGNMENTS,
            &id.to_string(),
            None,
            Some(&row_json(conn, id)?),
        )?;
        assignments.push(id);
    }
    Ok(Sent {
        delivery,
        assignments,
        text,
    })
}

/// `task` was just claimed by `owner`: a `sent` assignment of it is `taken` when `owner` speaks for
/// the session it was sent to, else `withdrawn` — someone else took the work. Called by
/// [`crate::claim::claim`] only, in the claim's own transaction, so the two never disagree.
///
/// # Errors
/// A database error.
pub(crate) fn on_claim(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    owner: &str,
) -> Result<()> {
    let Some((id, session)) = sent_of(conn, task)? else {
        return Ok(());
    };
    if crate::timeline::claimant_sessions(conn, owner)?.contains(&session) {
        leave_sent(conn, meta, id, AssignmentState::Taken, None)?;
    } else {
        leave_sent(
            conn,
            meta,
            id,
            AssignmentState::Withdrawn,
            Some(&format!("claimed by {owner}")),
        )?;
    }
    Ok(())
}

/// `session` declines `task`, for `reason`. `false` when the task was not sent to that session (or no
/// longer is).
///
/// # Errors
/// A database error.
pub fn decline(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    session: &str,
    reason: &str,
) -> Result<bool> {
    match sent_of(conn, task)? {
        Some((id, s)) if s == session => {
            let reason: String = reason
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_NOTE_CHARS)
                .collect();
            leave_sent(
                conn,
                meta,
                id,
                AssignmentState::Declined,
                Some(reason.trim()),
            )
        }
        _ => Ok(false),
    }
}

/// Operator request `delivery` cannot be delivered: every task of it still `sent` is withdrawn, with
/// `why`, so nothing stays falsely sent. Returns how many were.
///
/// # Errors
/// A database error.
pub(crate) fn withdraw_delivery(
    conn: &Connection,
    meta: &WriteMeta,
    delivery: i64,
    why: &str,
) -> Result<usize> {
    let ids: Vec<i64> = conn
        .prepare_cached(
            "SELECT id FROM task_assignments WHERE delivery_id = ?1 AND state = 'sent'",
        )?
        .query_map([delivery], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut n = 0;
    for id in ids {
        n += usize::from(leave_sent(
            conn,
            meta,
            id,
            AssignmentState::Withdrawn,
            Some(why),
        )?);
    }
    Ok(n)
}

/// The operator requests undelivered and sent before `?1 - ?2` with a task still `sent`, oldest
/// first: what [`withdraw_expired`] withdraws. Its `kind` and `created_at` terms search
/// `idx_exec_delivery_open_kind` (exec V3), whose predicate its `state` term repeats.
pub(crate) const EXPIRED_SENDS_SQL: &str = "SELECT d.id FROM exec_delivery d \
     WHERE d.kind = 'operator_request' AND d.state <> 'delivered' \
       AND d.created_at <= ?1 - ?2 \
       AND EXISTS (SELECT 1 FROM task_assignments a \
                   WHERE a.delivery_id = d.id AND a.state = 'sent') \
     ORDER BY d.id";

/// Every operator request still undelivered past [`crate::exec_delivery::WINDOW_MS`] — no longer
/// due on any path — has its `sent` tasks withdrawn, so nothing stays falsely sent. Run by
/// [`crate::exec::settle`], which every delivery sweep and hook take runs first. Returns how many
/// tasks it withdrew.
///
/// # Errors
/// A database error.
pub(crate) fn withdraw_expired(conn: &Connection, meta: &WriteMeta, now: i64) -> Result<usize> {
    let expired: Vec<i64> = conn
        .prepare_cached(EXPIRED_SENDS_SQL)?
        .query_map(params![now, crate::exec_delivery::WINDOW_MS], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut n = 0;
    for d in expired {
        n += withdraw_delivery(
            conn,
            meta,
            d,
            "not delivered: the session did not hear it before the request lapsed",
        )?;
    }
    Ok(n)
}

/// Every task `sent` and not yet taken or declined: the session it was sent to and when (Unix ms), by
/// task — what [`crate::work_state`] reads as claimed. One statement.
///
/// # Errors
/// A database error.
pub fn open_sends(conn: &Connection) -> Result<HashMap<ItemId, (String, i64)>> {
    Ok(conn
        .prepare_cached(
            "SELECT task_id, session, assigned_at FROM task_assignments WHERE state = 'sent'",
        )?
        .query_map([], |r| Ok((ItemId::new(r.get(0)?), (r.get(1)?, r.get(2)?))))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The latest assignment of `task`: its state, session and reason — what a row shows ("declined:
/// …", "not delivered: …").
///
/// # Errors
/// A database error.
pub fn latest(conn: &Connection, task: ItemId) -> Result<Option<(String, String, Option<String>)>> {
    Ok(conn
        .prepare_cached(
            "SELECT state, session, reason FROM task_assignments WHERE task_id = ?1 \
             ORDER BY id DESC LIMIT 1",
        )?
        .query_row([task.get()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?)
}

#[cfg(test)]
mod tests;
