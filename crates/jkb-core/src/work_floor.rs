//! The Work floor: one live read of what is happening now, lane by lane (the Sessions tab design,
//! "The Work floor").
//!
//! A **lane** is a repository and a staging branch: the open tasks whose work lands there, each in
//! one of the floor's stages (still in design, waiting to be built, being built, in review, ready to
//! land, landing), with who is on each card and whether they are moving. What landed or was
//! cancelled on a lane in the last 24 hours is a **count**, never rows: finished work is history,
//! read only when the operator opens it. The open tasks a session holds with no land target are its
//! repository's "not on a branch yet"; the ones it held earlier and let go unfinished are
//! "released without finishing". A staging branch git last said shares no history with trunk
//! ([`crate::branch_history`], recorded by the CLI's staging listing, since the daemon runs no git)
//! is never a lane: its open tasks are named under the repository's retired branches.
//!
//! **One verdict per worker, from four signals** ([`verdict`]): an agent's recorded end (A), a live
//! harness ticket (B), its transcript's growth (C, sampled as size and modification time only, never
//! content, by the sessions registry's pulse), and the claim (D). Status alone says which column a
//! card is in; these say whether anyone is moving it.
//!
//! **Cheap to re-read.** [`floor`] answers [`FloorAnswer::Unchanged`] when the caller's `since_seq`
//! is the current [`seq`]: two indexed `max()` lookups (the changelog's and the pulse table's
//! newest row) plus the live tickets and a time bucket the caller already holds, so a quiet floor
//! polled by every window costs almost nothing. The full read is a fixed number of statements over
//! the open tasks with a land target, a claim or a bound agent, never over finished work.
//!
//! Placed at the exec level: it reads the landings queued and running (`exec_requests`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use jkb_types::{ItemId, TaskStatus};

use crate::claude_session as sessions; // harness-leak: the sessions registry, named once here
use crate::location::{FACET_BRANCH, FACET_REPO};
use crate::notify::NotifState;
use crate::timeline::{self, LiveAgent};
use crate::work_state::{self, WorkState};
use crate::workflow::store as wf;
use crate::{branch_history, item, tag, transition, Result};

/// How recently a transcript must have grown for its agent to read as working (rule 3): 90 s. A model
/// turn with no tool call writes its transcript as it streams, so this covers the long thinking a
/// live ticket (rule 2) misses, and it is six of the sampler's 15 s periods, so one lost sample does
/// not flip it.
pub const WORKING_WITHIN_MS: i64 = 90 * 1000;

/// How long a quiet agent with a claim may go before it reads as "stuck?" (rule 6): 30 minutes, the
/// timeline's own stalled rule.
pub const STUCK_AFTER_MS: i64 = 30 * 60 * 1000;

/// The window of the "N landed in 24 h" count.
pub const LANDED_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

/// The most landed titles a lane carries for its count's hover.
pub const MAX_LANDED_TITLES: usize = 20;

/// How long an answer stays current with no write: the time part of [`seq`]. Liveness is judged
/// against the clock (90 s, 30 min), so an answer must not be kept for ever by a quiet store.
pub const SEQ_BUCKET_MS: i64 = 15 * 1000;

/// The most repositories a read may name.
pub const MAX_REPOS: usize = 64;

/// Where a card is on its lane, left to right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Its design is still being written or waits for approval.
    Design,
    /// Designed, and nobody has started it.
    Waiting,
    /// Someone is building it.
    Building,
    /// Built, and being reviewed.
    Review,
    /// Reviewed: it may land.
    Ready,
    /// Its landing is queued or running.
    Landing,
}

impl Stage {
    /// Its wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Design => "design",
            Self::Waiting => "waiting",
            Self::Building => "building",
            Self::Review => "review",
            Self::Ready => "ready",
            Self::Landing => "landing",
        }
    }
}

/// Whether a worker is moving its card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// In a tool call, or its transcript grew within [`WORKING_WITHIN_MS`].
    Working,
    /// Its session is waiting on the operator (a permission prompt, or a question).
    WaitingOnYou,
    /// Quiet for [`WORKING_WITHIN_MS`] to [`STUCK_AFTER_MS`].
    Quiet,
    /// Quiet for over [`STUCK_AFTER_MS`] with a claim held: shown as "stuck?", never judged.
    Stuck,
    /// Its recorded end: it is not working, whatever its transcript does.
    Stopped,
    /// No agent on it, and its claim is held by a session that has ended.
    Abandoned,
    /// No agent on it, and its claim is held by a live session.
    HeldIdle,
}

/// Which signal a verdict rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// A live harness ticket (B).
    ToolCall,
    /// The transcript's growth (C).
    Transcript,
    /// What the records hold: a recorded end, a recorded step, the notification state (A).
    Steps,
    /// The claim alone (D).
    Claim,
}

/// The claim on a card, as the verdict reads it (D).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimSignal {
    /// Nobody holds it.
    None,
    /// A live (or not proved ended) session holds it.
    Live,
    /// A session proved ended holds it.
    Ended,
}

/// What is known of one agent on a card, for [`verdict`]. `None` agent: the card has a claim and no
/// agent at all (rule 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent observations, each one signal of the verdict
pub struct Signals {
    /// An agent is on it: a running or ended subagent bound to it, a session launched for it, a run.
    pub agent: bool,
    /// A: its recorded end, at or after its newest activity.
    pub ended: bool,
    /// B: a harness ticket of it is live now.
    pub in_tool_call: bool,
    /// C: when its transcript last grew (Unix ms), when a sampler reported it; `None` when none did.
    pub grew_at_ms: Option<i64>,
    /// Its session is waiting on the operator.
    pub waiting_on_operator: bool,
    /// When the records last saw it at work (Unix ms): the fallback for C.
    pub last_active_ms: Option<i64>,
    /// D.
    pub claim: ClaimSignal,
}

