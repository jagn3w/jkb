//! `jkb exec land-runner`: run the landings jkb admitted (`staging.land`), in the dev container, outside
//! every agent's sandbox (the "landing on a staging branch" design, revised: the land runner's trust
//! base).
//!
//! **What this crate can do is decided by the compiler, not by a scan of its text.** It opens, stats,
//! removes and spawns nothing itself: `clippy.toml` refuses every such std call, and the two lints are
//! FORBIDDEN at this root, so no `#[allow]` below compiles. Clippy resolves a call to the item it names,
//! so an alias, `extern crate … as`, a re-export, a macro, `include!` or `#[path]` is refused alike.
//! What it reaches beyond std is its dependency list — `jkb-land-trust` for every path ([`trust`]) and
//! program ([`jail`]), `jkb-types` for the landing's vocabulary, and nothing that holds a daemon
//! client, a database or the network: it speaks to the daemon only through [`Daemon`], which `jkb-cli`
//! implements, and gets the config audit as an [`Audit`]. `tests/boundary.rs` holds both.
//!
//! **The invariant** ([`trust`]): the land runner trusts no path an agent can write, and no jail it
//! builds binds anything an agent can write — with one named exception, the real repository, which it
//! writes only by git plumbing inside a jail that binds that repository alone, opened by descriptor
//! without following symlinks. Two processes, two uids, three jail kinds ([`jail`]):
//!
//! - **R, this runner**: uid `vscode`, the pinned root-owned `$JKB_HOOK_BIN`, supervised under PID 1,
//!   holding the container credential. It claims a landing, re-raises the container's firewall before
//!   each gate ([`jail::firewall_command`]), exports the reviewed head as a pack from the
//!   real repository (inside the REPO jail), starts the gate, streams its output to the daemon, moves
//!   the verified result in (inside the REPO jail), and finishes the row with a STRUCTURED result
//!   ([`LandResult`]) the daemon records from — never from the text. It writes no file, and every
//!   program it starts is found on root's directories ([`jail::system_path`]).
//! - **G, the land gate** ([`gate`], `jkb exec land-gate`): uid `jkb-land`, started through one sudoers
//!   rule with exactly those arguments, everything else on stdin and validated as untrusted. It owns
//!   the land area and runs jkb's own merge queue over a clone of its own, with a toolchain no agent can
//!   write, and caches carried only from landings that landed.
//!
//! **The move-in** is the one place a landing writes agent-writable space: a hash-verified pack, then a
//! compare-and-swap of the staging branch, or a fast-forward of the clean worktree holding it — by
//! audited, hooks-off git inside a jail that binds only that repository. A dirty holding worktree is a
//! stall and a staging branch that moved during the gate is a requeue (exit 7): nothing moves either
//! way.

#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::VecDeque;
use std::io::{Read as _, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use jkb_types::exec::land::{self, LandResult, Landing, Verdict};
use jkb_types::exec::{MAX_CHUNK_BYTES, MAX_TAIL_BYTES};

mod daemon;
pub mod gate;

pub use daemon::{Claimed, Daemon, DaemonError, ErrorKind, Finish, Held, Lease};
pub use jkb_land_trust::{git, jail, trust};

use git::{At, Branch, Oid, RepoOp, Rev};
use jail::{Launcher, Probe};
use trust::{Policy, RepoFd, Repos, Trusted};

/// The image's trust policy and jail launcher, made by the binary — the only code that can: the trust
/// base's `Policy::image` and `Launcher::bwrap` take the binary's `jkb_land_host::Host`, a crate the
/// runner does not depend on. Every entry (`run`, `jail_check`, `gate::run_cli`) is handed one, so the
/// runner checks against and jails with exactly what the binary made, and makes neither itself.
pub struct Image {
    /// The image's trust policy, or why it cannot be read.
    pub policy: Result<Policy>,
    /// `bwrap`, if one is installed.
    pub launcher: Option<Launcher>,
}

/// How often the runner asks for landings with nothing running.
pub const POLL_EVERY: Duration = Duration::from_secs(10);

/// The exit status of a landing the runner refused to start: nothing ran.
pub const RUNNER_REFUSED: i64 = gate::REFUSED;

/// The longest the runner waits past a landing's timeout for the gate to stop by itself.
const GATE_GRACE: Duration = Duration::from_mins(5);

/// The longest one landing's output may go between reports before it is sent anyway.
const FLUSH_EVERY: Duration = Duration::from_millis(500);

/// The most landings one poll claims.
const MAX_DUE: usize = 16;

fn api(what: &str, e: impl std::fmt::Display) -> DaemonError {
    DaemonError::new(ErrorKind::Other, format!("{what}: {e}"))
}

/// How the runner starts the land gate.
#[derive(Clone)]
pub enum GateLauncher {
    /// `sudo -n -u jkb-land /usr/local/lib/jkb-hook/jkb exec land-gate`: the sudoers rule matches
    /// exactly these arguments, and everything else arrives on stdin.
    Sudo,
    /// The gate in this process, on a thread — for the end-to-end tests, which cannot sudo (the
    /// `testing` feature).
    #[cfg(feature = "testing")]
    InProcess(std::sync::Arc<gate::GateConfig>),
}

impl std::fmt::Debug for GateLauncher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sudo => f.write_str("Sudo"),
            #[cfg(feature = "testing")]
            Self::InProcess(_) => f.write_str("InProcess"),
        }
    }
}

/// How the runner re-raises the container's egress firewall before each gate.
#[derive(Clone)]
pub enum Raise {
    /// `sudo -n /usr/local/bin/init-firewall.sh`, no argument ([`jail::firewall_command`]): the image's
    /// sudoers rule matches exactly that.
    Sudo,
    /// A stand-in — for the end-to-end tests, which cannot sudo (the `testing` feature). `Err` carries
    /// the raise's last line.
    #[cfg(feature = "testing")]
    Fake(std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>),
    /// A program in `sudo`'s place, through the same spawn, pipe and kill as [`Raise::Sudo`] — for
    /// the end-to-end tests of a raise whose processes outlive the one killed (the `testing` feature).
    #[cfg(feature = "testing")]
    Program(Vec<String>),
}

impl std::fmt::Debug for Raise {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sudo => f.write_str("Sudo"),
            #[cfg(feature = "testing")]
            Self::Fake(_) => f.write_str("Fake"),
            #[cfg(feature = "testing")]
            Self::Program(_) => f.write_str("Program"),
        }
    }
}

/// How many times one landing tries to raise the firewall before it is refused.
pub const RAISE_ATTEMPTS: usize = 3;

/// The longest one raise may run before it is killed: the script makes ~20 DNS lookups.
pub const RAISE_TIMEOUT: Duration = Duration::from_mins(2);

/// How often, at most, the runner retries a raise while egress is down after one of its own failed.
pub const RAISE_HEAL_EVERY: Duration = Duration::from_mins(1);

/// When the runner's raises run: the pauses between a landing's attempts, each attempt's timeout, and
/// how often a failed raise is healed. A field of [`Config`], so a test sets it and nothing else can
/// (never an environment variable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaiseTiming {
    /// The pause after the first and the second failed attempt.
    pub pauses: [Duration; RAISE_ATTEMPTS - 1],
    /// Each attempt is killed after this.
    pub timeout: Duration,
    /// While egress is down, at most one raise per this.
    pub heal_every: Duration,
}

impl RaiseTiming {
    /// The image's: 5 s and 20 s between attempts, [`RAISE_TIMEOUT`], [`RAISE_HEAL_EVERY`].
    pub const IMAGE: Self = Self {
        pauses: [Duration::from_secs(5), Duration::from_secs(20)],
        timeout: RAISE_TIMEOUT,
        heal_every: RAISE_HEAL_EVERY,
    };
}

/// The runner's loop state about the container's egress. A failed raise goes through the script's
/// fail-closed path, which denies egress for the WHOLE container (agents' API traffic and the runner's
/// own link to the daemon included), so a raise the runner started is the runner's to heal: [`poll`]
/// retries one before each sweep while this is down, at most once per [`RaiseTiming::heal_every`].
#[derive(Debug, Default)]
pub struct Egress {
    /// When the last raise that left egress down was tried; `None` while egress is up.
    down_since: Option<Instant>,
}

impl Egress {
    /// Whether a raise of this runner's failed and none has succeeded since.
    #[must_use]
    pub const fn is_down(&self) -> bool {
        self.down_since.is_some()
    }
}

