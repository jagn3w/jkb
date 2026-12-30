//! A session's strategy: a scoped, live grant the operator sets on one session, read at each gated
//! act and never written onto a task (the Sessions design, "a session strategy is a scoped, live
//! grant read at the act, not a pin").
//!
//! The operator, and only the operator, sets it ([`set`]): a strategy, snapshotted when it is set (a
//! later redefinition never widens a running session), and a non-empty scope of repositories.
//! "App default" clears it. Setting it records one changelogged `claude_session_strategies` row and
//! **writes nothing to any task**: what it does is decided at each act, by
//! [`crate::workflow::store::current_for`], which widens the task's `approves_design` and `lands`
//! toggles for that session's main agent when the task is in scope, unclaimed or held by that
//! session, not pinned by the operator by hand, and its design touches no operator decision the
//! operator has not decided. Each act the grant admits records it (`via`).
//!
//! So a released claim carries nothing, a task out of scope is refused with a message naming the
//! scope, and clearing the grant takes effect at the next act.
//!
//! A row written before scopes existed (V040: no scope, no spec) grants nothing, and neither does a
//! scope this binary cannot read: a legacy or unknown choice fails toward the operator.
//!
//! **Permission is checked here, in the callee**, as [`crate::workflow::store::set_strategy`] checks
//! it: no op or verb can set a session's strategy without the operator's role.

use jkb_fsm::State as _;
use jkb_types::{Error as TypeError, ItemId, TaskStatus};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::json;

use crate::changelog::{self, Entity, Op};
use crate::notify::check_session;
use crate::roles::Role;
use crate::workflow::store::{self as wf, Actor, SessionGrant};
use crate::workflow::strategy::StrategySpec;
use crate::workflow::Phase;
use crate::{item, timeline, Error, Result, WriteMeta};

/// A session's strategy for its new work (V040), keyed by the row's `id`: the operator's choice,
/// undone like any other — chosen again (an update), or cleared to the app default (a delete).
pub static CLAUDE_SESSION_STRATEGIES_SPEC: changelog::EntitySpec = changelog::EntitySpec {
    table: "claude_session_strategies",
    insert_inverse: changelog::InsertInverse::DeleteRow,
    inverses: &[
        (Op::Update, changelog::Inverse::Columns),
        (Op::Delete, changelog::Inverse::ReinsertRow),
    ],
    selection: changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`CLAUDE_SESSION_STRATEGIES_SPEC`]'s entity.
pub const CLAUDE_SESSION_STRATEGIES: Entity = Entity::new(&CLAUDE_SESSION_STRATEGIES_SPEC);

fn invalid(msg: impl Into<String>) -> Error {
    Error::Types(TypeError::Validation(msg.into()))
}

/// What `session` chose: a strategy name, or `None` for the app default. A choice that grants nothing
/// (one with no scope) is still named here; [`row`] says whether it grants.
///
/// # Errors
/// A database error.
pub fn get(conn: &Connection, session: &str) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT strategy FROM claude_session_strategies WHERE session = ?1")?
        .query_row([session], |r| r.get(0))
        .optional()?)
}

pub use crate::workflow::store::GrantRow;

/// The stored scope: the repositories a grant applies in. An unknown key is refused (a newer jkb's
/// narrowing this binary cannot honour), and the row then grants nothing.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    repos: Vec<String>,
}

/// `session`'s stored choice, if it made one.
///
/// # Errors
/// A database error.
pub fn row(conn: &Connection, session: &str) -> Result<Option<GrantRow>> {
    type Stored = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let found: Option<Stored> = conn
        .prepare_cached(
            "SELECT strategy, set_at, scope, spec, source FROM claude_session_strategies
              WHERE session = ?1",
        )?
        .query_row([session], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    let Some((strategy, set_at, scope, spec, source)) = found else {
        return Ok(None);
    };
    let grant = (|| {
        let (Some(scope), Some(spec)) = (scope, spec) else {
            return Err(format!(
                "`{strategy}` was chosen before a session's strategy named the repositories it \
                 applies in, so it grants nothing until the operator chooses it again with a scope"
            ));
        };
        let scope: Scope = serde_json::from_str(&scope).map_err(|e| {
            format!("its scope cannot be read by this jkb ({e}), so it grants nothing")
        })?;
        if scope.repos.is_empty() {
            return Err("its scope names no repository, so it grants nothing".to_owned());
        }
        let spec = StrategySpec::from_json(&spec).map_err(|e| e.to_string())?;
        Ok(SessionGrant {
            session: session.to_owned(),
            source: source.unwrap_or_else(|| strategy.clone()),
            spec,
            repos: scope.repos,
            set_at: set_at.clone(),
        })
    })();
    Ok(Some(GrantRow {
        strategy,
        set_at,
        grant,
    }))
}

/// `session`'s usable grant, if it has one ([`row`]).
///
/// # Errors
/// A database error.
pub fn grant(conn: &Connection, session: &str) -> Result<Option<SessionGrant>> {
    Ok(row(conn, session)?.and_then(|r| r.grant.ok()))
}

/// The repositories `repos` names, each resolved to its key ([`crate::onboard::repo_key`]) and
/// required to be one jkb knows (`repos/<key>`), each once, in the order given.
///
/// # Errors
/// [`Error::Types`] for an empty list, a malformed name, or a repository jkb does not know.
fn scope_of(conn: &Connection, repos: &[String]) -> Result<Vec<String>> {
    let known = || -> Result<String> {
        let names: Vec<String> = crate::ns::children(conn, "repos")?
            .into_iter()
            .filter_map(|(_, p)| p.strip_prefix("repos/").map(str::to_owned))
            .collect();
        Ok(if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        })
    };
    let given: Vec<&str> = repos
        .iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
        .collect();
    if given.is_empty() {
        return Err(invalid(format!(
            "a session's strategy names at least one repository it applies in (`--repo <key>`; jkb \
             knows: {}): with no scope it would widen who approves and lands everywhere",
            known()?
        )));
    }
    let mut out: Vec<String> = Vec::new();
    for name in given {
        let key = crate::onboard::repo_key(name)?;
        let resolved = crate::protected::resolve_repo(conn, &key)?;
        if !resolved.is_registered() {
            return Err(invalid(format!(
                "no repository `{name}` (jkb knows: {})",
                known()?
            )));
        }
        let key = resolved.as_str().to_owned();
        if !out.contains(&key) {
            out.push(key);
        }
    }
    Ok(out)
}

