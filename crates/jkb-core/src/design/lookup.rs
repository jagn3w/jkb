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
pub fn span_lookup(
    conn: &crate::Conn<'_>,
    uid: &str,
    versions: &[&str],
) -> Result<Option<SpanLookup>> {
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

/// A run request's argv understood as `jkb design approve <span> --base <version>`: the span it
/// approves and the version it read the span in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApproveCommand {
    /// The span, as the argv names it.
    pub span: String,
    /// The version token, as the argv names it.
    pub base: String,
}

/// `argv` as `jkb design approve <span> --base <version>`, or `None` for anything else.
///
/// **Strict, never a guess.** The program is `jkb` on the `PATH` or the binary `setup.sh` installs
/// (`/home/<user>/.cargo/bin/jkb`, `/Users/<user>/.cargo/bin/jkb`) and nothing else — no `./jkb`, no
/// `env` or `VAR=` prefix. After `design approve` come exactly one span uid and one `--base`
/// (`--base v` or `--base=v`), in either order, and nothing more: any other flag (`--db`, `--find`,
/// a second `--base`), a second positional, or `--` means this does not understand the command.
/// The same grammar as the client's `design.approve` family (`ui/core/src/describeArgv.ts`); this is
/// the one `exec.describe` reports, and the one that ends a pending request when the operator
/// approves its span in Design ([`crate::exec::decline_approved`]).
#[must_use]
pub fn approve_command(argv: &[String]) -> Option<ApproveCommand> {
    let (program, words) = argv.split_first()?;
    if !is_jkb_program(program) {
        return None;
    }
    let (noun, rest) = words.split_first()?;
    let (verb, rest) = rest.split_first()?;
    if noun != "design" || verb != "approve" {
        return None;
    }
    let mut base: Option<&str> = None;
    let mut span: Option<&str> = None;
    let mut i = 0;
    while let Some(a) = rest.get(i) {
        i += 1;
        if !a.starts_with('-') {
            if span.replace(a).is_some() {
                return None;
            }
            continue;
        }
        let value = if a == "--base" {
            let v = rest.get(i).filter(|v| !v.starts_with('-'))?;
            i += 1;
            v.as_str()
        } else {
            a.strip_prefix("--base=")?
        };
        if base.replace(value).is_some() {
            return None;
        }
    }
    let (span, base) = (span?, base?);
    (is_span_uid(span) && is_version(base)).then(|| ApproveCommand {
        span: span.to_owned(),
        base: base.to_owned(),
    })
}

/// `jkb`, or `/home/<user>/.cargo/bin/jkb` / `/Users/<user>/.cargo/bin/jkb` with `<user>` of
/// `[A-Za-z0-9._-]+`.
fn is_jkb_program(p: &str) -> bool {
    if p == "jkb" {
        return true;
    }
    let Some(user) = p
        .strip_prefix("/home/")
        .or_else(|| p.strip_prefix("/Users/"))
        .and_then(|r| r.strip_suffix("/.cargo/bin/jkb"))
    else {
        return false;
    };
    !user.is_empty()
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// `span:` and one or more of `[0-9a-z]`.
fn is_span_uid(s: &str) -> bool {
    s.strip_prefix("span:").is_some_and(|r| {
        !r.is_empty()
            && r.bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
    })
}

/// A version token as `jkb design cat` prints it: `<seq>.<base64url>`.
fn is_version(s: &str) -> bool {
    s.split_once('.').is_some_and(|(seq, rest)| {
        !seq.is_empty()
            && seq.bytes().all(|b| b.is_ascii_digit())
            && !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

fn title(conn: &Connection, uid: &str) -> Result<String> {
    let id = design_id(conn, uid)?;
    Ok(item::get(conn, id)?
        .and_then(|m| m.content)
        .unwrap_or_default())
}
