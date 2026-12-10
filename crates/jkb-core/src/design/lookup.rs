//! A span as something else names it — a run request's argv, say: its design, its words now and in
//! the versions the namer read, and whether its approval holds. A read, so a client can show what a
//! `jkb design approve` would approve without re-deriving any of it.

use rusqlite::Connection;

use super::{design_id, load, load_base, slice, span_item, view, Version, KIND, SPAN_KIND};
use crate::{item, Error, Result};

/// A span's words in one version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanAt {
    /// The version token, as named.
    pub version: String,
    /// The span's words in it; `None` when the span was not anchored there (or covered nothing).
    pub text: Option<String>,
}

/// A span, looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanLookup {
    /// The span.
    pub uid: String,
    /// The design that contains it.
    pub design: String,
    /// That design's title.
    pub design_title: String,
    /// Who approves it: `operator` or `claude`.
    pub reviewer: String,
    /// Whether the document still anchors it.
    pub anchored: bool,
    /// Its state now: `PROPOSED`, `APPROVED`, `STAGED` or `IMPLEMENTED`.
    pub state: String,
    /// Its words now.
    pub text: String,
    /// Who approved it, if anyone did.
    pub approved_by: Option<String>,
    /// When.
    pub approved_at: Option<String>,
    /// The version the approval read it in.
    pub approved_version: Option<String>,
    /// Its words in each of the named versions that is a version of its design, in the order named.
    /// A token that is not one of its design's versions is left out.
    pub at: Vec<SpanAt>,
}

/// Span `uid` with its words now and in each of `versions` that is a version of its design, or
/// `None` when `uid` names no design span.
///
/// # Errors
/// A span naming no design, a stored update that does not decode, or a database error.
pub fn span_lookup(conn: &Connection, uid: &str, versions: &[&str]) -> Result<Option<SpanLookup>> {
    if kind_of(conn, uid)?.as_deref() != Some(SPAN_KIND) {
        return Ok(None);
    }
    let (span, design, design_uid) = span_item(conn, uid)?;
    let (doc, _) = load(conn, design)?;
    let text = doc.text();
    let now = view(conn, &span, &doc, &text)?;
    let mut at = Vec::new();
    for token in versions {
        let Ok(version) = Version::parse(token) else {
            continue;
        };
        let read = match load_base(conn, design, &version, &doc) {
            Ok(read) => read,
            // Not a version of this design: it names something else.
            Err(Error::Types(_)) => continue,
            Err(e) => return Err(e),
        };
        let words = read.text();
        at.push(SpanAt {
            version: (*token).to_owned(),
            text: read
                .range(uid)
                .filter(|(s, e)| s < e)
                .map(|(s, e)| slice(&words, s, e)),
        });
    }
    let approved_version = span
        .approval()
        .and_then(|a| a.get("version"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    Ok(Some(SpanLookup {
        uid: now.uid,
        design_title: title(conn, &design_uid)?,
        design: design_uid,
        reviewer: now.reviewer.as_str().to_owned(),
        anchored: now.anchored,
        state: now.state.as_str().to_owned(),
        text: now.text,
        approved_by: now.approved_by,
        approved_at: now.approved_at,
        approved_version,
        at,
    }))
}

/// Design `uid`'s title, or `None` when `uid` names no design.
///
/// # Errors
/// A database error.
pub fn design_title(conn: &Connection, uid: &str) -> Result<Option<String>> {
    if kind_of(conn, uid)?.as_deref() != Some(KIND) {
        return Ok(None);
    }
    title(conn, uid).map(Some)
}

fn kind_of(conn: &Connection, uid: &str) -> Result<Option<String>> {
    Ok(match item::id_for_uid(conn, uid)? {
        Some(id) => item::get(conn, id)?.map(|m| m.kind),
        None => None,
    })
}

fn title(conn: &Connection, uid: &str) -> Result<String> {
    let id = design_id(conn, uid)?;
    Ok(item::get(conn, id)?
        .and_then(|m| m.content)
        .unwrap_or_default())
}
