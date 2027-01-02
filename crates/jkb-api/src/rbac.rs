//! Who may run which op, and the ops that manage roles, workflows and harness attestation
//! (design D52.3, D52.4, D52.9; `openspec/changes/jkb-rbac-workflows/`).
//!
//! **One check, at the one dispatch.** [`LocalBackend::call`](crate::LocalBackend) resolves the
//! caller to a [`Principal`] and asks [`authorize`] before it serves anything, so the daemon, the MCP
//! server and host-local mode cannot disagree. What an op needs is [`Request::permission`], an
//! exhaustive `match`: a new op does not compile until somebody classes it.
//!
//! **Three kinds of caller.** The operator (the host CLI's own process, or the daemon's root token);
//! a **grant** token (`jkb role grant`, or the dev container's credential); and a harness **ticket**,
//! minted per tool call by the Claude Code hook with the container credential, carrying what the
//! harness — not the model — reported about which agent made the call. A ticket's role comes from
//! the operator's `agent_type → role` map; the main session's from the credential that minted it.
//!
//! **A check run's finish key** (`c_<run id>_<secret>`) is a fourth, narrower kind: minted by
//! `check.begin` with the `running` row it allocates for the caller it admitted, its hash kept on that
//! row ([`jkb_core::check_run::allocate`]). It holds no roles and runs `check.finish` alone, once, for
//! that one row, within a day of the run's start ([`hold_record_credential`]) — so a run's record
//! outlives the ticket it began under, a `jkb serve` restart, and the agent that began it.
//!
//! **A CI watch credential** (`w_…`, [`WatchCredentials`]) is a fifth, built the same way: minted by
//! `ci.watch` for the principal it admitted, it holds no roles and reads `ci.state` of its own
//! `(repo, commit)` alone ([`hold_watch_credential`]), so `jkb ci wait` reads on in the background;
//! it dies with its watch's episode (plus [`CI_WATCH_GRACE`]), its session's end or its subagent's
//! stop, or its grant's revocation, and never extends a watch.
//!
//! **Tickets live in memory** ([`Tickets`]), in the daemon that minted them: they are per tool call,
//! gone at `PostToolUse`, `SubagentStop` or `SessionEnd`, and a daemon restart dropping them costs
//! one re-run command. A call the harness denied has its ticket **parked** ([`Tickets::park`]):
//! dead until the same agent retries the same command, which gets it back, so the retried line is
//! the very text the operator granted.

use std::collections::HashMap;

use jkb_fsm::State as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jkb_core::roles::{self, GrantRow, Minter, Role};
use jkb_core::workflow::approvals::{self, Approval, Revisited};
use jkb_core::workflow::decisions::{self, Reason};
use jkb_core::workflow::store::{self as wf, Actor, Moved};
use jkb_core::workflow::strategy::{StrategySpec, PRESETS};
use jkb_core::workflow::{Phase, WorkflowEvent};
use jkb_core::{task, WriteMeta};
use jkb_rbac::{Decision, Grant, Grants as _, Refusal, Requirement, RoleBased, RoleTable};
use jkb_types::ItemId;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::{ApiError, ErrorCode, Request};

/// What running an op needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpPermission {
    /// Read the knowledge base.
    Read,
    /// What every agent's hooks send: notifications, the session registry, the queue.
    Hook,
    /// Change a task's content, placement or tags.
    TaskWrite,
    /// Change a task's status directly (`task.set --status`).
    TaskStatus,
    /// Claim, start, take, abandon or release work, and the session bookkeeping around it.
    TaskClaim,
    /// File or record a review.
    Review,
    /// Record a check run: a command run on a checkout's exact tree. A CI job's run is the
    /// operator's, and an implementer or reviewer records only for its own task ([`crate::check`]).
    CheckRecord,
    /// Land — decided per task by its strategy's `lands` toggle, not by this table alone.
    Land,
    /// Fire or observe a workflow event — decided per event by the task's strategy.
    Workflow,
    /// Write a design document: create one, edit or merge into it, make or stage a span (D53.4).
    Design,
    /// Approve a design span — and only as the reviewer the span names, which the op itself holds
    /// it to (D53.5).
    DesignApprove,
    /// Mint or revoke grants.
    Grant,
    /// Mint and release harness tickets — the container credential's own job.
    Attest,
    /// Post to the message board as yourself (`board.post`), only where your binding lets you: the
    /// one write of the three deliberation roles, and how a coordinator opens and closes a
    /// deliberation. The author is the caller's principal, set by the callee, never by the request
    /// ([`jkb_core::message_board::post`]).
    BoardPost,
    /// Ask the operator to run one command (the Executions design), and withdraw such a request the
    /// asking session no longer needs. Held by every role but the operator and the three
    /// deliberation roles (investigator, advocate, judge), statically; the op
    /// itself also needs an attested session ([`crate::exec::requester`], [`crate::exec::withdraw`]).
    /// Approving, declining and running are [`OpPermission::Admin`], so no session approves its own.
    ExecRequest,
    /// The operator's: reclaim, break leases, remove items, move namespaces, compact the queue,
    /// choose strategies, map agent types, rotate the container credential.
    Admin,
    /// Edit files with the harness's own editing tools (`Edit`, `Write`, `NotebookEdit`) outside the
    /// memory store and scratch space. No op needs it: the container's `PreToolUse` hook asks for it
    /// (`attest.may_edit`), which makes "implementers build" a fact jkb enforces.
    EditFiles,
}

impl jkb_rbac::Permission for OpPermission {
    const ALL: &'static [Self] = &[
        Self::Read,
        Self::Hook,
        Self::TaskWrite,
        Self::TaskStatus,
        Self::TaskClaim,
        Self::Review,
        Self::CheckRecord,
        Self::Land,
        Self::Workflow,
        Self::Design,
        Self::DesignApprove,
        Self::Grant,
        Self::Attest,
        Self::BoardPost,
        Self::ExecRequest,
        Self::Admin,
        Self::EditFiles,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Hook => "hook",
            Self::TaskWrite => "task_write",
            Self::TaskStatus => "task_status",
            Self::TaskClaim => "task_claim",
            Self::Review => "review",
            Self::CheckRecord => "check_record",
            Self::Land => "land",
            Self::Workflow => "workflow",
            Self::Design => "design",
            Self::DesignApprove => "design_approve",
            Self::Grant => "grant",
            Self::Attest => "attest",
            Self::BoardPost => "board_post",
            Self::ExecRequest => "exec_request",
            Self::Admin => "admin",
            Self::EditFiles => "edit_files",
        }
    }
}

impl OpPermission {
    /// What holding this class lets a role do, in one plain sentence: what the Workflows tab's Roles
    /// view and `jkb workflow roles` print beside the class's name. Beside
    /// [`Role::describe`](jkb_core::roles::Role::describe), so a role and its op classes read in the
    /// same words everywhere.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Read => {
                "Read the knowledge base: tasks, items, namespaces, views, history, designs, \
                 workflows, roles, timelines, work queues, leases, removals, check runs, \
                 sessions' landing gates, staging branches' CI state (and asking the host's CI \
                 poller to read it now), a repository's forge pin, a commit's CI (and watching it \
                 until it finishes), its own run requests and the message board; and bind an \
                 attested agent to its task and its board channel."
            }
            Self::Hook => {
                "Send what every agent's hooks send: notifications, the session registry, and \
                 messages on the queue."
            }
            Self::TaskWrite => {
                "Add tasks and change their text, fields, tags, dependencies, placement and \
                 bindings; record a task's worktree location and its pull request; ingest text; \
                 write investigations."
            }
            Self::TaskStatus => {
                "Set a task's status directly, past its workflow; retire a staging branch that \
                 shares no history with trunk, reopening its unfinished tasks; and record which \
                 staging branches share history with trunk."
            }
            Self::TaskClaim => {
                "Claim, start, take, abandon, decline or release work; choose where a task's work \
                 lands (the operator and coordinators); take and release a repo's land lease; \
                 queue, archive, cancel and drop worktree removals."
            }
            Self::Review => "File and record a review round.",
            Self::CheckRecord => {
                "Record a check run: that a check command ran on a checkout's exact tree, and how \
                 it ended, for the task the role works on."
            }
            Self::Land => {
                "Land a task's branch, or ask jkb to land a reviewed branch on a staging branch, \
                 check whether it may land, record a landing and close tasks merged elsewhere, where \
                 the task's strategy lets the role."
            }
            Self::Workflow => {
                "Fire or observe workflow events, each as the task's strategy allows, and declare \
                 the operator decisions a design touches."
            }
            Self::Design => {
                "Write design documents: create, move, split, edit and stage them and their parts, \
                 apply changes, reply to threads, and record plans, prompts, targets, history flags and sources; \
                 grant a task a record edit of a design, when held to no task; propose a work queue's \
                 order."
            }
            Self::DesignApprove => "Approve a part of a design, when it names this reviewer.",
            Self::Grant => "Hand out and revoke role grants, of the roles it may grant.",
            Self::Attest => {
                "Vouch for which agent made a tool call, and whether an agent may edit files, and \
                 hand a session the results of the run requests it filed, as hook context or posted \
                 to its inbox socket, report how live agents' transcripts grow (their size and \
                 time, never their content), and claim the landings the land runner runs: the dev \
                 container's credential alone."
            }
            Self::BoardPost => {
                "Post to the message board as yourself, only where your binding lets you."
            }
            Self::ExecRequest => {
                "Ask the operator to run one command, and withdraw such a request its own session \
                 no longer needs."
            }
            Self::Admin => {
                "The operator's own: choose and define strategies, for a task or a session's work, \
                 revisit designs approved without the operator, \
                 register the role a session acts as, set a session's landing gate, \
                 edit agent templates, map agent \
                 types, rotate the container credential, rename sessions, send work to running sessions, \
                 switch a session to work autonomously, \
                 reclaim work, break \
                 leases, protect a repository's branches from landings, switch a repository's \
                 landing scan for personal identifiers, declare a repository's land profile, pin a \
                 repository's forge identity, waive reviews, waive failing CI check runs, record \
                 what ran on the host, remove items, move namespaces, compact the \
                 queue and designs, start and resolve design threads, approve selections, retire \
                 and restore designs, accept, reject, pin, unpin and move work-queue \
                 entries, and \
                 approve, decline, refuse, run and finish run requests."
            }
            Self::EditFiles => {
                "Edit files with the harness's editing tools (Edit, MultiEdit, Write, NotebookEdit) outside \
                 the memory store and scratch space: building is an implementer's."
            }
        }
    }
}

/// Which role may run which class of op (D52.4). `Land` is held here by the operator only; a
/// strategy's `lands` toggle extends it per task ([`authorize`]). `Attest` is held by the operator
/// and granted by [`authorize`] to the dev container's credential alone — never to a ticket, or the
/// main session could mint itself a reviewer.
pub static OP_GRANTS: RoleTable<Role, OpPermission> = RoleTable {
    grants: &[
        Grant {
            role: Role::Operator,
            permits: <OpPermission as jkb_rbac::Permission>::ALL,
        },
        Grant {
            role: Role::Coordinator,
            permits: &[
                OpPermission::Read,
                OpPermission::Hook,
                OpPermission::ExecRequest,
                OpPermission::TaskWrite,
                OpPermission::TaskStatus,
                OpPermission::TaskClaim,
                OpPermission::CheckRecord,
                // Not `Review` (round 3): a coordinator drives the work, and one that could file an
                // empty round and record it against the branch it drove satisfied the land gate
                // with no reviewer involved. A round is a reviewer's, or the operator's.
                OpPermission::Workflow,
                OpPermission::Grant,
                OpPermission::Design,
                OpPermission::DesignApprove,
                // A deliberation's opening question and its outcome, as itself: the callee holds it
                // to the plain `post` kind, so it never writes a case, a finding or a judgement.
                OpPermission::BoardPost,
            ],
        },
        Grant {
            role: Role::Designer,
            permits: &[
                OpPermission::Read,
                OpPermission::Hook,
                OpPermission::ExecRequest,
                OpPermission::TaskWrite,
                OpPermission::Workflow,
                // The design is the designer's to write, and a span naming `claude` is a Claude
                // session's to approve (D53.5).
                OpPermission::Design,
                OpPermission::DesignApprove,
            ],
        },
        Grant {
            role: Role::Implementer,
            permits: &[
                OpPermission::Read,
                OpPermission::Hook,
                OpPermission::ExecRequest,
                OpPermission::TaskWrite,
                OpPermission::TaskClaim,
                OpPermission::CheckRecord,
                OpPermission::Workflow,
                // Building is the implementer's alone (with the operator's): the container's hook
                // refuses every other role the harness's file-editing tools.
                OpPermission::EditFiles,
            ],
        },
        Grant {
            role: Role::Reviewer,
            permits: &[
                OpPermission::Read,
                OpPermission::Hook,
                OpPermission::ExecRequest,
                OpPermission::Review,
                // Its own re-run of the check, so the next round may reuse it.
                OpPermission::CheckRecord,
                OpPermission::Workflow,
                OpPermission::DesignApprove,
            ],
        },
        Grant {
            role: Role::SystemicReviewer,
            permits: &[
                OpPermission::Read,
                OpPermission::Hook,
                OpPermission::ExecRequest,
                OpPermission::TaskWrite,
                OpPermission::Workflow,
            ],
        },
        // The three deliberation roles read everything and write one thing: a post on the board,
        // where their binding lets them. Not `task_write` (an advocate could rewrite the question, a
        // judge edit what it judges), not `workflow` (a judge firing `approve_design` would be a judge
        // approving), not `exec_request` (a host question goes back to the coordinator).
        Grant {
            role: Role::Investigator,
            permits: &[
                OpPermission::Read,
                OpPermission::Hook,
                OpPermission::BoardPost,
            ],
        },
        Grant {
            role: Role::Advocate,
            permits: &[
                OpPermission::Read,
                OpPermission::Hook,
                OpPermission::BoardPost,
            ],
        },
        Grant {
            role: Role::Judge,
            permits: &[
                OpPermission::Read,
                OpPermission::Hook,
                OpPermission::BoardPost,
            ],
        },
    ],
};

