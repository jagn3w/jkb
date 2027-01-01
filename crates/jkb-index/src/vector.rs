//! The vector index — the ONLY module that touches `sqlite-vec` (design D9).
//!
//! All `sqlite-vec` SQL and the single unavoidable `unsafe` FFI call are isolated
//! here, so the rest of the workspace stays unsafe-free and the highest-churn
//! dependency has one blast radius.
//!
//! Each embedding dimension gets its own `vec_items_<dim>` `vec0` table with
//! `item_id` as the `INTEGER PRIMARY KEY` (the vec0 rowid), so KNN returns
//! `item_id` directly with no hot-path join, and upsert/delete key on it cleanly.
//! `embeddings_meta` is the catalog of which such tables exist. v1 uses exactly one
//! model/dim; the per-dim design merely permits more later.

use std::sync::{Arc, Once};

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};

use jkb_types::{CatalogIdentity, Embedder, Error as TypesError, ItemId};

use crate::{IndexItem, Indexer, Result};

/// How many ids one vector lookup binds — far under `SQLite`'s 32,766-variable limit.
const VECTOR_LOOKUP_BATCH: usize = 4096;

/// The condition under which a vector row is stale: its item is gone, or its item has no content.
///
/// **The** stale rule, spliced into both [`count_orphan_vectors`] and [`drop_orphan_vectors`] so
/// that what `jkb doctor` reports and what `jkb index --sweep` removes cannot drift apart. No
/// writer ever stores a vector for an item with NULL content — `rebuild` filters
/// `content IS NOT NULL`, the embed pass reads only [`pending_predicate`] rows, which require it —
/// so such a row is stale by construction, not by heuristic. One arises when an item's content is
/// cleared (an `UPDATE … content = NULL`, or `jkb undo` of a `set_content` whose before-state was
/// NULL) on a table that predates its `{table}_gc_cleared` trigger, or when `V010` reissued a
/// deleted item's id to an item created with no content. The read paths do not repeat this rule:
/// the trigger removes such rows at the source and the sweep removes the backlog.
const STALE_ROW: &str = "item_id NOT IN (SELECT id FROM items WHERE content IS NOT NULL)";

/// Delete stale vector rows — the item is gone or has no content ([`STALE_ROW`]) — across
/// **every** `vec_items_<dim>` table.
///
/// The vec tables are derived indexes (D9) but cannot carry a foreign key — they are virtual
/// tables, so `ON DELETE CASCADE` is not available to them — which means a deleted item leaves
/// its vector behind.
///
/// That used to be a **collision**, not just litter: `item_id` IS the rowid, and while
/// `items.id` was a plain rowid alias `SQLite` handed a freed rowid to the next item created,
/// which then inherited the dead embedding. `jkb ingest` -> `jkb undo` -> `jkb ingest` failed
/// on the second ingest and on every ingest into that database afterwards, while a vector
/// search for the deleted text returned the new document's chunks. Since D40 (`AUTOINCREMENT`)
/// the id is never reissued, so this is housekeeping — called explicitly by `jkb index --sweep`
/// and `jkb doctor --fix`, never implicitly by whichever path happened to delete.
///
/// A free function taking only a connection, because its callers have no embedder and must work
/// offline; and it sweeps every dimension's table, because a database whose embedding model
/// changed has more than one.
///
/// Crate-private: [`sweep_stale`] is the one way in, because it also installs the delete-GC
/// trigger, and a repair that skips that leaves a pre-trigger database generating more orphans.
///
/// # Errors
/// Returns an error if a statement fails.
pub(crate) fn drop_orphan_vectors(conn: &Connection) -> Result<usize> {
    let mut dropped = 0;
    for table in vector_tables(conn)? {
        // The name comes from `sqlite_master`, filtered to our own prefix — never from input.
        dropped += conn
            .prepare_cached(&format!("DELETE FROM {table} WHERE {STALE_ROW}"))?
            .execute([])?;
    }
    Ok(dropped)
}

/// How many stale vector rows exist — the item is gone or has no content ([`STALE_ROW`]) —
/// without deleting any.
///
/// The read-only half of [`drop_orphan_vectors`] — the same predicate, minus the delete — so
/// `jkb doctor` can report what `jkb doctor --fix` would remove and stay read-only. It lives
/// here beside the delete because the two must agree on what counts as an orphan and on which
/// tables are ours; the CLI previously carried its own copy of both queries, including the
/// `vec0` shadow-table filter that is the non-obvious part. Crate-private, like the delete:
/// [`count_stale`] is the public spelling.
///
/// # Errors
/// Returns an error if a statement fails.
pub(crate) fn count_orphan_vectors(conn: &Connection) -> Result<i64> {
    let mut total = 0;
    for table in vector_tables(conn)? {
        total += conn
            .prepare_cached(&format!("SELECT count(*) FROM {table} WHERE {STALE_ROW}"))?
            .query_row([], |row| row.get::<_, i64>(0))?;
    }
    Ok(total)
}

