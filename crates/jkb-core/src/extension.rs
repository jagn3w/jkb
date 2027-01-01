//! The extension contract: how a domain declares what it adds to the kernel.
//!
//! An extension is one `pub static EXTENSION: Extension` in its module (later, its crate). It is a
//! struct literal with **no `Default`**, so a field added here fails to compile at every extension
//! until each one decides it — the property an exhaustive `match` over a closed list gives, kept
//! for an open one.
//!
//! The kernel's own tables are [`KERNEL`], always present and never listed. A [`Registry`] is built
//! by the `Db::open` family from the listed extensions plus the closure of their `requires`, and is
//! validated on **every** open: a malformed set is a named [`Error::Extension`] refusal, never a
//! panic, so a bad extension fails the first test of every crate that links it.
//!
//! Opening without an extension cannot silently skip it: after migrating, [`check_live_schema`]
//! refuses a database where a table no registered extension owns **holds rows**, and the migration
//! runner refuses a `jkb_migrations_<name>` history for an extension that is not registered. A
//! database holding an extension's data therefore opens only with that extension.
//!
//! Closures run by `Db::read` and `Db::write_txn` receive a [`Conn`], which derefs to the
//! `rusqlite::Connection`, so repository functions over `&Connection` are called unchanged, and
//! which carries the registry the database was opened with ([`Conn::registry`]).

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::ops::Deref;

use rusqlite::Connection;

use jkb_types::ItemId;

use crate::changelog::{Entity, EntitySpec, LogEntry, Op};
use crate::nstype::NamespaceType;
use crate::store::WriteMeta;
use crate::{Error, Result};

/// One extension: a domain's tables, migrations and the slots it fills.
///
/// Built as a `static` struct literal; there is deliberately no `Default`.
pub struct Extension {
    /// Unique, `[a-z][a-z0-9_]*`. It names the extension's migration history table
    /// (`jkb_migrations_<name>`) and, later, its op prefix.
    pub name: &'static str,
    /// The extensions this one builds on, as typed references, never names. Naming an extension
    /// to the open pulls these in; they are ordered before it.
    pub requires: &'static [&'static Extension],
    /// Its own migration sequence, run after the kernel's and after every extension it requires,
    /// recorded in `jkb_migrations_<name>`. `None` for an extension whose tables the frozen legacy
    /// kernel sequence created.
    pub migrations: Option<Migrations>,
    /// Every table it owns, including ones the legacy kernel sequence created.
    pub tables: &'static [TableSpec],
    /// Tables it once owned and one of its migrations drops. The only DDL the migration-ownership
    /// check lets name one is its owner's exact `DROP TABLE [IF EXISTS] <name>`, and the open
    /// refuses a database that still holds one, so a migration that forgets the drop fails. A name
    /// is never both declared and retired, nor retired by two extensions.
    pub retired: &'static [&'static str],
    /// The changelog entities it writes: one spec per table it logs, each one of its `tables`.
    /// `changelog::write` refuses an entity no registered extension lists, and `undo` reads its
    /// whole policy for a table from here.
    pub entities: &'static [&'static EntitySpec],
    /// The item kinds it owns, each with the kernel policies `item` applies to it. A kind no
    /// extension registers gets [`KindSpec::DEFAULT`].
    pub kinds: &'static [KindSpec],
    /// The query predicates it adds to the DSL (`phase:`, `is:unplanned`), resolved at parse time.
    pub predicates: &'static [&'static QueryPredicate],
    /// The namespace types it adds beside the kernel's, looked up after them by name.
    pub namespace_types: &'static [&'static dyn NamespaceType],
    /// Its parts of `undo`: the checks and follow-up writes a transaction touching its tables
    /// needs, run in registry order inside undo's one transaction.
    pub undo: &'static [&'static dyn UndoParticipant],
    /// What `item::remove` runs after its delete, in the removal's transaction, in registry order.
    /// It does not run for an undo's delete of an inserted item.
    pub on_item_removed: Option<ItemRemovedHook>,
    /// The [`Slot`]s it fills, which crates below it declare.
    pub provides: &'static [Provide],
}

