//! Parallel task sessions: the layout, naming, landing lock and gate a hand-driven task
//! session needs (design D36).
//!
//! A session is a git worktree holding one task's work on one branch, so N terminals can
//! drive N tasks without sharing a checkout. Everything a session needs to be found again
//! lives in git (the worktree and its branch) and the KB (the task's `branch=` tag and claim,
//! and that branch's own record) — there is no session state file to drift.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use jkb_core::{ns, Db};
use jkb_fsm::Fact;
use serde_json::{json, Value};

use crate::gitrepo;

/// Repo-local directory holding every session artifact. Git-ignored.
const JKB_DIR: &str = ".jkb";
/// Where jkb's own session worktrees live: `<repo>/.jkb/work/<session>`.
const WORK_DIR: &str = "work";
/// Where Claude Code puts the worktrees it makes for its agents: `<repo>/.claude/worktrees/<name>`.
const CC_WORKTREES: [&str; 2] = [".claude", "worktrees"];
/// **Every directory a session worktree may live in**, as path components under the repo root —
/// the one statement of that rule, read by [`session_roots`] and [`session_root_of`], and through
/// them by every reader of the worktree list (`discover`, `untracked`, the archive's records, the
/// git audit, the layout check in `gitrepo`).
///
/// Two roots, because two things make session checkouts. `jkb task work` run by the host or a
/// person makes one under `.jkb/work`. Inside the agent sandbox `.git/worktrees` is read-only except
/// for the session's own Claude Code worktree, so `git worktree add` cannot run there and jkb
/// ADOPTS that worktree instead (by [`OwnWorktree::refusal`]'s one rule): its directory is Claude Code's
/// (`agent-<id>`), and the session's identity is the `task/<name>` branch jkb recorded adopting it
/// for ([`mark_adopted`]) and checked out in it.
const SESSION_ROOTS: [[&str; 2]; 2] = [[JKB_DIR, WORK_DIR], CC_WORKTREES];
/// **Every directory git must ignore for sessions to leave the main checkout clean**, as path
/// components under the repo root — the one list [`ensure_excluded`] writes to the repository's
/// `info/exclude`. Beside [`SESSION_ROOTS`] because it covers them: `.jkb` whole (its `work`
/// sessions, and the `base`, `graft` and `archive` checkouts beside them), and Claude Code's
/// worktree root, which a repository's own `.gitignore` need not name — an unignored worktree
/// there makes the main checkout read dirty, which refuses a landing whose target is checked out
/// in it.
///
/// The tree pin reads the same list ([`excluded_root_patterns`]): it never reads `info/exclude`,
/// which the container can write, so it carries these roots as rules built into the binary instead.
pub(crate) const EXCLUDED_ROOTS: [&[&str]; 2] = [&[JKB_DIR], &CC_WORKTREES];

/// Every [`EXCLUDED_ROOTS`] directory as a gitignore pattern: anchored at the top (the leading `/`)
/// and matching a directory only (the trailing `/`), as `/.jkb/`. The one form
/// both [`ensure_excluded`] writes to `info/exclude` and the tree pin applies as its built-in rules.
pub(crate) fn excluded_root_patterns() -> Vec<String> {
    EXCLUDED_ROOTS
        .iter()
        .map(|parts| format!("/{}/", parts.join("/")))
        .collect()
}
/// The branch prefix Claude Code gives the worktrees it makes for its agents. It removes the
/// worktree of an agent that changed nothing when the agent stops, and leaves the branch behind.
pub const AGENT_BRANCH_PREFIX: &str = "worktree-agent-";
/// A checkout of the land target, made only when it is checked out nowhere else.
const BASE_DIR: &str = "base";
/// Where a landing rebases and gates its graft: a worktree that is never on a branch.
const GRAFT_DIR: &str = "graft";
/// The branch prefix for a session's own branch: `task/<session>`.
pub const BRANCH_PREFIX: &str = "task/";
/// Longest session name minted from a task uid — long enough to stay readable in
/// `git branch` and a directory listing, short enough not to bury the path.
const MAX_NAME: usize = 40;

/// `<repo>/.jkb`.
#[must_use]
pub fn jkb_dir(repo_root: &Path) -> PathBuf {
    repo_root.join(JKB_DIR)
}

/// `<repo>/.jkb/work/<session>` — where a session's checkout lives.
#[must_use]
pub fn worktree_path(repo_root: &Path, name: &str) -> PathBuf {
    jkb_dir(repo_root).join(WORK_DIR).join(name)
}

/// Every directory a session worktree may live in ([`SESSION_ROOTS`]): `<repo>/.jkb/work` and
/// `<repo>/.claude/worktrees`.
#[must_use]
pub fn session_roots(repo_root: &Path) -> Vec<PathBuf> {
    SESSION_ROOTS
        .iter()
        .map(|parts| parts.iter().fold(repo_root.to_path_buf(), |p, c| p.join(c)))
        .collect()
}

/// Whether `path` is a session worktree's path: strictly under one of the [`session_roots`] of
/// `repo_root`, compared as given (no symlinks resolved).
#[must_use]
pub fn is_session_path(repo_root: &Path, path: &Path) -> bool {
    session_roots(repo_root)
        .iter()
        .any(|r| path.starts_with(r) && path != r)
}

/// The repository a session worktree belongs to and that worktree's own root, read from the path
/// alone: `<main>/<root>/<name>/…` for any of [`SESSION_ROOTS`] gives `(<main>, <main>/<root>/<name>)`.
/// `None` for a path under no session root, or for a session root itself.
#[must_use]
pub fn session_root_of(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let parts: Vec<_> = dir.components().collect();
    let (at, root) = parts.windows(2).enumerate().find_map(|(i, w)| {
        SESSION_ROOTS
            .iter()
            .find(|r| w[0].as_os_str() == r[0] && w[1].as_os_str() == r[1])
            .map(|r| (i, r))
    })?;
    let name = parts.get(at + 2)?;
    let main: PathBuf = parts[..at].iter().collect();
    let root = main.join(root[0]).join(root[1]).join(name);
    Some((main, root))
}

/// The Claude Code worktree the caller stands in, as jkb found it: a linked worktree directly under
/// `<repo>/.claude/worktrees/`. Whether jkb may take it over is [`OwnWorktree::refusal`], and only
/// that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnWorktree {
    /// The worktree's top directory.
    pub path: PathBuf,
    /// The branch checked out there, or `None` when detached.
    pub branch: Option<String>,
    /// Whether it has uncommitted or untracked changes — three-valued: `Unknown` is not clean.
    pub dirty: Fact,
    /// A rebase is in progress in it: what a landing interrupted mid-graft leaves.
    pub rebasing: bool,
}

impl OwnWorktree {
    /// **THE ONE RULE** for taking over the caller's Claude Code worktree — adopting it as a session
    /// (`jkb task work`) or grafting in it (`jkb task land`), both of which move its HEAD. `None`
    /// when jkb may; otherwise why not, as a sentence with its remedy.
    ///
    /// Only a tree that is **established clean** and **detached or on Claude Code's own
    /// [`AGENT_BRANCH_PREFIX`] branch** — what Claude Code made and nobody has used yet — and never
    /// one on `onto`, the branch a landing advances. Any other branch is somebody's work (a person's
    /// feature branch, a swarm worker's `swarm-task/*`, the coordinator's integration branch), and
    /// moving it off that branch, or carrying its edits onto a task branch, is the harm this rule
    /// exists to prevent. Callers fall back to `.jkb/work` / `.jkb/graft` when this refuses; where
    /// those cannot be made (the sandbox) they report this sentence.
    ///
    /// **No exceptions** — not even for a landing of the session this worktree holds. Landing in
    /// place was built and withdrawn: the gate would run in, and a failure would strand, the tree
    /// the worker is working in. Inside the sandbox that landing is refused up front instead
    /// (`land_preflight`), naming the merge queue or the host.
    #[must_use]
    pub fn refusal(&self, onto: Option<&str>) -> Option<String> {
        let path = self.path.display();
        if let Some(b) = &self.branch {
            if onto == Some(b.as_str()) {
                return Some(format!(
                    "{path} has {b} checked out, the branch this landing advances, so it is not \
                     detached to graft in"
                ));
            }
            if !b.starts_with(AGENT_BRANCH_PREFIX) {
                return Some(format!(
                    "{path} is on {b}, which is not Claude Code's own `{AGENT_BRANCH_PREFIX}*` \
                     branch, so jkb does not move it off that branch"
                ));
            }
        }
        if self.dirty.is_no() && !self.rebasing {
            return None;
        }
        let debris = if self.rebasing {
            format!(
                " A rebase is in progress there — what an interrupted landing leaves; `git -C \
                 {path} rebase --abort` clears it."
            )
        } else if self.branch.is_none() && self.dirty.is_yes() {
            format!(
                " If they are what an interrupted or failed landing's gate left (`git -C {path} \
                 status` shows them), `git -C {path} reset --hard && git -C {path} clean -fd` \
                 discards them."
            )
        } else {
            String::new()
        };
        Some(if self.dirty.is_unknown() {
            format!(
                "git could not read {path}, so it cannot be established clean — `git -C {path} \
                 status` will say why.{debris}"
            )
        } else {
            format!(
                "{path} has uncommitted or untracked changes, which taking it over would carry \
                 off or discard.{debris}"
            )
        })
    }
}

