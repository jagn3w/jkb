//! `jkb onboard` end to end, over a temp database and a temp checkout: the preview writes nothing,
//! the setup writes nothing into the checkout, the repo key's resolution and refusals, the root
//! mount beside a mount already under the checkout,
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

/// The systemic review's layouts as one checkout: a root `tasks.md` with caret-less lines, and
/// `docs/tasks.md` beside `docs/guide.md`, with `[X]`, trailing spaces and CRLF lines in both.
const LAYOUT: &[(&str, &str)] = &[
    ("README.md", "# Thing\n\nWhat it is.\n"),
    ("CLAUDE.md", "# Rules\n"),
    (
        "tasks.md",
        "# Tasks\n\n## Backend\n\n- [ ] Build the API\n- [X] Pick a database   \r\n- [ ] Ship it\r\n",
    ),
    ("docs/guide.md", "# Guide\n\nHow to use it.  \r\n"),
    (
        "docs/tasks.md",
        "## Docs\r\n\r\n- [X] Write the guide  \r\n- [ ] Add a tutorial\n",
    ),
    ("src/main.rs", "fn main() {} // TODO: handle errors\n"),
];

/// The namespace path of the item bound to `uri`, one row per binding.
fn homes_of(f: &Fixture, uri: &str) -> Vec<String> {
    let uri = uri.to_owned();
    jkb_core::Db::open(&f.db)
        .unwrap()
        .read(move |c| {
            let mut stmt = c.prepare(
                "SELECT n.path FROM bindings b
                   JOIN placements p ON p.item_id = b.item_id AND p.role = 'primary'
                   JOIN namespaces n ON n.id = p.namespace_id
                  WHERE b.uri = ?1",
            )?;
            let rows = stmt
                .query_map([&uri], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap()
}

/// The mount, of `mounts`, whose namespace is the longest prefix of `home`.
fn owner<'a>(home: &str, mounts: &[&'a str]) -> &'a str {
    mounts
        .iter()
        .copied()
        .filter(|m| home == *m || home.starts_with(&format!("{m}/")))
        .max_by_key(|m| m.len())
        .unwrap_or_else(|| panic!("{home} is under no mount"))
}

