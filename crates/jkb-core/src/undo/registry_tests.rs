//! `undo` reads its whole policy from the registry the database was opened with: an entry no
//! registered extension lists is refused by name, and a hand-written inverse is held to the same
//! judgement as every restore.

use rusqlite::Connection;

use crate::changelog::{CustomInverse, EntitySpec, InsertInverse, Inverse, Op, Overlap, Selection};
use crate::extension::{Extension, Registry, TableSpec};
use crate::WriteMeta;

/// Log one entry by hand, as a binary with other extensions would have.
fn log(conn: &Connection, txn: i64, op: &str, table: &str, id: &str, before: Option<&str>) {
    conn.execute(
        "INSERT INTO changelog (txn_id, op, entity_type, entity_id, before, after, actor)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, 't')",
        rusqlite::params![txn, op, table, id, before],
    )
    .unwrap();
}

/// The second line of defence, behind the open guard: an entry naming an entity the registry does
/// not hold — here a design update, undone under a kernel-only registry — is refused by name,
/// and nothing is changed. Under the in-tree registry the same entry gets as far as design's own
/// check, which is a different refusal.
#[test]
fn an_entry_of_an_unregistered_extension_is_refused_by_name() {
    let conn = crate::db::open_in_memory().unwrap();
    log(&conn, 5, "insert", "design_updates", "1", None);

    let kernel_only = WriteMeta::for_test_with(6, "t", Registry::new(&[]).unwrap());
    let err =
        super::undo(&conn, &kernel_only, 5).expect_err("a design entry was undone kernel-only");
    let message = err.to_string();
    assert!(
        message.contains(
            "`design_updates` is not an entity of the extensions this database was opened with \
             (kernel)"
        ),
        "{message}"
    );
    assert!(message.contains("Nothing was changed"), "{message}");

    let in_tree = WriteMeta::for_test(6, "t");
    let message = super::undo(&conn, &in_tree, 5).unwrap_err().to_string();
    assert!(
        !message.contains("is not an entity"),
        "the in-tree registry does not know design's entity: {message}"
    );
}

/// A custom inverse that changed no row.
static CHANGES_NOTHING: CustomInverse = CustomInverse {
    name: "ChangesNothing",
    apply: |_, _, _| Ok(0),
    overlap: Overlap::Row,
    rowid_key: false,
    zero_is_honest: false,
};

/// The same, declaring that its zero means the promised state already holds.
static ALREADY_DONE: CustomInverse = CustomInverse {
    name: "AlreadyDone",
    apply: |_, _, _| Ok(0),
    overlap: Overlap::Row,
    rowid_key: false,
    zero_is_honest: true,
};

static ZERO_SPEC: EntitySpec = EntitySpec {
    table: "zero_rows",
    insert_inverse: InsertInverse::Never,
    inverses: &[
        (Op::Update, Inverse::Custom(&CHANGES_NOTHING)),
        (Op::Delete, Inverse::Custom(&ALREADY_DONE)),
    ],
    selection: Selection::Work,
    bookkeeping: &[],
};

static ZERO: Extension = Extension {
    name: "zero",
    requires: &[],
    migrations: None,
    tables: &[TableSpec::new("zero_rows")],
    retired: &[],
    entities: &[&ZERO_SPEC],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[],
};

/// A hand-written inverse is judged as every restore is: zero rows changed is a refusal, never
/// "reverted 0 change(s)" with the transaction marked undone — unless the inverse says its zero
/// is honest.
#[test]
fn a_custom_inverse_that_changes_no_row_is_a_refusal() {
    let conn = crate::db::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE zero_rows (id INTEGER PRIMARY KEY)")
        .unwrap();
    log(&conn, 5, "update", "zero_rows", "1", Some(r#"{"id": 1}"#));
    log(&conn, 7, "delete", "zero_rows", "1", Some(r#"{"id": 1}"#));

    let meta = WriteMeta::for_test_with(8, "t", Registry::new(&[&ZERO]).unwrap());
    // The later one first: until it is undone, it is a later writer of the same row.
    assert_eq!(super::undo(&conn, &meta, 7).unwrap(), 0);
    assert!(super::already_undone(&conn, 7).unwrap());

    let message = super::undo(&conn, &meta, 5).unwrap_err().to_string();
    assert!(
        message.contains("the `ChangesNothing` inverse of `update` on `zero_rows` changed no row"),
        "{message}"
    );
    assert!(
        !super::already_undone(&conn, 5).unwrap(),
        "a refused undo was marked done"
    );
}