/// A task a grant would widen, as a preview names it ([`preview`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Widen {
    /// The task.
    pub id: ItemId,
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its workflow phase.
    pub phase: Phase,
    /// Who acts at that phase now, under the task's own strategy.
    pub now: Role,
    /// Who acts there under the grant.
    pub after: Role,
}

/// The tasks a held, unsettled task of `session`'s, or an unclaimed one waiting at `design_review`
/// or `landable`, that the grant would widen: in scope, held by nobody else, not pinned by hand,
/// touching no undecided operator decision, and whose toggles would grow.
fn widened(conn: &crate::Conn<'_>, grant: &SessionGrant) -> Result<Vec<Widen>> {
    let mut ids: Vec<ItemId> = timeline::holds_of(conn, &grant.session)?
        .into_iter()
        .filter(|h| !h.elsewhere)
        .map(|h| h.id)
        .collect();
    let sql = format!(
        "SELECT i.id FROM items i
          WHERE i.kind = 'task' AND i.claimant_id IS NULL
            AND {} IN ('design_review', 'landable')
          ORDER BY i.id",
        wf::CURRENT_PHASE_SQL
    );
    let waiting = conn
        .prepare_cached(&sql)?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in waiting {
        let id = ItemId::new(id);
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let metas = item::get_many(conn, &ids)?;
    let mut out = Vec::new();
    for id in ids {
        let Some(meta) = metas.get(&id) else {
            continue;
        };
        if TaskStatus::is_terminal_str(meta.status.as_deref()) {
            continue;
        }
        let mut cur = match wf::current(conn, id) {
            Ok(c) => c,
            // A strategy this binary cannot read is left alone, never guessed.
            Err(Error::Types(_)) => continue,
            Err(e) => return Err(e),
        };
        if cur.phase.is_settled() || wf::grant_applies(conn, id, &cur, grant, None)?.is_some() {
            continue;
        }
        let (now, _) = cur.next_actor(meta.status.as_deref());
        wf::widen(&mut cur, grant);
        if cur.spec.toggles == cur.own.toggles {
            continue;
        }
        let (after, _) = cur.next_actor(meta.status.as_deref());
        out.push(Widen {
            id,
            uid: meta.uid.clone(),
            title: item::title_of(meta),
            phase: cur.phase,
            now,
            after,
        });
    }
    Ok(out)
}

/// What setting `strategy` with scope `repos` on `session` would widen, now: nothing is written. The
/// app default (`None`) widens nothing.
///
/// # Errors
/// [`Error::Types`] for a malformed session id, an unknown strategy, or a scope [`set`] would refuse;
/// a database error.
pub fn preview(
    conn: &crate::Conn<'_>,
    session: &str,
    strategy: Option<&str>,
    repos: &[String],
) -> Result<Vec<Widen>> {
    check_session(session)?;
    let Some(name) = strategy.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let (source, spec) = wf::resolve_strategy(conn, name)?;
    let grant = SessionGrant {
        session: session.to_owned(),
        source,
        spec,
        repos: scope_of(conn, repos)?,
        set_at: String::new(),
    };
    widened(conn, &grant)
}

/// The operator sets `strategy` on `session`, applying in the repositories `repos` names (`None`:
/// "App default", which clears it and takes no repositories). Returns what it widens now
/// ([`preview`]'s answer). Nothing is written to any task.
///
/// # Errors
/// [`Error::Types`] for a caller without the operator's role, a malformed session id, an unknown
/// strategy, an empty scope or a repository jkb does not know, or repositories given with the app
/// default; a database error.
pub fn set(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    strategy: Option<&str>,
    repos: &[String],
    actor: &Actor,
) -> Result<Vec<Widen>> {
    if !actor.roles.contains(&Role::Operator) {
        return Err(invalid(
            "only the operator chooses a session's workflow strategy — a session choosing a laxer \
             one for its own work is what the strategy exists to prevent",
        ));
    }
    check_session(session)?;
    // What the session ran before, as its notice says it: the choice and its scope.
    let old = row(conn, session)?.map(|r| {
        let repos = r.grant.map(|g| g.repos).unwrap_or_default();
        (r.strategy, repos)
    });
    let Some(name) = strategy.map(str::trim).filter(|s| !s.is_empty()) else {
        if repos.iter().any(|r| !r.trim().is_empty()) {
            return Err(invalid(
                "the app default clears the session's strategy, and takes no repositories",
            ));
        }
        record(conn, meta, session, None)?;
        told(conn, meta, session, actor, old, None)?;
        return Ok(Vec::new());
    };
    let (source, spec) = wf::resolve_strategy(conn, name)?;
    let repos = scope_of(conn, repos)?;
    let set_at = record(
        conn,
        meta,
        session,
        Some(&Choice {
            strategy: name,
            source: &source,
            spec: &spec.to_json()?,
            scope: &json!({ "repos": repos }).to_string(),
        }),
    )?;
    told(
        conn,
        meta,
        session,
        actor,
        old,
        Some((name.to_owned(), repos.clone())),
    )?;
    widened(
        &crate::Conn::of(conn, meta),
        &SessionGrant {
            session: session.to_owned(),
            source,
            spec,
            repos,
            set_at: set_at.unwrap_or_default(),
        },
    )
}

/// The session hears that the operator changed its strategy, `old` -> `new`, in the set's own
/// transaction.
fn told(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    actor: &Actor,
    old: Option<(String, Vec<String>)>,
    new: Option<(String, Vec<String>)>,
) -> Result<()> {
    crate::workflow::notice::post(
        conn,
        meta,
        crate::mq::now_ms(),
        &actor.principal,
        &crate::workflow::notice::Change::SessionStrategy {
            session: session.to_owned(),
            old,
            new,
        },
    )?;
    Ok(())
}

/// What a set writes.
struct Choice<'a> {
    strategy: &'a str,
    source: &'a str,
    spec: &'a str,
    scope: &'a str,
}

