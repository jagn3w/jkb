//! The session verbs — `jkb task start`, `work`, `abandon`, `sessions` and `gate` — as clients of the
//! typed operations (tasks S6.4, `openspec/changes/jkb-message-queue/design-s6-4.md`).
//!
//! Each does its git and filesystem work where it runs and its database work through a [`Backend`]
//! ([`Kb`]): the host CLI's in-process one, or `jkb serve` from the dev container — the same code
//! either way, as for every ported command. The rules these verbs follow are unchanged by the move;
//! what changed is only where each database step runs (`jkb_api::sessions`), and that every write the
//! verbs make is now a compare-and-set on the owner they judged.
//!
//! `start`, `work`, `abandon`, `sessions` and the gate read run in both modes; the worktree-removal
//! records and the sweep's lease are ops too (stage 3, `archive::Stores`). Storing a gate stays on the
//! host (decision A). `land` and `landed` are served as ops too (stage 4): their git and gate run
//! where the command runs, the land lock is the `land:<repo>` lease ([`LandLease`]), and a gate given
//! or found there is run and never stored.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use jkb_api::removals::{Removal, RemovalRecord};
use jkb_api::sessions::{
    Abandoned, BranchTask, Landed, Landing, Place, ReviewFindings, StartAsk, Take, TakeAsk,
    TaskState,
};
use jkb_api::{Backend, Request, Response, SessionStateIs};
use jkb_types::AgentId;

use crate::ops_cli::{daemon_lacks_op, op_error, unexpected, Ops};
use crate::{archive, branch_fate, gitrepo, owner, presence, repo, session, BranchFate};

/// What recording a landing made of one task ([`Kb::landed`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Recorded, and the task moved.
    Recorded,
    /// Recorded, but a guard held the task — open subtasks, say.
    Held(String),
    /// Nothing recorded: the task is already `done`, and this is not a landing to repeat.
    Already,
    /// Nothing recorded: this caller may not land it.
    Refused(String),
}

/// The database, through whichever backend serves this command.
#[derive(Clone, Copy)]
pub(crate) struct Kb<'a> {
    backend: &'a dyn Backend,
    remote: bool,
}

impl<'a> Kb<'a> {
    /// Serves through `backend`, in this process.
    pub(crate) const fn new(backend: &'a dyn Backend) -> Self {
        Self {
            backend,
            remote: false,
        }
    }

    /// Serves through `backend` as if it were `jkb serve`: a test's stand-in daemon.
    #[cfg(test)]
    pub(crate) const fn remote(backend: &'a dyn Backend) -> Self {
        Self {
            backend,
            remote: true,
        }
    }

    /// Whether this serves through `jkb serve` rather than in this process.
    pub(crate) const fn is_remote(&self) -> bool {
        self.remote
    }

    /// Serves through whatever `ops` serves through — `jkb serve`, in remote mode.
    pub(crate) fn from_ops(ops: &Ops<'a>) -> Self {
        Self {
            backend: ops.backend(),
            remote: ops.is_remote(),
        }
    }

    pub(crate) fn call(&self, request: Request) -> Result<Response> {
        let op = request.op();
        self.backend
            .call(request)
            .map_err(|e| op_error(e, self.remote, op))
    }

    /// [`Kb::call`], answering the op's own error, so the caller can tell a refusal from a failure.
    pub(crate) fn try_call(&self, request: Request) -> Result<Response, jkb_api::ApiError> {
        self.backend.call(request)
    }

    /// The owner to claim as when none was named: the one `jkb serve` holds this call's claims to when
    /// an attestation ticket vouches for it (its Claude session's, `role.whoami`), else this process's
    /// own ([`owner::preferred_owner`]). In-process there is no ticket, so nothing is asked.
    pub(crate) fn default_owner(&self) -> Result<String> {
        if self.remote {
            if let Response::WhoAmI { whoami } = self.call(Request::RoleWhoami {})? {
                if let Some(owner) = whoami.owner {
                    return Ok(owner);
                }
            }
        }
        Ok(owner::preferred_owner())
    }

    /// `task.facts`.
    pub(crate) fn facts(&self, uid: &str) -> Result<TaskState> {
        match self.call(Request::TaskFacts {
            uid: uid.to_owned(),
        })? {
            Response::TaskState { state } => Ok(state),
            other => unexpected("task.facts", &other),
        }
    }

    /// `task.facts`, refused when this client may not write the task — asked by a verb before it does
    /// git work, so a task filed outside `jkb serve`'s roots is refused while nothing has moved rather
    /// than after its branch was grafted or deleted.
    pub(crate) fn facts_for_write(&self, uid: &str) -> Result<TaskState> {
        let facts = self.facts(uid)?;
        anyhow::ensure!(
            facts.writable,
            "{uid} is filed outside the directories this client may cause host files to be written \
             in, so this cannot be recorded from here — run it on the host"
        );
        Ok(facts)
    }

    /// `task.by_branch`: every task on each branch.
    pub(crate) fn by_branch(&self, repo: &str) -> Result<BTreeMap<String, Vec<BranchTask>>> {
        match self.call(Request::TaskByBranch {
            repo: repo.to_owned(),
        })? {
            Response::BranchTasks { tasks } => Ok(tasks),
            other => unexpected("task.by_branch", &other),
        }
    }

    fn taken(&self, op: &str, request: Request) -> Result<bool> {
        match self.call(request)? {
            Response::Taken { taken } => Ok(taken),
            other => unexpected(op, &other),
        }
    }

    /// `task.start`.
    pub(crate) fn start(&self, ask: StartAsk) -> Result<bool> {
        self.taken("task.start", Request::TaskStart(ask))
    }

    /// `task.take`.
    pub(crate) fn take(&self, ask: TakeAsk) -> Result<bool> {
        self.taken("task.take", Request::TaskTake(ask))
    }

    /// `task.locate`: record where `owner`'s work is; `false` when `owner` no longer holds the claim.
    pub(crate) fn locate(&self, uid: &str, owner: &str, place: Place) -> Result<bool> {
        self.taken(
            "task.locate",
            Request::TaskLocate {
                uid: uid.to_owned(),
                owner: owner.to_owned(),
                place,
            },
        )
    }

    /// `task.release`: drop `owner`'s claim, and only `owner`'s.
    pub(crate) fn release(&self, uid: &str, owner: &str) -> Result<bool> {
        match self.call(Request::TaskRelease {
            uid: uid.to_owned(),
            owner: owner.to_owned(),
        })? {
            Response::Released { released } => Ok(released),
            other => unexpected("task.release", &other),
        }
    }

    /// `task.abandon`.
    pub(crate) fn abandon(&self, uid: &str, observed: Option<&str>) -> Result<Abandoned> {
        match self.call(Request::TaskAbandon {
            uid: uid.to_owned(),
            observed: observed.map(str::to_owned),
        })? {
            Response::Abandoned { abandoned } => Ok(abandoned),
            other => unexpected("task.abandon", &other),
        }
    }

    /// `repo.gate`.
    pub(crate) fn gate(&self, repo: &str) -> Result<Option<String>> {
        match self.call(Request::RepoGate {
            repo: repo.to_owned(),
        })? {
            Response::Gate { gate } => Ok(gate),
            other => unexpected("repo.gate", &other),
        }
    }

    /// `removal.add`.
    pub(crate) fn removal_add(&self, removal: Removal) -> Result<i64> {
        match self.call(Request::RemovalAdd { removal })? {
            Response::RemovalAdded { id } => Ok(id),
            other => unexpected("removal.add", &other),
        }
    }

    /// `removal.list`, every page: the whole store, oldest first. A reader that stopped at one page
    /// would miss a record — the one `task work` must cancel, say.
    pub(crate) fn removals(&self) -> Result<Vec<RemovalRecord>> {
        let mut out = Vec::new();
        let mut after = None;
        loop {
            match self.call(Request::RemovalList { after })? {
                Response::Removals { records, next } => {
                    out.extend(records);
                    match next {
                        // A page must move forward, or a confused server has this loop for ever.
                        Some(n) if after.is_none_or(|a| n > a) => after = Some(n),
                        Some(n) => anyhow::bail!("removal.list did not advance past {n}"),
                        None => return Ok(out),
                    }
                }
                other => return unexpected("removal.list", &other),
            }
        }
    }

    fn changed(&self, op: &str, request: Request) -> Result<bool> {
        match self.call(request)? {
            Response::Changed { changed } => Ok(changed),
            other => unexpected(op, &other),
        }
    }

    /// `removal.archived`.
    pub(crate) fn removal_archived(&self, id: i64, archive: String, at: i64) -> Result<bool> {
        self.changed(
            "removal.archived",
            Request::RemovalArchived { id, archive, at },
        )
    }

    /// `removal.cancel_task` for task `uid`'s checkout: how many were cancelled, or the sweep that
    /// refused it. A caller held to one task may send it for its own task, and has any record naming
    /// another skipped.
    ///
    /// **A daemon one build older** does not know the op, so — and only then — this sends the
    /// task-less `removal.cancel` it does know: `task work` keeps working for an unscoped caller while
    /// the container and the host are a build apart. A caller held to one task is refused that one,
    /// and is told the host is what is behind. Here, the one place, rather than at each call site.
    pub(crate) fn removal_cancel(
        &self,
        uid: &str,
        ids: Vec<i64>,
    ) -> Result<jkb_api::removals::Cancelled> {
        let ask = Request::RemovalCancelTask {
            uid: uid.to_owned(),
            ids: ids.clone(),
        };
        let op = ask.op();
        let answer = match self.backend.call(ask) {
            Err(e) if daemon_lacks_op(&e, self.remote, op) => {
                let old = Request::RemovalCancel { ids };
                let old_op = old.op();
                self.backend.call(old).map_err(|e| {
                    op_error(e, self.remote, old_op).context(format!(
                        "the host's `jkb serve` is older than this client: it does not know \
                         `{op}`, and its `{old_op}` was refused. Update the machine running `jkb \
                         serve` (./scripts/setup.sh there) and try again"
                    ))
                })?
            }
            other => other.map_err(|e| op_error(e, self.remote, op))?,
        };
        match answer {
            Response::RemovalsCancelled { cancelled } => Ok(cancelled),
            other => unexpected(op, &other),
        }
    }

    /// `removal.drop`.
    pub(crate) fn removal_drop(&self, id: i64) -> Result<bool> {
        self.changed("removal.drop", Request::RemovalDrop { id })
    }

    /// `lease.get`: the holder, as its taker wrote it.
    pub(crate) fn lease_holder(&self, name: &str) -> Result<Option<String>> {
        match self.call(Request::LeaseGet {
            name: name.to_owned(),
        })? {
            Response::Lease { lease } => Ok(lease.map(|l| l.holder)),
            other => unexpected("lease.get", &other),
        }
    }

    /// `lease.take`.
    pub(crate) fn lease_take(
        &self,
        name: &str,
        holder: &str,
        displace: Option<&str>,
    ) -> Result<bool> {
        self.changed(
            "lease.take",
            Request::LeaseTake {
                name: name.to_owned(),
                holder: holder.to_owned(),
                displace: displace.map(str::to_owned),
            },
        )
    }

    /// `lease.release`.
    pub(crate) fn lease_release(&self, name: &str, holder: &str) -> Result<bool> {
        self.changed(
            "lease.release",
            Request::LeaseRelease {
                name: name.to_owned(),
                holder: holder.to_owned(),
            },
        )
    }

    /// `lease.break`: the holder it displaced.
    pub(crate) fn lease_break(&self, name: &str) -> Result<Option<String>> {
        match self.call(Request::LeaseBreak {
            name: name.to_owned(),
        })? {
            Response::LeaseBroken { holder } => Ok(holder),
            other => unexpected("lease.break", &other),
        }
    }

    fn landing(&self, op: &str, request: Request) -> Result<Landing> {
        match self.call(request)? {
            Response::Landing { landing } => Ok(landing),
            other => unexpected(op, &other),
        }
    }

    /// `task.land`.
    pub(crate) fn land(&self, uid: &str, landed: Landed) -> Result<Landing> {
        self.landing(
            "task.land",
            Request::TaskLand {
                uid: uid.to_owned(),
                landed,
            },
        )
    }

    /// `task.land_check`: refuses exactly when [`Self::land`] with this payload would, and records
    /// nothing. Asked before anything moves, so a caller who may not land is refused while the target
    /// branch is still where it was.
    pub(crate) fn land_check(&self, uid: &str, landed: &Landed) -> Result<()> {
        match self.call(Request::TaskLandCheck {
            uid: uid.to_owned(),
            landed: landed.clone(),
        })? {
            Response::LandAdmitted {} => Ok(()),
            other => unexpected("task.land_check", &other),
        }
    }

    /// `task.landed`.
    ///
    /// What `task.landed` made of `uid`, for the merge queue recording a whole group branch task by
    /// task. A task the caller may not land (a workflow parked at `landed`, a task outside its scope)
    /// is a [`Verdict::Refused`], not an error, so one refused task does not leave every task after it
    /// unrecorded (review round 4) — unless its live landing already records this branch onto this
    /// destination: one `task land --keep-worktree` landed records the branch's tip from before the
    /// graft, so the same work asked about again is [`Verdict::Already`], which is what the queue's
    /// advice for a branch already in its base expects (rounds 8–9).
    pub(crate) fn landed(&self, uid: &str, landed: Landed) -> Result<Verdict> {
        let same = jkb_api::sessions::LiveLanding::Grafted {
            branch: landed.branch.clone(),
            onto: landed.onto.clone(),
        };
        let request = Request::TaskLanded {
            uid: uid.to_owned(),
            landed,
        };
        match self.backend.call(request) {
            Ok(Response::Landing { landing }) => Ok(match landing.refusal {
                None => Verdict::Recorded,
                Some(why) => Verdict::Held(why),
            }),
            Ok(other) => unexpected("task.landed", &other),
            Err(e) if e.code == jkb_api::ErrorCode::Forbidden => {
                // Already landed only where its live landing already records: the same branch onto
                // the same destination, a head moved by the graft aside (round 9), or a pull
                // request that merged it (round 10). A new destination, or a cancelled task ticked
                // `done`, is refused. So is the caller's own refusal — no role, no `lands` — on any
                // other task; on one landed this way the answer is simply true.
                let facts = self.facts(uid)?;
                let already = match facts.landed.as_deref() {
                    Some(jkb_api::sessions::LiveLanding::Merged { .. }) => true,
                    Some(grafted) => *grafted == same,
                    None => false,
                };
                if facts.status == "done" && already {
                    Ok(Verdict::Already)
                } else {
                    Ok(Verdict::Refused(e.message))
                }
            }
            Err(e) => Err(op_error(e, self.remote, "task.landed")),
        }
    }

    /// `task.review_findings`.
    pub(crate) fn review_findings(&self, namespaces: &[String]) -> Result<ReviewFindings> {
        match self.call(Request::TaskReviewFindings {
            namespaces: namespaces.to_vec(),
        })? {
            Response::ReviewFindings { findings } => Ok(findings),
            other => unexpected("task.review_findings", &other),
        }
    }