/// How many live vector rows, across every `vec_items_<dim>` table, have no `vector_provenance` row
/// for their table — the vectors written before `V030` recorded provenance (or whose provenance
/// `V069` could not attribute to one table), whose item still exists with content.
///
/// Telling a vector inherited through `V010`'s id reuse from a genuine one is impossible from
/// stored state (a vector cannot be inverted to its text, and the changelog cannot tell reuse from
/// `undo` of a delete), but every inherited vector predates `V030`, so this population contains
/// all of the live ones — and it is exactly what the next `jkb index` replaces, because
/// [`pending_predicate`] treats a vector with no sidecar row as pending. `jkb doctor` reports it.
///
/// A [`STALE_ROW`] is excluded: its item is gone or has no content, so `jkb index` never reaches
/// it (the pending predicate requires content) and the sweep deletes it instead. Counting it here
/// too would report one row twice, once as stale and once as awaiting a re-embed that never comes,
/// and `jkb doctor --fix` would list, beside the rows it removed, those same rows as left for
/// `jkb index`. The two counts are disjoint. Reads `item_id` only, a rowid read that decodes no embedding.
///
/// # Errors
/// Returns an error if a statement fails.
pub fn count_unprovenanced(conn: &Connection) -> Result<usize> {
    let mut total: i64 = 0;
    for table in vector_tables(conn)? {
        // The name comes from `sqlite_master`, filtered to our own prefix — never from input.
        total += conn
            .prepare_cached(&format!(
                "SELECT count(*) FROM {table}
                  WHERE NOT EXISTS (SELECT 1 FROM vector_provenance vs
                                     WHERE vs.item_id = {table}.item_id AND vs.table_name = ?1)
                    AND NOT ({STALE_ROW})"
            ))?
            .query_row([&table], |row| row.get::<_, i64>(0))?;
    }
    Ok(usize::try_from(total).unwrap_or(usize::MAX))
}

/// Rows in a derived index whose source item no longer exists, or no longer has content.
///
/// Indexes are derived and rebuildable (D9), but the vector tables are `vec0` **virtual**
/// tables and cannot carry a foreign key, so nothing deletes their rows for them. Since D40
/// (`items.id AUTOINCREMENT`) a leftover row is no longer *dangerous* — the freed id is never
/// reissued, so no new item can inherit its embedding — but it is still dead weight in an
/// index that grows monotonically, so it is worth finding and removing on demand.
///
/// A struct rather than a bare count because the set of derived indexes is open: FTS is
/// trigger-maintained today and a second vector backend is plausible. Every reader of a field
/// destructures it exhaustively (`let StaleRows { vectors } = …;`, no `..`), so adding a field is
/// a compile error at each of them rather than a silently unreported total. [`StaleRows::total`]
/// and [`StaleRows::is_empty`] cover every index.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StaleRows {
    /// Rows across every `vec_items_<dim>` table whose item is gone or has no content.
    pub vectors: usize,
}

impl StaleRows {
    /// Every stale row, across all derived indexes.
    #[must_use]
    pub fn total(self) -> usize {
        let Self { vectors } = self;
        vectors
    }

    /// Whether the derived indexes are clean.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.total() == 0
    }
}

/// One `vec0` KNN answer with its dead rows filtered out ([`VectorIndexer::knn_page`],
/// [`VectorIndexer::knn_live`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KnnPage {
    /// The neighbours whose item still exists, nearest-first.
    pub live: Vec<(ItemId, f32)>,
    /// Whether the caller has seen every live row: the index ran short of the fetch, and
    /// nothing was withheld by a truncation.
    pub index_exhausted: bool,
    /// How many rows `vec0` returned for the page, before the liveness filter.
    pub scanned: usize,
    /// How many of those rows the liveness filter dropped because their item is gone — orphan
    /// vectors that `jkb index --sweep` removes. `scanned - dead` is never less than
    /// `live.len()` (more only when [`VectorIndexer::knn_live`] truncated).
    pub dead: usize,
}

/// Find stale derived-index rows without changing anything.
///
/// The detect half of the pair; [`sweep_stale`] is the clean half and uses the same
/// predicates, so a report can never describe a different set from what a sweep would remove.
///
/// # Errors
/// Returns an error if a statement fails.
pub fn count_stale(conn: &Connection) -> Result<StaleRows> {
    Ok(StaleRows {
        vectors: usize::try_from(count_orphan_vectors(conn)?).unwrap_or(usize::MAX),
    })
}

/// Remove stale derived-index rows, returning what was removed.
///
/// # Errors
/// Returns an error if a statement fails.
pub fn sweep_stale(conn: &Connection) -> Result<StaleRows> {
    // Install the guard while we are here. A database with orphan rows is BY DEFINITION one
    // written before the trigger existed, so repairing it without installing the trigger fixes
    // today's rows and leaves it generating more — and these two commands (`jkb index --sweep`,
    // `jkb doctor --fix`) are the ones whose whole purpose is index hygiene. The trigger was
    // created only by `ensure_ready`, which needs a live embedder to know its table name;
    // `vector_tables` needs no embedder and finds every table, so repair can reach it.
    for table in vector_tables(conn)? {
        ensure_gc_trigger(conn, &table)?;
    }
    Ok(StaleRows {
        vectors: drop_orphan_vectors(conn)?,
    })
}

/// The highest item id any `vec_items_<dim>` table holds, across every dimension; 0 with no table.
///
/// The third source of the `items` id high-water mark, beside `items` and the changelog
/// (`jkb_core::id_sequence::raise_item_sequence` takes it as its floor). An orphan's id was once
/// used, so this is read BEFORE [`sweep_stale`] drops orphans. Read by the repair verbs only, never
/// on a hot path: it scans each table.
///
/// # Errors
/// Returns an error if a query fails.
pub fn max_vector_item_id(conn: &Connection) -> Result<i64> {
    let mut max = 0;
    for table in vector_tables(conn)? {
        // The name comes from `sqlite_master`, filtered to our own prefix — never from input.
        let top: i64 = conn
            .prepare_cached(&format!("SELECT COALESCE(MAX(item_id), 0) FROM {table}"))?
            .query_row([], |row| row.get(0))?;
        max = max.max(top);
    }
    Ok(max)
}

