//! `jkb staging land` and `jkb repo protect`: the client half of landing on a staging branch as a jkb
//! op (the "landing on a staging branch" design). Admission is the daemon's (`staging.land`); this
//! reads git in the repository `--repo` names, or without it the one the command runs in — the
//! branch's head and the repository's main root — and then follows the landing as `jkb exec request` follows a run request. Nothing need be checked out: the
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

/// The repository a landing is of, resolved from one directory of it.
struct Landing {
    /// Its main copy's root, key and trunk.
    ctx: repo::RepoCtx,
    /// Its canonical main root as the dev container, where the land runner works, names it.
    repo_dir: String,
}

/// The repository `dir` is in, as `jkb staging land` sends it: `dir` is `--repo` or the current
/// directory, and both go through here, so a directory names one landing whichever form gave it.
/// Any directory of the repository will do, a session worktree included: the landing names the
/// canonical main root, which the land runner resolves again itself.
///
/// # Errors
/// `dir` does not exist or is in no git repository, or its root is outside what the container sees.
fn landing_repo(dir: &Path, side: TargetArg, home: &Path) -> Result<Landing> {
    let resolved =
        std::fs::canonicalize(dir).with_context(|| format!("resolving {}", dir.display()))?;
    let Some(ctx) = repo::repo_ctx_at(&resolved)? else {
        bail!(
            "{} is not in a git repository: land from, or pass --repo, a directory of the \
             repository the tasks are in",
            dir.display()
        );
    };
    let root = std::fs::canonicalize(&ctx.root)
        .with_context(|| format!("resolving {}", ctx.root.display()))?;
    let repo_dir = container_path(&root, side, home)?;
    Ok(Landing { ctx, repo_dir })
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
/// Not in a repository (the current directory's, or `--repo`'s), a branch with no tip, a refusal
/// from the daemon, or — waiting — the queue's own status as the exit code.
pub(crate) fn staging_land(
    backend: &dyn Backend,
    remote: bool,
    args: &LandArgs,
    json: bool,
) -> Result<()> {
    let cwd = std::env::current_dir().context("reading the current directory")?;
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    staging_land_from(
        backend,
        remote,
        args,
        json,
        &Where {
            cwd: &cwd,
            side: exec_cli::dir_side(),
            home: &home,
        },
    )
}

/// Where `jkb staging land` runs: its directory, and the side and home that name a directory as
/// the container sees it. Given rather than read, so a test can run the command from one place.
struct Where<'a> {
    cwd: &'a Path,
    side: TargetArg,
    home: &'a Path,
}

