//! The check-run record (V045): "this command ran on this exact tree, by this recorder, with this
//! result" — one table for local runs and CI jobs alike.
//!
//! **The rules live here, in the callee.** [`record`] refuses a report that contradicts itself (a CI
//! field on a local row, a pass with a non-zero exit, a failing step under a pass) and caps what it
//! stores; [`reusable`] and [`cover`] are the one rule a reviewer reuses a run by; [`waive`] is the operator's
//! changelogged mark on a failing CI row. Who may call which is `jkb-api`'s `rbac.rs` and its
//! `check` module; this module takes the recorder and its role as given.
//!
//! **A local row decides one thing: a recorded landing** (the operator's decision of 2027-01-01, to
//! land on a recorded fast-tier pass the way a merge queue lands on its own). [`landing_pass`] is the
//! one rule by which a local row admits a landing onto a staging branch with no gate run: a finished,
//! passing, clean run of `scripts/check.sh --fast` on exactly the admitted head, that recorded its base
//! and its scope, by one of [`LANDING_RECORDERS`] — never the coordinator, the principal that asks
//! for the landing, so the requester cannot vouch for its own evidence. The land gate then checks the
//! run's base against the head and the staging tip with its own git. The pass is an attestation, not
//! a proof: an attested agent can record any local row it likes. What bounds a false one is the
//! reviewer's clean last round of exactly that head (which the landing already needs), that it
//! reaches only a staging branch — the default branch is reached by a pull request after the forge's
//! CI — and the staging branch's CI ledger, which pauses every landing but a full one while it is red
//! (`staging::refuse_unverified_if_red`).
//!
//! Every other reader is advisory: [`reusable`] serves a reviewer deciding whether to run the check
//! again, never a gate.

use rusqlite::{params, Connection, OptionalExtension as _, Row};
use serde_json::{json, Value};

use jkb_types::check::{
    is_utc_timestamp, missing_reach, tail, CheckArtifact, CheckOutcome, CheckRun, CheckRunHead,
    CheckRunReport, CheckRunTail, CheckSource, CheckStep, FinishedVia, RecorderRole, RerunReason,
    Reuse, RunState, StepStatus, Uncovered, UnfinishedRun, MAX_EXCERPT, MAX_REACH, MAX_STEPS,
    MAX_STEP_DETAIL, MAX_STEP_NAME,
};
use jkb_types::ItemId;

use crate::changelog::{self, Entity};
use crate::{Result, WriteMeta};

/// A recorded check run (V045), keyed by its `id`. A run happened: its insert is a fact nobody
/// logs, and deleting one on an undo would only erase the evidence, so a logged insert is a
/// writer's mistake, refused by name. The operator's waiver of a failing CI row is an update,
/// undone like any other: clearing it puts the NULLs back.
pub static CHECK_RUNS_SPEC: changelog::EntitySpec = changelog::EntitySpec {
    table: "check_runs",
    insert_inverse: changelog::InsertInverse::Never,
    inverses: &[(changelog::Op::Update, changelog::Inverse::Columns)],
    selection: changelog::Selection::Work,
    bookkeeping: &[],
};
/// [`CHECK_RUNS_SPEC`]'s entity.
pub const CHECK_RUNS: Entity = Entity::new(&CHECK_RUNS_SPEC);

/// The recorder roles whose local runs a reviewer may reuse. Explicit, so a role added later is not
/// trusted by accident; `jkb-api` pins it to the roles its RBAC lets write local rows.
pub const TRUSTED_LOCAL: &[RecorderRole] = &[
    RecorderRole::Operator,
    RecorderRole::Coordinator,
    RecorderRole::Implementer,
    RecorderRole::Reviewer,
    RecorderRole::LandRunner,
];

/// The recorder roles whose local run may vouch for a landing ([`landing_pass`]): [`TRUSTED_LOCAL`]
/// less the coordinator, which asks for landings and so may not vouch for its own.
pub const LANDING_RECORDERS: &[RecorderRole] = &[
    RecorderRole::Operator,
    RecorderRole::Implementer,
    RecorderRole::Reviewer,
    RecorderRole::LandRunner,
];

