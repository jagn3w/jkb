//! Staging branches: what is in flight in this repo (design D38.1/D38.2).
//!
//! A **staging branch** is a git branch named as some branch's **land target** that still
//! exists in git. There is no `kind='staging'` item and no staging table — every fact here is
//! already authoritative somewhere else:
//!
//! | fact | source |
//! | --- | --- |
//! | which branches are staging branches | the `onto` label on each task's latest transition |
//! | which branches exist | `gitrepo::branch_refs` (D38.1: a record is never evidence one does) |
//! | whether a session exists | `session::discover` (git worktrees) |
//! | whether a batch is spent | every task on it is terminal (D48) |
//! | what state a task is in | `items.status` (D27.7) |
//!
//! A staging *item* would add a title and a PR url and would then need reconciling against
//! git — a branch deleted by hand would leave an item claiming to be live. That is the
//! failure D36.2 avoided by refusing a session state file, and it applies here unchanged.
//!
//! This is the **one read** behind both the explorer's branch picker and its In Flight view,
//! so the two cannot disagree about what is live.

use std::collections::BTreeMap;

use anyhow::Result;
use jkb_fsm::Fact;
use jkb_types::TaskStatus;

use crate::repo::{facet_values, RepoCtx, FACET_BRANCH};
use crate::session_cli::Kb;
use crate::{gitrepo, review, session};
use jkb_api::staging::StagingTask;

/// Where a task sits in the pipeline. Derived, never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    /// A session worktree exists and the task is not under review.
    Implementing,
    /// Status is `needs_review` — a reviewer is reviewing (D27.7).
    Review,
    /// The task is `done`. That is **all** this means (design D38.2): the status is the only
    /// evidence consulted, so a task closed by `close-merged` (its own PR squash-landed on
    /// trunk) or by hand reads `landed` here too. It deliberately does not assert that this
    /// branch contains the task's commits — nothing checks that, and a glyph that claimed it
    /// would be asserting something never verified.
    Landed,
    /// Cancelled: it was on this branch and will not be landing. Distinct from `Landed`,
    /// which is the opposite outcome — reporting the two as one would say a dropped task
    /// shipped.
    Dropped,
}

impl State {
    /// Position in the pipeline, for ordering a listing: live work first, history last.
    fn rank(self) -> u8 {
        match self {
            Self::Implementing => 0,
            Self::Review => 1,
            Self::Landed => 2,
            Self::Dropped => 3,
        }
    }

    /// The pipeline position a task's `items.status` puts it in.
    ///
    /// The one status→state mapping: `land_preflight` had its own terminal-task bail beside
    /// this, so the centralized `Landed`/`Dropped` arm of `land_blocker` was unreachable from
    /// the command that rule is the authority for.
    pub(crate) fn from_status(status: &str) -> Self {
        match status {
            "needs_review" => Self::Review,
            // Split rather than collapsed to one terminal arm: `landed` and `dropped` are
            // opposite outcomes, and reporting them as one says a dropped task shipped.
            "done" => Self::Landed,
            "cancelled" => Self::Dropped,
            _ => Self::Implementing,
        }
    }

    /// Whether the pipeline is finished with this task, whichever way it ended.
    ///
    /// The `State`-level counterpart of `jkb_types::TaskStatus::is_terminal_str`, which is the
    /// authority over the raw strings. Kept separate because it answers a different question —
    /// `State` folds a session's existence in beside the status — but the two must agree on
    /// which statuses end a task, so this is derived from that authority through `from_status`,
    /// never re-listed: a state is terminal exactly when some terminal status maps to it.
    pub(crate) fn is_terminal(self) -> bool {
        TaskStatus::ALL
            .iter()
            .any(|s| s.is_terminal() && Self::from_status(s.as_str()) == self)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Implementing => "implementing",
            Self::Review => "review",
            Self::Landed => "landed",
            Self::Dropped => "dropped",
        }
    }
}

/// One task as it appears on a staging branch.
pub(crate) struct StagedTask {
    pub(crate) uid: String,
    pub(crate) title: String,
    pub(crate) status: String,
    pub(crate) state: State,
    /// The session branch (`task/<session>`), when one is recorded.
    pub(crate) branch: Option<String>,
    pub(crate) worktree: Option<std::path::PathBuf>,
    /// Whether the session checkout has uncommitted changes — **three-valued**, because a
    /// checkout git cannot read is not a clean one and the land gate refuses it. Rendered as
    /// `"yes"`/`"no"`/`"unknown"`, never as a boolean that would make the third case look
    /// like the landable one.
    pub(crate) dirty: Fact,
    /// Commits the session branch has that the staging branch does not, or that the two share no
    /// history ([`gitrepo::Ahead::Unrelated`]: the branch was cut before the history was rewritten,
    /// and a count would be its whole old history).
    pub(crate) commits: gitrepo::Ahead,
    /// The branch HEAD a review ran against (`reviewed=`), if any.
    pub(crate) reviewed: Option<String>,
    /// **Every** findings namespace this task records (`review=`), in tag order (which is
    /// lexicographic — an application carries no timestamp, so there is no "most recent" to
    /// report). All of them, because the gate unions them: a surface offering only the one
    /// that happened to sort last can open a clean namespace while the count came from
    /// another.
    pub(crate) review_nss: Vec<String>,
    /// A recorded `--no-review` override (`review-waived=`), if any.
    pub(crate) review_waived: Option<String>,
    /// Open (non-terminal) must-fix findings in that review.
    pub(crate) open_must_fix: usize,
    /// Whether the **review** half of the land gate passes on its own. Reported separately
    /// from `land_blocked`, which also carries session and git preconditions — a surface that
    /// used the combined verdict to label a row "reviewed" dropped the label whenever the
    /// session merely had an uncommitted file.
    pub(crate) review_ok: bool,
    /// Why `jkb task land` would refuse this task right now, or `None` if it would go ahead.
    ///
    /// Computed **here**, by the same code that owns the rule, and rendered verbatim by the
    /// UI. The UI used to re-derive it from this row's fields, which could not express two of
    /// the CLI's preconditions — a missing worktree and a review namespace holding no
    /// findings at all — so a row read "Landable" for tasks `land` then refused outright.
    pub(crate) land_blocked: Option<String>,
    /// What `jkb task land` would warn about and land anyway — the rest of the repo's unplanned
    /// tasks ([`UnplannedFact::note`]). A note, never a hold: the hold is `land_blocked`.
    pub(crate) land_note: Option<String>,
}

/// One staging branch and the tasks landing on it.
pub(crate) struct Staging {
    pub(crate) branch: String,
    /// Already merged into trunk (squash-safe), so it has nothing left to give.
    pub(crate) merged: bool,
    /// Commits it has that trunk does not, or that it shares no history with trunk.
    pub(crate) ahead: gitrepo::Ahead,
    /// Where it is checked out, if anywhere.
    pub(crate) checkout: Option<std::path::PathBuf>,
    pub(crate) tasks: Vec<StagedTask>,
}

