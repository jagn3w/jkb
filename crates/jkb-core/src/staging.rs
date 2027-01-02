//! A staging branch's landing gate and CI ledger (the "session toggle: run the full landing gate
//! locally or on CI" design).
//!
//! Two rules live here, in the callee, so no caller restates them:
//!
//! - [`landing_gate`]: which gate a landing runs, from what it asked for and its requester's session
//!   setting ([`crate::session_gate`]). Stricter is always allowed; only the session's `ci` setting,
//!   or the operator for their own landing, selects [`Gate::Fast`] or [`Gate::Recorded`] (which
//!   also needs a qualifying check run: `crate::check_run::landing_pass`, asked by the api's
//!   admission).
//! - [`ci_state`]: what CI has said about a staging branch, derived (never stored) from the landing
//!   transitions that record a `post` commit and the `ci` rows of the check-run record
//!   ([`crate::check_run`]). While the branch is red, every landing onto it but a full one is
//!   refused ([`refuse_unverified_if_red`]); a full landing (the fix) still lands.
//!
//! **A local check-run row never reaches either.** Only `ci` rows decide red and green, and only the
//! operator writes those (`jkb-api`'s `check` module). A local row decides only whether a landing
//! that is already granted the unverified tiers runs a gate at all (`check_run::landing_pass`).

use std::collections::{BTreeMap, BTreeSet};

use jkb_types::check::{CheckOutcome, CheckRun, CheckSource};
use jkb_types::{Error as TypeError, Gate, ItemId, SessionGate};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::{item, location, Error, Result};

/// Who asks for a landing, as [`landing_gate`] needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Requester<'a> {
    /// The operator's own landing.
    Operator,
    /// A coordinator session's landing.
    Session(&'a str),
    /// A caller with no session (a grant, a bare CLI call): its landings run the full gate.
    Nobody,
}

fn refused(why: impl Into<String>) -> Error {
    Error::Types(TypeError::Validation(why.into()))
}

/// The gate a landing asked for by `requester` runs: `asked` [`Gate::Full`] is always granted;
/// `asked` [`Gate::Fast`] or [`Gate::Recorded`] only when the requester's session is set to `ci` or
/// the requester is the operator; nothing asked, the session's setting decides, and no session gives
/// [`Gate::Full`]. Whether a recorded landing has the run it needs is the admission's question, not
/// this one's.
///
/// # Errors
/// A refusal for a fast or recorded gate the requester may not choose; a database error.
pub fn landing_gate(
    conn: &Connection,
    requester: Requester<'_>,
    asked: Option<Gate>,
) -> Result<Gate> {
    let setting = match requester {
        Requester::Session(s) => Some(crate::session_gate::get(conn, s)?),
        Requester::Operator | Requester::Nobody => None,
    };
    match (asked, requester, setting) {
        (Some(Gate::Full), _, _) | (None, _, None) => Ok(Gate::Full),
        (Some(g @ (Gate::Fast | Gate::Recorded)), Requester::Operator, _)
        | (Some(g @ (Gate::Fast | Gate::Recorded)), _, Some(SessionGate::Ci)) => Ok(g),
        (Some(g @ (Gate::Fast | Gate::Recorded)), Requester::Session(s), _) => {
            Err(refused(format!(
            "a {} landing gate is refused: session {s}'s landing gate is `local`, and only the \
             operator sets it to `ci` (`jkb session gate --session {s} ci`)",
            g.as_str()
        )))
        }
        (Some(g @ (Gate::Fast | Gate::Recorded)), _, _) => Err(refused(format!(
            "a {} landing gate is refused: the caller has no session whose landing gate is `ci`, \
             and is not the operator",
            g.as_str()
        ))),
        (None, _, Some(s)) => Ok(s.gate()),
    }
}

/// A `task_transitions` landing row: id, task, head, post, tier, gate seconds, time, work branch.
type GraftRow = (
    i64,
    ItemId,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    String,
    Option<String>,
);