    /// `task.review_file`.
    pub(crate) fn review_file(
        &self,
        ask: jkb_api::review::FileAsk,
    ) -> Result<jkb_api::review::Filed> {
        match self.call(Request::TaskReviewFile(ask))? {
            Response::ReviewFiled { filed } => Ok(filed),
            other => unexpected("task.review_file", &other),
        }
    }

    /// `task.review_record`.
    pub(crate) fn review_record(
        &self,
        ask: jkb_api::review::RecordAsk,
    ) -> Result<jkb_api::review::Recording> {
        match self.call(Request::TaskReviewRecord(ask))? {
            Response::ReviewRecorded { recording } => Ok(recording),
            other => unexpected("task.review_record", &other),
        }
    }

    /// `task.claims`: every held claim, page by page.
    pub(crate) fn claims(&self) -> Result<Vec<jkb_api::claims::Claim>> {
        let mut out = Vec::new();
        let mut after = None;
        loop {
            match self.call(Request::TaskClaims { after })? {
                Response::Claims { claims, next } => {
                    out.extend(claims);
                    match next {
                        // A cursor that does not move on would page forever.
                        Some(n) if after.is_none_or(|a| n > a) => after = Some(n),
                        Some(_) => {
                            anyhow::bail!("task.claims answered a cursor that does not advance")
                        }
                        None => return Ok(out),
                    }
                }
                other => return unexpected("task.claims", &other),
            }
        }
    }

    /// `task.reclaim`.
    pub(crate) fn reclaim(&self, dead: Vec<String>) -> Result<jkb_api::claims::Reclaimed> {
        match self.call(Request::TaskReclaim { dead })? {
            Response::Reclaimed { reclaimed } => Ok(reclaimed),
            other => unexpected("task.reclaim", &other),
        }
    }

    /// `task.staging`, refused when the answer was cut: a listing of part of a batch would misstate
    /// what is landing on it.
    pub(crate) fn staging(
        &self,
        repo: &str,
        all: bool,
    ) -> Result<Vec<jkb_api::staging::StagingTask>> {
        match self.call(Request::TaskStaging {
            repo: repo.to_owned(),
            all,
        })? {
            Response::StagingTasks { tasks, truncated } => {
                anyhow::ensure!(
                    !truncated,
                    "{repo}'s staging listing is larger than one answer through `jkb serve`; \
                     run `jkb staging ls{}` on the host",
                    if all { " --all" } else { "" }
                );
                Ok(tasks)
            }
            other => unexpected("task.staging", &other),
        }
    }

    /// The claims no Claude Code session is attributed (`timeline.sessions`' `unattributed`).
    pub(crate) fn unattributed_claims(&self) -> Result<Vec<jkb_core::timeline::HeldClaim>> {
        match self.call(Request::TimelineSessions {})? {
            Response::TimelineSessions { overview } => Ok(overview.unattributed),
            other => unexpected("timeline.sessions", &other),
        }
    }

    /// `kb.health`.
    pub(crate) fn health(&self) -> Result<jkb_api::health::Health> {
        match self.call(Request::KbHealth {})? {
            Response::Health { health } => Ok(health),
            other => unexpected("kb.health", &other),
        }
    }

    /// `task.review_waive`: record that a landing waived the review gate, in the task's review record.
    pub(crate) fn review_waive(&self, uid: &str, sha: &str) -> Result<()> {
        match self.call(Request::TaskReviewWaive {
            uid: uid.to_owned(),
            sha: sha.to_owned(),
        })? {
            Response::Applied {} => Ok(()),
            other => unexpected("task.review_waive", &other),
        }
    }

    /// `task.ran_on_host`: record that a landing ran its gate on the host (`--gate-on-host`).
    pub(crate) fn ran_on_host(&self, uid: &str, sha: &str) -> Result<()> {
        match self.call(Request::TaskRanOnHost {
            uid: uid.to_owned(),
            sha: sha.to_owned(),
        })? {
            Response::Applied {} => Ok(()),
            other => unexpected("task.ran_on_host", &other),
        }
    }

    /// `session.state`.
    pub(crate) fn session_state(&self, session: &str) -> Result<SessionStateIs> {
        match self.call(Request::SessionState {
            session: session.to_owned(),
        })? {
            Response::SessionIs { state } => Ok(state),
            other => unexpected("session.state", &other),
        }
    }
}

/// Where `task start` is being told the work is happening. Grouped so the signature stays under
/// clap's and clippy's argument-count limits.
pub(crate) struct StartWhere {
    pub(crate) branch: Option<String>,
    pub(crate) onto: Option<String>,
    pub(crate) repo: Option<String>,
    pub(crate) owner: Option<String>,
}

/// May this run take a claim somebody else holds, and if not, may it leave it in place?
///
/// **Liveness, not string equality** (D27.1). The bare `claim::claim` CAS accepts only a free
/// task or a byte-identical owner, so using its answer as a refusal meant `task start` refused
/// its own second run under a new pid, and refused after `task work` — the very sequence the
/// facet writing exists for, since a session claims as `session:<pid>[@<claude session>]:<worktree>`.
///
/// Returns whether the existing claim should be **kept**.
///
/// # Errors
/// Errors when a live owner other than this one holds the task.
fn judge_existing_claim(held: Option<&str>, owner: &str, uid: &str, cwd: &Path) -> Result<bool> {
    let Some(prev) = held else { return Ok(false) };
    // Refuse unless the holder is **proven** gone. An owner whose liveness cannot be established
    // (an externally-minted `agent:` id) keeps its claim: taking it away on an unestablished
    // answer is how a live agent's work gets started twice (design S3.2).
    if prev == owner || owner::is_alive(prev).is_no() {
        return Ok(false);
    }
    // A claim of the caller's own Claude session is kept, never taken: a swarm's implementer
    // (`claude-session:<s>:<agent>`) records its branch under its coordinator's claim
    // (`claude-session:<s>`), which stays the coordinator session's. The server holds the keep to
    // the same rule (`task.start`).
    let session_of = |o: &str| {
        jkb_types::AgentId::parse(o)
            .claude_session_id()
            .map(str::to_owned)
    };
    if session_of(prev).is_some() && session_of(prev) == session_of(owner) {
        return Ok(true);
    }
    // A live session for this task that we are standing **inside** keeps its claim: replacing a
    // `session:` owner with this one-second process's `host:pid` would make the task read as
    // dead to `doctor --fix` the moment it exits, freeing a session someone is working in
    // (D36.6). Any other live owner is someone else.
    let inside = owner::session_worktree(prev).is_some_and(|w| session::is_within(cwd, &w));
    anyhow::ensure!(
        inside,
        "{uid} is already claimed by {prev}, which is still alive — nothing was changed. \
         Finish or abandon that work, or use `jkb task release {uid} --owner {prev}` if you \
         are sure it is gone."
    );
    Ok(true)
}

/// `task start` — claim the task and record where the work is happening.
///
/// Claiming and tagging together is the point: "I am starting this" and "here is the branch
/// that will finish it" are the same moment, and splitting them is how the tag ends up
/// missing on exactly the tasks that needed it.
pub(crate) fn start(kb: &Kb<'_>, uid: &str, where_: StartWhere, json: bool) -> Result<()> {
    let StartWhere {
        branch,
        onto,
        repo,
        owner,
    } = where_;
    let cwd = std::env::current_dir()?;
    let branch = match branch {
        Some(b) => b,
        None => gitrepo::current_branch(&cwd)?.context(
            "not on a branch here (detached HEAD?) — pass --branch, or run inside a git repo",
        )?,
    };
    // Through the MAIN copy, never `key(&cwd)`: inside a `jkb task work` session that is the
    // session's own directory, so the key came out as the session name — and now that these
    // facets are *set* rather than added, that replaced the real `repo=` instead of sitting
    // beside it. Every `repo=`-keyed surface (`staging ls`, In Flight, `task sessions`,
    // `batch_onto`, `task review record`) then stopped seeing the task, and `review record`
    // matching nothing is indistinguishable from a review that was never run.
    //
    // Resolved **once**. It was built three times here, each discarding the `trunk` it had just
    // spawned git to find, and two of those sat inside the write transaction — which holds the
    // single writer thread while git runs.
    let here = repo::repo_ctx().ok();
    let repo = match repo {
        Some(r) => r,
        None => here
            .as_ref()
            .context("not inside a git repo — pass --repo, or run this from the repo")?
            .key
            .clone(),
    };
    // Only *this* repo's rules may be applied to the branch, so a `--repo <other>` run skips them
    // rather than judging one repo's branch by another's trunk.
    let ours = here.as_ref().filter(|c| c.key == repo);
    let Land {
        target: land_target,
        dropped_trunk,
    } = land_target_for(ours, &branch, onto.as_deref())?;

    let facts = kb.facts(uid)?;
    let owner = match owner {
        Some(o) => o,
        None => kb.default_owner()?,
    };
    let held = facts.claim.clone();
    let keep_claim = judge_existing_claim(held.as_deref(), &owner, uid, &cwd)?;
    // One op, one transaction: the claim (unless kept), the location facets through the one writer
    // `task work` also uses — additive facets here once left `task work` then `task start` with two
    // `branch=` values for one worktree — and the branch and land target as **labels on a
    // transition**, so a task told a different target later simply has a later entry.
    //
    // The claim is a compare-and-set on the owner judged above. Losing it means someone claimed the
    // task between the probe and the write, and reporting "started" while writing this session's
    // branch onto their task is exactly the confusion the liveness guard prevents.
    let taken = kb.start(StartAsk {
        uid: facts.uid.clone(),
        take: (!keep_claim).then(|| Take {
            owner: owner.clone(),
            displace: held.clone(),
        }),
        // A kept claim is kept only while it is still the one judged.
        keep: if keep_claim { held } else { None },
        place: Place {
            branch: branch.clone(),
            repo: repo.clone(),
            onto: land_target,
        },
    })?;
    anyhow::ensure!(
        taken,
        "the task was claimed by someone else while this command was checking — nothing was \
         changed; run it again"
    );
    report_started(
        kb,
        &Started {
            uid,
            branch: &branch,
            repo: &repo,
            owner: &owner,
            dropped_trunk,
        },
        json,
    )
}

/// What `task start` has just recorded, for reporting it.
struct Started<'a> {
    uid: &'a str,
    branch: &'a str,
    repo: &'a str,
    owner: &'a str,
    /// `--onto` named trunk, so it is deliberately not recorded as a land target.
    dropped_trunk: bool,
}

/// Report a `task start`, on **both** output paths.
///
/// The human note was added first and alone, which left a JSON consumer — the UI, a workflow —
/// with no way to tell that no cut point was recorded and the task will therefore never
/// auto-close. A fact worth saying out loud is worth saying to whoever is actually reading.
fn report_started(kb: &Kb<'_>, s: &Started<'_>, json: bool) -> Result<()> {
    let Started {
        uid,
        branch,
        repo,
        owner,
        dropped_trunk,
    } = *s;
    let onto = kb.facts(uid)?.land_target;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "uid": uid,
                "branch": branch,
                "repo": repo,
                "owner": owner,
                "onto": onto,
                // A dropped land target is a thing that HAPPENED, so it is on both paths. The
                // human note alone left a `--json` consumer unable to tell "trunk was named and
                // dropped" from "no target was ever given".
                "onto_dropped_trunk": dropped_trunk,
            })
        );
        return Ok(());
    }
    println!("started {uid} on {repo}@{branch} (owner {owner})");
    if dropped_trunk {
        println!(
            "  note: {branch} was cut from trunk, so trunk is not recorded as a land target — \
             a task landing on trunk would read as merged the moment anything landed."
        );
    }
    Ok(())
}

/// What `--onto` should be **recorded** as, given what it was passed — and the trunk rule.
///
/// Trunk is an unacceptable land target (D34.3): a task recorded as landing on trunk reads as
/// merged the moment anything lands there, and `jkb staging ls` would offer trunk as a batch. So
/// `--onto <trunk>` is accepted — it is an ordinary thing to say about a branch cut from trunk —
/// and simply not recorded, which the caller is told.
///
/// Refusing the flag outright was the first version, and it left the caller nothing to say about
/// a branch genuinely cut from trunk.
fn land_target_for(ctx: Option<&repo::RepoCtx>, branch: &str, onto: Option<&str>) -> Result<Land> {
    let Some(ctx) = ctx else {
        // Not in the task's repository, so neither the trunk rule nor the existence check can be
        // applied. The caller's word is taken for the record — a land target is a name, not a
        // measurement, so there is nothing here this checkout could honestly establish.
        return Ok(Land {
            target: onto.map(str::to_owned),
            dropped_trunk: false,
        });
    };
    if let Some(trunk_name) = ctx.trunk_name() {
        anyhow::ensure!(
            branch != trunk_name,
            "`{branch}` is this repo's trunk — start work on a feature branch, or the task would \
             auto-close immediately"
        );
    }
    // A land target this repository does not have is refused rather than stored. Storing it took
    // the task out of `jkb staging ls` — the one read behind the picker and In Flight — and made
    // `task land` fail later claiming the branch "no longer exists", which is not what happened.
    // `task work --onto` may name a branch that does not exist yet because it *creates* it; this
    // verb only records, so there is nothing here to make the name true.
    //
    // Asked as "is this a **branch**", not "does this revision resolve". The two come apart on
    // exactly the values that hurt: `origin/<batch>` and a tag both resolve, and both were
    // accepted and stored — the first under a key `staging ls` cannot look up (its map is keyed by
    // bare short name), so the task vanished from the listing the guard exists to keep it in, and
    // `land_preflight`'s `adopt_remote` later cut a junk local branch literally called
    // `origin/<batch>`. What is recorded is the map key, never the caller's spelling.
    //
    // **Before** the trunk comparison below, not after: that compared the caller's spelling
    // against trunk's short name and full ref, which is two spellings of one branch guessed at by
    // hand. Canonicalizing first leaves it one comparison against one name, so `--onto origin/main`
    // is recognised as trunk in a repository whose trunk ref is the bare `main` too.
    let target = match onto {
        None => None,
        Some(onto) => match gitrepo::branch_name(&ctx.root, onto)? {
            gitrepo::BranchName::Is(name) => Some(name),
            gitrepo::BranchName::Unknown => anyhow::bail!(
                "`{onto}` is not a branch in {} — a land target has to exist, or the task drops \
                 out of `jkb staging ls` and `jkb task land` fails on it later. Create it first, \
                 or name the branch {branch} was really cut from.",
                ctx.key
            ),
            gitrepo::BranchName::NotABranch => anyhow::bail!(
                "`{onto}` resolves in {} but is not a branch — a tag, an object id or `HEAD` \
                 cannot be a land target, because every reader looks one up by branch name and \
                 the task would simply disappear from `jkb staging ls`.",
                ctx.key
            ),
        },
    };
    if let Some(trunk_name) = ctx.trunk_name() {
        if target.as_deref() == Some(trunk_name) {
            return Ok(Land {
                target: None,
                dropped_trunk: true,
            });
        }
    }
    Ok(Land {
        target,
        dropped_trunk: false,
    })
}

