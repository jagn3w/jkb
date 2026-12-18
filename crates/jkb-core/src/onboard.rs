//! Repo onboarding: a repo's onboarding state, derived from facts already in the store and never
//! stored (the repo-onboarding design, under Code Factory).
//!
//! Onboarding has two halves. The **bookkeeping** half is this module and `jkb onboard`: [`status`]
//! reads what already holds for a repo key, [`plan_setup`] says which setup actions are still
//! missing (each one guarded by the same fact that reports it, so a second apply does nothing), and
//! [`prompt`] builds the text a drafting session starts from. The **judgment** half is that session:
//! it drafts the designs as PROPOSED text through the ordinary `jkb design` verbs, and the operator
//! approves.
//!
//! Everything here is a pure read over `&Connection`. The setup writes are the existing ones
//! (`ns::ensure`, `mount::create`, `plan::triage_step`), run by the CLI; the checkout's files are
//! read by the CLI into an [`Inventory`], which this module only takes as data.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use jkb_types::ItemId;

use crate::design::{self, plan};
use crate::{containment, item, mount, ns, Result};

/// The tag a task filed from onboarding carries: its source key ([`source_key`]).
pub const SOURCE_TAG: &str = "onboard_source";

/// The markers a TODO line carries, each followed directly by `:` or `(`. A constant, so a repo with
/// other conventions is a one-line change, not a configuration file.
pub const TODO_MARKERS: &[&str] = &["TODO", "FIXME", "XXX", "HACK"];

/// The most subsystem designs a drafting session proposes; a repo that needs more nests them.
pub const MAX_SUBSYSTEM_DESIGNS: usize = 10;

/// The most designer subagents a drafting session runs at once.
pub const MAX_PARALLEL_DESIGNERS: usize = 3;

/// How a check reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    /// It holds.
    Done,
    /// It does not hold, and a setup action or the drafting session supplies it.
    Missing,
    /// It holds in a way that needs the operator's look, with the reason.
    Attention,
    /// Information only: never missing, never a problem.
    Info,
    /// Not known from here (a checkout fact asked with no checkout).
    Unknown,
}

/// One fact of a repo's onboarding state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    /// Its stable name (`repo`, `triage_step`, `gate`, …).
    pub name: String,
    /// How it reads.
    pub state: CheckState,
    /// What it found, in a line.
    pub detail: String,
}

/// A `file://` mount in the repo's namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountFact {
    /// The mounted namespace.
    pub namespace: String,
    /// The backing directory, as the host stored it.
    pub dir: String,
    /// The serializer.
    pub serializer: String,
    /// The sync direction.
    pub sync_mode: String,
    /// The include glob, if any.
    pub include: Option<String>,
}

/// A recorded design source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFact {
    /// Repo-relative path.
    pub path: String,
    /// Its blake3 when it was recorded.
    pub blake3: String,
}

/// One design of the repo, as onboarding reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignFact {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The design it is nested under, if any.
    pub parent: Option<String>,
    /// Its changes awaiting the operator.
    pub pending: usize,
    /// Whether any of its text is approved (or staged, or implemented).
    pub approved: bool,
    /// The files it was made from.
    pub sources: Vec<SourceFact>,
    /// Where its export is written, if anywhere.
    pub doc_target: Option<String>,
}

/// Tasks homed in a legacy partition (`tasks/<key>/…`), which the repo key does not reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyPartition {
    /// The partition's root namespace.
    pub namespace: String,
    /// Tasks homed there, open or not.
    pub tasks: usize,
    /// Of those, the open ones.
    pub open: usize,
}

/// A repo's onboarding state: the store half, which [`status`] derives. The checkout half (whether
/// recorded sources moved on, and the repo-side changes) is added by a client that can read the
/// checkout, through [`OnboardStatus::set_check`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardStatus {
    /// The repo key.
    pub repo: String,
    /// The repo's namespace, `repos/<key>`.
    pub namespace: String,
    /// Whether that namespace exists.
    pub namespace_exists: bool,
    /// The mount on `repos/<key>` itself, if any: what gives ambient scoping across the checkout.
    pub root_mount: Option<MountFact>,
    /// Every `file://` mount at or under `repos/<key>`, by namespace.
    pub mounts: Vec<MountFact>,
    /// The triage step's uid, `step:inbox@<key>`.
    pub triage_step: String,
    /// Whether it exists.
    pub triage_exists: bool,
    /// The top-level designs (the overview), by uid; the repo's triage design is not one.
    pub overview: Vec<String>,
    /// Every live design of the repo but its triage design, by uid.
    pub designs: Vec<DesignFact>,
    /// Open tasks directly in the triage step.
    pub inbox_open: usize,
    /// Legacy partitions holding the repo's tasks.
    pub legacy: Vec<LegacyPartition>,
    /// The repo's open tasks no plan step reaches.
    pub unplanned: usize,
    /// The stored land gate, if any.
    pub gate: Option<String>,
    /// The strategy a new task runs under.
    pub strategy: String,
    /// Every onboarding source key already filed for the repo, with the task that carries it —
    /// done and cancelled tasks included, so a re-run never refiles one the operator cancelled.
    pub filed: BTreeMap<String, String>,
    /// The checks, in the order the design lists them.
    pub checks: Vec<Check>,
}