/// Assemble every staging branch in this repo.
///
/// `include_merged` keeps branches that have already landed in trunk. They are hidden by
/// default because a spent batch must never be offered as a land target: joining one both
/// attracts new work onto a dead branch and blocks `git branch -d` (design D36.3).
///
/// # Errors
/// Returns an error if git or the database cannot be read.
pub(crate) fn collect(kb: &Kb<'_>, ctx: &RepoCtx, include_merged: bool) -> Result<Vec<Staging>> {
    // Grouped by the branch each task's work lands on, read from its own **history** — the last time
    // anybody said where its work lands (`task.staging`, which returns only tasks that have one). A
    // task that has never been through `task work` or `task start` is simply not in this view.
    //
    // (D38.1 still holds: which branches *exist* comes from git, below. A recorded target is never
    // evidence that a branch is there.)
    //
    // **One** read for the whole listing, not one per task: this view redraws on every database write.
    let tasks = kb.staging(&ctx.key, include_merged)?;
    let sessions = session::discover(&ctx.root)?;
    let mut by_onto: BTreeMap<String, Vec<&StagingTask>> = BTreeMap::new();
    for t in &tasks {
        by_onto.entry(t.land_target.clone()).or_default().push(t);
    }

    // Everything git-wide is resolved ONCE, before the loop. This read backs a view that
    // refreshes on every database write, and the per-branch shape (a `show-ref` plus a
    // `merge-tree` probe plus a full `worktree list`, ~6 spawns at ~11ms each) meant a repo
    // with a dozen branches spent about a second per redraw — which during a swarm run, where
    // claims and tags land continuously, never caught up.
    // Counting remote-tracking copies, because `task work` and `task land` do: a batch whose
    // local ref was pruned is still live, and dropping it here hid the task from the picker and
    // from In Flight while both of those went on acting on it.
    //
    // The **resolved ref**, not membership. A remote-only branch's bare name resolves to nothing,
    // so counting commits with it failed and read as zero: the row said "0 commits" and refused a
    // landing the command performed — the row-versus-command divergence this single read exists to
    // prevent, in the exact case remote-inclusive existence was added to support.
    let existing = gitrepo::branch_refs(&ctx.root)?;
    // NOT collapsed here. `target_dirty_reason` takes the `Option` and states what an unanswered
    // listing means for a landing; `Staging::checkout` below takes the "no checkouts" reading,
    // which is the direction the row already takes for a branch it cannot resolve.
    let worktrees = gitrepo::worktrees(&ctx.root)?;
    // The registrations `repo::resolve_work` falls back to, from that same listing. A listing that
    // did not answer yields none, and `listing_failed` below refuses every row for it anyway.
    let vanished = session::vanished_in(&ctx.root, worktrees.as_deref().unwrap_or_default());
    // The Claude Code worktree this listing runs in, if any: a landing from it may graft there and
    // then never touches `.jkb/base` (`land_target_in`). Read once, like everything above.
    let own = session::own_worktree(&ctx.root, &std::env::current_dir()?)?;
    // Built once for the whole listing: `sessions` above came from this same question, so when it
    // did not answer, EVERY row's session is unestablished rather than absent.
    let listing_failed = worktrees
        .is_none()
        .then(|| worktree_listing_refusal(&ctx.root));
    let mut cache = Cache::default();
    // The land gate's unplanned-work fact for every live task, in ONE read for the whole listing:
    // the same split `land_preflight` asks for one task. A finished task is not asked — the gate's
    // terminal arm refuses it before this fact is read.
    let live: Vec<String> = tasks
        .iter()
        .filter(|t| !State::from_status(&t.status).is_terminal())
        .map(|t| t.uid.clone())
        .collect();
    let unplanned = unplanned_facts(kb, &unplanned_repo(&ctx.key), &live);

    let mut out = Vec::new();
    for (branch, group) in by_onto {
        // A branch deleted by hand simply stops being a staging branch — the tags that named
        // it are stale bookkeeping, not evidence that it exists.
        let Some(branch_ref) = existing.get(&branch).cloned() else {
            continue;
        };
        // A batch is **spent** when every task on it has finished, one way or the other. That
        // is now the whole test, and it is the answer the old merge probe was reaching for.
        //
        // It used to ask `merge-tree` whether the branch added anything to trunk, and then had
        // to hand-correct the answer, because a branch that adds nothing is either landed *or*
        // freshly cut and still empty and refs cannot tell those apart — so live work was the
        // tie-break, or the branch cut by the very first `jkb task work` was hidden from the
        // picker that exists to offer it. With live work deciding both ways, the probe only
        // ever confirmed what the statuses already said, at the cost of several git spawns per
        // branch on a view that redraws on every database write.
        let spent = group
            .iter()
            .all(|t| State::from_status(&t.status).is_terminal());
        if spent && !include_merged {
            continue;
        }
        let ahead = match &ctx.trunk {
            Some(trunk) => gitrepo::ahead_count(&ctx.root, trunk, &branch_ref)?,
            None => gitrepo::Ahead::Count(0),
        };

        // Per branch, not per task: whether the target checkout is dirty is a property of
        // the branch, and it is the one land precondition a row could not previously see.
        // Where a landing from here would graft decides which checkout it advances — asked of
        // the caller's own worktree read once above, per branch, by the rule `task land` uses.
        let own_graft = session::graft_place_for(&ctx.root, own.as_ref(), &branch).is_own();
        let target_dirty = target_dirty_reason(
            worktrees.as_deref(),
            &ctx.root,
            &branch,
            own_graft,
            &mut cache.target_dirty,
        )?;
        let branch_ctx = BranchCtx {
            onto_ref: &branch_ref,
            sessions: &sessions,
            vanished: &vanished,
            existing: &existing,
            target_dirty: target_dirty.as_deref(),
            listing_failed: listing_failed.as_deref(),
            unplanned: &unplanned,
        };
        let mut staged = Vec::new();
        for t in group {
            staged.push(stage_task(kb, ctx, &branch_ctx, t, &mut cache)?);
        }
        // Pipeline order — what is being built, then what is under review, then what is
        // finished — with a stable uid tie-break so the listing does not reshuffle between
        // redraws. Sorting on the state *string* was alphabetical, which put `dropped` first.
        staged.sort_by_key(|t| (t.state.rank(), t.uid.clone()));

        out.push(Staging {
            branch: branch.clone(),
            merged: spent,
            ahead,
            // "no checkout" either way — the same direction the row already takes for a branch
            // it cannot resolve, and unlike the dirty question there is no act gated on it.
            checkout: worktrees
                .iter()
                .flat_map(|ws| ws.iter())
                .find(|w| w.branch.as_deref() == Some(branch.as_str()))
                .map(|w| w.path.clone()),
            tasks: staged,
        });
    }
    // Best effort: the listing is what the caller asked for, and the record only feeds the floor.
    if let Some(note) = record_history(kb, ctx, &out) {
        eprintln!("jkb: {note}");
    }
    Ok(out)
}

/// Tell the daemon, which runs no git, what this listing's git said of each staging branch's
/// history against trunk (`staging.history`), so `work.floor` files a branch that shares none
/// under its repository's retired branches instead of drawing it as a live lane. The store writes
/// only an answer that changed, so a listing redrawn on every write adds nothing.
///
/// **Never fails the listing**: answers the one note to print when the record was not made, and
/// `None` when it was, or when nothing needed saying. A caller whose role may not vouch for the
/// reading (`staging.history` is `staging.retire`'s permission) is silent: that is its role, not a
/// fault. A daemon older than this client (it does not know the op — normal when a container's
/// client is newer than the host's `jkb serve`), a busy or unreachable daemon, or any other refusal
/// is one note, and the floor keeps the last answer recorded.
fn record_history(kb: &Kb<'_>, ctx: &RepoCtx, listed: &[Staging]) -> Option<String> {
    let trunk = ctx.trunk.as_ref()?;
    let branches: Vec<jkb_api::staging::BranchHistoryFact> = listed
        .iter()
        .take(jkb_api::staging::MAX_HISTORY_BRANCHES)
        .map(|s| jkb_api::staging::BranchHistoryFact {
            branch: s.branch.clone(),
            history: if s.ahead.is_unrelated() {
                jkb_core::branch_history::History::Unrelated
            } else {
                jkb_core::branch_history::History::Shared
            },
        })
        .collect();
    if branches.is_empty() {
        return None;
    }
    let ask = jkb_api::staging::HistoryAsk {
        repo: ctx.key.clone(),
        trunk: trunk.clone(),
        branches,
    };
    let op = "staging.history";
    match kb.try_call(jkb_api::Request::StagingHistory(ask)) {
        Ok(jkb_api::Response::StagingHistoryRecorded { .. }) => None,
        Ok(_) => Some(format!(
            "{op} gave an answer this client does not read, so the Work floor keeps its last \
             reading of which staging branches share history with trunk"
        )),
        Err(e) if e.code == jkb_api::ErrorCode::Forbidden => None,
        Err(e)
            if e.code == jkb_api::ErrorCode::BadRequest
                && e.message.starts_with(&format!("unknown variant `{op}`")) =>
        {
            Some(format!(
                "the daemon does not know `{op}` (its jkb is older than this client), so the Work \
                 floor cannot be told which staging branches share history with trunk"
            ))
        }
        Err(e) => Some(format!(
            "{op} was not recorded ({}), so the Work floor keeps its last reading of which staging \
             branches share history with trunk",
            e.message
        )),
    }
}

