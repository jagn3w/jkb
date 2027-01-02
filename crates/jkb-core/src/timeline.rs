//! The lifecycle timeline: sessions at work, a task's path through its strategy, and a plan's
//! progress over time — read from facts jkb already records, with no table of its own.
//!
//! The sources are the transition logs (`task_transitions`, `workflow_transitions`), claims
//! (`items.claimant_id`/`claimed_at`), review rounds (`reviews`, `review_rounds`), the landing
//! [`transition::landing`] reads, the agent bindings (`agent_bindings`) and the session registry
//! (`claude_sessions`). This module does every join, so an app draws data instead of deriving it.
//!
//! **Three id vocabularies meet here.** A claim and a `task_transitions` row name an
//! [`AgentId`]; a workflow transition and a review round name an RBAC principal (`operator`,
//! `grant:<id>`, `session:<claude session>`, `<agent type>@<agent id>`); the registry names the
//! Claude session. "Per session" rests on the three links that exist: the session an
//! [`AgentId::ClaudeSession`] names outright (a claim made through an attested call, its main
//! agent's or a subagent's), the `@<claude session>` provenance an [`AgentId::Session`] carries, and
//! `agent_bindings (session, agent_id)` for an attested subagent. [`speaks_for`] is the one place
//! that applies them. A claim no link reaches — a `host:pid` taken outside an attested call, say — is
//! listed as unattributed, never dropped.
//!
//! **Stalled** is decided here, from `now`: a session that holds a claim, has not ended, and has
//! fired no event for [`STALLED_AFTER_MS`].

use std::collections::{BTreeSet, HashMap};

use jkb_types::{is_session_id, AgentId, Error as TypeError, ItemId};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::claude_session::{self, SessionState};
use crate::{design, item, transition, Error, Result};

mod summary;
pub(crate) use summary::cards as summary_cards;
pub use summary::{
    hold, name_for_notification, record_lag, summaries, toggle_facts, AgentFacts, Describes,
    EndedFrom, Hold, HoldFacts, LiveAgent, RecordLag, SessionCard, SessionHint, SessionName,
    StrategyFacts, ToggleFacts, FACET_SWARM_LEAD, MAX_SUMMARY_SESSIONS,
    ROLE_FROM_CONTAINER_DEFAULT, ROLE_FROM_CREDENTIAL,
};
/// The pinned cross-layer statements of [`summary`], for the layering check.
#[cfg(test)]
pub(crate) use summary::{ACTIVITY_RUNS_SQL, FILED_AGENTS_SQL};

/// How long a session holding a claim may go without an event before it is shown as stalled
/// (operator decision, 2026-10-16): 30 minutes.
pub const STALLED_AFTER_MS: i64 = 30 * 60 * 1000;

/// How long a subagent with no recorded end may go unheard — no hook event of any of its tool calls
/// (`claude_session::SubagentActivity::last_seen`), no step, no live ticket — before the session
/// summary reads it as ended where it was last heard, so it is not drawn as running: the stall rule's
/// half hour. A subagent's longest silence while it works is one tool call, and a subagent's Bash
/// call runs in the foreground for at most ten minutes, so half an hour unheard is an agent whose stop
/// was lost (the hook is fail-open) or that its parent's `TaskStop` killed. One constant, so the bound
/// is changed in one place.
pub const SUBAGENT_QUIET_AFTER_MS: i64 = STALLED_AFTER_MS;

/// The most events one page of a session's or a task's timeline carries; the rest are read by
/// passing the page's `next` back as `after`.
pub const PAGE_CAP: usize = 500;

/// The SQL that turns an ISO-8601 column, as jkb writes them (`strftime('%Y-%m-%dT%H:%M:%fZ')`), into
/// Unix milliseconds. A column name (or an aggregate of one, `max(at)`) goes in, never a value.
pub(crate) fn ms(column: &str) -> String {
    format!("CAST(round((julianday({column}) - 2440587.5) * 86400000.0) AS INTEGER)")
}

fn invalid(why: impl Into<String>) -> Error {
    Error::Types(TypeError::Validation(why.into()))
}

fn not_found(why: impl Into<String>) -> Error {
    Error::Types(TypeError::NotFound(why.into()))
}

/// Which record an [`Event`] came from. The declaration order is the tie-break between sources
/// for events at the same millisecond, so a merged timeline is ordered the same way every read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The session registry: a process started or ended the session, or a run of such starts and
    /// ends folded into one `processes` event on a session page.
    Session,
    /// A claim taken (the claim a task holds now; a released claim leaves no row).
    Claim,
    /// The task lifecycle log (`task_transitions`): a status move.
    Status,
    /// The workflow log (`workflow_transitions`): a phase move.
    Workflow,
    /// A review round recorded, or the review gate waived or run on the host (`reviews`).
    Review,
    /// A run request the session filed (`exec_requests`): what it asked to run, and how it ended.
    /// Only a newest-first page carries it ([`session_newest`]): a client that pages oldest first
    /// predates it and could not decode it.
    Exec,
    /// The design prompt the session was started with (`prompt:<session>`): why it started. Only a
    /// newest-first page carries it, as for [`Source::Exec`].
    Prompt,
    /// The session's "work autonomously" toggle: each nudge jkb made (`autonomy_nudges`) and each
    /// time the operator switched it on, changed or off (its changelog entries). Only a newest-first
    /// page carries it, as for [`Source::Exec`].
    Autonomy,
}

impl Source {
    /// The snake-case name, as the wire carries it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Claim => "claim",
            Self::Status => "status",
            Self::Workflow => "workflow",
            Self::Review => "review",
            Self::Exec => "exec",
            Self::Prompt => "prompt",
            Self::Autonomy => "autonomy",
        }
    }

    /// Its place in the tie-break order (the declaration order).
    const fn rank(self) -> i64 {
        self as i64
    }

    fn parse(s: &str) -> Option<Self> {
        [
            Self::Session,
            Self::Claim,
            Self::Status,
            Self::Workflow,
            Self::Review,
            Self::Exec,
            Self::Prompt,
            Self::Autonomy,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
    }
}

/// One thing that happened, from one source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// When, in Unix milliseconds.
    pub at_ms: i64,
    /// The record it came from.
    pub source: Source,
    /// Its row id within that source: with `at_ms` and `source`, what orders and pages a timeline.
    pub id: i64,
    /// The task it is about; `None` for a session's own start or end.
    pub task: Option<String>,
    /// What happened: the transition's event, `claimed`, a review's kind, `start`, `end` or
    /// `processes` (a folded run of starts and ends).
    pub event: String,
    /// Where it moved from (a phase or a status), where the source says.
    pub from: Option<String>,
    /// Where it moved to.
    pub to: Option<String>,
    /// Who acted, in its source's vocabulary (an [`AgentId`] or an RBAC principal).
    pub actor: Option<String>,
    /// The role that acted (workflow moves).
    pub role: Option<String>,
    /// The reason written with it (workflow moves).
    pub reason: Option<String>,
    /// A line of context: a status move's branch, destination and PR; a round's must-fix count; the
    /// strategy a workflow row pinned; how a session started or ended.
    pub detail: Option<String>,
    /// A status row recording an event a guard refused: it happened, and the task did not move
    /// (`transition::observed`); or a run request the runner refused (its tree changed, its audit
    /// refused, its directory went). Absent from an older daemon, which reads as not refused.
    #[serde(default)]
    pub refused: bool,
    /// A status row whose PR, named in `detail`, is an earlier repository's: recorded at or before a
    /// forge move ([`crate::repo_forge::retires`]), so it is shown marked and never linked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub old_repository: bool,
    /// A run request's program and arguments ([`Source::Exec`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    /// How a run request ended: `exited`, `signalled`, `timed_out` or `interrupted` once it finished,
    /// or why it was refused (`tree_changed`, `audit_refused`, `dir_gone`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// A finished run's exit status (the signal number for `signalled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i64>,
    /// How long a run ran, from its start to its end (ms), once it has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// The design a prompt worked ([`Source::Prompt`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<String>,
    /// The plan or task a prompt's *Play* was started on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// The start of the passage a *Discuss* prompt was started on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    /// A run of the session's process starts and ends with nothing else between them, folded into
    /// one event (`processes`, [`Source::Session`]): how many, and over what time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<Processes>,
}

/// What a folded run of registry starts and ends stands for (see [`fold_processes`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Processes {
    /// How many process starts the run holds.
    pub started: u32,
    /// How many process ends.
    pub ended: u32,
    /// Its oldest event (Unix ms).
    pub first_ms: i64,
    /// Its newest event (Unix ms).
    pub last_ms: i64,
}

/// The event a folded run of process starts and ends is, on the wire.
pub const PROCESSES_EVENT: &str = "processes";

/// The shortest run of consecutive registry events [`fold_processes`] folds: a lone start, or a start
/// and its end, is shown as it is.
const FOLD_FROM: usize = 3;

impl Event {
    fn key(&self) -> (i64, Source, i64) {
        (self.at_ms, self.source, self.id)
    }

