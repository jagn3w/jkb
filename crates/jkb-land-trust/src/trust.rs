//! The land runner's trust base, in one place: **the land runner trusts no path an agent can write,
//! and no jail it builds binds anything an agent can write, with exactly one named exception — the
//! real repository, which it writes only by git plumbing inside a jail that binds that repository
//! alone, opened by file descriptor without following symlinks** ([`RepoFd`]).
//!
//! "An agent can write" is the kernel's answer, not a config list's: every process an agent starts in
//! the dev container is uid `vscode`, and its in-process file tools are not confined by the Bash
//! sandbox, so a path is trusted only when the agent's uid cannot create, replace or modify it or any
//! of its ancestors — owned by another user, no group or other write bit, no POSIX ACL entry granting
//! write, no symlink component — and it lies under one of [`TRUSTED_ROOTS`]. [`Trusted::check`] is
//! the one function that asks, and a [`Trusted`] path exists only once it answered yes; every jail
//! bind source ([`crate::jail::Bind`]) and every runner-side open goes through one.
//!
//! The agent's uid is read from the root-owned `/etc/passwd`, never the caller's euid, so the gate
//! (uid `jkb-land`) asks the same question the runner (uid `vscode`) does.

use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// The only roots a trusted path may lie under: the land area (owned by `jkb-land`), the gate's
/// toolchain (root-owned), and the system's own directories.
pub const TRUSTED_ROOTS: &[&str] = &[LAND_AREA, TOOLCHAIN, "/usr", "/bin", "/lib", "/etc"];

/// The land area: the gate's clones, caches, logs and results, owned by `jkb-land` and written only by
/// it (a named volume, so warm caches survive an image rebuild).
pub const LAND_AREA: &str = "/var/lib/jkb-land";

/// The gate's toolchain, root-owned, installed at image build: rustup and its toolchains, pnpm and
/// the Electron build. Nothing is fetched into it at run time.
pub const TOOLCHAIN: &str = "/opt/jkb-land";

/// The user every agent process in the dev container runs as.
pub const AGENT_USER: &str = "vscode";

/// The user the land gate runs as.
pub const GATE_USER: &str = "jkb-land";

/// Every path the land runner (R) and the land gate (G) open, create or delete outside a jail, as
/// patterns (`<repo>` a repository key, `<id>` a landing's id). Not listed, because it is not a
/// trusted path: the runner's lock ([`RUNNER_LOCK`], a `vscode`-owned file in a root-owned directory,
/// taken only by [`lock_runner`], which follows no link, never blocks and refuses anything but a
/// regular file). The container credential and the namespace marker are not this crate's at all: the
/// binary reads them (`jkb-cli`'s `exec_cli::land_runner`), so no runner code can name them. Every
/// entry lies under a
/// [`TRUSTED_ROOTS`] entry and outside the agent-writable set; `trust::tests` holds both, and
/// `the_runner_s_module_tree_reaches_only_what_the_allowlist_names` fails on any path out of the
/// runner's modules that its allowlist does not name.
#[cfg_attr(not(test), allow(dead_code))]
pub const OPENS: &[&str] = &[
    // The agent's uid, read once.
    "/etc/passwd",
    // G's: one gate per repository.
    "/var/lib/jkb-land/<repo>/lock",
    // G's marker: last outcome, last tips.
    "/var/lib/jkb-land/<repo>/state.json",
    // The queue's embedded copy, 0444, bound read-only into the gate jail.
    "/var/lib/jkb-land/<repo>/run/<id>.sh",
    // G's result, read by R.
    "/var/lib/jkb-land/<repo>/out/<id>.json",
    // The move-in pack, read by R as the REPO jail's stdin.
    "/var/lib/jkb-land/<repo>/out/<id>.pack",
    // The landing's whole output, as G saw it.
    "/var/lib/jkb-land/<repo>/logs/<id>.log",
    // The land clone's refs, read by R for the export's haves.
    "/var/lib/jkb-land/<repo>/objects.git/packed-refs",
    // Whether the head's Rust toolchain is installed.
    "/opt/jkb-land/rustup/toolchains/<toolchain>",
];

/// The land runner's single-instance lock: a regular file the image makes in a root-owned directory,
/// so no agent can replace it with a link or a FIFO ([`lock_runner`]).
pub const RUNNER_LOCK: &str = "/run/jkb-land/exec-land.lock";

