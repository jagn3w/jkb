//! Where each task stands at a glance, in three plain states: **being worked on now**, **claimed**
//! (held, nobody on it now) and **waiting** (untouched). Derived here once, from the harness's own
//! evidence, so the queue, the board, the session summary and Execute all read the same answer.
//!
//! **The evidence, never a clock.** A task is being worked on when a subagent that is running (its
//! activity later than its latest end: [`crate::claude_session::running_subagents`], which ends a
//! subagent with the process that ran it) is bound to it or to its group's lead, when a run request
//! for it is running, or when the session that holds its claim was launched for exactly this task, or
//! for its plan, and that session's process is live and not waiting on the operator. A claim alone is
//! never "being worked on": a coordinator holding work nobody is on is the operator's own example.
//! How long a claim has been idle is shown, never judged: no timeout makes a quiet claim stale. Only a
//! holder whose session is proved ended ([`crate::claude_session::state`]) reads as one that can be
//! taken over, through the existing `task reclaim` rules.
//!
//! **A session launched on a plan is on the plan** ([`launched_live`]) while it is live, whether or
//! not it holds a claim now — but that never marks the plan's tasks as being worked on: a launch
//! alone is not, any more than a claim alone is. Execute reads it to refuse a second run.
//!
//! **A fixed number of statements** whatever the number of tasks: every source is read once, batched,
//! and the derivation is over maps.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use jkb_types::{ItemId, TaskStatus};

use crate::claude_session::{SessionState, SESSION_EXEC};
use crate::design::{prompts, STEP_KIND};
use crate::plan;
use crate::plan::snapshot::{Snapshot, TaskGraph, UpGraph, UP_DEPTH};
use crate::roles::{self, Role};
use crate::timeline::{self, Bindings, LiveAgent, Source};
use crate::Result;

/// The longest shown session name, in characters.
const MAX_NAME_CHARS: usize = 80;

/// Where one task stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorkState {
    /// Someone is on it now.
    Active {
        /// Who: each agent or session on it.
        who: Vec<Worker>,
    },
    /// Held, and nobody is on it now.
    Claimed {
        /// Who holds it.
        holder: Holder,
        /// The newest thing the holder's session did on it or its group (Unix ms); `None` when none
        /// is recorded. Shown as "idle for …", never judged.
        idle_since_ms: Option<i64>,
        /// The holder's session is proved ended: nobody can be working on it, and it can be taken
        /// over (`task reclaim`).
        holder_ended: bool,
        /// It was sent to a session that has neither taken nor declined it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sent: Option<Sent>,
    },
    /// In the queue, untouched: nobody holds it.
    Waiting,
}

impl WorkState {
    /// The state's word: `active`, `claimed` or `waiting`.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Active { .. } => "active",
            Self::Claimed { .. } => "claimed",
            Self::Waiting => "waiting",
        }
    }
}

/// An agent or session on a task now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worker {
    /// The Claude Code session.
    pub session: String,
    /// What the session is called.
    pub session_name: String,
    /// The subagent; `None` for the session's main agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Its role, as the operator's agent-type map (or the run request) gives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Its type, as the harness reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// Since when it has been on it (Unix ms): the subagent's start, the run's start, or the launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    /// A harness ticket of it is live now: a tool call is in flight.
    #[serde(default)]
    pub in_tool_call: bool,
}

/// Whether a holder's session is live, ended or unknown ([`SessionState`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HolderSession {
    /// A process of it is live.
    Live,
    /// Every process of it has ended: the one answer that is evidence.
    Ended,
    /// Nothing is known (no process row, or a pid-less one).
    Unknown,
}

impl From<SessionState> for HolderSession {
    fn from(s: SessionState) -> Self {
        match s {
            SessionState::Live => Self::Live,
            SessionState::Ended => Self::Ended,
            SessionState::Unknown => Self::Unknown,
        }
    }
}

/// Who holds a task's claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    /// The claimant, as the claim records it.
    pub claimant: String,
    /// The session it speaks for, when one is found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// What that session is called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    /// Whether that session is live.
    pub session_state: HolderSession,
}

/// A task sent to a session that has not taken or declined it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sent {
    /// The session.
    pub session: String,
    /// When (Unix ms).
    pub at_ms: i64,
}

/// A plan's (or a step's) unfinished tasks by state, and who is on them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanWork {
    /// Being worked on now.
    pub active: usize,
    /// Claimed, nobody on them now.
    pub claimed: usize,
    /// Waiting.
    pub waiting: usize,
    /// Who is on them, each once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub who: Vec<Worker>,
    /// The live sessions launched on the plan ([`launched_live`]): on it whether or not they hold a
    /// claim now. [`PlanWork::of`] leaves it empty; the caller fills it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<Worker>,
}

