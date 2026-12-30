//! `task.staging`: what `jkb staging ls` reads from the database (tasks S6.4 stage 5).
//!
//! The listing groups a repo's tasks by where their work lands and asks git the rest where the command
//! runs, so this is the whole database half in one read: every task of the repo that has a land
//! target, with what a row shows and what the land gate needs. The findings are read separately
//! (`task.review_findings`), once per distinct set of review namespaces.

use std::collections::BTreeMap;

use jkb_core::{item, tag, task, transition};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::kb::Budget;
use crate::sessions::check_name;
use crate::ApiError;

/// One task of a repo whose work lands somewhere.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagingTask {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its status.
    pub status: String,
    /// Every facet value it carries, by facet.
    pub tags: BTreeMap<String, Vec<String>>,
    /// Its review record — what the land gate reads (D52.7). Absent from an older daemon: fails
    /// closed, as never reviewed.
    #[serde(
        default,
        skip_serializing_if = "jkb_core::reviews::ReviewState::is_empty"
    )]
    pub review: jkb_core::reviews::ReviewState,
    /// Where its work lands, from its transition history.
    pub land_target: String,
    /// Whether any subtask is unfinished.
    pub open_subtasks: bool,
}

/// `task.staging`: the tasks of `repo` (`repo=`) with a land target, in id order, within `budget`.
///
/// **A spent batch is left out unless `all`** — one whose every task has finished, the rule
/// `jkb staging ls` hides it by — so the answer, and the bodies read for it, grow with the work in
/// flight. **Residual, stated:** whether a batch is spent needs every task's land target, which is one
/// indexed history read per task the repo has ever worked.
///
/// # Errors
/// [`crate::ErrorCode::Invalid`] for a malformed repo key, or a failed read.
pub fn staging(
    conn: &Connection,
    repo: &str,
    all: bool,
    budget: &mut Budget,
) -> Result<Vec<StagingTask>, ApiError> {
    check_name("repo key", repo)?;
    // Status first, without bodies, for every task that has a land target: what decides a batch is
    // spent. Bodies, tags and subtasks are read only for the rows kept.
    let mut status_of = conn
        .prepare_cached("SELECT status FROM items WHERE id = ?1")
        .map_err(jkb_core::Error::from)?;
    let mut targeted = Vec::new();
    for id in jkb_core::location::tasks_in_repo(repo).evaluate(conn)? {
        if let Some(target) = transition::land_target(conn, id)? {
            let status: Option<String> = status_of
                .query_row([id.get()], |r| r.get(0))
                .map_err(jkb_core::Error::from)?;
            targeted.push((id, target, status.unwrap_or_default()));
        }
    }
    let mut spent: BTreeMap<String, bool> = BTreeMap::new();
    for (_, target, status) in &targeted {
        let done = jkb_types::TaskStatus::is_terminal_str(Some(status.as_str()));
        *spent.entry(target.clone()).or_insert(true) &= done;
    }
    targeted.retain(|(_, target, _)| all || !spent.get(target).copied().unwrap_or(false));
    let ids: Vec<_> = targeted.iter().map(|(id, _, _)| *id).collect();
    let metas = item::get_many(conn, &ids)?;
    let mut tags = tag::applications_for(conn, &ids)?;
    let mut reviews = jkb_core::reviews::state_for(conn, &ids)?;
    let mut out = Vec::new();
    for (id, land_target, status) in targeted {
        let Some(meta) = metas.get(&id) else { continue };
        let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (facet, value) in tags.remove(&id).unwrap_or_default() {
            grouped.entry(facet).or_default().push(value);
        }
        let row = StagingTask {
            uid: meta.uid.clone(),
            title: item::title_of(meta),
            status,
            tags: grouped,
            review: reviews.remove(&id).unwrap_or_default(),
            land_target,
            open_subtasks: !task::subtasks_all_terminal(conn, id)?,
        };
        if !budget.take(&row) {
            break;
        }
        out.push(row);
    }
    Ok(out)
}

/// The most branches a `staging.retire` may name as sharing no history with trunk.
pub const MAX_RETIRE_UNRELATED: usize = 256;

