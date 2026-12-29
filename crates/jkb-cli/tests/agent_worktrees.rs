//! `jkb task reap --agent-worktrees` over a real repository: which of Claude Code's agent worktrees
//! it removes, which it keeps and why, and that it never runs a hook, a planted fsmonitor or git in
//! a repository the environment names in place of the one it was run in.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use assert_cmd::prelude::*;
use tempfile::TempDir;

mod common;
use common::isolate_git_env;

/// A `jkb` invocation with `--db db`, run from `dir`, isolated as every other test's.
fn jkb(db: &Path, dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("jkb").unwrap();
    cmd.arg("--db").arg(db).current_dir(dir);
    isolate_git_env(&mut cmd);
    common::isolate_remote_env(&mut cmd);
    cmd.env("HOSTNAME", "host");
    common::isolate_container_env(&mut cmd);
    cmd
}

/// `git -C dir args…`, isolated from the developer's git: the one place this file spawns git.
fn git_cmd(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    isolate_git_env(&mut cmd);
    cmd
}

/// Both fixtures' spawns are isolated from the caller's repository selection and config.
#[test]
fn the_agent_worktree_fixtures_do_not_inherit_a_repository() {
    let tmp = TempDir::new().unwrap();
    common::assert_jkb_isolated(
        "the agent-worktree jkb fixture",
        &jkb(tmp.path(), tmp.path()),
    );
    common::assert_isolated(
        "the agent-worktree git fixture",
        &git_cmd(Path::new("/somewhere"), &["status"]),
    );
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_cmd(dir, args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Set the modification time of the files git's activity is judged by — the entry's `HEAD`, `index`
/// and `logs/HEAD` — to two days ago.
fn age(entry: &Path) {
    let then = SystemTime::now() - Duration::from_hours(48);
    for f in ["HEAD", "index", "logs/HEAD"] {
        let p = entry.join(f);
        if p.exists() {
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(then)
                .unwrap();
        }
    }
}

/// A repository whose agent worktrees cover every rule, and its database.
struct Fixture {
    _home: TempDir,
    home: PathBuf,
    repo: PathBuf,
    db: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = TempDir::new().unwrap();
        let root = home.path().canonicalize().unwrap();
        let repo = root.join("proj");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "worktree.useRelativePaths", "true"]);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "base"]);
        Self {
            db: root.join("jkb.db"),
            repo,
            home: root,
            _home: home,
        }
    }

    fn wt(&self, name: &str) -> PathBuf {
        self.repo.join(".claude/worktrees").join(name)
    }

    fn entry(&self, name: &str) -> PathBuf {
        self.repo.join(".git/worktrees").join(name)
    }

    /// A Claude Code agent worktree on its own `worktree-<name>` branch, as Claude Code makes one.
    fn add(&self, name: &str) -> PathBuf {
        let wt = self.wt(name);
        let branch = format!("worktree-{name}");
        git(
            &self.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                wt.to_str().unwrap(),
                "main",
            ],
        );
        wt
    }

    fn jkb(&self) -> Command {
        jkb(&self.db, &self.repo)
    }

    fn list(&self) -> String {
        git(&self.repo, &["worktree", "list", "--porcelain"])
    }

    fn branches(&self) -> String {
        git(
            &self.repo,
            &["for-each-ref", "--format=%(refname)", "refs/heads"],
        )
    }

    /// Every case of the design's table, aged past the activity window where it says so.
    fn plant(&self) -> PathBuf {
        let clean = self.add("agent-clean");
        // Ignored build output does not make a worktree dirty, and goes with it.
        std::fs::create_dir_all(clean.join("target")).unwrap();
        std::fs::write(clean.join("target/out"), "x").unwrap();

        let dirty = self.add("agent-dirty");
        std::fs::write(dirty.join("README.md"), "changed\n").unwrap();

        let untracked = self.add("agent-untracked");
        std::fs::write(untracked.join("new.txt"), "new\n").unwrap();

        self.add("agent-locked");
        git(
            &self.repo,
            &[
                "worktree",
                "lock",
                self.wt("agent-locked").to_str().unwrap(),
            ],
        );

        self.add("agent-inflight");
        self.add("agent-recent");

        self.add("agent-wtconfig");
        let sentinel = self.home.join("fsmonitor-ran");
        let monitor = self.home.join("monitor.sh");
        std::fs::write(
            &monitor,
            format!("#!/bin/sh\ntouch {}\n", sentinel.display()),
        )
        .unwrap();
        make_executable(&monitor);
        std::fs::write(
            self.entry("agent-wtconfig").join("config.worktree"),
            format!("[core]\n\tfsmonitor = {}\n", monitor.display()),
        )
        .unwrap();

        let sub = self.add("agent-submodule");
        std::fs::write(
            sub.join(".gitmodules"),
            "[submodule \"x\"]\n\tpath = x\n\turl = ../x\n",
        )
        .unwrap();
        git(&sub, &["add", ".gitmodules"]);
        git(&sub, &["commit", "-qm", "submodules"]);

        // A submodule recorded only as a gitlink in its index, with no `.gitmodules`: git refuses to
        // remove the worktree unforced, so the sweep keeps it rather than failing the run.
        let gl = self.add("agent-gitlink");
        let head = git(&self.repo, &["rev-parse", "HEAD"]);
        git(
            &gl,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{head},sub"),
            ],
        );
        git(&gl, &["commit", "-qm", "gitlink"]);

        // Its entry's `commondir` names another git directory, which git would then take its config
        // and hooks from.
        self.add("agent-redirected");
        let decoy = self.home.join("decoy");
        std::fs::create_dir_all(&decoy).unwrap();
        git(&decoy, &["init", "-q", "-b", "main"]);
        std::fs::write(
            self.entry("agent-redirected").join("commondir"),
            format!("{}\n", decoy.join(".git").display()),
        )
        .unwrap();

        let gone = self.add("agent-gone");
        std::fs::remove_dir_all(&gone).unwrap();

        // Not an agent worktree at all: never a candidate.
        let integration = self.wt("integration-x");
        git(
            &self.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "integration-x",
                integration.to_str().unwrap(),
                "main",
            ],
        );

        for name in [
            "agent-clean",
            "agent-dirty",
            "agent-untracked",
            "agent-locked",
            "agent-inflight",
            "agent-wtconfig",
            "agent-submodule",
            "agent-gitlink",
            "agent-redirected",
            "agent-gone",
            "integration-x",
        ] {
            age(&self.entry(name));
        }
        sentinel
    }
}

