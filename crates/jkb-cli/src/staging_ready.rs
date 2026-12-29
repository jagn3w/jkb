//! `jkb staging ready <branch>`: whether a staging branch contains the repository's default branch as
//! the forge has it, the check a pull request from it needs first. A staging branch cut before main
//! moved opens a pull request that conflicts on whatever main changed since, and a coordinator would
//! otherwise have to remember to fetch, compare and merge by hand.
//!
//! The default branch's tip is the one `jkb exec base` verifies ([`crate::gitrepo::trusted_base`],
//! or its offline form), never this repository's own `origin/*` refs, which the dev container can
//! write. The staging branch's tip is read from the same remote the same way
//! ([`crate::gitrepo::trusted_branch`]), because a pull request is opened from the forge's branch,
//! not from this repository's: a local branch that differs from it (main merged in but not pushed,
//! say) is refused rather than answered for. What the branch lacks is read with
//! [`crate::gitrepo::containment`]. Read only: nothing is fetched, pushed or merged, and no ref is
//! written. Opens no database, in any mode.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde_json::json;

use crate::gitrepo::{self, Containment, NoAnswer, TrustedBase};

/// How many missing commits the text report lists before it says how many more there are.
const TEXT_COMMITS: usize = 20;

/// How many paths the text report lists under each heading before it says how many more.
const TEXT_FILES: usize = 30;

/// Where the default branch's tip is verified, as `jkb exec base` takes it.
#[derive(Debug, Clone, Default)]
pub struct BaseArgs {
    pub clone: Option<PathBuf>,
    pub trust: Vec<String>,
    pub offline: bool,
}

/// Why the check could not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// `no_repo`, `unverified`, `not_on_forge`, `local_differs`, `base_absent`, `tip_absent` or
    /// `unrelated`.
    pub reason: &'static str,
    pub message: String,
}

/// The answer: the branch, its tip on the forge, the verified base, and whether the branch contains
/// it.
#[derive(Debug, Clone)]
pub struct Ready {
    pub branch: String,
    /// The branch as the forge has it: what a pull request is opened from.
    pub forge: TrustedBase,
    /// This repository's `refs/heads/<branch>`, when it has one: always the forge's tip, since a
    /// local branch that differs is refused.
    pub local: Option<String>,
    pub base: TrustedBase,
    pub containment: Containment,
}

impl Ready {
    /// The default branch's short name (`main`).
    fn main_name(&self) -> &str {
        short_branch(&self.base.ref_name)
    }

    /// What to do when the branch is behind.
    fn remedy(&self) -> String {
        format!(
            "merge {main} into {branch} ({main} at {sha}), run the fast tier on the result, then \
             push {branch} and check again before opening the pull request",
            main = self.main_name(),
            branch = self.branch,
            sha = self.base.sha,
        )
    }
}

fn short_branch(ref_name: &str) -> &str {
    ref_name.strip_prefix("refs/heads/").unwrap_or(ref_name)
}