impl PlanWork {
    /// Count `state` in.
    pub fn add(&mut self, state: &WorkState) {
        match state {
            WorkState::Active { who } => {
                self.active += 1;
                for w in who {
                    if !self
                        .who
                        .iter()
                        .any(|o| o.session == w.session && o.agent_id == w.agent_id)
                    {
                        self.who.push(w.clone());
                    }
                }
            }
            WorkState::Claimed { .. } => self.claimed += 1,
            WorkState::Waiting => self.waiting += 1,
        }
    }

    /// The counts of `tasks`' states in `states`. A task `states` has no state for is finished (the
    /// derivation covers every unfinished task) and is not counted.
    #[must_use]
    pub fn of<'a>(
        tasks: impl IntoIterator<Item = &'a ItemId>,
        states: &HashMap<ItemId, WorkState>,
    ) -> Self {
        let mut out = Self::default();
        for t in tasks {
            if let Some(state) = states.get(t) {
                out.add(state);
            }
        }
        out
    }
}

// -------------------------------------------------------------------------------------------------
// Reading the evidence
// -------------------------------------------------------------------------------------------------

/// A running subagent.
struct Running {
    agent_type: Option<String>,
    started_at: i64,
}

/// A running run request for a task.
struct Run {
    session: String,
    agent_type: Option<String>,
    role: String,
    started_ms: Option<i64>,
}

/// What a session's launch record says it was started on.
struct Launched {
    /// The plan or task uid a *Play* named.
    subject: String,
    title: String,
    at_ms: Option<i64>,
}

/// What the derivation and [`launched_live`] both read of the sessions: which are live, what each
/// is called, and what each was launched on. Three batched statements, read in one place so the two
/// cannot disagree on the rule.
///
/// Every one of them is read for the **asked** sessions only: whether each is live
/// ([`SESSION_STATES_SQL`]), its name ([`SESSION_NAMES_SQL`]) and its launch record (by the record's
/// uid, [`read_launched`]), each a keyed search per session, never a read of every session the
/// registry ever recorded. The set is kept, and every lookup goes through [`Self::asked`], which a
/// test build holds to it: a new lookup of a session nobody read fails at once rather than reading as
/// unknown.
struct SessionFacts {
    asked: BTreeSet<String>,
    sessions: HashMap<String, SessionState>,
    names: HashMap<String, String>,
    launched: HashMap<String, Launched>,
}

/// [`crate::claude_session::state`] for each session of the JSON array `?1`, in one statement: a
/// search per session of the registry's state index (the sessions extension's V1), which holds
/// every column it counts.
const SESSION_STATES_SQL: &str = "SELECT session, count(*) FILTER (WHERE ended_at IS NULL),
            count(*) FILTER (WHERE pid = '')
       FROM claude_sessions WHERE session IN (SELECT value FROM json_each(?1)) GROUP BY session"; // harness-leak: the registry table the statement reads

/// What each session of the JSON array `?1` is called: a primary-key search each.
const SESSION_NAMES_SQL: &str =
    "SELECT session, coalesce(operator_name, claude_title, first_message)
       FROM claude_session_names WHERE session IN (SELECT value FROM json_each(?1))";

/// Every session with a process row not yet ended: a walk of the partial index of exactly those
/// rows (V060), whose predicate the `WHERE` repeats. What [`launched_live`] asks about: only a live
/// session's launch is listed.
const LIVE_SESSIONS_SQL: &str = "SELECT DISTINCT session FROM claude_sessions INDEXED BY idx_claude_sessions_live_seen WHERE ended_at IS NULL"; // harness-leak: the registry table the statement reads

/// The launch records of the sessions of the JSON array `?1`: each found by its uid
/// ([`prompts::uid_for`]), a search of the uid index per session. The unary `+` keeps the kind term
/// off `idx_items_kind_status`, which the planner would otherwise range-read row by row.
fn launched_sql() -> String {
    format!(
        "SELECT json_extract(metadata, '$.session'), json_extract(metadata, '$.launch'),
                json_extract(metadata, '$.subject'), COALESCE(content, ''), {at}
           FROM items WHERE uid IN (SELECT '{prefix}' || value FROM json_each(?1))
            AND +kind = ?2 AND json_valid(metadata)",
        at = timeline::ms("created_at"),
        prefix = prompts::UID_PREFIX,
    )
}

/// What each session of the JSON array `asked` was launched on, by session: its launch record's.
fn read_launched(conn: &Connection, asked: &str) -> Result<HashMap<String, Launched>> {
    Ok(conn
        .prepare_cached(&launched_sql())?
        .query_map(rusqlite::params![asked, prompts::PROMPT_KIND], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|(session, launch, subject, title, at_ms)| {
            let launch = launch?;
            (launch == prompts::Launch::Play.as_str() || launch == prompts::Launch::Task.as_str())
                .then_some(())?;
            Some((
                session?,
                Launched {
                    subject: subject?,
                    title,
                    at_ms,
                },
            ))
        })
        .collect())
}

