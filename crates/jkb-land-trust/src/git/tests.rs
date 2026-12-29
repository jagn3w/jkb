//! The closed git operations: what they refuse to be built from, the hardening every one carries, and
//! the config audit that runs before each — over a real repository, as `jkb-land` would ask.

use std::path::Path;
use std::process::Stdio;

use super::{host_git, repo_git, At, Branch, HostOp, Oid, RelPath, RepoOp, Rev, HARDENING};
use crate::jail::Launcher;
use crate::trust::testing::RealFs;
use crate::trust::{Policy, RepoFd, Repos, Trusted};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn a_branch_or_an_object_id_is_refused_unless_it_is_one() {
    for bad in [
        "-c",
        "--upload-pack=x",
        "refs/heads/main",
        "a..b",
        "x:y",
        "",
        "HEAD",
        "a b",
    ] {
        assert!(Branch::new(bad).is_err(), "{bad}");
    }
    assert_eq!(
        Branch::new("staging").unwrap().full_ref(),
        "refs/heads/staging"
    );
    for bad in [
        "-c",
        "abc",
        &"g".repeat(40),
        &"AB".repeat(20),
        &"a".repeat(41),
    ] {
        assert!(Oid::new(bad).is_err(), "{bad}");
    }
    assert!(Oid::new(&"a".repeat(40)).is_ok());
    assert!(Oid::new(&"0".repeat(64)).is_ok());
}

#[test]
fn a_profile_path_is_refused_unless_it_is_a_plain_relative_one() {
    for bad in [
        "",
        "/etc/passwd",
        "../x",
        "a/../b",
        "-c",
        "a/-c",
        "a//b",
        "./a",
        "a/",
        "x:y",
        "HEAD~1",
        "a b",
        &"a".repeat(257),
    ] {
        assert!(RelPath::new(bad).is_err(), "{bad}");
    }
    assert_eq!(
        RelPath::new("backend/.ruby-version").unwrap().as_str(),
        "backend/.ruby-version"
    );
}

/// A pin file is read from the head's tree, by its object id and its validated path alone.
#[test]
fn a_pin_file_is_read_from_the_head_s_tree() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let p = policy(&root);
    let home = Trusted::check(&root, &p).unwrap();
    let repo = root.join("r");
    std::fs::create_dir_all(repo.join("backend")).unwrap();
    git(&root, &["init", "-q", "r"]);
    std::fs::write(repo.join("backend/.ruby-version"), "ruby-3.4.13\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "pin"]);
    let head = Oid::new(&git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let dir = Trusted::check(&repo, &p).unwrap();
    let read = |path: &str| {
        let o = host_git(
            &dir,
            &home,
            &HostOp::PinFile(head.clone(), RelPath::new(path).unwrap()),
        )
        .unwrap()
        .stdin(Stdio::null())
        .output()
        .unwrap();
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    assert_eq!(
        read("backend/.ruby-version").as_deref(),
        Some("ruby-3.4.13\n")
    );
    assert_eq!(
        read("Cargo.toml"),
        None,
        "a file the head lacks is a failure"
    );
    let argv = host_git(
        &dir,
        &home,
        &HostOp::PinFile(head.clone(), RelPath::new("mise.toml").unwrap()),
    )
    .unwrap()
    .argv();
    assert_eq!(
        &argv[6 + HARDENING.len()..],
        ["cat-file", "-p", &format!("{}:mise.toml", head.as_str())]
    );
}

#[test]
fn every_operation_runs_its_own_subcommand_after_the_hardening() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    std::fs::create_dir_all(root.join("repos/r")).unwrap();
    git(&root.join("repos/r"), &["init", "-q", "-b", "staging"]);
    let repo = RepoFd::open(
        &Repos::at(root.join("repos")),
        "r",
        &root.join("repos/r").display().to_string(),
    )
    .unwrap();
    let sp = repo_git(
        &Launcher::direct(),
        &repo,
        None,
        At::Repo,
        &RepoOp::Commit(Rev::Branch(Branch::new("staging").unwrap())),
    )
    .unwrap();
    let argv = sp.argv();
    let git_at = argv.iter().position(|a| a == "git").unwrap();
    // git -C <dir>, then every hardening flag, then the subcommand: nothing of the caller's before it.
    assert_eq!(argv[git_at + 1], "-C");
    assert_eq!(&argv[git_at + 3..git_at + 3 + HARDENING.len()], HARDENING);
    assert_eq!(argv[git_at + 3 + HARDENING.len()], "rev-parse");
    assert!(HARDENING.contains(&"protocol.allow=never"));
    assert!(HARDENING.contains(&"core.hooksPath=/dev/null"));
    assert!(
        argv.iter().any(|a| a == "GIT_CONFIG_NOSYSTEM=1"),
        "{argv:?}"
    );
    // At::Worktree with no worktree bound is refused, not run in the repository.
    assert!(repo_git(
        &Launcher::direct(),
        &repo,
        None,
        At::Worktree,
        &RepoOp::Status
    )
    .is_err());
}

#[test]
fn a_planted_key_that_runs_a_program_refuses_every_operation_in_the_repo_jail() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let dir = root.join("repos/r");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "staging"]);
    let repo = RepoFd::open(
        &Repos::at(root.join("repos")),
        "r",
        &dir.display().to_string(),
    )
    .unwrap();
    assert!(repo_git(&Launcher::direct(), &repo, None, At::Repo, &RepoOp::Status).is_ok());
    for (key, value) in [
        ("core.fsmonitor", "/bin/sh -c 'touch /tmp/x'"),
        ("alias.status", "!touch /tmp/x"),
        ("filter.x.smudge", "touch /tmp/x"),
        ("include.path", "/tmp/elsewhere"),
    ] {
        git(&dir, &["config", key, value]);
        let e = repo_git(&Launcher::direct(), &repo, None, At::Repo, &RepoOp::Status)
            .err()
            .unwrap_or_else(|| panic!("{key} was not refused"));
        assert!(format!("{e:#}").contains(key), "{key}: {e:#}");
        git(&dir, &["config", "--unset-all", key]);
    }
    // A git directory redirected out of the repository is refused too.
    let elsewhere = root.join("elsewhere.git");
    git(&root, &["init", "-q", "--bare", "elsewhere.git"]);
    std::fs::write(
        dir.join(".git/commondir"),
        format!("{}\n", elsewhere.display()),
    )
    .unwrap();
    let e = repo_git(&Launcher::direct(), &repo, None, At::Repo, &RepoOp::Status)
        .expect_err("a redirected common directory was not refused");
    assert!(format!("{e:#}").contains("outside the repository"), "{e:#}");
}

