//! `docs/` generated from designs (design D55.5–6).
//!
//! A design's **export** is its approved text with no span markers, under one header line naming
//! the design, the version it was rendered at, and the blake3 of the text below the header. The
//! header is also how a generated file is recognised: [`parse`] reads it back, and a file without
//! it is hand-written and never checked.
//!
//! The hash is what makes the drift check database-free (D55.6, amended): `jkb design export
//! --check` re-hashes each generated file's body and compares it with the hash its header records,
//! so a hand edit fails the gate on any machine — CI included — without opening a database or
//! reaching a daemon. Whether the design has moved on since is a different question, asked only
//! with the live design at hand (`--check --against-db`). Rendering is pure ([`render`]), so that
//! comparison re-renders in memory exactly what an export writes.
//!
//! A design's doc target (a repo-relative path under `docs/`) and the files it was made from (each
//! with the blake3 of its content then) are rows of their own (V026), so each write undoes alone.
//!
//! An export carries the current state only. A design flagged **history** (V046, [`set_history`])
//! keeps its text in jkb but is left out of its parent's export together with everything under it
//! ([`tree_text`] skips it, so no export path can forget to), and each exported file is held to a
//! word budget ([`EXPORT_WORD_BUDGET`], with [`BUDGET_RATCHET`] capping the files over it today) that
//! the database-free `--check` enforces, so growth forces consolidation instead of appending.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use super::{design_id, invalid, read, DesignText, SpanState, Version};
use crate::changelog;
use crate::Result;
use jkb_types::ItemId;

/// The start of a generated file's first line.
pub const GENERATED: &str = "<!-- generated from jkb design ";

/// The directory every doc target lives under, so the drift check (which scans it) sees every
/// generated file.
pub const DOCS_DIR: &str = "docs/";

/// The most words an exported file's body may hold (about 600 wrapped lines, about 10k tokens): a
/// record over it is consolidated, not appended to. Counted by [`words`]; `jkb design export
/// --check` fails a generated file over its [`word_budget`].
pub const EXPORT_WORD_BUDGET: usize = 7_500;

/// The generated files over [`EXPORT_WORD_BUDGET`] when the budget was introduced, each capped at its
/// word count then: such a file may shrink but never grow past its cap, and the consolidation pass
/// that brings it under the budget deletes its entry in the same change (`--check` reports an entry
/// for a file under the budget as stale). A pass that only shrinks a file recuts its cap to the new
/// count in the same change. Raising a cap is a visible code change.
pub const BUDGET_RATCHET: &[(&str, usize)] = &[
    ("docs/agents-and-roles.md", 22_477),
    ("docs/code-factory.md", 32_199),
    ("docs/daemon-and-messaging.md", 22_422),
    ("docs/foundation.md", 10_796),
    ("docs/git-hooks-installer.md", 8_624),
    ("docs/sandbox-and-container.md", 16_526),
    ("docs/task-lifecycle.md", 16_503),
];

/// The words of an exported body: its whitespace-separated runs.
#[must_use]
pub fn words(body: &str) -> usize {
    body.split_whitespace().count()
}

/// The word budget of the generated file at repo-relative `path`: its [`BUDGET_RATCHET`] cap when it
/// has one, else [`EXPORT_WORD_BUDGET`].
#[must_use]
pub fn word_budget(path: &str) -> usize {
    ratchet_cap(path).unwrap_or(EXPORT_WORD_BUDGET)
}

/// `path`'s [`BUDGET_RATCHET`] cap, if it has one.
#[must_use]
pub fn ratchet_cap(path: &str) -> Option<usize> {
    BUDGET_RATCHET
        .iter()
        .find(|(p, _)| *p == path)
        .map(|(_, cap)| *cap)
}