/// Resolve `branch` in the repository at `dir` and ask whether it contains the verified base.
///
/// # Errors
/// An unreadable directory, the audit's refusal, or git failing. A question the repository cannot
/// answer is `Ok(Err(_))`.
pub fn check(
    dir: &Path,
    branch: &str,
    base: &BaseArgs,
) -> Result<std::result::Result<Ready, Refusal>> {
    gitrepo::valid_ref(branch)?;
    let dir = std::fs::canonicalize(dir).with_context(|| format!("resolving {}", dir.display()))?;
    let clone = base
        .clone
        .as_deref()
        .map(std::fs::canonicalize)
        .transpose()
        .context("resolving --clone")?;
    let find = if base.offline {
        gitrepo::trusted_base_offline
    } else {
        gitrepo::trusted_base
    };
    let no_repo = || Refusal {
        reason: "no_repo",
        message: format!("{} is in no repository", dir.display()),
    };
    let verified = match find(&dir, clone.as_deref(), &base.trust) {
        Ok(Some(b)) => b,
        Ok(None) => return Ok(Err(no_repo())),
        Err(e) if e.is::<gitrepo::BaseUnverified>() => {
            return Ok(Err(Refusal {
                reason: "unverified",
                message: format!(
                    "the default branch could not be verified, so whether {branch} contains it \
                     cannot be told: {e}"
                ),
            }))
        }
        Err(e) => return Err(e),
    };
    let forge =
        match gitrepo::trusted_branch(&dir, clone.as_deref(), &base.trust, !base.offline, branch) {
            Ok(Some(b)) => b,
            Ok(None) => return Ok(Err(no_repo())),
            Err(e) if e.is::<gitrepo::BranchAbsent>() => {
                return Ok(Err(Refusal {
                    reason: "not_on_forge",
                    message: format!(
                    "{e}: a pull request is opened from the forge's branch, so push {branch} and \
                     check again"
                ),
                }))
            }
            Err(e) if e.is::<gitrepo::BaseUnverified>() => {
                return Ok(Err(Refusal {
                    reason: "unverified",
                    message: format!(
                    "{branch} could not be read from the forge, so whether the pull request from \
                     it contains the default branch cannot be told: {e}"
                ),
                }))
            }
            Err(e) => return Err(e),
        };
    check_against(&dir, branch, verified, forge)
}

/// [`check`] against a base and a forge tip of `branch` already verified.
///
/// # Errors
/// As [`check`].
pub fn check_against(
    dir: &Path,
    branch: &str,
    base: TrustedBase,
    forge: TrustedBase,
) -> Result<std::result::Result<Ready, Refusal>> {
    gitrepo::valid_ref(branch)?;
    let local = gitrepo::commit_of(dir, &format!("refs/heads/{branch}"))?;
    if let Some(local) = local.as_deref().filter(|l| *l != forge.sha) {
        return Ok(Err(Refusal {
            reason: "local_differs",
            message: format!(
                "this repository's {branch} is at {local}, but the forge's is at {} ({}, {}): a \
                 pull request is opened from the forge's branch, so push {branch} (or reset it to \
                 the forge's) and check again",
                forge.sha,
                forge.url,
                forge.source.as_str(),
            ),
        }));
    }
    let main = short_branch(&base.ref_name).to_owned();
    match gitrepo::containment(dir, &forge.sha, &base.sha)? {
        Ok(containment) => Ok(Ok(Ready {
            branch: branch.to_owned(),
            forge,
            local,
            base,
            containment,
        })),
        Err(NoAnswer::BaseAbsent(sha)) => Ok(Err(Refusal {
            reason: "base_absent",
            message: format!(
                "{main} is at {sha} on the forge, a commit this repository does not have: fetch \
                 {main} into it (`git fetch origin {main}`) and check again"
            ),
        })),
        Err(NoAnswer::TipAbsent(sha)) => Ok(Err(Refusal {
            reason: "tip_absent",
            message: format!(
                "{branch} is at {sha} on the forge, a commit this repository does not have: fetch \
                 {branch} into it (`git fetch origin {branch}`) and check again"
            ),
        })),
        Err(NoAnswer::Unrelated) => Ok(Err(Refusal {
            reason: "unrelated",
            message: format!("{branch} and {main} at {} share no history", base.sha),
        })),
    }
}

/// `jkb staging ready`: print the answer and return the exit status — 0 when the branch contains
/// the default branch, 1 when it is behind it or the check could not tell.
///
/// # Errors
/// As [`check`].
pub fn run(repo: Option<&Path>, branch: &str, base: &BaseArgs, json: bool) -> Result<i32> {
    let dir = repo.unwrap_or_else(|| Path::new("."));
    match check(dir, branch, base)? {
        Ok(ready) => {
            if json {
                println!("{}", ready_json(&ready));
            } else {
                print!("{}", ready_text(&ready));
            }
            Ok(i32::from(!matches!(
                ready.containment,
                Containment::Contains
            )))
        }
        Err(refusal) => {
            if json {
                println!(
                    "{}",
                    json!({ "branch": branch, "refused": {
                        "reason": refusal.reason, "message": refusal.message,
                    } })
                );
            } else {
                println!(
                    "cannot tell whether {branch} is ready: {}",
                    jkb_core::exec::escape(&refusal.message, true)
                );
            }
            Ok(1)
        }
    }
}

