//! What a Claude Code session is called (`claude_session_names`, `V037`): the three rungs of the
//! name ladder that only the session itself can supply — the name the operator gave it, Claude Code's
//! own title for it, and the first line of the operator's first message. The ladder itself is decided
//! once, in [`crate::timeline::summary`]; this module only keeps its facts.
//!
//! - **The operator's name** ([`rename`]) is the ladder's first rung, kept with the session whatever
//!   process holds it. An empty name clears it. Who may rename is the op's to decide (`jkb-api`: the
//!   operator alone).
//! - **Claude's title** ([`observe`]) is what the hook last read: the operator's `/rename` inside
//!   Claude, else the title Claude generated, the one `claude --resume` lists. The newest wins, since
//!   Claude's own listing takes its newest title record too.
//! - **The first message** ([`observe`]) is recorded once: a later message never replaces it.
//!
//! What is only shown is normalised rather than refused, as the registry's working directory is: one
//! line, control characters dropped, cut to [`MAX_NAME_CHARS`]. A name that normalises to nothing is
//! no name. The session id is refused when malformed, by the check the registry shares.
//!
//! Not changelogged, like the registry beside it (`V037` says why), and pruned with its session.

use rusqlite::{params, Connection, OptionalExtension};

use crate::notify::check_session;
use crate::{Result, WriteMeta};

/// The longest name, title or first line kept, in characters; a longer one is cut.
pub const MAX_NAME_CHARS: usize = 200;

/// What the session's own records say it is called. Each is `None` when unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Names {
    /// The name the operator gave it.
    pub operator: Option<String>,
    /// Claude Code's own title for it.
    pub claude_title: Option<String>,
    /// The first line of the operator's first message.
    pub first_message: Option<String>,
}

/// `text` as one shown line: the first line that has anything on it, trimmed, with control characters
/// dropped and cut to [`MAX_NAME_CHARS`]; `None` when nothing is left. The hook sends only this of a
/// prompt, and the store applies it again to whatever it is sent.
#[must_use]
pub fn one_line(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let cleaned: String = line
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

/// The names `session` has, all `None` for a session with no row.
///
/// # Errors
/// A database error.
pub fn get(conn: &Connection, session: &str) -> Result<Names> {
    Ok(conn
        .prepare_cached(
            "SELECT operator_name, claude_title, first_message FROM claude_session_names \
             WHERE session = ?1",
        )?
        .query_row([session], |r| {
            Ok(Names {
                operator: r.get(0)?,
                claude_title: r.get(1)?,
                first_message: r.get(2)?,
            })
        })
        .optional()?
        .unwrap_or_default())
}

/// The operator named `session` `name`; a name that is empty once normalised clears it. Returns the
/// name as stored.
///
/// # Errors
/// A validation error for a malformed session id; or a database error.
pub fn rename(
    conn: &Connection,
    _meta: &WriteMeta,
    session: &str,
    name: &str,
    now: i64,
) -> Result<Option<String>> {
    check_session(session)?;
    let name = one_line(name);
    conn.prepare_cached(
        "INSERT INTO claude_session_names (session, operator_name, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(session) DO UPDATE SET operator_name = excluded.operator_name, \
             updated_at = excluded.updated_at",
    )?
    .execute(params![session, name, now])?;
    Ok(name)
}

/// The hook observed `session`'s first message and Claude's title. `first_message` is kept only when
/// none is recorded yet; `claude_title` replaces the recorded one. Either may be absent; with neither,
/// nothing is written. Returns whether anything changed.
///
/// # Errors
/// A validation error for a malformed session id; or a database error.
pub fn observe(
    conn: &Connection,
    _meta: &WriteMeta,
    session: &str,
    first_message: Option<&str>,
    claude_title: Option<&str>,
    now: i64,
) -> Result<bool> {
    check_session(session)?;
    let first = first_message.and_then(one_line);
    let title = claude_title.and_then(one_line);
    if first.is_none() && title.is_none() {
        return Ok(false);
    }
    // The WHERE keeps a hook event that changes nothing from writing: every prompt and every turn's
    // end sends the title it read, which is almost always the one already recorded.
    let changed = conn
        .prepare_cached(
            "INSERT INTO claude_session_names (session, claude_title, first_message, updated_at) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(session) DO UPDATE SET \
                 claude_title = coalesce(excluded.claude_title, claude_session_names.claude_title), \
                 first_message = coalesce(claude_session_names.first_message, \
                                          excluded.first_message), \
                 updated_at = excluded.updated_at \
             WHERE (excluded.claude_title IS NOT NULL \
                    AND excluded.claude_title IS NOT claude_session_names.claude_title) \
                OR (claude_session_names.first_message IS NULL \
                    AND excluded.first_message IS NOT NULL)",
        )?
        .execute(params![session, title, first, now])?;
    Ok(changed > 0)
}

/// Delete the names of every session the registry no longer holds and that nobody has named for
/// `older_than`, except `keep`'s: what the registry's prune leaves behind. Run by the same start.
pub(super) fn prune(conn: &Connection, older_than: i64, keep: &str) -> Result<()> {
    conn.prepare_cached(
        "DELETE FROM claude_session_names WHERE updated_at < ?1 AND session <> ?2 \
           AND session NOT IN (SELECT session FROM claude_sessions)",
    )?
    .execute(params![older_than, keep])?;
    Ok(())
}

#[cfg(test)]
mod tests;
