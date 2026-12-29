//! The CI ledger (V063): what the forge said about each run on a watched commit, and the commit's
//! settle — the facts [`crate::staging::verdict_of`] derives a verdict from on every read.
//!
//! **The rules live here, in the callee**, so the poller cannot forget one:
//!
//! - [`observe_run`]: a run's newest attempt supersedes its earlier ones, an older attempt never
//!   replaces a newer one, and **a new attempt resets `jobs_complete`**, so the job set fetched for
//!   an earlier attempt never completes a later one.
//! - [`set_jobs_complete`] marks only the attempt it names, and never an unaccountable row.
//! - An `unaccountable` row (a returned run whose head commit or repository id is not the watched
//!   one) clears only when a later [`observe_run`] accounts for the same run id; a run that stops
//!   being returned keeps its row, so it is never silently dropped.
//! - [`clear_settle`] is every watch open's one write: whatever settled before the open is not
//!   trusted after it.
//!
//! Every write is changelogged against [`CI_RUNS`] / [`CI_COMMITS`], which are
//! irreversible and passed over by a bare undo: undo cannot revert a verdict.

use rusqlite::{params, Connection, OptionalExtension as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::changelog::{self, Entity};
use crate::{Result, WriteMeta};

/// A CI run the host poller saw for a watched commit (V063), keyed by its rowid: the record of
/// what the forge said, never undone ([`changelog::InsertInverse::Irreversible`]), so undo cannot
/// revert a verdict — and passed over by a bare `jkb undo`, since the poller writes it as each
/// watch polls.
pub static CI_RUNS_SPEC: changelog::EntitySpec = changelog::EntitySpec {
    table: "ci_runs",
    insert_inverse: changelog::InsertInverse::Irreversible,
    inverses: &[],
    selection: changelog::Selection::PassedOver,
    bookkeeping: &[],
};
/// [`CI_RUNS_SPEC`]'s entity.
pub const CI_RUNS: Entity = Entity::new(&CI_RUNS_SPEC);

/// A watched commit's settle and last poll (V063), keyed by its rowid: never undone, and passed
/// over, like [`CI_RUNS`].
pub static CI_COMMITS_SPEC: changelog::EntitySpec = changelog::EntitySpec {
    table: "ci_commits",
    insert_inverse: changelog::InsertInverse::Irreversible,
    inverses: &[],
    selection: changelog::Selection::PassedOver,
    bookkeeping: &[],
};
/// [`CI_COMMITS_SPEC`]'s entity.
pub const CI_COMMITS: Entity = Entity::new(&CI_COMMITS_SPEC);

/// The status of a run that cannot be accounted for.
pub const UNACCOUNTABLE: &str = "unaccountable";

/// A run as the poller saw it in a runs query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSeen {
    /// The forge's numeric run id.
    pub run_id: u64,
    /// Its attempt, from 1.
    pub attempt: u32,
    /// The workflow's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// What triggered it (`push`, `pull_request`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// The forge's status (`queued`, `in_progress`, `completed`, ...), or [`UNACCOUNTABLE`].
    pub status: String,
    /// Its conclusion, once completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    /// Why it is unaccountable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A stored run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiRun {
    /// What was seen.
    #[serde(flatten)]
    pub seen: RunSeen,
    /// Whether every page of its latest attempt's jobs was fetched and recorded.
    pub jobs_complete: bool,
    /// When this attempt was last seen to change (ms since the epoch, the poller's clock).
    pub seen_at: i64,
}

impl CiRun {
    /// Whether the run is completed.
    #[must_use]
    pub fn completed(&self) -> bool {
        self.seen.status == "completed"
    }

    /// Whether it is [`UNACCOUNTABLE`].
    #[must_use]
    pub fn unaccountable(&self) -> bool {
        self.seen.status == UNACCOUNTABLE
    }
}

/// A watched commit's settle and last poll.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiCommit {
    /// When its run set was last settled (ms), `None` since a watch's open cleared it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<i64>,
    /// When its runs were last queried successfully (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polled_at: Option<i64>,
}

fn invalid(why: impl Into<String>) -> crate::Error {
    jkb_types::Error::Validation(why.into()).into()
}

fn id_of(run_id: u64) -> Result<i64> {
    i64::try_from(run_id)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid(format!("run id {run_id} is out of range")))
}

fn run_json(conn: &Connection, rowid: i64) -> Result<Value> {
    let text: String = conn
        .prepare_cached(
            "SELECT json_object('repo', repo, 'commit_sha', commit_sha, 'run_id', run_id, \
                    'attempt', attempt, 'workflow', workflow, 'event', event, 'status', status, \
                    'conclusion', conclusion, 'jobs_complete', jobs_complete, 'reason', reason, \
                    'seen_at', seen_at) \
             FROM ci_runs WHERE rowid = ?1",
        )?
        .query_row([rowid], |r| r.get(0))?;
    serde_json::from_str(&text).map_err(|e| invalid(format!("ci run {rowid} as JSON: {e}")))
}

