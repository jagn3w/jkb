//! Folding the spool and jkb's own tables into traces: build processes attributed to the tool calls
//! that ran them, agents with their turns, tools and run requests, and each agent's wall time split
//! into disjoint categories.
//!
//! **Attribution.** A build process belongs to its session. Within it, it belongs to the agent whose
//! shell tool call contains it in time and whose command token is `script:<the process's script>`.
//! One such call: attributed to it. Several or none: listed as unattributed, never dropped — the
//! same rule `timeline.rs` applies to claims. A process run under a run request hangs under that
//! request instead.

use std::collections::{BTreeMap, HashMap};

use jkb_types::trace::{Body, Record};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::{item, timeline, Result};

/// A session's main agent, or one of its subagents.
pub type AgentKey = (String, Option<String>);

/// Token counts summed over turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Tokens {
    /// Uncached input.
    pub input: u64,
    /// Cache reads.
    pub cache_read: u64,
    /// Cache writes.
    pub cache_write: u64,
    /// Output.
    pub out: u64,
}

impl Tokens {
    fn add(&mut self, t: &jkb_types::trace::Turn) {
        self.input += t.input;
        self.cache_read += t.cache_read;
        self.cache_write += t.cache_write;
        self.out += t.out;
    }

    /// Every input and output token.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.input + self.cache_read + self.cache_write + self.out
    }
}

/// The categories an agent's wall time is split into, in precedence order: where two overlap, the
/// earlier one takes the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// A build or test process ran.
    BuildTest,
    /// A model request was in flight.
    Model,
    /// Any other tool call.
    ToolOther,
    /// A run request waited for the operator's Run.
    OperatorRunWait,
    /// The main agent waited for the operator's next prompt.
    AwaitingUser,
}

impl Category {
    const ALL: [Self; 5] = [
        Self::BuildTest,
        Self::Model,
        Self::ToolOther,
        Self::OperatorRunWait,
        Self::AwaitingUser,
    ];
}

/// An agent's wall time, split into disjoint categories that sum exactly to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Breakdown {
    /// The whole.
    pub wall_ms: i64,
    /// [`Category::BuildTest`].
    pub build_test_ms: i64,
    /// [`Category::Model`].
    pub model_ms: i64,
    /// [`Category::ToolOther`].
    pub tool_other_ms: i64,
    /// [`Category::OperatorRunWait`].
    pub operator_run_wait_ms: i64,
    /// [`Category::AwaitingUser`].
    pub awaiting_user_ms: i64,
    /// None of the above.
    pub idle_ms: i64,
}

impl Breakdown {
    fn slot(&mut self, c: Option<Category>) -> &mut i64 {
        match c {
            Some(Category::BuildTest) => &mut self.build_test_ms,
            Some(Category::Model) => &mut self.model_ms,
            Some(Category::ToolOther) => &mut self.tool_other_ms,
            Some(Category::OperatorRunWait) => &mut self.operator_run_wait_ms,
            Some(Category::AwaitingUser) => &mut self.awaiting_user_ms,
            None => &mut self.idle_ms,
        }
    }

