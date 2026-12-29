//! Whether a branch already contains a commit, and if not, what that commit's history has that the
//! branch lacks: the read behind `jkb staging ready`, which asks it of a staging branch and the
//! default branch's tip as the forge has it ([`super::trusted_base`]).
//!
//! Read only, through this module's parent ([`super::git`]: audited, hooks off): `rev-parse`,
//! `merge-base`, `rev-list` and `diff --name-only`, every one with replace refs and grafts off
//! ([`super::git_cmd_unreplaced`]), so a ref planted under `refs/replace` or a line in
//! `.git/info/grafts` cannot make a branch seem to contain a commit it lacks. Nothing here fetches, merges or writes a ref.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context as _, Result};

use super::{
    changed_paths_by, commit_of_by, git_by, git_cmd_unreplaced, merge_base_strict_by, valid_ref,
};

/// The most commits [`containment`] lists. A branch further behind than this is reported with the
/// count and the first ones, which is all a remedy needs.
pub const MAX_BEHIND_COMMITS: usize = 200;

/// One commit the base has that the branch lacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingCommit {
    pub sha: String,
    pub subject: String,
    /// A merge commit: its files are its own parents' commits', listed with them, so none are
    /// listed for it.
    pub merge: bool,
    /// The paths it changed against its one parent, for a commit that is not a merge.
    pub files: Vec<String>,
}

/// Whether a branch contains a base commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Containment {
    /// The base is in the branch's history.
    Contains,
    /// It is not.
    Behind {
        /// Where the two histories meet.
        merge_base: String,
        /// How many commits the base has that the branch lacks.
        count: usize,
        /// Those commits, newest first, up to [`MAX_BEHIND_COMMITS`].
        commits: Vec<MissingCommit>,
        /// Every path the base changed since the merge base.
        files: Vec<String>,
        /// The paths among `files` the branch changed too since the merge base: where merging the
        /// base in can conflict.
        both_changed: Vec<String>,
    },
}

/// Why [`containment`] could not answer: a fact about the repository, worded for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoAnswer {
    /// The base commit is not among this repository's objects.
    BaseAbsent(String),
    /// The branch's tip is not among this repository's objects.
    TipAbsent(String),
    /// The branch and the base share no history.
    Unrelated,
}

/// Whether the commit `tip` contains the commit `base`, and if not, what `base`'s history has that
/// `tip`'s lacks. Both are full object ids.
///
/// `Ok(Err(_))` when the repository cannot answer ([`NoAnswer`]).
///
/// # Errors
/// An operand git would read as an option, `git` not running, or git failing on objects it has.
pub fn containment(
    dir: &Path,
    tip: &str,
    base: &str,
) -> Result<std::result::Result<Containment, NoAnswer>> {
    valid_ref(tip)?;
    valid_ref(base)?;
    let git = |args: &[&str]| git_by(git_cmd_unreplaced, dir, args);
    let changed_paths = |a: &str, b: &str| changed_paths_by(git_cmd_unreplaced, dir, a, b);
    if commit_of_by(git_cmd_unreplaced, dir, base)?.is_none() {
        return Ok(Err(NoAnswer::BaseAbsent(base.to_owned())));
    }
    if commit_of_by(git_cmd_unreplaced, dir, tip)?.is_none() {
        return Ok(Err(NoAnswer::TipAbsent(tip.to_owned())));
    }
    let Some(merge_base) = merge_base_strict_by(git_cmd_unreplaced, dir, tip, base)? else {
        return Ok(Err(NoAnswer::Unrelated));
    };
    if merge_base == base {
        return Ok(Ok(Containment::Contains));
    }
    let range = format!("{tip}..{base}");
    let count: usize = git(&["rev-list", "--count", &range, "--"])?
        .with_context(|| format!("`git rev-list --count {range}` failed"))?
        .parse()
        .with_context(|| format!("`git rev-list --count {range}` printed no count"))?;
    let max = format!("--max-count={MAX_BEHIND_COMMITS}");
    let listed = git(&["rev-list", "--parents", "--format=%s", &max, &range, "--"])?
        .with_context(|| format!("`git rev-list {range}` failed"))?;
    let mut commits = Vec::new();
    let mut lines = listed.lines();
    while let Some(header) = lines.next() {
        let Some(ids) = header.strip_prefix("commit ") else {
            continue;
        };
        let mut ids = ids.split_whitespace();
        let sha = ids.next().unwrap_or_default().to_owned();
        let parents: Vec<&str> = ids.collect();
        let subject = lines.next().unwrap_or_default().to_owned();
        let files = match parents.as_slice() {
            [parent] => changed_paths(parent, &sha)?.unwrap_or_default(),
            _ => Vec::new(),
        };
        commits.push(MissingCommit {
            sha,
            subject,
            merge: parents.len() > 1,
            files,
        });
    }
    let files = changed_paths(&merge_base, base)?
        .with_context(|| format!("`git diff {merge_base} {base}` failed"))?;
    let ours: BTreeSet<String> = changed_paths(&merge_base, tip)?
        .with_context(|| format!("`git diff {merge_base} {tip}` failed"))?
        .into_iter()
        .collect();
    let both_changed = files
        .iter()
        .filter(|f| ours.contains(*f))
        .cloned()
        .collect();
    Ok(Ok(Containment::Behind {
        merge_base,
        count,
        commits,
        files,
        both_changed,
    }))
}

#[cfg(test)]
mod tests;