/// How one runner runs.
pub struct Config {
    /// Its container boot, `host#boot`.
    pub boot: String,
    /// Where a landing's repository must be ([`Repos::image`]).
    pub repos: Repos,
    /// The land area's root ([`trust::LAND_AREA`] in the image).
    pub area_root: PathBuf,
    /// Who the agent is.
    pub policy: Policy,
    /// How a REPO jail starts.
    pub launcher: Launcher,
    /// How the gate starts.
    pub gate: GateLauncher,
    /// How the firewall is re-raised before each gate.
    pub raise: Raise,
    /// When the raises run.
    pub raise_timing: RaiseTiming,
    /// A raise killed at its timeout whose root script may still be running (start with
    /// `InFlight::default()`).
    pub in_flight: InFlight,
    /// Why every landing is refused, when a check at start failed (no `bwrap`, no nested user
    /// namespace): nothing runs unjailed, and no candidate is ejected for the runner's fault.
    pub refuse_all: Option<String>,
    /// How often a sweep with landings checks in with the daemon while they run ([`checked_in`]):
    /// [`POLL_EVERY`] in the image.
    pub check_in_every: Duration,
}

impl Config {
    fn runner(&self) -> String {
        land::runner(&self.boot)
    }
}

/// The output of one landing, as it goes: streamed in chunks, its last [`MAX_TAIL_BYTES`] kept for
/// the finish. The runner writes no file: the gate keeps
/// the whole log in the land area.
struct Sink<'a> {
    daemon: &'a dyn Daemon,
    id: String,
    runner: String,
    tail: VecDeque<u8>,
    total: i64,
    pending: Vec<u8>,
    last: Instant,
    log_path: Option<String>,
}

impl Sink<'_> {
    fn push(&mut self, bytes: &[u8]) {
        self.total = self
            .total
            .saturating_add(i64::try_from(bytes.len()).unwrap_or(i64::MAX));
        self.tail.extend(bytes);
        let over = self.tail.len().saturating_sub(MAX_TAIL_BYTES);
        self.tail.drain(..over);
        self.pending.extend(bytes);
        if self.pending.len() >= MAX_CHUNK_BYTES || self.last.elapsed() >= FLUSH_EVERY {
            self.flush();
        }
    }

    fn say(&mut self, line: &str) {
        self.push(format!("land-runner: {line}\n").as_bytes());
    }

    fn flush(&mut self) {
        self.last = Instant::now();
        while !self.pending.is_empty() {
            let n = self.pending.len().min(MAX_CHUNK_BYTES);
            let chunk: Vec<u8> = self.pending.drain(..n).collect();
            // A chunk that cannot be sent is in the tail and the gate's log: the stream is a hint.
            let _ = self.daemon.output(&self.id, &self.runner, &chunk);
        }
    }

    fn finish(&mut self, result: &LandResult) -> Result<(), DaemonError> {
        self.flush();
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        let (outcome, exit_status) = match result.verdict {
            Verdict::TimedOut => ("timed_out", None),
            Verdict::Interrupted => ("interrupted", None),
            v => ("exited", Some(exit_of(v, result.queue_exit))),
        };
        let finish = Finish {
            id: self.id.clone(),
            runner: self.runner.clone(),
            outcome,
            exit_status,
            tail,
            total_bytes: self.total,
            log_path: self.log_path.clone(),
            result: result.clone(),
        };
        // A finish lost to a daemon restart is retried; the op is idempotent for identical values.
        let mut pause = Duration::from_secs(1);
        for _ in 0..30 {
            match self.daemon.finish(&finish) {
                Ok(()) => return Ok(()),
                Err(e) if matches!(e.kind, ErrorKind::Busy | ErrorKind::Unavailable) => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_secs(30));
                }
                Err(e) => return Err(e),
            }
        }
        Err(api("exec.finish", "the daemon did not take the finish"))
    }
}

/// The exit status a landing's row finishes with: the queue's own when it ran, else the one its
/// verdict names in the queue's contract (stall 4, requeue 7, refused 125).
#[must_use]
pub fn exit_of(verdict: Verdict, queue_exit: Option<i64>) -> i64 {
    match verdict {
        Verdict::Landed => 0,
        Verdict::Requeue => 7,
        Verdict::Refused => RUNNER_REFUSED,
        // A queue that exited 0 and a move-in that then stalled or failed is not a 0.
        _ => match queue_exit {
            Some(n) if n != 0 => n,
            _ => match verdict {
                Verdict::Eject => 2,
                Verdict::Stall => 4,
                _ => 3,
            },
        },
    }
}

/// The gate's timeout when the row allows `allowed` and `spent` has gone before its gate starts
/// (preflight, the firewall raise): what is left, so the landing ends inside the row's own deadline
/// (`timeout + RUN_GRACE_MS`, the daemon's). `None` when nothing is left: the landing is refused.
#[must_use]
pub fn gate_time(allowed: Duration, spent: Duration) -> Option<Duration> {
    allowed.checked_sub(spent).filter(|t| !t.is_zero())
}

/// A refusal: the landing ends `refused`, status 125, nothing ran.
fn refused(why: impl Into<String>) -> LandResult {
    LandResult::bare(
        Verdict::Refused,
        Some(RUNNER_REFUSED),
        one_line(&why.into()),
    )
}

/// `text` as a detail line: control characters escaped, at most [`land::MAX_DETAIL_BYTES`].
fn one_line(text: &str) -> String {
    let mut s = land::clip(text);
    while s.len() > land::MAX_DETAIL_BYTES {
        s.pop();
    }
    s
}

/// The real repository, opened by descriptor, and the REPO jail over it.
struct Repo<'a> {
    cfg: &'a Config,
    fd: RepoFd,
    /// The worktree holding the staging branch, when one outside the repository does.
    worktree: Option<RepoFd>,
}

impl Repo<'_> {
    /// `op` at `at`, inside the REPO jail, after the trust base's config audit of that directory.
    fn op_in(&self, at: At, op: &RepoOp, stdin: Stdio) -> Result<Output> {
        let mut sp = git::repo_git(&self.cfg.launcher, &self.fd, self.worktree.as_ref(), at, op)?;
        let out = sp
            .stdin(stdin)
            .output()
            .with_context(|| format!("running git ({op:?}) in its jail"))?;
        drop(sp);
        Ok(out)
    }

    fn op(&self, op: &RepoOp) -> Result<Output> {
        self.op_in(At::Repo, op, Stdio::null())
    }

    /// The commit `rev` names, `None` when it names none.
    fn commit(&self, rev: Rev) -> Result<Option<String>> {
        let o = self.op(&RepoOp::Commit(rev))?;
        Ok(o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).trim().to_owned()))
    }
}

/// What the runner learned before the gate: the repository, the base tip, and the objects to send.
struct Prepared<'a> {
    repo: Repo<'a>,
    pre: String,
    haves: Vec<String>,
}