impl OnboardStatus {
    /// The check named `name`, if any.
    #[must_use]
    pub fn check(&self, name: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.name == name)
    }

    /// Set the check named `name`, replacing it in place or appending it: how the checkout half is
    /// added to the store half.
    pub fn set_check(&mut self, name: &str, state: CheckState, detail: impl Into<String>) {
        let check = Check {
            name: name.to_owned(),
            state,
            detail: detail.into(),
        };
        match self.checks.iter_mut().find(|c| c.name == name) {
            Some(slot) => *slot = check,
            None => self.checks.push(check),
        }
    }
}

/// **The one rule** for a repo's key, from a checkout directory's name or a name the operator gave:
/// lower case, anything outside `[a-z0-9._-]` a `-`, runs of `-` collapsed, no leading or trailing
/// `-`/`.`. `jkb onboard` keys a checkout by it, and [`status`] keys whatever it is asked by it, so
/// Code Factory, which knows only the folder name (`MyApp`), reads the same repo (`myapp`) the CLI
/// set up.
///
/// # Errors
/// A name with a `/` (a path, not a name), or one with nothing left once slugged.
pub fn repo_key(name: &str) -> Result<String> {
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
    let key = out.trim_matches(|c| c == '-' || c == '.').to_owned();
    let ok =
        !name.contains('/') && !key.is_empty() && ns::normalize(&format!("repos/{key}")).is_ok();
    if ok {
        Ok(key)
    } else {
        Err(crate::Error::Types(jkb_types::Error::Validation(format!(
            "`{name}` is not a repo name: a repo key is one namespace segment, as in `repos/<key>`"
        ))))
    }
}

/// The directory a `file://` backing uri names, without a trailing `/`.
#[must_use]
pub fn mount_dir(backing_uri: &str) -> Option<&str> {
    backing_uri
        .strip_prefix("file://")
        .map(|d| d.trim_end_matches('/'))
}

fn fact(namespace: String, m: &mount::Mount) -> Option<MountFact> {
    Some(MountFact {
        dir: mount_dir(&m.backing_uri)?.to_owned(),
        namespace,
        serializer: m.serializer.clone(),
        sync_mode: m.sync_mode.clone(),
        include: m.include_glob.clone(),
    })
}

/// Every `file://` mount at or under `namespace`.
fn mounts_under(conn: &Connection, namespace: &str) -> Result<Vec<MountFact>> {
    let below = format!("{namespace}/");
    Ok(mount::all(conn)?
        .into_iter()
        .filter(|(p, _)| p == namespace || p.starts_with(&below))
        .filter_map(|(p, m)| fact(p, &m))
        .collect())
}

