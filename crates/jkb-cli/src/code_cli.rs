//! `jkb code`: what Code Factory's Code tab reads of git, on the host (the Code tab design). Each
//! verb is git and the files themselves, opens no database and reaches no daemon, in any mode —
//! like `jkb exec diff` — and reads git only through [`crate::gitrepo`]'s audited, hooks-off git, so
//! the app never runs a `git` of its own against a repository the container can write.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use clap::Subcommand;

use crate::gitrepo::{CodeBranches, CodeChanges, CodeFile, CodeWorktree, Side};

/// `jkb code file`'s default cap on each side: 1 MiB.
pub const FILE_MAX_BYTES: usize = 1024 * 1024;

/// `jkb code …`.
#[derive(Debug, Subcommand)]
pub enum CodeCmd {
    /// The worktrees of the repository containing a directory, its main checkout first. With
    /// `--base`, each is marked landed when its HEAD is in that verified commit's history. With
    /// `--json`, one object: `{dir, worktrees: [{path, head, branch, detached, bare, locked,
    /// prunable, landed}]}` (`landed` true, false, or null when not asked or not known), or `{dir,
    /// repo: null}`.
    Worktrees {
        /// A directory in the repository.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// The directory the read is held to: only a repository whose top level is `--dir` or an
        /// ancestor of it inside this one is read, and anything else is answered as no repository.
        /// Defaults to `--dir` itself, so `--dir` must then be the top level.
        #[arg(long)]
        within: Option<PathBuf>,
        /// A commit the host verified (`jkb exec base`): a full object id. Each worktree whose
        /// HEAD is in its history (asked over commits held to their own hashes) is landed.
        #[arg(long)]
        base: Option<String>,
        /// Another repository to copy the base's history from when the checkout's has none (the
        /// clean clone the base came from).
        #[arg(long)]
        objects_from: Vec<PathBuf>,
    },
    /// The files a checkout changes against a verified base commit (`jkb exec base`), each with its
    /// status — `A` added, `M` modified, `D` deleted, `R` renamed (with its old path), `C` copied,
    /// `T` type changed, `I` tracked by the base but ignored here — read as `jkb exec diff` reads the
    /// tree. The sandbox's mask placeholders (empty, untracked files the sandbox mounts over, at a
    /// fixed set of paths) are not changes: they are listed apart, in `masks`. With `--json`, one
    /// object: `{dir, top, pin, tip, base, files: [{status, path, old_path}], files_truncated,
    /// masks: [path]}`, `{dir, repo: null}`, or `{dir, refused: {reason, message}}`.
    Changes {
        /// The checkout.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// The directory the read is held to: only a repository whose top level is `--dir` or an
        /// ancestor of it inside this one is read, and anything else is answered as no repository.
        /// Defaults to `--dir` itself, so `--dir` must then be the top level.
        #[arg(long)]
        within: Option<PathBuf>,
        /// The base commit: a full object id the host verified.
        #[arg(long)]
        base: String,
        /// Diff against where the checkout's `HEAD` left the base's history (their merge base,
        /// computed over commits held to their own hashes), not the base itself: a branch's own
        /// changes. `tip` is then the base asked with, and `base` the fork point.
        #[arg(long)]
        fork: bool,
        /// Another repository to copy the base's objects from when the checkout's has none (the
        /// clean clone the base came from).
        #[arg(long)]
        objects_from: Vec<PathBuf>,
    },
    /// One file's two sides: the work tree's now, and with `--base` that commit's (`--old-path`
    /// for a rename's source). Neither follows a link. With `--json`, one object: `{dir, top, path,
    /// old_path, base, old, new}`, each side `{kind: text, text, size}`, `{kind: binary, size}`,
    /// `{kind: too_large, size}`, `{kind: link, target}`, `{kind: absent}` or `{kind: other}`; or
    /// `{dir, repo: null}`.
    File {
        /// The checkout.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// The directory the read is held to: only a repository whose top level is `--dir` or an
        /// ancestor of it inside this one is read, and anything else is answered as no repository.
        /// Defaults to `--dir` itself, so `--dir` must then be the top level.
        #[arg(long)]
        within: Option<PathBuf>,
        /// The file, relative to the checkout's top level.
        #[arg(long)]
        path: String,
        /// Where the base has it, when it was renamed.
        #[arg(long)]
        old_path: Option<String>,
        /// The commit to read the old side from: a full object id (`jkb code changes`' `base`).
        #[arg(long)]
        base: Option<String>,
        /// Another repository to copy the base's objects from.
        #[arg(long)]
        objects_from: Vec<PathBuf>,
        /// The most bytes of either side read; past it the side is `too_large`.
        #[arg(long, default_value_t = FILE_MAX_BYTES)]
        max: usize,
    },
    /// What the repository says of some branches, for the Work tab's staging branches: where each
    /// exists (local, `origin/`, both, none), its tips, the commits whose patch trunk lacks
    /// (`ahead`, cherry semantics), the commits not pushed, and whether it is merged into trunk with
    /// the evidence — `merge_commit` (with the pull request its subject names, when that is this
    /// branch), `content` (a squash merge: merging would change nothing), `at_trunk` (its tip is on
    /// trunk's first-parent line: fast-forwarded, or freshly cut — the records tell which) or
    /// `none`. Trunk is `origin/<trunk>` when present. A field that cannot be read is null or
    /// `unknown`, never "no". With `--prs`, each pushed branch not already shown merged by a merge
    /// commit also carries its newest pull request from `gh` (`unknown`, with the reason, when it
    /// cannot be asked). With `--json`, one object: `{dir, top, trunk: {name, ref} | null, branches:
    /// [{name, local, remote, exists, ahead, unpushed, merged: {evidence, commit, pr, reason}, pr:
    /// {number, state, reason} | null}]}`, or `{dir, repo: null}`.
    Branches {
        /// A directory in the repository.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// The directory the read is held to: only a repository whose top level is `--dir` or an
        /// ancestor of it inside this one is read, and anything else is answered as no repository.
        /// Defaults to `--dir` itself, so `--dir` must then be the top level.
        #[arg(long)]
        within: Option<PathBuf>,
        /// A branch to read, by its short name; repeat for more.
        #[arg(long)]
        branch: Vec<String>,
        /// Also ask GitHub (through `gh`) for each pushed branch's newest pull request.
        #[arg(long)]
        prs: bool,
    },
}

