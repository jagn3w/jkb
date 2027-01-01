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

use super::decisions::{self, Reason};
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
    /// The operator decisions the row declared ([`super::decisions`]): kind names, empty for a
    /// declaration of none, `None` where nothing was declared (every row but a `submit_design`
    /// given `--decisions`, a `declare`, a `revisit_design`, and every row written before V043).
    pub decisions: Option<Vec<String>>,
    /// The session grant that admitted this act ([`Via`], V062): on an `approve_design` or
    /// `reject_design` and a landing's `landed` row the task's own strategy would have refused.
    /// `None` everywhere else: the act ran under the task's own strategy.
    pub via: Option<Via>,
}

/// A task's workflow history, oldest first.
///
/// # Errors
/// A database error.
pub fn history(conn: &Connection, task: ItemId) -> Result<Vec<WorkflowRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, at, event, from_phase, to_phase, role, actor, round_mark, reason, spec, evidence,
                decisions, via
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
            decisions: r
                .get::<_, Option<String>>(11)?
                .map(|j| decisions::from_stored(&j)),
            via: r.get::<_, Option<String>>(12)?.map(|j| via_from_stored(&j)),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// -------------------------------------------------------------------------------------------
// A session's grant
// -------------------------------------------------------------------------------------------

/// What work asks of the sessions above it when a session's grant may widen a task's toggles, and
/// when an approval is listed: the sessions a claim holder speaks for, a session's stored grant,
/// and a session's name. Sessions answers it.
pub trait SessionFacts: Sync {
    /// The sessions claim holder `owner` speaks for.
    ///
    /// # Errors
    /// A database error.
    fn claimant_sessions(&self, conn: &crate::Conn<'_>, owner: &str) -> Result<Vec<String>>;

    /// `session`'s stored strategy choice, if it made one.
    ///
    /// # Errors
    /// A database error.
    fn grant(&self, conn: &crate::Conn<'_>, session: &str) -> Result<Option<GrantRow>>;

    /// The name `session` is shown by: the operator's, else Claude's title.
    ///
    /// # Errors
    /// A database error.
    fn display_name(&self, conn: &crate::Conn<'_>, session: &str) -> Result<Option<String>>;

    /// The sessions a workflow-log principal (a row's `actor`) speaks for: the session itself, or an
    /// attested subagent's bindings'.
    ///
    /// # Errors
    /// A database error.
    fn principal_sessions(&self, conn: &crate::Conn<'_>, actor: &str) -> Result<Vec<String>>;
}

/// The session-facts slot, which work declares and sessions fills. **Absent, it fails closed:** no
/// grant applies, so [`current_for`] is exactly the task's own pin (a grant only ever widens); no
/// claim reads as held by the session; no session has a name; and no workflow row is a session's.
pub static SESSION_FACTS: crate::extension::Slot<dyn SessionFacts> =
    crate::extension::Slot::new("session_facts");

/// A session's stored choice, and whether it is a usable grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantRow {
    /// The strategy name chosen.
    pub strategy: String,
    /// When it was set.
    pub set_at: String,
    /// The grant, or why the row grants nothing: no scope (set before scopes existed), or a scope or
    /// spec this binary cannot read.
    pub grant: std::result::Result<SessionGrant, String>,
}

/// A session's strategy, as the operator set it on the session: a live grant, read at each gated act
/// ([`current_for`]) and never written onto a task. It widens the task's `approves_design` and
/// `lands` toggles ([`super::strategy::Toggles::union`]) for that session's main agent, on tasks of
/// the repositories it names, when [`current_for`]'s conditions hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionGrant {
    /// The Claude Code session.
    pub session: String,
    /// The strategy it was resolved from: a preset's name, or `name@version`.
    pub source: String,
    /// That strategy's spec when the grant was set (a snapshot: redefining the strategy later never
    /// widens a running session).
    pub spec: StrategySpec,
    /// The repository keys it applies in; never empty.
    pub repos: Vec<String>,
    /// When it was set (RFC 3339, UTC).
    pub set_at: String,
}

impl SessionGrant {
    /// The audit of its use ([`Via`]).
    #[must_use]
    pub fn via(&self) -> Via {
        Via {
            session: self.session.clone(),
            source: self.source.clone(),
            repos: self.repos.clone(),
            set_at: self.set_at.clone(),
        }
    }
}

/// The audit of a session grant's use, recorded on each act it admitted (`workflow_transitions.via`,
/// a landing record's task): which session, which strategy (and version), which scope, set when.
pub use jkb_types::grant::Via;

/// `via`'s stored form.
fn via_to_json(via: &Via) -> Result<String> {
    serde_json::to_string(via).map_err(|e| invalid(e.to_string()))
}

/// Read a stored `via`. One this binary cannot read is kept as an unknown session with the stored
/// text as its source, never dropped: an act a grant admitted stays marked as one.
#[must_use]
pub fn via_from_stored(json: &str) -> Via {
    serde_json::from_str(json).unwrap_or_else(|_| Via {
        session: String::new(),
        source: json.to_owned(),
        repos: Vec::new(),
        set_at: String::new(),
    })
}

/// Who asks for a task's strategy at a gated act ([`current_for`]): the session whose main agent
/// makes the call, vouched for by its harness ticket, and the repository a landing is made in.
/// `session` is `None` for everyone else — the operator, a subagent, a grant token, the container
/// credential — and then no session's grant applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Caller<'a> {
    /// The session, when its main agent makes the call.
    pub session: Option<&'a str>,
    /// The repository a landing is made in (its key as the landing states it), for a landing.
    pub landing_repo: Option<&'a str>,
}

impl Caller<'_> {
    /// Nobody's session: the task's own strategy.
    pub const NONE: Caller<'static> = Caller {
        session: None,
        landing_repo: None,
    };
}

