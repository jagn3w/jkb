//! Item repository: the atomic knowledge/graph node.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use jkb_types::{Error as TypeError, ItemId, Resolution};

use crate::changelog::{Entity, Op};
use crate::extension::{KindResolution, Removal};
use crate::sql::subtree_glob;
use crate::store::WriteMeta;
use crate::{changelog, Error, Result};

/// The kind of an ingested file's chunk: ingestion writes one item of it per fragment of a document,
/// contained under the document. By far the most numerous kind in a store that has onboarded a
/// repository, so a read that must not grow with the ingested text excludes it by this name.
pub const CHUNK_KIND: &str = "chunk";

/// The fields needed to create an item. `content_hash`, when present, is the
/// global dedup key (design D4).
pub struct NewItem {
    /// Stable string identity (e.g. `book:sicp`, `b3:<hash>:<idx>`).
    pub uid: String,
    /// Item kind (e.g. `document`, `chunk`, `note`, `task`).
    pub kind: String,
    /// Text content, if any.
    pub content: Option<String>,
    /// Content hash (blake3 hex); identical content dedups to one item.
    pub content_hash: Option<String>,
    /// MIME type, if known.
    pub mime: Option<String>,
}

/// Insert `item`, or return the id of the existing item with the same
/// `content_hash` (global dedup). Records a changelog entry on insert.
///
/// Never a task: a task is created by [`crate::task::create`], which files it under a plan step,
/// and this refuses `kind == "task"` so no creator can write one in no plan.
///
/// # Errors
/// Returns a validation error for a task, or an error if a statement or the changelog append fails.
pub fn upsert(conn: &Connection, meta: &WriteMeta, item: &NewItem) -> Result<ItemId> {
    if item.kind == "task" {
        return Err(Error::Types(TypeError::Validation(
            "a task is created by `task::create`, which files it under a sprint".to_owned(),
        )));
    }
    if let Some(hash) = item.content_hash.as_deref() {
        let existing: Option<i64> = conn
            .prepare_cached("SELECT id FROM items WHERE content_hash = ?1")?
            .query_row([hash], |row| row.get(0))
            .optional()?;
        if let Some(id) = existing {
            return Ok(ItemId::new(id));
        }
    }

    let id: i64 = conn
        .prepare_cached(
            "INSERT INTO items (uid, kind, content, content_hash, mime)
             VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
        )?
        .query_row(
            params![
                item.uid,
                item.kind,
                item.content,
                item.content_hash,
                item.mime
            ],
            |row| row.get(0),
        )?;

    let after = json!({
        "uid": item.uid.clone(),
        "kind": item.kind.clone(),
        "mime": item.mime.clone(),
    });
    changelog::upsert(
        conn,
        meta,
        Entity::ITEMS,
        &id.to_string(),
        None,
        Some(&after),
    )?;

    Ok(ItemId::new(id))
}

/// Look up an item's id by its stable `uid`, if it exists.
///
/// # Errors
/// Returns an error if the query fails.
pub fn id_for_uid(conn: &Connection, uid: &str) -> Result<Option<ItemId>> {
    let id: Option<i64> = conn
        .prepare_cached("SELECT id FROM items WHERE uid = ?1")?
        .query_row([uid], |row| row.get(0))
        .optional()?;
    Ok(id.map(ItemId::new))
}

/// Fetch an item's text `content`, if any (the item must exist).
///
/// # Errors
/// Returns an error if the query fails.
pub fn get_content(conn: &Connection, item: ItemId) -> Result<Option<String>> {
    let content: Option<Option<String>> = conn
        .prepare_cached("SELECT content FROM items WHERE id = ?1")?
        .query_row([item.get()], |row| row.get::<_, Option<String>>(0))
        .optional()?;
    Ok(content.flatten())
}

/// One item matched by [`grep`] — enough to locate it and extract the matching lines.
#[derive(Debug, Clone)]
pub struct GrepRow {
    /// The item id.
    pub id: ItemId,
    /// The stable uid.
    pub uid: String,
    /// The item kind.
    pub kind: String,
    /// The item's full text content (the match lives inside it).
    pub content: String,
}

/// Literal-substring content search (grep semantics), optionally scoped to the namespace
/// subtree rooted at `scope` (the namespace itself or any descendant, matched via any
/// placement). Matching is a plain substring test — no regex or globbing. Case-sensitive by
/// default; with `ignore_case` the fold is done in Rust (full Unicode via `to_lowercase`),
/// **not** `SQLite`'s `lower` (which folds only ASCII), so accented text matches and the
/// result agrees with a caller re-scanning the same content. Each matching item is returned
/// once, ordered by uid.
///
/// # Errors
/// Returns an error if the query fails.
pub fn grep(
    conn: &Connection,
    pattern: &str,
    scope: Option<&str>,
    ignore_case: bool,
) -> Result<Vec<GrepRow>> {
    let mut out = Vec::new();
    grep_each(conn, pattern, scope, ignore_case, |row| {
        out.push(row);
        true
    })?;
    Ok(out)
}

/// [`grep`], handing each matching item to `each` as it is read instead of collecting them, so a
/// caller that keeps only part of each (the matching lines, a count) never holds every item's content
/// at once. `each` returns whether to continue.
///
/// # Errors
/// Returns an error if the query fails.
pub fn grep_each(
    conn: &Connection,
    pattern: &str,
    scope: Option<&str>,
    ignore_case: bool,
    mut each: impl FnMut(GrepRow) -> bool,
) -> Result<()> {
    use rusqlite::types::Value;
    let mut sql = String::from(
        "SELECT i.id, i.uid, i.kind, i.content FROM items i WHERE i.content IS NOT NULL",
    );
    let mut params: Vec<Value> = Vec::new();
    // Case-sensitive matching is a literal `instr` filter pushed into SQL (fast, exact).
    // Case-insensitive is folded in Rust below — `SQLite`'s `lower` is ASCII-only, so an
    // in-SQL `-i` filter would both miss non-ASCII and disagree with a Rust re-scan.
    if !ignore_case {
        sql.push_str(" AND instr(i.content, ?) > 0");
        params.push(Value::Text(pattern.to_owned()));
    }
    if let Some(s) = scope {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM placements p JOIN namespaces n ON n.id = p.namespace_id
                          WHERE p.item_id = i.id AND (n.path = ? OR n.path GLOB ?))",
        );
        params.push(Value::Text(s.to_owned()));
        params.push(Value::Text(subtree_glob(s)));
    }
    sql.push_str(" ORDER BY i.uid");

    let needle = pattern.to_lowercase();
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |r| {
        Ok(GrepRow {
            id: ItemId::new(r.get(0)?),
            uid: r.get(1)?,
            kind: r.get(2)?,
            content: r.get(3)?,
        })
    })?;
    for row in rows {
        let row = row?;
        // For `-i`, keep only rows that actually contain the needle under a Unicode fold —
        // the SQL query pre-filtered by scope only, not by text.
        if ignore_case && !row.content.to_lowercase().contains(&needle) {
            continue;
        }
        if !each(row) {
            break;
        }
    }
    Ok(())
}

/// A full item row (metadata + content) for detail views (`jkb item show`).
#[derive(Debug, Clone)]
pub struct ItemMeta {
    /// Row id.
    pub id: ItemId,
    /// Stable uid.
    pub uid: String,
    /// Item kind (`document`/`chunk`/`task`/`text`/`view`/…).
    pub kind: String,
    /// Text content, if any.
    pub content: Option<String>,
    /// Content hash (blake3 hex), if content-addressed.
    pub content_hash: Option<String>,
    /// MIME type, if known.
    pub mime: Option<String>,
    /// Task status, if a task.
    pub status: Option<String>,
    /// How the unit **ended** — the outcome axis, orthogonal to `status` (design
    /// Dmem.3). `None` (NULL) reads as [`jkb_types::Resolution::Unresolved`].
    pub resolution: Option<String>,
    /// Priority, if set.
    pub priority: Option<i64>,
    /// Due date, if set.
    pub due: Option<String>,
    /// Creation timestamp (ISO).
    pub created_at: String,
    /// Last-update timestamp (ISO).
    pub updated_at: String,
}

