//! Agent-claim state (design D27.1): an orthogonal, liveness-checkable hold on a
//! task, stored in its **own** `items` columns (`claimant_id`, `claimed_at`) — never
//! encoded in the `status` string.
//!
//! A claim answers *"is anyone holding this task right now?"* while `status` answers
//! *"how far along is the work?"* — two different questions, so two different fields.
//! [`claim`] is a **compare-and-swap** that succeeds only if the slot is free or held
//! by the same owner, and in the same statement advances `status` `open`→`in_progress`
//! so there is never a claimed-but-`open` window. [`release`] clears the claim (leaving
//! `status` to the lifecycle).
//!
//! Liveness is by **owner-existence**, never by a claim's age: there is no TTL and no
//! agent heartbeat, precisely so a paused-but-alive agent (e.g. blocked on a permission
//! prompt) is never reclaimed. The `claimant_id` is a liveness-checkable owner id
//! (`host:pid`+run, or `session:<pid>[@<claude session>]:<worktree>`); the probe lives at the CLI/coordinator
//! edge (`owner::is_alive` — `kill(pid, 0)` for a process owner, worktree existence for a
//! session owner) — this
//! module only records who holds what. Every seam here is **changelogged** (op
//! `claim`/`release`) for audit; they are not auto-reverted by undo (which inverts only
//! `insert` ops).
//!
//! The crash-recovery net moved out, to [`crate::transition::reclaim_judged`]: freeing a dead
//! owner's claim is a lifecycle transition (`observed_owner_gone`) like any other, and routing
//! it through the machine is what makes it appear in a task's history and what stops it firing
//! on an owner whose liveness merely could not be established.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use jkb_types::{AgentId, Error as TypeError, ItemId};
use serde::{Deserialize, Serialize};

use crate::changelog::{Entity, Op};
use crate::store::WriteMeta;
use crate::{changelog, Error, Result};

/// A claim held on a task: the owning identity and when it was taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimInfo {
    /// The claimed item.
    pub id: ItemId,
    /// The task's stable uid.
    pub uid: String,
    /// The liveness-checkable owner id (`host:pid`+run).
    pub owner: String,
    /// When the claim was taken (ISO-8601), if recorded.
    pub claimed_at: Option<String>,
}

/// The claim/status columns of one item, read before a mutation for the audit trail.
struct Before {
    status: Option<String>,
    claimant_id: Option<String>,
    claimed_at: Option<String>,
}

/// Read an item's `status`/`claimant_id`/`claimed_at`, or [`None`] if it does not exist.
fn read_before(conn: &Connection, item: ItemId) -> Result<Option<Before>> {
    Ok(conn
        .prepare_cached("SELECT status, claimant_id, claimed_at FROM items WHERE id = ?1")?
        .query_row([item.get()], |row| {
            Ok(Before {
                status: row.get(0)?,
                claimant_id: row.get(1)?,
                claimed_at: row.get(2)?,
            })
        })
        .optional()?)
}

