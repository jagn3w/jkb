//! CLI integration tests over a temp database via the built `jkb` binary.
//!
//! All offline: no ollama is required. Ingestion still *captures* (and is
//! keyword-searchable via FTS) when the embedder is down, so `ingest`, the `fts`
//! search route, `query`, `task`, `view`, `ns`, `sync`, `undo`, and `doctor` all run
//! without a model. The vector/hybrid search routes are not exercised here.

use std::path::Path;
use std::process::Command;

use assert_cmd::prelude::*;
use predicates::prelude::*;
use tempfile::TempDir;

mod common;
use common::isolate_git_env;
use common::Daemon;

/// A `jkb` invocation against database `db`.
fn jkb(db: &Path) -> Command {
    let mut cmd = jkb_bare();
    cmd.arg("--db").arg(db);
    cmd
}

/// A `jkb` invocation naming no database — for remote mode, which refuses `--db`. The one place
/// this file spawns `jkb`, so the isolation below covers every invocation.
fn jkb_bare() -> Command {
    let mut cmd = Command::cargo_bin("jkb").unwrap();
    // jkb spawns git, and these tests inherit the developer's shell, so an exported `GIT_DIR`
    // reached every one of those spawns through this process. This fixture had NO isolation at
    // all — invisible to the crate-wide guard, which keyed on `Command::new(` while this builds
    // its process with `cargo_bin`. Pinned by `the_cli_fixture_does_not_inherit_a_repository`.
    isolate_git_env(&mut cmd);
    common::isolate_remote_env(&mut cmd);
    // Pin the host these tests' owner ids are compared against. A `host:<pid>` owner is only
    // probed for liveness on the host that issued it — a pid means nothing without one, and
    // `~/.jkb` is shared across the container boundary on purpose — so `host:1234` has to name
    // the machine the binary thinks it is running on, or every claim fixture below is `Unknown`
    // and nothing is ever reclaimed. Pinned rather than read, so the tests do not depend on
    // whatever the developer's machine is called.
    cmd.env("HOSTNAME", "host");
    // NO TEST MAY REACH A REAL CONTAINER. `task reap --watch` sweeps the dev container's
    // transcripts on every tick, and the test below spawns that loop as a REAL child with the
    // developer's own environment — so without this the first pass ran `docker exec … jkb-dev`
    // against the container the developer is working in and archived their live transcripts out of
    // `~/.claude-state`, with `watch.kill()` able to orphan the exec mid-archive. Pointed at a name
    // nothing can create, the probe lists no such container and the sweep answers `Absent`.
    //
    // In `common`, not here: it was spelled in this fixture alone while `sessions.rs` built its own
    // `jkb` without it, and `assert_jkb_isolated` — the oracle both already run — did not look.
    common::isolate_container_env(&mut cmd);
    cmd
}

/// This crate's directory, read at run time from the `CARGO_MANIFEST_DIR` that `cargo test` sets
/// rather than baked in by `env!`: the build directory is shared across checkouts, so a baked
/// path names whichever worktree compiled the binary, and that worktree may since be deleted.
fn manifest_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo test sets CARGO_MANIFEST_DIR"),
    )
}

/// A file of the repository, by its path from the repository root: the one way these tests read
/// outside the crate, so `dev-scripts.test.sh` case22 can hold `crates/fast-tier-inputs` to it.
fn repo_file(path: &str) -> std::path::PathBuf {
    manifest_dir().join("../..").join(path)
}

fn db_path(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join("jkb.db")
}

/// A new plan step in repo `t`, by uid.
fn a_step(db: &Path) -> String {
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let design = json(&["design", "create", "Mapped", "--repo", "t"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let plan = json(&[
        "design", "plan", "create", &design, "Work", "--step", "work",
    ]);
    plan["steps"][0]["uid"].as_str().unwrap().to_owned()
}

/// A plan step whose design names no repository: made in `designs/nowhere`, then moved out of
/// `designs/`, so nothing names the step's repository. A task filed under a step is homed in the
/// step's repository; under this one, as outside every repo, it falls back to `tasks/inbox` (and
/// `--backlog` to the global backlog question).
fn a_step_in_no_repo(db: &Path) -> String {
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let design = json(&["design", "create", "Loose", "--repo", "nowhere"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    jkb(db)
        .args(["ns", "mv", "designs/nowhere", "loose/nowhere"])
        .assert()
        .success();
    let plan = json(&[
        "design", "plan", "create", &design, "Work", "--step", "work",
    ]);
    plan["steps"][0]["uid"].as_str().unwrap().to_owned()
}

/// A checkout of repo `t` beside `db`, mounted at `repos/t` in it on first use: where a test adds a
/// task naming no step, so it is filed in `t`'s Open work › Inbox — outside every repo it would be
/// refused.
fn repo_t(db: &Path) -> std::path::PathBuf {
    let stem = db.file_stem().unwrap().to_string_lossy().into_owned();
    let dir = db.with_file_name(format!("{stem}-repo-t"));
    if !dir.exists() {
        std::fs::create_dir(&dir).unwrap();
        jkb(db)
            .args(["mount", "create", "repos/t", dir.to_str().unwrap()])
            .assert()
            .success();
    }
    dir
}

#[test]
fn ingest_then_query_lists_the_document() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let note = dir.path().join("note.md");
    std::fs::write(&note, "hello world knowledge base").unwrap();

    jkb(&db)
        .args(["ingest", note.to_str().unwrap(), "--ns", "docs"])
        .assert()
        .success()
        .stdout(predicate::str::contains("document"));

    jkb(&db)
        .args(["--global", "query", "kind:document"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello world"));
}

#[test]
fn task_add_and_next() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "write the docs", "!p1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("added task"));

    jkb(&db)
        .args(["--global", "task", "next"])
        .assert()
        .success()
        .stdout(predicate::str::contains("write the docs"));
}

#[test]
fn task_next_json_is_an_array() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "a task"])
        .assert()
        .success();

    jkb(&db)
        .args(["--global", "--json", "task", "next"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("["));
}

#[test]
fn task_show_prints_the_full_untruncated_body() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    // A body deliberately longer than the 80-char listing snippet, given at filing time.
    let title = "a task with a long body";
    let body = "this task body is deliberately much longer than the eighty character \
                snippet that listings show so we can prove show returns the whole thing";
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["--json", "task", "add", title, "--body", body])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let uid = v["uid"].as_str().unwrap().to_string();

    // Human form shows the full body (the tail past the 80-char snippet).
    jkb(&db)
        .args(["task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "prove show returns the whole thing",
        ));

    // JSON form carries the full content, not a snippet.
    let shown = jkb(&db)
        .args(["--json", "task", "show", &uid])
        .output()
        .unwrap();
    assert!(shown.status.success());
    let sj: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(
        sj["content"].as_str().unwrap(),
        format!("{title}\n\n{body}")
    );

    // The bare slug (without the `task:` prefix) also resolves.
    let slug = uid.strip_prefix("task:").unwrap();
    jkb(&db).args(["task", "show", slug]).assert().success();

    // An unknown uid errors.
    jkb(&db)
        .args(["task", "show", "task:does-not-exist-0000"])
        .assert()
        .failure();
}

#[test]
fn view_save_list_and_run() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "review pr"])
        .assert()
        .success();

    jkb(&db)
        .args(["view", "save", "mytasks", "kind:task"])
        .assert()
        .success()
        .stdout(predicate::str::contains("saved view mytasks"));

    jkb(&db)
        .args(["view", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("mytasks"));

    jkb(&db)
        .args(["view", "run", "mytasks"])
        .assert()
        .success()
        .stdout(predicate::str::contains("review pr"));
}

#[test]
fn search_fts_route_finds_captured_content_offline() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let note = dir.path().join("note.md");
    std::fs::write(&note, "a peculiar distinctive vocabulary term").unwrap();
    jkb(&db)
        .args(["ingest", note.to_str().unwrap(), "--ns", "docs"])
        .assert()
        .success();

    jkb(&db)
        .args(["--global", "search", "--route", "fts", "peculiar"])
        .assert()
        .success()
        .stdout(predicate::str::contains("peculiar").and(predicate::str::contains("[fts")));
}

#[test]
fn mount_and_sync_imports_files() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let repo = TempDir::new().unwrap();
    std::fs::write(repo.path().join("README.md"), "sync me please").unwrap();

    jkb(&db)
        .args([
            "mount",
            "create",
            "docs/repo",
            repo.path().to_str().unwrap(),
            "--include",
            "**/*.md",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("mounted docs/repo"));

    jkb(&db)
        .args(["sync", "docs/repo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 created"));

    jkb(&db)
        .args(["--global", "query", "kind:document"])
        .assert()
        .success()
        .stdout(predicate::str::contains("sync me"));
}

/// `jkb sync <mount>`, asserting no file failed; returns whether it exited zero, and its output.
fn sync_run(db: &Path, mount: &str) -> (bool, String) {
    let out = jkb(db).args(["sync", mount]).output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains(" 0 failed"), "{text}");
    (out.status.success(), text)
}

/// [`sync_run`], asserting it exited zero.
fn sync_ok(db: &Path, mount: &str) -> String {
    let (ok, text) = sync_run(db, mount);
    assert!(ok, "{text}");
    text
}

#[test]
fn ns_ls_shows_created_namespaces() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    // A repo the knowledge base knows, as a mount of it would make it.
    jkb(&db).args(["ns", "mk", "repos/app"]).assert().success();
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "x", "+repos/app"])
        .assert()
        .success();

    jkb(&db)
        .args(["ns", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repos"));
}

#[test]
fn undo_reverts_the_last_change() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "throwaway"])
        .assert()
        .success();

    jkb(&db)
        .args(["undo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("reverted"));
}

#[test]
fn doctor_reports_integrity_and_version() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let backup = dir.path().join("backup.db");

    jkb(&db)
        .args(["doctor", "--backup", backup.to_str().unwrap()])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("fts integrity: ok")
                .and(predicate::str::contains("schema user_version:"))
                .and(predicate::str::contains("backup written")),
        );
    assert!(backup.exists());
}

/// A store whose `items` sequence was lowered to 1, below an id it used and then deleted, as a
/// partial copy or a hand edit can leave it. Returns that id. It has no vector table.
fn lowered_sequence_store(db: &Path) -> i64 {
    let store = jkb_core::Db::open(db).unwrap();
    store
        .write_txn("t", |c, m| {
            let mut top = None;
            for i in 0..3 {
                let note = jkb_core::item::NewItem {
                    uid: format!("n:{i}"),
                    kind: "note".to_owned(),
                    content: Some(format!("note {i}")),
                    content_hash: None,
                    mime: None,
                };
                top = Some(jkb_core::item::upsert(c, m, &note)?);
            }
            let top = top.expect("three notes");
            jkb_core::item::remove(c, m, top, true)?;
            // Raw test SQL: the corruption under test, which no supported path writes.
            c.execute(
                "UPDATE sqlite_sequence SET seq = 1 WHERE name = 'items'",
                [],
            )?;
            Ok(top.get())
        })
        .unwrap()
}

/// The `items` rows of `sqlite_sequence`, in the order `SQLite` reads them.
fn item_sequence_rows(db: &Path) -> Vec<i64> {
    jkb_core::Db::open(db)
        .unwrap()
        .read(|c| {
            Ok(
                c.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'items' ORDER BY rowid")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?,
            )
        })
        .unwrap()
}

/// `jkb doctor` reports a sequence below an id already used, fails on it, and changes nothing.
#[test]
fn doctor_reports_a_lowered_item_sequence_and_leaves_it() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let top = lowered_sequence_store(&db);

    let out = jkb(&db).args(["doctor"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!(
            "item ids: the sequence (1, 1 rows) is below id {top} already used, so ids can be \
             reissued; run `jkb doctor --fix`"
        )),
        "{stdout}"
    );
    assert!(!out.status.success(), "a lowered sequence passed doctor");
    assert_eq!(
        item_sequence_rows(&db),
        [1],
        "plain doctor wrote the sequence"
    );
}

/// `jkb doctor --fix` raises the sequence on a store with NO vector table: the sweep it runs is no
/// longer skipped when there is none.
#[test]
fn doctor_fix_raises_the_item_sequence_without_a_vector_table() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let top = lowered_sequence_store(&db);

    jkb(&db)
        .args(["doctor", "--fix"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("vector index: no vector table yet").and(
                predicate::str::contains(format!("item ids: raised the sequence from 1 to {top}")),
            ),
        );
    assert_eq!(item_sequence_rows(&db), [top]);
    jkb(&db)
        .args(["doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("item ids: ok"));
}

/// `jkb index --sweep` raises it too, and says so.
#[test]
fn index_sweep_raises_the_item_sequence() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let top = lowered_sequence_store(&db);

    jkb(&db)
        .args(["index", "--sweep"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "index: raised the item id sequence from 1 to {top}"
        )));
    assert_eq!(item_sequence_rows(&db), [top]);
}

/// Make `uid` loose — its container and `parent_of` edge removed — as a build before every task
/// was filed under a plan step could leave it. The one seam to a loose task: every creator and
/// container writer now refuses one.
fn make_loose(db: &Path, uid: &str) {
    let store = jkb_core::Db::open(db).unwrap();
    let uid = uid.to_owned();
    store
        .write_txn("t", move |c, m| {
            let id = jkb_core::item::id_for_uid(c, &uid)?.expect("task");
            let parent = jkb_core::containment::parent(c, id)?.expect("a container");
            jkb_core::edge::unlink(c, m, parent, id, jkb_types::EdgeType::ParentOf)?;
            jkb_core::containment::uncontain(c, m, id).map(|_| ())
        })
        .unwrap();
}

/// `jkb doctor` exits non-zero while a task is unplanned — AFTER printing every section, the backup
/// included, so the report is not cut short — and exits 0 once it is homed.
#[test]
fn doctor_fails_on_an_unplanned_task_after_its_whole_report() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let uid = add_task(&db, "a task from before the guard");
    jkb(&db).args(["doctor"]).assert().success();

    make_loose(&db, &uid);
    let backup = dir.path().join("backup.db");
    let out = jkb(&db)
        .args(["doctor", "--backup", backup.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    for section in [
        "backup written",
        "unplanned tasks: 1 open task(s)",
        "task claims:",
        "vector index:",
        "db location:",
    ] {
        assert!(stdout.contains(section), "{section:?} missing:\n{stdout}");
    }
    assert!(stdout.contains(&uid), "{stdout}");
    assert!(stderr.contains("1 unplanned task(s)"), "{stderr}");
    assert!(backup.exists(), "the backup is still written");

    jkb(&db)
        .args(["task", "move", &uid, "--under", "step:inbox@t"])
        .assert()
        .success();
    jkb(&db)
        .args(["doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("unplanned tasks: none"));
}

/// A sync file needing attention fails `jkb doctor` too, after the whole report, and it passes once
/// the file is fixed: the exit status gates every finding the report prints as a fault, not only
/// unplanned tasks.
#[test]
fn doctor_fails_on_a_flagged_sync_file_after_its_whole_report() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let proj = dir.path().canonicalize().unwrap().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let file = proj.join("notes.md");
    std::fs::write(&file, "one\n").unwrap();
    jkb(&db)
        .args(["mount", "create", "work", proj.to_str().unwrap()])
        .assert()
        .success();
    sync_ok(&db, "work");
    jkb(&db).args(["doctor"]).assert().success();

    // A file that is not text fails its reconcile: flagged, its last good document kept.
    std::fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
    let out = jkb(&db).args(["sync", "work"]).output().unwrap();
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 failed"),
        "{out:?}"
    );

    let out = jkb(&db).args(["doctor"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    for section in [
        "sync journal: 1 file(s) need attention",
        "unplanned tasks: none",
        "task claims:",
        "vector index:",
        "db location:",
    ] {
        assert!(stdout.contains(section), "{section:?} missing:\n{stdout}");
    }
    assert!(stderr.contains("1 sync file(s) need attention"), "{stderr}");
    assert!(!stderr.contains("unplanned"), "{stderr}");

    std::fs::write(&file, "one\n").unwrap();
    sync_ok(&db, "work");
    jkb(&db)
        .args(["doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("sync journal: ok"));
}

/// A `tasks` mount as the retired serializer left it on a real store: the mount, a task bound to a
/// line of its file, and the file's journal row. Written through the library, since `jkb mount
/// create` refuses the name now. Returns the mount's file.
fn a_retired_tasks_mount(db: &Path, root: &Path, ns: &str) -> std::path::PathBuf {
    let dir = root.join(ns.replace('/', "-"));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("tasks.md");
    std::fs::write(&file, "## Plan\n- [ ] ship it ^ship\n").unwrap();
    let (ns, uri) = (ns.to_owned(), format!("file://{}", file.display()));
    let store = jkb_core::Db::open(db).unwrap();
    let backing = format!("file://{}", dir.display());
    store
        .write_txn("t", move |c, m| {
            let id = jkb_core::ns::ensure(c, m, &ns)?;
            jkb_core::mount::create(
                c,
                m,
                id,
                &backing,
                jkb_types::SyncMode::Bidirectional,
                "tasks",
                Some("**/tasks.md"),
                None,
                jkb_types::ConflictPolicy::Manual,
            )?;
            let mut spec = jkb_core::task::NewTask::new(
                format!("{uri}#ship"),
                "ship it",
                jkb_core::task::Under::inbox_of("t"),
            );
            spec.home = format!("{ns}/tasks.md/plan");
            let task = jkb_core::task::create(c, m, &spec)?;
            jkb_core::binding::set(
                c,
                m,
                task,
                &format!("{uri}#ship"),
                Some(jkb_types::SyncMode::Bidirectional),
                None,
            )?;
            jkb_core::sync_state::upsert(
                c,
                m,
                &jkb_core::sync_state::SyncStateWrite {
                    uri: &uri,
                    serializer: "tasks",
                    status: "ok",
                    last_synced_hash: None,
                    base_blob_hash: None,
                    parse_error: None,
                    quarantine_blob_hash: None,
                    document: None,
                },
            )
        })
        .unwrap();
    file
}

/// `jkb doctor` lists every mount still naming the retired serializer and fails on them; `--json`
/// carries the plan; `doctor --fix` unbinds them in one transaction it names, after which doctor
/// passes and lists none. The file on disk is never opened for writing.
#[test]
fn doctor_lists_then_fix_unbinds_tasks_mounts() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let root = dir.path().canonicalize().unwrap();
    let files = [
        a_retired_tasks_mount(&db, &root, "repos/t/old"),
        a_retired_tasks_mount(&db, &root, "repos/t/older"),
    ];
    let before: Vec<_> = files
        .iter()
        .map(|f| {
            (
                std::fs::read(f).unwrap(),
                std::fs::metadata(f).unwrap().modified().unwrap(),
            )
        })
        .collect();
    let untouched = || {
        for (f, (bytes, mtime)) in files.iter().zip(&before) {
            assert_eq!(&std::fs::read(f).unwrap(), bytes, "{}", f.display());
            assert_eq!(&std::fs::metadata(f).unwrap().modified().unwrap(), mtime);
        }
    };

    let out = jkb(&db).args(["doctor"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("retired serializer: tasks — 2 mount(s), 0 override(s), 2 bound item(s)"),
        "{stdout}"
    );
    for ns in ["repos/t/old", "repos/t/older"] {
        assert!(stdout.contains(&format!("  {ns} → file://")), "{stdout}");
    }
    assert!(stdout.contains("jkb doctor --fix unbinds them"), "{stdout}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("retired tasks serializer"),
        "{out:?}"
    );

    let out = jkb(&db).args(["--json", "doctor"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["health"]["retired"]["serializer"], "tasks", "{v}");
    assert_eq!(
        v["health"]["retired"]["mounts"].as_array().unwrap().len(),
        2,
        "{v}"
    );
    untouched();

    let out = jkb(&db).args(["doctor", "--fix"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout.contains("  unbound:"), "{stdout}");
    assert!(stdout.contains("undo with `jkb undo "), "{stdout}");
    untouched();

    let out = jkb(&db).args(["doctor"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(
        stdout.contains("retired serializers: none in use"),
        "{stdout}"
    );
    assert!(!stdout.contains("retired serializer: tasks"), "{stdout}");
    jkb(&db)
        .args(["mount", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repos/t/old").not());
    untouched();
}

/// `jkb sync` with no namespace names the retired mounts, syncs the rest and exits non-zero;
/// naming a retired mount fails with the retirement, and `jkb mount ls` marks it.
#[test]
fn jkb_sync_all_reports_retired_mounts_and_syncs_the_rest() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let root = dir.path().canonicalize().unwrap();
    let file = a_retired_tasks_mount(&db, &root, "repos/t/old");
    let docs = root.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("note.md"), "a note").unwrap();
    jkb(&db)
        .args(["mount", "create", "repos/t/docs", docs.to_str().unwrap()])
        .assert()
        .success();

    let out = jkb(&db).args(["sync"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        stdout.contains("not synced: 1 mount(s) use a retired serializer (repos/t/old)"),
        "{stdout}"
    );
    assert!(stdout.contains("sync repos/t/docs: 1 created"), "{stdout}");
    jkb(&db)
        .args(["sync", "repos/t/old"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "uses the tasks serializer, retired 2026-12-24",
        ));
    jkb(&db)
        .args(["mount", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repos/t/old  [tasks: retired]"))
        .stdout(predicate::str::contains("repos/t/docs  [document]"));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "## Plan\n- [ ] ship it ^ship\n"
    );
}

/// `jkb mount create` resolves the serializer before writing: the retired name is refused, for a new
/// mount and for a re-run over one that already names it, and nothing is written either way.
#[test]
fn mount_create_refuses_the_tasks_serializer() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let root = dir.path().canonicalize().unwrap();
    let fresh = root.join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    jkb(&db)
        .args(["mount", "create", "repos/t/fresh", fresh.to_str().unwrap()])
        .args(["--serializer", "tasks"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("the tasks serializer was retired"))
        .stderr(predicate::str::contains("Available: document"));
    jkb(&db)
        .args(["mount", "create", "repos/t/fresh", fresh.to_str().unwrap()])
        .args(["--serializer", "spec"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown serializer `spec`"));

    let file = a_retired_tasks_mount(&db, &root, "repos/t/old");
    jkb(&db)
        .args(["mount", "create", "repos/t/old"])
        .arg(file.parent().unwrap())
        .args(["--policy", "disk-wins"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("retired"));
    let mounts = jkb(&db).args(["--json", "mount", "ls"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&mounts.stdout).unwrap();
    let mounts = v.as_array().unwrap();
    assert_eq!(mounts.len(), 1, "{v}");
    assert_eq!(
        mounts[0]["conflict_policy"], "manual",
        "the re-run wrote nothing"
    );
}

/// Add a task via the CLI and return its minted uid (`--json` emits `{uid}`).
fn add_task(db: &Path, text: &str) -> String {
    let out = jkb(db)
        .current_dir(repo_t(db))
        .args(["--json", "task", "add", text])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    v["uid"].as_str().unwrap().to_string()
}

/// Read one task's `status` via `task show --json`.
fn task_status(db: &Path, uid: &str) -> String {
    let out = jkb(db)
        .args(["--json", "task", "show", uid])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    v["status"].as_str().unwrap_or("").to_string()
}

/// `jkb task board`: the repo you are in by default, one block per stage with each task's line, the
/// filters, and `--json` as the op answers; a move is `jkb workflow fire --from`, which refuses a
/// stage the task has left.
#[test]
fn task_board_lists_by_stage_filters_and_moves_through_workflow_fire() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let a = add_task(&db, "Write the board !p1");
    let b = add_task(&db, "Draw the cards");
    jkb(&db)
        .args(["workflow", "fire", &b, "submit_design", "--from", "design"])
        .assert()
        .success();

    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "board"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("t — 2 task(s)"), "{text}");
    let design = text.find("\ndesign (1)").expect(&text);
    let review = text.find("\ndesign_review (1)").expect(&text);
    assert!(design < review, "{text}");
    assert!(text.contains(&format!("!p1 {a} Write the board")), "{text}");
    assert!(text.contains("next: designer"), "{text}");
    assert!(
        text.contains("jkb workflow fire <uid> <event> --from <phase>"),
        "{text}"
    );

    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let all = json(&["task", "board", "--repo", "t"]);
    assert_eq!(all["repo"], "t");
    assert_eq!(all["total"], 2, "{all}");
    assert_eq!(
        all["cards"][0]["hold"]["uid"].as_str(),
        Some(a.as_str()),
        "the queue's order: {all}"
    );
    let unclaimed = json(&["task", "board", "--all-repos", "--unclaimed"]);
    assert!(unclaimed["repo"].is_null());
    assert_eq!(unclaimed["total"], 2);
    assert_eq!(
        json(&["task", "board", "--repo", "t", "--claimed"])["total"],
        0
    );
    assert_eq!(
        json(&["task", "board", "--repo", "t", "--no-plan"])["total"],
        0,
        "both are in Open work's plan"
    );
    assert_eq!(
        json(&[
            "task",
            "board",
            "--repo",
            "t",
            "--strategy",
            "design-reviewed@3"
        ])["total"],
        2
    );

    // A fire from a stage the task has left changes nothing and says so.
    let out = jkb(&db)
        .args([
            "--json", "workflow", "fire", &b, "cancel", "--from", "design",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "a refusal fails: {out:?}");
    let stale: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(stale["moved"], false, "{stale}");
    assert_eq!(stale["phase"], "design_review", "{stale}");
    assert!(
        stale["refusal"]
            .as_str()
            .unwrap()
            .contains("no longer in `design`"),
        "{stale}"
    );
    jkb(&db)
        .args(["task", "board", "--plan", "plan:x", "--no-plan"])
        .assert()
        .failure();
}

#[test]
fn task_set_status_priority_due_roundtrips_and_is_undoable() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let uid = add_task(&db, "editable task");

    jkb(&db)
        .args([
            "task",
            "set",
            &uid,
            "--status",
            "in_progress",
            "--priority",
            "2",
            "--due",
            "2026-08-01",
        ])
        .assert()
        .success();
    assert_eq!(task_status(&db, &uid), "in_progress");

    // The last mutation (set due) is undoable like any other write.
    jkb(&db).args(["undo"]).assert().success();
}

/// `jkb undo` after `jkb task set --status` puts the status back. It used to reach past the
/// status change, which it could not invert, and revert the task's creation instead — deleting
/// the task and reporting success.
#[test]
fn undo_after_a_status_change_restores_the_status_rather_than_deleting_the_task() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let uid = add_task(&db, "a task whose status is undone");

    jkb(&db)
        .args(["task", "set", &uid, "--status", "in_progress"])
        .assert()
        .success();
    jkb(&db).args(["undo"]).assert().success();

    assert_eq!(
        task_status(&db, &uid),
        "open",
        "undo did not restore the status (task_status also fails if the task was deleted)"
    );
}

#[test]
fn task_set_blocked_status_is_rejected() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let uid = add_task(&db, "a task");
    jkb(&db)
        .args(["task", "set", &uid, "--status", "blocked"])
        .assert()
        .failure();
}

#[test]
fn task_depend_excludes_from_frontier_and_refuses_cycles() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let a = add_task(&db, "task a");
    let b = add_task(&db, "task b");

    // a depends_on b → a drops out of the ready frontier, b remains.
    jkb(&db).args(["task", "depend", &a, &b]).assert().success();
    let out = jkb(&db)
        .args(["--global", "--json", "task", "next"])
        .output()
        .unwrap();
    let arr: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let uids: Vec<&str> = arr
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["uid"].as_str().unwrap())
        .collect();
    assert!(uids.contains(&b.as_str()));
    assert!(!uids.contains(&a.as_str()));

    // b depends_on a would close a cycle a→b→a: refused by the cycle guard.
    jkb(&db).args(["task", "depend", &b, &a]).assert().failure();

    // Detaching the dependency returns a to the frontier.
    jkb(&db)
        .args(["task", "undepend", &a, &b])
        .assert()
        .success();
    jkb(&db)
        .args(["--global", "task", "next"])
        .assert()
        .success()
        .stdout(predicate::str::contains("task a"));
}

#[test]
fn task_tag_add_and_remove_roundtrip() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let uid = add_task(&db, "taggable");
    add_task(&db, "untouched");

    jkb(&db)
        .args(["task", "tag", "add", &uid, "size=small"])
        .assert()
        .success();
    // Filtering the frontier by the tag finds it, and only it. (`tag:` is the query DSL's spelling;
    // `#size=small` is quick-add's, and here it is a full-text word, which FTS5 rejects. This step used `#` and still
    // passed while the frontier dropped every predicate but scope and tags: unfiltered, the frontier
    // held the tagged task anyway.)
    jkb(&db)
        .args(["--global", "task", "next", "tag:size=small"])
        .assert()
        .success()
        .stdout(predicate::str::contains("taggable"))
        .stdout(predicate::str::contains("untouched").not());

    jkb(&db)
        .args(["task", "tag", "rm", &uid, "size=small"])
        .assert()
        .success();
    jkb(&db)
        .args(["--global", "task", "next", "tag:size=small"])
        .assert()
        .success()
        .stdout(predicate::str::contains("taggable").not());
    // A malformed tag is rejected.
    jkb(&db)
        .args(["task", "tag", "add", &uid, "nofacet"])
        .assert()
        .failure();
}

#[test]
fn task_place_and_bind_are_orthogonal() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let uid = add_task(&db, "placeable");

    // A reference mirror under a repo namespace makes the task visible when scoped there.
    jkb(&db)
        .args(["task", "place", &uid, "repos/app/backend"])
        .assert()
        .success();
    jkb(&db)
        .args(["task", "next", "ns:repos/app/**"])
        .assert()
        .success()
        .stdout(predicate::str::contains("placeable"));

    // Binding is the other axis: a task is managed, and `--managed` is the one binding left to ask
    // for (it detaches a stray file binding); asking for none is refused.
    jkb(&db)
        .args(["task", "bind", &uid, "--managed"])
        .assert()
        .success();
    jkb(&db)
        .args(["task", "bind", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains("pass --managed"));
}

/// `jkb task show` names who holds a claim, in both forms, and says nothing of one on an unclaimed
/// task.
#[test]
fn task_show_names_the_claimant_in_both_forms() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let uid = add_task(&db, "held");
    let show_json = |uid: &str| -> serde_json::Value {
        let out = jkb(&db)
            .args(["--json", "task", "show", uid])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // Unclaimed: a null `claim` and no `claimed:` line.
    assert!(show_json(&uid)["claim"].is_null(), "{}", show_json(&uid));
    jkb(&db)
        .args(["task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("claimed:").not());

    jkb(&db)
        .args(["task", "claim", &uid, "--owner", "agent:ext-9"])
        .assert()
        .success();
    let claim = &show_json(&uid)["claim"];
    assert_eq!(claim["owner"], "agent:ext-9", "{claim}");
    assert_eq!(claim["agent"], "ext-9", "{claim}");
    assert!(claim["claimed_at"].is_string(), "{claim}");
    jkb(&db)
        .args(["task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "claimed:   agent:ext-9 · agent ext-9 · since ",
        ));

    // A process owner names no agent or session: the line is the owner and when.
    let other = add_task(&db, "held by a process");
    jkb(&db)
        .args(["task", "claim", &other, "--owner", "host:1234"])
        .assert()
        .success();
    let claim = &show_json(&other)["claim"];
    assert_eq!(claim["owner"], "host:1234", "{claim}");
    assert!(
        claim.get("agent").is_none() && claim.get("sessions").is_none(),
        "{claim}"
    );
    jkb(&db)
        .args(["task", "show", &other])
        .assert()
        .success()
        .stdout(predicate::str::contains("claimed:   host:1234 · since "));

    // Released, the claim is gone from both forms again.
    jkb(&db)
        .args(["task", "release", &other, "--owner", "host:1234"])
        .assert()
        .success();
    assert!(show_json(&other)["claim"].is_null());
    jkb(&db)
        .args(["task", "show", &other])
        .assert()
        .success()
        .stdout(predicate::str::contains("claimed:").not());
}

#[test]
fn task_claim_flips_status_and_excludes_from_frontier() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let uid = add_task(&db, "claimable");

    // Claim with an explicit owner: the task becomes in_progress and leaves the frontier.
    jkb(&db)
        .args(["task", "claim", &uid, "--owner", "host:1234"])
        .assert()
        .success()
        .stdout(predicate::str::contains("in_progress"));
    assert_eq!(task_status(&db, &uid), "in_progress");
    jkb(&db)
        .args(["--global", "task", "next"])
        .assert()
        .success()
        .stdout(predicate::str::contains("claimable").not());

    // Release returns it to the frontier (status stays in_progress, claim cleared).
    jkb(&db)
        .args(["task", "release", &uid, "--owner", "host:1234"])
        .assert()
        .success();
    jkb(&db)
        .args(["--global", "task", "next"])
        .assert()
        .success()
        .stdout(predicate::str::contains("claimable"));
}

#[test]
fn doctor_reclaims_orphaned_claims_but_keeps_live_ones() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let dead = add_task(&db, "dead owner task");
    let live = add_task(&db, "live owner task");

    // `dead` is claimed by a non-existent pid; `live` by this test process (alive during
    // the doctor run). host:<pid> is the liveness-checkable owner id format.
    let live_owner = format!("host:{}", std::process::id());
    jkb(&db)
        .args(["task", "claim", &dead, "--owner", "host:4294967290"])
        .assert()
        .success();
    jkb(&db)
        .args(["task", "claim", &live, "--owner", &live_owner])
        .assert()
        .success();

    // A bare doctor run reports the orphaned claim (dead owner) and touches nothing.
    jkb(&db)
        .args(["doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("orphaned").and(predicate::str::contains("dead owner")));

    // `--fix` clears the orphaned claim; the live owner's claim is retained.
    jkb(&db)
        .args(["doctor", "--fix"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cleared 1 orphaned claim"));

    // The reclaimed task returns to the frontier; the live-owned one stays out.
    let out = jkb(&db)
        .args(["--global", "--json", "task", "next"])
        .output()
        .unwrap();
    let arr: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let uids: Vec<&str> = arr
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["uid"].as_str().unwrap())
        .collect();
    assert!(uids.contains(&dead.as_str()));
    assert!(!uids.contains(&live.as_str()));
}

#[test]
fn task_reclaim_keeps_named_owner_and_clears_dead_ones() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let dead = add_task(&db, "dead owner task");
    let kept = add_task(&db, "kept owner task");

    // `dead` is owned by a non-existent pid; `kept` by a string owner we will --keep
    // (its pid is unparseable/dead, so only --keep preserves it).
    jkb(&db)
        .args(["task", "claim", &dead, "--owner", "host:4294967290"])
        .assert()
        .success();
    jkb(&db)
        .args(["task", "claim", &kept, "--owner", "swarm-run-xyz"])
        .assert()
        .success();

    jkb(&db)
        .args(["task", "reclaim", "--keep", "swarm-run-xyz"])
        .assert()
        .success()
        .stdout(predicate::str::contains("reclaimed 1 of 2"));

    // The kept owner's task stays out of the frontier; the dead one returns.
    let out = jkb(&db)
        .args(["--global", "--json", "task", "next"])
        .output()
        .unwrap();
    let arr: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let uids: Vec<&str> = arr
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["uid"].as_str().unwrap())
        .collect();
    assert!(uids.contains(&dead.as_str()));
    assert!(!uids.contains(&kept.as_str()));
}

#[test]
fn service_print_emits_a_unit_referencing_the_watcher() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    // `service print` is a dry run — it writes nothing, just emits the unit that runs
    // `sync --watch`. Works on macOS (launchd) and Linux (systemd).
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        jkb(&db)
            .args(["service", "print"])
            .assert()
            .success()
            .stdout(predicate::str::contains("--watch"));
    }
}

#[test]
fn sync_with_no_mounts_is_a_clean_noop() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .args(["sync"])
        .assert()
        .success()
        .stdout(predicate::str::contains("no mounts configured"));
}

#[test]
fn help_advertises_the_mcp_subcommand() {
    // `mcp` now launches the stdio server (covered by jkb-mcp's own tests); here we
    // just confirm the CLI advertises it rather than blocking a test on stdio I/O.
    //
    // Through the fixture, not a bare `cargo_bin`. It was the one `jkb` spawn in this file
    // inheriting the developer's whole git environment, and it bought that with an entry in
    // `NOT_REPO_AWARE` — an exemption that keys on the ENCLOSING FUNCTION, so it would have
    // covered any spawn later added to this body, and whose stated reason ("clap exits inside
    // `parse()` before `run()`") nothing checks. One line of isolation costs less than an
    // allowlist entry that has to stay true.
    let tmp = TempDir::new().unwrap();
    jkb(&tmp.path().join("help.db"))
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("mcp"));
}

#[test]
fn index_on_empty_kb_has_nothing_to_embed() {
    // An empty KB has no content items, so `index` short-circuits before touching the
    // embedder — deterministic regardless of whether ollama is running (this suite is
    // ollama-independent). The live embed path is exercised manually / by jkb-ingest.
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .arg("index")
        .assert()
        .success()
        .stdout(predicate::str::contains("nothing to embed"));
}

// ---- task homing (design D26) ---------------------------------------------

#[test]
fn task_add_explicit_placement_sets_home() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "explicit home task", "+projects/alpha"])
        .assert()
        .success();

    // The first `+<ns>` is the Primary home; there is no forced `tasks/inbox` placement.
    jkb(&db)
        .args(["--global", "query", "kind:task", "ns:projects/alpha"])
        .assert()
        .success()
        .stdout(predicate::str::contains("explicit home task"));
    jkb(&db)
        .args(["--global", "query", "kind:task", "ns:tasks/inbox"])
        .assert()
        .success()
        .stdout(predicate::str::contains("explicit home task").not());
}

#[test]
fn task_add_backlog_outside_repo_errors() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    // No ambient repo and no step: refused before the backlog question, saying how to name a step.
    jkb(&db)
        .args(["task", "add", "orphan backlog", "--backlog"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("outside a mounted repo"))
        .stderr(predicate::str::contains("--under <sprint>"));
    // With a step naming no repository, the question is reached; stdin is not a TTY → the global
    // fallback is declined. (Under a repository's step, the task goes to that repository's
    // backlog, and nothing is asked.)
    let step = a_step_in_no_repo(&db);
    jkb(&db)
        .args([
            "task",
            "add",
            "orphan backlog",
            "--backlog",
            "--under",
            &step,
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--backlog needs an ambient repo"));
}

/// Mount `repo_dir` at namespace `ns` so tasks added from inside it home under `tasks/<ns>`.
fn mount_repo(db: &Path, ns: &str, repo_dir: &Path) {
    jkb(db)
        .args(["mount", "create", ns, repo_dir.to_str().unwrap()])
        .assert()
        .success();
}

#[test]
fn task_add_in_repo_homes_per_repo_inbox_and_mirror() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let repo = dir.path().join("myrepo");
    std::fs::create_dir(&repo).unwrap();
    mount_repo(&db, "repos/proj", &repo);

    jkb(&db)
        .current_dir(&repo)
        .args(["task", "add", "in repo task"])
        .assert()
        .success();

    // Primary home at the per-repo inbox, and mirrored into the global inbox (D26.3).
    jkb(&db)
        .args([
            "--global",
            "query",
            "kind:task",
            "ns:tasks/repos/proj/inbox",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("in repo task"));
    jkb(&db)
        .args(["--global", "query", "kind:task", "ns:tasks/inbox"])
        .assert()
        .success()
        .stdout(predicate::str::contains("in repo task"));
}

#[test]
fn task_add_backlog_in_repo_homes_per_repo_backlog_no_mirror() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let repo = dir.path().join("myrepo");
    std::fs::create_dir(&repo).unwrap();
    mount_repo(&db, "repos/proj", &repo);

    jkb(&db)
        .current_dir(&repo)
        .args(["task", "add", "repo backlog item", "--backlog"])
        .assert()
        .success();

    jkb(&db)
        .args([
            "--global",
            "query",
            "kind:task",
            "ns:tasks/repos/proj/.backlog",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("repo backlog item"));
    // A backlog is per-repo: not mirrored into the global inbox.
    jkb(&db)
        .args(["--global", "query", "kind:task", "ns:tasks/inbox"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repo backlog item").not());
}

#[test]
fn task_next_scopes_to_the_repo_task_tree() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let repo = dir.path().join("myrepo");
    std::fs::create_dir(&repo).unwrap();
    mount_repo(&db, "repos/proj", &repo);

    // A purely-global task — added outside every repo under a step naming no repository, so it is
    // homed at `tasks/inbox` — and a repo-scoped task.
    let step = a_step_in_no_repo(&db);
    jkb(&db)
        .args(["task", "add", "global only task", "--under", &step])
        .assert()
        .success()
        .stdout(predicate::str::contains("at tasks/inbox"));
    jkb(&db)
        .current_dir(&repo)
        .args(["task", "add", "repo scoped task"])
        .assert()
        .success();

    // `task next` from inside the repo defaults to `tasks/repos/proj/**`.
    jkb(&db)
        .current_dir(&repo)
        .args(["task", "next"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repo scoped task"))
        .stdout(predicate::str::contains("global only task").not());
}

#[test]
fn task_unplace_removes_mirror_but_keeps_the_home() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    // Add a task (homed at tasks/repos/t/inbox, mirrored at tasks/inbox) and mirror it under
    // proj/mirror too.
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "unplace target"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    // "added task <uid> (item N)"
    let uid = stdout.split_whitespace().nth(2).unwrap().to_string();

    jkb(&db)
        .args(["task", "place", &uid, "proj/mirror"])
        .assert()
        .success();
    jkb(&db)
        .args(["--global", "query", "kind:task", "ns:proj/mirror"])
        .assert()
        .success()
        .stdout(predicate::str::contains("unplace target"));

    // Unplace the proj/mirror mirror: it goes, the home and its tasks/inbox mirror stay.
    jkb(&db)
        .args(["task", "unplace", &uid, "proj/mirror"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 mirror"));
    jkb(&db)
        .args(["--global", "query", "kind:task", "ns:proj/mirror"])
        .assert()
        .success()
        .stdout(predicate::str::contains("unplace target").not());
    jkb(&db)
        .args(["--global", "query", "kind:task", "ns:tasks/inbox"])
        .assert()
        .success()
        .stdout(predicate::str::contains("unplace target"));
}

/// A task is always managed: `task add` says nothing of a synced binding, and `--sync` and
/// `--managed` are gone from it.
#[test]
fn task_add_is_always_managed_and_sync_is_gone() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "plain managed", "+proj/x"])
        .assert()
        .success()
        .stdout(predicate::str::contains("synced binding").not());
    for flag in ["--sync", "--managed"] {
        jkb(&db)
            .current_dir(repo_t(&db))
            .args(["task", "add", "a flag", "+proj/x", flag])
            .assert()
            .failure()
            .stderr(predicate::str::contains("unexpected argument"));
    }
}

/// A task added under a namespace a retired `tasks` mount still covers is managed, not filed into
/// that mount's file — before `jkb doctor --fix` and after it.
#[test]
fn task_add_under_a_formerly_mounted_home_is_managed() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let root = dir.path().canonicalize().unwrap();
    let file = a_retired_tasks_mount(&db, &root, "repos/t/old");
    let binding_of = |uid: &str| {
        let uid = uid.to_owned();
        jkb_core::Db::open(&db)
            .unwrap()
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &uid)?.expect("the task");
                jkb_core::binding::get(c, id)
            })
            .unwrap()
            .map(|b| b.uri)
    };
    for fix in [false, true] {
        if fix {
            jkb(&db).args(["doctor", "--fix"]).assert().success();
        }
        let out = jkb(&db)
            .current_dir(repo_t(&db))
            .args([
                "--json",
                "task",
                "add",
                "homed under it +repos/t/old/tasks.md/plan",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let uid = v["uid"].as_str().unwrap().to_owned();
        assert_eq!(
            binding_of(&uid).as_deref(),
            Some("managed:"),
            "fix={fix}: {v}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "## Plan\n- [ ] ship it ^ship\n"
    );
}

// ---- ls + item show (UI read surface, design D31) --------------------------

#[test]
fn ls_lists_children_and_hides_terminal_tasks() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "alpha task", "+proj/x"])
        .assert()
        .success();
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "beta task", "+proj/x"])
        .assert()
        .success();

    // Root: the `proj` namespace appears, flagged as having children.
    jkb(&db)
        .args(["ls", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"ref\": \"proj\""))
        .stdout(predicate::str::contains("\"has_children\": true"));

    // Its child namespace `proj/x` holds the two tasks as leaves.
    jkb(&db)
        .args(["ls", "proj/x", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("alpha task"))
        .stdout(predicate::str::contains("beta task"))
        .stdout(predicate::str::contains("\"kind\": \"task\""));

    // A completed task is hidden by default, revealed with --all.
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "gamma task", "+proj/y"])
        .output()
        .unwrap();
    let uid = String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .nth(2)
        .unwrap()
        .to_string();
    jkb(&db)
        .args(["task", "set", &uid, "--status", "done"])
        .assert()
        .success();
    jkb(&db)
        .args(["ls", "proj/y", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gamma task").not());
    jkb(&db)
        .args(["ls", "proj/y", "--all", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gamma task"));
}

#[test]
fn item_show_bounds_the_preview() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    // 500 characters: a one-letter title, the blank line, and the body.
    let long = "x".repeat(497);
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "x", "--body", &long])
        .output()
        .unwrap();
    let uid = String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .nth(2)
        .unwrap()
        .to_string();

    jkb(&db)
        .args(["item", "show", &uid, "--preview", "10", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"content_chars\": 500"))
        .stdout(predicate::str::contains("\"preview_truncated\": true"));
}

