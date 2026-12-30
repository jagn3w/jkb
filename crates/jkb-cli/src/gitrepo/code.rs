//! The Code tab's host reads (the Code tab design, "What is shown, and who reads it"): a
//! repository's worktrees, a directory's changed files against a verified base with their status,
//! and one file's two sides. `jkb code` runs them on the host and opens no database.
//!
//! **Git is read only through this module's parent**, audited and hooks-off ([`super::checked`],
//! [`super::git_cmd`]), so nothing a repository's own config or hooks name runs on the host — the app
//! runs no `git` of its own. And, as for `jkb exec diff`, **nothing in the repository's `.git`
//! decides what is shown**: the work-tree side is the files themselves, read without following a
//! link out of the checkout; the base side is objects copied into a throwaway repository
//! ([`super::DiffRepo`]) where `index-pack` names every object by the hash of its own bytes, so a
//! forged object makes the base absent, never different.
//!
//! **The base.** The caller passes a commit the host verified (`jkb exec base`: the default branch
//! of a remote the operator trusts). [`code_changes`] diffs against it as given — what a review used
//! — or, with `fork`, against where the checkout's `HEAD` left it: the merge base, computed in the
//! throwaway repository over commits copied in by their own hashes, so it is a commit of the verified
//! tip's genuine history whatever the request repository's refs, grafts or replace refs say.
//!
//! **The repository is held inside a bound.** Every read takes `within`, a directory the caller
//! trusts (the app passes its repos directory), and reads only the repository whose top level is
//! the chosen directory or one of its ancestors inside `within` ([`contained_top`]). Git's own
//! discovery would climb past it — to a dotfiles repository at `~`, say, whose top is the whole
//! home directory, `~/.ssh` included — so it runs with `GIT_CEILING_DIRECTORIES` at the bound's
//! parent, and the top it answers is then held to the bound by real path, since a `.git` file or a
//! `core.worktree` can still name a work tree elsewhere. Outside the bound is answered `no_repo`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context as _, Result};

use super::{
    checked, git_cmd, has_commit, import_base_from, import_listed, import_pinned, is_oid,
    pack_into, pin_tree, pinned_names, read_capped, DiffRepo, PinKind, PinnedNames, PinnedTree,
    DIFF_COMMON, IGNORED_STATUS, MAX_DIFF_FILES, NAMES_MAX_BYTES,
};

// ---- the bound ----------------------------------------------------------------------------------

/// The top level of the repository containing `dir`, real path, when it is `dir` or an ancestor of
/// it inside `within` (both resolved to real paths first); `Ok(None)` otherwise, and then nothing
/// of any repository is read.
///
/// Discovery runs with `GIT_CEILING_DIRECTORIES` at `within`'s parent, so git never climbs past the
/// bound to a repository above it — not even to read its config for the audit. That one
/// `rev-parse` runs before the audit, as the audit's own `config --list` does: under
/// [`git_cmd`]'s neutralizers it runs nothing a config names. Its answer — the top, the git
/// directory and the common directory — is then held to the bound by real path, because a `.git`
/// file or `core.worktree` inside the bound can name a work tree or a repository outside it; only
/// then is the repository audited, so an outside repository's config is never judged or read. A
/// linked worktree whose repository lies outside the bound is therefore no repository.
///
/// # Errors
/// `dir` or `within` unresolvable, or `dir` not inside `within`; the audit's refusal; git failing
/// to run.
fn contained_top(dir: &Path, within: &Path) -> Result<Option<PathBuf>> {
    let dir = fs::canonicalize(dir).with_context(|| format!("resolving {}", dir.display()))?;
    let within =
        fs::canonicalize(within).with_context(|| format!("resolving {}", within.display()))?;
    anyhow::ensure!(
        dir.starts_with(&within),
        "{} is not inside {}, the directory reads are held to",
        dir.display(),
        within.display()
    );
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
    ];
    let mut cmd = git_cmd(&dir, &args);
    if let Some(parent) = within.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    let out = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("running `git rev-parse --show-toplevel --git-dir --git-common-dir`")?;
    if !out.status.success() {
        return Ok(None);
    }
    let mut bytes = out.stdout;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    // Exactly three lines, or no answer: a path holding a newline would shift the others, so a
    // line could not be trusted to be the path it stands in for.
    let lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    let [top, git_dir, common] = lines.as_slice() else {
        return Ok(None);
    };
    let real = |p: &[u8]| -> Option<PathBuf> {
        (!p.is_empty())
            .then(|| fs::canonicalize(PathBuf::from(OsString::from_vec(p.to_vec()))).ok())
            .flatten()
    };
    let (Some(top), Some(git_dir), Some(common)) = (real(top), real(git_dir), real(common)) else {
        return Ok(None);
    };
    // The work tree, and the repository it reads — its objects, index and config — all inside the
    // bound: a `.git` file under it can name a git directory anywhere (`gitdir: ~/.git`), and the
    // top would still be the directory holding that file.
    if !top.starts_with(&within)
        || !dir.starts_with(&top)
        || !git_dir.starts_with(&within)
        || !common.starts_with(&within)
    {
        return Ok(None);
    }
    checked(&top, &args)?;
    Ok(Some(top))
}

// ---- worktrees ----------------------------------------------------------------------------------

/// One checkout of a repository, as `git worktree list --porcelain -z` names it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // git's own flags, one each, as `worktree list` prints them
pub struct CodeWorktree {
    /// Its path, as git recorded it — on whichever side of the repos mount made it.
    pub path: PathBuf,
    /// The commit checked out, when git names one.
    pub head: Option<String>,
    /// The branch checked out (`refs/heads/` dropped), or `None` when detached or bare.
    pub branch: Option<String>,
    pub detached: bool,
    pub bare: bool,
    pub locked: bool,
    /// Git cannot find it from here: a worktree another side of the mount made, under a directory
    /// this side does not see, or one deleted without being removed.
    pub prunable: bool,
    /// Whether every commit it holds is in the verified base's history ([`code_worktrees`]'s
    /// `base`): `Some(true)` landed, `Some(false)` it has commits the base does not. `None` when no
    /// base was asked, it has no head, it is bare or prunable, or its commits could not be read by
    /// their own hashes — never guessed.
    pub landed: Option<bool>,
}