impl Request {
    /// What this op needs (D52.4). Exhaustive, so a new op must be classed before it compiles.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one arm per op, like `op` and `is_agent_read`
    pub fn permission(&self) -> OpPermission {
        match self {
            // Taking over an ended session's claims is a reclaim (`task.reclaim`'s class): only the
            // operator. Every other prompt ask only reads.
            Self::DesignPrompt { ask } if ask.takes_over() => OpPermission::Admin,
            Self::KbAmbient { .. }
            | Self::KbQuery { .. }
            | Self::KbLs { .. }
            | Self::KbTree { .. }
            | Self::KbCat { .. }
            | Self::KbGrep { .. }
            | Self::KbSearch { .. }
            | Self::TaskReady { .. }
            | Self::TaskShow { .. }
            | Self::TaskSubtasks { .. }
            | Self::TaskWhy { .. }
            | Self::TaskFacts { .. }
            | Self::TaskByBranch { .. }
            | Self::RepoGate { .. }
            | Self::CheckShow { .. }
            | Self::CheckReuse { .. }
            | Self::SessionGateGet { .. }
            | Self::StagingCiState { .. }
            | Self::StagingCiPoll { .. }
            | Self::CiWatch { .. }
            | Self::CiState { .. }
            | Self::RepoForgeShow { .. }
            | Self::TaskReviewFindings { .. }
            | Self::TaskClaims { .. }
            | Self::KbHealth {}
            | Self::TaskStaging { .. }
            | Self::TaskUnplanned { .. }
            | Self::TaskBoard { .. }
            | Self::QueueShow { .. }
            | Self::QueuePrompt { .. }
            | Self::OnboardStatus { .. }
            | Self::ItemShow { .. }
            | Self::KbRelated { .. }
            | Self::KbBlobs { .. }
            | Self::KbBlob { .. }
            | Self::InvRead(_)
            | Self::TaskPrFacts { .. }
            | Self::TaskOpenInRepo { .. }
            | Self::NsList { .. }
            | Self::KbContext { .. }
            | Self::ViewList {}
            | Self::ViewRun { .. }
            | Self::KbHistory { .. }
            | Self::RemovalList { .. }
            | Self::LeaseGet { .. }
            | Self::RoleList { .. }
            | Self::RoleWhoami {}
            | Self::RoleBind { .. }
            | Self::WorkflowShow { .. }
            | Self::WorkflowStrategies {}
            | Self::WorkflowApprovals { .. }
            | Self::WorkflowWaiting {}
            | Self::WorkflowGraph { .. }
            | Self::WorkflowRoles { .. }
            | Self::WorkflowAgents {}
            | Self::WorkflowAgent { .. }
            | Self::DesignList { .. }
            | Self::DesignCat { .. }
            | Self::DesignExport { .. }
            | Self::DesignState { .. }
            | Self::DesignSpans { .. }
            | Self::DesignThreads { .. }
            | Self::DesignPlan { .. }
            | Self::DesignPlans { .. }
            | Self::DesignPrompt { .. }
            | Self::DesignPrompts { .. }
            | Self::DesignPromptOf { .. }
            | Self::TimelineSessions {}
            | Self::TimelineSession { .. }
            | Self::TimelineTask { .. }
            | Self::TimelinePlan { .. }
            | Self::TraceTask { .. }
            | Self::TraceSession { .. }
            | Self::TraceReport { .. }
            | Self::TraceStatus {}
            | Self::SessionSummary { .. }
            | Self::WorkFloor(_)
            // Where a session's "work autonomously" switch stands, as the summary carries it.
            | Self::SessionAutonomy { on: None, .. }
            // Held to the reader's own session by the op ([`crate::exec::reader`]).
            | Self::ExecStatus { .. }
            | Self::ExecList { .. }
            | Self::ExecDescribe { .. }
            | Self::ExecChainStatus { .. }
            | Self::ExecChainList { .. }
            | Self::ExecFollow { .. }
            // The board is read by everyone, and a wait's condition is a read of it; the wait's
            // wake-up is the hook-class queue ops.
            | Self::BoardRead { .. }
            | Self::BoardTopics { .. }
            | Self::BoardCheck { .. }
            // A lexical score over steps every role may already list.
            | Self::TaskSuggestStep { .. } => OpPermission::Read,
            // Held by its callee to the caller's binding, its role's kind and the rounds.
            Self::BoardPost { .. } => OpPermission::BoardPost,
            // Withdrawing is asking's undo: held to the caller's own session by the op.
            Self::ExecRequest(_)
            | Self::ExecWithdraw { .. }
            | Self::ExecChainRequest(_)
            | Self::ExecChainWithdraw { .. } => OpPermission::ExecRequest,
            Self::MqTopicCreate { .. }
            | Self::MqSend { .. }
            | Self::MqGroupCreate { .. }
            | Self::MqPoll { .. }
            | Self::MqAck { .. }
            | Self::MqGroupDelete { .. }
            | Self::MqInspect {}
            | Self::MqTail { .. }
            | Self::NotifyEvent { .. }
            | Self::NotifyOpenSessions {}
            | Self::NotifyGone { .. }
            | Self::SessionStarted { .. }
            | Self::SessionEnded { .. }
            | Self::SessionGone { .. }
            | Self::SessionGoneMany { .. }
            | Self::SessionList { .. }
            | Self::SessionState { .. }
            // Held to the sessions the caller may vouch for, by the op.
            | Self::SessionObserve { .. } => OpPermission::Hook,
            Self::TaskSet {
                status: Some(_), ..
            }
            // It reopens tasks and releases claims of ended sessions: setting statuses past their
            // workflow, which is the coordinator's and the operator's alone.
            | Self::StagingRetire(_)
            // Its unrelated answer files a lane's open work under the retired branches: the same
            // reading `staging.retire` trusts, vouched for by the same roles.
            | Self::StagingHistory(_) => OpPermission::TaskStatus,
            Self::TaskAdd(_)
            | Self::TaskSet { .. }
            | Self::TaskEdit { .. }
            | Self::TaskTag { .. }
            | Self::TaskDepend { .. }
            | Self::TaskUndepend { .. }
            | Self::TaskPlace { .. }
            | Self::TaskMove { .. }
            | Self::TaskMoveMany { .. }
            | Self::TaskUnplace { .. }
            | Self::TaskBind { .. }
            | Self::IngestText(_)
            | Self::InvWrite(_)
            | Self::TaskLocate { .. }
            | Self::TaskPrRecord { .. }
            | Self::TaskPrAbsent { .. } => OpPermission::TaskWrite,
            Self::TaskClaim { .. }
            | Self::TaskRelease { .. }
            // Declining is the counterpart of claiming; only the session it was sent to may (the op checks).
            | Self::TaskDecline { .. }
            | Self::TaskStart(_)
            // Held further by its callee to the operator and coordinators (`land::set_target`).
            | Self::TaskLandTarget { .. }
            | Self::TaskTake(_)
            | Self::TaskAbandon { .. }
            | Self::LeaseTake { .. }
            | Self::LeaseRelease { .. }
            | Self::RemovalAdd { .. }
            | Self::RemovalArchived { .. }
            | Self::RemovalCancel { .. }
            | Self::RemovalCancelTask { .. }
            | Self::RemovalDrop { .. } => OpPermission::TaskClaim,
            Self::TaskReviewFile(_) | Self::TaskReviewRecord(_) => OpPermission::Review,
            // A begin is authorized exactly as the record it stands for; a finish is admitted only
            // to the record credential a begin minted (`authorize`'s first rule), so its class is the
            // record's too.
            Self::CheckRecord(_) | Self::CheckBegin(_) | Self::CheckFinish(_) => {
                OpPermission::CheckRecord
            }
            Self::TaskLand { .. }
            | Self::TaskLandCheck { .. }
            | Self::TaskLanded { .. }
            | Self::TaskCloseMerged { .. }
            // Admitted by `authorize` for the operator or a coordinator session, and then by its
            // callee task by task (`land::admit`): strategy, review, staging-only target.
            | Self::StagingLand(_) => OpPermission::Land,
            Self::WorkflowFire { .. }
            | Self::WorkflowObserve { .. }
            // Add-only: a declaration can only narrow who approves a design.
            | Self::WorkflowDeclare { .. } => OpPermission::Workflow,
            Self::RoleGrant { .. } | Self::RoleRevoke { .. } => OpPermission::Grant,
            Self::DesignCreate { .. }
            | Self::DesignMove { .. }
            | Self::DesignSplit { .. }
            // A reply is any designer's: it is how Claude answers the operator's threads.
            | Self::DesignThreadReply { .. }
            | Self::DesignApply { .. }
            | Self::DesignEdit { .. }
            // Sending a change back is an ordinary text write (D53.5), and so is an undo with no
            // note; a note starts a thread, which is the operator's (below).
            | Self::DesignSendBack { .. }
            | Self::DesignUndoChange { note: None, .. }
            | Self::DesignSpan { .. }
            | Self::DesignStage { .. }
            | Self::DesignPlanCreate { .. }
            | Self::DesignPlanStep { .. }
            // Cutting a sprint in two adds a sprint to the milestone, as `design.plan_step` does,
            // and moves the named tasks with it: the same class.
            | Self::DesignPlanSplitStep { .. }
            | Self::DesignPromptRecord { .. }
            | Self::DesignTarget { .. }
            | Self::DesignHistory { .. }
            // Granting a record edit: any `design` holder may, but its target is shared (below),
            // so only one held to no task — the coordinator's session or the operator — ever does.
            | Self::DesignGrantRecord { .. }
            | Self::QueuePropose { .. }
            | Self::DesignSources { .. } => OpPermission::Design,
            Self::DesignApprove { .. }
            | Self::DesignApproveChange { .. }
            | Self::DesignApproveChanges { .. } => OpPermission::DesignApprove,
            // Handing a session its results reads their messages and holds them for delivery: the
            // harness's job, as attesting is, so a session cannot swallow another's — or its own
            // subagent's — before they are heard.
            Self::AttestMint { .. }
            | Self::AttestPark { .. }
            | Self::AttestRelease { .. }
            | Self::AttestActive { .. }
            | Self::SessionPulse { .. }
            // Answering the hook's file-edit question resolves another call's principal.
            | Self::AttestMayEdit { .. }
            | Self::ExecInboxTake { .. }
            | Self::ExecInboxAck { .. }
            // The forwarder's ops, likewise: a claim returns an inbox token, which only the harness
            // may read back.
            | Self::ExecInboxDue { .. }
            | Self::ExecInboxClaim { .. }
            | Self::ExecInboxReport { .. }
            // The land runner's: it runs outside every agent's sandbox, with the container credential.
            | Self::ExecLandDue { .. }
            | Self::ExecLandClaim { .. } => OpPermission::Attest,
            // Threads are started and resolved by the operator, who alone approves a selection.
            // Requesting changes starts a thread on each change; an undo with a note starts one.
            Self::DesignThreadStart { .. }
            | Self::DesignRequestChanges { .. }
            | Self::DesignUndoChange { note: Some(_), .. }
            | Self::DesignThreadResolve { .. }
            | Self::DesignApproveSelection { .. }
            // Waiving the review gate is the operator's escape hatch, whoever the strategy lets land.
            | Self::TaskReviewWaive { .. }
            | Self::TaskRanOnHost { .. }
            | Self::TaskReclaim { .. }
            | Self::LeaseBreak { .. }
            | Self::ItemRm { .. }
            | Self::NsMv { .. }
            | Self::NsStep { .. }
            | Self::MqCompact { .. }
            | Self::RoleMap { .. }
            | Self::RoleRotateContainer { .. }
            | Self::WorkflowSet { .. }
            | Self::WorkflowDefine { .. }
            // Revisiting a design approved without the operator is the operator's review after the
            // fact (`revisit_design` is the operator's in every strategy).
            | Self::WorkflowRevisit { .. }
            // Which branches no landing may target is the operator's, as the strategy is; so is which
            // landings the host's scanner may refuse.
            | Self::RepoProtect { .. }
            | Self::RepoScrub { .. }
            | Self::RepoLandProfile { .. }
            // So is which forge repository a repo is: it decides where the host's tokens go.
            | Self::RepoForge { .. }
            // A waiver changes a staging branch's CI state, which only the operator's host records.
            | Self::CheckWaive { .. }
            // The packaged templates are read-only to everyone; the copies the coordinators read
            // instead are the operator's, as choosing a strategy is.
            | Self::WorkflowAgentCopy { .. }
            | Self::WorkflowAgentSet { .. }
            // A session's name is what the operator calls it.
            | Self::SessionRename { .. }
            // Sending work to a session puts the operator's instruction into it: the operator's alone.
            | Self::SessionSend(_)
            // A session's strategy is the operator's, as a task's is (`workflow.set`).
            | Self::SessionStrategy { .. }
            // So is switching a session to work autonomously, on or off: no session switches itself
            // or another (checked again in the callee, `autonomy::set`).
            | Self::SessionAutonomy { on: Some(_), .. }
            // So is its landing gate: `ci` weakens the local landing gate, and a coordinator must
            // not weaken its own (checked again in the callee, `session_gate::set`).
            | Self::SessionGateSet { .. }
            // So is a session's role: a session registering its own would grant itself one.
            | Self::SessionRole { .. }
            | Self::DesignCompact { .. }
            // Hiding a design from every role is the operator's call, as deleting an item is.
            | Self::DesignRetire { .. }
            | Self::DesignRestore { .. }
            // Approving, declining and running a run request: never the session that asked.
            | Self::ExecBegin { .. }
            | Self::ExecDecline { .. }
            // A chain's approval covers every step: the operator's alone, as a step's begin is.
            | Self::ExecChainApprove { .. }
            | Self::ExecChainDecline { .. }
            | Self::ExecChainStop { .. }
            | Self::ExecRefuse { .. }
            | Self::ExecFinish { .. }
            | Self::QueueAccept { .. }
            | Self::QueueReject { .. }
            | Self::QueuePin { .. }
            | Self::QueueUnpin { .. }
            | Self::QueueMove { .. }
            | Self::ExecOutput { .. } => OpPermission::Admin,
        }
    }

    /// The task a **design text write** names (`Some(task)`, `Some(None)` for one naming none), or
    /// `None` for every other op. The text writes are `design.edit`, `design.apply`,
    /// `design.create`, `design.split`, `design.move`, `design.undo_change` without a note (a
    /// retraction), and `design.send_back`, which rewrites a change's text as a retraction does; [`authorize`] admits each by the task's phase, the caller's role and the task's
    /// strategy (`admit_design_write`). Staging, plan steps, prompt records, targets, history flags, sources, span
    /// making and thread replies are not text writes, and keep the plain `design` class.
    ///
    /// **Exhaustive, with no wildcard**, like [`Request::permission`]: a new design op does not
    /// compile until somebody classes it.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one arm per op, like `permission`
    pub fn design_text_task(&self) -> Option<Option<&str>> {
        match self {
            Self::DesignCreate { task, .. }
            | Self::DesignApply { task, .. }
            | Self::DesignEdit { task, .. }
            | Self::DesignSplit { task, .. }
            | Self::DesignMove { task, .. }
            | Self::DesignSendBack { task, .. }
            | Self::DesignUndoChange {
                note: None, task, ..
            } => Some(task.as_deref()),
            Self::DesignUndoChange { note: Some(_), .. }
            | Self::KbAmbient { .. }
            | Self::KbQuery { .. }
            | Self::KbLs { .. }
            | Self::KbTree { .. }
            | Self::KbCat { .. }
            | Self::KbGrep { .. }
            | Self::KbSearch { .. }
            | Self::TaskReady { .. }
            | Self::TaskShow { .. }
            | Self::TaskSubtasks { .. }
            | Self::TaskWhy { .. }
            | Self::TaskFacts { .. }
            | Self::TaskByBranch { .. }
            | Self::RepoGate { .. }
            | Self::TaskReviewFindings { .. }
            | Self::TaskClaims { .. }
            | Self::KbHealth { .. }
            | Self::TaskStaging { .. }
            | Self::TaskUnplanned { .. }
            | Self::TaskBoard { .. }
            | Self::OnboardStatus { .. }
            | Self::ItemShow { .. }
            | Self::KbRelated { .. }
            | Self::KbBlobs { .. }
            | Self::KbBlob { .. }
            | Self::InvRead(_)
            | Self::TaskPrFacts { .. }
            | Self::TaskOpenInRepo { .. }
            | Self::NsList { .. }
            | Self::KbContext { .. }
            | Self::ViewList { .. }
            | Self::ViewRun { .. }
            | Self::KbHistory { .. }
            | Self::RemovalList { .. }
            | Self::LeaseGet { .. }
            | Self::RoleList { .. }
            | Self::RoleWhoami { .. }
            | Self::RoleBind { .. }
            | Self::WorkflowShow { .. }
            | Self::WorkflowStrategies { .. }
            | Self::WorkflowApprovals { .. }
            | Self::WorkflowWaiting {}
            | Self::WorkflowDeclare { .. }
            | Self::WorkflowRevisit { .. }
            | Self::WorkflowGraph { .. }
            | Self::WorkflowRoles { .. }
            | Self::WorkflowAgents { .. }
            | Self::WorkflowAgent { .. }
            | Self::DesignList { .. }
            | Self::DesignCat { .. }
            | Self::DesignExport { .. }
            | Self::DesignState { .. }
            | Self::DesignSpans { .. }
            | Self::DesignThreads { .. }
            | Self::DesignPlan { .. }
            | Self::DesignPlans { .. }
            | Self::DesignPrompt { .. }
            | Self::DesignPrompts { .. }
            | Self::DesignPromptOf { .. }
            | Self::TimelineSessions { .. }
            | Self::TimelineSession { .. }
            | Self::TimelineTask { .. }
            | Self::TimelinePlan { .. }
            | Self::TraceTask { .. }
            | Self::TraceSession { .. }
            | Self::TraceReport { .. }
            | Self::TraceStatus {}
            | Self::SessionSummary { .. }
            | Self::WorkFloor(_)
            | Self::ExecStatus { .. }
            | Self::ExecList { .. }
            | Self::ExecDescribe { .. }
            | Self::ExecFollow { .. }
            | Self::ExecRequest(_)
            | Self::ExecWithdraw { .. }
            | Self::ExecChainRequest(_)
            | Self::ExecChainStatus { .. }
            | Self::ExecChainList { .. }
            | Self::ExecChainApprove { .. }
            | Self::ExecChainDecline { .. }
            | Self::ExecChainWithdraw { .. }
            | Self::ExecChainStop { .. }
            | Self::MqTopicCreate { .. }
            | Self::MqSend { .. }
            | Self::MqGroupCreate { .. }
            | Self::MqPoll { .. }
            | Self::MqAck { .. }
            | Self::MqGroupDelete { .. }
            | Self::MqInspect { .. }
            | Self::MqTail { .. }
            | Self::NotifyEvent { .. }
            | Self::NotifyOpenSessions { .. }
            | Self::NotifyGone { .. }
            | Self::SessionStarted { .. }
            | Self::SessionEnded { .. }
            | Self::SessionGone { .. }
            | Self::SessionGoneMany { .. }
            | Self::SessionList { .. }
            | Self::SessionState { .. }
            | Self::SessionObserve { .. }
            | Self::TaskSet { .. }
            | Self::TaskAdd(_)
            | Self::TaskEdit { .. }
            | Self::TaskTag { .. }
            | Self::TaskDepend { .. }
            | Self::TaskUndepend { .. }
            | Self::TaskPlace { .. }
            | Self::TaskMove { .. }
            | Self::TaskMoveMany { .. }
            | Self::TaskSuggestStep { .. }
            | Self::TaskUnplace { .. }
            | Self::TaskBind { .. }
            | Self::IngestText(_)
            | Self::InvWrite(_)
            | Self::TaskLocate { .. }
            | Self::TaskPrRecord { .. }
            | Self::TaskPrAbsent { .. }
            | Self::TaskClaim { .. }
            | Self::TaskRelease { .. }
            | Self::TaskDecline { .. }
            | Self::TaskStart(_)
            | Self::TaskLandTarget { .. }
            | Self::StagingRetire(_)
            | Self::StagingHistory(_)
            | Self::TaskTake(_)
            | Self::TaskAbandon { .. }
            | Self::LeaseTake { .. }
            | Self::LeaseRelease { .. }
            | Self::RemovalAdd { .. }
            | Self::RemovalArchived { .. }
            | Self::RemovalCancel { .. }
            | Self::RemovalCancelTask { .. }
            | Self::RemovalDrop { .. }
            | Self::TaskReviewFile(_)
            | Self::TaskReviewRecord(_)
            | Self::TaskLand { .. }
            | Self::TaskLandCheck { .. }
            | Self::TaskLanded { .. }
            | Self::TaskCloseMerged { .. }
            | Self::WorkflowFire { .. }
            | Self::WorkflowObserve { .. }
            | Self::RoleGrant { .. }
            | Self::RoleRevoke { .. }
            | Self::DesignThreadReply { .. }
            | Self::DesignSpan { .. }
            | Self::DesignStage { .. }
            | Self::DesignPlanCreate { .. }
            | Self::DesignPlanStep { .. }
            | Self::DesignPlanSplitStep { .. }
            | Self::DesignPromptRecord { .. }
            | Self::DesignTarget { .. }
            | Self::DesignHistory { .. }
            | Self::DesignGrantRecord { .. }
            | Self::DesignSources { .. }
            | Self::DesignApprove { .. }
            | Self::DesignApproveChange { .. }
            | Self::DesignApproveChanges { .. }
            | Self::AttestMint { .. }
            | Self::AttestPark { .. }
            | Self::AttestRelease { .. }
            | Self::AttestActive { .. }
            | Self::SessionPulse { .. }
            | Self::AttestMayEdit { .. }
            | Self::ExecInboxTake { .. }
            | Self::ExecInboxAck { .. }
            | Self::ExecInboxDue { .. }
            | Self::ExecInboxClaim { .. }
            | Self::ExecInboxReport { .. }
            | Self::DesignThreadStart { .. }
            | Self::DesignRequestChanges { .. }
            | Self::DesignThreadResolve { .. }
            | Self::DesignApproveSelection { .. }
            | Self::TaskReviewWaive { .. }
            | Self::TaskRanOnHost { .. }
            | Self::TaskReclaim { .. }
            | Self::LeaseBreak { .. }
            | Self::ItemRm { .. }
            | Self::NsMv { .. }
            | Self::NsStep { .. }
            | Self::MqCompact { .. }
            | Self::RoleMap { .. }
            | Self::RoleRotateContainer { .. }
            | Self::WorkflowSet { .. }
            | Self::WorkflowDefine { .. }
            | Self::WorkflowAgentCopy { .. }
            | Self::WorkflowAgentSet { .. }
            | Self::SessionRename { .. }
            | Self::SessionSend(_)
            | Self::SessionStrategy { .. }
            | Self::SessionAutonomy { .. }
            | Self::SessionRole { .. }
            | Self::DesignCompact { .. }
            | Self::DesignRetire { .. }
            | Self::DesignRestore { .. }
            | Self::ExecBegin { .. }
            | Self::ExecDecline { .. }
            | Self::ExecRefuse { .. }
            | Self::ExecFinish { .. }
            | Self::QueueShow { .. }
            | Self::QueuePrompt { .. }
            | Self::QueuePropose { .. }
            | Self::QueueAccept { .. }
            | Self::QueueReject { .. }
            | Self::QueuePin { .. }
            | Self::QueueUnpin { .. }
            | Self::QueueMove { .. }
            | Self::ExecOutput { .. }
            | Self::StagingLand(_)
            | Self::ExecLandDue { .. }
            | Self::ExecLandClaim { .. }
            | Self::RepoProtect { .. }
            | Self::RepoScrub { .. }
            | Self::RepoLandProfile { .. }
            | Self::RepoForge { .. }
            | Self::RepoForgeShow { .. }
            | Self::CheckRecord(_)
            | Self::CheckBegin(_)
            | Self::CheckFinish(_)
            | Self::CheckShow { .. }
            | Self::CheckReuse { .. }
            | Self::SessionGateGet { .. }
            | Self::SessionGateSet { .. }
            | Self::StagingCiState { .. }
            | Self::StagingCiPoll { .. }
            | Self::CiWatch { .. }
            | Self::CiState { .. }
            | Self::CheckWaive { .. }
            | Self::BoardPost { .. }
            | Self::BoardRead { .. }
            | Self::BoardTopics { .. }
            | Self::BoardCheck { .. } => None,
        }
    }

