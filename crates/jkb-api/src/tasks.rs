//! The task-mutate set (tasks S6.2): the task writes a container agent needs, as typed operations.
//!
//! As with the read set ([`crate::kb`]), **each function here is the one implementation of its
//! write**: the host CLI runs it through a `LocalBackend` and the dev container through `jkb serve`.
//! Every write is pure database work, but one kind of database write is not contained by the database
//! (design r3.2 H4): a task **bound to a file** is written back to that file by the host's `jkb sync
//! --watch`. So a backend given [`FileRoots`] — what `jkb serve` gives its clients — refuses any write
//! to a task whose binding is a file outside those roots. Creating a task bound to a file, or binding
//! one to a file, is refused on every backend: that was the retired `tasks` serializer's, and tasks
//! are managed in jkb only. The host CLI's backend has no roots and is refused nothing else.
//!
//! Not in the set, on purpose: the session verbs, whose database steps are their own ops
//! ([`crate::sessions`]), `task reclaim` (it probes whether owners' processes are alive, which only their host can
//! answer), and `task mirror` (a sweep over every task).

use std::path::{Component, Path, PathBuf};

use jkb_core::lifecycle;
use jkb_core::location::{self, BranchWrite};
use jkb_core::transition;
use jkb_core::{binding, claim, edge, item, ns, placement, tag, task};
use jkb_types::{EdgeType, ItemId, PlacementRole};
use rusqlite::{Connection, OptionalExtension as _};
use serde::{Deserialize, Serialize};

use crate::{ApiError, ErrorCode};

/// The directories a backend's clients may cause host files to be written under, through a task's
/// file binding. `jkb serve` gives its clients the host's `~/repos` — the one host directory the dev
/// container binds (`.container/container.json`), so a sync write there is a write the container
/// could already make itself. Anything else is a host file the container cannot see, and a database
/// row must not choose it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRoots {
    roots: Vec<PathBuf>,
    /// The serving host's home, against which a client's `~/` path is resolved.
    home: Option<PathBuf>,
}

impl FileRoots {
    /// These directories, which must be absolute.
    #[must_use]
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots: roots.into_iter().filter(|r| r.is_absolute()).collect(),
            home: None,
        }
    }

    /// The serving host's home, which must be absolute: a client names a host directory as `~/…`,
    /// since its own home is somewhere else ([`Self::admits_home_path`]).
    #[must_use]
    pub fn with_home(mut self, home: PathBuf) -> Self {
        self.home = Some(home).filter(|h| h.is_absolute());
        self
    }

    /// Whether a path a client names — in a worktree-removal record, which the host's reap service acts
    /// on — is `~/`-relative, of ordinary components only, and under a root once resolved against this
    /// host's home. Anything else, an absolute path included, is refused: the client's absolute paths
    /// are in its own filesystem, not this one. Spelling only, as [`Self::admits`].
    #[must_use]
    pub fn admits_home_path(&self, path: &str) -> bool {
        let (Some(rest), Some(home)) = (path.strip_prefix("~/"), &self.home) else {
            return false;
        };
        // Segment by segment, not by `Path::components`, which drops an interior `.` and an empty
        // segment: what is stored is then exactly what was judged.
        if !rest
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
        {
            return false;
        }
        let path = home.join(rest);
        self.roots
            .iter()
            .any(|root| path.starts_with(root) && path != *root)
    }

    /// Whether a binding `uri` writes no host file outside these roots: not a `file://` uri at all,
    /// or one whose path lies under a root. Judged by the path's components (`binding::file_path`,
    /// the one fragment parse), without touching the filesystem: a path with `.` or `..` in it, or a
    /// relative one, is outside every root.
    ///
    /// **This judges spelling only.** It cannot see a symlink, and a dev container can plant one inside
    /// a root; what stops a sync write from following it is `jkb_core::nofollow`, on the sync side.
    #[must_use]
    pub fn admits(&self, uri: &str) -> bool {
        let Some(path) = binding::file_path(uri) else {
            return true;
        };
        let path = Path::new(path);
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return false;
        }
        self.roots.iter().any(|root| path.starts_with(root))
    }
}

fn forbidden(what: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Forbidden, what)
}

pub(crate) fn no_item(reference: &str) -> ApiError {
    ApiError::with_code(ErrorCode::NotFound, format!("no item with uid {reference}"))
}

/// The task a reference names, refused under `roots` when its binding is a file outside them.
pub(crate) fn writable(
    conn: &Connection,
    reference: &str,
    roots: Option<&FileRoots>,
) -> Result<ItemId, ApiError> {
    let id = task::resolve_ref(conn, reference)?.ok_or_else(|| no_item(reference))?;
    writable_id(conn, id, reference, roots)?;
    Ok(id)
}

/// Refuse item `id` (named `reference` in the refusal) under `roots` when its binding, or the `file://`
/// uid it was parsed with, is a file outside them — the rule [`writable`] applies to a task, for any
/// item.
pub(crate) fn writable_id(
    conn: &Connection,
    id: ItemId,
    reference: &str,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    let Some(roots) = roots else {
        return Ok(());
    };
    let refuse = |file: &str| {
        forbidden(format!(
            "{reference} is filed in {file}, outside the directories this client may cause host \
             files to be written in — the host's sync would write the change there. Run it on the \
             host."
        ))
    };
    if let Some(bound) = binding::get(conn, id)? {
        if !roots.admits(&bound.uri) {
            return Err(refuse(&bound.uri));
        }
    }
    // Its uid too: a task taken out of a file is rebound `managed:` but keeps the `file://` uid it was
    // parsed with, and when the line comes back sync re-attaches it by that uid — carrying whatever
    // was written to it meanwhile back into the file.
    let uid: Option<String> = conn
        .prepare_cached("SELECT uid FROM items WHERE id = ?1")
        .map_err(jkb_core::Error::from)?
        .query_row([id.get()], |r| r.get(0))
        .optional()
        .map_err(jkb_core::Error::from)?;
    if let Some(uid) = uid {
        if !roots.admits(&uid) {
            return Err(refuse(&uid));
        }
    }
    Ok(())
}

/// Refuse a write into namespace `path` under `roots` when the nearest mount at or above it is a file
/// mount outside them: what is placed there is exported into that directory.
pub(crate) fn ns_writable(
    conn: &Connection,
    path: &str,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    let Some(roots) = roots else {
        return Ok(());
    };
    let mut cur = Some(jkb_core::ns::normalize(path)?);
    while let Some(p) = cur {
        if let Some(id) = jkb_core::ns::get(conn, &p)? {
            if let Some(m) = jkb_core::mount::get(conn, id)? {
                if !roots.admits(&m.backing_uri) {
                    return Err(ApiError::with_code(
                        ErrorCode::Forbidden,
                        format!(
                            "`{path}` is written to {} by a mount, outside the directories this \
                             client may cause host files to be written in. Run it on the host.",
                            m.backing_uri
                        ),
                    ));
                }
                return Ok(());
            }
        }
        cur = p.rsplit_once('/').map(|(parent, _)| parent.to_owned());
    }
    Ok(())
}

/// The title limit and how its refusal ends, for a client that says how a body is given there.
pub use jkb_core::task::{MAX_TITLE_CHARS, TITLE_REFUSAL};

/// The largest body a task write may leave. An append loop otherwise grew one item — and its
/// changelog, which logs the before-state each round — without bound.
pub const MAX_CONTENT_BYTES: usize = 256 * 1024;

/// The most `+ns`, `#facet=value` and `^dep` modifiers one quick-add line may carry. Each is a
/// namespace chain, a tag or an edge written in the one transaction; a megabyte line of them was
/// hundreds of thousands of rows.
pub const MAX_QUICK_ADD_MODIFIERS: usize = 64;

fn check_len(what: &str, value: &str, max: usize) -> Result<(), ApiError> {
    if value.len() > max {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            format!("{what} of at most {max} bytes"),
        ));
    }
    Ok(())
}

/// The longest claim owner id a client may send. An owner is stored on the task and on every
/// transition it takes; unbounded, a request-sized owner claimed and released in a loop grew each
/// task's history by a megabyte a round.
pub const MAX_OWNER_BYTES: usize = 512;

pub(crate) fn check_owner(owner: &str) -> Result<(), ApiError> {
    if owner.is_empty() || owner.len() > MAX_OWNER_BYTES {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            format!("an owner id of 1 to {MAX_OWNER_BYTES} bytes"),
        ));
    }
    Ok(())
}

