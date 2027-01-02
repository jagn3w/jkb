//! Task DAG: first-class task ergonomics on the item substrate (design D5/D19).
//!
//! A task is an item of `kind = 'task'` whose lifecycle lives in the real `status`
//! column (`open`/`in_progress`/`needs_review`/`done`/`cancelled`); `blocked` is
//! **derived** — a task with a `depends_on` edge to a non-**terminal** task (`done` and
//! `cancelled` both unblock; `needs_review` does not) — never stored, so there is a
//! single source of truth. `priority` and `due` are indexed columns (not tags), so
//! the ready frontier can order by them cheaply.
//!
//! This module is the typed repo API over that substrate: [`create`] (multi-placed,
//! bindable, with dependency edges), status/priority/due setters, the derived
//! [`is_blocked`] check, and the [`ready`] frontier. [`parse_quick_add`] turns the
//! one-line quick-add DSL (`!p<n> @<date> +<ns> #<facet>=<value> ^<uid>`) into a
//! [`QuickAdd`], which [`NewTask::from_quick_add`] lifts into a create spec with the
//! default home (`tasks/inbox`) and `managed:` binding.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use jkb_types::{EdgeType, Error as TypeError, ItemId, NamespaceId, PlacementRole, TaskStatus};

use crate::changelog::{Entity, Op};
use crate::dsl::{has_unterminated_quote, tokenize_escaped, unquote_unescape};
use crate::query::Query;
use crate::store::WriteMeta;
use crate::{binding, changelog, edge, item, ns, placement, tag, Error, Result};

// The work extension's own migration sequence, recorded in its own history table. It is
// machine-generated, so the pedantic lints are relaxed for just this module (as `migrate.rs` does).
#[allow(clippy::pedantic)]
mod embedded {
    refinery::embed_migrations!("src/task/migrations");
}

/// Work as an extension: tasks' transitions, reviews, roles, workflows, check runs and the CI
/// ledger, and the message board.
pub static EXTENSION: crate::extension::Extension = crate::extension::Extension {
    name: "work",
    requires: &[&crate::mq::EXTENSION, &crate::design::EXTENSION],
    migrations: Some(crate::extension::Migrations {
        runner: embedded::migrations::runner,
    }),
    tables: &[
        crate::extension::TableSpec::new("task_transitions"),
        crate::extension::TableSpec::new("reviews"),
        crate::extension::TableSpec::new("review_rounds"),
        crate::extension::TableSpec::new("review_round_findings"),
        crate::extension::TableSpec::new("review_filings"),
        crate::extension::TableSpec::new("role_grants"),
        crate::extension::TableSpec::new("agent_role_map"),
        crate::extension::TableSpec::new("agent_bindings"),
        crate::extension::TableSpec::new("workflow_strategies"),
        crate::extension::TableSpec::new("workflow_transitions"),
        crate::extension::TableSpec::new("workflow_agents"),
        crate::extension::TableSpec::new("check_runs"),
        crate::extension::TableSpec::new("ci_runs"),
        crate::extension::TableSpec::new("ci_commits"),
        crate::extension::TableSpec::new("board_channels"),
        crate::extension::TableSpec::new("board_topics"),
        crate::extension::TableSpec::new("board_posts"),
        crate::extension::TableSpec::new("board_post_reads"),
    ],
    retired: &[],
    entities: &[
        &crate::check_run::CHECK_RUNS_SPEC,
        &crate::ci_ledger::CI_RUNS_SPEC,
        &crate::ci_ledger::CI_COMMITS_SPEC,
    ],
    kinds: &[crate::extension::KindSpec {
        kind: "task",
        removal: crate::extension::Removal::Allowed,
        resolution: crate::extension::KindResolution::Free,
        children_listed_in_namespace: false,
        content_check: Some(check_title),
    }],
    predicates: &[
        &crate::workflow::store::PHASE_PREDICATE,
        &crate::plan::UNPLANNED_PREDICATE,
    ],
    namespace_types: &[],
    undo: &[&crate::transition::STATUS_RESTORES],
    // Grants scoped to a removed item are revoked, never deleted (V022 keeps them: no cascade), and
    // an undo does not revive them: a credential is re-armed only by minting a new one.
    on_item_removed: Some(|conn, meta, item| {
        crate::roles::revoke_task(conn, meta, item).map(|_| ())
    }),
    provides: &[
        crate::extension::Provide::new(
            &crate::design::SPAN_PROGRESS,
            &(&Provider as &dyn crate::design::SpanProgress),
        ),
        crate::extension::Provide::new(
            &crate::design::authorship::TASK_PASSAGE,
            &(&Provider as &dyn crate::design::authorship::TaskPassage),
        ),
    ],
};

/// Whether a claim's owner is alive, as only a higher layer can tell from the database: sessions
/// answers for a Claude session's claim from its registry.
pub trait Liveness: Sync {
    /// `Some` fact for an owner this provider can judge, `None` for one it cannot.
    ///
    /// # Errors
    /// A database error.
    fn owner_alive(&self, conn: &crate::Conn<'_>, owner: &str) -> Result<Option<jkb_fsm::Fact>>;
}

/// The liveness slot, which work declares and sessions fills. **Absent:** every owner reads
/// [`jkb_fsm::Fact::Unknown`], which never reclaims a claim.
pub static LIVENESS: crate::extension::Slot<dyn Liveness> = crate::extension::Slot::new("liveness");

/// What work answers through the slots design declares.
struct Provider;

impl crate::design::SpanProgress for Provider {
    fn design_of_step(
        &self,
        conn: &crate::Conn<'_>,
        step: ItemId,
        uid: &str,
    ) -> Result<Option<ItemId>> {
        Ok(crate::plan::design_of_step(conn, step, uid).ok())
    }

    fn step_implemented(&self, conn: &crate::Conn<'_>, step: ItemId) -> Result<bool> {
        Ok(crate::plan::step_tasks(conn, step)?.implemented())
    }

    fn namespaces_mapped_into(
        &self,
        conn: &crate::Conn<'_>,
        design: ItemId,
    ) -> Result<Vec<String>> {
        crate::plan::namespaces_mapped_into(conn, design)
    }
}

impl crate::design::authorship::TaskPassage for Provider {
    fn home_of(
        &self,
        conn: &crate::Conn<'_>,
        task: ItemId,
    ) -> Result<Option<(ItemId, Option<ItemId>)>> {
        crate::plan::home_of(conn, task)
    }

    fn in_scope(&self, conn: &crate::Conn<'_>, scope: ItemId, target: ItemId) -> Result<bool> {
        crate::roles::in_scope(conn, scope, target)
    }

    fn repo_of_task(&self, conn: &crate::Conn<'_>, task: ItemId) -> Result<Option<String>> {
        crate::plan::repo_of_task(conn, task)
    }

    fn self_approval(
        &self,
        conn: &crate::Conn<'_>,
        task: Option<ItemId>,
    ) -> Result<(jkb_types::SelfApproval, String)> {
        if let Some(t) = task {
            let cur = crate::workflow::store::current(conn, t)?;
            Ok((cur.spec.attributes.self_approval, cur.source))
        } else {
            let (source, spec) = crate::workflow::store::default_strategy(conn)?;
            Ok((spec.attributes.self_approval, source))
        }
    }
}

/// The tasks root: a **reserved root** of the fixed D32 layout, not something discovered.
///
/// It is a literal because the layout says so. Resolving it from the namespace *type*
/// system was tried and removed (design D33.5): that made a type mean both "what may live
/// here" (naturally many-to-many) and "where this subsystem points" (singular), which then
/// needed a uniqueness guard, an escape hatch and a re-seeding guard to hold together. The
/// `tasks` contract says only what may live under this root.
pub const DEFAULT_ROOT: &str = "tasks";
/// The default logical home a task is placed under when none is given (design D19).
pub const DEFAULT_HOME: &str = "tasks/inbox";
/// The default binding for a new task: not written to any repo (design D19/D3).
pub const MANAGED_BINDING: &str = "managed:";

/// The longest slug prefix carried into a minted `task:` uid before the suffix.
const UID_SLUG_MAX: usize = 32;

/// Mint a unique-ish `task:<slug>-<nanos>` uid from a `title`. The slug is the shared
/// [`crate::dsl::slug`] (unicode-aware, so the CLI, the MCP server, and file sync all
/// derive the same slug from the same title), capped at [`UID_SLUG_MAX`] characters and
/// falling back to `task` when the title has no alphanumerics; the suffix is a
/// hex nanosecond timestamp for uniqueness across calls.
///
/// This is the single minting entry point — do not re-implement it at the CLI or MCP edge.
#[must_use]
pub fn mint_uid(title: &str) -> String {
    let slug: String = crate::dsl::slug(title).chars().take(UID_SLUG_MAX).collect();
    let slug = if slug.is_empty() { "task" } else { &slug };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("task:{slug}-{nanos:x}")
}

/// Where a new task is filed: what [`create`] contains it under. Required on every [`NewTask`], so
/// every creator says where its task goes and none can leave it in no plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Under {
    /// Exactly this parent: a plan step, or a task under one; anything else is refused, as is a
    /// home in another repository than the parent's.
    Parent(ItemId),
    /// The default step for the task's `home` ([`crate::plan::step_for_home`]): a step the
    /// home's namespace is mapped to, else the Open work › Inbox step of the repo the home names,
    /// else that of `ambient_repo`; refused when there is none.
    Default {
        /// The repo the caller stands in, the fallback when the home names none.
        ambient_repo: Option<String>,
    },
}

impl Under {
    /// The default step for the task's home, falling back to repo `repo`'s Open work › Inbox when the
    /// home names no repo: what a caller standing in `repo` files a task under.
    #[must_use]
    pub fn inbox_of(repo: impl Into<String>) -> Self {
        Self::Default {
            ambient_repo: Some(repo.into()),
        }
    }
}

/// The longest title a task is given, in characters (Unicode scalar values, so a title in any script
/// gets the same room): the conventional ceiling of a commit subject line. Anything longer belongs in
/// the task's body. [`create`] holds every new task to it, and [`crate::item::edit_content`] every
/// edit that changes a task's title; a title that already exists is never judged.
pub const MAX_TITLE_CHARS: usize = 72;

/// Where a new task's title comes from, which decides whether [`create`] holds it to
/// [`MAX_TITLE_CHARS`]. The default is [`TitleSource::New`], so forgetting it gets the check, never the
/// exemption.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TitleSource {
    /// Written for this task now: held to [`MAX_TITLE_CHARS`].
    #[default]
    New,
    /// Text that already exists outside jkb — a `tasks.md` line the user wrote, imported by file
    /// sync. Refusing it would quarantine the whole file over a style rule, so it is not judged.
    Existing,
}

/// What a filing under a plan step (a sprint) already at [`crate::plan::SPRINT_OPEN_CAP`]
/// open tasks does
/// ([`crate::plan::check_step_capacity`]). The default is [`OverCap::Refuse`], so a creator
/// that forgets it gets the check, never the exemption — as with [`TitleSource`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OverCap {
    /// Refused with [`Error::StepFull`].
    #[default]
    Refuse,
    /// Filed anyway, for this reason, recorded as the tag
    /// `over-cap=<reason>` ([`crate::plan::FACET_OVER_CAP`]) in the same transaction.
    Reason(String),
    /// Filed, recording nothing: for a creator whose step is derived from another task's step (a
    /// review's findings, an approval's change task), where a refusal would lose the work.
    Exempt,
}