/// Tasks homed (by primary placement) in `tasks/<repo>/…`: the partition from before the repo key
/// was the full mount namespace, which [`mount::repo_of_namespace`] does not see.
fn legacy_partitions(conn: &Connection, repo: &str) -> Result<Vec<LegacyPartition>> {
    // `tasks/repos/…` is the current partition, so a repo keyed `repos` has no legacy one.
    if repo == "repos" {
        return Ok(Vec::new());
    }
    let root = format!("tasks/{repo}");
    let below = format!("{root}/");
    let sql = format!(
        "SELECT COUNT(*), COALESCE(SUM({}), 0)
           FROM items i
           JOIN placements p ON p.item_id = i.id AND p.role = 'primary'
           JOIN namespaces n ON n.id = p.namespace_id
          WHERE i.kind = 'task'
            AND (n.path = ?1 OR substr(n.path, 1, length(?2)) = ?2)",
        jkb_types::sql_not_terminal!("i.status"),
    );
    let (tasks, open): (i64, i64) = conn
        .prepare_cached(&sql)?
        .query_row(params![root, below], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if tasks == 0 {
        return Ok(Vec::new());
    }
    Ok(vec![LegacyPartition {
        namespace: root,
        tasks: usize::try_from(tasks).unwrap_or(0),
        open: usize::try_from(open).unwrap_or(0),
    }])
}

/// Open tasks contained directly in `step`.
fn open_tasks_in(conn: &Connection, step: ItemId) -> Result<usize> {
    let mut n = 0;
    for child in containment::children(conn, step)? {
        if let Some(meta) = item::get(conn, child)? {
            if meta.kind == "task"
                && !jkb_types::TaskStatus::is_terminal_str(meta.status.as_deref())
            {
                n += 1;
            }
        }
    }
    Ok(n)
}

/// The repo a task belongs to: its primary namespace's repo, else its plan step's design's.
fn task_repo(conn: &Connection, task: ItemId) -> Result<Option<String>> {
    if let Some(repo) = item::primary_namespace(conn, task)?
        .as_deref()
        .and_then(mount::repo_of_namespace)
    {
        return Ok(Some(repo));
    }
    match plan::home_of(conn, task)? {
        Some((design, _)) => design::export::repo_of(conn, design),
        None => Ok(None),
    }
}

/// Every onboarding source key filed for `repo`, with the uid of the task carrying it.
fn filed_keys(conn: &Connection, repo: &str) -> Result<BTreeMap<String, String>> {
    let rows: Vec<(i64, String, String)> = conn
        .prepare_cached(
            "SELECT i.id, i.uid, t.value FROM tag_applications t JOIN items i ON i.id = t.item_id
              WHERE t.facet = ?1 ORDER BY i.id",
        )?
        .query_map([SOURCE_TAG], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = BTreeMap::new();
    for (id, uid, key) in rows {
        if task_repo(conn, ItemId::new(id))?.as_deref() == Some(repo) {
            out.entry(key).or_insert(uid);
        }
    }
    Ok(out)
}

/// The task already filed in `repo` from source key `key`, done and cancelled ones included — so a
/// re-run never refiles a TODO the operator cancelled. `None` when the key is new.
///
/// # Errors
/// A malformed repo key, or a database error.
pub fn filed(conn: &Connection, repo: &str, key: &str) -> Result<Option<String>> {
    let repo = repo_key(repo)?;
    Ok(filed_keys(conn, &repo)?.remove(key))
}

/// The dedup key of a TODO line: `todo:<relpath>#<first 12 hex of the blake3 of its text>`, the text
/// trimmed and its whitespace runs collapsed. The line number is not in it, so moving code does not
/// duplicate a task, and editing the comment does. The only identity onboarding gives a filed task.
#[must_use]
pub fn source_key(path: &str, line_text: &str) -> String {
    let normalized = line_text.split_whitespace().collect::<Vec<_>>().join(" ");
    let hash = blake3::hash(normalized.as_bytes()).to_hex();
    format!("todo:{path}#{}", &hash.as_str()[..12])
}

/// Whether `line` carries a TODO marker: one of [`TODO_MARKERS`] as a whole word, followed directly
/// by `:` or `(` — so `\uXXXX` and placeholder strings do not match.
#[must_use]
pub fn is_todo_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    TODO_MARKERS.iter().any(|marker| {
        line.match_indices(marker).any(|(at, _)| {
            let before_ok = at == 0 || !word(bytes[at - 1]);
            let after = bytes.get(at + marker.len()).copied();
            before_ok && matches!(after, Some(b':' | b'('))
        })
    })
}

/// A repo's onboarding state, read from the store alone. `repo` is keyed by [`repo_key`], so a
/// folder name and the key it slugs to read the same repo.
///
/// # Errors
/// A name [`repo_key`] refuses, or a database error.
#[allow(clippy::too_many_lines)] // one block per check, in the design's order
pub fn status(conn: &Connection, repo: &str) -> Result<OnboardStatus> {
    let key = repo_key(repo)?;
    let repo = key.as_str();
    let namespace = format!("repos/{repo}");
    let ns_id = ns::get(conn, &namespace)?;
    let root_mount = match ns_id {
        Some(id) => mount::get(conn, id)?.and_then(|m| fact(namespace.clone(), &m)),
        None => None,
    };
    let mounts = mounts_under(conn, &namespace)?;
    let triage_step = plan::triage_step_uid(repo);
    let step_id = item::id_for_uid(conn, &triage_step)?;
    let triage_design = plan::triage_design_uid(repo);

    let mut designs = Vec::new();
    for row in design::list(conn, Some(repo), false)? {
        if row.uid == triage_design {
            continue;
        }
        let text = design::read(conn, &row.uid)?;
        let counts = text.state_counts();
        designs.push(DesignFact {
            pending: text.unapproved.len(),
            approved: counts.approved + counts.staged + counts.implemented > 0,
            sources: row
                .meta
                .sources
                .iter()
                .map(|s| SourceFact {
                    path: s.path.clone(),
                    blake3: s.blake3.clone(),
                })
                .collect(),
            doc_target: row.meta.doc_target.clone(),
            uid: row.uid,
            title: row.title,
            parent: row.parent,
        });
    }
    let overview: Vec<String> = designs
        .iter()
        .filter(|d| d.parent.is_none())
        .map(|d| d.uid.clone())
        .collect();

    let inbox_open = match step_id {
        Some(step) => open_tasks_in(conn, step)?,
        None => 0,
    };
    let legacy = legacy_partitions(conn, repo)?;
    let unplanned = plan::unplanned(conn)?
        .into_iter()
        .filter(|t| t.repo.as_deref() == Some(repo))
        .count();
    let gate = match ns_id {
        Some(id) => ns::get_metadata(conn, id)?.and_then(|m| {
            m.get("gate")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        }),
        None => None,
    };
    let (strategy, _) = crate::workflow::store::default_strategy(conn)?;
    let filed = filed_keys(conn, repo)?;

    let mut s = OnboardStatus {
        repo: repo.to_owned(),
        namespace: namespace.clone(),
        namespace_exists: ns_id.is_some(),
        root_mount,
        mounts,
        triage_step,
        triage_exists: step_id.is_some(),
        overview,
        designs,
        inbox_open,
        legacy,
        unplanned,
        gate,
        strategy,
        filed,
        checks: Vec::new(),
    };

    // 1. The namespace, and a mount on it covering the checkout root.
    let (state, detail) = match (&s.root_mount, s.namespace_exists) {
        (Some(m), _) => (
            CheckState::Done,
            format!("{namespace} is mounted on {} ({})", m.dir, m.sync_mode),
        ),
        (None, true) => (
            CheckState::Missing,
            format!("{namespace} exists, but no mount on it covers the checkout root"),
        ),
        (None, false) => (CheckState::Missing, format!("no {namespace} namespace")),
    };
    s.set_check("repo", state, detail);

    // 2. Task-file mounts: listed, never missing (which ones to mount is the operator's choice).
    let task_mounts: Vec<String> = s
        .mounts
        .iter()
        .filter(|m| m.serializer == "tasks")
        .map(|m| format!("{} ({}, {})", m.namespace, m.dir, m.sync_mode))
        .collect();
    s.set_check(
        "task_files",
        CheckState::Info,
        if task_mounts.is_empty() {
            "no task file is mounted".to_owned()
        } else {
            format!("mounted: {}", task_mounts.join("; "))
        },
    );

    // 3. The triage step.
    s.set_check(
        "triage_step",
        if s.triage_exists {
            CheckState::Done
        } else {
            CheckState::Missing
        },
        if s.triage_exists {
            format!("{} exists", s.triage_step)
        } else {
            format!("no {}", s.triage_step)
        },
    );

    // 4. The overview design, and how many designs are below it.
    let below = s.designs.len() - s.overview.len();
    s.set_check(
        "overview",
        if s.overview.is_empty() {
            CheckState::Missing
        } else {
            CheckState::Done
        },
        if s.overview.is_empty() {
            format!("no top-level design under designs/{repo} but its Open work")
        } else {
            format!("{} with {below} design(s) below it", s.overview.join(", "))
        },
    );

    // 5. Proposed text: information, and Attention for a design with nothing approved.
    let pending: usize = s.designs.iter().map(|d| d.pending).sum();
    let unapproved: Vec<&str> = s
        .designs
        .iter()
        .filter(|d| !d.approved)
        .map(|d| d.uid.as_str())
        .collect();
    let (state, detail) = if unapproved.is_empty() {
        (
            CheckState::Info,
            format!(
                "{pending} change(s) awaiting the operator across {} design(s)",
                s.designs.len()
            ),
        )
    } else {
        (
            CheckState::Attention,
            format!(
                "{pending} change(s) awaiting the operator; no approved text yet in {}",
                unapproved.join(", ")
            ),
        )
    };
    s.set_check("proposed", state, detail);

    // 6. Sources: the store half only lists them; whether each file moved on is the checkout's.
    let recorded: usize = s.designs.iter().map(|d| d.sources.len()).sum();
    s.set_check(
        "sources",
        CheckState::Unknown,
        format!("{recorded} source(s) recorded; comparing them needs the checkout"),
    );

    // 7. Placement.
    s.set_check(
        "inbox",
        CheckState::Info,
        format!(
            "{} open task(s) directly in {}",
            s.inbox_open, s.triage_step
        ),
    );
    let (state, detail) = if s.legacy.is_empty() {
        (
            CheckState::Done,
            format!("no tasks in a legacy tasks/{repo}/… partition"),
        )
    } else {
        (
            CheckState::Attention,
            s.legacy
                .iter()
                .map(|l| {
                    format!(
                        "{} task(s), {} open, in {} — which the repo key does not reach (a move \
                         is proposed in the drafting session)",
                        l.tasks, l.open, l.namespace
                    )
                })
                .collect::<Vec<_>>()
                .join("; "),
        )
    };
    s.set_check("legacy_partition", state, detail);
    s.set_check(
        "unplanned",
        if s.unplanned == 0 {
            CheckState::Done
        } else {
            CheckState::Attention
        },
        format!(
            "{} open task(s) of the repo under no plan step (`jkb task unplanned`)",
            s.unplanned
        ),
    );

    // 8. The land gate.
    let (state, detail) = match &s.gate {
        Some(g) => (CheckState::Done, format!("gate: {g}")),
        None => (
            CheckState::Missing,
            "no land gate; only the operator stores one, from the host (`jkb task gate <cmd>`)"
                .to_owned(),
        ),
    };
    s.set_check("gate", state, detail);

    // 9. Changes to the repo itself: read from the checkout.
    s.set_check(
        "repo_changes",
        CheckState::Unknown,
        "the jkb pointer and generated docs are read from the checkout",
    );

    // 10. The strategy.
    s.set_check(
        "strategy",
        CheckState::Info,
        format!("new tasks run under `{}` (the global default)", s.strategy),
    );
    Ok(s)
}

// ---- the inventory --------------------------------------------------------------------------------

/// A file the inventory found, with its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFact {
    /// Repo-relative path.
    pub path: String,
    /// Lowercase hex blake3 of its bytes.
    pub blake3: String,
    /// Its size in bytes.
    pub size: u64,
}

