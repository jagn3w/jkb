//! Parallel task sessions end-to-end (design D36): two sessions worked at once, landed
//! through the serial merge queue, and every way that is supposed to stop rather than
//! corrupt — a conflict, a red gate, a dirty session, a task someone else holds.
//!
//! These drive the real binary against a real git repo, because everything interesting here
//! is git behaviour (a branch cannot be checked out twice; a rebase conflicts) rather than
//! anything a mock would reproduce.
//!
//! Every `land` here passes `--no-review`: these tests are about landing *mechanics*, and the
//! review gate (design D38.5) has its own tests in `staging.rs`. Without the flag each of
//! these would be re-testing the gate and nothing else.

use std::path::{Path, PathBuf};
use std::process::Command;

use assert_cmd::prelude::*;
use predicates::prelude::*;
use tempfile::TempDir;

mod common;
use common::{isolate_git_env, Daemon};

/// A scratch repo plus a database kept *outside* it — a db file inside the repo would show
/// up as an untracked change and make every land refuse a dirty tree.
struct Fixture {
    /// Kept alive so the scratch directory outlives the test; also where the fake remote goes.
    home: TempDir,
    repo: PathBuf,
    db: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = TempDir::new().unwrap();
        let repo = home.path().join("proj");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "base"]);
        Self {
            db: home.path().join("jkb.db"),
            repo,
            home,
        }
    }

    /// A `jkb` invocation rooted in the repo, with git's global config neutralized for the
    /// `git` subprocesses jkb itself spawns.
    fn jkb(&self) -> Command {
        let mut cmd = jkb(Some(&self.db));
        cmd.current_dir(&self.repo);
        cmd
    }

    /// A `jkb` invocation from a checkout of repo `t`, mounted at `repos/t` on first use: where a
    /// task naming no step is added, so it is filed in `t`'s Open work › Inbox. Not the fixture's
    /// own repo, which stays unmounted so every other command here runs unscoped as it always has.
    fn jkb_in_t(&self) -> Command {
        let dir = self.home.path().join("repo-t");
        if !dir.exists() {
            std::fs::create_dir(&dir).unwrap();
            jkb(Some(&self.db))
                .args(["mount", "create", "repos/t", dir.to_str().unwrap()])
                .assert()
                .success();
        }
        let mut cmd = jkb(Some(&self.db));
        cmd.current_dir(&dir);
        cmd
    }

    /// Add a task and return its uid.
    fn add_task(&self, text: &str) -> String {
        let out = self
            .jkb_in_t()
            .args(["--global", "task", "add", text, "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "task add: {out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["uid"].as_str().unwrap().to_owned()
    }

    /// Open a session and return its JSON description.
    fn work(&self, uid: &str) -> serde_json::Value {
        self.work_args(&["task", "work", uid, "--json"])
    }

    /// Open a session aimed at an explicit land target.
    fn work_onto(&self, uid: &str, onto: &str) -> serde_json::Value {
        self.work_args(&["task", "work", uid, "--onto", onto, "--json"])
    }

    fn work_args(&self, args: &[&str]) -> serde_json::Value {
        let out = self.jkb().args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// The task's transition history, as `task why --json` reports it.
    fn history_of(&self, uid: &str) -> Vec<serde_json::Value> {
        let out = self
            .jkb()
            .args(["--global", "--json", "task", "why", uid])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["history"].as_array().cloned().unwrap_or_default()
    }

    fn status_of(&self, uid: &str) -> String {
        let out = self
            .jkb()
            .args(["--global", "task", "show", uid, "--json"])
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["status"].as_str().unwrap_or_default().to_owned()
    }
}

/// A `jkb` invocation with `--db db`, or none for remote mode (which refuses `--db`) — the one place
/// this file spawns `jkb`, so the isolation below covers every invocation.
fn jkb(db: Option<&Path>) -> Command {
    let mut cmd = Command::cargo_bin("jkb").unwrap();
    if let Some(db) = db {
        cmd.arg("--db").arg(db);
    }
    // The same isolation the fixture's own git calls get: jkb spawns git, so the
    // developer's shell reaches it through this process just as directly.
    isolate_git_env(&mut cmd);
    common::isolate_remote_env(&mut cmd);
    // Pins the host that `host:<pid>` owner ids below are judged against: a pid is only
    // probed for liveness on the host that issued it, so an unpinned name makes every
    // claim fixture `Unknown` and nothing is ever reclaimed.
    cmd.env("HOSTNAME", "host");
    // This file spawns `jkb` too, and `task reap` here is one-shot only by accident of what
    // it happens to call today. See `common::isolate_container_env`.
    common::isolate_container_env(&mut cmd);
    cmd
}

/// Run `git` in `dir` with the developer's global config neutralized. This machine sets
/// `core.hooksPath` and commit signing globally; either would fail the fixture for reasons
/// that have nothing to do with sessions.
fn git(dir: &Path, args: &[&str]) -> String {
    run_git(git_cmd(dir, args), args)
}

/// The isolation really covers BOTH halves — selection and configuration.
///
/// It was exempted in `gitrepo.rs`'s crate-wide spawn guard on a comment saying it was pinned
/// by a test of its own, and it was not: deleting its `env_remove` calls left everything green.
/// A claimed pin that does not exist is worse than no claim, because the guard reads as covered.
#[test]
fn the_fixture_isolation_covers_selection_and_config() {
    let cmd = git_cmd(Path::new("/somewhere"), &["status"]);
    common::assert_isolated("the sessions git fixture", &cmd);
}

/// The one place the fixture's git environment is set, so [`git`] and [`git_at`] cannot drift into
/// running against different configuration.
fn git_cmd(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    isolate_git_env(&mut cmd);
    cmd
}

fn run_git(mut cmd: Command, args: &[&str]) -> String {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Commit `content` to `file` inside a session's worktree — the work an agent would do.
fn commit_in(worktree: &Path, file: &str, content: &str, message: &str) {
    std::fs::write(worktree.join(file), content).unwrap();
    git(worktree, &["add", "-A"]);
    git(worktree, &["commit", "-qm", message]);
}

/// The whole point: two tasks worked at the same time, in separate checkouts, landing one
/// after the other onto a shared branch cut from trunk.
#[test]
fn two_sessions_are_worked_in_parallel_and_land_in_sequence() {
    let f = Fixture::new();
    let a = f.add_task("first task");
    let b = f.add_task("second task");

    let sa = f.work(&a);
    let sb = f.work(&b);

    // Started from trunk, so a batch branch was cut and named after the first task; the
    // second session joined it rather than opening a batch of its own (design D36.3).
    let onto = sa["onto"].as_str().unwrap();
    assert_ne!(onto, "main", "landing on trunk would close tasks instantly");
    assert_eq!(sb["onto"].as_str().unwrap(), onto, "same batch");
    assert_ne!(
        sa["worktree"], sb["worktree"],
        "each session gets its own checkout — that is the isolation"
    );

    // Claiming is what stops a swarm run or a second click from taking the same task.
    assert_eq!(f.status_of(&a), "in_progress");

    let wa = PathBuf::from(sa["worktree"].as_str().unwrap());
    let wb = PathBuf::from(sb["worktree"].as_str().unwrap());
    commit_in(&wa, "a.txt", "from a\n", "add a");
    commit_in(&wb, "b.txt", "from b\n", "add b");

    // A gate that passes, remembered for the repo on the first land.
    f.jkb()
        .args(["task", "land", &a, "--gate", "true", "--no-review"])
        .assert()
        .success()
        .stdout(predicate::str::contains("landed"));

    // The second land needs no --gate: the repo remembers (design D36.5).
    f.jkb()
        .args(["task", "land", &b, "--no-review"])
        .assert()
        .success()
        .stdout(predicate::str::contains("landed"))
        .stdout(predicate::str::contains("remembered for this repo"));

    assert_eq!(f.status_of(&a), "done");
    assert_eq!(f.status_of(&b), "done");

    // Both changes are on the batch branch, in a linear history with no merge commits.
    let files = git(&f.repo, &["ls-tree", "-r", "--name-only", onto]);
    assert!(
        files.contains("a.txt") && files.contains("b.txt"),
        "{files}"
    );
    let merges = git(&f.repo, &["log", "--merges", "--oneline", onto]);
    assert!(merges.is_empty(), "history must stay linear: {merges}");

    // Landing cleans the sessions up; nothing is left claimed or checked out.
    f.jkb()
        .args(["task", "sessions"])
        .assert()
        .success()
        .stdout(predicate::str::contains("no sessions"));
    assert!(!wa.exists() && !wb.exists());

    // ...but the trees were ARCHIVED, not deleted (design D49). This is the promise the whole
    // rename-instead-of-unlink change exists for, and the old code satisfied every assertion
    // above while destroying the files — so the files themselves are what is asserted, not just
    // that a directory appeared.
    let archive = f.repo.join(".jkb/archive");
    let archived: Vec<PathBuf> = std::fs::read_dir(&archive)
        .expect("an archive directory exists")
        .map(|e| e.expect("readable").path())
        .collect();
    assert_eq!(
        archived.len(),
        2,
        "one archive per landed session: {archived:?}"
    );
    // Asked as "is this file recoverable from SOME archive", not counted: each session is
    // archived at what it landed, so the second — cut from the batch after the first landed —
    // legitimately carries both files.
    for want in ["a.txt", "b.txt"] {
        assert!(
            archived.iter().any(|d| d.join(want).exists()),
            "{want} is recoverable from {}",
            archive.display()
        );
    }
}

/// A local trunk ahead of its remote is the ordinary case. Cutting the batch from
/// `origin/main` there would start the work behind commits you already have — and then land
/// it as though it were on top of them.
#[test]
fn the_batch_is_cut_from_the_local_trunk_not_the_remote() {
    let f = Fixture::new();
    // Give the repo an origin, then move local `main` ahead of it.
    let remote = f.home.path().join("origin.git");
    git(&f.repo, &["init", "--bare", "-q", remote.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-q", "-u", "origin", "main"]);
    commit_in(&f.repo, "local-only.txt", "ahead\n", "local commit");

    let uid = f.add_task("task on an advanced trunk");
    let s = f.work(&uid);
    let worktree = PathBuf::from(s["worktree"].as_str().unwrap());
    assert!(
        worktree.join("local-only.txt").exists(),
        "the session must start from the local trunk, not origin/main"
    );
}

/// A second click must return you to the work in progress, not fork it onto a new branch.
#[test]
fn opening_a_session_twice_returns_the_same_one() {
    let f = Fixture::new();
    let uid = f.add_task("some task");
    let first = f.work(&uid);
    let again = f.work(&uid);
    assert_eq!(first["worktree"], again["worktree"]);
    assert_eq!(first["branch"], again["branch"]);
    assert_eq!(again["resumed"], serde_json::Value::Bool(true));
    // Re-taking the claim under a new pid is what makes resuming possible at all (D36.6).
    assert_eq!(f.status_of(&uid), "in_progress");
}

/// The collision this change exists to prevent: someone else is already on it.
///
/// Refused **before any git side effect**: no `.git/info/exclude` entry and no land target cut for
/// work this run will never do. The refusal used to come from the claim's take, after both.
#[test]
fn a_task_held_by_another_live_owner_refuses_a_session() {
    let f = Fixture::new();
    let uid = f.add_task("contended task");
    // pid 1 always exists, so this claim is unambiguously live.
    f.jkb()
        .args(["task", "claim", &uid, "--owner", "host:1"])
        .assert()
        .success();
    let exclude = f.repo.join(".git/info/exclude");
    let exclude_before = std::fs::read(&exclude).ok();
    let branches_before = git(&f.repo, &["branch", "--format=%(refname:short)"]);

    f.jkb()
        .args(["task", "work", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already being worked"));
    assert_eq!(
        std::fs::read(&exclude).ok(),
        exclude_before,
        "the refusal came after `.git/info/exclude` was written"
    );
    assert_eq!(
        git(&f.repo, &["branch", "--format=%(refname:short)"]),
        branches_before,
        "the refusal came after a land target was cut"
    );
    assert!(
        !f.repo.join(".jkb").exists(),
        "the refusal came after the session directory was made"
    );
}

/// A red gate must leave the target exactly as it was — that is the difference between a
/// merge queue and just merging. It is never moved in the first place: the gate runs on the
/// graft while it is detached, and only green advances the target.
#[test]
fn a_red_gate_leaves_the_target_where_it_was_and_keeps_the_session() {
    let f = Fixture::new();
    let uid = f.add_task("failing task");
    let s = f.work(&uid);
    let (onto, wt) = (
        s["onto"].as_str().unwrap().to_owned(),
        PathBuf::from(s["worktree"].as_str().unwrap()),
    );
    commit_in(&wt, "c.txt", "x\n", "add c");
    let before = git(&f.repo, &["rev-parse", &onto]);

    f.jkb()
        .args(["task", "land", &uid, "--gate", "false", "--no-review"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("gate failed"));

    assert_eq!(
        git(&f.repo, &["rev-parse", &onto]),
        before,
        "the target must be back where it started"
    );
    assert_eq!(f.status_of(&uid), "in_progress", "still yours to fix");
    assert!(wt.exists(), "the session survives a red gate");
}

/// **The gate runs before the target moves** — the order `scripts/merge-queue.sh` settled on. The
/// gate itself checks that the target still points at its pre-graft tip, so it goes red under the
/// old fast-forward-then-gate order, in which the target named ungated commits for the whole gate
/// and anyone cutting from it carried them away.
#[test]
fn the_target_does_not_move_until_the_gate_has_passed() {
    let f = Fixture::new();
    let uid = f.add_task("gated before it lands");
    let s = f.work(&uid);
    let (onto, wt) = (
        s["onto"].as_str().unwrap().to_owned(),
        PathBuf::from(s["worktree"].as_str().unwrap()),
    );
    commit_in(&wt, "g.txt", "x\n", "add g");
    let before = git(&f.repo, &["rev-parse", &format!("refs/heads/{onto}")]);

    let gate = format!(
        "test \"$(git -C '{}' rev-parse refs/heads/{onto})\" = {before}",
        f.repo.display()
    );
    f.jkb()
        .args(["task", "land", &uid, "--gate", &gate, "--no-review"])
        .assert()
        .success();

    let after = git(&f.repo, &["rev-parse", &format!("refs/heads/{onto}")]);
    assert_ne!(after, before, "a green gate advances the target");
    assert_eq!(
        git(&f.repo, &["show", &format!("{after}:g.txt")]),
        "x",
        "onto the graft the gate passed"
    );
    assert_eq!(f.status_of(&uid), "done");
}

/// **A gate that never finishes leaves the target where it was.** The landing is killed mid-gate
/// — no red verdict, no rollback, nothing after the gate runs at all. Under the old order the
/// target had already been fast-forwarded, so it was left on ungated commits with no record that
/// it had moved. Now the target is untouched, and the next landing goes through.
#[test]
fn an_interrupted_gate_leaves_the_target_where_it_was() {
    let f = Fixture::new();
    let uid = f.add_task("interrupted mid-gate");
    let s = f.work(&uid);
    let (onto, wt) = (
        s["onto"].as_str().unwrap().to_owned(),
        PathBuf::from(s["worktree"].as_str().unwrap()),
    );
    commit_in(&wt, "i.txt", "x\n", "add i");
    let before = git(&f.repo, &["rev-parse", &format!("refs/heads/{onto}")]);

    // The gate's shell is the landing's own child: killing its parent is the landing being
    // interrupted while the gate runs.
    f.jkb()
        .args([
            "task",
            "land",
            &uid,
            "--gate",
            "kill -9 $PPID",
            "--no-review",
        ])
        .assert()
        .failure();

    assert_eq!(
        git(&f.repo, &["rev-parse", &format!("refs/heads/{onto}")]),
        before,
        "an interrupted gate left the target on commits that never passed it"
    );
    assert_eq!(f.status_of(&uid), "in_progress");
    assert!(wt.exists(), "the session survives");

    // What the interrupted landing left in `.jkb/graft` is no obstacle to the next one.
    f.jkb()
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .success();
    assert_ne!(
        git(&f.repo, &["rev-parse", &format!("refs/heads/{onto}")]),
        before
    );
    assert_eq!(f.status_of(&uid), "done");
}

/// `refs/heads/<branch>` in `dir`'s repository.
fn tip(dir: &Path, branch: &str) -> String {
    git(dir, &["rev-parse", &format!("refs/heads/{branch}")])
}

/// **The operator's checkout of the target is on the target at every observable point** — before
/// the landing, while its gate runs, and after a red gate, an interrupted gate and a green one.
/// The graft and the gate happen in `.jkb/graft`; the checkout holding the target is only
/// fast-forwarded. The first reorder gated in that checkout, detached for the gate, so a red or
/// interrupted landing left the operator's own tree on an ungated commit, and the next landing,
/// finding no checkout of the target, went to `.jkb/base` instead.
///
/// The gates assert the checkout's branch themselves and leave a mark only when it held, so a
/// gate that was never run cannot pass for one that saw the right thing. The interrupted landing
/// is followed by a green one with no step in between, which is the recovery.
#[test]
fn the_operators_checkout_of_the_target_never_leaves_it() {
    let f = Fixture::new();
    let uid = f.add_task("landed from the operator's checkout");
    let s = f.work(&uid);
    let (onto, wt) = (
        s["onto"].as_str().unwrap().to_owned(),
        PathBuf::from(s["worktree"].as_str().unwrap()),
    );
    // The operator works on the land target in the main checkout.
    git(&f.repo, &["switch", "-q", &onto]);
    commit_in(&wt, "op.txt", "x\n", "add op");
    let on_onto = |when: &str| {
        assert_eq!(
            git(&f.repo, &["symbolic-ref", "HEAD"]),
            format!("refs/heads/{onto}"),
            "the operator's checkout left the target {when}"
        );
    };
    on_onto("before the landing");
    let before = tip(&f.repo, &onto);
    let mark = f.home.path().join("gate-saw-the-target");
    let still_on = format!(
        "test \"$(git -C '{}' symbolic-ref HEAD)\" = refs/heads/{onto} && touch '{}'",
        f.repo.display(),
        mark.display()
    );

    // Red.
    f.jkb()
        .args([
            "task",
            "land",
            &uid,
            "--gate",
            &format!("{still_on} && false"),
            "--no-review",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("gate failed"));
    assert!(
        mark.exists(),
        "the red gate did not see the checkout on the target"
    );
    on_onto("after a red gate");
    assert_eq!(tip(&f.repo, &onto), before);
    std::fs::remove_file(&mark).unwrap();

    // Interrupted: the gate's shell kills the landing that spawned it.
    f.jkb()
        .args([
            "task",
            "land",
            &uid,
            "--gate",
            &format!("{still_on} && kill -9 $PPID"),
            "--no-review",
        ])
        .assert()
        .failure();
    assert!(
        mark.exists(),
        "the interrupted gate did not see the checkout on the target"
    );
    on_onto("after an interrupted gate");
    assert_eq!(tip(&f.repo, &onto), before);
    assert_eq!(f.status_of(&uid), "in_progress");
    std::fs::remove_file(&mark).unwrap();

    // Green, straight after the interruption: nothing to clear up by hand.
    f.jkb()
        .args(["task", "land", &uid, "--gate", &still_on, "--no-review"])
        .assert()
        .success();
    assert!(
        mark.exists(),
        "the green gate did not see the checkout on the target"
    );
    on_onto("after a green gate");
    assert_ne!(tip(&f.repo, &onto), before, "the target was not advanced");
    assert_eq!(
        std::fs::read_to_string(f.repo.join("op.txt")).unwrap(),
        "x\n",
        "the operator's checkout was not fast-forwarded with its branch"
    );
    assert_eq!(f.status_of(&uid), "done");
}

/// **What a red gate leaves in `.jkb/graft` is no obstacle to the next landing.** The gate edits
/// a tracked file only the graft has; the old land checkout could not be switched back over that
/// edit, and was left detached on the ungated graft. The graft tree is reset at the start of every
/// landing, so the next one simply goes through, and the edit does not land.
///
/// Nor is the graft tree mistaken for a session or a land target meanwhile: it is detached, and
/// neither listing names it.
#[test]
fn a_gate_that_dirties_the_graft_tree_does_not_stop_the_next_landing() {
    let f = Fixture::new();
    let uid = f.add_task("red and dirty");
    let s = f.work(&uid);
    let (onto, wt) = (
        s["onto"].as_str().unwrap().to_owned(),
        PathBuf::from(s["worktree"].as_str().unwrap()),
    );
    commit_in(&wt, "only-here.txt", "x\n", "add only-here");
    let before = tip(&f.repo, &onto);

    f.jkb()
        .args([
            "task",
            "land",
            &uid,
            "--gate",
            "echo edited > only-here.txt; false",
            "--no-review",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("gate failed"))
        .stderr(predicate::str::contains("never moved"));
    let graft = f.repo.join(".jkb").join("graft");
    assert_eq!(
        std::fs::read_to_string(graft.join("only-here.txt")).unwrap(),
        "edited\n",
        "the premise: the gate's edit is still in the graft tree"
    );
    assert_eq!(tip(&f.repo, &onto), before);
    assert_eq!(f.status_of(&uid), "in_progress");

    let sessions = f
        .jkb()
        .args(["task", "sessions", "--json"])
        .output()
        .unwrap();
    assert!(sessions.status.success(), "{sessions:?}");
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&sessions.stdout).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "the graft tree is listed as a session: {rows:?}"
    );
    let staging = f.staging(&[]).to_string();
    assert!(
        !staging.contains(".jkb/graft"),
        "the graft tree is named in the staging listing: {staging}"
    );

    f.jkb()
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .success();
    assert_eq!(
        git(
            &f.repo,
            &["show", &format!("refs/heads/{onto}:only-here.txt")]
        ),
        "x",
        "the gate's edit landed"
    );
    assert_eq!(f.status_of(&uid), "done");
}

/// **An untracked file a gate leaves in `.jkb/graft` does not stop a later landing that adds it,
/// and ignored build output there stays warm.** `reset --hard` keeps untracked files, so without
/// the `clean -fd` a branch adding `new.txt` failed `checkout --detach` on every landing until
/// somebody deleted the file by hand — and the gate would not have seen exactly what the target
/// becomes. Ignored files are deliberately kept (`clean` without `-x`), so a gate's build directory
/// is not rebuilt from cold every landing.
#[test]
fn a_gate_s_untracked_file_does_not_block_a_branch_that_adds_it() {
    let f = Fixture::new();
    let a = f.add_task("leaves a stray file");
    let b = f.add_task("adds the same file");
    let sa = f.work(&a);
    let sb = f.work(&b);
    let onto = sa["onto"].as_str().unwrap().to_owned();
    assert_eq!(sb["onto"].as_str().unwrap(), onto, "the premise: one batch");
    commit_in(
        Path::new(sa["worktree"].as_str().unwrap()),
        "a.txt",
        "a\n",
        "add a",
    );
    commit_in(
        Path::new(sb["worktree"].as_str().unwrap()),
        "new.txt",
        "from b\n",
        "add new",
    );
    // `warm/` is ignored, as a build directory would be.
    let exclude = f.repo.join(".git/info/exclude");
    let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
    text.push_str("warm/\n");
    std::fs::write(&exclude, text).unwrap();

    f.jkb()
        .args([
            "task",
            "land",
            &a,
            "--gate",
            "echo stray > new.txt; mkdir -p warm; echo built > warm/out; false",
            "--no-review",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("gate failed"));
    let graft = f.repo.join(".jkb").join("graft");
    assert!(
        graft.join("new.txt").exists() && graft.join("warm/out").exists(),
        "the premise: the gate left an untracked and an ignored file in the graft tree"
    );

    f.jkb()
        .args([
            "task",
            "land",
            &b,
            "--gate",
            "test \"$(cat new.txt)\" = 'from b' && test -f warm/out",
            "--no-review",
        ])
        .assert()
        .success();
    assert_eq!(
        git(&f.repo, &["show", &format!("refs/heads/{onto}:new.txt")]),
        "from b"
    );
    assert_eq!(f.status_of(&b), "done");
}

/// **A reviewer's detached checkout of a task branch never blocks a landing.** `git worktree add
/// --detach <path> <branch>` is how a reviewer reads a branch; a guard keyed on detached
/// checkouts above the target refused every landing while one existed. Nothing here inspects
/// other checkouts, so the landing goes through and the reviewer's checkout is left as it was.
#[test]
fn a_reviewers_detached_checkout_does_not_block_a_landing() {
    let f = Fixture::new();
    let uid = f.add_task("under review");
    let s = f.work(&uid);
    let (onto, wt, branch) = (
        s["onto"].as_str().unwrap().to_owned(),
        PathBuf::from(s["worktree"].as_str().unwrap()),
        s["branch"].as_str().unwrap().to_owned(),
    );
    commit_in(&wt, "rv.txt", "x\n", "add rv");
    let head = tip(&f.repo, &branch);
    let review = f.home.path().join("review");
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            review.to_str().unwrap(),
            &branch,
        ],
    );
    let before = tip(&f.repo, &onto);

    f.jkb()
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .success();
    assert_ne!(tip(&f.repo, &onto), before);
    assert_eq!(f.status_of(&uid), "done");
    assert_eq!(
        git(&review, &["rev-parse", "HEAD"]),
        head,
        "the reviewer's checkout moved"
    );
    assert!(
        !git_cmd(&review, &["symbolic-ref", "-q", "HEAD"])
            .status()
            .unwrap()
            .success(),
        "the reviewer's checkout was put on a branch"
    );
}

/// **A directory at `.jkb/graft` that git does not register is refused, with its remedy.** It is
/// not known to be jkb's, so the landing neither resets nor removes it, and nothing moves.
#[test]
fn an_unregistered_graft_directory_refuses_the_landing_with_its_remedy() {
    let f = Fixture::new();
    let uid = f.add_task("graft path taken");
    let s = f.work(&uid);
    let (onto, wt) = (
        s["onto"].as_str().unwrap().to_owned(),
        PathBuf::from(s["worktree"].as_str().unwrap()),
    );
    commit_in(&wt, "u.txt", "x\n", "add u");
    let graft = f.repo.join(".jkb").join("graft");
    std::fs::create_dir_all(&graft).unwrap();
    std::fs::write(graft.join("keep.txt"), "someone's\n").unwrap();
    let before = tip(&f.repo, &onto);

    f.jkb()
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "git does not know it as a worktree",
        ))
        .stderr(predicate::str::contains("move it out of the way"));
    assert_eq!(tip(&f.repo, &onto), before);
    assert_eq!(f.status_of(&uid), "in_progress");
    assert_eq!(
        std::fs::read_to_string(graft.join("keep.txt")).unwrap(),
        "someone's\n"
    );

    // Moved out of the way, the landing goes through.
    std::fs::remove_dir_all(&graft).unwrap();
    f.jkb()
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .success();
    assert_eq!(f.status_of(&uid), "done");
}

/// **A target moved during the gate is refused, not clobbered.** The advance is a
/// compare-and-swap against the tip the graft rebased onto: something else moving the target
/// while the gate runs gets its commit kept and the landing refused, and the task stays open.
/// Under the old order the target had already been advanced before the gate, so the other
/// writer's move silently replaced the landing and the task was marked done over work that was
/// not in the target.
#[test]
fn a_target_moved_during_the_gate_is_refused_not_clobbered() {
    let f = Fixture::new();
    let uid = f.add_task("raced during the gate");
    let s = f.work(&uid);
    let (onto, wt) = (
        s["onto"].as_str().unwrap().to_owned(),
        PathBuf::from(s["worktree"].as_str().unwrap()),
    );
    commit_in(&wt, "r.txt", "x\n", "add r");
    let before = git(&f.repo, &["rev-parse", &format!("refs/heads/{onto}")]);
    // A commit on top of the target that the graft does not contain — another writer's.
    let tree = git(&f.repo, &["rev-parse", &format!("{before}^{{tree}}")]);
    let other = git(
        &f.repo,
        &["commit-tree", &tree, "-p", &before, "-m", "someone else"],
    );

    let gate = format!(
        "git -C '{}' update-ref refs/heads/{onto} {other}",
        f.repo.display()
    );
    f.jkb()
        .args(["task", "land", &uid, "--gate", &gate, "--no-review"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("PASSED the gate"))
        .stderr(predicate::str::contains("moved while the gate ran"));

    assert_eq!(
        git(&f.repo, &["rev-parse", &format!("refs/heads/{onto}")]),
        other,
        "the other writer's move was overwritten"
    );
    assert_eq!(f.status_of(&uid), "in_progress", "nothing landed");
    assert!(wt.exists());
}

/// Two sessions touching the same lines: the second must eject, not be resolved blind.
#[test]
fn a_conflicting_second_land_ejects_without_touching_the_target() {
    let f = Fixture::new();
    let a = f.add_task("edit readme one");
    let b = f.add_task("edit readme two");
    let sa = f.work(&a);
    let sb = f.work(&b);
    let onto = sa["onto"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(sa["worktree"].as_str().unwrap()),
        "README.md",
        "one\n",
        "readme one",
    );
    commit_in(
        Path::new(sb["worktree"].as_str().unwrap()),
        "README.md",
        "two\n",
        "readme two",
    );

    f.jkb()
        .args(["task", "land", &a, "--no-gate", "--no-review"])
        .assert()
        .success();
    let after_a = git(&f.repo, &["rev-parse", &onto]);

    f.jkb()
        .args(["task", "land", &b, "--no-gate", "--no-review"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not rebase cleanly"))
        // The message must point at the checkout that has the context to fix it.
        .stderr(predicate::str::contains("git rebase"));

    assert_eq!(git(&f.repo, &["rev-parse", &onto]), after_a);
    assert_eq!(f.status_of(&b), "in_progress");
}

/// Uncommitted work would silently not land. Refuse instead.
#[test]
fn a_session_with_uncommitted_work_refuses_to_land() {
    let f = Fixture::new();
    let uid = f.add_task("half done task");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&wt, "d.txt", "committed\n", "add d");
    std::fs::write(wt.join("d.txt"), "edited but not committed\n").unwrap();

    f.jkb()
        .args(["task", "land", &uid, "--no-gate", "--no-review"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("uncommitted changes"));
}

/// Nothing to land is a mistake worth naming, not a no-op success.
#[test]
fn landing_a_session_with_no_commits_says_so() {
    let f = Fixture::new();
    let uid = f.add_task("untouched task");
    f.work(&uid);
    f.jkb()
        .args(["task", "land", &uid, "--no-gate", "--no-review"])
        .assert()
        .failure()
        // The refusal comes from `staging::land_blocker` — the same string the In Flight row
        // renders, which is the point: the row cannot say "Landable" about a task refused
        // here, because there is only one sentence and both surfaces read it.
        .stderr(predicate::str::contains(
            "It has no commits that the staging branch does not",
        ));
}

/// A disposal that could not move the tree must not take the task down with it.
///
/// From inside a sandboxed session `archive::stow` is refused, so `abandon` defers. It used to
/// then run `git branch -D` on a branch the surviving worktree still had checked out; git refuses,
/// `?` bailed before the claim was released, and the task was left `in_progress` claimed by a
/// session whose worktree still exists — so `is_alive` said Yes and neither `doctor --fix` nor
/// `task reclaim` could free it. Re-running failed identically.
///
/// The refusal is provoked without a sandbox: a regular file where `.jkb/archive` must be created
/// makes `stow` fail for the same reason it fails there — nothing can be moved.
#[test]
fn a_deferred_abandon_still_reopens_the_task_and_keeps_the_branch() {
    let f = Fixture::new();
    let uid = f.add_task("deferred abandon task");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    let branch = s["branch"].as_str().unwrap().to_owned();
    commit_in(&wt, "d.txt", "work\n", "add d");

    std::fs::write(f.repo.join(".jkb/archive"), b"in the way").expect("block the archive");

    f.jkb()
        .args(["task", "abandon", &uid, "--delete-branch"])
        .assert()
        .success();

    assert_eq!(
        f.status_of(&uid),
        "open",
        "the task is back on the frontier"
    );
    assert!(wt.exists(), "the tree it could not move is still there");
    assert!(
        !git(&f.repo, &["rev-parse", "--verify", &branch]).is_empty(),
        "and its branch survives — `git branch -D` cannot run while that worktree holds it"
    );

    // ...and the claim really is free, which is what the wedge cost: the task must be workable.
    f.jkb().args(["task", "work", &uid]).assert().success();
}

/// A deferred disposal is badged by **what the sweep will do with it**, not by the existence of
/// a record.
///
/// `[awaiting archive]` is a promise that something is going to finish this. A record the sweep
/// will HOLD is the opposite claim, and rendering the two the same is the hand-written
/// "a sweep will finish this" the verdict seam exists to stop — an operator reading the listing
/// to find live work would wait for a move that nothing was ever going to make.
///
/// The two states are provoked from ONE record, so what changes between the assertions is only
/// what the sweep can do about it. A test that made two records could pass while the badge merely
/// tracked which command wrote them.
#[test]
fn a_deferred_session_is_badged_by_what_the_sweep_will_do_with_it() {
    let f = Fixture::new();
    let uid = f.add_task("badged session task");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&wt, "g.txt", "work\n", "add g");

    // The same provocation the deferral test above uses: nothing can be moved into a regular file.
    std::fs::write(f.repo.join(".jkb/archive"), b"in the way").expect("block the archive");
    f.jkb().args(["task", "abandon", &uid]).assert().success();
    assert!(
        wt.exists(),
        "the premise: the tree it could not move is still there"
    );

    let row = |f: &Fixture| -> serde_json::Value {
        let out = f
            .jkb()
            .args(["task", "sessions", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "task sessions: {out:?}");
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
        rows.iter()
            .find(|r| r["worktree"].as_str() == wt.to_str())
            .unwrap_or_else(|| panic!("the deferred checkout is listed: {rows:?}"))
            .clone()
    };

    let clean = row(&f);
    assert_eq!(
        clean["awaiting_archive"],
        serde_json::json!(true),
        "a clean, identified tree is one the next sweep moves: {clean}"
    );
    assert_eq!(
        clean["archive_blocked"],
        serde_json::json!(false),
        "and nothing is blocking it: {clean}"
    );

    // Now put something in it that no sweep may throw away. The record has not changed; what the
    // sweep can do about it has.
    std::fs::write(wt.join("untracked.txt"), "mine\n").expect("dirty the tree");
    let dirty = row(&f);
    assert_eq!(
        dirty["archive_blocked"],
        serde_json::json!(true),
        "uncommitted work holds the disposal, and the listing must say so: {dirty}"
    );
    assert_eq!(
        dirty["awaiting_archive"],
        serde_json::json!(false),
        "the two are never both true — that would promise a move and refuse it at once: {dirty}"
    );

    // And `doctor` agrees, from the same read: it is the surface the badge sends you to. It must
    // count this record as HELD and not as awaiting — the promise the badge above was changed to
    // stop making. The first version of this assertion pinned "1 awaiting archive" for a record it
    // had just made held, which is the lumped wording rather than the fix.
    f.jkb()
        .args(["doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("is HELD"))
        .stdout(predicate::str::contains("0 awaiting archive, 1 held"));
}

/// Abandoning returns the task to the frontier and takes the checkout with it — but keeps
/// the branch, because the commits on it are real work.
#[test]
fn abandoning_reopens_the_task_and_removes_the_worktree() {
    let f = Fixture::new();
    let uid = f.add_task("abandoned task");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    let branch = s["branch"].as_str().unwrap().to_owned();
    commit_in(&wt, "e.txt", "work\n", "add e");

    f.jkb().args(["task", "abandon", &uid]).assert().success();

    assert!(!wt.exists());
    assert_eq!(f.status_of(&uid), "open", "back on the frontier");
    assert!(
        !git(&f.repo, &["rev-parse", "--verify", &branch]).is_empty(),
        "the branch keeps the commits"
    );
    // And with the claim gone, the task can be worked again.
    f.jkb().args(["task", "work", &uid]).assert().success();
}

/// Abandon refuses a dirty session the way land does — **with the deletions caveat**. It is the
/// verb the disposal sweep's commit-or-force remedy names, and it used to say only "commit them",
/// over exactly the part-way removal (tracked files missing, nothing else) whose remedy is
/// `git restore .`. Ordinary edits get no caveat: the control.
#[test]
fn abandon_caveats_a_part_way_removal_like_land_does() {
    let f = Fixture::new();
    let uid = f.add_task("half removed task");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&wt, "e.txt", "work\n", "add e");

    std::fs::remove_file(wt.join("e.txt")).unwrap();
    f.jkb()
        .args(["task", "abandon", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has uncommitted changes"))
        .stderr(predicate::str::contains("part-way removal"))
        .stderr(predicate::str::contains(format!(
            "`git -C {} restore .`",
            wt.display()
        )));
    assert!(wt.exists(), "a refused abandon leaves the checkout alone");

    std::fs::write(wt.join("e.txt"), "edited\n").unwrap();
    f.jkb()
        .args(["task", "abandon", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has uncommitted changes"))
        .stderr(predicate::str::contains("part-way removal").not());
    assert_eq!(f.status_of(&uid), "in_progress", "nothing was abandoned");
}

/// The shape the caveat was introduced for: MANY tracked files missing at once (a `git worktree
/// remove` that stopped part-way through 152 of them), nothing staged, nothing untracked. Abandon
/// counts them through the same reader `land` uses and says so, rather than "commit them".
#[test]
fn abandon_caveats_a_many_file_part_way_removal_with_its_count() {
    const N: usize = 40;
    let f = Fixture::new();
    let uid = f.add_task("mass removed task");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    for i in 0..N {
        std::fs::write(wt.join(format!("f{i:02}.txt")), format!("{i}\n")).unwrap();
    }
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-qm", "many files"]);
    for i in 0..N {
        std::fs::remove_file(wt.join(format!("f{i:02}.txt"))).unwrap();
    }

    f.jkb()
        .args(["task", "abandon", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has uncommitted changes"))
        .stderr(predicate::str::contains(format!(
            "Those {N} change(s) are deletions of tracked files and nothing else"
        )))
        .stderr(predicate::str::contains(format!(
            "`git -C {} restore .`",
            wt.display()
        )));
    assert!(wt.exists(), "a refused abandon leaves the checkout alone");
    assert_eq!(f.status_of(&uid), "in_progress", "nothing was abandoned");
}

/// A checkout git cannot read is refused apart from a dirty one: it may hold nothing to commit, so
/// "commit them" is the wrong advice — it names `git status` to look and `--force` to proceed. Its
/// `.git` link removed, git answers about the enclosing repository instead, which is no answer
/// about this tree; the directory is still there, so it is not "already gone" either.
#[test]
fn abandon_refuses_a_checkout_git_cannot_read_apart_from_a_dirty_one() {
    let f = Fixture::new();
    let uid = f.add_task("unreadable task");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&wt, "e.txt", "work\n", "add e");
    std::fs::remove_file(wt.join(".git")).unwrap();

    f.jkb()
        .args(["task", "abandon", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!(
            "git could not read {}",
            wt.display()
        )))
        .stderr(predicate::str::contains(format!(
            "`git -C {} status`",
            wt.display()
        )))
        .stderr(predicate::str::contains("pass --force"))
        .stderr(predicate::str::contains("has uncommitted changes").not());
    assert!(wt.exists(), "a refused abandon leaves the checkout alone");
    assert_eq!(f.status_of(&uid), "in_progress", "nothing was abandoned");

    // `--force` is the answer the refusal names, and it is accepted.
    f.jkb()
        .args(["task", "abandon", &uid, "--force"])
        .assert()
        .success();
    assert_eq!(f.status_of(&uid), "open", "back on the frontier");
}

/// A session outlives the process that opened it: the worktree is the liveness signal, and
/// the claim must survive the owner-existence reclaim.
///
/// It must also be *reported as a plain session*. Nothing can observe whether anyone is
/// sitting in one — the owner's pid belongs to the one-second `jkb task work` process — so a
/// report that labels sessions "unattended" labels every one of them, including the one you
/// are working in, and advises abandoning it.
#[test]
fn a_session_survives_the_process_that_opened_it_and_is_reported_plainly() {
    let f = Fixture::new();
    let uid = f.add_task("walked away task");
    f.work(&uid); // the `jkb` process that claimed it has already exited

    f.jkb()
        .args(["task", "reclaim"])
        .assert()
        .success()
        .stdout(predicate::str::contains("reclaimed 0"));
    assert_eq!(f.status_of(&uid), "in_progress");

    f.jkb()
        .args(["task", "sessions"])
        .assert()
        .success()
        .stdout(predicate::str::contains("walked-away-task"))
        .stdout(predicate::str::contains("unattended").not());
    f.jkb()
        .args(["doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("task sessions: 1 in flight"))
        .stdout(predicate::str::contains("unattended").not());
}

/// The untracked-directory lines of a `doctor` run's stdout.
fn untracked_report(out: &std::process::Output) -> String {
    assert!(out.status.success(), "doctor: {out:?}");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip_while(|l| !l.starts_with("untracked session directories"))
        .take_while(|l| l.starts_with("untracked") || l.starts_with("  "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A directory under `.jkb/work` that git does not list is REPORTED, and only a provable stub is
/// removed, and only under `--fix`.
///
/// The stub is what a hand-run `git worktree remove` leaves from inside a sandboxed session: git's
/// half succeeds, the filesystem's stops at the protected `.claude`. The second directory holds a
/// file — it may be a worktree whose registration was lost while holding real work — so `--fix`
/// must leave every byte of it. A live session beside them is not reported at all.
#[test]
fn doctor_reports_session_directories_git_does_not_list_and_sweeps_only_stubs() {
    let f = Fixture::new();
    let uid = f.add_task("live session task");
    let live = PathBuf::from(f.work(&uid)["worktree"].as_str().unwrap().to_owned());
    let work = f.repo.join(".jkb/work");
    let stub = work.join("removed-by-hand");
    std::fs::create_dir_all(stub.join(".claude")).unwrap();
    let lost = work.join("lost-registration");
    std::fs::create_dir_all(&lost).unwrap();
    std::fs::write(lost.join("only-copy.txt"), "real work\n").unwrap();

    let report = untracked_report(&f.jkb().args(["doctor"]).output().unwrap());
    assert!(
        report.starts_with("untracked session directories: 2 "),
        "{report}"
    );
    assert!(
        report.contains("removed-by-hand — an empty stub"),
        "{report}"
    );
    assert!(
        report.contains("lost-registration — holds files"),
        "{report}"
    );
    assert!(
        !report.contains(live.file_name().unwrap().to_str().unwrap()),
        "a session git lists is not untracked: {report}"
    );
    assert!(stub.exists(), "a plain `doctor` deletes nothing");

    let fixed = untracked_report(&f.jkb().args(["doctor", "--fix"]).output().unwrap());
    assert!(fixed.contains("removed-by-hand — removed"), "{fixed}");
    assert!(!stub.exists(), "--fix sweeps the stub");
    assert_eq!(
        std::fs::read_to_string(lost.join("only-copy.txt")).unwrap(),
        "real work\n",
        "and never a directory that holds anything"
    );
    assert!(live.join(".git").exists(), "nor the live session");

    let after = untracked_report(&f.jkb().args(["doctor"]).output().unwrap());
    assert!(
        after.starts_with("untracked session directories: 1 "),
        "{after}"
    );
}

/// A stub whose removal is refused is LEFT, said so, and `doctor --fix` still succeeds — the
/// session's own stub answers `EPERM` on its `.claude` (D49), so a sweep that failed on a refusal
/// would fail for ever in exactly the session that noticed the problem. The refusal is provoked
/// with a read-only stub directory, which refuses the unlink of its `.claude` the same way.
#[cfg(unix)]
#[test]
fn doctor_fix_leaves_a_stub_it_cannot_remove_and_says_so() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::new();
    let stub = f.repo.join(".jkb/work/own-session");
    std::fs::create_dir_all(stub.join(".claude")).unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o555)).unwrap();

    let out = f.jkb().args(["doctor", "--fix"]).output().unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let report = untracked_report(&out);
    assert!(
        report.contains("own-session — an empty stub, left:"),
        "{report}"
    );
    assert!(stub.join(".claude").exists(), "the refusal leaves it whole");
}

/// A directory a removal record names is the deferred-removal report's, not this one's: these
/// lines are for directories NOTHING is tracking. The record's checkout is made unknown to git by
/// dropping its registration, so the only thing that keeps it off this report is the record.
#[test]
fn a_directory_a_removal_record_names_is_not_reported_as_untracked() {
    let f = Fixture::new();
    let uid = f.add_task("recorded removal task");
    let wt = PathBuf::from(f.work(&uid)["worktree"].as_str().unwrap().to_owned());
    std::fs::write(f.repo.join(".jkb/archive"), b"in the way").expect("block the archive");
    f.jkb().args(["task", "abandon", &uid]).assert().success();
    assert!(wt.exists(), "the premise: the disposal was deferred");
    std::fs::remove_dir_all(f.repo.join(".git/worktrees")).unwrap();
    assert!(
        !git(&f.repo, &["worktree", "list"]).contains(".jkb/work"),
        "the premise: git no longer lists it"
    );

    let out = f.jkb().args(["doctor"]).output().unwrap();
    assert!(
        untracked_report(&out).is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// A registration whose path is not visible here — a session opened on the other side of the
/// container bind, registered under that side's path — still covers the directory of that name
/// here. Reproduced by moving a registered worktree out from under git: its registration names a
/// path that no longer exists, and the directory it names lives on under `.jkb/work`.
#[test]
fn a_registration_this_process_cannot_see_still_covers_its_directory() {
    let f = Fixture::new();
    let elsewhere = f.home.path().join("other-side/proj/.jkb/work");
    std::fs::create_dir_all(&elsewhere).unwrap();
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "task/across-the-bind",
            elsewhere.join("across-the-bind").to_str().unwrap(),
        ],
    );
    std::fs::create_dir_all(f.repo.join(".jkb/work")).unwrap();
    std::fs::rename(
        elsewhere.join("across-the-bind"),
        f.repo.join(".jkb/work/across-the-bind"),
    )
    .unwrap();

    let out = f.jkb().args(["doctor"]).output().unwrap();
    assert!(
        untracked_report(&out).is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// `.jkb/base` is a reusable checkout. Landing a second batch onto a different branch used to
/// die on `git worktree add` into the existing directory, and stay dead until it was deleted
/// by hand.
#[test]
fn landing_onto_a_second_target_reuses_the_base_checkout() {
    let f = Fixture::new();
    // Batch one: cut from trunk, landed, so `.jkb/base` is left holding that branch.
    let a = f.add_task("first batch task");
    let sa = f.work(&a);
    commit_in(
        Path::new(sa["worktree"].as_str().unwrap()),
        "a.txt",
        "a\n",
        "a",
    );
    f.jkb()
        .args(["task", "land", &a, "--no-gate", "--no-review"])
        .assert()
        .success();
    assert!(
        f.repo.join(".jkb/base").exists(),
        "the batch checkout survives"
    );

    // Batch two: a different target entirely.
    let b = f.add_task("second batch task");
    let sb = f.work_onto(&b, "other-batch");
    assert_eq!(sb["onto"].as_str().unwrap(), "other-batch");
    commit_in(
        Path::new(sb["worktree"].as_str().unwrap()),
        "b.txt",
        "b\n",
        "b",
    );
    f.jkb()
        .args(["task", "land", &b, "--no-gate", "--no-review"])
        .assert()
        .success()
        .stdout(predicate::str::contains("landed"));
    assert!(git(&f.repo, &["ls-tree", "-r", "--name-only", "other-batch"]).contains("b.txt"));
}

/// A merged batch must not keep attracting new sessions, and must not stay undeletable
/// because jkb is holding a checkout of it.
#[test]
fn a_merged_batch_is_released_rather_than_rejoined() {
    let f = Fixture::new();
    let a = f.add_task("batch opener");
    let sa = f.work(&a);
    let batch = sa["onto"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(sa["worktree"].as_str().unwrap()),
        "a.txt",
        "a\n",
        "a",
    );
    f.jkb()
        .args(["task", "land", &a, "--no-gate", "--no-review"])
        .assert()
        .success();

    // Merge the batch into trunk, the way finishing a PR would.
    git(&f.repo, &["merge", "-q", "--ff-only", &batch]);

    // A new task must start a NEW batch, not rejoin the merged one...
    let b = f.add_task("task after the merge");
    let sb = f.work(&b);
    assert_ne!(
        sb["onto"].as_str().unwrap(),
        batch,
        "a merged batch must not attract new work"
    );
    // ...and the merged branch must be deletable, which it is not while a worktree holds it.
    git(&f.repo, &["branch", "-d", &batch]);
}

/// A task can carry two `branch=` values — `jkb task start` writes one too. Picking the wrong
/// one opens a second session for a task that already has one, and then `land` cannot find it.
#[test]
fn a_second_branch_tag_does_not_fork_the_session() {
    let f = Fixture::new();
    let uid = f.add_task("task tagged twice");
    let first = f.work(&uid);
    // A tag that sorts AFTER the session's own branch, which is what a naive map keeps.
    f.jkb()
        .args(["task", "tag", "add", &uid, "branch=zzz-stale-branch"])
        .assert()
        .success();

    let again = f.work(&uid);
    assert_eq!(
        again["worktree"], first["worktree"],
        "the live session must win over a stale branch tag"
    );
    let wt = PathBuf::from(again["worktree"].as_str().unwrap());
    commit_in(&wt, "x.txt", "x\n", "x");
    f.jkb()
        .args(["task", "land", &uid, "--no-gate", "--no-review"])
        .assert()
        .success()
        .stdout(predicate::str::contains("landed"));
}

/// Re-targeting a session cannot leave the task claiming two land targets at once.
///
/// Where a branch lands is a **column** on that branch's record now, so "two targets" is not a
/// state the store can hold for one branch — a re-target overwrites it. `task work` returns the
/// same session, so both runs are about the same branch.
#[test]
fn retargeting_a_session_replaces_the_target_it_records() {
    let f = Fixture::new();
    let uid = f.add_task("retargeted task");
    let first = f.work_onto(&uid, "batch-one");
    let second = f.work_onto(&uid, "batch-two");
    assert_eq!(
        first["branch"], second["branch"],
        "setup: the second run must return the same session"
    );
    assert_eq!(second["onto"].as_str().unwrap(), "batch-two");

    // The target is a label on the task's history, so retargeting appends rather than
    // overwriting — and what any reader takes is the **latest**. Both entries are here; only one
    // of them is the answer.
    let out = f
        .jkb()
        .args(["--global", "task", "why", &uid, "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let targets: Vec<&str> = v["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["onto"].as_str())
        .collect();
    assert_eq!(
        targets.last(),
        Some(&"batch-two"),
        "the latest is the answer"
    );
}

/// jkb appends its exclusion; it must never rewrite a file whose contents it did not author.
#[test]
fn excluding_jkb_preserves_existing_ignore_rules() {
    let f = Fixture::new();
    let exclude = f.repo.join(".git/info/exclude");
    // Contents jkb cannot read as UTF-8 — the case that used to be treated as "empty".
    let original = b"# mine\n/secret-scratch/\n\xff\xfe not utf-8\n".to_vec();
    std::fs::write(&exclude, &original).unwrap();

    let uid = f.add_task("task in a repo with local ignores");
    f.work(&uid);

    let after = std::fs::read(&exclude).unwrap();
    assert!(
        after.starts_with(original.as_slice()),
        "the user's ignore rules must survive verbatim"
    );
    assert!(String::from_utf8_lossy(&after).contains("/.jkb/"));
}

/// The gate is per repo and configurable — the setting a landing depends on must be
/// inspectable without landing something.
#[test]
fn the_gate_is_remembered_and_editable() {
    let f = Fixture::new();
    f.jkb()
        .args(["task", "gate", "echo verified"])
        .assert()
        .success()
        .stdout(predicate::str::contains("echo verified"));
    f.jkb()
        .args(["task", "gate"])
        .assert()
        .success()
        .stdout(predicate::str::contains("echo verified"));
    f.jkb()
        .args(["task", "gate", "--clear"])
        .assert()
        .success()
        .stdout(predicate::str::contains("UNVERIFIED"));
}

// ---------------------------------------------------------------------------
// Staging branches and the review gate (design D38)
// ---------------------------------------------------------------------------

impl Fixture {
    /// `jkb staging ls --json`.
    fn staging(&self, extra: &[&str]) -> serde_json::Value {
        let mut args = vec!["staging", "ls", "--json"];
        args.extend_from_slice(extra);
        let out = self.jkb().args(&args).output().unwrap();
        assert!(out.status.success(), "staging ls: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// File a must-fix finding under `ns` and return its uid.
    fn add_finding(&self, ns: &str, text: &str) -> String {
        let out = self
            .jkb_in_t()
            .args([
                "--global",
                "task",
                "add",
                text,
                "!p1",
                &format!("+{ns}"),
                "--json",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "add finding: {out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["uid"].as_str().unwrap().to_owned()
    }

    /// A concern (`!p2`) under `ns`: a round holding one has findings and no must-fix.
    fn add_concern(&self, ns: &str, text: &str) {
        self.jkb_in_t()
            .args(["--global", "task", "add", text, "!p2", &format!("+{ns}")])
            .assert()
            .success();
    }
}

/// `staging ls` groups live sessions under the branch they land on, and derives each task's
/// state rather than storing it (design D38.1/D38.2).
#[test]
fn staging_ls_groups_tasks_under_the_branch_they_land_on() {
    let f = Fixture::new();
    let a = f.add_task("first staged task");
    let b = f.add_task("second staged task");
    let sa = f.work(&a);
    let onto = sa["onto"].as_str().unwrap().to_owned();
    // The second session joins the batch the first one opened — the swarm's integration
    // branch model, driven by hand (D36.3).
    let sb = f.work(&b);
    assert_eq!(sb["onto"].as_str().unwrap(), onto);

    commit_in(
        Path::new(sa["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );

    let rows = f.staging(&[]);
    assert_eq!(rows.as_array().unwrap().len(), 1, "one staging branch");
    let row = &rows[0];
    assert_eq!(row["branch"].as_str().unwrap(), onto);
    assert_eq!(row["merged"], false);
    let tasks = row["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    for t in tasks {
        assert_eq!(t["state"].as_str().unwrap(), "implementing");
        assert_eq!(t["open_must_fix"], 0);
        assert!(t["reviewed"].is_null());
    }
    // The one with a commit reports it; the other does not.
    let committed = tasks.iter().find(|t| t["uid"] == a.as_str()).unwrap();
    assert_eq!(committed["commits"], 1);
    assert_eq!(committed["title"].as_str().unwrap(), "first staged task");

    // A task whose `onto=` branch no longer exists is not a phantom staging branch.
    f.jkb()
        .args(["task", "abandon", &a, "--force", "--delete-branch"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "abandon", &b, "--force", "--delete-branch"])
        .assert()
        .success();
    git(&f.repo, &["branch", "-D", &onto]);
    assert!(f.staging(&[]).as_array().unwrap().is_empty());
}

/// A staging branch that shares no history with trunk is told to the daemon by the listing, which
/// is where git runs, so the Work floor files it under the repository's retired branches and never
/// draws it as a live lane; recut from trunk under the same name, the next listing makes it a lane
/// again.
#[test]
fn staging_ls_retires_a_branch_with_no_history_on_the_work_floor() {
    let f = Fixture::new();
    let a = f.add_task("work on a rewritten-away branch");
    let onto = f.work(&a)["onto"].as_str().unwrap().to_owned();
    let floor = |db: &Path| {
        let db = jkb_core::Db::open(db).unwrap();
        let ask = jkb_core::work_floor::FloorAsk::default();
        match db
            .read(move |c| jkb_core::work_floor::floor(c, &ask, &[], 0))
            .unwrap()
        {
            jkb_core::work_floor::FloorAnswer::Floor(f) => *f,
            jkb_core::work_floor::FloorAnswer::Unchanged { .. } => {
                unreachable!("asked with no seq")
            }
        }
    };
    let lanes = |f: &jkb_core::work_floor::Floor| -> (Vec<String>, Vec<String>) {
        (
            f.repos
                .iter()
                .flat_map(|r| r.lanes.iter().map(|l| l.branch.clone()))
                .collect(),
            f.repos
                .iter()
                .flat_map(|r| r.retired.iter().map(|l| l.branch.clone()))
                .collect(),
        )
    };
    f.staging(&[]);
    assert_eq!(lanes(&floor(&f.db)), (vec![onto.clone()], vec![]));

    // The branch's name now holds a commit of another root, as after trunk's history was rewritten.
    let tree = git(&f.repo, &["mktree"]);
    let alone = git(&f.repo, &["commit-tree", tree.trim(), "-m", "another root"]);
    git(&f.repo, &["branch", "-f", &onto, alone.trim()]);
    f.staging(&[]);
    let retired = floor(&f.db);
    assert_eq!(lanes(&retired), (vec![], vec![onto.clone()]));
    let open: Vec<&str> = retired.repos[0].retired[0]
        .open
        .iter()
        .map(|t| t.uid.as_str())
        .collect();
    assert_eq!(open, [a.as_str()]);

    git(&f.repo, &["branch", "-f", &onto, "main"]);
    f.staging(&[]);
    assert_eq!(lanes(&floor(&f.db)), (vec![onto], vec![]));
}

/// Recording a review tags the task and moves it into `needs_review` — the only author of
/// that transition (design D38.4/D38.6).
#[test]
fn recording_a_review_tags_the_task_and_moves_it_to_needs_review() {
    let f = Fixture::new();
    let uid = f.add_task("reviewed task");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );
    assert_eq!(f.status_of(&uid), "in_progress");

    // A review must have produced findings to be recordable: an empty namespace means the
    // findings never reached the KB, which the gate must not read as clean.
    f.add_finding("reviews/run-1", "something to fix");
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/run-1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("now needs_review"));

    assert_eq!(f.status_of(&uid), "needs_review");
    let t = &f.staging(&[])[0]["tasks"][0];
    assert_eq!(t["state"].as_str().unwrap(), "review");
    assert_eq!(t["review_nss"][0].as_str().unwrap(), "reviews/run-1");
    let first_sha = t["reviewed"].as_str().unwrap().to_owned();

    // Recording again replaces the SHA rather than accumulating a second one: a task with two
    // `reviewed=` values is a contradiction, and a reader collapsing the multi-map picks one.
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "b.txt",
        "b",
        "b",
    );
    f.add_finding("reviews/run-2", "a second-run finding");
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/run-2"])
        .assert()
        .success();
    let t = &f.staging(&[])[0]["tasks"][0];
    assert_ne!(t["reviewed"].as_str().unwrap(), first_sha);
    // Both runs are reported: the gate unions them, so a surface that showed only one could
    // open a clean namespace while the count came from the other.
    assert_eq!(t["review_nss"][0].as_str().unwrap(), "reviews/run-1");
    assert_eq!(t["review_nss"][1].as_str().unwrap(), "reviews/run-2");
    // Both runs still gate: re-recording must not retire the first run's open must-fix
    // findings, or fixing one finding and re-reviewing would silently un-block the rest.
    assert_eq!(t["open_must_fix"], 2);

    // A branch no task claims is a note, not an error — reviewing an arbitrary range is a
    // legitimate thing to do.
    f.add_finding("reviews/run-3", "a third finding");
    f.jkb()
        .args(["task", "review", "record", "--branch", "main"])
        .args(["--findings", "reviews/run-3"])
        .assert()
        .success()
        .stdout(predicate::str::contains("no task records branch=main"));
}

impl Daemon {
    /// Start `jkb serve` over `db` on an ephemeral port; the daemon and its `http://` address.
    fn start(db: &Path, token: &Path) -> (Self, String) {
        let mut cmd = jkb(Some(db));
        cmd.args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
            .arg(token);
        Self::spawn(cmd)
    }
}

/// A caller the strategy does not let land is refused BEFORE anything moves (D52.4).
///
/// The Land permission used to be asked first by `task.land` — the record, the last step — so a
/// caller who may not land got its branch grafted onto the target and its gate run, and was
/// refused only the record: landed in git, not in jkb. The task here is otherwise landable (a
/// clean review round, no gate), which is what makes the test bite: without it the review gate
/// refuses first, before the graft, under the old code as well, and the test would pass for the
/// wrong reason. The operator landing the same task afterwards is the proof that it was.
#[test]
fn a_caller_who_may_not_land_is_refused_before_the_target_moves() {
    let f = Fixture::new();
    let uid = f.add_task("work a coordinator may not land");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();
    let onto = s["onto"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );
    f.add_concern("reviews/clean", "a concern, not a must-fix");
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/clean"])
        .assert()
        .success();

    // A coordinator: unscoped, so it may take the repo's land lease, and under the default
    // `design-reviewed` strategy not one who lands — the operator alone does. A task-scoped grant
    // is the wrong caller for this test: it is refused the lease (`lease.take` writes state no one
    // task owns) before the graft under the old code too, so it would pass for the wrong reason.
    let out = f
        .jkb()
        .args(["role", "grant", "coordinator"])
        .args(["--agent", "coord-1", "--export"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let line = String::from_utf8(out.stdout).unwrap();
    let grant = line
        .trim()
        .strip_prefix("export JKB_AGENT_TOKEN=")
        .unwrap_or_else(|| panic!("{line}"))
        .to_owned();
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Daemon::start(&f.db, &token);

    let before = git(&f.repo, &["rev-parse", &onto]);
    let status = f.status_of(&uid);
    let mut as_coordinator = jkb(None);
    as_coordinator
        .current_dir(&f.repo)
        .env("HOME", f.home.path())
        .env("JKB_REMOTE", &url)
        .env("JKB_REMOTE_TOKEN_FILE", &token)
        .env("JKB_AGENT_TOKEN", &grant)
        .env_remove("JKB_DB")
        .args(["task", "land", &uid, "--no-gate"]);
    let out = as_coordinator.output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The target first: it is the harm. Before `task.land_check` this command was refused too, but
    // by `task.land`, after the graft had already moved the target.
    assert_eq!(
        git(&f.repo, &["rev-parse", &onto]),
        before,
        "a caller refused the landing must not have moved the target — {stderr}"
    );
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("`task.land_check` refused"), "{stderr}");
    assert_eq!(f.status_of(&uid), status, "nor recorded anything");

    // The same task, landed by the operator: the refusal above was the role, nothing else.
    f.jkb()
        .args(["task", "land", &uid, "--no-gate"])
        .assert()
        .success();
    assert_ne!(git(&f.repo, &["rev-parse", &onto]), before);
}

/// A coordinator the strategy DOES let land (autonomous, a clean round of the head, onto a staging
/// branch) is refused every switch that skips a check — and a landing that found no gate — before
/// anything moves, by the daemon's dispatch, which the switches reach in `task.land_check`. Here
/// nothing else refuses the landing, so a client that dropped a switch from the question would graft
/// and be refused only its record; the same landing with a stored gate is the proof.
#[test]
fn a_coordinator_who_may_land_is_refused_its_switches_before_the_target_moves() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "batch", "main"]);
    let uid = f.add_task("work a coordinator may land");
    let s = f.work_onto(&uid, "batch");
    let branch = s["branch"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );
    f.add_concern("reviews/clean", "a concern, not a must-fix");
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/clean"])
        .assert()
        .success();
    f.jkb()
        .args(["workflow", "set", &uid, "autonomous"])
        .assert()
        .success();
    let out = f
        .jkb()
        .args(["role", "grant", "coordinator"])
        .args(["--agent", "coord-1", "--export"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let line = String::from_utf8(out.stdout).unwrap();
    let grant = line
        .trim()
        .strip_prefix("export JKB_AGENT_TOKEN=")
        .unwrap_or_else(|| panic!("{line}"))
        .to_owned();
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Daemon::start(&f.db, &token);
    let land = |args: &[&str]| {
        let mut as_coordinator = jkb(None);
        as_coordinator
            .current_dir(&f.repo)
            .env("HOME", f.home.path())
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("JKB_AGENT_TOKEN", &grant)
            .env_remove("JKB_DB")
            .args(["task", "land", &uid])
            .args(args);
        as_coordinator.output().unwrap()
    };

    let before = git(&f.repo, &["rev-parse", "batch"]);
    let status = f.status_of(&uid);
    for (args, refusal) in [
        (
            &["--no-gate"][..],
            "`task.land_check` refused: --no-gate is the operator's alone",
        ),
        (
            &["--gate", "true"][..],
            "`task.land_check` refused: --gate is the operator's alone",
        ),
        (
            &[][..],
            "`task.land_check` refused: no gate was given, stored or detected",
        ),
    ] {
        let out = land(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            git(&f.repo, &["rev-parse", "batch"]),
            before,
            "{args:?}: a refused landing must not have moved the target — {stderr}"
        );
        assert!(!out.status.success(), "{args:?}: {stderr}");
        assert!(stderr.contains(refusal), "{args:?}: {stderr}");
    }
    assert_eq!(f.status_of(&uid), status, "nor recorded anything");

    // With a gate the operator stored, the same coordinator lands: the refusals were the switches.
    f.jkb().args(["task", "gate", "true"]).assert().success();
    let out = land(&[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_ne!(git(&f.repo, &["rev-parse", "batch"]), before);
}

/// The land gate: unreviewed refuses, an open must-fix refuses, cancelling it lets the
/// landing through, and `--no-review` records a visible waiver (design D38.5).
#[test]
fn landing_requires_a_review_with_no_open_must_fix_findings() {
    let f = Fixture::new();
    let uid = f.add_task("gated task");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();
    let onto = s["onto"].as_str().unwrap().to_owned();
    let worktree = s["worktree"].as_str().unwrap().to_owned();
    commit_in(Path::new(&worktree), "a.txt", "a", "a");

    // 1. No review recorded at all.
    let before = git(&f.repo, &["rev-parse", &onto]);
    f.jkb()
        .args(["task", "land", &uid, "--no-gate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no recorded review"));
    assert_eq!(
        git(&f.repo, &["rev-parse", &onto]),
        before,
        "a refusal must not have moved the target"
    );
    assert_eq!(f.status_of(&uid), "in_progress");

    // 2. Reviewed, but the review left a must-fix finding open.
    let finding = f.add_finding("reviews/gate", "a real must-fix problem");
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/gate"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "land", &uid, "--no-gate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("open must-fix finding"))
        .stderr(predicate::str::contains("a real must-fix problem"));
    assert_eq!(git(&f.repo, &["rev-parse", &onto]), before);

    // The row must carry the same count the gate enforces. A row saying only "reviewed"
    // about a task the gate is about to refuse is worse than no row: it reads as landable.
    let t = &f.staging(&[])[0]["tasks"][0];
    assert_eq!(t["open_must_fix"], 1);
    assert_eq!(t["state"].as_str().unwrap(), "review");

    // 3. Dismissing the finding is not enough (D52.6): the newest round found a must-fix, and
    //    fixing it is not a review of the fix.
    f.jkb()
        .args(["--global", "task", "set", &finding, "--status", "cancelled"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "land", &uid, "--no-gate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "newest review round (reviews/gate)",
        ));
    assert_eq!(git(&f.repo, &["rev-parse", &onto]), before);

    // 4. A fresh round with nothing must-fix lets it land. Concerns and nits never blocked.
    f.add_concern("reviews/gate-2", "a concern, not a must-fix");
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/gate-2"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "land", &uid, "--no-gate"])
        .assert()
        .success()
        .stdout(predicate::str::contains("is done"));
    assert_eq!(f.status_of(&uid), "done");
    assert_ne!(git(&f.repo, &["rev-parse", &onto]), before);
}

/// `--no-review` lands without a review but leaves a mark, so a bypass is visible.
#[test]
fn no_review_lands_but_records_a_waiver() {
    let f = Fixture::new();
    let uid = f.add_task("waived task");
    let s = f.work(&uid);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );

    f.jkb()
        .args([
            "task",
            "land",
            &uid,
            "--no-gate",
            "--no-review",
            "--keep-worktree",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("WAIVED"));

    let t = &f.staging(&["--all"])[0]["tasks"][0];
    assert!(
        t["review_waived"].as_str().is_some(),
        "the waiver is recorded on the task, not just printed"
    );
}

/// Commit `file` on a side line off `main` in `repo`, tag that commit `tag`, and return it — a tag
/// named like a work branch, pointing somewhere the branch never was.
fn tag_side_commit(repo: &Path, tag: &str, file: &str) -> String {
    git(repo, &["checkout", "-q", "-b", "side-line"]);
    commit_in(
        repo,
        file,
        "the tag's content",
        "a commit only the tag names",
    );
    git(repo, &["tag", tag]);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["rev-parse", &format!("refs/tags/{tag}")])
}

/// A tag named like the work branch does not stand in for it when a review is recorded. Asked by
/// bare name, `rev-parse` ranks `refs/tags/<b>` above `refs/heads/<b>`, so the review was recorded
/// against the tag's commit — a SHA the branch never had.
#[test]
fn a_review_is_recorded_against_the_branch_not_a_same_named_tag() {
    let f = Fixture::new();
    let uid = f.add_task("reviewed beside a tag");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );
    let tip = git(&f.repo, &["rev-parse", &format!("refs/heads/{branch}")]);
    let tagged = tag_side_commit(&f.repo, &branch, "tag.txt");
    assert_eq!(
        git(&f.repo, &["rev-parse", &branch]),
        tagged,
        "the premise: the bare name resolves to the tag"
    );

    f.add_concern("reviews/tagged", "a concern, not a must-fix");
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/tagged"])
        .assert()
        .success();
    let t = &f.staging(&[])[0]["tasks"][0];
    assert_eq!(t["uid"].as_str().unwrap(), uid);
    assert_eq!(t["reviewed"].as_str().unwrap(), tip);
}

/// A git that cannot read the branch's ref refuses the recording. It read as "no branch", and
/// the review was filed against no commit at all.
#[test]
fn a_review_is_refused_when_git_cannot_read_the_branch() {
    let f = Fixture::new();
    let uid = f.add_task("reviewed over a broken ref store");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );
    f.add_concern("reviews/unread", "a concern, not a must-fix");
    // A corrupt `packed-refs`: every ref read exits 128 (measured on git 2.51.1), while finding
    // the repository itself — `rev-parse --show-toplevel` — still works.
    git(&f.repo, &["pack-refs", "--all"]);
    let packed = f.repo.join(".git/packed-refs");
    let mut text = std::fs::read_to_string(&packed).unwrap();
    text.push_str("garbage line\n");
    std::fs::write(&packed, text).unwrap();

    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/unread"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("git did not answer"));
}

/// The land reads the branch it lands, not a same-named tag on another line: the head it is
/// authorized and waived for is the branch's. Asked by bare name it was the tag's commit, while
/// `checkout --detach` (which prefers a branch) grafted the branch — so the waiver, the land check
/// and `landed_head` named a commit that never landed. The graft's own reads are pinned by
/// `gitrepo`'s unit tests.
#[test]
fn a_land_lands_the_branch_not_a_same_named_tag() {
    let f = Fixture::new();
    let uid = f.add_task("landed beside a tag");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();
    let onto = s["onto"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "branch.txt",
        "the branch's content",
        "the branch's work",
    );
    let tip = git(&f.repo, &["rev-parse", &format!("refs/heads/{branch}")]);
    let tagged = tag_side_commit(&f.repo, &branch, "tag.txt");
    assert_eq!(
        git(&f.repo, &["rev-parse", &branch]),
        tagged,
        "the premise: the bare name resolves to the tag"
    );

    f.jkb()
        .args([
            "task",
            "land",
            &uid,
            "--no-gate",
            "--no-review",
            "--keep-worktree",
        ])
        .assert()
        .success();

    let t = &f.staging(&["--all"])[0]["tasks"][0];
    assert_eq!(t["review_waived"].as_str().unwrap(), tip);
    let landed = git(
        &f.repo,
        &["ls-tree", "--name-only", &format!("refs/heads/{onto}")],
    );
    assert!(landed.lines().any(|l| l == "branch.txt"), "{landed}");
    assert!(!landed.lines().any(|l| l == "tag.txt"), "{landed}");
}

/// `tag add` appends and `tag set` replaces. The distinction is load-bearing: `/task-swarm`
/// re-tags a group on every pass, and an appending `repo=` would leave the task claiming two
/// repositories at once — while a command named `add` must not silently delete a value.
#[test]
fn tag_add_appends_but_tag_set_replaces() {
    let f = Fixture::new();
    let uid = f.add_task("tagged task");

    // An open-ended facet legitimately holds several values.
    for v in ["ui", "cli"] {
        f.jkb()
            .args(["--global", "task", "tag", "add", &uid, &format!("area={v}")])
            .assert()
            .success();
    }
    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("area=ui"))
        .stdout(predicate::str::contains("area=cli"));

    // `set` collapses a facet to one value — what the remaining location facet needs.
    for v in ["proj-one", "proj-two"] {
        f.jkb()
            .args(["--global", "task", "tag", "set", &uid, &format!("repo={v}")])
            .assert()
            .success();
    }
    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("repo=proj-two"))
        .stdout(predicate::str::contains("repo=proj-one").not());
}

/// A cancelled task is `dropped`, never `landed`. Those are opposite outcomes, and an earlier
/// derivation inferred "landed" from "no session and not `open`/`in_progress`" — which quietly
/// reported every cancelled task as shipped.
#[test]
fn a_cancelled_task_reads_as_dropped_not_landed() {
    let f = Fixture::new();
    let uid = f.add_task("doomed task");
    f.work(&uid);
    f.jkb()
        .args(["--global", "task", "set", &uid, "--status", "cancelled"])
        .assert()
        .success();

    let rows = f.staging(&["--all"]);
    let t = &rows[0]["tasks"][0];
    assert_eq!(t["state"].as_str().unwrap(), "dropped");
}

/// The gate must fail CLOSED. A review recorded against a namespace that holds no findings is
/// a review whose findings never reached the KB — a quarantined `tasks.md`, a typo, a renamed
/// namespace — and reading that as "clean" is the one direction a safety check must not fail.
#[test]
fn a_review_with_no_findings_is_refused_not_read_as_clean() {
    let f = Fixture::new();
    let uid = f.add_task("gate-fails-closed task");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );

    // Recording is refused at the point it can still be fixed.
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/never-synced"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no findings found"));

    // And tags spelled like the old review record are ordinary content (D52.7): a synced file or
    // an agent that writes them has recorded no review, so the gate still refuses.
    f.jkb()
        .args(["--global", "task", "tag", "set", &uid, "reviewed=deadbeef"])
        .assert()
        .success();
    f.jkb()
        .args([
            "--global",
            "task",
            "tag",
            "set",
            &uid,
            "review=reviews/never-synced",
        ])
        .assert()
        .success();
    f.jkb()
        .args(["task", "land", &uid, "--no-gate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no recorded review"));
    assert_eq!(f.status_of(&uid), "in_progress");
}

/// A failed land must leave no waiver behind. `--no-review` records one only once the landing
/// has actually happened — otherwise a task carries a permanent "deliberately unreviewed" mark
/// for something that never occurred, and the UI reads it as landable while the CLI refuses.
#[test]
fn a_failed_land_records_no_waiver() {
    let f = Fixture::new();
    let uid = f.add_task("failing waived task");
    let s = f.work(&uid);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );

    // A red gate fails the land after the graft.
    f.jkb()
        .args(["task", "land", &uid, "--gate", "false", "--no-review"])
        .assert()
        .failure();

    let t = &f.staging(&[])[0]["tasks"][0];
    assert!(
        t["review_waived"].is_null(),
        "a land that failed must not leave a waiver: {t}"
    );
    assert!(t["reviewed"].is_null());
}

/// Abandoning must not free a claim this session does not hold **and that is still alive**.
/// The swarm's tasks now appear in the same views, so another implementer's live work is one
/// right-click away — but a claim left behind by one that crashed must not block the cleanup.
#[test]
fn abandon_refuses_a_claim_held_by_someone_else() {
    let f = Fixture::new();
    let uid = f.add_task("someone elses task");
    // A live owner that is not a session here — what a running swarm implementer looks like
    // from this process's point of view. This test's own pid is, definitionally, alive.
    let live = format!("swarm:{}", std::process::id());
    f.jkb()
        .args(["--global", "task", "claim", &uid, "--owner", &live])
        .assert()
        .success();
    f.jkb()
        .args([
            "--global",
            "task",
            "tag",
            "set",
            &uid,
            "branch=swarm-task/thing",
        ])
        .assert()
        .success();

    f.jkb()
        .args(["task", "abandon", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!("claimed by {live}")));
    assert_eq!(f.status_of(&uid), "in_progress");

    // --force is the deliberate override.
    f.jkb()
        .args(["task", "abandon", &uid, "--force"])
        .assert()
        .success();
    assert_eq!(f.status_of(&uid), "open");
}

/// ...but a claim whose owner is **gone** must not block the one command that cleans a
/// session up. Judging by owner-string identity refused every claim this process did not
/// hold, so the wreckage of a crashed implementer blocked the verb that exists to remove it,
/// and pointed the user at `jkb task release` for an owner that provably no longer exists.
#[test]
fn abandon_frees_a_dead_owners_claim() {
    let f = Fixture::new();
    let uid = f.add_task("a crashed implementers task");
    f.jkb()
        .args([
            "--global",
            "task",
            "claim",
            &uid,
            "--owner",
            // `host:` is this test's own machine (pinned in `jkb()`), which is what makes the pid
            // probeable at all: a crashed implementer on ANOTHER host is `Unknown`, and unknown
            // keeps its claim rather than losing it to a pid that happens to be free here.
            "host:4294967290",
        ])
        .assert()
        .success();
    f.jkb()
        .args(["--global", "task", "tag", "set", &uid, "branch=swarm/gone"])
        .assert()
        .success();

    f.jkb().args(["task", "abandon", &uid]).assert().success();
    assert_eq!(f.status_of(&uid), "open");
}

/// A `git` on `PATH` that runs `hook` (a shell fragment) once, the first time jkb asks git to remove a
/// worktree, then hands every call to the real git — the window between a verb's read of the task and
/// its record, opened deterministically. Returns the `PATH` to run `jkb` under, and the marker the hook
/// leaves once it has run.
fn git_shim_on_worktree_remove(f: &Fixture, hook: &str) -> (String, PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;
    // Found by walking `PATH` rather than by asking a shell, so the shim adds no spawn of its own.
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("git"))
        .find(|g| g.is_file())
        .expect("git on PATH")
        .display()
        .to_string();
    let bin = f.home.path().join("shim-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ran = f.home.path().join("shim-ran");
    let shim = bin.join("git");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" worktree remove \"*)\n    if [ ! -e '{ran}' ]; then\n      \
             : > '{ran}'\n      {hook}\n    fi ;;\nesac\nexec '{real}' \"$@\"\n",
            ran = ran.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (path, ran)
}

/// A task **nobody held** when `jkb task abandon` read it, claimed while abandon removed the session,
/// stays with its new holder: in progress, claimed, and still landing where it was going.
///
/// The reopen was guarded only when a claim had been read beforehand, so this case — a session whose
/// claim `doctor --fix` or `task release` had freed, picked up by the SCHEDULER during the git work —
/// was reopened under the new worker's claim and its land target cleared, and that worker's `task land`
/// then failed for want of one. The race is opened by a `git` shim that claims the task from inside
/// abandon's worktree removal.
#[test]
fn a_task_claimed_while_abandon_removes_its_session_is_left_to_its_new_holder() {
    let f = Fixture::new();
    let uid = f.add_task("claimed mid-abandon");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    let onto = s["onto"].as_str().unwrap().to_owned();
    let session_owner = claim_of(&f.db, &uid).expect("task work claims");
    f.jkb()
        .args([
            "--global",
            "task",
            "release",
            &uid,
            "--owner",
            &session_owner,
        ])
        .assert()
        .success();
    assert_eq!(claim_of(&f.db, &uid), None);

    let live = format!("swarm:{}", std::process::id());
    let jkb_bin = Path::new(env!("CARGO_BIN_EXE_jkb"));
    let hook = format!(
        "'{}' --db '{}' --global task claim '{uid}' --owner '{live}' >/dev/null 2>&1 || \
         : > '{}'",
        jkb_bin.display(),
        f.db.display(),
        f.home.path().join("shim-claim-failed").display(),
    );
    let (path, ran) = git_shim_on_worktree_remove(&f, &hook);

    let out = f
        .jkb()
        .env("PATH", &path)
        .args(["--json", "task", "abandon", &uid])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        ran.exists(),
        "the shim never saw a worktree removal: {out:?}"
    );
    assert!(
        !f.home.path().join("shim-claim-failed").exists(),
        "the mid-abandon claim did not take, so nothing was raced"
    );
    assert!(!wt.exists(), "the session itself is still disposed of");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["claim_released"], serde_json::json!(false), "{v}");

    assert_eq!(
        f.status_of(&uid),
        "in_progress",
        "not reopened under a live claim"
    );
    assert_eq!(claim_of(&f.db, &uid).as_deref(), Some(live.as_str()));
    let rows = f.staging(&["--all"]);
    assert_eq!(
        rows[0]["branch"],
        serde_json::json!(onto),
        "the land target is kept for the worker that holds the task: {rows}"
    );
}

/// A landing frees the claim **whoever holds it by the time it records**, and the task is done.
///
/// The gate runs for minutes, and the session's owner can lose the claim in that time — `land` removes
/// the worktree before it records, so the owner reads as gone and a `task reclaim` plus a SCHEDULER
/// pass hand the task to someone else. `settle_landing` once carried an owner-scoped clear to spare
/// that claim, and it was inert: the status write released it anyway. The decision is the lifecycle's,
/// in one place — a terminal status takes its claim with it — because the commits are already on the
/// target: a worker left holding a landed task could only redo landed work. The gate here moves the
/// claim, which opens the same window deterministically.
#[test]
fn a_landing_frees_a_claim_taken_while_it_ran() {
    let f = Fixture::new();
    let uid = f.add_task("reclaimed mid-land");
    let s = f.work(&uid);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );
    let session_owner = claim_of(&f.db, &uid).expect("task work claims");
    let live = format!("swarm:{}", std::process::id());
    let jkb_bin = Path::new(env!("CARGO_BIN_EXE_jkb"));
    let jkb_sh = format!("'{}' --db '{}' --global", jkb_bin.display(), f.db.display());
    let gate = format!(
        "{jkb_sh} task release '{uid}' --owner '{session_owner}' && \
         {jkb_sh} task claim '{uid}' --owner '{live}'"
    );

    f.jkb()
        .args(["task", "land", &uid, "--gate", &gate, "--no-review"])
        .assert()
        .success();
    assert_eq!(f.status_of(&uid), "done");
    assert_eq!(
        claim_of(&f.db, &uid),
        None,
        "a terminal task holds no claim, whoever took it during the gate"
    );
}

/// A start the record refuses leaves the repository exactly as it found it.
///
/// `task start` and `task work` once ran their whole git measurement — and two local `git config`
/// writes retaining a branch's reflog — inside the write transaction, so a refusal rolled back the
/// record and left the config entry behind, residue `jkb doctor` reported for a branch with no record.
/// The record is now one op whose transaction runs no git; what git is asked happens first, and reads.
/// Pinned by the refusal that comes from inside that transaction: the lifecycle's, for a finished task.
#[test]
fn a_start_refused_by_its_record_leaves_git_untouched() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "batch"]);
    git(&f.repo, &["checkout", "-q", "-b", "feat"]);
    let uid = f.add_task("already finished");
    f.jkb()
        .args(["--global", "task", "set", &uid, "--status", "done"])
        .assert()
        .success();
    let git_dir = f.repo.join(".git");
    let snapshot = || {
        (
            std::fs::read(git_dir.join("config")).unwrap(),
            std::fs::read(git_dir.join("info/exclude")).ok(),
            git(
                &f.repo,
                &["for-each-ref", "--format=%(refname) %(objectname)"],
            ),
            git(&f.repo, &["worktree", "list", "--porcelain"]),
        )
    };
    let before = snapshot();

    f.jkb()
        .args(["task", "start", &uid, "--onto", "batch"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "`start` is not something that can happen",
        ));

    assert_eq!(snapshot(), before, "a refused start wrote into git");
    assert_eq!(f.status_of(&uid), "done");
}

/// A finished task must not be **reopened** by either verb that could.
///
/// `land` removes the worktree and marks the task done, but the row stays in the In Flight
/// view — where one click on "Abandon this session" ran `task abandon`, which found no
/// session, skipped every removal step, and set the status straight back to `open`. Work
/// already on the staging branch was then on the ready frontier again, still tagged with its
/// branch and re-dispatchable to the swarm, with nothing saying so. Landing a *cancelled*
/// task is the mirror image: the graft succeeds and `settle_landing` marks
/// deliberately-dropped work `done`.
///
/// Note what is NOT refused: abandoning a terminal task still disposes of its session.
/// Refusing that outright was the first version of this guard, and it stranded the worktree
/// of every cancelled task — nothing else removes one — while the escape it suggested
/// (reopen, then abandon) performed exactly the reopening it existed to prevent.
#[test]
fn a_terminal_task_is_not_reopened_by_abandoning_or_landed_again() {
    let f = Fixture::new();
    let landed = f.add_task("already landed task");
    let s = f.work(&landed);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );
    f.jkb()
        .args(["task", "land", &landed, "--no-gate", "--no-review"])
        .assert()
        .success();
    assert_eq!(f.status_of(&landed), "done");

    f.jkb()
        .args(["task", "abandon", &landed])
        .assert()
        .success()
        .stdout(predicate::str::contains("it stays done"));
    assert_eq!(f.status_of(&landed), "done", "still done");

    // The In Flight row says the same thing, from the CLI's own verdict.
    let branches = f.staging(&["--all"]);
    let row = branches[0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["uid"] == serde_json::json!(landed))
        .unwrap()
        .clone();
    assert_eq!(row["state"], serde_json::json!("landed"));
    assert!(
        row["land_blocked"]
            .as_str()
            .unwrap()
            .contains("nothing left to land"),
        "the row must carry the CLI's refusal: {row}"
    );

    // And the cancelled half: a dropped task is not landable either.
    let dropped = f.add_task("cancelled task");
    let s = f.work(&dropped);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "b.txt",
        "b",
        "b",
    );
    f.jkb()
        .args(["--global", "task", "set", &dropped, "--status", "cancelled"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "land", &dropped, "--no-gate", "--no-review"])
        .assert()
        .failure()
        // From `land_blocker`'s terminal arm — the same sentence the In Flight row shows,
        // rather than a second one written beside it in `land_preflight`.
        .stderr(predicate::str::contains(
            "It was cancelled, so it will not be landing",
        ));
    assert_eq!(f.status_of(&dropped), "cancelled");
}

/// Abandoning takes the task off the staging branch it was going to land on.
///
/// Leaving `onto=` behind kept the abandoned task rendering as live `implementing` work —
/// indistinguishable from the session just destroyed — and, worse, kept `has_live_work` true
/// for its branch, so a spent batch stayed listed and stayed on offer as a land target long
/// after everything on it had merged (the failure D36.3 exists to prevent).
#[test]
fn abandoning_takes_the_task_off_its_staging_branch() {
    let f = Fixture::new();
    let uid = f.add_task("abandoned staged task");
    let s = f.work(&uid);
    let onto = s["onto"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "c.txt",
        "c",
        "c",
    );
    assert_eq!(f.staging(&[])[0]["branch"], serde_json::json!(onto));

    f.jkb().args(["task", "abandon", &uid]).assert().success();

    let rows = f.staging(&["--all"]);
    assert!(
        rows.as_array().unwrap().is_empty(),
        "an abandoned task is not on a staging branch any more: {rows}"
    );
}

/// Abandoning a **cancelled** task must dispose of its session — nothing else will.
///
/// Cancelling removes neither worktree, branch nor claim, and `land` refuses a terminal task,
/// so refusing here too left the checkout in place with no verb able to remove it. The task's
/// status is the one thing abandon must not touch.
#[test]
fn abandoning_a_cancelled_task_removes_its_session_and_leaves_it_cancelled() {
    let f = Fixture::new();
    let uid = f.add_task("cancelled but checked out");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&wt, "a.txt", "a", "a");
    f.jkb()
        .args(["--global", "task", "set", &uid, "--status", "cancelled"])
        .assert()
        .success();
    assert!(wt.exists(), "cancelling leaves the checkout behind");

    f.jkb()
        .args(["task", "abandon", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("it stays cancelled"));

    assert!(!wt.exists(), "the session is gone");
    assert_eq!(
        f.status_of(&uid),
        "cancelled",
        "and the task was NOT put back on the frontier"
    );
}

/// A landing that cannot dispose of its session must not have marked the task done first.
///
/// The status write and `claim::clear` used to run before `worktree_remove`, which git
/// refuses on a dirty tree — leaving the task `done` with its claim freed and its worktree
/// still there, a state `land` ("is done — there is nothing to land") and `abandon` both
/// then declined to touch. Writing during the gate is the ordinary case here: the session
/// holds a live agent.
#[test]
fn a_session_dirtied_during_the_gate_keeps_its_work_and_its_task() {
    let f = Fixture::new();
    let uid = f.add_task("dirtied during the gate");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&wt, "a.txt", "a", "a");

    // The gate writes into the session while it runs — exactly what an agent left working in
    // it would do. It still passes, so the landing itself succeeds.
    let gate = format!(
        "sh -c 'printf mid-gate > {}/scratch.txt'",
        wt.to_str().unwrap()
    );
    f.jkb()
        .args(["task", "land", &uid, "--gate", &gate, "--no-review"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "uncommitted changes written since",
        ));

    assert!(
        wt.join("scratch.txt").exists(),
        "the work written during the gate survives"
    );
    assert_ne!(
        f.status_of(&uid),
        "done",
        "and the task is not left done with a worktree nothing can remove"
    );
}

/// A review of a session that has not committed yet must still record (design D38.4).
///
/// `jkb task work` creates the branch at the sha it records as `base=`, so the branch's tip and
/// its base are the same commit. Probing that branch for containment *against itself* answers
/// `NothingToMerge`, which is not "covered" — so the task was skipped, no `reviewed=` was
/// written, and `jkb task land` refused the branch `/review-log` had just called landable,
/// leaving `--no-review` as the remedy at hand. Reviewing a dirty working tree is the documented
/// common case, and every other test here commits first, so nothing covered it.
#[test]
fn a_review_of_an_uncommitted_session_still_records() {
    let f = Fixture::new();
    let uid = f.add_task("reviewed before committing");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();

    // Deliberately NO commit: the session is exactly as `task work` left it.
    f.add_finding("reviews/early", "found while the tree was dirty");
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/early"])
        .assert()
        .success()
        .stdout(predicate::str::contains("now needs_review"));

    assert_eq!(
        f.status_of(&uid),
        "needs_review",
        "the task's own branch is covered by definition — it must not be skipped"
    );
    let t = &f.staging(&[])[0]["tasks"][0];
    assert!(
        t["reviewed"].as_str().is_some(),
        "reviewed= must be recorded, or `task land` refuses and --no-review becomes the habit"
    );
}

/// A land target cannot be **written** as a tag, and a stray one can still be removed.
///
/// Where a branch lands is a fact about the **branch** and lives in that branch's record, so a
/// facet named `onto` reaches no reader at all. Refusing rather than storing it inert is a UX
/// judgement, not a data-integrity one: a stray facet cannot close a task falsely, but a user who
/// typed it expecting effect deserves an answer instead of silence.
///
/// `rm` is the other half and is deliberately **not** refused. The refusal is about setting a value
/// nothing reads; removing one is always safe, and refusing it made the only command that could
/// remove such a tag decline on the grounds that it could not exist — while two routes still create
/// one, a synced `tasks.md` line carrying `#onto=` and the facet rename exercised below.
#[test]
fn a_land_target_cannot_be_written_as_a_tag() {
    let f = Fixture::new();
    let uid = f.add_task("hand-tagged task");

    for mode in ["add", "set"] {
        f.jkb()
            .args(["--global", "task", "tag", mode, &uid, "onto=batch"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("jkb task work"));
    }
    f.jkb_in_t()
        .args(["--global", "task", "add", "planted #onto=batch"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("jkb task work"));

    // A stray `onto=` that got in by another route comes back out. Planted through `tag rename`,
    // which is a real route with no guard on the destination name — the same shape as the sync
    // one, and reachable from this test without a mount.
    let stray = f.add_task("stray onto #batchref=batch");
    f.jkb()
        .args(["--global", "tag", "rename", "batchref", "onto"])
        .assert()
        .success();
    f.jkb()
        .args(["--global", "query", "tag:onto=batch"])
        .assert()
        .success()
        .stdout(predicate::str::contains(&stray));
    f.jkb()
        .args(["--global", "task", "tag", "rm", &stray, "onto=batch"])
        .assert()
        .success();
    f.jkb()
        .args(["--global", "query", "tag:onto=batch"])
        .assert()
        .success()
        .stdout(predicate::str::contains(&stray).not());
    // Nothing was created: the refusal is before the write, so there is no half-made task
    // carrying the value with the modifier merely dropped.
    f.jkb()
        .args(["--global", "query", "kind:task"])
        .assert()
        .success()
        .stdout(predicate::str::contains("planted").not());
}

/// `task start --repo <other> --onto <batch>` **records the land target**, and does not drop it.
///
/// A land target is a name, not a measurement: unlike the cut point there is nothing about it a
/// foreign checkout could honestly establish, so there is nothing to withhold. The write used to
/// be gated on having a repository *root* — which `--repo <other>` deliberately does not give —
/// so the flag was accepted, ignored, and never mentioned: the task simply never appeared in
/// `jkb staging ls` and `jkb task land` failed later saying it recorded no land target.
#[test]
fn a_start_in_another_repo_still_records_the_land_target() {
    let f = Fixture::new();
    let uid = f.add_task("cross-repo task on a batch");
    f.jkb()
        .args([
            "--global",
            "task",
            "start",
            &uid,
            "--repo",
            "otherproj",
            "--branch",
            "feat/x",
            "--onto",
            "batch-1",
        ])
        .assert()
        .success();

    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("onto batch-1"))
        .stdout(predicate::str::contains("on feat/x"));
}

/// A batch branch that exists only on the remote must be checked out, never re-cut from trunk.
///
/// `git branch <name> <trunk>` succeeds when no *local* ref of that name exists, so a bare
/// `refs/heads/` probe let a session point at an empty same-named branch carrying none of the
/// batch's work — `staging ls` then reported it as the batch and the eventual push was rejected as
/// non-fast-forward. The question "should I create this branch" has to count the remote.
#[test]
fn a_remote_only_batch_branch_is_checked_out_not_re_cut() {
    let f = Fixture::new();
    let origin = f.home.path().join("origin.git");
    git(&f.repo, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-q", "origin", "main"]);

    // A batch with work on it, published, then pruned locally.
    git(&f.repo, &["checkout", "-q", "-b", "batch/x"]);
    commit_in(&f.repo, "batch.txt", "batch work\n", "batch work");
    let batch_tip = git(&f.repo, &["rev-parse", "HEAD"]);
    git(&f.repo, &["push", "-q", "origin", "batch/x"]);
    git(&f.repo, &["checkout", "-q", "main"]);
    git(&f.repo, &["branch", "-D", "batch/x"]);

    let uid = f.add_task("joins the remote batch");
    let s = f.work_onto(&uid, "batch/x");
    assert_eq!(s["onto"].as_str().unwrap(), "batch/x");

    // The local branch now carries the batch's commit, not a fresh cut from trunk.
    assert_eq!(
        git(&f.repo, &["rev-parse", "batch/x"]),
        batch_tip,
        "the remote-only batch was re-cut from trunk, so the session would land on a branch \
         carrying none of the batch's work"
    );
    assert!(
        git(&f.repo, &["ls-tree", "-r", "--name-only", "batch/x"]).contains("batch.txt"),
        "the checked-out batch is missing its own work"
    );
}

/// Cutting a *new* batch must not adopt a same-named branch left on the remote.
///
/// The mirror of `a_remote_only_batch_branch_is_checked_out_not_re_cut`, and the reason the two
/// behaviours are separate functions rather than one remote-aware primitive. An explicit
/// `--onto <batch>` names a branch that already exists, so its remote copy is the thing meant.
/// The unnamed path is *creating* the first batch of a run at a known start point, and a stale
/// namesake on the remote — an earlier batch of a similarly-titled task, quite possibly already
/// merged — is not that branch. Adopting it would land the session onto merged work.
#[test]
fn a_fresh_batch_is_cut_from_trunk_not_adopted_from_a_stale_remote_namesake() {
    let f = Fixture::new();
    let origin = f.home.path().join("origin.git");
    git(&f.repo, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-q", "origin", "main"]);

    // A stale batch of the same name the next task will mint, published and gone locally.
    git(&f.repo, &["checkout", "-q", "-b", "stale-task"]);
    commit_in(&f.repo, "stale.txt", "old batch\n", "old batch work");
    git(&f.repo, &["push", "-q", "origin", "stale-task"]);
    git(&f.repo, &["checkout", "-q", "main"]);
    git(&f.repo, &["branch", "-D", "stale-task"]);
    let trunk = git(&f.repo, &["rev-parse", "main"]);

    let uid = f.add_task("stale task");
    let s = f.work(&uid);
    assert_eq!(
        s["onto"].as_str().unwrap(),
        "stale-task",
        "setup: the batch should be named after the task"
    );
    assert_eq!(
        git(&f.repo, &["rev-parse", "stale-task"]),
        trunk,
        "a fresh batch adopted a stale remote namesake, so the session lands onto old work"
    );
    assert!(
        !git(&f.repo, &["ls-tree", "-r", "--name-only", "stale-task"]).contains("stale.txt"),
        "the fresh batch carries the stale remote batch's commits"
    );
}

/// A land target that exists only on the remote must be materialised, not merely counted as live.
///
/// A bare branch name under `refs/remotes` is not a valid start point, so deciding the batch is
/// live and handing the name on gave `git branch <session> <batch>` something it could not
/// resolve — aborting `task work` after the claim had been taken. The mirror is `land`, which
/// refused a target it would itself have checked out a moment later.
#[test]
fn a_remote_only_land_target_is_materialised_for_both_work_and_land() {
    let f = Fixture::new();
    let origin = f.home.path().join("origin.git");
    git(&f.repo, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-q", "origin", "main"]);

    // Session A opens a batch, publishes it; the local ref is then pruned while A stays open.
    let a = f.add_task("task a");
    let sa = f.work_onto(&a, "batch");
    commit_in(
        Path::new(sa["worktree"].as_str().unwrap()),
        "a.txt",
        "a\n",
        "a",
    );
    git(&f.repo, &["push", "-q", "origin", "batch"]);
    git(&f.repo, &["branch", "-D", "batch"]);
    assert!(
        git(&f.repo, &["branch", "--format=%(refname:short)"])
            .lines()
            .all(|b| b != "batch"),
        "setup: the local batch ref must be gone"
    );

    // A second task joins the batch through the implicit path — no --onto.
    let c = f.add_task("task c");
    f.jkb().args(["task", "work", &c]).assert().success();
    assert_eq!(
        git(&f.repo, &["rev-parse", "batch"]),
        git(&f.repo, &["rev-parse", "origin/batch"]),
        "the batch was not materialised from its remote copy"
    );

    // And the mirror: A can still land onto it. The local ref is deleted **again** first, or the
    // land half asserts nothing — `task work c` above materialised it, so the preflight's probe
    // was already true either way and reverting that probe left this test green.
    git(&f.repo, &["branch", "-D", "batch"]);
    assert!(
        git(&f.repo, &["branch", "--format=%(refname:short)"])
            .lines()
            .all(|b| b != "batch"),
        "setup: the land half must start with no local ref"
    );
    f.jkb()
        .args(["task", "land", &a, "--gate", "true", "--no-review"])
        .assert()
        .success();
}

/// `staging ls` must count a remote-only batch, because `task work` and `task land` both do.
///
/// It is the one read behind the branch picker and In Flight (D38.2), so a local-only existence
/// check made a live batch vanish from both while the two write commands went on acting on it —
/// the surfaces disagreeing, which is the single thing that read exists to prevent.
///
/// Admitting the row was only half of it, and the half this test used to assert. The counts were
/// still taken with the bare branch name, which a remote-only branch does not resolve to, so
/// `rev-list` exited non-zero and the failure read as **zero commits**: the row said "0 commit(s)
/// vs trunk" and told the task it had nothing to land, while the command landed it. A row that is
/// present but wrong is worse than one that is missing, so the contents are asserted too.
#[test]
fn staging_ls_counts_a_batch_that_exists_only_on_the_remote() {
    let f = Fixture::new();
    let origin = f.home.path().join("origin.git");
    git(&f.repo, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-q", "origin", "main"]);

    // A batch with a task's worth of work already landed on it, so its own commit count is not
    // trivially zero and a failure to measure it is visible.
    git(&f.repo, &["branch", "batch", "main"]);
    git(&f.repo, &["checkout", "-q", "batch"]);
    commit_in(&f.repo, "landed.txt", "landed\n", "an earlier task landed");
    git(&f.repo, &["checkout", "-q", "main"]);

    let uid = f.add_task("on a pruned batch");
    let s = f.work_onto(&uid, "batch");
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a\n",
        "a",
    );
    git(&f.repo, &["push", "-q", "origin", "batch"]);
    git(&f.repo, &["branch", "-D", "batch"]);

    let rows = f.staging(&[]);
    assert!(
        !rows.as_array().unwrap().is_empty(),
        "a batch whose local ref was pruned vanished from the one read the picker and In Flight \
         both use, while work and land still act on it: {rows}"
    );
    assert_eq!(rows[0]["branch"], serde_json::json!("batch"));
    assert_eq!(
        rows[0]["ahead"], 1,
        "the batch's commits were counted with a name git cannot resolve, so the failure read \
         as zero: {rows}"
    );
    let task = &rows[0]["tasks"][0];
    assert_eq!(
        task["commits"], 1,
        "the task's own commits were counted the same wrong way: {rows}"
    );
    // And therefore the row does not refuse a landing the command performs.
    assert!(
        !task["land_blocked"]
            .as_str()
            .unwrap_or_default()
            .contains("no commits"),
        "the row said the task has nothing to land while its branch is a commit ahead: {rows}"
    );
    f.jkb()
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .success();
}

/// A repo whose trunk cannot be discovered must still open a session when `--onto` names a branch
/// that already exists — computing a start point that is not needed made the escape hatch the
/// error message recommends fail too.
#[test]
fn an_explicit_onto_works_in_a_repo_with_no_discoverable_trunk() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "-m", "main", "dev"]); // not a DEFAULT_TRUNK, and no remote
    git(&f.repo, &["branch", "feature-x"]);

    let uid = f.add_task("trunkless task");
    let s = f.work_onto(&uid, "feature-x");
    assert_eq!(s["onto"].as_str().unwrap(), "feature-x");
}

/// A review of a staging branch must not credit a task whose work is not in it.
///
/// `onto=` says a task *intends* to land on a branch, not that it has. Crediting on intent stamps
/// `reviewed=` on work the review never saw and then lets `jkb task land` graft it — the one
/// direction this gate must not fail. `work_is_in` exists for exactly that, and its own doc says
/// so, yet making it return "covered" for everything killed no test at all: the containment half
/// of the gate was unverified.
#[test]
fn a_review_of_a_staging_branch_skips_work_it_does_not_contain() {
    let f = Fixture::new();
    let uid = f.add_task("still building");
    let s = f.work_onto(&uid, "stg");
    // Commits on the task's own branch, never landed onto the staging branch.
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "wip.txt",
        "not landed\n",
        "wip",
    );
    f.add_finding("reviews/stg-1", "a finding");

    f.jkb()
        .args(["task", "review", "record", "--branch", "stg"])
        .args(["--findings", "reviews/stg-1"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "has not grafted their work onto it yet",
        ))
        .stdout(predicate::str::contains(&uid));

    // Not credited, and therefore still refused by the land gate.
    assert_eq!(
        f.status_of(&uid),
        "in_progress",
        "a task whose work is not in the reviewed branch was credited as reviewed"
    );
    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("reviewed=").not());
}

/// And the reader acts on it: a review of the branch the group's work has reached credits it.
///
/// This is the consequence that went unchecked. With the tip recorded as the cut point,
/// `is_merged` answers `NothingToMerge`, `review record` puts every task of every group in the
/// unlanded bucket and writes no `reviewed=`, and the land gate then refuses all of them —
/// strictly worse than having recorded no cut point at all.
#[test]
fn a_review_credits_a_group_whose_branch_was_tagged_after_its_work() {
    let f = Fixture::new();
    let (uid, _) = a_group_branch_tagged_after_its_work(&f);

    // Merge queue. The group's commits reach the integration branch — and the queue **says so**
    // (`scripts/merge-queue.sh` runs exactly this verb), which is what makes the landing a
    // recorded event rather than something a reader has to infer from the commit graph.
    git(&f.repo, &["checkout", "-q", "integration"]);
    git(&f.repo, &["merge", "-q", "--ff-only", "swarm-task/group"]);
    git(&f.repo, &["checkout", "-q", "main"]);
    f.jkb()
        .args([
            "task",
            "landed",
            "swarm-task/group",
            "--onto",
            "integration",
        ])
        .assert()
        .success();

    f.add_finding("reviews/swarm", "something to fix");
    // Asserted on the **consequence**, not on the uid appearing in stdout. The first version
    // checked `stdout contains uid`, and `review::record` prints the uid in the *skipped* bucket
    // too — so the assertion was satisfied by the exact failure it was written to catch, and the
    // bug shipped green. It must be absent from the skipped bucket and carry `reviewed=`.
    f.jkb()
        .args(["task", "review", "record", "--branch", "integration"])
        .args(["--findings", "reviews/swarm"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not tagged").not());
    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("reviewed="));
    // `landed` closes it — the queue's own gate is what D38 says the swarm's review is — so the
    // review credits a task that is already `done` rather than moving it to `needs_review`.
    // What is asserted is the crediting: the task is named, and `reviewed=` is written.
    assert_eq!(f.status_of(&uid), "done");
}

/// Deleting a branch takes its cut point with it.
///
/// `abandon --delete-branch` frees the branch *name* while leaving the task live, so the next
/// `jkb task work` cuts a **new** branch under it. The old record still resolved and still
/// differed from the new tip, so `is_merged` skipped its freshly-cut guard and `close-merged`
/// marked the task done with nothing written on it.
#[test]
fn deleting_a_branch_with_its_session_takes_its_cut_point_too() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "batch", "main"]);
    let uid = f.add_task("re-worked task");
    let branch = f.work_onto(&uid, "batch")["branch"]
        .as_str()
        .unwrap()
        .to_owned();
    f.jkb()
        .args(["task", "abandon", &uid, "--force", "--delete-branch"])
        .assert()
        .success();
    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("cut from").not());

    // Everything moves on while the task is idle, so the branch re-cut below starts somewhere the
    // stale record does not name — which is what makes the freshly-cut guard miss it. Trunk, so
    // the re-cut branch is contained in trunk and `close-merged` would act.
    commit_in(&f.repo, "trunk.txt", "moved\n", "trunk moves on");
    git(&f.repo, &["branch", "-f", "batch", "main"]);

    f.jkb()
        .args(["task", "work", &uid, "--onto", "batch"])
        .assert()
        .success();
    assert_eq!(
        git(&f.repo, &["rev-parse", &branch]),
        git(&f.repo, &["rev-parse", "main"]),
        "setup: the branch must be re-cut somewhere its predecessor's cut point does not name"
    );

    f.jkb().args(["task", "close-merged"]).assert().success();
    assert_eq!(
        f.status_of(&uid),
        "in_progress",
        "an empty re-cut branch closed as merged, on the cut point of the branch it replaced"
    );
}

/// The land command and the In Flight row must answer "does this branch exist" the same way.
///
/// A branch living only on `origin/` is the ordinary state after a local ref is pruned. The row
/// counted it and the command's preflight did not, so the one shared blocker printed two opposite
/// explanations of the same task: the row said it is being built elsewhere, while the command said
/// its worktree was abandoned and told the owner to open a new session — which cuts a second
/// branch and detaches the task from its group.
#[test]
fn a_remote_only_work_branch_is_explained_the_same_way_by_the_row_and_the_command() {
    let f = Fixture::new();
    let origin = f.home.path().join("origin.git");
    git(&f.repo, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-q", "origin", "main"]);

    // A swarm-shaped task: a group branch and a land target, no `.jkb/work` session. Its branch
    // is published and its local ref pruned.
    git(&f.repo, &["branch", "integration", "main"]);
    git(&f.repo, &["checkout", "-q", "-b", "grp", "integration"]);
    commit_in(&f.repo, "g.txt", "g\n", "group work");
    git(&f.repo, &["checkout", "-q", "main"]);
    git(&f.repo, &["push", "-q", "origin", "grp"]);
    git(&f.repo, &["branch", "-D", "grp"]);

    let uid = f.add_task("a group being built elsewhere");
    f.jkb()
        .args(["--global", "task", "tag", "set", &uid, "repo=proj"])
        .assert()
        .success();
    // The branch and its land target, through the one writer that records both — which is what
    // `/task-swarm` runs once its implementer has a branch.
    f.jkb()
        .args([
            "task",
            "start",
            &uid,
            "--branch",
            "grp",
            "--onto",
            "integration",
        ])
        .assert()
        .success();

    let rows = f.staging(&[]);
    let row = rows[0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["uid"] == serde_json::json!(uid))
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        row["commits"], 1,
        "the row measured a remote-only branch with a name git cannot resolve, and read the \
         failure as zero commits: {rows}"
    );
    let blocked = row["land_blocked"].as_str().unwrap_or_default();
    assert!(
        blocked.contains("being built elsewhere"),
        "the row treated a published branch as an abandoned checkout: {rows}"
    );

    f.jkb()
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("being built elsewhere"));
}

/// A branch deleted by hand and re-cut by `task work` does not inherit its predecessor's cut point.
///
/// A cut point is keyed by branch *name*, and a name outlives the branch that held it. `jkb task
/// abandon` without `--delete-branch` prints "branch … kept — delete it with `git branch -D …`",
/// so this is a route jkb's own advice sends people down: the record survives the deletion, the
/// next `task work` re-cuts the name somewhere else, the stale value still resolves and still
/// differs from the new tip, and the freshly-cut guard is skipped for a branch with nothing on it.
///
/// Nothing in git distinguishes the two branches, so the only reliable signal is the moment of
/// creation — which `worktree_add` has and used to discard. `base::forget` covers the deletions
/// jkb performs; this covers the creations, and between them every branch jkb makes or destroys.
#[test]
fn a_hand_deleted_branch_recut_by_task_work_does_not_inherit_its_cut_point() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "batch", "main"]);
    let uid = f.add_task("re-cut by hand");
    let s = f.work_onto(&uid, "batch");
    let branch = s["branch"].as_str().unwrap().to_owned();

    // Abandon WITHOUT --delete-branch, then follow the advice the command itself prints.
    f.jkb()
        .args(["task", "abandon", &uid, "--force"])
        .assert()
        .success();
    git(&f.repo, &["branch", "-D", &branch]);

    // Everything moves on, so the stale record names a commit the re-cut branch is past.
    commit_in(&f.repo, "trunk.txt", "moved\n", "trunk moves on");
    git(&f.repo, &["branch", "-f", "batch", "main"]);

    f.jkb()
        .args(["task", "work", &uid, "--onto", "batch"])
        .assert()
        .success();
    assert_eq!(
        git(&f.repo, &["rev-parse", &branch]),
        git(&f.repo, &["rev-parse", "main"]),
        "setup: the branch must be re-cut past its predecessor's cut point"
    );

    f.jkb().args(["task", "close-merged"]).assert().success();
    assert_eq!(
        f.status_of(&uid),
        "in_progress",
        "an empty re-cut branch closed as merged, inheriting the cut point of the branch that had \
         its name before"
    );
}

/// A parent branch this repository does not have is **refused**, loudly, and nothing is stored.
///
/// The earlier behaviour was to accept it and quietly reinterpret — first as a trunk-only
/// merge-base, which for a branch cut from a *staging* branch sits behind its real origin and so
/// closes an untouched task the moment staging lands, and then as "no parent named". Refusing
/// beats both: a typo is a typo. Storing the name as a land target also drops the task out of
/// `jkb staging ls` — the one read behind the picker and In Flight — and makes `task land` fail
/// later claiming the branch "no longer exists", which is not what happened.
///
/// (`jkb task work --onto` still accepts a name that does not exist, because it *creates* it.
/// This verb only records, so there is nothing here that can make the name true.)
#[test]
fn an_unresolvable_parent_branch_is_refused_rather_than_quietly_reinterpreted() {
    let f = Fixture::new();
    // A staging branch ahead of trunk, and a branch cut from it carrying nothing of its own —
    // the shape where a trunk-only fallback used to be actively harmful.
    git(&f.repo, &["checkout", "-q", "-b", "stage"]);
    commit_in(&f.repo, "s.txt", "staging\n", "staging work");
    git(&f.repo, &["checkout", "-q", "-b", "feature"]);
    git(&f.repo, &["checkout", "-q", "main"]);

    let uid = f.add_task("mistyped parent");
    f.jkb()
        .args(["task", "start", &uid, "--branch", "feature"])
        .args(["--onto", "stgae"]) // the typo
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not a branch in proj"));

    // Nothing was stored: not the bad land target, and not a cut point measured against some
    // fallback the caller never named.
    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("onto=").not())
        .stdout(predicate::str::contains("cut from").not());
}

/// A dangling `origin/HEAD` must not take the whole staging listing down with it.
///
/// The remote's default branch gets renamed, or `origin/main` gets pruned, and `origin/HEAD` is
/// left pointing at a ref that is not there. `gitrepo::trunk` took its own symref answer on trust
/// while the fallback arm verified, which was survivable while `ahead_count` quietly answered zero
/// — and stopped being survivable the moment it started refusing an operand it cannot resolve.
/// `jkb staging ls` is the ONE read behind the branch picker and In Flight (D38.2), so an error
/// there is both surfaces going dark.
#[test]
fn a_dangling_origin_head_does_not_break_the_staging_listing() {
    let f = Fixture::new();
    let origin = f.home.path().join("origin.git");
    git(&f.repo, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-q", "origin", "main"]);
    git(
        &f.repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );

    let uid = f.add_task("on a batch");
    let s = f.work(&uid);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a\n",
        "a",
    );

    // The remote's default branch goes away; the symref stays and now points at nothing.
    git(&f.repo, &["update-ref", "-d", "refs/remotes/origin/main"]);

    let rows = f.staging(&[]);
    assert!(
        !rows.as_array().unwrap().is_empty(),
        "a dangling origin/HEAD emptied the one read the picker and In Flight both use: {rows}"
    );
    let task = &rows[0]["tasks"][0];
    assert_eq!(
        task["commits"], 1,
        "the session's own commits are measurable whatever trunk is doing: {rows}"
    );
}

/// A branch cut from trunk can say so, and gets a usable cut point for it.
///
/// `--onto` names both the branch this one was cut from and the branch it lands on, and those come
/// apart at trunk: trunk is a fine measurement reference and an unacceptable land target (D34.3).
/// Refusing the flag outright left a branch genuinely cut from trunk, with commits already on it,
/// able to record only `base == tip` — permanently `NothingToMerge` — with a hand-computed
/// merge-base as the only escape.
#[test]
fn a_branch_cut_from_trunk_can_say_so_without_recording_trunk_as_a_land_target() {
    let f = Fixture::new();
    git(&f.repo, &["checkout", "-q", "-b", "feature"]);
    commit_in(&f.repo, "w.txt", "work\n", "work done before registering");
    git(&f.repo, &["checkout", "-q", "main"]);

    let uid = f.add_task("worked before registering");
    f.jkb()
        .args([
            "task", "start", &uid, "--branch", "feature", "--onto", "main",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("not recorded as a land target"));

    let show = f
        .jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success();
    // Trunk is not recorded as a land target — the whole point of the flag. A task that
    // recorded trunk would read as landing on it, and `staging ls` would offer trunk as a batch.
    show.stdout(predicate::str::contains("on feature"))
        .stdout(predicate::str::contains("onto ").not());

    // And nothing closes it: jkb did not perform this landing and no pull request proves one,
    // so the task is held and says why. That is the whole trade this change makes — a missed
    // close costs one command, and it can never bury work still in flight.
    git(&f.repo, &["merge", "-q", "--ff-only", "feature"]);
    f.jkb().args(["task", "close-merged"]).assert().success();
    assert_eq!(
        f.status_of(&uid),
        "in_progress",
        "a task closed on an inference nobody made"
    );
}

/// The row and the command must pick the *same* recorded branch to talk about.
///
/// They were given the same existence predicate and still disagreed, because they chose which
/// branch to ask about differently: the row preferred one that resolves, the command took whichever
/// `tag::applications` returned first — which is the lexicographically smallest. A task carrying a
/// stale `a-gone` beside a live `z-live` therefore got two opposite explanations from the one
/// shared blocker, and `land`'s advice for the branch it picked cuts a second branch and detaches
/// the task from its batch.
#[test]
fn the_row_and_the_command_talk_about_the_same_branch() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "integration", "main"]);
    git(&f.repo, &["checkout", "-q", "-b", "z-live", "integration"]);
    commit_in(&f.repo, "z.txt", "z\n", "live work");
    git(&f.repo, &["checkout", "-q", "main"]);

    let uid = f.add_task("two recorded branches");
    // The live branch and its land target, through the one writer that records both.
    f.jkb()
        .args([
            "task",
            "start",
            &uid,
            "--branch",
            "z-live",
            "--onto",
            "integration",
        ])
        .assert()
        .success();
    // …then a stale branch that sorts first, which must not be preferred over it.
    f.jkb()
        .args(["--global", "task", "tag", "add", &uid, "branch=a-gone"])
        .assert()
        .success();

    let rows = f.staging(&[]);
    let row = rows[0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["uid"] == serde_json::json!(uid))
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        row["branch"],
        serde_json::json!("z-live"),
        "the row picked a branch that does not exist over one that does: {rows}"
    );
    let blocked = row["land_blocked"].as_str().unwrap_or_default().to_owned();

    let out = f
        .jkb()
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&blocked),
        "the row and the command explained the same task differently.\n  row: {blocked}\n  cmd: {stderr}"
    );
}

/// A landing the queue recorded while the task was **held** still closes it once the hold lifts.
///
/// The merge queue grafts a whole branch locally, so there is no pull request to ask about — the
/// recorded landing is the only evidence that exists. A group task with an open subtask is
/// rightly not closed at that moment (D34.4), and the previous shape of this recorded the graft
/// as a `note`: a row `transition::landing` does not match and nothing else reads, indistinguishable
/// from the one `jkb task start --onto` writes. So the subtask finished, nothing re-ran the verb,
/// and `close-merged` asked GitHub for a pull request that never existed. Held for ever.
///
/// Asserted end to end and through the CLI, because the defect was that two halves each looked
/// right on their own: the row was written, and the reader could not see it.
#[test]
fn a_landing_recorded_while_a_task_was_held_closes_it_once_the_hold_lifts() {
    let f = Fixture::new();
    let parent = f.add_task("parent task");
    let s = f.work(&parent);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    let onto = s["onto"].as_str().unwrap().to_owned();
    let branch = s["branch"].as_str().unwrap().to_owned();
    commit_in(&worktree, "p.txt", "parent work\n", "parent work");
    let out = f
        .jkb()
        .args([
            "--global",
            "task",
            "add",
            "child task",
            "--under",
            &parent,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "task add --under: {out:?}");
    let child = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();

    // The queue grafts the branch and reports it. The parent is held for its open subtask.
    git(&f.repo, &["merge", "-q", "--ff-only", &branch]);
    f.jkb()
        .args(["task", "landed", &branch, "--onto", &onto])
        .assert()
        .success()
        .stderr(predicate::str::contains("open subtasks"));
    assert_eq!(f.status_of(&parent), "in_progress", "it closed while held");

    // The hold lifts.
    f.jkb()
        .args(["--global", "task", "set", &child, "--status", "done"])
        .assert()
        .success();

    // `close-merged` now has to find the landing jkb recorded. There is no pull request — the
    // graft was local — so if it asks `gh` instead, the task is held for ever.
    f.jkb().args(["task", "close-merged"]).assert().success();
    assert_eq!(
        f.status_of(&parent),
        "done",
        "the recorded landing was not readable as evidence, so the task stayed held"
    );
}

/// A task closed by the landing jkb recorded is reported **without** a pull request number, even when
/// one is recorded in its history: that number was never asked about, so crediting it would report a
/// close the pull request had no part in — "reported from what actually happened, never from what
/// was intended" (`settle_landing`).
#[test]
fn a_close_by_a_recorded_landing_reports_no_pull_request() {
    let f = Fixture::new();
    let parent = f.add_task("parent task");
    let s = f.work(&parent);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    let onto = s["onto"].as_str().unwrap().to_owned();
    let branch = s["branch"].as_str().unwrap().to_owned();
    commit_in(&worktree, "p.txt", "parent work\n", "parent work");
    let out = f
        .jkb()
        .args([
            "--global",
            "task",
            "add",
            "child task",
            "--under",
            &parent,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "task add --under: {out:?}");
    let child = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    // The queue grafts the branch while the parent is held for its open subtask.
    git(&f.repo, &["merge", "-q", "--ff-only", &branch]);
    f.jkb()
        .args(["task", "landed", &branch, "--onto", &onto])
        .assert()
        .success();
    // A pull request number arrives in the history — one that had no part in the graft.
    f.jkb()
        .args(["task", "pr", &parent, "31"])
        .assert()
        .success();
    f.jkb()
        .args(["--global", "task", "set", &child, "--status", "done"])
        .assert()
        .success();

    let out = f
        .jkb()
        .args(["--json", "task", "close-merged"])
        .output()
        .unwrap();
    assert!(out.status.success(), "close-merged: {out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let closed = v["closed"].as_array().unwrap();
    assert_eq!(closed.len(), 1, "{v}");
    assert_eq!(closed[0]["uid"], parent.as_str(), "{v}");
    assert!(
        closed[0]["pr"].is_null(),
        "credited a pull request it never read: {v}"
    );
    assert_eq!(f.status_of(&parent), "done");
}

/// A landing is spent once the task is put back to work — and **still closes it when it is not**.
///
/// Both directions, because either alone passes with the rule broken the other way: refusing
/// every close makes the first assertion pass, and closing everything makes the second.
///
/// `close-merged` runs unattended from the `post-merge` hook over every task at once, so this is
/// not a command anybody chose to run: you reopen a landed task, work on it, `git pull`, and it
/// is silently `done` again with a live session on it. Reproduced exactly this way.
#[test]
fn a_landing_stops_counting_once_the_task_is_put_back_to_work() {
    let f = Fixture::new();

    // Both tasks are `in_progress` with a recorded landing when `close-merged` runs, so the only
    // thing that can separate them is whether the landing still speaks for the work. Neither is
    // already in the state its assertion wants — an earlier version of this asserted `done` on a
    // task `jkb task landed` had *already* closed, which no breakage of the rule could disturb.
    let reopened = f.add_task("reopened after landing");
    let s = f.work(&reopened);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    // No `git merge` anywhere here: `jkb task landed` is the merge queue reporting a graft it
    // performed and gated itself, and verifies nothing of its own — the recorded event is the
    // subject, and grafting both branches for real would only make them diverge.
    commit_in(&worktree, "a.txt", "work\n", "work");
    f.jkb()
        .args([
            "task",
            "landed",
            s["branch"].as_str().unwrap(),
            "--onto",
            s["onto"].as_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(f.status_of(&reopened), "done");
    // The work was wrong and has to go ahead again.
    f.jkb()
        .args([
            "--global",
            "task",
            "set",
            &reopened,
            "--status",
            "in_progress",
        ])
        .assert()
        .success();

    // The other one was *held* at landing time by an open subtask, so it is `in_progress` with a
    // landing nothing has superseded — the case `close-merged` has to close.
    let held = f.add_task("held by a subtask");
    let s = f.work(&held);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&worktree, "b.txt", "work\n", "work");
    let out = f
        .jkb()
        .args([
            "--global", "task", "add", "child", "--under", &held, "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "task add --under: {out:?}");
    let child = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    f.jkb()
        .args([
            "task",
            "landed",
            s["branch"].as_str().unwrap(),
            "--onto",
            s["onto"].as_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(f.status_of(&held), "in_progress", "it closed while held");
    f.jkb()
        .args(["--global", "task", "set", &child, "--status", "done"])
        .assert()
        .success();

    // One `git pull`, firing the hook over both.
    f.jkb().args(["task", "close-merged"]).assert().success();

    assert_eq!(
        f.status_of(&reopened),
        "in_progress",
        "a landing recorded before the reopen closed the task again, over work in flight"
    );
    assert_eq!(
        f.status_of(&held),
        "done",
        "the staleness rule swallowed a landing nothing had superseded"
    );
}

/// Abandoning the session that produced a landing spends it — the case that broke the first
/// version of this rule, which asked for a move out of a *terminal* status. `abandon` is
/// `in_progress -> open`: neither side terminal, so a landing held by an open subtask survived
/// the abandon that destroyed its session and the task auto-closed over live work.
#[test]
fn abandoning_a_session_spends_the_landing_it_recorded() {
    let f = Fixture::new();
    let t = f.add_task("parent");
    let s = f.work(&t);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&worktree, "a.txt", "w\n", "w");
    let out = f
        .jkb()
        .args(["--global", "task", "add", "child", "--under", &t, "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "task add --under: {out:?}");
    let child = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    f.jkb()
        .args([
            "task",
            "landed",
            s["branch"].as_str().unwrap(),
            "--onto",
            s["onto"].as_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(f.status_of(&t), "in_progress", "held by the subtask");

    // The approach was wrong: drop the session entirely, then pick the task up again.
    f.jkb().args(["task", "abandon", &t]).assert().success();
    f.jkb()
        .args(["--global", "task", "set", &child, "--status", "done"])
        .assert()
        .success();
    f.work(&t);

    f.jkb().args(["task", "close-merged"]).assert().success();
    assert_eq!(
        f.status_of(&t),
        "in_progress",
        "a landing from an abandoned session closed the task over live work"
    );
}

/// `jkb undo` of a close puts the task back to work, and the next `close-merged` must not undo
/// the undo. `undo` restores `items.status` from the changelog and `task_transitions` is not
/// changelogged, so unless `undo` records what it did the staleness rule cannot see it — and the
/// task is re-closed on the next `git pull`, in a loop `undo` itself cannot break.
#[test]
fn undoing_a_close_is_not_reversed_by_the_next_close_merged() {
    let f = Fixture::new();
    let t = f.add_task("some task");
    let s = f.work(&t);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&worktree, "a.txt", "w\n", "w");
    f.jkb()
        .args([
            "task",
            "landed",
            s["branch"].as_str().unwrap(),
            "--onto",
            s["onto"].as_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(f.status_of(&t), "done");

    f.jkb().args(["--global", "undo"]).assert().success();
    assert_eq!(f.status_of(&t), "in_progress", "undo did not restore it");

    f.jkb().args(["task", "close-merged"]).assert().success();
    assert_eq!(
        f.status_of(&t),
        "in_progress",
        "close-merged reversed the undo, which is a loop undo cannot break"
    );
}

/// A task **retargeted** to another batch is not credited by a review of the one it landed on
/// before — the case that makes both of arm (c)'s conditions load-bearing.
///
/// Its sibling above drives `land_target == the reviewed branch`, which the ladder answers one
/// arm earlier, so deleting `target.is_none()` left the whole suite green: the guard read as
/// redundant, which is exactly how a later cleanup deletes it. Here the land target points at a
/// *different* branch, so arm (c) is reached and its `target.is_none()` is the only thing
/// standing between a review of `batch-a` and a task whose work has moved to `batch-b`.
#[test]
fn a_task_retargeted_to_another_batch_is_not_credited_by_the_old_one() {
    let f = Fixture::new();
    let t = f.add_task("retargeted");
    let s = f.work(&t);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    let first = s["onto"].as_str().unwrap().to_owned();
    commit_in(&worktree, "a.txt", "w\n", "w");
    f.jkb()
        .args([
            "task",
            "landed",
            s["branch"].as_str().unwrap(),
            "--onto",
            &first,
        ])
        .assert()
        .success();

    // Reopened, then aimed somewhere else entirely — not abandoned, so it still aims *somewhere*.
    f.jkb()
        .args(["--global", "task", "set", &t, "--status", "in_progress"])
        .assert()
        .success();
    git(&f.repo, &["branch", "batch-b"]);
    f.jkb()
        .args(["task", "work", &t, "--onto", "batch-b"])
        .assert()
        .success();

    f.add_finding("reviews/run-1", "something to fix");
    let out = f
        .jkb()
        .args([
            "task",
            "review",
            "record",
            "--branch",
            &first,
            "--findings",
            "reviews/run-1",
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        !text.contains("recorded review"),
        "a review of {first} credited a task whose work has moved to batch-b: {text}"
    );
    assert_eq!(
        f.status_of(&t),
        "in_progress",
        "it was moved to needs_review by a review of a branch it no longer aims at"
    );
}

/// A review still credits work jkb grafted onto the branch, even after the session was abandoned.
///
/// `credited_by` asks the **historical** question — did jkb graft this onto this branch as the
/// task's **latest** landing (an earlier landing, re-landed elsewhere since, is not seen) —
/// because a graft does not un-happen: the reviewer read what is in the branch whatever the task
/// did afterwards. Asking the present-tense question instead made such a task `Credit::Unrelated`,
/// which this loop drops, so `review record` stamped nothing for it and said nothing about it,
/// and `jkb task land` refused it much later for want of a review nobody knew was missing.
#[test]
fn a_review_credits_work_grafted_before_the_session_was_abandoned() {
    let f = Fixture::new();
    let t = f.add_task("grafted then abandoned");
    let s = f.work(&t);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    let onto = s["onto"].as_str().unwrap().to_owned();
    commit_in(&worktree, "a.txt", "w\n", "w");
    f.jkb()
        .args([
            "task",
            "landed",
            s["branch"].as_str().unwrap(),
            "--onto",
            &onto,
        ])
        .assert()
        .success();
    // The session is dropped afterwards — which retires the land target and, under the
    // present-tense reading, the landing too.
    f.jkb()
        .args(["--global", "task", "set", &t, "--status", "in_progress"])
        .assert()
        .success();
    f.jkb().args(["task", "abandon", &t]).assert().success();

    f.add_finding("reviews/run-1", "something to fix");
    f.jkb()
        .args([
            "task",
            "review",
            "record",
            "--branch",
            &onto,
            "--findings",
            "reviews/run-1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(&t).and(predicate::str::contains("recorded review")));
}

/// A task reopened for a must-fix is **not** credited by a review of the branch it landed on
/// before — its fix is in a session that branch has never seen.
///
/// The two halves are one rule, and asking them in the wrong order opens the worst hole here:
/// crediting it records that a review read work it never read, and moves the task to
/// `needs_review` under whoever is working in its session. So the present-tense
/// question credits, the land target reports, and only a task aiming nowhere falls through to the
/// historical question.
#[test]
fn a_task_reopened_after_landing_is_not_credited_by_a_review_of_that_branch() {
    let f = Fixture::new();
    let t = f.add_task("landed then reopened");
    let s = f.work(&t);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    let onto = s["onto"].as_str().unwrap().to_owned();
    commit_in(&worktree, "a.txt", "w\n", "w");
    f.jkb()
        .args([
            "task",
            "landed",
            s["branch"].as_str().unwrap(),
            "--onto",
            &onto,
        ])
        .assert()
        .success();
    // A must-fix comes back: the task is reopened and the fix goes into its own session, which
    // `onto` has never seen. The session was never abandoned, so it still aims here.
    f.jkb()
        .args(["--global", "task", "set", &t, "--status", "in_progress"])
        .assert()
        .success();

    f.add_finding("reviews/run-1", "something to fix");
    let out = f
        .jkb()
        .args([
            "task",
            "review",
            "record",
            "--branch",
            &onto,
            "--findings",
            "reviews/run-1",
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        text.contains("has not grafted their work onto it yet"),
        "a reopened task was not reported as still owing work: {text}"
    );
    assert!(
        !text.contains("recorded review"),
        "a reopened task was credited for work this branch has never seen: {text}"
    );
    assert_eq!(
        f.status_of(&t),
        "in_progress",
        "it was moved to needs_review under a live session"
    );
}

/// A superseded landing is **context, not a verdict**: it is reported, and the run still goes on
/// to ask the other evidence.
///
/// Both halves matter and each was got wrong in turn. Reporting nothing sent `close-merged` off
/// to ask GitHub about a pull request a locally-grafted branch never had, and printed that as the
/// reason. Reporting it as *the* answer — returning early — then left a task whose work was redone
/// and merged as a pull request permanently unclosable, promising it would close when the new work
/// landed, after the new work had landed.
#[test]
fn a_spent_landing_is_context_and_does_not_stop_the_other_evidence() {
    let f = Fixture::new();
    let t = f.add_task("some task");
    let s = f.work(&t);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    commit_in(&worktree, "a.txt", "w\n", "w");
    f.jkb()
        .args([
            "task",
            "landed",
            s["branch"].as_str().unwrap(),
            "--onto",
            s["onto"].as_str().unwrap(),
        ])
        .assert()
        .success();
    f.jkb()
        .args(["--global", "task", "set", &t, "--status", "in_progress"])
        .assert()
        .success();

    let out = f
        .jkb()
        .args(["task", "close-merged", "--dry-run"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // The **shape**, not a word: `with_context` renders `"{why}; {note}"`, so the superseded note
    // arriving after a semicolon proves it was appended to some *other* reason — which is exactly
    // what an early return cannot produce, in any environment.
    //
    // The first version asserted the reason contained "pull request", and that passed only because
    // `gh` is absent on this machine: the NotFound message happens to contain the phrase. CI runs
    // `ubuntu-latest`, where `gh` is preinstalled and a repo with no GitHub remote makes it exit
    // non-zero, so the reason becomes "`gh pr` failed: …" — no such phrase, red on a green change.
    let note = "; its earlier landing onto";
    assert!(
        text.contains(note),
        "the superseded landing did not colour another reason, so the run stopped at it: {text}"
    );
}

/// One task `close-merged` cannot decide must not stop it deciding the rest.
///
/// The run is **total**: every task in the repo gets a verdict, and a task whose branch value is
/// hostile, whose pull request is unknown, or whose `gh` is missing is *held with a reason*
/// rather than aborting the loop. This ran from a `post-merge` hook over every task at once, and
/// a single malformed row silently stopped the whole repo from closing.
///
/// The refusal at the *store* is asserted first, because that is where a hostile value is
/// actually stopped; the loop's totality is the backstop for rows that predate it.
#[test]
fn one_task_close_merged_cannot_decide_does_not_stop_the_rest() {
    let f = Fixture::new();
    // Refused at the store, so it cannot be planted through the CLI at all.
    f.jkb_in_t()
        .args(["--global", "task", "add", "hostile #branch=--upload-pack=x"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used as a branch"));

    git(&f.repo, &["checkout", "-q", "-b", "done-work"]);
    commit_in(&f.repo, "d.txt", "d\n", "real work");
    git(&f.repo, &["checkout", "-q", "main"]);
    let good = f.add_task("healthy task");
    f.jkb()
        .args([
            "task",
            "start",
            &good,
            "--branch",
            "done-work",
            "--onto",
            "main",
        ])
        .assert()
        .success();

    // A row carrying such a value from before the check existed — planted the only way left,
    // straight through the tag repo.
    let bad = f.add_task("legacy hostile row");
    let db = f.db.to_str().unwrap().to_owned();
    let legacy = jkb_core::Db::open(&db).unwrap();
    let bad_id = legacy
        .read({
            let uid = bad.clone();
            move |conn| jkb_core::item::id_for_uid(conn, &uid)
        })
        .unwrap()
        .unwrap();
    legacy
        .write_txn("t", move |conn, meta| {
            jkb_core::tag::apply(conn, meta, bad_id, "repo", "proj")?;
            jkb_core::tag::apply(conn, meta, bad_id, "branch", "--upload-pack=x")
        })
        .unwrap();
    drop(legacy);

    let out = f
        .jkb()
        .args(["task", "close-merged", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "the run aborted on the row it could not decide"
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let seen: Vec<&str> = v["closed"]
        .as_array()
        .unwrap()
        .iter()
        .chain(v["held"].as_array().unwrap())
        .filter_map(|t| t["uid"].as_str())
        .collect();
    assert!(
        seen.contains(&good.as_str()),
        "the healthy task got no verdict"
    );
    assert!(
        seen.contains(&bad.as_str()),
        "the undecidable task got no verdict"
    );
    // ...and every held task says why, so "in flight" is never indistinguishable from
    // "we could not tell".
    for t in v["held"].as_array().unwrap() {
        assert!(
            t["reason"].as_str().is_some_and(|r| !r.is_empty()),
            "a task was held with no reason given"
        );
    }
}

/// A land target is recorded under the name every reader looks it up by.
///
/// The `--onto` guard asked `branch_ref` — "does this revision resolve" — and `origin/<batch>`
/// resolves perfectly well, so it was accepted and stored verbatim. `jkb staging ls` keys batches
/// by the bare short names `branch_refs` returns, so the task silently dropped out of the one read
/// behind both the branch picker and In Flight: exactly the outcome the guard was added to
/// prevent. `jkb task land` then reached `adopt_remote("origin/<batch>")` and cut a junk local
/// branch by that literal name.
#[test]
fn a_land_target_is_recorded_under_the_name_the_listing_keys_on() {
    let f = Fixture::new();
    let remote = f.home.path().join("origin.git");
    git(&f.repo, &["init", "--bare", "-q", remote.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-q", "-u", "origin", "main"]);
    // A batch that lives only on the remote — the ordinary state after a local ref is pruned, and
    // the case that makes `origin/<batch>` the natural thing for a user to type.
    git(&f.repo, &["branch", "integration", "main"]);
    git(&f.repo, &["push", "-q", "origin", "integration"]);
    git(&f.repo, &["branch", "-D", "integration"]);
    git(
        &f.repo,
        &["checkout", "-q", "-b", "feat", "origin/integration"],
    );
    commit_in(&f.repo, "f.txt", "work\n", "feature work");
    git(&f.repo, &["checkout", "-q", "main"]);

    let uid = f.add_task("a batch named with its remote prefix");
    f.jkb()
        .args(["task", "start", &uid, "--branch", "feat"])
        .args(["--onto", "origin/integration"])
        .assert()
        .success();

    // Stored as the map key, not the caller's spelling.
    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("onto integration"))
        .stdout(predicate::str::contains("lands on origin/integration").not());

    // And therefore visible in the one listing behind the picker and In Flight.
    let rows = f.staging(&[]);
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["branch"] == serde_json::json!("integration"))
        .cloned()
        .unwrap_or_default();
    assert!(
        row["tasks"]
            .as_array()
            .is_some_and(|ts| ts.iter().any(|t| t["uid"] == serde_json::json!(uid))),
        "the task was dropped from `staging ls` by the spelling of its land target: {rows}"
    );
}

/// A tag is not a branch, whatever `rev-parse` says about it.
///
/// It resolves, so the old guard admitted it, and the task then vanished from `staging ls` with
/// nothing created and nothing reported — the failure mode with no symptom at all.
#[test]
fn a_revision_that_is_not_a_branch_is_refused_as_a_land_target() {
    let f = Fixture::new();
    git(&f.repo, &["tag", "v1.0", "main"]);
    git(&f.repo, &["checkout", "-q", "-b", "feat"]);
    commit_in(&f.repo, "f.txt", "work\n", "feature work");
    git(&f.repo, &["checkout", "-q", "main"]);

    let uid = f.add_task("aimed at a tag");
    f.jkb()
        .args(["task", "start", &uid, "--branch", "feat", "--onto", "v1.0"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not a branch"));
    // Nothing was recorded, so nothing has to be un-done.
    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("lands on").not());
}

/// `jkb task abandon` acts on the branch the row it was clicked from names.
///
/// It was the third, unconverted implementation of "which recorded branch holds this task's
/// work": it took the session's branch or else the *first* `branch=` value, and
/// `tag::applications` orders by value. A task carrying a stale `a-gone` beside a live `z-live`
/// therefore had `--delete-branch` destroy `a-gone` and forget its cut point, while `staging ls`
/// and `jkb task land` — which share `repo::work_branch` — both said the row was about `z-live`.
#[test]
fn abandon_acts_on_the_same_branch_the_row_and_the_land_command_name() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "integration", "main"]);
    git(&f.repo, &["checkout", "-q", "-b", "z-live", "integration"]);
    commit_in(&f.repo, "z.txt", "z\n", "live work");
    git(&f.repo, &["checkout", "-q", "main"]);

    let uid = f.add_task("two recorded branches, one gone");
    f.jkb()
        .args(["task", "start", &uid, "--branch", "z-live"])
        .args(["--onto", "integration"])
        .assert()
        .success();
    f.jkb()
        .args(["--global", "task", "tag", "add", &uid, "branch=a-gone"])
        .assert()
        .success();

    let out = f
        .jkb()
        .args([
            "task",
            "abandon",
            &uid,
            "--force",
            "--delete-branch",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "abandon: {out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v["branch"],
        serde_json::json!("z-live"),
        "abandon reported a branch the user was never shown: {v}"
    );
    assert_eq!(
        v["branch_deleted"],
        serde_json::json!(true),
        "abandon deleted nothing, having picked a branch that was already gone: {v}"
    );
    assert!(
        git(&f.repo, &["branch", "--list", "z-live"]).is_empty(),
        "the branch the row named is still there"
    );
}

/// Trunk named by its remote-tracking spelling is still trunk.
///
/// The trunk comparison used to be made against the caller's own spelling, checked against both
/// trunk's short name and its full ref — two hand-guessed spellings of one branch. It is now made
/// against the canonical branch name, after resolution, so there is one comparison against one
/// name and `--onto origin/main` cannot be recorded as a land target by arriving in a third form.
#[test]
fn trunk_named_through_its_remote_copy_is_still_dropped_as_a_land_target() {
    let f = Fixture::new();
    let remote = f.home.path().join("origin.git");
    git(&f.repo, &["init", "--bare", "-q", remote.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&f.repo, &["push", "-q", "-u", "origin", "main"]);
    git(&f.repo, &["checkout", "-q", "-b", "feature"]);
    commit_in(&f.repo, "w.txt", "work\n", "work");
    git(&f.repo, &["checkout", "-q", "main"]);

    let uid = f.add_task("cut from trunk, named through origin");
    f.jkb()
        .args(["task", "start", &uid, "--branch", "feature"])
        .args(["--onto", "origin/main"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not recorded as a land target"));
    f.jkb()
        .args(["--global", "task", "show", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains("lands on").not());
}

/// A branch tagged **after** its work is committed — the shape `/task-swarm` cannot avoid, since
/// it can only name a group's branch once an implementer has produced one.
///
/// Drives the real sequence: claim (`onto=`, before any branch exists), implement, tag. Returns
/// the task and the commit the branch was genuinely cut from.
///
/// The two tests below assert the write and the read **separately**, because a `#[test]` stops at
/// its first failing assertion and it was exactly the reading side that went unchecked: the
/// regression this covers was confirmed at the time by running the tagging command and reading
/// back the value it had been asked to write.
fn a_group_branch_tagged_after_its_work(f: &Fixture) -> (String, String) {
    const OWNER: &str = "swarm:integration";
    let uid = f.add_task("swarm group task");

    // Claim. The swarm claims under its run owner and records which repo the work is in, before
    // any branch exists — where it *lands* is a fact about a branch, so it is recorded a step
    // later by the same command that names the branch. Run as the swarm runs them, so the tagging
    // step below is exercised against a task this same owner already holds.
    git(&f.repo, &["branch", "integration", "main"]);
    f.jkb()
        .args(["task", "claim", &uid, "--owner", OWNER])
        .assert()
        .success();
    f.jkb()
        .args(["--global", "task", "tag", "set", &uid, "repo=proj"])
        .assert()
        .success();
    let cut = git(&f.repo, &["rev-parse", "integration"]);

    // Implement. A group branch off the integration branch, with work already on it.
    git(
        &f.repo,
        &["checkout", "-q", "-b", "swarm-task/group", "integration"],
    );
    commit_in(&f.repo, "impl.txt", "work\n", "implement the group");
    git(&f.repo, &["checkout", "-q", "main"]);
    assert_ne!(
        git(&f.repo, &["rev-parse", "swarm-task/group"]),
        cut,
        "setup: the branch must already carry work by the time it is tagged"
    );

    // Tag. Exactly the command `/task-swarm` runs: it names the branch and the branch that one was
    // cut from, and supplies no commit id.
    f.jkb()
        .args(["task", "start", &uid, "--branch", "swarm-task/group"])
        .args(["--onto", "integration", "--owner", OWNER])
        .assert()
        .success();
    (uid, cut)
}

/// A land target whose checkout has uncommitted changes refuses the landing, and does not lose
/// them.
///
/// Landing fast-forwards that checkout after a green gate, so uncommitted work sitting in it would
/// be carried onto the landed commit, or refuse the fast-forward only after the whole gate had
/// run, by a landing that had nothing to do with it. The sibling test covers a dirty *session*;
/// the target is the checkout the advance actually reaches.
///
/// There is one rule — `staging::target_dirty_reason` — and this exercises it through the
/// command; the test below exercises it through the row. `cmd_task_land` used to carry a second,
/// independently worded copy on the far side of the land lock, and because both wordings shared
/// the phrase this test asserted on, disabling *either* left it green: two implementations of one
/// rule and neither of them covered. The lock is now taken before the checks instead, which is
/// what actually closes the window the second copy was excusing its existence with.
///
/// So the assertion is on wording only that one function produces.
#[test]
fn a_dirty_land_target_refuses_the_landing_and_keeps_its_changes() {
    let f = Fixture::new();
    let a = f.add_task("first");
    let b = f.add_task("second");
    let sa = f.work(&a);
    let sb = f.work(&b);
    commit_in(
        Path::new(sa["worktree"].as_str().unwrap()),
        "a.txt",
        "a\n",
        "a",
    );
    commit_in(
        Path::new(sb["worktree"].as_str().unwrap()),
        "b.txt",
        "b\n",
        "b",
    );

    // Landing the first task materialises the batch's own checkout under `.jkb/base`.
    f.jkb()
        .args(["task", "land", &a, "--gate", "true", "--no-review"])
        .assert()
        .success();
    let base = f.repo.join(".jkb").join("base");
    assert!(
        base.is_dir(),
        "setup: the land target's checkout should exist"
    );

    // Someone leaves uncommitted work in it.
    let stray = base.join("precious.txt");
    std::fs::write(&stray, "not committed anywhere\n").unwrap();

    f.jkb()
        .args(["task", "land", &b, "--gate", "true", "--no-review"])
        .assert()
        .failure()
        // The phrase belongs to `staging::target_dirty_reason` and to nothing else, so this
        // fails if that rule stops firing rather than being caught by a second copy of it.
        .stderr(predicate::str::contains("the checkout a land onto"))
        .stderr(predicate::str::contains("uncommitted changes"));

    assert_eq!(
        std::fs::read_to_string(&stray).unwrap(),
        "not committed anywhere\n",
        "the refused landing destroyed uncommitted work in the target's checkout"
    );
    assert_eq!(
        f.status_of(&b),
        "in_progress",
        "a refused landing must leave the task where it was"
    );
}

/// And the listing says so too — the same rule, reached the other way.
///
/// `staging ls` renders `land_blocker`, which asks `staging::target_dirty_reason`. The row and the
/// command share that one function precisely so they cannot disagree, and this is the half that
/// pins the row: without it the row went on promising a landing the command refuses, which is the
/// divergence the single read exists to prevent (D38.2).
#[test]
fn the_listing_reports_a_dirty_land_target_as_a_blocker() {
    let f = Fixture::new();
    let a = f.add_task("first");
    let b = f.add_task("second");
    let sa = f.work(&a);
    let sb = f.work(&b);
    commit_in(
        Path::new(sa["worktree"].as_str().unwrap()),
        "a.txt",
        "a\n",
        "a",
    );
    commit_in(
        Path::new(sb["worktree"].as_str().unwrap()),
        "b.txt",
        "b\n",
        "b",
    );
    f.jkb()
        .args(["task", "land", &a, "--gate", "true", "--no-review"])
        .assert()
        .success();

    let base = f.repo.join(".jkb").join("base");
    std::fs::write(base.join("precious.txt"), "not committed\n").unwrap();

    let rows = f.staging(&[]);
    let blocked_for_b = rows[0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["uid"] == serde_json::json!(b))
        .and_then(|t| t["land_blocked"].as_str())
        .unwrap_or_default()
        .to_owned();
    assert!(
        blocked_for_b.contains("uncommitted changes"),
        "the row promised a landing the command refuses: {rows}"
    );
}

/// `--keep-worktree` must leave the session on what actually landed. `graft` rebases a
/// detached HEAD, so the branch ref stays on its pre-rebase commits unless it is moved.
///
/// The target has to have *moved* since the session branch was cut, or the rebase is a no-op
/// fast-forward and the branch is already on the landed commit for the wrong reason — so an
/// earlier session lands first.
#[test]
fn keeping_the_worktree_moves_its_branch_to_what_landed() {
    let f = Fixture::new();
    let first = f.add_task("earlier task");
    let uid = f.add_task("kept session task");
    let s1 = f.work(&first);
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    let branch = s["branch"].as_str().unwrap().to_owned();
    let onto = s["onto"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(s1["worktree"].as_str().unwrap()),
        "f.txt",
        "f\n",
        "f",
    );
    commit_in(&wt, "k.txt", "k\n", "k");

    // Move the target out from under the kept session, so its land is a real rebase.
    f.jkb()
        .args(["task", "land", &first, "--no-gate", "--no-review"])
        .assert()
        .success();
    let before = git(&f.repo, &["rev-parse", &branch]);

    f.jkb()
        .args([
            "task",
            "land",
            &uid,
            "--no-gate",
            "--keep-worktree",
            "--no-review",
        ])
        .assert()
        .success();

    assert!(wt.exists(), "the worktree was kept");
    assert_ne!(
        git(&f.repo, &["rev-parse", &branch]),
        before,
        "the rebase produced a new commit, so the branch must have moved to it"
    );
    assert_eq!(
        git(
            &f.repo,
            &["rev-list", "--count", &format!("{onto}..{branch}")]
        ),
        "0",
        "the kept session must sit on what landed, not on its pre-rebase commits"
    );
    // …and the landing is in the task's history, describing the branch it landed from. Nothing
    // is keyed by that name any more, so a branch later deleted or reused cannot make the entry
    // describe somebody else's work — which is what the `landed_head` column existed to guard
    // against when the record was keyed `(repo, branch)`.
    let out = f
        .jkb()
        .args(["task", "why", &uid, "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let last = v["history"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["event"].as_str(), Some("land"));
    assert_eq!(last["branch"].as_str(), Some(branch.as_str()));
    assert_eq!(last["onto"].as_str(), Some(onto.as_str()));
}

/// A branch name is user input and reaches `git` as a positional operand, so one beginning with
/// `-` becomes an option.
///
/// `jkb task work <uid> --onto=-D` ran `git branch -D <trunk>` and **deleted the repository's
/// trunk branch**. `clap` blocks the separated form `--onto -D` but passes `--onto=-D` through,
/// which is the ordinary way to give an option a hyphenated value — so the CLI parser is not the
/// guard, and cannot be.
///
/// Every flag that accepts a ref is probed, because the point is that the check lives below all of
/// them rather than at each one.
#[test]
fn a_branch_name_cannot_smuggle_a_git_option() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "victim"]);
    git(&f.repo, &["checkout", "-q", "-b", "feature"]);
    let uid = f.add_task("injection probe");

    let hostile = [
        vec!["task", "work", uid.as_str(), "--onto=-D"],
        vec!["task", "start", uid.as_str(), "--branch=-D"],
        vec!["--global", "task", "base", "--forget", "-D"],
        vec!["task", "close-merged", "--trunk=-D"],
    ];
    for args in hostile {
        f.jkb().args(&args).assert().failure();
    }

    // Both branches survive every attempt.
    let after = git(&f.repo, &["branch", "--format=%(refname:short)"]);
    assert!(after.contains("main"), "trunk was deleted: {after}");
    assert!(after.contains("victim"), "a branch was deleted: {after}");
}

// ---------------------------------------------------------------------------
// The lifecycle machine at the CLI edge (design D48)
// ---------------------------------------------------------------------------

/// A finished task has no `start` transition, so `jkb task work` refuses it — and refuses it
/// with the machine's own sentence rather than a second one written beside it.
///
/// The rule was stated twice before: once here and once in the table. Two copies of a rule read
/// as protection while diverging from the one that actually decides, which is how one click came
/// to reopen a task that had already merged.
///
/// And it refuses **before any git side effect**: no `.git/info/exclude` entry, no branch, no
/// session directory. A refusal the verb already had in hand and raised only after the git work
/// left all three behind for a task that was never going to be worked.
#[test]
fn a_finished_task_cannot_be_worked() {
    let f = Fixture::new();
    let uid = f.add_task("already finished");
    f.jkb()
        .args(["--global", "task", "set", &uid, "--status", "done"])
        .assert()
        .success();
    let exclude = f.repo.join(".git/info/exclude");
    let exclude_before = std::fs::read(&exclude).ok();
    let branches_before = git(&f.repo, &["branch", "--format=%(refname:short)"]);
    f.jkb()
        .args(["task", "work", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not something that can happen"));
    assert_eq!(f.status_of(&uid), "done", "the refusal changed the task");
    assert_eq!(
        std::fs::read(&exclude).ok(),
        exclude_before,
        "the refusal came after `.git/info/exclude` was written"
    );
    assert_eq!(
        git(&f.repo, &["branch", "--format=%(refname:short)"]),
        branches_before,
        "the refusal came after a branch was cut"
    );
    assert!(
        !f.repo.join(".jkb").exists(),
        "the refusal came after the session directory was made"
    );
}

/// An owner whose liveness cannot be established keeps its claim, and is **reported** rather
/// than freed (design S3.2).
///
/// The behaviour change this branch makes, and the one worth pinning end to end: the old probe
/// returned `bool` and treated an owner it could not read as dead, which silently hands a live
/// agent's task to somebody else. `doctor --fix` must leave it alone and say so.
#[test]
fn an_owner_whose_liveness_cannot_be_checked_keeps_its_claim() {
    let f = Fixture::new();
    let uid = f.add_task("held by an opaque agent");
    f.jkb()
        .args([
            "--global",
            "task",
            "claim",
            &uid,
            "--owner",
            "agent:01JBX7Q4",
        ])
        .assert()
        .success();

    // Reported in its own bucket — not as "orphaned (owner gone)", which is a different answer.
    f.jkb()
        .args(["doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("liveness cannot be checked"))
        .stdout(predicate::str::contains(&uid));

    // ...and `--fix` does not touch it: the claim is still there, still reported.
    f.jkb().args(["doctor", "--fix"]).assert().success();
    f.jkb()
        .args(["doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("agent:01JBX7Q4"))
        .stdout(predicate::str::contains("NOT auto-reclaimed"));

    // A dead *process* owner, by contrast, is proven gone and is reclaimed.
    let other = f.add_task("held by a dead process");
    f.jkb()
        .args([
            "--global",
            "task",
            "claim",
            &other,
            "--owner",
            "host:4294967290",
        ])
        .assert()
        .success();
    f.jkb()
        .args(["doctor", "--fix"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cleared 1 orphaned claim"));
}

/// `jkb task why` is the read this area most obviously lacked: what moved a task, and on what
/// evidence. Fourteen must-fix findings in the corpus are "held for ever with no way to see why".
#[test]
fn task_why_shows_what_moved_the_task_and_on_what_evidence() {
    let f = Fixture::new();
    let uid = f.add_task("a task with a history");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();

    let out = f
        .jkb()
        .args(["--global", "task", "why", &uid, "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = v["history"].as_array().unwrap();
    assert!(!rows.is_empty(), "opening a session recorded nothing");
    let start = rows
        .iter()
        .find(|r| r["event"].as_str() == Some("start"))
        .expect("the claim that started the task is in its history");
    assert_eq!(start["to"].as_str(), Some("in_progress"));
    assert!(
        start["agent"]
            .as_str()
            .is_some_and(|a| a.starts_with("session:")),
        "the history does not say who acted"
    );
    assert!(
        rows.iter()
            .any(|r| r["branch"].as_str() == Some(branch.as_str())),
        "the branch the work is on is not recorded anywhere in the history"
    );
}

/// A parent with an open subtask is refused **before** the graft, not reported after it.
///
/// The rule was checked only inside the machine's `land` guard, which the transition applies
/// last — after the rebase, the fast-forward, the gate and the session disposal. So it did not
/// prevent the landing, it narrated one that had already happened: branch moved, worktree gone,
/// task left `in_progress`. The assertion that matters is that the **target did not move**.
#[test]
fn a_parent_with_an_open_subtask_is_refused_before_the_graft() {
    let f = Fixture::new();
    let parent = f.add_task("parent task");
    let s = f.work(&parent);
    let worktree = std::path::PathBuf::from(s["worktree"].as_str().unwrap());
    let onto = s["onto"].as_str().unwrap().to_owned();
    commit_in(&worktree, "p.txt", "parent work\n", "parent work");

    // A subtask, created after the session so the parent already has commits to land.
    f.jkb()
        .args(["--global", "task", "add", "child task", "--under", &parent])
        .assert()
        .success();

    let before = git(&f.repo, &["rev-parse", &onto]);
    f.jkb()
        .args(["task", "land", &parent, "--no-gate", "--no-review"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("open subtasks"));
    assert_eq!(
        git(&f.repo, &["rev-parse", &onto]),
        before,
        "the refusal happened after the graft had already moved the target"
    );
    assert!(
        worktree.exists(),
        "the session was disposed of before the refusal"
    );
    assert_eq!(f.status_of(&parent), "in_progress");
}

/// `Fixture::jkb` must not hand the developer's repository selection to the `jkb` it spawns.
/// Named at THIS call site: deleting the `isolate_git_env` line inside `Fixture::jkb` left the
/// entire suite green, including the crate-wide spawn guard, which could not see a spawn built
/// with `cargo_bin`.
#[test]
fn the_session_fixture_jkb_does_not_inherit_a_repository() {
    let fx = Fixture::new();
    // Through the shared assertion, like its two siblings. Left hand-iterating `MUST_DROP` it
    // checked only the REMOVALS — exactly the half-coverage `assert_isolated` was written to
    // end, on the pin guarding every `jkb` spawn in this file.
    common::assert_jkb_isolated("Fixture::jkb", &fx.jkb());
}

/// The repository-selection scrub, observed by ITS HARM rather than by agreeing lists.
///
/// Every other guard on this rule compares one written-down thing against another: production
/// iterates `REPO_SELECTION_VARS`, `assert_scrubbed` holds a literal, and the crate-wide spawn
/// scan checks that each site calls the scrubber. That is three artifacts and they are checked
/// pairwise — which is exactly as strong as the weakest editor who touches two of them at once.
/// Round 25 measured that: with the assertion iterating the same list production did, deleting one
/// name from it left 260 tests green while every spawn inherited the variable. The literal closed
/// that; this closes the next one, where somebody edits the literal too.
///
/// So this asserts nothing about any list. It exports the variable a caller would really have
/// exported, runs a real `jkb task work`, and asks whether the session landed in the repository
/// jkb was RUN IN and whether the other repository was left alone. `.env()` after
/// `isolate_git_env` overrides that fixture's `env_remove`, which is precisely the attack.
///
/// `GIT_DIR` redirects the SESSION, not merely the ref store, and the containment assertion below
/// is what catches it. Measured on git 2.51.1: delete `"GIT_DIR"` from `REPO_SELECTION_VARS` and
/// this test fails on `starts_with`, never reaching the snapshot compare. The earlier version of
/// this paragraph had it backwards — it said the cwd "still reads as the toplevel, so a naive
/// assertion passes". Half true and the wrong half: `GIT_DIR=<foreign>/.git git -C proj rev-parse
/// --show-toplevel` does answer `proj`, but `session` does not ask that. `gitrepo::main_root`
/// takes the parent of `rev-parse --path-format=absolute --git-common-dir`, which answers
/// `<foreign>/.git`, so the session is placed under `foreign` outright.
///
/// The snapshot is still the second assertion, for the writes containment would not see — a
/// session that landed in the right place while creating branches in the wrong repository.
///
/// TWO OF THE THREE, and the third is named rather than quietly folded in. Each variable was
/// measured by removing it from `REPO_SELECTION_VARS` and re-running: `GIT_DIR` and
/// `GIT_COMMON_DIR` both fail here, and `GIT_WORK_TREE` does NOT — traced with the real binary,
/// an exported and unscrubbed `GIT_WORK_TREE` leaves `task work` landing in the repository jkb was
/// run in, with the other repository's files and branches untouched. It selects a work tree, not a
/// repository, so this path gives it nothing to redirect. It stays in the scrub because the harm
/// it does is elsewhere — `git -C <dir> init` with one exported re-initialises the OTHER
/// repository, which is what `isolate_git_env`'s own comment records — and that belongs to a probe
/// of `init`, not of sessions. Writing it into this loop would have produced an iteration that
/// passes for the same reason a deleted assertion does.
#[test]
fn an_exported_repository_selection_cannot_redirect_a_session() {
    for var in ["GIT_DIR", "GIT_COMMON_DIR"] {
        let f = Fixture::new();
        let foreign = f.home.path().join("foreign");
        std::fs::create_dir_all(&foreign).unwrap();
        git(&foreign, &["init", "-q", "-b", "main"]);
        std::fs::write(foreign.join("F.md"), "foreign\n").unwrap();
        git(&foreign, &["add", "-A"]);
        git(&foreign, &["commit", "-qm", "foreign base"]);

        // What a session would disturb if it resolved to this repository: its branches and its
        // registered worktrees. Both are what `task work` writes.
        let snapshot = |p: &Path| {
            (
                git(p, &["branch", "--list", "--format=%(refname)"]),
                git(p, &["worktree", "list", "--porcelain"]),
            )
        };
        let before = snapshot(&foreign);

        let value = foreign.join(".git");
        let uid = f.add_task("redirect probe !p2");
        let out = f
            .jkb()
            .env(var, &value)
            .args(["task", "work", &uid, "--json"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{var}: `task work` failed outright: {out:?}"
        );
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        // CANONICALIZED, both sides. `git rev-parse --show-toplevel` resolves symlinks, so the
        // reported worktree carries the `/private/var/...` spelling on macOS while `f.repo` holds
        // the `/var/folders/...` one the TempDir handed out — and `Path::starts_with` is purely
        // lexical. The failure that produces is BYTE-IDENTICAL to a genuine break, so the gate
        // this project mandates before every commit would be permanently red on the platform it
        // is developed on, accusing the repository-selection scrub of a hole it does not have.
        // `session::is_within` records the same hazard; the integration crate cannot import it.
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let worktree = canon(Path::new(v["worktree"].as_str().unwrap()));
        // BOUND ONCE and used in both the comparison and the message. Printing the canonicalized
        // worktree against a raw `f.repo` made a genuine break on a symlinked TMPDIR show two
        // different path prefixes — the exact visual signature of the symlink false positive the
        // canonicalization just removed, so a reader would conclude the fix was incomplete rather
        // than that the scrub was broken.
        let repo = canon(&f.repo);
        assert!(
            worktree.starts_with(&repo),
            "{var}: an exported repository selection moved the session out of the repository jkb \
             was run in — it landed at {worktree:?}, not under {repo:?}"
        );
        assert_eq!(
            before,
            snapshot(&foreign),
            "{var}: opening a session wrote into a repository the caller merely had selected in \
             their environment. Nothing in this test reads REPO_SELECTION_VARS: if it fails, a \
             spawn stopped scrubbing, whatever the lists say."
        );
    }
}

/// The claim a task is held under, read from the database.
fn claim_of(db: &Path, uid: &str) -> Option<String> {
    let db = jkb_core::Db::open(db).unwrap();
    let uid = uid.to_owned();
    db.read(move |conn| {
        let id = jkb_core::task::resolve_ref(conn, &uid)?.expect("task");
        Ok(jkb_core::claim::claimed(conn)?
            .into_iter()
            .find(|c| c.id == id)
            .map(|c| c.owner))
    })
    .unwrap()
}

/// Hold the removal sweep's lease for `holder` (`None` frees it), as a sweep in flight would.
fn sweep_lease(db: &Path, holder: Option<&str>) {
    set_lease(db, jkb_api::removals::SWEEP_LEASE, holder);
}

/// Hold the lease `name` for `holder` (`None` frees it).
fn set_lease(db: &Path, name: &str, holder: Option<&str>) {
    let db = jkb_core::Db::open(db).unwrap();
    let (name, holder) = (name.to_owned(), holder.map(str::to_owned));
    db.write_txn("t", move |conn, meta| {
        jkb_core::lease::break_lease(conn, meta, &name)?;
        if let Some(h) = holder {
            assert!(jkb_core::lease::take(conn, meta, &name, &h, None, 0)?);
        }
        Ok(())
    })
    .unwrap();
}

fn lease_of(db: &Path, name: &str) -> Option<String> {
    let db = jkb_core::Db::open(db).unwrap();
    let name = name.to_owned();
    db.read(move |conn| jkb_core::lease::get(conn, &name))
        .unwrap()
        .map(|l| l.holder)
}

/// Mark a Claude Code session live (or ended) in the registry, as the hook would.
fn registry(db: &Path, session: &str, live: bool) {
    let db = jkb_core::Db::open(db).unwrap();
    let session = session.to_owned();
    db.write_txn("t", move |conn, meta| {
        let p = jkb_core::claude_session::Process {
            session: &session,
            pid: "4242",
            instance: "host",
        };
        if live {
            jkb_core::claude_session::started(conn, meta, &p, "/w", "startup", 0)?;
        } else {
            jkb_core::claude_session::ended(conn, meta, &p, "other", 1)?;
        }
        Ok(())
    })
    .unwrap();
}

/// **A session worktree is named home-relative** (tasks S6.4, decision E): the host and the dev
/// container see the same `~/repos` under different homes, so a `~/` owner is one both can judge. The
/// session is still judged live by its checkout, and still recognised as this session's by `abandon`.
#[test]
fn a_session_owner_names_its_worktree_under_the_home() {
    let f = Fixture::new();
    let uid = f.add_task("homed session");
    // A home whose `repos` — the directory both sides of the bind share — holds the fixture repo.
    let home = TempDir::new().unwrap();
    std::os::unix::fs::symlink(f.home.path(), home.path().join("repos")).unwrap();
    let out = f
        .jkb()
        .env("HOME", home.path())
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .args(["task", "work", &uid, "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let owner = claim_of(&f.db, &uid).expect("claimed");
    assert!(
        owner.contains(":~/repos/proj/.jkb/work/"),
        "the worktree is written under the home's repos: {owner}"
    );
    // Live by its checkout: nothing reclaims it.
    f.jkb()
        .env("HOME", home.path())
        .args(["task", "reclaim"])
        .assert()
        .success();
    assert_eq!(claim_of(&f.db, &uid).as_deref(), Some(owner.as_str()));
    // And the session's own abandon recognises it as this session's claim.
    f.jkb()
        .env("HOME", home.path())
        .args(["task", "abandon", &uid])
        .assert()
        .success();
    assert_eq!(claim_of(&f.db, &uid), None);
    assert_eq!(f.status_of(&uid), "open");
}

/// **A checkout another Claude Code session is still working in is not taken over** (decision E) —
/// by another session the registry also knows to be running. The opener resumes it; a process with no
/// session, and a session the registry does not know (a subagent has an id of its own), are let
/// through, and keep the opener they found rather than clearing it; once the opener has ended, a
/// running session may take the checkout over and is recorded as its opener.
#[test]
fn a_session_opened_by_a_running_claude_session_is_not_taken_over() {
    let f = Fixture::new();
    let uid = f.add_task("one session at a time");
    let work_as = |session: Option<&str>| {
        let mut cmd = f.jkb();
        cmd.args(["task", "work", &uid, "--json"]);
        match session {
            Some(s) => cmd.env("CLAUDE_CODE_SESSION_ID", s),
            None => cmd.env_remove("CLAUDE_CODE_SESSION_ID"),
        };
        cmd.output().unwrap()
    };
    let opener = || {
        let owner = claim_of(&f.db, &uid).expect("claimed");
        owner
            .split_once('@')
            .and_then(|(_, rest)| rest.split_once(':'))
            .map(|(by, _)| by.to_owned())
    };
    let first = work_as(Some("opener-1"));
    assert!(first.status.success(), "{first:?}");
    assert_eq!(
        opener().as_deref(),
        Some("opener-1"),
        "the opener is recorded"
    );

    // A resume by a session the registry does not know keeps the opener it found.
    assert!(work_as(Some("other-2")).status.success());
    assert_eq!(opener().as_deref(), Some("opener-1"));

    // `opener-1` is running, and so is `third-3`: the second top-level session is refused.
    registry(&f.db, "opener-1", true);
    registry(&f.db, "third-3", true);
    let refused = work_as(Some("third-3"));
    assert!(!refused.status.success(), "{refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("still running"), "{stderr}");
    assert!(stderr.contains("opener-1"), "{stderr}");
    assert_eq!(opener().as_deref(), Some("opener-1"), "unchanged");

    // A subagent (unknown to the registry) and a process with no session are let through, and the
    // opener survives them — so the running `third-3` is still refused afterwards.
    for caller in [Some("subagent-4"), None] {
        assert!(work_as(caller).status.success(), "{caller:?}");
        assert_eq!(opener().as_deref(), Some("opener-1"), "{caller:?}");
        assert!(!work_as(Some("third-3")).status.success(), "{caller:?}");
    }
    // The opener, running, resumes its own checkout.
    assert!(work_as(Some("opener-1")).status.success());
    assert_eq!(opener().as_deref(), Some("opener-1"));

    // Once `opener-1` has ended, the running `third-3` takes the checkout over, as its opener.
    registry(&f.db, "opener-1", false);
    assert!(work_as(Some("third-3")).status.success());
    assert_eq!(opener().as_deref(), Some("third-3"));
}

/// **A `~/` owner is judged from any home that reaches its checkout** (decision E): a session opened
/// under one home is live, and then — once its checkout is gone — reclaimable, as judged by a process
/// whose home reaches the same repo by another path. That is the host and the dev container.
#[test]
fn a_home_relative_owner_is_reclaimed_from_another_home() {
    let f = Fixture::new();
    let uid = f.add_task("judged across homes");
    // Two homes whose `repos` both reach the fixture repo, by different paths.
    let first = TempDir::new().unwrap();
    std::os::unix::fs::symlink(f.home.path(), first.path().join("repos")).unwrap();
    let out = f
        .jkb()
        .env("HOME", first.path())
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .args(["task", "work", &uid, "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let worktree = PathBuf::from(v["worktree"].as_str().unwrap());
    let owner = claim_of(&f.db, &uid).expect("claimed");
    assert!(owner.contains(":~/repos/proj/.jkb/work/"), "{owner}");

    let other = TempDir::new().unwrap();
    std::fs::create_dir_all(other.path().join("repos")).unwrap();
    std::os::unix::fs::symlink(&f.repo, other.path().join("repos/proj")).unwrap();
    let reclaim = || {
        f.jkb()
            .env("HOME", other.path())
            .args(["task", "reclaim"])
            .assert()
            .success();
    };
    reclaim();
    assert_eq!(
        claim_of(&f.db, &uid).as_deref(),
        Some(owner.as_str()),
        "live, seen from the other home"
    );
    std::fs::remove_dir_all(&worktree).unwrap();
    reclaim();
    assert_eq!(
        claim_of(&f.db, &uid),
        None,
        "gone, seen from the other home: reclaimed"
    );
}

/// `jkb serve` on the fixture's database, stopped when dropped.
struct Serve(std::process::Child);

impl Serve {
    /// Start it on an ephemeral port; the daemon and its `http://` address.
    fn start(f: &Fixture, token: &Path) -> (Self, String) {
        Self::spawn(f.jkb(), token)
    }

    /// [`Self::start`], with the daemon's home — whose `repos` is what its clients may name — at `home`.
    fn start_in(f: &Fixture, token: &Path, home: &Path) -> (Self, String) {
        let mut cmd = f.jkb();
        cmd.env("HOME", home);
        Self::spawn(cmd, token)
    }

    fn spawn(mut cmd: Command, token: &Path) -> (Self, String) {
        use std::io::BufRead as _;
        let mut child = cmd
            .args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
            .arg(token)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let serve = Self(child);
        let banner = std::io::BufReader::new(stdout)
            .lines()
            .next()
            .unwrap()
            .unwrap();
        let url = banner
            .split_whitespace()
            .find(|w| w.starts_with("http://"))
            .unwrap_or_else(|| panic!("no address in {banner}"))
            .to_owned();
        (serve, url)
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// **`task start` and the gate read go through the daemon** (tasks S6.4): the git half runs where the
/// command runs, the database half as ops, and the host sees the claim, the facets and the history.
/// Storing a gate is refused there — a stored gate is a command the host runs (decision A).
#[test]
fn start_and_the_gate_read_go_through_the_daemon() {
    let f = Fixture::new();
    git(&f.repo, &["checkout", "-qb", "feature"]);
    let uid = f.add_task("started from the container");
    f.jkb()
        .args(["task", "gate", "make test"])
        .assert()
        .success();
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let remote = |args: &[&str]| {
        jkb(None)
            .args(args)
            .current_dir(&f.repo)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOSTNAME", "container")
            .env_remove("JKB_DB")
            .output()
            .unwrap()
    };

    let started = remote(&["--json", "task", "start", &uid]);
    assert!(started.status.success(), "{started:?}");
    let v: serde_json::Value = serde_json::from_slice(&started.stdout).unwrap();
    assert_eq!(
        (&v["branch"], &v["repo"]),
        (&"feature".into(), &"proj".into()),
        "{v}"
    );
    let owner = v["owner"].as_str().unwrap();
    assert!(owner.starts_with("container:"), "{v}");
    assert_eq!(claim_of(&f.db, &uid).as_deref(), Some(owner));
    assert_eq!(f.status_of(&uid), "in_progress");
    let why = f
        .jkb()
        .args(["--global", "task", "why", &uid, "--json"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&why.stdout).contains("\"feature\""),
        "the branch is in the history: {why:?}"
    );

    let gate = remote(&["--json", "task", "gate"]);
    assert!(gate.status.success(), "{gate:?}");
    let v: serde_json::Value = serde_json::from_slice(&gate.stdout).unwrap();
    assert_eq!(v["gate"], "make test", "{v}");

    for args in [
        vec!["task", "gate", "rm -rf ~"],
        vec!["task", "gate", "--clear"],
        vec!["task", "reap"],
    ] {
        let out = remote(&args);
        assert!(!out.status.success(), "{args:?} was served: {out:?}");
    }
    let still: serde_json::Value = serde_json::from_slice(
        &f.jkb()
            .args(["--json", "task", "gate"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(still["gate"], "make test", "the stored gate is untouched");
}

/// A `task work` run by `run` while a live sweep holds its lease: refused, and the session it would
/// have resumed left as it was — still `in_progress`, with no transition written.
fn refused_while_a_sweep_runs(f: &Fixture, uid: &str, run: impl FnOnce() -> std::process::Output) {
    let before = f.history_of(uid).len();
    sweep_lease(&f.db, Some("host:1 nonce"));
    let blocked = run();
    sweep_lease(&f.db, None);
    assert!(!blocked.status.success(), "{blocked:?}");
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("sweep is running"),
        "{blocked:?}"
    );
    assert_eq!(f.status_of(uid), "in_progress", "the session it refused");
    assert_eq!(
        f.history_of(uid).len(),
        before,
        "the refused run wrote no transition"
    );
}

/// **A container session's deferred disposal is finished by the host** (tasks S6.4 stage 3). `work`,
/// `sessions` and `abandon` run through the daemon; the record of a checkout the container could not
/// move is written to the database with `~/repos` paths, which the daemon checks against its own home;
/// and the host's reap, under a different home, finds the same checkout and archives it. A sweep in
/// flight on the host — a holder the container cannot probe — holds a resume back.
#[test]
fn a_container_session_s_deferred_disposal_is_finished_by_the_host() {
    let f = Fixture::new();
    let uid = f.add_task("from the container");
    // Two homes whose `repos` is the one directory both sides share: the fixture's.
    let host_home = TempDir::new().unwrap();
    let box_home = TempDir::new().unwrap();
    for h in [&host_home, &box_home] {
        std::os::unix::fs::symlink(f.home.path(), h.path().join("repos")).unwrap();
    }
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start_in(&f, &token, host_home.path());
    let remote = |args: &[&str]| {
        jkb(None)
            .args(args)
            .current_dir(&f.repo)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOSTNAME", "container")
            .env("HOME", box_home.path())
            .env_remove("JKB_DB")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .output()
            .unwrap()
    };

    let opened = remote(&["--json", "task", "work", &uid]);
    assert!(opened.status.success(), "{opened:?}");
    let v: serde_json::Value = serde_json::from_slice(&opened.stdout).unwrap();
    let worktree = PathBuf::from(v["worktree"].as_str().unwrap());
    let name = v["session"].as_str().unwrap().to_owned();
    let listed = remote(&["--json", "task", "sessions"]);
    assert!(listed.status.success(), "{listed:?}");
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains(&name),
        "{listed:?}"
    );

    // The host's sweep is in flight: the container cannot probe its holder, so it waits.
    refused_while_a_sweep_runs(&f, &uid, || remote(&["task", "work", &uid]));

    // Nothing can be moved into a regular file, so the container defers.
    std::fs::write(f.repo.join(".jkb/archive"), b"in the way").unwrap();
    let rows = || {
        jkb_core::Db::open(&f.db)
            .unwrap()
            .read(|c| jkb_core::removal::list_all(c))
            .unwrap()
    };
    let abandon = || {
        let abandoned = remote(&["--json", "task", "abandon", &uid]);
        assert!(abandoned.status.success(), "{abandoned:?}");
        assert!(worktree.exists(), "deferred, so still there");
    };
    abandon();
    assert_eq!(rows().len(), 1);
    // Brought back to life from the container: the pending record is cancelled, found by the path
    // this side resolves it to.
    let resumed = remote(&["--json", "task", "work", &uid]);
    assert!(resumed.status.success(), "{resumed:?}");
    assert!(
        rows().is_empty(),
        "the resume cancelled the pending removal"
    );
    abandon();
    let rows = rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (
            rows[0].removal.worktree.as_str(),
            rows[0].removal.repo_root.as_str(),
            rows[0].written_via.as_str()
        ),
        (
            format!("~/repos/proj/.jkb/work/{name}").as_str(),
            "~/repos/proj",
            "serve"
        ),
        "named as both sides can resolve it, by the daemon"
    );

    // The host finishes it, from its own home.
    std::fs::remove_file(f.repo.join(".jkb/archive")).unwrap();
    let reaped = f
        .jkb()
        .env("HOME", host_home.path())
        .args(["--json", "task", "reap"])
        .output()
        .unwrap();
    assert!(reaped.status.success(), "{reaped:?}");
    let r: serde_json::Value = serde_json::from_slice(&reaped.stdout).unwrap();
    assert_eq!(r["archived"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(!worktree.exists(), "archived by the host");
    let rows = jkb_core::Db::open(&f.db)
        .unwrap()
        .read(|c| jkb_core::removal::list_all(c))
        .unwrap();
    assert!(
        rows[0]
            .removal
            .archive
            .as_deref()
            .is_some_and(|a| a.starts_with("~/repos/proj/.jkb/archive/")),
        "{rows:?}"
    );
}

/// **A record an older jkb left beside the database is reported, and nothing acts on it** (tasks S6.4
/// stage 3): the records moved into the database, the old directory is the dev container's to write,
/// and a pending removal written before the move may name a checkout somebody has since gone back to.
#[test]
fn a_record_in_the_old_file_store_is_reported_and_left_alone() {
    let f = Fixture::new();
    let uid = f.add_task("recorded before the move");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    let head = git(&wt, &["rev-parse", "HEAD"]);
    let store = f.db.parent().unwrap().join("worktree-removals");
    std::fs::create_dir_all(&store).unwrap();
    let marker = store.join("legacy-0001.json");
    std::fs::write(
        &marker,
        serde_json::to_vec(&serde_json::json!({
            "worktree": wt, "repo_root": f.repo, "branch": s["branch"], "uid": uid,
            "recorded_at": 1, "head": head,
        }))
        .unwrap(),
    )
    .unwrap();

    let doctor = f.jkb().args(["doctor"]).output().unwrap();
    let said = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        said.contains("older jkb") && said.contains("legacy-0001.json"),
        "{doctor:?}"
    );
    for args in [
        vec!["task", "work", &uid],
        vec!["task", "reap"],
        vec!["doctor", "--fix"],
    ] {
        let out = f.jkb().args(&args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    assert!(marker.exists() && wt.exists(), "nothing acted on it");
}

/// **A session whose checkout vanished is opened again, not reported as resumed** — the state a sweep
/// that archived it, or a hand removal, leaves while git still registers the path.
#[test]
fn a_registered_but_vanished_checkout_is_opened_again() {
    let f = Fixture::new();
    let uid = f.add_task("gone from under it");
    let first = f.work(&uid);
    let worktree = PathBuf::from(first["worktree"].as_str().unwrap());
    std::fs::remove_dir_all(&worktree).unwrap();
    assert!(
        git(&f.repo, &["worktree", "list", "--porcelain"]).contains(worktree.to_str().unwrap()),
        "the premise: git still registers it"
    );
    // Another session, opened on the other side of the bind: its gitdir names a path this side
    // cannot see. Unregistering the vanished checkout must leave it registered.
    let other = f.add_task("opened elsewhere");
    let there = f.work(&other);
    let name = there["session"].as_str().unwrap();
    let admin = f.repo.join(".git/worktrees").join(name);
    std::fs::write(
        admin.join("gitdir"),
        format!("/nonexistent/other-side/{name}/.git\n"),
    )
    .unwrap();

    let again = f.work(&uid);
    assert_eq!(again["resumed"], false, "{again}");
    assert!(worktree.join(".git").exists(), "a checkout is there again");
    assert!(claim_of(&f.db, &uid).is_some(), "and the claim is held");
    assert!(admin.exists(), "the other side's registration is untouched");
}

/// **Landing is serialised by a database lease, freed only when its holder is proven gone** (tasks
/// S6.4 stage 4, decision D): its process dead on this host, or the Claude Code session it names
/// ended. A holder nothing can judge is respected until `--break-lock`.
#[test]
fn landing_is_serialised_by_a_lease_freed_only_when_its_holder_is_proven_gone() {
    const SESSION: &str = "0b8f2c1e-1111-4222-8333-444455556666";
    let f = Fixture::new();
    let uid = f.add_task("leased landing");
    let s = f.work(&uid);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "l.txt",
        "x\n",
        "add l",
    );
    let land = || {
        f.jkb()
            .args(["task", "land", &uid, "--no-gate", "--no-review"])
            .output()
            .unwrap()
    };
    let refused = |out: &std::process::Output| {
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("a `jkb task land` or `jkb task abandon` is running"),
            "{out:?}"
        );
    };
    let name = "land:proj";

    // pid 1 on this host is alive — whatever became of the session it names.
    set_lease(&f.db, name, Some("host:1 n -"));
    refused(&land());
    registry(&f.db, SESSION, false);
    set_lease(&f.db, name, Some(&format!("host:1 n {SESSION}")));
    refused(&land());
    // Another machine, in a session the registry knows to be live: nothing can say it is gone.
    registry(&f.db, SESSION, true);
    set_lease(&f.db, name, Some(&format!("elsewhere:5 n {SESSION}")));
    refused(&land());
    // No session to ask either: only the operator can end it.
    set_lease(&f.db, name, Some("elsewhere:5 n -"));
    refused(&land());
    let broke = f
        .jkb()
        .args(["--json", "task", "land", "--break-lock"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&broke.stdout).unwrap();
    assert_eq!(
        v["broken_holder"], "elsewhere:5 n -",
        "the holder as stored: {v}"
    );
    assert_eq!(lease_of(&f.db, name), None);

    // The session it names has ended: taken over, and released once the landing is done.
    registry(&f.db, SESSION, false);
    set_lease(&f.db, name, Some(&format!("elsewhere:5 n {SESSION}")));
    let out = land();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(f.status_of(&uid), "done");
    assert_eq!(lease_of(&f.db, name), None, "released");
}

/// **Abandoning takes the land lock**: an abandon run while a land is mid-gate used to archive the
/// session's worktree and reopen the task under it, and the land then finished grafting — the commits
/// on the target, the task `open`. Held by a live land, abandon refuses and touches nothing; once the
/// lock is free it proceeds and releases the lock again.
#[test]
fn abandoning_refuses_while_a_land_holds_the_land_lock() {
    let f = Fixture::new();
    let uid = f.add_task("abandoned mid-land");
    let s = f.work(&uid);
    let worktree = PathBuf::from(s["worktree"].as_str().unwrap());
    let name = "land:proj";

    // pid 1 on this host is alive: a land in progress.
    set_lease(&f.db, name, Some("host:1 n -"));
    let out = f.jkb().args(["task", "abandon", &uid]).output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("a `jkb task land` or `jkb task abandon` is running")
            && stderr.contains("abandoning refuses while one runs"),
        "{out:?}"
    );
    assert!(worktree.exists(), "the session is untouched");
    assert_eq!(
        f.status_of(&uid),
        "in_progress",
        "and the task not reopened"
    );
    assert!(claim_of(&f.db, &uid).is_some(), "nor its claim released");
    assert_eq!(lease_of(&f.db, name).as_deref(), Some("host:1 n -"));

    set_lease(&f.db, name, None);
    f.jkb().args(["task", "abandon", &uid]).assert().success();
    assert!(!worktree.exists(), "abandoned");
    assert_eq!(f.status_of(&uid), "open");
    assert_eq!(lease_of(&f.db, name), None, "and the lock released");
}

/// **A container session lands through the daemon** (tasks S6.4 stage 4): the graft and the gate run
/// where the command runs, the record through `task.land`, and a gate given there is run and never
/// stored — a stored gate is a command the host runs (decision A). The merge queue's `task landed`
/// goes through too, and breaking a lease does not.
#[test]
fn a_container_session_lands_through_the_daemon() {
    let f = Fixture::new();
    git(&f.repo, &["checkout", "-qb", "batch"]);
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let remote = |args: &[&str]| {
        jkb(None)
            .args(args)
            .current_dir(&f.repo)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOSTNAME", "container")
            .env_remove("JKB_DB")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .output()
            .unwrap()
    };
    let uid = f.add_task("landed from the container");
    let opened = remote(&["--json", "task", "work", &uid]);
    assert!(opened.status.success(), "{opened:?}");
    let v: serde_json::Value = serde_json::from_slice(&opened.stdout).unwrap();
    commit_in(
        Path::new(v["worktree"].as_str().unwrap()),
        "c.txt",
        "from the container\n",
        "add c",
    );

    // The review gate is read through the daemon: an open must-fix finding refuses the landing.
    let branch = v["branch"].as_str().unwrap().to_owned();
    f.add_finding("reviews/remote", "found from the container");
    f.jkb()
        .args(["task", "review", "record", "--branch", &branch])
        .args(["--findings", "reviews/remote"])
        .assert()
        .success();
    let gated = remote(&["task", "land", &uid, "--gate", "true"]);
    assert!(!gated.status.success(), "{gated:?}");
    assert!(
        String::from_utf8_lossy(&gated.stderr).contains("found from the container"),
        "{gated:?}"
    );
    assert_eq!(f.status_of(&uid), "needs_review", "not landed");

    let landed = remote(&[
        "--json",
        "task",
        "land",
        &uid,
        "--gate",
        "true",
        "--no-review",
    ]);
    assert!(landed.status.success(), "{landed:?}");
    let v: serde_json::Value = serde_json::from_slice(&landed.stdout).unwrap();
    assert!(
        v["gate_source"]
            .as_str()
            .unwrap()
            .contains("not remembered"),
        "{v}"
    );
    assert_eq!(f.status_of(&uid), "done");
    let shown: serde_json::Value = serde_json::from_slice(
        &f.jkb()
            .args(["--global", "--json", "task", "show", &uid])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        shown["review"]["waived"].is_string(),
        "the waiver was recorded through the daemon: {shown}"
    );
    let stored: serde_json::Value = serde_json::from_slice(
        &f.jkb()
            .args(["--json", "task", "gate"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(stored["gate"].is_null(), "no gate was stored: {stored}");
    assert_eq!(lease_of(&f.db, "land:proj"), None);
    assert!(git(&f.repo, &["log", "--format=%s", "batch"]).contains("add c"));

    let broke = remote(&["task", "land", "--break-lock"]);
    assert!(!broke.status.success(), "{broke:?}");
    assert!(
        String::from_utf8_lossy(&broke.stderr).contains("on the host"),
        "{broke:?}"
    );
}

/// **The merge queue's landing is recorded through the daemon** (tasks S6.4 stage 4): `task landed`
/// finds every task on the branch and records the graft for each.
#[test]
fn the_queue_s_landing_is_recorded_through_the_daemon() {
    let f = Fixture::new();
    git(&f.repo, &["checkout", "-qb", "batch"]);
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let remote = |args: &[&str]| {
        jkb(None)
            .args(args)
            .current_dir(&f.repo)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOSTNAME", "container")
            .env_remove("JKB_DB")
            .output()
            .unwrap()
    };
    // The merge queue's record, for a task on a branch it grafted itself.
    let other = f.add_task("queued elsewhere");
    f.jkb()
        .args(["task", "tag", "set", &other, "branch=task/queued"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "tag", "set", &other, "repo=proj"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "set", &other, "--status", "in_progress"])
        .assert()
        .success();
    let queued = remote(&["--json", "task", "landed", "task/queued", "--onto", "batch"]);
    assert!(queued.status.success(), "{queued:?}");
    let v: serde_json::Value = serde_json::from_slice(&queued.stdout).unwrap();
    assert_eq!(v["landed"].as_array().map(Vec::len), Some(1), "{v}");
}

/// Bind `uid` to a file outside every directory the daemon serves, as a task the retired `tasks`
/// serializer filed there was before `jkb doctor --fix` unbinds it.
fn bind_outside(f: &Fixture, uid: &str) {
    let uid = uid.to_owned();
    jkb_core::Db::open(&f.db)
        .unwrap()
        .write_txn("t", move |c, m| {
            let id = jkb_core::item::id_for_uid(c, &uid)?.expect("the task");
            jkb_core::binding::set(
                c,
                m,
                id,
                "file:///nowhere-the-daemon-serves/tasks.md",
                None,
                None,
            )
        })
        .unwrap();
}

/// **A task this client may not write is refused before any git work** (stage-4 review): landed or
/// abandoned through the daemon, a task filed outside its roots would otherwise be grafted, or have its
/// checkout and branch removed, and only then be refused its record.
#[test]
fn a_task_the_client_may_not_write_is_refused_before_git_moves() {
    let f = Fixture::new();
    let uid = f.add_task("filed elsewhere");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    let branch = s["branch"].as_str().unwrap().to_owned();
    let onto = s["onto"].as_str().unwrap().to_owned();
    commit_in(&wt, "e.txt", "e\n", "add e");
    bind_outside(&f, &uid);
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let remote = |args: &[&str]| {
        jkb(None)
            .args(args)
            .current_dir(&f.repo)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOSTNAME", "container")
            .env_remove("JKB_DB")
            .output()
            .unwrap()
    };
    let before = git(&f.repo, &["rev-parse", &onto]);
    for args in [
        vec!["task", "land", &uid, "--no-gate", "--no-review"],
        vec!["task", "abandon", &uid, "--force", "--delete-branch"],
    ] {
        let out = remote(&args);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("run it on the host"),
            "{out:?}"
        );
    }
    assert_eq!(
        git(&f.repo, &["rev-parse", &onto]),
        before,
        "nothing grafted"
    );
    assert!(wt.exists(), "the checkout is still there");
    assert!(
        !git(&f.repo, &["branch", "--list", &branch]).is_empty(),
        "and its branch"
    );
    assert_eq!(f.status_of(&uid), "in_progress");
}

/// **A session that cannot be opened leaves no claim behind** — and the release is the run's own
/// claim only (`task.release` with its owner), where it used to clear whatever claim the task had.
/// Something in the way of the worktree is the failure that must not strand a claim: a session owner
/// is judged live by that very directory, so nothing would ever free it.
#[test]
fn a_session_that_cannot_be_opened_releases_its_claim() {
    let f = Fixture::new();
    let uid = f.add_task("blocked checkout");
    let first = f.work(&uid);
    let worktree = PathBuf::from(first["worktree"].as_str().unwrap());
    f.jkb()
        .args(["task", "abandon", &uid, "--force"])
        .assert()
        .success();
    assert!(!worktree.exists(), "the checkout was moved away");
    // Something else now sits where the session's checkout goes.
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(worktree.join("stray"), "not a checkout").unwrap();

    f.jkb()
        .args(["task", "work", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "git does not know it as a worktree",
        ));
    assert_eq!(
        claim_of(&f.db, &uid),
        None,
        "the failed run's claim is gone"
    );
}

/// **A session whose pending removal cannot be cancelled is not opened, and writes nothing.** A sweep
/// in flight (its lock held by a live process) may still be acting on the checkout, so `task work`
/// refuses — before the claim, so no claim is left for nothing else to free, and no `start` is left in
/// the history of a task still `open`. The cancel came after the take, whose transition stayed.
#[test]
fn a_session_blocked_by_a_running_sweep_leaves_no_claim() {
    let f = Fixture::new();
    let uid = f.add_task("swept under");
    // pid 1 on this host always exists, so the sweep is live.
    sweep_lease(&f.db, Some("host:1 nonce"));
    // The task already records where its work was; a refused run must leave that alone.
    f.jkb()
        .args(["task", "tag", "set", &uid, "branch=feat"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "work", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains("sweep is running"));
    assert_eq!(claim_of(&f.db, &uid), None);
    assert_eq!(f.status_of(&uid), "open", "the task was not started");
    let history = f.history_of(&uid);
    assert!(history.is_empty(), "no transition was written: {history:?}");
    let shown: serde_json::Value = serde_json::from_slice(
        &f.jkb()
            .args(["--global", "--json", "task", "show", &uid])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let branches: Vec<&str> = shown["tags"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["facet"] == "branch")
        .map(|t| t["value"].as_str().unwrap())
        .collect();
    assert_eq!(
        branches,
        ["feat"],
        "the recorded branch is untouched: {shown}"
    );
    // Nor does its history name a branch or a land target nobody made.
    let why: serde_json::Value = serde_json::from_slice(
        &f.jkb()
            .args(["--global", "--json", "task", "why", &uid])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        why["history"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["branch"].is_null() && e["onto"].is_null()),
        "{why}"
    );
}

/// **A session whose location was never recorded is resumed, not forked** — the state a `task work`
/// stopped between its claim and its record leaves: a claim on a checkout, and no `branch=` naming it.
/// The claim is what names it, so a re-run resumes that checkout and records it, and `abandon` finds it.
#[test]
fn a_session_whose_location_was_never_recorded_is_resumed_not_forked() {
    let f = Fixture::new();
    let uid = f.add_task("stopped half way");
    let first = f.work(&uid);
    let branch = first["branch"].as_str().unwrap().to_owned();
    let forget = || {
        f.jkb()
            .args(["task", "tag", "rm", &uid, &format!("branch={branch}")])
            .assert()
            .success();
    };
    forget();
    // The checkout is found only through the claim, so where it lands is the operator's to say — even
    // though the task still carries the land target of the run that made it.
    f.jkb()
        .args(["task", "work", &uid])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--onto"));
    let again = f.work_onto(&uid, first["onto"].as_str().unwrap());
    assert_eq!(again["worktree"], first["worktree"], "the same checkout");
    assert_eq!(again["resumed"], true);
    let shown: serde_json::Value = serde_json::from_slice(
        &f.jkb()
            .args(["--global", "--json", "task", "show", &uid])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        shown["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["facet"] == "branch" && t["value"] == branch.as_str()),
        "recorded again: {shown}"
    );

    forget();
    f.jkb()
        .args(["task", "abandon", &uid, "--force"])
        .assert()
        .success();
    assert!(!PathBuf::from(first["worktree"].as_str().unwrap()).exists());
    assert_eq!(claim_of(&f.db, &uid), None);
}

/// **A claim-only checkout keeps its claim when a running sweep blocks the resume.** The claim is the
/// only record of that checkout, so releasing it would have the re-run fork a second session and
/// `abandon` find neither (stage-2 review, round 7).
#[test]
fn a_blocked_resume_of_a_claim_only_checkout_keeps_the_claim() {
    let f = Fixture::new();
    let uid = f.add_task("blocked resume");
    let first = f.work(&uid);
    let branch = first["branch"].as_str().unwrap().to_owned();
    let onto = first["onto"].as_str().unwrap().to_owned();
    f.jkb()
        .args(["task", "tag", "rm", &uid, &format!("branch={branch}")])
        .assert()
        .success();
    let held = claim_of(&f.db, &uid);
    assert!(held.is_some());
    let before = f.history_of(&uid).len();
    // pid 1 on this host always exists, so the sweep is live.
    sweep_lease(&f.db, Some("host:1 nonce"));
    f.jkb()
        .args(["task", "work", &uid, "--onto", &onto])
        .assert()
        .failure()
        .stderr(predicate::str::contains("sweep is running"));
    assert!(claim_of(&f.db, &uid).is_some(), "the claim is kept");
    assert_eq!(
        f.history_of(&uid).len(),
        before,
        "the refused run wrote no transition"
    );

    sweep_lease(&f.db, None);
    let again = f.work_onto(&uid, &onto);
    assert_eq!(again["worktree"], first["worktree"], "the same checkout");
}

/// **Every task on a branch the queue landed is recorded** — the queue lands a group at once, and two
/// tasks can record one branch.
#[test]
fn every_task_on_a_landed_branch_is_recorded() {
    let f = Fixture::new();
    let first = f.add_task("first of the group");
    let s = f.work(&first);
    let worktree = PathBuf::from(s["worktree"].as_str().unwrap());
    let branch = s["branch"].as_str().unwrap().to_owned();
    let onto = s["onto"].as_str().unwrap().to_owned();
    commit_in(&worktree, "g.txt", "group work\n", "group work");
    let second = f.add_task("second of the group");
    f.jkb()
        .args([
            "task", "start", &second, "--branch", &branch, "--onto", &onto,
        ])
        .assert()
        .success();

    git(&f.repo, &["merge", "-q", "--ff-only", &branch]);
    f.jkb()
        .args(["task", "landed", &branch, "--onto", &onto])
        .assert()
        .success();
    for uid in [&first, &second] {
        assert_eq!(f.status_of(uid), "done", "{uid}");
    }
}

/// Remove a recorded branch from a task.
fn untag_branch(f: &Fixture, uid: &str, branch: &str) {
    f.jkb()
        .args(["task", "tag", "rm", uid, &format!("branch={branch}")])
        .assert()
        .success();
}

fn has_branch(f: &Fixture, branch: &str) -> bool {
    git_cmd(
        &f.repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .status()
    .unwrap()
    .success()
}

/// **`abandon` finds an unrecorded session through the claim whatever branches the task records** —
/// a `task start` on `feat` before an interrupted `task work` leaves `branch=feat`, which is not the
/// session's — and deletes only the session's branch.
#[test]
fn abandon_finds_a_session_only_the_claim_names_beside_another_recorded_branch() {
    let f = Fixture::new();
    let uid = f.add_task("started, then worked, then stopped");
    git(&f.repo, &["branch", "feat"]);
    let s = f.work(&uid);
    let session_branch = s["branch"].as_str().unwrap().to_owned();
    let worktree = PathBuf::from(s["worktree"].as_str().unwrap());
    untag_branch(&f, &uid, &session_branch);
    f.jkb()
        .args(["task", "tag", "add", &uid, "branch=feat"])
        .assert()
        .success();

    f.jkb()
        .args(["task", "abandon", &uid, "--force", "--delete-branch"])
        .assert()
        .success();
    assert!(
        !worktree.exists(),
        "the session found through the claim is gone"
    );
    assert!(!has_branch(&f, &session_branch), "its branch is deleted");
    assert!(
        has_branch(&f, "feat"),
        "the other recorded branch is not the session's"
    );
    assert_eq!(claim_of(&f.db, &uid), None);
}

/// **A checkout another task has recorded is not recovered through a claim that names its path** —
/// session names are minted from slugs, so two tasks can reach one path; the recorded one owns it.
#[test]
fn a_claim_naming_another_task_s_checkout_recovers_nothing() {
    let f = Fixture::new();
    let a = f.add_task("first claimant");
    let b = f.add_task("the checkout's task");
    let s = f.work(&a);
    let branch = s["branch"].as_str().unwrap().to_owned();
    let worktree = PathBuf::from(s["worktree"].as_str().unwrap());
    untag_branch(&f, &a, &branch);
    // Recorded the way `task work` records a session: the branch, in this repo.
    for tag in [format!("branch={branch}"), "repo=proj".to_owned()] {
        f.jkb()
            .args(["task", "tag", "set", &b, &tag])
            .assert()
            .success();
    }

    f.jkb()
        .args(["task", "abandon", &a, "--force"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has no session"));
    assert!(worktree.exists(), "the other task's checkout is untouched");
}

/// **A checkout found only through the claim, with no land target on record, needs `--onto`** — the
/// run that made it never recorded where it lands, and a guess could land its branch somewhere it was
/// not cut from. Named, the checkout is resumed.
#[test]
fn a_claimed_checkout_with_no_recorded_target_needs_onto() {
    let f = Fixture::new();
    let a = f.add_task("made the checkout");
    let b = f.add_task("holds its claim");
    let s = f.work(&a);
    let branch = s["branch"].as_str().unwrap().to_owned();
    let onto = s["onto"].as_str().unwrap().to_owned();
    let owner = claim_of(&f.db, &a).unwrap();
    untag_branch(&f, &a, &branch);
    f.jkb()
        .args(["task", "release", &a, "--owner", &owner])
        .assert()
        .success();
    f.jkb()
        .args(["task", "claim", &b, "--owner", &owner])
        .assert()
        .success();

    f.jkb()
        .args(["task", "work", &b])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--onto"));
    let resumed = f.work_onto(&b, &onto);
    assert_eq!(resumed["worktree"], s["worktree"]);
    assert_eq!(resumed["resumed"], true);
}

/// A `jkb` run in remote mode against `url`, as the dev container runs it, in `dir`, with `stdin`.
fn container_jkb(
    dir: &Path,
    url: &str,
    token: &Path,
    args: &[&str],
    stdin: Option<&str>,
) -> std::process::Output {
    let mut cmd = jkb(None);
    cmd.args(args)
        .current_dir(dir)
        .env("JKB_REMOTE", url)
        .env("JKB_REMOTE_TOKEN_FILE", token)
        .env("HOSTNAME", "container")
        .env_remove("JKB_DB")
        .env_remove("CLAUDE_CODE_SESSION_ID");
    match stdin {
        Some(text) => assert_cmd::Command::from_std(cmd)
            .write_stdin(text)
            .output()
            .unwrap(),
        None => cmd.output().unwrap(),
    }
}

/// **A container files and records a review through the daemon** (tasks S6.4 stage 5): the workflow's
/// result becomes tasks the land gate reads, filed once, and the record credits the session's task.
#[test]
#[allow(clippy::too_many_lines)] // one flow, end to end: work, file, record, read back
fn a_container_files_and_records_a_review_through_the_daemon() {
    let f = Fixture::new();
    git(&f.repo, &["checkout", "-qb", "batch"]);
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let remote =
        |args: &[&str], stdin: Option<&str>| container_jkb(&f.repo, &url, &token, args, stdin);
    let uid = f.add_task("reviewed from the container");
    let opened = remote(&["--json", "task", "work", &uid], None);
    assert!(opened.status.success(), "{opened:?}");
    let v: serde_json::Value = serde_json::from_slice(&opened.stdout).unwrap();
    let branch = v["branch"].as_str().unwrap().to_owned();
    commit_in(
        Path::new(v["worktree"].as_str().unwrap()),
        "r.txt",
        "reviewed\n",
        "add r",
    );

    // The workflow's own result, extra fields and all.
    let result = f.home.path().join("result.json");
    std::fs::write(
        &result,
        serde_json::json!({
            "findings": [
                { "severity": "must-fix", "summary": "a real problem", "file": "a.rs", "line": 3,
                  "scenario": "s", "fix": "f", "kind": "bug", "unverified": false },
                { "severity": "nit", "summary": "a nit" },
            ],
            "raw": 3, "refuted": 1, "reviewers": 2, "returned": 2,
        })
        .to_string(),
    )
    .unwrap();
    let ns = "repos/proj/codereviews/r1";
    let file_args = [
        "task",
        "review",
        "file",
        "--findings",
        ns,
        "--from",
        result.to_str().unwrap(),
    ];
    // A repo the knowledge base knows, as a mount of it would make it.
    jkb(Some(&f.db))
        .args(["ns", "mk", "repos/proj"])
        .assert()
        .success();
    let filed = remote(&file_args, None);
    assert!(filed.status.success(), "{filed:?}");
    assert!(
        String::from_utf8_lossy(&filed.stdout).contains("filed 2 finding(s)"),
        "{filed:?}"
    );
    let again = remote(&file_args, None);
    assert!(!again.status.success(), "a review is filed once: {again:?}");
    let clean = remote(
        &[
            "--json",
            "task",
            "review",
            "file",
            "--findings",
            "repos/proj/codereviews/r2",
            "--from",
            "-",
        ],
        Some(r#"{"findings": [], "reviewers": 2, "returned": 2}"#),
    );
    assert!(clean.status.success(), "{clean:?}");
    let v: serde_json::Value = serde_json::from_slice(&clean.stdout).unwrap();
    assert_eq!(v["clean"], true, "{v}");

    let recorded = remote(
        &[
            "--json",
            "task",
            "review",
            "record",
            "--branch",
            &branch,
            "--findings",
            ns,
        ],
        None,
    );
    assert!(recorded.status.success(), "{recorded:?}");
    let v: serde_json::Value = serde_json::from_slice(&recorded.stdout).unwrap();
    assert_eq!(v["tasks"][0]["uid"], uid.as_str(), "{v}");
    assert_eq!(v["tasks"][0]["moved_to_review"], true, "{v}");
    assert_eq!(f.status_of(&uid), "needs_review");
    // The staging listing reads the same findings, through the daemon.
    let listed = remote(&["--json", "staging", "ls"], None);
    assert!(listed.status.success(), "{listed:?}");
    let v: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    let row = &v[0]["tasks"][0];
    assert_eq!(v[0]["branch"], "batch", "{v}");
    assert_eq!(row["uid"], uid.as_str(), "{v}");
    assert_eq!(row["open_must_fix"], 1, "{v}");
    assert_eq!(row["commits"], 1, "{v}");
    assert_eq!(row["title"], "reviewed from the container", "{v}");
    // The must-fix finding filed from the container is what the gate now reads.
    let gated = remote(&["task", "land", &uid, "--gate", "true"], None);
    assert!(!gated.status.success(), "{gated:?}");
    assert!(
        String::from_utf8_lossy(&gated.stderr).contains("a real problem"),
        "{gated:?}"
    );
}

/// **A container recovers a crashed claim and reads its doctor report through the daemon** (tasks S6.4
/// stage 5): owners are probed where the command runs, and doctor's host-only parts are neither printed
/// nor offered.
#[test]
fn a_container_reclaims_and_checks_health_through_the_daemon() {
    let f = Fixture::new();
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let remote = |args: &[&str]| container_jkb(&f.repo, &url, &token, args, None);

    // A claim of a process gone from the container is freed; one of the host's is not the container's
    // to judge.
    let (dead, hosts) = (f.add_task("crashed"), f.add_task("host-held"));
    for (task, owner) in [(&dead, "container:4194000"), (&hosts, "host:4194001")] {
        f.jkb()
            .args(["task", "claim", task, "--owner", owner])
            .assert()
            .success();
    }
    let reclaimed = remote(&["--json", "task", "reclaim"]);
    assert!(reclaimed.status.success(), "{reclaimed:?}");
    let v: serde_json::Value = serde_json::from_slice(&reclaimed.stdout).unwrap();
    assert_eq!(v["reclaimed"], serde_json::json!([dead]), "{v}");
    assert_eq!(v["unverifiable"], serde_json::json!([hosts]), "{v}");
    assert_eq!(v["held_back"], serde_json::json!([]), "{v}");
    assert_eq!(claim_of(&f.db, &dead), None);
    assert_eq!(claim_of(&f.db, &hosts).as_deref(), Some("host:4194001"));

    let doctor = remote(&["doctor"]);
    assert!(doctor.status.success(), "{doctor:?}");
    let out = String::from_utf8_lossy(&doctor.stdout);
    for expected in [
        "fts integrity: ok",
        "schema user_version:",
        "task claims: 1 held by an owner whose liveness cannot be checked here",
        // The host's process claim is no Claude Code session's: listed here, not in the app.
        "task claims held by no session: 1",
        "by host:4194001",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    for host_only in ["embedder:", "db location:"] {
        assert!(!out.contains(host_only), "{host_only}: {out}");
    }
    let fix = remote(&["doctor", "--fix"]);
    assert!(!fix.status.success(), "{fix:?}");
}

/// **A review that did not run is not filed as a clean one** (stage-5a review): an empty result the
/// workflow marked failed, or read by no reviewer, is refused and files nothing.
#[test]
fn a_review_that_did_not_run_is_not_filed() {
    let f = Fixture::new();
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let remote =
        |args: &[&str], stdin: Option<&str>| container_jkb(&f.repo, &url, &token, args, stdin);
    // A review that did not run is not a clean one.
    for failed in [
        r#"{"findings": [], "reviewers": 0, "error": "survey failed", "note": "nothing was reviewed; re-run"}"#,
        r#"{"findings": [], "reviewers": 0, "note": "no findings"}"#,
        r#"{"findings": [], "reviewers": 3, "returned": 0, "raw": 0}"#,
        r#"{"findings": [], "reviewers": 3, "raw": 0}"#,
        r#"{"findings": [{"severity": "nit", "summary": "x"}], "reviewers": 3, "returned": 2}"#,
    ] {
        let out = remote(
            &[
                "task",
                "review",
                "file",
                "--findings",
                "repos/proj/codereviews/failed",
                "--from",
                "-",
            ],
            Some(failed),
        );
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("nothing was filed"),
            "{out:?}"
        );
    }
    let listed = remote(&["--json", "ls", "repos/proj/codereviews/failed"], None);
    assert!(
        !String::from_utf8_lossy(&listed.stdout).contains("task:"),
        "nothing was filed: {listed:?}"
    );
}

/// **`task pr` and `task close-merged` run in the container** (tasks S6.4 stage 5): the number is
/// recorded through the daemon, and a task nothing proves merged is held with the reason.
#[test]
fn a_container_records_a_pull_request_and_holds_an_unproven_close() {
    let f = Fixture::new();
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let remote = |args: &[&str]| container_jkb(&f.repo, &url, &token, args, None);
    let uid = f.add_task("proven by a pull request");
    let opened = remote(&["--json", "task", "work", &uid]);
    assert!(opened.status.success(), "{opened:?}");

    let recorded = remote(&["--json", "task", "pr", &uid, "7"]);
    assert!(recorded.status.success(), "{recorded:?}");
    let v: serde_json::Value = serde_json::from_slice(&recorded.stdout).unwrap();
    assert_eq!(v["pr"], 7, "{v}");
    let why = f
        .jkb()
        .args(["--json", "task", "why", &uid])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&why.stdout).contains("\"pr\":7"),
        "the number is in the history the host reads: {}",
        String::from_utf8_lossy(&why.stdout)
    );

    let closed = remote(&["--json", "task", "close-merged", "--dry-run"]);
    assert!(closed.status.success(), "{closed:?}");
    let v: serde_json::Value = serde_json::from_slice(&closed.stdout).unwrap();
    assert_eq!(v["closed"], serde_json::json!([]), "{v}");
    assert_eq!(v["held"][0]["uid"], uid.as_str(), "{v}");
    assert_eq!(v["held"][0]["pr"], 7, "{v}");
    assert_eq!(f.status_of(&uid), "in_progress");
}

/// **A pull request found by discovery closes its task in the same run** (stage-5 review, round 6):
/// `close-merged` records the number it found and the op's history check sees it, through the daemon,
/// with a stub `gh` answering as GitHub would.
#[test]
fn a_discovered_merged_pull_request_closes_its_task_in_one_run() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::new();
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let bin = f.home.path().join("stub-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let pr = r#"{"number":45,"state":"MERGED","mergedAt":"2999-01-01T00:00:00Z","baseRefName":"main","headRefName":"BRANCH"}"#;
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncase \"$2\" in\n  list) printf '[%s]' '{pr}' ;;\n  view) printf '%s' '{pr}' ;;\nesac\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let remote = |args: &[&str]| {
        jkb(None)
            .args(args)
            .current_dir(&f.repo)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env("HOSTNAME", "container")
            .env("PATH", &path)
            .env_remove("JKB_DB")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .output()
            .unwrap()
    };
    let uid = f.add_task("merged elsewhere");
    let opened = remote(&["--json", "task", "work", &uid]);
    assert!(opened.status.success(), "{opened:?}");
    let closed = remote(&["--json", "task", "close-merged"]);
    assert!(closed.status.success(), "{closed:?}");
    let v: serde_json::Value = serde_json::from_slice(&closed.stdout).unwrap();
    assert_eq!(v["closed"][0]["uid"], uid.as_str(), "{v}");
    assert_eq!(v["closed"][0]["pr"], 45, "{v}");
    assert_eq!(f.status_of(&uid), "done");
}

/// **`close-merged` does not ask `gh` again about a branch it said has no pull request until the
/// branch moves on the remote** — through the real `jkb` and git, with a stub `gh` that logs every
/// question. The `post-merge` hook runs this on every `git pull`.
#[test]
fn close_merged_asks_gh_again_only_when_the_branch_moves_on_the_remote() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::new();
    let bin = f.home.path().join("stub-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = f.home.path().join("gh.log");
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$2\" in\n  list) printf '[]' ;;\nesac\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    // Without an `origin` nothing is kept: no tracking ref could ever move the key.
    let uid = f.add_task("in flight, no pull request");
    let s = f.work(&uid);
    let branch = s["branch"].as_str().unwrap().to_owned();
    let asked = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("pr list"))
            .count()
    };
    let close = || {
        let out = f
            .jkb()
            .env("PATH", &path)
            .args(["--json", "task", "close-merged"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["held"][0]["uid"], uid.as_str(), "{v}");
        v["held"][0]["reason"].as_str().unwrap().to_owned()
    };
    close();
    close();
    assert_eq!(asked(), 2, "with no `origin`, every run asks");
    let origin = f.home.path().join("origin.git");
    git(&f.repo, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git(
        &f.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    close();
    assert_eq!(asked(), 3);
    let why = close();
    assert_eq!(asked(), 3, "asked again with nothing moved: {why}");
    assert!(why.contains("when last asked"), "{why}");

    // Pushed: the remote-tracking ref appears, so the question is a new one.
    let tip = git(&f.repo, &["rev-parse", &branch]);
    git(
        &f.repo,
        &[
            "update-ref",
            &format!("refs/remotes/origin/{branch}"),
            tip.trim(),
        ],
    );
    close();
    assert_eq!(asked(), 4);
    close();
    assert_eq!(asked(), 4, "and is then answered");
    assert_eq!(f.status_of(&uid), "in_progress");
}

/// `--no-review` is refused **before** anything moves, whatever credential the client presents: a
/// terminal in the dev container holds the container credential (a coordinator), not a ticket, and
/// keying the check on a ticket in the environment let it graft and run the gate before its waiver
/// was refused — landed, and not marked landed. The switches travel in `task.land_check`, so the
/// daemon's dispatch refuses them, naming each.
#[test]
fn a_waiver_is_refused_before_anything_moves_to_a_container_terminal() {
    use std::io::BufRead as _;
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let f = Fixture::new();
    let uid = f.add_task("to land");
    let s = f.work(&uid);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );
    let before = git(&f.repo, &["rev-parse", "main"]);
    f.jkb()
        .env("HOME", f.home.path())
        .args(["role", "rotate-container", "--write"])
        .assert()
        .success();
    let token = f.home.path().join("daemon/token");
    let mut serve = jkb(Some(&f.db));
    serve
        .args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
        .arg(&token)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = serve.spawn().unwrap();
    let banner = std::io::BufReader::new(child.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let _daemon = Kill(child);
    let url = banner
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap()
        .to_owned();
    jkb(None)
        .current_dir(&f.repo)
        .env("HOME", f.home.path())
        .env("JKB_REMOTE", &url)
        .args(["task", "land", &uid, "--no-gate", "--no-review"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "`task.land_check` refused: --no-gate, --no-review are the operator's alone",
        ));
    assert_eq!(
        git(&f.repo, &["rev-parse", "main"]),
        before,
        "nothing moved"
    );
}

/// `docs/` generated from designs (D55.5–6), against a real checkout — the export writes into it
/// and the checks read it back, so this lives with the real-repo fixture.
///
/// `--check` is database-free (D55.6, amended): it fails on a hand-edited generated file — its body
/// no longer the one its header hashed — and on a damaged header, and passes a hand-written doc.
/// `--check --against-db` also fails on a design that moved on since its export, a stale copy, and
/// a doc target with no file, none of which a file alone can show.
#[test]
#[allow(clippy::too_many_lines)] // one export lifecycle, read top to bottom
fn a_hand_edited_generated_doc_fails_the_export_check() {
    let f = Fixture::new();
    let json = |args: &[&str]| -> serde_json::Value {
        let out = f.jkb().arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let check = || f.jkb().args(["design", "export", "--check"]).assert();
    let against_db = || {
        f.jkb()
            .args([
                "design",
                "export",
                "--check",
                "--against-db",
                "--repo",
                "proj",
            ])
            .assert()
    };
    let body = "# Draft heading\n## D1\nDecided.\n";
    let mount = |ns: &str, dir: &Path| {
        f.jkb()
            .args(["mount", "create", ns, dir.to_str().unwrap()])
            .assert()
            .success();
    };
    let uid = json(&[
        "design", "create", "Export", "--repo", "proj", "--body", body,
    ])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let version = || {
        json(&["design", "cat", &uid])["version"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let span = json(&[
        "design",
        "span",
        &uid,
        "--base",
        &version(),
        "--find",
        "## D1\nDecided.\n",
    ])["span"]
        .as_str()
        .unwrap()
        .to_owned();
    f.jkb()
        .args(["design", "approve", &span, "--base", &version()])
        .assert()
        .success();

    // Nothing generated yet: the check passes, and a hand-written doc is never its business.
    std::fs::create_dir_all(f.repo.join("docs")).unwrap();
    std::fs::write(f.repo.join("docs/hand.md"), "# Hand-written\n").unwrap();
    check()
        .success()
        .stdout(predicate::str::contains("0 generated"));

    // A checkout in no mounted repo is refused: which repo's designs belong in it is not known,
    // and `--repo` cannot say so on its behalf.
    f.jkb()
        .args([
            "design",
            "export",
            &uid,
            "--to",
            "docs/export.md",
            "--repo",
            "proj",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no mounted repo"));
    mount("repos/proj", &f.repo);

    // `--to` from a subdirectory is resolved against it, and recorded as repo-relative.
    std::fs::create_dir_all(f.repo.join("sub")).unwrap();
    f.jkb()
        .current_dir(f.repo.join("sub"))
        .args([
            "design",
            "export",
            &uid,
            "--to",
            "../docs/export.md",
            "--repo",
            "proj",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("wrote"));
    let path = f.repo.join("docs/export.md");
    let file = std::fs::read_to_string(&path).unwrap();
    let approved = "## D1\nDecided.\n";
    assert_eq!(
        file,
        format!(
            "<!-- generated from jkb design {uid}, edit there (version {}, blake3 {}) -->\n{approved}",
            version(),
            jkb_core::design::export::body_hash(approved)
        ),
        "the approved text alone, under the header that hashes it"
    );
    let listed = json(&["design", "ls", "--repo", "proj"]);
    assert_eq!(listed[0]["doc_target"], "docs/export.md");
    check()
        .success()
        .stdout(predicate::str::contains("1 generated"));
    against_db().success();

    // Edited by hand: both checks fail, naming the file and the design.
    std::fs::write(&path, format!("{file}A line nobody approved.\n")).unwrap();
    for failed in [check(), against_db()] {
        failed
            .failure()
            .stderr(predicate::str::contains("docs/export.md"))
            .stderr(predicate::str::contains(uid.as_str()))
            .stderr(predicate::str::contains("edited by hand"));
    }
    // Re-exporting (the target is remembered) puts the render back.
    f.jkb()
        .args(["design", "export", &uid, "--repo", "proj"])
        .assert()
        .success();
    check().success();

    // A PROPOSED edit is a new version but not new approved text: neither check fails, so a
    // design's unapproved drafting never reddens another branch's gate.
    f.jkb()
        .args(["design", "edit", &uid, "--base", &version()])
        .args(["--insert-after", "Draft heading", "--text", " (new)"])
        .assert()
        .success();
    check().success();
    against_db().success();
    // An edit inside the approved span is a pending change: the export keeps the approved words,
    // so neither check fails until the change is approved (D53.5). Approved, the design moved on.
    // The file alone cannot show that; the database check does, until `--all` re-renders.
    f.jkb()
        .args(["design", "edit", &uid, "--base", &version()])
        .args(["--insert-after", "Decided", "--text", " maybe"])
        .assert()
        .success();
    check().success();
    against_db().success();
    f.jkb()
        .args(["design", "approve", &span, "--base", &version()])
        .assert()
        .success();
    check().success();
    against_db()
        .failure()
        .stderr(predicate::str::contains("moved on"));
    f.jkb()
        .args(["design", "export", "--all", "--repo", "proj"])
        .assert()
        .success();
    against_db().success();
    assert_eq!(
        std::fs::read_to_string(f.repo.join("docs/hand.md")).unwrap(),
        "# Hand-written\n",
        "a hand-written doc is never touched"
    );

    // A generated file the design does not export to is stale: intact, so only the database can
    // say so.
    std::fs::copy(&path, f.repo.join("docs/copy.md")).unwrap();
    check().success();
    against_db()
        .failure()
        .stderr(predicate::str::contains("docs/copy.md"));
    std::fs::remove_file(f.repo.join("docs/copy.md")).unwrap();

    // A header damaged by hand is not silently taken for a hand-written file.
    let generated = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("\u{feff}{generated}")).unwrap();
    check()
        .failure()
        .stderr(predicate::str::contains("docs/export.md"));
    std::fs::write(&path, &generated).unwrap();

    // A design of another repo is exported only into its own checkout; a copy of its export put
    // here is a stray the database check names.
    let other = json(&[
        "design",
        "create",
        "Other",
        "--repo",
        "other",
        "--body",
        "Elsewhere.\n",
    ])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    f.jkb()
        .args(["design", "export", &other, "--to", "docs/other.md"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("of repo other"));
    // ...and `--repo` cannot claim this checkout is another repo: it may only agree.
    f.jkb()
        .args(["design", "export", &uid, "--repo", "other"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--repo other, but this checkout is repo proj",
        ));
    assert!(!f.repo.join("docs/other.md").exists());
    let elsewhere = f.home.path().join("other");
    std::fs::create_dir_all(&elsewhere).unwrap();
    git(&elsewhere, &["init", "-q", "-b", "main"]);
    mount("repos/other", &elsewhere);
    f.jkb()
        .current_dir(&elsewhere)
        .args([
            "design",
            "export",
            &other,
            "--to",
            "docs/other.md",
            "--repo",
            "other",
        ])
        .assert()
        .success();
    std::fs::copy(
        elsewhere.join("docs/other.md"),
        f.repo.join("docs/stray.md"),
    )
    .unwrap();
    check().success();
    against_db()
        .failure()
        .stderr(predicate::str::contains("docs/stray.md"))
        .stderr(predicate::str::contains("stray export"));
    std::fs::remove_file(f.repo.join("docs/stray.md")).unwrap();

    // A directory mounted as another repo inside this checkout cannot export into it either.
    mount("repos/inner", &f.repo.join("sub"));
    f.jkb()
        .current_dir(f.repo.join("sub"))
        .args(["design", "export", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "the current directory is in repo inner",
        ));

    // The design's doc target with no file: the database check reports it.
    std::fs::remove_file(&path).unwrap();
    check().success();
    against_db()
        .failure()
        .stderr(predicate::str::contains("docs/export.md"))
        .stderr(predicate::str::contains("does not exist"));
}

/// A retired design keeps its generated file: `export --all` reports it skipped rather than writing
/// it, and `--check --against-db` names the file as a retired design's until it is removed. `ls`
/// leaves it out, `ls --retired` lists it, and `restore` brings it back.
#[test]
#[allow(clippy::too_many_lines)] // one retire lifecycle, read top to bottom
fn a_retired_designs_file_is_skipped_by_export_all_and_named_by_the_database_check() {
    let f = Fixture::new();
    let json = |args: &[&str]| -> serde_json::Value {
        let out = f.jkb().arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let against_db = || {
        f.jkb()
            .args(["design", "export", "--check", "--against-db"])
            .assert()
    };
    f.jkb()
        .args(["mount", "create", "repos/proj", f.repo.to_str().unwrap()])
        .assert()
        .success();
    let uid = json(&[
        "design",
        "create",
        "Gone",
        "--repo",
        "proj",
        "--body",
        "Decided.\n",
    ])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let version = || {
        json(&["design", "cat", &uid])["version"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let span = json(&[
        "design",
        "span",
        &uid,
        "--base",
        &version(),
        "--find",
        "Decided.\n",
    ])["span"]
        .as_str()
        .unwrap()
        .to_owned();
    f.jkb()
        .args(["design", "approve", &span, "--base", &version()])
        .assert()
        .success();
    f.jkb()
        .args(["design", "export", &uid, "--to", "docs/gone.md"])
        .assert()
        .success();
    against_db().success();

    f.jkb()
        .args(["design", "retire", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("retired {uid}")))
        .stdout(predicate::str::contains("git rm"));
    let uids = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|d| d["uid"].as_str().unwrap().to_owned())
            .collect()
    };
    assert!(uids(&json(&["design", "ls", "--repo", "proj"])).is_empty());
    let retired = json(&["design", "ls", "--repo", "proj", "--retired"]);
    assert_eq!(uids(&retired), vec![uid.clone()]);
    assert_eq!(retired[0]["retired"], true);

    // `--all` writes nothing for it, and says so.
    let path = f.repo.join("docs/gone.md");
    let before = std::fs::read_to_string(&path).unwrap();
    f.jkb()
        .args(["design", "export", "--all"])
        .assert()
        .success()
        .stdout(predicate::str::contains("skipped"))
        .stdout(predicate::str::contains("docs/gone.md"))
        .stdout(predicate::str::contains(uid.as_str()));
    let skipped = json(&["design", "export", "--all"]);
    assert_eq!(skipped[0]["skipped"], "retired", "{skipped}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    // The database check names the file as the retired design's, until it is removed.
    against_db()
        .failure()
        .stderr(predicate::str::contains("docs/gone.md"))
        .stderr(predicate::str::contains("retired"))
        .stderr(predicate::str::contains("git rm"));
    std::fs::remove_file(&path).unwrap();
    against_db().success();
    // Exporting it by name says to restore it first.
    f.jkb()
        .args(["design", "export", &uid])
        .assert()
        .failure()
        .stderr(predicate::str::contains("retired"));

    // Restored, it is listed again and its missing file is a problem once more.
    f.jkb()
        .args(["design", "restore", &uid])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("restored {uid}")));
    assert_eq!(
        uids(&json(&["design", "ls", "--repo", "proj"])),
        vec![uid.clone()]
    );
    against_db()
        .failure()
        .stderr(predicate::str::contains("does not exist"));
}

/// `jkb design export --check` opens no database and reaches no daemon (D55.6, amended), so
/// `scripts/check.sh` and CI run it on any machine. Here the database it would open is in a
/// directory that does not exist, and remote mode names a port nothing listens on: the check still
/// passes, and creates neither the database nor anything under `HOME`.
#[test]
fn the_export_check_opens_no_database_and_reaches_no_daemon() {
    let f = Fixture::new();
    std::fs::create_dir_all(f.repo.join("docs")).unwrap();
    let body = "Approved.\n";
    let hash = jkb_core::design::export::body_hash(body);
    let generated = format!(
        "<!-- generated from jkb design design:x-1, edit there (version 1.AA, blake3 {hash}) -->\n{body}"
    );
    std::fs::write(f.repo.join("docs/gen.md"), &generated).unwrap();
    let nowhere = f.home.path().join("no-such-dir");
    let home = f.home.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let run = || {
        let mut cmd = jkb(None);
        cmd.current_dir(&f.repo)
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("JKB_DB", nowhere.join("jkb.db"))
            .env("JKB_REMOTE", "127.0.0.1:9")
            .args(["design", "export", "--check"]);
        cmd.assert()
    };
    // What `actions/checkout` writes into every CI checkout, and what jkb's audited git refuses:
    // the check finds the checkout without running git at all.
    git(
        &f.repo,
        &[
            "config",
            "--local",
            "http.https://github.com/.extraheader",
            "AUTHORIZATION: basic eDp5",
        ],
    );
    run()
        .success()
        .stdout(predicate::str::contains("1 generated"));
    // A linked worktree (whose `.git` is a file) is its own checkout, with its own docs/.
    git(&f.repo, &["add", "-A"]);
    git(&f.repo, &["commit", "-qm", "docs"]);
    let linked = f.home.path().join("linked");
    git(
        &f.repo,
        &["worktree", "add", "-q", linked.to_str().unwrap()],
    );
    std::fs::write(linked.join("docs/gen.md"), format!("{generated}edited\n")).unwrap();
    {
        let mut cmd = jkb(None);
        cmd.current_dir(linked.join("docs"))
            .env("HOME", &home)
            .env("JKB_DB", nowhere.join("jkb.db"))
            .args(["design", "export", "--check"]);
        cmd.assert()
            .failure()
            .stderr(predicate::str::contains("docs/gen.md"));
    }
    run().success();
    // A generated file re-saved in another encoding is still generated, and reported.
    let mut latin1 = generated.clone().into_bytes();
    latin1.extend_from_slice(b"caf\xe9\n");
    std::fs::write(f.repo.join("docs/latin1.md"), latin1).unwrap();
    run()
        .failure()
        .stderr(predicate::str::contains("docs/latin1.md"))
        .stderr(predicate::str::contains("not UTF-8"));
    std::fs::remove_file(f.repo.join("docs/latin1.md")).unwrap();
    // And it still judges the file: a hand edit fails it, with no database anywhere.
    std::fs::write(f.repo.join("docs/gen.md"), format!("{generated}more\n")).unwrap();
    run()
        .failure()
        .stderr(predicate::str::contains("design:x-1"));
    assert!(!nowhere.exists(), "no database was created");
    assert_eq!(
        std::fs::read_dir(&home).unwrap().count(),
        0,
        "nothing was written under HOME (no commands install, no store)"
    );
}

/// `jkb design history` flags a nested design so the parent's export leaves it out, `ls` says so,
/// and `--off` puts it back; `jkb design ls` shows each exported design's words against its budget.
#[test]
fn a_history_design_leaves_its_parents_export_and_ls_shows_the_budget() {
    let f = Fixture::new();
    let json = |args: &[&str]| -> serde_json::Value {
        let out = f.jkb().arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    f.jkb()
        .args(["mount", "create", "repos/proj", f.repo.to_str().unwrap()])
        .assert()
        .success();
    let approved = |title: &str, body: &str| -> String {
        let uid = json(&["design", "create", title, "--repo", "proj", "--body", body])["uid"]
            .as_str()
            .unwrap()
            .to_owned();
        let version = || {
            json(&["design", "cat", &uid])["version"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let span = json(&["design", "span", &uid, "--base", &version(), "--find", body])["span"]
            .as_str()
            .unwrap()
            .to_owned();
        f.jkb()
            .args(["design", "approve", &span, "--base", &version()])
            .assert()
            .success();
        uid
    };
    let parent = approved("Record", "Current decision.\n");
    let old = approved("History", "Old diagnosis.\n");
    f.jkb()
        .args(["design", "mv", &old, "--under", &parent])
        .assert()
        .success();
    f.jkb()
        .args(["design", "export", &parent, "--to", "docs/record.md"])
        .assert()
        .success();
    let path = f.repo.join("docs/record.md");
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("Old diagnosis."));
    f.jkb()
        .args(["design", "ls", "--repo", "proj"])
        .assert()
        .success()
        .stdout(predicate::str::contains("4/7500 words"));

    f.jkb()
        .args(["design", "history", &old])
        .assert()
        .success()
        .stdout(predicate::str::contains("history"));
    let row = json(&["design", "ls", "--repo", "proj"])
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["uid"] == old.as_str())
        .cloned()
        .unwrap();
    assert_eq!(row["history"], true, "{row}");
    f.jkb()
        .args(["design", "ls", "--repo", "proj"])
        .assert()
        .success()
        .stdout(predicate::str::contains("history (not exported)"))
        .stdout(predicate::str::contains("2/7500 words"));
    f.jkb()
        .args(["design", "export", "--all"])
        .assert()
        .success();
    let lean = std::fs::read_to_string(&path).unwrap();
    assert!(lean.contains("Current decision."), "{lean}");
    assert!(!lean.contains("Old diagnosis."), "{lean}");
    f.jkb()
        .args(["design", "export", "--check", "--against-db"])
        .assert()
        .success();

    f.jkb()
        .args(["design", "history", &old, "--off"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not history"));
    f.jkb()
        .args(["design", "export", "--all"])
        .assert()
        .success();
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("Old diagnosis."));
}

/// A generated file over its word budget fails `--check`, which names its words, the budget and by
/// how much — with no database anywhere, like the hash check.
#[test]
fn an_export_over_budget_fails_check_naming_its_words() {
    let f = Fixture::new();
    std::fs::create_dir_all(f.repo.join("docs")).unwrap();
    let budget = jkb_core::design::export::EXPORT_WORD_BUDGET;
    let generated = |words: usize| {
        let body = format!("{}\n", vec!["w"; words].join(" "));
        let hash = jkb_core::design::export::body_hash(&body);
        format!(
            "<!-- generated from jkb design design:x-1, edit there (version 1.AA, blake3 {hash}) -->\n{body}"
        )
    };
    let nowhere = f.home.path().join("no-such-dir");
    let run = || {
        let mut cmd = jkb(None);
        cmd.current_dir(&f.repo)
            .env("JKB_DB", nowhere.join("jkb.db"))
            .env("JKB_REMOTE", "127.0.0.1:9")
            .args(["design", "export", "--check"]);
        cmd.assert()
    };
    std::fs::write(f.repo.join("docs/big.md"), generated(budget)).unwrap();
    run().success();
    std::fs::write(f.repo.join("docs/big.md"), generated(budget + 1)).unwrap();
    run().failure().stderr(predicate::str::contains(format!(
        "docs/big.md: {} words, budget {budget}, over by 1",
        budget + 1
    )));
    assert!(!nowhere.exists(), "no database was created");
}

/// A generated page out of the page shape fails `--check`, which names the file and the page —
/// with no database anywhere, like the hash and budget checks — and a page in shape passes.
#[test]
fn export_check_reports_structure_without_a_database() {
    let f = Fixture::new();
    std::fs::create_dir_all(f.repo.join("docs")).unwrap();
    let generated = |body: &str| {
        let hash = jkb_core::design::export::body_hash(body);
        format!(
            "<!-- generated from jkb design design:x-1, edit there (version 1.AA, blake3 {hash}) -->\n{body}"
        )
    };
    let nowhere = f.home.path().join("no-such-dir");
    let run = |json: bool| {
        let mut cmd = jkb(None);
        cmd.current_dir(&f.repo)
            .env("JKB_DB", nowhere.join("jkb.db"))
            .env("JKB_REMOTE", "127.0.0.1:9");
        if json {
            cmd.arg("--json");
        }
        cmd.args(["design", "export", "--check"]);
        cmd.assert()
    };
    let good = "# Rec\n\nWhat it covers.\n\n## Page\n\nWhat it is.\n\n### A rule\n\nThe rule.\n";
    std::fs::write(f.repo.join("docs/shape.md"), generated(good)).unwrap();
    run(false).success();
    let bad = "# Rec\n\nWhat it covers.\n\n## Bad page\n\n### A rule\n\nNo lead.\n\n### Open questions\n\n- Q1.\n";
    std::fs::write(f.repo.join("docs/shape.md"), generated(bad)).unwrap();
    run(false)
        .failure()
        .stderr(predicate::str::contains(
            "docs/shape.md › Bad page: has no lead",
        ))
        .stderr(predicate::str::contains(
            "docs/shape.md › Bad page: `### Open questions` is a tech spec's section",
        ));
    let out = run(true).failure().get_output().stdout.clone();
    let report: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert!(
        report["drift"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.as_str().unwrap().contains("› Bad page: has no lead")),
        "{report}"
    );
    assert!(!nowhere.exists(), "no database was created");
}

/// An export writes a page out of shape anyway — an approval is never blocked by shape — warns of
/// each problem, and lists them under the file's `structure` in `--json`; `--check` then fails.
#[test]
fn an_export_out_of_shape_is_written_with_warnings() {
    let f = Fixture::new();
    let json = |args: &[&str]| -> serde_json::Value {
        let out = f.jkb().arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    f.jkb()
        .args(["mount", "create", "repos/proj", f.repo.to_str().unwrap()])
        .assert()
        .success();
    let body = "# Rec\n\nWhat it covers.\n\n## Bad page\n\n### A rule\n\nNo lead.\n";
    let uid = json(&["design", "create", "Rec", "--repo", "proj", "--body", body])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let version = || {
        json(&["design", "cat", &uid])["version"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let span = json(&["design", "span", &uid, "--base", &version(), "--find", body])["span"]
        .as_str()
        .unwrap()
        .to_owned();
    f.jkb()
        .args(["design", "approve", &span, "--base", &version()])
        .assert()
        .success();
    f.jkb()
        .args(["design", "export", &uid, "--to", "docs/rec.md"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "warning: docs/rec.md › Bad page: has no lead",
        ));
    assert!(std::fs::read_to_string(f.repo.join("docs/rec.md"))
        .unwrap()
        .contains("No lead."));
    let done = json(&["design", "export", &uid]);
    let structure = done[0]["structure"].as_array().unwrap();
    assert_eq!(structure.len(), 1, "{done}");
    assert!(
        structure[0]
            .as_str()
            .unwrap()
            .contains("› Bad page: has no lead"),
        "{done}"
    );
    f.jkb()
        .args(["design", "export", "--check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("› Bad page: has no lead"));
}

/// Sources (D55.5): each recorded, repo-relative, with the blake3 of its content, in the design's
/// listing.
#[test]
fn a_design_records_its_sources_with_their_blake3() {
    let f = Fixture::new();
    let json = |args: &[&str]| -> serde_json::Value {
        let out = f.jkb().arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let uid = json(&["design", "create", "Sources", "--repo", "proj"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    f.jkb()
        .args(["mount", "create", "repos/proj", f.repo.to_str().unwrap()])
        .assert()
        .success();
    // Another repo's design cannot take this checkout's files as its sources.
    let other = json(&["design", "create", "Other", "--repo", "other"])["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    f.jkb()
        .args(["design", "source", &other, "README.md"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("of repo other"));
    assert_eq!(
        json(&["design", "ls", "--repo", "other"])[0]["sources"],
        serde_json::json!([])
    );
    std::fs::create_dir_all(f.repo.join("sub")).unwrap();
    let out = f
        .jkb()
        .current_dir(f.repo.join("sub"))
        .args(["--json", "design", "source", &uid, "../README.md"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let design: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(design["sources"][0]["path"], "README.md");
    assert_eq!(
        design["sources"][0]["blake3"],
        jkb_core::blob::hash_bytes(b"base\n")
    );
    let listed = json(&["design", "ls", "--repo", "proj"]);
    assert_eq!(listed[0]["sources"][0]["path"], "README.md");
}

/// A design whose doc target another design of its repo shares cannot be rendered — but it can
/// still be pointed elsewhere with `export --to` (the remedy the refusal names) and given sources:
/// neither asks `design.export` for the design's repo.
#[test]
fn a_shared_doc_target_is_cleared_by_export_to() {
    let f = Fixture::new();
    let json = |args: &[&str]| -> serde_json::Value {
        let out = f.jkb().arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    f.jkb()
        .args(["mount", "create", "repos/proj", f.repo.to_str().unwrap()])
        .assert()
        .success();
    let create = |repo: &str, title: &str| -> String {
        json(&["design", "create", title, "--repo", repo])["uid"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let a = create("proj", "A");
    let b = create("web", "B");
    f.jkb()
        .args(["design", "export", &a, "--to", "docs/a.md"])
        .assert()
        .success();
    // B targets the same path in its own repo, then moves into proj: a collision no target write
    // made, so nothing refused it.
    let elsewhere = f.home.path().join("web");
    std::fs::create_dir_all(&elsewhere).unwrap();
    git(&elsewhere, &["init", "-q", "-b", "main"]);
    f.jkb()
        .args(["mount", "create", "repos/web", elsewhere.to_str().unwrap()])
        .assert()
        .success();
    f.jkb()
        .current_dir(&elsewhere)
        .args(["design", "export", &b, "--to", "docs/a.md"])
        .assert()
        .success();
    f.jkb()
        .args(["ns", "mv", "designs/web", "designs/proj/web"])
        .assert()
        .success();
    f.jkb()
        .args(["design", "export", &a])
        .assert()
        .failure()
        .stderr(predicate::str::contains("both export to `docs/a.md`"));
    // Sources can still be recorded on the shared design...
    f.jkb()
        .args(["design", "source", &b, "README.md"])
        .assert()
        .success();
    // ...and `--to` clears the collision, after which both export.
    f.jkb()
        .args(["design", "export", &b, "--to", "docs/b.md"])
        .assert()
        .success();
    f.jkb().args(["design", "export", &a]).assert().success();
    f.jkb()
        .args(["design", "export", "--all"])
        .assert()
        .success()
        .stdout(predicate::str::contains("docs/b.md"));
    assert!(f.repo.join("docs/a.md").exists() && f.repo.join("docs/b.md").exists());
}

/// `jkb task landed` where **every** task on the branch is refused records nothing, and says so:
/// a non-zero exit, no `recorded:` line, and a message about the refusals rather than one blaming
/// the caller's permission — the refusal here has nothing to do with who is asking.
///
/// Through the daemon, because in-process the CLI is the operator and nothing refuses it. The
/// refusal is the task's own: it is filed outside the directories the daemon serves, which no
/// role can change. Without the `refused < uids.len()` guard this run exits zero having recorded
/// nothing.
#[test]
fn a_landing_whose_every_task_is_refused_fails_and_records_nothing() {
    let f = Fixture::new();
    git(&f.repo, &["checkout", "-qb", "batch"]);
    let filed = f.add_task("filed elsewhere");
    for tag in ["branch=task/refused", "repo=proj"] {
        f.jkb()
            .args(["task", "tag", "set", &filed, tag])
            .assert()
            .success();
    }
    f.jkb()
        .args(["task", "set", &filed, "--status", "in_progress"])
        .assert()
        .success();
    bind_outside(&f, &filed);
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);

    let out = jkb(None)
        .args(["task", "landed", "task/refused", "--onto", "batch"])
        .current_dir(&f.repo)
        .env("JKB_REMOTE", &url)
        .env("JKB_REMOTE_TOKEN_FILE", &token)
        .env("HOSTNAME", "container")
        .env_remove("JKB_DB")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "every task was refused and the run still succeeded: {stdout}{stderr}"
    );
    assert!(
        !stdout.contains("recorded:"),
        "reported a landing it did not record: {stdout}"
    );
    assert!(
        stderr.contains(&format!("{filed} not closed")),
        "the refused task's own reason is missing: {stderr}"
    );
    assert!(
        stderr.contains("every one of its tasks was refused"),
        "the failure does not say why nothing was recorded: {stderr}"
    );
    assert!(
        !stderr.contains("this caller may land none"),
        "the failure blames the caller for a refusal that is about the task: {stderr}"
    );
    assert_eq!(f.status_of(&filed), "in_progress", "nothing closed it");
}

/// `close-merged` holds a task whose history names no branch with the reason it actually has, and
/// a remedy that addresses it — two causes, two sentences.
///
/// A task started before the transition log existed carries a `branch=` facet and nothing in its
/// history. The one sentence both used to get said *no branch recorded* — false for it — and
/// pointed at `jkb task pr`, which does not touch the cause. Seen live on the first post-merge run
/// after the transition log landed, on four such tasks.
#[test]
fn close_merged_tells_a_task_with_no_branch_from_one_whose_session_predates_the_log() {
    let f = Fixture::new();
    let bare = f.add_task("never started");
    let legacy = f.add_task("started under an older jkb");
    // Planted straight through the tag repo, as the older binary left them: a location facet and
    // no transition naming it.
    let db = f.db.to_str().unwrap().to_owned();
    let store = jkb_core::Db::open(&db).unwrap();
    let ids = store
        .read({
            let uids = [bare.clone(), legacy.clone()];
            move |conn| {
                uids.iter()
                    .map(|u| jkb_core::item::id_for_uid(conn, u).map(Option::unwrap))
                    .collect::<Result<Vec<_>, _>>()
            }
        })
        .unwrap();
    let (bare_id, legacy_id) = (ids[0], ids[1]);
    store
        .write_txn("t", move |conn, meta| {
            jkb_core::tag::apply(conn, meta, bare_id, "repo", "proj")?;
            jkb_core::tag::apply(conn, meta, legacy_id, "repo", "proj")?;
            jkb_core::tag::apply(conn, meta, legacy_id, "branch", "task/old-session")
        })
        .unwrap();
    drop(store);

    let held = |f: &Fixture| -> std::collections::BTreeMap<String, String> {
        let out = f
            .jkb()
            .args(["task", "close-merged", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "close-merged: {out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["held"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["uid"].as_str().unwrap().to_owned(),
                    h["reason"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect()
    };
    let reasons = held(&f);

    let bare_why = &reasons[&bare];
    assert!(
        bare_why.contains("records no branch") && bare_why.contains("jkb task pr"),
        "{bare_why}"
    );
    assert!(!bare_why.contains("jkb task work"), "{bare_why}");

    let legacy_why = &reasons[&legacy];
    assert!(
        !legacy_why.contains("records no branch"),
        "a task with a `branch=` facet was told it records no branch: {legacy_why}"
    );
    assert!(
        legacy_why.contains("task/old-session")
            && legacy_why.contains(&format!("jkb task work {legacy} --onto")),
        "{legacy_why}"
    );
    assert!(
        !legacy_why.contains("jkb task pr"),
        "the remedy points at a verb that does not address the cause: {legacy_why}"
    );

    // The remedy it names is the one that works: once a session records where the work lands, the
    // pull request is looked up from its branch, and the hold — whatever it now is — is no longer
    // this one.
    git(&f.repo, &["branch", "batch"]);
    f.work_onto(&legacy, "batch");
    let after = held(&f);
    assert!(
        after
            .get(&legacy)
            .is_none_or(|why| !why.contains("no session in its history")),
        "the named remedy did not clear the cause: {after:?}"
    );
}

/// `jkb task landed --check` is the merge queue's question before it grafts: does a clean review of
/// exactly the branch's head stand behind every open task on it. It records nothing either way, and
/// commits made after the review are a head no reviewer approved.
#[test]
fn landed_check_asks_for_a_clean_review_of_the_head_and_records_nothing() {
    let f = Fixture::new();
    let (uid, _) = a_group_branch_tagged_after_its_work(&f);
    let check = || {
        f.jkb()
            .args([
                "task",
                "landed",
                "swarm-task/group",
                "--onto",
                "integration",
            ])
            .arg("--check")
            .assert()
    };
    check()
        .failure()
        .stderr(predicate::str::contains("No review has been recorded"));
    assert_eq!(f.status_of(&uid), "in_progress", "a check records nothing");

    let nit = f.add_finding("reviews/clean", "a nit");
    f.jkb()
        .args(["--global", "task", "set", &nit, "--priority", "3"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "review", "record", "--branch", "swarm-task/group"])
        .args(["--findings", "reviews/clean"])
        .assert()
        .success();
    check().success();
    assert_ne!(f.status_of(&uid), "done", "a check records nothing");

    let reviewed = git(&f.repo, &["rev-parse", "swarm-task/group"]);
    git(&f.repo, &["checkout", "-q", "swarm-task/group"]);
    commit_in(&f.repo, "more.txt", "more\n", "after the review");
    git(&f.repo, &["checkout", "-q", "main"]);
    check().failure().stderr(predicate::str::contains(
        "no reviewer saw the commits since",
    ));
    // The queue pins the commit it read: the reviewed one still passes, whatever the tip is now.
    f.jkb()
        .args([
            "task",
            "landed",
            "swarm-task/group",
            "--onto",
            "integration",
        ])
        .args(["--head", reviewed.trim(), "--check"])
        .assert()
        .success();
    f.jkb()
        .args([
            "task",
            "landed",
            "swarm-task/group",
            "--onto",
            "integration",
        ])
        .args(["--head", "abc", "--check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("full commit id"));
}

/// `review record --sha` records the full object id an abbreviation names, so the land gate — which
/// compares whole ids — passes the head it abbreviated; and it refuses an id no commit has, an
/// ambiguous one, a hex word that is a ref name here, and an annotated tag's own id, recording
/// nothing for any of them.
#[test]
fn review_record_resolves_a_short_sha_to_the_full_id() {
    let f = Fixture::new();
    let (uid, _) = a_group_branch_tagged_after_its_work(&f);
    let nit = f.add_finding("reviews/clean", "a nit");
    f.jkb()
        .args(["--global", "task", "set", &nit, "--priority", "3"])
        .assert()
        .success();
    let record = |sha: &str| {
        f.jkb()
            .args(["task", "review", "record", "--branch", "swarm-task/group"])
            .args(["--findings", "reviews/clean", "--sha", sha])
            .assert()
    };
    let head = git(&f.repo, &["rev-parse", "swarm-task/group"])
        .trim()
        .to_owned();

    record("0000000000")
        .failure()
        .stderr(predicate::str::contains("names no commit"));
    record("not-hex")
        .failure()
        .stderr(predicate::str::contains("not a commit id"));
    // A hex word that is a branch name resolves to that branch, not to an id beginning with it.
    git(&f.repo, &["branch", "beefcafe", "main"]);
    record("beefcafe")
        .failure()
        .stderr(predicate::str::contains("names a ref"));
    // An annotated tag's own id peels to the commit it tags, whose id does not begin with it: named
    // as a tag, not as a ref. A hex word naming an annotated tag is still a ref name.
    git(&f.repo, &["tag", "-a", "deadbeef", "-m", "a tag", "main"]);
    let tag = git(&f.repo, &["rev-parse", "refs/tags/deadbeef"])
        .trim()
        .to_owned();
    record(&tag[..12])
        .failure()
        .stderr(predicate::str::contains("the id of an annotated tag"));
    record("deadbeef")
        .failure()
        .stderr(predicate::str::contains("names a ref"));
    // Two commits sharing a prefix: make commits until two ids share their first four hex digits.
    let ambiguous = {
        let mut seen = std::collections::HashSet::new();
        let mut n = 0;
        loop {
            n += 1;
            let id = git(
                &f.repo,
                &["commit-tree", "main^{tree}", "-m", &format!("c{n}")],
            );
            let prefix = id[..4].to_owned();
            if !seen.insert(prefix.clone()) {
                break prefix;
            }
        }
    };
    record(&ambiguous)
        .failure()
        .stderr(predicate::str::contains("is ambiguous"));
    assert_eq!(
        f.status_of(&uid),
        "in_progress",
        "a refusal records nothing"
    );

    record(&head[..8])
        .success()
        .stdout(predicate::str::contains(format!("swarm-task/group@{head}")));
    f.jkb()
        .args([
            "task",
            "landed",
            "swarm-task/group",
            "--onto",
            "integration",
        ])
        .args(["--head", &head, "--check"])
        .assert()
        .success();
}

/// Make `uid` loose — its container and `parent_of` edge removed — as a build from before every
/// task was filed under a plan step could leave it. Every creator and container writer refuses one
/// now, so this is the one seam to the state the land gate's unplanned fact exists to catch.
fn make_loose(db: &Path, uid: &str) {
    let store = jkb_core::Db::open(db).unwrap();
    let uid = uid.to_owned();
    store
        .write_txn("t", move |c, m| {
            let id = jkb_core::item::id_for_uid(c, &uid)?.expect("task");
            let parent = jkb_core::containment::parent(c, id)?.expect("a container");
            jkb_core::edge::unlink(c, m, parent, id, jkb_types::EdgeType::ParentOf)?;
            jkb_core::containment::uncontain(c, m, id).map(|_| ())
        })
        .unwrap();
}

/// File `finding` as found in `task`: the `found_in` edge `task.review_file` writes.
fn found_in(db: &Path, finding: &str, task: &str) {
    let store = jkb_core::Db::open(db).unwrap();
    let (finding, task) = (finding.to_owned(), task.to_owned());
    store
        .write_txn("t", move |c, m| {
            let src = jkb_core::item::id_for_uid(c, &finding)?.expect("finding");
            let dst = jkb_core::item::id_for_uid(c, &task)?.expect("task");
            jkb_core::edge::link(c, m, src, dst, jkb_types::EdgeType::FoundIn, None).map(|_| ())
        })
        .unwrap();
}

/// A loose task homed in repo `repo` (`tasks/repos/<repo>/inbox`, or `tasks/inbox` for none),
/// built through the core as a pre-guard build would have left it.
fn loose_task_in(db: &Path, uid: &str, repo: Option<&str>) {
    let store = jkb_core::Db::open(db).unwrap();
    let (owned, repo) = (uid.to_owned(), repo.map(str::to_owned));
    store
        .write_txn("t", move |c, m| {
            use jkb_core::task::{NewTask, Under};
            let mut spec = NewTask::new(owned, "loose elsewhere", Under::inbox_of("t"));
            if let Some(r) = &repo {
                jkb_core::ns::ensure(c, m, &format!("repos/{r}"))?;
                spec.home = format!("tasks/repos/{r}/inbox");
            }
            jkb_core::task::create(c, m, &spec).map(|_| ())
        })
        .unwrap();
    drop(store);
    make_loose(db, uid);
}

/// Where the land target and the work branch point, and whether the session checkout is there:
/// what a refusal must leave exactly as it found.
fn land_state(f: &Fixture, onto: &str, branch: &str, worktree: &str) -> (String, String, bool) {
    (
        git(&f.repo, &["rev-parse", onto]),
        git(&f.repo, &["rev-parse", branch]),
        Path::new(worktree).exists(),
    )
}

/// The landing task's OWN unplanned work refuses — the task itself and its open subtask, both
/// under no plan step — before anything moves, and the In Flight row holds it with the same
/// sentence. Homing the task (which homes its subtree) lets the land go ahead.
#[test]
fn a_task_whose_own_work_is_unplanned_does_not_land() {
    let f = Fixture::new();
    let uid = f.add_task("parent of a loose subtree");
    let out = f
        .jkb_in_t()
        .args([
            "--global",
            "task",
            "add",
            "loose child",
            "--under",
            &uid,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let child = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let s = f.work(&uid);
    let (onto, branch, worktree) = (
        s["onto"].as_str().unwrap().to_owned(),
        s["branch"].as_str().unwrap().to_owned(),
        s["worktree"].as_str().unwrap().to_owned(),
    );
    commit_in(Path::new(&worktree), "a.txt", "a", "a");
    make_loose(&f.db, &uid);

    let before = land_state(&f, &onto, &branch, &worktree);
    let out = f
        .jkb()
        .args(["task", "land", &uid, "--no-gate", "--no-review"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("2 task(s) of its own are under no sprint")
            && stderr.contains(&uid)
            && stderr.contains(&child)
            && stderr.contains("jkb task move <uid> --under <sprint>"),
        "{stderr}"
    );
    assert_eq!(
        land_state(&f, &onto, &branch, &worktree),
        before,
        "a refusal moved nothing"
    );
    assert_eq!(f.status_of(&uid), "in_progress");

    let row = &f.staging(&[])[0]["tasks"][0];
    assert!(
        row["land_blocked"]
            .as_str()
            .is_some_and(|r| r.contains("of its own") && r.contains(&child)),
        "{row}"
    );

    f.jkb()
        .args(["--global", "task", "move", &uid, "--under", "step:inbox@t"])
        .assert()
        .success();
    f.jkb()
        .args(["--global", "task", "set", &child, "--status", "done"])
        .assert()
        .success();
    f.jkb()
        .args(["task", "land", &uid, "--no-gate", "--no-review"])
        .assert()
        .success();
    assert_eq!(f.status_of(&uid), "done");
}

/// A finding `found_in` the landing task that is under no plan step is the task's own work, and
/// refuses; a finding left open under a step (where `task.review_file` puts one) does not.
#[test]
fn an_unplanned_finding_of_the_task_refuses_and_a_planned_one_does_not() {
    let f = Fixture::new();
    let uid = f.add_task("reviewed task with findings");
    let planned = f.add_task("a concern left open on purpose");
    found_in(&f.db, &planned, &uid);
    let loose = f.add_task("a finding a pre-guard build left loose");
    found_in(&f.db, &loose, &uid);
    make_loose(&f.db, &loose);
    let s = f.work(&uid);
    let (onto, branch, worktree) = (
        s["onto"].as_str().unwrap().to_owned(),
        s["branch"].as_str().unwrap().to_owned(),
        s["worktree"].as_str().unwrap().to_owned(),
    );
    commit_in(Path::new(&worktree), "a.txt", "a", "a");

    let before = land_state(&f, &onto, &branch, &worktree);
    let out = f
        .jkb()
        .args(["task", "land", &uid, "--no-gate", "--no-review"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("1 task(s) of its own") && stderr.contains(&loose),
        "{stderr}"
    );
    assert!(
        !stderr.contains(&planned),
        "a planned finding is not named: {stderr}"
    );
    assert_eq!(
        land_state(&f, &onto, &branch, &worktree),
        before,
        "a refusal moved nothing"
    );

    f.jkb()
        .args([
            "--global",
            "task",
            "move",
            &loose,
            "--under",
            "step:inbox@t",
        ])
        .assert()
        .success();
    f.jkb()
        .args(["task", "land", &uid, "--no-gate", "--no-review"])
        .assert()
        .success();
    assert_eq!(f.status_of(&uid), "done");
}

/// Unplanned tasks in the landing repo that are not the task's own are WARNED about — one
/// `warning:` line on stderr naming them — and the task lands. A loose task in another repo, or in
/// none, is not this repo's and is not mentioned. The In Flight row notes the count and is not held
/// by it.
#[test]
fn unrelated_unplanned_tasks_warn_and_the_task_lands() {
    let f = Fixture::new();
    let uid = f.add_task("a planned task in a repo with loose ones");
    loose_task_in(&f.db, "task:loose-in-proj", Some("proj"));
    loose_task_in(&f.db, "task:loose-in-t", Some("t"));
    loose_task_in(&f.db, "task:loose-nowhere", None);
    let s = f.work(&uid);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );

    let row = &f.staging(&[])[0]["tasks"][0];
    assert_eq!(
        row["land_note"], "1 other unplanned task(s) in proj",
        "{row}"
    );
    assert!(
        !row["land_blocked"]
            .as_str()
            .is_some_and(|r| r.contains("unplanned") || r.contains("plan step")),
        "a note, never a hold: {row}"
    );

    let out = f
        .jkb()
        .args(["task", "land", &uid, "--no-gate", "--no-review"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|l| l.starts_with("warning:") && l.contains("unplanned"))
        .collect();
    assert_eq!(
        warnings,
        [
            "warning: 1 unplanned task(s) in proj, not this task's: task:loose-in-proj; list them \
             with jkb task unplanned --repo proj, home one with jkb task move <uid> --under \
             step:inbox@proj"
        ],
        "{stderr}"
    );
    assert!(!stderr.contains("task:loose-in-t") && !stderr.contains("task:loose-nowhere"));
    assert_eq!(f.status_of(&uid), "done");
}

/// The same gate in REMOTE mode, through `jkb serve`: the split is one op, so a client of the
/// daemon refuses on the task's own unplanned work and warns about the rest exactly as the host
/// does.
#[test]
fn the_unplanned_gate_holds_through_the_daemon() {
    let f = Fixture::new();
    let uid = f.add_task("landed through the daemon");
    let loose = f.add_task("its loose finding");
    found_in(&f.db, &loose, &uid);
    make_loose(&f.db, &loose);
    loose_task_in(&f.db, "task:loose-in-proj", Some("proj"));
    let s = f.work(&uid);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "a.txt",
        "a",
        "a",
    );
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Daemon::start(&f.db, &token);
    let remote = || {
        let mut cmd = jkb(None);
        cmd.current_dir(&f.repo)
            .env("HOME", f.home.path())
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env_remove("JKB_DB")
            .args(["task", "land", &uid, "--no-gate", "--no-review"]);
        cmd
    };

    let out = remote().output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("1 task(s) of its own") && stderr.contains(&loose),
        "{stderr}"
    );
    assert!(
        stderr
            .contains("warning: 1 unplanned task(s) in proj, not this task's: task:loose-in-proj"),
        "the warning is printed whether or not the land goes ahead: {stderr}"
    );

    f.jkb()
        .args([
            "--global",
            "task",
            "move",
            &loose,
            "--under",
            "step:inbox@t",
        ])
        .assert()
        .success();
    let out = remote().output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains("warning: 1 unplanned task(s) in proj"),
        "{stderr}"
    );
    assert_eq!(f.status_of(&uid), "done");
}

/// A linked worktree at `<repo>/.claude/worktrees/<agent>`, detached at `main` — what Claude Code
/// makes for an agent.
fn claude_code_worktree(repo: &Path, agent: &str) -> PathBuf {
    let wt = repo.join(".claude/worktrees").join(agent);
    git(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt.to_str().unwrap(),
            "main",
        ],
    );
    wt
}

/// Inside the agent sandbox `git worktree add` cannot run, so `task work` run from inside a Claude
/// Code worktree ADOPTS it: switched to the session branch in place, listed as the session,
/// resumed by a second run — and `.jkb/work` is never made. A worktree already holding a session
/// is refused another task, and a landing run from a second, clean Claude Code worktree grafts
/// and gates in that one, so `.jkb/graft` is never made either.
#[test]
fn task_work_in_a_claude_code_worktree_adopts_it_and_land_grafts_in_the_landers_own() {
    let f = Fixture::new();
    let uid = f.add_task("adopted task");
    let other = f.add_task("another task");
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    let in_dir = |dir: &Path, args: &[&str]| {
        let mut cmd = jkb(Some(&f.db));
        cmd.current_dir(dir).args(args);
        cmd
    };

    let out = in_dir(&cc, &["task", "work", &uid, "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let s: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let worktree = PathBuf::from(s["worktree"].as_str().unwrap());
    assert_eq!(
        worktree.canonicalize().unwrap(),
        cc.canonicalize().unwrap(),
        "the session is this worktree: {s}"
    );
    assert_eq!(s["adopted"], serde_json::Value::Bool(true));
    let branch = s["branch"].as_str().unwrap().to_owned();
    assert_eq!(git(&cc, &["symbolic-ref", "--short", "HEAD"]), branch);
    assert!(
        !f.repo.join(".jkb/work").exists(),
        "no `git worktree add` under .jkb/work"
    );

    let again = in_dir(&cc, &["task", "work", &uid, "--json"])
        .output()
        .unwrap();
    assert!(again.status.success(), "{again:?}");
    let again: serde_json::Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(again["resumed"], serde_json::Value::Bool(true));
    assert_eq!(again["worktree"], s["worktree"]);

    // A worktree already holding a session is not adopted for another task: that task gets a
    // `.jkb/work` checkout of its own (this is not the sandbox, so one can be made), and this
    // worktree stays on its branch.
    let out = in_dir(&cc, &["task", "work", &other, "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let o: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(o["adopted"], serde_json::Value::Bool(false));
    assert!(
        o["worktree"].as_str().unwrap().contains("/.jkb/work/"),
        "{o}"
    );
    assert_eq!(git(&cc, &["symbolic-ref", "--short", "HEAD"]), branch);

    f.jkb()
        .args(["task", "sessions"])
        .assert()
        .success()
        .stdout(predicate::str::contains(branch.trim_start_matches("task/")));

    commit_in(&cc, "adopted.txt", "from the agent\n", "add adopted");
    let onto = s["onto"].as_str().unwrap().to_owned();
    let lander = claude_code_worktree(&f.repo, "agent-coord");
    in_dir(
        &lander,
        &["task", "land", &uid, "--gate", "true", "--no-review"],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains("landed"));
    assert_eq!(f.status_of(&uid), "done");
    assert!(
        !f.repo.join(".jkb/graft").exists(),
        "the graft ran in the lander's own worktree, not a new one"
    );
    assert_eq!(
        git(&lander, &["rev-parse", "HEAD"]),
        tip(&f.repo, &onto),
        "the lander's worktree holds the gated graft, detached"
    );
    assert!(git(&f.repo, &["ls-tree", "-r", "--name-only", &onto]).contains("adopted.txt"));
}

/// Landing from a Claude Code worktree onto a target checked out NOWHERE moves the target's ref
/// itself, after the gate, and never makes `.jkb/base` — a `git worktree add` that cannot run
/// inside the agent sandbox.
#[test]
fn a_land_from_a_claude_code_worktree_onto_an_unchecked_out_target_makes_no_base() {
    let f = Fixture::new();
    let uid = f.add_task("ref-only landing");
    let onto = "batch-ref";
    git(&f.repo, &["branch", onto, "main"]);
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    let in_dir = |dir: &Path, args: &[&str]| {
        let mut cmd = jkb(Some(&f.db));
        cmd.current_dir(dir).args(args);
        cmd
    };
    in_dir(&cc, &["task", "work", &uid, "--onto", onto])
        .assert()
        .success();
    commit_in(&cc, "ref.txt", "landed by ref\n", "add ref");
    let lander = claude_code_worktree(&f.repo, "agent-coord");
    let before = tip(&f.repo, onto);

    in_dir(
        &lander,
        &["task", "land", &uid, "--gate", "true", "--no-review"],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains("landed"));
    assert!(
        !f.repo.join(".jkb/base").exists(),
        "no checkout of the target was made"
    );
    let after = tip(&f.repo, onto);
    assert_ne!(after, before, "the target moved");
    assert_eq!(
        git(&lander, &["rev-parse", "HEAD"]),
        after,
        "onto the gated graft"
    );
    assert!(git(&f.repo, &["ls-tree", "-r", "--name-only", onto]).contains("ref.txt"));
    assert_eq!(f.status_of(&uid), "done");
}

/// `task reap --agent-branches` deletes Claude Code's leftover `worktree-agent-*` branches that
/// are merged and checked out nowhere, keeps the rest, and under `--dry-run` only lists them.
#[test]
fn reap_deletes_spent_agent_branches_only_when_asked() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "worktree-agent-spent", "main"]);
    let cc = claude_code_worktree(&f.repo, "agent-held");
    git(&cc, &["switch", "-q", "-c", "worktree-agent-ahead"]);
    commit_in(&cc, "only-copy.txt", "x\n", "unmerged");
    git(&cc, &["switch", "-q", "-c", "worktree-agent-held", "main"]);
    let has = |b: &str| {
        let full = format!("refs/heads/{b}");
        !git(&f.repo, &["for-each-ref", "--format=%(refname)", &full]).is_empty()
    };

    f.jkb().args(["task", "reap"]).assert().success();
    assert!(has("worktree-agent-spent"), "not without --agent-branches");

    f.jkb()
        .args(["task", "reap", "--agent-branches", "--dry-run"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "would delete agent branch worktree-agent-spent",
        ));
    assert!(has("worktree-agent-spent"), "a dry run deletes nothing");

    let out = f
        .jkb()
        .args(["--json", "task", "reap", "--agent-branches"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v["agent_branches"]["deleted"],
        serde_json::json!(["worktree-agent-spent"])
    );
    assert!(!has("worktree-agent-spent"));
    assert!(
        has("worktree-agent-ahead"),
        "it carries a commit trunk lacks"
    );
    assert!(has("worktree-agent-held"), "it is checked out");
}

/// `jkb` run from `dir` against the fixture's database.
fn jkb_in(f: &Fixture, dir: &Path) -> Command {
    let mut cmd = jkb(Some(&f.db));
    cmd.current_dir(dir);
    cmd
}

/// A Claude Code worktree that has the land target checked out — the coordinator's integration
/// worktree — is never detached to graft in. The landing grafts in `.jkb/graft` (this is not the
/// sandbox, so it can be made) and fast-forwards the target in that worktree, which stays on it.
#[test]
fn a_land_from_a_claude_code_worktree_on_the_target_keeps_it_on_its_branch() {
    let f = Fixture::new();
    let uid = f.add_task("land onto the lander's branch");
    git(&f.repo, &["branch", "batch", "main"]);
    let lander = claude_code_worktree(&f.repo, "agent-coord");
    git(&lander, &["switch", "-q", "batch"]);
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    jkb_in(&f, &cc)
        .args(["task", "work", &uid, "--onto", "batch"])
        .assert()
        .success();
    commit_in(&cc, "on-target.txt", "x\n", "add on-target");

    jkb_in(&f, &lander)
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .success()
        .stdout(predicate::str::contains("landed"));
    assert_eq!(
        git(&lander, &["symbolic-ref", "--short", "HEAD"]),
        "batch",
        "the worktree holding the target is still on it"
    );
    assert_eq!(git(&lander, &["rev-parse", "HEAD"]), tip(&f.repo, "batch"));
    assert!(
        lander.join("on-target.txt").exists(),
        "fast-forwarded in place"
    );
    assert_eq!(f.status_of(&uid), "done");
}

/// The preflight judges the checkout the landing will actually advance. Grafting in the caller's
/// own Claude Code worktree onto a target checked out nowhere, the landing moves the ref and never
/// touches `.jkb/base` — so a `.jkb/base` left dirty on some other branch does not refuse it.
#[test]
fn a_dirty_base_checkout_does_not_refuse_a_landing_that_never_uses_it() {
    let f = Fixture::new();
    let uid = f.add_task("land past a dirty base");
    git(&f.repo, &["branch", "other", "main"]);
    git(&f.repo, &["branch", "batch-free", "main"]);
    let base = f.repo.join(".jkb/base");
    git(
        &f.repo,
        &["worktree", "add", "-q", base.to_str().unwrap(), "other"],
    );
    std::fs::write(base.join("someones.txt"), "work in progress\n").unwrap();
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    jkb_in(&f, &cc)
        .args(["task", "work", &uid, "--onto", "batch-free"])
        .assert()
        .success();
    commit_in(&cc, "free.txt", "x\n", "add free");
    let lander = claude_code_worktree(&f.repo, "agent-coord");

    jkb_in(&f, &lander)
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .success()
        .stdout(predicate::str::contains("landed"));
    assert_eq!(git(&base, &["symbolic-ref", "--short", "HEAD"]), "other");
    assert_eq!(
        std::fs::read_to_string(base.join("someones.txt")).unwrap(),
        "work in progress\n"
    );
    assert!(git(&f.repo, &["ls-tree", "-r", "--name-only", "batch-free"]).contains("free.txt"));
}

/// A Claude Code worktree on somebody's branch, or with somebody's edit, is not adopted: `task
/// work` falls back to a `.jkb/work` checkout, and the worktree keeps its branch and its edit.
#[test]
fn task_work_does_not_adopt_a_claude_code_worktree_that_is_somebodys_work() {
    let f = Fixture::new();
    let work_from = |dir: &Path, uid: &str| {
        let out = jkb_in(&f, dir)
            .args(["task", "work", uid, "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let s: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(s["adopted"], serde_json::Value::Bool(false), "{s}");
        assert!(
            s["worktree"].as_str().unwrap().contains("/.jkb/work/"),
            "{s}"
        );
    };

    // Clean, but on a person's feature branch.
    let on_branch = claude_code_worktree(&f.repo, "agent-person");
    git(&on_branch, &["switch", "-q", "-c", "alice/feature"]);
    work_from(&on_branch, &f.add_task("not on a feature branch"));
    assert_eq!(
        git(&on_branch, &["symbolic-ref", "--short", "HEAD"]),
        "alice/feature"
    );

    // Detached, but carrying an edit.
    let dirty = claude_code_worktree(&f.repo, "agent-dirty");
    std::fs::write(dirty.join("README.md"), "an edit in progress\n").unwrap();
    work_from(&dirty, &f.add_task("not over an edit"));
    assert!(git(&dirty, &["status", "--porcelain"]).contains("README.md"));
    assert_eq!(
        std::fs::read_to_string(dirty.join("README.md")).unwrap(),
        "an edit in progress\n"
    );
}

/// A session whose checkout vanished but is still registered, met from a Claude Code worktree
/// where that registration cannot be dropped (inside the sandbox it is another worktree's
/// read-only entry): refused with the host-side remedy, and this run's claim released — not left
/// behind on every re-run.
#[cfg(unix)]
#[test]
fn a_vanished_checkout_that_cannot_be_unregistered_refuses_and_frees_the_claim() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let uid = f.add_task("vanished session");
    let s = f.work(&uid);
    let gone = PathBuf::from(s["worktree"].as_str().unwrap());
    std::fs::remove_dir_all(&gone).unwrap();
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    let registry = f.repo.join(".git/worktrees");
    std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o555)).unwrap();

    let out = jkb_in(&f, &cc)
        .args(["task", "work", &uid])
        .output()
        .unwrap();
    std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o755)).unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("worktree remove"), "{stderr}");
    assert!(stderr.contains("never `git worktree prune`"), "{stderr}");
    assert_eq!(claim_of(&f.db, &uid), None, "the run's claim is released");
    // Refused before git touched it: git empties a registration's entry and only then removes the
    // directory, so with the registry read-only and the entry writable it left the entry gutted.
    let entry = registry.join(s["session"].as_str().unwrap());
    assert!(
        entry.join("gitdir").exists() && entry.join("HEAD").exists(),
        "the registration is left whole: {:?}",
        std::fs::read_dir(&entry).map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>())
    );
}

/// Another session archives a worker's ADOPTED Claude Code worktree but cannot drop its read-only
/// registration (inside the sandbox, every entry but the caller's own): the landing still
/// completes, the entry is left whole, the archived checkout is no longer listed as a session, and
/// the operator is told the exact host-side command — by path, never a prune. A later `task work`
/// meets the stale registration holding the branch and names the same command.
#[cfg(unix)]
#[test]
fn an_adopted_worktree_archived_from_another_session_is_no_session_and_names_the_host_command() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let uid = f.add_task("archived by the coordinator");
    git(&f.repo, &["branch", "batch-arch", "main"]);
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    jkb_in(&f, &cc)
        .args(["task", "work", &uid, "--onto", "batch-arch"])
        .assert()
        .success();
    commit_in(&cc, "impl.txt", "x\n", "add impl");
    let lander = claude_code_worktree(&f.repo, "agent-coord");
    let registry = f.repo.join(".git/worktrees");
    let entry = registry.join("agent-impl");
    let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
    mode(&entry, 0o555).unwrap();
    mode(&registry, 0o555).unwrap();

    let out = jkb_in(&f, &lander)
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .output()
        .unwrap();
    let sessions = jkb_in(&f, &lander)
        .args(["task", "sessions", "--json"])
        .output()
        .unwrap();
    let rework = jkb_in(&f, &lander)
        .args(["task", "work", &uid, "--onto", "batch-arch"])
        .output()
        .unwrap();
    mode(&registry, 0o755).unwrap();
    mode(&entry, 0o755).unwrap();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(f.status_of(&uid), "done");
    assert!(git(&f.repo, &["ls-tree", "-r", "--name-only", "batch-arch"]).contains("impl.txt"));
    assert!(!cc.exists(), "the checkout was archived");
    let remove = format!(
        "git -C {} worktree remove {}",
        f.repo.display(),
        cc.display()
    );
    assert!(stderr.contains(&remove), "{stderr}");
    assert!(stderr.contains("never `git worktree prune`"), "{stderr}");
    assert!(
        entry.join("gitdir").exists() && entry.join("jkb-session").exists(),
        "the registration is left whole"
    );

    let listed: serde_json::Value = serde_json::from_slice(&sessions.stdout).unwrap();
    assert!(
        listed.as_array().unwrap().iter().all(|s| !s["worktree"]
            .as_str()
            .unwrap_or_default()
            .contains("agent-impl")),
        "the archived checkout is listed as a session: {listed}"
    );

    // The task is done, so a re-run is refused by the lifecycle before it meets the registration;
    // reopened, `task work` meets the stale registration holding the branch.
    assert!(!rework.status.success());
    f.jkb()
        .args(["--global", "task", "set", &uid, "--status", "open"])
        .assert()
        .success();
    mode(&entry, 0o555).unwrap();
    mode(&registry, 0o555).unwrap();
    let again = jkb_in(&f, &lander)
        .args(["task", "work", &uid, "--onto", "batch-arch"])
        .output()
        .unwrap();
    mode(&registry, 0o755).unwrap();
    mode(&entry, 0o755).unwrap();
    let stderr = String::from_utf8_lossy(&again.stderr);
    assert!(!again.status.success(), "{stderr}");
    assert!(stderr.contains(&remove), "{stderr}");
    assert_eq!(claim_of(&f.db, &uid), None, "the run's claim is released");
}

/// An adopted Claude Code worktree whose directory is gone (archived from another session, or
/// removed by hand) is no session to `discover`, but git's registration of it still holds the
/// branch. `abandon` and `land` find it all the same, and drop that registration through the one
/// disposal rule — so, where `.git/worktrees` is writable (the host), `abandon --delete-branch`
/// deletes the branch as planned and `land` lands it, rather than ending with a note that the
/// branch is "checked out" in a worktree nobody can see.
#[test]
fn a_vanished_adopted_session_is_unregistered_by_abandon_and_land_on_the_host() {
    for verb in ["abandon", "land"] {
        let f = Fixture::new();
        let uid = f.add_task(&format!("vanished before {verb}"));
        git(&f.repo, &["branch", "batch-gone", "main"]);
        let cc = claude_code_worktree(&f.repo, "agent-impl");
        jkb_in(&f, &cc)
            .args(["task", "work", &uid, "--onto", "batch-gone"])
            .assert()
            .success();
        commit_in(&cc, "impl.txt", "x\n", "add impl");
        let branch = git(&cc, &["symbolic-ref", "--short", "HEAD"]);
        std::fs::remove_dir_all(&cc).unwrap();
        let out = if verb == "abandon" {
            f.jkb()
                .args(["--json", "task", "abandon", &uid, "--delete-branch"])
                .output()
                .unwrap()
        } else {
            f.jkb()
                .args([
                    "--json",
                    "task",
                    "land",
                    &uid,
                    "--gate",
                    "true",
                    "--no-review",
                ])
                .output()
                .unwrap()
        };
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{verb}: {out:?}");
        assert!(!stderr.contains("checked out"), "{verb}: {stderr}");
        // Both reports carry the field, null because nothing is owed.
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            report["registration_kept"],
            serde_json::Value::Null,
            "{verb}: nothing is owed: {report}"
        );
        assert!(
            report.get("registration_kept").is_some(),
            "{verb}: {report}"
        );
        if verb == "abandon" {
            // Nothing was removed by this run: the checkout was already gone.
            assert_eq!(report["worktree_removed"], false, "{report}");
        }
        assert!(
            !f.repo.join(".git/worktrees/agent-impl").exists(),
            "{verb}: the registration is dropped"
        );
        assert!(
            git(&f.repo, &["branch", "--list", &branch]).is_empty(),
            "{verb}: the branch is deleted"
        );
        if verb == "land" {
            assert_eq!(f.status_of(&uid), "done");
            assert!(
                git(&f.repo, &["ls-tree", "-r", "--name-only", "batch-gone"]).contains("impl.txt")
            );
        } else {
            assert_eq!(f.status_of(&uid), "open");
        }
    }
}

/// The same vanished adopted session, abandoned where its registration cannot be dropped (its
/// `.git/worktrees` entry read-only, as every other worktree's is inside the sandbox): the entry is
/// left whole, and the note names the host-side command and the branch deletion it still blocks —
/// not that the branch is "checked out".
#[cfg(unix)]
#[test]
fn a_vanished_adopted_session_abandoned_in_the_sandbox_names_the_host_command() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let uid = f.add_task("vanished, abandoned in the sandbox");
    git(&f.repo, &["branch", "batch-gone", "main"]);
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    jkb_in(&f, &cc)
        .args(["task", "work", &uid, "--onto", "batch-gone"])
        .assert()
        .success();
    commit_in(&cc, "impl.txt", "x\n", "add impl");
    let branch = git(&cc, &["symbolic-ref", "--short", "HEAD"]);
    std::fs::remove_dir_all(&cc).unwrap();
    let registry = f.repo.join(".git/worktrees");
    let entry = registry.join("agent-impl");
    let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
    mode(&entry, 0o555).unwrap();
    mode(&registry, 0o555).unwrap();
    let out = f
        .jkb()
        .args(["--json", "task", "abandon", &uid, "--delete-branch"])
        .output()
        .unwrap();
    mode(&registry, 0o755).unwrap();
    mode(&entry, 0o755).unwrap();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{out:?}");
    let remove = format!(
        "git -C {} worktree remove {}",
        f.repo.display(),
        cc.display()
    );
    assert!(stderr.contains(&remove), "{stderr}");
    // The --json report carries the same remedy, and claims no removal: the checkout was already
    // gone, and git still registers it.
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let kept = report["registration_kept"].as_str().unwrap_or_default();
    assert!(kept.contains(&remove), "{report}");
    assert_eq!(report["worktree_removed"], false, "{report}");
    assert!(stderr.contains(&format!("branch -D {branch}")), "{stderr}");
    assert!(!stderr.contains("checked out"), "{stderr}");
    assert!(entry.join("gitdir").exists(), "the entry is left whole");
    assert_eq!(f.status_of(&uid), "open");
}

/// The In Flight row and `jkb task land` agree about a vanished adopted session: the row names the
/// registration's checkout rather than calling the task "being built elsewhere… not through
/// `jkb task land`", and the command then lands it. Both resolve the session by one rule.
#[test]
fn the_row_and_land_agree_about_a_vanished_adopted_session() {
    let f = Fixture::new();
    let uid = f.add_task("vanished, listed then landed");
    git(&f.repo, &["branch", "batch-gone", "main"]);
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    jkb_in(&f, &cc)
        .args(["task", "work", &uid, "--onto", "batch-gone"])
        .assert()
        .success();
    commit_in(&cc, "impl.txt", "x\n", "add impl");
    std::fs::remove_dir_all(&cc).unwrap();

    let rows = f.staging(&[]);
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|b| b["tasks"].as_array().cloned().unwrap_or_default())
        .find(|t| t["uid"] == serde_json::json!(uid))
        .unwrap_or_default();
    let blocked = row["land_blocked"].as_str().unwrap_or_default();
    assert!(
        !blocked.contains("no session checkout"),
        "the row refused a task `land` lands: {rows}"
    );
    assert_eq!(
        row["worktree"],
        serde_json::json!(cc.display().to_string()),
        "{rows}"
    );
    assert_eq!(row["commits"], 1, "{rows}");

    f.jkb()
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .assert()
        .success();
    assert_eq!(f.status_of(&uid), "done");
}

/// `abandon --json` of a live session it archives says the worktree was removed, and owes nothing.
#[test]
fn abandon_json_reports_a_removed_worktree_and_no_kept_registration() {
    let f = Fixture::new();
    let uid = f.add_task("abandoned live");
    git(&f.repo, &["branch", "batch-live", "main"]);
    let cc = claude_code_worktree(&f.repo, "agent-live");
    jkb_in(&f, &cc)
        .args(["task", "work", &uid, "--onto", "batch-live"])
        .assert()
        .success();
    let out = f
        .jkb()
        .args(["--json", "task", "abandon", &uid])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["worktree_removed"], true, "{report}");
    assert_eq!(
        report["registration_kept"],
        serde_json::Value::Null,
        "{report}"
    );
    assert!(report.get("registration_kept").is_some(), "{report}");
}

/// `abandon --json` of a session it archives where git's registration cannot be dropped (its
/// `.git/worktrees` entry read-only, as inside the sandbox): `registration_kept` carries the
/// host-side command printed on stderr, and the worktree is not reported removed — git still lists
/// it, and it still holds the branch.
#[cfg(unix)]
#[test]
fn abandon_json_reports_a_kept_registration_of_an_archived_session() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
    let f = Fixture::new();
    let uid = f.add_task("archived, registration kept");
    let s = f.work(&uid);
    let wt = PathBuf::from(s["worktree"].as_str().unwrap());
    let entry = f
        .repo
        .join(".git/worktrees")
        .join(s["session"].as_str().unwrap());
    mode(&entry, 0o555).unwrap();
    let out = f
        .jkb()
        .args(["--json", "task", "abandon", &uid])
        .output()
        .unwrap();
    mode(&entry, 0o755).unwrap();

    assert!(out.status.success(), "{out:?}");
    assert!(!wt.exists(), "the checkout is archived: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let kept = report["registration_kept"].as_str().unwrap_or_default();
    assert!(
        kept.contains("worktree remove") && stderr.contains(kept),
        "the same remedy as stderr: {report} / {stderr}"
    );
    assert_eq!(report["worktree_removed"], false, "{report}");
}

/// A worker landing its OWN adopted session from inside it, inside the sandbox (`.git/worktrees`
/// read-only), is refused before anything moves — before the review gate, so the refusal is this
/// one and not the review's — and told who lands it instead. A session is never the graft tree of
/// its own landing, and `.jkb/graft` cannot be made there. On the host (the registry writable) the
/// same landing, from the same worktree, goes ahead in `.jkb/graft` as ever.
#[cfg(unix)]
#[test]
fn a_worker_landing_its_own_session_in_the_sandbox_is_refused_before_anything_moves() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let uid = f.add_task("landed from its own worktree");
    git(&f.repo, &["branch", "batch-own", "main"]);
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    jkb_in(&f, &cc)
        .args(["task", "work", &uid, "--onto", "batch-own"])
        .assert()
        .success();
    commit_in(&cc, "own.txt", "x\n", "add own");
    let branch = git(&cc, &["symbolic-ref", "--short", "HEAD"]);
    let head = git(&cc, &["rev-parse", "HEAD"]);
    let target = git(&f.repo, &["rev-parse", "batch-own"]);
    let status = f.status_of(&uid);
    let ran = f.repo.parent().unwrap().join("gate-ran");
    let gate = format!("touch {}", ran.display());
    let registry = f.repo.join(".git/worktrees");
    let mode = |m: u32| std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(m));

    mode(0o555).unwrap();
    let out = jkb_in(&f, &cc)
        .args(["task", "land", &uid, "--gate", &gate])
        .output()
        .unwrap();
    mode(0o755).unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{out:?}");
    assert!(stderr.contains("nothing was changed"), "{stderr}");
    assert!(stderr.contains("is the session being landed"), "{stderr}");
    assert!(stderr.contains("merge queue"), "{stderr}");
    assert!(
        stderr.contains(&format!("`jkb task land {uid}` from the host")),
        "{stderr}"
    );
    assert!(
        !stderr.contains("review"),
        "refused before the review gate: {stderr}"
    );
    assert_eq!(git(&cc, &["symbolic-ref", "--short", "HEAD"]), branch);
    assert_eq!(git(&cc, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git(&f.repo, &["rev-parse", "batch-own"]),
        target,
        "onto unmoved"
    );
    assert_eq!(f.status_of(&uid), status, "the task is where it was");
    assert_ne!(status, "done");
    assert!(!ran.exists(), "no gate ran");
    assert!(
        !f.repo.join(".jkb/graft").exists(),
        "no graft tree was made"
    );

    // The host: the same landing from the same worktree grafts in `.jkb/graft` and lands.
    let out = jkb_in(&f, &cc)
        .args(["task", "land", &uid, "--gate", &gate, "--no-review"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(ran.exists(), "the gate ran");
    assert_eq!(f.status_of(&uid), "done");
    assert!(git(&f.repo, &["ls-tree", "-r", "--name-only", "batch-own"]).contains("own.txt"));
}

/// A session whose checkout is already gone, and whose registration cannot be dropped from here
/// (its `.git/worktrees` entry read-only, as every other worktree's is inside the sandbox): `land`
/// and `abandon` still finish, leave the entry whole, and name the host-side command — by path,
/// never a prune — with the branch deletion the registration still blocks. Neither swallows it.
#[cfg(unix)]
#[test]
fn a_gone_session_whose_registration_cannot_be_dropped_names_the_host_command() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
    for verb in ["land", "abandon"] {
        let f = Fixture::new();
        let uid = f.add_task(&format!("gone before {verb}"));
        let s = f.work(&uid);
        let wt = PathBuf::from(s["worktree"].as_str().unwrap());
        let branch = s["branch"].as_str().unwrap().to_owned();
        commit_in(&wt, "gone.txt", "x\n", "add gone");
        let entry = f
            .repo
            .join(".git/worktrees")
            .join(s["session"].as_str().unwrap());
        mode(&entry, 0o555).unwrap();
        let out = if verb == "land" {
            // Removed while the gate runs: the landing's already-gone arm.
            let gate = format!("rm -rf {}", wt.display());
            f.jkb()
                .args([
                    "--json",
                    "task",
                    "land",
                    &uid,
                    "--gate",
                    &gate,
                    "--no-review",
                ])
                .output()
                .unwrap()
        } else {
            std::fs::remove_dir_all(&wt).unwrap();
            f.jkb()
                .args(["task", "abandon", &uid, "--delete-branch"])
                .output()
                .unwrap()
        };
        mode(&entry, 0o755).unwrap();

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{verb}: {out:?}");
        let remove = format!(
            "git -C {} worktree remove {}",
            f.repo.display(),
            wt.display()
        );
        assert!(stderr.contains(&remove), "{verb}: {stderr}");
        assert!(
            stderr.contains("never `git worktree prune`"),
            "{verb}: {stderr}"
        );
        assert!(
            stderr.contains(&format!("branch -D {branch}")),
            "{verb}: the branch deletion it still blocks: {stderr}"
        );
        assert!(
            entry.join("gitdir").exists(),
            "{verb}: the entry is left whole"
        );
        assert_eq!(
            f.status_of(&uid),
            if verb == "land" { "done" } else { "open" },
            "{verb}"
        );
        if verb == "land" {
            // The --json report carries the same remedy, not only stderr.
            let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            let kept = report["registration_kept"].as_str().unwrap_or_default();
            assert!(kept.contains(&remove), "{report}");
        }
    }
}

/// The same already-gone arm, for a checkout somebody else removed AND unregistered while the gate
/// ran: there is nothing left to drop — `git worktree remove` on it fails, but only because git no
/// longer lists it — so nothing is owed to the operator and no host command is printed.
#[test]
fn a_gone_and_unregistered_session_owes_no_host_command() {
    let f = Fixture::new();
    let uid = f.add_task("gone and unregistered");
    let s = f.work(&uid);
    let wt = s["worktree"].as_str().unwrap().to_owned();
    commit_in(Path::new(&wt), "gone.txt", "x\n", "add gone");
    let gate = format!("git -C {} worktree remove --force {wt}", f.repo.display());
    let out = f
        .jkb()
        .args(["task", "land", &uid, "--gate", &gate, "--no-review"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{out:?}");
    assert!(
        !Path::new(&wt).exists(),
        "the premise: removed during the gate"
    );
    assert_eq!(f.status_of(&uid), "done");
    assert!(!stderr.contains("worktree remove"), "{stderr}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("dropped its registration"),
        "{out:?}"
    );
}

/// Agent branches deleted before the record sweep are reported even when that sweep then fails.
#[test]
fn reap_reports_its_agent_branch_deletions_when_the_record_sweep_fails() {
    let f = Fixture::new();
    git(&f.repo, &["branch", "worktree-agent-spent", "main"]);
    let not_a_db = f.home.path().join("not-a-db");
    std::fs::create_dir_all(&not_a_db).unwrap();
    let mut cmd = jkb(Some(&not_a_db));
    cmd.current_dir(&f.repo)
        .args(["task", "reap", "--agent-branches"]);
    let out = cmd.output().unwrap();
    assert!(!out.status.success(), "the record sweep cannot open the db");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("deleted agent branch worktree-agent-spent"),
        "{out:?}"
    );
}

/// The same vanished checkout met from a Claude Code worktree jkb may NOT adopt (detached, with an
/// untracked file): the registration still cannot be dropped, and the claim is released and the
/// host remedy given all the same — not only when this worktree was adoptable.
#[cfg(unix)]
#[test]
fn a_vanished_checkout_refuses_and_frees_the_claim_from_a_worktree_it_cannot_adopt() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let uid = f.add_task("vanished, refused worktree");
    let s = f.work(&uid);
    std::fs::remove_dir_all(s["worktree"].as_str().unwrap()).unwrap();
    let cc = claude_code_worktree(&f.repo, "agent-scratch");
    std::fs::write(cc.join("scratch.txt"), "notes\n").unwrap();
    let registry = f.repo.join(".git/worktrees");
    std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o555)).unwrap();

    let out = jkb_in(&f, &cc)
        .args(["task", "work", &uid])
        .output()
        .unwrap();
    std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o755)).unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("worktree remove"), "{stderr}");
    assert_eq!(claim_of(&f.db, &uid), None, "the run's claim is released");
}

/// Grafting in the caller's own worktree, a target checked out in a worktree whose git directory
/// cannot be written (every other worktree's, inside the sandbox) is refused in the preflight —
/// before the gate runs — with the host remedy, not after the gate when the fast-forward fails.
#[cfg(unix)]
#[test]
fn a_target_held_by_an_unwritable_checkout_is_refused_before_the_gate() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let uid = f.add_task("target held read-only");
    git(&f.repo, &["branch", "held", "main"]);
    let holder = f.home.path().join("holder");
    git(
        &f.repo,
        &["worktree", "add", "-q", holder.to_str().unwrap(), "held"],
    );
    let cc = claude_code_worktree(&f.repo, "agent-impl");
    jkb_in(&f, &cc)
        .args(["task", "work", &uid, "--onto", "held"])
        .assert()
        .success();
    commit_in(&cc, "held.txt", "x\n", "add held");
    let lander = claude_code_worktree(&f.repo, "agent-coord");
    let admin = f.repo.join(".git/worktrees/holder");
    let ran = f.home.path().join("gate-ran");
    let gate = format!("touch {}", ran.display());
    std::fs::set_permissions(&admin, std::fs::Permissions::from_mode(0o555)).unwrap();

    let out = jkb_in(&f, &lander)
        .args(["task", "land", &uid, "--gate", &gate, "--no-review"])
        .output()
        .unwrap();
    std::fs::set_permissions(&admin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("cannot be written from here"), "{stderr}");
    assert!(stderr.contains("switch --detach"), "{stderr}");
    assert!(!ran.exists(), "refused before the gate ran");
    assert_eq!(git(&holder, &["symbolic-ref", "--short", "HEAD"]), "held");
}

/// On the host, a fallback that fails for a reason of its own is reported as itself: the "this
/// worktree was passed over" sentence, with its advice to go where `git worktree add` can run, is
/// for the sandbox's refused registry only.
#[test]
fn a_fallback_that_fails_for_its_own_reason_does_not_blame_the_passed_over_worktree() {
    let f = Fixture::new();
    let cc = claude_code_worktree(&f.repo, "agent-person");
    git(&cc, &["switch", "-q", "-c", "alice/feature"]);
    // `.jkb/work` and `.jkb/graft` are files, so neither fallback can be made — for no sandbox reason.
    std::fs::create_dir_all(f.repo.join(".jkb")).unwrap();
    std::fs::write(f.repo.join(".jkb/work"), "").unwrap();
    let out = jkb_in(&f, &cc)
        .args(["task", "work", &f.add_task("work fallback")])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(!stderr.contains("was not adopted"), "{stderr}");

    std::fs::remove_file(f.repo.join(".jkb/work")).unwrap();
    let uid = f.add_task("land fallback");
    let s = f.work(&uid);
    commit_in(
        Path::new(s["worktree"].as_str().unwrap()),
        "fb.txt",
        "x\n",
        "add fb",
    );
    std::fs::write(f.repo.join(".jkb/graft"), "").unwrap();
    let out = jkb_in(&f, &cc)
        .args(["task", "land", &uid, "--gate", "true", "--no-review"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        !stderr.contains("did not graft in this worktree"),
        "{stderr}"
    );
}

// ---- `jkb check`: the check-run record, against the fixture's real checkout ----

impl Fixture {
    /// `jkb check run [extra] -- argv…` in the checkout: its exit code, stdout and stderr.
    fn check_run(&self, extra: &[&str], argv: &[&str]) -> (i32, String, String) {
        let out = self
            .jkb()
            .args(["check", "run"])
            .args(extra)
            .arg("--")
            .args(argv)
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// The runs recorded on HEAD, newest first.
    fn check_runs(&self) -> Vec<serde_json::Value> {
        let out = self
            .jkb()
            .args(["--json", "check", "show"])
            .output()
            .unwrap();
        assert!(out.status.success(), "check show: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// `jkb check reuse [extra] -- argv…`: its exit code.
    fn check_reuse(&self, extra: &[&str], argv: &[&str]) -> i32 {
        self.jkb()
            .args(["check", "reuse"])
            .args(extra)
            .arg("--")
            .args(argv)
            .output()
            .unwrap()
            .status
            .code()
            .unwrap_or(-1)
    }
}

#[test]
fn check_run_exits_as_its_command_does_and_records_the_result() {
    let f = Fixture::new();
    let (code, _, err) = f.check_run(&[], &["sh", "-c", "echo oops >&2; exit 3"]);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("oops") && err.contains("recorded"), "{err}");
    let (code, _, err) = f.check_run(&[], &["true"]);
    assert_eq!(code, 0, "{err}");
    let runs = f.check_runs();
    assert_eq!(runs.len(), 2);
    let (pass, fail) = (&runs[0], &runs[1]);
    assert_eq!(fail["outcome"], "fail");
    assert_eq!(fail["exit_code"], 3);
    assert_eq!(fail["command"], "sh -c 'echo oops >&2; exit 3'");
    assert!(fail["excerpt"].as_str().unwrap().contains("oops"));
    assert_eq!(pass["outcome"], "pass");
    assert!(pass["excerpt"].is_null());
    assert_eq!(pass["clean"], true);
    assert_eq!(pass["repo"], "proj");
    assert_eq!(pass["source"], "local");
    assert_eq!(pass["recorder_role"], "operator");
    assert_eq!(pass["commit_sha"], git(&f.repo, &["rev-parse", "HEAD"]));
    assert_eq!(pass["tree"], git(&f.repo, &["rev-parse", "HEAD^{tree}"]));
    assert!(pass["base"].is_null());
}

#[test]
fn check_run_records_an_untracked_file_as_unclean_but_not_an_ignored_one() {
    let f = Fixture::new();
    std::fs::write(f.repo.join(".gitignore"), "ignored.txt\n").unwrap();
    git(&f.repo, &["add", ".gitignore"]);
    git(&f.repo, &["commit", "-qm", "ignore"]);
    std::fs::write(f.repo.join("ignored.txt"), "x").unwrap();
    f.check_run(&[], &["true"]);
    assert_eq!(
        f.check_runs()[0]["clean"],
        true,
        "an ignored file keeps it clean"
    );
    // Made during the run.
    f.check_run(&[], &["sh", "-c", "echo x > made.txt"]);
    assert_eq!(f.check_runs()[0]["clean"], false, "made mid-run");
    // There before it.
    f.check_run(&[], &["true"]);
    assert_eq!(f.check_runs()[0]["clean"], false, "there at the start");
}

#[test]
fn check_run_records_the_merge_base_and_the_steps_the_command_wrote() {
    let f = Fixture::new();
    let main = git(&f.repo, &["rev-parse", "HEAD"]);
    git(&f.repo, &["switch", "-qc", "feat"]);
    std::fs::write(f.repo.join("a.txt"), "a\n").unwrap();
    git(&f.repo, &["add", "a.txt"]);
    git(&f.repo, &["commit", "-qm", "a"]);
    let steps = r#"for s in '{"name":"fmt","status":"pass","secs":1}' '{"name":"ui","status":"skip","detail":"pnpm not found"}' '{"name":"tests","status":"pass","secs":12,"detail":null}'; do echo "$s" >> "$JKB_CHECK_STEPS"; done"#;
    let (code, _, err) = f.check_run(&["--base", "main"], &["sh", "-c", steps]);
    assert_eq!(code, 0, "{err}");
    let run = &f.check_runs()[0];
    assert_eq!(run["base"], main);
    let got = run["steps"].as_array().unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(got[1]["status"], "skip");
    assert_eq!(got[1]["detail"], "pnpm not found");
    // A malformed line records the run with no steps, and says so once.
    let (code, _, err) = f.check_run(
        &[],
        &[
            "sh",
            "-c",
            r#"echo '{"name":"a","status":"ok"}' >> "$JKB_CHECK_STEPS""#,
        ],
    );
    assert_eq!(code, 0);
    assert!(err.contains("not a step"), "{err}");
    assert!(f.check_runs()[0]["steps"].is_null());
}

#[test]
fn a_refused_record_keeps_the_command_s_exit_status() {
    let f = Fixture::new();
    let (code, _, err) = f.check_run(&["--task", "task:no-such-task"], &["sh", "-c", "exit 4"]);
    assert_eq!(code, 4, "{err}");
    assert!(err.contains("not recorded"), "{err}");
    let (code, _, _) = f.check_run(&["--task", "task:no-such-task"], &["true"]);
    assert_eq!(code, 0);
    assert!(f.check_runs().is_empty());
}

#[test]
fn check_reuse_follows_the_tree_and_the_merge_base() {
    let f = Fixture::new();
    git(&f.repo, &["switch", "-qc", "feat"]);
    std::fs::write(f.repo.join("a.txt"), "a\n").unwrap();
    git(&f.repo, &["add", "a.txt"]);
    git(&f.repo, &["commit", "-qm", "a"]);
    let check = ["sh", "-c", "exit 0"];
    assert_eq!(
        f.check_reuse(&["--base", "main"], &check),
        1,
        "nothing recorded yet"
    );
    f.check_run(&["--base", "main"], &check);
    assert_eq!(f.check_reuse(&["--base", "main"], &check), 0);
    assert_eq!(f.check_reuse(&[], &check), 1, "another base is another key");
    assert_eq!(
        f.check_reuse(&["--base", "main"], &["true"]),
        1,
        "another command"
    );
    // A new commit with the same tree (a reworded message) keeps the run.
    git(&f.repo, &["commit", "-q", "--amend", "-m", "reworded"]);
    assert_eq!(f.check_reuse(&["--base", "main"], &check), 0);
    // A change to a file does not.
    std::fs::write(f.repo.join("a.txt"), "b\n").unwrap();
    assert_eq!(
        f.check_reuse(&["--base", "main"], &check),
        1,
        "a dirty checkout"
    );
    git(&f.repo, &["commit", "-qam", "b"]);
    assert_eq!(
        f.check_reuse(&["--base", "main"], &check),
        1,
        "an amended tree"
    );
    // A failing run on the same tree after a pass is not hidden behind it.
    f.check_run(&["--base", "main"], &check);
    assert_eq!(f.check_reuse(&["--base", "main"], &check), 0);
    f.check_run(&["--base", "main"], &["sh", "-c", "exit 1"]);
    assert_eq!(
        f.check_reuse(&["--base", "main"], &check),
        0,
        "a different command"
    );
}

/// **A step that reads history is not reused across a rewritten history.** Reuse is keyed on the
/// tree, and check.sh's `personal identifiers` step scans the messages of the commits since the
/// merge-base, which the tree does not fix; so its scope states the commits it scans as its reach
/// (the real emission is pinned by `scripts/tests/dev-scripts.test.sh` case 36). Here a planted
/// `scripts/check.sh` states its reach the same way: a reworded HEAD with the same tree is refused,
/// naming the step, while the history it scanned is still granted.
#[test]
fn a_reworded_commit_is_not_covered_by_a_run_that_scanned_the_old_message() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::new();
    let script = f.repo.join("scripts/check.sh");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(
        &script,
        r#"#!/bin/sh
ids="$(git rev-list main..HEAD | awk '{ printf "%s\"%s\"", (NR > 1 ? "," : ""), $0 }')"
printf '{"name":"personal identifiers (scripts/scrub-scan.sh)","status":"pass","secs":null,"detail":null,"reach":[%s]}\n' "$ids" >"$JKB_CHECK_PLAN"
[ "$JKB_CHECK_PLAN_ONLY" = 1 ] && exit 0
printf '{"name":"personal identifiers (scripts/scrub-scan.sh)","status":"pass","secs":1}\n' >>"$JKB_CHECK_STEPS"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&f.repo, &["add", "scripts/check.sh"]);
    git(&f.repo, &["commit", "-qm", "check"]);
    git(&f.repo, &["switch", "-qc", "feat"]);
    std::fs::write(f.repo.join("a.txt"), "a\n").unwrap();
    git(&f.repo, &["add", "a.txt"]);
    git(&f.repo, &["commit", "-qm", "a"]);
    let check = ["./scripts/check.sh", "--fast", "--base", "main"];
    let (code, _, err) = f.check_run(&["--base", "main"], &check);
    assert_eq!(code, 0, "{err}");
    let scanned = git(&f.repo, &["rev-parse", "HEAD"]);
    let scope = f.check_runs()[0]["scope"].clone();
    assert_eq!(scope[0]["reach"], serde_json::json!([scanned]), "{scope}");
    assert_eq!(
        f.check_reuse(&["--base", "main"], &check),
        0,
        "the same history"
    );
    git(&f.repo, &["commit", "-q", "--amend", "-m", "a, reworded"]);
    let out = f
        .jkb()
        .args(["check", "reuse", "--base", "main", "--"])
        .args(check)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "a reworded commit: {said}");
    assert!(
        said.contains(
            "the recorded run ran personal identifiers (scripts/scrub-scan.sh) over only"
        ) && said.contains(&scanned),
        "{said}"
    );
    git(&f.repo, &["reset", "-q", "--hard", &scanned]);
    assert_eq!(
        f.check_reuse(&["--base", "main"], &check),
        0,
        "the scanned history again"
    );
}

/// **A run outlives the harness ticket it started under.** The harness moves a long foreground
/// call to the background and fires `PostToolUse`, which releases the call's ticket; every fast tier
/// runs past that point, so a record presented with the ticket at the end was refused ("missing or
/// wrong bearer token") and no agent's run was ever recorded. Here, through a real `jkb serve`, an
/// implementer's `jkb check run` begins under a ticket the attestation hook minted, and the check
/// itself releases that ticket through the hook mid-run — and the run still records, and a
/// reviewer's `jkb check reuse` on the same tree finds it. The check also asserts that nothing in its
/// environment carries the record credential.
#[test]
fn a_check_run_records_after_its_ticket_is_released_mid_run() {
    let f = Fixture::new();
    let uid = f.add_task("checked past its ticket");
    let home = f.home.path();
    let operator = |args: &[&str]| {
        f.jkb().env("HOME", home).args(args).assert().success();
    };
    operator(&["role", "rotate-container", "--write"]);
    operator(&["role", "map", "jkb-implementer", "implementer"]);
    let token = home.join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let in_container = || {
        let mut cmd = jkb(None);
        cmd.current_dir(&f.repo)
            .env("HOME", home)
            .env("JKB_REMOTE", &url)
            .env_remove("JKB_DB");
        cmd
    };
    let hook = |payload: &serde_json::Value| -> String {
        use std::io::Write as _;
        let mut child = in_container()
            .args(["attest", "hook"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };

    // The check: release this tool call's ticket as the harness would, prove it dead, prove no
    // record credential reached it, and pass. Kept outside the checkout, so the tree stays clean.
    let jkb_bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_jkb"));
    let post = serde_json::json!({
        "hook_event_name": "PostToolUse", "session_id": "sess-1", "tool_use_id": "tool-1",
        "agent_id": "ag-1", "agent_type": "jkb-implementer", "tool_name": "Bash",
        "tool_input": { "command": "jkb check run" },
    });
    let script = home.join("check.sh");
    std::fs::write(
        &script,
        format!(
            "if env | grep -q '=c_'; then echo 'a record credential leaked' >&2; exit 9; fi\n\
             printf '%s' '{post}' | \"$1\" attest hook >/dev/null\n\
             if \"$1\" role whoami >/dev/null 2>&1; then echo 'the ticket lived' >&2; exit 8; fi\n\
             echo checked\n"
        ),
    )
    .unwrap();
    let argv = ["sh", script.to_str().unwrap(), jkb_bin.to_str().unwrap()];

    // The hook's view of the line; the ticket is the tool call's, whatever the line names.
    let line = format!("jkb check run --task {uid} -- sh check.sh");
    let pre = hook(&serde_json::json!({
        "hook_event_name": "PreToolUse", "session_id": "sess-1", "tool_name": "Bash",
        "tool_use_id": "tool-1", "agent_id": "ag-1", "agent_type": "jkb-implementer",
        "tool_input": { "command": line, "description": "d" },
    }));
    let log = std::fs::read_to_string(home.join(".jkb/logs/attest-hook.log")).unwrap_or_default();
    let v: serde_json::Value = serde_json::from_str(&pre).unwrap_or_else(|_| panic!("{pre} {log}"));
    let ticket = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap_or_else(|| panic!("{pre} {log}"))
        .split_once("JKB_ATTEST=")
        .unwrap()
        .1
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let out = in_container()
        .env("JKB_ATTEST", &ticket)
        .args(["check", "run", "--task", &uid, "--"])
        .args(argv)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("checked"),
        "{out:?}"
    );
    assert!(!stderr.contains("not recorded"), "{stderr}");
    assert!(
        stderr.contains("check run #") && stderr.contains("recorded"),
        "{stderr}"
    );

    let runs = f.check_runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["recorder"], "jkb-implementer@ag-1");
    assert_eq!(runs[0]["recorder_role"], "implementer");
    assert_eq!(runs[0]["task"], uid.as_str());
    assert_eq!(runs[0]["clean"], true);
    assert_eq!(f.check_reuse(&[], &argv), 0, "the next round reuses it");
}

/// A `jkb serve` on a port held by the caller (`jkb_daemon::testing::HeldPort`), so a test can stop it
/// and start another on the same port: a client keys the drop directory by its daemon's port.
fn serve_on(f: &Fixture, port: u16, token: &Path) -> Serve {
    use std::io::BufRead as _;
    let mut child = f
        .jkb()
        .args([
            "serve",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--token-file",
        ])
        .arg(token)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let serve = Serve(child);
    let banner = std::io::BufReader::new(stdout)
        .lines()
        .next()
        .unwrap()
        .unwrap();
    assert!(banner.contains(&format!(":{port}")), "{banner}");
    serve
}

/// **A run whose post fails is collected from its drop.** The daemon the run began on is gone by the
/// run's end, so its `check.finish` cannot be sent: the run drops its result in the daemon's drop
/// directory, says so, and keeps the command's exit status; the next `jkb serve` on that port
/// collects it at its start, and the run reads as finished — collected from its drop file — and is
/// reused.
#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "jkb serve binds a port this test holds (jkb_daemon::testing::HeldPort), which only \
              Linux's SO_REUSEADDR rule allows"
)]
fn a_run_whose_post_fails_is_collected_from_its_drop() {
    let f = Fixture::new();
    let token = f.home.path().join("daemon/token");
    // Held for the whole test: both daemons bind it, and nothing else can take it between them.
    let held = jkb_daemon::testing::HeldPort::new().unwrap();
    let port = held.port();
    let first = serve_on(&f, port, &token);
    let url = format!("http://127.0.0.1:{port}");
    let gate = f.home.path().join("gate");
    let script = f.home.path().join("wait.sh");
    std::fs::write(
        &script,
        format!(
            "while [ ! -e '{}' ]; do sleep 0.05; done\necho checked\n",
            gate.display()
        ),
    )
    .unwrap();
    let argv = ["sh", script.to_str().unwrap()];
    let child = jkb(None)
        .current_dir(&f.repo)
        .env("HOME", f.home.path())
        .env("JKB_REMOTE", &url)
        .env("JKB_REMOTE_TOKEN_FILE", &token)
        .env_remove("JKB_DB")
        .args(["check", "run", "--"])
        .args(argv)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Begun: the run's row is allocated, running.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while f.check_runs().is_empty() {
        assert!(std::time::Instant::now() < until, "never began");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(f.check_runs()[0]["state"], "running");
    assert_eq!(
        f.check_reuse(&[], &argv),
        1,
        "a running row is never reused"
    );
    drop(first);
    std::fs::write(&gate, "").unwrap();
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "the command's own status: {stderr}");
    assert!(
        stderr.contains("jkb check: the run was not recorded (check.finish): "),
        "{stderr}"
    );
    let commit = git(&f.repo, &["rev-parse", "HEAD"]);
    assert!(
        stderr.contains(&format!(
            "'s result for jkb serve to collect; confirm with jkb check show {commit}"
        )),
        "{stderr}"
    );

    let _second = serve_on(&f, port, &token);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while f.check_runs()[0]["state"] != "finished" {
        assert!(
            std::time::Instant::now() < until,
            "not collected: {:?}",
            f.check_runs()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let run = &f.check_runs()[0];
    assert_eq!(run["finished_via"], "drop");
    assert_eq!(run["outcome"], "pass");
    let shown = f.jkb().args(["check", "show"]).output().unwrap();
    assert!(
        String::from_utf8_lossy(&shown.stdout).contains("(collected from its drop file)"),
        "{shown:?}"
    );
    assert_eq!(f.check_reuse(&[], &argv), 0, "the collected run is reused");
}

/// A run killed before its end leaves its row running, which `check show` lists as running and
/// `check reuse` never counts.
#[test]
fn a_run_killed_before_its_end_shows_as_running() {
    let f = Fixture::new();
    let token = f.home.path().join("daemon/token");
    let (_serve, url) = Serve::start(&f, &token);
    let argv = ["sh", "-c", "kill -9 $PPID; sleep 1"];
    let out = jkb(None)
        .current_dir(&f.repo)
        .env("HOME", f.home.path())
        .env("JKB_REMOTE", &url)
        .env("JKB_REMOTE_TOKEN_FILE", &token)
        .env_remove("JKB_DB")
        .args(["check", "run", "--"])
        .args(argv)
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    let runs = f.check_runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["state"], "running");
    let shown = f.jkb().args(["check", "show"]).output().unwrap();
    let text = String::from_utf8_lossy(&shown.stdout);
    assert!(text.contains("  running    since "), "{text}");
    assert_eq!(f.check_reuse(&[], &argv), 1);
}

impl Fixture {
    /// Start `uid` on a new branch `branch` in the main checkout, commit `file` there, and record
    /// a review of it with one concern (no must-fix); the reviewed commit's id. Leaves `main`
    /// checked out.
    fn reviewed_on(&self, uid: &str, branch: &str, file: &str) -> String {
        self.jkb()
            .args(["task", "start", uid, "--branch", branch, "--onto", "main"])
            .assert()
            .success();
        git(&self.repo, &["checkout", "-q", "-b", branch]);
        commit_in(&self.repo, file, "work\n", &format!("add {file}"));
        let ns = format!("reviews/{branch}");
        self.add_concern(&ns, "a nit");
        self.jkb()
            .args([
                "task",
                "review",
                "record",
                "--branch",
                branch,
                "--findings",
                &ns,
            ])
            .assert()
            .success();
        let sha = git(&self.repo, &["rev-parse", "HEAD"]);
        git(&self.repo, &["checkout", "-q", "main"]);
        sha
    }

    fn reconcile(&self, args: &[&str]) -> std::process::Output {
        self.jkb()
            .args(["task", "reconcile"])
            .args(args)
            .output()
            .unwrap()
    }
}

/// The tasks [`reconcile_proposes_landed_tasks_and_closes_only_confirmed_proposals`] judges.
struct Reconciled {
    fixture: Fixture,
    /// Reviewed at a commit fast-forwarded into `main`.
    landed: String,
    /// That commit.
    landed_sha: String,
    /// Reviewed on a branch that never reached `main`.
    unmerged: String,
    /// Reviewed at a commit on `main`, with an open subtask.
    with_subtask: String,
    /// Names `src/gone.rs:1`, a file deleted on `main`.
    obsolete: String,
    /// Never started; a legacy `reviewed=` tag names a commit on `main`.
    never_started: String,
}

impl Reconciled {
    fn new() -> Self {
        let f = Fixture::new();
        std::fs::create_dir_all(f.repo.join("src")).unwrap();
        commit_in(&f.repo, "src/gone.rs", "fn gone() {}\n", "add gone");
        git(&f.repo, &["rm", "-q", "src/gone.rs"]);
        git(&f.repo, &["commit", "-qm", "remove gone"]);

        let landed = f.add_task("landed through the old queue");
        let landed_sha = f.reviewed_on(&landed, "feat-a", "a.txt");
        git(&f.repo, &["merge", "-q", "--ff-only", "feat-a"]);
        let unmerged = f.add_task("still on its branch");
        f.reviewed_on(&unmerged, "feat-b", "b.txt");
        let with_subtask = f.add_task("landed, with a subtask open");
        f.reviewed_on(&with_subtask, "feat-h", "h.txt");
        git(&f.repo, &["merge", "-q", "--ff-only", "feat-h"]);
        f.jkb_in_t()
            .args(["--global", "task", "add", "the open subtask", "--under"])
            .arg(&with_subtask)
            .assert()
            .success();
        let obsolete = f.add_task("fix the parser at src/gone.rs:1");
        let never_started = f.add_task("never started, legacy review tag");
        let on_main = git(&f.repo, &["rev-parse", "main~3"]);
        for (uid, tag) in [
            (&obsolete, "repo=proj".to_owned()),
            (&never_started, "repo=proj".to_owned()),
            (&never_started, format!("reviewed={on_main}")),
        ] {
            f.jkb()
                .args(["--global", "task", "tag", "set", uid, &tag])
                .assert()
                .success();
        }
        Self {
            fixture: f,
            landed,
            landed_sha,
            unmerged,
            with_subtask,
            obsolete,
            never_started,
        }
    }
}

/// **`jkb task reconcile` proposes, and closes only what a person confirms.** A task reviewed at a
/// commit that reached trunk is proposed, one reviewed on an unmerged branch is not, and one whose
/// named file is gone from trunk is flagged obsolete. `--confirm` closes a proposal and records the
/// reviewed commit on the transition; it refuses a non-proposal, an `open` task (with the remedy)
/// and a task with an open subtask, leaving each as it was.
#[test]
fn reconcile_proposes_landed_tasks_and_closes_only_confirmed_proposals() {
    let t = Reconciled::new();
    let fx = &t.fixture;

    let out = fx.reconcile(&["--json"]);
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let entry = |key: &str, uid: &str| {
        report[key]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["uid"] == uid)
            .cloned()
    };
    let proposal = entry("landed", &t.landed).expect("the landed task is proposed");
    assert_eq!(proposal["sha"], t.landed_sha.as_str());
    assert_eq!(proposal["source"], "review");
    assert_eq!(proposal["subject"], "add a.txt");
    assert!(
        entry("landed", &t.unmerged).is_none(),
        "an unmerged review is proposed: {report}"
    );
    assert!(entry("landed", &t.with_subtask).is_some(), "{report}");
    let tagged = entry("landed", &t.never_started).expect("a tag is evidence too");
    assert_eq!(tagged["source"], "tag");
    assert_eq!(report["obsolete"].as_array().unwrap().len(), 1, "{report}");
    let stale = entry("obsolete", &t.obsolete).expect("the gone file is flagged");
    assert_eq!(stale["reason"], "file_gone");
    assert_eq!(stale["refs"][0]["at_trunk"], "absent");
    assert_eq!(
        fx.status_of(&t.landed),
        "needs_review",
        "the report changed nothing"
    );

    let out = fx.reconcile(&["--confirm", &t.landed, "--json"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fx.status_of(&t.landed), "done");
    let why = fx
        .jkb()
        .args(["--global", "task", "why", &t.landed, "--json"])
        .output()
        .unwrap();
    let why: serde_json::Value = serde_json::from_slice(&why.stdout).unwrap();
    let last = why["history"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["event"], "observed_landed", "{why}");
    assert_eq!(last["commit"], t.landed_sha.as_str(), "{why}");

    for (uid, status, expect) in [
        (&t.unmerged, "needs_review", "is not on"),
        (&t.never_started, "open", "--status done"),
        (&t.with_subtask, "needs_review", "subtask"),
    ] {
        let out = fx.reconcile(&["--confirm", uid, "--json"]);
        assert!(!out.status.success(), "{uid} closed: {out:?}");
        let verdict: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(verdict[0]["closed"], false, "{verdict}");
        let reason = verdict[0]["held"].as_str().unwrap();
        assert!(reason.contains(expect), "{uid}: {reason}");
        assert_eq!(fx.status_of(uid), status);
    }
}

/// Point `origin/HEAD` at a remote-tracking `origin/<branch>` cut at `at`.
fn point_origin_head_at(repo: &Path, branch: &str, at: &str) {
    git(
        repo,
        &["update-ref", &format!("refs/remotes/origin/{branch}"), at],
    );
    git(
        repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            &format!("refs/remotes/origin/{branch}"),
        ],
    );
}

/// Record `fleet/stage` as a staging branch: a task's work lands on it. The branch must exist
/// first, as a land target has to.
fn stage_a_task_onto_fleet_stage(fx: &Fixture) {
    let staged = fx.add_task("building on the staging batch");
    fx.jkb()
        .args([
            "task",
            "start",
            &staged,
            "--branch",
            "feat-s",
            "--onto",
            "fleet/stage",
        ])
        .assert()
        .success();
}

/// **Reconcile never judges against a staging branch `origin/HEAD` names.** A clone made from a
/// worktree leaves `origin/HEAD` naming the branch that was checked out there, a staging branch as
/// easily as `main`; read on trust, it measured the tasks against a branch that had not taken the
/// latest landings and proposed half of them. Here `origin/HEAD` names a staging branch (a task's
/// land target) cut before the landed task's commit: the run uses `main`, says so in both outputs,
/// and still proposes the task.
#[test]
fn reconcile_uses_the_default_branch_when_origin_head_names_a_staging_branch() {
    let t = Reconciled::new();
    let fx = &t.fixture;
    let before = git(&fx.repo, &["rev-parse", &format!("{}~1", t.landed_sha)]);
    point_origin_head_at(&fx.repo, "fleet/stage", &before);
    stage_a_task_onto_fleet_stage(fx);

    let out = fx.reconcile(&["--json"]);
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["trunk"], "main", "{report}");
    assert_eq!(
        report["trunk_commit"],
        git(&fx.repo, &["rev-parse", "main"]).as_str(),
        "{report}"
    );
    assert!(
        report["landed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["uid"] == t.landed.as_str()),
        "judged against the staging branch, the landed task went unproposed: {report}"
    );

    let out = fx.reconcile(&[]);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("proj against main ("), "{text}");
}

/// **A repository whose default branch has none of the four default names reconciles against
/// it.** `origin/HEAD` names `origin/production`, and no `main`, `master`, `trunk` or `develop`
/// exists: the run judges against `origin/production` and proposes the task landed there. Then,
/// with `origin/HEAD` on a staging branch and still no default name to fall back on, it refuses,
/// naming the staging branch, with the `set-head` remedy that case needs.
#[test]
fn reconcile_judges_against_a_default_branch_with_no_default_name() {
    let t = Reconciled::new();
    let fx = &t.fixture;
    let main = git(&fx.repo, &["rev-parse", "main"]);
    git(&fx.repo, &["branch", "-m", "main", "production"]);
    git(
        &fx.repo,
        &["update-ref", "refs/remotes/origin/fleet/stage", &main],
    );
    stage_a_task_onto_fleet_stage(fx);
    point_origin_head_at(&fx.repo, "production", &main);

    let out = fx.reconcile(&["--json"]);
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["trunk"], "origin/production", "{report}");
    assert_eq!(report["trunk_commit"], main.as_str(), "{report}");
    assert!(
        report["landed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["uid"] == t.landed.as_str()),
        "{report}"
    );

    point_origin_head_at(&fx.repo, "fleet/stage", &main);
    let out = fx.reconcile(&["--json"]);
    assert!(!out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("`origin/fleet/stage`, a staging branch"),
        "{err}"
    );
    assert!(err.contains("git remote set-head origin"), "{err}");
}

impl Fixture {
    /// Add `facet=value` to a task.
    fn tag(&self, uid: &str, facet_value: &str) {
        self.jkb()
            .args(["--global", "task", "tag", "add", uid, facet_value])
            .assert()
            .success();
    }

    /// The task's `facet` value, as `task show --json` lists it.
    fn facet_of(&self, uid: &str, facet: &str) -> Option<String> {
        let out = self
            .jkb()
            .args(["--global", "task", "show", uid, "--json"])
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["tags"]
            .as_array()?
            .iter()
            .find(|t| t["facet"] == facet)
            .and_then(|t| t["value"].as_str())
            .map(str::to_owned)
    }
}

/// **The incident, end to end.** A swarm group of three on one branch, whose members were never
/// claimed or started by hand: starting the lead starts them, so the queue's landing of the branch
/// records every one of them, and exits 0. Before, the members were `open`, the lifecycle defines no
/// landing from there, and only the lead was recorded (exec-1094, 2027-01-01).
#[test]
fn a_group_started_by_its_lead_lands_whole() {
    let f = Fixture::new();
    // The members are filed before the lead, so the landing asks them first.
    let first = f.add_task("first member");
    let lead = f.add_task("the lead");
    let second = f.add_task("second member");
    for uid in [&lead, &first, &second] {
        f.tag(uid, &format!("swarm-lead={lead}"));
    }
    git(&f.repo, &["checkout", "-q", "-b", "group"]);
    commit_in(&f.repo, "g.txt", "group work\n", "group work");
    git(&f.repo, &["checkout", "-q", "main"]);
    f.jkb()
        .args([
            "task", "start", &lead, "--branch", "group", "--onto", "main",
        ])
        .assert()
        .success();
    for uid in [&first, &second] {
        assert_eq!(f.status_of(uid), "in_progress", "{uid} was not started");
        assert_eq!(f.facet_of(uid, "branch").as_deref(), Some("group"));
    }

    git(&f.repo, &["merge", "-q", "--ff-only", "group"]);
    let out = f
        .jkb()
        .args(["--json", "task", "landed", "group", "--onto", "main"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut landed: Vec<&str> = v["landed"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|u| u.as_str())
        .collect();
    landed.sort_unstable();
    let mut all = vec![lead.as_str(), first.as_str(), second.as_str()];
    all.sort_unstable();
    assert_eq!(landed, all, "{v}");
    assert!(v["held"].as_array().unwrap().is_empty(), "{v}");
    for uid in [&lead, &first, &second] {
        assert_eq!(f.status_of(uid), "done", "{uid}");
    }
}

/// A task carrying a landed branch that was never started has no landing recorded — the lifecycle
/// defines none from `open` — so `task landed` records the rest, names it with the remedy, and exits
/// non-zero rather than letting the queue's caller believe it landed. The open task is left as it
/// was, with no new row.
#[test]
fn a_landing_leaving_an_open_task_on_the_branch_fails() {
    let f = Fixture::new();
    let started = f.add_task("started on the branch");
    let stray = f.add_task("never started");
    git(&f.repo, &["checkout", "-q", "-b", "feat"]);
    commit_in(&f.repo, "f.txt", "work\n", "feature work");
    git(&f.repo, &["checkout", "-q", "main"]);
    f.jkb()
        .args([
            "task", "start", &started, "--branch", "feat", "--onto", "main",
        ])
        .assert()
        .success();
    let repo = f
        .facet_of(&started, "repo")
        .expect("start records the repo");
    f.tag(&stray, "branch=feat");
    f.tag(&stray, &format!("repo={repo}"));
    let rows = f.history_of(&stray).len();

    git(&f.repo, &["merge", "-q", "--ff-only", "feat"]);
    let out = f
        .jkb()
        .args(["task", "landed", "feat", "--onto", "main"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("{stray} not recorded")),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("jkb task start {stray} --branch feat --onto main")),
        "{stderr}"
    );
    assert!(
        stderr.contains("1 task(s) on feat recorded nothing"),
        "{stderr}"
    );
    assert!(
        !stderr.contains(&format!("{started} not recorded")),
        "{stderr}"
    );
    assert_eq!(f.status_of(&started), "done", "the rest is still recorded");
    assert_eq!(f.status_of(&stray), "open");
    assert_eq!(
        f.history_of(&stray).len(),
        rows,
        "nothing was recorded for it"
    );
}