impl OverCap {
    /// [`OverCap::Reason`] for `Some(reason)`, else [`OverCap::Refuse`]: what a request's optional
    /// `over_cap_reason` asks for.
    #[must_use]
    pub fn from_reason(reason: Option<&str>) -> Self {
        reason.map_or(Self::Refuse, |r| Self::Reason(r.to_owned()))
    }
}

/// Refuse a task title over [`MAX_TITLE_CHARS`]: the first non-blank line of `content`, counted in
/// characters. The one check [`create`] and [`crate::item::edit_content`] make.
///
/// # Errors
/// A validation error naming the limit and the length given, and that the rest belongs in the body.
pub fn check_title(content: &str) -> Result<()> {
    let n = item::first_nonblank(content).chars().count();
    if n > MAX_TITLE_CHARS {
        return Err(Error::Types(TypeError::Validation(format!(
            "a task title of at most {MAX_TITLE_CHARS} characters ({n} given) — {TITLE_REFUSAL}"
        ))));
    }
    Ok(())
}

/// How [`check_title`]'s refusal ends: what a surface looks for to add how a body is given there
/// (the CLI's `--body`, MCP's `body` argument), so the refusal is worded once.
pub const TITLE_REFUSAL: &str = "put the rest in the task's body";

/// A specification for creating a task. Build it directly (fields are public) or via
/// [`NewTask::new`] / [`NewTask::from_quick_add`] for sane defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTask {
    /// Stable string identity (e.g. `task:fix-flaky-test`).
    pub uid: String,
    /// The task's title, stored as the item's `content` — with [`NewTask::body`] after it when one is
    /// given. Its first non-blank line is the title [`create`] holds to [`MAX_TITLE_CHARS`].
    pub title: String,
    /// The task's body, stored after the title, separated as an append would be
    /// ([`crate::item::BODY_SEPARATOR`]). With a body, the title must be one line.
    pub body: Option<String>,
    /// Whether the title is held to [`MAX_TITLE_CHARS`] (default [`TitleSource::New`]: it is).
    pub title_source: TitleSource,
    /// Optional priority (lower is more important; `!p1` is above `!p2`).
    pub priority: Option<i64>,
    /// Optional ISO due date (e.g. `2026-07-15`).
    pub due: Option<String>,
    /// The primary/home namespace path (default [`DEFAULT_HOME`]).
    pub home: String,
    /// Additional `reference` placements (e.g. a `repos/…` mirror).
    pub mirrors: Vec<String>,
    /// `facet=value` tags to apply.
    pub tags: Vec<(String, String)>,
    /// Uids of tasks this one `depends_on` (dependency edges; cycles are rejected).
    pub depends_on: Vec<String>,
    /// The storage binding uri (default [`MANAGED_BINDING`]).
    pub binding: String,
    /// Where it is filed: the plan step (or planned task) [`create`] contains it under.
    pub under: Under,
    /// What filing under an [`Under::Parent`] step already at the open-task cap does (default
    /// [`OverCap::Refuse`]: it is refused).
    pub over_cap: OverCap,
}

impl NewTask {
    /// A task with the given `uid` and `title` and all defaults (home
    /// [`DEFAULT_HOME`], [`MANAGED_BINDING`] binding, no priority/due/tags/deps), filed `under`.
    #[must_use]
    pub fn new(uid: impl Into<String>, title: impl Into<String>, under: Under) -> Self {
        Self {
            uid: uid.into(),
            title: title.into(),
            body: None,
            title_source: TitleSource::New,
            priority: None,
            due: None,
            home: DEFAULT_HOME.to_owned(),
            mirrors: Vec::new(),
            tags: Vec::new(),
            depends_on: Vec::new(),
            binding: MANAGED_BINDING.to_owned(),
            under,
            over_cap: OverCap::Refuse,
        }
    }

    /// Lift a parsed [`QuickAdd`] into a create spec (design D26.1). The **first**
    /// `+<ns>` placement becomes the Primary `home`; any further placements stay
    /// `mirrors` (Reference). [`DEFAULT_HOME`] is used as the home only when no placement
    /// was given. Binding defaults to [`MANAGED_BINDING`]. `uid` is supplied by the caller
    /// (the CLI derives one).
    #[must_use]
    pub fn from_quick_add(uid: impl Into<String>, qa: QuickAdd, under: Under) -> Self {
        let (home, mirrors) = match qa.placements.split_first() {
            Some((first, rest)) => (first.clone(), rest.to_vec()),
            None => (DEFAULT_HOME.to_owned(), Vec::new()),
        };
        Self {
            uid: uid.into(),
            title: qa.title,
            body: None,
            title_source: TitleSource::New,
            priority: qa.priority,
            due: qa.due,
            home,
            mirrors,
            tags: qa.tags,
            depends_on: qa.depends_on,
            binding: MANAGED_BINDING.to_owned(),
            under,
            over_cap: OverCap::Refuse,
        }
    }
}

/// One row of the ready frontier / a task listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    /// The item id.
    pub id: ItemId,
    /// The stable uid.
    pub uid: String,
    /// The task title (item `content`).
    pub title: Option<String>,
    /// The current status.
    pub status: Option<String>,
    /// The priority, if set.
    pub priority: Option<i64>,
    /// The due date, if set.
    pub due: Option<String>,
}

/// The longest due date a task stores — every writer (`create`, [`set_due`]) is held to it.
pub const MAX_DUE_BYTES: usize = 1024;

fn check_due(due: Option<&str>) -> Result<()> {
    if due.is_some_and(|d| d.len() > MAX_DUE_BYTES) {
        return Err(Error::Types(TypeError::Validation(format!(
            "a due date of at most {MAX_DUE_BYTES} bytes"
        ))));
    }
    Ok(())
}

/// Create a task: insert the item (status `open`), place it under its home (and any
/// mirrors), set its binding, apply tags, link its `depends_on` dependencies, and — last — make it a
/// subtask of what it is filed [`Under`], so every new task is in a plan.
///
/// The parent is settled before the task is written: an [`Under::Parent`] that is no plan step and
/// no task under one is refused, as is an [`Under::Default`] with no step to fall back to. This is
/// the one check every creator inherits; no caller makes it itself. So is the title's: a
/// [`TitleSource::New`] title over [`MAX_TITLE_CHARS`] is refused ([`check_title`]), as is a title of
/// more than one line given with a body. A body is stored after the title, separated as an append
/// would be ([`crate::item::BODY_SEPARATOR`]). An [`Under::Parent`] plan step already at the
/// open-task cap is refused unless [`NewTask::over_cap`] says otherwise
/// ([`crate::plan::check_step_capacity`]); a reason given is recorded as an `over-cap=` tag.
///
/// # Errors
/// [`Error::StepFull`] for a full step and no reason; a validation error if the title is over
/// [`MAX_TITLE_CHARS`] or is more than one line with a body, the parent is unplanned or none can be
/// found, the home is in another repository than an [`Under::Parent`]'s,
/// the over-cap reason is blank or overlong, a named dependency
/// uid does not exist or a dependency edge would create a cycle, or the due date is over
/// [`MAX_DUE_BYTES`]; [`TypeError::NotFound`] for a parent that does not exist; otherwise a
/// database error.
pub fn create(conn: &Connection, meta: &WriteMeta, task: &NewTask) -> Result<ItemId> {
    if task.title_source == TitleSource::New {
        check_title(&task.title)?;
    }
    check_due(task.due.as_deref())?;
    let content = match &task.body {
        Some(body) => {
            let title = task.title.trim();
            if title.contains('\n') {
                return Err(Error::Types(TypeError::Validation(
                    "a task title of one line when a body is given — the lines after the first \
                     would become the start of the body"
                        .to_owned(),
                )));
            }
            item::join_body(title, body)
        }
        None => task.title.clone(),
    };
    // `Under::Default` is never held to the step cap: it is not a choice the caller made (the triage
    // step, or a step a namespace is mapped to, as for a sync import), and refusing it would
    // quarantine a `tasks.md` over a style rule, as with `TitleSource::Existing`.
    let (parent, over_cap) = match &task.under {
        Under::Parent(parent) => {
            check_parent(conn, *parent)?;
            check_home_repo(conn, *parent, &task.home)?;
            let over = crate::plan::check_step_capacity(conn, *parent, &task.over_cap)?;
            (*parent, over)
        }
        Under::Default { ambient_repo } => (
            crate::plan::step_for_home(conn, meta, &task.home, ambient_repo.as_deref())?,
            None,
        ),
    };
    let status = TaskStatus::Open;
    let id: i64 = conn
        .prepare_cached(
            "INSERT INTO items (uid, kind, content, status, priority, due)
             VALUES (?1, 'task', ?2, ?3, ?4, ?5) RETURNING id",
        )?
        .query_row(
            params![task.uid, content, status.as_str(), task.priority, task.due],
            |row| row.get(0),
        )?;
    let item_id = ItemId::new(id);
    changelog::upsert(
        conn,
        meta,
        Entity::ITEMS,
        &id.to_string(),
        None,
        Some(&json!({
            "uid": task.uid,
            "kind": "task",
            "status": status.as_str(),
            "priority": task.priority,
            "due": task.due,
        })),
    )?;

    let home = ns::ensure(conn, meta, &task.home)?;
    placement::place(conn, meta, item_id, home, PlacementRole::Primary, 0)?;
    for mirror in &task.mirrors {
        let ns_id = ns::ensure(conn, meta, mirror)?;
        placement::place(conn, meta, item_id, ns_id, PlacementRole::Reference, 0)?;
    }

    binding::set(conn, meta, item_id, &task.binding, None, None)?;

    for (facet, value) in &task.tags {
        tag::apply(conn, meta, item_id, facet, value)?;
    }
    if let Some(reason) = &over_cap {
        tag::apply(conn, meta, item_id, crate::plan::FACET_OVER_CAP, reason)?;
    }
    for dep_uid in &task.depends_on {
        add_dependency(conn, meta, item_id, dep_uid)?;
    }
    ensure_task_mirror(conn, meta, item_id, &task.home)?;
    // `parent` was checked (or is a step) before anything was written.
    attach(conn, meta, parent, item_id)?;
    Ok(item_id)
}

/// Refuse `parent` as a task's container unless it homes tasks
/// ([`crate::plan::homes_tasks`]): a plan step, or a task under one. The one check behind
/// [`create`], [`add_subtask`], [`set_container`] and so [`move_under`].
fn check_parent(conn: &Connection, parent: ItemId) -> Result<()> {
    let p = crate::item::get(conn, parent)?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {parent}"))))?;
    if crate::plan::homes_tasks(conn, parent)? {
        Ok(())
    } else {
        Err(crate::plan::unplanned_parent(&p.uid, &p.kind))
    }
}

/// A task filed under `parent` lives in `parent`'s repository: a `home` naming one repository
/// ([`crate::mount::repo_of_namespace`]) under a step or task of another
/// ([`crate::plan::repo_of_task`]) is refused, so no creator files one repository's task in
/// another's namespace. A home naming no repository (`tasks/inbox`), or a parent whose design names
/// none, is no disagreement. Mirrors are not judged: a mirror is a reference the caller chose.
fn check_home_repo(conn: &Connection, parent: ItemId, home: &str) -> Result<()> {
    let normalized = crate::ns::normalize(home).unwrap_or_else(|_| home.to_owned());
    let Some(home_repo) = crate::mount::repo_of_namespace(&normalized) else {
        return Ok(());
    };
    let Some(parent_repo) = crate::plan::repo_of_task(conn, parent)? else {
        return Ok(());
    };
    if home_repo == parent_repo {
        return Ok(());
    }
    let parent_uid = crate::item::get(conn, parent)?.map_or_else(|| parent.to_string(), |p| p.uid);
    Err(Error::Types(TypeError::Validation(format!(
        "`{parent_uid}` is in repo `{parent_repo}`'s plan, but the task's home `{normalized}` is in \
         repo `{home_repo}`: a task lives in the repository of the step it is filed under. Drop the \
         `--home`/`+<ns>` to home it in `{DEFAULT_ROOT}/repos/{parent_repo}/inbox`, or file it \
         under a step of `{home_repo}`"
    ))))
}

