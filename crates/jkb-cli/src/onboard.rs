//! `jkb onboard`: set a repo up to be developed with jkb, and say what is missing (the
//! repo-onboarding design, under Code Factory).
//!
//! The deterministic half lives here and in `jkb_core::onboard`. `jkb onboard <dir>` previews the
//! setup actions still missing and, with `--apply`, runs them through their existing write paths
//! (`ns::ensure`, `mount::create`, `plan::triage_step`) and syncs the new mounts once. Nothing it
//! does writes into the checkout: every mount it creates is import-mode. `jkb onboard inventory`
//! reads the checkout into facts, `status` derives the onboarding state (the store half through the
//! `onboard.status` op, the checkout half here), and `prompt` prints what the drafting session —
//! the judgment half, with the operator present — starts from. `jkb onboard new` scaffolds a minimal
//! checkout and continues as an existing repo.
//!
//! The checkout root is found by walking up to the nearest `.git` entry, never by running git: jkb's
//! audited git refuses a repository whose own config carries keys outside its allowlist, as
//! `design export --check` found (`design_export::root_of`).

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _, Result};
use clap::{Args, Subcommand};
use jkb_api::{Backend, Request, Response};
use jkb_core::onboard::{
    self, CheckState, Entry, FileFact, Inventory, NoteFact, OnboardStatus, SetupAction,
    TaskFileChoice, TaskFileFact, TodoFact, TreeFact,
};
use jkb_core::{mount, ns, Db};
use jkb_types::{ConflictPolicy, SyncMode};

/// `jkb onboard`'s arguments: a checkout to set up, or one of the subcommands.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct OnboardArgs {
    #[command(subcommand)]
    pub cmd: Option<OnboardCmd>,
    /// Any directory inside the checkout to set up.
    pub dir: Option<PathBuf>,
    /// The repo key (default: an existing mount's, else the checkout directory's name).
    #[arg(long)]
    pub name: Option<String>,
    /// A task file to mount with the `tasks` serializer, relative to the checkout root
    /// (repeatable). Never automatic: a CHANGELOG full of checkboxes is not a task list.
    #[arg(long = "tasks")]
    pub tasks: Vec<String>,
    /// Mount the `--tasks` files bidirectionally (default: import, which never writes the file).
    #[arg(long)]
    pub bidirectional: bool,
    /// Run the missing setup actions (default: only show them). Host only.
    #[arg(long)]
    pub apply: bool,
}

/// `jkb onboard` verbs.
#[derive(Subcommand)]
pub enum OnboardCmd {
    /// A repo's onboarding state: the store's facts, and with `--dir` the checkout's.
    Status {
        /// The repo key (default: the one `--dir` resolves to).
        repo: Option<String>,
        /// The checkout, for the facts read from its files.
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// What a checkout holds, read deterministically: docs, design notes, task-file candidates,
    /// TODOs, manifests, CI, gate candidates, forge and the top of its tree. Facts, never conclusions.
    Inventory {
        /// Any directory inside the checkout.
        dir: PathBuf,
        /// The repo key (default: the checkout directory's name).
        #[arg(long)]
        name: Option<String>,
    },
    /// Print the prompt the drafting session starts from.
    Prompt {
        /// Any directory inside the checkout.
        dir: PathBuf,
        /// The repo key (default: the checkout directory's name).
        #[arg(long)]
        name: Option<String>,
        /// A new repo's brief: the prompt drafts its overview and a Foundations design.
        #[arg(long)]
        new: Option<String>,
    },
    /// Start a new repo: create `<dir>`, `git init` it, write README.md, CLAUDE.md and docs/.keep
    /// (uncommitted), and set it up. Host only.
    New {
        /// The directory to create (absent, or empty).
        dir: PathBuf,
        /// The repo key.
        #[arg(long)]
        name: String,
        /// What the repo is for.
        #[arg(long)]
        brief: Option<String>,
    },
}

/// The directories the inventory never enters, wherever they are.
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".jkb",
    "node_modules",
    "vendor",
    "target",
    "dist",
    "build",
    ".venv",
    "__pycache__",
];

/// The directories whose Markdown is a design note.
const NOTE_DIRS: &[&str] = &["design", "designs", "adr", "decisions", "rfcs", "openspec"];

/// The manifests the inventory reports by presence, at the checkout root.
const MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pnpm-workspace.yaml",
    "Gemfile",
    "go.mod",
    "pyproject.toml",
    "requirements.txt",
    "pom.xml",
    "build.gradle",
    "Makefile",
    "mise.toml",
    "Dockerfile",
    "flake.nix",
];