    fn bare(at_ms: i64, source: Source, id: i64, event: impl Into<String>) -> Self {
        Self {
            at_ms,
            source,
            id,
            task: None,
            event: event.into(),
            from: None,
            to: None,
            actor: None,
            role: None,
            reason: None,
            detail: None,
            refused: false,
            old_repository: false,
            argv: None,
            outcome: None,
            exit: None,
            duration_ms: None,
            design: None,
            subject: None,
            quote: None,
            processes: None,
        }
    }
}

/// One entry of a session page, in page order, and the key the page's cursor takes when it is the
/// page's last: its own key, or for a folded run, the run member furthest in the page's direction —
/// so the next page starts past the whole run.
struct Paged {
    event: Event,
    edge: Key,
}

/// `events` (in one page direction, newest or oldest first) with each run of [`FOLD_FROM`] or more
/// consecutive [`Source::Session`] events folded into one [`PROCESSES_EVENT`]. The fold carries the
/// key of the run's newest member, so it sorts where the run did; its `edge` is the run's last
/// member in page order. Every other event is kept as it is.
///
/// Until the notify hook found its owning claude process (December 2026), each hook event recorded
/// a process of its own, so one older session can hold thousands of registry rows; unfolded, they
/// fill whole pages and push its run requests, prompts and moves out of reach. A session resumed
/// many times still interleaves short runs.
fn fold_processes(events: Vec<Event>) -> Vec<Paged> {
    let mut out: Vec<Paged> = Vec::new();
    let mut run: Vec<Event> = Vec::new();
    let flush = |run: &mut Vec<Event>, out: &mut Vec<Paged>| {
        if run.len() < FOLD_FROM {
            out.extend(run.drain(..).map(|e| Paged {
                edge: e.key(),
                event: e,
            }));
            return;
        }
        let edge = run.last().map(Event::key);
        let newest = run.iter().max_by_key(|e| e.key()).cloned();
        if let (Some(edge), Some(newest)) = (edge, newest) {
            let count = |what: &str| {
                u32::try_from(run.iter().filter(|e| e.event == what).count()).unwrap_or(u32::MAX)
            };
            let processes = Processes {
                started: count("start"),
                ended: count("end"),
                first_ms: run.iter().map(|e| e.at_ms).min().unwrap_or(newest.at_ms),
                last_ms: newest.at_ms,
            };
            let mut e = Event::bare(newest.at_ms, Source::Session, newest.id, PROCESSES_EVENT);
            e.actor.clone_from(&newest.actor);
            e.detail = Some(format!(
                "{} process starts and {} ends",
                processes.started, processes.ended
            ));
            e.processes = Some(processes);
            out.push(Paged { event: e, edge });
        }
        run.clear();
    };
    for e in events {
        if e.source == Source::Session {
            run.push(e);
        } else {
            flush(&mut run, &mut out);
            out.push(Paged {
                edge: e.key(),
                event: e,
            });
        }
    }
    flush(&mut run, &mut out);
    out
}

/// The end of a session page: `merged` (in page order, already cut at `bound`) folded, cut to
/// `cap` entries (at most [`PAGE_CAP`]), and the cursor of the next page when there is one — the last entry's edge,
/// or `bound` itself when nothing was left before it.
fn finish_page(merged: Vec<Event>, bound: Option<Key>, cap: usize) -> (Vec<Event>, Option<String>) {
    let mut folded = fold_processes(merged);
    let more = bound.is_some() || folded.len() > cap;
    folded.truncate(cap);
    let next = if more {
        folded.last().map(|p| p.edge).or(bound).map(cursor_at)
    } else {
        None
    };
    (folded.into_iter().map(|p| p.event).collect(), next)
}

/// The order every timeline is in: by time, then source, then row id within the source.
fn sort(events: &mut [Event]) {
    events.sort_by_key(Event::key);
}

fn cursor_of(e: &Event) -> String {
    cursor_at(e.key())
}

/// The cursor naming the position `key`, as [`parse_cursor`] reads it back.
fn cursor_at((at, source, id): Key) -> String {
    format!("{at}.{}.{id}", source.as_str())
}

fn parse_cursor(s: &str) -> Result<(i64, Source, i64)> {
    let bad = || invalid(format!("`{s}` is not a timeline cursor (a page's `next`)"));
    let mut parts = s.splitn(3, '.');
    let at = parts.next().and_then(|p| p.parse::<i64>().ok());
    let source = parts.next().and_then(Source::parse);
    let id = parts.next().and_then(|p| p.parse::<i64>().ok());
    match (at, source, id) {
        (Some(at), Some(source), Some(id)) => Ok((at, source, id)),
        _ => Err(bad()),
    }
}

/// One page of `events` (already in timeline order) after `after`, and the cursor for the next page
/// when there is one. A keyset page: rows appended between two reads do not shift it.
fn page(events: Vec<Event>, after: Option<&str>) -> Result<(Vec<Event>, Option<String>)> {
    let from = after.map(parse_cursor).transpose()?;
    let mut rest: Vec<Event> = events
        .into_iter()
        .filter(|e| from.is_none_or(|c| e.key() > c))
        .collect();
    let next = if rest.len() > PAGE_CAP {
        rest.truncate(PAGE_CAP);
        rest.last().map(cursor_of)
    } else {
        None
    };
    Ok((rest, next))
}

// -------------------------------------------------------------------------------------------
// Attribution: who an id speaks for
// -------------------------------------------------------------------------------------------

/// What an id in one of the three vocabularies names, as far as attribution goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Who {
    /// A Claude Code session, directly.
    Session(String),
    /// An attested subagent, by its agent id: its sessions are its bindings.
    Agent(String),
    /// Nothing a session can be found from.
    Nobody,
}

/// An RBAC principal as `workflow_transitions.actor` and `review_rounds.actor` record it.
pub(crate) fn principal(actor: &str) -> Who {
    if let Some(s) = actor.strip_prefix("session:") {
        return if is_session_id(s) {
            Who::Session(s.to_owned())
        } else {
            Who::Nobody
        };
    }
    match actor.split_once('@') {
        Some((_, agent)) if !agent.is_empty() => Who::Agent(agent.to_owned()),
        _ => Who::Nobody,
    }
}

/// A claimant or transition agent, as `items.claimant_id` and `task_transitions.agent_id` record it.
pub(crate) fn claimant(raw: &str) -> Who {
    match AgentId::parse(raw) {
        AgentId::Session {
            opened_by: Some(s), ..
        } => Who::Session(s),
        // Straight from the owner: an attested call's claim names its session, and a subagent's
        // claim is its session's, with no binding or process row to match.
        AgentId::ClaudeSession { session, .. } => Who::Session(session),
        AgentId::Agent { id } => Who::Agent(id),
        AgentId::Session {
            opened_by: None, ..
        }
        | AgentId::Process { .. }
        | AgentId::Unrecognized { .. } => Who::Nobody,
    }
}

/// Every attested subagent's sessions, from `agent_bindings`.
pub(crate) struct Bindings {
    by_agent: HashMap<String, BTreeSet<String>>,
    by_session: HashMap<String, Vec<(String, ItemId)>>,
}

impl Bindings {
    pub(crate) fn read(conn: &Connection) -> Result<Self> {
        let mut by_agent: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut by_session: HashMap<String, Vec<(String, ItemId)>> = HashMap::new();
        let mut stmt = conn.prepare_cached(
            "SELECT session, agent_id, item_id FROM agent_bindings ORDER BY session, agent_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (session, agent, item) = row?;
            by_agent
                .entry(agent.clone())
                .or_default()
                .insert(session.clone());
            by_session
                .entry(session)
                .or_default()
                .push((agent, ItemId::new(item)));
        }
        Ok(Self {
            by_agent,
            by_session,
        })
    }

    /// The sessions `who` speaks for: one for a session, its bindings' for a subagent.
    pub(crate) fn speaks_for(&self, who: &Who) -> Vec<String> {
        match who {
            Who::Session(s) => vec![s.clone()],
            Who::Agent(a) => self
                .by_agent
                .get(a)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default(),
            Who::Nobody => Vec::new(),
        }
    }

    /// [`claimant_sessions`] over these bindings, for a reader that already holds them.
    pub(crate) fn claimant_sessions(&self, owner: &str) -> Vec<String> {
        self.speaks_for(&claimant(owner))
    }
}

/// The sessions an id speaks for, in whichever vocabulary its source uses — the one place
/// attribution is decided.
fn speaks_for(bindings: &Bindings, source: Source, actor: &str) -> Vec<String> {
    let who = match source {
        Source::Status | Source::Claim => claimant(actor),
        Source::Workflow | Source::Review => principal(actor),
        Source::Session | Source::Exec | Source::Prompt | Source::Autonomy => {
            Who::Session(actor.to_owned())
        }
    };
    bindings.speaks_for(&who)
}

// -------------------------------------------------------------------------------------------
// Reading the sources
// -------------------------------------------------------------------------------------------

/// A page position: the key of the last event already shown.
type Key = (i64, Source, i64);

/// Which rows a source read takes. Each is its own statement, so each can use the index it needs:
/// a task's rows are an indexed `item_id = ?` search; a session's are its actors' rows.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Rows<'a> {
    /// One task's whole history: a search of the source's `(item_id, id)` index, in id order.
    Task(ItemId),
    /// The rows a session's own actors wrote, after `after`, at most `limit` — the cursor and the cap
    /// are in the query, so a page reads a page. The actor test is a superset of [`speaks_for`],
    /// which decides each row.
    Session {
        session: &'a str,
        after: Option<Key>,
        limit: i64,
    },
    /// A session's rows newest first, before `before` when it is set, at most `limit`: where its
    /// newest event is found, and what a newest-first page reads.
    Newest {
        session: &'a str,
        before: Option<Key>,
        limit: i64,
    },
}