/// An owner a claim is about to be **taken** as: [`check_owner`], and in the spelling the lifecycle
/// stores (`AgentId`'s). A claim is stored canonically, so an owner sent in another spelling (`host:007`
/// is stored `host:7`) would never match its own claim again — every later compare-and-set, and its
/// own release, would miss. An owner that names an *existing* claim is only [`check_owner`]ed: it is
/// compared with what is stored, which a claim written outside the lifecycle may spell any way.
pub(crate) fn check_new_owner(owner: &str) -> Result<(), ApiError> {
    check_owner(owner)?;
    let canonical = jkb_types::AgentId::parse(owner).as_str();
    if canonical != owner {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            format!("owner {owner:?} would be stored as {canonical:?}; send it that way"),
        ));
    }
    Ok(())
}

/// Why `owner` cannot take the claim on `id` when the task is held **by `owner` in another spelling** —
/// a claim written by an older binary or by hand. The lifecycle compares parsed owners and passes it;
/// the claim's compare-and-set compares stored bytes and fails, which read as a race. The way out is
/// to release it as stored.
pub(crate) fn respelled_claim(
    conn: &Connection,
    id: ItemId,
    owner: &str,
) -> Result<Option<String>, ApiError> {
    Ok(claim::holder(conn, id)?
        .filter(|held| held != owner && jkb_types::AgentId::parse(held).as_str() == owner)
        .map(|held| {
            format!(
                "it is held as {held:?}, which is {owner}'s claim in an older spelling — release it \
                 as stored (`jkb task release <uid> --owner '{held}'`) and take it again"
            )
        }))
}

/// How `task.tag` treats the facet's other values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagMode {
    /// Add this value beside any others.
    Add,
    /// Make it the facet's only value.
    Set,
    /// Remove it.
    Rm,
}

/// What `task.add` was asked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // a request's flags, not state
#[serde(deny_unknown_fields)]
pub struct AddAsk {
    /// The quick-add line: `"text" !p1 @2026-07-15 +ns #facet=value ^dep-uid`.
    pub text: String,
    /// Home the task at exactly this namespace.
    #[serde(default)]
    pub home: Option<String>,
    /// Make it a subtask of this task.
    #[serde(default)]
    pub under: Option<String>,
    /// Home it in the ambient repo's backlog.
    #[serde(default)]
    pub backlog: bool,
    /// Outside any repo, `backlog` may home it in the global backlog — the client asked its user.
    #[serde(default)]
    pub global_backlog: bool,
    /// Required a binding into a `tasks` mount's file. That serializer is retired, so it is refused;
    /// kept on the wire for a client one build older.
    #[serde(default)]
    pub sync: bool,
    /// Forced a `managed:` binding, which every task now has: ignored, and kept on the wire for a
    /// client one build older.
    #[serde(default)]
    pub managed: bool,
    /// The client's working directory, for the ambient repo ([`crate::kb::ambient`]).
    #[serde(default)]
    pub cwd: String,
    /// The client's `$HOME`.
    #[serde(default)]
    pub client_home: String,
    /// Take `text` as the title, word for word, with no quick-add modifiers read from it.
    ///
    /// These four are left off the wire when unset, so a request that uses none of them is one an
    /// older `jkb serve` still reads.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub literal: bool,
    /// The priority, over any `!p` in the line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    /// The due date, over any `@` in the line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// A namespace to also place it under, as a reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub also: Option<String>,
    /// The task's body, stored after its title. Left off the wire when unset; an older `jkb serve`,
    /// which does not know it, refuses a request carrying one (`deny_unknown_fields`) rather than
    /// dropping it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Why the task belongs in an `under` plan step already at its open-task cap
    /// ([`jkb_core::plan::SPRINT_OPEN_CAP`]), recorded as an `over-cap=` tag. Left off the
    /// wire when unset, so a request that gives none still reads on an older `jkb serve`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over_cap_reason: Option<String>,
}

/// Why `task.add` created nothing.
#[derive(Debug)]
pub enum AddFailure {
    /// Refused.
    Refused(ApiError),
    /// `backlog` outside any repo needs the user's assent to home the task in the global backlog. The
    /// whole create ran first and is rolled back, so this is answered only when the request would
    /// otherwise succeed — a client asks its user a question whose answer decides the outcome — and
    /// the one rule for what counts as an explicit placement stays here.
    NeedsGlobalBacklogAssent,
}

impl From<ApiError> for AddFailure {
    fn from(e: ApiError) -> Self {
        Self::Refused(e)
    }
}

impl From<jkb_core::Error> for AddFailure {
    fn from(e: jkb_core::Error) -> Self {
        Self::Refused(e.into())
    }
}

/// `task.add`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Added {
    /// The new task's row id.
    pub id: i64,
    /// Its uid.
    pub uid: String,
    /// Its home namespace.
    pub home: String,
    /// The `tasks.md` it is bound to, when it is file-backed.
    pub binding: Option<String>,
}

/// `task.add`: create a task from a quick-add line, homed by the rules the CLI documents — `--home`
/// over a `+ns` in the line, a subtask beside its parent, a task under a step: the step's
/// repository's inbox (or its backlog), otherwise the ambient repo's inbox (or its backlog) — and
/// managed: a task is never bound to a file.
///
/// # Errors
/// A malformed line or ref, an `#onto=` tag, a home the rules cannot settle, `--sync` (the retired
/// `tasks` serializer's), [`ErrorCode::Forbidden`] for a caller held to the task `scope` — a
/// namespace that task is not placed in ([`crate::rbac::check_destination`]) — or a failed write.
pub fn add(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    ask: &AddAsk,
    server_home: Option<&Path>,
    scope: Option<ItemId>,
) -> Result<Added, AddFailure> {
    let invalid = |why: String| ApiError::with_code(ErrorCode::Invalid, why);
    check_add_len(ask)?;
    let mut qa = if ask.literal {
        let title = ask.text.trim();
        if title.is_empty() {
            return Err(invalid("a task title with some text".to_owned()).into());
        }
        task::QuickAdd {
            title: title.to_owned(),
            ..task::QuickAdd::default()
        }
    } else {
        task::parse_quick_add(&ask.text)?
    };
    if ask.priority.is_some() {
        qa.priority = ask.priority;
    }
    if let Some(due) = &ask.due {
        qa.due = Some(due.clone());
    }
    let modifiers = qa.placements.len() + qa.tags.len() + qa.depends_on.len();
    if modifiers > MAX_QUICK_ADD_MODIFIERS {
        return Err(invalid(format!(
            "a task line with at most {MAX_QUICK_ADD_MODIFIERS} `+ns`/`#tag`/`^dep` modifiers ({modifiers} given)"
        ))
        .into());
    }
    for (facet, value) in &qa.tags {
        // A land target is a fact about a *branch* and lives in that branch's record, so a facet
        // named `onto` reaches no reader. Refused rather than stored inert.
        if facet == "onto" {
            return Err(invalid(
                "`#onto=` records where a *branch* lands, not where a task is, so it cannot be set \
                 from a task line. Use `jkb task work <uid> --onto <branch>` or `jkb task start \
                 <uid> --branch <b> --onto <branch>`."
                    .to_owned(),
            )
            .into());
        }
        if facet == location::FACET_BRANCH {
            location::valid_ref(value)?;
        }
    }
    // `branch=` goes through `location::record_branch`, the one writer of that facet, after the task
    // exists — not through the quick-add tags.
    let branches: Vec<String> = qa
        .tags
        .iter()
        .filter(|(f, _)| f == location::FACET_BRANCH)
        .map(|(_, v)| v.clone())
        .collect();
    qa.tags.retain(|(f, _)| f != location::FACET_BRANCH);
    let mut explicit = !qa.placements.is_empty();
    let uid = task::mint_uid(&qa.title);
    // Settled below, once the parent (`--under`) or the ambient repo is known.
    let mut spec =
        task::NewTask::from_quick_add(uid.clone(), qa, task::Under::Default { ambient_repo: None });
    // `task::create` composes it after the title, and refuses a title of more than one line with it.
    spec.body.clone_from(&ask.body);
    // `task::create` holds an `--under` step to its open-task cap, and records a reason given.
    spec.over_cap = task::OverCap::from_reason(ask.over_cap_reason.as_deref());

    // `--home` wins over a `+<ns>` in the line: it is the unambiguous form, and the only one that
    // can carry a path containing whitespace.
    if let Some(home) = &ask.home {
        spec.home.clone_from(home);
        explicit = true;
    }
    let (parent, home_mount) = parent_and_home(
        conn,
        meta,
        ask,
        &mut spec,
        &mut explicit,
        scope,
        server_home,
    )?;
    let assented = settle_home(ask, &mut spec, explicit, home_mount.as_deref())?;
    spec.under = filed_under(conn, ask, parent, server_home)?;
    if let Some(also) = &ask.also {
        spec.mirrors.push(jkb_core::ns::normalize(also)?);
    }
    // Judged on where it will actually go, after `--home`, `+ns`, `--also` and the parent's home
    // have all had their say.
    if let Some(scope) = scope {
        for ns in std::iter::once(&spec.home).chain(&spec.mirrors) {
            crate::rbac::check_destination(conn, scope, ns)?;
        }
    }
    let synced = file_new_task(ask)?;

    let id = task::create(conn, meta, &spec)?;
    for branch in &branches {
        location::record_branch(conn, meta, id, branch, BranchWrite::Add)?;
    }
    // Asked last, after every write this request makes has succeeded, and answered by failing the
    // transaction so they are rolled back: a missing `^dep` or a refused placement is the answer, not
    // a question put to the user first.
    if !assented {
        return Err(AddFailure::NeedsGlobalBacklogAssent);
    }
    Ok(Added {
        id: id.get(),
        uid,
        home: spec.home,
        binding: synced,
    })
}