    /// The task field of an op that may name one and that [`crate::LocalBackend`] defaults from the
    /// caller's binding when it names none: a design write — the text writes
    /// ([`Request::design_text_task`]) and span making — and a local check run's begin or record.
    ///
    /// A check run's default fills in only the task the caller is already held to, so it admits no
    /// one the rules did not: an implementer or reviewer still records only for its own task, and
    /// an unbound caller still names one. It exists because an implementer bound by `jkb task
    /// start` that ran `jkb check run` without `--task` had its begin refused, silently, and the
    /// fallback record at the end then met the released ticket of a backgrounded call.
    pub(crate) fn defaulted_task_slot(&mut self) -> Option<&mut Option<String>> {
        match self {
            Self::CheckRecord(report) => Some(&mut report.task),
            Self::CheckBegin(head) => Some(&mut head.task),
            Self::DesignCreate { task, .. }
            | Self::DesignApply { task, .. }
            | Self::DesignEdit { task, .. }
            | Self::DesignSplit { task, .. }
            | Self::DesignMove { task, .. }
            | Self::DesignSpan { task, .. }
            | Self::DesignSendBack { task, .. }
            | Self::DesignUndoChange {
                note: None, task, ..
            } => Some(task),
            _ => None,
        }
    }

    /// What a principal held to one task is held to for this op (D52.4). **Exhaustive, with no
    /// wildcard**, like [`Request::permission`]: a new op must say what it writes before it compiles.
    /// A `_ => None` arm here once admitted every write op nobody had listed — `removal.add` naming
    /// another task's worktree, `lease.take` displacing the merge queue — as unscoped.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one arm per op, like `permission`
    pub fn target(&self) -> Target<'_> {
        match self {
            Self::TaskSet { uid, .. }
            | Self::TaskEdit { uid, .. }
            | Self::TaskTag { uid, .. }
            | Self::TaskDepend { uid, .. }
            | Self::TaskUndepend { uid, .. }
            | Self::TaskPlace { uid, .. }
            | Self::TaskMove { uid, .. }
            | Self::TaskUnplace { uid, .. }
            | Self::TaskBind { uid, .. }
            | Self::TaskClaim { uid, .. }
            | Self::TaskRelease { uid, .. }
            | Self::TaskDecline { uid, .. }
            | Self::TaskLocate { uid, .. }
            | Self::TaskLandTarget { uid, .. }
            | Self::TaskAbandon { uid, .. }
            | Self::TaskLand { uid, .. }
            | Self::TaskLandCheck { uid, .. }
            | Self::TaskLanded { uid, .. }
            | Self::TaskReviewWaive { uid, .. }
            | Self::TaskRanOnHost { uid, .. }
            | Self::ItemRm { uid, .. }
            | Self::TaskPrRecord { uid, .. }
            | Self::TaskPrAbsent { uid, .. }
            | Self::TaskCloseMerged { uid, .. }
            | Self::WorkflowFire { uid, .. }
            | Self::WorkflowObserve { uid }
            | Self::WorkflowDeclare { uid, .. }
            | Self::WorkflowRevisit { uid, .. }
            | Self::WorkflowSet { uid, .. }
            | Self::RoleBind { uid, .. }
            // A cancel held to the task whose checkout `jkb task work` hands back: its callee
            // skips every record naming another (`removals::cancel_task`).
            | Self::RemovalCancelTask { uid, .. } => Target::Task(uid),
            Self::TaskStart(ask) => Target::Task(&ask.uid),
            Self::TaskTake(ask) => Target::Task(&ask.uid),
            // A task topic is its task's: the class check, a first post's binding and a scope all
            // hold for it as for any task write, and the callee then holds a deliberation role to
            // the exact task. Any other kind of topic is no one task's (none exists yet).
            Self::BoardPost { topic, .. } => {
                if jkb_core::message_board::is_task_topic(topic) {
                    Target::Task(topic)
                } else {
                    Target::Shared
                }
            }
            // A new top-level task is where a scope would otherwise stop.
            Self::TaskAdd(ask) => ask.under.as_deref().map_or(Target::Shared, Target::Task),
            // Admitted on the first task; `tasks::move_many` holds a scoped caller to its scope for
            // every one of them, and `tasks::move_under` for the parent.
            Self::TaskMoveMany { uids, .. } => uids
                .first()
                .map_or(Target::Shared, |u| Target::Task(u.as_str())),
            Self::RoleGrant { task, .. } => task.as_deref().map_or(Target::Shared, Target::Task),
            // A run recorded for a task is that task's: a scoped caller names its own, and an
            // attested worker's first record binds it. One naming none is refused to a scoped caller.
            Self::CheckRecord(report) => report
                .task
                .as_deref()
                .map_or(Target::Shared, Target::Task),
            // A begin is the record it stands for: an attested worker's first one binds it.
            Self::CheckBegin(head) => head.task.as_deref().map_or(Target::Shared, Target::Task),
            // A design write that names its task is that task's: scope checks and a first write's
            // binding hold for it as for any task write. One naming none writes what no one task
            // owns.
            Self::DesignCreate { task, .. }
            | Self::DesignMove { task, .. }
            | Self::DesignSplit { task, .. }
            | Self::DesignApply { task, .. }
            | Self::DesignEdit { task, .. }
            | Self::DesignUndoChange { task, .. }
            | Self::DesignSendBack { task, .. }
            | Self::DesignSpan { task, .. } => {
                task.as_deref().map_or(Target::Shared, Target::Task)
            }
            // What no one task owns: a namespace, an item outside the task tree, a repo's land lease,
            // a worktree removal (its path and branch are its own fields, whatever uid it names), and
            // every operator-only op. A removal's `uid` is trusted by `removal.cancel_task` only
            // because `removal.add` stays here: were it a task's op, a worker could record another
            // task's checkout under its own uid and then cancel it. `removal.cancel` names no task,
            // so it cancels any record and stays here too.
            Self::IngestText(_)
            | Self::InvWrite(_)
            | Self::LeaseTake { .. }
            | Self::LeaseRelease { .. }
            | Self::LeaseBreak { .. }
            | Self::RemovalAdd { .. }
            | Self::RemovalArchived { .. }
            | Self::RemovalCancel { .. }
            | Self::RemovalDrop { .. }
            | Self::TaskReclaim { .. }
            | Self::NsMv { .. }
            | Self::NsStep { .. }
            | Self::MqCompact { .. }
            | Self::RoleMap { .. }
            | Self::RoleRotateContainer { .. }
            | Self::WorkflowDefine { .. }
            | Self::WorkflowAgentCopy { .. }
            | Self::WorkflowAgentSet { .. }
            | Self::SessionRename { .. }
            | Self::SessionSend(_)
            | Self::SessionStrategy { .. }
            | Self::SessionAutonomy { .. }
            | Self::SessionGateSet { .. }
            | Self::SessionRole { .. }
            // A design is no one task's, save a write naming its task (above).
            | Self::DesignThreadStart { .. }
            | Self::DesignThreadReply { .. }
            | Self::DesignThreadResolve { .. }
            | Self::DesignApproveSelection { .. }
            | Self::DesignRequestChanges { .. }
            | Self::DesignStage { .. }
            | Self::DesignPlanCreate { .. }
            | Self::DesignPlanStep { .. }
            | Self::DesignPlanSplitStep { .. }
            | Self::DesignPromptRecord { .. }
            | Self::DesignTarget { .. }
            | Self::DesignHistory { .. }
            | Self::DesignSources { .. }
            // A record edit's grant widens what a task's designer may write, so no principal held
            // to a task grants one — to its own task or any other.
            | Self::DesignGrantRecord { .. }
            | Self::DesignCompact { .. }
            | Self::DesignRetire { .. }
            | Self::DesignRestore { .. }
            // The runner's moves are the operator's alone — and a landing's, the land runner's.
            | Self::ExecBegin { .. }
            | Self::ExecChainApprove { .. }
            | Self::ExecChainDecline { .. }
            | Self::ExecChainStop { .. }
            | Self::ExecDecline { .. }
            | Self::ExecRefuse { .. }
            | Self::ExecFinish { .. }
            | Self::QueuePropose { .. }
            | Self::QueueAccept { .. }
            | Self::QueueReject { .. }
            | Self::QueuePin { .. }
            | Self::QueueUnpin { .. }
            | Self::QueueMove { .. }
            | Self::ExecOutput { .. }
            | Self::RepoProtect { .. }
            | Self::RepoScrub { .. }
            | Self::RepoLandProfile { .. }
            | Self::RepoForge { .. }
            | Self::CheckWaive { .. }
            // Admitted to a record credential alone, before any scope is asked (`authorize`); the
            // task it records for was held at its begin.
            | Self::CheckFinish(_)
            // A landing records every task on a branch: no one task's, and refused to a principal
            // held to one (`land::requester`).
            | Self::StagingLand(_)
            // Every unfinished task on a branch: no one task's.
            | Self::StagingRetire(_)
            // A repository's branches: no one task's.
            | Self::StagingHistory(_) => Target::Shared,
            // An approval is held to the reviewer the span names by the engine (`design::approve`),
            // and is how a mapped `reviewer` subagent — attested, so held to one task for shared
            // writes — signs off a span naming `claude` (D53.5). Shared, it could never run.
            Self::DesignApprove { .. }
            | Self::DesignApproveChange { .. }
            | Self::DesignApproveChanges { .. }
            // Held by their own callee: a filing writes only a namespace nobody holds, and becomes
            // a task's round only when recorded; recording holds a scoped caller to its task
            // (`review::record`); revoking holds a grant to what it minted; attesting is the
            // container credential's alone.
            | Self::TaskReviewFile(_)
            | Self::TaskReviewRecord(_)
            | Self::RoleRevoke { .. }
            | Self::AttestMint { .. }
            | Self::AttestPark { .. }
            | Self::AttestRelease { .. }
            | Self::AttestActive { .. }
            | Self::SessionPulse { .. }
            | Self::AttestMayEdit { .. }
            | Self::ExecInboxTake { .. }
            | Self::ExecInboxAck { .. }
            | Self::ExecInboxDue { .. }
            | Self::ExecInboxClaim { .. }
            | Self::ExecInboxReport { .. }
            | Self::ExecLandDue { .. }
            | Self::ExecLandClaim { .. }
            // Reads, and the hooks' own records.
            | Self::KbAmbient { .. }
            | Self::KbQuery { .. }
            | Self::KbLs { .. }
            | Self::KbTree { .. }
            | Self::KbCat { .. }
            | Self::KbGrep { .. }
            | Self::KbSearch { .. }
            | Self::TaskReady { .. }
            | Self::TaskShow { .. }
            | Self::TaskSubtasks { .. }
            | Self::TaskWhy { .. }
            | Self::TaskFacts { .. }
            | Self::TaskByBranch { .. }
            | Self::RepoGate { .. }
            | Self::CheckShow { .. }
            | Self::CheckReuse { .. }
            | Self::SessionGateGet { .. }
            | Self::StagingCiState { .. }
            | Self::StagingCiPoll { .. }
            | Self::CiWatch { .. }
            | Self::CiState { .. }
            | Self::RepoForgeShow { .. }
            | Self::TaskReviewFindings { .. }
            | Self::TaskClaims { .. }
            | Self::KbHealth {}
            | Self::TaskStaging { .. }
            | Self::TaskUnplanned { .. }
            | Self::TaskBoard { .. }
            | Self::QueueShow { .. }
            | Self::QueuePrompt { .. }
            | Self::OnboardStatus { .. }
            | Self::ItemShow { .. }
            | Self::KbRelated { .. }
            | Self::KbBlobs { .. }
            | Self::KbBlob { .. }
            | Self::InvRead(_)
            | Self::TaskPrFacts { .. }
            | Self::TaskOpenInRepo { .. }
            | Self::NsList { .. }
            | Self::KbContext { .. }
            | Self::ViewList {}
            | Self::ViewRun { .. }
            | Self::KbHistory { .. }
            | Self::RemovalList { .. }
            | Self::LeaseGet { .. }
            | Self::RoleList { .. }
            | Self::RoleWhoami {}
            | Self::WorkflowShow { .. }
            | Self::WorkflowStrategies {}
            | Self::WorkflowApprovals { .. }
            | Self::WorkflowWaiting {}
            | Self::WorkflowGraph { .. }
            | Self::WorkflowRoles { .. }
            | Self::WorkflowAgents {}
            | Self::WorkflowAgent { .. }
            | Self::DesignList { .. }
            | Self::DesignCat { .. }
            | Self::DesignExport { .. }
            | Self::DesignState { .. }
            | Self::DesignSpans { .. }
            | Self::DesignThreads { .. }
            | Self::DesignPlan { .. }
            | Self::DesignPlans { .. }
            | Self::DesignPrompt { .. }
            | Self::DesignPrompts { .. }
            | Self::DesignPromptOf { .. }
            | Self::TimelineSessions {}
            | Self::TimelineSession { .. }
            | Self::TimelineTask { .. }
            | Self::TimelinePlan { .. }
            | Self::TraceTask { .. }
            | Self::TraceSession { .. }
            | Self::TraceReport { .. }
            | Self::TraceStatus {}
            | Self::SessionSummary { .. }
            | Self::WorkFloor(_)
            | Self::MqTopicCreate { .. }
            | Self::MqSend { .. }
            | Self::MqGroupCreate { .. }
            | Self::MqPoll { .. }
            | Self::MqAck { .. }
            | Self::MqGroupDelete { .. }
            | Self::MqInspect {}
            | Self::MqTail { .. }
            | Self::NotifyEvent { .. }
            | Self::NotifyOpenSessions {}
            | Self::NotifyGone { .. }
            | Self::SessionStarted { .. }
            | Self::SessionEnded { .. }
            | Self::SessionGone { .. }
            | Self::SessionGoneMany { .. }
            | Self::SessionList { .. }
            | Self::SessionState { .. }
            | Self::SessionObserve { .. }
            // A run request is the asking session's own record, whatever task it is bound to — and a
            // bound worker is exactly who asks. Its callee takes the requester from the principal
            // and holds a reader to its own session.
            | Self::ExecRequest(_)
            | Self::ExecWithdraw { .. }
            | Self::ExecChainRequest(_)
            | Self::ExecChainStatus { .. }
            | Self::ExecChainList { .. }
            | Self::ExecChainWithdraw { .. }
            | Self::ExecStatus { .. }
            | Self::ExecList { .. }
            | Self::ExecDescribe { .. }
            | Self::ExecFollow { .. }
            | Self::BoardRead { .. }
            | Self::BoardTopics { .. }
            | Self::BoardCheck { .. }
            | Self::TaskSuggestStep { .. } => Target::Free,
        }
    }
}

/// What an op writes, as far as a task scope is concerned ([`Request::target`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    /// Nothing a task scope protects, or something its own callee holds to the scope.
    Free,
    /// This one task, by reference.
    Task(&'a str),
    /// State no one task owns — refused to a principal held to one task.
    Shared,
}

/// Whether a principal held to `scope` may put a task in namespace `ns`: only where `scope` itself is
/// placed. A review round's namespace is never one — a scoped caller filing a line into its own
/// older round, or a `!p0` into another task's, was the rest of what D52.4's scope left open.
///
/// # Errors
/// [`ErrorCode::Forbidden`] naming the namespace, or a database error.
pub fn check_destination(conn: &Connection, scope: ItemId, ns: &str) -> Result<(), ApiError> {
    let ns = jkb_core::ns::normalize(ns)?;
    if let Some(round) = jkb_core::reviews::review_namespace_containing(conn, &ns)? {
        return Err(forbidden(format!(
            "a caller held to one task places tasks only where that task is, and never in a review \
             round (`{ns}` is in `{round}`)"
        )));
    }
    let homes = jkb_core::item::namespaces_of(conn, scope)?;
    if homes.contains(&ns) {
        return Ok(());
    }
    Err(forbidden(format!(
        "a caller held to one task places tasks only where that task is ({}), not in `{ns}`",
        if homes.is_empty() {
            "nowhere".to_owned()
        } else {
            homes.join(", ")
        }
    )))
}

// -------------------------------------------------------------------------------------------
// Tickets
// -------------------------------------------------------------------------------------------

/// The prefix that tells a ticket from a grant token.
pub const TICKET_PREFIX: &str = "t_";

/// How long a ticket lives if nothing releases it — the backstop for a Claude Code that crashed
/// before its `PostToolUse`, `SubagentStop` or `SessionEnd` (D52.9). The Bash tool's own maximum.
pub const TICKET_BACKSTOP: Duration = Duration::from_mins(10);

/// The refusal of a ticket that authenticates nothing — released with its tool call, past
/// [`TICKET_BACKSTOP`], or minted by a `jkb serve` that has since restarted. It says what to do and
/// discloses nothing about any ticket, so the daemon gives it for any bearer with the
/// [`TICKET_PREFIX`].
///
/// It names the backstop because that is what a long wait meets: on 2026-12-31 three `jkb staging
/// land` waits stopped at ten minutes with the generic "rotated each time jkb serve starts", while
/// one daemon served throughout, and the restart it pointed to was looked for and never found.
#[must_use]
pub fn dead_ticket() -> String {
    format!(
        "this tool call's attestation ticket is not live (released, expired, or minted by a jkb \
         serve that has since restarted): a ticket lasts until its tool call ends, and at most {} \
         minutes from when it was minted, so a wait longer than that loses it while what it waited \
         for carries on — re-run the command",
        TICKET_BACKSTOP.as_secs() / 60
    )
}

/// What a ticket carries: what the harness reported, and the credential that minted it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    /// The Claude Code session.
    pub session: String,
    /// The subagent, when a subagent made the call.
    pub agent_id: Option<String>,
    /// Its type (the agent definition's `name`), as the harness reported it.
    pub agent_type: Option<String>,
    /// The tool call it was minted for.
    pub tool_use_id: String,
    /// The grant that minted it — the container credential.
    pub minted_by: i64,
    /// The blake3 hex of the command it was minted for, as the hook normalized it — what a parked
    /// ticket is handed back by ([`Tickets::mint`]). `None` from a hook that sends none.
    pub command_digest: Option<String>,
    minted_at: Instant,
    /// Its place in the order the store minted tickets in, set by [`Tickets::mint`]: unique, so two
    /// tickets parked at one instant — the attempts of one tool call — are told apart by it.
    minted_seq: u64,
}

/// The most tickets live at once, daemon-wide. A ticket lives for one tool call, and a session holds
/// one per call in flight, so this is far past real use — it bounds what a credential holder that
/// mints and never releases can pile up (each ticket is otherwise kept until [`TICKET_BACKSTOP`]).
pub const MAX_LIVE_TICKETS: usize = 4096;

/// The most tickets one session holds live at once.
pub const MAX_SESSION_TICKETS: usize = 256;