/// One landing on a staging branch: a graft recorded by `jkb task landed` or the land runner, with
/// the tasks it recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingRow {
    /// Its place on the branch, from 1, oldest first.
    pub seq: u32,
    /// The work branch's head that was grafted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// The commit the staging branch was left at: what CI runs on when the branch is pushed. `None`
    /// on a landing recorded before posts were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    /// The gate it ran (`full` when none was recorded).
    pub gate: Gate,
    /// How long its gate ran, in seconds, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_secs: Option<u64>,
    /// When it was recorded.
    pub at: String,
    /// The work branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The tasks it recorded.
    pub tasks: Vec<String>,
    /// Whether CI has verified it: a CI-green `post` of this landing or a later one.
    pub verified: bool,
}

/// What CI said about one commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiVerdict {
    /// Settled: at least one run, every run completed green or validly waived ([`verdict_of`]).
    Green,
    /// A completed run is red and not validly waived.
    Red,
    /// Anything else: no run, a run still going, cancelled, unaccountable, or not settled.
    Unknown,
}

/// The `ci` rows of one commit that still speak: the latest attempt of each job **of each run**. A
/// job is its `command` (`<workflow>/<job>`) within its run (`run_id`): a push run's `CI/test` and a
/// pull request run's `CI/test` are two jobs, judged apart. A re-run on the forge is a new attempt
/// with a new page (`url`), so it is a new row, and it supersedes every earlier attempt of the same
/// job in the same run. The latest is the one that started last, the later-recorded row breaking a
/// tie. A CI row with no run (recorded before rows named one, V063, and never re-fetched) speaks
/// for no run. In recording order (oldest first).
#[must_use]
pub fn latest_attempts(runs: &[CheckRun]) -> Vec<&CheckRun> {
    let mut latest: BTreeMap<(u64, &str), &CheckRun> = BTreeMap::new();
    for r in runs.iter().filter(|r| r.report.source == CheckSource::Ci) {
        let Some(run) = r.report.run_id else { continue };
        let key = (run, r.report.command.as_str());
        let newer = latest.get(&key).is_none_or(|seen| {
            (r.report.started_at.as_str(), r.id) > (seen.report.started_at.as_str(), seen.id)
        });
        if newer {
            latest.insert(key, r);
        }
    }
    let mut out: Vec<&CheckRun> = latest.into_values().collect();
    out.sort_by_key(|r| r.id);
    out
}

/// What one completed run's conclusion says (the design's table): `Some(true)` green, `Some(false)`
/// red, `None` unknown.
fn conclusion_verdict(conclusion: Option<&str>) -> Option<bool> {
    match conclusion {
        Some("success" | "skipped" | "neutral") => Some(true),
        Some("failure" | "timed_out" | "startup_failure") => Some(false),
        _ => None,
    }
}

/// How one run reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunVerdict {
    Green,
    Waived,
    Red,
    Unknown,
}

/// The failing, unwaived latest-attempt rows of `run` among `latest`.
fn failing_of<'a>(latest: &[&'a CheckRun], run: u64) -> Vec<&'a CheckRun> {
    latest
        .iter()
        .copied()
        .filter(|r| r.report.run_id == Some(run) && r.report.outcome == CheckOutcome::Fail)
        .collect()
}

/// One run's verdict. A red run is waived only when its job set is complete, it has at least one
/// failing latest-attempt row with its own run id, and every such row is waived: never vacuously,
/// and never by another run's waiver.
fn run_verdict(run: &crate::ci_ledger::CiRun, latest: &[&CheckRun]) -> RunVerdict {
    if run.unaccountable() || !run.completed() {
        return RunVerdict::Unknown;
    }
    match conclusion_verdict(run.seen.conclusion.as_deref()) {
        Some(true) => RunVerdict::Green,
        None => RunVerdict::Unknown,
        Some(false) => {
            let failing = failing_of(latest, run.seen.run_id);
            if run.jobs_complete
                && !failing.is_empty()
                && failing.iter().all(|r| r.waived_by.is_some())
            {
                RunVerdict::Waived
            } else {
                RunVerdict::Red
            }
        }
    }
}

