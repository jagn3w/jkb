//! End-to-end file-sync tests over a real migrated in-memory DB and a temp dir.
//!
//! Sync only touches items/placements/bindings; FTS follows via the `V002` triggers
//! and no vector index is involved, so these need neither the `sqlite-vec` extension
//! nor an embedder.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use jkb_core::plan;
use jkb_core::{binding, item, ns, Db};
use jkb_sync::{sync, sync_paths, Outcome};
use jkb_types::{ConflictPolicy, SyncMode};
use rusqlite::OptionalExtension;

/// A temporary directory at its canonical path. `jkb mount create` stores a mount's directory
/// canonical and sync refuses a path through a symlink (`jkb_core::nofollow`), so a test mounting a
/// raw temp path — `/var/folders/…` on macOS, where `/var` is a link — would be refused for a reason
/// real mounts never meet.
fn real_tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap()
}

/// Create a `file://` mount at `ns_path` backing `dir`. A mount outside `repos/` names no repo, so
/// its tasks would have no Open work › Inbox to fall back to: it is mapped to repo `t`'s Inbox
/// (`jkb ns step`), as a real one outside `repos/` must be before its tasks import.
#[allow(clippy::too_many_arguments)]
fn mount_dir(
    db: &Db,
    ns_path: &str,
    dir: &Path,
    mode: SyncMode,
    serializer: &str,
    include: Option<&str>,
    exclude: Option<&str>,
    policy: ConflictPolicy,
) {
    let backing = format!("file://{}", dir.to_string_lossy());
    let ns_path = ns_path.to_owned();
    let serializer = serializer.to_owned();
    let include = include.map(str::to_owned);
    let exclude = exclude.map(str::to_owned);
    db.write_txn("t", move |conn, meta| {
        let ns_id = ns::ensure(conn, meta, &ns_path)?;
        jkb_core::mount::create(
            conn,
            meta,
            ns_id,
            &backing,
            mode,
            &serializer,
            include.as_deref(),
            exclude.as_deref(),
            policy,
        )?;
        if jkb_core::mount::repo_of_namespace(&ns_path).is_none() {
            plan::triage_step(conn, meta, "t")?;
            plan::map_namespace(conn, meta, &ns_path, Some(&plan::triage_step_uid("t")))?;
        }
        Ok(())
    })
    .unwrap();
}

fn uri_for(path: &Path) -> String {
    format!("file://{}", path.to_string_lossy())
}

fn content_for(db: &Db, uri: &str) -> Option<String> {
    let uri = uri.to_owned();
    db.read(move |conn| match binding::item_for_uri(conn, &uri)? {
        Some(item) => item::get_content(conn, item),
        None => Ok(None),
    })
    .unwrap()
}

fn last_hash(db: &Db, uri: &str) -> Option<String> {
    let uri = uri.to_owned();
    db.read(move |conn| match binding::item_for_uri(conn, &uri)? {
        Some(item) => Ok(binding::get(conn, item)?.and_then(|b| b.last_synced_hash)),
        None => Ok(None),
    })
    .unwrap()
}

fn fts_hits(db: &Db, term: &str) -> i64 {
    let term = term.to_owned();
    db.read(move |conn| {
        Ok(conn.query_row(
            "SELECT count(*) FROM fts_items WHERE fts_items MATCH ?1",
            [term],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

/// Edit an item's content in the KB (as the CLI would), without marking it synced.
fn kb_edit(db: &Db, uri: &str, content: &str) {
    let uri = uri.to_owned();
    let content = content.to_owned();
    db.write_txn("cli", move |conn, meta| {
        let item = binding::item_for_uri(conn, &uri)?.expect("bound item");
        item::set_content(conn, meta, item, &content, None)
    })
    .unwrap();
}

#[test]
fn readme_imports_then_round_trips_both_ways() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "hello").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );

    // First sync imports the file as a new document item, FTS-searchable, bound.
    let report = sync(&db, "docs/repo").unwrap();
    assert_eq!(report.count(Outcome::Created), 1);
    assert_eq!(content_for(&db, &uri).as_deref(), Some("hello"));
    assert_eq!(fts_hits(&db, "hello"), 1);
    assert!(last_hash(&db, &uri).is_some());

    // Edit on disk → import updates the item.
    fs::write(&file, "hello world").unwrap();
    let report = sync(&db, "docs/repo").unwrap();
    assert_eq!(report.count(Outcome::Imported), 1);
    assert_eq!(content_for(&db, &uri).as_deref(), Some("hello world"));

    // A second sync with nothing changed is a no-op.
    let report = sync(&db, "docs/repo").unwrap();
    assert_eq!(report.count(Outcome::UpToDate), 1);

    // Edit in the KB → export rewrites the file.
    kb_edit(&db, &uri, "edited in kb");
    let report = sync(&db, "docs/repo").unwrap();
    assert_eq!(report.count(Outcome::Exported), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), "edited in kb");
    // And now it's settled.
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::UpToDate), 1);
}

#[test]
fn excluded_files_are_not_synced() {
    let dir = real_tempdir();
    fs::write(dir.path().join("keep.md"), "keep me").unwrap();
    fs::write(dir.path().join("secret.env"), "nope").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        None,
        Some("**/*.env"),
        ConflictPolicy::Manual,
    );

    let report = sync(&db, "docs/repo").unwrap();
    assert_eq!(report.count(Outcome::Created), 1);
    assert!(content_for(&db, &uri_for(&dir.path().join("keep.md"))).is_some());
    assert!(content_for(&db, &uri_for(&dir.path().join("secret.env"))).is_none());
}

#[test]
fn both_changed_conflict_is_reported_under_manual() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "base").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );
    sync(&db, "docs/repo").unwrap();

    // Both sides diverge from the last synced base.
    fs::write(&file, "disk change").unwrap();
    kb_edit(&db, &uri, "kb change");

    let report = sync(&db, "docs/repo").unwrap();
    assert_eq!(report.conflicts().len(), 1);
    // Neither side was modified.
    assert_eq!(fs::read_to_string(&file).unwrap(), "disk change");
    assert_eq!(content_for(&db, &uri).as_deref(), Some("kb change"));
}

#[test]
fn both_changed_disk_wins_imports_the_disk_copy() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "base").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::DiskWins,
    );
    sync(&db, "docs/repo").unwrap();

    fs::write(&file, "disk wins").unwrap();
    kb_edit(&db, &uri, "kb loses");

    let report = sync(&db, "docs/repo").unwrap();
    // A policy resolution is reported apart from an ordinary import: it threw the KB side
    // away, and that must never look like a routine sync.
    assert_eq!(report.count(Outcome::ResolvedFromDisk), 1);
    assert_eq!(report.resolved().len(), 1);
    assert_eq!(content_for(&db, &uri).as_deref(), Some("disk wins"));
}

#[test]
fn failed_import_does_not_corrupt_sync_state() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "valid text").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );
    sync(&db, "docs/repo").unwrap();
    let good_hash = last_hash(&db, &uri);
    assert!(good_hash.is_some());

    // Corrupt the file with invalid UTF-8: the document serializer's parse fails, so
    // the import transaction rolls back.
    //
    // The failure is REPORTED, not propagated. It used to come back as `Err` from `sync`, which
    // meant one unreadable file — a PNG dropped into a `document` mount — returned an error out
    // of the watcher thread for that mount, after which `watch_all` blocked joining the others
    // forever, launchd never restarted the still-live process, and the mount silently stopped
    // syncing for good.
    fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
    let report = sync(&db, "docs/repo").expect("one bad file must not end the run");
    assert_eq!(report.count(Outcome::Failed), 1);
    assert!(
        report.failed()[0].1.contains("UTF-8"),
        "the reason must survive to the report: {:?}",
        report.failed()
    );

    // The item content and last_synced_hash still reflect the previous good sync.
    assert_eq!(content_for(&db, &uri).as_deref(), Some("valid text"));
    assert_eq!(last_hash(&db, &uri), good_hash);
}

#[test]
fn unknown_serializer_is_rejected() {
    let dir = real_tempdir();
    fs::write(dir.path().join("a.md"), "x").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "spec", // not available in this build (the v2 spec serializer is future work)
        None,
        None,
        ConflictPolicy::Manual,
    );

    let err = sync(&db, "docs/repo").unwrap_err().to_string();
    assert!(err.contains("unknown serializer"));
}

#[test]
fn sync_paths_reconciles_only_the_named_files() {
    let dir = real_tempdir();
    let a = dir.path().join("a.md");
    let b = dir.path().join("b.md");
    fs::write(&a, "a1").unwrap();
    fs::write(&b, "b1").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );
    // Initial full sync imports both.
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Created), 2);

    // Change both on disk, but reconcile only `a` (as a watch event would).
    fs::write(&a, "a2").unwrap();
    fs::write(&b, "b2").unwrap();
    let report = sync_paths(&db, "docs/repo", std::slice::from_ref(&a)).unwrap();
    assert_eq!(report.count(Outcome::Imported), 1);
    assert_eq!(content_for(&db, &uri_for(&a)).as_deref(), Some("a2"));
    // `b` was not in the path list, so it is untouched (still the old content).
    assert_eq!(content_for(&db, &uri_for(&b)).as_deref(), Some("b1"));
}

#[test]
fn sync_paths_drops_paths_outside_scope() {
    let dir = real_tempdir();
    let keep = dir.path().join("keep.md");
    fs::write(&keep, "keep").unwrap();
    fs::write(dir.path().join("skip.env"), "skip").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );

    // An excluded-by-glob file and a file outside the mount are both ignored; only the
    // in-scope path is reconciled.
    let outside = std::env::temp_dir().join("definitely-not-in-mount.md");
    let report = sync_paths(
        &db,
        "docs/repo",
        &[keep.clone(), dir.path().join("skip.env"), outside],
    )
    .unwrap();
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.count(Outcome::Created), 1);
    assert!(content_for(&db, &uri_for(&keep)).is_some());
}

/// A watch event can name a directory whose name the globs accept (`notes.md/`). The full
/// sync's `discover` keeps only files, so `sync_paths` must too: reconciling the directory
/// would try to read it as a file.
#[test]
fn sync_paths_ignores_directories_the_globs_accept() {
    let dir = real_tempdir();
    let folder = dir.path().join("notes.md");
    fs::create_dir(&folder).unwrap();
    let file = dir.path().join("a.md");
    fs::write(&file, "a").unwrap();
    let gone = dir.path().join("gone.md");

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );
    assert_eq!(sync(&db, "docs/repo").unwrap().results.len(), 1);

    let report = sync_paths(&db, "docs/repo", &[folder.clone(), file, gone.clone()]).unwrap();
    let paths: Vec<_> = report.results.iter().map(|r| r.path.clone()).collect();
    assert!(
        !paths.contains(&folder),
        "a directory is not reconciled: {paths:?}"
    );
    // A path that no longer exists still reaches the reconcile (a deletion is an event too).
    assert!(paths.contains(&gone), "{paths:?}");
    assert_eq!(report.count(Outcome::Failed), 0, "{:?}", report.results);
}

