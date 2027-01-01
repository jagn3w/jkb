//! `staging.land`: landing one reviewed branch on one staging branch is an op jkb performs, gated by
//! the task's strategy — not a run request waiting on the operator's Run (the "landing on a staging
//! branch" design).
//!
//! **Admission is the daemon's** ([`admit`]), in one transaction with the row it writes:
//!
//! 1. **The caller.** The operator, or an attested, unscoped coordinator session's main agent
//!    ([`requester`]) — so every landing has a session to deliver its result to and an actor to record.
//!    A scoped principal, a subagent and a bare grant (the container credential among them) are
//!    refused.
//! 2. **The target is a staging branch** ([`check_target`]): a canonical local branch name, not the
//!    branch itself, no task's work branch, never one of [`jkb_types::DEFAULT_TRUNKS`] nor an
//!    operator-protected branch ([`jkb_core::protected`]), compared case-insensitively — and the land
//!    target the transition log records for **every** task the landing records.
//! 3. **The strategy**: every task's pinned strategy lets the caller land it, and no task's workflow is
//!    parked.
//! 4. **The review gate**: the head being landed has a clean last round of its own, or the operator's
//!    waiver of it ([`crate::review_gate::landing`]) — asked of the operator too, because the queue
//!    jkb runs skips its own approval question for the head admitted here.
//! 5. **The gate**: the tier the requester's session setting gives ([`gate_of`]), written on the row
//!    for the land runner. A `fast` landing of a jkb-profile repository that asked for no tier is
//!    `recorded` instead when the head carries a recorded, passing fast-tier run
//!    ([`jkb_core::check_run::landing_pass`]), which the row then names ([`Landing::check_run`]); an
//!    explicit `recorded` needs one. Every landing but a full one is refused while its staging
//!    branch's CI is red, here and again at claim ([`red_at_claim`]).
//! 6. **One landing per repository**: the schema's ([`jkb_core::exec::land::request`]).
//! 7. **The advisory scan**, for a repository the operator switched on ([`jkb_core::land_scrub`]):
//!    before this transaction, and outside it, the host's scanner reads what the landing brings
//!    (`head ^onto`) and a finding refuses it ([`crate::scrub`]). An early warning, never a guarantee:
//!    `onto` is read from refs the container writes, and the push scan is what guards publishing.
//!
//! **The record is the daemon's too** ([`record_finish`]): in the land runner's finish transaction,
//! from the runner's STRUCTURED result ([`LandResult`], required on a landing's finish and refused on a
//! run request's), never from the output's last line, which the candidate's own code writes into. On a
//! landed result whose staging branch moved (or already held the content), each task's landing is
//! recorded as `task.landed` records it — after asking its strategy again, so a task the operator moved
//! to `design-reviewed` overnight gets the graft but no record (LANDED, UNRECORDED, in the delivered
//! text).

use jkb_core::exec::land::{self, LandResult, LandTask, Landing, Unrecorded};
use jkb_core::exec::{self, ExecKind, ExecRow, Outcome, Requester};
use jkb_core::roles::Role;
use jkb_core::workflow::store as wf;
use jkb_core::WriteMeta;
use jkb_fsm::State as _;
use jkb_rbac::Decision;
use jkb_rbac::Role as _;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::rbac::{Principal, PrincipalKind};
use crate::sessions::{self, check_name, Landed, LiveLanding};
use crate::tasks::FileRoots;
use crate::{ApiError, ErrorCode};

/// The session an operator's landing is recorded under: the operator names no Claude Code session.
pub const OPERATOR_SESSION: &str = "operator";

/// What `staging.land` asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandAsk {
    /// The repository key (`repo=`).
    pub repo: String,
    /// The branch to land.
    pub branch: String,
    /// The staging branch to land it on.
    pub onto: String,
    /// A directory of the repository, as the dev container names it: the land runner resolves the
    /// repository's main root from it. Nothing need be checked out there — the landing happens in the
    /// runner's own clone, and the staging branch moves in by a compare-and-swap.
    #[serde(alias = "worktree")]
    pub repo_dir: String,
    /// The branch's head to land: the queue grafts exactly this commit.
    pub head: String,
    /// How long the landing may run: 45 minutes when absent, two hours at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<i64>,
    /// The gate asked for: `full` always; `fast` or `recorded` only for a session whose landing gate
    /// is `ci`, or the operator, and `recorded` only when the head carries a run that vouches for it.
    /// Absent, the requester's session setting decides ([`gate_of`]), and a `fast` one is `recorded`
    /// when such a run exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<jkb_types::Gate>,
}

