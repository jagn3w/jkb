//! `jkb task pr` and `jkb task close-merged` through the ops (tasks S6.4 stage 5).
//!
//! The pull request is looked up where the command runs (`gh`, the checkout); these ops read what the
//! history says about a task's landing and record what the client found. `task.close_merged` takes the
//! client's answer to "did it merge?" as a fact for the lifecycle's `observed_landed` guard — a caller
//! statement, as `task.landed` is — and is held to the task-write rules.

use jkb_core::lifecycle::{self, TaskEvent};
use jkb_core::{item, location, tag, task, transition, WriteMeta};
use jkb_fsm::Fact;
use rusqlite::{Connection, OptionalExtension as _};
use serde::{Deserialize, Serialize};

use crate::kb::Budget;
use crate::sessions::check_name;
use crate::tasks::{no_item, writable, FileRoots};
use crate::{ApiError, ErrorCode};

/// What a task's history says about where its work went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrFacts {
    /// The task's full uid.
    pub uid: String,
    /// The pull request most recently recorded for it **in the repository the forge serves now**
    /// ([`transition::Landing::pr_number`]): one recorded before a forge move is never here, so no
    /// client looks it up in the new repository.
    pub pr: Option<i64>,
    /// The newest pull request recorded before a forge move, when no newer one is: the earlier
    /// repository's, for display only (`PR #5 (old repository)`), never looked up or linked.
    /// Defaulted, so an older daemon reads as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_pr: Option<i64>,
    /// The branch it most recently recorded.
    pub branch: Option<String>,
    /// Its `branch=` location facet, which a session started before the transition log existed
    /// carries with nothing in the history naming it. Read only to tell *this task records no
    /// branch* apart from *it records one but no session says where it lands* when `branch` is
    /// `None` — the two have different remedies. Defaulted, so an older daemon reads as no facet.
    #[serde(default)]
    pub branch_facet: Option<String>,
    /// A landing jkb recorded still speaks for the work in flight.
    pub live_landing: bool,
    /// A recorded landing was superseded: `(onto, the event that retired it, when)`.
    pub superseded: Option<(Option<String>, String, String)>,
    /// When the task was last put back to work.
    pub resumed_at: Option<String>,
    /// Whether this client may write the task — `false` for one filed outside `jkb serve`'s file
    /// roots, which `close-merged` holds rather than failing the whole run on.
    pub writable: bool,
    /// The latest recorded *no pull request* answer ([`record_absent`]), which the client judges
    /// against the branch's remote-tracking tip now. Defaulted, so an older daemon reads as never
    /// asked — and the client asks.
    #[serde(default)]
    pub pr_absent: Option<PrAbsent>,
}

/// A recorded *no pull request is headed by this branch*, and what it was asked at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAbsent {
    /// The branch asked about.
    pub branch: String,
    /// Its remote-tracking tip when asked; `None` when it had none.
    #[serde(default)]
    pub remote_head: Option<String>,
}

/// `task.pr_facts`.
///
/// # Errors
/// [`ErrorCode::NotFound`], or a failed read.
pub fn facts(
    conn: &Connection,
    reference: &str,
    roots: Option<&FileRoots>,
) -> Result<PrFacts, ApiError> {
    let id = task::resolve_ref(conn, reference)?.ok_or_else(|| no_item(reference))?;
    let writable = match writable(conn, reference, roots) {
        Ok(_) => true,
        Err(e) if e.code == ErrorCode::Forbidden => false,
        Err(e) => return Err(e),
    };
    let uid = item::get(conn, id)?.ok_or_else(|| no_item(reference))?.uid;
    let landing = transition::landing(conn, id)?;
    Ok(PrFacts {
        uid,
        pr: landing.pr_number(),
        old_pr: landing.shown_pr().and_then(|(n, old)| old.then_some(n)),
        branch: transition::latest_with_branch(conn, id)?.and_then(|r| r.labels.branch),
        branch_facet: tag::applications(conn, id)?
            .into_iter()
            .find_map(|(facet, value)| (facet == location::FACET_BRANCH).then_some(value)),
        live_landing: landing.live().is_some(),
        superseded: landing.superseded().map(|(landed, resumed)| {
            (
                landed.labels.onto.clone(),
                resumed.event.clone(),
                resumed.at.clone(),
            )
        }),
        resumed_at: landing.resumed_at().map(str::to_owned),
        writable,
        pr_absent: landing.pr_absent().and_then(|row| {
            Some(PrAbsent {
                branch: row.labels.branch.clone()?,
                remote_head: row.labels.ref_commit.clone(),
            })
        }),
    })
}

