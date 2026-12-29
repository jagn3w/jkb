//! Sync journal repository (design D25): file-level sync state, one row per synced
//! file `uri`. Where a `binding` records where one *item*'s bytes live, `sync_state`
//! records the reconcile state of a whole *file* — which serializer produced it, its
//! last-synced hash, a content-addressed reference to the last-synced **base** bytes
//! (for three-way merge), and any unresolved `conflict` / `needs_attention` status
//! with a parse error. Surfaced read-only as the `_sys/sync` view.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use crate::changelog::{Entity, Op};
use crate::store::WriteMeta;
use crate::{changelog, Result};

/// One file's row in the sync journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncState {
    /// The file's `file://<path>` uri (bare, no `#fragment`).
    pub uri: String,
    /// The serializer that last produced this file.
    pub serializer: String,
    /// `ok`, `conflict`, or `needs_attention`.
    pub status: String,
    /// blake3 of the last-synced (rendered) bytes.
    pub last_synced_hash: Option<String>,
    /// `blobs.hash` of the last-synced bytes — the three-way base.
    pub base_blob_hash: Option<String>,
    /// Actionable message when `status = 'needs_attention'`.
    pub parse_error: Option<String>,
    /// `blobs.hash` of the failing bytes the retired `tasks` serializer stashed on quarantine.
    /// The sync engine no longer writes one; a row written before the retirement may still hold
    /// it.
    pub quarantine_blob_hash: Option<String>,
    /// The structure (block order and section headers) the retired `tasks` serializer kept as
    /// JSON. The sync engine no longer writes it: a document is its whole text, so it has none.
    pub document: Option<String>,
    /// Timestamp of the last journal write.
    pub updated_at: String,
}

/// The desired journal row for one file, written in a single [`upsert`]. Borrowed so
/// the engine can pass through the existing row's hashes when only the status changes.
#[derive(Debug, Clone, Copy)]
pub struct SyncStateWrite<'a> {
    /// The file's `file://<path>` uri (bare, no `#fragment`).
    pub uri: &'a str,
    /// The serializer that produced this file.
    pub serializer: &'a str,
    /// `ok`, `conflict`, or `needs_attention`.
    pub status: &'a str,
    /// blake3 of the last-synced (rendered) bytes.
    pub last_synced_hash: Option<&'a str>,
    /// `blobs.hash` of the last-synced bytes — the three-way base.
    pub base_blob_hash: Option<&'a str>,
    /// Actionable message when `status = 'needs_attention'`.
    pub parse_error: Option<&'a str>,
    /// See [`SyncState::quarantine_blob_hash`]; the sync engine writes `None`.
    pub quarantine_blob_hash: Option<&'a str>,
    /// See [`SyncState::document`]; the sync engine writes `None`.
    pub document: Option<&'a str>,
}