/// Per-`collect` memo for the two answers that are **per branch and per review**, not per
/// task, and were being recomputed identically for every row.
///
/// `/task-swarm` puts every task of a group on the same branch, with one land target, and
/// `merge-queue.sh` never deletes a group branch, so a run that worked 40 tasks left ~10
/// distinct pairs behind 40 rows: 40 `git rev-list --count` spawns and 40 byte-identical
/// findings queries — each a subtree scan serialized on the writer thread — on a view the
/// extension refreshes on every database write. The git calls that vary only per *branch*
/// were already hoisted out of this loop (see `collect`); these two were left in it.
#[derive(Default)]
struct Cache {
    /// Commits `.1` has that `.0` does not. Keyed on the **resolved refs**, which is what
    /// `ahead_count` takes — a bare branch name may not resolve at all.
    ahead: BTreeMap<(String, String), gitrepo::Ahead>,
    /// The findings of a set of review namespaces, keyed by that set.
    findings: BTreeMap<Vec<String>, std::rc::Rc<review::Findings>>,
    /// Whether a checkout has uncommitted changes, keyed by directory.
    target_dirty: BTreeMap<std::path::PathBuf, Fact>,
}

impl Cache {
    /// Both arguments are refs that resolve here (see `gitrepo::branch_refs`), never bare
    /// branch names.
    fn ahead(
        &mut self,
        root: &std::path::Path,
        onto_ref: &str,
        work_ref: &str,
    ) -> Result<gitrepo::Ahead> {
        let key = (onto_ref.to_owned(), work_ref.to_owned());
        if let Some(n) = self.ahead.get(&key) {
            return Ok(*n);
        }
        let n = gitrepo::ahead_count(root, onto_ref, work_ref)?;
        self.ahead.insert(key, n);
        Ok(n)
    }

    fn findings(&mut self, kb: &Kb<'_>, nss: &[String]) -> Result<std::rc::Rc<review::Findings>> {
        if let Some(f) = self.findings.get(nss) {
            return Ok(f.clone());
        }
        let f = std::rc::Rc::new(review::findings_via(kb, nss)?);
        self.findings.insert(nss.to_vec(), f.clone());
        Ok(f)
    }
}

/// What every task on one staging branch shares: the branch itself, the sessions and branches
/// that exist in git, and whether that branch's checkout is too dirty to land into. Resolved
/// once per branch in [`collect`] and passed down, so no row repeats the work.
struct BranchCtx<'a> {
    /// The ref that resolves to the staging branch here — its own name, or `origin/<onto>` when
    /// only the remote-tracking copy exists. Every git question about it is asked with this, and
    /// the plain name is kept out so no question can be asked with a name git cannot resolve.
    onto_ref: &'a str,
    sessions: &'a [session::Session],
    /// Registrations whose checkout is proven gone (`session::vanished`), for
    /// `repo::resolve_work`.
    vanished: &'a [session::Session],
    /// Branch name → the ref that resolves to it, for every branch this repo has.
    existing: &'a BTreeMap<String, String>,
    target_dirty: Option<&'a str>,
    /// Set when `git worktree list` did not answer — see [`LandFacts::listing_failed`]. Carried
    /// per branch beside `target_dirty` because it is the same silence: `sessions` above was
    /// derived from that listing too, and a row must not read its emptiness as an answer.
    listing_failed: Option<&'a str>,
    /// Each live task's [`UnplannedFact`], read once for the listing.
    unplanned: &'a BTreeMap<String, UnplannedFact>,
}

/// Resolve one task's session, state and review standing.
fn stage_task(
    kb: &Kb<'_>,
    ctx: &RepoCtx,
    branch_ctx: &BranchCtx<'_>,
    t: &StagingTask,
    cache: &mut Cache,
) -> Result<StagedTask> {
    let BranchCtx {
        onto_ref,
        sessions,
        vanished,
        existing,
        target_dirty,
        listing_failed,
        unplanned,
    } = *branch_ctx;
    // The session and the branch this task's work is on, by the one rule `jkb task land` and
    // `jkb task abandon` resolve them with (`repo::work_for`): its session's branch, or — for a
    // swarm task, whose branch is not a session — whichever `branch=` it recorded that still
    // exists; and, with no session counted, the registration whose checkout is proven gone that
    // still holds that branch, which `land` lands.
    let crate::repo::Work {
        session: sess,
        branch: work_branch,
        ..
    } = crate::repo::resolve_work(
        sessions,
        vanished,
        facet_values(&t.tags, FACET_BRANCH),
        existing,
    );
    let sess = sess.as_ref();
    let status = t.status.clone();

    // Read the status directly. An earlier version inferred `landed` from "no session and
    // not open/in_progress", which quietly called a **cancelled** task landed — the one
    // status that means the opposite.
    let state = State::from_status(&status);

    // A terminal task is history: it is not landing, so its commit count cannot change what
    // the row says or what the gate would do, and counting it costs a `git rev-list` per row
    // — the bulk of the rows after a swarm run. (Only the commit count is skipped; see
    // `dirty` below.)
    //
    // Its FINDINGS are still read. They are not a land precondition for a finished task, but
    // "3 must-fix open" is true of a task landed with `--no-review` over three of them, and
    // zeroing it made the row read `landed · reviewed` — the field's own doc says "open
    // must-fix findings in that review", not "…unless it landed". The cache collapses them to
    // one query per distinct namespace set, so this is nearly free.
    let terminal = state.is_terminal();

    // `dirty` is only knowable with a checkout, but commits are not: counting them from the
    // recorded branch is what makes a swarm task — which `/task-swarm` tags specifically so
    // it shows up here — report the work it actually has. Deriving both from a session
    // worktree made every swarm row claim 0 commits, and the tooltip assert it had nothing
    // to land while its branch was several commits ahead.
    // `dirty` stays real whenever a checkout exists, terminal or not. Forcing it false for
    // terminal rows hid uncommitted work in the worktree of a cancelled task — precisely the
    // row where Abandon is now offered, so the confirmation dropped its "changes will be
    // lost" warning and the command then refused without `--force`. The cost the skip was
    // for is the commit count (`git rev-list` per row), not `git status`.
    let dirty = match sess {
        Some(s) => gitrepo::is_dirty(&s.worktree, &ctx.root)?,
        // No checkout to be dirty. `Fact::No` and not `Unknown`: this is established — there is
        // nothing there — rather than unobserved, and `land_blocker` refuses a session-less task
        // on its own arm above this one anyway.
        None => Fact::No,
    };
    // Both operands are refs that resolve here, never bare names: `ahead_count` now refuses an
    // unresolvable one rather than reporting the count as zero, and zero is what tells the row
    // there is nothing to land.
    let work_ref = work_branch.as_ref().and_then(|b| existing.get(b));
    let commits = match work_ref {
        Some(r) if !terminal => cache.ahead(&ctx.root, onto_ref, r)?,
        _ => gitrepo::Ahead::Count(0),
    };

    // The same findings the land gate reads, through the same function — so a row can never
    // say "reviewed" about a task the gate is about to refuse.
    // Every recorded review, not just the newest: a second `/review-log` run must not retire
    // the first run's still-open must-fix findings.
    let review_nss = t.review.namespaces.clone();
    let found = cache.findings(kb, &review_nss)?;
    // Read once for the whole listing, from `containment` — the same source the command and the
    // machine read, so the row and the land it describes cannot disagree about which parents are
    // held. Terminal work is past the question.
    let open_subtasks = !terminal && t.open_subtasks;
    let worktree = sess.map(|s| s.worktree.clone());
    let verdict = review::gate_with(&found, &t.review);
    let review_ok = matches!(verdict, review::GateVerdict::Passed);
    let unplanned = unplanned.get(&t.uid);
    let land_blocked = land_blocker(&LandFacts {
        state,
        open_subtasks,
        worktree: worktree.as_deref(),
        dirty,
        commits,
        branch_exists: work_ref.is_some(),
        target_dirty,
        listing_failed,
        unplanned,
        verdict: Some(&verdict),
    });

    Ok(StagedTask {
        uid: t.uid.clone(),
        title: t.title.clone(),
        status,
        state,
        branch: work_branch,
        worktree,
        dirty,
        commits,
        reviewed: t.review.reviewed.clone(),
        review_nss,
        review_waived: t.review.waived.clone(),
        open_must_fix: found.open_count,
        review_ok,
        land_blocked,
        land_note: unplanned.and_then(UnplannedFact::note),
    })
}