/// Which rows [`show`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selector<'a> {
    /// The runs on this commit.
    Commit(&'a str),
    /// The runs on this tree, whatever commit carried it.
    Tree(&'a str),
}

fn invalid(why: impl Into<String>) -> crate::Error {
    jkb_types::Error::Validation(why.into()).into()
}

/// A full hex object id: 40 (SHA-1) or 64 (SHA-256) hex digits.
fn is_object_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn check_object_id(what: &str, s: &str) -> Result<()> {
    if is_object_id(s) {
        Ok(())
    } else {
        Err(invalid(format!(
            "{what} `{s}` is not a full object id (40 or 64 hex digits)"
        )))
    }
}

/// The head of `s`, at most `max` bytes, cut at a char boundary.
fn head(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// The report as it will be stored: validated, with each step's name and detail and the excerpt
/// capped. Refuses a report that contradicts itself.
fn normalized(report: &CheckRunReport) -> Result<CheckRunReport> {
    let mut r = report.clone();
    if r.repo.trim().is_empty() {
        return Err(invalid("a check run names its repo"));
    }
    if r.command.trim().is_empty() {
        return Err(invalid("a check run names its command"));
    }
    // Hex digits only, lowercase, so a tree reads the same whoever wrote it.
    r.commit_sha = r.commit_sha.to_ascii_lowercase();
    check_object_id("commit", &r.commit_sha)?;
    if let Some(t) = &mut r.tree {
        *t = t.to_ascii_lowercase();
        check_object_id("tree", t)?;
    }
    if let Some(b) = &mut r.base {
        *b = b.to_ascii_lowercase();
        check_object_id("base", b)?;
    }
    if !is_utc_timestamp(&r.started_at) {
        return Err(invalid(format!(
            "started_at `{}` is not a UTC timestamp (YYYY-MM-DDTHH:MM:SS.mmmZ)",
            r.started_at
        )));
    }
    match r.source {
        CheckSource::Local => {
            if r.url.is_some()
                || r.forge.is_some()
                || r.artifacts.is_some()
                || r.run_id.is_some()
                || r.run_attempt.is_some()
            {
                return Err(invalid(
                    "a local run carries no CI field (url, forge, artifacts, run_id, run_attempt)",
                ));
            }
            if r.tree.is_none() {
                return Err(invalid("a local run names the tree it ran on"));
            }
            if r.cwd.starts_with('/') || r.cwd.split('/').any(|c| c == "..") {
                return Err(invalid(format!(
                    "cwd `{}` is not a directory inside the checkout",
                    r.cwd
                )));
            }
        }
        CheckSource::Ci => check_ci_fields(&r)?,
    }
    if r.outcome == CheckOutcome::Pass {
        if r.exit_code.is_some_and(|c| c != 0) {
            return Err(invalid("a passing run exited 0"));
        }
        if r.excerpt.is_some() {
            return Err(invalid("only a run that did not pass keeps an excerpt"));
        }
    }
    if r.outcome == CheckOutcome::Fail && r.exit_code == Some(0) {
        return Err(invalid("a run that exited 0 did not fail"));
    }
    if let Some(steps) = &mut r.steps {
        cap_steps("steps", steps)?;
        if steps.iter().any(|s| s.reach.is_some()) {
            return Err(invalid(
                "a reported step carries no reach: only a scope step does",
            ));
        }
        if r.outcome == CheckOutcome::Pass && steps.iter().any(|s| s.status == StepStatus::Fail) {
            return Err(invalid("a passing run has no failing step"));
        }
    }
    if let Some(scope) = &mut r.scope {
        if r.source == CheckSource::Ci {
            return Err(invalid("a CI job carries no scope"));
        }
        cap_steps("scope steps", scope)?;
    }
    r.excerpt = r
        .excerpt
        .as_deref()
        .map(|e| tail(e, MAX_EXCERPT).to_owned());
    Ok(r)
}

/// Refuse a CI row that carries a local field, or names no page or no run.
fn check_ci_fields(r: &CheckRunReport) -> Result<()> {
    if r.exit_code.is_some() {
        return Err(invalid("a CI job carries no exit code"));
    }
    if !r.cwd.is_empty() {
        return Err(invalid("a CI job carries no working directory"));
    }
    if !r.clean {
        return Err(invalid("a CI job ran on a clean checkout"));
    }
    if r.url.as_deref().is_none_or(|u| u.trim().is_empty()) {
        return Err(invalid("a CI job names its page (url)"));
    }
    // A waiver is judged per run (`staging::verdict_of`): a row naming no run could never be
    // waived for one, nor be told apart from another run's job of the same name.
    if r.run_id
        .is_none_or(|id| id == 0 || i64::try_from(id).is_err())
    {
        return Err(invalid("a CI job names its run (run_id)"));
    }
    if r.run_attempt == Some(0) {
        return Err(invalid("a CI job's run_attempt counts from 1"));
    }
    Ok(())
}

/// Refuse more than [`MAX_STEPS`] steps, and cap each one's name and detail.
fn cap_steps(what: &str, steps: &mut [CheckStep]) -> Result<()> {
    if steps.len() > MAX_STEPS {
        return Err(invalid(format!(
            "{} {what}: a run records at most {MAX_STEPS}",
            steps.len()
        )));
    }
    for s in steps.iter_mut() {
        s.name = head(&s.name, MAX_STEP_NAME);
        s.detail = s.detail.as_deref().map(|d| head(d, MAX_STEP_DETAIL));
        if let Some(reach) = &mut s.reach {
            if reach.len() > MAX_REACH {
                return Err(invalid(format!(
                    "{} words in the reach of {}: a step records at most {MAX_REACH}",
                    reach.len(),
                    s.name
                )));
            }
            for w in reach.iter_mut() {
                *w = head(w, MAX_STEP_NAME);
            }
        }
    }
    Ok(())
}

/// Record one run, as `recorder` in `role`. A CI row whose `(repo, url)` is already recorded writes
/// nothing and answers the existing id, so a re-run fetch duplicates nothing — except that a row
/// recorded before rows named their run (V063) is given this report's run, so its waiver counts for
/// it. Not changelogged: a run happened.
///
/// # Errors
/// A report that contradicts itself or names a task that does not exist; a database error.
pub fn record(
    conn: &Connection,
    _meta: &WriteMeta,
    report: &CheckRunReport,
    recorder: &str,
    role: RecorderRole,
) -> Result<i64> {
    let r = normalized(report)?;
    if r.source == CheckSource::Ci {
        let existing: Option<i64> = conn
            .prepare_cached(
                "SELECT id FROM check_runs WHERE source = 'ci' AND repo = ?1 AND url = ?2",
            )?
            .query_row(params![r.repo, r.url], |row| row.get(0))
            .optional()?;
        if let Some(id) = existing {
            conn.prepare_cached(
                "UPDATE check_runs SET run_id = ?2, run_attempt = coalesce(run_attempt, ?3)
                  WHERE id = ?1 AND run_id IS NULL",
            )?
            .execute(params![id, run_id_of(&r), r.run_attempt])?;
            return Ok(id);
        }
    }
    let task = match r.task.as_deref() {
        None => None,
        Some(uid) => Some(
            crate::task::resolve_ref(conn, uid)?
                .ok_or_else(|| jkb_types::Error::NotFound(format!("no task `{uid}`")))?,
        ),
    };
    let to_json = |e: serde_json::Error| invalid(format!("cannot store the run: {e}"));
    let steps = r
        .steps
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(to_json)?;
    let scope = r
        .scope
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(to_json)?;
    let artifacts = r
        .artifacts
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(to_json)?;
    let duration = r
        .duration_ms
        .map(i64::try_from)
        .transpose()
        .map_err(|_| invalid("duration_ms is out of range"))?;
    let id: i64 = conn
        .prepare_cached(
            "INSERT INTO check_runs (repo, source, command, cwd, commit_sha, tree, base, clean,
                 outcome, exit_code, duration_ms, steps, excerpt, url, forge, artifacts, task_id,
                 recorder, recorder_role, started_at, recorded_at, scope, run_id, run_attempt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18, ?19, ?20, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?21, ?22, ?23)
             RETURNING id",
        )?
        .query_row(
            params![
                r.repo,
                r.source.as_str(),
                r.command,
                r.cwd,
                r.commit_sha,
                r.tree,
                r.base,
                r.clean,
                r.outcome.as_str(),
                r.exit_code,
                duration,
                steps,
                r.excerpt,
                r.url,
                r.forge,
                artifacts,
                task.map(ItemId::get),
                recorder,
                role.as_str(),
                r.started_at,
                scope,
                run_id_of(&r),
                r.run_attempt,
            ],
            |row| row.get(0),
        )?;
    Ok(id)
}

/// The prefix of a finish key: `c_<run id>_<64 hex>`.
pub const FINISH_KEY_PREFIX: &str = "c_";

/// The most rows one recorder may hold `running` at once, so a loop of begins cannot fill the table.
pub const MAX_RUNNING_PER_RECORDER: i64 = 64;

/// How long an allocated row may wait for its fill, from its start: past it the key finishes
/// nothing, and the sweep ([`abandon_expired`]) marks the row abandoned.
pub const FINISH_WINDOW: &str = "-1 day";

/// The moment a day before now, in the stored timestamp form: a running row that started at or
/// before it is past its [`FINISH_WINDOW`].
const EXPIRY: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 day')";

/// The run id a finish key names, when `key` has the shape `c_<id>_<64 lowercase hex>`: a
/// key that does not is a miss with no database read.
#[must_use]
pub fn parse_finish_key(key: &str) -> Option<i64> {
    let rest = key.strip_prefix(FINISH_KEY_PREFIX)?;
    let (id, secret) = rest.split_once('_')?;
    let well_formed_id = !id.is_empty()
        && id.len() <= 19
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit());
    let well_formed_secret = secret.len() == 64
        && secret
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !(well_formed_id && well_formed_secret) {
        return None;
    }
    id.parse().ok().filter(|id: &i64| *id > 0)
}

