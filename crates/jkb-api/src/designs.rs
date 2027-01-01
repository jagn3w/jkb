//! `design.*`: design documents as CRDTs (design D53.4–5), over [`jkb_core::design`].
//!
//! The ops only carry the engine's answers; every rule — the version-token edit, the merge, the
//! reviewer a span names, the derived span states — is the engine's. Update bytes and state vectors
//! cross the wire as standard base64 (an app's `btoa`/`Uint8Array` round trip); a version is the
//! opaque token `jkb design cat` prints.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use jkb_core::design::{self, Approver, Author, DesignRow, DesignText, Edit, SpanView};
use jkb_core::WriteMeta;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::rbac::Principal;
use crate::{ApiError, ErrorCode};

pub mod plans;
pub mod prompts;

fn invalid(why: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Invalid, why)
}

/// Decode a base64 field.
fn bytes(field: &str, value: &str) -> Result<Vec<u8>, ApiError> {
    STANDARD
        .decode(value)
        .map_err(|e| invalid(format!("`{field}` is not base64: {e}")))
}

/// A design, as `design.list` and `design.create` answer it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Design {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Where it lives (`designs/<repo>`).
    pub namespace: Option<String>,
    /// Its newest update's seq.
    pub seq: i64,
    /// The `mq` topic its updates are announced on.
    pub topic: String,
    /// Where `jkb design export` writes it, relative to the repository root (D55.6).
    #[serde(default)]
    pub doc_target: Option<String>,
    /// The files it was made from, each with the blake3 of its content then (D55.5).
    #[serde(default)]
    pub sources: Vec<Source>,
    /// The design it is nested under, or `None` at the top level.
    #[serde(default)]
    pub parent: Option<String>,
    /// Retired (`design.retire`): listed only by `design.list { retired: true }`.
    #[serde(default)]
    pub retired: bool,
    /// Flagged history (`design.history`): left out of its parent's export, with everything under
    /// it. Absent from an older daemon, which has no such flag.
    #[serde(default)]
    pub history: bool,
    /// How much of its text is in each state, when the listing was asked for it (`review`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewCounts>,
    /// How many tasks under its plans and its one-offs are not done or cancelled
    /// (`jkb_core::plan::Plans::open_tasks`), when the listing was asked for `review`.
    /// Absent otherwise, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_tasks: Option<u64>,
    /// How many of its changes were approved by their own author and wait for someone else's
    /// approval (`design.list`; 0 elsewhere, and from an older daemon).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub self_approved: usize,
}

/// Non-whitespace characters per span state (`jkb_core::design::StateCounts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCounts {
    /// Uncovered or PROPOSED.
    pub proposed: u64,
    /// APPROVED.
    pub approved: u64,
    /// STAGED.
    pub staged: u64,
    /// IMPLEMENTED.
    pub implemented: u64,
}

impl From<DesignRow> for Design {
    fn from(d: DesignRow) -> Self {
        Self {
            topic: design::topic(&d.uid),
            uid: d.uid,
            title: d.title,
            namespace: d.namespace,
            seq: d.seq,
            doc_target: d.meta.doc_target,
            sources: d.meta.sources.into_iter().map(Source::from).collect(),
            parent: d.parent,
            retired: d.retired,
            history: d.meta.history,
            review: None,
            open_tasks: None,
            self_approved: 0,
        }
    }
}

/// A file a design was made from (D55.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// Relative to the repository root.
    pub path: String,
    /// Lowercase hex blake3 of its content when it was recorded.
    pub blake3: String,
}

impl From<design::Source> for Source {
    fn from(s: design::Source) -> Self {
        Self {
            path: s.path,
            blake3: s.blake3,
        }
    }
}

impl From<Source> for design::Source {
    fn from(s: Source) -> Self {
        Self {
            path: s.path,
            blake3: s.blake3,
        }
    }
}

/// A design rendered for its doc target, as `design.export` answers it (D55.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Export {
    /// The design.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The repo it belongs to (`designs/<repo>`): its doc target is a path in that repo's checkout.
    #[serde(default)]
    pub repo: Option<String>,
    /// Where it is written, relative to the repository root; `None` when it names no target.
    pub doc_target: Option<String>,
    /// The version token it was rendered at.
    pub version: String,
    /// The whole file: the generated header, then the approved text.
    pub text: String,
}

impl From<design::Exported> for Export {
    fn from(e: design::Exported) -> Self {
        Self {
            uid: e.uid,
            title: e.title,
            repo: e.repo,
            doc_target: e.doc_target,
            version: e.version.token(),
            text: e.text,
        }
    }
}

/// One piece of a span's text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    /// UTF-16 start in the text.
    pub start: u32,
    /// UTF-16 end (equal to `start` for removed words).
    pub end: u32,
    /// `PROPOSED`, `APPROVED`, `STAGED` or `IMPLEMENTED`.
    pub state: String,
    /// Words removed since the approval.
    pub removed: bool,
    /// Words written inside the span since the approval. A demoted span's pieces are all
    /// `PROPOSED`; this and `removed` say which words changed.
    #[serde(default)]
    pub added: bool,
    /// Its text.
    pub text: String,
}

/// A span and its derived state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// Its uid.
    pub uid: String,
    /// `operator` or `claude`.
    pub reviewer: String,
    /// Whether the document still anchors it.
    pub anchored: bool,
    /// UTF-16 start in the text.
    pub start: u32,
    /// UTF-16 end.
    pub end: u32,
    /// Its text now.
    pub text: String,
    /// `PROPOSED`, `APPROVED`, `STAGED` or `IMPLEMENTED`.
    pub state: String,
    /// Approved once and edited since.
    pub demoted: bool,
    /// Its text, piece by piece.
    pub pieces: Vec<Piece>,
    /// Who approved it.
    pub approved_by: Option<String>,
    /// When.
    pub approved_at: Option<String>,
    /// The plan steps it is staged into.
    pub steps: Vec<String>,
    /// Its pending changes, in text order: what edits did to its approved words that its reviewer
    /// has not approved or sent back (D53.5). Absent from a daemon older than the field.
    #[serde(default)]
    pub changes: Vec<Change>,
}

/// A pending change to approved text ([`design::Change`]): its handle is `span` and `word`, read at
/// a version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// Its handle as one token, `<span>.<client>.<clock>` ([`design::Change::handle`]): what `jkb
    /// design approve <design> --change` takes.
    pub handle: String,
    /// The span it changes.
    pub span: String,
    /// Its first word's Yjs id, `<client>.<clock>`.
    pub word: String,
    /// UTF-16 start in the text.
    pub start: u32,
    /// UTF-16 end: the end of its added words, or `start` for a removal alone.
    pub end: u32,
    /// The approved words it removes.
    pub removed: String,
    /// The words it adds.
    pub added: String,
    /// The other half, when one write moved these words: settled with it by either handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved: Option<MoveEnd>,
}