/// `jkb staging retire <branch>`: read where it matters — git, here — whether `branch` and each
/// task branch on it share history with trunk, then ask `staging.retire` with what was established,
/// dry-run unless `apply`. A ref that does not resolve, or a history git could not read, is never
/// named unrelated: the op then refuses the branch, or keeps the task's `branch=`.
///
/// # Errors
/// Not in a repository, no trunk, git failing to run, or the op's refusal.
pub(crate) fn retire_cli(
    kb: &Kb<'_>,
    dir: Option<&std::path::Path>,
    branch: &str,
    apply: bool,
    json: bool,
) -> Result<()> {
    use anyhow::Context as _;
    let cwd = match dir {
        Some(d) => d.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let root = gitrepo::main_root(&cwd)?
        .with_context(|| format!("{} is not inside a git repository", cwd.display()))?;
    let key = gitrepo::key(&root)?.context("could not determine this repo's name")?;
    let trunk = gitrepo::trunk(&root)?
        .context("this repository has no trunk to judge the branch's history against")?;
    let refs = gitrepo::branch_refs(&root)?;
    let unrelated_to_trunk = |name: &str| -> Result<bool> {
        let Some(r) = refs.get(name) else {
            return Ok(false);
        };
        Ok(gitrepo::merge_base_strict(&root, &trunk, r)?.is_none())
    };
    let mut unrelated = Vec::new();
    if unrelated_to_trunk(branch)? {
        unrelated.push(branch.to_owned());
    }
    for t in kb.staging(&key, true)? {
        if t.land_target != branch || jkb_types::TaskStatus::is_terminal_str(Some(&t.status)) {
            continue;
        }
        for b in facet_values(&t.tags, FACET_BRANCH) {
            if !unrelated.contains(b) && unrelated_to_trunk(b)? {
                unrelated.push(b.clone());
            }
        }
    }
    let retired = match kb.call(jkb_api::Request::StagingRetire(
        jkb_api::staging::RetireAsk {
            repo: key,
            branch: branch.to_owned(),
            apply,
            unrelated,
        },
    ))? {
        jkb_api::Response::StagingRetired { retired } => retired,
        other => anyhow::bail!("staging.retire answered {other:?}"),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&retired)?);
    } else {
        print!("{}", retire_text(&retired));
    }
    if retired.refused.is_some() {
        std::process::exit(1);
    }
    Ok(())
}

/// `jkb staging retire`'s text: what was done, or would be, task by task.
fn retire_text(r: &jkb_api::staging::Retired) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if let Some(why) = &r.refused {
        let _ = writeln!(out, "refused: {why}");
        return out;
    }
    let verb = if r.applied { "retired" } else { "would retire" };
    let _ = writeln!(
        out,
        "{verb} {} in {}: {} unfinished task(s)",
        r.branch,
        r.repo,
        r.tasks.len()
    );
    for t in &r.tasks {
        let _ = writeln!(out, "  {}  {}", t.uid, t.title);
        let mut acts = vec![format!("land target {} cleared", r.branch)];
        if t.status_from != t.status_to {
            acts.push(format!("{} -> {}", t.status_from, t.status_to));
        }
        if let Some(owner) = &t.released_claim {
            acts.push(format!("claim of ended {owner} released"));
        }
        let _ = writeln!(out, "    {}", acts.join(" · "));
        if let Some(b) = &t.dropped_branch {
            let _ = writeln!(
                out,
                "    branch={b} dropped: it shares no history with trunk, so its work is not kept; \
                 cherry-pick it onto a branch cut from trunk to salvage it"
            );
        }
    }
    if !r.applied && !r.tasks.is_empty() {
        let _ = writeln!(out, "nothing written: run again with --apply");
    }
    out
}

/// Which checkout a land onto `onto` advances, as [`land_dir_in`] finds it. (The graft and its
/// gate happen in `.jkb/graft`, which is always detached and so is never this.)
pub(crate) enum LandDir {
    /// A worktree already has `onto` checked out. `git` refuses to check one branch out twice,
    /// so borrowing it is not an optimization — it is the only option there is.
    Checkout(std::path::PathBuf),
    /// No checkout of `onto`, and jkb's scratch `.jkb/base` is registered: the landing reuses it,
    /// switched to `onto`, whatever branch it holds now — or none, if it is detached.
    Base(std::path::PathBuf),
}

impl LandDir {
    /// The directory `onto` is advanced in.
    pub(crate) fn path(&self) -> &std::path::Path {
        match self {
            Self::Checkout(p) | Self::Base(p) => p,
        }
    }
}

/// Which checkout a land onto `onto` will advance, given the worktrees that exist.
///
/// `.jkb/graft` is never the answer: it is matched neither by branch (it is always detached) nor
/// by path (only `.jkb/base` is).
///
/// **The one lookup.** `main::land_dir_for` asks this and then *mutates* — switching or creating
/// `.jkb/base` — and the staging row and the land preflight ask it to decide whether that checkout
/// is dirty, so the command and the row cannot describe different landings. They used to be two
/// implementations, and diverged once on a detached base: the command matched `.jkb/base` by
/// branch and refused, while this matched by path and reported the task landable. `None` means
/// the graft will land in a `.jkb/base` that has to be created, which cannot be dirty because it
/// does not exist yet.
pub(crate) fn land_dir_in(
    worktrees: &[gitrepo::Worktree],
    root: &std::path::Path,
    onto: &str,
) -> Option<LandDir> {
    if let Some(w) = worktrees.iter().find(|w| w.branch.as_deref() == Some(onto)) {
        return Some(LandDir::Checkout(w.path.clone()));
    }
    // No checkout of its own: the graft reuses `.jkb/base`. A dirty one refuses the landing,
    // which is why the row must consider it too, and did not: it asked only about a checkout of
    // `onto` itself and reported "Landable" for every task whose target had none.
    //
    // Matched by **path**, not by branch: a detached `.jkb/base` has no branch and is still an
    // ordinary reusable cache, because `switch_to` attaches it either way.
    let base = session::base_worktree(root);
    worktrees
        .iter()
        .find(|w| session::same_path(&w.path, &base))
        .map(|w| LandDir::Base(w.path.clone()))
}