/// Every worktree of the repository containing `dir`, its main checkout first. `Ok(None)` when
/// `dir` is in no repository whose top level is inside `within` ([`contained_top`]).
///
/// With `base` (a full object id the host verified, `jkb exec base`), each worktree is also marked
/// [`CodeWorktree::landed`]: whether its `HEAD` is in the base's history, asked in a throwaway
/// repository over commits copied in by their own hashes ([`landed_by_head`]), so the request
/// repository's refs, grafts or replace refs cannot make an unlanded checkout look landed.
/// `objects_from` is searched after the repository for the base's history (the clean clone).
///
/// # Errors
/// `base` not a full object id; `dir` outside `within`, or either unresolvable; the audit's refusal (a repository whose own config names a program), or git failing.
pub fn code_worktrees(
    dir: &Path,
    within: &Path,
    base: Option<&str>,
    objects_from: &[PathBuf],
) -> Result<Option<Vec<CodeWorktree>>> {
    if let Some(b) = base {
        anyhow::ensure!(
            is_oid(b),
            "`{b}` is not a full object id: the base is a commit the host verified, never a name"
        );
    }
    let Some(top) = contained_top(dir, within)? else {
        return Ok(None);
    };
    let args = ["worktree", "list", "--porcelain", "-z"];
    checked(&top, &args)?;
    let out = git_cmd(&top, &args)
        .stdin(Stdio::null())
        .output()
        .context("running `git worktree list`")?;
    anyhow::ensure!(
        out.status.success(),
        "`git worktree list` failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let mut list = parse_worktree_list(&out.stdout);
    if let Some(base) = base {
        let askable = |w: &CodeWorktree| !w.bare && !w.prunable;
        let heads: BTreeSet<String> = list
            .iter()
            .filter(|w| askable(w))
            .filter_map(|w| w.head.clone())
            .collect();
        let answers = landed_by_head(&top, &heads, base, objects_from)?;
        for w in list.iter_mut().filter(|w| askable(w)) {
            w.landed = w
                .head
                .as_ref()
                .and_then(|h| answers.get(h).copied().flatten());
        }
    }
    Ok(Some(list))
}

/// Whether each of `heads` (commits of the repository at `top`) is in `base`'s history, each
/// distinct head asked once. Asked in one [`DiffRepo`] holding `base`'s history (from the first of
/// `top` and `objects_from` that holds it) and the heads' own commits (from `top`), every commit
/// named by the hash of its own bytes and its parents by the names in those bytes — so an ancestry
/// found there is the commits' genuine one, whatever `top`'s refs, grafts or replace refs say.
///
/// `Some(true)`: `merge-base --is-ancestor` answered yes. `Some(false)`: it answered no — which is
/// also what a squash- or rebase-landed branch answers, an error only ever toward "not landed".
/// `None` for a head whose commit did not arrive, or any other git failure; every head `None` when
/// no source holds the base.
///
/// # Errors
/// The audit's refusal, or git failing to run.
pub(super) fn landed_by_head(
    top: &Path,
    heads: &BTreeSet<String>,
    base: &str,
    objects_from: &[PathBuf],
) -> Result<BTreeMap<String, Option<bool>>> {
    let mut answers: BTreeMap<String, Option<bool>> =
        heads.iter().map(|h| (h.clone(), None)).collect();
    if heads.is_empty() {
        return Ok(answers);
    }
    let sha256 = base.len() == 64;
    let repo = DiffRepo::new(sha256)?;
    let mut have_base = false;
    for source in std::iter::once(top).chain(objects_from.iter().map(PathBuf::as_path)) {
        if import_listed(&repo, source, &["rev-list", base], sha256)?
            && has_commit(&repo, base, sha256)?
        {
            have_base = true;
            break;
        }
    }
    if !have_base {
        return Ok(answers);
    }
    // The heads' own commits, all at once: those not in the base's history when the repository
    // holds the base, else every one. A head the repository lacks fails the whole list, so then
    // each is copied alone.
    let missing: Vec<&str> = {
        let mut m = Vec::new();
        for h in heads {
            if !has_commit(&repo, h, sha256)? {
                m.push(h.as_str());
            }
        }
        m
    };
    if !missing.is_empty() {
        let not_base = format!("^{base}");
        let list = |hs: &[&str], exclude: bool| -> Vec<String> {
            let mut args: Vec<String> = vec!["rev-list".into()];
            args.extend(hs.iter().map(|h| (*h).to_owned()));
            if exclude {
                args.push(not_base.clone());
            }
            args
        };
        let import = |hs: &[&str]| -> Result<bool> {
            for exclude in [true, false] {
                let args = list(hs, exclude);
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                if import_listed(&repo, top, &args, sha256)? {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        if !import(&missing)? {
            for h in &missing {
                import(&[*h])?;
            }
        }
    }
    for (head, answer) in &mut answers {
        if !has_commit(&repo, head, sha256)? {
            continue;
        }
        let out = repo
            .cmd(&["merge-base", "--is-ancestor", head, base], sha256)?
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("running `git merge-base --is-ancestor`")?;
        *answer = match out.code() {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        };
    }
    Ok(answers)
}

/// `git worktree list --porcelain -z`: NUL-ended lines, a record ended by an empty one. A path is
/// taken as bytes, so a newline in it cannot start a record.
fn parse_worktree_list(bytes: &[u8]) -> Vec<CodeWorktree> {
    let mut out = Vec::new();
    let mut current: Option<CodeWorktree> = None;
    for field in bytes.split(|b| *b == 0) {
        if field.is_empty() {
            out.extend(current.take());
            continue;
        }
        if let Some(p) = field.strip_prefix(b"worktree ") {
            out.extend(current.take());
            current = Some(CodeWorktree {
                path: PathBuf::from(OsString::from_vec(p.to_vec())),
                ..CodeWorktree::default()
            });
            continue;
        }
        let Some(w) = current.as_mut() else {
            continue;
        };
        if let Some(h) = field.strip_prefix(b"HEAD ") {
            w.head = std::str::from_utf8(h)
                .ok()
                .filter(|h| is_oid(h))
                .map(str::to_owned);
        } else if let Some(b) = field.strip_prefix(b"branch ") {
            let b = String::from_utf8_lossy(b);
            w.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(&b).to_owned());
        } else if field == b"bare" {
            w.bare = true;
        } else if field == b"detached" {
            w.detached = true;
        } else if field == b"locked" || field.starts_with(b"locked ") {
            w.locked = true;
        } else if field == b"prunable" || field.starts_with(b"prunable ") {
            w.prunable = true;
        }
    }
    out.extend(current);
    out
}

// ---- changed files ------------------------------------------------------------------------------

/// One changed path: its status — `A`dded, `M`odified, `D`eleted, `R`enamed (from `old_path`),
/// `C`opied, `T` (its type changed), or [`IGNORED_STATUS`] (tracked by the base, outside the pin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeChange {
    pub status: String,
    pub path: String,
    pub old_path: Option<String>,
}

/// What [`code_changes`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeChanges {
    /// The repository's top level.
    pub top: PathBuf,
    /// The pin of the tree read, as `jkb exec pin` computes it: what a review's banner compares.
    pub pin: jkb_core::exec::TreePin,
    /// The verified commit asked with, when the base is where `HEAD` left it.
    pub tip: Option<String>,
    /// The commit the files are diffed against.
    pub base: String,
    /// Every changed path, sorted by path, complete up to [`MAX_DIFF_FILES`]. The sandbox's mask
    /// placeholders are not among them ([`CodeChanges::masks`]).
    pub files: Vec<CodeChange>,
    pub files_truncated: bool,
    /// The added paths held out of `files` as the sandbox's mask placeholders ([`SANDBOX_MASKS`]),
    /// sorted: each an empty, plain, untracked file at one of the fixed mask paths. Never cut by
    /// [`MAX_DIFF_FILES`], which counts only `files`.
    pub masks: Vec<String>,
}

/// The paths, from a checkout's top, where Claude Code's sandbox mounts a read-only placeholder:
/// the names it protects in every directory it lets a command write. Where the name does not exist,
/// bubblewrap first creates an **empty regular file** to mount over, and leaves it behind. Measured
/// in the dev container on 2026-12-17: in the jkb main checkout `.bash_profile .bashrc .gitconfig
/// .gitmodules .idea .mcp.json .profile .ripgreprc .zprofile .zshrc` were each 0 bytes, mode 0444,
/// regular files (`.idea` too, which is a directory when real), and `/proc/self/mountinfo` inside a
/// sandboxed shell showed each bound read-only over itself. The `.claude/` names are the sandbox
/// configuration's own list of what it masks in a writable directory.
///
/// A list behind Claude Code's only lets a new placeholder show as a change, as before; and a path
/// is held out only when it is also added, untracked and empty ([`code_changes`]), so nothing with
/// content is ever hidden.
pub(crate) const SANDBOX_MASKS: &[&str] = &[
    ".bashrc",
    ".bash_profile",
    ".zshrc",
    ".zprofile",
    ".profile",
    ".gitconfig",
    ".gitmodules",
    ".ripgreprc",
    ".mcp.json",
    ".idea",
    ".vscode",
    ".claude/commands",
    ".claude/agents",
    ".claude/hooks",
    ".claude/skills",
    ".claude/workflows",
    ".claude/routines",
    ".claude/output-styles",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".claude/launch.json",
    ".claude/scheduled_tasks.json",
    ".claude/loop.md",
];

/// The sandbox's mask placeholders in `tree`, short of being added (which only the diff against
/// the base says): at one of [`SANDBOX_MASKS`]' paths, empty and plain in the pin, and untracked —
/// absent from `HEAD`'s own tree, since an empty `.bashrc` committed on the branch would land on
/// main.
///
/// # Errors
/// The audit's refusal, or git failing to run.
fn untracked_placeholders(
    repo: &DiffRepo,
    tree: &PinnedTree,
    sha256: bool,
) -> Result<BTreeSet<String>> {
    let candidates: Vec<String> = SANDBOX_MASKS
        .iter()
        .filter(|p| empty_plain_in_pin(tree, p))
        .map(|p| (*p).to_owned())
        .collect();
    if candidates.is_empty() {
        return Ok(BTreeSet::new());
    }
    Ok(
        absent_at_head(repo, &tree.top, &tree.pin.head, &candidates, sha256)?
            .into_iter()
            .collect(),
    )
}

/// Take out of `files` each of `held_out` that is added — absent from the base; one the base has is
/// a change as before — and answer them, sorted: the mask placeholders.
fn take_masks(files: &mut Vec<CodeChange>, held_out: &BTreeSet<String>) -> Vec<String> {
    let mut masks = Vec::new();
    files.retain(|f| {
        let mask = f.status == "A" && held_out.contains(&f.path);
        if mask {
            masks.push(f.path.clone());
        }
        !mask
    });
    masks.sort();
    masks
}

/// Whether `path` is in the pin as an empty regular file — not executable, not a link — by the
/// bytes the pin hashed, so the disk is not read a second time and cannot change in between.
fn empty_plain_in_pin(tree: &PinnedTree, path: &str) -> bool {
    let empty = blake3::hash(b"");
    tree.entries
        .binary_search_by(|(p, _, _)| p.as_slice().cmp(path.as_bytes()))
        .ok()
        .and_then(|i| tree.entries.get(i))
        .is_some_and(|(_, kind, digest)| {
            *kind == PinKind::File && digest.as_slice() == empty.as_bytes().as_slice()
        })
}

/// Which of `paths` commit `head`'s tree has no entry at, asked in `repo` over objects copied from
/// `source` by their own hashes: the commit, its tree, and the tree of each directory a path is in.
/// A path is answered absent only when that lookup succeeded and named nothing there: anything
/// that could not be read — an object missing or forged, which `index-pack` names by its true hash
/// — leaves the path tracked, and so shown as a change.
///
/// # Errors
/// The audit's refusal, or git failing to run.
fn absent_at_head(
    repo: &DiffRepo,
    source: &Path,
    head: &str,
    paths: &[String],
    sha256: bool,
) -> Result<Vec<String>> {
    if !is_oid(head) {
        return Ok(Vec::new());
    }
    let mut ids = vec![head.to_owned()];
    match object_id(source, &format!("{head}^{{tree}}"))? {
        Some(tree) => ids.push(tree),
        None => return Ok(Vec::new()),
    }
    let dirs: BTreeSet<&str> = paths
        .iter()
        .filter_map(|p| p.rsplit_once('/').map(|(d, _)| d))
        .collect();
    for dir in dirs {
        if let Some(id) = object_id(source, &format!("{head}:{dir}"))? {
            ids.push(id);
        }
    }
    if !pack_into(repo, source, id_list(&ids), sha256)? || !has_commit(repo, head, sha256)? {
        return Ok(Vec::new());
    }
    let mut args = vec!["ls-tree", "-z", "--name-only", head, "--"];
    args.extend(paths.iter().map(String::as_str));
    let ls = repo
        .cmd(&args, sha256)?
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("running `git ls-tree`")?;
    if !ls.status.success() {
        return Ok(Vec::new());
    }
    let named: BTreeSet<&[u8]> = ls
        .stdout
        .split(|b| *b == 0)
        .filter(|n| !n.is_empty())
        .collect();
    Ok(paths
        .iter()
        .filter(|p| !named.contains(p.as_bytes()))
        .cloned()
        .collect())
}

/// The files the tree at `dir` changes against `base` — the tree a run request's pin covers (every
/// path the repository's own `.gitignore` files do not ignore, tracked or not), read as
/// [`super::tree_diff`] reads it — each with its status, renames found. With `fork`, `base` is the
/// verified tip and the files are diffed against where the checkout's `HEAD` left it
/// ([`CodeChanges::tip`] is then `base`, and [`CodeChanges::base`] the fork point).
///
/// An added path is held out of [`CodeChanges::files`] and listed in [`CodeChanges::masks`] exactly
/// when it is one of the sandbox's mask placeholders: an empty regular file in the pin, at one of
/// [`SANDBOX_MASKS`]' paths, absent from the checkout's own `HEAD` tree (read from objects copied by
/// hash). Anything with content, executable, a link, committed, or at another path is a change.
///
/// `objects_from` is searched after the repository itself for the base's objects (the clean clone
/// the base came from). `Ok(None)` when `dir` is in no repository whose top level is inside
/// `within` ([`contained_top`]).
///
/// # Errors
/// `base` not a full object id; `dir` outside `within`; the pin's refusals; a top level that moved
/// between the bound's check and the pin; a base whose objects no source holds; a `HEAD`
/// that shares no history with the tip; the audit's refusal; git failing.
pub fn code_changes(
    dir: &Path,
    within: &Path,
    base: &str,
    fork: bool,
    objects_from: &[PathBuf],
) -> Result<Option<CodeChanges>> {
    anyhow::ensure!(
        is_oid(base),
        "`{base}` is not a full object id: the base is a commit the host verified, never a name"
    );
    let Some(top) = contained_top(dir, within)? else {
        return Ok(None);
    };
    let Some(tree) = pin_tree(dir)? else {
        return Ok(None);
    };
    // The pin found its top by discovery again: held to the one the bound was checked against.
    anyhow::ensure!(
        fs::canonicalize(&tree.top).ok().as_deref() == Some(top.as_path()),
        "the repository containing {} moved while it was read: {} was checked, {} was pinned",
        dir.display(),
        top.display(),
        tree.top.display()
    );
    let sha256 = base.len() == 64;
    let repo = DiffRepo::new(sha256)?;
    let mut sources = vec![tree.top.clone()];
    sources.extend(objects_from.iter().cloned());
    let (tip, base) = if fork {
        let point = fork_point(&repo, &sources, base, &tree.pin.head, sha256)?;
        (Some(base.to_owned()), point)
    } else {
        (None, base.to_owned())
    };
    import_base_from(&repo, &sources, &base, sha256)?;
    import_pinned(&repo, &tree, sha256)?;
    // Held out before the lists are cut, so the cap counts real changes.
    let held_out = untracked_placeholders(&repo, &tree, sha256)?;
    let PinnedNames {
        files: plain,
        files_truncated,
        outside,
        outside_paths,
    } = pinned_names(&repo, &tree, &base, sha256, &held_out)?;

    // Read again with renames found, every path outside the pin left out of it: such a path, shown
    // `D` there, could otherwise be paired with an added file and shown renamed.
    let mut args = vec!["diff"];
    args.extend_from_slice(&DIFF_COMMON);
    args.extend_from_slice(&["--name-status", "-z", "-M", &base, "refs/jkb/pinned"]);
    if !outside.is_empty() {
        args.extend_from_slice(&["--", "."]);
        args.extend(outside.iter().map(String::as_str));
    }
    let names = repo
        .cmd(&args, sha256)?
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("running `git diff --name-status -M`")?;
    let (names, cut) = read_capped(names, NAMES_MAX_BYTES)?;
    let (records, renames_truncated) = parse_name_status_renames(&names, cut);
    let mut files: Vec<CodeChange> = Vec::new();
    for (status, paths) in records {
        // A path outside the pin that is not UTF-8 could not be excluded by pathspec above.
        if paths.iter().any(|p| outside_paths.contains(*p)) {
            continue;
        }
        let status = String::from_utf8_lossy(status);
        let letter: String = status.chars().take(1).collect();
        let (old_path, path) = match paths.as_slice() {
            [old, new] => (
                Some(String::from_utf8_lossy(old).into_owned()),
                String::from_utf8_lossy(new).into_owned(),
            ),
            [one] => (None, String::from_utf8_lossy(one).into_owned()),
            _ => continue,
        };
        files.push(CodeChange {
            status: letter,
            path,
            old_path,
        });
    }
    files.extend(
        plain
            .into_iter()
            .filter(|(s, _)| s == IGNORED_STATUS)
            .map(|(status, path)| CodeChange {
                status,
                path,
                old_path: None,
            }),
    );
    let masks = take_masks(&mut files, &held_out);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut files_truncated = files_truncated || renames_truncated;
    if files.len() > MAX_DIFF_FILES {
        files.truncate(MAX_DIFF_FILES);
        files_truncated = true;
    }
    Ok(Some(CodeChanges {
        top: tree.top,
        pin: tree.pin,
        tip,
        base,
        files,
        files_truncated,
        masks,
    }))
}

/// One record of `git diff --name-status -z -M`: its status and its one path, or for a rename or a
/// copy (`R<score>`, `C<score>`) its two, old then new.
type RenameRecord<'a> = (&'a [u8], Vec<&'a [u8]>);

/// `--name-status -z -M` output as records, and whether the list is incomplete: when the read was
/// `cut` at its cap, everything after the last whole record is dropped (as
/// [`super::parse_name_status`]).
fn parse_name_status_renames(names: &[u8], cut: bool) -> (Vec<RenameRecord<'_>>, bool) {
    let whole = if cut {
        names
            .iter()
            .rposition(|b| *b == 0)
            .map_or(&names[..0], |at| &names[..at])
    } else {
        names
    };
    let mut fields = whole.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut records = Vec::new();
    while let Some(status) = fields.next() {
        let wanted = if matches!(status.first(), Some(b'R' | b'C')) {
            2
        } else {
            1
        };
        let paths: Vec<&[u8]> = fields.by_ref().take(wanted).collect();
        if paths.len() < wanted {
            break;
        }
        records.push((status, paths));
    }
    (records, cut)
}

/// Where `head` left `tip`'s history: their merge base, computed in `repo` over commits copied in by
/// their own hashes — every commit reachable from `tip`, from the first of `sources` holding it, and
/// every commit reachable from `head`, from the request repository (`sources[0]`). The answer is a
/// commit of `tip`'s genuine history, whatever the request repository's refs, grafts or replace refs
/// say: a commit only exists in `repo` under the name its bytes hash to, and its parents are named in
/// those bytes.
fn fork_point(
    repo: &DiffRepo,
    sources: &[PathBuf],
    tip: &str,
    head: &str,
    sha256: bool,
) -> Result<String> {
    anyhow::ensure!(
        is_oid(head),
        "the checkout's HEAD `{head}` is not an object id"
    );
    let mut have_tip = false;
    for source in sources {
        if import_listed(repo, source, &["rev-list", tip], sha256)?
            && has_commit(repo, tip, sha256)?
        {
            have_tip = true;
            break;
        }
    }
    anyhow::ensure!(
        have_tip,
        "the base {tip} is not in {} (or its history does not match its names): fetch it on the host",
        sources
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let request = sources.first().context("no request repository")?;
    anyhow::ensure!(
        import_listed(repo, request, &["rev-list", head], sha256)?
            && has_commit(repo, head, sha256)?,
        "the history of HEAD ({head}) could not be read from {}",
        request.display()
    );
    let out = repo
        .cmd(&["merge-base", tip, head], sha256)?
        .stdin(Stdio::null())
        .output()
        .context("running `git merge-base`")?;
    let point = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    anyhow::ensure!(
        out.status.success() && is_oid(&point),
        "HEAD ({head}) shares no history with the base {tip}: there is no point it left it"
    );
    Ok(point)
}

// ---- one file's two sides -----------------------------------------------------------------------

/// One side of a file, as the Code tab is handed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Side {
    /// UTF-8 text with no NUL byte.
    Text { text: String, size: u64 },
    /// Not text: named as such, never drawn.
    Binary { size: u64 },
    /// Larger than the cap asked for: named as such, never read.
    TooLarge { size: u64 },
    /// A symbolic link: its target, never followed.
    Link { target: String },
    /// Nothing at that path.
    Absent,
    /// A directory, a submodule, a FIFO, a device — or a path that leads through a link.
    Other,
}

/// What [`code_file`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeFile {
    pub top: PathBuf,
    /// The commit the old side was read from, when one was asked for.
    pub base: Option<String>,
    /// The base's side (`old_path`, else `path`), when a base was asked for.
    pub old: Option<Side>,
    /// The work tree's side.
    pub new: Side,
}