/// What `item::remove` calls after deleting an item: the conn (for slots), the removal's meta,
/// and the removed item's id.
pub type ItemRemovedHook = fn(&Conn<'_>, &WriteMeta, ItemId) -> Result<()>;

/// An item kind an extension owns, with the kernel policies `item` applies to it.
pub struct KindSpec {
    /// The `items.kind` value.
    pub kind: &'static str,
    /// Whether `item::remove` may delete an item of this kind.
    pub removal: Removal,
    /// Who may write an item of this kind's resolution.
    pub resolution: KindResolution,
    /// Whether an item contained by one of this kind is still listed where it is placed
    /// (`placement::items_directly_in`): a plan step's tasks are, a task's subtasks are not.
    pub children_listed_in_namespace: bool,
    /// A check an edit of an item's text must pass when it changes the first non-blank line (a
    /// task's title limit). `None`: no check.
    pub content_check: Option<fn(&str) -> Result<()>>,
}

impl KindSpec {
    /// The policy of a kind no extension registers: removable, any resolution, children hidden,
    /// no content check. Item kinds stay free-form text.
    pub const DEFAULT: Self = Self {
        kind: "",
        removal: Removal::Allowed,
        resolution: KindResolution::Free,
        children_listed_in_namespace: false,
        content_check: None,
    };
}

/// Whether an item of a kind may be deleted.
pub enum Removal {
    /// It may.
    Allowed,
    /// Never, not even forced: the refusal for the item with this uid.
    Refused(fn(&str) -> String),
}

/// Who may write an item of a kind's resolution.
pub enum KindResolution {
    /// Anyone, through `item::set_resolution`.
    Free,
    /// Only the holder of a key whose type is `key()`, through `item::set_owned_resolution`. The
    /// owner keeps the key type private, so no other module can make one. `refusal` is what
    /// `item::set_resolution` answers for the item with this uid.
    Owned {
        /// The owner's key type.
        key: fn() -> TypeId,
        /// The refusal of a plain `set_resolution`.
        refusal: fn(&str) -> String,
    },
}

/// A query predicate an extension adds to the DSL: `<name>:<arg>` (negated `-<name>:<arg>`), or
/// `is:<name>` (`-is:<name>`) with an empty argument.
pub struct QueryPredicate {
    /// Its name, unique and never a kernel predicate's.
    pub name: &'static str,
    /// Validates the argument at parse time, so a typo is refused rather than matching nothing.
    pub check: fn(&str) -> Result<()>,
    /// A constant SQL condition over the item alias `i`, with `?` placeholders.
    pub sql: &'static str,
    /// The values bound to `sql`'s placeholders, in order.
    pub bind: fn(&str) -> Vec<rusqlite::types::Value>,
}

impl std::fmt::Debug for QueryPredicate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("QueryPredicate").field(&self.name).finish()
    }
}

