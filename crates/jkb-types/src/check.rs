//! The check-run record's vocabulary: "this command ran on this exact tree, by this recorder, with
//! this result". Local runs (`jkb check run`) and CI jobs (the host's fetchers) share one shape, so
//! neither consumer adds a second record. The table is `check_runs`; the rules over it live in
//! `jkb_core::check_run`.

use serde::{Deserialize, Serialize};

/// The most steps one run records.
pub const MAX_STEPS: usize = 500;
/// The most bytes of one step's `name`.
pub const MAX_STEP_NAME: usize = 200;
/// The most bytes of one step's `detail`.
pub const MAX_STEP_DETAIL: usize = 512;
/// The most words a scope step's reach records.
pub const MAX_REACH: usize = 500;
/// The most bytes of a failing run's output tail.
pub const MAX_EXCERPT: usize = 8192;

/// Where a run happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSource {
    /// On a checkout, through `jkb check run`.
    Local,
    /// A CI job, fetched from a forge by the operator's host.
    Ci,
}

impl CheckSource {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Ci => "ci",
        }
    }

    /// The source a stored string names.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Local, Self::Ci]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// How a run ended. There is no `pending`: a row is always a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    /// It passed (exit 0).
    Pass,
    /// It failed.
    Fail,
    /// It was stopped before it finished (a signal, or a cancelled CI job).
    Cancelled,
    /// It did not run (a skipped CI job).
    Skip,
}

impl CheckOutcome {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Cancelled => "cancelled",
            Self::Skip => "skip",
        }
    }

    /// The outcome a stored string names.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Pass, Self::Fail, Self::Cancelled, Self::Skip]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// How one step of a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// It passed.
    Pass,
    /// It failed.
    Fail,
    /// It did not run; `detail` says why.
    Skip,
}

impl StepStatus {
    /// The serialized string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skip => "skip",
        }
    }
}

/// One step of a run, as the command reported it (`$JKB_CHECK_STEPS`) or a CI job listed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckStep {
    /// What the step is called.
    pub name: String,
    /// How it ended.
    pub status: StepStatus,
    /// How long it took, in whole seconds, when known.
    #[serde(default)]
    pub secs: Option<u64>,
    /// Why it was skipped or failed, when said.
    #[serde(default)]
    pub detail: Option<String>,
    /// For a scope step (`$JKB_CHECK_PLAN`) that runs: what it reaches, as data — the crates its
    /// cargo selection names (or the single word [`REACH_ALL`]), the shell suites it selects — or
    /// `None` when the step reaches the same thing whatever the change. A recorded step covers an
    /// asking one only when its reach holds every word of the asking reach
    /// ([`missing_reach`]). Never on a step the run reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach: Option<Vec<String>>,
}

/// The reach word that holds every other: the step reached everything it can.
pub const REACH_ALL: &str = "ALL";

/// What `asking` reaches that `recorded` did not, or `None` when the recorded reach covers it. An
/// asking step that states no reach reaches the same thing whatever the change, so any recorded run
/// of the step covers it; a recorded reach holding [`REACH_ALL`] covers every asking one; a recorded
/// step that states no reach covers no asking step that states one (nothing says what it reached);
/// otherwise each asking word must be in the recorded reach.
#[must_use]
pub fn missing_reach(
    recorded: Option<&[String]>,
    asking: Option<&[String]>,
) -> Option<Vec<String>> {
    let asking = asking?;
    let Some(recorded) = recorded else {
        return Some(asking.to_vec());
    };
    if recorded.iter().any(|w| w == REACH_ALL) {
        return None;
    }
    let missing: Vec<String> = asking
        .iter()
        .filter(|w| !recorded.contains(w))
        .cloned()
        .collect();
    (!missing.is_empty()).then_some(missing)
}

/// A file a CI job published (a screenshot, a log).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckArtifact {
    /// Its name.
    pub name: String,
    /// Where it is.
    pub url: String,
}

