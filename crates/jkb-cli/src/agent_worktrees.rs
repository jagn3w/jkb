//! `jkb task reap --agent-worktrees`: remove the agent worktrees Claude Code leaves under
//! `<repo>/.claude/worktrees/agent-*` once they are spent.
//!
//! Claude Code keeps the worktree of every agent that changed anything, for ever: 190 of them held
//! 56 GB of the host's disk on 2026-12-19, 146 with their own `ui/node_modules`. This removes the
//! ones that are provably finished with, and keeps every other one, saying why:
//!
//! - **in flight**: named by `--keep`, held by a claim or a running subagent jkb knows of, or a jkb
//!   task session (`land` and `abandon` dispose of those, by archiving);
//! - **locked** by git;
//! - **not an ordinary linked worktree**: its `.git` is not a file naming `<common>/worktrees/<id>`,
//!   or that entry's `commondir` names another repository — the container can rewrite both, and a
//!   redirected `commondir` points git at planted config and hooks;
//! - **configured on its own**: a non-empty `config.worktree`, a `.gitmodules`, a `modules/` entry, or
//!   config jkb's git audit refuses ([`gitrepo::check_repo_config`], the same audit every jkb git call
//!   asks) — this runs on the host, and git run in a worktree reads that worktree's config;
//! - **active** within `--min-age-hours` (its entry's `HEAD`, `index` or `logs/HEAD` changed): running
//!   agents' worktrees are not locked, and a designer's stays clean while it works;
//! - **uncommitted work**: tracked changes or untracked files that are not ignored.
//!
//! A removal is `git worktree remove` WITHOUT `--force`, through jkb's audited, hooks-off git, so git
//! re-checks clean and unlocked as it removes. The branch is never deleted (`--agent-branches` owns
//! that), and there is never a bare `git worktree prune`, which from the host would unregister every
//! worktree the container made. A registration whose directory is gone is not touched at all.
//!
//! It runs on the host, through a run request: inside the agent sandbox `.git/worktrees` is read-only,
//! and each removal there is refused before git runs ([`gitrepo::remove_clean_worktree`]).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use jkb_fsm::Fact;

use crate::{gitrepo, session};

/// The directory-name prefix Claude Code gives its agents' worktrees.
const AGENT_DIR_PREFIX: &str = "agent-";

/// What the caller asked for.
#[derive(Debug, Clone)]
pub struct Options {
    /// Report what would happen and change nothing.
    pub dry_run: bool,
    /// Worktrees the caller knows are in flight, by directory name (`agent-<id>`) or agent id.
    pub keep: Vec<String>,
    /// A worktree whose git state changed more recently than this is kept as active.
    pub min_age: Duration,
    /// Where this command runs: the worktree holding it is never removed from under it.
    pub here: PathBuf,
}

/// What jkb's own records say is in flight, read from the database when it can be.
#[derive(Debug, Clone, Default)]
pub struct InFlight {
    /// Agent ids holding a claim or running as a subagent.
    pub agents: BTreeSet<String>,
    /// Worktrees a task session's claim names, physical.
    pub worktrees: Vec<PathBuf>,
    /// Why the records could not be read, when they could not: only `--keep` and the activity rule
    /// then protect a running agent.
    pub unread: Option<String>,
}

impl InFlight {
    /// Read the claims and the subagent registry of the database at `db_path`. A database that cannot
    /// be read is reported in [`InFlight::unread`], never an error: `--keep` and the activity rule
    /// still hold.
    #[must_use]
    pub fn read(db_path: &Path, open: impl FnOnce(&Path) -> Result<jkb_core::Db>) -> Self {
        let read = || -> Result<Self> {
            let db = open(db_path)?;
            let (claims, running) = db.read(|conn| {
                Ok((
                    jkb_core::claim::claimed(conn)?,
                    jkb_core::claude_session::running_subagents(conn)?,
                ))
            })?;
            let mut out = Self::default();
            out.agents.extend(running);
            for c in claims {
                match jkb_types::AgentId::parse(&c.owner) {
                    jkb_types::AgentId::ClaudeSession {
                        agent: Some(agent), ..
                    } => {
                        out.agents.insert(agent);
                    }
                    jkb_types::AgentId::Session { worktree, .. } => {
                        let path = crate::owner::from_shared_path(&worktree.to_string_lossy());
                        out.worktrees.push(gitrepo::physical_path(&path));
                    }
                    _ => {}
                }
            }
            Ok(out)
        };
        read().unwrap_or_else(|e| Self {
            unread: Some(format!("{e:#}")),
            ..Self::default()
        })
    }
}