/// The checkout a land onto `onto` **advances**, given where its graft runs — the one decision
/// `land_checkouts` acts on and the preflight and the In Flight row judge dirty, so they cannot
/// describe different landings.
///
/// Grafting in `.jkb/graft` (`own_graft` false), it is [`land_dir_in`]: a checkout of `onto`, else
/// `.jkb/base`, made or switched. Grafting in the caller's own Claude Code worktree, it is only a
/// checkout that already has `onto`: `.jkb/base` is never made or switched there (that is a
/// `.git/worktrees` write the sandbox refuses), and a target checked out nowhere is moved by ref
/// (`gitrepo::advance_ref`) — so a `.jkb/base` left dirty on some other branch is not this
/// landing's business.
///
/// `Err` is a refusal, as a sentence with its remedy: grafting in the caller's own worktree, a
/// checkout that has `onto` but whose git directory this process cannot write (inside the sandbox,
/// every other worktree's `.git/worktrees/<name>`, measured with access(2)). The fast-forward after
/// the gate writes there, so it would fail only after the whole gate had run, every retry. Moving
/// the ref instead is not safe while a checkout holds it — that checkout's tree would describe the
/// old tip — so it is refused here, before the gates, and the In Flight row says the same.
pub(crate) fn land_target_in(
    worktrees: &[gitrepo::Worktree],
    root: &std::path::Path,
    onto: &str,
    own_graft: bool,
) -> std::result::Result<Option<LandDir>, String> {
    match land_dir_in(worktrees, root, onto) {
        Some(LandDir::Base(_)) if own_graft => Ok(None),
        Some(LandDir::Checkout(dir)) if own_graft => {
            let refused = gitrepo::git_dirs(&dir)
                .ok()
                .flatten()
                .filter(|(git_dir, _)| session::may_write_in(git_dir).is_no());
            match refused {
                Some((git_dir, _)) => Err(format!(
                    "{} has {onto} checked out, and its git directory {} cannot be written from \
                     here, so the fast-forward after the gate would fail. Land from where it can be \
                     written (the host), or free {onto} there first (`git -C {} switch --detach`, \
                     run on the host) so the landing moves the ref instead.",
                    dir.display(),
                    git_dir.display(),
                    dir.display()
                )),
                None => Ok(Some(LandDir::Checkout(dir))),
            }
        }
        other => Ok(other),
    }
}

/// Why the land target cannot be grafted into right now, or `None`.
///
/// A pure read, so the CLI's preflight and this view's rows ask the same question of the same
/// `git worktree list` — `collect` fetches that list once per run, rather than re-spawning
/// `git worktree list` per branch as the first version did.
///
/// **`worktrees` is `Option`, and the collapse lives here rather than at each caller.** Both
/// callers used to `unwrap_or_default()` a `git worktree list` that had not answered, each with
/// its own written argument for why that was safe, and for this consumer neither argument held:
/// an empty list makes `land_dir_in` answer `None`, whose premise is *the graft will land in a
/// `.jkb/base` that has to be created, which cannot be dirty because it does not exist yet* — and
/// an existing, dirty `.jkb/base` falsifies exactly that. The row then read "Landable" for a task
/// `jkb task land` refuses with a different message, which is the row-versus-command divergence
/// [`land_blocker`](crate::repo) exists to prevent. A question git did not answer is not an
/// answer, and one helper stating that once beats two call sites reasoning about it.
/// The one sentence for *`git worktree list` did not answer here*.
///
/// **One wording, two readers, because the failure has two consequences and both are refusals.**
/// The listing decides which checkout a graft lands in ([`target_dirty_reason`]) *and*, through
/// `session::discover`, whether this task appears to have a session at all — so the same silence
/// arrives at [`land_blocker`] twice, by two routes, and the second one used to answer first
/// with a sentence about a missing checkout.
pub(crate) fn worktree_listing_refusal(root: &std::path::Path) -> String {
    format!(
        "Git could not list this repository's worktrees, so neither this task's session checkout \
         nor the checkout a landing would advance can be identified, let alone established as \
         clean. `git -C {} worktree list` will say what it makes of the repository.",
        root.display()
    )
}

pub(crate) fn target_dirty_reason(
    worktrees: Option<&[gitrepo::Worktree]>,
    root: &std::path::Path,
    onto: &str,
    own_graft: bool,
    dirty: &mut BTreeMap<std::path::PathBuf, Fact>,
) -> Result<Option<String>> {
    let Some(worktrees) = worktrees else {
        return Ok(Some(worktree_listing_refusal(root)));
    };
    let dir = match land_target_in(worktrees, root, onto, own_graft) {
        Ok(found) => found.map(|d| d.path().to_owned()),
        Err(refused) => return Ok(Some(refused)),
    };
    let Some(dir) = dir else {
        return Ok(None);
    };
    // Memoized per directory: staging branches usually have no checkout of their own, so
    // every one of them resolves to the single `.jkb/base` and asked it the same
    // `git status --porcelain` — once per branch, on a view that re-reads on every database
    // write. Only the message differs per branch.
    let is_dirty = if let Some(known) = dirty.get(&dir) {
        *known
    } else {
        let answer = gitrepo::is_dirty(&dir, root)?;
        dirty.insert(dir.clone(), answer);
        answer
    };
    // Proven clean, or the landing is refused. A checkout git could not read is not one to
    // fast-forward under somebody's work.
    if is_dirty.is_no() {
        return Ok(None);
    }
    if is_dirty.is_unknown() {
        return Ok(Some(format!(
            "{} (the checkout a land onto {onto} would advance) could not be read by git, so \
             it cannot be established as safe to fast-forward. `git -C {} status` will say what \
             it makes of the directory.",
            dir.display(),
            dir.display()
        )));
    }
    Ok(Some(format!(
        "{} (the checkout a land onto {onto} would advance) has uncommitted changes — \
         landing fast-forwards it, which would carry them onto the landed commit or be refused \
         after the gate has run. Commit or stash them first.",
        dir.display()
    )))
}

/// The most uids a refusal, warning or note names; each also says how many there are in all.
const UNPLANNED_NAMED: usize = 5;

/// What the knowledge base says about unplanned work, for one task being landed: its **own**
/// (refused on) and the rest of its repo (warned about), from one `task.unplanned` read with
/// `of` — the split is the daemon's, so the land gate and the In Flight row ask one question
/// rather than each assembling it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UnplannedFact {
    /// The read answered.
    Read {
        /// The repo the rest was counted in.
        repo: String,
        /// The task's own unplanned work, every one: itself, its subtree, a finding `found_in`
        /// either.
        own: Vec<String>,
        /// How many other unplanned tasks the repo holds.
        others: usize,
        /// The first of those.
        others_first: Vec<String>,
    },
    /// The read did not answer — an older daemon that does not know the op or its `of` field, or
    /// a failed read — or answered without this task. **Not** read as nothing unplanned: like an
    /// unreadable review, it refuses.
    Unknown(String),
}

/// The repo `task.unplanned` counts a checkout's tasks under: its key as a `repos/` namespace,
/// through [`jkb_core::mount::repo_of_namespace`], the one derivation. A key is one path component
/// (`gitrepo::key`, the root's file name), so this is the key itself; it is asked rather than
/// assumed so the two cannot drift.
pub(crate) fn unplanned_repo(key: &str) -> String {
    jkb_core::mount::repo_of_namespace(&format!("repos/{key}")).unwrap_or_else(|| key.to_owned())
}

/// Each of `tasks`' [`UnplannedFact`], from **one** `task.unplanned` read scoped to `repo`. Never
/// fails: an error answer becomes [`UnplannedFact::Unknown`] for every task, and a task the answer
/// leaves out is `Unknown` too.
pub(crate) fn unplanned_facts(
    kb: &Kb<'_>,
    repo: &str,
    tasks: &[String],
) -> BTreeMap<String, UnplannedFact> {
    if tasks.is_empty() {
        return BTreeMap::new();
    }
    let answer = kb.call(jkb_api::Request::TaskUnplanned {
        repo: Some(repo.to_owned()),
        limit: Some(UNPLANNED_NAMED),
        of: tasks.to_vec(),
    });
    let unknown = |why: &str| {
        UnplannedFact::Unknown(format!(
            "Whether it has unplanned work could not be read ({why}), so it does not land until it \
             can be: `jkb task unplanned` asks the same question."
        ))
    };
    let mut splits = match answer {
        Ok(jkb_api::Response::Unplanned { list }) => list
            .of
            .into_iter()
            .map(|s| (s.task.clone(), s))
            .collect::<BTreeMap<_, _>>(),
        Ok(other) => {
            let why = match crate::ops_cli::unexpected::<()>("task.unplanned", &other) {
                Err(e) => format!("{e:#}"),
                Ok(()) => String::new(),
            };
            return tasks.iter().map(|t| (t.clone(), unknown(&why))).collect();
        }
        Err(e) => {
            let why = format!("{e:#}");
            return tasks.iter().map(|t| (t.clone(), unknown(&why))).collect();
        }
    };
    tasks
        .iter()
        .map(|t| {
            let fact = match splits.remove(t) {
                Some(s) => UnplannedFact::Read {
                    repo: repo.to_owned(),
                    own: s.own,
                    others: s.others,
                    others_first: s.others_first,
                },
                None => unknown("the answer said nothing about this task"),
            };
            (t.clone(), fact)
        })
        .collect()
}