/// The two sides of one file of the checkout containing `dir`: `path` in the work tree now, and —
/// with `base` — `old_path` (a rename's source), else `path`, in that commit. Each side is at most
/// `max` bytes, or [`Side::TooLarge`]. Paths are relative to the top level, `/`-separated, with no
/// empty, `.` or `..` component. `Ok(None)` when `dir` is in no repository whose top level is
/// inside `within` ([`contained_top`]).
///
/// The work tree's side is opened a component at a time from the top, never following a link
/// (`openat` with `O_NOFOLLOW`), so a link anywhere along the path — to `~/.ssh`, say — leads
/// nowhere: a link at the end is shown as its target, one before it as [`Side::Other`].
///
/// # Errors
/// A malformed path or base; `dir` outside `within`; an unreadable top level; no source holding the base's objects; the
/// audit's refusal; git failing.
pub fn code_file(
    dir: &Path,
    within: &Path,
    path: &str,
    old_path: Option<&str>,
    base: Option<&str>,
    objects_from: &[PathBuf],
    max: usize,
) -> Result<Option<CodeFile>> {
    let parts = rel_parts(path)?;
    if let Some(old) = old_path {
        rel_parts(old)?;
    }
    if let Some(b) = base {
        anyhow::ensure!(
            is_oid(b),
            "`{b}` is not a full object id: the base is a commit the host verified, never a name"
        );
    }
    let Some(top) = contained_top(dir, within)? else {
        return Ok(None);
    };
    let new = work_side(&top, &parts, max)?;
    let old = match base {
        None => None,
        Some(b) => {
            let mut sources = vec![top.clone()];
            sources.extend(objects_from.iter().cloned());
            Some(base_side(&sources, b, old_path.unwrap_or(path), max)?)
        }
    };
    Ok(Some(CodeFile {
        top,
        base: base.map(str::to_owned),
        old,
        new,
    }))
}