impl PartialEq for QueryPredicate {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for QueryPredicate {}

/// An extension's part in `undo`: what the generic inverses cannot know about its domain.
///
/// Every method runs inside undo's one transaction, so an error from any of them is the same
/// single named refusal that writes nothing.
pub trait UndoParticipant: Sync {
    /// Why this work entry of transaction `txn_id` cannot be undone, judged by inspection — or
    /// `None`. Asked during undo's pre-flight, after the kernel's own checks on the entry found
    /// nothing; the answer is named in the refusal beside the entry.
    ///
    /// # Errors
    /// A database error, which the refusal reports as the reason.
    fn blocker(&self, conn: &Conn<'_>, txn_id: i64, entry: &LogEntry) -> Result<Option<String>>;

    /// What this participant will compare once the entries are inverted, read before any of them
    /// is.
    ///
    /// # Errors
    /// A database error.
    fn before(&self, conn: &Conn<'_>, entries: &[LogEntry]) -> Result<Box<dyn Any>>;

    /// The follow-up writes, after every entry is inverted, given what [`Self::before`] read.
    ///
    /// # Errors
    /// A database error, or a write that failed.
    fn after(
        &self,
        conn: &Conn<'_>,
        meta: &WriteMeta,
        entries: &[LogEntry],
        before: Box<dyn Any>,
    ) -> Result<()>;
}

/// A table an extension owns.
pub struct TableSpec {
    /// The table's name in the live schema, checked to exist at every open.
    pub name: &'static str,
}

impl TableSpec {
    /// A table named `name`.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self { name }
    }
}

/// An extension's migration sequence: the `runner()` that `refinery::embed_migrations!` generates.
pub struct Migrations {
    /// The embedded runner. Its history table is set by the open, never by the extension.
    pub runner: fn() -> refinery::Runner,
}

/// A typed hole a lower crate declares and a higher one fills: how a lower crate asks a question
/// only a higher one can answer, without depending on it. Each slot documents what its absence
/// means, and that answer must be safe.
///
/// Keyed by the static's address, so no string is involved; the name is for messages only (and
/// keeps the static non-zero-sized, so two slots never share an address).
pub struct Slot<T: ?Sized + 'static> {
    key: SlotKey,
    _value: PhantomData<fn() -> &'static T>,
}

/// A [`Slot`]'s identity, independent of its value type.
pub struct SlotKey {
    name: &'static str,
}

impl<T: ?Sized + 'static> Slot<T> {
    /// A slot named `name` (for messages).
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self {
            key: SlotKey { name },
            _value: PhantomData,
        }
    }

    /// The slot's name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.key.name
    }
}

/// One filled [`Slot`]: an entry in an extension's `provides`.
pub struct Provide {
    slot: &'static SlotKey,
    value: &'static (dyn Any + Sync),
}

impl Provide {
    /// Fill `slot` with `value`. The value is a reference to a `&'static T`, so a trait-object
    /// slot is filled as `Provide::new(&SLOT, &(&IMPL as &dyn Trait))` inside a `static`.
    #[must_use]
    pub const fn new<T: ?Sized + Sync + 'static>(
        slot: &'static Slot<T>,
        value: &'static &'static T,
    ) -> Self {
        Self {
            slot: &slot.key,
            value,
        }
    }
}

/// Table-name prefixes the kernel's derived indexes create, which no extension owns: the FTS5
/// table and its shadow tables, and `sqlite-vec`'s `vec_items_<dim>` tables and theirs.
const DERIVED_PREFIXES: &[&str] = &["fts_items", "vec_items_"];

/// The prefix of an extension's migration history table.
pub const HISTORY_PREFIX: &str = "jkb_migrations_";

