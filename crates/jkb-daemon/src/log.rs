//! The lines `jkb serve` prints. Under launchd every one of them lands in `serve.log`, which holds
//! the output of every daemon that ever ran there; a line that does not say when, and which process,
//! cannot be told from a line of the daemon before it.
//!
//! **The format, kept stable:** an RFC 3339 UTC timestamp with milliseconds and a `Z` suffix, a
//! space, `pid <n>`, a space, then the message — e.g.
//! `2026-10-10T08:15:02.317Z pid 4242 jkb serve listening on http://127.0.0.1:7117 (token: …)`.
//! Something parsing a line can split on the first two spaces; the tests that read the listening
//! line find its address by the word that starts `http://`.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use jkb_core::trace::spool;

/// `message` as `jkb serve` prints it, stamped at `at` by process `pid` (see the module docs).
#[must_use]
pub fn format_line(at: SystemTime, pid: u32, message: &str) -> String {
    let at = chrono::DateTime::<chrono::Utc>::from(at)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    format!("{at} pid {pid} {message}")
}

/// `message`, stamped now by this process.
#[must_use]
pub fn line(message: &str) -> String {
    format_line(SystemTime::now(), std::process::id(), message)
}

/// Print `message`, stamped, to stdout, and flush it: a supervisor's log and a test reading the pipe
/// both see the line at once.
pub fn out(message: &str) {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{}", line(message));
    let _ = stdout.flush();
}

/// Print `message`, stamped, to stderr.
pub fn err(message: &str) {
    eprintln!("{}", line(message));
}

/// What a panic said: its message, when it carried one.
#[must_use]
pub fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no message".to_owned())
}

/// The message of a panic's line: where, on which thread, and what it said.
#[must_use]
pub fn panic_message(
    thread: Option<&str>,
    location: Option<&std::panic::Location<'_>>,
    payload: &(dyn std::any::Any + Send),
) -> String {
    let at = location.map_or_else(|| "an unknown location".to_owned(), ToString::to_string);
    format!(
        "jkb serve: thread '{}' panicked at {at}: {}",
        thread.unwrap_or("<unnamed>"),
        panic_text(payload)
    )
}

/// Report every panic in this process as a stamped line on stderr, in place of the default report —
/// so a panic in `serve.log` says when, and in which daemon, like every other line there.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let current = std::thread::current();
        err(&panic_message(
            current.name(),
            info.location(),
            info.payload(),
        ));
    }));
}

/// Where a log is kept: `rel` under `base`, where `base` is trusted (the home directory) and nothing
/// below it is ever reached through a link.
///
/// **Why.** These logs live under `~/.jkb/logs`, which the dev container binds and can write, and the
/// host's unsandboxed `jkb serve` and host clients append to them. A link planted at `serve-ops.log`,
/// at its `.1` or at `client-timeouts.log` would turn the host's append into a write to any file the
/// host user can write, and a FIFO there would block a client inline. So every open, size read and
/// roll goes through a [`spool::Root`] ([`jkb_core::nofollow`]): each component below `base` is opened
/// `O_NOFOLLOW`, the file itself `O_NOFOLLOW | O_NONBLOCK` and refused unless it is a regular file,
/// its size taken from the opened handle, and a roll renames the entry itself, never what a link
/// names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFile {
    base: PathBuf,
    rel: PathBuf,
}

impl LogFile {
    /// The log at `base/rel`: `base` trusted (its own links are the operator's), `rel` plain relative
    /// components, the last the file's name. Checked when the log is first written, not here.
    #[must_use]
    pub fn new(base: impl Into<PathBuf>, rel: impl Into<PathBuf>) -> Self {
        Self {
            base: base.into(),
            rel: rel.into(),
        }
    }

    /// `name` in `<home>/.jkb/logs`, with no link followed below the home.
    #[must_use]
    pub fn under_home(home: &Path, name: &str) -> Self {
        Self::new(home, Path::new(".jkb/logs").join(name))
    }

    /// Where the log is, as a path: for reading it, and for saying where it is.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.base.join(&self.rel)
    }

    /// The log's bytes and those of its one older generation (`<name>.1`), oldest first, each read
    /// through no link like every write ([`spool::Root::read`]); `None` for a generation not there.
    ///
    /// # Errors
    /// A link on the way or at either file, anything but a regular file there, or an I/O failure.
    pub fn read_generations(&self) -> std::io::Result<[Option<Vec<u8>>; 2]> {
        let (root, name) = self.root()?;
        Ok([root.read(&rolled(&name))?, root.read(&name)?])
    }

    /// The log's directory, reached without a link, and the file's name in it.
    fn root(&self) -> std::io::Result<(spool::Root, PathBuf)> {
        let (Some(dir), Some(name)) = (self.rel.parent(), self.rel.file_name()) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{} names no file", self.rel.display()),
            ));
        };
        Ok((spool::Root::new(&self.base, dir)?, PathBuf::from(name)))
    }
}

