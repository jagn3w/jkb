//! Design documents (design D53.4–5, `docs/code-factory.md`).
//!
//! A design is an item (`kind = 'design'`) homed under `designs/<repo>/`. Its body is a Yjs
//! document whose text is one `Y.Text` (`body`), stored as the append-only `design_updates` log
//! (plus a `design_snapshots` compaction) — the table is the source of truth, and every rendering
//! of the text is derived from it here, in a throwaway [`crdt::Crdt`].
//!
//! **Every update is a changelogged write** ([`DESIGN_UPDATES`]), and `jkb undo` of one is a
//! *new* update that reverts it ([`revert_update`]), never a deleted row: a peer that merged an
//! update keeps it, so deleting history would only make the table disagree with every editor.
//!
//! **An edit is resolved against the version its author read.** [`read`] answers a version token
//! with the text; [`edit`] finds its quote in *that* version, builds the change against that
//! version's items, and merges it over everything written since — the way two editors of one
//! paragraph merge. It is refused only where no merge exists: the quoted text was deleted after the
//! base, or the base predates the last compaction. A quote that is missing or ambiguous *in the
//! base* is refused, never guessed at.
//!
//! **Span state is one recorded fact and two derived ones** (D53.5). APPROVED is recorded on the
//! span's item, as the Yjs ids of the words approved, in the version the reviewer read
//! ([`crdt::Crdt::attest`]); whether those are still the span's words is derived by diffing the
//! text against them. STAGED (a `stages` edge to a plan step) and IMPLEMENTED (every staged step has
//! tasks, all `done`) are read from the graph, never stored.

// The design extension's own migration sequence, recorded in its own history table. It is
// machine-generated, so the pedantic lints are relaxed for just this module (as `migrate.rs` does).
#[allow(clippy::pedantic)]
mod embedded {
    refinery::embed_migrations!("src/design/migrations");
}

/// Designs as an extension: the CRDT update log and its compaction, export targets, sources,
/// flagged history, self-approvals, authorship and record-edit grants.
pub static EXTENSION: crate::extension::Extension = crate::extension::Extension {
    name: "design",
    requires: &[&crate::mq::EXTENSION],
    migrations: Some(crate::extension::Migrations {
        runner: embedded::migrations::runner,
    }),
    tables: &[
        crate::extension::TableSpec::new("design_updates"),
        crate::extension::TableSpec::new("design_snapshots"),
        crate::extension::TableSpec::new("design_doc_targets"),
        crate::extension::TableSpec::new("design_sources"),
        crate::extension::TableSpec::new("design_history"),
        crate::extension::TableSpec::new("design_self_approvals"),
        crate::extension::TableSpec::new("design_authorship"),
        crate::extension::TableSpec::new("design_record_grants"),
    ],
    retired: &[],
    entities: &[
        &DESIGN_UPDATES_SPEC,
        &DESIGN_SNAPSHOTS_SPEC,
        &DESIGN_DOC_TARGETS_SPEC,
        &DESIGN_SOURCES_SPEC,
        &DESIGN_HISTORY_SPEC,
        &DESIGN_SELF_APPROVALS_SPEC,
        &DESIGN_RECORD_GRANTS_SPEC,
    ],
    kinds: &KINDS,
    predicates: &[],
    namespace_types: &[],
    undo: &[&DESIGN_UNDO],
    on_item_removed: None,
    provides: &[],
};

/// A design document's CRDT updates (design D53.4), keyed by the update row's `id`. An insert is
/// reverted by a newer update ([`DESIGN_REVERT`]), never by deleting the row.
pub static DESIGN_UPDATES_SPEC: crate::changelog::EntitySpec = crate::changelog::EntitySpec {
    table: "design_updates",
    insert_inverse: crate::changelog::InsertInverse::Custom(&DESIGN_REVERT),
    inverses: &[],
    selection: crate::changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`DESIGN_UPDATES_SPEC`]'s entity.
pub const DESIGN_UPDATES: Entity = Entity::new(&DESIGN_UPDATES_SPEC);

/// A design's compaction, keyed by the design's item id: logged as an update, and bookkeeping — the
/// document it stores is the one its updates made, so it changes no document, only how one is
/// stored.
pub static DESIGN_SNAPSHOTS_SPEC: crate::changelog::EntitySpec = crate::changelog::EntitySpec {
    table: "design_snapshots",
    insert_inverse: crate::changelog::InsertInverse::Never,
    inverses: &[],
    selection: crate::changelog::Selection::Work,
    bookkeeping: &[Op::Update],
};
/// [`DESIGN_SNAPSHOTS_SPEC`]'s entity.
pub const DESIGN_SNAPSHOTS: Entity = Entity::new(&DESIGN_SNAPSHOTS_SPEC);

/// Where a design's export is written (D55.6), keyed by the design's item id (its rowid). A row of
/// its own (V026) so each write undoes alone, and its UNIQUE path refuses an undo that would hand
/// one file to two designs.
pub static DESIGN_DOC_TARGETS_SPEC: crate::changelog::EntitySpec = crate::changelog::EntitySpec {
    table: "design_doc_targets",
    insert_inverse: crate::changelog::InsertInverse::DeleteRow,
    inverses: &[(Op::Update, crate::changelog::Inverse::Columns)],
    selection: crate::changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`DESIGN_DOC_TARGETS_SPEC`]'s entity.
pub const DESIGN_DOC_TARGETS: Entity = Entity::new(&DESIGN_DOC_TARGETS_SPEC);

/// A file a design was made from (D55.5), keyed by the row's `id`.
pub static DESIGN_SOURCES_SPEC: crate::changelog::EntitySpec = crate::changelog::EntitySpec {
    table: "design_sources",
    insert_inverse: crate::changelog::InsertInverse::DeleteRow,
    inverses: &[(Op::Update, crate::changelog::Inverse::Columns)],
    selection: crate::changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`DESIGN_SOURCES_SPEC`]'s entity.
pub const DESIGN_SOURCES: Entity = Entity::new(&DESIGN_SOURCES_SPEC);

/// A design's flagged history (V046), keyed by the design's item id (its rowid): flagged by an
/// insert, cleared by a delete, each undone alone.
pub static DESIGN_HISTORY_SPEC: crate::changelog::EntitySpec = crate::changelog::EntitySpec {
    table: "design_history",
    insert_inverse: crate::changelog::InsertInverse::DeleteRow,
    inverses: &[(Op::Delete, crate::changelog::Inverse::ReinsertRow)],
    selection: crate::changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`DESIGN_HISTORY_SPEC`]'s entity.
pub const DESIGN_HISTORY: Entity = Entity::new(&DESIGN_HISTORY_SPEC);

/// A design change approved by its own author (V041), keyed by the row's `id`: its insert is
/// undone with the approval that wrote it, and its confirmation is an update undone like any.
pub static DESIGN_SELF_APPROVALS_SPEC: crate::changelog::EntitySpec =
    crate::changelog::EntitySpec {
        table: "design_self_approvals",
        insert_inverse: crate::changelog::InsertInverse::DeleteRow,
        inverses: &[(Op::Update, crate::changelog::Inverse::Columns)],
        selection: crate::changelog::Selection::Work,
        bookkeeping: &[],
    };
/// [`DESIGN_SELF_APPROVALS_SPEC`]'s entity.
pub const DESIGN_SELF_APPROVALS: Entity = Entity::new(&DESIGN_SELF_APPROVALS_SPEC);

/// A record edit's grant ([`record_grant`]), keyed by the row's rowid: written by an insert, which
/// `jkb undo` reverts by deleting the row. Nothing updates or deletes one.
pub static DESIGN_RECORD_GRANTS_SPEC: crate::changelog::EntitySpec = crate::changelog::EntitySpec {
    table: "design_record_grants",
    insert_inverse: crate::changelog::InsertInverse::DeleteRow,
    inverses: &[],
    selection: crate::changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`DESIGN_RECORD_GRANTS_SPEC`]'s entity.
pub const DESIGN_RECORD_GRANTS: Entity = Entity::new(&DESIGN_RECORD_GRANTS_SPEC);

/// A design update reverted by appending a **new** row that reverts it, deleting nothing (design
/// D53.4): every peer that merged the row still holds it, so deleting one would make the table
/// disagree with every open editor, and the next update one of them sends would bring the deleted
/// content straight back. The Yjs `UndoManager` construction, in [`revert_update`], keyed by the
/// reverted row's `id`, which is AUTOINCREMENT so a compaction's deletions never hand it to
/// another update.
///
/// Zero is honest here: an update whose insertions are all deleted and whose deletions are all
/// restored already has nothing left to revert.
pub static DESIGN_REVERT: crate::changelog::CustomInverse = crate::changelog::CustomInverse {
    name: "DesignRevert",
    apply: |conn, meta, entry| revert_update(conn, meta, entry.rowid()?),
    overlap: crate::changelog::Overlap::Row,
    rowid_key: true,
    zero_is_honest: true,
};

/// Design's part in `jkb undo`: what a design's creation and its updates need checked, and what an
/// editor must hear once they are reverted.
struct DesignUndo;

static DESIGN_UNDO: DesignUndo = DesignUndo;

/// What [`DesignUndo::before`] reads: the spans and the designs whose threads the entries touch.
type DesignTouched = (Vec<ItemId>, Vec<String>);

impl crate::extension::UndoParticipant for DesignUndo {
    fn blocker(
        &self,
        conn: &crate::Conn<'_>,
        txn_id: i64,
        entry: &LogEntry,
    ) -> Result<Option<String>> {
        // Deleting a design cascades its document away, so a design's creation is undone only while
        // `undo_would_lose` finds no later work: no compaction, and no row in a design-owned table
        // (`DESIGN_OWNED`) whose `txn_id` is a later transaction not itself undone and not an
        // `undo`. Design-only on purpose — the rule and the generic guard tried and dropped are
        // under docs/foundation.md. Every item's own row is covered by undo's later-writer guard;
        // this adds the design's cascade children, which are keyed by `design_id` and so invisible
        // to that key match.
        if entry.op == Op::Insert.as_str() && entry.table == Entity::ITEMS.as_str() {
            if let Ok(row) = entry.entity_id.parse::<i64>() {
                if let Some(why) = undo_would_lose(conn, ItemId::new(row), txn_id)? {
                    return Ok(Some(why));
                }
            }
        }
        // A design update's revert, refused while it cannot be told apart from the rest.
        if entry.op == Op::Insert.as_str() && entry.table == DESIGN_UPDATES.as_str() {
            if let Ok(row) = entry.entity_id.parse::<i64>() {
                return unrevertable(conn, row);
            }
        }
        Ok(None)
    }

    fn before(
        &self,
        conn: &crate::Conn<'_>,
        entries: &[LogEntry],
    ) -> Result<Box<dyn std::any::Any>> {
        // An approval or a staging is announced on its design's topic when made; its reversal must
        // be too, or an open editor keeps drawing the span APPROVED or STAGED (D53.5). So is a
        // thread's start, reply or resolve: read which designs' threads the entries touch while the
        // items are still there, and announce on their topics once inverted.
        let touched: DesignTouched = (
            spans_touched(conn, entries)?,
            threads::designs_touched(conn, entries)?,
        );
        Ok(Box::new(touched))
    }

    fn after(
        &self,
        conn: &crate::Conn<'_>,
        meta: &WriteMeta,
        _entries: &[LogEntry],
        before: Box<dyn std::any::Any>,
    ) -> Result<()> {
        let (spans, designs) = *before
            .downcast::<DesignTouched>()
            .map_err(|_| invalid("design undo state read as another type".to_owned()))?;
        announce_spans(conn, meta, &spans)?;
        threads::announce_undone(conn, meta, &designs)
    }
}

/// The item kind of a plan step, as a literal: [`STEP_KIND`] is defined from it, and the SQL in
/// [`plan`] that walks the steps `concat!`s it, so the constant and the queries cannot drift. A
/// macro because `concat!` takes only literals; exported to the crate so [`crate::plan`] names it.
macro_rules! step_kind {
    () => {
        "plan_step"
    };
}
pub(crate) use step_kind;

pub mod authorship;
mod by_change;
pub mod crdt;
mod discuss;
pub mod export;
pub mod lookup;
pub mod prompts;
pub mod pushback;
pub mod record_grant;
pub mod self_approval;
pub mod threads;
pub mod tree;

use std::collections::BTreeSet;
use std::fmt::Write as _;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use jkb_types::{EdgeType, Error as TypeError, ItemId, PlacementRole, Resolution};

use crate::changelog::{self, Entity, LogEntry, Op};
use crate::mq::{self, Draft, QueueError, TopicSpec};
use crate::store::WriteMeta;
use crate::{containment, edge, item, ns, placement, Error, Result};
pub use authorship::{authors, designs_of_task, Author};
pub use by_change::{
    approve_design, handle as change_handle, new_text_handle, parse_handle, Handle,
};
use crdt::{Crdt, PieceKind, RawChange, SpanDiff};
pub use discuss::{discussion, Discussion, Touched, MAX_DISCUSS_UNITS};
pub use export::{DesignMeta, Exported, Source};
pub use prompts::{Launch, PromptRecord, RecordPrompt, Recorded, PROMPT_KIND};
pub use self_approval::{SelfApproved, Settlement};
pub use tree::Split;
use yrs::{Map as _, Text as _};

/// The item kind of a design.
pub const KIND: &str = "design";
/// The item kind of a span: the item a design's span is mirrored to, so edges can point at it.
pub const SPAN_KIND: &str = "design_span";
/// The item kind of an execution plan's step — what a span is staged into (D53.6).
pub const STEP_KIND: &str = step_kind!();
/// The item kind of an execution plan: what a step is contained by, and what a *Play* prompt is
/// started on. Defined beside [`STEP_KIND`], below the plans that are made of it.
pub const PLAN_KIND: &str = "exec_plan";
/// The namespace root designs live under: `designs/<repo>/`.
pub const ROOT: &str = "designs";
/// The longest slug prefix carried into a minted design uid.
const UID_SLUG_MAX: usize = 32;
/// The largest update a live-update message carries inline. A larger one is announced by its seq
/// alone, and a subscriber fetches it with `design.state` — the queue caps a payload at 64 KiB.
const INLINE_UPDATE_MAX: usize = 32 * 1024;
/// How long a live-update message is kept: a subscriber that was away longer re-reads the state.
const TOPIC_TTL_MS: i64 = 24 * 60 * 60 * 1000;
/// How many update rows a design holds before a write folds the older ones into its snapshot. Every
/// write rebuilds the document from its rows, so without a bound one editor sending an update per
/// keystroke made each write slower than the last, on the one writer thread every write waits on.
const COMPACT_AT: i64 = if cfg!(test) { 24 } else { 4096 };
/// How many of the newest rows an automatic compaction keeps: a version read that recently can still
/// be edited against, and an update that recent can still be undone.
const COMPACT_KEEP: i64 = if cfg!(test) { 8 } else { 1024 };

pub(crate) fn invalid(why: impl Into<String>) -> Error {
    TypeError::Validation(why.into()).into()
}

pub(crate) fn not_found(why: impl Into<String>) -> Error {
    TypeError::NotFound(why.into()).into()
}

/// Who a span names as the one to approve it (D53.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reviewer {
    /// The human.
    Operator,
    /// A Claude session.
    Claude,
}

impl Reviewer {
    /// The stored and printed name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Claude => "claude",
        }
    }

    /// The reviewer a name means.
    ///
    /// # Errors
    /// A name that is neither `operator` nor `claude`.
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "operator" => Ok(Self::Operator),
            "claude" => Ok(Self::Claude),
            other => Err(invalid(format!(
                "a span's reviewer is `operator` or `claude`, not `{other}`"
            ))),
        }
    }
}

/// Who is approving: the operator, or a Claude principal (its label is recorded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approver {
    /// The human.
    Operator,
    /// A Claude session, by its principal label.
    Claude(String),
}

impl Approver {
    fn label(&self) -> &str {
        match self {
            Self::Operator => "operator",
            Self::Claude(label) => label,
        }
    }

    /// The approver as the author of the anchors its approval writes: never held to a passage —
    /// an approval moves anchors, and writes no words.
    fn author(&self) -> Author {
        match self {
            Self::Operator => Author::operator(),
            Self::Claude(label) => Author::for_principal(label.clone(), None, false),
        }
    }
}

/// The state of a piece of design text (D53.5): `PROPOSED → APPROVED → STAGED → IMPLEMENTED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpanState {
    /// Not (or no longer) the words someone approved. New text, covered by no span, reads so too.
    Proposed,
    /// Approved by the reviewer the span names — the one state that is recorded.
    Approved,
    /// Approved, and staged into at least one plan step (a `stages` edge). Derived.
    Staged,
    /// Staged, and every staged step has at least one task, all `done`. Derived.
    Implemented,
}

impl SpanState {
    /// The printed name: `PROPOSED`, `APPROVED`, `STAGED`, `IMPLEMENTED`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "PROPOSED",
            Self::Approved => "APPROVED",
            Self::Staged => "STAGED",
            Self::Implemented => "IMPLEMENTED",
        }
    }
}

/// A version of a design: the updates through `seq`, and the Yjs state vector they make.
///
/// Its [`Version::token`] is what `jkb design cat` prints and what `jkb design edit --base` takes.
/// The state vector rides along so a token cannot be replayed against another design, and so an
/// editor can ask for exactly what it lacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The newest update the version includes; 0 for a design with none.
    pub seq: i64,
    /// The v1-encoded state vector at that seq.
    pub state_vector: Vec<u8>,
}

impl Version {
    /// `<seq>.<state vector, base64url>`.
    #[must_use]
    pub fn token(&self) -> String {
        format!(
            "{}.{}",
            self.seq,
            URL_SAFE_NO_PAD.encode(&self.state_vector)
        )
    }

    /// The version a token names.
    ///
    /// # Errors
    /// A token not of the shape [`Version::token`] writes.
    pub fn parse(token: &str) -> Result<Self> {
        let bad = || {
            invalid(format!(
                "`{token}` is not a design version token — use the one `jkb design cat` printed"
            ))
        };
        let (seq, sv) = token.split_once('.').ok_or_else(bad)?;
        let seq: i64 = seq.parse().map_err(|_| bad())?;
        if seq < 0 {
            return Err(bad());
        }
        let state_vector = URL_SAFE_NO_PAD.decode(sv).map_err(|_| bad())?;
        Ok(Self { seq, state_vector })
    }
}

/// A design, as the listing shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignRow {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Where it lives (`designs/<repo>`).
    pub namespace: Option<String>,
    /// Its newest update.
    pub seq: i64,
    /// Where its export is written, and the files it was made from (D55.5–6).
    pub meta: DesignMeta,
    /// The design it is nested under ([`tree`]), or `None` at the top level.
    pub parent: Option<String>,
    /// Retired ([`retire`]): left out of every listing but `list(.., true)`.
    pub retired: bool,
}

