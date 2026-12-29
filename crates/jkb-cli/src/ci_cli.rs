//! `jkb ci show` and `jkb ci wait`: one commit's CI on the forge, as the host's poller reads it
//! (`crate::ci_poll`, in `jkb serve`). The forge's token stays on the host; these name only the
//! repository's key and a commit.
//!
//! - `jkb ci show [<branch>] [--commit <sha>]` reads `ci.state` and prints it. It opens no watch
//!   and makes no forge call.
//! - `jkb ci wait [<branch>] [--commit <sha>] [--timeout <d>]` opens (or joins) the watch on the
//!   commit with `ci.watch`, then reads `ci.state` through the watch credential that answered —
//!   which outlives the tool call's ticket, so it runs in the background — until the commit is
//!   decided ([`judge`]). It exits [`GREEN`], [`RED`] or [`UNKNOWN`], with the reason.
//!
//! **Green only from a poll after this wait's own open.** `ci.watch` answers `opened_at`, the time
//! its clear of the commit's settle committed; a green is taken as green only when both the last
//! runs query (`polled_at`) and the settle (`settled_at`) are later than it. A red, too, is taken
//! only from a poll after the open, so a run re-run since an earlier red is not reported red from
//! the earlier attempt. Both default to the local tip of the current branch.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use jkb_api::ci_poll::CommitCi;
use jkb_api::{ErrorCode, Request, Response};
use jkb_core::staging::CiVerdict;
use jkb_types::check::CheckOutcome;

use crate::gitrepo;
use crate::ops_cli::{op_error, unexpected, Ops};
use crate::CiCmd;

/// `jkb ci wait`'s exit status for a green commit.
pub(crate) const GREEN: i32 = 0;
/// For a red one.
pub(crate) const RED: i32 = 1;
/// For anything else: no CI ran, the watch expired or was refused, no forge pinned, moved.
pub(crate) const UNKNOWN: i32 = 2;

/// The longest `jkb ci wait` waits: a watch's episode.
pub(crate) const MAX_WAIT_MS: i64 = 2 * 60 * 60 * 1000;

/// How often `jkb ci wait` reads the commit's state.
const READ_EVERY: Duration = Duration::from_secs(15);

// The read that saw the watch close spends the credential to `CI_SPEND_GRACE`; every wait sharing
// it must still get its one last read after the close inside that grace.
const _: () = assert!(READ_EVERY.as_secs() * 2 <= jkb_api::rbac::CI_SPEND_GRACE.as_secs());

/// Run one `jkb ci` subcommand.
///
/// # Errors
/// Not a repository, an unknown branch, or the op's refusal (`show`). `wait` exits the process
/// itself with its own status.
pub(crate) fn run(ops: &Ops<'_>, cmd: CiCmd) -> Result<()> {
    match cmd {
        CiCmd::Show { branch, commit } => {
            let at = target(branch.as_deref(), commit.as_deref())?;
            let state = match ops.call(Request::CiState {
                repo: at.repo.clone(),
                commit: at.commit.clone(),
            })? {
                Response::CiCommit { state } => *state,
                other => return unexpected("ci.state", &other),
            };
            if ops.json {
                println!("{}", serde_json::to_string(&state)?);
            } else {
                for line in lines(&state) {
                    println!("{line}");
                }
            }
            Ok(())
        }
        CiCmd::Wait {
            branch,
            commit,
            timeout,
        } => {
            let timeout = timeout.unwrap_or(MAX_WAIT_MS);
            if !(1..=MAX_WAIT_MS).contains(&timeout) {
                anyhow::bail!("`--timeout` is at most 2h");
            }
            let at = target(branch.as_deref(), commit.as_deref())?;
            let code = wait(
                ops,
                &at,
                Duration::from_millis(u64::try_from(timeout).unwrap_or(0)),
            );
            std::process::exit(code);
        }
    }
}

/// The commit a `jkb ci` command reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    /// The repo key.
    pub(crate) repo: String,
    /// The full commit.
    pub(crate) commit: String,
    /// The branch it is the tip of, when one was named or is checked out.
    pub(crate) branch: Option<String>,
}

/// `--commit`, resolved to a full commit; else `branch`'s local tip; else the current branch's.
fn target(branch: Option<&str>, commit: Option<&str>) -> Result<Target> {
    let ctx = crate::repo::repo_ctx()?;
    let cwd = std::env::current_dir()?;
    if let Some(b) = branch {
        gitrepo::valid_ref(b)?;
    }
    if let Some(c) = commit {
        let full = gitrepo::commit_of(&cwd, c)?
            .with_context(|| format!("`{c}` names no commit in this checkout"))?;
        return Ok(Target {
            repo: ctx.key,
            commit: full,
            branch: branch.map(str::to_owned),
        });
    }
    let branch = match branch {
        Some(b) => b.to_owned(),
        None => gitrepo::current_branch(&cwd)?
            .context("HEAD is detached: name a branch, or the commit with `--commit <sha>`")?,
    };
    let commit = gitrepo::commit_of(&cwd, &format!("refs/heads/{branch}"))?
        .with_context(|| format!("no local branch `{branch}`"))?;
    Ok(Target {
        repo: ctx.key,
        commit,
        branch: Some(branch),
    })
}

