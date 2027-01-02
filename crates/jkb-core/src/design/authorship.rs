//! Who wrote a design's words, and which task they were written for (the strategy-held design edits
//! design, "Authorship" and "Design text writes name their task").
//!
//! **One record per stored update** (`design_authorship`, V041), written by the one writer of
//! `design_updates` ([`super::store_row`]) from the [`Author`] every writer must hand it. The row
//! holds the principal's label, the task, and the yrs id sets the update inserted and deleted — never
//! the Yjs client id, which a caller of `design.apply` chooses: a forged client id only adds the
//! forger as a co-author, and never removes one. A compaction folds update rows away but never these.
//!
//! **The passage check** ([`hold_write`]) is the engine's half of the task-keyed rule: the dispatch
//! (`jkb-api`'s `rbac::admit_design_write`) decides by the task's phase, the caller's role and the
//! task's strategy *whether* the caller may write the task's design text; only the engine sees which
//! words a write touches, so it holds a held author to its task's own passage.

use std::collections::HashSet;

use rusqlite::{params, Connection};
use yrs::updates::decoder::Decode as _;
use yrs::updates::encoder::Encode as _;
use yrs::{IdSet, ID};

use super::{crdt::Crdt, invalid, quoted, slice, span_items, stages_of, tree};
use crate::store::WriteMeta;
use crate::Result;
use jkb_types::ItemId;

/// Who writes a design update: the principal's label, the task the write is for, and whether the
/// writer is held to that task's passage (everyone but the operator).
///
/// Built only by [`Author::operator`] and [`Author::for_principal`], the dispatcher's — so every
/// writer of a design update names one, and the type, not a convention, makes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    label: String,
    task: Option<ItemId>,
    held: bool,
}

impl Author {
    /// The operator: never held, writing for no task.
    #[must_use]
    pub fn operator() -> Self {
        Self {
            label: "operator".to_owned(),
            task: None,
            held: false,
        }
    }

    /// A resolved principal, by its label (`operator`, `session:<id>`, `<type>@<agent>`,
    /// `grant:<n>`), the task its write names, and whether it is held to that task's passage —
    /// `false` only for the operator.
    #[must_use]
    pub fn for_principal(label: impl Into<String>, task: Option<ItemId>, held: bool) -> Self {
        Self {
            label: label.into(),
            task,
            held,
        }
    }

    /// The principal's label.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The task the write is for.
    #[must_use]
    pub const fn task(&self) -> Option<ItemId> {
        self.task
    }

    /// The task a held author is held to: `None` for the operator, and for a held author writing for
    /// no task (a designer the dispatch admitted without one), whose passage nothing narrows.
    #[must_use]
    pub const fn held_to(&self) -> Option<ItemId> {
        if self.held {
            self.task
        } else {
            None
        }
    }
}

fn encode(set: &IdSet) -> Vec<u8> {
    set.encode_v1()
}

fn decode(bytes: &[u8]) -> Result<IdSet> {
    IdSet::decode_v1(bytes).map_err(|e| invalid(format!("unreadable authorship id set: {e}")))
}

/// Record that `author` wrote update `update` as seq `seq` of `design`. Called by
/// [`super::store_row`] alone, for every row it stores, and once by a design's creation: seq 0,
/// nothing inserted, which is how the task a design was made for is recorded ([`created_for`]). A
/// design made before authorship was recorded has no seq-0 row, so no later edit can be mistaken for
/// its creation.
pub(super) fn record(
    conn: &Connection,
    meta: &WriteMeta,
    design: ItemId,
    seq: i64,
    author: &Author,
    update: Option<&[u8]>,
) -> Result<()> {
    let (inserted, deleted) = match update {
        Some(bytes) => {
            let u = yrs::Update::decode_v1(bytes)
                .map_err(|e| invalid(format!("not a Yjs v1 update: {e}")))?;
            (u.insertions(true), u.delete_set().clone())
        }
        None => (IdSet::new(), IdSet::new()),
    };
    conn.prepare_cached(
        "INSERT INTO design_authorship (design_id, seq, principal, task_id, inserted, deleted, txn_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        design.get(),
        seq,
        author.label,
        author.task.map(ItemId::get),
        encode(&inserted),
        encode(&deleted),
        meta.txn_id
    ])?;
    Ok(())
}

