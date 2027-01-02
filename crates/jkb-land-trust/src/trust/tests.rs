//! The trust base: `Trusted::check`'s refusals, each with every other condition satisfied, and THE
//! INVARIANT — every jail `plan` builds, over a tree mirroring the image, binds only trusted paths
//! (writable ones only under the repository's land area), the one repository bind appears only in the
//! REPO jail, and every runner-side open lies in a trusted root and outside the agent-writable set.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::{
    acl_grants_write, uid_of, Kind, Meta, Policy, Stat, Trusted, AGENT_USER, LAND_AREA, OPENS,
    TOOLCHAIN, TRUSTED_ROOTS,
};
use crate::jail::{self, Bind, GateRun, JailKind, Plan, RepoArea, AGENT_WRITABLE};

const ROOT: u32 = 0;
const AGENT: u32 = 1000;
const LAND: u32 = 998;

/// A fabricated filesystem: path → stat, and path → raw ACL.
#[derive(Default)]
struct Tree {
    stat: Mutex<BTreeMap<PathBuf, Stat>>,
    acl: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
}

impl Tree {
    fn put(&self, p: &str, uid: u32, mode: u32, kind: Kind) {
        self.stat
            .lock()
            .unwrap()
            .insert(PathBuf::from(p), Stat { uid, mode, kind });
    }
}

impl super::sealed::Sealed for Tree {}

