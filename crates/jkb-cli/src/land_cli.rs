//! `jkb staging land` and `jkb repo protect`: the client half of landing on a staging branch as a jkb
//! op (the "landing on a staging branch" design). Admission is the daemon's (`staging.land`); this
//! reads git where the command runs — the branch's head and the repository's main root — and then
//! follows the landing as `jkb exec request` follows a run request. Nothing need be checked out: the
//! land runner lands in a clone of its own and moves the staging branch in by a compare-and-swap.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context as _, Result};
use jkb_api::land::LandAsk;
use jkb_api::{Backend, Request, Response};
use jkb_types::exec::land;

use crate::exec_cli::{self, TargetArg};
use crate::{gitrepo, repo};

/// What `jkb staging land` was given.
pub(crate) struct LandArgs {
    pub(crate) branch: String,
    pub(crate) onto: String,
    pub(crate) head: Option<String>,
    pub(crate) repo: Option<PathBuf>,
    pub(crate) timeout: Option<i64>,
    pub(crate) no_wait: bool,
    pub(crate) gate: Option<String>,
}

/// A directory as the dev container names it: itself in the container; on the host, its path under
/// `~/repos` moved to the container's `~/repos` — the only part of the host the container sees.
///
/// # Errors
/// A host path outside `~/repos`.
pub(crate) fn container_path(wt: &Path, side: TargetArg, home: &Path) -> Result<String> {
    let text = |p: &Path| {
        p.to_str()
            .map(str::to_owned)
            .with_context(|| format!("{} is not valid UTF-8", p.display()))
    };
    if side == TargetArg::Container {
        return text(wt);
    }
    let repos = std::fs::canonicalize(home.join("repos")).unwrap_or_else(|_| home.join("repos"));
    let Ok(rest) = wt.strip_prefix(&repos) else {
        bail!(
            "{} is not under {}: the dev container, where the land runner works, sees only ~/repos",
            wt.display(),
            repos.display()
        );
    };
    Ok(format!(
        "{}/{}",
        jkb_core::exec::CONTAINER_REPOS,
        text(rest)?
    ))
}

/// A refusal as this command's error: a landing that already holds the repository (`stale`) in the
/// daemon's own words, a daemon too old to know the op in the "update the host" words, anything else
/// as [`crate::ops_cli::op_error`] says it.
fn refusal(e: jkb_api::ApiError, remote: bool, op: &str) -> anyhow::Error {
    if e.code == jkb_api::ErrorCode::Stale {
        anyhow::Error::msg(e.message)
    } else {
        crate::ops_cli::op_error(e, remote, op)
    }
}

