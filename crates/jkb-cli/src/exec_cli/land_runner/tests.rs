//! The land runner and its gate, wired to the daemon as the binary wires them: whole landings over a
//! real repository and a `LocalBackend` — green lands, moves the staging branch to the
//! gated commit and closes the task; a red gate ejects with nothing moved; a forged outcome and a
//! planted toolchain cannot change the verdict; the cache rule; the move-in's stall and requeue.
//!
//! The whole landings run each jail's program without `bwrap` ([`Launcher::direct()`]) and the gate on a
//! thread of this process ([`GateLauncher::InProcess`]), because this suite runs inside an agent
//! sandbox, where a nested `bwrap` and `sudo` cannot start, and as one uid. So the trust checks here
//! are driven by a policy whose agent is a uid nobody is ([`TestFs`]): what `Trusted::check` refuses is
//! held by `trust::tests` over a fabricated image, and by `verify.sh` in the running one. Two
//! guarantees need the real jail and are measured only there: that a planted `refs/heads` symlink
//! resolves into the REPO jail's tmpfs, and that the gate cannot read the credential.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jkb_api::exec::ExecView;
use jkb_api::rbac::{Caller, Tickets};
use jkb_api::{Backend, LocalBackend, Request, Response};
use jkb_core::exec::land::{self, Verdict};
use jkb_core::Db;
use serde_json::{json, Value};

use jkb_land::gate::GateConfig;
use jkb_land::jail::Launcher;
use jkb_land::trust::testing::{Meta, RealFs};
use jkb_land::trust::{self, Policy, Stat};
use jkb_land::{Config, Egress, GateLauncher, InFlight, Raise, RaiseTiming, RUNNER_REFUSED};

use super::{Admitted, ApiDaemon};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = crate::exec_cli::tests::fixture_git(dir, args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn write_exec(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The real filesystem, its group and other write bits read as clear — so a test's temporary
/// directory, under the world-writable `/tmp`, can stand in for the land area. Symlinks and owners are
/// the real ones; with `strict`, so are the modes from that directory down ([`E2e::strict_modes`]).
struct TestFs {
    strict: Option<PathBuf>,
}

impl jkb_land::trust::testing::Sealed for TestFs {}

impl Meta for TestFs {
    fn lstat(&self, path: &Path) -> io::Result<Stat> {
        let s = RealFs.lstat(path)?;
        if self.strict.as_ref().is_some_and(|d| path.starts_with(d)) {
            return Ok(s);
        }
        Ok(Stat {
            mode: s.mode & !0o022,
            ..s
        })
    }
    fn acl(&self, _: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// A policy whose agent is a uid nobody here is, trusting `root` alone.
fn test_policy(root: &Path) -> Policy {
    Policy::custom(
        u32::MAX - 7,
        vec![root.to_owned()],
        Arc::new(TestFs { strict: None }),
    )
}

// ---- the pieces ---------------------------------------------------------------------------------

/// The variable that makes [`path_child`] act; unset, it does nothing.
const PATH_CHILD: &str = "JKB_TEST_LAND_RUNNER_PATH_CHILD";

/// The child of [`a_stub_git_first_on_the_inherited_path_never_runs`]: with `hardened`, it holds itself
/// to the runner's environment (the entries' [`super::enter`], which hardens it), then asks git what
/// the runner's audit asks.
#[test]
#[ignore = "run only as the child of a_stub_git_first_on_the_inherited_path_never_runs"]
fn path_child() {
    let Ok(mode) = std::env::var(PATH_CHILD) else {
        return;
    };
    if mode == "hardened" {
        super::enter(jkb_land_host::deny_all()).unwrap();
    }
    let dir = PathBuf::from(std::env::var("JKB_TEST_LAND_RUNNER_PATH_REPO").unwrap());
    let branch = crate::gitrepo::current_branch(&dir);
    if mode == "hardened" {
        assert_eq!(
            branch.unwrap().as_deref(),
            Some("staging"),
            "the hardened PATH finds no working git"
        );
    }
}

/// The runner's own `git` is never one the sandbox planted: with a stub `git` first on the PATH the
/// runner inherits — where `~/.cargo/bin` and `~/.local/bin` sit in the image — the hardened process
/// runs the system's git and never the stub. The control, unhardened, runs the stub: the test bites.
#[test]
fn a_stub_git_first_on_the_inherited_path_never_runs() {
    let t = tempfile::tempdir().unwrap();
    let bin = t.path().join("planted");
    let marker = t.path().join("ran");
    write_exec(
        &bin.join("git"),
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    );
    let repo = t.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "staging"]);
    let inherited = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    for (mode, ran) in [("plain", true), ("hardened", false)] {
        let _ = std::fs::remove_file(&marker);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "exec_cli::land_runner::tests::path_child",
                "--ignored",
                "--nocapture",
            ])
            .env(PATH_CHILD, mode)
            .env("JKB_TEST_LAND_RUNNER_PATH_REPO", &repo)
            .env("PATH", &inherited)
            .output()
            .unwrap();
        assert!(out.status.success(), "{mode}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{mode}: the child test did not run: {out:?}"
        );
        assert_eq!(marker.exists(), ran, "{mode}: did the planted git run");
    }
}

/// The variable that makes [`entry_child`] act; unset, it does nothing.
const ENTRY_CHILD: &str = "JKB_TEST_LAND_RUNNER_ENTRY_CHILD";

/// The child of [`every_entry_installs_the_lookup_and_a_second_cannot_replace_it`]: runs one entry
/// (whatever it returns, here outside the image), then checks a lookup is installed — no later
/// `Host::new` succeeds, so nothing the entry ran could have installed a permissive one after it — and
/// that it admits nothing.
#[test]
#[ignore = "run only as the child of every_entry_installs_the_lookup_and_a_second_cannot_replace_it"]
fn entry_child() {
    let Ok(entry) = std::env::var(ENTRY_CHILD) else {
        return;
    };
    let ran = match entry.as_str() {
        "jail-check" => super::cli(false, false, Some("no-such-check")),
        "gate" => super::gate_cli(),
        "enter-twice" => super::enter(jkb_land_host::deny_all()).map(|_| ()),
        other => panic!("no entry {other}"),
    };
    eprintln!("{entry}: {ran:?}");
    let permissive = jkb_land_host::Host::new(Box::new(|_| {
        Some(jkb_land_host::Admission {
            repo: "r".to_owned(),
            onto: "staging".to_owned(),
        })
    }));
    assert!(
        permissive.is_err(),
        "{entry}: no lookup was installed, so a permissive one could be"
    );
    assert!(
        jkb_land_host::admitted("exec-1").is_none(),
        "{entry}: the installed lookup admits a landing nothing claimed"
    );
}

/// The binary entries that move no branch — `land-runner --jail-check` and `land-gate` — install the
/// deny-all lookup, each in its own process, so a later install by anything the entry ran is refused;
/// and `enter` itself refuses a second. (The run entry is not started here: in the image it would
/// sweep real landings. [`every_entry_enters_before_any_runner_code`] holds its order, and every
/// whole-landing test below runs its lookup.)
#[test]
fn every_entry_installs_the_lookup_and_a_second_cannot_replace_it() {
    let t = tempfile::tempdir().unwrap();
    for entry in ["jail-check", "gate", "enter-twice"] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "exec_cli::land_runner::tests::entry_child",
                "--ignored",
                "--nocapture",
            ])
            .env(ENTRY_CHILD, entry)
            .env("HOME", t.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{entry}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{entry}: the child test did not run: {out:?}"
        );
    }
}

/// Each entry's first act is [`super::enter`] — making the `Host`, which installs the lookup, then
/// hardening the environment — before it names anything of `jkb-land`: so no runner code runs before
/// the lookup is in place. Read as code, comments and literals blanked.
#[test]
fn every_entry_enters_before_any_runner_code() {
    let src =
        std::fs::read_to_string(crate::manifest_dir().join("src/exec_cli/land_runner.rs")).unwrap();
    let code = crate::gitrepo::code_only(&src);
    let body = |start: &str, end: &str| -> String {
        let a = code.find(start).unwrap_or_else(|| panic!("no `{start}`"));
        let b = a + code[a..]
            .find(end)
            .unwrap_or_else(|| panic!("no `{end}` after `{start}`"));
        code[a..b].to_owned()
    };
    let enter = body("fn enter(", "\n}\n");
    let (new, harden) = (
        enter.find("Host::new(").expect("enter makes the Host"),
        enter.find("harden_env(").expect("enter hardens"),
    );
    assert!(new < harden, "enter hardens before it installs: {enter}");
    let cli = body("pub fn cli(", "\n}\n");
    let (check_arm, run_arm) = cli
        .split_once("} else {")
        .expect("cli's two arms: --jail-check, then the run");
    for (name, entry) in [
        ("jail-check", check_arm.to_owned()),
        ("run", run_arm.to_owned()),
        ("gate", body("pub fn gate_cli(", "\n}\n")),
    ] {
        let first = entry
            .find("enter(")
            .unwrap_or_else(|| panic!("{name} never enters"));
        for runner in ["jkb_land::", "run(", "image("] {
            if let Some(at) = entry.find(runner) {
                assert!(
                    first < at,
                    "{name} reaches `{runner}` before it enters: {entry}"
                );
            }
        }
    }
    // `run` (the runner's loop) is reached only from the entry that entered.
    assert_eq!(
        code.matches("run(&host").count(),
        1,
        "run is called elsewhere"
    );
    assert_eq!(
        code.matches("Host::new(").count(),
        1,
        "a Host made outside enter"
    );
}

// ---- whole landings ------------------------------------------------------------------------------

fn ok(b: &LocalBackend, r: &Value) -> Response {
    b.call(serde_json::from_value(r.clone()).unwrap())
        .unwrap_or_else(|e| panic!("{r}: {e:?}"))
}