/// What `--onto` resolved to: the land target to record, and whether trunk was dropped as one.
struct Land {
    target: Option<String>,
    /// Trunk was named, so it is measured against but not recorded. Reported on **both** output
    /// paths — a `--json` consumer could not otherwise tell a dropped target from one never given.
    dropped_trunk: bool,
}

/// `task work`'s pre-check: the lifecycle's refusal to start, as `task.facts` reported it. Not
/// filtered by status — a second notion here of which refusals count is how one was once discarded
/// and only re-raised after the worktree work had run.
fn refuse_unstartable(uid: &str, facts: &TaskState) -> Result<()> {
    match &facts.start_refusal {
        Some(why) => anyhow::bail!("{uid}: {why}"),
        None => Ok(()),
    }
}

/// `task work` — open (or return) an isolated session for a task (design D36.2).
///
/// Idempotent by construction: the task's own `branch=` tag names its session, so a second
/// invocation hands back the same worktree instead of forking the work onto a second branch.
pub(crate) fn work(
    kb: &Kb<'_>,
    stores: &archive::Stores<'_>,
    uid: &str,
    onto: Option<&str>,
    json: bool,
) -> Result<()> {
    let ctx = repo::repo_ctx()?;
    let cwd = std::env::current_dir()?;
    let facts = kb.facts(uid)?;

    // Asked of the lifecycle rather than re-stated here, and honoured whole: every refusal the
    // facts carry stops the verb before any git side effect. `task.facts` reports only the
    // machine's refusal from the task's *state* (no `start` edge out of it); the guard's half
    // depends on who asks — judged read-only below, before any write, and decided by the take.
    refuse_unstartable(uid, &facts)?;

    // Read-only, so it can all come before the first write.
    let sessions = session::discover(&ctx.root)?;
    let name = session_name(kb, &ctx, &facts, &sessions, uid, onto)?;
    let branch = session::branch_for(&name);
    // Run from inside a Claude Code worktree, the session is THAT worktree, switched to the task's
    // branch in place: inside the sandbox `.git/worktrees` is read-only but for the session's own,
    // so `git worktree add` cannot run. Only when `OwnWorktree::refusal` allows — clean, and
    // detached or on Claude Code's own branch; otherwise this falls back to `.jkb/work`, and says
    // why the worktree was passed over if that cannot be made either.
    let found = session::own_worktree(&ctx.root, &cwd)?;
    let passed_over = found.as_ref().and_then(|o| o.refusal(None));
    let own = found.filter(|o| o.refusal(None).is_none()).map(|o| o.path);
    let worktree = session_checkout(&ctx.root, &sessions, own.as_deref(), &branch, &name);
    let adopt = own
        .as_deref()
        .is_some_and(|o| session::same_path(o, &worktree));
    // Whether this run may take the claim at all — another live owner, or a running session in this
    // checkout — is judged here too, before any git side effect: refused only after them, the verb
    // left an `.git/info/exclude` entry and a freshly cut land target behind for work it never did.
    let judged = judge_claim(kb, &facts, uid, &worktree)?;

    // Session worktrees live inside the repo, so the first one must not make it dirty.
    session::ensure_excluded(&ctx.root)?;
    let onto = resolve_onto(kb, &ctx, &cwd, facts.land_target.as_deref(), onto, &name)?;

    // THE PENDING REMOVAL IS CANCELLED BEFORE THE CLAIM, and a refusal stops the verb.
    //
    // `revoke` is refused while a sweep runs, so a refusal means a sweep is in flight working from a
    // snapshot that still lists this worktree — and its checks all pass, because the tree is
    // registered, on the recorded HEAD and clean. Printing a note and handing the session back
    // anyway licensed that sweep to archive the checkout the operator was just told to work in
    // and force-delete its branch. `revoke`'s own doc already said the honest outcome is to
    // refuse and have the operator re-run; this makes the caller obey it.
    //
    // BEFORE THE CLAIM, so a refusal comes while nothing is written: it used to come after the
    // take, whose `start` transition then stayed in the history of a task left `in_progress` with
    // its claim released. [`claim_session`] needs the [`archive::Revoked`] this returns, so the order
    // is the type's, not this call site's. Cancelling first is safe against a sweep: one that
    // finished before it is re-checked by `settle_gone_checkouts`, one running refuses it, and one
    // starting after it finds no record for this checkout.
    //
    // Before `open_worktree` too, so a sweep sees either no worktree or no record — never a live
    // checkout it still holds a licence for.
    let revoked = archive::revoke(stores, &facts.uid, &worktree).with_context(|| {
        format!(
            "cannot open the session for {uid}: its pending removal could not be cancelled, \
             and opening it anyway would let that sweep archive the checkout you were about \
             to work in"
        )
    })?;
    if revoked.cancelled() {
        println!("cancelled the pending removal of {}", worktree.display());
    }

    // Claim next: if someone else is on this task, stop before making a worktree they
    // would have to clean up.
    //
    // The branch and its land target ride along **on the `start` transition**, because both are
    // already known here and `start` is the entry a reader looks at first — a history whose
    // opening line does not say where the work is sends them to the next line to find out.
    //
    // WHERE the work is (D34.1) is judged by the same write, **before** any git work, so every
    // refusal of it — a place the task's `tasks.md` line could not carry, say — comes while there is
    // nothing to undo; the write only tries it and rolls it back. It is recorded by `task.locate`
    // once the worktree exists, which also notes the branch and land target in the history. The
    // facets are *set*, not added: a second value would be a contradiction, and is how a task ends up
    // with two branches and one worktree. A **resumed** session re-asserts both, which writes nothing
    // new.
    let place = Place {
        branch: branch.clone(),
        repo: ctx.key.clone(),
        onto: Some(onto.clone()),
    };
    let owner = claim_session(kb, judged, revoked, &facts, uid, &worktree, place.clone())?;

    let resumed = sessions.iter().any(|s| s.branch == branch);
    let resumed = settle_gone_checkouts(
        kb,
        &Gone {
            root: &ctx.root,
            uid: &facts.uid,
            owner: &owner,
            worktree: &worktree,
            branch: &branch,
            elsewhere: own.is_some() && !adopt,
        },
        resumed,
    )?;
    if !resumed {
        let open = Open {
            root: &ctx.root,
            worktree: &worktree,
            branch: &branch,
            onto: &onto,
            adopt,
        };
        open_worktree(kb, &facts.uid, &owner, &open).map_err(|e| match &passed_over {
            // The `.jkb/work` fallback failed because the worktree registry refuses the write —
            // inside the sandbox it always does — so the operator is told why the worktree they
            // stand in was not used instead. Any other failure is reported as itself.
            Some(why) if !adopt && session::worktree_registry_refused(&ctx.root) => {
                e.context(format!(
                "this worktree was not adopted as the session: {why} — and {} could not be made \
                 instead. Run it from a clean worktree that is detached or on Claude Code's own \
                 branch, or where `git worktree add` can run (the host).",
                worktree.display()
            ))
            }
            _ => e,
        })?;
    }
    // Where the work is, now that it is there — only while this run still holds the claim, so a
    // run displaced meanwhile does not overwrite its successor's record. The place was judged by the
    // take, so a refusal here is a change since; the claim is released, as any failure after it.
    match kb.locate(&facts.uid, &owner, place) {
        Ok(true) => {}
        Ok(false) => anyhow::bail!(
            "{uid} was claimed by someone else while its session was being opened — {} is \
             there, but the task now belongs to another run; nothing was recorded",
            worktree.display()
        ),
        // The claim is KEPT: it is what names this checkout until the location is recorded, so a
        // re-run resumes it (see the name choice above) and `abandon` can still find it. Released,
        // the checkout was left with nothing pointing at it.
        Err(e) => {
            return Err(e.context(format!(
                "{} was opened but where it is could not be recorded — run `jkb task work {uid} \
                 --onto {onto}` again to resume it, or `jkb task abandon {uid}`",
                worktree.display()
            )))
        }
    }

    report_work(
        uid,
        &name,
        &worktree,
        &branch,
        &onto,
        &owner,
        WorkOutcome { resumed, adopt },
        json,
    );
    Ok(())
}

/// What [`settle_gone_checkouts`] needs to know about the session `task work` is opening.
struct Gone<'a> {
    root: &'a Path,
    uid: &'a str,
    owner: &'a str,
    /// The checkout the session uses — and the claim just taken names.
    worktree: &'a Path,
    branch: &'a str,
    /// This run stands in its own Claude Code worktree, and `worktree` is not it.
    elsewhere: bool,
}

/// Drop the registrations of this session's checkouts that are PROVEN gone, by path, before it is
/// opened — or stop with the host command, claim released ([`drop_vanished`]). Returns whether the
/// session is still a resume. Split out of [`work`] for length.
fn settle_gone_checkouts(kb: &Kb<'_>, g: &Gone<'_>, resumed: bool) -> Result<bool> {
    // ASKED AGAIN after the cancel. The discovery above predates it, and a sweep that finished in
    // between has already moved the checkout — reporting that as a resume would send the operator to
    // a directory now under `.jkb/archive` (stage-3 review). Only a checkout PROVEN gone is opened
    // afresh: one this process cannot stat is still a claim's live checkout, and a failed add would
    // release that claim.
    let vanished = resumed && presence::present_under(g.worktree, g.root).fact().is_no();
    if vanished {
        drop_vanished(kb, g.root, g.uid, g.owner, g.worktree, g.elsewhere)?;
        return Ok(false);
    }
    // A checkout of this branch that discovery no longer counts — an adopted Claude Code worktree
    // archived by another session, whose read-only registration still holds the branch, so git
    // would refuse to check it out here. Dropped by path the same way, or the host command named.
    // Not this run's checkout, so the claim just taken (which names `worktree`) stands.
    if !resumed {
        if let Some(gone) = session::vanished_holder(g.root, g.branch)? {
            drop_vanished(kb, g.root, g.uid, g.owner, &gone, false)?;
        }
    }
    Ok(resumed)
}

/// A resumed checkout `task work` found PROVEN gone: drop its registration, by path.
///
/// Split out of [`work`] for length; `elsewhere` is "this run stands in its own Claude Code
/// worktree, and the vanished checkout is not it".
fn drop_vanished(
    kb: &Kb<'_>,
    root: &Path,
    uid: &str,
    owner: &str,
    worktree: &Path,
    elsewhere: bool,
) -> Result<()> {
    // Git still registers it — the sweep's own unregister is best-effort, and a checkout removed by
    // hand was never unregistered — and both `git worktree add` at that path and `git switch` to its
    // branch anywhere else refuse a branch a registration holds (measured on git 2.51.1, for a
    // registration whose directory is gone). Dropped by path, never by a prune.
    let forgot = gitrepo::forget_worktree(root, worktree);
    // ANY failure to drop it stops the run with its claim released and the host-side remedy —
    // whatever worktree this run stands in. Inside the sandbox it is another worktree's read-only
    // `.git/worktrees` entry, and returning that error through `?` kept the claim just taken, so
    // every re-run claimed again and failed the same way.
    if let Err(e) = forgot {
        let _ = kb.release(uid, owner);
        anyhow::bail!(
            "{uid}'s checkout {gone} is gone, but git still registers it, and its registration \
             could not be dropped from here ({e:#}). Nothing else changed. {remedy}, then run \
             `jkb task work {uid}` again.",
            gone = worktree.display(),
            remedy = gitrepo::forget_remedy(root, worktree),
        );
    }
    // Dropped. A checkout that vanished elsewhere while this run stands in its own Claude Code
    // worktree is not reopened at its old path — `git worktree add` is what cannot run there — and
    // adopting this one would leave the claim just taken naming the vanished path: this run stops,
    // claim released, and a re-run finds no live checkout and adopts this one.
    if elsewhere {
        let _ = kb.release(uid, owner);
        anyhow::bail!(
            "{uid}'s checkout {} is gone, and its registration was dropped — nothing else \
             changed. Run `jkb task work {uid}` again to open the session here, in this worktree.",
            worktree.display()
        );
    }
    Ok(())
}

/// How `task work` came by its checkout, for its report.
#[derive(Clone, Copy)]
struct WorkOutcome {
    resumed: bool,
    adopt: bool,
}

/// `task work`'s report. Split out of [`work`] for length.
#[allow(clippy::too_many_arguments)]
fn report_work(
    uid: &str,
    name: &str,
    worktree: &Path,
    branch: &str,
    onto: &str,
    owner: &str,
    how: WorkOutcome,
    json: bool,
) {
    let WorkOutcome { resumed, adopt } = how;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "uid": uid,
                "session": name,
                "worktree": worktree,
                "branch": branch,
                "onto": onto,
                "resumed": resumed,
                "adopted": adopt,
                "owner": owner,
            })
        );
        return;
    }
    let verb = match (resumed, adopt) {
        (true, _) => "resumed",
        (false, true) => "opened, in this worktree,",
        (false, false) => "opened",
    };
    println!("{verb} session {name} for {uid}");
    println!("  worktree: {}", worktree.display());
    println!("  branch:   {branch} (lands on {onto})");
    if !adopt {
        println!("  next:     cd {} && claude", worktree.display());
    }
    println!("  finish:   jkb task land {uid}");
}

/// The checkout `task work` uses for the session on `branch`, decided before anything is written.
///
/// In order: a live checkout of `branch`, wherever it is — under either session root, so a session
/// is resumed and never forked; else the caller's own Claude Code worktree (`own`), adopted; else
/// `<repo>/.jkb/work/<name>`. `own` is only ever one `session::OwnWorktree::refusal` allowed, so it
/// is detached or on Claude Code's own branch and cannot be holding another session.
pub(crate) fn session_checkout(
    root: &Path,
    sessions: &[session::Session],
    own: Option<&Path>,
    branch: &str,
    name: &str,
) -> PathBuf {
    if let Some(live) = sessions.iter().find(|s| s.branch == branch) {
        return live.worktree.clone();
    }
    own.map_or_else(|| session::worktree_path(root, name), Path::to_path_buf)
}

