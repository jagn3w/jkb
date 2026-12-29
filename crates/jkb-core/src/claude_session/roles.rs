//! The role the operator registered a Claude Code session as (`claude_session_roles`, `V041`; the
//! strategy-held design edits design, "Session roles").
//!
//! The dev container's credential is a coordinator grant, so every main session in the container
//! resolves as `coordinator` — the app's *Discuss* and *New prompt* sessions too, which write designs
//! with no task. The operator registers such a session as `designer` before it starts, with **one
//! scope**: a design (and every design nested under it), or a repo's designs (`designs/<repo>`,
//! including designs made there later — what a repo's drafting session needs, since the designs it
//! writes do not exist yet). Its main agent's tickets then resolve to that role, capped by what the
//! minting credential may grant (`jkb-api`'s `rbac::resolve`), and it is held to its scope and to
//! design writing alone (`rbac::authorize`), so a registration never exceeds the container credential.
//!
//! Who may register is the op's to decide (`session.role`: the operator alone). Not changelogged, like
//! a grant: `jkb undo` must not re-arm a registration the operator replaced.

use rusqlite::{params, Connection, OptionalExtension};

use crate::notify::check_session;
use crate::roles::Role;
use crate::{Error, Result};
use jkb_types::ItemId;

/// Where a registered session may write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionScope {
    /// One design and every design nested under it.
    Design(ItemId),
    /// Every design of one repo, under `designs/<repo>`, made before or after.
    Repo(String),
}

/// A session's registered role and its scope. `scope` is `None` only when the design it was
/// registered for is gone, which admits nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRole {
    /// The role.
    pub role: Role,
    /// Where it may write.
    pub scope: Option<SessionScope>,
}

/// Register `session` as `role` within `scope`, replacing any earlier registration.
///
/// # Errors
/// A malformed session id, a repo that is not one namespace segment, or a database error.
pub fn set(conn: &Connection, session: &str, role: Role, scope: &SessionScope) -> Result<()> {
    check_session(session)?;
    let (design, repo) = match scope {
        SessionScope::Design(d) => (Some(d.get()), None),
        SessionScope::Repo(r) => {
            if r.is_empty() || r.contains('/') || r == "." || r == ".." {
                return Err(Error::Types(jkb_types::Error::Validation(format!(
                    "`{r}` is not a repo name: a session's scope is `designs/<repo>` or one design"
                ))));
            }
            (None, Some(r.as_str()))
        }
    };
    conn.prepare_cached(
        "INSERT INTO claude_session_roles (session, role, design_id, repo, set_at)
         VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
         ON CONFLICT (session) DO UPDATE
            SET role = excluded.role, design_id = excluded.design_id, repo = excluded.repo,
                set_at = excluded.set_at",
    )?
    .execute(params![session, role.as_str(), design, repo])?;
    Ok(())
}

/// The role `session` was registered as, if any. A stored role this binary does not know reads as
/// no registration, which resolves to the minting credential's own role — never a laxer one.
///
/// # Errors
/// A database error.
pub fn get(conn: &Connection, session: &str) -> Result<Option<SessionRole>> {
    let row: Option<(String, Option<i64>, Option<String>)> = conn
        .prepare_cached(
            "SELECT role, design_id, repo FROM claude_session_roles WHERE session = ?1",
        )?
        .query_row([session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    Ok(row.and_then(|(role, design, repo)| {
        Role::parse(&role).ok().map(|role| SessionRole {
            role,
            scope: match (design, repo) {
                (Some(d), _) => Some(SessionScope::Design(ItemId::new(d))),
                (None, Some(r)) => Some(SessionScope::Repo(r)),
                (None, None) => None,
            },
        })
    }))
}

/// Whether design `design` is inside `scope`: the scope's design or one nested under it, or a design
/// homed under `designs/<repo>`.
///
/// # Errors
/// A database error.
pub fn covers(conn: &Connection, scope: &SessionScope, design: ItemId) -> Result<bool> {
    match scope {
        SessionScope::Design(root) => {
            let mut at = design;
            for _ in 0..64 {
                if at == *root {
                    return Ok(true);
                }
                match crate::design::tree::parent_of(conn, at)? {
                    Some(up) => at = up,
                    None => return Ok(false),
                }
            }
            Ok(false)
        }
        SessionScope::Repo(repo) => {
            Ok(crate::design::export::repo_of(conn, design)?.as_deref() == Some(repo.as_str()))
        }
    }
}