/// Why `landing` cannot be landed here, before anything runs; or the repository and the base.
fn preflight<'a>(cfg: &'a Config, landing: &Landing) -> Result<Prepared<'a>, Box<LandResult>> {
    if let Some(why) = &cfg.refuse_all {
        return Err(Box::new(refused(why.clone())));
    }
    if land::script_blake3() != landing.script_blake3 {
        return Err(Box::new(refused(format!(
            "this container's pinned jkb carries merge queue {}, and the daemon that admitted the \
             landing carries {}: re-pin the container's jkb (./scripts/setup.sh) so both run one copy, \
             then land again",
            land::script_blake3(),
            landing.script_blake3
        ))));
    }
    let fd = RepoFd::open(&cfg.repos, &landing.repo, &landing.repo_dir)
        .map_err(|e| refused(format!("{e:#}")))?;
    if !fd.is_main_root() {
        return Err(Box::new(refused(format!(
            "{} holds no .git directory: a landing names a repository's main root",
            fd.path().display()
        ))));
    }
    let repo = Repo {
        cfg,
        fd,
        worktree: None,
    };
    let fail = |e: anyhow::Error| refused(format!("{e:#}"));
    // Defence in depth: the daemon refused every protected name already.
    let onto = Branch::new(&landing.onto).map_err(fail)?;
    let branch = Branch::new(&landing.branch).map_err(fail)?;
    let trunk = repo.op(&RepoOp::OriginHead).map_err(fail)?;
    let trunk = String::from_utf8_lossy(&trunk.stdout).trim().to_owned();
    if let Some(name) = trunk.strip_prefix("origin/") {
        if name.eq_ignore_ascii_case(&landing.onto) {
            return Err(Box::new(refused(format!(
                "`{}` is this repository's default branch here (`{trunk}`): a landing goes onto a \
                 staging branch",
                landing.onto
            ))));
        }
    }
    // A symbolic staging branch moves whatever it names: `refs/heads/staging` made a symref to
    // `refs/heads/main` would land on main. Refused before anything is read through it.
    let onto_ref = onto.full_ref();
    if repo
        .op(&RepoOp::IsSymbolic(onto.clone()))
        .map_err(fail)?
        .status
        .success()
    {
        return Err(Box::new(refused(format!(
            "{onto_ref} is a symbolic ref here, so moving it would move the branch it names: a \
             landing moves a plain branch, nothing else"
        ))));
    }
    let pre = repo
        .commit(Rev::Branch(onto))
        .map_err(fail)?
        .ok_or_else(|| refused(format!("there is no branch {} here", landing.onto)))?;
    let tip = repo.commit(Rev::Branch(branch)).map_err(fail)?;
    if tip.as_deref() != Some(landing.head.as_str()) {
        return Err(Box::new(LandResult {
            verdict: Verdict::Stall,
            queue_exit: Some(6),
            pre: Some(pre),
            graft: None,
            post: None,
            moved: false,
            detail: one_line(&format!(
                "stall: {}'s head moved after admission (jkb admitted {}; the branch is at {}), so \
                 nothing was exported — review this head and land it again",
                landing.branch,
                landing.head,
                tip.as_deref().unwrap_or("nothing")
            )),
            check_run: None,
        }));
    }
    let haves = haves(cfg, &repo, landing).map_err(fail)?;
    Ok(Prepared { repo, pre, haves })
}

/// The land clone's refs, read as trusted files, filtered to the commits the real repository has: what
/// the export leaves out.
fn haves(cfg: &Config, repo: &Repo<'_>, landing: &Landing) -> Result<Vec<String>> {
    let path = cfg
        .area_root
        .join(&landing.repo)
        .join("objects.git/packed-refs");
    let Ok(t) = Trusted::check(&path, &cfg.policy) else {
        return Ok(Vec::new());
    };
    let text = t.read_to_string().unwrap_or_default();
    let mut oids: Vec<String> = text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with('^'))
        .filter_map(|l| l.split(' ').next())
        .filter(|o| (o.len() == 40 || o.len() == 64) && o.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
        .collect();
    oids.sort();
    oids.dedup();
    if oids.is_empty() {
        return Ok(oids);
    }
    let (r, mut w) = std::io::pipe()?;
    w.write_all(format!("{}\n", oids.join("\n")).as_bytes())?;
    drop(w);
    let o = repo.op_in(At::Repo, &RepoOp::ObjectTypes, Stdio::from(r))?;
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| l.strip_suffix(" commit"))
        .map(str::to_owned)
        .collect())
}

/// A running gate: its stdin, its merged output, and how to wait for it.
struct GateProc {
    stdin: Box<dyn Write + Send>,
    output: std::io::PipeReader,
    child: Option<Child>,
    #[cfg(feature = "testing")]
    thread: Option<std::thread::JoinHandle<()>>,
}

fn start_gate(cfg: &Config) -> Result<GateProc> {
    match &cfg.gate {
        GateLauncher::Sudo => {
            let (reader, writer) = std::io::pipe()?;
            let mut c = jail::gate_command();
            c.stdin(Stdio::piped())
                .stdout(writer.try_clone()?)
                .stderr(writer);
            let mut child = c.spawn().context("starting the land gate through sudo")?;
            drop(c);
            let stdin = child.stdin.take().context("the gate's stdin")?;
            Ok(GateProc {
                stdin: Box::new(stdin),
                output: reader,
                child: Some(child),
                #[cfg(feature = "testing")]
                thread: None,
            })
        }
        #[cfg(feature = "testing")]
        GateLauncher::InProcess(gcfg) => {
            let (in_r, in_w) = std::io::pipe()?;
            let (out_r, mut out_w) = std::io::pipe()?;
            let gcfg = std::sync::Arc::clone(gcfg);
            let thread = std::thread::spawn(move || {
                if let Err(e) = gate::run(&gcfg, in_r, &mut out_w) {
                    let _ = writeln!(out_w, "land-gate: failed: {e:#}");
                }
            });
            Ok(GateProc {
                stdin: Box::new(in_w),
                output: out_r,
                child: None,
                thread: Some(thread),
            })
        }
    }
}

/// Why one raise did not raise the firewall.
struct RaiseFailed {
    /// Its last line, or why it did not run, or that it was killed.
    why: String,
    /// It was killed at its timeout and something of it still holds its output pipe: its root script
    /// may still be running ([`InFlight`] holds it).
    orphaned: bool,
}

impl RaiseFailed {
    fn ended(why: String) -> Self {
        Self {
            why,
            orphaned: false,
        }
    }
}

/// The raise killed at its timeout whose root script may still be running. Killing `sudo` does not
/// end the script — `sudo` cannot relay a SIGKILL — and the script holds the container's raise lock;
/// its `iptables -F OUTPUT` would open the chain under a gate started meanwhile, and its own failure
/// would deny egress while the runner thinks it is up. So NO raise and NO gate starts while one is
/// held: [`raise_firewall`] refuses the landing (125) and [`heal`] waits. The raise is over only at
/// its output pipe's end, which comes when every process of it has exited (each holds the write end).
/// In [`Config`], so every sweep and poll of the runner sees the same one.
#[derive(Debug, Default)]
pub struct InFlight(std::sync::Mutex<Option<mpsc::Receiver<String>>>);

impl InFlight {
    /// Whether a killed raise's processes may still be running: its pipe is not at its end. Each line
    /// it printed meanwhile is handed to `line`; at the end, the raise is forgotten.
    fn running(&self, line: &mut dyn FnMut(&str)) -> bool {
        let Ok(mut held) = self.0.lock() else {
            // A poisoned lock is a panic mid-raise: assume the worst.
            return true;
        };
        let Some(rx) = held.as_ref() else {
            return false;
        };
        loop {
            match rx.try_recv() {
                Ok(l) => line(&l),
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    *held = None;
                    return false;
                }
            }
        }
    }

    /// Whether a killed raise's processes may still be running, for a test to read.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running(&mut |_| {})
    }

    fn hold(&self, rx: mpsc::Receiver<String>) {
        if let Ok(mut held) = self.0.lock() {
            *held = Some(rx);
        }
    }
}

/// One raise of the firewall, each line it prints handed to `line`. Never called while
/// [`InFlight`] holds a raise.
fn raise_once(cfg: &Config, line: &mut dyn FnMut(&str)) -> Result<(), RaiseFailed> {
    // The program: `jail::firewall_command` in the image.
    let mut c = match &cfg.raise {
        Raise::Sudo => jail::firewall_command(),
        #[cfg(feature = "testing")]
        Raise::Program(argv) => jail::test_command(argv),
        #[cfg(feature = "testing")]
        Raise::Fake(f) => {
            return f().map_err(|e| {
                line(&e);
                RaiseFailed::ended(e)
            })
        }
    };
    let started = (|| -> std::io::Result<(Child, std::io::PipeReader)> {
        let (reader, writer) = std::io::pipe()?;
        c.stdout(writer.try_clone()?).stderr(writer);
        let child = c.spawn()?;
        Ok((child, reader))
    })();
    // The command holds the pipe's write end: dropped, so the reader sees the end of it.
    drop(c);
    let (mut child, reader) =
        started.map_err(|e| RaiseFailed::ended(format!("the raise did not start: {e}")))?;
    let (tx, rx) = mpsc::channel::<String>();
    // Ends at the pipe's end, when every process of the raise has exited; never joined.
    std::thread::spawn(move || {
        use std::io::BufRead as _;
        for l in std::io::BufReader::new(reader).lines() {
            let Ok(l) = l else { break };
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + cfg.raise_timing.timeout;
    let mut last = String::new();
    let mut take = |l: String, last: &mut String| {
        line(&l);
        if !l.trim().is_empty() {
            *last = l;
        }
    };
    // Over only at the pipe's end: an exited `sudo` whose script lingers is still running.
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(l) => take(l, &mut last),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= deadline {
            // SIGKILL ends `sudo` only; what it started runs on, holding the pipe, until it exits.
            let _ = child.kill();
            let _ = child.wait();
            while let Ok(l) = rx.try_recv() {
                take(l, &mut last);
            }
            let tail = if last.is_empty() {
                String::new()
            } else {
                format!(" (its last line: {last})")
            };
            let orphaned = !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
            if orphaned {
                cfg.in_flight.hold(rx);
            }
            return Err(RaiseFailed {
                why: format!(
                    "the raise was killed after {:?}{tail}",
                    cfg.raise_timing.timeout
                ),
                orphaned,
            });
        }
    }
    // Every process holding the pipe has ended; `sudo` itself is reaped, bounded by the deadline.
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                break child.wait();
            }
            Err(e) => break Err(e),
        }
    };
    match status {
        Ok(st) if st.success() => Ok(()),
        Ok(st) => Err(RaiseFailed::ended(if last.is_empty() {
            format!("the raise exited {st}")
        } else {
            last
        })),
        Err(e) => Err(RaiseFailed::ended(format!("waiting for the raise: {e}"))),
    }
}