fn forbidden(why: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Forbidden, why)
}

fn invalid(why: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Invalid, why)
}

/// The requester `principal` is, for `staging.land`: the operator, or an attested coordinator
/// session's main agent held to no task.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for anyone else, naming why.
pub fn requester(principal: &Principal) -> Result<Requester, ApiError> {
    match &principal.kind {
        PrincipalKind::Operator => Ok(Requester {
            session: OPERATOR_SESSION.to_owned(),
            agent_type: None,
            agent_id: None,
            role: Role::Operator.name().to_owned(),
            task: None,
        }),
        PrincipalKind::Ticket(t)
            if t.agent_id.is_none()
                && principal.scope.is_none()
                && principal.roles.contains(&Role::Coordinator) =>
        {
            Ok(Requester {
                session: t.session.clone(),
                agent_type: None,
                agent_id: None,
                role: Role::Coordinator.name().to_owned(),
                task: None,
            })
        }
        PrincipalKind::Ticket(t) if t.agent_id.is_some() => Err(forbidden(format!(
            "`staging.land` refused: {} is a subagent. A landing is asked by the coordinator session \
             itself, or the operator",
            principal.label
        ))),
        PrincipalKind::Ticket(_) if principal.scope.is_some() => Err(forbidden(format!(
            "`staging.land` refused: {} is held to one task, and a landing records a whole branch",
            principal.label
        ))),
        PrincipalKind::Ticket(_) => Err(forbidden(format!(
            "`staging.land` refused: {} is not a coordinator. A landing is asked by a coordinator \
             session, or the operator",
            principal.label
        ))),
        PrincipalKind::Grant(_) | PrincipalKind::CheckRecord(_) | PrincipalKind::CiWatch(_) => Err(forbidden(format!(
            "`staging.land` refused: {} names no session. A landing is asked from a Claude Code \
             session through its tool call's attestation ticket, so its result has somewhere to go \
             and the landing someone to record it for — or by the operator",
            principal.label
        ))),
    }
}

pub use jkb_types::exec::land::name_problem;

/// Refuse `onto` as `branch`'s land target in `repo` unless it is a staging branch: a canonical local
/// branch name ([`name_problem`]), not `branch` itself, not a session branch (`task/…`) nor any task's
/// work branch, and not protected — one of [`jkb_types::DEFAULT_TRUNKS`] or the repository's
/// operator-protected set, in any case. Whether it is the target the tasks were started onto is
/// [`admit`]'s, which knows the tasks.
///
/// # Errors
/// [`ErrorCode::Invalid`] for a malformed name; [`ErrorCode::Forbidden`] for a branch that is not a
/// staging branch; a database error.
pub fn check_target(
    conn: &Connection,
    repo: &str,
    branch: &str,
    onto: &str,
) -> Result<(), ApiError> {
    refuse_non_staging(conn, "staging.land", repo, Some(branch), onto)
}

/// [`check_target`]'s rule, for the op `op`: `branch` is the branch whose work lands on `onto`, when
/// one is known (`task.land_target` asks for a task that may not have one yet). The one statement
/// of what a land target may be, for a landing and for the operator's pick of one.
fn refuse_non_staging(
    conn: &Connection,
    op: &str,
    repo: &str,
    branch: Option<&str>,
    onto: &str,
) -> Result<(), ApiError> {
    if let Some(why) = name_problem(onto) {
        return Err(invalid(format!("`{op}` refused: {why}")));
    }
    if branch.is_some_and(|b| onto.eq_ignore_ascii_case(b)) {
        return Err(forbidden(format!(
            "`{op}` refused: `{onto}` is the branch being landed, not where it lands"
        )));
    }
    refuse_protected(conn, op, repo, onto)?;
    if onto
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("task/"))
    {
        return Err(forbidden(format!(
            "`{op}` refused: `{onto}` is a task's session branch, not a staging branch"
        )));
    }
    let by_branch = sessions::by_branch(conn, repo)?;
    if let Some((work, tasks)) = by_branch
        .iter()
        .find(|(b, t)| b.eq_ignore_ascii_case(onto) && !t.is_empty())
    {
        return Err(forbidden(format!(
            "`{op}` refused: `{onto}` is a task's work branch (`{work}`, {}), not a staging \
             branch",
            tasks[0].uid
        )));
    }
    Ok(())
}

