//! A landing's vocabulary, shared by the daemon that records it (`jkb_core::exec::land`), the api
//! that admits it (`jkb_api::land`) and the land runner that runs it (`jkb-land`): the types, the
//! embedded merge queue and its hash, and the pure checks every side applies alike. Nothing here
//! touches a file, a process or the network, which is what lets the runner's crate depend on it.

use serde::{Deserialize, Serialize};

mod profile;

pub use profile::{
    command_problem, path_problem, Fetch, Fetcher, LandProfile, Need, Pin, ProfileKind, Tool,
    MAX_COMMAND_BYTES, MAX_FETCHERS, MAX_PATH_BYTES,
};

/// jkb's own copy of the merge queue, embedded at build time: what a land runner runs, never the
/// checkout's `scripts/merge-queue.sh`, which the requesting coordinator can write.
pub const MERGE_QUEUE_SCRIPT: &str = include_str!("../../../../scripts/merge-queue.sh");

/// jkb's own fetch script, embedded like the queue: what a `command` profile's FETCH jail runs over
/// the declared lockfiles, never a copy from any checkout.
pub const FETCH_SCRIPT: &str = include_str!("../../../../scripts/land-fetch.sh");

/// The blake3 of BOTH embedded scripts ([`MERGE_QUEUE_SCRIPT`] and [`FETCH_SCRIPT`], via
/// [`scripts_blake3`]), 64 hex digits: recorded on every landing it admits, and compared by the
/// runner and the gate with the copies they run, so one admission pin still means "both run one
/// copy".
#[must_use]
pub fn script_blake3() -> String {
    scripts_blake3(MERGE_QUEUE_SCRIPT.as_bytes(), FETCH_SCRIPT.as_bytes())
}

/// The blake3 of the queue's bytes and the fetch script's, each length-prefixed so no split of one
/// concatenation hashes like another: how [`script_blake3`] is computed, for copies read back.
#[must_use]
pub fn scripts_blake3(queue: &[u8], fetch: &[u8]) -> String {
    let mut h = blake3::Hasher::new();
    for part in [queue, fetch] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().to_hex().to_string()
}

/// The blake3 of `bytes`, 64 hex digits.
#[must_use]
pub fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// The program a landing's descriptive argv names: `jkb-merge-queue@<blake3>`. No run request may
/// name it.
pub const PROGRAM: &str = "jkb-merge-queue@";

/// A land runner's name is `land@<host#boot>`; no other runner reports on a landing, and a land
/// runner reports on nothing else.
pub const RUNNER_PREFIX: &str = "land@";

/// The runner name of the land runner in container boot `boot` (`host#boot`).
#[must_use]
pub fn runner(boot: &str) -> String {
    format!("{RUNNER_PREFIX}{boot}")
}

/// Whether `runner` names a land runner.
#[must_use]
pub fn is_runner(runner: &str) -> bool {
    runner.starts_with(RUNNER_PREFIX)
}

/// One task a landing records, with the strategy it was pinned to at admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandTask {
    /// The task.
    pub uid: String,
    /// Its strategy at admission (`jkb workflow show`'s `strategy:`): the task's own.
    pub strategy: String,
    /// The session grant that admitted it, when the task's own strategy would not have let the
    /// requester land it ([`crate::grant::Via`]). Absent otherwise, and on a landing admitted before
    /// session grants existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<crate::grant::Via>,
}

/// A task the finish did not record, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unrecorded {
    /// The task.
    pub uid: String,
    /// Why.
    pub why: String,
}

/// How a landing ended, as the land runner judged it from the gate's exit status and its own move-in:
/// what the daemon records from, never the queue's text (which the candidate's code writes into).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The gate passed and the staging branch now holds the graft (or already held its content).
    Landed,
    /// The implementer's to fix: a conflict, or a gate that failed. Nothing moved.
    Eject,
    /// A person decides: the queue stalled, or the worktree holding the staging branch has changes.
    Stall,
    /// The staging branch moved during the gate, or another landing held the queue: file it again.
    Requeue,
    /// The queue could not use what it was given. Nothing moved.
    Error,
    /// The runner refused before the gate ran: nothing ran.
    Refused,
    /// The landing ran past its timeout. Nothing moved.
    TimedOut,
    /// The runner stopped mid-landing.
    Interrupted,
}

