//! The session verbs' database steps (tasks S6.4, `openspec/changes/jkb-message-queue/design-s6-4.md`).
//!
//! `jkb task start`/`work`/`abandon`/`sessions`/`gate` do git and filesystem work where they run and
//! their database work through these ops, so a verb run in the dev container does exactly what it
//! does on the host. Every step here is pure database work (design H4): the ops never read a
//! checkout, run a command or judge whether a process is alive — the caller does, and hands over what
//! it concluded and the owner it concluded it about, which each write re-checks (a compare-and-set)
//! in its own transaction.
//!
//! Each write goes through the task-write rules of stage 6.2 (`task_write`): under `jkb serve`'s
//! [`FileRoots`] a task filed outside the container's view is refused.
//!
//! The logic was the CLI's (`swap_claim`, the start and abandon transactions, `tasks_by_branch`,
//! `stored_gate`); it lives here now so the host CLI, which serves these ops in-process, and the
//! daemon cannot differ.

use std::collections::BTreeMap;

use jkb_core::lifecycle::{self, TaskEvent};
use jkb_core::location::{
    set_location_facets, valid_ref, Location, FACET_BRANCH, FACET_SWARM_LEAD,
};
use jkb_core::{claim, item, ns, tag, task, transition, WriteMeta};
use jkb_types::AgentId;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::tasks::{check_new_owner, check_owner, no_item, writable, writable_id, FileRoots};
use crate::{ApiError, ErrorCode};

/// The longest branch, repo key or land target a session op accepts, in bytes. Each is stored as a
/// facet value and a transition label.
pub const MAX_NAME_BYTES: usize = 255;

pub(crate) fn check_name(what: &str, value: &str) -> Result<(), ApiError> {
    if value.is_empty() || value.len() > MAX_NAME_BYTES || value.chars().any(char::is_control) {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            format!("a {what} of 1 to {MAX_NAME_BYTES} bytes with no control characters"),
        ));
    }
    Ok(())
}

/// What a session verb needs to know about one task before it touches git.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskState {
    /// The task's full uid.
    pub uid: String,
    /// Its status (`open`, `in_progress`, …).
    pub status: String,
    /// Every facet value it carries, by facet — a multi-map, as the tags are.
    pub tags: BTreeMap<String, Vec<String>>,
    /// Its review record — what the land gate reads (D52.7). Not a tag: tags are content a synced
    /// file can write. Absent from an older daemon, which reads as never reviewed: fail closed.
    #[serde(
        default,
        skip_serializing_if = "jkb_core::reviews::ReviewState::is_empty"
    )]
    pub review: jkb_core::reviews::ReviewState,
    /// Who holds its claim, if anyone.
    pub claim: Option<String>,
    /// Where its work lands, from its transition history.
    pub land_target: Option<String>,
    /// Why the lifecycle refuses to start this task **from its state** — the machine has no `start`
    /// edge out of it — which is what `task work` refuses with before it touches git. `None` when the
    /// state has one: whether its guard lets the task start depends on who asks, which only the write
    /// decides.
    pub start_refusal: Option<String>,
    /// Whether its status is terminal (`done`, `cancelled`).
    pub terminal: bool,
    /// Whether any subtask is unfinished — what holds a landing (D35).
    pub open_subtasks: bool,
    /// Whether this client may write the task at all — `false` for one filed outside `jkb serve`'s
    /// file roots. A verb that does git work before its write asks this first.
    pub writable: bool,
    /// Its live landing, if it has one — what tells `task landed` a task it may not land again from
    /// one it already landed (review rounds 9–10). Absent from an older daemon, which reads as no
    /// landing: nothing is then reported already landed. Boxed: `TaskState` rides in `Response`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<Box<LiveLanding>>,
    /// The designs granted to it as record edits (`design.grant_record`), by uid: what its designer
    /// may write though they are not its sprint's. Absent when none, and from an older daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub record_grants: Vec<String>,
}

/// Where a task's work landed, as far as its history says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveLanding {
    /// Grafted: this branch onto this destination.
    Grafted {
        /// The branch.
        branch: String,
        /// Where it landed.
        onto: String,
    },
    /// Merged as this pull request (`task close-merged`), which records no destination.
    Merged {
        /// The pull request.
        pr: i64,
        /// Whether it is an earlier repository's: merged before a forge move
        /// ([`jkb_core::repo_forge::retires`]), so it is shown marked and never linked.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        old_repository: bool,
    },
}

/// `task.facts`: what the session verbs read about a task, in one read.
///
/// # Errors
/// [`ErrorCode::NotFound`] for no such task, or a failed read.
pub fn facts(
    conn: &jkb_core::Conn<'_>,
    reference: &str,
    roots: Option<&FileRoots>,
) -> Result<TaskState, ApiError> {
    let id = task::resolve_ref(conn, reference)?.ok_or_else(|| no_item(reference))?;
    let writable = match writable(conn, reference, roots) {
        Ok(_) => true,
        Err(e) if e.code == ErrorCode::Forbidden => false,
        Err(e) => return Err(e),
    };
    let meta = item::get(conn, id)?.ok_or_else(|| no_item(reference))?;
    let mut tags: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (facet, value) in tag::applications(conn, id)? {
        tags.entry(facet).or_default().push(value);
    }
    let observed = task::observe(conn, id)?;
    let status = meta.status.clone().unwrap_or_default();
    let terminal = jkb_types::TaskStatus::is_terminal_str(Some(status.as_str()));
    let epoch = jkb_core::repo_forge::pr_epoch(conn, id)?;
    Ok(TaskState {
        uid: meta.uid,
        terminal,
        status,
        tags,
        review: jkb_core::reviews::state(conn, id)?,
        claim: claim::holder(conn, id)?,
        land_target: transition::land_target(conn, id)?,
        open_subtasks: !task::subtasks_all_terminal(conn, id)?,
        writable,
        landed: transition::current_landing(conn, id)?
            .and_then(
                |row| match (row.labels.branch, row.labels.onto, row.labels.pr_number) {
                    (Some(branch), Some(onto), _) => Some(LiveLanding::Grafted { branch, onto }),
                    (_, None, Some(pr)) => Some(LiveLanding::Merged {
                        pr,
                        old_repository: jkb_core::repo_forge::retires(epoch, row.id),
                    }),
                    _ => None,
                },
            )
            .map(Box::new),
        start_refusal: state_refusal(&observed, TaskEvent::Start),
        record_grants: jkb_core::design::record_grant::grants_of(conn, id)?,
    })
}