/// The Claude Code worktree `cwd` is inside ([`OwnWorktree`]), or `None` when it is in none: the
/// main checkout, a `.jkb/work` session, or no repository at all are never taken over.
///
/// # Errors
/// Returns an error if `git` cannot be executed.
pub fn own_worktree(repo_root: &Path, cwd: &Path) -> Result<Option<OwnWorktree>> {
    let Some(top) = gitrepo::root(cwd)? else {
        return Ok(None);
    };
    let cc_root = CC_WORKTREES
        .iter()
        .fold(repo_root.to_path_buf(), |p, c| p.join(c));
    if same_path(&top, repo_root) || canonical(&top).parent() != Some(canonical(&cc_root).as_path())
    {
        return Ok(None);
    }
    Ok(Some(OwnWorktree {
        branch: gitrepo::current_branch(&top)?,
        dirty: gitrepo::is_dirty(&top, repo_root)?,
        rebasing: gitrepo::rebase_in_progress(&top)?,
        path: top,
    }))
}

/// Where `jkb task land` onto `onto` rebases and gates its graft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraftPlace {
    /// The caller's own Claude Code worktree: [`OwnWorktree::refusal`] allowed it. The landing then
    /// never makes or switches `.jkb/base` either (`staging::land_target_in`).
    Own(PathBuf),
    /// `.jkb/graft`, jkb's own; `refused` says why the caller's Claude Code worktree was not used,
    /// when it stands in one — reported if `.jkb/graft` cannot be made (inside the sandbox).
    Jkb {
        /// The graft worktree.
        dir: PathBuf,
        /// Why the caller's own worktree was passed over.
        refused: Option<String>,
    },
}

impl GraftPlace {
    /// The graft checkout.
    #[must_use]
    pub fn dir(&self) -> &Path {
        match self {
            Self::Own(d) | Self::Jkb { dir: d, .. } => d,
        }
    }

    /// Whether the graft runs in the caller's own worktree.
    #[must_use]
    pub fn is_own(&self) -> bool {
        matches!(self, Self::Own(_))
    }
}

/// Where a landing onto `onto`, run from `cwd`, grafts ([`GraftPlace`]): the caller's own Claude
/// Code worktree when [`OwnWorktree::refusal`] allows — inside the sandbox `.jkb/graft` cannot be
/// made, because `git worktree add` writes the read-only `.git/worktrees` — else `.jkb/graft`.
///
/// # Errors
/// Returns an error if `git` cannot be executed.
pub fn graft_place(repo_root: &Path, cwd: &Path, onto: &str) -> Result<GraftPlace> {
    let own = own_worktree(repo_root, cwd)?;
    Ok(graft_place_for(repo_root, own.as_ref(), onto))
}

/// [`graft_place`] for an [`OwnWorktree`] already read — what a listing of many land targets asks
/// once per row without asking git again.
#[must_use]
pub fn graft_place_for(repo_root: &Path, own: Option<&OwnWorktree>, onto: &str) -> GraftPlace {
    match own.map(|o| (o, o.refusal(Some(onto)))) {
        Some((o, None)) => GraftPlace::Own(o.path.clone()),
        other => GraftPlace::Jkb {
            dir: graft_worktree(repo_root),
            refused: other.and_then(|(_, why)| why),
        },
    }
}

/// The marker jkb writes in an adopted Claude Code worktree's own git directory
/// (`<repo>/.git/worktrees/<name>/jkb-session`), naming the session branch it adopted the worktree
/// for. In the git directory, not the tree, so it never shows as an untracked change; and it goes
/// with the registration when Claude Code removes the worktree.
const ADOPTED_MARKER: &str = "jkb-session";

/// The git directory of the linked worktree at `worktree` (`<common>/worktrees/<name>`), as git
/// itself resolves it — so a repository whose `.git` is a gitfile (`--separate-git-dir`, a
/// submodule) is answered where its git directory really is, not at `<repo_root>/.git`.
///
/// A worktree whose directory is gone cannot be asked; its git directory is found by name under the
/// repository's common directory, which is where git keeps the registration. A checkout whose
/// answer is the common directory itself is not a linked worktree (its `.git` file is gone and git
/// walked up to the main checkout) and gets that same by-name answer, never the main one.
fn admin_dir(repo_root: &Path, worktree: &Path) -> Option<PathBuf> {
    if let Ok(Some((git_dir, common))) = gitrepo::git_dirs(worktree) {
        if git_dir != common {
            return Some(git_dir);
        }
    }
    let (_, common) = gitrepo::git_dirs(repo_root).ok().flatten()?;
    Some(common.join("worktrees").join(worktree.file_name()?))
}

/// Whether this process may create a file in `dir` — asked of the kernel, by creating and removing
/// an empty probe file, not inferred from mode bits: the sandbox's read-only binds keep the bits a
/// writable directory has. `No` only for a refusal (`EROFS`, `EACCES`, `EPERM`); any other failure,
/// a directory that is not there included, is `Unknown`.
#[must_use]
pub fn may_write_in(dir: &Path) -> Fact {
    let probe = dir.join(format!(".jkb-write-probe-{}", std::process::id()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            Fact::Yes
        }
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            Fact::No
        }
        Err(_) => Fact::Unknown,
    }
}

/// Whether `git worktree add` is refused here because the repository's worktree registry
/// (`<common>/worktrees`) cannot be written — the agent sandbox's read-only bind. Only a proven
/// refusal is `true`: it is what licenses blaming a failed `.jkb/work` or `.jkb/graft` on the
/// sandbox and pointing at the worktree that was passed over.
#[must_use]
pub fn worktree_registry_refused(repo_root: &Path) -> bool {
    gitrepo::git_dirs(repo_root)
        .ok()
        .flatten()
        .is_some_and(|(_, common)| may_write_in(&common.join("worktrees")).is_no())
}

/// Record that jkb adopted the Claude Code worktree at `worktree` as the session on `branch` —
/// what makes discovery count it ([`discover`]).
///
/// # Errors
/// Returns an error if the marker cannot be written.
pub fn mark_adopted(repo_root: &Path, worktree: &Path, branch: &str) -> Result<()> {
    let dir = admin_dir(repo_root, worktree)
        .with_context(|| format!("{} names no git directory", worktree.display()))?;
    let marker = dir.join(ADOPTED_MARKER);
    fs::write(&marker, format!("{branch}\n"))
        .with_context(|| format!("recording the adoption in {}", marker.display()))
}

/// Drop the adoption record [`mark_adopted`] wrote — when the switch it preceded failed.
pub fn unmark_adopted(repo_root: &Path, worktree: &Path) {
    if let Some(dir) = admin_dir(repo_root, worktree) {
        let _ = fs::remove_file(dir.join(ADOPTED_MARKER));
    }
}

/// Whether jkb recorded adopting the Claude Code worktree at `worktree` for `branch`.
fn adopted_for(repo_root: &Path, worktree: &Path, branch: &str) -> bool {
    admin_dir(repo_root, worktree)
        .and_then(|d| fs::read_to_string(d.join(ADOPTED_MARKER)).ok())
        .is_some_and(|t| t.trim() == branch)
}

/// A local `worktree-agent-*` branch Claude Code left behind, merged into trunk and checked out
/// nowhere ([`spent_agent_branches`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpentAgentBranch {
    /// The branch's short name.
    pub name: String,
    /// The commit it pointed at when it was judged spent — what a deletion compares against.
    pub tip: String,
}

/// Every local [`AGENT_BRANCH_PREFIX`] branch whose commits are all in `trunk` and that no worktree
/// has checked out: what Claude Code leaves when it removes an unchanged agent's worktree. A branch
/// carrying a commit `trunk` lacks is not listed, whatever its name — it may be the only copy.
///
/// # Errors
/// Returns an error if `git` cannot be executed, cannot list the branches or the worktrees, or
/// cannot count a branch against `trunk`: a listing git did not answer is never read as "none
/// checked out".
pub fn spent_agent_branches(repo_root: &Path, trunk: &str) -> Result<Vec<SpentAgentBranch>> {
    let branches = gitrepo::branches_with_prefix(repo_root, AGENT_BRANCH_PREFIX)?;
    let checked_out: Vec<String> = gitrepo::worktrees(repo_root)?
        .with_context(|| {
            format!(
                "git could not list the worktrees of {}, so no agent branch can be established \
                 as checked out nowhere",
                repo_root.display()
            )
        })?
        .into_iter()
        .filter_map(|w| w.branch)
        .collect();
    let mut out = Vec::new();
    for (name, tip) in branches {
        if checked_out.contains(&name) {
            continue;
        }
        if gitrepo::ahead_count(repo_root, trunk, &tip)?.is_nothing() {
            out.push(SpentAgentBranch { name, tip });
        }
    }
    Ok(out)
}

/// `<repo>/.jkb/base` — the land target's checkout, when it has none of its own.
#[must_use]
pub fn base_worktree(repo_root: &Path) -> PathBuf {
    jkb_dir(repo_root).join(BASE_DIR)
}

/// `<repo>/.jkb/graft` — where `jkb task land` rebases a session branch onto its target and runs
/// the gate. Always detached, so it holds no branch and no reader of the worktree list mistakes it
/// for a session (`.jkb/work`) or a land target (matched by branch, or `.jkb/base` by path); every
/// landing resets it first, so whatever an interrupted one left there is never in the way.
#[must_use]
pub fn graft_worktree(repo_root: &Path) -> PathBuf {
    jkb_dir(repo_root).join(GRAFT_DIR)
}