/// What one read of a waited-on commit decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Green, from a poll and a settle after the wait's open.
    Green,
    /// Red, from a poll after the open: the failing jobs.
    Red(String),
    /// Nothing more will come: why.
    Unknown(String),
    /// Read again.
    Keep,
}

/// Whether `at` (ms, the poller's clock) is later than `opened_at`.
fn after(at: Option<i64>, opened_at: u64) -> bool {
    at.and_then(|t| u64::try_from(t).ok())
        .is_some_and(|t| t > opened_at)
}

/// Decide a wait opened at `opened_at` from one `ci.state` read: **green only when the commit
/// reads green and both its last poll and its settle are later than the open**; red only from a
/// poll later than the open; unknown once the watch is gone or closed without either; else keep
/// reading.
#[must_use]
pub(crate) fn judge(state: &CommitCi, opened_at: u64) -> Decision {
    let fresh = after(state.polled_at, opened_at);
    match state.verdict {
        CiVerdict::Green if fresh && after(state.settled_at, opened_at) => return Decision::Green,
        CiVerdict::Red if fresh && red_is_named(state) => return Decision::Red(failing(state)),
        _ => {}
    }
    let Some(watch) = &state.watch else {
        return Decision::Unknown(
            "the host's poller has no watch on this commit (its jkb serve restarted): run `jkb ci \
             wait` again"
                .to_owned(),
        );
    };
    match &watch.closed {
        Some(why) if why == crate::ci_poll::CLOSED_SETTLED => Decision::Unknown(format!(
            "CI settled without a green: {}",
            runs_summary(state)
        )),
        Some(why) => Decision::Unknown(why.clone()),
        None => Decision::Keep,
    }
}

/// The completed runs that concluded red.
fn red_runs(state: &CommitCi) -> impl Iterator<Item = &jkb_core::ci_ledger::CiRun> {
    state.runs.iter().filter(|r| {
        r.completed()
            && matches!(
                r.seen.conclusion.as_deref(),
                Some("failure" | "timed_out" | "startup_failure")
            )
    })
}

/// Why nothing more will be recorded for red run `run`, whose job set is not complete: `None`
/// while more may come (its watch is open and this attempt's jobs did not hit the cap).
fn final_because(state: &CommitCi, run: &jkb_core::ci_ledger::CiRun) -> Option<String> {
    match &state.watch {
        None => Some("the daemon restarted".to_owned()),
        Some(w) if w.jobs_capped.contains(&(run.seen.run_id, run.seen.attempt)) => Some(format!(
            "more than {} jobs",
            crate::ci_poll::JOBS_PAGES * 100
        )),
        Some(w) => w.closed.clone(),
    }
}

/// Whether every red run can be reported: its job set is complete (every failing job recorded with
/// its excerpt call made, or a run that failed with no job, such as a `startup_failure`), or
/// **final** — nothing more will be recorded for it: the watch is gone or closed, or its jobs hit
/// the cap. A final red run is reported even with no failing job recorded, since waiting cannot help
/// it. A red run whose failures are still being fetched is not reported red yet, so the fix task
/// names every failing job.
fn red_is_named(state: &CommitCi) -> bool {
    red_runs(state).all(|r| r.jobs_complete || final_because(state, r).is_some())
}

/// The failing, unwaived jobs (or, when none is recorded, the runs), then each red run whose job set
/// is not complete, and why.
fn failing(state: &CommitCi) -> String {
    let jobs: Vec<String> = state
        .jobs
        .iter()
        .filter(|j| j.report.outcome == CheckOutcome::Fail && j.waived_by.is_none())
        .map(|j| match &j.report.url {
            Some(url) => format!("{} ({url})", j.report.command),
            None => j.report.command.clone(),
        })
        .collect();
    let mut out = if jobs.is_empty() {
        format!(
            "a run failed with no failing job recorded: {}",
            runs_summary(state)
        )
    } else {
        jobs.join(", ")
    };
    for r in red_runs(state).filter(|r| !r.jobs_complete) {
        let why = final_because(state, r).unwrap_or_else(|| "still being fetched".to_owned());
        let _ = write!(
            out,
            "; {} #{}: not every failing job recorded ({why})",
            r.seen.workflow.as_deref().unwrap_or("CI"),
            r.seen.run_id
        );
    }
    out
}