/// Up to [`UNPLANNED_NAMED`] uids, then how many more.
fn named(first: &[String], total: usize) -> String {
    let shown: Vec<&str> = first
        .iter()
        .take(UNPLANNED_NAMED)
        .map(String::as_str)
        .collect();
    let more = total.saturating_sub(shown.len());
    if more == 0 {
        shown.join(", ")
    } else {
        format!("{} and {more} more", shown.join(", "))
    }
}

impl UnplannedFact {
    /// Why it does not land: its own work is unplanned, or the read did not answer.
    pub(crate) fn refusal(&self) -> Option<String> {
        match self {
            Self::Unknown(why) => Some(why.clone()),
            Self::Read { own, repo, .. } if !own.is_empty() => Some(format!(
                "{} task(s) of its own are under no sprint: {}. Home each with `jkb task move \
                 <uid> --under <sprint>` (its milestone's sprint, or `step:inbox@{repo}`); `jkb task \
                 unplanned` lists them.",
                own.len(),
                named(own, own.len())
            )),
            Self::Read { .. } => None,
        }
    }

    /// The warning `jkb task land` prints, and lands: the rest of the repo has unplanned tasks.
    pub(crate) fn warning(&self) -> Option<String> {
        match self {
            Self::Read {
                repo,
                others,
                others_first,
                ..
            } if *others > 0 => Some(format!(
                "{others} unplanned task(s) in {repo}, not this task's: {}; list them with jkb task \
                 unplanned --repo {repo}, home one with jkb task move <uid> --under \
                 step:inbox@{repo}",
                named(others_first, *others)
            )),
            _ => None,
        }
    }

    /// The In Flight row's note for the same: a count, never a hold.
    pub(crate) fn note(&self) -> Option<String> {
        match self {
            Self::Read { repo, others, .. } if *others > 0 => {
                Some(format!("{others} other unplanned task(s) in {repo}"))
            }
            _ => None,
        }
    }
}

/// The facts a land verdict is computed from. Assembled by the row (`stage_task`) and by the
/// command (`land_preflight`) from the same git and KB reads.
pub(crate) struct LandFacts<'a> {
    pub(crate) state: State,
    /// Whether the task still has a non-terminal subtask (design D34.1: you work the leaves).
    ///
    /// Judged **here**, with every other precondition, so the refusal happens before the graft.
    /// It was checked only inside the machine's `land` guard, which `transition::perform` runs
    /// *last* — after the rebase, the fast-forward, the gate and the session disposal — so the
    /// rule reported on a branch that had already moved and a worktree that was already gone,
    /// three lines below a comment saying a refusal must not have moved a branch first.
    pub(crate) open_subtasks: bool,
    pub(crate) worktree: Option<&'a std::path::Path>,
    /// Set when `git worktree list` did not answer — [`worktree_listing_refusal`]'s sentence.
    ///
    /// **It has to be its own fact, because `worktree: None` cannot carry it.** `session::discover`
    /// collapses that failed listing to *no sessions* (documented there, "reported rather than
    /// fixed"), so an unanswered listing arrives here spelled exactly like an abandoned session —
    /// and the refusal below then told the operator to run `jkb task work`, which cuts a second
    /// branch and detaches the task from its batch. The refusal added beside `target_dirty` for
    /// the same silence could never fire: it is read four arms further down.
    pub(crate) listing_failed: Option<&'a str>,
    /// Whether the session checkout has uncommitted changes. `land_blocker` requires it
    /// **proven** clean (`is_no`), so an unreadable checkout refuses rather than landing.
    pub(crate) dirty: Fact,
    /// Commits the work branch has that the staging branch does not, or that the two share no
    /// history, which refuses the land.
    pub(crate) commits: gitrepo::Ahead,
    /// Whether the task's recorded work branch exists in git. Distinguishes a swarm task
    /// (branch, no session) from an abandoned one (neither).
    pub(crate) branch_exists: bool,
    /// Why the checkout the graft would happen in cannot take it, if it cannot.
    pub(crate) target_dirty: Option<&'a str>,
    /// The task's own unplanned work ([`UnplannedFact`]), or `None` when the caller does not ask
    /// (a finished task, which an earlier arm refuses anyway). Refuses on its own work and on an
    /// unreadable answer; the rest of the repo is only warned about, by the caller.
    pub(crate) unplanned: Option<&'a UnplannedFact>,
    /// The review gate's verdict, or `None` when the caller applies the review rule itself.
    ///
    /// `cmd_task_land` passes `None`: it calls `review::enforce` a moment later, which is the
    /// same [`review::GateVerdict`] rendered at length — naming each open finding and the way
    /// out — and which is also where `--no-review` records a waiver instead of refusing. One
    /// rule, two renderings; the row gets the one-liner.
    pub(crate) verdict: Option<&'a review::GateVerdict>,
}

/// Why `jkb task land` would refuse this task, or `None` if it would go ahead.
///
/// **The** rule, in one place: `cmd_task_land` bails with this string and the In Flight row
/// renders it, so the two cannot describe different rules. They did, twice — the row was a
/// TypeScript restatement that could not see whether a worktree existed, and then a Rust
/// restatement that did not know which checkout the graft would use — and each time the row
/// said "Landable" for a task the command refused outright.
///
/// Only the checks a *row* can be missing are here. `land_preflight` keeps three of its own
/// (no branch recorded, no land target, one that no longer exists), because a task in
/// that state is not on a staging branch at all and so has no row to disagree with.
pub(crate) fn land_blocker(facts: &LandFacts<'_>) -> Option<String> {
    match facts.state {
        State::Landed => {
            return Some(
                "It is done — there is nothing left to land. Reopen it (`jkb task set <uid> \
                 --status open`) if the work should go ahead after all."
                    .to_owned(),
            )
        }
        State::Dropped => {
            return Some(
                "It was cancelled, so it will not be landing. Reopen it (`jkb task set <uid> \
                 --status open`) if the work should go ahead after all."
                    .to_owned(),
            );
        }
        State::Implementing | State::Review => {}
    }
    // BEFORE the missing-checkout arm, because a listing that did not answer is not evidence that
    // a checkout is absent — and the arm below reads absence as a decision the operator should
    // act on. Every fact underneath this point is derived from that listing, so there is nothing
    // further down that could be right when it is missing.
    if let Some(reason) = facts.listing_failed {
        return Some(reason.to_owned());
    }
    let Some(worktree) = facts.worktree else {
        // A task whose branch exists but has no `.jkb/work` checkout never had a session:
        // that is what a `/task-swarm` task looks like, and this view shows those on purpose.
        // Telling its owner to run `jkb task work` was worse than unhelpful — following the
        // advice cuts a second branch and overwrites the group's recorded branch and target,
        // detaching the task from the batch the merge queue is about to land.
        return Some(if facts.branch_exists {
            "It has no session checkout — it is being built elsewhere (a swarm group lands \
             through the merge queue, not through `jkb task land`)."
                .to_owned()
        } else {
            "It has no session checkout — its worktree was abandoned or removed. Re-open one \
             with `jkb task work`."
                .to_owned()
        });
    };
    // PROVEN CLEAN, or it does not land. `is_dirty` used to collapse a failed `git status` into
    // `false`, so a session whose `.git` had been unlinked part-way passed every check here,
    // was grafted, and only then hit `archive::dispose`'s refusal to record a session with no
    // readable HEAD — which is after the graft, so the work was in the target, the task was not
    // `done`, and the second run was refused by the `commits == 0` arm below. Frozen, holding a
    // live session, with the branch pointing at what had already landed.
    if !facts.dirty.is_no() {
        return Some(if facts.dirty.is_unknown() {
            // The real path, so the remedy runs as printed — `target_dirty_reason` does the same.
            format!(
                "Git could not read its session checkout, so it cannot be established as clean. \
                 `git -C {} status` will say what git makes of the directory.",
                worktree.display()
            )
        } else {
            "It has uncommitted changes — commit them in the session first.".to_owned()
        });
    }
    // Before the count: a branch on another root has no count that means anything, and landing it
    // would replay its whole old history.
    if facts.commits.is_unrelated() {
        return Some(
            "Its branch shares no history with the staging branch: it was cut before the history \
             was rewritten, so nothing on it can land. Cut a new branch from the staging branch \
             and cherry-pick the work onto it."
                .to_owned(),
        );
    }
    if facts.commits.is_nothing() {
        return Some("It has no commits that the staging branch does not.".to_owned());
    }
    // After the session and work-branch facts, before the review. And BEFORE open subtasks: an
    // unplanned subtask is always open (a terminal task is never unplanned), so below that arm this
    // refusal could never fire for a subtree, and the lander would be told to finish the leaves
    // when what needs fixing is that no plan step holds them.
    if let Some(reason) = facts.unplanned.and_then(UnplannedFact::refusal) {
        return Some(reason);
    }
    if facts.open_subtasks {
        return Some(
            "It still has open subtasks — you work the leaves, and the parent lands after them."
                .to_owned(),
        );
    }

    if let Some(reason) = facts.target_dirty {
        return Some(reason.to_owned());
    }
    facts.verdict.and_then(review::GateVerdict::short)
}