/// A log file that is never more than about `cap` bytes, plus one generation: past the cap it is moved
/// aside to `<name>.1` — replacing the one there — and begun again, so a log written on every request
/// cannot fill the disk. Kept open between lines; its size is counted as it is written, not asked of
/// the filesystem each time. Never written, sized or rolled through a link ([`LogFile`]).
#[derive(Debug)]
pub struct RollingFile {
    log: LogFile,
    cap: u64,
    open: Option<(File, u64)>,
}

impl RollingFile {
    /// The log `log`, rolled over past `cap` bytes. Nothing is opened until the first line.
    #[must_use]
    pub const fn new(log: LogFile, cap: u64) -> Self {
        Self {
            log,
            cap,
            open: None,
        }
    }

    /// Append `line` and a newline. Best-effort: a log that cannot be written — a link or anything
    /// but a regular file at its name included — is not a reason to fail what it records, so an error
    /// drops the line and the next one tries the file afresh.
    pub fn append(&mut self, line: &str) {
        let wrote = self.try_append(line);
        if wrote.is_err() {
            self.open = None;
        }
    }

    fn try_append(&mut self, line: &str) -> std::io::Result<()> {
        let len = u64::try_from(line.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if self
            .open
            .as_ref()
            .is_some_and(|(_, size)| size.saturating_add(len) > self.cap)
        {
            self.open = None;
            let (root, name) = self.log.root()?;
            roll(&root, &name)?;
        }
        if self.open.is_none() {
            let (root, name) = self.log.root()?;
            let file = root.open_append(&name)?;
            // The handle's size, not the name's: the name can be replaced after the open.
            let size = file.metadata()?.len();
            self.open = Some(if size > 0 && size.saturating_add(len) > self.cap {
                drop(file);
                roll(&root, &name)?;
                (root.open_append(&name)?, 0)
            } else {
                (file, size)
            });
        }
        let Some((file, size)) = &mut self.open else {
            return Ok(());
        };
        writeln!(file, "{line}")?;
        *size = size.saturating_add(len);
        Ok(())
    }
}

/// Append `line` to `log` once, rolling it over first when it is already `cap` bytes or more
/// ([`RollingFile`], for a process that writes one line and exits). Best-effort.
pub fn append_capped(log: &LogFile, cap: u64, line: &str) {
    let mut log = RollingFile::new(log.clone(), cap);
    log.append(line);
}

/// `path`'s one older generation: `serve-ops.log` → `serve-ops.log.1`.
#[must_use]
pub fn rolled(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    PathBuf::from(name)
}

/// Move `name` in `root` aside to its `.1`, the entry itself (a link is moved, never followed, and a
/// link at `.1` is replaced, not written through). Nothing there is not an error.
fn roll(root: &spool::Root, name: &Path) -> std::io::Result<()> {
    match root.rename(name, &rolled(name)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    #[test]
    fn a_line_starts_with_an_rfc3339_utc_timestamp_and_the_pid() {
        let at = UNIX_EPOCH + Duration::from_millis(1_791_620_102_317);
        assert_eq!(
            format_line(at, 4242, "jkb serve listening on http://127.0.0.1:7117"),
            "2026-10-10T08:15:02.317Z pid 4242 jkb serve listening on http://127.0.0.1:7117"
        );
    }

    #[test]
    fn a_panic_line_says_where_which_thread_and_what() {
        let here = std::panic::Location::caller();
        let payload: Box<dyn std::any::Any + Send> =
            Box::new(String::from("the accept loop broke"));
        assert_eq!(
            panic_message(Some("jkb-serve-accept"), Some(here), payload.as_ref()),
            format!(
                "jkb serve: thread 'jkb-serve-accept' panicked at {}:{}:{}: the accept loop broke",
                here.file(),
                here.line(),
                here.column()
            )
        );
        let silent: Box<dyn std::any::Any + Send> = Box::new(7_u8);
        assert_eq!(
            panic_message(None, None, silent.as_ref()),
            "jkb serve: thread '<unnamed>' panicked at an unknown location: a panic with no message"
        );
    }

    #[test]
    fn a_rolling_file_never_holds_much_more_than_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let file = LogFile::new(dir.path(), "logs/ops.log");
        let path = file.path();
        let mut log = RollingFile::new(file.clone(), 100);
        for i in 0..50 {
            log.append(&format!("line {i:03} padded to some length"));
        }
        let now = std::fs::metadata(&path).unwrap().len();
        let older = std::fs::metadata(rolled(&path)).unwrap().len();
        assert!(now <= 100 && older <= 100, "{now} {older}");
        let last = std::fs::read_to_string(&path).unwrap();
        assert!(last.ends_with("line 049 padded to some length\n"), "{last}");
        // A fresh writer — another process, a restart — counts the file it finds.
        append_capped(&file, 100, "one more line that does not fit at all");
        append_capped(&file, 100, "and another");
        assert!(std::fs::metadata(&path).unwrap().len() <= 100);
        // A line longer than the cap is still written, alone.
        append_capped(&file, 10, "a line longer than the cap");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "a line longer than the cap\n"
        );
    }

