//! Every jail the land runner and the land gate build, from one function ([`plan`]) and one mount type
//! ([`Bind`]), and every program either of them starts outside a jail ([`crate::git::host_git`], [`gate_command`],
//! and the firewall raise, [`firewall_command`]).
//!
//! Four kinds ([`JailKind`]):
//! - the GATE jail (by the gate, uid `jkb-land`): jkb's merge queue over the land clone — with the
//!   container's network for a `jkb` land profile, and with NONE (loopback only) for a `command` or
//!   `none` profile ([`GateProfile`]);
//! - the FETCH jail (by the gate, before a `command` profile's gate jail): jkb's own fetch script over
//!   the declared lockfiles alone, the network bounded by the egress firewall, the object store
//!   read-only and only its scratch directory and the dependency caches writable;
//! - the EXPORT jail (by the gate): `pack-objects` over the gate-written clone, read-only, no network —
//!   so even reading gate-written git state never happens outside a jail;
//! - the REPO jail (by the runner, uid `vscode`): every git command the runner runs in the real
//!   repository, binding only that repository (and the one worktree holding the staging branch) by
//!   descriptor.
//!
//! A bind source is a [`Trusted`] path or the [`RepoFd`]; there is no constructor from a string, so a
//! source that skipped [`Trusted::check`] does not compile. Paths are bound at their own names, so no
//! jail needs a mount point of its own on the read-only root. The environment is built from an
//! allowlist, never inherited.

use std::os::fd::{AsRawFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use jkb_land_host::Host;

use jkb_types::exec::land::Fetch;

use crate::git::{Branch, Oid};
use crate::trust::{RepoFd, Trusted, LAND_AREA, TOOLCHAIN};

/// Where `bwrap` may be: fixed root-owned paths, never a `PATH` lookup (`~/.local/bin` and
/// `~/.cargo/bin` are writable from the sandbox).
pub const BWRAP: &[&str] = &["/usr/bin/bwrap", "/usr/local/bin/bwrap"];

/// The directories a land runner's own spawns are looked up in: root's system directories, never the
/// image's `PATH`, which starts with `~/.local/bin` and `~/.cargo/bin` — both writable from the agent
/// sandbox.
pub const SYSTEM_PATH: &[&str] = &[
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
];

/// The pinned binary the gate runs as (`$JKB_HOOK_BIN`), the one program the sudoers rule lets the
/// runner start as `jkb-land`.
pub const PINNED_JKB: &str = "/usr/local/lib/jkb-hook/jkb";

/// The container's root-owned egress firewall script, the one program the image's second sudoers rule
/// (`.container/Dockerfile`, `/etc/sudoers.d/init-firewall`) lets the runner start as root — and only
/// with no argument at all.
pub const INIT_FIREWALL: &str = "/usr/local/bin/init-firewall.sh";

/// Who the commits the queue's graft writes are committed by.
pub const COMMITTER: (&str, &str) = ("jkb merge-queue", "merge-queue@jkb.invalid");

/// The linker flags the image sets for both triples (the Dockerfile's `CARGO_TARGET_*_RUSTFLAGS`):
/// spelled here because `sudo` resets the gate's environment, and a value inherited from anywhere could
/// name a linker an agent wrote. `check-config.sh` holds the two to one value.
pub const LLD_RUSTFLAGS: &str = "-C link-arg=-fuse-ld=lld";

/// Where the image keeps the gate's Electron, under the toolchain root: root-owned, checksum-pinned at
/// image build, one version (a bump is a rebuild). The Dockerfile's `ENV JKB_ELECTRON_BINARY` names the
/// same file, and `check-config.sh` holds the two together.
pub const ELECTRON_IN_TOOLCHAIN: &str = "electron/dist/electron";

/// What the agent's sandbox can write, named explicitly: the second, list-based check the invariant
/// test runs beside [`Trusted::check`].
#[cfg_attr(not(test), allow(dead_code))]
pub const AGENT_WRITABLE: &[&str] = &["/home", "/tmp", "/var/tmp", "/run/jkb", "/dev/shm"];

/// [`SYSTEM_PATH`] as a `PATH` value, keeping only the directories this user cannot write — owned by
/// another user and writable by no group or other.
#[must_use]
pub fn system_path() -> String {
    use std::os::unix::fs::MetadataExt as _;
    let me = rustix::process::geteuid().as_raw();
    SYSTEM_PATH
        .iter()
        .filter(|d| {
            std::fs::metadata(d).is_ok_and(|m| m.is_dir() && m.uid() != me && m.mode() & 0o022 == 0)
        })
        .copied()
        .collect::<Vec<_>>()
        .join(":")
}

/// The [`BWRAP`] paths that are executable files here.
#[must_use]
pub fn installed_bwraps() -> Vec<PathBuf> {
    BWRAP.iter().filter_map(|b| find_bwrap(&[b])).collect()
}

/// The first of `candidates` that is an executable file.
fn find_bwrap(candidates: &[&str]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    candidates.iter().map(PathBuf::from).find(|p| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// One mount of a jail.
#[derive(Debug)]
pub enum Bind<'a> {
    /// A trusted path, read-only, at its own name.
    Ro(Trusted),
    /// A trusted path, writable, at its own name.
    Rw(Trusted),
    /// The real repository (or the worktree holding the staging branch), writable, by descriptor.
    Repo(&'a RepoFd),
    /// An empty tmpfs.
    Tmpfs(PathBuf),
    /// An empty directory, made inside a tmpfs.
    Dir(PathBuf),
}

/// The jail's network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Net {
    /// The container's own, bounded by its root-owned egress firewall.
    Shared,
    /// None at all.
    Isolated,
}

/// Which jail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JailKind {
    /// The merge queue over the land clone.
    Gate,
    /// jkb's fetch script over the declared lockfiles.
    Fetch,
    /// `pack-objects` over the gate-written clone.
    Export,
    /// git in the real repository.
    Repo,
}

/// A jail, as one of this module's named plans built it ([`gate`], [`export`], [`probe`], and the
/// REPO jail of [`crate::git::repo_git`]). Every field is private: a caller can start a jail, never
/// build one or change what it binds, runs, sees or reaches.
#[derive(Debug)]
pub struct JailSpec<'a> {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) kind: JailKind,
    pub(crate) binds: Vec<Bind<'a>>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) program: Vec<String>,
    pub(crate) chdir: PathBuf,
    pub(crate) net: Net,
}