/// `task.add`'s `--under` parent, resolved, and the mount namespace to home by when nothing explicit
/// settles the home. A subtask defaults to living beside its parent (setting `spec.home` and
/// `explicit`). A plan step is placed nowhere, so a task under one is homed in the step's
/// repository (its design's, [`jkb_core::plan::repo_of_task`]), whatever the cwd; the ambient mount
/// only when nothing names a repository.
fn parent_and_home(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    ask: &AddAsk,
    spec: &mut task::NewTask,
    explicit: &mut bool,
    scope: Option<ItemId>,
    server_home: Option<&Path>,
) -> Result<(Option<ItemId>, Option<String>), AddFailure> {
    let mut parent_repo = None;
    let parent = match &ask.under {
        Some(reference) => {
            let pid = jkb_core::plan::resolve_parent_ref(conn, meta, reference)?
                .ok_or_else(|| AddFailure::Refused(no_item(reference)))?;
            if !*explicit {
                if let Some(home) = home_beside(conn, pid, scope)? {
                    spec.home = home;
                    *explicit = true;
                } else {
                    parent_repo = jkb_core::plan::repo_of_task(conn, pid)?;
                }
            }
            Some(pid)
        }
        None => None,
    };
    let home_mount = match (*explicit, parent_repo) {
        (true, _) => None,
        (false, Some(repo)) => Some(format!("repos/{repo}")),
        (false, None) => crate::kb::ambient(conn, &ask.cwd, &ask.client_home, server_home)?,
    };
    Ok((parent, home_mount))
}

/// `task.add`'s line, and its line and body together as they are stored, at most
/// [`MAX_CONTENT_BYTES`].
fn check_add_len(ask: &AddAsk) -> Result<(), ApiError> {
    check_len("a task line", &ask.text, MAX_CONTENT_BYTES)?;
    if let Some(body) = &ask.body {
        if ask.text.len() + body.len() > MAX_CONTENT_BYTES {
            return Err(ApiError::with_code(
                ErrorCode::Invalid,
                format!("a task line and body of at most {MAX_CONTENT_BYTES} bytes together"),
            ));
        }
    }
    Ok(())
}

/// Where `task.add` files its task: exactly the `--under` parent, else the default step for its
/// home, with the repo the client stands in as the fallback. `task::create` checks either before
/// anything is written, so a request with no step to file under is refused before the
/// global-backlog question.
fn filed_under(
    conn: &Connection,
    ask: &AddAsk,
    parent: Option<ItemId>,
    server_home: Option<&Path>,
) -> Result<task::Under, ApiError> {
    Ok(match parent {
        Some(pid) => task::Under::Parent(pid),
        None => task::Under::Default {
            ambient_repo: crate::kb::ambient(conn, &ask.cwd, &ask.client_home, server_home)?
                .and_then(|mount| jkb_core::mount::repo_of_namespace(&mount)),
        },
    })
}

/// Where a subtask of `parent` lives by default: beside it — unless that is inside a review round and
/// the caller is held to one task, which may not write there; its own task's home is then the nearest
/// place it may.
fn home_beside(
    conn: &Connection,
    parent: ItemId,
    scope: Option<ItemId>,
) -> Result<Option<String>, ApiError> {
    let beside = item::primary_namespace(conn, parent)?;
    if let (Some(scope), Some(home)) = (scope, beside.as_deref()) {
        if jkb_core::reviews::review_namespace_containing(conn, home)?.is_some() {
            return Ok(item::primary_namespace(conn, scope)?.or(beside));
        }
    }
    Ok(beside)
}

/// `task.add`'s homing, for a task with no explicit placement: `home_mount`'s backlog with
/// `backlog` (the global one only when the client confirmed it), else `home_mount`'s inbox mirrored
/// into the global inbox (D26.3), else the default home. `home_mount` is the `--under` parent's
/// repository when it names one, else the ambient mount. `false` when the global backlog is where it
/// goes and the client has not confirmed it — the home is still set, so the rest can be judged.
fn settle_home(
    ask: &AddAsk,
    spec: &mut task::NewTask,
    explicit: bool,
    home_mount: Option<&str>,
) -> Result<bool, ApiError> {
    let invalid = |why: &str| ApiError::with_code(ErrorCode::Invalid, why);
    // The whole mount namespace (`repos/proj`), not a repo name: a task is homed under
    // `tasks/<mount>/…` (`tasks/repos/proj/.backlog`), which is what the inbox's D26.3 mirror and
    // the tests pin. Unlike `jkb design`, which homes by repo name (`designs/proj`).
    if explicit {
        if ask.backlog {
            return Err(invalid(
                "--backlog conflicts with an explicit placement (`--home`, or a `+<ns>` in the task \
                 line)",
            ));
        }
    } else if ask.backlog {
        let root = task::DEFAULT_ROOT;
        if let Some(mount) = home_mount {
            spec.home = format!("{root}/{mount}/.backlog");
        } else {
            spec.home = format!("{root}/.backlog");
            return Ok(ask.global_backlog);
        }
    } else if let Some(mount) = home_mount {
        spec.home = format!("{}/{mount}/inbox", task::DEFAULT_ROOT);
        spec.mirrors = vec![task::DEFAULT_HOME.to_owned()];
    }
    Ok(true)
}

/// `task.add`'s binding, which is always `managed:` (`None`): tasks are managed in jkb only. `sync`
/// asked for the retired `tasks` serializer's file, so it is refused, naming the retirement.
fn file_new_task(ask: &AddAsk) -> Result<Option<String>, ApiError> {
    if ask.sync {
        return Err(sync_retired("--sync"));
    }
    Ok(None)
}

/// The refusal of a task file binding, asked for as `what`: binding a task to a file was the retired
/// `tasks` serializer's alone, so the retirement is named — from the one table of retired
/// serializers, never spelled here.
fn sync_retired(what: &str) -> ApiError {
    let retired = jkb_core::mount::RETIRED_SERIALIZERS
        .iter()
        .map(|r| {
            format!(
                "the {} serializer was retired {} ({})",
                r.name, r.since, r.why
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    ApiError::with_code(
        ErrorCode::Invalid,
        format!("{what}: {retired}; a task is always managed in jkb"),
    )
}

/// `task.set`: any of status, priority and due, in one transaction.
///
/// # Errors
/// Nothing to set, an unknown or derived status, [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`]
/// under `roots`, or a failed write.
pub fn set(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    status: Option<&str>,
    priority: Option<i64>,
    due: Option<&str>,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    if status.is_none() && priority.is_none() && due.is_none() {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            "nothing to set: pass at least one of --status/--priority/--due",
        ));
    }
    let id = writable(conn, reference, roots)?;
    if let Some(s) = status {
        task::set_status_str(conn, meta, id, s)?;
    }
    if let Some(p) = priority {
        task::set_priority(conn, meta, id, Some(p))?;
    }
    if let Some(d) = due {
        task::set_due(conn, meta, id, Some(d))?;
    }
    Ok(())
}

/// `task.edit`: replace any item's body, or append to it, by `item::edit_content`'s rule — within
/// [`MAX_CONTENT_BYTES`] for a task, and for any item under `roots`.
///
/// A replace with `expected` — the content the client's draft started from — writes only while the
/// body is still exactly that, so a note appended after the draft opened (by an agent's `jkb task edit
/// --append`, say) is never erased by a Save; refused with [`ErrorCode::Stale`] instead. The check is
/// here, in the one transaction, not left to every client to re-read first.
///
/// Answers whether the item is bound to a file, so a client can say its file is written by the host's
/// sync.
///
/// # Errors
/// A result over
/// [`MAX_CONTENT_BYTES`]; [`ErrorCode::Stale`] for a replace whose `expected` base no longer holds;
/// `expected` with `append` ([`ErrorCode::Invalid`]); [`ErrorCode::NotFound`];
/// [`ErrorCode::Forbidden`] under `roots`; or a failed write.
pub fn edit(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    text: &str,
    append: bool,
    expected: Option<&str>,
    roots: Option<&FileRoots>,
) -> Result<bool, ApiError> {
    if append && expected.is_some() {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            "`expected` guards a replace; an append loses nothing and takes none",
        ));
    }
    let id = writable(conn, reference, roots)?;
    // A task's body is bounded everywhere. Any other item — an ingested document can be megabytes —
    // is bounded only for a client of `jkb serve`, whose request the host did not choose; on the host
    // an edit was never capped.
    let is_task = item::get(conn, id)?.is_some_and(|m| m.kind == "task");
    let cap = (is_task || roots.is_some()).then_some(MAX_CONTENT_BYTES);
    item::edit_content(
        conn,
        meta,
        id,
        &if append {
            item::ContentEdit::Append(text)
        } else {
            item::ContentEdit::Replace { text, expected }
        },
        cap,
    )?;
    Ok(binding::get(conn, id)?.is_some_and(|b| b.uri.starts_with("file://")))
}

