//! `jkb session gate` and `jkb staging ci …`: the session toggle that runs a coordinator's landings on
//! the fast local gate with the full set left to CI, and the CI ledger of a staging branch.
//!
//! - `jkb session gate [--session <session>] [local|ci]` reads a session's landing gate, or (the operator) sets it
//!   (`session.gate.get`/`session.gate.set`; the callee refuses anyone else).
//! - `jkb staging ci fetch <branch>` asks the host's CI poller (`crate::ci_poll`, in `jkb serve`) to
//!   look at the branch now, through `staging.ci.poll`, and prints the state it leaves. The poller
//!   also runs on its own, woken by each landing, so this is only "look sooner"; the forge's token
//!   stays on the host.
//!
//! Wherever the CI state is shown, a warning says when the forge does not require CI on main (or
//! could not confirm it): the staging ledger is advisory, and the forge's required checks are what
//! keep a red branch out of main.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use jkb_api::{Request, Response};
use jkb_core::staging::{CiState, LandingRow};
use jkb_types::SessionGate;

use crate::gitrepo;
use crate::ops_cli::{unexpected, Ops};

/// `jkb task landed --check --gate fast`'s exit status when the staging branch's CI is red: apart from
/// every other refusal (1), so the merge queue can name the stall.
pub(crate) const STAGING_RED_EXIT: i32 = 4;

/// `jkb session gate [--session <session>] [local|ci]`.
///
/// # Errors
/// An unknown gate, or the op's refusal.
pub(crate) fn session_gate(ops: &Ops<'_>, session: Option<&str>, gate: Option<&str>) -> Result<()> {
    let request = match gate {
        None => Request::SessionGateGet {
            session: session.map(str::to_owned),
        },
        Some(g) => Request::SessionGateSet {
            session: session
                .context("setting a landing gate names the session: `jkb session gate --session <session> <gate>`")?
                .to_owned(),
            gate: SessionGate::parse(g)
                .with_context(|| format!("`{g}` is not a landing gate: `local` or `ci`"))?,
        },
    };
    let (session, gate) = match ops.call(request)? {
        Response::SessionGate { session, gate } => (session, gate),
        other => return unexpected("session.gate", &other),
    };
    if ops.json {
        println!(
            "{}",
            serde_json::json!({ "session": session, "gate": gate.as_str() })
        );
    } else {
        let what = match gate {
            SessionGate::Local => "the full gate runs locally on every landing",
            SessionGate::Ci => {
                "landings reuse the head's recorded fast-tier pass when there is one, and run the fast gate locally otherwise; the full set runs on CI when the staging branch is pushed"
            }
        };
        println!("{session}: {} — {what}", gate.as_str());
    }
    // Flipping a session to `ci` rests on the forge requiring CI on main: say when it does not, or
    // could not be confirmed, for the repository this runs in.
    if gate == SessionGate::Ci {
        if let Some(w) = crate::repo::repo_ctx()
            .ok()
            .and_then(|ctx| ci_state(ops, &ctx.key, "main").ok())
            .and_then(|st| st.main_warning())
        {
            eprintln!("warning: {w}");
        }
    }
    Ok(())
}

/// `jkb session strategy <session> <strategy> --repo <key>… [--preview]`, or `--clear`.
///
/// # Errors
/// The op's refusal (only the operator sets it; a scope it refuses).
pub(crate) fn session_strategy(
    ops: &Ops<'_>,
    session: &str,
    strategy: Option<String>,
    repos: Vec<String>,
    preview: bool,
) -> Result<()> {
    let request = Request::SessionStrategy {
        session: session.to_owned(),
        strategy,
        repos,
        preview,
    };
    let (strategy, repos, applied, widens) = match ops.call(request)? {
        Response::SessionStrategy {
            strategy,
            repos,
            applied,
            widens,
            ..
        } => (strategy, repos, applied, widens),
        other => return unexpected("session.strategy", &other),
    };
    if ops.json {
        println!(
            "{}",
            serde_json::json!({ "session": session, "strategy": strategy, "repos": repos,
                                "applied": applied, "widens": widens })
        );
        return Ok(());
    }
    match (&strategy, applied) {
        (None, _) => println!("{session}: app default — no strategy widens its work"),
        (Some(s), _) if repos.is_empty() => {
            println!("{session}: {s}, with no scope — it grants nothing until it is set again with --repo");
        }
        (Some(s), _) => println!("{session}: {s} (scope: {})", repos.join(", ")),
    }
    let verb = if applied { "widens" } else { "would widen" };
    if widens.is_empty() {
        println!("it {verb} nothing now");
    } else {
        println!("it {verb}:");
        for w in &widens {
            println!(
                "  {}  {} — at {}: {} now, {} under the strategy",
                w.uid, w.title, w.phase, w.now, w.after
            );
        }
    }
    Ok(())
}

/// `repo`'s staging branch `branch`'s CI state, through `staging.ci.state`.
///
/// # Errors
/// The op's refusal.
pub(crate) fn ci_state(ops: &Ops<'_>, repo: &str, branch: &str) -> Result<CiState> {
    match ops.call(Request::StagingCiState {
        repo: repo.to_owned(),
        branch: branch.to_owned(),
    })? {
        Response::StagingCi { state } => Ok(*state),
        other => unexpected("staging.ci.state", &other),
    }
}