/// The `tasks/` mirror namespace for a task homed at `home`, or `None` if `home` is already
/// under `tasks/`. A leading `repos/` is stripped so `repos/jkb/openspec/x` mirrors at
/// `tasks/jkb/openspec/x`, keeping all of a repo's tasks under `tasks/<repo>/**`.
fn tasks_mirror_ns(home: &str) -> Option<String> {
    if home == DEFAULT_ROOT || home.starts_with(&format!("{DEFAULT_ROOT}/")) {
        return None;
    }
    let rest = home.strip_prefix("repos/").unwrap_or(home);
    Some(format!("{DEFAULT_ROOT}/{rest}"))
}

/// Every name `ns` goes by across the `tasks/` mirror: itself, its `tasks/…` mirror
/// ([`tasks_mirror_ns`]), and every home that mirrors there (`repos/<rest>`, and `<rest>` for a home
/// outside `repos/`) — the same set from any one of them. What a rule about a namespace holds against,
/// so a rule written for one name is not stepped around through another (review rounds 6–7).
#[must_use]
pub fn mirror_forms(ns: &str) -> Vec<String> {
    let mirror = tasks_mirror_ns(ns).unwrap_or_else(|| ns.to_owned());
    let mut forms = vec![ns.to_owned(), mirror.clone()];
    if let Some(rest) = mirror.strip_prefix(&format!("{DEFAULT_ROOT}/")) {
        // Only a home that really mirrors here — a repository named `tasks` or `repos` has homes
        // that do not (review round 8).
        for home in [format!("repos/{rest}"), rest.to_owned()] {
            if tasks_mirror_ns(&home).as_deref() == Some(mirror.as_str()) {
                forms.push(home);
            }
        }
    }
    forms.sort();
    forms.dedup();
    forms
}

/// Ensure a task homed at `home` (its Primary namespace) has a `tasks/…` Reference mirror
/// (a symbolic link) when `home` is outside `tasks/`, so `tasks/**` is the complete task
/// index. Idempotent; returns whether a mirror was added.
///
/// # Errors
/// Returns an error if a query or placement fails.
pub fn ensure_task_mirror(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    home: &str,
) -> Result<bool> {
    let Some(mirror) = tasks_mirror_ns(home) else {
        return Ok(false);
    };
    // A home at the namespace limits can leave its mirror one segment or a few bytes past them; say
    // so, rather than report the user's own path as the one too deep.
    if let Err(e) = ns::normalize(&mirror) {
        return Err(TypeError::Validation(format!(
            "a task homed at `{home}` needs the mirror `{mirror}`, which a namespace cannot be: {e}"
        ))
        .into());
    }
    let ns_id = ns::ensure(conn, meta, &mirror)?;
    let exists = conn
        .prepare_cached(
            "SELECT 1 FROM placements WHERE item_id = ?1 AND namespace_id = ?2 LIMIT 1",
        )?
        .query_row(params![item.get(), ns_id.get()], |_| Ok(true))
        .optional()?
        .unwrap_or(false);
    if exists {
        return Ok(false);
    }
    placement::place(conn, meta, item, ns_id, PlacementRole::Reference, 0)?;
    Ok(true)
}

/// Re-home a task: make `namespace` its sole primary placement (via
/// [`placement::set_primary`]) and reconcile the auto-managed `tasks/…` mirror so it tracks
/// the new home. The stale mirror for the *previous* home ([`tasks_mirror_ns`]) is unplaced
/// and a fresh mirror for the new home is ensured, so `tasks/**` never surfaces a task under
/// a home it no longer has (design D26). Non-task items and moves within `tasks/` are
/// re-homed without touching mirrors. Idempotent when the home is unchanged.
///
/// # Errors
/// Returns an error if a query, placement, or changelog append fails.
pub fn set_primary_home(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    namespace: NamespaceId,
    position: i64,
) -> Result<()> {
    // Capture the pre-move primary home and kind before `set_primary` rewrites the placement.
    let old_home: Option<String> = conn
        .prepare_cached(
            "SELECT n.path FROM placements p
             JOIN namespaces n ON n.id = p.namespace_id
             WHERE p.item_id = ?1 AND p.role = 'primary' LIMIT 1",
        )?
        .query_row([item.get()], |r| r.get(0))
        .optional()?;
    let is_task: bool = conn
        .prepare_cached("SELECT kind = 'task' FROM items WHERE id = ?1")?
        .query_row([item.get()], |r| r.get(0))?;

    placement::set_primary(conn, meta, item, namespace, position)?;

    // Only tasks carry a `tasks/…` mirror; other kinds are simply re-homed.
    if !is_task {
        return Ok(());
    }
    let new_home: String = conn
        .prepare_cached("SELECT path FROM namespaces WHERE id = ?1")?
        .query_row([namespace.get()], |r| r.get(0))?;
    let new_mirror = tasks_mirror_ns(&new_home);
    // Drop the previous home's auto-mirror when it no longer matches the current home.
    if let Some(old_home) = old_home {
        if let Some(old_mirror) = tasks_mirror_ns(&old_home) {
            if new_mirror.as_ref() != Some(&old_mirror) {
                if let Some(ns_id) = ns::get(conn, &old_mirror)? {
                    placement::unplace(conn, meta, item, ns_id)?;
                }
            }
        }
    }
    ensure_task_mirror(conn, meta, item, &new_home)?;
    Ok(())
}