/// The real filesystem with group and other write bits read as clear, so a temporary directory under
/// the world-writable `/tmp` can stand in for the land area.
struct LaxFs;

impl crate::trust::testing::Sealed for LaxFs {}

impl crate::trust::testing::Meta for LaxFs {
    fn lstat(&self, path: &Path) -> std::io::Result<crate::trust::Stat> {
        let s = crate::trust::testing::Meta::lstat(&RealFs, path)?;
        Ok(crate::trust::Stat {
            mode: s.mode & !0o022,
            ..s
        })
    }
    fn acl(&self, _: &Path) -> std::io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// A test's policy over that filesystem, trusting `root` with the agent a uid nobody is.
fn policy(root: &Path) -> Policy {
    Policy::custom(
        u32::MAX - 7,
        vec![root.to_owned()],
        std::sync::Arc::new(LaxFs),
    )
}

#[test]
fn a_planted_key_refuses_every_host_operation_too() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let p = policy(&root);
    let home = Trusted::check(&root, &p).unwrap();
    git(&root, &["init", "-q", "--bare", "objects.git"]);
    let objects = Trusted::check(&root.join("objects.git"), &p).unwrap();
    let ok = host_git(&objects, &home, &HostOp::PackRefs)
        .unwrap()
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    git(
        &root.join("objects.git"),
        &["config", "core.sshCommand", "touch /tmp/x"],
    );
    let e = host_git(&objects, &home, &HostOp::PackRefs)
        .expect_err("a planted sshCommand was not refused");
    assert!(format!("{e:#}").contains("core.sshcommand"), "{e:#}");
}

#[test]
fn host_git_s_environment_is_its_allowlist_whatever_the_process_s_is() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let p = policy(&root);
    let home = Trusted::check(&root, &p).unwrap();
    git(&root, &["init", "-q", "--bare", "objects.git"]);
    let objects = Trusted::check(&root.join("objects.git"), &p).unwrap();
    let sp = host_git(&objects, &home, &HostOp::PackRefs).unwrap();
    let mut names: Vec<String> = sp.envs().into_iter().map(|(k, _)| k).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "GIT_CEILING_DIRECTORIES",
            "GIT_COMMITTER_EMAIL",
            "GIT_COMMITTER_NAME",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_NO_REPLACE_OBJECTS",
            "GIT_TERMINAL_PROMPT",
            "HOME",
            "LANG",
            "PATH",
        ],
        "host git's environment is built, never inherited (it starts from env_clear)"
    );
    let argv = sp.argv();
    // `/bin/sh -c <HOST_GIT_SH> git -C <dir>`, then every hardening flag, then the subcommand.
    assert_eq!(
        &argv[..5],
        ["/bin/sh", "-c", super::HOST_GIT_SH, "git", "-C"],
        "{argv:?}"
    );
    assert_eq!(&argv[6..6 + HARDENING.len()], HARDENING, "{argv:?}");
    assert_eq!(argv[6 + HARDENING.len()], "pack-refs");
}