impl Rows<'_> {
    /// The `WHERE` and `ORDER BY` of this read, over a source's time expression `at`, row id `id`,
    /// item column `item`, and session test `mine` (which reads the session as `?1`).
    fn window(self, at: &str, id: &str, item: &str, mine: &str) -> String {
        match self {
            Self::Task(_) => format!("WHERE {item} = ?1 AND {at} IS NOT NULL ORDER BY {id}"),
            Self::Session { .. } => format!(
                "WHERE ({mine}) AND {at} IS NOT NULL
                   AND (NOT ?2 OR {at} > ?3 OR ({at} = ?3 AND (?7 > ?4 OR (?7 = ?4 AND {id} > ?5))))
                 ORDER BY {at}, {id} LIMIT ?6"
            ),
            Self::Newest { .. } => format!(
                "WHERE ({mine}) AND {at} IS NOT NULL
                   AND (NOT ?3 OR {at} < ?4 OR ({at} = ?4 AND (?7 < ?5 OR (?7 = ?5 AND {id} < ?6))))
                 ORDER BY {at} DESC, {id} DESC LIMIT ?2"
            ),
        }
    }

    /// The values [`Rows::window`]'s statement binds, for `source`.
    fn bind(self, source: Source) -> Vec<rusqlite::types::Value> {
        use rusqlite::types::Value;
        match self {
            Self::Task(id) => vec![Value::Integer(id.get())],
            Self::Session {
                session,
                after,
                limit,
            } => {
                let (at, rank, id) = after.map_or((0, 0, 0), |(a, s, i)| (a, s.rank(), i));
                vec![
                    Value::Text(session.to_owned()),
                    Value::Integer(i64::from(after.is_some())),
                    Value::Integer(at),
                    Value::Integer(rank),
                    Value::Integer(id),
                    Value::Integer(limit),
                    Value::Integer(source.rank()),
                ]
            }
            Self::Newest {
                session,
                before,
                limit,
            } => {
                let (at, rank, id) = before.map_or((0, 0, 0), |(a, s, i)| (a, s.rank(), i));
                vec![
                    Value::Text(session.to_owned()),
                    Value::Integer(limit),
                    Value::Integer(i64::from(before.is_some())),
                    Value::Integer(at),
                    Value::Integer(rank),
                    Value::Integer(id),
                    Value::Integer(source.rank()),
                ]
            }
        }
    }
}

#[cfg(test)]
shapes! {
    /// A [`Rows`] with its data dropped: one per variant, so a test can take one read of each.
    RowsShape { Task, Session, Newest }
}

#[cfg(test)]
impl Rows<'_> {
    /// Its shape: the one match a new variant must pass, with no `_` arm. Map a new variant to a
    /// new shape, never an existing one, or [`Rows::every`] silently skips it.
    pub(crate) const fn shape(self) -> RowsShape {
        match self {
            Self::Task(_) => RowsShape::Task,
            Self::Session { .. } => RowsShape::Session,
            Self::Newest { .. } => RowsShape::Newest,
        }
    }
}

#[cfg(test)]
impl RowsShape {
    /// One read of this shape. Its statement ([`exec_sql`]) depends only on the shape, never the
    /// data: [`Rows::window`] branches on the variant alone. A variant whose text came to depend on
    /// its data would need a sample per branch.
    pub(crate) fn sample(self) -> Rows<'static> {
        match self {
            Self::Task => Rows::Task(ItemId::new(1)),
            Self::Session => Rows::Session {
                session: "s",
                after: None,
                limit: 1,
            },
            Self::Newest => Rows::Newest {
                session: "s",
                before: None,
                limit: 1,
            },
        }
    }
}

#[cfg(test)]
impl Rows<'static> {
    /// One read of every shape, in [`RowsShape::ALL`]'s order.
    pub(crate) fn every() -> Vec<Self> {
        RowsShape::ALL.iter().map(|s| s.sample()).collect()
    }
}

/// The session test on a principal column (`session:<id>`, or `<type>@<agent>` with the agent bound
/// in the session).
fn mine_principal(actor: &str) -> String {
    format!(
        "{actor} = 'session:' || ?1
         OR (instr({actor}, '@') > 0
             AND substr({actor}, instr({actor}, '@') + 1)
                 IN (SELECT b.agent_id FROM agent_bindings b WHERE b.session = ?1))"
    )
}

/// The session test on a claimant column (an [`AgentId`]: a session worktree it opened, a bound
/// agent id, or a claim its attested calls made — its own or a subagent's). The last is compared as
/// a prefix with `substr`, not `LIKE`, whose `_` would match any byte of a session id.
const MINE_CLAIMANT: &str =
    "(t.agent_id LIKE 'session:%' AND instr(t.agent_id, '@' || ?1 || ':') > 0)
             OR t.agent_id IN (SELECT 'agent:' || b.agent_id FROM agent_bindings b
                               WHERE b.session = ?1)
             OR t.agent_id = 'claude-session:' || ?1
             OR substr(t.agent_id, 1, length('claude-session:' || ?1 || ':'))
                = 'claude-session:' || ?1 || ':'";

fn status_sql(rows: Rows<'_>) -> String {
    // A row whose time does not parse is not placeable on a timeline; jkb writes none.
    let at = ms("t.at");
    format!(
        "SELECT t.id, {at}, i.uid, t.event, t.from_status, t.to_status, t.agent_id,
                t.branch, t.onto, t.pr_number, coalesce(json_extract(t.evidence, '$.refused'), 0),
                t.item_id
           FROM task_transitions t JOIN items i ON i.id = t.item_id
         {window}",
        window = rows.window(&at, "t.id", "t.item_id", MINE_CLAIMANT)
    )
}

fn workflow_sql(rows: Rows<'_>) -> String {
    let at = ms("w.at");
    format!(
        "SELECT w.id, {at}, i.uid, w.event, w.from_phase, w.to_phase, w.role, w.actor, w.reason,
                w.spec IS NOT NULL
           FROM workflow_transitions w JOIN items i ON i.id = w.item_id
         {window}",
        window = rows.window(&at, "w.id", "w.item_id", &mine_principal("w.actor"))
    )
}

fn review_sql(rows: Rows<'_>) -> String {
    let at = review_at();
    format!(
        "SELECT v.id, {at}, i.uid, v.kind, v.ns, {REVIEW_ACTOR},
                (SELECT count(*) FROM review_round_findings f
                  WHERE f.round_id = rr.id AND f.must_fix = 1),
                rr.id IS NOT NULL
         {REVIEW_FROM}
         {window}",
        window = rows.window(&at, "v.id", "v.item_id", &mine_principal(REVIEW_ACTOR))
    )
}