/// The daemon's live tickets, by token, and the parked ones ([`Tickets::park`]).
#[derive(Debug, Default)]
pub struct Tickets {
    live: Mutex<Live>,
    /// One lock per attested subagent, `(session, agent_id)`, held across a call's admission, its op
    /// and the undo of a binding that op's failure owes ([`Tickets::agent_lock`]).
    agents: Mutex<HashMap<(String, String), AgentLock>>,
}

/// One attested subagent's lock ([`Tickets::agent_lock`]).
pub type AgentLock = Arc<Mutex<()>>;

/// How long a parked ticket waits for its retry ([`Tickets::park`]) — long enough for the operator
/// to reach `/permissions` and approve the denied line. A parked ticket authorizes nothing, so a
/// longer wait keeps only a dead credential around longer.
pub const PARKED_BACKSTOP: Duration = Duration::from_hours(1);

/// The most parked tickets one session holds; parking another evicts that session's oldest.
pub const MAX_SESSION_PARKED: usize = 32;

/// The most parked tickets daemon-wide; parking another evicts the oldest. A park frees a live slot,
/// so without this a credential holder that mints and denies could grow the parked set without end.
pub const MAX_PARKED: usize = MAX_LIVE_TICKETS;

/// The tickets, and the order they expire in. Tickets are minted with a monotonic clock and all live
/// for the same [`TICKET_BACKSTOP`], so mint order **is** expiry order: expiring is popping from the
/// front, never a scan of every ticket on every lookup. The parked set is kept the same way, in park
/// order, for [`PARKED_BACKSTOP`].
///
/// A queue entry is only a claim that its token MAY be due: a token released, parked or rebound since
/// keeps its old entry, so an entry removes its token only when the ticket still carries that
/// entry's instant. Without that check a rebound ticket ([`Tickets::mint`]) would expire at the
/// deadline of the call it was first minted for.
#[derive(Debug, Default)]
struct Live {
    by_token: HashMap<String, Ticket>,
    expiry: std::collections::VecDeque<(Instant, String)>,
    /// Parked tickets, by token, with when they were parked.
    parked: HashMap<String, (Ticket, Instant)>,
    parked_expiry: std::collections::VecDeque<(Instant, String)>,
    /// The last [`Ticket::minted_seq`] handed out.
    minted: u64,
}

impl Live {
    fn expire(&mut self, now: Instant) {
        while let Some((at, _)) = self.expiry.front() {
            if now.saturating_duration_since(*at) < TICKET_BACKSTOP {
                break;
            }
            if let Some((at, token)) = self.expiry.pop_front() {
                if self.by_token.get(&token).is_some_and(|t| t.minted_at == at) {
                    self.by_token.remove(&token);
                }
            }
        }
        while let Some((at, _)) = self.parked_expiry.front() {
            if now.saturating_duration_since(*at) < PARKED_BACKSTOP {
                break;
            }
            if let Some((at, token)) = self.parked_expiry.pop_front() {
                if self.parked.get(&token).is_some_and(|(_, p)| *p == at) {
                    self.parked.remove(&token);
                }
            }
        }
        // A released ticket's queue entry outlives it; drop those once they are most of the queue,
        // so the queue stays proportional to the live set.
        if self.expiry.len() > 2 * self.by_token.len() + 64 {
            let by_token = &self.by_token;
            self.expiry
                .retain(|(at, t)| by_token.get(t).is_some_and(|x| x.minted_at == *at));
        }
        if self.parked_expiry.len() > 2 * self.parked.len() + 64 {
            let parked = &self.parked;
            self.parked_expiry
                .retain(|(at, t)| parked.get(t).is_some_and(|(_, p)| p == at));
        }
    }

    /// Drop the oldest parked ticket: of `session` when given, else daemon-wide.
    fn evict_oldest_parked(&mut self, session: Option<&str>) {
        let oldest = self
            .parked
            .iter()
            .filter(|(_, (t, _))| session.is_none_or(|s| t.session == s))
            .min_by_key(|(_, (t, at))| (*at, t.minted_seq))
            .map(|(token, _)| token.clone());
        if let Some(token) = oldest {
            self.parked.remove(&token);
        }
    }
}

impl Tickets {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Live>, ApiError> {
        self.live
            .lock()
            .map_err(|_| ApiError::with_code(ErrorCode::Internal, "ticket store poisoned"))
    }

    /// The live ticket `token` names. An expired one is dropped on sight; a parked one is not live.
    ///
    /// # Errors
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn get(&self, token: &str) -> Result<Option<Ticket>, ApiError> {
        self.get_at(token, Instant::now())
    }

    fn get_at(&self, token: &str, now: Instant) -> Result<Option<Ticket>, ApiError> {
        let mut live = self.lock()?;
        live.expire(now);
        Ok(live.by_token.get(token).cloned())
    }

    /// Who holds a live ticket now — one entry per (session, agent), a tool call in flight — for
    /// `session.summary`'s agents. Never a token: what it carries is what the ticket says about who
    /// made the call.
    ///
    /// # Errors
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn acting(&self) -> Result<Vec<jkb_core::timeline::LiveAgent>, ApiError> {
        let mut live = self.lock()?;
        live.expire(Instant::now());
        let mut out: Vec<jkb_core::timeline::LiveAgent> = Vec::new();
        for t in live.by_token.values() {
            if out
                .iter()
                .any(|o| o.session == t.session && o.agent_id == t.agent_id)
            {
                continue;
            }
            out.push(jkb_core::timeline::LiveAgent {
                session: t.session.clone(),
                agent_id: t.agent_id.clone(),
                agent_type: t.agent_type.clone(),
                minted_by: t.minted_by,
            });
        }
        Ok(out)
    }

    /// Whether `token` names a live ticket — for a daemon deciding whether a request authenticates.
    #[must_use]
    pub fn contains(&self, token: &str) -> bool {
        self.get(token).ok().flatten().is_some()
    }

    /// The lock of the attested subagent `token` names, if it names one. Held by a call for as long as
    /// it may bind that subagent and undo the binding: a binding is then removed only by the call that
    /// made it, with no other call of the same subagent in flight — undone unconditionally before, a
    /// failed first op could delete the binding a concurrent, successful one had just relied on, and
    /// the worker could bind a second task.
    ///
    /// # Errors
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn agent_lock(&self, token: &str) -> Result<Option<AgentLock>, ApiError> {
        let Some(t) = self.get(token)? else {
            return Ok(None);
        };
        let Some(agent) = t.agent_id else {
            return Ok(None);
        };
        let mut agents = self
            .agents
            .lock()
            .map_err(|_| ApiError::with_code(ErrorCode::Internal, "agent locks poisoned"))?;
        // Bounded like the tickets beside it: once the map outgrows the subagents that hold a live
        // ticket, drop the rest — a subagent whose tickets all expired unreleased holds nothing a
        // lock could serialize. (Lock order: agents, then live; nothing takes them the other way.)
        if agents.len() > 2 * MAX_SESSION_TICKETS {
            let live = self.lock()?;
            agents.retain(|(s, a), lock| {
                Arc::strong_count(lock) > 1
                    || live
                        .by_token
                        .values()
                        .any(|t| &t.session == s && t.agent_id.as_deref() == Some(a))
            });
        }
        Ok(Some(Arc::clone(
            agents.entry((t.session, agent)).or_default(),
        )))
    }

    #[cfg(test)]
    fn agent_locks(&self) -> usize {
        self.agents.lock().map_or(0, |a| a.len())
    }

    /// Mint `t`, live from `t.minted_at`. A ticket parked for the same session, agent, agent type and
    /// command digest is handed back instead of a fresh one, rebound to `t`'s tool call: the retry of
    /// a denied line then carries the very text the operator granted. Only a parked ticket is ever
    /// reused, so two identical calls in flight each hold their own; and a ticket with no digest
    /// (an older hook) never matches one.
    fn mint(&self, t: Ticket) -> Result<String, ApiError> {
        let now = t.minted_at;
        let mut live = self.lock()?;
        live.expire(now);
        let busy = |why: String| ApiError::with_code(ErrorCode::Busy, why);
        if live.by_token.len() >= MAX_LIVE_TICKETS {
            return Err(busy(format!(
                "{MAX_LIVE_TICKETS} attestation tickets are live — something mints them without \
                 releasing them"
            )));
        }
        let held = live
            .by_token
            .values()
            .filter(|x| x.session == t.session)
            .count();
        if held >= MAX_SESSION_TICKETS {
            return Err(busy(format!(
                "session `{}` holds {MAX_SESSION_TICKETS} live attestation tickets — its tool calls \
                 are not releasing them",
                t.session
            )));
        }
        // The most recently parked match: the line the operator most likely just granted. A denial
        // parks every ticket of its tool call at one instant — one per attempt, when the hook's mint
        // was retried after an attempt that minted went unanswered — and of those the one minted
        // last, which is the one the hook received and put on the line; a `HashMap`'s order would
        // pick any of them, and hand the retry a token other than the one the operator granted.
        let parked = t.command_digest.as_ref().and_then(|digest| {
            live.parked
                .iter()
                .filter(|(_, (p, _))| {
                    p.session == t.session
                        && p.agent_id == t.agent_id
                        && p.agent_type == t.agent_type
                        && p.command_digest.as_ref() == Some(digest)
                })
                .max_by_key(|(_, (p, at))| (*at, p.minted_seq))
                .map(|(token, _)| token.clone())
        });
        let token = match parked {
            Some(token) => {
                live.parked.remove(&token);
                token
            }
            None => format!(
                "{TICKET_PREFIX}{}",
                roles::fresh_token().map_err(ApiError::from)?
            ),
        };
        live.minted += 1;
        let t = Ticket {
            minted_seq: live.minted,
            ..t
        };
        live.expiry.push_back((now, token.clone()));
        live.by_token.insert(token.clone(), t);
        Ok(token)
    }

    /// Park the live ticket of `session`'s tool call `tool_use_id`: the harness denied that call, so
    /// it will never be presented, but its retry should carry the same text ([`Tickets::mint`]). A
    /// parked ticket authenticates nothing — the denial quoted its token into the model's transcript,
    /// and live it would have stayed usable until [`TICKET_BACKSTOP`]. Returns how many were parked.
    ///
    /// # Errors
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn park(&self, session: &str, tool_use_id: &str) -> Result<usize, ApiError> {
        self.park_at(session, tool_use_id, Instant::now())
    }

    fn park_at(&self, session: &str, tool_use_id: &str, now: Instant) -> Result<usize, ApiError> {
        let mut live = self.lock()?;
        live.expire(now);
        let tokens: Vec<String> = live
            .by_token
            .iter()
            .filter(|(_, t)| t.session == session && t.tool_use_id == tool_use_id)
            .map(|(token, _)| token.clone())
            .collect();
        for token in &tokens {
            let Some(ticket) = live.by_token.remove(token) else {
                continue;
            };
            while live
                .parked
                .values()
                .filter(|(p, _)| p.session == session)
                .count()
                >= MAX_SESSION_PARKED
            {
                live.evict_oldest_parked(Some(session));
            }
            while live.parked.len() >= MAX_PARKED {
                live.evict_oldest_parked(None);
            }
            live.parked_expiry.push_back((now, token.clone()));
            live.parked.insert(token.clone(), (ticket, now));
        }
        Ok(tokens.len())
    }

    /// Release tickets, live or parked: the one for `tool_use_id` when given; else every ticket of
    /// `agent_id` in `session` when given; else every ticket of `session`. Returns how many.
    ///
    /// # Errors
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn release(
        &self,
        session: &str,
        agent_id: Option<&str>,
        tool_use_id: Option<&str>,
    ) -> Result<usize, ApiError> {
        let hit = |t: &Ticket| {
            t.session == session
                && match (tool_use_id, agent_id) {
                    (Some(tool), _) => t.tool_use_id == tool,
                    (None, Some(agent)) => t.agent_id.as_deref() == Some(agent),
                    (None, None) => true,
                }
        };
        let mut live = self.lock()?;
        let before = live.by_token.len() + live.parked.len();
        live.by_token.retain(|_, t| !hit(t));
        live.parked.retain(|_, (t, _)| !hit(t));
        let released = before - live.by_token.len() - live.parked.len();
        drop(live);
        // A subagent that stopped, or a session that ended, needs no lock any more.
        if tool_use_id.is_none() {
            if let Ok(mut agents) = self.agents.lock() {
                agents.retain(|(s, a), _| !(s == session && agent_id.is_none_or(|want| want == a)));
            }
        }
        Ok(released)
    }
}

// -------------------------------------------------------------------------------------------
// Record credentials
// -------------------------------------------------------------------------------------------

/// The prefix that tells a check run's finish key (`c_<run id>_<secret>`,
/// [`jkb_core::check_run::allocate`]) from a ticket or a grant token.
pub const CHECK_RECORD_PREFIX: &str = jkb_core::check_run::FINISH_KEY_PREFIX;

/// The refusal of a finish key that fills nothing — spent, past its day, or not a row's — which says
/// what to do and discloses nothing about any row.
pub const DEAD_FINISH_KEY: &str = "this check run's finish key is spent, expired or wrong; a run \
                                   that could not post its result drops it for jkb serve to \
                                   collect (jkb check show <commit>)";

// -------------------------------------------------------------------------------------------
// Watch credentials
// -------------------------------------------------------------------------------------------

/// The prefix that tells a CI watch credential from a ticket, a record credential or a grant token.
pub const CI_WATCH_PREFIX: &str = "w_";

/// How long a watch credential outlives its watch's episode.
pub const CI_WATCH_GRACE: Duration = Duration::from_mins(5);

/// How long a watch credential outlives the read that saw its watch closed (or gone): every
/// `jkb ci wait` sharing the token gets its one last read after the close inside it.
pub const CI_SPEND_GRACE: Duration = Duration::from_mins(1);

/// A watch credential reserved for a `ci.watch` before its watch is opened
/// ([`WatchCredentials::reserve`]): then [`WatchCredentials::confirm`]ed once the watch opened, or
/// [`WatchCredentials::cancel`]led when it was refused.
#[derive(Debug, PartialEq, Eq)]
pub struct Reservation {
    /// The token.
    pub token: String,
    /// Whether it was minted for this reservation (`false`: the holder's existing token for the
    /// watch, which a cancel keeps).
    pub fresh: bool,
}

/// The most watch credentials one principal holds at once.
pub const MAX_PRINCIPAL_WATCH_CREDENTIALS: usize = 4;

/// The most watch credentials daemon-wide.
pub const MAX_WATCH_CREDENTIALS: usize = 256;

/// A CI watch credential (`w_…`): what `ci.watch` answers, so `jkb ci wait` keeps reading its
/// commit's CI after the harness ticket it asked under is released. It authorizes `ci.state` for its
/// own `(repo, commit)` and nothing else ([`hold_watch_credential`]); it is bound to the principal
/// that minted it — valid only while that principal's grant stands, and released with the session's
/// tickets at `SubagentStop` and `SessionEnd`; and it dies [`CI_WATCH_GRACE`] after its watch's
/// episode ends, or [`CI_SPEND_GRACE`] after a read through it saw its watch closed, whichever is
/// sooner. Reading through it is a pure read: it never extends a watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchCredential {
    /// The minting principal's label.
    pub principal_label: String,
    /// The grant behind the minting principal — a ticket's minter, or the role grant itself; `None`
    /// for the operator. The credential stops resolving once it is revoked.
    pub minted_by: Option<i64>,
    /// The Claude Code session, for a ticket-born principal: released with it at `SessionEnd`.
    pub session: Option<String>,
    /// The subagent, for a ticket-born principal: released with it at `SubagentStop`.
    pub agent_id: Option<String>,
    /// The repo key it reads.
    pub repo: String,
    /// The commit it reads, lower case.
    pub commit: String,
    deadline: Instant,
}

impl WatchCredential {
    /// Whether it reads `repo`'s `commit`. Its repo is the registered key `ci.watch` resolved, and
    /// [`jkb_core::protected::resolve_repo`] matches a spelling to that key ignoring ASCII case — so
    /// the spellings admitted here are exactly those `ci.state` resolves to the same key.
    #[must_use]
    pub fn reads(&self, repo: &str, commit: &str) -> bool {
        self.repo.eq_ignore_ascii_case(repo) && self.commit.eq_ignore_ascii_case(commit)
    }

    fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    /// The identity one credential is kept per: the principal and the watch.
    fn same_holder_and_watch(&self, other: &Self) -> bool {
        self.principal_label == other.principal_label
            && self.minted_by == other.minted_by
            && self.session == other.session
            && self.agent_id == other.agent_id
            && self.repo == other.repo
            && self.commit == other.commit
    }
}

/// The daemon's live watch credentials — in memory only, like [`Tickets`]: a
/// restart loses them, and `jkb ci wait` then stops with "unknown".
#[derive(Debug, Default)]
pub struct WatchCredentials {
    by_token: Mutex<HashMap<String, WatchCredential>>,
}

impl WatchCredentials {
    fn lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<String, WatchCredential>>, ApiError> {
        self.by_token
            .lock()
            .map_err(|_| ApiError::with_code(ErrorCode::Internal, "watch credentials poisoned"))
    }

    /// Reserve the credential `principal` reads `repo`'s `commit` through, **before** the watch is
    /// opened and its settle cleared, under one lock with the caps: the one it already holds for
    /// this watch when there is one (`fresh: false`, its deadline unchanged), else a fresh one with
    /// an unconfirmed deadline of [`CI_WATCH_GRACE`], which counts against the caps at once — so two
    /// concurrent `ci.watch` calls cannot both pass a cap and one then be refused after its watch
    /// opened. A credential is freed only by its own deadline or its holder's release, never to make
    /// room: at a cap, the reservation is refused, saying when the soonest credential frees.
    ///
    /// # Errors
    /// [`ErrorCode::Forbidden`] for a credential, which mints none; [`ErrorCode::Busy`] past
    /// [`MAX_PRINCIPAL_WATCH_CREDENTIALS`] for the principal or [`MAX_WATCH_CREDENTIALS`] in all —
    /// refused, never by evicting another; [`ErrorCode::Internal`] for a poisoned store or no
    /// randomness.
    pub fn reserve(
        &self,
        principal: &Principal,
        repo: &str,
        commit: &str,
    ) -> Result<Reservation, ApiError> {
        self.reserve_at(principal, repo, commit, Instant::now())
    }

    pub(crate) fn reserve_at(
        &self,
        principal: &Principal,
        repo: &str,
        commit: &str,
        now: Instant,
    ) -> Result<Reservation, ApiError> {
        let entry = Self::entry_for(principal, repo, commit, now)?;
        let mut map = self.lock()?;
        if let Some(token) = Self::room(&mut map, &entry, now)? {
            return Ok(Reservation {
                token,
                fresh: false,
            });
        }
        let token = format!(
            "{CI_WATCH_PREFIX}{}",
            roles::fresh_token().map_err(ApiError::from)?
        );
        map.insert(token.clone(), entry);
        Ok(Reservation { token, fresh: true })
    }

