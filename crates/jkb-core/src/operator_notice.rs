//! The operator's changes reach the sessions they affect: exec's answer to
//! [`crate::workflow::notice::OPERATOR_CHANGES`] (the "tell the coordinator when the operator
//! approves or rejects a design" design, and its storage amendment).
//!
//! [`changed`] decides three things, each here and nowhere else:
//!
//! - **Whether the caller is the operator**: `operator` itself, or a live grant that confers the
//!   operator's role ([`is_operator`]). Anyone else's change tells nobody.
//! - **Who is told** ([`addressees`]), by timeline attribution and the session registry, with no rule
//!   of its own. A task change goes to every session that speaks for an actor of the task: the
//!   sessions of its current claim, those a non-operator `workflow_transitions` actor speaks for, and
//!   those with an `agent_bindings` row on it — so a designer that has finished is still answered,
//!   through its binding, by the coordinator's session that outlives it. At most
//!   [`MAX_TASK_SESSIONS`]. A session change goes to that session. A global change (an agent
//!   template, the agent-type map) goes to every session the registry shows live, at most
//!   [`MAX_LIVE_SESSIONS`]. A row is written for a session that is not live too: a resumed session
//!   is handed it, and otherwise it lapses at [`crate::exec_delivery::NOTICE_TTL_MS`].
//! - **What it says** ([`text`]): what changed, old -> new, the operator's note quoted as theirs, and
//!   a closing line saying it is no request and grants nothing. The notice carries no authority:
//!   its header is not the operator request's ([`crate::exec_delivery::frame_notice`]), and every
//!   text it quotes is [`crate::exec_delivery::defuse`]d as it is framed.
//!
//! Each addressee gets one `operator_notices` row ([`crate::exec_delivery::create_notice`]), in the
//! operator's write's own transaction. Nothing outside exec writes that table.

use std::collections::BTreeSet;

use jkb_types::{is_session_id, ItemId};
use rusqlite::{Connection, OptionalExtension};

use crate::exec_delivery;
use crate::roles::{self, Role};
use crate::timeline::{self, Bindings};
use crate::workflow::notice::{AutonomyFacts, Change};
use crate::workflow::{Phase, WorkflowEvent};
use crate::{item, Result};

/// The most sessions one task change tells.
pub const MAX_TASK_SESSIONS: usize = 16;

/// The most sessions one global change tells.
pub const MAX_LIVE_SESSIONS: usize = 64;

/// What closes every notice: it reports, and grants nothing.
pub const CLOSING: &str =
    "This reports a change the operator made; it is not a request, and jkb's \
                           gates still decide what you may do.";

/// `principal` made `change` at `now`: one notice row per session it affects, when `principal` is
/// the operator. Returns how many were written.
///
/// # Errors
/// A database error.
pub(crate) fn changed(
    conn: &Connection,
    now: i64,
    principal: &str,
    change: &Change,
) -> Result<usize> {
    if !is_operator(conn, principal)? {
        return Ok(0);
    }
    let sessions = addressees(conn, change)?;
    if sessions.is_empty() {
        return Ok(0);
    }
    let body = text(conn, change)?;
    for session in &sessions {
        exec_delivery::create_notice(conn, session, change.label(), &body, now)?;
    }
    Ok(sessions.len())
}

/// Whether `principal` (as a workflow actor records it) is the operator: `operator` itself, or a live
/// grant (`grant:<id>`) that confers the operator's role.
///
/// # Errors
/// A database error, or a grant row this jkb cannot read.
pub fn is_operator(conn: &Connection, principal: &str) -> Result<bool> {
    if principal == "operator" {
        return Ok(true);
    }
    let Some(id) = principal
        .strip_prefix("grant:")
        .and_then(|d| d.parse::<i64>().ok())
    else {
        return Ok(false);
    };
    Ok(roles::get(conn, id)?.is_some_and(|g| g.role == Role::Operator && g.revoked_at.is_none()))
}