#[test]
fn item_edit_replaces_content() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "before edit"])
        .output()
        .unwrap();
    let uid = String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .nth(2)
        .unwrap()
        .to_string();

    jkb(&db)
        .args(["item", "edit", &uid, "after edit"])
        .assert()
        .success();
    jkb(&db)
        .args(["item", "show", &uid, "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("after edit"))
        .stdout(predicate::str::contains("before edit").not());
}

#[test]
fn ls_sorts_namespaces_first_then_tasks_by_priority() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "low pri", "+proj", "!p3"])
        .assert()
        .success();
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "high pri", "+proj", "!p1"])
        .assert()
        .success();
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "child ns task", "+proj/sub"])
        .assert()
        .success();

    // Order: namespace `sub` first, then the p1 task, then the p3 task.
    let out = jkb(&db).args(["ls", "proj", "--json"]).output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let sub = stdout.find("\"sub\"").unwrap();
    let high = stdout.find("high pri").unwrap();
    let low = stdout.find("low pri").unwrap();
    assert!(sub < high, "namespace should sort before tasks");
    assert!(high < low, "higher-priority task should sort first");
}

#[test]
fn query_count_reports_the_number_of_matches() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "one", "+proj"])
        .assert()
        .success();
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "two", "+proj"])
        .assert()
        .success();

    jkb(&db)
        .args(["--global", "query", "kind:task", "--count"])
        .assert()
        .success()
        .stdout(predicate::str::contains("2"));
    jkb(&db)
        .args(["--global", "query", "kind:task", "--count", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"count\":2"));
}

#[test]
fn mount_ls_lists_mounts() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let repo = TempDir::new().unwrap();
    jkb(&db)
        .args([
            "mount",
            "create",
            "repos/x/docs",
            repo.path().to_str().unwrap(),
        ])
        .assert()
        .success();
    jkb(&db)
        .args(["mount", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repos/x/docs"));
    jkb(&db)
        .args(["mount", "ls", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"namespace\": \"repos/x/docs\""));
}

#[test]
fn ns_rm_refuses_nonempty_and_removes_empty() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "tmp task", "+proj/tmp"])
        .output()
        .unwrap();
    let uid = String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .nth(2)
        .unwrap()
        .to_string();

    // Non-empty namespace is refused.
    jkb(&db)
        .args(["ns", "rm", "proj/tmp"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("placement"));

    // Re-home the task elsewhere, emptying proj/tmp, then rm succeeds.
    jkb(&db)
        .args(["task", "place", &uid, "proj/other", "--home"])
        .assert()
        .success();
    jkb(&db).args(["ns", "rm", "proj/tmp"]).assert().success();
    jkb(&db)
        .args(["ns", "ls", "proj"])
        .assert()
        .success()
        .stdout(predicate::str::contains("tmp").not());
}

#[test]
fn task_mirror_symlinks_repo_tasks_under_tasks() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    // A repo the knowledge base knows, as a mount of it would make it.
    jkb(&db).args(["ns", "mk", "repos/jkb"]).assert().success();
    // A task homed outside tasks/ (repo content) is auto-mirrored under tasks/ on create.
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "repo task", "+repos/jkb/openspec/x"])
        .assert()
        .success();
    jkb(&db)
        .args(["--global", "query", "kind:task", "ns:tasks/jkb/openspec/x"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repo task"));
    // Its real home stays under repos/.
    jkb(&db)
        .args(["--global", "query", "kind:task", "ns:repos/jkb/openspec/x"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repo task"));
    // A tasks/-homed task isn't mirrored; `task mirror` finds nothing new.
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "inbox task", "+tasks/jkb/.backlog"])
        .assert()
        .success();
    jkb(&db)
        .args(["task", "mirror"])
        .assert()
        .success()
        .stdout(predicate::str::contains("0 tasks/ mirror"));
}

#[test]
fn ns_mk_scaffolds_roots_and_is_idempotent() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    // Create several roots at once (the setup-script scaffold).
    jkb(&db)
        .args([
            "ns",
            "mk",
            "repos",
            "tasks",
            "media",
            "references",
            "memory",
        ])
        .assert()
        .success();
    jkb(&db)
        .args(["ns", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repos").and(predicate::str::contains("media")));
    // Re-running is a no-op success (idempotent), including a nested path.
    jkb(&db)
        .args(["ns", "mk", "repos", "media/transcripts"])
        .assert()
        .success();
    jkb(&db)
        .args(["ns", "ls", "media"])
        .assert()
        .success()
        .stdout(predicate::str::contains("media/transcripts"));
}

#[test]
fn grep_is_literal_scoped_and_exit_coded() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "buy a 6-inch pipe", "+proj/hw"])
        .assert()
        .success();
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "write the DESIGN doc", "+proj/docs"])
        .assert()
        .success();

    // Literal match, scoped, exit 0, prints uid:line:text.
    jkb(&db)
        .args(["grep", "pipe", "proj"])
        .assert()
        .success()
        .stdout(predicate::str::contains(":1:buy a 6-inch pipe"));
    // Case-sensitive by default: lowercase "design" misses the uppercase title.
    jkb(&db).args(["grep", "design", "proj"]).assert().code(1);
    // -i makes it match; -l prints only the uid (no `:line:` body).
    jkb(&db)
        .args(["grep", "-i", "design", "proj", "-l"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("task:write-the-design-doc")
                .and(predicate::str::contains(":1:").not()),
        );
    // -c counts matching items.
    jkb(&db)
        .args(["grep", "-c", "pipe", "proj"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1"));
    // No match anywhere → exit 1.
    jkb(&db)
        .args(["--global", "grep", "zzznope"])
        .assert()
        .code(1);
    // A scope with no match → exit 1 (pipe is under proj/hw, not proj/docs).
    jkb(&db)
        .args(["grep", "pipe", "proj/docs"])
        .assert()
        .code(1);
}

#[test]
fn ls_long_and_recursive() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "alpha task", "+proj/a"])
        .assert()
        .success();
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "beta task", "+proj/b"])
        .assert()
        .success();

    // -l shows kind + location + label.
    jkb(&db)
        .args(["--global", "ls", "proj/a", "-l"])
        .assert()
        .success()
        .stdout(predicate::str::contains("task").and(predicate::str::contains("alpha task")));
    // -R flattens the subtree so both leaf tasks appear from the root.
    jkb(&db)
        .args(["--global", "ls", "proj", "-R"])
        .assert()
        .success()
        .stdout(predicate::str::contains("alpha task").and(predicate::str::contains("beta task")));
}