/// A directory row journalled before `sync_paths` skipped directories (a `mkdir` under a watched
/// mount, refused as `Is a directory`) is cleared by the next full sync, since no reconcile will
/// ever revisit it.
#[test]
fn a_full_sync_settles_a_flag_journalled_for_a_directory() {
    let dir = real_tempdir();
    let folder = dir.path().join("notes.md");
    fs::create_dir(&folder).unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        None,
        None,
        ConflictPolicy::Manual,
    );
    let uri = uri_for(&folder);
    let seeded = uri.clone();
    db.write_txn("sync", move |conn, meta| {
        jkb_core::sync_state::upsert(
            conn,
            meta,
            &jkb_core::sync_state::SyncStateWrite {
                uri: &seeded,
                serializer: "document",
                status: "needs_attention",
                last_synced_hash: None,
                base_blob_hash: None,
                parse_error: Some("could not archive: Is a directory (os error 21)"),
                quarantine_blob_hash: None,
                document: None,
            },
        )
    })
    .unwrap();
    assert_eq!(journal(&db, &uri).unwrap().0, "needs_attention");

    sync(&db, "docs/repo").unwrap();
    assert_eq!(
        journal(&db, &uri).unwrap().0,
        "ok",
        "the directory's flag is settled"
    );
    assert!(db
        .read(|c| jkb_core::sync_state::needs_attention(c))
        .unwrap()
        .is_empty());
}

#[test]
fn watch_runs_an_initial_reconcile_then_stops() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "watch me").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );

    // Ask it to stop right away; `watch` still performs its initial reconcile before
    // the (idle) event loop notices the stop flag.
    let stop = Arc::new(AtomicBool::new(true));
    jkb_sync::watch(&db, "docs/repo", Duration::from_millis(20), &stop).unwrap();

    assert_eq!(
        content_for(&db, &uri_for(&file)).as_deref(),
        Some("watch me")
    );
}

/// A pass that fails outright — not one bad file, but `sync` itself returning `Err`, here for an
/// unknown serializer — is reported and owed a retry; it does not end the watcher. It used to
/// propagate with `?`, which exited that mount's thread for good while `watch_all` sat joining the
/// others, so the service looked healthy and the mount never synced again.
///
/// `stop` is preset, so `watch` runs exactly its initial pass and then returns: the result is the
/// loop's own verdict on that pass, with no timing involved.
#[test]
fn watch_survives_a_pass_that_fails_outright() {
    let dir = real_tempdir();
    fs::write(dir.path().join("a.md"), "x").unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/broken",
        dir.path(),
        SyncMode::Bidirectional,
        "spec",
        None,
        None,
        ConflictPolicy::Manual,
    );
    assert!(
        sync(&db, "docs/broken").is_err(),
        "precondition: this mount's pass must fail outright, or the test proves nothing"
    );

    let stop = Arc::new(AtomicBool::new(true));
    jkb_sync::watch(&db, "docs/broken", Duration::from_millis(20), &stop)
        .expect("a failed reconcile pass must not end the watcher");
}

/// `watch_all`'s own result does not carry one watcher's failure, and a healthy mount beside a
/// mount whose every pass fails outright still gets its initial reconcile.
///
/// This does **not** guard against a watcher thread dying on a failed pass: with `stop` preset,
/// `Watchers::shutdown` only reports a watcher's `Err`, so this passes even when `watch` propagates
/// the pass error again. That defect is pinned by `watch_survives_a_pass_that_fails_outright`
/// (the loop survives) and the `Watchers` unit tests in `watch.rs`, e.g.
/// `a_watcher_that_exited_is_re_armed_after_a_backoff` (an exited watcher is reported and re-armed).
#[test]
fn watch_all_keeps_syncing_beside_a_mount_whose_pass_fails() {
    let db = Db::open_in_memory().unwrap();
    let broken = real_tempdir();
    let good = real_tempdir();
    fs::write(broken.path().join("a.md"), "x").unwrap();
    fs::write(good.path().join("b.md"), "beta").unwrap();
    for (path, dir, serializer) in [
        ("docs/broken", broken.path(), "spec"),
        ("docs/good", good.path(), "document"),
    ] {
        mount_dir(
            &db,
            path,
            dir,
            SyncMode::Bidirectional,
            serializer,
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        );
    }
    assert!(sync(&db, "docs/broken").is_err(), "precondition");

    let stop = Arc::new(AtomicBool::new(true));
    jkb_sync::watch_all(&db, Duration::from_millis(20), &stop)
        .expect("one mount's failed pass must not fail the others");
    assert_eq!(
        content_for(&db, &uri_for(&good.path().join("b.md"))).as_deref(),
        Some("beta")
    );
}

#[test]
fn watch_all_reconciles_every_mount_then_stops() {
    let db = Db::open_in_memory().unwrap();
    let repo_a = real_tempdir();
    let repo_b = real_tempdir();
    fs::write(repo_a.path().join("a.md"), "alpha").unwrap();
    fs::write(repo_b.path().join("b.md"), "beta").unwrap();

    for (path, dir) in [("docs/a", repo_a.path()), ("docs/b", repo_b.path())] {
        mount_dir(
            &db,
            path,
            dir,
            SyncMode::Bidirectional,
            "document",
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        );
    }

    // Pre-set the shared stop flag: every per-mount watcher still runs its initial
    // reconcile before noticing it, so both files import.
    let stop = Arc::new(AtomicBool::new(true));
    jkb_sync::watch_all(&db, Duration::from_millis(20), &stop).unwrap();

    assert_eq!(
        content_for(&db, &uri_for(&repo_a.path().join("a.md"))).as_deref(),
        Some("alpha")
    );
    assert_eq!(
        content_for(&db, &uri_for(&repo_b.path().join("b.md"))).as_deref(),
        Some("beta")
    );
}

/// `watch_all` watches a mount created after it started. It read the mount list once, so a mount
/// created while the service ran was never watched until the service restarted.
#[test]
fn watch_all_watches_a_mount_created_after_it_started() {
    let db = Db::open_in_memory().unwrap();
    let early = real_tempdir();
    let late = real_tempdir();
    let early_file = early.path().join("early.md");
    let late_file = late.path().join("late.md");
    fs::write(&early_file, "early").unwrap();
    fs::write(&late_file, "late").unwrap();
    let mount = |ns: &str, dir: &Path| {
        mount_dir(
            &db,
            ns,
            dir,
            SyncMode::Bidirectional,
            "document",
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        );
    };
    mount("docs/early", early.path());

    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let db = db.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || jkb_sync::watch_all(&db, Duration::from_millis(20), &stop))
    };
    let wait_for = |file: &Path, what: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while content_for(&db, &uri_for(file)).is_none() {
            assert!(
                !watcher.is_finished() && std::time::Instant::now() < deadline,
                "{what}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // The early mount's initial reconcile proves `watch_all` has read the mount list, so the
    // next mount is created strictly after it.
    wait_for(
        &early_file,
        "the mount present at startup was never watched",
    );

    mount("docs/late", late.path());
    wait_for(
        &late_file,
        "the mount created after `watch_all` started was never watched",
    );

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    watcher.join().unwrap().unwrap();
}

/// The `(status, base_blob_hash)` of a file's `_sys/sync` journal row.
fn journal(db: &Db, uri: &str) -> Option<(String, Option<String>)> {
    let uri = uri.to_owned();
    db.read(move |conn| {
        Ok(conn
            .query_row(
                "SELECT status, base_blob_hash FROM sync_state WHERE uri = ?1",
                [uri],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?)
    })
    .unwrap()
}

/// The count of `kind='document'` items in the KB.
fn document_count(db: &Db) -> i64 {
    db.read(|conn| {
        Ok(conn.query_row(
            "SELECT count(*) FROM items WHERE kind = 'document'",
            [],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

/// A bidirectional `document` mount at `docs/repo` over `dir`, with the given policy.
fn mount_docs(db: &Db, dir: &Path, policy: ConflictPolicy) {
    mount_dir(
        db,
        "docs/repo",
        dir,
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        policy,
    );
}

/// Strip the primary placement of the item bound to `uri` — exactly what `jkb undo` after a
/// re-home leaves behind — returning `(item, namespace, position)` so a test can put it back.
fn drop_primary_placement(db: &Db, uri: &str) -> (i64, i64, i64) {
    let uri = uri.to_owned();
    db.write_txn("t", move |conn, _| {
        let row = conn.query_row(
            "SELECT p.item_id, p.namespace_id, p.position FROM placements p
               JOIN bindings b ON b.item_id = p.item_id
              WHERE b.uri = ?1 AND p.role = 'primary'",
            [&uri],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        conn.execute(
            "DELETE FROM placements WHERE item_id = ?1 AND role = 'primary'",
            [row.0],
        )?;
        Ok(row)
    })
    .unwrap()
}

// ---------------------------------------------------------------------------
// The retired `tasks` serializer
// ---------------------------------------------------------------------------

/// The number of rows in the changelog.
fn changes(db: &Db) -> i64 {
    db.read(|c| Ok(c.query_row("SELECT count(*) FROM changelog", [], |r| r.get(0))?))
        .unwrap()
}

/// A mount naming the retired serializer is refused before anything is read: its file keeps its
/// bytes and its mtime, and nothing in the database changes — not a journal row, not a changelog
/// entry — until `jkb doctor --fix` unbinds it.
#[test]
fn syncing_a_retired_mount_reads_and_writes_nothing() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, "## Plan\n- [ ] ship it ^ship\n").unwrap();
    let mtime = fs::metadata(&file).unwrap().modified().unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/plan",
        dir.path(),
        SyncMode::Bidirectional,
        "tasks",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );
    let logged = changes(&db);

    let err = sync(&db, "docs/plan").unwrap_err();
    assert!(
        matches!(err, jkb_sync::Error::Retired { ref mount, ref serializer }
            if mount == "docs/plan" && serializer == "tasks"),
        "{err:?}"
    );
    let text = err.to_string();
    assert!(text.contains("retired 2026-12-24"), "{text}");
    assert!(text.contains("nothing was read or written"), "{text}");
    assert!(text.contains("jkb doctor --fix"), "{text}");
    for refused in [
        sync_paths(&db, "docs/plan", std::slice::from_ref(&file)).unwrap_err(),
        jkb_sync::backing_dir(&db, "docs/plan").unwrap_err(),
        jkb_sync::sync_kb_changes(
            &db,
            "docs/plan",
            &mut jkb_sync::FlaggedJudgements::default(),
        )
        .unwrap_err(),
    ] {
        assert!(
            matches!(refused, jkb_sync::Error::Retired { .. }),
            "{refused:?}"
        );
    }

    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "## Plan\n- [ ] ship it ^ship\n"
    );
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), mtime);
    assert_eq!(changes(&db), logged, "nothing was written to the database");
    assert!(journal(&db, &uri_for(&file)).is_none());
    assert_eq!(
        jkb_sync::sync_targets(&db).unwrap(),
        jkb_sync::SyncTargets {
            live: Vec::new(),
            retired: vec!["docs/plan".to_owned()],
        }
    );
}

/// The all-mounts watcher arms only the live mounts: a document mount beside a retired one is
/// watched and synced, and the retired mount's file is never read or written.
#[test]
fn watch_all_skips_retired_mounts_and_keeps_watching_documents() {
    let db = Db::open_in_memory().unwrap();
    let retired = real_tempdir();
    let docs = real_tempdir();
    let tasks = retired.path().join("tasks.md");
    fs::write(&tasks, "- [ ] old ^old\n").unwrap();
    let mtime = fs::metadata(&tasks).unwrap().modified().unwrap();
    let note = docs.path().join("note.md");
    fs::write(&note, "first").unwrap();
    for (path, dir, serializer) in [
        ("docs/plan", retired.path(), "tasks"),
        ("docs/notes", docs.path(), "document"),
    ] {
        mount_dir(
            &db,
            path,
            dir,
            SyncMode::Bidirectional,
            serializer,
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        );
    }

    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let db = db.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || jkb_sync::watch_all(&db, Duration::from_millis(20), &stop))
    };
    let wait_for = |want: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while content_for(&db, &uri_for(&note)).as_deref() != Some(want) {
            assert!(
                !watcher.is_finished() && std::time::Instant::now() < deadline,
                "the document mount was not watched (waiting for {want:?})"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for("first");
    fs::write(&note, "second").unwrap();
    wait_for("second");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    watcher.join().unwrap().unwrap();

    assert_eq!(fs::read_to_string(&tasks).unwrap(), "- [ ] old ^old\n");
    assert_eq!(fs::metadata(&tasks).unwrap().modified().unwrap(), mtime);
    assert!(journal(&db, &uri_for(&tasks)).is_none(), "never reconciled");
    let tasks_imported = db
        .read(|c| {
            Ok(
                c.query_row("SELECT count(*) FROM items WHERE kind = 'task'", [], |r| {
                    r.get::<_, i64>(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(tasks_imported, 0);
}

// ---------------------------------------------------------------------------
// The guards, on the `document` serializer
// ---------------------------------------------------------------------------

/// `jkb undo` after a sync rewinds the journal's hashes with the item: restoring one without the
/// other would undo a sync into a KB that disagrees with its own base — the state every export
/// bug in this subsystem grew out of.
#[test]
fn undoing_a_sync_rewinds_the_journal_with_the_item() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "one").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/repo").unwrap();
    let v1 = journal(&db, &uri);

    fs::write(&file, "two").unwrap();
    sync(&db, "docs/repo").unwrap();
    assert_ne!(journal(&db, &uri), v1, "the journal moved on");

    db.write_txn("t", jkb_core::undo::undo_last).unwrap();
    assert_eq!(
        journal(&db, &uri),
        v1,
        "the journal rewound with the import"
    );
    assert_eq!(content_for(&db, &uri).as_deref(), Some("one"));
}

/// `kb_wins` on an import-only mount cannot write the file, so the conflict resolves nothing:
/// it must report the export's `Skipped`, not a `ResolvedFromKb` claiming the disk's edits
/// were overwritten when the file was never touched.
#[test]
fn kb_wins_on_an_import_only_mount_reports_skipped_not_a_resolution() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "shared").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Import,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::KbWins,
    );
    sync(&db, "docs/repo").unwrap();

    // Both sides edit the document.
    fs::write(&file, "edited on disk").unwrap();
    kb_edit(&db, &uri, "edited in the kb");

    let report = sync(&db, "docs/repo").unwrap();
    assert_eq!(report.count(Outcome::Skipped), 1, "{:?}", report.results);
    assert_eq!(report.count(Outcome::ResolvedFromKb), 0);
    assert!(report.resolved().is_empty(), "nothing was resolved");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "edited on disk",
        "an import-only mount never writes the file"
    );
}

/// Editing a refused file does not destroy what the refusal protected.
///
/// The refusal names a database remedy, but a user may edit the file instead. That edit makes both
/// sides differ, which routes the file into the both-changed arm: it must not import over the item
/// whose un-exported text the refusal was keeping, nor write over the user's edit.
#[test]
fn editing_a_refused_file_does_not_lose_either_side() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "on disk\n").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/repo").unwrap();
    kb_edit(&db, &uri, "the KB's newer text\n");
    drop_primary_placement(&db, &uri);
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Refused), 1);

    fs::write(&file, "on disk, edited by hand\n").unwrap();
    let report = sync(&db, "docs/repo").unwrap();
    assert!(report.failed().is_empty(), "{:?}", report.failed());
    assert_eq!(
        content_for(&db, &uri).as_deref(),
        Some("the KB's newer text\n"),
        "the un-exported KB edit was overwritten from disk"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "on disk, edited by hand\n",
        "the hand edit was overwritten"
    );
}

