//! `jkb exec land-gate`: the land gate (G), uid `jkb-land`. The land runner (R) starts it through the
//! one sudoers rule (`sudo -n -u jkb-land /usr/local/lib/jkb-hook/jkb exec land-gate`) and hands it
//! everything on stdin — a JSON header line ([`Header`]), then a pack of the reviewed head's objects —
//! which it validates as untrusted.
//!
//! G owns the LAND AREA (`/var/lib/jkb-land/<repo>`, which no agent can write) and does there what the
//! queue needs and nothing in the real repository: it indexes the pack into its persistent object
//! store (every object named by its own hash, so the bytes are data), points the clone's branches at
//! the admitted tips, applies the cache rule, recreates the land clone, writes jkb's own merge queue
//! read-only, and runs the GATE jail over the clone with a toolchain no agent can write. It reads the
//! commit to move in from the queue's FIRST `merge-queue: graft` line, which precedes every byte of
//! candidate code; packs it out of the gate-written clone inside the EXPORT jail; checks it with its
//! own git; and leaves the move-in pack and its result ([`Outcome`]) under `out/` for R.
//!
//! **The land profile.** The header carries the repository's land profile (`jkb repo land-profile`;
//! absent means `jkb`, today's queue) and, for a `command` profile, its stored gate. A `jkb` head must
//! carry `Cargo.toml` and `scripts/build.sh`, or the landing is refused (nothing ran, the candidate not
//! blamed). A `command` profile's pins are read from the head ([`HostOp::PinFile`]) and resolved to the
//! image's root-owned tool directories (`<toolchain>/<tool>/<version>/bin`), a missing one refused as a
//! missing Rust toolchain is; its fetchers run in the FETCH jail ([`jail::fetch`]) before the gate jail,
//! which then has no network at all.
//!
//! **The cache rule.** [`CARRIED`] — `target/`, `cargo/`, `pnpm-store/`, `gems/` and `bundle/` — is
//! the only state carried from one landing to the next, and it carries only from a landing that
//! LANDED: after any other outcome it is deleted before the next gate, so a later verdict never
//! depends on an earlier candidate that did not land. `target/` is also deleted when over
//! [`LAND_TARGET_CAP`]. `fetch/` is per landing and always removed.

use std::io::{BufRead as _, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use jkb_types::exec::land::{self, LandProfile, ProfileKind, Tool, Verdict};
use serde::{Deserialize, Serialize};

use std::process::Stdio;

use super::git::{self, Branch, HostOp, Oid, RelPath};
use super::jail::{self, FetchRun, GateProfile, GateRun, Launcher, RepoArea};
use super::trust::{Policy, Trusted};

/// A landing is refused, nothing run, with less than this free on the land area's volume: 32 GiB.
pub const LAND_MIN_FREE: u64 = 32 << 30;

/// `target/` is deleted at a landing's start when it holds more than this: 64 GiB (the next build is
/// cold).
pub const LAND_TARGET_CAP: u64 = 64 << 30;

/// The most landings whose logs, results and packs are kept.
pub const KEEP_LANDINGS: usize = 50;

/// The most per-landing cache directories (the queue's logs and screenshots) kept.
pub const KEEP_CACHES: usize = 10;

/// The exit status of a landing the gate refused: nothing ran.
pub const REFUSED: i64 = 125;

/// The land area's directories carried from a landing that LANDED to the next, and deleted after any
/// other outcome (the cache rule): ONE list, so the deletion after a landing and the one at the next
/// start cannot drift.
pub const CARRIED: &[&str] = &["target", "cargo", "pnpm-store", "gems", "bundle"];

/// Where the image keeps `PostgreSQL`'s server binaries, one directory per major version.
pub const POSTGRES_ROOT: &str = "/usr/lib/postgresql";

/// What the runner tells the gate, the first line of its stdin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    /// The landing's id, `exec-<n>`.
    pub id: String,
    /// The repository key.
    pub repo: String,
    /// The branch to land.
    pub branch: String,
    /// The staging branch.
    pub onto: String,
    /// The head admitted.
    pub head: String,
    /// The staging branch's tip in the real repository when the runner exported.
    pub pre: String,
    /// The blake3 of the queue the admitting daemon carries.
    pub script_blake3: String,
    /// The gate the queue runs, as the daemon admitted it (`--gate`).
    pub gate: jkb_types::Gate,
    /// How long the gate may run.
    pub timeout_ms: u64,
    /// The repository's land profile, as the daemon admitted it; absent means `jkb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<LandProfile>,
    /// The stored gate a `command` profile runs, as the daemon admitted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The check run a [`jkb_types::Gate::Recorded`] landing was admitted on: its base is checked
    /// against the head and the base here, with the gate's own git, before anything runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_run: Option<land::LandCheckRun>,
}

/// What the gate's own checks found the head needs from the toolchain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tools {
    /// The Rust toolchain the head's `rust-toolchain.toml` pins, when it pins one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rust: Option<String>,
    /// The Ruby a `command` profile's head pins, resolved to a release the image carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruby: Option<String>,
    /// The Node.js it pins (a major resolves to the image's highest release of it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The pnpm it pins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pnpm: Option<String>,
    /// The `PostgreSQL` major the profile's `needs postgres` resolved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres: Option<String>,
}

impl Tools {
    fn set(&mut self, tool: Tool, version: String) {
        match tool {
            Tool::Ruby => self.ruby = Some(version),
            Tool::Node => self.node = Some(version),
            Tool::Pnpm => self.pnpm = Some(version),
        }
    }
}

/// What the gate leaves for the runner in `out/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// The landing.
    pub id: String,
    /// The repository key.
    pub repo: String,
    /// The branch.
    pub branch: String,
    /// The staging branch.
    pub onto: String,
    /// The head admitted.
    pub head: String,
    /// The staging branch's tip the gate grafted onto.
    pub pre: String,
    /// The commit the queue built and gated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graft: Option<String>,
    /// What the staging branch moves to: `graft`, or `pre` when it added no content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    /// How the gate ended.
    pub verdict: Verdict,
    /// The queue's exit status, when it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_exit: Option<i64>,
    /// One line saying what happened.
    pub detail: String,
    /// What the head needs.
    #[serde(default)]
    pub tools: Tools,
    /// What the toolchain lacks, when that refused the landing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_tools: Option<String>,
    /// The landing's whole output, as the gate saw it.
    pub log: String,
    /// The check run a recorded landing was admitted on, as the header named it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_run: Option<i64>,
}

/// How one gate runs.
#[derive(Debug, Clone)]
pub struct GateConfig {
    /// The land area's root ([`super::trust::LAND_AREA`] in the image).
    pub area_root: PathBuf,
    /// The toolchain root ([`super::trust::TOOLCHAIN`] in the image).
    pub toolchain: PathBuf,
    /// Who the agent is.
    pub policy: Policy,
    /// How a jail starts.
    pub launcher: Launcher,
    /// [`LAND_MIN_FREE`] in the image.
    pub min_free: u64,
    /// [`LAND_TARGET_CAP`] in the image.
    pub target_cap: u64,
    /// [`POSTGRES_ROOT`] in the image.
    pub postgres_root: PathBuf,
}

impl GateConfig {
    /// The image's.
    ///
    /// # Errors
    /// The policy cannot be read, or no `bwrap` is installed.
    pub fn image(image: super::Image) -> Result<Self> {
        let (area_root, toolchain) = jail::image_roots();
        let launcher = image
            .launcher
            .context("no bwrap is installed: the gate runs only inside its jail")?;
        Ok(Self {
            area_root,
            toolchain,
            policy: image.policy?,
            launcher,
            min_free: LAND_MIN_FREE,
            target_cap: LAND_TARGET_CAP,
            postgres_root: PathBuf::from(POSTGRES_ROOT),
        })
    }
}