/// The session `task work` opens for a task: the one it already has, or a fresh name.
///
/// Split out of [`work`] for length; every rule is as `work` states it.
fn session_name(
    kb: &Kb<'_>,
    ctx: &repo::RepoCtx,
    facts: &TaskState,
    sessions: &[session::Session],
    uid: &str,
    onto: Option<&str>,
) -> Result<String> {
    let tags = &facts.tags;
    // A session already recorded on the task keeps its name, so a second invocation returns
    // the same worktree instead of forking the work onto a second branch. A task may record
    // more than one branch (a `jkb task start` before a `task work`, or an earlier `--onto`),
    // so prefer the one that has a live worktree over merely the first that parses.
    let recorded = repo::facet_values(tags, repo::FACET_BRANCH);
    //
    // Failing that, the session the task's CLAIM names: a run stopped between taking the claim and
    // recording the location (interrupted, or refused by the record) leaves a claim on a checkout
    // and no `branch=` pointing at it, and minting a fresh name then forked the work onto a second
    // session beside a first no verb could find (stage-2 review, round 4).
    //
    // In that order: a live checkout a recorded branch names, then one only the claim names, then a
    // recorded session name with no checkout yet.
    let by_branch = kb.by_branch(&ctx.key)?;
    let live_recorded = recorded
        .iter()
        .find(|b| sessions.iter().any(|s| s.branch == **b))
        .and_then(|b| session::name_from_branch(b))
        .map(str::to_owned);
    let claimed = if live_recorded.is_none() {
        claimed_session(facts, sessions, &by_branch)
    } else {
        None
    };
    let existing = live_recorded
        .clone()
        .or_else(|| claimed.map(|s| s.name.clone()))
        .or_else(|| {
            recorded
                .iter()
                .find_map(|b| session::name_from_branch(b))
                .map(str::to_owned)
        });
    // A checkout found only through the claim was never recorded — the run that made it stopped
    // before its locate — so any land target on the task belongs to an earlier checkout, not this one,
    // and guessing could land its branch somewhere it was not cut from. The operator names it.
    anyhow::ensure!(
        claimed.is_none() || onto.is_some(),
        "{uid}'s checkout {} was opened but where it lands was never recorded — run `jkb task work \
         {uid} --onto <branch>` naming the branch it was cut from",
        // The session's own path: a Claude Code worktree is not at `.jkb/work/<name>`.
        claimed
            .map(|s| s.worktree.display().to_string())
            .unwrap_or_default()
    );
    Ok(if let Some(existing) = existing {
        existing
    } else {
        let taken: std::collections::HashSet<String> =
            sessions.iter().map(|s| s.name.clone()).collect();
        session::mint_name(uid, |n| {
            taken.contains(n) || session::worktree_path(&ctx.root, n).exists()
        })
    })
}

/// Make the session's worktree, returning whether its **branch** had to be created.
///
/// Split out of `cmd_task_work` for length.
///
/// **Every** failure path releases the claim. `claim_session` has already written a
/// `session:<pid>[@<claude session>]:<worktree>` owner, and `owner::is_alive` judges one solely by whether that
/// directory exists (D36.6) — so a bail-out caused by the directory being in the way leaves a
/// claim that reads as alive forever, freed by neither `doctor --fix` nor `task reclaim`. Only the
/// `worktree_add` arm used to release, while the doc claimed all of them did.
///
/// The release is a compare-and-set on the owner this run took the claim as: a claim somebody else
/// took in the meantime is not this run's to drop.
fn open_worktree(kb: &Kb<'_>, uid: &str, owner: &str, open: &Open<'_>) -> Result<()> {
    let opened = open_worktree_inner(open);
    if opened.is_err() {
        let _ = kb.release(uid, owner);
    }
    opened
}

/// Where and how [`open_worktree`] opens a session's checkout.
struct Open<'a> {
    /// The repository's main root.
    root: &'a Path,
    /// The session's checkout.
    worktree: &'a Path,
    branch: &'a str,
    /// Where a branch this has to cut starts.
    onto: &'a str,
    /// `worktree` is the caller's own Claude Code worktree, switched to `branch` in place rather
    /// than added.
    adopt: bool,
}

/// The fallible half of [`open_worktree`], so one `Err` covers every way it can fail.
fn open_worktree_inner(open: &Open<'_>) -> Result<()> {
    let Open {
        root,
        worktree,
        branch,
        onto,
        adopt,
    } = *open;
    if adopt {
        return gitrepo::switch_in_place(root, worktree, branch, onto);
    }
    if let Some(parent) = worktree.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    anyhow::ensure!(
        !worktree.exists(),
        "{} exists but git does not know it as a worktree — look at it, then move it \
         out of the way (not `git worktree prune`, which drops every checkout this side cannot see)",
        worktree.display()
    );
    gitrepo::worktree_add(root, worktree, branch, onto)
}

/// Decide which branch this session's work will land on (design D36.3).
fn resolve_onto(
    kb: &Kb<'_>,
    ctx: &repo::RepoCtx,
    cwd: &Path,
    recorded: Option<&str>,
    flag: Option<&str>,
    session_name: &str,
) -> Result<String> {
    if let Some(flag) = flag {
        // The bare branch name the flag refers to, before anything acts on it. Unlike `task
        // start`, this verb may legitimately be handed a branch that does not exist yet — it
        // creates one — so `Unknown` is accepted and taken literally. What is refused is a name
        // that resolves to something *else*: `git branch <tag> <tag>` would otherwise cut a branch
        // named after a tag, and `--onto origin/<batch>` cut one literally called
        // `origin/<batch>`, which no reader of a land target can ever look up.
        let branch = match gitrepo::branch_name(&ctx.root, flag)? {
            gitrepo::BranchName::Is(name) => name,
            gitrepo::BranchName::Unknown => flag.to_owned(),
            gitrepo::BranchName::NotABranch => anyhow::bail!(
                "`{flag}` resolves in {} but is not a branch — a tag, an object id or `HEAD` \
                 cannot be a land target, because every reader looks one up by branch name and \
                 the session would simply disappear from `jkb staging ls`.",
                ctx.key
            ),
        };
        anyhow::ensure!(
            Some(branch.as_str()) != ctx.trunk_name(),
            "refusing to land on {branch}: it is this repo's trunk, and a task tagged with \
             it would read as merged the moment anything lands"
        );
        // Adopt an existing branch — including one that exists only on `origin/` — rather than
        // replacing it with an empty namesake cut from trunk. The start point is resolved **only**
        // if there is nothing to adopt: computing it eagerly made every `task work` fail in a repo
        // whose trunk cannot be discovered, including the `--onto` escape hatch the error
        // recommends.
        if !gitrepo::adopt_remote(&ctx.root, &branch)? {
            gitrepo::create_branch(&ctx.root, &branch, &batch_start(ctx, cwd)?)?;
        }
        return Ok(branch);
    }
    // A session that already has a target keeps it — counting the remote-tracking copy, or a
    // batch whose local ref was pruned would silently retarget the session somewhere else.
    //
    // Read from the task's own history — the last time anybody said where its work lands. The
    // session branch is minted before this runs, so on a resume the target is whatever the
    // previous run recorded, whichever branch it recorded it against.
    if let Some(branch) = recorded {
        if gitrepo::adopt_remote(&ctx.root, branch)? {
            return Ok(branch.to_owned());
        }
    }
    // Join the batch the other live sessions are landing on.
    if let Some(branch) = batch_onto(kb, ctx)? {
        return Ok(branch);
    }
    // The branch you invoked from — unless that is trunk (landing there closes tasks
    // instantly, D34.3) or another session's branch (that would stack sessions).
    if let Some(branch) = gitrepo::current_branch(cwd)? {
        if Some(branch.as_str()) != ctx.trunk_name() && session::name_from_branch(&branch).is_none()
        {
            return Ok(branch);
        }
    }
    // Cut the batch branch from trunk, named after this task — the first of the batch.
    // `create_branch`, deliberately: this is cutting a NEW batch at a known start point, so a
    // same-named branch left on the remote by an earlier, possibly already-merged batch must not
    // be adopted in its place.
    gitrepo::create_branch(&ctx.root, session_name, &batch_start(ctx, cwd)?)?;
    Ok(session_name.to_owned())
}

/// The commit a new batch branch is cut from.
///
/// The **local** trunk when that is where you are standing, and only otherwise the trunk ref
/// — which is usually `origin/main`. A local trunk ahead of its remote is the ordinary case
/// (you just merged a PR and pulled, or you commit locally first), and cutting the batch from
/// the remote ref there would silently start the work behind commits you already have, then
/// land it as if it were on top of them.
fn batch_start(ctx: &repo::RepoCtx, cwd: &Path) -> Result<String> {
    if let Some(branch) = gitrepo::current_branch(cwd)? {
        if Some(branch.as_str()) == ctx.trunk_name() {
            return Ok(branch);
        }
    }
    ctx.trunk.clone().context(
        "could not determine this repo's trunk, so there is nothing to cut a branch from \
         — pass --onto <branch> naming one that exists",
    )
}

/// The land target the repo's other live sessions share, if they agree on one.
///
/// This is what makes a second session started from trunk join the first one's batch instead
/// of cutting a branch of its own. Sessions that disagree are left alone: guessing which of
/// two batches a new task belongs to is worse than asking for `--onto`.
fn batch_onto(kb: &Kb<'_>, ctx: &repo::RepoCtx) -> Result<Option<String>> {
    let by_branch = kb.by_branch(&ctx.key)?;
    let mut found: Option<String> = None;
    for s in session::discover(&ctx.root)? {
        let Some(onto) = by_branch
            .get(&s.branch)
            .and_then(|ts| task_on(ts))
            .and_then(|t| t.onto.clone())
        else {
            continue;
        };
        // Remote-aware for the same reason: a live batch whose local ref is gone must still be
        // joinable, or the next session cuts a second batch beside it. **Materialised**, not just
        // detected — a bare branch name that only exists under `refs/remotes` is not a valid start
        // point, so merely counting it as live handed `git branch <session> <batch>` a name it
        // could not resolve and aborted the command.
        if !gitrepo::adopt_remote(&ctx.root, &onto)? {
            continue;
        }
        match &found {
            None => found = Some(onto),
            Some(f) if *f == onto => {}
            Some(_) => return Ok(None),
        }
    }
    if found.is_none() {
        // No sessions right now, but a batch checkout may survive from an earlier round —
        // you landed one task and are starting the next. Join it only while that batch is
        // still LIVE: once it has merged (or never had a commit), holding on would both
        // attract new work onto a dead branch and keep `git branch -d` from deleting it. So
        // a merged batch's checkout is released here rather than reused.
        if let Some(branch) = base_branch(ctx)? {
            if !batch_is_spent(&by_branch, &branch) {
                return Ok(Some(branch));
            }
            release_base_worktree(ctx)?;
        }
    }
    Ok(found)
}

/// The branch checked out in `.jkb/base`, if that worktree exists.
fn base_branch(ctx: &repo::RepoCtx) -> Result<Option<String>> {
    let base = session::base_worktree(&ctx.root);
    // "no branch recorded for `.jkb/base`" either way, which is what a caller does with an
    // unregistered base anyway.
    Ok(gitrepo::worktrees(&ctx.root)?
        .unwrap_or_default()
        .into_iter()
        .find(|w| session::same_path(&w.path, &base))
        .and_then(|w| w.branch))
}

/// Whether a batch branch has nothing left to give: every task recorded on it has finished,
/// one way or the other.
///
/// The same rule `staging::collect` uses to decide a batch is spent, so the picker and the
/// checkout cache cannot disagree about which batches are live. It used to ask `merge-tree`
/// whether the branch added anything to trunk, and then had to hand-correct the answer, because
/// a branch that adds nothing is either landed *or* freshly cut and still empty and refs cannot
/// tell those apart.
///
/// A batch nothing records is **not** spent: an unknown batch is more likely one this repo has
/// no tasks for than one that is finished, and losing a live batch is worse than reusing a
/// spent one.
fn batch_is_spent(by_branch: &BTreeMap<String, Vec<BranchTask>>, branch: &str) -> bool {
    let mut any = false;
    for t in by_branch.values().flatten() {
        if t.onto.as_deref() != Some(branch) {
            continue;
        }
        any = true;
        if !jkb_types::TaskStatus::is_terminal_str(Some(t.status.as_str())) {
            return false;
        }
    }
    any
}

/// Remove `.jkb/base`, freeing the branch it holds. It is only ever a checkout cache; `land`
/// makes a new one on demand.
fn release_base_worktree(ctx: &repo::RepoCtx) -> Result<()> {
    let base = session::base_worktree(&ctx.root);
    if base.exists() {
        gitrepo::worktree_remove(&ctx.root, &base, true)?;
    }
    Ok(())
}

/// The claim a session may take over, as [`judge_claim`] read and judged it. Only that function
/// makes one, so [`claim_session`] cannot take a claim nobody judged.
struct JudgedClaim {
    held: Option<String>,
}

/// Whether this run may take the session's claim: taking over from this session's own previous
/// process (a resume) or from a dead owner, and refusing any other live owner **by name** (design
/// D36.6). Read-only, so `task work` asks it before any git side effect.
///
/// **A session another Claude Code session is still running in is not taken over** (tasks S6.4,
/// decision E). Taking over the same worktree is otherwise how a session resumes, and it still is —
/// for the session that opened it, for a process with no Claude session of its own, and whenever the
/// opener has ended or is unknown to the registry. What is refused is a second Claude session starting
/// work in a checkout the registry says the first is still working in. Only a registry answer of
/// `live` refuses: unknown holds nothing back, as before.
fn judge_claim(kb: &Kb<'_>, facts: &TaskState, uid: &str, worktree: &Path) -> Result<JudgedClaim> {
    let held = facts.claim.clone();
    if let Some(prev) = &held {
        let same_session =
            owner::session_worktree(prev).is_some_and(|w| session::same_path(&w, worktree));
        // Proven gone, or we do not take it. See `start` for why unestablished holds.
        if !same_session && !owner::is_alive(prev).is_no() {
            let where_ = owner::session_worktree(prev).map_or_else(
                || format!("owner {prev}"),
                |w| format!("a session in {}", w.display()),
            );
            anyhow::bail!(
                "{uid} is already being worked by {where_} — finish or abandon that session, \
                 or work a different task"
            );
        }
        if same_session {
            refuse_a_running_opener(kb, uid, prev, worktree)?;
        }
    }
    Ok(JudgedClaim { held })
}

/// Take the session's claim [`judge_claim`] allowed — a compare-and-set against the owner it judged,
/// so a claim that changed hands since is refused rather than taken.
///
/// Returns the owner the claim was taken as.
///
/// `revoked` is the proof that the checkout's pending removal was cancelled first
/// ([`archive::revoke`]): a claim, and the `start` transition it writes, cannot be taken before it.
/// A take lost after a cancel — a race with another run, or the task ending — writes nothing, but
/// the cancel stays done, so the error says the checkout may now be kept.
fn claim_session(
    kb: &Kb<'_>,
    judged: JudgedClaim,
    revoked: archive::Revoked,
    facts: &TaskState,
    uid: &str,
    worktree: &Path,
    place: Place,
) -> Result<String> {
    let JudgedClaim { held } = judged;
    let cancelled = revoked.spend();
    let lost = |e: anyhow::Error| {
        if cancelled {
            e.context(format!(
                "the pending removal of {} was cancelled before the claim was lost; if nobody \
                 resumes it, `jkb task abandon {uid}` or remove it by hand",
                worktree.display()
            ))
        } else {
            e
        }
    };
    let opener = opener_for(kb, held.as_deref(), worktree).map_err(lost)?;
    let owner = owner::session_owner(worktree, opener.as_deref());
    let ok = kb
        .take(TakeAsk {
            uid: facts.uid.clone(),
            take: Take {
                owner: owner.clone(),
                displace: held,
            },
            place,
        })
        .map_err(lost)?;
    if !ok {
        return Err(lost(anyhow::anyhow!(
            "{uid} was claimed by someone else while this command was checking — nothing was \
             changed; run it again"
        )));
    }
    Ok(owner)
}