impl SessionFacts {
    /// The facts of the sessions `asked`.
    fn read(conn: &Connection, asked: &BTreeSet<String>) -> Result<Self> {
        let list = crate::sql::json_strings(&asked.iter().cloned().collect::<Vec<_>>());
        let sessions = conn
            .prepare_cached(SESSION_STATES_SQL)?
            .query_map([&list], |r| {
                let (live, blind): (i64, i64) = (r.get(1)?, r.get(2)?);
                let state = match (live, blind) {
                    (0, 0) => SessionState::Ended,
                    (0, _) => SessionState::Unknown,
                    _ => SessionState::Live,
                };
                Ok((r.get::<_, String>(0)?, state))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let names = conn
            .prepare_cached(SESSION_NAMES_SQL)?
            .query_map([&list], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|(s, n)| n.map(|n| (s, n)))
            .collect();
        let launched = read_launched(conn, &list)?;
        Ok(Self {
            asked: asked.clone(),
            sessions,
            names,
            launched,
        })
    }

    /// `session`, as a lookup of these facts takes it: one the read was asked about.
    fn asked<'a>(&self, session: &'a str) -> &'a str {
        debug_assert!(
            self.asked.contains(session),
            "session {session} was looked up but not read: add it to the asked set"
        );
        session
    }

    /// What `session` is called: the name the operator gave it, Claude Code's title, its first
    /// message, its launch's title, else the start of its id.
    fn name(&self, session: &str) -> String {
        let session = self.asked(session);
        let name = self
            .names
            .get(session)
            .cloned()
            .or_else(|| {
                self.launched
                    .get(session)
                    .map(|l| l.title.clone())
                    .filter(|t| !t.is_empty())
            })
            .unwrap_or_else(|| format!("session {}", session.chars().take(8).collect::<String>()));
        name.chars().take(MAX_NAME_CHARS).collect()
    }

    fn state(&self, session: &str) -> SessionState {
        self.sessions
            .get(self.asked(session))
            .copied()
            .unwrap_or(SessionState::Unknown)
    }

    /// What `session` was launched on, if a launch record names it.
    fn launched(&self, session: &str) -> Option<&Launched> {
        self.launched.get(self.asked(session))
    }
}

/// The running run requests filed for a task: a walk of the partial index of exactly those rows
/// (`idx_exec_requests_running_task`, V066), whose predicate the `WHERE` repeats word for word.
/// Named by `INDEXED BY`, so a store without the index fails the read loudly instead of scanning
/// every request ever filed.
pub(crate) const RUNNING_RUNS_SQL: &str = "SELECT task_id, session, agent_type, role, started_at
       FROM exec_requests INDEXED BY idx_exec_requests_running_task
      WHERE state = 'running' AND task_id IS NOT NULL";

/// [`idle_since`]'s run-request arm: each asked task's newest request by session, a covering search
/// of `idx_exec_requests_task` (V066) per task.
pub(crate) const IDLE_RUNS_SQL: &str = "SELECT task_id, 2, session, max(created_at)
       FROM exec_requests INDEXED BY idx_exec_requests_task
      WHERE task_id IN (SELECT value FROM json_each(?1)) AND task_id IS NOT NULL
      GROUP BY task_id, session";

/// Which tasks the evidence is read for.
#[derive(Debug, Clone, Copy)]
enum Scope<'a> {
    /// Every task: what the board, the queue and Execute derive.
    All,
    /// Only these tasks and their groups' leads: what a session's summary derives for its holds.
    Tasks(&'a BTreeSet<ItemId>),
}

/// The running subagents: those whose activity is later than their latest end. Every one of them,
/// for [`Scope::All`]; [`Scope::running_sql`]'s pairs only, for a scope of tasks.
const RUNNING_SQL: &str = "SELECT a.session, a.agent_id, a.agent_type, a.started_at, a.last_active
       FROM claude_subagent_activity a
      WHERE NOT EXISTS (SELECT 1 FROM claude_subagent_ends e
                         WHERE e.session = a.session AND e.agent_id = a.agent_id
                           AND e.ended_at >= a.last_active)";

/// Each held task's group lead (`?2`, a JSON array of ids): a search of the tag index per task.
const SCOPED_LEADS_SQL: &str = "SELECT item_id, value FROM tag_applications WHERE facet = ?1
        AND item_id IN (SELECT value FROM json_each(?2))";

/// The tasks among the uids of `?1`: the leads' ids, resolved among tasks only, as the derivation's
/// uid map is built over the graph's tasks.
const LEAD_TASKS_SQL: &str =
    "SELECT id, uid FROM items WHERE uid IN (SELECT value FROM json_each(?1)) AND +kind = 'task'";