/// What is wrong with the size of the generated file at `path` whose body is `body`, or `None`: over
/// its [`word_budget`], or a [`BUDGET_RATCHET`] entry for a file now under [`EXPORT_WORD_BUDGET`]
/// (stale: the entry is deleted with the pass that consolidated the file, so the budget holds it
/// again). Pure, so the database-free check and its tests ask the same function.
#[must_use]
pub fn budget_problem(path: &str, body: &str) -> Option<String> {
    let n = words(body);
    let budget = word_budget(path);
    if n > budget {
        let what = if ratchet_cap(path).is_some() {
            "its ratchet cap"
        } else {
            "the budget"
        };
        return Some(format!(
            "{path}: {n} words, budget {budget}, over by {} — consolidate it (move narrative to the \
             design's History child) rather than growing it past {what}",
            n - budget
        ));
    }
    if ratchet_cap(path).is_some() && n <= EXPORT_WORD_BUDGET {
        return Some(format!(
            "{path}: {n} words, under the {EXPORT_WORD_BUDGET}-word budget, so its \
             `BUDGET_RATCHET` entry is stale — delete the entry in `jkb_core::design::export`"
        ));
    }
    None
}

/// Between the design's uid and the version token in the header.
const VERSION_AT: &str = ", edit there (version ";
/// Between the version token and the body's hash.
const HASH_AT: &str = ", blake3 ";
/// The header's end.
const CLOSE: &str = ") -->";

/// A file a design was made from: its repo-relative path and the blake3 of its content then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Relative to the repository root.
    pub path: String,
    /// Lowercase hex blake3 of the content when it was recorded.
    pub blake3: String,
}

/// What a design records about its export and its sources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesignMeta {
    /// Where its export is written, relative to the repository root.
    pub doc_target: Option<String>,
    /// The files it was made from, in the order they were first recorded.
    pub sources: Vec<Source>,
    /// Flagged history ([`set_history`]): left out of its parent's export, with everything under it.
    pub history: bool,
}

/// A design rendered for its doc target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    /// The design.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The repo it belongs to (the segment after `designs/` in its namespace); its doc target is a
    /// path in that repo's checkout.
    pub repo: Option<String>,
    /// Where it is written; `None` when the design names no target yet.
    pub doc_target: Option<String>,
    /// The version it was rendered at.
    pub version: Version,
    /// The whole file: the header line, then the approved text.
    pub text: String,
}

/// Lowercase hex blake3 of an export's body, as its header records it.
#[must_use]
pub fn body_hash(body: &str) -> String {
    crate::blob::hash_bytes(body.as_bytes())
}

/// The header line (without its newline) of a design exported at `version` with `body` below it.
#[must_use]
pub fn header(uid: &str, version: &Version, body: &str) -> String {
    format!(
        "{GENERATED}{uid}{VERSION_AT}{}{HASH_AT}{}{CLOSE}",
        version.token(),
        body_hash(body)
    )
}

/// What a file's first line says it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Generated<'a> {
    /// No generated header: hand-written, and not checked.
    Hand,
    /// A first line that claims to be the generated header but does not read as one — trimmed by
    /// hand, or preceded by a byte-order mark or whitespace. Never silently taken as hand-written:
    /// that would let a generated file out of the check by damaging its first line.
    Malformed(&'static str),
    /// A generated file.
    File {
        /// The design it names.
        uid: &'a str,
        /// The version token it was rendered at (information for the reader only).
        version: &'a str,
        /// The blake3 its header records for the body.
        blake3: &'a str,
        /// Everything after the header line.
        body: &'a str,
    },
}

impl Generated<'_> {
    /// For a generated file, whether its body is still the one its header records — `false` means
    /// it was edited by hand since it was exported.
    #[must_use]
    pub fn intact(&self) -> bool {
        match self {
            Self::File { blake3, body, .. } => body_hash(body) == *blake3,
            Self::Hand | Self::Malformed(_) => false,
        }
    }
}

/// Whether `line`, leading whitespace and a byte-order mark aside, starts as the header does.
fn starts_like_header(line: &str) -> bool {
    line.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace())
        .starts_with(GENERATED.trim_end())
}