/// The other half of a move ([`design::MoveEnd`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveEnd {
    /// The span holding it; absent for text no span covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<String>,
    /// Its first word's id.
    pub word: String,
    /// UTF-16 start in the text.
    pub start: u32,
    /// UTF-16 end.
    pub end: u32,
}

impl From<design::Change> for Change {
    fn from(c: design::Change) -> Self {
        Self {
            handle: c.handle(),
            span: c.span,
            word: c.word,
            start: c.start,
            end: c.end,
            removed: c.removed,
            added: c.added,
            moved: c.moved.map(|m| MoveEnd {
                span: m.span,
                word: m.word,
                start: m.start,
                end: m.end,
            }),
        }
    }
}

impl From<SpanView> for Span {
    fn from(v: SpanView) -> Self {
        Self {
            uid: v.uid,
            reviewer: v.reviewer.as_str().to_owned(),
            anchored: v.anchored,
            start: v.start,
            end: v.end,
            text: v.text,
            state: v.state.as_str().to_owned(),
            demoted: v.demoted,
            pieces: v
                .pieces
                .into_iter()
                .map(|p| Piece {
                    start: p.start,
                    end: p.end,
                    state: p.state.as_str().to_owned(),
                    removed: p.removed,
                    added: p.added,
                    text: p.text,
                })
                .collect(),
            approved_by: v.approved_by,
            approved_at: v.approved_at,
            steps: v.steps,
            changes: v.changes.into_iter().map(Change::from).collect(),
        }
    }
}

/// A design's text at one version, as `design.cat` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignDoc {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The plain text.
    pub text: String,
    /// The text with span markers (`⟦<span> STATE⟧ … ⟦/<span>⟧`).
    pub marked: String,
    /// The version token an edit's `base` takes.
    pub version: String,
    /// The version's seq.
    pub seq: i64,
    /// The `mq` topic its updates are announced on.
    pub topic: String,
    /// Its spans, in text order.
    pub spans: Vec<Span>,
    /// Its text no approval covers, in text order, each new or edited since approved
    /// ([`design::Unapproved`]). Absent from a daemon older than the field.
    #[serde(default)]
    pub unapproved: Vec<Unapproved>,
    /// Changes approved by their own author, not yet approved by anyone else: shown in Review
    /// changes and the Design sidebar until confirmed. Absent when none, and from an older daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub self_approved: Vec<SelfApproved>,
}

/// A change approved by its own author ([`design::SelfApproved`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfApproved {
    /// The change's handle, or the passage's span (without `span:`) when it was approved whole.
    pub handle: String,
    /// Who approved it.
    pub approved_by: String,
    /// Who wrote it.
    pub authors: Vec<String>,
    /// The words it added, as approved.
    pub added: String,
    /// The words it removed, as approved.
    pub removed: String,
    /// The passage around it, as approved.
    pub context: String,
    /// When it was approved.
    pub at: String,
}

impl From<design::SelfApproved> for SelfApproved {
    fn from(m: design::SelfApproved) -> Self {
        Self {
            handle: m.handle,
            approved_by: m.approved_by,
            authors: m.authors,
            added: m.added,
            removed: m.removed,
            context: m.context,
            at: m.at,
        }
    }
}

/// A passage no approval covers ([`design::Unapproved`]): new text, or a passage edited since its
/// approval. Only new text can be undone (removed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unapproved {
    /// UTF-16 start in the text.
    pub start: u32,
    /// UTF-16 end.
    pub end: u32,
    /// Its text.
    pub text: String,
    /// Approved once and edited since — not new text.
    pub edited: bool,
    /// The span over it, when one covers it: what approving it whole names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<String>,
    /// New text's handle (`new.<client>.<clock>`), when no span covers it: what approving it, or
    /// pushing back on it, names. Absent for a passage a span covers, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

impl From<design::Unapproved> for Unapproved {
    fn from(u: design::Unapproved) -> Self {
        Self {
            start: u.start,
            end: u.end,
            text: u.text,
            edited: u.edited,
            span: u.span,
            handle: u.handle,
        }
    }
}

impl From<DesignText> for DesignDoc {
    fn from(d: DesignText) -> Self {
        Self {
            marked: design::render(&d),
            topic: design::topic(&d.uid),
            version: d.version.token(),
            seq: d.version.seq,
            uid: d.uid,
            title: d.title,
            text: d.text,
            spans: d.spans.into_iter().map(Span::from).collect(),
            unapproved: d.unapproved.into_iter().map(Unapproved::from).collect(),
            self_approved: d
                .self_approved
                .into_iter()
                .map(SelfApproved::from)
                .collect(),
        }
    }
}

/// What a design write did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    /// The design.
    pub uid: String,
    /// The update's seq; `None` when nothing changed (an update already merged).
    pub seq: Option<i64>,
    /// The design's version after it.
    pub version: String,
    /// Approved spans whose anchors this write moved off their approved words: reviewed whole
    /// again. An edit to the words never demotes; it is a change.
    pub demoted: Vec<String>,
    /// The span a `design.span` made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<String>,
    /// The changes the write made or altered, in text order. Absent when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
    /// Spans the write left covering nothing, which are gone. Absent when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
    /// Open tasks told by a note that the text their plan step stages has a proposed change.
    /// Absent when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub noted: Vec<String>,
}

fn written(uid: String, w: design::Written) -> Written {
    Written {
        uid,
        seq: w.seq,
        version: w.version.token(),
        demoted: w.demoted,
        span: w.span,
        changes: w.changes.into_iter().map(Change::from).collect(),
        gone: w.gone,
        noted: w.noted,
    }
}

/// What a `design.edit` does. Quotes are matched in the base version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "how", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditAsk {
    /// Replace the quote's text (empty `with`: delete it).
    Replace {
        /// The quote.
        find: String,
        /// Which match, from 1.
        #[serde(default)]
        occurrence: Option<usize>,
        /// The replacement.
        with: String,
    },
    /// Insert `text` after the quote.
    InsertAfter {
        /// The quote.
        find: String,
        /// Which match, from 1.
        #[serde(default)]
        occurrence: Option<usize>,
        /// What to insert.
        text: String,
    },
    /// Replace a span's text; the span then covers the new text.
    Span {
        /// The span.
        span: String,
        /// Its new text.
        with: String,
    },
}

impl From<EditAsk> for Edit {
    fn from(a: EditAsk) -> Self {
        match a {
            EditAsk::Replace {
                find,
                occurrence,
                with,
            } => Self::Replace {
                find,
                occurrence,
                with,
            },
            EditAsk::InsertAfter {
                find,
                occurrence,
                text,
            } => Self::InsertAfter {
                find,
                occurrence,
                text,
            },
            EditAsk::Span { span, with } => Self::Span { span, with },
        }
    }
}