/// The kernel: the substrate every extension builds on. Always registered, never listed.
pub static KERNEL: Extension = Extension {
    name: "kernel",
    requires: &[],
    migrations: None,
    tables: &[
        TableSpec::new("namespaces"),
        TableSpec::new("items"),
        TableSpec::new("bindings"),
        TableSpec::new("mounts"),
        TableSpec::new("placements"),
        TableSpec::new("edges"),
        TableSpec::new("tag_defs"),
        TableSpec::new("tag_applications"),
        TableSpec::new("blobs"),
        TableSpec::new("ingestions"),
        TableSpec::new("embeddings_meta"),
        TableSpec::new("changelog"),
        TableSpec::new("containment"),
        TableSpec::new("sync_state"),
        TableSpec::new("vector_provenance"),
        TableSpec::new("undo_watermark"),
    ],
    retired: &["vector_sources"],
    entities: &crate::changelog::KERNEL_ENTITIES,
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

/// The validated, ordered set of extensions a database is opened with.
pub struct Registry {
    /// Kernel first, then topologically by `requires`, ties broken by name.
    ordered: Vec<&'static Extension>,
    /// Table name to its owner's name.
    owners: BTreeMap<&'static str, &'static str>,
    /// Retired table name to the name of the extension that retired it.
    retired: BTreeMap<&'static str, &'static str>,
    /// Every registered changelog entity, by its table.
    entities: BTreeMap<&'static str, Entity>,
    /// Every registered item kind's policy, by kind.
    kinds: BTreeMap<&'static str, &'static KindSpec>,
    /// Every registered query predicate, by name.
    predicates: BTreeMap<&'static str, &'static QueryPredicate>,
    /// Every registered namespace type, by name.
    namespace_types: BTreeMap<&'static str, &'static dyn NamespaceType>,
    /// The owner of every table of every extension this build knows, registered or not
    /// ([`Registry::knowing`]), so a refusal can name the extension a database needs. `None`: only
    /// the registered extensions are known.
    catalog: Option<BTreeMap<&'static str, &'static str>>,
    /// The owner of every query predicate of every extension this build knows, set with
    /// [`Registry::knowing`]'s `catalog`.
    predicate_catalog: Option<BTreeMap<&'static str, &'static str>>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.ordered.iter().map(|e| e.name))
            .finish()
    }
}

/// Whether `name` is a valid extension name: `[a-z][a-z0-9_]*`.
fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn refuse(message: String) -> Error {
    Error::Extension(message)
}

