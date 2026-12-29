//! What the runner asks of the daemon, and nothing more: the landings due, a claim, the output as it
//! goes, the finish, and the repository's land lease. `jkb-cli` implements [`Daemon`] over its daemon
//! client; this crate has no client of its own, so the runner reaches the daemon only through these
//! five calls.

use jkb_types::exec::land::{LandResult, Landing};

/// How a daemon call failed, as far as the runner acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The daemon is busy: try again.
    Busy,
    /// The daemon cannot be reached: try again.
    Unavailable,
    /// The row moved on since it was read (declined, expired, claimed elsewhere).
    Stale,
    /// No such row.
    NotFound,
    /// The credential was refused.
    Unauthorized,
    /// The credential's holder may not do this.
    Forbidden,
    /// Anything else.
    Other,
}

/// A failed daemon call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonError {
    /// What kind of failure.
    pub kind: ErrorKind,
    /// The daemon's words.
    pub message: String,
}

impl DaemonError {
    /// A failure of `kind`.
    #[must_use]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for DaemonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for DaemonError {}

/// A landing this runner claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    /// Its row, `exec-<n>`.
    pub id: String,
    /// How long it may run, in milliseconds.
    pub timeout_ms: i64,
    /// The landing the row carries (`None` is refused: the row is not a landing).
    pub land: Option<Landing>,
}

/// A landing's finish, as the runner reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finish {
    /// The row.
    pub id: String,
    /// This runner's name.
    pub runner: String,
    /// `exited`, `timed_out` or `interrupted`.
    pub outcome: &'static str,
    /// The exit status, when it exited.
    pub exit_status: Option<i64>,
    /// The last of the output.
    pub tail: Vec<u8>,
    /// How much output there was in all.
    pub total_bytes: i64,
    /// The gate's log, in the land area.
    pub log_path: Option<String>,
    /// The structured result the daemon records from.
    pub result: LandResult,
}

/// Anything held for its `Drop`.
pub trait Held {}

impl<T> Held for T {}

/// A repository's land lease, held while a landing runs: released when dropped.
pub type Lease<'a> = Box<dyn Held + 'a>;

/// The daemon, as the runner uses it.
pub trait Daemon {
    /// The landings due for this container boot (`instance`, `host#boot`), at most `max`; with
    /// `starting`, first ending as interrupted every landing an earlier runner of this boot left.
    ///
    /// # Errors
    /// The daemon refused or could not be reached.
    fn land_due(
        &self,
        instance: &str,
        max: usize,
        starting: bool,
    ) -> Result<Vec<String>, DaemonError>;

    /// Claim landing `id` for this runner.
    ///
    /// # Errors
    /// [`ErrorKind::Stale`] or [`ErrorKind::NotFound`] when it is no longer this runner's to claim.
    fn land_claim(&self, id: &str, instance: &str) -> Result<Claimed, DaemonError>;

    /// Send a chunk of landing `id`'s output. A chunk lost is in the tail and the gate's log.
    ///
    /// # Errors
    /// The daemon did not take it.
    fn output(&self, id: &str, runner: &str, chunk: &[u8]) -> Result<(), DaemonError>;

    /// Finish the landing. Idempotent for identical values, so a retry after a restart is safe.
    ///
    /// # Errors
    /// The daemon did not take it.
    fn finish(&self, finish: &Finish) -> Result<(), DaemonError>;

    /// Take `repo`'s land lease, as `jkb task land` takes it, so an operator's landing in the same
    /// repository and this one never interleave.
    ///
    /// # Errors
    /// Why it cannot be taken, in words.
    fn land_lease(&self, repo: &str) -> Result<Lease<'_>, String>;
}
