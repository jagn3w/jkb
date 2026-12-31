//! The check-result drops `jkb serve` collects: a run whose `check.finish` failed writes its result to
//! `<results root>/<port>/<run id>.json` (`jkb check run`), and this fills the run's allocated row
//! from it through the row's own finish key ([`jkb_core::check_run::finish_by_key`]).
//!
//! **It only reads data.** The directory is one every dev-container process can write, so nothing in
//! it is trusted but the key: a name that is not `<id>.json` is never read (a `.tmp-` file is a drop
//! being written, and is skipped); an entry that is not a regular file — a link, a FIFO, a directory —
//! is unlinked unread; a file is opened relative to the directory's own descriptor with `O_NOFOLLOW`,
//! read to at most [`MAX_DROP_BYTES`], and only parsed. It executes nothing, follows no link, writes
//! nothing but the row, and deletes nothing but the entry it looked at. The directory and its parent
//! are refused outright when either is a link or not a directory: a container process can replace the
//! port's subdirectory, but not the bind's source.
//!
//! **A drop is deleted once it cannot change**: after a fill, and after a refusal that will not
//! change — a wrong or spent key, an abandoned or missing row, an invalid result, bad JSON, too large.
//! Only a transient database error keeps it, for the next tick. Each is one line in the op log,
//! "check drop #N: recorded" or "check drop #N: refused (<reason>)", never with the key, the result
//! or any bytes of the file.
//!
//! **When.** A `notify` watch on the directory wakes it within about a second of a rename, and a tick
//! (60 s in `jkb serve`) rescans for what an event missed, runs the abandon sweep
//! ([`jkb_core::check_run::abandon_expired`]) and deletes any entry older than a day. A directory that
//! is missing is created (mode 0700) at start and at every tick until it exists; `jkb serve` starts
//! whether or not it can. The watch drops read-only accesses ([`jkb_sync::is_read_only`]): the scan's
//! own open of the directory raises one on Linux, and counted it woke the next scan at once, so an
//! idle daemon spun a core. Unlinking a collected drop still wakes one more, empty, scan.

use std::collections::HashSet;
use std::ffi::CStr;
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use jkb_core::Db;
use jkb_types::check::{drop_file_id, CheckDrop, FinishedVia, DROP_VERSION, MAX_DROP_BYTES};
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};

/// How old an entry in the directory may grow before a tick deletes it, whatever it is.
pub const MAX_AGE: Duration = Duration::from_hours(24);

/// What became of one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    /// Its row was filled, and the file deleted.
    Recorded(i64),
    /// Refused for a reason that will not change, and deleted.
    Refused(String),
    /// Kept for the next tick: the database could not take it now.
    Kept(String),
    /// Not a drop to read: a `.tmp-` file, or an odd name already logged.
    Skipped,
}

/// The collector of one daemon's drop directory, `<root>/<port>`.
pub struct Collector {
    root: PathBuf,
    port: u16,
    /// The last refusal of the directory itself, so a refusal is logged once per change.
    refused_dir: Option<String>,
    /// The odd names already logged, so each is logged once.
    named: HashSet<Vec<u8>>,
}

impl Collector {
    /// The collector of `<root>/<port>`.
    #[must_use]
    pub fn new(root: PathBuf, port: u16) -> Self {
        Self {
            root,
            port,
            refused_dir: None,
            named: HashSet::new(),
        }
    }

    /// The directory it collects.
    #[must_use]
    pub fn dir(&self) -> PathBuf {
        self.root.join(self.port.to_string())
    }

    /// Create the directory (and its root) mode 0700 when missing. Says why it could not.
    ///
    /// # Errors
    /// The creation failed.
    pub fn ensure_dir(&self) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = self.dir();
        if std::fs::symlink_metadata(&dir).is_ok() {
            return Ok(());
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
    }