/// Who recorded a run, as the daemon derived it from the caller — never from the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecorderRole {
    /// The operator: the host CLI, or the daemon's root token.
    Operator,
    /// A coordinator session.
    Coordinator,
    /// An attested implementer, held to its task.
    Implementer,
    /// An attested reviewer, held to its task.
    Reviewer,
    /// The daemon, recording the land runner's queue run.
    LandRunner,
}

impl RecorderRole {
    /// Every recorder role.
    pub const ALL: [Self; 5] = [
        Self::Operator,
        Self::Coordinator,
        Self::Implementer,
        Self::Reviewer,
        Self::LandRunner,
    ];

    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Coordinator => "coordinator",
            Self::Implementer => "implementer",
            Self::Reviewer => "reviewer",
            Self::LandRunner => "land_runner",
        }
    }

    /// The role a stored string names.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

/// `check.record`'s body: every column of a run but its id, who recorded it and when, and the
/// waiver. `deny_unknown_fields`, so a body naming its own recorder is refused rather than believed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRunReport {
    /// The onboarded repo key (`repos/<key>`).
    pub repo: String,
    /// Where it ran.
    pub source: CheckSource,
    /// Local: the argv, shell-quoted and joined. CI: `<workflow>/<job>`.
    pub command: String,
    /// Local: the run directory relative to the checkout's top level (`""` is the root). CI: `""`.
    #[serde(default)]
    pub cwd: String,
    /// The full commit id it ran on.
    pub commit_sha: String,
    /// The commit's tree. `None` only for a CI row whose commit the host cannot resolve.
    #[serde(default)]
    pub tree: Option<String>,
    /// The merge-base with `--base`, when one was given.
    #[serde(default)]
    pub base: Option<String>,
    /// Local: nothing tracked changed and nothing untracked (not ignored) existed, at start and
    /// end. CI: always.
    pub clean: bool,
    /// How it ended.
    pub outcome: CheckOutcome,
    /// Local only: the exit status, 128+n when killed by signal n.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// How long it ran.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Per-step results, or `None` when the command gave none.
    #[serde(default)]
    pub steps: Option<Vec<CheckStep>>,
    /// The run's scope: what the command's change-scoping decided to run and to skip on this tree,
    /// as it wrote it to `$JKB_CHECK_PLAN` ([`CheckStep`]s whose `pass` means "runs"), or `None` when
    /// the command wrote none. A run that has one can be asked again, for a later checkout of the
    /// same tree, what that checkout's change reaches (`jkb check reuse`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Vec<CheckStep>>,
    /// For a failing run: the tail of its output, at most [`MAX_EXCERPT`] bytes.
    #[serde(default)]
    pub excerpt: Option<String>,
    /// CI: the job's page.
    #[serde(default)]
    pub url: Option<String>,
    /// CI: the forge adapter's name (`github`).
    #[serde(default)]
    pub forge: Option<String>,
    /// CI: what the job published.
    #[serde(default)]
    pub artifacts: Option<Vec<CheckArtifact>>,
    /// CI: the forge's numeric id of the run the job belongs to, so a waiver is judged per run. A
    /// CI row without one is refused. Not sent when absent, so a local report still reaches a daemon
    /// that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
    /// CI: which attempt of that run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_attempt: Option<u32>,
    /// The task it was run for (provenance; required of an implementer or reviewer).
    #[serde(default)]
    pub task: Option<String>,
    /// When it started (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
    pub started_at: String,
}

