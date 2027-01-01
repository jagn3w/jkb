//! `session.summary`: each session named by its work, the tasks it holds with their phase and the
//! strategy each runs, and who acts in it with which role — a batch form of the joins the rest of
//! [`super`] does, so a client draws a session's header and its *Agents & rules* view from one read.
//!
//! **The name is decided here, once** ([`name_of`]). The first of these that exists: the name the
//! operator gave it, the work it coordinates when its claimed tasks fall in two or more groups
//! ([`Hold::group`]: where that work lands, else the plan it shares — [`SessionName::Work`]), the
//! title of the task it claims (with a count of the others), its *Discuss* or
//! *Play* prompt, Claude Code's own title for it, the first line of the operator's first message, its
//! branch, or its repo and start time. A *New prompt* launch's recorded title is never a name: it is
//! the button's own word, and named a session "New: New" (operator feedback, 2026-12-10).
//! [`SessionName`] carries the rung and its parts; a client formats them (a start time is shown in
//! the reader's own time zone, which only the client knows), but never chooses another rung. The
//! notification a session posts is subtitled with the same name ([`name_for_notification`]).
//!
//! **Every role is derived from what enforces it**, never guessed: the main agent acts as the role of
//! the credential that mints its tickets — a live ticket's minter, else the dev container's, which is
//! then reported as assumed (`container_default`), never as observed — and a subagent as the role
//! the operator's agent-type map gives its type ([`crate::roles::role_for_agent_type`], never
//! operator), bound to the task its first write bound it to. A subagent's type comes from a ticket live now, else from what
//! its own records name: the type its start or a tool call's hook event reported, the newest run
//! request it filed, else the newest workflow move or review
//! round its principal (`<type>@<agent>`) wrote.
//!
//! **What the database cannot know, the caller says** (as every session op's caller does): a
//! session's branch and repo are read from its checkout, which an op never reads. A caller that read
//! them passes them as a [`SessionHint`]. **The branch is only ever the caller's reading**: a
//! session's tasks each record their own branch ([`Hold::branch`]), and a coordinator's tasks land
//! one after another, so "the one branch its tasks record" flipped as they did. Without a reading
//! the card has no branch, and a client says how many its tasks name instead. The repo is the
//! caller's reading, else the one repo the session's claimed tasks record (else its bound tasks'),
//! when they record exactly one: a repo does not change as tasks land.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jkb_types::{is_session_id, ItemId};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{invalid, last_events, ms, split_claims, summarize, Bindings, Held, SessionSummary};
use crate::changelog::{Entity, Op};
use crate::claude_session;
use crate::design::{self, prompts};
use crate::location::{FACET_BRANCH, FACET_REPO};
use crate::plan::TaskRef;
use crate::roles::{self, Role};
use crate::workflow::store as wf;
use crate::workflow::strategy::TOGGLES;
use crate::{item, tag, transition, Result};

/// The most sessions one `session.summary` names.
pub const MAX_SUMMARY_SESSIONS: usize = 64;

/// [`AgentFacts::role_from`] for a main agent whose role a live ticket's minter gives: observed.
pub const ROLE_FROM_CREDENTIAL: &str = "credential";
/// [`AgentFacts::role_from`] for a main agent no live ticket names: the dev container's credential's
/// role, assumed. The minting grant lives only in the daemon's ticket store, so once a session is
/// idle the database cannot tell a container-credential session from a role-token one.
pub const ROLE_FROM_CONTAINER_DEFAULT: &str = "container_default";

/// A session to summarize, with what its caller read from its checkout.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHint {
    /// The Claude Code session id.
    pub session: String,
    /// The branch its checkout is on, as the caller read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Its repo key (the main checkout's directory name), as the caller read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// An agent a harness ticket says is acting now: one tool call in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAgent {
    /// The Claude Code session.
    pub session: String,
    /// The subagent, or `None` for the main agent.
    pub agent_id: Option<String>,
    /// Its type, as the harness reported it.
    pub agent_type: Option<String>,
    /// The grant that minted the ticket.
    pub minted_by: i64,
}

/// What a session is called: the first rung of the ladder that exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rung", rename_all = "snake_case")]
pub enum SessionName {
    /// The name the operator gave it (`session.rename`).
    Operator {
        /// The name.
        name: String,
    },
    /// The work it coordinates: a session whose claimed tasks fall in two or more groups
    /// ([`Hold::group`]) is named by where that work lands, else by the plan its tasks share.
    Work {
        /// The landing branch of its open claimed work (of its newest claimed work when none is
        /// open); `None` when no claimed task records one, and the plan names it.
        onto: Option<String>,
        /// The newest pull request any of its tasks landing on `onto` records.
        pr: Option<i64>,
        /// The plan its claimed tasks share (the newest claimed task's when they differ), when one
        /// is recorded; with `onto`, for the explanation only.
        plan: Option<TaskRef>,
        /// How many groups its claimed tasks fall in.
        groups: usize,
        /// How many of those still have an open task.
        open: usize,
    },
    /// The task it claims.
    Task {
        /// The task.
        uid: String,
        /// Its title.
        title: String,
        /// How many other tasks it claims ("+N").
        more: usize,
    },
    /// The design prompt it was launched as.
    Prompt {
        /// `discuss`, `play`, `task` or `new`.
        launch: String,
        /// The design.
        design: String,
        /// The design's title.
        design_title: String,
        /// The prompt's recorded title (a *Play*'s plan, a *New prompt*'s first line).
        title: String,
        /// The plan or task it was started on.
        subject: Option<String>,
        /// The start of the passage a *Discuss* was started on, as its prompt recorded it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quote: Option<String>,
    },
    /// Claude Code's own title for it: the operator's `/rename` inside Claude, else the title
    /// Claude generated (the one `claude --resume` lists).
    ClaudeTitle {
        /// The title.
        title: String,
    },
    /// The first line of the operator's first message, until Claude has a title.
    FirstMessage {
        /// That line, cut to fit.
        text: String,
    },
    /// The branch it works on.
    Branch {
        /// The branch.
        branch: String,
    },
    /// Nothing better: its repo and when it started.
    Started {
        /// The repo key, when known.
        repo: Option<String>,
        /// When it first started (Unix ms), when the registry remembers.
        started_at_ms: Option<i64>,
    },
}

impl SessionName {
    /// The name as one line, with a start time as `fmt_time` spells it. The rung is never re-chosen.
    #[must_use]
    pub fn label(&self, fmt_time: impl Fn(i64) -> String) -> String {
        match self {
            Self::Work {
                onto,
                pr,
                plan,
                groups,
                open,
            } => {
                let subject = match (onto, pr, plan) {
                    (Some(o), Some(n), _) => format!("{o} (PR #{n})"),
                    (Some(o), None, _) => o.clone(),
                    (None, _, Some(p)) => format!("Plan: {}", p.title),
                    (None, _, None) => "Work".to_owned(),
                };
                if *open > 0 {
                    format!("{subject} · {open} of {groups} groups open")
                } else {
                    format!("{subject} · {groups} groups")
                }
            }
            Self::Task { title, more, .. } if *more > 0 => format!("{title} +{more}"),
            Self::Operator { name: line }
            | Self::ClaudeTitle { title: line }
            | Self::FirstMessage { text: line }
            | Self::Task { title: line, .. } => line.clone(),
            Self::Prompt {
                launch,
                design_title,
                title,
                quote,
                ..
            } => match (launch.as_str(), quote) {
                ("discuss", Some(q)) => format!("Discuss: {design_title} — \"{q}\""),
                ("discuss", None) => format!("Discuss: {design_title}"),
                ("play", _) => format!("Play: {title}"),
                ("task", _) => format!("Task: {title}"),
                // Never chosen (a *New prompt* is not a name); an older answer's, spelled bare.
                _ => title.clone(),
            },
            Self::Branch { branch } => branch.clone(),
            Self::Started {
                repo,
                started_at_ms,
            } => {
                let who = repo
                    .as_deref()
                    .map_or_else(|| "session".to_owned(), |r| format!("{r} session"));
                match started_at_ms {
                    Some(at) => format!("{who}, started {}", fmt_time(*at)),
                    None => who,
                }
            }
        }
    }
}

/// A toggle of a strategy, with the roles it names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToggleFacts {
    /// Its name (`approves_design`, `lands`).
    pub name: String,
    /// What it grants, in a few words (`approves designs`).
    pub label: String,
    /// The roles that hold it; `operator` always does. A phase-valued toggle is held by its holder
    /// when it names any phase.
    pub roles: Vec<String>,
    /// For a phase-valued toggle (`edits_design`): the phases its holder holds it in. Empty for a
    /// role-valued one, and from an older daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<String>,
}

/// The strategy a task runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyFacts {
    /// Its name: a preset, or `name@version`.
    pub name: String,
    /// Whether the task pinned it at its first move; `false` while it runs the current default.
    pub pinned: bool,
    /// One sentence on why to choose it.
    pub describe: String,
    /// Its execution graph.
    pub graph: String,
    /// The phases the graph passes through when nothing goes back, in order.
    pub phases: Vec<String>,
    /// Its permission toggles.
    pub toggles: Vec<ToggleFacts>,
    /// The review gate's knob: how many consecutive rounds of must-fixes in the same area send the
    /// work to a systemic review.
    pub repeated_rounds: u32,
    /// The area those rounds must share: `file` or `directory`.
    pub repeated_scope: String,
    /// What a design change approved by its own author gets: `refuse`, `mark` or `allow`. `refuse`
    /// from an older daemon, the value it enforced.
    #[serde(default = "refuse")]
    pub self_approval: String,
    /// Where it came from ([`wf::PinFrom`]): `default` (the app default), `session` (a session's
    /// strategy, pinned for [`Self::from_session`]) or `operator` (pinned by hand). `default` from an
    /// older daemon.
    #[serde(default = "from_default")]
    pub from: String,
    /// The session whose strategy it is, when [`Self::from`] is `session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
}

/// [`StrategyFacts::self_approval`] when an older daemon sent none.
fn refuse() -> String {
    crate::workflow::strategy::SelfApproval::Refuse
        .as_str()
        .to_owned()
}

/// [`StrategyFacts::from`] when an older daemon sent none.
fn from_default() -> String {
    wf::PinFrom::Default.as_str().to_owned()
}