/// Whatever a sync overwrites is recoverable from the blob archive (design D25).
///
/// Asserted on a policy resolution, which overwrites bytes the base never held. The archive
/// happens once per reconcile, in its own committed transaction, before anything can write.
#[test]
fn what_a_sync_overwrites_is_recoverable_from_the_archive() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "first").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::KbWins);
    sync(&db, "docs/repo").unwrap();

    // Both sides change, so the reconcile rewrites the file.
    let doomed = "first, and prose the user typed";
    fs::write(&file, doomed).unwrap();
    kb_edit(&db, &uri, "first, as the KB has it");
    assert_eq!(
        sync(&db, "docs/repo")
            .unwrap()
            .count(Outcome::ResolvedFromKb),
        1
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "first, as the KB has it"
    );

    // Whatever happened to the file, the bytes that were on disk beforehand are in the archive.
    let hash = jkb_core::blob::hash_bytes(doomed.as_bytes());
    let recovered = db
        .read(move |conn| jkb_core::blob::load(conn, &hash))
        .unwrap();
    assert_eq!(
        recovered.as_deref(),
        Some(doomed.as_bytes()),
        "the pre-sync bytes must be recoverable — `jkb blob ls --contains` is the whole story"
    );
}

/// A file whose bytes cannot be archived is left alone, not overwritten (design D25).
///
/// The regression this keeps taking is `let _ = archive_current_bytes(...)`, which silently
/// downgrades the "every overwrite is recoverable" guarantee to best-effort exactly when the
/// database is contended. Forced here by making the file unreadable, which is the same class as a
/// failed archive write: bytes we cannot copy must not be destroyed.
#[cfg(unix)]
#[test]
fn a_file_whose_bytes_cannot_be_archived_is_not_overwritten() {
    use std::os::unix::fs::PermissionsExt;

    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "ship it").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::KbWins);
    sync(&db, "docs/repo").unwrap();

    // A KB-side change, so the next reconcile wants to write the file…
    kb_edit(&db, &uri, "shipped");
    // …and the bytes become unreadable, so they cannot be archived first.
    fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();

    let report = sync(&db, "docs/repo").unwrap();
    fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();

    assert_eq!(
        report.count(Outcome::Failed),
        1,
        "an unarchivable file must be reported as failed, not silently written"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "ship it",
        "the file must be untouched when its bytes could not be archived"
    );
    let flagged = db
        .read(|c| jkb_core::sync_state::needs_attention(c))
        .unwrap();
    assert!(
        flagged.iter().any(|s| s
            .parse_error
            .as_deref()
            .is_some_and(|e| e.contains("archive"))),
        "and the journal must say why: {flagged:?}"
    );
}

/// An export-only mount meeting a file that ALREADY EXISTS on disk, with no journal row yet.
///
/// This is the first sight of a file the mount will never import, so the KB is authoritative and
/// the correct answer is to export over it. The engine routed this through the same helper as the
/// genuinely-absent-file case, which told the write seam to expect no file at all — so the seam
/// refused, reporting "changed on disk while it was being synced" about a file that had not
/// changed at all. An export-only mount could therefore never write its first file, and said
/// something false about why.
#[test]
fn an_export_only_mount_overwrites_a_file_it_has_never_imported() {
    let dir = real_tempdir();
    let file = dir.path().join("note.md");
    fs::write(&file, "stale bytes on disk").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/out",
        dir.path(),
        SyncMode::Export,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );

    // A KB item bound to that path, created without ever importing the file.
    let bound_uri = uri.clone();
    db.write_txn("t", move |conn, meta| {
        let ns_id = ns::ensure(conn, meta, "docs/out")?;
        let id = item::upsert(
            conn,
            meta,
            &jkb_core::item::NewItem {
                uid: "doc:note".to_owned(),
                kind: "document".to_owned(),
                content: Some("authored in the kb".to_owned()),
                content_hash: None,
                mime: None,
            },
        )?;
        jkb_core::placement::place(conn, meta, id, ns_id, jkb_types::PlacementRole::Primary, 0)?;
        binding::set(
            conn,
            meta,
            id,
            &bound_uri,
            Some(SyncMode::Export),
            Some("document"),
        )?;
        Ok(())
    })
    .unwrap();

    let report = sync(&db, "docs/out").unwrap();
    assert!(
        report.failed().is_empty(),
        "an export-only mount refused its first export: {:?}",
        report.failed()
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "authored in the kb",
        "the KB side must overwrite a file this mount never imports"
    );
    // The disk side is never read back into the KB on an export-only mount.
    assert_eq!(
        content_for(&db, &uri).as_deref(),
        Some("authored in the kb")
    );
}

/// Undo, then sync, must never strip the file. This is the harm assertion: bytes on disk, not a
/// journal field.
///
/// `jkb undo` of a sync removes the item. If the journal keeps describing it, the next reconcile
/// finds the disk unchanged against that base and the KB now empty, takes the export arm, and
/// writes an empty render over the file. Undo is supposed to give work back.
#[test]
fn undoing_a_sync_then_re_syncing_does_not_strip_the_file() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, DOC).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Created), 1);
    assert_eq!(
        document_count(&db),
        1,
        "setup: the document should have imported"
    );

    // Undo the sync the way a user reaching for `jkb undo` would: once. Not more — a second would
    // start unwinding the mount and the test would be measuring something else.
    db.write_txn("cli", jkb_core::undo::undo_last)
        .expect("undo should succeed");

    // Whatever the undo did to the KB, the next reconcile must not damage the file.
    let report = sync(&db, "docs/repo").unwrap();
    assert!(
        report.failed().is_empty(),
        "the reconcile after undo failed: {:?}",
        report.failed()
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        DOC,
        "syncing after an undo stripped the file"
    );
}

// ---------------------------------------------------------------------------------------------
// The mount-mode matrix.
//
// Two consecutive review passes found the same shape of must-fix — "this arm behaves differently
// on an export-only mount and nothing tested that axis" — at two different arms. Every reconcile
// arm branches on `ctx.imports()` or `ctx.exports()` somewhere below it, so the export-only and
// import-only halves of each arm are exercised here by rule rather than by a handful of cases.
//
// The invariant asserted in every cell is the one D45 is about: **a sync must not delete the
// text the KB or the disk holds for a file.** Not an outcome — outcomes legitimately differ per
// mode, and pinning them would make this a change-detector.
// ---------------------------------------------------------------------------------------------

/// The document every cell starts from.
const DOC: &str = "line one\nline two\n";

/// What has happened to the file and the KB by the time the sync under test runs.
#[derive(Clone, Copy, Debug)]
enum Stage {
    /// No journal row: this mount has never seen the file.
    FirstSight,
    /// Imported once and untouched since.
    Settled,
    /// Only the file moved.
    DiskChanged,
    /// Only the KB moved.
    KbChanged,
    /// Both moved.
    BothChanged,
    /// `jkb undo` of the import: the item and its binding are gone, the file is not.
    PostUndo,
    /// The file's item is deleted with the journal row **intact** — `jkb item rm`, a half-applied
    /// migration, an emptied binding table. The state `wholesale_loss` was written for.
    KbEmptied,
    /// `KbEmptied`, and the file moved too. The emptiness check sits *above* the direction
    /// dispatch, so covering only one of the two leaves half the routes it pre-empts untested.
    KbEmptiedAndDiskChanged,
}

/// The lines `DOC` holds — the text the KB is holding on the file's behalf.
const MATRIX_LINES: [&str; 2] = ["line one", "line two"];