/// `task.tag`: add, set or remove `facet=value`.
///
/// # Errors
/// A tag not of the form `facet=value`, an `onto` facet being set, a `branch` value git would read as
/// an option, [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`] under `roots`, or a failed write.
pub fn tag(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    facet_value: &str,
    mode: TagMode,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    let invalid = |why: &str| ApiError::with_code(ErrorCode::Invalid, why);
    let (facet, value) = facet_value
        .split_once('=')
        .ok_or_else(|| invalid("tag must be `facet=value`, e.g. `size=small`"))?;
    // `rm` is not refused: removing an inert `onto=` — which a synced `tasks.md` line can still carry —
    // is always safe, and refusing it left no command able to.
    if facet == "onto" && mode != TagMode::Rm {
        return Err(invalid(
            "`onto` records where a *branch* lands, not where a task is, so it is no longer a tag. \
             Use `jkb task work <uid> --onto <branch>`, or `jkb task start <uid> --branch <b> \
             --onto <branch>`.",
        ));
    }
    let id = writable(conn, reference, roots)?;
    if facet == location::FACET_BRANCH && mode != TagMode::Rm {
        let how = if mode == TagMode::Add {
            BranchWrite::Add
        } else {
            BranchWrite::Set
        };
        location::record_branch(conn, meta, id, value, how)?;
        return Ok(());
    }
    match mode {
        // `add` is additive, honest to its name: an open-ended facet legitimately holds several.
        TagMode::Add => tag::apply(conn, meta, id, facet, value)?,
        // `set` replaces the facet's other values — for the facets with one true answer (D36.6).
        TagMode::Set => location::set_facet(conn, meta, id, facet, value)?,
        TagMode::Rm => tag::remove(conn, meta, id, facet, value)?,
    }
    Ok(())
}

/// `task.depend`: `reference` now depends on `dep` (cycle-guarded).
///
/// # Errors
/// [`ErrorCode::NotFound`], a cycle, [`ErrorCode::Forbidden`] under `roots`, or a failed write.
pub fn depend(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    dep: &str,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    let id = writable(conn, reference, roots)?;
    task::add_dependency(conn, meta, id, &task::canonical_uid(dep))?;
    Ok(())
}

/// `task.undepend`: remove `reference`'s `depends_on` edge to `dep`.
///
/// # Errors
/// [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`] under `roots`, or a failed write.
pub fn undepend(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    dep: &str,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    let id = writable(conn, reference, roots)?;
    let dep_id = task::resolve_ref(conn, dep)?.ok_or_else(|| no_item(dep))?;
    edge::unlink(conn, meta, id, dep_id, EdgeType::DependsOn)?;
    Ok(())
}

/// `task.place`: place a task under `ns` as a reference mirror, or as its primary home.
///
/// # Errors
/// A malformed namespace, [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`] under `roots` or — for a
/// caller held to the task `scope` — a namespace that task is not placed in, or a failed write.
pub fn place(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    namespace: &str,
    home: bool,
    roots: Option<&FileRoots>,
    scope: Option<ItemId>,
) -> Result<(), ApiError> {
    let id = writable(conn, reference, roots)?;
    // Held here, on the scope the caller has once admitted — which for an attested subagent's first
    // write is the task that write just bound it to, a scope `authorize` does not yet see.
    if let Some(scope) = scope {
        crate::rbac::check_destination(conn, scope, namespace)?;
    }
    let ns_id = ns::ensure(conn, meta, namespace)?;
    if home {
        task::set_primary_home(conn, meta, id, ns_id, 0)?;
    } else {
        placement::place(conn, meta, id, ns_id, PlacementRole::Reference, 0)?;
    }
    Ok(())
}

/// What a `task.move` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    /// Whether it moved: `false` when the task was already under that parent, and nothing was written.
    pub moved: bool,
    /// The parent it left, by uid; absent when it had none, or did not move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The parent it is under now, by uid.
    pub under: String,
}

/// `task.move`: move the existing task `reference` under the parent `under` — a task or an
/// execution plan's step — through [`task::move_under`]: one transaction, its old `parent_of` edge
/// and containment replaced, its placements and binding untouched.
///
/// # Errors
/// [`ErrorCode::NotFound`] for either reference; [`ErrorCode::Forbidden`] under `roots`, or — for a
/// caller held to the task `scope` — a new parent outside that task; a refusal from
/// [`task::move_under`] (not a task, either bound to a file, a plan or span parent, a cycle, a step
/// at its open-task cap with no reason in `over`); or a failed write.
pub fn move_under(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    under: &str,
    over: &task::OverCap,
    roots: Option<&FileRoots>,
    scope: Option<ItemId>,
) -> Result<Moved, ApiError> {
    let id = writable(conn, reference, roots)?;
    // A repo's triage step is created on demand; a caller held to a task is refused just below, and
    // the refusal rolls the transaction back, so it builds no tree.
    let parent =
        jkb_core::plan::resolve_parent_ref(conn, meta, under)?.ok_or_else(|| no_item(under))?;
    // The op's target is the moved task; the parent is written too — it gains a subtask, which
    // holds it off the frontier and its land gate — so a scoped caller is held to it as
    // `task.add --under` is. Here, on the scope the caller has once admitted, as `task.place`.
    if let Some(scope) = scope {
        if !jkb_core::roles::in_scope(conn, scope, parent)? {
            return Err(forbidden(format!(
                "a caller held to one task moves tasks only under that task or its subtasks, not \
                 under `{under}`"
            )));
        }
    }
    let uid_of = |id: ItemId| -> Result<String, ApiError> {
        Ok(item::get(conn, id)?.map_or_else(|| id.to_string(), |m| m.uid))
    };
    let (moved, from) = match task::move_under(conn, meta, id, parent, over)? {
        task::Moved::Unchanged => (false, None),
        task::Moved::Moved { from } => (true, from.map(uid_of).transpose()?),
    };
    Ok(Moved {
        moved,
        from,
        under: uid_of(parent)?,
    })
}

/// The most tasks one `task.move_many` moves.
pub const MAX_MOVE_MANY: usize = 500;

/// What `task.move_many` was asked.
#[derive(Debug, Clone, Copy)]
pub struct MoveMany<'a> {
    /// The tasks, as uids or bare slugs.
    pub uids: &'a [String],
    /// The new parent.
    pub under: &'a str,
    /// What a full step does ([`task::OverCap`]).
    pub over: &'a task::OverCap,
    /// Report, and write nothing.
    pub dry_run: bool,
}

/// One task's move in a `task.move_many`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedOne {
    /// The task's uid, as asked.
    pub uid: String,
    /// What its move did.
    #[serde(flatten)]
    pub moved: Moved,
}

/// What a `task.move_many` did, or with `dry_run` would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedMany {
    /// Nothing was written: this is what the moves would do.
    pub dry_run: bool,
    /// Each task's move, in the order asked.
    pub moves: Vec<MovedOne>,
}

/// Why `task.move_many` wrote nothing.
#[derive(Debug)]
pub enum MoveManyFailure {
    /// Refused: the first refusal, naming the task.
    Refused(ApiError),
    /// A dry run: every move ran and succeeded, and the transaction is failed with this report so
    /// they are rolled back — the dry run is the real run, so the two cannot disagree.
    DryRun(MovedMany),
}

impl From<ApiError> for MoveManyFailure {
    fn from(e: ApiError) -> Self {
        Self::Refused(e)
    }
}

impl From<jkb_core::Error> for MoveManyFailure {
    fn from(e: jkb_core::Error) -> Self {
        Self::Refused(e.into())
    }
}