/// `design.list`: the live designs, or with `retired` the retired ones instead.
///
/// # Errors
/// A database error.
pub fn list(
    conn: &jkb_core::Conn<'_>,
    repo: Option<&str>,
    review: bool,
    retired: bool,
) -> Result<Vec<Design>, ApiError> {
    let mut out = Vec::new();
    for row in design::list(conn, repo, retired)? {
        let mut d = Design::from(row);
        let id = design::design_id(conn, &d.uid)?;
        d.self_approved = design::self_approval::mark_count(conn, id)?;
        // Opt-in: it loads every design's document and derives every span's state, and counts
        // every design's open tasks. One load and one analysis per design (`review_counts`) and one
        // count query (`open_task_count`): the full `design::read` and plan views it once built
        // here ran 19-27 s over 128 designs and held every agent read behind it (op log,
        // 2026-12-30).
        if review {
            d.open_tasks = Some(jkb_core::plan::open_task_count(conn, id)?);
            let c = design::review_counts(conn, &d.uid)?;
            d.review = Some(ReviewCounts {
                proposed: c.proposed,
                approved: c.approved,
                staged: c.staged,
                implemented: c.implemented,
            });
        }
        out.push(d);
    }
    Ok(out)
}

/// `design.create`: a design under `designs/<repo>`, nested under the design `under` when one is
/// named. Both are one transaction's: the caller's `write_txn` rolls the creation back when the
/// nesting is refused, so a refused parent leaves no top-level design behind (a design cannot be
/// removed).
///
/// # Errors
/// The engine's refusal of either: an unknown parent, or one in another repo.
pub fn create(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    title: &str,
    body: &str,
    under: Option<&str>,
    who: &Author,
) -> Result<Design, ApiError> {
    let made = design::create(conn, meta, repo, title, body, who)?;
    match under {
        None => Ok(made.into()),
        // The design as the nesting leaves it, naming its parent.
        Some(parent) => Ok(design::tree::nest(conn, meta, &made.uid, parent, who)?.into()),
    }
}

/// The author a design write by `principal` is recorded as and held to
/// ([`design::authorship`]): its label, the task the write names (`task`, else the task the
/// principal is scoped to), and held unless it is the operator.
///
/// # Errors
/// A task reference that names no task, or a database error.
pub fn writer(
    conn: &Connection,
    principal: &Principal,
    task: Option<&str>,
) -> Result<Author, ApiError> {
    let task = match task {
        Some(r) => Some(jkb_core::task::resolve_ref(conn, r)?.ok_or_else(|| {
            ApiError::with_code(
                ErrorCode::NotFound,
                format!("no task `{r}` for this design write"),
            )
        })?),
        None => principal.scope,
    };
    Ok(Author::for_principal(
        principal.label.clone(),
        task,
        !principal.is_operator(),
    ))
}

/// `design.retire`: retire a design and every design nested under it, in one write; the answer is
/// each of them as it lists now.
///
/// # Errors
/// The engine's refusal: an unknown or already retired design, a task under it not yet done or
/// cancelled (named), or a namespace mapped to one of its steps (named, with how to clear it).
pub fn retire(conn: &Connection, meta: &WriteMeta, uid: &str) -> Result<Vec<Design>, ApiError> {
    Ok(design::retire(conn, meta, uid)?
        .into_iter()
        .map(Design::from)
        .collect())
}

/// `design.restore`: restore a retired design and every design nested under it.
///
/// # Errors
/// The engine's refusal: an unknown design, one not retired, or one under a retired parent.
pub fn restore(conn: &Connection, meta: &WriteMeta, uid: &str) -> Result<Vec<Design>, ApiError> {
    Ok(design::restore(conn, meta, uid)?
        .into_iter()
        .map(Design::from)
        .collect())
}

/// What `design.split` made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Split {
    /// The design split, as it lists now.
    pub parent: Design,
    /// One child design per section, in order.
    pub children: Vec<Design>,
    /// Spans moved into a child.
    pub moved: usize,
    /// Of those, the ones whose approval was carried over.
    pub carried: usize,
}

/// The heading level `design.split` splits at when none is named: `##`.
#[must_use]
pub const fn default_split_level() -> usize {
    2
}

/// `design.move`: nest a design under another design of its repo.
///
/// # Errors
/// An unknown design, a parent in another repo, or a cycle (`design::tree::nest`).
pub fn nest(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    under: &str,
    who: &Author,
) -> Result<Design, ApiError> {
    Ok(design::tree::nest(conn, meta, uid, under, who)?.into())
}

/// `design.split`: one child design per heading of `level`, approvals carried.
///
/// # Errors
/// As `design::tree::split`.
pub fn split(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    level: usize,
    who: &Author,
) -> Result<Split, ApiError> {
    let s = design::tree::split(conn, meta, uid, base, level, who)?;
    Ok(Split {
        parent: s.parent.into(),
        children: s.children.into_iter().map(Design::from).collect(),
        moved: s.moved,
        carried: s.carried,
    })
}

/// `design.export`: one design rendered for its doc target, or — with no `uid` — every design (of
/// `repo`, when named) that has one.
///
/// # Errors
/// An unknown design, one whose text or metadata does not read, or one whose doc target another
/// design now in its repo also names (`design::export::export`). With no `uid` the whole listing
/// fails on any such design, so a repo with a shared target exports nothing until one of the two
/// is pointed elsewhere — which `design.target` does, as it does not render.
pub fn export(
    conn: &jkb_core::Conn<'_>,
    uid: Option<&str>,
    repo: Option<&str>,
) -> Result<Vec<Export>, ApiError> {
    let exported = match uid {
        Some(uid) => vec![design::export::export(conn, uid)?],
        None => design::export::exports(conn, repo)?,
    };
    Ok(exported.into_iter().map(Export::from).collect())
}

/// `design.target`: record where a design's export is written.
///
/// # Errors
/// The engine's refusal of the path.
pub fn set_target(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    path: &str,
) -> Result<Design, ApiError> {
    design::export::set_doc_target(conn, meta, uid, path)?;
    Ok(design::row(conn, uid)?.into())
}

/// `design.history`: flag a design history, or clear the flag.
///
/// # Errors
/// The engine's refusal: an unknown or retired design, or one with its own doc target.
pub fn set_history(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    history: bool,
) -> Result<Design, ApiError> {
    design::export::set_history(conn, meta, uid, history)?;
    Ok(design::row(conn, uid)?.into())
}