/// Which Claude Code session a session owner records as having opened the work.
///
/// This process's session — unless it is resuming a checkout somebody else opened and is not itself
/// a running session the registry knows (a person at a terminal, a subagent): then the opener it found
/// is kept. Writing its own id there, or none, cleared the only thing that stops a second running
/// session taking over the checkout while its opener still works in it (stage-2 review, round 2).
fn opener_for(kb: &Kb<'_>, held: Option<&str>, worktree: &Path) -> Result<Option<String>> {
    let mine = owner::claude_session();
    let found = held
        .filter(|h| owner::session_worktree(h).is_some_and(|w| session::same_path(&w, worktree)))
        .and_then(|h| AgentId::parse(h).opened_by().map(str::to_owned));
    Ok(match (mine, found) {
        (Some(mine), Some(found)) if mine != found => {
            if kb.session_state(&mine)? == SessionStateIs::Live {
                Some(mine)
            } else {
                Some(found)
            }
        }
        (None, Some(found)) => Some(found),
        (mine, _) => mine,
    })
}

/// `task abandon` — drop a session without landing it (design D36.6).
pub(crate) fn abandon(
    kb: &Kb<'_>,
    stores: &archive::Stores<'_>,
    uid: &str,
    force: bool,
    delete_branch: bool,
    json: bool,
) -> Result<()> {
    let ctx = repo::repo_ctx()?;
    // THE LAND LOCK, taken before anything is read, as `land` takes it. Without it an abandon run
    // while a land was mid-gate archived the session's worktree and reopened the task, and the land
    // then finished its graft: the commits on the target, the task `open` with its session gone.
    // Refused rather than waited for — a land's gate can run for minutes, and the user can rerun.
    let _lock = LandLease::acquire(kb, &ctx.key, LockFor::Abandon)?;
    let facts = kb.facts_for_write(uid)?;
    // Abandon does two separable things: it **disposes of the session**, and it **reopens the
    // task**. Only the second is wrong for a terminal task — a landed one is already merged
    // and a cancelled one was deliberately dropped, so putting either back on the ready
    // frontier (still tagged with its branch, re-dispatchable to the swarm) is the harm.
    //
    // Refusing outright was the first fix, and it stranded the session instead: `task set
    // --status cancelled` leaves the worktree, branch and claim in place, no other verb
    // removes them, and the workaround the refusal suggested — reopen, then abandon — caused
    // exactly the reopening it was guarding against. So the cleanup runs and the status is
    // left alone. The decision is taken inside the transaction below, against the status as
    // it is *then* — not against a snapshot from before a worktree removal that can take
    // long enough for a concurrent land to finish.
    let tags = &facts.tags;
    // Through the one rule (`repo::work_for`), not a third theory of it. This used to prefer the
    // session's branch and otherwise take the *first* recorded value — and `tag::applications`
    // orders by value, so a task carrying a stale `a-old` beside a live `z-live` had this command
    // delete `a-old` and forget its cut point under `--delete-branch`, while `jkb staging ls` and
    // `jkb task land` both named `z-live` as the branch the row was about. Abandon acted on a
    // branch the user was never shown, and reported it as though it were the one they clicked.
    //
    // That includes an adopted Claude Code checkout proven gone, whose registration still holds
    // the branch (`repo::resolve_work`): it goes through the already-gone disposal below, which
    // drops it or names the host command.
    let repo::Work {
        session: sess,
        branch,
        vanished,
    } = repo::work_for(&ctx, tags)?;
    // A session only the claim names — its location was never recorded — is still this task's.
    // The same rule `work` resumes by: with no live checkout a recorded branch names, the one the
    // claim names — whatever branches are recorded, since a `task start` before an interrupted
    // `task work` leaves one that is not the session's (stage-2 review, round 5). A live checkout
    // the claim names wins over a vanished registration, which is only the next best thing.
    let (sess, branch) = if sess.is_some() && !vanished {
        (sess, branch)
    } else {
        let sessions = session::discover(&ctx.root)?;
        let by_branch = kb.by_branch(&ctx.key)?;
        match claimed_session(&facts, &sessions, &by_branch).cloned() {
            Some(found) => {
                let b = found.branch.clone();
                (Some(found), Some(b))
            }
            None => (sess, branch),
        }
    };
    let branch = branch.with_context(|| format!("{uid} has no session"))?;

    // Abandoning is for **this** session's work. Since the swarm now records `branch=` and its
    // branch's land target so its tasks appear in the same views (D38), a task another IMPLEMENTER is
    // actively building is one right-click away — and `claim::clear` has no owner CAS, so it
    // would free a live claim and let the next SCHEDULER pass dispatch a second builder while
    // the first keeps going. Refuse a claim this session does not hold unless forced.
    let held = facts.claim.clone();
    if let Some(owner) = &held {
        let mine = sess.as_ref().is_some_and(|s| {
            owner::session_worktree(owner).is_some_and(|w| session::same_path(&w, &s.worktree))
        });
        // **Liveness**, the same rule `task work` and `task start` follow (D27.1/D36.6) —
        // not owner-string identity. Judging by name refused a claim left behind by a crashed
        // implementer or a session whose worktree was deleted by hand, so the one command that
        // exists to clean a session up was blocked by the wreckage it was there to remove, and
        // pointed the user at `jkb task release` for an owner that provably no longer exists.
        // What must be protected is work someone is *still doing*.
        if !mine && !owner::is_alive(owner).is_no() && !force {
            anyhow::bail!(
                "{uid} is claimed by {owner}, which is still alive — abandoning it would free \
                 a claim someone is working under (or is an owner whose liveness cannot be \
                 checked from here). Finish or abandon that work, use `jkb task release {uid} \
                 --owner {owner}` if you are sure it is gone, or pass --force."
            );
        }
    }

    let disposal = abandon_session(
        stores,
        &ctx,
        sess.as_ref(),
        &branch,
        uid,
        delete_branch,
        force,
    )?;
    let deferred = disposal.deferral();
    let (branch_fate, notes) = abandoned_branch(&ctx.root, &branch, delete_branch, &disposal)?;
    for note in notes {
        eprintln!("note: {note}");
    }

    // Release, and reopen unless the task is already finished (`task.abandon`).
    //
    // The land target is cleared **only** when the task is reopened, which is exactly when it stops
    // being true: an abandoned task is no longer landing on that batch. For a task that stays `done`
    // or `cancelled` it is history — which batch the work went to, or was dropped from.
    //
    // The claim released is only the one judged above, and nothing at all when there was none: it
    // was read before two git subprocesses, so a claim taken in the meantime belongs to a worker this
    // command never looked at, and the op changes nothing. The status is re-read in that transaction,
    // so a task that finished while this command was removing a worktree is not reopened by a
    // decision taken before that, and what is reported is what the transaction did. The lifecycle
    // decides the rest: a terminal task has no `abandon` transition. The checkout's cleanliness is
    // stated by this caller, which refused one it could not prove clean unless `--force` — the
    // operator supplying the fact.
    let Abandoned {
        released,
        reopened,
        status: final_status,
    } = kb.abandon(&facts.uid, held.as_deref())?;

    report_abandon(
        uid,
        &branch,
        &AbandonOutcome {
            released,
            reopened,
            final_status: &final_status,
            worktree_removed: disposal.worktree_removed(),
            registration_kept: disposal.registration_kept(),
            deferred,
            branch: branch_fate,
        },
        json,
    );
    Ok(())
}

/// What [`abandon_session`] did with the session's checkout — which decides who carries out
/// `--delete-branch`.
enum SessionDisposal {
    /// No disposal ran: there was no session, or its checkout was proven gone. Nothing has decided
    /// the branch, so `--delete-branch` is `abandon`'s own to carry out.
    NotRun,
    /// `dispose` archived the checkout and applied `--delete-branch` itself, at the head it read
    /// from the tree. Its verdict stands: re-deciding it here at the CURRENT tip, which always
    /// matches, deleted the very branch `dispose` had just kept and said so.
    Archived {
        /// Why `dispose` did not delete the branch it was asked to, if it did not.
        branch_note: Option<String>,
        /// Why git still registers the moved checkout, with the host-side command, if it does.
        unregistered: Option<String>,
    },
    /// Not moved; the record's plan carries the decision to the sweep.
    Deferred(archive::Deferral),
    /// The checkout was proven gone, and git's registration of it could not be dropped from here
    /// (inside the sandbox, another worktree's read-only entry). That registration still holds the
    /// branch, so `--delete-branch` cannot be carried out here either: the note says what to run
    /// where `.git/worktrees` is writable, the deletion included when it was asked for.
    StillRegistered(String),
}

impl SessionDisposal {
    const fn deferral(&self) -> Option<&archive::Deferral> {
        match self {
            Self::Deferred(d) => Some(d),
            Self::NotRun | Self::Archived { .. } | Self::StillRegistered(_) => None,
        }
    }

    /// The host-side remedy for a registration of the checkout git still holds, or `None` when
    /// nothing is owed — one value for the stderr note and the `--json` field, as `land` reports it.
    fn registration_kept(&self) -> Option<&str> {
        match self {
            Self::StillRegistered(note) => Some(note),
            Self::Archived { unregistered, .. } => unregistered.as_deref(),
            Self::NotRun | Self::Deferred(_) => None,
        }
    }

    /// Whether THIS run took the checkout away, and git no longer has it: archived, with its
    /// registration dropped. Not a checkout that was already gone — nothing was removed — and not
    /// one whose registration was kept, which git still lists and which still holds the branch.
    const fn worktree_removed(&self) -> bool {
        matches!(
            self,
            Self::Archived {
                unregistered: None,
                ..
            }
        )
    }
}

/// The branch half of `abandon`, once the checkout is dealt with: what became of the branch, and
/// the lines to print about a deletion asked for and not carried out.
///
/// Deleting the branch leaves the history alone, and that is correct: an entry says what happened
/// at a moment, and a branch deleted afterwards does not make it untrue. Nothing is keyed by the
/// name, so the next `jkb task work` cutting a **new** branch under the same name cannot inherit
/// anything from the old one.
///
/// # Errors
/// Returns an error only if `git` cannot be executed to ask whether the branch is still there.
fn abandoned_branch(
    root: &Path,
    branch: &str,
    delete_branch: bool,
    disposal: &SessionDisposal,
) -> Result<(BranchFate, Vec<String>)> {
    let mut notes = Vec::new();
    match disposal {
        // ONLY when no disposal ran. Not while a deferred worktree still holds the branch: the
        // decision is already in the record's `Plan`, and `delete_branch_if_any` applies it once
        // the tree is out of the way (a `git branch -D` here once bailed through `?` before the
        // claim was released, wedging the task). And not after an archive: `dispose` deleted, or
        // kept and reported, already. Through the disposal's own compare-and-delete at the tip
        // read just before, so a branch git cannot speak for, one checked out elsewhere, or one
        // that moves in between is kept and said so — never a bail ahead of the claim release.
        SessionDisposal::NotRun if delete_branch => notes.extend(delete_abandoned_branch(
            root,
            branch,
            archive::branch_tip(root, branch),
        )),
        SessionDisposal::Archived {
            branch_note,
            unregistered,
        } => notes.extend(branch_note.iter().chain(unregistered).cloned()),
        SessionDisposal::StillRegistered(note) => notes.push(note.clone()),
        SessionDisposal::NotRun | SessionDisposal::Deferred(_) => {}
    }
    // Read from git rather than from what this function did, asked once after everything that
    // could have removed it, and folded into ONE value so no two lines can disagree. Three-valued:
    // an unestablished answer is reported as still there, since saying a branch was deleted when
    // git could not say is what stops somebody looking for it. "The reaper will delete it" is a
    // claim about the RECORD, not the branch: with the tree archived (or already gone) there is
    // no record, so nothing will ever apply the plan and the operator has to do it themselves.
    let fate = branch_fate(
        delete_branch,
        gitrepo::has_branch(root, branch)?,
        disposal
            .deferral()
            .is_some_and(archive::Deferral::will_be_swept),
    );
    Ok((fate, notes))
}

/// `abandon --delete-branch`'s own deletion, when no disposal ran: at the tip `read` found, and
/// only while the branch is still there. The line to print when it was not deleted, if any.
fn delete_abandoned_branch(root: &Path, branch: &str, read: archive::Tip) -> Option<String> {
    let at = read.oid().map(str::to_owned);
    archive::delete_branch_planned(root, branch, at.as_deref(), read).note(root, branch)
}