impl Verdict {
    /// The snake-case word, as serialized.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Landed => "landed",
            Self::Eject => "eject",
            Self::Stall => "stall",
            Self::Requeue => "requeue",
            Self::Error => "error",
            Self::Refused => "refused",
            Self::TimedOut => "timed_out",
            Self::Interrupted => "interrupted",
        }
    }
}

/// The longest [`LandResult::detail`].
pub const MAX_DETAIL_BYTES: usize = 4096;

/// What the land runner reports at a landing's finish, beside the output: STRUCTURED, so the daemon
/// records from it and never from the text's last line, which the candidate-influenced stream could
/// forge (`merge-queue: landed` printed by a test, with no trailing newline). Required on a landing's
/// finish and refused on a run request's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandResult {
    /// How it ended.
    pub verdict: Verdict,
    /// The queue's own exit status, when it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_exit: Option<i64>,
    /// The staging branch's tip before the graft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre: Option<String>,
    /// The commit the queue built and gated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graft: Option<String>,
    /// What the staging branch moves to: `graft`, or `pre` when the graft added no content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    /// Whether the runner moved the staging branch in the real repository.
    #[serde(default)]
    pub moved: bool,
    /// One line saying what happened.
    #[serde(default)]
    pub detail: String,
}

impl LandResult {
    /// A result with no tips: a refusal, a timeout, or any verdict reached before the gate built one.
    #[must_use]
    pub fn bare(verdict: Verdict, queue_exit: Option<i64>, detail: impl Into<String>) -> Self {
        Self {
            verdict,
            queue_exit,
            pre: None,
            graft: None,
            post: None,
            moved: false,
            detail: detail.into(),
        }
    }

    /// Whether this result records the landing: it landed, and the staging branch either moved to
    /// `post` or already held it (`post == pre`, the "no new content" landing, which moves nothing).
    #[must_use]
    pub fn records(&self) -> bool {
        self.verdict == Verdict::Landed
            && (self.moved || (self.post.is_some() && self.post == self.pre))
    }

    /// The outcome as one line for a person: `landed (exit 0)`.
    #[must_use]
    pub fn outcome_line(&self) -> String {
        match self.queue_exit {
            Some(n) => format!("{} (exit {n})", self.verdict.as_str()),
            None => self.verdict.as_str().to_owned(),
        }
    }
}

/// A landing, as admitted and then as it ended: the `land` column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Landing {
    /// The repository key (`repo=`).
    pub repo: String,
    /// The branch to land.
    pub branch: String,
    /// The staging branch it lands on.
    pub onto: String,
    /// A directory of the repository, as the dev container names it (`~/repos/<repo>` or below): the
    /// land runner resolves the repository's main root from it. The landing itself happens in the
    /// runner's own clone, never in a checkout.
    #[serde(alias = "worktree")]
    pub repo_dir: String,
    /// The head admitted: the queue grafts exactly this commit, and stalls if the branch moved.
    pub head: String,
    /// Every task the landing records.
    pub tasks: Vec<LandTask>,
    /// The blake3 of the merge queue the admitting jkb carries ([`script_blake3`]); a runner whose
    /// copy differs runs nothing.
    pub script_blake3: String,
    /// The gate the queue runs, written by the daemon at admission from the requester's session
    /// setting ([`crate::Gate`]); absent on a landing admitted before tiers existed, which ran the
    /// full gate ([`Landing::gate`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<crate::Gate>,
    /// The repository's land profile at admission ([`LandProfile`]), read from `repos/<repo>`;
    /// absent when it stores none, which means [`ProfileKind::Jkb`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<LandProfile>,
    /// The repository's stored gate at admission, carried for a [`ProfileKind::Command`] profile
    /// (its one source is `metadata.gate`, never the profile).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_command: Option<String>,
    /// The staging branch's tip before the graft, as the runner reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre: Option<String>,
    /// The commit the queue built and gated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graft: Option<String>,
    /// What the staging branch moved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    /// How it ended ([`LandResult::verdict`]), once it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// The outcome as one line for a person ([`LandResult::outcome_line`]), once it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// The runner's detail line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The tasks the finish recorded as landed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recorded: Vec<String>,
    /// The tasks it did not, and why: LANDED, UNRECORDED.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unrecorded: Vec<Unrecorded>,
}