#[cfg(test)]
mod tests {
    use super::{
        land_blocker, target_dirty_reason, worktree_listing_refusal, LandFacts, State,
        UnplannedFact,
    };
    use jkb_fsm::Fact;
    use jkb_types::TaskStatus;
    use std::collections::BTreeMap;
    use std::path::Path;

    /// `State::is_terminal` agrees with `TaskStatus::is_terminal` for every status.
    ///
    /// `is_terminal` is derived from the status authority through `from_status`, so the only way
    /// the two can disagree is `from_status` folding a terminal and a non-terminal status into one
    /// state — which would make that state's answer wrong for one of them. Asked over every status
    /// the enum has, so a sixth one is covered the day it is added.
    #[test]
    fn a_state_is_terminal_exactly_when_its_status_is() {
        for status in TaskStatus::ALL {
            assert_eq!(
                State::from_status(status.as_str()).is_terminal(),
                status.is_terminal(),
                "{}",
                status.as_str()
            );
        }
        // An unrecognised status is live work, never a finished task.
        assert!(!State::from_status("blocked").is_terminal());
    }

    /// A `git worktree list` that did not answer REFUSES, and says so about the listing.
    ///
    /// The arm has no other route into it — it needs git to fail in the repo — so it is asked of
    /// the helper directly. It is worth pinning because the direction is the whole point of
    /// taking an `Option` here: both callers used to `unwrap_or_default()`, and an empty list
    /// makes `land_dir_in` answer `None`, which this function reads as *nothing to be dirty*.
    /// Silence and cleanliness must not share a spelling in the one precondition a row renders
    /// and the command enforces.
    #[test]
    fn a_worktree_listing_that_did_not_answer_is_not_a_clean_target() {
        let mut cache = BTreeMap::new();
        let reason = target_dirty_reason(None, Path::new("/repo"), "batch", false, &mut cache)
            .expect("pure, so it cannot fail here")
            .expect("an unanswered listing is not a clean target");
        // NOT about the branch. This assertion used to require the branch name too, and the
        // wording lost it on purpose: the same silence refuses a landing through `land_blocker`,
        // where the subject is a task and not a branch, so one sentence for one failure means a
        // sentence about the REPOSITORY. Naming the branch here would be a second wording.
        assert!(
            reason.contains("could not list") && reason.contains("/repo"),
            "refused for the listing, and about the repository it could not ask: {reason}"
        );
        // And the control: a listing that answered, holding no checkout for the branch, is clean.
        assert_eq!(
            target_dirty_reason(Some(&[]), Path::new("/repo"), "batch", false, &mut cache)
                .expect("pure"),
            None,
            "an empty ANSWER is a real answer — only the absent one refuses"
        );
    }

