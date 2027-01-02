//! The extension contract: the registry's rules, the open guards, the per-extension migration
//! sequences, and the schema a database reaches by every route.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use refinery::{Migration, Runner};
use rusqlite::types::Value;
use rusqlite::Connection;

use super::{
    history_table, Extension, Migrations, Provide, Registry, Slot, TableSpec, HISTORY_PREFIX,
    KERNEL,
};
use crate::{Db, Error, EXTENSIONS};

// ---- registry rules ------------------------------------------------------------------------

fn refusal(listed: &[&'static Extension]) -> String {
    match Registry::new(listed) {
        Err(Error::Extension(message)) => message,
        Err(other) => panic!("expected an extension refusal, got {other:?}"),
        Ok(registry) => panic!("expected a refusal, got {registry:?}"),
    }
}

static ALPHA: Extension = Extension {
    name: "alpha",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

static BETA: Extension = Extension {
    name: "beta",
    requires: &[&ALPHA],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

static AARDVARK: Extension = Extension {
    name: "aardvark",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn naming_an_extension_pulls_in_what_it_requires_in_dependency_order() {
    let registry = Registry::new(&[&BETA]).unwrap();
    let names: Vec<&str> = registry.extensions().iter().map(|e| e.name).collect();
    assert_eq!(names, ["kernel", "alpha", "beta"]);
    assert!(registry.contains("alpha"));
}

#[test]
fn ties_in_dependency_order_are_broken_by_name() {
    let registry = Registry::new(&[&BETA, &AARDVARK]).unwrap();
    let names: Vec<&str> = registry.extensions().iter().map(|e| e.name).collect();
    assert_eq!(names, ["kernel", "aardvark", "alpha", "beta"]);
}

#[test]
fn one_extension_listed_twice_is_one_extension() {
    let registry = Registry::new(&[&ALPHA, &BETA, &ALPHA, &KERNEL]).unwrap();
    assert_eq!(registry.extensions().len(), 3);
}

static ALPHA_AGAIN: Extension = Extension {
    name: "alpha",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn two_extensions_with_one_name_are_refused() {
    let message = refusal(&[&ALPHA, &ALPHA_AGAIN]);
    assert!(
        message.contains("two extensions are named `alpha`"),
        "{message}"
    );
}

static IMPOSTOR_KERNEL: Extension = Extension {
    name: "kernel",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn an_extension_cannot_take_the_kernels_name() {
    let message = refusal(&[&IMPOSTOR_KERNEL]);
    assert!(
        message.contains("two extensions are named `kernel`"),
        "{message}"
    );
}

static BAD_NAME: Extension = Extension {
    name: "Bad-Name",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

static EMPTY_NAME: Extension = Extension {
    name: "",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn a_malformed_name_is_refused() {
    for bad in [&BAD_NAME, &EMPTY_NAME] {
        let message = refusal(&[bad]);
        assert!(message.contains("is not [a-z][a-z0-9_]*"), "{message}");
    }
}

static CYCLE_A: Extension = Extension {
    name: "cycle_a",
    requires: &[&CYCLE_B],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

static CYCLE_B: Extension = Extension {
    name: "cycle_b",
    requires: &[&CYCLE_A],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn a_requires_cycle_is_refused_naming_its_members() {
    let message = refusal(&[&CYCLE_A, &ALPHA]);
    assert!(message.contains("`cycle_a`, `cycle_b`"), "{message}");
    assert!(message.contains("cycle"), "{message}");
    assert!(!message.contains("alpha"), "{message}");
}

static CLAIMS_ITEMS: Extension = Extension {
    name: "claims_items",
    requires: &[],
    migrations: None,
    tables: &[TableSpec::new("items")],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn a_table_claimed_twice_is_refused_naming_both_owners() {
    let message = refusal(&[&CLAIMS_ITEMS]);
    assert!(
        message.contains("table `items` is claimed by both `kernel` and `claims_items`"),
        "{message}"
    );
}

static RETIRES_ITEMS: Extension = Extension {
    name: "retires_items",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &["items"],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

static DECLARES_AND_RETIRES: Extension = Extension {
    name: "declares_and_retires",
    requires: &[],
    migrations: None,
    tables: &[TableSpec::new("both_ways")],
    retired: &["both_ways"],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

static RETIRES_GONE: Extension = Extension {
    name: "retires_gone",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &["gone"],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

static RETIRES_GONE_TOO: Extension = Extension {
    name: "retires_gone_too",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &["gone"],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

/// A name is declared or retired, never both: across two extensions (the kernel declares `items`)
/// and within one.
#[test]
fn a_table_both_declared_and_retired_is_refused() {
    let message = refusal(&[&RETIRES_ITEMS]);
    assert!(
        message.contains("table `items` is retired by `retires_items` and declared by `kernel`"),
        "{message}"
    );
    let message = refusal(&[&DECLARES_AND_RETIRES]);
    assert!(
        message.contains(
            "table `both_ways` is retired by `declares_and_retires` and declared by \
             `declares_and_retires`"
        ),
        "{message}"
    );
}

/// A table is retired by the one extension that owned it, not by two.
#[test]
fn a_table_retired_twice_is_refused_naming_both() {
    let message = refusal(&[&RETIRES_GONE, &RETIRES_GONE_TOO]);
    assert!(
        message.contains("table `gone` is retired by both `retires_gone` and `retires_gone_too`"),
        "{message}"
    );
}

/// The open refuses a database that still holds a table its owner retired, so a migration that
/// retires a table and forgets to drop it fails; a fresh database, whose migration dropped it,
/// opens.
#[test]
fn a_database_still_holding_a_retired_table_is_refused() {
    let registry = crate::in_tree_registry().unwrap();
    assert_eq!(registry.retired_by("vector_sources"), Some("kernel"));
    let conn = crate::db::open_in_memory().unwrap();
    super::check_live_schema(&conn, &registry).expect("a fresh database opens");
    conn.execute_batch("CREATE TABLE vector_sources (item_id INTEGER);")
        .unwrap();
    let message = super::check_live_schema(&conn, &registry)
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("retired table `vector_sources`, which this database still has"),
        "{message}"
    );
}

trait Answer: Sync {
    fn answer(&self) -> i64;
}

struct FortyTwo;

impl Answer for FortyTwo {
    fn answer(&self) -> i64 {
        42
    }
}

static ANSWER: Slot<dyn Answer> = Slot::new("answer");

static FILLS_ANSWER: Extension = Extension {
    name: "fills_answer",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[Provide::new(&ANSWER, &(&FortyTwo as &dyn Answer))],
};

static FILLS_ANSWER_TOO: Extension = Extension {
    name: "fills_answer_too",
    requires: &[],
    migrations: None,
    tables: &[],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[Provide::new(&ANSWER, &(&FortyTwo as &dyn Answer))],
};

static OTHER_SLOT: Slot<dyn Answer> = Slot::new("other");

#[test]
fn a_filled_slot_answers_and_an_unfilled_one_is_none() {
    let registry = Registry::new(&[&FILLS_ANSWER]).unwrap();
    assert_eq!(registry.get(&ANSWER).map(Answer::answer), Some(42));
    assert!(
        registry.get(&OTHER_SLOT).is_none(),
        "another slot is not this one"
    );
    assert!(Registry::new(&[]).unwrap().get(&ANSWER).is_none());
    assert_eq!(ANSWER.name(), "answer");
}

#[test]
fn a_slot_filled_twice_is_refused() {
    let message = refusal(&[&FILLS_ANSWER, &FILLS_ANSWER_TOO]);
    assert!(
        message.contains("slot `answer` is filled by both `fills_answer` and `fills_answer_too`"),
        "{message}"
    );
}

#[test]
fn the_in_tree_extensions_form_a_valid_registry_in_layer_order() {
    let registry = Registry::new(EXTENSIONS).unwrap();
    let names: Vec<&str> = registry.extensions().iter().map(|e| e.name).collect();
    assert_eq!(
        names,
        ["kernel", "mq", "design", "work", "sessions", "exec"]
    );
}

// ---- opening ---------------------------------------------------------------------------------

/// Every table a fresh database has is owned by an extension, or is one the guard skips by kind.
/// A table a migration adds without an owner fails here, before a database holding its rows is
/// refused at open.
#[test]
fn every_table_of_a_fresh_database_has_an_owner() {
    let registry = crate::in_tree_registry().unwrap();
    let conn = crate::db::open_in_memory().unwrap();
    let unowned: Vec<String> = tables(&conn)
        .into_iter()
        .filter(|t| !skipped(t) && registry.owner_of(t).is_none())
        .collect();
    assert!(
        unowned.is_empty(),
        "tables no extension declares in its `tables`: {unowned:?}"
    );
}

/// The tables the open guard skips: `SQLite`'s own, the migration histories and the kernel's
/// derived indexes.
fn skipped(table: &str) -> bool {
    table.starts_with("sqlite_")
        || table == "refinery_schema_history"
        || table.starts_with(HISTORY_PREFIX)
        || super::DERIVED_PREFIXES.iter().any(|p| table.starts_with(p))
}

fn tables(conn: &Connection) -> Vec<String> {
    conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn open_err(path: &Path, extensions: &[&'static Extension]) -> String {
    match crate::open_knowing(path, extensions) {
        Err(Error::Extension(message)) => message,
        Err(other) => panic!("expected an extension refusal, got {other:?}"),
        Ok(_) => panic!("expected the open to be refused"),
    }
}

#[test]
fn a_database_holding_an_extensions_rows_is_refused_without_it_and_opens_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    // Built by the kernel alone: `design` has a migration sequence of its own, and its history
    // would refuse an open without it before its rows do. The frozen legacy sequence made
    // `design_updates`, so a row can be in it all the same.
    let kernel = crate::extension::Registry::new(&[]).unwrap();
    drop(crate::db::open(&path, &kernel).unwrap());

    // Empty, its tables are no one's concern: the kernel alone opens it.
    drop(Db::open_with(&path, &[], &[]).unwrap());

    let conn = crate::db::open(&path, &kernel).unwrap();
    let mut seeder = Seeder::default();
    seeder.seed(&conn, "design_updates", &|_| true);
    drop(conn);

    let message = open_err(&path, &[]);
    assert!(
        message.contains("table `design_updates` holds rows"),
        "{message}"
    );
    assert!(message.contains("extension `design`"), "{message}");
    assert!(message.contains("(kernel)"), "{message}");

    // `mq` alone is not enough either; `design` is, and pulls `mq` in.
    let message = open_err(&path, &[&crate::mq::EXTENSION]);
    assert!(message.contains("(kernel, mq)"), "{message}");
    drop(Db::open_with(&path, &[], &[&crate::design::EXTENSION]).unwrap());
    drop(Db::open(&path).unwrap());
}

/// The autonomy toggle and its nudges are exec's, with the toggle's changelog entity: a database
/// holding a nudge opens only with exec, and its refusal says so.
#[test]
fn the_autonomy_tables_and_their_entity_are_execs() {
    let registry = crate::in_tree_registry().unwrap();
    let toggle = crate::autonomy::CLAUDE_SESSION_AUTONOMY;
    assert_eq!(registry.owner_of("autonomy_nudges"), Some("exec"));
    assert_eq!(registry.owner_of(toggle.as_str()), Some("exec"));
    assert_eq!(registry.entity(toggle.as_str()), Some(toggle));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    // Built without exec, whose migration history would refuse the open before its rows do: the
    // frozen legacy sequence made the table, so a nudge can be in it all the same.
    let without_exec: &[&'static Extension] = &[&crate::claude_session::EXTENSION];
    let conn = crate::db::open(&path, &Registry::new(without_exec).unwrap()).unwrap();
    conn.execute(
        "INSERT INTO autonomy_nudges (session, epoch, created_at, idle_since, fingerprint, \
         ready_count) VALUES ('s', 1, 1, 1, ?1, 1)",
        ["f".repeat(64)],
    )
    .unwrap();
    drop(conn);
    let message = open_err(&path, without_exec);
    assert!(
        message.contains("table `autonomy_nudges` holds rows"),
        "{message}"
    );
    assert!(message.contains("extension `exec`"), "{message}");
    drop(Db::open(&path).unwrap());
}

static NO_SUCH_TABLE: Extension = Extension {
    name: "no_such_table",
    requires: &[],
    migrations: None,
    tables: &[TableSpec::new("no_such_table_anywhere")],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn a_declared_table_the_database_lacks_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let message = open_err(&dir.path().join("jkb.db"), &[&NO_SUCH_TABLE]);
    assert!(
        message.contains(
            "extension `no_such_table` declares table `no_such_table_anywhere`, which this \
             database does not have"
        ),
        "{message}"
    );
}

fn widgets_runner() -> Runner {
    Runner::new(&[
        Migration::unapplied(
            "V1__widgets",
            "CREATE TABLE widgets (id INTEGER PRIMARY KEY, item_id INTEGER REFERENCES items(id));",
        )
        .unwrap(),
        Migration::unapplied(
            "V2__widget_name",
            "ALTER TABLE widgets ADD COLUMN name TEXT;",
        )
        .unwrap(),
    ])
}

fn parts_runner() -> Runner {
    Runner::new(&[Migration::unapplied(
        "V1__parts",
        "CREATE TABLE widget_parts (id INTEGER PRIMARY KEY, \
         widget_id INTEGER NOT NULL REFERENCES widgets(id));",
    )
    .unwrap()])
}

static WIDGETS: Extension = Extension {
    name: "widgets",
    requires: &[],
    migrations: Some(Migrations {
        runner: widgets_runner,
    }),
    tables: &[TableSpec::new("widgets")],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

static PARTS: Extension = Extension {
    name: "parts",
    requires: &[&WIDGETS],
    migrations: Some(Migrations {
        runner: parts_runner,
    }),
    tables: &[TableSpec::new("widget_parts")],
    retired: &[],
    entities: &[],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

fn history(conn: &Connection, table: &str) -> Vec<(i64, String)> {
    conn.prepare(&format!(
        "SELECT version, name FROM {} ORDER BY version",
        super::quoted(table)
    ))
    .unwrap()
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

/// An extension's own sequence runs after the kernel's and after what it requires (`widget_parts`
/// references `widgets`, so the other order fails), and is recorded in its own history, never the
/// kernel's.
#[test]
fn an_extensions_sequence_runs_after_its_dependencies_in_its_own_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    let registry = Registry::new(&[&PARTS]).unwrap();
    let conn = crate::db::open(&path, &registry).unwrap();
    assert_eq!(
        history(&conn, &history_table("widgets")),
        [(1, "widgets".to_owned()), (2, "widget_name".to_owned())]
    );
    assert_eq!(
        history(&conn, &history_table("parts")),
        [(1, "parts".to_owned())]
    );
    let kernel: i64 = conn
        .query_row(
            "SELECT count(*) FROM refinery_schema_history WHERE name IN ('widgets', 'parts')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        kernel, 0,
        "an extension's migration is never in the kernel's history"
    );
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        user_version,
        crate::supported_schema_version(),
        "user_version stays the kernel's"
    );
    conn.execute("INSERT INTO widgets (id, name) VALUES (1, 'w')", [])
        .unwrap();
    conn.execute("INSERT INTO widget_parts (widget_id) VALUES (1)", [])
        .unwrap();
    drop(conn);

    // A second open applies nothing and keeps the rows.
    let conn = crate::db::open(&path, &registry).unwrap();
    assert_eq!(history(&conn, &history_table("parts")).len(), 1);
    drop(conn);

    // Opened without them, the histories alone refuse it.
    let message = open_err(&path, &[]);
    assert!(
        message.contains("migration history `jkb_migrations_parts`"),
        "{message}"
    );
    let message = open_err(&path, &[&WIDGETS]);
    assert!(
        message.contains("migration history `jkb_migrations_parts`"),
        "{message}"
    );
}

#[test]
fn an_unknown_history_is_refused_even_with_no_rows_anywhere() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    drop(Db::open_with(&path, &[], &[&WIDGETS]).unwrap());
    let message = open_err(&path, &[]);
    assert!(
        message.contains(
            "the database holds migration history `jkb_migrations_widgets`, but it was opened \
             without a registered extension `widgets`"
        ),
        "{message}"
    );
}

/// A newer extension sequence refuses the open and, once open, every write — sequence by
/// sequence, as the kernel's does.
#[test]
fn a_newer_extension_sequence_is_refused_at_open_and_at_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    let db = Db::open_with(&path, &[], &[&WIDGETS]).unwrap();
    let second = Db::open_with(&path, &[], &[&WIDGETS]).unwrap();
    db.write_txn("newer jkb", |conn, _| {
        conn.execute(
            "INSERT INTO jkb_migrations_widgets (version, name, applied_on, checksum) \
             VALUES (3, 'from_the_future', '2030-01-01T00:00:00Z', '0')",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let err = second.write_txn("stale", |_, _| Ok(())).unwrap_err();
    assert!(
        matches!(
            err,
            Error::SchemaNewer {
                found: 3,
                supported: 2,
                sequence: "widgets"
            }
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("`widgets` schema 3"), "{err}");
    let Err(err) = Db::open_with(&path, &[], &[&WIDGETS]) else {
        panic!("a newer extension sequence must refuse the open");
    };
    assert!(
        matches!(
            err,
            Error::SchemaNewer {
                sequence: "widgets",
                ..
            }
        ),
        "{err:?}"
    );
}

/// A registered extension that has no migrations supports its sequence to version 0, so a history
/// of it is a NEWER binary's — `SchemaNewer`, which the daemon answers as 503 ("a newer jkb
/// migrated this") — at the open and at every write; only an unregistered extension's history is
/// an `Extension` refusal.
#[test]
fn a_registered_extensions_newer_history_is_schema_newer_even_without_migrations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    let db = Db::open_with(&path, &[], &[&ALPHA]).unwrap();
    let second = Db::open_with(&path, &[], &[&ALPHA]).unwrap();
    db.write_txn("newer jkb", |conn, _| {
        conn.execute_batch(
            "CREATE TABLE jkb_migrations_alpha (version INT4 PRIMARY KEY, name VARCHAR(255), \
             applied_on VARCHAR(255), checksum VARCHAR(255));
             INSERT INTO jkb_migrations_alpha (version, name, applied_on, checksum)
             VALUES (1, 'from_the_future', '2030-01-01T00:00:00Z', '0');",
        )?;
        Ok(())
    })
    .unwrap();
    let newer = |err: &Error| {
        matches!(
            err,
            Error::SchemaNewer {
                found: 1,
                supported: 0,
                sequence: "alpha"
            }
        )
    };
    let err = second.write_txn("stale", |_, _| Ok(())).unwrap_err();
    assert!(newer(&err), "{err:?}");
    let Err(err) = Db::open_with(&path, &[], &[&ALPHA]) else {
        panic!("a newer history of a registered extension must refuse the open");
    };
    assert!(newer(&err), "{err:?}");
    // Unregistered, the same history is a foreign one.
    let message = open_err(&path, &[]);
    assert!(
        message.contains("without a registered extension `alpha`"),
        "{message}"
    );
}

// ---- entity rules ----------------------------------------------------------------------------

use crate::changelog::{EntitySpec, InsertInverse, Inverse, Op, Selection};

static STRAY_SPEC: EntitySpec = EntitySpec {
    table: "items",
    insert_inverse: InsertInverse::DeleteRow,
    inverses: &[],
    selection: Selection::Work,
    bookkeeping: &[],
};

static STRAY_ENTITY: Extension = Extension {
    name: "stray_entity",
    requires: &[],
    migrations: None,
    tables: &[TableSpec::new("stray_table")],
    retired: &[],
    entities: &[&STRAY_SPEC],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn an_entity_for_a_table_its_owner_does_not_own_is_refused() {
    let message = refusal(&[&STRAY_ENTITY]);
    assert!(
        message.contains(
            "extension `stray_entity` lists an entity for table `items`, which is not one of its \
             tables"
        ),
        "{message}"
    );
}

static TWICE_A: EntitySpec = EntitySpec {
    table: "twice",
    insert_inverse: InsertInverse::DeleteRow,
    inverses: &[],
    selection: Selection::Work,
    bookkeeping: &[],
};

static TWICE_B: EntitySpec = EntitySpec {
    table: "twice",
    insert_inverse: InsertInverse::Never,
    inverses: &[],
    selection: Selection::Work,
    bookkeeping: &[],
};

static LISTS_TWICE: Extension = Extension {
    name: "lists_twice",
    requires: &[],
    migrations: None,
    tables: &[TableSpec::new("twice")],
    retired: &[],
    entities: &[&TWICE_A, &TWICE_B],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn two_entities_for_one_table_are_refused() {
    let message = refusal(&[&LISTS_TWICE]);
    assert!(
        message.contains("an entity for table `twice` is listed by both"),
        "{message}"
    );
}

static INSERT_INVERSE_SPEC: EntitySpec = EntitySpec {
    table: "bad_inverses",
    insert_inverse: InsertInverse::DeleteRow,
    inverses: &[(Op::Insert, Inverse::Columns)],
    selection: Selection::Work,
    bookkeeping: &[],
};

static LISTS_AN_INSERT: Extension = Extension {
    name: "lists_an_insert",
    requires: &[],
    migrations: None,
    tables: &[TableSpec::new("bad_inverses")],
    retired: &[],
    entities: &[&INSERT_INVERSE_SPEC],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

static OP_TWICE_SPEC: EntitySpec = EntitySpec {
    table: "op_twice",
    insert_inverse: InsertInverse::DeleteRow,
    inverses: &[
        (Op::Update, Inverse::Columns),
        (Op::Update, Inverse::ReinsertRow),
    ],
    selection: Selection::Work,
    bookkeeping: &[],
};

static LISTS_AN_OP_TWICE: Extension = Extension {
    name: "lists_an_op_twice",
    requires: &[],
    migrations: None,
    tables: &[TableSpec::new("op_twice")],
    retired: &[],
    entities: &[&OP_TWICE_SPEC],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

#[test]
fn an_entity_listing_an_insert_or_one_op_twice_among_its_inverses_is_refused() {
    let message = refusal(&[&LISTS_AN_INSERT]);
    assert!(
        message
            .contains("the entity for table `bad_inverses` lists an `insert` among its inverses"),
        "{message}"
    );
    let message = refusal(&[&LISTS_AN_OP_TWICE]);
    assert!(
        message.contains("the entity for table `op_twice` lists two inverses for `update`"),
        "{message}"
    );
}

/// The in-tree registry runs its undo participants design first, then work — the order undo's
/// announcements and status restores are written in.
#[test]
fn the_in_tree_undo_participants_run_design_before_work() {
    let registry = Registry::new(EXTENSIONS).unwrap();
    let owners: Vec<&str> = registry
        .extensions()
        .iter()
        .filter(|e| !e.undo.is_empty())
        .map(|e| e.name)
        .collect();
    assert_eq!(owners, ["design", "work"]);
    assert_eq!(registry.undo_participants().count(), 2);
}

/// The kernel's refusal reads exactly as it did before there were other sequences.
#[test]
fn the_kernels_newer_refusal_reads_as_before() {
    let err = Error::SchemaNewer {
        found: 9,
        supported: 8,
        sequence: KERNEL.name,
    };
    assert_eq!(
        err.to_string(),
        "the database is at schema 9 and this jkb knows only up to 8; it was migrated by a newer \
         jkb — run that one"
    );
}

#[test]
fn a_conn_and_its_write_meta_hand_out_the_registry_the_database_was_opened_with() {
    let db = Db::open_in_memory_with(&[], &[&BETA]).unwrap();
    assert!(db.registry().contains("alpha"));
    let (from_conn, from_meta) = db
        .write_txn("t", |conn, meta| {
            Ok((
                conn.registry().contains("beta"),
                meta.registry().contains("beta"),
            ))
        })
        .unwrap();
    assert!(from_conn && from_meta);
    let in_reader = db
        .reader()
        .unwrap()
        .read(|conn| Ok(conn.registry().contains("alpha")))
        .unwrap();
    assert!(in_reader);
    let in_tree = Db::open_in_memory().unwrap();
    assert!(in_tree.registry().contains("exec"));
}

// ---- schema equivalence -----------------------------------------------------------------------

/// Inserts one row into a table, choosing a value for every column that must have one: a parent's
/// own value for a foreign key (seeding the parent first), a typed constant otherwise. CHECK
/// constraints are suspended while it runs — the row exists to make a table non-empty, not to be
/// meaningful.
#[derive(Default)]
struct Seeder {
    /// Each seeded table's row, column by column.
    seeded: BTreeMap<String, BTreeMap<String, Value>>,
}

struct Column {
    name: String,
    declared: String,
    not_null: bool,
    has_default: bool,
    pk: bool,
}

impl Seeder {
    /// Seed `table` (and, first, every parent a NOT NULL foreign key needs, if `allowed`).
    fn seed(&mut self, conn: &Connection, table: &str, allowed: &dyn Fn(&str) -> bool) {
        if self.seeded.contains_key(table) {
            return;
        }
        // A table a migration already filled (the `_sys` namespaces) keeps its row, which a child's
        // foreign key may name.
        let mut existing = conn
            .prepare(&format!("SELECT * FROM {} LIMIT 1", super::quoted(table)))
            .unwrap();
        let names: Vec<String> = existing.column_names().map(str::to_owned).collect();
        let found: Option<BTreeMap<String, Value>> = existing
            .query_row([], |r| {
                Ok(names
                    .iter()
                    .enumerate()
                    .map(|(i, n)| (n.clone(), r.get::<_, Value>(i).unwrap()))
                    .collect())
            })
            .ok();
        drop(existing);
        if let Some(row) = found {
            self.seeded.insert(table.to_owned(), row);
            return;
        }
        assert!(
            allowed(table),
            "seeding {table} is not allowed at this step"
        );
        let columns: Vec<Column> = conn
            .prepare("SELECT name, type, \"notnull\", dflt_value IS NOT NULL, pk FROM pragma_table_info(?1)")
            .unwrap()
            .query_map([table], |r| {
                Ok(Column {
                    name: r.get(0)?,
                    declared: r.get::<_, String>(1)?.to_ascii_uppercase(),
                    not_null: r.get(2)?,
                    has_default: r.get(3)?,
                    pk: r.get::<_, i64>(4)? > 0,
                })
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let fks: Vec<(String, String, Option<String>)> = conn
            .prepare("SELECT \"table\", \"from\", \"to\" FROM pragma_foreign_key_list(?1)")
            .unwrap()
            .query_map([table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();

        let mut row: BTreeMap<String, Value> = BTreeMap::new();
        for column in &columns {
            let fk = fks.iter().find(|(_, from, _)| *from == column.name);
            let value = match fk {
                Some((parent, _, to)) if (column.not_null || column.pk) && parent != table => {
                    self.seed(conn, parent, allowed);
                    let to = to.clone().unwrap_or_else(|| primary_key(conn, parent));
                    self.seeded[parent.as_str()][to.as_str()].clone()
                }
                Some(_) => Value::Null,
                None if column.pk || (column.not_null && !column.has_default) => {
                    constant(&column.declared)
                }
                None => continue,
            };
            row.insert(column.name.clone(), value);
        }
        let names: Vec<String> = row.keys().map(|c| super::quoted(c)).collect();
        let marks: Vec<String> = (1..=row.len()).map(|i| format!("?{i}")).collect();
        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({})",
            super::quoted(table),
            names.join(", "),
            marks.join(", ")
        );
        conn.execute_batch("PRAGMA ignore_check_constraints = ON;")
            .unwrap();
        let inserted = conn.execute(&sql, rusqlite::params_from_iter(row.values()));
        conn.execute_batch("PRAGMA ignore_check_constraints = OFF;")
            .unwrap();
        inserted.unwrap_or_else(|e| panic!("seeding {table}: {e} ({sql})"));
        self.seeded.insert(table.to_owned(), row);
    }
}

fn primary_key(conn: &Connection, table: &str) -> String {
    conn.query_row(
        "SELECT name FROM pragma_table_info(?1) WHERE pk = 1",
        [table],
        |r| r.get(0),
    )
    .unwrap()
}

/// A value of the column's declared affinity: integers for integers (1 also suits a boolean), a
/// JSON object for text, so a trigger that reads it as JSON parses it.
fn constant(declared: &str) -> Value {
    if declared.contains("INT") {
        Value::Integer(1)
    } else if declared.contains("REAL") || declared.contains("FLOA") || declared.contains("DOUB") {
        Value::Real(1.0)
    } else if declared.contains("BLOB") {
        Value::Blob(vec![0])
    } else {
        Value::Text("{}".to_owned())
    }
}

/// A database's schema, normalized for comparison: every `sqlite_master` row with its SQL's
/// whitespace collapsed, every table's columns, indexes and foreign keys, and every migration
/// history's versions, names and checksums (not when they were applied).
fn dump(conn: &Connection) -> String {
    let mut out = String::new();
    let master: Vec<(String, String, String, Option<String>)> = conn
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for (kind, name, table, sql) in &master {
        let sql = sql
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        writeln!(out, "{kind} {name} on {table}: {sql}").unwrap();
    }
    for table in tables(conn) {
        for pragma in ["table_info", "index_list", "foreign_key_list"] {
            let mut stmt = conn
                .prepare(&format!("SELECT * FROM pragma_{pragma}(?1)"))
                .unwrap();
            let width = stmt.column_count();
            let rows: Vec<String> = stmt
                .query_map([&table], |r| {
                    Ok((0..width)
                        .map(|i| format!("{:?}", r.get::<_, Value>(i).unwrap()))
                        .collect::<Vec<_>>()
                        .join("|"))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let mut rows = rows;
            rows.sort();
            writeln!(out, "{pragma}({table}): {rows:?}").unwrap();
        }
        if table == "refinery_schema_history" || table.starts_with(HISTORY_PREFIX) {
            let rows: Vec<(i64, String, String)> = conn
                .prepare(&format!(
                    "SELECT version, name, checksum FROM {} ORDER BY version",
                    super::quoted(&table)
                ))
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            writeln!(out, "history {table}: {rows:?}").unwrap();
        }
    }
    out
}

/// What every pre-split binary produced: the frozen legacy sequence alone, by the harness it ran
/// under, on a fresh database — written to `path` with `VACUUM INTO` (a database file is opened
/// only by `db::open`).
fn legacy_database(path: &Path, seed: bool) {
    let mut conn = Connection::open_in_memory().unwrap();
    let verdict = Ok(());
    crate::migrate::run_with(&mut conn, &crate::migrate::kernel_runner(), &verdict).unwrap();
    if seed {
        let mut seeder = Seeder::default();
        for table in tables(&conn) {
            if !skipped(&table) {
                seeder.seed(&conn, &table, &|_| true);
            }
        }
        let violations: i64 = conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            violations, 0,
            "the seeded fixture must be referentially whole"
        );
    }
    conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
}

/// Each topological prefix of the in-tree registry: the kernel alone, then with each extension in
/// dependency order.
fn prefixes() -> Vec<Vec<&'static Extension>> {
    let registry = crate::in_tree_registry().unwrap();
    let ordered: Vec<&'static Extension> = registry.extensions()[1..].to_vec();
    (0..=ordered.len()).map(|n| ordered[..n].to_vec()).collect()
}

fn dump_of(path: &Path) -> String {
    let conn = crate::db::open(path, &crate::in_tree_registry().unwrap()).unwrap();
    dump(&conn)
}

/// A fresh database, one the frozen legacy sequence built (with a row in every table) and then
/// the current binary opened, and one opened by each topological prefix of the registry in turn
/// (writing a row into each newly registered extension's tables) reach one schema.
#[test]
fn fresh_legacy_migrated_and_staggered_databases_reach_one_schema() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = dump(&crate::db::open_in_memory().unwrap());

    let legacy = dir.path().join("legacy.db");
    legacy_database(&legacy, true);
    let legacy_dump = dump_of(&legacy);
    assert_eq!(fresh, legacy_dump, "legacy-migrated differs from fresh");

    let staggered = dir.path().join("staggered.db");
    let mut seeder = Seeder::default();
    let mut owned: BTreeSet<&'static str> = BTreeSet::new();
    for prefix in prefixes() {
        let registry = Registry::new(&prefix).unwrap();
        let conn = crate::db::open(&staggered, &registry)
            .unwrap_or_else(|e| panic!("opening with {registry:?}: {e}"));
        for ext in registry.extensions() {
            owned.extend(ext.tables.iter().map(|t| t.name));
        }
        let allowed = |t: &str| owned.contains(t);
        for ext in registry.extensions() {
            for table in ext.tables {
                seeder.seed(&conn, table.name, &allowed);
            }
        }
    }
    assert_eq!(fresh, dump_of(&staggered), "staggered differs from fresh");
}

/// The unseeded legacy database opens with every prefix of the registry (its domain tables are
/// empty); seeded, it opens with every extension, and a strict prefix refuses it naming a table it
/// does not own.
#[test]
fn a_legacy_database_opens_with_every_prefix_until_it_holds_their_rows() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.db");
    legacy_database(&empty, false);
    for prefix in prefixes() {
        Db::open_with(&empty, &[], &prefix).unwrap_or_else(|e| {
            panic!(
                "an empty legacy database must open with {prefix:?}: {e}",
                prefix = prefix.iter().map(|e| e.name).collect::<Vec<_>>()
            )
        });
    }

    let seeded = dir.path().join("seeded.db");
    legacy_database(&seeded, true);
    let all = prefixes();
    for prefix in &all[..all.len() - 1] {
        let message = open_err(&seeded, prefix);
        assert!(message.contains("holds rows"), "{message}");
    }
    drop(Db::open(&seeded).unwrap());
}

/// The frozen legacy sequence: every migration a pre-split binary could have applied, by name and
/// by the blake3 of its file. Refinery notices an edited migration only on a database that already
/// applied it; this notices it in CI. A kernel migration after these is allowed and not pinned.
///
/// One `<blake3>  <file>` line per migration, in version order (the form `b3sum` prints).
pub(crate) const LEGACY: &str = "\
1de16e3dbb5e5e210efcca4a081d1834f3d684f48f072d9eb1a838cb38feea40  V001__init.sql
99f333403dd7ef8071a8c58b573b26f4d15a29e48e72510cafc27d67f780726a  V002__fts.sql
f2b06efcd61c1a197eb762fc1c4289fe930ee460a399ee362d21452c2a4fe802  V003__embeddings_meta_version.sql
fa291f4524d1e079bbc08e90ed5ac6017e6dc8d36cf1dd0e9bb61858fdc208c4  V004__sync_journal.sql
ac546050116748ca6d8a915b3d0a8e83e090035fa4fb09cc6827a55b10e6cb75  V005__task_claims.sql
8bc7019de5acacf6a1a901120d7f64c0d8d90c6b4b742c096e60e4701687a582  V006__items_status_check.sql
5841ae3241e9a5004a76fb3c5b85676b2d45911e8085e23a3c4c08c457671272  V007__memory_core.sql
6e6cb620c09582f52d4162b5242b02a3fc77a1458d0ba06b0b3bce663f2f5be4  V008__reserved_namespace_types.sql
716f688b861e19e143a278dfcc3f16ffca2dbb1d8042f6b72bcd3f96bbdd23d6  V009__item_containment.sql
7b87a892adfc1864cd50c5f1b5be0fdb36726227b952158946bdef0f1c37a6cf  V010__items_autoincrement.sql
d5fe6173f062418cad25d08e8e95541992d89b030c608fec3becc03eee16276e  V011__items_sequence_high_water.sql
24b8574f9c74e40c2c677343ae4f6495944f7776cf8d6f778458015d2c7914ce  V012__sync_document_structure.sql
bcb99b551d2f37e3f0a1193b1dba9524b3d2f2623764499051ee674019a2cc33  V013__branch_records.sql
7a391cc469628f722d0c10d6c2b68f9e053d6b5eaa0515b619f2182dfcd071c1  V014__undo_watermark.sql
b32956c5be511f5f5a89adf38ea933e94138597ef923860ff0d5397717318da3  V015__task_transitions.sql
afb21bc75ba83113e0da3ec907263efc123a8fb879ec0d8a0cc1bf9c54157515  V016__drop_branch_records.sql
ebb64cb1d997ce6f8b3fec62befb2a8d82ef34e193daf0873753b314f213f1bf  V017__message_queue.sql
bc17fc8b04b1b4fa9a4f0e63d714bf7cc8f07026d60a33cf4a4363f33ed5d4ad  V018__notify_sessions.sql
70af4d2ee4c0ee948fe0ca018e9af69805fdcd4bbe3ca13913b5f30a0cb249a2  V019__claude_sessions.sql
b02d4ecb4b7c4ef2923feae041de35ee0c372bd7e0eb286c83873688a6e9093f  V020__removals_and_leases.sql
16e98ea80d8d439e446c7d651b19c12940420cf32ea379abd3987892c8591641  V021__edge_walk_indexes.sql
92c43f2353601a889001f0c671ffc1b5f26892c07743d470007d3f47d95e20d0  V022__roles_and_workflows.sql
0de646ac9936d88f752982a40b7615731061287ba7656c70ca2c61d5d1399a01  V023__reviews_out_of_tags.sql
92d7018ec04defe4212c9444c3f3789b7a7adcb697bf9180dcfa816413e3e5c6  V024__designs.sql
a673bf9de4847a9120eba3958f42a074351eb711997cb610931375f5273e8ca4  V025__workflow_agents.sql
3eef6350e5ae21bc43b50b16cb01ea8eb50a4674e274e4d8670224d920b6d2c3  V026__design_exports.sql
7055c5c69faf040b949e42e56deec9dcb8c516d54abe028a597a23bb4b2ebee4  V027__edges_namespaces_autoincrement.sql
1eeba0baa6085ee5b656692b7dd3adf7cf56d11b2d66228023e50332a1b758cb  V028__drop_task_transitions_branch_index.sql
83d49e312a94fda1ad7451ad7d08bebe41aa2699599c41c3a59dfd08261e73e7  V029__placements_tags_autoincrement.sql
e2039dec79dded7f1cb7e7f47fa120cfd727794b835c1e5acdc47ee7727d0980  V030__vector_provenance.sql
6e46a47068847caba55d2170d97de1a5ed582f5a4a86939d515d5ba7f357b1ec  V031__exec_requests.sql
8395c10d2071a6e47caaff496b89fc7a160b5b9c93bb02273de6b91d441689fa  V032__strategy_describe.sql
266bbb7d976185ce28987dfaeb889c54c4d3187b4d0649fff6a006aa8035bde3  V033__tag_review_findings.sql
6a37191677294ed871a0d70b02d27a1aef9107cfa712dd1d0e6c883a65a09b58  V034__found_in_edges.sql
aa27431ca98b0b6222bef106b405204dc0dae945dd4ebd5bb004404c695e82a2  V035__exec_delivery.sql
011700a1a3e2ef29836cb26353092542d08924a8f200f0362774588d528fd214  V036__changelog_entity_index.sql
5646a6a9d0a832a6cc2f572dd8aadeb4a951188763c9632107d9ea87a8edcc67  V037__claude_session_names.sql
0b7e84804f30e037ec1a4c0153fdead828c502754a545bb6785e91cc0f58e408  V038__claude_subagent_ends.sql
cc0f81d35a593cb7cd8cb39ed8c401aa7934983abcbb4fc20ad6845a505056a7  V039__claude_subagent_activity.sql
8c6a44791300381b1ea59862e0d65c01511da3698e197ba52d021e1ced91fa99  V040__claude_session_strategies.sql
e26ebf474d534ac3a6496ec3335b095e20000bbfde673a21303f66efefea3a91  V041__design_authorship.sql
4f5358a4c9103d6f893e9da857bf26239e27510e393c65978ff6b53351ea6da8  V042__claude_session_process_start.sql
4a54e4397b9e3ff7516f7bc311ad9a60bd1c45bef4d8d629dcd9592e03dd7d1a  V043__workflow_decisions.sql
c6e97e826c9c0d51d356fe19698ffe116171bbc81d86733cad603962242c5f13  V044__exec_land.sql
08a231cd0be97bb289e541bdbf85772cd3262924f6a8fb13926465a93cde7daa  V045__check_runs.sql
641d6799ca8ce7ef9d334d28e81b0ddc46feb5b14facb919fa17e6564fc016d0  V046__design_history.sql
9ff65e40c303390579553d17ccb4cd23ff527015bc256e1e7acd5203c7db76c4  V047__session_gates.sql
7b4eb947af026ff4befd2b08564342fec0dc791a8ec50bf14c5ff4c8c2c23dab  V048__changelog_item_insert_uid.sql
c80a5f158648736a5bf1969a6e3de8220651c35e19c75964ea3f6bcef4ea07ae  V049__subagents_end_with_their_process.sql
0de89e14760791d4d344e8553666a64ccc2cbb50b090c56401793b7a90c2801b  V050__task_assignments.sql
504b68f3a89ea9bfe046265ea303d552739717c4123a8f0ecb6f2443a53b9418  V051__subagent_trailing_end.sql
56449b065e391f8707fe5fc0634bcde96a226409c9c6e4430eed43ed6b25cb8f  V052__land_runner_polls.sql
f87a426386df278258cd9fc88894fd992aa705583aa847180aa1d42c4d54683a  V053__exec_expire_reason.sql
aaf0c51cac37d9cac8823ab778d3e907a0059e23fee3d2633bf9694947253c49  V054__subagent_last_seen.sql
1827676d685570a91f57255e96b101e6530d45a6517a93cea2a4c55b17a0da99  V055__items_claimed_index.sql
7f68ae4be303672244d4cf9318a5286eca81b02e3afefe1b4fc6f0142c5eb203  V056__exec_chains.sql
656543537a5c2e58df2635798d8adfe5e2f66dfba1fd179dbcb314a70e12db06  V057__check_run_scope.sql
fe5933281e07375020b9eec97f613a033f3aec4bafdd4aca7b757ee1fb9f5a5d  V058__actor_time_indexes.sql
62ee943ea9d15f8b240727772965889ee053ee9292178a8efd910b2e501d9c8a  V059__session_autonomy.sql
a75b48d8d6b5f4ea39f63157ea5c73775d5b01ad791b7136434450c2a2d39ab1  V060__claude_sessions_listing_indexes.sql
d65ce07cda354d37327445c0b9111f1b3f9ce2ba8327fbad53f9158db2fc386e  V061__message_board.sql
b3e73801b8a7d8c5e7481afc85e20cd731a01d5586443e20c139273381e27f17  V062__session_strategy_scope.sql
f96c1695c6257e43f6e2c8778ba41c935899ff1035ef4f3c77b4f9dc3442e156  V063__ci_runs.sql
f0c4d1cc85a8aa81daef60b21b93e390d3e238668cf9cdb0cfaa74a462e6b1d4  V064__exec_delivery_session_index.sql
5df9a0d7dbb928a800c769e19eee579217b587fdfd9a18b2ef548059ef7886d1  V065__check_run_allocation.sql
c5564fab1e3ae314f7fae28d722d5f0524d7291c05815a47ab7ad097862b7231  V066__poll_read_indexes.sql
";

#[test]
fn the_frozen_legacy_migrations_are_unchanged() {
    let dir = crate::manifest_dir().join("src/migrations");
    let mut embedded: Vec<String> = crate::migrate::kernel_runner()
        .get_migrations()
        .iter()
        .map(|m| format!("V{:03}__{}.sql", m.version(), m.name()))
        .collect();
    embedded.sort();
    let pinned: Vec<(&str, &str)> = LEGACY
        .lines()
        .map(|line| line.split_once("  ").unwrap())
        .collect();
    assert_eq!(pinned.len(), 66, "the legacy set is V001 to V066");
    assert!(
        embedded.len() >= pinned.len(),
        "a legacy migration is missing"
    );
    for ((hash, name), actual) in pinned.iter().zip(&embedded) {
        assert_eq!(name, actual, "the legacy sequence is renamed or reordered");
        let bytes = std::fs::read(dir.join(name)).unwrap();
        assert_eq!(
            *hash,
            blake3::hash(&bytes).to_hex().as_str(),
            "{name} is a frozen legacy migration: an applied migration is never edited"
        );
    }
}