/// `check.begin`'s body: every field of a local run that is known before its command runs. What it
/// names is frozen at begin, and the single-use record credential `check.begin` answers can finish
/// only the run it names — `check.finish`'s [`CheckRunTail`] has no field to change any of it. No
/// `source`: a begun run is always [`CheckSource::Local`], so a CI row is never begun.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRunHead {
    /// The onboarded repo key (`repos/<key>`).
    pub repo: String,
    /// The argv, shell-quoted and joined.
    pub command: String,
    /// The run directory relative to the checkout's top level (`""` is the root).
    #[serde(default)]
    pub cwd: String,
    /// The full commit id it runs on.
    pub commit_sha: String,
    /// The commit's tree.
    pub tree: String,
    /// The merge-base with `--base`, when one was given.
    #[serde(default)]
    pub base: Option<String>,
    /// The task it is run for.
    #[serde(default)]
    pub task: Option<String>,
    /// When it started (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
    pub started_at: String,
    /// Nothing tracked changed and nothing untracked (not ignored) existed when it started.
    pub clean_before: bool,
}

/// `check.finish`'s body: only what the run produced. `deny_unknown_fields`, so a tail that tries
/// to name a tree, a command or a task is refused rather than believed — those are the head's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRunTail {
    /// How it ended.
    pub outcome: CheckOutcome,
    /// The exit status, 128+n when killed by signal n.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// How long it ran.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Per-step results, or `None` when the command gave none.
    #[serde(default)]
    pub steps: Option<Vec<CheckStep>>,
    /// The scope the command wrote to `$JKB_CHECK_PLAN`, or `None` ([`CheckRunReport::scope`]).
    /// Sent only when there is one, so a daemon that predates the field still records a run
    /// without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Vec<CheckStep>>,
    /// For a failing run: the tail of its output (cut to [`MAX_EXCERPT`] bytes when it is joined).
    #[serde(default)]
    pub excerpt: Option<String>,
    /// Nothing tracked changed and nothing untracked (not ignored) existed when it ended.
    pub clean_after: bool,
    /// Sent by `jkb check record --file` posting a saved drop, so the row says it was recorded
    /// from a file ([`FinishedVia::File`]) rather than posted by its run. Provenance only. Sent
    /// only when set, so a daemon that predates it still records a run's own post.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_file: bool,
}

impl CheckRunReport {
    /// The local run a [`CheckRunHead`] began and a [`CheckRunTail`] finished: clean only when it
    /// was clean at both ends, with the excerpt cut to its last [`MAX_EXCERPT`] bytes.
    #[must_use]
    pub fn from_parts(head: CheckRunHead, tail: CheckRunTail) -> Self {
        Self {
            repo: head.repo,
            source: CheckSource::Local,
            command: head.command,
            cwd: head.cwd,
            commit_sha: head.commit_sha,
            tree: Some(head.tree),
            base: head.base,
            clean: head.clean_before && tail.clean_after,
            outcome: tail.outcome,
            exit_code: tail.exit_code,
            duration_ms: tail.duration_ms,
            steps: tail.steps,
            scope: tail.scope,
            excerpt: tail.excerpt.map(|e| self::tail(&e, MAX_EXCERPT).to_owned()),
            url: None,
            forge: None,
            artifacts: None,
            run_id: None,
            run_attempt: None,
            task: head.task,
            started_at: head.started_at,
        }
    }
}

/// Where a check run's row stands. `check.begin` allocates it `running`; its fill makes it
/// `finished`; a row never filled within a day of its start is swept to `abandoned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Begun, and not yet filled.
    Running,
    /// A result: recorded whole, or filled.
    Finished,
    /// Begun and never filled within a day of its start.
    Abandoned,
}

impl RunState {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Abandoned => "abandoned",
        }
    }

    /// The state a stored string names.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Running, Self::Finished, Self::Abandoned]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// How an allocated row was filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishedVia {
    /// Its run posted `check.finish`.
    Post,
    /// `jkb serve` collected the result its run dropped for it.
    Drop,
    /// `jkb check record --file` posted a dropped result.
    File,
}

impl FinishedVia {
    /// The stored string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Drop => "drop",
            Self::File => "file",
        }
    }

    /// The way a stored string names.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Post, Self::Drop, Self::File]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