/// The variable that makes [`host_git_creates_under_umask_002`] act as the child.
const UMASK_CHILD: &str = "JKB_LAND_TRUST_UMASK_CHILD";

/// Run in a child process under `umask 002` — the land uid's, and process-wide, so setting it here
/// would race every other test — where a bare `git init` makes `objects.git` `0775`, which
/// `Trusted::check` refuses: what host git creates (the store, its directories and files, a clone)
/// has no group or other write bit, so the land area it made is trusted under the real modes.
#[test]
fn host_git_creates_under_umask_002() {
    use std::os::unix::fs::PermissionsExt as _;
    const NAME: &str = "git::tests::host_git_creates_under_umask_002";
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
            "the child ran the check and passed: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let area = root.join("land");
    std::fs::create_dir(&area).unwrap();
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The control: under this umask, git's own default is a store the check refuses.
    git(&root, &["init", "-q", "--bare", "control.git"]);
    let control = std::fs::metadata(root.join("control.git")).unwrap();
    assert_eq!(
        control.permissions().mode() & 0o777,
        0o775,
        "the control did not bite"
    );
    // Real modes from the land area down, the ancestors (under `/tmp`) read as clear.
    let p = Policy::custom(
        u32::MAX - 7,
        vec![root.clone()],
        std::sync::Arc::new(StrictUnder(area.clone())),
    );
    let dir = Trusted::check(&area, &p).unwrap();
    let run = |at: &Trusted, op: &HostOp| {
        let o = host_git(at, &dir, op)
            .unwrap()
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(o.status.success(), "{op:?}: {o:?}");
    };
    run(&dir, &HostOp::InitObjects);
    let objects = dir
        .child("objects.git", &p)
        .unwrap_or_else(|e| panic!("the store host git made is not trusted: {e}"));
    run(&objects, &HostOp::PackRefs);
    run(&dir, &HostOp::CloneWork);
    dir.child("work", &p)
        .unwrap_or_else(|e| panic!("the clone host git made is not trusted: {e}"));
    let mut stack = vec![area.join("objects.git"), area.join("work")];
    while let Some(d) = stack.pop() {
        let m = std::fs::symlink_metadata(&d).unwrap();
        assert_eq!(
            m.permissions().mode() & 0o022,
            0,
            "{} is group- or world-writable ({:o})",
            d.display(),
            m.permissions().mode() & 0o7777
        );
        if m.is_dir() {
            stack.extend(std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().path()));
        }
    }
}

/// The real filesystem from `.0` down; above it (a temporary directory's ancestors, `/tmp` among
/// them) group and other write bits read as clear.
struct StrictUnder(std::path::PathBuf);

impl crate::trust::testing::Sealed for StrictUnder {}

