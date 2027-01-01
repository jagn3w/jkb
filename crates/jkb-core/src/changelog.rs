//! Append-only audit log. Every mutation records a before/after row grouped by
//! `txn_id`, which is the source of truth for `undo` (added in Section 4B).
//!
//! ## The table a mutation names is a **type**, not a string
//!
//! [`Entity`] is a typed reference to a spec whose fields are all required, and [`write`] refuses
//! one the connection's registry does not hold. Together they make one recurring defect
//! unrepresentable: a new table reaching the schema and a writer,
//! while [`crate::undo`] is never told how an insert into it comes back. That omission used to be
//! silent and *worse than a crash* — `undo_last` skipped any transaction containing an insert it
//! could not invert, so a bare `jkb undo` after the new command walked past it and reverted
//! somebody's older transaction instead, deleting the wrong rows and reporting success.
//!
//! It happened repeatedly — `containment` reached the schema without reaching the list, and
//! `branch_records` after it — because the enforcement was procedural: every future author of a
//! table had to remember a list in another module. Now they cannot write the string at all. An
//! [`Entity`] is a typed reference to an [`EntitySpec`] `static`, whose fields — every one
//! required, so a new table does not compile until it says how an insert into it comes back and
//! how each other op is inverted — are the whole undo policy for the table. The spec is listed in
//! its owner's `Extension::entities`, the registry is built from those lists, and [`write`]
//! refuses an entity the connection's registry does not hold, and an `insert` for a table whose
//! answer is [`InsertInverse::Never`] — so a wrong decision fails loudly at the new writer's first
//! write rather than quietly at some later undo.
//! `undo` itself now **refuses** anything it cannot invert rather than skipping it, so the worst a
//! gap here can still cost is a refusal; these checks exist to make that refusal land on the
//! author rather than on a user.
//!
//! ## The op is **derived**, never chosen
//!
//! Typing the entity left the other half — the op, which is what actually selects the inverse — a
//! free string each call site had to get right, and four upserts got it wrong: `view::save`,
//! `placement::place`, `binding::set` and `tag::apply` each logged `insert` for a statement whose
//! `ON CONFLICT` arm updates a row that existed before the transaction. `undo` then took
//! [`InsertInverse::DeleteRow`] and deleted it — a re-saved view, a mirror placement an ordinary
//! file sync had merely re-written — and reported success.
//!
//! So a row-writing mutation calls [`upsert`], which derives `insert` or `update` from the
//! before-state it is handed, and [`append`] **refuses** the op `insert` outright. A call site
//! cannot choose the wrong op because it no longer chooses one; what it supplies instead is the
//! fact `undo` actually needs, which is whether there was anything there before.
//!
//! …and where an op *is* still chosen — `delete`, the three claim ops — it is [`Op`], a closed
//! set, for the reason [`Entity`] is. Both halves of the pair the undo policy keys on were free
//! strings once, and a mistyped table literal did more than lose that table's
//! inverse: `check_restorable`'s gate runs through the same lookup, so it silently switched off
//! the write-time before-state validation for that table as well. Neither literal exists now.
//! The set is closed at the **writer** only: a row written by a newer binary can still name an op
//! this build does not know, and `undo` reads that back as a string and refuses it by name.

use rusqlite::{params, Connection};
use serde_json::Value;

use crate::store::WriteMeta;
use crate::{Error, Result};

/// What a changelog entry says was done — the **other** half of the pair that selects an inverse,
/// and a closed set for the same reason [`Entity`] is.
///
/// The undo policy keys on `(op, table)`, and both were free strings once: a mistyped op
/// literal compiled, matched nothing, and surfaced months later as "no inverse for it" on a
/// user's undo — while a mistyped *table* literal additionally switched off `check_restorable`
/// for that table, because its gate runs through the same lookup. Neither is expressible now.
///
/// The set is closed at the writer, not at the reader. A row written by a **newer** binary can
/// still name an op this build does not know, exactly as it can name an unknown table, and
/// [`crate::undo`] reads those back as strings and refuses them by name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    /// A row this transaction created. The one op whose inverse is a bare `DELETE`, and therefore
    /// the one that needs [`EntitySpec::insert_inverse`]'s answer.
    ///
    /// Written only by [`upsert`], from a before-state; [`append`] refuses it. See the module doc.
    Insert,
    /// A write that changed a row which already existed.
    Update,
    /// A row this transaction removed.
    Delete,
    /// A task claimed by an agent (`claim::claim`) — an `items` update, logged under its own op so
    /// the audit log distinguishes taking work from editing it.
    Claim,
    /// A claim given back by its owner.
    Release,
    /// A claim taken back from an owner that no longer exists.
    Reclaim,
    /// The marker recording that a transaction was reverted. Never inverted: undoing an undo is
    /// not something [`crate::undo`] does.
    Undo,
}