/// What the sweep did.
#[derive(Debug, Default)]
pub struct Sweep {
    /// Removed — or, under `--dry-run`, what would be.
    pub removed: Vec<PathBuf>,
    /// Kept, with why.
    pub kept: Vec<(PathBuf, String)>,
    /// Judged spent, and then git (or this side's permissions) refused the removal, with why.
    pub failed: Vec<(PathBuf, String)>,
    /// Why jkb's records of in-flight work were not consulted, when they were not.
    pub unread: Option<String>,
}

/// Judge every agent worktree of the repository whose main checkout is `root`, and remove the spent
/// ones (unless `dry_run`).
///
/// # Errors
/// git cannot list the repository's worktrees, or cannot be run at all; or the configured harness
/// keeps its agents' worktrees in no one place ([`jkb_types::harness::Workspace`]).
pub fn sweep(root: &Path, opts: &Options, in_flight: &InFlight) -> Result<Sweep> {
    let entries = gitrepo::worktree_entries(root)?.with_context(|| {
        format!(
            "git could not list the worktrees of {}, so no agent worktree is judged",
            root.display()
        )
    })?;
    let Some(agents_root) =
        crate::harness::configured().and_then(|h| h.workspace().agent_worktree_root(root))
    else {
        anyhow::bail!(
            "the configured harness ({}) keeps no agent worktrees in one place, so none is judged",
            crate::harness::configured_name()
        );
    };
    let cc_root = gitrepo::physical_path(&agents_root);
    let (_, common) = gitrepo::git_dirs(root)?
        .with_context(|| format!("{} is not a git checkout jkb can read", root.display()))?;
    let sessions: Vec<PathBuf> = session::discover(root)?
        .into_iter()
        .map(|s| gitrepo::physical_path(&s.worktree))
        .collect();
    let mut out = Sweep {
        unread: in_flight.unread.clone(),
        ..Sweep::default()
    };
    for e in entries {
        let path = gitrepo::physical_path(&e.path);
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| n.starts_with(AGENT_DIR_PREFIX))
            .map(str::to_owned)
        else {
            continue;
        };
        if path.parent() != Some(cc_root.as_path()) {
            continue;
        }
        // A registration whose directory is gone (`prunable`, or proven absent here) is not this
        // sweep's: from the host, that is what every worktree the container made looks like.
        if e.prunable || !matches!(fs::symlink_metadata(&path), Ok(m) if m.is_dir()) {
            continue;
        }
        // A worktree that cannot be judged is kept, and the sweep goes on: an error here must not
        // swallow the report of removals already made.
        let keep = judge(
            root, &common, &path, &name, e.locked, opts, in_flight, &sessions,
        )
        .unwrap_or_else(|err| Some(format!("it could not be judged: {err:#}")));
        if let Some(why) = keep {
            out.kept.push((path, why));
        } else if opts.dry_run {
            out.removed.push(path);
        } else {
            match gitrepo::remove_clean_worktree(root, &path) {
                Ok(()) => out.removed.push(path),
                Err(err) => {
                    let why = if path.exists() {
                        format!("{err:#} ({} is still there)", path.display())
                    } else {
                        format!("{err:#}")
                    };
                    out.failed.push((path, why));
                }
            }
        }
    }
    Ok(out)
}