/// What a fake raise answers, call by call (`true` raises), and every call recorded in `order`.
#[derive(Clone)]
struct FakeRaise {
    plan: Arc<std::sync::Mutex<std::collections::VecDeque<bool>>>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl FakeRaise {
    /// A fake and the [`Raise`] that answers through it, each call recorded in `order` as `raise`.
    fn new(order: &Path) -> (Self, Raise) {
        let me = Self {
            plan: Arc::default(),
            calls: Arc::default(),
        };
        let fake = me.clone();
        let order = order.to_owned();
        let raise = Raise::Fake(Arc::new(move || {
            fake.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            order_push(&order, "raise");
            if fake.plan.lock().unwrap().pop_front().unwrap_or(true) {
                Ok(())
            } else {
                Err("ipset: index.crates.io did not resolve".to_owned())
            }
        }));
        (me, raise)
    }

    /// Every raise from now on answers as `plan` says, then succeeds.
    fn plan(&self, plan: &[bool]) {
        *self.plan.lock().unwrap() = plan.iter().copied().collect();
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// `line` appended to the order log both fakes share: the raise's, and the gate's `cargo fetch`.
fn order_push(order: &Path, line: &str) {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(order)
        .unwrap();
    writeln!(f, "{line}").unwrap();
}

/// The test toolchain's `cargo` at `path`: it answers only the queue's crate fetch (the land gate's
/// first step), recording `gate` in `order`; anything else fails, as no cargo would build here.
fn fetch_only_cargo(path: &Path, order: &Path) {
    write_exec(
        path,
        &format!(
            "#!/bin/sh\ncase \"$1\" in fetch) echo gate >>'{}'; exit 0 ;; esac\n\
             echo 'the test toolchain has no cargo but its fetch' >&2\nexit 101\n",
            order.display()
        ),
    );
}

struct E2e {
    _t: tempfile::TempDir,
    root: PathBuf,
    op: LocalBackend,
    runner: LocalBackend,
    db: Db,
    cfg: Config,
    repo: PathBuf,
    uid: String,
    raise: FakeRaise,
    /// The order log: `raise` per raise of the firewall, `gate` per fetch the gate's queue made.
    order: PathBuf,
}

impl E2e {
    /// A repository on `staging` with a stubbed gate (`base` may change the base's tree first), a
    /// branch `feat` one commit ahead (`change` applied to its tree), and a task on it started onto
    /// `staging` with a clean round of `feat`'s tip.
    fn with(base: impl FnOnce(&Path), change: impl FnOnce(&Path)) -> Self {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let repo = root.join("repos/t");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "staging"]);
        git(&repo, &["config", "user.email", "q@q"]);
        git(&repo, &["config", "user.name", "queue"]);
        std::fs::write(repo.join("f"), "base\n").unwrap();
        // jkb's own shape, which the gate asks of a repository with no land profile.
        std::fs::write(repo.join("Cargo.toml"), "[workspace]\n").unwrap();
        write_exec(&repo.join("scripts/build.sh"), "#!/bin/sh\nexit 0\n");
        write_exec(&repo.join("scripts/test.sh"), "#!/bin/sh\nexit 0\n");
        write_exec(
            &repo.join("scripts/tests/one.test.sh"),
            "#!/bin/sh\nexit 0\n",
        );
        // The gate's ui half (scripts/ui-gate.sh), stubbed: what the queue's fourth step runs.
        write_exec(&repo.join("scripts/ui-gate.sh"), "#!/bin/sh\nexit 0\n");
        base(&repo);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "base"]);
        std::fs::create_dir_all(root.join("land")).unwrap();
        // As the image makes it: `0755` whatever this process's umask.
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(root.join("land"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        std::fs::create_dir_all(root.join("toolchain/cargo/bin")).unwrap();
        let order = root.join("order");
        fetch_only_cargo(&root.join("toolchain/cargo/bin/cargo"), &order);

        let db = Db::open_in_memory().unwrap();
        let tickets = Arc::new(Tickets::default());
        let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
        let container = match ok(&op, &json!({ "op": "role.rotate_container" })) {
            Response::Granted { token, .. } => token,
            other => panic!("{other:?}"),
        };
        let runner = LocalBackend::new(db.clone())
            .with_tickets(tickets)
            .with_caller(Caller::Token(container));
        let uri = format!("file://{}", repo.display());
        db.write_txn("t", move |c, m| {
            let ns = jkb_core::ns::ensure(c, m, "repos/t")?;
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
        })
        .unwrap();
        let policy = test_policy(&root);
        let gcfg = GateConfig {
            area_root: root.join("land"),
            toolchain: root.join("toolchain"),
            policy: policy.clone(),
            launcher: Launcher::direct(),
            min_free: 0,
            target_cap: u64::MAX,
            postgres_root: root.join("postgresql"),
        };
        let (raise, fake) = FakeRaise::new(&order);
        let cfg = Config {
            boot: "box#b1".to_owned(),
            repos: jkb_land::trust::Repos::at(root.join("repos")),
            area_root: root.join("land"),
            policy,
            launcher: Launcher::direct(),
            gate: GateLauncher::InProcess(Arc::new(gcfg)),
            raise: fake,
            raise_timing: RaiseTiming {
                pauses: [std::time::Duration::ZERO; 2],
                timeout: std::time::Duration::from_secs(5),
                heal_every: std::time::Duration::ZERO,
            },
            in_flight: InFlight::default(),
            refuse_all: None,
            // Short, so a landing's check-ins are seen in a test's time.
            check_in_every: std::time::Duration::from_millis(20),
        };
        let mut e = Self {
            _t: t,
            root,
            op,
            runner,
            db,
            cfg,
            repo,
            uid: String::new(),
            raise,
            order,
        };
        e.uid = e.branch("feat", change);
        // The runner checks in once, as its first poll would, so a landing filed before the first
        // sweep is admitted (`staging.land` refuses while no land runner is alive); each sweep's own
        // poll keeps it alive from there.
        ok(
            &e.runner,
            &json!({ "op": "exec.land.due", "instance": e.cfg.boot, "max": 8 }),
        );
        e
    }

    fn new(change: impl FnOnce(&Path)) -> Self {
        Self::with(|_| {}, change)
    }

    /// A branch `name` cut from `staging`, one commit (`change`) ahead, its task started onto
    /// `staging` with a clean round of its tip. Answers the task.
    fn branch(&self, name: &str, change: impl FnOnce(&Path)) -> String {
        let repo = &self.repo;
        let back = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
        git(repo, &["checkout", "-qb", name, "staging"]);
        change(repo);
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-qm", &format!("work on {name}")]);
        git(repo, &["checkout", "-q", &back]);
        let head = git(repo, &["rev-parse", &format!("refs/heads/{name}")]);
        let uid = match ok(
            &self.op,
            &json!({ "op": "task.add", "text": format!("the work on {name}"),
                     "cwd": repo.display().to_string() }),
        ) {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        };
        ok(
            &self.op,
            &json!({ "op": "task.start", "uid": uid, "take": { "owner": "box:1" },
                     "place": { "branch": name, "repo": "t", "onto": "staging" } }),
        );
        let ns = format!("repos/t/codereviews/{name}");
        ok(
            &self.op,
            &json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                     "ns": ns, "findings": [{ "severity": "nit", "summary": "a nit" }] }),
        );
        ok(
            &self.op,
            &json!({ "op": "task.review_record", "repo": "t", "branch": name, "sha": head,
                     "findings": ns }),
        );
        uid
    }

    /// The land area's modes read as they are, from `land/` down: a group- or world-writable store
    /// there is refused, as in the image.
    fn strict_modes(&mut self) {
        let policy = Policy::custom(
            u32::MAX - 7,
            vec![self.root.clone()],
            Arc::new(TestFs {
                strict: Some(self.root.join("land")),
            }),
        );
        self.cfg.policy = policy.clone();
        self.gate_cfg(|g| g.policy = policy);
    }

    fn gate_cfg(&mut self, f: impl FnOnce(&mut GateConfig)) {
        let GateLauncher::InProcess(g) = &self.cfg.gate else {
            unreachable!()
        };
        let mut g = (**g).clone();
        f(&mut g);
        self.cfg.gate = GateLauncher::InProcess(Arc::new(g));
    }

    fn file_branch(&self, branch: &str) -> ExecView {
        let head = git(&self.repo, &["rev-parse", &format!("refs/heads/{branch}")]);
        let ask = json!({ "op": "staging.land", "repo": "t", "branch": branch, "onto": "staging",
                          "repo_dir": self.repo.display().to_string(), "head": head });
        match ok(&self.op, &ask) {
            Response::ExecRequested { request, .. } => request,
            other => panic!("{other:?}"),
        }
    }

    fn file(&self) -> ExecView {
        self.file_branch("feat")
    }

    fn run(&self) -> usize {
        let mut log = Vec::new();
        let admitted = Admitted::default();
        jkb_land_host::install_admissions_for_this_thread(admitted.lookup());
        let daemon = ApiDaemon::new(&self.runner, admitted.clone());
        let n = jkb_land::sweep(&daemon, &self.cfg, true, &mut log).unwrap();
        eprintln!("{}", String::from_utf8_lossy(&log));
        assert!(
            admitted.landings().is_empty(),
            "a finished landing is still admitted: {:?}",
            admitted.landings()
        );
        n
    }

    /// One iteration of the runner's loop ([`jkb_land::poll`]) with `egress` carried across calls.
    fn poll(&self, egress: &mut Egress) -> usize {
        let mut log = Vec::new();
        let admitted = Admitted::default();
        jkb_land_host::install_admissions_for_this_thread(admitted.lookup());
        let daemon = ApiDaemon::new(&self.runner, admitted);
        let n = jkb_land::poll(&daemon, &self.cfg, egress, false, &mut log).unwrap();
        eprintln!("{}", String::from_utf8_lossy(&log));
        n
    }

    /// A one-shot run ([`jkb_land::run_once`]): how many landings ran, and the runner's log.
    fn once(&self) -> (usize, String) {
        let mut log = Vec::new();
        let admitted = Admitted::default();
        jkb_land_host::install_admissions_for_this_thread(admitted.lookup());
        let daemon = ApiDaemon::new(&self.runner, admitted);
        let n = jkb_land::run_once(&daemon, &self.cfg, true, &mut log).unwrap();
        let log = String::from_utf8_lossy(&log).into_owned();
        eprintln!("{log}");
        (n, log)
    }

    /// One sweep, as [`E2e::run`], through a [`Watched`] daemon that runs `on_claim` after each
    /// claim the daemon granted: how many landings ran, and every `exec.land.due` call's `(max,
    /// starting)` in order.
    fn run_watched(&self, on_claim: &(dyn Fn() + Sync)) -> (usize, Vec<(usize, bool)>) {
        let mut log = Vec::new();
        let admitted = Admitted::default();
        jkb_land_host::install_admissions_for_this_thread(admitted.lookup());
        let api = ApiDaemon::new(&self.runner, admitted);
        let daemon = Watched {
            inner: &api,
            due: std::sync::Mutex::default(),
            on_claim,
        };
        let n = jkb_land::sweep(&daemon, &self.cfg, true, &mut log).unwrap();
        eprintln!("{}", String::from_utf8_lossy(&log));
        (n, daemon.due.into_inner().unwrap())
    }

    /// The order log's lines.
    fn order(&self) -> Vec<String> {
        std::fs::read_to_string(&self.order)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn land_branch(&self, branch: &str) -> ExecView {
        let v = self.file_branch(branch);
        assert_eq!(self.run(), 1);
        self.status(&v.id)
    }

    fn land(&self) -> ExecView {
        self.land_branch("feat")
    }

    fn status(&self, id: &str) -> ExecView {
        match ok(&self.op, &json!({ "op": "exec.status", "id": id })) {
            Response::ExecRequest { request } => request,
            other => panic!("{other:?}"),
        }
    }

    fn output(v: &ExecView) -> String {
        let o = v.output.as_ref().unwrap();
        String::from_utf8(jkb_api::exec::bytes("tail", &o.tail_b64).unwrap()).unwrap()
    }

    fn task_status(&self) -> String {
        let u = self.uid.clone();
        self.db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &u)?.unwrap();
                Ok(jkb_core::item::get(c, id)?
                    .unwrap()
                    .status
                    .unwrap_or_default())
            })
            .unwrap()
    }

    fn staging(&self) -> String {
        git(&self.repo, &["rev-parse", "refs/heads/staging"])
    }

    fn area(&self, rel: &str) -> PathBuf {
        self.root.join("land/t").join(rel)
    }
}

/// The daemon, every call delegated to `inner`, each `exec.land.due` recorded as `(max, starting)`,
/// and `on_claim` run after each claim the daemon granted.
struct Watched<'a> {
    inner: &'a ApiDaemon<'a>,
    due: std::sync::Mutex<Vec<(usize, bool)>>,
    on_claim: &'a (dyn Fn() + Sync),
}

impl jkb_land::Daemon for Watched<'_> {
    fn land_due(
        &self,
        instance: &str,
        max: usize,
        starting: bool,
    ) -> Result<Vec<String>, jkb_land::DaemonError> {
        self.due.lock().unwrap().push((max, starting));
        self.inner.land_due(instance, max, starting)
    }

    fn land_claim(
        &self,
        id: &str,
        instance: &str,
    ) -> Result<jkb_land::Claimed, jkb_land::DaemonError> {
        let claimed = self.inner.land_claim(id, instance)?;
        (self.on_claim)();
        Ok(claimed)
    }

    fn output(&self, id: &str, runner: &str, chunk: &[u8]) -> Result<(), jkb_land::DaemonError> {
        self.inner.output(id, runner, chunk)
    }

    fn finish(&self, finish: &jkb_land::Finish) -> Result<(), jkb_land::DaemonError> {
        self.inner.finish(finish)
    }

    fn land_lease(&self, repo: &str) -> Result<jkb_land::Lease<'_>, String> {
        self.inner.land_lease(repo)
    }
}

/// A test script that sleeps `secs` before it passes: a gate step that takes longer than several
/// check-in intervals.
fn slow_step(secs: &str) -> String {
    format!("#!/bin/sh\nsleep {secs}\nexit 0\n")
}

#[test]
fn a_green_landing_lands_moves_the_staging_branch_and_closes_the_task() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(
        (s.state.as_str(), s.outcome.as_deref(), s.exit_status),
        ("finished", Some("exited"), Some(0)),
        "{out}"
    );
    let l = s.land.clone().unwrap();
    assert_eq!(l.verdict, Some(Verdict::Landed), "{out}");
    assert_eq!(l.outcome.as_deref(), Some("landed (exit 0)"));
    let after = e.staging();
    assert_ne!(after, before, "the staging branch advanced");
    assert_eq!(l.pre.as_deref(), Some(before.as_str()));
    assert_eq!(l.post.as_deref(), Some(after.as_str()));
    assert_eq!(l.graft.as_deref(), Some(after.as_str()));
    assert_eq!(l.recorded, std::slice::from_ref(&e.uid));
    assert_eq!(e.task_status(), "done");
    // The worktree holding the staging branch was fast-forwarded, and is clean.
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), after);
    assert_eq!(git(&e.repo, &["status", "--porcelain"]), "");
    assert_eq!(
        std::fs::read_to_string(e.repo.join("f")).unwrap(),
        "base\nwork\n"
    );
    // The whole output is in the gate's log, which the row names; the queue's copy is gone.
    let log = s.output.as_ref().and_then(|o| o.log_path.clone()).unwrap();
    assert!(
        log.starts_with(&e.root.join("land/t/logs").display().to_string()),
        "{log}"
    );
    assert!(Path::new(&log).is_file());
    assert!(!e.area(&format!("run/{}.sh", s.id)).exists());
    // The pack it indexed is not kept.
    assert!(!e.area("incoming.pack").exists());
    // The repository's slot is free again.
    assert_eq!(e.db.read(|c| land::holder(c, "t")).unwrap(), None);
}

/// The variable that makes [`a_land_area_made_under_umask_002_is_trusted`] act as the child.
const UMASK_CHILD: &str = "JKB_TEST_LAND_RUNNER_UMASK_CHILD";

/// A green landing under the land uid's `umask 002`, with the land area's modes read as they are: the
/// gate's first `git init` made `objects.git` `0775` there, and `Trusted::check` refused it, so no
/// landing could ever pass. Now it lands, and nothing the gate made in the area is group- or
/// world-writable. Run in a child: the umask is process-wide.
#[test]
fn a_land_area_made_under_umask_002_is_trusted() {
    use std::os::unix::fs::PermissionsExt as _;
    const NAME: &str = "exec_cli::land_runner::tests::a_land_area_made_under_umask_002_is_trusted";
    if std::env::var_os(UMASK_CHILD).is_none() {
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", "umask 002 && exec \"$0\" \"$@\""])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--test-threads=1", "--nocapture"])
            .env(UMASK_CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "the child ran the landing and passed: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.strict_modes();
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(
        s.land.clone().unwrap().verdict,
        Some(Verdict::Landed),
        "{out}"
    );
    assert_ne!(e.staging(), before, "the staging branch advanced");
    for d in [
        "",
        "objects.git",
        "objects.git/objects",
        "objects.git/refs",
        "home",
        "out",
        "logs",
    ] {
        let mode = std::fs::metadata(e.area(d)).unwrap().permissions().mode();
        assert_eq!(mode & 0o022, 0, "land/t/{d} is {:o}", mode & 0o7777);
    }
    // A second landing re-uses the store it made: it is still trusted.
    e.branch("next", |r| std::fs::write(r.join("g"), "next\n").unwrap());
    let s = e.land_branch("next");
    assert_eq!(
        s.land.clone().unwrap().verdict,
        Some(Verdict::Landed),
        "{}",
        E2e::output(&s)
    );
}

/// A store an earlier gate left group-writable — what every land area made before host git ran under
/// `umask 022` holds — is not re-used and not re-moded: it is removed and made again, and the landing
/// passes. Before, `git init` over it kept `0775`, and every landing after was refused.
#[test]
fn a_group_writable_store_left_by_an_earlier_gate_is_made_again_and_the_landing_passes() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.strict_modes();
    let area = e.area("");
    std::fs::create_dir_all(&area).unwrap();
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&area, &["init", "-q", "--bare", "objects.git"]);
    std::fs::write(area.join("objects.git/planted"), "x\n").unwrap();
    std::fs::set_permissions(
        area.join("objects.git"),
        std::fs::Permissions::from_mode(0o775),
    )
    .unwrap();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(
        s.land.clone().unwrap().verdict,
        Some(Verdict::Landed),
        "{out}"
    );
    assert!(
        out.contains("objects.git is not trusted") && out.contains("made again empty"),
        "the gate names what it removed: {out}"
    );
    let mode = std::fs::metadata(area.join("objects.git"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o7777, 0o755, "{:o}", mode & 0o7777);
    assert!(
        !area.join("objects.git/planted").exists(),
        "the untrusted store's content was kept"
    );
}

#[test]
fn a_landing_with_the_staging_branch_checked_out_nowhere_moves_it_by_compare_and_swap() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    git(&e.repo, &["checkout", "-q", "--detach"]);
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(0), "{out}");
    assert!(out.contains("compare-and-swap"), "{out}");
    let after = e.staging();
    assert_ne!(after, before);
    // The detached checkout did not move.
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), before);
}

#[test]
fn a_red_gate_ejects_nothing_moves_and_the_caches_are_not_carried() {
    let e = E2e::new(|r| {
        write_exec(
            &r.join("scripts/test.sh"),
            "#!/bin/sh\ntouch \"$CARGO_TARGET_DIR/built\"\nexit 1\n",
        );
    });
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(2), "{out}");
    let l = s.land.unwrap();
    assert_eq!(l.verdict, Some(Verdict::Eject));
    assert!(l.recorded.is_empty());
    assert_eq!(e.staging(), before);
    assert_ne!(e.task_status(), "done");
    // The cache rule: nothing a candidate that did not land built is carried to the next gate.
    for c in ["target", "cargo", "pnpm-store", "work"] {
        assert!(!e.area(c).exists(), "{c}/ survived an eject");
    }
}