impl Meta for Tree {
    fn lstat(&self, path: &Path) -> io::Result<Stat> {
        self.stat
            .lock()
            .unwrap()
            .get(path)
            .copied()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn acl(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(self.acl.lock().unwrap().get(path).cloned())
    }
}

/// The image, as the land runner sees it.
fn image() -> Arc<Tree> {
    let t = Tree::default();
    for d in [
        "/", "/var", "/var/lib", "/opt", "/usr", "/usr/bin", "/etc", "/bin", "/lib", "/run",
    ] {
        t.put(d, ROOT, 0o755, Kind::Dir);
    }
    t.put("/etc/passwd", ROOT, 0o644, Kind::File);
    t.put("/usr/bin/bwrap", ROOT, 0o755, Kind::File);
    for d in [
        TOOLCHAIN,
        "/opt/jkb-land/rustup",
        "/opt/jkb-land/cargo",
        "/opt/jkb-land/cargo/bin",
        "/opt/jkb-land/ruby",
        "/opt/jkb-land/ruby/3.4.13",
        "/opt/jkb-land/ruby/3.4.13/bin",
        "/opt/jkb-land/pnpm",
        "/opt/jkb-land/pnpm/10.33.2",
        "/opt/jkb-land/pnpm/10.33.2/bin",
    ] {
        t.put(d, ROOT, 0o755, Kind::Dir);
    }
    for d in [
        LAND_AREA,
        "/var/lib/jkb-land/jkb",
        "/var/lib/jkb-land/jkb/objects.git",
        "/var/lib/jkb-land/jkb/work",
        "/var/lib/jkb-land/jkb/target",
        "/var/lib/jkb-land/jkb/cargo",
        "/var/lib/jkb-land/jkb/pnpm-store",
        "/var/lib/jkb-land/jkb/gems",
        "/var/lib/jkb-land/jkb/bundle",
        "/var/lib/jkb-land/jkb/fetch",
        "/var/lib/jkb-land/jkb/fetch/exec-1",
        "/var/lib/jkb-land/jkb/cache",
        "/var/lib/jkb-land/jkb/cache/pnpm",
        "/var/lib/jkb-land/jkb/run",
        "/var/lib/jkb-land/jkb/out",
        "/var/lib/jkb-land/jkb/logs",
    ] {
        t.put(d, LAND, 0o755, Kind::Dir);
    }
    t.put(
        "/var/lib/jkb-land/jkb/run/exec-1.sh",
        LAND,
        0o444,
        Kind::File,
    );
    t.put(
        "/var/lib/jkb-land/jkb/run/exec-1.fetch.sh",
        LAND,
        0o444,
        Kind::File,
    );
    t.put(
        "/var/lib/jkb-land/jkb/out/exec-1.json",
        LAND,
        0o644,
        Kind::File,
    );
    // The agent's world.
    t.put("/home", ROOT, 0o755, Kind::Dir);
    t.put("/home/vscode", AGENT, 0o755, Kind::Dir);
    t.put("/home/vscode/.cache", AGENT, 0o755, Kind::Dir);
    t.put("/tmp", ROOT, 0o1777, Kind::Dir);
    t.put("/run/jkb", AGENT, 0o755, Kind::Dir);
    Arc::new(t)
}

fn policy(t: &Arc<Tree>) -> Policy {
    Policy {
        agent_uid: AGENT,
        roots: TRUSTED_ROOTS.iter().map(PathBuf::from).collect(),
        meta: Arc::clone(t) as Arc<dyn Meta>,
    }
}

fn trusted(p: &str, policy: &Policy) -> Trusted {
    Trusted::check(Path::new(p), policy).unwrap_or_else(|e| panic!("{e}"))
}

fn area(policy: &Policy) -> RepoArea {
    let at = |s: &str| trusted(&format!("/var/lib/jkb-land/jkb/{s}"), policy);
    RepoArea {
        dir: trusted("/var/lib/jkb-land/jkb", policy),
        objects: at("objects.git"),
        work: at("work"),
        target: at("target"),
        cargo: at("cargo"),
        pnpm_store: at("pnpm-store"),
        gems: at("gems"),
        bundle: at("bundle"),
        fetch: at("fetch/exec-1"),
        cache: at("cache"),
        pnpm_cache: at("cache/pnpm"),
    }
}

/// A `command` profile's gate run, over the image's Ruby and pnpm.
fn command_run(p: &Policy) -> GateRun {
    GateRun {
        script: trusted("/var/lib/jkb-land/jkb/run/exec-1.sh", p),
        branch: crate::git::Branch::new("b").unwrap(),
        onto: crate::git::Branch::new("staging").unwrap(),
        head: crate::git::Oid::new(&"ab".repeat(20)).unwrap(),
        gate: jkb_types::Gate::Full,
        toolchain: trusted(TOOLCHAIN, p),
        profile: jail::GateProfile::Command {
            path: vec![
                trusted("/opt/jkb-land/ruby/3.4.13/bin", p),
                trusted("/opt/jkb-land/pnpm/10.33.2/bin", p),
            ],
            command: "bin/check".to_owned(),
            bundler: vec!["backend".to_owned()],
        },
    }
}

/// A fetch run over the same tools.
fn fetch_run(p: &Policy) -> jail::FetchRun {
    jail::FetchRun {
        script: trusted("/var/lib/jkb-land/jkb/run/exec-1.fetch.sh", p),
        pre: crate::git::Oid::new(&"cd".repeat(20)).unwrap(),
        head: crate::git::Oid::new(&"ab".repeat(20)).unwrap(),
        fetch: vec![
            jkb_types::exec::land::Fetch::parse_flag("bundler:backend").unwrap(),
            jkb_types::exec::land::Fetch::parse_flag("pnpm:frontend").unwrap(),
        ],
        path: vec![
            trusted("/opt/jkb-land/ruby/3.4.13/bin", p),
            trusted("/opt/jkb-land/pnpm/10.33.2/bin", p),
        ],
    }
}

#[test]
fn a_path_in_the_image_s_land_area_or_toolchain_is_trusted() {
    let t = image();
    let p = policy(&t);
    for ok in [
        "/var/lib/jkb-land/jkb/work",
        "/opt/jkb-land/cargo/bin",
        "/etc/passwd",
        "/usr/bin/bwrap",
    ] {
        assert!(Trusted::check(Path::new(ok), &p).is_ok(), "{ok}");
    }
}

#[test]
fn each_refusal_fires_with_every_other_condition_satisfied() {
    let refuses = |setup: &dyn Fn(&Tree), path: &str, why: &str| {
        let t = image();
        setup(&t);
        let e = Trusted::check(Path::new(path), &policy(&t)).unwrap_err();
        assert!(e.why.contains(why), "{path}: {e}");
    };
    let at = "/var/lib/jkb-land/jkb/work";
    // A symlink at any component.
    refuses(
        &|t| t.put("/var/lib", ROOT, 0o777, Kind::Symlink),
        at,
        "symbolic link",
    );
    refuses(
        &|t| t.put(at, LAND, 0o777, Kind::Symlink),
        at,
        "symbolic link",
    );
    // An agent-owned component.
    refuses(
        &|t| t.put("/var/lib/jkb-land/jkb", AGENT, 0o755, Kind::Dir),
        at,
        "owned by the agent",
    );
    // Group- and other-writable.
    refuses(&|t| t.put(at, LAND, 0o775, Kind::Dir), at, "writable");
    refuses(
        &|t| t.put("/var/lib/jkb-land", LAND, 0o757, Kind::Dir),
        at,
        "writable",
    );
    // An ACL granting the agent write.
    refuses(
        &|t| {
            let mut raw = vec![2, 0, 0, 0];
            raw.extend([2u8, 0, 6, 0]);
            raw.extend(AGENT.to_le_bytes());
            t.acl.lock().unwrap().insert(PathBuf::from(at), raw);
        },
        at,
        "ACL",
    );
    // Outside every trusted root, though nothing else is wrong with it.
    refuses(
        &|t| {
            t.put("/srv", ROOT, 0o755, Kind::Dir);
            t.put("/srv/x", ROOT, 0o755, Kind::Dir);
        },
        "/srv/x",
        "outside every trusted root",
    );
    // Missing, and not normal.
    refuses(
        &|_| {},
        "/var/lib/jkb-land/jkb/nope",
        "/var/lib/jkb-land/jkb/nope",
    );
    refuses(
        &|_| {},
        "/var/lib/jkb-land/jkb/../jkb/work",
        "not a normal path",
    );
    refuses(&|_| {}, "var/lib/jkb-land", "not absolute");
}

#[test]
fn the_acl_parser_reads_user_and_group_write_entries() {
    let entry = |tag: u16, perm: u16, id: u32| {
        let mut e = tag.to_le_bytes().to_vec();
        e.extend(perm.to_le_bytes());
        e.extend(id.to_le_bytes());
        e
    };
    let acl = |entries: &[Vec<u8>]| {
        let mut raw = vec![2u8, 0, 0, 0];
        for e in entries {
            raw.extend(e);
        }
        raw
    };
    // USER_OBJ rwx and OTHER r: no named grant.
    assert!(!acl_grants_write(
        &acl(&[entry(1, 7, 0), entry(0x20, 4, 0)]),
        AGENT
    ));
    assert!(acl_grants_write(&acl(&[entry(2, 2, AGENT)]), AGENT));
    assert!(
        !acl_grants_write(&acl(&[entry(2, 4, AGENT)]), AGENT),
        "read only"
    );
    assert!(
        !acl_grants_write(&acl(&[entry(2, 2, 4242)]), AGENT),
        "another user"
    );
    assert!(
        acl_grants_write(&acl(&[entry(8, 2, 4242)]), AGENT),
        "any named group"
    );
}

#[test]
fn the_agent_is_read_from_passwd() {
    let text = "root:x:0:0::/root:/bin/bash\nvscode:x:1000:1000::/home/vscode:/bin/zsh\n\
                jkb-land:x:998:998::/var/lib/jkb-land/home:/usr/sbin/nologin\n";
    assert_eq!(uid_of(text, AGENT_USER), Some(1000));
    assert_eq!(uid_of(text, "jkb-land"), Some(998));
    assert_eq!(uid_of(text, "nobody"), None);
}

fn is_agent_writable(p: &Path) -> bool {
    AGENT_WRITABLE.iter().any(|w| p.starts_with(w))
}

/// THE INVARIANT TEST: it fails if anything crosses.
#[test]
#[allow(clippy::too_many_lines)]
fn every_bind_and_open_is_trusted() {
    let t = image();
    let p = policy(&t);
    let a = area(&p);
    let run = GateRun {
        script: trusted("/var/lib/jkb-land/jkb/run/exec-1.sh", &p),
        branch: crate::git::Branch::new("b").unwrap(),
        onto: crate::git::Branch::new("staging").unwrap(),
        head: crate::git::Oid::new(&"ab".repeat(20)).unwrap(),
        gate: jkb_types::Gate::Full,
        toolchain: trusted(TOOLCHAIN, &p),
        profile: jail::GateProfile::Jkb,
    };
    let repo_dir = tempfile::tempdir().unwrap();
    let repo_root = std::fs::canonicalize(repo_dir.path()).unwrap();
    let repo = super::RepoFd::at(&repo_root, "r").unwrap();
    let command = command_run(&p);
    let fetch = fetch_run(&p);
    let plans = [
        jail::plan(Plan::Gate {
            area: &a,
            run: &run,
        })
        .unwrap(),
        jail::plan(Plan::Gate {
            area: &a,
            run: &command,
        })
        .unwrap(),
        jail::plan(Plan::Fetch {
            area: &a,
            run: &fetch,
        })
        .unwrap(),
        jail::plan(Plan::Export { area: &a }).unwrap(),
        jail::plan(Plan::Repo {
            repo: &repo,
            worktree: None,
            dir: repo_root.clone(),
            args: vec!["status".to_owned()],
            runs: jail::RepoRuns::Git,
        })
        .unwrap(),
    ];
    let mut repo_binds = 0;
    for spec in &plans {
        for b in &spec.binds {
            match b {
                Bind::Ro(src) | Bind::Rw(src) => {
                    assert!(
                        Trusted::check(src.path(), &p).is_ok(),
                        "{:?}: {} is not trusted",
                        spec.kind,
                        src.path().display()
                    );
                    assert!(
                        !is_agent_writable(src.path()),
                        "{:?} binds the agent-writable {}",
                        spec.kind,
                        src.path().display()
                    );
                    if let Bind::Rw(src) = b {
                        assert!(
                            src.path().starts_with("/var/lib/jkb-land/jkb"),
                            "{:?} binds {} writable, outside the repository's land area",
                            spec.kind,
                            src.path().display()
                        );
                    }
                }
                Bind::Repo(_) => {
                    assert_eq!(
                        spec.kind,
                        JailKind::Repo,
                        "a repository bind outside the REPO jail"
                    );
                    repo_binds += 1;
                }
                Bind::Tmpfs(_) | Bind::Dir(_) => {}
            }
        }
        // Every jail hides the home directory, `/run` and the land area before it binds anything back.
        for hidden in ["/home", "/run", "/var/tmp", LAND_AREA] {
            assert!(
                spec.binds
                    .iter()
                    .any(|b| matches!(b, Bind::Tmpfs(p) if p == Path::new(hidden))),
                "{:?} does not hide {hidden}",
                spec.kind
            );
        }
        // Nothing the environment names is a home-directory path: no toolchain is borrowed from it.
        for (k, v) in &spec.env {
            for part in v.split(':') {
                assert!(
                    !part.starts_with("/home/"),
                    "{:?}'s {k} names {part}",
                    spec.kind
                );
            }
        }
    }
    assert_eq!(
        repo_binds, 1,
        "exactly one repository bind, in the REPO jail"
    );
    // Every runner-side open lies in a trusted root and outside the agent-writable set.
    for open in OPENS {
        let path = Path::new(open);
        assert!(
            TRUSTED_ROOTS.iter().any(|r| path.starts_with(r)),
            "{open} is outside every trusted root"
        );
        assert!(!is_agent_writable(path), "{open} is agent-writable");
    }
    // The gate's PATH: the root-owned toolchain, then root's directories; CARGO_HOME's bin never.
    let gate_path = &plans[0].env.iter().find(|(k, _)| k == "PATH").unwrap().1;
    assert_eq!(
        gate_path,
        "/opt/jkb-land/cargo/bin:/usr/local/bin:/usr/bin:/bin"
    );
}

#[test]
fn the_gate_jail_carries_what_the_ui_half_needs_and_nothing_from_the_home_directory() {
    let t = image();
    let p = policy(&t);
    let a = area(&p);
    let run = GateRun {
        script: trusted("/var/lib/jkb-land/jkb/run/exec-1.sh", &p),
        branch: crate::git::Branch::new("b").unwrap(),
        onto: crate::git::Branch::new("staging").unwrap(),
        head: crate::git::Oid::new(&"ab".repeat(20)).unwrap(),
        gate: jkb_types::Gate::Full,
        toolchain: trusted(TOOLCHAIN, &p),
        profile: jail::GateProfile::Jkb,
    };
    let spec = jail::plan(Plan::Gate {
        area: &a,
        run: &run,
    })
    .unwrap();
    // The queue's argv: the script, the daemon's tier, then the three positionals it always took.
    assert_eq!(
        spec.program,
        [
            "/bin/bash".to_owned(),
            run.script.path().display().to_string(),
            "--gate".to_owned(),
            "full".to_owned(),
            "b".to_owned(),
            "staging".to_owned(),
            a.work.path().display().to_string(),
        ]
    );
    let fast = GateRun {
        gate: jkb_types::Gate::Fast,
        ..run.clone()
    };
    let fast_spec = jail::plan(Plan::Gate {
        area: &a,
        run: &fast,
    })
    .unwrap();
    assert_eq!(fast_spec.program[3], "fast");
    assert_eq!(fast_spec.binds.len(), spec.binds.len());
    assert_eq!(fast_spec.env, spec.env, "the tier adds no environment name");
    let env = |k: &str| {
        spec.env
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        env("JKB_ELECTRON_BINARY").as_deref(),
        Some("/opt/jkb-land/electron/dist/electron"),
        "the image's Electron, under the root-owned toolchain"
    );
    assert_eq!(env("ELECTRON_SKIP_BINARY_DOWNLOAD").as_deref(), Some("1"));
    assert_eq!(
        env("npm_config_store_dir").as_deref(),
        Some("/var/lib/jkb-land/jkb/pnpm-store"),
        "the gate's own pnpm store, never the agent's"
    );
    assert_eq!(env("COREPACK_ENABLE_STRICT").as_deref(), Some("0"));
    // The build guard's free-space floor measures the land area's own disk: the jail cannot see
    // `$HOME/repos`, the default, and refused every landing for it. The directory is one the jail binds.
    assert_eq!(
        env("JKB_HOST_DISK_PATH").as_deref(),
        Some("/var/lib/jkb-land/jkb/target"),
        "the land area's target directory, never a path outside the area"
    );
    assert!(
        spec.binds.iter().any(
            |b| matches!(b, Bind::Rw(t) if t.path() == Path::new("/var/lib/jkb-land/jkb/target"))
        ),
        "JKB_HOST_DISK_PATH names a directory the gate jail does not bind"
    );
    // The queue sets this for its own ui step, so a queue run by hand gates the same way.
    assert_eq!(env("JKB_REQUIRE_ELECTRON_SMOKE"), None);
    // Chromium's /dev/shm is the jail's own, writable.
    assert!(spec
        .binds
        .iter()
        .any(|b| matches!(b, Bind::Tmpfs(p) if p == Path::new("/dev/shm"))));
    // ...and its renderer sandbox can nest a user namespace: the argv never disables them.
    let (argv, _) = spec.argv().unwrap();
    assert!(!argv.iter().any(|a| a == "--disable-userns"));
    assert!(argv
        .windows(2)
        .any(|w| w[0] == "--tmpfs" && w[1] == "/dev/shm"));
}

/// jkb's own gate jail is today's, byte for byte: a snapshot of its argv and environment, so a land
/// profile cannot change what a jkb landing gets.
#[test]
#[allow(clippy::too_many_lines)]
fn a_jkb_gate_jail_is_today_s() {
    let t = image();
    let p = policy(&t);
    let a = area(&p);
    let run = GateRun {
        script: trusted("/var/lib/jkb-land/jkb/run/exec-1.sh", &p),
        branch: crate::git::Branch::new("b").unwrap(),
        onto: crate::git::Branch::new("staging").unwrap(),
        head: crate::git::Oid::new(&"ab".repeat(20)).unwrap(),
        gate: jkb_types::Gate::Full,
        toolchain: trusted(TOOLCHAIN, &p),
        profile: jail::GateProfile::Jkb,
    };
    let spec = jail::plan(Plan::Gate {
        area: &a,
        run: &run,
    })
    .unwrap();
    let (argv, _) = spec.argv().unwrap();
    let head = "ab".repeat(20);
    let want: Vec<String> = [
        "--die-with-parent",
        "--new-session",
        "--unshare-all",
        "--share-net",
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
        "--tmpfs",
        "/home",
        "--tmpfs",
        "/run",
        "--tmpfs",
        "/var/tmp",
        "--tmpfs",
        "/var/lib/jkb-land",
        "--dir",
        "/tmp/home",
        "--tmpfs",
        "/dev/shm",
        "--bind",
        "/var/lib/jkb-land/jkb/work",
        "/var/lib/jkb-land/jkb/work",
        "--bind",
        "/var/lib/jkb-land/jkb/target",
        "/var/lib/jkb-land/jkb/target",
        "--bind",
        "/var/lib/jkb-land/jkb/cargo",
        "/var/lib/jkb-land/jkb/cargo",
        "--bind",
        "/var/lib/jkb-land/jkb/pnpm-store",
        "/var/lib/jkb-land/jkb/pnpm-store",
        "--bind",
        "/var/lib/jkb-land/jkb/cache",
        "/var/lib/jkb-land/jkb/cache",
        "--ro-bind",
        "/var/lib/jkb-land/jkb/objects.git",
        "/var/lib/jkb-land/jkb/objects.git",
        "--ro-bind",
        "/var/lib/jkb-land/jkb/run/exec-1.sh",
        "/var/lib/jkb-land/jkb/run/exec-1.sh",
        "--chdir",
        "/var/lib/jkb-land/jkb/work",
        "--",
        "/usr/bin/env",
        "-i",
        "PATH=/opt/jkb-land/cargo/bin:/usr/local/bin:/usr/bin:/bin",
        "HOME=/tmp/home",
        "RUSTUP_HOME=/opt/jkb-land/rustup",
        "CARGO_HOME=/var/lib/jkb-land/jkb/cargo",
        "CARGO_TARGET_DIR=/var/lib/jkb-land/jkb/target",
        "JKB_ALLOW_PRIVATE_TARGET=1",
        "JKB_HOST_DISK_PATH=/var/lib/jkb-land/jkb/target",
        "XDG_CACHE_HOME=/var/lib/jkb-land/jkb/cache",
        "npm_config_store_dir=/var/lib/jkb-land/jkb/pnpm-store",
        "pnpm_config_store_dir=/var/lib/jkb-land/jkb/pnpm-store",
        "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS=-C link-arg=-fuse-ld=lld",
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS=-C link-arg=-fuse-ld=lld",
        "GIT_CONFIG_GLOBAL=/dev/null",
        "GIT_COMMITTER_NAME=jkb merge-queue",
        "GIT_COMMITTER_EMAIL=merge-queue@jkb.invalid",
        "GIT_AUTHOR_NAME=jkb merge-queue",
        "GIT_AUTHOR_EMAIL=merge-queue@jkb.invalid",
        "LANG=C.UTF-8",
        "TERM=dumb",
        "JKB_ELECTRON_BINARY=/opt/jkb-land/electron/dist/electron",
        "ELECTRON_SKIP_BINARY_DOWNLOAD=1",
        "npm_config_nodedir=/usr",
        "COREPACK_ENABLE_STRICT=0",
        "COREPACK_ENABLE_DOWNLOAD_PROMPT=0",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .chain([
        format!("MQ_APPROVED_HEAD={head}"),
        "MQ_RECORDS=caller".to_owned(),
        "JKB=/bin/false".to_owned(),
        "/bin/bash".to_owned(),
        "/var/lib/jkb-land/jkb/run/exec-1.sh".to_owned(),
        "--gate".to_owned(),
        "full".to_owned(),
        "b".to_owned(),
        "staging".to_owned(),
        "/var/lib/jkb-land/jkb/work".to_owned(),
    ])
    .collect();
    assert_eq!(argv, want);
}

/// A `command` profile's gate jail has no network, binds the gems read-only and the installed gems
/// writable, puts the resolved tools first on `PATH`, carries none of jkb's Rust, Electron or LLD
/// variables, and tells the queue its gate.
#[test]
fn a_command_gate_jail_is_offline_with_its_tools_first() {
    let t = image();
    let p = policy(&t);
    let a = area(&p);
    let run = command_run(&p);
    let spec = jail::plan(Plan::Gate {
        area: &a,
        run: &run,
    })
    .unwrap();
    assert_eq!(spec.net, jail::Net::Isolated);
    let (argv, _) = spec.argv().unwrap();
    assert!(!argv.iter().any(|a| a == "--share-net"), "{argv:?}");
    assert!(spec
        .binds
        .iter()
        .any(|b| matches!(b, Bind::Ro(t) if t.path() == Path::new("/var/lib/jkb-land/jkb/gems"))));
    assert!(spec.binds.iter().any(
        |b| matches!(b, Bind::Rw(t) if t.path() == Path::new("/var/lib/jkb-land/jkb/bundle"))
    ));
    assert!(!spec
        .binds
        .iter()
        .any(|b| matches!(b, Bind::Rw(t) if t.path() == Path::new("/var/lib/jkb-land/jkb/gems"))));
    let env = |k: &str| {
        spec.env
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        env("PATH").as_deref(),
        Some("/opt/jkb-land/ruby/3.4.13/bin:/opt/jkb-land/pnpm/10.33.2/bin:/usr/local/bin:/usr/bin:/bin")
    );
    for gone in [
        "JKB_ELECTRON_BINARY",
        "ELECTRON_SKIP_BINARY_DOWNLOAD",
        "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
        "RUSTUP_HOME",
        "CARGO_HOME",
    ] {
        assert_eq!(env(gone), None, "{gone}");
    }
    assert_eq!(env("MQ_KIND").as_deref(), Some("command"));
    assert_eq!(env("MQ_GATE_CMD").as_deref(), Some("bin/check"));
    assert_eq!(env("MQ_PREPARE").as_deref(), Some("bundler:backend"));
    assert_eq!(env("MQ_FETCHED").as_deref(), Some("1"));
    assert_eq!(env("MQ_RECORDS").as_deref(), Some("caller"));
    assert_eq!(env("npm_config_offline").as_deref(), Some("true"));
    // pnpm 11 reads only `pnpm_config_*`: the same settings in its spelling.
    assert_eq!(env("pnpm_config_offline").as_deref(), Some("true"));
    assert_eq!(
        env("pnpm_config_store_dir").as_deref(),
        Some("/var/lib/jkb-land/jkb/pnpm-store")
    );
    assert_eq!(
        env("pnpm_config_cache_dir").as_deref(),
        Some("/var/lib/jkb-land/jkb/cache/pnpm")
    );
    assert_eq!(env("pnpm_config_pm_on_fail").as_deref(), Some("ignore"));
    assert_eq!(env("BUNDLE_FROZEN").as_deref(), Some("true"));
    assert_eq!(
        env("BUNDLE_CACHE_PATH").as_deref(),
        Some("/var/lib/jkb-land/jkb/gems")
    );
    assert_eq!(
        env("BUNDLE_PATH").as_deref(),
        Some("/var/lib/jkb-land/jkb/bundle")
    );
    // A `none` profile's jail is offline too, and runs no stored gate.
    let none = GateRun {
        profile: jail::GateProfile::Ungated,
        ..run.clone()
    };
    let spec = jail::plan(Plan::Gate {
        area: &a,
        run: &none,
    })
    .unwrap();
    assert_eq!(spec.net, jail::Net::Isolated);
    let has = |k: &str| spec.env.iter().any(|(n, _)| n == k);
    assert!(!has("MQ_GATE_CMD") && !has("MQ_PREPARE"));
    assert!(spec.env.iter().any(|(k, v)| k == "MQ_KIND" && v == "none"));
}

/// The fetch jail binds the object store and its script read-only, only its scratch and the two
/// caches writable, never `bundle/`, the land clone or the build caches, and shares the network.
#[test]
fn a_fetch_jail_binds_only_the_caches_writable_and_shares_the_network() {
    let t = image();
    let p = policy(&t);
    let a = area(&p);
    let run = fetch_run(&p);
    let spec = jail::fetch(&a, &run).unwrap();
    assert_eq!(spec.kind, JailKind::Fetch);
    assert_eq!(spec.net, jail::Net::Shared);
    let rw: Vec<String> = spec
        .binds
        .iter()
        .filter_map(|b| match b {
            Bind::Rw(t) => Some(t.path().display().to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(
        rw,
        [
            "/var/lib/jkb-land/jkb/fetch/exec-1",
            "/var/lib/jkb-land/jkb/gems",
            "/var/lib/jkb-land/jkb/pnpm-store",
            "/var/lib/jkb-land/jkb/cache/pnpm"
        ]
    );
    // Of `cache/`, only this landing's pnpm cache: never the queue's lock and logs.
    assert!(!spec.binds.iter().any(|b| matches!(b,
        Bind::Ro(t) | Bind::Rw(t) if t.path() == Path::new("/var/lib/jkb-land/jkb/cache"))));
    let ro: Vec<String> = spec
        .binds
        .iter()
        .filter_map(|b| match b {
            Bind::Ro(t) => Some(t.path().display().to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(
        ro,
        [
            "/var/lib/jkb-land/jkb/objects.git",
            "/var/lib/jkb-land/jkb/run/exec-1.fetch.sh"
        ]
    );
    assert!(!spec.binds.iter().any(|b| matches!(b,
        Bind::Ro(t) | Bind::Rw(t) if t.path().ends_with("bundle") || t.path().ends_with("work"))));
    let env = |k: &str| {
        spec.env
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        env("PATH").as_deref(),
        Some("/opt/jkb-land/ruby/3.4.13/bin:/opt/jkb-land/pnpm/10.33.2/bin:/usr/local/bin:/usr/bin:/bin")
    );
    assert_eq!(
        env("LF_FETCH").as_deref(),
        Some("bundler:backend pnpm:frontend")
    );
    assert_eq!(
        env("npm_config_manage_package_manager_versions").as_deref(),
        Some("false")
    );
    // pnpm 10's spelling, unchanged.
    assert_eq!(
        env("npm_config_store_dir").as_deref(),
        Some("/var/lib/jkb-land/jkb/pnpm-store")
    );
    assert_eq!(
        env("npm_config_registry").as_deref(),
        Some("https://registry.npmjs.org/")
    );
    assert_eq!(env("npm_config_cache_dir"), None);
    // pnpm 11's spelling, which is the only one it reads.
    assert_eq!(
        env("pnpm_config_store_dir").as_deref(),
        Some("/var/lib/jkb-land/jkb/pnpm-store")
    );
    assert_eq!(
        env("pnpm_config_cache_dir").as_deref(),
        Some("/var/lib/jkb-land/jkb/cache/pnpm")
    );
    assert_eq!(
        env("pnpm_config_registry").as_deref(),
        Some("https://registry.npmjs.org/")
    );
    assert_eq!(env("pnpm_config_pm_on_fail").as_deref(), Some("ignore"));
    assert_eq!(env("XDG_CACHE_HOME"), None);
    assert_eq!(
        spec.program,
        [
            "/bin/bash",
            "/var/lib/jkb-land/jkb/run/exec-1.fetch.sh",
            "/var/lib/jkb-land/jkb/objects.git",
            "/var/lib/jkb-land/jkb/fetch/exec-1",
            &"cd".repeat(20),
            &"ab".repeat(20),
        ]
    );
    // A script outside the area is refused.
    let outside = jail::FetchRun {
        script: trusted("/etc/passwd", &p),
        ..run.clone()
    };
    assert!(jail::fetch(&a, &outside).is_err());
}

/// The fetch and the command gate name one pnpm store and one pnpm cache, both in the land area,
/// so the gate's offline install finds what the fetch wrote (pnpm 11's supply-chain verdicts
/// included), and every pnpm setting either gives in pnpm 10's spelling it also gives in pnpm 11's.
#[test]
fn the_fetch_and_the_gate_name_one_pnpm_store_and_cache() {
    let t = image();
    let p = policy(&t);
    let a = area(&p);
    let fetch = jail::fetch_env(&a, &fetch_run(&p));
    let gate = jail::gate_env(&a, &command_run(&p));
    let get = |env: &[(String, String)], k: &str| {
        env.iter()
            .find(|(n, _)| n == k)
            .map_or_else(|| panic!("{k} unset"), |(_, v)| v.clone())
    };
    for k in ["pnpm_config_store_dir", "pnpm_config_cache_dir"] {
        let in_fetch = get(&fetch, k);
        assert_eq!(in_fetch, get(&gate, k), "{k}");
        assert!(
            Path::new(&in_fetch).starts_with(a.dir.path()),
            "{k}={in_fetch}"
        );
    }
    assert_eq!(
        get(&fetch, "npm_config_store_dir"),
        get(&gate, "npm_config_store_dir")
    );
    for env in [&fetch, &gate] {
        for (k, v) in env {
            let Some(rest) = k.strip_prefix("npm_config_") else {
                continue;
            };
            if rest == "manage_package_manager_versions" {
                assert_eq!(v, "false");
                assert_eq!(get(env, "pnpm_config_pm_on_fail"), "ignore");
            } else {
                assert_eq!(&get(env, &format!("pnpm_config_{rest}")), v, "{k}");
            }
        }
    }
}

/// The jkb gate names the land area's pnpm store in both spellings, since the ui's pnpm 11 reads only
/// `pnpm_config_*`: the same directory the command gate uses, so one store per area whatever the
/// profile. The jkb gate installs online, so it must not pick up the command gate's offline settings.
#[test]
fn the_jkb_gate_names_the_area_store_in_both_spellings() {
    let t = image();
    let p = policy(&t);
    let a = area(&p);
    let jkb_run = GateRun {
        profile: jail::GateProfile::Jkb,
        ..command_run(&p)
    };
    let jkb = jail::gate_env(&a, &jkb_run);
    let command = jail::gate_env(&a, &command_run(&p));
    let get = |env: &[(String, String)], k: &str| {
        env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
    };
    let store = get(&jkb, "pnpm_config_store_dir").expect("pnpm_config_store_dir unset");
    assert_eq!(Some(&store), get(&jkb, "npm_config_store_dir").as_ref());
    assert_eq!(
        Some(&store),
        get(&command, "pnpm_config_store_dir").as_ref()
    );
    assert!(Path::new(&store).starts_with(a.dir.path()), "{store}");
    for k in [
        "pnpm_config_offline",
        "npm_config_offline",
        "pnpm_config_cache_dir",
    ] {
        assert_eq!(get(&jkb, k), None, "the jkb gate sets {k}");
    }
}

/// A fetcher over the repository's root reaches both scripts as `<fetcher>:.`, verbatim: the one
/// spelling the flag, the stored profile and the shell words share.
#[test]
fn a_root_fetch_reaches_the_scripts_as_dot() {
    let t = image();
    let p = policy(&t);
    let a = area(&p);
    let fetch = jail::FetchRun {
        fetch: vec![
            jkb_types::exec::land::Fetch::parse_flag("pnpm:.").unwrap(),
            jkb_types::exec::land::Fetch::parse_flag("pnpm:frontend").unwrap(),
        ],
        ..fetch_run(&p)
    };
    let env = jail::fetch_env(&a, &fetch);
    assert!(
        env.iter()
            .any(|(k, v)| k == "LF_FETCH" && v == "pnpm:. pnpm:frontend"),
        "{env:?}"
    );
    let mut gate = command_run(&p);
    if let jail::GateProfile::Command { bundler, .. } = &mut gate.profile {
        *bundler = vec![".".to_owned()];
    }
    let env = jail::gate_env(&a, &gate);
    assert!(
        env.iter()
            .any(|(k, v)| k == "MQ_PREPARE" && v == "bundler:."),
        "{env:?}"
    );
}

/// The three probes of a `command` profile's jail measure the no-network jail; their control, the
/// shared one.
#[test]
fn the_offline_probes_run_in_a_jail_with_no_network() {
    for (probe, net) in [
        (jail::Probe::Loopback, jail::Net::Isolated),
        (jail::Probe::NoNetwork, jail::Net::Isolated),
        (jail::Probe::Postgres, jail::Net::Isolated),
        (jail::Probe::Reaches, jail::Net::Shared),
        (jail::Probe::Starts, jail::Net::Shared),
    ] {
        let spec = jail::probe(&probe);
        assert_eq!(spec.net, net, "{probe:?}");
        assert_eq!(
            format!("{:?}", spec.binds),
            format!("{:?}", jail::probe(&jail::Probe::Starts).binds),
            "{probe:?} is gate-shaped"
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn the_runner_s_lock_refuses_a_link_and_a_fifo_and_never_blocks_on_one() {
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("real.lock");
    std::fs::write(&real, "").unwrap();
    // A regular file is taken, and a second taker is told it is held.
    let held = super::lock_at(&real).unwrap();
    assert!(held.is_some());
    assert!(super::lock_at(&real).unwrap().is_none());
    drop(held);
    // A symlink at the lock's path is not followed.
    let link = t.path().join("link.lock");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(super::lock_at(&link).is_err(), "a symlink was followed");
    // A FIFO is refused, without blocking on its open.
    let fifo = t.path().join("fifo.lock");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o644),
        0,
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let f2 = fifo.clone();
    std::thread::spawn(move || {
        let _ = tx.send(super::lock_at(&f2).map(|l| l.is_some()));
    });
    let got = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("opening the FIFO blocked the runner");
    assert!(got.is_err(), "a FIFO was taken as the lock: {got:?}");
}

#[test]
#[cfg(target_os = "linux")]
fn the_namespace_marker_is_read_only_from_a_regular_file_and_never_blocks() {
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("ns");
    std::fs::write(&real, "pid=boot-1\n").unwrap();
    assert_eq!(super::read_small(&real, 4096).unwrap(), "pid=boot-1\n");
    assert_eq!(
        super::read_small(&real, 4).unwrap(),
        "pid=",
        "the read is bounded"
    );
    let link = t.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(
        super::read_small(&link, 4096).is_err(),
        "a symlink was followed"
    );
    // A FIFO where the marker should be: refused, and the open does not wait for a writer.
    let fifo = t.path().join("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o644),
        0,
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(super::read_small(&fifo, 4096).is_err());
    });
    let refused = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("reading the FIFO blocked the runner");
    assert!(refused, "a FIFO was read as the marker");
}

#[test]
fn a_worktree_opens_only_when_the_repository_registers_it_both_ways() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let repo_dir = root.join("repos/r");
    std::fs::create_dir_all(repo_dir.join(".git/worktrees/w")).unwrap();
    let wt = root.join("elsewhere/w");
    std::fs::create_dir_all(&wt).unwrap();
    let registry = repo_dir.join(".git/worktrees/w");
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", registry.display())).unwrap();
    std::fs::write(
        registry.join("gitdir"),
        format!("{}\n", wt.join(".git").display()),
    )
    .unwrap();
    let repo = super::RepoFd::open(
        &super::Repos::at(root.join("repos")),
        "r",
        &repo_dir.display().to_string(),
    )
    .unwrap();
    assert_eq!(repo.worktree(&wt).unwrap().path(), wt);
    // A directory naming another repository's registry.
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join(".git"),
        "gitdir: /var/lib/jkb-land/x/.git/worktrees/w\n",
    )
    .unwrap();
    assert!(repo.worktree(&other).is_err(), "a foreign worktree opened");
    // One whose registry entry names a different checkout back.
    std::fs::write(registry.join("gitdir"), "/somewhere/else/.git\n").unwrap();
    assert!(repo.worktree(&wt).is_err(), "a one-way registration opened");
    // And a directory with no `.git` at all.
    assert!(repo.worktree(&root.join("elsewhere")).is_err());
}

#[test]
fn the_repositories_root_is_the_image_s_whatever_home_says() {
    assert_eq!(super::REPOS, format!("{}/repos", crate::jail::AGENT_HOME));
    let before = std::env::var_os("HOME");
    std::env::set_var("HOME", "/tmp/elsewhere");
    let image = super::Repos::image();
    match before {
        Some(h) => std::env::set_var("HOME", h),
        None => std::env::remove_var("HOME"),
    }
    assert_eq!(image, super::Repos::at(PathBuf::from(super::REPOS)));
}

#[test]
fn a_repository_opens_only_as_a_main_root_and_keeps_its_key() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    std::fs::create_dir_all(root.join("repos/plain")).unwrap();
    let repos = super::Repos::at(root.join("repos"));
    let dir = root.join("repos/plain").display().to_string();
    assert!(
        super::RepoFd::open(&repos, "plain", &dir).is_err(),
        "a directory with no .git opened"
    );
    std::fs::create_dir_all(root.join("repos/plain/.git")).unwrap();
    assert_eq!(
        super::RepoFd::open(&repos, "plain", &dir).unwrap().key(),
        "plain"
    );
}

#[test]
fn no_name_climbs_out_of_its_trusted_directory_and_no_file_is_made_executable() {
    use std::os::unix::fs::PermissionsExt as _;
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    std::fs::create_dir_all(root.join("area/inner")).unwrap();
    std::fs::write(root.join("area/outside"), "keep").unwrap();
    let dir = super::Trusted(root.join("area/inner"));
    for name in ["..", "../outside", ".", "", "/etc/passwd", "a/b", "./x"] {
        assert!(dir.remove(name).is_err(), "remove({name:?})");
        assert_eq!(dir.size_of(name), 0, "size_of({name:?})");
        assert!(dir.create_new(name, 0o644).is_err(), "create_new({name:?})");
        assert!(dir.append(name).is_err(), "append({name:?})");
        assert!(dir.lock(name).is_err(), "lock({name:?})");
    }
    assert_eq!(
        std::fs::read_to_string(root.join("area/outside")).unwrap(),
        "keep"
    );
    drop(dir.create_new("made", 0o6755).unwrap());
    let mode = std::fs::metadata(root.join("area/inner/made"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(
        mode & 0o7111,
        0,
        "a made file is executable, setuid or setgid: {mode:o}"
    );
}

/// `git` in `dir`, with nothing of the caller's environment choosing its repository or config.
fn wt_git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A real repository `<root>/repos/r` with one commit, opened as the runner opens it.
struct Wt {
    _t: tempfile::TempDir,
    root: PathBuf,
    dir: PathBuf,
    repo: super::RepoFd,
}

impl Wt {
    fn new() -> Self {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let dir = root.join("repos/r");
        std::fs::create_dir_all(&dir).unwrap();
        wt_git(&dir, &["init", "-q", "-b", "main"]);
        wt_git(
            &dir,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base",
            ],
        );
        let repo = Self::open(&root, "r");
        Self {
            _t: t,
            root,
            dir,
            repo,
        }
    }

    fn open(root: &Path, key: &str) -> super::RepoFd {
        let dir = root.join("repos").join(key);
        super::RepoFd::open(
            &super::Repos::at(root.join("repos")),
            key,
            &dir.display().to_string(),
        )
        .unwrap()
    }

    fn entry(&self, name: &str) -> PathBuf {
        self.dir.join(".git/worktrees").join(name)
    }

    /// Plant a worktree at `wt` registered as `name` by hand: its `.git` says `dot_git`, the entry's
    /// `gitdir` says `back`.
    fn plant(&self, wt: &Path, name: &str, dot_git: &str, back: &str) {
        std::fs::create_dir_all(wt).unwrap();
        std::fs::create_dir_all(self.entry(name)).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {dot_git}\n")).unwrap();
        std::fs::write(self.entry(name).join("gitdir"), format!("{back}\n")).unwrap();
    }

    /// Plant `wt` as `name` with both pointers relative, as git writes them.
    fn plant_relative(&self, wt: &Path, name: &str) {
        let entry = self.entry(name);
        self.plant(
            wt,
            name,
            &relative(wt, &entry),
            &relative(&entry, &wt.join(".git")),
        );
    }

    fn opens(&self, wt: &Path) -> bool {
        self.repo.worktree(wt).is_ok_and(|f| f.path() == wt)
    }
}

/// `to` written relative to the directory `from`, both absolute and symlink-free.
fn relative(from: &Path, to: &Path) -> String {
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut parts = vec!["..".to_owned(); f.len() - common];
    parts.extend(
        t[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    parts.join("/")
}

/// Rename `p` aside and put a symlink to it in its place.
fn swap_for_symlink(p: &Path) {
    let real = p.with_file_name(format!("{}.real", p.file_name().unwrap().to_string_lossy()));
    std::fs::rename(p, &real).unwrap();
    std::os::unix::fs::symlink(&real, p).unwrap();
}

#[test]
fn a_pointer_resolves_only_in_its_two_shapes() {
    let base = Path::new("/r/.git/worktrees/w");
    let ok = |text: &str, want: &str| {
        assert_eq!(
            super::resolve_pointer(base, text).as_deref(),
            Some(Path::new(want)),
            "{text:?}"
        );
    };
    ok("x", "/r/.git/worktrees/w/x");
    ok("../../../a/b/.git", "/r/a/b/.git");
    ok("../../../../x/.git", "/x/.git");
    ok("/abs/w/.git", "/abs/w/.git");
    for bad in [
        "",
        "/",
        "..",
        "../..",
        ".",
        "./x",
        "x/.",
        "x/./y",
        "../x/../y",
        "x/..",
        "../.././x",
        "x//y",
        "x/",
        "//x",
        "/abs/../x",
        "/abs/./x",
        "/..",
        "../../../../../x",
        "../../../../../../../../../../x",
    ] {
        assert_eq!(super::resolve_pointer(base, bad), None, "{bad:?}");
    }
    // A base that is not an absolute, normal path resolves nothing.
    assert_eq!(super::resolve_pointer(Path::new("r/w"), "x"), None);
    assert_eq!(super::resolve_pointer(Path::new("/r/../w"), "x"), None);
}

proptest::proptest! {
    /// In a symlink-free tree, every accepted relative or absolute pointer names what the kernel
    /// resolves the joined path to.
    #[test]
    fn an_accepted_pointer_is_the_filesystem_s_answer(
        base in proptest::collection::vec("[a-z]{1,4}", 0..5),
        up in 0_usize..6,
        tail in proptest::collection::vec("[a-z]{1,4}", 1..4),
        absolute in proptest::bool::ANY,
    ) {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let base_dir = base.iter().fold(root.clone(), |p, n| p.join(n));
        let up = up.min(base.len());
        let mut target = base_dir.clone();
        for _ in 0..up {
            target.pop();
        }
        for n in &tail {
            target.push(n);
        }
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let text = if absolute {
            target.display().to_string()
        } else {
            let mut parts = vec![".."; up];
            parts.extend(tail.iter().map(String::as_str));
            parts.join("/")
        };
        let got = super::resolve_pointer(&base_dir, &text);
        let want = std::fs::canonicalize(base_dir.join(&text)).unwrap();
        proptest::prop_assert_eq!(got, Some(want));
    }
}

#[test]
fn real_relative_worktrees_open_under_the_root_and_outside_it_at_another_depth() {
    let w = Wt::new();
    wt_git(&w.dir, &["config", "worktree.useRelativePaths", "true"]);
    // Under the root, the entry and the worktree sit at the same depth, so a back-pointer read against
    // the wrong directory would still land right; outside it, at another depth, it would not.
    let under = w.dir.join(".claude/worktrees/a");
    let outside = w.root.join("out/b");
    assert_ne!(
        outside.components().count(),
        w.entry("b").components().count()
    );
    for (wt, branch) in [(&under, "a"), (&outside, "b")] {
        wt_git(
            &w.dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                &wt.display().to_string(),
            ],
        );
        let dot_git = std::fs::read_to_string(wt.join(".git")).unwrap();
        let back = std::fs::read_to_string(w.entry(branch).join("gitdir")).unwrap();
        assert!(dot_git.starts_with("gitdir: ../"), "{dot_git}");
        assert!(back.starts_with("../"), "{back}");
        assert!(w.opens(wt), "{}", wt.display());
    }
}

#[test]
fn absolute_and_mixed_pointer_pairs_open() {
    let w = Wt::new();
    // git's default: both absolute.
    let abs = w.root.join("abs/a");
    wt_git(
        &w.dir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "a",
            &abs.display().to_string(),
        ],
    );
    assert!(std::fs::read_to_string(abs.join(".git"))
        .unwrap()
        .starts_with("gitdir: /"));
    assert!(w.opens(&abs));
    // An absolute `.git` with a relative back-pointer, and the other way round.
    let m1 = w.root.join("m/one");
    let e1 = w.entry("one");
    w.plant(
        &m1,
        "one",
        &e1.display().to_string(),
        &relative(&e1, &m1.join(".git")),
    );
    assert!(w.opens(&m1));
    let m2 = w.root.join("m/n/two");
    let e2 = w.entry("two");
    w.plant(
        &m2,
        "two",
        &relative(&m2, &e2),
        &m2.join(".git").display().to_string(),
    );
    assert!(w.opens(&m2));
}

#[test]
fn a_relative_pointer_the_repository_does_not_name_both_ways_is_refused() {
    let w = Wt::new();
    // A worktree registered in another repository, relatively, opens there and not here.
    std::fs::create_dir_all(w.root.join("repos/o")).unwrap();
    wt_git(&w.root.join("repos/o"), &["init", "-q"]);
    let foreign = w.root.join("f/w");
    let oentry = w.root.join("repos/o/.git/worktrees/w");
    std::fs::create_dir_all(&oentry).unwrap();
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(
        foreign.join(".git"),
        format!("gitdir: {}\n", relative(&foreign, &oentry)),
    )
    .unwrap();
    std::fs::write(
        oentry.join("gitdir"),
        format!("{}\n", relative(&oentry, &foreign.join(".git"))),
    )
    .unwrap();
    assert!(Wt::open(&w.root, "o").worktree(&foreign).is_ok());
    assert!(!w.opens(&foreign), "another repository's worktree opened");

    // A sibling entry whose back-pointer names the sibling, not this directory.
    let y = w.root.join("s/y");
    w.plant_relative(&y, "y");
    assert!(w.opens(&y));
    let x = w.root.join("s/x");
    std::fs::create_dir_all(&x).unwrap();
    std::fs::write(
        x.join(".git"),
        format!("gitdir: {}\n", relative(&x, &w.entry("y"))),
    )
    .unwrap();
    assert!(!w.opens(&x), "a directory naming a sibling's entry opened");

    // Every spelling of the one right answer that is not the accepted shape.
    let wt = w.dir.join(".claude/worktrees/x");
    w.plant_relative(&wt, "x");
    assert!(w.opens(&wt), "the control did not open");
    let good_back = relative(&w.entry("x"), &wt.join(".git"));
    let set_dot_git = |text: &str| {
        std::fs::write(wt.join(".git"), format!("gitdir: {text}\n")).unwrap();
    };
    let depth = wt.components().count() - 1;
    let from_slash = w.entry("x").display().to_string();
    let past_slash = format!("{}{}", "../".repeat(depth + 3), &from_slash[1..]);
    for bad in [
        "sub/../../../../.git/worktrees/x",
        "./../../../.git/worktrees/x",
        ".././../../.git/worktrees/x",
        "../../.././.git/worktrees/x",
        "../../../.git/./worktrees/x",
        "../../..//.git/worktrees/x",
        past_slash.as_str(),
        &format!("{from_slash}/../x"),
    ] {
        set_dot_git(bad);
        assert!(!w.opens(&wt), "{bad:?} opened");
    }
    // An entry nested under a name, and the registry itself.
    std::fs::create_dir_all(w.entry("x/y")).unwrap();
    std::fs::write(
        w.entry("x/y").join("gitdir"),
        format!("{}\n", relative(&w.entry("x/y"), &wt.join(".git"))),
    )
    .unwrap();
    std::fs::write(
        w.dir.join(".git/worktrees/gitdir"),
        format!(
            "{}\n",
            relative(&w.dir.join(".git/worktrees"), &wt.join(".git"))
        ),
    )
    .unwrap();
    for bad in ["../../../.git/worktrees/x/y", "../../../.git/worktrees"] {
        set_dot_git(bad);
        assert!(!w.opens(&wt), "{bad:?} opened");
    }
    // A back-pointer off the shape, though it resolves to the right place.
    set_dot_git("../../../.git/worktrees/x");
    assert!(w.opens(&wt));
    for bad in [format!("./{good_back}"), format!("{good_back}/../.git")] {
        std::fs::write(w.entry("x").join("gitdir"), format!("{bad}\n")).unwrap();
        assert!(!w.opens(&wt), "back-pointer {bad:?} opened");
    }
    // A back-pointer resolved against the worktree rather than the entry: right only by coincidence
    // of depth, so a worktree at another depth must not open with it.
    let deep = w.root.join("d/e/f/g");
    w.plant_relative(&deep, "deep");
    assert!(w.opens(&deep));
    std::fs::write(
        w.entry("deep").join("gitdir"),
        format!("{}\n", relative(&deep, &deep.join(".git"))),
    )
    .unwrap();
    assert!(
        !w.opens(&deep),
        "a back-pointer read against the worktree opened"
    );
}

#[test]
fn a_symlink_anywhere_on_either_pointer_s_path_is_refused() {
    // Each case opens first as real directories and files, then with one of them swapped for a
    // symlink to itself: what refuses it is the link alone.
    type Case = fn(&Wt) -> (PathBuf, PathBuf);
    let cases: [(&str, Case); 5] = [
        ("the worktree directory", |w| {
            let wt = w.root.join("l/w");
            (wt.clone(), wt)
        }),
        ("an ancestor of it", |w| {
            (w.root.join("l/w"), w.root.join("l"))
        }),
        ("its .git", |w| {
            let wt = w.root.join("l/w");
            (wt.clone(), wt.join(".git"))
        }),
        ("the registry entry", |w| (w.root.join("l/w"), w.entry("w"))),
        ("the entry's gitdir", |w| {
            (w.root.join("l/w"), w.entry("w").join("gitdir"))
        }),
    ];
    for (what, case) in cases {
        let w = Wt::new();
        let (wt, link) = case(&w);
        w.plant_relative(&wt, "w");
        assert!(w.opens(&wt), "{what}: the control did not open");
        swap_for_symlink(&link);
        assert!(!w.opens(&wt), "{what}: a symlink there was followed");
    }
}