#[test]
fn the_preview_writes_nothing_and_the_setup_never_writes_the_checkout() {
    let f = Fixture::new();
    let repo = f.checkout("thing", LAYOUT);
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

    let applied = f.json(&["onboard", repo.to_str().unwrap(), "--apply"]);
    assert_eq!(applied["applied"], true);
    let checks = &applied["status"]["checks"];
    let check = |name: &str| {
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(check("repo")["state"], "done");
    assert_eq!(check("triage_step")["state"], "done");
    assert_eq!(check("gate")["state"], "missing");
    // Both task lists are inventory, not migrated yet.
    assert_eq!(check("task_files")["state"], "missing");
    let detail = check("task_files")["detail"].as_str().unwrap().to_owned();
    assert!(
        detail.contains("tasks.md") && detail.contains("docs/tasks.md"),
        "{detail}"
    );

    // Onboarding writes nothing to the checkout: not the apply, and not a sync of everything.
    assert_eq!(hashes(&repo), before_files, "the apply wrote the checkout");
    f.jkb().arg("sync").assert().success();
    assert_eq!(hashes(&repo), before_files, "a sync wrote the checkout");
    let mounts = f.json(&["mount", "ls"]);
    let mounts = mounts.as_array().unwrap();
    assert_eq!(mounts.len(), 1, "one mount per repo: {mounts:?}");
    assert_eq!(mounts[0]["namespace"], "repos/thing");
    assert_eq!(mounts[0]["serializer"], "document");
    assert_eq!(mounts[0]["sync_mode"], "import");

    // No task item comes from either list. `docs/guide.md` and `docs/tasks.md` are each bound
    // exactly once, as documents of the root mount. The root `tasks.md` is outside the root mount's
    // include (the top-level README, CLAUDE, AGENTS and CONTRIBUTING by name, and `docs/**/*.md`).
    assert_eq!(
        f.sql_count(
            "SELECT count(*) FROM items WHERE kind = 'task' AND ?1 = ?1",
            ""
        ),
        0,
        "a task list is never imported as tasks"
    );
    for doc in ["README.md", "CLAUDE.md", "docs/guide.md", "docs/tasks.md"] {
        let homes = homes_of(&f, &format!("file://{}/{doc}", repo.display()));
        assert_eq!(homes.len(), 1, "{doc} is bound once: {homes:?}");
        assert!(homes[0].starts_with("repos/thing"), "{doc}: {homes:?}");
    }
    for unbound in ["tasks.md", "src/main.rs"] {
        assert!(
            homes_of(&f, &format!("file://{}/{unbound}", repo.display())).is_empty(),
            "{unbound} is outside the root mount's include"
        );
    }

    // A second apply finds every action done and writes nothing.
    let before = f.changelog_len();
    let again = f.json(&["onboard", repo.to_str().unwrap(), "--apply"]);
    assert!(
        again["actions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["done"] == true),
        "{again}"
    );
    assert_eq!(f.changelog_len(), before, "the second apply wrote nothing");
    assert_eq!(hashes(&repo), before_files);
}

/// A mount already under the checkout (`repos/thing/sub` over `docs/sub`): the root mount excludes
/// its directory, and after a full sync of both every file is bound under exactly one of them.
#[test]
fn a_mount_already_under_the_checkout_keeps_its_files_and_the_root_mount_the_rest() {
    let f = Fixture::new();
    let mut files = LAYOUT.to_vec();
    files.push(("docs/sub/x.md", "# X\n"));
    let repo = f.checkout("thing", &files);
    f.jkb()
        .args(["mount", "create", "repos/thing/sub"])
        .arg(repo.join("docs/sub"))
        .args(["--mode", "import"])
        .assert()
        .success();
    let applied = f.json(&["onboard", repo.to_str().unwrap(), "--apply"]);
    let root = applied["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "root_mount")
        .unwrap()
        .clone();
    assert_eq!(root["exclude"], "{docs/sub/**}", "{root}");
    f.jkb().arg("sync").assert().success();
    let mounts = ["repos/thing", "repos/thing/sub"];
    let mut seen = 0;
    for (rel, _) in &files {
        let homes = homes_of(&f, &format!("file://{}/{rel}", repo.display()));
        if homes.is_empty() {
            continue;
        }
        seen += 1;
        assert_eq!(homes.len(), 1, "{rel} has one binding: {homes:?}");
        let owners: std::collections::BTreeSet<&str> =
            homes.iter().map(|h| owner(h, &mounts)).collect();
        assert_eq!(owners.len(), 1, "{rel}: {homes:?}");
    }
    assert!(seen >= 3, "the fixture's files were synced");
    let home = |rel: &str| homes_of(&f, &format!("file://{}/{rel}", repo.display()));
    assert_eq!(owner(&home("docs/sub/x.md")[0], &mounts), "repos/thing/sub");
    assert_eq!(owner(&home("docs/guide.md")[0], &mounts), "repos/thing");
}

#[test]
fn a_task_list_is_never_mounted_so_tasks_is_no_flag() {
    let f = Fixture::new();
    let repo = f.checkout("thing", LAYOUT);
    f.jkb()
        .args(["onboard", repo.to_str().unwrap(), "--tasks", "tasks.md"])
        .assert()
        .failure()
        .code(2);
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
    let root_mount = |out: &serde_json::Value| {
        out["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == "root_mount")
            .unwrap()
            .clone()
    };
    let out = f.json(&["onboard", repo.join("src").to_str().unwrap()]);
    assert_eq!(out["repo"], "ct");
    assert_eq!(
        root_mount(&out)["done"],
        false,
        "a sub-path mount is not a root mount"
    );
    // A mount over the root that is outside `repos/` names no repo, however close it is; it does
    // cover the root, whatever its namespace, so no second mount is planned over it.
    f.jkb()
        .args(["mount", "create", "notes/ct"])
        .arg(&repo)
        .args(["--mode", "import", "--include", "README.md"])
        .assert()
        .success();
    let out = f.json(&["onboard", repo.join("src").to_str().unwrap()]);
    assert_eq!(out["repo"], "ct");
    assert_eq!(root_mount(&out)["done"], true, "{out}");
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
