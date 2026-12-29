//! The land runner's rehearsal: one whole landing, end to end, on a throwaway repository — what
//! `jkb exec land-runner --rehearse` runs, and what every land runner runs once when it starts (at
//! container start and after every re-pin, as [`jkb_land::Mode::Loop`] says).
//!
//! **Why.** Each autonomous-landing blocker so far (a runner that said nothing, the land area's modes,
//! the disk guard's path, crates.io egress, the gate's environment reaching the suites) was found only
//! when a real landing reached that stage, one rebuild and re-pin at a time. The rehearsal reaches
//! every stage at once and, when one fails, names it ([`Stage`]).
//!
//! **The same code paths, nothing reimplemented.** The rehearsal makes a repository and a knowledge
//! base, then hands both to the runner it was given: admission is the real `staging.land`, the claim
//! and finish are [`ApiDaemon`] over the real ops, and the landing is [`jkb_land::poll`] with the
//! runner's own [`jkb_land::Config`] — its preflight, its firewall raise, its export inside the REPO
//! jail, its gate through the sudoers rule (uid `jkb-land`, jkb's own merge queue, its fetch, build,
//! tests, doctests, shell suites and ui step), its move-in by compare-and-swap, and its structured
//! finish. Only the daemon is not the host's: an in-memory knowledge base of the rehearsal's own.
//!
//! **What it never touches.** No real knowledge base: its database is in memory and dropped at the
//! end. No real staging branch: the one it moves is in its own repository, `~/repos/`[`KEY`], made
//! fresh and removed when it ends; a directory already there is removed only when it carries the
//! rehearsal's [`MARKER`], and otherwise refused. That directory is one the agent can write, and the
//! runner is outside the agent sandbox, so the directory is made once and then reached only through
//! the descriptor it was opened with, never by its path again ([`Fixture::make`]), and no git runs
//! there outside the REPO jail: its `.git` is made by `mkdirat` in that descriptor before anything
//! else ([`crate::gitrepo::NewGitDir`]), the REPO jail's repository must be that same directory
//! ([`RepoFd::is_same_dir`]), its commits come in by
//! [`RepoOp::FastImport`] in the REPO jail over [`RepoFd::rehearsal`] (the one repository that op
//! imports into), from a stream this file builds from constants alone ([`fast_import_stream`]), and
//! its two branches are written through the descriptor `NewGitDir` holds, then read back through the
//! jail. With no `bwrap` the rehearsal refuses at [`Stage::Fixture`] before it makes anything: it never
//! runs git unjailed. A `.git` file, directory or link planted there fails the rehearsal at
//! [`Stage::Fixture`] with no git run, and so does a repository that does not read back as made; the
//! directory is removed, and the next start makes it again from nothing. Its admissions go into the
//! runner's lookup ([`Admitted`]) as a real landing's do, for that repository and that staging branch
//! only, and leave it at the finish.
//!
//! **The land area it uses** is `/var/lib/jkb-land/`[`KEY`], the gate's like any repository's. Its
//! commits are written with fixed dates, so every rehearsal lands the same commit.

use std::io::Write;
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context as _, Result};
use jkb_api::exec::ExecView;
use jkb_api::rbac::{Caller, Tickets};
use jkb_api::{Backend, LocalBackend, Request, Response};
use jkb_core::exec::land::Verdict;
use jkb_core::Db;
use jkb_land::git::{self, At, RepoOp, Rev};
use jkb_land::jail::Launcher;
use jkb_land::trust::RepoFd;
use jkb_land::{Config, Egress};
use rustix::fs::{fstat, mkdirat, openat, statat, unlinkat, AtFlags, Mode, OFlags};
use serde_json::{json, Value};

use super::{Admitted, ApiDaemon};

/// The rehearsal's repository key: its directory under the repositories root, and its land area.
pub(crate) const KEY: &str = "jkb-land-rehearsal";

/// The file a rehearsal's repository carries at its root, so a leftover one (a run killed before it
/// cleaned up) is told apart from anything else at [`KEY`].
pub(crate) const MARKER: &str = ".jkb-land-rehearsal";

/// The branch the rehearsal lands, and the staging branch it lands on.
pub(crate) const BRANCH: &str = "rehearsal";
/// The rehearsal repository's staging branch.
pub(crate) const ONTO: &str = "staging";

/// The repository's HEAD: an unborn branch, so no checkout holds the staging branch and the move-in
/// is the compare-and-swap.
const IDLE: &str = "jkb-rehearsal-idle";

/// How long the rehearsal's landing may run.
const TIMEOUT_MS: i64 = 20 * 60 * 1000;

