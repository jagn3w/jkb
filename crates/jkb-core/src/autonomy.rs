//! A session's "work autonomously" toggle, and the reminders jkb hands it (the Sessions design,
//! "jkb nudges an idle session through the run-request inbox").
//!
//! **The toggle is the operator's alone** ([`set`]): one row of `claude_session_autonomy` per session
//! switched on, changelogged, and deleted when it is switched off. The permission is checked here, in
//! the callee, as [`crate::claude_session::strategy::set`] checks its own: no session can switch itself, or another
//! session, to autonomous.
//!
//! **A nudge is made by the forwarder's sweep**, never by a timer: [`crate::exec_delivery::due`] calls
//! [`evaluate`] first, for the sessions switched on that have a live inbox in the sweeping forwarder's
//! boot. For each, [`facts`] reads what jkb knows of the session, [`decide`] (a pure function) says
//! whether to nudge now, and a nudge is one `autonomy_nudges` row and one `exec_delivery` row of kind
//! `autonomy_nudge`, made in the sweep's transaction. It then goes out on the session's socket like a
//! run request's result, and never through the hook ([`crate::exec_delivery::take_for_hook`] does not
//! take one), so it can never land inside the operator's next prompt.
//!
//! **A session is idle** when no turn is open, it is not waiting at a permission prompt, no subagent
//! is running, no run request or chain it filed is running, no request it filed has waited on the
//! operator's Run for less than [`PENDING_BLOCKS_MS`], nothing else is on its way to it, and it has
//! been quiet for the toggle's idle time. Claims do not count as busy: a claim nobody works is the
//! case a nudge exists for, and the nudge lists them.
//!
//! **The nudge carries no authority.** Its text ([`nudge_text`]) says it is jkb's reminder, not the
//! operator's request, and that it grants nothing; every title in it is
//! [`crate::exec_delivery::defuse`]d, and its header ([`crate::exec_delivery::frame_nudge`]) is not
//! the operator request's.

use std::collections::BTreeMap;

use jkb_types::{is_session_id, Error as TypeError};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::changelog::{self, Entity, Op};
pub use crate::claude_session::autonomy_view::{HistoryEntry, Settings, Watch};
use crate::exec::{self, chain};
use crate::exec_delivery::{self, Ref};
use crate::notify::{self, NotifState};
use crate::roles::Role;
use crate::timeline::{self, EndedFrom, SessionHint};
use crate::workflow::store::{self as wf, Actor};
use crate::{item, query, Error, Result, WriteMeta};

/// A session's "work autonomously" toggle (V059), keyed by the row's `id`: the operator's choice,
/// undone like any other — switched on (an insert), its settings changed (an update), or switched
/// off (a delete).
pub static CLAUDE_SESSION_AUTONOMY_SPEC: changelog::EntitySpec = changelog::EntitySpec {
    table: "claude_session_autonomy",
    insert_inverse: changelog::InsertInverse::DeleteRow,
    inverses: &[
        (Op::Update, changelog::Inverse::Columns),
        (Op::Delete, changelog::Inverse::ReinsertRow),
    ],
    selection: changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`CLAUDE_SESSION_AUTONOMY_SPEC`]'s entity.
pub const CLAUDE_SESSION_AUTONOMY: Entity = Entity::new(&CLAUDE_SESSION_AUTONOMY_SPEC);

const MINUTE_MS: i64 = 60 * 1000;
const DAY_MS: i64 = 24 * 60 * MINUTE_MS;

/// The least time between two nudges to one session: 30 minutes.
pub const MIN_GAP_MS: i64 = 30 * MINUTE_MS;
/// The longest the gap grows to while the frontier stays the same: 240 minutes.
pub const MAX_GAP_MS: i64 = 240 * MINUTE_MS;
/// The most nudges one session gets in any 24 hours.
pub const MAX_PER_DAY: usize = 24;
/// How long after it was made a nudge may still be handed over: 10 minutes.
pub const NUDGE_TTL_MS: i64 = 10 * MINUTE_MS;
/// How long a run request waiting on the operator's Run holds nudges back, from its filing: 60
/// minutes. Past that the nudge names it as waiting on the operator, so the session can queue
/// unrelated work.
pub const PENDING_BLOCKS_MS: i64 = 60 * MINUTE_MS;
/// The idle time a toggle gets when none is given: 15 minutes.
pub const IDLE_AFTER_DEFAULT_MS: i64 = 15 * MINUTE_MS;
/// The shortest idle time the operator may set: 5 minutes.
pub const IDLE_AFTER_MIN_MS: i64 = 5 * MINUTE_MS;
/// The longest: 240 minutes.
pub const IDLE_AFTER_MAX_MS: i64 = 240 * MINUTE_MS;
/// The most ready tasks one frontier read counts.
pub const FRONTIER_CAP: usize = 500;
/// The most nudges kept per session.
pub const KEEP_PER_SESSION: i64 = 200;
/// The most ready tasks a nudge names by title.
pub const NAMED_TASKS: usize = 5;

/// A session's toggle, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Toggle {
    /// What it was set to.
    pub settings: Settings,
    /// When it was switched on (Unix ms): the toggle's epoch.
    pub since: i64,
    /// Who switched it on.
    pub set_by: String,
}

fn invalid(why: impl Into<String>) -> Error {
    Error::Types(TypeError::Validation(why.into()))
}