#[test]
fn a_landed_gate_s_caches_are_carried_and_one_over_its_cap_is_not() {
    let mut e = E2e::with(
        |r| {
            write_exec(
                &r.join("scripts/build.sh"),
                "#!/bin/sh\necho built >\"$CARGO_TARGET_DIR/built-$(date +%s%N)\"\nexit 0\n",
            );
        },
        |r| std::fs::write(r.join("f"), "base\nwork\n").unwrap(),
    );
    let s = e.land();
    assert_eq!(s.exit_status, Some(0), "{}", E2e::output(&s));
    let built = |e: &E2e| std::fs::read_dir(e.area("target")).map_or(0, Iterator::count);
    assert_eq!(built(&e), 1, "the landed gate's target/ is kept");
    // A second landing after a landed one starts warm: its build adds to the same target/.
    e.branch("feat2", |r| std::fs::write(r.join("g"), "two\n").unwrap());
    let s = e.land_branch("feat2");
    assert_eq!(s.exit_status, Some(0), "{}", E2e::output(&s));
    assert_eq!(built(&e), 2, "the second gate built on the first's target/");
    // Over its cap, target/ starts empty.
    e.gate_cfg(|g| g.target_cap = 0);
    e.branch("feat3", |r| std::fs::write(r.join("h"), "three\n").unwrap());
    let s = e.land_branch("feat3");
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(0), "{out}");
    assert!(out.contains("over its cap"), "{out}");
    assert_eq!(built(&e), 1, "only this gate's build is in target/");
}

/// Store `profile` as the test repository's land profile, after storing `gate` as its gate.
fn land_profile(e: &E2e, gate: Option<&str>, profile: &Value) {
    if let Some(g) = gate {
        let g = g.to_owned();
        e.db.write_txn("t", move |c, m| {
            let id = jkb_core::ns::ensure(c, m, "repos/t")?;
            let mut md = jkb_core::ns::get_metadata(c, id)?.unwrap_or_else(|| json!({}));
            md["gate"] = json!(g);
            jkb_core::ns::set_metadata(c, m, id, &md)
        })
        .unwrap();
    }
    match ok(
        &e.op,
        &json!({ "op": "repo.land_profile", "repo": "t", "set": profile }),
    ) {
        Response::RepoLandProfiled {
            profile: Some(_), ..
        } => {}
        other => panic!("{other:?}"),
    }
}

/// No land profile is jkb's own queue, and a head with no `Cargo.toml` is not jkb's shape: refused
/// (125, nothing ran, the candidate not blamed), never an eject at the queue's first cargo step —
/// mono-check's landing, which blamed the candidate for the gate's assumption.
#[test]
fn a_repository_with_no_land_profile_and_no_cargo_toml_is_refused_not_ejected() {
    let e = E2e::with(
        |r| std::fs::remove_file(r.join("Cargo.toml")).unwrap(),
        |r| std::fs::write(r.join("f"), "base\nwork\n").unwrap(),
    );
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(125), "{out}");
    let l = s.land.unwrap();
    assert_eq!(l.verdict, Some(Verdict::Refused), "{out}");
    let detail = l.detail.unwrap_or_default();
    assert!(
        detail.contains("no land profile fits t") && detail.contains("jkb repo land-profile"),
        "{detail}"
    );
    assert_eq!(e.staging(), before);
    assert!(
        e.order().iter().all(|o| o != "gate"),
        "no cargo step ran: {:?}",
        e.order()
    );
}

/// A `command` profile lands by the repository's stored gate alone — no crates fetch, no build, no
/// tests, no ui — and ejects at `check` when it fails.
#[test]
fn a_command_profile_lands_by_its_stored_gate_and_ejects_when_it_fails() {
    let e = E2e::with(
        |r| std::fs::remove_file(r.join("Cargo.toml")).unwrap(),
        |r| std::fs::write(r.join("ok"), "ok\n").unwrap(),
    );
    land_profile(&e, Some("test -f ok"), &json!({ "kind": "command" }));
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(0), "{out}");
    let l = s.land.clone().unwrap();
    assert_eq!(l.verdict, Some(Verdict::Landed), "{out}");
    assert_eq!(l.gate_command.as_deref(), Some("test -f ok"));
    assert_ne!(e.staging(), before, "the staging branch advanced");
    assert!(
        e.order().iter().all(|o| o != "gate"),
        "no cargo fetch: {:?}",
        e.order()
    );
    assert!(!out.contains("==> cargo"), "{out}");
    // A gate that fails is the candidate's: an eject at `check`, nothing moved.
    e.branch("red", |r| std::fs::write(r.join("g"), "red\n").unwrap());
    land_profile(&e, Some("false"), &json!({ "kind": "command" }));
    let at = e.staging();
    let s = e.land_branch("red");
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(2), "{out}");
    assert_eq!(s.land.unwrap().verdict, Some(Verdict::Eject), "{out}");
    assert!(out.contains("failed at check"), "{out}");
    assert_eq!(e.staging(), at);
}

/// A `none` profile lands the graft with no gate, and says it is unverified.
#[test]
fn a_none_profile_lands_unverified() {
    let e = E2e::with(
        |r| std::fs::remove_file(r.join("Cargo.toml")).unwrap(),
        |r| std::fs::write(r.join("f"), "base\ndocs\n").unwrap(),
    );
    land_profile(&e, None, &json!({ "kind": "none" }));
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(0), "{out}");
    let l = s.land.unwrap();
    assert_eq!(l.verdict, Some(Verdict::Landed), "{out}");
    assert!(l.detail.unwrap_or_default().contains("UNVERIFIED"), "{out}");
    assert!(out.contains("this landing is UNVERIFIED"), "{out}");
}

/// A `command` profile whose pinned tool the image does not carry is refused, naming the rebuild —
/// never an eject — and nothing runs.
#[test]
fn a_command_profile_pinning_a_tool_the_image_lacks_is_refused_with_needs_tools() {
    let e = E2e::with(
        |r| {
            std::fs::remove_file(r.join("Cargo.toml")).unwrap();
            std::fs::create_dir_all(r.join("backend")).unwrap();
            std::fs::write(r.join("backend/.ruby-version"), "ruby-3.4.13\n").unwrap();
        },
        |r| std::fs::write(r.join("f"), "base\nwork\n").unwrap(),
    );
    // The image carries Ruby 3.4.10 only.
    std::fs::create_dir_all(e.root.join("toolchain/ruby/3.4.10/bin")).unwrap();
    land_profile(
        &e,
        Some("true"),
        &json!({ "kind": "command",
                 "pins": [{ "tool": "ruby", "file": "backend/.ruby-version" }] }),
    );
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(125), "{out}");
    let l = s.land.unwrap();
    assert_eq!(l.verdict, Some(Verdict::Refused), "{out}");
    let detail = l.detail.unwrap_or_default();
    assert!(
        detail.contains("ruby 3.4.13") && detail.contains("JKB_LAND_RUBIES"),
        "{detail}"
    );
    assert_eq!(e.staging(), before);
}

/// The gate's own configuration in `e`, to call [`jkb_land::gate::run`] directly.
fn gate_config(e: &E2e) -> GateConfig {
    let GateLauncher::InProcess(g) = &e.cfg.gate else {
        unreachable!()
    };
    (**g).clone()
}

/// A valid header for landing `feat` from `e`'s repository onto `staging`, as the runner sends it.
fn gate_header(e: &E2e, id: &str) -> String {
    gate_header_with(e, id, |_| ())
}

/// [`gate_header`], with `edit` applied first.
fn gate_header_with(e: &E2e, id: &str, edit: impl FnOnce(&mut jkb_land::gate::Header)) -> String {
    let mut h = jkb_land::gate::Header {
        id: id.to_owned(),
        repo: "t".to_owned(),
        branch: "feat".to_owned(),
        onto: "staging".to_owned(),
        head: git(&e.repo, &["rev-parse", "refs/heads/feat"]),
        pre: e.staging(),
        script_blake3: land::script_blake3(),
        gate: jkb_types::Gate::Full,
        timeout_ms: 60_000,
        profile: None,
        command: None,
        check_run: None,
    };
    edit(&mut h);
    serde_json::to_string(&h).unwrap()
}

/// A real pack of `feat`'s head and the base, as the runner's export makes it.
fn real_pack(e: &E2e) -> Vec<u8> {
    use std::io::Write as _;
    let revs = format!(
        "{}\n{}\n",
        git(&e.repo, &["rev-parse", "refs/heads/feat"]),
        e.staging()
    );
    let mut child =
        crate::exec_cli::tests::fixture_git(&e.repo, &["pack-objects", "--stdout", "--revs", "-q"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(revs.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.starts_with(b"PACK"), "a pack");
    out.stdout
}

/// The gate run directly over `header`'s landing with `pack` after it: its outcome.
///
/// A run straight after another can find the repository's lock still held, for an instant: the
/// gate's `flock` lives as long as any copy of its descriptor, and a sibling test that forks while
/// it is open keeps one until its child execs (the descriptor is close-on-exec). That is a
/// requeue, which the runner files again; here, the run is tried again.
fn gate_pack(e: &E2e, id: &str, pack: &[u8]) -> jkb_land::gate::Outcome {
    gate_pack_with(e, id, pack, |_| ())
}

/// [`gate_pack`], the header edited by `edit` first.
fn gate_pack_with(
    e: &E2e,
    id: &str,
    pack: &[u8],
    edit: impl FnOnce(&mut jkb_land::gate::Header),
) -> jkb_land::gate::Outcome {
    let mut input = gate_header_with(e, id, edit).into_bytes();
    input.push(b'\n');
    input.extend_from_slice(pack);
    let cfg = gate_config(e);
    for _ in 0..100 {
        let mut out = Vec::new();
        let o = jkb_land::gate::run(&cfg, &input[..], &mut out).unwrap();
        if o.verdict != Verdict::Requeue {
            return o;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("the repository's gate lock stayed held for two seconds");
}

/// A recorded header that names no check run is refused after the pack is indexed and before
/// anything runs; one naming a run whose base is an ancestor of both lands with no gate step.
#[test]
fn a_recorded_gate_names_its_check_run_and_runs_nothing() {
    let e = recorded_e2e();
    let pack = real_pack(&e);
    let o = gate_pack_with(&e, "exec-1", &pack, |h| h.gate = jkb_types::Gate::Recorded);
    assert_eq!(o.verdict, Verdict::Refused, "{}", o.detail);
    assert!(o.detail.contains("names none"), "{}", o.detail);
    let base = e.staging();
    let o = gate_pack_with(&e, "exec-2", &pack, |h| {
        h.gate = jkb_types::Gate::Recorded;
        h.check_run = Some(jkb_types::exec::land::LandCheckRun { id: 9, base });
    });
    assert_eq!(o.verdict, Verdict::Landed, "{}", o.detail);
    assert_eq!(o.check_run, Some(9));
    assert!(o.graft.is_some(), "{}", o.detail);
    let ran = std::fs::read_to_string(e.root.join("ran")).unwrap_or_default();
    assert!(ran.is_empty(), "a gate step ran: {ran}");
}

/// Checked against the code before the spool: index-pack dies on the 12-byte header, while the gate
/// still had about 1 MiB to write into its stdin, and the gate's outcome was `reading the pack:
/// Broken pipe (os error 32)` every time. Spooled to a file first, the outcome is index-pack's own.
#[test]
fn a_pack_index_pack_rejects_is_reported_by_its_own_error_not_a_broken_pipe() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let junk = vec![b'x'; 1 << 20];
    let o = gate_pack(&e, "exec-1", &junk);
    assert_eq!(o.verdict, Verdict::Error, "{}", o.detail);
    assert!(o.detail.contains("did not index"), "{}", o.detail);
    // Index-pack's own reason, from its stderr (`fatal: pack signature mismatch` on git 2.x).
    assert!(o.detail.contains("fatal: pack signature"), "{}", o.detail);
    assert!(
        o.detail.contains(&format!("{} bytes", 1 << 20)),
        "{}",
        o.detail
    );
    assert!(o.detail.contains("incoming.pack"), "{}", o.detail);
    assert!(!o.detail.contains("Broken pipe"), "{}", o.detail);
    // The pack that failed is kept, whole, for the operator to inspect.
    let kept = e.area("incoming.pack");
    assert_eq!(std::fs::metadata(&kept).unwrap().len(), 1 << 20);
}

/// The runner's side of the same failure, over a real pipe as its feeder writes one: 4 MiB of junk is
/// far more than a pipe holds, and index-pack refuses the signature in its first few KiB, so a gate
/// that wrote into index-pack as it read met `Broken pipe` with megabytes left, every time. The gate
/// drains the whole pipe before git runs, so the feeder's write succeeds and the outcome is git's.
#[test]
fn a_pack_index_pack_rejects_early_drains_the_runner_s_pipe_and_reports_git_s_reason() {
    use std::io::Write as _;
    const JUNK: usize = 4 << 20;
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let cfg = gate_config(&e);
    for _ in 0..100 {
        let (reader, mut writer) = std::io::pipe().unwrap();
        let mut input = gate_header(&e, "exec-1").into_bytes();
        input.push(b'\n');
        let feeder = std::thread::spawn(move || {
            writer.write_all(&input)?;
            writer.write_all(&b"JUNK".repeat(JUNK / 4))
        });
        let mut out = Vec::new();
        let o = jkb_land::gate::run(&cfg, reader, &mut out).unwrap();
        let fed = feeder.join().unwrap();
        if o.verdict == Verdict::Requeue {
            // The lock was held for an instant (see `gate_pack`): the gate read nothing. Again.
            std::thread::sleep(std::time::Duration::from_millis(20));
            continue;
        }
        assert_eq!(o.verdict, Verdict::Error, "{}", o.detail);
        assert!(!o.detail.contains("Broken pipe"), "{}", o.detail);
        assert!(o.detail.contains("did not index"), "{}", o.detail);
        assert!(o.detail.contains("fatal: pack signature"), "{}", o.detail);
        assert!(
            o.detail.contains(&format!("({JUNK} bytes)")),
            "{}",
            o.detail
        );
        fed.expect("the gate drained the runner's whole pack before git ran");
        // Kept whole for the operator, until the next landing begins.
        assert_eq!(
            std::fs::metadata(e.area("incoming.pack")).unwrap().len(),
            JUNK as u64
        );
        return;
    }
    panic!("the repository's gate lock stayed held for two seconds");
}

/// Git checks for bytes after a pack only when its stdin is a regular file, so on a pipe this was a
/// matter of timing; spooled, it is refused every time.
#[test]
fn a_pack_with_bytes_after_it_is_refused_every_time() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let mut pack = real_pack(&e);
    pack.extend(std::iter::repeat_n(b'j', 4096));
    for i in 0..20 {
        let o = gate_pack(&e, &format!("exec-{}", i + 1), &pack);
        assert_eq!(o.verdict, Verdict::Error, "run {i}: {}", o.detail);
        assert!(
            o.detail.contains("junk at the end"),
            "run {i}: {}",
            o.detail
        );
        assert!(!o.detail.contains("Broken pipe"), "run {i}: {}", o.detail);
    }
}

#[test]
fn a_truncated_pack_names_its_byte_count() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let pack = real_pack(&e);
    let half = &pack[..pack.len() / 2];
    let o = gate_pack(&e, "exec-1", half);
    assert_eq!(o.verdict, Verdict::Error, "{}", o.detail);
    assert!(
        o.detail.contains("early EOF") || o.detail.contains("premature end"),
        "{}",
        o.detail
    );
    assert!(
        o.detail.contains(&format!("({} bytes)", half.len())),
        "{}",
        o.detail
    );
}

#[test]
fn a_landed_pack_leaves_no_incoming_pack() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    // A failed landing's pack is kept...
    let o = gate_pack(&e, "exec-1", &vec![b'x'; 1 << 20]);
    assert_eq!(o.verdict, Verdict::Error, "{}", o.detail);
    assert_eq!(
        std::fs::metadata(e.area("incoming.pack")).unwrap().len(),
        1 << 20
    );
    // ...until the next landing begins, and one that indexes removes it.
    let s = e.land();
    assert_eq!(s.exit_status, Some(0), "{}", E2e::output(&s));
    assert!(
        !e.area("incoming.pack").exists(),
        "a landed pack's spool is removed"
    );
}

