//! Chains of run requests (the Executions design, "chain related run requests"): a session files
//! several run requests in one call, the operator sees them as one card listing every step in full,
//! and one Run approves all of them. The chain cannot change after it is filed.
//!
//! **Each step stays an ordinary request.** A step is an `exec_requests` row with its own pin, state,
//! log, tail and topic, moved by the same functions as any request ([`super::begin`],
//! [`super::finish`], [`super::refuse`]). What a chain adds lives here, the only writer of
//! `exec_chains`, so no caller has to remember it:
//!
//! | from → to | function |
//! |---|---|
//! | (new) → `pending` | [`request`]; an identical pending chain from the same session folds into it |
//! | `pending` → `approved` | [`approve`], the operator's, recording each `base` step's pin |
//! | `pending` → `declined` | [`decline`], every step with it |
//! | `pending` → `expired` | [`super::settle`] past `expires_at` (`unanswered`), [`expire_session`] (`session_ended`), [`withdraw`] (`withdrawn`), every step with it |
//! | `approved` → `finished` | the last step exiting 0 ([`step_moved`]) |
//! | `approved` → `stopped` | a step ending any other way ([`step_moved`]); [`stop`], the operator's; [`super::settle`] when the next step has not begun within [`CHAIN_STEP_GAP_MS`] (`gap_exceeded`). Every step not yet begun moves to `not_run` |
//!
//! **Order is the callee's.** [`check_turn`], asked by [`super::begin`] and [`super::refuse`], refuses
//! a step unless its chain is approved, it is the lowest step still pending, and the step before it
//! finished with exit status 0 — so a runner with a bug cannot run step 3 early.
//!
//! **Immutable by schema** (V056): a step is inserted only into the chain its own transaction filed
//! and has not sealed, a sealed chain's positions are full, and its count and digest never change.
//!
//! **Pin modes.** A `filed` step is pinned when it is filed, as a request is. A `base` step is filed
//! with no pin; the operator's approval records the pin of a clean checkout of the verified base
//! commit the review showed, and [`super::begin`]'s ordinary equality check then runs it only on
//! exactly that tree.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use super::{
    announce, check_hex, check_text, moved, must_get, row_json, stale, validation, Ask, ExecRow,
    ExecState, ExecTarget, ExpireReason, Outcome, PinMode, Requester, TreePin, DEFAULT_TIMEOUT_MS,
    EXPIRES_AFTER_MS, MAX_NOTE_CHARS, MAX_TIMEOUT_MS, RUN_GRACE_MS, TOPIC_MAX_BYTES, TOPIC_TTL_MS,
};
use crate::changelog::{self, Entity};
use crate::mq::{self, TopicSpec};
use crate::{Result, WriteMeta};
use jkb_types::ItemId;

/// A chain of run requests (V056), keyed by its `id`: the audit record of what a session asked to
/// run in order and what became of it — never undone, and passed over, like
/// [`super::EXEC_REQUESTS`].
pub static EXEC_CHAINS_SPEC: changelog::EntitySpec = changelog::EntitySpec {
    table: "exec_chains",
    insert_inverse: changelog::InsertInverse::Irreversible,
    inverses: &[],
    selection: changelog::Selection::PassedOver,
    bookkeeping: &[],
};
/// [`EXEC_CHAINS_SPEC`]'s entity.
pub const EXEC_CHAINS: Entity = Entity::new(&EXEC_CHAINS_SPEC);

/// The wire form of a chain id is `exec-chain-<id>`.
pub const CHAIN_PREFIX: &str = "exec-chain-";

/// The fewest steps a chain has.
pub const MIN_STEPS: usize = 2;

/// The most steps a chain has.
pub const MAX_STEPS: usize = 8;

/// How long after a step ends (or the chain is approved) its next step may wait to begin before the
/// chain stops (`gap_exceeded`): two minutes. An app that quit, crashed or restarted between steps
/// never resumes a chain without a new Run.
pub const CHAIN_STEP_GAP_MS: i64 = 2 * 60 * 1000;

/// The most a chain's steps may take together: the sum of their timeouts, and each gap between them
/// at its longest — a step's grace and [`CHAIN_STEP_GAP_MS`] — at most [`MAX_TIMEOUT_MS`]. So a chain
/// ends no later than a single request could ([`super::LATEST_END_MS`]).
pub const BUDGET_MS: i64 = MAX_TIMEOUT_MS;

// The latest-end arithmetic holds only if a gap is shorter than a whole budget.
const _: () = assert!(CHAIN_STEP_GAP_MS + RUN_GRACE_MS < BUDGET_MS);

/// The note on a chain [`withdraw`] ended.
pub const WITHDRAWN: &str = "expired: the session that asked withdrew it";

macro_rules! chain_words {
    ($(#[$doc:meta])* $name:ident { $( $(#[$vdoc:meta])* $variant:ident => $s:literal ),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $( $(#[$vdoc])* $variant, )+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[ $( Self::$variant, )+ ];

            /// The stored (and wire) spelling.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $s, )+
                }
            }

            /// The value `s` spells, if any.
            #[must_use]
            pub fn parse(s: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == s)
            }
        }
    };
}

chain_words! {
    /// A chain's state.
    ChainState {
        /// Filed, not yet answered.
        Pending => "pending",
        /// The operator ran it: its steps run in order.
        Approved => "approved",
        /// Every step exited 0.
        Finished => "finished",
        /// A step ended otherwise, the operator stopped it, or a step did not begin in time.
        Stopped => "stopped",
        /// The operator declined it, with a note.
        Declined => "declined",
        /// Nobody answered it in time, the session ended, or it withdrew it.
        Expired => "expired",
    }
}

impl ChainState {
    /// Whether nothing more happens to a chain in this state.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Pending | Self::Approved)
    }
}

chain_words! {
    /// Why a chain stopped.
    StopReason {
        /// A step ended with an exit status other than 0, a signal or a timeout.
        StepFailed => "step_failed",
        /// A step was refused (its tree changed, the audit refused, the directory is gone).
        StepRefused => "step_refused",
        /// A step was interrupted.
        StepInterrupted => "step_interrupted",
        /// The operator stopped it.
        OperatorStopped => "operator_stopped",
        /// The next step did not begin within [`CHAIN_STEP_GAP_MS`].
        GapExceeded => "gap_exceeded",
    }
}