/// `staging.retire`'s ask: retire `branch` of `repo`, a staging branch that shares no history with
/// trunk. **Dry-run unless `apply`.**
///
/// Whether a branch shares history is a git fact this daemon cannot read: the caller reads it
/// (`jkb staging retire` asks `git merge-base` in the repository) and names, in `unrelated`, every
/// branch it established shares none — the staging branch itself, and each task branch that does.
/// The op is the coordinator's and the operator's ([`crate::rbac`]: it sets statuses directly), so
/// the reading is theirs to vouch for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetireAsk {
    /// The repository key (`repo=`).
    pub repo: String,
    /// The staging branch to retire.
    pub branch: String,
    /// Write; otherwise only say what would be written.
    #[serde(default)]
    pub apply: bool,
    /// The branches the caller established share no history with trunk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unrelated: Vec<String>,
}

/// The most branches one `staging.history` may record.
pub const MAX_HISTORY_BRANCHES: usize = 256;

/// One branch's history against trunk, as the caller's git read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchHistoryFact {
    /// The staging branch.
    pub branch: String,
    /// Whether it shares history with trunk.
    pub history: jkb_core::branch_history::History,
}

/// `staging.history`'s ask: what the caller's git said of `repo`'s staging branches against
/// `trunk`. A branch whose history could not be read is left out, never sent as either answer.
///
/// Like [`RetireAsk::unrelated`], a git fact this daemon cannot read: the caller reads it (every
/// `jkb staging ls`, through `staging::collect`) and vouches for it. Held to the same permission
/// as `staging.retire` ([`crate::rbac`]), since an unrelated answer files a lane's open work under
/// the retired branches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryAsk {
    /// The repository key (`repo=`).
    pub repo: String,
    /// The trunk the answers were measured against.
    pub trunk: String,
    /// Each branch's answer.
    pub branches: Vec<BranchHistoryFact>,
}

/// `staging.history`: record each of `ask.branches` ([`jkb_core::branch_history::record`]),
/// writing only those whose answer changed. Answers how many did.
///
/// # Errors
/// [`crate::ErrorCode::Invalid`] for a malformed repository key, branch or trunk, or more than
/// [`MAX_HISTORY_BRANCHES`] branches; a database error.
pub fn record_history(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    ask: &HistoryAsk,
    now_ms: i64,
) -> Result<usize, ApiError> {
    check_name("repo key", &ask.repo)?;
    check_name("trunk", &ask.trunk)?;
    if ask.branches.len() > MAX_HISTORY_BRANCHES {
        return Err(crate::ApiError::with_code(
            crate::ErrorCode::Invalid,
            format!("at most {MAX_HISTORY_BRANCHES} branches a history"),
        ));
    }
    let mut changed = 0;
    for b in &ask.branches {
        check_name("branch", &b.branch)?;
        if jkb_core::branch_history::record(
            conn, meta, &ask.repo, &b.branch, &ask.trunk, b.history, now_ms,
        )? {
            changed += 1;
        }
    }
    Ok(changed)
}

/// What retiring did, or would do, to one task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredTask {
    /// The task.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its land target was the retired branch, and is cleared.
    pub cleared_target: bool,
    /// The `branch=` it recorded, dropped because that branch shares no history with trunk: the work
    /// on it is not kept, and is salvaged by cherry-pick if at all.
    pub dropped_branch: Option<String>,
    /// The claim it held, released because its holder's session has ended.
    pub released_claim: Option<String>,
    /// Its status before.
    pub status_from: String,
    /// Its status after: `open`, keeping whatever design approval it has.
    pub status_to: String,
}

/// `staging.retire`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retired {
    /// The repository.
    pub repo: String,
    /// The branch.
    pub branch: String,
    /// Whether it wrote (`apply`), or only said.
    pub applied: bool,
    /// Each unfinished task whose land target is the branch, in id order. Finished tasks are left as
    /// the retired lane's history.
    pub tasks: Vec<RetiredTask>,
    /// Why nothing was done, when the branch is not one to retire.
    pub refused: Option<String>,
}