#[test]
fn cat_prints_raw_body() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "cat me", "+proj/x"])
        .assert()
        .success();
    let out = jkb(&db)
        .args(["grep", "cat me", "proj", "-l"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let uid = String::from_utf8(out).unwrap();
    jkb(&db)
        .args(["cat", uid.trim()])
        .assert()
        .success()
        .stdout(predicate::str::contains("cat me"));
    jkb(&db).args(["cat", "task:nope"]).assert().failure();
}

#[test]
fn tree_find_recent_stat_guide() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "alpha task", "+proj/a"])
        .assert()
        .success();
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "beta task", "+proj/b"])
        .assert()
        .success();

    // tree: both leaf namespaces appear under the root.
    jkb(&db)
        .args(["--global", "tree", "proj"])
        .assert()
        .success()
        .stdout(predicate::str::contains("├─").and(predicate::str::contains("alpha task")));

    // find: structured filter by kind (and it's the typed complement to grep).
    jkb(&db)
        .args(["--global", "find", "proj", "--kind", "task"])
        .assert()
        .success()
        .stdout(predicate::str::contains("alpha task").and(predicate::str::contains("beta task")));
    // find with a non-matching status yields nothing but still succeeds.
    jkb(&db)
        .args(["--global", "find", "proj", "--status", "done"])
        .assert()
        .success();

    // recent: newest first — beta (added later) precedes alpha in the output.
    let out = jkb(&db)
        .args(["--global", "recent", "proj"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(out).unwrap();
    assert!(text.find("beta task").unwrap() < text.find("alpha task").unwrap());

    // stat: compact metadata, no body dump.
    let uid = String::from_utf8(
        jkb(&db)
            .args(["grep", "beta", "proj", "-l"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    jkb(&db)
        .args(["stat", uid.trim()])
        .assert()
        .success()
        .stdout(predicate::str::contains("kind:").and(predicate::str::contains("proj/b")));

    // guide: prints the cheat-sheet.
    jkb(&db)
        .args(["guide"])
        .assert()
        .success()
        .stdout(predicate::str::contains("agent quickstart"));
}

#[test]
fn find_guards_unscoped_and_tree_bounds_depth() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    // A deep chain a/b/c/d/e/f so the default tree depth elides the bottom.
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "deep", "+a/b/c/d/e/f"])
        .assert()
        .success();

    // Unfiltered, unscoped, global `find` refuses rather than dumping the whole KB.
    jkb(&db)
        .args(["--global", "find"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("would list the entire KB"));
    // Any filter makes it fine.
    jkb(&db)
        .args(["--global", "find", "--kind", "task"])
        .assert()
        .success();
    // A path makes it fine.
    jkb(&db).args(["--global", "find", "a"]).assert().success();

    // Default-depth tree elides the deepest folder with `…`; --depth reveals it.
    jkb(&db)
        .args(["--global", "tree", "a"])
        .assert()
        .success()
        .stdout(predicate::str::contains("…").and(predicate::str::contains("deep").not()));
    jkb(&db)
        .args(["--global", "tree", "a", "--depth", "9"])
        .assert()
        .success()
        .stdout(predicate::str::contains("deep"));
}

/// Pull the first `uid` out of a `--json` command's output.
fn uid_from(assert: &assert_cmd::assert::Assert) -> String {
    let out = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("expected JSON, got {out:?}: {e}"));
    let uid = match &v {
        serde_json::Value::Array(items) => items
            .first()
            .and_then(|i| i.get("uid"))
            .and_then(serde_json::Value::as_str),
        other => other.get("uid").and_then(serde_json::Value::as_str),
    };
    uid.unwrap_or_else(|| panic!("no uid in {out}")).to_owned()
}

/// The investigation surface, driven exactly as an agent would: create, record a dead end,
/// read the three buckets, check anti-retread, and walk the graph.
#[test]
#[allow(clippy::too_many_lines)] // one investigation driven end to end over the CLI
fn an_investigation_runs_end_to_end_over_the_cli() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    // No investigations yet — the empty listing names the available strategies rather than
    // leaving an agent guessing.
    jkb(&db).args(["inv", "ls"]).assert().success().stdout(
        predicate::str::contains("debugging").and(predicate::str::contains("conjecture-attack")),
    );

    // An unknown strategy is rejected with the list, not silently created untyped.
    jkb(&db)
        .args(["--global", "inv", "new", "evolutionary-search", "hunt"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown investigation type"));

    // Create one. Outside a repo it homes at `memory/<name>`.
    jkb(&db)
        .args([
            "--global",
            "inv",
            "new",
            "debugging",
            "flaky",
            "--goal",
            "sync flakes on a clean tree",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("memory/flaky"));

    let goal = uid_from(
        &jkb(&db)
            .args(["--json", "inv", "frontier", "memory/flaky"])
            .assert()
            .success(),
    );

    // The verbs come from the descriptor, so `jkb inv verbs` is self-documenting.
    jkb(&db)
        .args(["inv", "verbs", "memory/flaky"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hypothesize").and(predicate::str::contains("rule-out")));

    // A verb from the other strategy is refused, listing the ones that exist.
    jkb(&db)
        .args(["inv", "do", "memory/flaky", "family", "flow formulations"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "is not a verb of the `debugging` strategy",
        ));

    // Two hypotheses; kill one.
    let dead = uid_from(
        &jkb(&db)
            .args([
                "--json",
                "inv",
                "do",
                "memory/flaky",
                "hypothesize",
                "mtime granularity",
                "--on",
                &goal,
            ])
            .assert()
            .success(),
    );
    let live = uid_from(
        &jkb(&db)
            .args([
                "--json",
                "inv",
                "do",
                "memory/flaky",
                "hypothesize",
                "hash read before flush",
                "--on",
                &goal,
            ])
            .assert()
            .success(),
    );
    jkb(&db)
        .args([
            "inv",
            "do",
            "memory/flaky",
            "refute",
            "mtimes differ by 4ms",
            "--on",
            &dead,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("target resolution -> dead_end"));

    // The tombstones bucket shows the dead end AND why it died.
    jkb(&db)
        .args(["inv", "tombstones", "memory/flaky"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains(dead.clone())
                .and(predicate::str::contains("refutes by"))
                .and(predicate::str::contains("4ms")),
        );

    // …and it is gone from the frontier, while the live hypothesis remains.
    jkb(&db)
        .args(["inv", "frontier", "memory/flaky"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains(live.clone())
                .and(predicate::str::contains(dead.clone()).not()),
        );

    // Weighted evidence, read back itemized.
    jkb(&db)
        .args([
            "inv",
            "do",
            "memory/flaky",
            "support",
            "fsync makes 200 runs pass",
            "--on",
            &live,
            "--weight",
            "3",
        ])
        .assert()
        .success();
    jkb(&db)
        .args(["inv", "evidence", &live])
        .assert()
        .success()
        .stdout(predicate::str::contains("balance +3.00"));

    // Anti-retread before working the live hypothesis: its refuted sibling surfaces.
    jkb(&db)
        .args(["inv", "retread", &live, "--depth", "2"])
        .assert()
        .success()
        .stdout(predicate::str::contains(dead.clone()));

    // `jkb related` walks the graph — the goal's inbound edges reach both hypotheses.
    jkb(&db)
        .args(["related", &goal, "--direction", "in"])
        .assert()
        .success()
        .stdout(predicate::str::contains(live.clone()).and(predicate::str::contains(dead.clone())));
    // An unknown edge type is rejected with the vocabulary.
    jkb(&db)
        .args(["related", &goal, "--edge", "nope"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown edge type"));

    // The digest renders all three buckets and is written as one reflection unit.
    jkb(&db)
        .args(["inv", "digest", "memory/flaky"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("## Frontier")
                .and(predicate::str::contains("## Tombstones"))
                .and(predicate::str::contains("Acceptance: not met")),
        );
    jkb(&db)
        .args(["--global", "--json", "query", "kind:reflection"])
        .assert()
        .success()
        .stdout(predicate::str::contains("digest"));

    // A dead end is retained, not deleted: `stat` still finds it, resolution and all.
    jkb(&db)
        .args(["stat", &dead])
        .assert()
        .success()
        .stdout(predicate::str::contains("resolution: dead_end"));

    // The `is:frontier` DSL term works over the ordinary query path too.
    jkb(&db)
        .args(["--global", "query", "is:frontier kind:hypothesis"])
        .assert()
        .success()
        .stdout(predicate::str::contains(live).and(predicate::str::contains(dead).not()));

    // Every write went through the audited writer-actor, so `undo` applies here as well.
    jkb(&db).args(["undo"]).assert().success();
}

/// `jkb item rm` deletes an item and its cascade, is reversible by `jkb undo`, and refuses
/// the two cases where deleting is destructive or a lie.
#[test]
fn item_rm_is_guarded_and_undoable() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    // A plain note, placed and tagged, is removable.
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "scratch note", "+notes/tmp"])
        .assert()
        .success();
    let out = jkb(&db)
        .args(["--global", "--json", "find", "notes/tmp"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let uid = v[0]["uid"].as_str().unwrap().to_owned();

    jkb(&db)
        .args(["item", "rm", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("removed").and(predicate::str::contains("jkb undo")));
    jkb(&db).args(["stat", &uid]).assert().failure();

    // `jkb undo` brings it back — the delete-only transaction is what undo targets.
    jkb(&db).args(["undo"]).assert().success();
    jkb(&db).args(["stat", &uid]).assert().success();

    // An investigation tombstone is refused: it is the anti-retread record.
    jkb(&db)
        .args([
            "--global",
            "inv",
            "new",
            "debugging",
            "guard",
            "--goal",
            "a symptom",
        ])
        .assert()
        .success();
    let goal = uid_from(
        &jkb(&db)
            .args(["--json", "inv", "frontier", "memory/guard"])
            .assert()
            .success(),
    );
    let dead = uid_from(
        &jkb(&db)
            .args([
                "--json",
                "inv",
                "do",
                "memory/guard",
                "hypothesize",
                "a wrong idea",
                "--on",
                &goal,
            ])
            .assert()
            .success(),
    );
    jkb(&db)
        .args([
            "inv",
            "do",
            "memory/guard",
            "refute",
            "disproved by measurement",
            "--on",
            &dead,
        ])
        .assert()
        .success();
    jkb(&db)
        .args(["item", "rm", &dead])
        .assert()
        .failure()
        .stderr(predicate::str::contains("tombstone").and(predicate::str::contains("--force")));
    // Still there, and still in the tombstones bucket.
    jkb(&db)
        .args(["inv", "tombstones", "memory/guard"])
        .assert()
        .success()
        .stdout(predicate::str::contains(dead.clone()));
    // `--force` gets through, and is still undoable.
    jkb(&db)
        .args(["item", "rm", &dead, "--force"])
        .assert()
        .success();
    jkb(&db).args(["undo"]).assert().success();
    jkb(&db).args(["stat", &dead]).assert().success();
}

/// Code-review regressions at the CLI edge (review 20260730-003611-jkb-memory-1): the digest
/// is not offered as work, `inv new` is idempotent and refuses a re-type, `--accept` is
/// strategy-scoped, and `inv resolve` refuses a task.
#[test]
fn the_inv_surface_refuses_cross_strategy_and_task_misuse() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    jkb(&db)
        .args([
            "--global",
            "inv",
            "new",
            "debugging",
            "probe",
            "--goal",
            "a symptom",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("created investigation"));

    // `--accept` belongs to conjecture-attack; applying it to debugging would stamp the
    // mathematical proof bar onto a symptom body that `goal_predicate` never reads.
    jkb(&db)
        .args([
            "--global",
            "inv",
            "new",
            "debugging",
            "probe2",
            "--accept",
            "prove",
        ])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("has no acceptance presets")
                .and(predicate::str::contains("debugging")),
        );

    // The digest must not show up as frontier work, nor inside its own rendering.
    jkb(&db)
        .args(["inv", "digest", "memory/probe"])
        .assert()
        .success();
    jkb(&db)
        .args(["inv", "frontier", "memory/probe"])
        .assert()
        .success()
        .stdout(predicate::str::contains("reflection").not());

    // Re-running `inv new` is idempotent and says so rather than claiming a fresh create.
    jkb(&db)
        .args([
            "--global",
            "inv",
            "new",
            "debugging",
            "probe",
            "--goal",
            "ignored",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("already exists"));
    // Exactly one goal unit, still holding the original body.
    jkb(&db)
        .args(["--global", "--json", "query", "kind:symptom"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("a symptom").and(predicate::str::contains("ignored").not()),
        );

    // Re-typing is refused.
    jkb(&db)
        .args([
            "--global",
            "inv",
            "new",
            "conjecture-attack",
            "probe",
            "--goal",
            "a conjecture",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "already a `debugging` investigation",
        ));

    // `inv resolve` refuses a task and points at the right command.
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["--json", "task", "add", "an ordinary task"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let task_uid = v["uid"].as_str().unwrap().to_owned();
    jkb(&db)
        .args(["inv", "resolve", &task_uid, "dead_end"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("is a task").and(predicate::str::contains("jkb task set")),
        );
    // …so the task is untouched and still on the ready frontier.
    jkb(&db)
        .args(["--global", "task", "next"])
        .assert()
        .success()
        .stdout(predicate::str::contains("an ordinary task"));
}

/// The `conjecture-attack` acceptance preset is the only prove-vs-disprove difference, the
/// seeded goal body carries the enumerated bar, and a blocked route only reopens on a
/// materially new mechanism.
#[test]
#[allow(clippy::too_many_lines)] // one investigation driven end to end over the CLI
fn a_conjecture_investigation_seeds_its_predicate_and_gates_reopening() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    jkb(&db)
        .args([
            "--global",
            "inv",
            "new",
            "conjecture-attack",
            "jacobian",
            "--goal",
            "Resolve the Jacobian Conjecture.",
            "--accept",
            "disprove",
        ])
        .assert()
        .success();

    let goal = uid_from(
        &jkb(&db)
            .args(["--json", "inv", "frontier", "memory/jacobian"])
            .assert()
            .success(),
    );
    jkb(&db).args(["cat", &goal]).assert().success().stdout(
        predicate::str::contains("Acceptance predicate (disprove)")
            .and(predicate::str::contains("INSUFFICIENT")),
    );

    // An unknown preset is rejected with the valid set.
    jkb(&db)
        .args([
            "--global",
            "inv",
            "new",
            "conjecture-attack",
            "other",
            "--accept",
            "maybe",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown acceptance preset"));

    // Blocking a route on a gap takes it off the frontier — with the reason attached.
    let route = uid_from(
        &jkb(&db)
            .args([
                "--json",
                "inv",
                "do",
                "memory/jacobian",
                "approach",
                "degree growth",
            ])
            .assert()
            .success(),
    );
    jkb(&db)
        .args([
            "inv",
            "do",
            "memory/jacobian",
            "gap",
            "needs a uniform degree bound",
            "--on",
            &route,
        ])
        .assert()
        .success();
    jkb(&db)
        .args(["inv", "frontier", "memory/jacobian"])
        .assert()
        .success()
        .stdout(predicate::str::contains(route.clone()).not());

    // A partial result is progress worth recording, but not grounds to reopen.
    let partial = uid_from(
        &jkb(&db)
            .args([
                "--json",
                "inv",
                "do",
                "memory/jacobian",
                "partial",
                "holds for degree <= 4",
            ])
            .assert()
            .success(),
    );
    jkb(&db)
        .args(["inv", "reopen", &route, "--mechanism", &partial])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "cannot reopen with a `partial-result`",
        ));

    let mechanism = uid_from(
        &jkb(&db)
            .args([
                "--json",
                "inv",
                "do",
                "memory/jacobian",
                "mechanism",
                "a valuation filtration",
            ])
            .assert()
            .success(),
    );
    jkb(&db)
        .args(["inv", "reopen", &route, "--mechanism", &mechanism])
        .assert()
        .success()
        .stdout(predicate::str::contains("superseded gap"));
    // With its gap superseded, the route is back on the frontier.
    jkb(&db)
        .args(["inv", "frontier", "memory/jacobian"])
        .assert()
        .success()
        .stdout(predicate::str::contains(route));
}

/// `--backup` is taken BEFORE `--fix` repairs anything, so the safety copy holds pre-repair
/// state. Taken last it held the opposite of what its name and help promise, and no test
/// combined the two flags — so reverting the ordering left the whole suite green.
#[test]
fn doctor_backup_captures_state_before_fix_repairs_it() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["--global", "task", "add", "orphaned work"])
        .assert()
        .success();
    let uid = jkb(&db)
        .args(["--global", "query", "kind:task", "--json"])
        .output()
        .unwrap();
    let uid: serde_json::Value = serde_json::from_slice(&uid.stdout).unwrap();
    let uid = uid[0]["uid"].as_str().unwrap().to_owned();
    // A claim whose owner is provably gone, which `--fix` reclaims.
    jkb(&db)
        .args([
            "--global",
            "task",
            "claim",
            &uid,
            "--owner",
            "host:4294967290",
        ])
        .assert()
        .success();

    let backup = dir.path().join("pre-fix.db");
    jkb(&db)
        .args(["doctor", "--backup", backup.to_str().unwrap(), "--fix"])
        .assert()
        .success();

    // `doctor` reports orphaned claims, so ask each database. Live: repaired. Backup: not yet.
    let live = jkb(&db).args(["doctor"]).output().unwrap();
    assert!(
        !String::from_utf8_lossy(&live.stdout).contains("4294967290"),
        "--fix must have reclaimed the live claim: {}",
        String::from_utf8_lossy(&live.stdout)
    );
    let copied = jkb(&backup).args(["doctor"]).output().unwrap();
    assert!(
        String::from_utf8_lossy(&copied.stdout).contains("4294967290"),
        "the backup must predate the repair: {}",
        String::from_utf8_lossy(&copied.stdout)
    );
}

/// `jkb history` works for a file that has been DELETED, given a relative path.
///
/// This is the recovery path the archive exists to serve, and it was broken: `canonicalize`
/// fails once the file is gone, which left a *relative* uri matching no journal row, so the
/// command reported "no recorded history" and blamed the build version instead.
#[test]
fn history_finds_a_deleted_file_by_relative_path() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let backing = dir.path().join("backing");
    std::fs::create_dir_all(&backing).unwrap();
    std::fs::write(backing.join("notes.md"), "one\n").unwrap();

    jkb(&db)
        .args(["mount", "create", "docs/m", backing.to_str().unwrap()])
        .assert()
        .success();
    jkb(&db).args(["sync", "docs/m"]).assert().success();
    std::fs::remove_file(backing.join("notes.md")).unwrap();

    // Relative, for a file that no longer exists.
    jkb(&db)
        .current_dir(&backing)
        .args(["history", "notes.md"])
        .assert()
        .success()
        .stdout(predicate::str::contains("jkb blob cat"));
}

/// The blob archive is the recovery path when a sync has already written a wrong version
/// over a file: every settled version's bytes are stored and never deleted, so you can find
/// the one carrying a line you remember and read it back.
#[test]
fn blob_archive_recovers_a_previous_version_of_a_synced_file() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let repo = TempDir::new().unwrap();
    let file = repo.path().join("notes.md");
    std::fs::write(
        &file,
        "# Alpha\n\nA line I will regret losing.\n\n- first\n",
    )
    .unwrap();

    jkb(&db)
        .args([
            "mount",
            "create",
            "work",
            repo.path().to_str().unwrap(),
            "--include",
            "**/notes.md",
        ])
        .assert()
        .success();
    jkb(&db).args(["sync", "work"]).assert().success();

    // Someone clobbers the file and it settles, so the disk no longer has the line.
    std::fs::write(&file, "# Alpha\n\n- first\n").unwrap();
    jkb(&db).args(["sync", "work"]).assert().success();
    assert!(!std::fs::read_to_string(&file).unwrap().contains("regret"));

    // The archive still has the version that does.
    let out = jkb(&db)
        .args(["--json", "blob", "ls", "--contains", "regret"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let hash = v[0]["hash"]
        .as_str()
        .expect("a blob carrying the lost line");

    // …and `blob cat` reads it back byte-for-byte.
    let recovered = jkb(&db).args(["blob", "cat", hash]).output().unwrap();
    let text = String::from_utf8(recovered.stdout).unwrap();
    assert!(text.contains("A line I will regret losing."), "got: {text}");
    assert!(text.contains("- first"));

    // A hash prefix works; an ambiguous or unknown one is refused rather than guessing.
    jkb(&db)
        .args(["blob", "cat", &hash[..12]])
        .assert()
        .success();
    jkb(&db)
        .args(["blob", "cat", "ffffffffffffffff"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no blob with hash prefix"));

    // Bytes that are not text come back as they are, on the host: the archive holds ingested
    // PDFs too, and `blob cat > file` is how one is recovered.
    let binary = vec![0x25, 0x50, 0xff, 0xfe, 0x00, 0x0a];
    let bin_hash = jkb_core::blob::hash_bytes(&binary);
    {
        let store = jkb_core::Db::open(&db).unwrap();
        let (h, b) = (bin_hash.clone(), binary.clone());
        store
            .write_txn("t", move |c, _| jkb_core::blob::store(c, &h, &b, None))
            .unwrap();
    }
    let raw = jkb(&db)
        .args(["blob", "cat", &bin_hash[..16]])
        .output()
        .unwrap();
    assert!(raw.status.success(), "{raw:?}");
    assert_eq!(raw.stdout, binary);

    // `jkb history` lists that file's settled versions, newest first.
    jkb(&db)
        .args(["history", file.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("jkb blob cat"));
}

/// `jkb ns type` shows, sets and lists namespace types, and the reserved roots carry theirs
/// without anyone applying it (design D33.4).
#[test]
fn ns_type_shows_sets_and_lists_namespace_types() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    // `--list` groups by role, so a contract is never mistaken for something `inv` drives.
    jkb(&db)
        .args(["ns", "type", "--list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("investigation strategies"))
        .stdout(predicate::str::contains("debugging"))
        .stdout(predicate::str::contains("contracts"))
        .stdout(predicate::str::contains("journal"));

    // A reserved system namespace is typed by the migration, with no user action.
    jkb(&db)
        .args(["ns", "type", "_sys/sync"])
        .assert()
        .success()
        .stdout(predicate::str::contains("journal"));

    // Creating the `tasks` root types it, and the subtree inherits — reported as inherited
    // so "why is this enforced here?" is answerable.
    jkb(&db)
        .args(["ns", "mk", "tasks/scratch"])
        .assert()
        .success();
    jkb(&db)
        .args(["ns", "type", "tasks"])
        .assert()
        .success()
        .stdout(predicate::str::contains("tasks"));
    jkb(&db)
        .args(["--json", "ns", "type", "tasks/scratch"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"effective_type\": \"tasks\""))
        .stdout(predicate::str::contains("\"inherited_from\": \"tasks\""))
        .stdout(predicate::str::contains("\"type\": null"));

    // An ordinary namespace is untyped, and setting an unknown type is refused by name.
    jkb(&db)
        .args(["ns", "mk", "references/web"])
        .assert()
        .success();
    jkb(&db)
        .args(["ns", "type", "references/web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("untyped"));
    jkb(&db)
        .args(["ns", "type", "references/web", "no-such-type"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown namespace type"));
}

/// The writer boundary: a typed namespace's contract is enforced on any write, and `jkb inv`
/// refuses a contract-typed namespace rather than reporting an empty verb list (design D33).
#[test]
fn a_namespace_contract_is_enforced_on_write_and_contracts_are_not_investigations() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let note = dir.path().join("note.md");
    std::fs::write(&note, "a note that is not a task").unwrap();

    // Ingesting a document into the `tasks` tree is refused: `tasks` holds tasks only.
    jkb(&db)
        .args(["ingest", note.to_str().unwrap(), "--ns", "tasks/jkb"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("typed `tasks`"))
        .stderr(predicate::str::contains("accepts: task"));

    // …and the same document lands fine in an untyped namespace.
    jkb(&db)
        .args(["ingest", note.to_str().unwrap(), "--ns", "references/web"])
        .assert()
        .success();

    // A task in the tasks tree is exactly what the contract allows.
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "a real task", "+tasks/jkb"])
        .assert()
        .success();

    // `inv` on a contract namespace is a user error naming the type, not an empty listing.
    jkb(&db)
        .args(["inv", "verbs", "tasks"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is typed `tasks`"));
    jkb(&db)
        .args(["--global", "inv", "new", "tasks", "hunt"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is a contract type"));
}

/// A type is **not** a location marker (design D33.5). The reserved roots — `tasks/`,
/// `repos/`, `media/`, `_sys/` — are special cases of the fixed D32 layout, so several
/// namespaces may carry the same contract and none of them relocates anything.
/// `--clear` is the plain inverse of setting a type.
#[test]
fn a_contract_may_type_several_namespaces_and_relocates_nothing() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    // Two namespaces may carry the `tasks` contract; neither becomes "the tasks root".
    jkb(&db)
        .args(["ns", "type", "work/todo", "tasks"])
        .assert()
        .success();
    jkb(&db)
        .args(["ns", "type", "alpha/queue", "tasks"])
        .assert()
        .success();

    // Task homing is unmoved: `tasks/` is the root because the layout reserves it.
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "still in the reserved root"])
        .assert()
        .success()
        .stdout(predicate::str::contains("at tasks/repos/t/inbox"));

    // Both still enforce their contract where they are.
    let note = dir.path().join("n.md");
    std::fs::write(&note, "not a task").unwrap();
    jkb(&db)
        .args(["ingest", note.to_str().unwrap(), "--ns", "work/todo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("accepts: task"));

    // `--clear` reverts a namespace typed by mistake.
    jkb(&db)
        .args(["ns", "type", "work/todo", "--clear"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cleared type"));
    jkb(&db)
        .args(["ns", "type", "work/todo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("untyped"));
    jkb(&db)
        .args(["ingest", note.to_str().unwrap(), "--ns", "work/todo"])
        .assert()
        .success();
}

/// Showing the type of a namespace that does not exist must not read as "untyped" — that is
/// what a typo gets, and it looks exactly like a valid answer.
#[test]
fn ns_type_show_distinguishes_a_missing_namespace_from_an_untyped_one() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);

    jkb(&db)
        .args(["ns", "mk", "references/web"])
        .assert()
        .success();
    jkb(&db)
        .args(["ns", "type", "references/web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("untyped"));

    jkb(&db)
        .args(["ns", "type", "totally/made/up"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not exist"));
}

/// A folder's count must say *what* is in the subtree, not just how much. The tree pane
/// used to render one total and label it "task(s)", so a folder of documents read as a
/// folder of tasks.
#[test]
fn ls_reports_subtree_leaves_broken_down_by_kind() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    // A repo the knowledge base knows, as a mount of it would make it.
    jkb(&db).args(["ns", "mk", "repos/jkb"]).assert().success();
    let note = dir.path().join("n.md");
    std::fs::write(&note, "a document, not a task").unwrap();

    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "one", "+repos/jkb/notes"])
        .assert()
        .success();
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "two", "+repos/jkb/notes"])
        .assert()
        .success();
    jkb(&db)
        .args(["ingest", note.to_str().unwrap(), "--ns", "repos/jkb/notes"])
        .assert()
        .success();

    // JSON carries the per-kind breakdown, and `leaf_count` stays its sum.
    let out = jkb(&db)
        .args(["--json", "ls", "repos/jkb"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let notes = &v["children"][0];
    assert_eq!(notes["ref"], "repos/jkb/notes");
    assert_eq!(notes["leaf_kinds"]["task"], 2);
    assert_eq!(notes["leaf_kinds"]["document"], 1);
    let total: i64 = notes["leaf_kinds"]
        .as_object()
        .unwrap()
        .values()
        .map(|n| n.as_i64().unwrap())
        .sum();
    assert_eq!(notes["leaf_count"].as_i64().unwrap(), total);

    // The human tree names the kinds rather than emitting a bare number.
    jkb(&db)
        .args(["tree", "repos"])
        .assert()
        .success()
        .stdout(predicate::str::contains("2 task"))
        .stdout(predicate::str::contains("1 document"));

    // An item leaf has no breakdown at all.
    let out = jkb(&db)
        .args(["--json", "ls", "repos/jkb/notes"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let items = v["children"].as_array().unwrap();
    assert!(items.iter().all(|c| c["leaf_kinds"].is_null()));
}

/// A namespace's **own** type is labelled; one that merely inherits it is not — a label on
/// every namespace under a typed root would be noise.
#[test]
fn ls_labels_a_namespaces_own_type_but_not_an_inherited_one() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "one", "+tasks/jkb/inbox"])
        .assert()
        .success();

    // `tasks` carries the contract (seeded on creation) and reports it with its meaning.
    let out = jkb(&db).args(["--json", "ls"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let tasks = v["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["ref"] == "tasks")
        .expect("tasks root");
    assert_eq!(tasks["type"], "tasks");
    assert!(tasks["type_about"].as_str().unwrap().contains("tasks"));

    // `tasks/jkb` inherits it and carries none of its own.
    let out = jkb(&db).args(["--json", "ls", "tasks"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    for child in v["children"].as_array().unwrap() {
        assert!(child["type"].is_null(), "{child} must not claim a type");
    }

    // The human listing shows the label only where the type is applied.
    jkb(&db)
        .args(["ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("tasks [tasks]"));
    jkb(&db)
        .args(["ls", "tasks"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[tasks]").not());
}

/// Chunks are derived index units, not content: listing them flat buries each ingested
/// document under its own fragments. A document *contains* them, so they are reached by
/// expanding it, their number rides on the document, and they are left out of folder counts
/// unless `--all`.
#[test]
fn ls_nests_chunks_under_their_document_and_counts_them_there() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let doc = dir.path().join("big.md");
    std::fs::write(
        &doc,
        format!("# Doc\n\n{}", "lorem ipsum dolor sit amet. ".repeat(200)),
    )
    .unwrap();
    jkb(&db)
        .args(["ingest", doc.to_str().unwrap(), "--ns", "repos/jkb/docs"])
        .assert()
        .success();

    let out = jkb(&db)
        .args(["--json", "ls", "repos/jkb/docs"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let children = v["children"].as_array().unwrap();
    assert!(
        children.iter().all(|c| c["kind"] != "chunk"),
        "chunks must not be listed by default: {children:?}"
    );
    let document = children.iter().find(|c| c["kind"] == "document").unwrap();
    let chunks = document["chunk_count"].as_i64().unwrap();
    assert!(
        chunks > 1,
        "the document should report its chunks: {chunks}"
    );

    // The subtree count agrees with the listing — a folder must not claim leaves it hides.
    let out = jkb(&db)
        .args(["--json", "ls", "repos/jkb"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let docs = &v["children"][0];
    assert!(docs["leaf_kinds"]["chunk"].is_null(), "{docs}");
    assert_eq!(docs["leaf_count"], 1);

    // Chunks are reached by EXPANDING the document, not by a flag: the document is a
    // container, so `ls <document-uid>` lists them in document order. They are never flat
    // siblings, because that is the duplicate the containment model exists to prevent.
    assert_eq!(
        document["has_children"], true,
        "a document with chunks expands"
    );
    let doc_uid = document["ref"].as_str().unwrap().to_owned();
    let out = jkb(&db).args(["--json", "ls", &doc_uid]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let listed = v["children"].as_array().unwrap();
    assert_eq!(i64::try_from(listed.len()).unwrap(), chunks);
    assert!(listed.iter().all(|c| c["kind"] == "chunk"), "{listed:?}");
    let out = jkb(&db)
        .args(["--json", "ls", "repos/jkb/docs", "--all"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["kind"] != "chunk"),
        "--all must not re-flatten chunks — they would then appear twice"
    );
    // `--all` still adds them to the per-folder counts, which is a separate question from
    // where they are listed: a folder reading "55,553 chunk" is noise by default.
    let out = jkb(&db)
        .args(["--json", "ls", "repos/jkb", "-a"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["children"][0]["leaf_kinds"]["chunk"], chunks);

    // The human tree names the count against the document rather than listing fragments.
    jkb(&db)
        .args(["tree", "repos"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("({chunks} chunks)")));
}

/// A search result must be interpretable by the agent that asked for it. `search --json`
/// used to answer in bare row ids — no uid, no kind — so a caller could not tell a chunk
/// from the document it came from without scraping the human output.
#[test]
fn search_json_identifies_each_hit_by_uid_and_kind() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let note = dir.path().join("n.md");
    std::fs::write(&note, "distributed systems reason about partial failure").unwrap();
    jkb(&db)
        .args(["ingest", note.to_str().unwrap(), "--ns", "references/web"])
        .assert()
        .success();

    // The `fts` route needs no embedder, so this stays offline.
    let out = jkb(&db)
        .args([
            "--global",
            "search",
            "partial failure",
            "--route",
            "fts",
            "--json",
        ])
        .output()
        .unwrap();
    let hits: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let hits = hits.as_array().expect("array of hits");
    assert!(!hits.is_empty(), "expected an fts hit");

    for hit in hits {
        assert!(hit["uid"].is_string(), "hit has no uid: {hit}");
        assert!(hit["kind"].is_string(), "hit has no kind: {hit}");
        // `source_document` resolves to an object, not a bare id, so provenance is
        // readable without a second lookup.
        if !hit["source_document"].is_null() {
            assert!(hit["source_document"]["uid"].is_string(), "{hit}");
            assert_eq!(hit["source_document"]["kind"], "document", "{hit}");
        }
    }
    // Classifying results by kind is now a direct read, which is what makes measuring the
    // document-vs-chunk mix tractable at all.
    let kinds: Vec<&str> = hits.iter().filter_map(|h| h["kind"].as_str()).collect();
    assert!(kinds.iter().all(|k| !k.is_empty()));
}

/// A parent with unfinished subtasks is held off the ready frontier — you work the leaves.
/// `is:ready` and `is:frontier` must agree, since for a task they are the same question.
#[test]
fn a_parent_with_open_subtasks_is_not_on_the_frontier() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "big feature"])
        .assert()
        .success();
    let out = jkb(&db)
        .args(["--global", "query", "kind:task", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let parent = v[0]["uid"].as_str().unwrap().to_owned();

    for child in ["part one", "part two"] {
        jkb(&db)
            .current_dir(repo_t(&db))
            .args(["task", "add", child, "--under", &parent])
            .assert()
            .success();
    }

    // The frontier offers the leaves, not the container.
    let ready = jkb(&db)
        .args(["--global", "task", "next"])
        .output()
        .unwrap();
    let ready = String::from_utf8_lossy(&ready.stdout);
    assert!(
        ready.contains("part one") && ready.contains("part two"),
        "{ready}"
    );
    assert!(
        !ready.contains("big feature"),
        "parent must be held: {ready}"
    );

    // `is:frontier` must agree with `is:ready` — they are one concept for tasks.
    for term in ["is:ready", "is:frontier"] {
        let out = jkb(&db)
            .args(["--global", "query", &format!("kind:task {term}")])
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&out.stdout);
        assert!(
            !s.contains("big feature"),
            "{term} must hold the parent: {s}"
        );
    }

    // `task show` explains the hold rather than leaving it a mystery.
    jkb(&db)
        .args(["task", "show", &parent])
        .assert()
        .success()
        .stdout(predicate::str::contains("subtasks (2 open of 2)"))
        .stdout(predicate::str::contains("held off the ready frontier"));

    // Terminal includes cancelled: the parent becomes workable once nothing is outstanding.
    let out = jkb(&db)
        .args(["--global", "query", "kind:task", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    for t in v.as_array().unwrap() {
        let uid = t["uid"].as_str().unwrap();
        if uid != parent {
            jkb(&db)
                .args(["task", "set", uid, "--status", "done"])
                .assert()
                .success();
        }
    }
    let ready = jkb(&db)
        .args(["--global", "task", "next"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&ready.stdout).contains("big feature"),
        "parent should return to the frontier once its subtasks are terminal"
    );
}

/// The tree must be able to expand a parent into its subtasks, and must say the parent is
/// held — a container that renders identically to its own children invites picking it up.
#[test]
fn ls_marks_a_parent_expandable_and_task_subtasks_lists_its_children() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "big feature"])
        .assert()
        .success();
    let out = jkb(&db)
        .args(["--global", "query", "kind:task", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let parent = v[0]["uid"].as_str().unwrap().to_owned();
    for child in ["part one", "part two"] {
        jkb(&db)
            .current_dir(repo_t(&db))
            .args(["task", "add", child, "--under", &parent])
            .assert()
            .success();
    }

    // `ls` marks the parent expandable and reports the open/total split; the leaves do not.
    let out = jkb(&db)
        .args(["--json", "ls", "tasks/inbox"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = v["children"].as_array().unwrap();
    let p = rows.iter().find(|c| c["ref"] == parent.as_str()).unwrap();
    assert_eq!(p["has_children"], true, "parent must expand: {p}");
    assert_eq!(p["subtask_count"], 2);
    assert_eq!(p["open_subtask_count"], 2);
    for leaf in rows.iter().filter(|c| c["ref"] != parent.as_str()) {
        assert_eq!(
            leaf["has_children"], false,
            "a leaf must not expand: {leaf}"
        );
        assert!(leaf["subtask_count"].is_null(), "{leaf}");
    }

    // `task subtasks` emits the same shape as `ls`, so one parser drives both.
    let out = jkb(&db)
        .args(["--json", "task", "subtasks", &parent])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let kids = v["children"].as_array().unwrap();
    assert_eq!(kids.len(), 2);
    for k in kids {
        assert_eq!(k["kind"], "task");
        assert!(k["ref"].is_string() && k["label"].is_string(), "{k}");
    }

    // Terminal subtasks are hidden like terminal tasks elsewhere, revealed by --all.
    let first = kids[0]["ref"].as_str().unwrap().to_owned();
    jkb(&db)
        .args(["task", "set", &first, "--status", "done"])
        .assert()
        .success();
    let out = jkb(&db)
        .args(["--json", "task", "subtasks", &parent])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["children"].as_array().unwrap().len(), 1);
    let out = jkb(&db)
        .args(["--json", "task", "subtasks", &parent, "--all"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["children"].as_array().unwrap().len(), 2);
}

/// Containment is a behaviour, not a node kind: `jkb ls` lists the children of a pure
/// namespace and of a parent task alike, and a subtask appears exactly once — under its
/// parent, not also as a sibling in the namespace they share.
#[test]
fn ls_lists_any_container_and_a_subtask_is_never_listed_twice() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "big feature"])
        .assert()
        .success();
    let out = jkb(&db)
        .args(["--global", "query", "kind:task", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let parent = v[0]["uid"].as_str().unwrap().to_owned();
    for child in ["part one", "part two"] {
        jkb(&db)
            .current_dir(repo_t(&db))
            .args(["task", "add", child, "--under", &parent])
            .assert()
            .success();
    }

    // The namespace lists the parent only — the subtasks are reached by expanding it.
    let out = jkb(&db)
        .args(["--json", "ls", "tasks/inbox"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = v["children"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        1,
        "a subtask must not also be a sibling: {rows:?}"
    );
    assert_eq!(rows[0]["ref"], parent.as_str());
    assert_eq!(rows[0]["has_children"], true);

    // The SAME command lists a parent task's children.
    let out = jkb(&db).args(["--json", "ls", &parent]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let kids = v["children"].as_array().unwrap();
    assert_eq!(kids.len(), 2);
    assert!(kids.iter().all(|k| k["kind"] == "task"));

    // `tree` descends into any container, so de-duplicating must not hide them there.
    jkb(&db)
        .args(["tree", "tasks/inbox"])
        .assert()
        .success()
        .stdout(predicate::str::contains("part one"))
        .stdout(predicate::str::contains("part two"));

    // Containment is a property of the ITEM, not of one of its placements: a subtask homed
    // in a different namespace is listed under its parent and nowhere else. It lives inside
    // the parent; the namespace placement serves scoping and search, not listing.
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "elsewhere", "--under", &parent, "+other/ns"])
        .assert()
        .success();
    let out = jkb(&db)
        .args(["--json", "ls", "other/ns"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v["children"].as_array().unwrap().len(),
        0,
        "a contained item is listed under its container, not in its namespace"
    );

    // …but it must never become unreachable. It is listed under its parent, and namespace
    // scoping still finds it — which is exactly why the placement is kept alongside.
    let out = jkb(&db).args(["--json", "ls", &parent]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v["children"].as_array().unwrap().len(),
        3,
        "reachable by expanding its container"
    );
    jkb(&db)
        .args(["--global", "query", "kind:task ns:other/ns"])
        .assert()
        .success()
        .stdout(predicate::str::contains("elsewhere"));
}

/// Re-running `mount create` must not reset the properties you did not name.
///
/// `mount create` doubles as the update command, and its SQL is a full-row replace. A re-run
/// that omitted `--include` therefore wrote NULL over the stored glob — after which a mount
/// discovered every file in the tree. That is not hypothetical: it overwrote 62 files.
#[test]
fn re_running_mount_create_preserves_unnamed_properties() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let backing = dir.path().join("backing");
    std::fs::create_dir_all(&backing).unwrap();

    jkb(&db)
        .args(["mount", "create", "docs/m", backing.to_str().unwrap()])
        .args(["--serializer", "document", "--include", "**/notes.md"])
        .args(["--policy", "manual"])
        .assert()
        .success()
        .stdout(predicate::str::contains("include=**/notes.md"));

    // Change ONLY the policy. The glob and serializer must survive.
    jkb(&db)
        .args(["mount", "create", "docs/m", backing.to_str().unwrap()])
        .args(["--policy", "disk-wins"])
        .assert()
        .success()
        .stdout(predicate::str::contains("updated mount"))
        .stdout(predicate::str::contains("include=**/notes.md"))
        .stdout(predicate::str::contains("serializer=document"))
        .stdout(predicate::str::contains("policy=disk_wins"));

    // `mount ls` shows what the mount will actually do, so a dropped glob is visible.
    jkb(&db)
        .args(["mount", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("include=**/notes.md"));

    // Clearing is possible, but only when asked for explicitly.
    jkb(&db)
        .args(["mount", "create", "docs/m", backing.to_str().unwrap()])
        .args(["--no-include"])
        .assert()
        .success()
        .stdout(predicate::str::contains("include=(none)"));
}

/// The fixture above must not hand the developer's repository selection to the `jkb` it spawns,
/// and thence to every `git` that `jkb` spawns. Named at THIS call site, not at
/// `isolate_git_env`: a test of the helper alone stayed green with the call deleted.
#[test]
fn the_cli_fixture_does_not_inherit_a_repository() {
    let tmp = TempDir::new().unwrap();
    let cmd = jkb(&tmp.path().join("x.db"));
    common::assert_jkb_isolated("the cli fixture", &cmd);
    // ...and the database-less form remote mode uses, which is where the spawn now lives.
    common::assert_jkb_isolated("the bare cli fixture", &jkb_bare());
}

/// `notify` never opens a database.
///
/// It fires after EVERY tool call, and `open_db` verifies the migrations and starts the writer
/// thread — measured at 110 ms against the real database, the cost design N7 rejected. The sharper
/// half is correctness: when a newer branch's migration locks an older binary out of the database,
/// opening it fails, and a hook that opened it first would never withdraw, leaving a sticky
/// notification on screen for good. Since r3.2 N1 the hook is only a client of `jkb serve`, so this
/// also pins that it stays one: pointed at a file that is not a database at all, with the daemon
/// unreachable, it exits 0, prints nothing, and logs why.
#[test]
fn notify_needs_no_database() {
    let dir = TempDir::new().expect("tempdir");
    let not_a_db = dir.path().join("not-a-database");
    std::fs::write(&not_a_db, b"this is not a sqlite file").expect("write");
    let closed = jkb_daemon::testing::HeldPort::new().unwrap();

    // Wrapped in `assert_cmd::Command` because the payload arrives on stdin, but built by the
    // `jkb` fixture so the spawn inherits no repository selection.
    assert_cmd::Command::from_std(jkb(&not_a_db))
        .args(["notify", "hook"])
        .env("HOME", dir.path())
        .env("JKB_REMOTE", closed.addr().to_string())
        .write_stdin(r#"{"hook_event_name":"Stop","session_id":"s1"}"#)
        .assert()
        .success()
        .stdout("");
    assert_eq!(
        std::fs::read(&not_a_db).unwrap(),
        b"this is not a sqlite file",
        "the file named as a database is untouched"
    );
    let log = std::fs::read_to_string(dir.path().join(".jkb/logs/notify-hook.log"))
        .expect("the failure is logged");
    // Attributable: the event, the process and the elapsed time, stamped onto the op.
    assert!(log.contains(" Stop pid="), "{log}");
    assert!(log.contains(" instance="), "{log}");
    assert!(log.contains(" notify.event +"), "{log}");
    assert!(log.contains("ms: Unavailable"), "{log}");
}

/// `jkb code` (the Code tab's host reads) never opens a database and never reaches a daemon: named a
/// file that is not a database, with remote mode pointed at a closed port, each verb still answers.
#[test]
fn code_reads_need_no_database() {
    let dir = TempDir::new().expect("tempdir");
    let not_a_db = dir.path().join("not-a-database");
    std::fs::write(&not_a_db, b"this is not a sqlite file").expect("write");
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let closed = jkb_daemon::testing::HeldPort::new().unwrap();
    let base = "a".repeat(40);
    let verbs: [&[&str]; 3] = [
        &["worktrees"],
        &["changes", "--base", &base],
        &["file", "--path", "x.txt"],
    ];
    for verb in verbs {
        for remote in [false, true] {
            let mut cmd = if remote {
                let mut c = jkb_bare();
                c.env("JKB_REMOTE", closed.addr().to_string());
                c
            } else {
                jkb(&not_a_db)
            };
            let out = cmd
                .args(["--json", "code"])
                .args(verb)
                .arg("--dir")
                .arg(&plain)
                .env("HOME", dir.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "{verb:?} remote={remote}: {out:?}");
            let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(v["repo"], serde_json::Value::Null, "{verb:?}: {v}");
            assert!(v.get("repo").is_some(), "{verb:?}: {v}");
        }
    }
    assert_eq!(
        std::fs::read(&not_a_db).unwrap(),
        b"this is not a sqlite file",
        "the file named as a database is untouched"
    );
}

/// Run `jkb notify hook` on a `Stop` payload with `envs` set and a home holding a token, against a
/// listener that records the one request it is sent. Returns what the listener received, and the home.
fn notify_hook_request(
    envs: &[(&str, &str)],
    addr_env: &dyn Fn(&str) -> Vec<(String, String)>,
) -> (String, TempDir) {
    use std::io::{Read as _, Write as _};
    let dir = TempDir::new().expect("tempdir");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // Where a daemon on that port writes its token: the client finds it by the port it was sent to.
    let token_dir = dir.path().join(format!(".jkb/daemon/{}", addr.port()));
    std::fs::create_dir_all(&token_dir).unwrap();
    std::fs::write(token_dir.join("token"), "tok").unwrap();
    // Non-blocking with a deadline: a hook that looked anywhere else must fail its test, not hang it.
    listener.set_nonblocking(true).unwrap();
    let seen = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(_) => return String::from("<no request reached the named daemon>"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut buf = vec![0u8; 16 * 1024];
        let n = stream.read(&mut buf).unwrap_or(0);
        let body = r#"{"result":"notified","state":"absent","moved":true,"effects":[],"sent":0}"#;
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
        String::from_utf8_lossy(&buf[..n]).into_owned()
    });
    let mut cmd = assert_cmd::Command::from_std(jkb_bare());
    cmd.args(["notify", "hook"])
        .env("HOME", dir.path())
        .env("JKB_HOOK_OWNER", "4242");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    for (k, v) in addr_env(&addr.to_string()) {
        cmd.env(k, v);
    }
    cmd.write_stdin(r#"{"hook_event_name":"Stop","session_id":"s1"}"#)
        .assert()
        .success()
        .stdout("");
    (seen.join().unwrap(), dir)
}

/// The hook finds the daemon where the environment says — `JKB_REMOTE` as bare `host:port`, which is
/// how the dev container points it at the host — and presents the token from `~/.jkb/daemon/<port>/token`. Checked
/// through the real binary against a listener that records the request, since a hook that looked
/// anywhere else would fail just as silently as one that found nothing.
#[test]
fn notify_hook_sends_to_the_daemon_the_environment_names() {
    let (request, home) = notify_hook_request(&[], &|addr| {
        vec![("JKB_REMOTE".to_owned(), addr.to_owned())]
    });
    assert!(request.starts_with("POST /v1/op "), "{request}");
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer tok"),
        "{request}"
    );
    assert!(request.contains(r#""op":"notify.event""#), "{request}");
    assert!(request.contains(r#""event":"turn_ended""#), "{request}");
    assert!(
        !home.path().join(".jkb/logs/notify-hook.log").exists(),
        "an answered request logs nothing"
    );
}

/// A remote-mode command that carries no credential of its own — no harness ticket, no role token, no
/// readable container credential, no `JKB_REMOTE_TOKEN_FILE` — is what a sandboxed tool call becomes
/// when the attestation hook failed to mint its ticket (a transient failure to reach jkb serve, logged
/// in `attest-hook.log`). It used to fall back to `~/.jkb/daemon/<port>/token`: in the dev container,
/// where that file does not exist, it failed with "no daemon token … is jkb serve running on the
/// host?" while the daemon was up, and where the file DOES exist it would have been served as the
/// daemon's operator. Now it fails before sending anything, naming the missing ticket and where the
/// hook logged why — whether or not the daemon's own token file is there to be read.
#[test]
fn a_remote_command_with_no_credential_never_falls_back_to_the_daemon_s_token() {
    for local_token in [false, true] {
        let dir = TempDir::new().expect("tempdir");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        if local_token {
            let token_dir = dir.path().join(format!(".jkb/daemon/{}", addr.port()));
            std::fs::create_dir_all(&token_dir).unwrap();
            std::fs::write(token_dir.join("token"), "operator-token").unwrap();
        }
        listener.set_nonblocking(true).unwrap();
        let seen = std::thread::spawn(move || {
            use std::io::Read as _;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                        .unwrap();
                    let mut buf = vec![0u8; 16 * 1024];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    return Some(String::from_utf8_lossy(&buf[..n]).into_owned());
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            None
        });
        let out = jkb_bare()
            .args(["task", "next"])
            .env("HOME", dir.path())
            .env("JKB_REMOTE", addr.to_string())
            .env_remove("JKB_DB")
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "local_token={local_token}: {err}");
        assert!(
            !err.contains("no daemon token"),
            "local_token={local_token}: the daemon's own token file is not this call's: {err}"
        );
        assert!(
            err.contains("JKB_ATTEST") && err.contains("attest-hook.log"),
            "local_token={local_token}: the refusal names the missing ticket and the hook's log: {err}"
        );
        assert_eq!(
            seen.join().unwrap(),
            None,
            "local_token={local_token}: nothing is sent without a credential of the call's own"
        );
    }
}

/// With `JKB_REMOTE` and `JKB_DB` both set — remote mode's refusal for every other command — the hook
/// still runs: it opens no database, and a refusal at dispatch exits before it can log, on a stderr
/// the shim throws away. Found by the stage-5 review.
#[test]
fn notify_hook_runs_under_remote_mode_s_refusals() {
    let (request, _home) = notify_hook_request(&[("JKB_DB", "/nonexistent/jkb.db")], &|addr| {
        vec![("JKB_REMOTE".to_owned(), format!("http://{addr}"))]
    });
    assert!(request.contains(r#""op":"notify.event""#), "{request}");
}

/// A stand-in for a `claude` process, running hooks the way Claude Code does in the dev container:
/// through a shell — `/bin/sh` under the name `claude`, so its `comm` is `claude` — that does not
/// `exec` the hook, so `jkb notify hook` has to find its owner above its parent's shell rather than
/// be handed it. One process for its whole life, as a session is: each [`FakeClaude::hook`] runs one
/// hook under it, and the pid the registry should record is [`FakeClaude::pid`].
struct FakeClaude {
    child: std::process::Child,
    acks: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
    payload: std::path::PathBuf,
    out: std::path::PathBuf,
}

impl FakeClaude {
    /// Started in `dir`, running `jkb` as `template` would — its environment, set and removed, carried
    /// over, so the fixture's isolation covers it.
    fn start(dir: &Path, name: &str, template: &Command) -> Self {
        let bin = dir.join(format!("{name}-bin"));
        std::fs::create_dir_all(&bin).unwrap();
        let claude = bin.join("claude");
        std::os::unix::fs::symlink("/bin/sh", &claude).unwrap();
        let payload = dir.join(format!("{name}.payload"));
        let out = dir.join(format!("{name}.out"));
        // Each hook through its own `sh -c`, as Claude Code starts one, holding two commands so no
        // shell can `exec` the hook: `claude → sh → jkb`, the chain measured in the container.
        let mut cmd = Command::new(&claude);
        cmd.arg("-c")
            .arg(
                r#"while read -r _; do /bin/sh -c '"$0" notify hook; exit $?' "$0" <"$1" >"$2"; echo "$?"; done"#,
            )
            .arg(template.get_program())
            .arg(&payload)
            .arg(&out);
        for (key, value) in template.get_envs() {
            match value {
                Some(v) => cmd.env(key, v),
                None => cmd.env_remove(key),
            };
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let acks = std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()));
        Self {
            child,
            acks,
            payload,
            out,
        }
    }

    fn pid(&self) -> String {
        self.child.id().to_string()
    }

    /// Run one hook with `payload`: it exits 0 and prints nothing, as a hook must.
    fn hook(&mut self, payload: &serde_json::Value) {
        use std::io::Write as _;
        std::fs::write(&self.payload, payload.to_string()).unwrap();
        writeln!(self.child.stdin.as_mut().unwrap(), "go").unwrap();
        let status = self.acks.next().expect("an ack").unwrap();
        assert_eq!(status, "0", "the hook exits 0");
        assert_eq!(
            std::fs::read_to_string(&self.out).unwrap(),
            "",
            "nothing on stdout"
        );
    }

    /// End it, and wait, so its pid is provably gone.
    fn end(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for FakeClaude {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// **The registry end to end, through the real binaries** (tasks S6.4): the hook, fed a session's
/// start and end, records both in `jkb serve`'s registry, and `jkb notify sessions` reads it back.
/// The end's `notify.event` is refused — this database has no `claude/notify` topic — and the
/// registry end is still sent, so one failing request does not cost the other.
///
/// The hooks run under a [`FakeClaude`], behind a shell, and the row names the `claude` — not the
/// shell, which dies with each hook: recording that gave every event a new dead row.
#[test]
fn the_hook_feeds_the_session_registry_that_notify_sessions_lists() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("jkb.db");
    let token = dir.path().join("daemon/token");
    let (_serve, url) = Daemon::start(&db, &token);
    let client = || {
        let mut cmd = jkb_bare();
        cmd.env("HOME", dir.path())
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env_remove("JKB_DB");
        assert_cmd::Command::from_std(cmd)
    };
    let mut template = jkb_bare();
    template
        .env("HOME", dir.path())
        .env("JKB_REMOTE", &url)
        .env("JKB_REMOTE_TOKEN_FILE", &token)
        // Never trusted on Linux: the owner is found, not handed over.
        .env("JKB_HOOK_OWNER", "4242")
        .env_remove("JKB_DB");
    let mut claude = FakeClaude::start(dir.path(), "claude", &template);
    let owner_pid = claude.pid();
    let mut hook = |payload: serde_json::Value| claude.hook(&payload);
    let listed = |all: bool| -> serde_json::Value {
        let mut cmd = client();
        cmd.args(["--json", "notify", "sessions"]);
        if all {
            cmd.arg("--all");
        }
        let out = cmd.assert().success().get_output().stdout.clone();
        serde_json::from_slice(&out).expect("sessions JSON")
    };

    hook(serde_json::json!({
        "hook_event_name": "SessionStart", "session_id": "s-1", "source": "startup", "cwd": "/w",
    }));
    let live = listed(false);
    assert_eq!(live.as_array().map(Vec::len), Some(1), "{live}");
    assert_eq!(live[0]["session"], "s-1");
    assert_eq!(live[0]["pid"], owner_pid.as_str());
    assert_eq!(live[0]["start_source"], "startup");
    let human = client()
        .args(["notify", "sessions"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let human = String::from_utf8(human).unwrap();
    assert!(
        human.starts_with("s-1  live (startup)  pid ") && human.trim_end().ends_with("/w"),
        "{human}"
    );
    // Every later event of the session is the same process: it adds no row.
    for _ in 0..3 {
        hook(serde_json::json!({ "hook_event_name": "Stop", "session_id": "s-1" }));
    }
    let every = listed(true);
    assert_eq!(every.as_array().map(Vec::len), Some(1), "one row: {every}");
    assert_eq!(every[0]["pid"], owner_pid.as_str());

    // THE VERB .container/run.sh ACTUALLY CALLS, which nothing invoked. It is a literal in run.sh
    // and a separate literal in the clap derive, compared only by a grep over run.sh — so renaming
    // the flag, or breaking it, left every gate green while the next container start took the
    // "could not ask jkb which sessions are live" branch and swept a live container with an empty
    // keep list. A benign-looking message over a dead protection.
    let live_ids = || -> String {
        let out = client()
            .args(["notify", "sessions", "--live-ids"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(out).unwrap()
    };
    assert_eq!(
        live_ids(),
        "s-1\n",
        "a live session prints its id on its own line"
    );

    hook(serde_json::json!({
        "hook_event_name": "SessionEnd", "session_id": "s-1", "reason": "prompt_input_exit",
    }));
    assert_eq!(listed(false), serde_json::json!([]));
    // ...and an ended one holds nothing, which is what lets the sweep reclaim it.
    assert_eq!(
        live_ids(),
        "",
        "an ended session must not hold its transcripts"
    );
    let all = listed(true);
    assert_eq!(all[0]["end_reason"], "prompt_input_exit", "{all}");
    let log = std::fs::read_to_string(dir.path().join(".jkb/logs/notify-hook.log"))
        .expect("the refused notify.event is logged");
    assert!(log.contains(" notify.event +"), "{log}");
    assert!(log.contains("ms: NoSuchTopic"), "{log}");
    assert!(!log.contains("session."), "{log}");
}

/// **`jkb notify sweep`, through the real binaries**: a session the hook registered under a process
/// that has since died is ended and printed; one whose process still runs is left live. Both rows
/// are this machine's, registered by a hook process exactly as the sweep's own instance is computed,
/// so this is the path the app takes in the container after its terminals were killed.
#[test]
fn notify_sweep_ends_and_prints_the_sessions_whose_process_is_gone() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("jkb.db");
    let token = dir.path().join("daemon/token");
    let (_serve, url) = Daemon::start(&db, &token);
    let client = || {
        let mut cmd = jkb_bare();
        cmd.env("HOME", dir.path())
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env_remove("JKB_DB");
        cmd
    };
    // Two sessions, each its own `claude`: one that will be ended, and one that runs throughout.
    let mut dead = FakeClaude::start(dir.path(), "dead", &client());
    let mut alive = FakeClaude::start(dir.path(), "alive", &client());
    for (session, claude) in [("s-dead", &mut dead), ("s-alive", &mut alive)] {
        claude.hook(&serde_json::json!({
            "hook_event_name": "SessionStart", "session_id": session, "source": "startup",
            "cwd": "/w",
        }));
    }
    let live = || -> Vec<String> {
        let out = assert_cmd::Command::from_std(client())
            .args(["--json", "notify", "sessions"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let v: serde_json::Value = serde_json::from_slice(&out).expect("sessions JSON");
        let mut ids: Vec<String> = v
            .as_array()
            .expect("a list")
            .iter()
            .filter_map(|r| r["session"].as_str().map(str::to_owned))
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(live(), ["s-alive", "s-dead"]);
    // Its `claude` is killed, and sends no `SessionEnd` (measured): only a sweep can end it.
    dead.end();
    assert_eq!(live(), ["s-alive", "s-dead"]);

    let out = assert_cmd::Command::from_std(client())
        .args(["notify", "sweep"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(String::from_utf8(out).unwrap(), "s-dead\n");
    assert_eq!(live(), ["s-alive"]);

    // Nothing left to end: it prints nothing, and as JSON an empty list.
    let out = assert_cmd::Command::from_std(client())
        .args(["--json", "notify", "sweep"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
        serde_json::json!({ "ended": [] })
    );
}

/// `jkb notify sweep` is a command, not a hook: a daemon it cannot reach is an error on stderr and a
/// failing exit, never silence.
#[test]
fn notify_sweep_reports_an_unreachable_daemon() {
    let dir = TempDir::new().expect("tempdir");
    let closed = jkb_daemon::testing::HeldPort::new().unwrap();
    let out = assert_cmd::Command::from_std(jkb_bare())
        .args(["notify", "sweep"])
        .env("HOME", dir.path())
        .env("JKB_REMOTE", closed.addr().to_string())
        .env_remove("JKB_DB")
        .assert()
        .failure()
        .get_output()
        .clone();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("notify.open_sessions"), "{err}");
}

/// `subscribe`'s stdout is its event stream, so the `--json` error line every other verb prints is
/// not added to it — even for its one non-event failure, a backend answering with the wrong response.
#[test]
fn mq_subscribe_keeps_json_error_lines_out_of_its_event_stream() {
    use std::io::{Read as _, Write as _};
    // A "daemon" answering every request `{"result":"sent","seq":1}`: fine for `group_create`, which
    // ignores the body, and the wrong response for `mq.poll`.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let body = r#"{"result":"sent","seq":1}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let tmp = TempDir::new().unwrap();
    let token = tmp.path().join("token");
    std::fs::write(&token, "t").unwrap();
    let mut child = jkb_bare()
        .args(["--json", "mq", "subscribe", "t", "--group", "g"])
        .env("JKB_REMOTE", &url)
        .env("JKB_REMOTE_TOKEN_FILE", &token)
        .env("HOME", tmp.path())
        .env_remove("JKB_DB")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Held open: EOF on stdin is a clean end, and would come before the poll this test is about.
    let _stdin = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unexpected response to mq.poll"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains(r#""error""#),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// Under `--json` a refused `jkb mq` verb puts the refusal on stdout as well as exiting 1 — including
/// one the CLI finds itself rather than an operation refusing (a topic missing from `mq.inspect`).
#[test]
fn mq_refusals_are_on_stdout_under_json() {
    let tmp = TempDir::new().unwrap();
    let db = db_path(&tmp);
    for args in [
        &["--json", "mq", "group", "ls", "nope"][..],
        &[
            "--json",
            "mq",
            "send",
            "nope",
            "--key",
            "k",
            "--kind",
            "k.m",
            "--payload",
            "{}",
        ],
    ] {
        let out = jkb(&db).args(args).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
        let stdout: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stdout)));
        assert_eq!(stdout["error"]["code"], "no_such_topic", "{args:?}");
    }
    // Invalid input, found before any operation is called: `bad_request`, on stdout the same way.
    let out = jkb(&db)
        .args([
            "--json",
            "mq",
            "send",
            "nope",
            "--key",
            "k",
            "--kind",
            "k.m",
            "--payload",
            "{nope",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(stdout["error"]["code"], "bad_request", "{stdout}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--payload is not valid JSON"),
        "stderr keeps the prose"
    );
    // A database a newer jkb migrated, met before any operation runs: `schema_newer`, on stdout too.
    let newer = tmp.path().join("newer.db");
    {
        let opened = jkb_core::Db::open(&newer).unwrap();
        let future = jkb_core::supported_schema_version() + 1;
        opened
            .write_txn("test", move |conn, _| {
                conn.execute(
                    "INSERT INTO refinery_schema_history (version, name, applied_on, checksum) \
                     VALUES (?1, 'from_the_future', '2030-01-01T00:00:00Z', '0')",
                    [future],
                )?;
                Ok(())
            })
            .unwrap();
    }
    let out = jkb(&newer)
        .args(["--json", "mq", "topic", "ls"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(stdout["error"]["code"], "schema_newer", "{stdout}");
    // ...but not onto `subscribe`'s event stream, whose failure to start has no event.
    let out = jkb(&newer)
        .args(["--json", "mq", "subscribe", "t", "--group", "g"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    // A database that will not open for any other reason: `unavailable`.
    let not_a_dir = tmp.path().join("a-file");
    std::fs::write(&not_a_dir, "x").unwrap();
    let out = jkb(&not_a_dir.join("jkb.db"))
        .args(["--json", "mq", "topic", "ls"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(stdout["error"]["code"], "unavailable", "{stdout}");
    // `jkb service` reads no rows, so a newer database does not stop it — setup.sh depends on that
    // to start, and then ask, the daemon.
    let out = jkb(&newer).args(["service", "serve-url"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `jkb mq` end to end through a real binary: create a topic, send, and consume through
/// `jkb mq subscribe`'s NDJSON protocol over pipes, acking on stdin. A second subscription resumes
/// after the ack, which is the at-least-once contract a daemon in another language relies on.
#[test]
#[allow(clippy::too_many_lines)] // one protocol walk-through, kept in order
fn mq_subscribe_speaks_ndjson_over_pipes_and_resumes_after_the_ack() {
    use std::io::{BufRead, BufReader, Write};
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("x.db");
    let run = |args: &[&str]| {
        let out = jkb(&db).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    run(&[
        "mq",
        "topic",
        "create",
        "claude/notify",
        "--max-messages",
        "100",
    ]);
    let again = run(&[
        "mq",
        "topic",
        "create",
        "claude/notify",
        "--max-messages",
        "100",
    ]);
    assert!(again.contains("already exists"), "{again}");
    run(&[
        "mq",
        "group",
        "create",
        "claude/notify",
        "reader",
        "--from-start",
    ]);
    let mut seqs = Vec::new();
    for n in 0..3 {
        let out = run(&[
            "mq",
            "send",
            "claude/notify",
            "--key",
            "host/h/session/s1",
            "--kind",
            "notify.post",
            "--payload",
            &format!(r#"{{"n":{n}}}"#),
        ]);
        seqs.push(out.trim().parse::<i64>().unwrap());
    }

    let subscribe = || {
        let mut cmd = jkb(&db);
        cmd.args([
            "mq",
            "subscribe",
            "claude/notify",
            "--group",
            "reader",
            "--interval-ms",
            "20",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
        cmd.spawn().unwrap()
    };
    let mut child = subscribe();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut got = Vec::new();
    for _ in 0..3 {
        let event: serde_json::Value =
            serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(event["event"], "message");
        got.push(event["message"]["seq"].as_i64().unwrap());
    }
    assert_eq!(got, seqs);
    // Ack only the first, then close stdin: the subscription ends cleanly.
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, r#"{{"ack":{}}}"#, seqs[0]).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());

    let mut child = subscribe();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut again = Vec::new();
    for _ in 0..2 {
        let event: serde_json::Value =
            serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        again.push(event["message"]["seq"].as_i64().unwrap());
    }
    assert_eq!(again, seqs[1..], "what was not acked is delivered again");
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());

    let tail = run(&["--json", "mq", "tail", "claude/notify", "--limit", "1"]);
    let tail: serde_json::Value = serde_json::from_str(&tail).unwrap();
    assert_eq!(tail[0]["seq"], seqs[2]);
    let groups = run(&["--json", "mq", "group", "ls", "claude/notify"]);
    let groups: serde_json::Value = serde_json::from_str(&groups).unwrap();
    assert_eq!(
        (
            groups[0]["position"].as_i64(),
            groups[0]["backlog"].as_i64()
        ),
        (Some(seqs[0]), Some(2))
    );
}

/// `jkb mq group rm` removes a group (what a crashed Code Factory left on `claude/notify`, D53.9),
/// says when there was none, and answers `--json` with the op's own result.
#[test]
fn mq_group_rm_removes_a_group_and_says_when_there_was_none() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("x.db");
    let run = |args: &[&str]| {
        let out = jkb(&db).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    run(&["mq", "topic", "create", "t"]);
    run(&["mq", "group", "create", "t", "code-factory"]);
    assert_eq!(
        run(&["mq", "group", "rm", "t", "code-factory"]).trim(),
        "removed group code-factory from t"
    );
    assert!(!run(&["--json", "mq", "group", "ls", "t"]).contains("code-factory"));
    assert_eq!(
        run(&["mq", "group", "rm", "t", "code-factory"]).trim(),
        "no such group code-factory on t"
    );
    let json: serde_json::Value =
        serde_json::from_str(&run(&["--json", "mq", "group", "rm", "t", "code-factory"])).unwrap();
    assert_eq!(
        json,
        serde_json::json!({ "result": "group_deleted", "deleted": false })
    );
}

/// The reap service compacts the queue on its pass — and a database it cannot open stops only the
/// compaction, never the sweep: not a garbage file, but a real database carrying a migration this
/// binary does not know, which is the divergence the sweep was made schema-independent for.
#[test]
fn task_reap_compacts_the_message_queue() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("x.db");
    let run = |db: &std::path::Path, args: &[&str]| {
        let out = jkb(db).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    run(
        &db,
        &["mq", "topic", "create", "t", "--default-ttl-ms", "1"],
    );
    run(&db, &["mq", "group", "create", "t", "g", "--from-start"]);
    let seq = run(
        &db,
        &[
            "mq",
            "send",
            "t",
            "--key",
            "k",
            "--kind",
            "k.m",
            "--payload",
            "1",
        ],
    );
    // Ack through a short subscription: the ack line is read before EOF ends it.
    let mut child = jkb(&db)
        .args([
            "mq",
            "subscribe",
            "t",
            "--group",
            "g",
            "--interval-ms",
            "10",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, r#"{{"ack":{}}}"#, seq.trim()).unwrap();
    }
    assert!(child.wait().unwrap().success());
    std::thread::sleep(std::time::Duration::from_millis(5));

    let reap = run(&db, &["task", "reap"]);
    assert!(
        reap.contains("nothing to reap"),
        "the sweep reported: {reap}"
    );
    assert!(reap.contains("mq compact: reaped 1 message(s)"), "{reap}");

    // `--json` is ONE document, with the compaction inside it.
    let json = run(&db, &["--json", "task", "reap"]);
    let v: serde_json::Value = serde_json::from_str(&json).expect("a single JSON document");
    assert!(v.get("mq_compact").is_some(), "{v}");

    // A database from a newer binary: refinery refuses to open it. The sweep's records are in it
    // (tasks S6.4 stage 3), so a one-shot sweep cannot run and says why; the service keeps running.
    let newer = tmp.path().join("newer.db");
    run(&newer, &["mq", "topic", "ls"]);
    // Through jkb_core::Db, never a raw rusqlite open: db::open is the one sanctioned opener.
    jkb_core::Db::open(&newer)
        .unwrap()
        .write_txn("test", |conn, _| {
            conn.execute(
                "INSERT INTO refinery_schema_history (version, name, applied_on, checksum) \
                 VALUES (9999, 'from_the_future', '2030-01-01T00:00:00Z', '0')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let out = jkb(&newer).args(["task", "reap"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a sweep that could not run is not a success"
    );
    assert!(stderr.contains("newer jkb"), "{stderr}");

    // And under --watch, where compaction runs FIRST each pass, its failure does not end the service.
    // HOME is the tempdir: each pass also scans `~/repos` (D52.11 layer 3), and the developer's
    // own repositories are not this test's to read.
    let mut watch = jkb(&newer)
        .args(["task", "reap", "--watch", "--interval-secs", "60"])
        .env("HOME", tmp.path())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = std::io::BufRead::lines(std::io::BufReader::new(watch.stdout.take().unwrap()));
    let first = lines.next().unwrap().unwrap();
    assert!(first.contains("mq compact: not run"), "{first}");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(
        watch.try_wait().unwrap().is_none(),
        "the service is still running"
    );
    watch.kill().unwrap();
    let _ = watch.wait();
}

impl Daemon {
    /// Start `jkb serve` on an ephemeral port; the daemon and its `http://` address. The process
    /// lifecycle is [`common::Daemon`]'s; only the command is this file's, built by its own `jkb`.
    fn start(db: &Path, token: &Path) -> (Self, String) {
        let mut cmd = jkb(db);
        cmd.args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
            .arg(token);
        Self::spawn(cmd)
    }
}

/// The first three words of a `jkb serve` line — its stamp, `pid`, the pid — checked, and the rest.
fn serve_line_message(line: &str, pid: u32) -> &str {
    let mut words = line.splitn(4, ' ');
    let stamp = words.next().unwrap_or_default();
    // `2026-10-10T08:15:02.317Z`: RFC 3339, UTC, milliseconds.
    assert!(
        stamp.len() == 24
            && stamp.as_bytes()[10] == b'T'
            && stamp.ends_with('Z')
            && stamp[..4].bytes().all(|b| b.is_ascii_digit()),
        "no RFC 3339 UTC stamp: {line}"
    );
    assert_eq!(words.next(), Some("pid"), "{line}");
    assert_eq!(words.next(), Some(pid.to_string().as_str()), "{line}");
    words.next().unwrap_or_default()
}

/// Every line `jkb serve` prints lands in launchd's serve.log beside every earlier daemon's, so each
/// says when and which process; and SIGTERM — launchd's and systemd's stop — is a clean stop that
/// says so, not a death by signal.
#[test]
fn serve_stamps_its_lines_and_stops_cleanly_on_sigterm() {
    use std::io::BufRead as _;
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("kb/jkb.db");
    let token = tmp.path().join("daemon/token");
    let mut cmd = jkb(&db);
    cmd.args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
        .arg(&token)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut serve = Daemon(cmd.spawn().unwrap());
    let pid = serve.0.id();
    let mut lines = std::io::BufReader::new(serve.0.stdout.take().unwrap()).lines();
    let banner = lines.next().unwrap().unwrap();
    assert!(
        serve_line_message(&banner, pid).starts_with("jkb serve listening on http://127.0.0.1:"),
        "{banner}"
    );
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap(),
        rustix::process::Signal::TERM,
    )
    .unwrap();
    let stopping = lines
        .next()
        .expect("a line saying why it stopped, not a death by SIGTERM")
        .unwrap();
    assert_eq!(
        serve_line_message(&stopping, pid),
        "jkb serve: stopping on SIGTERM"
    );
    let status = serve.0.wait().unwrap();
    assert!(status.success(), "{status:?}");
}

/// Under `nohup` a hangup is ignored, and `jkb serve` must not undo that: ctrlc's `termination`
/// feature installed its handler over the ignored SIGHUP, so a terminal closing behind
/// `nohup jkb serve` stopped the daemon. SIGHUP keeps the disposition it was started with.
#[test]
fn serve_under_nohup_keeps_sighup_ignored() {
    use std::io::BufRead as _;
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("kb/jkb.db");
    let token = tmp.path().join("daemon/token");
    let mut inner = jkb(&db);
    inner
        .args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
        .arg(&token);
    // `nohup` starts it with SIGHUP ignored (std cannot without `unsafe`), and execs it: same pid.
    // Everything `jkb()` set or removed in the environment is carried over.
    let mut cmd = Command::new("nohup");
    cmd.arg(inner.get_program()).args(inner.get_args());
    for (key, value) in inner.get_envs() {
        match value {
            Some(v) => cmd.env(key, v),
            None => cmd.env_remove(key),
        };
    }
    if let Some(dir) = inner.get_current_dir() {
        cmd.current_dir(dir);
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut serve = Daemon(cmd.spawn().unwrap());
    let pid = serve.0.id();
    let mut lines = std::io::BufReader::new(serve.0.stdout.take().unwrap()).lines();
    let banner = lines.next().unwrap().unwrap();
    assert!(
        serve_line_message(&banner, pid).starts_with("jkb serve listening on http://"),
        "{banner}"
    );
    let signal = |sig| {
        rustix::process::kill_process(
            rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap(),
            sig,
        )
        .unwrap();
    };
    signal(rustix::process::Signal::HUP);
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(
        serve.0.try_wait().unwrap().is_none(),
        "jkb serve under nohup ended on SIGHUP"
    );
    // ...and it still stops cleanly when asked to.
    signal(rustix::process::Signal::TERM);
    assert_eq!(
        serve_line_message(&lines.next().unwrap().unwrap(), pid),
        "jkb serve: stopping on SIGTERM"
    );
    assert!(serve.0.wait().unwrap().success());
}

/// `jkb service units` and `jkb service token-path` are what setup.sh activates and waits for, so they
/// are checked against the real thing: every unit `install` wrote is listed at the path it was written
/// to, and `jkb serve` with no `--token-file` writes its token exactly where `token-path` says.
#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "jkb serve binds a port this test holds (jkb_daemon::testing::HeldPort), which only \
              Linux's SO_REUSEADDR rule allows"
)]
fn service_units_and_token_path_name_what_install_and_serve_actually_write() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let db = tmp.path().join("kb/jkb.db");
    let run = |args: &[&str]| {
        let out = jkb(&db).args(args).env("HOME", &home).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    run(&["service", "install"]);
    let units = run(&["service", "units"]);
    let mut written = 0;
    for line in units.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [label, path, role] = fields[..] else {
            panic!("not label<TAB>path<TAB>role: {line}")
        };
        assert_eq!(
            role,
            if label == "com.jkb.serve" {
                "serve"
            } else {
                "watcher"
            },
            "{line}"
        );
        let path = Path::new(path);
        assert!(
            path.is_file(),
            "{label}: listed at {} but not written there",
            path.display()
        );
        assert_eq!(path.file_stem().unwrap().to_str().unwrap(), label);
        written += 1;
    }
    let on_disk = walkdir_count(&home);
    assert_eq!(
        written, on_disk,
        "every unit written is listed, and nothing else: {units}"
    );
    assert!(units.contains("com.jkb.serve\t"), "{units}");

    // The unit passes no `--addr`, which is what makes serve's default the address to ask.
    let serve_unit = units
        .lines()
        .find_map(|l| l.strip_prefix("com.jkb.serve\t"))
        .and_then(|rest| rest.split('\t').next())
        .unwrap();
    assert!(!std::fs::read_to_string(serve_unit)
        .unwrap()
        .contains("--addr"));
    assert_eq!(
        run(&["service", "serve-url"]).trim(),
        format!("http://{}", jkb_daemon::DEFAULT_ADDR)
    );

    let token = run(&["service", "token-path"]);
    let token = Path::new(token.trim());
    // The documented place, and the one remote mode and the notification hook assume when
    // JKB_REMOTE_TOKEN_FILE is unset — in the home, keyed by the unit's port, NOT beside this
    // non-default database, which no client can know.
    let default_port = jkb_daemon::DEFAULT_ADDR.rsplit(':').next().unwrap();
    assert_eq!(
        token,
        home.join(format!(".jkb/daemon/{default_port}/token"))
    );
    // ...and a daemon writes where that rule says for ITS port — so two in one home cannot overwrite
    // each other's live token. The unit's own port is not bound here, so a held one is (port 0 has no
    // default token path and is refused without --token-file), kept until the daemon stops.
    let held = jkb_daemon::testing::HeldPort::new().unwrap();
    let port = held.port();
    let mut cmd = jkb(&db);
    cmd.args(["serve", "--addr", &format!("127.0.0.1:{port}")])
        .env("HOME", &home)
        .env_remove("JKB_NS_MARKER");
    let (mut serve, _) = Daemon::spawn(cmd);
    let written = home.join(format!(".jkb/daemon/{port}/token"));
    assert!(written.is_file(), "no token at {}", written.display());
    serve.stop();
}

/// How many files are under `dir`, recursively.
fn walkdir_count(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            if path.is_dir() {
                walkdir_count(&path)
            } else {
                1
            }
        })
        .sum()
}

/// A database a newer jkb migrated does not stop `jkb serve`: exiting would put its supervisor into a
/// restart loop and tell clients only `unavailable`. It binds and answers every request with why.
#[test]
fn serve_answers_schema_newer_rather_than_exiting_on_a_newer_database() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("host.db");
    {
        let opened = jkb_core::Db::open(&db).unwrap();
        let future = jkb_core::supported_schema_version() + 1;
        opened
            .write_txn("test", move |conn, _| {
                conn.execute(
                    "INSERT INTO refinery_schema_history (version, name, applied_on, checksum) \
                 VALUES (?1, 'from_the_future', '2030-01-01T00:00:00Z', '0')",
                    [future],
                )?;
                Ok(())
            })
            .unwrap();
    }
    let token = tmp.path().join("daemon/token");
    let (mut serve, url) = Daemon::start(&db, &token);
    let out = {
        let mut cmd = jkb_bare();
        cmd.args(["--json", "mq", "topic", "ls"])
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOME", tmp.path())
            .env_remove("JKB_DB");
        cmd.output().unwrap()
    };
    assert!(
        !out.status.success(),
        "stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // The code, not only the words: `unavailable` would say the same sentence and send a
    // subscriber into retrying something no retry fixes.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(r#""code":"schema_newer""#), "{stdout}");
    assert!(
        serve.0.try_wait().unwrap().is_none(),
        "the daemon is still up"
    );
    serve.stop();
}

/// The agent read set (tasks S6.1) answers through `jkb serve` byte-for-byte as it does on the host —
/// from a client whose home and working directory are the container's, not the host's. Equal output
/// is the claim, because both sides run the same op; the ambient checks are what show the scope was
/// actually applied on each side rather than dropped on both.
#[test]
#[allow(clippy::too_many_lines)] // one walk: fixture, then every read on both sides
fn the_read_set_answers_through_the_daemon_exactly_as_on_the_host() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let host_home = root.join("host-home");
    let client_home = root.join("container-home");
    let host_repo = host_home.join("repos/proj");
    let client_repo = client_home.join("repos/proj");
    std::fs::create_dir_all(&host_repo).unwrap();
    std::fs::create_dir_all(&client_repo).unwrap();
    let db = root.join("host.db");
    let token = root.join("daemon/token");

    let host = |args: &[&str], cwd: &Path| {
        jkb(&db)
            .args(args)
            .env("HOME", &host_home)
            .current_dir(cwd)
            .output()
            .unwrap()
    };
    let host_ok = |args: &[&str], cwd: &Path| {
        let out = host(args, cwd);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    host_ok(
        &["mount", "create", "repos/proj", host_repo.to_str().unwrap()],
        &root,
    );
    let parent: serde_json::Value = serde_json::from_str(&host_ok(
        &["--json", "task", "add", "parent with a needle !p1"],
        &host_repo,
    ))
    .unwrap();
    let parent = parent["uid"].as_str().unwrap().to_owned();
    host_ok(&["task", "add", "child", "--under", &parent], &host_repo);
    host_ok(&["task", "add", "sibling needle !p2"], &host_repo);
    // Outside the repo, a task names its step: here one naming no repository, so it is homed in
    // `tasks/inbox`, outside the repo's tree (under `step:inbox@proj` it would be the repo's own).
    let loose = serde_json::from_str::<serde_json::Value>(&host_ok(
        &["--json", "design", "create", "Loose", "--repo", "nowhere"],
        &root,
    ))
    .unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    host_ok(&["ns", "mv", "designs/nowhere", "loose/nowhere"], &root);
    let loose_step = serde_json::from_str::<serde_json::Value>(&host_ok(
        &[
            "--json", "design", "plan", "create", &loose, "Work", "--step", "work",
        ],
        &root,
    ))
    .unwrap()["steps"][0]["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let outside = host_ok(
        &["task", "add", "outside the repo", "--under", &loose_step],
        &root,
    );
    assert!(outside.contains("at tasks/inbox"), "{outside}");
    host_ok(
        &["inv", "new", "debugging", "bug", "--goal", "it crashes"],
        &host_repo,
    );

    let (mut serve, url) = Daemon::spawn({
        let mut cmd = jkb(&db);
        cmd.args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
            .arg(&token)
            .env("HOME", &host_home);
        cmd
    });
    let remote = |args: &[&str], cwd: &Path| {
        jkb_bare()
            .args(args)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOME", &client_home)
            .env_remove("JKB_DB")
            .current_dir(cwd)
            .output()
            .unwrap()
    };

    let reads: Vec<Vec<&str>> = vec![
        vec!["--json", "ls"],
        vec!["ls", "tasks", "-R", "-l"],
        vec!["--json", "tree", "tasks"],
        vec!["tree"],
        vec!["--json", "query", "kind:task"],
        vec!["query", "kind:task", "--count"],
        vec!["--json", "find", "--kind", "task"],
        vec!["--json", "--global", "recent"],
        vec!["--global", "recent", "--limit", "2"],
        vec!["--json", "--global", "grep", "needle"],
        vec!["--global", "grep", "-l", "needle"],
        vec!["--json", "--global", "grep", "-c", "needle"],
        vec!["grep", "-i", "NEEDLE", "tasks"],
        vec!["cat", &parent],
        vec!["--json", "--global", "search", "needle", "--route", "fts"],
        vec!["--json", "task", "next"],
        vec!["task", "next"],
        vec!["--json", "task", "show", &parent],
        vec!["task", "show", &parent],
        vec!["--json", "task", "subtasks", &parent],
        vec!["--json", "item", "show", &parent],
        vec!["item", "show", &parent, "--preview", "6"],
        vec!["--json", "stat", &parent],
        vec!["stat", &parent],
        vec!["--json", "related", &parent],
        vec!["related", &parent, "--depth", "2"],
        vec!["--json", "blob", "ls"],
        vec!["--json", "history", "tasks.md"],
        vec!["history", "tasks.md"],
        vec!["--json", "inv", "ls"],
        vec!["inv", "ls"],
        vec!["inv", "verbs", "memory/proj/bug"],
        vec!["--json", "inv", "kinds", "memory/proj/bug"],
        vec!["--json", "inv", "frontier", "memory/proj/bug"],
        vec!["inv", "frontier", "memory/proj/bug"],
        vec!["inv", "tombstones", "memory/proj/bug"],
        vec!["inv", "digest", "memory/proj/bug", "--dry-run"],
        vec!["--json", "ns", "ls"],
        vec!["ns", "ls", "tasks"],
    ];
    for args in &reads {
        let (h, r) = (host(args, &host_repo), remote(args, &client_repo));
        assert!(
            h.status.success() && r.status.success(),
            "{args:?}: host {}; remote {}",
            String::from_utf8_lossy(&h.stderr),
            String::from_utf8_lossy(&r.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&r.stdout),
            String::from_utf8_lossy(&h.stdout),
            "{args:?}: the daemon answered differently from the host"
        );
    }

    // An investigation started from the container is homed by the repo it runs in, as on the host.
    let started = remote(&["--json", "inv", "new", "debugging", "bug2"], &client_repo);
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&started.stdout).unwrap();
    assert_eq!(v["ns"], "memory/proj/bug2", "{v}");

    // A namespace moved from the container moves on the host.
    let moved = remote(
        &["ns", "mv", "memory/proj/bug2", "memory/proj/bug3"],
        &client_repo,
    );
    assert!(
        moved.status.success(),
        "{}",
        String::from_utf8_lossy(&moved.stderr)
    );
    assert!(host_ok(&["ns", "ls", "memory/proj"], &root).contains("memory/proj/bug3"));

    // The ambient scope was applied through the daemon, not dropped: inside the repo `task next`
    // lists the repo's tasks and not the one captured outside it; `--global` lists that one too.
    let next = String::from_utf8(remote(&["task", "next"], &client_repo).stdout).unwrap();
    assert!(next.contains("sibling needle"), "{next}");
    assert!(!next.contains("outside the repo"), "{next}");
    let global =
        String::from_utf8(remote(&["--global", "task", "next"], &client_repo).stdout).unwrap();
    assert!(global.contains("outside the repo"), "{global}");
    let grep = remote(&["grep", "needle"], &client_repo);
    assert!(
        grep.stdout.is_empty() && grep.status.code() == Some(1),
        "grep's ambient scope is the repo's namespace, which holds no items — exit 1, like grep: {}",
        String::from_utf8_lossy(&grep.stdout)
    );

    // Search defaults to FTS through the daemon, which embeds nothing; asking for more is refused.
    let out = remote(&["search", "needle"], &client_repo);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = remote(&["search", "needle", "--route", "hybrid"], &client_repo);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("only --route fts"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = remote(&["task", "mirror"], &client_repo);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("jkb task mirror: not available"),
        "a partly served group names the verb it refused: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = remote(&["cat", "task:nope"], &client_repo);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no item with uid `task:nope`"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !client_home.join(".jkb/jkb.db").exists(),
        "no read opened a database of its own"
    );
    serve.stop();
}

/// The task-mutate set (tasks S6.2) through `jkb serve`, from a client with the container's home and
/// working directory: the writes land in the host's database and print what the host CLI prints, and
/// the ones that would have the host's sync write a file outside `~/repos` — the only host directory
/// the container sees — are refused.
#[test]
#[allow(clippy::too_many_lines)] // one walk: fixture, writes, their effects, refusals
fn the_task_writes_go_through_the_daemon_and_stop_at_the_container_s_view() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let host_home = root.join("host-home");
    let client_home = root.join("container-home");
    let host_repo = host_home.join("repos/proj");
    let client_repo = client_home.join("repos/proj");
    let notes = host_home.join("Documents/notes");
    for dir in [&host_repo, &client_repo, &notes] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let db = root.join("host.db");
    let token = root.join("daemon/token");
    let host = |args: &[&str], cwd: &Path| {
        jkb(&db)
            .args(args)
            .env("HOME", &host_home)
            .current_dir(cwd)
            .output()
            .unwrap()
    };
    let text = |out: &std::process::Output| String::from_utf8_lossy(&out.stdout).into_owned();
    let ok = |out: std::process::Output, what: &str| {
        assert!(
            out.status.success(),
            "{what}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };
    for (ns, dir) in [("repos/proj", &host_repo), ("docs/notes", &notes)] {
        ok(
            host(&["mount", "create", ns, dir.to_str().unwrap()], &root),
            "mount",
        );
    }
    let uid_of = |out: &std::process::Output| -> String {
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["uid"].as_str().unwrap().to_owned()
    };
    let outside = uid_of(&ok(
        host(&["--json", "task", "add", "a note +docs/notes"], &host_repo),
        "host add outside",
    ));
    // Bound to a file outside ~/repos, as a task the retired `tasks` serializer filed there was.
    {
        let (outside, file) = (
            outside.clone(),
            format!("file://{}/tasks.md#note", notes.display()),
        );
        jkb_core::Db::open(&db)
            .unwrap()
            .write_txn("t", move |c, m| {
                let id = jkb_core::item::id_for_uid(c, &outside)?.expect("the task");
                jkb_core::binding::set(
                    c,
                    m,
                    id,
                    &file,
                    Some(jkb_types::SyncMode::Bidirectional),
                    None,
                )
            })
            .unwrap();
    }
    let dep = uid_of(&ok(
        host(&["--json", "task", "add", "a dependency"], &host_repo),
        "host add dep",
    ));

    let (mut serve, url) = Daemon::spawn({
        let mut cmd = jkb(&db);
        cmd.args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
            .arg(&token)
            .env("HOME", &host_home);
        cmd
    });
    let remote = |args: &[&str]| {
        jkb_bare()
            .args(args)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOME", &client_home)
            .env_remove("JKB_DB")
            .current_dir(&client_repo)
            .output()
            .unwrap()
    };

    // A task added from the container with no placement is homed by the container's directory, as on
    // the host.
    let ambient = ok(
        remote(&["--json", "task", "add", "captured here"]),
        "remote add",
    );
    let v: serde_json::Value = serde_json::from_slice(&ambient.stdout).unwrap();
    assert_eq!(v["home"], "tasks/repos/proj/inbox", "{v}");
    // One placed in the repo's namespace is homed there, and managed like every task.
    let added = ok(
        remote(&["--json", "task", "add", "remote work !p3 +repos/proj"]),
        "remote add homed",
    );
    let v: serde_json::Value = serde_json::from_slice(&added.stdout).unwrap();
    assert_eq!(v["home"], "repos/proj", "{v}");
    let uid = v["uid"].as_str().unwrap().to_owned();

    // Each write prints what the host CLI prints for the same write.
    for args in [
        vec!["task", "set", &uid, "--priority", "1"],
        vec!["task", "tag", "add", &uid, "size=s"],
        vec!["--json", "task", "tag", "add", &uid, "area=api"],
        vec!["task", "edit", &uid, "--append", "more", "detail"],
        vec!["task", "depend", &uid, &dep],
        vec!["--json", "task", "place", &uid, "views/mine"],
    ] {
        let from_client = ok(remote(&args), &format!("remote {args:?}"));
        let from_host = ok(host(&args, &host_repo), &format!("host {args:?}"));
        assert_eq!(text(&from_client), text(&from_host), "{args:?}");
    }
    // Unplacing twice is not the same write twice — the second removes nothing — so it is checked
    // on its own.
    let unplaced = ok(remote(&["task", "unplace", &uid, "views/mine"]), "unplace");
    assert!(
        text(&unplaced).contains("(1 mirror(s) removed)"),
        "{}",
        text(&unplaced)
    );
    let claimed = ok(
        remote(&[
            "--json",
            "task",
            "claim",
            &uid,
            "--owner",
            "agent:container",
        ]),
        "claim",
    );
    let v: serde_json::Value = serde_json::from_slice(&claimed.stdout).unwrap();
    assert_eq!(v["acquired"], true, "{v}");
    let refused = remote(&["--json", "task", "claim", &uid, "--owner", "agent:other"]);
    let v: serde_json::Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(v["acquired"], false, "a held task is not taken: {v}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("agent:container"),
        "the lifecycle's reason names the holder: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    let why = ok(remote(&["--json", "task", "why", &uid]), "why");
    assert_eq!(
        text(&why),
        text(&ok(
            host(&["--json", "task", "why", &uid], &host_repo),
            "host why"
        ))
    );
    ok(
        remote(&["task", "release", &uid, "--owner", "agent:container"]),
        "release",
    );

    // The host sees every write.
    let shown: serde_json::Value = serde_json::from_slice(
        &ok(host(&["--json", "task", "show", &uid], &host_repo), "show").stdout,
    )
    .unwrap();
    assert_eq!(shown["priority"], 1, "{shown}");
    assert!(
        shown["content"].as_str().unwrap().ends_with("more detail"),
        "{shown}"
    );
    let tags: Vec<String> = shown["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            format!(
                "{}={}",
                t["facet"].as_str().unwrap(),
                t["value"].as_str().unwrap()
            )
        })
        .collect();
    assert!(
        tags.contains(&"size=s".to_owned()) && tags.contains(&"area=api".to_owned()),
        "{tags:?}"
    );

    // A write to a task bound to a file outside ~/repos is refused, before anything changes.
    let refusals: Vec<Vec<&str>> = vec![
        vec!["task", "set", &outside, "--priority", "1"],
        vec!["task", "edit", &outside, "rewritten"],
        vec!["task", "claim", &outside, "--owner", "agent:container"],
    ];
    for args in &refusals {
        let out = remote(args);
        assert!(!out.status.success(), "{args:?} was served");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("host files to be written") || err.contains("refused through the daemon"),
            "{args:?}: {err}"
        );
    }
    let untouched: serde_json::Value = serde_json::from_slice(
        &ok(
            host(&["--json", "task", "show", &outside], &root),
            "show outside",
        )
        .stdout,
    )
    .unwrap();
    assert!(untouched["priority"].is_null(), "{untouched}");
    // A task added there files nothing, so it is served.
    ok(
        remote(&["task", "add", "into the notes +docs/notes"]),
        "managed add outside",
    );
    serve.stop();
    // The audit trail says where each write came from: the container's through the daemon, the host's
    // from its command line.
    let actors = jkb_core::Db::open(&db)
        .unwrap()
        .read(move |c| {
            let mut stmt = c.prepare("SELECT DISTINCT actor FROM changelog")?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    assert!(
        actors.contains(&"serve".to_owned()) && actors.contains(&"cli".to_owned()),
        "{actors:?}"
    );
}

/// The dev container's path to the knowledge base, end to end through real binaries: `jkb serve` on
/// one side, `jkb` with `JKB_REMOTE` on the other. Ported commands work through the daemon; every
/// other command, `--db` and `JKB_DB`, is refused before it does anything — no database is created.
#[test]
#[allow(clippy::too_many_lines)] // one end-to-end walk through serve, client and refusals
fn remote_mode_reaches_the_daemon_and_refuses_everything_else() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("host.db");
    let token = tmp.path().join("daemon/token");
    let (mut serve, url) = Daemon::start(&db, &token);

    let client_home = tmp.path().join("container-home");
    std::fs::create_dir_all(&client_home).unwrap();
    let remote = |args: &[&str]| {
        let mut cmd = jkb_bare();
        cmd.args(args)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOME", &client_home)
            .env_remove("JKB_DB");
        cmd.output().unwrap()
    };
    let ok = |args: &[&str]| {
        let out = remote(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    ok(&["mq", "topic", "create", "claude/notify"]);
    let seq = ok(&[
        "mq",
        "send",
        "claude/notify",
        "--key",
        "k",
        "--kind",
        "notify.post",
        "--payload",
        "{}",
    ]);
    let tail = ok(&["--json", "mq", "tail", "claude/notify"]);
    let tail: serde_json::Value = serde_json::from_str(&tail).unwrap();
    assert_eq!(tail[0]["seq"].to_string(), seq.trim());

    for refused in [
        &["task", "mirror"][..],
        &["doctor", "--fix"],
        &["sync"],
        &["mount", "ls"],
        &["serve"],
    ] {
        let out = remote(refused);
        assert!(
            !out.status.success(),
            "{refused:?} must be refused remotely"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("not available with JKB_REMOTE set"),
            "{refused:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let out = remote(&[
        "--db",
        tmp.path().join("container.db").to_str().unwrap(),
        "mq",
        "topic",
        "ls",
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--db is refused"));
    // The same refusal keeps `--json`'s rule: an error line on stdout.
    let out = remote(&[
        "--json",
        "--db",
        tmp.path().join("container.db").to_str().unwrap(),
        "mq",
        "topic",
        "ls",
    ]);
    let stdout: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(stdout["error"]["code"], "bad_request", "{stdout}");
    let out = {
        let mut cmd = jkb_bare();
        cmd.args(["mq", "topic", "ls"])
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOME", &client_home)
            .env("JKB_DB", tmp.path().join("container.db"));
        cmd.output().unwrap()
    };
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("JKB_DB is set alongside JKB_REMOTE"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !tmp.path().join("container.db").exists(),
        "the refusal came before any open"
    );
    assert!(
        !client_home.join(".jkb/jkb.db").exists(),
        "remote mode never opened a default database"
    );

    serve.stop();
    // The daemon is gone: the client says so, and remembers it briefly.
    let out = remote(&["mq", "topic", "ls"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot reach jkb serve"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = remote(&["mq", "topic", "ls"]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unreachable less than"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `jkb ingest` in the container reads and parses its own file and sends the daemon only the text: the
/// document lands in the host's database, keyword-searchable and unembedded, and a source too large for
/// one request is refused with where to run it instead.
#[test]
fn ingest_through_the_daemon_sends_text_and_the_host_stores_it() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let client_home = root.join("container-home");
    std::fs::create_dir_all(&client_home).unwrap();
    let db = root.join("host.db");
    let token = root.join("daemon/token");
    let note = client_home.join("notes.md");
    std::fs::write(
        &note,
        "# Heading\n\nOnly the container can read this file: zanzibar.\n",
    )
    .unwrap();

    let (mut serve, url) = Daemon::spawn({
        let mut cmd = jkb(&db);
        cmd.args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
            .arg(&token)
            .env("HOME", root.join("host-home"));
        cmd
    });
    let remote = |args: &[&str]| {
        jkb_bare()
            .args(args)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOME", &client_home)
            .env_remove("JKB_DB")
            .current_dir(&client_home)
            .output()
            .unwrap()
    };
    let out = remote(&[
        "--json",
        "ingest",
        note.to_str().unwrap(),
        "--ns",
        "references/notes",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["embedded"], false, "{v}");
    assert!(v["warnings"].to_string().contains("`jkb index`"), "{v}");

    let found = remote(&["search", "--route", "fts", "zanzibar"]);
    assert!(
        String::from_utf8_lossy(&found.stdout).contains("references/notes"),
        "found through the daemon: {}{}",
        String::from_utf8_lossy(&found.stdout),
        String::from_utf8_lossy(&found.stderr)
    );

    // Past the cap: refused before it is sent — a body many times the cap otherwise reached the client as
    // a daemon that could not be reached.
    let big = client_home.join("big.txt");
    std::fs::write(&big, "word ".repeat(300_000)).unwrap();
    let out = remote(&["ingest", big.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("-byte request, more than")
            && String::from_utf8_lossy(&out.stderr).contains("run it on the host"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serve.stop();

    // Stored by the host: the document is there, and nothing of the container's file but its text.
    let blob_count = || {
        let out = jkb(&db).args(["--json", "blob", "ls"]).output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
        v.as_array().map_or(0, Vec::len)
    };
    assert_eq!(blob_count(), 0, "no source blob from the container");
    let listed = jkb(&db)
        .args(["--global", "query", "kind:document"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("Heading"),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );
    // The host's own ingest of the file still addresses it by its bytes and keeps them.
    let out = jkb(&db)
        .args(["ingest", note.to_str().unwrap(), "--ns", "references/notes"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(blob_count(), 1, "the host's ingest stores its source");
}

/// **`jkb mcp` runs in the dev container** (tasks S6.4, design-s6-4.md K): every tool is an op through
/// `jkb serve`, a task it creates is on the host, and search defaults to the route the daemon serves.
#[test]
fn the_mcp_server_serves_its_tools_through_the_daemon() {
    use std::io::{BufRead as _, Write as _};
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("host.db");
    let token = tmp.path().join("daemon/token");
    // Started in a checkout of a mounted repo, as Claude Code starts it, so a task it creates is
    // filed in that repo's Open work › Inbox.
    let repo = repo_t(&db);
    let (serve, url) = Daemon::start(&db, &token);
    let client_home = tmp.path().join("container-home");
    std::fs::create_dir_all(&client_home).unwrap();

    let mut child = jkb_bare()
        .arg("mcp")
        .current_dir(&repo)
        .env("JKB_REMOTE", &url)
        .env("JKB_REMOTE_TOKEN_FILE", &token)
        .env("HOME", &client_home)
        .env_remove("JKB_DB")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut ask = |msg: serde_json::Value, answered: bool| -> Option<serde_json::Value> {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
        answered.then(|| serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap())
    };
    let init = ask(
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                        "clientInfo": { "name": "t", "version": "0" } } }),
        true,
    )
    .unwrap();
    assert!(init.get("result").is_some(), "{init}");
    ask(
        serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        false,
    );
    let created = ask(
        serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "task_create",
                        "arguments": { "title": "from the container !p1", "priority": 2 } } }),
        true,
    )
    .unwrap();
    let text = created["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    let body: serde_json::Value =
        serde_json::from_str(text).unwrap_or_else(|_| panic!("{created}"));
    let uid = body["uid"].as_str().unwrap().to_owned();
    let found = ask(
        serde_json::json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "search", "arguments": { "query": "container" } } }),
        true,
    )
    .unwrap();
    assert!(
        found["result"]["isError"] != true && found.get("error").is_none(),
        "search defaults to the route the daemon serves: {found}"
    );
    let hybrid = ask(
        serde_json::json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "search",
                        "arguments": { "query": "container", "route": "hybrid" } } }),
        true,
    )
    .unwrap();
    assert!(
        hybrid.get("error").is_some() || hybrid["result"]["isError"] == true,
        "the daemon embeds nothing: {hybrid}"
    );
    drop(stdin);
    let _ = child.wait();

    // On the host: the title word for word, and the priority given.
    let shown = jkb(&db)
        .args(["--json", "task", "show", &uid])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(v["content"], "from the container !p1", "{v}");
    assert_eq!(v["priority"], 2, "{v}");
    drop(serve);
}

/// A task's workflow from the command line (design D52.5, D52.10): the default strategy waits on the
/// operator's design approval, each step is a verb, and the Stop hook keeps a session going while the
/// next step is one it drives — once per stop — and lets it stop when the operator acts next.
#[test]
fn a_workflow_walks_from_the_cli_and_the_stop_hook_asks_only_when_the_session_drives() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("jkb.db");
    let uid = add_task(&db, "workflow walk");
    let show = || -> serde_json::Value {
        let out = jkb(&db)
            .args(["--json", "workflow", "show", &uid])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let stop_as = |active: bool, drive: Option<&str>| -> String {
        let mut cmd = assert_cmd::Command::from_std(jkb(&db));
        match drive {
            Some(d) => cmd.env("JKB_DRIVE", d),
            None => cmd.env_remove("JKB_DRIVE"),
        };
        let out = cmd
            .args(["workflow", "next", &uid, "--stop-hook"])
            .write_stdin(serde_json::json!({ "stop_hook_active": active }).to_string())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let stop = |active: bool| stop_as(active, Some("1"));
    let w = show();
    assert_eq!(
        stop_as(false, None),
        "",
        "a session that did not opt in is never held, whatever acts next"
    );
    assert_eq!(w["phase"], "design");
    assert_eq!(w["source"], "default:design-reviewed");
    assert!(
        stop(false).contains("\"decision\":\"block\""),
        "a designer acts next"
    );
    assert_eq!(
        stop(true),
        "",
        "once per stop: a stop already sent back is let through"
    );

    jkb(&db)
        .args(["workflow", "fire", &uid, "submit_design"])
        .assert()
        .success()
        .stdout(predicate::str::contains("now design_review"));
    assert_eq!(
        stop(false),
        "",
        "the operator approves designs: the session may stop"
    );
    jkb(&db)
        .args(["workflow", "fire", &uid, "approve_design"])
        .assert()
        .success();
    jkb(&db)
        .args(["workflow", "fire", &uid, "submit_systemic"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("needs a written reason"));
    jkb(&db)
        .args(["workflow", "fire", &uid, "submit_work"])
        .assert()
        .success();
    jkb(&db)
        .args(["workflow", "observe", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("nothing to do: still review"));
    let block = stop(false);
    assert!(block.contains("reviewer"), "{block}");

    jkb(&db)
        .args(["workflow", "dot", "direct"])
        .assert()
        .success()
        .stdout(predicate::str::contains("digraph"));
    jkb(&db)
        .args(["workflow", "strategies"])
        .assert()
        .success()
        .stdout(predicate::str::contains("* design-reviewed"))
        .stdout(predicate::str::contains("autonomous"));
    jkb(&db)
        .args(["role", "matrix"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "| permission | operator | coordinator",
        ));
}

/// A role token through `jkb serve` (D52.3): `JKB_AGENT_TOKEN` is the bearer, the daemon serves the
/// principal it names, and what the role does not allow is refused — with the roles that may.
#[test]
fn a_role_token_is_served_as_its_role_through_the_daemon() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("jkb.db");
    let token = dir.path().join("daemon/token");
    let uid = add_task(&db, "reviewed work");
    let out = jkb(&db)
        .args([
            "role", "grant", "reviewer", "--task", &uid, "--agent", "rev-1", "--export",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let line = String::from_utf8(out.stdout).unwrap();
    let grant = line
        .trim()
        .strip_prefix("export JKB_AGENT_TOKEN=")
        .unwrap_or_else(|| panic!("{line}"))
        .to_owned();
    let (_serve, url) = Daemon::start(&db, &token);
    let as_reviewer = || {
        let mut cmd = assert_cmd::Command::from_std(jkb_bare());
        cmd.env("HOME", dir.path())
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("JKB_AGENT_TOKEN", &grant)
            .env_remove("JKB_DB");
        cmd
    };
    as_reviewer()
        .args(["role", "whoami"])
        .assert()
        .success()
        .stdout(predicate::str::contains("grant:"))
        .stdout(predicate::str::contains("reviewer"));
    as_reviewer()
        .args(["--global", "task", "edit", &uid, "--append", "sneaky"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("refused"));
    as_reviewer()
        .args(["workflow", "fire", &uid, "submit_design"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("designer"));
    // The operator sees the grant, and revoking it locks the token out.
    jkb(&db)
        .args(["role", "ls"])
        .assert()
        .success()
        .stdout(predicate::str::contains("rev-1"));
}

/// The attestation hook end to end (D52.9): with the container credential under `$HOME`, a
/// `PreToolUse` for a Bash command that runs `jkb` comes back rewritten to carry a ticket; the ticket
/// authenticates as the harness said — the main session as the container's coordinator, a subagent as
/// its mapped type's role — and `PostToolUse` ends it. A command that does not run `jkb` is left alone.
#[test]
#[allow(clippy::too_many_lines)] // one end-to-end scenario, read top to bottom
fn the_attestation_hook_puts_a_ticket_on_a_jkb_command_and_takes_it_back() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("jkb.db");
    let token = dir.path().join("daemon/token");
    let (_serve, url) = Daemon::start(&db, &token);
    // The operator, on the host: the container credential and the agent-type map.
    let operator = |args: &[&str]| {
        let mut cmd = assert_cmd::Command::from_std(jkb(&db));
        cmd.env("HOME", dir.path()).args(args).assert().success();
    };
    operator(&["role", "rotate-container", "--write"]);
    // setup.sh re-runs keep a live credential rather than revoking every worker minted from it.
    let mut again = assert_cmd::Command::from_std(jkb(&db));
    again
        .env("HOME", dir.path())
        .args(["role", "rotate-container", "--write", "--keep-live"])
        .assert()
        .success()
        .stdout(predicate::str::contains("is live; kept"));
    operator(&["role", "map", "reviewer", "reviewer"]);
    let credential = dir.path().join(".jkb-container/credential");
    assert!(
        credential.exists(),
        "written where the container's bind reads it"
    );

    let hook = |payload: serde_json::Value| -> String {
        let mut cmd = assert_cmd::Command::from_std(jkb_bare());
        let out = cmd
            .env("HOME", dir.path())
            .env("JKB_REMOTE", &url)
            .env_remove("JKB_DB")
            .args(["attest", "hook"])
            .write_stdin(payload.to_string())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "the hook never fails a tool call: {out:?}"
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let ticket_of = |out: &str| -> String {
        let v: serde_json::Value = serde_json::from_str(out).unwrap_or_else(|_| panic!("{out}"));
        let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(cmd.ends_with("; jkb role whoami"), "{cmd}");
        cmd.split_once("JKB_ATTEST=")
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    };
    let whoami = |ticket: &str| {
        let mut cmd = assert_cmd::Command::from_std(jkb_bare());
        cmd.env("HOME", dir.path())
            .env("JKB_REMOTE", &url)
            .env("JKB_ATTEST", ticket)
            .env_remove("JKB_DB")
            .args(["role", "whoami"])
            .output()
            .unwrap()
    };
    let pre = |tool: &str, agent: Option<(&str, &str)>, command: &str| {
        let mut p = serde_json::json!({
            "hook_event_name": "PreToolUse", "session_id": "sess-1", "tool_name": "Bash",
            "tool_use_id": tool, "tool_input": { "command": command, "description": "d" },
        });
        if let Some((id, ty)) = agent {
            p["agent_id"] = serde_json::json!(id);
            p["agent_type"] = serde_json::json!(ty);
        }
        hook(p)
    };

    assert_eq!(
        pre("t0", None, "ls -la"),
        "",
        "not a jkb command: untouched"
    );
    let main = ticket_of(&pre("t1", None, "jkb role whoami"));
    let out = whoami(&main);
    assert!(out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        said.contains("session:sess-1") && said.contains("coordinator"),
        "{said}"
    );

    let sub = ticket_of(&pre("t2", Some(("ag-7", "reviewer")), "jkb role whoami"));
    let said = String::from_utf8_lossy(&whoami(&sub).stdout).into_owned();
    assert!(
        said.contains("reviewer@ag-7") && said.contains("reviewer"),
        "{said}"
    );

    hook(serde_json::json!({
        "hook_event_name": "PostToolUse", "session_id": "sess-1", "tool_use_id": "t1",
        "tool_name": "Bash", "tool_input": { "command": "jkb role whoami" },
    }));
    let out = whoami(&main);
    assert!(!out.status.success(), "released at PostToolUse");
    hook(serde_json::json!({
        "hook_event_name": "SubagentStop", "session_id": "sess-1", "agent_id": "ag-7",
    }));
    assert!(!whoami(&sub).status.success(), "released at SubagentStop");

    // A call the harness denied has its ticket parked — dead, though the denial quoted it — until the
    // same agent retries the same command, which gets it back: the retried line is byte-identical to
    // the one a /permissions grant names, whether the model retries its own text or the quoted one.
    let line = |out: &str| -> String {
        let v: serde_json::Value = serde_json::from_str(out).unwrap_or_else(|_| panic!("{out}"));
        v["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = pre("t5", Some(("ag-8", "reviewer")), "jkb role whoami");
    let (denied, denied_line) = (ticket_of(&first), line(&first));
    hook(serde_json::json!({
        "hook_event_name": "PermissionDenied", "session_id": "sess-1", "tool_name": "Bash",
        "agent_id": "ag-8", "agent_type": "reviewer", "tool_use_id": "t5",
        "tool_input": { "command": denied_line, "description": "d" }, "reason": "classifier",
    }));
    assert!(
        !whoami(&denied).status.success(),
        "a parked ticket authenticates nothing"
    );
    let retry = pre("t6", Some(("ag-8", "reviewer")), &denied_line);
    assert_eq!(
        line(&retry),
        denied_line,
        "the retry carries the granted text"
    );
    assert!(
        whoami(&denied).status.success(),
        "live again, for the retry"
    );
    hook(serde_json::json!({
        "hook_event_name": "PermissionDenied", "session_id": "sess-1", "tool_name": "Bash",
        "agent_id": "ag-8", "agent_type": "reviewer", "tool_use_id": "t6",
        "tool_input": { "command": denied_line, "description": "d" }, "reason": "classifier",
    }));
    let retry = pre("t7", Some(("ag-8", "reviewer")), "jkb role whoami");
    assert_eq!(line(&retry), denied_line, "the model's own spelling too");
    hook(serde_json::json!({
        "hook_event_name": "SubagentStop", "session_id": "sess-1", "agent_id": "ag-8",
    }));

    // A run request the session filed and stopped waiting for: the operator's answer reaches the
    // session as context on its next tool call — any tool — once, and never on the one after.
    let filed = pre("t3", None, "jkb exec request --no-wait");
    let ticket = filed
        .split_once("JKB_ATTEST=")
        .unwrap()
        .1
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let out = assert_cmd::Command::from_std(jkb_bare())
        .env("HOME", dir.path())
        .env("JKB_REMOTE", &url)
        .env("JKB_ATTEST", &ticket)
        .env_remove("JKB_DB")
        .args([
            "exec",
            "request",
            "--no-wait",
            "--target",
            "container",
            "--dir",
        ])
        .arg(&work)
        .args(["--reason", "land it", "--", "make", "land"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&format!("you will be told when {id} ends")),
        "{out:?}"
    );
    let read = || {
        hook(serde_json::json!({
            "hook_event_name": "PostToolUse", "session_id": "sess-1", "tool_use_id": "t4",
            "tool_name": "Read", "tool_input": { "file_path": "/x" },
        }))
    };
    assert_eq!(read(), "", "nothing has happened to it yet");
    jkb(&db)
        .args(["exec", "decline", &id, "--note", "ask for make check"])
        .assert()
        .success();
    let said: serde_json::Value = serde_json::from_str(&read()).unwrap();
    let context = said["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        context.starts_with(&format!(
            "[jkb run request] {id} declined: ask for make check: land it"
        )),
        "{context}"
    );
    assert_eq!(said["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert_eq!(read(), "", "delivered once");
}

/// A quote beginning with `-` (a Markdown list item) is a value, not a flag, in every quote option
/// (`--find`, `--insert-after`, `design span --find`), in the separated spelling — the one that
/// needs `allow_hyphen_values` (`--find=- x` parses without it).
#[test]
fn a_quote_that_begins_with_a_dash_is_a_value() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let listed = jkb(&db)
        .args(["--json", "design", "create", "List", "--repo", "jkb"])
        .args(["--body=- one\n- two\n"])
        .output()
        .unwrap();
    assert!(listed.status.success(), "{listed:?}");
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    let list_uid = listed["uid"].as_str().unwrap().to_owned();
    let list_version = || -> String {
        let out = jkb(&db)
            .args(["--json", "design", "cat", &list_uid])
            .output()
            .unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        doc["version"].as_str().unwrap().to_owned()
    };
    jkb(&db)
        .args(["design", "edit", &list_uid, "--base", &list_version()])
        .args(["--find", "- one", "--replace", "- uno"])
        .assert()
        .success();
    jkb(&db)
        .args(["design", "edit", &list_uid, "--base", &list_version()])
        .args(["--insert-after", "- two", "--text", "!"])
        .assert()
        .success();
    jkb(&db)
        .args(["design", "span", &list_uid, "--base", &list_version()])
        .args(["--find", "- uno"])
        .assert()
        .success();
    jkb(&db)
        .args(["design", "cat", &list_uid, "--plain"])
        .assert()
        .success()
        .stdout("- uno\n- two!\n");
}

/// The design edit loop an agent runs (D53.4): `cat` for the text and its version token, `edit` by
/// quote against that token — merged over an edit made since — then a span approved and changed.
#[test]
fn a_design_is_edited_by_quote_against_the_version_read() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let out = jkb(&db)
        .args([
            "--json", "design", "create", "Code", "Factory", "--repo", "jkb",
        ])
        .args(["--body", "The app reads the database. It writes nothing."])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let created: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let uid = created["uid"].as_str().unwrap().to_owned();
    let version = || -> String {
        let out = jkb(&db)
            .args(["--json", "design", "cat", &uid])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        doc["version"].as_str().unwrap().to_owned()
    };
    let base = version();
    jkb(&db)
        .args(["design", "edit", &uid, "--base", &base])
        .args(["--insert-after", "The app", "--text", " (desktop)"])
        .assert()
        .success();
    jkb(&db)
        .args(["design", "edit", &uid, "--base", &base])
        .args(["--find", "writes nothing", "--replace", "writes via ops"])
        .assert()
        .success()
        .stdout(predicate::str::contains("update 3"));
    jkb(&db)
        .args(["design", "cat", &uid, "--plain"])
        .assert()
        .success()
        .stdout("The app (desktop) reads the database. It writes via ops.");
    // A quote that is not in the version read is refused, never guessed at.
    jkb(&db)
        .args(["design", "edit", &uid, "--base", &base])
        .args(["--find", "(desktop)", "--replace", "x"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not in the version you read"));

    let out = jkb(&db)
        .args(["--json", "design", "span", &uid, "--base", &version()])
        .args(["--find", "It writes via ops."])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let span = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["span"]
        .as_str()
        .unwrap()
        .to_owned();
    jkb(&db)
        .args(["design", "approve", &span, "--base", &version()])
        .assert()
        .success()
        .stdout(predicate::str::contains("APPROVED"));
    jkb(&db)
        .args(["design", "cat", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "⟦{span} APPROVED⟧It writes via ops.⟦/{span}⟧"
        )));
    // Replacing approved words is a pending change, and the edit names it (D53.5). `jkb undo`
    // reverts the edit as a forward update, so the text is back — and, the words put back being the
    // words removed, approved again with nothing to approve.
    jkb(&db)
        .args(["design", "edit", &uid, "--base", &version()])
        .args(["--find", "via ops", "--replace", "via the daemon"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "change:  {}.",
            span.trim_start_matches("span:")
        )))
        .stdout(predicate::str::contains("removes \"via ops\""))
        .stdout(predicate::str::contains("adds    \"via the daemon\""))
        .stdout(predicate::str::contains("demoted:").not());
    jkb(&db).args(["undo"]).assert().success();
    jkb(&db)
        .args(["design", "cat", &uid, "--plain"])
        .assert()
        .success()
        .stdout("The app (desktop) reads the database. It writes via ops.");
    // *Discuss* (D53.5): the prompt the app starts Claude with is this command's output.
    jkb(&db)
        .args(["design", "prompt", "discuss", &uid, "--range", "0..7"])
        .args(["--base", &base])
        .assert()
        .success()
        .stdout(predicate::str::contains("```\nThe app\n```"))
        .stdout(predicate::str::contains(format!("--base {base}")))
        .stdout(predicate::str::contains(format!("jkb design cat {uid}")));
    jkb(&db)
        .args(["design", "prompt", "discuss", &uid, "--range", "7"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("<start>..<end>"));
}

/// D53.5 through the CLI: an insertion inside an approved span is a pending change — no split, no
/// demotion — `jkb design edit` names it, `design cat` marks it, and `jkb undo` takes it back.
#[test]
fn a_design_edit_names_the_change_it_made_and_undo_takes_it_back() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let uid = json(&[
        "design",
        "create",
        "Factory",
        "--repo",
        "jkb",
        "--body",
        "It writes via ops.",
    ])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let version = || {
        json(&["design", "cat", &uid])["version"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let span = json(&[
        "design",
        "span",
        &uid,
        "--base",
        &version(),
        "--find",
        "It writes via ops.",
    ])["span"]
        .as_str()
        .unwrap()
        .to_owned();
    jkb(&db)
        .args(["design", "approve", &span, "--base", &version()])
        .assert()
        .success();
    let out = jkb(&db)
        .args(["design", "edit", &uid, "--base", &version()])
        .args(["--insert-after", "writes ", "--text", "only "])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(
        said.contains(&format!("change:  {}.", span.trim_start_matches("span:"))),
        "{said}"
    );
    assert!(said.contains("adds    \"only \""), "{said}");
    assert!(!said.contains("demoted:"), "{said}");
    let marked = json(&["design", "cat", &uid])["marked"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        marked,
        format!("⟦{span} APPROVED⟧It writes ⟦+⟧only ⟦/+⟧via ops.⟦/{span}⟧")
    );
    jkb(&db).args(["undo"]).assert().success();
    assert_eq!(
        json(&["design", "cat", &uid])["marked"].as_str().unwrap(),
        format!("⟦{span} APPROVED⟧It writes via ops.⟦/{span}⟧")
    );
}

/// D53.5 through the CLI: `jkb design cat` lists each pending change by its handle, `jkb design
/// approve <design> --change <handle>` approves that one, and `--base` alone approves the rest of
/// what was read — new text given a passage of its own — with no span named anywhere.
#[test]
fn a_design_is_approved_by_its_changes_through_the_cli() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let uid = json(&[
        "design",
        "create",
        "Factory",
        "--repo",
        "jkb",
        "--body",
        "It writes via ops. It reads rows.",
    ])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let version = || {
        json(&["design", "cat", &uid])["version"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // Nothing approved yet: the whole text is new, and approving the design gives it its passage.
    jkb(&db)
        .args(["design", "approve", &uid, "--base", &version()])
        .assert()
        .success()
        .stdout(predicate::str::contains("approved:"))
        .stdout(predicate::str::contains("new text"));
    jkb(&db)
        .args(["design", "edit", &uid, "--base", &version()])
        .args(["--find", "via ops", "--replace", "via the daemon"])
        .assert()
        .success();
    jkb(&db)
        .args(["design", "edit", &uid, "--base", &version()])
        .args(["--find", "rows", "--replace", "items"])
        .assert()
        .success();
    let (read, doc) = (version(), json(&["design", "cat", &uid]));
    let handles: Vec<String> = doc["spans"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["changes"].as_array().unwrap().iter())
        .map(|c| c["handle"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(handles.len(), 2, "{doc}");
    let shown = jkb(&db).args(["design", "cat", &uid]).output().unwrap();
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(shown.contains("changes:"), "{shown}");
    for h in &handles {
        assert!(shown.contains(&format!("change:  {h} ")), "{shown}");
    }
    // The second change by its handle, then the rest with the same read.
    jkb(&db)
        .args([
            "design",
            "approve",
            &uid,
            "--base",
            &read,
            "--change",
            &handles[1],
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("change:  {}", handles[0])));
    jkb(&db)
        .args(["design", "approve", &uid, "--base", &read])
        .assert()
        .success()
        .stdout(predicate::str::contains("approved:"));
    jkb(&db)
        .args(["design", "approve", &uid, "--base", &read])
        .assert()
        .success()
        .stdout(predicate::str::contains("nothing to approve"));
    let marked = json(&["design", "cat", &uid])["marked"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        !marked.contains("⟦+⟧") && !marked.contains("⟦-"),
        "{marked}"
    );
    assert!(
        marked.contains("APPROVED⟧It writes via the daemon. It reads items."),
        "{marked}"
    );
}

/// Text inserted after a passage's last words is outside every span: `jkb design cat` lists it
/// under `changes:` by a `new.` handle, and `jkb design approve --change` approves it by that handle.
#[test]
fn new_text_after_a_passage_is_listed_and_approved_by_its_handle_through_the_cli() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let uid = json(&[
        "design",
        "create",
        "Factory",
        "--repo",
        "jkb",
        "--body",
        "It writes via ops.",
    ])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let version = || {
        json(&["design", "cat", &uid])["version"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    jkb(&db)
        .args(["design", "approve", &uid, "--base", &version()])
        .assert()
        .success();
    jkb(&db)
        .args(["design", "edit", &uid, "--base", &version()])
        .args(["--insert-after", "via ops.", "--text", " More."])
        .assert()
        .success();
    let read = version();
    let shown = jkb(&db).args(["design", "cat", &uid]).output().unwrap();
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(shown.contains("changes:"), "{shown}");
    let line = shown
        .lines()
        .find(|l| l.starts_with("change:  new."))
        .unwrap_or_else(|| panic!("no new-text change: {shown}"));
    let handle = line
        .trim_start_matches("change:  ")
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    assert!(shown.contains("adds    \"More.\""), "{shown}");
    jkb(&db)
        .args([
            "design", "approve", &uid, "--base", &read, "--change", &handle,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("approved:"));
    let shown = jkb(&db).args(["design", "cat", &uid]).output().unwrap();
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(!shown.contains("change:"), "{shown}");
}

/// Execution plans (D53.6) through the CLI: a plan with steps, a span staged into a step, a task
/// under it, and the *Play* prompts the app starts Claude with.
#[test]
fn a_plan_is_built_and_played_through_the_cli() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let uid = json(&[
        "design",
        "create",
        "Factory",
        "--repo",
        "jkb",
        "--body",
        "Scaffold the app.",
    ])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let plan = json(&[
        "design", "plan", "create", &uid, "First", "cut", "--step", "scaffold", "--step", "deploy",
    ]);
    let plan_uid = plan["uid"].as_str().unwrap().to_owned();
    assert_eq!(plan["title"], "First cut");
    let step = plan["steps"][0]["uid"].as_str().unwrap().to_owned();
    jkb(&db)
        .args(["design", "plan", "step", &plan_uid, "watch", "it"])
        .assert()
        .success()
        .stdout(predicate::str::contains("3. watch it"));

    let version = json(&["design", "cat", &uid])["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let span = json(&[
        "design",
        "span",
        &uid,
        "--base",
        &version,
        "--find",
        "Scaffold the app.",
    ])["span"]
        .as_str()
        .unwrap()
        .to_owned();
    let read = json(&["design", "cat", &uid])["version"]
        .as_str()
        .unwrap()
        .to_owned();
    jkb(&db)
        .args(["design", "approve", &span, "--base", &read])
        .assert()
        .success();
    jkb(&db)
        .args(["design", "stage", &span, &step])
        .assert()
        .success()
        .stdout(predicate::str::contains("STAGED"));
    let task = json(&["task", "add", "Build the scaffold", "--under", &step])["uid"]
        .as_str()
        .unwrap()
        .to_owned();

    jkb(&db)
        .args(["design", "plan", "ls", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("stages {span} STAGED")))
        .stdout(predicate::str::contains(format!("[open] {task}")));
    jkb(&db)
        .args([
            "design",
            "prompt",
            "play",
            &plan_uid,
            "--strategy",
            "coordinated",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Workflow strategy: coordinated"))
        .stdout(predicate::str::contains(&task))
        .stdout(predicate::str::contains(&span));
    jkb(&db)
        .args(["design", "prompt", "task", &task])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("jkb task work {task}")))
        .stdout(predicate::str::contains(&plan_uid));
}

/// `jkb task show` names the plan step, plan and design a task sits under — and the root when the
/// plan's design is nested — in both outputs; a subtask reports its parent's; a task under no
/// design shows none of it, without an error.
#[test]
fn task_show_names_the_step_plan_and_design_a_task_sits_under() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let uid_of = |v: serde_json::Value| v["uid"].as_str().unwrap().to_owned();
    let root = uid_of(json(&["design", "create", "Factory", "--repo", "jkb"]));
    let child = uid_of(json(&["design", "create", "Storage", "--repo", "jkb"]));
    jkb(&db)
        .args(["design", "mv", &child, "--under", &root])
        .assert()
        .success();
    let plan = json(&[
        "design", "plan", "create", &child, "First", "cut", "--step", "scaffold", "--step",
        "database",
    ]);
    let plan_uid = plan["uid"].as_str().unwrap().to_owned();
    let step = plan["steps"][1]["uid"].as_str().unwrap().to_owned();
    let task = uid_of(json(&[
        "task", "add", "Build", "the", "schema", "--under", &step,
    ]));
    let sub = uid_of(json(&[
        "task",
        "add",
        "Write",
        "a",
        "migration",
        "--under",
        &task,
    ]));

    for t in [&task, &sub] {
        let shown = json(&["task", "show", t]);
        let place = &shown["place"];
        assert_eq!(place["step"]["uid"], step.as_str(), "{shown}");
        assert_eq!(place["step"]["title"], "database");
        assert_eq!(place["step"]["number"], 2);
        assert_eq!(place["plan"]["uid"], plan_uid.as_str());
        assert_eq!(place["plan"]["title"], "First cut");
        assert_eq!(place["design"]["uid"], child.as_str());
        assert_eq!(place["design"]["title"], "Storage");
        assert_eq!(place["root"]["uid"], root.as_str());
        assert_eq!(place["root"]["title"], "Factory");
        // Additive: the fields consumers already read are still there.
        assert_eq!(shown["uid"], t.as_str());
        jkb(&db)
            .args(["task", "show", t])
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "milestone: First cut · sprint 2. database ({step})"
            )))
            .stdout(predicate::str::contains(format!(
                "design:    Storage ({child}), under Factory ({root})"
            )));
    }

    // A task added with no step is no longer loose: it is in its repo's Open work › Inbox.
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["--json", "task", "add", "Loose", "end"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let inboxed = uid_of(serde_json::from_slice(&out.stdout).unwrap());
    let place = json(&["task", "show", &inboxed])["place"].clone();
    assert_eq!(place["step"]["uid"], "step:inbox@t", "{place}");
    assert_eq!(place["design"]["uid"], "design:open-work@t", "{place}");
    jkb(&db)
        .args(["task", "show", &inboxed])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "milestone: Open work · sprint 1. Inbox (step:inbox@t)",
        ))
        .stdout(predicate::str::contains(
            "design:    Open work (design:open-work@t)",
        ));

    // Remote mode: the same answer crosses the daemon's wire, from the op and not a client read.
    let token = dir.path().join("daemon/token");
    let (_serve, url) = Daemon::start(&db, &token);
    let out = assert_cmd::Command::from_std(jkb_bare())
        .env("HOME", dir.path())
        .env("JKB_REMOTE", &url)
        .env("JKB_REMOTE_TOKEN_FILE", &token)
        .env_remove("JKB_DB")
        .args(["--json", "task", "show", &sub])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let remote: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(remote["place"]["step"]["uid"], step.as_str(), "{remote}");
    assert_eq!(remote["place"]["root"]["uid"], root.as_str(), "{remote}");
}

/// Design prompts (D53.6) through the CLI: the *New prompt* text, a launch recording its session
/// from the directory it runs in, and the listing with the command that resumes it.
#[test]
fn a_session_is_recorded_from_where_it_starts_and_listed_with_its_resume() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let created = jkb(&db)
        .args(["--json", "design", "create", "Factory", "--repo", "jkb"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let uid = serde_json::from_slice::<serde_json::Value>(&created.stdout).unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();

    jkb(&db)
        .args(["design", "prompt", "new", &uid, "Tighten", "the", "intro"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("jkb design cat {uid}")))
        .stdout(predicate::str::contains("Tighten the intro"));
    assert_cmd::Command::from_std(jkb(&db))
        .args(["design", "prompt", "new", &uid, "-"])
        .write_stdin("from stdin")
        .assert()
        .success()
        .stdout(predicate::str::contains("from stdin"));

    jkb(&db)
        .args(["design", "prompt", "ls", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("(no prompts)"));
    // No --cwd: the record names the directory the launch runs in, where `claude --resume` must.
    let session = "0f8fad5b-d9cb-469f-a165-70867728950e";
    let cwd = dir.path().join("it's here");
    std::fs::create_dir(&cwd).unwrap();
    let cwd = cwd.canonicalize().unwrap();
    jkb(&db)
        .current_dir(&cwd)
        .args([
            "design",
            "prompt",
            "record",
            &uid,
            "--session",
            session,
            "--launch",
            "new",
            "--subject",
            "",
            "--title",
            "New · Tighten the intro",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("prompt:{session}")));
    let quoted = format!("'{}'", cwd.display().to_string().replace('\'', r"'\''"));
    jkb(&db)
        .args(["design", "prompt", "ls", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("[new]  New · Tighten the intro"))
        .stdout(predicate::str::contains(format!(
            "resume: cd {quoted} && claude --resume {session}"
        )));
    // By repo: every live design's prompts there, each naming its design.
    jkb(&db)
        .args(["design", "prompt", "ls", "--repo", "jkb"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[new]  New · Tighten the intro"))
        .stdout(predicate::str::contains(format!("design: {uid}")));
    let listed = jkb(&db)
        .args(["--json", "design", "prompt", "ls", "--repo", "jkb"])
        .output()
        .unwrap();
    assert!(listed.status.success(), "{listed:?}");
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed["repo"], "jkb", "{listed}");
    assert_eq!(listed["prompts"][0]["design"], uid.as_str(), "{listed}");
    jkb(&db)
        .args(["design", "prompt", "ls", "--repo", "other"])
        .assert()
        .success()
        .stdout(predicate::str::contains("(no prompts)"));
    jkb(&db)
        .args([
            "design",
            "prompt",
            "record",
            &uid,
            "--session",
            "nope",
            "--launch",
            "new",
            "--title",
            "t",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not a lowercase session uuid"));
}

/// `jkb workflow agent` (D53.7): a script reads a packaged template filled in; the operator copies
/// and edits it, which the same read then answers; `export` writes it into a packaged-templates file
/// as its next version.
/// The version `crates/jkb-core/src/workflow/agents.json` packages `name` at — read, so a template's
/// next version bump does not break the export tests that count from it.
fn packaged_agent_version(name: &str) -> i64 {
    let file: serde_json::Value =
        serde_json::from_str(include_str!("../../jkb-core/src/workflow/agents.json")).unwrap();
    file["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == name)
        .and_then(|a| a["version"].as_i64())
        .unwrap()
}

#[test]
fn workflow_agent_copy_set_show_and_export() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let listed = jkb(&db)
        .args(["--json", "workflow", "agent", "list"])
        .output()
        .unwrap();
    assert!(listed.status.success());
    let v: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["name"] == "swarm-coordinator" && a["source"] == "packaged"));

    // A placeholder left empty is refused rather than run with a hole in the prompt.
    jkb(&db)
        .args([
            "workflow",
            "agent",
            "show",
            "swarm-coordinator",
            "--var",
            "status=open",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no value for"));

    jkb(&db)
        .args(["workflow", "agent", "copy", "swarm-coordinator"])
        .assert()
        .success()
        .stdout(predicate::str::contains("as swarm-coordinator v1"));
    let template = dir.path().join("t.md");
    std::fs::write(&template, "Set {{status}} on {{commands}}.").unwrap();
    jkb(&db)
        .args([
            "workflow",
            "agent",
            "set",
            "swarm-coordinator",
            "--template-file",
        ])
        .arg(&template)
        .args(["--model", "session"])
        .assert()
        .success()
        .stdout(predicate::str::contains("swarm-coordinator is now v2"));
    jkb(&db)
        .args([
            "workflow",
            "agent",
            "show",
            "swarm-coordinator",
            "--var",
            "status=open",
            "--var",
            "commands=x",
        ])
        .assert()
        .success()
        .stdout("Set open on x.");

    // Export into a copy of the packaged file: that entry moves to its next version.
    let file = dir.path().join("agents.json");
    std::fs::copy(repo_file("crates/jkb-core/src/workflow/agents.json"), &file).unwrap();
    jkb(&db)
        .args(["workflow", "agent", "export", "swarm-coordinator", "--file"])
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "swarm-coordinator packaged as v{}",
            packaged_agent_version("swarm-coordinator") + 1
        )));
    let text: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let entry = text["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "swarm-coordinator")
        .unwrap()
        .clone();
    assert_eq!(
        entry["template"],
        serde_json::json!(["Set {{status}} on {{commands}}."])
    );
    assert_eq!(entry["permissions"]["model"], serde_json::Value::Null);
}

/// `jkb workflow agent export` refuses a copy built on another packaged version than the file holds,
/// naming both, and `--override-base` exports it anyway.
#[test]
fn workflow_agent_export_refuses_a_copy_built_on_another_version() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    // Copying a packaged template to change it is one command: the edit rides in the copy.
    let bad = dir.path().join("bad.md");
    std::fs::write(&bad, "open {{brace").unwrap();
    jkb(&db)
        .args([
            "workflow",
            "agent",
            "copy",
            "swarm-coordinator",
            "--template-file",
        ])
        .arg(&bad)
        .assert()
        .failure()
        .stderr(predicate::str::contains("{{"));
    jkb(&db)
        .args(["--json", "workflow", "agent", "show", "swarm-coordinator"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"source\":\"packaged\""));
    jkb(&db)
        .args([
            "workflow",
            "agent",
            "copy",
            "swarm-coordinator",
            "--describe",
            "mine",
            "--model",
            "haiku",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("as swarm-coordinator v1"));
    let shown = jkb(&db)
        .args(["--json", "workflow", "agent", "show", "swarm-coordinator"])
        .output()
        .unwrap();
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["agent"]["describe"], "mine");
    assert_eq!(shown["agent"]["permissions"]["model"], "haiku");
    assert_eq!(shown["agent"]["version"], 1);
    let file = dir.path().join("agents.json");
    let mut upstream: serde_json::Value =
        serde_json::from_str(include_str!("../../jkb-core/src/workflow/agents.json")).unwrap();
    // Upstream moves on: the file packages the next version of its own, and the copy is still built
    // on this jkb's. Exporting it would overwrite the next version with text that never saw it, so it
    // is refused, naming both — unless overridden.
    let pv = packaged_agent_version("swarm-coordinator");
    for a in upstream["agents"].as_array_mut().unwrap() {
        if a["name"] == "swarm-coordinator" {
            a["version"] = serde_json::json!(pv + 1);
            a["template"] = serde_json::json!(["Set {{status}} upstream."]);
        }
    }
    std::fs::write(&file, serde_json::to_string_pretty(&upstream).unwrap()).unwrap();
    jkb(&db)
        .args(["workflow", "agent", "export", "swarm-coordinator", "--file"])
        .arg(&file)
        .assert()
        .failure()
        .stderr(
            predicate::str::contains(format!("built on packaged v{pv}"))
                .and(predicate::str::contains(format!(
                    "the file packages v{}",
                    pv + 1
                )))
                .and(predicate::str::contains("update jkb")),
        );
    jkb(&db)
        .args([
            "workflow",
            "agent",
            "export",
            "swarm-coordinator",
            "--override-base",
            "--file",
        ])
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "swarm-coordinator packaged as v{}",
            pv + 2
        )));
}

/// The graph `design-gate` was `reviewed-design`: both names draw it, and a definition naming
/// either is accepted and stored under the new name.
#[test]
fn the_design_gate_graph_answers_to_its_former_name() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let dot_new = jkb(&db)
        .args(["workflow", "dot", "design-gate"])
        .output()
        .unwrap();
    assert!(dot_new.status.success());
    let dot_new = String::from_utf8(dot_new.stdout).unwrap();
    assert!(dot_new.contains("digraph"), "{dot_new}");
    jkb(&db)
        .args(["workflow", "dot", "reviewed-design"])
        .assert()
        .success()
        .stdout(predicate::eq(dot_new.as_str()));
    for (name, graph) in [("gate-new", "design-gate"), ("gate-old", "reviewed-design")] {
        jkb(&db)
            .args([
                "workflow",
                "define",
                name,
                "--graph",
                graph,
                "--describe",
                "A gate.",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("defined {name}@1")));
    }
    let listed = jkb(&db)
        .args(["--json", "workflow", "strategies"])
        .output()
        .unwrap();
    assert!(listed.status.success());
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    for name in ["gate-new@1", "gate-old@1"] {
        let s = listed["strategies"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .unwrap_or_else(|| panic!("{name} in {listed}"));
        assert_eq!(s["spec"]["graph"], "design-gate", "{name}");
    }
}

/// `--describe` is required on `jkb workflow define`, also with `--from` (an altered copy is not
/// described by its base's sentence): clap refuses the call before anything reaches the daemon. An
/// empty one reaches it and is refused there. The sentence is what `workflow strategies` lists.
#[test]
fn workflow_define_requires_a_description() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    for args in [
        vec!["workflow", "define", "mine"],
        vec!["workflow", "define", "mine", "--from", "autonomous"],
    ] {
        jkb(&db).args(&args).assert().code(2).stderr(
            predicate::str::contains("the following required arguments were not provided")
                .and(predicate::str::contains("--describe")),
        );
    }
    jkb(&db)
        .args(["workflow", "define", "mine", "--describe", ""])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "a description of 1 to 500 characters",
        ));
    jkb(&db)
        .args([
            "workflow",
            "define",
            "mine",
            "--from",
            "autonomous",
            "--describe",
            "The coordinator lands without a design review.",
        ])
        .assert()
        .success();
    jkb(&db)
        .args(["workflow", "strategies"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "mine@1               The coordinator lands without a design review.",
        ));
}

/// `jkb workflow show --graph` prints the machines from the compiled tables, for a named strategy or
/// the default; without `--graph` a task is required.
#[test]
fn workflow_show_graph_prints_the_machines() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let out = jkb(&db)
        .args([
            "--json",
            "workflow",
            "show",
            "--graph",
            "--strategy",
            "coordinated",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["strategy"], "coordinated");
    assert!(v["workflow"]["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["event"] == "approve_design"
            && t["roles"] == serde_json::json!(["operator", "coordinator"])));
    assert!(!v["lifecycle"]["states"].as_array().unwrap().is_empty());
    // Every row says who fires it: an applied lifecycle row says so, rather than printing nothing.
    let text = jkb(&db)
        .args(["workflow", "show", "--graph"])
        .output()
        .unwrap();
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("strategy:  design-reviewed (design-gate graph)"),
        "{text}"
    );
    let lifecycle = text.split("\nlifecycle:\n").nth(1).unwrap();
    for row in lifecycle.lines().filter(|l| !l.trim().is_empty()) {
        let event = row.split_whitespace().nth(1).unwrap();
        let want = match event {
            "land" => " operator",
            "override" => " operator, coordinator",
            _ if row.ends_with(" observed") => " observed",
            _ => " applied",
        };
        assert!(row.ends_with(want), "{row:?}");
    }
    jkb(&db)
        .args(["workflow", "show"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--graph"));
}

/// `jkb workflow roles --json` is `workflow.roles`' answer as it stands, for a named strategy or the
/// default; the text form names every role, those no agent acts as too.
#[test]
fn workflow_roles_prints_every_role_under_the_strategy() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let out = jkb(&db)
        .args(["--json", "workflow", "roles", "--strategy", "autonomous"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: jkb_api::workflows::RolesView = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v.strategy, "autonomous");
    let coordinator = v.roles.iter().find(|r| r.name == "coordinator").unwrap();
    assert!(coordinator.lands);
    let wire: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(wire, serde_json::to_value(&v).unwrap(), "nothing dropped");
    let text = jkb(&db).args(["workflow", "roles"]).output().unwrap();
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.starts_with("strategy:  design-reviewed\n"), "{text}");
    for role in [
        "operator",
        "coordinator",
        "designer",
        "implementer",
        "reviewer",
        "systemic_reviewer",
        "investigator",
        "advocate",
        "judge",
    ] {
        assert!(text.contains(&format!("\n{role} — ")), "{role}: {text}");
    }
    assert!(
        text.contains("toggles:     approves_design off, lands off"),
        "{text}"
    );
    // Each op class with its sentence.
    assert!(
        text.contains(
            "\n    exec_request   Ask the operator to run one command, and withdraw such a request \
             its own session no longer needs.\n"
        ),
        "{text}"
    );
    jkb(&db)
        .args(["workflow", "roles", "--strategy", "no-such-strategy"])
        .assert()
        .failure();
}

/// `jkb task edit` and `jkb item edit` take the base a replace was made against (`--expected`, or
/// `--expected-file`): a note appended since makes it stale, and the replace exits non-zero having
/// written nothing.
#[test]
fn an_edit_with_a_stale_expected_base_is_refused_and_writes_nothing() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["--json", "task", "add", "Build it"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let uid = v["uid"].as_str().unwrap().to_owned();
    let content = || {
        let shown = jkb(&db)
            .args(["--json", "task", "show", &uid])
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
        v["content"].as_str().unwrap().to_owned()
    };
    let read = content();
    jkb(&db)
        .args(["task", "edit", &uid, "--append", "blocked on X"])
        .assert()
        .success();
    let noted = content();
    for cmd in ["task", "item"] {
        jkb(&db)
            .args([cmd, "edit", &uid, "Build it well", "--expected", &read])
            .assert()
            .failure()
            .stderr(predicate::str::contains("stale"));
        assert_eq!(content(), noted, "`{cmd} edit` wrote nothing");
    }
    let base = dir.path().join("base.txt");
    std::fs::write(&base, &noted).unwrap();
    jkb(&db)
        .args(["item", "edit", &uid, "Build it well", "--expected-file"])
        .arg(&base)
        .assert()
        .success();
    assert_eq!(content(), "Build it well");
    jkb(&db)
        .args(["task", "edit", &uid, "Again", "--expected", "Build it well"])
        .assert()
        .success();
    assert_eq!(content(), "Again");
    jkb(&db)
        .args(["task", "edit", &uid, "--append", "x", "--expected", "Again"])
        .assert()
        .failure();
}

/// `jkb task move`: an existing task re-parented under a plan step, answered in `--json`, a refused
/// move writing nothing, and `jkb undo` putting the old parent back.
#[test]
fn task_move_reparents_under_a_step_refuses_a_plan_and_undoes() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let design = json(&[
        "design", "create", "Factory", "--repo", "jkb", "--body", "Build.",
    ])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let plan = json(&["design", "plan", "create", &design, "Cut", "--step", "one"]);
    let plan_uid = plan["uid"].as_str().unwrap().to_owned();
    let step = plan["steps"][0]["uid"].as_str().unwrap().to_owned();
    let parent = add_task(&db, "old parent");
    let child = json(&["task", "add", "the child", "--under", &parent])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let lists = |of: &str, uid: &str| -> bool {
        let out = jkb(&db)
            .args(["--json", "task", "subtasks", of])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).contains(uid)
    };

    let moved = json(&["task", "move", &child, "--under", &step]);
    assert_eq!(
        moved,
        serde_json::json!({ "uid": child, "moved": true, "from": parent, "under": step })
    );
    assert!(lists(&step, &child) && !lists(&parent, &child));
    jkb(&db)
        .args(["design", "plan", "ls", &design])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("[open] {child}")));
    jkb(&db)
        .args(["task", "move", &child, "--under", &step])
        .assert()
        .success()
        .stdout(predicate::str::contains("unchanged"));

    // A plan holds no tasks: refused, and the step keeps it.
    jkb(&db)
        .args(["task", "move", &child, "--under", &plan_uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains("under no sprint"));
    assert!(lists(&step, &child));

    jkb(&db).args(["undo"]).assert().success();
    assert!(lists(&parent, &child), "undo puts the old parent back");
    assert!(!lists(&step, &child));
    jkb(&db)
        .args(["design", "plan", "ls", &design])
        .assert()
        .success()
        .stdout(predicate::str::contains(&child).not());
}

/// The attestation hook is the jkb the dev container runs outside the agent's sandbox, and remote
/// mode never installs the bundled assets, so the hook is what puts the subagent types a coordinator
/// starts its workers as into the container's Claude config — without a word on its stdout, which
/// is the hook protocol.
#[test]
fn the_attest_hook_installs_the_subagent_types() {
    let dir = TempDir::new().unwrap();
    let claude = dir.path().join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    let mut cmd = assert_cmd::Command::from_std(jkb_bare());
    let out = cmd
        .env("HOME", dir.path())
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("JKB_NO_AUTO_COMMANDS")
        .args(["attest", "hook"])
        .write_stdin("{}")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        out.stdout.is_empty(),
        "the install wrote to the hook's stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    for name in [
        "jkb-designer",
        "jkb-implementer",
        "jkb-reviewer",
        "jkb-systemic-reviewer",
    ] {
        let def = std::fs::read_to_string(claude.join("agents").join(format!("{name}.md")))
            .unwrap_or_else(|e| panic!("{name} was not installed: {e}"));
        assert!(def.starts_with(&format!("---\nname: {name}\n")), "{def}");
    }
}

#[test]
fn ls_of_a_path_that_names_nothing_fails_rather_than_listing_empty() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "alpha task", "+proj/x"])
        .assert()
        .success();
    jkb(&db)
        .args(["ls", "proj/typo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "neither a namespace nor an item uid",
        ));
    // An empty namespace that exists is still an empty listing, not an error.
    jkb(&db).args(["ns", "mk", "proj/empty"]).assert().success();
    jkb(&db)
        .args(["ls", "proj/empty"])
        .assert()
        .success()
        .stdout(predicate::str::contains("(empty)"));
}

/// Run `cmd` with its stdout a pipe whose reader has already gone, as `jkb … | sed 1q` leaves it.
fn output_into_a_closed_pipe(mut cmd: Command) -> std::process::Output {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    cmd.stdout(writer)
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap()
}

/// What a shell reports for a process `SIGPIPE` killed, which is what `cat` gives in the same spot.
const CLOSED_PIPE_STATUS: i32 = 141;

#[test]
fn printing_into_a_closed_pipe_ends_quietly() {
    // `println!` panics on a closed stdout ("failed printing to stdout: Broken pipe") unless
    // something catches it: status 101 and a panic report on stderr.
    let mut cmd = jkb_bare();
    cmd.args(["notify", "topic"]);
    let out = output_into_a_closed_pipe(cmd);
    assert_eq!(out.status.code(), Some(CLOSED_PIPE_STATUS), "{out:?}");
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn writing_bytes_into_a_closed_pipe_ends_quietly() {
    // `blob cat` writes with `write_all`, whose error comes back up through `run` rather than as
    // a panic — the other path a closed stdout can take.
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let bytes = b"a blob to print\n".repeat(64);
    let hash = jkb_core::blob::hash_bytes(&bytes);
    {
        let store = jkb_core::Db::open(&db).unwrap();
        let (h, b) = (hash.clone(), bytes.clone());
        store
            .write_txn("t", move |c, _| jkb_core::blob::store(c, &h, &b, None))
            .unwrap();
    }
    let mut cmd = jkb(&db);
    cmd.args(["blob", "cat", &hash]);
    let out = output_into_a_closed_pipe(cmd);
    assert_eq!(out.status.code(), Some(CLOSED_PIPE_STATUS), "{out:?}");
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `jkb task add --help` says when a task with no `--under` is refused: only when no mapping, no
/// repo its home names and no repo you are in gives a step — not whenever you are outside a repo.
#[test]
fn task_add_help_says_when_a_task_is_refused() {
    let dir = TempDir::new().unwrap();
    let out = jkb(&db_path(&dir))
        .args(["task", "add", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(help.contains("the repo its home names"), "{help}");
    assert!(
        help.contains("refused only when none of these gives a sprint"),
        "{help}"
    );
}

/// A mistyped repo in a home, from inside a mounted repo, is refused — and leaves neither the
/// mistyped `repos/<repo>` namespace nor an Open work tree for it behind.
#[test]
fn task_add_homed_in_an_unknown_repo_is_refused_and_builds_nothing() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    jkb(&db)
        .current_dir(repo_t(&db))
        .args(["task", "add", "x +repos/jbk/notes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("repo `jbk`"));
    jkb(&db)
        .args(["--global", "query", "kind:design"])
        .assert()
        .success()
        .stdout(predicate::str::contains("open-work@jbk").not());
    jkb(&db)
        .args(["ns", "ls", "repos"])
        .assert()
        .success()
        .stdout(predicate::str::contains("jbk").not());
}

/// `jkb task review file --task <uid>` files the findings under that task's plan step, and says which
/// step; without it, an unbound filing goes to the repo's Open work › Inbox.
#[test]
fn review_file_names_the_step_its_findings_went_under() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let repo = repo_t(&db);
    let step = a_step(&db);
    let out = jkb(&db)
        .current_dir(&repo)
        .args(["--json", "task", "add", "reviewed work", "--under", &step])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let task = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let result = dir.path().join("result.json");
    std::fs::write(
        &result,
        r#"{"reviewers":1,"returned":1,"findings":[{"severity":"nit","summary":"a nit"}]}"#,
    )
    .unwrap();
    let from = result.to_str().unwrap();
    let out = jkb(&db)
        .args([
            "--json",
            "task",
            "review",
            "file",
            "--findings",
            "repos/t/codereviews/r1",
        ])
        .args(["--from", from, "--task", &task])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let filed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(filed["step"], step.as_str(), "{filed}");
    jkb(&db)
        .args([
            "task",
            "review",
            "file",
            "--findings",
            "repos/t/codereviews/r2",
        ])
        .args(["--from", from])
        .assert()
        .success()
        .stdout(predicate::str::contains("in sprint step:inbox@t"));
}

/// The review coordinator's step 3 is run exactly as it is printed: rendered with the vars
/// `/review` passes, its filing command taken from the text and run from inside a mounted repo on a
/// database where nothing was filed there yet. It files the pre-existing finding in the repo's
/// triage step, homed in its backlog — the text a coordinator is told to run works.
#[test]
fn the_review_coordinators_filing_command_files_in_the_repos_triage_step() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let repo = repo_t(&db);
    let repo_s = repo.to_str().unwrap();
    let out = jkb(&db)
        .args(["workflow", "agent", "show", "review-coordinator"])
        .args(["--var", &format!("repo={repo_s}")])
        .args(["--var", "range_desc=main...HEAD"])
        .args(["--var", "stat_cmd=git diff --stat main...HEAD"])
        .args(["--var", "diff_cmd=git diff main...HEAD"])
        .args(["--var", "findings_ns=repos/t/codereviews/20261108-000000-b"])
        .args(["--var", "focus_block="])
        .args(["--var", "triage_step=step:inbox@t"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let prompt = String::from_utf8(out.stdout).unwrap();
    let line = prompt
        .lines()
        .find(|l| l.contains("jkb task add"))
        .unwrap_or_else(|| panic!("no filing command in step 3:\n{prompt}"))
        .trim();
    let command = line
        .strip_prefix(&format!("cd {repo_s} && jkb "))
        .unwrap_or_else(|| panic!("step 3 files from the repository: {line}"));
    // The flags as printed, then the quoted body and task line with their placeholders filled: the
    // summary alone is the title, and the location is the body.
    let parts: Vec<&str> = command.split('"').collect();
    let [flags, body, _, title, ..] = parts[..] else {
        panic!("a body and a task line, each quoted: {line}")
    };
    assert!(body.starts_with("<file>:<line>"), "{body}");
    assert!(title.starts_with("<summary> !p<"), "{title}");
    let flags: Vec<&str> = flags.split_whitespace().collect();
    assert_eq!(
        flags,
        [
            "task",
            "add",
            "--backlog",
            "--under",
            "step:inbox@t",
            "--body"
        ],
        "{line}"
    );
    let filed = jkb(&db)
        .current_dir(&repo)
        .arg("--json")
        .args(&flags)
        .arg("src/lib.rs:12. It says what the code did before.")
        .arg("A stale comment !p3")
        .output()
        .unwrap();
    assert!(filed.status.success(), "{filed:?}");
    let filed: serde_json::Value = serde_json::from_slice(&filed.stdout).unwrap();
    assert_eq!(filed["home"], "tasks/repos/t/.backlog", "{filed}");
    let uid = filed["uid"].as_str().unwrap();
    let shown = jkb(&db)
        .args(["--json", "task", "show", uid])
        .output()
        .unwrap();
    assert!(shown.status.success(), "{shown:?}");
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["place"]["step"]["uid"], "step:inbox@t", "{shown}");
    assert_eq!(
        shown["content"], "A stale comment\n\nsrc/lib.rs:12. It says what the code did before.",
        "{shown}"
    );
}

/// `jkb queue`: show, propose (by `--entry`), accept and move round-trip through the ops, `--json`
/// answering the queue's wire shape, and the prompt naming the command that submits an order.
#[test]
fn the_work_queue_round_trips_show_propose_accept_and_move() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let design = json(&["design", "create", "Queued", "--repo", "t"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let one = json(&["design", "plan", "create", &design, "First"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let two = json(&["design", "plan", "create", &design, "Second"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();

    let shown = json(&["queue", "show", "--repo", "t"]);
    assert_eq!(shown["repo"], "t", "{shown}");
    assert_eq!(shown["seq"], 0);
    assert_eq!(shown["stale"], true);
    assert_eq!(shown["entries"].as_array().unwrap().len(), 2, "{shown}");
    assert_eq!(shown["entries"][0]["unranked"], true);

    let prompt = jkb(&db)
        .args(["queue", "prompt", "--repo", "t"])
        .output()
        .unwrap();
    let prompt = String::from_utf8(prompt.stdout).unwrap();
    assert!(
        prompt.contains("jkb queue propose --repo t --against 0"),
        "{prompt}"
    );

    let proposed = json(&[
        "queue",
        "propose",
        "--repo",
        "t",
        "--against",
        "0",
        "--entry",
        &format!("{two}=unblocks the first"),
        "--entry",
        &format!("{one}=smaller"),
    ]);
    let seq = proposed["proposal"]["seq"].as_u64().unwrap();
    assert_eq!(
        proposed["entries"][0]["uid"],
        one.as_str(),
        "no order change yet"
    );
    let accepted = json(&[
        "queue",
        "accept",
        "--repo",
        "t",
        "--proposal",
        &seq.to_string(),
    ]);
    assert_eq!(accepted["entries"][0]["uid"], two.as_str(), "{accepted}");
    assert_eq!(accepted["entries"][0]["reason"], "unblocks the first");
    assert_eq!(accepted["stale"], false, "{accepted}");

    let moved = json(&["queue", "move", &one, "--repo", "t", "--to", "1"]);
    assert_eq!(moved["entries"][0]["uid"], one.as_str(), "{moved}");
    assert_eq!(moved["entries"][0]["pinned"], true);

    jkb(&db)
        .args([
            "queue",
            "accept",
            "--repo",
            "t",
            "--proposal",
            &seq.to_string(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no pending proposal"));

    let text = jkb(&db)
        .args(["queue", "show", "--repo", "t"])
        .output()
        .unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains(&format!("jkb design prompt play {one}")),
        "{text}"
    );

    let all = json(&["queue", "show", "--all-repos"]);
    assert_eq!(all["global"]["global"], true, "{all}");
    assert_eq!(all["queues"].as_array().unwrap().len(), 1, "{all}");
}

// ---------------------------------------------------------------------------------------------
// `jkb trace hook`: the harness hook that folds an agent's activity into the spool
// ---------------------------------------------------------------------------------------------

const TRACE_SESSION: &str = "5f0c2a1e-7b7d-4c4e-9a63-2d1f0e8b9c11";
const TRACE_AGENT: &str = "a1b2c3d4e5f6a7b8";

/// The Claude Code fixture logs, copied under `home`; returns the main log's path.
fn trace_logs(home: &Path) -> std::path::PathBuf {
    let fixtures = manifest_dir().join("src/harness/claude_code/fixtures");
    let projects = home.join("projects");
    let subs = projects.join(TRACE_SESSION).join("subagents");
    std::fs::create_dir_all(&subs).unwrap();
    let main = projects.join(format!("{TRACE_SESSION}.jsonl"));
    std::fs::copy(fixtures.join(format!("{TRACE_SESSION}.jsonl")), &main).unwrap();
    std::fs::copy(
        fixtures
            .join(TRACE_SESSION)
            .join("subagents")
            .join(format!("agent-{TRACE_AGENT}.jsonl")),
        subs.join(format!("agent-{TRACE_AGENT}.jsonl")),
    )
    .unwrap();
    main
}

/// Run `jkb trace hook` with `payload` on stdin and HOME at `home`: it must exit 0 and print nothing.
fn trace_hook(home: &Path, payload: &str, envs: &[(&str, &str)]) {
    let mut cmd = assert_cmd::Command::from_std(jkb_bare());
    cmd.args(["trace", "hook"])
        .env("HOME", home)
        .env_remove("JKB_TRACE_DIR")
        .env_remove("JKB_TRACE")
        .env_remove("JKB_HARNESS");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.write_stdin(payload.to_owned())
        .assert()
        .success()
        .stdout("");
}

/// Every spool line under `home`, as JSON values.
fn spool_lines(home: &Path) -> Vec<serde_json::Value> {
    let root = home.join(".jkb/logs/trace");
    let mut out = Vec::new();
    let Ok(days) = std::fs::read_dir(&root) else {
        return out;
    };
    for d in days.flatten() {
        if !d.file_name().to_string_lossy().starts_with("20") {
            continue;
        }
        for f in std::fs::read_dir(d.path()).unwrap().flatten() {
            for line in std::fs::read_to_string(f.path()).unwrap().lines() {
                out.push(serde_json::from_str(line).unwrap());
            }
        }
    }
    out
}

#[test]
fn trace_hook_writes_the_spool_for_stop_subagent_stop_and_session_end() {
    let home = TempDir::new().unwrap();
    let main = trace_logs(home.path());
    let main_s = main.to_string_lossy().into_owned();
    trace_hook(
        home.path(),
        &serde_json::json!({"hook_event_name": "Stop", "session_id": TRACE_SESSION, "transcript_path": main_s})
            .to_string(),
        &[],
    );
    let lines = spool_lines(home.path());
    let kinds =
        |lines: &[serde_json::Value], k: &str| lines.iter().filter(|l| l["kind"] == k).count();
    assert_eq!(kinds(&lines, "turn"), 5, "{lines:?}");
    assert_eq!(kinds(&lines, "tool"), 3);
    assert_eq!(kinds(&lines, "prompt"), 1);
    assert!(home
        .path()
        .join(format!(".jkb/logs/trace/state/{TRACE_SESSION}.main.off"))
        .is_file());

    // A second Stop with nothing new writes nothing new.
    trace_hook(
        home.path(),
        &serde_json::json!({"hook_event_name": "Stop", "session_id": TRACE_SESSION, "transcript_path": main_s})
            .to_string(),
        &[],
    );
    assert_eq!(spool_lines(home.path()).len(), lines.len());

    trace_hook(
        home.path(),
        &serde_json::json!({"hook_event_name": "SubagentStop", "session_id": TRACE_SESSION,
                            "transcript_path": main_s, "agent_id": TRACE_AGENT,
                            "agent_type": "jkb-implementer"})
        .to_string(),
        &[],
    );
    let lines = spool_lines(home.path());
    let agent = lines
        .iter()
        .find(|l| l["kind"] == "agent")
        .expect("the agent's run");
    assert_eq!(agent["agent_type"], "jkb-implementer");
    assert_eq!(agent["agent_id"], TRACE_AGENT);

    // SessionEnd prunes day directories past the retention, and only those.
    let trace = home.path().join(".jkb/logs/trace");
    std::fs::create_dir_all(trace.join("2000-01-01")).unwrap();
    std::fs::create_dir_all(trace.join("not-a-day")).unwrap();
    trace_hook(
        home.path(),
        &serde_json::json!({"hook_event_name": "SessionEnd", "session_id": TRACE_SESSION, "transcript_path": main_s})
            .to_string(),
        &[],
    );
    assert!(!trace.join("2000-01-01").exists(), "an old day is removed");
    assert!(
        trace.join("not-a-day").exists(),
        "only day directories are touched"
    );
    assert!(trace.join("state").exists());
    assert!(!spool_lines(home.path()).is_empty(), "today's day is kept");
}

#[test]
fn trace_hook_is_silent_and_succeeds_whatever_goes_wrong() {
    let stop = |main: &str| {
        serde_json::json!({"hook_event_name": "Stop", "session_id": TRACE_SESSION, "transcript_path": main})
            .to_string()
    };
    // A missing log.
    let home = TempDir::new().unwrap();
    trace_hook(home.path(), &stop("/nonexistent/x.jsonl"), &[]);
    assert!(spool_lines(home.path()).is_empty());
    // Garbage on stdin.
    trace_hook(home.path(), "{{{ not json", &[]);
    trace_hook(home.path(), "", &[]);
    // An unwritable spool: a file where its directory should be.
    let home = TempDir::new().unwrap();
    let main = trace_logs(home.path());
    std::fs::create_dir_all(home.path().join(".jkb/logs")).unwrap();
    std::fs::write(home.path().join(".jkb/logs/trace"), b"in the way").unwrap();
    trace_hook(home.path(), &stop(&main.to_string_lossy()), &[]);
    let log = std::fs::read_to_string(home.path().join(".jkb/logs/trace-hook.log")).unwrap();
    assert!(log.contains("could not write the spool"), "{log}");
    // Turned off.
    let home = TempDir::new().unwrap();
    let main = trace_logs(home.path());
    trace_hook(
        home.path(),
        &stop(&main.to_string_lossy()),
        &[("JKB_TRACE", "0")],
    );
    assert!(!home.path().join(".jkb/logs/trace").exists());
}

/// The hook runs outside the agent's sandbox and writes under `~/.jkb`, which the sandbox can write.
/// A link planted at any of its write sites, or at a directory on the way to one, must not carry the
/// write to the file it names: each is refused, the target is untouched, and the hook still exits 0.
#[cfg(unix)]
#[test]
fn trace_hook_never_writes_through_a_planted_link() {
    use std::os::unix::fs::symlink;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let today = jkb_core::trace::spool::day_name(i64::try_from(now).unwrap());
    // (where the link goes, relative to HOME; whether it names a directory)
    let sites: [(&str, bool); 8] = [
        (".jkb/logs/trace/state/SESSION.main.off", false),
        (".jkb/logs/trace/state/SESSION.main.off.tmp", false),
        (".jkb/logs/trace/state", true),
        (".jkb/logs/trace/TODAY", true),
        (".jkb/logs/trace", true),
        (".jkb/logs/trace-hook.log", false),
        (".jkb/logs", true),
        (".jkb", true),
    ];
    for (site, is_dir) in sites {
        let home = TempDir::new().unwrap();
        let main = trace_logs(home.path());
        let victim = home.path().join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("settings.json"), "IMPORTANT USER CONFIG").unwrap();
        let at = home.path().join(
            site.replace("SESSION", TRACE_SESSION)
                .replace("TODAY", &today),
        );
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        if is_dir {
            symlink(&victim, &at).unwrap();
        } else {
            symlink(victim.join("settings.json"), &at).unwrap();
        }
        let main_s = main.to_string_lossy().into_owned();
        for event in ["Stop", "SessionEnd"] {
            trace_hook(
                home.path(),
                &serde_json::json!({"hook_event_name": event, "session_id": TRACE_SESSION,
                                    "transcript_path": main_s})
                .to_string(),
                &[],
            );
        }
        assert_eq!(
            std::fs::read_to_string(victim.join("settings.json")).unwrap(),
            "IMPORTANT USER CONFIG",
            "{site}: the hook wrote through the link"
        );
        let names: Vec<_> = std::fs::read_dir(&victim)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            ["settings.json"],
            "{site}: the hook created files behind the link"
        );
        assert!(
            std::fs::symlink_metadata(&at)
                .unwrap()
                .file_type()
                .is_symlink(),
            "{site}: the link itself is left as it was"
        );
    }
}

/// Post the body `body` to `uid`'s channel `channel` as the operator, with `extra` flags.
fn board_post(
    db: &Path,
    uid: &str,
    channel: &str,
    extra: &[&str],
    body: &str,
) -> serde_json::Value {
    let out = assert_cmd::Command::from_std(jkb(db))
        .args([
            "--json",
            "board",
            "post",
            uid,
            "--channel",
            channel,
            "--stdin",
        ])
        .args(extra)
        .write_stdin(body)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// `jkb board post`, `read`, `topics` and `wait` round-trip, `task show` prints the topic's line, and
/// `role matrix` shows the deliberation roles.
#[test]
#[allow(clippy::too_many_lines)] // one deliberation end to end
fn the_message_board_round_trips_through_the_cli() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("jkb.db");
    let uid = add_task(&db, "decide storage");
    let opened = board_post(&db, &uid, "storage", &["--options", "A,B"], "A or B?");
    assert_eq!(opened["kind"], "post");
    assert_eq!(opened["created_channel"], true);
    let case = board_post(
        &db,
        &uid,
        "storage",
        &["--kind", "case", "--option", "A"],
        "A",
    );
    assert_eq!(
        (case["kind"].as_str(), case["round"].as_i64()),
        (Some("case"), Some(1))
    );
    // Human output names the post and its address.
    assert_cmd::Command::from_std(jkb(&db))
        .args(["board", "post", &uid, "--stdin"])
        .write_stdin("a finding-like note")
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("(post) in {uid}#main")));
    // The channel is a flag: a `#` address is refused, with the spelling to use.
    jkb(&db)
        .args(["board", "read", &format!("{uid}#storage")])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--channel storage"));
    let out = jkb(&db)
        .args(["--json", "board", "read", &uid, "--channel", "storage"])
        .output()
        .unwrap();
    let read: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let channel = &read["channels"][0];
    assert_eq!(channel["posts"].as_array().unwrap().len(), 2);
    assert_eq!(channel["state"]["expected"], serde_json::json!(["A", "B"]));
    assert_eq!(channel["state"]["answered"], serde_json::json!(["A"]));
    assert_eq!(channel["posts"][1]["author"]["role"], "operator");
    let out = jkb(&db)
        .args(["--json", "board", "topics"])
        .output()
        .unwrap();
    let topics: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(topics[0]["name"], uid.as_str());
    assert_eq!(topics[0]["channels"][0]["name"], "storage");
    jkb(&db)
        .args(["task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "board:     {uid} — #storage round 1/3, 1 post, 1 case, open; #main 1 post"
        )));
    let out = jkb(&db)
        .args(["--json", "task", "show", &uid])
        .output()
        .unwrap();
    let shown: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["board"]["name"], uid.as_str());

    // A wait: a channel not created yet exits 4, an unmet condition times out with 3 and names who
    // has not answered, and a forged wake-up does not end it.
    let wait = |args: &[&str]| {
        jkb(&db)
            .args(["board", "wait", &uid, "--poll-ms", "200"])
            .args(args)
            .output()
            .unwrap()
    };
    assert_eq!(
        wait(&["--channel", "nope", "--timeout", "1s"])
            .status
            .code(),
        Some(4)
    );
    let timed_out = wait(&["--channel", "storage", "--timeout", "1s"]);
    assert_eq!(timed_out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&timed_out.stdout).contains("not answered: B"));
    let forged = jkb(&db)
        .args([
            "board",
            "wait",
            &uid,
            "--channel",
            "storage",
            "--timeout",
            "2s",
            "--poll-ms",
            "200",
        ])
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(400));
    jkb(&db)
        .args([
            "mq",
            "send",
            "board",
            "--key",
            &format!("{uid}#storage"),
            "--kind",
            "board.posted",
            "--payload",
            "{}",
            "--producer",
            "jkb-board",
        ])
        .assert()
        .success();
    assert_eq!(forged.wait_with_output().unwrap().status.code(), Some(3));
    // The last expected case ends the wait within a poll interval or so of its post.
    let waiting = jkb(&db)
        .args([
            "--json",
            "board",
            "wait",
            &uid,
            "--channel",
            "storage",
            "--timeout",
            "30s",
            "--poll-ms",
            "200",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let posted_at = std::time::Instant::now();
    board_post(
        &db,
        &uid,
        "storage",
        &["--kind", "case", "--option", "B"],
        "B",
    );
    let done = waiting.wait_with_output().unwrap();
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    assert!(
        posted_at.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        posted_at.elapsed()
    );
    let checked: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(checked["met"], true);
    assert_eq!(checked["state"]["answered"], serde_json::json!(["A", "B"]));
    // Every waiter's consumer group was deleted on its way out.
    let out = jkb(&db)
        .args(["--json", "mq", "group", "ls", "board"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let groups = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(!groups.contains("board-wait-"), "{groups}");

    // A board channel binds only an attested subagent; the operator is none.
    jkb(&db)
        .args([
            "role",
            "attach",
            &uid,
            "--channel",
            "storage",
            "--option",
            "A",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("attested subagent"));
    jkb(&db)
        .args(["role", "matrix"])
        .assert()
        .success()
        .stdout(predicate::str::contains("judge"))
        .stdout(predicate::str::contains("board_post"));
}

/// A plan step in repo `t` of a design titled `design`, its step worded `step`, by uid.
fn step_worded(db: &Path, design: &str, step: &str) -> String {
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let d = json(&["design", "create", design, "--repo", "t"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    json(&["design", "plan", "create", &d, "Plan", "--step", step])["steps"][0]["uid"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// File the open-task cap's worth of tasks under `step`.
fn fill_step(db: &Path, step: &str) {
    for i in 0..jkb_core::plan::SPRINT_OPEN_CAP {
        jkb(db)
            .current_dir(repo_t(db))
            .args(["task", "add", &format!("filler {i}"), "--under", step])
            .assert()
            .success();
    }
}

#[test]
fn task_add_refused_for_a_full_step_prints_suggestions() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let full = step_worded(&db, "Sessions", "running agents");
    fill_step(&db, &full);
    let better = step_worded(&db, "Health", "doctor reports overloaded steps");
    jkb(&db)
        .current_dir(repo_t(&db))
        .args([
            "task",
            "add",
            "doctor misses overloaded steps",
            "--under",
            &full,
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "already holds 10 open tasks (cap 10)",
        ))
        .stderr(predicate::str::contains("in milestone `Plan`"))
        .stderr(predicate::str::contains("the sprints it best matches"))
        .stderr(predicate::str::contains(&better));
    // As JSON too, with the matches.
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args([
            "--json",
            "task",
            "add",
            "doctor misses overloaded steps",
            "--under",
            &full,
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["code"], "step_full");
    assert_eq!(v["suggested"][0]["uid"], better.as_str(), "{v}");
}

#[test]
fn task_add_over_cap_records_the_reason() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let full = step_worded(&db, "Sessions", "running agents");
    fill_step(&db, &full);
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args([
            "--json",
            "task",
            "add",
            "one more agent fix",
            "--under",
            &full,
            "--over-cap",
            "the sweep's last piece",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let uid = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let shown = jkb(&db)
        .args(["--json", "task", "show", &uid])
        .output()
        .unwrap();
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert!(
        shown["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["facet"] == "over-cap" && t["value"] == "the sweep's last piece"),
        "{shown}"
    );
    // And doctor warns about the step, without failing on it.
    jkb(&db)
        .args(["doctor"])
        .assert()
        .stdout(predicate::str::contains("oversized sprints: 1 (cap 10;"))
        .stdout(predicate::str::contains(format!(
            "{full}  Sessions \u{203a} Plan \u{203a} running agents  11 open, 1 over-cap"
        )))
        .stdout(predicate::str::contains(format!(
            "jkb design milestone split {full} <text> --move <uid>… --dry-run"
        )));
}

/// Every subcommand of `jkb design milestone` answers under its older name too: `plan` for
/// `milestone`, `step` for `sprint`, `--step` for `--sprint`.
#[test]
fn design_milestone_and_design_plan_are_the_same_command() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let d = json(&["design", "create", "Area", "--repo", "t"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let new = json(&[
        "design",
        "milestone",
        "create",
        &d,
        "Ship",
        "--sprint",
        "one",
        "--step",
        "two",
    ]);
    let old = json(&["design", "plan", "create", &d, "Old", "--step", "a"]);
    assert_eq!(new["steps"].as_array().unwrap().len(), 2, "{new}");
    let (m, p) = (new["uid"].as_str().unwrap(), old["uid"].as_str().unwrap());
    let added = json(&["design", "milestone", "sprint", m, "three"]);
    assert_eq!(added["steps"][2]["text"], "three");
    let added = json(&["design", "plan", "step", p, "b"]);
    assert_eq!(added["steps"][1]["text"], "b");
    for name in ["milestone", "plan"] {
        assert_eq!(json(&["design", name, "show", m])["uid"], m);
        let listed = json(&["design", name, "ls", &d]);
        assert_eq!(listed["plans"].as_array().unwrap().len(), 2, "{listed}");
    }
    // The split, under both names, and its dry run.
    let step = new["steps"][0]["uid"].as_str().unwrap().to_owned();
    let mut tasks = Vec::new();
    for i in 0..2 {
        let out = jkb(&db)
            .current_dir(repo_t(&db))
            .args([
                "--json",
                "task",
                "add",
                &format!("work {i}"),
                "--under",
                &step,
            ])
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        tasks.push(v["uid"].as_str().unwrap().to_owned());
    }
    jkb(&db)
        .args([
            "design",
            "milestone",
            "split",
            &step,
            "one,",
            "the",
            "rest",
            "--move",
            &tasks[1],
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("dry run: nothing was written"))
        .stdout(predicate::str::contains("sprint 2. one, the rest"))
        .stdout(predicate::str::contains("(1 of 10 open)  (new)"));
    assert_eq!(
        json(&["design", "milestone", "show", m])["steps"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "the dry run wrote nothing"
    );
    assert_cmd::Command::from_std(jkb(&db))
        .args(["design", "plan", "split", &step, "one, the rest", "--stdin"])
        .write_stdin(format!("{}\n", tasks[1]))
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("milestone {m}")))
        .stdout(predicate::str::contains("(new)"));
    assert_eq!(
        json(&["design", "milestone", "show", m])["steps"][1]["tasks"][0]["uid"],
        tasks[1].as_str()
    );
}

/// `jkb design milestone --help` and its subcommands say what a sprint is, never the older "coarse
/// stage".
#[test]
fn help_never_says_coarse_stage() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    for args in [
        vec!["design", "milestone", "--help"],
        vec!["design", "milestone", "create", "--help"],
        vec!["design", "milestone", "sprint", "--help"],
        vec!["design", "milestone", "split", "--help"],
    ] {
        let out = jkb(&db).args(&args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains("coarse"), "{args:?}: {text}");
        assert!(text.contains("sprint"), "{args:?}: {text}");
    }
    let out = jkb(&db)
        .args(["design", "milestone", "create", "--help"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("up to 10 tasks"),
        "{out:?}"
    );
}

/// The `place` `jkb task show --json` answers keeps its keys through the rename: `plan` and
/// `step`, never `milestone` or `sprint`.
#[test]
fn task_show_json_is_unchanged() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let step = step_worded(&db, "Area", "first");
    let out = jkb(&db)
        .current_dir(repo_t(&db))
        .args(["--json", "task", "add", "a piece", "--under", &step])
        .output()
        .unwrap();
    let uid = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let out = jkb(&db)
        .args(["--json", "task", "show", &uid])
        .output()
        .unwrap();
    let shown: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut keys: Vec<&str> = shown["place"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["design", "plan", "step"], "{shown}");
    let mut step_keys: Vec<&str> = shown["place"]["step"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    step_keys.sort_unstable();
    assert_eq!(step_keys, ["number", "title", "uid"], "{shown}");
}

#[test]
fn task_move_many_dry_run_prints_the_plan() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let from = step_worded(&db, "Area", "first");
    let to = step_worded(&db, "Area", "second");
    let uids: Vec<String> = (0..2)
        .map(|i| {
            let out = jkb(&db)
                .current_dir(repo_t(&db))
                .args([
                    "--json",
                    "task",
                    "add",
                    &format!("mover {i}"),
                    "--under",
                    &from,
                ])
                .output()
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["uid"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    jkb(&db)
        .args([
            "task",
            "move",
            &uids[0],
            &uids[1],
            "--under",
            &to,
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "would move {} from {from} to {to}",
            uids[0]
        )))
        .stdout(predicate::str::contains("dry run: 2 of 2 would move"));
    // Nothing moved; then from stdin, for real, and one undo puts both back.
    let in_from = |uid: &str| -> bool {
        let out = jkb(&db)
            .args(["--json", "task", "subtasks", &from])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(uid)
    };
    assert!(
        in_from(&uids[0]) && in_from(&uids[1]),
        "a dry run moves nothing"
    );
    assert_cmd::Command::from_std(jkb(&db))
        .args(["task", "move", "--stdin", "--under", &to])
        .write_stdin(format!("{}\n\n{}\n", uids[0], uids[1]))
        .assert()
        .success()
        .stdout(predicate::str::contains("2 of 2 moved"));
    assert!(!in_from(&uids[0]) && !in_from(&uids[1]));
    jkb(&db).args(["undo"]).assert().success();
    assert!(
        in_from(&uids[0]) && in_from(&uids[1]),
        "one undo puts both back"
    );
}

#[test]
fn suggest_step_prints_matches() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let doctor = step_worded(&db, "Health", "doctor reports overloaded steps");
    step_worded(&db, "Sessions", "running agents");
    jkb(&db)
        .args([
            "task",
            "suggest-sprint",
            "doctor",
            "warns",
            "on",
            "overloaded",
            "steps",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "{doctor}  Health \u{203a} Plan \u{203a} doctor reports overloaded steps  (0 open)  \
             matched: "
        )));
    // The older name is an alias.
    let out = jkb(&db)
        .args(["--json", "task", "suggest-step", "nothing", "alike"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["steps"], serde_json::json!([]));
    assert_eq!(v["full"], serde_json::json!([]));
}

/// When every sprint a task matches is full, `suggest-sprint` names the milestone to add a sprint
/// to rather than suggesting unrelated sprints.
#[test]
fn suggest_sprint_names_the_milestone_to_extend_when_every_match_is_full() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let full = step_worded(&db, "Sessions", "running agents");
    fill_step(&db, &full);
    jkb(&db)
        .args(["task", "suggest-sprint", "running", "agents", "again"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "every sprint it matches is full: add a sprint to milestone Plan (plan:",
        ))
        .stdout(predicate::str::contains(format!(
            "jkb design milestone split {full}"
        )));
}

/// `jkb design grant-record` grants a task a record edit of one design, says so once (a second grant
/// is `already granted`), and `jkb task show` lists it as `record edit:` beside the tag it sets.
#[test]
fn a_record_edit_is_granted_through_the_cli_and_task_show_lists_it() {
    let dir = TempDir::new().unwrap();
    let db = db_path(&dir);
    let json = |args: &[&str]| -> serde_json::Value {
        let out = jkb(&db).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let step = a_step(&db);
    let task = json(&["task", "add", "Record the rule", "--under", &step])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let recorded = json(&["design", "create", "Recorded", "--repo", "t"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    jkb(&db)
        .args(["design", "grant-record", &recorded, "--task", &task])
        .assert()
        .success()
        .stdout(format!("granted {recorded} to {task}\n"));
    jkb(&db)
        .args(["design", "grant-record", &recorded, "--task", &task])
        .assert()
        .success()
        .stdout(format!("already granted {recorded} to {task}\n"));
    jkb(&db)
        .args(["task", "show", &task])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "record edit: {recorded}\n"
        )))
        .stdout(predicate::str::contains(format!("record={recorded}")));
    assert_eq!(
        json(&["task", "show", &task])["record_grants"],
        serde_json::json!([recorded])
    );
    // Another repository's design is refused, naming both.
    let elsewhere = json(&["design", "create", "Elsewhere", "--repo", "u"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    jkb(&db)
        .args(["design", "grant-record", &elsewhere, "--task", &task])
        .assert()
        .failure()
        .stderr(predicate::str::contains("within one repository"));
}