/// One step of a chain, as filed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepAsk {
    /// Where it runs.
    pub target: ExecTarget,
    /// The directory, as the requester resolved it.
    pub dir: String,
    /// Which side's path `dir` is.
    pub dir_side: ExecTarget,
    /// The program and its arguments, run without a shell.
    pub argv: Vec<String>,
    /// The pin, for a `filed` step in a repository; `None` for a `base` step (pinned at approval) or
    /// a directory outside any repository.
    pub pin: Option<TreePin>,
    /// Its timeout; [`DEFAULT_TIMEOUT_MS`] when `None`.
    pub timeout_ms: Option<i64>,
    /// How its tree is pinned.
    pub pin_mode: PinMode,
}

/// A chain, as filed: one reason, and its steps in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainAsk {
    /// One sentence for the operator.
    pub reason: String,
    /// The steps, in the order they run.
    pub steps: Vec<StepAsk>,
}

/// A chain, as stored, with its steps in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainRow {
    /// The row id: the wire id is `exec-chain-<id>`.
    pub id: i64,
    /// When it was filed (Unix ms).
    pub created_at: i64,
    /// When it expires if still pending (Unix ms).
    pub expires_at: i64,
    /// Who filed it.
    pub requester: Requester,
    /// The requester's sentence.
    pub reason: String,
    /// How many steps it has.
    pub step_count: i64,
    /// The blake3 of its steps' canonical JSON.
    pub digest: String,
    /// Its state.
    pub state: ChainState,
    /// When the operator approved it.
    pub approved_at: Option<i64>,
    /// Who approved it.
    pub approver: Option<String>,
    /// The verified base commit its `base` steps were pinned to.
    pub base_sha: Option<String>,
    /// When it ended.
    pub ended_at: Option<i64>,
    /// The step that stopped it.
    pub stopped_at_pos: Option<i64>,
    /// Why it stopped.
    pub stop_reason: Option<StopReason>,
    /// The operator's note (a decline), or why it expired.
    pub note: Option<String>,
    /// Why it expired.
    pub expire_reason: Option<ExpireReason>,
    /// Its steps, in position order.
    pub steps: Vec<ExecRow>,
}

impl ChainRow {
    /// The wire id, `exec-chain-<id>`.
    #[must_use]
    pub fn wire_id(&self) -> String {
        wire_id(self.id)
    }
}

/// What [`request`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainRequested {
    /// The chain — the existing one when folded.
    pub chain: ChainRow,
    /// An identical pending chain from the same session already existed, and this is it.
    pub folded: bool,
}

/// A `base` step's pin, as the operator's approval records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasePin {
    /// The step's position.
    pub pos: i64,
    /// The pin of a clean checkout of the base commit: its `head` is that commit.
    pub pin: TreePin,
}

/// Which chains [`list`] returns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChainFilter<'a> {
    /// Only chains in this state.
    pub state: Option<ChainState>,
    /// Only this session's chains.
    pub session: Option<&'a str>,
    /// Newest first.
    pub newest_first: bool,
}

/// The wire id of chain `id`.
#[must_use]
pub fn wire_id(id: i64) -> String {
    format!("{CHAIN_PREFIX}{id}")
}

/// Whether `s` names a chain (`exec-chain-…`) rather than a request.
#[must_use]
pub fn is_chain_id(s: &str) -> bool {
    s.starts_with(CHAIN_PREFIX)
}

/// The row id a chain's wire id names: `exec-chain-<id>`.
///
/// # Errors
/// A validation error for anything else.
pub fn parse_id(s: &str) -> Result<i64> {
    s.strip_prefix(CHAIN_PREFIX)
        .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|d| d.parse::<i64>().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| validation(format!("{s:?} is not a chain id (`{CHAIN_PREFIX}<n>`)")))
}

/// The notification id a chain posts on `claude/notify`: its wire id.
#[must_use]
pub fn notification_id(id: i64) -> String {
    wire_id(id)
}

const COLUMNS: &str = "id, created_at, expires_at, session, agent_type, role, task_id, reason, \
     step_count, digest, state, approved_at, approver, base_sha, ended_at, stopped_at_pos, \
     stop_reason, note, expire_reason, \
     (SELECT d.agent_id FROM exec_delivery d WHERE d.chain_id = exec_chains.id)";

fn corrupt(id: i64, what: &str, value: &str) -> crate::Error {
    mq::QueueError::Corrupt(format!(
        "exec chain {id} has {what} {value:?}, which this jkb does not know"
    ))
    .into()
}

/// Chain `id` and its steps, as stored — a plain read, which expires nothing.
///
/// # Errors
/// A database error, or a row this jkb cannot read.
pub fn get(conn: &Connection, id: i64) -> Result<Option<ChainRow>> {
    #[allow(clippy::type_complexity)]
    let raw: Option<(ChainRow, String, Option<String>, Option<String>)> = conn
        .prepare_cached(&format!("SELECT {COLUMNS} FROM exec_chains WHERE id = ?1"))?
        .query_row([id], |r| {
            Ok((
                ChainRow {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    expires_at: r.get(2)?,
                    requester: Requester {
                        session: r.get(3)?,
                        agent_type: r.get(4)?,
                        agent_id: r.get(19)?,
                        role: r.get(5)?,
                        task: r.get::<_, Option<i64>>(6)?.map(ItemId::new),
                    },
                    reason: r.get(7)?,
                    step_count: r.get(8)?,
                    digest: r.get(9)?,
                    state: ChainState::Pending,
                    approved_at: r.get(11)?,
                    approver: r.get(12)?,
                    base_sha: r.get(13)?,
                    ended_at: r.get(14)?,
                    stopped_at_pos: r.get(15)?,
                    stop_reason: None,
                    note: r.get(17)?,
                    expire_reason: None,
                    steps: Vec::new(),
                },
                r.get(10)?,
                r.get(16)?,
                r.get(18)?,
            ))
        })
        .optional()?;
    let Some((mut row, state, stop, expire)) = raw else {
        return Ok(None);
    };
    row.state = ChainState::parse(&state).ok_or_else(|| corrupt(id, "state", &state))?;
    row.stop_reason = stop
        .as_deref()
        .map(|s| StopReason::parse(s).ok_or_else(|| corrupt(id, "stop_reason", s)))
        .transpose()?;
    row.expire_reason = expire
        .as_deref()
        .map(|s| ExpireReason::parse(s).ok_or_else(|| corrupt(id, "expire_reason", s)))
        .transpose()?;
    row.steps = step_ids(conn, id)?
        .into_iter()
        .map(|s| must_get(conn, s))
        .collect::<Result<_>>()?;
    Ok(Some(row))
}