/// The row's every column but its id, as the changelog records it.
fn state(
    strategy: &str,
    set_at: &str,
    scope: Option<&str>,
    spec: Option<&str>,
    source: Option<&str>,
) -> serde_json::Value {
    json!({ "strategy": strategy, "set_at": set_at, "scope": scope, "spec": spec, "source": source })
}

/// The session's row, written (`Some`) or deleted (`None`), with its changelog entry naming every
/// column ([`crate::undo::check_restorable`]). Returns the new `set_at` when it wrote one.
fn record(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    choice: Option<&Choice<'_>>,
) -> Result<Option<String>> {
    type Before = (
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let before: Option<Before> = conn
        .prepare_cached(
            "SELECT id, strategy, set_at, scope, spec, source FROM claude_session_strategies
              WHERE session = ?1",
        )?
        .query_row([session], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .optional()?;
    match (choice, before) {
        (None, None) => Ok(None),
        (None, Some((id, was, at, scope, spec, source))) => {
            conn.prepare_cached("DELETE FROM claude_session_strategies WHERE id = ?1")?
                .execute([id])?;
            let mut was = state(
                &was,
                &at,
                scope.as_deref(),
                spec.as_deref(),
                source.as_deref(),
            );
            was["id"] = json!(id);
            was["session"] = json!(session);
            changelog::append(
                conn,
                meta,
                Op::Delete,
                CLAUDE_SESSION_STRATEGIES,
                &id.to_string(),
                Some(&was),
                None,
            )?;
            Ok(None)
        }
        (Some(c), before) => {
            let (id, at): (i64, String) = conn
                .prepare_cached(
                    "INSERT INTO claude_session_strategies
                         (session, strategy, set_at, scope, spec, source)
                     VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?3, ?4, ?5)
                     ON CONFLICT(session) DO UPDATE SET strategy = excluded.strategy,
                         set_at = excluded.set_at, scope = excluded.scope, spec = excluded.spec,
                         source = excluded.source
                     RETURNING id, set_at",
                )?
                .query_row(
                    params![session, c.strategy, c.scope, c.spec, c.source],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
            let before = before.map(|(_, was, at, scope, spec, source)| {
                state(
                    &was,
                    &at,
                    scope.as_deref(),
                    spec.as_deref(),
                    source.as_deref(),
                )
            });
            changelog::upsert(
                conn,
                meta,
                CLAUDE_SESSION_STRATEGIES,
                &id.to_string(),
                before.as_ref(),
                Some(&state(
                    c.strategy,
                    &at,
                    Some(c.scope),
                    Some(c.spec),
                    Some(c.source),
                )),
            )?;
            Ok(Some(at))
        }
    }
}

#[cfg(test)]
mod tests;