/// The land area of one repository, every path in it [`Trusted`]: what the gate jail binds.
#[derive(Debug, Clone)]
pub struct RepoArea {
    /// `<area>/<repo>`.
    pub dir: Trusted,
    /// `objects.git`: the persistent object store, bound read-only.
    pub objects: Trusted,
    /// `work/`: the land clone, recreated per landing.
    pub work: Trusted,
    /// `target/`: `CARGO_TARGET_DIR`.
    pub target: Trusted,
    /// `cargo/`: `CARGO_HOME` (registry and git caches; its `bin/` never on `PATH`).
    pub cargo: Trusted,
    /// `pnpm-store/`.
    pub pnpm_store: Trusted,
    /// `gems/`: the `.gem` files the fetch jail downloads (`BUNDLE_CACHE_PATH`); read-only to the gate.
    pub gems: Trusted,
    /// `bundle/`: the gems `prepare` installs (`BUNDLE_PATH`); never bound into the fetch jail.
    pub bundle: Trusted,
    /// `fetch/<id>/`: the fetch jail's scratch (the exported lockfiles), removed after.
    pub fetch: Trusted,
    /// `cache/`: `XDG_CACHE_HOME`, holding the queue's lock and logs (`jkb/merge-queue`).
    pub cache: Trusted,
    /// `cache/<id>/pnpm`: pnpm's `cache-dir` (registry metadata and `lockfile-verified.jsonl`),
    /// written by this landing's fetch jail and read by its gate; inside `cache/<id>`, so never
    /// carried.
    pub pnpm_cache: Trusted,
}

/// What a gate jail gates with: the repository's land profile, as the gate resolved it. It decides
/// the gate jail's network, its binds beyond today's and its environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateProfile {
    /// jkb's own queue steps: today's jail, byte for byte — the container's network, the Rust
    /// toolchain first on `PATH`, the Electron and LLD variables.
    Jkb,
    /// The repository's stored gate, run OFFLINE (loopback only) after the fetch jail.
    Command {
        /// The resolved tool directories (`<toolchain>/<tool>/<version>/bin`, and `PostgreSQL`'s
        /// `bin` when the profile needs it), first on `PATH`, in this order.
        path: Vec<Trusted>,
        /// The stored gate (`MQ_GATE_CMD`).
        command: String,
        /// The bundler directories the queue's `prepare` step installs (`MQ_PREPARE`).
        bundler: Vec<String>,
    },
    /// No gate at all: the graft only, landed UNVERIFIED (`MQ_KIND=none`), with no network.
    Ungated,
}

impl GateProfile {
    /// The network a gate jail of this profile gets: the container's for jkb's own queue, none for
    /// the others.
    #[must_use]
    pub const fn net(&self) -> Net {
        match self {
            Self::Jkb => Net::Shared,
            Self::Command { .. } | Self::Ungated => Net::Isolated,
        }
    }
}

/// What a fetch jail runs, beyond its area.
#[derive(Debug, Clone)]
pub struct FetchRun {
    /// The fetch script's copy, 0444, in the area.
    pub script: Trusted,
    /// The staging branch's tip: its lockfiles are fetched too.
    pub pre: Oid,
    /// The head admitted.
    pub head: Oid,
    /// The declared fetchers (validated by `LandProfile::parse`).
    pub fetch: Vec<Fetch>,
    /// The resolved tool directories, first on `PATH`.
    pub path: Vec<Trusted>,
}

/// What a gate jail runs, beyond its area.
#[derive(Debug, Clone)]
pub struct GateRun {
    /// The queue's copy, 0444.
    pub script: Trusted,
    /// The branch to land.
    pub branch: Branch,
    /// The staging branch.
    pub onto: Branch,
    /// The head admitted.
    pub head: Oid,
    /// The gate the queue runs: the daemon's, written on the landing at admission.
    pub gate: jkb_types::Gate,
    /// The root-owned toolchain directory ([`TOOLCHAIN`] in the image).
    pub toolchain: Trusted,
    /// The land profile it gates with.
    pub profile: GateProfile,
}

/// What to build a jail for: this crate's, behind the named plans.
#[derive(Debug)]
pub(crate) enum Plan<'a> {
    /// The merge queue over the land clone.
    Gate {
        /// Its area.
        area: &'a RepoArea,
        /// What it runs.
        run: &'a GateRun,
    },
    /// jkb's fetch script over the declared lockfiles.
    Fetch {
        /// Its area.
        area: &'a RepoArea,
        /// What it runs.
        run: &'a FetchRun,
    },
    /// `pack-objects` of `revs` (on stdin) out of the land clone.
    Export {
        /// Its area.
        area: &'a RepoArea,
    },
    /// git `args` in the real repository, with `worktree` bound beside it.
    Repo {
        /// The repository.
        repo: &'a RepoFd,
        /// The worktree holding the staging branch, when one does and it lies outside the repository.
        worktree: Option<&'a RepoFd>,
        /// The directory git runs in: the repository's or the worktree's path.
        dir: PathBuf,
        /// git's arguments, as `git::RepoOp` and the audit build them, after the hardening flags.
        args: Vec<String>,
        /// Whether those arguments go to git in `dir`, or to the rehearsal's import script.
        runs: RepoRuns,
    },
}

/// What a REPO jail runs. Either way the jail is the same: the same binds, environment and network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepoRuns {
    /// `git -C <dir> <args>`.
    Git,
    /// `/bin/sh -c` [`crate::git::IMPORT_SH`], with `<dir>` and then `args` (the hardening flags) as
    /// its arguments: fast-import into a repository in the jail's own `/tmp`, then its objects into
    /// `dir` by `index-pack` ([`crate::git::RepoOp::FastImport`]).
    PrivateImport,
}

fn s(p: &Path) -> String {
    p.display().to_string()
}