/// The machine's refusal of `event` that holds **whoever asks**: an event with no edge out of the
/// task's state. A guard's refusal is not one — the start guard asks who holds the claim against who
/// is asking, and these facts name nobody — so it is left to the write. Asked of the machine's own
/// verdict rather than a list of statuses beside it, so the two cannot disagree about which refusals
/// a caller may act on before it does anything.
fn state_refusal(observed: &lifecycle::TaskFacts, event: TaskEvent) -> Option<String> {
    match lifecycle::apply(observed, event) {
        undefined @ jkb_fsm::Outcome::Undefined { .. } => undefined.refusal(),
        _ => None,
    }
}

/// One of a repo's tasks, as `task.by_branch` indexes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchTask {
    /// The task's uid.
    pub uid: String,
    /// Its title ([`item::title_of`]). Empty from a daemon that predates the field.
    #[serde(default)]
    pub title: String,
    /// Its status.
    pub status: String,
    /// Where its work lands.
    pub onto: Option<String>,
}

/// `task.by_branch`: the repo's tasks (`repo=<repo>`), indexed by **every** branch each records — the
/// only link from a worktree back to its task (design D36.2). One read.
///
/// **Every task on a branch**, in id order, not one of them: two tasks can record the same branch, and
/// keeping whichever was indexed last had `task work` judge a batch spent from a finished task while a
/// live one still landed on it (stage-2 review, round 3).
///
/// # Errors
/// [`ErrorCode::Invalid`] for a malformed repo key, or a failed read.
pub fn by_branch(
    conn: &Connection,
    repo: &str,
) -> Result<BTreeMap<String, Vec<BranchTask>>, ApiError> {
    check_name("repo key", repo)?;
    let ids = jkb_core::location::tasks_in_repo(repo).evaluate(conn)?;
    let metas = item::get_many(conn, &ids)?;
    let tags = tag::applications_for(conn, &ids)?;
    let mut out: BTreeMap<String, Vec<BranchTask>> = BTreeMap::new();
    for id in ids {
        let Some(meta) = metas.get(&id) else { continue };
        let onto = transition::land_target(conn, id)?;
        for (facet, branch) in tags.get(&id).cloned().unwrap_or_default() {
            if facet != FACET_BRANCH {
                continue;
            }
            out.entry(branch).or_default().push(BranchTask {
                uid: meta.uid.clone(),
                title: item::title_of(meta),
                status: meta.status.clone().unwrap_or_default(),
                onto: onto.clone(),
            });
        }
    }
    Ok(out)
}

/// Where a task's work is: the facets `task start` and `task work` set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    /// The branch the work is on.
    pub branch: String,
    /// The repo key.
    pub repo: String,
    /// The branch it lands on, if one is recorded.
    #[serde(default)]
    pub onto: Option<String>,
}

impl Place {
    /// Bounded, and the branch and land target are names git can take — the check every other
    /// writer of a land target makes, so a value like `--upload-pack=…` is refused here rather than
    /// stored for `staging ls` and `task land` to trip on.
    fn check(&self) -> Result<(), ApiError> {
        check_name("branch", &self.branch)?;
        valid_ref(&self.branch)?;
        check_name("repo key", &self.repo)?;
        if let Some(onto) = &self.onto {
            check_name("land target", onto)?;
            valid_ref(onto)?;
        }
        Ok(())
    }

    fn labels(&self) -> transition::Labels {
        transition::Labels {
            branch: Some(self.branch.clone()),
            onto: self.onto.clone(),
            ..transition::Labels::default()
        }
    }
}

/// How a verb asks for a task's claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Take {
    /// The owner to hold it.
    pub owner: String,
    /// The owner the caller read and judged gone (or its own earlier self), cleared first — a
    /// compare-and-set: if the claim is no longer this, nothing is written. `None` when the caller
    /// read the task as unclaimed.
    #[serde(default)]
    pub displace: Option<String>,
}

/// What [`swap`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Swapped {
    /// The claim changed hands since the caller read it, and nothing was written.
    Lost,
    /// The task moved, and the `start` row in its history carries the labels.
    Recorded,
    /// The owner already had it started: the machine's start was idempotent, so no row was written.
    Unmoved,
}

