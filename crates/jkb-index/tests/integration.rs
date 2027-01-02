//! End-to-end index tests over a real migrated database (via `jkb_core::Db`).
//!
//! The DB is opened via `Db::open_in_memory_with(&[jkb_index::register], jkb_core::EXTENSIONS)`, so core
//! sequences the `sqlite-vec` registration before opening the writer connection. A
//! deterministic fake embedder makes rebuilds reproducible without a live ollama.

use std::sync::Arc;

use jkb_core::item::{upsert, NewItem};
use jkb_core::Db;
use jkb_index::{Dispatcher, FtsIndexer, IndexItem, Indexer, StaleRows, VectorIndexer};
use jkb_types::{Embedder, ItemId, Result as TypesResult};

/// A deterministic, offline embedder: content maps to a fixed unit vector, so the
/// same text always yields the same embedding (making rebuild reproducible).
struct FakeEmbedder {
    model: String,
    dim: usize,
}

impl FakeEmbedder {
    fn arc(model: &str, dim: usize) -> Arc<dyn Embedder + Send + Sync> {
        Arc::new(Self {
            model: model.to_owned(),
            dim,
        })
    }
}

impl Embedder for FakeEmbedder {
    fn model(&self) -> &str {
        &self.model
    }
    fn dim(&self) -> usize {
        self.dim
    }
    fn embed(&self, text: &str) -> TypesResult<Vec<f32>> {
        let mut v = vec![0.0f32; self.dim];
        for (i, b) in text.bytes().enumerate() {
            v[i % self.dim] += f32::from(b);
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for x in &mut v {
                *x /= norm;
            }
        }
        Ok(v)
    }
    fn health_check(&self) -> TypesResult<()> {
        Ok(())
    }
    fn resolved_version(&self) -> TypesResult<Option<String>> {
        Ok(Some(format!("fake:{}", self.model)))
    }
}

/// Open an in-memory DB with `sqlite-vec` registered through core's extension seam
/// (the pattern the CLI/MCP will use).
fn open_db() -> Db {
    Db::open_in_memory_with(&[jkb_index::register], jkb_core::EXTENSIONS).unwrap()
}

/// Insert an item and return its id.
fn add_item(
    conn: &rusqlite::Connection,
    meta: &jkb_core::WriteMeta,
    uid: &str,
    content: &str,
) -> ItemId {
    upsert(
        conn,
        meta,
        &NewItem {
            uid: uid.to_owned(),
            kind: "note".to_owned(),
            content: Some(content.to_owned()),
            content_hash: None,
            mime: None,
        },
    )
    .unwrap()
}

#[test]
fn dispatcher_indexes_and_knn_returns_item_ids_without_a_join() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);

    let apple_id = db
        .write_txn("test", {
            let embedder = embedder.clone();
            move |conn, meta| {
                let dispatcher = Dispatcher::new(vec![
                    Box::new(FtsIndexer::new()),
                    Box::new(VectorIndexer::new(embedder.clone())),
                ]);
                let items = [
                    ("n:apple", "apple orchard fruit harvest"),
                    ("n:rocket", "rocket engine thrust orbit"),
                    ("n:ocean", "ocean tide wave current"),
                ];
                let mut apple_id = ItemId::new(0);
                for (uid, content) in items {
                    let id = add_item(conn, meta, uid, content);
                    if uid == "n:apple" {
                        apple_id = id;
                    }
                    let embedding = embedder.embed(content).unwrap();
                    dispatcher
                        .on_upsert(
                            conn,
                            &IndexItem {
                                id,
                                kind: "note",
                                mime: None,
                                content: Some(content),
                                content_rev: 0,
                                embedding: Some(&embedding),
                            },
                        )
                        .unwrap();
                }
                Ok(apple_id)
            }
        })
        .unwrap();

    // Query near the apple item; nearest neighbour should be the apple item id.
    let nearest = db
        .read({
            let embedder = embedder.clone();
            move |conn| {
                let vector = VectorIndexer::new(embedder.clone());
                let q = embedder.embed("apple fruit orchard").unwrap();
                let hits = vector.knn(conn, &q, 3).unwrap();
                Ok(hits)
            }
        })
        .unwrap();

    assert_eq!(nearest.first().map(|(id, _)| *id), Some(apple_id));
    assert_eq!(nearest.len(), 3);
}

#[test]
fn fts_reflects_inserts_and_updates() {
    let db = open_db();

    let id = db
        .write_txn("test", |conn, meta| {
            Ok(add_item(conn, meta, "n:1", "the quick brown fox"))
        })
        .unwrap();

    let hits_brown = db
        .read(|conn| Ok(FtsIndexer::new().search(conn, "brown", 10).unwrap()))
        .unwrap();
    assert_eq!(hits_brown.len(), 1);
    assert_eq!(hits_brown[0].0, id);

    // Update the content; the FTS triggers must reflect it.
    db.write_txn("test", move |conn, _meta| {
        conn.execute(
            "UPDATE items SET content = 'lazy sleeping dog' WHERE id = ?1",
            [id.get()],
        )?;
        Ok(())
    })
    .unwrap();

    let (still_brown, now_dog) = db
        .read(|conn| {
            let fts = FtsIndexer::new();
            Ok((
                fts.search(conn, "brown", 10).unwrap().len(),
                fts.search(conn, "dog", 10).unwrap().len(),
            ))
        })
        .unwrap();
    assert_eq!(still_brown, 0, "stale term should be gone after update");
    assert_eq!(now_dog, 1, "new term should be searchable after update");
}