/// What [`allocate`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allocation {
    /// The row `check.begin` allocated, and the finish key that fills it — held by the run in
    /// memory only.
    Allocated {
        /// The row.
        id: i64,
        /// `c_<id>_<secret>`. Only its hash is stored.
        key: String,
    },
    /// Nothing: the recorder already holds this many running rows, at least
    /// [`MAX_RUNNING_PER_RECORDER`].
    AtCap {
        /// How many.
        running: i64,
    },
}

/// Allocate the `running` row of a local run `head` begins, as `recorder` in `role`, with a fresh
/// single-use finish key whose hash the row keeps. The head is validated as a report would be.
///
/// Allocates nothing, answering [`Allocation::AtCap`], when `recorder` already holds
/// [`MAX_RUNNING_PER_RECORDER`] rows running within their day.
///
/// # Errors
/// A head that would not make a valid run; a task that does not exist; no randomness; a database
/// error.
pub fn allocate(
    conn: &Connection,
    _meta: &WriteMeta,
    head: &CheckRunHead,
    recorder: &str,
    role: RecorderRole,
) -> Result<Allocation> {
    // Validated as the finished run would be, with a placeholder tail that adds nothing to check.
    let probe = CheckRunReport::from_parts(
        head.clone(),
        CheckRunTail {
            outcome: CheckOutcome::Cancelled,
            exit_code: None,
            duration_ms: None,
            steps: None,
            scope: None,
            excerpt: None,
            clean_after: true,
            from_file: false,
        },
    );
    let r = normalized(&probe)?;
    let running: i64 = conn
        .prepare_cached(&format!(
            "SELECT count(*) FROM check_runs
              WHERE state = 'running' AND recorder = ?1 AND started_at > {EXPIRY}"
        ))?
        .query_row([recorder], |row| row.get(0))?;
    if running >= MAX_RUNNING_PER_RECORDER {
        return Ok(Allocation::AtCap { running });
    }
    let task = match r.task.as_deref() {
        None => None,
        Some(uid) => Some(
            crate::task::resolve_ref(conn, uid)?
                .ok_or_else(|| jkb_types::Error::NotFound(format!("no task `{uid}`")))?,
        ),
    };
    let id: i64 = conn
        .prepare_cached(
            "INSERT INTO check_runs (repo, source, command, cwd, commit_sha, tree, base, clean,
                 task_id, recorder, recorder_role, started_at, recorded_at, state)
             VALUES (?1, 'local', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'running')
             RETURNING id",
        )?
        .query_row(
            params![
                r.repo,
                r.command,
                r.cwd,
                r.commit_sha,
                r.tree,
                r.base,
                head.clean_before,
                task.map(ItemId::get),
                recorder,
                role.as_str(),
                r.started_at,
            ],
            |row| row.get(0),
        )?;
    let key = format!("{FINISH_KEY_PREFIX}{id}_{}", crate::roles::fresh_token()?);
    conn.prepare_cached("UPDATE check_runs SET finish_key_hash = ?2 WHERE id = ?1")?
        .execute(params![id, crate::roles::token_hash(&key)])?;
    Ok(Allocation::Allocated { id, key })
}