/// What CI says of `commit` in `repo` — **the** rule, derived on every read from the CI ledger
/// ([`crate::ci_ledger`]) and the per-run waivers on its check rows:
///
/// - **Red** when any run is completed red and not validly waived for its own run;
/// - **Green** only when the commit's settle is recorded, at least one run exists, every run is
///   completed (none unaccountable), and each is green or validly waived;
/// - **Unknown** otherwise, "no CI ran" included.
///
/// # Errors
/// A database error.
pub fn verdict_of(conn: &Connection, repo: &str, commit: &str) -> Result<CiVerdict> {
    Ok(judge(conn, repo, commit)?.0)
}

/// [`verdict_of`], with the failing rows of the red runs and the red runs that have none.
fn judge(conn: &Connection, repo: &str, commit: &str) -> Result<(CiVerdict, RedRuns)> {
    let runs = crate::ci_ledger::runs(conn, repo, commit)?;
    let checks = crate::check_run::show(conn, repo, &[crate::check_run::Selector::Commit(commit)])?;
    let latest = latest_attempts(&checks);
    let verdicts: Vec<RunVerdict> = runs.iter().map(|r| run_verdict(r, &latest)).collect();
    let mut red = RedRuns::default();
    for (run, v) in runs.iter().zip(&verdicts) {
        if *v == RunVerdict::Red {
            let failing: Vec<CheckRun> = failing_of(&latest, run.seen.run_id)
                .into_iter()
                .filter(|r| r.waived_by.is_none())
                .cloned()
                .collect();
            if failing.is_empty() {
                red.without_rows.push(format!(
                    "{} ({})",
                    run.seen.workflow.as_deref().unwrap_or("CI"),
                    run.seen.conclusion.as_deref().unwrap_or("failed")
                ));
            }
            red.failing.extend(failing);
        }
    }
    if verdicts.contains(&RunVerdict::Red) {
        return Ok((CiVerdict::Red, red));
    }
    let settled = crate::ci_ledger::commit(conn, repo, commit)?
        .settled_at
        .is_some();
    let all_green = verdicts
        .iter()
        .all(|v| matches!(v, RunVerdict::Green | RunVerdict::Waived));
    let verdict = if settled && !runs.is_empty() && all_green {
        CiVerdict::Green
    } else {
        CiVerdict::Unknown
    };
    if verdict == CiVerdict::Unknown {
        // A red that is being re-run, or re-ran green but has not settled, reads unknown: its failing
        // rows of an earlier attempt are kept, so a fast landing stays refused until the commit
        // settles green ([`ci_state`]). A run whose failures are validly waived keeps none, and a
        // first attempt still running is not yet a red.
        red.was_red = checks
            .iter()
            .filter(|r| {
                r.report.source == CheckSource::Ci
                    && r.report.outcome == CheckOutcome::Fail
                    && r.waived_by.is_none()
            })
            .filter(|r| {
                runs.iter().zip(&verdicts).any(|(run, v)| {
                    Some(run.seen.run_id) == r.report.run_id
                        && r.report.run_attempt < Some(run.seen.attempt)
                        && *v != RunVerdict::Waived
                })
            })
            .cloned()
            .collect();
    }
    Ok((verdict, red))
}

/// The red runs of a commit, as [`Red`] shows them.
#[derive(Debug, Default)]
struct RedRuns {
    failing: Vec<CheckRun>,
    without_rows: Vec<String>,
    /// For a commit that reads unknown: the unwaived failing rows it carries from an earlier red.
    was_red: Vec<CheckRun>,
}

