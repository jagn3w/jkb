//! Chains of run requests as ops ([`jkb_core::exec::chain`]): a session files several requests in
//! one call, and the operator approves, declines or stops them as one.
//!
//! **Who may do what**, as for a single request: filing and withdrawing are an attested session's
//! (the requester is the principal, never a field); approving, declining and stopping are the
//! operator's alone; a session reads only its own chains. Approval names the verified base commit and
//! each `base` step's pin, which Code Factory's main process computes on the host — never the
//! renderer, whose op channel refuses `exec.chain.approve`.

use jkb_core::exec::chain::{self as core, ChainState};
use jkb_core::exec::{PinMode, TreePin};
use jkb_core::exec_delivery as delivery;
use jkb_core::Db;
use serde::{Deserialize, Serialize};

use super::{check_session, forbidden, invalid, reader, requester, target, view, ExecView, Pin};
use crate::rbac::{Principal, PrincipalKind};
use crate::{ApiError, ErrorCode};

/// One step of `exec.chain.request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepWire {
    /// `host` or `container`.
    pub target: String,
    /// The directory, resolved to its real path on the requester's side.
    pub dir: String,
    /// Which side's path `dir` is.
    pub dir_side: String,
    /// The program and its arguments, run without a shell.
    pub argv: Vec<String>,
    /// The step's pin: for a `filed` step in a repository; absent for a `base` step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Pin>,
    /// Its timeout; 15 minutes when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<i64>,
    /// `filed` (the default) or `base`.
    #[serde(default = "filed")]
    pub pin_mode: String,
}

fn filed() -> String {
    PinMode::Filed.as_str().to_owned()
}

/// What `exec.chain.request` asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainAskWire {
    /// One sentence for the operator.
    #[serde(default)]
    pub reason: String,
    /// The steps, in the order they run.
    pub steps: Vec<StepWire>,
}

/// A `base` step's pin, as `exec.chain.approve` records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BasePinWire {
    /// The step's position, from 1.
    pub pos: i64,
    /// The pin of a clean checkout of the base commit.
    pub pin: Pin,
}

/// A chain, as every chain answer carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainView {
    /// `exec-chain-<n>`.
    pub id: String,
    /// `pending`, `approved`, `finished`, `stopped`, `declined` or `expired`.
    pub state: String,
    /// The requester's sentence.
    pub reason: String,
    /// The requesting Claude Code session.
    pub session: String,
    /// The requesting subagent's type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// The requester's role.
    pub role: String,
    /// When it was filed (Unix ms).
    pub created_at: i64,
    /// When it expires if still pending (Unix ms).
    pub expires_at: i64,
    /// When the operator approved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<i64>,
    /// Who approved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approver: Option<String>,
    /// The verified base commit its `base` steps were pinned to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    /// When it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    /// The position of the step that stopped it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at_pos: Option<i64>,
    /// Why it stopped: `step_failed`, `step_refused`, `step_interrupted`, `operator_stopped` or
    /// `gap_exceeded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    /// The operator's note, or why it expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Why it expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire_reason: Option<String>,
    /// Its steps, in the order they run.
    pub steps: Vec<ExecView>,
    /// The message reporting its result — on `exec.chain.status` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_text: Option<String>,
}

fn chain_not_found(id: &str) -> ApiError {
    ApiError::with_code(ErrorCode::NotFound, format!("no chain {id}"))
}

/// The row id a chain's wire id names.
///
/// # Errors
/// [`ErrorCode::Invalid`] for anything but `exec-chain-<n>`.
pub fn id(s: &str) -> Result<i64, ApiError> {
    Ok(core::parse_id(s)?)
}

fn state(s: &str) -> Result<ChainState, ApiError> {
    ChainState::parse(s).ok_or_else(|| invalid(format!("{s:?} is not a chain state")))
}