/// `path`'s components, refused unless it is relative, `/`-separated, and every component a name.
fn rel_parts(path: &str) -> Result<Vec<&str>> {
    let parts: Vec<&str> = path.split('/').collect();
    anyhow::ensure!(
        !path.is_empty()
            && !path.contains('\0')
            && parts.iter().all(|p| !p.is_empty() && *p != "." && *p != ".."),
        "{path:?} is not a path inside the checkout: relative, `/`-separated, with no empty, `.` or \
         `..` component"
    );
    Ok(parts)
}

/// Text when it is UTF-8 with no NUL byte, else binary.
fn classify(bytes: Vec<u8>, size: u64) -> Side {
    if bytes.contains(&0) {
        return Side::Binary { size };
    }
    match String::from_utf8(bytes) {
        Ok(text) => Side::Text { text, size },
        Err(_) => Side::Binary { size },
    }
}

/// The most bytes of a link's target shown.
const LINK_MAX: usize = 4096;

/// `parts` under `top` in the work tree, opened a directory at a time with `O_NOFOLLOW`.
fn work_side(top: &Path, parts: &[&str], max: usize) -> Result<Side> {
    use rustix::fs::{openat, statat, AtFlags, FileType, Mode, OFlags};
    use rustix::io::Errno;
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut at = rustix::fs::open(top, dir_flags, Mode::empty())
        .with_context(|| format!("opening {}", top.display()))?;
    let (last, dirs) = parts.split_last().context("an empty path")?;
    for part in dirs {
        match openat(&at, *part, dir_flags, Mode::empty()) {
            Ok(fd) => at = fd,
            Err(Errno::NOENT) => return Ok(Side::Absent),
            // A link (`ELOOP`, or `ENOTDIR` with `O_DIRECTORY`), or not a directory at all.
            Err(Errno::LOOP | Errno::NOTDIR) => return Ok(Side::Other),
            Err(e) => {
                return Err(e).with_context(|| format!("opening {part:?} under {}", top.display()))
            }
        }
    }
    let st = match statat(&at, *last, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(Errno::NOENT) => return Ok(Side::Absent),
        Err(e) => return Err(e).with_context(|| format!("reading {last:?}")),
    };
    match FileType::from_raw_mode(st.st_mode) {
        FileType::Symlink => {
            return Ok(match rustix::fs::readlinkat(&at, *last, Vec::new()) {
                Ok(target) => {
                    let mut bytes = target.into_bytes();
                    bytes.truncate(LINK_MAX);
                    Side::Link {
                        target: String::from_utf8_lossy(&bytes).into_owned(),
                    }
                }
                Err(_) => Side::Other,
            })
        }
        FileType::RegularFile => {}
        _ => return Ok(Side::Other),
    }
    // Opened only once it was seen to be a regular file, and held to it after: nothing swapped in
    // between (a FIFO, a link) is read.
    let fd = match openat(
        &at,
        *last,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(Side::Absent),
        Err(Errno::LOOP) => return Ok(Side::Other),
        Err(e) => return Err(e).with_context(|| format!("opening {last:?}")),
    };
    let mut file = fs::File::from(fd);
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(Side::Other);
    }
    let size = meta.len();
    let cap = u64::try_from(max).unwrap_or(u64::MAX);
    if size > cap {
        return Ok(Side::TooLarge { size });
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(&mut file, cap.saturating_add(1)),
        &mut bytes,
    )?;
    if bytes.len() > max {
        return Ok(Side::TooLarge {
            size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        });
    }
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    Ok(classify(bytes, size))
}