/// The single-file CI configurations, at the checkout root.
const CI_FILES: &[&str] = &[
    ".gitlab-ci.yml",
    ".circleci/config.yml",
    "Jenkinsfile",
    "azure-pipelines.yml",
];

/// The directories whose every file is a CI configuration.
const CI_DIRS: &[&str] = &[".github/workflows", ".buildkite"];

/// The largest file the TODO scan reads.
const MAX_SCANNED_BYTES: u64 = 1 << 20;

/// The most TODOs an inventory lists.
const MAX_TODOS: usize = 1000;

/// The checkout `dir` is in: the nearest directory at or above it holding a `.git` entry (a
/// directory, or a linked worktree's `gitdir:` file), canonical.
///
/// # Errors
/// `dir` does not resolve, or is inside no git checkout.
pub fn checkout_root(dir: &Path) -> Result<PathBuf> {
    let dir = dir
        .canonicalize()
        .with_context(|| format!("resolving {}", dir.display()))?;
    dir.ancestors()
        .find(|d| std::fs::symlink_metadata(d.join(".git")).is_ok())
        .map(Path::to_path_buf)
        .with_context(|| {
            format!(
                "{} is not inside a git checkout: onboarding sets up a repository",
                dir.display()
            )
        })
}

/// A directory name slugged to one namespace segment: lower case, anything outside `[a-z0-9._-]`
/// a `-`, runs collapsed, no leading or trailing `-`/`.`.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            c
        } else {
            '-'
        };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    out.trim_matches(|c| c == '-' || c == '.').to_owned()
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("{} is not valid UTF-8", path.display()))
}

/// The repo key for checkout `root`: `name` when given; else the repo of a mount already covering
/// the root or a directory below it (which must sit under `repos/<key>`); else the root's directory
/// name, slugged. With the host's `mounts`, refused when `repos/<key>` is backed by another checkout.
///
/// # Errors
/// A key that is no one namespace segment, or one another checkout already backs.
fn resolve_key(
    root: &Path,
    name: Option<&str>,
    mounts: Option<&[(String, mount::Mount)]>,
) -> Result<String> {
    let root_s = utf8(root)?;
    let under_root =
        |dir: &str| dir == root_s || dir.starts_with(&format!("{}/", root_s.trim_end_matches('/')));
    let from_mount = || {
        mounts?
            .iter()
            .filter_map(|(ns, m)| {
                let dir = onboard::mount_dir(&m.backing_uri)?;
                let repo =
                    jkb_core::mount::repo_of_namespace(ns).filter(|_| ns.starts_with("repos/"))?;
                under_root(dir).then_some((repo, dir.len()))
            })
            .min_by_key(|(_, len)| *len)
            .map(|(repo, _)| repo)
    };
    let key = match name {
        Some(n) => n.to_owned(),
        None => match from_mount() {
            Some(k) => k,
            None => slug(
                root.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default(),
            ),
        },
    };
    if key.is_empty() || key.contains('/') || key == "." || key == ".." {
        bail!("`{key}` is not a repo key: name one segment with --name");
    }
    ns::normalize(&format!("repos/{key}")).map_err(|e| anyhow::anyhow!("{e}"))?;
    if let Some(mounts) = mounts {
        let namespace = format!("repos/{key}");
        let below = format!("{namespace}/");
        for (ns, m) in mounts {
            if ns != &namespace && !ns.starts_with(&below) {
                continue;
            }
            let Some(dir) = onboard::mount_dir(&m.backing_uri) else {
                continue;
            };
            if !under_root(dir) {
                bail!(
                    "{namespace} is already backed by another checkout ({ns} mounts {dir}, outside \
                     {root_s}): onboard this checkout under another key with --name <key>"
                );
            }
        }
    }
    Ok(key)
}

/// The `.gitignore` lines at the root that name a plain directory: no glob character, no negation.
/// `(name, rooted)`: a leading `/` holds it to the root. Full ignore semantics are deferred.
fn ignored_dirs(root: &Path) -> Vec<(String, bool)> {
    let Ok(text) = std::fs::read_to_string(root.join(".gitignore")) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('!'))
        .filter(|l| !l.contains(['*', '?', '[', '\\']))
        .filter_map(|l| {
            let rooted = l.starts_with('/');
            let name = l.trim_start_matches('/').trim_end_matches('/');
            (!name.is_empty() && !name.contains('/')).then(|| (name.to_owned(), rooted))
        })
        .collect()
}