/// `design.grant_record`: grant task `task` a record edit of design `design`
/// ([`design::record_grant::grant`]). `true` when the grant was written, `false` when the task
/// already held it.
///
/// # Errors
/// The engine's refusal: an unknown design or task, a retired or history design, or one of another
/// repository than the task's.
pub fn grant_record(
    conn: &Connection,
    meta: &WriteMeta,
    design: &str,
    task: &str,
) -> Result<bool, ApiError> {
    Ok(
        design::record_grant::grant(conn, meta, task, design)?
            == design::record_grant::Granted::New,
    )
}

/// `design.sources`: record files a design was made from.
///
/// # Errors
/// The engine's refusal of a path or a hash.
pub fn add_sources(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    sources: Vec<Source>,
) -> Result<Design, ApiError> {
    let sources: Vec<design::Source> = sources.into_iter().map(design::Source::from).collect();
    design::export::add_sources(conn, meta, uid, &sources)?;
    Ok(design::row(conn, uid)?.into())
}

/// `design.cat`.
///
/// # Errors
/// An unknown design.
pub fn cat(conn: &jkb_core::Conn<'_>, uid: &str) -> Result<DesignDoc, ApiError> {
    Ok(design::read(conn, uid)?.into())
}

/// `design.state`: what a peer at `since` lacks (base64), and the version it brings it to.
///
/// # Errors
/// An unknown design, or `since` not a base64 state vector.
pub fn state(
    conn: &Connection,
    uid: &str,
    since: Option<&str>,
) -> Result<(String, design::Version), ApiError> {
    let since = since.map(|s| bytes("since", s)).transpose()?;
    let (update, version) = design::state(conn, uid, since.as_deref())?;
    Ok((STANDARD.encode(update), version))
}

/// `design.apply`.
///
/// # Errors
/// `update` not base64, or the engine's refusal.
pub fn apply(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    update: &str,
    who: &Author,
) -> Result<Written, ApiError> {
    let update = bytes("update", update)?;
    Ok(written(
        uid.to_owned(),
        design::apply(conn, meta, uid, &update, who)?,
    ))
}

/// `design.edit`.
///
/// # Errors
/// The engine's refusal.
pub fn edit(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    ask: EditAsk,
    who: &Author,
) -> Result<Written, ApiError> {
    Ok(written(
        uid.to_owned(),
        design::edit(conn, meta, uid, base, &ask.into(), who)?,
    ))
}

/// `design.span`.
///
/// # Errors
/// An unknown reviewer, or the engine's refusal.
pub fn span(
    conn: &Connection,
    meta: &WriteMeta,
    ask: &SpanAsk,
    who: &Author,
) -> Result<Written, ApiError> {
    let reviewer = design::Reviewer::parse(ask.reviewer.as_deref().unwrap_or("operator"))?;
    Ok(written(
        ask.uid.clone(),
        design::add_span(
            conn,
            meta,
            &ask.uid,
            &ask.base,
            &ask.find,
            ask.occurrence,
            reviewer,
            who,
        )?,
    ))
}

/// A `design.span`'s fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanAsk {
    /// The design.
    pub uid: String,
    /// The version the quote was read at.
    pub base: String,
    /// The quote the span covers.
    pub find: String,
    /// Which match, from 1.
    pub occurrence: Option<usize>,
    /// `operator` (the default) or `claude`.
    pub reviewer: Option<String>,
}

/// `design.approve`, as `principal`: the operator, or a Claude session recorded by its label, at the
/// version `base` the reviewer read. The engine refuses an approver the span does not name, and a
/// span whose words changed since `base` (D53.4–5).
///
/// # Errors
/// The engine's refusal.
pub fn approve(
    conn: &Connection,
    meta: &WriteMeta,
    span: &str,
    base: &str,
    principal: &Principal,
) -> Result<Span, ApiError> {
    let approver = if principal.is_operator() {
        Approver::Operator
    } else {
        Approver::Claude(principal.label.clone())
    };
    Ok(design::approve(conn, meta, span, base, &approver)?.into())
}

/// What settling one pending change did (`design.approve_change`, `design.send_back`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    /// It was settled already — approved, sent back, or edited until it is no change — and nothing
    /// was written. A handle that named a change once is answered so, never "not found".
    pub already: bool,
    /// The spans an approval moved, as they read now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<Span>,
    /// Spans whose last words' removal was approved: gone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
    /// Spans an approval made for moved text no span covered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub made: Vec<String>,
    /// The text write a send-back made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<Written>,
    /// Self-approval marks the approval confirmed: changes their own authors approved, now approved
    /// by someone else too. Absent when none, and from an older daemon.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub confirmed: usize,
    /// What went wrong after the write without undoing it: an approval that stands, whose pending
    /// `jkb design approve` requests could not be declined.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Settled {
    fn already() -> Self {
        Self {
            already: true,
            spans: Vec::new(),
            gone: Vec::new(),
            made: Vec::new(),
            written: None,
            confirmed: 0,
            warnings: Vec::new(),
        }
    }
}

fn approver_of(principal: &Principal) -> Approver {
    if principal.is_operator() {
        Approver::Operator
    } else {
        Approver::Claude(principal.label.clone())
    }
}

/// `design.approve_change`, as `principal`: approve the pending change `span` + `word` as read at
/// `base`, held to the reviewer the span names ([`design::approve_change`]).
///
/// # Errors
/// The engine's refusal.
pub fn approve_change(
    conn: &Connection,
    meta: &WriteMeta,
    span: &str,
    word: &str,
    base: &str,
    principal: &Principal,
) -> Result<Settled, ApiError> {
    Ok(settled(design::approve_change(
        conn,
        meta,
        span,
        word,
        base,
        &approver_of(principal),
    )?))
}

/// `design.approve_changes`, as `principal`: approve design `uid` as read at `base` — the change
/// the handle `change` names, or every change still pending of those read, new text no span covers
/// given a span naming the approver ([`design::approve_design`]).
///
/// # Errors
/// The engine's refusal.
pub fn approve_changes(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    change: Option<&str>,
    principal: &Principal,
) -> Result<Settled, ApiError> {
    Ok(settled(design::approve_design(
        conn,
        meta,
        uid,
        base,
        change,
        &approver_of(principal),
    )?))
}