/// The bindings to the tasks of `?1`: a search of `idx_agent_bindings_point` per task.
const SCOPED_BOUND_SQL: &str = "SELECT session, agent_id, item_id FROM agent_bindings
      WHERE item_id IN (SELECT value FROM json_each(?1))";

impl Scope<'_> {
    /// [`RUNNING_SQL`], restricted for a scope of tasks to the `(session, agent)` pairs of the JSON
    /// array `?1` (the bound ones): a primary-key search each, not a read of every subagent ever
    /// seen (killed ones keep their activity row with no end).
    fn running_sql(self) -> String {
        match self {
            Self::All => RUNNING_SQL.to_owned(),
            Self::Tasks(_) => format!(
                "{RUNNING_SQL}
        AND (a.session, a.agent_id) IN
            (SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]') FROM json_each(?1))"
            ),
        }
    }
}

/// Everything the derivation reads, once.
struct Evidence {
    bindings: Bindings,
    /// Every binding in scope: (session, agent) → task.
    bound: Vec<Bound>,
    running: HashMap<(String, String), Running>,
    facts: SessionFacts,
    awaiting: HashSet<String>,
    /// Running run requests, by task.
    runs: HashMap<ItemId, Vec<Run>>,
    leads: HashMap<ItemId, String>,
    /// For a scope of tasks, the tasks their leads name; empty for [`Scope::All`].
    lead_tasks: BTreeSet<ItemId>,
    role_map: HashMap<String, Role>,
    claims: HashMap<ItemId, (String, Option<i64>)>,
    /// Tasks sent to a session and not yet taken or declined: the session, and when.
    sends: HashMap<ItemId, (String, i64)>,
}