/// What `task.land_target` answers: the task, the target now recorded, and the one recorded before
/// (`None` when there was none).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandTargetSet {
    /// The task's full uid.
    pub uid: String,
    /// Where its work lands now.
    pub onto: String,
    /// Where it was recorded to land before.
    pub previous: Option<String>,
}

/// `task.land_target`: record `onto` as where task `reference`'s work lands — the operator's pick of
/// the obvious target for work recording none, or a new one for work whose target merged or went
/// away (the Work tab design, "The offer for work with no land target").
///
/// It writes the same bookkeeping note `jkb task start --onto` writes
/// ([`jkb_core::transition::set_land_target`]), so every reader of a land target reads it unchanged;
/// it changes no status and no claim, and `jkb undo` takes it back. Refused, here in the callee:
/// - **a caller that is not the operator or a coordinator** — a land target decides where a landing
///   may go (`staging.land` admits only a task's recorded target), so it is not an implementer's,
///   a reviewer's or a designer's to choose; a coordinator's is held to its scope by `authorize`;
/// - **a target that is not a staging branch** ([`refuse_non_staging`], the rule `staging.land`
///   applies): a default branch in any case, an operator-protected one, a session branch, any
///   task's work branch, the task's own branch, or a malformed name;
/// - **a finished task**, and one recording no repository to judge the target in.
///
/// # Errors
/// [`ErrorCode::Forbidden`] or [`ErrorCode::Invalid`] naming the refusal above; [`ErrorCode::NotFound`]
/// for no such task; a database error.
pub fn set_target(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    reference: &str,
    onto: &str,
    roots: Option<&FileRoots>,
) -> Result<LandTargetSet, ApiError> {
    // As `staging.land`'s requester, but a coordinator held to one task may pick for that task:
    // `authorize` has already held it to its scope.
    let coordinator = match &principal.kind {
        PrincipalKind::Operator => true,
        PrincipalKind::Ticket(t) => {
            t.agent_id.is_none() && principal.roles.contains(&Role::Coordinator)
        }
        PrincipalKind::Grant(_) | PrincipalKind::CheckRecord(_) | PrincipalKind::CiWatch(_) => {
            false
        }
    };
    if !coordinator {
        return Err(forbidden(format!(
            "`task.land_target` refused: {} is not the operator or a coordinator session's main \
             agent. Where a task's work lands decides where it may be landed, so it is the \
             operator's or the coordinator's to choose",
            principal.label
        )));
    }
    check_name("land target", onto)?;
    let id = crate::tasks::writable(conn, reference, roots)?;
    let facts = sessions::facts(&jkb_core::Conn::of(conn, meta), reference, roots)?;
    if facts.terminal {
        return Err(invalid(format!(
            "`task.land_target` refused: {} is {}, and a finished task's work lands nowhere",
            facts.uid, facts.status
        )));
    }
    let Some(repo) = facts
        .tags
        .get(jkb_core::location::FACET_REPO)
        .and_then(|r| r.first())
    else {
        return Err(invalid(format!(
            "`task.land_target` refused: {} records no repository (`repo=`), so whether `{onto}` \
             is a staging branch there cannot be judged",
            facts.uid
        )));
    };
    let branch = jkb_core::transition::latest_with_branch(conn, id)?.and_then(|r| r.labels.branch);
    refuse_non_staging(conn, "task.land_target", repo, branch.as_deref(), onto)?;
    let previous = jkb_core::transition::set_land_target(conn, meta, id, onto)?;
    Ok(LandTargetSet {
        uid: facts.uid,
        onto: onto.to_owned(),
        previous,
    })
}

