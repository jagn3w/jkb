use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jkb_core::check_run::{self, Allocation, StoredRun};
use jkb_core::Db;
use jkb_types::check::{
    utc_timestamp, CheckDrop, CheckOutcome, CheckRunHead, CheckRunTail, FinishedVia, RecorderRole,
    RunState, DROP_VERSION,
};

use super::{fill, Collector, Daemon, Fate, Filled, Serving};

const PORT: u16 = 7117;

fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn head(ago_ms: u64) -> CheckRunHead {
    CheckRunHead {
        repo: "jkb".into(),
        command: "./scripts/check.sh --fast".into(),
        cwd: String::new(),
        commit_sha: "1".repeat(40),
        tree: "a".repeat(40),
        base: None,
        task: None,
        started_at: utc_timestamp(now_ms() - ago_ms),
        clean_before: true,
    }
}

fn tail() -> CheckRunTail {
    CheckRunTail {
        outcome: CheckOutcome::Pass,
        exit_code: Some(0),
        duration_ms: Some(5),
        steps: None,
        scope: None,
        excerpt: Some("SECRET-TAIL".into()),
        clean_after: true,
        from_file: false,
    }
}

fn pass_tail() -> CheckRunTail {
    CheckRunTail {
        excerpt: None,
        ..tail()
    }
}

fn alloc(db: &Db, ago_ms: u64) -> (i64, String) {
    let h = head(ago_ms);
    match db
        .write_txn("t", move |c, m| {
            check_run::allocate(c, m, &h, "implementer@a1", RecorderRole::Implementer)
        })
        .unwrap()
    {
        Allocation::Allocated { id, key } => (id, key),
        other @ Allocation::AtCap { .. } => panic!("{other:?}"),
    }
}

fn state_of(db: &Db, id: i64) -> RunState {
    match db
        .read(move |c| check_run::get_stored(c, id))
        .unwrap()
        .unwrap()
    {
        StoredRun::Finished(r) => {
            assert_eq!(r.finished_via, Some(FinishedVia::Drop));
            RunState::Finished
        }
        StoredRun::Unfinished(u) => u.state,
    }
}

/// A canonical temporary root (macOS's temp directory is reached through a link, which the
/// collector refuses), and its collector.
fn setup() -> (tempfile::TempDir, PathBuf, Collector) {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path())
        .unwrap()
        .join("check-results");
    let collector = Collector::new(root.clone(), PORT);
    collector.ensure_dir().unwrap();
    (tmp, root, collector)
}

fn drop_bytes(id: i64, key: &str, tail: CheckRunTail) -> Vec<u8> {
    serde_json::to_vec(&CheckDrop {
        version: DROP_VERSION,
        run_id: id,
        finish_key: key.to_owned(),
        tail,
        dropped_at: utc_timestamp(now_ms()),
        why: "check.finish: unauthorized".into(),
    })
    .unwrap()
}

/// Write `bytes` to `dir/name` the way `jkb check run` does: to a `.tmp-` file beside it, then renamed
/// into place. A plain write is an open that truncates and then a write, and a live collector
/// scanning between the two read an empty file, refused it as bad JSON and deleted it, so the drop
/// was "collected" and its row never finished.
fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    let tmp = dir.join(format!(".{name}.tmp-test"));
    std::fs::write(&tmp, bytes).unwrap();
    std::fs::rename(&tmp, &path).unwrap();
    path
}

/// One scan against `db`, and the lines it logged.
fn scan(collector: &mut Collector, db: &Db) -> (Vec<(String, Fate)>, Vec<String>) {
    let mut lines = Vec::new();
    let fates = collector.scan(&mut |id, d| fill(db, id, d), &mut |l| {
        lines.push(l.to_owned());
    });
    (fates, lines)
}

#[test]
fn a_good_drop_fills_its_row_and_is_deleted() {
    let db = Db::open_in_memory().unwrap();
    let (_tmp, _root, mut c) = setup();
    let (id, key) = alloc(&db, 0);
    let path = write(
        &c.dir(),
        &format!("{id}.json"),
        &drop_bytes(id, &key, pass_tail()),
    );
    let (fates, lines) = scan(&mut c, &db);
    assert_eq!(fates, [(format!("{id}.json"), Fate::Recorded(id))]);
    assert_eq!(lines, [format!("check drop #{id}: recorded")]);
    assert!(!path.exists());
    assert_eq!(state_of(&db, id), RunState::Finished);
}