    /// The reserved credential's watch opened, with `remaining` left of its episode: its deadline
    /// is that episode's end plus [`CI_WATCH_GRACE`].
    ///
    /// # Errors
    /// [`ErrorCode::Unauthorized`] when it was released meanwhile (its session ended);
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn confirm(&self, reservation: &Reservation, remaining: Duration) -> Result<(), ApiError> {
        self.confirm_at(reservation, remaining, Instant::now())
    }

    pub(crate) fn confirm_at(
        &self,
        reservation: &Reservation,
        remaining: Duration,
        now: Instant,
    ) -> Result<(), ApiError> {
        let mut map = self.lock()?;
        match map.get_mut(&reservation.token) {
            Some(held) => {
                held.deadline = now + remaining + CI_WATCH_GRACE;
                Ok(())
            }
            None => Err(ApiError::with_code(
                ErrorCode::Unauthorized,
                "the CI watch credential was released while its watch opened",
            )),
        }
    }

    /// The reserved credential's watch was refused: a fresh one is dropped, and a holder's existing
    /// one is kept as it was.
    ///
    /// # Errors
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn cancel(&self, reservation: Reservation) -> Result<(), ApiError> {
        let Reservation { token, fresh } = reservation;
        if fresh {
            self.lock()?.remove(&token);
        }
        Ok(())
    }

    /// A fresh entry for `principal` on `repo`'s `commit`, with the unconfirmed deadline a
    /// reservation holds until its watch opens: [`CI_WATCH_GRACE`] from `now`.
    fn entry_for(
        principal: &Principal,
        repo: &str,
        commit: &str,
        now: Instant,
    ) -> Result<WatchCredential, ApiError> {
        let (minted_by, session, agent_id) = match &principal.kind {
            PrincipalKind::Operator => (None, None, None),
            PrincipalKind::Grant(g) => (Some(g.id), None, None),
            PrincipalKind::Ticket(t) => (
                Some(t.minted_by),
                Some(t.session.clone()),
                t.agent_id.clone(),
            ),
            PrincipalKind::CheckRecord(_) | PrincipalKind::CiWatch(_) => {
                return Err(forbidden("a credential mints no watch credential"));
            }
        };
        Ok(WatchCredential {
            principal_label: principal.label.clone(),
            minted_by,
            session,
            agent_id,
            repo: repo.to_owned(),
            commit: commit.to_ascii_lowercase(),
            deadline: now + CI_WATCH_GRACE,
        })
    }

    /// The token `entry`'s holder already has for its watch, or room for a new one (`Ok(None)`);
    /// at a cap it is refused, never by freeing a live credential. Only entries past their own
    /// deadline are dropped, and nothing else is asked.
    fn room(
        map: &mut HashMap<String, WatchCredential>,
        entry: &WatchCredential,
        now: Instant,
    ) -> Result<Option<String>, ApiError> {
        map.retain(|_, e| !e.expired(now));
        if let Some((token, _)) = map.iter().find(|(_, e)| e.same_holder_and_watch(entry)) {
            return Ok(Some(token.clone()));
        }
        let mine = |e: &&WatchCredential| e.principal_label == entry.principal_label;
        // How long until the soonest of `entries` frees, rounded up to a whole second.
        let soonest = |entries: &mut dyn Iterator<Item = &WatchCredential>| {
            let left = entries
                .map(|e| e.deadline.saturating_duration_since(now))
                .min()
                .unwrap_or_default();
            in_words(left)
        };
        let busy = |why: String| ApiError::with_code(ErrorCode::Busy, why);
        if map.len() >= MAX_WATCH_CREDENTIALS {
            return Err(busy(format!(
                "{MAX_WATCH_CREDENTIALS} CI watch credentials are live: the soonest frees in {}",
                soonest(&mut map.values())
            )));
        }
        if map.values().filter(mine).count() >= MAX_PRINCIPAL_WATCH_CREDENTIALS {
            return Err(busy(format!(
                "{} holds {MAX_PRINCIPAL_WATCH_CREDENTIALS} CI watch credentials: the soonest frees \
                 in {} (each frees a minute after a wait reads its watch closed, else 5 minutes \
                 after its episode ends)",
                entry.principal_label,
                soonest(&mut map.values().filter(mine))
            )));
        }
        Ok(None)
    }

    /// Spend `token`: its watch has closed (or is gone). Its deadline is shortened to
    /// [`CI_SPEND_GRACE`] from now, never removed at once, so every waiter sharing the token gets
    /// its last read; a re-watch inside the grace confirms it to the new episode's end.
    ///
    /// # Errors
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn spend(&self, token: &str) -> Result<(), ApiError> {
        self.spend_at(token, Instant::now())
    }

    pub(crate) fn spend_at(&self, token: &str, now: Instant) -> Result<(), ApiError> {
        if let Some(e) = self.lock()?.get_mut(token) {
            e.deadline = e.deadline.min(now + CI_SPEND_GRACE);
        }
        Ok(())
    }

    /// The live credential `token` names. An expired one is dropped on sight.
    ///
    /// # Errors
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn get(&self, token: &str) -> Result<Option<WatchCredential>, ApiError> {
        self.get_at(token, Instant::now())
    }

    pub(crate) fn get_at(
        &self,
        token: &str,
        now: Instant,
    ) -> Result<Option<WatchCredential>, ApiError> {
        let mut map = self.lock()?;
        if map.get(token).is_some_and(|e| e.expired(now)) {
            map.remove(token);
        }
        Ok(map.get(token).cloned())
    }

    /// Whether `token` names a live credential — for a daemon deciding whether a request
    /// authenticates.
    #[must_use]
    pub fn contains(&self, token: &str) -> bool {
        self.get(token).ok().flatten().is_some()
    }

    /// Drop the credentials a ticket-born principal of `session` minted: `agent_id`'s when given,
    /// else every one of the session's — what `SubagentStop` and `SessionEnd` release with the
    /// tickets. Returns how many.
    ///
    /// # Errors
    /// [`ErrorCode::Internal`] for a poisoned store.
    pub fn release(&self, session: &str, agent_id: Option<&str>) -> Result<usize, ApiError> {
        let mut map = self.lock()?;
        let before = map.len();
        map.retain(|_, e| {
            !(e.session.as_deref() == Some(session)
                && agent_id.is_none_or(|a| e.agent_id.as_deref() == Some(a)))
        });
        Ok(before - map.len())
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lock().map_or(0, |m| m.len())
    }
}

/// `d`, rounded up to a whole second, as a cap's refusal says it: seconds below 2 min, whole
/// minutes (rounded up) below 2 h, else hours and minutes.
fn in_words(d: Duration) -> String {
    let secs = d.as_secs() + u64::from(d.subsec_nanos() > 0);
    if secs < 120 {
        return format!("{secs} s");
    }
    let mins = secs.div_ceil(60);
    if mins < 120 {
        format!("{mins} min")
    } else {
        format!("{} h {} min", mins / 60, mins % 60)
    }
}

/// A backend's shared watch-credential store, for the daemon to hand every per-request backend.
pub type SharedWatchCredentials = Arc<WatchCredentials>;

// -------------------------------------------------------------------------------------------
// Principals
// -------------------------------------------------------------------------------------------

/// Who a backend serves: the operator, or the holder of a token it resolves per call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Caller {
    /// The operator: the host CLI's own process, or the daemon's root token.
    #[default]
    Operator,
    /// A grant token or a harness ticket, resolved on every call.
    Token(String),
}

/// What kind of principal it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrincipalKind {
    /// The operator.
    Operator,
    /// A grant's holder.
    Grant(GrantRow),
    /// A harness-attested tool call.
    Ticket(Ticket),
    /// A check run's finish key: it holds no roles, and fills the one allocated row whose id it
    /// names ([`hold_record_credential`]); the row already holds who began it.
    CheckRecord(i64),
    /// A CI watch credential: it holds no roles, and reads `ci.state` of its own `(repo, commit)`
    /// alone ([`hold_watch_credential`]).
    CiWatch(Box<WatchCredential>),
}

/// A resolved caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// The roles it holds. Empty for an attested subagent whose type the operator mapped to none.
    pub roles: Vec<Role>,
    /// The one task it may write, if it is scoped. An attested subagent with no binding yet is bound
    /// by its first task-targeted write.
    pub scope: Option<ItemId>,
    /// How it is recorded: `operator`, `grant:<id>`, `<agent_type>@<agent_id>`, `session:<id>`.
    pub label: String,
    /// What kind.
    pub kind: PrincipalKind,
}

impl Principal {
    /// The operator.
    #[must_use]
    pub fn operator() -> Self {
        Self {
            roles: vec![Role::Operator],
            scope: None,
            label: "operator".to_owned(),
            kind: PrincipalKind::Operator,
        }
    }

    /// The operator?
    #[must_use]
    pub fn is_operator(&self) -> bool {
        self.roles.contains(&Role::Operator)
    }

    /// As a workflow actor.
    #[must_use]
    pub fn actor(&self) -> Actor {
        Actor {
            roles: self.roles.clone(),
            principal: self.label.clone(),
            session: self.grant_session().map(str::to_owned),
        }
    }

    /// The session whose strategy (its grant) may widen this call's permissions
    /// ([`jkb_core::workflow::store::current_for`]): a harness ticket's session, only when the
    /// session's MAIN agent makes the call and no grant scope holds it to one task. `None` for a
    /// subagent (its role is its own), a grant token and the container credential (which name no
    /// session), and the operator (who may do everything already).
    #[must_use]
    pub fn grant_session(&self) -> Option<&str> {
        match &self.kind {
            PrincipalKind::Ticket(t) if t.agent_id.is_none() && self.scope.is_none() => {
                Some(t.session.as_str())
            }
            PrincipalKind::Ticket(_)
            | PrincipalKind::Operator
            | PrincipalKind::Grant(_)
            | PrincipalKind::CheckRecord(_)
            | PrincipalKind::CiWatch(_) => None,
        }
    }

    /// The Claude Code session this call was made in, when a harness ticket vouches for it (the main
    /// agent's or a subagent's call); `None` for the operator and a grant token.
    #[must_use]
    pub fn session(&self) -> Option<&str> {
        match &self.kind {
            PrincipalKind::Ticket(t) => Some(t.session.as_str()),
            PrincipalKind::Operator
            | PrincipalKind::Grant(_)
            | PrincipalKind::CheckRecord(_)
            | PrincipalKind::CiWatch(_) => None,
        }
    }

    /// The owner a claim made through this call is held to: its ticket's Claude session, and the
    /// subagent when a subagent made the call ([`jkb_types::AgentId::ClaudeSession`]). `None` when no
    /// ticket vouches for the call (the operator, a grant token), whose owner stays the caller's to
    /// name.
    ///
    /// # Errors
    /// [`ErrorCode::Invalid`] for a ticket whose ids could not be stored as an owner that reads back
    /// as itself (a session id of only digits).
    pub fn claim_owner(&self) -> Result<Option<jkb_types::AgentId>, ApiError> {
        let PrincipalKind::Ticket(t) = &self.kind else {
            return Ok(None);
        };
        jkb_types::AgentId::claude_session(&t.session, t.agent_id.as_deref())
            .map(Some)
            .ok_or_else(|| {
                invalid(format!(
                    "this call's session {:?} cannot own a claim: its id would not read back as itself",
                    t.session
                ))
            })
    }

    /// Hold the owner a claim op writes (`task.claim`, `task.release`, the claim `task.take` and
    /// `task.start` take) to this call's ticket: a ticketed call's claims are its session's, whatever
    /// the caller sent, so an `owner` naming anything else is refused ([`Principal::claim_owner`]).
    ///
    /// `worktree` admits, besides, the one other owner a ticketed call writes and frees (`task.take`,
    /// `task.start`, `task.release`): the `session:<pid>@<opener>:<worktree>` claim `jkb task work`
    /// takes, whose worktree is how land, abandon and a resume find the work — and only when its
    /// opener is **this ticket's session**. One naming another session would be shown as that
    /// session's, and one naming none as no one's, so both are refused. A subagent's
    /// `CLAUDE_CODE_SESSION_ID` is its parent's (measured: a reviewer subagent's was its
    /// coordinator's session, its ticket bound under it), so a subagent's `jkb task work` records the
    /// ticket's session as its opener.
    ///
    /// # Errors
    /// [`ErrorCode::Forbidden`] for any other owner; [`Principal::claim_owner`]'s error.
    pub fn check_claim_owner(&self, owner: &str, worktree: bool) -> Result<(), ApiError> {
        let Some(mine) = self.claim_owner()? else {
            return Ok(());
        };
        if owner == mine.as_str() {
            return Ok(());
        }
        let parsed = jkb_types::AgentId::parse(owner);
        if worktree && parsed.worktree().is_some() && parsed.opened_by() == mine.claude_session_id()
        {
            return Ok(());
        }
        Err(forbidden(format!(
            "a claim made through an attested call is owned by its Claude session, `{mine}` — not \
             `{owner}`; leave out `--owner`, or pass that one"
        )))
    }

    /// Hold the claim a `task.start` keeps (it records a location under it and takes nothing) to this
    /// call's ticket: an owner [`Principal::check_claim_owner`] admits with `worktree`, or one of the
    /// ticket's own Claude session — its main agent's or any of its agents' (`claude-session:<s>[:<a>]`),
    /// as a swarm's implementer records its branch under its coordinator's claim. Without it a ticketed
    /// call could record a location under any claim on a task it may write. A call no ticket vouches
    /// for (the operator, a grant token) keeps whatever it read, as before.
    ///
    /// # Errors
    /// [`ErrorCode::Forbidden`] for any other holder; [`Principal::claim_owner`]'s error.
    pub fn check_kept_holder(&self, holder: &str) -> Result<(), ApiError> {
        let Some(mine) = self.claim_owner()? else {
            return Ok(());
        };
        if self.check_claim_owner(holder, true).is_ok() {
            return Ok(());
        }
        let theirs = jkb_types::AgentId::parse(holder);
        if theirs.claude_session_id().is_some()
            && theirs.claude_session_id() == mine.claude_session_id()
        {
            return Ok(());
        }
        Err(forbidden(format!(
            "`{holder}` holds this task, and it is not this call's Claude session (`{mine}`): a \
             task.start through an attested call keeps only its own session's claim"
        )))
    }

    /// The attested subagent this is, if it is one: `(session, agent_id)`.
    pub(crate) fn attested_agent(&self) -> Option<(&str, &str)> {
        match &self.kind {
            PrincipalKind::Ticket(t) => t.agent_id.as_deref().map(|a| (t.session.as_str(), a)),
            _ => None,
        }
    }
}

fn unauthorized(why: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Unauthorized, why)
}

fn forbidden(why: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Forbidden, why)
}

fn invalid(why: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Invalid, why)
}

/// Resolve `caller`. A token that names no live grant, ticket or record credential is
/// `Unauthorized`.
///
/// # Errors
/// [`ErrorCode::Unauthorized`] for an unknown, revoked, spent or expired token; a database error.
pub fn resolve(
    conn: &Connection,
    caller: &Caller,
    tickets: Option<&Tickets>,
    watches: Option<&WatchCredentials>,
) -> Result<Principal, ApiError> {
    let token = match caller {
        Caller::Operator => return Ok(Principal::operator()),
        Caller::Token(t) => t,
    };
    if token.starts_with(CI_WATCH_PREFIX) {
        let entry = watches
            .map(|w| w.get(token))
            .transpose()?
            .flatten()
            .ok_or_else(|| {
                unauthorized(
                    "this CI watch credential is not live (expired, released with its session, or \
                     minted by a jkb serve that has since restarted) — run `jkb ci wait` again",
                )
            })?;
        if let Some(id) = entry.minted_by {
            roles::get(conn, id)?
                .filter(|g| g.revoked_at.is_none())
                .ok_or_else(|| {
                    unauthorized("the grant this CI watch credential was minted under is revoked")
                })?;
        }
        return Ok(Principal {
            roles: Vec::new(),
            scope: None,
            label: format!("ci-watch:{}", entry.principal_label),
            kind: PrincipalKind::CiWatch(Box::new(entry)),
        });
    }
    if token.starts_with(CHECK_RECORD_PREFIX) {
        let dead = || unauthorized(DEAD_FINISH_KEY);
        let run_id = jkb_core::check_run::parse_finish_key(token).ok_or_else(dead)?;
        if !jkb_core::check_run::finish_key_live(conn, run_id, &roles::token_hash(token))? {
            return Err(dead());
        }
        return Ok(Principal {
            roles: Vec::new(),
            scope: None,
            label: format!("check-record:#{run_id}"),
            kind: PrincipalKind::CheckRecord(run_id),
        });
    }
    if token.starts_with(TICKET_PREFIX) {
        let ticket = tickets
            .map(|t| t.get(token))
            .transpose()?
            .flatten()
            .ok_or_else(|| unauthorized(dead_ticket()))?;
        let minter = roles::get(conn, ticket.minted_by)?
            .filter(|g| g.revoked_at.is_none())
            .ok_or_else(|| unauthorized("the credential that minted this ticket was revoked"))?;
        return ticket_principal(conn, &minter, ticket);
    }
    let grant = roles::resolve(conn, token)?
        .ok_or_else(|| unauthorized("an unknown or revoked jkb role token"))?;
    Ok(Principal {
        roles: vec![grant.role],
        scope: grant.scope,
        label: format!("grant:{}", grant.id),
        kind: PrincipalKind::Grant(grant),
    })
}

/// The principal a harness ticket minted by `minter` resolves to — the one resolution
/// [`resolve`] and [`may_edit`] share, so the hook's question is answered as the call would be.
fn ticket_principal(
    conn: &Connection,
    minter: &GrantRow,
    ticket: Ticket,
) -> Result<Principal, ApiError> {
    Ok(match &ticket.agent_id {
        None => Principal {
            roles: vec![session_role(conn, &ticket.session, minter.role)?],
            scope: minter.scope,
            label: format!("session:{}", ticket.session),
            kind: PrincipalKind::Ticket(ticket),
        },
        Some(agent) => {
            let role = match ticket.agent_type.as_deref() {
                Some(t) => roles::role_for_agent_type(conn, t)?,
                None => None,
            };
            // A mapped role never exceeds the credential that minted the ticket: the operator's
            // map cannot make a container subagent an operator. `roles::map_agent_type` refuses
            // such a mapping; this filter covers a row written before it did.
            let role = role.filter(|r| *r != Role::Operator);
            Principal {
                roles: role.into_iter().collect(),
                scope: roles::agent_binding(conn, &ticket.session, agent)?,
                label: format!(
                    "{}@{agent}",
                    ticket.agent_type.as_deref().unwrap_or("untyped")
                ),
                kind: PrincipalKind::Ticket(ticket),
            }
        }
    })
}

/// What `attest.may_edit` answers: whether the agent may use the harness's file-editing tools
/// outside the memory store and scratch space, who it resolves as, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MayEdit {
    /// It may.
    pub allowed: bool,
    /// The principal the call resolves as (`session:<id>`, `<type>@<agent>`).
    pub principal: String,
    /// Why not, and what to do instead; absent when allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `attest.may_edit`: resolve the principal a tool call in `session` (by `agent_id` of