impl Op {
    /// Every op, in declaration order. Listed once and read by both [`Self::parse`] and the
    /// round-trip test, so neither can be a variant short of the other.
    pub const ALL: &'static [Self] = &[
        Self::Insert,
        Self::Update,
        Self::Delete,
        Self::Claim,
        Self::Release,
        Self::Reclaim,
        Self::Undo,
    ];

    /// The string stored in `changelog.op`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Claim => "claim",
            Self::Release => "release",
            Self::Reclaim => "reclaim",
            Self::Undo => "undo",
        }
    }

    /// The op a stored string names, or `None` for one this binary does not know.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|op| op.as_str() == name)
    }
}

/// A table a mutation may be recorded against: a typed reference to the table's [`EntitySpec`].
///
/// A call site names a Rust path — [`Entity::ITEMS`], `design::DESIGN_UPDATES` — never a string,
/// so a typo'd table does not compile. Two entities are equal when they point at the **same**
/// spec `static`; `entity_type` in the `changelog` table is [`Entity::as_str`], the spec's table
/// name, so the stored form is unchanged and older rows still resolve.
///
/// A stored name is resolved back through the connection's registry
/// ([`crate::Registry::entity`]), which holds exactly the entities its extensions list — so a
/// row naming a table this database's extensions do not own reads as unknown and is refused,
/// never guessed at.
#[derive(Clone, Copy)]
pub struct Entity(&'static EntitySpec);

impl PartialEq for Entity {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for Entity {}

impl std::fmt::Debug for Entity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Entity").field(&self.0.table).finish()
    }
}

impl Entity {
    /// The entity `spec` describes. `spec` must be a `static`, listed in its owner's
    /// `Extension::entities`: identity is the spec's address, and [`write`] refuses an entity the
    /// connection's registry does not hold.
    #[must_use]
    pub const fn new(spec: &'static EntitySpec) -> Self {
        Self(spec)
    }

    /// The spec this entity points at.
    #[must_use]
    pub fn spec(self) -> &'static EntitySpec {
        self.0
    }

    /// The table name, which is exactly what is stored in `changelog.entity_type`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.0.table
    }

    /// How an `insert` against this table is undone.
    #[must_use]
    pub fn insert_inverse(self) -> InsertInverse {
        self.0.insert_inverse
    }

    /// `items`.
    pub const ITEMS: Self = Self(&ITEMS);
    /// `namespaces`.
    pub const NAMESPACES: Self = Self(&NAMESPACES);
    /// `placements`.
    pub const PLACEMENTS: Self = Self(&PLACEMENTS);
    /// `edges`.
    pub const EDGES: Self = Self(&EDGES);
    /// `tag_defs`.
    pub const TAG_DEFS: Self = Self(&TAG_DEFS);
    /// `tag_applications`.
    pub const TAG_APPLICATIONS: Self = Self(&TAG_APPLICATIONS);
    /// `bindings`.
    pub const BINDINGS: Self = Self(&BINDINGS);
    /// `mounts`.
    pub const MOUNTS: Self = Self(&MOUNTS);
    /// `blobs`.
    pub const BLOBS: Self = Self(&BLOBS);
    /// `ingestions`.
    pub const INGESTIONS: Self = Self(&INGESTIONS);
    /// `containment`.
    pub const CONTAINMENT: Self = Self(&CONTAINMENT);
    /// `sync_state`, keyed by file uri.
    pub const SYNC_STATE: Self = Self(&SYNC_STATE);
    /// `undo` markers, whose `entity_id` is the reverted transaction's id.
    pub const CHANGELOG: Self = Self(&CHANGELOG);
}

/// Everything the changelog and `undo` need to know about one table, stated once, where the
/// table's owner declares it. Every field is required: a new table does not compile until it has
/// said how each of its ops comes back.
pub struct EntitySpec {
    /// The table's name in the live schema — written once, here. It must be one of its owner's
    /// tables, which the open checks against the schema.
    pub table: &'static str,
    /// How an `insert` into the table is undone.
    pub insert_inverse: InsertInverse,
    /// How every other op on the table is undone, at most one entry per op and never
    /// [`Op::Insert`] (that is [`EntitySpec::insert_inverse`]). An op not listed has no inverse,
    /// and `undo` refuses a transaction holding one, by name.
    pub inverses: &'static [(Op, Inverse)],
    /// Whether a bare `jkb undo` may select a transaction for its entries on this table.
    pub selection: Selection,
    /// The ops on this table that are not the user's work — bookkeeping riding along with it.
    /// A transaction of nothing else is never "the last change", and such an entry never makes
    /// its transaction refusable.
    pub bookkeeping: &'static [Op],
}