/// What [`edit_content`] does to an item's content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentEdit<'a> {
    /// Replace the content with `text` — only while it is still `expected`, when that is given.
    Replace {
        /// The new content.
        text: &'a str,
        /// The content the edit was made against (a draft's starting point); `None` replaces
        /// whatever is there.
        expected: Option<&'a str>,
    },
    /// Append this text: nothing it was based on can be lost, so it needs no base.
    Append(&'a str),
}

/// Replace an item's content with `text`, or append it, through [`set_content`] — the one rule for an
/// edit, shared by `jkb task edit` (`jkb_api::tasks::edit`) and `jkb item edit`. An append goes after
/// a blank line. A task's edit that changes its title (the first non-blank line) to one over
/// [`crate::task::MAX_TITLE_CHARS`] is refused; one that keeps its title, however long, is not judged.
/// With `max_bytes`, a result longer than that is refused. A replace with an `expected`
/// base is refused with [`Error::Stale`] unless the item's content is still exactly that base, so an
/// editor whose draft started before someone else's write cannot erase it.
///
/// # Errors
/// A validation error for a refused result, [`Error::Stale`] for a replace whose base no longer
/// holds, [`jkb_types::Error::NotFound`] via [`set_content`], or a failed read or write.
pub fn edit_content(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    edit: &ContentEdit<'_>,
    max_bytes: Option<usize>,
) -> Result<()> {
    let before = get_content(conn, item)?.unwrap_or_default();
    let content = match *edit {
        ContentEdit::Append(text) => join_body(&before, text),
        ContentEdit::Replace { text, expected } => {
            if let Some(expected) = expected {
                if before != expected {
                    return Err(Error::Stale(
                        "the item's text changed since this edit read it; nothing was written — \
                         re-read it and apply the edit again"
                            .to_owned(),
                    ));
                }
            }
            text.to_owned()
        }
    };
    // A kind's content check (a task's title limit) runs only when this edit changes the first
    // line: an unchanged long title, written before the limit or imported from a file, is never
    // judged.
    if first_nonblank(&content) != first_nonblank(&before) {
        if let Some(kind) = get(conn, item)?.map(|m| m.kind) {
            if let Some(check) = meta.registry().kind(&kind).content_check {
                check(&content)?;
            }
        }
    }
    if let Some(max) = max_bytes {
        if content.len() > max {
            return Err(TypeError::Validation(format!(
                "an item's content of at most {max} bytes ({} after this edit)",
                content.len()
            ))
            .into());
        }
    }
    set_content(conn, meta, item, &content, None)?;
    Ok(())
}

/// What separates an item's text from what is added after it: a blank line. The one rule behind an
/// append ([`edit_content`]) and a new task's body (`task::create`).
pub const BODY_SEPARATOR: &str = "\n\n";

/// `text` after `existing`, joined by [`BODY_SEPARATOR`], or `text` alone when `existing` is empty.
#[must_use]
pub fn join_body(existing: &str, text: &str) -> String {
    if existing.is_empty() {
        text.to_owned()
    } else {
        format!("{existing}{BODY_SEPARATOR}{text}")
    }
}

/// The first non-blank line of `content`, trimmed and untruncated.
///
/// The **one** copy of this derivation. There were four, at three different truncation
/// lengths, over content that carries checkbox and quick-add syntax (`- [ ] … !p1 ^id`) for
/// every finding and every serializer-imported task — so the first change to it, such as
/// stripping the trailing `^id`, had to be made in four places with nothing forcing the
/// fourth, after which a staging row, a gate refusal and `jkb task show` would disagree
/// about one task's name. Truncation is deliberately left to each caller: a listing, a
/// staging row and a refusal message have genuinely different widths. It lives here rather
/// than in the CLI because the typed operations (`jkb-api`) name items too.
#[must_use]
pub fn first_nonblank(content: &str) -> &str {
    content
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
}