impl Registry {
    /// The registry for `listed` plus the closure of their `requires` and the kernel, validated:
    /// names unique and well-formed, `requires` acyclic, every table claimed by exactly one owner,
    /// every entity's table one of its owner's and listed once, no entity naming an inverse for
    /// `insert` or two for one op, every slot filled at most once.
    ///
    /// # Errors
    /// [`Error::Extension`] naming the rule broken and the extensions involved.
    pub fn new(listed: &[&'static Extension]) -> Result<Self> {
        // The closure, by identity: one static reached twice is one extension.
        let mut found: Vec<&'static Extension> = vec![&KERNEL];
        let mut stack: Vec<&'static Extension> = listed.iter().rev().copied().collect();
        while let Some(ext) = stack.pop() {
            if found.iter().any(|seen| std::ptr::eq(*seen, ext)) {
                continue;
            }
            found.push(ext);
            stack.extend(ext.requires.iter().rev().copied());
        }

        let mut by_name: BTreeMap<&'static str, &'static Extension> = BTreeMap::new();
        for ext in &found {
            if !valid_name(ext.name) {
                return Err(refuse(format!(
                    "extension name `{}` is not [a-z][a-z0-9_]*",
                    ext.name
                )));
            }
            if by_name.insert(ext.name, ext).is_some() {
                return Err(refuse(format!(
                    "two extensions are named `{}`: an extension's name must be unique",
                    ext.name
                )));
            }
        }

        let ordered = topological(&by_name)?;
        let (kinds, predicates, namespace_types) = contributions(&ordered)?;

        let (owners, retired) = table_owners(&ordered)?;

        let mut entities: BTreeMap<&'static str, Entity> = BTreeMap::new();
        let mut entity_owners: BTreeMap<&'static str, &'static str> = BTreeMap::new();
        for ext in &ordered {
            for spec in ext.entities {
                if !ext.tables.iter().any(|t| t.name == spec.table) {
                    return Err(refuse(format!(
                        "extension `{}` lists an entity for table `{}`, which is not one of its \
                         tables: an entity's table is one its owner owns",
                        ext.name, spec.table
                    )));
                }
                if let Some(other) = entity_owners.insert(spec.table, ext.name) {
                    return Err(refuse(format!(
                        "an entity for table `{}` is listed by both `{other}` and `{}`: a table \
                         has at most one entity",
                        spec.table, ext.name
                    )));
                }
                let mut ops: Vec<Op> = Vec::new();
                for (op, _) in spec.inverses {
                    if *op == Op::Insert {
                        return Err(refuse(format!(
                            "the entity for table `{}` lists an `insert` among its inverses: an \
                             insert is undone by its `insert_inverse`",
                            spec.table
                        )));
                    }
                    if ops.contains(op) {
                        return Err(refuse(format!(
                            "the entity for table `{}` lists two inverses for `{}`: an op has at \
                             most one",
                            spec.table,
                            op.as_str()
                        )));
                    }
                    ops.push(*op);
                }
                entities.insert(spec.table, Entity::new(spec));
            }
        }

        check_slots(&ordered)?;

        Ok(Self {
            ordered,
            owners,
            retired,
            entities,
            kinds,
            predicates,
            namespace_types,
            catalog: None,
            predicate_catalog: None,
        })
    }

    /// This registry, knowing every extension of `known` (a superset, typically the build's whole
    /// list) by its tables, so a refusal of a table none of the registered extensions owns can
    /// name the one that does ([`Registry::catalog_owner_of`]). Only the distribution's open sets
    /// it: the kernel never names the build's list.
    ///
    /// # Errors
    /// [`Error::Extension`] when `known` is not itself a valid set ([`Registry::new`]).
    pub fn knowing(mut self, known: &[&'static Extension]) -> Result<Self> {
        let known = Self::new(known)?;
        let mut predicates = BTreeMap::new();
        for ext in &known.ordered {
            for predicate in ext.predicates {
                predicates.insert(predicate.name, ext.name);
            }
        }
        self.catalog = Some(known.owners);
        self.predicate_catalog = Some(predicates);
        Ok(self)
    }

    /// The extension of this build that registers query predicate `name`, when it is not
    /// registered here: what lets a query naming it be refused loudly on a database opened without
    /// that extension. `None` for a registered predicate, a name no known extension registers, or
    /// a registry with no catalog ([`Registry::knowing`]).
    #[must_use]
    pub fn unregistered_predicate_owner(&self, name: &str) -> Option<&'static str> {
        if self.predicates.contains_key(name) {
            return None;
        }
        self.predicate_catalog.as_ref()?.get(name).copied()
    }

    /// The extension of this build that owns `table`, registered or not: the catalog's answer
    /// when [`Registry::knowing`] set one, else the registered owner's.
    #[must_use]
    pub fn catalog_owner_of(&self, table: &str) -> Option<&'static str> {
        match &self.catalog {
            Some(catalog) => catalog.get(table).copied(),
            None => self.owner_of(table),
        }
    }