fn must_get_chain(conn: &Connection, id: i64) -> Result<ChainRow> {
    get(conn, id)?
        .ok_or_else(|| jkb_types::Error::NotFound(format!("no chain {}", wire_id(id))).into())
}

/// Chain `id`'s step ids, in position order.
fn step_ids(conn: &Connection, id: i64) -> Result<Vec<i64>> {
    Ok(conn
        .prepare_cached("SELECT id FROM exec_requests WHERE chain_id = ?1 ORDER BY chain_pos")?
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The chain row as one JSON object of its columns — the changelog's before and after state.
fn chain_json(conn: &Connection, id: i64) -> Result<Value> {
    let text: String = conn
        .prepare_cached(
            "SELECT json_object('id', id, 'created_at', created_at, 'expires_at', expires_at, \
                    'session', session, 'agent_type', agent_type, 'role', role, 'task_id', task_id, \
                    'reason', reason, 'step_count', step_count, 'digest', digest, 'sealed', sealed, \
                    'state', state, 'approved_at', approved_at, 'approver', approver, \
                    'base_sha', base_sha, 'ended_at', ended_at, 'stopped_at_pos', stopped_at_pos, \
                    'stop_reason', stop_reason, 'note', note, 'expire_reason', expire_reason) \
             FROM exec_chains WHERE id = ?1",
        )?
        .query_row([id], |r| r.get(0))?;
    serde_json::from_str(&text).map_err(|e| validation(format!("exec chain {id} as JSON: {e}")))
}

/// Announce chain `row`'s state on [`super::INDEX_TOPIC`], by the rule a request's announcement
/// follows.
fn announce_chain(conn: &Connection, meta: &WriteMeta, row: &ChainRow, now: i64) -> Result<()> {
    let groups = match mq::group_count_reserved(conn, super::INDEX_TOPIC) {
        Ok(n) => n,
        Err(crate::Error::Queue(mq::QueueError::NoSuchTopic(_))) => 0,
        Err(e) => return Err(e),
    };
    if groups == 0 {
        return Ok(());
    }
    let draft = mq::Draft {
        key: super::INDEX_TOPIC.to_owned(),
        kind: super::INDEX_KIND.to_owned(),
        payload: json!({ "id": row.wire_id(), "state": row.state.as_str() }),
        ttl_ms: None,
        producer: "jkb".to_owned(),
    };
    match mq::send_reserved(conn, meta, super::INDEX_TOPIC, &draft, now) {
        Ok(_) | Err(crate::Error::Queue(mq::QueueError::QueueFull { .. })) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Move chain `id` with `sql` (a compare-and-set `UPDATE` whose `?1` is the id), log the move,
/// announce it, and take its notification down when it leaves `pending`. `None` when the compare
/// failed.
fn chain_moved(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
    now: i64,
) -> Result<Option<ChainRow>> {
    let before = chain_json(conn, id)?;
    if conn.prepare_cached(sql)?.execute(params)? == 0 {
        return Ok(None);
    }
    let after = chain_json(conn, id)?;
    changelog::upsert(
        conn,
        meta,
        EXEC_CHAINS,
        &id.to_string(),
        Some(&before),
        Some(&after),
    )?;
    let row = must_get_chain(conn, id)?;
    if before.get("state").and_then(Value::as_str) == Some(ChainState::Pending.as_str()) {
        crate::notify::withdraw_direct(
            conn,
            meta,
            &notification_id(id),
            &row.requester.session,
            now,
        )?;
    }
    announce_chain(conn, meta, &row, now)?;
    Ok(Some(row))
}

/// Whether `argv` is a `jkb design approve…` command: a design approval stays its own request, so
/// that Design's approval can retire it and the preview can describe it. Matched by the parser
/// [`super::decline_approved`] uses, and by its shape, so a variant the parser does not fully
/// understand is refused too.
fn is_design_approval(argv: &[String]) -> bool {
    if crate::design::lookup::approve_command(argv).is_some() {
        return true;
    }
    let program = argv
        .first()
        .map(|p| p.rsplit('/').next().unwrap_or(p.as_str()));
    program == Some("jkb")
        && argv.get(1).map(String::as_str) == Some("design")
        && argv.get(2).is_some_and(|v| v.starts_with("approve"))
}

/// The steps' canonical JSON, whose blake3 is the chain's digest: what the fold compares.
fn canonical(steps: &[(StepAsk, String, i64)]) -> String {
    let list: Vec<Value> = steps
        .iter()
        .map(|(s, argv, timeout)| {
            json!({
                "target": s.target.as_str(),
                "dir": s.dir,
                "dir_side": s.dir_side.as_str(),
                "argv": argv,
                "timeout_ms": timeout,
                "pin_mode": s.pin_mode.as_str(),
                "pin": s.pin.as_ref().map(|p| json!({ "head": p.head, "changes": p.changes })),
            })
        })
        .collect();
    Value::Array(list).to_string()
}

/// Every rule a chain's steps are held to, before anything is written: each step's as
/// [`super::request`]'s, then the chain's own. Returns each step with its argv as stored and its
/// timeout.
fn check_steps(ask: &ChainAsk) -> Result<Vec<(StepAsk, String, i64)>> {
    let n = ask.steps.len();
    if !(MIN_STEPS..=MAX_STEPS).contains(&n) {
        return Err(validation(format!(
            "a chain has {MIN_STEPS} to {MAX_STEPS} steps; this one has {n}"
        )));
    }
    let mut out = Vec::with_capacity(n);
    let mut total: i64 = 0;
    for (i, step) in ask.steps.iter().enumerate() {
        let pos = i + 1;
        let as_request = Ask {
            target: step.target,
            dir: step.dir.clone(),
            dir_side: step.dir_side,
            argv: step.argv.clone(),
            reason: ask.reason.clone(),
            pin: step.pin.clone(),
            timeout_ms: step.timeout_ms,
        };
        let argv = as_request
            .check()
            .map_err(|e| validation(format!("step {pos}: {e}")))?;
        if is_design_approval(&step.argv) {
            return Err(validation(format!(
                "step {pos} is a `jkb design approve` command: a design approval is its own request \
                 (`jkb exec request`), so that approving the part in Design retires it — file it \
                 outside the chain"
            )));
        }
        match step.pin_mode {
            PinMode::Base if pos == 1 => {
                return Err(validation(
                    "step 1 is `base`: the first step is pinned when the chain is filed (`filed`); \
                     a `base` step follows a step that changes the tree",
                ));
            }
            PinMode::Base if step.pin.is_some() => {
                return Err(validation(format!(
                    "step {pos} is `base` and carries a pin: a `base` step is pinned at Run, to the \
                     verified base commit, never when it is filed"
                )));
            }
            _ => {}
        }
        let timeout = step.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        total = total.saturating_add(timeout);
        out.push((step.clone(), argv, timeout));
    }
    let gaps = i64::try_from(n - 1)
        .unwrap_or(i64::MAX)
        .saturating_mul(RUN_GRACE_MS + CHAIN_STEP_GAP_MS);
    if total.saturating_add(gaps) > BUDGET_MS {
        return Err(validation(format!(
            "the steps' timeouts total {} min, and with {} min between each two steps the chain \
             could run {} min: the most is {} min (two hours)",
            total / 60_000,
            (RUN_GRACE_MS + CHAIN_STEP_GAP_MS) / 60_000,
            total.saturating_add(gaps) / 60_000,
            BUDGET_MS / 60_000
        )));
    }
    Ok(out)
}

/// The notification a new chain posts: who asked, how many commands, and why — never an argv.
fn notification_body(row: &ChainRow) -> String {
    let who = &row.requester;
    let kind = who
        .agent_type
        .as_deref()
        .map(|t| format!(", {t}"))
        .unwrap_or_default();
    let why = if row.reason.is_empty() {
        ".".to_owned()
    } else {
        format!(": {}", row.reason)
    };
    format!(
        "{} ({}{kind}) asks to run a chain of {} commands{why}",
        who.session, who.role, row.step_count
    )
}

/// Insert one step of `chain` at `pos`, changelogged, with its own topic: an ordinary request row
/// but for its chain link, and with no delivery row or notification of its own.
fn insert_step(
    conn: &Connection,
    meta: &WriteMeta,
    requester: &Requester,
    ask: &ChainAsk,
    (step, argv, timeout): &(StepAsk, String, i64),
    (chain, pos, expires_at): (i64, i64, i64),
    now: i64,
) -> Result<()> {
    let (pin_head, pin_changes) = step.pin.as_ref().map_or((None, None), |p| {
        (Some(p.head.as_str()), Some(p.changes.as_str()))
    });
    let id: i64 = conn
        .prepare_cached(
            "INSERT INTO exec_requests (created_at, expires_at, session, agent_type, role, \
                 task_id, target, dir, dir_side, argv, reason, pin_head, pin_changes, \
                 timeout_ms, state, chain_id, chain_pos, pin_mode) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'pending', \
                     ?15, ?16, ?17) RETURNING id",
        )?
        .query_row(
            params![
                now,
                expires_at,
                requester.session,
                requester.agent_type,
                requester.role,
                requester.task.map(ItemId::get),
                step.target.as_str(),
                step.dir,
                step.dir_side.as_str(),
                argv,
                ask.reason,
                pin_head,
                pin_changes,
                timeout,
                chain,
                pos,
                step.pin_mode.as_str(),
            ],
            |r| r.get(0),
        )?;
    let after = row_json(conn, id)?;
    changelog::upsert(
        conn,
        meta,
        super::EXEC_REQUESTS,
        &id.to_string(),
        None,
        Some(&after),
    )?;
    let spec = TopicSpec {
        max_bytes: TOPIC_MAX_BYTES,
        default_ttl_ms: Some(TOPIC_TTL_MS),
        ..TopicSpec::default()
    };
    mq::topic_create_reserved(conn, meta, &super::topic(id), &spec, now)?;
    let row = must_get(conn, id)?;
    announce(conn, meta, &row, now)
}

/// File a chain: the chain, its steps, its delivery row and its notification, in this one
/// transaction. An identical pending chain from the same session — the same steps, in order — is
/// returned instead (`folded`). The chain is sealed before this returns: nothing can be added to it.
///
/// # Errors
/// A validation error for a malformed requester or step (each as [`super::request`] holds a request),
/// fewer than [`MIN_STEPS`] or more than [`MAX_STEPS`] steps, timeouts over [`BUDGET_MS`] with the
/// gaps between steps, a `base` first step, a `base` step carrying a pin, or a `jkb design approve`
/// step; a database error.
pub fn request(
    conn: &Connection,
    meta: &WriteMeta,
    requester: &Requester,
    ask: &ChainAsk,
    now: i64,
) -> Result<ChainRequested> {
    requester.check()?;
    let steps = check_steps(ask)?;
    super::settle(conn, meta, now)?;
    let digest = blake3::hash(canonical(&steps).as_bytes())
        .to_hex()
        .to_string();
    let expires_at = now.saturating_add(EXPIRES_AFTER_MS);
    let step_count = i64::try_from(steps.len()).unwrap_or(i64::MAX);
    let inserted: Option<i64> = conn
        .prepare_cached(
            "INSERT INTO exec_chains (created_at, expires_at, session, agent_type, role, task_id, \
                 reason, step_count, digest, state) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending') \
             ON CONFLICT DO NOTHING RETURNING id",
        )?
        .query_row(
            params![
                now,
                expires_at,
                requester.session,
                requester.agent_type,
                requester.role,
                requester.task.map(ItemId::get),
                ask.reason,
                step_count,
                digest,
            ],
            |r| r.get(0),
        )
        .optional()?;
    let Some(chain) = inserted else {
        let id: i64 = conn
            .prepare_cached(
                "SELECT id FROM exec_chains WHERE state = 'pending' AND session = ?1 AND digest = ?2",
            )?
            .query_row(params![requester.session, digest], |r| r.get(0))
            .optional()?
            .ok_or_else(|| validation("the chain collided with no pending chain to fold into"))?;
        crate::exec_delivery::fold_chain(conn, id, requester.agent_id.as_deref())?;
        return Ok(ChainRequested {
            chain: must_get_chain(conn, id)?,
            folded: true,
        });
    };
    for (i, step) in steps.iter().enumerate() {
        let pos = i64::try_from(i + 1).unwrap_or(i64::MAX);
        insert_step(
            conn,
            meta,
            requester,
            ask,
            step,
            (chain, pos, expires_at),
            now,
        )?;
    }
    // Sealed in the transaction that filed it: from here no step can be added (V056's triggers).
    conn.prepare_cached("UPDATE exec_chains SET sealed = 1 WHERE id = ?1")?
        .execute([chain])?;
    let after = chain_json(conn, chain)?;
    changelog::upsert(
        conn,
        meta,
        EXEC_CHAINS,
        &chain.to_string(),
        None,
        Some(&after),
    )?;
    // One delivery row for the whole chain: its steps have none, so the session hears once.
    crate::exec_delivery::create_chain(conn, chain, requester.agent_id.as_deref())?;
    let row = must_get_chain(conn, chain)?;
    crate::notify::post_direct(
        conn,
        meta,
        &notification_id(chain),
        &row.requester.session,
        &format!("Run request chain {}", row.wire_id()),
        &notification_body(&row),
        now,
    )?;
    announce_chain(conn, meta, &row, now)?;
    Ok(ChainRequested {
        chain: row,
        folded: false,
    })
}

fn chain_not_pending(row: &ChainRow, verb: &str) -> crate::Error {
    stale(format!(
        "cannot {verb} {}: it is {}, not pending",
        row.wire_id(),
        row.state.as_str()
    ))
}

/// Hold an approval's base to chain `chain`'s `base` steps: a base sha exactly when there is a
/// `base` step, one pin per `base` step and none for any other, each labelled with the base. Returns
/// the `base` steps.
fn check_base_pins<'c>(
    chain: &'c ChainRow,
    base_sha: Option<&str>,
    base_pins: &[BasePin],
) -> Result<Vec<&'c ExecRow>> {
    let base_steps: Vec<&ExecRow> = chain
        .steps
        .iter()
        .filter(|s| s.chain.is_some_and(|l| l.pin_mode == PinMode::Base))
        .collect();
    match (base_steps.is_empty(), base_sha) {
        (true, Some(_)) => {
            return Err(validation(format!(
                "{} has no `base` step: approve it with no base",
                chain.wire_id()
            )));
        }
        (false, None) => {
            return Err(validation(format!(
                "{} has `base` steps: its approval names the verified base commit they run on",
                chain.wire_id()
            )));
        }
        _ => {}
    }
    if let Some(sha) = base_sha {
        check_hex("base sha", sha, &[40, 64])?;
    }
    for p in base_pins {
        check_hex("pin head", &p.pin.head, &[40, 64])?;
        check_hex("pin changes", &p.pin.changes, &[64])?;
        if Some(p.pin.head.as_str()) != base_sha {
            return Err(validation(format!(
                "the pin for step {} is labelled {}, not the base {}: a `base` step's pin is a clean \
                 checkout of the base",
                p.pos,
                p.pin.head,
                base_sha.unwrap_or("(none)")
            )));
        }
    }
    let mut positions: Vec<i64> = base_pins.iter().map(|p| p.pos).collect();
    positions.sort_unstable();
    let mut wanted: Vec<i64> = base_steps
        .iter()
        .filter_map(|s| s.chain.map(|l| l.pos))
        .collect();
    wanted.sort_unstable();
    if positions != wanted {
        return Err(validation(format!(
            "{}'s `base` steps are at positions {wanted:?}; the approval pins {positions:?}",
            chain.wire_id()
        )));
    }
    Ok(base_steps)
}

/// Approve chain `id`, as the operator `approver`: every step still pending, each `base` step's pin
/// recorded — the pin of a clean checkout of `base_sha`, the verified base the review showed — and
/// the chain `approved`, in this one transaction. From here its steps begin in order
/// ([`check_turn`]); nothing else about it can change.
///
/// # Errors
/// [`crate::Error::Stale`] unless the chain and every step are pending; not found; a validation error
/// for a `base_sha` given with no `base` step or missing with one, a malformed sha or pin, a pin for a
/// position that is not a `base` step (or none for one that is), or a pin whose `head` is not
/// `base_sha`; a database error.
pub fn approve(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    approver: &str,
    base_sha: Option<&str>,
    base_pins: &[BasePin],
    now: i64,
) -> Result<ChainRow> {
    check_text("approver", approver, super::MAX_NAME_BYTES, false)?;
    super::settle(conn, meta, now)?;
    let chain = must_get_chain(conn, id)?;
    if chain.state != ChainState::Pending {
        return Err(chain_not_pending(&chain, "approve"));
    }
    if let Some(step) = chain.steps.iter().find(|s| s.state != ExecState::Pending) {
        return Err(stale(format!(
            "cannot approve {}: its step {} is {}, not pending",
            chain.wire_id(),
            step.wire_id(),
            step.state.as_str()
        )));
    }
    let base_steps = check_base_pins(&chain, base_sha, base_pins)?;
    for p in base_pins {
        let step = base_steps
            .iter()
            .find(|s| s.chain.is_some_and(|l| l.pos == p.pos))
            .ok_or_else(|| validation(format!("no `base` step at position {}", p.pos)))?;
        let before = row_json(conn, step.id)?;
        let changed = conn
            .prepare_cached(
                "UPDATE exec_requests SET pin_head = ?2, pin_changes = ?3 \
                 WHERE id = ?1 AND state = 'pending' AND pin_mode = 'base' AND pin_head IS NULL",
            )?
            .execute(params![step.id, p.pin.head, p.pin.changes])?;
        if changed == 0 {
            return Err(stale(format!(
                "{} changed under its approval",
                step.wire_id()
            )));
        }
        let after = row_json(conn, step.id)?;
        changelog::upsert(
            conn,
            meta,
            super::EXEC_REQUESTS,
            &step.id.to_string(),
            Some(&before),
            Some(&after),
        )?;
    }
    chain_moved(
        conn,
        meta,
        id,
        "UPDATE exec_chains SET state = 'approved', approved_at = ?2, approver = ?3, base_sha = ?4 \
         WHERE id = ?1 AND state = 'pending' \
           AND (SELECT count(*) FROM exec_requests WHERE chain_id = ?1 AND state = 'pending') \
               = step_count",
        &[&id, &now, &approver, &base_sha],
        now,
    )?
    .ok_or_else(|| chain_not_pending(&chain, "approve"))
}

/// Move every pending step of chain `id` with `sql` (whose `?1` is the step id), through
/// [`super::moved`]. Returns the ids moved.
fn move_pending_steps(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    sql: &str,
    rest: &[&dyn rusqlite::ToSql],
    now: i64,
) -> Result<Vec<i64>> {
    let pending: Vec<i64> = conn
        .prepare_cached(
            "SELECT id FROM exec_requests WHERE chain_id = ?1 AND state = 'pending' \
             ORDER BY chain_pos",
        )?
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(pending.len());
    for step in pending {
        let mut all: Vec<&dyn rusqlite::ToSql> = vec![&step];
        all.extend_from_slice(rest);
        if moved(conn, meta, step, sql, &all, now)?.is_some() {
            out.push(step);
        }
    }
    Ok(out)
}

/// Decline chain `id` with a note for the session: the chain and every step.
///
/// # Errors
/// [`crate::Error::Stale`] unless it is pending; not found; a validation error for a note over
/// [`MAX_NOTE_CHARS`]; a database error.
pub fn decline(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    note: &str,
    now: i64,
) -> Result<ChainRow> {
    if note.chars().count() > MAX_NOTE_CHARS {
        return Err(validation(format!(
            "the note is longer than {MAX_NOTE_CHARS} characters"
        )));
    }
    if note.contains('\0') {
        return Err(validation("the note contains a NUL byte"));
    }
    super::settle(conn, meta, now)?;
    let chain = must_get_chain(conn, id)?;
    chain_moved(
        conn,
        meta,
        id,
        "UPDATE exec_chains SET state = 'declined', note = ?2, ended_at = ?3 \
         WHERE id = ?1 AND state = 'pending'",
        &[&id, &note, &now],
        now,
    )?
    .ok_or_else(|| chain_not_pending(&chain, "decline"))?;
    move_pending_steps(
        conn,
        meta,
        id,
        "UPDATE exec_requests SET state = 'declined', note = ?2, ended_at = ?3 \
         WHERE id = ?1 AND state = 'pending'",
        &[&note, &now],
        now,
    )?;
    must_get_chain(conn, id)
}

/// Expire pending chain `id` for `reason` with `note`, and every step with it. `None` when it was
/// not pending (and `session`, when given, did not file it).
fn expire(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    reason: ExpireReason,
    note: &str,
    session: Option<&str>,
    now: i64,
) -> Result<Option<Vec<i64>>> {
    let moved_chain = chain_moved(
        conn,
        meta,
        id,
        "UPDATE exec_chains SET state = 'expired', expire_reason = ?2, ended_at = ?3, note = ?4 \
         WHERE id = ?1 AND state = 'pending' AND (?5 IS NULL OR session = ?5)",
        &[&id, &reason.as_str(), &now, &note, &session],
        now,
    )?;
    if moved_chain.is_none() {
        return Ok(None);
    }
    move_pending_steps(
        conn,
        meta,
        id,
        "UPDATE exec_requests SET state = 'expired', expire_reason = ?2, ended_at = ?3, note = ?4 \
         WHERE id = ?1 AND state = 'pending'",
        &[&reason.as_str(), &now, &note],
        now,
    )
    .map(Some)
}

/// Withdraw chain `id`, as the session `session` that filed it: it and every step expire
/// (`withdrawn`).
///
/// # Errors
/// [`crate::Error::Stale`] unless it is pending; [`jkb_types::Error::NotFound`] for no such chain, or
/// another session's; a database error.
pub fn withdraw(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    session: &str,
    now: i64,
) -> Result<ChainRow> {
    super::settle(conn, meta, now)?;
    let chain = get(conn, id)?
        .filter(|c| c.requester.session == session)
        .ok_or_else(|| {
            crate::Error::from(jkb_types::Error::NotFound(format!(
                "no chain {} of this session",
                wire_id(id)
            )))
        })?;
    expire(
        conn,
        meta,
        id,
        ExpireReason::Withdrawn,
        WITHDRAWN,
        Some(session),
        now,
    )?
    .ok_or_else(|| chain_not_pending(&chain, "withdraw"))?;
    must_get_chain(conn, id)
}

/// Stop approved chain `id` (`approved` → `stopped`, `stopped_at_pos` the first step not begun, with
/// `reason`), and move every step not yet begun to `not_run`. A running step finishes. `None` when
/// the chain was not approved.
fn stop_chain(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    at: i64,
    reason: StopReason,
    now: i64,
) -> Result<Option<ChainRow>> {
    if chain_moved(
        conn,
        meta,
        id,
        "UPDATE exec_chains SET state = 'stopped', stopped_at_pos = ?2, stop_reason = ?3, \
             ended_at = ?4 \
         WHERE id = ?1 AND state = 'approved'",
        &[&id, &at, &reason.as_str(), &now],
        now,
    )?
    .is_none()
    {
        return Ok(None);
    }
    move_pending_steps(
        conn,
        meta,
        id,
        "UPDATE exec_requests SET state = 'not_run' WHERE id = ?1 AND state = 'pending'",
        &[],
        now,
    )?;
    Ok(Some(must_get_chain(conn, id)?))
}

/// The lowest position of chain `id` still pending, if any.
fn next_pending(conn: &Connection, id: i64) -> Result<Option<(i64, i64)>> {
    Ok(conn
        .prepare_cached(
            "SELECT id, chain_pos FROM exec_requests WHERE chain_id = ?1 AND state = 'pending' \
             ORDER BY chain_pos LIMIT 1",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

/// Stop approved chain `id`, as the operator: the step running now finishes, and every step not yet
/// begun moves to `not_run` (`operator_stopped`). Nothing is killed.
///
/// # Errors
/// [`crate::Error::Stale`] unless it is approved with a step still to begin; not found; a database
/// error.
pub fn stop(conn: &Connection, meta: &WriteMeta, id: i64, now: i64) -> Result<ChainRow> {
    super::settle(conn, meta, now)?;
    let chain = must_get_chain(conn, id)?;
    if chain.state != ChainState::Approved {
        return Err(stale(format!(
            "cannot stop {}: it is {}, not approved",
            chain.wire_id(),
            chain.state.as_str()
        )));
    }
    let (_, at) = next_pending(conn, id)?.ok_or_else(|| {
        stale(format!(
            "cannot stop {}: its last step has already begun, and a running step finishes",
            chain.wire_id()
        ))
    })?;
    stop_chain(conn, meta, id, at, StopReason::OperatorStopped, now)?
        .ok_or_else(|| stale(format!("{} changed under its stop", chain.wire_id())))
}

/// Chain `id` and its steps, after expiring whatever came due.
///
/// # Errors
/// A database error, or a row this jkb cannot read.
pub fn status(conn: &Connection, meta: &WriteMeta, id: i64, now: i64) -> Result<Option<ChainRow>> {
    super::settle(conn, meta, now)?;
    get(conn, id)
}

/// The most chains one [`list`] page returns.
pub const PAGE: usize = 25;

/// A page of chains after id `after` (or below it, newest first), after expiring whatever came due.
///
/// # Errors
/// A database error, or a row this jkb cannot read.
pub fn list(
    conn: &Connection,
    meta: &WriteMeta,
    filter: ChainFilter<'_>,
    after: Option<i64>,
    now: i64,
) -> Result<(Vec<ChainRow>, Option<i64>)> {
    super::settle(conn, meta, now)?;
    let fetch = i64::try_from(PAGE + 1).unwrap_or(i64::MAX);
    let sql = if filter.newest_first {
        "SELECT id FROM exec_chains WHERE id < ?1 AND (?2 IS NULL OR state = ?2) \
           AND (?3 IS NULL OR session = ?3) ORDER BY id DESC LIMIT ?4"
    } else {
        "SELECT id FROM exec_chains WHERE id > ?1 AND (?2 IS NULL OR state = ?2) \
           AND (?3 IS NULL OR session = ?3) ORDER BY id LIMIT ?4"
    };
    let from = if filter.newest_first {
        after.unwrap_or(i64::MAX)
    } else {
        after.unwrap_or(0)
    };
    let ids: Vec<i64> = conn
        .prepare_cached(sql)?
        .query_map(
            params![
                from,
                filter.state.map(ChainState::as_str),
                filter.session,
                fetch
            ],
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let more = ids.len() > PAGE;
    let mut rows = Vec::with_capacity(ids.len().min(PAGE));
    let mut bytes = 0usize;
    let mut cut = false;
    for id in ids.into_iter().take(PAGE) {
        if !rows.is_empty() && bytes >= super::PAGE_BYTES {
            cut = true;
            break;
        }
        let row = must_get_chain(conn, id)?;
        bytes += row.reason.len()
            + row
                .steps
                .iter()
                .map(|s| s.ask.argv.iter().map(String::len).sum::<usize>() + s.ask.dir.len())
                .sum::<usize>();
        rows.push(row);
    }
    let next = if more || cut {
        rows.last().map(|r: &ChainRow| r.id)
    } else {
        None
    };
    Ok((rows, next))
}

/// Refuse acting on chain step `row` by its own id: a chain is declined and withdrawn whole.
pub(super) fn not_a_step(row: &ExecRow, verb: &str) -> Result<()> {
    match row.chain {
        Some(link) => Err(validation(format!(
            "cannot {verb} {} alone: it is step {} of chain {}, which is answered whole — {verb} \
             {} instead",
            row.wire_id(),
            link.pos,
            wire_id(link.id),
            wire_id(link.id)
        ))),
        None => Ok(()),
    }
}

/// Refuse moving chain step `row` out of `pending` unless it is its turn: its chain approved, it the
/// lowest step still pending, and the step before it finished with exit status 0. Nothing for a
/// request outside a chain.
///
/// A begin or refuse for a step of a chain still `pending` means the client that sent it predates
/// chains, so that refusal tells the operator to update the app: a chain-aware client never sends
/// one, because its `prepare` and `previewNow` (`ui/app/src/main/execRun.ts`) stop at a chain step
/// first, and its sequencer begins a step only after `exec.chain.approve` succeeded. The ui test "a
/// chain's step is no request of its own: preview, prefetch, re-check, the pin check and Run name
/// the chain, and refuse nothing" (`ui/app/test/exec.test.mjs`) pins that rule. No such inference
/// holds for a chain declined, expired, stopped or withdrawn: a chain-aware client reaches those
/// through a race with an answer given elsewhere.
pub(super) fn check_turn(conn: &Connection, row: &ExecRow, verb: &str) -> Result<()> {
    let Some(link) = row.chain else {
        return Ok(());
    };
    let state: String = conn
        .prepare_cached("SELECT state FROM exec_chains WHERE id = ?1")?
        .query_row([link.id], |r| r.get(0))?;
    if state == ChainState::Pending.as_str() {
        return Err(stale(format!(
            "cannot {verb} {}: its chain {} is pending, not approved. One Run on the chain's card \
             approves the whole chain. A Code Factory that shows this step as its own card is older \
             than chains: update it (jkb > Update from main...), then Run the chain's card.",
            row.wire_id(),
            wire_id(link.id)
        )));
    }
    if state != ChainState::Approved.as_str() {
        return Err(stale(format!(
            "cannot {verb} {}: its chain {} is {state}, not approved — one Run approves the whole \
             chain",
            row.wire_id(),
            wire_id(link.id)
        )));
    }
    match next_pending(conn, link.id)? {
        Some((next, _)) if next == row.id => {}
        Some((next, pos)) => {
            return Err(stale(format!(
                "cannot {verb} {} (step {}) out of order: step {pos}, {}, is next",
                row.wire_id(),
                link.pos,
                super::wire_id(next)
            )));
        }
        None => {
            return Err(stale(format!(
                "cannot {verb} {}: it is not pending",
                row.wire_id()
            )))
        }
    }
    if link.pos > 1 {
        let before: Option<(String, Option<String>, Option<i64>)> = conn
            .prepare_cached(
                "SELECT state, outcome, exit_status FROM exec_requests \
                 WHERE chain_id = ?1 AND chain_pos = ?2",
            )?
            .query_row(params![link.id, link.pos - 1], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let succeeded = before.as_ref().is_some_and(|(s, o, x)| {
            s == ExecState::Finished.as_str()
                && o.as_deref() == Some(Outcome::Exited.as_str())
                && *x == Some(0)
        });
        if !succeeded {
            return Err(stale(format!(
                "cannot {verb} {} (step {}): the step before it has not finished with exit status 0",
                row.wire_id(),
                link.pos
            )));
        }
    }
    Ok(())
}

/// A chain step `row` just moved: if it ended, move its approved chain — the last step's exit 0
/// finishes it, any other ending stops it and marks the rest `not_run`. Called by [`super::moved`]
/// for every move, so a chain follows its steps whichever way they end. Nothing for a request outside
/// a chain, a step still pending or running, or a chain no longer approved (its own stop's `not_run`
/// moves land here too, and change nothing).
pub(super) fn step_moved(
    conn: &Connection,
    meta: &WriteMeta,
    row: &ExecRow,
    now: i64,
) -> Result<()> {
    let Some(link) = row.chain else {
        return Ok(());
    };
    if !row.state.is_terminal() {
        return Ok(());
    }
    let chain: Option<(String, i64)> = conn
        .prepare_cached("SELECT state, step_count FROM exec_chains WHERE id = ?1")?
        .query_row([link.id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((state, count)) = chain else {
        return Ok(());
    };
    if state != ChainState::Approved.as_str() {
        return Ok(());
    }
    let reason = match (row.state, row.outcome, row.exit_status) {
        (ExecState::Finished, Some(Outcome::Exited), Some(0)) => {
            if link.pos == count {
                chain_moved(
                    conn,
                    meta,
                    link.id,
                    "UPDATE exec_chains SET state = 'finished', ended_at = ?2 \
                     WHERE id = ?1 AND state = 'approved'",
                    &[&link.id, &now],
                    now,
                )?;
            }
            return Ok(());
        }
        (ExecState::Finished, Some(Outcome::Interrupted), _) => StopReason::StepInterrupted,
        (ExecState::Refused, _, _) => StopReason::StepRefused,
        _ => StopReason::StepFailed,
    };
    stop_chain(conn, meta, link.id, link.pos, reason, now)?;
    Ok(())
}

/// Expire every pending chain past its expiry (`unanswered`), and stop every approved chain whose
/// next step has not begun in time (`gap_exceeded`): within [`CHAIN_STEP_GAP_MS`] of the step before
/// it ending, or — for the first step — of the approval, and never past the chain's own expiry, so a
/// chain ends no later than a single request could. Returns the steps that expired.
pub(super) fn settle(conn: &Connection, meta: &WriteMeta, now: i64) -> Result<Vec<i64>> {
    let due: Vec<i64> = conn
        .prepare_cached(
            "SELECT id FROM exec_chains WHERE state = 'pending' AND expires_at <= ?1 ORDER BY id",
        )?
        .query_map([now], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut expired = Vec::new();
    for id in due {
        if let Some(steps) = expire(
            conn,
            meta,
            id,
            ExpireReason::Unanswered,
            "expired: nobody answered it in a day",
            None,
            now,
        )? {
            expired.extend(steps);
        }
    }
    let approved: Vec<(i64, i64, i64)> = conn
        .prepare_cached(
            "SELECT id, approved_at, expires_at FROM exec_chains WHERE state = 'approved' \
             ORDER BY id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, approved_at, expires_at) in approved {
        if let Some(pos) = gap_exceeded_at(conn, id, approved_at, expires_at, now)? {
            stop_chain(conn, meta, id, pos, StopReason::GapExceeded, now)?;
        }
    }
    Ok(expired)
}

/// The step at which approved chain `id` (approved at `approved_at`, expiring at `expires_at`) has
/// missed its turn at `now`, or `None` while it has not: no step is running, and its next pending
/// step has not begun within [`CHAIN_STEP_GAP_MS`] of the step before it ending — or, for the first
/// step, of the approval, capped at the chain's expiry. The one statement of the gap rule: [`settle`]
/// stops a chain on it (`gap_exceeded`), and the hook's cheap read
/// ([`crate::exec_delivery::any_for_hook`]) asks it, so the hook settles exactly the chains settle
/// would stop.
///
/// # Errors
/// A database error.
pub(crate) fn gap_exceeded_at(
    conn: &Connection,
    id: i64,
    approved_at: i64,
    expires_at: i64,
    now: i64,
) -> Result<Option<i64>> {
    let running: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM exec_requests WHERE chain_id = ?1 AND state = 'running')",
        )?
        .query_row([id], |r| r.get(0))?;
    if running {
        return Ok(None);
    }
    let Some((_, pos)) = next_pending(conn, id)? else {
        return Ok(None);
    };
    let deadline = if pos == 1 {
        approved_at
            .saturating_add(CHAIN_STEP_GAP_MS)
            .min(expires_at)
    } else {
        let ended: Option<i64> = conn
            .prepare_cached(
                "SELECT ended_at FROM exec_requests WHERE chain_id = ?1 AND chain_pos = ?2",
            )?
            .query_row(params![id, pos - 1], |r| r.get(0))
            .optional()?
            .flatten();
        ended
            .unwrap_or(approved_at)
            .saturating_add(CHAIN_STEP_GAP_MS)
    };
    Ok((now >= deadline).then_some(pos))
}

/// The requester's session ended: expire its pending chains, every step with them. An approved chain
/// runs on — the operator already approved it. Returns how many steps expired.
pub(super) fn expire_session(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    now: i64,
) -> Result<usize> {
    let ids: Vec<i64> = conn
        .prepare_cached(
            "SELECT id FROM exec_chains WHERE state = 'pending' AND session = ?1 ORDER BY id",
        )?
        .query_map([session], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut n = 0;
    for id in ids {
        if let Some(steps) = expire(
            conn,
            meta,
            id,
            ExpireReason::SessionEnded,
            "expired: the requesting session ended",
            None,
            now,
        )? {
            n += steps.len();
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests;