/// Dispose of an abandoned session, if there is one, and say why not when it could not be moved.
///
/// Split out so `cmd_task_abandon` stays readable; the decision itself is the caller's and is
/// recorded in the [`archive::Plan`], which is what the sweep applies later.
fn abandon_session(
    stores: &archive::Stores<'_>,
    ctx: &repo::RepoCtx,
    sess: Option<&session::Session>,
    branch: &str,
    uid: &str,
    delete_branch: bool,
    force: bool,
) -> Result<SessionDisposal> {
    let Some(sess) = sess else {
        return Ok(SessionDisposal::NotRun);
    };
    // ALREADY GONE is its own outcome, not a deferral. Without this arm `dispose` reported that
    // the tree "could not be archived from in here" — true, but because there was nothing to
    // archive — and handed `--delete-branch` to a sweep with nothing to do, so the branch was
    // never deleted here and never deleted there. `land` has had this arm since D36.4.
    // PROVEN gone, not merely un-stat-able. `Path::exists()` reports `false` for any stat error,
    // so an untraversable `.jkb/work` took this shortcut for a session that was still there —
    // skipping `dispose`, so no record was written, and returning to a caller that then deletes
    // the branch on `--delete-branch`. An abandoned branch holds the only copy of its commits (as
    // the comment below says), so that pair is: commits deleted, checkout orphaned, nothing
    // tracking it. `Unknown` falls through instead, where the dirty check refuses with something
    // the operator can act on, and `--force` reaches `dispose`, which records rather than bails.
    if presence::present_under(&sess.worktree, &ctx.root)
        .fact()
        .is_no()
    {
        // Its registration dropped by path, through the one rule `dispose` uses — or, where that
        // cannot be done from here, the host-side command, said rather than swallowed.
        return Ok(
            match archive::unregister(&ctx.root, &sess.worktree, branch, delete_branch, "is gone") {
                Some(note) => SessionDisposal::StillRegistered(note),
                None => SessionDisposal::NotRun,
            },
        );
    }
    {
        if !force {
            // `--force` is the answer to both a dirty tree and an unreadable one: it records
            // that the operator accepts whatever is in there (`Plan::accept_dirty`), which is
            // the same decision either way.
            //
            // The two refusals are worded apart, because they want different next steps: a
            // checkout git could not read may hold nothing to commit at all. And a dirty one gets
            // the same `Deletions` caveat `jkb task land` appends, through the same renderer —
            // this is the verb `Remedy::CommitOrForce` sends the operator to, so "commit them"
            // over a part-way removal here is the 152-deletion advice all over again.
            let dirty = gitrepo::is_dirty(&sess.worktree, &ctx.root)?;
            if dirty.is_yes() {
                let hint = gitrepo::deletions_only(&sess.worktree, &ctx.root)?
                    .refusal_suffix(&sess.worktree);
                anyhow::bail!(
                    "{} has uncommitted changes — commit them, or pass --force to discard \
                     whatever is there.{hint}",
                    sess.worktree.display()
                );
            }
            anyhow::ensure!(
                dirty.is_no(),
                "git could not read {}, so it cannot be established as having no uncommitted \
                 changes — `git -C {} status` will say what git makes of the directory; pass \
                 --force to discard whatever is there",
                sess.worktree.display(),
                sess.worktree.display()
            );
        }
        // ARCHIVED, not removed — the same rule `land` follows, through the same function.
        // `git worktree remove` unlinks the tree and stops at the first refusal, so run from
        // inside a sandboxed session this verb gutted the checkout it was asked to drop. It is
        // also the verb an operator naturally reaches for to clear the directory a deferred
        // landing leaves behind, which made it the likeliest route to that state.
        //
        // The branch is deleted only when asked: an abandoned branch holds the only copy of real
        // work, which is why `--force` here discards a dirty tree but never the commits.
        match archive::dispose(
            stores,
            &ctx.root,
            &sess.worktree,
            branch,
            uid,
            archive::Plan {
                // THE OPERATOR'S decision, recorded so the sweep applies it rather than
                // land's. An abandoned branch holds the only copy of real work, and the
                // reaper used to force-delete it a quarter of an hour after this verb had
                // printed "branch kept".
                delete_branch,
                // `--force` means exactly "I accept what is uncommitted in there".
                // Unrecorded, the sweep's own dirty check held the record for ever over the
                // question the operator had already answered.
                accept_dirty: force,
            },
        )? {
            archive::Disposed::Archived {
                branch_note,
                unregistered,
                ..
            } => Ok(SessionDisposal::Archived {
                branch_note,
                unregistered,
            }),
            archive::Disposed::Deferred(d) => Ok(SessionDisposal::Deferred(d)),
        }
    }
}

/// What `abandon` actually did, so the report is built from outcomes rather than from the flags
/// that were asked for.
struct AbandonOutcome<'a> {
    /// The claim this command judged was released. `false` when someone else took the task while it
    /// ran — their claim is left alone, and the task is not reopened under them.
    released: bool,
    reopened: bool,
    final_status: &'a str,
    /// This run archived the checkout and git no longer registers it
    /// ([`SessionDisposal::worktree_removed`]). False with no session, with a checkout that was
    /// already gone, and with one whose registration was kept.
    worktree_removed: bool,
    /// Git still registers the checkout, so it still holds the branch: the host-side remedy, the
    /// same sentence printed on stderr. `None` when nothing is owed.
    registration_kept: Option<&'a str>,
    /// Why the checkout could not be archived from here, and what will become of the record —
    /// so the sentence about `jkb task reap` is derived rather than assumed.
    deferred: Option<&'a archive::Deferral>,
    /// What became of the branch. One value rather than "was it asked for" beside "did it
    /// happen", because the report printed both "branch kept — delete it with `git branch -D`"
    /// and the deferred-deletion sentence from those two, which contradict — and the first's
    /// remedy cannot work anyway while the deferred worktree still holds the branch.
    branch: BranchFate,
}

fn report_abandon(uid: &str, branch: &str, out: &AbandonOutcome<'_>, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::json!({
                "uid": uid, "abandoned": true, "branch": branch, "reopened": out.reopened,
                "claim_released": out.released,
                "status": out.final_status,
                // What happened, not what was asked for: `--delete-branch` on a branch that was
                // already gone deletes nothing.
                "worktree_removed": out.worktree_removed,
                // Git still registers the checkout, so it still holds the branch: the host-side
                // remedy, the same sentence printed on stderr — as `land --json` reports it.
                "registration_kept": out.registration_kept,
                "branch_deleted": out.branch == BranchFate::Deleted,
                "branch_owed_to_reaper": out.branch == BranchFate::OwedToTheReaper,
                "worktree_deferred": out.deferred.map(|d| d.why.clone()),
                "worktree_deferred_sweepable": out.deferred.map(archive::Deferral::will_be_swept),
            })
        );
    } else {
        if out.reopened {
            println!("abandoned {uid}; it is open again");
        } else if !out.released {
            println!(
                "abandoned the session for {uid}, but it was claimed by another worker meanwhile — \
                 their claim is kept, and it stays {}",
                out.final_status
            );
        } else {
            println!(
                "abandoned the session for {uid}; it stays {}",
                out.final_status
            );
        }
        // DERIVED from the verdict on the record, not from the fact that one was written. See
        // `report_landing` for the same correction: a record the sweep cannot act on was being
        // reported as work in hand.
        if let Some(d) = out.deferred {
            println!(
                "  the checkout could not be archived from in here ({}), so {}",
                d.why,
                d.outlook()
            );
        }
        // ONE line about the branch, from one value.
        match out.branch {
            BranchFate::Deleted | BranchFate::Absent => {}
            BranchFate::OwedToTheReaper => println!(
                "  branch {branch} will be deleted when `jkb task reap` archives the checkout"
            ),
            BranchFate::Kept => {
                println!("  branch {branch} kept — delete it with `git branch -D {branch}`");
            }
        }
    }
}

/// `task sessions` — what is in flight in this repo.
pub(crate) fn sessions(kb: &Kb<'_>, stores: &archive::Stores<'_>, json: bool) -> Result<()> {
    let ctx = repo::repo_ctx()?;
    let sessions = session::discover(&ctx.root)?;
    let by_branch = kb.by_branch(&ctx.key)?;
    // Which checkouts are finished and merely waiting to be moved. In the container EVERY landing
    // produces one — a session cannot archive its own worktree — so without this the listing an
    // operator reads to find live work is mostly finished work, in rows identical to it.
    // FROM THE VERDICT, not from the existence of a record. `[awaiting archive]` means "work
    // already done that nothing has moved yet"; a record the sweep is going to HOLD means the
    // opposite, and rendering the two the same is the hand-written "a sweep will finish this"
    // claim the verdict seam exists to stop. `pending_outlook` also applies supersession, so a
    // withdrawn record does not put a badge on a live session.
    //
    // ONE read, partitioned — not two filtered reads of the same thing. Each `pending_outlook`
    // re-observes every record, which means a `git worktree list` and a `git status` per pending
    // checkout; asked twice they can disagree, and a worktree that changed underneath between the
    // two calls would land in BOTH sets or in NEITHER. Two answers to one question, which is the
    // shape `pending_outlook` was just introduced to remove from these two surfaces.
    //
    // Held records get their own set rather than being folded into the one above, so the listing
    // can say a checkout needs attention rather than silently omitting it — an absent badge reads
    // as "nothing outstanding".
    let (stuck, awaiting): (std::collections::BTreeSet<PathBuf>, _) =
        archive::pending_outlook(stores)
            .map(|rows| {
                let (held, moving): (Vec<_>, Vec<_>) = rows
                    .into_iter()
                    .partition(|(_, v)| matches!(v, archive::Verdict::Hold(_)));
                let paths = |rs: Vec<(archive::Entry, archive::Verdict)>| {
                    rs.into_iter().map(|(e, _)| e.worktree).collect()
                };
                (paths(held), paths(moving))
            })
            .unwrap_or_default();

    let mut rows = Vec::new();
    for s in &sessions {
        let task = by_branch.get(&s.branch).and_then(|ts| task_on(ts));
        let onto = task.and_then(|t| t.onto.clone());
        // Resolved first: a recorded land target whose branch has since been deleted cannot be
        // counted against, and `ahead_count` refuses an operand it cannot resolve rather than
        // answering zero.
        let onto_ref = match &onto {
            Some(o) => gitrepo::branch_ref(&ctx.root, o, gitrepo::Prefer::Local)?,
            None => None,
        };
        // `None`, never `0`: a recorded land target that no longer exists makes the count
        // unknowable, and zero already means "nothing to land" to every other reader. This is the
        // fourth call site of `ahead_count` and the last one still folding the two together.
        let ahead = match &onto_ref {
            Some(reference) => Some(gitrepo::ahead_count(&ctx.root, reference, &s.branch)?),
            None => None,
        };
        // A branch that shares no history with its target has no count worth printing: `null`,
        // with the reason beside it.
        let unrelated = ahead.is_some_and(gitrepo::Ahead::is_unrelated);
        let ahead = ahead.and_then(gitrepo::Ahead::count);
        // Deliberately no "attended" flag: nothing here can observe whether anyone is sitting
        // in a session. The owner's pid belongs to the one-second `jkb task work` process, so
        // a flag built on it reads "unattended" for the session you are working in and tells
        // you to abandon it. What IS observable — uncommitted work, commits ahead — is
        // reported instead (design D36.6).
        rows.push(serde_json::json!({
            "session": s.name,
            "worktree": s.worktree,
            "branch": s.branch,
            "onto": onto,
            "uid": task.map(|t| t.uid.clone()),
            "title": task.map(|t| t.title.clone()),
            "status": task.map(|t| t.status.clone()),
            // Three-valued, like every other reader of this: `"unknown"` is a checkout git
            // could not read, which `jkb task land` refuses and which a listing must not
            // render as the clean, landable `false`.
            "dirty": gitrepo::is_dirty(&s.worktree, &ctx.root)?.as_str(),
            "commits": ahead,
            "unrelated_history": unrelated,
            "awaiting_archive": awaiting.iter().any(|w| session::same_path(w, &s.worktree)),
            // Distinct from the above rather than folded into it: "nothing will move this until
            // you act" is a different fact from "something will", and a consumer that saw only
            // one flag could not tell either from "there is no record at all".
            "archive_blocked": stuck.iter().any(|w| session::same_path(w, &s.worktree)),
        }));
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else if rows.is_empty() {
        println!("(no sessions in {})", ctx.key);
    } else {
        for r in &rows {
            // Three-valued, like the field it reads. `as_bool` here would have quietly dropped
            // the badge the moment `dirty` became a string, and an unreadable checkout must not
            // render as the clean, landable case — it is the one `jkb task land` refuses.
            let dirty = match r["dirty"].as_str() {
                Some("yes") => " [uncommitted]",
                Some("unknown") => " [unreadable]",
                _ => "",
            };
            // Said in the row, because it is the difference between work to pick up and work
            // already done that nothing has moved yet.
            let awaiting = if r["archive_blocked"].as_bool().unwrap_or(false) {
                " [archive blocked — see `jkb doctor`]"
            } else if r["awaiting_archive"].as_bool().unwrap_or(false) {
                " [awaiting archive]"
            } else {
                ""
            };
            // Three states, not two: a count, a target that has been deleted, and a session that
            // never recorded one. Folding the last into the second sent people looking for a
            // branch nobody had removed.
            let commits = match (r["commits"].as_u64(), r["onto"].as_str()) {
                (Some(n), _) => format!("{n} commit(s)"),
                (None, Some(onto)) if r["unrelated_history"].as_bool() == Some(true) => {
                    format!("shares no history with {onto}")
                }
                (None, Some(onto)) => format!("commits unknown ({onto} no longer exists)"),
                (None, None) => "commits unknown (no land target recorded)".to_owned(),
            };
            println!(
                "{:<28} {} → {}  {commits}{dirty}{awaiting}",
                r["session"].as_str().unwrap_or("?"),
                r["branch"].as_str().unwrap_or("?"),
                r["onto"].as_str().unwrap_or("?"),
            );
            if let Some(uid) = r["uid"].as_str() {
                // An older daemon sends no title: the uid alone, as before.
                match r["title"].as_str().filter(|t| !t.is_empty()) {
                    Some(title) => println!(
                        "  {uid} — {title} ({})",
                        r["status"].as_str().unwrap_or("?")
                    ),
                    None => println!("  {uid} ({})", r["status"].as_str().unwrap_or("?")),
                }
            }
        }
    }
    Ok(())
}

/// `task gate` — show the command that verifies a landing here (D36.5). Setting and clearing it are
/// host commands (decision A), done by the caller before this reports.
pub(crate) fn gate(kb: &Kb<'_>, json: bool) -> Result<()> {
    let ctx = repo::repo_ctx()?;
    let stored = kb.gate(&ctx.key)?;
    let detected = if stored.is_none() {
        session::autodetect_gate(&ctx.root)
    } else {
        None
    };
    if json {
        println!(
            "{}",
            serde_json::json!({"repo": ctx.key, "gate": stored, "would_detect": detected})
        );
    } else {
        match (&stored, &detected) {
            (Some(g), _) => println!("gate for {}: {g}", ctx.key),
            (None, Some(d)) => println!("gate for {}: (none stored; would use {d})", ctx.key),
            (None, None) => println!(
                "gate for {}: (none — landings here are UNVERIFIED; set one with \
                 `jkb task gate '<cmd>'`)",
                ctx.key
            ),
        }
    }
    Ok(())
}

/// The discovered session the task's claim names, if its claim is a session owner whose checkout is
/// one of `sessions` — how a session whose location was never recorded is still found.
///
/// **Not if another task records that session's branch.** Session names are minted from a task's
/// slug, so two tasks can mint the same name; a checkout sitting at the claimed path that another task
/// has since recorded is that task's, and resuming or abandoning it from here would take over, or
/// archive, somebody else's work (stage-2 review, round 5).
fn claimed_session<'s>(
    facts: &TaskState,
    sessions: &'s [session::Session],
    by_branch: &BTreeMap<String, Vec<BranchTask>>,
) -> Option<&'s session::Session> {
    let worktree = owner::session_worktree(facts.claim.as_deref()?)?;
    sessions
        .iter()
        .find(|s| session::same_path(&s.worktree, &worktree))
        .filter(|s| {
            by_branch
                .get(&s.branch)
                .is_none_or(|ts| ts.iter().all(|t| t.uid == facts.uid))
        })
}

/// The task a session on a branch is for, when several tasks record that branch: an unfinished one if
/// there is one, since that is the work the checkout is being used for, else the first.
pub(crate) fn task_on(tasks: &[BranchTask]) -> Option<&BranchTask> {
    tasks
        .iter()
        .find(|t| !jkb_types::TaskStatus::is_terminal_str(Some(t.status.as_str())))
        .or_else(|| tasks.first())
}