/// Acquire `item`'s claim for `owner`, atomically starting the task.
///
/// A single **compare-and-swap** `UPDATE` that succeeds only if the task is currently
/// unclaimed (`claimant_id IS NULL`) or already held by the same `owner` (idempotent
/// re-claim), and in the same statement advances `status` to `in_progress` — so there
/// is never a claimed-but-`open` intermediate state. Returns `Ok(true)` if the claim
/// was acquired (the task is now claimed by `owner` and `in_progress`), `Ok(false)` if
/// a claim by a **different**, still-recorded owner blocks it.
///
/// A **terminal** task (`done`/`cancelled`) can never be claimed: the CAS would
/// otherwise flip a completed task back to `in_progress` (a claimant slot on a terminal
/// task is `NULL`, so it would look free). Both a pre-check (for a clear error) and the
/// `status NOT IN (...)` guard on the CAS reject it.
///
/// Recorded in the changelog (op `claim`) for audit when it succeeds.
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if `item` does not exist,
/// [`jkb_types::Error::Validation`] if the task is already `done`/`cancelled`; otherwise
/// a database error.
pub fn claim(conn: &Connection, meta: &WriteMeta, item: ItemId, owner: &str) -> Result<bool> {
    let before = read_before(conn, item)?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("task {item}"))))?;
    // A finished task must not be resurrected by a claim (design D27.7: `done`/`cancelled`
    // are terminal). Refuse with a clear error rather than silently re-opening it.
    if jkb_types::TaskStatus::is_terminal_str(before.status.as_deref()) {
        let status = before.status.as_deref().unwrap_or("terminal");
        return Err(Error::Types(TypeError::Validation(format!(
            "cannot claim task {item}: it is already {status}"
        ))));
    }
    let changed = conn
        .prepare_cached(concat!(
            "UPDATE items
                SET claimant_id = ?2,
                    claimed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                    status = 'in_progress',
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE id = ?1
                AND status NOT IN ",
            jkb_types::sql_terminal_list!(),
            "
                AND (claimant_id IS NULL OR claimant_id = ?2)",
        ))?
        .execute(params![item.get(), owner])?;
    if changed == 0 {
        // Held by a different, still-recorded owner — refuse (no state changed).
        return Ok(false);
    }
    // Read back the values the CAS just wrote so the audit trail is exact.
    let claimed_at: Option<String> = conn
        .prepare_cached("SELECT claimed_at FROM items WHERE id = ?1")?
        .query_row([item.get()], |row| row.get(0))?;
    changelog::append(
        conn,
        meta,
        Op::Claim,
        Entity::ITEMS,
        &item.get().to_string(),
        Some(&json!({
            "status": before.status,
            "claimant_id": before.claimant_id,
            "claimed_at": before.claimed_at,
        })),
        Some(&json!({
            "status": "in_progress",
            "claimant_id": owner,
            "claimed_at": claimed_at,
        })),
    )?;
    // A task sent to a session is taken when that session claims it, withdrawn when anyone else
    // does: here, in the claim's own transaction, so the two never disagree.
    if let Some(observer) = meta.registry().get(&CLAIM_OBSERVER) {
        observer.claimed(&crate::Conn::of(conn, meta), meta, item, owner)?;
    }
    Ok(true)
}

/// What a higher layer does when a claim is taken, in the claim's own transaction: exec settles the
/// task's send (taken by the session it was sent to, withdrawn when anyone else claims it).
pub trait ClaimObserver: Sync {
    /// `owner` has just claimed `task`, in `meta`'s transaction.
    ///
    /// # Errors
    /// A database error, which fails the claim.
    fn claimed(
        &self,
        conn: &crate::Conn<'_>,
        meta: &WriteMeta,
        task: ItemId,
        owner: &str,
    ) -> Result<()>;
}

/// The claim observer slot, which work declares and exec fills. **Absent:** nothing happens, which
/// is safe: no send (`task_assignments` row) can exist without exec, whose tables hold rows only
/// when it is registered.
pub static CLAIM_OBSERVER: crate::extension::Slot<dyn ClaimObserver> =
    crate::extension::Slot::new("claim_observer");

/// Clear a claim **only** when it is still held by `expected_owner`, returning whether it was.
///
/// The compare-and-set half of a takeover. Whether an owner may be displaced is decided by
/// probing it (`owner::is_alive` — a session's worktree on disk, a process's `kill(pid, 0)`) or by
/// removing its worktree — work that happens outside the write transaction, so between reading the owner and clearing it
/// somebody else can claim the task. A bare [`clear`] would then discard a claim nobody
/// examined, which is how a live session's claim gets replaced by a process about to exit and
/// its task freed by the next `doctor --fix`. Naming the owner you judged makes that
/// impossible.
///
/// # Errors
/// Returns an error if a statement or the changelog append fails.
pub fn clear_if(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    expected_owner: &str,
) -> Result<bool> {
    let before = read_before(conn, item)?;
    if before
        .as_ref()
        .and_then(|b| b.claimant_id.as_deref())
        .is_none_or(|owner| owner != expected_owner)
    {
        return Ok(false);
    }
    clear(conn, meta, item)
}