/// Move the claim on `id` to `take.owner`, atomically against `take.displace`, through the lifecycle's
/// `start` — so starting a task is in its history, with who started it and where. [`Swapped::Lost`]
/// means the claim changed hands since the caller read it, and nothing was written: a claim that is
/// not `displace` (or, with no `displace`, any claim but `take.owner`'s own) was never judged by the
/// caller.
///
/// Clearing first is what lets a resumed session re-take its own claim under a new pid: the claim's
/// compare-and-set accepts only a free task or a byte-identical owner. Clearing only the *judged*
/// owner is what stops it throwing away a claim the caller never looked at.
fn swap(
    conn: &Connection,
    meta: &WriteMeta,
    id: jkb_types::ItemId,
    take: &Take,
    labels: &transition::Labels,
) -> Result<Swapped, ApiError> {
    // A session's live claim is never freed on the caller's word: displacing another owner's
    // `claude-session` claim needs the registry to show that session ended, as a reclaim does
    // (`claims::reclaim`). The registry is in this database, so the take judges it itself.
    if let Some(prev) = take.displace.as_deref().filter(|p| *p != take.owner) {
        if let Some(session) = AgentId::parse(prev).claude_session_id() {
            let state = jkb_core::claude_session::state(conn, session)?;
            if state != jkb_core::claude_session::SessionState::Ended {
                return Err(ApiError::with_code(
                    crate::ErrorCode::Invalid,
                    format!(
                        "it is held by `{prev}`, and the session registry does not show Claude \
                         session {session} ended ({}) — nothing was changed",
                        state.as_str()
                    ),
                ));
            }
        }
    }
    let judged = match &take.displace {
        Some(prev) => claim::clear_if(conn, meta, id, prev)?,
        None => claim::holder(conn, id)?.is_none_or(|c| c == take.owner),
    };
    if !judged {
        return Ok(Swapped::Lost);
    }
    let facts = lifecycle::TaskFacts {
        actor: Some(AgentId::parse(&take.owner)),
        ..task::observe(&jkb_core::Conn::of(conn, meta), id)?
    };
    let outcome = transition::perform(conn, meta, id, &facts, TaskEvent::Start, labels)?;
    match outcome.refusal() {
        // As the core error, so the wording is the one `jkb task start` always printed.
        Some(why) => Err(jkb_core::Error::from(jkb_types::Error::Validation(why)).into()),
        None if outcome.moved() => Ok(Swapped::Recorded),
        // An already-started task claimed by the same owner is idempotent: asking twice is not an
        // error (D48/S1.6), and nothing happened again, so the history has no row for it.
        None => Ok(Swapped::Unmoved),
    }
}

/// What `task.start` was asked. Exactly one of `take` and `keep`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartAsk {
    /// The task.
    pub uid: String,
    /// The claim to take.
    #[serde(default)]
    pub take: Option<Take>,
    /// The claim the caller found and keeps — a live session it is standing inside. The write happens
    /// only while the task is still held by exactly this owner.
    #[serde(default)]
    pub keep: Option<String>,
    /// Where the work is.
    pub place: Place,
}

/// `task.start`: take the claim (unless kept), record where the work is, and put it in the task's
/// history — one transaction, as `jkb task start` always was. Returns `false`, having written nothing,
/// when the claim changed hands since the caller read it.
///
/// **One row per action.** When the start moved the task, its `start` row already carries the branch
/// and land target, so nothing more is written; a `note` after it repeated the same labels with no
/// agent and `from == to`, and `jkb task why` showed one start as two entries. The `note` is written
/// only when no transition row was: a kept claim, or a re-start the machine found idempotent.
///
/// **Starting a lead starts its group** ([`start_group`]): every unfinished task whose
/// `swarm-lead=` names this one is started in the same transaction with the same owner and place,
/// or nothing is written. An ad-hoc swarm run that skipped the per-task starts landed its non-leads
/// unrecorded twice (2027-01-01); a rule every caller must remember is now the callee's.
///
/// # Errors
/// [`ErrorCode::NotFound`]/[`ErrorCode::Forbidden`] for the task, [`ErrorCode::Invalid`] for a
/// malformed field, a task the lifecycle will not start, or a group member that cannot be started
/// with it, or a failed write.
pub fn start(
    conn: &Connection,
    meta: &WriteMeta,
    ask: &StartAsk,
    roots: Option<&FileRoots>,
) -> Result<bool, ApiError> {
    ask.place.check()?;
    let id = writable(conn, &ask.uid, roots)?;
    let labels = ask.place.labels();
    let (recorded, owner) = match (&ask.take, &ask.keep) {
        (Some(take), None) => {
            check_new_owner(&take.owner)?;
            let recorded = match swap(conn, meta, id, take, &labels)? {
                Swapped::Lost => return Ok(false),
                Swapped::Recorded => true,
                Swapped::Unmoved => false,
            };
            (recorded, take.owner.as_str())
        }
        (None, Some(kept)) => {
            check_owner(kept)?;
            if claim::holder(conn, id)?.as_deref() != Some(kept.as_str()) {
                return Ok(false);
            }
            (false, kept.as_str())
        }
        _ => {
            return Err(ApiError::with_code(
                ErrorCode::Invalid,
                "a start takes a claim or keeps one: exactly one of `take` and `keep`",
            ))
        }
    };
    // Through the one location-facet writer, as `task.take` does. The branch and its land target are
    // also labels on a transition, so there is no second store to keep in step.
    locate_id(conn, meta, id, &ask.place)?;
    if !recorded {
        let facts = task::observe(&jkb_core::Conn::of(conn, meta), id)?;
        transition::note(conn, meta, id, &facts, &labels)?;
    }
    start_group(conn, meta, id, &ask.uid, owner, &ask.place, roots)?;
    Ok(true)
}

