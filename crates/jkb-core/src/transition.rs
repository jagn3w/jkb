//! Performing a lifecycle transition, and remembering that it happened (design S-series).
//!
//! [`crate::lifecycle`] holds the rules and touches nothing; this module is the one place a
//! decision becomes writes. [`perform`] is the seam: it asks the machine, applies **the whole
//! plan or none of it**, and appends one row to the history. Every workflow verb goes through
//! it, which is what makes the history complete rather than best-effort.
//!
//! The history is append-only and deliberately not changelogged (see `V015`). It replaces
//! `branch_records`, whose trouble was never what it stored but that it was a *mutable
//! projection of the past* keyed by a branch name — a name git lets you delete, recreate and
//! reuse, so the row had to be kept in agreement with a moving world, and every guard around
//! that reconciliation produced its own defects. A log makes no claim about the present, so
//! there is nothing to reconcile: a name that changes hands appends a row rather than
//! corrupting one.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use jkb_types::{AgentId, Error as TypeError, ItemId, TaskStatus};

use crate::lifecycle::{self, TaskEffect, TaskEvent, TaskFacts};
use crate::store::WriteMeta;
use crate::{claim, Error, Result};

pub use jkb_fsm::{Fact, Outcome, Reconciliation};

/// The lifecycle outcome type, spelled once.
pub type TaskOutcome = Outcome<TaskStatus, TaskEvent, TaskEffect>;

/// Descriptive detail recorded beside a transition.
///
/// **Labels, never keys.** Nothing looks a transition up by branch name; that is the whole
/// point of moving off `branch_records`. They are here so `jkb task why` can say *what* the
/// work was, and so a person reading the history recognizes it.
#[derive(Debug, Clone, Default)]
pub struct Labels {
    /// The branch the work is on.
    pub branch: Option<String>,
    /// The branch it lands on.
    pub onto: Option<String>,
    /// A commit worth remembering — the branch's tip at a landing, say.
    pub ref_commit: Option<String>,
    /// The pull request that proved an external landing.
    pub pr_number: Option<i64>,
    /// A graft's gate tier (`fast`/`full`/`recorded`), on a landing row; `None` elsewhere, and on a landing
    /// recorded before tiers existed (read as `full`: [`jkb_types::Gate::stored`]).
    pub gate: Option<jkb_types::Gate>,
    /// The commit a graft left the staging branch at, on a landing row that names it.
    pub post: Option<String>,
    /// How long the graft's gate ran, in seconds, when the lander measured it.
    pub gate_secs: Option<u64>,
    /// The check run that vouched for a [`jkb_types::Gate::Recorded`] landing; `None` on every other
    /// row.
    pub check_run: Option<i64>,
}

impl Labels {
    /// The word the V047 `gate` column stores for the tier: `recorded`, which its CHECK does not
    /// take, is stored there as `fast` (the nearest tier, which ran less than the full gate), and as
    /// itself in `gate_tier` (work's V2).
    fn legacy_gate(&self) -> Option<&'static str> {
        self.gate.map(|g| match g {
            jkb_types::Gate::Recorded => jkb_types::Gate::Fast.as_str(),
            other => other.as_str(),
        })
    }
}

/// One entry of a task's history.
#[derive(Debug, Clone)]
pub struct TransitionRow {
    /// Row id, ascending with time.
    pub id: i64,
    /// The transaction it was applied in — line it up with the changelog, and with the `undo`
    /// marker if one was later written.
    pub txn_id: String,
    /// When.
    pub at: String,
    /// The [`TaskEvent`] name.
    pub event: String,
    /// Where it came from; `None` for a task whose history starts after this table did.
    pub from_status: Option<String>,
    /// Where it went.
    pub to_status: String,
    /// Who acted.
    pub agent_id: Option<AgentId>,
    /// The descriptive labels.
    pub labels: Labels,
    /// The facts the guard fired on, as JSON — what makes the history say *why*.
    pub evidence: Option<String>,
}

/// Ask the lifecycle for `event`, and if it moves, write the whole plan and record it.
///
/// The **one** way a workflow transition happens. Callers pass what they have observed; they do
/// not decide.
///
/// Ordering is load-bearing and is the rule that makes a failed git step survivable: a caller
/// performs every fallible external step **first**, and calls this last. A git failure then
/// leaves the task exactly where it was and the verb is simply re-runnable — which
/// [`jkb_fsm`]'s idempotence rule guarantees is a no-op once it has succeeded. The incident
/// this replaces set the status, cleared the claim, and *then* asked git to remove a worktree
/// that git refused to remove.
///
/// # Errors
/// Returns an error if a write fails. A refusal is **not** an error: it comes back as
/// [`Outcome::Refused`]/[`Outcome::Undefined`], which the caller renders.
pub fn perform(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    facts: &TaskFacts,
    event: TaskEvent,
    labels: &Labels,
) -> Result<TaskOutcome> {
    perform_via(conn, meta, task, facts, event, labels, None)
}

/// [`perform`], for a landing a session's grant admitted: `via` is recorded on the workflow's
/// `landed` row ([`crate::workflow::store::follow_landing`]). The caller decided the grant applies,
/// as it asked who may land.
///
/// # Errors
/// As [`perform`].
pub fn perform_via(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    facts: &TaskFacts,
    event: TaskEvent,
    labels: &Labels,
    via: Option<&crate::workflow::store::Via>,
) -> Result<TaskOutcome> {
    let outcome = lifecycle::apply(facts, event);
    if let Outcome::Moved {
        from, to, effects, ..
    } = &outcome
    {
        apply_effects(conn, meta, task, effects)?;
        record(conn, meta, task, event, Some(*from), *to, facts, labels)?;
        // A landing parks the workflow in this transaction: one left behind at `landable` never
        // parked, and a landed task was landed again (review round 4).
        if *to == TaskStatus::Done && matches!(event, TaskEvent::Land | TaskEvent::ObservedLanded) {
            crate::workflow::store::follow_landing(conn, meta, task, via)?;
        }
        // A finished task's still-open review findings leave its plan step for the repo's Inbox:
        // here, because every way a task finishes comes through this function. Only on arriving
        // at a terminal status, so a re-run (a terminal self-loop) never re-shelves a finding
        // someone moved back since.
        if to.is_terminal() && !from.is_terminal() {
            crate::reviews::shelve_open_findings(conn, meta, task)?;
        }
    }
    Ok(outcome)
}

/// Apply a plan. All of it, in the caller's transaction, or none of it.
///
/// Not public: a plan comes from [`perform`], because a caller able to apply effects it chose
/// itself is a caller able to apply half a transition — which is the defect the plan being one
/// value exists to prevent.
fn apply_effects(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    effects: &[TaskEffect],
) -> Result<()> {
    for effect in effects {
        match effect {
            TaskEffect::SetStatus(status) => write_status(conn, meta, task, *status)?,
            TaskEffect::Claim(owner) => {
                // `claim::claim` is a compare-and-swap that sets `status = 'in_progress'` in the
                // same statement, so there is never a claimed-but-`open` window (D27.1). That is
                // why a `Start` plan is `[Claim]` alone rather than `[SetStatus, Claim]`:
                // claiming *is* starting, and spelling it twice would write the column twice and
                // invite the two to disagree.
                if !claim::claim(conn, meta, task, &owner.as_str())? {
                    return Err(Error::Types(TypeError::Validation(format!(
                        "task {task} was claimed by somebody else between the check and the write"
                    ))));
                }
            }
            TaskEffect::ReleaseClaim => {
                claim::clear(conn, meta, task)?;
            }
            TaskEffect::ReclaimFrom(owner) => {
                // A compare-and-set on the owner that was judged: the probe ran outside this
                // transaction, so between reading the holder and clearing it somebody else can
                // legitimately have claimed the task. Discarding a claim nobody examined is how
                // a live session's hold gets dropped by a scan that never looked at it.
                claim::reclaim(conn, meta, task, &owner.as_str())?;
            }
        }
    }
    Ok(())
}

/// Write `items.status`, changelogged.
///
/// The claim release that a terminal status entails is **not** here — it is a [`TaskEffect`],
/// so it travels with the plan. It used to be a hidden tail on this function, which meant a
/// second writer of the column silently did not do it.
fn write_status(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    status: TaskStatus,
) -> Result<()> {
    let before: Option<String> = conn
        .prepare_cached("SELECT status FROM items WHERE id = ?1")?
        .query_row([task.get()], |row| row.get::<_, Option<String>>(0))
        .optional()?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("task {task}"))))?;
    conn.prepare_cached(
        "UPDATE items SET status = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1",
    )?
    .execute(params![task.get(), status.as_str()])?;
    crate::changelog::append(
        conn,
        meta,
        crate::changelog::Op::Update,
        crate::changelog::Entity::ITEMS,
        &task.get().to_string(),
        Some(&json!({ "status": before })),
        Some(&json!({ "status": status.as_str() })),
    )?;
    Ok(())
}