/// `task.open_in_repo`: the uids of the repo's (`repo=`) tasks that are not finished, in id order,
/// within `budget`.
///
/// # Errors
/// [`ErrorCode::Invalid`] for a malformed repo key, or a failed read.
pub fn open_in_repo(
    conn: &Connection,
    repo: &str,
    budget: &mut Budget,
) -> Result<Vec<String>, ApiError> {
    check_name("repo key", repo)?;
    // Uid and status only: the post-merge hook asks this on every `git pull`, over every task the
    // repo has ever had.
    let mut row = conn
        .prepare_cached("SELECT uid, status FROM items WHERE id = ?1")
        .map_err(jkb_core::Error::from)?;
    let mut out = Vec::new();
    for id in jkb_core::location::tasks_in_repo(repo).evaluate(conn)? {
        // A task deleted since the ids were read is simply not listed.
        let Some((uid, status)) = row
            .query_row([id.get()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .optional()
            .map_err(jkb_core::Error::from)?
        else {
            continue;
        };
        if jkb_types::TaskStatus::is_terminal_str(status.as_deref()) {
            continue;
        }
        if !budget.take(&uid) {
            break;
        }
        out.push(uid);
    }
    Ok(out)
}

fn check_number(number: i64) -> Result<(), ApiError> {
    if number <= 0 {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            "a pull request number is positive",
        ));
    }
    Ok(())
}

/// `task.pr_record`: note pull request `number` in the task's history, beside its latest branch.
///
/// # Errors
/// [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`] under `roots`, or a failed write.
pub fn record(
    conn: &Connection,
    meta: &WriteMeta,
    reference: &str,
    number: i64,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    check_number(number)?;
    let id = writable(conn, reference, roots)?;
    let branch = transition::latest_with_branch(conn, id)?.and_then(|r| r.labels.branch);
    let facts = task::observe(&jkb_core::Conn::of(conn, meta), id)?;
    let labels = transition::Labels {
        branch,
        pr_number: Some(number),
        ..transition::Labels::default()
    };
    transition::note(conn, meta, id, &facts, &labels)?;
    Ok(())
}

/// `task.pr_absent`: note that no pull request is headed by `branch`, asked when its remote-tracking
/// tip was `remote_head` (`None`: it had none) — so `close-merged` does not ask `gh` again until that
/// tip moves (`jkb_core::transition::no_pull_request`).
///
/// # Errors
/// [`ErrorCode::Invalid`] for a malformed branch or tip, [`ErrorCode::Stale`] when `branch` is not
/// the task's latest recorded branch, [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`] under
/// `roots`, or a failed write.
pub fn record_absent(
    conn: &Connection,
    meta: &WriteMeta,
    reference: &str,
    branch: &str,
    remote_head: Option<&str>,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    check_name("branch", branch)?;
    if let Some(head) = remote_head {
        // An object name: what `git rev-parse` prints, sha-1 or sha-256.
        if head.is_empty() || head.len() > 64 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ApiError::with_code(
                ErrorCode::Invalid,
                "a remote head is a commit's object name",
            ));
        }
    }
    let id = writable(conn, reference, roots)?;
    // Only about the branch the task is on now, read in this transaction: an answer about a branch
    // the task has since left — `close-merged` asked, and the task was re-worked meanwhile — would
    // otherwise stand in for a question nobody asked about the new one.
    let current = transition::latest_with_branch(conn, id)?.and_then(|r| r.labels.branch);
    if current.as_deref() != Some(branch) {
        return Err(ApiError::with_code(
            ErrorCode::Stale,
            format!(
                "`{branch}` is not the branch this task's history records it on ({}); the answer \
                 is not recorded",
                current.as_deref().unwrap_or("none")
            ),
        ));
    }
    let facts = task::observe(&jkb_core::Conn::of(conn, meta), id)?;
    transition::no_pull_request(conn, meta, id, &facts, branch, remote_head)?;
    Ok(())
}