    /// The registered policy of item kind `kind`, or [`KindSpec::DEFAULT`] for a kind no
    /// registered extension owns.
    #[must_use]
    pub fn kind(&self, kind: &str) -> &'static KindSpec {
        self.kinds.get(kind).copied().unwrap_or(&KindSpec::DEFAULT)
    }

    /// The kinds whose contained items are still listed where they are placed
    /// ([`KindSpec::children_listed_in_namespace`]).
    #[must_use]
    pub fn kinds_listing_children(&self) -> Vec<&'static str> {
        self.kinds
            .values()
            .filter(|k| k.children_listed_in_namespace)
            .map(|k| k.kind)
            .collect()
    }

    /// The registered query predicate named `name`.
    #[must_use]
    pub fn predicate(&self, name: &str) -> Option<&'static QueryPredicate> {
        self.predicates.get(name).copied()
    }

    /// The registered query predicates' names, sorted.
    #[must_use]
    pub fn predicate_names(&self) -> Vec<&'static str> {
        self.predicates.keys().copied().collect()
    }

    /// The registered namespace type named `name` (the kernel's own are looked up before this).
    #[must_use]
    pub fn namespace_type(&self, name: &str) -> Option<&'static dyn NamespaceType> {
        self.namespace_types.get(name).copied()
    }

    /// The registered namespace types' names, sorted.
    #[must_use]
    pub fn namespace_type_names(&self) -> Vec<&'static str> {
        self.namespace_types.keys().copied().collect()
    }

    /// Every registered item-removed hook, in registry order.
    pub fn item_removed_hooks(&self) -> impl Iterator<Item = ItemRemovedHook> + '_ {
        self.ordered.iter().filter_map(|e| e.on_item_removed)
    }

    /// The registered changelog entity for `table`, or `None` for a table no registered extension
    /// lists one for — which is how an entry another binary's extension wrote reads, refused by
    /// `undo` rather than guessed at.
    #[must_use]
    pub fn entity(&self, table: &str) -> Option<Entity> {
        self.entities.get(table).copied()
    }

    /// Every registered changelog entity, by table name.
    pub fn entities(&self) -> impl Iterator<Item = Entity> + '_ {
        self.entities.values().copied()
    }

    /// Every registered undo participant, in registry order.
    pub fn undo_participants(&self) -> impl Iterator<Item = &'static dyn UndoParticipant> + '_ {
        self.ordered.iter().flat_map(|e| e.undo.iter().copied())
    }

    /// The registered extensions' names, comma-separated, for a refusal.
    #[must_use]
    pub fn names(&self) -> String {
        self.ordered
            .iter()
            .map(|e| e.name)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Every registered extension, the kernel first, then in dependency order (ties by name).
    #[must_use]
    pub fn extensions(&self) -> &[&'static Extension] {
        &self.ordered
    }

    /// Whether an extension named `name` is registered.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.ordered.iter().any(|e| e.name == name)
    }

    /// The registered extension that owns `table`, by name.
    #[must_use]
    pub fn owner_of(&self, table: &str) -> Option<&'static str> {
        self.owners.get(table).copied()
    }

    /// The extension that retired table `table` ([`Extension::retired`]), if one did.
    #[must_use]
    pub fn retired_by(&self, table: &str) -> Option<&'static str> {
        self.retired.get(table).copied()
    }

    /// The value filling `slot`, or `None` when no registered extension provides it — which the
    /// slot's own documentation says how to answer.
    #[must_use]
    pub fn get<T: ?Sized + 'static>(&self, slot: &'static Slot<T>) -> Option<&'static T> {
        let value: &'static (dyn Any + Sync) = self
            .ordered
            .iter()
            .flat_map(|e| e.provides.iter())
            .find(|p| std::ptr::eq(p.slot, &raw const slot.key))?
            .value;
        let any: &'static dyn Any = value;
        any.downcast_ref::<&'static T>().copied()
    }
}

/// A table name to an extension's name.
type TableNames = BTreeMap<&'static str, &'static str>;