/// Why a session's grant did not apply to a task, at one act.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantMiss {
    /// The session's choice is not a usable grant: it records no scope (set before scopes existed),
    /// or a scope or spec this binary cannot read. Unknown means stricter.
    Unusable(String),
    /// The task's repository is outside the grant's scope (`None`: the task belongs to none).
    OutOfScope(Option<String>),
    /// The repository the landing is made in is outside the grant's scope.
    LandingOutOfScope(String),
    /// The operator pinned the task's strategy by hand (`jkb workflow set`): it runs its pin.
    HandPinned,
    /// Another session holds the task's claim, or an owner attributed to no one session.
    HeldElsewhere,
    /// The task's design touches an operator decision the operator has not decided
    /// ([`Current::operator_only`]).
    OperatorDecisions,
}

impl GrantMiss {
    /// The kind, as the wire names it: `unusable`, `out_of_scope`, `landing_out_of_scope`,
    /// `hand_pinned`, `held_elsewhere` or `operator_decisions`.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unusable(_) => "unusable",
            Self::OutOfScope(_) => "out_of_scope",
            Self::LandingOutOfScope(_) => "landing_out_of_scope",
            Self::HandPinned => "hand_pinned",
            Self::HeldElsewhere => "held_elsewhere",
            Self::OperatorDecisions => "operator_decisions",
        }
    }

    /// Why, in a few words.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Unusable(why) => why.clone(),
            Self::OutOfScope(Some(repo)) => format!("it is in {repo}, outside the scope"),
            Self::OutOfScope(None) => {
                "it belongs to no repository, so no scope holds it".to_owned()
            }
            Self::LandingOutOfScope(repo) => {
                format!("the landing is made in {repo}, outside the scope")
            }
            Self::HandPinned => "the operator pinned its strategy by hand".to_owned(),
            Self::HeldElsewhere => "another session holds its claim".to_owned(),
            Self::OperatorDecisions => {
                "its design touches an operator decision the operator has not decided".to_owned()
            }
        }
    }
}

/// A session's grant that did not apply at one act, and why ([`Current::skipped`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The session.
    pub session: String,
    /// The strategy the session's choice names (its source when it resolved, else its name).
    pub source: String,
    /// Its scope; empty for a choice that records none.
    pub repos: Vec<String>,
    /// Why it did not apply.
    pub miss: GrantMiss,
}

/// Whether `grant` applies to `task` at `cur` (the task's own [`Current`]), for a landing made in
/// `landing_repo` when it is one: `None` when it does, else why not. Every condition is read live,
/// here, so a grant cleared, re-scoped or a claim moved takes effect at the next act.
pub(crate) fn grant_applies(
    conn: &crate::Conn<'_>,
    task: ItemId,
    cur: &Current,
    grant: &SessionGrant,
    landing_repo: Option<&str>,
) -> Result<Option<GrantMiss>> {
    grant_decides(
        grant,
        cur,
        crate::plan::repo_of_task(conn, task)?,
        || {
            landing_repo.map(|stated| {
                crate::protected::resolve_repo(conn, stated)
                    .map_or_else(|_| stated.to_owned(), |k| k.as_str().to_owned())
            })
        },
        || match crate::claim::holder(conn, task)? {
            Some(owner) => Ok(Some(match conn.registry().get(&SESSION_FACTS) {
                Some(facts) => facts.claimant_sessions(conn, &owner)?,
                None => Vec::new(),
            })),
            None => Ok(None),
        },
    )
}