/// `path` in commit `base`, read in a throwaway repository: the commit, its tree, each tree on the
/// way down and the entry itself are copied from the first of `sources` that holds them, each named
/// there by its own hash, and the entry is then looked up there — so what the source's own lookup
/// said is never what is shown.
fn base_side(sources: &[PathBuf], base: &str, path: &str, max: usize) -> Result<Side> {
    let sha256 = base.len() == 64;
    let parts = rel_parts(path)?;
    let repo = DiffRepo::new(sha256)?;
    for source in sources {
        let mut ids = vec![base.to_owned()];
        if let Some(tree) = object_id(source, &format!("{base}^{{tree}}"))? {
            ids.push(tree);
            for k in 1..=parts.len() {
                match object_id(source, &format!("{base}:{}", parts[..k].join("/")))? {
                    Some(id) => ids.push(id),
                    None => break,
                }
            }
        }
        // The last id may be a submodule's commit, which this repository does not hold: the entry's
        // mode says what it is, and nothing of it is read.
        let packed = pack_into(&repo, source, id_list(&ids), sha256)?
            || (ids.len() > 2 && pack_into(&repo, source, id_list(&ids[..ids.len() - 1]), sha256)?);
        if !packed {
            continue;
        }
        if let Some(side) = entry_side(&repo, base, path, max, sha256)? {
            return Ok(side);
        }
    }
    anyhow::bail!(
        "the base {base} is not in {} (or its objects do not match their names): fetch it on the \
         host",
        sources
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn id_list(ids: &[String]) -> Vec<u8> {
    let mut list = ids.join("\n");
    list.push('\n');
    list.into_bytes()
}

/// The object `spec` names in `source` (replace refs off), or `None`. Untrusted: only a name to
/// copy by, which the throwaway repository then holds to the object's own hash.
fn object_id(source: &Path, spec: &str) -> Result<Option<String>> {
    let args = ["rev-parse", "--verify", "--quiet", spec];
    checked(source, &args)?;
    let out = git_cmd(source, &args)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("running `git rev-parse`")?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok((out.status.success() && is_oid(&id)).then_some(id))
}

/// `path`'s entry in `base`, looked up in `repo`. `None` when `repo` lacks an object the lookup
/// needs (ask the next source); [`Side::Absent`] when the base's genuine trees have no such entry.
fn entry_side(
    repo: &DiffRepo,
    base: &str,
    path: &str,
    max: usize,
    sha256: bool,
) -> Result<Option<Side>> {
    let ls = repo
        .cmd(&["ls-tree", "-z", base, "--", path], sha256)?
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("running `git ls-tree`")?;
    if !ls.status.success() {
        return Ok(None);
    }
    // `<mode> <type> <id>\t<path>`, NUL-ended.
    let entry = ls.stdout.split(|b| *b == 0).find_map(|rec| {
        let tab = rec.iter().position(|b| *b == b'\t')?;
        (&rec[tab + 1..] == path.as_bytes())
            .then(|| String::from_utf8_lossy(&rec[..tab]).into_owned())
    });
    let Some(entry) = entry else {
        return Ok(Some(Side::Absent));
    };
    let mut fields = entry.split(' ');
    let (Some(mode), Some(kind), Some(id)) = (fields.next(), fields.next(), fields.next()) else {
        return Ok(Some(Side::Other));
    };
    if kind != "blob" || !is_oid(id) {
        return Ok(Some(Side::Other));
    }
    let blob = |cap: usize| -> Result<Option<Vec<u8>>> {
        let out = repo
            .cmd(&["cat-file", "blob", id], sha256)?
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .context("running `git cat-file`")?;
        let mut bytes = out.stdout;
        bytes.truncate(cap);
        Ok(out.status.success().then_some(bytes))
    };
    if mode == "120000" {
        return Ok(blob(LINK_MAX)?.map(|t| Side::Link {
            target: String::from_utf8_lossy(&t).into_owned(),
        }));
    }
    let sized = repo
        .cmd(&["cat-file", "-s", id], sha256)?
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("running `git cat-file -s`")?;
    let Some(size) = sized
        .status
        .success()
        .then(|| {
            String::from_utf8_lossy(&sized.stdout)
                .trim()
                .parse::<u64>()
                .ok()
        })
        .flatten()
    else {
        return Ok(None);
    };
    if size > u64::try_from(max).unwrap_or(u64::MAX) {
        return Ok(Some(Side::TooLarge { size }));
    }
    Ok(blob(max)?.map(|bytes| classify(bytes, size)))
}

// ---- staging branches ---------------------------------------------------------------------------

/// The trunk a branch is judged against: its name, and the ref read (`origin/<name>` when that
/// exists — what a pull request merged into — else the local branch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchTrunk {
    pub name: String,
    pub reference: String,
}

/// Where a branch exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchExists {
    Local,
    Remote,
    Both,
    None,
    /// The refs could not be read.
    Unknown,
}