/// `jkb staging land <branch> --onto <staging>`.
///
/// # Errors
/// Not in a repository, a `--repo` of another repository, a branch with no tip, a refusal from the
/// daemon, or — waiting — the queue's own status as the exit code.
pub(crate) fn staging_land(
    backend: &dyn Backend,
    remote: bool,
    args: &LandArgs,
    json: bool,
) -> Result<()> {
    gitrepo::valid_ref(&args.branch)?;
    gitrepo::valid_ref(&args.onto)?;
    let ctx = repo::repo_ctx()?;
    // The repository the tasks are in, by its canonical main root: `--repo` may name any directory
    // of it, and the landing names the main root, which the land runner resolves again itself.
    let canonical = |p: &std::path::Path| std::fs::canonicalize(p).ok();
    let root = match &args.repo {
        Some(dir) => {
            let dir = std::fs::canonicalize(dir)
                .with_context(|| format!("resolving {}", dir.display()))?;
            let root = gitrepo::main_root(&dir)?.and_then(|r| canonical(&r));
            if root.is_none() || root != canonical(&ctx.root) {
                bail!(
                    "{} is not in {}: land from the repository the tasks are in",
                    dir.display(),
                    ctx.key
                );
            }
            root
        }
        None => canonical(&ctx.root),
    }
    .with_context(|| format!("resolving {}", ctx.root.display()))?;
    let head = match &args.head {
        Some(h) => {
            anyhow::ensure!(
                (h.len() == 40 || h.len() == 64)
                    && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "--head takes a full lower-case commit id, not `{h}`"
            );
            h.clone()
        }
        None => gitrepo::rev_commit(&ctx.root, &format!("refs/heads/{}", args.branch))?
            .with_context(|| format!("no local branch {} in {}", args.branch, ctx.key))?,
    };
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let repo_dir = container_path(&root, exec_cli::dir_side(), &home)?;
    let ask = LandAsk {
        repo: ctx.key.clone(),
        branch: args.branch.clone(),
        onto: args.onto.clone(),
        repo_dir,
        head,
        timeout_ms: args.timeout,
        gate: args
            .gate
            .as_deref()
            .map(|g| jkb_types::Gate::parse(g).with_context(|| format!("`{g}` is not a gate")))
            .transpose()?,
    };
    let view = match backend
        .call(Request::StagingLand(ask))
        .map_err(|e| refusal(e, remote, "staging.land"))?
    {
        Response::ExecRequested { request, .. } => request,
        other => bail!("unexpected response: {other:?}"),
    };
    if args.no_wait {
        if json {
            println!("{}", serde_json::json!({ "request": view }));
        } else {
            println!("{}", view.id);
        }
        eprintln!(
            "jkb staging land: {} queued for the land runner; you will be told when it ends",
            view.id
        );
        return Ok(());
    }
    eprintln!(
        "jkb staging land: {} queued — landing {} on {}; waiting for the land runner",
        view.id, args.branch, args.onto
    );
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let code = exec_cli::wait(
        backend,
        &view,
        &mut stdout.lock(),
        &mut stderr.lock(),
        Duration::from_millis(500),
    )
    .with_context(|| {
        format!(
            "stopped waiting for {id}; it is still recorded — read its outcome with `jkb exec \
             status {id}`",
            id = view.id
        )
    })?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

/// `jkb repo protect [<branch>] [--unprotect]`.
///
/// # Errors
/// Not in a repository (with no `--repo`), or a refusal from the daemon (anyone but the operator).
pub(crate) fn repo_protect(
    backend: &dyn Backend,
    remote: bool,
    branch: Option<&str>,
    unprotect: bool,
    repo: Option<String>,
    json: bool,
) -> Result<()> {
    let repo = match repo {
        Some(r) => r,
        None => repo::repo_ctx()?.key,
    };
    let (repo, protected) = match backend
        .call(Request::RepoProtect {
            repo,
            branch: branch.map(str::to_owned),
            unprotect,
        })
        .map_err(|e| refusal(e, remote, "repo.protect"))?
    {
        Response::RepoProtected { repo, protected } => (repo, protected),
        other => bail!("unexpected response: {other:?}"),
    };
    if json {
        println!(
            "{}",
            serde_json::json!({
                "repo": repo, "protected": protected, "default": jkb_types::DEFAULT_TRUNKS,
            })
        );
    } else {
        println!(
            "{repo}: no landing targets {}{}",
            jkb_types::DEFAULT_TRUNKS.join(", "),
            if protected.is_empty() {
                String::new()
            } else {
                format!(", {}", protected.join(", "))
            }
        );
    }
    Ok(())
}

/// `jkb repo land-profile`'s flags, as given.
pub(crate) struct ProfileFlags {
    pub kind: Option<String>,
    pub fetch: Vec<String>,
    pub pin: Vec<String>,
    pub needs: Vec<String>,
    pub clear: bool,
}

impl ProfileFlags {
    /// The profile the flags declare, through the one parser; `None` with no `--kind`.
    fn profile(&self) -> Result<Option<land::LandProfile>> {
        let Some(kind) = &self.kind else {
            return Ok(None);
        };
        let p = land::LandProfile {
            kind: land::ProfileKind::parse(kind).map_err(anyhow::Error::msg)?,
            fetch: self
                .fetch
                .iter()
                .map(|f| land::Fetch::parse_flag(f))
                .collect::<std::result::Result<_, _>>()
                .map_err(anyhow::Error::msg)?,
            pins: self
                .pin
                .iter()
                .map(|f| land::Pin::parse_flag(f))
                .collect::<std::result::Result<_, _>>()
                .map_err(anyhow::Error::msg)?,
            needs: self
                .needs
                .iter()
                .map(|n| land::Need::parse(n))
                .collect::<std::result::Result<_, _>>()
                .map_err(anyhow::Error::msg)?,
        };
        p.validate().map_err(anyhow::Error::msg)?;
        Ok(Some(p))
    }
}

/// One profile as a person reads it: `command; fetch bundler:backend, pnpm:frontend; pins ruby=…`.
fn profile_line(p: &land::LandProfile) -> String {
    let mut parts = vec![p.kind.as_str().to_owned()];
    if !p.fetch.is_empty() {
        parts.push(format!(
            "fetch {}",
            p.fetch
                .iter()
                .map(|f| format!("{}:{}", f.with.as_str(), f.dir))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !p.pins.is_empty() {
        parts.push(format!(
            "pins {}",
            p.pins
                .iter()
                .map(|f| format!("{}={}", f.tool.as_str(), f.file))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !p.needs.is_empty() {
        parts.push(format!(
            "needs {}",
            p.needs
                .iter()
                .map(|n| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    parts.join("; ")
}

/// `jkb repo land-profile <repo> [--kind …] [--fetch …]… [--pin …]… [--needs …]… [--clear]`.
///
/// # Errors
/// A flag the profile's parser refuses, or a refusal from the daemon (anyone but the operator).
pub(crate) fn repo_land_profile(
    backend: &dyn Backend,
    remote: bool,
    repo: &str,
    flags: &ProfileFlags,
    json: bool,
) -> Result<()> {
    let profile = flags.profile()?;
    let (repo, profile, problem, gate) = match backend
        .call(Request::RepoLandProfile {
            repo: repo.to_owned(),
            set: profile.map(|p| p.as_json()),
            clear: flags.clear,
        })
        .map_err(|e| refusal(e, remote, "repo.land_profile"))?
    {
        Response::RepoLandProfiled {
            repo,
            profile,
            problem,
            gate,
        } => (repo, profile, problem, gate),
        other => bail!("unexpected response: {other:?}"),
    };
    if json {
        println!(
            "{}",
            serde_json::json!({
                "repo": repo,
                "profile": profile.as_ref().map(land::LandProfile::as_json),
                "problem": problem,
                "gate": gate,
            })
        );
        return Ok(());
    }
    match (&profile, &problem) {
        (_, Some(why)) => println!(
            "{repo}: the stored land profile does not parse ({why}): its landings are refused \
             until the operator stores a valid one"
        ),
        (Some(p), None) => println!("{repo}: land profile {}", profile_line(p)),
        (None, None) => println!("{repo}: no land profile: landings run jkb's own queue"),
    }
    if profile
        .as_ref()
        .is_some_and(|p| p.kind == land::ProfileKind::Command)
    {
        println!(
            "  gate: {}",
            gate.as_deref()
                .unwrap_or("(none stored: its landings are refused)")
        );
    }
    if profile
        .as_ref()
        .is_some_and(|p| p.kind == land::ProfileKind::None)
    {
        println!("  its landings are UNVERIFIED: no gate runs");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::container_path;
    use crate::exec_cli::TargetArg;

    fn flags(
        kind: Option<&str>,
        fetch: &[&str],
        pin: &[&str],
        needs: &[&str],
    ) -> super::ProfileFlags {
        let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect();
        super::ProfileFlags {
            kind: kind.map(str::to_owned),
            fetch: v(fetch),
            pin: v(pin),
            needs: v(needs),
            clear: false,
        }
    }

    /// The flags declare the profile the design proposes for monorepo, through the one parser; with
    /// no `--kind` they declare none (a show), and each refusal is the parser's.
    #[test]
    fn the_land_profile_flags_declare_a_profile_through_the_one_parser() {
        let p = flags(
            Some("command"),
            &["bundler:backend", "pnpm:frontend"],
            &[
                "ruby=backend/.ruby-version",
                "node=mise.toml",
                "pnpm=frontend/package.json",
            ],
            &["postgres"],
        )
        .profile()
        .unwrap()
        .unwrap();
        assert_eq!(
            super::profile_line(&p),
            "command; fetch bundler:backend, pnpm:frontend; pins ruby=backend/.ruby-version, \
             node=mise.toml, pnpm=frontend/package.json; needs postgres"
        );
        assert!(flags(None, &[], &[], &[]).profile().unwrap().is_none());
        // The repository's root is spelled `.`, stored as `.` and shown as `pnpm:.`.
        let root = flags(
            Some("command"),
            &["pnpm:."],
            &["node=.nvmrc", "pnpm=package.json"],
            &[],
        )
        .profile()
        .unwrap()
        .unwrap();
        assert_eq!(root.as_json()["fetch"][0]["dir"], ".");
        assert_eq!(
            super::profile_line(&root),
            "command; fetch pnpm:.; pins node=.nvmrc, pnpm=package.json"
        );
        let e = flags(
            Some("command"),
            &["pnpm:"],
            &["node=.nvmrc", "pnpm=package.json"],
            &[],
        )
        .profile()
        .unwrap_err()
        .to_string();
        assert!(e.contains("`pnpm:.`"), "{e}");
        for (bad, why) in [
            (
                flags(Some("rails"), &[], &[], &[]),
                "not a land profile kind",
            ),
            (
                flags(Some("command"), &["cargo:."], &[], &[]),
                "cargo is not offered",
            ),
            (
                flags(
                    Some("command"),
                    &["bundler:../x"],
                    &["ruby=.ruby-version"],
                    &[],
                ),
                "plain relative",
            ),
            (
                flags(Some("command"), &["bundler:backend"], &[], &[]),
                "pinned ruby",
            ),
            (flags(Some("command"), &[], &[], &["redis"]), "not a need"),
            (
                flags(Some("none"), &[], &[], &["postgres"]),
                "only a `command`",
            ),
        ] {
            let e = bad.profile().unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn a_host_directory_is_named_as_the_container_sees_it() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("repos/jkb")).unwrap();
        let repos = std::fs::canonicalize(home.path().join("repos")).unwrap();
        assert_eq!(
            container_path(&repos.join("jkb"), TargetArg::Host, home.path()).unwrap(),
            "/home/vscode/repos/jkb"
        );
        assert!(container_path(Path::new("/elsewhere/jkb"), TargetArg::Host, home.path()).is_err());
        assert_eq!(
            container_path(
                Path::new("/home/vscode/.cache/jkb-wt/x"),
                TargetArg::Container,
                home.path()
            )
            .unwrap(),
            "/home/vscode/.cache/jkb-wt/x"
        );
    }
}