/// A kept pack large enough to hold the volume under `min_free` refused every later landing before
/// its spool, so it was never replaced: a stall with no exit, whose refusal pointed at target/. It is
/// removed as the next landing begins, before the free-space check, and the refusal names it.
#[test]
fn a_kept_pack_is_removed_before_the_free_space_check_and_the_refusal_names_it() {
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let o = gate_pack(&e, "exec-1", &vec![b'x'; 3 << 20]);
    assert_eq!(o.verdict, Verdict::Error, "{}", o.detail);
    assert_eq!(
        std::fs::metadata(e.area("incoming.pack")).unwrap().len(),
        3 << 20
    );
    // No free space is ever enough: this landing is refused whatever the pack freed.
    e.gate_cfg(|g| g.min_free = u64::MAX);
    let o = gate_pack(&e, "exec-2", &real_pack(&e));
    assert_eq!(o.verdict, Verdict::Refused, "{}", o.detail);
    assert!(
        o.detail
            .contains("incoming.pack (3 MiB) an earlier failed landing kept was removed"),
        "{}",
        o.detail
    );
    assert!(
        !e.area("incoming.pack").exists(),
        "the kept pack survived a refused landing"
    );
    // A refusal with no kept pack says nothing of one.
    let o = gate_pack(&e, "exec-3", &real_pack(&e));
    assert_eq!(o.verdict, Verdict::Refused, "{}", o.detail);
    assert!(!o.detail.contains("incoming.pack"), "{}", o.detail);
    // With the space back, the next landing lands.
    e.gate_cfg(|g| g.min_free = 0);
    let s = e.land();
    assert_eq!(s.exit_status, Some(0), "{}", E2e::output(&s));
}

/// A kept pack that cannot be removed is named in the low-disk refusal, with its size and path, so
/// the operator is pointed at it rather than only at target/.
#[test]
fn a_kept_pack_that_cannot_be_removed_is_named_in_the_low_disk_refusal() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    // Made unremovable by a read-only directory under it (the test does not run as root).
    let locked = e.area("incoming.pack/locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("pack"), vec![b'x'; 2 << 20]).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    e.gate_cfg(|g| g.min_free = u64::MAX);
    let o = gate_pack(&e, "exec-1", &real_pack(&e));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(o.verdict, Verdict::Refused, "{}", o.detail);
    let named = format!(
        "{} (2 MiB, kept from an earlier failed landing) could not be removed",
        e.area("incoming.pack").display()
    );
    assert!(o.detail.contains(&named), "{}", o.detail);
}

#[test]
fn an_index_pack_killed_by_a_signal_names_the_signal_and_the_byte_count() {
    use std::os::unix::process::ExitStatusExt as _;
    let why = jkb_land::gate::index_failure(std::process::ExitStatus::from_raw(9), b"", Some(4321));
    assert!(why.contains("signal 9"), "{why}");
    assert!(why.contains("SIGKILL"), "{why}");
    assert!(why.contains("out-of-memory"), "{why}");
    assert!(why.contains("after 4321 bytes"), "{why}");
    // An exit names git's own last fatal line, not a progress line before it.
    let why = jkb_land::gate::index_failure(
        std::process::ExitStatus::from_raw(128 << 8),
        b"Receiving objects: 10%\nfatal: early EOF\nfatal: index-pack failed\n",
        Some(7),
    );
    assert_eq!(
        why,
        "the pack (7 bytes) did not index: fatal: index-pack failed"
    );
    // With nothing on stderr, the exit code.
    let why = jkb_land::gate::index_failure(std::process::ExitStatus::from_raw(1 << 8), b"", None);
    assert_eq!(why, "the pack did not index: git index-pack exited 1");
}

#[test]
fn a_head_moved_after_admission_stalls_and_nothing_is_exported() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let before = e.staging();
    let v = e.file();
    git(&e.repo, &["checkout", "-q", "feat"]);
    std::fs::write(e.repo.join("late"), "late\n").unwrap();
    git(&e.repo, &["add", "-A"]);
    git(&e.repo, &["commit", "-qm", "late"]);
    git(&e.repo, &["checkout", "-q", "staging"]);
    e.run();
    let s = e.status(&v.id);
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(6), "{out}");
    assert!(out.contains("moved after admission"), "{out}");
    assert_eq!(e.staging(), before);
    assert_ne!(e.task_status(), "done");
    assert!(!e.area("objects.git").exists(), "the gate never ran");
}

// ---- the firewall raise before each gate ---------------------------------------------------------

#[test]
fn a_firewall_that_cannot_be_raised_refuses_the_landing_with_nothing_run() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.raise.plan(&[false; jkb_land::RAISE_ATTEMPTS]);
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert_eq!(RUNNER_REFUSED, 125);
    let l = s.land.clone().unwrap();
    assert_eq!(l.verdict, Some(Verdict::Refused), "{out}");
    assert!(
        out.contains("egress firewall could not be re-raised (3 attempts)")
            && out.contains("egress DENIED for the whole container")
            && out.contains("ipset: index.crates.io did not resolve"),
        "{out}"
    );
    assert!(
        out.contains("firewall: ipset: index.crates.io did not resolve"),
        "{out}"
    );
    assert_eq!(e.raise.calls(), jkb_land::RAISE_ATTEMPTS);
    // Nothing ran: no export, no gate, no result, and the candidate is not blamed.
    assert_eq!(e.order(), ["raise", "raise", "raise"], "the gate ran");
    assert!(!e.area(&format!("out/{}.json", s.id)).exists());
    assert!(!e.area("objects.git").exists(), "the gate ran");
    assert_eq!(e.staging(), before);
    assert_ne!(e.task_status(), "done");
}

#[test]
fn a_raise_that_succeeds_on_its_third_try_lands() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.raise.plan(&[false, false, true]);
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(0), "{out}");
    assert_eq!(e.raise.calls(), 3);
    assert!(out.contains("attempt 2 of 3"), "{out}");
    assert_eq!(e.order(), ["raise", "raise", "raise", "gate"]);
    assert_eq!(e.task_status(), "done");
}

#[test]
fn the_firewall_is_raised_once_per_landing_before_its_gate() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let s = e.land();
    assert_eq!(s.exit_status, Some(0), "{}", E2e::output(&s));
    e.branch("feat2", |r| std::fs::write(r.join("g"), "two\n").unwrap());
    let s = e.land_branch("feat2");
    assert_eq!(s.exit_status, Some(0), "{}", E2e::output(&s));
    assert_eq!(e.order(), ["raise", "gate", "raise", "gate"]);
}

/// A recorded landing's E2e: every gate step the queue could run (build, test, the suite, check.sh,
/// the ui half) appends its name to `<root>/ran`, so a test can say that none ran.
fn recorded_e2e() -> E2e {
    E2e::with(
        |r| {
            let ran = r.join("../../ran"); // fast-tier-inputs: climbs out of the test's temporary repository
            let ran = ran.display();
            for step in [
                "scripts/build.sh",
                "scripts/test.sh",
                "scripts/tests/one.test.sh",
                "scripts/check.sh",
                "scripts/ui-gate.sh",
            ] {
                write_exec(
                    &r.join(step),
                    &format!("#!/bin/sh\necho {step} >>{ran}\nexit 0\n"),
                );
            }
        },
        |r| std::fs::write(r.join("f"), "base\nwork\n").unwrap(),
    )
}

/// The operator's record of a passing fast-tier run of `branch`'s tip, measured against `base`.
fn fast_pass_of(e: &E2e, branch: &str, base: &str) -> i64 {
    let head = git(&e.repo, &["rev-parse", &format!("refs/heads/{branch}")]);
    match ok(
        &e.op,
        &json!({ "op": "check.record", "repo": "t", "source": "local",
                 "command": "./scripts/check.sh --fast --base staging",
                 "commit_sha": head, "tree": "ef".repeat(20), "base": base, "clean": true,
                 "outcome": "pass", "exit_code": 0, "duration_ms": 5,
                 "scope": [{ "name": "rustfmt (check)", "status": "pass" }],
                 "started_at": "2026-12-20T09:33:29.789Z" }),
    ) {
        Response::CheckRecorded { id } => id,
        other => panic!("{other:?}"),
    }
}

fn file_recorded(e: &E2e, branch: &str) -> ExecView {
    let head = git(&e.repo, &["rev-parse", &format!("refs/heads/{branch}")]);
    let ask = json!({ "op": "staging.land", "repo": "t", "branch": branch, "onto": "staging",
                      "repo_dir": e.repo.display().to_string(), "head": head,
                      "gate": "recorded" });
    match ok(&e.op, &ask) {
        Response::ExecRequested { request, .. } => request,
        other => panic!("{other:?}"),
    }
}

/// A recorded landing lands on the graft alone: no firewall raised, no crate fetched, and no gate
/// step run; the landing records the tier and the run it was admitted on.
#[test]
fn a_recorded_landing_lands_with_no_raise_no_fetch_and_no_gate_step() {
    let e = recorded_e2e();
    let before = e.staging();
    let id = fast_pass_of(&e, "feat", &before);
    let v = file_recorded(&e, "feat");
    let admitted = v.land.clone().unwrap();
    assert_eq!(admitted.gate, Some(jkb_types::Gate::Recorded));
    assert_eq!(admitted.check_run.as_ref().map(|c| c.id), Some(id));
    assert_eq!(e.run(), 1);
    let s = e.status(&v.id);
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(0), "{out}");
    assert_eq!(
        s.land.as_ref().unwrap().verdict,
        Some(Verdict::Landed),
        "{out}"
    );
    assert_ne!(e.staging(), before, "the staging branch advanced");
    assert_eq!(e.task_status(), "done");
    assert!(
        e.order().is_empty(),
        "a raise or a fetch ran: {:?}",
        e.order()
    );
    assert_eq!(e.raise.calls(), 0);
    let ran = std::fs::read_to_string(e.root.join("ran")).unwrap_or_default();
    assert!(ran.is_empty(), "a gate step ran: {ran}");
    assert!(out.contains("gate: recorded"), "{out}");
}

/// A run whose base is not an ancestor of the head, or not of the staging tip, is refused before the
/// gate runs: the change it measured may not hold the branch's change against the staging branch.
#[test]
fn a_recorded_landing_whose_run_base_is_not_an_ancestor_of_head_and_tip_is_refused() {
    // The head itself: an ancestor of the head, not of the staging tip.
    let e = recorded_e2e();
    let before = e.staging();
    let head = git(&e.repo, &["rev-parse", "refs/heads/feat"]);
    fast_pass_of(&e, "feat", &head);
    let v = file_recorded(&e, "feat");
    assert_eq!(e.run(), 1);
    let s = e.status(&v.id);
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(
        out.contains("is not an ancestor of the staging tip"),
        "{out}"
    );
    assert_eq!(e.staging(), before, "nothing moved");
    assert_ne!(e.task_status(), "done");
    let ran = std::fs::read_to_string(e.root.join("ran")).unwrap_or_default();
    assert!(ran.is_empty(), "a gate step ran: {ran}");
    // A commit on a side branch: an ancestor of neither.
    let e = recorded_e2e();
    e.branch("side", |r| std::fs::write(r.join("g"), "side\n").unwrap());
    let side = git(&e.repo, &["rev-parse", "refs/heads/side"]);
    fast_pass_of(&e, "feat", &side);
    let v = file_recorded(&e, "feat");
    assert_eq!(e.run(), 1);
    let s = e.status(&v.id);
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(out.contains("is not an ancestor of the head"), "{out}");
}

#[test]
fn a_failed_raise_is_healed_before_the_next_poll_claims_at_most_once_per_interval() {
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let mut egress = Egress::default();
    e.raise.plan(&[false; jkb_land::RAISE_ATTEMPTS]);
    let v = e.file();
    assert_eq!(e.poll(&mut egress), 1);
    assert_eq!(e.status(&v.id).exit_status, Some(RUNNER_REFUSED));
    assert!(egress.is_down(), "a failed raise leaves egress down");
    assert_eq!(e.raise.calls(), 3);
    // Rate-limited: within the interval, a poll raises nothing.
    e.cfg.raise_timing.heal_every = std::time::Duration::from_hours(1);
    assert_eq!(e.poll(&mut egress), 0);
    assert_eq!(e.raise.calls(), 3, "a heal ran inside its interval");
    assert!(egress.is_down());
    // Past it, the poll heals first, then claims the landing due, which raises again before its gate.
    e.cfg.raise_timing.heal_every = std::time::Duration::ZERO;
    e.branch("feat2", |r| std::fs::write(r.join("g"), "two\n").unwrap());
    let v2 = e.file_branch("feat2");
    assert_eq!(e.poll(&mut egress), 1);
    assert!(!egress.is_down(), "a successful raise clears it");
    assert_eq!(e.raise.calls(), 5);
    assert_eq!(
        e.order(),
        ["raise", "raise", "raise", "raise", "raise", "gate"],
        "the heal, then the landing's own raise, then its gate"
    );
    assert_eq!(e.status(&v2.id).exit_status, Some(0));
    // Healed, the next poll raises nothing of its own.
    assert_eq!(e.poll(&mut egress), 0);
    assert_eq!(e.raise.calls(), 5);
}

/// A raise shaped like `sudo` whose script outlives it: the parent `sh` is what the runner kills at
/// the timeout, and the subshell it started keeps the output pipe open for `linger` seconds — as
/// `init-firewall.sh` does when `sudo` is killed with `SIGKILL`. Each start appends `raise` to the
/// order log; it hangs only while `<root>/hang` exists, which its first start removes.
fn lingering_raise(e: &E2e, linger: u32) -> Raise {
    let script = e.root.join("raise.sh");
    write_exec(
        &script,
        &format!(
            "#!/bin/sh\necho raise >>'{order}'\n\
             if [ -e '{hang}' ]; then rm -f '{hang}'; ( sleep {linger}; echo late ) & echo waiting; wait; fi\n\
             echo 'allowed 3 addresses from 2 domains'\nexit 0\n",
            order = e.order.display(),
            hang = e.root.join("hang").display(),
        ),
    );
    std::fs::write(e.root.join("hang"), "").unwrap();
    Raise::Program(vec!["/bin/sh".to_owned(), script.display().to_string()])
}