/// **The one rule** [`grant_applies`] reads: whether `grant` applies at `cur` (the task's own
/// [`Current`]), given the task's repository key `repo`, the repository key a landing is made in
/// (`landing`, asked only when the task's repository is in scope; `None` for no landing), and the
/// sessions the task's claim holder speaks for (`held_by`, asked only past the hand-pin check;
/// `None` for an unclaimed task). A reader of many tasks at once (a session's card) reads these
/// once for all of them and asks this, so its answer is the act's.
///
/// # Errors
/// What `held_by` returns.
pub(crate) fn grant_decides(
    grant: &SessionGrant,
    cur: &Current,
    repo: Option<String>,
    landing: impl FnOnce() -> Option<String>,
    held_by: impl FnOnce() -> Result<Option<Vec<String>>>,
) -> Result<Option<GrantMiss>> {
    let in_scope = |repo: &str| grant.repos.iter().any(|r| r.eq_ignore_ascii_case(repo));
    match &repo {
        Some(r) if in_scope(r) => {}
        _ => return Ok(Some(GrantMiss::OutOfScope(repo))),
    }
    if let Some(key) = landing() {
        if !in_scope(&key) {
            return Ok(Some(GrantMiss::LandingOutOfScope(key)));
        }
    }
    if cur.from() == PinFrom::Operator {
        return Ok(Some(GrantMiss::HandPinned));
    }
    if let Some(sessions) = held_by()? {
        if sessions != [grant.session.as_str()] {
            return Ok(Some(GrantMiss::HeldElsewhere));
        }
    }
    if !cur.operator_only().is_empty() {
        return Ok(Some(GrantMiss::OperatorDecisions));
    }
    Ok(None)
}

/// `cur` with `grant` applied: its toggles the task's own widened by the grant's, its graph and
/// attributes the task's own, and the grant recorded as [`Current::via`]. The caller has asked
/// [`grant_applies`].
pub(crate) fn widen(cur: &mut Current, grant: &SessionGrant) {
    cur.spec = StrategySpec {
        toggles: cur.own.toggles.union(&grant.spec.toggles),
        ..cur.own.clone()
    };
    cur.via = Some(grant.via());
    cur.skipped = None;
}

/// Where `task`'s workflow stands for `caller` — **the one resolver every gated act asks**, so the
/// precedence is written once:
///
/// 1. The operator may do everything (asked by each gate before this, as today).
/// 2. A task the operator pinned by hand runs its pin: no session's grant applies to it.
/// 3. Otherwise, when `caller` is a session's main agent whose session has a grant, the grant
///    **widens** the task's `approves_design` and `lands` toggles when all of these hold, read now:
///    the task's repository (and a landing's) is in the grant's scope; the task is unclaimed or held
///    by that session alone; and its design touches no operator decision the operator has not
///    decided. A design that declared one is still approved by the operator alone; once the
///    operator approved it, the grant may land it. It never narrows a toggle, and never changes the
///    task's graph or attributes.
/// 4. Otherwise, the task's own pin, or the current default for a task that pinned nothing.
///
/// [`current`] is this for [`Caller::NONE`]. Nothing is written: the grant's effect is recorded on
/// each act it admits ([`Current::via_for`]).
///
/// # Errors
/// As [`current`].
pub fn current_for(conn: &crate::Conn<'_>, task: ItemId, caller: &Caller<'_>) -> Result<Current> {
    let mut cur = current(conn, task)?;
    let Some(session) = caller.session else {
        return Ok(cur);
    };
    let Some(facts) = conn.registry().get(&SESSION_FACTS) else {
        return Ok(cur);
    };
    let Some(row) = facts.grant(conn, session)? else {
        return Ok(cur);
    };
    let grant = match row.grant {
        Ok(g) => g,
        Err(why) => {
            cur.skipped = Some(Skipped {
                session: session.to_owned(),
                source: row.strategy,
                repos: Vec::new(),
                miss: GrantMiss::Unusable(why),
            });
            return Ok(cur);
        }
    };
    match grant_applies(conn, task, &cur, &grant, caller.landing_repo)? {
        None => widen(&mut cur, &grant),
        Some(miss) => {
            cur.skipped = Some(Skipped {
                session: grant.session.clone(),
                source: grant.source.clone(),
                repos: grant.repos.clone(),
                miss,
            });
        }
    }
    Ok(cur)
}

/// Where a task's workflow stands.
#[derive(Debug, Clone)]
pub struct Current {
    /// Its phase.
    pub phase: Phase,
    /// The strategy in effect for the caller it was read for ([`current_for`]): the task's own
    /// ([`Self::own`]), with its toggles widened by a session's grant when one applies
    /// ([`Self::via`]). Every gate reads this one.
    pub spec: StrategySpec,
    /// The task's own strategy, unwidened: what a first move pins and what a reader shows as the
    /// task's.
    pub own: StrategySpec,
    /// Where the task's own strategy came from: the name it was pinned from, or `default:<name>` when
    /// the task has pinned nothing and runs the current default.
    pub source: String,
    /// Its history.
    pub history: Vec<WorkflowRow>,
    /// The session grant widening [`Self::spec`], when one applies to this caller.
    pub via: Option<Via>,
    /// The caller's session grant that did not apply, and why, when the caller's session has one.
    pub skipped: Option<Skipped>,
}