fn pin_mode(s: &str) -> Result<PinMode, ApiError> {
    PinMode::parse(s).ok_or_else(|| invalid(format!("pin {s:?} is not `filed` or `base`")))
}

impl ChainAskWire {
    /// The core's ask.
    ///
    /// # Errors
    /// [`ErrorCode::Invalid`] for an unknown target, side or pin mode.
    pub fn into_ask(self) -> Result<core::ChainAsk, ApiError> {
        let steps = self
            .steps
            .into_iter()
            .map(|s| {
                Ok(core::StepAsk {
                    target: target("target", &s.target)?,
                    dir: s.dir,
                    dir_side: target("dir_side", &s.dir_side)?,
                    argv: s.argv,
                    pin: s.pin.map(TreePin::from),
                    timeout_ms: s.timeout_ms,
                    pin_mode: pin_mode(&s.pin_mode)?,
                })
            })
            .collect::<Result<_, ApiError>>()?;
        Ok(core::ChainAsk {
            reason: self.reason,
            steps,
        })
    }
}

/// `row` as the wire carries it.
///
/// # Errors
/// A database error.
pub fn chain_view(conn: &rusqlite::Connection, row: core::ChainRow) -> Result<ChainView, ApiError> {
    let steps = row
        .steps
        .into_iter()
        .map(|s| view(conn, s))
        .collect::<Result<_, _>>()?;
    Ok(ChainView {
        id: core::wire_id(row.id),
        state: row.state.as_str().to_owned(),
        reason: row.reason,
        session: row.requester.session,
        agent_type: row.requester.agent_type,
        role: row.requester.role,
        created_at: row.created_at,
        expires_at: row.expires_at,
        approved_at: row.approved_at,
        approver: row.approver,
        base_sha: row.base_sha,
        ended_at: row.ended_at,
        stopped_at_pos: row.stopped_at_pos,
        stop_reason: row.stop_reason.map(|r| r.as_str().to_owned()),
        note: row.note,
        expire_reason: row.expire_reason.map(|r| r.as_str().to_owned()),
        steps,
        delivery_text: None,
    })
}

/// `exec.chain.request`: an attested session files a chain.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a principal that names no session; [`ErrorCode::Invalid`] for a
/// malformed step or a chain the core refuses; a database error.
pub fn request(
    db: &Db,
    actor: &str,
    principal: &Principal,
    ask: ChainAskWire,
    now: i64,
) -> Result<crate::Response, ApiError> {
    let who = requester(principal)?;
    let ask = ask.into_ask()?;
    db.write_txn_with(actor, move |c, m| {
        let r = core::request(c, m, &who, &ask, now)?;
        Ok(crate::Response::ExecChainRequested {
            chain: chain_view(c, r.chain)?,
            folded: r.folded,
        })
    })
}

/// `exec.chain.status`: the chain, its steps and its result message, held to whose chains
/// `principal` may read.
///
/// # Errors
/// [`ErrorCode::NotFound`] for no such chain, or another session's; [`ErrorCode::Forbidden`] for a
/// grant's holder; a database error.
pub fn status(
    db: &Db,
    actor: &str,
    principal: &Principal,
    wire: &str,
    now: i64,
) -> Result<ChainView, ApiError> {
    let reader = reader(principal)?;
    let n = id(wire)?;
    let wire = wire.to_owned();
    db.write_txn_with(actor, move |c, m| {
        let Some(row) = core::status(c, m, n, now)? else {
            return Err(chain_not_found(&wire));
        };
        if reader.as_ref().is_some_and(|s| *s != row.requester.session) {
            return Err(chain_not_found(&wire));
        }
        let text = delivery::chain_taken(c, n)?.text();
        let mut v = chain_view(c, row)?;
        v.delivery_text = Some(text);
        Ok(v)
    })
}