    /// The categories, in order, idle last.
    #[must_use]
    pub const fn parts(&self) -> [(&'static str, i64); 6] {
        [
            ("build_test", self.build_test_ms),
            ("model", self.model_ms),
            ("tool_other", self.tool_other_ms),
            ("operator_run_wait", self.operator_run_wait_ms),
            ("awaiting_user", self.awaiting_user_ms),
            ("idle", self.idle_ms),
        ]
    }

    /// Add another agent's breakdown to this one.
    pub fn add(&mut self, o: &Self) {
        self.wall_ms += o.wall_ms;
        self.build_test_ms += o.build_test_ms;
        self.model_ms += o.model_ms;
        self.tool_other_ms += o.tool_other_ms;
        self.operator_run_wait_ms += o.operator_run_wait_ms;
        self.awaiting_user_ms += o.awaiting_user_ms;
        self.idle_ms += o.idle_ms;
    }
}

/// Split `[start, end]` into disjoint categories: each category's spans are unioned first, then every
/// instant goes to the first category (in [`Category`] order) covering it, else to idle. The parts sum
/// exactly to `end - start`.
#[must_use]
pub fn partition(start: i64, end: i64, spans: &[(Category, i64, i64)]) -> Breakdown {
    let end = end.max(start);
    let mut out = Breakdown {
        wall_ms: end - start,
        ..Breakdown::default()
    };
    // (time, category index, +1/-1)
    let mut edges: Vec<(i64, usize, i32)> = Vec::new();
    for &(c, s, e) in spans {
        let (s, e) = (s.max(start), e.min(end));
        if s >= e {
            continue;
        }
        let i = Category::ALL.iter().position(|x| *x == c).unwrap_or(0);
        edges.push((s, i, 1));
        edges.push((e, i, -1));
    }
    edges.sort_unstable();
    let mut depth = [0i32; 5];
    let mut at = start;
    let mut k = 0;
    while k <= edges.len() {
        let next = edges.get(k).map_or(end, |e| e.0);
        if next > at {
            let top = depth.iter().position(|d| *d > 0).map(|i| Category::ALL[i]);
            *out.slot(top) += next - at;
            at = next;
        }
        if k == edges.len() {
            break;
        }
        // Apply every edge at this instant.
        while let Some(&(t, i, d)) = edges.get(k) {
            if t != next {
                break;
            }
            depth[i] += d;
            k += 1;
        }
    }
    out
}

/// A build process with the steps and processes that ran inside it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcNode {
    /// The `proc` record.
    pub record: Record,
    /// Its gate steps and test binaries.
    pub steps: Vec<Record>,
    /// Wrappers it ran (check.sh's test.sh).
    pub children: Vec<ProcNode>,
}

/// A tool call with the build processes attributed to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolNode {
    /// The `tool` record.
    pub record: Record,
    /// Its processes.
    pub procs: Vec<ProcNode>,
}

/// The top-level processes, by where they were attributed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Attributed {
    /// Under a tool call, by the tool record's id.
    pub by_tool: HashMap<String, Vec<ProcNode>>,
    /// Under a run request.
    pub by_exec: HashMap<i64, Vec<ProcNode>>,
    /// Neither: no tool call, or more than one, could have run it.
    pub unattributed: Vec<ProcNode>,
}

fn script_token(script: &str) -> String {
    format!("script:{}", script.strip_suffix(".sh").unwrap_or(script))
}