fn status_rows(conn: &Connection, rows: Rows<'_>) -> Result<Vec<Event>> {
    let sql = status_sql(rows);
    let mut stmt = conn.prepare_cached(&sql)?;
    let read = stmt
        .query_map(rusqlite::params_from_iter(rows.bind(Source::Status)), |r| {
            let mut e = Event::bare(r.get(1)?, Source::Status, r.get(0)?, r.get::<_, String>(3)?);
            e.task = Some(r.get(2)?);
            e.from = r.get(4)?;
            e.to = Some(r.get(5)?);
            e.actor = r.get(6)?;
            e.refused = r.get::<_, i64>(10)? != 0;
            let labels = (
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<i64>>(9)?,
            );
            Ok((e, ItemId::new(r.get(11)?), labels))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // A PR recorded before a forge move is the earlier repository's: say so, rather than print a
    // bare number a reader would follow into the new one.
    let standing = crate::repo_forge::standing_epochs(conn)?;
    let mut epochs: HashMap<ItemId, Option<i64>> = HashMap::new();
    let mut out = Vec::with_capacity(read.len());
    for (mut e, item, (branch, onto, pr)) in read {
        let old = match pr {
            Some(_) if !standing.is_empty() => {
                let epoch = if let Some(e) = epochs.get(&item) {
                    *e
                } else {
                    let found = crate::repo_forge::pr_epoch_in(conn, &standing, item)?;
                    epochs.insert(item, found);
                    found
                };
                crate::repo_forge::retires(epoch, e.id)
            }
            _ => false,
        };
        let labels: Vec<String> = [
            branch.map(|b| format!("branch {b}")),
            onto.map(|o| format!("onto {o}")),
            pr.map(|p| crate::repo_forge::pr_label(p, old)),
        ]
        .into_iter()
        .flatten()
        .collect();
        e.detail = (!labels.is_empty()).then(|| labels.join(", "));
        e.old_repository = old;
        out.push(e);
    }
    Ok(out)
}

fn workflow_rows(conn: &Connection, rows: Rows<'_>) -> Result<Vec<Event>> {
    let sql = workflow_sql(rows);
    let mut stmt = conn.prepare_cached(&sql)?;
    let out = stmt
        .query_map(
            rusqlite::params_from_iter(rows.bind(Source::Workflow)),
            |r| {
                let mut e = Event::bare(
                    r.get(1)?,
                    Source::Workflow,
                    r.get(0)?,
                    r.get::<_, String>(3)?,
                );
                e.task = Some(r.get(2)?);
                e.from = r.get(4)?;
                e.to = Some(r.get(5)?);
                e.role = Some(r.get(6)?);
                e.actor = Some(r.get(7)?);
                e.reason = r.get(8)?;
                // A row that pins a strategy records where it came from as its reason (`current`).
                if r.get::<_, bool>(9)? {
                    e.detail = Some(format!("strategy {}", e.reason.clone().unwrap_or_default()));
                }
                Ok(e)
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

/// The time, actor and joins of a review event, shared by its rows and by the newest-event read: a
/// recorded round carries its round's actor and time; a waiver or a host gate its own row's.
const REVIEW_FROM: &str = "FROM reviews v
           JOIN items i ON i.id = v.item_id
           LEFT JOIN review_rounds rr ON v.kind = 'recorded' AND rr.ns = v.ns";
const REVIEW_ACTOR: &str = "CASE WHEN rr.id IS NOT NULL THEN rr.actor ELSE v.actor END";

fn review_at() -> String {
    format!("coalesce({}, {})", ms("rr.recorded_at"), ms("v.at"))
}

/// Review facts (see [`REVIEW_FROM`]).
fn review_rows(conn: &Connection, rows: Rows<'_>) -> Result<Vec<Event>> {
    let sql = review_sql(rows);
    let mut stmt = conn.prepare_cached(&sql)?;
    let out = stmt
        .query_map(rusqlite::params_from_iter(rows.bind(Source::Review)), |r| {
            let kind: String = r.get(3)?;
            let ns: Option<String> = r.get(4)?;
            let has_round: bool = r.get(7)?;
            let mut e = Event::bare(r.get(1)?, Source::Review, r.get(0)?, kind);
            e.task = Some(r.get(2)?);
            e.actor = r.get(5)?;
            if has_round {
                let must_fix: i64 = r.get(6)?;
                e.detail = Some(format!("{}: {must_fix} must-fix", ns.unwrap_or_default()));
            } else {
                e.detail = ns;
            }
            Ok(e)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

/// A claim held now, read once for every caller.
#[derive(Debug, Clone)]
struct Held {
    id: ItemId,
    uid: String,
    owner: String,
    at_ms: Option<i64>,
}

/// Every claim held now. It names the partial index `idx_items_claimed` (V055), so it reads only
/// the claimed rows. The earlier single statement, `claimant_id IS NOT NULL AND (?1 IS NULL OR id =
/// ?1) ORDER BY id`, planned as `SCAN items`: the `OR` and the `ORDER BY` kept the planner off the
/// index, and because `claimant_id` sits after `content` in the row, the scan walked every item's
/// content overflow chain, so each summary read every byte of content in the store. `INDEXED BY`
/// makes a dropped index an error, never a silent scan again. The order is restored in Rust.
fn held_all_sql() -> String {
    format!(
        "SELECT id, uid, claimant_id, {at} FROM items INDEXED BY idx_items_claimed
          WHERE claimant_id IS NOT NULL",
        at = ms("claimed_at")
    )
}

/// One item's claim, if it is held: a rowid search.
fn held_one_sql() -> String {
    format!(
        "SELECT id, uid, claimant_id, {at} FROM items WHERE id = ?1 AND claimant_id IS NOT NULL",
        at = ms("claimed_at")
    )
}

/// The claims held now: every one, or only `only`'s, in id order. Two statements chosen here, so
/// neither carries an `OR` that would keep it off its index.
fn held_claims(conn: &Connection, only: Option<ItemId>) -> Result<Vec<Held>> {
    let row = |r: &rusqlite::Row<'_>| {
        Ok(Held {
            id: ItemId::new(r.get(0)?),
            uid: r.get(1)?,
            owner: r.get(2)?,
            at_ms: r.get(3)?,
        })
    };
    if let Some(id) = only {
        return Ok(conn
            .prepare_cached(&held_one_sql())?
            .query_map([id.get()], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?);
    }
    let mut all = conn
        .prepare_cached(&held_all_sql())?
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    all.sort_unstable_by_key(|h| h.id);
    Ok(all)
}

fn claim_event(h: &Held) -> Option<Event> {
    h.at_ms.map(|at| {
        let mut e = Event::bare(at, Source::Claim, h.id.get(), "claimed");
        e.task = Some(h.uid.clone());
        e.actor = Some(h.owner.clone());
        e
    })
}

/// A session's registry rows as events: each process's start and end. The ids number the rows in
/// their key's order (pid, instance), never the registry's most-recently-seen order, which moves as a
/// process is seen and would shift a page's cursor.
fn registry_events(rows: &[claude_session::HolderRow]) -> Vec<Event> {
    let mut rows: Vec<&claude_session::HolderRow> = rows.iter().collect();
    rows.sort_by(|a, b| (&a.pid, &a.instance).cmp(&(&b.pid, &b.instance)));
    let mut out = Vec::new();
    for (i, row) in rows.into_iter().enumerate() {
        let id = i64::try_from(i).unwrap_or(i64::MAX);
        if let Some(at) = row.started_at {
            let mut e = Event::bare(at, Source::Session, id * 2, "start");
            e.actor = Some(row.session.clone());
            e.detail.clone_from(&row.start_source);
            out.push(e);
        }
        if let Some(at) = row.ended_at {
            let mut e = Event::bare(at, Source::Session, id * 2 + 1, "end");
            e.actor = Some(row.session.clone());
            e.detail.clone_from(&row.end_reason);
            out.push(e);
        }
    }
    out
}

/// Each session's newest attributed event (Unix ms), from one grouped read per source — what the
/// overview and a session's summary judge stalled by. The registry's starts and ends are added per
/// session by [`summarize`].
fn last_events(
    conn: &Connection,
    bindings: &Bindings,
    held: &[Held],
) -> Result<HashMap<String, i64>> {
    let mut last: HashMap<String, i64> = HashMap::new();
    let mut note = |source: Source, actor: &str, at: i64| {
        for s in speaks_for(bindings, source, actor) {
            let v = last.entry(s).or_insert(at);
            *v = (*v).max(at);
        }
    };
    for (source, sql) in last_event_reads() {
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?))
        })?;
        for row in rows {
            if let (Some(actor), Some(at)) = row? {
                note(source, &actor, at);
            }
        }
    }
    for h in held {
        if let Some(at) = h.at_ms {
            note(Source::Claim, &h.owner, at);
        }
    }
    Ok(last)
}

/// [`last_events`]' grouped reads: each actor's newest event in the status log, the workflow log and
/// the review facts.
///
/// The time is converted once per group, of the group's greatest stored text (`ms(max(at))`), never
/// per row: every writer stamps these columns with the one fixed-width formatter `ms` reads, so text
/// order is time order (`stored_transition_times_order_as_text` pins it). With
/// `idx_task_transitions_agent_at` and `idx_workflow_transitions_actor_at` (V058) the first two are
/// index-only scans (`the_newest_event_reads_scan_only_their_index` pins it).
fn last_event_reads() -> [(Source, String); 3] {
    [
        (
            Source::Status,
            format!(
                "SELECT t.agent_id, {at} FROM task_transitions t JOIN items i ON i.id = t.item_id
                  WHERE t.agent_id LIKE 'session:%' OR t.agent_id LIKE 'agent:%'
                     OR t.agent_id LIKE 'claude-session:%'
                  GROUP BY t.agent_id",
                at = ms("max(t.at)")
            ),
        ),
        (
            Source::Workflow,
            format!(
                "SELECT w.actor, {at} FROM workflow_transitions w JOIN items i ON i.id = w.item_id
                  WHERE w.actor LIKE 'session:%' OR instr(w.actor, '@') > 0
                  GROUP BY w.actor",
                at = ms("max(w.at)")
            ),
        ),
        (
            Source::Review,
            format!(
                "SELECT {REVIEW_ACTOR}, {at} {REVIEW_FROM} GROUP BY 1",
                at = ms("max(coalesce(rr.recorded_at, v.at))")
            ),
        ),
    ]
}

/// `session`'s newest attributed event (Unix ms): each source read newest first, from the session's
/// own actors, to its first row [`speaks_for`] gives the session — the per-session form of
/// [`last_events`], so a page of one session does not group every session's logs. The read stops at
/// `NEWEST_PROBE` rows a source; the SQL test differs from [`speaks_for`] only on ids no jkb writes.
fn newest_of(
    conn: &Connection,
    bindings: &Bindings,
    held: &[Held],
    session: &str,
) -> Result<Option<i64>> {
    const NEWEST_PROBE: i64 = 64;
    let rows = Rows::Newest {
        session,
        before: None,
        limit: NEWEST_PROBE,
    };
    let ours = |source: Source, e: &Event| {
        e.actor
            .as_deref()
            .is_some_and(|a| speaks_for(bindings, source, a).iter().any(|s| s == session))
    };
    let mut newest: Option<i64> = None;
    for (source, read) in [
        (Source::Status, status_rows(conn, rows)?),
        (Source::Workflow, workflow_rows(conn, rows)?),
        (Source::Review, review_rows(conn, rows)?),
    ] {
        if let Some(e) = read.iter().find(|e| ours(source, e)) {
            newest = newest.max(Some(e.at_ms));
        }
    }
    for e in held.iter().filter_map(claim_event) {
        if ours(Source::Claim, &e) {
            newest = newest.max(Some(e.at_ms));
        }
    }
    Ok(newest)
}

/// One page of `session`'s events after `after`: each logged source read to at most a page past the
/// cursor, its claims and registry rows added, merged in timeline order. A source that filled its
/// read bounds the page at its last row, past which it may hold more, so nothing is skipped. Runs of
/// registry starts and ends are folded before the page is cut ([`finish_page`]), so a page holds up
/// to [`PAGE_CAP`] entries after folding.
fn session_page(
    conn: &Connection,
    bindings: &Bindings,
    held: &[Held],
    session: &str,
    after: Option<Key>,
) -> Result<(Vec<Event>, Option<String>)> {
    let cap = PAGE_CAP + 1;
    let rows = Rows::Session {
        session,
        after,
        limit: i64::try_from(cap).unwrap_or(i64::MAX),
    };
    let ours = |source: Source, e: &Event| {
        e.actor
            .as_deref()
            .is_some_and(|a| speaks_for(bindings, source, a).iter().any(|s| s == session))
    };
    let mut merged = Vec::new();
    let mut bound: Option<Key> = None;
    for (source, read) in [
        (Source::Status, status_rows(conn, rows)?),
        (Source::Workflow, workflow_rows(conn, rows)?),
        (Source::Review, review_rows(conn, rows)?),
    ] {
        if read.len() >= cap {
            if let Some(last) = read.last() {
                bound = Some(bound.map_or(last.key(), |b| b.min(last.key())));
            }
        }
        merged.extend(read.into_iter().filter(|e| ours(source, e)));
    }
    let past = |e: &Event| after.is_none_or(|c| e.key() > c);
    merged.extend(
        held.iter()
            .filter_map(claim_event)
            .filter(|e| ours(Source::Claim, e) && past(e)),
    );
    merged.extend(
        registry_events(&claude_session::holders(conn, session)?)
            .into_iter()
            .filter(|e| past(e)),
    );
    sort(&mut merged);
    if let Some(b) = bound {
        merged.retain(|e| e.key() <= b);
    }
    Ok(finish_page(merged, bound, PAGE_CAP))
}

/// The statement [`exec_rows`] runs. It searches `exec_requests_session` by the session and sorts
/// what it finds; a backward walk of `idx_exec_requests_created` (exec migration V4) would give the
/// order unsorted but read every session's requests to find this one's, so a plan pin holds it to
/// the session index.
pub(crate) fn exec_sql(rows: Rows<'_>) -> String {
    format!(
        "SELECT e.id, e.created_at, i.uid, e.state, e.session, e.agent_type, e.role, e.reason,
                e.target, e.dir, e.argv, e.outcome, e.refuse_reason, e.exit_status, e.note,
                e.ended_at - e.started_at
           FROM exec_requests e LEFT JOIN items i ON i.id = e.task_id
         {window}",
        window = rows.window("e.created_at", "e.id", "e.task_id", "e.session = ?1")
    )
}

/// A session's run requests as events, newest first ([`Rows::Newest`] only): each at the time it was
/// asked — a key that never moves, so a page's cursor holds while a run is waiting or running — with
/// its state as the event and how it ended as its outcome and exit.
fn exec_rows(conn: &Connection, rows: Rows<'_>) -> Result<Vec<Event>> {
    debug_assert!(matches!(rows, Rows::Newest { .. }));
    let mut stmt = conn.prepare_cached(&exec_sql(rows))?;
    let read = stmt
        .query_map(rusqlite::params_from_iter(rows.bind(Source::Exec)), |r| {
            let mut e = Event::bare(r.get(1)?, Source::Exec, r.get(0)?, r.get::<_, String>(3)?);
            e.task = r.get(2)?;
            // The subagent that asked, by its type; the session itself when the main agent did.
            e.actor = Some(
                r.get::<_, Option<String>>(5)?
                    .unwrap_or(r.get::<_, String>(4)?),
            );
            e.role = Some(r.get(6)?);
            e.reason = Some(r.get(7)?);
            let target: String = r.get(8)?;
            let dir: String = r.get(9)?;
            let note: Option<String> = r.get(14)?;
            e.detail = Some(match note {
                Some(n) => format!("{target} · {dir} · {n}"),
                None => format!("{target} · {dir}"),
            });
            let refuse: Option<String> = r.get(12)?;
            e.refused = refuse.is_some();
            e.outcome = r.get::<_, Option<String>>(11)?.or(refuse);
            e.exit = r.get(13)?;
            e.duration_ms = r.get(15)?;
            Ok((e, r.get::<_, String>(10)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    read.into_iter()
        .map(|(mut e, argv)| {
            let parsed: Vec<String> = serde_json::from_str(&argv).map_err(|err| {
                invalid(format!(
                    "run request {} has an unreadable argv: {err}",
                    e.id
                ))
            })?;
            e.argv = Some(parsed);
            Ok(e)
        })
        .collect()
}

/// The design prompt `session` was started with, as an event at the time it was recorded: what
/// launched it (`discuss`, `play`, `task` or `new`), its title, its design, and what it was started
/// on. `None` for a session no launch recorded.
fn prompt_event(conn: &Connection, session: &str) -> Result<Option<Event>> {
    let Some(p) = design::prompts::of_session(conn, session)? else {
        return Ok(None);
    };
    let Some(id) = item::id_for_uid(conn, &p.uid)? else {
        return Ok(None);
    };
    let Some(at) = at_ms(conn, &p.created_at)? else {
        return Ok(None);
    };
    let mut e = Event::bare(at, Source::Prompt, id.get(), p.launch.as_str());
    e.actor = Some(p.session);
    e.detail = Some(p.title);
    e.design = Some(p.design);
    e.subject = p.subject;
    e.quote = p.quote;
    Ok(Some(e))
}

/// `session`'s "work autonomously" nudges and toggle changes as events, from exec
/// ([`crate::claude_session::SESSION_EXEC`]); none without it.
fn autonomy_events(conn: &crate::Conn<'_>, session: &str) -> Result<Vec<Event>> {
    let Some(exec) = conn.registry().get(&crate::claude_session::SESSION_EXEC) else {
        return Ok(Vec::new());
    };
    Ok(exec
        .autonomy_history(conn, session)?
        .into_iter()
        .map(|h| {
            let mut e = Event::bare(h.at_ms, Source::Autonomy, h.id, h.event);
            e.actor = Some(h.actor);
            e.detail = Some(h.detail).filter(|d| !d.is_empty());
            e
        })
        .collect())
}

/// One page of `session`'s events before `before`, newest first: [`session_page`] mirrored, with
/// the session's run requests and its design prompt added. Each logged source is read to at most a
/// page before the cursor; a source that filled its read bounds the page at its oldest row, before
/// which it may hold more, so nothing is skipped. Registry runs are folded before the cut, as there.
fn session_newest_page(
    conn: &crate::Conn<'_>,
    bindings: &Bindings,
    held: &[Held],
    session: &str,
    before: Option<Key>,
    limit: usize,
) -> Result<(Vec<Event>, Option<String>)> {
    let cap = limit + 1;
    let rows = Rows::Newest {
        session,
        before,
        limit: i64::try_from(cap).unwrap_or(i64::MAX),
    };
    let ours = |source: Source, e: &Event| {
        e.actor
            .as_deref()
            .is_some_and(|a| speaks_for(bindings, source, a).iter().any(|s| s == session))
    };
    let mut merged = Vec::new();
    let mut bound: Option<Key> = None;
    for (source, read) in [
        (Source::Status, status_rows(conn, rows)?),
        (Source::Workflow, workflow_rows(conn, rows)?),
        (Source::Review, review_rows(conn, rows)?),
        (Source::Exec, exec_rows(conn, rows)?),
    ] {
        if read.len() >= cap {
            if let Some(last) = read.last() {
                bound = Some(bound.map_or(last.key(), |b| b.max(last.key())));
            }
        }
        // A run request names its session outright; the logs name an actor attribution decides.
        merged.extend(
            read.into_iter()
                .filter(|e| source == Source::Exec || ours(source, e)),
        );
    }
    let past = |e: &Event| before.is_none_or(|c| e.key() < c);
    merged.extend(
        held.iter()
            .filter_map(claim_event)
            .filter(|e| ours(Source::Claim, e) && past(e)),
    );
    merged.extend(
        registry_events(&claude_session::holders(conn, session)?)
            .into_iter()
            .filter(|e| past(e)),
    );
    merged.extend(prompt_event(conn, session)?.filter(|e| past(e)));
    merged.extend(
        autonomy_events(conn, session)?
            .into_iter()
            .filter(|e| past(e)),
    );
    merged.sort_by_key(|e| std::cmp::Reverse(e.key()));
    if let Some(b) = bound {
        merged.retain(|e| e.key() >= b);
    }
    Ok(finish_page(merged, bound, limit))
}

// -------------------------------------------------------------------------------------------
// Sessions
// -------------------------------------------------------------------------------------------

/// A session at a glance: what the overview lists and a session's timeline heads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    /// The Claude Code session id.
    pub session: String,
    /// `live`, `ended` or `unknown` (no registry row: never recorded, or pruned).
    pub state: String,
    /// The working directory its most recently seen process reported.
    pub cwd: Option<String>,
    /// When it first started, as far as the registry remembers (Unix ms).
    pub started_at_ms: Option<i64>,
    /// When it ended, once every process holding it has (Unix ms).
    pub ended_at_ms: Option<i64>,
    /// How many tasks it holds claims on now.
    pub claims: usize,
    /// Its newest event (Unix ms).
    pub last_event_ms: Option<i64>,
    /// It holds a claim, has not ended, and has fired nothing for [`STALLED_AFTER_MS`].
    pub stalled: bool,
    /// How long ago its last event was, when stalled.
    pub stalled_for_ms: Option<i64>,
}

/// A claim no session can be found from: a process's (`host:pid`), a session worktree opened
/// outside Claude Code, an unbound agent id, or an id in no known shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldClaim {
    /// The task.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its status.
    pub status: Option<String>,
    /// The claimant, as stored.
    pub owner: String,
    /// When the claim was taken (Unix ms).
    pub claimed_at_ms: Option<i64>,
}

/// `timeline.sessions`: the sessions worth showing, and the claims no session is attributed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overview {
    /// The `now` stalled was judged against (Unix ms).
    pub now_ms: i64,
    /// Every live session, and every other session that holds a claim; newest event first.
    pub sessions: Vec<SessionSummary>,
    /// Claims held by no session this can name.
    pub unattributed: Vec<HeldClaim>,
}

/// A task in a session's timeline: one swimlane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTask {
    /// The task.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its status now.
    pub status: Option<String>,
    /// The session holds its claim now.
    pub holds_claim: bool,
    /// When that claim was taken (Unix ms).
    pub claimed_at_ms: Option<i64>,
    /// The session's subagents bound to it.
    pub bound_agents: Vec<String>,
}

/// `timeline.session`: one session's tasks and the events it fired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTimeline {
    /// The session at a glance.
    pub summary: SessionSummary,
    /// The tasks it holds, acted on in this page, or is bound to: held first, then by first event,
    /// then bound. A client showing several pages unions them.
    pub tasks: Vec<SessionTask>,
    /// One page of its events: oldest first, or newest first from [`session_newest`].
    pub events: Vec<Event>,
    /// The cursor for the next page in the same direction (`after`, or `before` for a newest-first
    /// page), when there is one.
    pub next: Option<String>,
}

/// A session's swimlanes, in the order they were first named.
#[derive(Default)]
struct Lanes {
    order: Vec<String>,
    lanes: HashMap<String, SessionTask>,
}

impl Lanes {
    /// The lane for `uid`, opened at the end of the order if it is new.
    fn lane(&mut self, uid: &str) -> &mut SessionTask {
        if !self.lanes.contains_key(uid) {
            self.order.push(uid.to_owned());
        }
        self.lanes
            .entry(uid.to_owned())
            .or_insert_with(|| SessionTask {
                uid: uid.to_owned(),
                title: String::new(),
                status: None,
                holds_claim: false,
                claimed_at_ms: None,
                bound_agents: Vec::new(),
            })
    }
}

fn summarize(
    conn: &Connection,
    session: &str,
    claims: usize,
    attributed_last: Option<i64>,
    now_ms: i64,
) -> Result<SessionSummary> {
    let rows = claude_session::holders(conn, session)?;
    let state = claude_session::state(conn, session)?;
    let newest_seen = rows.iter().max_by_key(|r| r.seen_at);
    let registry = registry_events(&rows);
    let last_event_ms = registry
        .iter()
        .map(|e| e.at_ms)
        .chain(attributed_last)
        .max();
    let quiet_for = last_event_ms.map(|at| now_ms.saturating_sub(at));
    let stalled = claims > 0
        && state != SessionState::Ended
        && quiet_for.is_none_or(|q| q > STALLED_AFTER_MS);
    Ok(SessionSummary {
        session: session.to_owned(),
        state: state.as_str().to_owned(),
        cwd: newest_seen.map(|r| r.cwd.clone()),
        started_at_ms: rows.iter().filter_map(|r| r.started_at).min(),
        ended_at_ms: (state == SessionState::Ended)
            .then(|| rows.iter().filter_map(|r| r.ended_at).max())
            .flatten(),
        claims,
        last_event_ms,
        stalled,
        stalled_for_ms: if stalled { quiet_for } else { None },
    })
}

/// Each held claim's sessions, and the claims none is found for.
fn split_claims<'h>(
    bindings: &Bindings,
    held: &'h [Held],
) -> (HashMap<String, Vec<&'h Held>>, Vec<&'h Held>) {
    let mut by: HashMap<String, Vec<&Held>> = HashMap::new();
    let mut nobody = Vec::new();
    for h in held {
        let sessions = speaks_for(bindings, Source::Claim, &h.owner);
        if sessions.is_empty() {
            nobody.push(h);
        }
        for s in sessions {
            by.entry(s).or_default().push(h);
        }
    }
    (by, nobody)
}

/// A task a session holds, as `session.summary` lists its holds: a claim that speaks for it, or a
/// binding of one of its subagents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionHold {
    /// The task.
    pub id: ItemId,
    /// Another holds it too: its claim speaks for another session as well, or — the session holding
    /// only a binding — the claim is someone else's, or another session's subagent is bound to it.
    pub elsewhere: bool,
}

/// The tasks `session` holds: those whose claim speaks for it, in id order, then those only its
/// subagents are bound to — the same attribution as [`summary::summaries`].
///
/// # Errors
/// A database error.
pub(crate) fn holds_of(conn: &Connection, session: &str) -> Result<Vec<SessionHold>> {
    let bindings = Bindings::read(conn)?;
    let held = held_claims(conn, None)?;
    let mut out: Vec<SessionHold> = Vec::new();
    let mut claimed: HashMap<ItemId, Vec<String>> = HashMap::new();
    for h in &held {
        claimed.insert(h.id, speaks_for(&bindings, Source::Claim, &h.owner));
    }
    for h in &held {
        let sessions = &claimed[&h.id];
        if sessions.iter().any(|s| s == session) {
            out.push(SessionHold {
                id: h.id,
                elsewhere: sessions.len() > 1,
            });
        }
    }
    for (_, id) in bindings.by_session.get(session).into_iter().flatten() {
        if out.iter().any(|h| h.id == *id) {
            continue;
        }
        let elsewhere = claimed.contains_key(id)
            || bindings
                .by_session
                .iter()
                .any(|(s, b)| s != session && b.iter().any(|(_, t)| t == id));
        out.push(SessionHold { id: *id, elsewhere });
    }
    Ok(out)
}

/// The sessions a claimant id (`items.claimant_id`) speaks for: its own for a session's worktree
/// claim, its bindings' for a subagent's, none for anything else.
///
/// # Errors
/// A database error.
pub(crate) fn claimant_sessions(conn: &Connection, owner: &str) -> Result<Vec<String>> {
    if matches!(claimant(owner), Who::Nobody) {
        return Ok(Vec::new());
    }
    Ok(Bindings::read(conn)?.claimant_sessions(owner))
}

/// The sessions a workflow-log principal (`workflow_transitions.actor`) speaks for: the session
/// itself, or an attested subagent's bindings' — the attribution the timeline gives a workflow row.
///
/// # Errors
/// A database error.
pub(crate) fn principal_sessions(conn: &Connection, actor: &str) -> Result<Vec<String>> {
    let who = principal(actor);
    if matches!(who, Who::Nobody) {
        return Ok(Vec::new());
    }
    Ok(Bindings::read(conn)?.speaks_for(&who))
}

/// `timeline.sessions`: every live session (the registry's) and every other session holding a claim,
/// each with its claim count, newest event and stalled flag judged at `now_ms`; and the claims no
/// session is attributed.
///
/// # Errors
/// A database error.
pub fn sessions(conn: &Connection, now_ms: i64) -> Result<Overview> {
    let bindings = Bindings::read(conn)?;
    let held = held_claims(conn, None)?;
    let last = last_events(conn, &bindings, &held)?;
    let (claims, nobody) = split_claims(&bindings, &held);
    let mut names: BTreeSet<String> = claims.keys().cloned().collect();
    // The live page holds up to `LIST_CAP` processes, far beyond any real fleet.
    for row in claude_session::list(conn, false, None)?.rows {
        names.insert(row.session);
    }
    let mut sessions = names
        .iter()
        .map(|s| {
            summarize(
                conn,
                s,
                claims.get(s).map_or(0, Vec::len),
                last.get(s).copied(),
                now_ms,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    sessions.sort_by(|a, b| {
        b.last_event_ms
            .cmp(&a.last_event_ms)
            .then_with(|| a.session.cmp(&b.session))
    });
    let ids: Vec<ItemId> = nobody.iter().map(|h| h.id).collect();
    let metas = item::get_many(conn, &ids)?;
    let unattributed = nobody
        .iter()
        .map(|h| {
            let meta = metas.get(&h.id);
            HeldClaim {
                uid: h.uid.clone(),
                title: meta.map_or_else(|| h.uid.clone(), item::title_of),
                status: meta.and_then(|m| m.status.clone()),
                owner: h.owner.clone(),
                claimed_at_ms: h.at_ms,
            }
        })
        .collect();
    Ok(Overview {
        now_ms,
        sessions,
        unattributed,
    })
}

/// `timeline.session`: the tasks `session` holds or is bound to, and its events — what its claims'
/// session provenance and its subagents' bindings attribute to it, plus its registry starts and
/// ends — one page after `after`.
///
/// # Errors
/// [`Error::Types`] (validation) for a malformed session id or cursor; a database error.
pub fn session(
    conn: &Connection,
    session: &str,
    after: Option<&str>,
    now_ms: i64,
) -> Result<SessionTimeline> {
    if !is_session_id(session) {
        return Err(invalid(format!(
            "`{session}` is not a Claude Code session id"
        )));
    }
    let after = after.map(parse_cursor).transpose()?;
    session_timeline(conn, session, now_ms, |bindings, held| {
        session_page(conn, bindings, held, session, after)
    })
}

/// `timeline.session` newest first: one page of `session`'s events before `before` (the newest when
/// it is `None`), newest first, with its run requests ([`Source::Exec`]) and the design prompt it
/// was started with ([`Source::Prompt`]) among them — so the newest events never wait behind older
/// pages. The page's `next` is passed back as `before`.
///
/// # Errors
/// [`Error::Types`] (validation) for a malformed session id or cursor, or a run request whose argv
/// does not read; a database error.
pub fn session_newest(
    conn: &crate::Conn<'_>,
    session: &str,
    before: Option<&str>,
    now_ms: i64,
) -> Result<SessionTimeline> {
    session_newest_limited(conn, session, before, PAGE_CAP, now_ms)
}

/// [`session_newest`], a page of at most `limit` events (clamped to 1..=[`PAGE_CAP`]): a client's
/// first paint asks for a short page, so the newest events show before a whole page is read and
/// laid out, then pages back from its `next` as before.
///
/// # Errors
/// As [`session_newest`].
pub fn session_newest_limited(
    conn: &crate::Conn<'_>,
    session: &str,
    before: Option<&str>,
    limit: usize,
    now_ms: i64,
) -> Result<SessionTimeline> {
    let limit = limit.clamp(1, PAGE_CAP);
    if !is_session_id(session) {
        return Err(invalid(format!(
            "`{session}` is not a Claude Code session id"
        )));
    }
    let before = before.map(parse_cursor).transpose()?;
    session_timeline(conn, session, now_ms, |bindings, held| {
        session_newest_page(conn, bindings, held, session, before, limit)
    })
}

/// A session's summary and lanes around one page of its events, which `page` reads.
fn session_timeline(
    conn: &Connection,
    session: &str,
    now_ms: i64,
    page: impl FnOnce(&Bindings, &[Held]) -> Result<(Vec<Event>, Option<String>)>,
) -> Result<SessionTimeline> {
    let bindings = Bindings::read(conn)?;
    let held = held_claims(conn, None)?;
    let last = newest_of(conn, &bindings, &held, session)?;
    let (claims, _) = split_claims(&bindings, &held);
    let my_claims = claims.get(session).cloned().unwrap_or_default();
    let summary = summarize(conn, session, my_claims.len(), last, now_ms)?;
    let (mine, next) = page(&bindings, &held)?;

    // The swimlanes: held claims first, then tasks this page acted on by first event, then bound
    // tasks.
    let mut lanes = Lanes::default();
    for h in &my_claims {
        let t = lanes.lane(&h.uid);
        t.holds_claim = true;
        t.claimed_at_ms = h.at_ms;
    }
    for e in &mine {
        if let Some(uid) = &e.task {
            lanes.lane(uid);
        }
    }
    let bound = bindings
        .by_session
        .get(session)
        .cloned()
        .unwrap_or_default();
    let bound_ids: Vec<ItemId> = bound.iter().map(|(_, id)| *id).collect();
    let bound_metas = item::get_many(conn, &bound_ids)?;
    for (agent, id) in &bound {
        if let Some(m) = bound_metas.get(id) {
            lanes.lane(&m.uid).bound_agents.push(agent.clone());
        }
    }
    let Lanes { order, mut lanes } = lanes;
    let mut ids = Vec::new();
    for uid in &order {
        if let Some(id) = item::id_for_uid(conn, uid)? {
            ids.push((uid.clone(), id));
        }
    }
    let metas = item::get_many(conn, &ids.iter().map(|(_, id)| *id).collect::<Vec<_>>())?;
    for (uid, id) in &ids {
        if let (Some(t), Some(m)) = (lanes.get_mut(uid), metas.get(id)) {
            t.title = item::title_of(m);
            t.status.clone_from(&m.status);
        }
    }
    let tasks = order
        .iter()
        .filter_map(|u| lanes.remove(u))
        .map(|mut t| {
            if t.title.is_empty() {
                t.title.clone_from(&t.uid);
            }
            t
        })
        .collect();

    Ok(SessionTimeline {
        summary,
        tasks,
        events: mine,
        next,
    })
}

// -------------------------------------------------------------------------------------------
// A task
// -------------------------------------------------------------------------------------------

/// A transition a task's history has taken, and how often: one per (from, event, to), so an
/// override's destinations are counted apart, and two events between the same states are too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visited {
    /// From.
    pub from: String,
    /// The event: what the machine's table keys a row by, with `from`.
    pub event: String,
    /// To.
    pub to: String,
    /// How many times.
    pub count: u32,
    /// The last time (Unix ms).
    pub last_at_ms: i64,
}

/// Where a task's work went, from [`transition::landing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingView {
    /// `landed` (a live graft), `superseded` (a graft the task has since been put back to work
    /// past), or `none`.
    pub state: String,
    /// The branch it landed from.
    pub branch: Option<String>,
    /// Where it landed.
    pub onto: Option<String>,
    /// The newest pull request its history records ([`transition::Landing::shown_pr`]).
    pub pr: Option<i64>,
    /// Whether `pr` is an earlier repository's: recorded before a forge move, so no lookup trusts
    /// it and no display links it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pr_old_repository: bool,
    /// When it landed (Unix ms).
    pub at_ms: Option<i64>,
}

/// The claim a task holds now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimNow {
    /// The claimant, as stored.
    pub owner: String,
    /// Since when (Unix ms).
    pub claimed_at_ms: Option<i64>,
}

/// `timeline.task`'s facts about one task (the op adds the strategy's graph).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskTimeline {
    /// The task.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its status now.
    pub status: Option<String>,
    /// The strategy its newest pinning row names; `None` when it never pinned one (it runs the
    /// default, or predates the workflow log).
    pub strategy: Option<String>,
    /// Who holds it now.
    pub claim: Option<ClaimNow>,
    /// Where its work went.
    pub landing: LandingView,
    /// The phase edges its workflow history took, in first-taken order.
    pub visited: Vec<Visited>,
    /// The status edges its lifecycle history took, in first-taken order.
    pub visited_status: Vec<Visited>,
    /// One page of its events, oldest first.
    pub events: Vec<Event>,
    /// The cursor for the next page, when there is one.
    pub next: Option<String>,
}

