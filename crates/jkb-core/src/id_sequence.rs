//! The `items` id high-water mark: reading it, and raising it when it has fallen below an id the
//! store has already used (design D40, D42.1).
//!
//! `items.id` is `AUTOINCREMENT` (V010), so `SQLite` never hands out an id at or below the `items`
//! row of `sqlite_sequence`. That guarantee is only as good as the row: a store whose sequence sits
//! below a once-used id hands that id out again, and every derived row and undo entry keyed by it
//! then names the wrong item. Nothing jkb writes produces such a store — `Db::backup` is
//! `VACUUM INTO`, which copies `sqlite_sequence` verbatim — but a backup taken before that change
//! (a file copied after a checkpoint that could fail silently), a raw copy of `jkb.db` without its
//! `-wal`, or a hand edit can.
//!
//! Outside the migrations, this module is the only code that touches `sqlite_sequence`.
//! [`item_sequence`] is the read-only detection `kb.health` reports; [`raise_item_sequence`] is
//! the repair `jkb index --sweep` and `jkb doctor --fix` run.

use rusqlite::{Connection, OptionalExtension};

use crate::{Result, WriteMeta};

/// The state of the `items` row of `sqlite_sequence`, beside the highest id the store remembers
/// using.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemSequence {
    /// The `seq` of the FIRST `items` row — the one `SQLite` reads when it allocates — or `None`
    /// when there is no row.
    pub effective: Option<i64>,
    /// How many `items` rows there are. One on a healthy store; V010 left two, because
    /// `sqlite_sequence` has no key for `INSERT OR IGNORE` to conflict on.
    pub rows: usize,
    /// The highest id the store has used: the larger of `MAX(items.id)` and the highest item id
    /// the changelog records (which remembers ids the table no longer holds). 0 on an empty store.
    pub high_water: i64,
}

impl ItemSequence {
    /// Whether the next id `SQLite` allocates is above every id already used, from one row.
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        self.rows == 1 && self.effective.is_some_and(|seq| seq >= self.high_water)
    }
}

/// What [`raise_item_sequence`] changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceRaise {
    /// The effective sequence before, `None` when the row was missing.
    pub from: Option<i64>,
    /// The sequence after: the one row now left.
    pub to: i64,
}

/// Read the `items` sequence and the store's high-water mark, changing nothing.
///
/// # Errors
/// Returns an error if a query fails.
pub fn item_sequence(conn: &Connection) -> Result<ItemSequence> {
    // `ORDER BY rowid LIMIT 1`: `SQLite`'s autoincrement lookup stops at the first matching row in
    // table order, and ignores any after it.
    let effective = conn
        .prepare_cached(
            "SELECT COALESCE(CAST(seq AS INTEGER), 0) FROM sqlite_sequence
              WHERE name = 'items' ORDER BY rowid LIMIT 1",
        )?
        .query_row([], |row| row.get::<_, i64>(0))
        .optional()?;
    let rows: i64 = conn
        .prepare_cached("SELECT count(*) FROM sqlite_sequence WHERE name = 'items'")?
        .query_row([], |row| row.get(0))?;
    Ok(ItemSequence {
        effective,
        rows: usize::try_from(rows).unwrap_or(usize::MAX),
        high_water: high_water(conn)?,
    })
}

/// The highest id the store has used, from `items` and the changelog — the computation V011 ran.
///
/// `CAST(entity_id AS INTEGER)` yields 0 on non-numeric text, so a stray value can only understate
/// the maximum, never overstate it.
fn high_water(conn: &Connection) -> Result<i64> {
    Ok(conn
        .prepare_cached(
            "SELECT MAX(high_water) FROM (
                 SELECT COALESCE(MAX(id), 0) AS high_water FROM items
                 UNION ALL
                 SELECT COALESCE(MAX(CAST(entity_id AS INTEGER)), 0) AS high_water
                   FROM changelog WHERE entity_type = 'items'
             )",
        )?
        .query_row([], |row| row.get(0))?)
}