/// Record that update `seq` of `design` carries words moved from design `from`: for each `(old,
/// new)` pair, the new id is recorded as written by whoever wrote the old one, for the same task.
/// Words no row of `from` attributes stay unattributed. What a split's child body is recorded as,
/// so moving a section re-attributes none of its words.
pub(super) fn record_carried(
    conn: &Connection,
    meta: &WriteMeta,
    design: ItemId,
    seq: i64,
    from: ItemId,
    pairs: &[(ID, ID)],
) -> Result<()> {
    for row in rows(conn, from)? {
        let mut carried = IdSet::new();
        for (old, new) in pairs {
            if row.inserted.contains(old) {
                carried.insert(*new, 1);
            }
        }
        if super::crdt::no_ids(&carried) {
            continue;
        }
        conn.prepare_cached(
            "INSERT INTO design_authorship (design_id, seq, principal, task_id, inserted, deleted,
                                            txn_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            design.get(),
            seq,
            row.principal,
            row.task.map(ItemId::get),
            encode(&carried),
            encode(&IdSet::new()),
            meta.txn_id
        ])?;
    }
    Ok(())
}

/// One authorship row, decoded.
struct Row {
    principal: String,
    task: Option<ItemId>,
    inserted: IdSet,
    deleted: IdSet,
}