/// The rows of the machines a source's events can be moves of: the task lifecycle for status rows,
/// every workflow graph for phase rows (a task can change graph with its strategy).
fn tables(source: Source) -> Vec<jkb_fsm::Table> {
    match source {
        Source::Status => vec![crate::lifecycle::machine().table()],
        Source::Workflow => crate::workflow::GraphId::ALL
            .iter()
            .map(|g| g.machine().table())
            .collect(),
        Source::Session
        | Source::Claim
        | Source::Review
        | Source::Exec
        | Source::Prompt
        | Source::Autonomy => Vec::new(),
    }
}

/// Whether `e` records a move: a row of its machine with this `from` and event, and this
/// destination (or one the caller names, an override). Not a move: a guard's refusal the lifecycle
/// records under the refused event's name (marked `refused` in its evidence, since a declared
/// self-loop such as `done --observed_landed--> done` writes the same states when it moves), a
/// `note`, an undo marker, and a row that pins or sets a strategy — none of those a row of any
/// table. A refusal written before the mark existed cannot be told from the move, and counts.
fn is_move(tables: &[jkb_fsm::Table], e: &Event) -> bool {
    let (Some(from), Some(to)) = (e.from.as_deref(), e.to.as_deref()) else {
        return false;
    };
    if e.refused {
        return false;
    }
    tables.iter().any(|t| {
        t.transitions
            .iter()
            .any(|r| r.from == from && r.event == e.event && r.to.is_none_or(|dest| dest == to))
    })
}