/// Run `cmd`, before any database or daemon is reached.
///
/// # Errors
/// An unreadable directory, a malformed base or path, a base whose objects no source holds, the
/// audit's refusal, or git failing. With `--json`, `changes`' identified refusal (the tree moved, or
/// cannot be pinned) is printed as one object before the command fails.
pub fn run(cmd: &CodeCmd, json: bool) -> Result<()> {
    match cmd {
        CodeCmd::Worktrees {
            dir,
            within,
            base,
            objects_from,
        } => worktrees(dir, within.as_deref(), base.as_deref(), objects_from, json),
        CodeCmd::Changes {
            dir,
            within,
            base,
            fork,
            objects_from,
        } => changes(dir, within.as_deref(), base, *fork, objects_from, json),
        CodeCmd::File {
            dir,
            within,
            path,
            old_path,
            base,
            objects_from,
            max,
        } => file(
            dir,
            within.as_deref(),
            path,
            old_path.as_deref(),
            base.as_deref(),
            objects_from,
            *max,
            json,
        ),
        CodeCmd::Branches {
            dir,
            within,
            branch,
            prs,
        } => branches(dir, within.as_deref(), branch, *prs, json),
    }
}

fn branches(
    dir: &Path,
    within: Option<&Path>,
    names: &[String],
    prs: bool,
    json: bool,
) -> Result<()> {
    let dir = resolve(dir)?;
    let within = within.unwrap_or(&dir);
    let lookup: crate::gitrepo::PrLookup<'_> = &crate::pr::newest_headed_by;
    let Some(read) = crate::gitrepo::code_branches(&dir, within, names, prs.then_some(lookup))?
    else {
        no_repo(&dir, within, json);
        return Ok(());
    };
    if json {
        println!("{}", branches_json(&dir, &read));
    } else {
        if let Some(t) = &read.trunk {
            println!("trunk {}", t.reference);
        }
        for b in &read.branches {
            let n = |v: Option<u64>| v.map_or_else(|| "?".to_owned(), |n| n.to_string());
            let pr = b.pr.as_ref().map_or_else(String::new, |p| {
                p.number.map_or_else(
                    || format!("  pr unknown: {}", p.reason.as_deref().unwrap_or("")),
                    |n| format!("  pr #{n} {}", p.state),
                )
            });
            println!(
                "{}\t{}\tahead {}\tunpushed {}\tmerged {}{pr}",
                b.name,
                b.exists.as_str(),
                n(b.ahead),
                n(b.unpushed),
                b.merged.evidence.as_str()
            );
        }
    }
    Ok(())
}