/// The current phase of the row aliased `i` (an `items` row, or any row with its `id`), as one SQL
/// expression: the latest workflow row's `to_phase`, or `design` for a task with no workflow row yet.
///
/// **The one definition.** [`current`] reads a task's phase through it, and the query DSL's
/// `phase:`/`-phase:` terms ([`PHASE_PREDICATE`]) match it, so the phase a query selects on is the
/// phase `jkb workflow show` prints. A row at the current phase (`pin_strategy`, `set_strategy`)
/// carries that phase as its `to_phase`, so the latest row is always right.
/// `idx_workflow_transitions_item (item_id, id)` serves the subquery. A macro so the predicate's
/// constant SQL can `concat!` it.
macro_rules! current_phase_sql {
    () => {
        "coalesce((SELECT t.to_phase FROM workflow_transitions t \
         WHERE t.item_id = i.id ORDER BY t.id DESC LIMIT 1), 'design')"
    };
}
/// [`current_phase_sql!`] as a constant.
pub(crate) const CURRENT_PHASE_SQL: &str = current_phase_sql!();

/// The query DSL's `phase:<p>[,<p>…]` (negated `-phase:…`): the item's current workflow phase is
/// any of these (the phase `jkb workflow show` prints: an item with no workflow row is at
/// `design`). Each name must be a [`Phase`], so a typo is refused rather than a query that silently
/// matches nothing. Bound as one list, like the kinds.
pub static PHASE_PREDICATE: crate::extension::QueryPredicate = crate::extension::QueryPredicate {
    name: "phase",
    check: check_phases,
    sql: concat!(current_phase_sql!(), " IN (SELECT value FROM json_each(?))"),
    bind: |arg| {
        let phases: Vec<String> = arg.split(',').map(str::to_owned).collect();
        vec![rusqlite::types::Value::Text(crate::sql::json_strings(
            &phases,
        ))]
    },
};

/// Why `arg` is not a comma list of workflow phases, if it is not.
fn check_phases(arg: &str) -> Result<()> {
    let refuse = |why: String| Err(crate::Error::Types(TypeError::Validation(why)));
    if arg.is_empty() {
        return refuse("phase needs a value".to_owned());
    }
    for part in arg.split(',') {
        if part.is_empty() {
            return refuse("empty phase in `phase:a,b`".to_owned());
        }
        if Phase::parse(part).is_none() {
            let known: Vec<&str> = <Phase as jkb_fsm::State>::ALL
                .iter()
                .map(|p| p.as_str())
                .collect();
            return refuse(format!(
                "`{part}` is not a workflow phase: a phase is one of {}",
                known.join(", ")
            ));
        }
    }
    Ok(())
}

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
        own: spec.clone(),
        spec,
        source,
        history,
        via: None,
        skipped: None,
    })
}

/// [`current`] for each of `tasks`, in a fixed number of statements: one history read for all of
/// them and one default-strategy read, so a reader of many tasks (the work board) does not pay three
/// statements a task. Each answer is the one [`current`] gives: `Err` carries a stored spec or phase
/// this binary cannot read, as words (refused, never guessed), and a task absent from the answer has
/// no row read for it only when `tasks` did not name it.
///
/// # Errors
/// A database error. An unreadable stored `default` strategy is each task's `Err` only when that
/// task pinned nothing (the same as [`current`] would answer it).
pub fn current_many(
    conn: &Connection,
    tasks: &[ItemId],
) -> Result<std::collections::HashMap<ItemId, std::result::Result<Current, String>>> {
    let mut histories: std::collections::HashMap<ItemId, Vec<WorkflowRow>> =
        tasks.iter().map(|t| (*t, Vec::new())).collect();
    if !tasks.is_empty() {
        let ids = serde_json::to_string(&tasks.iter().map(|t| t.get()).collect::<Vec<_>>())
            .map_err(|e| invalid(format!("task ids do not serialize: {e}")))?;
        let mut stmt = conn.prepare_cached(
            "SELECT item_id, id, at, event, from_phase, to_phase, role, actor, round_mark, reason,
                    spec, evidence, decisions, via
               FROM workflow_transitions
              WHERE item_id IN (SELECT value FROM json_each(?1)) ORDER BY item_id, id",
        )?;
        let rows = stmt.query_map([ids], |r| {
            Ok((
                ItemId::new(r.get(0)?),
                WorkflowRow {
                    id: r.get(1)?,
                    at: r.get(2)?,
                    event: r.get(3)?,
                    from_phase: r.get(4)?,
                    to_phase: r.get(5)?,
                    role: r.get(6)?,
                    actor: r.get(7)?,
                    round_mark: r.get(8)?,
                    reason: r.get(9)?,
                    spec: r.get(10)?,
                    evidence: r.get(11)?,
                    decisions: r
                        .get::<_, Option<String>>(12)?
                        .map(|j| decisions::from_stored(&j)),
                    via: r.get::<_, Option<String>>(13)?.map(|j| via_from_stored(&j)),
                },
            ))
        })?;
        for row in rows {
            let (task, row) = row?;
            histories.entry(task).or_default().push(row);
        }
    }
    let needs_default = histories
        .values()
        .any(|h| !h.iter().any(|r| r.spec.is_some()));
    let default = if needs_default {
        Some(match default_strategy(conn) {
            Ok((name, spec)) => Ok((spec, format!("default:{name}"))),
            Err(Error::Types(e)) => Err(e.to_string()),
            Err(e) => return Err(e),
        })
    } else {
        None
    };
    let mut out = std::collections::HashMap::new();
    for (task, history) in histories {
        // The phase [`CURRENT_PHASE_SQL`] reads: the latest row's `to_phase`, else `design`.
        let name = history
            .last()
            .map_or_else(|| "design".to_owned(), |r| r.to_phase.clone());
        let answer = (|| {
            let phase =
                Phase::parse(&name).ok_or_else(|| format!("an unknown workflow phase `{name}`"))?;
            let pinned = history.iter().rev().find_map(|r| {
                r.spec
                    .as_ref()
                    .map(|s| (s.clone(), r.reason.clone().unwrap_or_default()))
            });
            let (spec, source) = if let Some((json, source)) = pinned {
                (
                    StrategySpec::from_json(&json).map_err(|e| match e {
                        Error::Types(e) => e.to_string(),
                        e => e.to_string(),
                    })?,
                    source,
                )
            } else {
                match &default {
                    Some(Ok((spec, source))) => (spec.clone(), source.clone()),
                    Some(Err(e)) => return Err(e.clone()),
                    None => return Err("no default strategy was read".to_owned()),
                }
            };
            Ok(Current {
                phase,
                own: spec.clone(),
                spec,
                source,
                history,
                via: None,
                skipped: None,
            })
        })();
        out.insert(task, answer);
    }
    Ok(out)
}

