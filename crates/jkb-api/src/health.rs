//! `kb.health`: the database side of `jkb doctor` (tasks S6.4 stage 5, design-s6-4.md I).
//!
//! What only the database can answer — its schema version, its full-text index, its sync journal, its
//! derived vector rows — in one op, so `jkb doctor` reports the same thing on the host and in the dev
//! container. What only the host can answer (the embedder, the old worktree-removal store, the
//! database's folder) and what only the client can answer (whether a claim's owner is alive) are not
//! here; `--fix` and `--backup`, which change the host, stay host-only.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::ApiError;

/// A synced file the journal flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flagged {
    /// The file's uri.
    pub uri: String,
    /// `conflict` or `needs_attention`.
    pub status: String,
    /// What is wrong, when the journal says.
    pub detail: Option<String>,
}

/// The most flagged files one answer lists.
pub const MAX_FLAGGED: usize = 200;

/// A task no execution plan's step reaches ([`jkb_core::plan::unplanned`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unplanned {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
}

/// The most unplanned tasks one answer lists.
pub const MAX_UNPLANNED: usize = 200;

/// A plan step (a sprint) holding at least [`jkb_core::plan::SPRINT_OPEN_CAP`] open tasks
/// directly ([`jkb_core::plan::overloaded_steps`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepLoad {
    /// The step's uid.
    pub uid: String,
    /// Its text.
    pub title: String,
    /// Its design's uid.
    pub design: String,
    /// Its design's title. Empty from a daemon older than the field.
    #[serde(default)]
    pub design_title: String,
    /// Its plan's (milestone's) title. Empty from a daemon older than the field.
    #[serde(default)]
    pub plan_title: String,
    /// How many open tasks are filed directly under it.
    pub open: usize,
    /// How many of those carry an `over-cap=` reason.
    pub over_cap: usize,
    /// A repo's triage step: never capped, the operator's to empty.
    #[serde(default)]
    pub triage: bool,
}

impl From<jkb_core::plan::StepLoad> for StepLoad {
    fn from(s: jkb_core::plan::StepLoad) -> Self {
        let jkb_core::plan::StepLoad {
            uid,
            title,
            design,
            design_title,
            plan_title,
            open,
            over_cap,
            triage,
        } = s;
        Self {
            uid,
            title,
            design,
            design_title,
            plan_title,
            open,
            over_cap,
            triage,
        }
    }
}

/// The `items` id sequence beside the highest id the store has used
/// ([`jkb_core::id_sequence::ItemSequence`]): below it, ids can be handed out again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemSequenceHealth {
    /// The sequence `SQLite` reads (its first `items` row), `None` when the row is missing.
    pub effective: Option<i64>,
    /// How many `items` rows `sqlite_sequence` holds: one on a healthy store.
    pub rows: usize,
    /// The highest id `items` or the changelog records.
    pub high_water: i64,
}

impl ItemSequenceHealth {
    /// One row, at or above every id already used: jkb-core's rule, not a copy of it.
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        let Self {
            effective,
            rows,
            high_water,
        } = *self;
        jkb_core::id_sequence::ItemSequence {
            effective,
            rows,
            high_water,
        }
        .is_healthy()
    }
}

impl From<jkb_core::id_sequence::ItemSequence> for ItemSequenceHealth {
    fn from(s: jkb_core::id_sequence::ItemSequence) -> Self {
        let jkb_core::id_sequence::ItemSequence {
            effective,
            rows,
            high_water,
        } = s;
        Self {
            effective,
            rows,
            high_water,
        }
    }
}