/// A repo key a nudge can name in its reads: a short word of `[A-Za-z0-9._-]`.
fn check_repo(repo: &str) -> Result<()> {
    if repo.is_empty()
        || repo.len() > 128
        || !repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(invalid(format!(
            "{repo:?} is not a repo key (letters, digits, `.`, `_` and `-`)"
        )));
    }
    Ok(())
}

/// `session`'s toggle, or `None` while it is off.
///
/// # Errors
/// A database error.
pub fn get(conn: &Connection, session: &str) -> Result<Option<Toggle>> {
    Ok(row_of(conn, session)?.map(|(_, t)| t))
}

/// `session`'s toggle row: its id and what it holds.
fn row_of(conn: &Connection, session: &str) -> Result<Option<(i64, Toggle)>> {
    Ok(conn
        .prepare_cached(
            "SELECT id, repo, idle_after_ms, since, set_by FROM claude_session_autonomy \
             WHERE session = ?1",
        )?
        .query_row([session], |r| {
            Ok((
                r.get(0)?,
                Toggle {
                    settings: Settings {
                        repo: r.get(1)?,
                        idle_after_ms: r.get(2)?,
                    },
                    since: r.get(3)?,
                    set_by: r.get(4)?,
                },
            ))
        })
        .optional()?)
}

/// The repo a toggle defaults to: the one the session's tasks record (the `session.summary` rule),
/// or `None` when they record none, or more than one.
///
/// # Errors
/// A validation error for a malformed session id; a database error.
pub fn default_repo(conn: &crate::Conn<'_>, session: &str) -> Result<Option<String>> {
    Ok(card(conn, session, 0)?.and_then(|c| c.repo))
}

/// The operator switches `session` on with `settings`, or off with `None`, at `now`. Switching on a
/// session already on changes its settings and keeps its epoch. Returns the toggle now.
///
/// # Errors
/// [`Error::Types`] for a caller without the operator's role, a malformed session id, a repo that is
/// not a repo key or an idle time out of range; a database error.
pub fn set(
    conn: &Connection,
    meta: &WriteMeta,
    actor: &Actor,
    session: &str,
    settings: Option<Settings>,
    now: i64,
) -> Result<Option<Toggle>> {
    if !actor.roles.contains(&Role::Operator) {
        return Err(invalid(
            "only the operator switches a session to work autonomously — a session switching \
             itself, or another, on is what the toggle being the operator's prevents",
        ));
    }
    if !is_session_id(session) {
        return Err(invalid(format!("{session:?} is not a session id")));
    }
    if let Some(s) = &settings {
        check_repo(&s.repo)?;
        if !(IDLE_AFTER_MIN_MS..=IDLE_AFTER_MAX_MS).contains(&s.idle_after_ms) {
            return Err(invalid(format!(
                "an idle time of {} minutes is not {} to {} minutes",
                s.idle_after_ms / MINUTE_MS,
                IDLE_AFTER_MIN_MS / MINUTE_MS,
                IDLE_AFTER_MAX_MS / MINUTE_MS
            )));
        }
    }
    let before = row_of(conn, session)?;
    let facts = |s: &Settings| crate::workflow::notice::AutonomyFacts {
        repo: s.repo.clone(),
        idle_after_ms: s.idle_after_ms,
    };
    crate::workflow::notice::post(
        conn,
        meta,
        now,
        &actor.principal,
        &crate::workflow::notice::Change::SessionAutonomy {
            session: session.to_owned(),
            old: before.as_ref().map(|(_, t)| facts(&t.settings)),
            new: settings.as_ref().map(facts),
        },
    )?;
    let row = |t: &Toggle| {
        json!({
            "session": session,
            "repo": t.settings.repo,
            "idle_after_ms": t.settings.idle_after_ms,
            "since": t.since,
            "set_by": t.set_by,
        })
    };
    match (settings, before) {
        (None, None) => Ok(None),
        (None, Some((id, was))) => {
            conn.prepare_cached("DELETE FROM claude_session_autonomy WHERE id = ?1")?
                .execute([id])?;
            let mut snapshot = row(&was);
            snapshot["id"] = json!(id);
            changelog::append(
                conn,
                meta,
                Op::Delete,
                CLAUDE_SESSION_AUTONOMY,
                &id.to_string(),
                Some(&snapshot),
                None,
            )?;
            Ok(None)
        }
        (Some(settings), before) => {
            let toggle = Toggle {
                since: before.as_ref().map_or(now, |(_, t)| t.since),
                set_by: actor.principal.clone(),
                settings,
            };
            let id: i64 = conn
                .prepare_cached(
                    "INSERT INTO claude_session_autonomy \
                         (session, repo, idle_after_ms, since, set_by) \
                     VALUES (?1, ?2, ?3, ?4, ?5) \
                     ON CONFLICT(session) DO UPDATE SET repo = excluded.repo, \
                         idle_after_ms = excluded.idle_after_ms, set_by = excluded.set_by \
                     RETURNING id",
                )?
                .query_row(
                    params![
                        session,
                        toggle.settings.repo,
                        toggle.settings.idle_after_ms,
                        toggle.since,
                        toggle.set_by
                    ],
                    |r| r.get(0),
                )?;
            let was = before.map(|(_, t)| row(&t));
            changelog::upsert(
                conn,
                meta,
                CLAUDE_SESSION_AUTONOMY,
                &id.to_string(),
                was.as_ref(),
                Some(&row(&toggle)),
            )?;
            Ok(Some(toggle))
        }
    }
}

/// A ready task, as a nudge names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyTask {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its workflow phase, or `unknown` when its strategy cannot be read.
    pub phase: String,
}

