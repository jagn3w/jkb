-- Vector provenance is kept per vec table, not per item: `vector_provenance` replaces V030's
-- `vector_sources`.
--
-- `vector_sources` held one row per item, but the vectors it describes live in one
-- `vec_items_<dim>` table per embedding dimension. A store that alternates two models of different
-- dimensions wrote the second model's provenance over the first's: use model A, switch to B, edit
-- an item and embed it with B, then switch back to A, and the one sidecar row names the item's
-- current revision, so A's table serves a vector of the item's old text that reads as current,
-- with nothing pending. `jkb index --all` was the only remedy, and nothing told anyone to run it.
--
-- The key is now `(item_id, table_name)`: a row records the content revision the vector in THAT
-- table was computed from. `jkb_index::pending_predicate` and `VectorIndexer::upsert_vector` match
-- on the table, and a document's centroid is stale when a chunk's vector in the same table was
-- written after its own (`seq` compared within one table). `seq` stays a store-wide counter; only
-- comparisons of two rows of one table read it.
--
-- A new table under a new name, rather than a rebuild of the old one under its own: `SQLite`
-- changes a primary key only by rebuilding the table, and a rebuild needs a scratch table that no
-- extension owns, which the migration-ownership check refuses. The kernel lists `vector_sources`
-- among its retired tables, so the drop below is the only DDL that may name it, and a database
-- that still holds it is refused at open.
--
-- Backfill. Every existing row was written by a vector writer of some table, but the row does not
-- say which. When the catalog names exactly one table, every vector in the store is in it, so the
-- rows are attributed to it and nothing re-embeds. Otherwise the rows are dropped, so every item is
-- pending and that store re-embeds once, resumably, with the old vectors serving until replaced —
-- guessing an attribution could make a vector of old text read as current, the defect being fixed.
-- A store with no catalog row has no vectors, and no rows to keep either.
--
-- Still derived index state (D9), like the vec tables: not changelogged, and `ON DELETE CASCADE`
-- drops a deleted item's rows with the vectors the GC triggers drop.

CREATE TABLE vector_provenance (
    item_id     INTEGER NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    table_name  TEXT NOT NULL,
    content_rev INTEGER NOT NULL,
    seq         INTEGER NOT NULL,
    PRIMARY KEY (item_id, table_name)
);

INSERT INTO vector_provenance (item_id, table_name, content_rev, seq)
SELECT vs.item_id, (SELECT min(table_name) FROM embeddings_meta), vs.content_rev, vs.seq
  FROM vector_sources vs
 WHERE (SELECT count(DISTINCT table_name) FROM embeddings_meta) = 1;

DROP TABLE vector_sources;

-- `upsert_vector` takes the next `seq` as `max(seq) + 1`.
CREATE INDEX idx_vector_provenance_seq ON vector_provenance (seq);