/// The branch a session works on.
#[must_use]
pub fn branch_for(name: &str) -> String {
    format!("{BRANCH_PREFIX}{name}")
}

/// The session name encoded in a session branch, if this is one.
#[must_use]
pub fn name_from_branch(branch: &str) -> Option<&str> {
    branch.strip_prefix(BRANCH_PREFIX)
}

/// Mint a session name from a task uid: readable, path-safe, and stable for the same task.
///
/// The trailing hash a managed uid carries (`…-18c7815f3e2bad28`) is dropped — it makes
/// every directory and branch name unreadable and buys nothing here, because `taken`
/// disambiguates the rare collision. `taken` reports whether a candidate name is already
/// used by a *different* session.
pub fn mint_name(uid: &str, taken: impl Fn(&str) -> bool) -> String {
    // `task:<slug>` for a managed task, `file://<path>#<local_id>` for a file-backed one.
    let tail = uid
        .rsplit_once('#')
        .map_or_else(|| uid.rsplit(':').next().unwrap_or(uid), |(_, frag)| frag);
    let mut slug: String = tail
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    // Drop the uid's disambiguating hash suffix (12+ hex chars), not a real word.
    if let Some((head, last)) = slug.rsplit_once('-') {
        if last.len() >= 12 && last.chars().all(|c| c.is_ascii_hexdigit()) && !head.is_empty() {
            slug = head.to_owned();
        }
    }
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    let base = slug
        .trim_matches('-')
        .chars()
        .take(MAX_NAME)
        .collect::<String>();
    let base = base.trim_matches('-');
    let base = if base.is_empty() { "task" } else { base };

    if !taken(base) {
        return base.to_owned();
    }
    (2..1000)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| format!("{base}-{}", std::process::id()))
}

/// A live session: a worktree, the branch checked out in it, and the task it is for.
#[derive(Debug, Clone)]
pub struct Session {
    /// The session name (also the worktree's directory name).
    pub name: String,
    /// The session's checkout.
    pub worktree: PathBuf,
    /// The branch checked out there (`task/<name>`).
    pub branch: String,
}

/// Make git ignore every [`EXCLUDED_ROOTS`] directory (`/.jkb/`, `/.claude/worktrees/`) in this
/// repo, locally.
///
/// Session worktrees live inside the repo, so without this the very first session makes the
/// working tree dirty — and `land` refuses a dirty target, because it fast-forwards it.
/// The exclusion goes in `.git/info/exclude` rather than `.gitignore`: it is local, needs no
/// commit, and jkb has no business editing a tracked file in someone else's repo.
///
/// This **appends** and never rewrites. Read the file to decide which entries are already
/// there, by all means — but a read that failed must not become an empty `current` that a
/// whole-file write then makes true, destroying ignore rules jkb did not author. Appending
/// makes the worst case a duplicate line, which git ignores.
///
/// # Errors
/// Returns an error if the entries cannot be appended.
pub fn ensure_excluded(repo_root: &Path) -> Result<()> {
    // Where git keeps it: the repository's common directory, which is `<repo>/.git` except in a
    // repository whose `.git` is a gitfile (`--separate-git-dir`) — there `<repo>/.git/info` is no
    // directory at all, and the exclusion was silently never written.
    let Some((_, common)) = gitrepo::git_dirs(repo_root)? else {
        return Ok(());
    };
    let info = common.join("info");
    let exclude = info.join("exclude");
    if !info.exists() {
        return Ok(());
    }
    // Bytes, not `read_to_string`: an exclude file in some other encoding is still a file
    // whose contents matter, and it must not be a reason to fail or to overwrite.
    let current = fs::read(&exclude).unwrap_or_default();
    let text = String::from_utf8_lossy(&current);
    // A MARKED block, and its marker names this writer. `scripts/lib.sh`'s
    // `reconcile_exclude` sweeps blocks in the same file, and sweeps only those bearing a
    // marker in its own `exclude_known_markers` — so this marker must never be added to that
    // list, or a `setup.sh` run would retract the rule that keeps every session worktree out
    // of `git status`. `scripts/tests/git-hooks.test.sh` case6i pins that from the other side.
    let missing: Vec<String> = excluded_root_patterns()
        .into_iter()
        .filter(|entry| !text.lines().any(|l| l.trim() == entry))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let sep = if current.is_empty() || current.ends_with(b"\n") {
        ""
    } else {
        "\n"
    };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude)
        .with_context(|| format!("opening {}", exclude.display()))?;
    write!(
        file,
        "{sep}# jkb task sessions (git worktrees)\n{}\n",
        missing.join("\n")
    )
    .with_context(|| format!("appending to {}", exclude.display()))?;
    Ok(())
}

/// Resolve symlinks for comparison, falling back to the path as given when it does not
/// exist yet. Git reports canonical paths (`/private/var/…` on macOS, where `/tmp` and
/// `/var` are symlinks), so comparing them to a path we composed ourselves needs this or
/// every session looks like it belongs to a different repo.
#[must_use]
pub fn same_path(a: &Path, b: &Path) -> bool {
    canonical(a) == canonical(b)
}

/// Whether `inner` is `outer` or lives beneath it, comparing canonical paths.
///
/// Canonical because a session worktree under `/var/...` is reached as `/private/var/...` on
/// macOS, so a raw `starts_with` answers "no" for a directory you are standing in.
#[must_use]
pub fn is_within(inner: &Path, outer: &Path) -> bool {
    canonical(inner).starts_with(canonical(outer))
}