/// A task a session holds or is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    /// The task.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its lifecycle status.
    pub status: Option<String>,
    /// Its workflow phase.
    pub phase: Option<String>,
    /// The session holds its claim (else a subagent of the session is only bound to it).
    pub claimed: bool,
    /// When that claim was taken (Unix ms).
    pub claimed_at_ms: Option<i64>,
    /// The session's subagents bound to it.
    pub bound_agents: Vec<String>,
    /// The strategy it runs; `None` when its stored strategy cannot be read (see `unreadable`).
    pub strategy: Option<StrategyFacts>,
    /// Why its strategy could not be read: a stored spec from a newer jkb, say. Refused, never
    /// replaced by a guess.
    pub unreadable: Option<String>,
    /// The branch its work is on: its one `branch=` facet. Absent when it records none (or, never
    /// guessed, several), and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Where that work lands, as most recently recorded ([`transition::land_target`]): a staging or
    /// integration branch. Absent when none is, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onto: Option<String>,
    /// The swarm group it belongs to: its one `swarm-lead=` facet, the group's lead task. Absent
    /// when it has none, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// The newest pull request its history records. Absent when none is, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<i64>,
    /// Its `depends_on` targets that are not yet settled ([`crate::task::is_blocked`]'s rule), in
    /// id order: what it waits on. Absent when none, and from an older daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits_on: Vec<TaskRef>,
    /// When the oldest of those `depends_on` edges was made (Unix ms): how long it has waited on
    /// something, at most. Absent when it waits on nothing, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits_since_ms: Option<i64>,
    /// How many review rounds are recorded for it. Absent when none, and from an older daemon.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub review_rounds: usize,
    /// Why only the operator may approve its design, while it waits in `design_review`
    /// ([`wf::Current::operator_only`]: declared kinds, `undeclared`, a derived `reversal`, `revisit`):
    /// the kind names, in [`crate::workflow::decisions::Reason`] order (security, cost, reversal, flagged,
    /// revisit, undeclared). Empty in any other phase, when the strategy decides alone, and from an
    /// older daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operator_only: Vec<String>,
    /// The group the Work view draws it in, decided here once ([`group_key`]): `lead:<uid>` from its
    /// one `swarm-lead=` facet, else `branch:<branch>` from its one `branch=` facet, else
    /// `task:<uid>`. Empty from an older daemon, whose client derives it the same way.
    #[serde(default)]
    pub group: String,
    /// The session's subagents bound to its group's lead, when the lead is another task: a swarm's
    /// implementer binds to the lead alone (a binding names one task), and works every task of the
    /// group. [`Self::bound_agents`] still means exactly "bound to this task". Absent when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_agents: Vec<String>,
    /// The newest thing that happened on the task, by anyone (Unix ms): a workflow move, a status
    /// move, a review round, a binding, its claim, or a claim taken, released or reclaimed (the
    /// changelog's, which outlive the claim). Absent when none is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touched_ms: Option<i64>,
    /// The open tasks, in any session, with an unsettled `depends_on` edge to this one: what it holds
    /// up ([`crate::task::is_blocked`]'s rule read the other way), in id order. Empty when this task is
    /// settled itself. Absent when none, and from an older daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<TaskRef>,
    /// When it entered its current workflow phase (Unix ms): the newest workflow move into that
    /// phase from another, which a status-only move leaves alone. For a hold whose record lags
    /// ([`Self::lag`]), its newest status move instead, since that is where the view draws it. Absent
    /// when neither is recorded, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_since_ms: Option<i64>,
    /// Its status is past what its workflow phase allows ([`RecordLag`]): the status was moved by
    /// hand and the workflow record was not moved with it. Absent when they agree, and from an older
    /// daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag: Option<RecordLag>,
    /// Earlier work, not held now ([`is_earlier`]): the session does not claim it, and nothing has
    /// happened on it since the session's current process started. Absent when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub earlier: bool,
    /// Where it stands at a glance ([`crate::work_state`]): being worked on now, claimed, or
    /// waiting. Absent for a settled task, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<crate::work_state::WorkState>,
    /// Whether the session's strategy (its grant) applies to this task now, and why not when it does
    /// not ([`HoldGrant`]). Absent outside a session's card, for a session with no strategy, and from
    /// an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<HoldGrant>,
}

/// A hold whose status is past what its workflow phase allows: `needs_review` while the phase is
/// still `design`, `design_review` or `implement`, or `done` while it is not `landed`. The status was
/// moved by hand (an `override`) and no workflow event fired with it, so the phase is a record
/// behind. The Work view draws the step the status implies, with a mark that says so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordLag {
    /// The status that is ahead.
    pub status: String,
    /// The step that status implies: `review` or `landed`.
    pub implied: String,
}

/// [`Hold::lag`] for a task at `status` in `phase`: `None` when they agree, or either is unknown.
#[must_use]
pub fn record_lag(status: Option<&str>, phase: Option<&str>) -> Option<RecordLag> {
    let status = status?;
    let implied = match (status, phase?) {
        ("needs_review", "design" | "design_review" | "implement") => "review",
        ("done", p) if p != "landed" => "landed",
        _ => return None,
    };
    Some(RecordLag {
        status: status.to_owned(),
        implied: implied.to_owned(),
    })
}

/// When a task entered `phase`, from its workflow history (oldest first): the newest row into `phase`
/// from another phase (or from none), so a row that stays in the phase (a strategy set, say) does not
/// restart it. `None` when the newest row is not into `phase`, or there is none.
fn entered_phase_ms(history: &[wf::WorkflowRow], phase: &str) -> Option<i64> {
    for r in history.iter().rev() {
        if r.to_phase != phase {
            return None;
        }
        if r.from_phase.as_deref() != Some(phase) {
            return crate::trace::spool::iso_ms(&r.at);
        }
    }
    None
}

/// Whether a session's grant applies to one task it holds, as its card says it
/// ([`crate::workflow::store::current_for`] for the session's main agent, read now).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldGrant {
    /// It applies.
    pub applies: bool,
    /// Why not, when it does not: `unusable`, `out_of_scope`, `landing_out_of_scope`, `hand_pinned`,
    /// `held_elsewhere` or `operator_decisions` ([`wf::GrantMiss::as_str`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// That reason in a few words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub describe: Option<String>,
    /// The toggles in effect for the session's main agent when it applies: the task's own, widened
    /// by the grant. Empty when it does not apply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toggles: Vec<ToggleFacts>,
}

/// A session's strategy, as its card shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGrantFacts {
    /// The strategy chosen.
    pub strategy: String,
    /// What it resolved from when it was set (`name` or `name@version`); absent for a choice that
    /// grants nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The repositories it applies in; empty for a choice that grants nothing.
    pub repos: Vec<String>,
    /// When it was set.
    pub set_at: String,
    /// Why it grants nothing, when it does not: a choice made before scopes existed ("needs a
    /// scope"), or one this jkb cannot read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inert: Option<String>,
}

/// Whether a hold is earlier work: unclaimed, and untouched since `process_started_ms` (the
/// session's current process's start, else its last process's). A hold of a session the registry
/// knows no process of is never earlier: there is no "since" to judge by. The coordinator's ruling
/// (review round 1, 2026-12-17): told apart by time, from the session's own records, so a design
/// this process approved, or one a finished designer of it just submitted, stays the session's work,
/// and only what an earlier process left behind goes apart.
fn is_earlier(claimed: bool, touched_ms: Option<i64>, process_started_ms: Option<i64>) -> bool {
    match process_started_ms {
        Some(start) => !claimed && touched_ms.is_none_or(|t| t < start),
        None => false,
    }
}

/// What [`hold`] reads of a task's own history, read for every hold of a summary (or a board) at once
/// ([`HoldFacts::read_many`]): a fixed number of statements however many holds, where reading them
/// per hold cost six reads a hold, one of them the task's whole transition history deserialized to
/// find its newest pull request number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HoldFacts {
    /// [`Hold::touched_ms`].
    pub touched_ms: Option<i64>,
    /// [`Hold::onto`]: [`transition::land_target`].
    pub onto: Option<String>,
    /// [`Hold::pr`].
    pub pr: Option<i64>,
    /// [`Hold::waits_on`].
    pub waits_on: Vec<TaskRef>,
    /// [`Hold::waits_since_ms`].
    pub waits_since_ms: Option<i64>,
    /// [`Hold::blocks`].
    pub blocks: Vec<TaskRef>,
    /// Its newest status move (Unix ms): a status transition that changed the status. What
    /// [`Hold::phase_since_ms`] is for a hold whose record lags.
    pub status_moved_ms: Option<i64>,
}

impl HoldFacts {
    /// Each of `ids`' facts, by id: six statements plus two item reads, whatever the number of ids.
    /// An id with none of them recorded has the default (no facts), as an absent one would.
    ///
    /// # Errors
    /// A database error.
    pub fn read_many(conn: &Connection, ids: &[ItemId]) -> Result<HashMap<ItemId, Self>> {
        let mut out: HashMap<ItemId, Self> = HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        for (id, at) in touched_many(conn, ids)? {
            out.entry(id).or_default().touched_ms = Some(at);
        }
        for (id, onto) in transition::land_target_many(conn, ids)? {
            out.entry(id).or_default().onto = Some(onto);
        }
        for (id, pr) in transition::newest_pr_many(conn, ids)? {
            out.entry(id).or_default().pr = Some(pr);
        }
        for (id, (waits, since)) in waits_on_many(conn, ids)? {
            let f = out.entry(id).or_default();
            f.waits_on = waits;
            f.waits_since_ms = since;
        }
        for (id, blocks) in blocks_many(conn, ids)? {
            out.entry(id).or_default().blocks = blocks;
        }
        for (id, at) in status_moved_many(conn, ids)? {
            out.entry(id).or_default().status_moved_ms = Some(at);
        }
        Ok(out)
    }
}

/// Each strategy source's description ([`wf::describe_of`]), read once per source in one batch of
/// holds: most of a session's holds run the same preset.
#[derive(Debug, Default)]
pub struct Describes(std::cell::RefCell<HashMap<String, String>>);