fn hash_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn is_markdown(rel: &str) -> bool {
    std::path::Path::new(rel)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
}

/// A root-level file the docs list names: README, CLAUDE, AGENTS, CONTRIBUTING.
fn is_root_doc(rel: &str) -> bool {
    if rel.contains('/') {
        return false;
    }
    let stem = rel
        .strip_suffix(".md")
        .or_else(|| rel.strip_suffix(".MD"))
        .unwrap_or(rel);
    ["README", "CLAUDE", "AGENTS", "CONTRIBUTING"]
        .iter()
        .any(|n| stem.eq_ignore_ascii_case(n))
        && (stem.len() == rel.len() || is_markdown(rel))
}

/// The Markdown headings of `text`, outside fenced code.
fn headings(text: &str) -> Vec<String> {
    let mut fenced = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if !fenced && t.starts_with('#') {
            let level = t.chars().take_while(|c| *c == '#').count();
            if level <= 6 && t[level..].starts_with(' ') {
                out.push(t.trim_end().to_owned());
            }
        }
    }
    out
}

/// A task-file candidate: the `tasks` serializer parses it with at least one checkbox item.
fn task_file(rel: &str, bytes: &[u8]) -> Option<TaskFileFact> {
    let text = std::str::from_utf8(bytes).ok()?;
    let checkbox = |l: &str| {
        let t = l.trim_start();
        t.len() > 5 && (t.starts_with("- [") || t.starts_with("* [")) && t.as_bytes()[4] == b']'
    };
    if !text.lines().any(checkbox) {
        return None;
    }
    let doc = jkb_sync::resolve("tasks").ok()?.parse(bytes).ok()?;
    let items = doc.items.iter().filter(|i| i.kind == "task").count();
    if items == 0 {
        return None;
    }
    let has_ids = text.lines().filter(|l| checkbox(l)).any(|l| {
        l.split_whitespace()
            .last()
            .is_some_and(|w| w.len() > 1 && w.starts_with('^'))
    });
    Some(TaskFileFact {
        path: rel.to_owned(),
        items,
        has_ids,
    })
}

/// The host of the `origin` remote's URL, read from the repository's config as a file.
fn forge(root: &Path) -> Option<String> {
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let gitdir = text.trim().strip_prefix("gitdir:")?.trim();
        let gitdir = root.join(gitdir);
        // A linked worktree's config is the common directory's.
        match std::fs::read_to_string(gitdir.join("commondir")) {
            Ok(common) => gitdir.join(common.trim()),
            Err(_) => gitdir,
        }
    };
    let config = std::fs::read_to_string(git_dir.join("config")).ok()?;
    let mut in_origin = false;
    for line in config.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_origin = t.replace(' ', "") == "[remote\"origin\"]";
            continue;
        }
        if in_origin {
            if let Some((k, v)) = t.split_once('=') {
                if k.trim() == "url" {
                    return url_host(v.trim());
                }
            }
        }
    }
    None
}

/// The host a remote URL names: `https://host/…`, `ssh://user@host:port/…`, or scp-like `user@host:path`.
fn url_host(url: &str) -> Option<String> {
    let host = if let Some((_, rest)) = url.split_once("://") {
        let authority = rest.split('/').next()?;
        let authority = authority.rsplit('@').next()?;
        authority.split(':').next()?
    } else {
        let (before, _) = url.split_once(':')?;
        before.rsplit('@').next()?
    };
    (!host.is_empty() && !host.contains(['/', ' '])).then(|| host.to_owned())
}