/// A design note, with its headings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteFact {
    /// Repo-relative path.
    pub path: String,
    /// Lowercase hex blake3 of its bytes.
    pub blake3: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its Markdown headings, as written (`## Title`).
    pub headings: Vec<String>,
}

/// A Markdown file the `tasks` serializer parses with at least one checkbox item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskFileFact {
    /// Repo-relative path.
    pub path: String,
    /// How many checkbox items it holds.
    pub items: usize,
    /// Whether its items already carry `^id`s.
    pub has_ids: bool,
}

/// A TODO line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoFact {
    /// Repo-relative path.
    pub path: String,
    /// 1-based line number.
    pub line: usize,
    /// The line, trimmed.
    pub text: String,
    /// Its source key ([`source_key`]).
    pub key: String,
    /// The task already filed from this key, if any ([`filed`]).
    pub filed: Option<String>,
}

/// A directory of the top two levels, with its file count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeFact {
    /// Repo-relative path.
    pub path: String,
    /// Files directly in it.
    pub files: usize,
}

/// What a checkout holds, read deterministically by the CLI and never stored: facts only, never
/// conclusions. Nothing in it assumes a language — every list is a presence check over a fixed
/// table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    /// Markdown under `docs/`, the root README, CLAUDE.md, AGENTS.md and CONTRIBUTING.
    pub docs: Vec<FileFact>,
    /// Markdown under a `design`, `designs`, `adr`, `decisions`, `rfcs` or `openspec` directory.
    pub design_notes: Vec<NoteFact>,
    /// Task-file candidates.
    pub task_files: Vec<TaskFileFact>,
    /// TODO lines.
    pub todos: Vec<TodoFact>,
    /// Which of a fixed list of manifests exist.
    pub manifests: Vec<String>,
    /// Which of a fixed list of CI configurations exist.
    pub ci: Vec<String>,
    /// Executable `check`/`test`/`ci` scripts, then a Makefile's `check`/`test` target.
    pub gate_candidates: Vec<String>,
    /// The `origin` remote's host, if any.
    pub forge: Option<String>,
    /// The top two directory levels, with file counts.
    pub tree: Vec<TreeFact>,
}