impl Describes {
    fn of(&self, conn: &Connection, cur: &wf::Current) -> Result<String> {
        if let Some(d) = self.0.borrow().get(&cur.source) {
            return Ok(d.clone());
        }
        let d =
            wf::describe_of(conn, &cur.source)?.unwrap_or_else(|| wf::undescribed(cur.spec.graph));
        self.0.borrow_mut().insert(cur.source.clone(), d.clone());
        Ok(d)
    }
}

/// [`Hold::touched_ms`] for each of `ids` that has one, in one statement: the per-task read
/// ([`touched`], kept as the tests' reference) grouped by item.
///
/// The changelog arm reads only the claim-family rows, from the partial index of exactly those
/// (`idx_changelog_claims`, V067): its `op` term is the index's predicate written as literals, since
/// a bound parameter cannot satisfy a partial index's `WHERE`. Searched by the entity index instead,
/// it read every change ever logged against each held task to keep these.
fn touched_many(conn: &Connection, ids: &[ItemId]) -> Result<HashMap<ItemId, i64>> {
    let rows = conn
        .prepare_cached(&touched_many_sql())?
        .query_map(
            rusqlite::params![
                crate::sql::json_ids(ids.iter().map(|i| i.get())),
                Entity::ITEMS.as_str(),
            ],
            |r| Ok((ItemId::new(r.get(0)?), r.get::<_, Option<i64>>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, at)| at.map(|at| (id, at)))
        .collect())
}

/// [`touched_many`]'s statement: `?1` the ids as a JSON array, `?2` the items entity.
pub(crate) fn touched_many_sql() -> String {
    format!(
        "SELECT id, max(t) FROM (
            SELECT item_id AS id, {w} AS t FROM workflow_transitions
             WHERE item_id IN (SELECT value FROM json_each(?1))
            UNION ALL SELECT item_id, {s} FROM task_transitions
             WHERE item_id IN (SELECT value FROM json_each(?1))
            UNION ALL SELECT item_id, {r} FROM reviews
             WHERE item_id IN (SELECT value FROM json_each(?1))
            UNION ALL SELECT item_id, {b} FROM agent_bindings
             WHERE item_id IN (SELECT value FROM json_each(?1))
            UNION ALL SELECT id, {c} FROM items
             WHERE id IN (SELECT value FROM json_each(?1))
            UNION ALL SELECT CAST(entity_id AS INTEGER), {l} FROM changelog
             WHERE entity_type = ?2 AND {claims}
               AND entity_id IN (SELECT CAST(value AS TEXT) FROM json_each(?1)))
          GROUP BY id",
        w = ms("at"),
        s = ms("at"),
        r = ms("at"),
        b = ms("bound_at"),
        c = ms("claimed_at"),
        l = ms("ts"),
        claims = claim_ops_term(),
    )
}

/// The claim-family `op` term, as literals: `idx_changelog_claims`'s predicate (V067) word for word,
/// formatted from the ops' own names (code, never a value), so the planner can use the index.
pub(crate) fn claim_ops_term() -> String {
    format!(
        "op IN ('{}', '{}', '{}')",
        Op::Claim.as_str(),
        Op::Release.as_str(),
        Op::Reclaim.as_str()
    )
}

/// What a hold waits on, and since when: [`Hold::waits_on`] and [`Hold::waits_since_ms`].
type Waits = (Vec<TaskRef>, Option<i64>);