const fn finished() -> RunState {
    RunState::Finished
}

/// A recorded run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    /// Its id.
    pub id: i64,
    /// What was reported.
    #[serde(flatten)]
    pub report: CheckRunReport,
    /// The principal that recorded it.
    pub recorder: String,
    /// Its role.
    pub recorder_role: RecorderRole,
    /// When it was recorded.
    pub recorded_at: String,
    /// The operator who waived this failing CI row, if one did.
    #[serde(default)]
    pub waived_by: Option<String>,
    /// When.
    #[serde(default)]
    pub waived_at: Option<String>,
    /// Always [`RunState::Finished`]: a run with an outcome is a result. Carried so `--json` says so
    /// beside the unfinished rows ([`UnfinishedRun`]); absent from an older daemon's answer.
    #[serde(default = "finished")]
    pub state: RunState,
    /// How a row `check.begin` allocated was filled; `None` for one recorded whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_via: Option<FinishedVia>,
}

/// A row `check.begin` allocated that holds no result: still running, or abandoned. It has no
/// outcome, so it can never be read as a [`CheckRun`] and never be reused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnfinishedRun {
    /// Its id.
    pub id: i64,
    /// [`RunState::Running`] or [`RunState::Abandoned`].
    pub state: RunState,
    /// The onboarded repo key.
    pub repo: String,
    /// The argv, shell-quoted and joined.
    pub command: String,
    /// The run directory relative to the checkout's top level.
    pub cwd: String,
    /// The commit it runs on.
    pub commit_sha: String,
    /// The commit's tree.
    pub tree: String,
    /// The merge-base with `--base`, when one was given.
    #[serde(default)]
    pub base: Option<String>,
    /// The task it is run for.
    #[serde(default)]
    pub task: Option<String>,
    /// The principal that began it.
    pub recorder: String,
    /// Its role.
    pub recorder_role: RecorderRole,
    /// When it started.
    pub started_at: String,
}

impl CheckRun {
    /// The steps that did not pass, in order.
    #[must_use]
    pub fn not_passed(&self) -> Vec<CheckStep> {
        self.report
            .steps
            .iter()
            .flatten()
            .filter(|s| s.status != StepStatus::Pass)
            .cloned()
            .collect()
    }

    /// The steps that were skipped, in order.
    #[must_use]
    pub fn skipped(&self) -> Vec<CheckStep> {
        self.report
            .steps
            .iter()
            .flatten()
            .filter(|s| s.status == StepStatus::Skip)
            .cloned()
            .collect()
    }
}

/// The version of a [`CheckDrop`] file this build writes and reads.
pub const DROP_VERSION: u32 = 1;

/// The largest drop file `jkb serve` reads.
pub const MAX_DROP_BYTES: u64 = 256 * 1024;

/// A run's result that could not be posted, dropped for `jkb serve` to collect: the file
/// `<results root>/<port>/<run id>.json`. It carries the run's finish key, and nothing that the
/// key does not already decide: the daemon fills only the row the key names, once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckDrop {
    /// [`DROP_VERSION`].
    pub version: u32,
    /// The allocated row; also the file's name.
    pub run_id: i64,
    /// The row's finish key, `c_<run id>_<secret>`.
    pub finish_key: String,
    /// What the run produced.
    pub tail: CheckRunTail,
    /// When the run dropped it (UTC).
    pub dropped_at: String,
    /// Why its post failed.
    pub why: String,
}

/// The run id a drop file's name gives, when it is `<id>.json` with `<id>` a positive decimal of
/// at most 19 digits and no leading zero.
#[must_use]
pub fn drop_file_id(name: &str) -> Option<i64> {
    let id = name.strip_suffix(".json")?;
    let digits = !id.is_empty()
        && id.len() <= 19
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit());
    if !digits {
        return None;
    }
    id.parse().ok()
}