/// The rows of `sql` with `params`, each `(item, value)`.
fn item_values<P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
) -> Result<Vec<(ItemId, String)>> {
    Ok(conn
        .prepare_cached(sql)?
        .query_map(params, |r| {
            Ok((ItemId::new(r.get(0)?), r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// A binding: (session, agent, task).
type Bound = (String, String, ItemId);

/// The reads of the evidence that grow with history, keyed by the scope's tasks.
struct InScope {
    leads: HashMap<ItemId, String>,
    lead_tasks: BTreeSet<ItemId>,
    bound: Vec<Bound>,
    running: HashMap<(String, String), Running>,
}

impl InScope {
    /// The leads, the bindings and the running bound subagents of `scope`: for a scope of tasks, the
    /// leads of the tasks, the bindings to the tasks and their leads, and the running subagents
    /// among those bindings.
    fn read(conn: &Connection, scope: Scope<'_>) -> Result<Self> {
        let bound_of = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Bound> {
            Ok((r.get(0)?, r.get(1)?, ItemId::new(r.get(2)?)))
        };
        let (leads, lead_tasks, bound) = match scope {
            Scope::All => (
                item_values(
                    conn,
                    "SELECT item_id, value FROM tag_applications WHERE facet = ?1",
                    [timeline::FACET_SWARM_LEAD],
                )?
                .into_iter()
                .collect(),
                BTreeSet::new(),
                conn.prepare_cached("SELECT session, agent_id, item_id FROM agent_bindings")?
                    .query_map([], bound_of)?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            ),
            Scope::Tasks(ids) => {
                let held = crate::sql::json_ids(ids.iter().map(|i| i.get()));
                let leads: HashMap<ItemId, String> = item_values(
                    conn,
                    SCOPED_LEADS_SQL,
                    rusqlite::params![timeline::FACET_SWARM_LEAD, held],
                )?
                .into_iter()
                .collect();
                let uids: Vec<String> = leads
                    .values()
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let lead_tasks: BTreeSet<ItemId> =
                    item_values(conn, LEAD_TASKS_SQL, [crate::sql::json_strings(&uids)])?
                        .into_iter()
                        .map(|(id, _)| id)
                        .collect();
                let r = crate::sql::json_ids(ids.iter().chain(&lead_tasks).map(|i| i.get()));
                let bound = conn
                    .prepare_cached(SCOPED_BOUND_SQL)?
                    .query_map([r], bound_of)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                (leads, lead_tasks, bound)
            }
        };
        let running = read_running(conn, scope, &bound)?;
        Ok(Self {
            leads,
            lead_tasks,
            bound,
            running,
        })
    }
}

/// The running subagents of `scope`: every one, or, for a scope of tasks, those of `bound`.
fn read_running(
    conn: &Connection,
    scope: Scope<'_>,
    bound: &[Bound],
) -> Result<HashMap<(String, String), Running>> {
    let running_of = |r: &rusqlite::Row<'_>| -> rusqlite::Result<((String, String), Running)> {
        Ok((
            (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
            Running {
                agent_type: r.get(2)?,
                started_at: r.get::<_, i64>(3)?.max(r.get::<_, i64>(4)?),
            },
        ))
    };
    let mut stmt = conn.prepare_cached(&scope.running_sql())?;
    let rows = match scope {
        Scope::All => stmt.query_map([], running_of)?,
        Scope::Tasks(_) => {
            let pairs = serde_json::to_string(
                &bound
                    .iter()
                    .map(|(s, a, _)| [s.as_str(), a.as_str()])
                    .collect::<Vec<_>>(),
            )
            .unwrap_or_else(|_| "[]".to_owned());
            stmt.query_map([pairs], running_of)?
        }
    };
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The evidence for `scope`. The reads that grow with history (the leads, the bindings, the running
/// subagents: [`InScope`]) are keyed by the scope's tasks; the rest (runs, claims, sends, who waits
/// on the operator, the role map) are live state and read whole.
fn read_evidence(conn: &crate::Conn<'_>, scope: Scope<'_>) -> Result<Evidence> {
    let bindings = Bindings::read(conn)?;
    let InScope {
        leads,
        lead_tasks,
        bound,
        running,
    } = InScope::read(conn, scope)?;
    let awaiting = crate::notify::open_sessions(conn)?
        .into_iter()
        .map(|r| r.session)
        .collect();
    let mut runs: HashMap<ItemId, Vec<Run>> = HashMap::new();
    let rows = conn
        .prepare_cached(RUNNING_RUNS_SQL)?
        .query_map([], |r| {
            Ok((
                ItemId::new(r.get(0)?),
                Run {
                    session: r.get(1)?,
                    agent_type: r.get(2)?,
                    role: r.get(3)?,
                    started_ms: r.get(4)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (task, run) in rows {
        runs.entry(task).or_default().push(run);
    }
    let role_map = roles::agent_type_map(conn)?.into_iter().collect();
    let claims: HashMap<ItemId, (String, Option<i64>)> = conn
        .prepare_cached(&claims_sql())?
        .query_map([], |r| Ok((ItemId::new(r.get(0)?), (r.get(1)?, r.get(2)?))))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let sends = match conn.registry().get(&SESSION_EXEC) {
        Some(exec) => exec.open_sends(conn)?,
        None => HashMap::new(),
    };
    let facts = SessionFacts::read(
        conn,
        &asked_sessions(&bindings, &bound, &running, &runs, &sends, &claims),
    )?;
    Ok(Evidence {
        bindings,
        bound,
        running,
        facts,
        awaiting,
        runs,
        leads,
        lead_tasks,
        role_map,
        claims,
        sends,
    })
}

/// Every session the derivation looks up, built the same way for every scope: the sessions of the
/// bound subagents that are running (a bound one that is not is never looked up), the runs', the
/// sends' and the claims' holders'. Not every session that ever bound a subagent: the bindings are
/// never pruned, so that set was in effect the whole registry.
fn asked_sessions(
    bindings: &Bindings,
    bound: &[Bound],
    running: &HashMap<(String, String), Running>,
    runs: &HashMap<ItemId, Vec<Run>>,
    sends: &HashMap<ItemId, (String, i64)>,
    claims: &HashMap<ItemId, (String, Option<i64>)>,
) -> BTreeSet<String> {
    let mut asked: BTreeSet<String> = bound
        .iter()
        .filter(|(s, a, _)| running.contains_key(&(s.clone(), a.clone())))
        .map(|(s, _, _)| s.clone())
        .collect();
    asked.extend(runs.values().flatten().map(|r| r.session.clone()));
    asked.extend(sends.values().map(|(s, _)| s.clone()));
    for (claimant, _) in claims.values() {
        asked.extend(holder_sessions(bindings, claimant));
    }
    asked
}

/// The sessions `claimant` speaks for, by `bindings`, each once in order.
fn holder_sessions(bindings: &Bindings, claimant: &str) -> Vec<String> {
    bindings
        .speaks_for(&timeline::claimant(claimant))
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

impl Evidence {
    fn name(&self, session: &str) -> String {
        self.facts.name(session)
    }

    fn state(&self, session: &str) -> SessionState {
        self.facts.state(session)
    }

    /// The sessions a claimant speaks for.
    fn holder_sessions(&self, claimant: &str) -> Vec<String> {
        holder_sessions(&self.bindings, claimant)
    }
}

/// The newest thing each claimed task's holder did on it or its group (Unix ms), by task: a workflow
/// move or status move whose actor speaks for the holder's session, a run request it filed for it,
/// one of its subagents bound to it being active, or the claim itself. Two batched statements over the
/// claimed tasks and their leads.
fn idle_since(
    conn: &Connection,
    ev: &Evidence,
    holders: &HashMap<ItemId, (Vec<String>, Vec<ItemId>)>,
) -> Result<HashMap<ItemId, i64>> {
    let ids: BTreeSet<i64> = holders
        .values()
        .flat_map(|(_, scope)| scope.iter().map(|i| i.get()))
        .collect();
    let mut by_item: HashMap<ItemId, Vec<(Source, String, i64)>> = HashMap::new();
    if !ids.is_empty() {
        let ids = crate::sql::json_ids(ids.iter().copied());
        let sql = format!(
            "SELECT item_id, 0, actor, max({w}) FROM workflow_transitions
              WHERE item_id IN (SELECT value FROM json_each(?1)) GROUP BY item_id, actor
             UNION ALL
             SELECT item_id, 1, agent_id, max({t}) FROM task_transitions
              WHERE item_id IN (SELECT value FROM json_each(?1)) AND agent_id IS NOT NULL
              GROUP BY item_id, agent_id
             UNION ALL
             {runs}",
            w = timeline::ms("at"),
            t = timeline::ms("at"),
            runs = IDLE_RUNS_SQL,
        );
        let rows = conn
            .prepare_cached(&sql)?
            .query_map([ids], |r| {
                Ok((
                    ItemId::new(r.get(0)?),
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (item, kind, actor, at) in rows {
            let Some(at) = at else { continue };
            let source = match kind {
                0 => Source::Workflow,
                1 => Source::Status,
                _ => Source::Exec,
            };
            by_item.entry(item).or_default().push((source, actor, at));
        }
    }
    let mut out = HashMap::new();
    for (task, (sessions, scope)) in holders {
        let mut newest: Option<i64> = ev.claims.get(task).and_then(|(_, at)| *at);
        let mut see = |at: i64| newest = Some(newest.map_or(at, |n| n.max(at)));
        for item in scope {
            for (source, actor, at) in by_item.get(item).map(Vec::as_slice).unwrap_or_default() {
                let who = match source {
                    Source::Workflow => timeline::principal(actor),
                    Source::Status => timeline::claimant(actor),
                    _ => timeline::Who::Session(actor.clone()),
                };
                if ev
                    .bindings
                    .speaks_for(&who)
                    .iter()
                    .any(|s| sessions.contains(s))
                {
                    see(*at);
                }
            }
            for (session, agent, bound) in &ev.bound {
                if bound == item && sessions.contains(session) {
                    if let Some(r) = ev.running.get(&(session.clone(), agent.clone())) {
                        see(r.started_at);
                    }
                }
            }
        }
        if let Some(n) = newest {
            out.insert(*task, n);
        }
    }
    Ok(out)
}

/// The plan (and step) a task sits under in `graph`, by uid: walked up its containers, through
/// tasks and steps, to the first plan. Written once for every [`TaskGraph`], so the whole graph and a
/// few tasks' ancestors are walked by the same rules.
pub(crate) fn plan_and_step<G: TaskGraph>(
    graph: &G,
    task: i64,
) -> (Option<String>, Option<String>) {
    let mut at = task;
    let mut step = None;
    for _ in 0..UP_DEPTH {
        let Some(up) = graph.parent_of(at) else { break };
        let Some(node) = graph.node(up) else { break };
        if node.kind == STEP_KIND {
            step = Some(node.uid.clone());
        } else if node.kind == plan::PLAN_KIND {
            return (Some(node.uid.clone()), step);
        } else if node.kind != "task" {
            break;
        }
        at = up;
    }
    (None, step)
}

/// Every claim held: each claimed item, its claimant and when it was claimed (ms). Its `WHERE` is
/// the partial index `idx_items_claimed`'s (V055), so it reads only the claimed rows, never every
/// item; a test pins that with `EXPLAIN QUERY PLAN`. Before the index, this one statement was most
/// of a work-queue read's time in a store of many chunks.
pub(crate) fn claims_sql() -> String {
    format!(
        "SELECT id, claimant_id, {at} FROM items WHERE claimant_id IS NOT NULL",
        at = timeline::ms("claimed_at")
    )
}

/// The plan `task` sits under, by uid, walked up its containers as the derivation's launch rule
/// walks them; `None` for a task under no plan.
///
/// # Errors
/// A database error.
pub fn plan_of(conn: &crate::Conn<'_>, task: ItemId) -> Result<Option<String>> {
    Ok(plan_and_step(&Snapshot::read(conn)?, task.get()).0)
}

/// The live sessions launched on each subject (a plan uid or a task uid), by subject: a session
/// whose launch record (a *Play* on a plan or a step, which names the plan, or on a task) names it
/// and that is live now. It is on that work whether or not it holds a claim now: a coordinator
/// claims nothing until it picks its first group, and releases a claim while a design waits for
/// approval. A session waiting on the operator still counts: it is still on the plan. One that has
/// ended does not, nor one with no process row or only pid-less ones: a launch whose Claude never
/// started would otherwise hold its plan forever, and a launch record cannot be released the way a
/// claim can. `live` is the harness tickets live now ([`LiveAgent`]), only for `in_tool_call`.
///
/// A fixed number of statements, whatever the number of plans: the live sessions (a walk of the
/// registry's partial index of rows not ended), then the same reads the derivation makes of them
/// ([`SessionFacts`]). Never a read of every launch record or of every session ever seen.
///
/// # Errors
/// A database error.
pub fn launched_live(
    conn: &Connection,
    live: &[LiveAgent],
) -> Result<HashMap<String, Vec<Worker>>> {
    // The sessions it is called for: the live ones, the only ones whose launch is listed.
    let live_sessions: BTreeSet<String> = conn
        .prepare_cached(LIVE_SESSIONS_SQL)?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let facts = SessionFacts::read(conn, &live_sessions)?;
    let mut out: HashMap<String, Vec<Worker>> = HashMap::new();
    for (session, l) in &facts.launched {
        if facts.state(session) != SessionState::Live {
            continue;
        }
        out.entry(l.subject.clone()).or_default().push(Worker {
            session: session.clone(),
            session_name: facts.name(session),
            agent_id: None,
            role: None,
            agent_type: None,
            since_ms: l.at_ms,
            in_tool_call: live
                .iter()
                .any(|a| a.session == *session && a.agent_id.is_none()),
        });
    }
    for v in out.values_mut() {
        v.sort_by(|a, b| {
            a.since_ms
                .cmp(&b.since_ms)
                .then_with(|| a.session.cmp(&b.session))
        });
    }
    Ok(out)
}

/// The work state of every unfinished task in `snap`, by id: **the one derivation** the queue, the
/// board, the session summary and Execute read. `live` is the harness tickets live now
/// ([`LiveAgent`]): only what marks a worker as in a tool call; a caller without them passes none.
///
/// # Errors
/// A database error.
pub(crate) fn of_tasks(
    conn: &crate::Conn<'_>,
    snap: &Snapshot,
    live: &[LiveAgent],
) -> Result<HashMap<ItemId, WorkState>> {
    derive(conn, snap, &read_evidence(conn, Scope::All)?, live, None)
}

/// **The one derivation** ([`of_tasks`]), over every unfinished task in `graph`, or only those in
/// `only`. A task's state reads its uid, its status and its containers from `graph`, never a step's
/// change mark or a body: so a held task's ancestors ([`UpGraph`]) serve it as well as the whole
/// graph, which `work_states_for_held_tasks_match_the_whole_derivation` holds it to.
#[allow(clippy::too_many_lines)] // the three states' rules, read top to bottom in one place
fn derive<G: TaskGraph>(
    conn: &crate::Conn<'_>,
    graph: &G,
    ev: &Evidence,
    live: &[LiveAgent],
    only: Option<&BTreeSet<ItemId>>,
) -> Result<HashMap<ItemId, WorkState>> {
    let task_ids = graph.task_ids();
    let uid_to_id: HashMap<&str, ItemId> = task_ids
        .iter()
        .filter_map(|id| graph.node(*id).map(|n| (n.uid.as_str(), ItemId::new(*id))))
        .collect();
    let in_call = |session: &str, agent: Option<&str>| {
        live.iter()
            .any(|l| l.session == session && l.agent_id.as_deref() == agent)
    };
    let role_of = |agent_type: Option<&str>| -> Option<String> {
        agent_type
            .and_then(|t| ev.role_map.get(t))
            .map(|r| r.as_str().to_owned())
    };

    // The running subagents bound to each task.
    let mut bound_running: HashMap<ItemId, Vec<Worker>> = HashMap::new();
    for (session, agent, item) in &ev.bound {
        if let Some(r) = ev.running.get(&(session.clone(), agent.clone())) {
            bound_running.entry(*item).or_default().push(Worker {
                session: session.clone(),
                session_name: ev.name(session),
                agent_id: Some(agent.clone()),
                role: role_of(r.agent_type.as_deref()),
                agent_type: r.agent_type.clone(),
                since_ms: Some(r.started_at),
                in_tool_call: in_call(session, Some(agent)),
            });
        }
    }

    let mut states: HashMap<ItemId, WorkState> = HashMap::new();
    let mut claimed: HashMap<ItemId, (Vec<String>, Vec<ItemId>)> = HashMap::new();
    for &id in &task_ids {
        let task = ItemId::new(id);
        if only.is_some_and(|ids| !ids.contains(&task)) {
            continue;
        }
        let Some(node) = graph.node(id) else { continue };
        if TaskStatus::is_terminal_str(node.status.as_deref()) {
            continue;
        }
        let lead = ev
            .leads
            .get(&task)
            .and_then(|l| uid_to_id.get(l.as_str()).copied())
            .filter(|l| *l != task);
        let mut who: Vec<Worker> = Vec::new();
        let mut push = |w: Worker| {
            if !who
                .iter()
                .any(|o| o.session == w.session && o.agent_id == w.agent_id)
            {
                who.push(w);
            }
        };
        for w in std::iter::once(task)
            .chain(lead)
            .filter_map(|t| bound_running.get(&t))
            .flatten()
        {
            push(w.clone());
        }
        for run in ev.runs.get(&task).map(Vec::as_slice).unwrap_or_default() {
            push(Worker {
                session: run.session.clone(),
                session_name: ev.name(&run.session),
                agent_id: None,
                role: Some(run.role.clone()),
                agent_type: run.agent_type.clone(),
                since_ms: run.started_ms,
                in_tool_call: in_call(&run.session, None),
            });
        }
        let claim = ev.claims.get(&task);
        let holder_sessions = claim
            .map(|(c, _)| ev.holder_sessions(c))
            .unwrap_or_default();
        // The holding session was launched for exactly this task or its plan, is live, and is not
        // waiting on the operator.
        let (plan_uid, _) = plan_and_step(graph, id);
        for s in &holder_sessions {
            let Some(l) = ev.facts.launched(s) else {
                continue;
            };
            let for_this = l.subject == node.uid || plan_uid.as_deref() == Some(l.subject.as_str());
            if for_this && ev.state(s) == SessionState::Live && !ev.awaiting.contains(s) {
                push(Worker {
                    session: s.clone(),
                    session_name: ev.name(s),
                    agent_id: None,
                    role: None,
                    agent_type: None,
                    since_ms: l.at_ms,
                    in_tool_call: in_call(s, None),
                });
            }
        }
        // Sent to a session that has not taken or declined it: claimed, by that session, until it
        // does — unless that session has ended, when nobody can take it and it is as if unsent.
        let sent = ev
            .sends
            .get(&task)
            .filter(|(s, _)| ev.state(s) != SessionState::Ended)
            .map(|(s, at)| Sent {
                session: s.clone(),
                at_ms: *at,
            });
        let state = if !who.is_empty() {
            WorkState::Active { who }
        } else if let (None, Some(sent)) = (claim, &sent) {
            let session_state = ev.state(&sent.session);
            WorkState::Claimed {
                holder: Holder {
                    claimant: format!("claude-session:{}", sent.session),
                    session: Some(sent.session.clone()),
                    session_name: Some(ev.name(&sent.session)),
                    session_state: session_state.into(),
                },
                idle_since_ms: Some(sent.at_ms),
                holder_ended: false,
                sent: Some(sent.clone()),
            }
        } else if let Some((claimant, _)) = claim {
            let session = holder_sessions.first().cloned();
            let session_state = session
                .as_deref()
                .map_or(SessionState::Unknown, |s| ev.state(s));
            claimed.insert(
                task,
                (
                    holder_sessions.clone(),
                    std::iter::once(task).chain(lead).collect(),
                ),
            );
            WorkState::Claimed {
                holder: Holder {
                    claimant: claimant.clone(),
                    session_name: session.as_deref().map(|s| ev.name(s)),
                    session,
                    session_state: session_state.into(),
                },
                idle_since_ms: None,
                holder_ended: session_state == SessionState::Ended,
                sent,
            }
        } else {
            WorkState::Waiting
        };
        states.insert(task, state);
    }
    let idle = idle_since(conn, ev, &claimed)?;
    for (task, at) in idle {
        if let Some(WorkState::Claimed { idle_since_ms, .. }) = states.get_mut(&task) {
            *idle_since_ms = Some(at);
        }
    }
    Ok(states)
}

/// [`of_tasks`] reading the graph itself.
///
/// # Errors
/// A database error.
pub fn all(conn: &crate::Conn<'_>, live: &[LiveAgent]) -> Result<HashMap<ItemId, WorkState>> {
    of_tasks(conn, &Snapshot::read(conn)?, live)
}

/// The work state of each unfinished task in `ids`, by id: [`all`] restricted to `ids`, the same
/// derivation, over the evidence of `ids` alone ([`Scope::Tasks`]) and a graph of their ancestors
/// alone ([`UpGraph`]). What a session's summary reads for the few tasks it holds: the whole graph
/// costs one entry per chunk edge, and the whole evidence one per binding ever made, neither of
/// which a held task's state reads (measured 2026-12-26 with the build pools busy: the containment
/// walk 631 ms a summary on average, the session states of every bound session 935 ms).
///
/// # Errors
/// A database error.
pub fn for_tasks(
    conn: &crate::Conn<'_>,
    ids: &BTreeSet<ItemId>,
    live: &[LiveAgent],
) -> Result<HashMap<ItemId, WorkState>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ev = read_evidence(conn, Scope::Tasks(ids))?;
    let seeds: BTreeSet<i64> = ids.iter().chain(&ev.lead_tasks).map(|i| i.get()).collect();
    derive(conn, &UpGraph::read(conn, &seeds)?, &ev, live, Some(ids))
}

#[cfg(test)]
pub(crate) mod tests;