#[test]
fn drop_and_rebuild_reproduces_vector_results() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);

    let query_text = "rocket thrust";
    // Build the index, capture KNN ordering.
    let before = db
        .write_txn("test", {
            let embedder = embedder.clone();
            move |conn, meta| {
                let vector = VectorIndexer::new(embedder.clone());
                vector.ensure_ready(conn).unwrap();
                for (uid, content) in [
                    ("n:apple", "apple orchard fruit"),
                    ("n:rocket", "rocket engine thrust orbit"),
                    ("n:ocean", "ocean tide wave"),
                ] {
                    let id = add_item(conn, meta, uid, content);
                    let e = embedder.embed(content).unwrap();
                    vector.upsert_vector(conn, id, 0, &e).unwrap();
                }
                let q = embedder.embed(query_text).unwrap();
                Ok(vector.knn(conn, &q, 3).unwrap())
            }
        })
        .unwrap();

    // Drop all vectors, then rebuild from item content (re-embedding).
    let after = db
        .write_txn("test", {
            let embedder = embedder.clone();
            move |conn, _meta| {
                let vector = VectorIndexer::new(embedder.clone());
                // A real drop: remove the whole vec table, then rebuild re-creates
                // it and re-embeds from item content (the source of truth).
                conn.execute_batch(&format!("DROP TABLE {};", vector.table_name()))?;
                vector.rebuild(conn).unwrap();
                let q = embedder.embed(query_text).unwrap();
                Ok(vector.knn(conn, &q, 3).unwrap())
            }
        })
        .unwrap();

    assert_eq!(
        before, after,
        "rebuild must reproduce identical KNN results"
    );
    assert_eq!(after.len(), 3);
}

#[test]
fn catalog_refuses_a_different_model_at_the_same_dim() {
    let db = open_db();

    // First model populates the catalog for vec_items_8.
    db.write_txn("test", |conn, meta| {
        let vector = VectorIndexer::new(FakeEmbedder::arc("model-a", 8));
        let id = add_item(conn, meta, "n:1", "hello world");
        let e = FakeEmbedder::arc("model-a", 8)
            .embed("hello world")
            .unwrap();
        vector.ensure_ready(conn).unwrap();
        vector.upsert_vector(conn, id, 0, &e).unwrap();
        Ok(())
    })
    .unwrap();

    // A different model at the same dim (same vec_items_8 table) must be refused.
    // Return the error message (if any) through the jkb_core::Result boundary.
    let mismatch = db
        .write_txn("test", |conn, _meta| {
            let vector = VectorIndexer::new(FakeEmbedder::arc("model-b", 8));
            Ok(vector.ensure_ready(conn).err().map(|e| e.to_string()))
        })
        .unwrap();
    let msg = mismatch.expect("model mismatch must be refused");
    assert!(msg.contains("model"), "unexpected error: {msg}");
}

#[test]
fn fts_rebuild_and_integrity_check_pass() {
    let db = open_db();
    db.write_txn("test", |conn, meta| {
        add_item(conn, meta, "n:1", "alpha beta gamma");
        Ok(())
    })
    .unwrap();

    db.write_txn("test", |conn, _meta| {
        let fts = FtsIndexer::new();
        fts.rebuild(conn).unwrap();
        fts.integrity_check(conn).unwrap();
        assert_eq!(fts.search(conn, "beta", 10).unwrap().len(), 1);
        Ok(())
    })
    .unwrap();
}

/// A deleted item's vector must be sweepable, re-embedding an id must replace rather than
/// collide, and — since D40 — a new item must **not** be able to land on a dead vector's id.
///
/// The vec table is a virtual table, so it can carry no foreign key and nothing cascades. Its
/// `item_id` is the rowid, and while `items.id` was a plain rowid alias `SQLite` handed a
/// deleted item's id to the next item created, after which the leftover row **collided** with
/// it. Observed end to end: `jkb ingest` → `jkb undo` → `jkb ingest` failed with `UNIQUE
/// constraint failed` and kept failing for every later ingest into that database, while a
/// vector search for the deleted text returned the new document's chunks. `INSERT OR REPLACE`
/// did not save it: vec0 ignores the conflict clause.
///
/// `AUTOINCREMENT` (V010) removed the reuse, so the last assertion is now the inverse of what
/// this test originally pinned: the successor gets a **fresh** id and the stale row cannot be
/// adopted. The sweep is still asserted, because a monotonically growing index still wants
/// collecting — it is just housekeeping now rather than the thing standing between the store
/// and corruption.
#[test]
fn a_deleted_items_vector_is_swept_and_a_successor_gets_a_fresh_id() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);

    let id = db
        .write_txn("test", {
            let embedder = embedder.clone();
            move |conn, meta| {
                let vector = VectorIndexer::new(embedder.clone());
                vector.ensure_ready(conn).unwrap();
                let id = add_item(conn, meta, "n:doomed", "doomed content");
                vector
                    .upsert_vector(conn, id, 0, &embedder.embed("doomed content").unwrap())
                    .unwrap();
                Ok(id)
            }
        })
        .unwrap();

    // Re-embedding the SAME id must replace, not raise `UNIQUE constraint failed`.
    db.write_txn("test", {
        let embedder = embedder.clone();
        move |conn, _meta| {
            VectorIndexer::new(embedder.clone())
                .upsert_vector(conn, id, 0, &embedder.embed("second pass").unwrap())
                .unwrap();
            Ok(())
        }
    })
    .unwrap();

    // Delete the item the way `undo` does — straight out of `items`, touching no jkb code.
    // The GC trigger (D42.2) removes the vector, so the sweep afterwards finds NOTHING to do:
    // that is the whole point of moving the obligation into the schema.
    let dropped = db
        .write_txn("test", move |conn, _meta| {
            conn.execute("DELETE FROM items WHERE id = ?1", [id.get()])?;
            let remaining: i64 =
                conn.query_row("SELECT count(*) FROM vec_items_16", [], |r| r.get(0))?;
            assert_eq!(
                remaining, 0,
                "the trigger must remove the vector with its item, without jkb's help"
            );
            Ok(jkb_index::sweep_stale(conn).unwrap().total())
        })
        .unwrap();
    assert_eq!(
        dropped, 0,
        "nothing left for the sweep — it is repair for pre-trigger rows, not the guarantee"
    );

    // The successor must NOT take the freed id — that is what makes a missed sweep harmless.
    db.write_txn("test", {
        let embedder = embedder.clone();
        move |conn, meta| {
            let new_id = add_item(conn, meta, "n:successor", "successor content");
            assert!(
                new_id.get() > id.get(),
                "id {} was reissued after {} was deleted — a stale vector row could be adopted",
                new_id.get(),
                id.get()
            );
            VectorIndexer::new(embedder.clone())
                .upsert_vector(
                    conn,
                    new_id,
                    0,
                    &embedder.embed("successor content").unwrap(),
                )
                .unwrap();
            Ok(())
        }
    })
    .unwrap();
}