/// What a landing refused because a killed raise may still be running says.
const STILL_RUNNING: &str = "an earlier firewall raise was killed at its timeout and its root \
     script may still be running, so no raise and no gate starts until it has ended; egress stays \
     marked DENIED and the runner raises again once it ends";

/// Re-raise the container's egress firewall before a gate: up to [`RAISE_ATTEMPTS`] tries, each
/// line the script prints sent to the landing as `firewall: <line>`. When every try failed, the
/// landing is refused (125, nothing ran) naming the network, and `egress` is marked down for
/// [`poll`] to heal — the script's failure path denies egress for the whole container. While a killed
/// raise may still be running ([`InFlight`]), nothing is tried and the landing is refused, and a try
/// killed at its timeout ends the tries.
fn raise_firewall(
    cfg: &Config,
    egress: &mut Egress,
    s: &mut Sink<'_>,
) -> Result<(), Box<LandResult>> {
    let mut last = String::new();
    for attempt in 0..RAISE_ATTEMPTS {
        if cfg
            .in_flight
            .running(&mut |l| s.push(format!("firewall: {l}\n").as_bytes()))
        {
            egress.down_since.get_or_insert_with(Instant::now);
            return Err(Box::new(refused(if last.is_empty() {
                format!("{STILL_RUNNING}.")
            } else {
                format!("the firewall raise failed ({last}), and {STILL_RUNNING}.")
            })));
        }
        if attempt > 0 {
            std::thread::sleep(cfg.raise_timing.pauses[attempt - 1]);
        }
        match raise_once(cfg, &mut |l| s.push(format!("firewall: {l}\n").as_bytes())) {
            Ok(()) => {
                egress.down_since = None;
                return Ok(());
            }
            Err(e) => {
                s.say(&format!(
                    "the firewall raise failed (attempt {} of {RAISE_ATTEMPTS}): {}{}",
                    attempt + 1,
                    e.why,
                    if e.orphaned {
                        "; what it started still holds its output, so it may still be running"
                    } else {
                        ""
                    }
                ));
                egress.down_since = Some(Instant::now());
                // An orphaned raise is now in `in_flight`: the next turn of the loop refuses.
                last = e.why;
            }
        }
    }
    egress.down_since = Some(Instant::now());
    let still = if cfg.in_flight.is_running() {
        format!("; {STILL_RUNNING}")
    } else {
        String::new()
    };
    Err(Box::new(refused(format!(
        "the container's egress firewall could not be re-raised ({RAISE_ATTEMPTS} attempts): {last}. \
         A failed raise leaves egress DENIED for the whole container; the runner retries the raise \
         before each poll until one succeeds (a one-shot run, once before it exits){still}"
    ))))
}

/// While a raise of this runner's left egress down, one more raise — at most once per
/// [`RaiseTiming::heal_every`], and never while a killed raise may still be running — each attempt
/// logged.
fn heal(cfg: &Config, egress: &mut Egress, log: &mut dyn Write) {
    let Some(since) = egress.down_since else {
        return;
    };
    if cfg
        .in_flight
        .running(&mut |l| stamped(log, &format!("firewall: {l}")))
    {
        stamped(
            log,
            "egress is denied, and a firewall raise killed at its timeout may still be running: \
             waiting for it to end before raising again",
        );
        return;
    }
    if since.elapsed() < cfg.raise_timing.heal_every {
        return;
    }
    stamped(
        log,
        "egress is denied after a failed firewall raise; raising it again",
    );
    match raise_once(cfg, &mut |l| stamped(log, &format!("firewall: {l}"))) {
        Ok(()) => {
            egress.down_since = None;
            stamped(log, "the firewall is raised: egress is restored");
        }
        Err(e) => {
            egress.down_since = Some(Instant::now());
            stamped(
                log,
                &format!(
                    "the firewall raise failed again: {}{}",
                    e.why,
                    if e.orphaned {
                        "; it may still be running, and nothing is raised until it ends"
                    } else {
                        ""
                    }
                ),
            );
        }
    }
}

/// Run landing `view`, claimed by this runner, to its finish.
fn run_job(
    daemon: &dyn Daemon,
    cfg: &Config,
    view: &Claimed,
    egress: &mut Egress,
    log: &mut dyn Write,
) {
    let id = view.id.clone();
    let mut s = Sink {
        daemon,
        id: id.clone(),
        runner: cfg.runner(),
        tail: VecDeque::new(),
        total: 0,
        pending: Vec::new(),
        last: Instant::now(),
        log_path: None,
    };
    let result = match &view.land {
        None => refused("the row carries no landing"),
        Some(landing) => land_one(daemon, cfg, view, landing, egress, &mut s, log),
    };
    // The runner's own word, last: what the gate printed is the candidate's to write, this is not.
    if result.verdict == Verdict::Refused {
        s.say(&format!("refused, nothing ran: {}", result.detail));
    } else {
        s.say(&format!("{}: {}", result.verdict.as_str(), result.detail));
    }
    let _ = writeln!(log, "{id}: {} ({})", result.verdict.as_str(), result.detail);
    if let Err(e) = s.finish(&result) {
        let _ = writeln!(log, "{id}: the finish was not recorded: {}", e.message);
    }
}

fn land_one(
    daemon: &dyn Daemon,
    cfg: &Config,
    view: &Claimed,
    landing: &Landing,
    egress: &mut Egress,
    s: &mut Sink<'_>,
    log: &mut dyn Write,
) -> LandResult {
    // The repository's land lease, as `jkb task land` takes it: an operator's landing in the same
    // repository and this one never interleave.
    let lease = match daemon.land_lease(&landing.repo) {
        Ok(l) => l,
        Err(e) => return refused(e),
    };
    let _ = writeln!(
        log,
        "{}: landing {} on {} at {}",
        view.id, landing.branch, landing.onto, landing.head
    );
    // THE ROW'S TIME starts here: the daemon ends a row `timeout + RUN_GRACE_MS` after it began, so
    // what the runner spends before the gate (preflight, the firewall raise: up to three tries of
    // RAISE_TIMEOUT and their pauses) comes out of the gate's timeout rather than past it.
    let began = Instant::now();
    let allowed = Duration::from_millis(u64::try_from(view.timeout_ms).unwrap_or(0));
    let p = match preflight(cfg, landing) {
        Ok(p) => p,
        Err(r) => return *r,
    };
    // Before the export and the gate, so a failed raise is a refusal with nothing run and no
    // candidate blamed. No gate of this runner is alive during it: landings run one at a time. A
    // recorded landing fetches nothing and its gate jail has no network, so it raises nothing.
    if landing.gate() != jkb_types::Gate::Recorded {
        if let Err(r) = raise_firewall(cfg, egress, s) {
            return *r;
        }
    }
    let Some(timeout) = gate_time(allowed, began.elapsed()) else {
        return refused(format!(
            "the landing's {}s were spent before its gate started (the firewall raise took {}s), so \
             nothing ran: land it again",
            allowed.as_secs(),
            began.elapsed().as_secs()
        ));
    };
    let out = match gate_and_read(cfg, view, landing, &p, timeout, s) {
        Ok(o) => o,
        Err(r) => return *r,
    };
    s.log_path = Some(out.log.clone());
    let result = if out.verdict == Verdict::Landed {
        move_in(cfg, &p, landing, &view.id, &out, s)
    } else {
        LandResult {
            verdict: out.verdict,
            queue_exit: out.queue_exit,
            pre: Some(out.pre.clone()),
            graft: out.graft.clone(),
            post: None,
            moved: false,
            detail: one_line(&out.detail),
            check_run: out.check_run,
        }
    };
    drop(lease);
    result
}