/// What `kb.health` found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    /// The schema version (`PRAGMA user_version`).
    pub schema_version: i64,
    /// The full-text index passed its integrity check.
    pub fts_ok: bool,
    /// Files the sync journal flags, the first [`MAX_FLAGGED`].
    pub flagged: Vec<Flagged>,
    /// How many files it flags in all.
    pub flagged_count: usize,
    /// How many vector tables there are.
    pub vector_tables: usize,
    /// Vector rows whose item is gone or has no content.
    pub stale_vectors: usize,
    /// Vector tables missing a GC trigger (on item delete, or on content cleared), so such a
    /// change still leaves a stale row: a database written before the trigger existed. `None` from
    /// a daemon too old to report it, which `jkb doctor` says rather than reading as healthy.
    #[serde(default)]
    pub unguarded_vector_tables: Option<Vec<String>>,
    /// Vector rows with no `vector_provenance` row for their table: written before `V030` recorded
    /// provenance, or across more than one table when `V069` keyed it per table, so
    /// every embedding inherited through `V010`'s id reuse is among them, and the next `jkb index`
    /// replaces them all. Not a failure — it is the normal state right after an upgrade. `None`
    /// from a daemon too old to report it.
    #[serde(default)]
    pub unprovenanced_vectors: Option<usize>,
    /// Open tasks no execution plan's step reaches, the first [`MAX_UNPLANNED`], most urgent first.
    /// `None` from a daemon too old to report them, which `jkb doctor` says rather than reading as
    /// none.
    #[serde(default)]
    pub unplanned: Option<Vec<Unplanned>>,
    /// How many unplanned tasks there are in all (`None` as for [`Health::unplanned`]).
    #[serde(default)]
    pub unplanned_count: Option<usize>,
    /// The `items` id sequence and the store's high-water mark. Covers `items` and the changelog,
    /// not the vector tables (`--fix` applies those anyway, without a scan on every run). `None`
    /// from a daemon too old to report it, which `jkb doctor` says rather than reading as healthy.
    #[serde(default)]
    pub item_sequence: Option<ItemSequenceHealth>,
    /// The mounts and bindings that still name a retired serializer, which `jkb doctor --fix` on
    /// the host unbinds ([`jkb_core::retire::plan`]). `None` from a daemon too old to report them.
    #[serde(default)]
    pub retired: Option<jkb_core::retire::Retirement>,
    /// Plan steps (sprints) at or over the open-task cap, largest first: a sprint that accumulates
    /// work rather than batching it. A warning, never a failure — a step can be over the cap with recorded
    /// reasons. `None` from a daemon too old to report them, which `jkb doctor` says rather than
    /// reading as none.
    #[serde(default)]
    pub overloaded_steps: Option<Vec<StepLoad>>,
}

/// `kb.health`. Not an agent read: FTS5's integrity check is spelled as an `INSERT`, which the
/// daemon's `query_only` reader refuses.
///
/// # Errors
/// A failed read.
pub fn health(conn: &Connection) -> Result<Health, ApiError> {
    let schema_version = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(jkb_core::Error::from)?;
    let fts_ok = jkb_index::FtsIndexer::new().integrity_check(conn).is_ok();
    let all = jkb_core::sync_state::needs_attention(conn)?;
    let flagged_count = all.len();
    let flagged = all
        .into_iter()
        .take(MAX_FLAGGED)
        .map(|s| Flagged {
            uri: s.uri,
            status: s.status,
            detail: s.parse_error,
        })
        .collect();
    let vector_tables = jkb_index::vector_tables(conn)
        .map_err(|e| index_error(&e))?
        .len();
    let stale_vectors = if vector_tables == 0 {
        0
    } else {
        // Destructured exhaustively, so a new derived index is a compile error here rather
        // than stale rows this report never mentions.
        let jkb_index::StaleRows { vectors } =
            jkb_index::count_stale(conn).map_err(|e| index_error(&e))?;
        vectors
    };
    let unguarded_vector_tables =
        jkb_index::vector_tables_without_gc_trigger(conn).map_err(|e| index_error(&e))?;
    let unprovenanced_vectors =
        jkb_index::count_unprovenanced(conn).map_err(|e| index_error(&e))?;
    // The total is counted, and only the listed page is read: a KB with thousands of open
    // findings would otherwise read and title every one of them on the writer thread to keep 200.
    let unplanned_count = jkb_core::plan::unplanned_count(conn)?;
    let unplanned = jkb_core::plan::unplanned_first(conn, Some(MAX_UNPLANNED))?
        .into_iter()
        .map(|t| Unplanned {
            uid: t.uid,
            title: t.title,
        })
        .collect();
    let item_sequence = jkb_core::id_sequence::item_sequence(conn)?.into();
    let retired = jkb_core::retire::plan(conn)?;
    let overloaded_steps = jkb_core::plan::overloaded_steps(conn)?
        .into_iter()
        .map(StepLoad::from)
        .collect();
    Ok(Health {
        schema_version,
        fts_ok,
        flagged,
        flagged_count,
        vector_tables,
        stale_vectors,
        unguarded_vector_tables: Some(unguarded_vector_tables),
        unprovenanced_vectors: Some(unprovenanced_vectors),
        unplanned: Some(unplanned),
        unplanned_count: Some(unplanned_count),
        item_sequence: Some(item_sequence),
        retired: Some(retired),
        overloaded_steps: Some(overloaded_steps),
    })
}