/// `task.move_many`: every [`move_under`] in one transaction, in order, so `jkb undo` reverts the
/// whole batch, and all or nothing: the first refusal fails the batch, naming the task. With
/// `dry_run` the moves run and the transaction is then failed with
/// [`MoveManyFailure::DryRun`], which the dispatch answers with.
///
/// A caller held to the task `scope` is held to it for **every** task, not only the first, which
/// is all the op's admission sees; [`move_under`] holds it for the parent.
///
/// # Errors
/// No tasks or more than [`MAX_MOVE_MANY`]; any refusal [`move_under`] makes, its message prefixed
/// with the task's uid; or [`MoveManyFailure::DryRun`] for a dry run that would succeed.
pub fn move_many(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    ask: &MoveMany<'_>,
    roots: Option<&FileRoots>,
    scope: Option<ItemId>,
) -> Result<MovedMany, MoveManyFailure> {
    if ask.uids.is_empty() || ask.uids.len() > MAX_MOVE_MANY {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            format!(
                "a move of 1 to {MAX_MOVE_MANY} tasks ({} given)",
                ask.uids.len()
            ),
        )
        .into());
    }
    let mut moves = Vec::with_capacity(ask.uids.len());
    for uid in ask.uids {
        let named = |e: ApiError| ApiError {
            message: format!("{uid}: {}", e.message),
            ..e
        };
        if let Some(scope) = scope {
            let target = task::resolve_ref(conn, uid)?.ok_or_else(|| named(no_item(uid)))?;
            if !jkb_core::roles::in_scope(conn, scope, target)? {
                return Err(named(forbidden(
                    "a caller held to one task moves only that task or its subtasks".to_owned(),
                ))
                .into());
            }
        }
        let outcome =
            move_under(conn, meta, uid, ask.under, ask.over, roots, scope).map_err(named)?;
        moves.push(MovedOne {
            uid: uid.clone(),
            moved: outcome,
        });
    }
    let report = MovedMany {
        dry_run: ask.dry_run,
        moves,
    };
    if ask.dry_run {
        return Err(MoveManyFailure::DryRun(report));
    }
    Ok(report)
}

/// A plan step a task's text matches, as `task.suggest_step` answers it
/// ([`jkb_core::plan::suggest::StepMatch`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SuggestedStep {
    /// The step's uid.
    pub uid: String,
    /// Its text.
    pub text: String,
    /// Its plan's uid.
    pub plan: String,
    /// Its plan's title.
    pub plan_title: String,
    /// Its design's uid.
    pub design: String,
    /// Its design's title.
    pub design_title: String,
    /// How many open tasks are filed directly under it.
    pub open: usize,
    /// Its score: only the order means anything.
    pub score: f64,
    /// The shared terms that scored, largest first.
    pub matched: Vec<String>,
}

impl From<jkb_core::plan::suggest::StepMatch> for SuggestedStep {
    fn from(m: jkb_core::plan::suggest::StepMatch) -> Self {
        Self {
            uid: m.uid,
            text: m.text,
            plan: m.plan.uid,
            plan_title: item_title(&m.plan.text),
            design: m.design.uid,
            design_title: item_title(&m.design.text),
            open: m.open,
            score: m.score,
            matched: m.matched,
        }
    }
}

/// The first line of a plan's or design's stored text: its title.
fn item_title(text: &str) -> String {
    item::first_nonblank(text).trim().to_owned()
}

/// `task.suggest_step`: the steps `text` (and `body`) best match
/// ([`jkb_core::plan::suggest::suggest_steps`]), or — with `uid` — those the existing task best
/// matches, its own step left out. At most `limit` (default
/// [`jkb_core::plan::suggest::DEFAULT_LIMIT`], capped at
/// [`jkb_core::plan::suggest::MAX_LIMIT`]), of `repo`'s designs or every repo's.
///
/// Answers the ranked steps and, apart, the best full ones the text matches
/// ([`jkb_core::plan::suggest::Suggestions::full`]): what names the remedy "add a sprint to this
/// milestone" when the area the task belongs to is full.
///
/// # Errors
/// Text or body over [`MAX_CONTENT_BYTES`], both `text` and `uid` or neither, an unknown `uid`, or a
/// failed read.
pub fn suggest_step(
    conn: &Connection,
    text: &str,
    body: Option<&str>,
    uid: Option<&str>,
    repo: Option<&str>,
    limit: Option<usize>,
) -> Result<(Vec<SuggestedStep>, Vec<SuggestedStep>), ApiError> {
    use jkb_core::plan::suggest;
    let invalid = |why: &str| ApiError::with_code(ErrorCode::Invalid, why);
    check_len("a task line", text, MAX_CONTENT_BYTES)?;
    if let Some(body) = body {
        check_len("a task body", body, MAX_CONTENT_BYTES)?;
    }
    let limit = limit.unwrap_or(suggest::DEFAULT_LIMIT);
    let found = if let Some(uid) = uid {
        if !text.trim().is_empty() || body.is_some() {
            return Err(invalid("score either a task (`uid`) or text, not both"));
        }
        let id = task::resolve_ref(conn, uid)?.ok_or_else(|| no_item(uid))?;
        suggest::suggest_for_task(conn, repo, id, limit)?
    } else {
        if text.trim().is_empty() && body.is_none_or(|b| b.trim().is_empty()) {
            return Err(invalid(
                "some text to match steps against, or a task (`uid`)",
            ));
        }
        let whole = match body {
            Some(body) => format!("{text}\n{body}"),
            None => text.to_owned(),
        };
        suggest::suggest_steps(conn, repo, &whole, limit)?
    };
    let each = |v: Vec<suggest::StepMatch>| v.into_iter().map(SuggestedStep::from).collect();
    Ok((each(found.steps), each(found.full)))
}

/// `task.unplace`: remove a task's reference placement under `ns`; how many were removed (a missing
/// namespace or mirror removes none).
///
/// # Errors
/// [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`] under `roots`, or a failed write.
pub fn unplace(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    namespace: &str,
    roots: Option<&FileRoots>,
) -> Result<usize, ApiError> {
    let id = writable(conn, reference, roots)?;
    Ok(match ns::get(conn, namespace)? {
        Some(ns_id) => placement::unplace(conn, meta, id, ns_id)?,
        None => 0,
    })
}

/// `task.bind`: bind a task to `managed:` storage — what `jkb task bind --managed` asks, to detach a
/// task from a file it is still bound to.
///
/// `sync`, a file to bind the task to, is refused on every backend, naming the retirement: a task
/// bound to a file was the retired `tasks` serializer's line in its `tasks.md`, and tasks are now
/// managed in jkb only. It is kept on the wire for a client one build older.
///
/// # Errors
/// [`ErrorCode::Invalid`] for any `sync`; [`ErrorCode::Forbidden`] for rebinding a task bound outside
/// `roots`; [`ErrorCode::NotFound`]; or a failed write.
pub fn bind(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    sync: Option<&str>,
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    if sync.is_some() {
        return Err(sync_retired("task.bind's sync"));
    }
    let id = writable(conn, reference, roots)?;
    binding::set(conn, meta, id, task::MANAGED_BINDING, None, None)?;
    Ok(())
}

/// `task.claim`'s answer: whether the claim was taken, and the lifecycle's reason when it was not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claimed {
    /// The task is now claimed by the owner.
    pub acquired: bool,
    /// Why not.
    pub refusal: Option<String>,
}

/// `task.claim`: claim a task for `owner` through the lifecycle's `start` — the same transition
/// `task work` and `task start` take, so the history records it and `needs_review` is answered alike.
/// A refusal (a live or unestablished holder, a finished task) is an answer, not an error.
///
/// The machine is told nothing about the current holder's liveness, so a claimed task is refused
/// unless `owner` already holds it: proving an owner gone takes probing its process, which only its
/// own host can do (`jkb task reclaim`, there).
///
/// # Errors
/// [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`] under `roots`, or a failed write.
pub fn claim(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    owner: &str,
    roots: Option<&FileRoots>,
) -> Result<Claimed, ApiError> {
    check_new_owner(owner)?;
    let id = writable(conn, reference, roots)?;
    if let Some(why) = respelled_claim(conn, id, owner)? {
        return Ok(Claimed {
            acquired: false,
            refusal: Some(why),
        });
    }
    let facts = lifecycle::TaskFacts {
        actor: Some(jkb_types::AgentId::parse(owner)),
        ..task::observe(&jkb_core::Conn::of(conn, meta), id)?
    };
    let outcome = transition::perform(
        conn,
        meta,
        id,
        &facts,
        lifecycle::TaskEvent::Start,
        &transition::Labels::default(),
    )?;
    let refusal = outcome.refusal();
    Ok(Claimed {
        acquired: refusal.is_none(),
        refusal,
    })
}