/// [`Hold::waits_on`] and [`Hold::waits_since_ms`] for each of `ids` that waits on something: one
/// edge read and one item read.
fn waits_on_many(conn: &Connection, ids: &[ItemId]) -> Result<HashMap<ItemId, Waits>> {
    let edges = conn
        .prepare_cached(&format!(
            "SELECT src_item_id, dst_item_id, {made} FROM edges
              WHERE type = 'depends_on' AND src_item_id IN (SELECT value FROM json_each(?1))
              ORDER BY src_item_id, dst_item_id",
            made = ms("created_at"),
        ))?
        .query_map([crate::sql::json_ids(ids.iter().map(|i| i.get()))], |r| {
            Ok((
                ItemId::new(r.get(0)?),
                ItemId::new(r.get(1)?),
                r.get::<_, Option<i64>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let deps: Vec<ItemId> = edges
        .iter()
        .map(|(_, d, _)| *d)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let metas = item::get_many(conn, &deps)?;
    let mut out: HashMap<ItemId, Waits> = HashMap::new();
    for (src, dst, made) in edges {
        let Some(m) = metas.get(&dst) else { continue };
        if jkb_types::TaskStatus::is_terminal_str(m.status.as_deref()) {
            continue;
        }
        let (waits, since) = out.entry(src).or_default();
        waits.push(TaskRef {
            uid: m.uid.clone(),
            title: item::title_of(m),
        });
        *since = match (*since, made) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    Ok(out)
}

/// [`Hold::blocks`] for each of `ids` that holds something up: one edge read (the reverse edges,
/// from `idx_edges_dst`, kept only while the held task itself is unsettled) and one item read.
fn blocks_many(conn: &Connection, ids: &[ItemId]) -> Result<HashMap<ItemId, Vec<TaskRef>>> {
    let edges = conn
        .prepare_cached(concat!(
            "SELECT e.dst_item_id, e.src_item_id FROM edges e JOIN items d ON d.id = e.dst_item_id
              WHERE e.type = 'depends_on' AND e.dst_item_id IN (SELECT value FROM json_each(?1))
                AND ",
            jkb_types::sql_not_terminal!("d.status"),
            "
              ORDER BY e.dst_item_id, e.src_item_id",
        ))?
        .query_map([crate::sql::json_ids(ids.iter().map(|i| i.get()))], |r| {
            Ok((ItemId::new(r.get(0)?), ItemId::new(r.get(1)?)))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let dependents: Vec<ItemId> = edges
        .iter()
        .map(|(_, s)| *s)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let metas = item::get_many(conn, &dependents)?;
    let mut out: HashMap<ItemId, Vec<TaskRef>> = HashMap::new();
    for (dst, src) in edges {
        let Some(m) = metas.get(&src) else { continue };
        if jkb_types::TaskStatus::is_terminal_str(m.status.as_deref()) {
            continue;
        }
        out.entry(dst).or_default().push(TaskRef {
            uid: m.uid.clone(),
            title: item::title_of(m),
        });
    }
    Ok(out)
}

/// [`HoldFacts::status_moved_ms`] for each of `ids` that has one, in one statement.
fn status_moved_many(conn: &Connection, ids: &[ItemId]) -> Result<HashMap<ItemId, i64>> {
    let rows = conn
        .prepare_cached(&format!(
            "SELECT item_id, {at} FROM task_transitions
              WHERE item_id IN (SELECT value FROM json_each(?1))
                AND from_status IS NOT to_status
              GROUP BY item_id",
            at = ms("max(at)"),
        ))?
        .query_map([crate::sql::json_ids(ids.iter().map(|i| i.get()))], |r| {
            Ok((ItemId::new(r.get(0)?), r.get::<_, Option<i64>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, at)| at.map(|at| (id, at)))
        .collect())
}

/// The newest thing that happened on `task` (Unix ms): [`Hold::touched_ms`]. The per-task reference
/// [`touched_many`] is held to.
#[cfg(test)]
fn touched(conn: &Connection, task: ItemId) -> Result<Option<i64>> {
    let sql = format!(
        "SELECT max(t) FROM (
            SELECT {w} AS t FROM workflow_transitions WHERE item_id = ?1
            UNION ALL SELECT {s} FROM task_transitions WHERE item_id = ?1
            UNION ALL SELECT {r} FROM reviews WHERE item_id = ?1
            UNION ALL SELECT {b} FROM agent_bindings WHERE item_id = ?1
            UNION ALL SELECT {c} FROM items WHERE id = ?1
            UNION ALL SELECT {l} FROM changelog
                WHERE entity_type = ?2 AND entity_id = ?3 AND op IN (?4, ?5, ?6))",
        w = ms("at"),
        s = ms("at"),
        r = ms("at"),
        b = ms("bound_at"),
        c = ms("claimed_at"),
        l = ms("ts"),
    );
    // The claim column above is the live claim only: a release NULLs it, so a claim taken and let go
    // (or reclaimed) leaves its trace in the changelog alone.
    Ok(conn.prepare_cached(&sql)?.query_row(
        rusqlite::params![
            task.get(),
            Entity::ITEMS.as_str(),
            task.get().to_string(),
            Op::Claim.as_str(),
            Op::Release.as_str(),
            Op::Reclaim.as_str(),
        ],
        |r| r.get::<_, Option<i64>>(0),
    )?)
}

/// When the session's current process started: the newest first start of a process that has not
/// ended, else the first start of the process that ended last. A process's FIRST start
/// ([`claude_session::HolderRow::process_started_at`]), never its last: a compaction or a `/clear`
/// is a new `SessionStart` from the same process, and judged by it everything the process did before
/// would be earlier work. `None` when the registry holds no start.
fn process_start(conn: &Connection, session: &str) -> Result<Option<i64>> {
    let rows = claude_session::holders(conn, session)?;
    let live = rows
        .iter()
        .filter(|h| h.ended_at.is_none())
        .filter_map(|h| h.process_started_at)
        .max();
    Ok(live.or_else(|| {
        rows.iter()
            .filter(|h| h.ended_at.is_some())
            .max_by_key(|h| h.ended_at)
            .and_then(|h| h.process_started_at)
    }))
}

/// The key a hold's group is drawn under: its swarm lead, else its branch, else the task alone.
fn group_key(uid: &str, lead: Option<&str>, branch: Option<&str>) -> String {
    match (lead, branch) {
        (Some(l), _) => format!("lead:{l}"),
        (None, Some(b)) => format!("branch:{b}"),
        (None, None) => format!("task:{uid}"),
    }
}

/// Whether a hold's work is finished: landed or cancelled, by its phase or its status — the Work
/// view's rule for a finished row.
fn finished(h: &Hold) -> bool {
    matches!(h.phase.as_deref(), Some("landed" | "cancelled"))
        || matches!(h.status.as_deref(), Some("done" | "cancelled"))
}

/// `serde`'s skip for a count of nothing.
#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// The facet naming a task's swarm group by its lead task (the coordinator's `swarm-lead=`).
pub const FACET_SWARM_LEAD: &str = "swarm-lead";

/// One agent acting in a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFacts {
    /// The subagent, or `None` for the session's main agent.
    pub agent_id: Option<String>,
    /// Its type, as its ticket or its records name it.
    pub agent_type: Option<String>,
    /// The role it acts as; `None` for an untyped or unmapped subagent, which holds no role.
    pub role: Option<String>,
    /// Where that role comes from: `credential` (the grant minting the session's live ticket —
    /// observed), `container_default` (no live ticket names the minter, so the role is the dev
    /// container's credential's — assumed: a session started with a role token acts as that token's
    /// role on its next call), `agent_type` (the operator's agent-type map), or `none`.
    pub role_from: String,
    /// The grant the role comes from, for the main agent.
    pub grant: Option<i64>,
    /// The task it is bound to.
    pub task: Option<String>,
    /// That task's title.
    pub task_title: Option<String>,
    /// A ticket of its is live now: it is making a tool call.
    pub live: bool,
    /// Its newest recorded step (Unix ms): a workflow move, review round, status transition or run
    /// request it wrote. A subagent that reads and reports (a code reviewer) or has not yet made its
    /// first write has none; [`Self::last_active_ms`] still says it is at work.
    pub last_event_ms: Option<i64>,
    /// When a subagent was first seen (Unix ms): its start, else the first of its tool calls jkb
    /// heard (`claude_session::SubagentActivity::started_at`). `None` for the main agent and for a
    /// subagent jkb knows only from a binding or a run request.
    #[serde(default)]
    pub started_ms: Option<i64>,
    /// The newest moment jkb recorded it at work (Unix ms): the latest of its recorded activity
    /// (`claude_session::SubagentActivity::last_active`, its start or its latest resume), when it was
    /// last heard from (`last_seen`, its newest tool call's hook event, to within a minute) and
    /// [`Self::last_event_ms`]; the main agent's is its newest step. Set for every subagent jkb heard
    /// start, so a running one never reads as never active.
    #[serde(default)]
    pub last_active_ms: Option<i64>,
    /// When it finished (Unix ms), or `None` while it runs: a subagent's recorded end (its
    /// `SubagentStop`, or its session's last process end, `claude_session::end_open_subagents`)
    /// unless it was active again after it (`claude_session::subagent_active`), else its session's
    /// end; the main agent's is its session's end. A subagent with none of those, in no tool call now,
    /// and unheard for [`super::SUBAGENT_QUIET_AFTER_MS`] reads as ended when it was last heard from:
    /// its stop was lost (the hook is fail-open) or its parent's `TaskStop` killed it, and jkb hears
    /// every tool call of a working one (`claude_session::SubagentActivity::last_seen`), so it is not
    /// drawn as running for ever (measured 2026-12-22: five of the seven subagents one session drew
    /// as running had been gone for 90 minutes to two days).
    pub ended_ms: Option<i64>,
    /// Which of those readings [`Self::ended_ms`] is: set exactly when it is, so a reader can tell a
    /// recorded stop from a session's end and from a quiet-bound reading. `None` from an older jkb.
    #[serde(default)]
    pub ended_from: Option<EndedFrom>,
}

/// Where an agent's [`AgentFacts::ended_ms`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndedFrom {
    /// A recorded end of its own: its `SubagentStop`, or its session's last process end
    /// (`claude_session::end_open_subagents`), with no activity recorded after it.
    Recorded,
    /// Its session's end: always the main agent's, and a subagent's with no recorded end of its own
    /// (or one it was active again after).
    Session,
    /// Not recorded at all: a subagent unheard for [`super::SUBAGENT_QUIET_AFTER_MS`], read as ended
    /// when it was last heard from (its stop was lost, or its parent's `TaskStop` killed it).
    Quiet,
}

impl EndedFrom {
    /// The form `--json` carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recorded => "recorded",
            Self::Session => "session",
            Self::Quiet => "quiet",
        }
    }
}

/// One session, summarized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCard {
    /// The session at a glance (state, directory, claims, newest event, stalled).
    pub summary: SessionSummary,
    /// What it is called.
    pub name: SessionName,
    /// The branch its checkout is on, as its caller read it; never taken from its tasks.
    pub branch: Option<String>,
    /// The repo key: its caller's reading, else the one its tasks record.
    pub repo: Option<String>,
    /// Its design prompt, when a launch recorded one.
    pub prompt: Option<String>,
    /// The tasks it claims, then those only its subagents are bound to.
    pub holds: Vec<Hold>,
    /// Its main agent first, then its subagents by id.
    pub agents: Vec<AgentFacts>,
    /// The strategy the operator chose for its work ([`crate::claude_session::strategy`]), or
    /// `None` for the app default (and from an older daemon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// That strategy as a grant: its scope, when it was set, and whether it grants anything
    /// ([`SessionGrantFacts`]). Absent for the app default, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<SessionGrantFacts>,
    /// When its current process started (else its last process's start), the "since" a hold is
    /// judged earlier by ([`Hold::earlier`]). Absent when the registry holds none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_started_ms: Option<i64>,
    /// The designs this session approved without the operator, newest first
    /// ([`crate::workflow::approvals::rows`]): what the header counts. Empty from an older daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved: Vec<crate::workflow::approvals::ApprovalRef>,
    /// Where its "work autonomously" toggle stands ([`crate::autonomy::watch`]).
    /// Absent from an older daemon, which has no toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy: Option<crate::claude_session::autonomy_view::Watch>,
}

/// `session.summary`: `hints`' sessions, in the order asked (when `hints` is empty, the live sessions
/// the registry holds, by id, the first [`MAX_SUMMARY_SESSIONS`] of them), named, with their holds
/// and agents, judged at `now_ms`. `live` is the harness tickets live now (a daemon's; empty for an
/// in-process caller).
///
/// # Errors
/// [`crate::Error::Types`] (validation) for a malformed session id or more than
/// [`MAX_SUMMARY_SESSIONS`]; a database error.
pub fn summaries(
    conn: &crate::Conn<'_>,
    hints: &[SessionHint],
    live: &[LiveAgent],
    now_ms: i64,
) -> Result<Vec<SessionCard>> {
    let mut out = cards(conn, hints, live, now_ms)?;
    // Exec's, through its slot: without it every card's toggle is absent.
    if let Some(exec) = conn.registry().get(&crate::claude_session::SESSION_EXEC) {
        let watches = exec.autonomy_watches(conn, &out, now_ms)?;
        for (c, watch) in out.iter_mut().zip(watches) {
            c.autonomy = Some(watch);
        }
    }
    Ok(out)
}

/// [`summaries`] without each card's [`SessionCard::autonomy`]: what the toggle's own idle reading
/// (`crate::autonomy::facts`) reads a session's subagents, claims and repo from, so the two
/// apply one rule.
///
/// # Errors
/// As [`summaries`].
pub(crate) fn cards(
    conn: &crate::Conn<'_>,
    hints: &[SessionHint],
    live: &[LiveAgent],
    now_ms: i64,
) -> Result<Vec<SessionCard>> {
    if hints.len() > MAX_SUMMARY_SESSIONS {
        return Err(invalid(format!(
            "at most {MAX_SUMMARY_SESSIONS} sessions a summary"
        )));
    }
    for h in hints {
        if !is_session_id(&h.session) {
            return Err(invalid(format!(
                "`{}` is not a Claude Code session id",
                h.session
            )));
        }
    }
    let hints: Vec<SessionHint> = if hints.is_empty() {
        let mut live_ids = BTreeSet::new();
        for row in claude_session::list(conn, false, None)?.rows {
            live_ids.insert(row.session);
        }
        live_ids
            .into_iter()
            .take(MAX_SUMMARY_SESSIONS)
            .map(|session| SessionHint {
                session,
                ..SessionHint::default()
            })
            .collect()
    } else {
        hints.to_vec()
    };
    let bindings = Bindings::read(conn)?;
    let held = super::held_claims(conn, None)?;
    let last = last_events(conn, &bindings, &held)?;
    let (claims, _) = split_claims(&bindings, &held);
    let container = container_grant(conn)?;
    let activity = Activity::read(conn)?;
    // First pass: every card's holds, so what is read per hold is read once for all of them — the
    // work states over the held tasks alone, never every unfinished task in the database.
    let orders: Vec<HoldOrder> = hints
        .iter()
        .map(|h| {
            let mine: Vec<&Held> = claims.get(&h.session).cloned().unwrap_or_default();
            HoldOrder::of(&mine, bound_of(&bindings, &h.session))
        })
        .collect();
    let held_ids: BTreeSet<ItemId> = orders
        .iter()
        .flat_map(|o| o.order.iter().copied())
        .collect();
    let held_vec: Vec<ItemId> = held_ids.iter().copied().collect();
    let batch = Batch {
        work: crate::work_state::for_tasks(conn, &held_ids, live)?,
        facts: HoldFacts::read_many(conn, &held_vec)?,
        describes: Describes::default(),
        owners: held.iter().map(|h| (h.id, h.owner.as_str())).collect(),
        bindings: &bindings,
    };
    hints
        .iter()
        .zip(orders)
        .map(|(h, order)| {
            card(
                conn,
                order,
                h,
                live,
                container.as_ref(),
                &activity,
                last.get(&h.session).copied(),
                now_ms,
                &batch,
            )
        })
        .collect()
}

/// What [`summaries`] reads once for every card's holds.
struct Batch<'a> {
    work: HashMap<ItemId, crate::work_state::WorkState>,
    facts: HashMap<ItemId, HoldFacts>,
    describes: Describes,
    /// Every held claim's claimant, by task: what a session's grant asks of a hold's claim.
    owners: HashMap<ItemId, &'a str>,
    /// The subagent bindings, which say which sessions a claimant speaks for.
    bindings: &'a Bindings,
}

/// `session`'s subagent bindings: (agent, task).
fn bound_of(bindings: &Bindings, session: &str) -> Vec<(String, ItemId)> {
    bindings
        .by_session
        .get(session)
        .cloned()
        .unwrap_or_default()
}

/// A card's holds, in the order it lists them: claimed tasks first, in claim order, then tasks only a
/// subagent is bound to.
struct HoldOrder {
    /// How many claims the session holds.
    claims: usize,
    order: Vec<ItemId>,
    claimed_at: HashMap<ItemId, Option<i64>>,
    bound: Vec<(String, ItemId)>,
}

impl HoldOrder {
    fn of(mine: &[&Held], bound: Vec<(String, ItemId)>) -> Self {
        let mut order: Vec<ItemId> = Vec::new();
        let mut claimed_at: HashMap<ItemId, Option<i64>> = HashMap::new();
        for h in mine {
            if !order.contains(&h.id) {
                order.push(h.id);
            }
            claimed_at.insert(h.id, h.at_ms);
        }
        for (_, id) in &bound {
            if !order.contains(id) {
                order.push(*id);
            }
        }
        Self {
            claims: mine.len(),
            order,
            claimed_at,
            bound,
        }
    }
}

/// The dev container's live credential: what mints a session's tickets, and so the main agent's role.
fn container_grant(conn: &Connection) -> Result<Option<roles::GrantRow>> {
    Ok(roles::list(conn, None, false)?
        .into_iter()
        .find(|g| g.container))
}

#[allow(clippy::too_many_arguments)] // one card's inputs, read once for the batch
#[allow(clippy::too_many_lines)] // one card's facts, each read where it is set
fn card(
    conn: &Connection,
    holds_in: HoldOrder,
    hint: &SessionHint,
    live: &[LiveAgent],
    container: Option<&roles::GrantRow>,
    activity: &Activity,
    attributed_last: Option<i64>,
    now_ms: i64,
    batch: &Batch,
) -> Result<SessionCard> {
    let session = hint.session.as_str();
    let summary = summarize(conn, session, holds_in.claims, attributed_last, now_ms)?;
    let process_started_ms = process_start(conn, session)?;
    let HoldOrder {
        order,
        claimed_at,
        bound,
        ..
    } = holds_in;
    let metas = item::get_many(conn, &order)?;
    let tags = tag::applications_for(conn, &order)?;
    let reviews = crate::reviews::state_for(conn, &order)?;
    let grant_row = claude_session::strategy::row(conn, session)?;
    let mut built: Vec<(ItemId, Hold, Option<wf::Current>)> = Vec::new();
    for id in &order {
        let Some(meta) = metas.get(id) else { continue };
        let (mut h, cur) = hold_and_current(
            conn,
            *id,
            meta,
            claimed_at.get(id).copied(),
            &bound,
            tags.get(id),
            reviews.get(id).map_or(0, |r| r.namespaces.len()),
            process_started_ms,
            batch.facts.get(id).cloned().unwrap_or_default(),
            &batch.describes,
        )?;
        h.work = batch.work.get(id).cloned();
        built.push((*id, h, cur));
    }
    if let Some(row) = &grant_row {
        // Each readable hold's grant from the strategy its hold read and the grant read above: the
        // repositories in one read for all of them, the claims from the batch.
        let repos = match &row.grant {
            Ok(_) => crate::plan::repos_of_tasks(
                conn,
                &built
                    .iter()
                    .filter(|(_, _, cur)| cur.is_some())
                    .map(|(id, _, _)| *id)
                    .collect::<Vec<_>>(),
            )?,
            Err(_) => HashMap::new(),
        };
        for (id, h, cur) in &mut built {
            if let Some(cur) = cur.take() {
                let repo = repos.get(id).cloned().flatten();
                h.grant = Some(hold_grant_of(cur, &row.grant, *id, repo, batch)?);
            }
        }
    }
    let holds: Vec<Hold> = built.into_iter().map(|(_, h, _)| h).collect();

    // The repo the tasks record, for a caller that read nothing: the one value the claimed tier
    // records, else the one the bound tier does. Never the branch: see the module's doc.
    let recorded = |facet: &str| -> Option<String> {
        for claimed in [true, false] {
            let values: BTreeSet<&str> = order
                .iter()
                .filter(|id| claimed_at.contains_key(id) == claimed)
                .flat_map(|id| tags.get(id).map(Vec::as_slice).unwrap_or_default())
                .filter(|(f, _)| f == facet)
                .map(|(_, v)| v.as_str())
                .collect();
            if values.len() == 1 {
                return values.into_iter().next().map(str::to_owned);
            }
            if !values.is_empty() {
                return None;
            }
        }
        None
    };
    let branch = hint.branch.clone();
    let repo = hint.repo.clone().or_else(|| recorded(FACET_REPO));

    let prompt = prompts::of_session(conn, session)?;
    let name = name_of(
        conn,
        session,
        &holds,
        prompt.as_ref(),
        branch.as_deref(),
        repo.as_deref(),
        summary.started_at_ms,
    )?;
    let agents = agents(
        conn, session, &bound, live, container, activity, &metas, now_ms,
    )?;
    Ok(SessionCard {
        summary,
        name,
        branch,
        repo,
        prompt: prompt.map(|p| p.uid),
        holds,
        agents,
        strategy: grant_row.as_ref().map(|r| r.strategy.clone()),
        grant: grant_row.map(|r| match r.grant {
            Ok(g) => SessionGrantFacts {
                strategy: r.strategy,
                source: Some(g.source),
                repos: g.repos,
                set_at: r.set_at,
                inert: None,
            },
            Err(why) => SessionGrantFacts {
                strategy: r.strategy,
                source: None,
                repos: Vec::new(),
                set_at: r.set_at,
                inert: Some(why),
            },
        }),
        process_started_ms,
        approved: crate::workflow::approvals::rows(
            conn,
            &crate::workflow::approvals::Filter {
                session: Some(session.to_owned()),
                limit: crate::workflow::approvals::MAX_LIMIT,
                ..crate::workflow::approvals::Filter::default()
            },
        )?,
        autonomy: None,
    })
}

/// One task as a [`Hold`]: **the one builder**, which a session's card and the work board's card
/// ([`crate::board`]) both call, so a card and a session's hold cannot drift.
///
/// - `claim`: `Some(claimed_at_ms)` when the claim is held (by the session, for a session's card; by
///   anyone, for the board's), `None` when it is not.
/// - `bound`: the session's subagent bindings (agent, task); empty outside a session.
/// - `tags`: the task's tag applications ([`tag::applications_for`]).
/// - `review_rounds`: how many review rounds are recorded for it.
/// - `process_started_ms`: the "since" [`Hold::earlier`] is judged by; `None` outside a session,
///   which makes no hold earlier.
/// - `facts`: its history's facts, read with every other hold's ([`HoldFacts::read_many`]).
/// - `describes`: the strategy descriptions read so far in this batch.
///
/// A strategy that cannot be read is reported in [`Hold::unreadable`], never guessed.
///
/// # Errors
/// A database error.
#[allow(clippy::too_many_arguments)] // one hold's inputs, each read once for a batch by its caller
pub fn hold(
    conn: &Connection,
    id: ItemId,
    meta: &item::ItemMeta,
    claim: Option<Option<i64>>,
    bound: &[(String, ItemId)],
    tags: Option<&Vec<(String, String)>>,
    review_rounds: usize,
    process_started_ms: Option<i64>,
    facts: HoldFacts,
    describes: &Describes,
) -> Result<Hold> {
    Ok(hold_and_current(
        conn,
        id,
        meta,
        claim,
        bound,
        tags,
        review_rounds,
        process_started_ms,
        facts,
        describes,
    )?
    .0)
}

/// [`hold`], and the task's own strategy it read ([`wf::current`]): `None` when that cannot be read
/// (the hold's [`Hold::unreadable`] says why). A session's card answers each hold's grant from it.
#[allow(clippy::too_many_arguments)] // as `hold`
#[allow(clippy::option_option)] // `hold`'s `claim`, passed through unchanged
fn hold_and_current(
    conn: &Connection,
    id: ItemId,
    meta: &item::ItemMeta,
    claim: Option<Option<i64>>,
    bound: &[(String, ItemId)],
    tags: Option<&Vec<(String, String)>>,
    review_rounds: usize,
    process_started_ms: Option<i64>,
    facts: HoldFacts,
    describes: &Describes,
) -> Result<(Hold, Option<wf::Current>)> {
    let (phase, strategy, unreadable, current) = match wf::current(conn, id) {
        Ok(cur) => (
            Some(cur.phase.as_str().to_owned()),
            Some(strategy_facts(&cur, describes.of(conn, &cur)?)),
            None,
            Some(cur),
        ),
        Err(crate::Error::Types(e)) => (None, None, Some(e.to_string()), None),
        Err(e) => return Err(e),
    };
    let branch = only(tags, FACET_BRANCH);
    let lead = only(tags, FACET_SWARM_LEAD);
    // The lead's binding names the group: the session's subagents bound to the lead, when the
    // lead is another task (on the lead itself they are its `bound_agents`).
    let group_agents = match lead.as_deref().filter(|l| *l != meta.uid) {
        Some(l) => match item::id_for_uid(conn, l)? {
            Some(lead_id) => bound
                .iter()
                .filter(|(_, b)| *b == lead_id)
                .map(|(a, _)| a.clone())
                .collect(),
            None => Vec::new(),
        },
        None => Vec::new(),
    };
    let HoldFacts {
        touched_ms,
        onto,
        pr,
        waits_on,
        waits_since_ms,
        blocks,
        status_moved_ms,
    } = facts;
    let lag = record_lag(meta.status.as_deref(), phase.as_deref());
    let phase_since_ms = if lag.is_some() {
        status_moved_ms
    } else {
        match (&current, phase.as_deref()) {
            (Some(cur), Some(p)) => entered_phase_ms(&cur.history, p),
            _ => None,
        }
    };
    // Read from the history `current` already holds: no statement of its own.
    let operator_only = match &current {
        Some(cur) if cur.phase == crate::workflow::Phase::DesignReview => cur
            .operator_only()
            .iter()
            .map(|r| r.as_str().to_owned())
            .collect(),
        _ => Vec::new(),
    };
    let hold = Hold {
        group: group_key(&meta.uid, lead.as_deref(), branch.as_deref()),
        group_agents,
        touched_ms,
        blocks,
        phase_since_ms,
        lag,
        earlier: is_earlier(claim.is_some(), touched_ms, process_started_ms),
        uid: meta.uid.clone(),
        title: item::title_of(meta),
        status: meta.status.clone(),
        phase,
        claimed: claim.is_some(),
        claimed_at_ms: claim.flatten(),
        bound_agents: bound
            .iter()
            .filter(|(_, b)| *b == id)
            .map(|(a, _)| a.clone())
            .collect(),
        strategy,
        unreadable,
        branch,
        onto,
        lead,
        pr,
        waits_on,
        waits_since_ms,
        review_rounds,
        operator_only,
        work: None,
        grant: None,
    };
    Ok((hold, current))
}

/// Whether the card's session grant (`grant`, as its row reads it) applies to `task` now, for the
/// session's main agent: [`wf::current_for`]'s answer, decided by the one rule it asks
/// ([`wf::grant_decides`]) from what the card already read — the task's own strategy `cur` (its
/// hold's), its repository key `repo` (read with every hold's), and its claim (the batch's).
fn hold_grant_of(
    mut cur: wf::Current,
    grant: &std::result::Result<wf::SessionGrant, String>,
    task: ItemId,
    repo: Option<String>,
    batch: &Batch<'_>,
) -> Result<HoldGrant> {
    let missed = |miss: &wf::GrantMiss| HoldGrant {
        applies: false,
        why: Some(miss.as_str().to_owned()),
        describe: Some(miss.describe()),
        toggles: Vec::new(),
    };
    let grant = match grant {
        Ok(g) => g,
        Err(why) => return Ok(missed(&wf::GrantMiss::Unusable(why.clone()))),
    };
    let held_by = || {
        Ok(batch
            .owners
            .get(&task)
            .map(|owner| batch.bindings.claimant_sessions(owner)))
    };
    Ok(
        match wf::grant_decides(grant, &cur, repo, || None, held_by)? {
            None => {
                wf::widen(&mut cur, grant);
                HoldGrant {
                    applies: true,
                    why: None,
                    describe: None,
                    toggles: toggle_facts(&cur.spec),
                }
            }
            Some(miss) => missed(&miss),
        },
    )
}

/// Whether `session`'s grant applies to `task` now, for its main agent, asked of
/// [`wf::current_for`] itself: the per-task reference [`hold_grant_of`] is held to. `None` when the
/// task's strategy cannot be read (its hold says why).
#[cfg(test)]
pub(crate) fn hold_grant(
    conn: &crate::Conn<'_>,
    task: ItemId,
    session: &str,
) -> Result<Option<HoldGrant>> {
    let caller = wf::Caller {
        session: Some(session),
        landing_repo: None,
    };
    let cur = match wf::current_for(conn, task, &caller) {
        Ok(c) => c,
        Err(crate::Error::Types(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some(match (&cur.via, &cur.skipped) {
        (Some(_), _) => HoldGrant {
            applies: true,
            why: None,
            describe: None,
            toggles: toggle_facts(&cur.spec),
        },
        (None, Some(s)) => HoldGrant {
            applies: false,
            why: Some(s.miss.as_str().to_owned()),
            describe: Some(s.miss.describe()),
            toggles: Vec::new(),
        },
        (None, None) => return Ok(None),
    }))
}

/// The one value `facet` carries in `tags`; `None` for none, and for several (never guessed).
fn only(tags: Option<&Vec<(String, String)>>, facet: &str) -> Option<String> {
    let mut values = tags
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|(f, _)| f == facet)
        .map(|(_, v)| v);
    let first = values.next()?;
    values.all(|v| v == first).then(|| first.clone())
}

/// The `depends_on` targets of `task` that are not yet settled, as uid and title, in id order. The
/// per-task reference [`waits_on_many`] is held to.
#[cfg(test)]
fn waits_on(conn: &Connection, task: ItemId) -> Result<Vec<TaskRef>> {
    let deps = crate::edge::dependencies(conn, task)?;
    let metas = item::get_many(conn, &deps)?;
    Ok(deps
        .iter()
        .filter_map(|d| metas.get(d))
        .filter(|m| !jkb_types::TaskStatus::is_terminal_str(m.status.as_deref()))
        .map(|m| TaskRef {
            uid: m.uid.clone(),
            title: item::title_of(m),
        })
        .collect())
}

/// When the oldest of `task`'s unsettled `depends_on` edges was made: the per-task reference
/// [`waits_on_many`]'s time is held to.
#[cfg(test)]
fn waits_since(conn: &Connection, task: ItemId) -> Result<Option<i64>> {
    let sql = format!(
        "SELECT min({made}) FROM edges e JOIN items d ON d.id = e.dst_item_id
          WHERE e.type = 'depends_on' AND e.src_item_id = ?1 AND {open}",
        made = ms("e.created_at"),
        open = jkb_types::sql_not_terminal!("d.status"),
    );
    Ok(conn.query_row(&sql, [task.get()], |r| r.get(0))?)
}

/// The open tasks with an unsettled `depends_on` edge to `task`, as uid and title, in id order:
/// none when `task` is settled. The per-task reference [`blocks_many`] is held to.
#[cfg(test)]
fn blocks(conn: &Connection, task: ItemId) -> Result<Vec<TaskRef>> {
    let me = item::get_many(conn, &[task])?;
    if me
        .get(&task)
        .is_none_or(|m| jkb_types::TaskStatus::is_terminal_str(m.status.as_deref()))
    {
        return Ok(Vec::new());
    }
    let mut srcs: Vec<ItemId> = conn
        .prepare("SELECT src_item_id FROM edges WHERE type = 'depends_on' AND dst_item_id = ?1")?
        .query_map([task.get()], |r| Ok(ItemId::new(r.get(0)?)))?
        .collect::<rusqlite::Result<_>>()?;
    srcs.sort();
    let metas = item::get_many(conn, &srcs)?;
    Ok(srcs
        .iter()
        .filter_map(|s| metas.get(s))
        .filter(|m| !jkb_types::TaskStatus::is_terminal_str(m.status.as_deref()))
        .map(|m| TaskRef {
            uid: m.uid.clone(),
            title: item::title_of(m),
        })
        .collect())
}

/// `task`'s newest status move, from its whole transition history: the per-task reference
/// [`status_moved_many`] is held to.
#[cfg(test)]
fn status_moved(conn: &Connection, task: ItemId) -> Result<Option<i64>> {
    Ok(transition::history(conn, task)?
        .into_iter()
        .filter(|r| r.from_status.as_deref() != Some(r.to_status.as_str()))
        .filter_map(|r| crate::trace::spool::iso_ms(&r.at))
        .max())
}

/// The ladder, first match wins: the operator's name, the work it coordinates ([`work_name`]), the
/// first claimed task (and how many others),
/// a *Discuss* or *Play* prompt, Claude's title, the first message's first line, the branch, the repo
/// and start time. The one place a session's name is chosen.
fn name_of(
    conn: &Connection,
    session: &str,
    holds: &[Hold],
    prompt: Option<&prompts::PromptRecord>,
    branch: Option<&str>,
    repo: Option<&str>,
    started_at_ms: Option<i64>,
) -> Result<SessionName> {
    let names = claude_session::names::get(conn, session)?;
    if let Some(name) = &names.operator {
        return Ok(SessionName::Operator { name: name.clone() });
    }
    if let Some(work) = work_name(conn, holds)? {
        return Ok(work);
    }
    let mut claimed = holds.iter().filter(|h| h.claimed);
    if let Some(first) = claimed.next() {
        return Ok(SessionName::Task {
            uid: first.uid.clone(),
            title: first.title.clone(),
            more: claimed.count(),
        });
    }
    // A *New prompt*'s recorded title is the launch button's word, never a name.
    if let Some(p) = prompt.filter(|p| p.launch != prompts::Launch::New) {
        let design_title = match design::row(conn, &p.design) {
            Ok(d) => d.title,
            Err(crate::Error::Types(_)) => p.design.clone(),
            Err(e) => return Err(e),
        };
        return Ok(SessionName::Prompt {
            launch: p.launch.as_str().to_owned(),
            design: p.design.clone(),
            design_title,
            title: p.title.clone(),
            subject: p.subject.clone(),
            quote: p.quote.clone(),
        });
    }
    if let Some(title) = &names.claude_title {
        return Ok(SessionName::ClaudeTitle {
            title: title.clone(),
        });
    }
    if let Some(text) = &names.first_message {
        return Ok(SessionName::FirstMessage { text: text.clone() });
    }
    Ok(match branch {
        Some(b) => SessionName::Branch {
            branch: b.to_owned(),
        },
        None => SessionName::Started {
            repo: repo.map(str::to_owned),
            started_at_ms,
        },
    })
}

/// The work rung ([`SessionName::Work`]): for a session whose claimed holds fall in two or more groups
/// ([`Hold::group`], the rule the Work view draws by), where that work lands — the landing branch of
/// its newest claimed open hold that records one (of its newest claimed hold that records one when
/// none is open), with the newest pull request any hold landing there records — else the plan its
/// claimed holds share (the newest claimed hold's, when they differ). `None` when it has one group,
/// or neither a landing branch nor a plan: the ladder goes on to the task rung.
fn work_name(conn: &Connection, holds: &[Hold]) -> Result<Option<SessionName>> {
    let mut claimed: Vec<(usize, &Hold)> = holds.iter().filter(|h| h.claimed).enumerate().collect();
    let groups: BTreeSet<&str> = claimed.iter().map(|(_, h)| h.group.as_str()).collect();
    if groups.len() < 2 {
        return Ok(None);
    }
    let open = claimed
        .iter()
        .filter(|(_, h)| !finished(h))
        .map(|(_, h)| h.group.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    // Newest claim first; holds claimed at the same moment (or with no recorded time), the later held.
    claimed.sort_by(|(i, a), (j, b)| b.claimed_at_ms.cmp(&a.claimed_at_ms).then(j.cmp(i)));
    let newest = |want_open: bool| {
        claimed
            .iter()
            .map(|(_, h)| *h)
            .filter(|h| !want_open || !finished(h))
            .find_map(|h| h.onto.clone())
    };
    let onto = newest(true).or_else(|| newest(false));
    // Newest claim first, so the first plan found is the shared one, else the newest claimed hold's.
    // A repo's Open work triage plan is where unplanned tasks wait, not work a session coordinates.
    let mut plan: Option<TaskRef> = None;
    for (_, h) in &claimed {
        if let Some(id) = item::id_for_uid(conn, &h.uid)? {
            plan = crate::plan::plan_of(conn, id)?
                .filter(|p| !crate::plan::is_triage_plan_uid(&p.uid));
            if plan.is_some() {
                break;
            }
        }
    }
    if onto.is_none() && plan.is_none() {
        return Ok(None);
    }
    let pr = onto.as_ref().and_then(|o| {
        holds
            .iter()
            .filter(|h| h.onto.as_ref() == Some(o))
            .filter_map(|h| h.pr)
            .max()
    });
    Ok(Some(SessionName::Work {
        onto,
        pr,
        plan,
        groups: groups.len(),
        open,
    }))
}

/// The name a notification from `session` is subtitled with: the ladder's, as [`summaries`] chooses
/// it, so the banner and the Sessions tab call a session the same thing. `None` for a session named
/// only by its repo and start time (a time the daemon would have to spell in a zone it does not know),
/// or one that cannot be summarized: the caller keeps its own subtitle then.
///
/// # Errors
/// A database error.
pub fn name_for_notification(
    conn: &crate::Conn<'_>,
    session: &str,
    now_ms: i64,
) -> Result<Option<String>> {
    if !is_session_id(session) {
        return Ok(None);
    }
    let hint = SessionHint {
        session: session.to_owned(),
        ..SessionHint::default()
    };
    let name = match summaries(conn, &[hint], &[], now_ms) {
        Ok(mut cards) if !cards.is_empty() => cards.swap_remove(0).name,
        Ok(_) | Err(crate::Error::Types(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(match name {
        SessionName::Started { .. } => None,
        named => Some(named.label(|_| String::new())),
    })
}

/// `cur`'s strategy, described by `describe` ([`Describes::of`]).
fn strategy_facts(cur: &wf::Current, describe: String) -> StrategyFacts {
    let pinned = cur.pinned();
    let name = cur
        .source
        .strip_prefix("default:")
        .unwrap_or(&cur.source)
        .to_owned();
    let area = cur.spec.attributes.repeated_area;
    let from = cur.from();
    StrategyFacts {
        name,
        pinned,
        describe,
        graph: cur.spec.graph.as_str().to_owned(),
        phases: cur
            .spec
            .graph
            .phases()
            .iter()
            .map(|p| p.as_str().to_owned())
            .collect(),
        toggles: toggle_facts(&cur.spec),
        repeated_rounds: area.rounds,
        repeated_scope: area.scope.unit().to_owned(),
        self_approval: cur.spec.attributes.self_approval.as_str().to_owned(),
        from: from.as_str().to_owned(),
        from_session: match from {
            wf::PinFrom::Session(s) => Some(s),
            wf::PinFrom::Default | wf::PinFrom::Operator => None,
        },
    }
}

/// `spec`'s permission toggles, each with the roles that hold it, the operator first: what the Rules
/// view and the strategy picker say about who approves designs and who lands.
#[must_use]
pub fn toggle_facts(spec: &crate::workflow::strategy::StrategySpec) -> Vec<ToggleFacts> {
    TOGGLES
        .iter()
        .map(|t| ToggleFacts {
            name: t.name.to_owned(),
            label: t.label.to_owned(),
            roles: with_operator(spec.toggles.get(t.name)),
            phases: spec
                .toggles
                .phases(t.name)
                .iter()
                .map(|p| p.as_str().to_owned())
                .collect(),
        })
        .collect()
}

/// A toggle's roles with the operator, who always holds it, first and once.
fn with_operator(roles: &[Role]) -> Vec<String> {
    let mut out = vec![Role::Operator.as_str().to_owned()];
    for r in roles {
        let r = r.as_str().to_owned();
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

/// The session's agents: its main agent, then every subagent a binding, a live ticket, a run request it
/// filed or its recorded activity (its start, or a tool call's hook event) names, by id; each judged at
/// `now_ms` ([`Ends::of_subagent`]).
#[allow(clippy::too_many_arguments)] // one session's agents' inputs, read once for the batch
fn agents(
    conn: &Connection,
    session: &str,
    bound: &[(String, ItemId)],
    live: &[LiveAgent],
    container: Option<&roles::GrantRow>,
    activity: &Activity,
    metas: &HashMap<ItemId, item::ItemMeta>,
    now_ms: i64,
) -> Result<Vec<AgentFacts>> {
    let ends = Ends::of(conn, session)?;
    let live: Vec<&LiveAgent> = live.iter().filter(|l| l.session == session).collect();

    // The main agent: the role of the credential minting its tickets — a live ticket's minter
    // (observed), else the container's credential (assumed: between tool calls no ticket names the
    // minter, and a session started with a role token acts as that token's role on its next call).
    let (minter, from) = match live.iter().find(|l| l.agent_id.is_none()) {
        Some(l) => (
            roles::get(conn, l.minted_by)?.filter(|g| g.revoked_at.is_none()),
            ROLE_FROM_CREDENTIAL,
        ),
        None => (container.cloned(), ROLE_FROM_CONTAINER_DEFAULT),
    };
    let mut out = vec![AgentFacts {
        agent_id: None,
        agent_type: None,
        role: minter.as_ref().map(|g| g.role.as_str().to_owned()),
        role_from: if minter.is_some() { from } else { "none" }.to_owned(),
        grant: minter.as_ref().map(|g| g.id),
        task: None,
        task_title: None,
        live: live.iter().any(|l| l.agent_id.is_none()),
        last_event_ms: activity.main_newest(session),
        started_ms: None,
        last_active_ms: activity.main_newest(session),
        ended_ms: ends.session,
        ended_from: ends.session.map(|_| EndedFrom::Session),
    }];

    let mut ids: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (a, _) in bound {
        ids.entry(a.clone()).or_default();
    }
    for l in &live {
        if let Some(a) = &l.agent_id {
            let t = ids.entry(a.clone()).or_default();
            if t.is_none() {
                t.clone_from(&l.agent_type);
            }
        }
    }
    // Its type as its start or a tool call's hook event reported it: so a subagent is listed, with
    // its type, from its start, before it binds to a task or files anything.
    for (a, act) in &ends.activity {
        let t = ids.entry(a.clone()).or_default();
        if t.is_none() {
            t.clone_from(&act.agent_type);
        }
    }
    for (a, t) in filed_agents(conn, session)? {
        let e = ids.entry(a).or_default();
        if e.is_none() {
            *e = t;
        }
    }
    for (agent, ty) in ids {
        let ty = ty.or_else(|| activity.agent_type(&agent));
        let role = match &ty {
            Some(t) => roles::role_for_agent_type(conn, t)?.filter(|r| *r != Role::Operator),
            None => None,
        };
        let task = bound.iter().find(|(a, _)| *a == agent).map(|(_, id)| *id);
        let task_meta = task.and_then(|id| metas.get(&id));
        let in_call = live
            .iter()
            .any(|l| l.agent_id.as_deref() == Some(agent.as_str()));
        let last_event_ms = activity.agent_newest(session, &agent);
        let seen = ends.activity.get(&agent);
        let last_active_ms = seen
            .map(|a| a.last_active.max(a.last_seen))
            .max(last_event_ms);
        let ended = ends.of_subagent(&agent, in_call, last_active_ms, now_ms);
        out.push(AgentFacts {
            started_ms: seen.map(|a| a.started_at),
            last_active_ms,
            role_from: if role.is_some() { "agent_type" } else { "none" }.to_owned(),
            role: role.map(|r| r.as_str().to_owned()),
            grant: None,
            task: task_meta.map(|m| m.uid.clone()),
            task_title: task_meta.map(item::title_of),
            ended_ms: ended.map(|(at, _)| at),
            ended_from: ended.map(|(_, from)| from),
            live: in_call,
            last_event_ms,
            agent_type: ty,
            agent_id: Some(agent),
        });
    }
    Ok(out)
}

/// When a session's agents finished: each subagent's recorded end and activity, and the session's own
/// end.
struct Ends {
    subagents: HashMap<String, i64>,
    activity: HashMap<String, claude_session::SubagentActivity>,
    session: Option<i64>,
}

impl Ends {
    /// `session`'s recorded subagent ends ([`claude_session::subagent_ends`]), and its own end: its last process's end, once the registry
    /// says it has ended ([`claude_session::state`]); `None` while it is live or unknown.
    fn of(conn: &Connection, session: &str) -> Result<Self> {
        let ended = claude_session::state(conn, session)? == claude_session::SessionState::Ended;
        Ok(Self {
            subagents: claude_session::subagent_ends(conn, session)?,
            activity: claude_session::subagent_activity(conn, session)?,
            session: if ended {
                claude_session::holders(conn, session)?
                    .iter()
                    .filter_map(|h| h.ended_at)
                    .max()
            } else {
                None
            },
        })
    }

    /// When subagent `agent` finished, or `None` while it runs: its recorded end, unless its recorded
    /// activity is later (a subagent continued after it finished, which runs until its next stop);
    /// else its session's end. Only the hook events that record activity
    /// ([`claude_session::subagent_active`]) reopen an end, never a step it wrote: review round 4 of
    /// the first rule found that letting any later sign of life override an end swallowed the
    /// continued subagent's next stop, and the latest end still wins over earlier activity
    /// (operator report 2026-12-15: a resumed implementer read finished while it ran). The call that
    /// ends a subagent's run (its `SubagentHandback`) is recorded as an end, never as activity, so its
    /// `PostToolUse`, which arrives after the stop, does not reopen it (measured 2026-12-21: it revived
    /// 82 of 89 finished subagents; V051 ended those at it).
    ///
    /// A subagent none of those ends, in no tool call now (`in_call`), whose newest sign of life
    /// (`heard`: [`AgentFacts::last_active_ms`]) is more than [`super::SUBAGENT_QUIET_AFTER_MS`] before
    /// `now`, reads as ended at that sign of life: its stop was lost, or its parent's `TaskStop`
    /// killed it. Only the reading: nothing is recorded, so its next tool call reads it running again,
    /// and nothing that acts on a running subagent (`claude_session::running_subagents`, which keeps
    /// its worktree) consults this. One jkb knows only from a binding or a run request, with no time
    /// at all, has no silence to measure and is left as it reads.
    ///
    /// The end comes with which of those readings it is ([`EndedFrom`]), so the two cannot disagree.
    fn of_subagent(
        &self,
        agent: &str,
        in_call: bool,
        heard: Option<i64>,
        now: i64,
    ) -> Option<(i64, EndedFrom)> {
        let active = self.activity.get(agent).map(|a| a.last_active);
        let recorded = match self.subagents.get(agent).copied() {
            Some(end) if active.is_none_or(|a| a <= end) => Some((end, EndedFrom::Recorded)),
            _ => self.session.map(|end| (end, EndedFrom::Session)),
        };
        if recorded.is_some() || in_call {
            return recorded;
        }
        heard
            .filter(|at| now.saturating_sub(*at) > super::SUBAGENT_QUIET_AFTER_MS)
            .map(|at| (at, EndedFrom::Quiet))
    }
}

/// What [`filed_agents`] runs: each request's filing subagent and type, newest first.
pub(crate) const FILED_AGENTS_SQL: &str = "SELECT d.agent_id, r.agent_type FROM exec_requests r
           JOIN exec_delivery d ON d.request_id = r.id
          WHERE r.session = ?1 AND d.agent_id IS NOT NULL
          ORDER BY r.id DESC";

/// Every subagent that filed a run request in `session`, with the type its newest request recorded.
fn filed_agents(conn: &Connection, session: &str) -> Result<Vec<(String, Option<String>)>> {
    let mut stmt = conn.prepare_cached(FILED_AGENTS_SQL)?;
    let rows = stmt
        .query_map([session], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut seen = BTreeSet::new();
    Ok(rows
        .into_iter()
        .filter(|(a, _)| seen.insert(a.clone()))
        .collect())
}

/// [`Activity::read`]'s run-request read: each session's, subagent's and untyped request's newest
/// creation, grouped.
pub(crate) const ACTIVITY_RUNS_SQL: &str =
    "SELECT r.session, d.agent_id, r.agent_type IS NULL, max(r.created_at)
                   FROM exec_requests r LEFT JOIN exec_delivery d ON d.request_id = r.id
                  GROUP BY r.session, d.agent_id, r.agent_type IS NULL";

/// Every agent's newest event and recorded type, read once per [`summaries`] call: one grouped read of
/// each source, which [`agents`] looks up per agent.
///
/// **Measured** (operator session 2026-12-17: 54 holds, 90 agents): reading these per agent
/// ([`newest`] and [`principal_type`], kept as the tests' reference) was a union of four reads whose
/// `WHERE` matches with `instr`/`substr`/`OR`, which no index serves, plus two more for an untyped
/// agent's type — several hundred full scans a summary, 0.6 s warm and 8.2 s cold. Grouped, each
/// table is scanned once whatever the number of agents; the answers are the same, pinned by a test
/// and a proptest against the reference.
pub(super) struct Activity {
    /// `workflow_transitions` by actor: its newest event (Unix ms) and its newest row id.
    workflow: HashMap<String, (Option<i64>, i64)>,
    /// `review_rounds` by actor, the same.
    reviews: HashMap<String, (Option<i64>, i64)>,
    /// `task_transitions` by agent id, for the ids an agent of a session can write (`session:`,
    /// `agent:`, `claude-session:`): its newest event.
    status: HashMap<String, Option<i64>>,
    /// `exec_requests` by session, the filing subagent, and whether the request names no type: the
    /// newest one's creation.
    runs: HashMap<(String, Option<String>, bool), Option<i64>>,
}

impl Activity {
    /// The four grouped reads, each converting its time once per group (`ms(max(at))`, as
    /// [`last_events`] does, and for the same reason).
    pub(super) fn read(conn: &Connection) -> Result<Self> {
        let by_actor = |table: &str, at: &str| -> Result<HashMap<String, (Option<i64>, i64)>> {
            let sql = format!(
                "SELECT actor, {m}, max(id) FROM {table} GROUP BY actor",
                m = ms(&format!("max({at})"))
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        (r.get::<_, Option<i64>>(1)?, r.get::<_, i64>(2)?),
                    ))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            Ok(rows)
        };
        let workflow = by_actor("workflow_transitions", "at")?;
        let reviews = by_actor("review_rounds", "recorded_at")?;
        let status = conn
            .prepare_cached(&format!(
                "SELECT agent_id, {m} FROM task_transitions
                  WHERE agent_id LIKE 'session:%' OR agent_id LIKE 'agent:%'
                     OR agent_id LIKE 'claude-session:%'
                  GROUP BY agent_id",
                m = ms("max(at)")
            ))?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let runs = conn
            .prepare_cached(ACTIVITY_RUNS_SQL)?
            .query_map([], |r| {
                Ok((
                    (
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, bool>(2)?,
                    ),
                    r.get::<_, Option<i64>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        Ok(Self {
            workflow,
            reviews,
            status,
            runs,
        })
    }

    /// The newest event of `session`'s main agent: [`newest`] for its principal `session:<id>`.
    fn main_newest(&self, session: &str) -> Option<i64> {
        let principal = format!("session:{session}");
        let mut at = None;
        for log in [&self.workflow, &self.reviews] {
            at = at.max(log.get(&principal).and_then(|(m, _)| *m));
        }
        let opened = format!("@{session}:");
        let own = format!("claude-session:{session}");
        for (id, m) in &self.status {
            // `LIKE 'session:%'`, which is ASCII case-insensitive, and `instr`, which is not.
            let worktree = id
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("session:"))
                && id.contains(&opened);
            if worktree || *id == own {
                at = at.max(*m);
            }
        }
        at.max(
            self.runs
                .get(&(session.to_owned(), None, true))
                .copied()
                .flatten(),
        )
    }

    /// The newest event of `session`'s subagent `agent`: [`newest`] for it.
    fn agent_newest(&self, session: &str, agent: &str) -> Option<i64> {
        let mut at = None;
        for log in [&self.workflow, &self.reviews] {
            for (actor, (m, _)) in log {
                if actor.split_once('@').is_some_and(|(_, a)| a == agent) {
                    at = at.max(*m);
                }
            }
        }
        for id in [
            format!("agent:{agent}"),
            format!("claude-session:{session}:{agent}"),
        ] {
            at = at.max(self.status.get(&id).copied().flatten());
        }
        for untyped in [true, false] {
            at = at.max(
                self.runs
                    .get(&(session.to_owned(), Some(agent.to_owned()), untyped))
                    .copied()
                    .flatten(),
            );
        }
        at
    }

    /// The type `agent`'s newest workflow move, else its newest review round, recorded as
    /// `<type>@<agent>`: [`principal_type`].
    fn agent_type(&self, agent: &str) -> Option<String> {
        let newest_in = |log: &HashMap<String, (Option<i64>, i64)>| {
            log.iter()
                .filter_map(|(actor, (_, id))| {
                    let (ty, a) = actor.split_once('@')?;
                    (a == agent && !ty.is_empty()).then_some((*id, ty))
                })
                .max()
                .map(|(_, ty)| ty.to_owned())
        };
        newest_in(&self.workflow)
            .or_else(|| newest_in(&self.reviews))
            .filter(|t| t != "untyped")
    }
}

/// The type the newest workflow move or review round by `<type>@<agent>` recorded. `untyped` is the
/// principal of a subagent whose harness reported no type: no type. The per-agent reference
/// [`Activity::agent_type`] is held to.
#[cfg(test)]
fn principal_type(conn: &Connection, agent: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension as _;
    let read = |sql: &str| -> Result<Option<String>> {
        Ok(conn
            .prepare_cached(sql)?
            .query_row([agent], |r| r.get::<_, String>(0))
            .optional()?)
    };
    let found = match read(
        "SELECT substr(actor, 1, instr(actor, '@') - 1) FROM workflow_transitions
          WHERE instr(actor, '@') > 1 AND substr(actor, instr(actor, '@') + 1) = ?1
          ORDER BY id DESC LIMIT 1",
    )? {
        Some(t) => Some(t),
        None => read(
            "SELECT substr(actor, 1, instr(actor, '@') - 1) FROM review_rounds
              WHERE instr(actor, '@') > 1 AND substr(actor, instr(actor, '@') + 1) = ?1
              ORDER BY id DESC LIMIT 1",
        )?,
    };
    Ok(found.filter(|t| t != "untyped"))
}

/// The newest event an agent of `session` fired (Unix ms): the main agent's principal
/// (`session:<id>`), the worktree claims it opened and the claims its attested calls made
/// (`claude-session:<id>`), or a subagent's (`<type>@<agent>`, `agent:<agent>`,
/// `claude-session:<id>:<agent>`) — across the workflow log, review rounds, the status log, and its
/// run requests. The per-agent reference [`Activity`] is held to.
#[cfg(test)]
fn newest(
    conn: &Connection,
    principal: &str,
    agent: Option<&str>,
    session: &str,
) -> Result<Option<i64>> {
    let sql = format!(
        "SELECT max(at) FROM (
            SELECT {w} AS at FROM workflow_transitions
             WHERE (?2 IS NULL AND actor = ?1)
                OR (instr(actor, '@') > 0 AND substr(actor, instr(actor, '@') + 1) = ?2)
            UNION ALL
            SELECT {r} FROM review_rounds
             WHERE (?2 IS NULL AND actor = ?1)
                OR (instr(actor, '@') > 0 AND substr(actor, instr(actor, '@') + 1) = ?2)
            UNION ALL
            SELECT {t} FROM task_transitions
             WHERE (?2 IS NULL AND agent_id LIKE 'session:%'
                    AND instr(agent_id, '@' || ?3 || ':') > 0)
                OR (?2 IS NULL AND agent_id = 'claude-session:' || ?3)
                OR agent_id = 'agent:' || ?2
                OR agent_id = 'claude-session:' || ?3 || ':' || ?2
            UNION ALL
            SELECT r.created_at FROM exec_requests r
              LEFT JOIN exec_delivery d ON d.request_id = r.id
             WHERE r.session = ?3
               AND ((?2 IS NULL AND d.agent_id IS NULL AND r.agent_type IS NULL)
                    OR d.agent_id = ?2))",
        w = ms("at"),
        r = ms("recorded_at"),
        t = ms("at"),
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(rusqlite::params![principal, agent, session], |r| {
            r.get::<_, Option<i64>>(0)
        })?)
}

#[cfg(test)]
mod tests;