/// The SQL condition under which item `alias` needs a vector from `vector`: it has content, and
/// either no vector in `vector`'s table, or no `vector_provenance` row for that table, or one
/// recording a content revision other than the item's (`V030`, keyed per table by `V069`). **The**
/// pending rule — every reader that asks "what is waiting for the embedder" (the embed pass,
/// `jkb doctor`'s count) splices this fragment in rather than spelling its own, so a reader cannot
/// disagree with the writer about what is stale.
///
/// Freshness is derived from what [`VectorIndexer::upsert_vector`] recorded, never marked: the
/// `V030` trigger counts content changes in `items.content_rev`, and the sidecar names the revision
/// each vector was computed from. Nothing sets or clears a flag, so no writer of content has
/// anything to remember. A vector stored before `V030` has no sidecar row and is pending until it is
/// replaced, once; [`forget_sources`] makes the whole store so on purpose (`jkb index --all`).
///
/// The sidecar row is matched on `vector`'s table: the vectors live in one table per embedding
/// dimension, and each table's vector of an item was computed from its own revision of the text.
/// Keyed per item alone (`V030`), a store that alternated two models wrote the second table's
/// provenance over the first's, and switching back served a vector of since-edited text as
/// current. "No vector in this table" stays its own clause: [`Indexer::remove`] deletes a vector
/// and leaves its provenance, which then describes nothing.
///
/// `alias` is the caller's alias for `items` in the query the fragment is spliced into; it is one
/// of this workspace's own identifiers, never input. Bare blank content is pending here — the
/// embed pass decides blankness once, by `str::trim`, which SQL's ASCII `trim` cannot spell.
///
/// # Errors
/// Returns an error if the catalog lookup fails.
pub fn pending_predicate(conn: &Connection, vector: &VectorIndexer, alias: &str) -> Result<String> {
    if !vector.table_exists(conn)? {
        return Ok(format!("{alias}.content IS NOT NULL"));
    }
    Ok(format!(
        // `NOT IN` over the vec table's key is a lookup, not a scan, and every candidate is drawn
        // from `items`, so an orphan vector row (one whose item is gone) can never match it.
        "{alias}.content IS NOT NULL
         AND ({alias}.id NOT IN (SELECT item_id FROM {table})
              OR NOT EXISTS (SELECT 1 FROM vector_provenance vs
                              WHERE vs.item_id = {alias}.id
                                AND vs.table_name = '{table}'
                                AND vs.content_rev = {alias}.content_rev))",
        table = vector.table
    ))
}

/// Forget which text every stored vector was computed from, so every content item is pending.
/// Returns how many sidecar rows were removed.
///
/// `jkb index --all`: re-embed the store in place. Deletes no vector — each keeps serving until
/// the pass replaces it — and the pass it schedules is the ordinary resumable one, so an
/// interrupted run is finished by a plain `jkb index`. Not a mark: nothing has to be cleared
/// afterwards, because [`VectorIndexer::upsert_vector`] writes provenance beside each vector.
///
/// # Errors
/// Returns an error if the statement fails.
pub fn forget_sources(conn: &Connection) -> Result<usize> {
    Ok(conn
        .prepare_cached("DELETE FROM vector_provenance")?
        .execute([])?)
}

/// Create the two GC triggers for one `vec_items_<dim>` table, if they are not already there:
/// `{table}_gc` removes an item's vector when the item is deleted, and `{table}_gc_cleared` when
/// its content is set to NULL — the two halves of [`STALE_ROW`], enforced at the source.
///
/// A trigger lives in the database file rather than in a process, so it fires for every
/// connection, every process, and every call site written in future — including ones that never
/// link `jkb-index`. That is why the obligation lives here instead of in each deleter (D42.2).
///
/// The cleared trigger fires only on `UPDATE OF content`, so it stays off every other column, and
/// it writes only the vec table, so it cannot meet the FTS trigger-ordering problem `V030`
/// recorded. It leaves the `vector_provenance` row alone: an item with NULL content is never pending,
/// and restoring content bumps `content_rev`, which makes the item pending whatever the sidecar
/// says.
///
/// # Errors
/// Returns an error if a statement fails.
fn ensure_gc_trigger(conn: &Connection, table: &str) -> Result<()> {
    // `table` comes from `sqlite_master` filtered to our own prefix, or from a `VectorIndexer`'s
    // own dim — never from input.
    let [deleted, cleared] = gc_trigger_names(table);
    conn.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS {deleted} AFTER DELETE ON items BEGIN
             DELETE FROM {table} WHERE item_id = old.id;
         END;
         CREATE TRIGGER IF NOT EXISTS {cleared} AFTER UPDATE OF content ON items
           WHEN new.content IS NULL BEGIN
             DELETE FROM {table} WHERE item_id = new.id;
         END;"
    ))?;
    Ok(())
}

/// The names of the GC triggers guarding one `vec_items_<dim>` table — on delete, and on content
/// cleared: the one spelling, so the installer and [`vector_tables_without_gc_trigger`] cannot
/// disagree about them.
fn gc_trigger_names(table: &str) -> [String; 2] {
    [format!("{table}_gc"), format!("{table}_gc_cleared")]
}

/// Every `vec_items_<dim>` table missing either of its GC triggers (on delete, on content cleared).
///
/// Empty on a database whose vector tables were created or repaired by this version, since
/// `ensure_ready` and [`sweep_stale`] both install the triggers. A table listed here belongs to a
/// database written before a trigger existed, which still leaves a stale vector on every item
/// delete or content clear — so a store with no stale rows *today* is not healthy if this is
/// non-empty, and `jkb doctor` reports it. Checked by name, the same test
/// `CREATE TRIGGER IF NOT EXISTS` applies when installing them.
///
/// # Errors
/// Returns an error if a query fails.
pub fn vector_tables_without_gc_trigger(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT 1 FROM sqlite_master
          WHERE type = 'trigger' AND name = ?1 AND tbl_name = 'items'",
    )?;
    let mut missing = Vec::new();
    for table in vector_tables(conn)? {
        let mut guarded = true;
        for trigger in gc_trigger_names(&table) {
            guarded &= stmt.exists([trigger])?;
        }
        if !guarded {
            missing.push(table);
        }
    }
    Ok(missing)
}