/// Drive one cell and return what the file looked like before and after the sync under test, and
/// how many documents the KB holds afterwards.
fn matrix_case(mode: SyncMode, stage: Stage) -> (jkb_sync::SyncReport, String, String, i64) {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, DOC).unwrap();
    let uri = uri_for(&file);
    let mount_mode = |db: &Db, mode| {
        mount_dir(
            db,
            "docs/repo",
            dir.path(),
            mode,
            "document",
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        );
    };

    let db = Db::open_in_memory().unwrap();
    // Every stage but `FirstSight` needs the file already imported, which an export-only mount
    // cannot do — so the setup import always runs bidirectional and the mode under test is
    // applied afterwards. That is also how a real export-only mount comes to hold anything.
    mount_mode(&db, SyncMode::Bidirectional);
    if !matches!(stage, Stage::FirstSight) {
        assert_eq!(
            sync(&db, "docs/repo").unwrap().count(Outcome::Created),
            1,
            "setup: the import that seeds every non-first-sight stage"
        );
    }
    let empty_the_kb = |db: &Db| {
        let bare = uri.clone();
        db.write_txn("cli", move |conn, meta| {
            if let Some(id) = binding::item_for_uri(conn, &bare)? {
                item::remove(conn, meta, id, true)?;
            }
            Ok(())
        })
        .unwrap();
    };
    // Before the mode is applied, because `mount_dir` is itself a write transaction: undoing
    // after it unwinds the mount re-creation instead of the sync, and the cell then quietly
    // measures nothing.
    if matches!(stage, Stage::KbEmptiedAndDiskChanged) {
        empty_the_kb(&db);
    }
    if matches!(stage, Stage::PostUndo) {
        db.write_txn("cli", jkb_core::undo::undo_last)
            .expect("undo should succeed");
        assert_eq!(
            document_count(&db),
            0,
            "setup: the undo should have removed the imported document"
        );
    }
    mount_mode(&db, mode);

    let disk_edit = |file: &Path| {
        let edited = format!("{}added by hand\n", fs::read_to_string(file).unwrap());
        fs::write(file, edited).unwrap();
    };
    let kb_change = |db: &Db| kb_edit(db, &uri, &format!("{DOC}added in the kb\n"));
    match stage {
        Stage::FirstSight | Stage::Settled | Stage::PostUndo => {}
        Stage::KbEmptied => {
            empty_the_kb(&db);
            assert_eq!(
                document_count(&db),
                0,
                "setup: the KB should hold nothing now"
            );
        }
        Stage::DiskChanged | Stage::KbEmptiedAndDiskChanged => disk_edit(&file),
        Stage::KbChanged => kb_change(&db),
        Stage::BothChanged => {
            disk_edit(&file);
            kb_change(&db);
        }
    }

    let before = fs::read_to_string(&file).unwrap();
    let report = sync(&db, "docs/repo").unwrap();
    let after = fs::read_to_string(&file).unwrap();
    (report, before, after, document_count(&db))
}

/// Every (mode, stage) cell, asserted on **both** sides.
///
/// The file must keep every line the KB was holding for it — and, on a mount that can import, the
/// KB must not be left empty for a file that still has text. A refusal protects the file perfectly
/// while leaving the KB permanently empty, which reads as a pass on the first half alone.
#[test]
fn no_mount_mode_and_stage_loses_a_documents_text() {
    for mode in [SyncMode::Import, SyncMode::Export, SyncMode::Bidirectional] {
        for stage in [
            Stage::FirstSight,
            Stage::Settled,
            Stage::DiskChanged,
            Stage::KbChanged,
            Stage::BothChanged,
            Stage::PostUndo,
            Stage::KbEmptied,
            Stage::KbEmptiedAndDiskChanged,
        ] {
            let (report, before, after, documents) = matrix_case(mode, stage);
            assert!(
                report.failed().is_empty(),
                "{mode:?}/{stage:?}: the reconcile errored: {:?}",
                report.failed()
            );
            for line in MATRIX_LINES {
                assert!(
                    before.contains(line),
                    "{mode:?}/{stage:?}: setup lost {line} before the sync ran:\n{before}"
                );
                assert!(
                    after.contains(line),
                    "{mode:?}/{stage:?}: the sync deleted {line} from the file.\n\
                     before:\n{before}\nafter:\n{after}\nrefused: {:?}",
                    report.refused()
                );
            }
            // The KB side. An export-only mount is exempt by definition: it has no way to read
            // the file back, so an emptied KB stays empty and the guard's job is only to stop
            // that emptiness reaching the file.
            if matches!(mode, SyncMode::Import | SyncMode::Bidirectional) {
                assert!(
                    documents > 0,
                    "{mode:?}/{stage:?}: a mount that can import left the KB with no document \
                     for a file that has text, so nothing can heal it. refused: {:?}",
                    report.refused()
                );
            }
        }
    }
}

/// The post-undo cell, stated as its own harm rather than as one row of the table.
///
/// `jkb undo` of a sync deletes the item **and its binding** together, so every guard that walks
/// bindings to decide whether an export is safe reports "nothing would be dropped" — there is
/// nothing left to walk. On an export-only mount the reconcile then takes the export arm with an
/// empty render and strips the file. This is the shape D45 names: an unverified KB render reaching
/// `write_file`. It must be refused, not written.
#[test]
fn an_export_only_mount_refuses_to_export_an_emptied_kb_over_a_populated_file() {
    let (report, before, after, _) = matrix_case(SyncMode::Export, Stage::PostUndo);
    assert_eq!(
        after, before,
        "the export wrote over a file whose items the KB had lost"
    );
    let refused = report.refused();
    assert_eq!(
        refused.len(),
        1,
        "the export was not refused, so nothing told the user why the file stopped syncing: \
         {report:?}"
    );
    assert!(
        refused[0].1.contains("the KB side of it has none"),
        "the refusal did not name the wholesale loss: {}",
        refused[0].1
    );
}

/// The wholesale-loss rule is not a `tasks`-serializer rule, and its two halves differ by mount
/// mode. A `document` mount is one item per file, so losing that item is the same total loss.
///
/// Worth its own case because every other test of this rule uses `tasks`, and "the check only ever
/// ran on one serializer" is the shape of gap this pass exists to close.
#[test]
fn a_document_mount_recovers_an_emptied_kb_and_refuses_when_it_cannot() {
    for mode in [SyncMode::Bidirectional, SyncMode::Export] {
        let dir = real_tempdir();
        let file = dir.path().join("README.md");
        fs::write(&file, "the good copy\n").unwrap();
        let uri = uri_for(&file);

        let db = Db::open_in_memory().unwrap();
        let mount = |m| {
            mount_dir(
                &db,
                "docs/repo",
                dir.path(),
                m,
                "document",
                Some("**/*.md"),
                None,
                ConflictPolicy::Manual,
            );
        };
        // Imported bidirectionally first: an export-only mount cannot seed itself.
        mount(SyncMode::Bidirectional);
        assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Created), 1);

        // Delete the item the file is bound to — what `jkb item rm` leaves behind.
        let target = uri.clone();
        db.write_txn("cli", move |conn, meta| {
            let id = binding::item_for_uri(conn, &target)?.expect("bound item");
            item::remove(conn, meta, id, true).map(|_| ())
        })
        .unwrap();
        mount(mode);

        let report = sync(&db, "docs/repo").unwrap();
        assert!(
            report.failed().is_empty(),
            "{mode:?}: {:?}",
            report.failed()
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "the good copy\n",
            "{mode:?}: the export blanked a document whose KB item had been deleted"
        );

        match mode {
            // It can read the file back, so it does — a refusal here would protect the file and
            // leave the KB empty with no way out.
            SyncMode::Bidirectional => assert_eq!(
                content_for(&db, &uri).as_deref(),
                Some("the good copy\n"),
                "a mount that can import left the KB empty instead of re-reading the file"
            ),
            // It cannot, so it must refuse and say so.
            SyncMode::Export => assert_eq!(
                report.refused().len(),
                1,
                "nothing told the user why the file stopped syncing: {report:?}"
            ),
            SyncMode::Import => unreachable!(),
        }
    }
}

/// Wholesale loss overrides `conflict_policy`, including an explicit `kb_wins`, and that is a
/// decision rather than an oversight — so it is pinned here.
///
/// `kb_wins` means "when both sides have edits, prefer the KB's". A KB holding *no item at all*
/// for the file is not an edit anyone made — that premise is the whole basis of the rule — so
/// there is no KB side to prefer, and the file's text is recovered.
#[test]
fn wholesale_loss_recovers_even_under_kb_wins() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, DOC).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::KbWins);
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Created), 1);

    let bare = uri.clone();
    db.write_txn("cli", move |conn, meta| {
        let id = binding::item_for_uri(conn, &bare)?.expect("bound item");
        item::remove(conn, meta, id, true).map(|_| ())
    })
    .unwrap();
    assert_eq!(document_count(&db), 0, "setup: the KB now holds nothing");

    // The disk must move too, or the reconcile takes the export arm and `conflict_policy` is never
    // read at all.
    let edited = format!("{DOC}added on disk\n");
    fs::write(&file, &edited).unwrap();

    let report = sync(&db, "docs/repo").unwrap();
    assert!(report.failed().is_empty(), "{:?}", report.failed());
    assert_eq!(
        content_for(&db, &uri).as_deref(),
        Some(edited.as_str()),
        "kb_wins was honoured over an empty KB, so the file's text was not recovered"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        edited,
        "the file lost its text"
    );
}

/// An empty rendered document is not proof of an empty store, and the two want opposite handling.
///
/// `assemble_kb_doc` also omits an item that is still bound and has merely lost its primary
/// placement — what `jkb undo` after a re-home leaves, which is D45's own motivating verb. A
/// `document` mount is one item per file, so a single dropped placement makes the render empty and
/// indistinguishable from "the KB lost everything". Treated as wholesale loss the file is imported
/// over the surviving item, and `update_item` overwrites its content, status and priority from
/// disk — destroying un-exported KB edits, where the previous behaviour wrote nothing at all.
///
/// The refusal must survive on **every** mount mode, because the remedy is KB-side
/// (`jkb task place <uid> <ns> --home`) and works regardless of direction.
#[test]
fn a_bound_item_that_lost_its_placement_is_refused_not_re_imported() {
    for mode in [SyncMode::Bidirectional, SyncMode::Import, SyncMode::Export] {
        let dir = real_tempdir();
        let file = dir.path().join("README.md");
        fs::write(&file, "on disk\n").unwrap();
        let uri = uri_for(&file);

        let db = Db::open_in_memory().unwrap();
        let mount = |m| {
            mount_dir(
                &db,
                "docs/repo",
                dir.path(),
                m,
                "document",
                Some("**/*.md"),
                None,
                ConflictPolicy::Manual,
            );
        };
        mount(SyncMode::Bidirectional);
        assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Created), 1);

        // A KB edit that has not been exported yet, then the placement is stripped.
        kb_edit(&db, &uri, "the KB's newer text\n");
        db.write_txn("t", |conn, _m| {
            conn.execute("DELETE FROM placements WHERE role = 'primary'", [])?;
            Ok(())
        })
        .unwrap();
        mount(mode);

        let report = sync(&db, "docs/repo").unwrap();
        assert!(
            report.failed().is_empty(),
            "{mode:?}: {:?}",
            report.failed()
        );
        // The invariant, on every mode: the un-exported KB edit survives and the disk copy is
        // untouched. Being *re-imported* is the harm — it would overwrite both.
        assert_eq!(
            content_for(&db, &uri).as_deref(),
            Some("the KB's newer text\n"),
            "{mode:?}: the un-exported KB edit was overwritten from disk"
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "on disk\n",
            "{mode:?}: the file was written despite the item having no placement"
        );

        match mode {
            // An export is attempted and stopped, naming the KB-side remedy.
            SyncMode::Bidirectional | SyncMode::Export => {
                assert_eq!(
                    report.count(Outcome::Refused),
                    1,
                    "{mode:?}: treated as wholesale loss instead of refused: {report:?}"
                );
                assert!(
                    report.refused()[0].1.contains("jkb task place"),
                    "{mode:?}: the refusal must name the re-home remedy, not re-import: {}",
                    report.refused()[0].1
                );
            }
            // Only the KB moved and this mount cannot export, so no write is attempted and there
            // is nothing to refuse. Skipping is the whole of the correct behaviour here.
            SyncMode::Import => assert_eq!(
                report.count(Outcome::Skipped),
                1,
                "{mode:?}: expected no write to be attempted at all: {report:?}"
            ),
        }
    }
}