/// `agent_type`, for a subagent) would have — exactly as its ticket would, the session's registered
/// role included — and answer whether it holds [`OpPermission::EditFiles`]. Asked by the container's
/// `PreToolUse` hook on `Edit`, `Write` and `NotebookEdit`; the container credential's alone, like
/// `attest.mint`.
///
/// # Errors
/// A caller that is not a grant (the credential), a malformed field, or a database error.
pub fn may_edit(
    conn: &Connection,
    principal: &Principal,
    session: &str,
    agent_id: Option<&str>,
    agent_type: Option<&str>,
) -> Result<MayEdit, ApiError> {
    for v in [Some(session), agent_id, agent_type].into_iter().flatten() {
        if !attestation_field(v) {
            return Err(invalid(format!("a malformed attestation field `{v}`")));
        }
    }
    let PrincipalKind::Grant(minter) = &principal.kind else {
        return Err(forbidden(
            "only the container credential asks whether an agent may edit files",
        ));
    };
    let resolved = ticket_principal(
        conn,
        minter,
        Ticket {
            session: session.to_owned(),
            agent_id: agent_id.map(str::to_owned),
            agent_type: agent_type.map(str::to_owned),
            tool_use_id: "may-edit".to_owned(),
            minted_by: minter.id,
            command_digest: None,
            minted_at: Instant::now(),
            minted_seq: 0,
        },
    )?;
    Ok(
        match grants_decision(&resolved.roles, OpPermission::EditFiles) {
            Decision::Allow => MayEdit {
                allowed: true,
                principal: resolved.label,
                reason: None,
            },
            Decision::Deny(no) => MayEdit {
                allowed: false,
                reason: Some(format!(
                    "{} may not edit files ({no}): building is an implementer's — spawn an \
                     implementer subagent for the change, or write to the memory store or scratch \
                     space",
                    resolved.label
                )),
                principal: resolved.label,
            },
        },
    )
}

/// The role a main agent's ticket in `session` resolves to: the role the operator registered the
/// session as (`session.role`), capped by what the minting credential's role `minter` may grant —
/// so a registration never exceeds the container credential — or `minter` itself without one.
///
/// # Errors
/// A database error.
pub fn session_role(conn: &Connection, session: &str, minter: Role) -> Result<Role, ApiError> {
    let Some(registered) = jkb_core::claude_session::roles::get(conn, session)? else {
        return Ok(minter);
    };
    let r = registered.role;
    Ok(
        if r == minter || (r != Role::Operator && roles::GRANTABLE.permits(minter, r)) {
            r
        } else {
            minter
        },
    )
}

/// What authorization asks the dispatcher to do before the op runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admit {
    /// Run it.
    Run,
    /// Bind the attested subagent to this task first (its first task-targeted write), then run it.
    BindThenRun {
        /// The session.
        session: String,
        /// The subagent.
        agent_id: String,
        /// The task.
        task: ItemId,
    },
}

/// The refusal of a caller held to one task whose op names `reference`, outside that task.
fn out_of_scope(op: &str, label: &str, reference: &str) -> ApiError {
    forbidden(format!(
        "`{op}` refused: {label} is scoped to another task, and `{reference}` is not it, one of its \
         subtasks, or one of its findings"
    ))
}

fn deny(no: &Refusal, op: &str) -> ApiError {
    forbidden(format!("`{op}` refused: {no}"))
}

/// The task `request` is held to, or — for an op that names none — its admission, or its refusal
/// for a principal held to one task.
fn reference_of<'r>(
    principal: &Principal,
    request: &'r Request,
    permission: OpPermission,
) -> Result<Result<&'r str, Admit>, ApiError> {
    let op = request.op();
    let scoped = principal.scope.is_some() || principal.attested_agent().is_some();
    Ok(match request.target() {
        Target::Task(r) => Ok(r),
        Target::Shared if scoped => {
            let hint = if matches!(request, Request::TaskAdd(_)) {
                ", and adds tasks only under it (`--under <uid>`)"
            } else {
                ": this writes state no one task owns"
            };
            return Err(forbidden(format!(
                "`{op}` refused: {} is held to one task{hint}",
                principal.label
            )));
        }
        Target::Shared | Target::Free => {
            if permission == OpPermission::Land {
                return Err(forbidden(format!("`{op}` refused: it names no task")));
            }
            // An attested subagent records a review only once it is bound: a review is keyed by
            // branch, and `review::record` holds a scoped caller to its task — which an unbound one
            // does not have.
            // Filing too: a filing's home is judged against the task the filer is held to.
            if principal.scope.is_none()
                && principal.attested_agent().is_some()
                && matches!(
                    request,
                    Request::TaskReviewRecord(_) | Request::TaskReviewFile(_)
                )
            {
                return Err(forbidden(format!(
                    "`{op}` refused: {} has not bound to the task it reviews — run `jkb role attach \
                     <uid>` first",
                    principal.label
                )));
            }
            Err(Admit::Run)
        }
    })
}

/// The record credential's one-op rule, asked before anything else — the operator's admission
/// included: a record credential runs `check.finish` and nothing else, and `check.finish` is run by
/// a record credential and nobody else. `true` admits a finish; `false` leaves every other pairing to
/// the rest of [`authorize`]. [`crate::LocalBackend`] asks it of the operator too, whom it otherwise
/// admits without a read.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for any other op through a record credential, or a finish through any
/// other caller.
pub fn hold_record_credential(principal: &Principal, request: &Request) -> Result<bool, ApiError> {
    let op = request.op();
    match (&principal.kind, request) {
        (PrincipalKind::CheckRecord(_), Request::CheckFinish(_)) => Ok(true),
        (PrincipalKind::CheckRecord(_), _) => Err(forbidden(format!(
            "`{op}` refused: a check run's record credential finishes its one run \
             (`check.finish`) and does nothing else"
        ))),
        (_, Request::CheckFinish(_)) => Err(forbidden(format!(
            "`{op}` refused: only the record credential `check.begin` answered finishes a run — \
             {} presents none",
            principal.label
        ))),
        _ => Ok(false),
    }
}

/// The watch credential's one-op rule, asked before anything else: a CI watch credential reads
/// `ci.state` of its own `(repo, commit)` and does nothing else — no other op, no other commit, and
/// no `ci.watch`, so it can never extend a watch. `true` admits that read; `false` leaves every
/// other caller to the rest of [`authorize`].
///
/// # Errors
/// [`ErrorCode::Forbidden`] for any other op, or another commit's `ci.state`, through a watch
/// credential.
pub fn hold_watch_credential(principal: &Principal, request: &Request) -> Result<bool, ApiError> {
    let PrincipalKind::CiWatch(entry) = &principal.kind else {
        return Ok(false);
    };
    match request {
        Request::CiState { repo, commit } if entry.reads(repo, commit) => Ok(true),
        Request::CiState { .. } => Err(forbidden(
            "`ci.state` refused: a CI watch credential reads the one commit it was minted for",
        )),
        other => Err(forbidden(format!(
            "`{}` refused: a CI watch credential reads `ci.state` of its own commit and does \
             nothing else",
            other.op()
        ))),
    }
}

/// Both credentials' one-op rules ([`hold_record_credential`], [`hold_watch_credential`]): `true`
/// admits the one op a credential runs.
fn hold_credentials(principal: &Principal, request: &Request) -> Result<bool, ApiError> {
    Ok(hold_record_credential(principal, request)? || hold_watch_credential(principal, request)?)
}

/// Whether [`OP_GRANTS`] lets `roles` run ops of class `permission`.
fn grants_decision(roles: &[Role], permission: OpPermission) -> Decision {
    RoleBased::new(&OP_GRANTS).decide(roles, Requirement::Permission(permission))
}

/// Whether `roles` may run ops of class `permission` under `spec`, by role alone, as [`authorize`]
/// decides it: `land` by the strategy (`StrategySpec::may_land`, its `lands` toggle), every other
/// class by [`OP_GRANTS`]. A task's scope and the container-only `attest` are `authorize`'s further
/// checks on top.
#[must_use]
pub fn role_decision(spec: &StrategySpec, roles: &[Role], permission: OpPermission) -> Decision {
    match permission {
        OpPermission::Land => spec.may_land(roles),
        _ => grants_decision(roles, permission),
    }
}

/// A `task.move` or `task.move_many`: an op that writes a new parent besides the task it names.
const fn moves_tasks(request: &Request) -> bool {
    matches!(
        request,
        Request::TaskMove { .. } | Request::TaskMoveMany { .. }
    )
}

/// May `principal` run `request`? The operator may run anything. Everyone else is held to
/// [`OP_GRANTS`], to its task scope for an op that writes one task, to the task's strategy for a
/// landing, and — for attestation — to being the container credential itself.
///
/// # Errors
/// [`ErrorCode::Forbidden`] naming why and who may; a database error.
pub fn authorize(
    conn: &jkb_core::Conn<'_>,
    principal: &Principal,
    request: &Request,
) -> Result<Admit, ApiError> {
    // The credentials' rules first, so the record credential's holds for the operator too.
    if hold_credentials(principal, request)? || principal.is_operator() {
        return Ok(Admit::Run);
    }
    let op = request.op();
    let permission = request.permission();
    if principal.roles.is_empty() {
        let why = match &principal.kind {
            PrincipalKind::Ticket(t) => format!(
                "this subagent's type `{}` holds no role — the operator maps agent types to roles \
                 (`jkb role map <type> <role>`); spawn workers with an explicit type \
                 (`subagent_type`, or `agentType` in a workflow script)",
                t.agent_type.as_deref().unwrap_or("(none reported)")
            ),
            _ => "this caller holds no role".to_owned(),
        };
        return Err(forbidden(format!("`{op}` refused: {why}")));
    }
    if let Some(registered) = session_designer(conn, principal)? {
        hold_session_designer(conn, principal, request, &registered)?;
    }
    // A landing on a staging branch names no one task: a coordinator session's main agent asks it
    // (the operator was admitted above), and its callee admits it task by task (`land::admit`).
    if let Request::StagingLand(_) = request {
        crate::land::requester(principal)?;
        return Ok(Admit::Run);
    }
    // The land runner's reports, with the container credential: on a landing alone, which the op
    // holds it to once it has read the row (`land::check_reporter`).
    if matches!(
        request,
        Request::ExecOutput { .. } | Request::ExecFinish { .. }
    ) && matches!(&principal.kind, PrincipalKind::Grant(g) if g.container)
    {
        return Ok(Admit::Run);
    }
    match permission {
        OpPermission::Attest => {
            let container = matches!(
                &principal.kind,
                PrincipalKind::Grant(g) if g.container
            );
            if !container {
                return Err(forbidden(format!(
                    "`{op}` refused: only the dev container's own credential mints attestation \
                     tickets — never a ticket or another grant"
                )));
            }
            return Ok(Admit::Run);
        }
        OpPermission::Land => {}
        _ => {
            if let Decision::Deny(no) = grants_decision(&principal.roles, permission) {
                let mut e = deny(&no, op);
                if permission == OpPermission::Review {
                    e.message.push_str(
                        ". A review round is filed and recorded by a reviewer — a \
                         `reviewer`-typed subagent, recording its own filing — or by the operator \
                         on the host (`jkb task review record --branch <b> --findings <ns>`)",
                    );
                }
                return Err(e);
            }
        }
    }
    // A design text write naming no task is admitted here, before the scope check (which refuses
    // it to a caller held to one task); one naming its task, once the task resolves (below).
    if request.design_text_task() == Some(None) {
        admit_design_write(conn, principal, request, None)?;
    }
    let reference = match reference_of(principal, request, permission)? {
        Ok(r) => r,
        Err(admit) => return Ok(admit),
    };
    // A repo's triage step is never in a worker's scope, whether it exists or the op would create it
    // on demand (`plan::resolve_parent_ref`). An EXISTING one is already refused below: a scoped
    // caller by `in_scope`, and an attested subagent not yet bound by `roles::bind_agent`, which
    // binds only a task (`Bound::NotATask` for a plan step). What only this guard catches is an
    // ABSENT one: `task::resolve_ref` finds nothing, the op would run unbound and create the step
    // on demand, and the worker would have filed into the operator's inbox. Judged here, by the
    // name, before anything resolves, so both cases get one refusal. A step is only ever named by
    // its uid (`task::resolve_ref` looks a reference with a `:` up as one), so the name is the
    // whole test.
    if jkb_core::plan::is_triage_step_uid(reference)
        && (principal.scope.is_some() || principal.attested_agent().is_some())
    {
        return Err(out_of_scope(op, &principal.label, reference));
    }
    let Some(target) = task::resolve_ref(conn, reference)? else {
        // Nothing to scope against; the op itself answers `not_found`.
        return Ok(Admit::Run);
    };
    if permission == OpPermission::Land {
        admit_landing(conn, principal, request, target, reference)?;
    }
    if request.design_text_task().is_some() {
        admit_design_write(conn, principal, request, Some(target))?;
    }
    match (principal.scope, principal.attested_agent()) {
        (Some(scope), _) => {
            if !roles::in_scope(conn, scope, target)? {
                return Err(out_of_scope(op, &principal.label, reference));
            }
            Ok(Admit::Run)
        }
        // A first write binds the subagent to the task it names; a move also writes its new parent,
        // which would then have to be inside the task just bound — the moved one. Refused up front,
        // as an unbound review is, rather than as a misleading scope or cycle refusal.
        (None, Some(_)) if moves_tasks(request) => Err(forbidden(format!(
            "`{op}` refused: {} has not bound to the task it works on — run `jkb role attach <uid>` \
             first, then move tasks under that task or its subtasks",
            principal.label
        ))),
        (None, Some((session, agent))) => Ok(Admit::BindThenRun {
            session: session.to_owned(),
            agent_id: agent.to_owned(),
            task: target,
        }),
        (None, None) => Ok(Admit::Run),
    }
}

/// What a design text write ([`Request::design_text_task`]) by anyone but the operator must pass
/// beyond the `design` class: the dispatch's half of the task-keyed rule. The engine holds the write
/// to the task's own passage ([`jkb_core::design::authorship`]).
///
/// - **`design.create`, `design.split`, `design.move`**: a designer's alone, whatever the task — a
///   coordinator never creates or restructures a design.
/// - **With a task**: the task's strategy and phase decide ([`StrategySpec::may_edit_design`]): the
///   designer at `design`, the coordinator in the phases its `edits_design` toggle lists.
/// - **Without a task**: only a designer not held to one — an unscoped designer grant, or a session
///   the operator registered as a designer for this design or one it is nested under. Everyone else
///   is told to name the task.
fn admit_design_write(
    conn: &Connection,
    principal: &Principal,
    request: &Request,
    task: Option<ItemId>,
) -> Result<(), ApiError> {
    if principal.is_operator() {
        return Ok(());
    }
    let op = request.op();
    let designer = principal.roles.contains(&Role::Designer);
    let restructures = matches!(
        request,
        Request::DesignCreate { .. } | Request::DesignSplit { .. } | Request::DesignMove { .. }
    );
    if restructures && !designer {
        return Err(forbidden(format!(
            "`{op}` refused: {} may not create or restructure a design — that is a designer's, or \
             the operator's",
            principal.label
        )));
    }
    if let Some(task) = task {
        let current = wf::current(conn, task)?;
        if let Decision::Deny(no) = current
            .spec
            .may_edit_design(&principal.roles, current.phase)
        {
            return Err(forbidden(format!(
                "`{op}` refused: {no} (strategy `{}`)",
                current.source
            )));
        }
        return Ok(());
    }
    // An unscoped designer grant, or a session registered as a designer — which
    // `hold_session_designer` has already held to its scope.
    if designer && principal.scope.is_none() && principal.attested_agent().is_none() {
        match &principal.kind {
            PrincipalKind::Grant(_) | PrincipalKind::Operator => return Ok(()),
            PrincipalKind::Ticket(_) => {
                if session_designer(conn, principal)?.is_some() {
                    return Ok(());
                }
            }
            PrincipalKind::CheckRecord(_) | PrincipalKind::CiWatch(_) => {}
        }
    }
    Err(forbidden(format!(
        "`{op}` refused: {} writes a design's text only for a task — name it with `--task <uid>` \
         (its phase and strategy decide whether this role may)",
        principal.label
    )))
}

/// The registration a session's main agent acts under, when it acts as a designer because of one:
/// a ticket with no subagent whose session the operator registered as `designer`, resolved to that
/// role. `None` for everyone else — a registration capped back to the minting credential's role
/// grants nothing, so holds nothing either.
fn session_designer(
    conn: &Connection,
    principal: &Principal,
) -> Result<Option<jkb_core::claude_session::roles::SessionRole>, ApiError> {
    let PrincipalKind::Ticket(t) = &principal.kind else {
        return Ok(None);
    };
    if t.agent_id.is_some() || principal.roles != [Role::Designer] {
        return Ok(None);
    }
    Ok(
        jkb_core::claude_session::roles::get(conn, &t.session)?
            .filter(|r| r.role == Role::Designer),
    )
}

/// The design a design-class op writes, for a session held to a scope: an existing design by uid, or
/// a new one by its repo and the design it is made under. `None` for an op that names no design this
/// can tell, which such a session is refused.
enum DesignNamed<'r> {
    Existing(Vec<&'r str>),
    Item(&'r str),
    New {
        repo: &'r str,
        under: Option<&'r str>,
    },
}

fn design_named(request: &Request) -> Option<DesignNamed<'_>> {
    Some(match request {
        Request::DesignCreate { repo, under, .. } => DesignNamed::New {
            repo,
            under: under.as_deref(),
        },
        Request::DesignMove { uid, under, .. } => DesignNamed::Existing(vec![uid, under]),
        Request::DesignSplit { uid, .. }
        | Request::DesignApply { uid, .. }
        | Request::DesignEdit { uid, .. }
        | Request::DesignUndoChange { uid, .. }
        | Request::DesignSpan { uid, .. }
        | Request::DesignTarget { uid, .. }
        | Request::DesignHistory { uid, .. }
        | Request::DesignSources { uid, .. }
        | Request::DesignPlanCreate { uid, .. }
        | Request::DesignPromptRecord { uid, .. } => DesignNamed::Existing(vec![uid]),
        Request::DesignSendBack { span, .. } | Request::DesignStage { span, .. } => {
            DesignNamed::Item(span)
        }
        Request::DesignPlanStep { plan, .. } => DesignNamed::Item(plan),
        Request::DesignPlanSplitStep { step, .. } => DesignNamed::Item(step),
        Request::DesignThreadReply { thread, .. } => DesignNamed::Item(thread),
        _ => return None,
    })
}

/// The design an item of one (a span, a thread, a plan) belongs to: its nearest containing design.
fn design_containing(conn: &Connection, uid: &str) -> Result<Option<ItemId>, ApiError> {
    let Some(mut at) = jkb_core::item::id_for_uid(conn, uid)? else {
        return Ok(None);
    };
    for _ in 0..64 {
        match jkb_core::containment::parent(conn, at)? {
            Some(up) => {
                if jkb_core::item::get(conn, up)?.is_some_and(|m| m.kind == jkb_core::design::KIND)
                {
                    return Ok(Some(up));
                }
                at = up;
            }
            None => return Ok(None),
        }
    }
    Ok(None)
}