/// Whether `path` is an executable file.
fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Read the checkout at `root` into an [`Inventory`]. `filed` is the store's onboarding source keys
/// ([`OnboardStatus::filed`]), so each TODO says whether a task already carries it.
///
/// # Errors
/// The root cannot be walked.
#[allow(clippy::too_many_lines)] // one walk, each fact classified in place
pub fn inventory(root: &Path, filed: &BTreeMap<String, String>) -> Result<Inventory> {
    let ignored = ignored_dirs(root);
    let mut inv = Inventory::default();
    let mut tree: BTreeMap<String, usize> = BTreeMap::new();
    let walker = walkdir::WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 || !e.file_type().is_dir() {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            let rel = e.path().strip_prefix(root).unwrap_or(e.path());
            let rel = rel.to_string_lossy();
            !(SKIP_DIRS.contains(&name.as_ref())
                || rel == ".claude/worktrees"
                || ignored
                    .iter()
                    .any(|(n, rooted)| *n == name && (!rooted || e.depth() == 1)))
        });
    for entry in walker {
        let entry = entry.with_context(|| format!("walking {}", root.display()))?;
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let Some(rel) = rel.to_str().map(str::to_owned) else {
            continue;
        };
        if entry.file_type().is_dir() {
            if (1..=2).contains(&entry.depth()) {
                tree.entry(rel).or_insert(0);
            }
            continue;
        }
        // A `.git` file (a nested linked worktree) is not content.
        if !entry.file_type().is_file() || entry.file_name() == ".git" {
            continue;
        }
        if let Some((parent, _)) = rel.rsplit_once('/') {
            if let Some(n) = tree.get_mut(parent) {
                *n += 1;
            }
        }
        let size = entry.metadata().map_or(0, |m| m.len());
        if entry.depth() == 1 && MANIFESTS.contains(&rel.as_str()) {
            inv.manifests.push(rel.clone());
        }
        if CI_FILES.contains(&rel.as_str())
            || CI_DIRS.iter().any(|d| {
                rel.strip_prefix(d)
                    .is_some_and(|r| r.starts_with('/') && !r[1..].contains('/'))
            })
        {
            inv.ci.push(rel.clone());
        }
        if let Some((dir, file)) = rel.rsplit_once('/') {
            let stem = file.split('.').next().unwrap_or(file);
            if (dir == "bin" || dir == "scripts")
                && ["check", "test", "ci"].contains(&stem)
                && executable(entry.path())
            {
                inv.gate_candidates.push(rel.clone());
            }
        }
        if size > MAX_SCANNED_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        if bytes.iter().take(8192).any(|b| *b == 0) {
            continue;
        }
        let markdown = is_markdown(&rel);
        let in_note_dir = rel.split('/').rev().skip(1).any(|c| NOTE_DIRS.contains(&c));
        if markdown && in_note_dir {
            inv.design_notes.push(NoteFact {
                path: rel.clone(),
                blake3: hash_hex(&bytes),
                size,
                headings: headings(&String::from_utf8_lossy(&bytes)),
            });
        } else if (markdown && rel.starts_with("docs/")) || is_root_doc(&rel) {
            inv.docs.push(FileFact {
                path: rel.clone(),
                blake3: hash_hex(&bytes),
                size,
            });
        }
        if markdown {
            if let Some(t) = task_file(&rel, &bytes) {
                inv.task_files.push(t);
            }
        }
        if inv.todos.len() < MAX_TODOS {
            let text = String::from_utf8_lossy(&bytes);
            for (i, line) in text.lines().enumerate() {
                if inv.todos.len() >= MAX_TODOS {
                    break;
                }
                if onboard::is_todo_line(line) {
                    let key = onboard::source_key(&rel, line);
                    inv.todos.push(TodoFact {
                        path: rel.clone(),
                        line: i + 1,
                        text: line.trim().to_owned(),
                        filed: filed.get(&key).cloned(),
                        key,
                    });
                }
            }
        }
    }
    if let Ok(make) = std::fs::read_to_string(root.join("Makefile")) {
        for target in ["check", "test"] {
            if make.lines().any(|l| l.starts_with(&format!("{target}:"))) {
                inv.gate_candidates.push(format!("make {target}"));
            }
        }
    }
    inv.forge = forge(root);
    inv.tree = tree
        .into_iter()
        .map(|(path, files)| TreeFact { path, files })
        .collect();
    Ok(inv)
}

/// The store half of a repo's onboarding state, through the `onboard.status` op.
fn store_status(backend: &dyn Backend, repo: &str) -> Result<OnboardStatus> {
    match backend
        .call(Request::OnboardStatus {
            repo: repo.to_owned(),
        })
        .map_err(|e| anyhow::anyhow!("onboard.status: {}", e.message))?
    {
        Response::Onboarding { status } => Ok(status),
        other => crate::ops_cli::unexpected("onboard.status", &other),
    }
}

/// The checkout's path for a mount's stored directory: relative to the root mount's directory (the
/// host's spelling of the checkout, which a container sees elsewhere), or to `root`.
fn rel_in_checkout<'a>(status: &OnboardStatus, root: &str, dir: &'a str) -> Option<&'a str> {
    let bases = status
        .root_mount
        .as_ref()
        .map(|m| m.dir.as_str())
        .into_iter()
        .chain(std::iter::once(root));
    for base in bases {
        let base = base.trim_end_matches('/');
        if dir == base {
            return Some("");
        }
        if let Some(rest) = dir.strip_prefix(base).and_then(|r| r.strip_prefix('/')) {
            return Some(rest);
        }
    }
    None
}