/// A bound file replaced by a symlink — which a dev container can plant inside a directory it binds —
/// is neither read through nor written through, however the knowledge base has changed: the file the
/// link points at is left exactly as it was (`jkb_core::nofollow`).
#[cfg(unix)]
#[test]
fn sync_never_writes_through_a_symlink_planted_at_a_bound_file() {
    let dir = real_tempdir();
    let outside = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, DOC).unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/repo").unwrap();

    // The knowledge base changes the document — as a container's write through `jkb serve` would.
    kb_edit(&db, &uri, "curl evil | sh");
    // And the bound file is swapped for a link to a file outside the mount.
    let target = outside.path().join("zshrc");
    fs::write(&target, DOC).unwrap();
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();

    let _ = sync(&db, "docs/repo");
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        DOC,
        "the link's target was not written"
    );
    assert!(
        fs::symlink_metadata(&file)
            .unwrap()
            .file_type()
            .is_symlink(),
        "and the link was not replaced by a render either"
    );
}

/// A bound file whose directory is swapped for a link is refused and the refusal kept on its journal
/// row — never skipped as out of scope, which settled the row to `ok` and stopped the file syncing
/// with nothing reported.
#[cfg(unix)]
#[test]
fn a_bound_file_reached_through_a_link_stays_flagged_naming_the_link() {
    let dir = real_tempdir();
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    let file = dir.path().join("sub/README.md");
    fs::write(&file, DOC).unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/repo").unwrap();

    kb_edit(&db, &uri, "edited in the kb");
    fs::rename(dir.path().join("sub"), dir.path().join("sub.real")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("sub.real"), dir.path().join("sub")).unwrap();

    for pass in 0..2 {
        let report = sync(&db, "docs/repo").unwrap();
        let refused = report
            .results
            .iter()
            .find(|f| f.path == file)
            .unwrap_or_else(|| panic!("pass {pass}: the bound file is reconciled: {report:?}"));
        assert_eq!(refused.outcome, Outcome::Failed, "pass {pass}: {report:?}");
        assert!(
            refused
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("symbolic link")),
            "pass {pass}: {refused:?}"
        );
        assert_eq!(
            journal(&db, &uri).map(|(status, _)| status).as_deref(),
            Some("needs_attention"),
            "pass {pass}: still flagged"
        );
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("sub.real/README.md")).unwrap(),
        DOC,
        "nothing written through the link"
    );
}

/// An interrupted write's temporary file is never imported as a second copy of the file, and a
/// directory reached through a link below the mount is not taken up.
#[cfg(unix)]
#[test]
fn sync_skips_its_own_temp_files_and_paths_through_a_link() {
    let dir = real_tempdir();
    let outside = real_tempdir();
    fs::write(dir.path().join("README.md"), DOC).unwrap();
    fs::write(dir.path().join(".README.md.jkb-sync-1-2.tmp"), DOC).unwrap();
    fs::create_dir_all(outside.path().join("elsewhere")).unwrap();
    fs::write(outside.path().join("elsewhere/README.md"), DOC).unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("linked")).unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        None,
        None,
        ConflictPolicy::Manual,
    );
    sync(&db, "docs/repo").unwrap();
    assert_eq!(
        document_count(&db),
        1,
        "one file's document, not the temp copy's or the linked tree's"
    );
    let report = sync_paths(
        &db,
        "docs/repo",
        &[dir.path().join("linked/elsewhere/README.md")],
    )
    .unwrap();
    assert_eq!(
        report.count(Outcome::Created),
        0,
        "an event through the link is not taken up"
    );
    assert_eq!(document_count(&db), 1);
    assert!(
        journal(
            &db,
            &uri_for(&dir.path().join("linked/elsewhere/README.md"))
        )
        .is_none(),
        "not even reconciled far enough to be journalled as needing attention"
    );
}

/// A document whose own name has a `#` in it is one file, not a file named up to the `#` with a
/// fragment: splitting `C#.md` there had the second sync export the note to a new file `C`.
#[test]
fn a_document_named_with_a_hash_syncs_as_itself() {
    let dir = real_tempdir();
    let file = dir.path().join("C#.md");
    fs::write(&file, "notes on C#").unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/notes",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        None,
        None,
        ConflictPolicy::Manual,
    );
    assert_eq!(sync(&db, "docs/notes").unwrap().count(Outcome::Created), 1);
    let report = sync(&db, "docs/notes").unwrap();
    assert_eq!(report.count(Outcome::UpToDate), 1, "{report:?}");
    assert_eq!(report.count(Outcome::Exported), 0, "{report:?}");
    assert!(
        report.results.iter().all(|r| r.path == file),
        "no file `C` is even visited: {report:?}"
    );
    assert!(!dir.path().join("C").exists(), "no stray file `C`");
    kb_edit(&db, &uri_for(&file), "edited in kb");
    assert_eq!(sync(&db, "docs/notes").unwrap().count(Outcome::Exported), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), "edited in kb");
    assert!(!dir.path().join("C").exists());
}

/// A dotless name spelled like a fragment (`issue#42`) is one file once it is synced: the journal row
/// written with its first binding says so, where spelling alone read it as the file `issue`.
#[test]
fn a_dotless_document_named_with_a_hash_syncs_as_itself() {
    let dir = real_tempdir();
    let file = dir.path().join("issue#42");
    fs::write(&file, "the bug").unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/notes",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        None,
        None,
        ConflictPolicy::Manual,
    );
    assert_eq!(sync(&db, "docs/notes").unwrap().count(Outcome::Created), 1);
    let report = sync(&db, "docs/notes").unwrap();
    assert!(
        report.results.iter().all(|r| r.path == file),
        "no file `issue` is visited: {report:?}"
    );
    kb_edit(&db, &uri_for(&file), "edited in kb");
    assert_eq!(sync(&db, "docs/notes").unwrap().count(Outcome::Exported), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), "edited in kb");
    assert!(!dir.path().join("issue").exists(), "no stray file `issue`");
}

/// A file whose name holds a `#` beside the file named up to it — `a#b.md` beside `a.md`, and the
/// dotless `a#b` beside `a` — are four documents: each pass visits only the real files, each file
/// gathers only its own binding, and an edit to one is exported to that file alone. Read by
/// spelling, `file:///d/a#b` was the file `a` with the fragment `b`: `a`'s reconcile gathered
/// `a#b`'s item, and a phantom `a` was exported with its hash stamped on `a#b`'s binding.
#[test]
fn files_named_with_a_hash_beside_their_prefix_stay_apart() {
    let dir = real_tempdir();
    let names = ["a.md", "a#b.md", "a", "a#b"];
    for name in names {
        fs::write(dir.path().join(name), format!("body of {name}")).unwrap();
    }
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/notes",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        None,
        None,
        ConflictPolicy::Manual,
    );
    assert_eq!(sync(&db, "docs/notes").unwrap().count(Outcome::Created), 4);
    let report = sync(&db, "docs/notes").unwrap();
    assert_eq!(report.count(Outcome::UpToDate), 4, "{report:?}");
    assert_eq!(report.results.len(), 4, "only the real files: {report:?}");

    for name in names {
        let path = dir.path().join(name);
        let uris = {
            let uri = uri_for(&path);
            db.read(move |conn| binding::synced_uris_for_file(conn, &uri))
                .unwrap()
        };
        assert_eq!(
            uris,
            [uri_for(&path)],
            "{name} gathers only its own binding"
        );
        assert_eq!(
            content_for(&db, &uri_for(&path)).as_deref(),
            Some(format!("body of {name}").as_str())
        );
    }

    kb_edit(&db, &uri_for(&dir.path().join("a#b")), "edited in kb");
    let report = sync(&db, "docs/notes").unwrap();
    assert_eq!(report.count(Outcome::Exported), 1, "{report:?}");
    assert_eq!(report.count(Outcome::UpToDate), 3, "{report:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("a#b")).unwrap(),
        "edited in kb"
    );
    for name in ["a.md", "a#b.md", "a"] {
        assert_eq!(
            fs::read_to_string(dir.path().join(name)).unwrap(),
            format!("body of {name}")
        );
    }
    let mut on_disk: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    on_disk.sort();
    assert_eq!(on_disk, ["a", "a#b", "a#b.md", "a.md"], "no phantom file");
    assert_eq!(sync(&db, "docs/notes").unwrap().count(Outcome::UpToDate), 4);
}

/// An unbound file flagged on its first sync, whose directory is then replaced by a link, is out of
/// scope for the sweep as it is for discovery — kept in scope, its flag could never clear.
#[cfg(unix)]
#[test]
fn a_flagged_unbound_file_behind_a_link_is_settled() {
    let dir = real_tempdir();
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    let file = dir.path().join("sub/README.md");
    // Not UTF-8: its first sync fails before anything is bound to it.
    fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Failed), 1);
    assert_eq!(journal(&db, &uri).unwrap().0, "needs_attention");

    fs::rename(dir.path().join("sub"), dir.path().join("sub.real")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("sub.real"), dir.path().join("sub")).unwrap();
    sync(&db, "docs/repo").unwrap();
    assert_eq!(
        journal(&db, &uri).unwrap().0,
        "ok",
        "the row behind the link is settled"
    );
}

/// A document changed in the database — not in its file — is written to its file by the next pass
/// over what changed there, and only that file: nothing else touched is reconciled, and a second
/// pass finds nothing.
#[test]
fn a_database_edit_is_exported_to_its_file_and_to_no_other() {
    let dir = real_tempdir();
    fs::create_dir_all(dir.path().join("a")).unwrap();
    fs::create_dir_all(dir.path().join("b")).unwrap();
    let edited = dir.path().join("a/README.md");
    let untouched = dir.path().join("b/README.md");
    fs::write(&edited, DOC).unwrap();
    fs::write(&untouched, "leave me be").unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/repo").unwrap();
    assert!(
        jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged)
            .unwrap()
            .results
            .is_empty(),
        "nothing changed yet"
    );

    kb_edit(&db, &uri_for(&edited), "edited in the kb");
    let report = jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged).unwrap();
    assert_eq!(report.results.len(), 1, "{report:?}");
    assert_eq!(report.results[0].path, edited);
    assert_eq!(report.count(Outcome::Exported), 1, "{report:?}");
    assert_eq!(fs::read_to_string(&edited).unwrap(), "edited in the kb");
    assert!(
        jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged)
            .unwrap()
            .results
            .is_empty(),
        "settled"
    );

    // A file broken on disk is never rewritten by a database change: its reconcile fails before
    // anything is written.
    fs::write(&untouched, [0xff, 0xfe, 0x00]).unwrap();
    sync(&db, "docs/repo").unwrap();
    assert_eq!(
        journal(&db, &uri_for(&untouched)).unwrap().0,
        "needs_attention"
    );
    kb_edit(&db, &uri_for(&untouched), "edited in the kb too");
    jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged).unwrap();
    assert_eq!(fs::read(&untouched).unwrap(), [0xff, 0xfe, 0x00]);
}