/// `task.release`: drop `owner`'s claim — a compare-and-swap on the owner, so one agent cannot drop
/// another's, and outside the lifecycle: giving up a claim is not a lifecycle move.
///
/// # Errors
/// [`ErrorCode::NotFound`], [`ErrorCode::Forbidden`] under `roots`, or a failed write.
pub fn release(
    conn: &Connection,
    meta: &jkb_core::WriteMeta,
    reference: &str,
    owner: &str,
    roots: Option<&FileRoots>,
) -> Result<bool, ApiError> {
    check_owner(owner)?;
    let id = writable(conn, reference, roots)?;
    Ok(claim::release(conn, meta, id, owner)?)
}

/// One entry of a task's history, as `task.why` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// When.
    pub at: String,
    /// The transaction it was applied in.
    pub txn: String,
    /// The event.
    pub event: String,
    /// The status it moved from, when recorded.
    pub from: Option<String>,
    /// The status it moved to.
    pub to: String,
    /// Who acted.
    pub agent: Option<String>,
    /// The branch the work is on.
    pub branch: Option<String>,
    /// The branch it lands on.
    pub onto: Option<String>,
    /// The pull request that proved a landing.
    pub pr: Option<i64>,
    /// Whether `pr` is an earlier repository's: recorded at or before a forge move
    /// ([`jkb_core::repo_forge::retires`]), so it is shown marked and never linked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub old_repository: bool,
    /// The commit the entry names (`ref_commit`): a landing's head, or the reviewed commit a
    /// `jkb task reconcile` confirmation rested on. Absent from an older daemon's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The facts the guard fired on, as JSON text.
    pub evidence: Option<String>,
}

/// `task.why`: a task's transition history, oldest first, as much of it as fits `budget`.
///
/// # Errors
/// [`ErrorCode::NotFound`], or a failed read.
pub fn why(
    conn: &Connection,
    reference: &str,
    budget: &mut crate::kb::Budget,
) -> Result<Vec<HistoryEntry>, ApiError> {
    let id = task::resolve_ref(conn, reference)?.ok_or_else(|| no_item(reference))?;
    let epoch = jkb_core::repo_forge::pr_epoch(conn, id)?;
    Ok(transition::history(conn, id)?
        .into_iter()
        .map(|r| HistoryEntry {
            old_repository: r.labels.pr_number.is_some()
                && jkb_core::repo_forge::retires(epoch, r.id),
            at: r.at,
            txn: r.txn_id,
            event: r.event,
            from: r.from_status,
            to: r.to_status,
            agent: r.agent_id.as_ref().map(ToString::to_string),
            branch: r.labels.branch,
            onto: r.labels.onto,
            pr: r.labels.pr_number,
            commit: r.labels.ref_commit,
            evidence: r.evidence,
        })
        .take_while(|entry| budget.take(entry))
        .collect())
}

pub use jkb_core::board::{
    Board, BoardFilter, Card, Claimed as BoardClaimed, Facets, Lane, LaneFacet, PlanFacet,
    PlanFilter, PlanOutline, QueuePlace, SettledCounts, StepFacet, StepRef, StrategyFacet,
};

/// A `task.board` request's fields as a [`BoardFilter`].
///
/// # Errors
/// [`ErrorCode::Invalid`] for both a plan and `no_plan`, or a limit of 0.
#[allow(clippy::too_many_arguments)] // the op's fields, one by one
#[allow(clippy::fn_params_excessive_bools)] // the op's two flags
pub fn board_filter(
    repo: Option<String>,
    plan: Option<String>,
    no_plan: bool,
    step: Option<String>,
    strategy: Option<String>,
    claimed: Option<BoardClaimed>,
    settled: bool,
    limit: Option<usize>,
) -> Result<BoardFilter, ApiError> {
    let plan = match (plan, no_plan) {
        (Some(_), true) => {
            return Err(ApiError::with_code(
                ErrorCode::Invalid,
                "name a plan or ask for the tasks under no plan, not both",
            ))
        }
        (Some(p), false) => PlanFilter::Plan(p),
        (None, true) => PlanFilter::NoPlan,
        (None, false) => PlanFilter::Any,
    };
    if limit == Some(0) {
        return Err(ApiError::with_code(
            ErrorCode::Invalid,
            "a limit of at least 1",
        ));
    }
    Ok(BoardFilter {
        repo,
        plan,
        step,
        strategy,
        claimed: claimed.unwrap_or_default(),
        settled,
        limit,
        ..BoardFilter::default()
    })
}

/// `task.board`: the work board under `filter`, each card's moves previewed for `roles`
/// ([`jkb_core::board::board`]).
///
/// # Errors
/// A failed read.
pub fn board(
    conn: &jkb_core::Conn<'_>,
    roles: &[jkb_core::roles::Role],
    filter: &BoardFilter,
) -> Result<Board, ApiError> {
    Ok(jkb_core::board::board(conn, roles, filter)?)
}

/// The most unplanned tasks `task.unplanned` lists per repo; each repo's `count` is its full count.
pub const MAX_UNPLANNED: usize = crate::health::MAX_UNPLANNED;

/// One unplanned task, as `task.unplanned` lists it: in the Tasks pane's own shape, so the app's
/// `TaskPane` takes it as is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnplannedTask {
    /// The task (depth 0).
    pub task: crate::designs::plans::PlanTask,
    /// Its primary placement's namespace.
    pub namespace: Option<String>,
}

/// One repo's unplanned tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnplannedRepo {
    /// The repo (`mount::repo_of_namespace` of the task's namespace); `None` for tasks in no repo.
    pub repo: Option<String>,
    /// How many unplanned tasks it has in all.
    pub count: usize,
    /// The first of them, most urgent first, at most the asked limit (and [`MAX_UNPLANNED`]).
    pub tasks: Vec<UnplannedTask>,
}

/// `task.unplanned`'s answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnplannedList {
    /// How many unplanned tasks the listed repos hold in all.
    pub count: usize,
    /// Each repo with any, by name, the tasks in no repo last.
    pub repos: Vec<UnplannedRepo>,
    /// One split per task the request named in `of`, in its order; empty when it named none. An
    /// asker that named a task and finds no split for it here has not been answered — a daemon
    /// that predates `of` refuses the field rather than ignoring it, but the asker still reads a
    /// missing split as *unknown*, never as *nothing unplanned*.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub of: Vec<OwnUnplanned>,
}

/// One task's unplanned work split from the rest: what `jkb task land` refuses on (`own`) and what
/// it only warns about (`others`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnUnplanned {
    /// The task, as the request named it.
    pub task: String,
    /// Its **own** unplanned work, most urgent first, every one of them: the task itself, a task in
    /// its subtree, or a finding `found_in` either ([`jkb_core::plan::own_work`]), in any
    /// repo — work the task's owner can move.
    pub own: Vec<String>,
    /// How many other unplanned tasks the asked scope (`repo`, or everything) holds.
    pub others: usize,
    /// The first of those, most urgent first, at most the asked limit (and [`MAX_UNPLANNED`]).
    pub others_first: Vec<String>,
}