/// Ensure every task whose Primary home is outside `tasks/` has a `tasks/…` mirror: the global
/// repair behind `jkb task mirror`. Idempotent; returns the number of mirrors added.
///
/// Sync does not call this: a file's import derives only its own tasks' mirrors
/// ([`ensure_mirrors_for`]).
///
/// # Errors
/// Returns an error if a query or placement fails.
pub fn ensure_all_mirrors(conn: &Connection, meta: &WriteMeta) -> Result<usize> {
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, n.path FROM items i
         JOIN placements p ON p.item_id = i.id AND p.role = 'primary'
         JOIN namespaces n ON n.id = p.namespace_id
         WHERE i.kind = 'task'",
    )?;
    let tasks = stmt
        .query_map([], |r| {
            Ok((ItemId::new(r.get::<_, i64>(0)?), r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    mirror_each(conn, meta, tasks)
}

/// [`ensure_all_mirrors`] for the tasks among `items` only; other kinds are ignored. Backs the
/// sync-time reconcile, which passes the items bound to the file it just imported.
///
/// Scoped because the reconcile runs once per importing file inside that file's transaction: the
/// global scan cost a pass over every task in the database per file, and made the file's import
/// fail — and roll back — on any task anywhere whose mirror cannot be derived (a home at the
/// namespace limits), however unrelated to the file.
///
/// # Errors
/// Returns an error if a query or placement fails.
pub fn ensure_mirrors_for(conn: &Connection, meta: &WriteMeta, items: &[ItemId]) -> Result<usize> {
    if items.is_empty() {
        return Ok(0);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, n.path FROM items i
         JOIN placements p ON p.item_id = i.id AND p.role = 'primary'
         JOIN namespaces n ON n.id = p.namespace_id
         WHERE i.kind = 'task' AND i.id IN (SELECT value FROM json_each(?1))",
    )?;
    let tasks = stmt
        .query_map(
            [crate::sql::json_ids(items.iter().map(|id| id.get()))],
            |r| Ok((ItemId::new(r.get::<_, i64>(0)?), r.get::<_, String>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    mirror_each(conn, meta, tasks)
}

/// [`ensure_task_mirror`] over `(task, home)` pairs, counting the mirrors added.
fn mirror_each(conn: &Connection, meta: &WriteMeta, tasks: Vec<(ItemId, String)>) -> Result<usize> {
    let mut added = 0;
    for (item, home) in tasks {
        if ensure_task_mirror(conn, meta, item, &home)? {
            added += 1;
        }
    }
    Ok(added)
}

/// Make `child` a subtask of `parent` (a `parent_of` edge, parent -> child).
///
/// A parent with any non-terminal child leaves the ready frontier (design D34.3), so this
/// is how a task too big for one branch is split into the pieces that actually get worked.
/// Cycle-guarded, so a task cannot become its own ancestor: [`edge::link`] refuses a `parent_of`
/// edge from a task already inside `child`, and [`crate::containment::contain`] a containment row
/// that would close a loop. A new subtask cannot close one; [`move_under`] could, and is refused
/// through these. Those guards cover the forward writers only: `jkb undo` restores edges and
/// containment rows with its own SQL, and an out-of-order undo can put a loop back (filed as a
/// follow-up task, not handled here).
///
/// The parent must be a plan step or a task under one (`check_parent`): anything else — a plan, a
/// span, a design, a task in no plan — would leave the subtask in no plan, which a plan's listing,
/// its *archived* and the unplanned read all walk from the steps to judge.
///
/// # Errors
/// Returns a validation error if `child` is `parent` or one of its ancestors, or if `parent` is
/// under no plan step; otherwise a database error.
pub fn add_subtask(
    conn: &Connection,
    meta: &WriteMeta,
    parent: ItemId,
    child: ItemId,
) -> Result<()> {
    check_parent(conn, parent)?;
    attach(conn, meta, parent, child)
}

/// [`add_subtask`] once `parent` is known to hold tasks: the edge, and the container.
fn attach(conn: &Connection, meta: &WriteMeta, parent: ItemId, child: ItemId) -> Result<()> {
    // The edge records the relationship; the containment row records that the child lives
    // inside the parent. Both here so they cannot drift — this is the only supported way to
    // make a subtask.
    edge::link(conn, meta, parent, child, EdgeType::ParentOf, None)?;
    replace_container(conn, meta, child, parent, 0)
}

/// Make `parent` the container of `child`, at `position` among its siblings, and drop the
/// `parent_of` edge from the container it leaves, if it had another.
///
/// A task has one container, and its `parent_of` edge stands beside that row, so replacing the
/// row alone left the old parent's edge behind: `jkb related` and the edge listings showed two
/// parents while the frontier and `ls`, which read containment, showed one. Every replacement of
/// a task's container goes through here so the two move together; both writes are journalled,
/// so `jkb undo` puts the old row and its edge back. The caller links `parent`'s own edge (as
/// [`add_subtask`] does, or the tasks file import before reconciling containment).
///
/// `parent` must be a plan step or a task under one, as for [`add_subtask`].
///
/// # Errors
/// A validation error when `parent` is under no plan step, or from
/// [`crate::containment::contain`] (`child` is `parent` or contains it); otherwise a database
/// error.
pub fn set_container(
    conn: &Connection,
    meta: &WriteMeta,
    child: ItemId,
    parent: ItemId,
    position: i64,
) -> Result<()> {
    check_parent(conn, parent)?;
    replace_container(conn, meta, child, parent, position)
}

/// [`set_container`] once its caller has checked `parent`.
fn replace_container(
    conn: &Connection,
    meta: &WriteMeta,
    child: ItemId,
    parent: ItemId,
    position: i64,
) -> Result<()> {
    if let Some(old) = crate::containment::parent(conn, child)? {
        if old != parent {
            edge::unlink(conn, meta, old, child, EdgeType::ParentOf)?;
        }
    }
    crate::containment::contain(conn, meta, child, parent, position)
}

/// What [`move_under`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// The task was already under that parent; nothing was written.
    Unchanged,
    /// The task moved, from its previous parent (`None`: it had none).
    Moved {
        /// The parent it left.
        from: Option<ItemId>,
    },
}

/// Move the existing task `child` under `new_parent` — another task, or an execution plan's step.
///
/// Its old `parent_of` edge goes through [`edge::unlink`] (journalled, so `jkb undo` restores
/// it) and the new parent is attached through [`add_subtask`], so the unplanned-parent refusal and
/// the cycle guard are the ones a new subtask meets. `containment::contain` is an upsert, journalled
/// as an update of the existing row, so undo puts the old container back (or removes the row the
/// task never had). Its placements and binding are untouched: a move changes what the task is
/// part of, not where it is filed.
///
/// A move into a plan step at the open-task cap is held to `over` as [`create`] holds a new task
/// ([`crate::plan::check_step_capacity`]), but only when it changes the task's step: an
/// unchanged move, or one between parents under the same step, is never refused. A reason given is
/// recorded on the task as an `over-cap=` tag.
///
/// # Errors
/// [`TypeError::NotFound`] when either item is missing; [`Error::StepFull`] for a full step and no
/// reason; a validation error when `child` is not a task, the reason is blank or overlong, or the
/// move is refused by [`add_subtask`]; otherwise a database error.
pub fn move_under(
    conn: &Connection,
    meta: &WriteMeta,
    child: ItemId,
    new_parent: ItemId,
    over: &OverCap,
) -> Result<Moved> {
    let invalid = |why: String| Error::Types(TypeError::Validation(why));
    let task = crate::item::get(conn, child)?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("item {child}"))))?;
    if task.kind != "task" {
        return Err(invalid(format!(
            "`{}` is a {}, not a task: only a task moves under a new parent",
            task.uid, task.kind
        )));
    }
    if crate::item::get(conn, new_parent)?.is_none() {
        return Err(Error::Types(TypeError::NotFound(format!(
            "item {new_parent}"
        ))));
    }
    let contained_in = crate::containment::parent(conn, child)?;
    let edge_parents = parent_edges(conn, child)?;
    if contained_in == Some(new_parent) && edge_parents == [new_parent] {
        return Ok(Moved::Unchanged);
    }
    // Asked before anything is written. `check_step_capacity` itself passes any parent that is not
    // a plan step (a subtask is not drift); here the move must also change the step.
    let over_cap = if crate::plan::step_of(conn, child)? == Some(new_parent) {
        None
    } else {
        crate::plan::check_step_capacity(conn, new_parent, over)?
    };
    for parent in &edge_parents {
        edge::unlink(conn, meta, *parent, child, EdgeType::ParentOf)?;
    }
    add_subtask(conn, meta, new_parent, child)?;
    if let Some(reason) = &over_cap {
        tag::apply(conn, meta, child, crate::plan::FACET_OVER_CAP, reason)?;
    }
    Ok(Moved::Moved {
        from: contained_in.or_else(|| edge_parents.first().copied()),
    })
}

/// The sources of every `parent_of` edge into `child`, in id order.
fn parent_edges(conn: &Connection, child: ItemId) -> Result<Vec<ItemId>> {
    let mut stmt = conn.prepare_cached(
        "SELECT src_item_id FROM edges WHERE dst_item_id = ?1 AND type = 'parent_of'
          ORDER BY src_item_id",
    )?;
    let rows = stmt.query_map([child.get()], |r| r.get::<_, i64>(0))?;
    Ok(rows
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(ItemId::new)
        .collect())
}

/// The direct subtasks of `parent`, ordered by priority (asc, nulls last) then uid — the
/// same ordering [`ready`] uses, so the list reads as a work queue.
///
/// # Errors
/// Returns an error if the query fails.
pub fn subtasks(conn: &Connection, parent: ItemId) -> Result<Vec<TaskRow>> {
    let mut out = Vec::new();
    subtasks_each(conn, parent, |row| {
        out.push(row);
        true
    })?;
    Ok(out)
}

/// [`subtasks`], handing each row to `each` as it is read — so a caller keeping only part of each
/// (a title) holds one body at a time. `each` returns whether to continue.
///
/// # Errors
/// Returns an error if the query fails.
pub fn subtasks_each(
    conn: &Connection,
    parent: ItemId,
    mut each: impl FnMut(TaskRow) -> bool,
) -> Result<()> {
    // Reads containment, not the edge: containment is where a node lives (design D35).
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.uid, i.content, i.status, i.priority, i.due
           FROM containment c JOIN items i ON i.id = c.child_item_id
          WHERE c.parent_item_id = ?1
          ORDER BY c.position, i.priority IS NULL, i.priority, i.uid",
    )?;
    let rows = stmt.query_map([parent.get()], |r| {
        Ok(TaskRow {
            id: ItemId::new(r.get(0)?),
            uid: r.get(1)?,
            title: r.get(2)?,
            status: r.get(3)?,
            priority: r.get(4)?,
            due: r.get(5)?,
        })
    })?;
    for row in rows {
        if !each(row?) {
            break;
        }
    }
    Ok(())
}

/// Whether every subtask of `parent` has reached a terminal status (`done`/`cancelled`).
/// True when there are no subtasks at all — a leaf is trivially complete.
///
/// This is the second half of the auto-close rule (design D34.4): a merged branch is
/// evidence the work landed, but a task with unfinished children did not finish.
///
/// # Errors
/// Returns an error if the query fails.
pub fn subtasks_all_terminal(conn: &Connection, parent: ItemId) -> Result<bool> {
    let open: i64 = conn
        .prepare_cached(concat!(
            "SELECT count(*) FROM containment c JOIN items i ON i.id = c.child_item_id
              WHERE c.parent_item_id = ?1
                AND ",
            jkb_types::sql_not_terminal!("i.status"),
        ))?
        .query_row([parent.get()], |r| r.get(0))?;
    Ok(open == 0)
}

/// Add a `depends_on` edge from `task` to the task with uid `dep_uid`. The edge is
/// rejected if it would introduce a cycle (via [`edge::link`]).
///
/// # Errors
/// Returns a validation error if `dep_uid` names no item or the edge would create a
/// cycle; otherwise a database error.
pub fn add_dependency(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    dep_uid: &str,
) -> Result<()> {
    let dep = item::id_for_uid(conn, dep_uid)?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("dependency task `{dep_uid}`"))))?;
    edge::link(conn, meta, task, dep, EdgeType::DependsOn, None)?;
    Ok(())
}

/// Transition `task` to a new [`TaskStatus`], recording the change in the changelog.
/// `blocked` is unrepresentable here — it is derived, never set (design D19).
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if `task` does not exist; otherwise a
/// database error.
pub fn set_status(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    status: TaskStatus,
) -> Result<()> {
    state_change(
        conn,
        meta,
        task,
        status,
        crate::lifecycle::TaskEvent::Override,
    )
}

/// Set a task's status because a **synced file says so** — the `tasks` serializer's
/// `[ ]`/`[x]`/`[~]`/`[-]`.
///
/// The same write as [`set_status`], routed through a different event, because they are
/// different things: one is an operator stating an answer, the other is an external authority
/// being read. Modelling the file's word as a *reconciliation* is what puts a guard on it — the
/// file may only speak for a task it actually backs — and what makes it show up in
/// `jkb task why` as the file's doing rather than as somebody's decision.
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if the task does not exist, or a database error.
pub fn set_status_from_file(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    status: TaskStatus,
) -> Result<()> {
    state_change(
        conn,
        meta,
        task,
        status,
        crate::lifecycle::TaskEvent::SetFromFile,
    )
}

/// Move a task to `status` through the lifecycle machine.
///
/// Both public setters funnel here, and both use a [`jkb_fsm::Dest::Stated`] event — one where
/// the *caller* names the destination. That is not the machine being bypassed; it is the shape
/// those two transitions genuinely have, and being rows means they carry the same obligations
/// as any other transition, including the claim release that a terminal status entails. That
/// release used to be a tail on this function, which meant a second writer of the column
/// silently did not perform it.
fn state_change(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    status: TaskStatus,
    event: crate::lifecycle::TaskEvent,
) -> Result<()> {
    let facts = observe(&crate::Conn::of(conn, meta), task)?;
    let facts = crate::lifecycle::TaskFacts {
        stated: Some(status),
        ..facts
    };
    let outcome = crate::transition::perform(
        conn,
        meta,
        task,
        &facts,
        event,
        &crate::transition::Labels::default(),
    )?;
    match outcome.refusal() {
        Some(why) => Err(Error::Types(TypeError::Validation(why))),
        None => Ok(()),
    }
}

/// The unfinished members of `lead`'s swarm group, in id order: every task other than `lead`
/// whose `swarm-lead=` facet names `lead`'s uid. The lead itself is excluded (the swarm tags the
/// lead with its own uid), and so is a finished task — a cancelled one keeps its facets, and
/// starting it again would revive it. A member carrying a second `swarm-lead=` value is still
/// listed: the caller decides what a contradiction means for it.
///
/// # Errors
/// [`jkb_types::Error::NotFound`] if `lead` does not exist, or a database error.
pub fn group_members(conn: &Connection, lead: ItemId) -> Result<Vec<ItemId>> {
    let lead_uid = item::get(conn, lead)?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("task {lead}"))))?
        .uid;
    let mut out = Vec::new();
    for id in tag::items_with(conn, crate::location::FACET_SWARM_LEAD, &lead_uid)? {
        if id == lead {
            continue;
        }
        let Some(meta) = item::get(conn, id)? else {
            continue;
        };
        let finished = meta
            .status
            .as_deref()
            .and_then(TaskStatus::from_db_str)
            .is_some_and(TaskStatus::is_terminal);
        if meta.kind == "task" && !finished {
            out.push(id);
        }
    }
    Ok(out)
}

/// The facts about a task that can be read from the database alone.
///
/// Everything the outside world knows — git, the filesystem, GitHub — is left
/// [`jkb_fsm::Fact::Unknown`], which is the honest value for *not asked*. Callers that have
/// looked fill those in; a caller that has not must not have its silence read as a `no`.
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if the task does not exist, or a database error.
pub fn observe(conn: &crate::Conn<'_>, task: ItemId) -> Result<crate::lifecycle::TaskFacts> {
    let (status, claimant, binding): (Option<String>, Option<String>, Option<String>) = conn
        .prepare_cached(
            "SELECT i.status, i.claimant_id, b.uri
               FROM items i LEFT JOIN bindings b ON b.item_id = i.id
              WHERE i.id = ?1",
        )?
        .query_row([task.get()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("task {task}"))))?;
    let status = status
        .as_deref()
        .and_then(TaskStatus::from_db_str)
        .unwrap_or(TaskStatus::Open);
    let claimant = claimant.as_deref().map(jkb_types::AgentId::parse);
    // The one liveness the database itself proves: a Claude session's claim is live while the
    // registry shows the session live, and gone once every process of it has ended — sessions'
    // answer, through its slot. Every other shape, and every claim with no provider, stays `Unknown`
    // here; only a probe where its owner lives can answer it.
    let owner_alive = match (&claimant, conn.registry().get(&LIVENESS)) {
        (Some(c), Some(liveness)) => liveness.owner_alive(conn, &c.as_str())?.unwrap_or_default(),
        _ => jkb_fsm::Fact::Unknown,
    };
    Ok(crate::lifecycle::TaskFacts {
        status,
        claimant,
        owner_alive,
        file_backed: jkb_fsm::Fact::from(
            binding.as_deref().is_some_and(|u| u.starts_with("file://")),
        ),
        open_subtasks: jkb_fsm::Fact::from(has_open_subtasks(conn, task)?),
        ..crate::lifecycle::TaskFacts::default()
    })
}