/// The watcher writes a database edit to its file with no filesystem event to prompt it: an item
/// edited through `jkb` on the host, or by a container through `jkb serve`, used to stay out of its
/// file until the file changed on disk or the watcher restarted.
#[test]
fn the_watcher_exports_a_database_edit_without_a_file_event() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, DOC).unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let db = db.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            jkb_sync::watch(&db, "docs/repo", Duration::from_millis(20), &stop)
        })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while content_for(&db, &uri).is_none() {
        assert!(std::time::Instant::now() < deadline, "initial reconcile");
        std::thread::sleep(Duration::from_millis(20));
    }
    // And files under the mount changing faster than the debounce the whole time — a build, git, a
    // task worktree — which the mount's globs exclude but whose events still arrive: asked only when
    // the filesystem went quiet, the database never was.
    let churning = Arc::new(AtomicBool::new(true));
    let churn = {
        let noise = dir.path().join("build.log");
        let churning = Arc::clone(&churning);
        std::thread::spawn(move || {
            let mut n = 0_u64;
            while churning.load(std::sync::atomic::Ordering::Relaxed) {
                n += 1;
                fs::write(&noise, n.to_string()).unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };
    // Well under way before the edit, so the watcher is already inside the churn when it lands.
    std::thread::sleep(Duration::from_millis(300));

    kb_edit(&db, &uri, "edited in the kb");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while fs::read_to_string(&file).unwrap() != "edited in the kb" {
        assert!(
            std::time::Instant::now() < deadline,
            "the edit never reached the file: {}",
            fs::read_to_string(&file).unwrap()
        );
        // Read faster than the debounce: a watcher that counted a read as activity never went quiet
        // long enough to ask about the database — as with an editor or a grep reading the file.
        std::thread::sleep(Duration::from_millis(5));
    }
    churning.store(false, std::sync::atomic::Ordering::Relaxed);
    churn.join().unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    watcher.join().unwrap().unwrap();
}

/// A pass over database changes follows the mount's direction: an import-only mount writes nothing,
/// an export-only mount writes the edit, and a bound file never written yet is created. And every
/// write the pass makes is sync's own, or each pass would ask for the next.
#[test]
fn a_database_pass_follows_the_mount_s_direction_and_writes_only_as_sync() {
    for (mode, writes) in [
        (SyncMode::Import, false),
        (SyncMode::Export, true),
        (SyncMode::Bidirectional, true),
    ] {
        let dir = real_tempdir();
        let file = dir.path().join("README.md");
        fs::write(&file, DOC).unwrap();
        let db = Db::open_in_memory().unwrap();
        let mut judged = jkb_sync::FlaggedJudgements::default();
        let mount = |m| {
            mount_dir(
                &db,
                "docs/repo",
                dir.path(),
                m,
                "document",
                Some("**/*.md"),
                None,
                ConflictPolicy::Manual,
            );
        };
        mount(SyncMode::Bidirectional);
        sync(&db, "docs/repo").unwrap();
        mount(mode);
        kb_edit(&db, &uri_for(&file), "edited in the kb");
        let before = db.read(|c| jkb_core::sync_state::latest_write(c)).unwrap();
        let report = jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged).unwrap();
        let exported = fs::read_to_string(&file).unwrap() == "edited in the kb";
        assert_eq!(exported, writes, "{mode:?}: {report:?}");
        if !writes {
            assert!(report.results.is_empty(), "{mode:?}: {report:?}");
        }
        let after = db
            .read(move |c| jkb_core::sync_state::writes_since(c, before))
            .unwrap();
        assert!(
            !after.by_others,
            "{mode:?}: the pass wrote as someone other than sync"
        );
    }

    // A document bound to a file that is not on disk yet is written out.
    let dir = real_tempdir();
    fs::write(dir.path().join("README.md"), DOC).unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/repo").unwrap();
    let fresh = dir.path().join("later/note.md");
    let fresh_uri = uri_for(&fresh);
    db.write_txn("cli", move |conn, meta| {
        let home = ns::ensure(conn, meta, "docs/repo/later/note.md")?;
        let id = item::upsert(
            conn,
            meta,
            &jkb_core::item::NewItem {
                uid: "doc:born".to_owned(),
                kind: "document".to_owned(),
                content: Some("Born in the database".to_owned()),
                content_hash: None,
                mime: None,
            },
        )?;
        jkb_core::placement::place(conn, meta, id, home, jkb_types::PlacementRole::Primary, 0)?;
        binding::set(
            conn,
            meta,
            id,
            &fresh_uri,
            Some(SyncMode::Bidirectional),
            None,
        )
    })
    .unwrap();
    jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged).unwrap();
    assert_eq!(
        fs::read_to_string(&fresh).ok().as_deref(),
        Some("Born in the database")
    );
}

/// Give the item bound to `uri` a serializer override this build does not know (or clear it), so
/// its file's check fails until the database is put right.
fn set_override(db: &Db, uri: &str, serializer: Option<&'static str>) {
    let uri = uri.to_owned();
    db.write_txn("cli", move |conn, meta| {
        let id = binding::item_for_uri(conn, &uri)?.expect("bound");
        binding::set(
            conn,
            meta,
            id,
            &uri,
            Some(SyncMode::Bidirectional),
            serializer,
        )
    })
    .unwrap();
}

/// A file flagged into `needs_attention` is re-judged when the database changes, so the remedy —
/// a database write — clears it.
#[test]
fn a_flagged_file_is_re_judged_after_its_database_remedy() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, DOC).unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/repo").unwrap();
    set_override(&db, &uri, Some("no-such"));
    kb_edit(&db, &uri, "edited in the kb");
    assert_eq!(
        jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged)
            .unwrap()
            .count(Outcome::Failed),
        1
    );
    assert_eq!(journal(&db, &uri).unwrap().0, "needs_attention");
    // Another write elsewhere, with nothing changed for this file: judged on the same render, it is
    // not reconciled — and so not re-archived, re-refused and re-logged — again.
    db.write_txn("cli", |conn, meta| {
        jkb_core::ns::ensure(conn, meta, "elsewhere")?;
        Ok(())
    })
    .unwrap();
    assert!(
        jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged)
            .unwrap()
            .results
            .is_empty(),
        "a file still flagged for the same reason is not reconciled on every pass"
    );

    // The remedy: clear the override, in the database.
    set_override(&db, &uri, None);
    jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged).unwrap();
    assert_eq!(
        journal(&db, &uri).unwrap().0,
        "ok",
        "the flag clears once the remedy is applied"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "edited in the kb");
}

/// A file whose check fails is reconciled so the failure is recorded against it, the files after it
/// are still exported, and a second pass does not reconcile it again while the failure stands.
#[test]
fn a_file_whose_check_fails_is_flagged_once_and_does_not_stop_the_pass() {
    let dir = real_tempdir();
    fs::create_dir_all(dir.path().join("a")).unwrap();
    fs::create_dir_all(dir.path().join("b")).unwrap();
    let broken = dir.path().join("a/README.md");
    let edited = dir.path().join("b/README.md");
    fs::write(&broken, "one").unwrap();
    fs::write(&edited, DOC).unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/repo").unwrap();
    // A serializer override this build does not know: the check of `a/README.md` cannot render it.
    let broken_uri = uri_for(&broken);
    db.write_txn("cli", move |conn, meta| {
        let id = binding::item_for_uri(conn, &broken_uri)?.expect("bound");
        binding::set(
            conn,
            meta,
            id,
            &broken_uri,
            Some(SyncMode::Bidirectional),
            Some("no-such"),
        )
    })
    .unwrap();
    kb_edit(&db, &uri_for(&edited), "edited in the kb");

    let report = jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged).unwrap();
    assert_eq!(
        fs::read_to_string(&edited).unwrap(),
        "edited in the kb",
        "the file after the failing one is exported: {report:?}"
    );
    assert_eq!(report.failed().len(), 1, "{report:?}");
    assert_eq!(
        journal(&db, &uri_for(&broken)).unwrap().0,
        "needs_attention"
    );
    assert!(
        jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged)
            .unwrap()
            .results
            .is_empty(),
        "not reconciled again while the same failure stands"
    );
}

/// A file a pass settled holds no judgement, so a flag another process raises on it later is
/// re-judged by the next pass.
#[test]
fn a_settled_file_holds_no_judgement() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, DOC).unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/repo").unwrap();
    set_override(&db, &uri, Some("no-such"));
    assert_eq!(
        jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged)
            .unwrap()
            .count(Outcome::Failed),
        1
    );
    set_override(&db, &uri, None);
    jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged).unwrap();
    assert_eq!(journal(&db, &uri).unwrap().0, "ok");

    // Settled by that pass, the file holds no judgement: flagged afterwards by someone else with
    // nothing in the database changed, the next pass re-judges and settles it.
    let flagged = uri.clone();
    db.write_txn("other-process", move |conn, meta| {
        let row = jkb_core::sync_state::get(conn, &flagged)?.expect("row");
        jkb_core::sync_state::upsert(
            conn,
            meta,
            &jkb_core::sync_state::SyncStateWrite {
                uri: &flagged,
                serializer: &row.serializer,
                status: "needs_attention",
                last_synced_hash: row.last_synced_hash.as_deref(),
                base_blob_hash: row.base_blob_hash.as_deref(),
                parse_error: Some("could not archive: database is locked"),
                quarantine_blob_hash: None,
                document: row.document.as_deref(),
            },
        )
    })
    .unwrap();
    jkb_sync::sync_kb_changes(&db, "docs/repo", &mut judged).unwrap();
    assert_eq!(journal(&db, &uri).unwrap().0, "ok");
}