#[test]
fn a_refused_drop_is_logged_once_without_its_key_or_result_and_deleted() {
    let db = Db::open_in_memory().unwrap();
    let (_tmp, _root, mut c) = setup();
    let (wrong, _) = alloc(&db, 0);
    let (_, other_key) = alloc(&db, 0);
    let (spent, spent_key) = alloc(&db, 0);
    let (old, old_key) = alloc(&db, 25 * 3_600_000);
    let h = jkb_core::roles::token_hash(&spent_key);
    db.write_txn("t", move |c, m| {
        check_run::finish_by_key(c, m, spent, &h, pass_tail(), FinishedVia::Post)
    })
    .unwrap();
    db.write_txn("t", |c, m| check_run::abandon_expired(c, m))
        .unwrap();
    // Another row's key, in this row's file: its key does not name this run.
    write(
        &c.dir(),
        &format!("{wrong}.json"),
        &drop_bytes(wrong, &other_key, tail()),
    );
    write(
        &c.dir(),
        &format!("{spent}.json"),
        &drop_bytes(spent, &spent_key, tail()),
    );
    write(
        &c.dir(),
        &format!("{old}.json"),
        &drop_bytes(old, &old_key, tail()),
    );
    let (fates, lines) = scan(&mut c, &db);
    assert_eq!(fates.len(), 3, "{fates:?}");
    assert!(
        fates.iter().all(|(_, f)| matches!(f, Fate::Refused(_))),
        "{fates:?}"
    );
    assert_eq!(lines.len(), 3, "{lines:?}");
    for line in &lines {
        assert!(line.contains(": refused ("), "{line}");
        for secret in [&other_key, &spent_key, &old_key] {
            assert!(!line.contains(&secret[secret.len() - 64..]), "{line}");
        }
        assert!(!line.contains("SECRET-TAIL"), "{line}");
    }
    assert!(
        std::fs::read_dir(c.dir()).unwrap().next().is_none(),
        "all deleted"
    );
    assert_eq!(state_of(&db, wrong), RunState::Running);
    assert_eq!(state_of(&db, old), RunState::Abandoned);
    // Deleted, so a rescan logs nothing again.
    assert!(scan(&mut c, &db).1.is_empty());
}

#[test]
fn a_link_named_as_a_drop_is_unlinked_and_its_target_never_read() {
    let db = Db::open_in_memory().unwrap();
    let (tmp, _root, mut c) = setup();
    let (id, key) = alloc(&db, 0);
    // A valid drop outside the directory: had the link been followed, the row would be filled.
    let target = write(
        tmp.path(),
        "outside.json",
        &drop_bytes(id, &key, pass_tail()),
    );
    let link = c.dir().join(format!("{id}.json"));
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let (fates, lines) = scan(&mut c, &db);
    assert!(
        matches!(&fates[0].1, Fate::Refused(why) if why.contains("not a regular file")),
        "{fates:?}"
    );
    assert_eq!(lines.len(), 1);
    assert!(
        std::fs::symlink_metadata(&link).is_err(),
        "the link is gone"
    );
    assert!(target.exists(), "its target is untouched");
    assert_eq!(state_of(&db, id), RunState::Running, "never read");
}

#[test]
fn a_linked_directory_is_refused_once_and_nothing_under_it_is_read() {
    let db = Db::open_in_memory().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join(PORT.to_string())).unwrap();
    let root = base.join("check-results");
    std::os::unix::fs::symlink(&elsewhere, &root).unwrap();
    let (id, key) = alloc(&db, 0);
    let planted = write(
        &elsewhere.join(PORT.to_string()),
        &format!("{id}.json"),
        &drop_bytes(id, &key, pass_tail()),
    );
    let mut c = Collector::new(root, PORT);
    let (fates, lines) = scan(&mut c, &db);
    assert!(fates.is_empty());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("not scanned"), "{lines:?}");
    assert!(scan(&mut c, &db).1.is_empty(), "logged once per change");
    assert!(planted.exists());
    assert_eq!(state_of(&db, id), RunState::Running);
}

#[test]
fn an_oversized_a_misnamed_and_a_temporary_file_are_handled_by_name_and_size() {
    let db = Db::open_in_memory().unwrap();
    let (_tmp, _root, mut c) = setup();
    let (id, key) = alloc(&db, 0);
    let (other, _) = alloc(&db, 0);
    write(&c.dir(), &format!("{id}.json"), &vec![b' '; 300 * 1024]);
    // The body's run is not the name's.
    write(
        &c.dir(),
        &format!("{other}.json"),
        &drop_bytes(id, &key, pass_tail()),
    );
    let tmp = write(&c.dir(), &format!(".{id}.json.tmp-42"), b"half");
    let odd = write(&c.dir(), "notes.txt", b"x");
    let (fates, lines) = scan(&mut c, &db);
    let fate = |name: &str| {
        fates
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, f)| f.clone())
    };
    assert!(
        matches!(fate(&format!("{id}.json")), Some(Fate::Refused(w)) if w.contains("larger than"))
    );
    assert!(
        matches!(fate(&format!("{other}.json")), Some(Fate::Refused(w)) if w.contains("not its name's"))
    );
    assert_eq!(fate(&format!(".{id}.json.tmp-42")), Some(Fate::Skipped));
    assert_eq!(fate("notes.txt"), Some(Fate::Skipped));
    assert!(tmp.exists() && odd.exists(), "skipped, not deleted");
    assert_eq!(
        lines.iter().filter(|l| l.contains("notes.txt")).count(),
        1,
        "{lines:?}"
    );
    assert!(!lines.iter().any(|l| l.contains("tmp-42")), "{lines:?}");
    assert!(
        !scan(&mut c, &db).1.iter().any(|l| l.contains("notes.txt")),
        "an odd name is logged once"
    );
    assert_eq!(state_of(&db, id), RunState::Running);
    assert_eq!(state_of(&db, other), RunState::Running);
    // A day on, the tick deletes what is left.
    let later = std::time::SystemTime::now() + Duration::from_hours(25);
    assert_eq!(c.delete_old(later), 2);
    assert!(!tmp.exists() && !odd.exists());
}

