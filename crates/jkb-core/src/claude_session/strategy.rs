//! A session's strategy for its new work (the Sessions design, "A session has a strategy for its new
//! work, and the operator sets it here").
//!
//! The operator, and only the operator, chooses a strategy for one session ([`set`]). Choosing:
//! - records it on the session (`claude_session_strategies`, changelogged; "App default" deletes the
//!   row);
//! - pins it at once to every task the session holds that has not landed ([`changes`] names them,
//!   and what each runs now, for the confirmation a client shows first);
//! - pins it later to each task the session or any of its agents files or claims that has no
//!   strategy of its own yet ([`inherit`], [`inherit_on_claim`]).
//!
//! **Which session a later pin is for is decided by who vouched for the call, never by a string the
//! caller sent.** A claim's owner is the caller's to write, so a session's agent could name another
//! session's worktree, or another session's subagent, as the owner. [`inherit_on_claim`] therefore
//! takes the caller's [`Vouch`]: a harness ticket's session inherits only a claim the owner
//! attributes to that same session; only the operator's own call may let the owner decide.
//!
//! It never pins a task another session holds, a landed (or cancelled) one, or one whose strategy
//! the operator pinned by hand ([`PinFrom::Operator`]) — whenever that pin was made, before or after
//! any session's: the Sessions tab promises "tasks you pinned by hand are never moved", and a hand pin
//! made before any session pin was once moved by the next choice. A pin is a `workflow_transitions`
//! row (event [`wf::SESSION_STRATEGY_EVENT`]), so [`wf::PinFrom`] can say where each task's strategy
//! came from.
//!
//! **Permission is checked here, in the callee**, as [`wf::set_strategy`] checks it: no op or verb
//! can choose a session's strategy without the operator's role.

use jkb_fsm::State as _;
use jkb_types::{Error as TypeError, ItemId, TaskStatus};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use crate::changelog::{self, Entity, Op};
use crate::notify::check_session;
use crate::roles::Role;
use crate::workflow::store::{self as wf, Actor, PinFrom};
use crate::workflow::strategy::StrategySpec;
use crate::{item, timeline, Error, Result, WriteMeta};

/// What `session` chose for its new work: a strategy name, or `None` for the app default.
///
/// # Errors
/// A database error.
pub fn get(conn: &Connection, session: &str) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT strategy FROM claude_session_strategies WHERE session = ?1")?
        .query_row([session], |r| r.get(0))
        .optional()?)
}

/// A task a choice changes: what it runs now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The task.
    pub id: ItemId,
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The strategy it runs now (a preset, or `name@version`).
    pub from: String,
    /// Where that came from.
    pub from_source: PinFrom,
}

/// The spec a choice pins and the source it is recorded under: `strategy` resolved, or the current
/// default (`default:<name>`) for `None`.
fn target(conn: &Connection, strategy: Option<&str>) -> Result<(String, StrategySpec)> {
    if let Some(name) = strategy {
        return wf::resolve_strategy(conn, name);
    }
    let (name, spec) = wf::default_strategy(conn)?;
    Ok((format!("default:{name}"), spec))
}

/// The name a source is shown by: `default:<name>` is `<name>`.
fn shown(source: &str) -> &str {
    source.strip_prefix("default:").unwrap_or(source)
}

/// The tasks choosing `strategy` (`None`: the app default) for `session` would pin now, each with
/// what it runs: every task the session holds that no other session holds, that has not landed or
/// been cancelled, whose strategy the operator did not pin by hand, and that does not already run
/// exactly that. A task whose stored strategy cannot be read is left alone (the Rules view shows it
/// apart, with the reason).
///
/// # Errors
/// [`Error::Types`] for a malformed session id or an unknown strategy; a database error.
pub fn changes(conn: &Connection, session: &str, strategy: Option<&str>) -> Result<Vec<Change>> {
    changes_from(conn, session, strategy, None)
}

/// [`changes`], limited to the tasks that run `only` now (a preset's name, or `name@version`) when
/// it is given: what moving one *Tasks on other rules* group onto the session's strategy changes,
/// and nothing of the session's other tasks.
///
/// # Errors
/// As [`changes`].
pub fn changes_from(
    conn: &Connection,
    session: &str,
    strategy: Option<&str>,
    only: Option<&str>,
) -> Result<Vec<Change>> {
    check_session(session)?;
    let (source, spec) = target(conn, strategy)?;
    let spec_json = spec.to_json()?;
    let to = match strategy {
        Some(_) => PinFrom::Session(session.to_owned()),
        None => PinFrom::Default,
    };
    let holds = timeline::holds_of(conn, session)?;
    let ids: Vec<ItemId> = holds.iter().map(|h| h.id).collect();
    let metas = item::get_many(conn, &ids)?;
    let mut out = Vec::new();
    for h in holds.iter().filter(|h| !h.elsewhere) {
        let Some(meta) = metas.get(&h.id) else {
            continue;
        };
        if TaskStatus::is_terminal_str(meta.status.as_deref()) {
            continue;
        }
        let cur = match wf::current(conn, h.id) {
            Ok(c) => c,
            Err(Error::Types(_)) => continue,
            Err(e) => return Err(e),
        };
        let from_source = cur.from();
        if cur.phase.is_settled() || from_source == PinFrom::Operator {
            continue;
        }
        if only.is_some_and(|o| o != shown(&cur.source)) {
            continue;
        }
        if from_source == to && cur.source == source && cur.spec.to_json()? == spec_json {
            continue;
        }
        out.push(Change {
            id: h.id,
            uid: meta.uid.clone(),
            title: item::title_of(meta),
            from: shown(&cur.source).to_owned(),
            from_source,
        });
    }
    Ok(out)
}