fn commit_json(conn: &Connection, rowid: i64) -> Result<Value> {
    let text: String = conn
        .prepare_cached(
            "SELECT json_object('repo', repo, 'commit_sha', commit_sha, \
                    'settled_at', settled_at, 'polled_at', polled_at) \
             FROM ci_commits WHERE rowid = ?1",
        )?
        .query_row([rowid], |r| r.get(0))?;
    serde_json::from_str(&text).map_err(|e| invalid(format!("ci commit {rowid} as JSON: {e}")))
}

/// Record what a runs query said of one run on `commit`, as the module docs' rules say. Writes
/// nothing when nothing changed.
///
/// # Errors
/// An invalid run (id or attempt 0, an empty status); a database error.
pub fn observe_run(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    commit: &str,
    run: &RunSeen,
    at: i64,
) -> Result<()> {
    let run_id = id_of(run.run_id)?;
    if run.attempt == 0 {
        return Err(invalid("a run's attempt counts from 1"));
    }
    if run.status.trim().is_empty() {
        return Err(invalid("a run names its status"));
    }
    let commit = commit.to_ascii_lowercase();
    let stored: Option<(i64, i64, bool, RunSeen)> = conn
        .prepare_cached(
            "SELECT rowid, attempt, jobs_complete, workflow, event, status, conclusion, reason
               FROM ci_runs WHERE repo = ?1 AND commit_sha = ?2 AND run_id = ?3",
        )?
        .query_row(params![repo, commit, run_id], |r| {
            let attempt: i64 = r.get(1)?;
            Ok((
                r.get(0)?,
                attempt,
                r.get(2)?,
                RunSeen {
                    run_id: run.run_id,
                    attempt: u32::try_from(attempt).unwrap_or(u32::MAX),
                    workflow: r.get(3)?,
                    event: r.get(4)?,
                    status: r.get(5)?,
                    conclusion: r.get(6)?,
                    reason: r.get(7)?,
                },
            ))
        })
        .optional()?;
    let attempt = i64::from(run.attempt);
    let Some((rowid, was_attempt, was_complete, was)) = stored else {
        let rowid: i64 = conn
            .prepare_cached(
                "INSERT INTO ci_runs (repo, commit_sha, run_id, attempt, workflow, event, status,
                     conclusion, jobs_complete, reason, seen_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10) RETURNING rowid",
            )?
            .query_row(
                params![
                    repo,
                    commit,
                    run_id,
                    attempt,
                    run.workflow,
                    run.event,
                    run.status,
                    run.conclusion,
                    run.reason,
                    at
                ],
                |r| r.get(0),
            )?;
        let after = run_json(conn, rowid)?;
        return changelog::upsert(conn, meta, CI_RUNS, &rowid.to_string(), None, Some(&after));
    };
    // An older attempt never replaces a newer one, whatever order the forge answers in.
    if attempt < was_attempt {
        return Ok(());
    }
    if was == *run {
        return Ok(());
    }
    // A new attempt starts with no job set; so does a row that was unaccountable.
    let keep_complete = attempt == was_attempt && was.status != UNACCOUNTABLE && was_complete;
    let before = run_json(conn, rowid)?;
    conn.prepare_cached(
        "UPDATE ci_runs SET attempt = ?2, workflow = ?3, event = ?4, status = ?5, conclusion = ?6,
                jobs_complete = ?7, reason = ?8, seen_at = ?9
          WHERE rowid = ?1",
    )?
    .execute(params![
        rowid,
        attempt,
        run.workflow,
        run.event,
        run.status,
        run.conclusion,
        keep_complete && run.status != UNACCOUNTABLE,
        run.reason,
        at
    ])?;
    let after = run_json(conn, rowid)?;
    changelog::upsert(
        conn,
        meta,
        CI_RUNS,
        &rowid.to_string(),
        Some(&before),
        Some(&after),
    )
}