/// D42.2 probe: can a `DELETE` trigger on `items` remove the row from a `vec0` **virtual**
/// table? The whole schema-enforced-invariant argument rests on this, and a trigger
/// referencing a virtual table is not obviously legal — so it is tested, not assumed.
#[test]
fn a_delete_trigger_can_reach_a_vec0_virtual_table() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);
    let id = db
        .write_txn("test", {
            let embedder = embedder.clone();
            move |conn, meta| {
                let vector = VectorIndexer::new(embedder.clone());
                vector.ensure_ready(conn).unwrap();
                let id = add_item(conn, meta, "n:trig", "body");
                vector
                    .upsert_vector(conn, id, 0, &embedder.embed("body").unwrap())
                    .unwrap();
                // No trigger created here: `ensure_ready` above installs it (D42.2). This test
                // exists to prove a trigger can reach a vec0 **virtual** table at all, which is
                // the assumption the whole schema-enforced argument rests on.
                Ok(id)
            }
        })
        .unwrap();

    let before: i64 = db
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM vec_items_16", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(before, 1, "the vector was written");

    db.write_txn("test", move |conn, _m| {
        conn.execute("DELETE FROM items WHERE id = ?1", [id.get()])?;
        Ok(())
    })
    .expect("DELETE on items with the trigger present");

    let after: i64 = db
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM vec_items_16", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(after, 0, "the trigger must have removed the orphan");
}

/// A search must never return an item for a *deleted* item's text (design D42.5).
///
/// Every other vector test here asserts a count or non-emptiness, and all of them stay green
/// while retrieval returns the wrong row — which is exactly the shape of the bug that shipped:
/// a reused id pointed a live item at a dead embedding, so the count was right and the answer
/// was wrong. This asserts the harm.
#[test]
fn a_deleted_items_text_does_not_retrieve_its_successor() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);
    let doomed_vec = embedder.embed("the doomed document about badgers").unwrap();

    let doomed = db
        .write_txn("test", {
            let embedder = embedder.clone();
            let v = doomed_vec.clone();
            move |conn, meta| {
                let vector = VectorIndexer::new(embedder.clone());
                vector.ensure_ready(conn).unwrap();
                let id = add_item(conn, meta, "n:doomed", "the doomed document about badgers");
                vector.upsert_vector(conn, id, 0, &v).unwrap();
                Ok(id)
            }
        })
        .unwrap();

    // Delete it the way `undo` does — straight out of `items`.
    db.write_txn("test", move |conn, _m| {
        conn.execute("DELETE FROM items WHERE id = ?1", [doomed.get()])?;
        Ok(())
    })
    .unwrap();

    // A successor, with unrelated content and NO vector of its own.
    let successor = db
        .write_txn("test", |conn, meta| {
            Ok(add_item(
                conn,
                meta,
                "n:successor",
                "unrelated content about tax law",
            ))
        })
        .unwrap();

    // Query with the DELETED item's own embedding: the strongest possible pull toward its row.
    let hits = db
        .read({
            let embedder = embedder.clone();
            move |conn| {
                Ok(VectorIndexer::new(embedder.clone())
                    .knn(conn, &doomed_vec, 10)
                    .unwrap())
            }
        })
        .unwrap();

    assert!(
        !hits.iter().any(|(id, _)| *id == successor),
        "the successor was returned for the deleted item's text — it inherited a dead embedding"
    );
    assert!(
        !hits.iter().any(|(id, _)| *id == doomed),
        "a deleted item must not be returned at all"
    );
}

/// An f32 slice as the little-endian blob `vec0` stores (mirrors `embedding_to_bytes`).
fn embedding_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// `knn_live` must filter dead ids AND report exhaustion honestly (D42.3).
///
/// Nothing exercised this before, which is why a bug in the exhaustion flag shipped: the harm
/// test relies on the GC trigger, so `filter_live` was never reached. This one plants orphans
/// directly, so it fails if the filter is removed.
#[test]
fn knn_live_filters_dead_rows_and_reports_exhaustion_honestly() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);
    let probe = embedder.embed("probe text").unwrap();

    db.write_txn("test", {
        let embedder = embedder.clone();
        let probe = probe.clone();
        move |conn, meta| {
            let vector = VectorIndexer::new(embedder.clone());
            vector.ensure_ready(conn).unwrap();
            // Six live items with vectors...
            for i in 0..6 {
                let id = add_item(conn, meta, &format!("n:live{i}"), "probe text");
                vector.upsert_vector(conn, id, 0, &probe).unwrap();
            }
            // ...and six orphan rows on ids no item has (what a pre-trigger store carries).
            for fake in 9000..9006 {
                conn.execute(
                    "INSERT INTO vec_items_16(item_id, embedding) VALUES (?1, ?2)",
                    rusqlite::params![fake, embedding_bytes(&probe)],
                )?;
            }
            Ok(())
        }
    })
    .unwrap();

    let page = db
        .read({
            let embedder = embedder.clone();
            let probe = probe.clone();
            move |conn| {
                Ok(VectorIndexer::new(embedder.clone())
                    .knn_live(conn, &probe, 4)
                    .unwrap())
            }
        })
        .unwrap();
    let (hits, exhausted) = (&page.live, page.index_exhausted);

    assert_eq!(hits.len(), 4, "four live hits, orphans filtered out");
    assert!(
        hits.iter().all(|(id, _)| id.get() < 9000),
        "no orphan id may be returned: {hits:?}"
    );
    assert!(
        !exhausted,
        "two live rows were withheld by the truncation, so the index is NOT exhausted — \
         `vector_ranked` reads this flag to decide whether to keep growing"
    );
    // The dead count describes the last page, before truncation: every row it read is either
    // one of the six live items or one of the six orphans.
    assert!(page.scanned >= page.live.len() + page.dead, "{page:?}");
    assert!(page.scanned <= 12 && page.dead <= 6, "{page:?}");
}