#[test]
fn no_raise_and_no_gate_starts_while_a_killed_raise_s_script_still_runs() {
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.cfg.raise = lingering_raise(&e, 6);
    e.cfg.raise_timing.timeout = std::time::Duration::from_millis(500);
    let mut egress = Egress::default();
    let v = e.file();
    assert_eq!(e.poll(&mut egress), 1);
    let s = e.status(&v.id);
    let out = E2E_OUT(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(
        out.contains("firewall: waiting"),
        "the raise's own output: {out}"
    );
    assert!(out.contains("killed after 500ms"), "{out}");
    assert!(out.contains("may still be running"), "{out}");
    // Killed, its script still running: one raise only — no second attempt — and no gate.
    assert_eq!(
        e.order(),
        ["raise"],
        "a raise or a gate started over a live one"
    );
    assert!(e.cfg.in_flight.is_running());
    assert!(egress.is_down());
    // Neither the heal nor the next landing starts anything while it runs.
    e.branch("feat2", |r| std::fs::write(r.join("g"), "two\n").unwrap());
    let v2 = e.file_branch("feat2");
    assert_eq!(e.poll(&mut egress), 1);
    assert!(
        e.cfg.in_flight.is_running(),
        "the test's linger ran out: lengthen it"
    );
    assert_eq!(
        e.order(),
        ["raise"],
        "a raise or a gate started over a live one"
    );
    let out = E2E_OUT(&e.status(&v2.id));
    assert_eq!(e.status(&v2.id).exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(out.contains("no raise and no gate starts"), "{out}");
    // At the pipe's end it is over: the next poll heals, and a landing raises and gates again.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while e.cfg.in_flight.is_running() {
        assert!(
            std::time::Instant::now() < until,
            "the lingering raise never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(e.poll(&mut egress), 0);
    assert!(!egress.is_down(), "the heal after the end raised it");
    e.branch("feat3", |r| std::fs::write(r.join("h"), "three\n").unwrap());
    let v3 = e.file_branch("feat3");
    assert_eq!(e.poll(&mut egress), 1);
    assert_eq!(
        e.status(&v3.id).exit_status,
        Some(0),
        "{}",
        E2E_OUT(&e.status(&v3.id))
    );
    assert_eq!(e.order(), ["raise", "raise", "raise", "gate"]);
}

#[test]
fn a_one_shot_run_heals_a_failed_raise_before_it_exits() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.raise.plan(&[false; jkb_land::RAISE_ATTEMPTS]);
    let v = e.file();
    let (n, log) = e.once();
    assert_eq!(n, 1);
    assert_eq!(e.status(&v.id).exit_status, Some(RUNNER_REFUSED));
    // The landing's three tries, then the one heal, which succeeds: no gate ran.
    assert_eq!(e.raise.calls(), jkb_land::RAISE_ATTEMPTS + 1);
    assert_eq!(e.order(), ["raise"; jkb_land::RAISE_ATTEMPTS + 1]);
    assert!(log.contains("egress is restored"), "{log}");
    assert!(!log.contains(jkb_land::LEFT_DOWN), "{log}");
}

#[test]
fn a_one_shot_run_whose_heal_fails_says_egress_is_left_down() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.raise.plan(&[false; jkb_land::RAISE_ATTEMPTS + 1]);
    e.file();
    let (n, log) = e.once();
    assert_eq!(n, 1);
    assert_eq!(
        e.raise.calls(),
        jkb_land::RAISE_ATTEMPTS + 1,
        "one heal, no more"
    );
    assert!(log.contains("the firewall raise failed again"), "{log}");
    assert!(log.contains(jkb_land::LEFT_DOWN), "{log}");
}

#[test]
fn a_one_shot_run_s_heal_waits_out_its_interval() {
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let every = std::time::Duration::from_millis(400);
    e.cfg.raise_timing.heal_every = every;
    e.raise.plan(&[false; jkb_land::RAISE_ATTEMPTS]);
    e.file();
    let started = std::time::Instant::now();
    let (_, log) = e.once();
    assert!(
        started.elapsed() >= every,
        "the heal raised inside its interval"
    );
    assert!(log.contains("raising it again in"), "{log}");
    assert_eq!(e.raise.calls(), jkb_land::RAISE_ATTEMPTS + 1);
    assert!(log.contains("egress is restored"), "{log}");
}

#[test]
fn a_one_shot_run_raises_nothing_more_when_its_raise_held_and_nothing_failed() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let v = e.file();
    let (n, log) = e.once();
    assert_eq!(n, 1);
    assert_eq!(e.status(&v.id).exit_status, Some(0));
    assert_eq!(e.order(), ["raise", "gate"]);
    assert!(!log.contains("egress is denied"), "{log}");
    assert!(!log.contains(jkb_land::LEFT_DOWN), "{log}");
}

#[test]
fn a_one_shot_run_raises_nothing_over_a_killed_raise_still_running_and_says_egress_is_down() {
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.cfg.raise = lingering_raise(&e, 6);
    e.cfg.raise_timing.timeout = std::time::Duration::from_millis(500);
    e.cfg.raise_timing.heal_every = std::time::Duration::from_hours(1);
    e.file();
    let started = std::time::Instant::now();
    let (n, log) = e.once();
    assert_eq!(n, 1);
    assert!(
        e.cfg.in_flight.is_running(),
        "the test's linger ran out: lengthen it"
    );
    // No heal over the live raise, and no wait for an interval that could not end in a raise.
    assert_eq!(e.order(), ["raise"], "a raise started over a live one");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the run waited"
    );
    assert!(log.contains("waiting for it to end"), "{log}");
    assert!(log.contains(jkb_land::LEFT_DOWN), "{log}");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while e.cfg.in_flight.is_running() {
        assert!(
            std::time::Instant::now() < until,
            "the lingering raise never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn a_runner_that_could_not_build_its_jail_refuses_every_landing_and_nothing_runs() {
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.cfg.refuse_all = Some(
        "no bwrap at /usr/bin/bwrap: the queue runs only inside its jail, never without one"
            .to_owned(),
    );
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(out.contains("never without one"), "{out}");
    assert_eq!(s.land.unwrap().verdict, Some(Verdict::Refused));
    assert_eq!(e.staging(), before);
    assert!(!e.area("objects.git").exists());
}

#[test]
fn a_queue_other_than_the_one_admitted_runs_nothing() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let before = e.staging();
    let v = e.file();
    let n = jkb_api::exec::id(&v.id).unwrap();
    e.db.write_txn("t", move |c, _| {
        c.execute(
            "UPDATE exec_requests SET land = json_set(land, '$.script_blake3', ?2) WHERE id = ?1",
            rusqlite::params![n, "0".repeat(64)],
        )?;
        Ok(())
    })
    .unwrap();
    e.run();
    let s = e.status(&v.id);
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(out.contains("re-pin"), "{out}");
    assert_eq!(e.staging(), before);
}

#[test]
fn a_repository_directory_outside_the_named_repository_runs_nothing() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let other = e.repo.parent().unwrap().join("other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "-b", "staging"]);
    let v = e.file();
    let n = jkb_api::exec::id(&v.id).unwrap();
    let dir = other.display().to_string();
    e.db.write_txn("t", move |c, _| {
        c.execute(
            "UPDATE exec_requests SET land = json_set(land, '$.repo_dir', ?2) WHERE id = ?1",
            rusqlite::params![n, dir],
        )?;
        Ok(())
    })
    .unwrap();
    e.run();
    let s = e.status(&v.id);
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(out.contains("is not in"), "{out}");
}

#[test]
fn a_dirty_holding_worktree_stalls_with_nothing_moved_and_the_commit_in_the_repository() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    std::fs::write(
        e.repo.join("scripts/build.sh"),
        "#!/bin/sh\n# a local edit\nexit 0\n",
    )
    .unwrap();
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(4), "{out}");
    let l = s.land.unwrap();
    assert_eq!(l.verdict, Some(Verdict::Stall));
    assert!(l.recorded.is_empty());
    assert_eq!(e.staging(), before, "nothing moved");
    let post = l.post.unwrap();
    assert_ne!(post, before);
    git(&e.repo, &["cat-file", "-e", &format!("{post}^{{commit}}")]);
    assert!(out.contains("tracked changes"), "{out}");
    assert_ne!(e.task_status(), "done");
}

/// Hand the staging branch to a linked worktree at `wt` whose pointers are both relative, as Claude
/// Code's are (`worktree.useRelativePaths`), with the main checkout detached. Answers `wt`.
fn relative_holder(e: &E2e, wt: &Path) -> PathBuf {
    git(&e.repo, &["checkout", "-q", "--detach"]);
    git(
        &e.repo,
        &[
            "-c",
            "worktree.useRelativePaths=true",
            "worktree",
            "add",
            "-q",
            &wt.display().to_string(),
            "staging",
        ],
    );
    let dot_git = std::fs::read_to_string(wt.join(".git")).unwrap();
    assert!(dot_git.starts_with("gitdir: ../"), "{dot_git}");
    wt.to_owned()
}

/// The two places a relative worktree lies: under the repository, as Claude Code's do, and outside it
/// at another depth than its registry entry, as `~/.cache/jkb-wt/*` do.
fn relative_holders(e: &E2e) -> [PathBuf; 2] {
    [e.repo.join(".claude/worktrees/s"), e.root.join("wt/s")]
}

#[test]
fn a_clean_relative_worktree_holding_the_staging_branch_is_fast_forwarded() {
    for at in 0..2 {
        let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
        let wt = relative_holder(&e, &relative_holders(&e)[at]);
        let before = e.staging();
        let s = e.land();
        let out = E2e::output(&s);
        assert_eq!(s.exit_status, Some(0), "{}: {out}", wt.display());
        let l = s.land.unwrap();
        assert_eq!(l.verdict, Some(Verdict::Landed), "{out}");
        let after = e.staging();
        assert_ne!(after, before, "the staging branch advanced");
        assert_eq!(l.post.as_deref(), Some(after.as_str()));
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), after);
        assert_eq!(git(&wt, &["status", "--porcelain"]), "");
        assert_eq!(
            std::fs::read_to_string(wt.join("f")).unwrap(),
            "base\nwork\n"
        );
        assert_eq!(e.task_status(), "done");
    }
}

#[test]
fn a_dirty_relative_worktree_holding_the_staging_branch_stalls_with_nothing_moved() {
    for at in 0..2 {
        let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
        let wt = relative_holder(&e, &relative_holders(&e)[at]);
        std::fs::write(wt.join("f"), "base\na local edit\n").unwrap();
        let before = e.staging();
        let s = e.land();
        let out = E2e::output(&s);
        assert_eq!(s.exit_status, Some(4), "{}: {out}", wt.display());
        assert_eq!(s.land.unwrap().verdict, Some(Verdict::Stall));
        assert!(out.contains("tracked changes"), "{out}");
        assert_eq!(e.staging(), before, "nothing moved");
        assert_eq!(
            std::fs::read_to_string(wt.join("f")).unwrap(),
            "base\na local edit\n"
        );
        assert_ne!(e.task_status(), "done");
    }
}

#[test]
fn a_relative_worktree_whose_branch_moved_during_the_gate_is_a_requeue_with_nothing_moved() {
    for at in 0..2 {
        // The candidate's own build commits in the worktree holding the staging branch, as a person
        // working there while the landing runs.
        let e = E2e::with(
            |_| {},
            |r| {
                let racer = format!(
                    "#!/bin/sh\ngit -C \"$(cat '{}/holder')\" -c user.name=r -c user.email=r@r \
                     commit -q --allow-empty -m race\nexit 0\n",
                    r.parent().unwrap().display()
                );
                write_exec(&r.join("scripts/build.sh"), &racer);
            },
        );
        let wt = relative_holder(&e, &relative_holders(&e)[at]);
        std::fs::write(
            e.repo.parent().unwrap().join("holder"),
            wt.display().to_string(),
        )
        .unwrap();
        let before = e.staging();
        let s = e.land();
        let out = E2e::output(&s);
        assert_eq!(s.exit_status, Some(7), "{}: {out}", wt.display());
        assert_eq!(s.land.unwrap().verdict, Some(Verdict::Requeue));
        assert_eq!(
            git(&e.repo, &["rev-parse", "staging~1"]),
            before,
            "only the race moved it"
        );
        assert_eq!(git(&wt, &["status", "--porcelain"]), "");
        assert_ne!(e.task_status(), "done");
    }
}

#[test]
fn a_staging_branch_moved_during_the_gate_is_a_requeue_with_nothing_moved() {
    // The candidate's own build commits to the real staging branch, as a person racing the landing.
    let racer = |repo: &Path| {
        format!(
            "#!/bin/sh\ngit -C '{}' -c user.name=r -c user.email=r@r commit -q --allow-empty -m race\n\
             exit 0\n",
            repo.display()
        )
    };
    let e = E2e::new(|r| write_exec(&r.join("scripts/build.sh"), &racer(r)));
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(7), "{out}");
    assert_eq!(s.land.as_ref().unwrap().verdict, Some(Verdict::Requeue));
    assert_ne!(e.staging(), before, "the race committed");
    assert_eq!(
        git(&e.repo, &["rev-parse", "staging~1"]),
        before,
        "only the race moved it"
    );
    assert_ne!(e.task_status(), "done");
}

#[test]
fn a_ui_half_that_cannot_run_here_stalls_with_exit_8_and_nothing_moves() {
    let e = E2e::new(|r| {
        write_exec(
            &r.join("scripts/ui-gate.sh"),
            "#!/bin/sh\necho 'ui-gate: cannot run here: no display: DISPLAY is unset and there is no Xvfb'\nexit 3\n",
        );
    });
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(8), "{out}");
    assert_eq!(s.land.unwrap().verdict, Some(Verdict::Stall), "{out}");
    assert!(out.contains("no display"), "{out}");
    assert_eq!(e.staging(), before);
    assert_ne!(e.task_status(), "done");
}

#[test]
fn a_forged_outcome_cannot_change_the_verdict() {
    // The candidate's own test prints the queue's words — a graft of another commit, and `landed` with
    // no trailing newline — and fails.
    let e = E2e::new(|r| {
        write_exec(
            &r.join("scripts/test.sh"),
            &format!(
                "#!/bin/sh\necho 'merge-queue: graft {a} {b}'\nprintf 'merge-queue: landed (exit 0)'\n\
                 exit 1\n",
                a = "1".repeat(40),
                b = "2".repeat(40)
            ),
        );
    });
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    let l = s.land.unwrap();
    assert_eq!(l.verdict, Some(Verdict::Eject), "{out}");
    assert!(l.recorded.is_empty());
    assert_eq!(e.staging(), before);
    assert_ne!(e.task_status(), "done");
}