/// What every jail hides behind an empty tmpfs: the whole home directory (the credential, `~/.jkb`,
/// the harness's configuration, every repository), `/run` (the runner's locks, the namespace marker),
/// `/var/tmp`, and the land area itself — so a jail sees of it exactly what it binds back.
fn hidden() -> Vec<Bind<'static>> {
    let area_root = Path::new(LAND_AREA);
    let mut out: Vec<Bind<'static>> = ["/home", "/run", "/var/tmp"]
        .iter()
        .map(|p| Bind::Tmpfs(PathBuf::from(p)))
        .collect();
    // In the image the area is under `/var/lib`, outside the three above; a test's area lies wherever
    // its temporary directory does.
    if !["/home", "/run", "/var/tmp"]
        .iter()
        .any(|h| area_root.starts_with(h))
    {
        out.push(Bind::Tmpfs(area_root.to_owned()));
    }
    out
}

/// The gate jail: jkb's merge queue (`run.script`) over the land clone, with the area's caches
/// writable, the object store and the script read-only, and the toolchain on `PATH`.
///
/// # Errors
/// The script is not in the area.
pub fn gate<'a>(area: &'a RepoArea, run: &'a GateRun) -> anyhow::Result<JailSpec<'a>> {
    plan(Plan::Gate { area, run })
}

/// The fetch jail: jkb's fetch script (`run.script`) over the declared lockfiles of the base and the
/// head, the object store and the script read-only, the scratch directory, the gems cache, the pnpm
/// store and this landing's pnpm cache writable — never `bundle/`, the land clone or the build
/// caches — and the container's network, bounded by its egress firewall.
///
/// # Errors
/// The script or the scratch directory is not in the area.
pub fn fetch<'a>(area: &'a RepoArea, run: &'a FetchRun) -> anyhow::Result<JailSpec<'a>> {
    plan(Plan::Fetch { area, run })
}

/// The export jail: `pack-objects --stdout --revs` (revisions on stdin) over the gate-written clone,
/// read-only, with no network.
#[must_use]
pub fn export(area: &RepoArea) -> JailSpec<'_> {
    // An export plan has no fallible check.
    plan(Plan::Export { area }).unwrap_or_else(|_| unreachable!())
}

/// THE function that builds every jail.
///
/// # Errors
/// A plan whose paths do not fit its kind (a gate run's script outside its area).
pub(crate) fn plan(what: Plan<'_>) -> anyhow::Result<JailSpec<'_>> {
    Ok(match what {
        Plan::Gate { area, run } => {
            anyhow::ensure!(
                run.script.path().starts_with(area.dir.path()),
                "the queue's copy {} is not in the land area {}",
                run.script.path().display(),
                area.dir.path().display()
            );
            JailSpec {
                kind: JailKind::Gate,
                binds: gate_binds(area, run),
                env: gate_env(area, run),
                program: vec![
                    GATE_SHELL.to_owned(),
                    s(run.script.path()),
                    "--gate".to_owned(),
                    run.gate.as_str().to_owned(),
                    run.branch.name().to_owned(),
                    run.onto.name().to_owned(),
                    s(area.work.path()),
                ],
                chdir: area.work.path().to_owned(),
                net: if run.gate == jkb_types::Gate::Recorded {
                    Net::Isolated
                } else {
                    run.profile.net()
                },
            }
        }
        Plan::Fetch { area, run } => fetch_plan(area, run)?,
        Plan::Export { area } => {
            let mut binds = hidden();
            binds.push(Bind::Ro(area.work.clone()));
            binds.push(Bind::Ro(area.objects.clone()));
            JailSpec {
                kind: JailKind::Export,
                binds,
                env: plain_env("/tmp"),
                program: std::iter::once("git")
                    .chain(crate::git::HARDENING.iter().copied())
                    .chain(["pack-objects", "--stdout", "--revs", "-q"])
                    .map(str::to_owned)
                    .collect(),
                chdir: area.work.path().to_owned(),
                net: Net::Isolated,
            }
        }
        Plan::Repo {
            repo,
            worktree,
            dir,
            args,
            runs,
        } => {
            anyhow::ensure!(
                dir.starts_with(repo.path()) || worktree.is_some_and(|w| dir.starts_with(w.path())),
                "git would run in {}, which this jail does not bind",
                dir.display()
            );
            let mut binds = hidden();
            binds.push(Bind::Repo(repo));
            if let Some(w) = worktree {
                if !w.path().starts_with(repo.path()) {
                    binds.push(Bind::Repo(w));
                }
            }
            let mut program = match runs {
                RepoRuns::Git => vec!["git".to_owned(), "-C".to_owned(), s(&dir)],
                RepoRuns::PrivateImport => vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    crate::git::IMPORT_SH.to_owned(),
                    "jkb-rehearsal-import".to_owned(),
                    s(&dir),
                ],
            };
            program.extend(args);
            let mut env = plain_env("/nonexistent");
            if let Some(parent) = dir.parent() {
                env.push(("GIT_CEILING_DIRECTORIES".to_owned(), s(parent)));
            }
            JailSpec {
                kind: JailKind::Repo,
                binds,
                env,
                program,
                chdir: dir,
                net: Net::Isolated,
            }
        }
    })
}

/// [`plan`]'s gate binds: today's, and for a `command` or `none` profile the gems read-only and the
/// installed gems writable.
fn gate_binds<'a>(area: &RepoArea, run: &GateRun) -> Vec<Bind<'a>> {
    let mut binds = gate_shaped();
    for rw in [
        &area.work,
        &area.target,
        &area.cargo,
        &area.pnpm_store,
        &area.cache,
    ] {
        binds.push(Bind::Rw(rw.clone()));
    }
    binds.push(Bind::Ro(area.objects.clone()));
    binds.push(Bind::Ro(run.script.clone()));
    if run.profile != GateProfile::Jkb {
        // Written only by the fetch jail, which runs no candidate code.
        binds.push(Bind::Ro(area.gems.clone()));
        binds.push(Bind::Rw(area.bundle.clone()));
    }
    binds
}