/// A staging branch's CI state: its landings, how far CI has verified them, and whether it is red.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiState {
    /// The repository key.
    pub repo: String,
    /// The staging branch.
    pub branch: String,
    /// Its landings, oldest first.
    pub landings: Vec<LandingRow>,
    /// The newest landing CI has verified (a CI-green `post`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_through: Option<u32>,
    /// When the branch is red: the landing whose `post` failed, and its failing, unwaived CI jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red: Option<Red>,
    /// Whether the forge requires CI checks on the repository's trunk: `Some(true)` at least one
    /// required status check (a ruleset's or classic branch protection's), `Some(false)` none,
    /// `None` not known (the forge unreachable, or its answer refused). The assumption the ledger
    /// rests on ([`MAIN_REQUIRES_CI_WARNING`]). Filled at read time from the host poller's memory,
    /// never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_requires_ci: Option<bool>,
    /// When the host poller last asked the forge about this branch. Not stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polled_at: Option<String>,
    /// Why the last poll could not read CI (no token, a 404 from the forge). Not stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_error: Option<String>,
    /// That the host's token file was not used, so CI is read unauthenticated: said even when the
    /// poll succeeded. Not stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_warning: Option<String>,
}

/// The warning shown wherever the CI state is when the forge does not require CI on main.
pub const MAIN_REQUIRES_CI_WARNING: &str = "main on the forge does not require CI checks: a red \
     staging branch could be merged into main. Staging CI in jkb is advisory. Require the CI checks \
     on main in the forge's branch protection.";

/// The warning shown when it could not be confirmed.
pub const MAIN_REQUIRES_CI_UNKNOWN: &str = "could not confirm that main requires CI: a red staging \
     branch could be merged into main. Staging CI in jkb is advisory. Require the CI checks on main in \
     the forge's branch protection.";

impl CiState {
    /// The warning about the forge's trunk rule ([`CiState::main_requires_ci`]), or `None` when
    /// main requires CI.
    #[must_use]
    pub fn main_warning(&self) -> Option<&'static str> {
        match self.main_requires_ci {
            Some(true) => None,
            Some(false) => Some(MAIN_REQUIRES_CI_WARNING),
            None => Some(MAIN_REQUIRES_CI_UNKNOWN),
        }
    }
}

/// A red staging branch: which landing's `post` CI failed on, and the jobs that failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Red {
    /// The landing whose `post` failed.
    pub seq: u32,
    /// That `post`.
    pub post: String,
    /// The failing, unwaived CI jobs on it.
    pub failing: Vec<CheckRun>,
    /// The red runs on it with no failing job row to name (a `startup_failure`, a `timed_out` run,
    /// a red run whose jobs were not all fetched): `<workflow> (<conclusion>)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_runs: Vec<String>,
}

/// A landing that may have broken CI, for the blame list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suspect {
    /// The landing.
    pub landing: LandingRow,
    /// Whether it changed the failing job's area (`None`: its changes are not known here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_area: Option<bool>,
}

/// The paths a CI job checks beyond what the fast local gate does, by job name: `CI/ui` runs the
/// Electron smokes and `CI/container` builds the image. Any other job's area is every path. The same
/// prefixes as `scripts/lib.sh`'s `gate_ci_only_paths`, held equal by `dev-scripts.test.sh`.
pub const CI_ONLY_AREAS: &[(&str, &str)] = &[("ui", "ui/"), ("container", ".container/")];

/// The path prefix job `command` (`<workflow>/<job>`) checks alone, or `None` for any change.
#[must_use]
pub fn job_area(command: &str) -> Option<&'static str> {
    let job = command.rsplit('/').next().unwrap_or(command);
    CI_ONLY_AREAS
        .iter()
        .find(|(name, _)| *name == job)
        .map(|(_, prefix)| *prefix)
}

/// Whether `paths` touch anything only CI checks ([`CI_ONLY_AREAS`]).
#[must_use]
pub fn touches_ci_only(paths: &[String]) -> bool {
    paths
        .iter()
        .any(|p| CI_ONLY_AREAS.iter().any(|(_, pre)| p.starts_with(pre)))
}

impl CiState {
    /// The landings CI has not verified yet.
    #[must_use]
    pub fn unverified(&self) -> Vec<&LandingRow> {
        self.landings.iter().filter(|l| !l.verified).collect()
    }