/// Read a file's generated header, if it has one.
///
/// Only the first line decides. A first line that starts like the header but is not exactly one
/// (trimmed, indented, a byte-order mark in front) is [`Generated::Malformed`], never hand-written.
/// A header pushed below the first line (something added above it) is not looked for: the file
/// reads as hand-written. Telling that apart from a hand-written doc that quotes the header — in a
/// fenced or indented code block, in any of their nestings — was a Markdown parser's job, and the
/// guarantee is the narrower one.
#[must_use]
pub fn parse(file: &str) -> Generated<'_> {
    let (first, body) = file.split_once('\n').unwrap_or((file, ""));
    let Some(rest) = first.strip_prefix(GENERATED) else {
        return if starts_like_header(first) {
            Generated::Malformed(
                "its first line looks like the generated header but is not exactly one",
            )
        } else {
            Generated::Hand
        };
    };
    let parsed = rest.split_once(VERSION_AT).and_then(|(uid, tail)| {
        let (version, blake3) = tail.strip_suffix(CLOSE)?.split_once(HASH_AT)?;
        let hex = blake3.len() == 64
            && blake3
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let word = |w: &str| !w.is_empty() && !w.contains(char::is_whitespace);
        (word(uid) && word(version) && hex).then_some((uid, version, blake3))
    });
    match parsed {
        Some((uid, version, blake3)) => Generated::File {
            uid,
            version,
            blake3,
            body,
        },
        None => Generated::Malformed(
            "its generated header does not read (it must name the design, the version and the \
             body's blake3)",
        ),
    }
}

/// The design a generated file names in its header; `None` for a file that is not (or not
/// readably) generated.
#[must_use]
pub fn generated_from(file: &str) -> Option<&str> {
    match parse(file) {
        Generated::File { uid, .. } => Some(uid),
        Generated::Hand | Generated::Malformed(_) => None,
    }
}

/// The design's approved text: every span the document still anchors and whose approval holds
/// (APPROVED, STAGED or IMPLEMENTED), in text order, each written as **its approved words** (D53.5):
/// the words it attests to, those a pending change removes included, where they were, and never the
/// words a pending change adds. So the export only ever publishes words someone attested, whatever
/// is being edited: "We must not log tokens." with "not" deleted, pending, still exports whole.
/// Everything else is PROPOSED and left out — uncovered text, an unapproved span, and a span whose
/// anchors were moved off its words (demoted), as a whole.
#[must_use]
pub fn approved_text(design: &DesignText) -> String {
    let text = &design.text;
    // Spans come in text order already (two at one offset in the order their words were).
    let mut out = String::new();
    // Overlapping spans may both hold a word: each byte is written once.
    let mut at = 0;
    for s in design
        .spans
        .iter()
        .filter(|s| s.anchored && s.state != SpanState::Proposed)
    {
        let (start, end) = (
            super::crdt::utf16_to_byte(text, s.start),
            super::crdt::utf16_to_byte(text, s.end),
        );
        let start = start.max(at);
        // An emptied span sits at a point, which a neighbour widened over the text written in its
        // place may cover the start of: its removed words are still its own to write.
        let whole = start == super::crdt::utf16_to_byte(text, s.start) || s.start == s.end;
        let words: String = if whole {
            s.pieces
                .iter()
                .filter(|p| !p.added)
                .map(|p| p.text.as_str())
                .collect()
        } else {
            text[start..end.max(start)].to_owned()
        };
        if words.is_empty() {
            continue;
        }
        if !out.is_empty() && start > at {
            separate(&mut out, &text[at..start], &words);
        }
        out.push_str(&words);
        at = end.max(start);
    }
    out
}