/// A held `flock`, released when dropped. Opaque: the runner can hold it and drop it, and nothing else.
#[derive(Debug)]
pub struct Lock(#[allow(dead_code)] File);

/// Take the land runner's lock, [`RUNNER_LOCK`] — the image's path, never one the caller names.
///
/// # Errors
/// As [`lock_at`].
pub fn lock_runner() -> io::Result<Option<Lock>> {
    lock_at(Path::new(RUNNER_LOCK))
}

/// Take a lock at `path`: opened without following a symlink at any component and without blocking
/// (`O_NOFOLLOW | O_NONBLOCK`, so a FIFO planted there cannot hang the runner), refused unless it is a
/// regular file, then `flock`ed. `None` when another runner holds it.
fn lock_at(path: &Path) -> io::Result<Option<Lock>> {
    use rustix::fs::OFlags;
    let fd = resolve_nofollow(
        path,
        OFlags::RDWR | OFlags::CREATE | OFlags::NONBLOCK,
        0o644,
    )?;
    let st = rustix::fs::fstat(&fd)?;
    if rustix::fs::FileType::from_raw_mode(st.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    flock(File::from(fd))
}

fn flock(f: File) -> io::Result<Option<Lock>> {
    match rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(Lock(f))),
        Err(e) if e == rustix::io::Errno::WOULDBLOCK => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A file opened through a [`Trusted`] path: read, written, or handed to a child as its stdio — and
/// nothing else. Not a `std::fs::File`, so no caller reaches its descriptor or its metadata calls.
#[derive(Debug)]
pub struct TrustedFile(File);

impl io::Write for TrustedFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl io::Read for TrustedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl From<TrustedFile> for std::process::Stdio {
    fn from(f: TrustedFile) -> Self {
        f.0.into()
    }
}

/// Where the dev container keeps the repositories a landing lands in: the agent's `~/repos`, fixed.
pub const REPOS: &str = "/home/vscode/repos";

/// The root a landing's repository must lie in: [`REPOS`] in the image ([`Repos::image`]); a test's
/// own directory only in a test build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repos(PathBuf);

impl Repos {
    /// [`REPOS`].
    #[must_use]
    pub fn image() -> Self {
        Self(PathBuf::from(REPOS))
    }

    /// A test's repositories (the `testing` feature): never in the runner.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn at(root: PathBuf) -> Self {
        Self(root)
    }
}

/// The largest credential or marker read.
const MAX_SMALL_FILE: u64 = 4096;

/// Read at most `max` bytes of the file at `path` as text, never following a symlink at any
/// component and never blocking (`O_NOFOLLOW | O_NONBLOCK`): anything but a regular file is refused,
/// so a FIFO planted where a marker should be cannot hang the caller.
///
/// # Errors
/// The open fails, the path is not a regular file, or the bytes are not UTF-8.
fn read_small(path: &Path, max: u64) -> io::Result<String> {
    use io::Read as _;
    use rustix::fs::OFlags;
    let fd = resolve_nofollow(path, OFlags::RDONLY | OFlags::NONBLOCK, 0)?;
    let st = rustix::fs::fstat(&fd)?;
    if rustix::fs::FileType::from_raw_mode(st.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let mut s = String::new();
    File::from(fd).take(max).read_to_string(&mut s)?;
    Ok(s)
}

/// Why a path is not trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Untrusted {
    /// The path asked about.
    pub path: PathBuf,
    /// The component that failed, and why.
    pub why: String,
}

impl std::fmt::Display for Untrusted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not trusted: {}", self.path.display(), self.why)
    }
}

impl std::error::Error for Untrusted {}

/// What a path is, as `lstat` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A directory.
    Dir,
    /// A regular file.
    File,
    /// A symbolic link.
    Symlink,
    /// Anything else.
    Other,
}

/// The facts [`Trusted::check`] reads of one component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    /// Its owner.
    pub uid: u32,
    /// Its permission bits.
    pub mode: u32,
    /// What it is.
    pub kind: Kind,
}

mod sealed {
    /// What makes [`super::Meta`] implementable here alone ([`super::RealFs`]), and by tests through
    /// the `testing` feature ([`super::testing::Sealed`]): a `Meta` that lies about owners would make
    /// any path trusted.
    pub trait Sealed {}
}

/// What test builds may use to fabricate a filesystem (the `testing` feature): never in the runner.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    pub use super::fs_meta::{Meta, RealFs};
    pub use super::sealed::Sealed;
}