/// Start every unfinished member of `lead`'s swarm group ([`task::group_members`]) as the lead was
/// started: claimed by `owner`, at `place`, through the lifecycle's `start`, with a `note` where the
/// member was already started by that owner — so a member's history reads as if it had been started
/// by hand. **All or nothing**: a member held by another owner, filed outside `roots`, naming two
/// leads, or refused by the lifecycle fails the whole op with [`ErrorCode::Invalid`], and the op's
/// transaction rolls back, the lead's own start with it. A group is never half-started.
///
/// The members are written under the authorization of the lead's start: the one dispatch checked the
/// caller against the lead and the owner against the caller, and a member is in the group only by
/// naming that lead. No claim is displaced: a member some other owner holds refuses the start.
fn start_group(
    conn: &Connection,
    meta: &WriteMeta,
    lead: jkb_types::ItemId,
    lead_ref: &str,
    owner: &str,
    place: &Place,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    let labels = place.labels();
    let take = Take {
        owner: owner.to_owned(),
        displace: None,
    };
    for member in task::group_members(conn, lead)? {
        let uid = item::get(conn, member)?.map(|m| m.uid).unwrap_or_default();
        let refuse = |why: &str| {
            ApiError::with_code(
                ErrorCode::Invalid,
                format!(
                    "task {uid} is in {lead_ref}'s group ({FACET_SWARM_LEAD}=) but {why}; nothing \
                     was changed"
                ),
            )
        };
        let leads = tag::applications(conn, member)?
            .into_iter()
            .filter(|(facet, _)| facet == FACET_SWARM_LEAD)
            .count();
        if leads > 1 {
            return Err(refuse(&format!(
                "names {leads} group leads, and a task is in one group"
            )));
        }
        if let Err(e) = writable_id(conn, member, &uid, roots) {
            return Err(refuse(&format!("cannot be written here: {}", e.message)));
        }
        if let Some(holder) = claim::holder(conn, member)?.filter(|h| h != owner) {
            return Err(refuse(&format!("is held by `{holder}`")));
        }
        let recorded = match swap(conn, meta, member, &take, &labels) {
            Ok(Swapped::Recorded) => true,
            Ok(Swapped::Unmoved) => false,
            Ok(Swapped::Lost) => return Err(refuse("its claim changed hands")),
            Err(e) => return Err(refuse(&format!("cannot be started: {}", e.message))),
        };
        locate_id(conn, meta, member, place)?;
        if !recorded {
            let facts = task::observe(&jkb_core::Conn::of(conn, meta), member)?;
            transition::note(conn, meta, member, &facts, &labels)?;
        }
    }
    Ok(())
}

/// What `task.take` was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TakeAsk {
    /// The task.
    pub uid: String,
    /// The claim.
    pub take: Take,
    /// Where the work will be; the land target is required.
    pub place: Place,
}

/// `task.take`: `jkb task work`'s claim — the `start` transition, compare-and-set against the owner the
/// caller judged. `false` when the claim changed hands, with nothing written.
///
/// **The start carries no branch and no land target.** Nothing is there yet; [`locate`] labels the
/// history once the worktree exists. Labelled here, a run that then failed its git work left the
/// task's history naming a branch nobody made — which `close-merged` and `task pr` then looked for,
/// holding the task for ever (stage-2 review, round 3).
///
/// **The location is judged here and written later** ([`locate`], once the worktree exists). Every
/// refusal of it — a malformed place, a facet write the store refuses — comes now, while there is
/// nothing to undo: the facets are written for trial inside a savepoint, and the trial is rolled
/// back whether or not they were accepted. Written for real here, a run that then failed
/// its git work left the task pointing at a branch nobody made and unlinked from the one it had
/// (stage-2 review, round 2); refused only after the worktree was made, it left a claim on a
/// checkout no verb could find its task from (round 1).
///
/// # Errors
/// As [`start`].
pub fn take(
    conn: &Connection,
    meta: &WriteMeta,
    ask: &TakeAsk,
    roots: Option<&FileRoots>,
) -> Result<bool, ApiError> {
    check_new_owner(&ask.take.owner)?;
    ask.place.check()?;
    if ask.place.onto.is_none() {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            "a session's claim records where its work lands",
        ));
    }
    let id = writable(conn, &ask.uid, roots)?;
    trial_locate(conn, meta, id, &ask.place)?;
    Ok(swap(conn, meta, id, &ask.take, &transition::Labels::default())? != Swapped::Lost)
}

/// Write the place and undo the write, whether or not it was accepted: the refusal is the write's
/// own, as a real write would get it.
fn trial_locate(
    conn: &Connection,
    meta: &WriteMeta,
    id: jkb_types::ItemId,
    place: &Place,
) -> Result<(), ApiError> {
    conn.execute_batch("SAVEPOINT trial_locate")
        .map_err(jkb_core::Error::from)?;
    let tried = locate_id(conn, meta, id, place);
    let undone = conn
        .execute_batch("ROLLBACK TO trial_locate; RELEASE trial_locate")
        .map_err(|e| ApiError::from(jkb_core::Error::from(e)));
    // The trial's own failure is the one to report: one that aborted the whole transaction (a full
    // disk) also takes the savepoint with it, and "no such savepoint" would say nothing.
    tried.and(undone)
}

/// `task.locate`: record where `owner`'s work on a task is — the facets are *set*, not added, since a
/// second value would be a contradiction (D36.6) — and, when the branch or land target differs from what
/// the history last said, a `note` carrying them, so the history names where the work is once it is
/// there. **Only while `owner` holds the claim**: `false`, with nothing written, when it does not, so a
/// run displaced by another cannot overwrite the location its successor recorded.
///
/// # Errors
/// As [`start`].
pub fn locate(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    owner: &str,
    place: &Place,
    roots: Option<&FileRoots>,
) -> Result<bool, ApiError> {
    check_owner(owner)?;
    place.check()?;
    let id = writable(conn, uid, roots)?;
    if claim::holder(conn, id)?.as_deref() != Some(owner) {
        return Ok(false);
    }
    let facts = task::observe(&jkb_core::Conn::of(conn, meta), id)?;
    locate_id(conn, meta, id, place)?;
    let branch_known = transition::latest_with_branch(conn, id)?
        .and_then(|r| r.labels.branch)
        .as_deref()
        == Some(place.branch.as_str());
    let onto_known = place.onto.is_none() || transition::land_target(conn, id)? == place.onto;
    if !(branch_known && onto_known) {
        transition::note(conn, meta, id, &facts, &place.labels())?;
    }
    Ok(true)
}