/// The first non-blank line of `content` in at most `max` characters, a cut one ending in `…` — the
/// one-line snippet `related`, `inv` and the CLI's one-line reports print. The ops that send one cut it
/// with this and the CLI renders with it, so such a line is never cut twice to two lengths. (The
/// listing rows of `kb.*` keep their own 80-character snippet, which the explorer parses.)
#[must_use]
pub fn snippet(content: &str, max: usize) -> String {
    let line = first_nonblank(content);
    if line.chars().count() <= max {
        return line.to_owned();
    }
    let head: String = line.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

/// The width of a listing's snippet, in characters.
pub const SNIPPET_CHARS: usize = 100;

/// An item's display title ([`title_from`]'s rule): its first non-blank line that is not a field
/// line, its markdown stripped, falling back to the uid for an item with no such line. Untruncated.
#[must_use]
pub fn title_of(meta: &ItemMeta) -> String {
    title_from(&meta.uid, meta.content.as_deref())
}

/// [`title_of`] from an item's uid and content, for a caller holding a row other than [`ItemMeta`].
///
/// **The one title rule**, behind every surface that names an item (the queue, the board, a
/// session's holds, the CLI): the first non-blank line that is not a **field line** (a line made
/// only of `**Key:** value` pairs separated by `·` or `|`, as a review finding's body opens), with
/// its inline markdown stripped ([`plain_line`]): emphasis, code spans, links to their text, and a
/// leading heading, quote or list marker. A content whose every line is a field line, or that has
/// none, is named by its uid.
#[must_use]
pub fn title_from(uid: &str, content: Option<&str>) -> String {
    content
        .into_iter()
        .flat_map(str::lines)
        .map(str::trim)
        .filter(|l| !l.is_empty() && !is_field_line(l))
        .map(plain_line)
        .find(|l| !l.is_empty())
        .unwrap_or_else(|| uid.to_owned())
}

/// Whether `line` is a field line: one or more `**Key:** value` (or `__Key:__ value`) pairs, each
/// beginning with a bold key ending in a colon, separated by `·` or `|`. What a review finding's body
/// opens with (`**Scope:** pre-existing · **Kind:** defect · **Severity:** concern`), which is no
/// title.
#[must_use]
pub fn is_field_line(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() {
        return false;
    }
    line.split(['·', '|']).map(str::trim).all(|part| {
        ["**", "__"].iter().any(|mark| {
            part.strip_prefix(mark).is_some_and(|rest| {
                rest.find(mark)
                    .is_some_and(|end| end > 0 && rest[..end].trim_end().ends_with(':'))
            })
        })
    })
}

/// `line` with its inline markdown stripped, as a title shows it: a leading heading (`#`), quote
/// (`>`) or list marker (`-`, `*`, `+`, `1.`, a task box `[ ]`) dropped; `**`, `__` and `` ` ``
/// removed; a `*` or `_` emphasis around a word removed; and a link `[text](url)` replaced by its
/// text. Plain text comes back unchanged (trimmed).
#[must_use]
pub fn plain_line(line: &str) -> String {
    let mut rest = line.trim();
    loop {
        let before = rest;
        let hashes = rest.len() - rest.trim_start_matches('#').len();
        if hashes > 0 && rest[hashes..].starts_with(' ') {
            rest = rest[hashes..].trim_start();
        }
        rest = rest.strip_prefix('>').map_or(rest, str::trim_start);
        for marker in ["- ", "* ", "+ "] {
            if let Some(r) = rest.strip_prefix(marker) {
                rest = r.trim_start();
            }
        }
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 {
            if let Some(r) = rest[digits..]
                .strip_prefix(". ")
                .or_else(|| rest[digits..].strip_prefix(") "))
            {
                rest = r.trim_start();
            }
        }
        for task_box in ["[ ] ", "[x] ", "[X] ", "[~] ", "[-] "] {
            if let Some(r) = rest.strip_prefix(task_box) {
                rest = r.trim_start();
            }
        }
        if rest == before {
            break;
        }
    }
    let mut out = String::with_capacity(rest.len());
    let chars: Vec<char> = rest.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // A link: `[text](url)` → text.
        if c == '[' {
            if let Some(close) = chars[i + 1..].iter().position(|&x| x == ']') {
                let close = i + 1 + close;
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(end) = chars[close + 2..].iter().position(|&x| x == ')') {
                        out.extend(&chars[i + 1..close]);
                        i = close + 2 + end + 1;
                        continue;
                    }
                }
            }
        }
        if c == '`' {
            i += 1;
            continue;
        }
        if c == '*' || c == '_' {
            // Doubled markers always go; a single one only where it opens or closes a word, so
            // `snake_case` and `2 * 3` keep theirs.
            let doubled = chars.get(i + 1) == Some(&c);
            let prev = i.checked_sub(1).map(|p| chars[p]);
            let next = chars.get(i + if doubled { 2 } else { 1 }).copied();
            let word = |x: Option<char>| x.is_some_and(char::is_alphanumeric);
            if doubled || word(prev) != word(next) {
                i += if doubled { 2 } else { 1 };
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fetch an item's full row by id, or `None` if it does not exist.
///
/// # Errors
/// Returns an error if the query fails.
pub fn get(conn: &Connection, item: ItemId) -> Result<Option<ItemMeta>> {
    conn.prepare_cached(
        "SELECT id, uid, kind, content, content_hash, mime, status, resolution, priority, due,
                created_at, updated_at
         FROM items WHERE id = ?1",
    )?
    .query_row([item.get()], |r| {
        Ok(ItemMeta {
            id: ItemId::new(r.get(0)?),
            uid: r.get(1)?,
            kind: r.get(2)?,
            content: r.get(3)?,
            content_hash: r.get(4)?,
            mime: r.get(5)?,
            status: r.get(6)?,
            resolution: r.get(7)?,
            priority: r.get(8)?,
            due: r.get(9)?,
            created_at: r.get(10)?,
            updated_at: r.get(11)?,
        })
    })
    .optional()
    .map_err(Into::into)
}

/// Every row in `items`, keyed by id, in one query.
///
/// Batches [`get`] for callers holding a candidate set. A per-item `get` is a round-trip
/// serialized on the writer thread, so a caller resolving N items pays N of them — fine for
/// three, not for a view that redraws on every database write.
///
/// # Errors
/// Returns an error if the query fails.
pub fn get_many(conn: &Connection, items: &[ItemId]) -> Result<HashMap<ItemId, ItemMeta>> {
    let mut out = HashMap::new();
    if items.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT id, uid, kind, content, content_hash, mime, status, resolution, priority, due,
                created_at, updated_at
         FROM items WHERE id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = stmt.query_map([crate::sql::json_ids(items.iter().map(|i| i.get()))], |r| {
        Ok(ItemMeta {
            id: ItemId::new(r.get(0)?),
            uid: r.get(1)?,
            kind: r.get(2)?,
            content: r.get(3)?,
            content_hash: r.get(4)?,
            mime: r.get(5)?,
            status: r.get(6)?,
            resolution: r.get(7)?,
            priority: r.get(8)?,
            due: r.get(9)?,
            created_at: r.get(10)?,
            updated_at: r.get(11)?,
        })
    })?;
    for row in rows {
        let meta = row?;
        out.insert(meta.id, meta);
    }
    Ok(out)
}

/// Set `item`'s [`Resolution`] — how the unit **ended** (design Dmem.3), orthogonal to
/// its `status`. Recorded in the changelog like any other mutation.
///
/// Setting a tombstone resolution ([`Resolution::DeadEnd`]/[`Resolution::Superseded`])
/// deliberately does **not** delete anything: the unit is retained so the next agent can
/// see it was tried. Link the edge that killed it ([`jkb_types::EdgeType::Refutes`],
/// `RulesOut`, `Supersedes`) so the tombstone says *why*.
///
/// **Refuses a kind whose resolution is owned** ([`KindResolution::Owned`]): a design's resolution
/// is whether it is retired, and only its owner's verbs write it — they hold the operator-only
/// permission, refuse while work under the design is open, cover the whole tree and refuse a child
/// under a retired parent. Through here (`jkb inv resolve`, any investigation verb) a design would
/// be retired or restored past all of that, so the refusal is here, where every caller passes.
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if `item` does not exist, a validation error if its kind's
/// resolution is owned; otherwise a database error.
pub fn set_resolution(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    resolution: Resolution,
) -> Result<()> {
    if let Some(m) = get(conn, item)? {
        if let KindResolution::Owned { refusal, .. } = meta.registry().kind(&m.kind).resolution {
            return Err(Error::Types(TypeError::Validation(refusal(&m.uid))));
        }
    }
    write_resolution(conn, meta, item, resolution)
}

/// Set the resolution of an item whose kind's resolution is owned ([`KindResolution::Owned`]), by
/// the holder of the owner's key: `key`'s type must be the kind's key type. The owner keeps that
/// type private, so only it can make one: a design's is made only inside the design module.
///
/// ```compile_fail
/// // Outside the design module its key cannot be made: the field is private.
/// let _ = jkb_core::design::ResolutionKey(());
/// ```
///
/// # Errors
/// [`jkb_types::Error::NotFound`] if `item` does not exist, a validation error if its kind's
/// resolution is not owned or `key` is not its owner's key; otherwise a database error.
pub fn set_owned_resolution<K: 'static>(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    resolution: Resolution,
    _key: K,
) -> Result<()> {
    let m = get(conn, item)?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {item}"))))?;
    match meta.registry().kind(&m.kind).resolution {
        KindResolution::Owned { key, .. } if key() == std::any::TypeId::of::<K>() => {
            write_resolution(conn, meta, item, resolution)
        }
        KindResolution::Owned { .. } => Err(Error::Types(TypeError::Validation(format!(
            "`{}` is a {}, and this is not the key its owner sets its resolution with",
            m.uid, m.kind
        )))),
        KindResolution::Free => Err(Error::Types(TypeError::Validation(format!(
            "`{}` is a {}, whose resolution no one owns: set it with `set_resolution`",
            m.uid, m.kind
        )))),
    }
}

/// The one writer of `items.resolution`, logged so `jkb undo` restores the column.
fn write_resolution(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    resolution: Resolution,
) -> Result<()> {
    let before: Option<String> = conn
        .prepare_cached("SELECT resolution FROM items WHERE id = ?1")?
        .query_row([item.get()], |row| row.get::<_, Option<String>>(0))
        .optional()?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {item}"))))?;
    conn.prepare_cached(
        "UPDATE items SET resolution = ?2,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1",
    )?
    .execute(params![item.get(), resolution.as_str()])?;
    changelog::append(
        conn,
        meta,
        Op::Update,
        Entity::ITEMS,
        &item.get().to_string(),
        Some(&json!({ "resolution": before })),
        Some(&json!({ "resolution": resolution.as_str() })),
    )?;
    Ok(())
}

/// Read `item`'s [`Resolution`], defaulting a NULL column to
/// [`Resolution::Unresolved`]. Returns `None` if the item does not exist.
///
/// # Errors
/// Returns an error if the query fails, or a validation error if the stored string is
/// not a known resolution (the `V007` CHECK constraint makes that unreachable in
/// practice — it would mean the column was written outside jkb).
pub fn get_resolution(conn: &Connection, item: ItemId) -> Result<Option<Resolution>> {
    let raw: Option<Option<String>> = conn
        .prepare_cached("SELECT resolution FROM items WHERE id = ?1")?
        .query_row([item.get()], |row| row.get::<_, Option<String>>(0))
        .optional()?;
    let Some(raw) = raw else { return Ok(None) };
    let text = raw.unwrap_or_default();
    Resolution::from_str_opt(&text).map(Some).ok_or_else(|| {
        Error::Types(TypeError::Validation(format!(
            "item {item} has unknown resolution `{text}`"
        )))
    })
}

/// What [`remove`] deleted, so a caller can report it honestly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    /// The removed item's uid.
    pub uid: String,
    /// The removed item's kind.
    pub kind: String,
    /// How many placements went with it.
    pub placements: usize,
    /// How many edges went with it (in both directions).
    pub edges: usize,
    /// How many tag applications went with it.
    pub tags: usize,
}

/// A complete snapshot of `item` and everything that cascades with it, as the JSON the
/// changelog stores in `before`.
///
/// `items` has `ON DELETE CASCADE` children (placements, edges, tag applications, the
/// binding) and cascades do **not** pass through the repositories, so they generate no
/// changelog entries of their own. Capturing them here is the only thing that makes the
/// delete reversible — without it, `undo` would restore a naked item stripped of its
/// placements and, worse, its edges.
/// The item's own row, every column, as the column map an item delete's snapshot carries under
/// `item` — what `undo` re-inserts.
fn item_row(conn: &Connection, item: ItemId) -> Result<serde_json::Value> {
    let id = item.get();
    conn.prepare_cached(
        "SELECT uid, kind, content, content_hash, mime, status, resolution, priority, due,
                    metadata, created_at, updated_at, claimant_id, claimed_at, content_rev,
                    chunked_rev
             FROM items WHERE id = ?1",
    )?
    .query_row([id], |r| {
        Ok(json!({
            "id": id,
            "uid": r.get::<_, String>(0)?,
            "kind": r.get::<_, String>(1)?,
            "content": r.get::<_, Option<String>>(2)?,
            "content_hash": r.get::<_, Option<String>>(3)?,
            "mime": r.get::<_, Option<String>>(4)?,
            "status": r.get::<_, Option<String>>(5)?,
            "resolution": r.get::<_, Option<String>>(6)?,
            "priority": r.get::<_, Option<i64>>(7)?,
            "due": r.get::<_, Option<String>>(8)?,
            "metadata": r.get::<_, String>(9)?,
            "created_at": r.get::<_, String>(10)?,
            "updated_at": r.get::<_, String>(11)?,
            "claimant_id": r.get::<_, Option<String>>(12)?,
            "claimed_at": r.get::<_, Option<String>>(13)?,
            // V030; its vector and `vector_provenance` row go with it, so a restore is pending.
            "content_rev": r.get::<_, i64>(14)?,
            "chunked_rev": r.get::<_, Option<i64>>(15)?,
        }))
    })
    .optional()?
    .ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {item}"))))
}

fn snapshot(conn: &Connection, item: ItemId) -> Result<serde_json::Value> {
    let id = item.get();
    let row = item_row(conn, item)?;

    let placements = {
        let mut stmt = conn.prepare_cached(
            "SELECT namespace_id, role, position, metadata, id FROM placements WHERE item_id = ?1",
        )?;
        let rows = stmt.query_map([id], |r| {
            Ok(json!({
                "namespace_id": r.get::<_, i64>(0)?,
                "role": r.get::<_, String>(1)?,
                "position": r.get::<_, i64>(2)?,
                "metadata": r.get::<_, String>(3)?,
                // Restored as-is (`undo::restore_children`), so the changelog rows keyed by it —
                // `placement::place`'s insert among them — still address this placement after
                // an undo. V029 made it unreusable, so no other row can hold it by then.
                "id": r.get::<_, i64>(4)?,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let tags = {
        let mut stmt = conn.prepare_cached(
            "SELECT facet, value, props, id FROM tag_applications WHERE item_id = ?1",
        )?;
        let rows = stmt.query_map([id], |r| {
            Ok(json!({
                "facet": r.get::<_, String>(0)?,
                "value": r.get::<_, String>(1)?,
                "props": r.get::<_, String>(2)?,
                // Restored as-is, for the same reason as a placement's.
                "id": r.get::<_, i64>(3)?,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let edges = {
        let mut stmt = conn.prepare_cached(
            "SELECT src_item_id, dst_item_id, type, props, weight, created_at, id FROM edges
             WHERE src_item_id = ?1 OR dst_item_id = ?1",
        )?;
        let rows = stmt.query_map([id], |r| {
            Ok(json!({
                "src": r.get::<_, i64>(0)?,
                "dst": r.get::<_, i64>(1)?,
                "type": r.get::<_, String>(2)?,
                "props": r.get::<_, String>(3)?,
                "weight": r.get::<_, Option<f64>>(4)?,
                "created_at": r.get::<_, String>(5)?,
                // Restored as-is when no row holds it, which since V027 made `edges.id`
                // AUTOINCREMENT is always: an undo then puts the edge back where
                // `edge::link_weighted`'s changelog rows (keyed by it) can still find it. If
                // another edge holds it — only history from before V027 can cause that — the
                // edge is restored under a fresh id (`undo::restore_edge`).
                "id": r.get::<_, i64>(6)?,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let binding = conn
        .prepare_cached(
            "SELECT uri, sync_mode, serializer, last_synced_hash, last_synced_at
             FROM bindings WHERE item_id = ?1",
        )?
        .query_row([id], |r| {
            Ok(json!({
                "uri": r.get::<_, String>(0)?,
                "sync_mode": r.get::<_, Option<String>>(1)?,
                "serializer": r.get::<_, Option<String>>(2)?,
                "last_synced_hash": r.get::<_, Option<String>>(3)?,
                "last_synced_at": r.get::<_, Option<String>>(4)?,
            }))
        })
        .optional()?;

    let (contained_by, contains) = containment_snapshot(conn, id)?;

    Ok(json!({
        "item": row,
        "placements": placements,
        "tags": tags,
        "edges": edges,
        "binding": binding,
        "contained_by": contained_by,
        "contains": contains,
    }))
}

/// The containment rows a delete takes with the item, both directions: the row saying which
/// item contains this one, and the rows saying which items it contains.
///
/// Restoring only the `parent_of` edge put a parent task back with its subtask edge intact
/// but no containment row — and `SUBTASK_CLAUSE`, the anti-join that holds a parent off the
/// ready frontier, reads `containment`, not the edge. So the parent came back pickable with a
/// live open child, and a restored document's chunks were unreachable from `jkb ls <doc>`.
fn containment_snapshot(
    conn: &Connection,
    id: i64,
) -> Result<(Option<serde_json::Value>, Vec<serde_json::Value>)> {
    let contained_by = conn
        .prepare_cached(
            "SELECT parent_item_id, position FROM containment WHERE child_item_id = ?1",
        )?
        .query_row([id], |r| {
            Ok(json!({
                "parent_item_id": r.get::<_, i64>(0)?,
                "position": r.get::<_, i64>(1)?,
            }))
        })
        .optional()?;
    let contains = {
        let mut stmt = conn.prepare_cached(
            "SELECT child_item_id, position FROM containment WHERE parent_item_id = ?1",
        )?;
        let rows = stmt.query_map([id], |r| {
            Ok(json!({
                "child_item_id": r.get::<_, i64>(0)?,
                "position": r.get::<_, i64>(1)?,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    Ok((contained_by, contains))
}

/// Whether `item` carries investigation **memory** that a delete would destroy: a tombstone
/// resolution, or an incident `refutes`/`rules_out` edge recording that something was tried
/// and killed. Returns the reason, or `None` if it holds no such memory.
fn memory_reason(conn: &Connection, item: ItemId) -> Result<Option<String>> {
    if let Some(resolution) = get_resolution(conn, item)? {
        if resolution.is_tombstone() {
            return Ok(Some(format!(
                "it is a `{}` tombstone — the record that this was tried and did not work",
                resolution.as_str()
            )));
        }
    }
    let killer: Option<String> = conn
        .prepare_cached(
            "SELECT type FROM edges
             WHERE dst_item_id = ?1 AND type IN ('refutes', 'rules_out') LIMIT 1",
        )?
        .query_row([item.get()], |r| r.get(0))
        .optional()?;
    if let Some(edge_type) = killer {
        return Ok(Some(format!(
            "a `{edge_type}` edge records what killed it — deleting it loses why"
        )));
    }
    Ok(None)
}

/// Delete `item` and everything that cascades with it (placements, edges, tag applications,
/// its binding), recording a **complete snapshot** in the changelog so [`crate::undo`] can
/// put it all back.
///
/// This is the escape hatch for detritus — an item the KB holds that nothing should reference
/// any more — not a routine verb. Two guards stand in the way unless `force` is set, because
/// each names a case where deleting is either destructive or a lie:
///
/// - **It is investigation memory.** A `dead_end`/`superseded` tombstone, or a unit with an
///   incident `refutes`/`rules_out` edge, is the anti-retread record: the whole reason it is
///   retained is so the next agent does not redo it (design Dmem.3/Dmem.8). Deleting one is
///   the single most costly thing you can do to an investigation.
/// - **It is bound to a synced file.** If the source file still declares it, the next sync
///   recreates it — so the delete looks like it worked and then quietly undoes itself. Remove
///   it from the file instead.
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if `item` does not exist, a validation error if a
/// guard refuses (naming the guard and that `--force` overrides it), or a database error.
pub fn remove(conn: &Connection, meta: &WriteMeta, item: ItemId, force: bool) -> Result<Removed> {
    let before = snapshot(conn, item)?;

    // Not even with `force`, and judged by kind, never by whether it holds a document: the snapshot
    // above is what `jkb undo` restores, and a design's document (its CRDT updates), its doc target,
    // sources and every item contained under it are not in it. An empty design was once deletable
    // because the guard asked about updates, and its undo would have brought back a broken item. A
    // design is retired instead (`design::retire`), which hides it and keeps everything.
    let kind = before["item"]["kind"].as_str().unwrap_or_default();
    if let Removal::Refused(refusal) = meta.registry().kind(kind).removal {
        let uid = before["item"]["uid"].as_str().unwrap_or_default();
        return Err(Error::Types(TypeError::Validation(refusal(uid))));
    }

    if !force {
        if let Some(reason) = memory_reason(conn, item)? {
            return Err(Error::Types(TypeError::Validation(format!(
                "refusing to delete {item}: {reason}. Investigation memory is meant to be \
                 retained — mark it `abandoned` with `jkb inv resolve` if it is merely stale. \
                 Pass --force if you really mean to destroy it."
            ))));
        }
        let uri = before
            .get("binding")
            .and_then(|b| b.get("uri"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if uri.starts_with("file://") {
            return Err(Error::Types(TypeError::Validation(format!(
                "refusing to delete {item}: it is bound to the synced file `{uri}`, so if that \
                 file still declares it the next sync will recreate it. Remove it from the \
                 source file instead, or pass --force if the file no longer has it."
            ))));
        }
    }

    let counts = |key: &str| {
        before
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len)
    };
    let removed = Removed {
        uid: before["item"]["uid"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        kind: before["item"]["kind"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        placements: counts("placements"),
        edges: counts("edges"),
        tags: counts("tags"),
    };

    // One DELETE; `PRAGMA foreign_keys = ON` cascades the children, which is why the snapshot
    // above had to capture them.
    conn.prepare_cached("DELETE FROM items WHERE id = ?1")?
        .execute([item.get()])?;
    // What the extensions do once an item is gone (work revokes the grants scoped to a task: never
    // deleted, as V022 keeps them, and an undo does not revive them).
    let hooked = crate::Conn::of(conn, meta);
    for hook in meta.registry().item_removed_hooks() {
        hook(&hooked, meta, item)?;
    }
    changelog::append(
        conn,
        meta,
        Op::Delete,
        Entity::ITEMS,
        &item.get().to_string(),
        Some(&before),
        None,
    )?;
    Ok(removed)
}

/// Set `item`'s resolution from a manual string, rejecting unknown values with an
/// actionable error. The string boundary for the CLI and MCP edges (mirroring
/// [`crate::task::set_status_str`]).
///
/// # Errors
/// Returns a validation error if `resolution` is not one of
/// `unresolved`/`success`/`dead_end`/`superseded`/`abandoned`, or the errors of
/// [`set_resolution`].
pub fn set_resolution_str(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    resolution: &str,
) -> Result<()> {
    let parsed = Resolution::from_str_opt(resolution).ok_or_else(|| {
        Error::Types(TypeError::Validation(format!(
            "unknown resolution `{resolution}`; expected one of {}",
            Resolution::ALL
                .iter()
                .map(|r| r.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )))
    })?;
    set_resolution(conn, meta, item, parsed)
}

/// The items each of `children` was **derived from**, as `child -> sources`; children with
/// no `derived_from` edge are absent. The inverse of [`derived_kind_counts`], batched for a
/// listing that must know which of its rows are already reachable via a container.
///
/// # Errors
/// Returns an error if the query fails.
pub fn derived_from(
    conn: &Connection,
    children: &[ItemId],
) -> Result<std::collections::HashMap<ItemId, Vec<ItemId>>> {
    let mut out: std::collections::HashMap<ItemId, Vec<ItemId>> = std::collections::HashMap::new();
    if children.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT src_item_id, dst_item_id FROM edges
          WHERE type = 'derived_from' AND src_item_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = stmt.query_map(
        [crate::sql::json_ids(children.iter().map(|c| c.get()))],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    )?;
    for row in rows {
        let (child, source) = row?;
        out.entry(ItemId::new(child))
            .or_default()
            .push(ItemId::new(source));
    }
    Ok(out)
}

/// The items **derived from** `parent` of the given `kind`, in document order.
///
/// The motivating case is a document's chunks: ingest links `chunk --derived_from-->
/// document` and records the fragment's index as the `chunk` placement's `position`, which
/// is the only faithful ordering (a uid ending `:10` sorts before `:9` lexicographically).
/// Items with no such placement sort last, by uid, so an unexpected shape still lists.
///
/// # Errors
/// Returns an error if the query fails.
pub fn derived_children(conn: &Connection, parent: ItemId, kind: &str) -> Result<Vec<ItemMeta>> {
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.uid, i.kind, i.content, i.content_hash, i.mime, i.status,
                i.resolution, i.priority, i.due, i.created_at, i.updated_at
           FROM edges e
           JOIN items i ON i.id = e.src_item_id
           LEFT JOIN placements p ON p.item_id = i.id AND p.role = 'chunk'
          WHERE e.dst_item_id = ?1 AND e.type = 'derived_from' AND i.kind = ?2
          ORDER BY p.position IS NULL, p.position, i.uid",
    )?;
    let rows = stmt.query_map(params![parent.get(), kind], |row| {
        Ok(ItemMeta {
            id: ItemId::new(row.get(0)?),
            uid: row.get(1)?,
            kind: row.get(2)?,
            content: row.get(3)?,
            content_hash: row.get(4)?,
            mime: row.get(5)?,
            status: row.get(6)?,
            resolution: row.get(7)?,
            priority: row.get(8)?,
            due: row.get(9)?,
            created_at: row.get(10)?,
            updated_at: row.get(11)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// The path of the namespace an item is primarily placed under, if it has one.
///
/// "Primary" is the item's home as opposed to a `reference` mirror, so this answers *where
/// this item lives* rather than everywhere it is visible.
///
/// # Errors
/// Returns an error if the query fails.
pub fn primary_namespace(conn: &Connection, item: ItemId) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached(
            "SELECT n.path FROM placements p JOIN namespaces n ON n.id = p.namespace_id
              WHERE p.item_id = ?1 AND p.role = 'primary' LIMIT 1",
        )?
        .query_row([item.get()], |r| r.get(0))
        .optional()?)
}

/// The path of every namespace an item is placed under, primary or mirror.
///
/// # Errors
/// Returns an error if the query fails.
pub fn namespaces_of(conn: &Connection, item: ItemId) -> Result<Vec<String>> {
    Ok(conn
        .prepare_cached(
            "SELECT n.path FROM placements p JOIN namespaces n ON n.id = p.namespace_id
              WHERE p.item_id = ?1 ORDER BY n.path",
        )?
        .query_map([item.get()], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// How many items of `kind` were **derived from** each of `parents`, as a
/// `parent -> count` map (parents with none are absent).
///
/// The motivating case is chunks: ingest stores a document plus one item per chunk, each
/// linked `chunk --derived_from--> document`. A tree that lists those chunks alongside the
/// document buries the real content under its own index units, but the *number* of them is
/// worth showing next to the document they came from — so this counts them in one grouped
/// query rather than a lookup per document.
///
/// # Errors
/// Returns an error if the query fails.
pub fn derived_kind_counts(
    conn: &Connection,
    parents: &[ItemId],
    kind: &str,
) -> Result<std::collections::HashMap<ItemId, i64>> {
    let mut out = std::collections::HashMap::new();
    if parents.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT e.dst_item_id, COUNT(*) FROM edges e
         JOIN items i ON i.id = e.src_item_id
         WHERE e.type = 'derived_from' AND i.kind = ?1
           AND e.dst_item_id IN (SELECT value FROM json_each(?2))
         GROUP BY e.dst_item_id",
    )?;
    let ids = crate::sql::json_ids(parents.iter().map(|p| p.get()));
    let rows = stmt.query_map(params![kind, ids], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (id, count) = row?;
        out.insert(ItemId::new(id), count);
    }
    Ok(out)
}

/// Replace an item's `content` (and `content_hash`), bumping `updated_at` and
/// recording the change. Used by file sync when a bound file changes on disk; the
/// FTS index follows automatically via the `V002` triggers.
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if the item does not exist; otherwise a
/// database error.
pub fn set_content(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    content: &str,
    content_hash: Option<&str>,
) -> Result<()> {
    // The previous body, under the column names it came from. It used to be logged as
    // `{"content_len": n}`, which reads like a before-state and restores nothing: `jkb undo`
    // of a sync import would have left the imported text in place. Both columns are needed —
    // restoring the content while leaving `content_hash` describing the new text would make the
    // item its own mismatch. `changelog::write` now refuses a payload that names anything but
    // this table's columns, so the old shape cannot come back.
    let before: Option<(Option<String>, Option<String>)> = conn
        .prepare_cached("SELECT content, content_hash FROM items WHERE id = ?1")?
        .query_row([item.get()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let (before_content, before_hash) =
        before.ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {item}"))))?;
    conn.prepare_cached(
        "UPDATE items SET content = ?2, content_hash = ?3,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1",
    )?
    .execute(params![item.get(), content, content_hash])?;
    changelog::append(
        conn,
        meta,
        Op::Update,
        Entity::ITEMS,
        &item.get().to_string(),
        Some(&json!({ "content": before_content, "content_hash": before_hash })),
        // The *after* side stays a summary. Only `before` is read — it is what `undo` writes back —
        // and a file sync calls this on every disk edit, so keeping the new body here too would
        // store a second copy of every document per edit for nobody's benefit.
        Some(&json!({ "content_hash": content_hash, "content_len": content.len() })),
    )?;
    Ok(())
}

/// Record that `item`'s chunks were cut from its text at content revision `rev` (`items.chunked_rev`,
/// V030), so the embed stage knows whether they still describe it.
///
/// Called only by the chunker (`jkb-ingest`), in the transaction that writes the chunks it cut:
/// a document whose `chunked_rev` is not its `content_rev` is re-chunked before it is embedded.
/// Changelogged like any column, so undoing a re-chunk puts back the old chunks *and* the rev that
/// says they are stale.
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if the item does not exist; otherwise a database error.
pub fn set_chunked_rev(conn: &Connection, meta: &WriteMeta, item: ItemId, rev: i64) -> Result<()> {
    let before: Option<Option<i64>> = conn
        .prepare_cached("SELECT chunked_rev FROM items WHERE id = ?1")?
        .query_row([item.get()], |row| row.get(0))
        .optional()?;
    let before = before.ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {item}"))))?;
    conn.prepare_cached("UPDATE items SET chunked_rev = ?2 WHERE id = ?1")?
        .execute(params![item.get(), rev])?;
    changelog::upsert(
        conn,
        meta,
        Entity::ITEMS,
        &item.get().to_string(),
        Some(&json!({ "chunked_rev": before })),
        Some(&json!({ "chunked_rev": rev })),
    )?;
    Ok(())
}

/// The `metadata` key holding a file-backed task's **unresolved needs**: the `^id`s its line's
/// `needs:` modifiers name that no task in its file defines, in file order. Kept so the file's
/// text survives a round trip without the reference becoming either an edge to nothing or
/// words of the title; the `tasks` serializer turns one into a `depends_on` edge as soon as the
/// file defines its id.
pub const UNRESOLVED_NEEDS: &str = "unresolved_needs";

/// The item's [`UNRESOLVED_NEEDS`], in order; empty when it has none.
///
/// # Errors
/// [`jkb_types::Error::NotFound`] for an unknown item, unreadable `metadata`, or a failed read.
pub fn unresolved_needs(conn: &Connection, item: ItemId) -> Result<Vec<String>> {
    let md = metadata_of(conn, item)?;
    Ok(md
        .get(UNRESOLVED_NEEDS)
        .and_then(serde_json::Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

/// Set the item's [`UNRESOLVED_NEEDS`] (removing the key when `needs` is empty), leaving every
/// other `metadata` key as it was. Writes nothing when the value is unchanged; a write is logged so
/// `jkb undo` restores the previous `metadata`.
///
/// # Errors
/// [`jkb_types::Error::NotFound`] for an unknown item, unreadable `metadata`, or a failed write.
pub fn set_unresolved_needs(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    needs: &[String],
) -> Result<()> {
    if unresolved_needs(conn, item)? == needs {
        return Ok(());
    }
    let before = metadata_of(conn, item)?;
    let mut after = before.clone();
    if let Some(map) = after.as_object_mut() {
        if needs.is_empty() {
            map.remove(UNRESOLVED_NEEDS);
        } else {
            map.insert(UNRESOLVED_NEEDS.to_owned(), json!(needs));
        }
    }
    let (before, after) = (before.to_string(), after.to_string());
    conn.prepare_cached(
        "UPDATE items SET metadata = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
          WHERE id = ?1",
    )?
    .execute(params![item.get(), after])?;
    changelog::append(
        conn,
        meta,
        Op::Update,
        Entity::ITEMS,
        &item.get().to_string(),
        Some(&json!({ "metadata": before })),
        Some(&json!({ "metadata": after })),
    )?;
    Ok(())
}

/// Replace the item's whole `metadata` column with `value`, an object. Writes nothing when the value
/// is unchanged; a write is logged as an items update whose before- and after-states are the column,
/// so `jkb undo` restores the previous `metadata` through the existing items update inverse.
///
/// # Errors
/// [`jkb_types::Error::Validation`] for a value that is not an object, [`jkb_types::Error::NotFound`]
/// for an unknown item, unreadable `metadata`, or a failed write.
pub fn set_metadata(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    value: &serde_json::Value,
) -> Result<()> {
    if !value.is_object() {
        return Err(Error::Types(TypeError::Validation(format!(
            "item {item}'s metadata must be an object"
        ))));
    }
    let before = metadata_of(conn, item)?;
    if before == *value {
        return Ok(());
    }
    let (before, after) = (before.to_string(), value.to_string());
    conn.prepare_cached(
        "UPDATE items SET metadata = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
          WHERE id = ?1",
    )?
    .execute(params![item.get(), after])?;
    changelog::upsert(
        conn,
        meta,
        Entity::ITEMS,
        &item.get().to_string(),
        Some(&json!({ "metadata": before })),
        Some(&json!({ "metadata": after })),
    )?;
    Ok(())
}

/// The item's `metadata` object.
///
/// # Errors
/// [`jkb_types::Error::NotFound`] for an unknown item, or unreadable `metadata`.
pub fn metadata(conn: &Connection, item: ItemId) -> Result<serde_json::Value> {
    metadata_of(conn, item)
}

/// The item's `metadata` object.
fn metadata_of(conn: &Connection, item: ItemId) -> Result<serde_json::Value> {
    let raw: String = conn
        .prepare_cached("SELECT metadata FROM items WHERE id = ?1")?
        .query_row([item.get()], |r| r.get(0))
        .optional()?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {item}"))))?;
    let value: serde_json::Value = serde_json::from_str(&raw).map_err(|e| {
        Error::Types(TypeError::Validation(format!(
            "item {item} has unreadable metadata: {e}"
        )))
    })?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(Error::Types(TypeError::Validation(format!(
            "item {item} has metadata that is not an object"
        ))))
    }
}

#[cfg(test)]
mod tests {
    use super::{grep, remove, set_unresolved_needs, unresolved_needs, upsert, NewItem};
    use crate::{ns, placement, Db};
    use jkb_types::PlacementRole;
    use proptest::prelude::*;

    /// An id freed by a delete must never be handed to a later item (design D40).
    ///
    /// `items.id` is a rowid alias, and `SQLite` reissues the largest freed rowid — so before
    /// `AUTOINCREMENT` a new item inherited a deleted item's row in every derived index that
    /// cannot carry a foreign key. Concretely, it inherited its **embedding**: vector search
    /// returned the new item for the deleted item's text, and `index_pending` considered it
    /// already indexed, so it could never be re-embedded.
    ///
    /// This is the invariant, not the four call-site sweeps that preceded it. If the V010
    /// migration is ever reverted or a rebuild of `items` drops the `AUTOINCREMENT`, this
    /// fails immediately rather than surfacing as a wrong search result months later.
    #[test]
    fn a_deleted_items_id_is_never_reused() {
        let db = Db::open_in_memory().unwrap();
        let first = db
            .write_txn("t", |conn, meta| upsert(conn, meta, &note("gone", None)))
            .unwrap();
        db.write_txn("t", move |conn, meta| remove(conn, meta, first, true))
            .unwrap();
        let second = db
            .write_txn("t", |conn, meta| upsert(conn, meta, &note("fresh", None)))
            .unwrap();
        assert!(
            second.get() > first.get(),
            "id {} was reissued after {} was deleted — a new item would inherit its vector",
            second.get(),
            first.get()
        );
    }

    fn note(uid: &str, hash: Option<&str>) -> NewItem {
        NewItem {
            uid: uid.to_owned(),
            kind: "note".to_owned(),
            content: Some("body".to_owned()),
            content_hash: hash.map(str::to_owned),
            mime: None,
        }
    }

    #[test]
    fn grep_is_literal_case_sensitive_and_scoped() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |conn, meta| {
            let a = ns::ensure(conn, meta, "proj/a")?;
            let b = ns::ensure(conn, meta, "proj/b")?;
            for (uid, body, at) in [
                ("n:1", "buy a 6-inch Pipe", a),
                ("n:2", "review the pipe", a),
                ("n:3", "unrelated note", b),
            ] {
                let item = upsert(
                    conn,
                    meta,
                    &NewItem {
                        uid: uid.to_owned(),
                        kind: "note".to_owned(),
                        content: Some(body.to_owned()),
                        content_hash: None,
                        mime: None,
                    },
                )?;
                placement::place(conn, meta, item, at, PlacementRole::Primary, 0)?;
            }
            Ok(())
        })
        .unwrap();

        // Case-sensitive substring: "pipe" hits n:2 only; "Pipe" hits n:1 only.
        let hits = db.read(|conn| grep(conn, "pipe", None, false)).unwrap();
        assert_eq!(
            hits.iter().map(|h| h.uid.as_str()).collect::<Vec<_>>(),
            ["n:2"]
        );
        // Case-insensitive: both.
        let hits = db.read(|conn| grep(conn, "pipe", None, true)).unwrap();
        assert_eq!(hits.len(), 2);
        // Scoped to proj/a: n:3 is excluded even though it wouldn't match anyway; a scope
        // with no textual match returns empty.
        let hits = db
            .read(|conn| grep(conn, "note", Some("proj/b"), false))
            .unwrap();
        assert_eq!(
            hits.iter().map(|h| h.uid.as_str()).collect::<Vec<_>>(),
            ["n:3"]
        );
        let hits = db
            .read(|conn| grep(conn, "pipe", Some("proj/b"), true))
            .unwrap();
        assert!(hits.is_empty());
    }

    #[test]
    fn grep_ci_folds_unicode_and_scope_does_not_leak_across_siblings() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |conn, meta| {
            // A non-ASCII case difference, and two sibling namespaces where one name is a
            // LIKE prefix of the other under a wildcard (`_` matches any char).
            for (uid, body, ns_path) in [
                ("n:accent", "the RÉSUMÉ is ready", "_sys/z"),
                ("n:bleed", "résumé elsewhere", "xsys/z"),
            ] {
                let at = ns::ensure(conn, meta, ns_path)?;
                let item = upsert(
                    conn,
                    meta,
                    &NewItem {
                        uid: uid.to_owned(),
                        kind: "note".to_owned(),
                        content: Some(body.to_owned()),
                        content_hash: None,
                        mime: None,
                    },
                )?;
                placement::place(conn, meta, item, at, PlacementRole::Primary, 0)?;
            }
            Ok(())
        })
        .unwrap();

        // Unicode-aware `-i`: lowercase "résumé" matches the uppercase "RÉSUMÉ".
        let hits = db.read(|conn| grep(conn, "résumé", None, true)).unwrap();
        assert_eq!(
            hits.len(),
            2,
            "both accented items match under a Unicode fold"
        );

        // Scope `_sys` must NOT leak into `xsys` — `_` is escaped, not a LIKE wildcard.
        let hits = db.read(|conn| grep(conn, "é", Some("_sys"), true)).unwrap();
        assert_eq!(
            hits.iter().map(|h| h.uid.as_str()).collect::<Vec<_>>(),
            ["n:accent"],
            "the `_sys` scope must not match the sibling `xsys`"
        );
    }

    /// A grep scope is case-exact, as namespace identity is (`Notes` and `notes` are two
    /// namespaces): under a `LIKE` subtree, scope `notes` also took `Notes/…`.
    #[test]
    fn grep_scope_does_not_fold_case() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |conn, meta| {
            for (uid, ns_path) in [("n:lower", "notes/a"), ("n:upper", "Notes/a")] {
                let at = ns::ensure(conn, meta, ns_path)?;
                let item = upsert(
                    conn,
                    meta,
                    &NewItem {
                        uid: uid.to_owned(),
                        kind: "note".to_owned(),
                        content: Some("needle".to_owned()),
                        content_hash: None,
                        mime: None,
                    },
                )?;
                placement::place(conn, meta, item, at, PlacementRole::Primary, 0)?;
            }
            Ok(())
        })
        .unwrap();
        let hits = db
            .read(|conn| grep(conn, "needle", Some("notes"), false))
            .unwrap();
        assert_eq!(
            hits.iter().map(|h| h.uid.as_str()).collect::<Vec<_>>(),
            ["n:lower"]
        );
    }

    #[test]
    fn resolution_defaults_to_unresolved_and_round_trips() {
        use super::{get, get_resolution, set_resolution, set_resolution_str};
        use jkb_types::Resolution;

        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |conn, meta| upsert(conn, meta, &note("n:1", None)))
            .unwrap();

        // A fresh item's NULL column reads as `unresolved` — no back-fill needed.
        assert_eq!(
            db.read(move |conn| get_resolution(conn, id)).unwrap(),
            Some(Resolution::Unresolved)
        );
        assert_eq!(
            db.read(move |conn| get(conn, id))
                .unwrap()
                .unwrap()
                .resolution,
            None,
            "the stored column stays NULL until explicitly set"
        );

        // A tombstone resolution RETAINS the item (the graveyard is the memory).
        db.write_txn("t", move |conn, meta| {
            set_resolution(conn, meta, id, Resolution::DeadEnd)
        })
        .unwrap();
        let meta = db.read(move |conn| get(conn, id)).unwrap().unwrap();
        assert_eq!(meta.resolution.as_deref(), Some("dead_end"));
        assert_eq!(meta.uid, "n:1", "the dead end is retained, not deleted");

        // The string boundary rejects unknown values with the valid set named.
        let err = db
            .write_txn("t", move |conn, meta| {
                set_resolution_str(conn, meta, id, "refuted")
            })
            .unwrap_err()
            .to_string();
        assert!(err.contains("refuted"), "{err}");
        assert!(err.contains("dead_end"), "{err}");

        // Setting a resolution is changelogged like any other mutation.
        let updates: i64 = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT count(*) FROM changelog
                     WHERE entity_type = 'items' AND op = 'update'
                       AND after LIKE '%dead_end%'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(updates, 1);
    }

    #[test]
    fn insert_records_a_changelog_entry_with_actor() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("cli", |conn, meta| upsert(conn, meta, &note("n:1", None)))
            .unwrap();

        let (count, actor): (i64, String) = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT count(*), COALESCE(MAX(actor), '') FROM changelog
                     WHERE entity_type = 'items'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(actor, "cli");
    }

    proptest! {
        /// Inserting the same `content_hash` any number of times yields one item.
        #[test]
        fn same_content_hash_dedups_to_one_item(hash in "[a-f0-9]{16}", copies in 1_u8..6) {
            let db = Db::open_in_memory().unwrap();
            for i in 0..copies {
                let hash = hash.clone();
                db.write_txn("t", move |conn, meta| {
                    upsert(conn, meta, &NewItem {
                        uid: format!("u{i}"),
                        kind: "note".to_owned(),
                        content: Some("body".to_owned()),
                        content_hash: Some(hash),
                        mime: None,
                    })
                })
                .unwrap();
            }
            let n = db
                .read(|conn| Ok(conn.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))?))
                .unwrap();
            prop_assert_eq!(n, 1);
        }

        /// `content_rev` (V030) strictly increases exactly when an item's content changes, by
        /// whichever path writes it — the content repo, a raw column write, `jkb undo`'s generic
        /// restore — and stays put for a write of the same text. A stored vector's provenance is
        /// this number, so a change it missed would leave a vector of old text reading as current,
        /// and a bump with no change would re-embed for nothing. FTS stays consistent throughout:
        /// the bump is an UPDATE fired from inside the content UPDATE.
        #[test]
        fn content_rev_increases_iff_content_changes(
            ops in proptest::collection::vec((0_u8..4, 0_u8..3), 1..12)
        ) {
            let db = Db::open_in_memory().unwrap();
            // Seeded without a changelog entry, so no undo below can take the item itself away.
            let id = db
                .write_txn("t", |conn, _| {
                    Ok(jkb_types::ItemId::new(conn.query_row(
                        "INSERT INTO items (uid, kind, content) VALUES ('n', 'note', 'body') RETURNING id",
                        [],
                        |r| r.get(0),
                    )?))
                })
                .unwrap();
            let state = |db: &Db| {
                db.read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT content, content_rev FROM items WHERE id = ?1",
                        [id.get()],
                        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
                    )?)
                })
                .unwrap()
            };
            for (op, text) in ops {
                let text = ["alpha", "beta", "body"][usize::from(text)];
                let (before, rev_before) = state(&db);
                match op {
                    0 => db
                        .write_txn("t", move |c, m| super::set_content(c, m, id, text, None))
                        .unwrap(),
                    1 => db
                        .write_txn("t", move |c, _| {
                            c.execute("UPDATE items SET content = ?2 WHERE id = ?1", rusqlite::params![id.get(), text])?;
                            Ok(())
                        })
                        .unwrap(),
                    2 => db
                        .write_txn("t", move |c, _| {
                            c.execute("UPDATE items SET content = NULL WHERE id = ?1", [id.get()])?;
                            Ok(())
                        })
                        .unwrap(),
                    // Undo may have nothing left it can take back; only what it does write matters.
                    _ => {
                        let _ = db.write_txn("t", |c, m| crate::undo::undo_last(c, m).map(|_| ()));
                    }
                }
                let (after, rev_after) = state(&db);
                if after == before {
                    prop_assert_eq!(rev_after, rev_before, "no change, yet the rev moved");
                } else {
                    prop_assert!(rev_after > rev_before, "the content changed but the rev did not rise");
                }
            }
            let fts = db.read(|conn| {
                Ok(conn.execute_batch("INSERT INTO fts_items(fts_items) VALUES('integrity-check')"))
            })
            .unwrap();
            prop_assert!(fts.is_ok(), "FTS is inconsistent: {:?}", fts);
        }
    }

    /// Unresolved needs live under one `metadata` key: set and read back in order, cleared by an
    /// empty list without touching any other key, and restored by `jkb undo`.
    #[test]
    fn unresolved_needs_round_trip_keep_other_metadata_and_undo() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |c, m| {
                let id = upsert(
                    c,
                    m,
                    &NewItem {
                        uid: "task:n".into(),
                        kind: "note".into(),
                        content: Some("n".into()),
                        content_hash: None,
                        mime: None,
                    },
                )?;
                c.execute(
                    "UPDATE items SET metadata = '{\"keep\":1}' WHERE id = ?1",
                    [id.get()],
                )?;
                Ok(id)
            })
            .unwrap();
        let needs = vec!["b".to_owned(), "a".to_owned()];
        db.write_txn("t", {
            let needs = needs.clone();
            move |c, m| set_unresolved_needs(c, m, id, &needs)
        })
        .unwrap();
        assert_eq!(db.read(move |c| unresolved_needs(c, id)).unwrap(), needs);
        db.write_txn("t", move |c, m| set_unresolved_needs(c, m, id, &[]))
            .unwrap();
        let md: String = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT metadata FROM items WHERE id = ?1",
                    [id.get()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(md, r#"{"keep":1}"#);
        db.write_txn("t", |c, m| crate::undo::undo_last(c, m).map(|_| ()))
            .unwrap();
        assert_eq!(db.read(move |c| unresolved_needs(c, id)).unwrap(), needs);
    }

    /// An item with no readable first line is named by its uid, never by a blank: a listing row,
    /// a staging row and a refusal all label items through `title_from`, and an empty title renders
    /// as a blank row in every host.
    #[test]
    fn a_title_with_no_readable_line_falls_back_to_the_uid() {
        for content in [None, Some(""), Some("  \n\t\n   ")] {
            assert_eq!(
                super::title_from("doc:x", content),
                "doc:x",
                "content {content:?} has no title of its own"
            );
        }
        assert_eq!(
            super::title_from("doc:x", Some("\n  Real title  \nbody")),
            "Real title",
            "the first non-blank line, trimmed"
        );
    }

    /// A review finding's field line is no title: the line after it is, its markdown stripped.
    #[test]
    fn a_field_line_is_skipped_and_markdown_is_stripped() {
        let finding = "**Scope:** pre-existing · **Kind:** defect · **Severity:** concern\n\n\
                       The **board** drops `cards` past [the cap](https://x/y).";
        assert_eq!(
            super::title_from("task:f", Some(finding)),
            "The board drops cards past the cap."
        );
        assert_eq!(
            super::title_from(
                "task:f",
                Some("**Decided by the Operator:** yes | **When:** now")
            ),
            "task:f",
            "only field lines: the uid"
        );
        assert_eq!(super::title_from("t", Some("## A heading")), "A heading");
        assert_eq!(
            super::title_from("t", Some("> quoted *word*")),
            "quoted word"
        );
        assert_eq!(super::title_from("t", Some("- [ ] list item")), "list item");
        assert_eq!(super::title_from("t", Some("1. numbered")), "numbered");
        assert_eq!(
            super::title_from("t", Some("#123 is an issue")),
            "#123 is an issue"
        );
        assert_eq!(
            super::title_from("t", Some("**Bold only line**")),
            "Bold only line"
        );
        assert_eq!(
            super::title_from("t", Some("Plain title with snake_case and 2 * 3")),
            "Plain title with snake_case and 2 * 3",
            "plain text is unchanged"
        );
        assert!(!super::is_field_line("**Bold only line**"));
        assert!(super::is_field_line("**Kind:** defect"));
    }
}