/// One process with its steps and its nested processes (at most 8 deep).
fn build<'a>(
    r: &'a Record,
    children: &HashMap<&'a str, Vec<&'a Record>>,
    steps: &mut HashMap<&'a str, Vec<Record>>,
    depth: usize,
) -> ProcNode {
    let kids = if depth < 8 {
        children
            .get(r.common.id.as_str())
            .map(|v| {
                v.iter()
                    .map(|c| build(c, children, steps, depth + 1))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    ProcNode {
        record: r.clone(),
        steps: steps.remove(r.common.id.as_str()).unwrap_or_default(),
        children: kids,
    }
}

/// Every process with its steps and nested processes, top-level ones returned.
fn proc_forest(records: &[Record]) -> Vec<ProcNode> {
    let procs: Vec<&Record> = records
        .iter()
        .filter(|r| matches!(r.body, Body::Proc(_)))
        .collect();
    let ids: std::collections::HashSet<&str> = procs.iter().map(|r| r.common.id.as_str()).collect();
    let mut steps: HashMap<&str, Vec<Record>> = HashMap::new();
    for r in records {
        if let (Body::Step(_), Some(p)) = (&r.body, r.common.parent.as_deref()) {
            if ids.contains(p) {
                steps.entry(p).or_default().push(r.clone());
            }
        }
    }
    let mut children: HashMap<&str, Vec<&Record>> = HashMap::new();
    let mut top: Vec<&Record> = Vec::new();
    for p in &procs {
        match p.common.parent.as_deref() {
            Some(parent) if ids.contains(parent) && parent != p.common.id => {
                children.entry(parent).or_default().push(p);
            }
            _ => top.push(p),
        }
    }
    top.into_iter()
        .map(|r| build(r, &children, &mut steps, 0))
        .collect()
}

/// Attribute every top-level process (see the module's rule).
#[must_use]
pub fn attribute(records: &[Record]) -> Attributed {
    let tools: Vec<&Record> = records
        .iter()
        .filter(|r| matches!(r.body, Body::Tool(_)))
        .collect();
    let mut out = Attributed::default();
    for node in proc_forest(records) {
        let r = &node.record;
        if let Some(x) = r.common.exec_request {
            out.by_exec.entry(x).or_default().push(node);
            continue;
        }
        let Body::Proc(p) = &r.body else { continue };
        let token = script_token(&p.script);
        let (start, end) = (r.common.start_ms, r.end_or_start());
        let candidates: Vec<&&Record> = tools
            .iter()
            .filter(|t| {
                let Body::Tool(tool) = &t.body else {
                    return false;
                };
                r.common.session.is_some()
                    && t.common.session == r.common.session
                    && tool.command_kind.as_deref() == Some(token.as_str())
                    && t.common.start_ms <= start
                    && end <= t.end_or_start()
            })
            .collect();
        if let [only] = candidates.as_slice() {
            out.by_tool
                .entry(only.common.id.clone())
                .or_default()
                .push(node);
        } else {
            out.unattributed.push(node);
        }
    }
    out
}

/// A run request, from jkb's `exec_requests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequestSpan {
    /// Its id.
    pub id: i64,
    /// The session that filed it.
    pub session: String,
    /// The subagent type that filed it; `None` for the main agent.
    pub agent_type: Option<String>,
    /// The task it names.
    pub task: Option<String>,
    /// Its state.
    pub state: String,
    /// When it was asked.
    pub created_ms: i64,
    /// When the operator's Run started it.
    pub started_ms: Option<i64>,
    /// When it ended.
    pub ended_ms: Option<i64>,
}

impl RunRequestSpan {
    /// How long it waited for the operator's Run: to its start, or to its end when it never started
    /// (declined, expired), or to `now` while pending.
    #[must_use]
    pub fn wait_ms(&self, now: i64) -> i64 {
        let until = self.started_ms.or(self.ended_ms).unwrap_or(now);
        (until - self.created_ms).max(0)
    }
}

/// Which run requests to read.
#[derive(Debug, Clone, Copy)]
pub enum RunFilter<'a> {
    /// A task's.
    Task(i64),
    /// A session's.
    Session(&'a str),
    /// Every one asked since this time.
    Since(i64),
    /// Every one still pending.
    Pending,
}

impl RunFilter<'_> {
    /// The `WHERE` clause of [`run_requests`] for this filter, which binds `?1`, and its value. A
    /// task's and a session's search their indexes (`idx_exec_requests_task`,
    /// `exec_requests_session`), and a window searches `idx_exec_requests_created` (exec migration
    /// V4) in the read's order. The pending ones walk `exec_requests_pending`, the partial index of
    /// the pending rows alone: a request expires unanswered within a day, so that walk reads what is
    /// waiting, never the ledger.
    fn clause(self) -> (&'static str, rusqlite::types::Value) {
        match self {
            RunFilter::Task(id) => ("e.task_id = ?1", id.into()),
            RunFilter::Session(s) => ("e.session = ?1", s.to_owned().into()),
            RunFilter::Since(ms) => ("e.created_at >= ?1", ms.into()),
            RunFilter::Pending => (
                "e.state = 'pending' AND ?1 IS NULL",
                rusqlite::types::Value::Null,
            ),
        }
    }

    /// The `ORDER BY` of [`run_requests`] for this filter: time, then id. Only the window orders by
    /// plain `e.created_at`, which `idx_exec_requests_created` gives; the others order by
    /// `+e.created_at`, the same order but one no index gives, so each sorts the rows its own index
    /// found. By plain `e.created_at` the pending read walked the whole window index instead, to skip
    /// sorting a handful of rows.
    fn order(self) -> &'static str {
        match self {
            RunFilter::Since(_) => "e.created_at, e.id",
            _ => "+e.created_at, e.id",
        }
    }
}

#[cfg(test)]
shapes! {
    /// A [`RunFilter`] with its data dropped: one per variant, so a test can take one read of each.
    RunFilterShape { Task, Session, Since, Pending }
}