/// The ready frontier of the toggle's repo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frontier {
    /// Its tasks, by id, at most [`FRONTIER_CAP`].
    pub ready: Vec<ReadyTask>,
    /// How many are at each phase, in the phases' order.
    pub counts: Vec<(String, usize)>,
    /// blake3 over the sorted ready uids: what tells one frontier from another.
    pub fingerprint: String,
}

/// A run request waiting on the operator's Run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// Its wire id (`exec-<n>`, `exec-chain-<n>`).
    pub id: String,
    /// When it was filed (Unix ms).
    pub filed_at: i64,
}

/// A claim the session holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldTask {
    /// The task's uid.
    pub uid: String,
    /// Its workflow phase, when known.
    pub phase: Option<String>,
}

/// What jkb knows of a session that decides whether it is idle ([`facts`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // independent observations, each its own busy fact
pub struct IdleFacts {
    /// A process of it is live.
    pub running: bool,
    /// A live process of it has an inbox jkb can post to.
    pub inbox: bool,
    /// Its main agent took a prompt it has not ended.
    pub turn_open: bool,
    /// When its main agent last took a prompt (Unix ms).
    pub prompt_at: Option<i64>,
    /// It is waiting at a permission prompt.
    pub awaiting_tool: bool,
    /// Its running subagents, by id.
    pub running_subagents: Vec<String>,
    /// Its subagents unheard for `timeline::SUBAGENT_QUIET_AFTER_MS`, read as ended.
    pub quiet_subagents: Vec<String>,
    /// Its running run requests (`exec-<n>`), landings among them.
    pub running_requests: Vec<String>,
    /// Its running chains (`exec-chain-<n>`).
    pub running_chains: Vec<String>,
    /// Its run requests and chains waiting on the operator's Run.
    pub pending: Vec<Pending>,
    /// Results and operator requests on their way to it (wire ids).
    pub undelivered: Vec<String>,
    /// The claims it holds.
    pub claims: Vec<HeldTask>,
    /// The newest moment anything of it was in flight — a subagent, a run, a delivery — not counting
    /// its turns (Unix ms): what resets the nudges' backoff.
    pub active_at: Option<i64>,
    /// When it went quiet (Unix ms): the latest of its last turn's end, its newest subagent's end or
    /// last word, its newest run's end, its newest delivery, and the toggle's epoch.
    pub idle_since: i64,
    /// The toggle's repo's ready frontier.
    pub frontier: Frontier,
}

/// A nudge already made, as [`decide`] reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastNudge {
    /// When it was made (Unix ms).
    pub created_at: i64,
    /// The frontier it was made on.
    pub fingerprint: String,
}

/// What [`decide`] says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    /// Nudge it now.
    Nudge,
    /// Not now: maybe at `until` (Unix ms), or once what `why` names changes.
    Wait {
        /// When the rule holding it back lapses, when one does by time alone.
        until: Option<i64>,
        /// Why, in plain words.
        why: String,
    },
    /// Not while things stand as they are.
    Skip {
        /// Why, in plain words.
        why: String,
    },
}

impl Decision {
    /// Why it is not a nudge, if it is not.
    #[must_use]
    pub fn why(&self) -> Option<&str> {
        match self {
            Self::Nudge => None,
            Self::Wait { why, .. } | Self::Skip { why } => Some(why),
        }
    }
}

fn minutes(ms: i64) -> i64 {
    ms.max(0) / MINUTE_MS
}

fn wait(until: Option<i64>, why: impl Into<String>) -> Decision {
    Decision::Wait {
        until,
        why: why.into(),
    }
}

/// What holds a session back that is not time or the rate limit: the busy facts, in the order they
/// are named. `None` when nothing does.
fn busy(facts: &IdleFacts, now: i64) -> Option<Decision> {
    if !facts.running {
        return Some(Decision::Skip {
            why: "the session is not running".to_owned(),
        });
    }
    if !facts.inbox {
        return Some(Decision::Skip {
            why: "no inbox jkb can reach: host session".to_owned(),
        });
    }
    if facts.turn_open {
        return Some(wait(None, "turn in progress"));
    }
    if facts.awaiting_tool {
        return Some(wait(None, "waiting at a permission prompt"));
    }
    if let Some(a) = facts.running_subagents.first() {
        return Some(wait(None, format!("a subagent is running ({a})")));
    }
    if let Some(r) = facts.running_requests.first() {
        return Some(wait(None, format!("a run request is running ({r})")));
    }
    if let Some(c) = facts.running_chains.first() {
        return Some(wait(None, format!("a chain is running ({c})")));
    }
    if let Some(p) = facts
        .pending
        .iter()
        .filter(|p| now < p.filed_at.saturating_add(PENDING_BLOCKS_MS))
        .min_by_key(|p| p.filed_at)
    {
        return Some(wait(
            Some(p.filed_at.saturating_add(PENDING_BLOCKS_MS)),
            format!(
                "{} waits on your Run (pending {} minutes)",
                p.id,
                minutes(now - p.filed_at)
            ),
        ));
    }
    if let Some(d) = facts.undelivered.first() {
        return Some(wait(None, format!("{d} is on its way to the session")));
    }
    None
}

/// How many of `past` (newest first) repeat `fingerprint` with nothing in flight since: the streak
/// the gap doubles over.
fn streak<'a>(
    past: impl IntoIterator<Item = &'a PastNudge>,
    fingerprint: &str,
    active_at: Option<i64>,
) -> u32 {
    let mut n = 0;
    for p in past {
        if p.fingerprint != fingerprint || active_at.is_some_and(|a| a > p.created_at) {
            break;
        }
        n += 1;
    }
    n
}