/// Hold a session the operator registered as a designer to what it was registered for: reading,
/// its hooks, and writing designs **in its scope** — one design and those nested under it, or a
/// repo's designs, made before or after. Nothing else: no approving, no task writes, no landing,
/// no other design or repo.
fn hold_session_designer(
    conn: &Connection,
    principal: &Principal,
    request: &Request,
    registered: &jkb_core::claude_session::roles::SessionRole,
) -> Result<(), ApiError> {
    use jkb_core::claude_session::roles::{covers, SessionScope};
    let op = request.op();
    let refuse = |why: &str| {
        forbidden(format!(
            "`{op}` refused: {} is a session the operator registered as a designer, which reads, \
             and writes designs in its scope, and nothing else — {why}",
            principal.label
        ))
    };
    match request.permission() {
        OpPermission::Read | OpPermission::Hook => return Ok(()),
        OpPermission::Design => {}
        _ => return Err(refuse("this op is not a design write")),
    }
    let Some(scope) = &registered.scope else {
        return Err(refuse("the design it was registered for is gone"));
    };
    let in_scope = |design: ItemId| covers(conn, scope, design).map_err(ApiError::from);
    let existing = |uid: &str| -> Result<bool, ApiError> {
        match jkb_core::design::design_id(conn, uid) {
            Ok(d) => in_scope(d),
            // An unknown design: nothing is written, and the op itself answers `not_found`.
            Err(_) => Ok(true),
        }
    };
    let ok = match design_named(request) {
        None => false,
        Some(DesignNamed::Existing(uids)) => {
            let mut all = true;
            for uid in uids {
                all &= existing(uid)?;
            }
            all
        }
        Some(DesignNamed::Item(uid)) => match design_containing(conn, uid)? {
            Some(d) => in_scope(d)?,
            None => true,
        },
        Some(DesignNamed::New { repo, under }) => {
            let repo_ok = match scope {
                SessionScope::Repo(r) => r == repo,
                // A design's scope makes new designs only under one of its own.
                SessionScope::Design(_) => under.is_some(),
            };
            repo_ok && under.map_or(Ok(true), existing)?
        }
    };
    if ok {
        Ok(())
    } else {
        Err(refuse(match scope {
            SessionScope::Design(_) => "this is not its design, or one nested under it",
            SessionScope::Repo(_) => "this is not one of its repo's designs",
        }))
    }
}

/// What a landing by anyone but the operator must pass beyond its role: it states no bypass switch
/// and targets no protected branch ([`refuse_landing_past_the_operator`]), the task's strategy lets
/// the caller land, its workflow is not parked (save the same landing again), and a reviewer approved
/// the head being landed.
fn admit_landing(
    conn: &jkb_core::Conn<'_>,
    principal: &Principal,
    request: &Request,
    target: ItemId,
    reference: &str,
) -> Result<(), ApiError> {
    let op = request.op();
    if let Some(landed) = landed_of(request) {
        refuse_landing_past_the_operator(conn, op, target, landed)?;
    }
    // The one resolver, for this caller: a session's grant widens who lands, for its main agent,
    // when the task and the repository landed in are in its scope (`current_for`).
    let current = wf::current_for(conn, target, &landing_caller(principal, request))?;
    if let Decision::Deny(no) = role_decision(&current.spec, &principal.roles, OpPermission::Land) {
        let mut e = deny(&no, op);
        e.message = wf::grant_refusal(&current, &e.message);
        return Err(e);
    }
    // A workflow parked at `landed`/`cancelled` is picked back up by the operator alone
    // (`reopen`), so nobody else lands the task again first — reopening its status and landing
    // it would re-land a finished task with its workflow never reopened (review round 3).
    // Except the same landing again: a merge queue re-running a branch must be told the task
    // landed (round 5) — asked about the branch and destination its live landing already
    // records. Anything else — a cancelled task ticked
    // `done`, another destination — would record a landing it never had (round 6).
    let repeat = repeats_landing(conn, target, current.phase, request)?;
    if current.phase.is_settled() && !repeat {
        return Err(forbidden(format!(
            "`{op}` refused: {reference}'s workflow is parked at `{}`, and only the operator \
             picks it back up (`jkb task set {reference} --status open`, then `jkb workflow \
             fire {reference} reopen`). A merge queue records the branch's other tasks and \
             reports this one held.",
            current.phase.as_str()
        )));
    }
    // A reviewer's verdict, not the coordinator's word for it: the head being landed needs a
    // clean recorded round of its own, or the operator's waiver of it. The ops state the review
    // as gated by their caller, which holds for the operator and was only a prompt line for a
    // coordinator running the merge queue. A repeat of a recorded landing records nothing.
    if let (false, Some(landed)) = (repeat, landed_of(request)) {
        let verdict =
            crate::review_gate::landing(conn, target, &landed.branch, landed.head.as_deref())?;
        if let Some(why) = verdict.short() {
            return Err(forbidden(format!(
                "`{op}` refused: no reviewer approved the head being landed. {why} Only the \
                 operator lands past a reviewer (`jkb task land --no-review`)."
            )));
        }
    }
    Ok(())
}

/// What only the operator may land past, refused here — the one place it is decided, for
/// `task.land_check`, `task.land` and `task.landed` alike, and for a repeat landing too:
/// - a switch that skips a check (`--no-gate`, `--no-review`, `--gate-on-host`, an inline
///   `--gate`), or a landing that found no gate at all and so goes ungated as `--no-gate` would;
/// - a target that is not a plain local branch name (`refs/heads/main` is `main`), as
///   `staging.land` refuses it ([`crate::land::check_target`]);
/// - a landing that does not state the repository it is made in (a client older than the field),
///   or states one the task does not name in its `repo=` tags — a task naming none included;
/// - a protected target (a default trunk, or a branch the operator protected) in the repository
///   landed in or any the task names.
///
/// The repository landed in is the client's to state, because the task's own `repo=` tags are any
/// writer's to change: read alone, a coordinator retagging its task `repo=elsewhere` landed onto a
/// branch the operator protected in the repository it actually landed in (review round 1).
///
/// Every fact here is stated by the client, as every fact a landing records is: this binds the
/// `jkb` an agent is allowed to run, not a client it builds itself, nor raw git.
fn refuse_landing_past_the_operator(
    conn: &Connection,
    op: &str,
    target: ItemId,
    landed: &crate::sessions::Landed,
) -> Result<(), ApiError> {
    let switches = landed.bypass.names();
    if !switches.is_empty() {
        let (is, it) = if switches.len() == 1 {
            ("is", "it")
        } else {
            ("are", "them")
        };
        return Err(forbidden(format!(
            "`{op}` refused: {} {is} the operator's alone; land without {it}, or leave the landing \
             to the operator",
            switches.join(", ")
        )));
    }
    if landed.bypass.no_gate_found {
        return Err(forbidden(format!(
            "`{op}` refused: no gate was given, stored or detected for this repository, and an \
             ungated landing is the operator's alone; ask the operator to store one (`jkb task \
             gate '<cmd>'` on the host), or leave the landing to the operator"
        )));
    }
    let onto = &landed.onto;
    if let Some(why) = crate::land::name_problem(onto) {
        return Err(forbidden(format!("`{op}` refused: {why}")));
    }
    // Every key resolved once, through the one resolver, and only resolved keys compared: the
    // host's filesystem is case-insensitive, so `JKB` is the `jkb` checkout, and a raw comparison
    // or lookup read `repos/JKB`'s empty protected set instead (review round 2).
    let resolve = |spelling: &str| {
        jkb_core::protected::resolve_repo(conn, spelling).map_err(|e| match e {
            jkb_core::Error::Types(jkb_types::Error::Validation(why)) => {
                forbidden(format!("`{op}` refused: {why}"))
            }
            other => other.into(),
        })
    };
    let mut repos = Vec::new();
    for (facet, spelling) in jkb_core::tag::applications(conn, target)? {
        if facet == jkb_core::location::FACET_REPO {
            let key = resolve(&spelling)?;
            if !repos.contains(&key) {
                repos.push(key);
            }
        }
    }
    let Some(stated) = landed.repo.as_deref() else {
        return Err(forbidden(format!(
            "`{op}` refused: the landing does not say which repository it is made in, so whether \
             `{onto}` is protected there cannot be read — this jkb is older than the daemon; \
             reinstall it, or leave the landing to the operator"
        )));
    };
    let here = resolve(stated)?;
    if !repos.contains(&here) {
        let named = if repos.is_empty() {
            "names no repository (`repo=`)".to_owned()
        } else {
            let names: Vec<&str> = repos
                .iter()
                .map(jkb_core::protected::RepoKey::as_str)
                .collect();
            format!("names {} (`repo=`)", names.join(", "))
        };
        return Err(forbidden(format!(
            "`{op}` refused: the landing is made in {here}, and the task {named}; only the \
             operator lands a task in a repository it does not name"
        )));
    }
    for repo in &repos {
        crate::land::refuse_protected(conn, op, repo.as_str(), onto)?;
    }
    Ok(())
}

/// Whether `request` lands `task` exactly as its live landing already records — a workflow parked at
/// `landed`, the same branch onto the same destination at the same head — which the lifecycle answers
/// with a no-op. Parked at `landed`, because a live landing row is not proof of one: a landing the
/// guard **held** (an open subtask) still records a row, and a task then cancelled and ticked `done`
/// kept it live (review round 7). The same head, because new commits on the same branch are new work
/// (round 7).
fn repeats_landing(
    conn: &Connection,
    task: ItemId,
    phase: jkb_core::workflow::Phase,
    request: &Request,
) -> Result<bool, ApiError> {
    let Some(landed) = landed_of(request) else {
        return Ok(false);
    };
    if phase != jkb_core::workflow::Phase::Landed {
        return Ok(false);
    }
    let landing = jkb_core::transition::landing(conn, task)?;
    Ok(landing.live().is_some_and(|row| {
        row.labels.onto.as_deref() == Some(landed.onto.as_str())
            && row.labels.branch.as_deref() == Some(landed.branch.as_str())
            && match (&row.labels.ref_commit, &landed.head) {
                (Some(was), Some(now)) => was == now,
                _ => true,
            }
    }))
}

/// Who asks `request`'s landing, as [`wf::current_for`] reads it: the session whose grant may apply
/// ([`Principal::grant_session`]) and the repository the landing states it is made in.
#[must_use]
pub fn landing_caller<'a>(principal: &'a Principal, request: &'a Request) -> wf::Caller<'a> {
    wf::Caller {
        session: principal.grant_session(),
        landing_repo: landed_of(request).and_then(|l| l.repo.as_deref()),
    }
}

/// The landing `request` asks to perform, check or record, if it is one.
fn landed_of(request: &Request) -> Option<&crate::sessions::Landed> {
    match request {
        Request::TaskLand { landed, .. }
        | Request::TaskLandCheck { landed, .. }
        | Request::TaskLanded { landed, .. } => Some(landed),
        _ => None,
    }
}

// -------------------------------------------------------------------------------------------
// The ops
// -------------------------------------------------------------------------------------------

/// A grant as the role ops report it — never its token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantInfo {
    /// Its id.
    pub id: i64,
    /// Its role.
    pub role: String,
    /// Who it was handed to.
    pub agent: String,
    /// The task it is scoped to, by uid.
    pub task: Option<String>,
    /// The grant that minted it.
    pub parent: Option<i64>,
    /// When.
    pub granted_at: String,
    /// When revoked.
    pub revoked_at: Option<String>,
    /// Whether its minter may still grant its role — `false` for one minted before the table was
    /// tightened, which no longer authenticates although it was never revoked.
    #[serde(default = "yes")]
    pub grantable: bool,
}

const fn yes() -> bool {
    true
}

fn info(conn: &Connection, g: GrantRow) -> Result<GrantInfo, ApiError> {
    let task = match g.scope {
        Some(id) => jkb_core::item::get(conn, id)?.map(|m| m.uid),
        None => None,
    };
    let grantable = roles::grantable_now(conn, &g)?;
    Ok(GrantInfo {
        grantable,
        id: g.id,
        role: g.role.as_str().to_owned(),
        agent: g.agent,
        task,
        parent: g.parent,
        granted_at: g.granted_at,
        revoked_at: g.revoked_at,
    })
}

fn task_id(conn: &Connection, reference: &str) -> Result<ItemId, ApiError> {
    task::resolve_ref(conn, reference)?
        .ok_or_else(|| ApiError::with_code(ErrorCode::NotFound, format!("no task {reference}")))
}

/// `role.grant`: mint a grant. The operator mints any role; a grant holder only what
/// [`roles::GRANTABLE`] lets its role grant, within its own scope; the main session of an attested
/// container session mints through the credential that minted its ticket.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a refused grant; [`ErrorCode::Invalid`] for a malformed one.
pub fn grant(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    role: &str,
    task: Option<&str>,
    agent: &str,
) -> Result<(GrantInfo, String), ApiError> {
    let role = Role::parse(role).map_err(ApiError::from)?;
    let scope = task.map(|t| task_id(conn, t)).transpose()?;
    let minter_row;
    let minter = match &principal.kind {
        PrincipalKind::Operator => Minter::Operator,
        PrincipalKind::Grant(g) => Minter::Grant(g),
        PrincipalKind::Ticket(t) if t.agent_id.is_none() => {
            minter_row = roles::get(conn, t.minted_by)?
                .ok_or_else(|| forbidden("the minting credential is gone"))?;
            Minter::Grant(&minter_row)
        }
        PrincipalKind::Ticket(_) => {
            return Err(forbidden("a subagent mints no grants"));
        }
        PrincipalKind::CheckRecord(_) | PrincipalKind::CiWatch(_) => {
            return Err(forbidden("a credential mints no grants"));
        }
    };
    let (row, token) = roles::mint(conn, meta, minter, role, agent, scope)
        .map_err(|e| forbidden(e.to_string()))?;
    Ok((info(conn, row)?, token))
}

/// `role.revoke`: the operator revokes anything; a grant holder only what it (transitively) minted.
///
/// # Errors
/// [`ErrorCode::Forbidden`] or [`ErrorCode::NotFound`].
pub fn revoke(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    id: i64,
) -> Result<usize, ApiError> {
    if roles::get(conn, id)?.is_none() {
        return Err(ApiError::with_code(
            ErrorCode::NotFound,
            format!("no grant {id}"),
        ));
    }
    let own = match &principal.kind {
        PrincipalKind::Operator => None,
        PrincipalKind::Grant(g) => Some(g.id),
        PrincipalKind::Ticket(t) if t.agent_id.is_none() => Some(t.minted_by),
        PrincipalKind::Ticket(_) => return Err(forbidden("a subagent revokes nothing")),
        PrincipalKind::CheckRecord(_) | PrincipalKind::CiWatch(_) => {
            return Err(forbidden("a credential revokes nothing"));
        }
    };
    if let Some(own) = own {
        if id == own || !roles::descends_from(conn, id, own)? {
            return Err(forbidden(format!(
                "grant {id} was not minted by this caller's credential"
            )));
        }
    }
    Ok(roles::revoke(conn, meta, id)?)
}

/// What `role.list` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantListing {
    /// The grants, newest first.
    pub grants: Vec<GrantInfo>,
    /// The operator's `agent_type → role` map.
    pub agent_types: Vec<(String, String)>,
}

/// `role.list`.
///
/// # Errors
/// A database error.
pub fn list(conn: &Connection, task: Option<&str>, all: bool) -> Result<GrantListing, ApiError> {
    let scope = task.map(|t| task_id(conn, t)).transpose()?;
    let grants = roles::list(conn, scope, all)?
        .into_iter()
        .map(|g| info(conn, g))
        .collect::<Result<_, _>>()?;
    Ok(GrantListing {
        grants,
        agent_types: roles::agent_type_map(conn)?
            .into_iter()
            .map(|(t, r)| (t, r.as_str().to_owned()))
            .collect(),
    })
}

/// Who the caller is, as `role.whoami` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoAmI {
    /// How it is recorded.
    pub label: String,
    /// Its roles.
    pub roles: Vec<String>,
    /// The task it is scoped to, by uid.
    pub task: Option<String>,
    /// The owner its claims are held to, when a ticket vouches for the call
    /// ([`Principal::claim_owner`]): what a client claims as when it is not told an owner. Absent for
    /// the operator and a grant token, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The subagent that made the call, as its ticket names it: what its own scratch directory is
    /// named by (`jkb role whoami` prints it). Absent for the main agent, the operator and a grant
    /// token, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

/// `role.whoami`.
///
/// # Errors
/// A database error.
pub fn whoami(conn: &Connection, principal: &Principal) -> Result<WhoAmI, ApiError> {
    Ok(WhoAmI {
        label: principal.label.clone(),
        roles: principal
            .roles
            .iter()
            .map(|r| r.as_str().to_owned())
            .collect(),
        task: match principal.scope {
            Some(id) => jkb_core::item::get(conn, id)?.map(|m| m.uid),
            None => None,
        },
        // An unrepresentable session is reported by the claim it refuses, not by `whoami`.
        owner: principal.claim_owner().ok().flatten().map(|o| o.as_str()),
        agent_id: match &principal.kind {
            PrincipalKind::Ticket(t) => t.agent_id.clone(),
            _ => None,
        },
    })
}

/// `role.map` (operator): map an agent type to a role, or clear it.
///
/// # Errors
/// [`ErrorCode::Invalid`] for an unknown role or `operator`, which no subagent may hold.
pub fn map(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    agent_type: &str,
    role: Option<&str>,
) -> Result<(), ApiError> {
    let role = role.map(Role::parse).transpose().map_err(ApiError::from)?;
    let old = roles::role_for_agent_type(conn, agent_type)?;
    // `roles::map_agent_type` refuses `operator` itself, as a validation error (`Invalid`).
    roles::map_agent_type(conn, meta, agent_type, role)?;
    // Every live session hears it: which of them run an agent of this type cannot be told.
    jkb_core::workflow::notice::post(
        conn,
        meta,
        jkb_core::mq::now_ms(),
        &principal.label,
        &jkb_core::workflow::notice::Change::RoleMap {
            agent_type: agent_type.to_owned(),
            old,
            new: role,
        },
    )?;
    Ok(())
}

/// A task's workflow, as `workflow.show` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowView {
    /// The task.
    pub uid: String,
    /// Its phase.
    pub phase: String,
    /// Where its strategy came from.
    pub source: String,
    /// The task's own strategy.
    pub spec: serde_json::Value,
    /// The caller's session grant, when it applies to this task for the caller (a session's main
    /// agent): it widens who approves designs and who lands, and `next_role`, `may_fire` and
    /// `matrix` say what the caller may do with it. Absent otherwise, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<wf::Via>,
    /// Why the caller's session grant does not apply here, when its session has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_skipped: Option<String>,
    /// Who acts next.
    pub next_role: String,
    /// What they do.
    pub next_step: String,
    /// Events the caller may fire from here, that the graph accepts.
    pub may_fire: Vec<String>,
    /// Whether the caller is the one who acts next (or the operator).
    pub caller_acts_next: bool,
    /// The effective permission table, as Markdown.
    pub matrix: String,
    /// The history, oldest first: `at event from->to by actor (reason)`.
    pub history: Vec<String>,
    /// Why only the operator may approve the task's design, whatever its strategy lets the
    /// coordinator do ([`jkb_core::workflow::store::Current::operator_only`]); empty when the
    /// strategy decides alone, and from a daemon that predates it.
    #[serde(default)]
    pub operator_only: Vec<OperatorKind>,
    /// The design the operator approves or rejects, while the task waits on that (`design_review`):
    /// its governing Design section, summary, declared decisions paragraph and digest
    /// ([`approvals::governing`]). Absent in any other phase, for a body with no Design section, and
    /// from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<GoverningDesign>,
}