/// One piece of a span's text and the state it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanPiece {
    /// UTF-16 start in the current text.
    pub start: u32,
    /// UTF-16 end; equal to `start` for words removed since the approval.
    pub end: u32,
    /// The piece's state.
    pub state: SpanState,
    /// Words removed since the approval (zero width now): what the demotion took out.
    pub removed: bool,
    /// Words written inside the span since the approval: what the demotion put in. With `removed`,
    /// the provenance a demoted span keeps — its `state` is PROPOSED throughout (D53.5), so this is
    /// how a reader still tells the new words from the ones that were approved.
    pub added: bool,
    /// The piece's text.
    pub text: String,
}

/// A span with its derived state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanView {
    /// The span's uid (its item's).
    pub uid: String,
    /// Who approves it.
    pub reviewer: Reviewer,
    /// Whether the document still anchors it. A peer can delete the anchors; the item stays.
    pub anchored: bool,
    /// UTF-16 start in the current text.
    pub start: u32,
    /// UTF-16 end.
    pub end: u32,
    /// The span's text now.
    pub text: String,
    /// The span's state: its approved words' state, or PROPOSED when any of its words changed.
    pub state: SpanState,
    /// Approved once, and edited since: some of its words are no longer the approved ones.
    pub demoted: bool,
    /// Its text, piece by piece.
    pub pieces: Vec<SpanPiece>,
    /// Who approved it, if anyone.
    pub approved_by: Option<String>,
    /// When.
    pub approved_at: Option<String>,
    /// The plan steps it is staged into.
    pub steps: Vec<String>,
    /// Its pending changes, in text order ([`Change`]): what an edit did to its approved words
    /// that its reviewer has not yet approved or sent back. Empty for a span whose approval does
    /// not hold — that is reviewed whole.
    pub changes: Vec<Change>,
}

/// A proposed change to approved text (D53.5, "A change is the difference between the text and its
/// approved words"): the run of added and removed words between two approved words of one span,
/// derived from the span's attestation against the text — nothing about it is stored. Its handle is
/// its span and its first word's Yjs id ([`Change::word`]), read at a version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The span it changes.
    pub span: String,
    /// Its first word's Yjs id, `<client>.<clock>`: with `span`, its handle.
    pub word: String,
    /// UTF-16 start in the current text.
    pub start: u32,
    /// UTF-16 end: the end of its added words, or `start` for a removal alone.
    pub end: u32,
    /// The approved words it removes, in order (struck through where they were).
    pub removed: String,
    /// The words it adds.
    pub added: String,
    /// The other half, when one write moved these words: a removal here and an insertion there,
    /// settled together by either handle ([`MoveEnd`]).
    pub moved: Option<MoveEnd>,
}

impl Change {
    /// The change said by its words, never its span: `"old" → "new"`, `adding "new"` or
    /// `removing "old"`, each quote cut to 40 characters — how a refusal names it.
    #[must_use]
    pub fn words(&self) -> String {
        let cut = |s: &str| {
            let mut w: String = s.chars().take(40).collect();
            if w.len() < s.len() {
                w.push('…');
            }
            w
        };
        match (self.removed.is_empty(), self.added.is_empty()) {
            (false, false) => format!("{:?} → {:?}", cut(&self.removed), cut(&self.added)),
            (true, _) => format!("adding {:?}", cut(&self.added)),
            (false, true) => format!("removing {:?}", cut(&self.removed)),
        }
    }
}

/// The other half of a move ([`Change::moved`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveEnd {
    /// The span holding it — `None` for an insertion into text no span covers, which approving the
    /// move gives a span of its own.
    pub span: Option<String>,
    /// Its first word's id: the handle's word when it is a change of `span`.
    pub word: String,
    /// UTF-16 start in the current text.
    pub start: u32,
    /// UTF-16 end.
    pub end: u32,
}

/// What settling a change did ([`approve_change`], [`send_back`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled<T> {
    /// It was settled now.
    Now(T),
    /// It was settled already — approved, sent back, or edited until it is no change — so there is
    /// nothing to do. A handle that named a change once is answered so, never "not found".
    Already,
}

/// A design's text and spans at one version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignText {
    /// The design's uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The plain text.
    pub text: String,
    /// The version it was read at.
    pub version: Version,
    /// Its spans, in text order.
    pub spans: Vec<SpanView>,
    /// Its text no approval covers, in text order, each said to be new or edited since approved
    /// ([`Unapproved`]) — what every pending change that is not a change of approved words is.
    pub unapproved: Vec<Unapproved>,
    /// Changes approved by their own author under a `mark` policy, not yet approved by anyone else
    /// ([`self_approval::marks`]), oldest first.
    pub self_approved: Vec<SelfApproved>,
}

/// A passage no approval covers (D53.5): **new** text — written and never approved, whether a span
/// covers it or not — or a passage **edited since** its approval took it off its words, which reads
/// PROPOSED whole. Derived in one place ([`by_change::pending`]), so a screen that lists them asks
/// rather than deciding for itself which is which: only new text can be undone (removed).
#[derive(Debug, Clone, PartialEq, Eq)]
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
    pub span: Option<String>,
    /// New text's handle ([`new_text_handle`]), when no span covers it: what approving it, or
    /// pushing back on it, names. `None` for a passage a span covers.
    pub handle: Option<String>,
}

/// How much of a design's text is in each state: non-whitespace characters (UTF-16 units), so a
/// blank line between two spans weighs nothing. What the design list's review bar draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StateCounts {
    /// Uncovered text and every span that reads PROPOSED (demoted ones included).
    pub proposed: u64,
    /// Approved, not staged.
    pub approved: u64,
    /// Staged into a step whose tasks are not all done.
    pub staged: u64,
    /// Staged and built.
    pub implemented: u64,
}

impl DesignText {
    /// How much of the text is in each state, by the spans' pieces — the same reading the editor
    /// colours and the export keeps (a span reading PROPOSED counts whole as PROPOSED, and so do the
    /// added words of a pending change).
    #[must_use]
    pub fn state_counts(&self) -> StateCounts {
        state_counts_of(&self.text, &self.spans)
    }
}

/// How much of `text` is in each state, by `spans`' pieces: **the one counting rule**, behind
/// [`DesignText::state_counts`] and [`review_counts`].
fn state_counts_of(text: &str, spans: &[SpanView]) -> StateCounts {
    let units = |s: &str| -> u64 {
        s.chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| u64::try_from(c.len_utf16()).unwrap_or(0))
            .sum()
    };
    let mut covered: Vec<(u32, u32, SpanState)> = spans
        .iter()
        .filter(|s| s.anchored && s.state != SpanState::Proposed)
        .flat_map(|s| s.pieces.iter())
        .filter(|p| p.end > p.start && p.state != SpanState::Proposed)
        .map(|p| (p.start, p.end, p.state))
        .collect();
    covered.sort_unstable_by_key(|c| (c.0, c.1));
    let mut out = StateCounts::default();
    let mut at = 0;
    // Spans do not overlap; were they to, each unit is counted once.
    for (start, end, state) in covered {
        let start = start.max(at);
        if end <= start {
            continue;
        }
        let n = units(&slice(text, start, end));
        match state {
            SpanState::Approved => out.approved += n,
            SpanState::Staged => out.staged += n,
            SpanState::Implemented => out.implemented += n,
            SpanState::Proposed => {}
        }
        at = end;
    }
    out.proposed = units(text).saturating_sub(out.approved + out.staged + out.implemented);
    out
}

/// [`DesignText::state_counts`] for design `uid`, without the rest of [`read`]: one document load
/// and one span analysis, never the pending-change derivation or the self-approval marks, which the
/// counts do not read. What the design list's review bars cost per design (it once built the whole
/// [`read`] and ran 19-27 s over 128 designs, op log 2026-12-30).
///
/// # Errors
/// An unknown design, or a stored update that does not decode.
pub fn review_counts(conn: &crate::Conn<'_>, uid: &str) -> Result<StateCounts> {
    let id = design_id(conn, uid)?;
    let (doc, _) = load(conn, id)?;
    let spans = span_views(conn, id, &doc)?;
    Ok(state_counts_of(&doc.text(), &spans))
}

/// Per-thread counts of the costly steps of a design read, so a test can pin what a listing does
/// rather than time it.
#[cfg(test)]
pub(crate) mod cost {
    use std::cell::Cell;

    thread_local! {
        /// Documents loaded ([`super::load_into`]).
        pub(crate) static LOADS: Cell<usize> = const { Cell::new(0) };
        /// Pending-change derivations (`by_change::pending`).
        pub(crate) static PENDING: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn bump(counter: &'static std::thread::LocalKey<Cell<usize>>) {
        counter.with(|c| c.set(c.get() + 1));
    }

    /// Both counts now, and reset.
    pub(crate) fn take() -> (usize, usize) {
        (LOADS.with(|c| c.replace(0)), PENDING.with(|c| c.replace(0)))
    }
}

/// What a write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// The update's seq; `None` when the write changed nothing (an update already merged).
    pub seq: Option<i64>,
    /// The design's version after it.
    pub version: Version,
    /// Approved spans this write moved the anchors of off their approved words — no longer
    /// approved, and reviewed whole again. An edit to the words never demotes: it is a change.
    pub demoted: Vec<String>,
    /// The span a span write created.
    pub span: Option<String>,
    /// The changes this write made or altered, in text order ([`Change`]).
    pub changes: Vec<Change>,
    /// Spans this write left covering nothing, which are gone (anchors and item): one never
    /// approved, or whose approval no longer held, once its words are all moved or removed.
    pub gone: Vec<String>,
    /// Open tasks told, by a note, that the text their plan step stages has a proposed change: one
    /// under each step this write first marked changed since staged.
    pub noted: Vec<String>,
}

impl Written {
    /// A write that changed nothing, at `version`.
    fn nothing(version: Version) -> Self {
        Self {
            seq: None,
            version,
            demoted: Vec::new(),
            span: None,
            changes: Vec::new(),
            gone: Vec::new(),
            noted: Vec::new(),
        }
    }
}

/// What an edit does, by quote (D53.4). Quotes are matched in the base version, never the latest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// Replace the quote's text with `with` (empty: delete it).
    Replace {
        /// The quote.
        find: String,
        /// Which match, from 1, when it occurs more than once.
        occurrence: Option<usize>,
        /// Its replacement.
        with: String,
    },
    /// Insert `text` right after the quote.
    InsertAfter {
        /// The quote.
        find: String,
        /// Which match, from 1.
        occurrence: Option<usize>,
        /// What to insert.
        text: String,
    },
    /// Replace a span's whole text with `with`; the span then covers the new text.
    Span {
        /// The span's uid.
        span: String,
        /// Its new text (not empty: a span covers something).
        with: String,
    },
}

/// What a compaction did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Compacted {
    /// The snapshot now covers every update through this seq.
    pub through: i64,
    /// How many update rows it replaced.
    pub removed: usize,
}

/// The live-update topic for a design: `design/<uid>`, with the uid's `:` (not a topic character)
/// spelled `.`.
#[must_use]
pub fn topic(uid: &str) -> String {
    let safe: String = uid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '.'
            }
        })
        .collect();
    format!("design/{safe}")
}