/// Each landing's changed paths, read from git as the diff between its `post` and the previous
/// landing's (its first parent when it is the first): what blame reads to say whether a landing
/// touched the failing job's area. A landing without a `post`, or one git cannot diff, is absent.
#[must_use]
pub(crate) fn changed_by_landing(root: &Path, state: &CiState) -> BTreeMap<u32, Vec<String>> {
    let mut out = BTreeMap::new();
    let mut prev: Option<String> = None;
    for l in &state.landings {
        let Some(post) = &l.post else {
            prev = None;
            continue;
        };
        let from = prev.clone().unwrap_or_else(|| format!("{post}~1"));
        if let Ok(Some(paths)) = gitrepo::changed_paths(root, &from, post) {
            out.insert(l.seq, paths);
        }
        prev = Some(post.clone());
    }
    out
}

/// The CI part of one staging branch's `jkb staging ls` row, as JSON: its landings, how far CI has
/// verified them, whether it is red, and (when red) the suspects.
#[must_use]
pub(crate) fn ci_json(root: &Path, state: &CiState) -> serde_json::Value {
    let changed = changed_by_landing(root, state);
    let suspects = state.suspects(|l: &LandingRow| changed.get(&l.seq).cloned());
    serde_json::json!({
        "landings": state.landings.iter().map(|l| serde_json::json!({
            "seq": l.seq,
            "head": l.head,
            "post": l.post,
            "gate": l.gate.as_str(),
            "gate_secs": l.gate_secs,
            "at": l.at,
            "branch": l.branch,
            "tasks": l.tasks,
            "verified": l.verified,
            "changed_ci_only": changed.get(&l.seq).map(|p| jkb_core::staging::touches_ci_only(p)),
        })).collect::<Vec<_>>(),
        "unverified": state.unverified().len(),
        "main_requires_ci": state.main_requires_ci,
        "main_warning": state.main_warning(),
        "polled_at": state.polled_at,
        "poll_error": state.poll_error,
        "token_warning": state.token_warning,
        "verified_through": state.verified_through,
        "verified_post": state.verified_through.and_then(|v| {
            state.landings.iter().find(|l| l.seq == v).and_then(|l| l.post.clone())
        }),
        "red": state.red.as_ref().map(|r| serde_json::json!({
            "seq": r.seq,
            "post": r.post,
            "failing": r.failing.iter().map(|f| serde_json::json!({
                "id": f.id,
                "job": f.report.command,
                "url": f.report.url,
                "steps": f.not_passed(),
                "excerpt": f.report.excerpt,
            })).collect::<Vec<_>>(),
            "suspects": suspects.iter().map(|s| serde_json::json!({
                "seq": s.landing.seq,
                "post": s.landing.post,
                "branch": s.landing.branch,
                "tasks": s.landing.tasks,
                "in_area": s.in_area,
            })).collect::<Vec<_>>(),
        })),
    })
}

/// The CI line(s) of one staging branch in `jkb staging ls`'s text.
#[must_use]
pub(crate) fn ci_lines(state: &CiState) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(why) = &state.poll_error {
        out.push(format!("  CI not read: {why}"));
    }
    if let Some(why) = &state.token_warning {
        out.push(format!("  CI token: {why}"));
    }
    if let Some(red) = &state.red {
        let jobs: Vec<&str> = red
            .failing
            .iter()
            .map(|r| r.report.command.as_str())
            .collect();
        out.push(format!(
            "  CI failed in {} at {} (landing {}); fast landings paused",
            jobs.join(", "),
            short(&red.post),
            red.seq
        ));
    }
    let unverified = state.unverified().len();
    if unverified > 0 {
        out.push(format!(
            "  {unverified} landing(s) not yet checked by CI (they passed only the fast gate if it was \
             theirs; pushing the branch runs CI)"
        ));
    } else if let Some(post) = state
        .verified_through
        .and_then(|v| state.landings.iter().find(|l| l.seq == v))
        .and_then(|l| l.post.as_deref())
    {
        out.push(format!("  checked by CI through {}", short(post)));
    }
    if let Some(w) = state.main_warning() {
        out.push(format!("  warning: {w}"));
    }
    out
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// `jkb staging ci fetch <branch>`: ask the host's CI poller (`staging.ci.poll`) to look now, and
/// print the state it leaves. The forge's token never leaves the host.
///
/// # Errors
/// Not a repository, or the op's refusal (no `jkb serve` poller to ask).
pub(crate) fn staging_ci_fetch(ops: &Ops<'_>, branch: &str) -> Result<()> {
    gitrepo::valid_ref(branch)?;
    let ctx = crate::repo::repo_ctx()?;
    let state = match ops.call(Request::StagingCiPoll {
        repo: ctx.key.clone(),
        branch: branch.to_owned(),
    })? {
        Response::StagingCi { state } => *state,
        other => return unexpected("staging.ci.poll", &other),
    };
    if ops.json {
        println!(
            "{}",
            serde_json::json!({ "branch": branch, "ci": ci_json(&ctx.root, &state) })
        );
        return Ok(());
    }
    println!(
        "asked the host's CI poller about {branch}{}",
        state
            .polled_at
            .as_deref()
            .map(|at| format!(" (polled {at})"))
            .unwrap_or_default()
    );
    for line in ci_lines(&state) {
        println!("{line}");
    }
    Ok(())
}