/// Every table's owner and every retired table's retirer, by name: each table claimed by exactly
/// one owner, and each retired name neither declared nor retired twice.
fn table_owners(ordered: &[&'static Extension]) -> Result<(TableNames, TableNames)> {
    let mut owners: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    for ext in ordered {
        for table in ext.tables {
            if let Some(other) = owners.insert(table.name, ext.name) {
                return Err(refuse(format!(
                    "table `{}` is claimed by both `{other}` and `{}`: a table has exactly one owner",
                    table.name, ext.name
                )));
            }
        }
    }

    let mut retired: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    for ext in ordered {
        for name in ext.retired {
            if let Some(owner) = owners.get(name) {
                return Err(refuse(format!(
                    "table `{name}` is retired by `{}` and declared by `{owner}`: a table is \
                     declared or retired, never both",
                    ext.name
                )));
            }
            if let Some(other) = retired.insert(name, ext.name) {
                return Err(refuse(format!(
                    "table `{name}` is retired by both `{other}` and `{}`: a table is retired \
                     by the one extension that owned it",
                    ext.name
                )));
            }
        }
    }
    Ok((owners, retired))
}

/// Every slot `ordered` fills, filled at most once.
fn check_slots(ordered: &[&'static Extension]) -> Result<()> {
    let mut filled: Vec<(&'static SlotKey, &'static str)> = Vec::new();
    for ext in ordered {
        for provide in ext.provides {
            if let Some((_, other)) = filled.iter().find(|(k, _)| std::ptr::eq(*k, provide.slot)) {
                return Err(refuse(format!(
                    "slot `{}` is filled by both `{other}` and `{}`: a slot has at most one provider",
                    provide.slot.name, ext.name
                )));
            }
            filled.push((provide.slot, ext.name));
        }
    }
    Ok(())
}

/// The kinds, query predicates and namespace types `ordered` register, each name with one owner
/// and no predicate or type shadowing the kernel's.
type Contributions = (
    BTreeMap<&'static str, &'static KindSpec>,
    BTreeMap<&'static str, &'static QueryPredicate>,
    BTreeMap<&'static str, &'static dyn NamespaceType>,
);

fn contributions(ordered: &[&'static Extension]) -> Result<Contributions> {
    let mut kinds: BTreeMap<&'static str, &'static KindSpec> = BTreeMap::new();
    let mut kind_owners: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    let mut predicates: BTreeMap<&'static str, &'static QueryPredicate> = BTreeMap::new();
    let mut predicate_owners: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    let mut namespace_types: BTreeMap<&'static str, &'static dyn NamespaceType> = BTreeMap::new();
    let mut type_owners: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    for ext in ordered {
        for spec in ext.kinds {
            if let Some(other) = kind_owners.insert(spec.kind, ext.name) {
                return Err(refuse(format!(
                    "item kind `{}` is registered by both `{other}` and `{}`: a kind has one \
                     owner",
                    spec.kind, ext.name
                )));
            }
            kinds.insert(spec.kind, spec);
        }
        for predicate in ext.predicates {
            if crate::query::KERNEL_PREDICATES.contains(&predicate.name) {
                return Err(refuse(format!(
                    "extension `{}` registers query predicate `{}`, which is the kernel's",
                    ext.name, predicate.name
                )));
            }
            if let Some(other) = predicate_owners.insert(predicate.name, ext.name) {
                return Err(refuse(format!(
                    "query predicate `{}` is registered by both `{other}` and `{}`: a \
                     predicate has one owner",
                    predicate.name, ext.name
                )));
            }
            predicates.insert(predicate.name, predicate);
        }
        for ty in ext.namespace_types {
            let name = ty.name();
            if crate::nstype::AVAILABLE.contains(&name) {
                return Err(refuse(format!(
                    "extension `{}` registers namespace type `{name}`, which is the kernel's",
                    ext.name
                )));
            }
            if let Some(other) = type_owners.insert(name, ext.name) {
                return Err(refuse(format!(
                    "namespace type `{name}` is registered by both `{other}` and `{}`: a type \
                     has one owner",
                    ext.name
                )));
            }
            namespace_types.insert(name, *ty);
        }
    }
    Ok((kinds, predicates, namespace_types))
}

/// `by_name` in dependency order: the kernel first, then Kahn's algorithm with ties broken by name.
fn topological(
    by_name: &BTreeMap<&'static str, &'static Extension>,
) -> Result<Vec<&'static Extension>> {
    let mut ordered: Vec<&'static Extension> = vec![&KERNEL];
    let mut placed: BTreeSet<&'static str> = BTreeSet::from([KERNEL.name]);
    loop {
        let next = by_name.values().find(|ext| {
            !placed.contains(ext.name) && ext.requires.iter().all(|r| placed.contains(r.name))
        });
        let Some(ext) = next else { break };
        placed.insert(ext.name);
        ordered.push(ext);
    }
    if ordered.len() == by_name.len() {
        return Ok(ordered);
    }
    let stuck: Vec<&str> = by_name
        .keys()
        .filter(|name| !placed.contains(*name))
        .copied()
        .collect();
    Err(refuse(format!(
        "extensions {} require one another in a cycle: `requires` must be acyclic",
        stuck
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

/// The history table an extension's migrations are recorded in.
#[must_use]
pub fn history_table(extension: &str) -> String {
    format!("{HISTORY_PREFIX}{extension}")
}

/// `name` as a quoted SQL identifier. Identifiers cannot be bound as parameters; every name passed
/// here was read from `sqlite_master` or validated as `[a-z][a-z0-9_]*`.
pub(crate) fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Check a migrated database against `registry`: every declared table exists, and no table that
/// no registered extension owns holds rows. `SQLite`'s own tables, migration histories and the
/// kernel's derived indexes are skipped; an unowned table that is empty is ignored, so a partial
/// test database opens.
///
/// # Errors
/// [`Error::Extension`] naming the missing or unowned table.
pub(crate) fn check_live_schema(conn: &Connection, registry: &Registry) -> Result<()> {
    let tables: Vec<String> = conn
        .prepare_cached("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for ext in registry.extensions() {
        for table in ext.tables {
            if !tables.iter().any(|t| t == table.name) {
                return Err(refuse(format!(
                    "extension `{}` declares table `{}`, which this database does not have",
                    ext.name, table.name
                )));
            }
        }
        for name in ext.retired {
            if tables.iter().any(|t| t == name) {
                return Err(refuse(format!(
                    "extension `{}` retired table `{name}`, which this database still has: the \
                     migration that retires it must drop it",
                    ext.name
                )));
            }
        }
    }
    for table in &tables {
        if table.starts_with("sqlite_")
            || table == "refinery_schema_history"
            || table.starts_with(HISTORY_PREFIX)
            || DERIVED_PREFIXES.iter().any(|p| table.starts_with(p))
            || registry.owner_of(table).is_some()
        {
            continue;
        }
        let holds_rows: bool = conn
            .prepare(&format!("SELECT EXISTS (SELECT 1 FROM {})", quoted(table)))?
            .query_row([], |row| row.get(0))?;
        if holds_rows {
            let owner = registry.catalog_owner_of(table).map_or_else(
                || "no extension this build knows".to_owned(),
                |o| format!("extension `{o}`"),
            );
            return Err(refuse(format!(
                "table `{table}` holds rows but none of the extensions this database was opened \
                 with ({}) owns it; it belongs to {owner} — open it with that extension",
                registry
                    .extensions()
                    .iter()
                    .map(|e| e.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    Ok(())
}

/// The connection a `Db::read` or `Db::write_txn` closure receives: the `rusqlite::Connection`
/// (which it derefs to, so every repository function over `&Connection` takes it unchanged) and the
/// registry the database was opened with.
pub struct Conn<'a> {
    conn: &'a Connection,
    registry: &'a Registry,
}

impl<'a> Conn<'a> {
    pub(crate) fn new(conn: &'a Connection, registry: &'a Registry) -> Self {
        Self { conn, registry }
    }

    /// The connection a write transaction's `conn` and `meta` make together. The registry comes
    /// only from `meta`, which exists only inside the `write_txn` that opened `conn`, so the two
    /// cannot disagree: a function holding `meta` builds the `Conn` a read path needs at its call,
    /// and keeps its own signature.
    #[must_use]
    pub fn of(conn: &'a Connection, meta: &'a WriteMeta) -> Self {
        Self {
            conn,
            registry: meta.registry(),
        }
    }

    /// A bare test connection with every in-tree extension registered: the read-path twin of
    /// `WriteMeta::for_test`.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn for_test(conn: &'a Connection) -> Self {
        Self {
            conn,
            registry: crate::in_tree_registry_ref(),
        }
    }

    /// The registry this database was opened with.
    #[must_use]
    pub fn registry(&self) -> &'a Registry {
        self.registry
    }
}

impl Deref for Conn<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.conn
    }
}

#[cfg(test)]
#[path = "extension/tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "extension/seam_tests.rs"]
mod seam_tests;