impl Inventory {
    /// The top-level Markdown files among [`Inventory::docs`] (no `/` in the path).
    #[must_use]
    pub fn top_level_markdown(&self) -> Vec<&str> {
        self.docs
            .iter()
            .map(|d| d.path.as_str())
            .filter(|p| !p.contains('/'))
            .collect()
    }

    /// Every file classed as a design source or a doc, by path.
    #[must_use]
    pub fn source_paths(&self) -> Vec<&str> {
        self.docs
            .iter()
            .map(|d| d.path.as_str())
            .chain(self.design_notes.iter().map(|n| n.path.as_str()))
            .collect()
    }
}

// ---- the setup plan --------------------------------------------------------------------------------

/// One setup action, and whether it already holds. Each is guarded by the predicate that reports
/// it, so applying a plan whose actions are all `done` writes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SetupAction {
    /// Create the repo's namespace.
    NsMk {
        /// The namespaces.
        paths: Vec<String>,
        /// Already there.
        done: bool,
        /// Why, in a line.
        reason: String,
    },
    /// An import-mode `document` mount over the checkout root: ambient scoping from anywhere in the
    /// repo, and search over its README and docs. It never writes the checkout.
    RootMount {
        /// The namespace, `repos/<key>`.
        ns: String,
        /// The checkout root.
        dir: String,
        /// `document`.
        serializer: String,
        /// `import`.
        mode: String,
        /// The include glob: the top-level Markdown files and `docs/**/*.md`.
        include: String,
        /// Already there.
        done: bool,
        /// Why, in a line.
        reason: String,
    },
    /// A `tasks` mount over a task file the operator named.
    TaskFileMount {
        /// The namespace, `repos/<key>/<dir>`.
        ns: String,
        /// The file's directory.
        dir: String,
        /// `tasks`.
        serializer: String,
        /// `import`, or `bidirectional` when the operator asked for it.
        mode: String,
        /// The file's name, as an include glob.
        include: String,
        /// Already there.
        done: bool,
        /// Why, in a line.
        reason: String,
    },
    /// The repo's triage step, `step:inbox@<key>`.
    TriageStep {
        /// Its uid.
        step: String,
        /// Already there.
        done: bool,
        /// Why, in a line.
        reason: String,
    },
}