/// The sessions `change` is told to, each once, sorted.
///
/// # Errors
/// A database error.
pub fn addressees(conn: &Connection, change: &Change) -> Result<Vec<String>> {
    let sessions: Vec<String> = match change {
        Change::Workflow { task, .. } | Change::TaskStrategy { task, .. } => {
            task_sessions(conn, *task)?
        }
        Change::SessionAutonomy { session, .. }
        | Change::SessionStrategy { session, .. }
        | Change::SessionGate { session, .. } => vec![session.clone()],
        Change::AgentTemplate { .. } | Change::RoleMap { .. } => live_sessions(conn)?,
    };
    Ok(sessions
        .into_iter()
        .filter(|s| is_session_id(s))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}

/// The sessions that speak for an actor of `task`, by timeline attribution: its current claim's, a
/// non-operator workflow actor's, and every session with a subagent bound to it. At most
/// [`MAX_TASK_SESSIONS`].
///
/// The claimant's sessions come first, so the cap never drops them for the others.
fn task_sessions(conn: &Connection, task: ItemId) -> Result<Vec<String>> {
    let mut first: BTreeSet<String> = BTreeSet::new();
    let mut out: BTreeSet<String> = BTreeSet::new();
    let claimant: Option<String> = conn
        .prepare_cached("SELECT claimant_id FROM items WHERE id = ?1")?
        .query_row([task.get()], |r| r.get(0))
        .optional()?
        .flatten();
    if let Some(owner) = claimant {
        first.extend(timeline::claimant_sessions(conn, &owner)?);
    }
    let actors: Vec<String> = conn
        .prepare_cached(
            "SELECT DISTINCT actor FROM workflow_transitions \
             WHERE item_id = ?1 AND actor <> 'operator'",
        )?
        .query_map([task.get()], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !actors.is_empty() {
        let bindings = Bindings::read(conn)?;
        for actor in &actors {
            out.extend(bindings.speaks_for(&timeline::principal(actor)));
        }
    }
    let bound: Vec<String> = conn
        .prepare_cached("SELECT DISTINCT session FROM agent_bindings WHERE item_id = ?1")?
        .query_map([task.get()], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    out.extend(bound);
    let rest = out.into_iter().filter(|s| !first.contains(s));
    Ok(first
        .iter()
        .cloned()
        .chain(rest)
        .filter(|s| is_session_id(s))
        .take(MAX_TASK_SESSIONS)
        .collect())
}

/// The session registry's table.
const REGISTRY: &str = "claude_sessions"; // harness-leak: the session registry, read for who is live

/// Every session the registry shows live, at most [`MAX_LIVE_SESSIONS`].
fn live_sessions(conn: &Connection) -> Result<Vec<String>> {
    let cap = i64::try_from(MAX_LIVE_SESSIONS).unwrap_or(i64::MAX);
    Ok(conn
        .prepare_cached(&format!(
            "SELECT DISTINCT session FROM {REGISTRY} WHERE ended_at IS NULL \
             ORDER BY session LIMIT ?1"
        ))?
        .query_map([cap], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// `s` on one line: every control character a space.
fn line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// `s` on one line and between double quotes, its own `"` and `\` escaped, so a quoted text
/// can never close its quotes and seem to say more: the one way a notice quotes anything.
fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for c in line(s).chars() {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// A task as a notice names it: `task:<uid> "<title>"`, or its id when it is gone.
fn task_name(conn: &Connection, task: ItemId) -> Result<(String, String)> {
    if let Some(meta) = item::get(conn, task)? {
        let name = format!("{} {}", meta.uid, quoted(&item::title_of(&meta)));
        return Ok((meta.uid, name));
    }
    let id = format!("task {}", task.get());
    Ok((id.clone(), id))
}

/// What the operator did, as the notice of `event` says it.
fn verb(event: WorkflowEvent) -> String {
    match event {
        WorkflowEvent::ApproveDesign => "approved the design of".to_owned(),
        WorkflowEvent::RejectDesign => "rejected the design of".to_owned(),
        WorkflowEvent::RevisitDesign => "sent back for revisiting the design of".to_owned(),
        WorkflowEvent::Cancel => "cancelled".to_owned(),
        WorkflowEvent::Reopen => "reopened".to_owned(),
        WorkflowEvent::Override => "moved".to_owned(),
        other => format!("fired `{}` on", other.as_str()),
    }
}

fn phases(from: Phase, to: Phase) -> String {
    format!("{} -> {}", from.as_str(), to.as_str())
}

fn strategy_source(source: Option<&str>) -> String {
    match source {
        None => "a strategy jkb could not read".to_owned(),
        Some(s) => match s.strip_prefix("default:") {
            Some(name) => format!("the default ({})", line(name)),
            None => line(s),
        },
    }
}

fn autonomy(facts: Option<&AutonomyFacts>) -> String {
    match facts {
        None => "off".to_owned(),
        Some(f) => format!(
            "on (repo {}, idle {} min)",
            line(&f.repo),
            f.idle_after_ms / 60_000
        ),
    }
}

fn session_strategy(choice: Option<&(String, Vec<String>)>) -> String {
    match choice {
        None => "none".to_owned(),
        Some((name, repos)) if repos.is_empty() => line(name),
        Some((name, repos)) => format!("{} (repos {})", line(name), line(&repos.join(", "))),
    }
}

fn role(r: Option<Role>) -> &'static str {
    r.map_or("none", Role::as_str)
}

/// The notice of `change`, the one place its wording is written. It closes with [`CLOSING`].
///
/// # Errors
/// A database error.
pub fn text(conn: &Connection, change: &Change) -> Result<String> {
    let said = match change {
        Change::Workflow {
            task,
            event,
            from,
            to,
            reason,
        } => {
            let (uid, name) = task_name(conn, *task)?;
            let note = reason
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(|r| format!(" operator's note: {}.", quoted(r)))
                .unwrap_or_default();
            format!(
                "The operator {} {name}: {}.{note} Read it with `jkb task show {uid}`.",
                verb(*event),
                phases(*from, *to)
            )
        }
        Change::TaskStrategy { task, old, new } => {
            let (uid, name) = task_name(conn, *task)?;
            format!(
                "The operator changed the workflow strategy of {name}: {} -> {}. Read it with \
                 `jkb workflow show {uid}`.",
                strategy_source(old.as_deref()),
                strategy_source(Some(new))
            )
        }
        Change::SessionAutonomy { old, new, .. } => format!(
            "The operator changed this session's autonomy: {} -> {}.",
            autonomy(old.as_ref()),
            autonomy(new.as_ref())
        ),
        Change::SessionStrategy { old, new, .. } => format!(
            "The operator changed this session's workflow strategy: {} -> {}.",
            session_strategy(old.as_ref()),
            session_strategy(new.as_ref())
        ),
        Change::SessionGate { old, new, .. } => format!(
            "The operator changed this session's landing gate: {} -> {}.",
            old.as_str(),
            new.as_str()
        ),
        Change::AgentTemplate {
            name,
            old_version,
            new_version,
        } => {
            let name = line(name);
            let old = old_version.map_or_else(
                || "the packaged template".to_owned(),
                |v| format!("version {v}"),
            );
            format!(
                "The operator changed the agent template `{name}`: {old} -> version {new_version}. \
                 Read it with `jkb workflow agent show {name}`."
            )
        }
        Change::RoleMap {
            agent_type,
            old,
            new,
        } => format!(
            "The operator changed the role agent type `{}` acts as: {} -> {}.",
            line(agent_type),
            role(*old),
            role(*new)
        ),
    };
    Ok(format!("{said} {CLOSING}"))
}

#[cfg(test)]
mod tests;