/// `jkb code branches --json`'s object.
fn branches_json(dir: &Path, read: &CodeBranches) -> serde_json::Value {
    let branches: Vec<serde_json::Value> = read
        .branches
        .iter()
        .map(|b| {
            serde_json::json!({
                "name": b.name, "local": b.local, "remote": b.remote, "exists": b.exists.as_str(),
                "ahead": b.ahead, "history": b.history.as_str(), "unpushed": b.unpushed,
                "merged": {
                    "evidence": b.merged.evidence.as_str(), "commit": b.merged.commit,
                    "pr": b.merged.pr, "reason": b.merged.reason,
                },
                "pr": b.pr.as_ref().map(|p| serde_json::json!({
                    "number": p.number, "state": p.state, "reason": p.reason,
                })),
            })
        })
        .collect();
    serde_json::json!({
        "dir": dir, "top": read.top,
        "trunk": read.trunk.as_ref().map(|t| serde_json::json!({ "name": t.name, "ref": t.reference })),
        "branches": branches,
    })
}

fn resolve(dir: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(dir).with_context(|| format!("resolving {}", dir.display()))
}

fn resolve_all(dirs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    dirs.iter()
        .map(std::fs::canonicalize)
        .collect::<std::io::Result<Vec<_>>>()
        .context("resolving --objects-from")
}

/// No repository whose top level is inside `within` contains `dir` — which does not say `dir` is in
/// no repository at all: one above the bound is never looked for.
fn no_repo(dir: &Path, within: &Path, json: bool) {
    if json {
        println!("{}", serde_json::json!({ "dir": dir, "repo": null }));
    } else {
        println!(
            "no repository whose top is within {} contains {}; pass --within to widen it",
            within.display(),
            dir.display()
        );
    }
}

fn worktrees(
    dir: &Path,
    within: Option<&Path>,
    base: Option<&str>,
    objects_from: &[PathBuf],
    json: bool,
) -> Result<()> {
    let dir = resolve(dir)?;
    let within = within.unwrap_or(&dir);
    let objects_from = resolve_all(objects_from)?;
    let Some(list) = crate::gitrepo::code_worktrees(&dir, within, base, &objects_from)? else {
        no_repo(&dir, within, json);
        return Ok(());
    };
    if json {
        println!("{}", worktrees_json(&dir, &list));
    } else {
        for w in &list {
            let what = w.branch.as_deref().map_or_else(
                || {
                    if w.bare {
                        "(bare)".to_owned()
                    } else {
                        "(detached)".to_owned()
                    }
                },
                str::to_owned,
            );
            let note = if w.prunable { "  [not found]" } else { "" };
            let landed = if w.landed == Some(true) {
                "  [landed]"
            } else {
                ""
            };
            println!("{}\t{what}{note}{landed}", w.path.display());
        }
    }
    Ok(())
}

fn changes(
    dir: &Path,
    within: Option<&Path>,
    base: &str,
    fork: bool,
    objects_from: &[PathBuf],
    json: bool,
) -> Result<()> {
    let dir = resolve(dir)?;
    let within = within.unwrap_or(&dir);
    let objects_from = resolve_all(objects_from)?;
    let c = match crate::gitrepo::code_changes(&dir, within, base, fork, &objects_from) {
        Ok(Some(c)) => c,
        Ok(None) => {
            no_repo(&dir, within, json);
            return Ok(());
        }
        Err(e) => {
            let reason = if crate::exec_cli::in_chain::<crate::gitrepo::TreeMoved>(&e) {
                Some("tree_changed")
            } else if crate::exec_cli::in_chain::<crate::gitrepo::NotPinnable>(&e) {
                Some("unpinnable")
            } else {
                None
            };
            if let (true, Some(r)) = (json, reason) {
                println!(
                    "{}",
                    serde_json::json!({ "dir": dir, "refused": { "reason": r, "message": format!("{e:#}") } })
                );
            }
            return Err(e);
        }
    };
    if json {
        println!("{}", changes_json(&dir, &c));
    } else {
        println!("base {}", c.base);
        for f in &c.files {
            match &f.old_path {
                Some(old) => println!("{}\t{old:?} -> {:?}", f.status, f.path),
                None => println!("{}\t{:?}", f.status, f.path),
            }
        }
        if c.files_truncated {
            println!("[jkb: more files changed than are listed]");
        }
        if !c.masks.is_empty() {
            println!(
                "[jkb: {} sandbox mask placeholder(s) not counted as changes]",
                c.masks.len()
            );
        }
    }
    Ok(())
}