/// Whether the finish key whose hash is `key_hash` still fills row `run_id`: the row is running, the
/// hash is its own, and it started less than a day ago. What `jkb serve` asks of a `c_` bearer — one
/// primary-key read.
///
/// # Errors
/// A database error.
pub fn finish_key_live(conn: &Connection, run_id: i64, key_hash: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT 1 FROM check_runs
              WHERE id = ?1 AND state = 'running' AND finish_key_hash = ?2
                AND started_at > {EXPIRY}"
        ))?
        .query_row(params![run_id, key_hash], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Fill the running row `run_id` with what its run produced, through the finish key whose hash is
/// `key_hash` — **the** rule, whoever presents the key: its run's post (`check.finish`), the daemon
/// collecting a dropped result, or `jkb check record --file`.
///
/// One conditional update does it, and clears the hash, so the key fills the row once even when a
/// post and a drop race. Not changelogged: a run happened, as [`record`]'s insert is not.
///
/// # Errors
/// [`jkb_types::Error::NotFound`] — saying which — for no such row, a row already filled, abandoned
/// or past its day, and a key that is not its own; a tail that makes an invalid run; a database
/// error.
pub fn finish_by_key(
    conn: &Connection,
    _meta: &WriteMeta,
    run_id: i64,
    key_hash: &str,
    tail: CheckRunTail,
    via: FinishedVia,
) -> Result<i64> {
    let refused = |why: &str| -> crate::Error {
        jkb_types::Error::NotFound(format!("check run #{run_id} {why}")).into()
    };
    let unfinished = match get_stored(conn, run_id)? {
        None => return Err(refused("does not exist")),
        Some(StoredRun::Finished(_)) => {
            return Err(refused("is already finished: its key is spent"))
        }
        Some(StoredRun::Unfinished(u)) if u.state == RunState::Abandoned => {
            return Err(refused("was abandoned unfinished"))
        }
        Some(StoredRun::Unfinished(u)) => *u,
    };
    let head = CheckRunHead {
        repo: unfinished.repo,
        command: unfinished.command,
        cwd: unfinished.cwd,
        commit_sha: unfinished.commit_sha,
        tree: unfinished.tree,
        base: unfinished.base,
        task: None,
        started_at: unfinished.started_at,
        clean_before: true,
    };
    let r = normalized(&CheckRunReport::from_parts(head, tail))?;
    let to_json = |e: serde_json::Error| invalid(format!("cannot store the run: {e}"));
    let steps = r
        .steps
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(to_json)?;
    let scope = r
        .scope
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(to_json)?;
    let duration = r
        .duration_ms
        .map(i64::try_from)
        .transpose()
        .map_err(|_| invalid("duration_ms is out of range"))?;
    let filled = conn
        .prepare_cached(&format!(
            "UPDATE check_runs SET state = 'finished', outcome = ?3, exit_code = ?4,
                 duration_ms = ?5, steps = ?6, scope = ?7, excerpt = ?8, clean = clean AND ?9,
                 finished_via = ?10, finish_key_hash = NULL,
                 recorded_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE id = ?1 AND state = 'running' AND finish_key_hash = ?2
                AND started_at > {EXPIRY}"
        ))?
        .execute(params![
            run_id,
            key_hash,
            r.outcome.as_str(),
            r.exit_code,
            duration,
            steps,
            scope,
            r.excerpt,
            r.clean,
            via.as_str(),
        ])?;
    if filled == 1 {
        Ok(run_id)
    } else {
        Err(refused(
            "is not filled by this key: the key is wrong, or the run is past its day",
        ))
    }
}

/// Mark every row still running a day after its start abandoned, clearing its key: housekeeping,
/// since [`finish_key_live`] and [`finish_by_key`] refuse such a row already. Answers how many.
///
/// # Errors
/// A database error.
pub fn abandon_expired(conn: &Connection, _meta: &WriteMeta) -> Result<usize> {
    Ok(conn
        .prepare_cached(&format!(
            "UPDATE check_runs SET state = 'abandoned', finish_key_hash = NULL,
                 recorded_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE state = 'running' AND started_at <= {EXPIRY}"
        ))?
        .execute([])?)
}

/// The variable that moves the drop directory's root, on both sides, as `JKB_TRACE_DIR` moves the
/// trace spool's.
pub const RESULTS_DIR_VAR: &str = "JKB_CHECK_RESULTS_DIR";

/// Where a run drops a result it could not post, and where `jkb serve` collects it:
/// `$JKB_CHECK_RESULTS_DIR`, else `$HOME/.jkb/logs/check-results`. The dev container binds the host's
/// `~/.jkb/logs` at its own `~/.jkb/logs`, so the client's root is the daemon's; each daemon reads
/// only its own port's subdirectory. `None` with neither set.
#[must_use]
pub fn results_root() -> Option<std::path::PathBuf> {
    if let Some(d) = std::env::var_os(RESULTS_DIR_VAR).filter(|d| !d.is_empty()) {
        return Some(std::path::PathBuf::from(d));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| std::path::Path::new(&h).join(".jkb/logs/check-results"))
}

/// The run id as stored: [`normalized`] already refused one past `i64`.
fn run_id_of(r: &CheckRunReport) -> Option<i64> {
    r.run_id.and_then(|id| i64::try_from(id).ok())
}

const COLUMNS: &str = "c.id, c.repo, c.source, c.command, c.cwd, c.commit_sha, c.tree, c.base,
    c.clean, c.outcome, c.exit_code, c.duration_ms, c.steps, c.excerpt, c.url, c.forge,
    c.artifacts, i.uid, c.recorder, c.recorder_role, c.started_at, c.recorded_at, c.waived_by,
    c.waived_at, c.scope, c.run_id, c.run_attempt, c.state, c.finished_via";

fn corrupt(what: &str, value: &str) -> rusqlite::Error {
    rusqlite::Error::InvalidColumnType(
        0,
        format!("check_runs.{what} = {value}"),
        rusqlite::types::Type::Text,
    )
}

fn json_col<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    i: usize,
) -> rusqlite::Result<Option<T>> {
    let raw: Option<String> = row.get(i)?;
    raw.map(|s| {
        serde_json::from_str(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e))
        })
    })
    .transpose()
}