/// `jkb exec land-gate`: read the header and the pack from stdin, gate, and leave the result. Exits 0
/// when it left one (whatever the verdict), non-zero when it could not.
///
/// # Errors
/// The gate could not leave a result.
pub fn run_cli(image: super::Image) -> Result<()> {
    let cfg = GateConfig::image(image)?;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    let outcome = run(&cfg, stdin.lock(), &mut out)?;
    let _ = writeln!(
        out,
        "land-gate: {} ({})",
        outcome.verdict.as_str(),
        outcome.detail
    );
    Ok(())
}

/// The repository key, a plain name.
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key != "."
        && key != ".."
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn hex(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Header {
    /// Refuse anything the runner could not have meant: every field is checked as untrusted input.
    ///
    /// # Errors
    /// What is wrong.
    pub fn check(&self) -> Result<()> {
        anyhow::ensure!(
            self.id
                .strip_prefix("exec-")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
            "the landing id `{}` is not `exec-<n>`",
            self.id
        );
        anyhow::ensure!(
            valid_key(&self.repo),
            "the repository key `{}` is not a plain name",
            self.repo
        );
        for (what, name) in [("branch", &self.branch), ("land target", &self.onto)] {
            if let Some(why) = land::name_problem(name) {
                anyhow::bail!("the {what}: {why}");
            }
        }
        anyhow::ensure!(
            self.branch != self.onto,
            "the branch is its own land target"
        );
        anyhow::ensure!(
            hex(&self.head),
            "the head `{}` is not a full commit id",
            self.head
        );
        anyhow::ensure!(
            hex(&self.pre),
            "the base `{}` is not a full commit id",
            self.pre
        );
        anyhow::ensure!(
            self.script_blake3 == land::script_blake3(),
            "this gate's pinned jkb carries merge queue {}, and the landing names {}: re-pin the \
             container's jkb (./scripts/setup.sh) so both run one copy",
            land::script_blake3(),
            self.script_blake3
        );
        // The profile and the command as untrusted as the rest: a runner that changed them moves only
        // its own verdict, never what a jail gets — the plans fix that per kind.
        if let Some(p) = &self.profile {
            p.validate()
                .map_err(|e| anyhow::anyhow!("the land profile: {e}"))?;
        }
        match (self.kind(), &self.command) {
            (ProfileKind::Command, None) => {
                anyhow::bail!("a `command` land profile with no stored gate")
            }
            (ProfileKind::Command, Some(c)) => {
                if let Some(why) = land::command_problem(c) {
                    anyhow::bail!(why);
                }
            }
            (kind, Some(_)) => anyhow::bail!(
                "a stored gate is carried only for a `command` land profile, not a `{}` one",
                kind.as_str()
            ),
            (_, None) => {}
        }
        // A run is named only beside the tier it vouches for, and its base is a commit id. A
        // recorded header naming none is refused when the gate runs, as a refusal (125), not here.
        if let Some(run) = &self.check_run {
            anyhow::ensure!(
                self.gate == jkb_types::Gate::Recorded,
                "the header names check run #{} for a `{}` gate: only a recorded landing names one",
                run.id,
                self.gate.as_str()
            );
            anyhow::ensure!(
                hex(&run.base),
                "check run #{}'s base `{}` is not a full commit id",
                run.id,
                run.base
            );
        }
        Ok(())
    }

    /// The land profile's kind: `jkb` when the header carries none.
    #[must_use]
    pub fn kind(&self) -> ProfileKind {
        self.profile.as_ref().map_or(ProfileKind::Jkb, |p| p.kind)
    }
}

/// Read the header line, byte by byte so nothing of the pack after it is consumed.
fn read_header(input: &mut dyn Read) -> Result<Header> {
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    loop {
        let n = input.read(&mut b).context("reading the header")?;
        anyhow::ensure!(n == 1, "the input ended before the header did");
        if b[0] == b'\n' {
            break;
        }
        line.push(b[0]);
        anyhow::ensure!(line.len() <= 64 * 1024, "the header line is too long");
    }
    let h: Header = serde_json::from_slice(&line).context("the header is not a landing header")?;
    h.check()?;
    Ok(h)
}

/// One landing's working state.
struct Landing<'a> {
    cfg: &'a GateConfig,
    h: Header,
    dir: Trusted,
    home: Trusted,
    objects: Trusted,
    log: super::trust::TrustedFile,
    log_path: String,
    out: &'a mut dyn Write,
    /// The runner stopped reading: stop.
    gone: bool,
}