/// The design governing a task, as `workflow.show` serves it ([`approvals::Governing`]): a fire of
/// `approve_design` or `reject_design` naming its `digest` is refused if the text has changed.
pub type GoverningDesign = approvals::Governing;

/// One operator decision kind, with what it means ([`Reason::describe`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorKind {
    /// The stored name (`security`, `cost`, `reversal`, `flagged`, `revisit`, `undeclared`).
    pub kind: String,
    /// What it means, as the clause of a refusal ("it touches …").
    pub describe: String,
}

fn operator_kind(r: &Reason) -> OperatorKind {
    OperatorKind {
        kind: r.as_str().to_owned(),
        describe: r.describe(),
    }
}

/// The operator decisions a design may declare it touches ([`decisions::DECLARABLE`]), as
/// `workflow.strategies` serves them.
#[must_use]
pub fn operator_kinds() -> Vec<OperatorKind> {
    decisions::DECLARABLE.iter().map(operator_kind).collect()
}

/// `workflow.show`.
///
/// # Errors
/// [`ErrorCode::NotFound`]; a database error.
pub fn show(
    conn: &jkb_core::Conn<'_>,
    principal: &Principal,
    uid: &str,
) -> Result<WorkflowView, ApiError> {
    let id = task_id(conn, uid)?;
    // For a session's main agent, what it may do itself: its session's grant applied when it applies.
    let cur = wf::current_for(
        conn,
        id,
        &wf::Caller {
            session: principal.grant_session(),
            landing_repo: None,
        },
    )?;
    let meta = jkb_core::item::get(conn, id)?
        .ok_or_else(|| ApiError::with_code(ErrorCode::NotFound, format!("no task {uid}")))?;
    // Settled, with the task itself back to work: the operator's `reopen` is what is next, not
    // "nothing" (the rule lives in the callee, which the work board reads too).
    let (next, step) = cur.next_actor(meta.status.as_deref());
    // The one rule of what the caller may fire from here, shared with the work board's moves.
    let may_fire = jkb_core::workflow::moves(&cur, &principal.roles)
        .into_iter()
        .filter(|m| m.allowed)
        .map(|m| m.event.as_str().to_owned())
        .collect();
    Ok(WorkflowView {
        uid: meta.uid.clone(),
        phase: cur.phase.as_str().to_owned(),
        source: cur.source.clone(),
        spec: serde_json::to_value(&cur.own)
            .map_err(|e| ApiError::with_code(ErrorCode::Internal, e.to_string()))?,
        via: cur.via.clone(),
        grant_skipped: cur
            .skipped
            .as_ref()
            .map(|s| format!("{} does not apply: {}", s.source, s.miss.describe())),
        next_role: next.as_str().to_owned(),
        next_step: step.replace("<uid>", &meta.uid),
        may_fire,
        caller_acts_next: principal.is_operator() || principal.roles.contains(&next),
        matrix: cur.spec.permissions().matrix(),
        history: cur
            .history
            .iter()
            .map(|r| {
                let mut line = format!(
                    "{} {} {}->{} by {} ({})",
                    r.at,
                    r.event,
                    r.from_phase.as_deref().unwrap_or("-"),
                    r.to_phase,
                    r.actor,
                    r.role
                );
                if let Some(reason) = r.reason.as_deref().filter(|_| r.spec.is_none()) {
                    line.push_str(": ");
                    line.push_str(reason);
                }
                if let Some(kinds) = &r.decisions {
                    line.push_str(" [operator decisions: ");
                    line.push_str(&if kinds.is_empty() {
                        decisions::NONE.to_owned()
                    } else {
                        kinds.join(", ")
                    });
                    line.push(']');
                }
                line
            })
            .collect(),
        operator_only: cur.operator_only().iter().map(operator_kind).collect(),
        // Read only where it is decided on: no other phase pays for the body.
        design: if cur.phase == Phase::DesignReview {
            approvals::governing(&jkb_core::item::get_content(conn, id)?.unwrap_or_default())
        } else {
            None
        },
    })
}

/// What a workflow move did, on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowMove {
    /// It moved.
    pub moved: bool,
    /// The phase it is in now.
    pub phase: String,
    /// The event that fired, when one did.
    pub event: Option<String>,
    /// Why nothing moved, when it was refused.
    pub refusal: Option<String>,
    /// Worker grants revoked because the task settled.
    pub revoked: usize,
}

fn to_wire(moved: Moved) -> WorkflowMove {
    match moved {
        Moved::To {
            event, to, revoked, ..
        } => WorkflowMove {
            moved: true,
            phase: to.as_str().to_owned(),
            event: Some(event.as_str().to_owned()),
            refusal: None,
            revoked,
        },
        Moved::AlreadyThere(p) => WorkflowMove {
            moved: false,
            phase: p.as_str().to_owned(),
            event: None,
            refusal: None,
            revoked: 0,
        },
        Moved::Refused(why) => WorkflowMove {
            moved: false,
            phase: String::new(),
            event: None,
            refusal: Some(why),
            revoked: 0,
        },
    }
}

/// A `workflow.fire`'s fields, as asked.
#[derive(Debug, Clone, Copy, Default)]
pub struct FireAsk<'a> {
    /// The task.
    pub uid: &'a str,
    /// The event.
    pub event: &'a str,
    /// Why.
    pub reason: Option<&'a str>,
    /// The phase an `override` names.
    pub to: Option<&'a str>,
    /// The phase the caller read the task in.
    pub from: Option<&'a str>,
    /// The operator decisions a `submit_design` declares.
    pub decisions: Option<&'a [String]>,
    /// The digest of the governing design the caller read ([`approvals::digest_of`]): an
    /// `approve_design` or `reject_design` naming one fires only while the design is still that text.
    pub design_digest: Option<&'a str>,
}

/// `workflow.fire`. With `from`, the move is made only while the task is still in that phase: a
/// caller that read the task in one phase (the work board's card) can then never fire an event from
/// a phase it did not see — `cancel`, say, which every phase takes. A task that has moved on is
/// answered with a refusal, and nothing is written (the version check `task.edit`'s `expected`
/// makes). With `decisions`, a `submit_design` records the operator decisions its design touches
/// ([`decisions::parse_declared`]). With `design_digest`, an `approve_design` or `reject_design`
/// fires only while the task's governing design ([`approvals::governing`]) is the text with that
/// digest: a design edited after the caller read it is refused, never approved unseen. The digest
/// only adds a refusal; everything else is decided as without it.
///
/// # Errors
/// [`ErrorCode::Invalid`] for an unknown event or phase, a missing reason, a declaration that is
/// malformed or given to any event but `submit_design`, or a digest given to any event but
/// `approve_design` and `reject_design`; [`ErrorCode::Stale`] for a digest the governing design no
/// longer has.
pub fn fire(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    ask: &FireAsk<'_>,
) -> Result<WorkflowMove, ApiError> {
    let FireAsk {
        uid,
        event,
        reason,
        to,
        from,
        decisions: declared,
        design_digest,
    } = *ask;
    let id = task_id(conn, uid)?;
    if let Some(from) = from {
        let from = Phase::parse(from).ok_or_else(|| invalid(format!("no phase `{from}`")))?;
        let now = wf::current(conn, id)?.phase;
        if now != from {
            return Ok(WorkflowMove {
                moved: false,
                phase: now.as_str().to_owned(),
                event: None,
                refusal: Some(stale_from(from, now)),
                revoked: 0,
            });
        }
    }
    let event = WorkflowEvent::parse(event).ok_or_else(|| {
        invalid(format!(
            "no workflow event `{event}` (events: {})",
            <WorkflowEvent as jkb_fsm::Event>::ALL
                .iter()
                .map(|e| e.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;
    let stated = to
        .map(|p| Phase::parse(p).ok_or_else(|| invalid(format!("no phase `{p}`"))))
        .transpose()?;
    let declared = match declared {
        Some(names) => {
            decisions::check_declaring_event(event)?;
            Some(decisions::parse_declared(names)?)
        }
        None => None,
    };
    if let Some(digest) = design_digest {
        check_design_digest(conn, id, event, digest)?;
    }
    let mut out = to_wire(wf::fire(
        conn,
        meta,
        id,
        event,
        &principal.actor(),
        reason,
        stated,
        declared.as_deref(),
    )?);
    if out.phase.is_empty() {
        wf::current(conn, id)?
            .phase
            .as_str()
            .clone_into(&mut out.phase);
    }
    Ok(out)
}

/// The refusal of an `approve_design` or `reject_design` whose design digest is not the governing
/// design's.
pub const DESIGN_CHANGED: &str = "the design changed since you opened it; read it again";

/// Refuse a fire naming `digest` unless it is an `approve_design` or `reject_design` and the task's
/// governing design, read now, in the fire's transaction, has that digest.
fn check_design_digest(
    conn: &Connection,
    id: ItemId,
    event: WorkflowEvent,
    digest: &str,
) -> Result<(), ApiError> {
    if !matches!(
        event,
        WorkflowEvent::ApproveDesign | WorkflowEvent::RejectDesign
    ) {
        return Err(invalid(format!(
            "only `approve_design` and `reject_design` name a design digest, not `{}`",
            event.as_str()
        )));
    }
    let body = jkb_core::item::get_content(conn, id)?.unwrap_or_default();
    match approvals::governing(&body) {
        Some(g) if g.digest == digest => Ok(()),
        _ => Err(ApiError::with_code(ErrorCode::Stale, DESIGN_CHANGED)),
    }
}

/// The refusal of a `workflow.fire` whose `from` is no longer the task's phase.
#[must_use]
pub fn stale_from(from: Phase, now: Phase) -> String {
    format!(
        "the task is no longer in `{}`: it moved to `{}` since it was read, so nothing was \
         fired — read it again and choose from where it stands",
        from.as_str(),
        now.as_str()
    )
}

/// `workflow.observe`.
///
/// # Errors
/// [`ErrorCode::NotFound`]; a database error.
pub fn observe(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    uid: &str,
) -> Result<WorkflowMove, ApiError> {
    let id = task_id(conn, uid)?;
    let mut out = to_wire(wf::observe(conn, meta, id, &principal.actor())?);
    if out.phase.is_empty() {
        wf::current(conn, id)?
            .phase
            .as_str()
            .clone_into(&mut out.phase);
    }
    Ok(out)
}

/// `workflow.declare`: add operator decisions to `uid`'s design ([`wf::declare`]). Add-only.
///
/// # Errors
/// [`ErrorCode::NotFound`]; [`ErrorCode::Invalid`] for an empty, unknown or `none` declaration.
pub fn declare(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    uid: &str,
    names: &[String],
) -> Result<(), ApiError> {
    let id = task_id(conn, uid)?;
    let kinds = decisions::parse_declared(names)?;
    if kinds.is_empty() {
        return Err(invalid(
            "`none` adds nothing: a declaration can only add operator decisions, never take one \
             back",
        ));
    }
    Ok(wf::declare(conn, meta, id, &kinds, &principal.actor())?)
}

/// `workflow.approvals`: the designs approved without the operator ([`approvals::list`]), each
/// with Revisit's verdict for the caller.
///
/// # Errors
/// [`ErrorCode::NotFound`] for an unknown task; [`ErrorCode::Invalid`] for a limit over
/// [`approvals::MAX_LIMIT`]; a database error.
pub fn approvals(
    conn: &jkb_core::Conn<'_>,
    principal: &Principal,
    session: Option<&str>,
    task: Option<&str>,
    after_row: Option<i64>,
    limit: Option<usize>,
) -> Result<Vec<Approval>, ApiError> {
    if limit.is_some_and(|n| n == 0 || n > approvals::MAX_LIMIT) {
        return Err(invalid(format!(
            "a limit of 1 to {} approvals",
            approvals::MAX_LIMIT
        )));
    }
    let filter = approvals::Filter {
        session: session.map(str::to_owned),
        task: task.map(|t| task_id(conn, t)).transpose()?,
        after_row,
        limit: limit.unwrap_or(approvals::DEFAULT_LIMIT),
    };
    Ok(approvals::list(conn, &filter, &principal.roles)?)
}

/// `workflow.waiting`: every design whose next actor is the operator, in any session or none
/// ([`approvals::waiting`]), newest submission first.
///
/// # Errors
/// A database error.
pub fn waiting(conn: &jkb_core::Conn<'_>) -> Result<Vec<approvals::WaitingDesign>, ApiError> {
    Ok(approvals::waiting(conn)?)
}

/// `workflow.revisit` (operator): revisit the approval `approval` of `uid` ([`approvals::revisit`]).
///
/// # Errors
/// [`ErrorCode::NotFound`]; [`ErrorCode::Stale`] when a newer approval exists;
/// [`ErrorCode::Invalid`] for a cancelled task or one already waiting on a design.
pub fn revisit(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    uid: &str,
    approval: i64,
    note: Option<&str>,
) -> Result<Revisited, ApiError> {
    let id = task_id(conn, uid)?;
    Ok(approvals::revisit(
        conn,
        meta,
        id,
        approval,
        note,
        &principal.actor(),
    )?)
}

/// A strategy as `workflow.strategies` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyInfo {
    /// Its name (`name@version` for a definition).
    pub name: String,
    /// A preset, or an operator definition.
    pub preset: bool,
    /// One sentence on why to choose it. A definition written before descriptions were recorded
    /// reads `No description recorded (graph: <graph sentence>)`.
    pub describe: String,
    /// One sentence on its graph ([`jkb_core::workflow::GraphId::describe`]); empty from a daemon
    /// that predates the field.
    #[serde(default)]
    pub graph: String,
    /// Its spec.
    pub spec: serde_json::Value,
    /// When a definition's listed version was defined (RFC 3339, UTC); absent for a preset, and from
    /// a daemon that predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defined_at: Option<String>,
    /// Its permission toggles with the roles holding each, the operator first
    /// ([`jkb_core::timeline::toggle_facts`]): who approves designs and who lands, as the strategy
    /// picker says it. Empty from a daemon that predates the field.
    #[serde(default)]
    pub toggles: Vec<jkb_core::timeline::ToggleFacts>,
}

/// `workflow.strategies`: the presets, then the operator's definitions, and which is the default.
///
/// # Errors
/// A database error.
pub fn strategies(conn: &Connection) -> Result<(Vec<StrategyInfo>, String), ApiError> {
    let json = |s: &StrategySpec| {
        serde_json::to_value(s).map_err(|e| ApiError::with_code(ErrorCode::Internal, e.to_string()))
    };
    let mut out = Vec::new();
    for p in PRESETS {
        let spec = (p.spec)();
        out.push(StrategyInfo {
            name: p.name.to_owned(),
            preset: true,
            describe: p.describe.to_owned(),
            graph: spec.graph.describe().to_owned(),
            spec: json(&spec)?,
            defined_at: None,
            toggles: jkb_core::timeline::toggle_facts(&spec),
        });
    }
    for d in wf::definitions(conn)? {
        let spec = StrategySpec::from_json(&d.spec)?;
        out.push(StrategyInfo {
            name: format!("{}@{}", d.name, d.version),
            preset: false,
            describe: d.describe.unwrap_or_else(|| wf::undescribed(spec.graph)),
            graph: spec.graph.describe().to_owned(),
            spec: json(&spec)?,
            defined_at: Some(d.defined_at),
            toggles: jkb_core::timeline::toggle_facts(&spec),
        });
    }
    Ok((out, wf::default_strategy(conn)?.0))
}

/// `workflow.define` (operator).
///
/// # Errors
/// [`ErrorCode::Invalid`] for an empty or over-long description, or a spec that does not parse or
/// validate.
pub fn define(
    conn: &Connection,
    meta: &WriteMeta,
    name: &str,
    describe: &str,
    spec: &serde_json::Value,
) -> Result<i64, ApiError> {
    let spec = StrategySpec::from_json(&spec.to_string())?;
    Ok(wf::define(conn, meta, name, describe, &spec)?)
}

/// Whether `v` is a well-formed identifier the harness reported: a session, agent, type or tool call.
fn attestation_field(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 128
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// `attest.mint`: a ticket for one tool call, carrying what the harness reported and the digest of
/// the command it is for. Only the container credential gets here ([`authorize`]).
///
/// # Errors
/// [`ErrorCode::Invalid`] for malformed identifiers, or a digest that is not 64 lowercase hex
/// characters.
pub fn mint_ticket(
    tickets: &Tickets,
    principal: &Principal,
    session: &str,
    agent_id: Option<&str>,
    agent_type: Option<&str>,
    tool_use_id: &str,
    command_digest: Option<&str>,
) -> Result<String, ApiError> {
    for v in [Some(session), agent_id, agent_type, Some(tool_use_id)]
        .into_iter()
        .flatten()
    {
        if !attestation_field(v) {
            return Err(invalid(format!("a malformed attestation field `{v}`")));
        }
    }
    if let Some(d) = command_digest {
        if !is_digest(d) {
            return Err(invalid(format!("a malformed command digest `{d}`")));
        }
    }
    let PrincipalKind::Grant(g) = &principal.kind else {
        return Err(forbidden("only the container credential mints tickets"));
    };
    tickets.mint(Ticket {
        session: session.to_owned(),
        agent_id: agent_id.map(str::to_owned),
        agent_type: agent_type.map(str::to_owned),
        tool_use_id: tool_use_id.to_owned(),
        minted_by: g.id,
        command_digest: command_digest.map(str::to_owned),
        minted_at: Instant::now(),
        minted_seq: 0,
    })
}

/// Whether `d` is a blake3 hex digest as the hook spells one: 64 lowercase hex characters.
fn is_digest(d: &str) -> bool {
    d.len() == 64 && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `attest.park`: park the ticket of a tool call the harness denied ([`Tickets::park`]). Only the
/// container credential gets here ([`authorize`]).
///
/// # Errors
/// [`ErrorCode::Invalid`] for malformed identifiers.
pub fn park_ticket(
    tickets: &Tickets,
    principal: &Principal,
    session: &str,
    tool_use_id: &str,
) -> Result<usize, ApiError> {
    for v in [session, tool_use_id] {
        if !attestation_field(v) {
            return Err(invalid(format!("a malformed attestation field `{v}`")));
        }
    }
    let PrincipalKind::Grant(_) = &principal.kind else {
        return Err(forbidden("only the container credential parks tickets"));
    };
    tickets.park(session, tool_use_id)
}

/// A backend's shared ticket store, for the daemon to hand every per-request backend.
pub type SharedTickets = Arc<Tickets>;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod design_write_tests;