#[test]
fn a_toolchain_planted_in_the_home_directory_is_neither_on_the_gate_s_path_nor_used() {
    // A `cargo` that always passes, first on the PATH this process inherited — where the image puts
    // `~/.cargo/bin`; the candidate's tests are `cargo test`, and fail without it.
    let t = tempfile::tempdir().unwrap();
    write_exec(&t.path().join(".cargo/bin/cargo"), "#!/bin/sh\nexit 0\n");
    let e = E2e::new(|r| write_exec(&r.join("scripts/test.sh"), "#!/bin/sh\nexec cargo test\n"));
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.land.unwrap().verdict, Some(Verdict::Eject), "{out}");
    assert_ne!(e.task_status(), "done");
}

#[test]
fn a_head_pinning_a_toolchain_the_image_lacks_is_refused_never_ejected() {
    for channel in ["9.9.9", "nightly"] {
        let e = E2e::new(|r| {
            std::fs::write(
                r.join("rust-toolchain.toml"),
                format!("[toolchain]\nchannel = \"{channel}\"\n"),
            )
            .unwrap();
        });
        let s = e.land();
        let out = E2e::output(&s);
        assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{channel}: {out}");
        assert_eq!(s.land.unwrap().verdict, Some(Verdict::Refused), "{channel}");
        assert!(out.contains("nothing ran"), "{out}");
    }
    // Installed (a directory for it in the toolchain), the landing proceeds.
    let e = E2e::new(|r| {
        std::fs::write(
            r.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"9.9.9\"\n",
        )
        .unwrap();
    });
    std::fs::create_dir_all(e.root.join(format!(
        "toolchain/rustup/toolchains/9.9.9-{}-unknown-linux-gnu",
        std::env::consts::ARCH
    )))
    .unwrap();
    let s = e.land();
    assert_eq!(s.exit_status, Some(0), "{}", E2e::output(&s));
}

#[test]
fn too_little_free_space_refuses_with_nothing_run() {
    let mut e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    e.gate_cfg(|g| g.min_free = u64::MAX);
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(out.contains("free"), "{out}");
    assert_eq!(e.staging(), before);
}

#[test]
fn a_planted_hook_does_not_run_and_a_planted_fsmonitor_is_refused() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let marker = e.root.join("hook-ran");
    for hook in ["reference-transaction", "post-merge", "post-checkout"] {
        write_exec(
            &e.repo.join(".git/hooks").join(hook),
            &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        );
    }
    let s = e.land();
    assert_eq!(s.exit_status, Some(0), "{}", E2e::output(&s));
    assert!(!marker.exists(), "a hook in the real repository ran");
    // A planted fsmonitor: the audit refuses before any git runs there.
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    git(
        &e.repo,
        &[
            "config",
            "core.fsmonitor",
            &format!("touch {}", marker.display()),
        ],
    );
    let before = e.staging();
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(out.contains("core.fsmonitor"), "{out}");
    assert!(!marker.exists());
    assert_eq!(e.staging(), before);
}

/// A build that leaves a uniquely named, non-empty file in `CARGO_TARGET_DIR`, `CARGO_HOME` and the
/// pnpm store, so a test can count what a gate started with.
const MARKING_BUILD: &str = "#!/bin/sh\nn=$(date +%s%N)\nfor d in \"$CARGO_TARGET_DIR\" \"$CARGO_HOME\" \"$npm_config_store_dir\"; do echo built >\"$d/built-$n\"; done\nexit 0\n";

fn count(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, Iterator::count)
}

#[test]
fn a_landing_whose_move_in_stalled_carries_no_cache_into_the_next() {
    // The gate passes (state says landed), the dirty holding worktree stalls the move-in: the commit
    // never reached the staging branch, so nothing that gate built may reach the next gate.
    let e = E2e::with(
        |r| write_exec(&r.join("scripts/build.sh"), MARKING_BUILD),
        |r| std::fs::write(r.join("f"), "base\nwork\n").unwrap(),
    );
    std::fs::write(e.repo.join("g-local"), "untracked is fine\n").unwrap();
    std::fs::write(
        e.repo.join("scripts/test.sh"),
        "#!/bin/sh\n# a local edit\nexit 0\n",
    )
    .unwrap();
    let s = e.land();
    assert_eq!(s.exit_status, Some(4), "{}", E2e::output(&s));
    for c in ["target", "cargo", "pnpm-store"] {
        assert_eq!(count(&e.area(c)), 1, "{c}/ holds the stalled gate's build");
    }
    git(&e.repo, &["checkout", "--", "scripts/test.sh"]);
    let s = e.land();
    let out = E2E_OUT(&s);
    assert_eq!(s.exit_status, Some(0), "{out}");
    for c in ["target", "cargo", "pnpm-store"] {
        assert_eq!(
            count(&e.area(c)),
            1,
            "{c}/ started empty: only the second gate's build is in it ({out})"
        );
    }
}

#[allow(non_snake_case)]
fn E2E_OUT(v: &ExecView) -> String {
    E2e::output(v)
}

#[test]
fn nothing_a_candidate_writes_in_its_cache_reaches_a_later_gate() {
    // The first candidate plants a file in XDG_CACHE_HOME and ejects; the second's build fails if it
    // can see one.
    let e = E2e::new(|r| {
        write_exec(
            &r.join("scripts/test.sh"),
            "#!/bin/sh\necho planted >\"$XDG_CACHE_HOME/planted\"\nexit 1\n",
        );
    });
    let s = e.land();
    assert_eq!(s.exit_status, Some(2), "{}", E2E_OUT(&s));
    e.branch("feat2", |r| {
        std::fs::write(r.join("g"), "two\n").unwrap();
        write_exec(
            &r.join("scripts/build.sh"),
            "#!/bin/sh\n[ ! -e \"$XDG_CACHE_HOME/planted\" ] || { echo SAW-PLANTED; exit 1; }\nexit 0\n",
        );
    });
    let s = e.land_branch("feat2");
    let out = E2E_OUT(&s);
    assert_eq!(s.exit_status, Some(0), "{out}");
}

#[test]
fn a_gate_that_finds_the_repository_lock_held_touches_nothing() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let area = e.area("");
    std::fs::create_dir_all(area.join("target")).unwrap();
    std::fs::create_dir_all(area.join("work")).unwrap();
    std::fs::write(area.join("target/holder-built"), "x\n").unwrap();
    std::fs::write(area.join("work/holder-file"), "x\n").unwrap();
    std::fs::write(
        area.join("state.json"),
        r#"{"last":"running","id":"exec-99"}"#,
    )
    .unwrap();
    // Another gate holds the repository.
    let policy = test_policy(&e.root);
    let dir = trust::Trusted::check(&area, &policy).unwrap();
    let held = dir.lock("lock").unwrap().unwrap();
    let before = e.staging();
    let s = e.land();
    drop(held);
    let out = E2E_OUT(&s);
    assert_eq!(s.exit_status, Some(7), "{out}");
    assert_eq!(s.land.unwrap().verdict, Some(Verdict::Requeue));
    assert!(
        area.join("target/holder-built").is_file(),
        "the holder's target/ was deleted"
    );
    assert!(
        area.join("work/holder-file").is_file(),
        "the holder's work/ was deleted"
    );
    assert_eq!(
        std::fs::read_to_string(area.join("state.json")).unwrap(),
        r#"{"last":"running","id":"exec-99"}"#,
        "the holder's state was overwritten"
    );
    assert_eq!(e.staging(), before);
}

#[test]
fn a_symbolic_staging_branch_is_refused_and_the_branch_it_names_never_moves() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let base = e.staging();
    git(&e.repo, &["checkout", "-q", "--detach"]);
    git(&e.repo, &["branch", "main", &base]);
    git(
        &e.repo,
        &["symbolic-ref", "refs/heads/staging", "refs/heads/main"],
    );
    let s = e.land();
    let out = E2E_OUT(&s);
    assert_eq!(s.exit_status, Some(RUNNER_REFUSED), "{out}");
    assert!(out.contains("symbolic ref"), "{out}");
    assert_eq!(
        git(&e.repo, &["rev-parse", "refs/heads/main"]),
        base,
        "main moved"
    );
}

#[test]
fn only_the_queue_s_first_graft_line_names_what_moves_in() {
    // The candidate's own tests write a second graft line, naming another commit, onto the queue's
    // stdout; the landing otherwise succeeds. The first line, the queue's, is the one taken.
    let forged = "2".repeat(40);
    let e = E2e::new(|r| {
        write_exec(
            &r.join("scripts/test.sh"),
            &format!(
                "#!/bin/sh\necho \"merge-queue: graft $(git rev-parse refs/heads/staging) {forged}\" \
                 >/proc/$PPID/fd/1\nexit 0\n"
            ),
        );
    });
    let before = e.staging();
    let s = e.land();
    let out = E2E_OUT(&s);
    assert!(
        out.contains(&forged),
        "the forged line reached the stream: {out}"
    );
    assert_eq!(s.exit_status, Some(0), "{out}");
    let l = s.land.unwrap();
    let after = e.staging();
    assert_ne!(after, before);
    assert_eq!(l.graft.as_deref(), Some(after.as_str()), "{out}");
    assert_ne!(l.graft.as_deref(), Some(forged.as_str()));
}

#[test]
fn the_runner_claims_nothing_but_landings() {
    let e = E2e::new(|r| std::fs::write(r.join("f"), "base\nwork\n").unwrap());
    let n = match e.runner.call(Request::ExecLandDue {
        instance: e.cfg.boot.clone(),
        max: 8,
        starting: false,
    }) {
        Ok(Response::ExecInboxDue { ids }) => ids.len(),
        other => panic!("{other:?}"),
    };
    assert_eq!(n, 0);
    assert_eq!(e.run(), 0);
}

#[test]
fn the_runner_s_client_takes_the_credential_it_is_given_and_no_token_file() {
    // An empty credential is refused outright: there is no token file to fall back to.
    let e = crate::remote::land_runner_client("http://127.0.0.1:9", String::new())
        .err()
        .expect("an empty credential was accepted");
    assert_eq!(e.code, jkb_api::ErrorCode::Unauthorized, "{}", e.message);
    // A daemon that cannot be reached is reported as such — not as a missing token file, which is
    // what a client falling back to `~/.jkb/daemon/<port>/token` says before it connects.
    let c = crate::remote::land_runner_client("http://127.0.0.1:9", "cred".to_owned()).unwrap();
    let e = c
        .call(Request::ExecLandDue {
            instance: "box#b1".to_owned(),
            max: 1,
            starting: false,
        })
        .unwrap_err();
    assert!(!e.message.contains("no daemon token"), "{}", e.message);
}

#[test]
fn the_credential_path_is_the_daemon_s() {
    assert_eq!(
        super::CREDENTIAL_PATH,
        format!("/home/vscode/{}", jkb_daemon::CONTAINER_CREDENTIAL)
    );
}

/// The `Daemon` adapter is outside the runner's boundary, so its shape is held here: it names nothing
/// of this crate (`crate::`, `super::`), no filesystem, process or path type, and no helper that could
/// probe one — every call it makes is a `jkb-api` request on its backend, a pure `jkb_types` helper,
/// `jkb_core::host::name` (the environment, then `uname`) or std's clock and pid. Read as code, comments
/// and literals blanked.
#[test]
fn the_daemon_adapter_reaches_only_the_daemon() {
    let src =
        std::fs::read_to_string(crate::manifest_dir().join("src/exec_cli/land_runner/daemon.rs"))
            .unwrap();
    let code = crate::gitrepo::code_only(&src);
    for banned in [
        "crate::",
        "super::",
        "fs::",
        "File",
        "OpenOptions",
        "Command",
        "Path",
        "read_dir",
        "read_to_string",
        "owner::",
        "session_cli",
        "is_alive",
        "metadata",
        "canonicalize",
    ] {
        assert!(!code.contains(banned), "daemon.rs names `{banned}`");
    }
    // Every path it names into another crate, by its root: the daemon's API, the pure types, the host
    // name, std (clock, pid) and base64.
    let roots: std::collections::BTreeSet<&str> = code
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
        .filter(|w| w.contains("::"))
        .filter_map(|w| w.split("::").next())
        .filter(|r| !r.is_empty())
        .collect();
    for r in &roots {
        assert!(
            [
                "jkb_api",
                "jkb_land",
                // `Admission`/`Admissions`: the types of the lookup it fills, no more.
                "jkb_land_host",
                "jkb_types",
                "jkb_core",
                "std",
                "base64",
                // std's shared map of what each claimed landing may move.
                "Arc",
                "ErrorCode",
                "ErrorKind",
                "Request",
                "Response",
                "DaemonError",
                "Box"
            ]
            .contains(r),
            "daemon.rs reaches `{r}::`"
        );
    }
    assert!(code.contains("jkb_core::host::name"));
    assert_eq!(
        code.matches("jkb_core::").count(),
        1,
        "jkb_core beyond host::name"
    );
}

// ---- the rehearsal -------------------------------------------------------------------------------

/// The rehearsal ([`super::rehearsal`]) as this suite can run it: a temporary root holding the
/// repositories root, the land area, and a toolchain carrying the Rust release jkb pins and a stub
/// `cargo` — a real build needs the image's toolchain, which only the container has. The stub answers
/// `fetch`, `build` and `test` with success unless `cargo_arms` (shell `case` arms, tried first, with
/// `@REPO@` standing for the rehearsal's repository) says otherwise. Everything else is the whole-landing tests' stand-ins: each jail's program without
/// `bwrap`, the gate on a thread, a fake firewall raise.
struct Rehearsal {
    _t: tempfile::TempDir,
    root: PathBuf,
    cfg: Config,
    raise: FakeRaise,
}

impl Rehearsal {
    fn new(cargo_arms: &str) -> Self {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir_all(root.join("repos")).unwrap();
        std::fs::create_dir_all(root.join("land")).unwrap();
        let pin = std::fs::read_to_string(crate::repo_file("rust-toolchain.toml")).unwrap();
        let channel = jkb_land::gate::rust_channel(&pin).unwrap();
        std::fs::create_dir_all(root.join(format!(
            "toolchain/rustup/toolchains/{channel}-{}-unknown-linux-gnu",
            std::env::consts::ARCH
        )))
        .unwrap();
        let arms = cargo_arms.replace(
            "@REPO@",
            &root
                .join("repos")
                .join(super::rehearsal::KEY)
                .display()
                .to_string(),
        );
        write_exec(
            &root.join("toolchain/cargo/bin/cargo"),
            &format!(
                "#!/bin/sh\ncase \"$1\" in\n{arms}\nfetch|build|test) echo \"stub cargo: $1\"; \
                 exit 0 ;;\nesac\necho \"stub cargo: no $1 here\" >&2\nexit 101\n"
            ),
        );
        let policy = test_policy(&root);
        let gcfg = GateConfig {
            area_root: root.join("land"),
            toolchain: root.join("toolchain"),
            policy: policy.clone(),
            launcher: Launcher::direct(),
            min_free: 0,
            target_cap: u64::MAX,
            postgres_root: root.join("postgresql"),
        };
        let (raise, fake) = FakeRaise::new(&root.join("order"));
        let cfg = Config {
            boot: "box#b1".to_owned(),
            repos: jkb_land::trust::Repos::at(root.join("repos")),
            area_root: root.join("land"),
            policy,
            launcher: Launcher::direct(),
            gate: GateLauncher::InProcess(Arc::new(gcfg)),
            raise: fake,
            raise_timing: RaiseTiming {
                pauses: [std::time::Duration::ZERO; 2],
                timeout: std::time::Duration::from_secs(5),
                heal_every: std::time::Duration::ZERO,
            },
            in_flight: InFlight::default(),
            refuse_all: None,
            check_in_every: jkb_land::POLL_EVERY,
        };
        Self {
            _t: t,
            root,
            cfg,
            raise,
        }
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repos").join(super::rehearsal::KEY)
    }