/// What the client read of a task's landing before it asked `gh` — compared again in
/// `task.close_merged`'s transaction, so a task put back to work while `gh` ran is not closed on a
/// merge that no longer speaks for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observed {
    /// [`PrFacts::live_landing`], as read.
    pub live_landing: bool,
    /// [`PrFacts::resumed_at`], as read.
    #[serde(default)]
    pub resumed_at: Option<String>,
    /// [`PrFacts::pr`], as read.
    #[serde(default)]
    pub pr: Option<i64>,
}

/// What `task.close_merged` is asked, beside the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseAsk {
    /// Whether the client established that the work merged.
    pub merged: Merged,
    /// The landing history it judged that from.
    pub observed: Observed,
    /// The pull request that proved it.
    pub pr: Option<i64>,
    /// The commit the client's evidence rests on — `jkb task reconcile`'s reviewed head, found on
    /// trunk — recorded as the transition's `ref_commit` so `jkb task why` shows it. A full commit
    /// id; `close-merged`, whose proof is the pull request, never sends one.
    pub head: Option<String>,
    /// Judge only.
    pub dry_run: bool,
}

/// Whether the client established that the work merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Merged {
    /// Proven merged.
    Yes,
    /// Proven not merged.
    No,
    /// Not established.
    Unknown,
}

impl From<Merged> for Fact {
    fn from(m: Merged) -> Self {
        match m {
            Merged::Yes => Self::Yes,
            Merged::No => Self::No,
            Merged::Unknown => Self::Unknown,
        }
    }
}

impl From<Fact> for Merged {
    fn from(f: Fact) -> Self {
        match f {
            Fact::Yes => Self::Yes,
            Fact::No => Self::No,
            Fact::Unknown => Self::Unknown,
        }
    }
}

/// `task.close_merged`: ask the lifecycle for `observed_landed` with `merged` as the landing fact —
/// judged only, without writing, when `dry_run`. The status and the landing history are read in the
/// op's transaction: a task cancelled, or put back to work (`observed` no longer matching), while the
/// client asked `gh` is held rather than closed. The reason it was held, if it was.
///
/// # Errors
/// [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`] under `roots`, or a failed write.
pub fn close_merged(
    conn: &Connection,
    meta: &WriteMeta,
    reference: &str,
    ask: &CloseAsk,
    roots: Option<&FileRoots>,
) -> Result<Option<String>, ApiError> {
    let CloseAsk {
        merged,
        observed,
        pr,
        head,
        dry_run,
    } = ask;
    let (merged, pr, dry_run) = (*merged, *pr, *dry_run);
    if let Some(n) = pr {
        check_number(n)?;
    }
    if let Some(head) = head {
        check_head(head)?;
    }
    let id = writable(conn, reference, roots)?;
    let landing = transition::landing(conn, id)?;
    if landing.live().is_some() != observed.live_landing
        || landing.resumed_at() != observed.resumed_at.as_deref()
        || landing.pr_number() != observed.pr
    {
        return Ok(Some(
            "its landing history changed while the merge was being checked; run close-merged \
             again"
                .to_owned(),
        ));
    }
    let facts = lifecycle::TaskFacts {
        landed_elsewhere: merged.into(),
        ..task::observe(&jkb_core::Conn::of(conn, meta), id)?
    };
    if dry_run {
        return Ok(lifecycle::apply(&facts, TaskEvent::ObservedLanded).refusal());
    }
    let outcome = transition::perform(
        conn,
        meta,
        id,
        &facts,
        TaskEvent::ObservedLanded,
        // `onto` stays unset: `jkb_core::staging` reads landing rows by `onto`, and naming trunk
        // there would make it read as a staging branch with landed work on it.
        &transition::Labels {
            pr_number: pr,
            ref_commit: head.clone(),
            ..transition::Labels::default()
        },
    )?;
    Ok(outcome.refusal())
}

/// A head [`close_merged`] records: a full commit id, sha-1 or sha-256, as `git rev-parse` prints it.
fn check_head(head: &str) -> Result<(), ApiError> {
    if !matches!(head.len(), 40 | 64)
        || !head
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            "a landing's head is a full commit id: 40 or 64 lowercase hex digits",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