/// Where a landing stopped: what a failed rehearsal names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stage {
    /// Making the throwaway repository.
    Fixture,
    /// The knowledge base, the review round and `staging.land`.
    Admission,
    /// `exec.land.due` and `exec.land.claim`: the runner did not take the landing.
    Claim,
    /// The runner's checks before anything runs (the queue's hash, the repository, the branches).
    Preflight,
    /// Re-raising the container's egress firewall before the gate.
    Firewall,
    /// The land gate, at the step named: `setup` before the queue grafted, else the queue's own.
    Gate(String),
    /// Moving the gated commit into the repository.
    MoveIn,
    /// The landing recorded on its task.
    Record,
    /// The runner's finish of the row.
    Report,
}

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fixture => f.write_str("fixture (the throwaway repository)"),
            Self::Admission => f.write_str("admission (staging.land)"),
            Self::Claim => f.write_str("claim (exec.land.due, exec.land.claim)"),
            Self::Preflight => f.write_str("preflight"),
            Self::Firewall => f.write_str("firewall (the egress raise before the gate)"),
            Self::Gate(step) => write!(f, "gate: {step}"),
            Self::MoveIn => f.write_str("move-in (the staging branch's compare-and-swap)"),
            Self::Record => f.write_str("record (the landing recorded on its task)"),
            Self::Report => f.write_str("report (the runner's finish)"),
        }
    }
}

/// A failed rehearsal: the stage, and why.
#[derive(Debug)]
pub(crate) struct Failed {
    /// Where it stopped.
    pub(crate) stage: Stage,
    /// Why, in one line.
    pub(crate) why: String,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the rehearsal failed at {}: {}", self.stage, self.why)
    }
}

impl std::error::Error for Failed {}

fn failed(stage: Stage, why: impl std::fmt::Display) -> anyhow::Error {
    anyhow::Error::new(Failed {
        stage,
        why: why.to_string(),
    })
}

fn say(log: &mut dyn Write, line: &str) {
    let _ = writeln!(log, "jkb exec land-runner: rehearsal: {line}");
}

/// Rehearse one landing through `cfg`, the runner's own configuration, with `egress` the runner's
/// loop state, its repository made under `repos` (the image's repositories root), every admission
/// recorded in `admitted` — the lookup the binary installed. Progress and the verdict go to `log`.
///
/// # Errors
/// A [`Failed`], naming the stage.
pub(crate) fn rehearse(
    cfg: &Config,
    repos: &Path,
    admitted: &Admitted,
    egress: &mut Egress,
    log: &mut dyn Write,
) -> Result<()> {
    let began = Instant::now();
    say(
        log,
        &format!(
            "landing {BRANCH} on {ONTO} in a throwaway repository, {}, with a knowledge base of its own",
            repos.join(KEY).display()
        ),
    );
    // Before anything is made: the rehearsal's repository is written only through the REPO jail,
    // never by git outside it.
    if cfg.launcher == Launcher::missing() {
        return Err(failed(
            Stage::Fixture,
            format!(
                "no bwrap at {}: the rehearsal's repository is made only inside the REPO jail, never \
                 by git outside it",
                jkb_land::jail::BWRAP.join(" or ")
            ),
        ));
    }
    let fixture =
        Fixture::make(cfg, repos).map_err(|e| failed(Stage::Fixture, format!("{e:#}")))?;
    let kb = Kb::admit(cfg, &fixture).map_err(|e| failed(Stage::Admission, format!("{e:#}")))?;
    say(log, &format!("{} admitted; the runner takes it", kb.id));
    let daemon = ApiDaemon::new(&kb.runner, admitted.clone());
    let ran = jkb_land::poll(&daemon, cfg, egress, true, log)
        .map_err(|e| failed(Stage::Claim, format!("{:?}: {}", e.kind, e.message)))?;
    if ran != 1 {
        return Err(failed(
            Stage::Claim,
            format!("the runner ran {ran} landing(s), not the rehearsal's one"),
        ));
    }
    let view = kb
        .status()
        .map_err(|e| failed(Stage::Report, format!("{e:#}")))?;
    let output = tail(&view);
    let staging = fixture.tip(cfg, ONTO).ok().flatten();
    let task = kb.task_status().unwrap_or_default();
    if let Err(f) = judge(&view, &output, staging.as_deref(), &kb.uid, &task) {
        say(log, &format!("FAILED at {}: {}", f.stage, f.why));
        let lines: Vec<&str> = output.lines().collect();
        say(log, "the landing's output ended:");
        for l in &lines[lines.len().saturating_sub(20)..] {
            let _ = writeln!(log, "    {l}");
        }
        if let Some(p) = view.output.as_ref().and_then(|o| o.log_path.as_deref()) {
            say(log, &format!("the gate's whole log: {p}"));
        }
        return Err(anyhow::Error::new(f));
    }
    say(
        log,
        &format!(
            "landed in {}s: admission, claim, preflight, firewall, export, gate (fetch, build, test, \
             shell suites, ui), move-in by compare-and-swap, record and report all passed",
            began.elapsed().as_secs()
        ),
    );
    Ok(())
}

