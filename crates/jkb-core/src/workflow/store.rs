//! A task's workflow in the database: the log, the strategy it runs, the facts its guards read, and
//! the one seam through which it moves ([`fire`] / [`observe`]).
//!
//! Like [`crate::transition`], the history is append-only and makes no claim about the present: the
//! current phase is the latest row's `to_phase`, the current strategy the latest row carrying a
//! spec. **Permission is checked here, in the callee** — [`fire`] and [`observe`] take the caller's
//! roles and ask the task's strategy — so no op, CLI verb or future caller can move a workflow
//! without asking.

use std::collections::BTreeSet;

use jkb_fsm::{Event as _, Fact, Outcome, Reconciliation, State as _};
use jkb_rbac::Decision;
use jkb_types::{Error as TypeError, ItemId, TaskStatus};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use super::strategy::{self, AreaScope, StrategySpec, DEFAULT_PRESET};
use super::{Phase, WorkflowEvent, WorkflowFacts};
use crate::roles::{self, Role};
use crate::store::WriteMeta;
use crate::{item, transition, Error, Result};

pub use crate::reviews::{rounds_in, Round, FACET_AREA};

/// The name of the strategy definition that, when defined, replaces [`DEFAULT_PRESET`].
pub const DEFAULT_DEFINITION: &str = "default";

fn invalid(msg: impl Into<String>) -> Error {
    Error::Types(TypeError::Validation(msg.into()))
}

// -------------------------------------------------------------------------------------------
// Review rounds
// -------------------------------------------------------------------------------------------

/// The review namespaces recorded against `task`, in recording order ([`crate::reviews`]).
///
/// # Errors
/// A database error.
pub fn review_namespaces(conn: &Connection, task: ItemId) -> Result<Vec<String>> {
    Ok(crate::reviews::state(conn, task)?.namespaces)
}

/// The rounds recorded against `task`, oldest first.
///
/// # Errors
/// A database error.
pub fn rounds(conn: &Connection, task: ItemId) -> Result<Vec<Round>> {
    rounds_in(conn, &review_namespaces(conn, task)?)
}

/// Whether the newest `n` rounds all found must-fixes in a shared area, at `scope`.
#[must_use]
pub fn repeated(rounds: &[Round], n: u32, scope: AreaScope) -> bool {
    let n = n as usize;
    if n < 2 || rounds.len() < n {
        return false;
    }
    let key = |a: &str| -> String {
        match scope {
            AreaScope::File => a.to_owned(),
            AreaScope::Directory => a.rsplit_once('/').map_or("", |(d, _)| d).to_owned(),
        }
    };
    let recent = &rounds[rounds.len() - n..];
    if recent.iter().any(|r| r.must_fix == 0) {
        return false;
    }
    let mut shared: BTreeSet<String> = recent[0].areas.iter().map(|a| key(a)).collect();
    for r in &recent[1..] {
        let these: BTreeSet<String> = r.areas.iter().map(|a| key(a)).collect();
        shared = shared.intersection(&these).cloned().collect();
    }
    !shared.is_empty()
}

// -------------------------------------------------------------------------------------------
// Strategy definitions
// -------------------------------------------------------------------------------------------

/// Define (or redefine) the strategy `name` as `spec`, described by `describe` (one sentence on
/// why to choose it), returning its new version. Redefining appends; a task that pinned an earlier
/// version keeps it, and each version keeps its own description.
///
/// # Errors
/// [`Error::Types`] for a malformed name, an empty or over-long description
/// ([`super::validate_describe`]) or an invalid spec, or a database error.
pub fn define(
    conn: &Connection,
    _meta: &WriteMeta,
    name: &str,
    describe: &str,
    spec: &StrategySpec,
) -> Result<i64> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(invalid(format!(
            "a strategy name of 1 to 64 letters, digits, `-` and `_` (got `{name}`)"
        )));
    }
    if strategy::preset(name).is_some() {
        return Err(invalid(format!(
            "`{name}` is a preset; define a strategy under another name (`--from {name}` starts \
             from it)"
        )));
    }
    super::validate_describe(describe)?;
    spec.validate()?;
    let version: i64 = conn
        .prepare_cached(
            "INSERT INTO workflow_strategies (name, version, spec, defined_at, describe)
             VALUES (?1, (SELECT coalesce(max(version), 0) + 1 FROM workflow_strategies WHERE name = ?1),
                     ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?3)
             RETURNING version",
        )?
        .query_row(params![name, spec.to_json()?, describe], |r| r.get(0))?;
    Ok(version)
}