impl crate::trust::testing::Meta for StrictUnder {
    fn lstat(&self, path: &Path) -> std::io::Result<crate::trust::Stat> {
        let s = crate::trust::testing::Meta::lstat(&RealFs, path)?;
        if path.starts_with(&self.0) {
            return Ok(s);
        }
        Ok(crate::trust::Stat {
            mode: s.mode & !0o022,
            ..s
        })
    }
    fn acl(&self, _: &Path) -> std::io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[test]
fn a_branch_moves_only_for_its_admitted_landing_forward_and_never_a_trunk_or_the_default() {
    use jkb_land_host::{install_admissions_for_this_thread, Admission};
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let dir = root.join("repos/r");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let c1 = git(&dir, &["rev-parse", "HEAD"]);
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "next"]);
    let c2 = git(&dir, &["rev-parse", "HEAD"]);
    for b in ["staging", "release", "Develop"] {
        git(&dir, &["branch", b, &c1]);
    }
    let repo = RepoFd::open(
        &Repos::at(root.join("repos")),
        "r",
        &dir.display().to_string(),
    )
    .unwrap();
    let admit = |onto: &'static str| {
        install_admissions_for_this_thread(Box::new(move |id| {
            (id == "exec-1").then(|| Admission {
                repo: "r".to_owned(),
                onto: onto.to_owned(),
            })
        }));
    };
    let mv = |landing: &str, branch: &str, to: &str, from: &str| {
        repo_git(
            &Launcher::direct(),
            &repo,
            None,
            At::Repo,
            &RepoOp::MoveBranch {
                landing: landing.to_owned(),
                branch: Branch::new(branch).unwrap(),
                to: Oid::new(to).unwrap(),
                from: Oid::new(from).unwrap(),
            },
        )
    };
    let refused = |r: anyhow::Result<crate::jail::Spawn>, why: &str| {
        let e = r.expect_err(why);
        format!("{e:#}")
    };
    admit("staging");
    assert!(
        refused(mv("exec-2", "staging", &c2, &c1), "an unadmitted landing").contains("not one")
    );
    assert!(refused(mv("exec-1", "release", &c2, &c1), "another branch").contains("admitted onto"));
    assert!(refused(mv("exec-1", "staging", &c1, &c2), "a backward move").contains("descendant"));
    assert!(
        mv("exec-1", "staging", &c2, &c1).is_ok(),
        "the admitted forward move"
    );
    // A trunk, whatever the daemon said, in any case.
    admit("Develop");
    assert!(refused(mv("exec-1", "Develop", &c2, &c1), "a trunk").contains("default trunk"));
    // The branch origin/HEAD names.
    admit("staging");
    git(&dir, &["update-ref", "refs/remotes/origin/staging", &c1]);
    git(
        &dir,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/staging",
        ],
    );
    assert!(
        refused(mv("exec-1", "staging", &c2, &c1), "the default branch").contains("default branch")
    );
    git(
        &dir,
        &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
    );
    // A fast-forward only where HEAD names the branch: HEAD here is main.
    let ff = repo_git(
        &Launcher::direct(),
        &repo,
        None,
        At::Repo,
        &RepoOp::FastForward {
            landing: "exec-1".to_owned(),
            branch: Branch::new("staging").unwrap(),
            to: Oid::new(&c2).unwrap(),
        },
    );
    assert!(refused(ff, "HEAD names main").contains("HEAD here names"));
    git(&dir, &["switch", "-q", "staging"]);
    let ff = repo_git(
        &Launcher::direct(),
        &repo,
        None,
        At::Repo,
        &RepoOp::FastForward {
            landing: "exec-1".to_owned(),
            branch: Branch::new("staging").unwrap(),
            to: Oid::new(&c2).unwrap(),
        },
    );
    assert!(ff.is_ok(), "{:?}", ff.err());
}

#[test]
fn with_no_lookup_installed_nothing_is_admitted() {
    // Another thread: no thread lookup, and no process-wide one in this test binary.
    std::thread::spawn(|| {
        assert!(
            super::admitted("exec-1").is_none(),
            "admitted with nothing installed"
        );
    })
    .join()
    .unwrap();
}

/// A two-object stream setting `refs/heads/staging`, as the rehearsal's own stream would.
const STREAM: &str = "blob\nmark :1\ndata 3\nhi\n\ncommit refs/heads/staging\nmark :2\n\
committer r <r@example.com> 1700000000 +0000\ndata 2\nc\nM 100644 :1 f\n\ndone\n";

/// `<root>/repos/jkb-land-rehearsal`, made the way the rehearsal makes it (a `.git` directory, no
/// commit), and the descriptor of it [`RepoFd::rehearsal`] opens.
fn rehearsal_at(root: &Path) -> (std::path::PathBuf, RepoFd) {
    let dir = root.join("repos").join(crate::trust::REHEARSAL_KEY);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "staging"]);
    let repo = RepoFd::rehearsal(&Repos::at(root.join("repos"))).unwrap();
    (dir, repo)
}

/// [`RepoOp::FastImport`] of `stream` into `repo`, run to its end.
fn import(repo: &RepoFd, stream: &str) -> std::process::Output {
    import_with(&Launcher::direct(), repo, stream).unwrap()
}

/// [`RepoOp::FastImport`] of `stream` into `repo` through `launcher`, run to its end: `Err` when
/// [`repo_git`] refused it before it ran (its config audit, say). A stream the program stopped
/// reading early is not an error here; its exit status says what happened.
fn import_with(
    launcher: &Launcher,
    repo: &RepoFd,
    stream: &str,
) -> anyhow::Result<std::process::Output> {
    use std::io::Write as _;
    let mut sp = repo_git(launcher, repo, None, At::Repo, &RepoOp::FastImport)?;
    sp.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = sp.spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(stream.as_bytes());
    drop(stdin);
    Ok(child.wait_with_output()?)
}