/// The gap the next nudge waits after the last one: [`MIN_GAP_MS`], doubled for each repeat of an
/// unchanged frontier past the first, to at most [`MAX_GAP_MS`].
#[must_use]
pub fn gap(streak: u32) -> i64 {
    let doublings = streak.saturating_sub(1).min(8);
    MIN_GAP_MS.saturating_mul(1 << doublings).min(MAX_GAP_MS)
}

/// Whether to nudge a session whose `facts` these are, with `past` nudges (any order), under
/// `settings`, at `now`. Pure: the whole rule.
#[must_use]
pub fn decide(facts: &IdleFacts, past: &[PastNudge], settings: &Settings, now: i64) -> Decision {
    if let Some(d) = busy(facts, now) {
        return d;
    }
    if facts.frontier.ready.is_empty() {
        return Decision::Skip {
            why: format!("nothing ready in {}", settings.repo),
        };
    }
    let idle_for = now.saturating_sub(facts.idle_since);
    if idle_for < settings.idle_after_ms {
        return wait(
            Some(facts.idle_since.saturating_add(settings.idle_after_ms)),
            format!(
                "idle {} of {} minutes",
                minutes(idle_for),
                minutes(settings.idle_after_ms)
            ),
        );
    }
    let mut past: Vec<&PastNudge> = past.iter().collect();
    past.sort_by_key(|p| std::cmp::Reverse(p.created_at));
    let today: Vec<&&PastNudge> = past
        .iter()
        .filter(|p| p.created_at > now - DAY_MS)
        .collect();
    if today.len() >= MAX_PER_DAY {
        let until = today
            .get(MAX_PER_DAY - 1)
            .map(|p| p.created_at.saturating_add(DAY_MS));
        return wait(until, format!("{MAX_PER_DAY} nudges in the last 24 hours"));
    }
    if let Some(last) = past.first() {
        let same = streak(
            past.iter().copied(),
            &facts.frontier.fingerprint,
            facts.active_at,
        );
        let next = last.created_at.saturating_add(gap(same));
        if now < next {
            let why = if same > 0 {
                format!(
                    "same frontier: next nudge in {} minutes",
                    minutes(next - now)
                )
            } else {
                format!("nudged {} minutes ago", minutes(now - last.created_at))
            };
            return wait(Some(next), why);
        }
    }
    Decision::Nudge
}

/// The session's card as `session.summary` draws it, judged at `now`: the subagent and repo rules
/// are its, so the two cannot disagree. A validation error for a malformed session id.
fn card(conn: &crate::Conn<'_>, session: &str, now: i64) -> Result<Option<timeline::SessionCard>> {
    if !is_session_id(session) {
        return Err(invalid(format!("{session:?} is not a session id")));
    }
    Ok(timeline::summary_cards(
        conn,
        &[SessionHint {
            session: session.to_owned(),
            ..SessionHint::default()
        }],
        &[],
        now,
    )?
    .into_iter()
    .next())
}