fn locate_id(
    conn: &Connection,
    meta: &WriteMeta,
    id: jkb_types::ItemId,
    place: &Place,
) -> Result<(), ApiError> {
    set_location_facets(
        conn,
        meta,
        id,
        &Location {
            branch: Some(&place.branch),
            repo: Some(&place.repo),
            onto: place.onto.as_deref(),
        },
    )?;
    Ok(())
}

/// What `task.abandon` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Abandoned {
    /// Whether the task is free of claims afterwards — the judged claim was released, or had already
    /// gone. `false` means someone the caller never judged holds it, and it was left alone.
    pub released: bool,
    /// Whether the task was reopened.
    pub reopened: bool,
    /// Its status afterwards.
    pub status: String,
}

/// `task.abandon`: release the claim the caller judged and reopen the task, unless it has finished.
///
/// The claim is the one the caller **observed** before its git work (`observed`), cleared as a
/// compare-and-set: a claim taken in the meantime belongs to a worker this verb never judged, so
/// nothing is changed and that is reported. A judged claim that has simply gone, with nobody holding
/// the task, is no reason to stop. The status is re-read here, so a task that finished while
/// the caller was removing a worktree is left alone — the lifecycle has no `abandon` out of a terminal
/// status, and its refusal is the one answer.
///
/// # Errors
/// As [`start`].
pub fn abandon(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    observed: Option<&str>,
    roots: Option<&FileRoots>,
) -> Result<Abandoned, ApiError> {
    if let Some(o) = observed {
        check_owner(o)?;
    }
    let id = writable(conn, uid, roots)?;
    let current = |conn: &Connection| -> Result<String, ApiError> {
        Ok(item::get(conn, id)?
            .and_then(|m| m.status)
            .unwrap_or_default())
    };
    let unchanged = |conn: &Connection, released: bool| -> Result<Abandoned, ApiError> {
        Ok(Abandoned {
            released,
            reopened: false,
            status: current(conn)?,
        })
    };
    match observed {
        // No claim was observed, but one exists now: its holder was never judged.
        None if claim::holder(conn, id)?.is_some() => return unchanged(conn, false),
        // The judged claim is not there any more. Someone else holds the task now, or nobody does: a
        // concurrent reclaim or abandon cleared it, and then the task is reopened as asked — telling
        // the operator another worker holds a task nobody holds would strand it `in_progress`.
        Some(prev)
            if !claim::clear_if(conn, meta, id, prev)? && claim::holder(conn, id)?.is_some() =>
        {
            return unchanged(conn, false)
        }
        _ => {}
    }
    let facts = lifecycle::TaskFacts {
        // Stated by the caller, which is entitled to state it: it refused a checkout it could not
        // prove clean unless the operator passed `--force`, which is the operator supplying the fact
        // (the same decision the removal record's `accept_dirty` carries). A client of `jkb serve`
        // states it the same way; that grants nothing it lacks, since `task.set` already sets any
        // status (6.2).
        work_dirty: jkb_fsm::Fact::No,
        ..task::observe(&jkb_core::Conn::of(conn, meta), id)?
    };
    let outcome = transition::perform(
        conn,
        meta,
        id,
        &facts,
        TaskEvent::Abandon,
        &transition::Labels::default(),
    )?;
    if outcome.refusal().is_some() {
        return unchanged(conn, true);
    }
    Ok(Abandoned {
        released: true,
        reopened: true,
        status: current(conn)?,
    })
}

/// `repo.gate`: the gate command stored for `repo` (`repos/<repo>`'s metadata, the repository
/// resolved in any ASCII case by `jkb_core::protected::repo_namespace`), if any.
///
/// Read-only through the daemon, deliberately (decision A): a stored gate is a shell command the host
/// runs, so a client may read it — to run it itself, where it is — but never store one. Storing stays a
/// host command.
///
/// # Errors
/// [`ErrorCode::Invalid`] for a malformed repo key, or a failed read.
pub fn gate(conn: &Connection, repo: &str) -> Result<Option<String>, ApiError> {
    check_name("repo key", repo)?;
    let Some(id) = jkb_core::protected::repo_namespace(conn, repo)? else {
        return Ok(None);
    };
    Ok(ns::get_metadata(conn, id)?.and_then(|m| {
        m.get("gate")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    }))
}

/// A landing's stated place: the branch that landed, where, and the branch's own tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Landed {
    /// The branch that landed.
    pub branch: String,
    /// The branch it landed on.
    pub onto: String,
    /// The branch's tip at the graft, recorded so a later reader can tell this landing from one of a
    /// namesake branch.
    #[serde(default)]
    pub head: Option<String>,
    /// The gate the graft ran (`fast`/`full`, or `recorded` from the daemon's own record alone);
    /// absent from a lander that predates tiers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<jkb_types::Gate>,
    /// The commit the graft left the staging branch at: what CI runs on when it is pushed. A full
    /// commit id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    /// How long the graft's gate ran, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_secs: Option<u64>,
    /// The check run that vouched for a [`jkb_types::Gate::Recorded`] landing. Never on the wire: only
    /// the daemon's own record of a land runner's landing sets it, from the row it admitted
    /// (`land::record_finish`), so a `task.landed` caller can state neither it nor, without it, the
    /// `recorded` tier ([`Landed::check`]).
    #[serde(skip)]
    pub check_run: Option<i64>,
    /// The retired forge slug a client one build older still sends from its `origin`: accepted and
    /// ignored, never stored (the forge is the operator's pin, `repo.forge`), and never sent.
    #[serde(default, skip_serializing)]
    pub forge: RetiredForge,
    /// The switches the landing was run with that bypass a check — stated by the caller, as every
    /// fact here is, so the dispatch can refuse them to anyone but the operator
    /// (`rbac::authorize`). Omitted when none is set, so an ordinary landing serializes exactly as
    /// it did before the field existed.
    #[serde(default, skip_serializing_if = "LandBypass::is_none")]
    pub bypass: LandBypass,
    /// The repository the landing is made in — the key of the checkout the client grafts in —
    /// stated so the dispatch reads the protected branches of the repository actually landed in,
    /// not only of the task's own `repo=` tags, which any writer of the task may change. `None` from
    /// a client older than the field, which the dispatch refuses to anyone but the operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// [`Landed::forge`]: whatever an older client sent, read and dropped, so its landing is not