fn settled(s: design::Settled<design::ChangesApproved>) -> Settled {
    match s {
        design::Settled::Already => Settled::already(),
        design::Settled::Now(done) => Settled {
            already: false,
            spans: done.spans.into_iter().map(Span::from).collect(),
            gone: done.gone,
            made: done.made,
            written: None,
            confirmed: done.confirmed,
            warnings: Vec::new(),
        },
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
const fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// End the pending `jkb design approve` requests for each span an operator's approval left
/// approved, in a transaction of its own after the approval's ([`jkb_core::exec::decline_approved`]),
/// as [`approve_then_end_requests`] does for one span. Answers what could not be declined.
#[must_use]
pub fn end_requests(
    db: &jkb_core::Db,
    actor: &str,
    principal: &Principal,
    now: i64,
    spans: &[Span],
) -> Vec<String> {
    let mut warnings = Vec::new();
    if !principal.is_operator() {
        return warnings;
    }
    for span in spans {
        let uid = span.uid.clone();
        if let Err(e) = db.write_txn_with(actor, move |c, m| -> Result<_, ApiError> {
            Ok(jkb_core::exec::decline_approved(c, m, &uid, now)?)
        }) {
            warnings.push(format!(
                "{} is approved, but the pending `jkb design approve` requests for it could not \
                 be declined: {}",
                span.uid, e.message
            ));
        }
    }
    warnings
}

/// `design.send_back`: send the pending change `span` + `word`, read at `base`, back — an ordinary
/// text write ([`design::send_back`]).
///
/// # Errors
/// The engine's refusal.
pub fn send_back(
    conn: &Connection,
    meta: &WriteMeta,
    span: &str,
    word: &str,
    base: &str,
    who: &Author,
) -> Result<Settled, ApiError> {
    Ok(
        match design::send_back(conn, meta, span, word, base, who)? {
            design::Settled::Already => Settled::already(),
            design::Settled::Now((uid, w)) => Settled {
                already: false,
                spans: Vec::new(),
                gone: Vec::new(),
                made: Vec::new(),
                written: Some(written(uid, w)),
                confirmed: 0,
                warnings: Vec::new(),
            },
        },
    )
}

/// What pushing back on a change did (`design.request_changes`, `design.undo_change`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pushed {
    /// Nothing read is pending any more, and nothing was written.
    pub already: bool,
    /// The comment threads it started, one per change (`design.threads` lists them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<String>,
    /// The text write an undo made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<Written>,
}

/// The change a push-back names: a handle (`change`), or new text by `start` and `end` in the
/// version read — or, where the op allows it, neither (every change read).
///
/// # Errors
/// Both named, half a range, or a malformed handle.
pub fn push_target(
    change: Option<&str>,
    start: Option<u32>,
    end: Option<u32>,
) -> Result<Option<design::pushback::Target>, ApiError> {
    use design::pushback::Target;
    match (change, start, end) {
        (None, None, None) => Ok(None),
        (Some(handle), None, None) => Ok(Some(match design::parse_handle(handle)? {
            design::Handle::Change { span, word } => Target::Change { span, word },
            design::Handle::NewText { word } => Target::NewWord { word },
        })),
        (None, Some(start), Some(end)) => Ok(Some(Target::NewText { start, end })),
        _ => Err(invalid(
            "name the change once: `change` (its handle), or `start` and `end` for new text",
        )),
    }
}

/// `design.request_changes`, as `principal`: leave `target` (or, with `None`, every change read at
/// `base`) as written and start a comment thread on each holding `note`, in one write
/// ([`design::pushback::request_changes`]).
///
/// # Errors
/// The engine's refusal.
pub fn request_changes(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    target: Option<&design::pushback::Target>,
    note: Option<&str>,
    principal: &Principal,
) -> Result<Pushed, ApiError> {
    Ok(
        match design::pushback::request_changes(
            conn,
            meta,
            uid,
            base,
            target,
            note,
            &author(principal),
        )? {
            design::Settled::Already => Pushed {
                already: true,
                threads: Vec::new(),
                written: None,
            },
            design::Settled::Now(threads) => Pushed {
                already: false,
                threads,
                written: None,
            },
        },
    )
}

/// `design.undo_change`, as `principal`: write `target` back to its approved words, or remove new
/// text, its `note` a thread on what is left, in one write ([`design::pushback::undo_change`]).
///
/// # Errors
/// The engine's refusal.
pub fn undo_change(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    target: &design::pushback::Target,
    note: Option<&str>,
    who: &Author,
) -> Result<Pushed, ApiError> {
    Ok(
        match design::pushback::undo_change(conn, meta, uid, base, target, note, who)? {
            design::Settled::Already => Pushed {
                already: true,
                threads: Vec::new(),
                written: None,
            },
            design::Settled::Now(u) => Pushed {
                already: false,
                threads: u.thread.into_iter().collect(),
                written: Some(written(u.design, u.written)),
            },
        },
    )
}

/// An approval, committed, and then the run requests it answered ended: what `design.approve` and
/// `design.approve_selection` both run, so neither arm can approve without ending them.
///
/// `approve` runs in its own write transaction. Once it has committed and the approver is the
/// operator — declining is the operator's alone — every pending `jkb design approve` request for
/// the span it approved is declined in a **second** transaction
/// ([`jkb_core::exec::decline_approved`]), including when the span was already approved. Two
/// transactions, so `jkb undo` can still take the approval back: a decline has no undo, and the
/// bare undo reaches past it to the approval (the decline stays). A decline that fails does not
/// fail the approval, which stands: it comes back as a warning.
///
/// # Errors
/// The approval's refusal.
pub fn approve_then_end_requests<F>(
    db: &jkb_core::Db,
    actor: &str,
    principal: &Principal,
    now: i64,
    approve: F,
) -> Result<(Span, Vec<String>), ApiError>
where
    F: FnOnce(&Connection, &WriteMeta) -> Result<Span, ApiError> + Send + 'static,
{
    let span = db.write_txn_with(actor, move |c, m| approve(c, m))?;
    let mut warnings = Vec::new();
    if principal.is_operator() {
        let uid = span.uid.clone();
        if let Err(e) = db.write_txn_with(actor, move |c, m| -> Result<_, ApiError> {
            Ok(jkb_core::exec::decline_approved(c, m, &uid, now)?)
        }) {
            warnings.push(format!(
                "{} is approved, but the pending `jkb design approve` requests for it could not \
                 be declined: {}",
                span.uid, e.message
            ));
        }
    }
    Ok((span, warnings))
}

/// One comment in a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    /// Its uid.
    pub uid: String,
    /// Who wrote it: `operator`, or the Claude principal's label.
    pub by: String,
    /// When.
    pub at: String,
    /// What it says.
    pub text: String,
}

/// A comment thread as it reads now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    /// Its uid.
    pub uid: String,
    /// The design it is on.
    pub design: String,
    /// Whether its words are still in the text.
    pub anchored: bool,
    /// UTF-16 start of its words now.
    pub start: u32,
    /// UTF-16 end.
    pub end: u32,
    /// Its words now.
    pub quote: String,
    /// The words it was started on.
    pub started_on: String,
    /// `open` or `resolved`.
    pub status: String,
    /// Its comments, in order.
    pub comments: Vec<Comment>,
}