impl BranchExists {
    /// Its wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
            Self::Both => "both",
            Self::None => "none",
            Self::Unknown => "unknown",
        }
    }
}

/// How a branch's work reached trunk, as the repository tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeEvidence {
    /// A commit on trunk's first-parent line brought the branch's tip in through a non-first parent.
    MergeCommit,
    /// No such commit, but merging the tip into trunk would change nothing: a squash merge.
    Content,
    /// The tip is on trunk's first-parent line itself: a fast-forward merge, or a branch freshly cut
    /// there. The repository cannot tell them apart; the records do.
    AtTrunk,
    /// Neither: it has commits trunk lacks.
    None,
    /// It could not be read.
    Unknown,
}

impl MergeEvidence {
    /// Its wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MergeCommit => "merge_commit",
            Self::Content => "content",
            Self::AtTrunk => "at_trunk",
            Self::None => "none",
            Self::Unknown => "unknown",
        }
    }
}

/// Whether, and how, a branch is merged into trunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchMerged {
    pub evidence: MergeEvidence,
    /// The merge commit, for [`MergeEvidence::MergeCommit`].
    pub commit: Option<String>,
    /// The pull request the merge commit's subject names, only when it names this branch.
    pub pr: Option<i64>,
    /// Why it is unknown.
    pub reason: Option<String>,
}

/// A branch's pull request, as GitHub tells it (`--prs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchPr {
    /// The newest pull request headed by the branch; `None` with [`BranchPr::state`] `unknown`.
    pub number: Option<i64>,
    /// `open`, `merged`, `closed`, or `unknown` (with the reason).
    pub state: String,
    pub reason: Option<String>,
}