/// [`plan`]'s fetch arm: what [`fetch`] builds.
fn fetch_plan<'a>(area: &'a RepoArea, run: &'a FetchRun) -> anyhow::Result<JailSpec<'a>> {
    for (what, p) in [
        ("fetch script", &run.script),
        ("fetch directory", &area.fetch),
        ("pnpm cache", &area.pnpm_cache),
    ] {
        anyhow::ensure!(
            p.path().starts_with(area.dir.path()),
            "the {what} {} is not in the land area {}",
            p.path().display(),
            area.dir.path().display()
        );
    }
    let mut binds = gate_shaped();
    binds.push(Bind::Ro(area.objects.clone()));
    binds.push(Bind::Ro(run.script.clone()));
    for rw in [&area.fetch, &area.gems, &area.pnpm_store, &area.pnpm_cache] {
        binds.push(Bind::Rw(rw.clone()));
    }
    Ok(JailSpec {
        kind: JailKind::Fetch,
        binds,
        env: fetch_env(area, run),
        program: vec![
            GATE_SHELL.to_owned(),
            s(run.script.path()),
            s(area.objects.path()),
            s(area.fetch.path()),
            run.pre.as_str().to_owned(),
            run.head.as_str().to_owned(),
        ],
        chdir: area.fetch.path().to_owned(),
        net: Net::Shared,
    })
}

/// The environment of a jail that runs only git: root's directories, no home, no global config.
fn plain_env(home: &str) -> Vec<(String, String)> {
    vec![
        ("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned()),
        ("HOME".to_owned(), home.to_owned()),
        ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned()),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
        ("GIT_NO_REPLACE_OBJECTS".to_owned(), "1".to_owned()),
        ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
    ]
}

/// What a probe jail asks — `jkb exec land-runner --jail-check` and the runner's start check. Each is
/// a gate-shaped jail (the home directory, `/run`, `/var/tmp` and the land area hidden; the
/// container's network) running one fixed program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// `/bin/true`: whether a jail starts at all.
    Starts,
    /// `unshare -U /bin/true`: whether a nested user namespace can be made (Chromium's sandbox).
    UserNamespace,
    /// `cat /etc/hostname`: a read every jail can make, the control for [`Probe::ReadsCredential`].
    Control,
    /// Whether the jail can read the container credential — what `verify.sh` asks. One byte is read
    /// and thrown away inside the jail, so nothing of the file can reach the caller: the exit status is
    /// the only answer. No path is the caller's.
    ReadsCredential,
    /// `test -e /home/vscode`: whether the home directory is visible at all.
    SeesHome,
    /// The image's Electron opening a sandboxed window on an Xvfb display ([`UI_CHECK_SH`]).
    Ui,
    /// In a gate-shaped jail with NO network (a `command` profile's gate jail): a listener on
    /// `127.0.0.1` accepts a connection from the same jail ([`LOOPBACK_CHECK`]).
    Loopback,
    /// In that same no-network jail: a TCP connection to an allowlisted registry fails
    /// ([`REACH_CHECK`], inverted). Its control is [`Probe::Reaches`].
    NoNetwork,
    /// In a gate-shaped jail WITH the container's network: the same connection succeeds — the control
    /// that makes [`Probe::NoNetwork`] mean something.
    Reaches,
    /// In the no-network jail: the image's `PostgreSQL` makes a cluster, starts it on `127.0.0.1` with
    /// no unix socket, and stops it, as a non-root user ([`POSTGRES_CHECK_SH`]).
    Postgres,
}

/// What [`Probe::Loopback`] runs (`perl`, which Debian's essential `perl-base` carries): listen on
/// `127.0.0.1`, connect to it, accept; exit 0 only when all three worked.
pub const LOOPBACK_CHECK: &str = "use IO::Socket::INET; \
my $l = IO::Socket::INET->new(LocalAddr => '127.0.0.1', LocalPort => 0, Listen => 1) or exit 2; \
my $c = IO::Socket::INET->new(PeerAddr => '127.0.0.1', PeerPort => $l->sockport, Timeout => 5) or exit 3; \
$l->accept or exit 4; exit 0";

/// The host [`Probe::NoNetwork`] and [`Probe::Reaches`] try: allowlisted by the egress firewall for
/// the fetch jail, so the shared network reaches it and the no-network jail must not.
pub const REACH_HOST: &str = "registry.npmjs.org:443";

/// What [`Probe::NoNetwork`] and [`Probe::Reaches`] run: exit 0 when a TCP connection to
/// [`REACH_HOST`] opens within ten seconds, 1 when it does not.
pub const REACH_CHECK: &str = "use IO::Socket::INET; \
IO::Socket::INET->new(PeerAddr => $ARGV[0], Timeout => 10) ? exit 0 : exit 1";

/// The script [`Probe::Postgres`] runs ([`GATE_SHELL`]): the newest `/usr/lib/postgresql/<major>/bin`,
/// then `initdb`, `pg_ctl start` on `127.0.0.1` with `unix_socket_directories=''`, and `pg_ctl
/// stop`. One line: `ok`, `no-postgres`, or `failed: <step>: <the tail of its output>`.
pub const POSTGRES_CHECK_SH: &str = r#"
bin="$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -n 1)"
for p in initdb pg_ctl postgres; do [ -x "$bin/$p" ] || { echo no-postgres; exit 0; }; done
t="${TMPDIR:-/tmp}/pgprobe"
failed() { printf 'failed: %s: %s\n' "$1" "$(tail -c 300 "$t.log" 2>/dev/null | tr -c '[:print:]' ' ' | tr -s ' ')"; exit 0; }
"$bin/initdb" -D "$t" -U probe --auth=trust >"$t.log" 2>&1 || failed initdb
"$bin/pg_ctl" -D "$t" -l "$t.log" -w -t 60 -o "-c listen_addresses=127.0.0.1 -c port=54398 -c unix_socket_directories=''" start >/dev/null 2>&1 || failed start
"$bin/pg_ctl" -D "$t" -m fast -w -t 60 stop >/dev/null 2>&1 || failed stop
echo ok
"#;

/// The agent's home directory in the image.
pub const AGENT_HOME: &str = "/home/vscode";

/// Where [`Probe::ReadsCredential`] looks: the container credential's path in the image, private to
/// this module (`jkb-cli` holds the same path, and `check-config.sh` holds the two equal).
const CREDENTIAL_PROBED: &str = "/home/vscode/.jkb-container/credential";