/// How [`Trusted::check`] reads the filesystem. A module of its own, with nothing re-exported outside
/// a test build: `RealFs.lstat(any path)` would otherwise let a caller stat whatever it names.
mod fs_meta {
    use super::{io, sealed, Kind, Path, Stat};

    /// The filesystem as [`Trusted::check`] reads it: `lstat` and the access ACL, so a test drives it with
    /// a fabricated tree. Sealed: only [`RealFs`] implements it outside a test build.
    pub trait Meta: sealed::Sealed + Send + Sync {
        /// `lstat(path)`.
        ///
        /// # Errors
        /// As `lstat`.
        fn lstat(&self, path: &Path) -> io::Result<Stat>;
        /// The raw `system.posix_acl_access` extended attribute, `None` when there is none.
        ///
        /// # Errors
        /// Reading it failed for a reason other than its absence.
        fn acl(&self, path: &Path) -> io::Result<Option<Vec<u8>>>;
    }

    /// The real filesystem.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct RealFs;

    impl sealed::Sealed for RealFs {}

    impl Meta for RealFs {
        fn lstat(&self, path: &Path) -> io::Result<Stat> {
            use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
            let m = std::fs::symlink_metadata(path)?;
            let t = m.file_type();
            let kind = if t.is_symlink() {
                Kind::Symlink
            } else if t.is_dir() {
                Kind::Dir
            } else if t.is_file() {
                Kind::File
            } else {
                let _ = t.is_fifo();
                Kind::Other
            };
            Ok(Stat {
                uid: m.uid(),
                mode: m.mode(),
                kind,
            })
        }

        fn acl(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
            let mut buf = vec![0u8; 1024];
            match rustix::fs::lgetxattr(path, "system.posix_acl_access", &mut buf[..]) {
                Ok(n) => {
                    buf.truncate(n);
                    Ok(Some(buf))
                }
                Err(e)
                    if e == rustix::io::Errno::NODATA
                        || e == rustix::io::Errno::NOTSUP
                        || e == rustix::io::Errno::OPNOTSUPP =>
                {
                    Ok(None)
                }
                Err(e) => Err(e.into()),
            }
        }
    }
}

use fs_meta::{Meta, RealFs};

/// Who the agent is and where trust may live: the question [`Trusted::check`] asks. Its fields are
/// private and its constructors are the image's ([`Policy::image`]) and the one that trusts nothing
/// ([`Policy::refuse_all`]): a policy naming no agent, or roots of the caller's, would make an agent's
/// path trusted.
#[derive(Clone)]
pub struct Policy {
    agent_uid: u32,
    roots: Vec<PathBuf>,
    meta: Arc<dyn Meta>,
}

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Policy")
            .field("agent_uid", &self.agent_uid)
            .field("roots", &self.roots)
            .finish_non_exhaustive()
    }
}

impl Policy {
    /// A policy that trusts nothing: no roots. What a runner whose image policy cannot be read uses,
    /// refusing every landing.
    #[must_use]
    pub fn refuse_all() -> Self {
        Self {
            agent_uid: 0,
            roots: Vec::new(),
            meta: Arc::new(RealFs),
        }
    }

    /// A policy of a test's choosing (the `testing` feature): never in the runner.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn custom(agent_uid: u32, roots: Vec<PathBuf>, meta: Arc<dyn Meta>) -> Self {
        Self {
            agent_uid,
            roots,
            meta,
        }
    }

    /// The dev container's: the agent is [`AGENT_USER`] as the root-owned `/etc/passwd` names it, the
    /// roots are [`TRUSTED_ROOTS`], and the filesystem is the real one.
    ///
    /// # Errors
    /// `/etc/passwd` is not trusted, cannot be read, or names no [`AGENT_USER`].
    ///
    /// The binary's alone: it takes the [`Host`](jkb_land_host::Host) the runner cannot make, so the
    /// runner checks against only the policy it is handed.
    pub fn image(_host: &jkb_land_host::Host) -> anyhow::Result<Self> {
        let meta: Arc<dyn Meta> = Arc::new(RealFs);
        let roots: Vec<PathBuf> = TRUSTED_ROOTS.iter().map(PathBuf::from).collect();
        // Asked of a policy whose agent uid is unknown yet: no uid at all is the agent, so this checks
        // only that the file is root's, not group- or world-writable and not a link.
        let bootstrap = Self {
            agent_uid: u32::MAX,
            roots: roots.clone(),
            meta: Arc::clone(&meta),
        };
        let passwd = Trusted::check(Path::new("/etc/passwd"), &bootstrap)?;
        let text = passwd.read_to_string()?;
        let agent_uid = uid_of(&text, AGENT_USER)
            .ok_or_else(|| anyhow::anyhow!("/etc/passwd names no user {AGENT_USER}"))?;
        Ok(Self {
            agent_uid,
            roots,
            meta,
        })
    }
}