/// Each run as `<workflow> <status>[/<conclusion>]`.
fn runs_summary(state: &CommitCi) -> String {
    if state.runs.is_empty() {
        return "no run".to_owned();
    }
    state
        .runs
        .iter()
        .map(|r| {
            let s = &r.seen;
            let mut line = format!(
                "{} #{} {}",
                s.workflow.as_deref().unwrap_or("CI"),
                s.run_id,
                s.status
            );
            if let Some(c) = &s.conclusion {
                line.push('/');
                line.push_str(c);
            }
            if let Some(why) = &s.reason {
                line.push_str(" (");
                line.push_str(why);
                line.push(')');
            }
            line
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// `jkb ci show`'s text.
#[must_use]
pub(crate) fn lines(state: &CommitCi) -> Vec<String> {
    let verdict = match state.verdict {
        CiVerdict::Green => "green",
        CiVerdict::Red => "red",
        CiVerdict::Unknown => "unknown",
    };
    let stamp = |ms: Option<i64>| {
        ms.and_then(|t| u64::try_from(t).ok())
            .map_or_else(|| "never".to_owned(), jkb_types::check::utc_timestamp)
    };
    let mut out = vec![
        format!("{} {}: CI {verdict}", state.repo, short(&state.commit)),
        format!(
            "  polled {}, settled {}",
            stamp(state.polled_at),
            stamp(state.settled_at)
        ),
        format!("  runs: {}", runs_summary(state)),
    ];
    if state.verdict == CiVerdict::Red {
        out.push(format!("  failing: {}", failing(state)));
    }
    match &state.watch {
        None => out.push("  no watch open (`jkb ci wait` opens one)".to_owned()),
        Some(w) => out.push(match &w.closed {
            Some(why) => format!("  watch closed: {why}"),
            None => format!(
                "  watched until {}",
                jkb_types::check::utc_timestamp(w.expires_at)
            ),
        }),
    }
    if let Some(why) = &state.poll_error {
        out.push(format!("  CI not read: {why}"));
    }
    if let Some(at) = state.rate_limited_until {
        out.push(format!(
            "  rate limited by GitHub until {}",
            jkb_types::check::utc_timestamp(at)
        ));
    }
    if let Some(why) = &state.token_warning {
        out.push(format!("  CI token: {why}"));
    }
    out
}

/// Print a wait's end, and answer its exit status.
fn report(ops: &Ops<'_>, at: &Target, decision: &Decision) -> i32 {
    let (code, verdict, why) = match decision {
        Decision::Green => (GREEN, "green", None),
        Decision::Red(jobs) => (RED, "red", Some(jobs.as_str())),
        Decision::Unknown(why) => (UNKNOWN, "unknown", Some(why.as_str())),
        Decision::Keep => (UNKNOWN, "unknown", Some("still running")),
    };
    if ops.json {
        println!(
            "{}",
            serde_json::json!({
                "repo": at.repo, "commit": at.commit, "branch": at.branch,
                "verdict": verdict, "reason": why,
            })
        );
    } else {
        let name = at.branch.as_deref().unwrap_or_else(|| short(&at.commit));
        match why {
            None => println!("CI {verdict} on {name} ({})", short(&at.commit)),
            Some(why) => println!("CI {verdict} on {name} ({}): {why}", short(&at.commit)),
        }
    }
    code
}

/// `jkb ci wait`: open the watch, then read until [`judge`] decides, the episode ends, or
/// `timeout` passes. Answers the exit status.
fn wait(ops: &Ops<'_>, at: &Target, timeout: Duration) -> i32 {
    let opened = ops.call(Request::CiWatch {
        repo: at.repo.clone(),
        commit: at.commit.clone(),
        branch: at.branch.clone(),
    });
    let (credential, opened_at, expires_at) = match opened {
        Ok(Response::CiWatching {
            credential,
            opened_at,
            expires_at,
        }) => (credential, opened_at, expires_at),
        Ok(other) => {
            let e = unexpected::<()>("ci.watch", &other)
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default();
            return report(ops, at, &Decision::Unknown(e));
        }
        Err(e) => return report(ops, at, &Decision::Unknown(format!("{e:#}"))),
    };
    let started = Instant::now();
    // The episode's end, on this process's clock, with a minute for the poller to close it.
    let episode =
        Duration::from_millis(expires_at.saturating_sub(opened_at)) + Duration::from_mins(1);
    let deadline = started + timeout.min(episode);
    loop {
        let read = ops.call_with_bearer(
            &credential,
            Request::CiState {
                repo: at.repo.clone(),
                commit: at.commit.clone(),
            },
        );
        let decision = match read {
            Ok(Response::CiCommit { state }) => judge(&state, opened_at),
            Ok(other) => Decision::Unknown(format!(
                "ci.state answered `{}`",
                serde_json::to_value(&other)
                    .ok()
                    .and_then(|v| v.get("result").and_then(|r| r.as_str()).map(str::to_owned))
                    .unwrap_or_default()
            )),
            Err(e) if e.code == ErrorCode::Unauthorized => Decision::Unknown(format!(
                "the watch credential is no longer live: {}",
                e.message
            )),
            Err(e) => Decision::Unknown(format!("{:#}", op_error(e, ops.remote, "ci.state"))),
        };
        if decision != Decision::Keep {
            return report(ops, at, &decision);
        }
        let now = Instant::now();
        if now >= deadline {
            let why = if timeout < episode {
                format!("timed out after {}s, still running", timeout.as_secs())
            } else {
                "the watch's 2 h episode ended without a result".to_owned()
            };
            return report(ops, at, &Decision::Unknown(why));
        }
        std::thread::sleep(READ_EVERY.min(deadline - now));
    }
}

#[cfg(test)]
mod tests;