/// `staging.retire`: for each unfinished task of `ask.repo` whose land target is `ask.branch`, clear
/// that target ([`jkb_core::transition::clear_land_target`]), drop a `branch=` naming a branch in
/// `ask.unrelated`, release a claim whose holder's session has ended, and put its status back to
/// `open` — its workflow phase, and so its design approval, untouched. Through the audited writers,
/// in the caller's one transaction, so `jkb undo` takes it all back. With `ask.apply` false the same
/// plan is answered and nothing is written: the caller runs this in a read.
///
/// Refused (answered with [`Retired::refused`], nothing done) for a branch the caller did not name
/// in `ask.unrelated`: a branch that shares history with trunk is moved with `task.land_target`,
/// never retired.
///
/// # Errors
/// [`crate::ErrorCode::Invalid`] for a malformed repository key or branch, or too many unrelated
/// branches; a database error.
pub fn retire(
    conn: &Connection,
    meta: Option<&jkb_core::WriteMeta>,
    ask: &RetireAsk,
) -> Result<Retired, ApiError> {
    check_name("repo key", &ask.repo)?;
    check_name("branch", &ask.branch)?;
    if ask.unrelated.len() > MAX_RETIRE_UNRELATED {
        return Err(crate::ApiError::with_code(
            crate::ErrorCode::Invalid,
            format!("at most {MAX_RETIRE_UNRELATED} unrelated branches a retirement"),
        ));
    }
    for b in &ask.unrelated {
        check_name("branch", b)?;
    }
    let mut out = Retired {
        repo: ask.repo.clone(),
        branch: ask.branch.clone(),
        applied: ask.apply && meta.is_some(),
        tasks: Vec::new(),
        refused: None,
    };
    if !ask.unrelated.contains(&ask.branch) {
        out.refused = Some(format!(
            "`{}` was not established to share no history with trunk, so it is not retired: a \
             staging branch that shares history is moved with `jkb task land-target`, and one \
             whose history could not be read is left alone",
            ask.branch
        ));
        return Ok(out);
    }
    let mut status_of = conn
        .prepare_cached("SELECT status, claimant_id FROM items WHERE id = ?1")
        .map_err(jkb_core::Error::from)?;
    let ids = jkb_core::location::tasks_in_repo(&ask.repo).evaluate(conn)?;
    let targets = transition::land_target_many(conn, &ids)?;
    let mut on_it: Vec<ItemIdRow> = Vec::new();
    for id in ids {
        if targets.get(&id) != Some(&ask.branch) {
            continue;
        }
        let (status, claimant): (Option<String>, Option<String>) = status_of
            .query_row([id.get()], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(jkb_core::Error::from)?;
        let status = status.unwrap_or_default();
        if jkb_types::TaskStatus::is_terminal_str(Some(status.as_str())) {
            continue;
        }
        on_it.push(ItemIdRow {
            id,
            status,
            claimant,
        });
    }
    let metas = item::get_many(conn, &on_it.iter().map(|r| r.id).collect::<Vec<_>>())?;
    let owner_alive = jkb_core::claude_session::owner_alive; // harness-leak: registry liveness
    for row in on_it {
        let Some(m) = metas.get(&row.id) else {
            continue;
        };
        let dropped_branch = tag::applications(conn, row.id)?
            .into_iter()
            .find(|(f, v)| f == jkb_core::location::FACET_BRANCH && ask.unrelated.contains(v))
            .map(|(_, v)| v);
        let released_claim = match &row.claimant {
            Some(owner) => {
                let ended = owner_alive(conn, &jkb_types::AgentId::parse(owner))?
                    .is_some_and(jkb_fsm::Fact::is_no);
                ended.then(|| owner.clone())
            }
            None => None,
        };
        let status_to = jkb_types::TaskStatus::Open.as_str().to_owned();
        if let Some(meta) = meta.filter(|_| ask.apply) {
            transition::clear_land_target(conn, meta, row.id)?;
            if let Some(b) = &dropped_branch {
                tag::remove(conn, meta, row.id, jkb_core::location::FACET_BRANCH, b)?;
            }
            if let Some(owner) = &released_claim {
                jkb_core::claim::release(conn, meta, row.id, owner)?;
            }
            if row.status != status_to {
                task::set_status(conn, meta, row.id, jkb_types::TaskStatus::Open)?;
            }
        }
        out.tasks.push(RetiredTask {
            uid: m.uid.clone(),
            title: item::title_of(m),
            cleared_target: true,
            dropped_branch,
            released_claim,
            status_from: row.status,
            status_to,
        });
    }
    Ok(out)
}

struct ItemIdRow {
    id: jkb_types::ItemId,
    status: String,
    claimant: Option<String>,
}