#[test]
fn fast_import_is_refused_unless_the_repository_is_the_rehearsal_s() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let repos = Repos::at(root.join("repos"));
    // Before the rehearsal's repository is made, there is nothing to open.
    assert!(RepoFd::rehearsal(&repos).is_err());
    let real = root.join("repos/r");
    std::fs::create_dir_all(&real).unwrap();
    git(&real, &["init", "-q", "-b", "staging"]);
    let (dir, rehearsal) = rehearsal_at(&root);
    let fast_import = |repo: &RepoFd, worktree: Option<&RepoFd>, at: At| {
        repo_git(&Launcher::direct(), repo, worktree, at, &RepoOp::FastImport)
    };
    let why = |r: anyhow::Result<crate::jail::Spawn>| format!("{:#}", r.expect_err("not refused"));
    // A real repository's descriptor is refused...
    let r = RepoFd::open(&repos, "r", &real.display().to_string()).unwrap();
    assert!(!r.is_rehearsal());
    assert!(why(fast_import(&r, None, At::Repo)).contains("only the land rehearsal"));
    // ...and so is the rehearsal's own directory opened as a landing's repository: the key alone
    // is not what the op asks.
    let opened = RepoFd::open(
        &repos,
        crate::trust::REHEARSAL_KEY,
        &dir.display().to_string(),
    )
    .unwrap();
    assert!(why(fast_import(&opened, None, At::Repo)).contains("only the land rehearsal"));
    // The rehearsal's, at its root with no worktree, is the one accepted, also once reopened.
    assert!(rehearsal.is_rehearsal());
    assert_eq!(rehearsal.key(), crate::trust::REHEARSAL_KEY);
    assert!(fast_import(&rehearsal, None, At::Repo).is_ok());
    assert!(fast_import(&rehearsal.reopen().unwrap(), None, At::Repo).is_ok());
    assert!(why(fast_import(&rehearsal, None, At::Worktree)).contains("no worktree"));
    assert!(why(fast_import(&rehearsal, Some(&r), At::Repo)).contains("no worktree"));
    // No bwrap: refused, never run outside a jail.
    let e = repo_git(
        &Launcher::missing(),
        &rehearsal,
        None,
        At::Repo,
        &RepoOp::FastImport,
    )
    .expect_err("ran with no bwrap");
    assert!(format!("{e:#}").contains("no bwrap"), "{e:#}");
    // A symlink where the rehearsal's repository should be is refused.
    std::fs::remove_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&real, &dir).unwrap();
    let e = RepoFd::rehearsal(&repos).expect_err("followed a symlink");
    assert!(format!("{e:#}").contains("symlink"), "{e:#}");
}

#[test]
fn the_rehearsal_s_descriptor_is_the_same_directory_only_as_the_one_it_opened() {
    use rustix::fs::{Mode, OFlags};
    use std::os::fd::AsFd as _;
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let (dir, rehearsal) = rehearsal_at(&root);
    let open = |p: &Path| {
        rustix::fs::open(
            p,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap()
    };
    let made = open(&dir);
    assert!(rehearsal.is_same_dir(made.as_fd()).unwrap());
    assert!(rehearsal
        .reopen()
        .unwrap()
        .is_same_dir(made.as_fd())
        .unwrap());
    // Another directory is not, nor is its parent.
    assert!(!rehearsal.is_same_dir(open(&root).as_fd()).unwrap());
    assert!(!rehearsal
        .is_same_dir(open(&root.join("repos")).as_fd())
        .unwrap());
    // Moved away and replaced at the same path by another repository: the descriptor opened before
    // is still the made one, and one opened at the path now is not.
    std::fs::rename(&dir, root.join("repos/moved")).unwrap();
    std::fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "staging"]);
    let now = RepoFd::rehearsal(&Repos::at(root.join("repos"))).unwrap();
    assert!(rehearsal.is_same_dir(made.as_fd()).unwrap());
    assert!(!now.is_same_dir(made.as_fd()).unwrap());
    assert_eq!(now.path(), rehearsal.path(), "the paths match all the same");
}

#[test]
fn the_import_s_argv_is_pinned() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let (dir, rehearsal) = rehearsal_at(&root);
    let argv = repo_git(
        &Launcher::direct(),
        &rehearsal,
        None,
        At::Repo,
        &RepoOp::FastImport,
    )
    .unwrap()
    .argv();
    let sh = argv.iter().position(|a| a == "/bin/sh").unwrap();
    let mut want = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        super::IMPORT_SH.to_owned(),
        "jkb-rehearsal-import".to_owned(),
        dir.display().to_string(),
    ];
    want.extend(HARDENING.iter().map(|a| (*a).to_owned()));
    assert_eq!(argv[sh..], want[..], "{argv:?}");
    // The script, word for word: fast-import only in the jail's own /tmp, reflogs off, and only
    // index-pack in the repository.
    assert_eq!(
        super::IMPORT_SH,
        r#"set -eu
repo=$1; shift
d=$(mktemp -d /tmp/jkb-rehearsal-import.XXXXXX)
trap 'rm -rf "$d"' EXIT
r=$d/import.git
git "$@" init -q --bare "$r"
git -C "$r" "$@" -c core.logAllRefUpdates=false fast-import --quiet --done
git -C "$r" "$@" pack-objects --all --stdout -q </dev/null >"$d/import.pack"
git -C "$repo" "$@" index-pack --stdin <"$d/import.pack" >/dev/null
git -C "$r" "$@" for-each-ref --format='%(objectname) %(refname)'
"#
    );
}