    /// The suspects for the red `post`: the unverified landings up to it that ran less than the full
    /// gate (fast or recorded), oldest first (every unverified landing up to it when none did). `changed` gives a landing's changed
    /// paths, when known, to say whether it touched the failing job's area. Empty when not red.
    #[must_use]
    pub fn suspects(&self, changed: impl Fn(&LandingRow) -> Option<Vec<String>>) -> Vec<Suspect> {
        let Some(red) = &self.red else {
            return Vec::new();
        };
        let window: Vec<&LandingRow> = self
            .landings
            .iter()
            .filter(|l| !l.verified && l.seq <= red.seq)
            .collect();
        let unchecked: Vec<&LandingRow> = window
            .iter()
            .copied()
            .filter(|l| l.gate != Gate::Full)
            .collect();
        let picked = if unchecked.is_empty() {
            window
        } else {
            unchecked
        };
        let areas: Vec<Option<&str>> = red
            .failing
            .iter()
            .map(|r| job_area(&r.report.command))
            .collect();
        picked
            .into_iter()
            .map(|l| {
                let in_area = changed(l).map(|paths| {
                    areas.iter().any(|area| match area {
                        None => !paths.is_empty(),
                        Some(pre) => paths.iter().any(|p| p.starts_with(pre)),
                    })
                });
                Suspect {
                    landing: l.clone(),
                    in_area,
                }
            })
            .collect()
    }
}

/// Every landing onto `?1`, oldest first, through the partial index of landings (work's V1): its
/// predicate repeats the index's word for word, and `INDEXED BY` makes a dropped index an error. With
/// no index on `onto` it scanned every transition ever logged.
pub(crate) const LANDINGS_ONTO_SQL: &str =
    "SELECT id, item_id, ref_commit, post, coalesce(gate_tier, gate), gate_secs, at, branch
       FROM task_transitions INDEXED BY idx_task_transitions_landings
      WHERE onto = ?1 AND event IN ('land', 'observed_landed') ORDER BY id";