    /// The directory's descriptor, opened through no link: the root and the port's subdirectory are
    /// each opened `O_NOFOLLOW | O_DIRECTORY`, the second relative to the first. `Err` names why.
    fn open_dir(&self) -> Result<OwnedFd, String> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let root = fs::open(&self.root, flags, Mode::empty()).map_err(|e| {
            format!(
                "{} is not a directory jkb serve may read ({e})",
                self.root.display()
            )
        })?;
        fs::openat(&root, self.port.to_string(), flags, Mode::empty()).map_err(|e| {
            format!(
                "{} is not a directory jkb serve may read ({e})",
                self.dir().display()
            )
        })
    }

    /// Scan once: every drop in the directory, through `fill`. Answers each entry's fate, by name.
    /// `log` gets one line per drop decided, and one per directory refusal (once per change).
    pub fn scan(
        &mut self,
        fill: &mut dyn FnMut(i64, &CheckDrop) -> Filled,
        log: &mut dyn FnMut(&str),
    ) -> Vec<(String, Fate)> {
        let dir = match self.open_dir() {
            Ok(dir) => {
                self.refused_dir = None;
                dir
            }
            Err(why) => {
                if self.refused_dir.as_deref() != Some(why.as_str()) {
                    log(&format!("check drops: not scanned: {why}"));
                    self.refused_dir = Some(why);
                }
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for name in entries(&dir) {
            let shown = String::from_utf8_lossy(name.to_bytes()).into_owned();
            let fate = self.one(&dir, &name, fill, log);
            out.push((shown, fate));
        }
        out
    }

    fn one(
        &mut self,
        dir: &OwnedFd,
        name: &CStr,
        fill: &mut dyn FnMut(i64, &CheckDrop) -> Filled,
        log: &mut dyn FnMut(&str),
    ) -> Fate {
        let bytes = name.to_bytes();
        let text = String::from_utf8_lossy(bytes);
        if bytes.starts_with(b".") && text.contains(".tmp-") {
            return Fate::Skipped;
        }
        let Some(id) = std::str::from_utf8(bytes).ok().and_then(drop_file_id) else {
            if self.named.insert(bytes.to_vec()) {
                log(&format!(
                    "check drops: {:?} is not a drop file's name; left until it is a day old",
                    text.chars().take(80).collect::<String>()
                ));
            }
            return Fate::Skipped;
        };
        let fate = match read_drop(dir, name, id) {
            Err(why) => Fate::Refused(why),
            Ok(drop) => match fill(id, &drop) {
                Filled::Recorded => Fate::Recorded(id),
                Filled::Refused(why) => Fate::Refused(why),
                Filled::Transient(why) => Fate::Kept(why),
            },
        };
        match &fate {
            Fate::Recorded(_) => log(&format!("check drop #{id}: recorded")),
            Fate::Refused(why) => log(&format!("check drop #{id}: refused ({why})")),
            Fate::Kept(why) => log(&format!("check drop #{id}: kept for the next tick ({why})")),
            Fate::Skipped => {}
        }
        if matches!(fate, Fate::Recorded(_) | Fate::Refused(_)) {
            unlink(dir, name);
        }
        fate
    }

    /// Delete every entry of the directory older than [`MAX_AGE`] — drops an older daemon never
    /// collected, an odd name, a `.tmp-` file a crashed run left. Answers how many.
    pub fn delete_old(&mut self, now: SystemTime) -> usize {
        let Ok(dir) = self.open_dir() else {
            return 0;
        };
        let mut gone = 0;
        for name in entries(&dir) {
            let Ok(st) = fs::statat(&dir, name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            let at = SystemTime::UNIX_EPOCH
                + Duration::from_secs(u64::try_from(st.st_mtime).unwrap_or(0));
            if now.duration_since(at).is_ok_and(|age| age >= MAX_AGE) {
                unlink(&dir, &name);
                self.named.remove(name.to_bytes());
                gone += 1;
            }
        }
        gone
    }
}

/// What filling a row from a drop came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filled {
    /// The row was filled.
    Recorded,
    /// Refused for a reason that will not change (said without the key or the result).
    Refused(String),
    /// The database could not take it now.
    Transient(String),
}

/// Fill row `id` from `drop` on `db`, through the drop's own key.
#[must_use]
pub fn fill(db: &Db, id: i64, drop: &CheckDrop) -> Filled {
    if jkb_core::check_run::parse_finish_key(&drop.finish_key) != Some(id) {
        return Filled::Refused("its key does not name this run".to_owned());
    }
    let hash = jkb_core::roles::token_hash(&drop.finish_key);
    let tail = drop.tail.clone();
    let done = db.write_txn("check-drop", move |c, m| {
        jkb_core::check_run::finish_by_key(c, m, id, &hash, tail, FinishedVia::Drop)
    });
    match done {
        Ok(_) => Filled::Recorded,
        // Its own words name the row and why, never the key or the result.
        Err(jkb_core::Error::Types(jkb_types::Error::NotFound(why))) => Filled::Refused(why),
        // The result's own words can quote it: say only that it is invalid.
        Err(jkb_core::Error::Types(jkb_types::Error::Validation(_))) => {
            Filled::Refused("its result is not a valid run".to_owned())
        }
        Err(e) => Filled::Transient(e.to_string()),
    }
}

/// The names in `dir`, but `.` and `..`.
fn entries(dir: &OwnedFd) -> Vec<std::ffi::CString> {
    let Ok(listing) = fs::Dir::read_from(dir) else {
        return Vec::new();
    };
    listing
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_owned())
        .filter(|n| !matches!(n.to_bytes(), b"." | b".."))
        .collect()
}

/// Unlink `name` from `dir`: the entry itself, a link included, never what it points at; an empty
/// directory too.
fn unlink(dir: &OwnedFd, name: &CStr) {
    if fs::unlinkat(dir, name, AtFlags::empty()).is_err() {
        let _ = fs::unlinkat(dir, name, AtFlags::REMOVEDIR);
    }
}