/// What `jkb repo forge --set` sends: `repo.forge`'s pin, with GitHub's id for the repository
/// looked up by `forge` with the owner's host token from `jkb_home`, else the host's `gh` login
/// from `login` ([`crate::ci_poll::owner_token`]), unauthenticated without either.
///
/// # Errors
/// A malformed forge id, or the lookup's refusal (a rate limit, a 404, a 301): nothing is pinned.
pub(crate) fn pin_ask(
    forge: &dyn crate::ci_poll::Forge,
    jkb_home: &Path,
    text: &str,
    login: &crate::ci_poll::LoginReader<'_>,
) -> Result<jkb_api::ci_poll::ForgePinAsk> {
    let id = jkb_types::forge::ForgeId::parse(text).map_err(anyhow::Error::msg)?;
    let token = crate::ci_poll::owner_token(jkb_home, id.owner(), login);
    if let Some(w) = &token.warning {
        eprintln!("jkb: {w}");
    }
    let now = u64::try_from(jkb_core::mq::now_ms()).unwrap_or(0);
    let repo_id =
        crate::ci_poll::lookup_repo_id(forge, &id, &token, now).map_err(anyhow::Error::msg)?;
    Ok(jkb_api::ci_poll::ForgePinAsk {
        forge: id.to_string(),
        repo_id,
        moved: false,
    })
}

/// `jkb repo forge [<repo>] [--set github:<o>/<n> [--moved] | --clear]`: show the pin, its forge
/// epochs and what origin proposes, or (the operator, on the host) pin or unpin it.
///
/// # Errors
/// Not a repository with no repo given, `--set` outside the host, the lookup's refusal, or the op's.
pub(crate) fn repo_forge(
    ops: &Ops<'_>,
    repo: Option<String>,
    set: Option<&str>,
    moved: bool,
    clear: bool,
) -> Result<()> {
    let repo = match repo {
        Some(r) => r,
        None => crate::repo::repo_ctx()?.key,
    };
    let request = match (set, clear) {
        (None, false) => Request::RepoForgeShow { repo },
        (None, true) => Request::RepoForge { repo, set: None },
        (Some(text), _) => {
            if ops.remote {
                anyhow::bail!(
                    "`jkb repo forge --set` is the operator's, on the host: its lookup of the \
                     repository runs in the host CLI with the host's token, never here"
                );
            }
            let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_owned()))
                .join(".jkb");
            let login = {
                let home = home.clone();
                move || crate::ci_poll::gh_login(&home)
            };
            let mut ask = pin_ask(&crate::ci_poll::Http::new(), &home, text, &login)?;
            ask.moved = moved;
            Request::RepoForge {
                repo,
                set: Some(ask),
            }
        }
    };
    let op = request.op();
    match ops.call(request)? {
        Response::RepoForge {
            repo,
            pin,
            proposal,
            proposal_error,
            epochs,
            epochs_malformed,
        } => {
            if ops.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "repo": repo, "pin": pin, "proposal": proposal,
                        "proposal_error": proposal_error, "epochs": epochs,
                        "epochs_malformed": epochs_malformed,
                    })
                );
                return Ok(());
            }
            match &pin {
                Some(p) => println!(
                    "{repo}: pinned to {} (GitHub id {}), by {} at {}",
                    p.forge, p.repo_id, p.pinned_by, p.pinned_at
                ),
                None => println!("{repo}: no forge pinned"),
            }
            for line in epoch_lines(&epochs, epochs_malformed) {
                println!("{line}");
            }
            match (proposal, proposal_error) {
                (Some(p), _) => println!("  proposed from origin, not confirmed: {p}"),
                (None, Some(why)) => println!("  no proposal: {why}"),
                (None, None) => {}
            }
            if pin.is_none() {
                println!(
                    "  the operator pins it on the host: jkb repo forge {repo} --set \
                     github:<owner>/<name>"
                );
            }
            Ok(())
        }
        other => unexpected(op, &other),
    }
}

/// What `jkb repo forge` prints for a repository's forge moves, one line each.
fn epoch_lines(epochs: &[jkb_api::ci_poll::ForgeEpochView], malformed: bool) -> Vec<String> {
    let mut out: Vec<String> = epochs
        .iter()
        .map(|e| {
            format!(
                "  PR numbers recorded at or before transition {} are {}'s (moved {} by {})",
                e.transitions_hwm,
                e.from.as_deref().unwrap_or("an earlier repository"),
                e.moved_at,
                e.moved_by
            )
        })
        .collect();
    if malformed {
        out.push(
            "  a stored forge epoch does not parse: every recorded PR number is treated as an \
             earlier repository's"
                .to_owned(),
        );
    }
    out
}

#[cfg(test)]
mod tests;