/// Clear `item`'s claim regardless of who holds it, returning whether one was cleared.
///
/// [`release`] is owner-scoped on purpose — one agent must not drop another's claim while
/// the work is live. This is the exception: it exists for the moment the work *stops being
/// live*, where the holder is irrelevant because there is nothing left to hand out. Reached
/// from the lifecycle's [`crate::lifecycle::TaskEffect::ReleaseClaim`], which every transition
/// to a terminal status carries, so a completed task never keeps a claim that `doctor` would
/// later report as orphaned.
///
/// Prefer [`clear_if`] whenever the decision to clear was taken outside this transaction.
///
/// # Errors
/// Returns an error if a statement or the changelog append fails.
pub fn clear(conn: &Connection, meta: &WriteMeta, item: ItemId) -> Result<bool> {
    clear_inner(conn, meta, item, None, Op::Release)
}

/// Take a claim away from an owner judged **gone**, recorded as a `reclaim` rather than a
/// `release`.
///
/// The op matters in the audit trail: a release is the holder letting go, a reclaim is somebody
/// else deciding it had. It is a compare-and-set on `expected_owner` for the reason [`clear_if`]
/// is — the judgement was made outside this transaction, so between reading the owner and
/// clearing it somebody else can legitimately have claimed the task.
///
/// # Errors
/// Returns an error if a statement or the changelog append fails.
pub fn reclaim(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    expected_owner: &str,
) -> Result<bool> {
    clear_inner(conn, meta, item, Some(expected_owner), Op::Reclaim)
}

/// The one clearing statement, with the audit op and the optional owner guard as parameters.
fn clear_inner(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    expected_owner: Option<&str>,
    op: Op,
) -> Result<bool> {
    let before = read_before(conn, item)?;
    if let Some(expected) = expected_owner {
        if before
            .as_ref()
            .and_then(|b| b.claimant_id.as_deref())
            .is_none_or(|owner| owner != expected)
        {
            return Ok(false);
        }
    }
    let changed = conn
        .prepare_cached(
            "UPDATE items
                SET claimant_id = NULL,
                    claimed_at = NULL,
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE id = ?1 AND claimant_id IS NOT NULL",
        )?
        .execute([item.get()])?;
    if let (1, Some(before)) = (changed, before) {
        changelog::append(
            conn,
            meta,
            op,
            Entity::ITEMS,
            &item.get().to_string(),
            Some(&json!({
                "claimant_id": before.claimant_id,
                "claimed_at": before.claimed_at,
            })),
            Some(&json!({ "claimant_id": null, "claimed_at": null })),
        )?;
    }
    Ok(changed == 1)
}

/// Release `item`'s claim held by `owner`, clearing the claim columns.
///
/// A CAS that NULLs `claimant_id`/`claimed_at` only `WHERE claimant_id = ?owner`, so it
/// never clears a claim held by someone else. `status` is left untouched (the lifecycle
/// owns it; on give-up the coordinator resets it to `open` separately). Returns
/// `Ok(true)` if a claim by `owner` was cleared, `Ok(false)` if there was nothing to
/// clear. Recorded in the changelog (op `release`) when it clears a claim.
///
/// # Errors
/// Returns a database error if the query fails.
pub fn release(conn: &Connection, meta: &WriteMeta, item: ItemId, owner: &str) -> Result<bool> {
    let before = read_before(conn, item)?;
    let changed = conn
        .prepare_cached(
            "UPDATE items
                SET claimant_id = NULL,
                    claimed_at = NULL,
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE id = ?1 AND claimant_id = ?2",
        )?
        .execute(params![item.get(), owner])?;
    // `changed == 1` implies the row existed (so `before` is `Some`); the `if let`
    // keeps this panic-free while recording the before/after for the audit trail.
    if let (1, Some(before)) = (changed, before) {
        changelog::append(
            conn,
            meta,
            Op::Release,
            Entity::ITEMS,
            &item.get().to_string(),
            Some(&json!({
                "claimant_id": before.claimant_id,
                "claimed_at": before.claimed_at,
            })),
            Some(&json!({ "claimant_id": null, "claimed_at": null })),
        )?;
        return Ok(true);
    }
    Ok(false)
}