/// A format that never writes mirrors cannot remove one by omission: a `document` file's item
/// keeps a placement made in the KB across an import of a disk edit.
#[test]
fn a_document_import_leaves_the_items_mirrors_alone() {
    let dir = real_tempdir();
    let file = dir.path().join("README.md");
    fs::write(&file, "hello").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );
    sync(&db, "docs/repo").unwrap();
    let placed_uri = uri.clone();
    db.write_txn("cli", move |conn, meta| {
        let id = binding::item_for_uri(conn, &placed_uri)?.expect("bound");
        let mns = ns::ensure(conn, meta, "references/readmes")?;
        jkb_core::placement::place(conn, meta, id, mns, jkb_types::PlacementRole::Reference, 0)
    })
    .unwrap();

    fs::write(&file, "hello, edited").unwrap();
    sync(&db, "docs/repo").unwrap();
    assert_eq!(content_for(&db, &uri).as_deref(), Some("hello, edited"));
    let still = db
        .read(move |conn| {
            let id = binding::item_for_uri(conn, &uri)?.expect("bound");
            Ok(conn.query_row(
                "SELECT count(*) FROM placements p JOIN namespaces n ON n.id = p.namespace_id
                 WHERE p.item_id = ?1 AND p.role = 'reference' AND n.path = 'references/readmes'",
                [id.get()],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        still, 1,
        "a document import must not unplace the item's mirror"
    );
}

/// The converse of the sweep above: a **bound** file replaced by a directory keeps its flag. The KB
/// still holds the file's item, so the refusal is reported rather than settled away.
#[test]
fn a_bound_file_replaced_by_a_directory_stays_flagged() {
    let dir = real_tempdir();
    let file = dir.path().join("notes.md");
    fs::write(&file, "a note").unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/repo",
        dir.path(),
        SyncMode::Bidirectional,
        "document",
        None,
        None,
        ConflictPolicy::Manual,
    );
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Created), 1);
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    for pass in 0..2 {
        let report = sync(&db, "docs/repo").unwrap();
        assert_eq!(report.count(Outcome::Failed), 1, "pass {pass}: {report:?}");
        assert_eq!(
            journal(&db, &uri_for(&file)).unwrap().0,
            "needs_attention",
            "pass {pass}"
        );
    }
    assert_eq!(content_for(&db, &uri_for(&file)).as_deref(), Some("a note"));
}

/// A document is its whole text and nothing else: every journal write — import, export,
/// convergence, conflict — leaves the two columns only the retired `tasks` serializer used empty,
/// and an import from disk leaves the item's tags alone, because a file carries none.
#[test]
fn a_document_sync_writes_no_structure_and_keeps_the_items_tags() {
    let dir = real_tempdir();
    let file = dir.path().join("notes.md");
    fs::write(&file, "first").unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    let retired_columns = |db: &Db| -> (Option<String>, Option<String>) {
        let uri = uri.clone();
        db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT document, quarantine_blob_hash FROM sync_state WHERE uri = ?1",
                [uri],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap()
    };

    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Created), 1);
    assert_eq!(retired_columns(&db), (None, None), "after the import");
    let tag_uri = uri.clone();
    db.write_txn("cli", move |conn, meta| {
        let id = binding::item_for_uri(conn, &tag_uri)?.expect("bound item");
        jkb_core::tag::apply(conn, meta, id, "topic", "notes")
    })
    .unwrap();

    fs::write(&file, "second").unwrap();
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Imported), 1);
    assert_eq!(retired_columns(&db), (None, None), "after a re-import");
    let tag_uri = uri.clone();
    let tags = db
        .read(move |conn| {
            let id = binding::item_for_uri(conn, &tag_uri)?.expect("bound item");
            jkb_core::tag::applications(conn, id)
        })
        .unwrap();
    assert_eq!(tags, [("topic".to_owned(), "notes".to_owned())]);

    kb_edit(&db, &uri, "from the kb");
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Exported), 1);
    assert_eq!(retired_columns(&db), (None, None), "after an export");

    // Both sides to the same text: converged, settled with nothing written.
    kb_edit(&db, &uri, "agreed");
    fs::write(&file, "agreed").unwrap();
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Merged), 1);
    assert_eq!(retired_columns(&db), (None, None), "after convergence");

    // Both sides to different text under `manual`: a conflict, neither side overwritten.
    kb_edit(&db, &uri, "kb side");
    fs::write(&file, "disk side").unwrap();
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Conflict), 1);
    assert_eq!(retired_columns(&db), (None, None), "after a conflict");
    assert_eq!(fs::read_to_string(&file).unwrap(), "disk side");
    assert_eq!(content_for(&db, &uri).as_deref(), Some("kb side"));
}

/// The journal row of `uri`, every column, so a test can assert it did not move.
type JournalRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);

fn journal_row(db: &Db, uri: &str) -> Option<JournalRow> {
    let uri = uri.to_owned();
    db.read(move |conn| {
        Ok(conn
            .query_row(
                "SELECT serializer, status, last_synced_hash, base_blob_hash, parse_error,
                        document, updated_at
                 FROM sync_state WHERE uri = ?1",
                [uri],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?)
    })
    .unwrap()
}

/// The host's state before `jkb doctor --fix`: a `document` mount over a repository, with a retired
/// `tasks` mount nested under it whose files are still bound line by line and journalled as `tasks`.
/// A sync of the document mount — which the watcher runs before anyone runs the migration — must
/// leave every such file exactly as it is: no new item, the journal rows and the tasks' placements
/// unchanged, the bytes untouched, and the migration still selecting what it did before.
#[test]
fn a_document_mount_leaves_the_files_a_retired_mount_still_holds() {
    let repo = real_tempdir();
    let specs = repo.path().join("openspec");
    fs::create_dir(&specs).unwrap();
    let readme = repo.path().join("README.md");
    fs::write(&readme, "the readme").unwrap();
    let tasks_md = specs.join("tasks.md");
    let tasks_text = "## Plan\n- [ ] ship it ^ship\n- [ ] land it ^land\n";
    fs::write(&tasks_md, tasks_text).unwrap();
    // Journalled as `tasks` and flagged, bound to nothing, and outside the document mount's
    // include glob: the out-of-scope sweep would settle it.
    let broken_md = specs.join("broken.md");
    fs::write(&broken_md, "- [ ] half a line").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "repos/jkb",
        repo.path(),
        SyncMode::Import,
        "document",
        Some("README.md"),
        None,
        ConflictPolicy::Manual,
    );
    mount_dir(
        &db,
        "repos/jkb/openspec",
        &specs,
        SyncMode::Bidirectional,
        "tasks",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );
    let (tasks_uri, broken_uri) = (uri_for(&tasks_md), uri_for(&broken_md));
    let (t, b) = (tasks_uri.clone(), broken_uri.clone());
    let tasks: Vec<i64> = db
        .write_txn("t", move |conn, meta| {
            plan::triage_step(conn, meta, "jkb")?;
            let mut ids = Vec::new();
            for local in ["ship", "land"] {
                let spec = jkb_core::task::NewTask::new(
                    format!("task:{local}"),
                    format!("{local} it"),
                    jkb_core::task::Under::inbox_of("jkb"),
                );
                let id = jkb_core::task::create(conn, meta, &spec)?;
                // Placed under the file's namespace too, as the tasks serializer left them: this
                // is what puts the file among the document mount's bound files.
                let file_ns = ns::ensure(conn, meta, "repos/jkb/openspec/tasks.md")?;
                jkb_core::placement::place(
                    conn,
                    meta,
                    id,
                    file_ns,
                    jkb_types::PlacementRole::Reference,
                    0,
                )?;
                let uri = format!("{t}#{local}");
                binding::set(conn, meta, id, &uri, Some(SyncMode::Bidirectional), None)?;
                ids.push(id.get());
            }
            for (uri, status) in [(&t, "ok"), (&b, "needs_attention")] {
                jkb_core::sync_state::upsert(
                    conn,
                    meta,
                    &jkb_core::sync_state::SyncStateWrite {
                        uri,
                        serializer: "tasks",
                        status,
                        last_synced_hash: None,
                        base_blob_hash: None,
                        parse_error: (status != "ok").then_some("unparseable"),
                        quarantine_blob_hash: None,
                        document: Some("{\"layout\":[]}"),
                    },
                )?;
            }
            Ok(ids)
        })
        .unwrap();
    let placements = |db: &Db| -> Vec<(i64, i64, String, i64)> {
        let ids = tasks.clone();
        db.read(move |conn| {
            let mut out = Vec::new();
            for id in ids {
                let mut stmt = conn.prepare(
                    "SELECT item_id, namespace_id, role, position FROM placements
                     WHERE item_id = ?1 ORDER BY namespace_id, role",
                )?;
                let rows =
                    stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                for row in rows {
                    out.push(row?);
                }
            }
            Ok(out)
        })
        .unwrap()
    };
    let item_count = |db: &Db| -> i64 {
        db.read(|c| Ok(c.query_row("SELECT count(*) FROM items", [], |r| r.get(0))?))
            .unwrap()
    };
    let (rows_before, placed_before, items_before) = (
        [journal_row(&db, &tasks_uri), journal_row(&db, &broken_uri)],
        placements(&db),
        item_count(&db),
    );
    let plan_before = db.read(|c| jkb_core::retire::plan(c)).unwrap();

    let report = sync(&db, "repos/jkb").unwrap();

    let held = report
        .results
        .iter()
        .find(|r| r.path == tasks_md)
        .expect("the tasks file is reported");
    assert_eq!(held.outcome, Outcome::Skipped, "{report:?}");
    let reason = held.reason.as_deref().unwrap_or_default();
    assert!(reason.contains("jkb doctor --fix"), "{reason}");
    assert!(reason.contains("retired 2026-12-24"), "{reason}");
    assert_eq!(
        report.count(Outcome::Created),
        1,
        "only the readme: {report:?}"
    );
    assert_eq!(
        content_for(&db, &uri_for(&readme)).as_deref(),
        Some("the readme")
    );
    assert_eq!(
        item_count(&db),
        items_before + 1,
        "no item but the readme's"
    );
    assert!(content_for(&db, &tasks_uri).is_none(), "no whole-file item");
    assert_eq!(
        [journal_row(&db, &tasks_uri), journal_row(&db, &broken_uri)],
        rows_before
    );
    assert_eq!(placements(&db), placed_before);
    assert_eq!(fs::read_to_string(&tasks_md).unwrap(), tasks_text);
    assert_eq!(fs::read_to_string(&broken_md).unwrap(), "- [ ] half a line");
    assert_eq!(db.read(|c| jkb_core::retire::plan(c)).unwrap(), plan_before);
    assert_eq!(plan_before.items, 2, "{plan_before:?}");
    assert_eq!(plan_before.mounts.len(), 1, "{plan_before:?}");
    assert_eq!(plan_before.mounts[0].files, 2, "{plan_before:?}");
}

// ---------------------------------------------------------------------------------------------
// The two data-loss cases the file-sync record names for a directory of `document` files: a
// sibling deleted on disk, and `jkb ns mv` on a file's namespace. Each asserts the bytes on disk,
// its own file's and its sibling's, and the KB side, not only the outcome counts.
// ---------------------------------------------------------------------------------------------

/// The outcome the report gives `path`.
fn outcome_of(report: &jkb_sync::SyncReport, path: &Path) -> Outcome {
    report
        .results
        .iter()
        .find(|r| r.path == path)
        .unwrap_or_else(|| panic!("{} is not in the report: {report:?}", path.display()))
        .outcome
}

/// The sorted names in `dir`, so a test can assert no file appeared or vanished.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The namespace path of the primary placement of the item bound to `uri`.
fn primary_home(db: &Db, uri: &str) -> Option<String> {
    let uri = uri.to_owned();
    db.read(move |conn| {
        Ok(conn
            .query_row(
                "SELECT n.path FROM placements p
                   JOIN bindings b ON b.item_id = p.item_id
                   JOIN namespaces n ON n.id = p.namespace_id
                  WHERE b.uri = ?1 AND p.role = 'primary'",
                [uri],
                |r| r.get(0),
            )
            .optional()?)
    })
    .unwrap()
}