/// `jkb code worktrees --json`'s object.
fn worktrees_json(dir: &Path, list: &[CodeWorktree]) -> serde_json::Value {
    let worktrees: Vec<serde_json::Value> = list
        .iter()
        .map(|w| {
            serde_json::json!({
                "path": w.path, "head": w.head, "branch": w.branch, "detached": w.detached,
                "bare": w.bare, "locked": w.locked, "prunable": w.prunable, "landed": w.landed,
            })
        })
        .collect();
    serde_json::json!({ "dir": dir, "worktrees": worktrees })
}

/// `jkb code changes --json`'s object.
fn changes_json(dir: &Path, c: &CodeChanges) -> serde_json::Value {
    let files: Vec<serde_json::Value> = c
        .files
        .iter()
        .map(|f| serde_json::json!({ "status": f.status, "path": f.path, "old_path": f.old_path }))
        .collect();
    serde_json::json!({
        "dir": dir, "top": c.top, "pin": jkb_api::exec::Pin::from(c.pin.clone()), "tip": c.tip,
        "base": c.base, "files": files, "files_truncated": c.files_truncated, "masks": c.masks,
    })
}

/// `jkb code file --json`'s object.
fn file_json(dir: &Path, path: &str, old_path: Option<&str>, f: &CodeFile) -> serde_json::Value {
    serde_json::json!({
        "dir": dir, "top": f.top, "path": path, "old_path": old_path, "base": f.base,
        "old": f.old.as_ref().map(side_json), "new": side_json(&f.new),
    })
}

fn side_json(side: &Side) -> serde_json::Value {
    match side {
        Side::Text { text, size } => {
            serde_json::json!({ "kind": "text", "text": text, "size": size })
        }
        Side::Binary { size } => serde_json::json!({ "kind": "binary", "size": size }),
        Side::TooLarge { size } => serde_json::json!({ "kind": "too_large", "size": size }),
        Side::Link { target } => serde_json::json!({ "kind": "link", "target": target }),
        Side::Absent => serde_json::json!({ "kind": "absent" }),
        Side::Other => serde_json::json!({ "kind": "other" }),
    }
}

fn side_line(side: &Side) -> String {
    match side {
        Side::Text { size, .. } => format!("text, {size} bytes"),
        Side::Binary { size } => format!("not text, {size} bytes"),
        Side::TooLarge { size } => format!("too large, {size} bytes"),
        Side::Link { target } => format!("a link to {target:?}"),
        Side::Absent => "absent".to_owned(),
        Side::Other => "not a file".to_owned(),
    }
}