/// refused by `deny_unknown_fields`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetiredForge;

impl<'de> Deserialize<'de> for RetiredForge {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(d)?;
        Ok(Self)
    }
}

/// The `jkb task land` switches that skip a check the landing otherwise passes. Each is the
/// operator's alone: the dispatch refuses a landing stating any of them to every other role.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // a command's switches, not state
pub struct LandBypass {
    /// `--no-gate`: no gate ran.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_gate: bool,
    /// `--no-review`: the review gate is waived.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_review: bool,
    /// `--gate-on-host`: the gate ran on the host, outside the container.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gate_on_host: bool,
    /// `--gate '<cmd>'`: the caller wrote the gate command, replacing the stored one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inline_gate: bool,
    /// No switch, but no gate was given, stored or detected either: the landing goes ungated, as
    /// `--no-gate` would.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_gate_found: bool,
}

impl LandBypass {
    /// Nothing is skipped: an ordinary landing.
    #[must_use]
    pub fn is_none(&self) -> bool {
        self.names().is_empty() && !self.no_gate_found
    }

    /// The flags set, spelled as `jkb task land` takes them ([`Self::no_gate_found`] is no flag).
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        [
            (self.no_gate, "--no-gate"),
            (self.no_review, "--no-review"),
            (self.gate_on_host, "--gate-on-host"),
            (self.inline_gate, "--gate"),
        ]
        .into_iter()
        .filter_map(|(set, name)| set.then_some(name))
        .collect()
    }
}

impl Landed {
    /// A landing of `branch` onto `onto` at `head`, with no tier, post or gate time recorded, no
    /// bypass switch and no repository stated.
    #[must_use]
    pub fn new(branch: &str, onto: &str, head: Option<String>) -> Self {
        Self {
            branch: branch.to_owned(),
            onto: onto.to_owned(),
            head,
            gate: None,
            post: None,
            gate_secs: None,
            check_run: None,
            forge: RetiredForge,
            bypass: LandBypass::default(),
            repo: None,
        }
    }

    fn check(&self) -> Result<(), ApiError> {
        check_name("branch", &self.branch)?;
        valid_ref(&self.branch)?;
        check_name("land target", &self.onto)?;
        valid_ref(&self.onto)?;
        if let Some(repo) = &self.repo {
            check_name("repo key", repo)?;
        }
        // The tier and its vouching run come together: `recorded` is the daemon's own record of a
        // landing it admitted on a check run, never a tier a caller states.
        match (self.gate, self.check_run) {
            (Some(jkb_types::Gate::Recorded), None) => {
                return Err(ApiError::with_code(
                    ErrorCode::Invalid,
                    "a `recorded` landing is recorded by jkb's land runner, which names the check \
                     run it was admitted on; state the gate the graft ran (`fast` or `full`)",
                ))
            }
            (gate, Some(run)) if gate != Some(jkb_types::Gate::Recorded) => {
                return Err(ApiError::with_code(
                    ErrorCode::Invalid,
                    format!("only a recorded landing names a check run, not #{run}"),
                ))
            }
            _ => {}
        }
        if let Some(head) = &self.head {
            if !(4..=64).contains(&head.len()) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ApiError::with_code(
                    ErrorCode::Invalid,
                    "a head is a commit id: 4 to 64 hex digits",
                ));
            }
        }
        if let Some(post) = &self.post {
            if !matches!(post.len(), 40 | 64) || !post.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ApiError::with_code(
                    ErrorCode::Invalid,
                    "a post is a full commit id: 40 or 64 hex digits",
                ));
            }
        }
        Ok(())
    }

    fn labels(&self) -> transition::Labels {
        transition::Labels {
            branch: Some(self.branch.clone()),
            onto: Some(self.onto.clone()),
            ref_commit: self.head.clone(),
            gate: self.gate,
            post: self.post.as_deref().map(str::to_ascii_lowercase),
            gate_secs: self.gate_secs,
            check_run: self.check_run,
            ..transition::Labels::default()
        }
    }
}

/// What a landing op did to the task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Landing {
    /// The landing moved the task.
    pub moved: bool,
    /// Why not, when it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// Its status afterwards.
    pub status: String,
}

fn landing(
    conn: &Connection,
    id: jkb_types::ItemId,
    refusal: Option<String>,
) -> Result<Landing, ApiError> {
    Ok(Landing {
        moved: refusal.is_none(),
        refusal,
        status: item::get(conn, id)?
            .and_then(|m| m.status)
            .unwrap_or_default(),
    })
}

