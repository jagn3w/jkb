//! `timeline.*`: the Executions tab's lifecycle timeline, read from facts jkb already records
//! ([`jkb_core::timeline`] does every join).
//!
//! Five reads, all [`crate::rbac::OpPermission::Read`] and in the agent read set, so they are served
//! on the reader: the sessions at work (`timeline.sessions`), one session's tasks and events
//! (`timeline.session`), one task's path with its strategy's graph (`timeline.task`), a plan's
//! progress over time (`timeline.plan`), and sessions named by their work with their holds and agents
//! (`session.summary`, the Sessions workspace's header and *Agents & rules*). No topic carries
//! transitions: an app re-reads on demand.

use jkb_core::timeline::{
    self as core, LiveAgent, Overview, PlanTimeline, SessionCard, SessionHint, SessionTimeline,
    TaskTimeline,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::workflows::{self, GraphView};
use crate::ApiError;

/// `timeline.task`'s answer: the task's timeline, and the machines of the strategy its newest
/// pinning row names (`workflow.graph` for the task) to draw its path over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskView {
    /// The timeline.
    pub timeline: TaskTimeline,
    /// Its strategy's machines.
    pub graph: GraphView,
}

/// `timeline.sessions`, judged at `now_ms`.
///
/// # Errors
/// A database error.
pub fn sessions(conn: &Connection, now_ms: i64) -> Result<Overview, ApiError> {
    Ok(core::sessions(conn, now_ms)?)
}

/// Which page of a session's events `timeline.session` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPage<'a> {
    /// Oldest first, after the cursor (the first page when `None`): the five logged sources.
    After(Option<&'a str>),
    /// Newest first, before the cursor (the newest page when `None`), with the session's run
    /// requests and design prompt among them; at most the limit's events when one is asked
    /// ([`core::session_newest_limited`]), else a whole page.
    Before(Option<&'a str>, Option<usize>),
}

impl<'a> SessionPage<'a> {
    /// The page a request's `after`, `before`, `newest` and `limit` ask for: `before` or `newest`
    /// pages newest first, and neither may be asked with `after`, which pages the other way; `limit`
    /// shortens only a newest-first page.
    ///
    /// # Errors
    /// [`crate::ErrorCode::Invalid`] for `after` with `before` or `newest`, or `limit` on an
    /// oldest-first page.
    pub fn of(
        after: Option<&'a str>,
        before: Option<&'a str>,
        newest: bool,
        limit: Option<usize>,
    ) -> Result<Self, ApiError> {
        match (after, before.is_some() || newest) {
            (Some(_), true) => Err(ApiError::with_code(
                crate::ErrorCode::Invalid,
                "`after` pages oldest first, and `before`/`newest` newest first: ask one",
            )),
            (_, false) if limit.is_some() => Err(ApiError::with_code(
                crate::ErrorCode::Invalid,
                "`limit` shortens a newest-first page: ask it with `newest` or `before`",
            )),
            (after, false) => Ok(Self::After(after)),
            (None, true) => Ok(Self::Before(before, limit)),
        }
    }
}

/// `timeline.session`, one page, judged at `now_ms`.
///
/// # Errors
/// [`crate::ErrorCode::Invalid`] for a malformed session id or cursor; a database error.
pub fn session(
    conn: &Connection,
    session: &str,
    page: SessionPage<'_>,
    now_ms: i64,
) -> Result<SessionTimeline, ApiError> {
    Ok(match page {
        SessionPage::After(after) => core::session(conn, session, after, now_ms)?,
        SessionPage::Before(before, limit) => core::session_newest_limited(
            conn,
            session,
            before,
            limit.unwrap_or(core::PAGE_CAP),
            now_ms,
        )?,
    })
}

/// `timeline.task`, one page after `after`.
///
/// # Errors
/// [`crate::ErrorCode::NotFound`] for no such task, [`crate::ErrorCode::Invalid`] for a malformed
/// cursor; a stored strategy this binary cannot read; a database error.
pub fn task(conn: &Connection, uid: &str, after: Option<&str>) -> Result<TaskView, ApiError> {
    let timeline = core::task(conn, uid, after)?;
    let graph = workflows::graph(conn, Some(&timeline.uid), None)?;
    Ok(TaskView { timeline, graph })
}

/// `timeline.plan`.
///
/// # Errors
/// [`crate::ErrorCode::NotFound`] or [`crate::ErrorCode::Invalid`] for an unknown plan; a database
/// error.
pub fn plan(conn: &Connection, uid: &str) -> Result<PlanTimeline, ApiError> {
    Ok(core::plan(conn, uid)?)
}

/// `session.summary`: each named session — every live one for none — called by its work, with the
/// tasks it holds (phase and strategy) and its agents (role and bound task), judged at `now_ms`.
/// `live` is the harness tickets live now ([`crate::rbac::Tickets::acting`]).
///
/// # Errors
/// [`crate::ErrorCode::Invalid`] for a malformed session id or too many sessions; a database error.
pub fn summary(
    conn: &Connection,
    sessions: &[SessionHint],
    live: &[LiveAgent],
    now_ms: i64,
) -> Result<Vec<SessionCard>, ApiError> {
    Ok(core::summaries(conn, sessions, live, now_ms)?)
}

/// A task a `session.strategy` pins (or, previewed, would pin), and what it ran before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyChange {
    /// The task.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The strategy it ran: a preset, or `name@version`.
    pub from: String,
    /// Where that came from: `default`, `session` or `operator`
    /// ([`jkb_core::workflow::store::PinFrom`]).
    pub from_source: String,
    /// The session whose strategy it was, when `from_source` is `session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
}

impl From<jkb_core::claude_session::strategy::Change> for StrategyChange {
    fn from(c: jkb_core::claude_session::strategy::Change) -> Self {
        use jkb_core::workflow::store::PinFrom;
        Self {
            uid: c.uid,
            title: c.title,
            from: c.from,
            from_source: c.from_source.as_str().to_owned(),
            from_session: match c.from_source {
                PinFrom::Session(s) => Some(s),
                PinFrom::Default | PinFrom::Operator => None,
            },
        }
    }
}