/// The Electron main script [`Probe::Ui`] runs: one window with the renderer sandbox ON, a page
/// loaded in it, and a word for what happened. Chromium aborts at start when it cannot make its
/// sandbox, so a window that loads is a sandboxed one.
pub const UI_CHECK_MAIN: &str = r#"
const { app, BrowserWindow } = require("electron");
app.whenReady().then(async () => {
  const w = new BrowserWindow({ show: false, webPreferences: { sandbox: true, contextIsolation: true } });
  await w.loadURL("data:text/html,<p>ok</p>");
  const bare = await w.webContents.executeJavaScript("typeof require === 'undefined' && typeof process === 'undefined'");
  console.log(bare ? "JKB-UI-OK" : "JKB-UI-NOSANDBOX");
  app.quit();
});
"#;

/// The shell the gate jail runs the queue with, and [`Probe::Ui`] its check: one interpreter, so the
/// probe measures the shell the ui half really has. It was `/bin/sh` for the probe — dash in the
/// image — whose `read` has no `-t` (measured 2026-12-21: `read: Illegal option -t`, status 2), so the
/// probe said `no-display` at once on every run, whatever Xvfb did.
pub const GATE_SHELL: &str = "/bin/bash";

/// The script [`Probe::Ui`] runs ([`GATE_SHELL`]) inside a gate-shaped jail: Electron present, a
/// display Xvfb bound (`-displayfd`, as `scripts/ui-gate.sh` starts it), then [`UI_CHECK_MAIN`]. Its
/// answer is one line: `ok`, `no-electron`, `no-sandbox`, or `no-display: <why>` — the step that
/// failed and, when Xvfb ran, the tail of what it wrote to stderr, flattened to printable text.
pub const UI_CHECK_SH: &str = r#"
[ -x "$JKB_ELECTRON_BINARY" ] || { echo no-electron; exit 0; }
nodisplay() { printf 'no-display: %s\n' "$(printf '%s' "$1" | tr -c '[:print:]' ' ' | tr -s ' ' | cut -c1-400)"; exit 0; }
t="${TMPDIR:-/tmp}"
command -v Xvfb >/dev/null 2>&1 || nodisplay "no Xvfb on PATH ($PATH)"
mkfifo "$t/d" || nodisplay "could not make the pipe $t/d for Xvfb's display number"
exec 8<>"$t/d"
Xvfb -displayfd 9 -nolisten tcp -screen 0 1280x800x24 9>&8 8<&- >/dev/null 2>"$t/xvfb.err" &
x=$!
n=""
read -r -t 10 n <&8 || n=""
if [ -z "$n" ]; then
  kill "$x" 2>/dev/null; wait "$x" 2>/dev/null
  nodisplay "Xvfb reported no display within 10 s; its stderr ends: $(tail -c 300 "$t/xvfb.err" 2>/dev/null)"
fi
printf '%s' "$UI_MAIN" >"$t/main.js"
out="$(DISPLAY=":$n" timeout 60 "$JKB_ELECTRON_BINARY" "$t/main.js" 2>&1)"
kill "$x" 2>/dev/null
case "$out" in *JKB-UI-OK*) echo ok ;; *) echo no-sandbox ;; esac
"#;

/// What every gate-shaped jail — the gate's own and every probe — starts from: [`hidden`], an empty
/// `/tmp/home` for `HOME`, and the jail's own writable `/dev/shm` (Chromium needs one; never the
/// container's). One list, so a probe measures the jail a landing gets.
fn gate_shaped() -> Vec<Bind<'static>> {
    let mut binds = hidden();
    binds.push(Bind::Dir(PathBuf::from("/tmp/home")));
    binds.push(Bind::Tmpfs(PathBuf::from("/dev/shm")));
    binds
}

/// The probe jail for `what`.
#[must_use]
pub fn probe(what: &Probe) -> JailSpec<'static> {
    let binds = gate_shaped();
    let mut env = vec![
        ("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned()),
        ("HOME".to_owned(), "/tmp/home".to_owned()),
    ];
    let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let program = match what {
        Probe::Starts => v(&["/bin/true"]),
        Probe::UserNamespace => v(&["/usr/bin/unshare", "-U", "/bin/true"]),
        Probe::Control => v(&["/bin/cat", "/etc/hostname"]),
        Probe::ReadsCredential => vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "head -c1 -- \"$0\" >/dev/null 2>&1".to_owned(),
            CREDENTIAL_PROBED.to_owned(),
        ],
        Probe::SeesHome => v(&["/usr/bin/test", "-e", AGENT_HOME]),
        Probe::Ui => {
            env.push((
                "JKB_ELECTRON_BINARY".to_owned(),
                s(&Path::new(TOOLCHAIN).join(ELECTRON_IN_TOOLCHAIN)),
            ));
            env.push(("UI_MAIN".to_owned(), UI_CHECK_MAIN.to_owned()));
            v(&[GATE_SHELL, "-c", UI_CHECK_SH])
        }
        Probe::Loopback => v(&["/usr/bin/perl", "-e", LOOPBACK_CHECK]),
        // Inverted: the probe succeeds when the connection does NOT open.
        Probe::NoNetwork => vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "! /usr/bin/perl -e \"$0\" \"$1\"".to_owned(),
            REACH_CHECK.to_owned(),
            REACH_HOST.to_owned(),
        ],
        Probe::Reaches => v(&["/usr/bin/perl", "-e", REACH_CHECK, REACH_HOST]),
        Probe::Postgres => v(&[GATE_SHELL, "-c", POSTGRES_CHECK_SH]),
    };
    // A `command` profile's gate jail has no network; these probes measure that jail.
    let net = match what {
        Probe::Loopback | Probe::NoNetwork | Probe::Postgres => Net::Isolated,
        _ => Net::Shared,
    };
    JailSpec {
        kind: JailKind::Gate,
        binds,
        env,
        program,
        chdir: PathBuf::from("/tmp"),
        net,
    }
}