/// `task.land`: `jkb task land`'s record — the task is done and its claim free, through the
/// lifecycle's `land`, labelled with where it landed. The graft, the gate and the disposal are the
/// caller's, done before this, and the facts they established are **stated** here: that is what the
/// caller is for, and it grants a client nothing `task.set --status done` does not (6.2). The status
/// is re-read in this transaction, so a task cancelled while the gate ran stays cancelled — the
/// refusal says so.
///
/// # Errors
/// [`ErrorCode::NotFound`]/[`ErrorCode::Forbidden`] for the task, [`ErrorCode::Invalid`] for a
/// malformed place, or a failed write.
pub fn land(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    landed: &Landed,
    roots: Option<&FileRoots>,
) -> Result<Landing, ApiError> {
    land_via(conn, meta, uid, landed, roots, None)
}

/// [`land`], for a landing a session's grant admitted: `via` is recorded on the workflow's `landed`
/// row. The caller decided it, as it asked who may land ([`via_for_landing`]).
///
/// # Errors
/// As [`land`].
pub fn land_via(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    landed: &Landed,
    roots: Option<&FileRoots>,
    via: Option<&jkb_core::workflow::store::Via>,
) -> Result<Landing, ApiError> {
    use jkb_fsm::Fact;
    let id = land_check(conn, uid, landed, roots)?;
    let facts = lifecycle::TaskFacts {
        session_exists: Fact::Yes,
        work_dirty: Fact::No,
        has_commits: Fact::Yes,
        target_ready: Fact::Yes,
        review_waived: Fact::Yes,
        ..task::observe(&jkb_core::Conn::of(conn, meta), id)?
    };
    let outcome = transition::perform_via(
        conn,
        meta,
        id,
        &facts,
        TaskEvent::Land,
        &landed.labels(),
        via,
    )?;
    landing(conn, id, outcome.refusal())
}

/// The session grant that admits `principal` landing `uid` as `landed` states it, when one does: the
/// one resolver asked for the caller ([`jkb_core::workflow::store::current_for`]), and the grant
/// recorded only when the task's own strategy would have refused the caller. Asked in the landing's
/// own transaction, after admission asked the same.
///
/// # Errors
/// An unknown task; an unreadable strategy; a database error.
pub fn via_for_landing(
    conn: &jkb_core::Conn<'_>,
    principal: &crate::rbac::Principal,
    uid: &str,
    landed: &Landed,
) -> Result<Option<jkb_core::workflow::store::Via>, ApiError> {
    use jkb_core::workflow::store as wf;
    if principal.is_operator() || principal.grant_session().is_none() {
        return Ok(None);
    }
    let Some(id) = jkb_core::item::id_for_uid(conn, uid)? else {
        return Ok(None);
    };
    let current = wf::current_for(
        conn,
        id,
        &wf::Caller {
            session: principal.grant_session(),
            landing_repo: landed.repo.as_deref(),
        },
    )?;
    Ok(current.land_via(&principal.roles).cloned())
}

/// `task.land_check`: what [`land`] refuses before it records anything — a malformed payload, and a
/// task filed where this client may not write — with nothing recorded. [`land`] calls it, so the two
/// cannot drift. Who may land at all is not here: that is `rbac::authorize`'s, asked of both ops at
/// admission with the same payload.
///
/// # Errors
/// The payload is malformed, the task is unknown, or it is filed outside this client's roots.
pub fn land_check(
    conn: &Connection,
    uid: &str,
    landed: &Landed,
    roots: Option<&FileRoots>,
) -> Result<jkb_types::ItemId, ApiError> {
    landed.check()?;
    writable(conn, uid, roots)
}

/// `task.landed`: a landing somebody else performed — the merge queue's graft — recorded for one task
/// on the landed branch, through the lifecycle's `observed_landed`.
///
/// `landed_elsewhere` is stated by the caller, which performed and gated the graft. **A guard's
/// refusal still records the landing** (a group task held for an open subtask), as an
/// `observed_landed` entry that moves nothing: nothing re-runs this, and without it `close-merged`
/// would find no landing at all. An event the machine does not define from the task's state — an
/// abandoned task, which keeps `branch=` — records nothing, so an abandoned batch is not revived.
///
/// # Errors
/// As [`land`].
pub fn landed(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    landed: &Landed,
    roots: Option<&FileRoots>,
) -> Result<Landing, ApiError> {
    landed_via(conn, meta, uid, landed, roots, None)
}

/// [`landed`], for a landing a session's grant admitted: `via` is recorded on the workflow's `landed`
/// row ([`via_for_landing`], or the landing record's own re-ask at finish).
///
/// # Errors
/// As [`land`].
pub fn landed_via(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    landed: &Landed,
    roots: Option<&FileRoots>,
    via: Option<&jkb_core::workflow::store::Via>,
) -> Result<Landing, ApiError> {
    use jkb_fsm::Fact;
    landed.check()?;
    let id = writable(conn, uid, roots)?;
    let facts = lifecycle::TaskFacts {
        landed_elsewhere: Fact::Yes,
        ..task::observe(&jkb_core::Conn::of(conn, meta), id)?
    };
    let labels = landed.labels();
    let outcome = transition::perform_via(
        conn,
        meta,
        id,
        &facts,
        TaskEvent::ObservedLanded,
        &labels,
        via,
    )?;
    transition::observed(conn, meta, id, &facts, &outcome, &labels)?;
    landing(conn, id, outcome.refusal())
}

/// One open must-fix finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
}

/// What a review's namespaces hold, as the land gate reads them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFindings {
    /// Every finding item found, whatever its priority or status. Zero means the namespaces resolved
    /// to nothing — **not** that the review was clean.
    pub total: usize,
    /// How many are open and must-fix (priority 1 or higher, not finished).
    pub open_count: usize,
    /// The first [`MAX_LISTED_FINDINGS`] of them.
    pub open_must_fix: Vec<ReviewFinding>,
    /// Each recorded round among the namespaces, oldest recording first, as it stood when recorded —
    /// what the land gate's last-round clause and the workflow's repetition rule read (D52.6).
    #[serde(default)]
    pub rounds: Vec<ReviewRound>,
    /// Whether `rounds` was reported at all. An older daemon omits both, and a gate that read the
    /// empty list as "no round found a must-fix" would fail open.
    #[serde(default)]
    pub rounds_reported: bool,
}