/// The moves `events` of one source took, counted, in first-taken order.
fn visited(events: &[Event], source: Source) -> Vec<Visited> {
    let tables = tables(source);
    let mut out: Vec<Visited> = Vec::new();
    for e in events
        .iter()
        .filter(|e| e.source == source && is_move(&tables, e))
    {
        let (Some(from), Some(to)) = (&e.from, &e.to) else {
            continue;
        };
        if let Some(v) = out
            .iter_mut()
            .find(|v| &v.from == from && v.event == e.event && &v.to == to)
        {
            v.count += 1;
            v.last_at_ms = v.last_at_ms.max(e.at_ms);
        } else {
            out.push(Visited {
                from: from.clone(),
                event: e.event.clone(),
                to: to.clone(),
                count: 1,
                last_at_ms: e.at_ms,
            });
        }
    }
    out
}

fn at_ms(conn: &Connection, iso: &str) -> Result<Option<i64>> {
    let sql = format!("SELECT {}", ms("?1"));
    Ok(conn
        .prepare_cached(&sql)?
        .query_row([iso], |r| r.get::<_, Option<i64>>(0))
        .optional()?
        .flatten())
}

/// `timeline.task`: a task's workflow moves, status moves, current claim and review facts merged
/// into one list (by time, then source, then row id), the edges it visited, and where its work went.
///
/// # Errors
/// [`Error::Types`] not-found for no such task, validation for a malformed cursor; a database error.
pub fn task(conn: &Connection, reference: &str, after: Option<&str>) -> Result<TaskTimeline> {
    let id = crate::task::resolve_ref(conn, reference)?
        .ok_or_else(|| not_found(format!("no task {reference}")))?;
    let meta = item::get(conn, id)?.ok_or_else(|| not_found(format!("no task {reference}")))?;
    let mut events = status_rows(conn, Rows::Task(id))?;
    let workflow = workflow_rows(conn, Rows::Task(id))?;
    let strategy = workflow
        .iter()
        .rev()
        .find(|e| e.detail.is_some())
        .map(|e| e.reason.clone().unwrap_or_default());
    events.extend(workflow);
    events.extend(review_rows(conn, Rows::Task(id))?);
    let claim = held_claims(conn, Some(id))?.pop().map(|h| {
        events.extend(claim_event(&h));
        ClaimNow {
            owner: h.owner,
            claimed_at_ms: h.at_ms,
        }
    });
    sort(&mut events);
    let landing = transition::landing(conn, id)?;
    let (pr, pr_old_repository) = landing
        .shown_pr()
        .map_or((None, false), |(n, old)| (Some(n), old));
    let landing = match (landing.live(), landing.superseded()) {
        (Some(row), _) => LandingView {
            state: "landed".to_owned(),
            branch: row.labels.branch.clone(),
            onto: row.labels.onto.clone(),
            pr,
            pr_old_repository,
            at_ms: at_ms(conn, &row.at)?,
        },
        (None, Some((row, _))) => LandingView {
            state: "superseded".to_owned(),
            branch: row.labels.branch.clone(),
            onto: row.labels.onto.clone(),
            pr,
            pr_old_repository,
            at_ms: at_ms(conn, &row.at)?,
        },
        (None, None) => LandingView {
            state: "none".to_owned(),
            branch: None,
            onto: None,
            pr,
            pr_old_repository,
            at_ms: None,
        },
    };
    let visited_phases = visited(&events, Source::Workflow);
    let visited_status = visited(&events, Source::Status);
    let (events, next) = page(events, after)?;
    Ok(TaskTimeline {
        uid: meta.uid.clone(),
        title: item::title_of(&meta),
        status: meta.status,
        strategy,
        claim,
        landing,
        visited: visited_phases,
        visited_status,
        events,
        next,
    })
}