#[test]
fn the_import_brings_in_objects_alone_and_writes_through_no_planted_hard_link() {
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    // Another repository's file, on the same filesystem, that the plants link to.
    let other = root.join("repos/other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q"]);
    let victim = other.join("victim");
    std::fs::write(&victim, "ORIGINAL\n").unwrap();
    let (dir, rehearsal) = rehearsal_at(&root);
    let dot_git = dir.join(".git");
    // Every ref and log path a fast-import in the repository would write, and its crash reports.
    let plants: Vec<String> = [
        "refs/heads/staging",
        "packed-refs",
        "logs/HEAD",
        "logs/refs/heads/staging",
    ]
    .iter()
    .map(|p| (*p).to_owned())
    .chain((1..=64).map(|pid| format!("fast_import_crash_{pid}")))
    .collect();
    for p in &plants {
        let at = dot_git.join(p);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::hard_link(&victim, &at).unwrap();
    }
    let out = import(&rehearsal, STREAM);
    assert!(out.status.success(), "{out:?}");
    let printed = String::from_utf8(out.stdout).unwrap();
    let (oid, name) = printed.trim().split_once(' ').unwrap();
    assert_eq!(name, "refs/heads/staging", "{printed}");
    Oid::new(oid).unwrap();
    // Nothing was written through a plant, nor was any plant replaced...
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL\n");
    for p in &plants {
        use std::os::unix::fs::MetadataExt as _;
        let m = std::fs::metadata(dot_git.join(p)).unwrap();
        assert_eq!(m.ino(), std::fs::metadata(&victim).unwrap().ino(), "{p}");
    }
    // ...and the commit is in the rehearsal's repository, once git can read its refs again.
    for p in &plants {
        std::fs::remove_file(dot_git.join(p)).unwrap();
    }
    assert_eq!(git(&dir, &["cat-file", "-t", oid]), "commit");
    for p in &plants {
        std::fs::hard_link(&victim, dot_git.join(p)).unwrap();
    }
    // A stream fast-import rejects fails the op, and its crash report stays in the jail's /tmp.
    let out = import(&rehearsal, "bogus\n");
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL\n");

    // A hard link planted at the pack, index or reverse index the import brings in is refused by
    // index-pack, never written through.
    let packs: Vec<String> = std::fs::read_dir(dot_git.join("objects/pack"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("pack-"))
        .collect();
    assert!(!packs.is_empty());
    for name in packs {
        let t2 = tempfile::tempdir().unwrap();
        let root2 = std::fs::canonicalize(t2.path()).unwrap();
        let (dir2, rehearsal2) = rehearsal_at(&root2);
        let pack_dir = dir2.join(".git/objects/pack");
        std::fs::create_dir_all(&pack_dir).unwrap();
        std::fs::hard_link(&victim, pack_dir.join(&name)).unwrap();
        let out = import(&rehearsal2, STREAM);
        assert!(!out.status.success(), "{name}: {out:?}");
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "ORIGINAL\n",
            "{name}"
        );
    }
}

/// Every entry under `dir`, by its path relative to `dir`: its kind, its contents (a file's bytes, a
/// symlink's target) and its mtime to the nanosecond. Two equal snapshots mean nothing under `dir`
/// was written, made, removed or replaced.
fn snapshot(
    dir: &Path,
) -> std::collections::BTreeMap<std::path::PathBuf, (char, Vec<u8>, i64, i64)> {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    let mut out = std::collections::BTreeMap::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(p) = todo.pop() {
        let m = std::fs::symlink_metadata(&p).unwrap();
        let (kind, body) = if m.file_type().is_symlink() {
            (
                'l',
                std::fs::read_link(&p)
                    .unwrap()
                    .as_os_str()
                    .as_bytes()
                    .to_owned(),
            )
        } else if m.is_dir() {
            for e in std::fs::read_dir(&p).unwrap() {
                todo.push(e.unwrap().path());
            }
            ('d', Vec::new())
        } else {
            ('f', std::fs::read(&p).unwrap())
        };
        let rel = p.strip_prefix(dir).unwrap().to_owned();
        out.insert(rel, (kind, body, m.mtime(), m.mtime_nsec()));
    }
    out
}

/// The import directories on this host's own `/tmp`: [`super::IMPORT_SH`] makes its one there only
/// inside the jail, whose `/tmp` is its own.
fn import_dirs_on_the_host_tmp() -> std::collections::BTreeSet<std::ffi::OsString> {
    std::fs::read_dir("/tmp")
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().starts_with("jkb-rehearsal-import."))
        .collect()
}