#[allow(clippy::too_many_arguments)] // one per flag of `jkb code file`
fn file(
    dir: &Path,
    within: Option<&Path>,
    path: &str,
    old_path: Option<&str>,
    base: Option<&str>,
    objects_from: &[PathBuf],
    max: usize,
    json: bool,
) -> Result<()> {
    let dir = resolve(dir)?;
    let within = within.unwrap_or(&dir);
    let objects_from = resolve_all(objects_from)?;
    let Some(f) =
        crate::gitrepo::code_file(&dir, within, path, old_path, base, &objects_from, max)?
    else {
        no_repo(&dir, within, json);
        return Ok(());
    };
    if json {
        println!("{}", file_json(&dir, path, old_path, &f));
    } else {
        if let (Some(b), Some(old)) = (&f.base, &f.old) {
            println!("{b}: {}", side_line(old));
        }
        println!("work tree: {}", side_line(&f.new));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use crate::gitrepo::{
        BranchExists, BranchFacts, BranchHistory, BranchMerged, BranchPr, BranchTrunk,
        CodeBranches, CodeChange, CodeChanges, CodeFile, CodeWorktree, MergeEvidence, Side,
    };

    /// What `jkb code … --json` prints, held to `ui/core/test/fixtures/code-wire.json` — the file
    /// `@jkb/core`'s parsers are tested against (`code.test.mjs`), so neither side can rename a
    /// field alone.
    #[test]
    fn the_json_is_the_wire_the_app_parses() {
        let file = crate::manifest_dir().join("../../ui/core/test/fixtures/code-wire.json");
        let wire: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let (head, changes, tip, base) = (
            "a".repeat(40),
            "b".repeat(64),
            "c".repeat(40),
            "d".repeat(40),
        );
        let dir = Path::new("/r/jkb");
        let worktrees = [
            CodeWorktree {
                path: dir.into(),
                head: Some(head.clone()),
                branch: Some("main".into()),
                landed: Some(true),
                ..CodeWorktree::default()
            },
            CodeWorktree {
                path: PathBuf::from("/c/wt"),
                detached: true,
                locked: true,
                prunable: true,
                ..CodeWorktree::default()
            },
            CodeWorktree {
                path: PathBuf::from("/r/jkb/.claude/worktrees/agent-0a1b"),
                head: Some("e".repeat(40)),
                detached: true,
                landed: Some(false),
                ..CodeWorktree::default()
            },
        ];
        assert_eq!(super::worktrees_json(dir, &worktrees), wire["worktrees"]);
        let listed = CodeChanges {
            top: dir.into(),
            pin: jkb_core::exec::TreePin { head, changes },
            tip: Some(tip),
            base: base.clone(),
            files: vec![
                CodeChange {
                    status: "M".into(),
                    path: "a.rs".into(),
                    old_path: None,
                },
                CodeChange {
                    status: "R".into(),
                    path: "new.rs".into(),
                    old_path: Some("old.rs".into()),
                },
            ],
            files_truncated: false,
            masks: vec![".bashrc".into(), ".claude/settings.json".into()],
        };
        assert_eq!(super::changes_json(dir, &listed), wire["changes"]);
        let sides = [
            Side::Text {
                text: "x\n".into(),
                size: 2,
            },
            Side::Binary { size: 3 },
            Side::TooLarge { size: 9 },
            Side::Link {
                target: "../t".into(),
            },
            Side::Absent,
            Side::Other,
        ];
        let shown: Vec<serde_json::Value> = sides.iter().map(super::side_json).collect();
        assert_eq!(serde_json::Value::from(shown), wire["sides"]);
        let read = CodeFile {
            top: dir.into(),
            base: Some(base),
            old: Some(sides[0].clone()),
            new: sides[1].clone(),
        };
        assert_eq!(
            super::file_json(dir, "new.rs", Some("old.rs"), &read),
            wire["file"]
        );
    }

    /// `jkb code branches --json`, held to the same wire file (`code.test.mjs`'s branches case).
    #[test]
    fn the_branches_json_is_the_wire_the_app_parses() {
        let file = crate::manifest_dir().join("../../ui/core/test/fixtures/code-wire.json");
        let wire: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let dir = Path::new("/r/jkb");
        let merged = |evidence, commit: Option<&str>, pr, reason: Option<&str>| BranchMerged {
            evidence,
            commit: commit.map(str::to_owned),
            pr,
            reason: reason.map(str::to_owned),
        };
        let listed = CodeBranches {
            top: dir.into(),
            trunk: Some(BranchTrunk {
                name: "main".into(),
                reference: "origin/main".into(),
            }),
            branches: vec![
                BranchFacts {
                    name: "fleet/merged".into(),
                    local: Some("a".repeat(40)),
                    remote: Some("c".repeat(40)),
                    exists: BranchExists::Both,
                    ahead: Some(0),
                    history: BranchHistory::Shared,
                    unpushed: Some(1),
                    merged: merged(
                        MergeEvidence::MergeCommit,
                        Some(&"d".repeat(40)),
                        Some(84),
                        None,
                    ),
                    pr: None,
                },
                BranchFacts {
                    name: "fleet/open".into(),
                    local: Some("e".repeat(40)),
                    remote: None,
                    exists: BranchExists::Local,
                    ahead: Some(3),
                    history: BranchHistory::Shared,
                    unpushed: Some(3),
                    merged: merged(MergeEvidence::None, None, None, None),
                    pr: Some(BranchPr {
                        number: Some(91),
                        state: "open".into(),
                        reason: None,
                    }),
                },
                BranchFacts {
                    name: "fleet/gone".into(),
                    local: None,
                    remote: None,
                    exists: BranchExists::Unknown,
                    ahead: None,
                    history: BranchHistory::Unknown,
                    unpushed: None,
                    merged: merged(
                        MergeEvidence::Unknown,
                        None,
                        None,
                        Some("the branch's refs could not be read"),
                    ),
                    pr: Some(BranchPr {
                        number: None,
                        state: "unknown".into(),
                        reason: Some("`gh` is not installed".into()),
                    }),
                },
            ],
        };
        assert_eq!(super::branches_json(dir, &listed), wire["branches"]);
    }
}
