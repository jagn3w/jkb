//! The branch-history record: written only when the answer changes, irreversible, and read back as
//! the set of unrelated branches.

use super::{record, unrelated, History};
use crate::Db;

fn max_changelog(db: &Db) -> i64 {
    db.read(|c| {
        Ok(
            c.query_row("SELECT coalesce(max(id), 0) FROM changelog", [], |r| {
                r.get(0)
            })?,
        )
    })
    .unwrap()
}

fn rec(db: &Db, branch: &'static str, trunk: &'static str, h: History, at: i64) -> bool {
    db.write_txn("t", move |c, m| {
        record(c, m, "repo-a", branch, trunk, h, at)
    })
    .unwrap()
}

/// A listing that says again what is recorded writes nothing, so the floor's `seq` does not move.
#[test]
fn the_same_answer_again_writes_nothing() {
    let db = Db::open_in_memory().unwrap();
    assert!(rec(&db, "fleet/old", "main", History::Unrelated, 10));
    let after_first = max_changelog(&db);
    assert!(!rec(&db, "fleet/old", "main", History::Unrelated, 20));
    assert_eq!(
        max_changelog(&db),
        after_first,
        "a repeat answer was logged"
    );
    let got = db.read(|c| unrelated(c)).unwrap();
    assert_eq!(got.get(&("repo-a".into(), "fleet/old".into())), Some(&10));
}

/// A changed answer (a recycled name cut from the new trunk) replaces the row, and a branch that
/// shares history is not unrelated.
#[test]
fn a_changed_answer_replaces_the_row() {
    let db = Db::open_in_memory().unwrap();
    assert!(rec(&db, "fleet/old", "main", History::Unrelated, 10));
    assert!(rec(&db, "fleet/old", "main", History::Shared, 30));
    assert!(rec(&db, "fleet/new", "main", History::Shared, 30));
    assert!(db.read(|c| unrelated(c)).unwrap().is_empty());
    // Measured against another trunk is a new answer too.
    assert!(rec(&db, "fleet/new", "trunk", History::Shared, 40));
}

/// An empty name is refused rather than recorded.
#[test]
fn an_empty_name_is_refused() {
    let db = Db::open_in_memory().unwrap();
    let r = db.write_txn("t", |c, m| {
        record(c, m, "repo-a", " ", "main", History::Unrelated, 1)
    });
    assert!(r.is_err());
}