/// A stored row, as the type that says what it holds: a [`CheckRun`] has an outcome, so a row that
/// is still running, or was abandoned, can only be an [`UnfinishedRun`] — every reader matches both
/// arms, and none can mistake one for a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredRun {
    /// A result.
    Finished(Box<CheckRun>),
    /// Begun and not filled: running, or abandoned.
    Unfinished(Box<UnfinishedRun>),
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<StoredRun> {
    let source: String = row.get(2)?;
    let role: String = row.get(19)?;
    let state: String = row.get(27)?;
    let state = RunState::parse(&state).ok_or_else(|| corrupt("state", &state))?;
    let recorder_role =
        RecorderRole::parse(&role).ok_or_else(|| corrupt("recorder_role", &role))?;
    if state != RunState::Finished {
        let tree: Option<String> = row.get(6)?;
        return Ok(StoredRun::Unfinished(Box::new(UnfinishedRun {
            id: row.get(0)?,
            state,
            repo: row.get(1)?,
            command: row.get(3)?,
            cwd: row.get(4)?,
            commit_sha: row.get(5)?,
            tree: tree.ok_or_else(|| corrupt("tree", "NULL"))?,
            base: row.get(7)?,
            task: row.get(17)?,
            recorder: row.get(18)?,
            recorder_role,
            started_at: row.get(20)?,
        })));
    }
    let outcome: Option<String> = row.get(9)?;
    let outcome = outcome.unwrap_or_default();
    let duration: Option<i64> = row.get(11)?;
    let via: Option<String> = row.get(28)?;
    let finished_via = via
        .map(|v| FinishedVia::parse(&v).ok_or_else(|| corrupt("finished_via", &v)))
        .transpose()?;
    Ok(StoredRun::Finished(Box::new(CheckRun {
        id: row.get(0)?,
        report: CheckRunReport {
            repo: row.get(1)?,
            source: CheckSource::parse(&source).ok_or_else(|| corrupt("source", &source))?,
            command: row.get(3)?,
            cwd: row.get(4)?,
            commit_sha: row.get(5)?,
            tree: row.get(6)?,
            base: row.get(7)?,
            clean: row.get(8)?,
            outcome: CheckOutcome::parse(&outcome).ok_or_else(|| corrupt("outcome", &outcome))?,
            exit_code: row.get(10)?,
            duration_ms: duration.and_then(|d| u64::try_from(d).ok()),
            steps: json_col::<Vec<CheckStep>>(row, 12)?,
            scope: json_col::<Vec<CheckStep>>(row, 24)?,
            excerpt: row.get(13)?,
            url: row.get(14)?,
            forge: row.get(15)?,
            artifacts: json_col::<Vec<CheckArtifact>>(row, 16)?,
            run_id: row
                .get::<_, Option<i64>>(25)?
                .and_then(|id| u64::try_from(id).ok()),
            run_attempt: row
                .get::<_, Option<i64>>(26)?
                .and_then(|a| u32::try_from(a).ok()),
            task: row.get(17)?,
            started_at: row.get(20)?,
        },
        recorder: row.get(18)?,
        recorder_role,
        recorded_at: row.get(21)?,
        waived_by: row.get(22)?,
        waived_at: row.get(23)?,
        state,
        finished_via,
    })))
}

/// The finished run of a stored row, `None` for an unfinished one.
fn finished_only(run: StoredRun) -> Option<CheckRun> {
    match run {
        StoredRun::Finished(run) => Some(*run),
        StoredRun::Unfinished(_) => None,
    }
}

/// One stored row, by id, finished or not.
///
/// # Errors
/// A database error.
pub fn get_stored(conn: &Connection, id: i64) -> Result<Option<StoredRun>> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM check_runs c LEFT JOIN items i ON i.id = c.task_id
             WHERE c.id = ?1"
        ))?
        .query_row([id], from_row)
        .optional()?)
}