fn rows(conn: &Connection, design: ItemId) -> Result<Vec<Row>> {
    let mut stmt = conn.prepare_cached(
        "SELECT principal, task_id, inserted, deleted FROM design_authorship
          WHERE design_id = ?1 ORDER BY id",
    )?;
    let raw = stmt
        .query_map([design.get()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, Vec<u8>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raw.into_iter()
        .map(|(principal, task, ins, del)| {
            Ok(Row {
                principal,
                task: task.map(ItemId::new),
                inserted: decode(&ins)?,
                deleted: decode(&del)?,
            })
        })
        .collect()
}

fn meets(set: &IdSet, ids: &IdSet) -> bool {
    !super::crdt::no_ids(&set.intersect(ids))
}

/// Every principal whose update inserted or deleted one of `ids` in `design`, with the task it wrote
/// for, each pair once, in the order they first wrote. Text written before authorship was recorded
/// has no row, and no author.
///
/// # Errors
/// A database error, or a stored id set that does not decode.
pub fn authors(
    conn: &Connection,
    design: ItemId,
    ids: &IdSet,
) -> Result<Vec<(String, Option<ItemId>)>> {
    let mut out: Vec<(String, Option<ItemId>)> = Vec::new();
    for row in rows(conn, design)? {
        if meets(&row.inserted, ids) || meets(&row.deleted, ids) {
            let pair = (row.principal, row.task);
            if !out.contains(&pair) {
                out.push(pair);
            }
        }
    }
    Ok(out)
}

/// The authors of a change: every principal whose update inserted one of `added` or deleted one of
/// `removed`, with the task it wrote for, each pair once, in the order they first wrote. Whoever
/// once wrote a word that is now removed is not an author of its removal — the remover is.
///
/// # Errors
/// A database error, or a stored id set that does not decode.
pub fn change_authors(
    conn: &Connection,
    design: ItemId,
    added: &IdSet,
    removed: &IdSet,
) -> Result<Vec<(String, Option<ItemId>)>> {
    let mut out: Vec<(String, Option<ItemId>)> = Vec::new();
    for row in rows(conn, design)? {
        if meets(&row.inserted, added) || meets(&row.deleted, removed) {
            let pair = (row.principal, row.task);
            if !out.contains(&pair) {
                out.push(pair);
            }
        }
    }
    Ok(out)
}

/// The ids every update authored for `task` (or a task in its scope, [`TaskPassage::in_scope`]) inserted
/// into `design` — `deleted` too, with `with_deleted`.
fn written_for(
    conn: &crate::Conn<'_>,
    design: ItemId,
    task: ItemId,
    with_deleted: bool,
) -> Result<IdSet> {
    let mut out = IdSet::new();
    for row in rows(conn, design)? {
        let Some(t) = row.task else { continue };
        if t == task || in_scope(conn, task, t)? {
            out.merge_with(row.inserted);
            if with_deleted {
                out.merge_with(row.deleted);
            }
        }
    }
    Ok(out)
}

/// The designs made for `task` or a task in its scope: those whose creation row (seq 0, [`record`])
/// names it.
fn created_for(conn: &crate::Conn<'_>, task: ItemId) -> Result<Vec<ItemId>> {
    let mut stmt = conn.prepare_cached(
        "SELECT design_id, task_id FROM design_authorship WHERE seq = 0 AND task_id IS NOT NULL",
    )?;
    let found = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (design, t) in found {
        let t = ItemId::new(t);
        if t == task || in_scope(conn, task, t)? {
            out.push(ItemId::new(design));
        }
    }
    Ok(out)
}

/// The designs that are `task`'s to write: the design its nearest plan step belongs to, every design
/// made for it ([`created_for`]), every design nested under one of those, and every design granted
/// to it as a record edit ([`super::record_grant::granted_for`]) — exactly that design, never its
/// descendants or its parent, since the grant names the design that holds the passage.
///
/// # Errors
/// A database error.
pub fn designs_of_task(conn: &crate::Conn<'_>, task: ItemId) -> Result<Vec<ItemId>> {
    let mut out = placed_designs(conn, task)?;
    for granted in super::record_grant::granted_for(conn, task)? {
        if !out.contains(&granted) {
            out.push(granted);
        }
    }
    Ok(out)
}

/// [`designs_of_task`] without the record-edit grants: the designs that are the task's by where it
/// sits and what was made for it, each with the designs nested under it.
fn placed_designs(conn: &crate::Conn<'_>, task: ItemId) -> Result<Vec<ItemId>> {
    let mut roots: Vec<ItemId> = created_for(conn, task)?;
    if let Some((design, _)) = home_of(conn, task)? {
        roots.push(design);
    }
    let mut out = Vec::new();
    for root in roots {
        if !out.contains(&root) {
            out.push(root);
        }
        for (d, _) in tree::descendants(conn, root)? {
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    Ok(out)
}

/// The ids of the approved words of `design` (in `doc`): every word some span's approval attests,
/// whatever the span's state (APPROVED, STAGED or IMPLEMENTED alike). What a record-edit grant lets a
/// held author replace or remove — as a pending change its span's reviewer settles.
fn approved_in(conn: &crate::Conn<'_>, design: ItemId) -> Result<IdSet> {
    let mut out = IdSet::new();
    for span in span_items(conn, design)? {
        if let Some(attested) = span.attested() {
            out.merge_with(Crdt::attested_words(&attested));
        }
    }
    Ok(out)
}

/// The ids of the words of `design` (in `doc`) inside a span staged into `task`'s plan step.
fn staged_for(conn: &crate::Conn<'_>, design: ItemId, doc: &Crdt, task: ItemId) -> Result<IdSet> {
    let mut out = IdSet::new();
    let Some((_, Some(step))) = home_of(conn, task)? else {
        return Ok(out);
    };
    for span in span_items(conn, design)? {
        if !stages_of(conn, span.id)?.iter().any(|(s, _)| *s == step) {
            continue;
        }
        if let Some((a, b)) = doc.range(&span.uid) {
            for id in doc.ids(a, b) {
                out.insert(id, 1);
            }
        }
    }
    Ok(out)
}

/// What a held author's passage checks and the self-approval rule ask of the tasks above design:
/// where a task's plan home is, which tasks are in a task's scope, and the self-approval policy of
/// a task's strategy. Work answers it.
pub trait TaskPassage: Sync {
    /// The design and plan step a task is homed under, nearest first: `None` for a task in no plan.
    ///
    /// # Errors
    /// A database error.
    fn home_of(
        &self,
        conn: &crate::Conn<'_>,
        task: ItemId,
    ) -> Result<Option<(ItemId, Option<ItemId>)>>;

    /// Whether `target` is in `scope`'s scope: itself, a subtask or a finding of it.
    ///
    /// # Errors
    /// A database error.
    fn in_scope(&self, conn: &crate::Conn<'_>, scope: ItemId, target: ItemId) -> Result<bool>;

    /// The repository a task belongs to, `None` for a task under none.
    ///
    /// # Errors
    /// A database error.
    fn repo_of_task(&self, conn: &crate::Conn<'_>, task: ItemId) -> Result<Option<String>>;

    /// The self-approval policy of `task`'s strategy (the default strategy's for `None`), with the
    /// strategy's name.
    ///
    /// # Errors
    /// A database error.
    fn self_approval(
        &self,
        conn: &crate::Conn<'_>,
        task: Option<ItemId>,
    ) -> Result<(jkb_types::SelfApproval, String)>;
}

/// The task-passage slot, which design declares and work fills. **Absent, it fails closed:** no
/// task has a plan home, a task's scope is itself alone (a held author keeps only the designs
/// created for or granted to its own task), no task has a repository (so no record edit is
/// granted), and every self-approval is refused, named "no workflow registered".
pub static TASK_PASSAGE: crate::extension::Slot<dyn TaskPassage> =
    crate::extension::Slot::new("task_passage");

/// [`TaskPassage::home_of`], or `None` with no provider.
fn home_of(conn: &crate::Conn<'_>, task: ItemId) -> Result<Option<(ItemId, Option<ItemId>)>> {
    match conn.registry().get(&TASK_PASSAGE) {
        Some(passage) => passage.home_of(conn, task),
        None => Ok(None),
    }
}

/// [`TaskPassage::repo_of_task`], or `None` with no provider.
pub(super) fn repo_of_task(conn: &crate::Conn<'_>, task: ItemId) -> Result<Option<String>> {
    match conn.registry().get(&TASK_PASSAGE) {
        Some(passage) => passage.repo_of_task(conn, task),
        None => Ok(None),
    }
}

/// [`TaskPassage::in_scope`], or `scope == target` with no provider.
pub(super) fn in_scope(conn: &crate::Conn<'_>, scope: ItemId, target: ItemId) -> Result<bool> {
    match conn.registry().get(&TASK_PASSAGE) {
        Some(passage) => passage.in_scope(conn, scope, target),
        None => Ok(scope == target),
    }
}

/// The uid of a design, for a refusal.
fn uid_of(conn: &Connection, design: ItemId) -> Result<String> {
    Ok(crate::item::get(conn, design)?
        .map(|m| m.uid)
        .unwrap_or_default())
}

/// Hold `author`'s write to `design` to its task's own design: refused when the author is held to a
/// task whose designs ([`designs_of_task`]) do not include it. Asked by every text write before it
/// reads anything else, and by span making.
///
/// # Errors
/// A design that is not the task's, or a database error.
pub fn hold_design(conn: &crate::Conn<'_>, design: ItemId, author: &Author) -> Result<()> {
    let Some(task) = author.held_to() else {
        return Ok(());
    };
    if designs_of_task(conn, task)?.contains(&design) {
        return Ok(());
    }
    let task_uid = crate::item::get(conn, task)?
        .map(|m| m.uid)
        .unwrap_or_default();
    Err(invalid(format!(
        "{} is held to {task_uid}, and {} is not its design: a task's design is the design of its \
         sprint, one made for it or granted to it as a record edit, or one nested under the first \
         two",
        author.label,
        uid_of(conn, design)?
    )))
}

/// Hold `author`'s restructuring of `design` (nesting it, or nesting another under it) to the
/// designs that are its task's by placement: a design the task holds only by a record-edit grant is
/// refused. The grant admits that one design's text, never its place in the tree — nesting it under
/// the task's own design would bring every design under it into the task's reach.
///
/// # Errors
/// A design that is not the task's by placement, or a database error.
pub fn hold_structure(conn: &crate::Conn<'_>, design: ItemId, author: &Author) -> Result<()> {
    hold_design(conn, design, author)?;
    let Some(task) = author.held_to() else {
        return Ok(());
    };
    if placed_designs(conn, task)?.contains(&design) {
        return Ok(());
    }
    Err(invalid(format!(
        "{} holds {} only as a record edit, which admits its text and not its place among designs: \
         the operator or the coordinator moves it",
        author.label,
        uid_of(conn, design)?
    )))
}

/// Hold the words a held author's write replaces or removes (`targeted`, ids in `doc`, read in
/// `text`) to its task: each one written for the task, inside a span staged into its plan step, or —
/// in a design granted to the task as a record edit ([`super::record_grant`]) — approved
/// ([`approved_in`]). Replacing approved words writes an ordinary pending change, which the span's
/// reviewer settles. Anything else — another task's pending words, unattributed and unapproved ones,
/// unstaged ones outside a grant — is refused, naming the quote. An insertion is no targeted word,
/// and may go anywhere in the task's design.
///
/// # Errors
/// A targeted word that is not the task's, or a database error.
pub(super) fn hold_targeted(
    conn: &crate::Conn<'_>,
    design: ItemId,
    author: &Author,
    (doc, text): (&Crdt, &str),
    targeted: &[ID],
) -> Result<()> {
    let Some(task) = author.held_to() else {
        return Ok(());
    };
    if targeted.is_empty() {
        return Ok(());
    }
    let mine = written_for(conn, design, task, false)?;
    let staged = staged_for(conn, design, doc, task)?;
    let approved = if super::record_grant::granted_for(conn, task)?.contains(&design) {
        approved_in(conn, design)?
    } else {
        IdSet::new()
    };
    let foreign: HashSet<ID> = targeted
        .iter()
        .filter(|id| !mine.contains(id) && !staged.contains(id) && !approved.contains(id))
        .copied()
        .collect();
    if foreign.is_empty() {
        return Ok(());
    }
    Err(invalid(format!(
        "{} is held to its task's passage, and {} is not its task's: it was written for another \
         task, or before authorship was recorded, and is neither staged into this task's sprint \
         nor approved text of a design granted to it as a record edit — insert beside it instead, \
         and the reviewer settles the change",
        author.label,
        quoted(&words_of(doc, text, &foreign))
    )))
}

/// Hold a held author's retraction of a change (its `ids`, added and removed) to its task: every
/// word must have been inserted or deleted by an update authored for it.
///
/// # Errors
/// A change not authored for the task, or a database error.
pub(super) fn hold_retraction(
    conn: &crate::Conn<'_>,
    design: ItemId,
    author: &Author,
    ids: &IdSet,
    what: &str,
) -> Result<()> {
    let Some(task) = author.held_to() else {
        return Ok(());
    };
    let mine = written_for(conn, design, task, true)?;
    if super::crdt::no_ids(&ids.diff(&mine)) {
        return Ok(());
    }
    Err(invalid(format!(
        "{} is held to its task, and may retract only a change written for it — {what} was not",
        author.label
    )))
}

/// The text of the visible words among `ids`, in text order, for a refusal.
fn words_of(doc: &Crdt, text: &str, ids: &HashSet<ID>) -> String {
    let len = super::crdt::utf16_len(text).unwrap_or(0);
    let all = doc.ids(0, len);
    let mut out = String::new();
    for (i, id) in all.iter().enumerate() {
        if ids.contains(id) {
            let i = u32::try_from(i).unwrap_or(u32::MAX);
            out.push_str(&slice(text, i, i.saturating_add(1)));
        }
    }
    out
}