#[cfg(unix)]
fn make_executable(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn make_executable(_: &Path) {}

/// Every kept worktree of [`Fixture::plant`] is listed with the reason that keeps it.
fn assert_kept_reasons(text: &str) {
    for (name, why) in [
        ("agent-dirty", "uncommitted work"),
        ("agent-untracked", "uncommitted work"),
        ("agent-locked", "locked by git"),
        ("agent-inflight", "in flight (--keep)"),
        ("agent-recent", "active in the last 24 hour(s)"),
        ("agent-wtconfig", "config.worktree"),
        ("agent-submodule", ".gitmodules"),
        (
            "agent-gitlink",
            "it holds a submodule (a gitlink in its index)",
        ),
        ("agent-redirected", "not an ordinary linked worktree"),
    ] {
        let line = text
            .lines()
            .find(|l| l.starts_with(&format!("kept {name} (")))
            .unwrap_or_else(|| panic!("no kept line for {name}: {text}"));
        assert!(line.contains(why), "{name}: {line}");
    }
}

/// Under `--dry-run` the plan is printed — the one spent worktree, and a reason for each kept one —
/// and nothing changes; for real, only that worktree goes, its branch stays, and nothing planted
/// ever ran.
#[test]
fn reap_removes_only_spent_agent_worktrees() {
    let f = Fixture::new();
    let sentinel = f.plant();
    let (list, branches) = (f.list(), f.branches());

    let out = f
        .jkb()
        .args([
            "task",
            "reap",
            "--agent-worktrees",
            "--dry-run",
            "--keep",
            "agent-inflight",
            "--keep",
            "agent-not-started-yet",
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(text.contains("would remove agent-clean\n"), "{text}");
    assert_kept_reasons(&text);
    assert!(
        !text.contains("agent-gone"),
        "a vanished worktree is not judged: {text}"
    );
    assert!(
        !text.contains("integration-x"),
        "not an agent worktree: {text}"
    );
    assert!(
        text.contains("1 agent worktree(s) would be removed, 9 kept"),
        "{text}"
    );
    assert_eq!(f.list(), list, "a dry run changes no registration");
    assert_eq!(f.branches(), branches, "a dry run deletes no branch");
    assert!(f.wt("agent-clean").exists());

    let out = f
        .jkb()
        .args([
            "--json",
            "task",
            "reap",
            "--agent-worktrees",
            "--keep",
            "agent-inflight",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let removed = v["agent_worktrees"]["removed"].as_array().unwrap();
    assert_eq!(removed.len(), 1, "{v}");
    assert!(removed[0].as_str().unwrap().ends_with("agent-clean"), "{v}");

    assert!(!f.wt("agent-clean").exists(), "its directory is gone");
    let after = f.list();
    assert!(
        !after.contains("agent-clean"),
        "and its registration: {after}"
    );
    assert!(
        f.branches().contains("refs/heads/worktree-agent-clean"),
        "its branch is kept"
    );
    for name in [
        "agent-dirty",
        "agent-untracked",
        "agent-locked",
        "agent-inflight",
        "agent-recent",
        "agent-wtconfig",
        "agent-submodule",
        "agent-gitlink",
        "agent-redirected",
        "integration-x",
    ] {
        assert!(f.wt(name).exists(), "{name} was kept");
        assert!(after.contains(name), "{name} is still registered");
    }
    assert!(
        after.contains("agent-gone"),
        "a registration whose directory is gone is left alone (no prune): {after}"
    );
    assert!(!sentinel.exists(), "the planted fsmonitor never ran");
}

/// jkb's records say which agents are still working: a claim held by a subagent keeps its worktree
/// without a `--keep`.
#[test]
fn a_claim_held_by_the_agent_keeps_its_worktree() {
    let f = Fixture::new();
    f.add("agent-abc123");
    age(&f.entry("agent-abc123"));
    let mount = f.home.join("repo-t");
    std::fs::create_dir_all(&mount).unwrap();
    jkb(&f.db, &f.home)
        .args(["mount", "create", "repos/t", mount.to_str().unwrap()])
        .assert()
        .success();
    let out = jkb(&f.db, &mount)
        .args(["--global", "task", "add", "held work", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let uid = v["uid"].as_str().unwrap().to_owned();
    jkb(&f.db, &mount)
        .args([
            "task",
            "claim",
            &uid,
            "--owner",
            "claude-session:sess-1:abc123",
        ])
        .assert()
        .success();

    let out = f
        .jkb()
        .args(["task", "reap", "--agent-worktrees", "--dry-run"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(
        text.contains("kept agent-abc123 (in flight: agent abc123 holds a claim or is running"),
        "{text}"
    );

    jkb(&f.db, &mount)
        .args([
            "task",
            "release",
            &uid,
            "--owner",
            "claude-session:sess-1:abc123",
        ])
        .assert()
        .success();
    let out = f
        .jkb()
        .args(["task", "reap", "--agent-worktrees", "--dry-run"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("would remove agent-abc123"), "{text}");
}

/// A hook the repository's own config names is never run: jkb's git refuses that config outright,
/// and so nothing is removed either.
#[cfg(unix)]
#[test]
fn a_planted_hooks_path_never_runs() {
    let f = Fixture::new();
    f.add("agent-clean");
    age(&f.entry("agent-clean"));
    let hooks = f.home.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let sentinel = f.home.join("hook-ran");
    for hook in ["post-checkout", "reference-transaction", "pre-auto-gc"] {
        let p = hooks.join(hook);
        std::fs::write(&p, format!("#!/bin/sh\ntouch {}\n", sentinel.display())).unwrap();
        make_executable(&p);
    }
    git(
        &f.repo,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    let out = f
        .jkb()
        .args(["task", "reap", "--agent-worktrees"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "the audit refuses the repository: {out:?}"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("core.hookspath"),
        "{out:?}"
    );
    assert!(!sentinel.exists(), "the hook never ran");
    assert!(f.wt("agent-clean").exists(), "nothing was removed");
}

/// `GIT_DIR`/`GIT_WORK_TREE` exported at another repository do not make the sweep judge or remove
/// anything there: it works on the repository it was run in.
#[test]
fn an_exported_repository_selection_is_ignored() {
    let f = Fixture::new();
    f.add("agent-clean");
    age(&f.entry("agent-clean"));
    let victim = f.home.join("victim");
    std::fs::create_dir_all(&victim).unwrap();
    git(&victim, &["init", "-q", "-b", "main"]);
    std::fs::write(victim.join("mine.txt"), "my work\n").unwrap();
    git(&victim, &["add", "-A"]);
    git(&victim, &["commit", "-qm", "victim"]);
    let vwt = victim.join(".claude/worktrees/agent-v");
    git(
        &victim,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "worktree-agent-v",
            vwt.to_str().unwrap(),
            "main",
        ],
    );
    age(&victim.join(".git/worktrees/agent-v"));
    let before = git(&victim, &["worktree", "list", "--porcelain"]);

    let out = f
        .jkb()
        .env("GIT_DIR", victim.join(".git"))
        .env("GIT_WORK_TREE", &victim)
        .args(["task", "reap", "--agent-worktrees"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!f.wt("agent-clean").exists(), "its own spent worktree went");
    assert!(vwt.exists(), "the victim's worktree was not touched");
    assert_eq!(git(&victim, &["worktree", "list", "--porcelain"]), before);
    assert_eq!(
        std::fs::read_to_string(victim.join("mine.txt")).unwrap(),
        "my work\n"
    );
}

/// Its flags belong to it: `--keep` alone is a usage error, and so is a non-number age.
#[test]
fn keep_and_min_age_need_agent_worktrees() {
    let f = Fixture::new();
    f.jkb()
        .args(["task", "reap", "--keep", "agent-x"])
        .assert()
        .code(2);
    f.jkb()
        .args([
            "task",
            "reap",
            "--agent-worktrees",
            "--min-age-hours",
            "soon",
        ])
        .assert()
        .code(2);
    f.jkb()
        .args(["task", "reap", "--agent-worktrees", "--watch"])
        .assert()
        .code(2);
}

/// Run from inside a spent agent worktree, the sweep keeps that one: it is never removed from under
/// the command removing the others.
#[test]
fn the_worktree_it_runs_in_is_kept() {
    let f = Fixture::new();
    let wt = f.add("agent-self");
    age(&f.entry("agent-self"));
    let out = jkb(&f.db, &wt)
        .args(["task", "reap", "--agent-worktrees"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(
        text.contains("kept agent-self (this command is running in it)"),
        "{text}"
    );
    assert!(wt.exists());
}