impl From<design::threads::Thread> for Thread {
    fn from(t: design::threads::Thread) -> Self {
        Self {
            uid: t.uid,
            design: t.design,
            anchored: t.anchored,
            start: t.start,
            end: t.end,
            quote: t.quote,
            started_on: t.started_on,
            status: t.status,
            comments: t
                .comments
                .into_iter()
                .map(|c| Comment {
                    uid: c.uid,
                    by: c.by,
                    at: c.at,
                    text: c.text,
                })
                .collect(),
        }
    }
}

/// The words a thread or a selection's approval names: a quote, or a UTF-16 range — exactly one.
///
/// # Errors
/// Both or neither given, or half a range.
pub fn words(
    find: Option<String>,
    occurrence: Option<usize>,
    start: Option<u32>,
    end: Option<u32>,
) -> Result<design::threads::Words, ApiError> {
    match (find, start, end) {
        (Some(find), None, None) => Ok(design::threads::Words::Quote { find, occurrence }),
        (None, Some(start), Some(end)) if occurrence.is_none() => {
            Ok(design::threads::Words::Range { start, end })
        }
        _ => Err(invalid(
            "name the words once: `find` (with an optional `occurrence`), or `start` and `end`",
        )),
    }
}

/// Who a comment is by: `operator`, or the principal's label.
fn author(principal: &Principal) -> String {
    if principal.is_operator() {
        "operator".to_owned()
    } else {
        principal.label.clone()
    }
}

/// `design.threads`.
///
/// # Errors
/// An unknown design.
pub fn threads(conn: &Connection, uid: &str) -> Result<(Vec<Thread>, String), ApiError> {
    let (threads, version) = design::threads::list_at(conn, uid)?;
    Ok((
        threads.into_iter().map(Thread::from).collect(),
        version.token(),
    ))
}

/// `design.thread_start`.
///
/// # Errors
/// The engine's refusal.
pub fn thread_start(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    words: &design::threads::Words,
    principal: &Principal,
    text: &str,
) -> Result<Thread, ApiError> {
    Ok(design::threads::start(conn, meta, uid, base, words, &author(principal), text)?.into())
}

/// `design.thread_reply`.
///
/// # Errors
/// The engine's refusal.
pub fn thread_reply(
    conn: &Connection,
    meta: &WriteMeta,
    thread: &str,
    principal: &Principal,
    text: &str,
) -> Result<Thread, ApiError> {
    Ok(design::threads::reply(conn, meta, thread, &author(principal), text)?.into())
}

/// `design.thread_resolve`.
///
/// # Errors
/// The engine's refusal.
pub fn thread_resolve(
    conn: &Connection,
    meta: &WriteMeta,
    thread: &str,
    principal: &Principal,
) -> Result<Thread, ApiError> {
    Ok(design::threads::resolve(conn, meta, thread, &author(principal))?.into())
}

/// `design.approve_selection`: the operator's alone (RBAC holds it to `Admin`, and the engine to
/// the operator approver).
///
/// # Errors
/// The engine's refusal.
pub fn approve_selection(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    words: &design::threads::Words,
    principal: &Principal,
) -> Result<Span, ApiError> {
    let approver = if principal.is_operator() {
        Approver::Operator
    } else {
        Approver::Claude(principal.label.clone())
    };
    Ok(design::approve_selection(conn, meta, uid, base, words, &approver)?.into())
}

/// `design.stage`.
///
/// # Errors
/// The engine's refusal.
pub fn stage(
    conn: &Connection,
    meta: &WriteMeta,
    span: &str,
    step: &str,
) -> Result<Span, ApiError> {
    Ok(jkb_core::plan::stage(conn, meta, span, step)?.into())
}

/// What prompt a `design.prompt` builds (D53.5–6): *Discuss* a selection (answered as a
/// [`Prompt`]), *Play* a plan or a task (answered as a [`WorkPrompt`]), or a *New prompt* with the
/// operator's own words (answered as a [`prompts::NewPrompt`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PromptAsk {
    /// *Play* an execution plan: its steps, their tasks, the spans they stage, and the strategy
    /// the work runs under.
    Play {
        /// The plan.
        plan: String,
        /// The workflow strategy the operator chose for the plan's tasks. Pins nothing: the prompt
        /// says which open tasks run it and names any that do not. Omitted, no choice is claimed and
        /// each task keeps its own (the default while unpinned).
        #[serde(default)]
        strategy: Option<String>,
        /// Start only the tasks nobody holds (the plan is partly in flight): the prompt names only
        /// the waiting ones. Refused when none is waiting.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        only_waiting: bool,
        /// Take these tasks over from the ended sessions holding them: each is reclaimed in the
        /// transaction that builds the prompt, and the ask is refused if any is not provably held by
        /// an ended session any more.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        take_over: Vec<String>,
    },
    /// *Play* one task: what it is, where it sits in its design, and the strategy it runs.
    Task {
        /// The task.
        uid: String,
        /// Take the task over from the ended session holding it ([`InFlight`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        take_over: Vec<String>,
    },
    /// *Execute* one step of a plan: the plan's prompt, restricted to that step's tasks.
    Step {
        /// The step.
        step: String,
        /// As [`PromptAsk::Play`]'s.
        #[serde(default)]
        strategy: Option<String>,
        /// As [`PromptAsk::Play`]'s.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        only_waiting: bool,
        /// As [`PromptAsk::Play`]'s.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        take_over: Vec<String>,
    },
    /// A new session on a design, started with the operator's own words.
    New {
        /// The design.
        uid: String,
        /// What the operator asks; empty when they will say it in the session.
        #[serde(default)]
        text: String,
    },
    /// Discuss a selection of a design's text with Claude.
    Discuss {
        /// The design.
        uid: String,
        /// The version token the selection was made in; the current version when omitted.
        #[serde(default)]
        base: Option<String>,
        /// UTF-16 start of the selection.
        start: u32,
        /// UTF-16 end.
        end: u32,
    },
}

impl PromptAsk {
    /// Whether the ask takes tasks over from ended sessions: it then writes (the reclaims), and is
    /// the operator's.
    #[must_use]
    pub const fn takes_over(&self) -> bool {
        match self {
            Self::Play { take_over, .. }
            | Self::Step { take_over, .. }
            | Self::Task { take_over, .. } => !take_over.is_empty(),
            Self::New { .. } | Self::Discuss { .. } => false,
        }
    }
}