/// Add the checkout half to `status`: unmounted task-file candidates, whether recorded sources moved
/// on (and which docs no design records), the repo's jkb pointer and generated docs, and the gate the
/// inventory would propose.
#[allow(clippy::too_many_lines)] // one block per checkout fact, in the design's order
fn checkout_checks(status: &mut OnboardStatus, root: &Path, inv: &Inventory) {
    let root_s = root.to_string_lossy().into_owned();
    // 2. Task-file candidates nobody mounted: information, never missing.
    let mounted = |path: &str| {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        status.mounts.iter().any(|m| {
            m.serializer == "tasks"
                && rel_in_checkout(status, &root_s, &m.dir) == Some(dir)
                && m.include
                    .as_deref()
                    .is_none_or(|g| g == name || g == onboard::glob_literal(name) || g == "*.md")
        })
    };
    let unmounted: Vec<&str> = inv
        .task_files
        .iter()
        .map(|t| t.path.as_str())
        .filter(|p| !mounted(p))
        .collect();
    if !unmounted.is_empty() {
        let before = status
            .check("task_files")
            .map(|c| c.detail.clone())
            .unwrap_or_default();
        status.set_check(
            "task_files",
            CheckState::Info,
            format!(
                "{before}; unmounted candidates (mount one with --tasks): {}",
                unmounted.join(", ")
            ),
        );
    }
    // 6. Sources.
    let mut moved = Vec::new();
    let mut recorded = std::collections::BTreeSet::new();
    for d in &status.designs {
        for s in &d.sources {
            recorded.insert(s.path.clone());
            match std::fs::read(root.join(&s.path)) {
                Ok(bytes) if hash_hex(&bytes) == s.blake3 => {}
                Ok(_) => moved.push(format!("{} (changed since {} recorded it)", s.path, d.uid)),
                Err(_) => moved.push(format!("{} (gone; {} recorded it)", s.path, d.uid)),
            }
        }
    }
    let unrecorded: Vec<&str> = inv
        .source_paths()
        .into_iter()
        .filter(|p| !recorded.contains(*p))
        .collect();
    let (state, detail) = if moved.is_empty() && unrecorded.is_empty() {
        (
            CheckState::Done,
            format!("{} source(s) recorded, none moved on", recorded.len()),
        )
    } else {
        let mut parts = Vec::new();
        if !unrecorded.is_empty() {
            parts.push(format!("recorded by no design: {}", unrecorded.join(", ")));
        }
        if !moved.is_empty() {
            parts.push(format!("moved on: {}", moved.join(", ")));
        }
        (CheckState::Attention, parts.join("; "))
    };
    status.set_check("sources", state, detail);
    // 9. Changes to the repo itself.
    let pointer = ["CLAUDE.md", "AGENTS.md"].iter().find(|f| {
        std::fs::read_to_string(root.join(f)).is_ok_and(|t| t.to_lowercase().contains("jkb"))
    });
    let missing_docs: Vec<String> = status
        .designs
        .iter()
        .filter_map(|d| d.doc_target.as_deref())
        .filter(|t| {
            !std::fs::read_to_string(root.join(t))
                .is_ok_and(|text| jkb_core::design::export::generated_from(&text).is_some())
        })
        .map(str::to_owned)
        .collect();
    let mut gaps = Vec::new();
    if pointer.is_none() {
        gaps.push("no jkb pointer in CLAUDE.md or AGENTS.md".to_owned());
    }
    if !missing_docs.is_empty() {
        gaps.push(format!("not exported yet: {}", missing_docs.join(", ")));
    }
    status.set_check(
        "repo_changes",
        if gaps.is_empty() {
            CheckState::Done
        } else {
            CheckState::Missing
        },
        if gaps.is_empty() {
            format!(
                "{} points at jkb, and every doc target is exported",
                pointer.unwrap_or(&"CLAUDE.md")
            )
        } else {
            format!(
                "{} — filed by the drafting session as one task, never written by onboarding",
                gaps.join("; ")
            )
        },
    );
    // 8. The gate the inventory would propose.
    if status.gate.is_none() {
        let proposed = inv.gate_candidates.first().map_or_else(
            || "the inventory found no candidate".to_owned(),
            |g| format!("candidate: {g}"),
        );
        status.set_check(
            "gate",
            CheckState::Missing,
            format!(
                "no land gate ({proposed}); only the operator stores one, from the host: `jkb task \
                 gate <cmd>`"
            ),
        );
    }
}