impl Landing<'_> {
    fn say(&mut self, line: &str) {
        let line = format!("land-gate: {line}\n");
        self.emit(line.as_bytes());
    }

    fn emit(&mut self, bytes: &[u8]) {
        let _ = self.log.write_all(bytes);
        if !self.gone && (self.out.write_all(bytes).is_err() || self.out.flush().is_err()) {
            self.gone = true;
        }
    }

    fn git(&self, dir: &Trusted, op: &HostOp) -> Result<String> {
        let o = git::host_git(dir, &self.home, op)?
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("running git ({op:?})"))?;
        anyhow::ensure!(
            o.status.success(),
            "git ({op:?}) failed: {}",
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .next()
                .unwrap_or("")
        );
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_owned())
    }

    /// Whether `path` is a file in `oid`'s tree.
    fn has_file(&self, oid: &Oid, path: &str) -> bool {
        RelPath::new(path).is_ok_and(|p| {
            self.git(&self.objects, &HostOp::PinFile(oid.clone(), p))
                .is_ok()
        })
    }

    fn is_commit(&self, oid: &str) -> bool {
        Oid::new(oid).is_ok_and(|o| {
            self.git(&self.objects, &HostOp::Commit(o))
                .is_ok_and(|got| got == oid)
        })
    }

    /// Whether `a` is an ancestor of `b` in the object store.
    fn is_ancestor(&self, a: &str, b: &str) -> bool {
        match (Oid::new(a), Oid::new(b)) {
            (Ok(a), Ok(b)) => self.git(&self.objects, &HostOp::IsAncestor(a, b)).is_ok(),
            _ => false,
        }
    }

    fn outcome(&self, verdict: Verdict, queue_exit: Option<i64>, detail: &str) -> Outcome {
        Outcome {
            id: self.h.id.clone(),
            repo: self.h.repo.clone(),
            branch: self.h.branch.clone(),
            onto: self.h.onto.clone(),
            head: self.h.head.clone(),
            pre: self.h.pre.clone(),
            graft: None,
            post: None,
            verdict,
            queue_exit,
            detail: land::clip(detail),
            tools: Tools::default(),
            needs_tools: None,
            check_run: self.h.check_run.as_ref().map(|c| c.id),
            log: self.log_path.clone(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    last: String,
    #[serde(default)]
    id: String,
    /// What a landed gate left for the staging branch: its caches are carried only once this commit
    /// is in a later landing's base, i.e. once the runner really moved it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    post: Option<String>,
}

/// Gate the landing `input` describes, as the module docs say, and leave its result. A verdict that is
/// not `landed` is still `Ok`: only a gate that could not leave a result is an error.
///
/// # Errors
/// The header is malformed, or the land area cannot be used.
pub fn run(cfg: &GateConfig, mut input: impl Read, out: &mut dyn Write) -> Result<Outcome> {
    let h = read_header(&mut input)?;
    let root = Trusted::check(&cfg.area_root, &cfg.policy)?;
    let dir = root.dir(&h.repo, &cfg.policy)?;
    let home = dir.dir("home", &cfg.policy)?;
    let logs = dir.dir("logs", &cfg.policy)?;
    let outs = dir.dir("out", &cfg.policy)?;
    let log_name = format!("{}.log", h.id);
    let log = logs.create_new(&log_name, 0o644)?;
    let log_path = logs.path().join(&log_name).display().to_string();
    // One gate per repository, a belt under the row index and the lease — taken before anything in
    // the area is touched: a gate that finds it held deletes, rewrites and binds nothing the holder's
    // jail is using, and leaves only this landing's own log and result.
    let lock = dir.lock("lock")?;
    let mut l = Landing {
        cfg,
        objects: dir.clone(),
        h,
        dir,
        home,
        log,
        log_path,
        out,
        gone: false,
    };
    l.say(&format!(
        "landing {} on {} at {} (base {}, gate {})",
        l.h.branch,
        l.h.onto,
        l.h.head,
        l.h.pre,
        l.h.gate.as_str()
    ));
    if lock.is_none() {
        let outcome = l.outcome(
            Verdict::Requeue,
            Some(7),
            "another landing's gate holds this repository; file this one again after its result",
        );
        let text = serde_json::to_vec_pretty(&outcome).context("serializing the outcome")?;
        outs.create_new(&format!("{}.json", outcome.id), 0o644)?
            .write_all(&text)
            .context("writing the outcome")?;
        l.say(&format!(
            "{} ({})",
            outcome.verdict.as_str(),
            outcome.detail
        ));
        return Ok(outcome);
    }
    let outcome = match gate(&mut l, input) {
        Ok(o) => o,
        Err(e) => {
            let why = format!("{e:#}");
            l.say(&format!("error: {why}"));
            l.outcome(Verdict::Error, None, &why)
        }
    };
    let _ = l.dir.remove("fetch");
    if outcome.verdict != Verdict::Landed {
        // Not landed: what the gate built is not carried into the next landing (the cache rule). Done
        // here as well as at the next start, so a failure is cleaned while nothing waits on it.
        for c in CARRIED.iter().chain(&["work"]) {
            let _ = l.dir.remove(c);
        }
    }
    let state = State {
        last: outcome.verdict.as_str().to_owned(),
        id: outcome.id.clone(),
        post: outcome.post.clone(),
    };
    if let Ok(mut f) = l.dir.create_new("state.json", 0o644) {
        let _ = f.write_all(&serde_json::to_vec(&state).unwrap_or_default());
    }
    let text = serde_json::to_vec_pretty(&outcome).context("serializing the outcome")?;
    outs.create_new(&format!("{}.json", outcome.id), 0o644)?
        .write_all(&text)
        .context("writing the outcome")?;
    outs.prune(".json", KEEP_LANDINGS);
    outs.prune(".pack", KEEP_LANDINGS);
    logs.prune(".log", KEEP_LANDINGS);
    l.say(&format!(
        "{} ({})",
        outcome.verdict.as_str(),
        outcome.detail
    ));
    drop(lock);
    Ok(outcome)
}

/// Why a [`jkb_types::Gate::Recorded`] landing may not be gated here, or `None` (and `None` for every
/// other tier): asked after the pack is indexed, before anything runs, so a refusal blames no
/// candidate. The header must name the check run it was admitted on, the profile must be jkb's own
/// (the run vouched by jkb's `check.sh`), and the run's base must be an ancestor of both the head and
/// the staging tip `pre`, read by this gate's own git: then the change the run measured holds the
/// branch's whole change against the staging branch it grafts onto.
fn recorded_refusal(l: &Landing<'_>) -> Option<String> {
    if l.h.gate != jkb_types::Gate::Recorded {
        return None;
    }
    let redo = "; nothing ran. Land it with `--gate fast` to run the gate";
    let Some(run) = &l.h.check_run else {
        return Some(format!(
            "a recorded landing names the check run it was admitted on, and this one names \
             none{redo}"
        ));
    };
    if l.h.kind() != ProfileKind::Jkb {
        return Some(format!(
            "check run #{} vouches by jkb's own fast tier, and {} is gated by its `{}` land \
             profile{redo}",
            run.id,
            l.h.repo,
            l.h.kind().as_str()
        ));
    }
    for (what, tip) in [("head", &l.h.head), ("staging tip", &l.h.pre)] {
        if !l.is_ancestor(&run.base, tip) {
            return Some(format!(
                "check run #{}'s base {} is not an ancestor of the {what} {tip}, so the change it \
                 measured may not hold the branch's change against {}{redo}",
                run.id, run.base, l.h.onto
            ));
        }
    }
    None
}

/// Where the gate spools the runner's pack before indexing it, in the repository's land area.
const INCOMING_PACK: &str = "incoming.pack";

/// Spool the runner's pack to [`INCOMING_PACK`], then index it from that file into the object store.
///
/// Not a pipe into `git index-pack`: an index-pack that exits early turned the gate's next write into
/// `Broken pipe`, which threw its own reason away; and git checks for bytes after the pack only when
/// its stdin is a regular file, so on a pipe that check depended on timing. A pack that indexes is
/// removed; one that does not is KEPT, for the operator to inspect, until the next landing begins and
/// [`clear_stale_pack`] removes it, so the area never holds more than one. An index-pack killed by a
/// signal is run once more from the same file ([`index_with_retry`]).
fn spool_and_index(l: &mut Landing<'_>, input: &mut dyn Read) -> Result<()> {
    let bytes = {
        let mut f = l
            .dir
            .create_new(INCOMING_PACK, 0o644)
            .with_context(|| format!("creating {INCOMING_PACK}"))?;
        // By hand rather than `io::copy`, so a failed read (the runner's side) and a failed write
        // (this area's disk) say which they were. The whole input is drained before git runs.
        let mut buf = vec![0u8; 64 * 1024];
        let mut n: u64 = 0;
        loop {
            let got = match input.read(&mut buf) {
                Ok(0) => break,
                Ok(got) => got,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e).context("reading the pack from the runner"),
            };
            f.write_all(&buf[..got])
                .with_context(|| format!("spooling the pack to {INCOMING_PACK}"))?;
            n += got as u64;
        }
        f.flush()
            .with_context(|| format!("spooling the pack to {INCOMING_PACK}"))?;
        n
    };
    let kept = l.dir.path().join(INCOMING_PACK).display().to_string();
    let retried = index_with_retry(Some(bytes), || {
        let pack = l
            .dir
            .child(INCOMING_PACK, &l.cfg.policy)
            .map_err(std::io::Error::other)?
            .open_read()?;
        git::host_git(&l.objects, &l.home, &HostOp::IndexPack)
            .map_err(std::io::Error::other)?
            .stdin(pack)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
    })
    .map_err(|e| anyhow::anyhow!("{e:#}; the pack is kept at {kept}"))?;
    if let Some(first) = retried {
        l.say(&format!(
            "git index-pack {}: indexed on a retry",
            how_it_ended(first)
        ));
    }
    l.dir
        .remove(INCOMING_PACK)
        .with_context(|| format!("removing {INCOMING_PACK}"))?;
    Ok(())
}

/// Whether an index-pack that ended `s` is worth one more run over the same bytes: only a death by
/// signal (killed, which under load is the out-of-memory killer), never an exit code — that is git
/// judging the bytes, which is deterministic, and a retry would only hide its verdict.
fn worth_retry(s: std::process::ExitStatus) -> bool {
    s.code().is_none()
}

/// Run `run` (one `git index-pack` over a pack of `bytes` bytes) until it succeeds, at most twice: the
/// second run only when [`worth_retry`] says the first's end was not git's verdict. A failure to start
/// it is not retried. `Ok(Some(first))` when the first run ended `first` and the retry indexed.
///
/// # Errors
/// `run` could not start index-pack, or index-pack did not index: in its own words
/// ([`index_failure`]), saying how the first run ended when the retry was spent.
fn index_with_retry(
    bytes: Option<u64>,
    mut run: impl FnMut() -> std::io::Result<std::process::Output>,
) -> Result<Option<std::process::ExitStatus>> {
    let mut first = None;
    loop {
        let o = run().context("running git index-pack")?;
        if o.status.success() {
            return Ok(first);
        }
        let why = index_failure(o.status, &o.stderr, bytes);
        match first {
            None if worth_retry(o.status) => first = Some(o.status),
            None => anyhow::bail!(why),
            Some(f) => anyhow::bail!("{why} (after a retry: the first run {})", how_it_ended(f)),
        }
    }
}

/// How a run that ended `s` ended, after its subject: `exited 1`, `was killed by signal 9, SIGKILL`.
fn how_it_ended(s: std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt as _;
    match (s.code(), s.signal()) {
        (Some(c), _) => format!("exited {c}"),
        (None, Some(sig)) => format!("was killed by signal {sig}, {}", signal_name(sig)),
        (None, None) => format!("ended {s}"),
    }
}

/// Remove the [`INCOMING_PACK`] an earlier failed landing kept, before the free-space check: this
/// landing's spool replaces it anyway, and a large one left in place could hold the volume under
/// `min_free`, so every later landing was refused before its spool and the pack was never replaced —
/// a stall with no exit. A failed pack is still kept until the next landing begins (this, under the
/// repository's lock). Returns what the low-disk refusal says of it: empty when there was none.
fn clear_stale_pack(l: &mut Landing<'_>) -> String {
    let size = l.dir.size_of(INCOMING_PACK);
    if size == 0 {
        // Absent, or empty: either way nothing to report, and the spool's create replaces it.
        let _ = l.dir.remove(INCOMING_PACK);
        return String::new();
    }
    let mib = size.div_ceil(1 << 20);
    match l.dir.remove(INCOMING_PACK) {
        Ok(()) => {
            l.say(&format!(
                "removed the {INCOMING_PACK} ({mib} MiB) an earlier failed landing kept"
            ));
            format!("; the {INCOMING_PACK} ({mib} MiB) an earlier failed landing kept was removed")
        }
        Err(e) => {
            l.say(&format!(
                "could not remove the kept {INCOMING_PACK} ({mib} MiB): {e}"
            ));
            format!(
                "; {} ({mib} MiB, kept from an earlier failed landing) could not be removed: {e}",
                l.dir.path().join(INCOMING_PACK).display()
            )
        }
    }
}

/// Everything between taking the lock and the verdict.
#[allow(clippy::too_many_lines)]
fn gate(l: &mut Landing<'_>, mut input: impl Read) -> Result<Outcome> {
    let policy = l.cfg.policy.clone();
    let stale = clear_stale_pack(l);
    let free = l.dir.free_bytes().unwrap_or(0);
    if free < l.cfg.min_free {
        return Ok(l.outcome(
            Verdict::Refused,
            Some(REFUSED),
            &format!(
                "the land area has {} GiB free, under the {} GiB a landing needs; nothing ran. Free \
                 space on the jkb-land volume (its target/ directories are the bulk){stale}",
                free >> 30,
                l.cfg.min_free >> 30
            ),
        ));
    }
    let last = l
        .dir
        .child("state.json", &policy)
        .ok()
        .and_then(|t| t.read_to_string().ok())
        .and_then(|s| serde_json::from_str::<State>(&s).ok())
        .unwrap_or_default();
    if let Ok(mut f) = l.dir.create_new("state.json", 0o644) {
        let _ = f.write_all(br#"{"last":"running"}"#);
    }
    // The object store: the pack is data, every object named by its own hash. One that is there but
    // not trusted — a store an earlier gate made `0775` under the land uid's umask, before host git
    // created under `umask 022` — is removed and made again, never re-used or re-moded: what it holds
    // is not vouched for, and `git init` over it would keep its mode, refusing every landing after.
    // Nothing is lost: the runner leaves out of its pack only what a TRUSTED store's refs name
    // (`haves`), so the pack into the new store is whole.
    if let Err(why) = l.dir.child("objects.git", &policy) {
        if l.dir.size_of("objects.git") > 0 {
            l.say(&format!(
                "objects.git is not trusted ({}): removed, and made again empty",
                why.why
            ));
        }
        l.dir
            .remove("objects.git")
            .context("clearing objects.git")?;
        l.git(&l.dir, &HostOp::InitObjects)?;
    }
    l.objects = l.dir.child("objects.git", &policy)?;
    spool_and_index(l, &mut input)?;
    for (what, oid) in [("head", l.h.head.clone()), ("base", l.h.pre.clone())] {
        anyhow::ensure!(l.is_commit(&oid), "the pack did not carry the {what} {oid}");
    }
    if let Some(why) = recorded_refusal(l) {
        return Ok(l.outcome(Verdict::Refused, Some(REFUSED), &why));
    }
    // THE CACHE RULE: [`CARRIED`] carries only from a landing that LANDED — the gate passed AND the
    // runner moved its commit in, which is when that commit is in this landing's base. A landing
    // whose move-in stalled, or never happened, carries nothing.
    let carried = last.last == Verdict::Landed.as_str()
        && last
            .post
            .as_deref()
            .is_some_and(|post| l.is_commit(post) && l.is_ancestor(post, &l.h.pre));
    if carried {
        if l.dir.size_of("target") > l.cfg.target_cap {
            l.dir.remove("target").context("clearing target/")?;
            l.say("target/ was over its cap: this build is cold");
        }
    } else {
        for c in CARRIED {
            l.dir.remove(c).with_context(|| format!("clearing {c}/"))?;
        }
        if !last.last.is_empty() {
            l.say(&format!(
                "the last landing here ended `{}` without its commit in this base: {} start empty",
                last.last,
                CARRIED
                    .iter()
                    .map(|c| format!("{c}/"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    let (branch, onto) = (Branch::new(&l.h.branch)?, Branch::new(&l.h.onto)?);
    let (head, pre) = (l.h.head.clone(), l.h.pre.clone());
    let (head_oid, pre_oid) = (Oid::new(&head)?, Oid::new(&pre)?);
    l.git(
        &l.objects,
        &HostOp::SetBranch(branch.clone(), head_oid.clone()),
    )?;
    l.git(
        &l.objects,
        &HostOp::SetBranch(onto.clone(), pre_oid.clone()),
    )?;
    let profile = l.h.profile.clone().unwrap_or_else(LandProfile::jkb);
    l.say(&match (profile.kind, &l.h.command) {
        (ProfileKind::Command, Some(c)) => {
            format!(
                "land profile: command, offline, running the stored gate `{}`",
                land::clip(c)
            )
        }
        (ProfileKind::None, _) => {
            "land profile: none — no gate runs, the landing is UNVERIFIED".to_owned()
        }
        _ if l.h.profile.is_none() => "land profile: jkb (none stored)".to_owned(),
        _ => "land profile: jkb".to_owned(),
    });
    // What the head needs from the toolchain, installed at image build: a missing one is a refusal
    // naming the rebuild, never an eject — the candidate is not blamed for the runner's missing tool.
    let mut tools = Tools::default();
    let mut tool_dirs = Vec::new();
    match profile.kind {
        ProfileKind::Jkb => {
            // A head that is not jkb's shape has no profile that fits it: refused, nothing ran, and
            // never an eject at the queue's first cargo step, which blamed the candidate.
            for need in ["Cargo.toml", "scripts/build.sh"] {
                if !l.has_file(&head_oid, need) {
                    return Ok(l.outcome(
                        Verdict::Refused,
                        Some(REFUSED),
                        &format!(
                            "no land profile fits {}: the head carries no {need}, which jkb's own \
                             gate builds with; nothing ran. The operator declares one with `jkb repo \
                             land-profile {}`",
                            l.h.repo, l.h.repo
                        ),
                    ));
                }
            }
        }
        ProfileKind::Command => match resolve_tools(l, &profile, &head_oid, &mut tools)? {
            Ok(dirs) => tool_dirs = dirs,
            Err(refusal) => {
                let mut o = *refusal;
                o.tools = tools;
                return Ok(o);
            }
        },
        ProfileKind::None => {}
    }
    // Cargo is not offered in a land profile: the Rust pin is the `jkb` kind's alone.
    let rust_pin = if profile.kind == ProfileKind::Jkb {
        l.git(&l.objects, &HostOp::ToolchainPin(head_oid.clone()))
            .ok()
    } else {
        None
    };
    if let Some(text) = rust_pin {
        let channel = rust_channel(&text);
        match channel {
            Some(c) if exact_version(&c) => {
                let triple = format!("{}-unknown-linux-gnu", std::env::consts::ARCH);
                let at = l
                    .cfg
                    .toolchain
                    .join(format!("rustup/toolchains/{c}-{triple}"));
                if Trusted::check(&at, &policy).is_err() {
                    let mut o = l.outcome(
                        Verdict::Refused,
                        Some(REFUSED),
                        &format!(
                            "the head pins Rust {c}, which this image does not carry at {}; nothing \
                             ran. A toolchain bump is an image rebuild: rebuild the container from the \
                             kit with the new pin in container.json",
                            at.display()
                        ),
                    );
                    o.needs_tools = Some(format!("rust {c}"));
                    o.tools.rust = Some(c);
                    return Ok(o);
                }
                tools.rust = Some(c);
            }
            other => {
                return Ok(l.outcome(
                    Verdict::Refused,
                    Some(REFUSED),
                    &format!(
                        "the head's rust-toolchain.toml names {}, not an exact release (three \
                         numbers); nothing ran",
                        other.as_deref().unwrap_or("no channel")
                    ),
                ));
            }
        }
    }
    // The land clone: recreated per landing, its objects borrowed read-only from the store, HEAD on an
    // unborn branch so the queue's own `switch` checks the staging branch out.
    l.dir.remove("work").context("clearing work/")?;
    l.git(&l.dir, &HostOp::CloneWork)?;
    let work = l.dir.child("work", &policy)?;
    l.git(&work, &HostOp::RemoveOrigin)?;
    l.git(&work, &HostOp::UnbornHead)?;
    l.git(&work, &HostOp::SetBranch(branch.clone(), head_oid.clone()))?;
    l.git(&work, &HostOp::SetBranch(onto.clone(), pre_oid))?;
    // XDG_CACHE_HOME (the queue's lock, logs and screenshots): one per landing, never bound into a
    // later gate, so nothing a candidate writes there reaches another's verdict; the last ten are
    // kept for their screenshots. pnpm's cache (pnpm 11's supply-chain verdicts) lives inside it,
    // for the same reason: a gate trusts only what this landing's own fetch or gate wrote.
    let cache = {
        let all = l.dir.dir("cache", &policy)?;
        all.prune_dirs(KEEP_CACHES);
        all.dir(&l.h.id, &policy)?
    };
    let area = RepoArea {
        objects: l.objects.clone(),
        work,
        target: l.dir.dir("target", &policy)?,
        cargo: l.dir.dir("cargo", &policy)?,
        pnpm_store: l.dir.dir("pnpm-store", &policy)?,
        gems: l.dir.dir("gems", &policy)?,
        bundle: l.dir.dir("bundle", &policy)?,
        fetch: {
            l.dir.remove("fetch").context("clearing fetch/")?;
            l.dir.dir("fetch", &policy)?.dir(&l.h.id, &policy)?
        },
        pnpm_cache: cache.dir("pnpm", &policy)?,
        cache,
        dir: l.dir.clone(),
    };
    // jkb's own queue and fetch script, never the checkout's, read-only, hashed from the bytes written.
    let run_dir = l.dir.dir("run", &policy)?;
    let script_name = format!("{}.sh", l.h.id);
    let fetch_name = format!("{}.fetch.sh", l.h.id);
    run_dir
        .create_new(&script_name, 0o444)?
        .write_all(land::MERGE_QUEUE_SCRIPT.as_bytes())?;
    run_dir
        .create_new(&fetch_name, 0o444)?
        .write_all(land::FETCH_SCRIPT.as_bytes())?;
    let script = run_dir.child(&script_name, &policy)?;
    let fetch_script = run_dir.child(&fetch_name, &policy)?;
    let back = land::scripts_blake3(
        script.read_to_string()?.as_bytes(),
        fetch_script.read_to_string()?.as_bytes(),
    );
    anyhow::ensure!(
        back == l.h.script_blake3,
        "the copies of the queue and the fetch script hash to {back}"
    );
    let timeout = Duration::from_millis(l.h.timeout_ms);
    let started = Instant::now();
    if profile.kind == ProfileKind::Command && !profile.fetch.is_empty() {
        let fetch = FetchRun {
            script: fetch_script,
            pre: Oid::new(&pre)?,
            head: head_oid.clone(),
            fetch: profile.fetch.clone(),
            path: tool_dirs.clone(),
        };
        let spec = jail::fetch(&area, &fetch)?;
        l.say(&format!(
            "fetching {} into the land area's caches",
            profile
                .fetch
                .iter()
                .map(land::Fetch::lockfile)
                .collect::<Vec<_>>()
                .join(", ")
        ));
        // The fetch's own output is streamed like the gate's; a graft line in it is never read.
        let (ended, _) = run_jail(l, &spec, timeout)?;
        let _ = l.dir.remove("fetch");
        if let Some(mut o) = fetched(l, &ended, timeout) {
            let _ = run_dir.remove(&script_name);
            let _ = run_dir.remove(&fetch_name);
            o.tools = tools;
            return Ok(o);
        }
        l.say(&format!("fetch took {}s", started.elapsed().as_secs()));
    }
    let gate_profile = match profile.kind {
        ProfileKind::Jkb => GateProfile::Jkb,
        ProfileKind::Command => GateProfile::Command {
            path: tool_dirs,
            command: l.h.command.clone().unwrap_or_default(),
            bundler: profile
                .fetch
                .iter()
                .filter(|f| f.with == land::Fetcher::Bundler)
                .map(|f| f.dir.clone())
                .collect(),
        },
        ProfileKind::None => GateProfile::Ungated,
    };
    let run = GateRun {
        script,
        branch,
        onto,
        head: head_oid,
        gate: l.h.gate,
        toolchain: Trusted::check(&l.cfg.toolchain, &policy)?,
        profile: gate_profile,
    };
    let spec = jail::gate(&area, &run)?;
    let left = timeout.saturating_sub(started.elapsed());
    let (ended, graft_line) = run_jail(l, &spec, left)?;
    let _ = run_dir.remove(&script_name);
    let _ = run_dir.remove(&fetch_name);
    let mut o = match ended {
        Ended::Gone => l.outcome(
            Verdict::Interrupted,
            None,
            "the land runner stopped reading",
        ),
        Ended::TimedOut => l.outcome(
            Verdict::TimedOut,
            None,
            &format!(
                "the gate ran past its {}s timeout and was stopped",
                timeout.as_secs()
            ),
        ),
        Ended::Exited(code) => match verdict_of(code) {
            Verdict::Landed => landed(l, &area, graft_line.as_ref(), code)?,
            v => l.outcome(v, Some(code), &exited_detail(code)),
        },
    };
    o.tools = tools;
    Ok(o)
}

/// The queue's exit status when the gate could not reach crates.io to fetch the graft's crates
/// (`scripts/merge-queue.sh`'s contract): nothing was judged.
pub const QUEUE_NO_NETWORK: i64 = 10;

/// What a [`QUEUE_NO_NETWORK`] landing's outcome says: written by the gate, never taken from the
/// queue's text.
pub const NO_NETWORK_DETAIL: &str = "the gate could not fetch crates: crates.io did not accept a \
     connection from the land gate; nothing was judged and the candidate is not blamed. Land it again";

/// What the outcome of a queue that exited `code` (other than 0) says. Always the gate's own words,
/// never the queue's text, which the candidate's code could have written.
#[must_use]
pub fn exited_detail(code: i64) -> String {
    match verdict_of(code) {
        Verdict::Refused => NO_NETWORK_DETAIL.to_owned(),
        v => format!("the queue ended {} (exit {code})", v.as_str()),
    }
}

/// The verdict the queue's exit status names, per its header contract.
#[must_use]
pub fn verdict_of(code: i64) -> Verdict {
    match code {
        0 => Verdict::Landed,
        1 | 2 => Verdict::Eject,
        3 => Verdict::Error,
        7 => Verdict::Requeue,
        QUEUE_NO_NETWORK => Verdict::Refused,
        _ => Verdict::Stall,
    }
}

/// The queue exited 0: check its graft with the gate's own git, and leave the move-in pack.
#[allow(clippy::too_many_lines)]
fn landed(
    l: &mut Landing<'_>,
    area: &RepoArea,
    graft_line: Option<&(String, String)>,
    code: i64,
) -> Result<Outcome> {
    let Some((pre, graft)) = graft_line.cloned() else {
        return Ok(l.outcome(
            Verdict::Error,
            Some(code),
            "the queue exited 0 without naming its graft before the gate: nothing moves",
        ));
    };
    if pre != l.h.pre {
        return Ok(l.outcome(
            Verdict::Error,
            Some(code),
            &format!(
                "the queue grafted onto {pre}, not the base {} it was given",
                l.h.pre
            ),
        ));
    }
    // Packed out of the gate-written clone inside the export jail, then indexed here as data.
    let spec = jail::export(area);
    let mut sp = spec.command(&l.cfg.launcher)?;
    let mut export = sp
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("starting the export jail")?;
    drop(sp);
    let mut stdin = export.stdin.take().context("the export's stdin")?;
    let revs = format!("{graft}\n^{pre}\n");
    let writer = std::thread::spawn(move || stdin.write_all(revs.as_bytes()));
    let pack = export.stdout.take().context("the export's stdout")?;
    let indexed = git::host_git(&l.objects, &l.home, &HostOp::IndexPack)?
        .stdin(Stdio::from(pack))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("indexing the graft")?;
    let exported = export.wait().context("waiting for the export")?;
    let _ = writer.join();
    if !exported.success() || !indexed.status.success() {
        // Process to process: the gate holds none of these bytes, so it has no count to give.
        let why = if indexed.status.success() {
            format!("the export jail ended {exported}")
        } else {
            index_failure(indexed.status, &indexed.stderr, None)
        };
        return Ok(l.outcome(
            Verdict::Error,
            Some(code),
            &format!("the graft {graft} could not be exported from the land clone: {why}"),
        ));
    }
    let (Ok(pre_oid), Ok(graft_oid), Ok(head_oid), Ok(onto)) = (
        Oid::new(&pre),
        Oid::new(&graft),
        Oid::new(&l.h.head),
        Branch::new(&l.h.onto),
    ) else {
        return Ok(l.outcome(
            Verdict::Error,
            Some(code),
            "the queue named a graft or base git does not accept: nothing moves",
        ));
    };
    let sound = l.is_commit(&graft)
        && l.is_ancestor(&pre, &graft)
        && l.git(
            &l.objects,
            &HostOp::Merges(pre_oid.clone(), graft_oid.clone()),
        )
        .is_ok_and(|m| m.is_empty());
    let count =
        |op: HostOp| -> Option<u64> { l.git(&l.objects, &op).ok().and_then(|n| n.parse().ok()) };
    let carried = count(HostOp::Count(pre_oid.clone(), graft_oid.clone()));
    let replay = count(HostOp::ReplayCount(pre_oid.clone(), head_oid));
    if !sound || carried.is_none() || replay.is_none() || carried > replay {
        return Ok(l.outcome(
            Verdict::Error,
            Some(code),
            &format!(
                "the graft {graft} is not a linear descendant of {pre} carrying at most the \
                 branch's {} commit(s): nothing moves",
                replay.unwrap_or(0)
            ),
        ));
    }
    let tree = |c: &Oid| l.git(&l.objects, &HostOp::Tree(c.clone())).ok();
    let (post, post_oid) = if tree(&graft_oid).is_some() && tree(&graft_oid) == tree(&pre_oid) {
        (pre.clone(), pre_oid.clone())
    } else {
        (graft.clone(), graft_oid.clone())
    };
    // The move-in pack: what the real repository lacks of `post`, written where only the gate writes.
    let outs = l.dir.child("out", &l.cfg.policy)?;
    let pack_file = outs.create_new(&format!("{}.pack", l.h.id), 0o644)?;
    let mut po = git::host_git(&l.objects, &l.home, &HostOp::PackObjects)?
        .stdin(Stdio::piped())
        .stdout(Stdio::from(pack_file))
        .stderr(Stdio::null())
        .spawn()
        .context("packing the move-in")?;
    po.stdin
        .take()
        .context("pack-objects' stdin")?
        .write_all(format!("{post}\n^{pre}\n").as_bytes())?;
    anyhow::ensure!(po.wait()?.success(), "packing the move-in failed");
    l.git(&l.objects, &HostOp::SetBranch(onto, post_oid))?;
    l.git(&l.objects, &HostOp::PackRefs)?;
    let mut detail = if post == pre {
        format!("landed: {} → {} (no new content)", l.h.branch, l.h.onto)
    } else {
        format!("landed: {} → {} at {post}", l.h.branch, l.h.onto)
    };
    if l.h.kind() == ProfileKind::None {
        detail.push_str(" — gate none: UNVERIFIED, as the repository's land profile says");
    }
    let mut o = l.outcome(Verdict::Landed, Some(code), &detail);
    o.graft = Some(graft);
    o.post = Some(post);
    Ok(o)
}

/// The fetch exit status that means a registry did not accept a connection (`scripts/land-fetch.sh`).
pub const FETCH_NO_NETWORK: i64 = 10;

/// The fetch exit status that means a lockfile names a source jkb does not fetch.
pub const FETCH_UNSUPPORTED: i64 = 11;

/// What a fetch that ended so means for the landing: `None` when it fetched and the gate goes on,
/// else the outcome, in the gate's own words (never the script's text).
fn fetched(l: &Landing<'_>, ended: &Ended, timeout: Duration) -> Option<Outcome> {
    Some(match ended {
        Ended::Exited(0) => return None,
        Ended::Gone => l.outcome(Verdict::Interrupted, None, "the land runner stopped reading"),
        Ended::TimedOut => l.outcome(
            Verdict::TimedOut,
            None,
            &format!(
                "the fetch ran past the landing's {}s timeout and was stopped",
                timeout.as_secs()
            ),
        ),
        Ended::Exited(FETCH_NO_NETWORK) => l.outcome(
            Verdict::Refused,
            Some(REFUSED),
            "the fetch jail could not reach a registry (rubygems.org or registry.npmjs.org did not \
             accept a connection); nothing was judged and the candidate is not blamed. Land it again",
        ),
        Ended::Exited(FETCH_UNSUPPORTED) => l.outcome(
            Verdict::Refused,
            Some(REFUSED),
            "a declared Gemfile.lock names a source other than https://rubygems.org/ (a GIT, PATH or \
             another remote), which the land fetch does not fetch; nothing ran. Its output above \
             names the source",
        ),
        Ended::Exited(2) => l.outcome(
            Verdict::Eject,
            None,
            "eject: the fetch of the declared lockfiles failed with the registries answering — a \
             lockfile the candidate's branch carries (its output above says which)",
        ),
        Ended::Exited(code) => l.outcome(
            Verdict::Error,
            None,
            &format!("the fetch jail ended with exit {code}"),
        ),
    })
}

/// The tool directories a `command` profile's head needs, in pin order, then `PostgreSQL`'s when the
/// profile needs it — each found by listing the image's root-owned toolchain, never built from the
/// head's text. `Ok(Err(outcome))` is a refusal: a pin the gate cannot read or parse, or a tool the
/// image does not carry, named with the rebuild that adds it.
fn resolve_tools(
    l: &Landing<'_>,
    profile: &LandProfile,
    head: &Oid,
    tools: &mut Tools,
) -> Result<Result<Vec<Trusted>, Box<Outcome>>> {
    let policy = &l.cfg.policy;
    let refuse = |detail: &str| -> Result<Result<Vec<Trusted>, Box<Outcome>>> {
        Ok(Err(Box::new(l.outcome(
            Verdict::Refused,
            Some(REFUSED),
            detail,
        ))))
    };
    let mut dirs = Vec::new();
    for pin in &profile.pins {
        let tool = pin.tool;
        let Ok(text) = RelPath::new(&pin.file)
            .and_then(|p| l.git(&l.objects, &HostOp::PinFile(head.clone(), p)))
        else {
            return refuse(&format!(
                "the land profile pins {} in {}, which the head does not carry; nothing ran",
                tool.as_str(),
                pin.file
            ));
        };
        let version = match pin_version(tool, pin.file_name(), &text) {
            Ok(v) => v,
            Err(why) => {
                return refuse(&format!(
                    "{} ({}): {why}; nothing ran",
                    pin.file,
                    tool.as_str()
                ));
            }
        };
        let root = Trusted::check(&l.cfg.toolchain, policy)?;
        let found = root
            .child(tool.as_str(), policy)
            .ok()
            .and_then(|d| pick_version(&d.subdirs(), &version).map(|v| (d, v)))
            .and_then(|(d, v)| {
                d.child(&v, policy)
                    .and_then(|vd| vd.child("bin", policy))
                    .ok()
                    .map(|bin| (v, bin))
            });
        let Some((resolved, bin)) = found else {
            let mut o = l.outcome(
                Verdict::Refused,
                Some(REFUSED),
                &format!(
                    "the head pins {} {version} ({}), which this image does not carry under {}; \
                     nothing ran. A toolchain bump is an image rebuild: add it to {} in \
                     .container/Dockerfile and rebuild the container from the kit",
                    tool.as_str(),
                    pin.file,
                    l.cfg.toolchain.join(tool.as_str()).display(),
                    image_list(tool)
                ),
            );
            o.needs_tools = Some(format!("{} {version}", tool.as_str()));
            tools.set(tool, version);
            return Ok(Err(Box::new(o)));
        };
        tools.set(tool, resolved);
        dirs.push(bin);
    }
    if profile.needs(land::Need::Postgres) {
        let found = Trusted::check(&l.cfg.postgres_root, policy)
            .ok()
            .and_then(|root| {
                let major = root
                    .subdirs()
                    .into_iter()
                    .filter(|m| {
                        !m.is_empty() && m.len() <= 4 && m.bytes().all(|b| b.is_ascii_digit())
                    })
                    .max_by_key(|m| m.parse::<u32>().unwrap_or(0))?;
                let bin = root.child(&major, policy).ok()?.child("bin", policy).ok()?;
                ["initdb", "pg_ctl", "postgres"]
                    .iter()
                    .all(|p| bin.child(p, policy).is_ok())
                    .then_some((major, bin))
            });
        let Some((major, bin)) = found else {
            let mut o = l.outcome(
                Verdict::Refused,
                Some(REFUSED),
                &format!(
                    "the land profile needs postgres, and this image carries no root-owned initdb, \
                     pg_ctl and postgres under {}/<major>/bin; nothing ran. Rebuild the container \
                     from the kit",
                    l.cfg.postgres_root.display()
                ),
            );
            o.needs_tools = Some("postgres".to_owned());
            return Ok(Err(Box::new(o)));
        };
        tools.postgres = Some(major);
        dirs.push(bin);
    }
    Ok(Ok(dirs))
}

/// The Dockerfile list a missing `tool` is added to.
const fn image_list(tool: Tool) -> &'static str {
    match tool {
        Tool::Ruby => "JKB_LAND_RUBIES",
        Tool::Node => "JKB_LAND_NODES",
        Tool::Pnpm => "JKB_LAND_PNPMS",
    }
}

/// Of the versions the image `carries` (its tool directory's entries), the one `wanted` names: itself
/// when it is an exact release, and for a bare major (`20`) the highest `20.y.z`. Entries that are
/// not exact releases are never picked.
#[must_use]
pub fn pick_version(carries: &[String], wanted: &str) -> Option<String> {
    let nums = |v: &str| -> Option<Vec<u32>> {
        exact_version(v).then(|| v.split('.').filter_map(|p| p.parse().ok()).collect())
    };
    if exact_version(wanted) {
        return carries.iter().find(|c| c.as_str() == wanted).cloned();
    }
    let major: u32 = wanted
        .parse()
        .ok()
        .filter(|_| !wanted.is_empty() && wanted.len() <= 4)?;
    carries
        .iter()
        .filter_map(|c| nums(c).map(|n| (n, c)))
        .filter(|(n, _)| n.first() == Some(&major))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, c)| c.clone())
}

/// The version of `tool` the pin file `name` (its file name) holding `text` names, checked: Ruby and
/// pnpm need an exact `x.y.z`; Node takes `x` or `x.y.z`. The formats: `.ruby-version` (an optional
/// `ruby-` prefix), `mise.toml` (its `[tools]` table), `.tool-versions` (a `<tool> <version>` line),
/// `.node-version` and `.nvmrc` (an optional `v`), and `package.json` (`packageManager:
/// "pnpm@x.y.z[+hash]"`).
///
/// # Errors
/// Why it names none this gate accepts, for the refusal.
pub fn pin_version(tool: Tool, name: &str, text: &str) -> Result<String, String> {
    let raw = match name {
        ".ruby-version" => {
            first_line(text).map(|l| l.strip_prefix("ruby-").unwrap_or(l).to_owned())
        }
        ".node-version" | ".nvmrc" => {
            first_line(text).map(|l| l.strip_prefix('v').unwrap_or(l).to_owned())
        }
        "mise.toml" => mise_tool(text, tool.as_str()),
        ".tool-versions" => tool_versions(text, tool.as_str()),
        "package.json" => package_manager_pnpm(text),
        other => return Err(format!("`{other}` is not a pin file this gate reads")),
    };
    let Some(v) = raw else {
        return Err(format!("names no {} version", tool.as_str()));
    };
    let ok = match tool {
        Tool::Ruby | Tool::Pnpm => exact_version(&v),
        Tool::Node => {
            exact_version(&v)
                || (!v.is_empty() && v.len() <= 4 && v.bytes().all(|b| b.is_ascii_digit()))
        }
    };
    if ok {
        Ok(v)
    } else {
        Err(format!(
            "names {} {}, not {}",
            tool.as_str(),
            land::clip(&v),
            if tool == Tool::Node {
                "a major or an exact release (x or x.y.z)"
            } else {
                "an exact release (x.y.z)"
            }
        ))
    }
}

/// The first non-empty, non-comment line of `text`, trimmed.
fn first_line(text: &str) -> Option<&str> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .find(|l| !l.is_empty())
}

/// `<tool> = "<v>"` (or a one-element array) in a `mise.toml`'s `[tools]` table.
fn mise_tool(text: &str, tool: &str) -> Option<String> {
    let mut in_tools = false;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_tools = line == "[tools]";
            continue;
        }
        if !in_tools {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim().trim_matches('"') != tool {
            continue;
        }
        let v = v.trim();
        let v = v
            .strip_prefix('[')
            .and_then(|v| v.strip_suffix(']'))
            .unwrap_or(v)
            .trim();
        return Some(v.trim_matches('"').trim_matches('\'').to_owned());
    }
    None
}

/// The version on a `.tool-versions` line `<tool> <version> [fallbacks]`.
fn tool_versions(text: &str, tool: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut words = line.split('#').next().unwrap_or("").split_whitespace();
        (words.next() == Some(tool))
            .then(|| words.next().map(str::to_owned))
            .flatten()
    })
}

/// The pnpm version in a `package.json`'s `packageManager` (`pnpm@x.y.z`, an optional `+<hash>`).
fn package_manager_pnpm(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let pm = v.get("packageManager")?.as_str()?;
    let rest = pm.strip_prefix("pnpm@")?;
    Some(rest.split('+').next().unwrap_or(rest).to_owned())
}

/// The `channel = "<x>"` of a `rust-toolchain.toml`'s `[toolchain]` table: read by line, and checked by
/// [`exact_version`] after, so a value this does not understand is refused rather than guessed at.
#[must_use]
pub fn rust_channel(text: &str) -> Option<String> {
    let mut in_toolchain = false;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_toolchain = line == "[toolchain]";
            continue;
        }
        if !in_toolchain {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == "channel" {
                let v = v.trim();
                return Some(
                    v.strip_prefix('"')
                        .and_then(|v| v.strip_suffix('"'))
                        .unwrap_or(v)
                        .to_owned(),
                );
            }
        }
    }
    None
}