/// The uid `/etc/passwd` text gives `user`.
#[must_use]
pub fn uid_of(passwd: &str, user: &str) -> Option<u32> {
    passwd.lines().find_map(|line| {
        let mut f = line.split(':');
        (f.next()? == user).then_some(())?;
        f.next()?;
        f.next()?.parse().ok()
    })
}

/// Whether the POSIX access ACL `raw` grants write to the agent's uid, or to any named group (which
/// the agent may be in — this does not ask which groups it has, so any named group with write is a
/// refusal).
#[must_use]
pub fn acl_grants_write(raw: &[u8], agent_uid: u32) -> bool {
    const ACL_USER: u16 = 0x02;
    const ACL_GROUP: u16 = 0x08;
    const WRITE: u16 = 0x02;
    // Header: a 4-byte version; then 8-byte entries of tag (u16), perm (u16), id (u32), little-endian.
    raw.get(4..).is_some_and(|entries| {
        entries.chunks_exact(8).any(|e| {
            let tag = u16::from_le_bytes([e[0], e[1]]);
            let perm = u16::from_le_bytes([e[2], e[3]]);
            let id = u32::from_le_bytes([e[4], e[5], e[6], e[7]]);
            perm & WRITE != 0 && ((tag == ACL_USER && id == agent_uid) || tag == ACL_GROUP)
        })
    })
}

/// A path the agent cannot write, nor any of its ancestors: constructible ONLY by [`Trusted::check`],
/// so a jail bind or an open that skipped the question does not compile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trusted(PathBuf);

