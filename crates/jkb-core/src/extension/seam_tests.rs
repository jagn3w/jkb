//! The kernel seams an extension registers: item kinds, the item-removed hook, query predicates
//! and namespace types. Each is shown as the in-tree extensions register it, and as absent from a
//! kernel-only registry, where the kernel names no domain.

use jkb_types::{ItemId, Resolution};

use super::{Conn, Extension, KindSpec, QueryPredicate, Registry};
use crate::nstype::{NamespaceType, NodeKindSpec};
use crate::query::{self, Scope};
use crate::store::WriteMeta;
use crate::task::{self, NewTask, Under};
use crate::{item, ns, placement, view, Db, Error, EXTENSIONS};

fn refusal(listed: &[&'static Extension]) -> String {
    match Registry::new(listed) {
        Err(Error::Extension(message)) => message,
        Err(other) => panic!("expected an extension refusal, got {other:?}"),
        Ok(r) => panic!("expected a refusal, got {r:?}"),
    }
}

/// A bare extension carrying only what a case gives it.
macro_rules! seam_extension {
    ($name:ident, $text:literal, kinds: $kinds:expr, predicates: $predicates:expr, types: $types:expr) => {
        static $name: Extension = Extension {
            name: $text,
            requires: &[],
            migrations: None,
            tables: &[],
            retired: &[],
            entities: &[],
            kinds: $kinds,
            predicates: $predicates,
            namespace_types: $types,
            undo: &[],
            on_item_removed: None,
            provides: &[],
        };
    };
}

const WIDGET: KindSpec = KindSpec {
    kind: "widget",
    ..KindSpec::DEFAULT
};

static COLOUR: QueryPredicate = QueryPredicate {
    name: "colour",
    check: |_| Ok(()),
    sql: "1",
    bind: |_| Vec::new(),
};

static STATUS: QueryPredicate = QueryPredicate {
    name: "status",
    check: |_| Ok(()),
    sql: "1",
    bind: |_| Vec::new(),
};

/// A namespace type with nothing in it but its name.
struct Named(&'static str);

impl NamespaceType for Named {
    fn name(&self) -> &'static str {
        self.0
    }

    fn about(&self) -> &'static str {
        "a test type"
    }

    fn node_kinds(&self) -> &'static [NodeKindSpec] {
        &[]
    }
}

static GADGETS: Named = Named("gadgets");
static TASKS_AGAIN: Named = Named(crate::nstype::tasks::NAME);

seam_extension!(KIND_A, "kind_a", kinds: &[WIDGET], predicates: &[], types: &[]);
seam_extension!(KIND_B, "kind_b", kinds: &[WIDGET], predicates: &[], types: &[]);
seam_extension!(PREDICATE_A, "predicate_a", kinds: &[], predicates: &[&COLOUR], types: &[]);
seam_extension!(PREDICATE_B, "predicate_b", kinds: &[], predicates: &[&COLOUR], types: &[]);
seam_extension!(SHADOW_PREDICATE, "shadow_predicate", kinds: &[], predicates: &[&STATUS], types: &[]);
seam_extension!(TYPE_A, "type_a", kinds: &[], predicates: &[], types: &[&GADGETS]);
seam_extension!(TYPE_B, "type_b", kinds: &[], predicates: &[], types: &[&GADGETS]);
seam_extension!(SHADOW_TYPE, "shadow_type", kinds: &[], predicates: &[], types: &[&TASKS_AGAIN]);

// ---- T1: the registry's new rules --------------------------------------------------------------

#[test]
fn a_kind_registered_twice_is_refused_naming_both_owners() {
    let message = refusal(&[&KIND_A, &KIND_B]);
    assert!(message.contains("item kind `widget`"), "{message}");
    assert!(
        message.contains("`kind_a`") && message.contains("`kind_b`"),
        "{message}"
    );
    assert!(Registry::new(&[&KIND_A]).is_ok());
}

#[test]
fn a_predicate_registered_twice_or_shadowing_the_kernels_is_refused() {
    let message = refusal(&[&PREDICATE_A, &PREDICATE_B]);
    assert!(message.contains("query predicate `colour`"), "{message}");
    assert!(
        message.contains("`predicate_a`") && message.contains("`predicate_b`"),
        "{message}"
    );
    let message = refusal(&[&SHADOW_PREDICATE]);
    assert!(
        message.contains("`status`, which is the kernel's"),
        "{message}"
    );
    assert!(Registry::new(&[&PREDICATE_A]).is_ok());
}

#[test]
fn a_namespace_type_registered_twice_or_shadowing_the_kernels_is_refused() {
    let message = refusal(&[&TYPE_A, &TYPE_B]);
    assert!(message.contains("namespace type `gadgets`"), "{message}");
    assert!(
        message.contains("`type_a`") && message.contains("`type_b`"),
        "{message}"
    );
    let message = refusal(&[&SHADOW_TYPE]);
    assert!(
        message.contains("`tasks`, which is the kernel's"),
        "{message}"
    );
}