/// Export the reviewed head, start the gate on it, stream what it prints, and read its result.
#[allow(clippy::too_many_lines)]
fn gate_and_read(
    cfg: &Config,
    view: &Claimed,
    landing: &Landing,
    p: &Prepared<'_>,
    timeout: Duration,
    s: &mut Sink<'_>,
) -> Result<gate::Outcome, Box<LandResult>> {
    let fail = |e: anyhow::Error| refused(format!("{e:#}"));
    let header = gate::Header {
        id: view.id.clone(),
        repo: landing.repo.clone(),
        branch: landing.branch.clone(),
        onto: landing.onto.clone(),
        head: landing.head.clone(),
        pre: p.pre.clone(),
        script_blake3: landing.script_blake3.clone(),
        gate: landing.gate(),
        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        profile: landing.profile.clone(),
        command: landing.gate_command.clone(),
        check_run: landing.check_run.clone(),
    };
    // The export, inside the REPO jail: the head and the base, less what the land clone has.
    let mut revs = format!("{}\n{}\n", landing.head, p.pre);
    for h in &p.haves {
        revs.push('^');
        revs.push_str(h);
        revs.push('\n');
    }
    let mut sp = git::repo_git(
        &cfg.launcher,
        &p.repo.fd,
        None,
        At::Repo,
        &RepoOp::PackObjects,
    )
    .map_err(fail)?;
    let mut export = sp
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| refused(format!("the export did not start: {e}")))?;
    // The repository's descriptor is closed here before anything else starts: the gate never
    // inherits it.
    drop(sp);
    let mut export_in = export
        .stdin
        .take()
        .ok_or_else(|| refused("the export's stdin"))?;
    let mut pack = export
        .stdout
        .take()
        .ok_or_else(|| refused("the export's stdout"))?;
    std::thread::spawn(move || export_in.write_all(revs.as_bytes()));
    let mut g = start_gate(cfg).map_err(fail)?;
    let mut stdin = std::mem::replace(&mut g.stdin, Box::new(std::io::sink()));
    let header_line = serde_json::to_string(&header).map_err(|e| fail(e.into()))?;
    let feeder = std::thread::spawn(move || -> std::io::Result<()> {
        stdin.write_all(header_line.as_bytes())?;
        stdin.write_all(b"\n")?;
        std::io::copy(&mut pack, &mut stdin)?;
        Ok(())
    });
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let mut output = g.output;
    let reader = std::thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match output.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let deadline = Instant::now() + timeout + GATE_GRACE;
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(bytes) => s.push(&bytes),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= deadline {
            // SIGKILL ends `sudo` only: it cannot relay it, so the gate (uid `jkb-land`) and its jail
            // run on until they end by themselves. The loop stops reading here; the gate's own
            // timeout (the header's `timeout_ms`, the same as this one's) stops its queue, and
            // `--die-with-parent` takes the jail with the gate when it ends.
            if let Some(c) = g.child.as_mut() {
                let _ = c.kill();
            }
            break;
        }
    }
    let _ = reader.join();
    while let Ok(bytes) = rx.try_recv() {
        s.push(&bytes);
    }
    let _ = feeder.join();
    let exported = export.wait().is_ok_and(|st| st.success());
    let gate_ok = match g.child.as_mut() {
        Some(c) => c.wait().is_ok_and(|st| st.success()),
        None => true,
    };
    #[cfg(feature = "testing")]
    if let Some(t) = g.thread.take() {
        let _ = t.join();
    }
    let out_path = cfg
        .area_root
        .join(&landing.repo)
        .join("out")
        .join(format!("{}.json", view.id));
    let out: Option<gate::Outcome> = Trusted::check(&out_path, &cfg.policy)
        .ok()
        .and_then(|t| t.read_to_string().ok())
        .and_then(|text| serde_json::from_str(&text).ok());
    let Some(out) = out.filter(|o| o.id == view.id && o.repo == landing.repo) else {
        return Err(Box::new(LandResult::bare(
            Verdict::Error,
            None,
            one_line(&format!(
                "the land gate left no result for {}{}{}",
                view.id,
                if gate_ok {
                    ""
                } else {
                    " (it failed: its output above says why)"
                },
                if exported {
                    ""
                } else {
                    "; the export from the repository failed"
                }
            )),
        )));
    };
    if out.head != landing.head || out.onto != landing.onto || out.branch != landing.branch {
        return Err(Box::new(LandResult::bare(
            Verdict::Error,
            None,
            "the land gate's result names another landing",
        )));
    }
    Ok(out)
}

/// The holder of `refs/heads/<onto>` in `git worktree list --porcelain` output: its path.
#[must_use]
pub fn holder_of(porcelain: &str, onto: &str) -> Option<PathBuf> {
    let want = format!("branch refs/heads/{onto}");
    porcelain.split("\n\n").find_map(|block| {
        let mut lines = block.lines();
        let path = lines.next()?.strip_prefix("worktree ")?;
        block
            .lines()
            .any(|l| l == want)
            .then(|| PathBuf::from(path))
    })
}

