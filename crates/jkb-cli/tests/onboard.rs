//! `jkb onboard` end to end, over a temp database and a temp checkout: the preview writes nothing,
//! the setup writes nothing into the checkout but an imported task file's `^id` stamps, once, the
//! repo key's resolution and refusals, task-file mounts,
//! the root found without git, remote mode, `onboard new`, and the inventory's facts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use assert_cmd::prelude::*;
use predicates::prelude::*;
use tempfile::TempDir;

mod common;
use common::Daemon;

/// A `jkb` naming no database, isolated from the developer's git, remote mode and container. The one
/// place this file spawns `jkb`.
fn jkb_bare(home: &Path) -> Command {
    let mut cmd = Command::cargo_bin("jkb").unwrap();
    common::isolate_git_env(&mut cmd);
    common::isolate_remote_env(&mut cmd);
    common::isolate_container_env(&mut cmd);
    cmd.env("HOME", home)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"));
    cmd
}

/// The one place this file spawns `git`.
fn git_cmd(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    common::isolate_git_env(&mut cmd);
    cmd
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_cmd(dir, args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn the_onboard_fixtures_do_not_inherit_a_repository() {
    let tmp = TempDir::new().unwrap();
    common::assert_jkb_isolated("the onboard jkb fixture", &jkb_bare(tmp.path()));
    common::assert_isolated(
        "the onboard git fixture",
        &git_cmd(Path::new("/somewhere"), &["status"]),
    );
}

struct Fixture {
    tmp: TempDir,
    home: PathBuf,
    db: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let db = tmp.path().join("jkb.db");
        Self { tmp, home, db }
    }

    fn jkb(&self) -> Command {
        let mut cmd = jkb_bare(&self.home);
        cmd.arg("--db").arg(&self.db);
        cmd
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let out = self.jkb().arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stdout)))
    }

    /// A git checkout at `<tmp>/<name>` holding `files`, canonical.
    fn checkout(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = self.tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        for (path, body) in files {
            let p = dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        dir.canonicalize().unwrap()
    }

    fn changelog_len(&self) -> i64 {
        if !self.db.exists() {
            return 0;
        }
        self.sql_count("SELECT count(*) FROM changelog WHERE ?1 = ?1", "")
    }

    fn sql_count(&self, sql: &str, arg: &str) -> i64 {
        let (sql, arg) = (sql.to_owned(), arg.to_owned());
        jkb_core::Db::open(&self.db)
            .unwrap()
            .read(move |c| Ok(c.query_row(&sql, [&arg], |r| r.get(0))?))
            .unwrap()
    }
}

/// The blake3 of every file under `dir` but `.git`, by relative path.
fn hashes(dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p.strip_prefix(dir).unwrap().to_string_lossy().into_owned();
                out.insert(
                    rel,
                    blake3::hash(&std::fs::read(&p).unwrap())
                        .to_hex()
                        .to_string(),
                );
            }
        }
    }
    out
}

/// Assert the checkout at `repo` is `before` byte for byte, but for `task_file`, whose every line is
/// the line it was with at most a ` ^<id>` appended — and every checkbox line carries one. Answers the
/// stamped task file.
fn assert_only_stamped(repo: &Path, before: &BTreeMap<String, String>, task_file: &str) -> String {
    let now = hashes(repo);
    for (path, hash) in before {
        if path != task_file {
            assert_eq!(now.get(path), Some(hash), "{path} was written");
        }
    }
    assert_eq!(now.len(), before.len(), "a file was added or removed");
    let original = REPO_FILES.iter().find(|(p, _)| *p == task_file).unwrap().1;
    let stamped = std::fs::read_to_string(repo.join(task_file)).unwrap();
    let (old, new): (Vec<&str>, Vec<&str>) =
        (original.lines().collect(), stamped.lines().collect());
    assert_eq!(
        old.len(),
        new.len(),
        "lines were added or removed:\n{stamped}"
    );
    for (o, n) in old.iter().zip(&new) {
        if o.trim_start().starts_with("- [") {
            let rest = n
                .strip_prefix(o)
                .unwrap_or_else(|| panic!("`{o}` became `{n}`"));
            let id = rest
                .strip_prefix(" ^")
                .unwrap_or_else(|| panic!("`{n}` has no stamp"));
            assert!(!id.is_empty() && !id.contains(' '), "`{n}`");
        } else {
            assert_eq!(o, n, "a non-task line changed");
        }
    }
    stamped
}