/// Mark whether attempt `attempt` of run `run_id` on `commit` has its whole job set recorded.
/// Answers whether it was marked: nothing is when the stored attempt is another (a newer attempt
/// arrived meanwhile), the run is unaccountable, or it is not stored.
///
/// # Errors
/// A database error.
pub fn set_jobs_complete(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    commit: &str,
    run_id: u64,
    attempt: u32,
    complete: bool,
) -> Result<bool> {
    let run_id = id_of(run_id)?;
    let commit = commit.to_ascii_lowercase();
    let row: Option<(i64, bool)> = conn
        .prepare_cached(
            "SELECT rowid, jobs_complete FROM ci_runs
              WHERE repo = ?1 AND commit_sha = ?2 AND run_id = ?3 AND attempt = ?4
                AND status <> ?5",
        )?
        .query_row(
            params![repo, commit, run_id, i64::from(attempt), UNACCOUNTABLE],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((rowid, was)) = row else {
        return Ok(false);
    };
    if was == complete {
        return Ok(true);
    }
    conn.prepare_cached("UPDATE ci_runs SET jobs_complete = ?2 WHERE rowid = ?1")?
        .execute(params![rowid, complete])?;
    changelog::upsert(
        conn,
        meta,
        CI_RUNS,
        &rowid.to_string(),
        Some(&json!({ "jobs_complete": was })),
        Some(&json!({ "jobs_complete": complete })),
    )?;
    Ok(true)
}

/// Set one column of `commit`'s row, inserting the row when there is none.
fn set_commit(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    commit: &str,
    column: Column,
    value: Option<i64>,
) -> Result<()> {
    let commit = commit.to_ascii_lowercase();
    let existing: Option<i64> = conn
        .prepare_cached("SELECT rowid FROM ci_commits WHERE repo = ?1 AND commit_sha = ?2")?
        .query_row(params![repo, commit], |r| r.get(0))
        .optional()?;
    let before = existing.map(|id| commit_json(conn, id)).transpose()?;
    // The column is this module's own constant, never a caller's value; the values bind.
    let rowid: i64 = conn
        .prepare_cached(&format!(
            "INSERT INTO ci_commits (repo, commit_sha, {c}) VALUES (?1, ?2, ?3)
             ON CONFLICT (repo, commit_sha) DO UPDATE SET {c} = excluded.{c}
             RETURNING rowid",
            c = column.name()
        ))?
        .query_row(params![repo, commit, value], |r| r.get(0))?;
    let after = commit_json(conn, rowid)?;
    if before.as_ref() == Some(&after) {
        return Ok(());
    }
    changelog::upsert(
        conn,
        meta,
        CI_COMMITS,
        &rowid.to_string(),
        before.as_ref(),
        Some(&after),
    )
}

#[derive(Clone, Copy)]
enum Column {
    Settled,
    Polled,
}

impl Column {
    const fn name(self) -> &'static str {
        match self {
            Self::Settled => "settled_at",
            Self::Polled => "polled_at",
        }
    }
}

/// A watch open's one write: clear `commit`'s settle, so no green from before the open is trusted
/// after it (the row is made when there is none).
///
/// # Errors
/// A database error.
pub fn clear_settle(conn: &Connection, meta: &WriteMeta, repo: &str, commit: &str) -> Result<()> {
    set_commit(conn, meta, repo, commit, Column::Settled, None)
}

/// Record a successful runs query of `commit` at `at` (ms).
///
/// # Errors
/// A database error.
pub fn polled(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    commit: &str,
    at: i64,
) -> Result<()> {
    set_commit(conn, meta, repo, commit, Column::Polled, Some(at))
}

/// Record that `commit`'s run set settled at `at` (ms).
///
/// # Errors
/// A database error.
pub fn settle(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    commit: &str,
    at: i64,
) -> Result<()> {
    set_commit(conn, meta, repo, commit, Column::Settled, Some(at))
}

/// `commit`'s runs, by run id.
///
/// # Errors
/// A database error.
pub fn runs(conn: &Connection, repo: &str, commit: &str) -> Result<Vec<CiRun>> {
    let rows = conn
        .prepare_cached(
            "SELECT run_id, attempt, workflow, event, status, conclusion, reason, jobs_complete,
                    seen_at
               FROM ci_runs WHERE repo = ?1 AND commit_sha = ?2 ORDER BY run_id",
        )?
        .query_map(params![repo, commit.to_ascii_lowercase()], |r| {
            let id: i64 = r.get(0)?;
            let attempt: i64 = r.get(1)?;
            Ok(CiRun {
                seen: RunSeen {
                    run_id: u64::try_from(id).unwrap_or(0),
                    attempt: u32::try_from(attempt).unwrap_or(u32::MAX),
                    workflow: r.get(2)?,
                    event: r.get(3)?,
                    status: r.get(4)?,
                    conclusion: r.get(5)?,
                    reason: r.get(6)?,
                },
                jobs_complete: r.get(7)?,
                seen_at: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// `commit`'s settle and last poll (all `None` when it was never watched).
///
/// # Errors
/// A database error.
pub fn commit(conn: &Connection, repo: &str, commit: &str) -> Result<CiCommit> {
    Ok(conn
        .prepare_cached(
            "SELECT settled_at, polled_at FROM ci_commits WHERE repo = ?1 AND commit_sha = ?2",
        )?
        .query_row(params![repo, commit.to_ascii_lowercase()], |r| {
            Ok(CiCommit {
                settled_at: r.get(0)?,
                polled_at: r.get(1)?,
            })
        })
        .optional()?
        .unwrap_or_default())
}