/// What an Execute would start that is already in flight ([`ErrorCode::InFlight`]'s detail): the
/// live sessions launched on the work, the tasks being worked on now and who is on them, the tasks a
/// session holds, and the tasks waiting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InFlight {
    /// Being worked on now, with the first one on it.
    pub active: Vec<(String, jkb_core::work_state::Worker)>,
    /// Claimed: held by a session that is not working on it now (or has ended).
    pub claimed: Vec<(String, jkb_core::work_state::Holder)>,
    /// Waiting: nobody holds them.
    pub waiting: Vec<String>,
    /// The live sessions launched on the work, whether or not they hold a claim now
    /// ([`jkb_core::work_state::launched_live`]): the plan or task uid each was launched on, and
    /// the session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<(String, jkb_core::work_state::Worker)>,
}

/// **The Execute guard**, in the op so every client gets it: the target `tasks` (uid and id; finished
/// ones are passed over), refused with [`ErrorCode::InFlight`] when one is being worked on, or held
/// by a session not proved ended, or when any of `sessions` (the live sessions launched on the work,
/// by the uid each was launched on) is running it — unless `only_waiting`, which narrows the work to
/// the waiting tasks, the operator having confirmed starting them alongside those sessions. Each of
/// `take_over` must be held by an ended session; it is reclaimed here, under `meta`. Returns the uids
/// the prompt names: every target, or only the waiting ones (and those taken over).
///
/// # Errors
/// [`ErrorCode::InFlight`], or [`ErrorCode::Invalid`] for an opt-in that does not match the facts.
pub fn execute_guard(
    conn: &jkb_core::Conn<'_>,
    meta: Option<&WriteMeta>,
    tasks: &[(String, jkb_types::ItemId)],
    sessions: Vec<(String, jkb_core::work_state::Worker)>,
    only_waiting: bool,
    take_over: &[String],
) -> Result<std::collections::HashSet<String>, ApiError> {
    use jkb_core::work_state::WorkState;
    let states = jkb_core::work_state::all(conn, &[])?;
    let mut detail = InFlight {
        active: Vec::new(),
        claimed: Vec::new(),
        waiting: Vec::new(),
        sessions,
    };
    let mut ended: Vec<(&str, jkb_types::ItemId, &str)> = Vec::new();
    for (uid, id) in tasks {
        match states.get(id) {
            None => {} // finished: nothing to start
            Some(WorkState::Waiting) => detail.waiting.push(uid.clone()),
            Some(WorkState::Active { who }) => {
                if let Some(w) = who.first() {
                    detail.active.push((uid.clone(), w.clone()));
                }
            }
            Some(WorkState::Claimed {
                holder,
                holder_ended,
                ..
            }) => {
                if *holder_ended {
                    ended.push((uid, *id, &holder.claimant));
                }
                detail.claimed.push((uid.clone(), holder.clone()));
            }
        }
    }
    for t in take_over {
        let Some(&(_, id, claimant)) = ended.iter().find(|(u, _, _)| u == t) else {
            return Err(invalid(format!(
                "`{t}` is not held by an ended session, so it cannot be taken over: read the plan again"
            )));
        };
        let Some(meta) = meta else {
            return Err(invalid(
                "taking a task over writes, and this ask was served as a read",
            ));
        };
        if !jkb_core::claim::reclaim(conn, meta, id, claimant)? {
            return Err(ApiError::with_code(
                ErrorCode::Stale,
                format!("`{t}` changed hands since it was read: read the plan again"),
            ));
        }
    }
    let taken = |uid: &str| take_over.iter().any(|t| t == uid);
    if only_waiting {
        if detail.waiting.is_empty() && take_over.is_empty() {
            return Err(in_flight(
                conn,
                detail,
                "nothing in it is waiting: every task is held",
            ));
        }
        return Ok(detail
            .waiting
            .iter()
            .cloned()
            .chain(take_over.iter().cloned())
            .collect());
    }
    detail.claimed.retain(|(uid, _)| !taken(uid));
    if detail.active.is_empty() && detail.claimed.is_empty() && detail.sessions.is_empty() {
        return Ok(tasks.iter().map(|(u, _)| u.clone()).collect());
    }
    Err(in_flight(conn, detail, ""))
}

/// The in-flight refusal: who is on what, and since when (UTC, as `SQLite` formats it).
pub(crate) fn in_flight(conn: &Connection, detail: InFlight, lead: &str) -> ApiError {
    let since = |w: &jkb_core::work_state::Worker| {
        w.since_ms
            .and_then(|ms| {
                conn.query_row(
                    "SELECT strftime('%Y-%m-%d %H:%M UTC', ?1 / 1000, 'unixepoch')",
                    [ms],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            })
            .map(|t| format!(" since {t}"))
            .unwrap_or_default()
    };
    let mut parts: Vec<String> = Vec::new();
    for (uid, w) in &detail.sessions {
        // A launch names a plan (*Play* on it or a step) or a task, and every plan uid is minted
        // `plan:` (`jkb_core::plan::create`).
        let what = if uid.starts_with("plan:") {
            "plan"
        } else {
            "task"
        };
        parts.push(format!(
            "session '{}' is running {what} {uid}{}",
            w.session_name,
            since(w)
        ));
    }
    for (uid, w) in &detail.active {
        let since = since(w);
        parts.push(format!(
            "{uid} is being worked on by {} in session '{}'{since}",
            w.agent_type
                .as_deref()
                .or(w.role.as_deref())
                .unwrap_or("the session"),
            w.session_name
        ));
    }
    for (uid, h) in &detail.claimed {
        let by = h
            .session_name
            .as_deref()
            .map_or_else(|| h.claimant.clone(), |n| format!("session '{n}'"));
        let ended = if matches!(h.session_state, jkb_core::work_state::HolderSession::Ended) {
            " (ended: it can be taken over)"
        } else {
            ""
        };
        parts.push(format!("{uid} is claimed by {by}{ended}"));
    }
    let head = if lead.is_empty() {
        "already in flight".to_owned()
    } else {
        format!("already in flight, and {lead}")
    };
    let mut e = ApiError::with_code(
        ErrorCode::InFlight,
        format!(
            "{head}: {}. Start only the waiting tasks, take over the tasks of ended sessions, or send the work to the session on it.",
            parts.join("; ")
        ),
    );
    e.in_flight = Some(Box::new(detail));
    e
}

/// A prompt for a Claude session, and what it was built from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prompt {
    /// `discuss`.
    pub kind: String,
    /// The design.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The version the selection was resolved in.
    pub version: String,
    /// UTF-16 start.
    pub start: u32,
    /// UTF-16 end.
    pub end: u32,
    /// The selected text, as an edit quotes it.
    pub quote: String,
    /// Which match of the quote the selection is, from 1, when it occurs more than once.
    pub occurrence: Option<usize>,
    /// The spans the selection touches.
    pub spans: Vec<String>,
    /// The prompt itself: what the session is started with.
    pub prompt: String,
}

