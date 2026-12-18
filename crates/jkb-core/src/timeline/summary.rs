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
use crate::design::{self, prompts, TaskRef};
use crate::location::{FACET_BRANCH, FACET_REPO};
use crate::roles::{self, Role};
use crate::workflow::store as wf;
use crate::workflow::strategy::TOGGLES;
use crate::{edge, item, tag, transition, Result};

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
    /// How many review rounds are recorded for it. Absent when none, and from an older daemon.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub review_rounds: usize,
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
    /// Earlier work, not held now ([`is_earlier`]): the session does not claim it, and nothing has
    /// happened on it since the session's current process started. Absent when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub earlier: bool,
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

/// The newest thing that happened on `task` (Unix ms): [`Hold::touched_ms`].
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
            Entity::Items.as_str(),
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
    /// The newest moment jkb recorded it at work (Unix ms): the later of its recorded activity
    /// (`claude_session::SubagentActivity::last_active`, its start or its latest resume — jkb does not
    /// record each tool call) and [`Self::last_event_ms`]; the main agent's is its newest step. Set
    /// for every subagent jkb heard start, so a running one never reads as never active.
    #[serde(default)]
    pub last_active_ms: Option<i64>,
    /// When it finished (Unix ms), or `None` while it runs: a subagent's recorded end (its
    /// `SubagentStop`, or its session's last process end, `claude_session::end_open_subagents`)
    /// unless it was active again after it (`claude_session::subagent_active`), else its session's
    /// end; the main agent's is its session's end. No timeout stands in for a lost stop: jkb records
    /// when a subagent starts and resumes, not each of its tool calls, so a quiet one is not a
    /// finished one (the Sessions design, "A helper agent counts while it runs; finished ones fold
    /// away").
    pub ended_ms: Option<i64>,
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
    /// When its current process started (else its last process's start), the "since" a hold is
    /// judged earlier by ([`Hold::earlier`]). Absent when the registry holds none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_started_ms: Option<i64>,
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
    conn: &Connection,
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
    hints
        .iter()
        .map(|h| {
            let mine: Vec<&Held> = claims.get(&h.session).cloned().unwrap_or_default();
            card(
                conn,
                &bindings,
                &mine,
                h,
                live,
                container.as_ref(),
                &activity,
                last.get(&h.session).copied(),
                now_ms,
            )
        })
        .collect()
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
    bindings: &Bindings,
    mine: &[&Held],
    hint: &SessionHint,
    live: &[LiveAgent],
    container: Option<&roles::GrantRow>,
    activity: &Activity,
    attributed_last: Option<i64>,
    now_ms: i64,
) -> Result<SessionCard> {
    let session = hint.session.as_str();
    let summary = summarize(conn, session, mine.len(), attributed_last, now_ms)?;
    let process_started_ms = process_start(conn, session)?;
    let bound: Vec<(String, ItemId)> = bindings
        .by_session
        .get(session)
        .cloned()
        .unwrap_or_default();

    // The holds: claimed tasks first, in claim order, then tasks only a subagent is bound to.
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
    let metas = item::get_many(conn, &order)?;
    let tags = tag::applications_for(conn, &order)?;
    let reviews = crate::reviews::state_for(conn, &order)?;
    let mut holds = Vec::new();
    for id in &order {
        let Some(meta) = metas.get(id) else { continue };
        holds.push(hold(
            conn,
            *id,
            meta,
            claimed_at.get(id).copied(),
            &bound,
            tags.get(id),
            reviews.get(id).map_or(0, |r| r.namespaces.len()),
            process_started_ms,
        )?);
    }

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
    let agents = agents(conn, session, &bound, live, container, activity, &metas)?;
    Ok(SessionCard {
        summary,
        name,
        branch,
        repo,
        prompt: prompt.map(|p| p.uid),
        holds,
        agents,
        strategy: claude_session::strategy::get(conn, session)?,
        process_started_ms,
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
) -> Result<Hold> {
    let (phase, strategy, unreadable) = match wf::current(conn, id) {
        Ok(cur) => (
            Some(cur.phase.as_str().to_owned()),
            Some(strategy_facts(conn, &cur)?),
            None,
        ),
        Err(crate::Error::Types(e)) => (None, None, Some(e.to_string())),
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
    let touched_ms = touched(conn, id)?;
    Ok(Hold {
        group: group_key(&meta.uid, lead.as_deref(), branch.as_deref()),
        group_agents,
        touched_ms,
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
        onto: transition::land_target(conn, id)?,
        lead,
        pr: transition::history(conn, id)?
            .into_iter()
            .rev()
            .find_map(|r| r.labels.pr_number),
        waits_on: waits_on(conn, id)?,
        review_rounds,
    })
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

/// The `depends_on` targets of `task` that are not yet settled, as uid and title, in id order.
fn waits_on(conn: &Connection, task: ItemId) -> Result<Vec<TaskRef>> {
    let deps = edge::dependencies(conn, task)?;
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
            plan = design::plan::plan_of(conn, id)?
                .filter(|p| !design::plan::is_triage_plan_uid(&p.uid));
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
    conn: &Connection,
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

fn strategy_facts(conn: &Connection, cur: &wf::Current) -> Result<StrategyFacts> {
    let pinned = cur.pinned();
    let name = cur
        .source
        .strip_prefix("default:")
        .unwrap_or(&cur.source)
        .to_owned();
    let describe =
        wf::describe_of(conn, &cur.source)?.unwrap_or_else(|| wf::undescribed(cur.spec.graph));
    let area = cur.spec.attributes.repeated_area;
    let from = cur.from();
    Ok(StrategyFacts {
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
    })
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
/// filed or its recorded activity (its start, or a tool call's hook event) names, by id.
fn agents(
    conn: &Connection,
    session: &str,
    bound: &[(String, ItemId)],
    live: &[LiveAgent],
    container: Option<&roles::GrantRow>,
    activity: &Activity,
    metas: &HashMap<ItemId, item::ItemMeta>,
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
        let last_active_ms = seen.map(|a| a.last_active).max(last_event_ms);
        out.push(AgentFacts {
            started_ms: seen.map(|a| a.started_at),
            last_active_ms,
            role_from: if role.is_some() { "agent_type" } else { "none" }.to_owned(),
            role: role.map(|r| r.as_str().to_owned()),
            grant: None,
            task: task_meta.map(|m| m.uid.clone()),
            task_title: task_meta.map(item::title_of),
            ended_ms: ends.of_subagent(&agent),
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
    /// (operator report 2026-12-15: a resumed implementer read finished while it ran).
    fn of_subagent(&self, agent: &str) -> Option<i64> {
        let active = self.activity.get(agent).map(|a| a.last_active);
        match self.subagents.get(agent).copied() {
            Some(end) if active.is_none_or(|a| a <= end) => Some(end),
            _ => self.session,
        }
    }
}

/// Every subagent that filed a run request in `session`, with the type its newest request recorded.
fn filed_agents(conn: &Connection, session: &str) -> Result<Vec<(String, Option<String>)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT d.agent_id, r.agent_type FROM exec_requests r
           JOIN exec_delivery d ON d.request_id = r.id
          WHERE r.session = ?1 AND d.agent_id IS NOT NULL
          ORDER BY r.id DESC",
    )?;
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
    /// The four grouped reads.
    pub(super) fn read(conn: &Connection) -> Result<Self> {
        let by_actor = |table: &str, at: &str| -> Result<HashMap<String, (Option<i64>, i64)>> {
            let sql = format!(
                "SELECT actor, max({m}), max(id) FROM {table} GROUP BY actor",
                m = ms(at)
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
                "SELECT agent_id, max({m}) FROM task_transitions
                  WHERE agent_id LIKE 'session:%' OR agent_id LIKE 'agent:%'
                     OR agent_id LIKE 'claude-session:%'
                  GROUP BY agent_id",
                m = ms("at")
            ))?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let runs = conn
            .prepare_cached(
                "SELECT r.session, d.agent_id, r.agent_type IS NULL, max(r.created_at)
                   FROM exec_requests r LEFT JOIN exec_delivery d ON d.request_id = r.id
                  GROUP BY r.session, d.agent_id, r.agent_type IS NULL",
            )?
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