#[cfg(test)]
impl RunFilter<'_> {
    /// Its shape: the one match a new variant must pass, with no `_` arm. Map a new variant to a
    /// new shape, never an existing one, or [`RunFilter::every`] silently skips it.
    pub(crate) const fn shape(self) -> RunFilterShape {
        match self {
            Self::Task(_) => RunFilterShape::Task,
            Self::Session(_) => RunFilterShape::Session,
            Self::Since(_) => RunFilterShape::Since,
            Self::Pending => RunFilterShape::Pending,
        }
    }
}

#[cfg(test)]
impl RunFilterShape {
    /// One filter of this shape. Its statement ([`run_requests_sql`]) depends only on the shape,
    /// never the data: [`RunFilter::clause`] and [`RunFilter::order`] branch on the variant alone.
    /// A variant whose text came to depend on its data would need a sample per branch.
    pub(crate) fn sample(self) -> RunFilter<'static> {
        match self {
            Self::Task => RunFilter::Task(1),
            Self::Session => RunFilter::Session("s"),
            Self::Since => RunFilter::Since(0),
            Self::Pending => RunFilter::Pending,
        }
    }
}

#[cfg(test)]
impl RunFilter<'static> {
    /// One filter of every shape, in [`RunFilterShape::ALL`]'s order.
    pub(crate) fn every() -> Vec<Self> {
        RunFilterShape::ALL.iter().map(|s| s.sample()).collect()
    }
}

/// The statement [`run_requests`] runs for `filter`.
pub(crate) fn run_requests_sql(filter: RunFilter<'_>) -> String {
    format!(
        "SELECT e.id, e.session, e.agent_type, i.uid, e.state, e.created_at, e.started_at, e.ended_at
           FROM exec_requests e LEFT JOIN items i ON i.id = e.task_id
          WHERE {clause} ORDER BY {order}",
        clause = filter.clause().0,
        order = filter.order()
    )
}