fn canonical(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Every session worktree of the repo at `repo_root`, discovered from git rather than from a
/// state file — a worktree removed by hand simply stops being a session. Sessions live under any of
/// the [`session_roots`]; a Claude Code worktree is one only while jkb's adoption record
/// ([`mark_adopted`]) names the `task/*` branch it holds.
///
/// # Errors
/// Returns an error if `git` cannot be executed.
pub fn discover(repo_root: &Path) -> Result<Vec<Session>> {
    let roots: Vec<PathBuf> = session_roots(repo_root)
        .iter()
        .map(|r| canonical(r))
        .collect();
    let cc_root = canonical(
        &CC_WORKTREES
            .iter()
            .fold(repo_root.to_path_buf(), |p, c| p.join(c)),
    );
    let mut out = Vec::new();
    // A DELIBERATE collapse, and the one place it is dangerous enough to name: when git cannot
    // answer, this reports NO sessions, so `jkb task abandon` finds nothing to dispose and
    // `jkb task work` may mint a second session at a path that already holds one. The honest
    // alternative — erroring — would take every read command down with a repo git is unhappy
    // about, including the ones that would tell you why. Reported rather than fixed.
    for wt in gitrepo::worktrees(repo_root)?.unwrap_or_default() {
        let Some(branch) = wt.branch.clone() else {
            continue;
        };
        let Some(name) = name_from_branch(&branch) else {
            continue;
        };
        // Only worktrees under a session root are sessions; a `task/*` branch someone checked
        // out elsewhere is their business. That includes a Claude Code worktree jkb never
        // adopted: an agent that ran `git switch task/<x>` in its own worktree is still that
        // agent's, and counting it would have `land` or `abandon` archive it under the agent.
        // Only the adoption record (`mark_adopted`) makes one a session.
        let here = canonical(&wt.path);
        if !roots.iter().any(|r| here.starts_with(r) && here != *r) {
            continue;
        }
        if here.starts_with(&cc_root) && !adopted_for(repo_root, &wt.path, &branch) {
            continue;
        }
        // AN ADOPTED CHECKOUT PROVEN GONE IS NO SESSION. Claude Code unregisters the worktrees it
        // removes, so a registration under its root whose directory is gone is what a disposal
        // left: archived by another session inside the sandbox, which cannot drop that worktree's
        // read-only `.git/worktrees` entry (`archive::dispose` names the host command), or removed
        // by hand. Counted, it was listed as live for ever. A `.jkb/work` registration is still
        // counted, because `task work`, `abandon` and `land` each drop its registration when they
        // meet it; for this root `task work` asks [`vanished_holder`] instead. Proven gone only:
        // a directory this process cannot stat is still a session.
        if here.starts_with(&cc_root)
            && crate::presence::present_under(&wt.path, repo_root)
                .fact()
                .is_no()
        {
            continue;
        }
        out.push(Session {
            name: name.to_owned(),
            worktree: wt.path,
            branch,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// The session checkout git still registers on `branch` although its directory is proven gone —
/// the registration [`discover`] does not count as a session (an adopted Claude Code worktree
/// another session archived), which still holds `branch`: git refuses to check a branch out
/// anywhere else while a registration has it, even one whose directory is gone (measured on git
/// 2.51.1). `task work` drops it, or names the host command, before opening the session again.
///
/// # Errors
/// Returns an error if `git` cannot be executed.
pub fn vanished_holder(repo_root: &Path, branch: &str) -> Result<Option<PathBuf>> {
    Ok(vanished(repo_root)?
        .into_iter()
        .find(|s| s.branch == branch)
        .map(|s| s.worktree))
}

/// Every registration [`vanished_holder`] would find, read with ONE `git worktree list`, as the
/// [`Session`] each was: what `abandon` and `land` dispose of when [`discover`] finds no session on
/// a task's work branch, and what the In Flight row reports about the same task.
///
/// Its checkout is proven gone, so the disposal each runs is its already-gone arm, which drops the
/// registration through `archive::unregister` — or, where that cannot be done from here, names the
/// host-side command. Without it the registration went unmentioned and kept holding the branch:
/// `abandon --delete-branch` then reported the branch "checked out", and on the host, where it
/// could have been dropped, it never was.
///
/// Consulted for a task's work by the one resolver, `repo::resolve_work`, never by `land` or
/// `abandon` on their own (`task work` asks [`vanished_holder`] for the branch it is opening):
/// asked at those two call sites only, it left the In Flight row calling the task "being built
/// elsewhere… not through `jkb task land`" while `jkb task land` found and landed it.
///
/// # Errors
/// Returns an error if `git` cannot be executed.
pub fn vanished(repo_root: &Path) -> Result<Vec<Session>> {
    Ok(vanished_in(
        repo_root,
        &gitrepo::worktrees(repo_root)?.unwrap_or_default(),
    ))
}

/// [`vanished`] over a worktree listing the caller has already read — the In Flight listing reads
/// it once for every row.
pub fn vanished_in(repo_root: &Path, worktrees: &[gitrepo::Worktree]) -> Vec<Session> {
    let roots: Vec<PathBuf> = session_roots(repo_root)
        .iter()
        .map(|r| canonical(r))
        .collect();
    worktrees
        .iter()
        .filter_map(|wt| {
            let branch = wt.branch.clone()?;
            let here = canonical(&wt.path);
            (roots.iter().any(|r| here.starts_with(r) && here != *r)
                && crate::presence::present_under(&wt.path, repo_root)
                    .fact()
                    .is_no())
            .then(|| Session {
                name: wt
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                worktree: wt.path.clone(),
                branch,
            })
        })
        .collect()
}

/// A directory under a session root ([`session_roots`]) that git does not list as a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Untracked {
    /// The directory.
    pub path: PathBuf,
    /// Provably a stub: empty, or holding nothing but an empty `.claude` — what a removal leaves
    /// when git's half succeeded and the filesystem's half stopped at the protected policy
    /// directory. Anything else may be a worktree whose registration was lost while it still holds
    /// the only copy of real work.
    pub stub: bool,
}

/// What [`untracked`] found: the untracked directories, and the session roots it could not read —
/// reported rather than dropped, and never allowed to hide what the other root holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UntrackedReport {
    /// Directories git does not list as a worktree.
    pub found: Vec<Untracked>,
    /// Session roots that exist but could not be listed, so nothing about them is established.
    pub unreadable: Vec<PathBuf>,
}

/// Every directory under a session root ([`session_roots`]) that `git worktree list` does not name.
///
/// `None` when that cannot be established at all, and the caller reports nothing: an absent
/// registration is evidence that the directory is untracked only where git answered, and only where
/// the repo itself is visible from here (D49 — the host and the dev container see one `.jkb` at
/// different paths). Asked once, above everything that reads an absence. A root that cannot be
/// read is that root's question unanswered, not the other's: it is named in
/// [`UntrackedReport::unreadable`] and the rest is still answered.
///
/// A registration whose path this process cannot see — a session opened on the other side of the
/// container bind, registered under that side's path — is matched by directory name, so the live
/// checkout it names is not reported as untracked from here.
#[must_use]
pub fn untracked(repo_root: &Path) -> Option<UntrackedReport> {
    if !matches!(repo_root.try_exists(), Ok(true)) {
        return None;
    }
    let mut report = UntrackedReport::default();
    let mut dirs: Vec<fs::DirEntry> = Vec::new();
    for root in session_roots(repo_root) {
        let listed: std::io::Result<Vec<fs::DirEntry>> =
            fs::read_dir(&root).and_then(Iterator::collect);
        match listed {
            Ok(entries) => dirs.extend(entries),
            // No session was ever opened under this root: nothing is untracked there.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => report.unreadable.push(root),
        }
    }
    if dirs.is_empty() {
        return Some(report);
    }
    let listed = gitrepo::worktrees(repo_root).ok().flatten()?;
    let (seen, unseen): (Vec<_>, Vec<_>) = listed
        .into_iter()
        .map(|wt| wt.path)
        .partition(|p| matches!(p.try_exists(), Ok(true)));
    let seen: Vec<PathBuf> = seen.iter().map(|p| canonical(p)).collect();
    for entry in dirs {
        // A real directory only: a file or a link here is not a checkout of anything.
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        let here = canonical(&path);
        let registered = seen.contains(&here)
            || unseen
                .iter()
                .any(|p| p.file_name() == Some(entry.file_name().as_os_str()));
        if !registered {
            report.found.push(Untracked {
                stub: is_stub(&path),
                path,
            });
        }
    }
    report.found.sort_by(|a, b| a.path.cmp(&b.path));
    Some(report)
}

/// The name of the one entry a stub may hold.
const POLICY_DIR: &str = ".claude";

/// Whether `dir` is empty, or holds exactly one entry — an empty, real (not linked) `.claude`.
fn is_stub(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut seen = 0;
    for entry in entries {
        let Ok(entry) = entry else { return false };
        seen += 1;
        let empty_policy_dir = entry.file_name() == POLICY_DIR
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && fs::read_dir(entry.path()).is_ok_and(|mut d| d.next().is_none());
        if seen > 1 || !empty_policy_dir {
            return false;
        }
    }
    true
}

/// Remove the stub at `dir`: its empty `.claude`, then itself.
///
/// Both removals are of an EMPTY directory, so neither can take anything with it: if work appeared
/// in the stub since it was judged one, the removal answers "not empty" and the directory stays.
/// A refusal is returned for the caller to report, never escalated — the session's own stub answers
/// `EPERM` on its `.claude` (D49), and a sweep that failed on that would fail for ever in exactly
/// the session that noticed the problem.
///
/// # Errors
/// The removal that failed; whatever it did not reach is left as it was.
pub fn remove_stub(dir: &Path) -> std::io::Result<()> {
    // Link-free removal walks from `/`, so it is given the resolved path.
    let dir = dir.canonicalize()?;
    let policy = dir.join(POLICY_DIR);
    match fs::symlink_metadata(&policy) {
        Ok(_) => jkb_core::nofollow::remove_empty_dir(&policy)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    jkb_core::nofollow::remove_empty_dir(&dir)
}

// ---------------------------------------------------------------------------
// The gate (design D36.5)
// ---------------------------------------------------------------------------

/// Commands probed, in order, when a repo has no stored gate. The first whose file exists is
/// used *and stored*, so the guess is made once and is inspectable afterwards.
const GATE_CANDIDATES: &[(&str, &str)] = &[
    ("scripts/check.sh", "./scripts/check.sh"),
    ("scripts/test.sh", "./scripts/test.sh"),
    ("Makefile", "make test"),
];

// The gate command remembered for a repo is read through the `repo.gate` op
// (`crate::session_cli::Kb::gate`), the one reader in both modes; storing one stays here, a host
// command (decision A).

/// Remember `cmd` as `repo_key`'s gate (or forget it when `cmd` is [`None`]).
///
/// The write **merges** into the namespace's existing metadata rather than replacing it: a
/// repo namespace may already carry a type or file-sync bookkeeping, and clobbering that to
/// store a build command would be a silent data loss.
///
/// # Errors
/// Returns an error if the database write fails.
pub fn set_gate(db: &Db, repo_key: &str, cmd: Option<&str>) -> Result<()> {
    let repo_key = repo_key.to_owned();
    let cmd = cmd.map(str::to_owned);
    db.write_txn("cli", move |conn, meta| {
        // The repository's own namespace (design D32: `repos/<repo>`), resolved in any ASCII case,
        // so a gate stored from the `JKB` spelling of the `jkb` checkout is `jkb`'s and creates no
        // `repos/JKB` beside it.
        let id = jkb_core::protected::ensure_repo_namespace(conn, meta, &repo_key)?;
        let mut metadata = ns::get_metadata(conn, id)?.unwrap_or_else(|| json!({}));
        if !metadata.is_object() {
            metadata = json!({});
        }
        if let Some(obj) = metadata.as_object_mut() {
            match &cmd {
                Some(c) => {
                    obj.insert("gate".to_owned(), Value::String(c.clone()));
                }
                None => {
                    obj.remove("gate");
                }
            }
        }
        ns::set_metadata(conn, meta, id, &metadata)
    })?;
    Ok(())
}

/// The first [`GATE_CANDIDATES`] entry whose marker file exists in `repo_root`.
#[must_use]
pub fn autodetect_gate(repo_root: &Path) -> Option<String> {
    GATE_CANDIDATES
        .iter()
        .find(|(marker, _)| repo_root.join(marker).exists())
        .map(|(_, cmd)| (*cmd).to_owned())
}

/// Where a resolved gate command came from — printed so a landing never *reads* as verified
/// when nothing ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateSource {
    /// `--no-gate`: deliberately unverified.
    Skipped,
    /// Given on the command line (and remembered for the repo).
    Flag,
    /// Remembered for this repo.
    Stored,
    /// Detected from the repo's layout, and remembered.
    Detected,
    /// Given on the command line, and **not** remembered: this process has no database of its own,
    /// and only the host stores a gate (decision A).
    FlagUnstored,
    /// Detected, and not remembered, for the same reason.
    DetectedUnstored,
    /// Nothing given, stored, or detected.
    None,
}

impl GateSource {
    /// A short human tag for the "gate: …" line.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Skipped => "skipped (--no-gate)",
            Self::Flag => "from --gate, remembered for this repo",
            Self::Stored => "remembered for this repo",
            Self::Detected => "autodetected, remembered for this repo",
            Self::FlagUnstored => "from --gate, not remembered: only the host stores a gate",
            Self::DetectedUnstored => "autodetected, not remembered: only the host stores a gate",
            Self::None => "none found — landing UNVERIFIED",
        }
    }
}

/// Resolve the gate command for this land: flag, then stored, then autodetect (design D36.5).
/// A flag or a detection is remembered in `store`, so the answer is decided once per repo — when there
/// is a `store`: a client of `jkb serve` runs the gate it was given or found, and stores none, since a
/// stored gate is a command the host runs later (decision A).
///
/// # Errors
/// Returns an error if reading or writing the stored gate fails.
pub fn resolve_gate(
    store: Option<&Db>,
    kb: &crate::session_cli::Kb<'_>,
    repo_root: &Path,
    repo_key: &str,
    flag: Option<&str>,
    no_gate: bool,
) -> Result<(Option<String>, GateSource)> {
    if no_gate {
        return Ok((None, GateSource::Skipped));
    }
    if let Some(cmd) = flag {
        let Some(db) = store else {
            return Ok((Some(cmd.to_owned()), GateSource::FlagUnstored));
        };
        set_gate(db, repo_key, Some(cmd))?;
        return Ok((Some(cmd.to_owned()), GateSource::Flag));
    }
    if let Some(cmd) = kb.gate(repo_key)? {
        return Ok((Some(cmd), GateSource::Stored));
    }
    match (autodetect_gate(repo_root), store) {
        (Some(cmd), Some(db)) => {
            set_gate(db, repo_key, Some(&cmd))?;
            Ok((Some(cmd), GateSource::Detected))
        }
        (Some(cmd), None) => Ok((Some(cmd), GateSource::DetectedUnstored)),
        (None, _) => Ok((None, GateSource::None)),
    }
}

/// Where a landing's gate runs (design D52.12, hole H6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatePlace {
    /// In this process's own environment.
    Here,
    /// In the dev container, through `docker exec`.
    Container {
        /// The `docker` binary.
        docker: PathBuf,
        /// The container.
        name: String,
        /// The landing checkout, as the container sees it.
        dir: PathBuf,
    },
}