/// The agents that spoke for a task, by [`speaks_for`]'s rule over its status moves, workflow moves,
/// review rounds and claim, plus every subagent bound to it (`agent_bindings`): `(session, None)` for
/// a session's main agent, `(session, Some(agent))` for a subagent. Sorted, each once. Agent tracing
/// reads it to find whose activity a task's trace holds.
///
/// # Errors
/// [`Error::Types`] not-found for no such task; a database error.
pub fn task_agents(conn: &Connection, reference: &str) -> Result<Vec<(String, Option<String>)>> {
    let id = crate::task::resolve_ref(conn, reference)?
        .ok_or_else(|| not_found(format!("no task {reference}")))?;
    let bindings = Bindings::read(conn)?;
    let mut events = status_rows(conn, Rows::Task(id))?;
    events.extend(workflow_rows(conn, Rows::Task(id))?);
    events.extend(review_rows(conn, Rows::Task(id))?);
    events.extend(held_claims(conn, Some(id))?.iter().filter_map(claim_event));
    let mut out: BTreeSet<(String, Option<String>)> = BTreeSet::new();
    for e in &events {
        let Some(actor) = e.actor.as_deref() else {
            continue;
        };
        let who = match e.source {
            Source::Status | Source::Claim => claimant(actor),
            Source::Workflow | Source::Review => principal(actor),
            Source::Session | Source::Exec | Source::Prompt | Source::Autonomy => Who::Nobody,
        };
        match &who {
            Who::Session(s) => {
                out.insert((s.clone(), None));
            }
            Who::Agent(a) => {
                for s in bindings.speaks_for(&who) {
                    out.insert((s, Some(a.clone())));
                }
            }
            Who::Nobody => {}
        }
    }
    for (session, bound) in &bindings.by_session {
        for (agent, item) in bound {
            if *item == id {
                out.insert((session.clone(), Some(agent.clone())));
            }
        }
    }
    Ok(out.into_iter().collect())
}