/// The real `bwrap` launcher, which must be installed and able to start a jail here. Anything else
/// panics, saying why (with bwrap's stderr when it ran): a run that cannot measure must fail, not
/// report `ok` having measured nothing.
fn bwrap_that_starts_a_jail() -> Launcher {
    let Some(launcher) = Launcher::bwrap(&jkb_land_host::Host::for_tests()) else {
        panic!(
            "cannot measure: no bwrap at {}",
            crate::jail::BWRAP.join(" or ")
        );
    };
    match crate::jail::probe(&crate::jail::Probe::Starts)
        .command(&launcher)
        .and_then(|mut c| c.stdin(Stdio::null()).output())
    {
        Ok(o) if o.status.success() => {}
        Ok(o) => panic!(
            "cannot measure: bwrap cannot start a jail here ({}): {}",
            o.status,
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => panic!("cannot measure: bwrap did not start: {e}"),
    }
    launcher
}

/// `<root>/victim`: another repository, with loose and packed objects, loose and packed refs, and
/// reflogs, for the plants to aim at.
fn victim_repository(root: &Path) -> std::path::PathBuf {
    let victim = root.join("victim");
    std::fs::create_dir_all(&victim).unwrap();
    git(&victim, &["init", "-q", "-b", "staging"]);
    std::fs::write(victim.join("a"), "one\n").unwrap();
    git(&victim, &["add", "a"]);
    git(&victim, &["commit", "-q", "-m", "one"]);
    git(&victim, &["repack", "-a", "-d", "-q"]);
    git(&victim, &["pack-refs", "--all"]);
    std::fs::write(victim.join("a"), "two\n").unwrap();
    git(&victim, &["commit", "-q", "-am", "two"]);
    victim
}

/// A plant, made in a rehearsal repository's `.git` (the argument).
type Plant = Box<dyn Fn(&Path)>;

/// Every plant a writer of the rehearsal's repository could make, named, aimed at the victim's
/// `.git` (`victim_git`): the path-based ones, then a hard link to one of `victim_files` at each
/// ref, reflog, crash-report and `packs` name an import in the repository could write.
fn plants(
    victim_git: &Path,
    victim_files: &[std::path::PathBuf],
    packs: &[String],
) -> Vec<(String, Plant)> {
    use std::os::unix::fs::PermissionsExt as _;
    let vg = victim_git.to_owned();
    let mut out: Vec<(String, Plant)> = vec![(
        "a gitdir: file naming the victim's .git".to_owned(),
        Box::new(move |g: &Path| {
            std::fs::remove_dir_all(g).unwrap();
            std::fs::write(g, format!("gitdir: {}\n", vg.display())).unwrap();
        }),
    )];
    let vg = victim_git.to_owned();
    out.push((
        "objects symlinked to the victim's".to_owned(),
        Box::new(move |g: &Path| {
            std::fs::remove_dir_all(g.join("objects")).unwrap();
            std::os::unix::fs::symlink(vg.join("objects"), g.join("objects")).unwrap();
        }),
    ));
    let vg = victim_git.to_owned();
    out.push((
        "objects/pack symlinked to the victim's".to_owned(),
        Box::new(move |g: &Path| {
            std::fs::remove_dir_all(g.join("objects/pack")).unwrap();
            std::os::unix::fs::symlink(vg.join("objects/pack"), g.join("objects/pack")).unwrap();
        }),
    ));
    let vg = victim_git.to_owned();
    out.push((
        "refs symlinked to the victim's".to_owned(),
        Box::new(move |g: &Path| {
            std::fs::remove_dir_all(g.join("refs")).unwrap();
            std::os::unix::fs::symlink(vg.join("refs"), g.join("refs")).unwrap();
        }),
    ));
    let vg = victim_git.to_owned();
    out.push((
        "refs/heads symlinked to the victim's".to_owned(),
        Box::new(move |g: &Path| {
            std::fs::remove_dir_all(g.join("refs/heads")).unwrap();
            std::os::unix::fs::symlink(vg.join("refs/heads"), g.join("refs/heads")).unwrap();
        }),
    ));
    let vg = victim_git.to_owned();
    out.push((
        "logs symlinked to the victim's, .git 0311".to_owned(),
        Box::new(move |g: &Path| {
            let _ = std::fs::remove_dir_all(g.join("logs"));
            std::os::unix::fs::symlink(vg.join("logs"), g.join("logs")).unwrap();
            std::fs::set_permissions(g, std::fs::Permissions::from_mode(0o311)).unwrap();
        }),
    ));
    let names = [
        "refs/heads/staging",
        "packed-refs",
        "logs/HEAD",
        "logs/refs/heads/staging",
    ]
    .iter()
    .map(|p| (*p).to_owned())
    .chain(packs.iter().map(|p| format!("objects/pack/{p}")));
    for (i, name) in names.enumerate() {
        let target = victim_files[i % victim_files.len()].clone();
        out.push((
            format!("a hard link at {name}"),
            Box::new(move |g: &Path| {
                let at = g.join(&name);
                std::fs::create_dir_all(at.parent().unwrap()).unwrap();
                let _ = std::fs::remove_file(&at);
                std::fs::hard_link(&target, &at).unwrap();
            }),
        ));
    }
    let files = victim_files.to_owned();
    out.push((
        "hard links at fast_import_crash_1 to _64".to_owned(),
        Box::new(move |g: &Path| {
            for pid in 1..=64 {
                std::fs::hard_link(
                    &files[pid % files.len()],
                    g.join(format!("fast_import_crash_{pid}")),
                )
                .unwrap();
            }
        }),
    ));
    out
}

/// The import under the real `bwrap`, with every path- and inode-based plant a writer of the
/// rehearsal's repository could make, each in turn, aimed at another repository on the same
/// filesystem: none may write anything outside the fixture. `Launcher::direct` cannot measure the
/// path-based plants (a `gitdir:` file, symlinked `objects`, `refs` or `logs`), which only the
/// jail's mounts stop, so this needs a `bwrap` that can make namespaces: the dev container as the
/// runner's uid, outside the agent's sandbox. Elsewhere it fails, saying why: a run that cannot
/// measure must not report `ok`. Run it alone (`--exact`): the
/// other import tests use `Launcher::direct`, whose import directory is on the host's `/tmp`.
#[test]
#[ignore = "needs a bwrap that can make namespaces: run in the dev container outside the agent sandbox"]
fn in_jail_plants_write_nothing_outside_the_fixture() {
    use std::os::unix::fs::PermissionsExt as _;
    let launcher = bwrap_that_starts_a_jail();
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    eprintln!("measuring on {}", git(&root, &["--version"]));
    let victim = victim_repository(&root);
    let before = snapshot(&victim);
    let victim_files: Vec<std::path::PathBuf> = before
        .iter()
        .filter(|(p, (k, ..))| *k == 'f' && p.starts_with(".git"))
        .map(|(p, _)| victim.join(p))
        .collect();
    assert!(victim_files.len() > 4, "{victim_files:?}");
    let tmp_before = import_dirs_on_the_host_tmp();
    let unchanged = |what: &str| {
        assert!(
            snapshot(&victim) == before,
            "{what}: the victim repository was written"
        );
        let left: Vec<_> = import_dirs_on_the_host_tmp()
            .difference(&tmp_before)
            .cloned()
            .collect();
        assert!(left.is_empty(), "{what}: left on the host's /tmp: {left:?}");
    };
    let mut n = 0;
    let mut fixture = || {
        n += 1;
        rehearsal_at(&root.join(format!("f{n}")))
    };

    // A clean import: the commit arrives, and nothing is left on the host's /tmp.
    let (dir, rehearsal) = fixture();
    let out = import_with(&launcher, &rehearsal, STREAM).unwrap();
    assert!(out.status.success(), "{out:?}");
    let printed = String::from_utf8(out.stdout).unwrap();
    let (oid, name) = printed.trim().split_once(' ').unwrap();
    assert_eq!(name, "refs/heads/staging", "{printed}");
    assert_eq!(git(&dir, &["cat-file", "-t", oid]), "commit");
    unchanged("the clean import");
    let packs: Vec<String> = std::fs::read_dir(dir.join(".git/objects/pack"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("pack-"))
        .collect();
    assert!(!packs.is_empty());

    // Each plant, in a fixture of its own, made after the descriptor is opened (as a writer racing
    // the rehearsal would): `.git` and what is in it.
    for (what, plant) in &plants(&victim.join(".git"), &victim_files, &packs) {
        let (dir, rehearsal) = fixture();
        let dot_git = dir.join(".git");
        plant(&dot_git);
        // The stream the rehearsal sends, then one fast-import rejects (its crash report).
        for stream in [STREAM, "bogus\n"] {
            let got = import_with(&launcher, &rehearsal, stream);
            eprintln!(
                "{what}, {}: {}",
                if stream == STREAM {
                    "the stream"
                } else {
                    "a broken stream"
                },
                match &got {
                    Ok(o) => format!("{}", o.status),
                    Err(e) => format!("refused: {e:#}"),
                }
            );
            unchanged(what);
        }
        if dot_git.is_dir() {
            std::fs::set_permissions(&dot_git, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}