impl SetupAction {
    /// Whether it already holds.
    #[must_use]
    pub const fn done(&self) -> bool {
        match self {
            Self::NsMk { done, .. }
            | Self::RootMount { done, .. }
            | Self::TaskFileMount { done, .. }
            | Self::TriageStep { done, .. } => *done,
        }
    }

    /// Its one-line reason.
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::NsMk { reason, .. }
            | Self::RootMount { reason, .. }
            | Self::TaskFileMount { reason, .. }
            | Self::TriageStep { reason, .. } => reason,
        }
    }
}

/// A task file the operator named for mounting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFileChoice {
    /// Repo-relative path, `/`-separated.
    pub path: String,
    /// Mount it bidirectionally (the default is import).
    pub bidirectional: bool,
}

/// `name` as a glob matching exactly that name: every glob metacharacter (and the `,` of an
/// alternation) in a class of its own.
#[must_use]
pub fn glob_literal(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | ',' | '\\' | '!') {
            out.push('[');
            out.push(c);
            out.push(']');
        } else {
            out.push(c);
        }
    }
    out
}

/// The root mount's include glob: each top-level Markdown file by name, and `docs/**/*.md`. Named
/// rather than `*.md`, because a mount's globs let `*` cross directories.
#[must_use]
pub fn root_include(top_level: &[&str]) -> String {
    let mut parts: Vec<String> = top_level.iter().map(|p| glob_literal(p)).collect();
    parts.sort();
    parts.dedup();
    parts.push("docs/**/*.md".to_owned());
    format!("{{{}}}", parts.join(","))
}

/// Whether a `tasks` mount already covers the file `dir/name`: one over that directory whose
/// include is absent or names it.
fn covers_task_file(m: &MountFact, dir: &str, name: &str) -> bool {
    m.serializer == "tasks"
        && m.dir == dir
        && m.include
            .as_deref()
            .is_none_or(|g| g == name || g == glob_literal(name) || g == "*.md")
}

/// The setup action for one task file the operator named: done when a `tasks` mount already covers it.
fn task_file_action(
    status: &OnboardStatus,
    root: &str,
    ns_path: &str,
    choice: &TaskFileChoice,
) -> Result<SetupAction> {
    let path = choice.path.trim_start_matches("./");
    if path.is_empty()
        || path.starts_with('/')
        || path
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err(crate::Error::Types(jkb_types::Error::Validation(format!(
            "task file `{}` must be a path relative to the checkout root",
            choice.path
        ))));
    }
    let (rel_dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let dir = if rel_dir.is_empty() {
        root.to_owned()
    } else {
        format!("{root}/{rel_dir}")
    };
    let mount_ns = if rel_dir.is_empty() {
        format!("{ns_path}/tasks")
    } else {
        format!("{ns_path}/{rel_dir}")
    };
    let existing = status
        .mounts
        .iter()
        .find(|m| covers_task_file(m, &dir, name));
    if existing.is_none() {
        if let Some(other) = status.mounts.iter().find(|m| m.namespace == mount_ns) {
            return Err(crate::Error::Types(jkb_types::Error::Validation(format!(
                "task file `{path}` would be mounted at {mount_ns}, which already mounts {} \
                 ({}); mount it yourself with `jkb mount create <ns> {dir} --serializer tasks \
                 --mode import --include {name}`",
                other.dir, other.serializer
            ))));
        }
    }
    let mode = if choice.bidirectional {
        "bidirectional"
    } else {
        "import"
    };
    Ok(SetupAction::TaskFileMount {
        ns: existing.map_or(mount_ns, |m| m.namespace.clone()),
        dir,
        serializer: "tasks".to_owned(),
        mode: mode.to_owned(),
        include: glob_literal(name),
        done: existing.is_some(),
        reason: existing.map_or_else(
            || {
                format!(
                    "the operator named {path}; {mode} mode{}",
                    if choice.bidirectional {
                        ""
                    } else {
                        ": the file is read, and its first import appends an ^id to each \
                         line that has none, once; nothing else in it is written"
                    }
                )
            },
            |m| format!("{path} is already mounted at {}", m.namespace),
        ),
    })
}