/// Move the gate's verified result into the real repository, inside the REPO jail.
#[allow(clippy::too_many_lines)]
fn move_in(
    cfg: &Config,
    p: &Prepared<'_>,
    landing: &Landing,
    id: &str,
    out: &gate::Outcome,
    s: &mut Sink<'_>,
) -> LandResult {
    let pre = p.pre.clone();
    let mut r = LandResult {
        verdict: Verdict::Landed,
        queue_exit: out.queue_exit,
        pre: Some(pre.clone()),
        graft: out.graft.clone(),
        post: out.post.clone(),
        moved: false,
        detail: one_line(&out.detail),
        check_run: out.check_run,
    };
    let Some(post) = out.post.clone() else {
        return LandResult::bare(
            Verdict::Error,
            out.queue_exit,
            "the gate landed and named no commit",
        );
    };
    if out.pre != pre {
        return LandResult::bare(
            Verdict::Error,
            out.queue_exit,
            one_line(&format!("the gate grafted onto {}, not {pre}", out.pre)),
        );
    }
    let stop = |verdict: Verdict, exit: i64, why: String| LandResult {
        verdict,
        queue_exit: Some(exit),
        pre: Some(pre.clone()),
        graft: out.graft.clone(),
        post: Some(post.clone()),
        moved: false,
        detail: one_line(&why),
        check_run: out.check_run,
    };
    if post == pre {
        s.say("the graft adds no content: the staging branch already holds it");
        return r;
    }
    let (Ok(pre_oid), Ok(post_oid), Ok(onto)) =
        (Oid::new(&pre), Oid::new(&post), Branch::new(&landing.onto))
    else {
        return stop(
            Verdict::Error,
            3,
            format!("{pre}, {post} or {} is not one git accepts", landing.onto),
        );
    };
    // The pack is data: every object named by its own hash.
    let pack_path = cfg
        .area_root
        .join(&landing.repo)
        .join("out")
        .join(format!("{id}.pack"));
    let pack = match Trusted::check(&pack_path, &cfg.policy).map(|t| t.open_read()) {
        Ok(Ok(f)) => f,
        Ok(Err(e)) => return stop(Verdict::Error, 3, format!("the move-in pack: {e}")),
        Err(e) => return stop(Verdict::Error, 3, format!("the move-in pack: {e}")),
    };
    let repo = &p.repo;
    match repo.op_in(At::Repo, &RepoOp::IndexPack, Stdio::from(pack)) {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            return stop(
                Verdict::Error,
                3,
                format!(
                    "the gated commit could not be copied into the repository: {}",
                    String::from_utf8_lossy(&o.stderr)
                        .lines()
                        .next()
                        .unwrap_or("")
                ),
            )
        }
        Err(e) => return stop(Verdict::Error, 3, format!("{e:#}")),
    }
    let ancestor = repo
        .op(&RepoOp::IsAncestor(pre_oid.clone(), post_oid.clone()))
        .is_ok_and(|o| o.status.success());
    if repo
        .commit(Rev::Oid(post_oid.clone()))
        .ok()
        .flatten()
        .as_deref()
        != Some(post.as_str())
        || !ancestor
    {
        return stop(
            Verdict::Error,
            3,
            format!("{post} is not a descendant of {pre} here: nothing moved"),
        );
    }
    let onto_ref = onto.full_ref();
    let moved_since = |repo: &Repo<'_>| -> Option<String> {
        repo.commit(Rev::Branch(onto.clone()))
            .ok()
            .flatten()
            .filter(|now| *now != pre)
    };
    if let Some(now) = moved_since(repo) {
        return stop(
            Verdict::Requeue,
            7,
            format!(
                "requeue: {} moved during the gate (to {now}), so nothing moved; the gated commit {post} \
                 is in the repository — file the landing again",
                landing.onto
            ),
        );
    }
    let list = match repo.op(&RepoOp::WorktreeList) {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        _ => {
            return stop(
                Verdict::Error,
                3,
                "git could not list the worktrees".to_owned(),
            )
        }
    };
    match holder_of(&list, &landing.onto) {
        None => {
            match repo.op(&RepoOp::MoveBranch {
                landing: id.to_owned(),
                branch: onto.clone(),
                to: post_oid.clone(),
                from: pre_oid.clone(),
            }) {
                Ok(o) if o.status.success() => {}
                _ => {
                    return match moved_since(repo) {
                        Some(now) => stop(
                            Verdict::Requeue,
                            7,
                            format!(
                                "requeue: {} moved to {now} as it was being moved; nothing moved — file \
                                 the landing again",
                                landing.onto
                            ),
                        ),
                        None => stop(
                            Verdict::Error,
                            3,
                            format!("the compare-and-swap of {} failed", landing.onto),
                        ),
                    }
                }
            }
            s.say(&format!(
                "{} moved to {post} (compare-and-swap)",
                landing.onto
            ));
        }
        Some(path) => {
            // The main checkout holds it: git runs at the repository's root. Anywhere else it is a
            // linked worktree, opened only when the repository registers it.
            let (wt, at) = if path == repo.fd.path() {
                (None, At::Repo)
            } else {
                match repo.fd.worktree(&path) {
                    Ok(f) => (Some(f), At::Worktree),
                    Err(e) => {
                        let why = format!(
                            "the worktree {} holding {} could not be opened ({e:#}); {post} is in the \
                             repository: fast-forward it by hand",
                            path.display(),
                            landing.onto
                        );
                        return stop(Verdict::Stall, 4, why);
                    }
                }
            };
            let with = Repo {
                cfg,
                fd: match repo.fd.reopen() {
                    Ok(f) => f,
                    Err(e) => return stop(Verdict::Error, 3, format!("{e:#}")),
                },
                worktree: wt,
            };
            let dirty = with
                .op_in(at, &RepoOp::Status, Stdio::null())
                .map_or(true, |o| !o.status.success() || !o.stdout.is_empty());
            if dirty {
                return stop(
                    Verdict::Stall,
                    4,
                    format!(
                        "stall: the worktree {} holding {} has tracked changes, so nothing moved; the \
                         gated commit {post} is in the repository — fast-forward it there once it is \
                         clean (`git merge --ff-only {post}`)",
                        path.display(),
                        landing.onto
                    ),
                );
            }
            // The fast-forward moves the branch HEAD names, so HEAD must name exactly the staging
            // branch, and that branch must be no symref (preflight refused one).
            let names = with
                .op_in(at, &RepoOp::HeadName, Stdio::null())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .unwrap_or_default();
            let plain = !with
                .op_in(at, &RepoOp::IsSymbolic(onto.clone()), Stdio::null())
                .is_ok_and(|o| o.status.success());
            if names != onto_ref || !plain {
                return stop(
                    Verdict::Stall,
                    4,
                    format!(
                        "stall: the worktree {} does not hold {onto_ref} as a plain branch (its HEAD \
                         names [{names}]), so nothing moved; {post} is in the repository",
                        path.display()
                    ),
                );
            }
            let head = with
                .op_in(at, &RepoOp::Commit(Rev::Head), Stdio::null())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .unwrap_or_default();
            if head != pre {
                return stop(
                    Verdict::Requeue,
                    7,
                    format!(
                        "requeue: the worktree holding {} is at {head}, not {pre}; nothing moved",
                        landing.onto
                    ),
                );
            }
            let ff = RepoOp::FastForward {
                landing: id.to_owned(),
                branch: onto.clone(),
                to: post_oid.clone(),
            };
            match with.op_in(at, &ff, Stdio::null()) {
                Ok(o) if o.status.success() => {}
                Ok(o) => {
                    return stop(
                        Verdict::Stall,
                        4,
                        format!(
                            "stall: the fast-forward of {} in {} was refused, so nothing moved: {}",
                            landing.onto,
                            path.display(),
                            String::from_utf8_lossy(&o.stderr)
                                .lines()
                                .next()
                                .unwrap_or("")
                        ),
                    )
                }
                Err(e) => return stop(Verdict::Stall, 4, format!("{e:#}")),
            }
            s.say(&format!(
                "{} fast-forwarded to {post} in {}",
                landing.onto,
                path.display()
            ));
        }
    }
    r.moved = true;
    r
}

/// One sweep: the due landings, each claimed and run in turn, the runner checked in with the daemon
/// while they run ([`checked_in`], every [`Config::check_in_every`]). `starting` first ends what an
/// earlier runner of this container left running. Returns how many ran. A sweep on its own, with no loop
/// state: a failed raise in it is not healed ([`poll`] is the loop's, [`run_once`] the one-shot's).
///
/// # Errors
/// A refusal of `exec.land.due` other than a lost claim.
pub fn sweep(
    daemon: &(dyn Daemon + Sync),
    cfg: &Config,
    starting: bool,
    log: &mut dyn Write,
) -> Result<usize, DaemonError> {
    sweep_in(daemon, cfg, starting, &mut Egress::default(), log)
}

/// One iteration of the runner's loop: when a raise of its own left egress down, [`heal`] it first
/// (rate-limited), then [`sweep`], with `egress` carried from one iteration to the next.
///
/// # Errors
/// As [`sweep`].
pub fn poll(
    daemon: &(dyn Daemon + Sync),
    cfg: &Config,
    egress: &mut Egress,
    starting: bool,
    log: &mut dyn Write,
) -> Result<usize, DaemonError> {
    heal(cfg, egress, log);
    sweep_in(daemon, cfg, starting, egress, log)
}

/// `--once`: one [`sweep`], then — when a raise of its own left egress down — one more raise through
/// [`heal`] before returning, as nothing else in this run would retry it. The rate limit holds: the
/// raise waits out what is left of [`RaiseTiming::heal_every`] since the failed one, and none starts
/// while a killed raise may still be running ([`InFlight`]). Egress still down at the end is said.
/// The heal runs whatever the sweep returned.
///
/// # Errors
/// As [`sweep`].
pub fn run_once(
    daemon: &(dyn Daemon + Sync),
    cfg: &Config,
    starting: bool,
    log: &mut dyn Write,
) -> Result<usize, DaemonError> {
    let mut egress = Egress::default();
    let ran = sweep_in(daemon, cfg, starting, &mut egress, log);
    heal_before_exit(cfg, &mut egress, log);
    ran
}

/// [`run_once`]'s last step: the one heal a one-shot run gets, after waiting out its interval, and
/// what is left down said.
fn heal_before_exit(cfg: &Config, egress: &mut Egress, log: &mut dyn Write) {
    let Some(since) = egress.down_since else {
        return;
    };
    // While a killed raise may still run, `heal` says so and raises nothing: no point in waiting.
    if !cfg
        .in_flight
        .running(&mut |l| stamped(log, &format!("firewall: {l}")))
    {
        let left = cfg.raise_timing.heal_every.saturating_sub(since.elapsed());
        if !left.is_zero() {
            stamped(
                log,
                &format!(
                    "egress is denied after a failed firewall raise; raising it again in {left:.0?}, \
                     before this one-shot run exits"
                ),
            );
            // After it, `heal` finds its interval passed.
            std::thread::sleep(left);
        }
    }
    heal(cfg, egress, log);
    if egress.is_down() {
        stamped(log, LEFT_DOWN);
    }
}

/// What a one-shot run that exits with egress still down says.
pub const LEFT_DOWN: &str = "egress is left DENIED for the whole container: the firewall could \
     not be re-raised before this one-shot run exits, and nothing in this run retries it. A later \
     landing raises it again before its gate, or raise it now with \
     `sudo -n /usr/local/bin/init-firewall.sh`";