/// One finished run, by id: `None` for no such row, and for a row still running or abandoned
/// ([`get_stored`] reads either).
///
/// # Errors
/// A database error.
pub fn get(conn: &Connection, id: i64) -> Result<Option<CheckRun>> {
    Ok(get_stored(conn, id)?.and_then(finished_only))
}

/// Every stored row of `repo` matching any of `selectors`, newest first.
fn stored(conn: &Connection, repo: &str, selectors: &[Selector<'_>]) -> Result<Vec<StoredRun>> {
    let id = |r: &StoredRun| match r {
        StoredRun::Finished(r) => r.id,
        StoredRun::Unfinished(r) => r.id,
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM check_runs c LEFT JOIN items i ON i.id = c.task_id
         WHERE c.repo = ?1 AND (c.commit_sha = ?2 OR c.tree = ?3)
         ORDER BY c.id DESC"
    ))?;
    let mut out: Vec<StoredRun> = Vec::new();
    for sel in selectors {
        let (commit, tree) = match sel {
            Selector::Commit(c) => (Some(c.to_ascii_lowercase()), None),
            Selector::Tree(t) => (None, Some(t.to_ascii_lowercase())),
        };
        for run in stmt.query_map(params![repo, commit, tree], from_row)? {
            let run = run?;
            if !out.iter().any(|r| id(r) == id(&run)) {
                out.push(run);
            }
        }
    }
    out.sort_by_key(|r| std::cmp::Reverse(id(r)));
    Ok(out)
}

/// The finished runs of `repo` matching any of `selectors`, local and CI side by side, newest
/// first. A row still running or abandoned is [`show_unfinished`]'s.
///
/// # Errors
/// A database error.
pub fn show(conn: &Connection, repo: &str, selectors: &[Selector<'_>]) -> Result<Vec<CheckRun>> {
    Ok(stored(conn, repo, selectors)?
        .into_iter()
        .filter_map(finished_only)
        .collect())
}

/// The rows of `repo` matching any of `selectors` that `check.begin` allocated and nothing filled:
/// running, or abandoned. Newest first.
///
/// # Errors
/// A database error.
pub fn show_unfinished(
    conn: &Connection,
    repo: &str,
    selectors: &[Selector<'_>],
) -> Result<Vec<UnfinishedRun>> {
    Ok(stored(conn, repo, selectors)?
        .into_iter()
        .filter_map(|r| match r {
            StoredRun::Finished(_) => None,
            StoredRun::Unfinished(r) => Some(*r),
        })
        .collect())
}

/// Why `run` may not vouch for a landing of `head`, or `None` when it may: **the** row-side rule of
/// a recorded landing, every clause named.
///
/// It must be a local row of exactly `head` (the commit, not only the tree: the review binds the
/// commit), by one of [`LANDING_RECORDERS`], finished, passing with exit 0, clean before and after,
/// with a recorded base and scope, and its command must read back as an argv
/// ([`jkb_types::check::shell_split`]) that runs `scripts/check.sh` with `--fast`
/// ([`jkb_types::check::is_fast_tier`]).
#[must_use]
pub fn landing_refusal(run: &CheckRun, head: &str) -> Option<String> {
    let r = &run.report;
    let why = if r.source != CheckSource::Local {
        "it is a CI job, not a local run".to_owned()
    } else if !r.commit_sha.eq_ignore_ascii_case(head) {
        format!("it ran on commit {}, not the head", r.commit_sha)
    } else if !LANDING_RECORDERS.contains(&run.recorder_role) {
        format!(
            "it was recorded by a {}, and only an operator, implementer, reviewer or land runner's \
             run vouches for a landing",
            run.recorder_role.as_str()
        )
    } else if run.state != RunState::Finished {
        format!("it is {}, not finished", run.state.as_str())
    } else if r.outcome != CheckOutcome::Pass {
        format!("it did not pass ({})", r.outcome.as_str())
    } else if r.exit_code != Some(0) {
        "it names no exit 0".to_owned()
    } else if !r.clean {
        "its tree was not clean before and after".to_owned()
    } else if r.base.is_none() {
        "it recorded no base".to_owned()
    } else if r.scope.is_none() {
        "it recorded no scope".to_owned()
    } else if !jkb_types::check::shell_split(&r.command)
        .is_some_and(|argv| jkb_types::check::is_fast_tier(&argv))
    {
        format!(
            "its command `{}` is not scripts/check.sh's fast tier (`--fast`)",
            r.command
        )
    } else {
        return None;
    };
    Some(format!("check run #{}: {why}", run.id))
}

/// The newest run of `repo` on exactly commit `head` that may vouch for a landing of it
/// ([`landing_refusal`] is `None`), by when it started. The newest QUALIFYING row wins: a later run
/// that fails some clause does not hide an earlier qualifying pass of the same commit, since both ran
/// on the same bytes.
///
/// # Errors
/// A database error.
pub fn landing_pass(conn: &Connection, repo: &str, head: &str) -> Result<Option<CheckRun>> {
    Ok(landing_candidates(conn, repo, head)?
        .into_iter()
        .find(|run| landing_refusal(run, head).is_none()))
}

/// Why no run of `repo` on `head` vouches for a landing of it: the newest run's refusal, or that
/// none is recorded. `None` when [`landing_pass`] finds one.
///
/// # Errors
/// A database error.
pub fn no_landing_pass(conn: &Connection, repo: &str, head: &str) -> Result<Option<String>> {
    let runs = landing_candidates(conn, repo, head)?;
    if runs.iter().any(|run| landing_refusal(run, head).is_none()) {
        return Ok(None);
    }
    let unfinished = show_unfinished(conn, repo, &[Selector::Commit(head)])?;
    Ok(Some(match (runs.first(), unfinished.first()) {
        (Some(run), _) => landing_refusal(run, head).unwrap_or_default(),
        (None, Some(u)) => format!(
            "check run #{}: it is {}, not finished",
            u.id,
            u.state.as_str()
        ),
        (None, None) => format!("no check run is recorded on {head}"),
    }))
}

/// Every finished row of `repo` on commit `head`, newest started first.
fn landing_candidates(conn: &Connection, repo: &str, head: &str) -> Result<Vec<CheckRun>> {
    let mut runs = show(conn, repo, &[Selector::Commit(head)])?;
    runs.retain(|r| r.report.commit_sha.eq_ignore_ascii_case(head));
    runs.sort_by(|a, b| {
        b.report
            .started_at
            .cmp(&a.report.started_at)
            .then(b.id.cmp(&a.id))
    });
    Ok(runs)
}

/// Whether a reviewer may reuse a recorded run of `command` in `cwd` on `tree`, measured against
/// `base`, instead of running it again — **the** rule, so no template or caller restates it.
///
/// Takes the newest finished local row from a [`TRUSTED_LOCAL`] recorder matching all five, and
/// answers [`Reuse::Reusable`] when it passed on a clean tree, with its skipped steps; otherwise
/// [`Reuse::Rerun`] with why. The newest decides, so a later failure is never hidden behind an older
/// pass. A CI row never satisfies it, and a waiver changes nothing here.
///
/// **Newest is by when the run started, not by its id.** An allocated row's id follows its begin,
/// but a run whose begin failed is recorded whole at its end, under a later id than a run that
/// started after it. A row still running or abandoned holds no result and is never read, so a newer
/// run in progress does not hide an older finished pass.
///
/// **The five are not the run's scope.** A change-scoped check measures what changed from a
/// `--base` ref, and a ref moves: the same tree, command and merge-base can reach `ui/` today when
/// the run reached nothing there. So a run that skipped steps and recorded no scope is
/// [`RerunReason::Unscoped`], and one that recorded a scope is granted here only provisionally:
/// the caller, who can run the command, asks it for the asking checkout's scope and passes the
/// grant through [`cover`].
///
/// # Errors
/// A database error.
pub fn reusable(
    conn: &Connection,
    repo: &str,
    tree: &str,
    command: &str,
    cwd: &str,
    base: Option<&str>,
) -> Result<Reuse> {
    let trusted: Vec<String> = TRUSTED_LOCAL
        .iter()
        .map(|r| format!("'{}'", r.as_str()))
        .collect();
    // The role list is this module's own constant, never a caller's value; everything else binds.
    let newest = conn
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM check_runs c LEFT JOIN items i ON i.id = c.task_id
             WHERE c.source = 'local' AND c.state = 'finished' AND c.repo = ?1 AND c.tree = ?2
               AND c.command = ?3 AND c.cwd = ?4 AND c.base IS ?5 AND c.recorder_role IN ({})
             ORDER BY c.started_at DESC, c.id DESC LIMIT 1",
            trusted.join(", ")
        ))?
        .query_row(
            params![
                repo,
                tree.to_ascii_lowercase(),
                command,
                cwd,
                base.map(str::to_ascii_lowercase)
            ],
            from_row,
        )
        .optional()?
        .and_then(finished_only);
    Ok(decide(newest))
}