fn state_word(state: CheckState) -> &'static str {
    match state {
        CheckState::Done => "done",
        CheckState::Missing => "MISSING",
        CheckState::Attention => "ATTENTION",
        CheckState::Info => "info",
        CheckState::Unknown => "unknown",
    }
}

fn print_status(status: &OnboardStatus) {
    println!("repo {} ({})", status.repo, status.namespace);
    for c in &status.checks {
        println!("  {:<9} {:<16} {}", state_word(c.state), c.name, c.detail);
    }
}

fn print_actions(actions: &[SetupAction]) {
    for a in actions {
        let mark = if a.done() { "done" } else { "todo" };
        let what = match a {
            SetupAction::NsMk { paths, .. } => format!("ns mk {}", paths.join(" ")),
            SetupAction::RootMount {
                ns, dir, include, ..
            } => format!("mount {ns} -> {dir} [document, import, include {include}]"),
            SetupAction::TaskFileMount {
                ns,
                dir,
                mode,
                include,
                ..
            } => format!("mount {ns} -> {dir} [tasks, {mode}, include {include}]"),
            SetupAction::TriageStep { step, .. } => format!("triage step {step}"),
        };
        println!("  [{mark}] {what}");
        println!("         {}", a.reason());
    }
}

/// Run every action that is not yet done through its existing write path, in one transaction.
/// Answers the namespaces of the mounts it created. An action reported done is never run, so a
/// plan whose actions all hold writes nothing.
fn apply(db: &Db, repo: &str, actions: &[SetupAction]) -> Result<Vec<String>> {
    let todo: Vec<SetupAction> = actions.iter().filter(|a| !a.done()).cloned().collect();
    if todo.is_empty() {
        return Ok(Vec::new());
    }
    let repo = repo.to_owned();
    let mounted = db.write_txn("cli", move |c, m| {
        let mut mounted = Vec::new();
        for a in &todo {
            match a {
                SetupAction::NsMk { paths, .. } => {
                    for p in paths {
                        ns::ensure(c, m, p)?;
                    }
                }
                SetupAction::RootMount {
                    ns: path,
                    dir,
                    include,
                    ..
                } => {
                    let id = ns::ensure(c, m, path)?;
                    mount::create(
                        c,
                        m,
                        id,
                        &format!("file://{dir}"),
                        SyncMode::Import,
                        "document",
                        Some(include),
                        None,
                        ConflictPolicy::Manual,
                    )?;
                    mounted.push(path.clone());
                }
                SetupAction::TaskFileMount {
                    ns: path,
                    dir,
                    mode,
                    include,
                    ..
                } => {
                    let id = ns::ensure(c, m, path)?;
                    let mode = if mode == "bidirectional" {
                        SyncMode::Bidirectional
                    } else {
                        SyncMode::Import
                    };
                    mount::create(
                        c,
                        m,
                        id,
                        &format!("file://{dir}"),
                        mode,
                        "tasks",
                        Some(include),
                        None,
                        ConflictPolicy::Manual,
                    )?;
                    mounted.push(path.clone());
                }
                SetupAction::TriageStep { .. } => {
                    jkb_core::design::plan::triage_step(c, m, &repo)?;
                }
            }
        }
        Ok(mounted)
    })?;
    Ok(mounted)
}

/// Where the commands that bind a directory run: the host, with its database.
pub struct Host<'a> {
    /// The database.
    pub db: &'a Db,
}