impl Trusted {
    /// Walk every component of `path` from `/` with `lstat`, refusing a symlink, a component owned by
    /// the agent's uid, one with a group or other write bit, one whose ACL grants the agent write, a
    /// missing one, and a path that is not absolute, not normal (`.`/`..`), or not under one of the
    /// policy's roots.
    ///
    /// # Errors
    /// [`Untrusted`], naming the component and why.
    pub fn check(path: &Path, policy: &Policy) -> Result<Self, Untrusted> {
        let refuse = |why: String| Untrusted {
            path: path.to_owned(),
            why,
        };
        if !path.is_absolute() {
            return Err(refuse("not absolute".to_owned()));
        }
        if path
            .components()
            .any(|c| !matches!(c, Component::RootDir | Component::Normal(_)))
        {
            return Err(refuse("not a normal path (`.` or `..`)".to_owned()));
        }
        if !policy.roots.iter().any(|r| path.starts_with(r)) {
            return Err(refuse(format!(
                "outside every trusted root ({})",
                policy
                    .roots
                    .iter()
                    .map(|r| r.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        let mut at = PathBuf::from("/");
        let mut components = path.components().skip(1).peekable();
        loop {
            let st = policy
                .meta
                .lstat(&at)
                .map_err(|e| refuse(format!("{}: {e}", at.display())))?;
            if st.kind == Kind::Symlink {
                return Err(refuse(format!("{} is a symbolic link", at.display())));
            }
            if st.uid == policy.agent_uid {
                return Err(refuse(format!(
                    "{} is owned by the agent's uid {}",
                    at.display(),
                    policy.agent_uid
                )));
            }
            if st.mode & 0o022 != 0 {
                return Err(refuse(format!(
                    "{} is group- or world-writable (mode {:o})",
                    at.display(),
                    st.mode & 0o7777
                )));
            }
            match policy.meta.acl(&at) {
                Ok(Some(raw)) if acl_grants_write(&raw, policy.agent_uid) => {
                    return Err(refuse(format!(
                        "{}'s ACL grants write to the agent or a group",
                        at.display()
                    )));
                }
                Ok(_) => {}
                Err(e) => return Err(refuse(format!("{}'s ACL: {e}", at.display()))),
            }
            let Some(next) = components.next() else {
                break;
            };
            if st.kind != Kind::Dir {
                return Err(refuse(format!("{} is not a directory", at.display())));
            }
            at.push(next);
        }
        Ok(Self(path.to_owned()))
    }

    /// The path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// `self/<name>`, asked again from `/`.
    ///
    /// # Errors
    /// As [`Trusted::check`]; a `name` that is not one normal component.
    pub fn child(&self, name: &str, policy: &Policy) -> Result<Self, Untrusted> {
        let p = self.0.join(name);
        if Path::new(name).components().count() != 1
            || !matches!(
                Path::new(name).components().next(),
                Some(Component::Normal(_))
            )
        {
            return Err(Untrusted {
                path: p,
                why: format!("`{name}` is not one path component"),
            });
        }
        Self::check(&p, policy)
    }

    /// `self/<name>`, made a directory (0755) if absent, then asked from `/`. Never follows a symlink
    /// at `name`: `mkdir` does not, and the check after refuses one.
    ///
    /// # Errors
    /// The directory cannot be made, or is not trusted.
    pub fn dir(&self, name: &str, policy: &Policy) -> anyhow::Result<Self> {
        use std::os::unix::fs::DirBuilderExt as _;
        let p = self.0.join(name);
        match std::fs::DirBuilder::new().mode(0o755).create(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(anyhow::anyhow!("creating {}: {e}", p.display())),
        }
        Ok(self.child(name, policy)?)
    }

    /// Open for reading, never following a symlink at any component.
    ///
    /// # Errors
    /// As `openat2`.
    pub fn open_read(&self) -> io::Result<TrustedFile> {
        open_nofollow(&self.0, false, 0).map(TrustedFile)
    }

    /// Read the whole file as text.
    ///
    /// # Errors
    /// As [`Trusted::open_read`], or the bytes are not UTF-8.
    pub fn read_to_string(&self) -> io::Result<String> {
        use std::io::Read as _;
        let mut s = String::new();
        self.open_read()?.read_to_string(&mut s)?;
        Ok(s)
    }

    /// Create `self/<name>` new (`O_EXCL`, never following a symlink), with `mode`: what is there is
    /// removed first, as a file (`unlink` does not follow a symlink).
    ///
    /// # Errors
    /// The name is not one component, or the create fails.
    pub fn create_new(&self, name: &str, mode: u32) -> io::Result<TrustedFile> {
        let p = self.named(name)?;
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        // Read and write bits only: no file made here is executable, setuid or setgid.
        open_nofollow(&p, true, mode & 0o666).map(TrustedFile)
    }

    /// Open `self/<name>` for appending, creating it (0644) if absent — never following a symlink.
    ///
    /// # Errors
    /// The open fails.
    pub fn append(&self, name: &str) -> io::Result<TrustedFile> {
        self.append_file(name).map(TrustedFile)
    }

    fn append_file(&self, name: &str) -> io::Result<File> {
        open_append_nofollow(&self.named(name)?)
    }

    /// `self/<name>`, where `name` is ONE normal component: never `..`, `.`, empty, absolute or with
    /// a separator — what every method taking a name asks first, so none can climb out of `self`.
    fn named(&self, name: &str) -> io::Result<PathBuf> {
        let mut c = Path::new(name).components();
        match (c.next(), c.next()) {
            (Some(Component::Normal(n)), None) if n == name => Ok(self.0.join(name)),
            _ => Err(io::Error::other(format!(
                "`{name}` is not one path component"
            ))),
        }
    }

    /// Delete `self/<name>` and everything under it. Never follows a symlink: `remove_dir_all` removes
    /// a link, not what it names.
    ///
    /// # Errors
    /// The removal fails for a reason other than absence.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        let p = self.named(name)?;
        let r = match std::fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&p),
            Ok(_) => std::fs::remove_file(&p),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        match r {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// The bytes under `self/<name>`, counted by `lstat` without following a link: 0 when absent.
    #[must_use]
    pub fn size_of(&self, name: &str) -> u64 {
        fn walk(p: &Path) -> u64 {
            let Ok(m) = std::fs::symlink_metadata(p) else {
                return 0;
            };
            if !m.is_dir() {
                return m.len();
            }
            std::fs::read_dir(p).map_or(0, |entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|e| walk(&e.path()))
                    .sum()
            })
        }
        self.named(name).map_or(0, |p| walk(&p))
    }

    /// Delete all but the newest `keep` entries of this directory whose names end in `suffix`, oldest
    /// first by modification time. Never follows a link.
    pub fn prune(&self, suffix: &str, keep: usize) {
        let Ok(entries) = std::fs::read_dir(&self.0) else {
            return;
        };
        let mut found: Vec<(std::time::SystemTime, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(suffix))
            .filter_map(|e| {
                let m = std::fs::symlink_metadata(e.path()).ok()?;
                Some((m.modified().ok()?, e.path()))
            })
            .collect();
        found.sort();
        let over = found.len().saturating_sub(keep);
        for (_, p) in found.into_iter().take(over) {
            let _ = std::fs::remove_file(&p);
        }
    }

    /// Delete all but the newest `keep` subdirectories of this directory, oldest first by
    /// modification time. A link is never followed: only real directories are counted or removed.
    pub fn prune_dirs(&self, keep: usize) {
        let Ok(entries) = std::fs::read_dir(&self.0) else {
            return;
        };
        let mut found: Vec<(std::time::SystemTime, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let m = std::fs::symlink_metadata(e.path()).ok()?;
                m.is_dir().then_some(())?;
                Some((m.modified().ok()?, e.path()))
            })
            .collect();
        found.sort();
        let over = found.len().saturating_sub(keep);
        for (_, p) in found.into_iter().take(over) {
            let _ = std::fs::remove_dir_all(&p);
        }
    }

    /// The names of this directory's real subdirectories (never a link), sorted: how a toolchain
    /// directory is found, by listing what the image installed rather than building a path from text.
    #[must_use]
    pub fn subdirs(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.0) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|e| std::fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_dir()))
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .collect();
        names.sort();
        names
    }

    /// Free bytes on the filesystem holding this path.
    ///
    /// # Errors
    /// As `statvfs`.
    pub fn free_bytes(&self) -> io::Result<u64> {
        let s = rustix::fs::statvfs(&self.0)?;
        Ok(s.f_bavail.saturating_mul(s.f_frsize))
    }

    /// Take an exclusive `flock` on `self/<name>` (created if absent), held while the file lives;
    /// `None` when another process holds it.
    ///
    /// # Errors
    /// The file cannot be opened.
    pub fn lock(&self, name: &str) -> io::Result<Option<Lock>> {
        flock(self.append_file(name)?)
    }
}