/// Append one row to the history.
#[allow(clippy::too_many_arguments)]
fn record(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    event: TaskEvent,
    from: Option<TaskStatus>,
    to: TaskStatus,
    facts: &TaskFacts,
    labels: &Labels,
) -> Result<()> {
    use jkb_fsm::Event as _;
    conn.prepare_cached(
        "INSERT INTO task_transitions
             (txn_id, item_id, at, event, from_status, to_status,
              agent_id, branch, onto, ref_commit, pr_number, evidence, gate, post, gate_secs,
              gate_tier, check_run)
         VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                 ?12, ?13, ?14, ?15, ?16)",
    )?
    .execute(params![
        meta.txn_id,
        task.get(),
        event.name(),
        from.map(TaskStatus::as_str),
        to.as_str(),
        facts.actor.as_ref().map(AgentId::as_str),
        labels.branch,
        labels.onto,
        labels.ref_commit,
        labels.pr_number,
        evidence(facts),
        labels.legacy_gate(),
        labels.post,
        labels.gate_secs.map(|s| i64::try_from(s).unwrap_or(i64::MAX)),
        labels.gate.map(jkb_types::Gate::as_str),
        labels.check_run,
    ])?;
    Ok(())
}

/// The facts a guard fired on, as JSON.
///
/// Only the three-valued observations and the identities — not the whole struct — because the
/// point is to answer *why* this moved (or did not), and a field nothing reads is noise in a
/// record a person is meant to read.
fn evidence(facts: &TaskFacts) -> String {
    evidence_value(facts).to_string()
}

fn evidence_value(facts: &TaskFacts) -> serde_json::Value {
    json!({
        "owner_alive": facts.owner_alive.as_str(),
        "claimant": facts.claimant.as_ref().map(AgentId::as_str),
        "file_backed": facts.file_backed.as_str(),
        "session_exists": facts.session_exists.as_str(),
        "work_dirty": facts.work_dirty.as_str(),
        "has_commits": facts.has_commits.as_str(),
        "target_ready": facts.target_ready.as_str(),
        "reviewed": facts.reviewed.as_str(),
        "review_clean": facts.review_clean.as_str(),
        "review_waived": facts.review_waived.as_str(),
        "open_subtasks": facts.open_subtasks.as_str(),
        "landed_elsewhere": facts.landed_elsewhere.as_str(),
    })
}