const REPO_FILES: &[(&str, &str)] = &[
    ("README.md", "# Thing\n\nWhat it is.\n"),
    ("CLAUDE.md", "# Rules\n"),
    ("docs/backend.md", "# Backend\n"),
    ("design/design.md", "# Design\n\n## D1: Foundations\n"),
    (
        "design/tasks.md",
        "# Tasks\n\n## Backend\n\n- [ ] Build the API\n- [x] Pick a database\n",
    ),
    ("src/main.rs", "fn main() {} // TODO: handle errors\n"),
];

#[test]
fn the_preview_writes_nothing_and_the_setup_never_writes_the_checkout() {
    let f = Fixture::new();
    let repo = f.checkout("thing", REPO_FILES);
    let before_files = hashes(&repo);
    let before = f.changelog_len();
    let preview = f.json(&["onboard", repo.to_str().unwrap()]);
    assert_eq!(f.changelog_len(), before, "the preview wrote nothing");
    assert_eq!(preview["repo"], "thing");
    assert_eq!(preview["applied"], false);
    let todo: Vec<&str> = preview["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["done"] == false)
        .map(|a| a["action"].as_str().unwrap())
        .collect();
    assert_eq!(todo, ["ns_mk", "root_mount", "triage_step"]);

    let applied = f.json(&[
        "onboard",
        repo.to_str().unwrap(),
        "--apply",
        "--tasks",
        "design/tasks.md",
    ]);
    assert_eq!(applied["applied"], true);
    let checks = &applied["status"]["checks"];
    let state = |name: &str| {
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()["state"]
            .clone()
    };
    assert_eq!(state("repo"), "done");
    assert_eq!(state("triage_step"), "done");
    assert_eq!(state("gate"), "missing");
    // The promise: nothing in the checkout is written but the `^id` each line of the imported task
    // file gets, once, on its first import (the operator's decision).
    let stamped = assert_only_stamped(&repo, &before_files, "design/tasks.md");
    let after_apply = hashes(&repo);

    // Both mounts are import-mode, so a sync of everything writes nothing more.
    f.jkb().arg("sync").assert().success();
    assert_eq!(hashes(&repo), after_apply, "a sync wrote the checkout");
    assert_eq!(
        std::fs::read_to_string(repo.join("design/tasks.md")).unwrap(),
        stamped
    );
    let mounts = f.json(&["mount", "ls"]);
    for m in mounts.as_array().unwrap() {
        assert_eq!(m["sync_mode"], "import", "{m}");
    }
    // The tasks file's items landed in the repo's triage step.
    let in_inbox = f.sql_count(
        "SELECT count(*) FROM items t JOIN containment c ON c.child_item_id = t.id
           JOIN items s ON s.id = c.parent_item_id
          WHERE s.uid = ?1 AND t.kind = 'task'",
        "step:inbox@thing",
    );
    assert_eq!(
        in_inbox, 2,
        "both tasks of design/tasks.md are in the inbox"
    );
    // The README and the docs are searchable through the root mount.
    for doc in ["README.md", "CLAUDE.md", "docs/backend.md"] {
        let uri = format!("file://{}/{doc}", repo.display());
        assert_eq!(
            f.sql_count("SELECT count(*) FROM bindings WHERE uri = ?1", &uri),
            1,
            "{doc} is imported"
        );
    }
    assert_eq!(
        f.sql_count(
            "SELECT count(*) FROM bindings WHERE uri = ?1",
            &format!("file://{}/src/main.rs", repo.display()),
        ),
        0,
        "the root mount imports only the README, the top-level Markdown and docs/"
    );

    // A second apply finds every action done and writes nothing.
    let before = f.changelog_len();
    let again = f.json(&[
        "onboard",
        repo.to_str().unwrap(),
        "--apply",
        "--tasks",
        "design/tasks.md",
    ]);
    assert!(
        again["actions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["done"] == true),
        "{again}"
    );
    assert_eq!(f.changelog_len(), before, "the second apply wrote nothing");
}

#[test]
fn the_repo_key_comes_from_a_mount_or_the_directory_and_a_collision_is_refused() {
    let f = Fixture::new();
    let repo = f.checkout("Some Dir", REPO_FILES);
    // By name: the directory, slugged.
    let out = f.json(&["onboard", repo.to_str().unwrap()]);
    assert_eq!(out["repo"], "some-dir");
    // From a mount at a sub-path, which sits under repos/<key>.
    f.jkb()
        .args(["mount", "create", "repos/ct/design"])
        .arg(repo.join("design"))
        .args(["--mode", "import"])
        .assert()
        .success();
    // A mount over the root that is outside `repos/` names no repo, however close it is.
    f.jkb()
        .args(["mount", "create", "notes/ct"])
        .arg(&repo)
        .args(["--mode", "import", "--include", "README.md"])
        .assert()
        .success();
    let out = f.json(&["onboard", repo.join("src").to_str().unwrap()]);
    assert_eq!(out["repo"], "ct");
    let root_mount = out["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "root_mount")
        .unwrap()
        .clone();
    assert_eq!(
        root_mount["done"], false,
        "a sub-path mount is not a root mount"
    );
    // Another checkout under the same key is refused, naming --name.
    let other = f.checkout("ct", &[("README.md", "# Other\n")]);
    f.jkb()
        .args(["onboard", other.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--name"));
    let out = f.json(&["onboard", other.to_str().unwrap(), "--name", "ct-2"]);
    assert_eq!(out["repo"], "ct-2");
}

/// Code Factory asks `onboard.status` by the folder name as the repos folder lists it; a mixed-case
/// folder still reads the repo the CLI set up under its key.
#[test]
fn a_mixed_case_folder_reads_the_repo_the_setup_made() {
    let f = Fixture::new();
    let repo = f.checkout("MyApp", REPO_FILES);
    let applied = f.json(&["onboard", repo.to_str().unwrap(), "--apply"]);
    assert_eq!(applied["repo"], "myapp");
    // What the dialog sends: `{"op":"onboard.status","repo":"MyApp"}`.
    let status = f.json(&["onboard", "status", "MyApp"]);
    assert_eq!(status["repo"], "myapp");
    assert_eq!(status["triage_exists"], true);
    assert!(status["root_mount"].is_object(), "{status}");
}

#[test]
fn not_a_checkout_is_refused_and_a_linked_worktree_is_found_without_git() {
    let f = Fixture::new();
    let plain = f.tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    f.jkb()
        .args(["onboard", plain.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not inside a git checkout"));

    let repo = f.checkout("main", REPO_FILES);
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ],
    );
    git(
        &repo,
        &["remote", "add", "origin", "git@forge.example:o/main.git"],
    );
    // A key jkb's audited git refuses: the root must be found by looking, not by running git.
    git(
        &repo,
        &[
            "config",
            "--local",
            "http.https://github.com/.extraheader",
            "AUTHORIZATION: basic eDp5",
        ],
    );
    let linked = f.tmp.path().join("linked");
    git(
        &repo,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "-b", "w"],
    );
    let inv = f.json(&["onboard", "inventory", linked.join("src").to_str().unwrap()]);
    assert_eq!(inv["forge"], "forge.example", "{inv}");
    let out = f.json(&["onboard", linked.join("docs").to_str().unwrap()]);
    assert_eq!(
        out["root"],
        linked.canonicalize().unwrap().to_str().unwrap()
    );
}

#[test]
fn onboarding_binds_the_host_so_remote_mode_refuses_it_and_serves_status() {
    let f = Fixture::new();
    let repo = f.checkout("thing", REPO_FILES);
    f.jkb()
        .args(["onboard", repo.to_str().unwrap(), "--apply"])
        .assert()
        .success();
    let token = f.tmp.path().join("token");
    let (mut serve, url) = Daemon::spawn({
        let mut cmd = f.jkb();
        cmd.args(["serve", "--addr", "127.0.0.1:0", "--token-file"])
            .arg(&token);
        cmd
    });
    let client_home = f.tmp.path().join("client");
    std::fs::create_dir_all(&client_home).unwrap();
    let remote = |args: &[&str]| {
        let mut cmd = jkb_bare(&client_home);
        cmd.args(args)
            .env("JKB_REMOTE", &url)
            .env("JKB_REMOTE_TOKEN_FILE", &token)
            .env_remove("JKB_DB");
        cmd
    };
    for refused in [
        vec!["onboard", repo.to_str().unwrap()],
        vec!["onboard", repo.to_str().unwrap(), "--apply"],
        vec!["onboard", "new", "/nowhere/x", "--name", "x"],
    ] {
        remote(&refused)
            .assert()
            .failure()
            .stderr(predicate::str::contains("not available with JKB_REMOTE"));
    }
    let out = remote(&["--json", "onboard", "status", "thing", "--dir"])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let status: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["repo"], "thing");
    assert_eq!(status["triage_exists"], true);
    let prompt = remote(&["onboard", "prompt"]).arg(&repo).output().unwrap();
    assert!(prompt.status.success(), "{prompt:?}");
    assert!(String::from_utf8_lossy(&prompt.stdout).contains("step:inbox@thing"));
    serve.stop();
}

#[test]
fn onboard_new_starts_an_unborn_repo_with_three_files() {
    let f = Fixture::new();
    let busy = f.tmp.path().join("busy");
    std::fs::create_dir_all(&busy).unwrap();
    std::fs::write(busy.join("x"), "").unwrap();
    f.jkb()
        .args(["onboard", "new", busy.to_str().unwrap(), "--name", "busy"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not empty"));

    let fresh = f.tmp.path().join("fresh");
    f.jkb()
        .args([
            "onboard",
            "new",
            fresh.to_str().unwrap(),
            "--name",
            "fresh",
            "--brief",
            "a tiny tool",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("--new"));
    let mut names: Vec<String> = hashes(&fresh).into_keys().collect();
    names.sort();
    assert_eq!(names, ["CLAUDE.md", "README.md", "docs/.keep"]);
    assert!(fresh.join(".git").is_dir());
    assert!(
        !git_cmd(&fresh, &["rev-parse", "--verify", "-q", "HEAD"])
            .output()
            .unwrap()
            .status
            .success(),
        "HEAD is unborn: nothing was committed"
    );
    assert!(std::fs::read_to_string(fresh.join("README.md"))
        .unwrap()
        .contains("a tiny tool"));
    let status = f.json(&["onboard", "status", "fresh"]);
    assert_eq!(status["triage_exists"], true);
    assert!(status["root_mount"].is_object(), "{status}");
}

#[test]
fn the_inventory_reports_facts_only() {
    let f = Fixture::new();
    let repo = f.checkout(
        "inv",
        &[
            (
                "node_modules/x/TODO.md",
                "// TODO: vendored\n- [ ] not ours\n",
            ),
            ("src/lib.rs", "let s = \"\\uXXXX\";\n// TODO: real\n"),
            ("CHANGELOG.md", "# Changes\n\n- [x] shipped it\n"),
            ("Cargo.toml", "[package]\n"),
            (".gitlab-ci.yml", "x: 1\n"),
        ],
    );
    let inv = f.json(&["onboard", "inventory", repo.to_str().unwrap()]);
    let todos = inv["todos"].as_array().unwrap();
    assert_eq!(todos.len(), 1, "{inv}");
    assert_eq!(todos[0]["path"], "src/lib.rs");
    assert_eq!(todos[0]["line"], 2);
    assert!(todos[0]["filed"].is_null());
    assert!(todos[0]["key"]
        .as_str()
        .unwrap()
        .starts_with("todo:src/lib.rs#"));
    let tasks = inv["task_files"].as_array().unwrap();
    assert_eq!(tasks.len(), 1, "{inv}");
    assert_eq!(tasks[0]["path"], "CHANGELOG.md");
    assert_eq!(inv["manifests"], serde_json::json!(["Cargo.toml"]));
    assert_eq!(inv["ci"], serde_json::json!([".gitlab-ci.yml"]));
    let mut keys: Vec<&str> = inv
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "ci",
            "design_notes",
            "docs",
            "forge",
            "gate_candidates",
            "manifests",
            "task_files",
            "todos",
            "tree"
        ],
        "facts only, no conclusion fields"
    );
}