#[cfg(target_os = "linux")]
fn resolve_nofollow(
    path: &Path,
    flags: rustix::fs::OFlags,
    mode: u32,
) -> io::Result<std::os::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags, ResolveFlags, CWD};
    Ok(rustix::fs::openat2(
        CWD,
        path,
        flags | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(mode),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )?)
}

/// Off Linux there is no `openat2(RESOLVE_NO_SYMLINKS)`, so no open here can keep the invariant: every
/// one is refused. The land runner runs in the dev container (Linux) alone; this only lets the crate,
/// and the `jkb` binary that links it, build on the operator's Mac.
#[cfg(not(target_os = "linux"))]
fn resolve_nofollow(
    path: &Path,
    _flags: rustix::fs::OFlags,
    _mode: u32,
) -> io::Result<std::os::fd::OwnedFd> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "refusing to open {}: the land runner's trust base opens paths only on Linux \
             (openat2 RESOLVE_NO_SYMLINKS); the land runner runs in the dev container",
            path.display()
        ),
    ))
}

fn open_nofollow(path: &Path, create: bool, mode: u32) -> io::Result<File> {
    use rustix::fs::OFlags;
    let flags = if create {
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL
    } else {
        OFlags::RDONLY
    };
    Ok(File::from(resolve_nofollow(path, flags, mode)?))
}

fn open_append_nofollow(path: &Path) -> io::Result<File> {
    use rustix::fs::OFlags;
    Ok(File::from(resolve_nofollow(
        path,
        OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND,
        0o644,
    )?))
}

/// The single exception to the invariant: the real repository, which an agent can write, opened as a
/// directory descriptor without following a symlink at any component (`openat2(RESOLVE_NO_SYMLINKS)`),
/// and usable only as the REPO jail's bind ([`super::jail::Bind::Repo`]).
#[derive(Debug)]
pub struct RepoFd {
    fd: std::os::fd::OwnedFd,
    root: PathBuf,
    key: String,
    /// Set by [`RepoFd::rehearsal`] alone: what [`super::git::RepoOp::FastImport`] asks of the
    /// repository it writes into, so no other repository can be named to it.
    rehearsal: bool,
}

/// The key of the land rehearsal's throwaway repository (`<repos>/jkb-land-rehearsal`): the one
/// repository [`RepoFd::rehearsal`] opens, and so the only one [`super::git::RepoOp::FastImport`]
/// writes into.
pub const REHEARSAL_KEY: &str = "jkb-land-rehearsal";