/// Who holds `item`'s claim, **as stored** — the exact bytes [`clear_if`] and [`release`] compare
/// against. A re-rendered owner id is not safe to compare: a claim written outside the lifecycle need
/// not be in `AgentId`'s canonical spelling, and a caller that sent back the canonical form would never
/// match it.
///
/// # Errors
/// A database error.
pub fn holder(conn: &Connection, item: ItemId) -> Result<Option<String>> {
    Ok(read_before(conn, item)?.and_then(|b| b.claimant_id))
}

/// Who holds a task's claim, as `jkb task show` names it: the owner as stored, when it was taken, and
/// whatever the owner says about who is behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claimant {
    /// The owner id, exactly as `items.claimant_id` stores it.
    pub owner: String,
    /// When the claim was taken (ISO-8601), if recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<String>,
    /// The harness sessions the owner speaks for, as sessions answers
    /// [`SessionFacts::claimant_sessions`](crate::workflow::store::SessionFacts::claimant_sessions):
    /// the one it names for a session's claim, the sessions an `agent:` id is bound to for a
    /// subagent's. Empty when the owner names none (a `host:pid`, say), and on a database opened
    /// without sessions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
    /// The agent id the owner names: an attested subagent's, or an `agent:<id>` claim's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// Who holds `item`'s claim, or `None` when it is unclaimed (or does not exist). The sessions are
/// asked of sessions through its [`SESSION_FACTS`](crate::workflow::store::SESSION_FACTS) slot,
/// the one work reads a claim holder's sessions by.
///
/// # Errors
/// A database error.
pub fn claimant(conn: &crate::Conn<'_>, item: ItemId) -> Result<Option<Claimant>> {
    let Some(Before {
        claimant_id: Some(owner),
        claimed_at,
        ..
    }) = read_before(conn, item)?
    else {
        return Ok(None);
    };
    let agent = match AgentId::parse(&owner) {
        AgentId::ClaudeSession { agent, .. } => agent, // harness-leak: the attested owner shape names its subagent
        AgentId::Agent { id } => Some(id),
        AgentId::Process { .. } | AgentId::Session { .. } | AgentId::Unrecognized { .. } => None,
    };
    let sessions = match conn.registry().get(&crate::workflow::store::SESSION_FACTS) {
        Some(facts) => facts.claimant_sessions(conn, &owner)?,
        None => Vec::new(),
    };
    Ok(Some(Claimant {
        owner,
        claimed_at,
        sessions,
        agent,
    }))
}

/// Every claimed item, by the partial index `idx_items_claimed` (V055): only the claimed rows are
/// read. With an `ORDER BY id` the planner preferred walking the table in rowid order to sorting the
/// few claimed rows, so it planned as `SCAN items` and walked every item's content overflow chain to
/// reach `claimant_id`. `INDEXED BY` makes a dropped index an error, never a silent scan again, and
/// [`claimed`] restores the order.
pub(crate) const CLAIMED_SQL: &str =
    "SELECT id, uid, claimant_id, claimed_at FROM items INDEXED BY idx_items_claimed
      WHERE claimant_id IS NOT NULL";