/// Whether `hash` is the journal's base for `uri` AND the blob it names is in the archive: the
/// settled case, where bytes hashing to `hash` are provably already stored. The archive-before-
/// overwrite step asks this to skip a write transaction a settled file does not need.
///
/// Asks for the blob as well as the journal so the answer does not rest on every writer of
/// `base_blob_hash` having stored its blob first (they do, and blobs are never deleted — but the
/// guarantee this guards is "no overwrite without a copy", so it is checked, not inferred).
///
/// # Errors
/// Returns an error if the query fails.
pub fn base_is_archived(conn: &Connection, uri: &str, hash: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM sync_state s JOIN blobs b ON b.hash = s.base_blob_hash
             WHERE s.uri = ?1 AND s.base_blob_hash = ?2",
        )?
        .query_row([uri, hash], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Fetch the journal row for `uri`, if one exists.
///
/// # Errors
/// Returns an error if the query fails.
pub fn get(conn: &Connection, uri: &str) -> Result<Option<SyncState>> {
    let state = conn
        .prepare_cached(
            "SELECT uri, serializer, status, last_synced_hash, base_blob_hash,
                    parse_error, quarantine_blob_hash, document, updated_at
             FROM sync_state WHERE uri = ?1",
        )?
        .query_row([uri], |row| {
            Ok(SyncState {
                uri: row.get(0)?,
                serializer: row.get(1)?,
                status: row.get(2)?,
                last_synced_hash: row.get(3)?,
                base_blob_hash: row.get(4)?,
                parse_error: row.get(5)?,
                quarantine_blob_hash: row.get(6)?,
                document: row.get(7)?,
                updated_at: row.get(8)?,
            })
        })
        .optional()?;
    Ok(state)
}

/// Insert or replace the journal row for a file (the single write point), stamping
/// `updated_at` and recording the change in the changelog.
///
/// **A write that changes nothing is not made.** Every route that re-judges a standing flag — the
/// watcher's backed-off full-sync retry, a startup pass, a database pass — re-flagged the same file with
/// the same reason, and each wrote a changelog row holding the whole document twice and restamped
/// `updated_at`, so a flag that stood for a day left thousands of identical rows behind it and `jkb
/// doctor` could not say how long it had stood.
///
/// # Errors
/// Returns an error if a statement or the changelog append fails.
pub fn upsert(conn: &Connection, meta: &WriteMeta, w: &SyncStateWrite) -> Result<()> {
    // Read the row BEFORE writing, so the changelog carries something `undo` can restore.
    // Without it a sync transaction was half-invertible: `undo` deleted the items and left
    // `last_synced_hash` describing bytes that no longer had any, after which the next
    // reconcile read "KB changed, disk did not" and exported an item-less render over the
    // file. Same rule `mount::create` and `containment::contain` follow.
    let existing = get(conn, w.uri)?;
    if existing.as_ref().is_some_and(|row| {
        row.serializer == w.serializer
            && row.status == w.status
            && row.last_synced_hash.as_deref() == w.last_synced_hash
            && row.base_blob_hash.as_deref() == w.base_blob_hash
            && row.parse_error.as_deref() == w.parse_error
            && row.quarantine_blob_hash.as_deref() == w.quarantine_blob_hash
            && row.document.as_deref() == w.document
    }) {
        return Ok(());
    }
    let before = existing.map(|row| {
        json!({
            "status": row.status,
            "serializer": row.serializer,
            "last_synced_hash": row.last_synced_hash,
            "base_blob_hash": row.base_blob_hash,
            // EVERY restorable column, not a hand-picked subset. Structure and hashes must
            // rewind together — leaving one forward is a KB that disagrees with its own base —
            // and `parse_error`/`quarantine_blob_hash` had already fallen out of the earlier
            // list, so undo restored `needs_attention` with no message explaining it.
            "document": row.document,
            "parse_error": row.parse_error,
            "quarantine_blob_hash": row.quarantine_blob_hash,
        })
    });
    conn.prepare_cached(
        "INSERT INTO sync_state
             (uri, serializer, status, last_synced_hash, base_blob_hash,
              parse_error, quarantine_blob_hash, document, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
         ON CONFLICT(uri) DO UPDATE SET
             serializer = excluded.serializer, status = excluded.status,
             last_synced_hash = excluded.last_synced_hash,
             base_blob_hash = excluded.base_blob_hash,
             parse_error = excluded.parse_error,
             quarantine_blob_hash = excluded.quarantine_blob_hash,
             document = excluded.document,
             updated_at = excluded.updated_at",
    )?
    .execute(params![
        w.uri,
        w.serializer,
        w.status,
        w.last_synced_hash,
        w.base_blob_hash,
        w.parse_error,
        w.quarantine_blob_hash,
        w.document,
    ])?;
    // `base_blob_hash` is recorded here on purpose: the blob it names is the exact bytes of
    // this file at this sync, and blobs are never deleted. Journalling the hash turns the
    // blob store from an anonymous archive into a per-file **history** — "what did this file
    // look like at each sync, and which blob holds it" — which is what you need when a sync
    // has already written a wrong version over your work.
    changelog::append(
        conn,
        meta,
        Op::Update,
        Entity::SYNC_STATE,
        w.uri,
        before.as_ref(),
        Some(&json!({
            "status": w.status,
            "serializer": w.serializer,
            "base_blob_hash": w.base_blob_hash,
            "last_synced_hash": w.last_synced_hash,
            "document": w.document,
        })),
    )?;
    Ok(())
}

/// Delete the journal row for `uri`, logging every column so `jkb undo` puts it back. Returns
/// whether there was a row. The blobs it names are left alone: blobs are never deleted.
///
/// # Errors
/// Returns an error if a statement or the changelog append fails.
pub fn delete(conn: &Connection, meta: &WriteMeta, uri: &str) -> Result<bool> {
    let Some(row) = get(conn, uri)? else {
        return Ok(false);
    };
    conn.prepare_cached("DELETE FROM sync_state WHERE uri = ?1")?
        .execute([uri])?;
    changelog::append(
        conn,
        meta,
        Op::Delete,
        Entity::SYNC_STATE,
        uri,
        Some(&json!({
            "uri": row.uri,
            "serializer": row.serializer,
            "status": row.status,
            "last_synced_hash": row.last_synced_hash,
            "base_blob_hash": row.base_blob_hash,
            "parse_error": row.parse_error,
            "quarantine_blob_hash": row.quarantine_blob_hash,
            "document": row.document,
            "updated_at": row.updated_at,
        })),
        None,
    )?;
    Ok(true)
}

/// Every journal row, ordered by uri.
///
/// # Errors
/// Returns an error if the query fails.
pub fn all(conn: &Connection) -> Result<Vec<SyncState>> {
    let mut stmt = conn.prepare_cached(
        "SELECT uri, serializer, status, last_synced_hash, base_blob_hash,
                parse_error, quarantine_blob_hash, document, updated_at
         FROM sync_state ORDER BY uri",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SyncState {
            uri: row.get(0)?,
            serializer: row.get(1)?,
            status: row.get(2)?,
            last_synced_hash: row.get(3)?,
            base_blob_hash: row.get(4)?,
            parse_error: row.get(5)?,
            quarantine_blob_hash: row.get(6)?,
            document: row.get(7)?,
            updated_at: row.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Every file currently in a non-`ok` state (`conflict` / `needs_attention`), ordered
/// by uri. Backs the `jkb doctor` diagnostic.
///
/// # Errors
/// Returns an error if the query fails.
pub fn needs_attention(conn: &Connection) -> Result<Vec<SyncState>> {
    let mut stmt = conn.prepare_cached(
        "SELECT uri, serializer, status, last_synced_hash, base_blob_hash,
                parse_error, quarantine_blob_hash, document, updated_at
         FROM sync_state WHERE status != 'ok' ORDER BY uri",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SyncState {
            uri: row.get(0)?,
            serializer: row.get(1)?,
            status: row.get(2)?,
            last_synced_hash: row.get(3)?,
            base_blob_hash: row.get(4)?,
            parse_error: row.get(5)?,
            quarantine_blob_hash: row.get(6)?,
            document: row.get(7)?,
            updated_at: row.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Clear a file's non-`ok` status, keeping everything else the row holds.
///
/// Returns whether a row was actually settled. The hashes and the base blob are preserved
/// deliberately: they are the three-way base, and dropping them would turn a later
/// re-appearance of the file into a spurious conflict instead of a clean reconcile.
///
/// The one verb for "this flag no longer describes anything" — a file the mount stopped
/// syncing, a refused ghost whose file the user deleted. Both callers had a hand-written copy
/// of this write, each restating the full [`SyncStateWrite`] field list, so a new field would
/// have had to be threaded through two places that nothing linked.
///
/// # Errors
/// Returns an error if the read or the write fails.
pub fn settle(conn: &Connection, meta: &WriteMeta, uri: &str) -> Result<bool> {
    let Some(row) = get(conn, uri)? else {
        return Ok(false);
    };
    if row.status == "ok" {
        return Ok(false);
    }
    upsert(
        conn,
        meta,
        &SyncStateWrite {
            uri,
            serializer: &row.serializer,
            status: "ok",
            last_synced_hash: row.last_synced_hash.as_deref(),
            base_blob_hash: row.base_blob_hash.as_deref(),
            parse_error: None,
            quarantine_blob_hash: row.quarantine_blob_hash.as_deref(),
            document: row.document.as_deref(),
        },
    )?;
    Ok(true)
}

/// Every flagged row whose uri names a file under `dir`.
///
/// Driven off the **journal**, not off bindings: a file that failed to parse on its very
/// first sync has a `needs_attention` row and no bindings at all, so a bindings-driven sweep
/// could never reach it — and once that file was deleted, nothing could clear the flag.
///
/// Compared as **paths**, not as strings. `str::starts_with` made `/repos/openspec` match
/// `/repos/openspec-archive/tasks.md`, so syncing one mount reached into a differently-named
/// one and cleared its flags — and a cleared flag is indistinguishable from a fixed file.
///
/// # Errors
/// Returns an error if the query fails.
pub fn flagged_under(conn: &Connection, dir: &Path) -> Result<Vec<SyncState>> {
    Ok(needs_attention(conn)?
        .into_iter()
        .filter(|s| {
            s.uri
                .strip_prefix("file://")
                .is_some_and(|p| Path::new(p).starts_with(dir))
        })
        .collect())
}

/// The changelog actor every write of the sync engine is recorded under.
pub const SYNC_ACTOR: &str = "sync";

/// What the changelog holds past a watcher's last look: the newest entry's id, and whether any entry
/// since `after` was written by someone other than [`SYNC_ACTOR`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writes {
    /// The newest changelog id, or `after` when there is none newer.
    pub latest: i64,
    /// Something other than sync wrote since `after`.
    pub by_others: bool,
}

/// The newest changelog id (`0` for none) — where a watcher starts looking, without reading the log.
///
/// # Errors
/// Returns an error if the query fails.
pub fn latest_write(conn: &Connection) -> Result<i64> {
    Ok(conn
        .prepare_cached("SELECT coalesce(max(id), 0) FROM changelog")?
        .query_row([], |r| r.get(0))?)
}

/// The changelog past `after` (`0` for all of it), for a file watcher asking whether the knowledge
/// base changed under a bound file — a task edited by `jkb task` on the host, or by a container
/// through `jkb serve` — which no filesystem event reports. Sync's own writes do not count: they
/// are the result of reconciling, and counting them would have every pass trigger the next. Reads only
/// the entries since `after`, so a watcher polling on each idle tick pays for what is new.
///
/// # Errors
/// Returns an error if the query fails.
pub fn writes_since(conn: &Connection, after: i64) -> Result<Writes> {
    let (latest, by_others): (Option<i64>, Option<i64>) = conn
        .prepare_cached(
            "SELECT max(id), max(coalesce(actor, '') <> ?2) FROM changelog WHERE id > ?1",
        )?
        .query_row(params![after, SYNC_ACTOR], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(Writes {
        latest: latest.unwrap_or(after),
        by_others: by_others == Some(1),
    })
}

#[cfg(test)]
mod tests {
    use super::{get, needs_attention, upsert, SyncStateWrite};
    use crate::Db;

    #[test]
    fn upsert_get_and_needs_attention() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |conn, meta| {
            upsert(
                conn,
                meta,
                &SyncStateWrite {
                    uri: "file:///r/tasks.md",
                    serializer: "tasks",
                    status: "ok",
                    last_synced_hash: Some("h1"),
                    base_blob_hash: Some("b1"),
                    parse_error: None,
                    quarantine_blob_hash: None,
                    document: None,
                },
            )?;
            upsert(
                conn,
                meta,
                &SyncStateWrite {
                    uri: "file:///r/broken.md",
                    serializer: "tasks",
                    status: "needs_attention",
                    last_synced_hash: Some("h2"),
                    base_blob_hash: Some("b2"),
                    parse_error: Some("bad token on line 3"),
                    quarantine_blob_hash: Some("q2"),
                    document: None,
                },
            )
        })
        .unwrap();

        let ok = db
            .read(|conn| get(conn, "file:///r/tasks.md"))
            .unwrap()
            .unwrap();
        assert_eq!(ok.status, "ok");
        assert_eq!(ok.base_blob_hash.as_deref(), Some("b1"));

        let flagged = db.read(|c| needs_attention(c)).unwrap();
        assert_eq!(flagged.len(), 1);
        assert_eq!(flagged[0].uri, "file:///r/broken.md");
        assert_eq!(
            flagged[0].parse_error.as_deref(),
            Some("bad token on line 3")
        );

        // The _sys/sync view exposes the same rows.
        let via_view: i64 = db
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM sys_sync", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(via_view, 2);
    }

    #[test]
    fn upsert_replaces_on_conflict() {
        let db = Db::open_in_memory().unwrap();
        let write = |status: &'static str, hash: &'static str| {
            let db = &db;
            db.write_txn("t", move |conn, meta| {
                upsert(
                    conn,
                    meta,
                    &SyncStateWrite {
                        uri: "file:///r/a.md",
                        serializer: "document",
                        status,
                        last_synced_hash: Some(hash),
                        base_blob_hash: Some(hash),
                        parse_error: None,
                        quarantine_blob_hash: None,
                        document: None,
                    },
                )
            })
            .unwrap();
        };
        write("ok", "h1");
        write("ok", "h2");
        let row = db
            .read(|conn| get(conn, "file:///r/a.md"))
            .unwrap()
            .unwrap();
        assert_eq!(row.last_synced_hash.as_deref(), Some("h2"));
        let count: i64 = db
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM sync_state", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(count, 1);
    }

    /// Sync's own writes move the mark but are not a change for the watcher; anyone else's is.
    #[test]
    fn writes_since_counts_what_others_wrote_and_passes_sync_s_own() {
        let db = Db::open_in_memory().unwrap();
        let start = db.read(|c| super::latest_write(c)).unwrap();
        let write = |actor: &'static str| {
            db.write_txn(actor, move |c, m| {
                crate::ns::ensure(c, m, "a")?;
                crate::item::upsert(
                    c,
                    m,
                    &crate::item::NewItem {
                        uid: format!("u:{actor}:{}", m.txn_id),
                        kind: "note".into(),
                        content: None,
                        content_hash: None,
                        mime: None,
                    },
                )
                .map(|_| ())
            })
            .unwrap();
        };
        write(super::SYNC_ACTOR);
        let after_sync = db.read(move |c| super::writes_since(c, start)).unwrap();
        assert!(
            after_sync.latest > start && !after_sync.by_others,
            "{after_sync:?}"
        );
        write("cli");
        let after_cli = db
            .read(move |c| super::writes_since(c, after_sync.latest))
            .unwrap();
        assert!(
            after_cli.latest > after_sync.latest && after_cli.by_others,
            "{after_cli:?}"
        );
        let quiet = db
            .read(move |c| super::writes_since(c, after_cli.latest))
            .unwrap();
        assert_eq!(
            quiet,
            super::Writes {
                latest: after_cli.latest,
                by_others: false
            }
        );
    }

    /// Writing a row identical to the stored one writes nothing: no changelog row, `updated_at` kept.
    #[test]
    fn an_unchanged_row_is_not_rewritten() {
        let db = Db::open_in_memory().unwrap();
        let row = SyncStateWrite {
            uri: "file:///r/tasks.md",
            serializer: "tasks",
            status: "needs_attention",
            last_synced_hash: Some("h"),
            base_blob_hash: None,
            parse_error: Some("refused"),
            quarantine_blob_hash: None,
            document: None,
        };
        let entries = |db: &Db| {
            db.read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM changelog WHERE entity_type = 'sync_state'",
                    [],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap()
        };
        db.write_txn("t", move |c, m| upsert(c, m, &row)).unwrap();
        let first = entries(&db);
        let stamp = db
            .read(|c| get(c, "file:///r/tasks.md"))
            .unwrap()
            .unwrap()
            .updated_at;
        std::thread::sleep(std::time::Duration::from_millis(5));
        db.write_txn("t", move |c, m| upsert(c, m, &row)).unwrap();
        assert_eq!(entries(&db), first, "no second changelog row");
        assert_eq!(
            db.read(|c| get(c, "file:///r/tasks.md"))
                .unwrap()
                .unwrap()
                .updated_at,
            stamp
        );
        let changed = SyncStateWrite {
            parse_error: Some("refused again, differently"),
            ..row
        };
        db.write_txn("t", move |c, m| upsert(c, m, &changed))
            .unwrap();
        assert_eq!(entries(&db), first + 1, "a change is still written");
    }
}