impl Current {
    /// Who acts next on the task and what they do: the strategy's answer for its phase
    /// ([`StrategySpec::next_actor`]), except that a settled workflow whose task is back to work
    /// (`task_status` not terminal) waits on the operator's `reopen`, not on nothing. The one rule
    /// `workflow.show` and the work board ([`crate::board`]) both read.
    ///
    /// A design waiting in `design_review` that only the operator may decide ([`Self::operator_only`])
    /// waits on the operator, whatever the strategy's `approves_design` toggle names.
    #[must_use]
    pub fn next_actor(&self, task_status: Option<&str>) -> (Role, &'static str) {
        if self.phase.is_settled() && !TaskStatus::is_terminal_str(task_status) {
            return (
                Role::Operator,
                "the task is back to work but its workflow is parked: `jkb workflow fire <uid> \
                 reopen`",
            );
        }
        if self.phase == Phase::DesignReview && !self.operator_only().is_empty() {
            return (
                Role::Operator,
                "read the design, then `jkb workflow fire <uid> approve_design` (or \
                 `reject_design`): it touches operator decisions, so approving it is the operator's \
                 alone",
            );
        }
        self.spec.next_actor(self.phase)
    }

    /// Why only the operator may approve this task's design ([`decisions::operator_only`] over its
    /// history). Empty when the strategy decides alone.
    #[must_use]
    pub fn operator_only(&self) -> Vec<Reason> {
        decisions::operator_only(&self.history)
    }

    /// May a holder of `roles` fire `event` on this task? The strategy's answer
    /// ([`StrategySpec::authorize`]), then one more check no strategy can turn off: an
    /// `approve_design` on a design that touches an operator decision ([`Self::operator_only`]) is
    /// the operator's alone. A `reject_design` on one gets the strategy's answer alone: whoever the
    /// strategy lets decide designs may send it back for revision, and [`fire`] carries its reasons
    /// forward so the revised design still waits for the operator. **The one rule**: [`fire`], the
    /// move preview ([`super::moves`]) and [`Self::next_actor`] all read it.
    #[must_use]
    pub fn authorize(&self, roles: &[Role], event: WorkflowEvent) -> Decision {
        let decision = self.spec.authorize(roles, event);
        if !decision.is_allowed()
            || roles.contains(&Role::Operator)
            || event != WorkflowEvent::ApproveDesign
        {
            return decision;
        }
        let reasons = self.operator_only();
        if reasons.is_empty() {
            return decision;
        }
        Decision::Deny(jkb_rbac::Refusal {
            reason: decisions::refusal(&self.history, &reasons),
            allowed_roles: vec![Role::Operator.as_str()],
        })
    }