/// Why a reviewer must run the check itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RerunReason {
    /// No trusted local run matches the tree, command, directory and base.
    NoRun,
    /// The newest matching run failed — a later failure is never hidden behind an older pass.
    Failed,
    /// The newest matching run was made on a tree with changes git did not commit.
    Dirty,
    /// The newest matching run was stopped before it finished.
    Cancelled,
    /// The newest matching run reports it did not run.
    Skipped,
    /// The newest matching run skipped steps and recorded no scope, so nothing says this tree's
    /// change does not need them.
    Unscoped,
    /// The newest matching run's scope skipped a step this checkout's change needs
    /// ([`Uncovered`]).
    Uncovered,
    /// This checkout's scope could not be computed, so what its change needs is unknown.
    ScopeUnknown,
}

impl RerunReason {
    /// The serialized string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoRun => "no_run",
            Self::Failed => "failed",
            Self::Dirty => "dirty",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
            Self::Unscoped => "unscoped",
            Self::Uncovered => "uncovered",
            Self::ScopeUnknown => "scope_unknown",
        }
    }
}

/// Whether a reviewer may reuse a recorded run instead of running the check again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Reuse {
    /// A clean, passing run of exactly this check on exactly this tree exists.
    Reusable {
        /// The run.
        run: Box<CheckRun>,
        /// What it skipped, so the reviewer sees what it did not cover.
        skipped: Vec<CheckStep>,
    },
    /// Run it.
    Rerun {
        /// Why.
        reason: RerunReason,
        /// The newest matching run, if there is one.
        newest: Option<Box<CheckRun>>,
        /// For [`RerunReason::Unscoped`] and [`RerunReason::Uncovered`]: the steps the run did not
        /// cover.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        uncovered: Vec<Uncovered>,
        /// For [`RerunReason::ScopeUnknown`]: why the scope could not be computed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

/// A step a recorded run skipped that the asking checkout's change may need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Uncovered {
    /// The step's name.
    pub step: String,
    /// Why the recorded run skipped it, as it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// Why this checkout needs it, as its scope said (`changes ui/app/x.ts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    /// For a step the recorded run RAN over a narrower reach than this checkout's: what it reached
    /// (empty when it stated no reach), and `needs` names what this checkout reaches beyond it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached: Option<Vec<String>>,
}