/// What a skipped `gap` of PROPOSED text leaves between two approved spans — never the gap's words,
/// at most a paragraph break. Decided by blank lines: when the gap, read together with the line
/// break the output already ends in, holds an empty or whitespace-only line, the spans were separate
/// paragraphs and the output's trailing whitespace becomes exactly one blank line. Otherwise the line structure is kept
/// without adding any: a line break if the gap had one and the output does not end a line already,
/// else a space — unless the approved words either side already hold one (`next` is the span after
/// the gap), as they do when PROPOSED text sits between two approved spans of one sentence: "We
/// must never not" with "never " in no span exports "We must not", never "We must  not".
///
/// Each simpler rule broke something: no separator ran spans quoted without their trailing newline
/// together (`Decided.## D2`, round 2); counting the gap's line ends put a blank line where one table
/// row was skipped, splitting the table (round 3); adding nothing after a line end merged two
/// approved paragraphs into one (round 4).
fn separate(out: &mut String, gap: &str, next: &str) {
    let content = out.trim_end().len();
    let joined = format!("{}{gap}", &out[content..]);
    let lines: Vec<&str> = joined.split('\n').collect();
    let blank = lines.len() > 2
        && lines[1..lines.len() - 1]
            .iter()
            .any(|l| l.trim().is_empty());
    // Indentation the span took along after its last line break belongs to the skipped line, not
    // to the output: kept, it made a tight list loose.
    if let Some(at) = out[content..].rfind('\n') {
        out.truncate(content + at + 1);
    }
    if blank {
        // Whatever whitespace the output ends in (a line break, an indentation the span took
        // along) is replaced by exactly one blank line.
        out.truncate(out.trim_end().len());
        out.push_str("\n\n");
    } else if gap.contains('\n') {
        if !out.ends_with('\n') {
            out.push('\n');
        }
    } else if !out.ends_with(char::is_whitespace) && !next.starts_with(char::is_whitespace) {
        out.push(' ');
    }
}

/// The whole generated file for `design`: the header, then its approved text, ending in a newline
/// (an editor or formatter adds one, and that alone must not read as drift).
#[must_use]
pub fn render(design: &DesignText) -> String {
    render_body(design, approved_text(design))
}

/// The generated file for `design` with `body` as its approved text.
fn render_body(design: &DesignText, mut body: String) -> String {
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    let mut out = header(&design.uid, &design.version, &body);
    out.push('\n');
    out.push_str(&body);
    out
}

/// `design`'s approved text followed by each nested design's, depth first, in order, a blank line
/// between them: a split design exports to the one file it did before it was split, so `docs/` and
/// the table that points at it do not change. A design flagged history is left out together with
/// everything under it: the skip is here, in the one function every export renders through, so no
/// export path can forget it.
fn tree_text(conn: &crate::Conn<'_>, id: ItemId, design: &DesignText) -> Result<String> {
    let mut body = approved_text(design);
    inline_children(conn, id, &mut body)?;
    Ok(body)
}

/// Append to `body` the approved text of each design under `id`, depth first, skipping a history
/// design's whole subtree.
fn inline_children(conn: &crate::Conn<'_>, id: ItemId, body: &mut String) -> Result<()> {
    for (child_id, child) in super::tree::children_of(conn, id)? {
        if history_item(conn, child_id)? {
            continue;
        }
        // A retired design leaves every export, the one its parent inlines it into included.
        if !super::retired_item(conn, child_id)? {
            let text = approved_text(&super::read(conn, &child)?);
            if !text.trim().is_empty() {
                body.truncate(body.trim_end().len());
                if !body.is_empty() {
                    body.push_str("\n\n");
                }
                body.push_str(&text);
            }
        }
        inline_children(conn, child_id, body)?;
    }
    Ok(())
}

/// The repo a design belongs to: the segment after `designs/` in its primary namespace.
///
/// # Errors
/// A database error.
pub fn repo_of(conn: &Connection, id: ItemId) -> Result<Option<String>> {
    Ok(crate::item::primary_namespace(conn, id)?.and_then(|ns| repo_in(&ns)))
}

/// The repo a design's namespace names: the segment after `designs/`.
#[must_use]
pub fn repo_in(namespace: &str) -> Option<String> {
    namespace
        .strip_prefix(super::ROOT)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.split('/').next())
        .filter(|r| !r.is_empty())
        .map(str::to_owned)
}