/// Every task that currently holds a claim (`claimant_id IS NOT NULL`), in id order.
///
/// Used by `doctor` and the coordinator's reclaim scan to enumerate holders before
/// probing owner liveness.
///
/// # Errors
/// Returns a database error if the query fails.
pub fn claimed(conn: &Connection) -> Result<Vec<ClaimInfo>> {
    let mut rows = conn
        .prepare_cached(CLAIMED_SQL)?
        .query_map([], |row| {
            Ok(ClaimInfo {
                id: ItemId::new(row.get(0)?),
                uid: row.get(1)?,
                owner: row.get(2)?,
                claimed_at: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.sort_by_key(|c: &ClaimInfo| c.id);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::{claim, claimant, claimed, release, Claimant};
    use crate::query::Scope;
    use crate::task::{create, ready, NewTask};
    use crate::Db;

    /// Count changelog rows for a given op against the items table.
    fn changelog_count(db: &Db, op: &str) -> i64 {
        let op = op.to_owned();
        db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM changelog WHERE op = ?1 AND entity_type = 'items'",
                [op],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .unwrap()
    }

    fn status_of(db: &Db, id: jkb_types::ItemId) -> String {
        db.read(move |conn| {
            Ok(
                conn.query_row("SELECT status FROM items WHERE id = ?1", [id.get()], |r| {
                    r.get::<_, String>(0)
                })?,
            )
        })
        .unwrap()
    }

    fn claimant_of(db: &Db, id: jkb_types::ItemId) -> Option<String> {
        db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT claimant_id FROM items WHERE id = ?1",
                [id.get()],
                |r| r.get::<_, Option<String>>(0),
            )?)
        })
        .unwrap()
    }

    fn make_task(db: &Db, uid: &str) -> jkb_types::ItemId {
        let uid = uid.to_owned();
        db.write_txn("t", move |conn, meta| {
            create(
                conn,
                meta,
                &NewTask::new(uid.as_str(), "a task", crate::task::Under::inbox_of("t")),
            )
        })
        .unwrap()
    }

    /// An attested subagent's claim owner: session `sess-1`, subagent `agent-7`.
    const ATTESTED: &str = "claude-session:sess-1:agent-7"; // harness-leak: the attested owner shape, as stored

    fn claimant_now(db: &Db, id: jkb_types::ItemId) -> Option<Claimant> {
        db.read(move |conn| claimant(conn, id)).unwrap()
    }

    #[test]
    fn claimant_names_the_owner_and_what_it_speaks_for() {
        let db = Db::open_in_memory().unwrap();
        let id = make_task(&db, "task:a");
        assert_eq!(
            claimant_now(&db, id),
            None,
            "an unclaimed task has no claimant"
        );

        // A subagent's attested claim names its session and its agent straight from the owner.
        db.write_txn("t", move |conn, meta| claim(conn, meta, id, ATTESTED))
            .unwrap();
        let held = claimant_now(&db, id).unwrap();
        assert_eq!(held.owner, ATTESTED);
        assert!(held.claimed_at.is_some(), "{held:?}");
        assert_eq!(held.sessions, ["sess-1"]);
        assert_eq!(held.agent.as_deref(), Some("agent-7"));

        // An `agent:` claim speaks for the sessions its id is bound to.
        let b = make_task(&db, "task:b");
        db.write_txn("t", move |conn, meta| {
            crate::roles::bind_agent(conn, meta, "sess-2", "ext-9", b)?;
            claim(conn, meta, b, "agent:ext-9")
        })
        .unwrap();
        let held = claimant_now(&db, b).unwrap();
        assert_eq!(held.sessions, ["sess-2"]);
        assert_eq!(held.agent.as_deref(), Some("ext-9"));

        // A process owner names neither; released, the task has no claimant again.
        let c = make_task(&db, "task:c");
        db.write_txn("t", move |conn, meta| claim(conn, meta, c, "host:1"))
            .unwrap();
        let held = claimant_now(&db, c).unwrap();
        assert_eq!((held.sessions.len(), held.agent), (0, None));
        db.write_txn("t", move |conn, meta| release(conn, meta, c, "host:1"))
            .unwrap();
        assert_eq!(claimant_now(&db, c), None);
    }

    #[test]
    fn claim_is_cas_and_flips_status_to_in_progress() {
        let db = Db::open_in_memory().unwrap();
        let id = make_task(&db, "task:a");
        assert_eq!(status_of(&db, id), "open");

        // First owner acquires and the task atomically becomes in_progress.
        let ok = db
            .write_txn("t", move |conn, meta| claim(conn, meta, id, "host:1"))
            .unwrap();
        assert!(ok);
        assert_eq!(claimant_of(&db, id).as_deref(), Some("host:1"));
        assert_eq!(status_of(&db, id), "in_progress");

        // No claimed-but-open window: the claim and the transition happened together.
        // A different owner is refused; the first owner retains the claim.
        let refused = db
            .write_txn("t", move |conn, meta| claim(conn, meta, id, "host:2"))
            .unwrap();
        assert!(!refused);
        assert_eq!(claimant_of(&db, id).as_deref(), Some("host:1"));

        // The same owner re-claiming is idempotent (still true, still held).
        let again = db
            .write_txn("t", move |conn, meta| claim(conn, meta, id, "host:1"))
            .unwrap();
        assert!(again);
        assert_eq!(claimant_of(&db, id).as_deref(), Some("host:1"));
    }

    #[test]
    fn release_clears_the_claim_but_not_status() {
        let db = Db::open_in_memory().unwrap();
        let id = make_task(&db, "task:a");
        db.write_txn("t", move |conn, meta| claim(conn, meta, id, "host:1"))
            .unwrap();

        // Wrong owner can't release.
        let wrong = db
            .write_txn("t", move |conn, meta| release(conn, meta, id, "host:2"))
            .unwrap();
        assert!(!wrong);
        assert_eq!(claimant_of(&db, id).as_deref(), Some("host:1"));

        // Correct owner releases; the claim clears but status stays in_progress.
        let ok = db
            .write_txn("t", move |conn, meta| release(conn, meta, id, "host:1"))
            .unwrap();
        assert!(ok);
        assert_eq!(claimant_of(&db, id), None);
        assert_eq!(status_of(&db, id), "in_progress");
    }

    #[test]
    fn claim_refuses_a_terminal_task() {
        use crate::task::set_status;
        use jkb_types::TaskStatus;
        let db = Db::open_in_memory().unwrap();
        for terminal in [TaskStatus::Done, TaskStatus::Cancelled] {
            let id = make_task(&db, &format!("task:{}", terminal.as_str()));
            db.write_txn("t", move |conn, meta| set_status(conn, meta, id, terminal))
                .unwrap();
            // Claiming a finished task is rejected (never silently re-opened).
            let err = db.write_txn("t", move |conn, meta| claim(conn, meta, id, "host:1"));
            assert!(err.is_err(), "claim of {terminal:?} task should error");
            assert_eq!(status_of(&db, id), terminal.as_str());
            assert_eq!(claimant_of(&db, id), None);
        }
    }

    #[test]
    fn claim_excludes_from_ready_and_reclaim_restores() {
        let db = Db::open_in_memory().unwrap();
        let id = make_task(&db, "task:a");

        // Unclaimed → ready.
        let frontier = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::All,
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert_eq!(frontier.len(), 1);

        // Claimed → excluded from the frontier.
        db.write_txn("t", move |conn, meta| claim(conn, meta, id, "host:dead"))
            .unwrap();
        let frontier = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::All,
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert!(frontier.is_empty());

        // A live scan that does NOT include the owner reclaims it → back in the frontier.
        db.write_txn("t", |conn, meta| {
            crate::transition::reclaim_dead(conn, meta, &[], |_| jkb_fsm::Fact::No)
        })
        .unwrap();
        let frontier = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::All,
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert_eq!(frontier.len(), 1);
    }

    #[test]
    fn claim_release_reclaim_each_append_a_changelog_row() {
        let db = Db::open_in_memory().unwrap();
        let id = make_task(&db, "task:a");

        db.write_txn("t", move |conn, meta| claim(conn, meta, id, "host:x"))
            .unwrap();
        assert_eq!(changelog_count(&db, "claim"), 1);

        db.write_txn("t", move |conn, meta| release(conn, meta, id, "host:x"))
            .unwrap();
        assert_eq!(changelog_count(&db, "release"), 1);

        // Re-claim with a dead owner, then reclaim it.
        db.write_txn("t", move |conn, meta| claim(conn, meta, id, "host:dead"))
            .unwrap();
        db.write_txn("t", |conn, meta| {
            crate::transition::reclaim_dead(conn, meta, &[], |_| jkb_fsm::Fact::No)
        })
        .unwrap();
        assert_eq!(changelog_count(&db, "reclaim"), 1);
    }

    /// The claims read searches the partial index for the claimed rows, never scanning every item,
    /// and still returns them in id order though the index holds them in owner order.
    #[test]
    fn the_claimed_read_uses_its_index_and_keeps_id_order() {
        let db = Db::open_in_memory().unwrap();
        let a = make_task(&db, "task:a");
        let b = make_task(&db, "task:b");
        let c = make_task(&db, "task:c");
        db.write_txn("t", move |conn, meta| {
            claim(conn, meta, a, "host:z")?;
            claim(conn, meta, c, "host:a")
        })
        .unwrap();
        let held = db.read(|conn| claimed(conn)).unwrap();
        let got: Vec<_> = held.iter().map(|h| (h.id, h.owner.as_str())).collect();
        assert_eq!(got, [(a, "host:z"), (c, "host:a")]);
        assert!(held.iter().all(|h| h.id != b && h.claimed_at.is_some()));
        let plan = db
            .read(|conn| {
                let rows: Vec<String> = conn
                    .prepare(&format!("EXPLAIN QUERY PLAN {}", super::CLAIMED_SQL))?
                    .query_map([], |r| r.get::<_, String>(3))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .unwrap();
        assert!(
            !plan.is_empty()
                && plan
                    .iter()
                    .all(|d| d.starts_with("SEARCH items USING INDEX idx_items_claimed")),
            "the claims read scans every item: {plan:#?}"
        );
    }

    // ---- proptest: the CAS invariant under an arbitrary claim/release interleaving ----

    use proptest::prelude::*;

    /// One step against a single task: some owner claims, or the current holder releases.
    #[derive(Debug, Clone)]
    enum Step {
        Claim(u8),
        Release(u8),
    }

    fn steps() -> impl Strategy<Value = Vec<Step>> {
        let owner = 0u8..4; // a small owner pool so collisions are frequent
        let step = prop_oneof![
            owner.clone().prop_map(Step::Claim),
            owner.prop_map(Step::Release),
        ];
        prop::collection::vec(step, 0..24)
    }

    proptest! {
        #[test]
        fn claim_cas_invariant_holds_under_interleaving(steps in steps()) {
            let db = Db::open_in_memory().unwrap();
            let id = make_task(&db, "task:cas");

            // A shadow model of the single-holder invariant: at most one owner ever holds
            // the claim, and a claim succeeds exactly when the slot is free or same-owner.
            let mut held: Option<u8> = None;
            for step in steps {
                match step {
                    Step::Claim(o) => {
                        let owner = format!("host:{o}");
                        let ok = db
                            .write_txn("t", move |conn, meta| claim(conn, meta, id, &owner))
                            .unwrap();
                        let expected = held.is_none() || held == Some(o);
                        prop_assert_eq!(ok, expected);
                        if ok {
                            held = Some(o);
                        }
                        // The DB claimant must match the model exactly.
                        prop_assert_eq!(
                            claimant_of(&db, id),
                            held.map(|h| format!("host:{h}"))
                        );
                    }
                    Step::Release(o) => {
                        let owner = format!("host:{o}");
                        let ok = db
                            .write_txn("t", move |conn, meta| release(conn, meta, id, &owner))
                            .unwrap();
                        let expected = held == Some(o);
                        prop_assert_eq!(ok, expected);
                        if ok {
                            held = None;
                        }
                        prop_assert_eq!(
                            claimant_of(&db, id),
                            held.map(|h| format!("host:{h}"))
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn claimed_lists_only_held_tasks() {
        let db = Db::open_in_memory().unwrap();
        let a = make_task(&db, "task:a");
        let _b = make_task(&db, "task:b");
        db.write_txn("t", move |conn, meta| claim(conn, meta, a, "host:1"))
            .unwrap();

        let held = db.read(|c| claimed(c)).unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].uid, "task:a");
        assert_eq!(held[0].owner, "host:1");
    }
}