/// The gate a landing asked by `principal` runs ([`jkb_core::staging::landing_gate`]), refused while
/// `ask.onto` is red and it would run less than the full one
/// ([`jkb_core::staging::refuse_unverified_if_red`]). The tier is the daemon's, written on the row:
/// nothing the land runner's sandbox can write chooses it. Whether a fast one is recorded instead is
/// [`recorded_of`]'s.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a fast or recorded gate the requester may not choose, or a red
/// staging branch; a database error.
pub fn gate_of(
    conn: &Connection,
    principal: &Principal,
    ask: &LandAsk,
) -> Result<jkb_types::Gate, ApiError> {
    use jkb_core::staging::{self, Requester as GateRequester};
    let who = match &principal.kind {
        PrincipalKind::Operator => GateRequester::Operator,
        PrincipalKind::Ticket(t) => GateRequester::Session(&t.session),
        PrincipalKind::Grant(_) | PrincipalKind::CheckRecord(_) | PrincipalKind::CiWatch(_) => {
            GateRequester::Nobody
        }
    };
    let gate = staging::landing_gate(conn, who, ask.gate).map_err(|e| match e {
        jkb_core::Error::Types(t) => forbidden(format!("`staging.land` refused: {t}")),
        other => other.into(),
    })?;
    staging::refuse_unverified_if_red(conn, &ask.repo, &ask.onto, gate).map_err(|e| match e {
        jkb_core::Error::Types(t) => forbidden(format!("`staging.land` refused: {t}")),
        other => other.into(),
    })?;
    Ok(gate)
}

/// The tier `gate` becomes for `ask`, and the check run that vouches for it: a `fast` gate nobody
/// asked for, of a repository gated by jkb's own queue (no land profile, or the `jkb` kind), is
/// `recorded` when [`jkb_core::check_run::landing_pass`] finds a run of exactly the head; an asked
/// `recorded` needs the same, and is refused naming the clause that failed. Every other tier passes
/// through with no run.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a `recorded` gate asked of a repository not gated by jkb's own queue,
/// or of a head no run vouches for; a database error.
pub fn recorded_of(
    conn: &Connection,
    ask: &LandAsk,
    gate: jkb_types::Gate,
    profile: Option<&jkb_types::exec::land::LandProfile>,
) -> Result<(jkb_types::Gate, Option<jkb_types::exec::land::LandCheckRun>), ApiError> {
    use jkb_types::exec::land::{LandCheckRun, ProfileKind};
    use jkb_types::Gate;
    let jkb_profile = profile.is_none_or(|p| p.kind == ProfileKind::Jkb);
    let wants = match (ask.gate, gate) {
        (Some(Gate::Recorded), _) => true,
        (None, Gate::Fast) => jkb_profile,
        _ => false,
    };
    if !wants {
        return Ok((gate, None));
    }
    if !jkb_profile {
        return Err(forbidden(format!(
            "`staging.land` refused: a recorded landing vouches by scripts/check.sh's fast tier, \
             which is jkb's own gate, and {} is gated by its land profile's. Land it with `--gate \
             fast` or `--gate full`",
            ask.repo
        )));
    }
    let head = ask.head.to_ascii_lowercase();
    if let Some(run) = jkb_core::check_run::landing_pass(conn, &ask.repo, &head)? {
        let base = run.report.base.clone().unwrap_or_default();
        return Ok((Gate::Recorded, Some(LandCheckRun { id: run.id, base })));
    }
    if ask.gate == Some(Gate::Recorded) {
        let why = jkb_core::check_run::no_landing_pass(conn, &ask.repo, &head)?
            .unwrap_or_else(|| "no run qualifies".to_owned());
        return Err(forbidden(format!(
            "`staging.land` refused: no recorded fast-tier pass vouches for {head}: {why}. A \
             recorded landing needs a finished, passing, clean `scripts/check.sh --fast` run of \
             exactly the head, with its base and scope, recorded by an implementer, reviewer, land \
             runner or the operator (`jkb check run`). Land it with `--gate fast` to run the gate"
        )));
    }
    Ok((gate, None))
}

/// Why pending landing `id` may not be claimed now: it runs less than the full gate (fast or
/// recorded) and its staging branch went red after admission. `None` when it may.
///
/// # Errors
/// A database error.
pub fn red_at_claim(conn: &Connection, id: i64) -> Result<Option<String>, ApiError> {
    let Some(row) = exec::get(conn, id)? else {
        return Ok(None);
    };
    let Some(l) = &row.land else {
        return Ok(None);
    };
    if row.state != exec::ExecState::Pending {
        return Ok(None);
    }
    match jkb_core::staging::refuse_unverified_if_red(conn, &l.repo, &l.onto, l.gate()) {
        Ok(()) => Ok(None),
        Err(jkb_core::Error::Types(t)) => Ok(Some(format!("declined at claim: {t}"))),
        Err(e) => Err(e.into()),
    }
}