    /// Whether a holder of `roles` firing `event` here must give a written reason: the event's own
    /// rule ([`WorkflowEvent::needs_reason`]), or a non-operator's `reject_design` on a design that
    /// touches an operator decision ([`Self::operator_only`]), since the operator reads why it came
    /// back. The second asks only of a send-back that would move: one the strategy refuses
    /// ([`Self::authorize`]), or the graph does not take from this phase, meets that refusal
    /// instead of being asked for a reason. **The one rule**: [`fire`] and the move preview
    /// ([`super::moves`]) both read it.
    #[must_use]
    pub fn needs_reason(&self, roles: &[Role], event: WorkflowEvent) -> bool {
        event.needs_reason()
            || (event == WorkflowEvent::RejectDesign
                && !roles.contains(&Role::Operator)
                && matches!(
                    self.spec.graph.machine().accepts(self.phase, event),
                    jkb_fsm::Acceptance::Moves(_)
                )
                && self.authorize(roles, event).is_allowed()
                && !self.operator_only().is_empty())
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

    /// The session grant that admits a holder of `roles` firing `event` here: [`Self::via`], when
    /// the task's own strategy would refuse it and the widened one allows it. `None` when the task's
    /// own strategy decides alone — what an act records as its `via`.
    #[must_use]
    pub fn via_for(&self, roles: &[Role], event: WorkflowEvent) -> Option<&Via> {
        let via = self.via.as_ref()?;
        let own = Self {
            spec: self.own.clone(),
            via: None,
            skipped: None,
            ..self.clone()
        };
        (!own.authorize(roles, event).is_allowed() && self.authorize(roles, event).is_allowed())
            .then_some(via)
    }

    /// May a holder of `roles` land the task, under the strategy in effect ([`Self::spec`])? The
    /// operator always may.
    #[must_use]
    pub fn may_land(&self, roles: &[Role]) -> Decision {
        self.spec.may_land(roles)
    }

    /// The session grant that admits a holder of `roles` landing the task: [`Self::via`], when the
    /// task's own strategy would refuse it and the widened one allows it.
    #[must_use]
    pub fn land_via(&self, roles: &[Role]) -> Option<&Via> {
        let via = self.via.as_ref()?;
        (!self.own.may_land(roles).is_allowed() && self.spec.may_land(roles).is_allowed())
            .then_some(via)
    }
}

/// The event of the row a session's strategy pinned a task with, before a session's strategy became
/// a live grant ([`current_for`]). Nothing writes it any more; rows already written stay what they
/// are, task pins ([`PinFrom::Session`]), which the operator may re-pin.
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
    /// A session's strategy, pinned to the task for that session by an earlier session choice
    /// ([`SESSION_STRATEGY_EVENT`], legacy: nothing writes one now).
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

/// Who is acting on a workflow: the roles held, the principal to record, and the session whose
/// grant may apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    /// The roles held.
    pub roles: Vec<Role>,
    /// The principal, as recorded (`operator`, `grant:<id>`, `<agent_type>@<agent_id>`).
    pub principal: String,
    /// The Claude Code session whose main agent acts, vouched for by its harness ticket: whose
    /// session grant [`fire`] asks ([`current_for`]). `None` for everyone else — the operator, a
    /// subagent, a grant token. No `Default`, so every literal names it.
    pub session: Option<String>,
}