/// Whether a bare `jkb undo` may choose a transaction for the entries of a table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Selection {
    /// The ordinary answer: an entry here is the user's work, and its transaction can be the last
    /// change.
    Work,
    /// A bare `jkb undo` reaches **past** a transaction with an entry here, although the entry is
    /// still work: `jkb undo <txn>` naming it refuses it by name. For tables written by
    /// transactions the user did not choose — a run request expired by another session, a CI
    /// verdict the host poller recorded — which would otherwise become "the last change" and be
    /// refused over and over while the user's real last change stood behind them.
    PassedOver,
}

/// How `undo` reverses an op other than `insert` on a table.
#[derive(Clone, Copy)]
pub enum Inverse {
    /// Write the `before` object's fields back to the columns they name, keyed on `entity_id` as a
    /// rowid. The generic answer for a write that changed an existing row: what a writer already
    /// has to supply — the values that were there before — *is* the inverse.
    Columns,
    /// Put a deleted row back, from the columns `before` names — which must be **every** column of
    /// the table, because there is no surviving row for the unnamed ones to keep their values in.
    ReinsertRow,
    /// A hand-written inverse, for a before-state that is not a plain column map or a row keyed by
    /// something `entity_id` does not hold.
    Custom(&'static CustomInverse),
}

impl PartialEq for Inverse {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Columns, Self::Columns) | (Self::ReinsertRow, Self::ReinsertRow) => true,
            (Self::Custom(a), Self::Custom(b)) => std::ptr::eq(*a, *b),
            _ => false,
        }
    }
}

impl Eq for Inverse {}

impl std::fmt::Debug for Inverse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Columns => f.write_str("Columns"),
            Self::ReinsertRow => f.write_str("ReinsertRow"),
            Self::Custom(c) => write!(f, "Custom({})", c.name),
        }
    }
}

/// A hand-written inverse: how one kind of entry is put back, when no generic inverse can.
///
/// It gets the engine's judgement of a restore: an `apply` that changes zero rows is a refusal,
/// never "reverted 0 change(s)" — unless it says otherwise ([`CustomInverse::zero_is_honest`]).
pub struct CustomInverse {
    /// The inverse's name, for messages.
    pub name: &'static str,
    /// Apply the inverse to one entry, returning the rows it changed — never zero for a restore
    /// that happened.
    pub apply: fn(&crate::Conn<'_>, &WriteMeta, &LogEntry) -> Result<usize>,
    /// What of its row the inverse writes, which `undo`'s later-writer guard compares.
    pub overlap: Overlap,
    /// Whether the entry's `entity_id` must be a row id: checked before anything is attempted, so a
    /// corrupt key is refused naming the entry.
    pub rowid_key: bool,
    /// Whether an `apply` that changes zero rows is an honest answer: the state the inverse
    /// promises already holds, as for a delete whose row is already gone. `false` for every
    /// restore, so its zero is a refusal; `true` only where "nothing left to do" is a state the
    /// inverse can name (design's revert of an update whose effect is already undone).
    pub zero_is_honest: bool,
}

/// What of a row an inverse writes, for the guard that refuses an undo while a later transaction
/// has changed the same thing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Overlap {
    /// The whole row.
    Row,
    /// Only the columns the entry's before-state names.
    Columns,
}

/// One changelog entry, as `undo` reads it back: strings, because a row written by a newer binary
/// can name an op or a table this one does not know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// `changelog.op`.
    pub op: String,
    /// `changelog.entity_type`.
    pub table: String,
    /// `changelog.entity_id`.
    pub entity_id: String,
    /// `changelog.before`, as its JSON text.
    pub before: Option<String>,
}

impl LogEntry {
    /// The entry's key as a row id.
    ///
    /// # Errors
    /// A validation error when the key is not an integer.
    pub fn rowid(&self) -> Result<i64> {
        self.entity_id.parse::<i64>().map_err(|_| {
            jkb_types::Error::Validation(format!("bad entity id '{}'", self.entity_id)).into()
        })
    }