/// Run requests, oldest first.
///
/// # Errors
/// A database error.
pub fn run_requests(conn: &Connection, filter: RunFilter<'_>) -> Result<Vec<RunRequestSpan>> {
    let bound = filter.clause().1;
    let sql = run_requests_sql(filter);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt
        .query_map([bound], |r| {
            Ok(RunRequestSpan {
                id: r.get(0)?,
                session: r.get(1)?,
                agent_type: r.get(2)?,
                task: r.get(3)?,
                state: r.get(4)?,
                created_ms: r.get(5)?,
                started_ms: r.get(6)?,
                ended_ms: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// One agent's trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentTrace {
    /// Its session.
    pub session: String,
    /// The subagent; `None` for the main agent.
    pub agent_id: Option<String>,
    /// Its type.
    pub agent_type: Option<String>,
    /// First activity.
    pub start_ms: i64,
    /// Last activity.
    pub end_ms: i64,
    /// Whether the harness reported it ended.
    pub ended: bool,
    /// Its model requests.
    pub turns: Vec<Record>,
    /// Their tokens.
    pub tokens: Tokens,
    /// Its tool calls, with their processes.
    pub tools: Vec<ToolNode>,
    /// Operator prompts it was given.
    pub prompts: u32,
    /// Its wall time, split.
    pub breakdown: Breakdown,
}

/// Agent keys as the JSON array of `[session, agent_id]` pairs the per-agent reads below take.
fn pairs_json<'a>(keys: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    serde_json::Value::Array(
        keys.into_iter()
            .map(|(s, a)| serde_json::json!([s, a]))
            .collect(),
    )
    .to_string()
}

/// The types of the subagents named by `?1` (a JSON array of `[session, agent_id]` pairs): a
/// primary-key search per pair, so the read grows with the agents asked about, never with the
/// registry. It read every row of the activity table once, the type of every subagent ever seen,
/// for a trace or report that names a window's few. `CROSS JOIN` keeps the pairs the outer
/// loop.
pub(crate) const AGENT_TYPES_SQL: &str = "SELECT a.session, a.agent_id, a.agent_type
       FROM json_each(?1) k CROSS JOIN claude_subagent_activity a
         ON a.session = k.value ->> 0 AND a.agent_id = k.value ->> 1
      WHERE a.agent_type IS NOT NULL";

/// The type jkb heard from the attest hook (`claude_subagent_activity`) of each subagent that
/// speaks in `records`, by agent. A subagent it never heard has none.
///
/// # Errors
/// A database error.
pub fn known_agent_types(
    conn: &Connection,
    records: &[Record],
) -> Result<HashMap<AgentKey, String>> {
    let keys: std::collections::BTreeSet<(String, String)> = records
        .iter()
        .filter_map(agent_of)
        .filter_map(|(s, a)| Some((s, a?)))
        .collect();
    let rows = conn
        .prepare_cached(AGENT_TYPES_SQL)?
        .query_map(
            [pairs_json(
                keys.iter().map(|(s, a)| (s.as_str(), a.as_str())),
            )],
            |r| {
                Ok((
                    (r.get::<_, String>(0)?, Some(r.get::<_, String>(1)?)),
                    r.get::<_, String>(2)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(rows)
}

/// The tasks bound to the subagents named by `?1` (a JSON array of `[session, agent_id]` pairs), by
/// uid: a primary-key search of `agent_bindings` per pair. It joined every binding ever made, the
/// whole registry, for the few agents a report or the running-agents view names. `CROSS JOIN` keeps
/// the pairs the outer loop.
pub(crate) const BOUND_TASKS_SQL: &str = "SELECT b.session, b.agent_id, i.uid
       FROM json_each(?1) k CROSS JOIN agent_bindings b
         ON b.session = k.value ->> 0 AND b.agent_id = k.value ->> 1
       JOIN items i ON i.id = b.item_id";

/// The task each of `keys` (session, subagent) is bound to, by uid; a subagent bound to none is
/// absent.
///
/// # Errors
/// A database error.
pub fn bound_tasks<'a>(
    conn: &Connection,
    keys: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<HashMap<(String, String), String>> {
    let rows = conn
        .prepare_cached(BOUND_TASKS_SQL)?
        .query_map([pairs_json(keys)], |r| {
            Ok(((r.get(0)?, r.get(1)?), r.get(2)?))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(rows)
}

/// The key a feed record belongs to, if it is an agent's.
fn agent_of(r: &Record) -> Option<AgentKey> {
    match r.body {
        Body::Turn(_) | Body::Tool(_) | Body::Prompt(_) | Body::Agent(_) => {
            Some((r.common.session.clone()?, r.common.agent_id.clone()))
        }
        _ => None,
    }
}

/// What [`agents`] reads besides the records.
pub struct AgentInputs<'a> {
    /// Processes by tool.
    pub attributed: &'a Attributed,
    /// Run requests, for the operator-wait category.
    pub runs: &'a [RunRequestSpan],
    /// Agent types jkb's tables know.
    pub types: &'a HashMap<AgentKey, String>,
    /// Now.
    pub now: i64,
}

/// Every agent `keep` accepts, from `records`, with activity outside `window` (when given) dropped.
#[must_use]
#[allow(clippy::too_many_lines)] // one pass per agent: its records, its spans, its partition
pub fn agents(
    records: &[Record],
    inputs: &AgentInputs<'_>,
    keep: &dyn Fn(&AgentKey) -> bool,
    window: Option<(i64, i64)>,
) -> Vec<AgentTrace> {
    let inside =
        |r: &Record| window.is_none_or(|(s, e)| r.common.start_ms <= e && r.end_or_start() >= s);
    let mut by: BTreeMap<AgentKey, Vec<&Record>> = BTreeMap::new();
    for r in records {
        if let Some(k) = agent_of(r) {
            if keep(&k) && inside(r) {
                by.entry(k).or_default().push(r);
            }
        }
    }
    let mut out = Vec::new();
    for (key, rs) in by {
        let mut a = AgentTrace {
            session: key.0.clone(),
            agent_id: key.1.clone(),
            agent_type: inputs.types.get(&key).cloned(),
            start_ms: i64::MAX,
            end_ms: i64::MIN,
            ended: false,
            turns: Vec::new(),
            tokens: Tokens::default(),
            tools: Vec::new(),
            prompts: 0,
            breakdown: Breakdown::default(),
        };
        let mut spans: Vec<(Category, i64, i64)> = Vec::new();
        let mut prompts: Vec<i64> = Vec::new();
        for r in &rs {
            a.start_ms = a.start_ms.min(r.common.start_ms);
            a.end_ms = a.end_ms.max(r.end_or_start());
            match &r.body {
                Body::Turn(t) => {
                    a.tokens.add(t);
                    spans.push((Category::Model, r.common.start_ms, r.end_or_start()));
                    a.turns.push((*r).clone());
                }
                Body::Tool(_) => {
                    spans.push((Category::ToolOther, r.common.start_ms, r.end_or_start()));
                    let procs = inputs
                        .attributed
                        .by_tool
                        .get(&r.common.id)
                        .cloned()
                        .unwrap_or_default();
                    for p in &procs {
                        spans.push((
                            Category::BuildTest,
                            p.record.common.start_ms,
                            p.record.end_or_start(),
                        ));
                    }
                    a.tools.push(ToolNode {
                        record: (*r).clone(),
                        procs,
                    });
                }
                Body::Prompt(_) => {
                    a.prompts += 1;
                    prompts.push(r.common.start_ms);
                }
                Body::Agent(run) => {
                    a.ended = true;
                    if let Some(t) = &run.agent_type {
                        a.agent_type = Some(t.clone());
                    }
                }
                _ => {}
            }
        }
        if let Some((s, e)) = window {
            a.start_ms = a.start_ms.max(s);
            a.end_ms = a.end_ms.min(e).max(a.start_ms);
        }
        for run in inputs.runs {
            let mine = run.session == a.session
                && match (&a.agent_id, &run.agent_type) {
                    (None, None) => true,
                    (Some(_), Some(t)) => a.agent_type.as_deref() == Some(t.as_str()),
                    _ => false,
                }
                && run.created_ms >= a.start_ms
                && run.created_ms <= a.end_ms;
            if mine {
                let until = run.started_ms.or(run.ended_ms).unwrap_or(inputs.now);
                spans.push((Category::OperatorRunWait, run.created_ms, until));
            }
        }
        if a.agent_id.is_none() {
            // From the last turn's end before a prompt to that prompt: the operator's turn.
            let mut ends: Vec<i64> = a.turns.iter().map(Record::end_or_start).collect();
            ends.sort_unstable();
            let mut prev = i64::MIN;
            for p in &prompts {
                if let Some(e) = ends.iter().rev().find(|e| **e <= *p && **e >= prev) {
                    spans.push((Category::AwaitingUser, *e, *p));
                }
                prev = *p;
            }
        }
        a.turns.sort_by_key(|r| r.common.start_ms);
        a.tools.sort_by_key(|t| t.record.common.start_ms);
        a.breakdown = partition(a.start_ms, a.end_ms, &spans);
        out.push(a);
    }
    out
}

/// A workflow phase a task was in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseSpan {
    /// The phase.
    pub phase: String,
    /// When it entered it.
    pub start_ms: i64,
    /// When it left; `None` for the phase it is in.
    pub end_ms: Option<i64>,
}

/// A trace: one task's or one session's agents, run requests and processes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    /// The task's uid, or the session's id.
    pub subject: String,
    /// The task's title.
    pub title: Option<String>,
    /// The task's workflow phases (empty for a session).
    pub phases: Vec<PhaseSpan>,
    /// The agents.
    pub agents: Vec<AgentTrace>,
    /// The run requests, each with the processes it ran.
    pub run_requests: Vec<(RunRequestSpan, Vec<ProcNode>)>,
    /// Processes of these sessions no tool call or run request could be found for.
    pub unattributed: Vec<ProcNode>,
    /// Spool lines that could not be read.
    pub skipped: u64,
}

fn phases_of(conn: &Connection, uid: &str) -> Result<(Vec<PhaseSpan>, i64, Option<i64>)> {
    let mut events = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = timeline::task(conn, uid, after.as_deref())?;
        events.extend(page.events);
        match page.next {
            Some(n) if events.len() < 20 * timeline::PAGE_CAP => after = Some(n),
            _ => {
                let first = events.first().map_or(i64::MAX, |e| e.at_ms);
                let landed = page.landing.at_ms;
                let mut phases: Vec<PhaseSpan> = Vec::new();
                for e in events.iter().filter(|e| {
                    e.source == timeline::Source::Workflow
                        && !e.refused
                        && e.from.is_some()
                        && e.to.is_some()
                        && e.from != e.to
                }) {
                    if let Some(last) = phases.last_mut() {
                        last.end_ms = Some(e.at_ms);
                    }
                    phases.push(PhaseSpan {
                        phase: e.to.clone().unwrap_or_default(),
                        start_ms: e.at_ms,
                        end_ms: None,
                    });
                }
                return Ok((phases, first, landed));
            }
        }
    }
}

fn attach_runs(
    runs: Vec<RunRequestSpan>,
    attributed: &mut Attributed,
) -> Vec<(RunRequestSpan, Vec<ProcNode>)> {
    runs.into_iter()
        .map(|r| {
            let procs = attributed.by_exec.remove(&r.id).unwrap_or_default();
            (r, procs)
        })
        .collect()
}

/// A task's trace: its phases, the agents that spoke for it (a main agent's activity clipped to the
/// task's lifetime, a bound subagent's whole), their tool calls and processes, and its run requests.
///
/// # Errors
/// [`crate::Error::Types`] not-found for no such task; a database error.
pub fn task_trace(
    conn: &Connection,
    records: &[Record],
    skipped: u64,
    reference: &str,
    now: i64,
) -> Result<Trace> {
    let id = crate::task::resolve_ref(conn, reference)?.ok_or_else(|| {
        crate::Error::Types(jkb_types::Error::NotFound(format!("no task {reference}")))
    })?;
    let meta = item::get(conn, id)?.ok_or_else(|| {
        crate::Error::Types(jkb_types::Error::NotFound(format!("no task {reference}")))
    })?;
    let (phases, first, landed) = phases_of(conn, &meta.uid)?;
    let speakers = timeline::task_agents(conn, &meta.uid)?;
    let runs = run_requests(conn, RunFilter::Task(id.get()))?;
    let types = known_agent_types(conn, records)?;
    let mut attributed = attribute(records);
    let window_end = landed.unwrap_or(now);
    let inputs = AgentInputs {
        attributed: &attributed,
        runs: &runs,
        types: &types,
        now,
    };
    let subagents: Vec<&AgentKey> = speakers.iter().filter(|k| k.1.is_some()).collect();
    let mains: Vec<&AgentKey> = speakers.iter().filter(|k| k.1.is_none()).collect();
    let mut agents_out = agents(records, &inputs, &|k| subagents.contains(&k), None);
    agents_out.extend(agents(
        records,
        &inputs,
        &|k| mains.contains(&k),
        Some((first.min(window_end), window_end)),
    ));
    agents_out.sort_by_key(|a| (a.start_ms, a.session.clone(), a.agent_id.clone()));
    let sessions: std::collections::BTreeSet<&str> =
        speakers.iter().map(|k| k.0.as_str()).collect();
    let unattributed = attributed
        .unattributed
        .iter()
        .filter(|p| {
            p.record
                .common
                .session
                .as_deref()
                .is_some_and(|s| sessions.contains(s))
                && p.record.common.start_ms <= window_end
                && p.record.end_or_start() >= first
        })
        .cloned()
        .collect();
    let run_requests = attach_runs(runs, &mut attributed);
    Ok(Trace {
        subject: meta.uid.clone(),
        title: Some(item::title_of(&meta)),
        phases,
        agents: agents_out,
        run_requests,
        unattributed,
        skipped,
    })
}

/// A session's trace: every agent of it, its run requests and its processes.
///
/// # Errors
/// A database error.
pub fn session_trace(
    conn: &Connection,
    records: &[Record],
    skipped: u64,
    session: &str,
    now: i64,
) -> Result<Trace> {
    let runs = run_requests(conn, RunFilter::Session(session))?;
    let types = known_agent_types(conn, records)?;
    let mut attributed = attribute(records);
    let inputs = AgentInputs {
        attributed: &attributed,
        runs: &runs,
        types: &types,
        now,
    };
    let agents_out = agents(records, &inputs, &|k| k.0 == session, None);
    let unattributed = attributed
        .unattributed
        .iter()
        .filter(|p| p.record.common.session.as_deref() == Some(session))
        .cloned()
        .collect();
    let run_requests = attach_runs(runs, &mut attributed);
    Ok(Trace {
        subject: session.to_owned(),
        title: None,
        phases: Vec::new(),
        agents: agents_out,
        run_requests,
        unattributed,
        skipped,
    })
}