/// The spec `name` resolves to: an operator definition (its newest version) or a preset.
///
/// # Errors
/// [`Error::Types`] for an unknown name or an unreadable stored spec.
pub fn resolve_strategy(conn: &Connection, name: &str) -> Result<(String, StrategySpec)> {
    let defined: Option<(i64, String)> = conn
        .prepare_cached(
            "SELECT version, spec FROM workflow_strategies WHERE name = ?1
             ORDER BY version DESC LIMIT 1",
        )?
        .query_row([name], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((version, json)) = defined {
        return Ok((format!("{name}@{version}"), StrategySpec::from_json(&json)?));
    }
    if let Some(spec) = strategy::preset(name) {
        return Ok((name.to_owned(), spec));
    }
    Err(invalid(format!(
        "no strategy `{name}` (presets: {}; `jkb workflow strategies` lists definitions)",
        strategy::PRESETS
            .iter()
            .map(|p| p.name)
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

/// The spec `name` resolves to, where `name` may also be one exact definition version
/// (`name@version`, as [`resolve_strategy`] and [`current`] name a definition): that version's spec,
/// even after a newer one is defined. A bare name is [`resolve_strategy`]'s answer (the newest).
///
/// # Errors
/// [`Error::Types`] for an unknown name or version, or an unreadable stored spec.
pub fn resolve_version(conn: &Connection, name: &str) -> Result<(String, StrategySpec)> {
    let Some((base, version)) = name
        .rsplit_once('@')
        .and_then(|(b, v)| v.parse::<i64>().ok().map(|v| (b, v)))
    else {
        return resolve_strategy(conn, name);
    };
    let json: Option<String> = conn
        .prepare_cached("SELECT spec FROM workflow_strategies WHERE name = ?1 AND version = ?2")?
        .query_row(params![base, version], |r| r.get(0))
        .optional()?;
    match json {
        Some(json) => Ok((format!("{base}@{version}"), StrategySpec::from_json(&json)?)),
        None => Err(invalid(format!(
            "no strategy `{name}` (`jkb workflow strategies` lists definitions and their versions)"
        ))),
    }
}

/// One operator definition's newest version, as [`definitions`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    /// Its name.
    pub name: String,
    /// Its newest version.
    pub version: i64,
    /// That version's spec, as stored.
    pub spec: String,
    /// When that version was defined (RFC 3339, UTC).
    pub defined_at: String,
    /// That version's description; `None` for a version defined before descriptions were recorded
    /// (V032).
    pub describe: Option<String>,
}

/// Every operator definition's newest version, by name.
///
/// # Errors
/// A database error.
pub fn definitions(conn: &Connection) -> Result<Vec<Definition>> {
    let mut stmt = conn.prepare_cached(
        "SELECT name, version, spec, defined_at, describe FROM workflow_strategies w
         WHERE version = (SELECT max(version) FROM workflow_strategies w2 WHERE w2.name = w.name)
         ORDER BY name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Definition {
            name: r.get(0)?,
            version: r.get(1)?,
            spec: r.get(2)?,
            defined_at: r.get(3)?,
            describe: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What a strategy that records no description is described as: a definition written before
/// descriptions were recorded (V032) names its graph instead.
#[must_use]
pub fn undescribed(graph: super::GraphId) -> String {
    format!("No description recorded (graph: {})", graph.describe())
}

/// The one sentence a strategy source describes itself by, as [`current`]'s `source` names it: a
/// preset's own, a definition version's (`name@version`) as recorded, or `None` for a version that
/// recorded none, or a source naming no preset and no stored version. A `default:` prefix (a task
/// that pinned nothing) is read through to the strategy it names.
///
/// # Errors
/// A database error.
pub fn describe_of(conn: &Connection, source: &str) -> Result<Option<String>> {
    let name = source.strip_prefix("default:").unwrap_or(source);
    if let Some((base, version)) = name.rsplit_once('@') {
        if let Ok(version) = version.parse::<i64>() {
            return Ok(conn
                .prepare_cached(
                    "SELECT describe FROM workflow_strategies WHERE name = ?1 AND version = ?2",
                )?
                .query_row(params![base, version], |r| r.get::<_, Option<String>>(0))
                .optional()?
                .flatten());
        }
    }
    Ok(strategy::PRESETS
        .iter()
        .find(|p| p.name == name)
        .map(|p| p.describe.to_owned()))
}

/// The strategy a new task runs: the `default` definition if the operator made one, else
/// [`DEFAULT_PRESET`].
///
/// # Errors
/// [`Error::Types`] for a stored `default` this binary cannot read — refused, never replaced by the
/// preset, which would run the task under whatever the unreadable field was there to tighten — or a
/// database error.
pub fn default_strategy(conn: &Connection) -> Result<(String, StrategySpec)> {
    let defined: bool = conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM workflow_strategies WHERE name = ?1)")?
        .query_row([DEFAULT_DEFINITION], |r| r.get(0))?;
    resolve_strategy(
        conn,
        if defined {
            DEFAULT_DEFINITION
        } else {
            DEFAULT_PRESET
        },
    )
}

// -------------------------------------------------------------------------------------------
// The log
// -------------------------------------------------------------------------------------------

/// One row of a task's workflow history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRow {
    /// Row id, ascending with time.
    pub id: i64,
    /// When.
    pub at: String,
    /// The event (or `set_strategy`).
    pub event: String,
    /// From.
    pub from_phase: Option<String>,
    /// To.
    pub to_phase: String,
    /// The acting role.
    pub role: String,
    /// The acting principal.
    pub actor: String,
    /// The newest round's filing mark when this was written.
    pub round_mark: Option<i64>,
    /// The written reason, where the event takes one.
    pub reason: Option<String>,
    /// The resolved strategy, on rows that set one.
    pub spec: Option<String>,
    /// The facts the guard fired on.
    pub evidence: Option<String>,
}

/// A task's workflow history, oldest first.
///
/// # Errors
/// A database error.
pub fn history(conn: &Connection, task: ItemId) -> Result<Vec<WorkflowRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, at, event, from_phase, to_phase, role, actor, round_mark, reason, spec, evidence
         FROM workflow_transitions WHERE item_id = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([task.get()], |r| {
        Ok(WorkflowRow {
            id: r.get(0)?,
            at: r.get(1)?,
            event: r.get(2)?,
            from_phase: r.get(3)?,
            to_phase: r.get(4)?,
            role: r.get(5)?,
            actor: r.get(6)?,
            round_mark: r.get(7)?,
            reason: r.get(8)?,
            spec: r.get(9)?,
            evidence: r.get(10)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Where a task's workflow stands.
#[derive(Debug, Clone)]
pub struct Current {
    /// Its phase.
    pub phase: Phase,
    /// The strategy it runs.
    pub spec: StrategySpec,
    /// Where that strategy came from: the name it was pinned from, or `default:<name>` when the task
    /// has pinned nothing and runs the current default.
    pub source: String,
    /// Its history.
    pub history: Vec<WorkflowRow>,
}

/// The current phase of the row aliased `i` (an `items` row, or any row with its `id`), as one SQL
/// expression: the latest workflow row's `to_phase`, or `design` for a task with no workflow row yet.
///
/// **The one definition.** [`current`] reads a task's phase through it, and the query DSL's
/// `phase:`/`-phase:` terms ([`crate::query::Query::phases`]) match it, so the phase a query selects
/// on is the phase `jkb workflow show` prints. A row at the current phase (`pin_strategy`,
/// `set_strategy`) carries that phase as its `to_phase`, so the latest row is always right.
/// `idx_workflow_transitions_item (item_id, id)` serves the subquery.
pub(crate) const CURRENT_PHASE_SQL: &str =
    "coalesce((SELECT t.to_phase FROM workflow_transitions t \
     WHERE t.item_id = i.id ORDER BY t.id DESC LIMIT 1), 'design')";

/// `task`'s phase name through [`CURRENT_PHASE_SQL`]. The id is bound as a one-row `i`, not read
/// from `items`, so a history whose item was removed (the log has no cascade) still answers.
fn current_phase_name(conn: &Connection, task: ItemId) -> Result<String> {
    let sql = format!("SELECT {CURRENT_PHASE_SQL} FROM (SELECT ?1 AS id) i");
    Ok(conn
        .prepare_cached(&sql)?
        .query_row([task.get()], |r| r.get(0))?)
}

/// Where `task`'s workflow stands.
///
/// # Errors
/// [`Error::Types`] for a stored spec or phase this binary cannot read (refused, never ignored), or
/// a database error.
pub fn current(conn: &Connection, task: ItemId) -> Result<Current> {
    let history = history(conn, task)?;
    let name = current_phase_name(conn, task)?;
    let phase = Phase::parse(&name)
        .ok_or_else(|| invalid(format!("an unknown workflow phase `{name}`")))?;
    let pinned = history.iter().rev().find_map(|r| {
        r.spec
            .as_ref()
            .map(|s| (s.clone(), r.reason.clone().unwrap_or_default()))
    });
    let (spec, source) = if let Some((json, source)) = pinned {
        (StrategySpec::from_json(&json)?, source)
    } else {
        let (name, spec) = default_strategy(conn)?;
        (spec, format!("default:{name}"))
    };
    Ok(Current {
        phase,
        spec,
        source,
        history,
    })
}

impl Current {
    /// Who acts next on the task and what they do: the strategy's answer for its phase
    /// ([`StrategySpec::next_actor`]), except that a settled workflow whose task is back to work
    /// (`task_status` not terminal) waits on the operator's `reopen`, not on nothing. The one rule
    /// `workflow.show` and the work board ([`crate::board`]) both read.
    #[must_use]
    pub fn next_actor(&self, task_status: Option<&str>) -> (Role, &'static str) {
        if self.phase.is_settled() && !TaskStatus::is_terminal_str(task_status) {
            return (
                Role::Operator,
                "the task is back to work but its workflow is parked: `jkb workflow fire <uid> \
                 reopen`",
            );
        }
        self.spec.next_actor(self.phase)
    }

    /// Whether a row of the task's history pinned its strategy.
    #[must_use]
    pub fn pinned(&self) -> bool {
        self.history.iter().any(|r| r.spec.is_some())
    }

    /// Where the strategy it runs came from ([`PinFrom::of`]).
    #[must_use]
    pub fn from(&self) -> PinFrom {
        PinFrom::of(&self.history)
    }
}

/// The event of the row a session's strategy pins a task with
/// ([`crate::claude_session::strategy`]).
pub const SESSION_STRATEGY_EVENT: &str = "session_strategy";

/// The event of the row the operator pins a task with by hand ([`set_strategy`]).
pub const SET_STRATEGY_EVENT: &str = "set_strategy";

/// Where a task's strategy came from: what the Sessions tab's Rules blocks name ("app default",
/// "this session", "pinned by you").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinFrom {
    /// The app default: nothing pinned yet, a first move's pin of the default, or a session's choice
    /// of "App default".
    Default,
    /// A session's strategy, pinned to the task for that session.
    Session(String),
    /// The operator, by hand (`jkb workflow set`).
    Operator,
}

impl PinFrom {
    /// Read from a task's history: the newest row carrying a spec decides, as it decides the
    /// strategy itself ([`current`]).
    #[must_use]
    pub fn of(history: &[WorkflowRow]) -> Self {
        let Some(row) = history.iter().rev().find(|r| r.spec.is_some()) else {
            return Self::Default;
        };
        let default = row
            .reason
            .as_deref()
            .is_some_and(|r| r.starts_with("default:"));
        match row.event.as_str() {
            SET_STRATEGY_EVENT => Self::Operator,
            SESSION_STRATEGY_EVENT if !default => row
                .evidence
                .as_deref()
                .and_then(|e| serde_json::from_str::<serde_json::Value>(e).ok())
                .and_then(|e| e.get("session")?.as_str().map(str::to_owned))
                .map_or(Self::Default, Self::Session),
            _ => Self::Default,
        }
    }

    /// The stored word: `default`, `session` or `operator`.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Session(_) => "session",
            Self::Operator => "operator",
        }
    }
}

/// Whether the operator pinned `history`'s task by hand after a session's strategy pinned it: such a
/// task is never pinned by a session again (the Sessions design).
#[must_use]
pub fn hand_pinned_since_session(history: &[WorkflowRow]) -> bool {
    let session = history
        .iter()
        .rposition(|r| r.event == SESSION_STRATEGY_EVENT);
    let hand = history.iter().rposition(|r| r.event == SET_STRATEGY_EVENT);
    matches!((session, hand), (Some(s), Some(h)) if h > s)
}

/// Pin `task` to `spec` (resolved from `source`) for `session`: a row at the current phase, recorded
/// as the operator's choice (actor `operator`) with the session it was made for in its evidence
/// (`{"session": <id>}`), which [`PinFrom::of`] reads back. Not the session's own principal
/// (`session:<id>`): the session did not act, and its history and newest event would count it. The
/// caller decides whether the task may be pinned ([`crate::claude_session::strategy`]).
pub(crate) fn pin_for_session(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    session: &str,
    source: &str,
    spec: &StrategySpec,
) -> Result<()> {
    let phase = current(conn, task)?.phase;
    append(
        conn,
        meta,
        task,
        SESSION_STRATEGY_EVENT,
        Some(phase),
        phase,
        &Actor::operator(),
        Some(source),
        Some(&spec.to_json()?),
        Some(&json!({ "session": session }).to_string()),
    )
}

/// Who is acting on a workflow: the roles held, and the principal to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    /// The roles held.
    pub roles: Vec<Role>,
    /// The principal, as recorded (`operator`, `grant:<id>`, `<agent_type>@<agent_id>`).
    pub principal: String,
}

impl Actor {
    /// The operator.
    #[must_use]
    pub fn operator() -> Self {
        Self {
            roles: vec![Role::Operator],
            principal: "operator".to_owned(),
        }
    }

    fn role_label(&self) -> String {
        self.roles
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Gather the facts `task`'s guards read, at phase `current.phase`, under `current.spec`.
///
/// # Errors
/// A database error.
pub fn observe_facts(conn: &Connection, task: ItemId, current: &Current) -> Result<WorkflowFacts> {
    let meta = item::get(conn, task)?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("task {task}"))))?;
    let task_status = meta
        .status
        .as_deref()
        .and_then(TaskStatus::from_db_str)
        .unwrap_or_default();
    let landed = Fact::from(transition::landing(conn, task)?.live().is_some());
    let rounds = rounds(conn, task)?;
    let newest = rounds.last();
    // The mark on the row that last took the task INTO review: a round filed after it is new.
    let entered_review = current
        .history
        .iter()
        .rev()
        .find(|r| {
            r.to_phase == Phase::Review.as_str()
                && r.from_phase.as_deref() != Some(Phase::Review.as_str())
        })
        .map(|r| r.round_mark.unwrap_or(0));
    let new_round = match (entered_review, newest) {
        (Some(mark), Some(r)) => Fact::from(r.filed > mark),
        _ => Fact::No,
    };
    let area = current.spec.attributes.repeated_area;
    Ok(WorkflowFacts {
        phase: current.phase,
        stated: None,
        task_status,
        landed,
        new_round,
        last_round_must_fix: Fact::from(newest.is_some_and(|r| r.must_fix > 0)),
        repeated_areas: Fact::from(repeated(&rounds, area.rounds, area.scope)),
    })
}

fn evidence(f: &WorkflowFacts) -> String {
    json!({
        "task_status": f.task_status.as_str(),
        "landed": f.landed.as_str(),
        "new_round": f.new_round.as_str(),
        "last_round_must_fix": f.last_round_must_fix.as_str(),
        "repeated_areas": f.repeated_areas.as_str(),
    })
    .to_string()
}

#[allow(clippy::too_many_arguments)]
fn append(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    event: &str,
    from: Option<Phase>,
    to: Phase,
    actor: &Actor,
    reason: Option<&str>,
    spec: Option<&str>,
    evidence: Option<&str>,
) -> Result<()> {
    let mark = rounds(conn, task)?.last().map(|r| r.filed);
    conn.prepare_cached(
        "INSERT INTO workflow_transitions
             (txn_id, item_id, at, event, from_phase, to_phase, role, actor, round_mark, reason, spec, evidence)
         VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?
    .execute(params![
        meta.txn_id,
        task.get(),
        event,
        from.map(Phase::as_str),
        to.as_str(),
        actor.role_label(),
        actor.principal,
        mark,
        reason,
        spec,
        evidence,
    ])?;
    Ok(())
}

/// What a workflow move did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Moved {
    /// It moved.
    To {
        /// From.
        from: Phase,
        /// The event.
        event: WorkflowEvent,
        /// To.
        to: Phase,
        /// Worker grants revoked because the task settled.
        revoked: usize,
    },
    /// Nothing to do: it was already there.
    AlreadyThere(Phase),
    /// Refused, and why.
    Refused(String),
}

fn check_reason(event: WorkflowEvent, reason: Option<&str>) -> Result<()> {
    if event.needs_reason() && reason.is_none_or(|r| r.trim().is_empty()) {
        return Err(invalid(format!(
            "`{}` needs a written reason (`--reason …`): it decides who sees the work next",
            event.as_str()
        )));
    }
    if reason.is_some_and(|r| r.len() > 4096) {
        return Err(invalid("a reason of at most 4096 bytes"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn settle(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    current: &Current,
    outcome: Outcome<Phase, WorkflowEvent, ()>,
    actor: &Actor,
    reason: Option<&str>,
    facts: &WorkflowFacts,
) -> Result<Moved> {
    Ok(match outcome {
        // A declared self-loop is nothing to record.
        Outcome::Moved { from, to, .. } if from == to => Moved::AlreadyThere(to),
        Outcome::Moved {
            from, event, to, ..
        } => {
            // A task's first move pins the strategy it is running, so redefining `default` later
            // changes only tasks that have not started — never one mid-flight (D52.5).
            if !current.pinned() {
                append(
                    conn,
                    meta,
                    task,
                    "pin_strategy",
                    Some(from),
                    from,
                    actor,
                    Some(&current.source),
                    Some(&current.spec.to_json()?),
                    None,
                )?;
            }
            append(
                conn,
                meta,
                task,
                event.as_str(),
                Some(from),
                to,
                actor,
                reason,
                None,
                Some(&evidence(facts)),
            )?;
            let revoked = if to.is_settled() {
                roles::revoke_task(conn, meta, task)?
            } else {
                0
            };
            Moved::To {
                from,
                event,
                to,
                revoked,
            }
        }
        Outcome::Idempotent { state, .. } => Moved::AlreadyThere(state),
        other => Moved::Refused(
            other
                .refusal()
                .unwrap_or_else(|| format!("that does not apply in `{}`", facts.phase.as_str())),
        ),
    })
}

/// Fire `event` on `task` as `actor` — the **one** way a workflow moves by request. The task's
/// strategy decides whether `actor` may; its graph decides whether the event applies.
///
/// `stated` is the phase an `override` names.
///
/// # Errors
/// [`Error::Types`] for a missing reason or an unreadable strategy, or a database error. A refusal —
/// by permission or by the graph — is not an error: it is [`Moved::Refused`].
pub fn fire(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    event: WorkflowEvent,
    actor: &Actor,
    reason: Option<&str>,
    stated: Option<Phase>,
) -> Result<Moved> {
    check_reason(event, reason)?;
    let current = current(conn, task)?;
    if let Decision::Deny(no) = current.spec.authorize(&actor.roles, event) {
        return Ok(Moved::Refused(no.to_string()));
    }
    let mut facts = observe_facts(conn, task, &current)?;
    facts.stated = stated;
    let outcome = current.spec.graph.machine().apply(&facts, event);
    settle(conn, meta, task, &current, outcome, actor, reason, &facts)
}

/// Observe `task` and take the one reconciliation that applies — after a review round, this is what
/// moves the task on with no human prompt. [`Moved::AlreadyThere`] when nothing applies.
///
/// # Errors
/// A database error, or an unreadable strategy.
pub fn observe(conn: &Connection, meta: &WriteMeta, task: ItemId, actor: &Actor) -> Result<Moved> {
    let current = current(conn, task)?;
    let facts = observe_facts(conn, task, &current)?;
    match current.spec.graph.machine().reconcile(&facts) {
        Reconciliation::Settled => Ok(Moved::AlreadyThere(current.phase)),
        Reconciliation::Ambiguous(events) => Ok(Moved::Refused(format!(
            "more than one observation applies at once ({}) — this is a defect in the graph",
            events
                .iter()
                .map(|e| e.name())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
        Reconciliation::Fired(outcome) => {
            settle(conn, meta, task, &current, outcome, actor, None, &facts)
        }
    }
}

/// Park `task`'s workflow at `landed` — the lifecycle just landed it, in this transaction
/// ([`transition::perform`] calls this). `landed` is the lifecycle's own verdict on the event it
/// recorded, not [`transition::landing`], which counts only a landing with a destination: a task
/// closed by its pull request merging has none, and never parked (review round 5).
///
/// A landing only. Review round 4 found the workflow moved on an explicit `workflow observe` alone,
/// so a landed task sat at `landable` and the refusal to land a parked workflow again never fired.
/// A cancellation still parks on `observe`: parking — and revoking the task's workers — inside the
/// cancel made it one-way for everyone but the operator, when `jkb undo` or a `tasks.md` line that
/// came back restored the status (round 5). Neither restores a parked landing either: the operator's
/// `reopen` does.
///
/// Never by [`observe`]'s reconciliation, which refuses when more than one observation applies — a
/// landing with a fresh clean round would then park nothing.
///
/// # Errors
/// A database error, or an unreadable strategy.
pub fn follow_landing(conn: &Connection, meta: &WriteMeta, task: ItemId) -> Result<Moved> {
    let current = current(conn, task)?;
    if current.phase.is_settled() {
        return Ok(Moved::AlreadyThere(current.phase));
    }
    let mut facts = observe_facts(conn, task, &current)?;
    facts.landed = Fact::Yes;
    let lifecycle = Actor {
        roles: Vec::new(),
        principal: "lifecycle".to_owned(),
    };
    let outcome = current
        .spec
        .graph
        .machine()
        .apply(&facts, WorkflowEvent::ObservedLanded);
    settle(
        conn, meta, task, &current, outcome, &lifecycle, None, &facts,
    )
}

/// Pin `task` to the strategy `name` (operator only). Recorded as a row at the current phase, with
/// the resolved spec, so redefining `name` later never changes this task.
///
/// # Errors
/// [`Error::Types`] for a non-operator, an unknown or invalid strategy, or a database error.
pub fn set_strategy(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    name: &str,
    actor: &Actor,
) -> Result<StrategySpec> {
    if !actor.roles.contains(&Role::Operator) {
        return Err(invalid(
            "only the operator chooses a task's workflow strategy — an agent choosing a laxer one \
             for itself is what the strategy exists to prevent",
        ));
    }
    let (source, spec) = resolve_strategy(conn, name)?;
    let phase = current(conn, task)?.phase;
    append(
        conn,
        meta,
        task,
        SET_STRATEGY_EVENT,
        Some(phase),
        phase,
        actor,
        Some(&source),
        Some(&spec.to_json()?),
        None,
    )?;
    Ok(spec)
}

#[cfg(test)]
mod tests;