    /// The before-state, parsed; `what` names it in the refusal for unreadable JSON.
    ///
    /// # Errors
    /// A validation error when the before-state is not JSON.
    pub fn snapshot(&self, what: &str) -> Result<Option<Value>> {
        self.before
            .as_deref()
            .map(|b| {
                serde_json::from_str(b).map_err(|e| {
                    Error::from(jkb_types::Error::Validation(format!(
                        "unreadable {what} in changelog: {e}"
                    )))
                })
            })
            .transpose()
    }

    /// The before-state, which this entry's inverse cannot run without.
    ///
    /// An absent before-state is a refusal, not an empty restore: an inverse that restored nothing
    /// and answered zero would let `undo` mark the transaction undone with the row left as it was.
    ///
    /// # Errors
    /// A validation error when the before-state is absent or unreadable.
    pub fn required(&self, what: &str) -> Result<Value> {
        self.snapshot(what)?.ok_or_else(|| {
            Error::from(jkb_types::Error::Validation(format!(
                "reversing `{}` on `{}` needs the {what} it was logged with, and this entry has none",
                self.op, self.table
            )))
        })
    }
}

/// How [`crate::undo`] reverses an `insert` recorded against a table.
///
/// The variants are the whole decision a new table has to make, and it is made **once**, in its
/// [`EntitySpec::insert_inverse`], rather than by remembering to append to a list.
#[derive(Clone, Copy)]
pub enum InsertInverse {
    /// `DELETE FROM <table> WHERE rowid = ?`, with `entity_id` the row's rowid. The ordinary
    /// answer, and the reason `entity_id` is a rowid nearly everywhere.
    DeleteRow,
    /// Nothing writes an `insert` here, so there is no inverse to have. [`write`] refuses one,
    /// which is what turns a future writer's wrong assumption into an immediate, named failure
    /// instead of a bare `jkb undo` silently reverting an unrelated transaction.
    ///
    /// Every current member is keyed by something that is **not** a rowid — a file uri, a
    /// transaction id, a content hash — so the generic inverse would address the wrong row
    /// entirely. What each owes instead differs, and the answer is in its spec's `inverses`
    /// rather than restated here:
    ///
    ///  * [`Entity::SYNC_STATE`] is logged as an `update` and inverted by hand (`undo`'s
    ///    `SyncStateRow`), because a sync transaction's journal row must rewind with the items it
    ///    describes.
    ///  * [`Entity::CHANGELOG`] carries `undo` markers. Its spec lists no `undo` inverse at all,
    ///    so it is deliberately never inverted — undoing an undo is not something `undo` does.
    ///  * [`Entity::BLOBS`] is content-addressed and has no changelogged writer at all
    ///    (`blob::store` is a dedupe `INSERT OR IGNORE`: the same hash is always the same bytes,
    ///    so there is nothing to take back). The first author to changelog one will reach for the
    ///    hash as `entity_id`, which is what makes `DeleteRow` the wrong declared answer — it
    ///    would compile, ship, and fail at some user's `jkb undo` with "bad entity id" instead of
    ///    on that author's first write.
    Never,
    /// The insert is logged — it is the audit record — and `jkb undo` refuses it by name.
    ///
    /// For a record of something done outside the database: a run request asked the operator to
    /// run a command, and deleting the row would neither un-run it nor un-ask it, only erase the
    /// evidence that it was asked. Unlike [`InsertInverse::Never`], writing the insert is fine;
    /// unlike [`InsertInverse::DeleteRow`], nothing inverts it, so [`crate::undo`] refuses the
    /// transaction.
    Irreversible,
    /// A hand-written inverse. Design's update log is the one today: a design update is reverted
    /// by appending a **new** row that reverts it, and nothing is deleted (design D53.4), because
    /// every peer that merged the row still holds it.
    Custom(&'static CustomInverse),
}

impl PartialEq for InsertInverse {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::DeleteRow, Self::DeleteRow)
            | (Self::Never, Self::Never)
            | (Self::Irreversible, Self::Irreversible) => true,
            (Self::Custom(a), Self::Custom(b)) => std::ptr::eq(*a, *b),
            _ => false,
        }
    }
}

impl Eq for InsertInverse {}

impl std::fmt::Debug for InsertInverse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DeleteRow => f.write_str("DeleteRow"),
            Self::Never => f.write_str("Never"),
            Self::Irreversible => f.write_str("Irreversible"),
            Self::Custom(c) => write!(f, "Custom({})", c.name),
        }
    }
}

