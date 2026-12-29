//! The message board's ops (`board.post`, `board.read`, `board.topics`, `board.check`) and the board
//! half of `role.bind`, over [`jkb_core::message_board`].
//!
//! **The author and what the caller is held to are built here, from the principal alone** —
//! [`author`] and [`held`] — and handed to the callee, which holds every rule. No request field
//! reaches either: `board.post` has no author field, and `deny_unknown_fields` refuses one.

use jkb_core::message_board::{self as board, Author, BoardError, CheckAsk, Held, ReadFilter};
use jkb_core::roles::{self, Point, Role};
use jkb_core::{task, WriteMeta};
use jkb_rbac::Grants as _;
use rusqlite::Connection;

use crate::rbac::{Principal, PrincipalKind, OP_GRANTS};
use crate::{ApiError, ErrorCode};

#[cfg(test)]
mod tests;

impl From<BoardError> for ApiError {
    fn from(e: BoardError) -> Self {
        match e {
            BoardError::Refused(m) => Self::with_code(ErrorCode::Forbidden, m),
            BoardError::Invalid(m) => Self::with_code(ErrorCode::Invalid, m),
            BoardError::NotFound(m) => Self::with_code(ErrorCode::NotFound, m),
            BoardError::Core(c) => c.into(),
        }
    }
}

/// The role a principal posts and waits as: the operator's, else the first role it holds that may
/// post, else its first.
fn role_of(principal: &Principal) -> Option<Role> {
    if principal.is_operator() {
        return Some(Role::Operator);
    }
    principal
        .roles
        .iter()
        .copied()
        .find(|r| OP_GRANTS.permits(*r, crate::rbac::OpPermission::BoardPost))
        .or_else(|| principal.roles.first().copied())
}

/// Who `principal` is, as a post records it — from the principal alone.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a principal that holds no role.
pub fn author(principal: &Principal) -> Result<Author, ApiError> {
    let role = role_of(principal).ok_or_else(|| {
        ApiError::with_code(
            ErrorCode::Forbidden,
            format!("{} holds no role, and posts nothing", principal.label),
        )
    })?;
    let (grant_id, session, agent_id, agent_type) = match &principal.kind {
        PrincipalKind::Grant(g) => (Some(g.id), None, None, None),
        PrincipalKind::Ticket(t) => (
            None,
            Some(t.session.clone()),
            t.agent_id.clone(),
            t.agent_type.clone(),
        ),
        PrincipalKind::Operator | PrincipalKind::CheckRecord(_) | PrincipalKind::CiWatch(_) => {
            (None, None, None, None)
        }
    };
    Ok(Author {
        role,
        label: principal.label.clone(),
        grant_id,
        session,
        agent_id,
        agent_type,
    })
}

/// What `principal` is held to: its scope (an attested subagent's bound task, as admission set it,
/// or a grant's), and an attested subagent's board point, read from its binding.
///
/// # Errors
/// A database error.
pub fn held(conn: &Connection, principal: &Principal) -> Result<Held, ApiError> {
    let point = match principal.attested_agent() {
        Some((session, agent)) => roles::agent_point(conn, session, agent)?
            .map(|(_, p)| p)
            .unwrap_or_default(),
        None => Point::default(),
    };
    Ok(Held {
        task: principal.scope,
        point,
    })
}

/// `role.bind`'s board half: bind the channel and option of an attested subagent that admission has
/// bound to `uid` — on that exact task, never a subtask its scope would admit.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a caller that is no attested subagent, a task that is not the one it
/// is bound to, or a binding the board's rules refuse; a database error.
pub fn bind(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    uid: &str,
    point: &Point,
) -> Result<(), ApiError> {
    let forbidden = |m: String| ApiError::with_code(ErrorCode::Forbidden, m);
    let Some((session, agent)) = principal.attested_agent() else {
        return Err(forbidden(format!(
            "a board channel or option binds an attested subagent, and {} is none",
            principal.label
        )));
    };
    let target = task::resolve_ref(conn, uid)?
        .ok_or_else(|| ApiError::with_code(ErrorCode::NotFound, format!("no task `{uid}`")))?;
    let bound = roles::agent_binding(conn, session, agent)?;
    if bound != Some(target) {
        return Err(forbidden(format!(
            "{} binds its board channel on the task it is bound to, and `{uid}` is not it",
            principal.label
        )));
    }
    let role = role_of(principal).ok_or_else(|| {
        forbidden(format!(
            "{} holds no role, and binds no channel",
            principal.label
        ))
    })?;
    Ok(board::bind(
        conn, meta, role, session, agent, target, point,
    )?)
}

/// `board.post`.
///
/// # Errors
/// The board's refusal; a database error.
pub fn post(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    ask: &board::PostAsk,
    now: i64,
) -> Result<board::Posted, ApiError> {
    let author = author(principal)?;
    let held = held(conn, principal)?;
    Ok(board::post(conn, meta, &author, &held, ask, now)?)
}

/// `board.read`.
///
/// # Errors
/// A malformed filter, a topic naming no task, a database error.
pub fn read(
    conn: &Connection,
    topic: &str,
    channel: Option<&str>,
    kind: Option<&str>,
    round: Option<&str>,
    after: Option<i64>,
) -> Result<board::BoardView, ApiError> {
    let filter = ReadFilter {
        kind: kind.map(board::PostKind::parse).transpose()?,
        round: round.map(board::RoundSel::parse).transpose()?,
        after,
    };
    Ok(board::read(conn, topic, channel, &filter)?)
}

/// `board.topics`.
///
/// # Errors
/// A subject naming no task, a database error.
pub fn topics(
    conn: &Connection,
    subject: Option<&str>,
) -> Result<Vec<board::TopicSummary>, ApiError> {
    let subject = subject
        .map(|s| {
            task::resolve_ref(conn, s)?
                .ok_or_else(|| ApiError::with_code(ErrorCode::NotFound, format!("no task `{s}`")))
        })
        .transpose()?;
    Ok(board::topics(conn, subject)?)
}

/// `board.check`, for `principal`: its own posts and its role's default condition.
///
/// # Errors
/// A role-less caller, a malformed condition, a topic naming no task, a database error.
pub fn check(
    conn: &Connection,
    principal: &Principal,
    topic: &str,
    channel: &str,
    until: Option<&str>,
    count: Option<usize>,
    after: Option<i64>,
) -> Result<board::Checked, ApiError> {
    let role = role_of(principal).ok_or_else(|| {
        ApiError::with_code(
            ErrorCode::Forbidden,
            format!("{} holds no role, and waits on nothing", principal.label),
        )
    })?;
    let ask = CheckAsk {
        until: until.map(board::Until::parse).transpose()?,
        count,
        after,
    };
    Ok(board::check(
        conn,
        topic,
        channel,
        &ask,
        &principal.label,
        role,
    )?)
}