impl Uncovered {
    /// The sentence `jkb check reuse` prints: `the recorded run skipped <step> (<why>) but this
    /// tree <needs>`, or, for a narrower reach, `the recorded run ran <step> over only <reached>
    /// but this tree <needs>`.
    #[must_use]
    pub fn sentence(&self) -> String {
        if let Some(reached) = &self.reached {
            let over = if reached.is_empty() {
                "with no stated reach".to_owned()
            } else {
                format!("over only {}", reached.join(", "))
            };
            let needs = self.needs.as_deref().unwrap_or("reaches more");
            return format!(
                "the recorded run ran {} {over} but this tree {needs}",
                self.step
            );
        }
        let why = self
            .skipped
            .as_deref()
            .map(|w| format!(" ({w})"))
            .unwrap_or_default();
        let needs = self.needs.as_deref().unwrap_or("needs it");
        format!(
            "the recorded run skipped {}{why} but this tree {needs}",
            self.step
        )
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for `unix_ms` milliseconds since the epoch — the shape `SQLite`'s
/// `strftime('%Y-%m-%dT%H:%M:%fZ')` writes every other timestamp in, so the two sort together.
#[must_use]
pub fn utc_timestamp(unix_ms: u64) -> String {
    const MS_PER_DAY: u64 = 86_400_000;
    let days = i64::try_from(unix_ms / MS_PER_DAY).unwrap_or(0);
    let rem = unix_ms % MS_PER_DAY;
    // Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ms:03}Z",
        h = rem / 3_600_000,
        mi = (rem % 3_600_000) / 60_000,
        s = (rem % 60_000) / 1000,
        ms = rem % 1000,
    )
}

/// The milliseconds since the epoch a [`utc_timestamp`] names, or `None` for a string that is not
/// one ([`is_utc_timestamp`]).
#[must_use]
pub fn parse_utc_ms(s: &str) -> Option<u64> {
    if !is_utc_timestamp(s) {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r).and_then(|t| t.parse::<i64>().ok());
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second, milli) = (num(11..13)?, num(14..16)?, num(17..19)?, num(20..23)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    // Howard Hinnant's `days_from_civil`.
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let ms_total = days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1000 + milli;
    u64::try_from(ms_total).ok()
}

/// Whether `s` is a timestamp in [`utc_timestamp`]'s shape.
#[must_use]
pub fn is_utc_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 24
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'.',
            23 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

/// The tail of `text`, at most `max` bytes, cut at a char boundary.
#[must_use]
pub fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// The argv as one string a shell would read back as the same words: each word kept as it is when
/// it holds only characters no shell treats specially, single-quoted otherwise. How a local run's
/// `command` is stored; [`shell_split`] reads it back.
#[must_use]
pub fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|w| {
            let plain = !w.is_empty() && w.bytes().all(is_plain_byte);
            if plain {
                w.clone()
            } else {
                format!("'{}'", w.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A byte [`shell_join`] leaves unquoted.
fn is_plain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"_-./=:,+@%^".contains(&b)
}

/// The words of a command [`shell_join`] wrote, or `None` for a string it could not have written: a
/// word separated by anything but one space, an unclosed quote, or an unquoted character it would
/// have quoted (`"`, `$`, a backslash not before `'`, …). A stored command that does not read back
/// is no argv, so nothing that decides by one ([`is_fast_tier`]) can be fooled by a shell's reading
/// of it.
#[must_use]
pub fn shell_split(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' => {
                if !started {
                    return None;
                }
                words.push(std::mem::take(&mut word));
                started = false;
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        q => word.push(q),
                    }
                }
            }
            '\\' => {
                if chars.next()? != '\'' {
                    return None;
                }
                started = true;
                word.push('\'');
            }
            c if c.is_ascii() && is_plain_byte(c as u8) => {
                started = true;
                word.push(c);
            }
            _ => return None,
        }
    }
    if !started {
        return None;
    }
    words.push(word);
    Some(words)
}

/// The program an argv runs once a leading `env` and its `NAME=value` words are set aside:
/// `env CARGO_TARGET_DIR=… ./scripts/check.sh --fast` runs `./scripts/check.sh`. `None` for an argv
/// of only those, or one whose `env` takes a flag (`env -i …`), which this does not read. With the
/// index of the program's word.
fn program_at(argv: &[String]) -> Option<(usize, &str)> {
    let first = argv.first()?;
    let is_env = std::path::Path::new(first)
        .file_name()
        .is_some_and(|n| n == "env");
    if !is_env {
        return Some((0, first));
    }
    let (i, word) = argv
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, w)| !is_assignment(w))?;
    if word.starts_with('-') {
        return None;
    }
    Some((i, word))
}

/// [`program_at`]'s program.
#[must_use]
pub fn program_of(argv: &[String]) -> Option<&str> {
    program_at(argv).map(|(_, p)| p)
}

/// Whether `word` is an `env` assignment, `NAME=value` with a shell-variable name.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// Whether `argv` runs a `scripts/check.sh` ([`program_of`]): the check jkb asks for a plan-only
/// run, and the one whose fast tier may vouch for a landing.
#[must_use]
pub fn runs_check_sh(argv: &[String]) -> bool {
    program_of(argv).is_some_and(|p| {
        let p = std::path::Path::new(p);
        p.file_name().is_some_and(|n| n == "check.sh")
            && p.parent()
                .and_then(std::path::Path::file_name)
                .is_some_and(|d| d == "scripts")
    })
}