/// Whether this task has a non-terminal child (design D34.1: you work the leaves).
///
/// Asked of `containment`, which is where the answer lives (D35) and which is what
/// `query::SUBTASK_CLAUSE` reads — this is that anti-join written positively, over the same
/// table, so the land gate and the ready frontier cannot disagree about which parents are
/// held.
fn has_open_subtasks(conn: &Connection, task: ItemId) -> Result<bool> {
    Ok(conn
        .prepare_cached(concat!(
            "SELECT 1 FROM containment ct JOIN items c ON c.id = ct.child_item_id
              WHERE ct.parent_item_id = ?1
                AND ",
            jkb_types::sql_not_terminal!("c.status"),
            "
              LIMIT 1",
        ))?
        .query_row([task.get()], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Transition `task` to the status named by `status`, parsed from a manual string.
///
/// This is the boundary that enforces design D19: `blocked` (and any unknown
/// string) is **rejected** — blockedness is derived from `depends_on` edges.
///
/// # Errors
/// Returns a validation error if `status` is not a settable status
/// (`open`/`in_progress`/`needs_review`/`done`/`cancelled`), or the errors of
/// [`set_status`].
pub fn set_status_str(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    status: &str,
) -> Result<()> {
    let parsed = TaskStatus::from_manual_str(status).ok_or_else(|| {
        Error::Types(TypeError::Validation(format!(
            "cannot set status `{status}`: settable statuses are open, in_progress, \
             needs_review, done, cancelled (blocked is derived from depends_on edges, not set)"
        )))
    })?;
    set_status(conn, meta, task, parsed)
}

/// [`set_status_str`], attributed to the synced file that stated it.
///
/// # Errors
/// Returns [`jkb_types::Error::Validation`] if `status` is not a settable status or the file is
/// not this task's authority, or a database error.
pub fn set_status_str_from_file(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    status: &str,
) -> Result<()> {
    let parsed = TaskStatus::from_manual_str(status).ok_or_else(|| {
        Error::Types(TypeError::Validation(format!(
            "cannot set status `{status}`: settable statuses are open, in_progress, \
             needs_review, done, cancelled (blocked is derived from depends_on edges, not set)"
        )))
    })?;
    set_status_from_file(conn, meta, task, parsed)
}

/// Set (or clear, with `None`) `task`'s priority.
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if `task` does not exist; otherwise a
/// database error.
pub fn set_priority(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    priority: Option<i64>,
) -> Result<()> {
    let before: Option<i64> = conn
        .prepare_cached("SELECT priority FROM items WHERE id = ?1")?
        .query_row([task.get()], |row| row.get::<_, Option<i64>>(0))
        .optional()?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("task {task}"))))?;
    conn.prepare_cached(
        "UPDATE items SET priority = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1",
    )?
    .execute(params![task.get(), priority])?;
    changelog::append(
        conn,
        meta,
        Op::Update,
        Entity::ITEMS,
        &task.get().to_string(),
        Some(&json!({ "priority": before })),
        Some(&json!({ "priority": priority })),
    )?;
    Ok(())
}

/// Set (or clear, with `None`) `task`'s due date.
///
/// # Errors
/// Returns [`jkb_types::Error::NotFound`] if `task` does not exist; otherwise a
/// database error.
pub fn set_due(conn: &Connection, meta: &WriteMeta, task: ItemId, due: Option<&str>) -> Result<()> {
    check_due(due)?;
    let before: Option<String> = conn
        .prepare_cached("SELECT due FROM items WHERE id = ?1")?
        .query_row([task.get()], |row| row.get::<_, Option<String>>(0))
        .optional()?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("task {task}"))))?;
    conn.prepare_cached(
        "UPDATE items SET due = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1",
    )?
    .execute(params![task.get(), due])?;
    changelog::append(
        conn,
        meta,
        Op::Update,
        Entity::ITEMS,
        &task.get().to_string(),
        Some(&json!({ "due": before })),
        Some(&json!({ "due": due })),
    )?;
    Ok(())
}

/// Whether `task` is **blocked**: it has a `depends_on` edge to a task that is not yet
/// settled — i.e. not terminal (`done`/`cancelled`; see
/// `TaskStatus::unblocks_dependents`). This is the derived state that stands in for a
/// stored `blocked` status (design D19); it mirrors the anti-join in [`crate::query`]'s
/// `is:ready`. A cancelled dependency will never complete, so it unblocks; a
/// `needs_review` dependency is not yet landed and may bounce back, so it blocks
/// (design D27.7).
///
/// # Errors
/// Returns an error if the query fails.
pub fn is_blocked(conn: &Connection, task: ItemId) -> Result<bool> {
    let hit: Option<i64> = conn
        .prepare_cached(concat!(
            "SELECT 1 FROM edges e JOIN items d ON e.dst_item_id = d.id
             WHERE e.src_item_id = ?1 AND e.type = 'depends_on'
               AND ",
            jkb_types::sql_not_terminal!("d.status"),
            "
             LIMIT 1",
        ))?
        .query_row([task.get()], |row| row.get(0))
        .optional()?;
    Ok(hit.is_some())
}

/// A task reference as a user types it, made a uid: a `:`-bearing reference is a uid already, a
/// bare slug gets `task:` in front.
#[must_use]
pub fn canonical_uid(reference: &str) -> String {
    if reference.contains(':') {
        reference.to_owned()
    } else {
        format!("task:{reference}")
    }
}

/// The item a task reference names: a full uid, or a bare slug tried as `task:<slug>` first and
/// then as itself. `None` when neither exists.
///
/// # Errors
/// Returns an error if the query fails.
pub fn resolve_ref(conn: &Connection, reference: &str) -> Result<Option<ItemId>> {
    if reference.contains(':') {
        return item::id_for_uid(conn, reference);
    }
    match item::id_for_uid(conn, &canonical_uid(reference))? {
        Some(id) => Ok(Some(id)),
        None => item::id_for_uid(conn, reference),
    }
}

/// The **ready frontier**: tasks (`kind = 'task'`) whose status is non-terminal and
/// which have no `depends_on` edge to a non-terminal task, narrowed by everything `query`
/// asks. Ordered by priority (ascending, nulls last) then due date (ascending, nulls last).
///
/// The rows of [`ready_ids`], the one place the frontier's filter is built: this took a scope
/// and tags, the shape that let every other predicate fall away silently.
///
/// # Errors
/// Returns an error if evaluation or the ordered load fails.
pub fn ready(conn: &Connection, query: Query) -> Result<Vec<TaskRow>> {
    let ids = ready_ids(conn, query, None)?;
    load_ordered(conn, &ids)
}

/// The ready frontier's order: priority (ascending, nulls last), then due date (ascending, nulls
/// last), then id. One copy, for [`load_ordered`] and [`ready_ids`].
const READY_ORDER: &str = "priority IS NULL, priority ASC, due IS NULL, date(due) ASC, id";