/// Why the agent worktree at `path` (directory `name`) is kept, or `None` when it is spent. The
/// checks that read nothing but files come first; git runs in the worktree only once its linkage,
/// its own config and its submodules have been judged, and then only to read.
#[allow(clippy::too_many_arguments)]
fn judge(
    root: &Path,
    common: &Path,
    path: &Path,
    name: &str,
    locked: bool,
    opts: &Options,
    in_flight: &InFlight,
    sessions: &[PathBuf],
) -> Result<Option<String>> {
    let agent = name.strip_prefix(AGENT_DIR_PREFIX).unwrap_or(name);
    if gitrepo::physical_path(&opts.here).starts_with(path) {
        return Ok(Some("this command is running in it".to_owned()));
    }
    if opts.keep.iter().any(|k| k == name || k == agent) {
        return Ok(Some("in flight (--keep)".to_owned()));
    }
    if in_flight.agents.contains(agent) {
        return Ok(Some(format!(
            "in flight: agent {agent} holds a claim or is running, by jkb's records"
        )));
    }
    if in_flight.worktrees.iter().any(|w| w == path) {
        return Ok(Some(
            "in flight: a task session's claim names it".to_owned(),
        ));
    }
    if sessions.iter().any(|s| s == path) {
        return Ok(Some(
            "a jkb task session: `jkb task land` or `jkb task abandon` disposes of it".to_owned(),
        ));
    }
    if locked {
        return Ok(Some("locked by git".to_owned()));
    }
    let entry = match linkage(root, common, path) {
        Ok(entry) => entry,
        Err(why) => return Ok(Some(format!("not an ordinary linked worktree: {why}"))),
    };
    if let Some(why) = own_config(path, &entry) {
        return Ok(Some(why));
    }
    if let Err(err) = gitrepo::check_repo_config(path) {
        return Ok(Some(format!("jkb's git audit refuses it: {err:#}")));
    }
    // git refuses to remove a worktree holding a submodule unless forced, and this never forces.
    match gitrepo::has_gitlinks(path)? {
        Fact::No => {}
        Fact::Yes => {
            return Ok(Some(
                "it holds a submodule (a gitlink in its index), which git removes only by force"
                    .to_owned(),
            ))
        }
        Fact::Unknown => {
            return Ok(Some(
                "whether it holds a submodule could not be established".to_owned(),
            ))
        }
    }
    if let Some(at) = recent_activity(&entry, opts.min_age) {
        return Ok(Some(format!(
            "active in the last {} hour(s): its {at} changed",
            opts.min_age.as_secs() / 3600
        )));
    }
    Ok(match gitrepo::has_uncommitted_work(path, root)? {
        Fact::No => None,
        Fact::Yes => Some("uncommitted work: tracked changes or untracked files".to_owned()),
        Fact::Unknown => {
            Some("whether it holds uncommitted work could not be established".to_owned())
        }
    })
}

/// The worktree's registration entry, when the worktree at `path` is an ordinary linked worktree of
/// the repository whose common directory is `common`: its `.git` is a regular file naming
/// `<common>/worktrees/<id>`, that entry is the one whose `gitdir` names `path` back, and its
/// `commondir` resolves to `common`. Otherwise why not.
fn linkage(root: &Path, common: &Path, path: &Path) -> std::result::Result<PathBuf, String> {
    let dot_git = path.join(".git");
    match fs::symlink_metadata(&dot_git) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Err("its .git is not a regular file".to_owned()),
        Err(e) => return Err(format!("its .git cannot be read ({e})")),
    }
    let text =
        fs::read_to_string(&dot_git).map_err(|e| format!("its .git cannot be read ({e})"))?;
    let named = text
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "its .git names no gitdir".to_owned())?;
    let named = gitrepo::physical_path(&path.join(named));
    let common = gitrepo::physical_path(common);
    if named.parent() != Some(common.join("worktrees").as_path()) {
        return Err(format!(
            "its .git names {}, not an entry under {}/worktrees",
            named.display(),
            common.display()
        ));
    }
    let entry = gitrepo::registration_of(root, path)
        .map(|e| gitrepo::physical_path(&e))
        .ok_or_else(|| "no entry under .git/worktrees names it back".to_owned())?;
    if entry != named {
        return Err(format!(
            "its .git names {}, but the entry naming it back is {}",
            named.display(),
            entry.display()
        ));
    }
    let commondir = fs::read_to_string(entry.join("commondir"))
        .map_err(|e| format!("its entry's commondir cannot be read ({e})"))?;
    let commondir = gitrepo::physical_path(&entry.join(commondir.trim()));
    if commondir != common {
        return Err(format!(
            "its entry's commondir names {}, not {}",
            commondir.display(),
            common.display()
        ));
    }
    Ok(entry)
}