/// The verdict on the newest matching run.
fn decide(newest: Option<CheckRun>) -> Reuse {
    let Some(run) = newest else {
        return Reuse::Rerun {
            reason: RerunReason::NoRun,
            newest: None,
            uncovered: Vec::new(),
            detail: None,
        };
    };
    let reason = match run.report.outcome {
        CheckOutcome::Pass if run.report.clean => {
            let skipped = run.skipped();
            if run.report.scope.is_none() && !skipped.is_empty() {
                return unscoped(Box::new(run), skipped);
            }
            return Reuse::Reusable {
                run: Box::new(run),
                skipped,
            };
        }
        CheckOutcome::Pass => RerunReason::Dirty,
        CheckOutcome::Fail => RerunReason::Failed,
        CheckOutcome::Cancelled => RerunReason::Cancelled,
        CheckOutcome::Skip => RerunReason::Skipped,
    };
    Reuse::Rerun {
        reason,
        newest: Some(Box::new(run)),
        uncovered: Vec::new(),
        detail: None,
    }
}

/// [`RerunReason::Unscoped`]: `run` skipped `skipped` and recorded no scope to say this tree's
/// change does not need them.
fn unscoped(run: Box<CheckRun>, skipped: Vec<CheckStep>) -> Reuse {
    let uncovered = skipped
        .into_iter()
        .map(|s| Uncovered {
            step: s.name,
            skipped: s.detail,
            needs: Some("may need it: the run recorded no scope to say otherwise".to_owned()),
            reached: None,
        })
        .collect();
    Reuse::Rerun {
        reason: RerunReason::Unscoped,
        newest: Some(run),
        uncovered,
        detail: None,
    }
}