fn index_error(e: &jkb_index::Error) -> ApiError {
    ApiError::with_code(crate::ErrorCode::Internal, e.to_string())
}

#[cfg(test)]
mod tests {
    use jkb_core::Db;

    /// Past [`super::MAX_FLAGGED`] the list is cut and the count is not.
    #[test]
    fn the_flagged_files_are_counted_past_the_listed_ones() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            for i in 0..=super::MAX_FLAGGED {
                let uri = format!("file:///r/f{i}.md");
                jkb_core::sync_state::upsert(
                    c,
                    m,
                    &jkb_core::sync_state::SyncStateWrite {
                        uri: &uri,
                        serializer: "document",
                        status: "needs_attention",
                        last_synced_hash: None,
                        base_blob_hash: None,
                        parse_error: Some("bad"),
                        quarantine_blob_hash: None,
                        document: None,
                    },
                )?;
            }
            Ok(())
        })
        .unwrap();
        let h = db.read_with(|c| super::health(c)).unwrap();
        assert_eq!(h.flagged.len(), super::MAX_FLAGGED);
        assert_eq!(h.flagged_count, super::MAX_FLAGGED + 1);
        assert!(h.fts_ok);
        assert_eq!((h.vector_tables, h.stale_vectors), (0, 0));
        assert_eq!(h.unguarded_vector_tables, Some(Vec::new()));
        assert_eq!(h.unprovenanced_vectors, Some(0));
        assert_eq!(h.flagged[0].detail.as_deref(), Some("bad"));
        assert_eq!(h.unplanned, Some(Vec::new()));
        assert_eq!(h.unplanned_count, Some(0));
    }

    /// Past [`super::MAX_UNPLANNED`] the list is cut and the count is not.
    #[test]
    fn the_unplanned_tasks_are_counted_past_the_listed_ones() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            for i in 0..=super::MAX_UNPLANNED {
                let task = jkb_core::task::NewTask::new(
                    format!("task:t{i}"),
                    format!("t{i}"),
                    jkb_core::task::Under::inbox_of("t"),
                );
                let id = jkb_core::task::create(c, m, &task)?;
                // Loose, as a task from before every task was filed under a step.
                if let Some(step) = jkb_core::containment::parent(c, id)? {
                    jkb_core::edge::unlink(c, m, step, id, jkb_types::EdgeType::ParentOf)?;
                    jkb_core::containment::uncontain(c, m, id)?;
                }
            }
            Ok(())
        })
        .unwrap();
        let h = db.read_with(|c| super::health(c)).unwrap();
        assert_eq!(
            h.unplanned.as_ref().map(Vec::len),
            Some(super::MAX_UNPLANNED)
        );
        assert_eq!(h.unplanned_count, Some(super::MAX_UNPLANNED + 1));
        assert_eq!(h.unplanned.unwrap()[0].title, "t0");
    }

    /// A daemon too old to report unplanned tasks is read as "not reported", never as none.
    #[test]
    fn an_older_health_payload_reads_as_not_reported() {
        let h: super::Health = serde_json::from_value(serde_json::json!({
            "schema_version": 1, "fts_ok": true, "flagged": [], "flagged_count": 0,
            "vector_tables": 0, "stale_vectors": 0
        }))
        .unwrap();
        assert_eq!((h.unplanned, h.unplanned_count), (None, None));
        assert_eq!(
            h.item_sequence, None,
            "an old daemon's sequence is not checked"
        );
        assert_eq!(
            h.unprovenanced_vectors, None,
            "an old daemon's provenance count is not checked"
        );
    }

    /// A vector with no `vector_provenance` row for its table is counted as unprovenanced, across
    /// every vec table, and one with a sidecar row for its table is not. A stale one — its item gone, or without content — is
    /// counted as stale only: `jkb index` never re-embeds it, the sweep deletes it, so the two
    /// counts must not overlap.
    #[test]
    fn vectors_without_provenance_are_counted() {
        let db = Db::open_in_memory_with(&[jkb_index::register], jkb_core::EXTENSIONS).unwrap();
        db.write_txn("t", |c, m| {
            let mut ids = Vec::new();
            for i in 0..4 {
                let note = jkb_core::item::NewItem {
                    uid: format!("n:{i}"),
                    kind: "note".to_owned(),
                    // The last has no content, so its vector is stale.
                    content: (i < 3).then(|| format!("note {i}")),
                    content_hash: None,
                    mime: None,
                };
                ids.push(jkb_core::item::upsert(c, m, &note)?.get());
            }
            // An id no item holds: an orphan, as a deleted item leaves on a pre-trigger table.
            let orphan = ids[3] + 100;
            // Two tables, as a store whose model changed has: one vector each without a sidecar
            // row, as written before `V030`, and one with.
            c.execute_batch(
                "CREATE VIRTUAL TABLE vec_items_2 USING vec0(item_id INTEGER PRIMARY KEY, embedding float[2]);
                 CREATE VIRTUAL TABLE vec_items_3 USING vec0(item_id INTEGER PRIMARY KEY, embedding float[3]);",
            )?;
            for (table, id, dim) in [
                ("vec_items_2", ids[0], 2),
                ("vec_items_3", ids[1], 3),
                ("vec_items_3", ids[2], 3),
                // Stale and without a sidecar row: neither is unprovenanced.
                ("vec_items_2", ids[3], 2),
                ("vec_items_3", orphan, 3),
            ] {
                c.execute(
                    &format!("INSERT INTO {table} (item_id, embedding) VALUES (?1, ?2)"),
                    rusqlite::params![id, vec![0_u8; dim * 4]],
                )?;
            }
            // Provenance is per table: `ids[0]`'s row names the other table, where it has no
            // vector, so its vector in `vec_items_2` is still unprovenanced.
            for (seq, (id, table)) in [(ids[2], "vec_items_3"), (ids[0], "vec_items_3")]
                .into_iter()
                .enumerate()
            {
                c.execute(
                    "INSERT INTO vector_provenance (item_id, table_name, content_rev, seq)
                     VALUES (?1, ?2, 0, ?3)",
                    rusqlite::params![id, table, i64::try_from(seq).unwrap() + 1],
                )?;
            }
            Ok(())
        })
        .unwrap();
        let h = db.read_with(|c| super::health(c)).unwrap();
        assert_eq!(h.vector_tables, 2);
        assert_eq!(
            h.unprovenanced_vectors,
            Some(2),
            "the stale rows are not counted as awaiting `jkb index`"
        );
        assert_eq!(h.stale_vectors, 2, "the NULL-content row and the orphan");
    }

    /// The `items` sequence is reported, healthy on a fresh store and not once it has fallen below
    /// an id the changelog remembers.
    #[test]
    fn the_item_sequence_is_reported() {
        let db = Db::open_in_memory().unwrap();
        let top = db
            .write_txn("t", |c, m| {
                let mut last = None;
                for i in 0..3 {
                    let note = jkb_core::item::NewItem {
                        uid: format!("n:{i}"),
                        kind: "note".to_owned(),
                        content: None,
                        content_hash: None,
                        mime: None,
                    };
                    last = Some(jkb_core::item::upsert(c, m, &note)?);
                }
                let top = last.expect("three notes");
                jkb_core::item::remove(c, m, top, true)?;
                Ok(top.get())
            })
            .unwrap();
        let h = db.read_with(|c| super::health(c)).unwrap();
        let seq = h.item_sequence.expect("reported");
        assert!(seq.is_healthy(), "{seq:?}");
        assert_eq!(
            (seq.effective, seq.rows, seq.high_water),
            (Some(top), 1, top)
        );

        // Lowered below the removed id, as a hand edit can leave it.
        db.write_txn("t", |c, _m| {
            Ok(c.execute(
                "UPDATE sqlite_sequence SET seq = 1 WHERE name = 'items'",
                [],
            )?)
        })
        .unwrap();
        let seq = db
            .read_with(|c| super::health(c))
            .unwrap()
            .item_sequence
            .unwrap();
        assert!(!seq.is_healthy(), "{seq:?}");
        assert_eq!((seq.effective, seq.high_water), (Some(1), top));
    }
}