/// Raise the `items` sequence to at least every id the store has used and `floor`, leaving exactly
/// one row. Returns what changed, or `None` when the sequence was already one row at that value.
///
/// The same computation as `V011__items_sequence_high_water.sql`, which repaired the sequence once
/// at migration time; this runs it on demand, for a store that lost its high-water mark after that
/// (a restored partial copy, a hand edit). `floor` is a third source only the caller can read —
/// `jkb index --sweep` and `jkb doctor --fix` pass the highest id any vector table holds, read
/// before the sweep drops orphans, because an orphan's id was once used even after its row goes.
///
/// It never lowers: the target is the larger of the high-water mark, `floor`, and the highest
/// `seq` over every `items` row, a duplicate's included. A raise is `SQLite` bookkeeping, not a
/// changelogged mutation: its only inverse would lower the sequence, which is the defect itself.
/// `&WriteMeta` keeps it inside a write transaction all the same.
///
/// The row is replaced rather than updated: `sqlite_sequence` has no key to upsert against, and a
/// delete removes a V010 duplicate along with it.
///
/// # Errors
/// Returns an error if a statement fails.
pub fn raise_item_sequence(
    conn: &Connection,
    _meta: &WriteMeta,
    floor: i64,
) -> Result<Option<SequenceRaise>> {
    let current = item_sequence(conn)?;
    let stored_max: i64 = conn
        .prepare_cached(
            "SELECT COALESCE(MAX(CAST(seq AS INTEGER)), 0) FROM sqlite_sequence
              WHERE name = 'items'",
        )?
        .query_row([], |row| row.get(0))?;
    let target = current.high_water.max(floor).max(stored_max);
    if current.rows == 1 && current.effective == Some(target) {
        return Ok(None);
    }
    conn.prepare_cached("DELETE FROM sqlite_sequence WHERE name = 'items'")?
        .execute([])?;
    conn.prepare_cached("INSERT INTO sqlite_sequence (name, seq) VALUES ('items', ?1)")?
        .execute([target])?;
    Ok(Some(SequenceRaise {
        from: current.effective,
        to: target,
    }))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{item_sequence, raise_item_sequence, ItemSequence, SequenceRaise};
    use crate::item::{self, NewItem};
    use crate::Db;
    use jkb_types::ItemId;

    fn note(uid: &str) -> NewItem {
        NewItem {
            uid: uid.to_owned(),
            kind: "note".to_owned(),
            content: Some(uid.to_owned()),
            content_hash: None,
            mime: None,
        }
    }

    /// Insert `n` notes, returning their ids.
    fn insert(db: &Db, prefix: &str, n: usize) -> Vec<ItemId> {
        let prefix = prefix.to_owned();
        db.write_txn("t", move |c, m| {
            (0..n)
                .map(|i| item::upsert(c, m, &note(&format!("n:{prefix}{i}"))))
                .collect()
        })
        .unwrap()
    }

    fn remove(db: &Db, id: ItemId) {
        db.write_txn("t", move |c, m| item::remove(c, m, id, true).map(|_| ()))
            .unwrap();
    }

    /// Raw test SQL against `sqlite_sequence`: the corruption under test, which no supported path
    /// can produce.
    fn corrupt(db: &Db, sql: &'static str) {
        db.write_txn("t", move |c, _m| Ok(c.execute_batch(sql)?))
            .unwrap();
    }

    fn state(db: &Db) -> ItemSequence {
        db.read(|c| item_sequence(c)).unwrap()
    }

    fn raise(db: &Db, floor: i64) -> Option<SequenceRaise> {
        db.write_txn("t", move |c, m| raise_item_sequence(c, m, floor))
            .unwrap()
    }

    fn seq_rows(db: &Db) -> Vec<i64> {
        db.read(|c| {
            Ok(
                c.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'items' ORDER BY rowid")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?,
            )
        })
        .unwrap()
    }

    fn next_id(db: &Db, uid: &str) -> i64 {
        insert(db, uid, 1)[0].get()
    }

    #[test]
    fn a_fresh_store_is_healthy_and_raising_it_writes_nothing() {
        let db = Db::open_in_memory().unwrap();
        insert(&db, "a", 3);
        let s = state(&db);
        assert!(s.is_healthy(), "{s:?}");
        assert_eq!(s.rows, 1);
        assert_eq!(raise(&db, 0), None);
        assert_eq!(raise(&db, 0), None, "idempotent");
        assert_eq!(state(&db), s, "a no-op raise changed the sequence");
    }

    #[test]
    fn a_sequence_lowered_below_a_deleted_id_is_raised_past_it() {
        let db = Db::open_in_memory().unwrap();
        let ids = insert(&db, "a", 3);
        let top = ids[2].get();
        remove(&db, ids[2]);
        corrupt(
            &db,
            "UPDATE sqlite_sequence SET seq = 1 WHERE name = 'items'",
        );

        let s = state(&db);
        assert!(!s.is_healthy(), "{s:?}");
        assert_eq!((s.effective, s.high_water), (Some(1), top));
        assert_eq!(
            raise(&db, 0),
            Some(SequenceRaise {
                from: Some(1),
                to: top
            })
        );
        assert!(next_id(&db, "b") > top, "the deleted id was reissued");
    }

    #[test]
    fn a_missing_row_is_recreated_above_every_used_id() {
        let db = Db::open_in_memory().unwrap();
        let ids = insert(&db, "a", 3);
        let top = ids[2].get();
        remove(&db, ids[2]);
        corrupt(&db, "DELETE FROM sqlite_sequence WHERE name = 'items'");

        let s = state(&db);
        assert_eq!((s.effective, s.rows), (None, 0));
        assert!(!s.is_healthy());
        assert_eq!(
            raise(&db, 0),
            Some(SequenceRaise {
                from: None,
                to: top
            })
        );
        assert_eq!(seq_rows(&db), [top]);
        assert!(next_id(&db, "b") > top);
    }

    #[test]
    fn the_v010_two_row_shape_is_collapsed_to_one_row_at_the_max() {
        let db = Db::open_in_memory().unwrap();
        let ids = insert(&db, "a", 3);
        let top = ids[2].get();
        remove(&db, ids[2]);
        // The first row low, a second one at the true mark: SQLite reads only the first.
        corrupt(
            &db,
            "DELETE FROM sqlite_sequence WHERE name = 'items';
             INSERT INTO sqlite_sequence (name, seq) VALUES ('items', 1);
             INSERT INTO sqlite_sequence (name, seq) VALUES ('items', 3);",
        );
        assert_eq!(top, 3, "setup: the second row holds the true mark");
        let s = state(&db);
        assert_eq!((s.effective, s.rows), (Some(1), 2));
        assert!(!s.is_healthy());
        raise(&db, 0).expect("a raise");
        assert_eq!(seq_rows(&db), [top]);
        assert!(state(&db).is_healthy());
    }

    #[test]
    fn a_sequence_above_the_high_water_mark_is_never_lowered() {
        let db = Db::open_in_memory().unwrap();
        insert(&db, "a", 3);
        corrupt(
            &db,
            "UPDATE sqlite_sequence SET seq = 40 WHERE name = 'items'",
        );
        assert!(state(&db).is_healthy());
        assert_eq!(raise(&db, 5), None);
        assert_eq!(seq_rows(&db), [40]);
    }

    #[test]
    fn the_floor_raises_past_the_high_water_mark() {
        let db = Db::open_in_memory().unwrap();
        insert(&db, "a", 3);
        assert_eq!(state(&db).high_water, 3);
        assert_eq!(
            raise(&db, 50),
            Some(SequenceRaise {
                from: Some(3),
                to: 50
            })
        );
        assert_eq!(next_id(&db, "b"), 51);
    }

    /// How a test corrupts the sequence after its history ran.
    #[derive(Debug, Clone)]
    enum Corruption {
        /// Lowered to this fraction (0..=100 %) of its value.
        Lowered(u8),
        /// Row removed.
        Removed,
        /// A low row put first, the real one after it.
        DuplicatedLow(u8),
    }

    fn corruption() -> impl Strategy<Value = Corruption> {
        prop_oneof![
            (0u8..=100).prop_map(Corruption::Lowered),
            Just(Corruption::Removed),
            (0u8..=100).prop_map(Corruption::DuplicatedLow),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// Any history of inserts and deletes, then any corruption of the sequence, then a raise:
        /// the next id allocated exceeds every id the store ever held.
        #[test]
        fn after_a_raise_no_used_id_is_reissued(
            ops in proptest::collection::vec(any::<bool>(), 1..24),
            hit in corruption(),
        ) {
            let db = Db::open_in_memory().unwrap();
            let mut live: Vec<ItemId> = Vec::new();
            let mut used = 0;
            for (i, add) in ops.into_iter().enumerate() {
                if add || live.is_empty() {
                    let id = insert(&db, &format!("p{i}-"), 1)[0];
                    used = used.max(id.get());
                    live.push(id);
                } else {
                    // Delete the top one: the id a lowered sequence would reissue first.
                    let id = live.pop().unwrap();
                    remove(&db, id);
                }
            }
            let seq = state(&db).effective.unwrap();
            let low = move |pct: u8| seq * i64::from(pct) / 100;
            db.write_txn("t", move |c, _m| {
                let insert = "INSERT INTO sqlite_sequence (name, seq) VALUES ('items', ?1)";
                match hit {
                    Corruption::Lowered(pct) => {
                        c.execute(
                            "UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'items'",
                            [low(pct)],
                        )?;
                    }
                    Corruption::Removed => {
                        c.execute("DELETE FROM sqlite_sequence WHERE name = 'items'", [])?;
                    }
                    Corruption::DuplicatedLow(pct) => {
                        c.execute("DELETE FROM sqlite_sequence WHERE name = 'items'", [])?;
                        c.execute(insert, [low(pct)])?;
                        c.execute(insert, [seq])?;
                    }
                }
                Ok(())
            })
            .unwrap();

            raise(&db, 0);
            prop_assert!(state(&db).is_healthy());
            let next = next_id(&db, "after");
            prop_assert!(next > used, "id {next} reissued; {used} was already used");
        }
    }
}