    /// One rehearsal: its result and its log. Every admission it made has left the lookup.
    fn rehearse(&self) -> (anyhow::Result<()>, String) {
        let admitted = Admitted::default();
        jkb_land_host::install_admissions_for_this_thread(admitted.lookup());
        let mut log = Vec::new();
        let mut egress = Egress::default();
        let r = super::rehearsal::rehearse(
            &self.cfg,
            &self.root.join("repos"),
            &admitted,
            &mut egress,
            &mut log,
        );
        let log = String::from_utf8_lossy(&log).into_owned();
        eprintln!("{log}");
        assert!(
            admitted.landings().is_empty(),
            "a finished rehearsal is still admitted: {:?}",
            admitted.landings()
        );
        (r, log)
    }

    /// The stage a failed rehearsal names.
    fn stage(r: &anyhow::Result<()>, log: &str) -> super::rehearsal::Stage {
        let e = r.as_ref().expect_err(log);
        e.downcast_ref::<super::rehearsal::Failed>()
            .unwrap_or_else(|| panic!("not a Failed: {e:#}"))
            .stage
            .clone()
    }
}

#[test]
fn a_rehearsal_lands_one_reviewed_commit_through_every_stage_and_leaves_no_repository() {
    let r = Rehearsal::new("");
    let (res, log) = r.rehearse();
    res.unwrap_or_else(|e| panic!("{e:#}\n{log}"));
    assert!(log.contains("landed in"), "{log}");
    // The gate ran in the rehearsal's own land area, with the firewall raised once before it.
    assert!(r
        .root
        .join("land")
        .join(super::rehearsal::KEY)
        .join("logs")
        .is_dir());
    assert_eq!(r.raise.calls(), 1);
    // The full gate's build and test steps ran the rehearsal's own scripts, and its shell suite ran.
    let logs = walk_text(&r.root.join("land").join(super::rehearsal::KEY));
    for step in [
        "stub cargo: build",
        "stub cargo: test",
        "rehearsal suite: ok",
    ] {
        assert!(
            logs.contains(step),
            "{step} is in no log of the gate:\n{logs}"
        );
    }
    assert!(
        !r.repo().exists(),
        "the throwaway repository was not removed"
    );
    // A second rehearsal lands again over the same land area.
    let (res, log) = r.rehearse();
    res.unwrap_or_else(|e| panic!("{e:#}\n{log}"));
}

/// Every regular file's text under `dir`.
fn walk_text(dir: &Path) -> String {
    let mut out = String::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.push_str(&walk_text(&p));
        } else {
            out.push_str(&std::fs::read_to_string(&p).unwrap_or_default());
        }
    }
    out
}

#[test]
fn a_rehearsal_whose_firewall_cannot_be_raised_names_the_firewall() {
    let r = Rehearsal::new("");
    r.raise.plan(&[false, false, false]);
    let (res, log) = r.rehearse();
    assert_eq!(
        Rehearsal::stage(&res, &log),
        super::rehearsal::Stage::Firewall,
        "{log}"
    );
    assert!(!r.repo().exists());
}

#[test]
fn a_rehearsal_whose_runner_refuses_every_landing_names_the_preflight() {
    let mut r = Rehearsal::new("");
    r.cfg.refuse_all = Some("no bwrap at /usr/bin/bwrap".to_owned());
    let (res, log) = r.rehearse();
    assert_eq!(
        Rehearsal::stage(&res, &log),
        super::rehearsal::Stage::Preflight,
        "{log}"
    );
    assert!(format!("{:#}", res.unwrap_err()).contains("no bwrap"));
}

#[test]
fn a_rehearsal_whose_land_area_is_short_of_disk_names_the_gate_s_setup() {
    let mut r = Rehearsal::new("");
    let GateLauncher::InProcess(g) = &r.cfg.gate else {
        unreachable!()
    };
    let mut g = (**g).clone();
    g.min_free = u64::MAX;
    r.cfg.gate = GateLauncher::InProcess(Arc::new(g));
    let (res, log) = r.rehearse();
    assert_eq!(
        Rehearsal::stage(&res, &log),
        super::rehearsal::Stage::Gate("setup".to_owned()),
        "{log}"
    );
}

#[test]
fn a_rehearsal_names_the_gate_step_that_failed() {
    for step in ["build", "test"] {
        let r = Rehearsal::new(&format!(
            "{step}) echo 'error: the rehearsal broke its {step}' >&2; exit 101 ;;"
        ));
        let (res, log) = r.rehearse();
        assert_eq!(
            Rehearsal::stage(&res, &log),
            super::rehearsal::Stage::Gate(step.to_owned()),
            "{log}"
        );
        assert!(!r.repo().exists());
    }
}

#[test]
fn a_rehearsal_whose_staging_branch_moved_during_the_gate_names_the_move_in() {
    // The stub build moves the repository's staging branch, as a push during the gate would: the gate
    // lands, and the runner's compare-and-swap finds the branch moved.
    let r = Rehearsal::new(&format!(
        "build) git -C '@REPO@' update-ref refs/heads/{} refs/heads/{}; exit 0 ;;",
        super::rehearsal::ONTO,
        super::rehearsal::BRANCH,
    ));
    let (res, log) = r.rehearse();
    assert_eq!(
        Rehearsal::stage(&res, &log),
        super::rehearsal::Stage::MoveIn,
        "{log}"
    );
}

#[test]
fn a_directory_at_the_rehearsal_s_path_that_is_not_its_leftover_is_refused_and_kept() {
    let r = Rehearsal::new("");
    std::fs::create_dir_all(r.repo()).unwrap();
    std::fs::write(r.repo().join("mine"), "someone's work\n").unwrap();
    let (res, log) = r.rehearse();
    assert_eq!(
        Rehearsal::stage(&res, &log),
        super::rehearsal::Stage::Fixture,
        "{log}"
    );
    assert_eq!(
        std::fs::read_to_string(r.repo().join("mine")).unwrap(),
        "someone's work\n"
    );
    assert_eq!(r.raise.calls(), 0, "nothing ran");
}

#[test]
fn a_rehearsal_s_leftover_is_replaced() {
    let r = Rehearsal::new("");
    std::fs::create_dir_all(r.repo().join("stale")).unwrap();
    std::fs::write(r.repo().join(super::rehearsal::MARKER), "").unwrap();
    let (res, log) = r.rehearse();
    res.unwrap_or_else(|e| panic!("{e:#}\n{log}"));
    assert!(!r.repo().exists());
}

#[test]
fn the_rehearsal_s_commits_are_the_same_every_time() {
    assert_eq!(
        super::rehearsal::fast_import_stream(),
        super::rehearsal::fast_import_stream()
    );
}

#[test]
fn the_rehearsal_s_import_stream_sets_no_feature_or_option() {
    // Built from this file's constants alone; a `feature` or `option` command would reach
    // fast-import's own settings (export-marks, import-marks: paths it writes or reads).
    let stream = super::rehearsal::fast_import_stream();
    let text = String::from_utf8(stream).unwrap();
    for l in text.lines() {
        assert!(
            !l.starts_with("feature") && !l.starts_with("option"),
            "the stream sets `{l}`"
        );
    }
    assert!(text.ends_with("done\n"));
}

/// A finished landing's row as `judge` reads it: landed onto `post`, recording `recorded`, finished
/// with `exit`.
fn landed_view(post: &str, recorded: &[&str], exit: i64) -> ExecView {
    serde_json::from_value(json!({
        "id": "exec-1", "topic": "exec/1", "state": "finished", "target": "container",
        "dir": "/r", "dir_side": "container", "argv": [], "reason": "", "session": "s",
        "role": "operator", "timeout_ms": 1, "created_at": 0, "expires_at": 0,
        "exit_status": exit, "outcome": "exited", "kind": "land",
        "land": { "repo": "r", "branch": "b", "onto": "staging", "repo_dir": "/r", "head": post,
                  "tasks": [], "script_blake3": "x", "verdict": "landed", "post": post,
                  "detail": "landed", "recorded": recorded }
    }))
    .unwrap()
}

#[test]
fn a_landed_row_is_a_whole_landing_only_with_its_branch_moved_its_task_recorded_and_exit_0() {
    use super::rehearsal::{judge, Stage};
    let post = "a".repeat(40);
    let stage = |v: &ExecView, staging: Option<&str>, task: &str| {
        judge(v, "", staging, "task:u", task).map_err(|f| f.stage)
    };
    let whole = landed_view(&post, &["task:u"], 0);
    assert_eq!(stage(&whole, Some(&post), "done"), Ok(()));
    assert_eq!(
        stage(&whole, Some(&"b".repeat(40)), "done"),
        Err(Stage::MoveIn),
        "the repository's branch is not where the landing says"
    );
    assert_eq!(stage(&whole, None, "done"), Err(Stage::MoveIn));
    assert_eq!(
        stage(&landed_view(&post, &[], 0), Some(&post), "done"),
        Err(Stage::Record)
    );
    assert_eq!(
        stage(&whole, Some(&post), "in_progress"),
        Err(Stage::Record)
    );
    assert_eq!(
        stage(&landed_view(&post, &["task:u"], 3), Some(&post), "done"),
        Err(Stage::Report)
    );
    let mut running = whole.clone();
    running.state = "running".to_owned();
    assert_eq!(stage(&running, Some(&post), "done"), Err(Stage::Report));
    let mut bare = whole;
    bare.land = None;
    assert_eq!(stage(&bare, Some(&post), "done"), Err(Stage::Report));
}

/// A repository beside the rehearsal's, with one commit on `main`: what a `.git` planted at the
/// rehearsal's path names. Returns it and its refs.
fn victim(root: &Path) -> (PathBuf, String) {
    let v = root.join("victim");
    std::fs::create_dir_all(&v).unwrap();
    git(&v, &["init", "-q", "--initial-branch=main"]);
    std::fs::write(v.join("f"), "mine\n").unwrap();
    git(&v, &["add", "f"]);
    git(&v, &["commit", "-qm", "mine"]);
    let refs = git(&v, &["for-each-ref"]);
    (v, refs)
}

/// One rehearsal with `planter` planting at `at`: the stage it failed at, and its log followed by
/// its error.
fn rehearse_planted(
    r: &Rehearsal,
    at: super::rehearsal::Planted,
    planter: impl Fn(&Path) + 'static,
) -> (super::rehearsal::Stage, String) {
    super::rehearsal::PLANT.with(|p| {
        *p.borrow_mut() = Some(Box::new(move |here, dir| {
            if here == at {
                planter(dir);
            }
        }));
    });
    let (res, log) = r.rehearse();
    super::rehearsal::PLANT.with(|p| *p.borrow_mut() = None);
    let stage = Rehearsal::stage(&res, &log);
    let why = res.err().map(|e| format!("{e:#}")).unwrap_or_default();
    (stage, format!("{log}\n{why}"))
}

#[test]
fn a_git_file_directory_or_link_planted_at_the_rehearsal_s_git_fails_the_fixture_and_writes_nothing_there(
) {
    use super::rehearsal::{Planted, Stage};
    // Each as an agent plants it once the repository's directory exists, naming the victim's git
    // directory: a `.git` file, a `.git` directory whose `commondir` names it, a `.git` link to it.
    type Plant = fn(&Path, &Path);
    let plants: [(&str, Plant); 3] = [
        ("a .git file", |dir, v| {
            std::fs::write(
                dir.join(".git"),
                format!("gitdir: {}\n", v.join(".git").display()),
            )
            .unwrap();
        }),
        ("a .git directory", |dir, v| {
            std::fs::create_dir(dir.join(".git")).unwrap();
            std::fs::write(
                dir.join(".git/commondir"),
                format!("{}\n", v.join(".git").display()),
            )
            .unwrap();
            std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        }),
        ("a .git link", |dir, v| {
            std::os::unix::fs::symlink(v.join(".git"), dir.join(".git")).unwrap();
        }),
    ];
    for (what, plant) in plants {
        let r = Rehearsal::new("");
        let (v, before) = victim(&r.root);
        let config = std::fs::read(v.join(".git/config")).unwrap();
        let target = v.clone();
        let (stage, log) = rehearse_planted(&r, Planted::Dir, move |dir| plant(dir, &target));
        assert_eq!(stage, Stage::Fixture, "{what}: {log}");
        assert!(log.contains("already exists"), "{what}: {log}");
        assert_eq!(
            git(&v, &["for-each-ref"]),
            before,
            "{what} moved the victim's refs"
        );
        assert_eq!(
            std::fs::read(v.join(".git/config")).unwrap(),
            config,
            "{what}: the victim was re-initialized"
        );
        assert_eq!(r.raise.calls(), 0, "{what}: nothing ran");
        assert!(!r.repo().exists(), "{what}: the fixture was not removed");
        assert!(
            v.join(".git/HEAD").is_file(),
            "{what}: the victim's .git was removed"
        );
    }
}

#[test]
fn a_git_directory_swapped_for_a_link_before_the_import_fails_the_fixture_and_writes_nothing_there()
{
    use super::rehearsal::{Planted, Stage};
    for inside in [false, true] {
        let r = Rehearsal::new("");
        let (v, before) = victim(&r.root);
        let target = v.clone();
        let (stage, log) = rehearse_planted(&r, Planted::GitDir, move |dir| {
            if inside {
                // A directory inside it, `refs`, swapped for a link to the victim's.
                std::fs::rename(dir.join(".git/refs"), dir.join("refs.made")).unwrap();
                std::os::unix::fs::symlink(target.join(".git/refs"), dir.join(".git/refs"))
                    .unwrap();
            } else {
                std::fs::rename(dir.join(".git"), dir.join("git.made")).unwrap();
                std::os::unix::fs::symlink(target.join(".git"), dir.join(".git")).unwrap();
            }
        });
        assert_eq!(stage, Stage::Fixture, "inside {inside}: {log}");
        assert_eq!(
            git(&v, &["for-each-ref"]),
            before,
            "inside {inside}: the victim's refs moved"
        );
        assert!(!r.repo().exists());
        assert!(v.join(".git/refs/heads/main").is_file());
    }
}