/// The verdict on one worker, first match wins (the design's precedence):
///
/// 1. A says ended → [`Verdict::Stopped`]. An ended agent never reads as working, whatever its
///    transcript does: a transcript can be appended after the stop.
/// 2. B → [`Verdict::Working`] (in a tool call).
/// 3. C grew within [`WORKING_WITHIN_MS`] → [`Verdict::Working`] (writing or thinking).
/// 4. The session waits on the operator → [`Verdict::WaitingOnYou`].
/// 5. Quiet up to [`STUCK_AFTER_MS`] → [`Verdict::Quiet`].
/// 6. Quiet longer, with a claim held → [`Verdict::Stuck`] (without one, [`Verdict::Quiet`]).
/// 7. No agent at all: a claim held by an ended session → [`Verdict::Abandoned`]; by a live one →
///    [`Verdict::HeldIdle`]; no claim → `None`, no worker drawn.
///
/// With no transcript reading (no sampler running, an older jkb), rules 3, 5 and 6 read
/// [`Signals::last_active_ms`] instead, and the basis says [`Basis::Steps`]. Pure.
#[must_use]
pub fn verdict(s: &Signals, now_ms: i64) -> Option<(Verdict, Basis)> {
    if !s.agent {
        return match s.claim {
            ClaimSignal::Ended => Some((Verdict::Abandoned, Basis::Claim)),
            ClaimSignal::Live => Some((Verdict::HeldIdle, Basis::Claim)),
            ClaimSignal::None => None,
        };
    }
    if s.ended {
        return Some((Verdict::Stopped, Basis::Steps));
    }
    if s.in_tool_call {
        return Some((Verdict::Working, Basis::ToolCall));
    }
    let (last, basis) = match s.grew_at_ms {
        Some(at) => (Some(at), Basis::Transcript),
        None => (s.last_active_ms, Basis::Steps),
    };
    let quiet_for = last.map(|at| now_ms.saturating_sub(at));
    if quiet_for.is_some_and(|q| q < WORKING_WITHIN_MS) {
        return Some((Verdict::Working, basis));
    }
    if s.waiting_on_operator {
        return Some((Verdict::WaitingOnYou, Basis::Steps));
    }
    match quiet_for {
        Some(q) if q >= STUCK_AFTER_MS && s.claim != ClaimSignal::None => {
            Some((Verdict::Stuck, basis))
        }
        // Never seen at work at all, with a claim: as long as it can be.
        None if s.claim != ClaimSignal::None => Some((Verdict::Stuck, basis)),
        _ => Some((Verdict::Quiet, basis)),
    }
}

/// Why a card is on a session's floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhyHere {
    /// The session holds its claim.
    Held,
    /// One of the session's agents is bound to it.
    Bound,
    /// The session was launched for it, or for its plan.
    Launched,
}

/// One worker on a card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloorWorker {
    /// Its session.
    pub session: String,
    /// What that session is called.
    pub session_name: String,
    /// The subagent, or `None` for the session's main agent (or a claim with no agent).
    pub agent_id: Option<String>,
    /// Its type.
    pub agent_type: Option<String>,
    /// Its role.
    pub role: Option<String>,
    /// Whether it is moving the card.
    pub verdict: Verdict,
    /// Which signal says so.
    pub basis: Basis,
    /// Since when (Unix ms) the verdict's evidence dates: its last activity, its end, its claim.
    pub since_ms: Option<i64>,
}

/// One task on the floor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its stage.
    pub stage: Stage,
    /// When it entered its phase, or its status moved (Unix ms), when recorded.
    pub stage_since_ms: Option<i64>,
    /// Why it is on the asking session's floor; `None` on the overall floor.
    pub why_here: Option<WhyHere>,
    /// Its group: its swarm lead's uid, else its branch, else its own uid.
    pub group: String,
    /// Its work branch (`branch=`), when it records one.
    pub branch: Option<String>,
    /// Its status, as stored.
    pub status: String,
    /// Its claim's owner id, when it is claimed: what `task.release` names to free it.
    #[serde(default)]
    pub claimant: Option<String>,
    /// Who is on it.
    pub workers: Vec<FloorWorker>,
}

/// A lane's stages, left to right.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stages {
    /// Still in design.
    pub design: Vec<Card>,
    /// Waiting to be built.
    pub waiting: Vec<Card>,
    /// Being built.
    pub building: Vec<Card>,
    /// In review.
    pub review: Vec<Card>,
    /// Ready to land.
    pub ready: Vec<Card>,
    /// Landing.
    pub landing: Vec<Card>,
}

impl Stages {
    fn push(&mut self, card: Card) {
        match card.stage {
            Stage::Design => self.design.push(card),
            Stage::Waiting => self.waiting.push(card),
            Stage::Building => self.building.push(card),
            Stage::Review => self.review.push(card),
            Stage::Ready => self.ready.push(card),
            Stage::Landing => self.landing.push(card),
        }
    }

    fn is_empty(&self) -> bool {
        self.design.is_empty()
            && self.waiting.is_empty()
            && self.building.is_empty()
            && self.review.is_empty()
            && self.ready.is_empty()
            && self.landing.is_empty()
    }
}