impl RepoFd {
    /// Open `<repos>/<key>`, the repository a landing names, where `dir` (the row's `repo_dir`) must lie
    /// in it: refused unless `key` is one plain component and the path resolves with no symlink to a
    /// directory holding a `.git` directory (a main root, not a linked worktree).
    ///
    /// # Errors
    /// Why it was refused.
    pub fn open(repos: &Repos, key: &str, dir: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                && key != "."
                && key != "..",
            "the repository key `{key}` is not one plain name"
        );
        let root = repos.0.join(key);
        anyhow::ensure!(
            Path::new(dir).starts_with(&root),
            "the landing names {dir}, which is not in {}: a landing lands in the repository its \
             tasks were reviewed in",
            root.display()
        );
        let repo = Self::at(&root, key)?;
        anyhow::ensure!(
            repo.is_main_root(),
            "{} holds no .git directory: a landing names a repository's main root",
            root.display()
        );
        Ok(repo)
    }

    /// The land rehearsal's repository, `<repos>/`[`REHEARSAL_KEY`], opened as [`RepoFd::open`] opens
    /// (no symlink at any component, a `.git` directory at its root). The only constructor of a
    /// descriptor [`super::git::RepoOp::FastImport`] accepts: it takes no key, so it cannot yield
    /// another repository, and [`RepoFd::open`] on the same key does not set what the op asks.
    ///
    /// # Errors
    /// Why it was refused.
    pub fn rehearsal(repos: &Repos) -> anyhow::Result<Self> {
        let root = repos.0.join(REHEARSAL_KEY);
        let mut repo = Self::at(&root, REHEARSAL_KEY)?;
        anyhow::ensure!(
            repo.is_main_root(),
            "{} holds no .git directory: the rehearsal's repository is made before it is imported into",
            root.display()
        );
        repo.rehearsal = true;
        Ok(repo)
    }

    /// Whether [`RepoFd::rehearsal`] opened this (or [`RepoFd::reopen`] duplicated one it opened).
    #[must_use]
    pub fn is_rehearsal(&self) -> bool {
        self.rehearsal
    }

    /// The repository's key (`repo=`): its directory's name under the repositories root.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The same repository, opened again: what a second REPO jail over it binds.
    ///
    /// # Errors
    /// As `dup`.
    pub fn reopen(&self) -> anyhow::Result<Self> {
        Ok(Self {
            fd: rustix::io::dup(&self.fd)?,
            root: self.root.clone(),
            key: self.key.clone(),
            rehearsal: self.rehearsal,
        })
    }

    /// The linked worktree at `path`, which must be one THIS repository registers: its `.git` is a
    /// file naming `<repo>/.git/worktrees/<name>`, and that entry's `gitdir` names `path/.git` back —
    /// both read without following a link. Opened as [`RepoFd::open`] opens, for the REPO jail to bind
    /// beside the repository.
    ///
    /// Either pointer may be absolute or relative, each independently (git writes relative ones under
    /// `worktree.useRelativePaths`, which this repository sets so the host and the container resolve
    /// the same worktrees). Each is resolved by [`resolve_pointer`] against the directory holding the
    /// file it is read from, as git resolves it: the worktree's `.git` against the worktree, the
    /// entry's `gitdir` against the entry `<repo>/.git/worktrees/<name>`. A relative pointer is only
    /// leading `..` then plain names, resolved lexically; and both files are read with no symlink at
    /// any component, so every directory a `..` climbs out of is a real directory and the lexical
    /// answer is the one the kernel would give. A relative pair is therefore the same statement as the
    /// absolute pair it resolves to, which this check already accepted.
    ///
    /// An agent can register any directory it can write, under either spelling, so this confers
    /// nothing its uid lacks; what it refuses is a path the repository does not name both ways.
    ///
    /// # Errors
    /// Why it was refused.
    pub fn worktree(&self, path: &Path) -> anyhow::Result<Self> {
        let dot_git = path.join(".git");
        let named = read_small(&dot_git, MAX_SMALL_FILE)
            .map_err(|e| anyhow::anyhow!("reading {}: {e}", dot_git.display()))?;
        let text = named
            .trim()
            .strip_prefix("gitdir: ")
            .ok_or_else(|| anyhow::anyhow!("{} names no gitdir", dot_git.display()))?;
        let registry = self.root.join(".git/worktrees");
        let name = resolve_pointer(path, text)
            .as_deref()
            .and_then(|entry| entry.strip_prefix(&registry).ok())
            .filter(|n| n.components().count() == 1)
            .map(Path::to_owned)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "{} is not a worktree of {}: its .git names {text}",
                    path.display(),
                    self.root.display(),
                )
            })?;
        let entry = registry.join(name);
        let back = read_small(&entry.join("gitdir"), MAX_SMALL_FILE)
            .map_err(|e| anyhow::anyhow!("reading the worktree's gitdir: {e}"))?;
        anyhow::ensure!(
            resolve_pointer(&entry, back.trim()).as_deref() == Some(dot_git.as_path()),
            "{} does not register {} as its worktree",
            self.root.display(),
            path.display()
        );
        Self::at(path, &self.key)
    }

    /// Open `path` itself with the same rule.
    fn at(path: &Path, key: &str) -> anyhow::Result<Self> {
        use rustix::fs::OFlags;
        anyhow::ensure!(
            path.is_absolute()
                && path
                    .components()
                    .all(|c| matches!(c, Component::RootDir | Component::Normal(_))),
            "{} is not an absolute, normal path",
            path.display()
        );
        // `O_PATH` is Linux's; elsewhere `resolve_nofollow` refuses every open, so the flags are moot.
        #[cfg(target_os = "linux")]
        let flags = OFlags::PATH | OFlags::DIRECTORY;
        #[cfg(not(target_os = "linux"))]
        let flags = OFlags::DIRECTORY;
        let fd = resolve_nofollow(path, flags, 0).map_err(|e| {
            anyhow::anyhow!(
                "opening {} without following a symlink: {e} (a symlinked component is refused)",
                path.display()
            )
        })?;
        Ok(Self {
            fd,
            root: path.to_owned(),
            key: key.to_owned(),
            rehearsal: false,
        })
    }

    /// Whether this is a repository's main root: `.git` is a directory, read through the descriptor
    /// without following a link.
    #[must_use]
    pub fn is_main_root(&self) -> bool {
        rustix::fs::statat(&self.fd, ".git", rustix::fs::AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|s| {
            rustix::fs::FileType::from_raw_mode(s.st_mode) == rustix::fs::FileType::Directory
        })
    }

    /// The path it was opened at, which is where the jail binds it.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Whether this descriptor's directory is `dir`'s: the same `st_dev` and `st_ino`, read from both
    /// descriptors with no path resolved. What the land rehearsal asks of the repository it made and
    /// holds open, so a directory put at the path after it was made is not taken for it. Reads only.
    ///
    /// # Errors
    /// Either `fstat` failed.
    pub fn is_same_dir(&self, dir: std::os::fd::BorrowedFd<'_>) -> io::Result<bool> {
        let (mine, theirs) = (rustix::fs::fstat(&self.fd)?, rustix::fs::fstat(dir)?);
        Ok(mine.st_dev == theirs.st_dev && mine.st_ino == theirs.st_ino)
    }

    /// A duplicate of the descriptor WITHOUT close-on-exec, for one jail's `--bind-fd`: dropped right
    /// after the spawn, so nothing else the runner starts inherits it.
    ///
    /// # Errors
    /// As `dup`.
    pub(crate) fn inheritable(&self) -> io::Result<std::os::fd::OwnedFd> {
        Ok(rustix::io::dup(&self.fd)?)
    }
}