/// The container `jkb-dev`'s `run.sh` starts, overridable the same way (`JKB_CONTAINER_NAME`).
pub const CONTAINER_NAME: &str = "jkb-dev";

/// Where the dev container sees the host's `~/repos` — the bind `container.json` declares. Core's,
/// because `exec.request` holds every client to it ([`jkb_core::exec::check_reachable`]).
pub const CONTAINER_REPOS: &str = jkb_core::exec::CONTAINER_REPOS;

/// Whether this process is inside the dev container: remote mode, or Docker's marker file.
pub(crate) fn in_container() -> bool {
    crate::remote::target().is_some() || Path::new("/.dockerenv").exists()
}

/// `docker`, from `PATH` or where Docker Desktop and Homebrew install it — launchd's default `PATH`
/// holds none of those (measured, 2026-09-25), and a land started from VS Code or a service must not
/// be refused for that.
fn find_docker() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join("docker"));
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let known = [
        home.map(|h| h.join(".docker/bin/docker")),
        Some(PathBuf::from("/usr/local/bin/docker")),
        Some(PathBuf::from("/opt/homebrew/bin/docker")),
    ];
    on_path
        .chain(known.into_iter().flatten())
        .find(|p| p.is_file())
}

/// Where the gate for a landing in `dir` must run.
///
/// **The gate builds and tests the candidate** — code written in the dev container that the operator
/// has not yet accepted — so on the host it runs in the container, when the repository is one the
/// container shares (`~/repos`). A repository outside it cannot have been written from the container,
/// and runs here; so does every gate inside the container itself. `on_host` is the operator's
/// override, recorded by the caller.
///
/// Decided on **canonical** paths, and on the repository as well as the checkout: git reports a
/// checkout by its physical path, so with `~/repos` a symlink (which `run.sh` supports) a textual
/// prefix test never matched and every gate ran here, silently. And a landing checkout outside
/// `~/repos` of a repository inside it still lands code written in the container — which the
/// container cannot see there, so that is refused rather than run here.
///
/// # Errors
/// Refuses when the gate must run in the container and cannot: no `docker`, the container is not
/// running, or the landing checkout is not one it can see.
pub fn gate_place(dir: &Path, on_host: bool) -> Result<GatePlace> {
    let name = std::env::var("JKB_CONTAINER_NAME").unwrap_or_else(|_| CONTAINER_NAME.to_owned());
    let repo = crate::gitrepo::main_root(dir).ok().flatten();
    gate_place_with(
        dir,
        repo.as_deref(),
        on_host,
        in_container(),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
        find_docker,
        &name,
        |docker, name| {
            std::process::Command::new(docker)
                .args(["inspect", "-f", "{{.State.Running}}", name])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "true")
        },
    )
}

/// [`gate_place`] with its environment handed in, so every branch is testable where there is no
/// container to ask.
#[allow(clippy::too_many_arguments)]
fn gate_place_with(
    dir: &Path,
    repo: Option<&Path>,
    on_host: bool,
    in_container: bool,
    home: Option<&Path>,
    docker: impl FnOnce() -> Option<PathBuf>,
    name: &str,
    running: impl FnOnce(&Path, &str) -> bool,
) -> Result<GatePlace> {
    if on_host || in_container {
        return Ok(GatePlace::Here);
    }
    let Some(home) = home else {
        return Ok(GatePlace::Here);
    };
    let shared = canonical(&home.join(jkb_daemon::CLIENT_FILE_ROOT));
    let refuse = |why: &str| {
        anyhow::anyhow!(
            "the gate runs the candidate's own code, which was written in the dev container, so it \
             runs there (design D52.12) — but {why}. Start it from the installed kit \
             (~/.local/share/jkb-container-kit/kit/.container/run.sh), or land with \
             --gate-on-host to run it here, recorded on the task."
        )
    };
    let dir = canonical(dir);
    let Ok(rel) = dir.strip_prefix(&shared) else {
        if repo.is_some_and(|r| canonical(r).starts_with(&shared)) {
            return Err(refuse(&format!(
                "this landing checkout ({}) is outside {}, where the container cannot see it",
                dir.display(),
                shared.display()
            )));
        }
        return Ok(GatePlace::Here);
    };
    let docker = docker().ok_or_else(|| refuse("`docker` is not installed here"))?;
    if !running(&docker, name) {
        return Err(refuse(&format!("the container `{name}` is not running")));
    }
    Ok(GatePlace::Container {
        docker,
        name: name.to_owned(),
        dir: Path::new(CONTAINER_REPOS).join(rel),
    })
}

/// Build the gate invocation for `dir`, where `place` says it runs.
///
/// Separate from [`run_gate`] so the scrubbing below is pinned at THIS call site.
fn gate_cmd(dir: &Path, cmd: &str, place: &GatePlace) -> std::process::Command {
    let mut command = match place {
        GatePlace::Here => {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(cmd).current_dir(dir);
            c
        }
        GatePlace::Container {
            docker,
            name,
            dir: inside,
        } => {
            let mut c = std::process::Command::new(docker);
            c.arg("exec")
                .arg("-w")
                .arg(inside)
                .arg(name)
                .args(["sh", "-c", cmd]);
            c
        }
    };
    // The gate must judge the directory it was handed. An inherited `GIT_DIR` outranks the cwd
    // for every git call the gate makes, so a leaked one has it verifying a different checkout
    // and reporting that as this session's verdict.
    crate::gitrepo::scrub_repo_selection(&mut command);
    command
}

/// Run `cmd` in `dir` through the user's shell, where `place` says. Returns whether it passed, and
/// its combined output when `capture` — which `--json` needs, since a build streaming to stdout
/// would otherwise be interleaved into the JSON document.
///
/// # Errors
/// Returns an error if the shell cannot be executed at all.
pub fn run_gate(
    dir: &Path,
    cmd: &str,
    place: &GatePlace,
    capture: bool,
) -> Result<(bool, Option<String>)> {
    let mut command = gate_cmd(dir, cmd, place);
    if capture {
        let out = command
            .output()
            .with_context(|| format!("running the gate `{cmd}`"))?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        return Ok((out.status.success(), Some(text)));
    }
    let status = command
        .status()
        .with_context(|| format!("running the gate `{cmd}`"))?;
    Ok((status.success(), None))
}