/// `knn_page` is exactly one `vec0` scan: it never grows, never truncates, filters dead rows, and
/// reports exhaustion only when the index itself ran short — the contract `jkb-search`'s growth
/// loop relies on to be the only loop.
#[test]
fn knn_page_scans_once_and_reports_index_exhaustion() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);
    let probe = embedder.embed("probe text").unwrap();

    db.write_txn("test", {
        let embedder = embedder.clone();
        let probe = probe.clone();
        move |conn, meta| {
            let vector = VectorIndexer::new(embedder.clone());
            vector.ensure_ready(conn).unwrap();
            for i in 0..3 {
                let id = add_item(conn, meta, &format!("n:live{i}"), "probe text");
                vector.upsert_vector(conn, id, 0, &probe).unwrap();
            }
            for fake in 9000..9030 {
                conn.execute(
                    "INSERT INTO vec_items_16(item_id, embedding) VALUES (?1, ?2)",
                    rusqlite::params![fake, embedding_bytes(&probe)],
                )?;
            }
            Ok(())
        }
    })
    .unwrap();

    let (short_page, full_table) = db
        .read(move |conn| {
            let vector = VectorIndexer::new(embedder.clone());
            let page = |fetch| {
                let before = vector.knn_scans_run(conn).unwrap();
                let got = vector.knn_page(conn, &probe, fetch).unwrap();
                assert_eq!(
                    vector.knn_scans_run(conn).unwrap() - before,
                    1,
                    "fetch {fetch}"
                );
                got
            };
            Ok((page(10), page(100)))
        })
        .unwrap();

    // 33 rows, 30 of them orphans: a page of 10 is full, so the index did not run out — however
    // few live rows it held — and the page is not grown to find more.
    assert!(short_page.live.iter().all(|(id, _)| id.get() < 9000));
    assert!(
        !short_page.index_exhausted,
        "a full page is not exhaustion: {short_page:?}"
    );
    // Every row of the page the filter did not return is a dead one it dropped.
    assert_eq!(short_page.scanned, 10);
    assert_eq!(short_page.dead, 10 - short_page.live.len());
    // A page larger than the table returns every live row and says the index ran out.
    assert_eq!(full_table.live.len(), 3);
    assert!(full_table.index_exhausted);
    assert_eq!((full_table.scanned, full_table.dead), (33, 30));
}

/// The **repair** half of index hygiene: `count_stale` finds orphan vector rows and
/// `sweep_stale` removes them, returning what it removed.
///
/// Every existing assertion about the sweep is `assert_eq!(dropped, 0)` — correct, because the
/// GC trigger has already removed the row by then, but it means the sweep's return value is
/// never exercised and `count_stale`/`sweep_stale`/`StaleRows` (the `jkb index --sweep` and
/// `jkb doctor --fix` surface) had no test at all. The whole capability could stop working with
/// the suite green.
///
/// A legacy database is simulated the only way it arises: a vector row whose item is gone,
/// which is exactly what every database written before the trigger existed contains.
#[test]
fn the_sweep_finds_and_removes_orphan_vector_rows() {
    let embedder = FakeEmbedder::arc("fake", 16);
    let db = Db::open_in_memory_with(&[jkb_index::register], jkb_core::EXTENSIONS).unwrap();

    let indexer = VectorIndexer::new(embedder.clone());
    let embedder_in = embedder.clone();
    db.write_txn("test", move |conn, meta| {
        let embedder = embedder_in;
        indexer.ensure_ready(conn).unwrap();
        let id = add_item(conn, meta, "n:live", "live content");
        indexer
            .upsert_vector(conn, id, 0, &embedder.embed("live content").unwrap())
            .unwrap();

        // An orphan of the kind a pre-trigger database holds: a vector whose item never
        // existed. Written directly because no supported path can create one any more — which
        // is the point of the trigger, and why the repair path needs its own test.
        let orphan = [0.5f32; 16];
        let bytes: Vec<u8> = orphan.iter().flat_map(|f| f.to_le_bytes()).collect();
        conn.execute(
            "INSERT INTO vec_items_16 (item_id, embedding) VALUES (?1, ?2)",
            rusqlite::params![9_999_999_i64, bytes],
        )?;
        Ok(())
    })
    .unwrap();

    // Detect reports it without changing anything...
    let before = db
        .read(|conn| Ok(jkb_index::count_stale(conn).unwrap()))
        .unwrap();
    let StaleRows { vectors } = before;
    assert_eq!(vectors, 1, "count_stale did not see the orphan row");
    assert!(!before.is_empty());

    let StaleRows {
        vectors: still_there,
    } = db
        .read(|conn| Ok(jkb_index::count_stale(conn).unwrap()))
        .unwrap();
    assert_eq!(
        still_there, 1,
        "count_stale removed a row — it is the detect half and must not mutate"
    );

    // ...and the sweep removes exactly it, reporting what it removed.
    let StaleRows { vectors: swept } = db
        .write_txn("test", |conn, _meta| {
            Ok(jkb_index::sweep_stale(conn).unwrap())
        })
        .unwrap();
    assert_eq!(swept, 1, "sweep_stale did not report the row it removed");

    let after = db
        .read(|conn| Ok(jkb_index::count_stale(conn).unwrap()))
        .unwrap();
    assert!(after.is_empty(), "the orphan survived the sweep");

    // The live item's vector is untouched — a sweep that took real rows would be far worse
    // than one that took none.
    let live: i64 = db
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM vec_items_16", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(live, 1, "the sweep removed a live item's vector");
}