/// Whether `v` is an exact release version: three dot-separated numbers, nothing else.
#[must_use]
pub fn exact_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit()))
}

enum Ended {
    Exited(i64),
    TimedOut,
    Gone,
}

/// The first `merge-queue: graft <PRE> <GRAFT>` line in `line`, when it is one.
#[must_use]
pub fn graft_line(line: &str) -> Option<(String, String)> {
    let rest = line.trim_end().strip_prefix("merge-queue: graft ")?;
    let mut parts = rest.split(' ');
    let (pre, graft) = (parts.next()?, parts.next()?);
    (parts.next().is_none() && hex(pre) && hex(graft)).then(|| (pre.to_owned(), graft.to_owned()))
}

/// Run the gate jail to its end, streaming its output to the log and the runner; the FIRST graft line
/// is kept, and none after it is read.
fn run_jail(
    l: &mut Landing<'_>,
    spec: &jail::JailSpec<'_>,
    timeout: Duration,
) -> Result<(Ended, Option<(String, String)>)> {
    use std::os::unix::process::ExitStatusExt as _;
    let mut sp = spec.command(&l.cfg.launcher)?;
    let (reader, writer) = std::io::pipe()?;
    sp.stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let mut child = sp.spawn().context("starting the gate jail")?;
    drop(sp);
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let pump = std::thread::spawn(move || {
        let mut r = BufReader::new(reader);
        loop {
            let mut line = Vec::new();
            match r.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let deadline = Instant::now() + timeout;
    let mut graft = None;
    let mut timed_out = false;
    let handle = |l: &mut Landing<'_>, bytes: &[u8], graft: &mut Option<(String, String)>| {
        if graft.is_none() {
            *graft = graft_line(&String::from_utf8_lossy(bytes));
        }
        l.emit(bytes);
    };
    let status = loop {
        if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(200)) {
            handle(l, &bytes, &mut graft);
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if l.gone || (!timed_out && Instant::now() >= deadline) {
            timed_out = !l.gone;
            let _ = child.kill();
        }
    };
    let _ = pump.join();
    while let Ok(bytes) = rx.try_recv() {
        handle(l, &bytes, &mut graft);
    }
    if l.gone {
        return Ok((Ended::Gone, None));
    }
    if timed_out {
        return Ok((Ended::TimedOut, None));
    }
    Ok((
        match (status.code(), status.signal()) {
            (Some(c), _) => Ended::Exited(i64::from(c)),
            (None, Some(sig)) => Ended::Exited(128 + i64::from(sig)),
            (None, None) => Ended::Exited(-1),
        },
        graft,
    ))
}

/// Why `git index-pack` did not index a pack of `bytes` bytes (when the gate counted them), in its
/// own words: the last `fatal:` or `error:` line of its stderr (else its first line, else its exit
/// code), or the signal that killed it. The one text both of the gate's index-packs report.
#[must_use]
pub fn index_failure(
    status: std::process::ExitStatus,
    stderr: &[u8],
    bytes: Option<u64>,
) -> String {
    use std::os::unix::process::ExitStatusExt as _;
    if let Some(sig) = status.signal() {
        let after = bytes.map_or_else(String::new, |n| format!(" after {n} bytes"));
        return format!(
            "git index-pack was killed by signal {sig} ({}; SIGKILL under load is usually the \
             out-of-memory killer){after}",
            signal_name(sig)
        );
    }
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let reason = lines
        .iter()
        .rev()
        .find(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .or_else(|| lines.first())
        .map_or_else(
            || {
                status.code().map_or_else(
                    || "git index-pack failed".to_owned(),
                    |c| format!("git index-pack exited {c}"),
                )
            },
            |l| (*l).to_owned(),
        );
    match bytes {
        Some(n) => format!("the pack ({n} bytes) did not index: {reason}"),
        None => format!("the pack did not index: {reason}"),
    }
}

/// A signal's name, for the ones a killed `git` is likely to have met.
fn signal_name(sig: i32) -> &'static str {
    match sig {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        6 => "SIGABRT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        24 => "SIGXCPU",
        25 => "SIGXFSZ",
        _ => "another signal",
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::{ExitStatus, Output};

    use super::index_with_retry;

    /// The `Output` of a run that ended with the raw wait status `raw`.
    fn output(raw: i32, stderr: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(raw),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    /// `index_with_retry` over the runs `ends`, one per call, and how many it made.
    fn retry(ends: Vec<std::io::Result<Output>>) -> (anyhow::Result<Option<ExitStatus>>, usize) {
        let calls = Cell::new(0);
        let mut ends = ends.into_iter();
        let r = index_with_retry(Some(64), || {
            calls.set(calls.get() + 1);
            ends.next()
                .expect("index_with_retry ran index-pack more often than expected")
        });
        (r, calls.get())
    }

    #[test]
    fn a_signal_death_is_retried_once_and_a_retry_that_indexes_is_ok() {
        let (r, calls) = retry(vec![Ok(output(9, "")), Ok(output(0, ""))]);
        assert_eq!(r.unwrap(), Some(ExitStatus::from_raw(9)));
        assert_eq!(calls, 2);
    }

    #[test]
    fn an_exit_is_git_s_verdict_and_never_retried() {
        let (r, calls) = retry(vec![Ok(output(128 << 8, "")), Ok(output(0, ""))]);
        let why = format!("{:#}", r.unwrap_err());
        assert!(why.contains("exited 128"), "{why}");
        assert!(!why.contains("after a retry"), "{why}");
        assert_eq!(calls, 1);
        // With git's own words, those are what it names.
        let (r, calls) = retry(vec![Ok(output(
            128 << 8,
            "fatal: pack signature mismatch\n",
        ))]);
        let why = format!("{:#}", r.unwrap_err());
        assert!(why.contains("fatal: pack signature mismatch"), "{why}");
        assert_eq!(calls, 1);
    }

    #[test]
    fn two_signal_deaths_spend_the_retry_and_name_both() {
        let (r, calls) = retry(vec![
            Ok(output(9, "")),
            Ok(output(9, "")),
            Ok(output(0, "")),
        ]);
        let why = format!("{:#}", r.unwrap_err());
        assert!(why.contains("killed by signal 9"), "{why}");
        assert!(why.contains("after a retry"), "{why}");
        assert_eq!(calls, 2);
        // A retry that ends in an exit names the exit, and the first run's signal.
        let (r, calls) = retry(vec![Ok(output(15, "")), Ok(output(1 << 8, ""))]);
        let why = format!("{:#}", r.unwrap_err());
        assert!(why.contains("exited 1"), "{why}");
        assert!(why.contains("after a retry"), "{why}");
        assert!(why.contains("signal 15, SIGTERM"), "{why}");
        assert_eq!(calls, 2);
    }

    #[test]
    fn a_run_that_cannot_start_is_not_retried() {
        let (r, calls) = retry(vec![
            Err(std::io::Error::other("no such program")),
            Ok(output(0, "")),
        ]);
        let why = format!("{:#}", r.unwrap_err());
        assert!(why.contains("running git index-pack"), "{why}");
        assert!(why.contains("no such program"), "{why}");
        assert_eq!(calls, 1);
    }
}