#[cfg(test)]
mod tests {
    /// A gate stored through another ASCII case of a registered repository's key is that
    /// repository's, and creates no case-variant namespace — which would make every later spelling
    /// of the key ambiguous, and every landing in it refused. With none registered, the namespace
    /// is created under the spelling given.
    #[test]
    fn a_gate_stored_through_another_case_of_the_key_is_the_registered_repositorys() {
        let db = jkb_core::Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/r").map(|_| ())
        })
        .unwrap();
        super::set_gate(&db, "R", Some("make test")).unwrap();
        let (on_r, variant) = db
            .read(|c| {
                let id = jkb_core::ns::get(c, "repos/r")?.unwrap();
                Ok((
                    jkb_core::ns::get_metadata(c, id)?.unwrap()["gate"].clone(),
                    jkb_core::ns::get(c, "repos/R")?,
                ))
            })
            .unwrap();
        assert_eq!(on_r, "make test");
        assert!(variant.is_none(), "no repos/R beside repos/r");
        assert_eq!(
            db.read(|c| jkb_core::protected::resolve_repo(c, "R"))
                .unwrap()
                .as_str(),
            "r",
            "still one repository"
        );
        super::set_gate(&db, "Fresh", Some("true")).unwrap();
        assert!(db
            .read(|c| jkb_core::ns::get(c, "repos/Fresh"))
            .unwrap()
            .is_some());
        assert!(super::set_gate(&db, "a b", Some("true")).is_err());
    }

    /// The `gate` spawn drops the caller's repository selection.
    ///
    /// Pinned HERE, at the call site, not only where the rule is defined: with the scrub line
    /// deleted from this file, a test of `scrub_repo_selection` alone was perfectly green.
    #[test]
    fn the_gate_spawn_does_not_inherit_a_repository_selection() {
        crate::gitrepo::assert_scrubbed(
            "gate",
            &super::gate_cmd(
                std::path::Path::new("/somewhere"),
                "true",
                &super::GatePlace::Here,
            ),
            &[],
        );
        crate::gitrepo::assert_scrubbed(
            "gate",
            &super::gate_cmd(
                std::path::Path::new("/somewhere"),
                "true",
                &super::GatePlace::Container {
                    docker: "docker".into(),
                    name: "jkb-dev".into(),
                    dir: "/home/vscode/repos/x".into(),
                },
            ),
            &[],
        );
    }
    use super::{branch_for, is_stub, mint_name, name_from_branch, untracked};
    use std::fs;

    #[test]
    fn a_gate_runs_in_the_container_for_a_checkout_it_shares_and_refuses_without_one() {
        use super::{gate_place_with, GatePlace};
        use std::path::{Path, PathBuf};
        let home = Path::new("/Users/op");
        let shared = Path::new("/Users/op/repos/jkb/.jkb/land");
        let docker = || Some(PathBuf::from("/usr/local/bin/docker"));
        let up = |_: &Path, _: &str| true;
        assert_eq!(
            gate_place_with(
                shared,
                None,
                false,
                false,
                Some(home),
                docker,
                "jkb-dev",
                up
            )
            .unwrap(),
            GatePlace::Container {
                docker: "/usr/local/bin/docker".into(),
                name: "jkb-dev".into(),
                dir: "/home/vscode/repos/jkb/.jkb/land".into(),
            },
            "seen through the ~/repos bind"
        );
        let here = |dir, on_host, inside| {
            gate_place_with(
                dir,
                None,
                on_host,
                inside,
                Some(home),
                docker,
                "jkb-dev",
                up,
            )
            .unwrap()
        };
        assert_eq!(
            here(Path::new("/Users/op/other/r"), false, false),
            GatePlace::Here,
            "not shared"
        );
        assert_eq!(here(shared, true, false), GatePlace::Here, "--gate-on-host");
        assert_eq!(
            here(shared, false, true),
            GatePlace::Here,
            "already inside the container"
        );
        let down = gate_place_with(
            shared,
            None,
            false,
            false,
            Some(home),
            docker,
            "jkb-dev",
            |_, _| false,
        )
        .unwrap_err()
        .to_string();
        assert!(
            down.contains("`jkb-dev` is not running") && down.contains("--gate-on-host"),
            "{down}"
        );
        let none = gate_place_with(
            shared,
            None,
            false,
            false,
            Some(home),
            || None,
            "jkb-dev",
            up,
        )
        .unwrap_err()
        .to_string();
        assert!(none.contains("`docker` is not installed"), "{none}");
    }

    /// `~/repos` a symlink, as `run.sh` supports: git reports the physical path, and the gate still
    /// runs in the container. A checkout of a shared repository that the container cannot see is
    /// refused, never run here.
    #[test]
    fn a_gate_is_placed_by_canonical_paths_and_refused_where_the_container_cannot_see() {
        use super::{gate_place_with, GatePlace};
        use std::path::{Path, PathBuf};
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let real = t.path().join("Volumes/Code/repos");
        std::fs::create_dir_all(real.join("jkb/.jkb/land")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, home.join("repos")).unwrap();
        let docker = || Some(PathBuf::from("/usr/local/bin/docker"));
        let up = |_: &Path, _: &str| true;
        let physical = real.join("jkb/.jkb/land");
        assert_eq!(
            gate_place_with(
                &physical,
                None,
                false,
                false,
                Some(&home),
                docker,
                "jkb-dev",
                up
            )
            .unwrap(),
            GatePlace::Container {
                docker: "/usr/local/bin/docker".into(),
                name: "jkb-dev".into(),
                dir: "/home/vscode/repos/jkb/.jkb/land".into(),
            }
        );
        let outside = t.path().join("elsewhere/land");
        std::fs::create_dir_all(&outside).unwrap();
        let e = gate_place_with(
            &outside,
            Some(&real.join("jkb")),
            false,
            false,
            Some(&home),
            docker,
            "jkb-dev",
            up,
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("cannot see it") && e.contains("--gate-on-host"),
            "{e}"
        );
    }

    #[test]
    fn a_session_name_is_the_task_made_readable() {
        // The uid's disambiguating hash is noise in a branch name and a directory listing.
        assert_eq!(
            mint_name("task:subtasks-for-a-task-18c7815f3e2bad28", |_| false),
            "subtasks-for-a-task"
        );
        // A file-backed task is named by its `^local_id`, which is already the readable part.
        assert_eq!(
            mint_name("file:///repo/tasks.md#fix-ls-counts", |_| false),
            "fix-ls-counts"
        );
        // A word that merely looks hex-ish is not a hash: too short to be one.
        assert_eq!(mint_name("task:add-cafe", |_| false), "add-cafe");
        // Collisions get a counter rather than silently reusing another task's worktree.
        assert_eq!(mint_name("task:fix-ls", |n| n == "fix-ls"), "fix-ls-2");
        // A uid with nothing usable in it still yields a valid path segment.
        assert_eq!(mint_name("task:___", |_| false), "task");
    }

    /// An absent directory is evidence only where the place it would be is visible (D49): a repo
    /// this process cannot see answers "cannot tell", never "nothing untracked".
    #[test]
    fn an_unreachable_repo_reports_nothing_rather_than_nothing_untracked() {
        let t = tempfile::TempDir::new().unwrap();
        assert_eq!(untracked(&t.path().join("not-here")), None);
    }

    /// Only an empty directory, or one holding nothing but an empty real `.claude`, is a stub.
    #[test]
    fn a_stub_is_empty_but_for_an_empty_policy_dir() {
        let t = tempfile::TempDir::new().unwrap();
        let d = |name: &str| {
            let p = t.path().join(name);
            fs::create_dir_all(&p).unwrap();
            p
        };
        assert!(is_stub(&d("empty")));
        let only_policy = d("only-policy");
        fs::create_dir(only_policy.join(".claude")).unwrap();
        assert!(is_stub(&only_policy));

        let full_policy = d("full-policy");
        fs::create_dir(full_policy.join(".claude")).unwrap();
        fs::write(full_policy.join(".claude/settings.json"), "{}").unwrap();
        assert!(!is_stub(&full_policy), "a .claude with anything in it");

        let beside = d("beside");
        fs::create_dir(beside.join(".claude")).unwrap();
        fs::write(beside.join("work.txt"), "x").unwrap();
        assert!(!is_stub(&beside), "anything beside the .claude");

        let other = d("other");
        fs::create_dir(other.join("src")).unwrap();
        assert!(!is_stub(&other), "an empty directory not named .claude");

        let policy_file = d("policy-file");
        fs::write(policy_file.join(".claude"), "").unwrap();
        assert!(!is_stub(&policy_file), "a .claude that is not a directory");

        #[cfg(unix)]
        {
            let linked = d("linked");
            std::os::unix::fs::symlink(d("target"), linked.join(".claude")).unwrap();
            assert!(!is_stub(&linked), "a .claude that is a link");
        }
    }

    #[test]
    fn branch_names_round_trip() {
        assert_eq!(branch_for("fix-ls"), "task/fix-ls");
        assert_eq!(name_from_branch("task/fix-ls"), Some("fix-ls"));
        assert_eq!(name_from_branch("main"), None);
    }

    // --- Claude Code worktrees as sessions ---------------------------------------------------

    use super::{
        discover, graft_place, graft_worktree, is_session_path, own_worktree, same_path,
        session_root_of, spent_agent_branches, GraftPlace, OwnWorktree,
    };
    use jkb_fsm::Fact;
    use std::path::{Path, PathBuf};

    fn git(dir: &Path, args: &[&str]) -> String {
        crate::archive::tests::git(dir, args)
    }

    /// A repo with a `.jkb/work/sess` session on `task/sess`, and a Claude Code worktree at
    /// `.claude/worktrees/<agent>` detached at `main` — what Claude Code makes for an agent.
    fn with_cc(t: &Path, agent: &str) -> (PathBuf, PathBuf) {
        let repo = t.join("repo");
        let _ = crate::archive::tests::session(&repo, "sess");
        let cc = repo.join(".claude/worktrees").join(agent);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &cc.to_string_lossy(),
                "main",
            ],
        );
        (repo, cc)
    }

    fn names(repo: &Path) -> Vec<String> {
        discover(repo)
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    /// A Claude Code worktree is a session only once jkb ADOPTED it (`switch_in_place` records
    /// it): one an agent merely switched to a `task/*` branch is still the agent's, and land or
    /// abandon would archive it under the agent. Adopted, its directory name (`agent-<id>`) is not
    /// the session's name — the branch is.
    #[test]
    fn a_claude_code_worktree_is_a_session_only_once_jkb_adopted_it() {
        let t = tempfile::tempdir().unwrap();
        let (repo, cc) = with_cc(t.path(), "agent-abc");
        assert_eq!(
            names(&repo),
            ["sess"],
            "a detached agent worktree is no session"
        );

        git(&cc, &["switch", "-q", "-c", "task/by-hand"]);
        assert_eq!(
            names(&repo),
            ["sess"],
            "a task/* branch an agent checked out itself is not a session"
        );
        git(&cc, &["switch", "-q", "--detach", "main"]);

        crate::gitrepo::switch_in_place(&repo, &cc, "task/cc-work", "main").unwrap();
        let found = discover(&repo).unwrap();
        let s = found
            .iter()
            .find(|s| s.name == "cc-work")
            .expect("the adopted worktree is listed");
        assert!(same_path(&s.worktree, &cc), "{:?}", s.worktree);
        assert_eq!(s.branch, "task/cc-work");

        // The record names the branch: switched to another `task/*` by hand, it is not a session.
        git(&cc, &["switch", "-q", "-c", "task/elsewhere", "main"]);
        assert_eq!(names(&repo), ["sess"]);
        git(&cc, &["switch", "-q", "task/cc-work"]);

        // An agent worktree on Claude Code's own branch is not a session.
        let other = repo.join(".claude/worktrees/agent-def");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-agent-def",
                &other.to_string_lossy(),
                "main",
            ],
        );
        // Nor is a `task/*` branch checked out outside both roots.
        let outside = t.path().join("outside");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/outside",
                &outside.to_string_lossy(),
                "main",
            ],
        );
        assert_eq!(names(&repo), ["cc-work", "sess"]);
    }

    #[test]
    fn a_session_root_is_read_from_the_path_for_both_roots() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(
            session_root_of(Path::new("/r/.jkb/work/s/src/x.rs")),
            Some((p("/r"), p("/r/.jkb/work/s")))
        );
        assert_eq!(
            session_root_of(Path::new("/r/.claude/worktrees/agent-1/a")),
            Some((p("/r"), p("/r/.claude/worktrees/agent-1")))
        );
        assert_eq!(session_root_of(Path::new("/r/.claude/worktrees")), None);
        assert_eq!(session_root_of(Path::new("/r/.claude/agents/x")), None);
        assert_eq!(session_root_of(Path::new("/r/src/work")), None);

        let r = Path::new("/r");
        assert!(is_session_path(
            r,
            Path::new("/r/.claude/worktrees/agent-1")
        ));
        assert!(is_session_path(r, Path::new("/r/.jkb/work/s")));
        assert!(!is_session_path(r, Path::new("/r/.claude/worktrees")));
        assert!(!is_session_path(r, Path::new("/r/.jkb/archive/s")));
        assert!(!is_session_path(
            r,
            Path::new("/elsewhere/.claude/worktrees/a")
        ));
    }

    /// Only a checkout directly under `.claude/worktrees` is the caller's own — from anywhere
    /// inside it — never the main checkout, a `.jkb/work` session, or no repository at all.
    #[test]
    fn only_a_claude_code_worktree_is_the_callers_own() {
        let t = tempfile::tempdir().unwrap();
        let (repo, cc) = with_cc(t.path(), "agent-abc");
        let deep = cc.join("deep/er");
        fs::create_dir_all(&deep).unwrap();
        let got = own_worktree(&repo, &deep).unwrap().expect("its own");
        assert!(same_path(&got.path, &cc), "{got:?}");
        assert_eq!(got.branch, None);
        assert!(got.dirty.is_no());
        assert!(!got.rebasing);
        assert_eq!(own_worktree(&repo, &repo).unwrap(), None);
        assert_eq!(
            own_worktree(&repo, &repo.join(".jkb/work/sess")).unwrap(),
            None
        );
        let not_a_repo = t.path().join("plain");
        fs::create_dir_all(&not_a_repo).unwrap();
        assert_eq!(own_worktree(&repo, &not_a_repo).unwrap(), None);
    }

    /// THE RULE: clean and detached or on Claude Code's own branch, and never on `onto`. Anything
    /// else is somebody's work, and the refusal says why.
    #[test]
    fn a_claude_code_worktree_is_taken_over_only_clean_and_detached_or_on_its_own_branch() {
        let own = |branch: Option<&str>, dirty: Fact, rebasing: bool| OwnWorktree {
            path: PathBuf::from("/r/.claude/worktrees/agent-1"),
            branch: branch.map(str::to_owned),
            dirty,
            rebasing,
        };
        assert_eq!(own(None, Fact::No, false).refusal(Some("batch")), None);
        assert_eq!(
            own(Some("worktree-agent-1"), Fact::No, false).refusal(Some("batch")),
            None
        );
        let why = |o: OwnWorktree, onto: Option<&str>| o.refusal(onto).expect("refused");
        assert!(why(own(Some("batch"), Fact::No, false), Some("batch")).contains("advances"));
        assert!(why(own(Some("feature/x"), Fact::No, false), None).contains("is on feature/x"));
        assert!(why(own(Some("swarm-task/g"), Fact::No, false), None).contains("swarm-task/g"));
        assert!(why(own(Some("task/s"), Fact::No, false), None).contains("task/s"));
        assert!(why(own(None, Fact::Yes, false), None).contains("uncommitted"));
        assert!(why(own(None, Fact::Unknown, false), None).contains("could not read"));
        let debris = why(own(None, Fact::Yes, true), None);
        assert!(debris.contains("rebase --abort"), "{debris}");
        let leftovers = why(own(None, Fact::Yes, false), None);
        assert!(leftovers.contains("reset --hard"), "{leftovers}");
    }

    /// A landing grafts in the caller's own Claude Code worktree when the rule allows, and
    /// otherwise in `.jkb/graft`, carrying the reason it passed the worktree over.
    #[test]
    fn a_landing_grafts_in_its_own_worktree_only_when_the_rule_allows() {
        let t = tempfile::tempdir().unwrap();
        let (repo, cc) = with_cc(t.path(), "agent-abc");
        let jkb = |p: &GraftPlace| matches!(p, GraftPlace::Jkb { dir, .. } if *dir == graft_worktree(&repo));
        assert!(jkb(&graft_place(&repo, &repo, "batch").unwrap()));
        assert!(graft_place(&repo, &cc, "batch").unwrap().is_own());

        fs::write(cc.join("scratch.txt"), "mine").unwrap();
        let dirty = graft_place(&repo, &cc, "batch").unwrap();
        assert!(jkb(&dirty), "{dirty:?}");
        assert!(
            matches!(&dirty, GraftPlace::Jkb { refused: Some(w), .. } if w.contains("uncommitted"))
        );
        fs::remove_file(cc.join("scratch.txt")).unwrap();

        git(&cc, &["switch", "-q", "-c", "batch"]);
        let on_onto = graft_place(&repo, &cc, "batch").unwrap();
        assert!(
            jkb(&on_onto),
            "never the worktree holding onto: {on_onto:?}"
        );
        git(&cc, &["switch", "-q", "-c", "alice/feature"]);
        assert!(
            jkb(&graft_place(&repo, &cc, "batch").unwrap()),
            "nor any other branch"
        );
    }

    /// Only an agent branch merged into trunk and checked out nowhere is spent.
    #[test]
    fn a_spent_agent_branch_is_merged_and_checked_out_nowhere() {
        let t = tempfile::tempdir().unwrap();
        let (repo, cc) = with_cc(t.path(), "agent-held");
        git(&repo, &["branch", "worktree-agent-merged", "main"]);
        git(&repo, &["branch", "worktree-agent-ahead", "main"]);
        git(&repo, &["branch", "unrelated", "main"]);
        git(&cc, &["switch", "-q", "worktree-agent-ahead"]);
        fs::write(cc.join("new.txt"), "work").unwrap();
        git(&cc, &["add", "-A"]);
        git(&cc, &["commit", "-qm", "the only copy"]);
        git(&cc, &["switch", "-q", "-c", "worktree-agent-held", "main"]);

        let spent = spent_agent_branches(&repo, "main").unwrap();
        let spent_names: Vec<_> = spent.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(spent_names, ["worktree-agent-merged"]);
        assert_eq!(spent[0].tip, git(&repo, &["rev-parse", "main"]));
    }

    /// `advance_ref` moves a target checked out nowhere by compare-and-swap: refused when it moved
    /// since the graft read it, or when a worktree has checked it out; otherwise advanced.
    #[test]
    fn a_ref_only_advance_is_a_compare_and_swap_on_an_unchecked_out_target() {
        use crate::gitrepo::{advance_ref, Advance};
        let t = tempfile::tempdir().unwrap();
        let (repo, cc) = with_cc(t.path(), "agent-abc");
        git(&repo, &["branch", "target", "main"]);
        let pre = git(&repo, &["rev-parse", "main"]);
        fs::write(cc.join("g.txt"), "graft").unwrap();
        git(&cc, &["add", "-A"]);
        git(&cc, &["commit", "-qm", "graft"]);
        let grafted = git(&cc, &["rev-parse", "HEAD"]);
        let tip = || git(&repo, &["rev-parse", "refs/heads/target"]);

        let stale = "0".repeat(40);
        assert!(matches!(
            advance_ref(&repo, "target", &stale, &grafted).unwrap(),
            Advance::Refused { .. }
        ));
        assert_eq!(tip(), pre, "a stale pre moves nothing");

        let holder = t.path().join("holder");
        git(
            &repo,
            &["worktree", "add", "-q", &holder.to_string_lossy(), "target"],
        );
        let held = advance_ref(&repo, "target", &pre, &grafted).unwrap();
        assert!(
            matches!(&held, Advance::Refused { why } if why.contains("checked out")),
            "{held:?}"
        );
        assert_eq!(
            tip(),
            pre,
            "a checked-out target is not moved under its checkout"
        );
        git(&holder, &["switch", "-q", "--detach"]);

        assert_eq!(
            advance_ref(&repo, "target", &pre, &grafted).unwrap(),
            Advance::Advanced
        );
        assert_eq!(tip(), grafted);
    }

    /// A Claude Code worktree does not make the main checkout read dirty once jkb has excluded its
    /// roots, in a repository whose own `.gitignore` names neither — and a second call appends
    /// nothing.
    #[test]
    fn excluding_covers_the_claude_code_worktree_root() {
        let t = tempfile::tempdir().unwrap();
        let (repo, _cc) = with_cc(t.path(), "agent-abc");
        assert!(!repo.join(".gitignore").exists(), "the premise");
        let dirty = || crate::gitrepo::is_dirty(&repo, &repo).unwrap();
        super::ensure_excluded(&repo).unwrap();
        assert!(
            dirty().is_no(),
            "{}",
            git(&repo, &["status", "--porcelain"])
        );
        let exclude = repo.join(".git/info/exclude");
        let once = fs::read_to_string(&exclude).unwrap();
        for entry in ["/.jkb/", "/.claude/worktrees/"] {
            assert_eq!(once.lines().filter(|l| *l == entry).count(), 1, "{once}");
        }
        super::ensure_excluded(&repo).unwrap();
        assert_eq!(fs::read_to_string(&exclude).unwrap(), once);

        // An older exclusion naming only `.jkb/` gains the missing entry, and keeps the rest.
        fs::write(&exclude, "# mine\n/.jkb/\n").unwrap();
        super::ensure_excluded(&repo).unwrap();
        let after = fs::read_to_string(&exclude).unwrap();
        assert!(after.starts_with("# mine\n/.jkb/\n"), "{after}");
        assert_eq!(after.lines().filter(|l| *l == "/.jkb/").count(), 1);
        assert!(after.lines().any(|l| l == "/.claude/worktrees/"), "{after}");
    }

    /// A stray directory under `.claude/worktrees` is untracked, as one under `.jkb/work` is.
    #[test]
    fn a_stray_directory_under_claude_worktrees_is_untracked() {
        let t = tempfile::tempdir().unwrap();
        let (repo, _cc) = with_cc(t.path(), "agent-abc");
        fs::create_dir_all(repo.join(".claude/worktrees/stray")).unwrap();
        let found = untracked(&repo).expect("answered").found;
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].path.ends_with(".claude/worktrees/stray"));
        assert!(found[0].stub);
    }

    /// A repository whose `.git` is a gitfile (`--separate-git-dir`) keeps its worktree registry
    /// elsewhere: the adoption record is written and read where git says it is, never at
    /// `<repo>/.git/worktrees`, which is not a directory there.
    #[test]
    fn an_adoption_is_recorded_where_git_keeps_the_worktree_with_a_separate_git_dir() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        let git_dir = t.path().join("elsewhere.git");
        git(
            t.path(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                &git_dir.to_string_lossy(),
                &repo.to_string_lossy(),
            ],
        );
        fs::write(repo.join("base.txt"), "base").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "base"]);
        let cc = repo.join(".claude/worktrees/agent-1");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &cc.to_string_lossy(),
                "main",
            ],
        );
        super::mark_adopted(&repo, &cc, "task/sep").unwrap();
        assert!(git_dir.join("worktrees/agent-1/jkb-session").exists());
        assert!(super::adopted_for(&repo, &cc, "task/sep"));
        assert!(!super::adopted_for(&repo, &cc, "task/other"));
    }

    /// A separate git directory that is ITSELF named `.git` (`--separate-git-dir
    /// /srv/store/proj/.git`): its parent is not the checkout, so a session's main checkout is the
    /// one its own path names and git confirms, not the git directory's parent.
    #[test]
    fn a_separate_git_dir_named_dot_git_does_not_make_its_parent_the_main_checkout() {
        use crate::gitrepo::main_root;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("code/proj");
        let git_dir = t.path().join("store/proj/.git");
        fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
        git(
            t.path(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                &git_dir.to_string_lossy(),
                &repo.to_string_lossy(),
            ],
        );
        fs::write(repo.join("base.txt"), "base").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "base"]);
        let wt = repo.join(".jkb/work/sess");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/sess",
                &wt.to_string_lossy(),
                "main",
            ],
        );
        for dir in [&repo, &wt] {
            let main = main_root(dir).unwrap().expect("a repository");
            assert!(
                same_path(&main, &repo),
                "{} resolves to {}, not {}",
                dir.display(),
                main.display(),
                repo.display()
            );
        }
    }

    /// In a repository whose `.git` is a gitfile (`--separate-git-dir`), the main checkout is
    /// resolved from git, not from the git directory's parent: a session under either root passes
    /// the layout check, names the checkout as its repository, and is listed; and the exclusion is
    /// written where git reads it.
    #[test]
    fn sessions_work_in_a_repository_with_a_separate_git_dir() {
        use crate::gitrepo::{git_dirs, main_root, switch_in_place};
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        let git_dir = t.path().join("elsewhere.git");
        git(
            t.path(),
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                &git_dir.to_string_lossy(),
                &repo.to_string_lossy(),
            ],
        );
        fs::write(repo.join("base.txt"), "base").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "base"]);
        let wt = repo.join(".jkb/work/sess");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/sess",
                &wt.to_string_lossy(),
                "main",
            ],
        );
        let cc = repo.join(".claude/worktrees/agent-1");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &cc.to_string_lossy(),
                "main",
            ],
        );

        for dir in [&repo, &wt, &wt.join("sub"), &cc] {
            fs::create_dir_all(dir).unwrap();
            assert!(git_dirs(dir).unwrap().is_some(), "{} passes", dir.display());
            let main = main_root(dir).unwrap().expect("a repository");
            assert!(
                same_path(&main, &repo),
                "{} -> {}",
                dir.display(),
                main.display()
            );
        }
        switch_in_place(&repo, &cc, "task/adopted", "main").unwrap();
        assert_eq!(names(&repo), ["adopted", "sess"]);

        super::ensure_excluded(&repo).unwrap();
        let exclude = fs::read_to_string(git_dir.join("info/exclude")).unwrap();
        assert!(exclude.lines().any(|l| l == "/.jkb/"), "{exclude}");
        assert!(
            crate::gitrepo::is_dirty(&repo, &repo).unwrap().is_no(),
            "{}",
            git(&repo, &["status", "--porcelain"])
        );
    }

    /// A session root that cannot be read is reported, and does not hide what the other holds.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_session_root_is_reported_and_the_other_still_answered() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let (repo, _cc) = with_cc(t.path(), "agent-abc");
        fs::create_dir_all(repo.join(".jkb/work/stray")).unwrap();
        let cc_root = repo.join(".claude/worktrees");
        fs::set_permissions(&cc_root, fs::Permissions::from_mode(0o000)).unwrap();
        let report = untracked(&repo);
        fs::set_permissions(&cc_root, fs::Permissions::from_mode(0o755)).unwrap();
        let report = report.expect("answered for the root it could read");
        assert_eq!(report.unreadable, [cc_root]);
        assert_eq!(report.found.len(), 1, "{report:?}");
        assert!(report.found[0].path.ends_with(".jkb/work/stray"));
    }

    /// `switch_in_place` puts an existing worktree on the session branch — cut from `start`, or
    /// the existing one — and a refused switch leaves no branch it cut behind.
    #[test]
    fn a_claude_code_worktree_is_switched_to_its_session_branch_in_place() {
        use crate::gitrepo::{current_branch, has_branch, switch_in_place};
        let t = tempfile::tempdir().unwrap();
        let (repo, cc) = with_cc(t.path(), "agent-abc");
        switch_in_place(&repo, &cc, "task/adopted", "main").unwrap();
        assert_eq!(
            current_branch(&cc).unwrap().as_deref(),
            Some("task/adopted")
        );
        assert!(names(&repo).contains(&"adopted".to_owned()));

        git(&cc, &["switch", "-q", "--detach", "main"]);
        switch_in_place(&repo, &cc, "task/adopted", "main").unwrap();
        assert_eq!(
            current_branch(&cc).unwrap().as_deref(),
            Some("task/adopted"),
            "an existing branch is switched to"
        );

        // A start that changes `base.txt`, under an uncommitted change to it: git refuses.
        git(&cc, &["switch", "-q", "-c", "other", "main"]);
        fs::write(cc.join("base.txt"), "other").unwrap();
        git(&cc, &["commit", "-qam", "other"]);
        git(&cc, &["switch", "-q", "--detach", "main"]);
        fs::write(cc.join("base.txt"), "uncommitted").unwrap();
        assert!(switch_in_place(&repo, &cc, "task/refused", "other").is_err());
        assert!(
            has_branch(&repo, "task/refused").unwrap().is_no(),
            "the branch the refused switch cut is gone again"
        );
    }
}