/// Repairing a legacy database must also install the guard that stops it recurring.
///
/// `jkb index --sweep` and `jkb doctor --fix` exist to clean derived-index rows, and a database
/// holding orphans is by definition one written before the GC trigger. The trigger was created
/// only by `ensure_ready`, which needs a live embedder to know its table name — so the two
/// commands whose whole job is hygiene repaired today's rows and left the database generating
/// more.
#[test]
fn a_repair_installs_the_trigger_on_a_legacy_database() {
    let embedder = FakeEmbedder::arc("fake", 16);
    let db = Db::open_in_memory_with(&[jkb_index::register], jkb_core::EXTENSIONS).unwrap();

    let id = db
        .write_txn("test", {
            let embedder = embedder.clone();
            move |conn, meta| {
                let vector = VectorIndexer::new(embedder.clone());
                vector.ensure_ready(conn).unwrap();
                // Drop the trigger to make this a pre-D42.2 database.
                conn.execute_batch("DROP TRIGGER IF EXISTS vec_items_16_gc;")?;
                let id = add_item(conn, meta, "n:legacy", "legacy content");
                vector
                    .upsert_vector(conn, id, 0, &embedder.embed("legacy content").unwrap())
                    .unwrap();
                Ok(id)
            }
        })
        .unwrap();

    // Deleting an item leaves its vector behind, exactly as a legacy database does.
    db.write_txn("test", move |conn, _meta| {
        conn.execute("DELETE FROM items WHERE id = ?1", [id.get()])?;
        Ok(())
    })
    .unwrap();
    let StaleRows { vectors: stale } = db
        .read(|conn| Ok(jkb_index::count_stale(conn).unwrap()))
        .unwrap();
    assert_eq!(stale, 1, "setup: the legacy delete should orphan a row");
    // The detection `jkb doctor` reads: the unguarded table is named.
    let unguarded = db
        .read(|conn| Ok(jkb_index::vector_tables_without_gc_trigger(conn).unwrap()))
        .unwrap();
    assert_eq!(
        unguarded,
        ["vec_items_16"],
        "the missing trigger went unseen"
    );

    // Repair.
    db.write_txn("test", |conn, _meta| {
        Ok(jkb_index::sweep_stale(conn).unwrap())
    })
    .unwrap();
    let unguarded = db
        .read(|conn| Ok(jkb_index::vector_tables_without_gc_trigger(conn).unwrap()))
        .unwrap();
    assert!(
        unguarded.is_empty(),
        "the repair installed the trigger but the check still reports {unguarded:?}"
    );

    // The harm: a second delete after the repair must NOT orphan another row.
    let id2 = db
        .write_txn("test", {
            let embedder = embedder.clone();
            move |conn, meta| {
                let id2 = add_item(conn, meta, "n:after", "after content");
                VectorIndexer::new(embedder.clone())
                    .upsert_vector(conn, id2, 0, &embedder.embed("after content").unwrap())
                    .unwrap();
                Ok(id2)
            }
        })
        .unwrap();
    db.write_txn("test", move |conn, _meta| {
        conn.execute("DELETE FROM items WHERE id = ?1", [id2.get()])?;
        Ok(())
    })
    .unwrap();

    let after = db
        .read(|conn| Ok(jkb_index::count_stale(conn).unwrap()))
        .unwrap();
    assert!(
        after.is_empty(),
        "the repair did not install the trigger, so the database is still orphaning rows"
    );
}