/// A task's history, oldest first.
///
/// # Errors
/// Returns a database error if the query fails.
pub fn history(conn: &Connection, task: ItemId) -> Result<Vec<TransitionRow>> {
    let rows = conn
        .prepare_cached(
            "SELECT id, txn_id, at, event, from_status, to_status, agent_id,
                    branch, onto, ref_commit, pr_number, evidence, coalesce(gate_tier, gate),
                    post, gate_secs, check_run
               FROM task_transitions WHERE item_id = ?1 ORDER BY id",
        )?
        .query_map([task.get()], |row| {
            Ok(TransitionRow {
                id: row.get(0)?,
                txn_id: row.get(1)?,
                at: row.get(2)?,
                event: row.get(3)?,
                from_status: row.get(4)?,
                to_status: row.get(5)?,
                agent_id: row
                    .get::<_, Option<String>>(6)?
                    .as_deref()
                    .map(AgentId::parse),
                labels: Labels {
                    branch: row.get(7)?,
                    onto: row.get(8)?,
                    ref_commit: row.get(9)?,
                    pr_number: row.get(10)?,
                    gate: row
                        .get::<_, Option<String>>(12)?
                        .as_deref()
                        .and_then(jkb_types::Gate::parse),
                    post: row.get(13)?,
                    gate_secs: row
                        .get::<_, Option<i64>>(14)?
                        .and_then(|s| u64::try_from(s).ok()),
                    check_run: row.get(15)?,
                },
                evidence: row.get(11)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The most recent transition that recorded a branch, if any.
///
/// The replacement for "look this branch up in `branch_records`", turned the right way round: a
/// reader asks about a **task** — which it always has — and gets back what that task's work was
/// last recorded as being on. A branch name that has since changed hands cannot make an older
/// row describe newer work, because nothing is keyed by it.
///
/// A [`no_pull_request`] row is **not** one: its `branch` label names the branch a question was
/// asked about, not where the work is, and letting it answer here would let an answer about an old
/// branch — or any branch a caller names — become the task's branch.
///
/// # Errors
/// Returns a database error if the query fails.
pub fn latest_with_branch(conn: &Connection, task: ItemId) -> Result<Option<TransitionRow>> {
    Ok(history(conn, task)?
        .into_iter()
        .rev()
        .find(|r| r.labels.branch.is_some() && r.event != NO_PULL_REQUEST))
}

/// The branch this task's work lands on, as most recently recorded.
///
/// The replacement for `branch_records.land_target`. It is a **label on the moment somebody
/// said so**, not a property kept in agreement with git: two tasks that were told different
/// targets are two rows with timestamps, resolved by recency and visible in `jkb task why`,
/// rather than one row silently keeping whichever wrote last.
///
/// **A row whose transaction was undone does not answer.** The history keeps it (`V015`: it did
/// happen, and the undo is in the changelog), but where work lands is a present-tense question, and
/// `jkb undo` of the write that named a target — [`set_land_target`], or a `jkb task start --onto` —
/// must take the target back with it. The undo marker is matched by the row's `txn_id`, the
/// column kept for exactly this lining-up.
///
/// # Errors
/// Returns a database error if the query fails.
pub fn land_target(conn: &Connection, task: ItemId) -> Result<Option<String>> {
    use jkb_fsm::Event as _;
    let abandoned = TaskEvent::Abandon.name();
    let cleared = CLEAR_TARGET;
    let undone = undone_txns(conn, task)?;
    let mut out = None;
    for row in history(conn, task)?.into_iter().rev() {
        if undone.contains(&row.txn_id) {
            continue;
        }
        // An abandon **ends** the answer. Where work lands is a property of the session that was
        // doing it, so a task put back on the shelf lands nowhere until somebody picks it up
        // again — and a staging branch is spent when nothing is landing on it, so leaving a
        // stale target kept an abandoned task rendering as live work on a batch long after it
        // was dropped (design D36.3). Re-working the task records a fresh target and recovers.
        if row.event == abandoned || row.event == cleared {
            break;
        }
        if let Some(onto) = row.labels.onto {
            out = Some(onto);
            break;
        }
    }
    Ok(out)
}

/// [`land_target`] for each of `tasks`, in one statement over `idx_task_transitions_item`: each
/// task's newest row that is an abandon or records a destination, answered as no target for an
/// abandon (its rule, which ends the answer) and its `onto` otherwise. A task with none is absent.
/// `batched_hold_facts_match_the_per_task_reads` holds it to [`land_target`].
///
/// # Errors
/// Returns a database error if the query fails.
pub fn land_target_many(
    conn: &Connection,
    tasks: &[ItemId],
) -> Result<std::collections::HashMap<ItemId, String>> {
    use jkb_fsm::Event as _;
    if tasks.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows = conn
        .prepare_cached(&land_target_many_sql())?
        .query_map(
            params![
                crate::sql::json_ids(tasks.iter().map(|t| t.get())),
                TaskEvent::Abandon.name(),
                CLEAR_TARGET
            ],
            |r| Ok((ItemId::new(r.get(0)?), r.get::<_, Option<String>>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, onto)| onto.map(|o| (id, o)))
        .collect())
}

/// [`land_target_many`]'s statement: `?1` the task ids as a JSON array, `?2` the abandon event, `?3`
/// [`CLEAR_TARGET`].
///
/// `SQLite` takes a bare column of a `max()` aggregate from the row holding the maximum. A row whose
/// transaction was undone does not answer ([`land_target`]); `session.summary` runs this on every
/// read, so the undone test must stay an index lookup (`undo::undone_sql`).
pub(crate) fn land_target_many_sql() -> String {
    format!(
        "SELECT t.item_id, CASE WHEN t.event IN (?2, ?3) THEN NULL ELSE t.onto END, max(t.id)
           FROM task_transitions t
          WHERE t.item_id IN (SELECT value FROM json_each(?1))
            AND (t.event IN (?2, ?3) OR t.onto IS NOT NULL)
            AND NOT {}
          GROUP BY t.item_id",
        // Qualified: `changelog` has a `txn_id` of its own, which a bare name inside the
        // subquery would mean.
        crate::undo::undone_sql("t.txn_id")
    )
}

/// [`undone_txns`]'s statement: `?1` the task id.
pub(crate) fn undone_txns_sql() -> String {
    format!(
        "SELECT DISTINCT t.txn_id FROM task_transitions t WHERE t.item_id = ?1 AND {}",
        crate::undo::undone_sql("t.txn_id")
    )
}

/// The transactions among `task`'s history rows that have since been undone.
fn undone_txns(conn: &Connection, task: ItemId) -> Result<std::collections::HashSet<String>> {
    let rows = conn
        .prepare_cached(&undone_txns_sql())?
        .query_map([task.get()], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Record `onto` as where `task`'s work lands: the operator's pick of a land target, written as
/// the same bookkeeping `note` `jkb task start --onto` writes, so [`land_target`] and every reader
/// of it (`task.staging`, `jkb staging ls`, `jkb task land`, `staging.land`'s admission) read it
/// with no change. It changes no status and no claim. Answers the target recorded before, `None`
/// when there was none.
///
/// **Undoable.** The history is not changelogged (`V015`), so the write also logs the task's
/// `updated_at` — the task was changed — which gives `jkb undo` a transaction to revert; once it
/// is reverted, [`land_target`] skips this row by its `txn_id`, and the earlier target answers
/// again.
///
/// Whether `onto` may be a land target at all (a trunk, a protected branch, a session branch) is
/// the op's to refuse, which knows the repository; refused here: a malformed name, and a finished
/// task, whose work lands nowhere now.
///
/// # Errors
/// [`TypeError::Validation`] for a malformed ref or a finished task; [`TypeError::NotFound`] for no
/// such item; a database error.
pub fn set_land_target(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    onto: &str,
) -> Result<Option<String>> {
    crate::location::valid_ref(onto)?;
    let facts = crate::task::observe(&crate::Conn::of(conn, meta), task)?;
    if facts.status.is_terminal() {
        return Err(TypeError::Validation(format!(
            "task {task} is {}: a finished task's work lands nowhere, so it takes no land target",
            facts.status.as_str()
        ))
        .into());
    }
    let previous = land_target(conn, task)?;
    let before: String = conn
        .prepare_cached("SELECT updated_at FROM items WHERE id = ?1")?
        .query_row([task.get()], |r| r.get(0))
        .optional()?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {task}"))))?;
    let after: String = conn
        .prepare_cached(
            "UPDATE items SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE id = ?1 RETURNING updated_at",
        )?
        .query_row([task.get()], |r| r.get(0))?;
    crate::changelog::append(
        conn,
        meta,
        crate::changelog::Op::Update,
        crate::changelog::Entity::ITEMS,
        &task.get().to_string(),
        Some(&json!({ "updated_at": before })),
        Some(&json!({ "updated_at": after })),
    )?;
    let labels = Labels {
        onto: Some(onto.to_owned()),
        ..Labels::default()
    };
    note(conn, meta, task, &facts, &labels)?;
    Ok(previous)
}

/// The event of [`clear_land_target`]'s row: like an abandon, it ends [`land_target`]'s answer, so the
/// task lands nowhere until a new target is recorded.
pub const CLEAR_TARGET: &str = "clear_target";

/// Record that `task`'s work lands **nowhere** now: the inverse of [`set_land_target`], written as a
/// bookkeeping row of its own event ([`CLEAR_TARGET`]) that ends [`land_target`]'s answer the way an
/// abandon does. What `staging.retire` writes for a task on a branch that shares no history with
/// trunk, where no landing can go. It changes no status and no claim. Answers the target recorded
/// before, `None` when there was none (and then writes nothing).
///
/// **Undoable**, as [`set_land_target`] is: it logs the task's `updated_at`, and once that
/// transaction is reverted [`land_target`] skips this row by its `txn_id`, so the earlier target
/// answers again.
///
/// # Errors
/// [`TypeError::NotFound`] for no such item; a database error.
pub fn clear_land_target(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
) -> Result<Option<String>> {
    let Some(previous) = land_target(conn, task)? else {
        return Ok(None);
    };
    let facts = crate::task::observe(&crate::Conn::of(conn, meta), task)?;
    let before: String = conn
        .prepare_cached("SELECT updated_at FROM items WHERE id = ?1")?
        .query_row([task.get()], |r| r.get(0))
        .optional()?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {task}"))))?;
    let after: String = conn
        .prepare_cached(
            "UPDATE items SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE id = ?1 RETURNING updated_at",
        )?
        .query_row([task.get()], |r| r.get(0))?;
    crate::changelog::append(
        conn,
        meta,
        crate::changelog::Op::Update,
        crate::changelog::Entity::ITEMS,
        &task.get().to_string(),
        Some(&json!({ "updated_at": before })),
        Some(&json!({ "updated_at": after })),
    )?;
    append(
        conn,
        meta,
        task,
        &facts,
        CLEAR_TARGET,
        &Labels::default(),
        false,
    )?;
    Ok(Some(previous))
}

/// The newest pull request each of `tasks`' histories records ([`TransitionRow`]'s `pr_number`, on
/// its newest row that has one), in one statement over `idx_task_transitions_item`. A task whose
/// history records none is absent, and so is one whose newest unretired row records none: a number
/// recorded at or before the task's forge epoch ([`crate::repo_forge::pr_epoch`]) names an earlier
/// repository's pull request, and a session after the move is never about it.
///
/// # Errors
/// Returns a database error if the query fails.
pub fn newest_pr_many(
    conn: &Connection,
    tasks: &[ItemId],
) -> Result<std::collections::HashMap<ItemId, i64>> {
    if tasks.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let ids = crate::sql::json_ids(tasks.iter().map(|t| t.get()));
    let standing = crate::repo_forge::standing_epochs(conn)?;
    // A database that never moved a repository has no epoch: the one grouped read.
    if standing.is_empty() {
        return Ok(conn
            .prepare_cached(
                "SELECT item_id, pr_number, max(id) FROM task_transitions
                  WHERE item_id IN (SELECT value FROM json_each(?1)) AND pr_number IS NOT NULL
                  GROUP BY item_id",
            )?
            .query_map([ids], |r| Ok((ItemId::new(r.get(0)?), r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?);
    }
    // Otherwise each task's newest number past its own epoch.
    let rows: Vec<(ItemId, i64, i64)> = conn
        .prepare_cached(
            "SELECT item_id, id, pr_number FROM task_transitions
              WHERE item_id IN (SELECT value FROM json_each(?1)) AND pr_number IS NOT NULL
              ORDER BY id DESC",
        )?
        .query_map([ids], |r| {
            Ok((ItemId::new(r.get(0)?), r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut epochs = std::collections::HashMap::new();
    let mut out = std::collections::HashMap::new();
    for (task, id, pr) in rows {
        if out.contains_key(&task) {
            continue;
        }
        let epoch = if let Some(e) = epochs.get(&task) {
            *e
        } else {
            let e = crate::repo_forge::pr_epoch_in(conn, &standing, task)?;
            epochs.insert(task, e);
            e
        };
        if !crate::repo_forge::retires(epoch, id) {
            out.insert(task, pr);
        }
    }
    Ok(out)
}

/// Record that `jkb undo` moved a task's status, so the history stays a complete account of how
/// the task got where it is.
///
/// `undo` restores `items.status` straight from the changelog — that is what it is for — and
/// `task_transitions` is deliberately not changelogged (`V015`), so nothing here was written and
/// nothing downstream could see it. That mattered because [`resumed`] reads this log to decide
/// whether a landing still counts: undoing a close restored the task to `in_progress` and left
/// the landing looking live, so the next `git pull` closed it again. A loop `undo` could not
/// break, in the repo's own universal repair verb.
///
/// Recorded from **what was observed** — the status before the inversion and after it — rather
/// than from what the changelog entry said it would do, so an inverse that half-applied cannot
/// leave a row claiming otherwise.
///
/// # Errors
/// Returns a database error if the insert fails.
pub fn record_undo(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    from: &str,
    to: &str,
) -> Result<()> {
    // `agent_id` is left NULL, deliberately. That column holds an `AgentId` — a process, a
    // session worktree, an externally-minted id — and an undo has none of those; the nearest
    // thing to hand, `meta.actor`, is `"cli"`/`"mcp"`, which would round-trip through
    // `AgentId::parse` as `Unrecognized` and put a non-identity into a typed column. Who ran it
    // is already recorded, on the changelog entry this row's `txn_id` points at.
    conn.prepare_cached(
        "INSERT INTO task_transitions
             (txn_id, item_id, at, event, from_status, to_status)
         VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'undo', ?3, ?4)",
    )?
    .execute(params![meta.txn_id, task.get(), from, to])?;
    Ok(())
}

/// Work's part in `jkb undo`: record every task status the inversion moved ([`record_undo`]).
///
/// THE HISTORY HAS TO SEE THIS. `undo` restores `items.status` straight from the changelog, and
/// `task_transitions` is deliberately not changelogged (`V015`) — so undoing a close wrote nothing
/// there, [`resumed`] could not tell the task had gone back to work, and the next `jkb task
/// close-merged` closed it again. A loop `undo` itself could not break.
///
/// The statuses are read **before** the inversion and again after it, so what gets recorded is
/// what actually happened rather than what an entry said it would do.
pub(crate) struct StatusRestores;

/// The one [`StatusRestores`], which work's extension registers.
pub(crate) static STATUS_RESTORES: StatusRestores = StatusRestores;

impl crate::extension::UndoParticipant for StatusRestores {
    fn blocker(
        &self,
        _conn: &crate::Conn<'_>,
        _txn_id: i64,
        _entry: &crate::changelog::LogEntry,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    fn before(
        &self,
        conn: &crate::Conn<'_>,
        entries: &[crate::changelog::LogEntry],
    ) -> Result<Box<dyn std::any::Any>> {
        Ok(Box::new(task_statuses(conn, entries)?))
    }

    fn after(
        &self,
        conn: &crate::Conn<'_>,
        meta: &WriteMeta,
        _entries: &[crate::changelog::LogEntry],
        before: Box<dyn std::any::Any>,
    ) -> Result<()> {
        let before = before
            .downcast::<Vec<(i64, Option<String>)>>()
            .map_err(|_| TypeError::Validation("task statuses read as another type".to_owned()))?;
        record_status_restores(conn, meta, &before)
    }
}

/// Append a transition for every task whose status this inversion actually moved.
///
/// **Only for a task that is still there.** Inverting an insert *deletes* the item, and
/// `task_transitions.item_id` is a foreign key onto `items` — so recording the disappearance
/// fails the whole `jkb undo` on a constraint, which is how this first went in. There is nothing
/// to record anyway: the row is gone, and `ON DELETE CASCADE` has just taken its history with it.
fn record_status_restores(
    conn: &Connection,
    meta: &WriteMeta,
    before: &[(i64, Option<String>)],
) -> Result<()> {
    for (id, was) in before {
        let now = task_status(conn, *id)?;
        if now.is_some() && *was != now {
            record_undo(
                conn,
                meta,
                ItemId::new(*id),
                was.as_deref().unwrap_or_default(),
                now.as_deref().unwrap_or_default(),
            )?;
        }
    }
    Ok(())
}

/// One item's `status`, or `None` if the row is gone.
fn task_status(conn: &Connection, id: i64) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT status FROM items WHERE id = ?1")?
        .query_row([id], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten())
}

/// The current status of every **task** this transaction's `items` entries name.
///
/// Restricted to rows that are tasks now: a status is what [`record_undo`] records, and a history
/// row for a non-task item would be noise nothing reads. Unparseable ids and rows that no longer
/// exist are skipped rather than erroring — this is bookkeeping around the inversion, and it must
/// not be what makes an otherwise-good `jkb undo` fail.
fn task_statuses(
    conn: &Connection,
    entries: &[crate::changelog::LogEntry],
) -> Result<Vec<(i64, Option<String>)>> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for entry in entries {
        if entry.table != crate::changelog::Entity::ITEMS.as_str() {
            continue;
        }
        let Ok(id) = entry.entity_id.parse::<i64>() else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let is_task: bool = conn
            .prepare_cached("SELECT kind = 'task' FROM items WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?
            .unwrap_or(false);
        if is_task {
            out.push((id, task_status(conn, id)?));
        }
    }
    Ok(out)
}

/// The newest row that **put this task back to work**, or `None` if none did.
///
/// *The* statement of when evidence of a landing goes stale, and the reason it is one function:
/// a landing is proof about the past, and every caller asks a present-tense question — *has this
/// task landed?* Turning a history into a present-tense answer needs a rule for when an older row
/// stops counting, and that rule was written separately in each reader. They disagreed:
/// [`land_target`] stopped at `abandon`, the landing read stopped at nothing. So a task that landed and
/// was then deliberately reopened still read as landed, and `jkb task close-merged` — which runs
/// unattended from a `post-merge` hook, over every task at once — closed it again while somebody
/// had a live session on it.
///
/// **Asked of the status, not of a list of events.** The obvious repair was to give the landing
/// read the same stop-list its sibling has, and that is the shape that caused this: a fourth private
/// rule for a fifth reader to get wrong, and one a new event has to be remembered and added to.
/// A row already records where it moved the task, so "did anything put this back to work?" is
/// answerable from the data — an event added later is covered without anybody remembering it.
///
/// A resumption is a move **backwards through the lifecycle** — `open` → `in_progress` →
/// `needs_review` → `done` ([`TaskStatus::stage`]) — which is what *put back to work* means: the
/// task went back to a stage it had already left, so there is work to do that was not there
/// before.
///
/// It was first written as *moved out of a terminal status*. That is the same rule for the case
/// it was written against — a landed task reopened — and it misses the one that matters most:
/// **`abandon` is `in_progress -> open`**, neither side terminal. So a landing recorded while a
/// task was held by an open subtask survived the abandon that destroyed its session, and the task
/// auto-closed over live work on a branch that landing had never seen. Unattended, from the
/// `post-merge` hook, which is the worst way for it to be wrong.
///
/// Asking the *order* covers both, and covers `request_changes` and a `start` out of
/// `needs_review` for the same reason: the work is being changed, so what landed is not what is
/// in flight — and when it lands again it records a new row.
///
/// Everything else falls out with no special case. `start` from `open` moves forwards.
/// `done -land-> done`, and the row recording a landing held for an open subtask
/// (`in_progress -> in_progress`), do not move at all — which is what stops that row superseding
/// **itself** and freezing its own task for ever. A row with no `from_status`, or one this build
/// cannot parse, is not a resumption: it cannot be *shown* to have gone backwards, and a `true`
/// here retires evidence, so the unobtainable answer must not be spelled as the stronger one.
///
/// # Errors
/// Returns a database error if the history cannot be read.
pub fn resumed(conn: &Connection, task: ItemId) -> Result<Option<TransitionRow>> {
    Ok(resumption(&history(conn, task)?).cloned())
}

/// The landing that speaks for `task`'s work now: the newer of its live graft — a `land` or
/// `observed_landed` with a destination, as [`landing`] counts one — and the `observed_landed` that
/// closed it when its pull request merged (`task close-merged`: a `pr_number`, no destination), so
/// long as nothing has put it back to work since. One reader of "which landing speaks now", not
/// two: a held graft row, still live, hid a later PR merge when they were read apart (review
/// round 11).
///
/// # Errors
/// Returns a database error if the history cannot be read.
pub fn current_landing(conn: &Connection, task: ItemId) -> Result<Option<TransitionRow>> {
    use jkb_fsm::Event as _;
    let rows = history(conn, task)?;
    let grafts = [TaskEvent::Land.name(), TaskEvent::ObservedLanded.name()];
    let graft = rows
        .iter()
        .rev()
        .find(|r| grafts.contains(&r.event.as_str()) && r.labels.onto.is_some());
    let merged = rows.iter().rev().find(|r| {
        r.event == TaskEvent::ObservedLanded.name()
            && r.to_status == TaskStatus::Done.as_str()
            && r.labels.pr_number.is_some()
    });
    let back = resumption(&rows).map(|r| r.id);
    Ok([graft, merged]
        .into_iter()
        .flatten()
        .filter(|r| back.is_none_or(|b| r.id > b))
        .max_by_key(|r| r.id)
        .cloned())
}

/// [`resumed`] over rows already in hand, so a caller needing both reads the history once.
fn resumption(rows: &[TransitionRow]) -> Option<&TransitionRow> {
    rows.iter()
        .rev()
        .find(|r| TaskStatus::moved_backwards(r.from_status.as_deref(), Some(&r.to_status)))
}

/// Everything one read of a task's history says about where its work went.
///
/// A record, not a verdict: the accessors ask **different tenses** of it, and choosing between
/// them is a real decision rather than a matter of taste. [`Landing::live`] and
/// [`Landing::superseded`] are present-tense and exact complements — *does this landing still
/// speak for the work in flight* — while [`Landing::recorded`] is deliberately historical, for
/// the one question where a graft does not un-happen. Getting that choice wrong has gone both
/// ways: the present tense silently dropped a task whose session was abandoned after its work was
/// grafted, and the historical one credited a task reopened for a must-fix with a review that had
/// never seen its fix.
///
/// [`Landing::pr_number`] is not about a landing at all; it is here because it comes from the
/// same rows and was otherwise a second scan of them.
#[derive(Debug, Clone, Default)]
pub struct Landing {
    recorded: Option<TransitionRow>,
    resumed: Option<TransitionRow>,
    pr_number: Option<i64>,
    old_repository_pr: Option<i64>,
    pr_absent: Option<TransitionRow>,
}

impl Landing {
    /// The landing, if it still speaks for the work in flight.
    #[must_use]
    pub fn live(&self) -> Option<&TransitionRow> {
        match (&self.recorded, &self.resumed) {
            (Some(landing), Some(back)) if back.id > landing.id => None,
            (recorded, _) => recorded.as_ref(),
        }
    }

    /// The landing and what retired it, if one was recorded and has since been superseded.
    ///
    /// **This is context, never a verdict.** A superseded landing says the local graft is stale;
    /// it says nothing about whether the work reached its destination some other way. Treating it
    /// as an answer — returning early on it — left a task whose work was redone and merged as a
    /// pull request permanently unclosable, with a printed sentence promising it would close when
    /// the new work landed, after the new work had landed.
    #[must_use]
    pub fn superseded(&self) -> Option<(&TransitionRow, &TransitionRow)> {
        match (&self.recorded, &self.resumed) {
            (Some(landing), Some(back)) if back.id > landing.id => Some((landing, back)),
            _ => None,
        }
    }

    /// The **latest** recorded landing, spent or not — an earlier one is not kept.
    ///
    /// For the historical question — *did jkb graft this work onto that branch?* — which is what
    /// `jkb task review record` asks: a graft does not un-happen, and the reviewer read what is in
    /// the branch whatever the task did afterwards. It answers that **only for the latest
    /// landing**: a task that landed on one branch and was then re-landed on another shows only the
    /// second, so the first graft is not seen here.
    #[must_use]
    pub fn recorded(&self) -> Option<&TransitionRow> {
        self.recorded.as_ref()
    }

    /// When the task was last put back to work — see [`resumed`].
    #[must_use]
    pub fn resumed_at(&self) -> Option<&str> {
        self.resumed.as_ref().map(|r| r.at.as_str())
    }

    /// The most recently recorded pull request number, if any, **of the repository the forge
    /// serves now**: one recorded at or before the task's forge epoch
    /// ([`crate::repo_forge::pr_epoch`]) names an earlier repository's pull request, and looking it
    /// up in the new one could close the task on an unrelated merged pull request. This is what
    /// every lookup reads; [`Landing::shown_pr`] is what a display shows.
    #[must_use]
    pub fn pr_number(&self) -> Option<i64> {
        self.pr_number
    }

    /// The pull request a display shows, and whether it is an earlier repository's (recorded
    /// before a forge move, so only a record of where the work went then, never a link).
    #[must_use]
    pub fn shown_pr(&self) -> Option<(i64, bool)> {
        self.pr_number
            .map(|n| (n, false))
            .or_else(|| self.old_repository_pr.map(|n| (n, true)))
    }

    /// The latest [`no_pull_request`] answer, if one was recorded: its `branch` label is the branch
    /// asked about, its `ref_commit` the remote-tracking tip the question was asked at (`None` when
    /// the branch had none). Whether it still holds is the client's to judge, against the tip now.
    #[must_use]
    pub fn pr_absent(&self) -> Option<&TransitionRow> {
        self.pr_absent.as_ref()
    }
}

/// Everything this task's history says about where its work went, from **one** read.
///
/// One read because its three answers are read together and were being fetched separately —
/// `landing`, then `pull_request`, then `resumed` re-deriving a row the first call had already
/// found and discarded. `jkb task close-merged` runs over every non-terminal task in the repo
/// from the `post-merge` hook, so that was three full history scans per task per `git pull`,
/// serialized on the writer thread.
///
/// # Errors
/// Returns a database error if the history cannot be read.
pub fn landing(conn: &Connection, task: ItemId) -> Result<Landing> {
    use jkb_fsm::Event as _;
    let names = [TaskEvent::Land.name(), TaskEvent::ObservedLanded.name()];
    let rows = history(conn, task)?;
    let epoch = crate::repo_forge::pr_epoch(conn, task)?;
    let retired = |r: &&TransitionRow| crate::repo_forge::retires(epoch, r.id);
    Ok(Landing {
        recorded: rows
            .iter()
            .rev()
            .find(|r| names.contains(&r.event.as_str()) && r.labels.onto.is_some())
            .cloned(),
        resumed: resumption(&rows).cloned(),
        pr_number: rows
            .iter()
            .rev()
            .filter(|r| !retired(r))
            .find_map(|r| r.labels.pr_number),
        old_repository_pr: rows
            .iter()
            .rev()
            .filter(retired)
            .find_map(|r| r.labels.pr_number),
        // A "no pull request at this tip" answer before the move was about the earlier repository.
        pr_absent: rows
            .iter()
            .rev()
            .filter(|r| !retired(r))
            .find(|r| r.event == NO_PULL_REQUEST)
            .cloned(),
    })
}

/// The event name of a [`no_pull_request`] row.
pub const NO_PULL_REQUEST: &str = "no_pull_request";

/// Record that `gh` was asked for a pull request headed by `branch` and answered **none**, with
/// the remote-tracking tip of that branch the question was asked at (`None` when there was none).
///
/// A negative answer is not proof about the future: a pull request can be opened after it. It is
/// recorded so that `close-merged`, which the `post-merge` hook runs over every unfinished task on
/// every `git pull`, does not ask GitHub the same question again while nothing it depends on has
/// moved. What it depends on is the branch **as GitHub can see it** — a pull request is opened
/// from a pushed branch, and a push moves (or creates) the remote-tracking ref, while a merge that
/// deletes the remote branch removes it on the next pruning fetch — so the tip is the key, and a
/// different tip, or a different branch, is a question not yet asked.
///
/// Like [`note`], it changes no state and has no guard; its own event name is what lets
/// [`Landing::pr_absent`] find it without mistaking a branch being written down for an answer.
///
/// # Errors
/// Returns a database error if the write fails.
pub fn no_pull_request(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    facts: &TaskFacts,
    branch: &str,
    remote_head: Option<&str>,
) -> Result<()> {
    let labels = Labels {
        branch: Some(branch.to_owned()),
        ref_commit: remote_head.map(str::to_owned),
        ..Labels::default()
    };
    append(conn, meta, task, facts, NO_PULL_REQUEST, &labels, false)
}

/// Append a fact to a task's history without moving it.
///
/// For something that *happened* but is not a transition — most importantly, learning which
/// pull request carries this work. The alternative was a self-loop event per state carrying no
/// effects, which would put five rows of noise in the table and five edges in the diagram to
/// record one label; a note changes no state and has no guard, so modelling it as a transition
/// would be describing it wrongly to make it fit.
///
/// The `event` column holds `note` for these, so a reader can tell them from transitions.
///
/// # Errors
/// Returns a database error if the write fails.
pub fn note(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    facts: &TaskFacts,
    labels: &Labels,
) -> Result<()> {
    append(conn, meta, task, facts, "note", labels, false)
}

/// An event that **happened and did not move the task**, recorded under its own name.
///
/// The distinction from [`note`] is what a reader can do with the row. A `note` is bookkeeping —
/// a branch and target being written down, a pull request number arriving — and asserts nothing
/// about the world. This says the event was really observed; the task simply did not move,
/// because a guard about the *task* denied while the fact about the *work* stood.
///
/// The merge queue is the case: it grafts a whole branch, and a task on it that still has open
/// subtasks must not close (D34.4). Recording that as a `note` lost it — [`landing`] matches on
/// the event name, and no reader could tell that row from `jkb task start --onto` writing down
/// where work is going to land. So the task was held, the subtask finished, and nothing ever
/// re-ran the verb: `close-merged` then asked GitHub for a pull request that never existed,
/// because the queue grafts locally. Held for ever, which is the shape D48 exists to end.
///
/// It takes the machine's `outcome` — what [`perform`] returned for these `facts` — rather than an
/// event, so it can only record an event the machine was asked and refused on a guard. Any other
/// outcome records nothing and returns `false`: a [`Outcome::Moved`] was recorded by [`perform`]
/// already, an [`Outcome::Idempotent`] did not happen again, and an [`Outcome::Undefined`] is an
/// event the machine has no edge for from this state (an abandoned task keeps `branch=`, and must
/// not be revived by a landing of it).
///
/// # Errors
/// Returns a database error if the insert fails.
pub fn observed(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    facts: &TaskFacts,
    outcome: &TaskOutcome,
    labels: &Labels,
) -> Result<bool> {
    use jkb_fsm::Event as _;
    let Outcome::Refused { event, .. } = outcome else {
        return Ok(false);
    };
    append(conn, meta, task, facts, event.name(), labels, true)?;
    Ok(true)
}

/// One row, `from_status == to_status`, under whatever name the caller gives the event. A `refused`
/// row's evidence says so (`"refused": true`): it carries a real event's name, and a declared
/// self-loop of that event (`done --observed_landed--> done`) writes the same states when it moves,
/// so the mark is the only way a reader — the timeline's count of moves — tells the two apart.
#[allow(clippy::too_many_arguments)]
fn append(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    facts: &TaskFacts,
    event: &str,
    labels: &Labels,
    refused: bool,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO task_transitions
             (txn_id, item_id, at, event, from_status, to_status,
              agent_id, branch, onto, ref_commit, pr_number, evidence, gate, post, gate_secs,
              gate_tier, check_run)
         VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?3, ?4, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                 ?11, ?12, ?13, ?14, ?15)",
    )?
    .execute(params![
        meta.txn_id,
        task.get(),
        event,
        facts.status.as_str(),
        facts.actor.as_ref().map(AgentId::as_str),
        labels.branch,
        labels.onto,
        labels.ref_commit,
        labels.pr_number,
        if refused {
            refused_evidence(facts)
        } else {
            evidence(facts)
        },
        labels.legacy_gate(),
        labels.post,
        labels
            .gate_secs
            .map(|s| i64::try_from(s).unwrap_or(i64::MAX)),
        labels.gate.map(jkb_types::Gate::as_str),
        labels.check_run,
    ])?;
    Ok(())
}

/// [`evidence`], marked as a guard's refusal.
fn refused_evidence(facts: &TaskFacts) -> String {
    let mut value = evidence_value(facts);
    if let Some(map) = value.as_object_mut() {
        map.insert("refused".to_owned(), json!(true));
    }
    value.to_string()
}

/// Free every claim whose owner is **proven** gone, one lifecycle transition each — a test helper
/// over [`reclaim_judged`], which the crash-recovery net (`jkb_api::claims::reclaim`) calls with the
/// owners its client probed.
///
/// The probe answers a [`Fact`], and only [`Fact::No`] reclaims. An owner whose liveness cannot
/// be established — an externally-minted `agent:` id, or a `claimant_id` in a shape this binary
/// cannot read — comes back in `unverifiable` instead. That is a behaviour change and a
/// deliberate one: the old predicate returned `bool` and treated an unreadable owner as
/// reclaimable, which silently frees a live agent's task. Reporting it costs one command
/// (`jkb task release <uid> --owner <owner>`, once you know that owner is gone); reclaiming it
/// wrongly costs the work.
///
/// Liveness is evaluated here **inside the write transaction**; each distinct owner is probed at
/// most once; owners in `keep` are alive by
/// fiat and never probed, so a live coordinator passing its own id never reclaims its own work.
///
/// # Errors
/// Returns a database error if a query fails.
#[cfg(test)]
pub(crate) fn reclaim_dead(
    conn: &Connection,
    meta: &WriteMeta,
    keep: &[String],
    probe: impl Fn(&str) -> Fact,
) -> Result<Reclaimed> {
    let mut alive: std::collections::HashMap<String, Fact> = std::collections::HashMap::new();
    reclaim_judged(conn, meta, |c| {
        *alive.entry(c.owner.clone()).or_insert_with(|| {
            if keep.iter().any(|o| o == &c.owner) {
                Fact::Yes
            } else {
                probe(&c.owner)
            }
        })
    })
}

/// Free every held claim `judge` answers [`Fact::No`] for, through the lifecycle's
/// `ObservedOwnerGone`, and report the ones it answers [`Fact::Unknown`] for — `reclaim_dead`
/// with the judgement handed in per claim, for a caller whose answer depends on the task as well as
/// its owner (`jkb-api`'s `task.reclaim`, which leaves alone a task its client may not write).
///
/// The claim set is read inside the transaction, so a claim released meanwhile is not touched.
///
/// # Errors
/// Returns a database error if a query fails.
pub fn reclaim_judged(
    conn: &Connection,
    meta: &WriteMeta,
    mut judge: impl FnMut(&claim::ClaimInfo) -> Fact,
) -> Result<Reclaimed> {
    let mut out = Reclaimed::default();
    for c in claim::claimed(conn)? {
        match judge(&c) {
            Fact::No => {
                let facts = TaskFacts {
                    claimant: Some(AgentId::parse(&c.owner)),
                    owner_alive: Fact::No,
                    ..crate::task::observe(&crate::Conn::of(conn, meta), c.id)?
                };
                let outcome = perform(
                    conn,
                    meta,
                    c.id,
                    &facts,
                    TaskEvent::ObservedOwnerGone,
                    &Labels::default(),
                )?;
                if outcome.moved() {
                    out.cleared.push(c);
                }
            }
            Fact::Unknown => out.unverifiable.push(c),
            Fact::Yes => {}
        }
    }
    Ok(out)
}

/// What a reclaim scan found.
#[derive(Debug, Default)]
pub struct Reclaimed {
    /// Claims whose owner was proven gone, now freed.
    pub cleared: Vec<claim::ClaimInfo>,
    /// Claims held by an owner whose liveness could not be established. **Not** freed.
    pub unverifiable: Vec<claim::ClaimInfo>,
}

#[cfg(test)]
mod tests {
    use super::{
        history, landing, latest_with_branch, no_pull_request, note, observed, perform,
        reclaim_dead, Labels, Landing, TransitionRow,
    };
    use crate::lifecycle::{self, TaskEvent, TaskFacts};
    use crate::task::{create, NewTask};
    use crate::Db;
    use jkb_fsm::{Fact, Outcome};
    use jkb_types::{AgentId, TaskStatus};

    fn db() -> Db {
        Db::open_in_memory().expect("open")
    }

    fn a_task(db: &Db) -> jkb_types::ItemId {
        db.write_txn("test", |conn, meta| {
            create(
                conn,
                meta,
                &NewTask::new("task:t", "T", crate::task::Under::inbox_of("t")),
            )
        })
        .expect("create")
    }

    /// `write_txn` takes a `'static` closure, so everything a transition needs is moved in.
    fn do_perform(
        db: &Db,
        id: jkb_types::ItemId,
        facts: TaskFacts,
        event: TaskEvent,
        labels: Labels,
    ) -> super::TaskOutcome {
        db.write_txn("test", move |conn, meta| {
            perform(conn, meta, id, &facts, event, &labels)
        })
        .expect("perform")
    }

    fn status_and_claim(db: &Db, id: jkb_types::ItemId) -> (String, Option<String>) {
        db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT status, claimant_id FROM items WHERE id = ?1",
                [id.get()],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )?)
        })
        .expect("read")
    }

    #[test]
    fn a_move_writes_its_whole_plan_and_one_history_row() {
        let db = db();
        let id = a_task(&db);
        let owner = AgentId::agent("a");
        let facts = TaskFacts {
            status: TaskStatus::Open,
            actor: Some(owner.clone()),
            ..TaskFacts::default()
        };
        let out = do_perform(&db, id, facts, TaskEvent::Start, Labels::default());
        assert!(matches!(out, Outcome::Moved { .. }));

        let (status, claimant) = status_and_claim(&db, id);
        assert_eq!(status, "in_progress");
        assert_eq!(claimant.as_deref(), Some("agent:a"));

        let rows = db.read(move |conn| history(conn, id)).expect("history");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].event, "start");
        assert_eq!(rows[0].from_status.as_deref(), Some("open"));
        assert_eq!(rows[0].to_status, "in_progress");
        assert_eq!(rows[0].agent_id.as_ref(), Some(&owner));
    }

    /// A refusal is not an error, writes nothing, and appends no history: the log records what
    /// happened, and nothing happened.
    #[test]
    fn a_refusal_writes_nothing() {
        let db = db();
        let id = a_task(&db);
        let facts = TaskFacts {
            status: TaskStatus::Open,
            actor: Some(AgentId::agent("b")),
            claimant: Some(AgentId::agent("a")),
            owner_alive: Fact::Yes,
            ..TaskFacts::default()
        };
        let out = do_perform(&db, id, facts, TaskEvent::Start, Labels::default());
        assert!(out.refusal().is_some());
        let rows = db.read(move |conn| history(conn, id)).expect("history");
        assert!(rows.is_empty());
    }

    /// Landing writes the status **and** releases the claim, from one plan.
    #[test]
    fn landing_settles_status_and_claim_together() {
        let db = db();
        let id = a_task(&db);
        let owner = AgentId::agent("a");
        let start = TaskFacts {
            status: TaskStatus::Open,
            actor: Some(owner.clone()),
            ..TaskFacts::default()
        };
        do_perform(&db, id, start, TaskEvent::Start, Labels::default());

        let landing = TaskFacts {
            status: TaskStatus::InProgress,
            actor: Some(owner.clone()),
            claimant: Some(owner),
            owner_alive: Fact::Yes,
            session_exists: Fact::Yes,
            work_dirty: Fact::No,
            has_commits: Fact::Yes,
            target_ready: Fact::Yes,
            reviewed: Fact::Yes,
            review_clean: Fact::Yes,
            open_subtasks: Fact::No,
            ..TaskFacts::default()
        };
        let labels = Labels {
            branch: Some("task/t".into()),
            onto: Some("batch".into()),
            ..Labels::default()
        };
        let out = do_perform(&db, id, landing, TaskEvent::Land, labels);
        assert!(out.refusal().is_none(), "{:?}", out.refusal());

        let (status, claimant) = status_and_claim(&db, id);
        assert_eq!(status, "done");
        assert_eq!(claimant, None, "a settled task holds no claim");

        let rows = db.read(move |conn| history(conn, id)).expect("history");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].event, "land");
        assert_eq!(rows[1].labels.branch.as_deref(), Some("task/t"));
        assert_eq!(rows[1].labels.onto.as_deref(), Some("batch"));
        // The history says *why*, not only *what*.
        assert!(rows[1]
            .evidence
            .as_deref()
            .unwrap()
            .contains("\"reviewed\":\"yes\""));
    }

    // ---- the crash-recovery net, moved here with the reclaim (design S3.2) ----

    use crate::claim::claim;
    use crate::query::Scope;
    use crate::task::ready;

    fn make_task(db: &Db, uid: &str) -> jkb_types::ItemId {
        let uid = uid.to_owned();
        db.write_txn("t", move |conn, meta| {
            create(
                conn,
                meta,
                &NewTask::new(uid, "T", crate::task::Under::inbox_of("t")),
            )
        })
        .expect("create")
    }

    fn claimant_of(db: &Db, id: jkb_types::ItemId) -> Option<String> {
        db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT claimant_id FROM items WHERE id = ?1",
                [id.get()],
                |r| r.get(0),
            )?)
        })
        .expect("read")
    }

    fn status_of(db: &Db, id: jkb_types::ItemId) -> String {
        db.read(move |conn| {
            Ok(
                conn.query_row("SELECT status FROM items WHERE id = ?1", [id.get()], |r| {
                    r.get(0)
                })?,
            )
        })
        .expect("read")
    }

    #[test]
    fn reclaim_clears_dead_owners_and_keeps_live_ones() {
        let db = Db::open_in_memory().unwrap();
        let live = make_task(&db, "task:live");
        let dead = make_task(&db, "task:dead");
        db.write_txn("t", move |conn, meta| {
            claim(conn, meta, live, "host:live")?;
            claim(conn, meta, dead, "host:dead")?;
            Ok(())
        })
        .unwrap();

        // Only host:live is verified alive. The dead owner's claim is cleared; the live
        // owner's claim is preserved; status is never written by reclaim.
        let reclaimed = db
            .write_txn("t", move |conn, meta| {
                reclaim_dead(conn, meta, &["host:live".to_owned()], |_| Fact::No)
            })
            .unwrap();
        assert_eq!(reclaimed.cleared.len(), 1);
        assert_eq!(reclaimed.cleared[0].owner, "host:dead");
        assert_eq!(claimant_of(&db, live).as_deref(), Some("host:live"));
        assert_eq!(claimant_of(&db, dead), None);
        assert_eq!(status_of(&db, live), "in_progress");
        assert_eq!(status_of(&db, dead), "in_progress"); // reclaim never touched status
    }

    #[test]
    fn reclaim_keeps_owners_the_predicate_reports_alive_and_probes_each_once() {
        use std::sync::{Arc, Mutex};
        let db = Db::open_in_memory().unwrap();
        let a = make_task(&db, "task:a");
        let b = make_task(&db, "task:b");
        let c = make_task(&db, "task:c");
        // a and b share owner host:live; c is held by host:dead.
        db.write_txn("t", move |conn, meta| {
            claim(conn, meta, a, "host:live")?;
            claim(conn, meta, b, "host:live")?;
            claim(conn, meta, c, "host:dead")?;
            Ok(())
        })
        .unwrap();

        // The predicate reports host:live alive, host:dead not. Record every probe to
        // prove each *distinct* owner is checked at most once (two tasks, one owner).
        let probed = Arc::new(Mutex::new(Vec::<String>::new()));
        let probed2 = Arc::clone(&probed);
        let reclaimed = db
            .write_txn("t", move |conn, meta| {
                reclaim_dead(conn, meta, &[], |o| {
                    probed2.lock().unwrap().push(o.to_owned());
                    Fact::from(o == "host:live")
                })
            })
            .unwrap();

        assert_eq!(reclaimed.cleared.len(), 1);
        assert_eq!(reclaimed.cleared[0].owner, "host:dead");
        assert_eq!(claimant_of(&db, a).as_deref(), Some("host:live"));
        assert_eq!(claimant_of(&db, b).as_deref(), Some("host:live"));
        assert_eq!(claimant_of(&db, c), None);
        let mut seen = probed.lock().unwrap().clone();
        seen.sort();
        assert_eq!(seen, vec!["host:dead".to_owned(), "host:live".to_owned()]);
    }

    /// The behaviour change S3.2 argues for: an owner whose liveness cannot be established
    /// keeps its claim, and is **reported** rather than freed. Reclaiming on an unestablished
    /// answer silently frees a live agent's task; reporting it costs one command.
    #[test]
    fn an_unverifiable_owner_keeps_its_claim_and_is_reported() {
        let db = db();
        let id = make_task(&db, "task:opaque");
        db.write_txn("t", move |conn, meta| {
            claim(conn, meta, id, "agent:01JBX7Q4")
        })
        .unwrap();

        let found = db
            .write_txn("t", |conn, meta| {
                reclaim_dead(conn, meta, &[], |_| Fact::Unknown)
            })
            .unwrap();
        assert!(found.cleared.is_empty(), "nothing was proven gone");
        assert_eq!(found.unverifiable.len(), 1);
        assert_eq!(found.unverifiable[0].owner, "agent:01JBX7Q4");
        assert_eq!(claimant_of(&db, id).as_deref(), Some("agent:01JBX7Q4"));
        // ...and the frontier still excludes it, so it is held rather than quietly handed out.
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
    }

    /// A reclaim appends to the task's history, so `jkb task why` can say the claim was taken
    /// away and on what evidence — which the old side-door write could not.
    #[test]
    fn a_reclaim_is_recorded_in_the_history() {
        let db = db();
        let id = make_task(&db, "task:crashed");
        db.write_txn("t", move |conn, meta| {
            claim(conn, meta, id, "host:4294967290")
        })
        .unwrap();
        db.write_txn("t", |conn, meta| {
            reclaim_dead(conn, meta, &[], |_| Fact::No)
        })
        .unwrap();
        let rows = db.read(move |conn| history(conn, id)).expect("history");
        assert_eq!(
            rows.last().map(|r| r.event.as_str()),
            Some("observed_owner_gone")
        );
        assert_eq!(
            rows.last().unwrap().to_status,
            "in_progress",
            "status untouched"
        );
        assert_eq!(claimant_of(&db, id), None);
        assert_eq!(status_of(&db, id), "in_progress");
    }

    /// `live` and `superseded` are two spellings of one match and must stay exact complements;
    /// `recorded` is deliberately neither. Pure functions over two `Option`s, so this needs no
    /// database — and it is the guard the rule has been missing while being got wrong twice, once
    /// in each direction.
    #[test]
    fn the_landing_accessors_partition_the_recorded_landing() {
        fn row(id: i64) -> TransitionRow {
            TransitionRow {
                id,
                txn_id: String::new(),
                at: String::new(),
                event: "land".to_owned(),
                from_status: None,
                to_status: "done".to_owned(),
                agent_id: None,
                labels: Labels::default(),
                evidence: None,
            }
        }
        // Every reachable combination, including the resumption arriving before *and* after.
        let cases = [
            (None, None, false, false),
            (Some(row(5)), None, true, false),
            (None, Some(row(5)), false, false),
            (Some(row(5)), Some(row(9)), false, true),
            (Some(row(9)), Some(row(5)), true, false),
        ];
        for (recorded, resumed, expect_live, expect_spent) in cases {
            let had_landing = recorded.is_some();
            let l = Landing {
                recorded,
                resumed,
                pr_number: None,
                old_repository_pr: None,
                pr_absent: None,
            };
            assert_eq!(l.live().is_some(), expect_live, "live");
            assert_eq!(l.superseded().is_some(), expect_spent, "superseded");
            // The partition: a recorded landing is live or superseded, never both and never
            // neither; with none recorded it is neither.
            assert_eq!(
                l.live().is_some() ^ l.superseded().is_some(),
                had_landing,
                "live and superseded are not complements over a recorded landing"
            );
            // ...and the historical answer ignores the split entirely, which is what makes it the
            // right question for "did jkb graft this" (for the latest landing only — an earlier
            // one is not kept) and the wrong one for "may it land".
            assert_eq!(l.recorded().is_some(), had_landing, "recorded");
        }
    }

    /// Facts under which the merge queue's landing is refused on a guard: the work landed, the
    /// task still has an open subtask.
    fn held_landing() -> TaskFacts {
        TaskFacts {
            status: TaskStatus::InProgress,
            landed_elsewhere: Fact::Yes,
            open_subtasks: Fact::Yes,
            ..TaskFacts::default()
        }
    }

    fn onto(branch: &str) -> Labels {
        Labels {
            onto: Some(branch.to_owned()),
            ..Labels::default()
        }
    }

    /// `observed` records only what the machine refused, under the event the machine was asked —
    /// never a moved, idempotent or undefined outcome.
    #[test]
    fn observed_records_only_a_refused_outcome_under_its_own_event() {
        let db = db();
        let id = a_task(&db);
        let refused = lifecycle::apply(&held_landing(), TaskEvent::ObservedLanded);
        assert!(matches!(refused, Outcome::Refused { .. }), "{refused:?}");
        let cancelled = TaskFacts {
            status: TaskStatus::Cancelled,
            landed_elsewhere: Fact::Yes,
            ..TaskFacts::default()
        };
        let undefined = lifecycle::apply(&cancelled, TaskEvent::ObservedLanded);
        assert!(
            matches!(undefined, Outcome::Undefined { .. }),
            "{undefined:?}"
        );
        let starting = TaskFacts {
            status: TaskStatus::Open,
            actor: Some(AgentId::agent("a")),
            ..TaskFacts::default()
        };
        let moved = lifecycle::apply(&starting, TaskEvent::Start);
        assert!(matches!(moved, Outcome::Moved { .. }), "{moved:?}");
        let idempotent = Outcome::Idempotent {
            state: TaskStatus::Done,
            event: TaskEvent::Land,
        };

        let written = db
            .write_txn("test", move |conn, meta| {
                let mut written = Vec::new();
                for (facts, outcome) in [
                    (cancelled, undefined),
                    (starting, moved),
                    (held_landing(), idempotent),
                    (held_landing(), refused),
                ] {
                    written.push(observed(conn, meta, id, &facts, &outcome, &onto("main"))?);
                }
                Ok(written)
            })
            .expect("observed");
        assert_eq!(written, [false, false, false, true]);

        let rows = db.read(move |conn| history(conn, id)).expect("history");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].event, "observed_landed");
        assert_eq!(rows[0].from_status.as_deref(), Some("in_progress"));
        assert_eq!(rows[0].to_status, "in_progress");
        assert_eq!(rows[0].labels.onto.as_deref(), Some("main"));
    }

    /// `Landing::recorded` is the **latest** landing in the history, not the first.
    #[test]
    fn recorded_is_the_latest_landing() {
        let db = db();
        let id = a_task(&db);
        db.write_txn("test", move |conn, meta| {
            for branch in ["first", "second"] {
                let outcome = lifecycle::apply(&held_landing(), TaskEvent::ObservedLanded);
                assert!(observed(
                    conn,
                    meta,
                    id,
                    &held_landing(),
                    &outcome,
                    &onto(branch)
                )?);
            }
            Ok(())
        })
        .expect("observed");
        let found = db.read(move |conn| landing(conn, id)).expect("landing");
        let recorded = found.recorded().expect("a landing was recorded");
        assert_eq!(recorded.labels.onto.as_deref(), Some("second"));
    }

    /// A *no pull request* answer is never the task's branch: [`latest_with_branch`] passes over it,
    /// whatever branch it names, while [`Landing::pr_absent`] finds it.
    #[test]
    fn a_no_pull_request_answer_is_not_the_task_s_branch() {
        let db = db();
        let id = a_task(&db);
        db.write_txn("test", move |conn, meta| {
            let facts = TaskFacts::default();
            note(
                conn,
                meta,
                id,
                &facts,
                &Labels {
                    branch: Some("feat".to_owned()),
                    ..Labels::default()
                },
            )?;
            no_pull_request(conn, meta, id, &facts, "elsewhere", Some("abcd"))
        })
        .expect("written");
        let (branch, absent) = db
            .read(move |conn| Ok((latest_with_branch(conn, id)?, landing(conn, id)?)))
            .expect("read");
        assert_eq!(
            branch.and_then(|r| r.labels.branch).as_deref(),
            Some("feat")
        );
        let absent = absent.pr_absent().expect("the answer is found").clone();
        assert_eq!(
            (
                absent.labels.branch.as_deref(),
                absent.labels.ref_commit.as_deref()
            ),
            (Some("elsewhere"), Some("abcd"))
        );
    }

    /// The operator's pick of a land target is the note every reader reads, moves nothing, and is
    /// taken back by `jkb undo`, leaving the earlier target — and the history row — in place.
    #[test]
    fn a_picked_land_target_is_read_back_and_undone() {
        use super::{land_target, land_target_many, set_land_target};
        let db = db();
        let id = a_task(&db);
        let both = move |db: &Db| {
            db.read(move |conn| {
                Ok((
                    land_target(conn, id)?,
                    land_target_many(conn, &[id])?.remove(&id),
                ))
            })
            .expect("read")
        };
        let first = db
            .write_txn("test", move |conn, meta| {
                set_land_target(conn, meta, id, "fleet/a")
            })
            .expect("first pick");
        assert_eq!(first, None, "nothing was recorded before");
        let before = status_and_claim(&db, id);
        let second = db
            .write_txn("test", move |conn, meta| {
                set_land_target(conn, meta, id, "fleet/b")
            })
            .expect("second pick");
        assert_eq!(second.as_deref(), Some("fleet/a"));
        assert_eq!(
            both(&db),
            (Some("fleet/b".to_owned()), Some("fleet/b".to_owned()))
        );
        assert_eq!(
            status_and_claim(&db, id),
            before,
            "no status or claim moved"
        );
        let undone = db.write_txn("test", crate::undo::undo_last).expect("undo");
        assert!(undone > 0, "the pick left something to revert");
        assert_eq!(
            both(&db),
            (Some("fleet/a".to_owned()), Some("fleet/a".to_owned())),
            "the undone pick no longer answers; the one before it does"
        );
        let rows = db.read(move |conn| history(conn, id)).expect("history");
        assert_eq!(rows.len(), 2, "the history keeps both rows");
        assert!(rows.iter().all(|r| r.event == "note"));
        db.write_txn("test", crate::undo::undo_last)
            .expect("undo the first");
        assert_eq!(both(&db), (None, None));
    }

    /// A cleared land target answers none, in both readers, and `jkb undo` brings the earlier one
    /// back. Clearing a task with none writes nothing.
    #[test]
    fn a_cleared_land_target_answers_none_and_is_undone() {
        use super::{clear_land_target, land_target, land_target_many, set_land_target};
        let db = db();
        let id = a_task(&db);
        let both = move |db: &Db| {
            db.read(move |conn| {
                Ok((
                    land_target(conn, id)?,
                    land_target_many(conn, &[id])?.remove(&id),
                ))
            })
            .expect("read")
        };
        let none = db
            .write_txn("test", move |conn, meta| clear_land_target(conn, meta, id))
            .expect("clear nothing");
        assert_eq!(none, None);
        assert!(db
            .read(move |conn| history(conn, id))
            .expect("history")
            .is_empty());
        db.write_txn("test", move |conn, meta| {
            set_land_target(conn, meta, id, "fleet/old")
        })
        .expect("pick");
        let before = status_and_claim(&db, id);
        let cleared = db
            .write_txn("test", move |conn, meta| clear_land_target(conn, meta, id))
            .expect("clear");
        assert_eq!(cleared.as_deref(), Some("fleet/old"));
        assert_eq!(both(&db), (None, None));
        assert_eq!(
            status_and_claim(&db, id),
            before,
            "no status or claim moved"
        );
        db.write_txn("test", crate::undo::undo_last).expect("undo");
        assert_eq!(
            both(&db),
            (Some("fleet/old".to_owned()), Some("fleet/old".to_owned()))
        );
    }

    /// A finished task takes no land target, and a malformed name is refused before anything is
    /// written.
    #[test]
    fn a_land_target_is_refused_for_a_finished_task_and_a_bad_name() {
        use super::set_land_target;
        let db = db();
        let id = a_task(&db);
        let bad = db.write_txn("test", move |conn, meta| {
            set_land_target(conn, meta, id, "-D")
        });
        assert!(bad.is_err(), "a dash-led name is no ref");
        db.write_txn("test", move |conn, _| {
            conn.execute("UPDATE items SET status = 'done' WHERE id = ?1", [id.get()])?;
            Ok(())
        })
        .expect("finish");
        let e = db
            .write_txn("test", move |conn, meta| {
                set_land_target(conn, meta, id, "fleet/a")
            })
            .expect_err("a done task is refused");
        assert!(format!("{e}").contains("finished"), "{e}");
        let rows = db.read(move |conn| history(conn, id)).expect("history");
        assert!(rows.is_empty(), "nothing was written");
    }
}