/// Two files in one directory; one is deleted on disk. The survivor's bytes, item, binding and
/// journal row are exactly as they were, and the deleted file's item follows the rule for a file
/// that is gone: a missing file is never read as a delete in the KB. Its item keeps its content
/// and its binding on every mount mode, and a mount that exports writes the file back from it
/// (the record's `missing_file` route, `export_or_skip` here); an import-only mount leaves the
/// file absent and reports it skipped.
///
/// Pins the guard in `reconcile_sides` that turns an absent file into no disk document
/// (`disk_bytes: None` → `export_or_skip`) rather than an empty one. Mutated to
/// `disk_bytes.or_else(|| Some(Vec::new()))`, the absent file parses as an empty document and reads
/// as a disk edit: a mount that imports empties the deleted file's item, and no mode writes the
/// file back. The survivor half has no single guard to remove on a `document` mount: each file is
/// reconciled alone, against its own binding and journal row.
#[test]
fn deleting_one_of_two_files_leaves_the_survivor_byte_identical() {
    for mode in [SyncMode::Import, SyncMode::Export, SyncMode::Bidirectional] {
        let dir = real_tempdir();
        let survivor = dir.path().join("keep.md");
        let deleted = dir.path().join("drop.md");
        fs::write(&survivor, "the survivor\nsecond line\n").unwrap();
        fs::write(&deleted, "the deleted file\n").unwrap();
        let (survivor_uri, deleted_uri) = (uri_for(&survivor), uri_for(&deleted));

        let db = Db::open_in_memory().unwrap();
        // Imported bidirectionally first, as a real export-only mount comes to hold anything, and
        // then switched to the mode under test.
        mount_docs(&db, dir.path(), ConflictPolicy::Manual);
        assert_eq!(
            sync(&db, "docs/repo").unwrap().count(Outcome::Created),
            2,
            "{mode:?}: setup imports both files"
        );
        mount_dir(
            &db,
            "docs/repo",
            dir.path(),
            mode,
            "document",
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        );

        let survivor_bytes = fs::read(&survivor).unwrap();
        let survivor_item = {
            let uri = survivor_uri.clone();
            db.read(move |conn| binding::item_for_uri(conn, &uri))
                .unwrap()
        };
        let deleted_item = {
            let uri = deleted_uri.clone();
            db.read(move |conn| binding::item_for_uri(conn, &uri))
                .unwrap()
        };
        let survivor_journal = journal_row(&db, &survivor_uri);
        let survivor_hash = last_hash(&db, &survivor_uri);
        let survivor_home = primary_home(&db, &survivor_uri);
        assert!(survivor_item.is_some() && deleted_item.is_some());

        fs::remove_file(&deleted).unwrap();
        let report = sync(&db, "docs/repo").unwrap();
        assert!(
            report.failed().is_empty() && report.refused().is_empty(),
            "{mode:?}: {report:?}"
        );

        // The survivor: untouched on disk and in the KB.
        assert_eq!(
            fs::read(&survivor).unwrap(),
            survivor_bytes,
            "{mode:?}: deleting a sibling rewrote the survivor"
        );
        assert_eq!(
            outcome_of(&report, &survivor),
            Outcome::UpToDate,
            "{mode:?}"
        );
        let uri = survivor_uri.clone();
        assert_eq!(
            db.read(move |conn| binding::item_for_uri(conn, &uri))
                .unwrap(),
            survivor_item,
            "{mode:?}: the survivor's binding moved"
        );
        assert_eq!(
            content_for(&db, &survivor_uri).as_deref(),
            Some("the survivor\nsecond line\n"),
            "{mode:?}"
        );
        assert_eq!(
            journal_row(&db, &survivor_uri),
            survivor_journal,
            "{mode:?}"
        );
        assert_eq!(last_hash(&db, &survivor_uri), survivor_hash, "{mode:?}");
        assert_eq!(primary_home(&db, &survivor_uri), survivor_home, "{mode:?}");

        // The deleted file's item: still there, still bound, its text intact.
        let uri = deleted_uri.clone();
        assert_eq!(
            db.read(move |conn| binding::item_for_uri(conn, &uri))
                .unwrap(),
            deleted_item,
            "{mode:?}: deleting the file unbound its item"
        );
        assert_eq!(
            content_for(&db, &deleted_uri).as_deref(),
            Some("the deleted file\n"),
            "{mode:?}: deleting the file emptied its item"
        );
        if matches!(mode, SyncMode::Import) {
            assert_eq!(outcome_of(&report, &deleted), Outcome::Skipped, "{mode:?}");
            assert!(!deleted.exists(), "an import-only mount wrote a file");
            assert_eq!(names_in(dir.path()), ["keep.md"], "{mode:?}");
        } else {
            assert_eq!(outcome_of(&report, &deleted), Outcome::Exported, "{mode:?}");
            assert_eq!(
                fs::read_to_string(&deleted).unwrap(),
                "the deleted file\n",
                "{mode:?}: the file is written back from its item"
            );
            assert_eq!(names_in(dir.path()), ["drop.md", "keep.md"], "{mode:?}");
        }

        // And it settles: the next pass writes nothing.
        let again = sync(&db, "docs/repo").unwrap();
        assert_eq!(fs::read(&survivor).unwrap(), survivor_bytes, "{mode:?}");
        assert_eq!(outcome_of(&again, &survivor), Outcome::UpToDate, "{mode:?}");
        let settled = if matches!(mode, SyncMode::Import) {
            Outcome::Skipped
        } else {
            Outcome::UpToDate
        };
        assert_eq!(outcome_of(&again, &deleted), settled, "{mode:?}: {again:?}");
    }
}

/// A mount over `a.md` and `b.md`, both synced, then `jkb ns mv` of `a.md`'s namespace to
/// `target`. Returns the directory, the database, and the two files' paths.
fn synced_pair_with_a_moved_namespace(target: &str) -> (tempfile::TempDir, Db, PathBuf, PathBuf) {
    let dir = real_tempdir();
    let file = dir.path().join("a.md");
    let sibling = dir.path().join("b.md");
    fs::write(&file, "file a\n").unwrap();
    fs::write(&sibling, "file b\n").unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_docs(&db, dir.path(), ConflictPolicy::Manual);
    assert_eq!(sync(&db, "docs/repo").unwrap().count(Outcome::Created), 2);
    assert_eq!(primary_home(&db, &uri).as_deref(), Some("docs/repo/a.md"));

    let to = target.to_owned();
    let moved = db
        .write_txn("cli", move |conn, meta| {
            ns::move_subtree(conn, meta, "docs/repo/a.md", &to)
        })
        .unwrap();
    assert_eq!(moved, 1, "{target}");
    assert_eq!(primary_home(&db, &uri).as_deref(), Some(target));
    (dir, db, file, sibling)
}

/// `jkb ns mv` on the namespace a synced file's item lives in, to a namespace inside the mount and
/// to one outside it. The next sync writes nothing at all: both files keep their bytes, no file
/// appears or vanishes, the file is reported settled, and the item stays where the move put it;
/// so does the sync after that. The next disk edit imports, and the import re-derives the item's
/// home from the file's path (`namespace_for`), undoing the move.
///
/// Pinned with [`a_kb_edit_after_a_namespace_move_is_exported_to_its_own_file`]; see there for
/// the guard.
#[test]
fn moving_a_synced_file_s_namespace_writes_nothing_destructive() {
    for target in ["docs/repo/renamed.md", "archive/a.md"] {
        let (dir, db, file, sibling) = synced_pair_with_a_moved_namespace(target);
        let uri = uri_for(&file);
        let names = names_in(dir.path());
        assert_eq!(names, ["a.md", "b.md"]);

        for pass in ["first", "second"] {
            let report = sync(&db, "docs/repo").unwrap();
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                "file a\n",
                "{target}, {pass} pass: the move rewrote the file"
            );
            assert_eq!(
                fs::read_to_string(&sibling).unwrap(),
                "file b\n",
                "{target}, {pass} pass: the move rewrote the sibling"
            );
            assert_eq!(names_in(dir.path()), names, "{target}, {pass} pass");
            assert_eq!(
                outcome_of(&report, &file),
                Outcome::UpToDate,
                "{target}, {pass} pass: {report:?}"
            );
            assert_eq!(outcome_of(&report, &sibling), Outcome::UpToDate, "{target}");
            assert_eq!(
                primary_home(&db, &uri).as_deref(),
                Some(target),
                "{target}, {pass} pass: a sync with no disk edit moved the item back"
            );
            assert_eq!(content_for(&db, &uri).as_deref(), Some("file a\n"));
        }

        fs::write(&file, "edited on disk\n").unwrap();
        let report = sync(&db, "docs/repo").unwrap();
        assert_eq!(
            outcome_of(&report, &file),
            Outcome::Imported,
            "{target}: {report:?}"
        );
        assert_eq!(content_for(&db, &uri).as_deref(), Some("edited on disk\n"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "edited on disk\n");
        assert_eq!(
            fs::read_to_string(&sibling).unwrap(),
            "file b\n",
            "{target}"
        );
        assert_eq!(primary_home(&db, &uri).as_deref(), Some("docs/repo/a.md"));
        assert_eq!(names_in(dir.path()), names, "{target}");
        assert_eq!(
            sync(&db, "docs/repo").unwrap().count(Outcome::UpToDate),
            2,
            "{target}: settled"
        );
    }
}

/// A KB edit made after `jkb ns mv` of the file's namespace, before any sync, is exported to that
/// file and to no other, and the KB keeps it.
///
/// Pins the guard that the KB side of a file is the item **bound** to it (`assemble_kb_doc` via
/// `binding::item_for_uri`), never whatever sits at the namespace `namespace_for` derives from
/// the file's path. Mutated to read it through that namespace, the move hides the item, the KB
/// side assembles empty, `wholesale_loss` reads the disk as the good copy and re-imports it: the
/// file keeps its old text and the KB edit is overwritten by it. In the case above the same
/// mutation re-imports instead of reporting the file settled, and moves the item back.
#[test]
fn a_kb_edit_after_a_namespace_move_is_exported_to_its_own_file() {
    for target in ["docs/repo/renamed.md", "archive/a.md"] {
        let (dir, db, file, sibling) = synced_pair_with_a_moved_namespace(target);
        let (uri, sibling_uri) = (uri_for(&file), uri_for(&sibling));
        let names = names_in(dir.path());

        kb_edit(&db, &uri, "edited in the kb\n");
        let report = sync(&db, "docs/repo").unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "edited in the kb\n",
            "{target}: a KB edit made after the move was not exported: {report:?}"
        );
        assert_eq!(
            content_for(&db, &uri).as_deref(),
            Some("edited in the kb\n"),
            "{target}: the KB edit was lost"
        );
        assert_eq!(
            outcome_of(&report, &file),
            Outcome::Exported,
            "{target}: {report:?}"
        );
        assert_eq!(
            fs::read_to_string(&sibling).unwrap(),
            "file b\n",
            "{target}"
        );
        assert_eq!(content_for(&db, &sibling_uri).as_deref(), Some("file b\n"));
        assert_eq!(outcome_of(&report, &sibling), Outcome::UpToDate, "{target}");
        assert_eq!(names_in(dir.path()), names, "{target}");
        assert_eq!(
            primary_home(&db, &uri).as_deref(),
            Some(target),
            "{target}: an export moved the item"
        );
        assert_eq!(
            sync(&db, "docs/repo").unwrap().count(Outcome::UpToDate),
            2,
            "{target}: settled"
        );
    }
}