/// Where a git pointer `text` read from a file in the directory `base` names, or `None` when it is not
/// one of the two shapes accepted: an absolute path of plain names, or a relative one of zero or more
/// leading `..` then plain names. Refused: an empty text or segment, a `.`, a `..` after a name or in
/// an absolute path, a climb past `/`, no name at all, and a `base` that is not an absolute, normal
/// path. Lexical: it reads nothing, so it is only the filesystem's answer when no directory a `..`
/// climbs out of is a symlink, which [`RepoFd::worktree`] holds by reading both pointers with no
/// symlink at any component.
fn resolve_pointer(base: &Path, text: &str) -> Option<PathBuf> {
    if !(base.is_absolute()
        && base
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_))))
    {
        return None;
    }
    let (mut out, rest, relative) = match text.strip_prefix('/') {
        Some(rest) => (PathBuf::from("/"), rest, false),
        None => (base.to_owned(), text, true),
    };
    let mut names = 0_usize;
    for seg in rest.split('/') {
        match seg {
            ".." if relative && names == 0 => {
                if !out.pop() {
                    return None;
                }
            }
            "" | "." | ".." => return None,
            name => {
                out.push(name);
                names += 1;
            }
        }
    }
    (names > 0).then_some(out)
}

#[cfg(test)]
mod tests;