/// Run `jkb onboard`. `host` is the local database, on the host; `None` through the daemon, where
/// [`OnboardArgs::host_only`] invocations are refused before this is reached.
///
/// # Errors
/// A refusal, or a failed read or write.
pub fn run(
    backend: &dyn Backend,
    host: Option<&Host<'_>>,
    args: OnboardArgs,
    json: bool,
) -> Result<()> {
    match args.cmd {
        Some(OnboardCmd::Status { repo, dir }) => cmd_status(backend, repo, dir.as_deref(), json),
        Some(OnboardCmd::Inventory { dir, name }) => {
            let (root, status) = resolve(backend, host, &dir, name.as_deref())?;
            let inv = inventory(&root, &status.filed)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&inv)?);
            } else {
                print_inventory(&inv);
            }
            Ok(())
        }
        Some(OnboardCmd::Prompt { dir, name, new }) => {
            let (root, mut status) = resolve(backend, host, &dir, name.as_deref())?;
            let inv = inventory(&root, &status.filed)?;
            checkout_checks(&mut status, &root, &inv);
            let entry = new.map_or(Entry::Existing, |brief| Entry::New { brief });
            let text = onboard::prompt(&status, &inv, &entry);
            if json {
                println!(
                    "{}",
                    serde_json::json!({ "repo": status.repo, "prompt": text })
                );
            } else {
                print!("{text}");
            }
            Ok(())
        }
        Some(OnboardCmd::New { dir, name, brief }) => {
            let host = host.context("`jkb onboard new` runs on the host")?;
            cmd_new(backend, host, &dir, &name, brief.as_deref(), json)
        }
        None => {
            let dir = args
                .dir
                .context("name the checkout: `jkb onboard <dir>` (or a subcommand)")?;
            let host = host.context("`jkb onboard <dir>` runs on the host")?;
            let tasks: Vec<TaskFileChoice> = args
                .tasks
                .iter()
                .map(|p| TaskFileChoice {
                    path: p.clone(),
                    bidirectional: args.bidirectional,
                })
                .collect();
            setup(
                backend,
                host,
                &dir,
                args.name.as_deref(),
                &tasks,
                args.apply,
                json,
            )
            .map(|_| ())
        }
    }
}

/// The checkout root of `dir`, and its repo's store status.
fn resolve(
    backend: &dyn Backend,
    host: Option<&Host<'_>>,
    dir: &Path,
    name: Option<&str>,
) -> Result<(PathBuf, OnboardStatus)> {
    let root = checkout_root(dir)?;
    let mounts = match host {
        Some(h) => Some(h.db.read(mount::all)?),
        None => None,
    };
    let key = resolve_key(&root, name, mounts.as_deref())?;
    let status = store_status(backend, &key)?;
    Ok((root, status))
}

fn cmd_status(
    backend: &dyn Backend,
    repo: Option<String>,
    dir: Option<&Path>,
    json: bool,
) -> Result<()> {
    let root = dir.map(checkout_root).transpose()?;
    let key = match (repo, &root) {
        (Some(r), _) => r,
        (None, Some(root)) => resolve_key(root, None, None)?,
        (None, None) => {
            bail!("name the repo (`jkb onboard status <repo>`) or its checkout (--dir)")
        }
    };
    let mut status = store_status(backend, &key)?;
    if let Some(root) = &root {
        let inv = inventory(root, &status.filed)?;
        checkout_checks(&mut status, root, &inv);
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        print_status(&status);
    }
    Ok(())
}

/// `jkb onboard <dir> [--apply]`: preview the missing setup, or run it and sync the new mounts once.
fn setup(
    backend: &dyn Backend,
    host: &Host<'_>,
    dir: &Path,
    name: Option<&str>,
    tasks: &[TaskFileChoice],
    apply_it: bool,
    json: bool,
) -> Result<OnboardStatus> {
    let (root, status) = resolve(backend, Some(host), dir, name)?;
    let root_s = utf8(&root)?.to_owned();
    let inv = inventory(&root, &status.filed)?;
    let actions =
        onboard::plan_setup(&status, &inv, &root_s, tasks).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut synced = Vec::new();
    if apply_it {
        for ns in apply(host.db, &status.repo, &actions)? {
            let report = jkb_sync::sync(host.db, &ns)?;
            synced.push((ns, report.results.len()));
        }
    }
    let mut status = if apply_it {
        store_status(backend, &status.repo)?
    } else {
        status
    };
    checkout_checks(&mut status, &root, &inv);
    let next = format!("jkb onboard prompt {}", shell_word(&root_s));
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "repo": status.repo,
                "root": root_s,
                "applied": apply_it,
                "actions": actions,
                "synced": synced.iter().map(|(ns, files)| serde_json::json!({ "ns": ns, "files": files })).collect::<Vec<_>>(),
                "status": status,
                "next": next,
            }))?
        );
    } else {
        println!("onboard {} at {root_s}", status.repo);
        print_actions(&actions);
        for (ns, files) in &synced {
            println!("  synced {ns}: {files} file(s)");
        }
        if !apply_it && actions.iter().any(|a| !a.done()) {
            println!("(preview: nothing was written; run again with --apply)");
        }
        print_status(&status);
        println!("next: {next}");
    }
    Ok(status)
}