fn sweep_in(
    daemon: &(dyn Daemon + Sync),
    cfg: &Config,
    starting: bool,
    egress: &mut Egress,
    log: &mut dyn Write,
) -> Result<usize, DaemonError> {
    let ids = daemon.land_due(&cfg.boot, MAX_DUE, starting)?;
    if ids.is_empty() {
        return Ok(0);
    }
    // Checked in with the daemon while the landings run, their finishes included: a gate can run far
    // past `RUNNER_LIVE_MS`, and once a landing is no longer `running` only a check-in keeps the
    // runner alive, so without these the poll made before the claim is the latest until the loop's
    // next, and every `staging.land` meanwhile is refused saying no runner has checked in.
    checked_in(daemon, &cfg.boot, cfg.check_in_every, || {
        let mut ran = 0;
        for id in ids {
            let view = match daemon.land_claim(&id, &cfg.boot) {
                Ok(view) => view,
                // Declined, expired or claimed elsewhere since the read: not this runner's.
                Err(e) if matches!(e.kind, ErrorKind::Stale | ErrorKind::NotFound) => continue,
                Err(e) => return Err(e),
            };
            run_job(daemon, cfg, &view, egress, log);
            ran += 1;
        }
        Ok(ran)
    })
}

fn stamped(log: &mut dyn Write, line: &str) {
    let _ = writeln!(log, "jkb exec land-runner: {line}");
}

/// A gate-shaped jail with nothing bound back: what the start probes and `--jail-check` run in.
/// Whether probe `what` succeeds inside a gate-shaped jail; `Err(why)` when the jail did not start.
fn in_probe(launcher: &Launcher, what: &Probe) -> Result<bool, String> {
    let spec = jail::probe(what);
    let mut sp = spec.command(launcher).map_err(|e| e.to_string())?;
    let out = sp
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("the jail did not start: {e}"))?;
    drop(sp);
    Ok(out.status.success())
}

/// Why landings cannot run here at all, checked when the runner starts: the jail does not start, or a
/// nested user namespace (Chromium's sandbox, in the gate's Electron smoke) cannot be made in it.
fn start_check(launcher: &Launcher) -> Option<String> {
    match in_probe(launcher, &Probe::Starts) {
        Ok(true) => {}
        Ok(false) => {
            return Some(
                "the landing jail does not start here (bwrap): the queue runs only inside its \
                 jail, never without one"
                    .to_owned(),
            )
        }
        Err(e) => return Some(format!("{e}. The queue runs only inside its jail")),
    }
    match in_probe(launcher, &Probe::UserNamespace) {
        Ok(true) => None,
        _ => Some(
            "a nested user namespace cannot be made inside the landing jail, so the gate's \
             Electron smoke could not run its renderer sandbox: every landing is refused until it \
             can (`jkb exec land-runner --jail-check userns`)"
                .to_owned(),
        ),
    }
}

/// What [`run`] does once it holds the runner's lock and has made its [`Config`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Run landings until a re-pin replaces the binary, after one [`Rehearsal`] whose result is
    /// logged: a runner starts at every container start and after every re-pin, so the rehearsal
    /// runs then. The runner is checked in with the daemon throughout the rehearsal and each sweep's
    /// landings ([`checked_in`]).
    Loop,
    /// One sweep, then exit (`--once`).
    Once,
    /// One [`Rehearsal`], then exit (`--rehearse`): its failure is the run's.
    Rehearse,
}

/// The binary's rehearsal of the whole landing path: a throwaway repository, a knowledge base of its
/// own and one reviewed commit, landed through THIS runner's [`Config`] — its jail, its gate, its
/// firewall raise and its [`InFlight`] — and `egress`, the loop's own. Handed in by the binary, which
/// alone can make a repository and a daemon; the runner only calls it, holding its lock, so no
/// landing of the real daemon's runs beside it. `Err` names the stage that failed.
pub type Rehearsal<'a> = &'a dyn Fn(&Config, &mut Egress, &mut dyn Write) -> Result<()>;

/// What [`run`] does when another runner holds its lock (`lock`): a looping or `--once` runner says
/// so and exits cleanly, as the one running already does the work; `--rehearse` fails naming the
/// lock, since it rehearsed nothing and a clean exit would read as a pass.
///
/// # Errors
/// With [`Mode::Rehearse`], always.
pub fn lock_held(mode: Mode, lock: &Path, err: &mut dyn Write) -> Result<()> {
    if mode == Mode::Rehearse {
        anyhow::bail!(
            "nothing was rehearsed: another land runner holds {}, and the rehearsal runs only under \
             that lock; stop the running runner, or read its own start-up rehearsal's result in its log",
            lock.display()
        );
    }
    stamped(
        err,
        &format!("another land runner holds {}; exiting", lock.display()),
    );
    Ok(())
}

/// Run `work` while checking in with `daemon` as the runner of `boot`, at once and then every `every`
/// until it returns: an `exec.land.due` that claims nothing it returns and recovers nothing
/// (`starting` false), so the daemon's `land_runner_polls` keeps this runner alive and a landing
/// admitted meanwhile waits, pending, for the loop's next poll. A refused check-in is the loop's to
/// report; this one says nothing. It covers the start-up rehearsal and every sweep's landings, so a
/// landing that finishes leaves a check-in at most `every` old behind it.
pub fn checked_in<R>(
    daemon: &(dyn Daemon + Sync),
    boot: &str,
    every: Duration,
    work: impl FnOnce() -> R,
) -> R {
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        s.spawn(move || loop {
            let _ = daemon.land_due(boot, 1, false);
            if !matches!(
                stopped.recv_timeout(every),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                break;
            }
        });
        let done = work();
        drop(stop);
        done
    })
}

/// `jkb exec land-runner`, once the binary has set it up: run landings for container boot `boot`
/// (`host#boot`) against `daemon`, every git call in a repository through `audit`. `replaced` says the
/// pinned binary was replaced (checked between landings: the runner then exits for the new one). The
/// binary installs the admissions lookup, hardens its environment and makes the [`Image`] before
/// anything else, and reads the credential the daemon client uses itself. `rehearse` runs as
/// [`Mode`] says.
///
/// # Errors
/// The lock cannot be taken, `HOME` is not set, the daemon refused this runner, with [`Mode::Once`]
/// the sweep was refused, or with [`Mode::Rehearse`] the rehearsal failed or another runner holds the
/// lock ([`lock_held`]).
#[allow(clippy::too_many_lines)]
pub fn run(
    daemon: &(dyn Daemon + Sync),
    boot: String,
    replaced: &dyn Fn() -> bool,
    mode: Mode,
    rehearse: Rehearsal<'_>,
    image: Image,
) -> Result<()> {
    let lock_path = PathBuf::from(trust::RUNNER_LOCK);
    let mut err = std::io::stderr();
    let Some(_lock) = trust::lock_runner().with_context(|| {
        format!(
            "opening the land runner's lock {} (the image makes it, root's directory, a regular file: \
             rebuild the container from the kit if it is missing)",
            lock_path.display()
        )
    })?
    else {
        return lock_held(mode, &lock_path, &mut err);
    };
    let (area_root, _) = jail::image_roots();
    let (launcher, mut refuse_all) = match image.launcher {
        Some(b) => (b, None),
        None => (
            Launcher::missing(),
            Some(format!(
                "no bwrap at {}: the queue runs only inside its jail, never without one",
                jail::BWRAP.join(" or ")
            )),
        ),
    };
    let policy = match image.policy {
        Ok(p) => p,
        Err(e) => {
            refuse_all.get_or_insert(format!("the trust policy cannot be read: {e:#}"));
            Policy::refuse_all()
        }
    };
    if refuse_all.is_none() {
        refuse_all = Trusted::check(&area_root, &policy)
            .err()
            .map(|e| format!("the land area: {e}"))
            .or_else(|| start_check(&launcher));
    }
    let cfg = Config {
        boot,
        repos: Repos::image(),
        area_root,
        policy,
        launcher,
        gate: GateLauncher::Sudo,
        raise: Raise::Sudo,
        raise_timing: RaiseTiming::IMAGE,
        in_flight: InFlight::default(),
        refuse_all,
        check_in_every: POLL_EVERY,
    };
    if let Some(why) = &cfg.refuse_all {
        stamped(&mut err, &format!("every landing will be refused: {why}"));
    }
    match mode {
        Mode::Once => {
            let ran = run_once(daemon, &cfg, true, &mut err)
                .map_err(|e| anyhow::anyhow!("sweep refused ({:?}): {}", e.kind, e.message))?;
            stamped(&mut err, &format!("{ran} landing(s) run"));
            return Ok(());
        }
        Mode::Rehearse => {
            let mut egress = Egress::default();
            let rehearsed = rehearse(&cfg, &mut egress, &mut err);
            // As a one-shot run: nothing after this would heal a raise the rehearsal left failed.
            heal_before_exit(&cfg, &mut egress, &mut err);
            return rehearsed;
        }
        Mode::Loop => {}
    }
    stamped(
        &mut err,
        &format!(
            "running landings for {} (merge queue {})",
            cfg.boot,
            land::script_blake3()
        ),
    );
    let mut starting = true;
    let mut failing = false;
    let mut egress = Egress::default();
    // The rehearsal, before the first poll: what a real landing would hit first, found now. A failure
    // is logged, never a refusal — a real landing reports its own — and a raise it left failed is
    // healed by the loop, which carries `egress` on. Checked in with the daemon while it runs: its
    // gate can take far longer than `RUNNER_LIVE_MS`, and the daemon refuses every `staging.land`
    // while no runner has checked in for that long, saying the runner is not running.
    match checked_in(daemon, &cfg.boot, POLL_EVERY, || {
        rehearse(&cfg, &mut egress, &mut err)
    }) {
        Ok(()) => stamped(
            &mut err,
            "the rehearsal passed: a landing reaches every stage here",
        ),
        Err(e) => stamped(&mut err, &format!("the rehearsal FAILED: {e:#}")),
    }
    loop {
        match poll(daemon, &cfg, &mut egress, starting, &mut err) {
            Ok(_) => {
                starting = false;
                failing = false;
            }
            Err(e) if matches!(e.kind, ErrorKind::Unauthorized | ErrorKind::Forbidden) => {
                stamped(&mut err, &format!("refused, stopping: {}", e.message));
                anyhow::bail!("jkb exec land-runner stopped: {}", e.message);
            }
            Err(e) => {
                if !failing {
                    stamped(
                        &mut err,
                        &format!("sweep failed ({:?}): {}", e.kind, e.message),
                    );
                }
                failing = true;
            }
        }
        // Re-pinned only between landings: a landing in flight is never cut short by one.
        if replaced() {
            stamped(
                &mut err,
                "the pinned binary was replaced; exiting for the new one",
            );
            return Ok(());
        }
        std::thread::sleep(POLL_EVERY);
    }
}

