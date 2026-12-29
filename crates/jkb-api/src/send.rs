//! `session.send` and `task.decline`: the operator hands tasks to a running session, and that
//! session's agents decline one they cannot take ([`jkb_core::assignments`] keeps the record and
//! builds the request's text; [`jkb_core::exec_delivery`] delivers it).

use std::collections::BTreeSet;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use jkb_core::assignments::{self, Target};
use jkb_core::work_state::{self, HolderSession, WorkState};
use jkb_core::WriteMeta;
use jkb_types::{ItemId, TaskStatus};

use crate::designs::{self, InFlight};
use crate::{ApiError, ErrorCode};

/// What `session.send` sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendAsk {
    /// The running session. The repository it works in is read from the store, never taken from
    /// the caller ([`session_repo`]).
    pub session: String,
    /// Tasks, plan steps or plans, by uid: a step or a plan is its unfinished tasks.
    pub targets: Vec<String>,
    /// The operator's note, delivered verbatim under "Note:" (at most 2,000 characters, control
    /// characters stripped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What a send recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendAnswer {
    /// The request that carries it, `send-<n>`.
    pub request: String,
    /// The tasks sent, by uid.
    pub tasks: Vec<String>,
    /// The request's text, as the session will read it.
    pub text: String,
}

fn invalid(m: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Invalid, m)
}

/// The unfinished tasks `uid` names: itself (a task), or every task under it (a step, a plan).
fn expand(conn: &jkb_core::Conn<'_>, uid: &str, out: &mut Vec<Target>) -> Result<(), ApiError> {
    let missing = || {
        ApiError::with_code(
            ErrorCode::NotFound,
            format!("no task, step or plan `{uid}`"),
        )
    };
    let id = jkb_core::task::resolve_ref(conn, uid)?.ok_or_else(missing)?;
    let meta = jkb_core::item::get(conn, id)?.ok_or_else(missing)?;
    let mut push = |id: ItemId, uid: String, title: String, status: Option<&str>| {
        if !TaskStatus::is_terminal_str(status) && !out.iter().any(|t| t.id == id) {
            out.push(Target { id, uid, title });
        }
    };
    if meta.kind == "task" {
        let title = jkb_core::item::title_from(&meta.uid, meta.content.as_deref());
        push(id, meta.uid.clone(), title, meta.status.as_deref());
        return Ok(());
    }
    let (plan, step) = if meta.kind == jkb_core::design::STEP_KIND {
        (
            designs::plans::plan_of_step(conn, &meta.uid)?,
            Some(meta.uid.clone()),
        )
    } else if meta.kind == jkb_core::plan::PLAN_KIND {
        (meta.uid.clone(), None)
    } else {
        return Err(invalid(format!(
            "`{uid}` is a {}, not a task, a sprint or a milestone",
            meta.kind
        )));
    };
    let view: designs::plans::Plan = jkb_core::plan::show(conn, &plan)?.into();
    for s in view
        .steps
        .iter()
        .filter(|s| step.as_ref().is_none_or(|w| *w == s.uid))
    {
        for t in &s.tasks {
            if let Some(tid) = jkb_core::item::id_for_uid(conn, &t.uid)? {
                push(tid, t.uid.clone(), t.title.clone(), t.status.as_deref());
            }
        }
    }
    Ok(())
}

/// The repository a session works in, as the store records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRepo {
    /// The one repository its tasks record.
    One(String),
    /// Its tasks record none.
    None,
    /// Its tasks record more than one, these (sorted).
    Several(Vec<String>),
}

/// The repository `session` works in, as `session.summary` reads it with no caller's reading: the
/// one repo its claimed tasks record, else the one its bound tasks do. When that is not one, which
/// repositories its tasks record, so a refusal can say why.
///
/// # Errors
/// A database error.
pub fn session_repo(
    conn: &jkb_core::Conn<'_>,
    session: &str,
    now: i64,
) -> Result<SessionRepo, ApiError> {
    let hint = jkb_core::timeline::SessionHint {
        session: session.to_owned(),
        ..jkb_core::timeline::SessionHint::default()
    };
    let Some(card) = jkb_core::timeline::summaries(conn, &[hint], &[], now)?
        .into_iter()
        .next()
    else {
        return Ok(SessionRepo::None);
    };
    if let Some(repo) = card.repo {
        return Ok(SessionRepo::One(repo));
    }
    let mut ids = Vec::new();
    for h in card.holds.iter().filter(|h| !h.earlier) {
        if let Some(id) = jkb_core::item::id_for_uid(conn, &h.uid)? {
            ids.push(id);
        }
    }
    let repos: BTreeSet<String> = jkb_core::tag::applications_for(conn, &ids)?
        .into_values()
        .flatten()
        .filter(|(f, _)| f == jkb_core::location::FACET_REPO)
        .map(|(_, v)| v)
        .collect();
    Ok(if repos.len() > 1 {
        SessionRepo::Several(repos.into_iter().collect())
    } else {
        SessionRepo::None
    })
}