/// Refuse `onto` as a landing target in `repo` when it is protected there: one of
/// [`jkb_types::DEFAULT_TRUNKS`] or the repository's operator-protected set, in any case. The one
/// rule, and the one wording, for `staging.land` ([`check_target`]) and for a task landing asked by
/// anyone but the operator (`rbac::authorize`); `op` names the op refused.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a protected target; a database error.
pub fn refuse_protected(
    conn: &Connection,
    op: &str,
    repo: &str,
    onto: &str,
) -> Result<(), ApiError> {
    if jkb_core::protected::is_protected(conn, repo, onto)? {
        return Err(forbidden(format!(
            "`{op}` refused: `{onto}` is protected in {repo} — a default branch, or one the \
             operator protected (`jkb repo protect`). A landing goes onto a staging branch; the \
             default branch is reached by the pull request, which the operator merges"
        )));
    }
    Ok(())
}

/// Every task on `ask`'s branch the landing would record: not finished, and not already landed
/// exactly there (the queue's re-run).
///
/// # Errors
/// [`ErrorCode::Forbidden`] when there is none; a database error.
fn to_record(conn: &jkb_core::Conn<'_>, ask: &LandAsk) -> Result<Vec<String>, ApiError> {
    let here = LiveLanding::Grafted {
        branch: ask.branch.clone(),
        onto: ask.onto.clone(),
    };
    let on_branch = sessions::by_branch(conn, &ask.repo)?
        .remove(&ask.branch)
        .unwrap_or_default();
    if on_branch.is_empty() {
        return Err(forbidden(format!(
            "`staging.land` refused: no task in {} records branch={}, so there is nothing to land",
            ask.repo, ask.branch
        )));
    }
    let mut tasks = Vec::new();
    for t in &on_branch {
        let facts = sessions::facts(conn, &t.uid, None)?;
        if facts.terminal || facts.landed.as_deref() == Some(&here) {
            continue;
        }
        tasks.push(t.uid.clone());
    }
    if tasks.is_empty() {
        return Err(forbidden(format!(
            "`staging.land` refused: every task on {} is finished or already landed on {}",
            ask.branch, ask.onto
        )));
    }
    Ok(tasks)
}

/// Who asks `ask`'s landing, as [`wf::current_for`] reads it: the requester's session, when its main
/// agent asks ([`Principal::grant_session`]), landing in `ask.repo`.
fn grant_caller<'a>(principal: &'a Principal, ask: &'a LandAsk) -> wf::Caller<'a> {
    wf::Caller {
        session: principal.grant_session(),
        landing_repo: Some(&ask.repo),
    }
}

/// The land profile `repo` stores and, for a `command` profile, the stored gate it runs: what the
/// landing row carries to the land runner ([`Landing::profile`], [`Landing::gate_command`]). No
/// profile is `jkb`'s own queue, carried as `None`.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a stored profile that does not parse, or a `command` profile while
/// the repository stores no gate; a database error.
fn land_profile_of(
    conn: &Connection,
    repo: &str,
) -> Result<(Option<jkb_types::exec::land::LandProfile>, Option<String>), ApiError> {
    use jkb_types::exec::land::ProfileKind;
    let stored = jkb_core::land_profile::get(conn, repo)?;
    let profile = match stored.profile {
        None => return Ok((None, None)),
        Some(Err(why)) => {
            return Err(forbidden(format!(
                "`staging.land` refused: {repo}'s stored land profile does not parse ({why}); the \
                 operator stores a valid one with `jkb repo land-profile {repo}`"
            )))
        }
        Some(Ok(p)) => p,
    };
    if profile.kind != ProfileKind::Command {
        return Ok((Some(profile), None));
    }
    let gate = stored.gate.filter(|g| !g.trim().is_empty()).ok_or_else(|| {
        forbidden(format!(
            "`staging.land` refused: {repo}'s land profile is `command`, which runs its stored gate, \
             and {repo} stores none (`jkb task gate`)"
        ))
    })?;
    if let Some(why) = jkb_types::exec::land::command_problem(&gate) {
        return Err(forbidden(format!(
            "`staging.land` refused: {repo}'s stored gate cannot be carried to the land gate: {why}"
        )));
    }
    Ok((Some(profile), Some(gate)))
}