/// [`staging_land`], run from `at`.
fn staging_land_from(
    backend: &dyn Backend,
    remote: bool,
    args: &LandArgs,
    json: bool,
    at: &Where<'_>,
) -> Result<()> {
    gitrepo::valid_ref(&args.branch)?;
    gitrepo::valid_ref(&args.onto)?;
    // `--repo` or, without it, the directory the command runs in: either form reaches the landing
    // through the one resolution, so they cannot name the same repository differently.
    let dir = args.repo.as_deref().unwrap_or(at.cwd);
    let Landing { ctx, repo_dir } = landing_repo(dir, at.side, at.home)?;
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

    /// `--repo` and the current directory are one resolution ([`super::landing_repo`]): any
    /// directory of a repository (its root, a subdirectory, a session worktree) names the same
    /// landing whichever form gave it, and never the repository the command happens to run in.
    /// `--repo` used to be only checked against the current directory's repository, so a
    /// `--repo` naming another one, run from jkb's checkout, was refused as "not in jkb" while the
    /// same directory as the current directory was admitted.
    #[test]
    fn repo_and_the_current_directory_name_the_same_landing() {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("repos/example");
        let (wt, _, _) = crate::archive::tests::session(&repo, "sess");
        std::fs::create_dir_all(repo.join("sub/dir")).unwrap();
        // This test runs in jkb's checkout, a different repository from every directory here.
        let here = super::landing_repo(
            &std::env::current_dir().unwrap(),
            TargetArg::Host,
            home.path(),
        );
        for side in [TargetArg::Host, TargetArg::Container] {
            let want = super::landing_repo(&repo, side, home.path()).unwrap();
            assert_eq!(want.ctx.key, "example");
            for dir in [repo.join("sub/dir"), wt.clone(), repo.join("sub/../sub")] {
                let got = super::landing_repo(&dir, side, home.path()).unwrap();
                assert_eq!(
                    (&got.ctx.key, &got.ctx.root, &got.repo_dir),
                    (&want.ctx.key, &want.ctx.root, &want.repo_dir),
                    "{} names another landing",
                    dir.display()
                );
            }
            if let Ok(here) = &here {
                assert_ne!(here.ctx.key, want.ctx.key);
            }
        }
        // On the host, the landing names the directory as the container sees it.
        assert_eq!(
            super::landing_repo(&wt, TargetArg::Host, home.path())
                .unwrap()
                .repo_dir,
            "/home/vscode/repos/example"
        );
        let outside = tempfile::tempdir().unwrap();
        let e = super::landing_repo(
            &outside.path().join("missing"),
            TargetArg::Host,
            home.path(),
        )
        .err()
        .unwrap()
        .to_string();
        assert!(e.contains("resolving"), "{e}");
    }

    /// A backend that records every request and answers a `staging.land` as the daemon admits one.
    #[derive(Default)]
    struct Recorder(std::cell::RefCell<Vec<jkb_api::Request>>);

    impl jkb_api::Backend for Recorder {
        fn call(&self, request: jkb_api::Request) -> Result<jkb_api::Response, jkb_api::ApiError> {
            self.0.borrow_mut().push(request);
            let request = serde_json::from_value(serde_json::json!({
                "id": "exec-1", "topic": "exec/1", "state": "pending", "target": "container",
                "dir": "/r", "dir_side": "container", "argv": [], "reason": "", "session": "s",
                "role": "operator", "timeout_ms": 1, "created_at": 0, "expires_at": 0,
                "kind": "land",
            }))
            .unwrap();
            Ok(jkb_api::Response::ExecRequested {
                request,
                folded: false,
            })
        }
    }

    /// `jkb staging land --repo <dir>` run from jkb's own checkout asks to land `<dir>`'s
    /// repository, named as the container sees it, never the checkout's: the whole command, from
    /// its arguments to the `staging.land` it sends.
    #[test]
    fn staging_land_asks_to_land_the_repository_repo_names() {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("repos/example");
        let (wt, _, head) = crate::archive::tests::session(&repo, "sess");
        let checkout = std::env::current_dir().unwrap();
        assert_ne!(
            crate::gitrepo::main_root(&checkout)
                .unwrap()
                .map(|r| std::fs::canonicalize(r).unwrap()),
            Some(std::fs::canonicalize(&repo).unwrap()),
            "the test must run from a checkout other than the one it lands"
        );
        for side in [TargetArg::Host, TargetArg::Container] {
            // With no `--head`, the branch's tip is read in `--repo`'s repository too.
            for (given, given_head) in [
                (repo.clone(), Some(head.clone())),
                (wt.clone(), Some(head.clone())),
                (repo.join(".jkb"), None),
            ] {
                let backend = Recorder::default();
                let args = super::LandArgs {
                    branch: "task/sess".into(),
                    onto: "staging".into(),
                    head: given_head,
                    repo: Some(given.clone()),
                    timeout: None,
                    no_wait: true,
                    gate: None,
                };
                let at = super::Where {
                    cwd: &checkout,
                    side,
                    home: home.path(),
                };
                super::staging_land_from(&backend, false, &args, true, &at).unwrap();
                let sent = backend.0.take();
                let [jkb_api::Request::StagingLand(ask)] = sent.as_slice() else {
                    panic!("one staging.land, not {sent:?}");
                };
                let want =
                    container_path(&std::fs::canonicalize(&repo).unwrap(), side, home.path())
                        .unwrap();
                assert_eq!(
                    (ask.repo.as_str(), ask.repo_dir.as_str(), ask.head.as_str()),
                    ("example", want.as_str(), head.as_str()),
                    "--repo {} on {side:?}",
                    given.display()
                );
            }
        }
    }

    /// A directory in no repository is refused as that, and names itself.
    #[test]
    fn a_directory_in_no_repository_is_refused_as_that() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        if crate::gitrepo::main_root(outside.path()).unwrap().is_some() {
            return; // this machine's temporary directory is inside a repository
        }
        let e = super::landing_repo(outside.path(), TargetArg::Container, home.path())
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains("is not in a git repository"), "{e}");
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