/// A lane: one repository's staging branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneRef {
    /// The repository key.
    pub repo: String,
    /// The branch.
    pub branch: String,
}

/// A finished task named for a count's hover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finished {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
}

/// One lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lane {
    /// The repository key.
    pub repo: String,
    /// The staging branch.
    pub branch: String,
    /// The staging branch this lane's own branch lands on, when a task records its branch as this
    /// lane's and a land target of another: the only order between lanes, stated.
    pub onto_lane: Option<LaneRef>,
    /// Its open cards, by stage.
    pub stages: Stages,
    /// How many of its tasks landed in the last 24 hours.
    pub landed_24h: usize,
    /// How many were cancelled in the last 24 hours.
    pub cancelled_24h: usize,
    /// The landed ones, newest first, at most [`MAX_LANDED_TITLES`]: the count's hover.
    pub landed_recent: Vec<Finished>,
    /// The sessions on its cards, each once.
    pub sessions: Vec<String>,
    /// Its newest activity (Unix ms), for ordering lanes.
    pub newest_ms: Option<i64>,
    /// What CI has said of its landings ([`crate::staging::ci_state`]); `None` with none recorded.
    pub ci: Option<LaneCi>,
}

/// A lane's CI, in brief: how many landings it has had, the newest CI verified, and whether it is red.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneCi {
    /// Its landings.
    pub landings: u32,
    /// The newest landing CI has verified green, numbered from 1.
    pub verified_through: Option<u32>,
    /// When it is red: the failing jobs (or red runs) on the landing that broke it.
    pub red: Option<Vec<String>>,
}

/// What landed onto one branch in the last 24 hours: every destination of the repository, a lane's or
/// not, so the app can name what reached the repository's trunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandedOnto {
    /// The branch landed onto.
    pub onto: String,
    /// How many tasks landed onto it.
    pub count: usize,
    /// The newest of them, at most [`MAX_LANDED_TITLES`].
    pub recent: Vec<Finished>,
}

/// A staging branch open tasks still land on that shares no history with trunk, as git last said
/// ([`crate::branch_history`]): retired, never a live lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredLane {
    /// The staging branch.
    pub branch: String,
    /// When the read that found it unrelated ran (Unix ms).
    pub read_at_ms: i64,
    /// The open tasks still landing on it, by uid.
    pub open: Vec<Finished>,
}

/// One repository's floor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoFloor {
    /// The repository key; empty for tasks that record none.
    pub repo: String,
    /// Its lanes, the newest activity first.
    pub lanes: Vec<Lane>,
    /// Its staging branches that share no history with trunk, by name: what still lands on each,
    /// never drawn as a lane.
    pub retired: Vec<RetiredLane>,
    /// What landed in the last 24 hours, by destination, every destination of the repository.
    pub landed_onto: Vec<LandedOnto>,
    /// Open tasks held (or bound, or launched for) with no land target recorded yet.
    pub unbranched: Vec<Card>,
    /// Open tasks the asking session's agents worked earlier and let go unfinished: no claim of the
    /// session's now, and none of its agents running on them. Empty on the overall floor.
    pub released: Vec<Card>,
}

/// The floor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Floor {
    /// What to send back as `since_seq` ([`seq`]).
    pub seq: String,
    /// When it was judged (Unix ms).
    pub now_ms: i64,
    /// Each repository, by key.
    pub repos: Vec<RepoFloor>,
}

/// `work.floor`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FloorAnswer {
    /// The floor.
    Floor(Box<Floor>),
    /// Nothing changed since `since_seq`.
    Unchanged {
        /// The sequence it is still at.
        unchanged: String,
    },
}

/// What a read asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloorAsk {
    /// Only these repositories' lanes; every one when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Only this session's work, each card saying why it is here; every session's when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The `seq` of the caller's last answer: [`FloorAnswer::Unchanged`] when it is still current.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<String>,
}

/// The pulse table, the sessions extension's (`V2__transcript_pulse.sql`).
const PULSE_MAX_SQL: &str = "SELECT max(rowid) FROM session_transcript_pulse";

/// The floor's sequence at `now_ms` with `live` tickets: the changelog's newest row (every audited
/// write: claims, statuses, tags, land targets), the pulse table's newest write (transcript growth),
/// the live tickets (an agent entering or leaving a tool call), and a [`SEQ_BUCKET_MS`] bucket of the
/// clock (the 90 s and 30 min thresholds). The two reads are `max()` over a rowid, which `SQLite`
/// answers from the b-tree's last page.
///
/// # Errors
/// A database error.
pub fn seq(conn: &Connection, live: &[LiveAgent], now_ms: i64) -> Result<String> {
    let changelog: Option<i64> = conn
        .prepare_cached("SELECT max(id) FROM changelog")?
        .query_row([], |r| r.get(0))?;
    let pulse: Option<i64> = match conn.prepare_cached(PULSE_MAX_SQL) {
        Ok(mut stmt) => stmt.query_row([], |r| r.get(0))?,
        // A store without the sessions extension has no pulses.
        Err(_) => None,
    };
    let mut tickets: Vec<String> = live
        .iter()
        .map(|a| format!("{}/{}", a.session, a.agent_id.as_deref().unwrap_or("")))
        .collect();
    tickets.sort_unstable();
    tickets.dedup();
    let digest = blake3::hash(tickets.join("\n").as_bytes()).to_hex();
    Ok(format!(
        "c{}.p{}.t{}.b{}",
        changelog.unwrap_or(0),
        pulse.unwrap_or(0),
        &digest[..12],
        now_ms.div_euclid(SEQ_BUCKET_MS)
    ))
}