/// Hold this process — and every process it starts outside a jail, and their children — to root's
/// directories, and to no global git config (the home directory's is agent-writable). Called first
/// by the runner's and the gate's entry points, before any thread or spawn; the runner's own code may
/// not set or remove a variable at all (its `clippy.toml`), and cannot call this: it takes the
/// binary's [`Host`], which the runner cannot make.
pub fn harden_env(_host: &Host) {
    std::env::set_var("PATH", system_path());
    std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    std::env::remove_var("XDG_CONFIG_HOME");
}

/// Which jail [`pnpm_env`] speaks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PnpmSide {
    /// The fetch jail: online, against the public registry.
    Fetch,
    /// The gate jail of a `command` or `none` profile: offline.
    Gate,
}

/// Every pnpm setting a jail gives, in both spellings: `npm_config_*` for pnpm 10, which reads only
/// those, and `pnpm_config_*` for pnpm 11, which reads no other. Both sides name the area's store,
/// never switch to another pnpm (`manage_package_manager_versions=false` is pnpm 10's name for
/// pnpm 11's `pm_on_fail=ignore`), and share this landing's pnpm cache, where pnpm 11 keeps the
/// fetch's supply-chain verdict (`lockfile-verified.jsonl`) for the offline gate. The cache is
/// named only to pnpm 11: an `npm_config_cache_dir` would move pnpm 10's metadata cache.
fn pnpm_env(area: &RepoArea, side: PnpmSide) -> Vec<(String, String)> {
    let store = s(area.pnpm_store.path());
    let mut env = vec![
        ("npm_config_store_dir".to_owned(), store.clone()),
        ("pnpm_config_store_dir".to_owned(), store),
    ];
    let (key, value) = match side {
        PnpmSide::Fetch => ("registry", "https://registry.npmjs.org/"),
        PnpmSide::Gate => ("offline", "true"),
    };
    env.push((format!("npm_config_{key}"), value.to_owned()));
    env.push((format!("pnpm_config_{key}"), value.to_owned()));
    env.push((
        "npm_config_manage_package_manager_versions".to_owned(),
        "false".to_owned(),
    ));
    env.push(("pnpm_config_pm_on_fail".to_owned(), "ignore".to_owned()));
    env.push((
        "pnpm_config_cache_dir".to_owned(),
        s(area.pnpm_cache.path()),
    ));
    env
}

/// `dirs`, then root's own directories, as a `PATH` value.
fn path_of(dirs: &[Trusted]) -> String {
    dirs.iter()
        .map(|d| s(d.path()))
        .chain([
            "/usr/local/bin".to_owned(),
            "/usr/bin".to_owned(),
            "/bin".to_owned(),
        ])
        .collect::<Vec<_>>()
        .join(":")
}

/// The fetch jail's whole environment, from an allowlist: the resolved tool directories first on
/// `PATH`, pnpm told its store, its registry and this landing's pnpm cache and never to switch to
/// another pnpm version, in both spellings ([`pnpm_env`]), no global git config, and the script
/// told what to fetch and where the gems go.
#[must_use]
pub fn fetch_env(area: &RepoArea, run: &FetchRun) -> Vec<(String, String)> {
    let mut env = vec![
        ("PATH".to_owned(), path_of(&run.path)),
        ("HOME".to_owned(), "/tmp/home".to_owned()),
    ];
    env.extend(pnpm_env(area, PnpmSide::Fetch));
    env.extend([
        ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned()),
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
        (
            "LF_FETCH".to_owned(),
            run.fetch
                .iter()
                .map(|f| format!("{}:{}", f.with.as_str(), f.dir))
                .collect::<Vec<_>>()
                .join(" "),
        ),
        ("LF_GEMS".to_owned(), s(area.gems.path())),
    ]);
    env
}

/// The gate jail's whole environment, from an allowlist: [`jkb_gate_env`] for jkb's own queue, and
/// for a `command` or `none` profile the resolved tool directories first on `PATH`, bundler and pnpm
/// pointed at the land area's caches and held offline (pnpm in both spellings, [`pnpm_env`]), and
/// the queue told the gate it runs.
#[must_use]
pub fn gate_env(area: &RepoArea, run: &GateRun) -> Vec<(String, String)> {
    let (path, kind, command, bundler) = match &run.profile {
        GateProfile::Jkb => return jkb_gate_env(area, run),
        GateProfile::Command {
            path,
            command,
            bundler,
        } => (
            path.as_slice(),
            "command",
            Some(command),
            bundler.as_slice(),
        ),
        GateProfile::Ungated => (&[][..], "none", None, &[][..]),
    };
    let mut env = vec![
        ("PATH".to_owned(), path_of(path)),
        ("HOME".to_owned(), "/tmp/home".to_owned()),
        ("XDG_CACHE_HOME".to_owned(), s(area.cache.path())),
    ];
    env.extend(pnpm_env(area, PnpmSide::Gate));
    env.extend([
        ("BUNDLE_PATH".to_owned(), s(area.bundle.path())),
        ("BUNDLE_CACHE_PATH".to_owned(), s(area.gems.path())),
        (
            "BUNDLE_USER_HOME".to_owned(),
            "/tmp/home/.bundle".to_owned(),
        ),
        ("BUNDLE_FROZEN".to_owned(), "true".to_owned()),
        ("CARGO_NET_OFFLINE".to_owned(), "true".to_owned()),
        ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned()),
        ("GIT_COMMITTER_NAME".to_owned(), COMMITTER.0.to_owned()),
        ("GIT_COMMITTER_EMAIL".to_owned(), COMMITTER.1.to_owned()),
        ("GIT_AUTHOR_NAME".to_owned(), COMMITTER.0.to_owned()),
        ("GIT_AUTHOR_EMAIL".to_owned(), COMMITTER.1.to_owned()),
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
        ("TERM".to_owned(), "dumb".to_owned()),
        ("MQ_APPROVED_HEAD".to_owned(), run.head.as_str().to_owned()),
        ("MQ_RECORDS".to_owned(), "caller".to_owned()),
        ("MQ_KIND".to_owned(), kind.to_owned()),
        ("MQ_FETCHED".to_owned(), "1".to_owned()),
        ("JKB".to_owned(), "/bin/false".to_owned()),
    ]);
    if let Some(c) = command {
        env.push(("MQ_GATE_CMD".to_owned(), c.clone()));
    }
    if !bundler.is_empty() {
        env.push((
            "MQ_PREPARE".to_owned(),
            bundler
                .iter()
                .map(|d| format!("bundler:{d}"))
                .collect::<Vec<_>>()
                .join(","),
        ));
    }
    env
}