/// Hold a [`reusable`] grant to the asking checkout's scope: `plan` asks the check command what
/// this checkout's change runs and skips (`$JKB_CHECK_PLAN`), and it is asked only for a granted run
/// that recorded a scope — the proof that this command, on this very tree, answers one. Any other
/// verdict passes through unchanged.
///
/// Every step the asking scope runs must have been run by the recorded scope, over at least the
/// asking step's reach: one it skipped (or does not name), or ran over a narrower reach — fewer
/// crates, fewer shell suites ([`missing_reach`]) — is [`RerunReason::Uncovered`], naming the step,
/// what the run left out, and what this checkout changes that needs it. A scope that cannot be
/// computed, is empty, or reports a step whose scope check failed is [`RerunReason::ScopeUnknown`]:
/// unknown is never covered. A step the recorded scope ran and the run then skipped for its machine
/// ("pnpm not found") stays in the grant's `skipped`, for the reviewer to cover as before.
///
/// **A grant with no recorded scope that skipped steps is [`RerunReason::Unscoped`] here too**, not
/// only in [`reusable`]: a daemon that predates the scope answers `check.reuse` by its older rule and
/// grants such a run, so the rule holds whatever the daemon's version.
#[must_use]
pub fn cover(
    reuse: Reuse,
    plan: impl FnOnce() -> std::result::Result<Vec<CheckStep>, String>,
) -> Reuse {
    let Reuse::Reusable { run, skipped } = reuse else {
        return reuse;
    };
    let Some(recorded) = run.report.scope.as_deref() else {
        if skipped.is_empty() {
            return Reuse::Reusable { run, skipped };
        }
        return unscoped(run, skipped);
    };
    let unknown = |run, why: String| Reuse::Rerun {
        reason: RerunReason::ScopeUnknown,
        newest: Some(run),
        uncovered: Vec::new(),
        detail: Some(why),
    };
    let asking = match plan() {
        Ok(steps) if steps.is_empty() => {
            return unknown(run, "the check wrote no scope for this checkout".to_owned())
        }
        Ok(steps) => steps,
        Err(why) => return unknown(run, why),
    };
    if let Some(failed) = asking.iter().find(|s| s.status == StepStatus::Fail) {
        let why = format!(
            "the scope check of {} failed{}",
            failed.name,
            failed
                .detail
                .as_deref()
                .map(|d| format!(": {d}"))
                .unwrap_or_default()
        );
        return unknown(run, why);
    }
    let uncovered: Vec<Uncovered> = asking
        .iter()
        .filter(|s| s.status == StepStatus::Pass)
        .filter_map(|needed| {
            let had = recorded.iter().find(|r| r.name == needed.name);
            match had {
                Some(r) if r.status == StepStatus::Pass => {
                    missing_reach(r.reach.as_deref(), needed.reach.as_deref()).map(|missing| {
                        Uncovered {
                            step: needed.name.clone(),
                            skipped: None,
                            reached: Some(r.reach.clone().unwrap_or_default()),
                            needs: Some(format!(
                                "reaches {} too{}",
                                missing.join(", "),
                                needed
                                    .detail
                                    .as_deref()
                                    .map(|d| format!(" ({d})"))
                                    .unwrap_or_default()
                            )),
                        }
                    })
                }
                Some(r) => Some(Uncovered {
                    step: needed.name.clone(),
                    skipped: r.detail.clone(),
                    needs: needed.detail.clone(),
                    reached: None,
                }),
                None => Some(Uncovered {
                    step: needed.name.clone(),
                    skipped: Some("its scope has no such step".to_owned()),
                    needs: needed.detail.clone(),
                    reached: None,
                }),
            }
        })
        .collect();
    if uncovered.is_empty() {
        Reuse::Reusable { run, skipped }
    } else {
        Reuse::Rerun {
            reason: RerunReason::Uncovered,
            newest: Some(run),
            uncovered,
            detail: None,
        }
    }
}

/// The operator waives a failing CI row (or, with `clear`, takes the waiver back): a changelogged
/// update, so `jkb undo` restores what it replaced. A waiver touches only the staging branch's CI
/// state; [`reusable`] never reads it.
///
/// # Errors
/// No such run, a run that is not a failing CI job, or a database error.
pub fn waive(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    operator: &str,
    clear: bool,
) -> Result<CheckRun> {
    let run =
        get(conn, id)?.ok_or_else(|| jkb_types::Error::NotFound(format!("no check run #{id}")))?;
    if run.report.source != CheckSource::Ci {
        return Err(invalid(format!(
            "check run #{id} is a local run: only a CI job's failure is waived"
        )));
    }
    if run.report.outcome != CheckOutcome::Fail {
        return Err(invalid(format!(
            "check run #{id} did not fail ({}): only a failure is waived",
            run.report.outcome.as_str()
        )));
    }
    let before = json!({ "waived_by": run.waived_by, "waived_at": run.waived_at });
    let (by, at): (Option<String>, Option<String>) = if clear {
        (None, None)
    } else {
        let at: String =
            conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
                r.get(0)
            })?;
        (Some(operator.to_owned()), Some(at))
    };
    if clear && run.waived_by.is_none() {
        // Clearing what is not waived writes nothing.
        return Ok(run);
    }
    conn.prepare_cached("UPDATE check_runs SET waived_by = ?2, waived_at = ?3 WHERE id = ?1")?
        .execute(params![id, by, at])?;
    let after: Value = json!({ "waived_by": by, "waived_at": at });
    changelog::upsert(
        conn,
        meta,
        CHECK_RUNS,
        &id.to_string(),
        Some(&before),
        Some(&after),
    )?;
    get(conn, id)?.ok_or_else(|| jkb_types::Error::NotFound(format!("no check run #{id}")).into())
}

#[cfg(test)]
mod tests;