/// Admit `ask` for `principal` and queue it for the land runner, as the module docs describe.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a caller, target, strategy or review that does not admit it, naming
/// which; [`ErrorCode::Invalid`] for a malformed field; [`ErrorCode::Stale`] naming the landing that
/// already holds the repository; a database error.
pub fn admit(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    ask: &LandAsk,
    now: i64,
) -> Result<ExecRow, ApiError> {
    let requester = requester(principal)?;
    check_name("repo key", &ask.repo)?;
    check_name("branch", &ask.branch)?;
    check_name("land target", &ask.onto)?;
    jkb_core::location::valid_ref(&ask.branch)?;
    check_target(conn, &ask.repo, &ask.branch, &ask.onto)?;
    let tasks = to_record(&jkb_core::Conn::of(conn, meta), ask)?;
    let mut admitted = Vec::new();
    let mut first = None;
    for uid in &tasks {
        let id = jkb_core::item::id_for_uid(conn, uid)?
            .ok_or_else(|| ApiError::with_code(ErrorCode::NotFound, format!("no task {uid}")))?;
        first.get_or_insert(id);
        // Where the tasks were already headed: a landing goes nowhere else.
        let target = jkb_core::transition::land_target(conn, id)?;
        if target.as_deref() != Some(ask.onto.as_str()) {
            return Err(forbidden(format!(
                "`staging.land` refused: {uid} was started onto {}, not `{}`. A landing goes where \
                 its tasks were started onto (`jkb task start --onto`), and every task on the branch \
                 must agree",
                target.map_or_else(|| "no branch".to_owned(), |t| format!("`{t}`")),
                ask.onto
            )));
        }
        // The one resolver, for the requester: its session's grant widens who lands when the task
        // and the repository landed in are in its scope.
        let current = wf::current_for(
            &jkb_core::Conn::of(conn, meta),
            id,
            &grant_caller(principal, ask),
        )?;
        if !principal.is_operator() {
            if let Decision::Deny(no) = current.may_land(&principal.roles) {
                return Err(forbidden(wf::grant_refusal(
                    &current,
                    &format!(
                        "`staging.land` refused: {no} — {uid} runs strategy `{}`, under which {} \
                         does not land. Report the group as reviewed and waiting for the operator, \
                         who lands it with the same command",
                        current.source, principal.label
                    ),
                )));
            }
            if current.phase.is_settled() {
                return Err(forbidden(format!(
                    "`staging.land` refused: {uid}'s workflow is parked at `{}`, and only the \
                     operator picks it back up",
                    current.phase.as_str()
                )));
            }
        }
        let via = if principal.is_operator() {
            None
        } else {
            current.land_via(&principal.roles).cloned()
        };
        admitted.push(LandTask {
            uid: uid.clone(),
            strategy: current.source,
            via,
        });
    }
    if let Some(id) = first {
        let verdict = crate::review_gate::landing(conn, id, &ask.branch, Some(&ask.head))?;
        if let Some(why) = verdict.short() {
            return Err(forbidden(format!(
                "`staging.land` refused: no reviewer approved the head being landed. {why} Only a \
                 clean last round of exactly this head, or the operator's recorded waiver of it, \
                 admits a landing"
            )));
        }
    }
    let gate = gate_of(conn, principal, ask)?;
    let (profile, gate_command) = land_profile_of(conn, &ask.repo)?;
    let (gate, check_run) = recorded_of(conn, ask, gate, profile.as_ref())?;
    let mut landing = Landing::admitted(
        &ask.repo,
        &ask.branch,
        &ask.onto,
        &ask.repo_dir,
        &ask.head,
        admitted,
    );
    landing.gate = Some(gate);
    landing.check_run = check_run;
    landing.profile = profile;
    landing.gate_command = gate_command;
    Ok(land::request(
        conn,
        meta,
        &requester,
        &landing,
        ask.timeout_ms,
        now,
    )?)
}

/// Whether `principal` reports on landings — the dev container's own credential, the land runner's —
/// rather than on run requests (the operator's runner). `None` for anyone else.
#[must_use]
pub fn reporter(principal: &Principal) -> Option<ExecKind> {
    match &principal.kind {
        PrincipalKind::Operator => Some(ExecKind::Run),
        PrincipalKind::Grant(g) if g.container => Some(ExecKind::Land),
        _ => None,
    }
}