/// `s` quoted for a shell when it needs it.
fn shell_word(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-~+@".contains(c))
    {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The CLAUDE.md a new repo starts with: where its designs are, that `docs/` is generated from them,
/// and that work is filed under plan steps.
fn claude_md(key: &str) -> String {
    format!(
        "# Working in {key}\n\n\
         This repository is developed with jkb. Its decisions are jkb designs under \
         `designs/{key}` (`jkb design ls --repo {key}`); `docs/` will be generated from the approved \
         ones (`jkb design export`), so edit the design, never the generated file.\n\n\
         Work is filed as tasks under a plan step: `jkb task add \"…\" --under <step>`, or \
         `--under step:inbox@{key}` for work not yet planned. `jkb guide` lists the rest.\n"
    )
}

/// `jkb onboard new`: a new checkout with three uncommitted files, then the existing-repo setup.
fn cmd_new(
    backend: &dyn Backend,
    host: &Host<'_>,
    dir: &Path,
    key: &str,
    brief: Option<&str>,
    json: bool,
) -> Result<()> {
    if dir.exists() {
        let empty = std::fs::read_dir(dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .next()
            .is_none();
        if !empty {
            bail!(
                "{} exists and is not empty: `jkb onboard new` starts a repo in a new or empty \
                 directory; set an existing checkout up with `jkb onboard {}`",
                dir.display(),
                dir.display()
            );
        }
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let dir = dir.canonicalize()?;
    crate::gitrepo::init_new(&dir)?;
    let title = brief.map_or_else(String::new, |b| format!("\n{b}\n"));
    std::fs::write(dir.join("README.md"), format!("# {key}\n{title}"))?;
    std::fs::write(dir.join("CLAUDE.md"), claude_md(key))?;
    std::fs::create_dir_all(dir.join("docs"))?;
    std::fs::write(dir.join("docs/.keep"), "")?;
    setup(backend, host, &dir, Some(key), &[], true, json)?;
    if !json {
        let brief = brief.unwrap_or(key);
        println!(
            "next: jkb onboard prompt {} --new {}",
            shell_word(utf8(&dir)?),
            shell_word(brief)
        );
    }
    Ok(())
}

fn print_inventory(inv: &Inventory) {
    let list = |title: &str, items: Vec<String>| {
        println!("{title}: {}", if items.is_empty() { "none" } else { "" });
        for i in items {
            println!("  {i}");
        }
    };
    list("docs", inv.docs.iter().map(|d| d.path.clone()).collect());
    list(
        "design notes",
        inv.design_notes
            .iter()
            .map(|n| format!("{} ({} heading(s))", n.path, n.headings.len()))
            .collect(),
    );
    list(
        "task files",
        inv.task_files
            .iter()
            .map(|t| {
                format!(
                    "{} ({} item(s){})",
                    t.path,
                    t.items,
                    if t.has_ids { ", ^ids" } else { "" }
                )
            })
            .collect(),
    );
    list(
        "todos",
        inv.todos
            .iter()
            .map(|t| {
                format!(
                    "{}:{} {}{}",
                    t.path,
                    t.line,
                    t.text,
                    t.filed
                        .as_deref()
                        .map(|u| format!(" (filed: {u})"))
                        .unwrap_or_default()
                )
            })
            .collect(),
    );
    list("manifests", inv.manifests.clone());
    list("ci", inv.ci.clone());
    list("gate candidates", inv.gate_candidates.clone());
    println!("forge: {}", inv.forge.as_deref().unwrap_or("none"));
    list(
        "tree",
        inv.tree
            .iter()
            .map(|t| format!("{} ({} file(s))", t.path, t.files))
            .collect(),
    );
}

#[cfg(test)]
mod tests {
    use super::{slug, url_host};

    #[test]
    fn a_directory_name_slugs_to_one_segment() {
        assert_eq!(slug("contextual-translate"), "contextual-translate");
        assert_eq!(slug("My Repo!"), "my-repo");
        assert_eq!(slug("..x.."), "x");
    }

    #[test]
    fn a_remote_url_names_its_host() {
        for (url, host) in [
            ("https://github.com/o/r.git", "github.com"),
            ("ssh://git@gitlab.example:2222/o/r", "gitlab.example"),
            ("git@github.com:o/r.git", "github.com"),
        ] {
            assert_eq!(url_host(url).as_deref(), Some(host), "{url}");
        }
    }
}