/// `session.send`: refuse a session that is not running, a session whose repository the store
/// does not record ([`session_repo`]: a caller's reading of a checkout is never trusted here, so a
/// send cannot cross repositories by naming the work's own — and refused rather than confirmed, so
/// no click sends work blind; Execute starts a session on it instead), a task in another
/// repository, and a task being worked on or held by another live session (the Execute guard's detail,
/// [`InFlight`]); else record the send and its request.
///
/// # Errors
/// [`ErrorCode::InFlight`], [`ErrorCode::Invalid`], [`ErrorCode::NotFound`], or a database error.
pub fn send(
    conn: &Connection,
    meta: &WriteMeta,
    by: &str,
    ask: &SendAsk,
    now: i64,
) -> Result<SendAnswer, ApiError> {
    if !jkb_types::is_session_id(&ask.session) {
        return Err(invalid(format!("{:?} is not a session id", ask.session)));
    }
    let mut tasks = Vec::new();
    for uid in &ask.targets {
        expand(&jkb_core::Conn::of(conn, meta), uid, &mut tasks)?;
    }
    if jkb_core::claude_session::state(conn, &ask.session)?
        != jkb_core::claude_session::SessionState::Live
    {
        return Err(invalid(format!("session {} is not running", ask.session)));
    }
    let repo = match session_repo(&jkb_core::Conn::of(conn, meta), &ask.session, now)? {
        SessionRepo::One(repo) => repo,
        SessionRepo::None => {
            return Err(invalid(format!(
                "session {} works in no single repository jkb knows: none of its tasks records \
                 one. Execute starts a session on the work instead",
                ask.session
            )))
        }
        SessionRepo::Several(repos) => {
            return Err(invalid(format!(
                "session {} works in no single repository: its tasks record {}. Execute starts a \
                 session on the work instead",
                ask.session,
                repos.join(" and ")
            )))
        }
    };
    for t in &tasks {
        if let Some(theirs) = jkb_core::plan::repo_of_task(conn, t.id)? {
            if theirs != repo {
                return Err(invalid(format!(
                    "{} is in repository {theirs}, and session {} works in repository {repo}",
                    t.uid, ask.session
                )));
            }
        }
    }
    let states = work_state::all(&jkb_core::Conn::of(conn, meta), &[])?;
    // A send goes to a running session on purpose, and may go to the plan's own launched session:
    // the sessions launched on the work are not in the way, only what other sessions hold.
    let mut detail = InFlight {
        active: Vec::new(),
        claimed: Vec::new(),
        waiting: Vec::new(),
        sessions: Vec::new(),
    };
    for t in &tasks {
        match states.get(&t.id) {
            Some(WorkState::Active { who }) => {
                if let Some(w) = who.iter().find(|w| w.session != ask.session) {
                    detail.active.push((t.uid.clone(), w.clone()));
                }
            }
            Some(WorkState::Claimed { holder, .. })
                if holder.session.as_deref() != Some(ask.session.as_str())
                    && holder.session_state != HolderSession::Ended =>
            {
                detail.claimed.push((t.uid.clone(), holder.clone()));
            }
            _ => detail.waiting.push(t.uid.clone()),
        }
    }
    if !detail.active.is_empty() || !detail.claimed.is_empty() {
        return Err(designs::in_flight(conn, detail, "another session is on it"));
    }
    let sent = assignments::send(
        conn,
        meta,
        &ask.session,
        &tasks,
        ask.note.as_deref(),
        by,
        now,
    )?;
    Ok(SendAnswer {
        request: jkb_core::exec_delivery::Ref::Request(sent.delivery).wire_id(),
        tasks: tasks
            .into_iter()
            .map(|t| t.uid)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        text: sent.text,
    })
}

/// `task.decline`: `session` declines task `uid`, for `reason`. `false` when it was not sent to that
/// session (or no longer is).
///
/// # Errors
/// [`ErrorCode::NotFound`] for an unknown task, [`ErrorCode::Invalid`] for an empty reason, or a
/// database error.
pub fn decline(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    uid: &str,
    reason: &str,
) -> Result<bool, ApiError> {
    if reason.trim().is_empty() {
        return Err(invalid(
            "say why it is declined: the operator reads the reason",
        ));
    }
    let id = jkb_core::task::resolve_ref(conn, uid)?
        .ok_or_else(|| ApiError::with_code(ErrorCode::NotFound, format!("no task `{uid}`")))?;
    Ok(assignments::decline(conn, meta, id, session, reason)?)
}