/// The landing's output: the tail its row keeps.
fn tail(view: &ExecView) -> String {
    view.output
        .as_ref()
        .and_then(|o| jkb_api::exec::bytes("tail", &o.tail_b64).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// Whether the finished row `view` is a whole landing: landed, its staging branch moved to what it
/// reports (`staging`, read from the repository), its task `uid` recorded and done (`task`), the row
/// finished exit 0. Otherwise where it stopped, read from what the row records and the markers the
/// runner, the gate and the queue print (`output`).
pub(crate) fn judge(
    view: &ExecView,
    output: &str,
    staging: Option<&str>,
    uid: &str,
    task: &str,
) -> Result<(), Failed> {
    let fail = |stage: Stage, why: String| Err(Failed { stage, why });
    let Some(land) = view.land.as_ref() else {
        return fail(Stage::Report, "the row carries no landing".to_owned());
    };
    if view.state != "finished" {
        return fail(
            Stage::Report,
            format!("the row is {} after the runner's sweep", view.state),
        );
    }
    let Some(verdict) = land.verdict else {
        return fail(
            Stage::Report,
            "the runner finished the row with no verdict".to_owned(),
        );
    };
    let detail = land.detail.clone().unwrap_or_default();
    if verdict != Verdict::Landed {
        let (stage, line) = stopped_at(output, &detail);
        let outcome = land
            .outcome
            .clone()
            .unwrap_or_else(|| verdict.as_str().to_owned());
        return fail(
            stage,
            match line {
                Some(l) if !detail.contains(&l) => format!("{outcome}: {detail} ({l})"),
                _ => format!("{outcome}: {detail}"),
            },
        );
    }
    let Some(post) = land.post.as_deref() else {
        return fail(
            Stage::MoveIn,
            "the landing reports no commit it moved to".to_owned(),
        );
    };
    if staging != Some(post) {
        return fail(
            Stage::MoveIn,
            format!(
                "the landing reports {ONTO} moved to {post}, and the repository's {ONTO} is at {}",
                staging.unwrap_or("nothing")
            ),
        );
    }
    if !land.recorded.iter().any(|u| u == uid) || task != "done" {
        return fail(
            Stage::Record,
            format!(
                "the landing recorded {:?}, and its task is {task}, not done",
                land.recorded
            ),
        );
    }
    if view.exit_status != Some(0) || view.outcome.as_deref() != Some("exited") {
        return fail(
            Stage::Report,
            format!(
                "the row finished {} with status {:?}, not exited 0",
                view.outcome.as_deref().unwrap_or("with no outcome"),
                view.exit_status
            ),
        );
    }
    Ok(())
}

/// Where a landing that did not land stopped, and the queue's own line saying why when it printed
/// one: from the markers each part prints as it starts — the gate's `land-gate: landing`, the queue's
/// `merge-queue: graft` (before any candidate code), the gate's `land-gate: landed` — and the queue's
/// `… gate failed at <step> after …`.
fn stopped_at(output: &str, detail: &str) -> (Stage, Option<String>) {
    let lines: Vec<&str> = output.lines().collect();
    let has = |prefix: &str| lines.iter().any(|l| l.starts_with(prefix));
    if !has("land-gate: landing ") {
        let raise = has("land-runner: the firewall raise failed")
            || detail.contains("egress firewall could not be re-raised")
            || detail.contains("firewall raise");
        return (
            if raise {
                Stage::Firewall
            } else {
                Stage::Preflight
            },
            None,
        );
    }
    if has("land-gate: landed") {
        return (Stage::MoveIn, None);
    }
    if !has("merge-queue: graft ") {
        return (Stage::Gate("setup".to_owned()), None);
    }
    if detail == jkb_land::gate::NO_NETWORK_DETAIL {
        return (
            Stage::Gate("fetch (crates.io did not accept a connection)".to_owned()),
            None,
        );
    }
    let said = lines
        .iter()
        .rev()
        .find(|l| l.starts_with("eject: ") || l.starts_with("stall: ") || l.starts_with("error: "))
        .map(|l| (*l).to_owned());
    let step = said
        .as_deref()
        .and_then(|l| l.split_once(" gate failed at "))
        .and_then(|(_, rest)| rest.split_once(" after "))
        .map(|(step, _)| step.to_owned());
    (
        Stage::Gate(step.unwrap_or_else(|| "queue".to_owned())),
        said,
    )
}

// ---- the throwaway repository ---------------------------------------------------------------------

/// The rehearsal's repository at `<repos>/`[`KEY`]: removed when dropped.
pub(crate) struct Fixture {
    /// Its directory.
    pub(crate) dir: PathBuf,
    /// The head of [`BRANCH`]: what is admitted.
    pub(crate) head: String,
    /// The repository, as the REPO jail binds it: what its every git runs over.
    repo: RepoFd,
    _removed: Removed,
}

/// The rehearsal's directory as it was made and opened, held open with the repositories root it was
/// made in: emptied through its own descriptor when dropped, never by its path, and removed from the
/// root only while the name there is still it.
struct Removed {
    /// The repositories root, as opened once.
    repos: OwnedFd,
    /// The directory made in it, at [`KEY`].
    dir: OwnedFd,
}

impl Drop for Removed {
    fn drop(&mut self) {
        // Inside the directory made, wherever it now is: a link in it is removed, never followed.
        let _ = empty_at(self.dir.as_fd(), 0);
        // A directory or link put at its name since is not it, and stays.
        if is_at(self.repos.as_fd(), KEY, self.dir.as_fd()) {
            let _ = unlinkat(&self.repos, KEY, AtFlags::REMOVEDIR);
        }
    }
}

/// How every directory here is opened: read only, a directory, never through a link at its name.
fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// Open the repositories root `repos` as a directory, with no symlink at any component
/// (`openat2(RESOLVE_NO_SYMLINKS)`): what the rehearsal's directory is made in and then only ever
/// reached through.
#[cfg(target_os = "linux")]
fn open_repos(repos: &Path) -> Result<OwnedFd> {
    use rustix::fs::{ResolveFlags, CWD};
    rustix::fs::openat2(
        CWD,
        repos,
        dir_flags(),
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )
    .with_context(|| {
        format!(
            "opening {} without following a symlink at any component",
            repos.display()
        )
    })
}

/// Off Linux there is no `openat2(RESOLVE_NO_SYMLINKS)`: refused, as the land runner's trust base
/// refuses every open there (the runner runs in the dev container alone).
#[cfg(not(target_os = "linux"))]
fn open_repos(repos: &Path) -> Result<OwnedFd> {
    anyhow::bail!(
        "refusing to open {}: the rehearsal opens its repositories root only on Linux",
        repos.display()
    )
}

/// Whether `name` in `parent`, not followed if a link, is the directory `dir` holds (the same
/// `st_dev` and `st_ino`).
fn is_at(parent: BorrowedFd<'_>, name: &str, dir: BorrowedFd<'_>) -> bool {
    match (statat(parent, name, AtFlags::SYMLINK_NOFOLLOW), fstat(dir)) {
        (Ok(a), Ok(b)) => a.st_dev == b.st_dev && a.st_ino == b.st_ino,
        _ => false,
    }
}

/// The names in the directory `dir` holds, but `.` and `..`.
fn names_in(dir: BorrowedFd<'_>) -> rustix::io::Result<Vec<std::ffi::CString>> {
    Ok(rustix::fs::Dir::read_from(dir)?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_owned())
        .filter(|n| !matches!(n.as_bytes(), b"." | b".."))
        .collect())
}

/// Deeper than any directory the rehearsal makes (`.git/refs/heads` is three), so a tree an agent
/// grows in it ends the removal rather than the runner's stack or descriptors.
const MAX_DEPTH: usize = 16;

/// Remove everything in the directory `dir` holds, never following a link: a directory in it is
/// opened `O_NOFOLLOW` through `dir` and emptied the same way, and anything else, a link included, is
/// unlinked from `dir`. No path is resolved.
fn empty_at(dir: BorrowedFd<'_>, depth: usize) -> rustix::io::Result<()> {
    if depth > MAX_DEPTH {
        return Err(rustix::io::Errno::NAMETOOLONG);
    }
    for name in names_in(dir)? {
        match openat(dir, name.as_c_str(), dir_flags(), Mode::empty()) {
            Ok(sub) => {
                empty_at(sub.as_fd(), depth + 1)?;
                unlinkat(dir, name.as_c_str(), AtFlags::REMOVEDIR)?;
            }
            Err(rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => {
                unlinkat(dir, name.as_c_str(), AtFlags::empty())?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Fixture {
    /// Make the repository: a staging branch holding a crate and its gate scripts, and [`BRANCH`] one
    /// commit ahead, imported in the REPO jail of `cfg`'s launcher. A rehearsal's leftover at the path
    /// is removed first; anything else is refused. Whatever fails, the directory is removed.
    ///
    /// **Made once, then never looked up by path.** `<repos>/`[`KEY`] is a name the agent can
    /// change: once the directory appears it can rename it away and put a link there, naming a
    /// directory outside its sandbox that this uid can write, where every later step by path would
    /// then make the marker and `.git`. So the root is opened once with no symlink at any component,
    /// the directory is made in it by `mkdirat`, opened through it `O_NOFOLLOW`, and refused unless it
    /// is an empty directory of this uid's with no group or other write; the marker, `.git` and its
    /// skeleton are all made through that descriptor. Hard links cannot name directories, and the
    /// repositories root is its own mount, so a directory opened in it stays in it whatever is renamed
    /// later. The repository the REPO jail then opens by path must be that same directory
    /// ([`RepoFd::is_same_dir`]), or nothing is imported.
    fn make(cfg: &Config, repos: &Path) -> Result<Self> {
        let dir = repos.join(KEY);
        let root = open_repos(repos)?;
        clear_leftover(root.as_fd(), &dir)?;
        mkdirat(&root, KEY, Mode::from_raw_mode(0o755))
            .with_context(|| format!("making {}", dir.display()))?;
        #[cfg(test)]
        plant(Planted::Created, &dir);
        let opened = openat(&root, KEY, dir_flags(), Mode::empty()).with_context(|| {
            format!(
                "opening {} as made, without following a link (something replaced it)",
                dir.display()
            )
        })?;
        let st = fstat(&opened).with_context(|| format!("reading {}", dir.display()))?;
        anyhow::ensure!(
            st.st_uid == rustix::process::getuid().as_raw()
                && st.st_mode & 0o022 == 0
                && names_in(opened.as_fd()).is_ok_and(|n| n.is_empty()),
            "{} is not the empty directory of this user's that was just made there: something \
             replaced it",
            dir.display()
        );
        let removed = Removed {
            repos: root,
            dir: opened,
        };
        #[cfg(test)]
        plant(Planted::Dir, &dir);
        // The marker before anything else, so a run killed at any later point leaves a directory the
        // next start knows for its own and makes again from nothing. `O_EXCL | O_NOFOLLOW`: never
        // through a link planted at its name.
        openat(
            &removed.dir,
            MARKER,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o644),
        )
        .map_err(std::io::Error::from)
        .and_then(|f| {
            std::fs::File::from(f).write_all(
                b"The land runner's rehearsal repository (jkb exec land-runner --rehearse): \
                  made and removed by each rehearsal.\n",
            )
        })
        .with_context(|| format!("marking {}", dir.display()))?;
        #[cfg(test)]
        plant(Planted::Marked, &dir);
        // `.git` by `mkdirat` in the directory held, so nothing planted there is ever followed.
        let git = crate::gitrepo::NewGitDir::make(removed.dir.as_fd(), &dir, IDLE)?;
        #[cfg(test)]
        plant(Planted::GitDir, &dir);
        let repo = RepoFd::rehearsal(&cfg.repos)
            .context("opening the rehearsal's repository for the REPO jail")?;
        anyhow::ensure!(
            repo.is_same_dir(removed.dir.as_fd())
                .with_context(|| format!("reading {}", repo.path().display()))?,
            "the repository at {} is not the directory the rehearsal made: something was put at its \
             path after it was made",
            repo.path().display()
        );
        let tips = import(cfg, &repo, &fast_import_stream())?;
        let tip_of = |branch: &str| -> Result<String> {
            let full = format!("refs/heads/{branch}");
            tips.iter()
                .find(|(_, r)| *r == full)
                .map(|(o, _)| o.clone())
                .with_context(|| format!("the import set no {full} (it printed {tips:?})"))
        };
        anyhow::ensure!(
            tips.len() == 2,
            "the import set {} refs, not the rehearsal's two: {tips:?}",
            tips.len()
        );
        let staging = tip_of(ONTO)?;
        let head = tip_of(BRANCH)?;
        git.set_ref(ONTO, &staging)?;
        git.set_ref(BRANCH, &head)?;
        let me = Self {
            dir,
            head,
            repo,
            _removed: removed,
        };
        // Read back through the jail: a repository that does not resolve as made (its refs or its
        // objects not where they were written) fails here, at the fixture, not at a later stage.
        for (branch, want) in [(ONTO, &staging), (BRANCH, &me.head)] {
            let got = me.tip(cfg, branch)?;
            anyhow::ensure!(
                got.as_deref() == Some(want.as_str()),
                "the repository does not read back as made: refs/heads/{branch} resolves to {} in the \
                 REPO jail, not the imported {want}",
                got.as_deref().unwrap_or("no commit")
            );
        }
        Ok(me)
    }

    /// The commit `refs/heads/<branch>` names, read in the REPO jail; `None` when it names none.
    ///
    /// # Errors
    /// The jail refused (the config audit, no `bwrap`) or could not start.
    pub(crate) fn tip(&self, cfg: &Config, branch: &str) -> Result<Option<String>> {
        let op = RepoOp::Commit(Rev::Branch(git::Branch::new(branch)?));
        let out = git::repo_git(&cfg.launcher, &self.repo, None, At::Repo, &op)?
            .stdin(Stdio::null())
            .output()
            .context("running git in the REPO jail")?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(
            git::Oid::new(String::from_utf8_lossy(&out.stdout).trim())?
                .as_str()
                .to_owned(),
        ))
    }
}

/// Feed `stream` to [`RepoOp::FastImport`] over `repo`, in the REPO jail: the commits' objects come
/// into the repository, and the refs the stream set come back as `(object id, ref)`, none of them
/// written there.
///
/// # Errors
/// The jail refused or could not start, the import failed, or it printed anything but object ids
/// and refs.
fn import(cfg: &Config, repo: &RepoFd, stream: &[u8]) -> Result<Vec<(String, String)>> {
    let mut child = git::repo_git(&cfg.launcher, repo, None, At::Repo, &RepoOp::FastImport)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting the import in the REPO jail")?;
    // Dropped at the end of the statement, so the import sees its stream end.
    let fed = child
        .stdin
        .take()
        .context("the import's stdin")?
        .write_all(stream);
    let out = child
        .wait_with_output()
        .context("waiting for the import in the REPO jail")?;
    anyhow::ensure!(
        fed.is_ok() && out.status.success(),
        "the import in the REPO jail failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| {
            let (oid, r) = l
                .split_once(' ')
                .with_context(|| format!("the import printed `{l}`, not `<object id> <ref>`"))?;
            Ok((git::Oid::new(oid)?.as_str().to_owned(), r.to_owned()))
        })
        .collect()
}

/// Where a test plants something while [`Fixture::make`] runs.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Planted {
    /// Once the repository's directory is made, before it is opened.
    Created,
    /// Once the repository's directory is made and opened, before its marker and its `.git` exist.
    Dir,
    /// Once its marker is written, before its `.git` is made.
    Marked,
    /// Once its `.git` is made, before the repository is opened for the REPO jail and imported into.
    GitDir,
}

/// What a test plants, on this thread, while [`Fixture::make`] runs: called with where and the
/// repository's directory.
#[cfg(test)]
pub(crate) type Planter = Box<dyn Fn(Planted, &Path)>;

#[cfg(test)]
thread_local! {
    pub(crate) static PLANT: std::cell::RefCell<Option<Planter>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn plant(at: Planted, dir: &Path) {
    PLANT.with(|p| {
        if let Some(f) = p.borrow().as_ref() {
            f(at, dir);
        }
    });
}

/// Remove a rehearsal's leftover at [`KEY`] in `repos`, the repositories root as held open (`dir` is
/// its path, for messages alone); refuse anything else there. Through descriptors only: the leftover
/// is opened `O_NOFOLLOW` in `repos`, must be this user's directory carrying the [`MARKER`] as a
/// regular file, and is emptied through its own descriptor, so a link at its name, or in it, is never
/// followed.
fn clear_leftover(repos: BorrowedFd<'_>, dir: &Path) -> Result<()> {
    let stranger = || {
        anyhow::anyhow!(
            "{} exists and is not a rehearsal's leftover (it carries no {MARKER}): the rehearsal makes \
             its repository there and removes nothing it did not make, so move it away",
            dir.display()
        )
    };
    let left = match openat(repos, KEY, dir_flags(), Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => return Err(stranger()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let marked = statat(&left, MARKER, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|m| {
        rustix::fs::FileType::from_raw_mode(m.st_mode) == rustix::fs::FileType::RegularFile
    });
    let mine = fstat(&left).is_ok_and(|m| m.st_uid == rustix::process::getuid().as_raw());
    if !(marked && mine) {
        return Err(stranger());
    }
    empty_at(left.as_fd(), 0)
        .and_then(|()| {
            if is_at(repos, KEY, left.as_fd()) {
                unlinkat(repos, KEY, AtFlags::REMOVEDIR)
            } else {
                Ok(())
            }
        })
        .with_context(|| format!("removing the last rehearsal's {}", dir.display()))
}

/// The rehearsal's crate and gate scripts, path, executable and contents: the full gate's every step
/// has something real to run — a crate with one crates.io dependency (`fetch`), built (`build`), with
/// a unit test and a doctest (`test`), one shell suite (`shell`), and a ui step that says there is no
/// ui. The toolchain pin is jkb's own, which the image carries.
const BASE: &[(&str, bool, &str)] = &[
    (
        "README.md",
        false,
        "The land runner's rehearsal repository: `jkb exec land-runner --rehearse` lands one reviewed \
         commit here through the whole landing path, then removes it.\n",
    ),
    (
        "Cargo.toml",
        false,
        "[package]\nname = \"jkb-land-rehearsal\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         publish = false\n\n[dependencies]\ncfg-if = \"=1.0.4\"\n\n[workspace]\n",
    ),
    (
        "Cargo.lock",
        false,
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\n\
         version = 4\n\n[[package]]\nname = \"cfg-if\"\nversion = \"1.0.4\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
         checksum = \"9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801\"\n\n\
         [[package]]\nname = \"jkb-land-rehearsal\"\nversion = \"0.1.0\"\ndependencies = [\n \"cfg-if\",\n]\n",
    ),
    (
        "rust-toolchain.toml",
        false,
        include_str!("../../../../../rust-toolchain.toml"),
    ),
    ("src/lib.rs", false, LIB_BASE),
    (
        "scripts/build.sh",
        true,
        "#!/bin/sh\nset -e\ncargo build --locked --all-targets\n",
    ),
    (
        "scripts/test.sh",
        true,
        "#!/bin/sh\n# Unit tests and doctests.\nset -e\ncargo test --locked\n",
    ),
    (
        "scripts/tests/rehearsal.test.sh",
        true,
        "#!/bin/sh\n# The shell-suite step: one suite, run from the repository's root.\n\
         [ -f Cargo.toml ] || { echo \"the suite did not run from the repository's root\" >&2; exit 1; }\n\
         echo \"rehearsal suite: ok\"\n",
    ),
    (
        "scripts/ui-gate.sh",
        true,
        "#!/bin/sh\necho \"ui-gate: the rehearsal repository has no ui\"\n",
    ),
];

const LIB_BASE: &str =
    "//! The land rehearsal's crate: one crates.io dependency, a unit test and a doctest.

cfg_if::cfg_if! {
    if #[cfg(unix)] {
        /// Whether this was built for a Unix.
        pub const UNIX: bool = true;
    } else {
        /// Whether this was built for a Unix.
        pub const UNIX: bool = false;
    }
}

/// One more than `n`.
///
/// ```
/// assert_eq!(jkb_land_rehearsal::next(1), 2);
/// ```
#[must_use]
pub fn next(n: u32) -> u32 {
    n + 1
}

#[cfg(test)]
mod tests {
    #[test]
    fn next_is_one_more() {
        assert_eq!(super::next(1), 2);
    }
}
";

/// The reviewed commit: one function more, with its own test and doctest.
const LIB_CHANGE: &str =
    "//! The land rehearsal's crate: one crates.io dependency, a unit test and a doctest.

cfg_if::cfg_if! {
    if #[cfg(unix)] {
        /// Whether this was built for a Unix.
        pub const UNIX: bool = true;
    } else {
        /// Whether this was built for a Unix.
        pub const UNIX: bool = false;
    }
}

/// One more than `n`.
///
/// ```
/// assert_eq!(jkb_land_rehearsal::next(1), 2);
/// ```
#[must_use]
pub fn next(n: u32) -> u32 {
    n + 1
}

/// One less than `n`, or 0.
///
/// ```
/// assert_eq!(jkb_land_rehearsal::previous(2), 1);
/// ```
#[must_use]
pub fn previous(n: u32) -> u32 {
    n.saturating_sub(1)
}

#[cfg(test)]
mod tests {
    #[test]
    fn next_is_one_more() {
        assert_eq!(super::next(1), 2);
    }

    #[test]
    fn previous_is_one_less() {
        assert_eq!(super::previous(1), 0);
    }
}
";

/// One `fast-import` commit on `reference`, marked `mark`, on `from` when given, writing `files`.
fn commit(
    s: &mut Vec<u8>,
    reference: &str,
    mark: &str,
    from: Option<&str>,
    message: &str,
    files: &[(&str, bool, &str)],
) {
    // Fixed dates and identity: every rehearsal writes the same commits.
    let who = "jkb land rehearsal <rehearsal@localhost> 1700000000 +0000";
    s.extend_from_slice(
        format!(
            "commit {reference}\nmark {mark}\nauthor {who}\ncommitter {who}\ndata {}\n{message}\n",
            message.len()
        )
        .as_bytes(),
    );
    if let Some(from) = from {
        s.extend_from_slice(format!("from {from}\n").as_bytes());
    }
    for (path, exec, body) in files {
        let mode = if *exec { "100755" } else { "100644" };
        s.extend_from_slice(format!("M {mode} inline {path}\ndata {}\n", body.len()).as_bytes());
        s.extend_from_slice(body.as_bytes());
        s.push(b'\n');
    }
    s.push(b'\n');
}

/// The repository's two commits: the staging branch, and [`BRANCH`] one commit ahead.
pub(crate) fn fast_import_stream() -> Vec<u8> {
    let mut s = Vec::new();
    commit(
        &mut s,
        &format!("refs/heads/{ONTO}"),
        ":1",
        None,
        "The rehearsal's staging branch: a crate and its gate scripts",
        BASE,
    );
    commit(
        &mut s,
        &format!("refs/heads/{BRANCH}"),
        ":2",
        Some(":1"),
        "The reviewed commit the rehearsal lands",
        &[("src/lib.rs", false, LIB_CHANGE)],
    );
    s.extend_from_slice(b"done\n");
    s
}

// ---- the rehearsal's own knowledge base -------------------------------------------------------------

/// An in-memory knowledge base holding the rehearsal's repository, its task, a clean review round of
/// [`BRANCH`]'s head and the landing `staging.land` admitted.
struct Kb {
    db: Db,
    op: LocalBackend,
    runner: LocalBackend,
    uid: String,
    id: String,
}

fn call(b: &LocalBackend, request: &Value) -> Result<Response> {
    let op = request["op"].as_str().unwrap_or("?").to_owned();
    let r: Request = serde_json::from_value(request.clone())
        .with_context(|| format!("{op}: the request does not parse"))?;
    b.call(r)
        .map_err(|e| anyhow::anyhow!("{op} refused: {}", e.message))
}

impl Kb {
    /// The knowledge base, its runner's credential, the task and its review, and the landing admitted
    /// — as an operator and a coordinator would make them, through the ops.
    fn admit(cfg: &Config, fixture: &Fixture) -> Result<Self> {
        let db = Db::open_in_memory()?;
        let tickets = Arc::new(Tickets::default());
        let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
        let token = match call(&op, &json!({ "op": "role.rotate_container" }))? {
            Response::Granted { token, .. } => token,
            other => anyhow::bail!("role.rotate_container: {other:?}"),
        };
        let runner = LocalBackend::new(db.clone())
            .with_tickets(tickets)
            .with_caller(Caller::Token(token));
        let dir = fixture.dir.display().to_string();
        let uri = format!("file://{dir}");
        db.write_txn("rehearsal", move |c, m| {
            let ns = jkb_core::ns::ensure(c, m, &format!("repos/{KEY}"))?;
            jkb_core::mount::create(
                c,
                m,
                ns,
                &uri,
                jkb_types::SyncMode::Bidirectional,
                "document",
                None,
                None,
                jkb_types::ConflictPolicy::Manual,
            )
        })?;
        // The runner checks in, as its first poll would: `staging.land` refuses while none is alive.
        call(
            &runner,
            &json!({ "op": "exec.land.due", "instance": cfg.boot, "max": 1 }),
        )?;
        let uid = match call(
            &op,
            &json!({ "op": "task.add", "text": "the land runner's rehearsal", "cwd": dir }),
        )? {
            Response::Added { added } => added.uid,
            other => anyhow::bail!("task.add: {other:?}"),
        };
        call(
            &op,
            &json!({ "op": "task.start", "uid": uid, "take": { "owner": "rehearsal:1" },
                     "place": { "branch": BRANCH, "repo": KEY, "onto": ONTO } }),
        )?;
        let ns = format!("repos/{KEY}/codereviews/{BRANCH}");
        call(
            &op,
            &json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                     "ns": ns, "findings": [{ "severity": "nit", "summary": "the rehearsal's round" }] }),
        )?;
        call(
            &op,
            &json!({ "op": "task.review_record", "repo": KEY, "branch": BRANCH,
                     "sha": fixture.head, "findings": ns }),
        )?;
        let id = match call(
            &op,
            &json!({ "op": "staging.land", "repo": KEY, "branch": BRANCH, "onto": ONTO,
                     "repo_dir": dir, "head": fixture.head, "timeout_ms": TIMEOUT_MS,
                     "gate": "full" }),
        )? {
            Response::ExecRequested { request, .. } => request.id,
            other => anyhow::bail!("staging.land: {other:?}"),
        };
        Ok(Self {
            db,
            op,
            runner,
            uid,
            id,
        })
    }

    /// The landing's row, with its output.
    fn status(&self) -> Result<ExecView> {
        match call(&self.op, &json!({ "op": "exec.status", "id": self.id }))? {
            Response::ExecRequest { request } => Ok(request),
            other => anyhow::bail!("exec.status: {other:?}"),
        }
    }

    /// The task's status.
    fn task_status(&self) -> Result<String> {
        let uid = self.uid.clone();
        Ok(self.db.read(move |c| {
            let Some(id) = jkb_core::item::id_for_uid(c, &uid)? else {
                return Ok(String::new());
            };
            Ok(jkb_core::item::get(c, id)?
                .and_then(|i| i.status)
                .unwrap_or_default())
        })?)
    }
}