/// The gate jail's whole environment for jkb's own queue, from an allowlist: the root-owned toolchain
/// first on `PATH`, `CARGO_HOME`'s `bin/` never on it (a binary a gate drops there does not run in a
/// later landing), the land area's caches, and the queue told jkb admitted one head and records the
/// landing itself.
fn jkb_gate_env(area: &RepoArea, run: &GateRun) -> Vec<(String, String)> {
    let tc = run.toolchain.path();
    vec![
        (
            "PATH".to_owned(),
            format!(
                "{}:/usr/local/bin:/usr/bin:/bin",
                tc.join("cargo/bin").display()
            ),
        ),
        ("HOME".to_owned(), "/tmp/home".to_owned()),
        ("RUSTUP_HOME".to_owned(), s(&tc.join("rustup"))),
        ("CARGO_HOME".to_owned(), s(area.cargo.path())),
        ("CARGO_TARGET_DIR".to_owned(), s(area.target.path())),
        // The build scripts refuse a target directory outside the pool unless told: this one is the
        // land area's, one per repository, and only the gate builds into it.
        ("JKB_ALLOW_PRIVATE_TARGET".to_owned(), "1".to_owned()),
        // The free-space floor measures a "host disk" directory, `$HOME/repos` by default, which the
        // jail cannot see (its HOME is `/tmp/home`). The gate builds only into its area, so the disk
        // to measure is the one under the area's target directory, bound into the jail above.
        ("JKB_HOST_DISK_PATH".to_owned(), s(area.target.path())),
        ("XDG_CACHE_HOME".to_owned(), s(area.cache.path())),
        ("npm_config_store_dir".to_owned(), s(area.pnpm_store.path())),
        (
            "pnpm_config_store_dir".to_owned(),
            s(area.pnpm_store.path()),
        ),
        (
            "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS".to_owned(),
            LLD_RUSTFLAGS.to_owned(),
        ),
        (
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS".to_owned(),
            LLD_RUSTFLAGS.to_owned(),
        ),
        ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned()),
        ("GIT_COMMITTER_NAME".to_owned(), COMMITTER.0.to_owned()),
        ("GIT_COMMITTER_EMAIL".to_owned(), COMMITTER.1.to_owned()),
        ("GIT_AUTHOR_NAME".to_owned(), COMMITTER.0.to_owned()),
        ("GIT_AUTHOR_EMAIL".to_owned(), COMMITTER.1.to_owned()),
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
        ("TERM".to_owned(), "dumb".to_owned()),
        // The ui half (`scripts/ui-gate.sh`): the image's Electron, never one a postinstall fetches;
        // pnpm's own store in the land area, in both spellings (pnpm 10 reads `npm_config_*`, pnpm 11
        // only `pnpm_config_*`); node-gyp against the headers the image's Node.js ships;
        // no corepack download. The queue itself sets JKB_REQUIRE_ELECTRON_SMOKE for its ui step, so a
        // queue run by hand and one run here gate the same way.
        (
            "JKB_ELECTRON_BINARY".to_owned(),
            s(&tc.join(ELECTRON_IN_TOOLCHAIN)),
        ),
        ("ELECTRON_SKIP_BINARY_DOWNLOAD".to_owned(), "1".to_owned()),
        ("npm_config_nodedir".to_owned(), "/usr".to_owned()),
        ("COREPACK_ENABLE_STRICT".to_owned(), "0".to_owned()),
        ("COREPACK_ENABLE_DOWNLOAD_PROMPT".to_owned(), "0".to_owned()),
        ("MQ_APPROVED_HEAD".to_owned(), run.head.as_str().to_owned()),
        ("MQ_RECORDS".to_owned(), "caller".to_owned()),
        // The queue calls no jkb here; were it to, nothing answers.
        ("JKB".to_owned(), "/bin/false".to_owned()),
    ]
}

/// How a jail starts: `bwrap` at one of the image's fixed paths ([`Launcher::bwrap`]), or nothing at
/// all ([`Launcher::missing`]). Opaque, so no caller can name another program to launch a jail with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launcher(How);

#[derive(Debug, Clone, PartialEq, Eq)]
enum How {
    Bwrap(PathBuf),
    Missing,
    #[cfg(any(test, feature = "testing"))]
    Direct,
}

impl Launcher {
    /// `bwrap` at the first of [`BWRAP`] installed here, if any. The binary's alone: it takes the
    /// [`Host`] the runner cannot make, so the runner runs only the launcher it is handed.
    #[must_use]
    pub fn bwrap(_host: &Host) -> Option<Self> {
        find_bwrap(BWRAP).map(|b| Self(How::Bwrap(b)))
    }

    /// No launcher: every jail refuses to start. What a runner without `bwrap` holds while it refuses
    /// every landing.
    #[must_use]
    pub const fn missing() -> Self {
        Self(How::Missing)
    }

    /// The program alone, in its directory and environment — for the end-to-end tests only, which run
    /// inside a sandbox where a nested `bwrap` cannot start (the `testing` feature).
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub const fn direct() -> Self {
        Self(How::Direct)
    }
}

/// A command ready to spawn, and the descriptors its `--bind-fd` arguments name: kept open, without
/// close-on-exec, until it is dropped — right after the spawn.
#[derive(Debug)]
pub struct Spawn {
    cmd: Command,
    _keep: Vec<OwnedFd>,
}

impl Spawn {
    /// `cmd`, its environment already built, holding no descriptors.
    pub(crate) fn of(cmd: Command) -> Self {
        Self {
            cmd,
            _keep: Vec::new(),
        }
    }

    /// Where its stdin comes from.
    pub fn stdin(&mut self, s: impl Into<Stdio>) -> &mut Self {
        self.cmd.stdin(s);
        self
    }

    /// Where its stdout goes.
    pub fn stdout(&mut self, s: impl Into<Stdio>) -> &mut Self {
        self.cmd.stdout(s);
        self
    }