/// A design's export metadata, by its item id.
pub(super) fn meta_of(conn: &Connection, id: ItemId) -> Result<DesignMeta> {
    let doc_target = conn
        .prepare_cached("SELECT path FROM design_doc_targets WHERE design_id = ?1")?
        .query_row([id.get()], |r| r.get(0))
        .optional()?;
    let sources = conn
        .prepare_cached("SELECT path, blake3 FROM design_sources WHERE design_id = ?1 ORDER BY id")?
        .query_map([id.get()], |r| {
            Ok(Source {
                path: r.get(0)?,
                blake3: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(DesignMeta {
        doc_target,
        sources,
        history: history_item(conn, id)?,
    })
}

/// Whether design item `id` is itself flagged history ([`set_history`]).
pub(crate) fn history_item(conn: &Connection, id: ItemId) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM design_history WHERE design_id = ?1")?
        .query_row([id.get()], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Whether design `uid` is flagged history.
///
/// # Errors
/// An unknown design, or a database error.
pub fn is_history(conn: &Connection, uid: &str) -> Result<bool> {
    history_item(conn, design_id(conn, uid)?)
}

/// Flag design `uid` history, or clear the flag (`history = false`). A history design keeps its text
/// in jkb, and is left out of its parent's export together with everything under it. Setting the
/// state it is already in is a no-op. Each write is one row inserted or deleted, logged so `jkb undo`
/// takes it back alone.
///
/// # Errors
/// An unknown or retired design, or flagging one that has a doc target of its own (its file would
/// stop being exported).
pub fn set_history(
    conn: &Connection,
    meta: &crate::WriteMeta,
    uid: &str,
    history: bool,
) -> Result<()> {
    let id = design_id(conn, uid)?;
    refuse_retired(conn, id, uid)?;
    let current: Option<i64> = conn
        .prepare_cached("SELECT txn_id FROM design_history WHERE design_id = ?1")?
        .query_row([id.get()], |r| r.get(0))
        .optional()?;
    match (history, current) {
        (true, Some(_)) | (false, None) => Ok(()),
        (true, None) => {
            if let Some(path) = meta_of(conn, id)?.doc_target {
                return Err(invalid(format!(
                    "design {uid} exports to `{path}`, and a history design is never exported — \
                     flag one of its children history instead, or give `{path}` to another design"
                )));
            }
            conn.prepare_cached("INSERT INTO design_history (design_id, txn_id) VALUES (?1, ?2)")?
                .execute(params![id.get(), meta.txn_id])?;
            changelog::upsert(
                conn,
                meta,
                super::DESIGN_HISTORY,
                &id.get().to_string(),
                None,
                Some(&json!({ "design_id": id.get(), "txn_id": meta.txn_id })),
            )
        }
        (false, Some(txn)) => {
            conn.prepare_cached("DELETE FROM design_history WHERE design_id = ?1")?
                .execute([id.get()])?;
            changelog::append(
                conn,
                meta,
                changelog::Op::Delete,
                super::DESIGN_HISTORY,
                &id.get().to_string(),
                Some(&json!({ "design_id": id.get(), "txn_id": txn })),
                None,
            )
        }
    }
}

/// Refuse a design flagged history as an export: its text is kept in jkb, never written to a file.
fn refuse_history(conn: &Connection, id: ItemId, uid: &str) -> Result<()> {
    if history_item(conn, id)? {
        return Err(invalid(format!(
            "design {uid} is flagged history, so it is never exported — clear the flag first with \
             `jkb design history {uid} --off`"
        )));
    }
    Ok(())
}

/// A design's export metadata.
///
/// # Errors
/// An unknown design, or a database error.
pub fn meta(conn: &Connection, uid: &str) -> Result<DesignMeta> {
    meta_of(conn, design_id(conn, uid)?)
}

/// `path` as a stored repo-relative path: not empty, not absolute, and with no `.`, `..` or empty
/// component — so it names one file inside the repository however it is later joined.
fn repo_path(path: &str, what: &str) -> Result<String> {
    let bad = |why: &str| invalid(format!("{what} `{path}` {why}"));
    if path.is_empty() {
        return Err(invalid(format!("{what} is empty")));
    }
    if path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return Err(bad(
            "must be a path relative to the repository root, with `/` separators",
        ));
    }
    if path
        .split('/')
        .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err(bad("must not have an empty, `.` or `..` component"));
    }
    Ok(path.to_owned())
}

/// Record where a design's export is written: `path`, relative to the root of the design's repo and
/// under `docs/`, and named by no other design of that repo (two designs rendering one file would
/// each read the other's export as drift). Two other paths do not come through here and can still
/// leave two designs of one repo on one file: an undo restoring an older target, and `jkb ns mv` of
/// a design into a repo where its path is taken. [`export`] refuses such a design, naming both.
///
/// # Errors
/// An unknown, retired or history design, a path that is not a `docs/` file, or one another design
/// already targets.
pub fn set_doc_target(
    conn: &Connection,
    meta: &crate::WriteMeta,
    uid: &str,
    path: &str,
) -> Result<()> {
    if super::tree::parent_of(conn, design_id(conn, uid)?)?.is_some() {
        return Err(super::tree::exported_twice(uid));
    }
    let path = repo_path(path, "a doc target")?;
    if !path.starts_with(DOCS_DIR) || path.len() == DOCS_DIR.len() {
        return Err(invalid(format!(
            "a doc target is a file under `{DOCS_DIR}` (where `jkb design export --check` looks), \
             not `{path}`"
        )));
    }
    let id = design_id(conn, uid)?;
    refuse_retired(conn, id, uid)?;
    refuse_history(conn, id, uid)?;
    let repo = repo_of(conn, id)?.ok_or_else(|| {
        invalid(format!(
            "design {uid} is in no repo (`{}/<repo>`), so its doc target names no checkout",
            super::ROOT
        ))
    })?;
    if let Some(other) = sharer(conn, id, Some(&repo), &path)? {
        return Err(invalid(format!(
            "design {other} already exports to `{path}` in repo {repo} — give this one its own \
             file"
        )));
    }
    let current: Option<(String, i64)> = conn
        .prepare_cached("SELECT path, txn_id FROM design_doc_targets WHERE design_id = ?1")?
        .query_row([id.get()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if current.as_ref().is_some_and(|(p, _)| *p == path) {
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO design_doc_targets (design_id, path, txn_id) VALUES (?1, ?2, ?3)
         ON CONFLICT (design_id) DO UPDATE SET path = excluded.path, txn_id = excluded.txn_id",
    )?
    .execute(params![id.get(), path, meta.txn_id])?;
    changelog::upsert(
        conn,
        meta,
        super::DESIGN_DOC_TARGETS,
        &id.get().to_string(),
        current
            .map(|(p, txn)| json!({ "path": p, "txn_id": txn }))
            .as_ref(),
        Some(&json!({ "design_id": id.get(), "path": path, "txn_id": meta.txn_id })),
    )
}

/// Record files a design was made from (D55.5). A path recorded before is re-hashed in place; the
/// others are kept. Each path is its own row, so undoing one recording takes back only it.
///
/// # Errors
/// An unknown design, a path that is not repo-relative, or a hash that is not blake3 hex.
pub fn add_sources(
    conn: &Connection,
    meta: &crate::WriteMeta,
    uid: &str,
    sources: &[Source],
) -> Result<()> {
    let id = design_id(conn, uid)?;
    for s in sources {
        let path = repo_path(&s.path, "a source path")?;
        let hex = s.blake3.len() == 64
            && s.blake3
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !hex {
            return Err(invalid(format!(
                "source `{path}`: `{}` is not a lowercase hex blake3 hash",
                s.blake3
            )));
        }
        let before: Option<(i64, String, i64)> = conn
            .prepare_cached(
                "SELECT id, blake3, txn_id FROM design_sources WHERE design_id = ?1 AND path = ?2",
            )?
            .query_row(params![id.get(), path], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let row = match &before {
            Some((_, hash, _)) if *hash == s.blake3 => continue,
            Some((row, _, _)) => {
                conn.prepare_cached(
                    "UPDATE design_sources SET blake3 = ?2, txn_id = ?3 WHERE id = ?1",
                )?
                .execute(params![row, s.blake3, meta.txn_id])?;
                *row
            }
            None => conn
                .prepare_cached(
                    "INSERT INTO design_sources (design_id, path, blake3, txn_id)
                     VALUES (?1, ?2, ?3, ?4) RETURNING id",
                )?
                .query_row(params![id.get(), path, s.blake3, meta.txn_id], |r| r.get(0))?,
        };
        changelog::upsert(
            conn,
            meta,
            super::DESIGN_SOURCES,
            &row.to_string(),
            before
                .map(|(_, hash, txn)| json!({ "blake3": hash, "txn_id": txn }))
                .as_ref(),
            Some(&json!({
                "design_id": id.get(),
                "path": path,
                "blake3": s.blake3,
                "txn_id": meta.txn_id,
            })),
        )?;
    }
    Ok(())
}

/// Another design that is now in `repo` and names `path` as its doc target, if any. Asked live, of
/// each holder's namespace: a repo is a namespace, which `jkb ns mv` can change.
fn sharer(conn: &Connection, id: ItemId, repo: Option<&str>, path: &str) -> Result<Option<String>> {
    let holders: Vec<(i64, String)> = conn
        .prepare_cached(
            "SELECT t.design_id, i.uid FROM design_doc_targets t JOIN items i ON i.id = t.design_id
              WHERE t.path = ?1 AND t.design_id <> ?2",
        )?
        .query_map(params![path, id.get()], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (other, other_uid) in holders {
        if repo.is_some() && repo_of(conn, ItemId::new(other))?.as_deref() == repo {
            return Ok(Some(other_uid));
        }
    }
    Ok(None)
}

/// Refuse a retired design: it has left every export (`super::retire`), so neither rendering it for
/// its file nor pointing it at one is asked of it until it is restored.
fn refuse_retired(conn: &Connection, id: ItemId, uid: &str) -> Result<()> {
    if super::retired_item(conn, id)? {
        return Err(invalid(format!(
            "design {uid} is retired, so it is not exported — restore it first with `jkb design \
             restore {uid}`"
        )));
    }
    Ok(())
}

/// The design `uid` rendered for its doc target.
///
/// # Errors
/// A retired design, one flagged history, an unknown design, one whose stored text or metadata does not read, or one whose doc target
/// another design now in its repo also names — which `set_doc_target` refuses, but an undo
/// restoring an older target, or `jkb ns mv` of a design into a repo where its path is taken, can
/// still leave. Refused here, so a single-design export and `--all` alike never let two designs
/// overwrite one file.
pub fn export(conn: &crate::Conn<'_>, uid: &str) -> Result<Exported> {
    let design = read(conn, uid)?;
    let id = design_id(conn, uid)?;
    refuse_retired(conn, id, uid)?;
    refuse_history(conn, id, uid)?;
    let doc_target = meta_of(conn, id)?.doc_target;
    let repo = repo_of(conn, id)?;
    if let Some(path) = &doc_target {
        if let Some(other) = sharer(conn, id, repo.as_deref(), path)? {
            return Err(invalid(format!(
                "designs {uid} and {other} of repo {} both export to `{path}` — point one \
                 elsewhere with `jkb design export <design> --to docs/<file>`",
                repo.as_deref().unwrap_or("(none)")
            )));
        }
    }
    Ok(Exported {
        text: render_body(&design, tree_text(conn, id, &design)?),
        repo,
        uid: design.uid,
        title: design.title,
        doc_target,
        version: design.version,
    })
}

/// Every design (of `repo`, when named) that has a doc target, rendered for it, by uid.
///
/// # Errors
/// A design [`export`] refuses.
pub fn exports(conn: &crate::Conn<'_>, repo: Option<&str>) -> Result<Vec<Exported>> {
    super::list(conn, repo, false)?
        .into_iter()
        .filter(|d| d.meta.doc_target.is_some())
        .map(|d| export(conn, &d.uid))
        .collect()
}