/// Why the worktree's own configuration keeps it, if it does: git run there would read a worktree
/// config or a submodule's, which jkb's audit of the main repository does not reach.
fn own_config(path: &Path, entry: &Path) -> Option<String> {
    let worktree_config = entry.join("config.worktree");
    if let Ok(meta) = fs::symlink_metadata(&worktree_config) {
        let has_content = !meta.is_file()
            || fs::read_to_string(&worktree_config).map_or(true, |t| !t.trim().is_empty());
        if has_content {
            return Some(format!(
                "its config.worktree ({}) sets something",
                worktree_config.display()
            ));
        }
    }
    if fs::symlink_metadata(path.join(".gitmodules")).is_ok() {
        return Some("it has a .gitmodules".to_owned());
    }
    if fs::symlink_metadata(entry.join("modules")).is_ok() {
        return Some(format!(
            "its entry has submodules ({})",
            entry.join("modules").display()
        ));
    }
    None
}

/// Which of the entry's `HEAD`, `index` and `logs/HEAD` changed within `min_age`, if any. A file whose
/// time cannot be read counts as recent: unknown activity is not inactivity.
fn recent_activity(entry: &Path, min_age: Duration) -> Option<&'static str> {
    let now = SystemTime::now();
    ["HEAD", "index", "logs/HEAD"]
        .into_iter()
        .find(|f| match fs::metadata(entry.join(f)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => true,
            Ok(m) => m.modified().map_or(true, |t| {
                now.duration_since(t).map_or(true, |age| age < min_age)
            }),
        })
}

/// The report's `agent_worktrees` object.
#[must_use]
pub fn to_json(s: &Sweep) -> serde_json::Value {
    let pair = |v: &[(PathBuf, String)]| {
        v.iter()
            .map(|(p, why)| serde_json::json!({ "worktree": p.display().to_string(), "reason": why }))
            .collect::<Vec<_>>()
    };
    serde_json::json!({
        "removed": s.removed.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "kept": pair(&s.kept),
        "failed": pair(&s.failed),
        "in_flight_unread": s.unread,
    })
}

/// The human lines: one per worktree, then the totals.
#[must_use]
pub fn lines(s: &Sweep, dry_run: bool) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(why) = &s.unread {
        out.push(format!(
            "note: jkb's records of in-flight agents could not be read ({why}); only --keep and the \
             activity rule protect a running agent"
        ));
    }
    let base = |p: &Path| {
        p.file_name().map_or_else(
            || p.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    };
    let verb = if dry_run { "would remove" } else { "removed" };
    out.extend(s.removed.iter().map(|p| format!("{verb} {}", base(p))));
    out.extend(
        s.kept
            .iter()
            .map(|(p, why)| format!("kept {} ({why})", base(p))),
    );
    out.extend(
        s.failed
            .iter()
            .map(|(p, why)| format!("not removed {}: {why}", base(p))),
    );
    let removed = if dry_run {
        "would be removed"
    } else {
        "removed"
    };
    out.push(format!(
        "{} agent worktree(s) {removed}, {} kept{}",
        s.removed.len(),
        s.kept.len(),
        if s.failed.is_empty() {
            String::new()
        } else {
            format!(", {} not removed", s.failed.len())
        }
    ));
    out
}

#[cfg(test)]
mod tests {
    /// The sweep never asks git to prune: from the host that unregisters every worktree the
    /// container made. Read off the code, comments excluded, so the doc above may say so.
    #[test]
    fn the_sweep_never_prunes() {
        let src = include_str!("agent_worktrees.rs");
        let body = src.split("#[cfg(test)]").next().unwrap_or(src);
        let code = crate::gitrepo::code_only(body);
        assert!(
            !code.contains("\"prune\""),
            "agent_worktrees.rs passes `prune` to git"
        );
        assert!(
            !code.contains("--force"),
            "agent_worktrees.rs forces a removal"
        );
    }
}