    /// Where its stderr goes.
    pub fn stderr(&mut self, s: impl Into<Stdio>) -> &mut Self {
        self.cmd.stderr(s);
        self
    }

    /// Start it.
    ///
    /// # Errors
    /// The program did not start.
    pub fn spawn(&mut self) -> std::io::Result<Child> {
        self.cmd.spawn()
    }

    /// Run it to its end, collecting what it printed.
    ///
    /// # Errors
    /// The program did not start.
    pub fn output(&mut self) -> std::io::Result<Output> {
        self.cmd.output()
    }

    /// The program and its arguments, for a test to read.
    #[must_use]
    pub fn argv(&self) -> Vec<String> {
        std::iter::once(self.cmd.get_program())
            .chain(self.cmd.get_args())
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// The environment it was given (it starts from an empty one), for a test to read.
    #[must_use]
    pub fn envs(&self) -> Vec<(String, Option<String>)> {
        self.cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect()
    }
}

impl JailSpec<'_> {
    /// `bwrap`'s arguments, the program's included, with the descriptors `--bind-fd` names. Every
    /// namespace is unshared but, for the gate, the network; capabilities dropped; the jail dies with
    /// its parent and runs in a new session. The root read-only; a fresh `/dev`, `/proc` and `/tmp`;
    /// then the binds in order — the hidden areas first, so what is bound back is all a jail sees of
    /// them. The environment is set inside by `env -i` as well as cleared outside.
    ///
    /// # Errors
    /// A repository descriptor cannot be duplicated.
    pub(crate) fn argv(&self) -> std::io::Result<(Vec<String>, Vec<OwnedFd>)> {
        let mut a: Vec<String> = [
            "--die-with-parent",
            "--new-session",
            "--unshare-all",
            "--cap-drop",
            "ALL",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
        ]
        .iter()
        .map(|x| (*x).to_owned())
        .collect();
        if self.net == Net::Shared {
            a.insert(3, "--share-net".to_owned());
        }
        let mut keep = Vec::new();
        for b in &self.binds {
            match b {
                Bind::Tmpfs(p) => a.extend(["--tmpfs".to_owned(), s(p)]),
                Bind::Dir(p) => a.extend(["--dir".to_owned(), s(p)]),
                Bind::Ro(t) => a.extend(["--ro-bind".to_owned(), s(t.path()), s(t.path())]),
                Bind::Rw(t) => a.extend(["--bind".to_owned(), s(t.path()), s(t.path())]),
                Bind::Repo(r) => {
                    let fd = r.inheritable()?;
                    a.extend([
                        "--bind-fd".to_owned(),
                        fd.as_raw_fd().to_string(),
                        s(r.path()),
                    ]);
                    keep.push(fd);
                }
            }
        }
        a.extend([
            "--chdir".to_owned(),
            s(&self.chdir),
            "--".to_owned(),
            "/usr/bin/env".to_owned(),
            "-i".to_owned(),
        ]);
        a.extend(self.env.iter().map(|(k, v)| format!("{k}={v}")));
        a.extend(self.program.iter().cloned());
        Ok((a, keep))
    }

    /// The command that runs this jail the way `launcher` says.
    ///
    /// # Errors
    /// As [`JailSpec::argv`].
    pub fn command(&self, launcher: &Launcher) -> std::io::Result<Spawn> {
        match &launcher.0 {
            How::Missing => Err(std::io::Error::other(format!(
                "no bwrap at {}: a jail starts only through it",
                BWRAP.join(" or ")
            ))),
            How::Bwrap(bwrap) => {
                let (argv, keep) = self.argv()?;
                let mut cmd = Command::new(bwrap);
                cmd.env_clear().args(argv);
                Ok(Spawn { cmd, _keep: keep })
            }
            #[cfg(any(test, feature = "testing"))]
            How::Direct => {
                let mut cmd = Command::new("/usr/bin/env");
                cmd.env_clear()
                    .arg("-i")
                    .args(self.env.iter().map(|(k, v)| format!("{k}={v}")))
                    .args(&self.program)
                    .current_dir(&self.chdir);
                Ok(Spawn {
                    cmd,
                    _keep: Vec::new(),
                })
            }
        }
    }
}

/// The command that starts the land gate as `jkb-land`, its environment cleared.
#[must_use]
pub fn gate_command() -> Spawn {
    let mut c = Command::new("/usr/bin/sudo");
    c.env_clear().env("PATH", system_path()).args([
        "-n",
        "-u",
        crate::trust::GATE_USER,
        PINNED_JKB,
        "exec",
        "land-gate",
    ]);
    Spawn {
        cmd: c,
        _keep: Vec::new(),
    }
}

/// The command that re-raises the container's egress firewall as root: [`INIT_FIREWALL`] through
/// `sudo -n`, with NO further argument (the sudoers rule matches only the no-argument form; an
/// empty-string argument is refused), its environment cleared but for root's `PATH`, stdin null.
#[must_use]
pub fn firewall_command() -> Spawn {
    let mut c = Command::new("/usr/bin/sudo");
    c.env_clear()
        .env("PATH", system_path())
        .args(["-n", INIT_FIREWALL])
        .stdin(Stdio::null());
    Spawn {
        cmd: c,
        _keep: Vec::new(),
    }
}

/// `argv` as a command, its environment cleared but for root's `PATH`, stdin null: what the runner's
/// end-to-end tests run in [`firewall_command`]'s place (the `testing` feature), to drive the runner's
/// own spawn, pipe and kill of a raise with a program that cannot need `sudo`.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn test_command(argv: &[String]) -> Spawn {
    let mut c = Command::new(argv.first().map_or("/bin/false", String::as_str));
    c.env_clear()
        .env("PATH", system_path())
        .args(argv.iter().skip(1))
        .stdin(Stdio::null());
    Spawn {
        cmd: c,
        _keep: Vec::new(),
    }
}

/// The land area's root and the toolchain, as the image has them.
#[must_use]
pub fn image_roots() -> (PathBuf, PathBuf) {
    (PathBuf::from(LAND_AREA), PathBuf::from(TOOLCHAIN))
}

#[cfg(test)]
mod tests;