/// `work.floor`: the floor `ask` names at `now_ms`, with `live` the harness tickets live now (a
/// daemon's; empty for an in-process caller), or [`FloorAnswer::Unchanged`] when `ask.since_seq` is
/// still current — in which case nothing past [`seq`] is read.
///
/// # Errors
/// [`crate::Error::Types`] for a malformed session id or more than [`MAX_REPOS`] repositories; a
/// database error.
pub fn floor(
    conn: &crate::Conn<'_>,
    ask: &FloorAsk,
    live: &[LiveAgent],
    now_ms: i64,
) -> Result<FloorAnswer> {
    if ask.repos.len() > MAX_REPOS {
        return Err(invalid(format!("at most {MAX_REPOS} repositories a floor")));
    }
    if let Some(s) = &ask.session {
        if !jkb_types::is_session_id(s) {
            return Err(invalid(format!("`{s}` is not a session id")));
        }
    }
    let seq = seq(conn, live, now_ms)?;
    if ask.since_seq.as_deref() == Some(seq.as_str()) {
        return Ok(FloorAnswer::Unchanged { unchanged: seq });
    }
    let mut built = build(conn, ask, live, now_ms)?;
    built.seq = seq;
    Ok(FloorAnswer::Floor(Box::new(built)))
}

fn invalid(why: impl Into<String>) -> crate::Error {
    crate::Error::Types(jkb_types::Error::Validation(why.into()))
}

/// The statuses a task is open at.
fn open_statuses() -> Vec<&'static str> {
    TaskStatus::ALL
        .iter()
        .filter(|s| !s.is_terminal())
        .map(|s| s.as_str())
        .collect()
}

/// A subagent's recorded activity and its latest end.
#[derive(Debug, Clone, Copy)]
struct AgentSeen {
    last_active: i64,
    last_seen: i64,
    ended_at: Option<i64>,
}

impl AgentSeen {
    fn ended(self) -> bool {
        self.ended_at.is_some_and(|e| e >= self.last_active)
    }
}

/// The bindings of `ids`: (session, agent id, task).
fn bindings_of(conn: &Connection, ids: &[ItemId]) -> Result<Vec<(String, String, ItemId)>> {
    conn.prepare_cached(
        "SELECT session, agent_id, item_id FROM agent_bindings \
          WHERE item_id IN (SELECT value FROM json_each(?1)) ORDER BY session, agent_id",
    )?
    .query_map([crate::sql::json_ids(ids.iter().map(|i| i.get()))], |r| {
        Ok((r.get(0)?, r.get(1)?, ItemId::new(r.get(2)?)))
    })?
    .collect::<rusqlite::Result<Vec<_>>>()
    .map_err(Into::into)
}

/// Every subagent's activity and latest end, by (session, agent id): one grouped read.
const AGENT_SEEN_SQL: &str = concat!(
    "SELECT a.session, a.agent_id, a.last_active, a.last_seen, ",
    "(SELECT max(e.ended_at) FROM claude_subagent_ends e ", // harness-leak: the sessions table of ends
    "  WHERE e.session = a.session AND e.agent_id = a.agent_id) ",
    "FROM claude_subagent_activity a ", // harness-leak: the sessions table of subagent activity
    "WHERE a.session IN (SELECT value FROM json_each(?1))"
);