/// Refuse a report (`exec.output`, `exec.finish`) on `row` by a caller of the other kind: a landing is
/// reported by the container credential's land runner alone, a run request never by it.
///
/// # Errors
/// [`ErrorCode::Forbidden`] naming who reports on it.
pub fn check_reporter(principal: &Principal, row: &ExecRow, op: &str) -> Result<(), ApiError> {
    match (reporter(principal), row.kind) {
        (Some(ExecKind::Land), ExecKind::Land) | (Some(ExecKind::Run), ExecKind::Run) => Ok(()),
        (_, ExecKind::Land) => Err(forbidden(format!(
            "`{op}` refused: {} is a landing, reported by the dev container's land runner alone",
            row.wire_id()
        ))),
        (_, ExecKind::Run) => Err(forbidden(format!(
            "`{op}` refused: {} is a run request, which only the operator's runner reports on",
            row.wire_id()
        ))),
    }
}

/// Refuse the land runner's own ops (`exec.land.due`, `exec.land.claim`) to anyone but the dev
/// container's credential — the operator included: a landing claimed by a runner that cannot report
/// on it would sit running until its timeout.
///
/// # Errors
/// [`ErrorCode::Forbidden`].
pub fn check_runner(principal: &Principal, op: &str) -> Result<(), ApiError> {
    if reporter(principal) == Some(ExecKind::Land) {
        Ok(())
    } else {
        Err(forbidden(format!(
            "`{op}` refused: {} is not the dev container's credential, which alone runs landings \
             (`jkb exec land-runner`)",
            principal.label
        )))
    }
}

/// The actor a landing's record is attributed to: its requester, with its id.
#[must_use]
pub fn actor_of(row: &ExecRow) -> String {
    format!(
        "{} {} ({})",
        row.requester.role,
        row.requester.session,
        row.wire_id()
    )
}

/// Refuse a finish whose structured result does not fit its row: a landing's finish must carry one
/// ([`LandResult`], well formed), and a run request's must not. Asked before the finish writes
/// anything, so a refused finish leaves the row running for a corrected retry.
///
/// # Errors
/// [`ErrorCode::Invalid`] naming what is missing or extra.
pub fn check_result(row: &ExecRow, result: Option<&LandResult>) -> Result<(), ApiError> {
    match (row.kind, result) {
        (ExecKind::Land, Some(r)) => {
            land::check_result(r)?;
            let admitted = row.land.as_ref().and_then(|l| l.check_run.as_ref());
            if r.check_run.is_some() && r.check_run != admitted.map(|c| c.id) {
                return Err(invalid(format!(
                    "`exec.finish` refused: {}'s result names check run #{}, and the landing was \
                     admitted on {}",
                    row.wire_id(),
                    r.check_run.unwrap_or_default(),
                    admitted.map_or_else(|| "none".to_owned(), |c| format!("#{}", c.id))
                )));
            }
            Ok(())
        }
        (ExecKind::Land, None) => Err(invalid(format!(
            "`exec.finish` refused: {} is a landing, and its finish carries the runner's structured \
             result (`land_result`): the daemon records a landing from that, never from the output",
            row.wire_id()
        ))),
        (ExecKind::Run, Some(_)) => Err(invalid(format!(
            "`exec.finish` refused: {} is a run request, and only a landing's finish carries a \
             `land_result`",
            row.wire_id()
        ))),
        (ExecKind::Run, None) => Ok(()),
    }
}