/// Whether a branch shares history with trunk: `git merge-base <trunk> <tip>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchHistory {
    /// They have a common commit.
    Shared,
    /// They have none: the branch was cut on a history trunk no longer has (a repository given a
    /// fresh root), so nothing on it can merge, and no count against trunk means anything.
    Unrelated,
    /// It could not be read, or there is no tip or trunk to ask with.
    Unknown,
}

impl BranchHistory {
    /// Its wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Unrelated => "unrelated",
            Self::Unknown => "unknown",
        }
    }
}

/// One branch's facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchFacts {
    pub name: String,
    pub local: Option<String>,
    pub remote: Option<String>,
    pub exists: BranchExists,
    /// Commits whose patch is not on trunk (cherry semantics), from the local tip when there is one;
    /// `None` when unread, and when the branch shares no history with trunk ([`Self::history`]).
    pub ahead: Option<u64>,
    /// Whether it shares history with trunk.
    pub history: BranchHistory,
    /// Commits the local tip has that the remote copy lacks (all it adds to trunk when there is no
    /// remote copy); `None` with no local tip, or when it could not be read.
    pub unpushed: Option<u64>,
    pub merged: BranchMerged,
    /// `None` when not asked, or when no pull request is known.
    pub pr: Option<BranchPr>,
}

/// `jkb code branches`' answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeBranches {
    pub top: PathBuf,
    /// `None` when the repository has no trunk this can name.
    pub trunk: Option<BranchTrunk>,
    pub branches: Vec<BranchFacts>,
}

/// The most branches one read answers for: a session's land targets and its checkout's branch.
pub const MAX_BRANCHES: usize = 64;

/// What [`code_branches`] asks GitHub, per branch (`--prs`): the newest pull request headed by it,
/// or why it could not be asked. A seam, so the rules are tested without `gh`.
pub type PrLookup<'a> = &'a dyn Fn(&Path, &str) -> Result<Option<(i64, String)>, String>;

/// The facts of `branches` in the repository containing `dir` (held to `within`, [`contained_top`]):
/// where each exists, how far ahead of trunk it is, whether it is merged and by what evidence, and —
/// with `prs` — its newest pull request (the Work tab design, "Repository facts").
///
/// Every git read runs audited, hooks-off and with replace refs and grafts off
/// ([`super::git_cmd_unreplaced`]); a read that fails degrades its field to unknown, never to "no".
/// `Ok(None)` when `dir` is in no repository inside `within`.
///
/// # Errors
/// More than [`MAX_BRANCHES`] branches, or one that is not a branch name; `dir` outside `within`;
/// the audit's refusal; git failing to run.
pub fn code_branches(
    dir: &Path,
    within: &Path,
    branches: &[String],
    prs: Option<PrLookup<'_>>,
) -> Result<Option<CodeBranches>> {
    anyhow::ensure!(
        branches.len() <= MAX_BRANCHES,
        "at most {MAX_BRANCHES} branches are read at once"
    );
    for b in branches {
        if let Some(why) = jkb_types::ref_problem(b) {
            anyhow::bail!("{why}");
        }
        anyhow::ensure!(
            !b.starts_with("refs/") && !b.contains(".."),
            "`{b}` is not a branch name"
        );
    }
    let Some(top) = contained_top(dir, within)? else {
        return Ok(None);
    };
    let trunk = super::trunk(&top)?.map(|reference| BranchTrunk {
        name: reference
            .strip_prefix("origin/")
            .unwrap_or(&reference)
            .to_owned(),
        reference,
    });
    let refs = branch_tips(&top);
    let mut out = Vec::with_capacity(branches.len());
    for name in branches {
        let mut facts = one_branch(&top, trunk.as_ref(), refs.as_ref(), name)?;
        if let Some(lookup) = prs {
            facts.pr = pr_of(&top, &facts, lookup);
        }
        out.push(facts);
    }
    Ok(Some(CodeBranches {
        top,
        trunk,
        branches: out,
    }))
}

/// Every local and `origin/` branch's tip, by full ref name; `None` when they cannot be read.
fn branch_tips(top: &Path) -> Option<BTreeMap<String, String>> {
    let text = super::git_by(
        super::git_cmd_unreplaced,
        top,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads",
            "refs/remotes/origin",
        ],
    )
    .ok()
    .flatten()?;
    Some(
        text.lines()
            .filter_map(|l| l.rsplit_once(' '))
            .map(|(r, o)| (r.to_owned(), o.to_owned()))
            .collect(),
    )
}

/// One history read ([`super::git_cmd_unreplaced`]): trimmed stdout, `None` on any failure.
fn read(top: &Path, args: &[&str]) -> Result<Option<String>> {
    super::git_by(super::git_cmd_unreplaced, top, args)
}

fn count(top: &Path, args: &[&str]) -> Result<Option<u64>> {
    Ok(read(top, args)?.and_then(|s| s.parse().ok()))
}

/// How `tip` entered `trunk`'s history, when it is in it: the commit on trunk's first-parent line
/// that brought it in — a merge, through a non-first parent ([`Entered::Merge`]), or `tip` itself on
/// the line ([`Entered::Line`]). `Ok(None)` when trunk does not contain `tip`, or when it could not be
/// read.
fn entered(top: &Path, trunk: &str, tip: &str) -> Result<Option<Entered>> {
    // Whether trunk contains the tip at all.
    match count(top, &["rev-list", "--count", tip, "--not", trunk])? {
        Some(0) => {}
        _ => return Ok(None),
    }
    // The commits descending from the tip that trunk holds: the first-parent commit that brought the
    // tip in is the oldest of them on the line whose first parent is not one of them.
    let Some(desc) = read(
        top,
        &["rev-list", "--ancestry-path", &format!("{tip}..{trunk}")],
    )?
    else {
        return Ok(None);
    };
    let desc: BTreeSet<&str> = desc.lines().collect();
    let Some(line) = read(
        top,
        &[
            "rev-list",
            "--first-parent",
            "--parents",
            trunk,
            "--not",
            tip,
        ],
    )?
    else {
        return Ok(None);
    };
    let mut brought = None;
    for l in line.lines() {
        let mut ids = l.split(' ');
        let (Some(c), first) = (ids.next(), ids.next()) else {
            continue;
        };
        if !desc.contains(c) {
            break;
        }
        let first_in = first.is_some_and(|p| p == tip || desc.contains(p));
        brought = Some(if first_in { None } else { Some(c.to_owned()) });
        if !first_in {
            break;
        }
    }
    Ok(Some(match brought.flatten() {
        Some(merge) => Entered::Merge(merge),
        // Trunk is the tip, or every commit after it on the line descends from it through its first
        // parent: the tip is on the line.
        None => Entered::Line,
    }))
}

enum Entered {
    Merge(String),
    Line,
}