/// The setup actions for repo `status.repo` at checkout `root`, each with whether it already holds:
/// the namespace, the root import mount, a `tasks` mount per task file the operator named, and the
/// triage step.
///
/// # Errors
/// A task file path that is not repo-relative, or whose mount namespace is held by another mount.
pub fn plan_setup(
    status: &OnboardStatus,
    inventory: &Inventory,
    root: &str,
    tasks: &[TaskFileChoice],
) -> Result<Vec<SetupAction>> {
    let root = root.trim_end_matches('/');
    let ns_path = status.namespace.clone();
    let mut actions = vec![SetupAction::NsMk {
        paths: vec![ns_path.clone()],
        done: status.namespace_exists,
        reason: if status.namespace_exists {
            format!("{ns_path} exists")
        } else {
            format!("the repo's content lives under {ns_path}")
        },
    }];
    // A mount at a sub-path does not cover the root; one on the repo's own namespace does, and so
    // does any mount of the repo directly over the checkout root.
    let root_covered = status.root_mount.is_some() || status.mounts.iter().any(|m| m.dir == root);
    actions.push(SetupAction::RootMount {
        ns: ns_path.clone(),
        dir: root.to_owned(),
        serializer: "document".to_owned(),
        mode: "import".to_owned(),
        include: root_include(&inventory.top_level_markdown()),
        done: root_covered,
        reason: if root_covered {
            "a mount already covers the checkout root".to_owned()
        } else {
            "ambient scoping from anywhere in the checkout, and search over its README and docs; \
             import mode never writes the checkout"
                .to_owned()
        },
    });
    for choice in tasks {
        actions.push(task_file_action(status, root, &ns_path, choice)?);
    }
    actions.push(SetupAction::TriageStep {
        step: status.triage_step.clone(),
        done: status.triage_exists,
        reason: if status.triage_exists {
            format!("{} exists", status.triage_step)
        } else {
            "where the repo's tasks wait to be placed".to_owned()
        },
    });
    Ok(actions)
}

// ---- the drafting prompt ---------------------------------------------------------------------------

/// Which entry point a drafting session is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// An existing repo, with no record or a partial one.
    Existing,
    /// A new repo, from the operator's brief.
    New {
        /// What the repo is for.
        brief: String,
    },
}