impl Landing {
    /// A landing as admitted, carrying this binary's queue hash: nothing reported yet.
    #[must_use]
    pub fn admitted(
        repo: &str,
        branch: &str,
        onto: &str,
        repo_dir: &str,
        head: &str,
        tasks: Vec<LandTask>,
    ) -> Self {
        Self {
            repo: repo.to_owned(),
            branch: branch.to_owned(),
            onto: onto.to_owned(),
            repo_dir: repo_dir.to_owned(),
            head: head.to_owned(),
            tasks,
            script_blake3: script_blake3(),
            gate: None,
            profile: None,
            gate_command: None,
            pre: None,
            graft: None,
            post: None,
            verdict: None,
            outcome: None,
            detail: None,
            recorded: Vec::new(),
            unrecorded: Vec::new(),
        }
    }

    /// The argv a landing's row carries: descriptive, and fixed by jkb.
    #[must_use]
    pub fn argv(&self) -> Vec<String> {
        vec![
            format!("{PROGRAM}{}", self.script_blake3),
            self.branch.clone(),
            self.onto.clone(),
            self.repo_dir.clone(),
        ]
    }

    /// The gate this landing runs: the admitted tier, or [`crate::Gate::Full`] when none was
    /// recorded.
    #[must_use]
    pub fn gate(&self) -> crate::Gate {
        self.gate.unwrap_or(crate::Gate::Full)
    }

    /// Whether the runner reported it landed.
    #[must_use]
    pub fn landed(&self) -> bool {
        self.verdict == Some(Verdict::Landed)
    }
}

/// A line as a landing keeps it: at most 1 KiB, at a character boundary, control characters escaped.
#[must_use]
pub fn clip(line: &str) -> String {
    let escaped = super::escape(line, false);
    if escaped.len() <= 1024 {
        return escaped;
    }
    let mut end = 1024;
    while !escaped.is_char_boundary(end) {
        end -= 1;
    }
    escaped[..end].to_owned()
}

/// Why `onto` is not a canonical local branch name a landing may target, or `None`. Git's own
/// `check-ref-format` rules for a branch, and the spellings that name something other than a local
/// branch (`refs/…`, `origin/…`, a tag, `HEAD`).
#[must_use]
pub fn name_problem(onto: &str) -> Option<String> {
    if let Some(why) = crate::ref_problem(onto) {
        return Some(why);
    }
    let lower = onto.to_ascii_lowercase();
    for prefix in ["refs/", "heads/", "tags/", "remotes/", "origin/"] {
        if lower.starts_with(prefix) {
            return Some(format!(
                "`{onto}` names a ref spelled `{prefix}…`, not a local branch: give the branch's own \
                 name"
            ));
        }
    }
    let bad_char = onto
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c));
    if lower == "head"
        || bad_char
        || onto.contains("..")
        || onto.contains("@{")
        || onto.contains("//")
        || onto == "@"
        || onto.starts_with('/')
        || onto.ends_with('/')
        || onto.ends_with('.')
        || std::path::Path::new(onto)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lock"))
        || onto.split('/').any(|c| c.starts_with('.'))
    {
        return Some(format!("`{onto}` is not a branch name git accepts"));
    }
    None
}