/// The drop `name` in `dir` holds, read through no link, or why it is refused.
fn read_drop(dir: &OwnedFd, name: &CStr, id: i64) -> Result<CheckDrop, String> {
    let st = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| format!("cannot stat it ({e})"))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err("not a regular file; unlinked unread".to_owned());
    }
    let fd = fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| format!("cannot open it ({e})"))?;
    let st = fs::fstat(&fd).map_err(|e| format!("cannot stat it ({e})"))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err("not a regular file; unlinked unread".to_owned());
    }
    let mut bytes = Vec::new();
    std::fs::File::from(fd)
        .take(MAX_DROP_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read it ({e})"))?;
    if bytes.len() as u64 > MAX_DROP_BYTES {
        return Err(format!("larger than {MAX_DROP_BYTES} bytes"));
    }
    let drop: CheckDrop =
        serde_json::from_slice(&bytes).map_err(|_| "not a drop file (bad JSON)".to_owned())?;
    if drop.version != DROP_VERSION {
        return Err(format!("version {} is not {DROP_VERSION}", drop.version));
    }
    if drop.run_id != id {
        return Err("its run id is not its name's".to_owned());
    }
    Ok(drop)
}

/// What a daemon serves, as the collector sees it.
pub(crate) enum Serving {
    /// This database.
    Up(Db),
    /// No database now (its open failed): drops wait.
    Down,
    /// The daemon is gone: the collector ends.
    Gone,
}

/// What the collector's thread asks of its daemon.
pub(crate) trait Daemon: Send + 'static {
    /// What it serves now.
    fn serving(&self) -> Serving;
    /// Write one line to the daemon's log.
    fn log(&self, line: &str);
}

/// Collect in a thread of its own until `daemon` is gone: a scan on each watch event, and on each
/// `tick` a rescan, the abandon sweep and the deletion of old entries — the directory created first
/// whenever it is missing.
pub(crate) fn spawn(mut collector: Collector, tick: Duration, daemon: impl Daemon) {
    let started = std::thread::Builder::new()
        .name("jkb-serve-check-drops".to_owned())
        .spawn(move || {
            let (tx, rx) = mpsc::channel::<()>();
            let mut watcher: Option<notify::RecommendedWatcher> = None;
            let mut said_missing = false;
            let mut next_tick = Instant::now();
            loop {
                let now = Instant::now();
                let ticked = now >= next_tick;
                if !ticked {
                    match rx.recv_timeout(next_tick - now) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            std::thread::sleep(next_tick.saturating_duration_since(Instant::now()));
                        }
                    }
                    // Coalesce a burst of events into one scan.
                    while rx.try_recv().is_ok() {}
                }
                let db = match daemon.serving() {
                    Serving::Gone => return,
                    Serving::Down => None,
                    Serving::Up(db) => Some(db),
                };
                let mut log = |line: &str| daemon.log(line);
                if ticked {
                    next_tick = Instant::now() + tick;
                    match collector.ensure_dir() {
                        Ok(()) => said_missing = false,
                        Err(e) if !said_missing => {
                            said_missing = true;
                            log(&format!(
                                "check drops: cannot create {} ({e}); trying again every {}s",
                                collector.dir().display(),
                                tick.as_secs()
                            ));
                        }
                        Err(_) => {}
                    }
                    if watcher.is_none() {
                        watcher = watch(&collector.dir(), tx.clone());
                    }
                }
                if let Some(db) = &db {
                    collector.scan(&mut |id, drop| fill(db, id, drop), &mut log);
                }
                if ticked {
                    collector.delete_old(SystemTime::now());
                    if let Some(db) = &db {
                        match db.write_txn("check-drop", |c, m| {
                            jkb_core::check_run::abandon_expired(c, m)
                        }) {
                            Ok(0) => {}
                            Ok(n) => log(&format!(
                                "check runs: {n} abandoned, unfinished a day after their start"
                            )),
                            Err(e) => log(&format!("check runs: the abandon sweep failed: {e}")),
                        }
                    }
                }
            }
        });
    if let Err(e) = started {
        crate::log::err(&format!("jkb serve: no check-drop collector: {e}"));
    }
}

/// A watch on `dir` that wakes `tx` on any event but a read-only access, or `None` when it cannot be
/// had (the tick still scans).
///
/// A read-only access is dropped ([`jkb_sync::is_read_only`]) because the scan makes one: Linux's
/// inotify reports the open of the watched directory that listing it needs, so each scan woke the
/// next and an idle daemon scanned about 1,260 times a second. A create, a rename in, a write, a
/// remove, an error and a rescan signal all still wake it.
fn watch(dir: &Path, tx: mpsc::Sender<()>) -> Option<notify::RecommendedWatcher> {
    use notify::Watcher as _;
    let mut w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.as_ref().is_ok_and(|e| jkb_sync::is_read_only(e.kind)) {
            return;
        }
        let _ = tx.send(());
    })
    .ok()?;
    w.watch(dir, notify::RecursiveMode::NonRecursive).ok()?;
    Some(w)
}

#[cfg(test)]
mod tests;