/// Every `vec_items_<dim>` table in this database — one per embedding dimension the store has
/// ever used, so a database whose model changed has more than one.
///
/// `USING vec0` is what distinguishes the virtual table from the shadow tables vec0 creates
/// beside it (`..._info`, `..._chunks`, `..._rowids`), which share the name prefix, have no
/// `item_id` column, and must never be written to directly.
///
/// # Errors
/// Returns an error if the query fails.
pub fn vector_tables(conn: &Connection) -> Result<Vec<String>> {
    Ok(conn
        .prepare_cached(
            "SELECT name FROM sqlite_master
              WHERE type = 'table' AND name LIKE 'vec_items_%' AND sql LIKE '%vec0%'
           ORDER BY name",
        )?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Registers the statically-linked `sqlite-vec` extension so every `SQLite`
/// connection opened *afterwards* in this process gains the `vec0` virtual table
/// and vector functions.
///
/// This is the `sqlite-vec` implementation of `jkb_core::ExtensionRegistrar`. Rather
/// than calling it directly, hand it to core so it sequences the registration before
/// opening the connection: `Db::open_with(path, &[jkb_index::register], jkb_core::EXTENSIONS)`.
/// Idempotent and thread-safe — the registration runs at most once per process.
pub fn register() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        // SAFETY: `sqlite3_auto_extension` records a C function pointer that SQLite
        // invokes on each new connection. `sqlite3_vec_init` is exactly such an
        // init function; the transmute only erases its concrete signature to the
        // generic entry-point type SQLite expects. Both come from the pinned,
        // statically-linked `sqlite-vec` crate — no extension is loaded from disk
        // (design: no arbitrary `load_extension`). This is the one FFI call the
        // workspace's `deny(unsafe_code)` allows, scoped to this block.
        #[allow(unsafe_code, clippy::missing_transmute_annotations)]
        unsafe {
            rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute(
                sqlite_vec::sqlite3_vec_init as *const (),
            )));
        }
    });
}

/// Vector (KNN) index over item embeddings, backed by one `vec_items_<dim>` `vec0`
/// table. Holds the [`Embedder`] so [`VectorIndexer::rebuild`] can re-derive vectors
/// from item content (the source of truth stores text, not vectors).
pub struct VectorIndexer {
    embedder: Arc<dyn Embedder + Send + Sync>,
    dim: usize,
    table: String,
}

impl VectorIndexer {
    /// Build a vector indexer for `embedder`'s model/dim. The target table is
    /// `vec_items_<dim>`.
    #[must_use]
    pub fn new(embedder: Arc<dyn Embedder + Send + Sync>) -> Self {
        let dim = embedder.dim();
        Self {
            embedder,
            dim,
            table: format!("vec_items_{dim}"),
        }
    }

    /// The name of the backing `vec_items_<dim>` table.
    #[must_use]
    pub fn table_name(&self) -> &str {
        &self.table
    }

    /// `self.dim` as an `i64` for binding, refusing absurd dims rather than wrapping.
    fn dim_i64(&self) -> Result<i64> {
        i64::try_from(self.dim).map_err(|_| {
            TypesError::Validation(format!("embedding dim {} too large", self.dim)).into()
        })
    }