/// The kernel's own types come first, then a registered one; an unknown name lists both.
#[test]
fn a_registered_namespace_type_resolves_after_the_kernels() {
    let registry = Registry::new(&[&TYPE_A]).unwrap();
    let ty = crate::nstype::resolve(&registry, "gadgets").unwrap();
    assert_eq!(ty.name(), "gadgets");
    assert_eq!(
        crate::nstype::resolve(&registry, crate::nstype::tasks::NAME)
            .unwrap()
            .name(),
        crate::nstype::tasks::NAME
    );
    let message = crate::nstype::resolve(&Registry::new(&[]).unwrap(), "gadgets")
        .err()
        .unwrap()
        .to_string();
    assert!(
        message.contains("unknown namespace type `gadgets`"),
        "{message}"
    );
    let message = crate::nstype::resolve(&registry, "nope")
        .err()
        .unwrap()
        .to_string();
    assert!(message.contains("gadgets"), "{message}");
}

// ---- T8: kinds and the item-removed hook -------------------------------------------------------

fn a_task(db: &Db, uid: &'static str, title: &'static str) -> ItemId {
    db.write_txn("t", move |c, m| {
        task::create(c, m, &NewTask::new(uid, title, Under::inbox_of("t")))
    })
    .unwrap()
}

/// A key type that is not design's: a design's resolution is not written with it, and a kind whose
/// resolution no one owns is not written through the owned path at all.
#[test]
fn an_owned_resolution_is_written_only_with_its_owners_key() {
    struct NotTheKey;
    let db = Db::open_in_memory().unwrap();
    let design = db
        .write_txn("t", |c, m| {
            crate::design::create(
                c,
                m,
                "jkb",
                "D",
                "words",
                &crate::design::Author::operator(),
            )
        })
        .unwrap()
        .uid;
    let task = a_task(&db, "task:free", "free");
    let e = db
        .write_txn("t", move |c, m| {
            let id = crate::design::design_id(c, &design)?;
            item::set_owned_resolution(c, m, id, Resolution::Abandoned, NotTheKey)
        })
        .unwrap_err()
        .to_string();
    assert!(e.contains("not the key its owner"), "{e}");
    let e = db
        .write_txn("t", move |c, m| {
            item::set_owned_resolution(c, m, task, Resolution::Success, NotTheKey)
        })
        .unwrap_err()
        .to_string();
    assert!(e.contains("no one owns"), "{e}");
    // Through the free path a task's resolution is anyone's.
    db.write_txn("t", move |c, m| {
        item::set_resolution(c, m, task, Resolution::Success)
    })
    .unwrap();
}

/// A task contained only by its plan step is listed where it is placed, because the step's kind
/// says so; under a kernel-only registry no kind lists its children, so it is not.
#[test]
fn items_directly_in_lists_a_steps_children_by_its_kind() {
    let db = Db::open_in_memory().unwrap();
    let task = a_task(&db, "task:listed", "listed");
    let (listed, hidden) = db
        .read(move |c| {
            let home = ns::get(c, task::DEFAULT_HOME)?
                .expect("the task is homed in the default namespace");
            let kernel = Registry::new(&[])?;
            Ok((
                placement::items_directly_in(c, home)?,
                placement::items_directly_in(&Conn::new(c, &kernel), home)?,
            ))
        })
        .unwrap();
    assert!(listed.contains(&task), "{listed:?}");
    assert!(!hidden.contains(&task), "{hidden:?}");
}

/// The task title limit is work's content check: it refuses an edit to a long title through the
/// in-tree registry, and a kernel-only registry, which knows no task, accepts the same edit.
#[test]
fn a_kinds_content_check_runs_only_where_its_kind_is_registered() {
    let db = Db::open_in_memory().unwrap();
    let task = a_task(&db, "task:titled", "titled");
    let long = "a".repeat(task::MAX_TITLE_CHARS + 49);
    let edit = move |meta: &WriteMeta, conn: &rusqlite::Connection, text: &str| {
        item::edit_content(
            conn,
            meta,
            task,
            &item::ContentEdit::Replace {
                text,
                expected: None,
            },
            None,
        )
    };
    let text = long.clone();
    let e = db
        .write_txn("t", move |c, m| edit(m, c, &text))
        .unwrap_err()
        .to_string();
    assert!(e.contains(&task::MAX_TITLE_CHARS.to_string()), "{e}");
    let text = long.clone();
    db.write_txn("t", move |c, _| {
        let kernel = WriteMeta::for_test_with(1_000_000, "t", Registry::new(&[])?);
        edit(&kernel, c, &text)
    })
    .unwrap();
    let stored = db
        .read(move |c| item::get_content(c, task))
        .unwrap()
        .unwrap_or_default();
    assert_eq!(stored, long);
}