/// The landing's finish, after [`jkb_core::exec::finish`] in the same transaction: keep the runner's
/// result on the row, and when it records ([`LandResult::records`]: landed, and the staging branch
/// moved to the gated commit or already held its content) record each task's landing — as
/// `task.landed` does, asking each task's **current** strategy whether the requester lands it first.
/// A task that may not be recorded, or whose record fails, is LANDED, UNRECORDED, with why; one task's
/// failure never undoes another's record or the finish. A finish repeated (a runner retrying an answer
/// it lost) records nothing twice. The output's text is never read here: it is the candidate's to
/// write, and could end in a forged `merge-queue: landed`.
///
/// # Errors
/// A database error.
pub fn record_finish(
    conn: &Connection,
    meta: &WriteMeta,
    row: &ExecRow,
    result: &LandResult,
    roots: Option<&FileRoots>,
) -> Result<ExecRow, ApiError> {
    let Some(landing) = &row.land else {
        return Ok(row.clone());
    };
    if landing.verdict.is_some() || row.state != exec::ExecState::Finished {
        return Ok(row.clone());
    }
    let landed =
        row.outcome == Some(Outcome::Exited) && row.exit_status == Some(0) && result.records();
    let mut recorded = Vec::new();
    let mut unrecorded = Vec::new();
    if landed {
        for t in &landing.tasks {
            match record_one(
                conn,
                meta,
                row,
                landing,
                &t.uid,
                result.post.as_deref(),
                roots,
            ) {
                Ok(None) => recorded.push(t.uid.clone()),
                Ok(Some(why)) => unrecorded.push(Unrecorded {
                    uid: t.uid.clone(),
                    why,
                }),
                Err(e) => unrecorded.push(Unrecorded {
                    uid: t.uid.clone(),
                    why: e.message,
                }),
            }
        }
    }
    land::set_result(conn, meta, row.id, |l| {
        l.verdict = Some(result.verdict);
        l.outcome = Some(result.outcome_line());
        l.detail = (!result.detail.is_empty()).then(|| result.detail.clone());
        l.pre.clone_from(&result.pre);
        l.graft.clone_from(&result.graft);
        l.post.clone_from(&result.post);
        l.recorded = recorded;
        l.unrecorded = unrecorded;
    })?;
    Ok(exec::get(conn, row.id)?.unwrap_or_else(|| row.clone()))
}

/// Record task `uid`'s landing under a savepoint, so a failure takes back only its own writes.
/// `Ok(Some(why))` when it was not recorded or not closed.
fn record_one(
    conn: &Connection,
    meta: &WriteMeta,
    row: &ExecRow,
    landing: &Landing,
    uid: &str,
    post: Option<&str>,
    roots: Option<&FileRoots>,
) -> Result<Option<String>, ApiError> {
    let Some(id) = jkb_core::item::id_for_uid(conn, uid)? else {
        return Ok(Some("the task is gone".to_owned()));
    };
    let role = Role::parse(&row.requester.role).ok();
    // The requester's session grant is asked again, live: a grant cleared since admission records
    // nothing (LANDED, UNRECORDED), as a task re-pinned overnight does. Only a session's main agent
    // requests a landing as anything but the operator (`requester`), and the operator's landing
    // names no session.
    let session = (role != Some(Role::Operator)).then_some(row.requester.session.as_str());
    let current = wf::current_for(
        &jkb_core::Conn::of(conn, meta),
        id,
        &wf::Caller {
            session,
            landing_repo: Some(&landing.repo),
        },
    )?;
    let roles: Vec<Role> = role.into_iter().collect();
    if let Decision::Deny(_) = current.may_land(&roles) {
        return Ok(Some(format!(
            "its strategy `{}` no longer lets the {} land it; the operator records it (`jkb task \
             landed {} --onto {}`)",
            current.source, row.requester.role, landing.branch, landing.onto
        )));
    }
    let via = current.land_via(&roles).cloned();
    conn.execute_batch("SAVEPOINT land_record")
        .map_err(jkb_core::Error::from)?;
    let out = (|| {
        let done = sessions::landed_via(
            conn,
            meta,
            uid,
            &Landed {
                gate: Some(landing.gate()),
                check_run: landing.check_run.as_ref().map(|c| c.id),
                post: post.map(str::to_owned),
                gate_secs: row
                    .started_at
                    .zip(row.ended_at)
                    .and_then(|(s, e)| u64::try_from((e - s) / 1000).ok()),
                repo: Some(landing.repo.clone()),
                ..Landed::new(&landing.branch, &landing.onto, Some(landing.head.clone()))
            },
            roots,
            via.as_ref(),
        )?;
        // An `open` task has no landing in its history: the lifecycle defines none from `open`, so
        // nothing was recorded, and "recorded, but not closed" would say the opposite.
        Ok::<_, ApiError>(done.refusal.map(|why| {
            if done.status == "open" {
                format!("not recorded: it was never started (or was abandoned): {why}")
            } else {
                format!("recorded, but not closed: {why}")
            }
        }))
    })();
    let end = if out.is_ok() {
        "RELEASE land_record"
    } else {
        "ROLLBACK TO land_record; RELEASE land_record"
    };
    conn.execute_batch(end).map_err(jkb_core::Error::from)?;
    out
}

#[cfg(test)]
mod tests;