    /// The log's directory, with a file outside it that a planted link points at.
    #[cfg(unix)]
    fn planted(name: &str) -> (tempfile::TempDir, LogFile, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("logs")).unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "keep\n").unwrap();
        let log = LogFile::new(dir.path(), "logs/ops.log");
        std::os::unix::fs::symlink(&target, dir.path().join("logs").join(name)).unwrap();
        (dir, log, target)
    }

    /// A link planted at the log's name is never written through, by a kept-open writer or a
    /// one-line one: the line is dropped and the link's target is untouched.
    #[cfg(unix)]
    #[test]
    fn a_link_at_the_log_is_never_written_through() {
        let (_dir, log, target) = planted("ops.log");
        let mut file = RollingFile::new(log.clone(), 1000);
        file.append("through the link");
        append_capped(&log, 1000, "through the link again");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
        assert!(std::fs::symlink_metadata(log.path())
            .unwrap()
            .file_type()
            .is_symlink());
    }

    /// A link planted at the older generation is replaced by the roll, not written through, and its
    /// target is untouched — by a kept-open writer's roll and by a fresh writer's.
    #[cfg(unix)]
    #[test]
    fn a_link_at_the_older_generation_is_replaced_not_followed() {
        let (_dir, log, target) = planted("ops.log.1");
        let mut file = RollingFile::new(log.clone(), 40);
        for i in 0..5 {
            file.append(&format!("line {i} padded to twenty"));
        }
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
        let older = rolled(&log.path());
        assert!(std::fs::symlink_metadata(&older).unwrap().is_file());

        let (_dir, log, target) = planted("ops.log.1");
        std::fs::write(log.path(), "x".repeat(50)).unwrap();
        append_capped(&log, 40, "a fresh writer rolls");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
        assert_eq!(
            std::fs::read_to_string(rolled(&log.path())).unwrap(),
            "x".repeat(50)
        );
        assert_eq!(
            std::fs::read_to_string(log.path()).unwrap(),
            "a fresh writer rolls\n"
        );
    }

    /// A link on the way to the log — a directory below the trusted base replaced by one — is
    /// refused too.
    #[cfg(unix)]
    #[test]
    fn a_link_on_the_way_to_the_log_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join("logs")).unwrap();
        append_capped(&LogFile::new(dir.path(), "logs/ops.log"), 1000, "refused");
        assert!(!elsewhere.join("ops.log").exists());
    }

    /// A FIFO planted at the log's name blocks nothing: with nothing reading it the open does not wait
    /// for a reader (`O_NONBLOCK`), and with a reader it opens and is refused as no regular file.
    #[cfg(unix)]
    #[test]
    fn a_fifo_at_the_log_blocks_nothing() {
        use std::os::unix::fs::FileTypeExt as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("logs")).unwrap();
        let log = LogFile::new(dir.path(), "logs/ops.log");
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            log.path(),
            rustix::fs::Mode::from_raw_mode(0o644),
        )
        .unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let writer = log.clone();
        std::thread::spawn(move || {
            append_capped(&writer, 1000, "into a fifo");
            RollingFile::new(writer, 1000).append("and again");
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("a FIFO at the log's name blocked its writer");
        // With a reader the open succeeds, and the FIFO is refused before anything is written to it.
        let reader = rustix::fs::open(
            log.path(),
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        append_capped(&log, 1000, "into a read fifo");
        let mut buf = [0_u8; 64];
        // Nothing to read: end of file once the refused writer closed, or nothing yet.
        let read = rustix::io::read(&reader, &mut buf);
        assert!(
            matches!(read, Ok(0) | Err(rustix::io::Errno::AGAIN)),
            "{read:?}"
        );
        assert!(std::fs::symlink_metadata(log.path())
            .unwrap()
            .file_type()
            .is_fifo());
    }

    #[test]
    fn line_stamps_with_this_process() {
        let l = line("hi");
        let mut words = l.split(' ');
        let stamp = words.next().unwrap();
        assert!(
            chrono::DateTime::parse_from_rfc3339(stamp).is_ok() && stamp.ends_with('Z'),
            "{l}"
        );
        assert_eq!(words.next(), Some("pid"));
        assert_eq!(words.next(), Some(std::process::id().to_string().as_str()));
        assert_eq!(words.collect::<Vec<_>>(), ["hi"]);
    }
}