#[test]
fn a_link_planted_at_the_rehearsal_s_marker_is_not_written_through() {
    use super::rehearsal::{Planted, Stage, MARKER};
    let r = Rehearsal::new("");
    let outside = r.root.join("outside");
    std::fs::write(&outside, "someone's file\n").unwrap();
    let target = outside.clone();
    let (stage, log) = rehearse_planted(&r, Planted::Dir, move |dir| {
        std::os::unix::fs::symlink(&target, dir.join(MARKER)).unwrap();
    });
    assert_eq!(stage, Stage::Fixture, "{log}");
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "someone's file\n"
    );
}

/// Every file and directory under `dir`, relative to it, sorted: what a victim gained.
fn tree(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            found.push(p.strip_prefix(dir).unwrap().display().to_string());
            if std::fs::symlink_metadata(&p).unwrap().is_dir() {
                todo.push(p);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn the_rehearsal_s_directory_swapped_for_a_link_at_any_step_writes_nothing_where_it_points() {
    use super::rehearsal::{Planted, Stage, MARKER};
    // After it is made (before it is opened), after it is opened (before the marker), after the
    // marker (before `.git`), and after `.git` (before the import): the directory renamed away and a
    // link to a directory outside the repositories root put at its name, as an agent watching
    // `~/repos` can.
    for at in [
        Planted::Created,
        Planted::Dir,
        Planted::Marked,
        Planted::GitDir,
    ] {
        let r = Rehearsal::new("");
        let victim = r.root.join("home");
        std::fs::create_dir(&victim).unwrap();
        std::fs::write(victim.join("kept"), "mine\n").unwrap();
        let target = victim.clone();
        let moved = r.root.join("repos/moved");
        let away = moved.clone();
        let (stage, log) = rehearse_planted(&r, at, move |dir| {
            std::fs::rename(dir, &away).unwrap();
            std::os::unix::fs::symlink(&target, dir).unwrap();
        });
        assert_eq!(stage, Stage::Fixture, "{at:?}: {log}");
        assert_eq!(
            tree(&victim),
            ["kept"],
            "{at:?}: the directory the link names gained something"
        );
        assert_eq!(
            std::fs::read_to_string(victim.join("kept")).unwrap(),
            "mine\n"
        );
        assert_eq!(r.raise.calls(), 0, "{at:?}: the landing ran");
        // The link is left as planted, never removed through, and what was made is emptied where
        // it was moved to.
        assert!(
            std::fs::symlink_metadata(r.repo()).unwrap().is_symlink(),
            "{at:?}"
        );
        assert!(
            std::fs::read_dir(&moved).unwrap().next().is_none(),
            "{at:?}: the moved directory kept {:?}",
            tree(&moved)
        );
        if at == Planted::Marked {
            // The marker went into the directory made, not through the link.
            assert!(!victim.join(MARKER).exists());
        }
    }
}

#[test]
fn another_repository_put_at_the_rehearsal_s_path_after_its_git_is_made_is_not_imported_into() {
    use super::rehearsal::{Planted, Stage};
    let r = Rehearsal::new("");
    // A repository of the agent's, inside the repositories root, swapped in once `.git` is made.
    let (v, before) = victim(&r.root.join("repos"));
    let head = std::fs::read(v.join(".git/HEAD")).unwrap();
    let objects = tree(&v.join(".git/objects"));
    let theirs = v.clone();
    let moved = r.root.join("repos/moved");
    let away = moved.clone();
    let (stage, log) = rehearse_planted(&r, Planted::GitDir, move |dir| {
        std::fs::rename(dir, &away).unwrap();
        std::fs::rename(&theirs, dir).unwrap();
    });
    assert_eq!(stage, Stage::Fixture, "{log}");
    assert!(
        log.contains("not the directory the rehearsal made"),
        "{log}"
    );
    // The repository now at the path is the agent's, untouched: no import, no refs, and not removed.
    let now = r.repo();
    assert_eq!(git(&now, &["for-each-ref"]), before);
    assert_eq!(
        tree(&now.join(".git/objects")),
        objects,
        "the import brought objects into it"
    );
    assert_eq!(std::fs::read(now.join(".git/HEAD")).unwrap(), head);
    assert!(now.join("f").is_file());
    assert!(std::fs::read_dir(&moved).unwrap().next().is_none());
    assert_eq!(r.raise.calls(), 0);
}

#[test]
fn a_link_or_hard_link_planted_at_a_rehearsal_branch_s_ref_is_not_written_through() {
    use super::rehearsal::{Planted, Stage, BRANCH, ONTO};
    for (branch, hard) in [(ONTO, false), (BRANCH, true)] {
        let r = Rehearsal::new("");
        let (v, before) = victim(&r.root);
        let main = v.join(".git/refs/heads/main");
        let kept = std::fs::read(&main).unwrap();
        let target = main.clone();
        let (stage, log) = rehearse_planted(&r, Planted::GitDir, move |dir| {
            let at = dir.join(".git/refs/heads").join(branch);
            if hard {
                std::fs::hard_link(&target, &at).unwrap();
            } else {
                std::os::unix::fs::symlink(&target, &at).unwrap();
            }
        });
        assert_eq!(stage, Stage::Fixture, "{branch}: {log}");
        assert!(log.contains("already at its name"), "{branch}: {log}");
        assert_eq!(
            std::fs::read(&main).unwrap(),
            kept,
            "{branch}: written through"
        );
        assert_eq!(git(&v, &["for-each-ref"]), before);
        assert!(!r.repo().exists());
    }
}

#[test]
fn with_no_bwrap_the_rehearsal_refuses_at_the_fixture_and_makes_nothing() {
    let mut r = Rehearsal::new("");
    r.cfg.launcher = Launcher::missing();
    let (res, log) = r.rehearse();
    assert_eq!(
        Rehearsal::stage(&res, &log),
        super::rehearsal::Stage::Fixture,
        "{log}"
    );
    // Refused before the repository is made, not by the first jailed git after.
    let why = format!("{:#}", res.unwrap_err());
    assert!(
        why.contains("no bwrap") && why.contains("never by git outside it"),
        "{why}"
    );
    assert!(
        !r.repo().exists(),
        "the repository was made without the jail"
    );
    assert_eq!(r.raise.calls(), 0, "nothing ran");
}

#[test]
fn a_corrupted_fixture_fails_at_the_fixture_and_the_next_rehearsal_makes_it_again() {
    use super::rehearsal::{Planted, Stage, MARKER};
    type Corrupt = fn(&Path);
    // Each with what the failure says: the import refused, or the repository not reading back.
    let corruptions: [(&str, Corrupt, &str); 3] = [
        (
            "a config git refuses",
            |dir| {
                std::fs::write(
                    dir.join(".git/config"),
                    "[core]\n\trepositoryformatversion = 99\n",
                )
                .unwrap();
            },
            "the import in the REPO jail failed",
        ),
        (
            "no object store",
            |dir| {
                std::fs::remove_dir(dir.join(".git/objects")).unwrap();
                std::fs::write(dir.join(".git/objects"), "not a directory\n").unwrap();
            },
            "the import in the REPO jail failed",
        ),
        (
            "refs/heads moved away",
            |dir| {
                std::fs::rename(dir.join(".git/refs/heads"), dir.join("heads.moved")).unwrap();
                std::fs::create_dir(dir.join(".git/refs/heads")).unwrap();
            },
            "does not read back as made",
        ),
    ];
    for (what, corrupt, says) in corruptions {
        let r = Rehearsal::new("");
        let (stage, log) = rehearse_planted(&r, Planted::GitDir, corrupt);
        assert_eq!(stage, Stage::Fixture, "{what}: {log}");
        assert!(log.contains(says), "{what}: {log}");
        assert_eq!(r.raise.calls(), 0, "{what}: the landing ran");
        assert!(!r.repo().exists(), "{what}: the fixture was not removed");
        // A run killed mid-import leaves its marked, half-made repository: the next start makes the
        // repository again from nothing, and lands.
        std::fs::create_dir_all(r.repo().join(".git/objects")).unwrap();
        std::fs::write(r.repo().join(".git/HEAD"), "garbage\n").unwrap();
        std::fs::write(r.repo().join(MARKER), "").unwrap();
        let (res, log) = r.rehearse();
        res.unwrap_or_else(|e| panic!("{what}: {e:#}\n{log}"));
        assert!(!r.repo().exists());
    }
}

#[test]
fn rehearse_fails_naming_the_lock_when_another_runner_holds_it() {
    let lock = Path::new("/run/jkb-land/exec-land.lock");
    let mut log = Vec::new();
    let e = jkb_land::lock_held(jkb_land::Mode::Rehearse, lock, &mut log)
        .expect_err("a rehearsal that could not take the lock passed");
    assert!(
        format!("{e:#}").contains("/run/jkb-land/exec-land.lock"),
        "{e:#}"
    );
    // A looping or one-shot runner leaves the work to the one already running, and says so.
    for mode in [jkb_land::Mode::Loop, jkb_land::Mode::Once] {
        let mut log = Vec::new();
        jkb_land::lock_held(mode, lock, &mut log).unwrap();
        assert!(String::from_utf8_lossy(&log).contains("another land runner holds"));
    }
}

#[test]
fn the_runner_stays_checked_in_with_its_daemon_while_work_runs() {
    let db = Db::open_in_memory().unwrap();
    let tickets = Arc::new(Tickets::default());
    let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
    let container = match ok(&op, &json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let runner = LocalBackend::new(db.clone())
        .with_tickets(tickets)
        .with_caller(Caller::Token(container));
    let daemon = ApiDaemon::new(&runner, Admitted::default());
    let seen = || -> Option<i64> {
        db.read(|c| {
            Ok(
                c.query_row("SELECT max(seen_at) FROM land_runner_polls", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap()
    };
    let now = jkb_core::mq::now_ms;
    assert_eq!(seen(), None, "no runner checked in yet");
    let began = now();
    // Work as long as several check-in intervals: the latest check-in is one made DURING it, not
    // only the one at its start.
    let (during, ended) = jkb_land::checked_in(
        &daemon,
        "box#b1",
        std::time::Duration::from_millis(20),
        || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            (seen(), now())
        },
    );
    let during = during.expect("the runner never checked in");
    assert!(
        during >= began + 100 && during <= ended,
        "the latest check-in, at {during}, is not one made while the work ran ({began}..{ended})"
    );
    // So the daemon holds the runner alive for a whole `RUNNER_LIVE_MS` after the work's end.
    assert!(db
        .read(move |c| land::runner_alive(c, during + land::RUNNER_LIVE_MS))
        .unwrap()
        .alive());
    // And once the work returned, the check-ins stopped.
    let last = seen();
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(seen(), last, "a check-in ran after the work returned");
}

/// The latest check-in any runner made, from `land_runner_polls`.
fn latest_check_in(db: &Db) -> Option<i64> {
    db.read(|c| {
        Ok(
            c.query_row("SELECT max(seen_at) FROM land_runner_polls", [], |r| {
                r.get(0)
            })?,
        )
    })
    .unwrap()
}

/// A landing checks in while it runs, not only at the poll before its claim: the latest check-in is
/// later than the landing's start. Measured without the sweep's `checked_in`: the only check-in was
/// the sweep's own poll, before the claim, and this failed. The landing lands rather than ending
/// `interrupted`, so no check-in recovered the landing it ran beside (`starting` is never sent).
#[test]
fn a_landing_keeps_the_runner_checked_in_while_it_runs() {
    let e = E2e::with(
        |r| write_exec(&r.join("scripts/test.sh"), &slow_step("0.3")),
        |r| std::fs::write(r.join("f"), "base\nwork\n").unwrap(),
    );
    let s = e.land();
    let out = E2e::output(&s);
    assert_eq!(s.outcome.as_deref(), Some("exited"), "{out}");
    assert_eq!(
        s.land.as_ref().and_then(|l| l.verdict),
        Some(Verdict::Landed),
        "{out}"
    );
    let (started, ended) = (s.started_at.unwrap(), s.ended_at.unwrap());
    let seen = latest_check_in(&e.db).expect("the runner never checked in");
    assert!(
        seen > started,
        "the latest check-in, at {seen}, was made before the landing started at {started}"
    );
    // At the finish, the runner is alive by a check-in, not only by a running landing.
    assert!(
        matches!(
            e.db.read(move |c| land::runner_alive(c, ended)).unwrap(),
            land::RunnerSeen::Polled { .. }
        ),
        "the runner is not alive by a check-in at the landing's end"
    );
}

/// What the operator saw: right after a landing that outlasted `RUNNER_LIVE_MS` finished, the next
/// `staging.land` was refused, "no land runner has checked in since <the landing's length> ago",
/// until the loop's next poll. The landing is made that long by moving the runner's check-ins back
/// past `RUNNER_LIVE_MS` the moment it is claimed: only a check-in made while it runs keeps the
/// runner alive once it is no longer `running`.
#[test]
fn staging_land_is_admitted_the_moment_a_landing_finishes() {
    let e = E2e::with(
        |r| write_exec(&r.join("scripts/test.sh"), &slow_step("0.3")),
        |r| std::fs::write(r.join("f"), "base\nwork\n").unwrap(),
    );
    e.branch("next", |r| std::fs::write(r.join("g"), "next\n").unwrap());
    let v = e.file();
    let db = e.db.clone();
    let outlasted = move || {
        let back = jkb_core::mq::now_ms() - land::RUNNER_LIVE_MS - 1;
        db.write_txn("t", move |c, _| {
            c.execute("UPDATE land_runner_polls SET seen_at = ?1", [back])?;
            Ok(())
        })
        .unwrap();
    };
    let (ran, _) = e.run_watched(&outlasted);
    assert_eq!(ran, 1);
    let s = e.status(&v.id);
    assert_eq!(
        s.land.as_ref().and_then(|l| l.verdict),
        Some(Verdict::Landed),
        "{}",
        E2e::output(&s)
    );
    // Refused before the fix; `file_branch` panics on a refusal.
    let next = e.file_branch("next");
    assert_eq!(next.state, "pending");
}

/// An idle sweep checks in once, its own poll, and starts no check-ins; a sweep that runs a landing
/// checks in again while it runs, every one of those a `max` 1 poll that recovers nothing.
#[test]
fn an_idle_sweep_checks_in_once() {
    let e = E2e::with(
        |r| write_exec(&r.join("scripts/test.sh"), &slow_step("0.2")),
        |r| std::fs::write(r.join("f"), "base\nwork\n").unwrap(),
    );
    let (ran, due) = e.run_watched(&|| {});
    assert_eq!(ran, 0);
    assert_eq!(due.len(), 1, "an idle sweep: {due:?}");
    assert!(due[0].1, "the sweep's own poll starts: {due:?}");
    e.file();
    let (ran, due) = e.run_watched(&|| {});
    assert_eq!(ran, 1);
    assert!(due[0].1, "the sweep's own poll starts: {due:?}");
    assert!(due.len() >= 2, "no check-in while the landing ran: {due:?}");
    assert!(
        due[1..].iter().all(|&c| c == (1, false)),
        "a check-in claimed more than one or recovered: {due:?}"
    );
}