/// Removing an item runs every registered hook in the removal's transaction; with none registered
/// (kernel-only), the removal still succeeds and runs none.
#[test]
fn a_removal_under_a_kernel_only_registry_runs_no_hook() {
    let db = Db::open_in_memory().unwrap();
    let task = a_task(&db, "task:gone", "gone");
    let (_, token) = db
        .write_txn("t", move |c, m| {
            crate::roles::mint(
                c,
                m,
                crate::roles::Minter::Operator,
                crate::roles::Role::Implementer,
                "i",
                Some(task),
            )
        })
        .unwrap();
    db.write_txn("t", move |c, _| {
        let kernel = WriteMeta::for_test_with(1_000_000, "t", Registry::new(&[])?);
        item::remove(c, &kernel, task, true)
    })
    .unwrap();
    // Work's hook did not run, so the grant was not revoked (the in-tree removal revokes it:
    // `roles::tests::deleting_a_task_revokes_its_grants_and_keeps_them_listed`).
    assert!(db
        .read(move |c| crate::roles::resolve(c, &token))
        .unwrap()
        .is_some());
}

// ---- T9: query predicates ----------------------------------------------------------------------

/// What a database opened kernel-only by this build parses under: no extension registered, every
/// one known.
fn kernel_knowing() -> Registry {
    Registry::new(&[]).unwrap().knowing(EXTENSIONS).unwrap()
}

#[test]
fn kernel_only_parsing_refuses_an_extensions_predicate_naming_it() {
    let registry = kernel_knowing();
    for dsl in ["phase:design", "-phase:design"] {
        let e = query::parse(&registry, dsl).unwrap_err().to_string();
        assert!(e.contains("`phase:`"), "{e}");
        assert!(e.contains("extension `work`"), "{e}");
        assert!(e.contains("registered predicates are none"), "{e}");
    }
    let e = query::parse(&registry, "is:unplanned")
        .unwrap_err()
        .to_string();
    assert!(e.contains("the `is:` predicates are ready"), "{e}");
    assert!(
        !e.contains("unplanned,") && !e.ends_with("unplanned"),
        "{e}"
    );
    let e = query::parse(&registry, "-is:unplanned")
        .unwrap_err()
        .to_string();
    assert!(e.contains("no `-is:` predicate is registered"), "{e}");
    // A word with a colon no extension of this build registers stays a word.
    let q = query::parse(&registry, "content:x").unwrap();
    assert_eq!(q.fts.as_deref(), Some("content:x"));
    // The kernel's own predicates parse as before.
    let q = query::parse(&registry, "kind:task is:ready").unwrap();
    assert!(q.ready && q.predicates.is_empty());
}

#[test]
fn phase_and_unplanned_parse_and_evaluate_through_the_registry() {
    let db = Db::open_in_memory().unwrap();
    let task = a_task(&db, "task:planned", "planned");
    let found = |dsl: &'static str| {
        db.read(move |c| query::parse(c.registry(), dsl)?.evaluate(c))
            .unwrap()
    };
    assert!(found("kind:task phase:design").contains(&task));
    assert!(!found("kind:task -phase:design").contains(&task));
    assert!(found("kind:task phase:implement phase:design").contains(&task));
    assert!(!found("kind:task -phase:implement -phase:design").contains(&task));
    // Filed in its repo's Open work inbox step, the task is planned.
    assert!(!found("kind:task is:unplanned").contains(&task));
    assert!(found("kind:task -is:unplanned").contains(&task));
    let q = db
        .read(|c| query::parse(c.registry(), "phase:design ns:tasks/**"))
        .unwrap();
    assert_eq!(q.scope, Scope::Subtree("tasks".to_owned()));
    assert_eq!(
        q.predicates[0].predicate,
        &crate::workflow::store::PHASE_PREDICATE
    );
}

/// A view saved with `phase:` fails loudly when the database is opened kernel-only: never an empty
/// answer. A database `work` migrated is refused a kernel-only open outright, by its history; the
/// view is therefore written as a build knowing `work` writes it into a kernel-only database, so
/// that the read, not the open, is what refuses.
#[test]
fn a_saved_phase_view_fails_loudly_on_a_kernel_only_database() {
    let dir = tempfile::tempdir().unwrap();
    let migrated = dir.path().join("work.db");
    let db = crate::open_knowing(&migrated, &[&crate::task::EXTENSION]).unwrap();
    db.write_txn("t", |c, m| {
        view::save(c, m, "by-phase", "kind:task phase:design")
    })
    .unwrap();
    drop(db);
    assert!(
        crate::open_knowing(&migrated, &[]).is_err(),
        "a database work migrated opened kernel-only"
    );
    let path = dir.path().join("jkb.db");
    let kernel = crate::open_knowing(&path, &[]).unwrap();
    kernel
        .write_txn("t", |c, _| {
            c.execute(
                "INSERT INTO items (uid, kind, content)
                 VALUES ('view:by-phase', 'view', 'kind:task phase:design')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let e = kernel
        .read(|c| view::run(c, "by-phase"))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("`phase:`") && e.contains("extension `work`"),
        "{e}"
    );
    let full = Db::open(&path).unwrap();
    full.read(|c| view::run(c, "by-phase")).unwrap();
}