    /// Create the vec table if absent and reconcile the `embeddings_meta` catalog:
    /// on first use record `(model, dim, table, model_version)`; thereafter refuse a
    /// model/dim that doesn't match what the table was populated with.
    ///
    /// # Errors
    /// Returns an error if the DDL fails or the active embedder is incompatible with
    /// the recorded catalog entry.
    pub fn ensure_ready(&self, conn: &Connection) -> Result<()> {
        // `dim` is our own `usize` (never user input), so interpolating it into the
        // DDL — where a bound parameter is not allowed anyway — is injection-safe.
        conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE IF NOT EXISTS {table} USING vec0(
                 item_id INTEGER PRIMARY KEY,
                 embedding float[{dim}]
             );",
            table = self.table,
            dim = self.dim
        ))?;

        // A deleted item takes its vector with it, enforced by the **schema** (design D42.2).
        //
        // A vec0 table is virtual, so it can carry no foreign key and `ON DELETE CASCADE` is not
        // available to it. That obligation was previously procedural — every path that deleted an
        // item had to sweep — and it was discovered one missed call site at a time across four
        // review passes (`undo`, `item rm`, and both of ingest's capture arms), because readers
        // and deleters both outgrow any list of them.
        //
        // A trigger lives in the database file rather than in a process, so unlike the
        // `ItemDeleteHook` seam D40 rejected it fires for every connection, every process, and
        // every call site written in future — including ones that never link `jkb-index`. It is
        // created here, beside the table it protects, because only this module knows the table's
        // name (D9) and that the extension is loaded.
        //
        // Cost, accepted and tested: a connection that has NOT registered `sqlite-vec` cannot
        // resolve the virtual table, so deleting an item there fails. Every binary in this
        // workspace opens with `Db::open_with(path, &[jkb_index::register], …)`, and the trigger only
        // exists in databases that have a vec table, which only this module creates.
        ensure_gc_trigger(conn, &self.table)?;

        let existing: Option<(String, i64)> = conn
            .prepare_cached("SELECT model, dim FROM embeddings_meta WHERE table_name = ?1")?
            .query_row([&self.table], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;

        if let Some((model, dim)) = existing {
            let dim = usize::try_from(dim)
                .map_err(|_| TypesError::Validation(format!("catalog dim {dim} is invalid")))?;
            jkb_types::ensure_compatible(CatalogIdentity { model: &model, dim }, &*self.embedder)?;
        } else {
            // Best-effort: record the resolved version so `:latest` drift is
            // detectable later, but don't fail table setup if the backend is down.
            let version = self.embedder.resolved_version().ok().flatten();
            conn.prepare_cached(
                "INSERT INTO embeddings_meta(model, dim, table_name, model_version)
                 VALUES(?1, ?2, ?3, ?4)",
            )?
            .execute(params![
                self.embedder.model(),
                self.dim_i64()?,
                self.table,
                version,
            ])?;
        }
        Ok(())
    }

    /// Add or replace the vector for `id`, computed from the item's text at content revision
    /// `rev`, and record that provenance in `vector_provenance` under this indexer's table
    /// (`V069`), with the next store-wide `seq` — if item `id` exists and is still at `rev`.
    /// Returns whether a vector was written: `false` means the item is gone, or its text changed
    /// since it was read for embedding, and nothing was.
    ///
    /// **The one vector writer**, so the provenance cannot be skipped: freshness is derived from
    /// these rows ([`pending_predicate`]), never marked. Both checks are here, inside the caller's
    /// write transaction, rather than at each caller: embedding happens outside any transaction
    /// (it is the slow part), so an item can be deleted or edited between being read for
    /// embedding and its vector being stored. The GC trigger removes a vector when its item is
    /// deleted, but cannot stop one being written afterwards — a long `index_pending` backfill did
    /// exactly that, recreating the orphan the trigger exists to prevent. An edit in that window
    /// has bumped `content_rev`; storing the old text's vector under the new rev would make the
    /// edit look embedded for good, so the item is left pending instead.
    ///
    /// For a document `rev` is the revision its chunks were cut from, and the vector their
    /// centroid. `seq` is what lets a document see that a chunk's vector was written after its own;
    /// two rows' `seq` are compared only within one table.
    ///
    /// # Errors
    /// Returns [`crate::Error`] if `embedding`'s length is not the table dim, or a
    /// statement fails.
    pub fn upsert_vector(
        &self,
        conn: &Connection,
        id: ItemId,
        rev: i64,
        embedding: &[f32],
    ) -> Result<bool> {
        if embedding.len() != self.dim {
            return Err(TypesError::Validation(format!(
                "embedding length {} does not match vec table dim {}",
                embedding.len(),
                self.dim
            ))
            .into());
        }
        let current = conn
            .prepare_cached("SELECT 1 FROM items WHERE id = ?1 AND content_rev = ?2")?
            .exists(params![id.get(), rev])?;
        if !current {
            return Ok(false);
        }
        let bytes = embedding_to_bytes(embedding);
        // Delete then insert, rather than `INSERT OR REPLACE`: vec0 is a virtual table and
        // does **not** honour the conflict clause, so re-inserting an existing `item_id`
        // raises `UNIQUE constraint failed` instead of replacing. The comment here used to
        // claim otherwise, and the failure only surfaced when an id was reused — a rowid
        // freed by `undo` and handed to the next ingest, which then failed permanently.
        conn.prepare_cached(&format!("DELETE FROM {} WHERE item_id = ?1", self.table))?
            .execute([id.get()])?;
        conn.prepare_cached(&format!(
            "INSERT INTO {} (item_id, embedding) VALUES (?1, ?2)",
            self.table
        ))?
        .execute(params![id.get(), bytes])?;
        // `max(seq) + 1` is above every row that exists, which is all a comparison of two rows'
        // `seq` needs; a value freed by a delete off the top is reissued only when no row holds it.
        conn.prepare_cached(
            "INSERT INTO vector_provenance (item_id, table_name, content_rev, seq)
             VALUES (?1, ?2, ?3, (SELECT coalesce(max(seq), 0) + 1 FROM vector_provenance))
             ON CONFLICT (item_id, table_name) DO UPDATE SET content_rev = excluded.content_rev,
                                                             seq = excluded.seq",
        )?
        .execute(params![id.get(), self.table, rev])?;
        Ok(true)
    }

    /// Delete every vector in this indexer's table and forget every vector's provenance, leaving
    /// the whole store pending (`jkb index --rebuild`). The next embed pass re-derives it,
    /// resumably. Creates the table if absent, so a rebuild of a store that never had one is a
    /// no-op rather than an error.
    ///
    /// # Errors
    /// Returns an error if the catalog refuses this embedder or a statement fails.
    pub fn clear(&self, conn: &Connection) -> Result<()> {
        self.ensure_ready(conn)?;
        conn.execute_batch(&format!("DELETE FROM {};", self.table))?;
        forget_sources(conn)?;
        Ok(())
    }

    /// The stored vectors for `ids`, as an `item_id -> embedding` map. Ids with no vector
    /// are absent. Returns empty if no vec table exists yet.
    ///
    /// Reading vectors back out is what lets a parent item derive its vector from its
    /// children instead of from a truncated copy of its own text — `jkb-ingest` averages a
    /// document's chunk vectors rather than embedding the first few thousand characters of
    /// a document that may be a hundred times that long.
    ///
    /// # Errors
    /// Returns [`crate::Error`] if a statement fails or a stored blob is not a whole
    /// number of `f32`s of the table's dimension.
    pub fn vectors_for(
        &self,
        conn: &Connection,
        ids: &[ItemId],
    ) -> Result<std::collections::HashMap<ItemId, Vec<f32>>> {
        let mut out = std::collections::HashMap::new();
        if ids.is_empty() || !self.table_exists(conn)? {
            return Ok(out);
        }
        // In batches, each with a placeholder per id: one `IN` over every id of a large document's
        // chunks passed SQLite's 32,766-variable limit, so resuming a capture of a ~30 MB source failed
        // every time. Not one `json_each` parameter, as other lists are bound: the vec0 table is then
        // scanned whole for each call, where an `IN` over its key is looked up.
        for batch in ids.chunks(VECTOR_LOOKUP_BATCH) {
            // Placeholders are generated from a count; the ids themselves are bound.
            let placeholders = (1..=batch.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT item_id, embedding FROM {} WHERE item_id IN ({placeholders})",
                self.table
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(
                rusqlite::params_from_iter(batch.iter().map(|i| i.get())),
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )?;
            for row in rows {
                let (id, bytes) = row?;
                out.insert(ItemId::new(id), bytes_to_embedding(&bytes, self.dim)?);
            }
        }
        Ok(out)
    }

    /// K-nearest-neighbour search for `query`, returning up to `k` `(item_id,
    /// distance)` pairs nearest-first. Returns empty if no vec table exists yet.
    ///
    /// # Errors
    /// Returns [`crate::Error`] if `query`'s length is not the table dim, or a
    /// statement fails.
    pub fn knn(&self, conn: &Connection, query: &[f32], k: usize) -> Result<Vec<(ItemId, f32)>> {
        Ok(self.knn_live(conn, query, k)?.live)
    }

    /// The largest `k` `sqlite-vec` accepts (`SQLITE_VEC_VEC0_K_MAX`, sqlite-vec.c:7111); it
    /// hard-errors above it, so a caller that already over-fetches must not be multiplied into
    /// a raw extension error on the flagship read.
    const VEC0_K_MAX: usize = 4096;

    /// KNN, with the neighbours whose item no longer exists removed — and a flag saying whether
    /// the **index itself** ran out (design D42.3).
    ///
    /// The GC trigger stops new orphans, but a database that predates it still holds rows whose
    /// item is gone, and `vec0` has no foreign key to notice. Returned unfiltered, those rows
    /// displace real hits and reach the caller as ids that resolve to nothing — which is how
    /// `jkb search` came to print nothing at all and exit 0.
    ///
    /// Filtered in **Rust, after the query**, never as a SQL join: `sqlite-vec` requires a
    /// `LIMIT`/`k` constraint and rejects `ORDER BY` on anything but `distance`, and with `items`
    /// chosen as the outer loop a join would re-run the KNN once per item row.
    ///
    /// This **grows** its fetch (doubling up to `sqlite-vec`'s `k` limit) until it has `k` live
    /// neighbours, so it is for a caller with no growth loop of its own — the unrestricted
    /// search. A caller that already grows its own over-fetch must call [`Self::knn_page`]
    /// instead: two nested growth loops multiply, and since every `vec0` KNN scans the whole
    /// table whatever its `k`, an orphan-heavy database turned one scoped search into ~27 full
    /// scans where the outer loop alone does at most six.
    ///
    /// [`KnnPage::index_exhausted`] is `true` only when the caller has seen **every** live row
    /// (see [`Self::knn_page`]); [`KnnPage::scanned`] and [`KnnPage::dead`] describe the last,
    /// largest, page — each page is a prefix of the next, so it covers every earlier one.
    ///
    /// # Errors
    /// Returns an error if the query is the wrong length or a statement fails.
    pub fn knn_live(&self, conn: &Connection, query: &[f32], k: usize) -> Result<KnnPage> {
        let mut fetch = k.min(Self::VEC0_K_MAX);
        loop {
            let mut page = self.knn_page(conn, query, fetch)?;
            if page.live.len() >= k || page.index_exhausted || fetch >= Self::VEC0_K_MAX {
                // `index_exhausted` must mean "the caller has seen every live row", not merely
                // "the table had no more rows to give". Truncating a full page withholds live
                // neighbours, so a truncation reports not-exhausted.
                let truncated = page.live.len() > k;
                page.live.truncate(k);
                page.index_exhausted &= !truncated;
                return Ok(page);
            }
            fetch = (fetch * 2).min(Self::VEC0_K_MAX);
        }
    }

    /// **Exactly one** `vec0` KNN scan at `fetch` (clamped to `sqlite-vec`'s `k` limit), with
    /// the neighbours whose item no longer exists removed, nearest-first.
    ///
    /// The building block for a caller that owns its own growth loop (`jkb-search`'s scoped
    /// over-fetch): it never re-queries, so the caller's loop is the only thing that decides how
    /// many scans one search costs. Nothing is truncated — every live row of the page is
    /// returned — so the flag is simply whether the **index** ran out (`vec0` returned fewer
    /// rows than asked for), which then means the caller has seen every live row. It is not
    /// `live.len() < fetch`: once dead rows are filtered out that test reads a page full of
    /// orphans as exhaustion and stops growth early.
    ///
    /// [`KnnPage::dead`] counts the rows the liveness filter removed, which is how a search learns
    /// that the table needs `jkb index --sweep`: the filter otherwise hides the very rows that
    /// would have told it.
    ///
    /// # Errors
    /// Returns an error if the query is the wrong length or a statement fails.
    pub fn knn_page(&self, conn: &Connection, query: &[f32], fetch: usize) -> Result<KnnPage> {
        let fetch = fetch.min(Self::VEC0_K_MAX);
        let raw = self.knn_raw(conn, query, fetch)?;
        let scanned = raw.len();
        let live = Self::filter_live(conn, raw)?;
        Ok(KnnPage {
            index_exhausted: scanned < fetch,
            dead: scanned - live.len(),
            scanned,
            live,
        })
    }

    /// How many times this connection has run the `vec0` KNN statement, as `SQLite` counts it
    /// (`SQLITE_STMTSTATUS_RUN` on the cached statement) — `0` when no KNN has run or the
    /// statement has been evicted from the connection's cache.
    ///
    /// Every run is a full scan of the vector table whatever its `k`, so this is the cost
    /// measure for a search. A test seam: it lets a test bound the number of scans one search
    /// makes without timing anything.
    ///
    /// # Errors
    /// Returns an error if the statement cannot be prepared.
    #[doc(hidden)]
    pub fn knn_scans_run(&self, conn: &Connection) -> Result<i32> {
        let stmt = conn.prepare_cached(&self.knn_sql())?;
        Ok(stmt.get_status(rusqlite::StatementStatus::Run))
    }

    /// The `vec0` KNN statement — one spelling, shared by [`Self::knn_raw`] and
    /// [`Self::knn_scans_run`] so the counter reads the statement the search actually ran.
    fn knn_sql(&self) -> String {
        format!(
            "SELECT item_id, distance FROM {}
             WHERE embedding MATCH ?1 AND k = ?2
             ORDER BY distance",
            self.table
        )
    }

    /// Drop neighbours whose item row is gone, preserving distance order.
    fn filter_live(conn: &Connection, hits: Vec<(ItemId, f32)>) -> Result<Vec<(ItemId, f32)>> {
        if hits.is_empty() {
            return Ok(hits);
        }
        let placeholders = vec!["?"; hits.len()].join(", ");
        let live: std::collections::HashSet<i64> = conn
            .prepare(&format!(
                "SELECT id FROM items WHERE id IN ({placeholders})"
            ))?
            .query_map(
                params_from_iter(hits.iter().map(|(id, _)| Value::Integer(id.get()))),
                |row| row.get::<_, i64>(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(hits
            .into_iter()
            .filter(|(id, _)| live.contains(&id.get()))
            .collect())
    }

    fn knn_raw(&self, conn: &Connection, query: &[f32], k: usize) -> Result<Vec<(ItemId, f32)>> {
        if query.len() != self.dim {
            return Err(TypesError::Validation(format!(
                "query length {} does not match vec table dim {}",
                query.len(),
                self.dim
            ))
            .into());
        }
        if !self.table_exists(conn)? {
            return Ok(Vec::new());
        }
        let k = i64::try_from(k).map_err(|_| TypesError::Validation(format!("k {k} too large")))?;
        let bytes = embedding_to_bytes(query);
        let mut stmt = conn.prepare_cached(&self.knn_sql())?;
        let rows = stmt
            .query_map(params![bytes, k], |row| {
                Ok((ItemId::new(row.get(0)?), row.get::<_, f32>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Exact cosine distances from `query` to a specific, enumerated set of items —
    /// the recall-preserving path for a *small* scope (design D9). Rather than ask
    /// the ANN index for the global nearest neighbours and hope the in-scope ones
    /// survive, this scores exactly the `ids` given, using `sqlite-vec`'s
    /// `vec_distance_cosine` scalar over the stored vectors. Returns `(item_id,
    /// distance)` nearest-first; items in `ids` that have no stored vector are simply
    /// absent from the result.
    ///
    /// Partition seam (D9): when the vec table is later partitioned by a coarse key,
    /// this exact path is unaffected (it addresses rows by `item_id`); only the
    /// approximate [`Self::knn`] path needs to learn the partition column.
    ///
    /// # Errors
    /// Returns [`crate::Error`] if `query`'s length is not the table dim, or a
    /// statement fails.
    pub fn distances_for(
        &self,
        conn: &Connection,
        query: &[f32],
        ids: &[ItemId],
    ) -> Result<Vec<(ItemId, f32)>> {
        if query.len() != self.dim {
            return Err(TypesError::Validation(format!(
                "query length {} does not match vec table dim {}",
                query.len(),
                self.dim
            ))
            .into());
        }
        if ids.is_empty() || !self.table_exists(conn)? {
            return Ok(Vec::new());
        }
        // `?1` is the query vector; the remaining placeholders are the item ids.
        let placeholders = vec!["?"; ids.len()].join(", ");
        let mut params: Vec<Value> = Vec::with_capacity(ids.len() + 1);
        params.push(Value::Blob(embedding_to_bytes(query)));
        params.extend(ids.iter().map(|id| Value::Integer(id.get())));
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT item_id, vec_distance_cosine(embedding, ?1) AS distance
             FROM {} WHERE item_id IN ({placeholders})
             ORDER BY distance",
            self.table
        ))?;
        let rows = stmt
            .query_map(params_from_iter(params.iter()), |row| {
                Ok((ItemId::new(row.get(0)?), row.get::<_, f32>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Whether the backing vec table has been created yet.
    fn table_exists(&self, conn: &Connection) -> Result<bool> {
        let found: Option<i64> = conn
            .prepare_cached("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
            .query_row([&self.table], |row| row.get(0))
            .optional()?;
        Ok(found.is_some())
    }
}

impl Indexer for VectorIndexer {
    // The trait fixes the signature to `-> &str`; the literal is intentional.
    #[allow(clippy::unnecessary_literal_bound)]
    fn name(&self) -> &str {
        "vector"
    }

    fn accepts(&self, item: &IndexItem) -> bool {
        item.content.is_some()
    }

    fn index(&self, conn: &Connection, item: &IndexItem) -> Result<()> {
        // Capture must not block on the embedder (design D21): if no embedding is
        // supplied, leave the item un-vectorized for a later embed pass.
        if let Some(embedding) = item.embedding {
            self.ensure_ready(conn)?;
            self.upsert_vector(conn, item.id, item.content_rev, embedding)?;
        }
        Ok(())
    }

    fn remove(&self, conn: &Connection, id: ItemId) -> Result<()> {
        if self.table_exists(conn)? {
            conn.prepare_cached(&format!("DELETE FROM {} WHERE item_id = ?1", self.table))?
                .execute([id.get()])?;
        }
        Ok(())
    }

    /// Empty the table and the provenance, then re-embed every content item from its own text —
    /// **except documents**. A document's vector is the centroid of its chunks' (`jkb-ingest`'s
    /// `Pipeline::embed_document`, the only writer of one), and embedding its whole text here gave
    /// it a vector of a truncated prefix that claims to describe all of it. Documents are left
    /// pending for the embed pass. Blank text is skipped: there is nothing to embed.
    fn rebuild(&self, conn: &Connection) -> Result<()> {
        self.clear(conn)?;

        // Re-derive every vector from item content (the source of truth). Collect
        // first so the read statement is dropped before we borrow `conn` to write.
        let rows: Vec<(i64, String, i64)> = {
            let mut stmt = conn.prepare_cached(
                "SELECT id, content, content_rev FROM items
                  WHERE content IS NOT NULL AND kind <> 'document'",
            )?;
            let collected = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
        };
        for (id, content, rev) in rows {
            if content.trim().is_empty() {
                continue;
            }
            let embedding = self.embedder.embed(&content)?;
            self.upsert_vector(conn, ItemId::new(id), rev, &embedding)?;
        }
        Ok(())
    }
}

/// Serialize a vector to `sqlite-vec`'s little-endian float32 byte layout.
fn embedding_to_bytes(v: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(v.len() * 4);
    for f in v {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    bytes
}

/// Decode a little-endian `f32` blob written by [`embedding_to_bytes`], validating that it
/// is a whole number of floats of the expected dimension — a short or misaligned blob means
/// the table and the catalog disagree, which must surface rather than yield a silent
/// half-vector.
fn bytes_to_embedding(bytes: &[u8], dim: usize) -> Result<Vec<f32>> {
    if bytes.len() != dim * 4 {
        return Err(TypesError::Validation(format!(
            "stored embedding is {} bytes, expected {} ({dim} x f32)",
            bytes.len(),
            dim * 4
        ))
        .into());
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{bytes_to_embedding, embedding_to_bytes, register};

    #[test]
    fn embedding_bytes_round_trip_and_reject_a_wrong_length_blob() {
        let v = vec![0.5_f32, -1.25, 0.0, 3.5];
        let bytes = embedding_to_bytes(&v);
        assert_eq!(bytes_to_embedding(&bytes, 4).unwrap(), v);
        // A blob that is not exactly dim x f32 means the table and catalog disagree; that
        // must surface rather than yield a silent half-vector.
        assert!(bytes_to_embedding(&bytes, 8).is_err());
        assert!(bytes_to_embedding(&bytes[..7], 4).is_err());
    }

    use rusqlite::Connection;

    #[test]
    fn vec0_knn_returns_item_id_directly_after_registration() {
        register();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE vt USING vec0(item_id INTEGER PRIMARY KEY, embedding float[3]);",
        )
        .unwrap();
        for (id, v) in [(101i64, [1.0f32, 0.0, 0.0]), (102, [0.0, 1.0, 0.0])] {
            conn.execute(
                "INSERT INTO vt (item_id, embedding) VALUES (?1, ?2)",
                rusqlite::params![id, embedding_to_bytes(&v)],
            )
            .unwrap();
        }

        let (item_id, dist): (i64, f32) = conn
            .query_row(
                "SELECT item_id, distance FROM vt
                 WHERE embedding MATCH ?1 AND k = 1
                 ORDER BY distance",
                [embedding_to_bytes(&[1.0, 0.0, 0.0])],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(item_id, 101);
        assert!(dist.abs() < 1e-6);
    }

    #[test]
    fn distances_for_scores_only_the_requested_ids_exactly() {
        use jkb_types::ItemId;

        // A tiny stand-in embedder (dim 3) so `VectorIndexer::new` has something to
        // hold; the vectors are hand-seeded, so `embed` is never exercised.
        struct E;
        impl jkb_types::Embedder for E {
            #[allow(clippy::unnecessary_literal_bound)]
            fn model(&self) -> &str {
                "e"
            }
            fn dim(&self) -> usize {
                3
            }
            fn embed(&self, _t: &str) -> jkb_types::Result<Vec<f32>> {
                Ok(vec![0.0; 3])
            }
            fn health_check(&self) -> jkb_types::Result<()> {
                Ok(())
            }
        }

        register();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE vec_items_3 USING vec0(item_id INTEGER PRIMARY KEY, embedding float[3]);",
        )
        .unwrap();
        for (id, v) in [
            (1i64, [1.0f32, 0.0, 0.0]),
            (2, [0.0, 1.0, 0.0]),
            (3, [0.0, 0.0, 1.0]),
        ] {
            conn.execute(
                "INSERT INTO vec_items_3 (item_id, embedding) VALUES (?1, ?2)",
                rusqlite::params![id, embedding_to_bytes(&v)],
            )
            .unwrap();
        }

        let indexer = super::VectorIndexer::new(std::sync::Arc::new(E));

        // Query nearest [1,0,0]; ask only for ids {2, 3} — id 1 must be excluded even
        // though it is the true nearest, proving the scope is respected.
        let out = indexer
            .distances_for(&conn, &[1.0, 0.0, 0.0], &[ItemId::new(2), ItemId::new(3)])
            .unwrap();
        let ids: Vec<i64> = out.iter().map(|(id, _)| id.get()).collect();
        assert!(!ids.contains(&1), "id 1 is out of the requested set");
        assert_eq!(ids.len(), 2);
        // Both are orthogonal to the query => equal cosine distance ~1.0.
        for (_, d) in &out {
            assert!((d - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn embedding_bytes_are_little_endian_f32() {
        assert_eq!(embedding_to_bytes(&[1.0]), 1.0f32.to_le_bytes().to_vec());
        assert_eq!(embedding_to_bytes(&[]), Vec::<u8>::new());
    }
}