fn base_json(b: &TrustedBase) -> serde_json::Value {
    json!({
        "sha": b.sha, "ref": b.ref_name, "source": b.source.as_str(), "url": b.url,
        "fetched_at_ms": b.fetched_at_ms, "remote_error": b.remote_error,
    })
}

pub(crate) fn ready_json(r: &Ready) -> serde_json::Value {
    let mut out = json!({
        "branch": r.branch, "tip": r.forge.sha, "forge": base_json(&r.forge), "local": r.local,
        "base": base_json(&r.base),
    });
    match &r.containment {
        Containment::Contains => out["contains"] = json!(true),
        Containment::Behind {
            merge_base,
            count,
            commits,
            files,
            both_changed,
        } => {
            out["contains"] = json!(false);
            out["merge_base"] = json!(merge_base);
            out["behind"] = json!(count);
            out["commits"] = commits
                .iter()
                .map(|c| {
                    json!({ "sha": c.sha, "subject": c.subject, "merge": c.merge, "files": c.files })
                })
                .collect();
            out["commits_truncated"] = json!(*count > commits.len());
            out["files"] = json!(files);
            out["both_changed"] = json!(both_changed);
            out["remedy"] = json!(r.remedy());
        }
    }
    out
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn escape(text: &str) -> String {
    jkb_core::exec::escape(text, false)
}

fn push_paths(out: &mut Vec<String>, indent: &str, paths: &[String]) {
    for p in paths.iter().take(TEXT_FILES) {
        out.push(format!("{indent}{}", escape(p)));
    }
    if paths.len() > TEXT_FILES {
        out.push(format!("{indent}… and {} more", paths.len() - TEXT_FILES));
    }
}

pub(crate) fn ready_text(r: &Ready) -> String {
    let main = r.main_name();
    let from = format!("from {}, {}", r.base.url, r.base.source.as_str());
    let Containment::Behind {
        merge_base,
        count,
        commits,
        files,
        both_changed,
    } = &r.containment
    else {
        return format!(
            "{} at {} ({}) contains {main} at {} ({from})\n",
            r.branch,
            r.forge.sha,
            r.forge.source.as_str(),
            r.base.sha
        );
    };
    let mut out = vec![format!(
        "{} at {} ({}) does not contain {main} at {} ({from}): {main} has {count} commit{} {} lacks",
        r.branch,
        r.forge.sha,
        r.forge.source.as_str(),
        r.base.sha,
        if *count == 1 { "" } else { "s" },
        r.branch,
    )];
    let shown = TEXT_COMMITS.min(commits.len());
    for c in &commits[..shown] {
        let merge = if c.merge { " (merge)" } else { "" };
        out.push(format!("  {} {}{merge}", short(&c.sha), escape(&c.subject)));
        push_paths(&mut out, "      ", &c.files);
    }
    if *count > shown {
        out.push(format!("  … and {} more", count - shown));
    }
    out.push(format!(
        "files {main} changed since the merge base {}: {}",
        short(merge_base),
        files.len()
    ));
    push_paths(&mut out, "  ", files);
    if both_changed.is_empty() {
        out.push(format!("{} changed none of them", r.branch));
    } else {
        out.push(format!(
            "changed on {} too, where the merge can conflict: {}",
            r.branch,
            both_changed.len()
        ));
        push_paths(&mut out, "  ", both_changed);
    }
    out.push(format!("remedy: {}", r.remedy()));
    let mut text = out.join("\n");
    text.push('\n');
    text
}