/// Refuse to take over a session worktree another, still-running Claude Code session opened (decision
/// E): **two top-level sessions in one checkout**, each overwriting the other's work.
///
/// Refused only when both are established: the opener is `live` in the registry, and so is the
/// session asking. A process with no session of its own (a person at a terminal) and a session the
/// registry does not know are let through, as before. A subagent is neither: its
/// `CLAUDE_CODE_SESSION_ID` is its parent's (measured 2026-12-15: a reviewer subagent's was its
/// coordinator's session, and its ticket was bound under it), so resuming its parent's checkout is
/// `mine == opener` and is let through. (An earlier note here said a subagent's id was its own; that
/// measurement was wrong.)
fn refuse_a_running_opener(kb: &Kb<'_>, uid: &str, held: &str, worktree: &Path) -> Result<()> {
    let prev = AgentId::parse(held);
    let Some(opener) = prev.opened_by() else {
        return Ok(());
    };
    let Some(mine) = owner::claude_session() else {
        return Ok(());
    };
    if mine == opener
        || kb.session_state(opener)? != SessionStateIs::Live
        || kb.session_state(&mine)? != SessionStateIs::Live
    {
        return Ok(());
    }
    anyhow::bail!(
        "{uid}'s session in {} was opened by Claude Code session {opener}, which is still running — \
         two sessions in one checkout overwrite each other's work. Continue in that session, wait \
         for it to end, or if you are sure it is gone, `jkb task release {uid} --owner {held}`.",
        worktree.display()
    )
}

/// What a [`LandLease`] is taken for, which is what its refusal explains.
#[derive(Clone, Copy)]
pub(crate) enum LockFor {
    /// `jkb task land`: grafting and gating one session.
    Land,
    /// `jkb task abandon`: removing a session's worktree, which a land may be grafting or gating.
    Abandon,
}

impl LockFor {
    const fn why(self) -> &'static str {
        match self {
            Self::Land => "landing is serial so its gate result stays meaningful",
            Self::Abandon => {
                "abandoning refuses while one runs, because a land in progress may be grafting \
                 this session's commits or gating them, and removing the worktree under it would \
                 leave them on the target with the task reopened"
            }
        }
    }
}

/// An exclusive hold on a repo's landing: the `land:<repo>` lease, released on drop (tasks S6.4 stage 4,
/// decision D).
///
/// Landing must be serial: two sessions grafting at once would each run the gate against a tree the
/// other is about to change, which is exactly the "green alone, red together" case the gate exists to
/// catch (design D36.4). `jkb task abandon` takes it too ([`LockFor::Abandon`]): it removes the worktree
/// a land grafts from, so the two must not interleave. The lock was a file in the repo holding a pid, which a process on the other
/// side of the container bind cannot probe — each side would read the other's live lock as stale.
///
/// **Stale only when its holder is proven gone**, asked in this order: a process this host can probe
/// decides it — dead is stale, alive is not, whatever became of its session (a land left running by a
/// Claude Code that died is still grafting); only a process this host cannot probe falls back to the
/// Claude Code session it names, stale once that session has ended in the registry. Anything else is
/// respected — a land killed on another host in a session nobody saw end leaves the lease until an
/// operator runs `jkb task land --break-lock` on the host.
pub(crate) struct LandLease<'a> {
    kb: Kb<'a>,
    name: String,
    /// `<owner> <nonce> <claude session or ->`, exactly as taken.
    holder: String,
}

impl<'a> LandLease<'a> {
    /// The lease's name for a repo.
    pub(crate) fn name(repo_key: &str) -> String {
        format!("{}{repo_key}", jkb_api::removals::LAND_LEASE_PREFIX)
    }

    /// Take the lease for `purpose`, or fail naming who holds it.
    pub(crate) fn acquire(kb: &Kb<'a>, repo_key: &str, purpose: LockFor) -> Result<Self> {
        let name = Self::name(repo_key);
        let nonce = format!(
            "{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let holder = format!(
            "{} {nonce} {}",
            owner::self_owner(),
            owner::claude_session().unwrap_or_else(|| "-".to_owned())
        );
        for _ in 0..2 {
            if kb.lease_take(&name, &holder, None)? {
                return Ok(Self {
                    kb: *kb,
                    name,
                    holder,
                });
            }
            let Some(current) = kb.lease_holder(&name)? else {
                continue;
            };
            anyhow::ensure!(
                Self::gone(kb, &current)?,
                "a `jkb task land` or `jkb task abandon` is running for this repo ({}) — {}; wait \
                 for it to finish, or, if it is gone for good, run `jkb task land --break-lock` on \
                 the host",
                Self::describe(&current),
                purpose.why()
            );
            if kb.lease_take(&name, &holder, Some(&current))? {
                return Ok(Self {
                    kb: *kb,
                    name,
                    holder,
                });
            }
        }
        anyhow::bail!("could not take the land lease {name}; try again")
    }

    /// Whether the holder is proven gone: its process dead on this host, or — only when its process
    /// cannot be judged from here — the session it names ended.
    fn gone(kb: &Kb<'_>, holder: &str) -> Result<bool> {
        let mut parts = holder.split_whitespace();
        let owner_id = parts.next().unwrap_or_default();
        // Its process answers first, both ways: a live one holds the lease whatever became of the
        // session it ran in — a land left running by a Claude Code that died is still grafting.
        let alive = owner::is_alive(owner_id);
        if alive.is_no() {
            return Ok(true);
        }
        if alive.is_yes() {
            return Ok(false);
        }
        match parts.nth(1) {
            Some(session) if session != "-" && jkb_types::is_session_id(session) => {
                Ok(kb.session_state(session)? == SessionStateIs::Ended)
            }
            _ => Ok(false),
        }
    }

    fn describe(holder: &str) -> String {
        let mut parts = holder.split_whitespace();
        let owner_id = parts.next().unwrap_or("holder unknown");
        match parts.nth(1).filter(|s| *s != "-") {
            Some(session) => format!("{owner_id}, Claude Code session {session}"),
            None => owner_id.to_owned(),
        }
    }

    /// Drop the lease for `repo_key` whoever holds it — the operator's escape; host only. The holder
    /// as stored, and as a person reads it.
    pub(crate) fn break_held(kb: &Kb<'_>, repo_key: &str) -> Result<Option<(String, String)>> {
        Ok(kb.lease_break(&Self::name(repo_key))?.map(|h| {
            let described = Self::describe(&h);
            (h, described)
        }))
    }
}

impl Drop for LandLease<'_> {
    fn drop(&mut self) {
        let _ = self.kb.lease_release(&self.name, &self.holder);
    }
}

#[cfg(test)]
mod tests {
    use super::{batch_is_spent, judge_existing_claim, open_worktree, task_on, Kb, Landed};
    use jkb_api::sessions::BranchTask;
    use std::collections::BTreeMap;

    /// A claim held by the caller's own Claude session (its main agent, or another of its agents) is
    /// kept, never taken; another live session's is still refused, and a free task or the caller's
    /// own claim is taken as before.
    #[test]
    fn a_claim_of_the_callers_own_claude_session_is_kept_and_another_sessions_refused() {
        let cwd = std::path::Path::new("/nowhere");
        let me = "claude-session:s-1:impl-1";
        assert!(judge_existing_claim(Some("claude-session:s-1"), me, "task:t", cwd).unwrap());
        assert!(judge_existing_claim(Some("claude-session:s-1:other"), me, "task:t", cwd).unwrap());
        let e = judge_existing_claim(Some("claude-session:s-2"), me, "task:t", cwd).unwrap_err();
        assert!(e.to_string().contains("still alive"), "{e}");
        assert!(
            judge_existing_claim(Some("claude-session:s-2:impl-1"), me, "task:t", cwd).is_err()
        );
        assert!(!judge_existing_claim(None, me, "task:t", cwd).unwrap());
        assert!(!judge_existing_claim(Some(me), me, "task:t", cwd).unwrap());
        // An owner that is no Claude session's is never matched to one by this rule.
        assert!(judge_existing_claim(Some("agent:x"), "agent:y", "task:t", cwd).is_err());
    }

    /// `task work`'s checkout: a live one of the branch wherever it is, else the caller's own Claude
    /// Code worktree, else `.jkb/work/<name>`.
    #[test]
    fn task_work_resumes_a_live_checkout_else_adopts_its_own_worktree() {
        use crate::session::Session;
        use std::path::{Path, PathBuf};
        let root = Path::new("/r");
        let own = PathBuf::from("/r/.claude/worktrees/agent-1");
        let live = |name: &str, worktree: &str| Session {
            name: name.to_owned(),
            worktree: PathBuf::from(worktree),
            branch: format!("task/{name}"),
        };
        let elsewhere = [live("t", "/r/.claude/worktrees/agent-2")];
        assert_eq!(
            super::session_checkout(root, &elsewhere, Some(&own), "task/t", "t"),
            PathBuf::from("/r/.claude/worktrees/agent-2"),
            "a live checkout is resumed, not forked into this worktree"
        );
        assert_eq!(
            super::session_checkout(root, &[], Some(&own), "task/t", "t"),
            own,
            "no checkout yet: this worktree is adopted"
        );
        assert_eq!(
            super::session_checkout(root, &[], None, "task/t", "t"),
            PathBuf::from("/r/.jkb/work/t"),
            "outside a Claude Code worktree, as before"
        );
    }

    /// `task work`'s pre-check honours whatever refusal `task.facts` reports, whatever the status.
    /// It used to re-state `is_terminal` beside the machine's answer and drop any refusal of a task
    /// that was not terminal — which then came back from the write, after the git work had run.
    #[test]
    fn the_work_pre_check_honours_every_reported_refusal() {
        let state =
            |status: &str, terminal: bool, refusal: Option<&str>| jkb_api::sessions::TaskState {
                uid: "task:t".to_owned(),
                status: status.to_owned(),
                tags: BTreeMap::new(),
                review: jkb_core::reviews::ReviewState::default(),
                claim: None,
                land_target: None,
                start_refusal: refusal.map(str::to_owned),
                terminal,
                open_subtasks: false,
                writable: true,
                landed: None,
                record_grants: Vec::new(),
            };
        let e = super::refuse_unstartable("task:t", &state("needs_review", false, Some("no")))
            .unwrap_err();
        assert_eq!(e.to_string(), "task:t: no");
        assert!(super::refuse_unstartable("task:t", &state("done", true, Some("no"))).is_err());
        assert!(super::refuse_unstartable("task:t", &state("open", false, None)).is_ok());
    }

    /// `abandon --delete-branch` deletes at the tip it read. A commit landing between that read
    /// and the delete — simulated by moving the branch after reading it — is kept with its branch
    /// and reported. `git branch -D` deleted it, and the abandoned branch is the only copy.
    #[test]
    fn an_abandoned_branch_that_moves_after_it_was_read_is_kept() {
        use crate::archive::{self, tests::git};
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        let (wt, branch, _) = archive::tests::session(&repo, "sess");
        // Nothing has it checked out, as after the disposal archived the session.
        git(&wt, &["checkout", "-q", "--detach"]);
        let read = archive::branch_tip(&repo, &branch);
        std::fs::write(wt.join("late.txt"), "in the window").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-qm", "late work"]);
        let now = git(&wt, &["rev-parse", "HEAD"]);
        git(&repo, &["branch", "-f", &branch, &now]);

        let note = super::delete_abandoned_branch(&repo, &branch, read).expect("reported");

        assert_eq!(
            git(&repo, &["rev-parse", &format!("refs/heads/{branch}")]),
            now,
            "the branch survives, with the commit that landed in the window"
        );
        assert!(note.contains(&now) && note.contains(&branch), "{note}");

        // And with nothing in the window, it is deleted, silently.
        let read = archive::branch_tip(&repo, &branch);
        assert_eq!(super::delete_abandoned_branch(&repo, &branch, read), None);
        assert!(git(&repo, &["branch", "--list", &branch]).is_empty());
    }

    /// The composed path: `dispose` archives the session and keeps its branch, because the branch
    /// moved past the head read from the tree. `abandon` used to follow that with its own delete at
    /// the CURRENT tip — which always matches — so the branch `dispose` had just kept, and said it
    /// kept, was deleted silently. `dispose`'s verdict stands: kept, one note, reported as kept.
    #[test]
    fn abandon_does_not_redecide_a_branch_its_disposal_kept() {
        use crate::archive::{self, tests::git};
        use jkb_api::LocalBackend;
        let t = tempfile::tempdir().unwrap();
        let db = t.path().join("jkb.db");
        let b = LocalBackend::new(jkb_core::Db::open(&db).unwrap()).with_actor("cli");
        let stores = archive::Stores::new(Kb::new(&b), Some(&db)).with_shared_root(t.path());
        let repo = t.path().join("repo");
        let (wt, branch, head) = archive::tests::session(&repo, "sess");
        // The checkout is left detached one commit behind its branch.
        std::fs::write(wt.join("late.txt"), "past the read").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-qm", "late work"]);
        let moved = git(&wt, &["rev-parse", "HEAD"]);
        git(&wt, &["checkout", "-q", "--detach", &head]);
        let ctx = crate::repo::RepoCtx {
            root: repo.clone(),
            key: "repo".to_owned(),
            trunk: None,
        };
        let sess = crate::session::Session {
            name: "sess".to_owned(),
            worktree: wt.clone(),
            branch: branch.clone(),
        };

        let disposal =
            super::abandon_session(&stores, &ctx, Some(&sess), &branch, "task:t", true, false)
                .unwrap();
        assert!(
            matches!(disposal, super::SessionDisposal::Archived { .. }),
            "the premise: archived"
        );
        let (fate, notes) = super::abandoned_branch(&repo, &branch, true, &disposal).unwrap();

        assert_eq!(
            git(&repo, &["rev-parse", &format!("refs/heads/{branch}")]),
            moved,
            "the branch dispose kept survives, with `late work`"
        );
        assert_eq!(notes.len(), 1, "exactly one note, dispose's: {notes:?}");
        assert!(notes[0].contains(&moved), "{notes:?}");
        assert!(fate == crate::BranchFate::Kept, "reported as kept");
    }

    /// A branch another worktree has checked out is kept and reported. `git branch -D` refused
    /// it too, but through a `?` that bailed before the claim was released; `update-ref` would
    /// delete it out from under that checkout.
    #[test]
    fn an_abandoned_branch_checked_out_elsewhere_is_kept() {
        use crate::archive::{self, tests::git};
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        let (wt, branch, head) = archive::tests::session(&repo, "sess");

        let read = archive::branch_tip(&repo, &branch);
        let note = super::delete_abandoned_branch(&repo, &branch, read).expect("reported");

        assert_eq!(
            git(&repo, &["rev-parse", &format!("refs/heads/{branch}")]),
            head,
            "the checked-out branch is kept"
        );
        assert_eq!(
            git(&wt, &["rev-parse", "HEAD"]),
            head,
            "and its checkout intact"
        );
        assert!(note.contains("checked out"), "{note}");
    }