    /// Everything else about the task is landable, so only `dirty` decides.
    fn facts(dirty: Fact) -> LandFacts<'static> {
        LandFacts {
            state: State::Implementing,
            open_subtasks: false,
            worktree: Some(Path::new("/tmp/session")),
            dirty,
            commits: crate::gitrepo::Ahead::Count(3),
            branch_exists: true,
            target_dirty: None,
            listing_failed: None,
            unplanned: None,
            verdict: None,
        }
    }

    /// A LISTING THAT DID NOT ANSWER OUTRANKS "it has no session checkout".
    ///
    /// The two arrive together — `session::discover` collapses the same failed `git worktree
    /// list` to no sessions, so `worktree` is `None` for exactly the reason `listing_failed` is
    /// set — and the order between them is the whole finding. Underneath, the refusal added
    /// beside `target_dirty` for this silence sat four arms below the one that answered, so it
    /// could never fire, and the advice that DID fire (`jkb task work`) cuts a second branch and
    /// detaches the task from its batch.
    #[test]
    fn an_unanswered_listing_outranks_a_checkout_it_could_not_have_seen() {
        let refusal = worktree_listing_refusal(Path::new("/repo"));
        let mut f = facts(Fact::No);
        f.worktree = None;
        f.listing_failed = Some(&refusal);
        let reason = land_blocker(&f).expect("an unestablished session does not land");
        assert!(
            reason.contains("could not list"),
            "refused for the listing, not for a checkout whose absence it could not establish: \
             {reason}"
        );
        // The control: the listing ANSWERED and there is genuinely no checkout. That is a real
        // observation and keeps its own advice — the arm must not have been made unreachable.
        f.listing_failed = None;
        let reason = land_blocker(&f).expect("a task with no session does not land");
        assert!(
            reason.contains("no session checkout"),
            "an answered listing still reports an absent checkout as absent: {reason}"
        );
    }

    /// A session checkout git could not read does NOT land.
    ///
    /// The chain this closes, which round 7 opened: `is_dirty` mapped a failed `git status` to
    /// `false`, so a worktree whose `.git` had been unlinked part-way read as clean here, was
    /// grafted, and only then met `archive::dispose`'s refusal to record a session with no
    /// readable HEAD. That refusal is correct and it is far too late — `dispose` runs after the
    /// graft, so the work was already in the target while the task stayed non-terminal, and the
    /// second run was refused by the `commits == 0` arm because the branch now added nothing.
    /// Frozen, holding a live session, with no verb that moves it.
    #[test]
    fn a_session_checkout_git_cannot_read_does_not_land() {
        let blocked = land_blocker(&facts(Fact::Unknown));
        let reason = blocked.expect("an unreadable checkout is not landable");
        assert!(
            reason.contains("could not read"),
            "refused for being unreadable, not for some other reason: {reason}"
        );
        // The remedy names the checkout itself, so it runs as printed.
        assert!(
            reason.contains("`git -C /tmp/session status`") && !reason.contains("<worktree>"),
            "the remedy names the real checkout, not a placeholder: {reason}"
        );

        // The polarity, stated as the assertion: `is_no()` and not `!is_yes()`. This is what
        // fails if the guard is ever written as `if facts.dirty.is_yes()`.
        assert!(
            land_blocker(&facts(Fact::Yes)).is_some(),
            "a dirty checkout still does not land"
        );
        assert!(
            land_blocker(&facts(Fact::No)).is_none(),
            "and a checkout PROVEN clean still does — the guard must not refuse everything"
        );
    }

    fn read(own: &[&str], others: usize, others_first: &[&str]) -> UnplannedFact {
        UnplannedFact::Read {
            repo: "proj".to_owned(),
            own: own.iter().map(|s| (*s).to_owned()).collect(),
            others,
            others_first: others_first.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    /// The task's OWN unplanned work refuses, naming every uid and the command that homes one; an
    /// unreadable answer refuses too. The rest of the repo does not hold the land, and neither does
    /// a caller that did not ask.
    #[test]
    fn own_unplanned_work_or_an_unreadable_answer_refuses_and_the_rest_does_not() {
        let own = read(&["task:a", "task:b"], 0, &[]);
        let mut f = facts(Fact::No);
        f.unplanned = Some(&own);
        let reason = land_blocker(&f).expect("own unplanned work does not land");
        assert!(
            reason.starts_with("2 task(s) of its own")
                && reason.contains("task:a, task:b")
                && reason.contains("jkb task move <uid> --under <sprint>")
                && reason.contains("step:inbox@proj"),
            "{reason}"
        );

        let unknown = UnplannedFact::Unknown("could not be read".to_owned());
        f.unplanned = Some(&unknown);
        assert_eq!(
            land_blocker(&f).as_deref(),
            Some("could not be read"),
            "an unreadable answer is not read as nothing unplanned"
        );

        let others = read(&[], 3, &["task:x"]);
        f.unplanned = Some(&others);
        assert_eq!(land_blocker(&f), None, "the rest of the repo is a warning");
        let warning = others.warning().expect("and it is warned about");
        assert!(
            warning.starts_with("3 unplanned task(s) in proj, not this task's: task:x and 2 more")
                && warning.contains("jkb task unplanned --repo proj")
                && warning.contains("jkb task move <uid> --under step:inbox@proj"),
            "{warning}"
        );
        assert_eq!(
            others.note().as_deref(),
            Some("3 other unplanned task(s) in proj")
        );
        assert_eq!(read(&[], 0, &[]).warning(), None);
        assert_eq!(read(&[], 0, &[]).note(), None);

        f.unplanned = None;
        assert_eq!(land_blocker(&f), None, "not asked, not refused");
    }

    /// Ordering: the session and branch refusals come first — an empty branch is reported as
    /// empty, not as holding unplanned work — and open subtasks after.
    #[test]
    fn an_empty_branch_is_refused_before_unplanned_work() {
        let own = read(&["task:a"], 0, &[]);
        let mut f = facts(Fact::No);
        f.unplanned = Some(&own);
        f.commits = crate::gitrepo::Ahead::Count(0);
        let reason = land_blocker(&f).expect("refused");
        assert!(reason.contains("no commits"), "{reason}");
        // A branch that shares no history is refused by name, never as a count of its old history.
        f.commits = crate::gitrepo::Ahead::Unrelated;
        let reason = land_blocker(&f).expect("refused");
        assert!(reason.contains("shares no history"), "{reason}");
        // And it outranks open subtasks: an unplanned subtree is open, and finishing it is not
        // the remedy.
        f.commits = crate::gitrepo::Ahead::Count(3);
        f.open_subtasks = true;
        let reason = land_blocker(&f).expect("refused");
        assert!(reason.contains("of its own"), "{reason}");
    }

    /// A backend answering `task.unplanned` with a fixed outcome.
    struct Answers(Result<jkb_api::Response, jkb_api::ApiError>);

    impl jkb_api::Backend for Answers {
        fn call(&self, _: jkb_api::Request) -> Result<jkb_api::Response, jkb_api::ApiError> {
            self.0.clone()
        }
    }

    /// The fact is read from one answer, and an answer that does not say — an older daemon
    /// refusing the op or its `of` field, or a reply naming no split for the task — is UNKNOWN,
    /// which refuses, never read as nothing unplanned.
    #[test]
    fn an_unreadable_unplanned_answer_is_unknown_never_none() {
        let ask = |answer| {
            let backend = Answers(answer);
            let kb = crate::session_cli::Kb::new(&backend);
            super::unplanned_facts(&kb, "proj", &["task:l".to_owned()])
                .remove("task:l")
                .expect("every asked task has a fact")
        };
        let old = ask(Err(jkb_api::ApiError::bad_request(
            "unknown field `of`, expected `repo` or `limit`",
        )));
        assert!(
            matches!(&old, UnplannedFact::Unknown(why) if why.contains("unknown field")),
            "{old:?}"
        );
        assert!(old.refusal().is_some());

        let silent = ask(Ok(jkb_api::Response::Unplanned {
            list: jkb_api::tasks::UnplannedList::default(),
        }));
        assert!(matches!(silent, UnplannedFact::Unknown(_)), "{silent:?}");

        let answered = ask(Ok(jkb_api::Response::Unplanned {
            list: jkb_api::tasks::UnplannedList {
                of: vec![jkb_api::tasks::OwnUnplanned {
                    task: "task:l".to_owned(),
                    own: Vec::new(),
                    others: 2,
                    others_first: vec!["task:x".to_owned(), "task:y".to_owned()],
                }],
                ..jkb_api::tasks::UnplannedList::default()
            },
        }));
        assert_eq!(answered, read(&[], 2, &["task:x", "task:y"]));
    }
}

/// The history record never fails the listing: a daemon older than this client, a busy or a
/// down one, and a role that may not record it each leave `collect` its rows, with at most one note.
#[cfg(test)]
mod history_tests {
    use super::{record_history, Staging};
    use crate::repo::RepoCtx;
    use crate::session_cli::Kb;
    use jkb_api::{ApiError, Backend, ErrorCode, LocalBackend, Request, Response};

    /// Answers every op but `staging.history` from a real store, and refuses that one with `refusal`.
    struct Refusing(LocalBackend, ApiError);
    impl Backend for Refusing {
        fn call(&self, request: Request) -> Result<Response, ApiError> {
            if matches!(request, Request::StagingHistory(_)) {
                return Err(self.1.clone());
            }
            self.0.call(request)
        }
    }

    fn ctx() -> RepoCtx {
        RepoCtx {
            root: std::path::PathBuf::from("/nowhere"),
            key: "repo-a".into(),
            trunk: Some("main".into()),
        }
    }

    fn listed() -> Vec<Staging> {
        vec![Staging {
            branch: "fleet/old".into(),
            merged: false,
            ahead: crate::gitrepo::Ahead::Unrelated,
            checkout: None,
            tasks: Vec::new(),
        }]
    }

    fn local() -> LocalBackend {
        LocalBackend::new(jkb_core::Db::open_in_memory().unwrap())
    }

    #[test]
    fn a_daemon_that_cannot_record_leaves_the_listing_with_one_note() {
        let older = Refusing(
            local(),
            ApiError::with_code(
                ErrorCode::BadRequest,
                "unknown variant `staging.history`, expected one of `mq.topic_create`, …",
            ),
        );
        let note = record_history(&Kb::new(&older), &ctx(), &listed()).expect("a note");
        assert!(note.contains("older than this client"), "{note}");
        for code in [
            ErrorCode::Busy,
            ErrorCode::Unavailable,
            ErrorCode::ReadTimeout,
        ] {
            let down = Refusing(local(), ApiError::with_code(code, "no answer"));
            let note = record_history(&Kb::new(&down), &ctx(), &listed()).expect("a note");
            assert!(note.contains("not recorded (no answer)"), "{note}");
        }
        // A role that may not vouch for the reading is silent: that is its role, not a fault.
        let reviewer = Refusing(
            local(),
            ApiError::with_code(ErrorCode::Forbidden, "not yours"),
        );
        assert_eq!(record_history(&Kb::new(&reviewer), &ctx(), &listed()), None);
        // And one that records it says nothing.
        assert_eq!(record_history(&Kb::new(&local()), &ctx(), &listed()), None);
    }
}