fn agents_seen(
    conn: &Connection,
    sessions_asked: &BTreeSet<String>,
) -> Result<HashMap<(String, String), AgentSeen>> {
    if sessions_asked.is_empty() {
        return Ok(HashMap::new());
    }
    let list = serde_json::to_string(&sessions_asked.iter().collect::<Vec<_>>())
        .map_err(|e| invalid(format!("session ids do not serialize: {e}")))?;
    conn.prepare_cached(AGENT_SEEN_SQL)?
        .query_map([list], |r| {
            Ok((
                (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                AgentSeen {
                    last_active: r.get(2)?,
                    last_seen: r.get(3)?,
                    ended_at: r.get(4)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()
        .map_err(Into::into)
}

/// Each sampled transcript's newest growth, by (session, agent id or ""), for `sessions_asked`. A
/// store without the table (an older schema) has none.
fn pulses(
    conn: &Connection,
    sessions_asked: &BTreeSet<String>,
) -> Result<HashMap<(String, String), i64>> {
    if sessions_asked.is_empty() {
        return Ok(HashMap::new());
    }
    let list = serde_json::to_string(&sessions_asked.iter().collect::<Vec<_>>())
        .map_err(|e| invalid(format!("session ids do not serialize: {e}")))?;
    let Ok(mut stmt) = conn.prepare_cached(
        "SELECT session, agent_id, grew_at_ms FROM session_transcript_pulse \
          WHERE session IN (SELECT value FROM json_each(?1)) AND grew_at_ms IS NOT NULL",
    ) else {
        return Ok(HashMap::new());
    };
    let out = stmt
        .query_map([list], |r| {
            Ok((
                (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(out)
}

/// The landings queued or running, as their `land` objects ([`landings`]). It searches
/// `idx_exec_requests_land_state` (exec migration V4), whose predicate `kind = 'land'` it repeats,
/// once for each state.
pub(crate) const LANDINGS_SQL: &str = "SELECT land FROM exec_requests WHERE kind = 'land' \
       AND state IN ('pending', 'running') AND land IS NOT NULL";

/// The tasks of the landings queued or running, by uid: their landing's repository, branch and
/// target.
fn landings(conn: &Connection) -> Result<HashMap<String, (String, String)>> {
    let rows: Vec<String> = conn
        .prepare_cached(LANDINGS_SQL)?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = HashMap::new();
    for raw in rows {
        // A landing this binary cannot read names no task: its cards stay where their phase puts them.
        let Ok(l) = serde_json::from_str::<jkb_types::exec::land::Landing>(&raw) else {
            continue;
        };
        for t in &l.tasks {
            out.insert(t.uid.clone(), (l.repo.clone(), l.onto.clone()));
        }
    }
    Ok(out)
}

/// What finished on each lane in the last [`LANDED_WINDOW_MS`]: a walk of the transition log from its
/// newest row back to the window's start (the rowid order is the time order), so it reads the window
/// alone. A task counts once, by its newest move in the window, and only while it is still finished.
fn finished_recently(conn: &Connection, now_ms: i64) -> Result<Vec<(ItemId, &'static str, i64)>> {
    let cutoff = now_ms.saturating_sub(LANDED_WINDOW_MS);
    let mut stmt = conn
        .prepare_cached("SELECT at, item_id, to_status FROM task_transitions ORDER BY id DESC")?;
    let mut rows = stmt.query([])?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let at: String = r.get(0)?;
        let Some(at_ms) = crate::trace::spool::iso_ms(&at) else {
            continue;
        };
        if at_ms < cutoff {
            break;
        }
        let id = ItemId::new(r.get(1)?);
        if !seen.insert(id) {
            continue;
        }
        let to: String = r.get(2)?;
        let end = match to.as_str() {
            "done" => "landed",
            "cancelled" => "cancelled",
            _ => continue,
        };
        out.push((id, end, at_ms));
    }
    Ok(out)
}

/// The card's stage from its status and phase, a landing, and whether anyone is on it.
///
/// A status ahead of its recorded phase wins ([`timeline::record_lag`]'s rule, and further:
/// a legacy task at `in_progress` whose phase was never moved past design is being built, not
/// designed). `in_progress` and a claim read as being built; an unclaimed task past design waits.
fn stage_of(status: &str, phase: Option<&str>, landing: bool, someone: bool) -> Stage {
    if landing {
        return Stage::Landing;
    }
    if phase == Some("landable") {
        return Stage::Ready;
    }
    if status == "needs_review" || matches!(phase, Some("review" | "systemic_review")) {
        return Stage::Review;
    }
    match phase {
        Some("design" | "design_review") if status == "in_progress" => Stage::Building,
        Some("design" | "design_review") => Stage::Design,
        _ if someone || status == "in_progress" => Stage::Building,
        _ => Stage::Waiting,
    }
}

/// The asking session's relation to a card.
fn why_here(
    asked: &str,
    claim_sessions: &[String],
    running_agents: &[&FloorWorker],
    bound_sessions: &BTreeSet<&str>,
) -> Option<WhyHere> {
    if claim_sessions.iter().any(|s| s == asked) {
        return Some(WhyHere::Held);
    }
    let mine = running_agents.iter().filter(|w| w.session == asked);
    let mut launched = false;
    for w in mine {
        if w.agent_id.is_some() && bound_sessions.contains(asked) {
            return Some(WhyHere::Bound);
        }
        launched = true;
    }
    launched.then_some(WhyHere::Launched)
}

#[allow(clippy::too_many_lines)] // one read per source, then the assembly, in order
fn build(conn: &crate::Conn<'_>, ask: &FloorAsk, live: &[LiveAgent], now_ms: i64) -> Result<Floor> {
    // The open tasks: a search of `idx_items_kind_status` per open status.
    let statuses = serde_json::to_string(&open_statuses())
        .map_err(|e| invalid(format!("statuses do not serialize: {e}")))?;
    let open: Vec<(ItemId, String, Option<String>, Option<i64>)> = conn
        .prepare_cached(&format!(
            "SELECT id, status, claimant_id, {at} FROM items \
              WHERE kind = 'task' AND status IN (SELECT value FROM json_each(?1))",
            at = timeline::ms("claimed_at")
        ))?
        .query_map([statuses], |r| {
            Ok((ItemId::new(r.get(0)?), r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let open_ids: Vec<ItemId> = open.iter().map(|o| o.0).collect();
    let targets = transition::land_target_many(conn, &open_ids)?;
    let bindings = bindings_of(conn, &open_ids)?;
    let bound_ids: BTreeSet<ItemId> = bindings.iter().map(|b| b.2).collect();
    let kept: Vec<&(ItemId, String, Option<String>, Option<i64>)> = open
        .iter()
        .filter(|(id, _, claimant, _)| {
            targets.contains_key(id) || claimant.is_some() || bound_ids.contains(id)
        })
        .collect();
    let kept_ids: Vec<ItemId> = kept.iter().map(|k| k.0).collect();
    let kept_set: BTreeSet<ItemId> = kept_ids.iter().copied().collect();
    let metas = item::get_many(conn, &kept_ids)?;
    let tags = tag::applications_for(conn, &kept_ids)?;
    let currents = wf::current_many(conn, &kept_ids)?;
    let states = work_state::for_tasks(conn, &kept_set, live)?;
    let landing_of = landings(conn)?;

    // Every session named by a claim, a binding or a worker, for the per-session reads.
    let mut involved: BTreeSet<String> = bindings.iter().map(|b| b.0.clone()).collect();
    let claim_sessions: HashMap<ItemId, Vec<String>> = {
        let read = timeline::Bindings::read(conn)?;
        kept.iter()
            .filter_map(|(id, _, claimant, _)| {
                claimant
                    .as_deref()
                    .map(|c| (*id, read.claimant_sessions(c)))
            })
            .collect()
    };
    for s in claim_sessions.values().flatten() {
        involved.insert(s.clone());
    }
    for st in states.values() {
        if let WorkState::Active { who } = st {
            for w in who {
                involved.insert(w.session.clone());
            }
        }
    }
    if let Some(s) = &ask.session {
        involved.insert(s.clone());
    }
    let seen = agents_seen(conn, &involved)?;
    let pulse = pulses(conn, &involved)?;
    let mut waiting: HashMap<String, bool> = HashMap::new();
    let mut ended_session: HashMap<String, bool> = HashMap::new();
    let mut names: HashMap<String, String> = HashMap::new();
    for s in &involved {
        let n = crate::notify::session_state(conn, s)?;
        waiting.insert(s.clone(), n != NotifState::Absent);
        ended_session.insert(
            s.clone(),
            sessions::state(conn, s)? == sessions::SessionState::Ended,
        );
        let got = sessions::names::get(conn, s)?;
        let short: String = s.chars().take(8).collect();
        names.insert(
            s.clone(),
            got.operator
                .or(got.claude_title) // harness-leak: the registry's title field, read by name
                .unwrap_or_else(|| format!("session {short}")),
        );
    }
    let types: HashMap<(String, String), Option<String>> = {
        let mut out = HashMap::new();
        for s in &involved {
            for (agent, act) in sessions::subagent_activity(conn, s)? {
                out.insert((s.clone(), agent), act.agent_type);
            }
        }
        out
    };

    let mut repos: BTreeMap<String, RepoFloor> = BTreeMap::new();
    let mut lanes: BTreeMap<(String, String), Lane> = BTreeMap::new();
    // A work branch → the land target its tasks record: which lane lands on which.
    let mut branch_onto: BTreeMap<(String, String), String> = BTreeMap::new();
    let repo_of = |id: ItemId| -> String {
        tags.get(&id)
            .and_then(|t| t.iter().find(|(f, _)| f == FACET_REPO))
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let facet = |id: ItemId, name: &str| -> Option<String> {
        tags.get(&id)
            .and_then(|t| t.iter().find(|(f, _)| f == name))
            .map(|(_, v)| v.clone())
    };

    for (id, status, claimant, claimed_ms) in kept.iter().map(|k| (k.0, &k.1, &k.2, k.3)) {
        let Some(meta) = metas.get(&id) else { continue };
        let repo = repo_of(id);
        if !ask.repos.is_empty() && !ask.repos.contains(&repo) {
            continue;
        }
        let phase = currents
            .get(&id)
            .and_then(|c| c.as_ref().ok())
            .map(|c| c.phase.as_str().to_owned());
        let history = currents
            .get(&id)
            .and_then(|c| c.as_ref().ok())
            .map(|c| c.history.as_slice())
            .unwrap_or_default();
        let target = targets.get(&id).cloned();
        let branch = facet(id, FACET_BRANCH);
        let lead = facet(id, timeline::FACET_SWARM_LEAD);
        let claim_of = claim_sessions.get(&id).cloned().unwrap_or_default();
        let claim = match claimant {
            None => ClaimSignal::None,
            Some(_) if claim_of.iter().any(|s| ended_session.get(s) == Some(&true)) => {
                ClaimSignal::Ended
            }
            Some(_) => ClaimSignal::Live,
        };

        // The workers: those on it now, then its bound agents that have stopped, then the claim.
        let mut workers: Vec<FloorWorker> = Vec::new();
        if let Some(WorkState::Active { who }) = states.get(&id) {
            for w in who {
                let key = (w.session.clone(), w.agent_id.clone().unwrap_or_default());
                let seen_of = w
                    .agent_id
                    .as_ref()
                    .and_then(|a| seen.get(&(w.session.clone(), a.clone())));
                let ended = match &w.agent_id {
                    Some(_) => seen_of.is_some_and(|s| s.ended()),
                    None => ended_session.get(&w.session) == Some(&true),
                };
                let last_active = seen_of
                    .map(|s| s.last_active.max(s.last_seen))
                    .or(w.since_ms);
                let signals = Signals {
                    agent: true,
                    ended,
                    in_tool_call: w.in_tool_call,
                    grew_at_ms: pulse.get(&key).copied(),
                    waiting_on_operator: waiting.get(&w.session) == Some(&true),
                    last_active_ms: last_active,
                    claim,
                };
                if let Some((v, basis)) = verdict(&signals, now_ms) {
                    workers.push(FloorWorker {
                        session: w.session.clone(),
                        session_name: w.session_name.clone(),
                        agent_id: w.agent_id.clone(),
                        agent_type: w.agent_type.clone(),
                        role: w.role.clone(),
                        verdict: v,
                        basis,
                        since_ms: if basis == Basis::Transcript {
                            signals.grew_at_ms
                        } else {
                            last_active
                        },
                    });
                }
            }
        }
        for (session, agent, task) in &bindings {
            if *task != id
                || workers
                    .iter()
                    .any(|w| &w.session == session && w.agent_id.as_ref() == Some(agent))
            {
                continue;
            }
            let Some(s) = seen.get(&(session.clone(), agent.clone())) else {
                continue;
            };
            // A bound agent that has not stopped and is not on it now was read as not running by the
            // work state (its session ended): it has stopped too.
            let stopped = s.ended() || ended_session.get(session) == Some(&true);
            if !stopped {
                continue;
            }
            workers.push(FloorWorker {
                session: session.clone(),
                session_name: names.get(session).cloned().unwrap_or_default(),
                agent_id: Some(agent.clone()),
                agent_type: types
                    .get(&(session.clone(), agent.clone()))
                    .cloned()
                    .flatten(),
                role: None,
                verdict: Verdict::Stopped,
                basis: Basis::Steps,
                since_ms: s.ended_at.or(Some(s.last_seen)),
            });
        }
        let anyone_moving = workers.iter().any(|w| w.verdict != Verdict::Stopped);
        if !anyone_moving {
            let signals = Signals {
                agent: false,
                ended: false,
                in_tool_call: false,
                grew_at_ms: None,
                waiting_on_operator: false,
                last_active_ms: None,
                claim,
            };
            if let Some((v, basis)) = verdict(&signals, now_ms) {
                let session = claim_of.first().cloned().unwrap_or_default();
                workers.push(FloorWorker {
                    session_name: names
                        .get(&session)
                        .cloned()
                        .unwrap_or_else(|| claimant.clone().unwrap_or_default()),
                    session,
                    agent_id: None,
                    agent_type: None,
                    role: None,
                    verdict: v,
                    basis,
                    since_ms: claimed_ms,
                });
            }
        }

        let landing = landing_of.contains_key(&meta.uid);
        let someone = claimant.is_some() || anyone_moving;
        let stage = stage_of(status, phase.as_deref(), landing, someone);
        let lag = timeline::record_lag(Some(status), phase.as_deref());
        let stage_since_ms = if lag.is_some() {
            None
        } else {
            phase.as_deref().and_then(|p| entered_phase(history, p))
        }
        .or(claimed_ms);

        // On a session's floor, only what it holds, is bound to, or was launched for.
        let why = match &ask.session {
            None => None,
            Some(asked) => {
                let running: Vec<&FloorWorker> = workers
                    .iter()
                    .filter(|w| {
                        !matches!(
                            w.verdict,
                            Verdict::Stopped | Verdict::Abandoned | Verdict::HeldIdle
                        )
                    })
                    .collect();
                let bound_sessions: BTreeSet<&str> = bindings
                    .iter()
                    .filter(|b| b.2 == id)
                    .map(|b| b.0.as_str())
                    .collect();
                match why_here(asked, &claim_of, &running, &bound_sessions) {
                    Some(w) => Some(w),
                    None if bound_sessions.contains(asked.as_str()) => {
                        // Its agents worked it and let it go: released, not on its lanes.
                        let card = Card {
                            uid: meta.uid.clone(),
                            title: item::title_of(meta),
                            stage,
                            stage_since_ms,
                            why_here: None,
                            group: group_key(&meta.uid, lead.as_deref(), branch.as_deref()),
                            branch: branch.clone(),
                            status: status.clone(),
                            claimant: claimant.clone(),
                            workers,
                        };
                        repos
                            .entry(repo.clone())
                            .or_insert_with(|| empty_repo(&repo))
                            .released
                            .push(card);
                        continue;
                    }
                    None => continue,
                }
            }
        };
        let card = Card {
            uid: meta.uid.clone(),
            title: item::title_of(meta),
            stage,
            stage_since_ms,
            why_here: why,
            group: group_key(&meta.uid, lead.as_deref(), branch.as_deref()),
            branch: branch.clone(),
            status: status.clone(),
            claimant: claimant.clone(),
            workers,
        };
        let floor = repos
            .entry(repo.clone())
            .or_insert_with(|| empty_repo(&repo));
        match target {
            None => floor.unbranched.push(card),
            Some(onto) => {
                if let Some(b) = &branch {
                    if b != &onto {
                        branch_onto
                            .entry((repo.clone(), b.clone()))
                            .or_insert_with(|| onto.clone());
                    }
                }
                let lane = lanes
                    .entry((repo.clone(), onto.clone()))
                    .or_insert_with(|| empty_lane(&repo, &onto));
                let newest = card
                    .workers
                    .iter()
                    .filter_map(|w| w.since_ms)
                    .chain(card.stage_since_ms)
                    .max();
                lane.newest_ms = lane.newest_ms.max(newest);
                for w in &card.workers {
                    if !w.session.is_empty() && !lane.sessions.contains(&w.session) {
                        lane.sessions.push(w.session.clone());
                    }
                }
                lane.stages.push(card);
            }
        }
    }

    // What finished in the last day, counted on the lanes it landed on. Only lanes already on the
    // floor are counted: a lane with nothing open is history, which the operator opens on demand.
    let recent = finished_recently(conn, now_ms)?;
    let mut landed_onto: BTreeMap<String, BTreeMap<String, LandedOnto>> = BTreeMap::new();
    let recent_ids: Vec<ItemId> = recent.iter().map(|r| r.0).collect();
    let recent_targets = transition::land_target_many(conn, &recent_ids)?;
    let recent_tags = tag::applications_for(conn, &recent_ids)?;
    let recent_metas = item::get_many(conn, &recent_ids)?;
    for (id, end, _) in &recent {
        let Some(onto) = recent_targets.get(id) else {
            continue;
        };
        let repo = recent_tags
            .get(id)
            .and_then(|t| t.iter().find(|(f, _)| f == FACET_REPO))
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        let Some(meta) = recent_metas.get(id) else {
            continue;
        };
        if !TaskStatus::is_terminal_str(meta.status.as_deref()) {
            continue;
        }
        if *end == "landed" {
            let to = landed_onto
                .entry(repo.clone())
                .or_default()
                .entry(onto.clone())
                .or_insert_with(|| LandedOnto {
                    onto: onto.clone(),
                    count: 0,
                    recent: Vec::new(),
                });
            to.count += 1;
            if to.recent.len() < MAX_LANDED_TITLES {
                to.recent.push(Finished {
                    uid: meta.uid.clone(),
                    title: item::title_of(meta),
                });
            }
        }
        let Some(lane) = lanes.get_mut(&(repo, onto.clone())) else {
            continue;
        };
        if *end == "landed" {
            lane.landed_24h += 1;
            if lane.landed_recent.len() < MAX_LANDED_TITLES {
                lane.landed_recent.push(Finished {
                    uid: meta.uid.clone(),
                    title: item::title_of(meta),
                });
            }
        } else {
            lane.cancelled_24h += 1;
        }
    }

    // A branch git last said shares no history with trunk is retired, whatever is still open on
    // it: the cards are named under the repository's retired branches, never drawn as a lane.
    let unrelated = branch_history::unrelated(conn)?;
    for ((repo, branch), mut lane) in lanes {
        if lane.stages.is_empty() {
            continue;
        }
        if let Some(read_at_ms) = unrelated.get(&(repo.clone(), branch.clone())) {
            let mut open: Vec<Finished> = [
                lane.stages.design,
                lane.stages.waiting,
                lane.stages.building,
                lane.stages.review,
                lane.stages.ready,
                lane.stages.landing,
            ]
            .into_iter()
            .flatten()
            .map(|c| Finished {
                uid: c.uid,
                title: c.title,
            })
            .collect();
            open.sort_by(|a, b| a.uid.cmp(&b.uid));
            repos
                .entry(repo.clone())
                .or_insert_with(|| empty_repo(&repo))
                .retired
                .push(RetiredLane {
                    branch,
                    read_at_ms: *read_at_ms,
                    open,
                });
            continue;
        }
        if !repo.is_empty() {
            lane.ci = lane_ci(conn, &repo, &branch)?;
        }
        lane.onto_lane = branch_onto
            .get(&(repo.clone(), branch.clone()))
            .map(|onto| LaneRef {
                repo: repo.clone(),
                branch: onto.clone(),
            });
        for s in [
            &mut lane.stages.design,
            &mut lane.stages.waiting,
            &mut lane.stages.building,
            &mut lane.stages.review,
            &mut lane.stages.ready,
            &mut lane.stages.landing,
        ] {
            s.sort_by(|a, b| (&a.group, &a.uid).cmp(&(&b.group, &b.uid)));
        }
        repos
            .entry(repo.clone())
            .or_insert_with(|| empty_repo(&repo))
            .lanes
            .push(lane);
    }
    for (repo, by_onto) in landed_onto {
        if let Some(r) = repos.get_mut(&repo) {
            r.landed_onto = by_onto.into_values().collect();
        }
    }
    let mut out: Vec<RepoFloor> = repos
        .into_values()
        .filter(|r| {
            !(r.lanes.is_empty()
                && r.retired.is_empty()
                && r.unbranched.is_empty()
                && r.released.is_empty())
        })
        .collect();
    for r in &mut out {
        r.retired.sort_by(|a, b| a.branch.cmp(&b.branch));
        r.lanes.sort_by(|a, b| {
            b.newest_ms
                .cmp(&a.newest_ms)
                .then_with(|| a.branch.cmp(&b.branch))
        });
    }
    Ok(Floor {
        seq: String::new(),
        now_ms,
        repos: out,
    })
}

/// A lane's CI in brief, from the staging CI ledger; `None` when nothing has landed on it.
fn lane_ci(conn: &Connection, repo: &str, branch: &str) -> Result<Option<LaneCi>> {
    let state = crate::staging::ci_state(conn, repo, branch)?;
    if state.landings.is_empty() {
        return Ok(None);
    }
    Ok(Some(LaneCi {
        landings: u32::try_from(state.landings.len()).unwrap_or(u32::MAX),
        verified_through: state.verified_through,
        red: state.red.map(|r| {
            r.failing
                .iter()
                .map(|c| c.report.command.clone())
                .chain(r.failed_runs)
                .collect()
        }),
    }))
}

fn empty_repo(repo: &str) -> RepoFloor {
    RepoFloor {
        repo: repo.to_owned(),
        lanes: Vec::new(),
        retired: Vec::new(),
        landed_onto: Vec::new(),
        unbranched: Vec::new(),
        released: Vec::new(),
    }
}

fn empty_lane(repo: &str, branch: &str) -> Lane {
    Lane {
        repo: repo.to_owned(),
        branch: branch.to_owned(),
        onto_lane: None,
        stages: Stages::default(),
        landed_24h: 0,
        cancelled_24h: 0,
        landed_recent: Vec::new(),
        sessions: Vec::new(),
        newest_ms: None,
        ci: None,
    }
}

/// A card's group: its swarm lead, else its branch, else itself (the summary's rule).
fn group_key(uid: &str, lead: Option<&str>, branch: Option<&str>) -> String {
    lead.or(branch).unwrap_or(uid).to_owned()
}

/// When a task entered `phase`, from its workflow history (oldest first): the newest row into it from
/// another phase.
fn entered_phase(history: &[wf::WorkflowRow], phase: &str) -> Option<i64> {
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

#[cfg(test)]
mod tests;