/// The prompt a drafting session starts from: the repo's status and inventory, its key and triage
/// step, and the rules the session works under. Built here, never by an app, as `design prompt` is.
#[must_use]
#[allow(clippy::too_many_lines)] // one prompt, read top to bottom
pub fn prompt(status: &OnboardStatus, inventory: &Inventory, entry: &Entry) -> String {
    let repo = &status.repo;
    let step = &status.triage_step;
    let mut p = String::new();
    let _ = writeln!(
        p,
        "You are drafting the jkb record for the repo `{repo}`: its designs, plans and task \
         placements, as proposals the operator approves. The operator is here with you."
    );
    let _ = writeln!(p);
    let _ = writeln!(
        p,
        "Repo key: `{repo}`. Designs live under `designs/{repo}`. Triage step: `{step}`."
    );
    if let Entry::New { brief } = entry {
        let _ = writeln!(p, "This is a NEW repo. The operator's brief: {brief}");
    }
    let _ = writeln!(p);
    let _ = writeln!(p, "## Status (derived by `jkb onboard status`)");
    for c in &status.checks {
        let state = serde_json::to_value(c.state)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let _ = writeln!(p, "- {} [{state}]: {}", c.name, c.detail);
    }
    if !status.designs.is_empty() {
        let _ = writeln!(p);
        let _ = writeln!(
            p,
            "Designs that already exist (extend them or nest under them; never recreate one with \
             the same title):"
        );
        for d in &status.designs {
            let _ = writeln!(
                p,
                "- {} \"{}\"{}: {} change(s) awaiting the operator",
                d.uid,
                d.title,
                d.parent
                    .as_deref()
                    .map(|u| format!(" (under {u})"))
                    .unwrap_or_default(),
                d.pending
            );
        }
    }
    let _ = writeln!(p);
    let _ = writeln!(
        p,
        "## Inventory (read from the checkout; facts, not conclusions)"
    );
    let list = |p: &mut String, title: &str, items: Vec<String>| {
        if items.is_empty() {
            let _ = writeln!(p, "- {title}: none");
        } else {
            let _ = writeln!(p, "- {title}:");
            for i in items {
                let _ = writeln!(p, "  - {i}");
            }
        }
    };
    list(
        &mut p,
        "docs",
        inventory.docs.iter().map(|d| d.path.clone()).collect(),
    );
    list(
        &mut p,
        "design notes",
        inventory
            .design_notes
            .iter()
            .map(|n| {
                if n.headings.is_empty() {
                    n.path.clone()
                } else {
                    format!("{} — {}", n.path, n.headings.join(" | "))
                }
            })
            .collect(),
    );
    list(
        &mut p,
        "task-file candidates",
        inventory
            .task_files
            .iter()
            .map(|t| {
                format!(
                    "{} ({} item(s){})",
                    t.path,
                    t.items,
                    if t.has_ids { ", with ^ids" } else { "" }
                )
            })
            .collect(),
    );
    list(
        &mut p,
        "TODOs",
        inventory
            .todos
            .iter()
            .map(|t| {
                format!(
                    "{}:{} `{}` key `{}`{}",
                    t.path,
                    t.line,
                    t.text,
                    t.key,
                    t.filed
                        .as_deref()
                        .map(|u| format!(" — ALREADY FILED as {u}, do not file"))
                        .unwrap_or_default()
                )
            })
            .collect(),
    );
    list(&mut p, "manifests", inventory.manifests.clone());
    list(&mut p, "CI", inventory.ci.clone());
    list(&mut p, "gate candidates", inventory.gate_candidates.clone());
    let _ = writeln!(
        p,
        "- forge: {}",
        inventory.forge.as_deref().unwrap_or("none found")
    );
    list(
        &mut p,
        "tree (top two levels)",
        inventory
            .tree
            .iter()
            .map(|t| format!("{} ({} file(s))", t.path, t.files))
            .collect(),
    );
    let _ = writeln!(p);
    let _ = writeln!(p, "## Rules");
    let _ = writeln!(
        p,
        "- Never approve anything: every passage you write is PROPOSED, and only the operator \
         approves (`jkb design approve <design> --base <version>`). Never commit. Never edit, move \
         or delete a source file in the checkout: onboarding writes nothing into the repo but \
         the ^id stamps an imported task file's lines get once."
    );
    let _ = writeln!(
        p,
        "- Budget: state your subagent budget before you start. Default: one designer subagent per \
         subsystem design, no review rounds, run in parallel batches of at most \
         {MAX_PARALLEL_DESIGNERS}. Each designer is read-only: it reads its sources and returns \
         draft text in its report, and you write the design. With at most 3 subsystem designs, \
         draft them yourself."
    );
    let _ = writeln!(
        p,
        "- Nothing is assumed about the repo's language, build tool, CI or forge."
    );
    let _ = writeln!(p);
    let _ = writeln!(p, "## Steps");
    let _ = writeln!(
        p,
        "1. Propose the design tree first, as a table: the overview design, then each subsystem \
         design with its sources (whole files, or heading ranges). At most \
         {MAX_SUBSYSTEM_DESIGNS} subsystem designs; a repo that needs more nests them under the \
         subsystems. STOP, and let the operator confirm or regroup it."
    );
    let _ = writeln!(
        p,
        "2. Write the approved grouping: `jkb design create --repo {repo}` for each design, and \
         `jkb design mv` to nest it under the overview; write its body consolidated, in the repo's \
         own words where a source settles something, marking where you inferred from code rather \
         than from a document; record its sources with `jkb design source`; open the body with a \
         line naming those sources. A decision number (`D2.3`) never goes in a heading or prose: \
         the overview carries one table, Decision numbers, mapping each to its design and section."
    );
    let _ = writeln!(
        p,
        "3. Plans, deterministic links first: a task-file `##` section becomes a step, in file \
         order, of a plan under the design it belongs to; a task a design source names explicitly \
         goes under the step that design's plan gives it; a review finding goes under the step of \
         the task it was `found_in`, or of the task whose `branch=` tag matches its round's branch. \
         Then your proposals, batched per design, each placement with a one-line reason. Only \
         after the operator approves a batch, run `jkb ns step <section ns> <step>` for whole \
         sections and `jkb task move --under <step>` for single tasks. Tasks already placed stay \
         where they are. Unplaceable tasks stay in `{step}`, listed. A legacy partition's move \
         (`jkb ns mv tasks/{repo} tasks/repos/{repo}`) is proposed like a placement."
    );
    let _ = writeln!(
        p,
        "4. New tasks from TODOs: only those that describe work, each with \
         `jkb task add \"…\" #{SOURCE_TAG}=<key> --under {step}`. Never file a key the inventory \
         reports as already filed. List semantic duplicates (a TODO restating an existing task) \
         beside the task they duplicate, and do not file them."
    );
    let _ = writeln!(
        p,
        "5. Propose a land gate from the gate candidates and the repo's own docs, as a line the \
         operator runs on the host (`jkb task gate <cmd>`). Never store one."
    );
    let _ = writeln!(
        p,
        "6. File the change to the repo itself as ONE task, under the overview design's plan \
         \"Onboarding\", step \"Point the repo at jkb\": a jkb pointer in CLAUDE.md (or AGENTS.md); \
         `jkb design export --to docs/<file>` for each design the operator chooses to generate a \
         doc from, exported only after approval; the replacement of hand-written docs where \
         generated ones take over; and `jkb design export --check` proposed for the repo's CI."
    );
    let _ = writeln!(
        p,
        "7. End with a report: designs created with their proposed-change counts; one \
         `jkb design approve <design> --base <version>` line per design for the operator; the \
         placements made and those left in `{step}`; tasks filed; duplicates found; the gate line. \
         Then stop: anything further is the operator's next action."
    );
    if let Entry::New { .. } = entry {
        let _ = writeln!(p);
        let _ = writeln!(p, "## A new repo");
        let _ = writeln!(
            p,
            "Draft the overview design from the brief, and one design \"Foundations\" whose \
             PROPOSED text weighs the choices this repo has not made — language and runtime, build \
             tool, test runner, CI, forge, license — as options with their tradeoffs, never as a \
             default copied from jkb or any other repo. Propose a plan \"Scaffold\" whose steps \
             follow from that design; its tasks run through the normal design-gated flow once the \
             operator approves. Nothing is committed: the first commit is the operator's."
        );
    }
    p
}

#[cfg(test)]
#[path = "onboard_tests.rs"]
mod tests;