/// `exec.chain.list`: a page of chains, held to whose chains `principal` may read.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a grant's holder; [`ErrorCode::Invalid`] for an unknown state or a
/// malformed session; a database error.
#[allow(clippy::too_many_arguments)] // the op's fields, and who asks
pub fn list(
    db: &Db,
    actor: &str,
    principal: &Principal,
    state_: Option<&str>,
    session: Option<&str>,
    after: Option<i64>,
    newest_first: bool,
    now: i64,
) -> Result<(Vec<ChainView>, Option<i64>), ApiError> {
    let reader = reader(principal)?;
    let state_ = state_.map(state).transpose()?;
    if let Some(s) = session {
        check_session(s)?;
        if reader.as_deref().is_some_and(|r| r != s) {
            return Ok((Vec::new(), None));
        }
    }
    let only = reader.or_else(|| session.map(str::to_owned));
    db.write_txn_with(actor, move |c, m| {
        let filter = core::ChainFilter {
            state: state_,
            session: only.as_deref(),
            newest_first,
        };
        let (rows, next) = core::list(c, m, filter, after, now)?;
        let views = rows
            .into_iter()
            .map(|r| chain_view(c, r))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((views, next))
    })
}

/// `exec.chain.approve`: the operator approves a whole chain, recording each `base` step's pin.
///
/// # Errors
/// As [`core::approve`]; [`ErrorCode::Invalid`] for a malformed id.
pub fn approve(
    db: &Db,
    actor: &str,
    principal: &Principal,
    wire: &str,
    base_sha: Option<String>,
    base_pins: Vec<BasePinWire>,
    now: i64,
) -> Result<ChainView, ApiError> {
    let n = id(wire)?;
    let approver = principal.label.clone();
    let pins: Vec<core::BasePin> = base_pins
        .into_iter()
        .map(|p| core::BasePin {
            pos: p.pos,
            pin: TreePin::from(p.pin),
        })
        .collect();
    db.write_txn_with(actor, move |c, m| {
        let row = core::approve(c, m, n, &approver, base_sha.as_deref(), &pins, now)?;
        chain_view(c, row)
    })
}

/// `exec.chain.decline`: the operator declines a whole chain, with a note.
///
/// # Errors
/// As [`core::decline`].
pub fn decline(
    db: &Db,
    actor: &str,
    wire: &str,
    note: String,
    now: i64,
) -> Result<ChainView, ApiError> {
    let n = id(wire)?;
    db.write_txn_with(actor, move |c, m| {
        let row = core::decline(c, m, n, &note, now)?;
        chain_view(c, row)
    })
}

/// `exec.chain.stop`: the operator stops an approved chain; a running step finishes.
///
/// # Errors
/// As [`core::stop`].
pub fn stop(db: &Db, actor: &str, wire: &str, now: i64) -> Result<ChainView, ApiError> {
    let n = id(wire)?;
    db.write_txn_with(actor, move |c, m| {
        let row = core::stop(c, m, n, now)?;
        chain_view(c, row)
    })
}

/// `exec.chain.withdraw`: the caller's own session withdraws its pending chain.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a principal that names no session; [`ErrorCode::NotFound`] for no
/// such chain, or another session's; [`ErrorCode::Stale`] for one no longer pending.
pub fn withdraw(
    db: &Db,
    actor: &str,
    principal: &Principal,
    wire: &str,
    now: i64,
) -> Result<ChainView, ApiError> {
    let PrincipalKind::Ticket(t) = &principal.kind else {
        return Err(forbidden(format!(
            "`exec.chain.withdraw` refused: {} names no session. A session withdraws a chain it \
             filed; the operator declines it instead",
            principal.label
        )));
    };
    let session = t.session.clone();
    let n = id(wire)?;
    let wire = wire.to_owned();
    db.write_txn_with(actor, move |c, m| {
        let row = core::withdraw(c, m, n, &session, now).map_err(|e| match e {
            jkb_core::Error::Types(jkb_types::Error::NotFound(_)) => chain_not_found(&wire),
            e => ApiError::from(e),
        })?;
        chain_view(c, row)
    })
}