    /// One refused task on a branch the merge queue records answers as a refusal of that task, not an
    /// error: the caller records the branch's other tasks and reports the refused one held.
    #[test]
    fn a_task_the_caller_may_not_land_is_held_and_its_siblings_still_land() {
        use jkb_api::{Backend as _, LocalBackend, Request, Response};
        let db = crate::known_repo_t_db();
        let op = LocalBackend::new(db.clone());
        let call = |b: &LocalBackend, r: serde_json::Value| {
            b.call(serde_json::from_value::<Request>(r).unwrap())
                .unwrap()
        };
        let add = |text: &str| match call(
            &op,
            // In repo `t`, so it is filed in `t`'s Open work › Inbox.
            serde_json::json!({ "op": "task.add", "text": text, "home": "tasks/repos/t/inbox" }),
        ) {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        };
        let (parked, open) = (add("parked"), add("open"));
        for uid in [&parked, &open] {
            // In repository `t`, as a session's task is: a coordinator's landing of a task naming
            // no repository is refused before anything else is asked.
            call(
                &op,
                serde_json::json!({ "op": "task.tag", "uid": uid, "facet_value": "repo=t",
                                    "mode": "set" }),
            );
            call(
                &op,
                serde_json::json!({ "op": "workflow.set", "uid": uid, "strategy": "autonomous" }),
            );
        }
        call(
            &op,
            serde_json::json!({ "op": "workflow.fire", "uid": parked, "event": "override",
                                "to": "landed", "reason": "landed before" }),
        );
        let Response::Granted { token, .. } = call(
            &op,
            serde_json::json!({ "op": "role.grant", "role": "coordinator", "agent": "coord" }),
        ) else {
            panic!("granted")
        };
        let coord = LocalBackend::new(db).with_caller(jkb_api::rbac::Caller::Token(token));
        let kb = Kb::new(&coord);
        let landed = || Landed {
            repo: Some("t".into()),
            ..Landed::new("b", "o", None)
        };
        let held = kb
            .landed(&parked, landed())
            .expect("a refusal, not an error");
        assert!(
            matches!(&held, super::Verdict::Refused(r) if r.contains("parked")),
            "{held:?}"
        );
        let next = kb
            .landed(&open, landed())
            .expect("the next task is still asked");
        assert!(
            !matches!(&next, super::Verdict::Refused(r) if r.contains("parked")),
            "{next:?}"
        );
        // Landed by `task land --keep-worktree`, whose recorded head is the tip before the graft:
        // the same work asked about again is already landed, not refused (review round 8).
        let done = add("done");
        call(
            &op,
            serde_json::json!({ "op": "workflow.set", "uid": done, "strategy": "autonomous" }),
        );
        call(
            &op,
            serde_json::json!({ "op": "task.set", "uid": done, "status": "in_progress" }),
        );
        call(
            &op,
            serde_json::json!({ "op": "task.landed", "uid": done,
                                "landed": { "branch": "b", "onto": "o", "head": "abcd" } }),
        );
        let again = Landed {
            head: Some("ffff".into()),
            ..landed()
        };
        assert_eq!(kb.landed(&done, again).unwrap(), super::Verdict::Already);
        // Somewhere else is not the same landing, though `done` it is (round 9).
        let elsewhere = Landed {
            onto: "other".into(),
            head: Some("ffff".into()),
            ..landed()
        };
        assert!(
            matches!(
                kb.landed(&done, elsewhere).unwrap(),
                super::Verdict::Refused(_)
            ),
            "a new destination is refused"
        );
    }

    /// A task merged as a pull request records no destination, and is still already landed when
    /// the queue asks about its branch (review round 10).
    #[test]
    fn a_task_merged_as_a_pull_request_is_already_landed() {
        use jkb_api::{Backend as _, LocalBackend, Request, Response};
        let db = crate::known_repo_t_db();
        let op = LocalBackend::new(db.clone());
        let call = |b: &LocalBackend, r: serde_json::Value| {
            b.call(serde_json::from_value::<Request>(r).unwrap())
                .unwrap()
        };
        let Response::Granted { token, .. } = call(
            &op,
            serde_json::json!({ "op": "role.grant", "role": "coordinator", "agent": "coord" }),
        ) else {
            panic!("granted")
        };
        let coord = LocalBackend::new(db).with_caller(jkb_api::rbac::Caller::Token(token));
        let kb = Kb::new(&coord);
        let landed = || Landed {
            repo: Some("proj".into()),
            ..Landed::new("b", "o", None)
        };
        let merged = match call(
            &op,
            serde_json::json!({ "op": "task.add", "text": "merged", "managed": true,
                                "home": "tasks/repos/t/inbox" }),
        ) {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        };
        call(
            &op,
            serde_json::json!({ "op": "workflow.set", "uid": merged, "strategy": "autonomous" }),
        );
        for step in [
            serde_json::json!({ "op": "task.start", "uid": merged, "take": { "owner": "box:1" },
                                "place": { "branch": "b", "repo": "proj" } }),
            serde_json::json!({ "op": "task.pr_record", "uid": merged, "number": 31 }),
            serde_json::json!({ "op": "task.close_merged", "uid": merged, "merged": "yes",
                                "pr": 31, "observed": { "live_landing": false, "pr": 31 } }),
        ] {
            call(&op, step);
        }
        assert_eq!(
            kb.landed(&merged, landed()).unwrap(),
            super::Verdict::Already
        );
        // Put back to work and ticked done again, it never landed: refused (review round 11).
        for s in ["open", "done"] {
            call(
                &op,
                serde_json::json!({ "op": "task.set", "uid": merged, "status": s }),
            );
        }
        assert!(
            matches!(
                kb.landed(&merged, landed()).unwrap(),
                super::Verdict::Refused(_)
            ),
            "a reopened merge is not a landing"
        );
    }

    fn task(uid: &str, status: &str, onto: &str) -> BranchTask {
        BranchTask {
            uid: uid.into(),
            title: String::new(),
            status: status.into(),
            onto: Some(onto.into()),
        }
    }

    /// A batch is spent only when every task on every branch landing on it has finished — not when the
    /// first task on a branch has; and a session is for its unfinished task.
    #[test]
    fn a_batch_with_one_open_task_among_finished_ones_is_live() {
        let mut by_branch = BTreeMap::new();
        by_branch.insert(
            "task/w".to_owned(),
            vec![
                task("task:a", "done", "batch"),
                task("task:b", "in_progress", "batch"),
            ],
        );
        assert!(!batch_is_spent(&by_branch, "batch"));
        assert_eq!(
            task_on(&by_branch["task/w"]).map(|t| t.uid.as_str()),
            Some("task:b")
        );
        by_branch.get_mut("task/w").unwrap()[1].status = "done".into();
        assert!(batch_is_spent(&by_branch, "batch"));
        assert_eq!(
            task_on(&by_branch["task/w"]).map(|t| t.uid.as_str()),
            Some("task:a")
        );
        assert!(
            !batch_is_spent(&by_branch, "other"),
            "a batch nothing records is not spent"
        );
        assert!(task_on(&[]).is_none());
    }
    use jkb_api::{Backend, LocalBackend, Request, Response};

    fn claim_of(b: &LocalBackend, uid: &str) -> Option<String> {
        match b
            .call(Request::TaskFacts {
                uid: uid.to_owned(),
            })
            .unwrap()
        {
            Response::TaskState { state } => state.claim,
            other => panic!("{other:?}"),
        }
    }

    /// **A worktree that cannot be made releases this run's claim, and only this run's.** A claim
    /// somebody else took in the meantime is theirs; the old compensation cleared whatever claim the
    /// task had.
    #[test]
    fn a_failed_worktree_releases_only_the_run_s_own_claim() {
        let b = LocalBackend::new(crate::known_repo_t_db());
        let Response::Added { added } = b
            .call(
                serde_json::from_value(serde_json::json!({
                    "op": "task.add", "text": "t +tasks/repos/t/x", "managed": true
                }))
                .unwrap(),
            )
            .unwrap()
        else {
            panic!("added")
        };
        let uid = added.uid;
        let tmp = tempfile::tempdir().unwrap();
        // Something is already where the worktree goes, so the add fails before git runs.
        let worktree = tmp.path().join(".jkb/work/s");
        std::fs::create_dir_all(&worktree).unwrap();
        let open = super::Open {
            root: tmp.path(),
            worktree: &worktree,
            branch: "b",
            onto: "o",
            adopt: false,
        };
        let kb = Kb::new(&b);
        let claim = |owner: &str| {
            b.call(Request::TaskClaim {
                uid: uid.clone(),
                owner: owner.to_owned(),
            })
            .unwrap();
        };

        claim("host:someone-else");
        assert!(open_worktree(&kb, &uid, "session:1:~/w", &open).is_err());
        assert_eq!(
            claim_of(&b, &uid).as_deref(),
            Some("host:someone-else"),
            "another owner's claim survives"
        );

        b.call(Request::TaskRelease {
            uid: uid.clone(),
            owner: "host:someone-else".to_owned(),
        })
        .unwrap();
        claim("session:1:~/w");
        assert!(open_worktree(&kb, &uid, "session:1:~/w", &open).is_err());
        assert_eq!(claim_of(&b, &uid), None, "the run's own claim is released");
    }

    /// A daemon whose answer to `removal.cancel_task` is scripted, and which records every request
    /// sent to it. Anything else it answers as a cancel of nothing.
    struct Daemon {
        task_answer: fn() -> jkb_api::ApiError,
        old_answer: Option<fn() -> jkb_api::ApiError>,
        sent: std::cell::RefCell<Vec<jkb_api::Request>>,
    }

    impl jkb_api::Backend for Daemon {
        fn call(&self, request: jkb_api::Request) -> Result<jkb_api::Response, jkb_api::ApiError> {
            self.sent.borrow_mut().push(request.clone());
            match (&request, self.old_answer) {
                (jkb_api::Request::RemovalCancelTask { .. }, _) => Err((self.task_answer)()),
                (jkb_api::Request::RemovalCancel { .. }, Some(refuse)) => Err(refuse()),
                _ => Ok(jkb_api::Response::RemovalsCancelled {
                    cancelled: jkb_api::removals::Cancelled {
                        cancelled: 2,
                        sweep_holder: None,
                        skipped: vec![],
                    },
                }),
            }
        }
    }

    fn daemon(
        task_answer: fn() -> jkb_api::ApiError,
        old_answer: Option<fn() -> jkb_api::ApiError>,
    ) -> Daemon {
        Daemon {
            task_answer,
            old_answer,
            sent: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// What a `jkb serve` from before `removal.cancel_task` answers it with — serde's wording,
    /// as `ops_cli`'s stale-daemon test measures it.
    fn stale() -> jkb_api::ApiError {
        jkb_api::ApiError::bad_request(
            "unknown variant `removal.cancel_task`, expected one of `removal.cancel`, `removal.drop`",
        )
    }

    fn ops(d: &Daemon) -> Vec<&'static str> {
        d.sent.borrow().iter().map(jkb_api::Request::op).collect()
    }

    /// A daemon that answers `role.whoami` with `owner`, as `jkb serve` does for a ticketed call.
    struct Whoami(Option<&'static str>);

    impl jkb_api::Backend for Whoami {
        fn call(&self, request: jkb_api::Request) -> Result<jkb_api::Response, jkb_api::ApiError> {
            assert!(
                matches!(request, jkb_api::Request::RoleWhoami {}),
                "{request:?}"
            );
            Ok(jkb_api::Response::WhoAmI {
                whoami: jkb_api::rbac::WhoAmI {
                    label: "session:s".to_owned(),
                    roles: vec![],
                    task: None,
                    owner: self.0.map(str::to_owned),
                    agent_id: None,
                },
            })
        }
    }

    /// Not told an owner, a client of `jkb serve` claims as the one its ticket holds it to; with no
    /// ticket (or a daemon too old to say), as this process; in-process it asks nothing.
    #[test]
    fn an_unnamed_owner_is_the_one_the_ticket_holds_the_claim_to() {
        let d = Whoami(Some("claude-session:s"));
        let kb = Kb {
            backend: &d,
            remote: true,
        };
        assert_eq!(kb.default_owner().unwrap(), "claude-session:s");
        let d = Whoami(None);
        let kb = Kb {
            backend: &d,
            remote: true,
        };
        assert_eq!(kb.default_owner().unwrap(), crate::owner::preferred_owner());
        // In-process: asked, this backend would answer `never`.
        let d = Whoami(Some("never"));
        let kb = Kb {
            backend: &d,
            remote: false,
        };
        assert_eq!(kb.default_owner().unwrap(), crate::owner::preferred_owner());
    }

    /// A daemon one build older does not know `removal.cancel_task`: the cancel is sent again as the
    /// `removal.cancel` it does know, with the same records, so an unscoped `task work` still works.
    #[test]
    fn a_daemon_without_the_task_cancel_is_sent_the_old_one() {
        let d = daemon(stale, None);
        let kb = Kb {
            backend: &d,
            remote: true,
        };
        let c = kb.removal_cancel("task:t", vec![4, 5]).expect("fell back");
        assert_eq!(c.cancelled, 2);
        assert_eq!(ops(&d), ["removal.cancel_task", "removal.cancel"]);
        assert!(matches!(
            &d.sent.borrow()[1],
            jkb_api::Request::RemovalCancel { ids } if ids == &[4, 5]
        ));

        // A caller held to one task is refused the old op: told the host is what is behind.
        let forbidden = || {
            jkb_api::ApiError::with_code(
                jkb_api::ErrorCode::Forbidden,
                "`removal.cancel` refused: i is held to one task: this writes state no one task owns",
            )
        };
        let d = daemon(stale, Some(forbidden));
        let kb = Kb {
            backend: &d,
            remote: true,
        };
        let e = format!(
            "{:#}",
            kb.removal_cancel("task:t", vec![]).expect_err("refused")
        );
        assert!(e.contains("older than this client"), "{e}");
        assert!(e.contains("./scripts/setup.sh"), "{e}");
        assert!(
            e.contains("no one task owns"),
            "and the refusal itself: {e}"
        );
    }

    /// Only a daemon that does not know the op is sent the old one: any other refusal of the new op —
    /// an unknown value inside it, a scope refusal, a task not found — is the answer, and on the host,
    /// where nothing crosses a wire to be stale, not even that.
    #[test]
    fn no_other_refusal_falls_back_to_the_old_cancel() {
        fn inner_value() -> jkb_api::ApiError {
            jkb_api::ApiError::bad_request("unknown variant `bogus`, expected one of `a`")
        }
        fn forbidden() -> jkb_api::ApiError {
            jkb_api::ApiError::with_code(jkb_api::ErrorCode::Forbidden, "scoped to another task")
        }
        fn not_found() -> jkb_api::ApiError {
            jkb_api::ApiError::with_code(jkb_api::ErrorCode::NotFound, "no item with uid task:t")
        }
        for (answer, remote) in [
            (inner_value as fn() -> jkb_api::ApiError, true),
            (forbidden, true),
            (not_found, true),
            (stale, false),
        ] {
            let d = daemon(answer, None);
            let kb = Kb {
                backend: &d,
                remote,
            };
            assert!(kb.removal_cancel("task:t", vec![1]).is_err());
            assert_eq!(ops(&d), ["removal.cancel_task"], "{}", answer().message);
        }
    }
}