/// The longest run of backticks in `s`, so a code fence around it can be one longer.
pub(crate) fn longest_backtick_run(s: &str) -> usize {
    s.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

/// How Claude edits a design's text, as every prompt that teaches it says it (*Discuss*, *New
/// prompt*): one spelling and one uniqueness rule, so the prompts cannot drift apart on either.
/// Whole sentences, ending in a full stop.
pub(crate) fn edit_usage(uid: &str) -> String {
    format!(
        "`jkb design edit {uid} --base <token> --find=<quote> --replace=<text>` (or \
         `--insert-after=<quote> --text=<text>`). Quote enough of the surrounding text that the \
         quote occurs once in the version you read."
    )
}

/// The *Discuss* prompt: the design, the version read, the selection as the quote an edit names it
/// by, the spans it touches, and how to read and edit the design through the CLI.
fn discuss_prompt(d: &design::Discussion) -> String {
    use std::fmt::Write as _;
    let version = d.version.token();
    let fence = "`".repeat(longest_backtick_run(&d.quote).max(2) + 1);
    let mut p = String::new();
    let _ = writeln!(
        p,
        "The operator selected a passage of the design \"{}\" ({}) in Code Factory and wants to \
         discuss it with you.",
        d.title, d.uid
    );
    let _ = writeln!(p);
    let _ = writeln!(
        p,
        "The passage (UTF-16 {}..{} of version {version}):",
        d.start, d.end
    );
    let _ = writeln!(p, "{fence}\n{}\n{fence}", d.quote);
    // The block cannot show whitespace or a line break at the passage's edges, and the quote and its
    // occurrence count them: the exact quote is given as a JSON string too, and an edge said aloud.
    let exact = serde_json::to_string(&d.quote).unwrap_or_default();
    let _ = writeln!(p, "Exactly, as a JSON string: {exact}");
    if d.quote.trim() != d.quote {
        let _ = writeln!(
            p,
            "It begins or ends with whitespace or a line break, which the block above does not \
             show: quote it as the JSON string has it. In bash, `$'…'` quoting passes a line break \
             as `\\n` (e.g. `--find=$'foo\\n'`), where a plain `'…'` or `\"…\"` passes the two \
             characters; inside `$'…'` an apostrophe is written `\\'` and a backslash `\\\\`."
        );
    }
    match d.occurrence {
        Some(k) => {
            let _ = writeln!(
                p,
                "In version {version} that text occurs {} times; the selection is occurrence {k}.",
                d.occurrences
            );
        }
        None => {
            let _ = writeln!(p, "In version {version} that text occurs once.");
        }
    }
    if d.spans.is_empty() {
        let _ = writeln!(
            p,
            "It is covered by no span, so it reads as PROPOSED (D53.5)."
        );
    } else {
        let _ = writeln!(p, "It touches these spans (D53.5):");
        for s in &d.spans {
            let _ = writeln!(
                p,
                "- {} {} (its reviewer: {})",
                s.uid,
                s.state.as_str(),
                s.reviewer.as_str()
            );
        }
    }
    let _ = writeln!(p);
    let _ = writeln!(
        p,
        "Read the whole design first: `jkb design cat {}` prints it with span markers and a \
         version token. Discuss the passage with the operator; change nothing until they ask you \
         to.",
        d.uid
    );
    let _ = writeln!(
        p,
        "When they do, edit through the CLI against a version you read — your edit merges with \
         anything written since, and the quote is matched in that version, never the latest: \
         {}",
        edit_usage(&d.uid)
    );
    // The occurrence counts matches in the version the selection was made in, and in no other: it
    // is given only beside that version's token, never as part of a command with another one.
    let pinned = match d.occurrence {
        Some(k) => format!(
            " --occurrence {k}`. That occurrence holds only with `--base {version}`; never pair it \
             with a newer token"
        ),
        None => "`".to_owned(),
    };
    let _ = writeln!(
        p,
        "This passage, in the version it was selected in, is `--base {version} --find=<the \
         passage above>{pinned}. Editing approved text makes it PROPOSED again until it is \
         re-approved."
    );
    p
}

/// What a `design.prompt` answers: a *Discuss* prompt, a *Play* one, or a *New prompt*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptAnswer {
    /// `discuss`.
    Discuss(Prompt),
    /// `play` or `task`.
    Work(plans::WorkPrompt),
    /// `new`.
    New(prompts::NewPrompt),
}

/// `design.prompt`.
///
/// # Errors
/// The engine's refusal of the selection, or an unknown plan, task or strategy.
pub fn prompt(
    conn: &jkb_core::Conn<'_>,
    meta: Option<&WriteMeta>,
    ask: &PromptAsk,
) -> Result<PromptAnswer, ApiError> {
    match ask {
        PromptAsk::Discuss {
            uid,
            base,
            start,
            end,
        } => {
            let d = design::discussion(conn, uid, base.as_deref(), *start, *end)?;
            Ok(PromptAnswer::Discuss(Prompt {
                kind: "discuss".to_owned(),
                prompt: discuss_prompt(&d),
                uid: d.uid,
                title: d.title,
                version: d.version.token(),
                start: d.start,
                end: d.end,
                quote: d.quote,
                occurrence: d.occurrence,
                spans: d.spans.into_iter().map(|s| s.uid).collect(),
            }))
        }
        PromptAsk::Play {
            plan,
            strategy,
            only_waiting,
            take_over,
        } => {
            let only = plans::guard_plan(conn, meta, plan, None, *only_waiting, take_over)?;
            plans::play_prompt(
                conn,
                plan,
                strategy.as_deref(),
                &plans::Narrow::of(None, only, *only_waiting),
            )
            .map(PromptAnswer::Work)
        }
        PromptAsk::Step {
            step,
            strategy,
            only_waiting,
            take_over,
        } => {
            let plan = plans::plan_of_step(conn, step)?;
            let only = plans::guard_plan(conn, meta, &plan, Some(step), *only_waiting, take_over)?;
            plans::play_prompt(
                conn,
                &plan,
                strategy.as_deref(),
                &plans::Narrow::of(Some(step.clone()), only, *only_waiting),
            )
            .map(PromptAnswer::Work)
        }
        PromptAsk::Task { uid, take_over } => {
            plans::guard_task(conn, meta, uid, take_over)?;
            plans::task_prompt(conn, uid).map(PromptAnswer::Work)
        }
        PromptAsk::New { uid, text } => prompts::new_prompt(conn, uid, text).map(PromptAnswer::New),
    }
}

/// `design.spans`.
///
/// # Errors
/// An unknown design.
pub fn spans(conn: &jkb_core::Conn<'_>, uid: &str) -> Result<Vec<Span>, ApiError> {
    Ok(design::spans(conn, uid)?
        .into_iter()
        .map(Span::from)
        .collect())
}

#[cfg(test)]
mod tests;