fn query_ids(conn: &Connection, sql: &str, session: &str) -> Result<Vec<i64>> {
    conn.prepare_cached(sql)?
        .query_map([session], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()
        .map_err(Into::into)
}

/// The newest of several optional instants.
fn newest(values: impl IntoIterator<Item = Option<i64>>) -> Option<i64> {
    values.into_iter().flatten().max()
}

/// `session`'s frontier in `repo`: `kind:task is:ready tag:repo=<repo>`, at most [`FRONTIER_CAP`].
///
/// # Errors
/// A database error.
pub fn frontier(conn: &Connection, repo: &str) -> Result<Frontier> {
    let q = query::Query {
        kind: Some("task".to_owned()),
        ready: true,
        tags: vec![query::TagPred {
            facet: crate::location::FACET_REPO.to_owned(),
            op: query::CmpOp::Eq,
            value: repo.to_owned(),
        }],
        limit: Some(FRONTIER_CAP),
        ..query::Query::default()
    };
    let ids = q.evaluate(conn)?;
    let metas = item::get_many(conn, &ids)?;
    let phases = wf::current_many(conn, &ids)?;
    let mut ready = Vec::new();
    for id in &ids {
        let Some(meta) = metas.get(id) else { continue };
        let phase = match phases.get(id) {
            Some(Ok(c)) => c.phase.as_str().to_owned(),
            _ => "unknown".to_owned(),
        };
        ready.push(ReadyTask {
            uid: meta.uid.clone(),
            title: item::title_of(meta),
            phase,
        });
    }
    let order: Vec<&str> = <crate::workflow::Phase as jkb_fsm::State>::ALL
        .iter()
        .map(|p| p.as_str())
        .collect();
    let mut by_phase: BTreeMap<(usize, String), usize> = BTreeMap::new();
    for t in &ready {
        let rank = order
            .iter()
            .position(|p| *p == t.phase)
            .unwrap_or(order.len());
        *by_phase.entry((rank, t.phase.clone())).or_default() += 1;
    }
    let mut uids: Vec<&str> = ready.iter().map(|t| t.uid.as_str()).collect();
    uids.sort_unstable();
    let fingerprint = blake3::hash(uids.join("\n").as_bytes())
        .to_hex()
        .to_string();
    Ok(Frontier {
        counts: by_phase.into_iter().map(|((_, p), n)| (p, n)).collect(),
        ready,
        fingerprint,
    })
}

/// The frontiers one reading has read, by repo: a `session.summary` of several sessions switched on
/// for one repo reads its frontier once.
pub(crate) type Frontiers = BTreeMap<String, Frontier>;

/// What jkb knows of `session` at `now` that decides whether it is idle, its frontier read in the
/// toggle's repo (an empty frontier while it is off).
///
/// # Errors
/// A validation error for a malformed session id; a database error.
pub fn facts(conn: &crate::Conn<'_>, session: &str, now: i64) -> Result<IdleFacts> {
    let card = card(conn, session, now)?;
    let toggle = get(conn, session)?;
    facts_of(
        conn,
        session,
        toggle.as_ref(),
        card.as_ref(),
        &mut Frontiers::new(),
        now,
    )
}

/// The newest delivery to a session, and the newest that is not a nudge: through its requests, its
/// chains, and the rows addressed to it outright. The last arm reads `idx_exec_delivery_session`
/// (V064); before it, that arm scanned the whole ledger once per card switched on.
const DELIVERED_SQL: &str =
    "SELECT max(at), max(CASE WHEN kind <> 'autonomy_nudge' THEN at END) FROM ( \
         SELECT d.delivered_at AS at, d.kind AS kind FROM exec_delivery d \
           JOIN exec_requests r ON r.id = d.request_id WHERE r.session = ?1 \
         UNION ALL \
         SELECT d.delivered_at, d.kind FROM exec_delivery d \
           JOIN exec_chains c ON c.id = d.chain_id WHERE c.session = ?1 \
         UNION ALL \
         SELECT d.delivered_at, d.kind FROM exec_delivery d WHERE d.session = ?1)";

/// [`facts`] over a card already built (`session.summary`'s own, [`watch_with`]) and the toggle
/// already read, reading the toggle's frontier through `frontiers`.
#[allow(clippy::too_many_lines)] // one read per fact, each where it is named
fn facts_of(
    conn: &Connection,
    session: &str,
    toggle: Option<&Toggle>,
    card: Option<&timeline::SessionCard>,
    frontiers: &mut Frontiers,
    now: i64,
) -> Result<IdleFacts> {
    let (running, inbox) = reachable(conn, session)?;
    let (prompt_at, stop_at): (Option<i64>, Option<i64>) = conn
        .prepare_cached("SELECT prompt_at, stop_at FROM claude_session_turns WHERE session = ?1")?
        .query_row([session], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or((None, None));
    // An interrupted turn fires no `Stop`; the idle prompt after it closes it
    // ([`claude_session::turn_idle`]), so it does not read as open until the next prompt.
    let turn_open = match (prompt_at, stop_at) {
        (Some(p), Some(s)) => p > s,
        (Some(_), None) => true,
        _ => false,
    };
    let awaiting_tool = notify::session_state(conn, session)? == NotifState::AwaitingTool;

    let mut running_subagents = Vec::new();
    let mut quiet_subagents = Vec::new();
    let mut subagent_last: Option<i64> = None;
    let mut claims = Vec::new();
    if let Some(c) = card {
        for a in &c.agents {
            let Some(id) = &a.agent_id else { continue };
            match (a.ended_ms, a.ended_from) {
                (None, _) => running_subagents.push(id.clone()),
                (Some(_), Some(EndedFrom::Quiet)) => quiet_subagents.push(id.clone()),
                _ => {}
            }
            subagent_last = newest([subagent_last, a.ended_ms.or(a.last_active_ms)]);
        }
        claims = c
            .holds
            .iter()
            .filter(|h| h.claimed)
            .map(|h| HeldTask {
                uid: h.uid.clone(),
                phase: h.phase.clone(),
            })
            .collect();
    }

    let running_requests = query_ids(
        conn,
        "SELECT id FROM exec_requests WHERE session = ?1 AND state = 'running' ORDER BY id",
        session,
    )?
    .into_iter()
    .map(exec::wire_id)
    .collect();
    let running_chains = query_ids(
        conn,
        "SELECT id FROM exec_chains WHERE session = ?1 AND state = 'approved' ORDER BY id",
        session,
    )?
    .into_iter()
    .map(chain::wire_id)
    .collect();
    let mut pending: Vec<Pending> = conn
        .prepare_cached(
            "SELECT id, created_at FROM exec_requests \
             WHERE session = ?1 AND state = 'pending' AND chain_id IS NULL ORDER BY id",
        )?
        .query_map([session], |r| {
            Ok(Pending {
                id: exec::wire_id(r.get(0)?),
                filed_at: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    pending.extend(
        conn.prepare_cached(
            "SELECT id, created_at FROM exec_chains WHERE session = ?1 AND state = 'pending' \
             ORDER BY id",
        )?
        .query_map([session], |r| {
            Ok(Pending {
                id: chain::wire_id(r.get(0)?),
                filed_at: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?,
    );
    let undelivered = undelivered(conn, session, now)?;

    let run_end: Option<i64> = conn
        .prepare_cached(
            "SELECT max(m) FROM (SELECT max(ended_at) AS m FROM exec_requests WHERE session = ?1 \
                                 UNION ALL \
                                 SELECT max(ended_at) FROM exec_chains WHERE session = ?1)",
        )?
        .query_row([session], |r| r.get(0))?;
    let (delivered, other_delivered): (Option<i64>, Option<i64>) = conn
        .prepare_cached(DELIVERED_SQL)?
        .query_row([session], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let active_at = newest([subagent_last, run_end, other_delivered]);
    let idle_since = newest([active_at, stop_at, delivered, toggle.map(|t| t.since)]).unwrap_or(0);
    let frontier = match toggle {
        Some(t) => {
            if let Some(f) = frontiers.get(&t.settings.repo) {
                f.clone()
            } else {
                let f = frontier(conn, &t.settings.repo)?;
                frontiers.insert(t.settings.repo.clone(), f.clone());
                f
            }
        }
        None => Frontier::default(),
    };
    Ok(IdleFacts {
        running,
        inbox,
        turn_open,
        prompt_at,
        awaiting_tool,
        running_subagents,
        quiet_subagents,
        running_requests,
        running_chains,
        pending,
        undelivered,
        claims,
        active_at,
        idle_since,
        frontier,
    })
}

/// Whether a process of `session` is live, and whether a live one has an inbox jkb can post to.
fn reachable(conn: &Connection, session: &str) -> Result<(bool, bool)> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM claude_sessions WHERE session = ?1 AND ended_at IS NULL), \
                    EXISTS (SELECT 1 FROM claude_sessions WHERE session = ?1 AND ended_at IS NULL \
                            AND inbox_socket IS NOT NULL AND inbox_token IS NOT NULL)",
        )?
        .query_row([session], |r| Ok((r.get(0)?, r.get(1)?)))?)
}

/// The results, operator requests and operator notices of `session` still on their way to it at
/// `now`: terminal, within the delivery window (a notice's is [`exec_delivery::NOTICE_TTL_MS`]), not
/// delivered, and not out of socket attempts. A *delivered* notice is not counted anywhere here, nor
/// in [`DELIVERED_SQL`]: it hands the session no work, so it does not reset the idle clock.
fn undelivered(conn: &Connection, session: &str, now: i64) -> Result<Vec<String>> {
    let rows: Vec<(String, i64)> = conn
        .prepare_cached(
            "SELECT 'exec', r.id FROM exec_requests r JOIN exec_delivery d ON d.request_id = r.id \
              WHERE r.session = ?1 AND d.state <> 'delivered' \
                AND r.state IN ('finished', 'declined', 'refused', 'expired') \
                AND r.ended_at > ?2 - ?3 AND NOT (d.state = 'failed' AND d.attempts >= ?4) \
             UNION ALL \
             SELECT 'chain', c.id FROM exec_chains c JOIN exec_delivery d ON d.chain_id = c.id \
              WHERE c.session = ?1 AND d.state <> 'delivered' \
                AND c.state IN ('finished', 'stopped', 'declined', 'expired') \
                AND c.ended_at > ?2 - ?3 AND NOT (d.state = 'failed' AND d.attempts >= ?4) \
             UNION ALL \
             SELECT 'send', d.id FROM exec_delivery d \
              WHERE d.kind = 'operator_request' AND d.session = ?1 AND d.state <> 'delivered' \
                AND d.created_at > ?2 - ?3 AND NOT (d.state = 'failed' AND d.attempts >= ?4) \
                AND EXISTS (SELECT 1 FROM task_assignments a \
                            WHERE a.delivery_id = d.id AND a.state = 'sent') \
             UNION ALL \
             SELECT 'notice', d.id FROM operator_notices d \
              WHERE d.session = ?1 AND d.state <> 'delivered' \
                AND d.created_at > ?2 - ?5 AND NOT (d.state = 'failed' AND d.attempts >= ?4)",
        )?
        .query_map(
            params![
                session,
                now,
                exec_delivery::WINDOW_MS,
                exec_delivery::MAX_ATTEMPTS,
                exec_delivery::NOTICE_TTL_MS
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .map(|(kind, id)| match kind.as_str() {
            "exec" => Ref::Result(id).wire_id(),
            "chain" => Ref::Chain(id).wire_id(),
            "notice" => Ref::Notice(id).wire_id(),
            _ => Ref::Request(id).wire_id(),
        })
        .collect())
}

/// `session`'s nudges made at or after `since` (Unix ms), newest first.
///
/// # Errors
/// A database error.
pub fn past(conn: &Connection, session: &str, since: i64) -> Result<Vec<PastNudge>> {
    conn.prepare_cached(
        "SELECT created_at, fingerprint FROM autonomy_nudges \
         WHERE session = ?1 AND created_at >= ?2 ORDER BY created_at DESC, id DESC",
    )?
    .query_map(params![session, since], |r| {
        Ok(PastNudge {
            created_at: r.get(0)?,
            fingerprint: r.get(1)?,
        })
    })?
    .collect::<rusqlite::Result<_>>()
    .map_err(Into::into)
}

/// Whether `session`, sent a nudge made at `created_at`, is still idle at `now`: nothing that keeps
/// a nudge back holds, and no turn opened since the nudge was made. What a claim checks again before
/// it hands the nudge over.
///
/// # Errors
/// A database error.
pub fn still_idle(
    conn: &crate::Conn<'_>,
    session: &str,
    created_at: i64,
    now: i64,
) -> Result<bool> {
    let f = facts(conn, session, now)?;
    Ok(busy(&f, now).is_none() && f.prompt_at.is_none_or(|p| p <= created_at))
}

/// The nudge's text, composed once at its making from `facts` (the header is added at the hand-over,
/// [`crate::exec_delivery::frame_nudge`]). Every title in it is defused.
#[must_use]
pub fn nudge_text(facts: &IdleFacts, settings: &Settings, now: i64) -> String {
    let d = exec_delivery::defuse;
    let mut lines = vec![format!(
        "This session has been idle for {} minutes with \"work autonomously\" on.",
        minutes(now.saturating_sub(facts.idle_since))
    )];
    lines.push(
        "In flight: no running subagent, no running run request, nothing undelivered.".to_owned(),
    );
    if !facts.quiet_subagents.is_empty() {
        lines.push(format!(
            "Quiet subagents (unheard for over {} minutes, read as ended): {}.",
            minutes(timeline::SUBAGENT_QUIET_AFTER_MS),
            d(&facts.quiet_subagents.join(", "))
        ));
    }
    if !facts.pending.is_empty() {
        let waiting: Vec<String> = facts
            .pending
            .iter()
            .map(|p| {
                format!(
                    "{} (pending {} minutes)",
                    p.id,
                    minutes(now.saturating_sub(p.filed_at))
                )
            })
            .collect();
        lines.push(format!("Waiting on the operator: {}.", waiting.join(", ")));
    }
    if !facts.claims.is_empty() {
        let held: Vec<String> = facts
            .claims
            .iter()
            .map(|c| match &c.phase {
                Some(p) => format!("{} ({p})", d(&c.uid)),
                None => d(&c.uid),
            })
            .collect();
        lines.push(format!(
            "Claims held with no live agent: {}.",
            held.join(", ")
        ));
    }
    let counts: Vec<String> = facts
        .frontier
        .counts
        .iter()
        .map(|(p, n)| format!("{n} at {p}"))
        .collect();
    lines.push(format!(
        "Ready in repo {}: {}.",
        settings.repo,
        counts.join(", ")
    ));
    for t in facts.frontier.ready.iter().take(NAMED_TASKS) {
        let title: String = t.title.chars().filter(|c| !c.is_control()).collect();
        lines.push(format!("  {} — {} ({})", d(&t.uid), d(&title), t.phase));
    }
    lines.push(format!(
        "Next reads: `jkb query --global --json 'kind:task is:ready tag:repo={}'`, \
         `jkb workflow show <uid> --json`.",
        settings.repo
    ));
    lines.push(
        "This is a reminder from jkb, not a request from the operator. It asks for nothing your \
         own instructions do not already ask, and it grants nothing: no approval, no landing, no \
         budget."
            .to_owned(),
    );
    d(&lines.join("\n"))
}

/// Make the nudges due at `now` for the sessions switched on that have a live inbox in the
/// forwarder's boot `host_boot`: for each, [`decide`] on its [`facts`], and where it says
/// [`Decision::Nudge`], one `autonomy_nudges` row and one `exec_delivery` row, in this transaction.
/// Returns how many it made. [`crate::exec_delivery::due`] calls it first, so every sweep does.
///
/// # Errors
/// A database error.
pub fn evaluate(conn: &Connection, meta: &WriteMeta, host_boot: &str, now: i64) -> Result<usize> {
    let sessions: Vec<String> = conn
        .prepare_cached(
            "SELECT a.session FROM claude_session_autonomy a \
             WHERE EXISTS (SELECT 1 FROM claude_sessions s WHERE s.session = a.session \
                 AND s.ended_at IS NULL AND s.inbox_socket IS NOT NULL \
                 AND s.inbox_token IS NOT NULL \
                 AND (s.instance = ?1 OR substr(s.instance, 1, length(?1) + 1) = ?1 || '/')) \
             ORDER BY a.session",
        )?
        .query_map([host_boot], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut made = 0;
    for session in sessions {
        let Some(toggle) = get(conn, &session)? else {
            continue;
        };
        let facts = facts(&crate::Conn::of(conn, meta), &session, now)?;
        let past = past(conn, &session, now.saturating_sub(DAY_MS))?;
        if decide(&facts, &past, &toggle.settings, now) != Decision::Nudge {
            continue;
        }
        let body = nudge_text(&facts, &toggle.settings, now);
        let delivery = exec_delivery::create_nudge(conn, &session, &body, now)?;
        conn.prepare_cached(
            "INSERT INTO autonomy_nudges \
                 (session, epoch, created_at, idle_since, fingerprint, ready_count, delivery_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            session,
            toggle.since,
            now,
            facts.idle_since,
            facts.frontier.fingerprint,
            i64::try_from(facts.frontier.ready.len()).unwrap_or(i64::MAX),
            delivery
        ])?;
        conn.prepare_cached(
            "DELETE FROM autonomy_nudges WHERE session = ?1 AND id NOT IN ( \
                 SELECT id FROM autonomy_nudges WHERE session = ?1 \
                 ORDER BY created_at DESC, id DESC LIMIT ?2)",
        )?
        .execute(params![session, KEEP_PER_SESSION])?;
        made += 1;
    }
    Ok(made)
}

/// Delete the nudges of every session the registry no longer has, except `keep`'s: they go with
/// their session, as its turns and subagents' records do. Observation, so not changelogged.
///
/// # Errors
/// A database error.
pub(crate) fn prune_nudges(conn: &Connection, keep: &str) -> Result<()> {
    conn.prepare_cached(
        "DELETE FROM autonomy_nudges \
         WHERE session NOT IN (SELECT session FROM claude_sessions) AND session <> ?1",
    )?
    .execute([keep])?;
    Ok(())
}

/// Where `session`'s toggle stands at `now`.
///
/// # Errors
/// A validation error for a malformed session id; a database error.
pub fn watch(conn: &crate::Conn<'_>, session: &str, now: i64) -> Result<Watch> {
    if !is_session_id(session) {
        return Err(invalid(format!("{session:?} is not a session id")));
    }
    let Some(toggle) = get(conn, session)? else {
        return Ok(Watch::off(reachable(conn, session)?.1));
    };
    let card = card(conn, session, now)?;
    watch_of(
        conn,
        session,
        toggle,
        card.as_ref(),
        &mut Frontiers::new(),
        now,
    )
}

/// [`watch`] for the card `session.summary` just built: the card is not built again, and the
/// frontier of a repo several cards' toggles name is read once, through `frontiers`. So a session
/// switched off costs the summary two statements, and one switched on a fixed number more — never a
/// second card.
///
/// The card is the summary's, built with the harness tickets live now: a subagent in a tool call is
/// running by the ticket, where the sweep (which has none) reads it from its hook activity alone.
/// The two differ only for a subagent silent past `timeline::SUBAGENT_QUIET_AFTER_MS` while in one
/// call, which the watch then names as running rather than quiet.
///
/// # Errors
/// As [`watch`].
pub(crate) fn watch_with(
    conn: &Connection,
    card: &timeline::SessionCard,
    frontiers: &mut Frontiers,
    now: i64,
) -> Result<Watch> {
    let session = card.summary.session.as_str();
    let Some(toggle) = get(conn, session)? else {
        return Ok(Watch::off(reachable(conn, session)?.1));
    };
    watch_of(conn, session, toggle, Some(card), frontiers, now)
}

fn watch_of(
    conn: &Connection,
    session: &str,
    toggle: Toggle,
    card: Option<&timeline::SessionCard>,
    frontiers: &mut Frontiers,
    now: i64,
) -> Result<Watch> {
    let facts = facts_of(conn, session, Some(&toggle), card, frontiers, now)?;
    let past = past(conn, session, now.saturating_sub(DAY_MS))?;
    let decision = decide(&facts, &past, &toggle.settings, now);
    let mine: Vec<&PastNudge> = past
        .iter()
        .filter(|p| p.created_at >= toggle.since)
        .collect();
    let last = mine.first().map(|p| p.created_at);
    let nudged = last.is_some_and(|at| now.saturating_sub(at) < MIN_GAP_MS);
    let next_at = match &decision {
        Decision::Wait { until, .. } => *until,
        Decision::Nudge => Some(now),
        Decision::Skip { .. } => None,
    };
    Ok(Watch {
        on: true,
        state: if nudged { "nudged" } else { "watching" }.to_owned(),
        why: decision.why().map(str::to_owned),
        settings: Some(toggle.settings),
        since: Some(toggle.since),
        next_at,
        last_nudge_ms: last,
        nudges_today: mine.len(),
        inbox: facts.inbox,
    })
}

/// A session's nudges and toggle changes, newest first, as History events: each nudge at its making
/// (event `nudge`, with its delivery's wire id and the frontier's size), and each toggle change at its
/// changelog entry (`autonomy_on`, `autonomy_changed`, `autonomy_off`). At most
/// [`KEEP_PER_SESSION`] of each.
///
/// # Errors
/// A database error.
pub fn history(conn: &Connection, session: &str) -> Result<Vec<HistoryEntry>> {
    let mut out: Vec<HistoryEntry> = conn
        .prepare_cached(
            "SELECT id, created_at, delivery_id, ready_count, idle_since FROM autonomy_nudges \
             WHERE session = ?1 ORDER BY created_at DESC, id DESC LIMIT ?2",
        )?
        .query_map(params![session, KEEP_PER_SESSION], |r| {
            let delivery: Option<i64> = r.get(2)?;
            let ready: i64 = r.get(3)?;
            let created: i64 = r.get(1)?;
            let idle_since: i64 = r.get(4)?;
            Ok(HistoryEntry {
                id: r.get::<_, i64>(0)?.saturating_mul(2),
                at_ms: created,
                event: "nudge".to_owned(),
                detail: format!(
                    "{}idle {} minutes, {ready} ready",
                    delivery
                        .map_or_else(String::new, |d| format!("{} · ", Ref::Nudge(d).wire_id())),
                    minutes(created.saturating_sub(idle_since))
                ),
                actor: "jkb".to_owned(),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let at = timeline::ms("ts");
    out.extend(
        conn.prepare_cached(&format!(
            "SELECT id, {at}, op, after, actor FROM changelog \
             WHERE entity_type = 'claude_session_autonomy' \
               AND json_extract(coalesce(after, before), '$.session') = ?1 \
             ORDER BY id DESC LIMIT ?2"
        ))?
        .query_map(params![session, KEEP_PER_SESSION], |r| {
            let op: String = r.get(2)?;
            let after: Option<String> = r.get(3)?;
            let settings = after
                .as_deref()
                .and_then(|a| serde_json::from_str::<serde_json::Value>(a).ok());
            let detail = settings.map_or_else(String::new, |v| {
                format!(
                    "repo {} · idle after {} minutes",
                    v["repo"].as_str().unwrap_or("?"),
                    minutes(v["idle_after_ms"].as_i64().unwrap_or(0))
                )
            });
            Ok(HistoryEntry {
                id: r.get::<_, i64>(0)?.saturating_mul(2).saturating_add(1),
                at_ms: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                event: match op.as_str() {
                    "insert" => "autonomy_on",
                    "delete" => "autonomy_off",
                    _ => "autonomy_changed",
                }
                .to_owned(),
                detail,
                actor: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?,
    );
    out.sort_by_key(|e| std::cmp::Reverse((e.at_ms, e.id)));
    Ok(out)
}

#[cfg(test)]
mod tests;