#[test]
fn a_transient_error_keeps_the_drop_for_the_next_tick() {
    let db = Db::open_in_memory().unwrap();
    let (_tmp, _root, mut c) = setup();
    let (id, key) = alloc(&db, 0);
    let path = write(
        &c.dir(),
        &format!("{id}.json"),
        &drop_bytes(id, &key, pass_tail()),
    );
    let mut lines = Vec::new();
    let fates = c.scan(
        &mut |_, _| Filled::Transient("database is locked".into()),
        &mut |l| lines.push(l.to_owned()),
    );
    assert!(matches!(fates[0].1, Fate::Kept(_)), "{fates:?}");
    assert!(path.exists());
    let (fates, _) = scan(&mut c, &db);
    assert_eq!(fates[0].1, Fate::Recorded(id));
    assert!(!path.exists());
}

/// The collector's daemon in a test: a database, and the lines it was told.
#[derive(Clone)]
struct TestDaemon {
    db: Db,
    lines: Arc<Mutex<Vec<String>>>,
    alive: Arc<Mutex<bool>>,
    /// How many turns the collector's loop has made: it asks `serving` once a turn.
    turns: Arc<AtomicUsize>,
}

impl TestDaemon {
    fn new(db: &Db) -> Self {
        Self {
            db: db.clone(),
            lines: Arc::default(),
            alive: Arc::new(Mutex::new(true)),
            turns: Arc::default(),
        }
    }
}

impl Daemon for TestDaemon {
    fn serving(&self) -> Serving {
        self.turns.fetch_add(1, Ordering::SeqCst);
        if *self.alive.lock().unwrap() {
            Serving::Up(self.db.clone())
        } else {
            Serving::Gone
        }
    }

    fn log(&self, line: &str) {
        self.lines.lock().unwrap().push(line.to_owned());
    }
}

fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(std::time::Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_collector_creates_a_missing_directory_retries_a_failed_one_and_collects() {
    let db = Db::open_in_memory().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    // The root's place is a file: creating it fails until the file goes.
    let root = base.join("check-results");
    std::fs::write(&root, b"in the way").unwrap();
    let daemon = TestDaemon::new(&db);
    super::spawn(
        Collector::new(root.clone(), PORT),
        Duration::from_millis(50),
        daemon.clone(),
    );
    eventually("the failure is logged", || {
        daemon
            .lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("cannot create"))
    });
    std::fs::remove_file(&root).unwrap();
    let dir = root.join(PORT.to_string());
    eventually("the next tick creates it", || dir.is_dir());
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let (id, key) = alloc(&db, 0);
    let path = write(
        &dir,
        &format!("{id}.json"),
        &drop_bytes(id, &key, pass_tail()),
    );
    eventually("the drop is collected", || !path.exists());
    assert_eq!(
        state_of(&db, id),
        RunState::Finished,
        "the collector logged: {:?}",
        daemon.lines.lock().unwrap()
    );
    assert_eq!(
        daemon
            .lines
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("cannot create"))
            .count(),
        1,
        "the failure is logged once"
    );
    *daemon.alive.lock().unwrap() = false;
}

/// An idle collector sleeps until its tick: the scan's own open of the watched directory, which Linux's
/// inotify reports, must not wake it again. Without the filter in `watch` it turned about a thousand
/// times a second here. A drop renamed into the directory still wakes it, well inside a 60 s tick.
#[test]
fn an_idle_collector_sleeps_and_a_renamed_drop_still_wakes_it() {
    let db = Db::open_in_memory().unwrap();
    let (_tmp, root, collector) = setup();
    let dir = collector.dir();
    let daemon = TestDaemon::new(&db);
    super::spawn(
        Collector::new(root, PORT),
        Duration::from_mins(1),
        daemon.clone(),
    );
    eventually("the first tick runs", || {
        daemon.turns.load(Ordering::SeqCst) >= 1
    });
    // Past the first tick's scan, with the watch set.
    std::thread::sleep(Duration::from_millis(300));
    let before = daemon.turns.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(1));
    let idle = daemon.turns.load(Ordering::SeqCst) - before;
    assert!(
        idle <= 2,
        "an idle collector turned {idle} times in a second: its own scans are waking it"
    );

    let (id, key) = alloc(&db, 0);
    let path = write(
        &dir,
        &format!("{id}.json"),
        &drop_bytes(id, &key, pass_tail()),
    );
    eventually("the renamed drop is collected", || !path.exists());
    assert_eq!(state_of(&db, id), RunState::Finished);
    *daemon.alive.lock().unwrap() = false;
}