/// The operator chooses `strategy` for `session`'s work (`None`: "App default", which clears the
/// choice), and it is pinned at once to the tasks [`changes`] names, which are returned.
///
/// # Errors
/// [`Error::Types`] for a caller without the operator's role, a malformed session id or an unknown
/// strategy; a database error.
pub fn set(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    strategy: Option<&str>,
    actor: &Actor,
) -> Result<Vec<Change>> {
    set_from(conn, meta, session, strategy, None, actor)
}

/// [`set`], pinning only the tasks that run `only` now when it is given ([`changes_from`]). The
/// session's choice is recorded as [`set`] records it.
///
/// # Errors
/// As [`set`].
pub fn set_from(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    strategy: Option<&str>,
    only: Option<&str>,
    actor: &Actor,
) -> Result<Vec<Change>> {
    if !actor.roles.contains(&Role::Operator) {
        return Err(Error::Types(TypeError::Validation(
            "only the operator chooses a session's workflow strategy — a session choosing a laxer \
             one for its own work is what the strategy exists to prevent"
                .to_owned(),
        )));
    }
    let strategy = strategy.map(str::trim).filter(|s| !s.is_empty());
    let only = only.map(str::trim).filter(|s| !s.is_empty());
    let changed = changes_from(conn, session, strategy, only)?;
    record(conn, meta, session, strategy)?;
    let (source, spec) = target(conn, strategy)?;
    for c in &changed {
        wf::pin_for_session(conn, meta, c.id, session, &source, &spec)?;
    }
    Ok(changed)
}

/// The session's row, written or deleted, with its changelog entry.
fn record(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    strategy: Option<&str>,
) -> Result<()> {
    let before: Option<(i64, String, String)> = conn
        .prepare_cached(
            "SELECT id, strategy, set_at FROM claude_session_strategies WHERE session = ?1",
        )?
        .query_row([session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    match (strategy, before) {
        (None, None) => {}
        (None, Some((id, was, at))) => {
            conn.prepare_cached("DELETE FROM claude_session_strategies WHERE id = ?1")?
                .execute([id])?;
            changelog::append(
                conn,
                meta,
                Op::Delete,
                Entity::ClaudeSessionStrategies,
                &id.to_string(),
                Some(&json!({ "id": id, "session": session, "strategy": was, "set_at": at })),
                None,
            )?;
        }
        (Some(name), before) => {
            let (id, at): (i64, String) = conn
                .prepare_cached(
                    "INSERT INTO claude_session_strategies (session, strategy, set_at)
                     VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
                     ON CONFLICT(session) DO UPDATE SET strategy = excluded.strategy,
                         set_at = excluded.set_at
                     RETURNING id, set_at",
                )?
                .query_row(params![session, name], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let before = before.map(|(_, was, at)| json!({ "strategy": was, "set_at": at }));
            changelog::upsert(
                conn,
                meta,
                Entity::ClaudeSessionStrategies,
                &id.to_string(),
                before.as_ref(),
                Some(&json!({ "strategy": name, "set_at": at })),
            )?;
        }
    }
    Ok(())
}

/// Pin `session`'s strategy to `task`, which the session (or one of its agents) just filed or
/// claimed, when the session has one and the task has no strategy of its own yet. Returns whether it
/// pinned. A choice that no longer resolves (a stored spec this binary cannot read) pins nothing:
/// the task runs the default, as it would have, rather than its filing or claim being refused.
///
/// # Errors
/// A database error.
pub fn inherit(conn: &Connection, meta: &WriteMeta, session: &str, task: ItemId) -> Result<bool> {
    let Some(name) = get(conn, session)? else {
        return Ok(false);
    };
    let pinned: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM workflow_transitions
                             WHERE item_id = ?1 AND spec IS NOT NULL)",
        )?
        .query_row([task.get()], |r| r.get(0))?;
    if pinned {
        return Ok(false);
    }
    let (source, spec) = match wf::resolve_strategy(conn, &name) {
        Ok(r) => r,
        Err(Error::Types(_)) => return Ok(false),
        Err(e) => return Err(e),
    };
    match wf::pin_for_session(conn, meta, task, session, &source, &spec) {
        Ok(()) => Ok(true),
        // A stored phase this binary cannot read: left alone, as above.
        Err(Error::Types(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Who vouched for a call that may have claimed a task: what decides whose strategy it inherits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vouch {
    /// A harness ticket of this Claude Code session (its main agent or one of its subagents).
    Session(String),
    /// The operator's own call: nobody's session is vouched for, so the claim's owner names it.
    Operator,
    /// Anyone else (a grant token): no session, so nothing is inherited.
    Nobody,
}

/// [`inherit`] for `task` once a call vouched for by `vouch` has claimed it: the session the ticket
/// names, and only when the claim now held is attributed to that session (its worktree claim, or a
/// subagent bound in it) — an owner naming another session pins nothing. For the operator, the one
/// session the claim's owner speaks for, when exactly one does.
///
/// # Errors
/// A database error.
pub fn inherit_on_claim(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    vouch: &Vouch,
) -> Result<bool> {
    if *vouch == Vouch::Nobody {
        return Ok(false);
    }
    let Some(owner) = crate::claim::holder(conn, task)? else {
        return Ok(false);
    };
    let sessions = timeline::claimant_sessions(conn, &owner)?;
    match vouch {
        Vouch::Session(s) if sessions.contains(s) => inherit(conn, meta, s, task),
        Vouch::Operator => match sessions.as_slice() {
            [session] => inherit(conn, meta, session, task),
            _ => Ok(false),
        },
        Vouch::Session(_) | Vouch::Nobody => Ok(false),
    }
}

#[cfg(test)]
mod tests;