/// The pull request a GitHub merge commit's subject names — "Merge pull request #84 from
/// owner/branch" — only when that branch is `name`.
fn pr_in_subject(subject: &str, name: &str) -> Option<i64> {
    let rest = subject.strip_prefix("Merge pull request #")?;
    let (number, rest) = rest.split_once(' ')?;
    let from = rest.strip_prefix("from ")?;
    let head = from.split_whitespace().next()?;
    let (_, branch) = head.split_once('/')?;
    (branch == name).then(|| number.parse().ok()).flatten()
}

fn unknown(reason: impl Into<String>) -> BranchMerged {
    BranchMerged {
        evidence: MergeEvidence::Unknown,
        commit: None,
        pr: None,
        reason: Some(reason.into()),
    }
}

fn merged(evidence: MergeEvidence) -> BranchMerged {
    BranchMerged {
        evidence,
        commit: None,
        pr: None,
        reason: None,
    }
}

fn one_branch(
    top: &Path,
    trunk: Option<&BranchTrunk>,
    refs: Option<&BTreeMap<String, String>>,
    name: &str,
) -> Result<BranchFacts> {
    let mut facts = BranchFacts {
        name: name.to_owned(),
        local: None,
        remote: None,
        exists: BranchExists::Unknown,
        ahead: None,
        history: BranchHistory::Unknown,
        unpushed: None,
        merged: unknown("the branch's refs could not be read"),
        pr: None,
    };
    let Some(refs) = refs else {
        return Ok(facts);
    };
    facts.local = refs.get(&format!("refs/heads/{name}")).cloned();
    facts.remote = refs.get(&format!("refs/remotes/origin/{name}")).cloned();
    facts.exists = match (&facts.local, &facts.remote) {
        (Some(_), Some(_)) => BranchExists::Both,
        (Some(_), None) => BranchExists::Local,
        (None, Some(_)) => BranchExists::Remote,
        (None, None) => BranchExists::None,
    };
    let Some(tip) = facts.local.clone().or_else(|| facts.remote.clone()) else {
        facts.merged = merged(MergeEvidence::None);
        return Ok(facts);
    };
    let Some(trunk) = trunk else {
        facts.merged = unknown("the repository has no trunk to judge against");
        return Ok(facts);
    };
    let t = trunk.reference.as_str();
    // Asked first: a branch on another root has no count against trunk and no merge to probe for, so
    // neither is read. Strict, so a failed read is unknown and never "unrelated".
    facts.history = match super::merge_base_strict_by(super::git_cmd_unreplaced, top, t, &tip) {
        Ok(Some(_)) => BranchHistory::Shared,
        Ok(None) => BranchHistory::Unrelated,
        Err(_) => BranchHistory::Unknown,
    };
    if facts.history == BranchHistory::Unrelated {
        facts.unpushed = match (&facts.local, &facts.remote) {
            (Some(l), Some(r)) => count(top, &["rev-list", "--count", l, "--not", r])?,
            _ => None,
        };
        facts.merged = merged(MergeEvidence::None);
        return Ok(facts);
    }
    facts.ahead = count(
        top,
        &[
            "rev-list",
            "--count",
            "--right-only",
            "--cherry-pick",
            "--no-merges",
            &format!("{t}...{tip}"),
        ],
    )?;
    facts.unpushed = match (&facts.local, &facts.remote) {
        (Some(l), Some(r)) => count(top, &["rev-list", "--count", l, "--not", r])?,
        (Some(l), None) => count(top, &["rev-list", "--count", l, "--not", t])?,
        (None, _) => None,
    };
    facts.merged = merge_state(top, t, &facts, &tip, name)?;
    Ok(facts)
}

/// [`BranchFacts::merged`]: a merge commit that brought the local tip in — or the remote tip, when
/// the local one adds nothing trunk lacks (a local commit past the merged tip whose patch is already
/// on trunk); the tip on trunk's first-parent line; else the squash-safe content probe.
fn merge_state(
    top: &Path,
    trunk: &str,
    facts: &BranchFacts,
    tip: &str,
    name: &str,
) -> Result<BranchMerged> {
    let mut tips = vec![tip.to_owned()];
    if let Some(r) = &facts.remote {
        if r != tip && facts.ahead == Some(0) {
            tips.push(r.clone());
        }
    }
    let mut on_line = false;
    for (i, candidate) in tips.iter().enumerate() {
        match entered(top, trunk, candidate)? {
            Some(Entered::Merge(commit)) => {
                let subject = read(top, &["rev-list", "--no-walk", "--format=%s", &commit])?;
                let pr = subject
                    .as_deref()
                    .and_then(|s| s.lines().nth(1))
                    .and_then(|s| pr_in_subject(s, name));
                return Ok(BranchMerged {
                    evidence: MergeEvidence::MergeCommit,
                    commit: Some(commit),
                    pr,
                    reason: None,
                });
            }
            Some(Entered::Line) if i == 0 => on_line = true,
            _ => {}
        }
    }
    if on_line {
        return Ok(merged(MergeEvidence::AtTrunk));
    }
    let Some(tree) = read(top, &["merge-tree", "--write-tree", trunk, tip])? else {
        // `merge-tree` exits non-zero on a conflict, which is an answer: merging would change things.
        return Ok(match facts.ahead {
            Some(n) if n > 0 => merged(MergeEvidence::None),
            _ => unknown("whether merging it would change trunk could not be read"),
        });
    };
    let Some(trunk_tree) = read(
        top,
        &["rev-parse", "--verify", &format!("{trunk}^{{tree}}")],
    )?
    else {
        return Ok(unknown("trunk's tree could not be read"));
    };
    if tree.lines().next() == Some(trunk_tree.as_str()) {
        return Ok(merged(MergeEvidence::Content));
    }
    Ok(merged(MergeEvidence::None))
}

/// The branch's pull request, asked of GitHub only when it is pushed and no merge commit already
/// shows it merged.
fn pr_of(top: &Path, facts: &BranchFacts, lookup: PrLookup<'_>) -> Option<BranchPr> {
    if facts.remote.is_none() || facts.merged.evidence == MergeEvidence::MergeCommit {
        return None;
    }
    match lookup(top, &facts.name) {
        Ok(None) => None,
        Ok(Some((number, state))) => {
            let state = match state.as_str() {
                "OPEN" => "open",
                "MERGED" => "merged",
                "CLOSED" => "closed",
                _ => "unknown",
            };
            Some(BranchPr {
                number: Some(number),
                state: state.to_owned(),
                reason: (state == "unknown").then(|| {
                    format!("pull request #{number} is in a state this build does not recognize")
                }),
            })
        }
        Err(reason) => Some(BranchPr {
            number: None,
            state: "unknown".to_owned(),
            reason: Some(reason),
        }),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "code/branches_tests.rs"]
mod branches_tests;