impl Actor {
    /// The operator.
    #[must_use]
    pub fn operator() -> Self {
        Self {
            roles: vec![Role::Operator],
            principal: "operator".to_owned(),
            session: None,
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
    let approved_at = current
        .history
        .iter()
        .rev()
        .find(|r| r.event == WorkflowEvent::ApproveDesign.as_str())
        .map(|r| r.at.as_str());
    Ok(WorkflowFacts {
        phase: current.phase,
        stated: None,
        task_status,
        landed,
        new_round,
        last_round_must_fix: Fact::from(newest.is_some_and(|r| r.must_fix > 0)),
        repeated_areas: Fact::from(repeated(&rounds, area.rounds, area.scope)),
        building: Fact::from(building_since(conn, task, approved_at)?.is_some()),
    })
}

/// What [`building_since`] runs: the first implementer binding or lifecycle transition since `?2`.
pub(crate) const BUILDING_SINCE_SQL: &str = "SELECT min(t) FROM (
                 SELECT b.bound_at AS t FROM agent_bindings b
                 JOIN claude_subagent_activity a ON a.session = b.session AND a.agent_id = b.agent_id
                 JOIN agent_role_map m ON m.agent_type = a.agent_type
                 WHERE b.item_id = ?1 AND m.role = ?3 AND (?2 IS NULL OR b.bound_at >= ?2)
                 UNION ALL
                 SELECT t.at FROM task_transitions t
                 WHERE t.item_id = ?1 AND (?2 IS NULL OR t.at >= ?2))";

/// When building began on `task` since `since` (its newest design approval; `None`: ever), or `None`
/// when it has not: the first time an attested subagent whose type the operator maps to
/// `implementer` was bound to it, or its lifecycle recorded a transition. **The one definition** the
/// `revisit_design` guard ([`WorkflowFacts::building`]) and the approvals feed read. A row at the
/// approval's own instant counts, so a tie errs towards filing a change task, never towards pulling
/// work back.
///
/// # Errors
/// A database error.
pub fn building_since(
    conn: &Connection,
    task: ItemId,
    since: Option<&str>,
) -> Result<Option<String>> {
    Ok(conn.prepare_cached(BUILDING_SINCE_SQL)?.query_row(
        params![task.get(), since, Role::Implementer.as_str()],
        |r| r.get(0),
    )?)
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
    declared: Option<&[Reason]>,
    via: Option<&Via>,
) -> Result<()> {
    let mark = rounds(conn, task)?.last().map(|r| r.filed);
    let via = via.map(via_to_json).transpose()?;
    conn.prepare_cached(
        "INSERT INTO workflow_transitions
             (txn_id, item_id, at, event, from_phase, to_phase, role, actor, round_mark, reason, spec,
              evidence, decisions, via)
         VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                 ?12, ?13)",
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
        declared.map(decisions::to_stored),
        via,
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

/// Refuse a missing or oversized reason. `needed` is [`Current::needs_reason`]'s answer.
fn check_reason(event: WorkflowEvent, reason: Option<&str>, needed: bool) -> Result<()> {
    if needed && reason.is_none_or(|r| r.trim().is_empty()) {
        return Err(invalid(if event.needs_reason() {
            format!(
                "`{}` needs a written reason (`--reason …`): it decides who sees the work next",
                event.as_str()
            )
        } else {
            format!(
                "`{}` on a design the operator decides needs a written reason (`--reason …`): the \
                 operator reads it",
                event.as_str()
            )
        }));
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
    declared: Option<&[Reason]>,
    via: Option<&Via>,
) -> Result<Moved> {
    Ok(match outcome {
        // A declared self-loop is nothing to record.
        Outcome::Moved { from, to, .. } if from == to => Moved::AlreadyThere(to),
        Outcome::Moved {
            from, event, to, ..
        } => {
            // A task's first move pins the strategy it is running, so redefining `default` later
            // changes only tasks that have not started — never one mid-flight (D52.5). Its OWN
            // strategy: a session's grant is read live at each act and never written onto a task.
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
                    Some(&current.own.to_json()?),
                    None,
                    None,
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
                declared,
                via,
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
/// `stated` is the phase an `override` names. `declared` is the operator decisions a
/// `submit_design` declares ([`decisions::parse_declared`]); `None` declares nothing, which counts as
/// touching them ([`decisions::operator_only`]). A non-operator's `reject_design` on a design only
/// the operator may approve records the kinds that made it so as its own declaration, so the
/// revised design still waits for the operator ([`decisions::operator_only`]'s window runs until
/// the operator decides).
///
/// # Errors
/// [`Error::Types`] for a missing reason ([`Current::needs_reason`]), a declaration on any event but
/// `submit_design`, a `submit_design` declaring an operator decision whose design lacks the decision
/// brief ([`super::approvals::brief_gaps`]), or an unreadable strategy, or a database error. A
/// refusal — by permission or by the graph — is not an error: it is [`Moved::Refused`].
#[allow(clippy::too_many_arguments)]
pub fn fire(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    event: WorkflowEvent,
    actor: &Actor,
    reason: Option<&str>,
    stated: Option<Phase>,
    declared: Option<&[Reason]>,
) -> Result<Moved> {
    if declared.is_some() {
        decisions::check_declaring_event(event)?;
    }
    if event == WorkflowEvent::SubmitDesign && declared.is_some_and(|kinds| !kinds.is_empty()) {
        check_brief(conn, task)?;
    }
    let caller = Caller {
        session: actor.session.as_deref(),
        landing_repo: None,
    };
    let current = current_for(&crate::Conn::of(conn, meta), task, &caller)?;
    check_reason(event, reason, current.needs_reason(&actor.roles, event))?;
    // A revisit always records itself, so the design it sends back is the operator's to decide
    // however it was fired ([`decisions::operator_only`]). A non-operator's send-back of a design
    // only the operator may approve carries the kinds that made it so: the row stays in the window
    // until the operator decides, so a resubmission declaring `none` cannot launder an undeclared
    // submission or a derived reversal.
    let carried;
    let declared = if event == WorkflowEvent::RevisitDesign {
        Some(&[Reason::Revisit][..])
    } else if event == WorkflowEvent::RejectDesign && !actor.roles.contains(&Role::Operator) {
        carried = current.operator_only();
        if carried.is_empty() {
            declared
        } else {
            Some(&carried[..])
        }
    } else {
        declared
    };
    if let Decision::Deny(no) = current.authorize(&actor.roles, event) {
        return Ok(Moved::Refused(grant_refusal(&current, &no.to_string())));
    }
    let via = current.via_for(&actor.roles, event).cloned();
    let mut facts = observe_facts(conn, task, &current)?;
    facts.stated = stated;
    let outcome = current.spec.graph.machine().apply(&facts, event);
    let moved = settle(
        conn,
        meta,
        task,
        &current,
        outcome,
        actor,
        reason,
        &facts,
        declared,
        via.as_ref(),
    )?;
    if let Moved::To {
        from, event, to, ..
    } = &moved
    {
        // The sessions acting on the task hear what the operator did to it, in this transaction.
        super::notice::post(
            conn,
            meta,
            crate::mq::now_ms(),
            &actor.principal,
            &super::notice::Change::Workflow {
                task,
                event: *event,
                from: *from,
                to: *to,
                reason: reason.map(str::to_owned),
            },
        )?;
    }
    Ok(moved)
}

/// Refuses a `submit_design` that declares an operator decision when the design governing `task`
/// lacks the decision brief ([`super::approvals::brief_gaps`]), or when the task has no design: the
/// operator reads the brief first, and an instruction nothing checks decays.
fn check_brief(conn: &Connection, task: ItemId) -> Result<()> {
    let body = item::get_content(conn, task)?.unwrap_or_default();
    let gaps = super::approvals::governing(&body).map_or_else(
        || vec!["a `Design:` section in the task's body".to_owned()],
        |design| super::approvals::brief_gaps(&design.text),
    );
    if gaps.is_empty() {
        return Ok(());
    }
    Err(invalid(format!(
        "a design the operator decides opens with the decision brief; this one lacks: {}",
        gaps.join("; ")
    )))
}

/// `refusal`, followed by why the caller's session grant did not admit it, when the caller's session
/// has one that did not apply ([`Current::skipped`]): a task out of scope is refused with a message
/// naming the scope.
#[must_use]
pub fn grant_refusal(current: &Current, refusal: &str) -> String {
    match &current.skipped {
        None => refusal.to_owned(),
        Some(s) if s.repos.is_empty() => format!(
            "{refusal}. This session's strategy `{}` grants nothing here: {}",
            s.source,
            s.miss.describe()
        ),
        Some(s) => format!(
            "{refusal}. This session's strategy `{}` (scope: {}) does not apply: {}; the task runs \
             `{}`",
            s.source,
            s.repos.join(", "),
            s.miss.describe(),
            current.source.strip_prefix("default:").unwrap_or(&current.source)
        ),
    }
}

/// The event of the row [`declare`] appends.
pub const DECLARE_EVENT: &str = "declare";

/// Add operator decisions to `task`'s design after it was submitted: a row at the current phase that
/// moves nothing and pins nothing. **Add-only** — a declaration can only narrow who approves, never
/// widen it — so anyone acting on the workflow may make one: a coordinator escalating a design it
/// thinks the operator should see, or jkb itself marking a change task (`revisit`).
///
/// # Errors
/// [`Error::Types`] for an empty declaration, or a database error.
pub fn declare(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    kinds: &[Reason],
    actor: &Actor,
) -> Result<()> {
    if kinds.is_empty() {
        return Err(invalid(
            "declare at least one operator decision: a declaration of none adds nothing",
        ));
    }
    let phase = current(conn, task)?.phase;
    append(
        conn,
        meta,
        task,
        DECLARE_EVENT,
        Some(phase),
        phase,
        actor,
        None,
        None,
        None,
        Some(kinds),
        None,
    )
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
        Reconciliation::Fired(outcome) => settle(
            conn, meta, task, &current, outcome, actor, None, &facts, None, None,
        ),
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
/// `via` is the session grant that admitted the landing, when one did (the landing's caller decided
/// it, as it asked): recorded on the `landed` row.
///
/// # Errors
/// A database error, or an unreadable strategy.
pub fn follow_landing(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    via: Option<&Via>,
) -> Result<Moved> {
    let current = current(conn, task)?;
    if current.phase.is_settled() {
        return Ok(Moved::AlreadyThere(current.phase));
    }
    let mut facts = observe_facts(conn, task, &current)?;
    facts.landed = Fact::Yes;
    let lifecycle = Actor {
        roles: Vec::new(),
        principal: "lifecycle".to_owned(),
        session: None,
    };
    let outcome = current
        .spec
        .graph
        .machine()
        .apply(&facts, WorkflowEvent::ObservedLanded);
    settle(
        conn, meta, task, &current, outcome, &lifecycle, None, &facts, None, via,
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
    let was = current(conn, task)?;
    append(
        conn,
        meta,
        task,
        SET_STRATEGY_EVENT,
        Some(was.phase),
        was.phase,
        actor,
        Some(&source),
        Some(&spec.to_json()?),
        None,
        None,
        None,
    )?;
    super::notice::post(
        conn,
        meta,
        crate::mq::now_ms(),
        &actor.principal,
        &super::notice::Change::TaskStrategy {
            task,
            old: Some(was.source),
            new: source,
        },
    )?;
    Ok(spec)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod decision_tests;

#[cfg(test)]
mod grant_tests;