/// `task.unplanned`: the open tasks no plan step reaches ([`jkb_core::plan::unplanned`], the
/// set `jkb doctor` and `is:unplanned` count), grouped by repo — of `repo` only, when named — with
/// the first `limit` (at most [`MAX_UNPLANNED`]) of each listed. The Design sidebar's read: what
/// escaped the write-side refusal is shown rather than lost.
///
/// For each task in `of`, the same set is also split into that task's own unplanned work and the
/// rest of the scope ([`OwnUnplanned`]) — computed **here**, from the one read, so the land gate
/// and the In Flight row ask one question rather than assembling the split themselves. The
/// grouped listing is unchanged by `of`.
///
/// # Errors
/// A failed read.
pub fn unplanned(
    conn: &Connection,
    repo: Option<&str>,
    limit: Option<usize>,
    of: &[String],
) -> Result<UnplannedList, ApiError> {
    let cap = limit.unwrap_or(MAX_UNPLANNED).min(MAX_UNPLANNED);
    let mut groups: std::collections::BTreeMap<(bool, Option<String>), UnplannedRepo> =
        std::collections::BTreeMap::new();
    let mut listed: std::collections::HashMap<String, ItemId> = std::collections::HashMap::new();
    let all = jkb_core::plan::unplanned(conn)?;
    let mut splits = Vec::with_capacity(of.len());
    for uid in of {
        // A task that does not exist gets no split, rather than failing the read for every other
        // task asked about in it: the asker reads a missing split as unknown, which refuses.
        let Some(id) = jkb_core::task::resolve_ref(conn, uid)? else {
            continue;
        };
        let own_ids = jkb_core::plan::own_work(conn, id)?;
        let mut split = OwnUnplanned {
            task: uid.clone(),
            own: Vec::new(),
            others: 0,
            others_first: Vec::new(),
        };
        for t in &all {
            if own_ids.contains(&t.id) {
                split.own.push(t.uid.clone());
            } else if repo.is_none_or(|r| t.repo.as_deref() == Some(r)) {
                split.others += 1;
                if split.others_first.len() < cap {
                    split.others_first.push(t.uid.clone());
                }
            }
        }
        splits.push(split);
    }
    for t in all {
        if repo.is_some_and(|r| t.repo.as_deref() != Some(r)) {
            continue;
        }
        let group = groups
            .entry((t.repo.is_none(), t.repo.clone()))
            .or_insert_with(|| UnplannedRepo {
                repo: t.repo.clone(),
                count: 0,
                tasks: Vec::new(),
            });
        group.count += 1;
        if group.tasks.len() < cap {
            listed.insert(t.uid.clone(), t.id);
            group.tasks.push(UnplannedTask {
                task: crate::designs::plans::PlanTask {
                    claimed_by: claim::holder(conn, t.id)?,
                    strategy: jkb_core::workflow::store::current(conn, t.id)?.source,
                    uid: t.uid,
                    title: t.title,
                    status: t.status,
                    priority: t.priority,
                    depth: 0,
                    found_in: Vec::new(),
                },
                namespace: t.namespace,
            });
        }
    }
    let ids: Vec<ItemId> = listed.values().copied().collect();
    let mut found_in = jkb_core::plan::found_in_of(conn, &ids)?;
    let mut out = UnplannedList {
        of: splits,
        ..UnplannedList::default()
    };
    for mut group in groups.into_values() {
        out.count += group.count;
        for t in &mut group.tasks {
            if let Some(id) = listed.get(&t.task.uid) {
                t.task.found_in = found_in.remove(id).unwrap_or_default();
            }
        }
        out.repos.push(group);
    }
    Ok(out)
}

#[cfg(test)]
mod board_wire {
    use jkb_core::timeline::{Hold, StrategyFacts, ToggleFacts};
    use jkb_core::workflow::{MoveOption, Phase, WorkflowEvent};

    use super::{
        Board, Card, Facets, LaneFacet, PlanFacet, PlanOutline, QueuePlace, SettledCounts,
        StepFacet, StepRef, StrategyFacet,
    };
    use crate::Response;

    /// Rewrite the fixture instead of comparing with it.
    const WRITE_FIXTURE: &str = "JKB_WRITE_BOARD_FIXTURE";

    fn hold(uid: &str, phase: Option<&str>) -> Hold {
        Hold {
            uid: uid.into(),
            title: format!("Title of {uid}"),
            status: Some("open".into()),
            phase: phase.map(Into::into),
            claimed: true,
            claimed_at_ms: Some(1_765_000_000_000),
            bound_agents: Vec::new(),
            strategy: phase.map(|_| StrategyFacts {
                name: "design-reviewed".into(),
                pinned: false,
                describe: "The operator approves each design and lands each task.".into(),
                graph: "design-gate".into(),
                phases: vec!["design".into(), "design_review".into(), "implement".into()],
                toggles: vec![ToggleFacts {
                    name: "approves_design".into(),
                    label: "approves designs".into(),
                    roles: vec!["operator".into()],
                    phases: Vec::new(),
                }],
                repeated_rounds: 2,
                repeated_scope: "file".into(),
                self_approval: "refuse".into(),
                from: "default".into(),
                from_session: None,
            }),
            unreadable: phase.is_none().then(|| "an unknown field `x`".into()),
            branch: None,
            onto: None,
            lead: None,
            pr: None,
            waits_on: vec![jkb_core::plan::TaskRef {
                uid: "task:dep".into(),
                title: "The dependency".into(),
            }],
            review_rounds: 0,
            operator_only: if phase == Some("design_review") {
                vec!["flagged".into()]
            } else {
                Vec::new()
            },
            grant: None,
            group: format!("task:{uid}"),
            group_agents: Vec::new(),
            touched_ms: None,
            blocks: Vec::new(),
            waits_since_ms: None,
            phase_since_ms: None,
            lag: None,
            earlier: false,
            work: None,
        }
    }

    /// The fixture's facets: one plan, its step, and the three kinds of lane.
    fn facets() -> Facets {
        Facets {
            plans: vec![PlanFacet {
                uid: "plan:p-1".into(),
                title: "The plan".into(),
                count: 1,
            }],
            no_plan: 0,
            steps: vec![StepFacet {
                uid: "step:s-1".into(),
                text: "The step".into(),
                plan: "plan:p-1".into(),
                count: 1,
            }],
            strategies: vec![StrategyFacet {
                name: "design-reviewed".into(),
                count: 1,
            }],
            claimed: 1,
            unclaimed: 0,
            lanes: vec![
                LaneFacet {
                    lane: jkb_core::board::Lane::Step {
                        plan: "plan:p-1".into(),
                        step: "step:s-1".into(),
                    },
                    count: 1,
                },
                LaneFacet {
                    lane: jkb_core::board::Lane::OpenWork,
                    count: 0,
                },
                LaneFacet {
                    lane: jkb_core::board::Lane::NoPlan,
                    count: 1,
                },
            ],
        }
    }

    /// The fixture's plan outline: a step with no card is in it too.
    fn outlines() -> Vec<PlanOutline> {
        vec![PlanOutline {
            uid: "plan:p-1".into(),
            title: "The plan".into(),
            design: "design:d-1".into(),
            steps: vec![
                StepRef {
                    uid: "step:s-0".into(),
                    text: "An empty step".into(),
                    number: 1,
                    finished: false,
                },
                StepRef {
                    uid: "step:s-1".into(),
                    text: "The step".into(),
                    number: 2,
                    finished: false,
                },
            ],
            sessions: vec![jkb_core::work_state::Worker {
                session: "11111111-aaaa-4bbb-8ccc-000000000001".into(),
                session_name: "fleet coordinator".into(),
                agent_id: None,
                role: None,
                agent_type: None,
                since_ms: Some(1_765_000_000_000),
                in_tool_call: false,
            }],
        }]
    }

    fn board() -> Board {
        Board {
            repo: Some("jkb".into()),
            columns: vec!["design".into(), "design_review".into()],
            cards: vec![Card {
                hold: hold("task:a-1", Some("design_review")),
                column: "design_review".into(),
                priority: Some(1),
                claimed_by: Some("claude-session:x".into()),
                repo: Some("jkb".into()),
                design: Some(jkb_core::plan::TaskRef {
                    uid: "design:d-1".into(),
                    title: "The design".into(),
                }),
                plan: Some(jkb_core::plan::TaskRef {
                    uid: "plan:p-1".into(),
                    title: "The plan".into(),
                }),
                step: Some(StepRef {
                    uid: "step:s-1".into(),
                    text: "The step".into(),
                    number: 2,
                    finished: false,
                }),
                next_role: "operator".into(),
                moves: vec![
                    MoveOption {
                        event: WorkflowEvent::ApproveDesign,
                        to: Phase::Implement,
                        needs_reason: false,
                        allowed: true,
                        refusal: None,
                    },
                    MoveOption {
                        event: WorkflowEvent::Cancel,
                        to: Phase::Cancelled,
                        needs_reason: false,
                        allowed: false,
                        refusal: Some("not yours (allowed: operator, coordinator)".into()),
                    },
                ],
                queue: Some(QueuePlace {
                    repo_position: 0,
                    global_position: 3,
                }),
                lane: jkb_core::board::Lane::Step {
                    plan: "plan:p-1".into(),
                    step: "step:s-1".into(),
                },
                work: Some(jkb_core::work_state::WorkState::Active {
                    who: vec![jkb_core::work_state::Worker {
                        session: "11111111-aaaa-4bbb-8ccc-000000000001".into(),
                        session_name: "fleet coordinator".into(),
                        agent_id: Some("agent-1".into()),
                        role: Some("designer".into()),
                        agent_type: Some("jkb-designer".into()),
                        since_ms: Some(1_765_000_000_000),
                        in_tool_call: false,
                    }],
                }),
            }],
            unreadable: vec![Card {
                hold: hold("task:b-2", None),
                column: "unreadable".into(),
                priority: None,
                claimed_by: None,
                repo: None,
                design: None,
                plan: None,
                step: None,
                next_role: String::new(),
                moves: Vec::new(),
                queue: None,
                lane: jkb_core::board::Lane::NoPlan,
                work: Some(jkb_core::work_state::WorkState::Waiting),
            }],
            settled_counts: SettledCounts {
                landed: 4,
                cancelled: 1,
            },
            total: 2,
            truncated: 0,
            facets: facets(),
            queue_unreadable: Some("queue queue:jkb has unreadable metadata".into()),
            plans: outlines(),
            offset: 0,
            finished_plans: 1,
        }
    }