/// A design's id by uid.
///
/// # Errors
/// [`TypeError::NotFound`] when no item has the uid, a validation error when it is not a design.
pub fn design_id(conn: &Connection, uid: &str) -> Result<ItemId> {
    let row: Option<(i64, String)> = conn
        .prepare_cached("SELECT id, kind FROM items WHERE uid = ?1")?
        .query_row([uid], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    match row {
        None => Err(not_found(format!("no design `{uid}`"))),
        Some((id, kind)) if kind == KIND => Ok(ItemId::new(id)),
        Some((_, kind)) => Err(invalid(format!("`{uid}` is a {kind}, not a design"))),
    }
}

pub(crate) fn mint(prefix: &str, title: &str) -> Result<String> {
    let slug: String = crate::dsl::slug(title).chars().take(UID_SLUG_MAX).collect();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut salt = [0u8; 3];
    getrandom::getrandom(&mut salt).map_err(|e| invalid(format!("no randomness: {e}")))?;
    let salt = u32::from_be_bytes([0, salt[0], salt[1], salt[2]]);
    Ok(if slug.is_empty() {
        format!("{prefix}:{nanos:x}{salt:06x}")
    } else {
        format!("{prefix}:{slug}-{nanos:x}{salt:06x}")
    })
}

/// Create a design titled `title` under `designs/<repo>`, its body `body`.
///
/// # Errors
/// An empty title or a repo that is not one namespace segment, or a database error.
pub fn create(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    title: &str,
    body: &str,
    author: &Author,
) -> Result<DesignRow> {
    let uid = mint(KIND, title.trim())?;
    create_as(conn, meta, &uid, repo, title, body, author)
}

/// [`create`] with the uid given rather than minted: the fixed uid of a repo's Open work design
/// ([`crate::plan::triage_step`]) goes through the same checks and writes as any other.
///
/// The creation is recorded as `author`'s (an authorship row at seq 0), so a design made for a task
/// is that task's to write ([`designs_of_task`]).
pub(crate) fn create_as(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    repo: &str,
    title: &str,
    body: &str,
    author: &Author,
) -> Result<DesignRow> {
    let title = title.trim();
    if title.is_empty() {
        return Err(invalid("a design needs a title"));
    }
    if repo.is_empty() || repo.contains('/') {
        return Err(invalid(format!(
            "`{repo}` is not a repo name: designs live under `{ROOT}/<repo>`"
        )));
    }
    let path = ns::normalize(&format!("{ROOT}/{repo}"))?;
    let uid = uid.to_owned();
    let id = item::upsert(
        conn,
        meta,
        &item::NewItem {
            uid: uid.clone(),
            kind: KIND.to_owned(),
            content: Some(title.to_owned()),
            content_hash: None,
            mime: None,
        },
    )?;
    let home = ns::ensure(conn, meta, &path)?;
    placement::place(conn, meta, id, home, PlacementRole::Primary, 0)?;
    ensure_topic(conn, meta, &uid)?;
    authorship::record(conn, meta, id, 0, author, None)?;
    let mut seq = 0;
    if !body.is_empty() {
        let doc = Crdt::new();
        let ((), update) = doc.change(|txn, text, _| {
            text.insert(txn, 0, body);
            Ok(())
        })?;
        if let Some(update) = update {
            seq = append_row(conn, meta, id, &uid, &update, author)?;
        }
    }
    Ok(DesignRow {
        uid,
        title: title.to_owned(),
        namespace: Some(path),
        seq,
        meta: DesignMeta::default(),
        parent: None,
        retired: false,
    })
}

/// Every live design, or those of one repo, by uid — or, with `retired`, every retired one instead.
///
/// **The one reader** `design.list`, `jkb design ls`, the Design tab's tree and `export --all` ask,
/// so a retired design leaves all of them by this one filter ([`retire`]).
///
/// # Errors
/// A database error.
pub fn list(conn: &Connection, repo: Option<&str>, retired: bool) -> Result<Vec<DesignRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.uid, COALESCE(i.content, '') FROM items i
          WHERE i.kind = ?1 AND (i.resolution IS ?2) = ?3 ORDER BY i.uid",
    )?;
    let rows = stmt
        .query_map(params![KIND, RETIRED.as_str(), retired], |r| {
            Ok((
                ItemId::new(r.get(0)?),
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let wanted = repo.map(|r| format!("{ROOT}/{r}"));
    let mut out = Vec::new();
    for (id, uid, title) in rows {
        let namespace = item::primary_namespace(conn, id)?;
        if let Some(w) = &wanted {
            let under = namespace
                .as_deref()
                .is_some_and(|n| n == w || n.starts_with(&format!("{w}/")));
            if !under {
                continue;
            }
        }
        out.push(DesignRow {
            seq: newest_seq(conn, id)?,
            meta: export::meta_of(conn, id)?,
            parent: parent_uid(conn, id)?,
            uid,
            title,
            namespace,
            retired,
        });
    }
    Ok(out)
}

/// One design, as the listing shows it.
///
/// # Errors
/// An unknown design, or metadata that does not read.
pub fn row(conn: &Connection, uid: &str) -> Result<DesignRow> {
    let id = design_id(conn, uid)?;
    Ok(DesignRow {
        uid: uid.to_owned(),
        title: item::get(conn, id)?
            .and_then(|m| m.content)
            .unwrap_or_default(),
        namespace: item::primary_namespace(conn, id)?,
        seq: newest_seq(conn, id)?,
        meta: export::meta_of(conn, id)?,
        parent: parent_uid(conn, id)?,
        retired: retired_item(conn, id)?,
    })
}

/// What design asks of the plans and tasks above it: which plan step a `stages` edge lands in and
/// whether its work is done (a span's Staged and Implemented), and which namespaces map their new
/// tasks into a design's steps (a retire's refusal). Work answers it.
pub trait SpanProgress: Sync {
    /// The design plan step `step` (uid `uid`) belongs to: its plan's container. `None` for a step
    /// no plan holds.
    ///
    /// # Errors
    /// A database error.
    fn design_of_step(
        &self,
        conn: &crate::Conn<'_>,
        step: ItemId,
        uid: &str,
    ) -> Result<Option<ItemId>>;

    /// Whether every task under plan step `step` is implemented.
    ///
    /// # Errors
    /// A database error.
    fn step_implemented(&self, conn: &crate::Conn<'_>, step: ItemId) -> Result<bool>;

    /// The namespaces that map their new tasks to a plan step anywhere under `design`, by path.
    ///
    /// # Errors
    /// A database error.
    fn namespaces_mapped_into(&self, conn: &crate::Conn<'_>, design: ItemId)
        -> Result<Vec<String>>;
}

/// The span-progress slot, which design declares and work fills. **Absent:** every approved span
/// reads Approved, and no namespace maps into a design. Safe: only work writes a `stages` edge to a
/// step or maps a namespace, and a database holding work's rows opens only with work.
pub static SPAN_PROGRESS: crate::extension::Slot<dyn SpanProgress> =
    crate::extension::Slot::new("span_progress");

/// The resolution a retired design carries. `abandoned` already says it, so retiring needs no new
/// column, value or migration, and `jkb undo` of a retire is an ordinary column restore.
pub(crate) const RETIRED: Resolution = Resolution::Abandoned;
/// The key [`item::set_owned_resolution`] asks a design's resolution to be written with: its field
/// is private to this module, so only [`retire`] and [`restore`] can make one (the generic
/// [`item::set_resolution`] refuses a design, by its [`crate::extension::KindSpec`]).
pub struct ResolutionKey(());

/// The kinds design owns: a design, never deleted and retired only through [`retire`] and
/// [`restore`]; and a plan step, whose tasks are listed where they are placed.
static KINDS: [crate::extension::KindSpec; 2] = [
    crate::extension::KindSpec {
        kind: KIND,
        removal: crate::extension::Removal::Refused(|uid| {
            format!(
                "refusing to delete {uid}: it is a design, and a design is never deleted — what \
                 `jkb undo` restores of a delete would not include its document, plans or \
                 threads. Retire it instead with `jkb design retire {uid}`, which hides it and \
                 keeps everything"
            )
        }),
        resolution: crate::extension::KindResolution::Owned {
            key: std::any::TypeId::of::<ResolutionKey>,
            refusal: |uid| {
                format!(
                    "`{uid}` is a design: whether it is retired is set only by `jkb design retire \
                     {uid}` and `jkb design restore {uid}`, never as a resolution"
                )
            },
        },
        children_listed_in_namespace: false,
        content_check: None,
    },
    crate::extension::KindSpec {
        kind: STEP_KIND,
        removal: crate::extension::Removal::Allowed,
        resolution: crate::extension::KindResolution::Free,
        children_listed_in_namespace: true,
        content_check: None,
    },
];

/// How many of the open tasks a refused retire names before it says how many more there are.
const OPEN_TASKS_NAMED: usize = 10;

/// Whether the design item `design` is retired.
pub(crate) fn retired_item(conn: &Connection, design: ItemId) -> Result<bool> {
    Ok(item::get_resolution(conn, design)? == Some(RETIRED))
}

/// Whether design `uid` is retired ([`retire`]).
///
/// # Errors
/// An unknown design, or a database error.
pub fn is_retired(conn: &Connection, uid: &str) -> Result<bool> {
    retired_item(conn, design_id(conn, uid)?)
}

/// Refuse to put a design under `design` while it is retired: one nested, created or split under a
/// retired design would list with a parent no listing shows. Asked where every child design's
/// position is chosen (`tree::child_position`).
pub(crate) fn refuse_retired_parent(conn: &Connection, design: ItemId) -> Result<()> {
    if retired_item(conn, design)? {
        let uid = item::get(conn, design)?.map(|m| m.uid).unwrap_or_default();
        return Err(invalid(format!(
            "design {uid} is retired — restore it first (`jkb design restore {uid}`)"
        )));
    }
    Ok(())
}

/// The tasks anywhere under `design` — under a plan's steps, a one-off, a subtask, or in a nested
/// design — that are not `done` or `cancelled`, by uid.
fn open_tasks_under(conn: &Connection, design: ItemId) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(concat!(
        "WITH RECURSIVE under(id) AS (
             SELECT child_item_id FROM containment WHERE parent_item_id = ?1
             UNION
             SELECT c.child_item_id FROM containment c JOIN under u ON c.parent_item_id = u.id
         )
         SELECT i.uid FROM under u JOIN items i ON i.id = u.id
          WHERE i.kind = 'task' AND (i.status IS NULL OR i.status NOT IN ",
        jkb_types::sql_terminal_list!(),
        ") ORDER BY i.uid",
    ))?;
    let uids = stmt
        .query_map([design.get()], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(uids)
}

/// Whether `uid` is a repo's Open work design ([`crate::plan::triage_design_uid`]).
fn is_triage_design_uid(uid: &str) -> bool {
    uid.strip_prefix("design:open-work@")
        .is_some_and(|repo| !repo.is_empty())
}

/// Retire design `uid` and every design nested under it, in this one transaction, so one `jkb undo`
/// brings the whole tree back. A retired design leaves [`list`] (and so `jkb design ls`, the Design
/// tab's tree and `export --all`); nothing else moves — its text, spans, approvals, plans, steps,
/// threads, prompts, doc target and sources stay keyed to an item that still exists, and `jkb
/// design cat` still reads it. A design is retired, never deleted ([`item::remove`] refuses one).
///
/// Refused while any task under the tree is not `done` or `cancelled`: hiding a design would hide
/// the work still going on under it. The refusal names those tasks. Refused too while a namespace
/// maps its new tasks to a step of the tree ([`crate::plan::map_namespace`]): the next capture there would
/// be filed in a plan no listing shows. The refusal names each namespace and how to clear it.
///
/// # Errors
/// An unknown design, one already retired, a tree holding a repo's Open work design, an open task
/// under the tree, a namespace mapped to a step of the tree, or a database error.
pub fn retire(conn: &Connection, meta: &WriteMeta, uid: &str) -> Result<Vec<DesignRow>> {
    let id = design_id(conn, uid)?;
    if retired_item(conn, id)? {
        return Err(invalid(format!("design {uid} is already retired")));
    }
    let mut tree = vec![(id, uid.to_owned())];
    tree.extend(tree::descendants(conn, id)?);
    if let Some((_, open_work)) = tree.iter().find(|(_, u)| is_triage_design_uid(u)) {
        return Err(invalid(format!(
            "design {open_work} is a repo's Open work, where new tasks with no plan are filed: it \
             is never retired (the next capture would go under a design no listing shows)"
        )));
    }
    let open = open_tasks_under(conn, id)?;
    if !open.is_empty() {
        let named = open
            .iter()
            .take(OPEN_TASKS_NAMED)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let more = open.len().saturating_sub(OPEN_TASKS_NAMED);
        let more = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        return Err(invalid(format!(
            "design {uid} has {} task(s) under it that are not done or cancelled: {named}{more} — \
             finish or cancel them first",
            open.len()
        )));
    }
    let mapped = match meta.registry().get(&SPAN_PROGRESS) {
        Some(progress) => progress.namespaces_mapped_into(&crate::Conn::of(conn, meta), id)?,
        None => Vec::new(),
    };
    if !mapped.is_empty() {
        let clear = mapped
            .iter()
            .map(|path| format!("`jkb ns step {path} --clear`"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(invalid(format!(
            "design {uid} has a sprint that namespace(s) {} map their new tasks to: retired, the \
             next capture there would be filed in a milestone no listing shows — clear or remap \
             each first ({clear})",
            mapped.join(", ")
        )));
    }
    let mut out = Vec::with_capacity(tree.len());
    for (design, design_uid) in tree {
        // A child retired on its own before stays as it is: one more write would make undoing this
        // retire bring it back too.
        if !retired_item(conn, design)? {
            item::set_owned_resolution(conn, meta, design, RETIRED, ResolutionKey(()))?;
        }
        out.push(row(conn, &design_uid)?);
    }
    Ok(out)
}

/// Restore retired design `uid` and make its whole tree live: every retired design nested under it
/// is restored too, a child retired on its own before the parent included. (`jkb undo` of a retire
/// is narrower: it restores only what that retire wrote.) Refused under a retired parent: the parent
/// is restored first, or the design would list under a parent no listing shows.
///
/// # Errors
/// An unknown design, one that is not retired, a retired parent, or a database error.
pub fn restore(conn: &Connection, meta: &WriteMeta, uid: &str) -> Result<Vec<DesignRow>> {
    let id = design_id(conn, uid)?;
    if !retired_item(conn, id)? {
        return Err(invalid(format!("design {uid} is not retired")));
    }
    if let Some(parent) = tree::parent_of(conn, id)? {
        if retired_item(conn, parent)? {
            let p = item::get(conn, parent)?.map(|m| m.uid).unwrap_or_default();
            return Err(invalid(format!(
                "design {uid} is nested under {p}, which is retired too — restore {p} first (`jkb \
                 design restore {p}`), which restores {uid} with it"
            )));
        }
    }
    let mut tree = vec![(id, uid.to_owned())];
    tree.extend(tree::descendants(conn, id)?);
    let mut out = Vec::with_capacity(tree.len());
    for (design, design_uid) in tree {
        if retired_item(conn, design)? {
            item::set_owned_resolution(
                conn,
                meta,
                design,
                Resolution::Unresolved,
                ResolutionKey(()),
            )?;
        }
        out.push(row(conn, &design_uid)?);
    }
    Ok(out)
}

/// The uid of the design `design` is nested under, if any.
fn parent_uid(conn: &Connection, design: ItemId) -> Result<Option<String>> {
    match tree::parent_of(conn, design)? {
        Some(p) => Ok(item::get(conn, p)?.map(|m| m.uid)),
        None => Ok(None),
    }
}

/// The newest seq a design holds, counting its compaction.
fn newest_seq(conn: &Connection, design: ItemId) -> Result<i64> {
    let updates: Option<i64> = conn
        .prepare_cached("SELECT MAX(seq) FROM design_updates WHERE design_id = ?1")?
        .query_row([design.get()], |r| r.get(0))?;
    let snapshot = snapshot_row(conn, design)?.map_or(0, |(seq, _)| seq);
    Ok(updates.unwrap_or(0).max(snapshot))
}

fn snapshot_row(conn: &Connection, design: ItemId) -> Result<Option<(i64, Vec<u8>)>> {
    Ok(conn
        .prepare_cached("SELECT seq, state_v1 FROM design_snapshots WHERE design_id = ?1")?
        .query_row([design.get()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

/// Merge into `doc` the design's snapshot and its updates through `through` (all of them for
/// `None`), and answer the seq it reached.
fn load_into(conn: &Connection, design: ItemId, through: Option<i64>, doc: &Crdt) -> Result<i64> {
    #[cfg(test)]
    cost::bump(&cost::LOADS);
    let mut seq = 0;
    if let Some((snap_seq, state)) = snapshot_row(conn, design)? {
        if through.is_some_and(|t| t < snap_seq) {
            return Err(invalid(format!(
                "that version (seq {}) predates the design's last compaction (seq {snap_seq}), so \
                 the text it read can no longer be rebuilt — re-read with `jkb design cat` and \
                 retry against the new version",
                through.unwrap_or_default()
            )));
        }
        doc.apply(&state)?;
        seq = snap_seq;
    }
    let mut stmt = conn.prepare_cached(
        "SELECT seq, update_v1 FROM design_updates
          WHERE design_id = ?1 AND seq > ?2 AND seq <= ?3 ORDER BY seq",
    )?;
    let mut rows = stmt.query(params![design.get(), seq, through.unwrap_or(i64::MAX)])?;
    while let Some(row) = rows.next()? {
        let bytes: Vec<u8> = row.get(1)?;
        doc.apply(&bytes)?;
        seq = row.get(0)?;
    }
    Ok(seq)
}

/// The design's document now, and its version.
pub(crate) fn load(conn: &Connection, design: ItemId) -> Result<(Crdt, Version)> {
    let doc = Crdt::new();
    let seq = load_into(conn, design, None, &doc)?;
    let version = Version {
        seq,
        state_vector: doc.state_vector(),
    };
    Ok((doc, version))
}

/// The document at `base`, written into as a client the current document has never seen.
fn load_base(conn: &Connection, design: ItemId, base: &Version, now: &Crdt) -> Result<Crdt> {
    let doc = Crdt::writer_for(&now.state_vector())?;
    let reached = load_into(conn, design, Some(base.seq), &doc)?;
    let same = |a: &[u8], b: &[u8]| -> Result<bool> {
        use yrs::updates::decoder::Decode as _;
        let read = |v: &[u8]| {
            yrs::StateVector::decode_v1(v).map_err(|_| invalid("unreadable state vector"))
        };
        Ok(read(a)? == read(b)?)
    };
    if reached != base.seq || !same(&doc.state_vector(), &base.state_vector)? {
        return Err(invalid(format!(
            "version `{}` is not a version of this design — use the token `jkb design cat` printed \
             for it",
            base.token()
        )));
    }
    Ok(doc)
}

/// Insert one update row, record who wrote it ([`authorship::record`]), and announce it on the
/// design's topic. The one writer of `design_updates`: [`append_row`] logs it, [`revert_update`]
/// does not (the `undo` marker is its record).
fn store_row(
    conn: &Connection,
    meta: &WriteMeta,
    design: ItemId,
    uid: &str,
    update: &[u8],
    wrote: Wrote<'_>,
) -> Result<(i64, i64)> {
    let seq = newest_seq(conn, design)? + 1;
    let rowid: i64 = conn
        .prepare_cached(
            "INSERT INTO design_updates (design_id, seq, update_v1, actor, txn_id)
             VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
        )?
        .query_row(
            params![design.get(), seq, update, meta.actor, meta.txn_id],
            |r| r.get(0),
        )?;
    match wrote {
        Wrote::By(author) => authorship::record(conn, meta, design, seq, author, Some(update))?,
        Wrote::Carried { from, pairs } => {
            authorship::record_carried(conn, meta, design, seq, from, pairs)?;
        }
    }
    publish(conn, meta, uid, seq, update)?;
    Ok((rowid, seq))
}

/// Who a stored update's words are recorded as written by ([`store_row`]).
#[derive(Clone, Copy)]
enum Wrote<'a> {
    /// The author of the write.
    By(&'a Author),
    /// Words moved from design `from` by a [`tree::split`]: each new id in `pairs` keeps the
    /// authorship (principal and task) of the old id it carries, so a split re-attributes nothing.
    Carried {
        from: ItemId,
        pairs: &'a [(yrs::ID, yrs::ID)],
    },
}

/// Store `update` — words moved from design `from`, each new id carrying an old one's authorship
/// (`pairs`, old then new) — as the design's next row, logged so `jkb undo` reverts it.
fn append_row_carried(
    conn: &Connection,
    meta: &WriteMeta,
    (design, uid): (ItemId, &str),
    update: &[u8],
    from: ItemId,
    pairs: &[(yrs::ID, yrs::ID)],
) -> Result<i64> {
    append_row_wrote(
        conn,
        meta,
        (design, uid),
        update,
        false,
        Wrote::Carried { from, pairs },
    )
}

/// Store `update` as the design's next row, logged so `jkb undo` reverts it. Answers its seq.
fn append_row(
    conn: &Connection,
    meta: &WriteMeta,
    design: ItemId,
    uid: &str,
    update: &[u8],
    author: &Author,
) -> Result<i64> {
    append_row_as(conn, meta, design, uid, update, false, author)
}

/// [`append_row`], marking the row as a [`tree::split`]'s when `split`, which [`unrevertable`]
/// refuses by name.
fn append_row_as(
    conn: &Connection,
    meta: &WriteMeta,
    design: ItemId,
    uid: &str,
    update: &[u8],
    split: bool,
    author: &Author,
) -> Result<i64> {
    append_row_wrote(conn, meta, (design, uid), update, split, Wrote::By(author))
}

/// [`append_row_as`], with who wrote it as [`store_row`] records it.
fn append_row_wrote(
    conn: &Connection,
    meta: &WriteMeta,
    (design, uid): (ItemId, &str),
    update: &[u8],
    split: bool,
    wrote: Wrote<'_>,
) -> Result<i64> {
    let (rowid, seq) = store_row(conn, meta, design, uid, update, wrote)?;
    let mut after = json!({ "design": uid, "seq": seq, "bytes": update.len() });
    if split {
        after["split"] = json!(true);
    }
    changelog::upsert(
        conn,
        meta,
        DESIGN_UPDATES,
        &rowid.to_string(),
        None,
        Some(&after),
    )?;
    compact_if_due(conn, meta, design)?;
    Ok(seq)
}

/// Make sure the design's live-update topic exists, and answer its name. Every design has one from
/// its creation, so a subscriber can join it before the first update (`mq.group_create` refuses a
/// topic that does not exist); [`publish`] calls it too, for a design made before that was so.
fn ensure_topic(conn: &Connection, meta: &WriteMeta, uid: &str) -> Result<String> {
    let name = topic(uid);
    let spec = TopicSpec {
        default_ttl_ms: Some(TOPIC_TTL_MS),
        ..TopicSpec::default()
    };
    match mq::topic_create(conn, meta, &name, &spec, mq::now_ms()) {
        Ok(_) | Err(Error::Queue(QueueError::TopicConflict(_))) => Ok(name),
        Err(e) => Err(e),
    }
}

/// Announce an update on `design/<uid>`: subscribers merge it (updates are idempotent and
/// commutative, so at-least-once is enough). Best effort by design — the table is the truth, and a
/// full or oversized queue costs a subscriber a re-read, never the write.
fn publish(conn: &Connection, meta: &WriteMeta, uid: &str, seq: i64, update: &[u8]) -> Result<()> {
    let inline = (update.len() <= INLINE_UPDATE_MAX).then(|| STANDARD.encode(update));
    announce(
        conn,
        meta,
        uid,
        "update",
        json!({ "design": uid, "seq": seq, "update": inline }),
    )
}

/// Put a `kind` message on `design/<uid>` — an `update`, or a `prompt` recorded (D53.6) — best
/// effort, as [`publish`] says: a full or oversized queue costs a subscriber a re-read, never the
/// write.
fn announce(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    kind: &str,
    payload: Value,
) -> Result<()> {
    let name = ensure_topic(conn, meta, uid)?;
    let now = mq::now_ms();
    let sent = mq::send(
        conn,
        meta,
        &name,
        &Draft {
            key: uid.to_owned(),
            kind: kind.to_owned(),
            payload,
            ttl_ms: None,
            producer: "design".to_owned(),
        },
        now,
    );
    match sent {
        Ok(_) | Err(Error::Queue(QueueError::QueueFull { .. } | QueueError::TooLarge { .. })) => {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// The design's text and spans now.
///
/// # Errors
/// An unknown design, or a stored update that does not decode.
pub fn read(conn: &crate::Conn<'_>, uid: &str) -> Result<DesignText> {
    let id = design_id(conn, uid)?;
    let title = item::get(conn, id)?
        .and_then(|m| m.content)
        .unwrap_or_default();
    let (doc, version) = load(conn, id)?;
    let spans = span_views(conn, id, &doc)?;
    let text = doc.text();
    let pending = by_change::pending(conn, id, (&doc, &doc))?;
    let mut unapproved: Vec<Unapproved> = pending
        .proposed
        .into_iter()
        .map(|(span, (start, end), edited)| Unapproved {
            start,
            end,
            text: slice(&text, start, end),
            edited,
            span: Some(span),
            handle: None,
        })
        .chain(pending.runs.into_iter().map(|(start, end)| {
            Unapproved {
                start,
                end,
                text: slice(&text, start, end),
                edited: false,
                span: None,
                handle: doc
                    .ids(start, start + 1)
                    .first()
                    .map(|id| new_text_handle(&crdt::word_of(id))),
            }
        }))
        .collect();
    unapproved.sort_by_key(|u| (u.start, u.end));
    Ok(DesignText {
        uid: uid.to_owned(),
        title,
        text,
        version,
        spans,
        unapproved,
        self_approved: self_approval::marks(conn, id)?,
    })
}

/// The text with each anchored span marked: `⟦<span> STATE⟧ … ⟦/<span>⟧`. Uncovered text is
/// PROPOSED and carries no marker. Inside a span, each pending change is marked where it is (D53.5):
/// its added words as `⟦+⟧…⟦/+⟧` and its removed words, which the text no longer has, as
/// `⟦-"…"⟧` (quoted as a Rust string literal) — so a quote for `jkb design edit` is the text with
/// every marker taken out, the removed words with them.
#[must_use]
pub fn render(design: &DesignText) -> String {
    let text = &design.text;
    let mut out = String::with_capacity(text.len() + design.spans.len() * 48);
    let mut at = 0usize;
    // Spans come in text order (two at one offset in the order their words were). A span starting
    // before the last one ended — overlapping, which no write makes — is drawn from where that one
    // ended, so no text is written twice.
    for s in design.spans.iter().filter(|s| s.anchored) {
        let start = crdt::utf16_to_byte(text, s.start).max(at);
        let end = crdt::utf16_to_byte(text, s.end).max(start);
        out.push_str(&text[at..start]);
        let _ = write!(out, "⟦{} {}⟧", s.uid, s.state.as_str());
        if s.changes.is_empty() || start != crdt::utf16_to_byte(text, s.start) {
            out.push_str(&text[start..end]);
        } else {
            let mut from = start;
            for p in &s.pieces {
                let (a, b) = (
                    crdt::utf16_to_byte(text, p.start).max(from),
                    crdt::utf16_to_byte(text, p.end),
                );
                out.push_str(&text[from..a]);
                if p.removed {
                    let _ = write!(out, "⟦-{:?}⟧", p.text);
                } else if p.added && b > a {
                    let _ = write!(out, "⟦+⟧{}⟦/+⟧", &text[a..b]);
                } else {
                    out.push_str(&text[a..b.max(a)]);
                }
                from = b.max(a);
            }
            out.push_str(&text[from..end.max(from)]);
        }
        let _ = write!(out, "⟦/{}⟧", s.uid);
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

/// Everything a peer at state vector `since` lacks (the whole document for `None`), and the
/// version it brings that peer to.
///
/// # Errors
/// An unknown design or an unreadable state vector.
pub fn state(conn: &Connection, uid: &str, since: Option<&[u8]>) -> Result<(Vec<u8>, Version)> {
    let id = design_id(conn, uid)?;
    let (doc, version) = load(conn, id)?;
    let update = match since {
        Some(sv) => doc.encode_since(sv)?,
        None => doc.encode_state(),
    };
    Ok((update, version))
}

/// Merge an editor's update (`design.apply`): validated against the document, stored, announced.
///
/// What is stored and announced is the change the update made here ([`Crdt::merge`]), never the
/// bytes as sent: a peer's update may carry what the design already has, and `jkb undo` reverts the
/// stored row. An update may also rewrite span anchors (the `spans` map is the document's); one that
/// would make two spans overlap is refused, as [`add_span`] refuses one, and one that moves an
/// approved span's anchors off its words demotes it ([`Crdt::pieces`]). Text it writes inside
/// approved text is a pending change ([`Change`]), settled as an edit's is ([`commit`]).
///
/// **A held author is held to its task's passage** ([`authorship::hold_targeted`]): every word of
/// the text the update deletes must be its task's; what it inserts may go anywhere in the task's
/// design.
///
/// # Errors
/// Bytes that are not a Yjs v1 update, one that builds on changes this design does not have, one
/// that makes two spans overlap, or — for a held author — another design than its task's, or a
/// deletion of words that are not its task's.
pub fn apply(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    update: &[u8],
    author: &Author,
) -> Result<Written> {
    let id = design_id(conn, uid)?;
    authorship::hold_design(&crate::Conn::of(conn, meta), id, author)?;
    let (doc, version) = load(conn, id)?;
    let before = before_write(&crate::Conn::of(conn, meta), id, &doc)?;
    // The body's characters before the merge: what of the update's delete set is text, rather than
    // a span anchor or a thread entry it overwrote.
    let held_text = author
        .held_to()
        .map(|_| {
            let text = doc.text();
            let len = crdt::utf16_len(&text)?;
            Ok::<_, Error>((text, doc.ids(0, len)))
        })
        .transpose()?;
    let delta = doc.merge(update)?;
    if doc.has_missing() {
        return Err(invalid(
            "the update builds on changes this design does not have — send the updates it \
             depends on first (or re-sync with `design.state`)",
        ));
    }
    let Some(delta) = delta else {
        return Ok(Written::nothing(version));
    };
    if let Some((text, body)) = held_text {
        use yrs::updates::decoder::Decode as _;
        let decoded = yrs::Update::decode_v1(&delta)
            .map_err(|e| invalid(format!("not a Yjs v1 update: {e}")))?;
        let removed: Vec<yrs::ID> = body
            .iter()
            .filter(|i| decoded.delete_set().contains(i))
            .copied()
            .collect();
        let (read, _) = load(conn, id)?;
        authorship::hold_targeted(
            &crate::Conn::of(conn, meta),
            id,
            author,
            (&read, &text),
            &removed,
        )?;
    }
    commit(
        conn,
        meta,
        (id, uid),
        &doc,
        &before,
        delta,
        (Write::Edit(None), author),
    )
}

/// What a write is checked against afterwards ([`commit`]): the span pairs that already overlapped,
/// the spans whose approval held, the steps already changed since staged, and the pending changes.
struct Before {
    overlaps: BTreeSet<(String, String)>,
    held: Vec<String>,
    marked: BTreeSet<String>,
    changes: BTreeSet<String>,
}

impl Before {
    /// A write checked against nothing: every overlap, demotion, change and mark it finds is new.
    fn none() -> Self {
        Self {
            overlaps: BTreeSet::new(),
            held: Vec::new(),
            marked: BTreeSet::new(),
            changes: BTreeSet::new(),
        }
    }
}

/// The pairs of a design's spans whose ranges overlap in `doc`, each pair in uid order.
///
/// A span with no width — an approved span whose words are all removed, pending — sits at one
/// point, where its removed words are: it overlaps a span whose range holds that point strictly
/// inside, so no span is made (or approved) over a pending removal, and nothing else.
fn overlaps(doc: &Crdt, items: &[SpanItem]) -> BTreeSet<(String, String)> {
    let ranges: Vec<(&str, u32, u32)> = items
        .iter()
        .filter_map(|s| doc.range(&s.uid).map(|(a, b)| (s.uid.as_str(), a, b)))
        .collect();
    let crosses = |(s, e): (u32, u32), (os, oe): (u32, u32)| match (s < e, os < oe) {
        (true, true) => s < oe && os < e,
        (false, true) => os < s && s < oe,
        (true, false) => s < os && os < e,
        (false, false) => false,
    };
    let mut out = BTreeSet::new();
    for (i, (u, s, e)) in ranges.iter().enumerate() {
        for (v, os, oe) in &ranges[i + 1..] {
            if crosses((*s, *e), (*os, *oe)) {
                let (a, b) = if u < v { (u, v) } else { (v, u) };
                out.insert(((*a).to_owned(), (*b).to_owned()));
            }
        }
    }
    out
}

/// Refuse a document in which two spans overlap that did not in `before`. Every writer of a row
/// that can move an anchor asks it: [`commit`] for the edits and merges, [`revert_update`] for an
/// undo — which once skipped it, so undoing an anchor-shrinking update laid a span back over a
/// neighbour added since.
fn refuse_new_overlaps(
    doc: &Crdt,
    items: &[SpanItem],
    before: &BTreeSet<(String, String)>,
) -> Result<()> {
    match overlaps(doc, items).difference(before).next() {
        Some((a, b)) => Err(invalid(format!(
            "span {a} would overlap span {b}: each piece of a design is in exactly one state, so \
             spans do not overlap"
        ))),
        None => Ok(()),
    }
}

/// What [`commit`] compares a write against, read from the document before it. Only spans with an
/// approval are diffed — the costly part — so a design with none approved pays for none.
fn before_write(conn: &crate::Conn<'_>, design: ItemId, doc: &Crdt) -> Result<Before> {
    let items = span_items(conn, design)?;
    let mut before = Before {
        overlaps: overlaps(doc, &items),
        ..Before::none()
    };
    if items.iter().any(SpanItem::has_approval) {
        let text = doc.text();
        for span in items.iter().filter(|s| s.has_approval()) {
            let (view, _) = view_full(conn, span, doc, &text)?;
            if view.state != SpanState::Proposed {
                before.held.push(span.uid.clone());
                if !view.changes.is_empty() {
                    before.marked.extend(view.steps.iter().cloned());
                }
                before.changes.extend(view.changes.iter().map(change_key));
            }
        }
    }
    Ok(before)
}

/// What tells a change apart for [`Written::changes`]: its span, first word and text — a change
/// this write left as it was is not listed again.
fn change_key(c: &Change) -> String {
    format!("{}|{}|{:?}|{:?}", c.span, c.word, c.removed, c.added)
}

/// How a write reached [`commit`].
enum Write {
    /// An edit, a peer's update or a span made (`Some(uid)`): the row is logged, so `jkb undo`
    /// reverts it.
    Edit(Option<String>),
    /// A [`tree::split`]'s removal of its sections: logged, and marked so `jkb undo` refuses it.
    Split,
}

/// Store a write that merged `update` into `doc`, and answer it.
///
/// In the same row, before it is stored, the write's anchors are settled ([`settle_anchors`]): an
/// approved span is widened over the text the write put in place of its first or last words (the
/// edge rule), and a span the write left covering nothing, with no pending removal of approved
/// words, is gone — its anchors here, its item after.
///
/// **Spans do not overlap**, however the write reached the document: a pair overlapping now that
/// did not before refuses the write (the transaction rolls back, row and announcement with it),
/// through [`refuse_new_overlaps`] — which [`revert_update`] asks too, for `jkb undo`.
///
/// **A change inside staged text reaches the plan** (D53.5): each step this write first marked
/// changed since staged has its open tasks told ([`note_changed_steps`]).
fn commit(
    conn: &Connection,
    meta: &WriteMeta,
    (id, uid): (ItemId, &str),
    doc: &Crdt,
    before: &Before,
    update: Vec<u8>,
    (how, author): (Write, &Author),
) -> Result<Written> {
    let items = span_items(conn, id)?;
    let inserted = insertions(&update)?;
    let (anchors, gone) =
        settle_anchors(&crate::Conn::of(conn, meta), doc, &items, &inserted, true)?;
    let stored = match anchors {
        Some(a) => merge_updates(&update, &a)?,
        None => update,
    };
    let (seq, span) = match how {
        Write::Edit(span) => (append_row(conn, meta, id, uid, &stored, author)?, span),
        Write::Split => (
            append_row_as(conn, meta, id, uid, &stored, true, author)?,
            None,
        ),
    };
    for g in &gone {
        item::remove(conn, meta, g.id, true)?;
    }
    let items = span_items(conn, id)?;
    refuse_new_overlaps(doc, &items, &before.overlaps)?;
    let analysed = analyse_items(&crate::Conn::of(conn, meta), id, doc, items)?;
    let demoted = analysed
        .iter()
        .filter(|a| before.held.contains(&a.item.uid) && a.view.state == SpanState::Proposed)
        .map(|a| a.item.uid.clone())
        .collect();
    let changes: Vec<Change> = analysed
        .iter()
        .flat_map(|a| a.view.changes.iter())
        .filter(|c| !before.changes.contains(&change_key(c)))
        .cloned()
        .collect();
    let noted = note_changed_steps(conn, meta, uid, &before.marked, &analysed)?;
    Ok(Written {
        seq: Some(seq),
        version: Version {
            seq: newest_seq(conn, id)?,
            state_vector: doc.state_vector(),
        },
        demoted,
        span,
        changes,
        gone: gone.into_iter().map(|g| g.uid.clone()).collect(),
        noted,
    })
}

/// The ids an update inserts.
fn insertions(update: &[u8]) -> Result<yrs::IdSet> {
    use yrs::updates::decoder::Decode as _;
    let update =
        yrs::Update::decode_v1(update).map_err(|e| invalid(format!("not a Yjs v1 update: {e}")))?;
    Ok(update.insertions(true))
}

/// Two updates as one, so a write and the anchors it settles are one row — undone together.
fn merge_updates(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    yrs::merge_updates_v1([a, b]).map_err(|e| invalid(format!("cannot merge the updates: {e}")))
}

/// Settle the anchors of a write that `inserted` these ids into `doc`, as one more update applied
/// to `doc` (`None` when nothing moves), and answer the spans that are gone.
///
/// - **The edge rule** ([`Crdt::widened`]): an approved span whose first or last words the write
///   replaced is widened over the replacement, which a Yjs insertion lands just outside its
///   anchors. Never over another span's text.
/// - **A span that covers nothing is gone** (with `clear`): one anchored over no character and with
///   no pending removal of approved words — never approved, or its approval no longer held — loses
///   its anchors here and its item in [`commit`], so a passage moved or deleted away leaves no
///   empty span. An approved span emptied stays, at no width, as its own pending removal.
///
/// [`revert_update`] asks it without `clear`: `jkb undo` widens (the words it puts back are new
/// characters, and must land inside the span they were taken from for the one rule to read them
/// back as approved) but removes no item — its row is unlogged, and an item it removed would sit in
/// the undo's own transaction for the next bare `jkb undo` to take back.
fn settle_anchors<'a>(
    conn: &crate::Conn<'_>,
    doc: &Crdt,
    items: &'a [SpanItem],
    inserted: &yrs::IdSet,
    clear: bool,
) -> Result<(Option<Vec<u8>>, Vec<&'a SpanItem>)> {
    let text = doc.text();
    // What each span holds as the widenings are chosen: its range, widened once one is chosen. A
    // run of inserted text goes to one span only — two spans emptied side by side both reach for
    // the replacement written in their place (review round 1).
    let mut held: Vec<(&str, u32, u32)> = items
        .iter()
        .filter_map(|s| doc.range(&s.uid).map(|(a, b)| (s.uid.as_str(), a, b)))
        .collect();
    // Each span's reach: `(span, start widened to, end widened to)`, and the spans that cover
    // nothing with nothing pending.
    let mut reach: Vec<(&str, u32, u32)> = Vec::new();
    let mut empty: Vec<&SpanItem> = Vec::new();
    for span in items {
        let Some((s, e)) = doc.range(&span.uid) else {
            continue;
        };
        let (view, raw) = view_full(conn, span, doc, &text)?;
        if view.state != SpanState::Proposed && !inserted.is_empty() {
            if let Some(attested) = span.attested() {
                if let Some((a, b)) = doc.widened(&span.uid, &attested, inserted)? {
                    reach.push((&span.uid, a.min(s), b.max(e)));
                }
            }
        }
        if s >= e && raw.is_empty() {
            empty.push(span);
        }
    }
    // Text before a span's first removed word is claimed first, then text after a last one: an
    // undo puts a span's first words back just before their tombstones, which is also just after
    // an emptied neighbour's — the words are the span's whose edge they were taken from.
    for start_edge in [true, false] {
        let mut wants: Vec<(&str, u32, u32)> = Vec::new();
        for (uid, a, b) in &reach {
            let Some((_, s, e)) = held.iter().find(|(u, _, _)| u == uid) else {
                continue;
            };
            let (x, y) = if start_edge { (*a, *s) } else { (*e, *b) };
            if x < y {
                wants.push((uid, x, y));
            }
        }
        for (uid, x, y) in wants {
            let Some(h) = held.iter().position(|(u, _, _)| *u == uid) else {
                continue;
            };
            let (_, s, e) = held[h];
            if x >= y {
                continue;
            }
            let (ns, ne) = if start_edge { (x, e) } else { (s, y) };
            let clear_of_others = held.iter().all(|(u, os, oe)| {
                *u == uid
                    || if os < oe {
                        *oe <= x || *os >= y
                    } else {
                        // Another span at a point — an emptied neighbour, its removed words
                        // there: never strictly inside the range the span would cover.
                        *os <= ns || *os >= ne
                    }
            });
            if clear_of_others {
                held[h] = (uid, ns, ne);
            }
        }
    }
    let mut widen: Vec<(&str, Option<u32>, Option<u32>)> = Vec::new();
    for span in items {
        let (Some((s, e)), Some((_, hs, he))) = (
            doc.range(&span.uid),
            held.iter().find(|(u, _, _)| *u == span.uid),
        ) else {
            continue;
        };
        if (*hs, *he) != (s, e) {
            widen.push((
                &span.uid,
                (*hs != s).then_some(*hs),
                (*he != e).then_some(*he),
            ));
        }
    }
    let gone: Vec<&SpanItem> = if clear {
        empty
            .into_iter()
            .filter(|span| {
                held.iter()
                    .find(|(u, _, _)| *u == span.uid)
                    .is_some_and(|(_, hs, he)| hs >= he)
            })
            .collect()
    } else {
        Vec::new()
    };
    if widen.is_empty() && gone.is_empty() {
        return Ok((None, gone));
    }
    let ((), update) = doc.change(|txn, body, anchors| {
        for (uid, a, b) in &widen {
            Crdt::set_edges(txn, body, anchors, uid, *a, *b)?;
        }
        for span in &gone {
            anchors.remove(txn, &span.uid);
        }
        Ok(())
    })?;
    Ok((update, gone))
}

/// What one stored update row did: the characters it inserted and the ones it deleted.
struct RowEffect {
    inserted: yrs::IdSet,
    deleted: yrs::IdSet,
}

/// Each update row the design still holds, read for what it did — what [`pair_moves`] asks which
/// write removed a span's words. Rows folded into a compaction are gone, and a move made in one is
/// no longer paired: its two halves are reviewed apart.
fn row_effects(conn: &Connection, design: ItemId) -> Result<Vec<RowEffect>> {
    use yrs::updates::decoder::Decode as _;
    let mut stmt = conn
        .prepare_cached("SELECT update_v1 FROM design_updates WHERE design_id = ?1 ORDER BY seq")?;
    let rows = stmt
        .query_map([design.get()], |r| r.get::<_, Vec<u8>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.iter()
        .map(|bytes| {
            let update = yrs::Update::decode_v1(bytes)
                .map_err(|e| invalid(format!("not a Yjs v1 update: {e}")))?;
            Ok(RowEffect {
                inserted: update.insertions(true),
                deleted: update.delete_set().clone(),
            })
        })
        .collect()
}

/// The other half of a pending change that is half of a move.
#[derive(Clone)]
enum Partner {
    /// A pending change: `(index of its span in the analysis, index of the change in its raw)`.
    Change(usize, usize),
    /// Text no span covers, as `(start, end, its ids, its first id)`.
    Uncovered(u32, u32, yrs::IdSet, yrs::ID),
}

/// **A move is one change** (D53.5): a pending removal of approved words whose words one write
/// deleted, paired with a run of text that same write inserted, unbroken and spelling the same
/// words — where the words went. The insertion is a pending change of an approved span (nothing
/// else in it) or text no span covers; anywhere else, there is no pair. The pairing is derived, never
/// stored, so it lapses the moment either half is edited: a word more removed beside the removal,
/// or the moved text touched, and the two are reviewed apart.
fn pair_moves(
    conn: &Connection,
    design: ItemId,
    doc: &Crdt,
    analysed: &mut [Analysed],
) -> Result<()> {
    let removals: Vec<(usize, usize)> = analysed
        .iter()
        .enumerate()
        .flat_map(|(i, a)| {
            a.raw
                .iter()
                .enumerate()
                .filter(|(_, c)| c.added.is_empty())
                .map(move |(k, _)| (i, k))
        })
        .collect();
    if removals.is_empty() {
        return Ok(());
    }
    let effects = row_effects(conn, design)?;
    let visible = doc.visible_runs()?;
    let mut taken: Vec<yrs::ID> = Vec::new();
    let mut pairs: Vec<((usize, usize), Partner)> = Vec::new();
    for (i, k) in removals {
        let removal = &analysed[i].raw[k];
        let Some(write) = effects
            .iter()
            .find(|w| crdt::no_ids(&removal.removed.diff(&w.deleted)))
        else {
            continue;
        };
        for (start, end, ids, first, text) in inserted_runs(&visible, &write.inserted) {
            if text != removal.removed_text || taken.contains(&first) {
                continue;
            }
            // The span whose text the insertion is in — or one emptied at a point strictly inside
            // it, which would leave the moved text holding another span's pending removal.
            let holder = analysed.iter().position(|a| {
                let (s, e) = (a.view.start, a.view.end);
                a.view.anchored
                    && if s < e {
                        s < end && start < e
                    } else {
                        start < s && s < end
                    }
            });
            let partner = match holder {
                None => Partner::Uncovered(start, end, ids, first),
                Some(j) => {
                    let Some(m) = analysed[j]
                        .raw
                        .iter()
                        .position(|c| c.removed.is_empty() && crdt::same_ids(&c.added, &ids))
                    else {
                        continue;
                    };
                    if analysed[j].view.start > start || analysed[j].view.end < end {
                        continue;
                    }
                    Partner::Change(j, m)
                }
            };
            taken.push(first);
            pairs.push(((i, k), partner));
            break;
        }
    }
    for ((i, k), partner) in pairs {
        let from = analysed[i].view.changes[k].clone();
        let to = match &partner {
            Partner::Change(j, m) => {
                let dest = &mut analysed[*j].view.changes[*m];
                dest.moved = Some(MoveEnd {
                    span: Some(from.span.clone()),
                    word: from.word.clone(),
                    start: from.start,
                    end: from.end,
                });
                analysed[*j].partners_set(*m, Partner::Change(i, k));
                let dest = &analysed[*j].view.changes[*m];
                MoveEnd {
                    span: Some(dest.span.clone()),
                    word: dest.word.clone(),
                    start: dest.start,
                    end: dest.end,
                }
            }
            Partner::Uncovered(start, end, _, first) => MoveEnd {
                span: None,
                word: crdt::word_of(first),
                start: *start,
                end: *end,
            },
        };
        analysed[i].view.changes[k].moved = Some(to);
        analysed[i].partners_set(k, partner);
    }
    Ok(())
}

impl Analysed {
    /// Record `partner` as the other half of change `k`.
    fn partners_set(&mut self, k: usize, partner: Partner) {
        if self.partners.len() < self.raw.len() {
            self.partners.resize(self.raw.len(), None);
        }
        self.partners[k] = Some(partner);
    }

    /// The other half of change `k`, when it is half of a move.
    fn partner(&self, k: usize) -> Option<&Partner> {
        self.partners.get(k).and_then(Option::as_ref)
    }
}

/// The maximal runs of visible text whose every character is in `inserted`, as
/// `(start, end, ids, first id, text)` in text order.
fn inserted_runs(
    visible: &[(u32, yrs::ID, String)],
    inserted: &yrs::IdSet,
) -> Vec<(u32, u32, yrs::IdSet, yrs::ID, String)> {
    let mut out: Vec<(u32, u32, yrs::IdSet, yrs::ID, String)> = Vec::new();
    let mut open = false;
    for (at, first, text) in visible {
        let mut unit = 0u32;
        for c in text.chars() {
            let id = yrs::ID::new(first.client, first.clock + unit);
            // A char is one or two UTF-16 units.
            let len = if c.len_utf16() == 2 { 2 } else { 1 };
            if inserted.contains(&id) {
                if !open {
                    out.push((at + unit, at + unit, yrs::IdSet::new(), id, String::new()));
                    open = true;
                }
                if let Some(run) = out.last_mut() {
                    run.1 = at + unit + len;
                    run.2.insert(id, len);
                    run.4.push(c);
                }
            } else {
                open = false;
            }
            unit += len;
        }
    }
    out
}

/// The open tasks under step `root`, at any depth, as `(id, uid)`.
fn open_tasks_under_step(conn: &Connection, root: ItemId) -> Result<Vec<(ItemId, String)>> {
    let mut stmt = conn.prepare_cached(concat!(
        "WITH RECURSIVE under(id) AS (
             SELECT child_item_id FROM containment WHERE parent_item_id = ?1
             UNION
             SELECT c.child_item_id FROM containment c JOIN under u ON c.parent_item_id = u.id
         )
         SELECT i.id, i.uid FROM under u JOIN items i ON i.id = u.id
          WHERE i.kind = 'task' AND (i.status IS NULL OR i.status NOT IN ",
        jkb_types::sql_terminal_list!(),
        ") ORDER BY i.uid",
    ))?;
    let rows = stmt
        .query_map([root.get()], |r| {
            Ok((ItemId::new(r.get(0)?), r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// **A change inside staged text reaches the plan** (D53.5): each step the write first marked
/// changed since staged (marked in `analysed`, not in `before`) has every open task under it told,
/// by a note appended to the task naming the design and the changes. A step already marked is not
/// noted again, so an editor typing into staged text tells each task once. Answers the tasks noted.
///
/// The note is one line built from uids and plain words — no checkbox, no blank line, and none of
/// the `!`, `@`, `#`, `^` or `+` a task line reads as a modifier — so appending it to a task synced
/// to a tasks file round-trips.
fn note_changed_steps(
    conn: &Connection,
    meta: &WriteMeta,
    design: &str,
    before: &BTreeSet<String>,
    analysed: &[Analysed],
) -> Result<Vec<String>> {
    let mut words: std::collections::BTreeMap<&str, Vec<String>> =
        std::collections::BTreeMap::new();
    for a in analysed
        .iter()
        .filter(|a| a.view.state != SpanState::Proposed && !a.view.changes.is_empty())
    {
        for step in a.view.steps.iter().filter(|s| !before.contains(*s)) {
            words.entry(step.as_str()).or_default().extend(
                a.view
                    .changes
                    .iter()
                    .map(|c| format!("{} {}", c.span, c.word)),
            );
        }
    }
    let mut noted = Vec::new();
    for (step_uid, changes) in words {
        let Some(step) = item::id_for_uid(conn, step_uid)? else {
            continue;
        };
        let note = format!(
            "Design change: {design} has a proposed change ({}) in the text step {step_uid} \
             stages. It is not approved yet, so build on the approved text, and re-read the \
             design with jkb design cat {design} once it is approved or sent back.",
            changes.join(", ")
        );
        for (task, task_uid) in open_tasks_under_step(conn, step)? {
            item::edit_content(conn, meta, task, &item::ContentEdit::Append(&note), None)?;
            if !noted.contains(&task_uid) {
                noted.push(task_uid);
            }
        }
    }
    Ok(noted)
}

/// The `stages` edges out of a span, as (destination, props) — what a moved passage's new span
/// copies, so it stays staged where it was.
fn stages_of(conn: &Connection, span: ItemId) -> Result<Vec<(ItemId, Value)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT dst_item_id, props FROM edges WHERE src_item_id = ?1 AND type = ?2 ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![span.get(), EdgeType::Stages.as_str()], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .map(|(dst, props)| {
            (
                ItemId::new(dst),
                serde_json::from_str(&props).unwrap_or_else(|_| json!({})),
            )
        })
        .collect())
}

/// Where the `n`th (from 1) or only occurrence of `quote` is in `text`, as UTF-16 `[start, end)`.
fn locate(text: &str, quote: &str, occurrence: Option<usize>) -> Result<(u32, u32)> {
    if quote.is_empty() {
        return Err(invalid(
            "the quote is empty — quote the text exactly as `jkb design cat` printed it",
        ));
    }
    let hits: Vec<usize> = text.match_indices(quote).map(|(at, _)| at).collect();
    let at = match (occurrence, hits.len()) {
        (_, 0) => {
            return Err(invalid(format!(
                "the quote {quote:?} is not in the version you read — quote the text exactly as \
                 `jkb design cat` printed it, without its span markers"
            )))
        }
        (None, 1) => hits[0],
        (None, n) => {
            return Err(invalid(format!(
                "the quote {quote:?} occurs {n} times in the version you read — quote more of \
                 it, or pass --occurrence 1..{n}"
            )))
        }
        (Some(k), n) if k == 0 || k > n => {
            return Err(invalid(format!(
                "--occurrence {k}: the quote {quote:?} occurs {n} time(s) in the version you read"
            )))
        }
        (Some(k), _) => hits[k - 1],
    };
    Ok((
        crdt::byte_to_utf16(text, at)?,
        crdt::byte_to_utf16(text, at + quote.len())?,
    ))
}

/// Make an edit against the version `base` (a token from `jkb design cat`) and merge it.
///
/// **A held author is held to its task's passage** ([`authorship::hold_targeted`]): the words a
/// replacement or a span rewrite takes out must be its task's; an insertion may go anywhere in the
/// task's design.
///
/// # Errors
/// A malformed or foreign token, a base older than the last compaction, a quote missing or
/// ambiguous in the base, text it targets that was deleted after the base, a held author writing
/// another design than its task's or replacing words that are not its task's, or a database error.
pub fn edit(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    edit: &Edit,
    author: &Author,
) -> Result<Written> {
    let id = design_id(conn, uid)?;
    authorship::hold_design(&crate::Conn::of(conn, meta), id, author)?;
    let base = Version::parse(base)?;
    let (now, _) = load(conn, id)?;
    let before = before_write(&crate::Conn::of(conn, meta), id, &now)?;
    let doc = load_base(conn, id, &base, &now)?;
    let text = doc.text();
    let (targeted, update) = match edit {
        Edit::Replace {
            find,
            occurrence,
            with,
        } => {
            let (s, e) = locate(&text, find, *occurrence)?;
            let ids = doc.ids(s, e);
            authorship::hold_targeted(
                &crate::Conn::of(conn, meta),
                id,
                author,
                (&doc, &text),
                &ids,
            )?;
            let ((), update) = doc.change(|txn, body, _| {
                body.remove_range(txn, s, e - s);
                if !with.is_empty() {
                    body.insert(txn, s, with);
                }
                Ok(())
            })?;
            (ids, update)
        }
        Edit::InsertAfter {
            find,
            occurrence,
            text: inserted,
        } => {
            if inserted.is_empty() {
                return Err(invalid("nothing to insert"));
            }
            let (s, e) = locate(&text, find, *occurrence)?;
            let ids = doc.ids(s, e);
            let ((), update) = doc.change(|txn, body, _| {
                body.insert(txn, e, inserted);
                Ok(())
            })?;
            (ids, update)
        }
        Edit::Span { span, with } => {
            if with.is_empty() {
                return Err(invalid(
                    "a span covers at least one character — to delete its text, use --find with \
                     an empty --replace",
                ));
            }
            let (s, e) = doc
                .range(span)
                .ok_or_else(|| invalid(format!("span {span} is not in the version you read")))?;
            let ids = doc.ids(s, e);
            authorship::hold_targeted(
                &crate::Conn::of(conn, meta),
                id,
                author,
                (&doc, &text),
                &ids,
            )?;
            let len = crdt::utf16_len(with)?;
            let ((), update) = doc.change(|txn, body, spans| {
                body.remove_range(txn, s, e - s);
                body.insert(txn, s, with);
                Crdt::anchor(txn, body, spans, span, s, s + len)
            })?;
            (ids, update)
        }
    };
    if !now.all_present(&targeted) {
        return Err(invalid(
            "the text this edit targets was deleted after the version you read, so there is \
             nothing for it to merge with — re-read with `jkb design cat` and retry",
        ));
    }
    let Some(update) = update else {
        return Ok(Written::nothing(Version {
            seq: newest_seq(conn, id)?,
            state_vector: now.state_vector(),
        }));
    };
    now.apply(&update)?;
    commit(
        conn,
        meta,
        (id, uid),
        &now,
        &before,
        update,
        (Write::Edit(None), author),
    )
}

/// Make a span over the quote (matched in `base`), to be approved by `reviewer`.
///
/// # Errors
/// As [`edit`]'s quote resolution, or a span overlapping another once merged.
#[allow(clippy::too_many_arguments)] // the op's own fields, one each
pub fn add_span(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    find: &str,
    occurrence: Option<usize>,
    reviewer: Reviewer,
    author: &Author,
) -> Result<Written> {
    let words = threads::Words::Quote {
        find: find.to_owned(),
        occurrence,
    };
    span_over(conn, meta, uid, base, &words, reviewer, author)
}

/// [`add_span`] over `words`, a quote or a selection's range.
fn span_over(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    words: &threads::Words,
    reviewer: Reviewer,
    author: &Author,
) -> Result<Written> {
    let id = design_id(conn, uid)?;
    authorship::hold_design(&crate::Conn::of(conn, meta), id, author)?;
    let base = Version::parse(base)?;
    let (now, _) = load(conn, id)?;
    let before = before_write(&crate::Conn::of(conn, meta), id, &now)?;
    let doc = load_base(conn, id, &base, &now)?;
    let (s, e) = words.resolve(&doc.text())?;
    let ids = doc.ids(s, e);
    if !now.all_present(&ids) {
        return Err(invalid(
            "the quoted text was deleted after the version you read — re-read with `jkb design \
             cat` and retry",
        ));
    }
    let span = mint("span", "")?;
    let ((), update) =
        doc.change(|txn, body, spans| Crdt::anchor(txn, body, spans, &span, s, e))?;
    let update = update.ok_or_else(|| invalid("the span wrote nothing"))?;
    now.apply(&update)?;
    new_span_item(
        conn,
        meta,
        id,
        &span,
        &json!({ "design": uid, "reviewer": reviewer.as_str() }),
    )?;
    commit(
        conn,
        meta,
        (id, uid),
        &now,
        &before,
        update,
        (Write::Edit(Some(span)), author),
    )
}

/// The item a new span of design `design` is mirrored to, contained in the design after its other
/// children, with `metadata`.
fn new_span_item(
    conn: &Connection,
    meta: &WriteMeta,
    design: ItemId,
    span: &str,
    metadata: &Value,
) -> Result<ItemId> {
    let span_id = item::upsert(
        conn,
        meta,
        &item::NewItem {
            uid: span.to_owned(),
            kind: SPAN_KIND.to_owned(),
            content: None,
            content_hash: None,
            mime: None,
        },
    )?;
    set_metadata(conn, meta, span_id, metadata)?;
    let position = i64::try_from(containment::children(conn, design)?.len()).unwrap_or(i64::MAX);
    containment::contain(conn, meta, span_id, design, position)?;
    Ok(span_id)
}

/// Replace an item's `metadata`, logged so `jkb undo` puts the old one back.
fn set_metadata(conn: &Connection, meta: &WriteMeta, id: ItemId, value: &Value) -> Result<()> {
    let old: String = conn
        .prepare_cached("SELECT metadata FROM items WHERE id = ?1")?
        .query_row([id.get()], |r| r.get(0))?;
    let new = value.to_string();
    conn.prepare_cached(
        "UPDATE items SET metadata = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
          WHERE id = ?1",
    )?
    .execute(params![id.get(), new])?;
    changelog::append(
        conn,
        meta,
        Op::Update,
        Entity::ITEMS,
        &id.get().to_string(),
        Some(&json!({ "metadata": old })),
        Some(&json!({ "metadata": new })),
    )?;
    Ok(())
}

/// A span item's id, metadata and design.
pub(crate) struct SpanItem {
    pub(crate) id: ItemId,
    uid: String,
    metadata: Value,
    /// The design that contains it.
    design: ItemId,
}

impl SpanItem {
    /// The approval the item records, if any.
    fn approval(&self) -> Option<&Value> {
        self.metadata.get("approval").filter(|a| !a.is_null())
    }

    fn has_approval(&self) -> bool {
        self.approval().is_some()
    }

    /// The words its approval attests to ([`Crdt::attest`]); `None` with no approval, or one that
    /// records no readable attestation — which reads as demoted, never as approved.
    fn attested(&self) -> Option<yrs::Snapshot> {
        let b64 = self.approval()?.get("attested")?.as_str()?;
        let bytes = STANDARD.decode(b64).ok()?;
        crdt::decode_snapshot(&bytes).ok()
    }
}

/// Whether a span's approval holds now: it has one, its anchors were not moved off its words
/// (`demoted`), and it `covers` something — at least one character, or, emptied, the pending
/// removal of the words it had. A pending change does not end it (D53.5). **The one predicate**
/// behind a span's derived state ([`view`]) and the gate on staging it ([`stage`]) — two
/// hand-copied versions once disagreed, and `stage` took an unanchored span whose state read
/// PROPOSED.
fn approval_holds(approved: bool, demoted: bool, covers: bool) -> bool {
    approved && !demoted && covers
}

pub(crate) fn span_item(conn: &Connection, uid: &str) -> Result<(SpanItem, ItemId, String)> {
    let row: Option<(i64, String, String)> = conn
        .prepare_cached("SELECT id, kind, metadata FROM items WHERE uid = ?1")?
        .query_row([uid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((id, kind, metadata)) = row else {
        return Err(not_found(format!("no span `{uid}`")));
    };
    if kind != SPAN_KIND {
        return Err(invalid(format!("`{uid}` is a {kind}, not a design span")));
    }
    let metadata: Value = serde_json::from_str(&metadata)
        .map_err(|e| invalid(format!("span {uid} has unreadable metadata: {e}")))?;
    // The design a span belongs to is the one containing it — the row `span_items` lists it by,
    // and the one `tree::split` moves. `metadata.design` is a copy for readers of the item, never
    // the authority: `jkb undo` of an older metadata write (an approval) restores an old copy, and
    // reading it then sent `approve` to a design the span had left (review round 1).
    let contained = match containment::parent(conn, ItemId::new(id))? {
        Some(parent) => item::get(conn, parent)?
            .filter(|m| m.kind == KIND)
            .map(|m| (parent, m.uid)),
        None => None,
    };
    let (design, design_uid) = if let Some(found) = contained {
        found
    } else {
        let named = metadata
            .get("design")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("span {uid} names no design")))?
            .to_owned();
        (design_id(conn, &named)?, named)
    };
    Ok((
        SpanItem {
            id: ItemId::new(id),
            uid: uid.to_owned(),
            metadata,
            design,
        },
        design,
        design_uid,
    ))
}

/// Every span item a design contains.
fn span_items(conn: &Connection, design: ItemId) -> Result<Vec<SpanItem>> {
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.uid, i.metadata FROM containment c JOIN items i ON i.id = c.child_item_id
          WHERE c.parent_item_id = ?1 AND i.kind = ?2 ORDER BY c.position, i.id",
    )?;
    let rows = stmt
        .query_map(params![design.get(), SPAN_KIND], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(id, uid, metadata)| {
            let metadata = serde_json::from_str(&metadata)
                .map_err(|e| invalid(format!("span {uid} has unreadable metadata: {e}")))?;
            Ok(SpanItem {
                id: ItemId::new(id),
                uid,
                metadata,
                design,
            })
        })
        .collect()
}

/// The state a span's approved words are in: APPROVED, or STAGED / IMPLEMENTED from the graph.
///
/// Only `stages` edges into a step of the span's **own** design's tree count
/// ([`crate::plan::design_of_step`], [`tree::root_of`]), the same rule [`stage`] refuses by: an edge
/// written another way (`jkb inv link <span> stages <step>`) into another tree's plan does not make
/// the span STAGED. IMPLEMENTED needs every
/// counted step to be implemented ([`crate::plan::StepTasks::implemented`]).
fn approved_state(
    conn: &crate::Conn<'_>,
    span: ItemId,
    design: ItemId,
) -> Result<(SpanState, Vec<String>)> {
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.uid FROM edges e JOIN items i ON i.id = e.dst_item_id
          WHERE e.src_item_id = ?1 AND e.type = ?2 AND i.kind = ?3 ORDER BY i.uid",
    )?;
    let edges = stmt
        .query_map(
            params![span.get(), EdgeType::Stages.as_str(), STEP_KIND],
            |r| Ok((ItemId::new(r.get::<_, i64>(0)?), r.get::<_, String>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Staged and Implemented are work's facts, read through its slot: without it, approved words
    // read Approved.
    let Some(progress) = conn.registry().get(&SPAN_PROGRESS) else {
        return Ok((SpanState::Approved, Vec::new()));
    };
    let mut steps = Vec::new();
    let root = if edges.is_empty() {
        design
    } else {
        tree::root_of(conn, design)?
    };
    for (step, uid) in edges {
        let owner = progress.design_of_step(conn, step, &uid)?;
        if let Some(owner) = owner {
            if tree::root_of(conn, owner)? == root {
                steps.push((step, uid));
            }
        }
    }
    if steps.is_empty() {
        return Ok((SpanState::Approved, Vec::new()));
    }
    let mut implemented = true;
    for (step, _) in &steps {
        implemented &= progress.step_implemented(conn, *step)?;
    }
    let state = if implemented {
        SpanState::Implemented
    } else {
        SpanState::Staged
    };
    Ok((state, steps.into_iter().map(|(_, uid)| uid).collect()))
}

/// Each span's view against `doc`, in text order (unanchored spans last), moves paired.
pub(crate) fn span_views(
    conn: &crate::Conn<'_>,
    design: ItemId,
    doc: &Crdt,
) -> Result<Vec<SpanView>> {
    Ok(analyse(conn, design, doc)?
        .into_iter()
        .map(|a| a.view)
        .collect())
}

/// One span read against the document: its item, its view, and its pending changes with their
/// words' ids ([`RawChange`]), in the order of [`SpanView::changes`].
struct Analysed {
    item: SpanItem,
    view: SpanView,
    raw: Vec<RawChange>,
    /// The other half of each change that is half of a move, by its index in `raw` ([`pair_moves`]).
    partners: Vec<Option<Partner>>,
}

/// Every span of design `design` read against `doc`, in text order (unanchored spans last; two at
/// one offset — emptied spans side by side — in the order their words were), each pending removal
/// paired with the insertion one write moved its words to ([`pair_moves`]).
fn analyse(conn: &crate::Conn<'_>, design: ItemId, doc: &Crdt) -> Result<Vec<Analysed>> {
    analyse_items(conn, design, doc, span_items(conn, design)?)
}

/// [`analyse`] over `items`, the design's span items.
fn analyse_items(
    conn: &crate::Conn<'_>,
    design: ItemId,
    doc: &Crdt,
    items: Vec<SpanItem>,
) -> Result<Vec<Analysed>> {
    let text = doc.text();
    let mut keyed = Vec::with_capacity(items.len());
    for item in items {
        let (view, raw) = view_full(conn, &item, doc, &text)?;
        keyed.push((
            doc.sequence_key(&item.uid),
            Analysed {
                item,
                view,
                raw,
                partners: Vec::new(),
            },
        ));
    }
    keyed.sort_by_key(|(seq, a)| (!a.view.anchored, a.view.start, *seq, a.view.end));
    let mut out: Vec<Analysed> = keyed.into_iter().map(|(_, a)| a).collect();
    pair_moves(conn, design, doc, &mut out)?;
    Ok(out)
}

fn slice(text: &str, start: u32, end: u32) -> String {
    text[crdt::utf16_to_byte(text, start)..crdt::utf16_to_byte(text, end)].to_owned()
}

/// One span's derived state.
fn view(conn: &crate::Conn<'_>, span: &SpanItem, doc: &Crdt, text: &str) -> Result<SpanView> {
    Ok(view_full(conn, span, doc, text)?.0)
}

/// One span's derived state and its pending changes ([`RawChange`]), moves not yet paired.
///
/// **A change does not demote** (D53.5): the span's approved words keep their state, each pending
/// change reads PROPOSED — its added words drawn as written, its removed words as zero-width pieces
/// where they were — and a change whose removed text equals its added text is no change at all
/// ([`RawChange::is_noop`]): its added words read approved and its removed words are not shown.
/// What still demotes the span whole is its anchors moved off its approved words (`displaced`), or
/// an approval recording no readable attestation: then every piece reads PROPOSED, provenance kept.
fn view_full(
    conn: &crate::Conn<'_>,
    span: &SpanItem,
    doc: &Crdt,
    text: &str,
) -> Result<(SpanView, Vec<RawChange>)> {
    let reviewer = Reviewer::parse(
        span.metadata
            .get("reviewer")
            .and_then(Value::as_str)
            .unwrap_or("operator"),
    )?;
    let approval = span.approval();
    let field = |key: &str| {
        approval
            .and_then(|a| a.get(key))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let range = doc.range(&span.uid);
    let (start, end) = range.unwrap_or((0, 0));
    let (words, steps) = approved_state(conn, span.id, span.design)?;
    let whole = |state| {
        vec![SpanPiece {
            start,
            end,
            state,
            removed: false,
            added: false,
            text: slice(text, start, end),
        }]
    };
    let (pieces, displaced, raw) = match (approval, range) {
        (_, None) => (Vec::new(), false, Vec::new()),
        (None, Some(_)) => (whole(SpanState::Proposed), false, Vec::new()),
        (Some(_), Some(_)) => match span.attested() {
            // An approval with no record of which words it attests to cannot vouch for any.
            None => (whole(SpanState::Proposed), true, Vec::new()),
            Some(attested) => match doc.span_diff(&span.uid, &attested)? {
                None => (Vec::new(), false, Vec::new()),
                Some(diff) => read_pieces(&diff, words)?,
            },
        },
    };
    let demoted = approval.is_some() && displaced;
    let covers = range.is_some_and(|(s, e)| s < e) || !raw.is_empty();
    let state = if approval_holds(approval.is_some(), demoted, covers) {
        words
    } else {
        SpanState::Proposed
    };
    let changes = raw
        .iter()
        .map(|c| Change {
            span: span.uid.clone(),
            word: c.word(),
            start: c.start,
            end: c.end,
            removed: c.removed_text.clone(),
            added: c.added_text.clone(),
            moved: None,
        })
        .collect();
    Ok((
        SpanView {
            uid: span.uid.clone(),
            reviewer,
            anchored: range.is_some(),
            start,
            end,
            text: slice(text, start, end),
            state,
            demoted,
            pieces,
            approved_by: field("by"),
            approved_at: field("at"),
            steps,
            changes,
        },
        raw,
    ))
}

/// An approved span's pieces from its diff (`words` the state its approved words are in), whether
/// it is displaced, and its pending changes. A displaced span is reviewed whole: every piece
/// PROPOSED (its provenance kept) and no change listed.
fn read_pieces(
    diff: &SpanDiff,
    words: SpanState,
) -> Result<(Vec<SpanPiece>, bool, Vec<RawChange>)> {
    let all = crdt::changes(diff)?;
    let mut pieces: Vec<SpanPiece> = Vec::with_capacity(diff.runs.len());
    for (i, run) in diff.runs.iter().enumerate() {
        let p = &run.piece;
        let noop = all
            .iter()
            .find(|c| c.runs.contains(&i))
            .is_some_and(RawChange::is_noop);
        let (state, removed, added) = match p.kind {
            _ if diff.displaced => (
                SpanState::Proposed,
                p.kind == PieceKind::Removed,
                p.kind == PieceKind::Added,
            ),
            PieceKind::Approved => (words, false, false),
            PieceKind::Removed if noop => continue,
            PieceKind::Added if noop => (words, false, false),
            PieceKind::Removed => (SpanState::Proposed, true, false),
            PieceKind::Added => (SpanState::Proposed, false, true),
        };
        let piece = SpanPiece {
            start: p.start,
            end: p.end,
            state,
            removed,
            added,
            text: p.text.clone(),
        };
        // The diff splits text at every Yjs item, which is noise to a reader.
        match pieces.last_mut() {
            Some(last)
                if !removed
                    && !last.removed
                    && last.end == piece.start
                    && (last.state, last.added) == (piece.state, piece.added) =>
            {
                last.end = piece.end;
                last.text.push_str(&piece.text);
            }
            _ => pieces.push(piece),
        }
    }
    if diff.displaced {
        return Ok((pieces, true, Vec::new()));
    }
    Ok((
        pieces,
        false,
        all.into_iter().filter(|c| !c.is_noop()).collect(),
    ))
}

/// A design's spans with their derived states.
///
/// # Errors
/// An unknown design, or a database error.
pub fn spans(conn: &crate::Conn<'_>, uid: &str) -> Result<Vec<SpanView>> {
    let id = design_id(conn, uid)?;
    let (doc, _) = load(conn, id)?;
    span_views(conn, id, &doc)
}

/// One span's view now, moves paired.
pub(crate) fn span_now(
    conn: &crate::Conn<'_>,
    span: &SpanItem,
    design: ItemId,
) -> Result<SpanView> {
    let (doc, _) = load(conn, design)?;
    match analyse(conn, design, &doc)?
        .into_iter()
        .find(|a| a.item.uid == span.uid)
    {
        Some(a) => Ok(a.view),
        None => view(conn, span, &doc, &doc.text()),
    }
}

/// Refuse `approver` for a span naming the operator as its reviewer, unless it is the operator.
fn refuse_reviewer(span: &SpanItem, approver: &Approver) -> Result<Reviewer> {
    let reviewer = Reviewer::parse(
        span.metadata
            .get("reviewer")
            .and_then(Value::as_str)
            .unwrap_or("operator"),
    )?;
    if reviewer == Reviewer::Operator && *approver != Approver::Operator {
        return Err(invalid(format!(
            "span {} names the operator as its reviewer, so only the operator approves it",
            span.uid
        )));
    }
    Ok(reviewer)
}

/// Now, as `strftime` writes it.
fn now_stamp(conn: &Connection) -> Result<String> {
    Ok(
        conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
            r.get(0)
        })?,
    )
}

/// Approve a span **as the reviewer read it**: `base` is the version token the reviewer read the
/// span at (D53.4 — read-version semantics, never read-latest). The approval records the Yjs ids of
/// the span's words in that version ([`Crdt::attest`]), and is refused when those words are not the
/// span's words now — changed, removed, or added to since — so no one approves words they did not
/// read. Only the reviewer the span names approves it: a span naming the operator is the operator's
/// alone; one naming Claude is a Claude session's, or the operator's, who holds every permission.
///
/// **Approving a span approves all its changes** (D53.5): a span whose approval holds and that has
/// pending changes has each of them approved as [`approve_change`] does, all as read at `base` — and
/// refused when any of them is not, now, the change read. A span whose last words' removal this
/// approves is gone, and is answered as it was, unanchored. A span whose approval holds with nothing
/// pending is answered as it is, writing nothing.
///
/// # Errors
/// An unknown span, an approver it does not name, a malformed or foreign token, a span unanchored
/// or covering no words (now or in `base`), one changed since `base`, or a database error.
pub fn approve(
    conn: &Connection,
    meta: &WriteMeta,
    span_uid: &str,
    base: &str,
    approver: &Approver,
) -> Result<SpanView> {
    let (mut span, design, design_uid) = span_item(conn, span_uid)?;
    refuse_reviewer(&span, approver)?;
    let base = Version::parse(base)?;
    let (doc, _) = load(conn, design)?;
    let current = analyse(&crate::Conn::of(conn, meta), design, &doc)?
        .into_iter()
        .find(|a| a.item.uid == span_uid)
        .map(|a| a.view)
        .ok_or_else(|| not_found(format!("no span `{span_uid}` in its design")))?;
    // Refusals of a read that no longer holds are `Stale`, and name the passage by its words: a
    // reviewer approves text, and the screen shows this message to the operator.
    let passage = quoted(&current.text);
    if !current.anchored {
        return Err(Error::Stale(format!(
            "the passage {passage} is no longer in the design — there are no words to approve; \
             re-read with `jkb design cat`"
        )));
    }
    if current.state != SpanState::Proposed {
        if current.changes.is_empty() {
            return Ok(current);
        }
        let picks: Vec<(String, String)> = current
            .changes
            .iter()
            .map(|c| (c.span.clone(), c.word.clone()))
            .collect();
        return match approve_changes(conn, meta, design, &picks, &base, approver)? {
            Settled::Now(done) => Ok(done
                .spans
                .into_iter()
                .find(|v| v.uid == span_uid)
                .unwrap_or(SpanView {
                    anchored: false,
                    changes: Vec::new(),
                    pieces: Vec::new(),
                    text: String::new(),
                    end: current.start,
                    ..current
                })),
            Settled::Already => span_now(&crate::Conn::of(conn, meta), &span, design),
        };
    }
    let text = doc.text();
    let read = load_base(conn, design, &base, &doc)?;
    let (s, e) = read.range(span_uid).ok_or_else(|| {
        Error::Stale(format!(
            "the passage {passage} is not in the version you read — re-read with `jkb design cat` \
             and approve the version you read"
        ))
    })?;
    if s >= e {
        return Err(Error::Stale(format!(
            "the passage {passage} covers no words in the version you read — an approval attests \
             to words, so there is nothing to approve"
        )));
    }
    // Approving a passage whole takes in all its words, as read, and lets go every word deleted
    // inside it: the self-approval rule is asked of both before anything is written, so a
    // principal who only deleted words in the passage is one of its authors.
    let mut words = yrs::IdSet::new();
    for id in read.ids(s, e) {
        words.insert(id, 1);
    }
    let removed = read.removed_within(span_uid)?;
    let settled = self_approval::admit_approval(
        &crate::Conn::of(conn, meta),
        design,
        Some(&span),
        approver,
        &words,
        &removed,
    )?;
    let attested = STANDARD.encode(crdt::encode_snapshot(&read.attest(s, e)?));
    let at = now_stamp(conn)?;
    if let Some(obj) = span.metadata.as_object_mut() {
        obj.insert(
            "approval".to_owned(),
            json!({
                "attested": attested,
                "version": base.token(),
                "by": approver.label(),
                "at": at,
            }),
        );
    }
    let signed = view(&crate::Conn::of(conn, meta), &span, &doc, &text)?;
    if signed.state == SpanState::Proposed || !signed.changes.is_empty() {
        return Err(Error::Stale(format!(
            "the passage {passage} changed since the version you read, so its words now are not \
             the words you read — re-read with `jkb design cat` and approve the version you read"
        )));
    }
    self_approval::set_approval(conn, meta, span.id, &span.metadata, &settled)?;
    let read_text = slice(&read.text(), s, e);
    settled.record(
        conn,
        meta,
        design,
        span_uid.strip_prefix("span:").unwrap_or(span_uid),
        (&read_text, "", &read_text),
    )?;
    let signed = span_now(&crate::Conn::of(conn, meta), &span, design)?;
    announce_span(conn, meta, &design_uid, &signed)?;
    Ok(signed)
}

/// `text` quoted for a refusal, cut to 40 characters: how a passage is named to a reviewer, who
/// approves words and never sees a span.
fn quoted(text: &str) -> String {
    let mut w: String = text.chars().take(40).collect();
    if w.len() < text.len() {
        w.push('…');
    }
    format!("{w:?}")
}

/// What approving changes did ([`approve_change`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesApproved {
    /// Each span whose approval moved, as it reads now.
    pub spans: Vec<SpanView>,
    /// Spans whose last words' removal was approved: gone, anchors and item.
    pub gone: Vec<String>,
    /// Spans made for moved text that no span covered, carrying the approval and the staging of the
    /// span the words were moved from.
    pub made: Vec<String>,
    /// Self-approval marks this approval confirmed ([`self_approval::confirm`]): changes their own
    /// authors approved, now approved by someone else too.
    pub confirmed: usize,
}

/// The span `span_uid` and its design, or — for a span no longer there — whether it was once a span
/// and has been removed (`Ok(None)`), so a handle naming it is answered as settled, never "not
/// found".
fn span_or_gone(conn: &Connection, span_uid: &str) -> Result<Option<(SpanItem, ItemId, String)>> {
    match span_item(conn, span_uid) {
        Ok(found) => Ok(Some(found)),
        Err(Error::Types(TypeError::NotFound(why))) => {
            let removed: bool = conn
                .prepare_cached(
                    "SELECT EXISTS (SELECT 1 FROM changelog WHERE entity_type = ?1 AND op = ?2
                        AND json_extract(before, '$.item.uid') = ?3
                        AND json_extract(before, '$.item.kind') = ?4)",
                )?
                .query_row(
                    params![
                        Entity::ITEMS.as_str(),
                        Op::Delete.as_str(),
                        span_uid,
                        SPAN_KIND
                    ],
                    |r| r.get(0),
                )?;
            if removed {
                Ok(None)
            } else {
                Err(not_found(why))
            }
        }
        Err(e) => Err(e),
    }
}

/// Approve one pending change ([`Change`]) — by its handle, `span_uid` and `word`, read at `base` —
/// as the reviewer the span names (D53.5). The span's attestation becomes its old words less the
/// change's removed words plus its added words, **as read at `base`**, and the approval is refused
/// when the change is not, now, the change read. Half of a move settles the other half with it: the
/// insertion's span takes the moved words, or, for moved text no span covered, a new span is made
/// over it carrying this span's reviewer, approval and staging. A span whose last words' removal is
/// approved is gone. A change no longer pending answers [`Settled::Already`].
///
/// # Errors
/// An unknown span, an approver a span does not name, a malformed word or token, a change that
/// differs from the one read at `base`, or a database error.
pub fn approve_change(
    conn: &Connection,
    meta: &WriteMeta,
    span_uid: &str,
    word: &str,
    base: &str,
    approver: &Approver,
) -> Result<Settled<ChangesApproved>> {
    crdt::parse_word(word)?;
    let Some((span, design, _)) = span_or_gone(conn, span_uid)? else {
        return Ok(Settled::Already);
    };
    refuse_reviewer(&span, approver)?;
    let base = Version::parse(base)?;
    approve_changes(
        conn,
        meta,
        design,
        &[(span_uid.to_owned(), word.to_owned())],
        &base,
        approver,
    )
}

/// The changes `picks` names (span uid, word) that are pending in `now`, each with the other half of
/// a move it is part of, as `(span index, change index)` pairs and moved text no span covers
/// (`(source span index, start, end, ids)`); each checked to be the change read in `read`.
#[allow(clippy::type_complexity)] // two lists of plain indices, read once by the caller
fn resolve_picks(
    conn: &Connection,
    picks: &[(String, String)],
    (now, now_doc): (&[Analysed], &Crdt),
    (read, read_doc): (&[Analysed], &Crdt),
) -> Result<(Vec<(usize, usize)>, Vec<(usize, u32, u32, yrs::IdSet)>)> {
    let mut chosen: Vec<(usize, usize)> = Vec::new();
    let mut uncovered = Vec::new();
    let find = find_change;
    let mut queue: Vec<(usize, usize)> = Vec::new();
    for (span, word) in picks {
        if let Some(at) = settle_target(conn, span, word, (now, now_doc), (read, read_doc))? {
            queue.push(at);
        }
    }
    while let Some((i, k)) = queue.pop() {
        if chosen.contains(&(i, k)) {
            continue;
        }
        let change = &now[i].view.changes[k];
        let stale = || {
            Error::Stale(format!(
                "the change {} is not the change in the version you read — it was edited since; \
                 re-read with `jkb design cat` and settle the version you read",
                change.words()
            ))
        };
        let (ri, rk) = find(read, &change.span, &change.word).ok_or_else(stale)?;
        if !now[i].raw[k].same_as(&read[ri].raw[rk]) {
            return Err(stale());
        }
        match (now[i].partner(k), read[ri].partner(rk)) {
            (None, None) => {}
            (Some(Partner::Change(j, m)), Some(Partner::Change(rj, rm))) => {
                if now[*j].item.uid != read[*rj].item.uid
                    || !now[*j].raw[*m].same_as(&read[*rj].raw[*rm])
                {
                    return Err(stale());
                }
                queue.push((*j, *m));
            }
            (Some(Partner::Uncovered(s, e, ids, _)), Some(Partner::Uncovered(_, _, rids, _)))
                if crdt::same_ids(ids, rids) =>
            {
                uncovered.push((i, *s, *e, ids.clone()));
            }
            _ => return Err(stale()),
        }
        chosen.push((i, k));
    }
    Ok((chosen, uncovered))
}

/// The pending change a handle (`span`, `word`) read at a version names now, as `(span index,
/// change index)` in `now` — or `None` when the change it named then is **settled**: approved, sent
/// back, or edited into no change, with no pending change in its place. Everything else is refused,
/// never answered as settled: a handle naming no change in the version read (a made-up word, or one
/// read at the wrong version), and a **stale** one — its change edited since, so a pending change
/// sits where it was under another first word, or under the same word with other words.
///
/// "In its place" is the change's slot: the approved words either side of it (or the span's edge),
/// which a change between them keeps whatever is typed or deleted inside it.
fn settle_target(
    conn: &Connection,
    span: &str,
    word: &str,
    (now, now_doc): (&[Analysed], &Crdt),
    (read, read_doc): (&[Analysed], &Crdt),
) -> Result<Option<(usize, usize)>> {
    let find = find_change;
    if let Some(at) = find(now, span, word) {
        // Checked against the version read by the caller, which refuses it when it differs.
        return Ok(Some(at));
    }
    // The change the handle named at the version read: under the span's approval now, or — when an
    // approval since moved the attestation, as approving this change does — under one it had then.
    let mut named: Option<((u32, u32), u32, u32)> = find(read, span, word).map(|(ri, rk)| {
        let (v, c) = (&read[ri].view, &read[ri].raw[rk]);
        ((v.start, v.end), c.start, c.end)
    });
    if named.is_none() {
        if let Some(a) = read.iter().find(|a| a.item.uid == span) {
            for attested in past_attestations(conn, a.item.id)? {
                let Some(diff) = read_doc.span_diff(span, &attested)? else {
                    continue;
                };
                if let Some(c) = crdt::changes(&diff)?
                    .into_iter()
                    .find(|c| !c.is_noop() && c.word() == word)
                {
                    named = Some((diff.range, c.start, c.end));
                    break;
                }
            }
        }
    }
    let Some((range, start, end)) = named else {
        return Err(invalid(format!(
            "change {} names no pending change in the version you read — use a change `jkb \
             design cat` listed at that version",
            by_change::handle(span, word)
        )));
    };
    let was = slot(read_doc, range, start, end);
    if let Some(i) = now.iter().position(|a| a.item.uid == span) {
        let v = &now[i].view;
        if v.changes
            .iter()
            .any(|c| slot(now_doc, (v.start, v.end), c.start, c.end) == was)
        {
            return Err(Error::Stale(
                "that change is not the change in the version you read — it was edited since; \
                 re-read with `jkb design cat` and settle the version you read"
                    .to_owned(),
            ));
        }
    }
    Ok(None)
}

/// The pending change `word` of span `span` in `set`, as `(span index, change index)`.
fn find_change(set: &[Analysed], span: &str, word: &str) -> Option<(usize, usize)> {
    let i = set.iter().position(|a| a.item.uid == span)?;
    let k = set[i].view.changes.iter().position(|c| c.word == word)?;
    Some((i, k))
}

/// A change's slot in a span over `range`: the approved characters either side of `[start, end)`,
/// or `None` at the span's edge. A change keeps its slot whatever is typed or deleted inside it.
fn slot(doc: &Crdt, range: (u32, u32), start: u32, end: u32) -> (Option<yrs::ID>, Option<yrs::ID>) {
    let left = (start > range.0)
        .then(|| doc.ids(start - 1, start).first().copied())
        .flatten();
    let right = (end < range.1)
        .then(|| doc.ids(end, end + 1).first().copied())
        .flatten();
    (left, right)
}

/// Every attestation span item `span` has recorded, from its metadata's changelog — what a handle
/// read before an approval is looked up under, since the approval moved the words it attests to.
fn past_attestations(conn: &Connection, span: ItemId) -> Result<Vec<yrs::Snapshot>> {
    let mut stmt = conn.prepare_cached(
        "SELECT before, after FROM changelog WHERE entity_type = ?1 AND entity_id = ?2
          ORDER BY id DESC",
    )?;
    let rows = stmt
        .query_map(
            params![Entity::ITEMS.as_str(), span.get().to_string()],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for state in rows.into_iter().flat_map(|(b, a)| [b, a]).flatten() {
        let Some(metadata) = serde_json::from_str::<Value>(&state)
            .ok()
            .and_then(|v| v.get("metadata").and_then(Value::as_str).map(str::to_owned))
            .and_then(|m| serde_json::from_str::<Value>(&m).ok())
        else {
            continue;
        };
        let Some(b64) = metadata["approval"]["attested"].as_str() else {
            continue;
        };
        if seen.iter().any(|s| s == b64) {
            continue;
        }
        seen.push(b64.to_owned());
        if let Some(snap) = STANDARD
            .decode(b64)
            .ok()
            .and_then(|bytes| crdt::decode_snapshot(&bytes).ok())
        {
            out.push(snap);
        }
    }
    Ok(out)
}

/// Approve the pending changes `picks` names, with the other half of each move among them, as read
/// at `base` ([`approve_change`]).
#[allow(clippy::too_many_lines)] // one approval, in order: admit every change, then write each
fn approve_changes(
    conn: &Connection,
    meta: &WriteMeta,
    design: ItemId,
    picks: &[(String, String)],
    base: &Version,
    approver: &Approver,
) -> Result<Settled<ChangesApproved>> {
    let design_uid = item::get(conn, design)?.map(|m| m.uid).unwrap_or_default();
    let (now, _) = load(conn, design)?;
    let before = overlaps(&now, &span_items(conn, design)?);
    let analysed = analyse(&crate::Conn::of(conn, meta), design, &now)?;
    let read = load_base(conn, design, base, &now)?;
    let read_analysed = analyse(&crate::Conn::of(conn, meta), design, &read)?;
    let (chosen, uncovered) =
        resolve_picks(conn, picks, (&analysed, &now), (&read_analysed, &read))?;
    if chosen.is_empty() {
        return Ok(Settled::Already);
    }
    let mut spans: Vec<usize> = chosen.iter().map(|(i, _)| *i).collect();
    spans.sort_unstable();
    spans.dedup();
    // Each change is admitted on its own words — the reviewer rule for its span, then the
    // self-approval rule ([`self_approval::admit_approval`]) — before anything is written; and so is
    // each half of a move no span covered.
    let mut admitted: Vec<((usize, usize), Settlement)> = Vec::new();
    for &(i, k) in &chosen {
        let raw = &analysed[i].raw[k];
        let s = self_approval::admit_approval(
            &crate::Conn::of(conn, meta),
            design,
            Some(&analysed[i].item),
            approver,
            &raw.added,
            &raw.removed,
        )?;
        admitted.push(((i, k), s));
    }
    let mut moved_admitted: Vec<Settlement> = Vec::new();
    for (i, _, _, ids) in &uncovered {
        moved_admitted.push(self_approval::admit_approval(
            &crate::Conn::of(conn, meta),
            design,
            Some(&analysed[*i].item),
            approver,
            ids,
            &yrs::IdSet::new(),
        )?);
    }
    // Any settlement of a span's changes stands for the span's own writes: each was admitted.
    let of_span = |i: usize| -> Result<&Settlement> {
        admitted
            .iter()
            .find(|((j, _), _)| *j == i)
            .map(|(_, s)| s)
            .ok_or_else(|| invalid("a span's changes were not admitted"))
    };
    let at = now_stamp(conn)?;
    let approval = |words: &yrs::IdSet| {
        json!({
            "attested": STANDARD.encode(crdt::encode_snapshot(&now.attestation(words))),
            "version": base.token(),
            "by": approver.label(),
            "at": at,
        })
    };
    let mut gone: Vec<(&SpanItem, usize)> = Vec::new();
    let mut touched: Vec<&SpanItem> = Vec::new();
    for i in spans {
        let a = &analysed[i];
        let attested = a
            .item
            .attested()
            .ok_or_else(|| invalid(format!("span {} has no readable approval", a.item.uid)))?;
        let mut words = Crdt::attested_words(&attested);
        for (_, k) in chosen.iter().filter(|(j, _)| *j == i) {
            words = words.diff(&a.raw[*k].removed).merge(&a.raw[*k].added);
        }
        if crdt::no_ids(&words) {
            gone.push((&a.item, i));
            continue;
        }
        let mut metadata = a.item.metadata.clone();
        if let Some(obj) = metadata.as_object_mut() {
            obj.insert("approval".to_owned(), approval(&words));
        }
        self_approval::set_approval(conn, meta, a.item.id, &metadata, of_span(i)?)?;
        touched.push(&a.item);
    }
    // Moved text no span covered: a span of its own, approved, staged where its words were.
    let made: Vec<String> = uncovered
        .iter()
        .map(|_| mint("span", ""))
        .collect::<Result<_>>()?;
    let ((), update) = now.change(|txn, body, anchors| {
        for (span, _) in &gone {
            anchors.remove(txn, &span.uid);
        }
        for ((_, s, e, _), uid) in uncovered.iter().zip(&made) {
            Crdt::anchor(txn, body, anchors, uid, *s, *e)?;
        }
        Ok(())
    })?;
    if let Some(update) = update {
        append_row(conn, meta, design, &design_uid, &update, &approver.author())?;
    }
    for (((i, _, _, ids), uid), settled) in uncovered.iter().zip(&made).zip(&moved_admitted) {
        moved_span_item(
            conn,
            meta,
            (design, &design_uid),
            &analysed[*i].item,
            uid,
            (approval(ids), settled),
        )?;
    }
    for (span, i) in &gone {
        self_approval::remove_approved(conn, meta, span.id, of_span(*i)?)?;
    }
    // A mark per self-approved change, with what it added and removed as approved: an approved
    // removal leaves no piece to show it by.
    for ((i, k), settled) in &admitted {
        let a = &analysed[*i];
        let c = &a.view.changes[*k];
        settled.record(
            conn,
            meta,
            design,
            &by_change::handle(&c.span, &c.word),
            (&c.added, &c.removed, &a.view.text),
        )?;
    }
    refuse_new_overlaps(&now, &span_items(conn, design)?, &before)?;
    let mut views = Vec::new();
    for span in &touched {
        let v = span_now(&crate::Conn::of(conn, meta), span, design)?;
        announce_span(conn, meta, &design_uid, &v)?;
        views.push(v);
    }
    for uid in &made {
        let (span, _, _) = span_item(conn, uid)?;
        let v = span_now(&crate::Conn::of(conn, meta), &span, design)?;
        announce_span(conn, meta, &design_uid, &v)?;
        views.push(v);
    }
    Ok(Settled::Now(ChangesApproved {
        spans: views,
        gone: gone.iter().map(|(s, _)| s.uid.clone()).collect(),
        made,
        confirmed: 0,
    }))
}

/// The item of span `uid`, made over moved text no span covered: it carries the reviewer of
/// `from`, the span the words were moved from, the `approval` its move was approved with (naming
/// `from`), and `from`'s `stages` edges, so the words stay staged where they were.
fn moved_span_item(
    conn: &Connection,
    meta: &WriteMeta,
    (design, design_uid): (ItemId, &str),
    from: &SpanItem,
    uid: &str,
    (mut approval, _admitted): (Value, &Settlement),
) -> Result<()> {
    let reviewer = from
        .metadata
        .get("reviewer")
        .cloned()
        .unwrap_or_else(|| json!("operator"));
    approval["moved_from"] = json!(from.uid);
    let id = new_span_item(
        conn,
        meta,
        design,
        uid,
        &json!({ "design": design_uid, "reviewer": reviewer, "approval": approval }),
    )?;
    for (step, props) in stages_of(conn, from.id)? {
        edge::link(conn, meta, id, step, EdgeType::Stages, Some(&props))?;
    }
    Ok(())
}

/// **Send a pending change back** (D53.5) — by its handle, `span_uid` and `word`, read at `base` —
/// as an ordinary text write: its added words deleted and its removed words written back where they
/// were, which the one rule ([`crdt::RawChange::is_noop`]) reads as approved, so nothing needs
/// approving after. Half of a move sends the other half back with it. Refused when the change is
/// not, now, the change read; a change no longer pending answers [`Settled::Already`]. Answers the
/// design's uid with the write.
///
/// # Errors
/// An unknown span, a malformed word or token, a change that differs from the one read at `base`,
/// or a database error.
pub fn send_back(
    conn: &Connection,
    meta: &WriteMeta,
    span_uid: &str,
    word: &str,
    base: &str,
    author: &Author,
) -> Result<Settled<(String, Written)>> {
    Ok(match sent_back(conn, meta, span_uid, word, base, author)? {
        Settled::Already => Settled::Already,
        Settled::Now(s) => Settled::Now((s.design_uid, s.written)),
    })
}

/// What [`sent_back`] did, with what an *Undo* with a note anchors its thread by.
struct SentBack {
    design_uid: String,
    written: Written,
    /// The version read, with the write applied: offsets into its text address the result.
    read: Crdt,
    /// The design's document after the write.
    now: Crdt,
    /// Where the change's removed words were written back in `read`'s text, and how many UTF-16
    /// units they are (0 for an insertion sent back: nothing is written back, only removed).
    restored: (u32, u32),
}

/// [`send_back`], answering what the write left as well.
#[allow(clippy::too_many_lines)] // one write, in order: resolve, hold the author, build, commit
fn sent_back(
    conn: &Connection,
    meta: &WriteMeta,
    span_uid: &str,
    word: &str,
    base: &str,
    author: &Author,
) -> Result<Settled<SentBack>> {
    crdt::parse_word(word)?;
    let Some((_, design, design_uid)) = span_or_gone(conn, span_uid)? else {
        return Ok(Settled::Already);
    };
    authorship::hold_design(&crate::Conn::of(conn, meta), design, author)?;
    let base = Version::parse(base)?;
    let (now, _) = load(conn, design)?;
    let before = before_write(&crate::Conn::of(conn, meta), design, &now)?;
    let analysed = analyse(&crate::Conn::of(conn, meta), design, &now)?;
    let read = load_base(conn, design, &base, &now)?;
    let read_analysed = analyse(&crate::Conn::of(conn, meta), design, &read)?;
    let picks = [(span_uid.to_owned(), word.to_owned())];
    let (chosen, uncovered) =
        resolve_picks(conn, &picks, (&analysed, &now), (&read_analysed, &read))?;
    if chosen.is_empty() {
        return Ok(Settled::Already);
    }
    // A held author retracts only what was written for its task: every word the change (and its
    // move's other half) added or removed.
    if author.held_to().is_some() {
        let mut ids = yrs::IdSet::new();
        for (i, k) in &chosen {
            ids.merge_with(analysed[*i].raw[*k].added.clone());
            ids.merge_with(analysed[*i].raw[*k].removed.clone());
        }
        for (_, _, _, moved) in &uncovered {
            ids.merge_with(moved.clone());
        }
        authorship::hold_retraction(
            &crate::Conn::of(conn, meta),
            design,
            author,
            &ids,
            &format!("the change {}", by_change::handle(span_uid, word)),
        )?;
    }
    // Each as (position, units to delete, text to write there), in the version read.
    let mut ops: Vec<(u32, u32, String)> = Vec::new();
    for (i, k) in &chosen {
        let change = &analysed[*i].view.changes[*k];
        let (ri, rk) = read_analysed
            .iter()
            .enumerate()
            .find_map(|(ri, a)| {
                (a.item.uid == change.span)
                    .then(|| a.view.changes.iter().position(|c| c.word == change.word))
                    .flatten()
                    .map(|rk| (ri, rk))
            })
            .ok_or_else(|| invalid("the change is not in the version you read"))?;
        let read_change = &read_analysed[ri].view.changes[rk];
        ops.push((
            read_change.start,
            read_change.end - read_change.start,
            read_change.removed.clone(),
        ));
    }
    for (i, _, _, ids) in &uncovered {
        let (s, e) = read_analysed[*i]
            .partners
            .iter()
            .flatten()
            .find_map(|p| match p {
                Partner::Uncovered(s, e, rids, _) if crdt::same_ids(ids, rids) => Some((*s, *e)),
                _ => None,
            })
            .ok_or_else(|| invalid("the moved text is not in the version you read"))?;
        ops.push((s, e - s, String::new()));
    }
    // The change asked for is the first chosen; the rest are its move's other half. Where its
    // removed words land once every op is applied: shifted by each op before it.
    let restored = match ops.first() {
        Some((at, _, text)) => {
            let mut shift: i64 = 0;
            for (o, len, t) in &ops {
                if o < at {
                    shift += i64::from(crdt::utf16_len(t)?) - i64::from(*len);
                }
            }
            let at = u32::try_from(i64::from(*at) + shift)
                .map_err(|_| invalid("the change's place is outside the text"))?;
            (at, crdt::utf16_len(text)?)
        }
        None => (0, 0),
    };
    // Right to left, so each position still holds when it is reached.
    ops.sort_by_key(|op| std::cmp::Reverse(op.0));
    let ((), update) = read.change(|txn, body, _| {
        for (at, len, text) in &ops {
            if *len > 0 {
                body.remove_range(txn, *at, *len);
            }
            if !text.is_empty() {
                body.insert(txn, *at, text);
            }
        }
        Ok(())
    })?;
    let Some(update) = update else {
        return Ok(Settled::Already);
    };
    now.apply(&update)?;
    let written = commit(
        conn,
        meta,
        (design, &design_uid),
        &now,
        &before,
        update,
        (Write::Edit(None), author),
    )?;
    Ok(Settled::Now(SentBack {
        design_uid,
        written,
        read,
        now,
        restored,
    }))
}

/// Approve exactly the words `words` names in design `uid` as read at `base` — the operator's
/// alone. A selection that is exactly one span's text in `base` approves that span; any other makes
/// a span over it (naming the operator) and approves it in the same write. A selection crossing an
/// existing span's edge is refused rather than split: spans do not overlap.
///
/// # Errors
/// A non-operator approver, an unknown design, a token that is not one of its versions, words not in
/// that version or deleted since, a selection crossing a span's edge, or a database error.
pub fn approve_selection(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    words: &threads::Words,
    approver: &Approver,
) -> Result<SpanView> {
    if *approver != Approver::Operator {
        return Err(invalid(
            "approving a selection is the operator's — approve a span that names you instead",
        ));
    }
    let id = design_id(conn, uid)?;
    let version = Version::parse(base)?;
    let (now, _) = load(conn, id)?;
    let read = load_base(conn, id, &version, &now)?;
    let (s, e) = words.resolve(&read.text())?;
    for span in span_items(conn, id)? {
        let Some((a, b)) = read.range(&span.uid).filter(|(a, b)| a < b) else {
            continue;
        };
        if (a, b) == (s, e) {
            return approve(conn, meta, &span.uid, base, approver);
        }
        if a < e && s < b {
            return Err(invalid(format!(
                "the selection crosses the edge of the passage {} — select exactly its text to \
                 approve it, or only text outside every passage",
                quoted(&slice(&read.text(), a, b))
            )));
        }
    }
    let selected = read.ids(s, e);
    let written = span_over(
        conn,
        meta,
        uid,
        base,
        words,
        Reviewer::Operator,
        &approver.author(),
    )?;
    let span = written
        .span
        .ok_or_else(|| invalid("making the span over the selection wrote no span"))?;
    // The approval is made at the version the span was written in, so check here what `approve`'s
    // read-version rule would have: the span covers exactly the characters selected at `base`. A
    // word inserted inside the selection since would otherwise land in the span and be approved
    // unread (review round 1). Refused, the transaction takes the span back with it.
    let (after, _) = load(conn, id)?;
    let covered = after
        .range(&span)
        .map(|(a, b)| after.ids(a, b))
        .unwrap_or_default();
    if covered != selected {
        return Err(invalid(
            "the selected words changed after the version you read — re-read and select them again",
        ));
    }
    approve(conn, meta, &span, &written.version.token(), approver)
}

/// Tell a design's subscribers a span's state changed (`kind = "span"` on `design/<uid>`): an
/// approval or a staging writes item metadata and edges, not the document, so no `update` carries
/// it. Best effort, as [`publish`] is; `jkb undo` of either announces through [`announce_spans`]. A
/// task finishing (IMPLEMENTED) is not announced here — it is
/// derived from task status, which this module does not write — so a subscriber re-reads
/// `design.spans` on any message, and on a `gap`.
pub(crate) fn announce_span(
    conn: &Connection,
    meta: &WriteMeta,
    design: &str,
    span: &SpanView,
) -> Result<()> {
    announce(
        conn,
        meta,
        design,
        "span",
        json!({ "design": design, "span": span.uid, "state": span.state.as_str() }),
    )
}

/// Fold a design's updates into its snapshot. Versions older than the result can no longer be
/// edited against; a version read after it can.
///
/// # Errors
/// An unknown design, or a database error.
pub fn compact(conn: &Connection, meta: &WriteMeta, uid: &str) -> Result<Compacted> {
    let id = design_id(conn, uid)?;
    let (doc, version) = load(conn, id)?;
    compact_into(conn, meta, id, &doc, version.seq)
}

/// Store `doc` — the design through `through` — as its snapshot and delete the rows it covers.
fn compact_into(
    conn: &Connection,
    meta: &WriteMeta,
    id: ItemId,
    doc: &Crdt,
    through: i64,
) -> Result<Compacted> {
    let previous = snapshot_row(conn, id)?.map(|(seq, _)| seq);
    if through == 0 || previous.is_some_and(|p| p >= through) {
        return Ok(Compacted {
            through: previous.unwrap_or(through),
            removed: 0,
        });
    }
    conn.prepare_cached(
        "INSERT INTO design_snapshots (design_id, seq, state_v1) VALUES (?1, ?2, ?3)
         ON CONFLICT(design_id) DO UPDATE SET seq = excluded.seq, state_v1 = excluded.state_v1,
             created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
    )?
    .execute(params![id.get(), through, doc.encode_state()])?;
    let removed = conn
        .prepare_cached("DELETE FROM design_updates WHERE design_id = ?1 AND seq <= ?2")?
        .execute(params![id.get(), through])?;
    changelog::append(
        conn,
        meta,
        Op::Update,
        DESIGN_SNAPSHOTS,
        &id.get().to_string(),
        Some(&json!({ "seq": previous })),
        Some(&json!({ "seq": through, "removed": removed })),
    )?;
    Ok(Compacted { through, removed })
}

/// Past [`COMPACT_AT`] rows, fold all but the newest [`COMPACT_KEEP`] into the snapshot, so the
/// cost of rebuilding the document for a write stays bounded however long an editor types. What it
/// costs is the same as an operator's compaction, on older rows only: a version read before the
/// fold can no longer be edited against (re-read and retry), and an update folded away can no
/// longer be undone (refused by name, [`unrevertable`]).
fn compact_if_due(conn: &Connection, meta: &WriteMeta, id: ItemId) -> Result<()> {
    let (rows, newest): (i64, i64) = conn
        .prepare_cached(
            "SELECT COUNT(*), COALESCE(MAX(seq), 0) FROM design_updates WHERE design_id = ?1",
        )?
        .query_row([id.get()], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if rows <= COMPACT_AT {
        return Ok(());
    }
    let through = newest - COMPACT_KEEP;
    let doc = Crdt::new();
    load_into(conn, id, Some(through), &doc)?;
    compact_into(conn, meta, id, &doc, through)?;
    Ok(())
}

/// The spans an undo's changelog `entries` touch: a span item's metadata (its approval), or a
/// `stages` edge out of a span. Read **before** the inversion, while an inserted edge still exists;
/// [`announce_spans`] tells their designs' subscribers afterwards. Unreadable entries are skipped:
/// this is bookkeeping around the inversion, never what makes an undo fail.
///
/// # Errors
/// A database error.
pub(crate) fn spans_touched(conn: &Connection, entries: &[LogEntry]) -> Result<Vec<ItemId>> {
    let span_kind = |id: i64| -> Result<bool> {
        Ok(conn
            .prepare_cached("SELECT kind FROM items WHERE id = ?1")?
            .query_row([id], |r| r.get::<_, String>(0))
            .optional()?
            .is_some_and(|k| k == SPAN_KIND))
    };
    let mut out = Vec::new();
    for LogEntry {
        op,
        table,
        entity_id,
        before,
    } in entries
    {
        let src = if table == Entity::ITEMS.as_str() {
            entity_id.parse::<i64>().ok()
        } else if table == Entity::EDGES.as_str() && op == Op::Delete.as_str() {
            before
                .as_deref()
                .and_then(|b| serde_json::from_str::<Value>(b).ok())
                .filter(|b| b["type"] == EdgeType::Stages.as_str())
                .and_then(|b| b["src_item_id"].as_i64())
        } else if table == Entity::EDGES.as_str() {
            match entity_id.parse::<i64>() {
                Ok(row) => conn
                    .prepare_cached("SELECT src_item_id FROM edges WHERE id = ?1 AND type = ?2")?
                    .query_row(params![row, EdgeType::Stages.as_str()], |r| r.get(0))
                    .optional()?,
                Err(_) => None,
            }
        } else {
            None
        };
        if let Some(id) = src {
            if span_kind(id)? && !out.contains(&ItemId::new(id)) {
                out.push(ItemId::new(id));
            }
        }
    }
    Ok(out)
}

/// Announce each of `spans`' state now on its design's topic, as [`approve`] and [`stage`] do — what
/// `jkb undo` calls after reverting an approval or a staging, so an open editor redraws it. A span
/// gone, or one that no longer reads, is skipped.
///
/// # Errors
/// A database error from the announcement.
pub(crate) fn announce_spans(conn: &Connection, meta: &WriteMeta, spans: &[ItemId]) -> Result<()> {
    for id in spans {
        let uid: Option<String> = conn
            .prepare_cached("SELECT uid FROM items WHERE id = ?1 AND kind = ?2")?
            .query_row(params![id.get(), SPAN_KIND], |r| r.get(0))
            .optional()?;
        let Some(uid) = uid else { continue };
        let Ok((span, design, design_uid)) = span_item(conn, &uid) else {
            continue;
        };
        let Ok(now) = span_now(&crate::Conn::of(conn, meta), &span, design) else {
            continue;
        };
        announce_span(conn, meta, &design_uid, &now)?;
    }
    Ok(())
}

/// Why the update row `rowid` cannot be reverted, or `None` when it can — `undo`'s pre-flight.
///
/// # Errors
/// A database error.
pub(crate) fn unrevertable(conn: &Connection, rowid: i64) -> Result<Option<String>> {
    let exists: bool = conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM design_updates WHERE id = ?1)")?
        .query_row([rowid], |r| r.get(0))?;
    if !exists {
        return Ok(Some(format!(
            "design update {rowid} is gone — folded into its design's snapshot by a compaction, \
             or removed with its design — so what it changed can no longer be told apart from the \
             rest"
        )));
    }
    // A split's undo would put the text back as new characters, and the spans it moved back on
    // anchors that cover none of them: half a restore, with spans no one can approve again.
    let split: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM changelog WHERE entity_type = ?1 AND entity_id = ?2
                AND json_extract(after, '$.split') = 1)",
        )?
        .query_row(params![DESIGN_UPDATES.as_str(), rowid.to_string()], |r| {
            r.get(0)
        })?;
    Ok(split.then(|| {
        format!(
            "design update {rowid} split its design into child designs, and undo cannot put the \
             moved spans back on the words they covered (undone text is new text to the CRDT) — \
             so a split is not undone. To take one back, copy each child's text into the design \
             with `jkb design edit`, then span and approve it again"
        )
    }))
}

/// `jkb undo` of a design update: append a forward update that reverts it — deletes what it
/// inserted, puts back what it deleted — and delete nothing (D53.4). Returns 1 when it wrote one,
/// 0 when the update's effect was already gone.
///
/// **Undoing an edit needs no approval** (D53.5): the words it puts back are new characters, so in
/// approved text they read as a change — whose removed text equals its added text, which the one
/// rule reads as no change at all. For that the words must land inside the span they were taken
/// from, so the undo widens anchors by the edge rule as any write does ([`settle_anchors`]), merged
/// into its own row. It does nothing else a write does: no span is removed and no task noted,
/// because its row is stored unlogged (the `undo` marker is its record), and anything it logged in
/// the undo's own transaction would be what the next bare `jkb undo` took back (review round 1 of the
/// insertion split, whose split was logged there).
///
/// # Errors
/// A compacted update ([`unrevertable`]), or a database error.
pub(crate) fn revert_update(conn: &Connection, meta: &WriteMeta, rowid: i64) -> Result<usize> {
    if let Some(why) = unrevertable(conn, rowid)? {
        return Err(invalid(why));
    }
    let (design, bytes): (i64, Vec<u8>) = conn
        .prepare_cached("SELECT design_id, update_v1 FROM design_updates WHERE id = ?1")?
        .query_row([rowid], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let design = ItemId::new(design);
    let uid: String = conn
        .prepare_cached("SELECT uid FROM items WHERE id = ?1")?
        .query_row([design.get()], |r| r.get(0))?;
    let (doc, _) = load(conn, design)?;
    let items = span_items(conn, design)?;
    let before = overlaps(&doc, &items);
    let Some(revert) = doc.revert(&bytes)? else {
        return Ok(0);
    };
    // Read the result as every later reader will: rebuilt from the stored rows. The document the
    // revert ran in links each deleted item to the copy that put it back (`redone`), and resolves an
    // anchor on the deleted item to the copy — a link no update carries, so the same anchor read
    // from the table lands on the tombstone instead, and the words put back fall outside the span.
    let (doc, _) = load(conn, design)?;
    doc.apply(&revert)?;
    let (anchors, _) = settle_anchors(
        &crate::Conn::of(conn, meta),
        &doc,
        &items,
        &insertions(&revert)?,
        false,
    )?;
    let revert = match anchors {
        Some(a) => merge_updates(&revert, &a)?,
        None => revert,
    };
    refuse_new_overlaps(&doc, &items, &before).map_err(|e| {
        invalid(format!(
            "reverting design update {rowid} would put a span back over another written since \
             ({e}) — move or remove that span first"
        ))
    })?;
    // `jkb undo` is the operator's (the host CLI's), so the revert is the operator's write.
    store_row(
        conn,
        meta,
        design,
        &uid,
        &revert,
        Wrote::By(&Author::operator()),
    )?;
    Ok(1)
}

/// **Every table a design owns whose rows `jkb undo` of its creation must not cascade away**, as
/// `(table, design column)`. Each has a `txn_id` column naming the transaction that wrote the row —
/// that is how a later row is told from the creation's own, and a table without one does not belong
/// here. One line per table: a design-owned table a migration adds is one line here and is then held
/// to the rule with no other change. The names
/// are spliced into the query as identifiers, never values.
const DESIGN_OWNED: &[(&str, &str)] = &[
    ("design_updates", "design_id"),
    ("design_doc_targets", "design_id"),
    ("design_sources", "design_id"),
    ("design_history", "design_id"),
    ("design_self_approvals", "design_id"),
];

/// Why `jkb undo` of transaction `txn`'s insert of design `item` would lose later work, or `None`
/// (and `None` for an item that is not a design). Undoing the insert deletes the item, and
/// `ON DELETE CASCADE` takes every row of every [`DESIGN_OWNED`] table with it. So the undo is
/// refused while one of those tables holds a row a later transaction wrote — one not itself undone,
/// and not an `undo` (whose forward revert of an undone edit is no work of its own) — and while the
/// design has a compaction (`design_snapshots` has no `txn_id`, folds later rows into itself, and
/// is never undone). Asked by `undo`'s pre-flight for every `(insert, items)` entry. Design-only on
/// purpose; why is recorded in docs/foundation.md. It sits beside the row-level guard
/// (`undo::later_writer`), which refuses any entry while a later transaction has written the same
/// changelog key — the design's own `items` row included — but cannot see these cascade children,
/// which are keyed by `design_id` rather than by the design's row.
///
/// # Errors
/// A database error.
pub(crate) fn undo_would_lose(conn: &Connection, item: ItemId, txn: i64) -> Result<Option<String>> {
    let kind: Option<String> = conn
        .prepare_cached("SELECT kind FROM items WHERE id = ?1")?
        .query_row([item.get()], |r| r.get(0))
        .optional()?;
    if kind.as_deref() != Some(KIND) {
        return Ok(None);
    }
    // The permanent refusal first: undoing later work cannot clear a compaction, so naming a
    // transaction to undo instead would send the user to undo their own edits for nothing.
    if snapshot_row(conn, item)?.is_some() {
        return Ok(Some(
            "it created a design that has been compacted (`design_snapshots`): the compaction \
             folded later work into itself and is never undone, so the design keeps its creation"
                .to_owned(),
        ));
    }
    // The newest later transaction, the one `jkb undo` can take back next.
    for (table, column) in DESIGN_OWNED {
        let sql = format!(
            "SELECT t.txn_id FROM {table} t
              WHERE t.{column} = ?1 AND t.txn_id <> ?2 AND NOT {}
                AND NOT EXISTS (SELECT 1 FROM changelog x
                                 WHERE x.txn_id = t.txn_id AND x.op = 'undo')
              ORDER BY t.txn_id DESC LIMIT 1",
            crate::undo::undone_sql("t.txn_id")
        );
        let later: Option<i64> = conn
            .prepare_cached(&sql)?
            .query_row(params![item.get(), txn], |r| r.get(0))
            .optional()?;
        if let Some(later) = later {
            return Ok(Some(format!(
                "it created a design that transaction {later} has written `{table}` rows for \
                 since, and deleting the design would cascade them away — undo transaction \
                 {later} first"
            )));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod triage_tests;

#[cfg(test)]
mod finding_tests;

#[cfg(test)]
mod found_in_tests;

#[cfg(test)]
mod split_tests;

#[cfg(test)]
mod approve_requests_tests;

#[cfg(test)]
mod by_change_tests;
#[cfg(test)]
mod pushback_tests;

#[cfg(test)]
mod authorship_tests;

#[cfg(test)]
mod record_grant_tests;