// -------------------------------------------------------------------------------------------
// A plan
// -------------------------------------------------------------------------------------------

/// How many of a plan's tasks stood where, from one moment on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanPoint {
    /// From when (Unix ms).
    pub at_ms: i64,
    /// Open or blocked.
    pub open: u32,
    /// In progress or awaiting review.
    pub in_progress: u32,
    /// Done.
    pub done: u32,
    /// Cancelled, shown apart from done.
    pub cancelled: u32,
}

/// `timeline.plan`: a plan's tasks replayed into change points.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanTimeline {
    /// The plan.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// How many tasks its steps hold.
    pub tasks: usize,
    /// One point per moment the counts changed, oldest first.
    pub points: Vec<PlanPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Open,
    InProgress,
    Done,
    Cancelled,
}

fn bucket(status: &str) -> Option<Bucket> {
    match status {
        "open" | "blocked" => Some(Bucket::Open),
        "in_progress" | "needs_review" => Some(Bucket::InProgress),
        "done" => Some(Bucket::Done),
        "cancelled" => Some(Bucket::Cancelled),
        _ => None,
    }
}

impl PlanPoint {
    fn slot(&mut self, b: Bucket) -> &mut u32 {
        match b {
            Bucket::Open => &mut self.open,
            Bucket::InProgress => &mut self.in_progress,
            Bucket::Done => &mut self.done,
            Bucket::Cancelled => &mut self.cancelled,
        }
    }
}

/// The change points of `tasks`: each enters at its creation in the status its history starts from
/// (or its status now, with no history), and moves with each status transition after.
///
/// # Errors
/// A database error.
pub fn plan_points(conn: &Connection, tasks: &[ItemId]) -> Result<Vec<PlanPoint>> {
    // (at, order, leaving, entering)
    let mut moves: Vec<(i64, usize, Option<Bucket>, Option<Bucket>)> = Vec::new();
    let created_sql = format!(
        "SELECT {}, status FROM items WHERE id = ?1",
        ms("created_at")
    );
    for &id in tasks {
        let Some((created, now_status)) = conn
            .prepare_cached(&created_sql)?
            .query_row([id.get()], |r| {
                Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .optional()?
        else {
            continue;
        };
        let history = status_rows(conn, Rows::Task(id))?;
        let first = history
            .first()
            .map_or(now_status, |e| e.from.clone().or_else(|| e.to.clone()));
        let mut current = first.as_deref().and_then(bucket);
        let start = created
            .or_else(|| history.first().map(|e| e.at_ms))
            .unwrap_or_default();
        moves.push((start, moves.len(), None, current));
        for e in &history {
            let next = e.to.as_deref().and_then(bucket);
            if next != current {
                moves.push((e.at_ms.max(start), moves.len(), current, next));
                current = next;
            }
        }
    }
    moves.sort_by_key(|m| (m.0, m.1));
    let mut points: Vec<PlanPoint> = Vec::new();
    let mut now = PlanPoint {
        at_ms: 0,
        open: 0,
        in_progress: 0,
        done: 0,
        cancelled: 0,
    };
    for (at, _, leaving, entering) in moves {
        if let Some(b) = leaving {
            let n = now.slot(b);
            *n = n.saturating_sub(1);
        }
        if let Some(b) = entering {
            *now.slot(b) += 1;
        }
        now.at_ms = at;
        match points.last_mut() {
            Some(p) if p.at_ms == at => *p = now,
            _ => points.push(now),
        }
    }
    Ok(points)
}

/// `timeline.plan`: the plan's step tasks (subtasks included, as the plan lists them) replayed into
/// change points of open, in progress, done and cancelled.
///
/// # Errors
/// The plan engine's refusal for an unknown plan; a database error.
pub fn plan(conn: &crate::Conn<'_>, uid: &str) -> Result<PlanTimeline> {
    let view = crate::plan::show(conn, uid)?;
    let mut ids = Vec::new();
    for t in view.tasks() {
        if let Some(id) = item::id_for_uid(conn, &t.uid)? {
            ids.push(id);
        }
    }
    Ok(PlanTimeline {
        uid: view.uid.clone(),
        title: view.title.clone(),
        tasks: ids.len(),
        points: plan_points(conn, &ids)?,
    })
}

#[cfg(test)]
mod tests;