/// One review round ([`jkb_core::workflow::store::Round`]) as `task.review_findings` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRound {
    /// Its findings namespace.
    pub ns: String,
    /// Its recording order.
    pub filed: i64,
    /// How many must-fix findings it held when recorded, at any status since.
    pub must_fix: usize,
    /// The files its must-fix findings name.
    pub areas: Vec<String>,
}

/// The most namespaces one `task.review_findings` names.
pub const MAX_REVIEW_NAMESPACES: usize = 64;

/// The most open findings one answer lists.
pub const MAX_LISTED_FINDINGS: usize = 100;

/// The most finding items one answer examines. A review holds tens; a client naming a whole tree is
/// refused rather than served every task body in it.
pub const MAX_EXAMINED_FINDINGS: usize = 10_000;

/// The longest finding title one answer carries.
pub const MAX_FINDING_TITLE_CHARS: usize = 200;

/// `task.review_findings`: the findings under `namespaces` (every recorded review of a task).
///
/// **Open must-fix** is every finding a recorded round held as must-fix when it was recorded
/// ([`jkb_core::reviews::must_fix_findings`]) that is not yet finished — whatever its priority or
/// placement reads now, because both are task content the implementer under review can edit. Nothing
/// live under a **recorded** round counts: a line synced into a mounted round's `tasks.md`, or a task
/// placed beside the findings, is content too (review round 2), and a finding that matters after a
/// round was recorded is another round. A namespace no review recorded has no snapshot, so it is read
/// live (priority 1 or above, unfinished) — what a filing is before it is recorded; the land gate only
/// ever asks about recorded ones.
///
/// A **typed** scope, never a namespace interpolated into the DSL: a path with `,` in it split into two
/// scopes that matched nothing, which is indistinguishable from "clean" unless the total is known too
/// — which is why it is returned. Terminal statuses are filtered here, not by `is:ready`: a
/// **blocked** must-fix finding must still block.
///
/// # Errors
/// [`ErrorCode::Invalid`] for too many or malformed namespaces, or a failed read.
pub fn review_findings(
    conn: &Connection,
    namespaces: &[String],
) -> Result<ReviewFindings, ApiError> {
    use jkb_core::query::{Query, Scope};
    if namespaces.len() > MAX_REVIEW_NAMESPACES {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            format!("at most {MAX_REVIEW_NAMESPACES} review namespaces"),
        ));
    }
    for n in namespaces {
        check_name("review namespace", n)?;
    }
    if namespaces.is_empty() {
        return Ok(ReviewFindings {
            rounds_reported: true,
            ..ReviewFindings::default()
        });
    }
    let query = Query {
        kind: Some("task".to_owned()),
        scope: Scope::Union(namespaces.iter().cloned().map(Scope::Subtree).collect()),
        ..Query::default()
    };
    let live = query.evaluate(conn)?;
    let snapshot = jkb_core::reviews::must_fix_findings(conn, namespaces)?;
    let recorded: Vec<String> = jkb_core::reviews::rounds_in(conn, namespaces)?
        .into_iter()
        .map(|r| r.ns)
        .collect();
    let unrecorded: Vec<Scope> = namespaces
        .iter()
        .filter(|n| !recorded.contains(n))
        .cloned()
        .map(Scope::Subtree)
        .collect();
    let read_live = if unrecorded.is_empty() {
        Vec::new()
    } else {
        Query {
            kind: Some("task".to_owned()),
            scope: Scope::Union(unrecorded),
            ..Query::default()
        }
        .evaluate(conn)?
    };
    let mut ids = live.clone();
    ids.extend(snapshot.iter().copied().filter(|id| !live.contains(id)));
    if ids.len() > MAX_EXAMINED_FINDINGS {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            format!(
                "the review namespaces {} hold {} tasks, and a review holds at most \
                 {MAX_EXAMINED_FINDINGS} — a recorded round names something that is not a review. \
                 A recorded round is append-only (a review happened), so nothing removes it: land \
                 this task with `jkb task land <uid> --no-review`, which records the waiver on it",
                namespaces.join(", "),
                ids.len()
            ),
        ));
    }
    let metas = item::get_many(conn, &ids)?;
    let mut out = ReviewFindings {
        total: ids.len(),
        rounds: jkb_core::workflow::store::rounds_in(conn, namespaces)?
            .into_iter()
            .map(|r| ReviewRound {
                ns: r.ns,
                filed: r.filed,
                must_fix: r.must_fix,
                areas: r.areas,
            })
            .collect(),
        rounds_reported: true,
        ..ReviewFindings::default()
    };
    for id in ids {
        let Some(m) = metas.get(&id) else { continue };
        let status = m.status.as_deref().unwrap_or("open");
        let must_fix = snapshot.contains(&id)
            || (read_live.contains(&id) && m.priority.unwrap_or(i64::MAX) <= 1);
        if jkb_types::TaskStatus::is_terminal_str(Some(status)) || !must_fix {
            continue;
        }
        out.open_count += 1;
        if out.open_must_fix.len() < MAX_LISTED_FINDINGS {
            out.open_must_fix.push(ReviewFinding {
                uid: m.uid.clone(),
                title: item::title_of(m)
                    .chars()
                    .take(MAX_FINDING_TITLE_CHARS)
                    .collect(),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