    /// A task at `design_review`, as `workflow.show` serves it to the operator: its governing design
    /// read from a body with an earlier Design section.
    fn workflow() -> crate::rbac::WorkflowView {
        let body = "Design: first\n\nDesign (revised; split):\n\nSummary: read it once.\n\n\
                    Operator decisions:\n- flagged: a new screen";
        crate::rbac::WorkflowView {
            uid: "task:a-1".into(),
            phase: "design_review".into(),
            source: "default:design-reviewed".into(),
            spec: serde_json::json!({}),
            via: None,
            grant_skipped: None,
            next_role: "operator".into(),
            next_step: "approve or reject the design of task:a-1".into(),
            may_fire: vec!["approve_design".into(), "reject_design".into()],
            caller_acts_next: true,
            matrix: String::new(),
            history: Vec::new(),
            operator_only: vec![crate::rbac::OperatorKind {
                kind: "flagged".into(),
                describe: "it is flagged for the operator".into(),
            }],
            design: jkb_core::workflow::approvals::governing(body),
        }
    }

    /// The `task.board`, `workflow.fire` and `workflow.show` answers, held to `ui/core/test/fixtures/board-wire.json`
    /// — what `@jkb/core`'s decoders are tested against (`board.test.mjs`), so neither side renames
    /// a field alone.
    #[test]
    fn the_answers_are_the_wire_the_app_decodes() {
        let answers = serde_json::json!({
            "board": Response::Board { board: Box::new(board()) },
            "moved": Response::WorkflowMoved { outcome: crate::rbac::WorkflowMove {
                moved: false,
                phase: "implement".into(),
                event: None,
                refusal: Some(crate::rbac::stale_from(Phase::Design, Phase::Implement)),
                revoked: 0,
            } },
            "workflow": Response::Workflow { workflow: Box::new(workflow()) },
        });
        let file = crate::manifest_dir().join("../../ui/core/test/fixtures/board-wire.json");
        if std::env::var_os(WRITE_FIXTURE).is_some() {
            let text = serde_json::to_string_pretty(&answers).unwrap() + "\n";
            std::fs::write(&file, text).unwrap();
            return;
        }
        let held: serde_json::Value = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        assert!(
            held == answers,
            "{} is not what the board ops answer; rewrite it with\n  \
             {WRITE_FIXTURE}=1 ./scripts/test.sh -p jkb-api board_wire",
            file.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::FileRoots;

    #[test]
    fn a_file_binding_is_admitted_only_under_a_root_by_its_path_s_components() {
        let roots = FileRoots::new(vec![PathBuf::from("/Users/u/repos")]);
        assert!(roots.admits("managed:"), "no file, nothing to refuse");
        assert!(roots.admits("file:///Users/u/repos/jkb/tasks.md#t1"));
        assert!(!roots.admits("file:///Users/u/Documents/tasks.md#t1"));
        assert!(
            !roots.admits("file:///Users/u/repos-other/tasks.md"),
            "a prefix of the root's name is not under it"
        );
        assert!(
            !roots.admits("file:///Users/u/repos/../.ssh/tasks.md"),
            "`..` is judged outside, not resolved"
        );
        assert!(!roots.admits("file://relative/tasks.md"));
        assert!(
            !roots.admits("file:///Users/u/repos#old/proj/tasks.md#slug"),
            "a `#` in the path is not a fragment boundary"
        );
        assert!(roots.admits("file:///Users/u/repos/proj/tasks.md#slug"));
        assert!(
            roots.admits("file:///Users/u/repos/a#b/tasks.md#slug"),
            "a `#` in a directory under the root is still under it"
        );
        assert!(
            !FileRoots::new(vec![PathBuf::from("relative")]).admits("file:///relative/x"),
            "a relative root admits nothing"
        );
    }

    /// A task in repo `r`'s inbox, under `parent` when given (else the inbox step), optionally made
    /// loose — its container removed, as a build before the create guard could leave it.
    fn task(
        db: &jkb_core::Db,
        uid: &str,
        repo: &str,
        parent: Option<&str>,
        loose: bool,
    ) -> jkb_types::ItemId {
        use jkb_core::task::{self, NewTask, Under};
        let (uid, repo, parent) = (uid.to_owned(), repo.to_owned(), parent.map(str::to_owned));
        db.write_txn("t", move |c, m| {
            let under = match parent {
                Some(p) => Under::Parent(jkb_core::item::id_for_uid(c, &p)?.expect("parent")),
                None => Under::inbox_of(repo.clone()),
            };
            let mut spec = NewTask::new(uid, "t", under);
            spec.home = format!("tasks/repos/{repo}/inbox");
            let id = task::create(c, m, &spec)?;
            if loose {
                if let Some(p) = jkb_core::containment::parent(c, id)? {
                    jkb_core::edge::unlink(c, m, p, id, jkb_types::EdgeType::ParentOf)?;
                    jkb_core::containment::uncontain(c, m, id)?;
                }
            }
            Ok(id)
        })
        .unwrap()
    }

    fn found_in(db: &jkb_core::Db, finding: jkb_types::ItemId, task: jkb_types::ItemId) {
        db.write_txn("t", move |c, m| {
            jkb_core::edge::link(c, m, finding, task, jkb_types::EdgeType::FoundIn, None)
                .map(|_| ())
        })
        .unwrap();
    }

    /// `of` splits the unplanned set into each named task's own work — itself, its subtree, a
    /// finding `found_in` it or its subtask, in any repo — and the rest of the asked repo, which
    /// another repo's loose task and a planned finding are not part of.
    #[test]
    fn of_splits_a_task_s_own_unplanned_work_from_the_rest_of_its_repo() {
        let db = jkb_core::Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/r")?;
            jkb_core::ns::ensure(c, m, "repos/s").map(|_| ())
        })
        .unwrap();
        let land = task(&db, "task:land", "r", None, false);
        let sub = task(&db, "task:sub", "r", Some("task:land"), false);
        // A finding about the subtask, filed in another repo and under no step: still its own.
        let finding = task(&db, "task:finding", "s", None, true);
        found_in(&db, finding, sub);
        // A finding of the landing task that IS planned is not unplanned at all.
        let planned = task(&db, "task:planned-finding", "r", None, false);
        found_in(&db, planned, land);
        // A loose task with a subtask: both are its own, and both are unplanned.
        let land2 = task(&db, "task:land2", "r", None, false);
        let _sub2 = task(&db, "task:sub2", "r", Some("task:land2"), false);
        db.write_txn("t", move |c, m| {
            let p = jkb_core::containment::parent(c, land2)?.expect("parent");
            jkb_core::edge::unlink(c, m, p, land2, jkb_types::EdgeType::ParentOf)?;
            jkb_core::containment::uncontain(c, m, land2).map(|_| ())
        })
        .unwrap();
        // The rest: one loose task in `r`, one in `s`.
        let _other = task(&db, "task:other", "r", None, true);
        let _elsewhere = task(&db, "task:elsewhere", "s", None, true);

        let of = vec!["task:land".to_owned(), "task:land2".to_owned()];
        let list = db
            .read_with(move |c| super::unplanned(c, Some("r"), Some(5), &of))
            .unwrap();
        assert_eq!(list.of.len(), 2);
        let split = &list.of[0];
        assert_eq!(split.task, "task:land");
        assert_eq!(split.own, ["task:finding"]);
        let mut rest = split.others_first.clone();
        rest.sort();
        assert_eq!(rest, ["task:land2", "task:other", "task:sub2"]);
        assert_eq!(split.others, 3);
        let split = &list.of[1];
        let mut own = split.own.clone();
        own.sort();
        assert_eq!(own, ["task:land2", "task:sub2"]);
        assert_eq!(split.others_first, ["task:other"]);
        assert_eq!(split.others, 1);
        // The grouped listing is unchanged by `of`.
        assert_eq!(list.count, 3, "{list:?}");

        // Without `of`, no split is reported; a task that does not exist gets none.
        let list = db
            .read_with(move |c| super::unplanned(c, Some("r"), None, &[]))
            .unwrap();
        assert!(list.of.is_empty());
        let missing = vec!["task:nope".to_owned(), "task:land2".to_owned()];
        let list = db
            .read_with(move |c| super::unplanned(c, None, None, &missing))
            .unwrap();
        assert_eq!(list.of.len(), 1, "{list:?}");
        assert_eq!(list.of[0].task, "task:land2");
    }
}