/// A kernel spec: every field stated, with the generic undo policy's usual answers.
macro_rules! kernel_entity {
    ($(#[$attr:meta])* $name:ident, $table:literal, $insert:expr, [$($inverse:expr),* $(,)?], [$($bookkeeping:expr),* $(,)?]) => {
        $(#[$attr])*
        pub(crate) static $name: EntitySpec = EntitySpec {
            table: $table,
            insert_inverse: $insert,
            inverses: &[$($inverse),*],
            selection: Selection::Work,
            bookkeeping: &[$($bookkeeping),*],
        };
    };
}

kernel_entity!(
    /// Items. The claim ops write `items` columns like any other write; naming them keeps `jkb
    /// undo` after a `jkb task start` working instead of refusing on the claim that came with it.
    /// An item delete carries a whole cascade snapshot, put back by hand.
    ITEMS,
    "items",
    InsertInverse::DeleteRow,
    [
        (Op::Delete, Inverse::Custom(&crate::undo::ITEM_SNAPSHOT)),
        (Op::Update, Inverse::Columns),
        (Op::Claim, Inverse::Columns),
        (Op::Release, Inverse::Columns),
        (Op::Reclaim, Inverse::Columns),
    ],
    []
);
kernel_entity!(
    /// Namespaces.
    NAMESPACES,
    "namespaces",
    InsertInverse::DeleteRow,
    [(Op::Update, Inverse::Columns), (Op::Delete, Inverse::ReinsertRow)],
    []
);
kernel_entity!(
    /// Placements.
    PLACEMENTS,
    "placements",
    InsertInverse::DeleteRow,
    [(Op::Update, Inverse::Columns), (Op::Delete, Inverse::ReinsertRow)],
    []
);
kernel_entity!(
    /// Edges: a weight update is put back by hand.
    EDGES,
    "edges",
    InsertInverse::DeleteRow,
    [
        (Op::Update, Inverse::Custom(&crate::undo::EDGE_WEIGHT)),
        (Op::Delete, Inverse::ReinsertRow),
    ],
    []
);
kernel_entity!(
    /// Facet definitions. `tag::rename_facet` rewrites `tag_defs.facet` and every application's,
    /// one logged entry per row.
    TAG_DEFS,
    "tag_defs",
    InsertInverse::DeleteRow,
    [(Op::Update, Inverse::Columns)],
    []
);
kernel_entity!(
    /// Tag applications.
    TAG_APPLICATIONS,
    "tag_applications",
    InsertInverse::DeleteRow,
    [(Op::Update, Inverse::Columns), (Op::Delete, Inverse::ReinsertRow)],
    []
);
kernel_entity!(
    /// Bindings.
    BINDINGS,
    "bindings",
    InsertInverse::DeleteRow,
    [(Op::Update, Inverse::Columns)],
    []
);
kernel_entity!(
    /// Mounts. `jkb mount create` doubles as the update command, so an update puts the previous
    /// configuration back by hand; retiring a serializer deletes mounts, and they come back with it.
    MOUNTS,
    "mounts",
    InsertInverse::DeleteRow,
    [
        (Op::Update, Inverse::Custom(&crate::undo::MOUNT_CONFIG)),
        (Op::Delete, Inverse::ReinsertRow),
    ],
    []
);
kernel_entity!(
    /// Blobs: content-addressed, with no changelogged writer.
    BLOBS,
    "blobs",
    InsertInverse::Never,
    [],
    []
);
kernel_entity!(
    /// Ingestions.
    INGESTIONS,
    "ingestions",
    InsertInverse::DeleteRow,
    [(Op::Update, Inverse::Columns)],
    []
);
kernel_entity!(
    /// Containment. Re-parenting is an upsert on the child, so an update puts the previous container
    /// back by hand; `containment::uncontain` deletes a row, re-inserted whole.
    CONTAINMENT,
    "containment",
    InsertInverse::DeleteRow,
    [
        (Op::Update, Inverse::Custom(&crate::undo::CONTAINMENT_ROW)),
        (Op::Delete, Inverse::ReinsertRow),
    ],
    []
);
kernel_entity!(
    /// The sync journal, keyed by file uri. Its update is inverted by hand, so a sync
    /// transaction's journal rewinds with its items — and is bookkeeping, not the user's change,
    /// on its own. A retired serializer's journal rows come back with it.
    SYNC_STATE,
    "sync_state",
    InsertInverse::Never,
    [
        (Op::Update, Inverse::Custom(&crate::undo::SYNC_STATE_ROW)),
        (Op::Delete, Inverse::ReinsertRow),
    ],
    [Op::Update]
);
kernel_entity!(
    /// `undo` markers, keyed by the reverted transaction's id: never inverted, and bookkeeping.
    CHANGELOG,
    "changelog",
    InsertInverse::Never,
    [],
    [Op::Undo]
);

/// The kernel's entities, which its `Extension::entities` lists.
pub(crate) static KERNEL_ENTITIES: [&EntitySpec; 13] = [
    &ITEMS,
    &NAMESPACES,
    &PLACEMENTS,
    &EDGES,
    &TAG_DEFS,
    &TAG_APPLICATIONS,
    &BINDINGS,
    &MOUNTS,
    &BLOBS,
    &INGESTIONS,
    &CONTAINMENT,
    &SYNC_STATE,
    &CHANGELOG,
];

/// Refuse an entry `undo` could not honour, at the moment it is written.
///
/// The entity must be one the connection's registry holds — the very spec, not merely one with the
/// same table name — or `undo` would later read the entry back against a policy that never
/// described it, or none at all. And the table's inserts may have no inverse —
/// [`InsertInverse::Never`] says so, and logging one anyway makes `jkb undo` refuse every
/// transaction that contains one, permanently. Both fail here, on the author, rather than on a
/// user with work they cannot take back.
fn undoable(meta: &WriteMeta, op: Op, entity: Entity) -> Result<()> {
    let registry = meta.registry();
    if registry.entity(entity.as_str()) != Some(entity) {
        return Err(Error::Extension(format!(
            "`{}` is not an entity of the extensions this database was opened with ({}), so `jkb \
             undo` could not read this entry back — list its spec in its owner's \
             `Extension::entities`, and open the database with that extension",
            entity.as_str(),
            registry.names()
        )));
    }
    if op == Op::Insert && entity.insert_inverse() == InsertInverse::Never {
        return Err(jkb_types::Error::Validation(format!(
            "`{}` records no invertible insert, so logging one would make `jkb undo` skip this \
             transaction and revert an older one — log the write as an update with a hand-written \
             inverse, or give the table a rowid inverse in its `EntitySpec::insert_inverse`",
            entity.as_str()
        ))
        .into());
    }
    Ok(())
}

/// Log a write that created a row **or** replaced one that already existed — the op is derived
/// from `before`, never chosen.
///
/// This is the entry point for every `INSERT … ON CONFLICT DO UPDATE`, and for a plain `INSERT`
/// too (which is simply the case where `before` is honestly `None`). `undo` picks its inverse from
/// the op, so an upsert logged as `insert` makes it `DELETE FROM <table> WHERE rowid = …` a row
/// the transaction never created: a re-saved view destroyed, a pre-existing mirror placement
/// unplaced by an undo of an ordinary file sync.
///
/// `before` is the *whole* reason this signature exists. Supplying it is not bookkeeping for the
/// reader — it is the fact that selects the inverse, so a caller that has not looked cannot get
/// the op right by accident.
///
/// # Errors
/// Returns an error if the insert fails, or if this entry could not be undone in the way its op
/// implies — see [`undoable`].
pub fn upsert(
    conn: &Connection,
    meta: &WriteMeta,
    entity: Entity,
    entity_id: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) -> Result<()> {
    let op = if before.is_some() {
        Op::Update
    } else {
        Op::Insert
    };
    write(conn, meta, op, entity, entity_id, before, after)
}

/// Append one changelog entry for a mutation within the current transaction.
///
/// **`insert` is not spellable here** — it is derived by [`upsert`] from a before-state. See the
/// module doc: typing the entity while leaving the op a free string moved the defect rather than
/// closing it, since the op is the half that selects the inverse.
///
/// # Errors
/// Returns an error if the op is `insert`, if the entry could not be undone in the way its op
/// implies (see [`undoable`] and [`crate::undo::check_restorable`]), or if the statement fails.
/// Those are programming errors, refused here because the alternative is a silent one: `undo`
/// inverts the wrong way, or restores nothing and reports success.
pub fn append(
    conn: &Connection,
    meta: &WriteMeta,
    op: Op,
    entity: Entity,
    entity_id: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) -> Result<()> {
    if op == Op::Insert {
        return Err(jkb_types::Error::Validation(format!(
            "`insert` is derived from a before-state, not chosen: log this write to `{}` with \
             `changelog::upsert`, which records an `insert` only when there was no row before. \
             Choosing the op is how an upsert came to be logged as an insert, after which `jkb \
             undo` deletes a row the transaction never created",
            entity.as_str()
        ))
        .into());
    }
    write(conn, meta, op, entity, entity_id, before, after)
}

/// The one statement, shared by [`append`] and [`upsert`] — the only place a changelog row is
/// written, so [`undoable`] cannot be bypassed by adding an entry point.
fn write(
    conn: &Connection,
    meta: &WriteMeta,
    op: Op,
    entity: Entity,
    entity_id: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) -> Result<()> {
    undoable(meta, op, entity)?;
    // …and, for a write whose inverse is to put the before-state's columns back, that the
    // before-state can actually do that. See `undo::check_restorable`: the alternative is an
    // inverse that runs, restores nothing, and reports success.
    crate::undo::check_restorable(conn, meta.registry(), op.as_str(), entity.as_str(), before)?;
    let before = before.map(ToString::to_string);
    let after = after.map(ToString::to_string);
    conn.prepare_cached(
        "INSERT INTO changelog (txn_id, op, entity_type, entity_id, before, after, actor)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        meta.txn_id,
        op.as_str(),
        entity.as_str(),
        entity_id,
        before,
        after,
        meta.actor
    ])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Entity, InsertInverse};

    /// Every entity a writer names, as the path it names it by.
    const NAMED: &[Entity] = &[
        Entity::ITEMS,
        Entity::NAMESPACES,
        Entity::PLACEMENTS,
        Entity::EDGES,
        Entity::TAG_DEFS,
        Entity::TAG_APPLICATIONS,
        Entity::BINDINGS,
        Entity::MOUNTS,
        Entity::BLOBS,
        Entity::INGESTIONS,
        Entity::CONTAINMENT,
        Entity::SYNC_STATE,
        Entity::CHANGELOG,
        crate::design::DESIGN_UPDATES,
        crate::design::DESIGN_SNAPSHOTS,
        crate::design::DESIGN_DOC_TARGETS,
        crate::design::DESIGN_SOURCES,
        crate::design::DESIGN_HISTORY,
        crate::design::DESIGN_SELF_APPROVALS,
        crate::check_run::CHECK_RUNS,
        crate::ci_ledger::CI_RUNS,
        crate::ci_ledger::CI_COMMITS,
        crate::branch_history::BRANCH_HISTORY,
        crate::claude_session::strategy::CLAUDE_SESSION_STRATEGIES,
        crate::session_gate::SESSION_GATES,
        crate::exec::EXEC_REQUESTS,
        crate::exec::chain::EXEC_CHAINS,
        crate::assignments::TASK_ASSIGNMENTS,
        crate::autonomy::CLAUDE_SESSION_AUTONOMY,
        crate::design::DESIGN_RECORD_GRANTS,
    ];

    /// Every entity a writer can name round-trips through the stored string form, which is what
    /// `undo` reads back out of the log, to the **same** entity: one whose spec its owner forgot to
    /// list would read back as unknown, and one listed under a duplicate name would shadow
    /// another table's entries. And the registry holds no entity no writer names.
    #[test]
    fn every_entity_round_trips_through_its_stored_name_and_no_two_share_one() {
        let registry = crate::in_tree_registry().unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for e in NAMED {
            assert_eq!(registry.entity(e.as_str()), Some(*e), "{}", e.as_str());
            assert!(seen.insert(e.as_str()), "two entities named {}", e.as_str());
        }
        assert_eq!(registry.entities().count(), NAMED.len());
        assert_eq!(registry.entity("no_such_table"), None);
    }

    /// The same for the op — the other half of the pair the undo policy keys on.
    ///
    /// Two ops sharing a stored string would silently give one the other's inverse; an op that
    /// does not round-trip would make every entry a writer logs with it unreadable at undo time.
    #[test]
    fn every_op_round_trips_through_its_stored_name_and_no_two_share_one() {
        let mut seen = std::collections::BTreeSet::new();
        for op in super::Op::ALL {
            assert_eq!(super::Op::parse(op.as_str()), Some(*op));
            assert!(seen.insert(op.as_str()), "two ops named {}", op.as_str());
        }
        assert_eq!(super::Op::parse("transmute"), None);
    }

    /// The refusal that makes a wrong answer loud. Written against the *policy* rather than
    /// against a particular table, so it keeps meaning something when the membership changes.
    #[test]
    fn logging_an_insert_for_a_table_with_no_inverse_is_refused() {
        let db = crate::Db::open_in_memory().unwrap();
        let nevers: Vec<Entity> = db
            .registry()
            .entities()
            .filter(|e| e.insert_inverse() == InsertInverse::Never)
            .collect();
        assert!(
            !nevers.is_empty(),
            "no entity declares its inserts uninvertible"
        );
        for never in nevers {
            let err = db.write_txn("t", move |conn, meta| {
                super::upsert(conn, meta, never, "1", None, None)
            });
            assert!(
                err.is_err(),
                "an insert into {} was logged, so `jkb undo` will skip its transaction in silence",
                never.as_str()
            );
        }
        // …and such an entity logs an `update` perfectly well: the refusal is about the op, not
        // about the table being unloggable.
        db.write_txn("t", move |conn, meta| {
            super::append(
                conn,
                meta,
                super::Op::Update,
                Entity::BLOBS,
                "1",
                None,
                None,
            )
        })
        .unwrap();
    }

    /// `append` refuses the op `insert` for every entity, not merely the one the test below picks.
    #[test]
    fn append_refuses_an_insert_for_every_entity() {
        let db = crate::Db::open_in_memory().unwrap();
        for entity in NAMED.iter().copied() {
            let err = db
                .write_txn("t", move |conn, meta| {
                    super::append(conn, meta, super::Op::Insert, entity, "1", None, None)
                })
                .expect_err("`append` accepted the op `insert`");
            assert!(
                err.to_string().contains("changelog::upsert"),
                "{}: {err}",
                entity.as_str()
            );
        }
    }

    /// A spec no extension of this database lists, for a table the kernel does own: the very
    /// spec must be the registered one, not merely one with the same name.
    static IMPOSTOR_ITEMS: super::EntitySpec = super::EntitySpec {
        table: "items",
        insert_inverse: InsertInverse::DeleteRow,
        inverses: &[],
        selection: super::Selection::Work,
        bookkeeping: &[],
    };

    /// An entity outside the connection's registry is refused at the write, naming the table and
    /// the extensions the database was opened with — an entry `undo` could not read back is never
    /// written. Verified by disabling the guard in `undoable`: both writes then succeed and the
    /// test fails.
    #[test]
    fn writing_an_entity_outside_the_connections_registry_is_refused() {
        let kernel_only = crate::Db::open_in_memory_with(&[], &[]).unwrap();
        let err = kernel_only
            .write_txn("t", |conn, meta| {
                super::append(
                    conn,
                    meta,
                    super::Op::Update,
                    crate::design::DESIGN_DOC_TARGETS,
                    "1",
                    Some(&serde_json::json!({ "path": "x" })),
                    None,
                )
            })
            .expect_err("a design entity was logged on a kernel-only database");
        assert!(
            matches!(&err, crate::Error::Extension(m)
                if m.contains("`design_doc_targets`") && m.contains("(kernel)")),
            "{err}"
        );

        let db = crate::Db::open_in_memory().unwrap();
        let err = db
            .write_txn("t", |conn, meta| {
                super::upsert(conn, meta, Entity::new(&IMPOSTOR_ITEMS), "1", None, None)
            })
            .expect_err("an unregistered spec for `items` was logged");
        assert!(
            matches!(&err, crate::Error::Extension(m) if m.contains("`items`")),
            "{err}"
        );
    }

    /// The op that selects the generic inverse is **derived**, and no caller may name it.
    ///
    /// Two halves, both load-bearing. `append` refuses `insert` outright, so a call site cannot
    /// choose it for a statement whose `ON CONFLICT` arm updates a pre-existing row — the shape
    /// that had `undo` delete a re-saved view. And `upsert` derives the op from the before-state,
    /// so the only way to record an `insert` is to say there was no row before.
    #[test]
    fn an_insert_op_is_derived_from_the_before_state_and_cannot_be_chosen() {
        let db = crate::Db::open_in_memory().unwrap();
        let err = db
            .write_txn("t", |conn, meta| {
                super::append(
                    conn,
                    meta,
                    super::Op::Insert,
                    Entity::ITEMS,
                    "1",
                    None,
                    None,
                )
            })
            .expect_err("`append` accepted the op `insert`, so a call site can still choose it");
        assert!(
            err.to_string().contains("changelog::upsert"),
            "the refusal does not name the entry point that derives the op: {err}"
        );

        let ops = |before: Option<serde_json::Value>| {
            db.write_txn("t", move |conn, meta| {
                super::upsert(
                    conn,
                    meta,
                    Entity::ITEMS,
                    "1",
                    before.as_ref(),
                    Some(&serde_json::json!({"uid": "x"})),
                )
            })
            .unwrap();
            db.read(|conn| {
                Ok(conn.query_row(
                    "SELECT op FROM changelog ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )?)
            })
            .unwrap()
        };
        assert_eq!(
            ops(None),
            "insert",
            "no before-state did not record an insert"
        );
        assert_eq!(
            ops(Some(serde_json::json!({"uid": "x"}))),
            "update",
            "a write over an existing row was recorded as an insert, so `undo` will delete it"
        );
    }
}