/// `branch`'s CI state in `repo`, as the module docs describe: derived from the landing transitions
/// onto it of the repo's tasks and the `ci` check-run rows of their `post` commits.
///
/// # Errors
/// A database error.
pub fn ci_state(conn: &Connection, repo: &str, branch: &str) -> Result<CiState> {
    let in_repo: BTreeSet<ItemId> = location::tasks_in_repo(repo)
        .evaluate(conn)?
        .into_iter()
        .collect();
    // Every graft onto `branch` — moved or held on a guard, whichever recorded it — oldest first.
    let rows: Vec<GraftRow> = conn
        .prepare_cached(LANDINGS_ONTO_SQL)?
        .query_map(params![branch], |r| {
            Ok((
                r.get(0)?,
                ItemId::new(r.get(1)?),
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|r| in_repo.contains(&r.1))
        .collect();
    let ids: Vec<ItemId> = rows.iter().map(|r| r.1).collect();
    let metas = item::get_many(conn, &ids)?;
    // One landing per (head, post): the queue records each of a group's tasks in turn.
    let mut landings: Vec<LandingRow> = Vec::new();
    let mut by_key: BTreeMap<(Option<String>, Option<String>), usize> = BTreeMap::new();
    for (_, task, head, post, gate, secs, at, work) in rows {
        let key = (head.clone(), post.clone());
        let at_index = if let Some(&i) = by_key.get(&key) {
            i
        } else {
            let seq = u32::try_from(landings.len() + 1).unwrap_or(u32::MAX);
            landings.push(LandingRow {
                seq,
                head,
                post,
                gate: Gate::stored(gate.as_deref()),
                gate_secs: secs.and_then(|s| u64::try_from(s).ok()),
                at,
                branch: work,
                tasks: Vec::new(),
                verified: false,
            });
            by_key.insert(key, landings.len() - 1);
            landings.len() - 1
        };
        if let Some(meta) = metas.get(&task) {
            if !landings[at_index].tasks.contains(&meta.uid) {
                landings[at_index].tasks.push(meta.uid.clone());
            }
        }
    }
    let (verified_through, red) = walk_posts(conn, repo, &landings)?;
    for l in &mut landings {
        l.verified = verified_through.is_some_and(|v| l.seq <= v);
    }
    Ok(CiState {
        repo: repo.to_owned(),
        branch: branch.to_owned(),
        landings,
        verified_through,
        red,
        ..CiState::default()
    })
}

/// What CI said of each landing's post, newest first: the newest verified landing, and the red one
/// newer than it, if any.
fn walk_posts(
    conn: &Connection,
    repo: &str,
    landings: &[LandingRow],
) -> Result<(Option<u32>, Option<Red>)> {
    let mut verified_through = None;
    let mut red = None;
    let mut decided = false;
    for l in landings.iter().rev() {
        let Some(post) = &l.post else { continue };
        let (verdict, red_runs) = judge(conn, repo, post)?;
        match verdict {
            CiVerdict::Green => {
                verified_through.get_or_insert(l.seq);
                decided = true;
            }
            CiVerdict::Red if !decided => {
                decided = true;
                red = Some(Red {
                    seq: l.seq,
                    post: post.clone(),
                    failing: red_runs.failing,
                    failed_runs: red_runs.without_rows,
                });
            }
            // Red before, and not settled green since (a re-run in flight, or one not yet
            // settled): still red, so fast landings stay paused.
            CiVerdict::Unknown if !decided && !red_runs.was_red.is_empty() => {
                decided = true;
                red = Some(Red {
                    seq: l.seq,
                    post: post.clone(),
                    failing: red_runs.was_red,
                    failed_runs: Vec::new(),
                });
            }
            CiVerdict::Red | CiVerdict::Unknown => {}
        }
        if verified_through.is_some() {
            break;
        }
    }
    Ok((verified_through, red))
}

/// The `metadata` key of a `repos/<key>` namespace naming the repository's trunk, when one is
/// recorded; the poller reads the forge's rules for it, `main` otherwise.
pub const TRUNK_KEY: &str = "trunk";

/// `repo`'s trunk ([`TRUNK_KEY`], `main` when none is recorded), the repository resolved in any ASCII
/// case ([`crate::protected::repo_namespace`]).
///
/// # Errors
/// A malformed or ambiguous repository key; a database error.
pub fn trunk_of(conn: &Connection, repo: &str) -> Result<String> {
    let Some(id) = crate::protected::repo_namespace(conn, repo)? else {
        return Ok("main".to_owned());
    };
    let md = crate::ns::get_metadata(conn, id)?.unwrap_or_default();
    Ok(md
        .get(TRUNK_KEY)
        .and_then(serde_json::Value::as_str)
        .filter(|t| crate::location::valid_ref(t).is_ok())
        .map_or_else(|| "main".to_owned(), str::to_owned))
}

/// Refuse every landing onto `branch` but a [`Gate::Full`] one while its CI is red — a fast one, and
/// a recorded one, which runs no gate at all: the fix lands on the full gate. A full landing is never
/// refused here.
///
/// # Errors
/// A refusal naming the failing jobs; a database error.
pub fn refuse_unverified_if_red(
    conn: &Connection,
    repo: &str,
    branch: &str,
    gate: Gate,
) -> Result<()> {
    if gate == Gate::Full {
        return Ok(());
    }
    let state = ci_state(conn, repo, branch)?;
    match state.red {
        None => Ok(()),
        Some(red) => Err(refused(red_reason(branch, &red))),
    }
}

/// The sentence a refusal on a red branch says.
#[must_use]
pub fn red_reason(branch: &str, red: &Red) -> String {
    let jobs: Vec<&str> = red
        .failing
        .iter()
        .map(|r| r.report.command.as_str())
        .chain(red.failed_runs.iter().map(String::as_str))
        .collect();
    format!(
        "staging `{branch}` is red: CI failed in {} at {} (landing {}), so fast and recorded \
         landings onto it are paused. Land the fix with `--gate full`, or the operator waives the \
         failure",
        jobs.join(", "),
        red.post.get(..12).unwrap_or(&red.post),
        red.seq
    )
}

#[cfg(test)]
mod tests;