/// Load the given items as [`TaskRow`]s, ordered by priority then due (nulls last).
fn load_ordered(conn: &Connection, ids: &[ItemId]) -> Result<Vec<TaskRow>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    // One bound list (`sql::json_ids`), never a placeholder per id.
    let sql = format!(
        "SELECT id, uid, content, status, priority, due FROM items
         WHERE id IN (SELECT value FROM json_each(?1))
         ORDER BY {READY_ORDER}"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt
        .query_map([ids_json(ids)], |row| {
            Ok(TaskRow {
                id: ItemId::new(row.get(0)?),
                uid: row.get(1)?,
                title: row.get(2)?,
                status: row.get(3)?,
                priority: row.get(4)?,
                due: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn ids_json(ids: &[ItemId]) -> String {
    crate::sql::json_ids(ids.iter().map(|id| id.get()))
}

/// The ready frontier's ids among those `query` matches, in [`ready`]'s order, at most `limit` of
/// them — ordered and cut in SQL without loading a single body, for a caller that loads the rows it
/// keeps one at a time.
///
/// **The whole query, not its scope and tags.** This took only those two, so every other predicate
/// a caller wrote (`-tag:`, `status:`, `priority<`, a full-text word) was dropped without a word
/// and the frontier answered as if it had not been asked: the swarm coordinator's
/// `-tag:swarm-settled=…` exclusion was a no-op, and a run whose given-up tasks came straight back
/// never ended. `kind` is forced to `task` and readiness added; a `~"…"` vector term is not applied
/// (it ranks, in `jkb-search`, and the frontier has its own order); everything else narrows it.
///
/// # Errors
/// Returns an error if evaluation or the ordering query fails.
pub fn ready_ids(conn: &Connection, query: Query, limit: Option<usize>) -> Result<Vec<ItemId>> {
    // `limit` too: `evaluate` cuts by id before this orders by priority, so a caller's limit would
    // keep the lowest ids rather than the top of the frontier. This function's own `limit` cuts.
    let ids = Query {
        kind: Some("task".to_owned()),
        ready: true,
        limit: None,
        ..query
    }
    .evaluate(conn)?;
    let limit = limit.map_or(-1, |l| i64::try_from(l).unwrap_or(i64::MAX));
    let mut stmt = conn.prepare_cached(&ready_order_sql())?;
    let rows = stmt
        .query_map(params![ids_json(&ids), limit], |row| {
            Ok(ItemId::new(row.get(0)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// [`ready_ids`]'s ordering statement: the frontier's ids `?1`, in [`READY_ORDER`], at most `?2`.
/// Read from the frontier's own index (`idx_items_ready`, V068), which holds the priority and due
/// date it orders by, so ordering the frontier reads no task's row. Every id it is given is one
/// [`crate::query::Query::evaluate`] just read from that index; one a writer claimed or finished
/// between the two statements is left out, which is the answer a moment later.
fn ready_order_sql() -> String {
    format!(
        "{} WHERE {} AND i.id IN (SELECT value FROM json_each(?1))
         ORDER BY {READY_ORDER} LIMIT ?2",
        crate::query::SELECT_TASK_FRONTIER,
        crate::query::TASK_FRONTIER_ROWS,
    )
}

/// The parsed result of the quick-add DSL. Placements/tags/deps preserve their order
/// of appearance; the title is the concatenation of the non-modifier words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickAdd {
    /// The task title (all bare/quoted words, space-joined).
    pub title: String,
    /// `!p<n>` — priority.
    pub priority: Option<i64>,
    /// `@<date>` — due date.
    pub due: Option<String>,
    /// `+<ns>` — additional (reference) placements.
    pub placements: Vec<String>,
    /// `#<facet>=<value>` — tags.
    pub tags: Vec<(String, String)>,
    /// `^<uid>` — dependency uids.
    pub depends_on: Vec<String>,
}

/// Parse the quick-add DSL: `<title words> !p<n> @<date> +<ns> #<facet>=<value>
/// ^<uid>` (modifiers in any order; `"…"` groups spaces in the title). Mirrors the
/// quote-aware tokenizer of the query DSL (see [`crate::query`]).
///
/// # Errors
/// Returns a validation error naming the offending token if a modifier is malformed,
/// or if no title words are present.
pub fn parse_quick_add(input: &str) -> Result<QuickAdd> {
    let mut qa = QuickAdd::default();
    let mut title_words: Vec<String> = Vec::new();

    if has_unterminated_quote(input) {
        return Err(bad(input, "unterminated `\"` quote"));
    }
    for token in tokenize_escaped(input) {
        if let Some(v) = token.strip_prefix("!p") {
            qa.priority = Some(
                v.parse::<i64>()
                    .map_err(|_| bad(&token, "`!p` takes an integer, e.g. `!p1`"))?,
            );
        } else if let Some(v) = token.strip_prefix('@') {
            if v.is_empty() {
                return Err(bad(&token, "`@` takes a date, e.g. `@2026-07-15`"));
            }
            qa.due = Some(v.to_owned());
        } else if let Some(v) = token.strip_prefix('+') {
            if v.is_empty() {
                return Err(bad(&token, "`+` takes a namespace, e.g. `+repos/app`"));
            }
            qa.placements.push(v.to_owned());
        } else if let Some(v) = token.strip_prefix('#') {
            let (facet, value) = v
                .split_once('=')
                .ok_or_else(|| bad(&token, "`#` takes facet=value, e.g. `#size=small`"))?;
            if facet.is_empty() || value.is_empty() {
                return Err(bad(&token, "`#` takes a non-empty facet and value"));
            }
            qa.tags.push((facet.to_owned(), value.to_owned()));
        } else if let Some(v) = token.strip_prefix('^') {
            if v.is_empty() {
                return Err(bad(&token, "`^` takes a dependency uid, e.g. `^task:abc`"));
            }
            qa.depends_on.push(v.to_owned());
        } else {
            title_words.push(unquote_unescape(&token));
        }
    }

    qa.title = title_words.join(" ");
    if qa.title.is_empty() {
        return Err(bad(input, "a task needs a title"));
    }
    Ok(qa)
}

/// Build an actionable parse error naming the offending token.
fn bad(token: &str, expected: &str) -> Error {
    Error::Types(TypeError::Validation(format!(
        "invalid quick-add token `{token}`: {expected}"
    )))
}

/// Make `task` loose, as a task created before every task was filed under a plan step was: its
/// container row and the `parent_of` edge beside it are removed. Tests only — what the guards
/// refuse to write, built from the rows a pre-guard build left.
#[cfg(test)]
pub(crate) fn make_loose(conn: &Connection, meta: &WriteMeta, task: ItemId) -> Result<()> {
    if let Some(parent) = crate::containment::parent(conn, task)? {
        edge::unlink(conn, meta, parent, task, EdgeType::ParentOf)?;
        crate::containment::uncontain(conn, meta, task)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// The SQL spellings of the terminal set, evaluated by `SQLite` itself, agree with
    /// `TaskStatus::is_terminal` for every status — and `sql_not_terminal!` passes a NULL
    /// status (a non-task item), which the readiness and blocker anti-joins rely on.
    #[test]
    fn sql_terminal_fragments_agree_with_is_terminal_in_sqlite() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let not_terminal = |s: Option<&str>| -> bool {
            conn.query_row(
                concat!(
                    "SELECT ",
                    jkb_types::sql_not_terminal!("x"),
                    " FROM (SELECT ?1 AS x)"
                ),
                [s],
                |r| r.get(0),
            )
            .unwrap()
        };
        let in_list = |s: &str| -> bool {
            conn.query_row(
                concat!("SELECT ?1 IN ", jkb_types::sql_terminal_list!()),
                [s],
                |r| r.get(0),
            )
            .unwrap()
        };
        for status in jkb_types::TaskStatus::ALL {
            let s = status.as_str();
            assert_eq!(in_list(s), status.is_terminal(), "{s}");
            assert_eq!(not_terminal(Some(s)), !status.is_terminal(), "{s}");
        }
        assert!(not_terminal(None));
    }

    /// `ready_ids` is the frontier `ready` lists, in `ready`'s order, cut by its limit — over mixed
    /// priorities, due dates and nulls, where the tie-breaks are. And `ready`'s own load takes more
    /// ids than `SQLite` has variables.
    #[test]
    fn ready_ids_orders_and_limits_as_ready_does() {
        use crate::query::Scope;
        let db = crate::Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            for (uid, priority, due) in [
                ("task:a", Some(2), Some("2026-10-01")),
                ("task:b", Some(2), None),
                ("task:c", None, Some("2026-09-01")),
                ("task:d", Some(1), Some("2026-12-01")),
                ("task:e", None, None),
                ("task:f", Some(2), Some("2026-09-15")),
                ("task:g", Some(1), Some("2026-12-01")),
            ] {
                let mut t = super::NewTask::new(uid, uid, crate::task::Under::inbox_of("t"));
                t.priority = priority;
                t.due = due.map(str::to_owned);
                super::create(c, m, &t)?;
            }
            Ok(())
        })
        .unwrap();
        db.read(|c| {
            let listed: Vec<_> = super::ready(
                c,
                crate::query::Query {
                    scope: Scope::All,
                    ..crate::query::Query::default()
                },
            )?
            .into_iter()
            .map(|r| r.id)
            .collect();
            assert_eq!(listed.len(), 7);
            assert_eq!(
                super::ready_ids(c, crate::query::Query::default(), None)?,
                listed
            );
            assert_eq!(
                super::ready_ids(c, crate::query::Query::default(), Some(3))?,
                listed[..3]
            );
            let many: Vec<_> = (1..=40_000).map(jkb_types::ItemId::new).collect();
            // Every item, the Open work design, plan and step the tasks are filed under included.
            assert_eq!(super::load_ordered(c, &many)?.len(), 7 + 3);
            Ok(())
        })
        .unwrap();
    }

    /// A finished task must not keep a claim. `jkb task start` claims and
    /// `jkb task close-merged` completes, so without this every auto-closed task turned up
    /// as an orphaned claim in `doctor` — the manual cleanup that automation was removing.
    #[test]
    fn completing_a_task_clears_its_claim() {
        use crate::claim;
        let db = crate::Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |conn, meta| {
                let id = super::create(
                    conn,
                    meta,
                    &super::NewTask::new("task:c", "claimed", crate::task::Under::inbox_of("t")),
                )?;
                claim::claim(conn, meta, id, "host:1")?;
                Ok(id)
            })
            .unwrap();
        let held = |want: jkb_types::ItemId| {
            db.read(|c| claim::claimed(c))
                .unwrap()
                .into_iter()
                .any(|c| c.id == want)
        };
        assert!(held(id));

        // Terminal in either direction clears it...
        db.write_txn("t", move |conn, meta| {
            super::set_status(conn, meta, id, jkb_types::TaskStatus::Done)
        })
        .unwrap();
        assert!(!held(id), "a done task must not still be claimed");

        // ...while a non-terminal transition leaves an in-flight claim alone.
        let id2 = db
            .write_txn("t", |conn, meta| {
                let id = super::create(
                    conn,
                    meta,
                    &super::NewTask::new("task:d", "wip", crate::task::Under::inbox_of("t")),
                )?;
                claim::claim(conn, meta, id, "host:2")?;
                super::set_status(conn, meta, id, jkb_types::TaskStatus::NeedsReview)?;
                Ok(id)
            })
            .unwrap();
        assert!(held(id2), "needs_review is not terminal — the claim stays");
    }

    use super::{
        add_dependency, create, is_blocked, mint_uid, parse_quick_add, ready, set_due,
        set_primary_home, set_priority, set_status_str, NewTask, QuickAdd,
    };
    use crate::query::Scope;
    use crate::{binding, item, ns, Db};
    use jkb_types::TaskStatus;

    fn uids(rows: &[super::TaskRow]) -> Vec<String> {
        rows.iter().map(|r| r.uid.clone()).collect()
    }

    #[test]
    fn mint_uid_slugs_the_title_with_a_task_prefix() {
        let uid = mint_uid("Fix the flaky test");
        assert!(uid.starts_with("task:fix-the-flaky-test-"), "{uid}");
        // The slug is the shared unicode-aware slug (matches the file-sync path).
        assert!(mint_uid("Café résumé").starts_with("task:café-résumé-"));
        // No alphanumerics → the `task` fallback, still unique via the suffix.
        assert!(mint_uid("!!! ???").starts_with("task:task-"));
    }

    #[test]
    fn quick_add_parses_every_modifier() {
        let qa = parse_quick_add(
            "fix flaky test !p1 @2026-07-15 +repos/monorepo/backend #size=small ^task:dep",
        )
        .unwrap();
        assert_eq!(qa.title, "fix flaky test");
        assert_eq!(qa.priority, Some(1));
        assert_eq!(qa.due.as_deref(), Some("2026-07-15"));
        assert_eq!(qa.placements, vec!["repos/monorepo/backend".to_owned()]);
        assert_eq!(qa.tags, vec![("size".to_owned(), "small".to_owned())]);
        assert_eq!(qa.depends_on, vec!["task:dep".to_owned()]);
    }

    #[test]
    fn quick_add_quotes_and_errors() {
        assert_eq!(
            parse_quick_add("\"exact title\" !p2").unwrap().title,
            "exact title"
        );
        assert!(parse_quick_add("!px review").is_err());
        assert!(parse_quick_add("#nofacet review").is_err());
        assert!(parse_quick_add("!p1 @2026-01-01").is_err()); // no title
    }

    #[test]
    fn quick_add_rejects_unterminated_quote() {
        let err = parse_quick_add("fix bug \"quoted title").unwrap_err();
        assert!(err.to_string().contains("unterminated"), "{err}");
    }

    #[test]
    fn from_quick_add_homes_first_placement_rest_mirror() {
        // No placement → the default inbox is the home, no mirrors (design D26.1).
        let t = NewTask::from_quick_add(
            "task:a",
            parse_quick_add("capture this").unwrap(),
            crate::task::Under::inbox_of("t"),
        );
        assert_eq!(t.home, super::DEFAULT_HOME);
        assert!(t.mirrors.is_empty());

        // `+a` alone → home `a`, no forced inbox mirror.
        let t = NewTask::from_quick_add(
            "task:b",
            parse_quick_add("do it +a").unwrap(),
            crate::task::Under::inbox_of("t"),
        );
        assert_eq!(t.home, "a");
        assert!(t.mirrors.is_empty());

        // `+a +b` → home `a`, mirror `b`.
        let t = NewTask::from_quick_add(
            "task:c",
            parse_quick_add("do it +a +b").unwrap(),
            crate::task::Under::inbox_of("t"),
        );
        assert_eq!(t.home, "a");
        assert_eq!(t.mirrors, vec!["b".to_owned()]);
    }

    #[test]
    fn create_places_home_primary_and_mirrors_reference() {
        let db = Db::open_in_memory().unwrap();
        let qa = parse_quick_add("do it +proj/x +repos/y").unwrap();
        let id = db
            .write_txn("t", move |conn, meta| {
                create(
                    conn,
                    meta,
                    &NewTask::from_quick_add("task:h", qa, crate::task::Under::inbox_of("t")),
                )
            })
            .unwrap();

        let roles = db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT n.path, p.role FROM placements p
                     JOIN namespaces n ON n.id = p.namespace_id
                     WHERE p.item_id = ?1 ORDER BY n.path",
                )?;
                let rows = stmt
                    .query_map([id.get()], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap();

        assert_eq!(
            roles,
            vec![
                ("proj/x".to_owned(), "primary".to_owned()),
                ("repos/y".to_owned(), "reference".to_owned()),
                // A task homed outside `tasks/` is auto-mirrored so `tasks/**` indexes it.
                ("tasks/proj/x".to_owned(), "reference".to_owned()),
            ]
        );
    }

    #[test]
    fn rehoming_a_task_moves_its_tasks_mirror() {
        let db = Db::open_in_memory().unwrap();
        let qa = parse_quick_add("do it +repos/jkb/a").unwrap();
        let id = db
            .write_txn("t", move |conn, meta| {
                ns::ensure(conn, meta, "repos/jkb")?; // the repo the home names is known
                create(
                    conn,
                    meta,
                    &NewTask::from_quick_add("task:h", qa, crate::task::Under::inbox_of("t")),
                )
            })
            .unwrap();

        // Re-home to a different repo subtree; the stale `tasks/jkb/a` mirror must go.
        db.write_txn("t", move |conn, meta| {
            let dst = ns::ensure(conn, meta, "repos/jkb/b")?;
            set_primary_home(conn, meta, id, dst, 0)
        })
        .unwrap();

        let roles = db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT n.path, p.role FROM placements p
                     JOIN namespaces n ON n.id = p.namespace_id
                     WHERE p.item_id = ?1 ORDER BY n.path",
                )?;
                let rows = stmt
                    .query_map([id.get()], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap();

        assert_eq!(
            roles,
            vec![
                ("repos/jkb/b".to_owned(), "primary".to_owned()),
                // The mirror tracks the new home; the old `tasks/jkb/a` mirror is gone.
                ("tasks/jkb/b".to_owned(), "reference".to_owned()),
            ]
        );
    }

    #[test]
    fn create_defaults_are_managed_under_inbox() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |conn, meta| {
                create(
                    conn,
                    meta,
                    &NewTask::new("task:a", "write docs", crate::task::Under::inbox_of("t")),
                )
            })
            .unwrap();

        // Managed binding — no repo file is ever written (scenario in the spec).
        let b = db
            .read(move |conn| binding::get(conn, id))
            .unwrap()
            .unwrap();
        assert_eq!(b.uri, "managed:");

        // Placed under the default home and defaults to `open`.
        let row = db
            .read(move |conn| {
                Ok(
                    conn.query_row("SELECT status FROM items WHERE id = ?1", [id.get()], |r| {
                        r.get::<_, String>(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(row, "open");
    }

    #[test]
    fn blocked_status_is_not_settable() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |conn, meta| {
                create(
                    conn,
                    meta,
                    &NewTask::new("task:a", "a", crate::task::Under::inbox_of("t")),
                )
            })
            .unwrap();

        let err = db.write_txn("t", move |conn, meta| {
            set_status_str(conn, meta, id, "blocked")
        });
        assert!(err.is_err());

        // A real manual status is accepted.
        db.write_txn("t", move |conn, meta| {
            set_status_str(conn, meta, id, "in_progress")
        })
        .unwrap();
    }

    #[test]
    fn dependency_cycle_is_rejected() {
        let db = Db::open_in_memory().unwrap();
        let (a, _b) = db
            .write_txn("t", |conn, meta| {
                let a = create(
                    conn,
                    meta,
                    &NewTask::new("task:a", "a", crate::task::Under::inbox_of("t")),
                )?;
                let mut b_spec = NewTask::new("task:b", "b", crate::task::Under::inbox_of("t"));
                b_spec.depends_on = vec!["task:a".to_owned()]; // b depends on a
                let b = create(conn, meta, &b_spec)?;
                Ok((a, b))
            })
            .unwrap();

        // a depends_on b would close the cycle a -> b -> a.
        let cycle = db.write_txn("t", move |conn, meta| {
            add_dependency(conn, meta, a, "task:b")
        });
        assert!(cycle.is_err());
    }

    #[test]
    fn task_becomes_ready_when_dependency_completes() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write_txn("t", |conn, meta| {
                let b = create(
                    conn,
                    meta,
                    &NewTask::new("task:b", "b", crate::task::Under::inbox_of("t")),
                )?;
                let mut a_spec = NewTask::new("task:a", "a", crate::task::Under::inbox_of("t"));
                a_spec.depends_on = vec!["task:b".to_owned()];
                let a = create(conn, meta, &a_spec)?;
                Ok((a, b))
            })
            .unwrap();

        // While b is open: a is blocked, only b is ready.
        assert!(db.read(move |conn| is_blocked(conn, a)).unwrap());
        let frontier = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::All,
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert_eq!(uids(&frontier), vec!["task:b".to_owned()]);

        // Complete b.
        db.write_txn("t", move |conn, meta| set_status_str(conn, meta, b, "done"))
            .unwrap();

        // Now a is unblocked and ready; b (done) drops out.
        assert!(!db.read(move |conn| is_blocked(conn, a)).unwrap());
        let frontier = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::All,
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert_eq!(uids(&frontier), vec!["task:a".to_owned()]);
    }

    #[test]
    fn cancelled_dependency_unblocks_its_dependents() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write_txn("t", |conn, meta| {
                let b = create(
                    conn,
                    meta,
                    &NewTask::new("task:b", "b", crate::task::Under::inbox_of("t")),
                )?;
                let mut a_spec = NewTask::new("task:a", "a", crate::task::Under::inbox_of("t"));
                a_spec.depends_on = vec!["task:b".to_owned()];
                let a = create(conn, meta, &a_spec)?;
                Ok((a, b))
            })
            .unwrap();

        // While b is open, a is blocked.
        assert!(db.read(move |conn| is_blocked(conn, a)).unwrap());

        // Cancelling b (it will never complete) unblocks a — a becomes ready, and b
        // (terminal) is not itself ready.
        db.write_txn("t", move |conn, meta| {
            set_status_str(conn, meta, b, "cancelled")
        })
        .unwrap();
        assert!(!db.read(move |conn| is_blocked(conn, a)).unwrap());
        let frontier = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::All,
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert_eq!(uids(&frontier), vec!["task:a".to_owned()]);
    }

    #[test]
    fn needs_review_dependency_still_blocks_its_dependents() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write_txn("t", |conn, meta| {
                let b = create(
                    conn,
                    meta,
                    &NewTask::new("task:b", "b", crate::task::Under::inbox_of("t")),
                )?;
                let mut a_spec = NewTask::new("task:a", "a", crate::task::Under::inbox_of("t"));
                a_spec.depends_on = vec!["task:b".to_owned()];
                let a = create(conn, meta, &a_spec)?;
                Ok((a, b))
            })
            .unwrap();

        // While b is open, a is blocked.
        assert!(db.read(move |conn| is_blocked(conn, a)).unwrap());

        // Move b to needs_review (a reviewer is reviewing): its work is NOT yet landed on
        // the feature branch and may bounce back, so a stays blocked (design D27.7). b
        // itself, being non-terminal and unclaimed, is in the frontier — but a is not.
        db.write_txn("t", move |conn, meta| {
            set_status_str(conn, meta, b, "needs_review")
        })
        .unwrap();
        assert!(db.read(move |conn| is_blocked(conn, a)).unwrap());
        let frontier = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::All,
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert_eq!(uids(&frontier), vec!["task:b".to_owned()]);

        // Only once b lands (`done`) does a unblock.
        db.write_txn("t", move |conn, meta| set_status_str(conn, meta, b, "done"))
            .unwrap();
        assert!(!db.read(move |conn| is_blocked(conn, a)).unwrap());
        let frontier = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::All,
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert_eq!(uids(&frontier), vec!["task:a".to_owned()]);
    }

    #[test]
    fn ready_orders_by_priority_then_due() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |conn, meta| {
            // Two due today, one high-priority one low; one with no priority.
            let mut p2 = NewTask::new("task:p2", "p2", crate::task::Under::inbox_of("t"));
            p2.priority = Some(2);
            p2.due = Some("2026-07-02".to_owned());
            create(conn, meta, &p2)?;

            let mut p1 = NewTask::new("task:p1", "p1", crate::task::Under::inbox_of("t"));
            p1.priority = Some(1);
            p1.due = Some("2026-07-02".to_owned());
            create(conn, meta, &p1)?;

            create(
                conn,
                meta,
                &NewTask::new("task:none", "none", crate::task::Under::inbox_of("t")),
            )?;
            Ok(())
        })
        .unwrap();

        let frontier = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::All,
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        // p1 before p2 (priority asc), null-priority last.
        assert_eq!(
            uids(&frontier),
            vec![
                "task:p1".to_owned(),
                "task:p2".to_owned(),
                "task:none".to_owned()
            ]
        );
    }

    #[test]
    fn ready_is_scopable_to_a_repo_mirror() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |conn, meta| {
            let mut spec =
                NewTask::new("task:repo", "repo task", crate::task::Under::inbox_of("t"));
            spec.mirrors = vec!["repos/monorepo/backend".to_owned()];
            create(conn, meta, &spec)?;
            create(
                conn,
                meta,
                &NewTask::new(
                    "task:inbox",
                    "inbox only",
                    crate::task::Under::inbox_of("t"),
                ),
            )?;
            Ok(())
        })
        .unwrap();

        let in_repo = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::Subtree("repos/monorepo".to_owned()),
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert_eq!(uids(&in_repo), vec!["task:repo".to_owned()]);

        let elsewhere = db
            .read(|conn| {
                ready(
                    conn,
                    crate::query::Query {
                        scope: Scope::Subtree("repos/other".to_owned()),
                        ..crate::query::Query::default()
                    },
                )
            })
            .unwrap();
        assert!(elsewhere.is_empty());
    }

    #[test]
    fn set_priority_and_due_update_columns() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |conn, meta| {
                create(
                    conn,
                    meta,
                    &NewTask::new("task:a", "a", crate::task::Under::inbox_of("t")),
                )
            })
            .unwrap();
        db.write_txn("t", move |conn, meta| {
            set_priority(conn, meta, id, Some(3))?;
            set_due(conn, meta, id, Some("2026-08-01"))
        })
        .unwrap();

        let (p, d): (Option<i64>, Option<String>) = db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT priority, due FROM items WHERE id = ?1",
                    [id.get()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(p, Some(3));
        assert_eq!(d.as_deref(), Some("2026-08-01"));
    }

    #[test]
    fn quick_add_create_roundtrips_through_new_task() {
        let db = Db::open_in_memory().unwrap();
        let qa = parse_quick_add("release notes !p1 #size=small").unwrap();
        assert_eq!(
            qa,
            QuickAdd {
                title: "release notes".to_owned(),
                priority: Some(1),
                tags: vec![("size".to_owned(), "small".to_owned())],
                ..QuickAdd::default()
            }
        );

        let id = db
            .write_txn("t", move |conn, meta| {
                create(
                    conn,
                    meta,
                    &NewTask::from_quick_add("task:rn", qa, crate::task::Under::inbox_of("t")),
                )
            })
            .unwrap();

        // Status set to open on create, tag applied.
        let status = db
            .read(move |conn| {
                Ok(
                    conn.query_row("SELECT status FROM items WHERE id = ?1", [id.get()], |r| {
                        r.get::<_, String>(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(status, TaskStatus::Open.as_str());

        let tagged = db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT count(*) FROM tag_applications WHERE item_id = ?1 AND facet = 'size'",
                    [id.get()],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap();
        assert_eq!(tagged, 1);

        // Sanity: the uid resolves back to the created id.
        let looked_up = db
            .read(move |conn| item::id_for_uid(conn, "task:rn"))
            .unwrap();
        assert_eq!(looked_up, Some(id));
    }

    // ---- move_under ---------------------------------------------------------------------------

    mod move_under {
        use jkb_types::{EdgeType, ItemId, SyncMode};

        use super::super::{create, move_under, subtasks, Moved, NewTask, Under};
        use crate::{binding, containment, design, edge, item, Db};

        struct Fixture {
            db: Db,
            plan: String,
            step: ItemId,
            span: ItemId,
            a: ItemId,
            t: ItemId,
            loose: ItemId,
        }

        /// A design with a one-step plan and a span; task `a` under the step with subtask `t`; and
        /// `loose`, a task with no parent as a pre-guard build left one.
        fn fixture() -> Fixture {
            let db = Db::open_in_memory().unwrap();
            let (plan, step, span, a, t, loose) = db
                .write_txn("t", |c, m| {
                    let d = design::create(
                        c,
                        m,
                        "jkb",
                        "Code Factory",
                        "Build it.",
                        &crate::design::Author::operator(),
                    )?
                    .uid;
                    let p = crate::plan::create(c, m, &d, "Ship it", &["one".to_owned()])?;
                    let step = item::id_for_uid(c, &p.steps[0].uid)?.unwrap();
                    let version = design::read(c, &d)?.version.token();
                    let span = design::add_span(
                        c,
                        m,
                        &d,
                        &version,
                        "Build it.",
                        None,
                        design::Reviewer::Operator,
                        &crate::design::Author::operator(),
                    )?
                    .span
                    .unwrap();
                    let span = item::id_for_uid(c, &span)?.unwrap();
                    let a = create(c, m, &NewTask::new("task:a", "a", Under::Parent(step)))?;
                    let t = create(c, m, &NewTask::new("task:t", "t", Under::Parent(a)))?;
                    let loose = create(
                        c,
                        m,
                        &NewTask::new("task:loose", "loose", Under::inbox_of("t")),
                    )?;
                    super::super::make_loose(c, m, loose)?;
                    Ok((p.uid, step, span, a, t, loose))
                })
                .unwrap();
            Fixture {
                db,
                plan,
                step,
                span,
                a,
                t,
                loose,
            }
        }

        fn mv(db: &Db, child: ItemId, parent: ItemId) -> crate::Result<Moved> {
            db.write_txn("t", move |c, m| {
                move_under(c, m, child, parent, &super::super::OverCap::Refuse)
            })
        }

        /// `(containment parent, parent_of edge sources)` of `child`.
        fn parent_of(db: &Db, child: ItemId) -> (Option<ItemId>, Vec<ItemId>) {
            db.read(move |c| {
                let mut srcs: Vec<ItemId> = c
                    .prepare(
                        "SELECT src_item_id FROM edges WHERE dst_item_id = ?1 AND type = 'parent_of'",
                    )?
                    .query_map([child.get()], |r| r.get::<_, i64>(0))?
                    .map(|r| r.map(ItemId::new))
                    .collect::<rusqlite::Result<_>>()?;
                srcs.sort();
                Ok((containment::parent(c, child)?, srcs))
            })
            .unwrap()
        }

        fn kids(db: &Db, parent: ItemId) -> Vec<String> {
            db.read(move |c| subtasks(c, parent))
                .unwrap()
                .into_iter()
                .map(|r| r.uid)
                .collect()
        }

        fn plan_tasks(db: &Db, plan: &str) -> Vec<String> {
            let plan = plan.to_owned();
            db.read(move |c| crate::plan::show(c, &plan))
                .unwrap()
                .tasks()
                .map(|t| t.uid.clone())
                .collect()
        }

        fn undo(db: &Db) {
            db.write_txn("t", crate::undo::undo_last).unwrap();
        }

        #[test]
        fn a_subtask_moves_from_a_task_to_a_step_and_undo_puts_it_back() {
            let f = fixture();
            assert_eq!(
                mv(&f.db, f.t, f.step).unwrap(),
                Moved::Moved { from: Some(f.a) }
            );
            assert_eq!(parent_of(&f.db, f.t), (Some(f.step), vec![f.step]));
            assert_eq!(kids(&f.db, f.step), ["task:a", "task:t"]);
            assert!(
                kids(&f.db, f.a).is_empty(),
                "the old parent no longer lists it"
            );
            assert_eq!(plan_tasks(&f.db, &f.plan), ["task:a", "task:t"]);

            undo(&f.db);
            assert_eq!(parent_of(&f.db, f.t), (Some(f.a), vec![f.a]));
            assert_eq!(kids(&f.db, f.a), ["task:t"]);
            assert_eq!(kids(&f.db, f.step), ["task:a"]);
        }

        #[test]
        fn a_parentless_task_moves_under_a_step_and_undo_leaves_it_parentless() {
            let f = fixture();
            assert_eq!(
                mv(&f.db, f.loose, f.step).unwrap(),
                Moved::Moved { from: None }
            );
            assert_eq!(parent_of(&f.db, f.loose), (Some(f.step), vec![f.step]));
            assert_eq!(
                plan_tasks(&f.db, &f.plan),
                ["task:a", "task:t", "task:loose"]
            );
            undo(&f.db);
            assert_eq!(parent_of(&f.db, f.loose), (None, vec![]));
            assert_eq!(plan_tasks(&f.db, &f.plan), ["task:a", "task:t"]);
        }

        #[test]
        fn a_move_to_the_current_parent_is_unchanged_and_writes_nothing() {
            let f = fixture();
            let entries = |db: &Db| {
                db.read(|c| {
                    Ok(c.query_row("SELECT count(*) FROM changelog", [], |r| r.get::<_, i64>(0))?)
                })
                .unwrap()
            };
            let before = entries(&f.db);
            assert_eq!(mv(&f.db, f.t, f.a).unwrap(), Moved::Unchanged);
            assert_eq!(entries(&f.db), before);
            assert_eq!(parent_of(&f.db, f.t), (Some(f.a), vec![f.a]));
        }

        #[test]
        fn a_move_under_a_plan_a_span_or_a_loose_task_is_refused_and_leaves_the_parent() {
            let f = fixture();
            let plan =
                f.db.read({
                    let plan = f.plan.clone();
                    move |c| item::id_for_uid(c, &plan)
                })
                .unwrap()
                .unwrap();
            for parent in [plan, f.span, f.loose] {
                let e = mv(&f.db, f.t, parent).unwrap_err();
                assert!(e.to_string().contains("under no sprint"), "{e}");
                assert_eq!(parent_of(&f.db, f.t), (Some(f.a), vec![f.a]));
            }
            // Only a task is told how to plan itself first.
            let e = mv(&f.db, f.t, f.loose).unwrap_err();
            assert!(
                e.to_string()
                    .contains("jkb task move task:loose --under <sprint>"),
                "{e}"
            );
            let e = mv(&f.db, f.t, plan).unwrap_err();
            assert!(!e.to_string().contains("jkb task move"), "{e}");
        }

        #[test]
        fn a_move_that_would_make_a_task_its_own_ancestor_is_refused() {
            let f = fixture();
            // Under its own subtask, and under a grandchild reached only by a file's edge.
            let e = mv(&f.db, f.a, f.t).unwrap_err();
            assert!(e.to_string().contains("its own ancestor"), "{e}");
            let (top, sub) = (f.a, f.t);
            let grand =
                f.db.write_txn("t", move |c, m| {
                    let g = create(
                        c,
                        m,
                        &NewTask::new("task:g", "g", crate::task::Under::inbox_of("t")),
                    )?;
                    edge::link(c, m, sub, g, EdgeType::ParentOf, None)?;
                    Ok(g)
                })
                .unwrap();
            let e = mv(&f.db, top, grand).unwrap_err();
            assert!(e.to_string().contains("`task:g` is inside `task:a`"), "{e}");
            let e = mv(&f.db, top, top).unwrap_err();
            assert!(e.to_string().contains("its own parent"), "{e}");
            assert_eq!(parent_of(&f.db, top), (Some(f.step), vec![f.step]));
            assert_eq!(parent_of(&f.db, sub), (Some(top), vec![top]));
        }

        /// A containment row its edge has left behind (sync unlinks edges, never containment) is
        /// still a loop the move would close: `containment::contain` refuses it.
        #[test]
        fn a_move_under_a_task_contained_without_an_edge_is_refused_as_a_cycle() {
            let f = fixture();
            let (top, sub) = (f.a, f.t);
            let grand =
                f.db.write_txn("t", move |c, m| {
                    let g = create(
                        c,
                        m,
                        &NewTask::new("task:g", "g", crate::task::Under::inbox_of("t")),
                    )?;
                    containment::contain(c, m, g, sub, 0)?;
                    Ok(g)
                })
                .unwrap();
            let e = mv(&f.db, top, grand).unwrap_err();
            assert!(e.to_string().contains("cannot be contained by it"), "{e}");
            assert_eq!(parent_of(&f.db, top), (Some(f.step), vec![f.step]));
        }

        /// A task still bound to a line of a retired tasks.md moves like any other — under, out from
        /// under, or beside another line of its file: nothing syncs the file, so nothing puts it
        /// back. A non-task is refused.
        #[test]
        fn a_file_bound_task_moves_like_any_other_and_a_non_task_is_refused() {
            let f = fixture();
            let (top, sub) = (f.a, f.t);
            f.db.write_txn("t", move |c, m| {
                for (id, uri) in [
                    (top, "file:///r/tasks.md#a1"),
                    (sub, "file:///r/tasks.md#t1"),
                ] {
                    binding::set(c, m, id, uri, Some(SyncMode::Bidirectional), None)?;
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(
                mv(&f.db, sub, f.step).unwrap(),
                Moved::Moved { from: Some(f.a) }
            );
            assert_eq!(parent_of(&f.db, sub), (Some(f.step), vec![f.step]));
            mv(&f.db, f.loose, top).unwrap();
            assert_eq!(parent_of(&f.db, f.loose), (Some(top), vec![top]));
            let other =
                f.db.write_txn("t", |c, m| {
                    let design = design::create(
                        c,
                        m,
                        "jkb",
                        "Other",
                        "",
                        &crate::design::Author::operator(),
                    )?
                    .uid;
                    let plan = crate::plan::create(c, m, &design, "Next", &["two".to_owned()])?;
                    Ok(item::id_for_uid(c, &plan.steps[0].uid)?.unwrap())
                })
                .unwrap();
            assert_eq!(
                mv(&f.db, top, other).unwrap(),
                Moved::Moved { from: Some(f.step) }
            );
            // The step is not a task.
            let refused = mv(&f.db, f.step, f.a).unwrap_err();
            assert!(refused.to_string().contains("not a task"), "{refused}");
        }
    }
}

#[cfg(test)]
#[path = "task_title_tests.rs"]
mod title_tests;

#[cfg(test)]
#[path = "task_cap_tests.rs"]
mod cap_tests;

#[cfg(test)]
#[path = "task_home_repo_tests.rs"]
mod home_repo_tests;

#[cfg(test)]
#[path = "task_frontier_tests.rs"]
mod frontier_tests;

#[cfg(test)]
#[path = "task_group_tests.rs"]
mod group_tests;