/// Every path the trust base relies on in this image, checked against the real filesystem: the land
/// area, the toolchain, `/etc/passwd`, `bwrap` and each repository's land area entries that exist.
/// The first that fails [`Trusted::check`], or `None`.
fn trust_findings(policy: &Policy) -> Vec<String> {
    let (area, toolchain) = jail::image_roots();
    let mut paths = vec![
        area.clone(),
        toolchain.join("rustup"),
        toolchain.join("cargo/bin"),
        PathBuf::from("/etc/passwd"),
        PathBuf::from(jail::PINNED_JKB),
    ];
    paths.extend(
        jail::BWRAP
            .iter()
            .map(PathBuf::from)
            .filter(|p| jail::installed_bwraps().contains(p)),
    );
    paths
        .iter()
        .filter_map(|p| Trusted::check(p, policy).err().map(|e| e.to_string()))
        .collect()
}

/// `jkb exec land-runner --jail-check <what>`, what `verify.sh` measures in the running image. Prints
/// one word (or a finding):
/// - `credential`: whether a process in a gate-shaped jail can read the container credential —
///   `unreadable` (a control read succeeded, the credential and the home directory did not),
///   `readable`, `home-readable` (the home directory is visible: the jail is not the allowlist it must
///   be), or `no-jail`;
/// - `userns`: whether a nested user namespace starts inside that jail — `ok`, `no-userns`, `no-jail`;
/// - `ui`: whether the image's Electron opens a sandboxed window on an Xvfb display inside that jail —
///   `ok`, `no-display: <why>` (the step that failed, and the tail of Xvfb's stderr), `no-electron`,
///   `no-sandbox` or `no-jail`;
/// - `loopback`: whether a gate-shaped jail with NO network (a `command` land profile's gate jail)
///   can listen on and connect to `127.0.0.1` — `ok`, `no-loopback` or `no-jail`;
/// - `nonetwork`: whether that jail is kept from an allowlisted registry the shared jail reaches —
///   `ok`, `reachable` (the no-network jail connected), `no-control` (the shared jail could not
///   connect either, so the answer means nothing) or `no-jail`;
/// - `postgres`: whether the image's `PostgreSQL` makes, starts on `127.0.0.1` with no unix socket, and
///   stops a cluster inside that jail — `ok`, `no-postgres`, `failed: <step>: <why>` or `no-jail`;
/// - `trust`: every path the trust base relies on, checked — `ok`, or `untrusted: <why>` per path;
/// - `trust:<path>`: that one path — `trusted` or `untrusted: <why>`.
///
/// # Errors
/// An unknown check, or the trust policy cannot be read.
pub fn jail_check(what: &str, image: Image) -> Result<()> {
    let Image { policy, launcher } = image;
    let probe = |p: &Probe| -> Option<bool> { launcher.as_ref().and_then(|l| in_probe(l, p).ok()) };
    let word = match what {
        "userns" => match probe(&Probe::Starts) {
            Some(true) => match probe(&Probe::UserNamespace) {
                Some(true) => "ok".to_owned(),
                _ => "no-userns".to_owned(),
            },
            _ => "no-jail".to_owned(),
        },
        "ui" => match launcher
            .as_ref()
            .map(|l| jail::probe(&Probe::Ui).command(l))
        {
            Some(Ok(mut sp)) => match sp.stdin(Stdio::null()).output() {
                Ok(o) if o.status.success() => {
                    let w = String::from_utf8_lossy(&o.stdout).trim().to_owned();
                    if w.is_empty() {
                        "no-jail".to_owned()
                    } else {
                        w
                    }
                }
                _ => "no-jail".to_owned(),
            },
            _ => "no-jail".to_owned(),
        },
        "loopback" => match probe(&Probe::Starts) {
            Some(true) => match probe(&Probe::Loopback) {
                Some(true) => "ok".to_owned(),
                _ => "no-loopback".to_owned(),
            },
            _ => "no-jail".to_owned(),
        },
        "nonetwork" => match probe(&Probe::Starts) {
            Some(true) => match (probe(&Probe::NoNetwork), probe(&Probe::Reaches)) {
                (Some(false), _) => "reachable".to_owned(),
                (Some(true), Some(true)) => "ok".to_owned(),
                (Some(true), _) => "no-control".to_owned(),
                (None, _) => "no-jail".to_owned(),
            },
            _ => "no-jail".to_owned(),
        },
        "postgres" => match launcher
            .as_ref()
            .map(|l| jail::probe(&Probe::Postgres).command(l))
        {
            Some(Ok(mut sp)) => match sp.stdin(Stdio::null()).output() {
                Ok(o) if o.status.success() => {
                    let w = String::from_utf8_lossy(&o.stdout).trim().to_owned();
                    if w.is_empty() {
                        "no-jail".to_owned()
                    } else {
                        w
                    }
                }
                _ => "no-jail".to_owned(),
            },
            _ => "no-jail".to_owned(),
        },
        "trust" => {
            let policy = policy?;
            let found = trust_findings(&policy);
            if found.is_empty() {
                "ok".to_owned()
            } else {
                found
                    .iter()
                    .map(|f| format!("untrusted: {f}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
        _ if what.starts_with("trust:") => {
            let policy = policy?;
            match Trusted::check(Path::new(&what["trust:".len()..]), &policy) {
                Ok(_) => "trusted".to_owned(),
                Err(e) => format!("untrusted: {e}"),
            }
        }
        "credential" => {
            if probe(&Probe::Control) != Some(true) {
                "no-jail".to_owned()
            } else if probe(&Probe::ReadsCredential) == Some(true) {
                "readable".to_owned()
            } else if probe(&Probe::SeesHome) == Some(true) {
                "home-readable".to_owned()
            } else {
                "unreadable".to_owned()
            }
        }
        other => {
            anyhow::bail!(
                "no such check `{other}`: credential, userns, ui, loopback, nonetwork, postgres, \
                 trust or trust:<path>"
            )
        }
    };
    println!("{word}");
    Ok(())
}