/// Whether `argv` runs `scripts/check.sh`'s fast tier: [`runs_check_sh`], with `--fast` among the
/// words after the program.
#[must_use]
pub fn is_fast_tier(argv: &[String]) -> bool {
    runs_check_sh(argv)
        && program_at(argv).is_some_and(|(i, _)| argv[i + 1..].iter().any(|w| w == "--fast"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_joined_argv_reads_back_as_the_same_words() {
        for argv in [
            &["./scripts/check.sh", "--fast", "--base", "fleet/x"][..],
            &["sh", "-c", "exit 3"][..],
            &["echo", "it's", ""][..],
            &["a b", "'", "''", "\\", "$HOME", "x\"y"][..],
        ] {
            let joined = shell_join(&words(argv));
            assert_eq!(shell_split(&joined), Some(words(argv)), "{joined}");
        }
        assert_eq!(
            shell_join(&words(&["echo", "it's", ""])),
            r"echo 'it'\''s' ''"
        );
        // What shell_join never writes does not read back.
        for bad in [
            "", " a", "a ", "a  b", "'open", "a\"b", "$HOME", "a\\b", "a;b", "a\tb", "é",
        ] {
            assert_eq!(shell_split(bad), None, "{bad:?}");
        }
    }

    proptest::proptest! {
        #[test]
        fn any_argv_round_trips(argv in proptest::collection::vec(".*", 1..6)) {
            proptest::prop_assert_eq!(shell_split(&shell_join(&argv)), Some(argv));
        }
    }

    #[test]
    fn only_a_check_script_runs_check_sh_and_only_with_fast_is_the_fast_tier() {
        for (argv, runs, fast) in [
            (&["./scripts/check.sh", "--fast"][..], true, true),
            (&["scripts/check.sh"][..], true, false),
            (
                &["env", "CARGO_TARGET_DIR=/p", "./scripts/check.sh", "--fast"][..],
                true,
                true,
            ),
            (
                &["/usr/bin/env", "A=1", "B_2=x=y", "/r/scripts/check.sh"][..],
                true,
                false,
            ),
            // `--fast` is the check's word, not env's.
            (&["env", "A=--fast", "./scripts/check.sh"][..], true, false),
            (
                &["sh", "-c", "./scripts/check.sh --fast && ./scripts/test.sh"][..],
                false,
                false,
            ),
            (
                &["env", "-i", "./scripts/check.sh", "--fast"][..],
                false,
                false,
            ),
            (&["env", "A=1"][..], false, false),
            (&["./check.sh", "--fast"][..], false, false),
            (&["./scripts/test.sh", "--fast"][..], false, false),
            (&["./other/check.sh", "--fast"][..], false, false),
            (&[][..], false, false),
        ] {
            assert_eq!(runs_check_sh(&words(argv)), runs, "{argv:?}");
            assert_eq!(is_fast_tier(&words(argv)), fast, "{argv:?}");
        }
    }

    #[test]
    fn timestamps_match_sqlite_strftime() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00.000Z");
        // 2026-12-20T09:33:29.789Z
        assert_eq!(utc_timestamp(1_797_759_209_789), "2026-12-20T09:33:29.789Z");
        // A leap day.
        assert_eq!(utc_timestamp(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert!(is_utc_timestamp(&utc_timestamp(1_797_759_209_789)));
        for ms in [0, 951_782_400_000, 1_797_759_209_789, 4_102_444_799_999] {
            assert_eq!(parse_utc_ms(&utc_timestamp(ms)), Some(ms), "{ms}");
        }
        assert_eq!(parse_utc_ms("2026-12-20 09:33:29"), None);
        assert!(!is_utc_timestamp("2026-12-20 09:33:29"));
    }

    #[test]
    fn a_tail_never_splits_a_char() {
        assert_eq!(tail("abc", 8), "abc");
        assert_eq!(tail("abcdef", 3), "def");
        // 'é' is two bytes: a cut inside it moves forward.
        assert_eq!(tail("aéb", 2), "b");
        assert_eq!(tail("aéb", 3), "éb");
    }

    #[test]
    fn enums_round_trip_their_strings() {
        for r in RecorderRole::ALL {
            assert_eq!(RecorderRole::parse(r.as_str()), Some(r));
            assert_eq!(
                serde_json::to_value(r).unwrap(),
                serde_json::json!(r.as_str())
            );
        }
        for o in [
            CheckOutcome::Pass,
            CheckOutcome::Fail,
            CheckOutcome::Cancelled,
            CheckOutcome::Skip,
        ] {
            assert_eq!(CheckOutcome::parse(o.as_str()), Some(o));
        }
        for s in [CheckSource::Local, CheckSource::Ci] {
            assert_eq!(CheckSource::parse(s.as_str()), Some(s));
        }
    }

    fn head() -> CheckRunHead {
        CheckRunHead {
            repo: "r".into(),
            command: "true".into(),
            cwd: String::new(),
            commit_sha: "ab".repeat(20),
            tree: "cd".repeat(20),
            base: None,
            task: Some("task:x".into()),
            started_at: "2026-12-20T09:33:29.789Z".into(),
            clean_before: true,
        }
    }

    fn tail_of(clean_after: bool) -> CheckRunTail {
        CheckRunTail {
            outcome: CheckOutcome::Pass,
            exit_code: Some(0),
            duration_ms: Some(5),
            steps: None,
            scope: None,
            excerpt: None,
            clean_after,
            from_file: false,
        }
    }

    #[test]
    fn a_tail_naming_anything_the_head_froze_is_refused() {
        let ok = serde_json::to_value(tail_of(true)).unwrap();
        assert!(serde_json::from_value::<CheckRunTail>(ok.clone()).is_ok());
        for (field, value) in [
            ("tree", serde_json::json!("ef".repeat(20))),
            ("command", serde_json::json!("false")),
            ("task", serde_json::json!("task:other")),
            ("commit_sha", serde_json::json!("ef".repeat(20))),
            ("repo", serde_json::json!("other")),
            ("source", serde_json::json!("ci")),
        ] {
            let mut v = ok.clone();
            v[field] = value;
            assert!(
                serde_json::from_value::<CheckRunTail>(v).is_err(),
                "a tail carrying `{field}` parsed"
            );
        }
        let mut h = serde_json::to_value(head()).unwrap();
        h["source"] = serde_json::json!("ci");
        assert!(
            serde_json::from_value::<CheckRunHead>(h).is_err(),
            "a head names no source"
        );
    }

    #[test]
    fn a_joined_run_is_clean_only_when_both_ends_were() {
        for (before, after) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut h = head();
            h.clean_before = before;
            let r = CheckRunReport::from_parts(h, tail_of(after));
            assert_eq!(r.clean, before && after, "{before} {after}");
            assert_eq!(r.source, CheckSource::Local);
            assert_eq!(r.tree.as_deref(), Some("cd".repeat(20).as_str()));
            assert_eq!(r.task.as_deref(), Some("task:x"));
            assert!(r.url.is_none() && r.forge.is_none() && r.artifacts.is_none());
        }
        let mut t = tail_of(true);
        t.excerpt = Some("x".repeat(MAX_EXCERPT + 10));
        let r = CheckRunReport::from_parts(head(), t);
        assert_eq!(r.excerpt.map(|e| e.len()), Some(MAX_EXCERPT));
    }

    #[test]
    fn a_step_with_an_unknown_status_or_field_is_refused() {
        assert!(serde_json::from_str::<CheckStep>(r#"{"name":"a","status":"pass"}"#).is_ok());
        assert!(serde_json::from_str::<CheckStep>(r#"{"name":"a","status":"ok"}"#).is_err());
        assert!(
            serde_json::from_str::<CheckStep>(r#"{"name":"a","status":"pass","x":1}"#).is_err()
        );
    }
}