/// How many `vec_items_16` rows item `id` has.
fn vector_rows(db: &Db, id: ItemId) -> i64 {
    db.read(move |conn| {
        Ok(conn.query_row(
            "SELECT count(*) FROM vec_items_16 WHERE item_id = ?1",
            [id.get()],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

/// Clearing an item's content takes its vector with it, by the schema: a raw `UPDATE … content =
/// NULL` left a vector answering for text the item no longer holds, which nothing reported or
/// removed. A table with only the delete trigger is reported unguarded.
#[test]
fn clearing_an_items_content_drops_its_vector() {
    let embedder = FakeEmbedder::arc("fake", 16);
    let db = open_db();
    let rows = vector_rows;

    let cleared = db
        .write_txn("test", {
            let embedder = embedder.clone();
            move |conn, meta| {
                let vector = VectorIndexer::new(embedder.clone());
                vector.ensure_ready(conn).unwrap();
                let id = add_item(conn, meta, "n:cleared", "soon cleared");
                vector
                    .upsert_vector(conn, id, 0, &embedder.embed("soon cleared").unwrap())
                    .unwrap();
                Ok(id)
            }
        })
        .unwrap();
    assert_eq!(rows(&db, cleared), 1, "setup: the vector was written");
    db.write_txn("test", move |conn, _| {
        conn.execute(
            "UPDATE items SET content = NULL WHERE id = ?1",
            [cleared.get()],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        rows(&db, cleared),
        0,
        "clearing the content kept the vector"
    );

    // A table guarded only against deletes is unguarded.
    db.write_txn("test", |conn, _| {
        conn.execute_batch("DROP TRIGGER vec_items_16_gc_cleared;")?;
        Ok(())
    })
    .unwrap();
    let unguarded = db
        .read(|conn| Ok(jkb_index::vector_tables_without_gc_trigger(conn).unwrap()))
        .unwrap();
    assert_eq!(unguarded, ["vec_items_16"]);
}

/// `jkb undo` of a `set_content` whose before-state was NULL — an item created with no body, given
/// one by sync, embedded, then undone — takes the vector of the body it removed with it, and
/// leaves nothing stale.
#[test]
fn undoing_a_first_body_drops_its_vector() {
    let embedder = FakeEmbedder::arc("fake", 16);
    let db = open_db();
    let rows = vector_rows;
    let bare = db
        .write_txn("test", |conn, meta| {
            VectorIndexer::new(FakeEmbedder::arc("fake", 16))
                .ensure_ready(conn)
                .unwrap();
            upsert(
                conn,
                meta,
                &NewItem {
                    uid: "n:bare".to_owned(),
                    kind: "note".to_owned(),
                    content: None,
                    content_hash: None,
                    mime: None,
                },
            )
        })
        .unwrap();
    let txn = db
        .write_txn("test", move |conn, meta| {
            jkb_core::item::set_content(conn, meta, bare, "a body from sync", None)?;
            Ok(meta.txn_id)
        })
        .unwrap();
    db.write_txn("test", {
        let embedder = embedder.clone();
        move |conn, _| {
            let rev: i64 = conn.query_row(
                "SELECT content_rev FROM items WHERE id = ?1",
                [bare.get()],
                |r| r.get(0),
            )?;
            assert!(VectorIndexer::new(embedder.clone())
                .upsert_vector(
                    conn,
                    bare,
                    rev,
                    &embedder.embed("a body from sync").unwrap()
                )
                .unwrap());
            Ok(())
        }
    })
    .unwrap();
    assert_eq!(rows(&db, bare), 1, "setup: the body was embedded");
    db.write_txn("test", move |conn, meta| {
        jkb_core::undo::undo(conn, meta, txn)
    })
    .unwrap();
    let content: Option<String> = db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT content FROM items WHERE id = ?1",
                [bare.get()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(content, None, "setup: the undo restored no body");
    assert_eq!(
        rows(&db, bare),
        0,
        "the undo kept the vector of the body it removed"
    );
    let StaleRows { vectors: stale } = db
        .read(|conn| Ok(jkb_index::count_stale(conn).unwrap()))
        .unwrap();
    assert_eq!(stale, 0);
}

/// `upsert_vector` writes nothing for an item that does not exist (one deleted after it was read
/// for embedding): the GC trigger has already fired, so a vector written now would be an orphan.
#[test]
fn upsert_vector_writes_nothing_for_a_missing_item() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);
    let (live, gone) = db
        .write_txn("test", move |conn, meta| {
            let vector = VectorIndexer::new(embedder.clone());
            vector.ensure_ready(conn).unwrap();
            let id = add_item(conn, meta, "n:gone", "gone content");
            conn.execute("DELETE FROM items WHERE id = ?1", [id.get()])?;
            let gone = vector
                .upsert_vector(conn, id, 0, &embedder.embed("gone content").unwrap())
                .unwrap();
            let id = add_item(conn, meta, "n:live", "live content");
            let live = vector
                .upsert_vector(conn, id, 0, &embedder.embed("live content").unwrap())
                .unwrap();
            Ok((live, gone))
        })
        .unwrap();
    assert!(live, "a live item's vector was not written");
    assert!(!gone, "a missing item's vector was reported written");
    let StaleRows { vectors: stale } = db
        .read(|conn| Ok(jkb_index::count_stale(conn).unwrap()))
        .unwrap();
    assert_eq!(stale, 0, "a vector was written for a missing item");
}

/// A lookup of more ids than `SQLite` binds in one statement (32,766) answers them all: a resume of a
/// capture with that many chunks asked for every one at once, and failed on every run.
#[test]
fn vectors_for_answers_more_ids_than_one_statement_can_bind() {
    let db = open_db();
    let n = 33_000_i64;
    let found = db
        .write_txn("test", move |conn, _| {
            let vector = VectorIndexer::new(FakeEmbedder::arc("fake", 2));
            vector.ensure_ready(conn).unwrap();
            // Real items, in one statement: `upsert_vector` writes no vector for an item that
            // does not exist, and the item repo's per-row changelog would make this slow.
            conn.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                 INSERT INTO items (uid, kind) SELECT 'n:' || i, 'note' FROM n",
                [n],
            )?;
            let ids: Vec<ItemId> = conn
                .prepare("SELECT id FROM items")?
                .query_map([], |r| r.get(0).map(ItemId::new))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(ids.len(), usize::try_from(n).unwrap());
            for &id in &ids {
                assert!(vector.upsert_vector(conn, id, 0, &[1.0, 0.5]).unwrap());
            }
            Ok(vector.vectors_for(conn, &ids).unwrap().len())
        })
        .unwrap();
    assert_eq!(found, usize::try_from(n).unwrap());
}

/// `FtsIndexer::search` takes search words: a word that is FTS5 syntax (`or`, `a-b`, a lone
/// `"`) matches text instead of failing the statement.
#[test]
fn fts_search_words_are_never_fts5_syntax() {
    let db = open_db();
    let id = db
        .write_txn("test", |conn, meta| {
            Ok(add_item(conn, meta, "n:1", "this or the a-b thing"))
        })
        .unwrap();
    let (or, dash, quote) = db
        .read(|conn| {
            let fts = FtsIndexer::new();
            Ok((
                fts.search(conn, "or", 10).unwrap(),
                fts.search(conn, "a-b thing", 10).unwrap(),
                fts.search(conn, "\"", 10).unwrap(),
            ))
        })
        .unwrap();
    assert_eq!(or.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![id]);
    assert_eq!(dash.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![id]);
    assert!(quote.is_empty());
}

/// The ids `pending_predicate` names, in id order.
fn pending_ids(db: &Db, embedder: &Arc<dyn Embedder + Send + Sync>) -> Vec<ItemId> {
    let vector = VectorIndexer::new(embedder.clone());
    db.read(move |conn| {
        let sql = format!(
            "SELECT i.id FROM items i WHERE {} ORDER BY i.id",
            jkb_index::pending_predicate(conn, &vector, "i").unwrap()
        );
        let mut stmt = conn.prepare(&sql)?;
        let ids = stmt
            .query_map([], |r| r.get(0).map(ItemId::new))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    })
    .unwrap()
}

/// An item's content revision.
fn rev_of(db: &Db, id: ItemId) -> i64 {
    db.read(move |conn| {
        Ok(conn.query_row(
            "SELECT content_rev FROM items WHERE id = ?1",
            [id.get()],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

/// Freshness is derived from what `upsert_vector` recorded: an item is pending until a vector of its
/// current revision is stored, pending again once its text changes, and a vector computed from the
/// text it held before an edit is refused rather than stored under the new revision — which would
/// make the edit look embedded for good.
#[test]
fn pending_follows_the_content_revision_and_a_stale_vector_is_refused() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);
    let (edited, untouched) = db
        .write_txn("test", |conn, meta| {
            Ok((
                add_item(conn, meta, "n:edited", "first words"),
                add_item(conn, meta, "n:untouched", "steady words"),
            ))
        })
        .unwrap();
    assert_eq!(pending_ids(&db, &embedder), [edited, untouched]);

    let e = embedder.clone();
    db.write_txn("test", move |conn, _| {
        let vector = VectorIndexer::new(e.clone());
        vector.ensure_ready(conn).unwrap();
        for (id, text) in [(edited, "first words"), (untouched, "steady words")] {
            assert!(vector
                .upsert_vector(conn, id, 0, &e.embed(text).unwrap())
                .unwrap());
        }
        Ok(())
    })
    .unwrap();
    assert!(pending_ids(&db, &embedder).is_empty());

    // An edit bumps the revision (the V030 trigger), which is all it takes to be pending again.
    db.write_txn("test", move |conn, meta| {
        jkb_core::item::set_content(conn, meta, edited, "second words", None)
    })
    .unwrap();
    assert_eq!(rev_of(&db, edited), 1);
    assert_eq!(pending_ids(&db, &embedder), [edited]);

    // A vector computed before the edit is refused, and the item stays pending.
    let e = embedder.clone();
    let (stale, fresh) = db
        .write_txn("test", move |conn, _| {
            let vector = VectorIndexer::new(e.clone());
            let stale = vector
                .upsert_vector(conn, edited, 0, &e.embed("first words").unwrap())
                .unwrap();
            let pending_after_stale = {
                let sql = format!(
                    "SELECT count(*) FROM items i WHERE {}",
                    jkb_index::pending_predicate(conn, &vector, "i").unwrap()
                );
                conn.query_row(&sql, [], |r| r.get::<_, i64>(0))?
            };
            assert_eq!(pending_after_stale, 1, "the stale vector cleared the item");
            let fresh = vector
                .upsert_vector(conn, edited, 1, &e.embed("second words").unwrap())
                .unwrap();
            Ok((stale, fresh))
        })
        .unwrap();
    assert!(!stale, "a vector of the replaced text was stored");
    assert!(fresh);
    assert!(pending_ids(&db, &embedder).is_empty());

    // Identical text is no change.
    db.write_txn("test", move |conn, meta| {
        jkb_core::item::set_content(conn, meta, edited, "second words", None)
    })
    .unwrap();
    assert_eq!(rev_of(&db, edited), 1);
    assert!(pending_ids(&db, &embedder).is_empty());
}

/// Provenance is kept per vec table: a store that alternates two models of different dimensions
/// does not, on switching back, serve a vector of since-edited text as current. Model A embeds an
/// item; model B (another dimension, so another table) embeds it, the item is edited and B embeds
/// the new text; back on A, the item is pending — A's vector is of the old text. Keyed per item
/// alone, B's write named the current revision for both tables and A's stale vector read as fresh.
#[test]
fn switching_back_to_a_model_leaves_an_item_edited_meanwhile_pending_in_its_table() {
    let db = open_db();
    let a = FakeEmbedder::arc("model-a", 16);
    let b = FakeEmbedder::arc("model-b", 8);
    let (edited, steady) = db
        .write_txn("test", |conn, meta| {
            Ok((
                add_item(conn, meta, "n:edited", "first words"),
                add_item(conn, meta, "n:steady", "steady words"),
            ))
        })
        .unwrap();
    let embed_all =
        |db: &Db, e: &Arc<dyn Embedder + Send + Sync>, items: Vec<(ItemId, &'static str)>| {
            let e = e.clone();
            db.write_txn("test", move |conn, _| {
                let vector = VectorIndexer::new(e.clone());
                vector.ensure_ready(conn).unwrap();
                for (id, text) in items {
                    let rev: i64 = conn.query_row(
                        "SELECT content_rev FROM items WHERE id = ?1",
                        [id.get()],
                        |r| r.get(0),
                    )?;
                    assert!(vector
                        .upsert_vector(conn, id, rev, &e.embed(text).unwrap())
                        .unwrap());
                }
                Ok(())
            })
            .unwrap();
        };

    embed_all(
        &db,
        &a,
        vec![(edited, "first words"), (steady, "steady words")],
    );
    assert!(pending_ids(&db, &a).is_empty());
    assert_eq!(pending_ids(&db, &b), [edited, steady], "B's table is empty");

    embed_all(
        &db,
        &b,
        vec![(edited, "first words"), (steady, "steady words")],
    );
    assert!(pending_ids(&db, &b).is_empty());
    assert!(
        pending_ids(&db, &a).is_empty(),
        "B's writes leave A's provenance alone"
    );

    db.write_txn("test", move |conn, meta| {
        jkb_core::item::set_content(conn, meta, edited, "second words", None)
    })
    .unwrap();
    assert_eq!(pending_ids(&db, &b), [edited]);
    embed_all(&db, &b, vec![(edited, "second words")]);
    assert!(pending_ids(&db, &b).is_empty());

    assert_eq!(
        pending_ids(&db, &a),
        [edited],
        "A's vector of the edited item is of its old text, so it is pending in A"
    );
    embed_all(&db, &a, vec![(edited, "second words")]);
    assert!(pending_ids(&db, &a).is_empty());
    assert!(pending_ids(&db, &b).is_empty());
}

/// `forget_sources` (`jkb index --all`) makes every item pending and deletes no vector: the old ones
/// serve until replaced. `clear` (`jkb index --rebuild`) deletes them as well.
#[test]
fn forgetting_provenance_keeps_vectors_and_clearing_drops_them() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);
    let e = embedder.clone();
    let id = db
        .write_txn("test", move |conn, meta| {
            let id = add_item(conn, meta, "n:kept", "kept words");
            let vector = VectorIndexer::new(e.clone());
            vector.ensure_ready(conn).unwrap();
            vector
                .upsert_vector(conn, id, 0, &e.embed("kept words").unwrap())
                .unwrap();
            Ok(id)
        })
        .unwrap();
    assert!(pending_ids(&db, &embedder).is_empty());

    let forgotten = db
        .write_txn("test", |conn, _| {
            Ok(jkb_index::forget_sources(conn).unwrap())
        })
        .unwrap();
    assert_eq!(forgotten, 1);
    assert_eq!(pending_ids(&db, &embedder), [id]);
    let e = embedder.clone();
    let kept = db
        .read(move |conn| {
            Ok(VectorIndexer::new(e)
                .vectors_for(conn, &[id])
                .unwrap()
                .len())
        })
        .unwrap();
    assert_eq!(kept, 1, "forgetting provenance deleted a vector");

    let e = embedder.clone();
    let left = db
        .write_txn("test", move |conn, _| {
            let vector = VectorIndexer::new(e);
            vector.clear(conn).unwrap();
            Ok(vector.vectors_for(conn, &[id]).unwrap().len())
        })
        .unwrap();
    assert_eq!(left, 0, "clear left a vector");
    assert_eq!(pending_ids(&db, &embedder), [id]);
}

/// `Indexer::rebuild` re-embeds items from their own text but not documents: a document's vector is
/// its chunks' centroid, which `jkb-ingest` derives, and embedding its whole text gave it a vector of
/// a truncated prefix. The document is left pending for that pass.
#[test]
fn rebuild_leaves_documents_to_their_chunks() {
    let db = open_db();
    let embedder = FakeEmbedder::arc("fake", 16);
    let (note, document) = db
        .write_txn("test", |conn, meta| {
            let note = add_item(conn, meta, "n:note", "a plain note");
            let document = upsert(
                conn,
                meta,
                &NewItem {
                    uid: "b3:doc".to_owned(),
                    kind: "document".to_owned(),
                    content: Some("a long document".to_owned()),
                    content_hash: None,
                    mime: None,
                },
            )
            .unwrap();
            Ok((note, document))
        })
        .unwrap();
    let e = embedder.clone();
    let stored = db
        .write_txn("test", move |conn, _| {
            let vector = VectorIndexer::new(e);
            vector.rebuild(conn).unwrap();
            Ok(vector.vectors_for(conn, &[note, document]).unwrap())
        })
        .unwrap();
    assert!(stored.contains_key(&note));
    assert!(
        !stored.contains_key(&document),
        "rebuild embedded a document from its own text"
    );
    assert_eq!(pending_ids(&db, &embedder), [document]);
}

/// A store whose model changed holds sidecar rows describing another table's vectors; an item with
/// no vector in this model's table is pending whatever its sidecar says.
#[test]
fn an_item_with_no_vector_in_this_models_table_is_pending() {
    let db = open_db();
    let first = FakeEmbedder::arc("first", 16);
    let second = FakeEmbedder::arc("second", 8);
    let e = first.clone();
    let id = db
        .write_txn("test", move |conn, meta| {
            let id = add_item(conn, meta, "n:x", "some words");
            let vector = VectorIndexer::new(e.clone());
            vector.ensure_ready(conn).unwrap();
            vector
                .upsert_vector(conn, id, 0, &e.embed("some words").unwrap())
                .unwrap();
            Ok(id)
        })
        .unwrap();
    assert!(pending_ids(&db, &first).is_empty());
    let e = second.clone();
    db.write_txn("test", move |conn, _| {
        VectorIndexer::new(e).ensure_ready(conn).unwrap();
        Ok(())
    })
    .unwrap();
    assert_eq!(pending_ids(&db, &second), [id]);
}

/// The vector side of the `items` id high-water mark: 0 with no table, and the highest id across
/// every dimension's table — an orphan's included, which is why the repair reads it before the
/// sweep.
#[test]
fn the_highest_vector_item_id_covers_every_dimensions_table() {
    let db = open_db();
    let none = db
        .read(|conn| Ok(jkb_index::max_vector_item_id(conn).unwrap()))
        .unwrap();
    assert_eq!(none, 0, "no vector table yet");

    let small = FakeEmbedder::arc("small", 8);
    let large = FakeEmbedder::arc("large", 16);
    db.write_txn("test", move |conn, _meta| {
        VectorIndexer::new(small).ensure_ready(conn).unwrap();
        VectorIndexer::new(large).ensure_ready(conn).unwrap();
        // Orphans, with no item behind either id, as a partial copy of a store can leave: written
        // directly because `upsert_vector` stores a vector only for a live item.
        for (table, id, dim) in [("vec_items_16", 40_i64, 16), ("vec_items_8", 70, 8)] {
            let bytes: Vec<u8> = vec![0.5f32; dim]
                .iter()
                .flat_map(|f| f.to_le_bytes())
                .collect();
            conn.execute(
                &format!("INSERT INTO {table} (item_id, embedding) VALUES (?1, ?2)"),
                rusqlite::params![id, bytes],
            )?;
        }
        Ok(())
    })
    .unwrap();
    // `vector_tables` lists `vec_items_16` first, so a reader of only the first table says 40.
    let max = db
        .read(|conn| Ok(jkb_index::max_vector_item_id(conn).unwrap()))
        .unwrap();
    assert_eq!(max, 70, "the 8-dimension table's id was missed");
}
