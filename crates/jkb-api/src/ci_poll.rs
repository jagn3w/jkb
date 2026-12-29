//! The seam between the op set and the host's CI poller (the "session toggle" design's revision: CI
//! results arrive with no operator step).
//!
//! The poller itself lives with the binary (`jkb-cli`'s `ci_poll`): it holds the forge client and the
//! token, which this crate never sees. `jkb serve` installs it on every backend it builds
//! ([`crate::LocalBackend::with_ci_poll`]); a backend without one answers `staging.ci.state` with no
//! poll facts and refuses `staging.ci.poll` and `ci.watch`. It polls only open watches, each one
//! `(repo, commit)`, opened by `ci.watch` or `staging.ci.poll`; landings open none.

use std::sync::Arc;

use jkb_core::staging::CiState;
use jkb_core::Db;
use serde::{Deserialize, Serialize};

/// `repo.forge`'s pin: the forge id the operator names and the numeric id `jkb repo forge --set`
/// looked up for it from the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgePinAsk {
    /// `github:<owner>/<name>`.
    pub forge: String,
    /// The forge's numeric id for the repository.
    pub repo_id: u64,
    /// The repository moved to a new forge repository whose pull request numbers restart: record a
    /// forge epoch with the pin ([`jkb_core::repo_forge::set`]). Inside the pin, so a move without
    /// one cannot be said; an older client sends none, so a changed `repo_id` from it is refused,
    /// never applied silently.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
}

/// One forge move as an answer shows it ([`jkb_core::repo_forge::ForgeEpoch`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeEpochView {
    /// Transitions with an id at or below this name the earlier repository's pull requests.
    pub transitions_hwm: i64,
    /// The pin it replaced, if any.
    #[serde(default)]
    pub from: Option<String>,
    /// That pin's numeric id.
    #[serde(default)]
    pub from_repo_id: Option<u64>,
    /// The repository moved to.
    pub to: String,
    /// Its numeric id.
    pub to_repo_id: u64,
    /// When.
    pub moved_at: String,
    /// Who.
    pub moved_by: String,
}

impl From<jkb_core::repo_forge::ForgeEpoch> for ForgeEpochView {
    fn from(e: jkb_core::repo_forge::ForgeEpoch) -> Self {
        Self {
            transitions_hwm: e.transitions_hwm,
            from: e.from,
            from_repo_id: e.from_repo_id,
            to: e.to,
            to_repo_id: e.to_repo_id,
            moved_at: e.moved_at,
            moved_by: e.moved_by,
        }
    }
}

/// A pin as an answer shows it: plain data, which builds no
/// [`jkb_types::forge::PinnedForge`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgePin {
    /// `github:<owner>/<name>`.
    pub forge: String,
    /// The forge's numeric id for the repository.
    pub repo_id: u64,
    /// Who pinned it.
    pub pinned_by: String,
    /// When.
    pub pinned_at: String,
}

impl From<&jkb_types::forge::PinnedForge> for ForgePin {
    fn from(p: &jkb_types::forge::PinnedForge) -> Self {
        Self {
            forge: p.id().to_string(),
            repo_id: p.repo_id(),
            pinned_by: p.pinned_by().to_owned(),
            pinned_at: p.pinned_at().to_owned(),
        }
    }
}

/// What the poller last learned about one staging branch and its repository: in memory, never stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollStatus {
    /// Whether the forge requires CI checks on the repository's trunk (`None`: not known).
    pub main_requires_ci: Option<bool>,
    /// When the branch was last polled.
    pub polled_at: Option<String>,
    /// Why that poll could not read CI.
    pub poll_error: Option<String>,
    /// That the token file was not used (not a private regular file), said even when the poll
    /// succeeded unauthenticated. Never holds the token, the file's contents or its host path.
    pub token_warning: Option<String>,
}

impl PollStatus {
    /// Fill `state`'s poll facts from this.
    pub fn fill(self, state: &mut CiState) {
        state.main_requires_ci = self.main_requires_ci;
        state.polled_at = self.polled_at;
        state.poll_error = self.poll_error;
        state.token_warning = self.token_warning;
    }
}

/// Who opens a watch, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opener {
    /// `ci.watch` (`jkb ci wait`): **any** `ci.watch` may open a new episode once the last one
    /// expired, within the per-day limit — the op does not ask whether the commit was named with
    /// `--commit` or found as a branch's tip, which only the client knows.
    Watch,
    /// `staging.ci.poll` (`jkb staging ci fetch`): opens a commit's first episode, or reopens a
    /// closed watch inside its episode, and never opens a new episode after one expired — and it
    /// mints no watch credential.
    StagingPoll,
}

/// A request to open, reopen or join the watch on one `(repo, commit)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchAsk {
    /// The repo key.
    pub repo: String,
    /// The commit, 40 hex digits.
    pub commit: String,
    /// The branch it was pushed to, when named (shown, and how `staging.ci.state` finds it).
    pub branch: Option<String>,
    /// The caller's principal label: the per-principal cap counts it.
    pub principal: String,
    /// Which op asks.
    pub opener: Opener,
}

/// What opening a watch answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchOpened {
    /// When this open's clear of the settle committed (ms, the poller's clock): a green from a
    /// poll or a settle not later than this is not accepted.
    pub opened_at: u64,
    /// When the watch's episode ends (ms). Nothing extends it.
    pub expires_at: u64,
}

/// What the poller knows of one watch: in memory, never stored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchView {
    /// Whether it is open (polled).
    pub open: bool,
    /// Its latest open or join (ms).
    pub opened_at: u64,
    /// When its episode ends (ms).
    pub expires_at: u64,
    /// Why it closed: settled, no CI ran, expired, moved, no forge pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<String>,
    /// When its runs were last queried (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polled_at: Option<u64>,
    /// Why the last poll could not read CI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_error: Option<String>,
    /// What it waits for: a budget, or a rate limit's reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
    /// When the rate limit it hit resets (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limited_until: Option<u64>,
    /// That a token file was not used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_warning: Option<String>,
    /// The completed run attempts whose jobs hit the jobs-page cap with every fetched job finished
    /// and every failing one recorded: their job set is final, though not complete. Each is
    /// `[run id, attempt]`, so a re-run of a capped run is not final until its own attempt is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs_capped: Vec<(u64, u32)>,
}

/// What `ci.state` answers about one commit: the verdict [`jkb_core::staging::verdict_of`] derives,
/// the ledger's facts it derives it from, and what the poller's watch knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitCi {
    /// The repo key.
    pub repo: String,
    /// The commit, lower case.
    pub commit: String,
    /// What CI says of it.
    pub verdict: jkb_core::staging::CiVerdict,
    /// When its runs were last queried successfully (ms, the poller's clock).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polled_at: Option<i64>,
    /// When its run set settled (ms), `None` since a watch's open cleared it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<i64>,
    /// Its runs, by run id.
    pub runs: Vec<jkb_core::ci_ledger::CiRun>,
    /// The latest attempt of each job of each run, as recorded.
    pub jobs: Vec<jkb_types::check::CheckRun>,
    /// The poller's watch on it, open or recently closed; `None` when it has none (never watched,
    /// long closed, or the daemon restarted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchView>,
    /// When the rate limit its watch hit resets (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limited_until: Option<u64>,
    /// Why its watch's last poll could not read CI, or what it waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_error: Option<String>,
    /// That a token file was not used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_warning: Option<String>,
}

impl CommitCi {
    /// `repo`'s `commit` as the ledger says it, with no watch. Reads only.
    ///
    /// # Errors
    /// A database error.
    pub fn read(conn: &rusqlite::Connection, repo: &str, commit: &str) -> jkb_core::Result<Self> {
        let commit = commit.to_ascii_lowercase();
        let verdict = jkb_core::staging::verdict_of(conn, repo, &commit)?;
        let facts = jkb_core::ci_ledger::commit(conn, repo, &commit)?;
        let runs = jkb_core::ci_ledger::runs(conn, repo, &commit)?;
        let checks = jkb_core::check_run::show(
            conn,
            repo,
            &[jkb_core::check_run::Selector::Commit(&commit)],
        )?;
        let jobs = jkb_core::staging::latest_attempts(&checks)
            .into_iter()
            .cloned()
            .collect();
        Ok(Self {
            repo: repo.to_owned(),
            commit,
            verdict,
            polled_at: facts.polled_at,
            settled_at: facts.settled_at,
            runs,
            jobs,
            watch: None,
            rate_limited_until: None,
            poll_error: None,
            token_warning: None,
        })
    }

    /// Fill in what the poller knows of the commit's watch.
    #[must_use]
    pub fn with_watch(mut self, watch: Option<WatchView>) -> Self {
        if let Some(w) = &watch {
            self.rate_limited_until = w.rate_limited_until;
            self.poll_error.clone_from(&w.poll_error);
            if self.poll_error.is_none() {
                self.poll_error.clone_from(&w.waiting);
            }
            self.token_warning.clone_from(&w.token_warning);
        }
        self.watch = watch;
        self
    }
}

/// The host's CI poller, as the op set drives it.
pub trait CiPoll: Send + Sync {
    /// The database a backend serves: the poller's watches write through it.
    fn attach(&self, db: &Db);
    /// Open, reopen or join the watch `ask` names, after clearing its commit's settle.
    ///
    /// # Errors
    /// Why it is refused: no pin, a moved repository, an origin that does not match, a cap, an
    /// expired episode, or the clear failing.
    fn watch(&self, db: &Db, ask: &WatchAsk) -> Result<WatchOpened, String>;
    /// What the poller knows of the watch on `repo`'s `commit`, open or recently closed.
    fn watch_view(&self, repo: &str, commit: &str) -> Option<WatchView>;
    /// `staging.ci.poll`: open (or reopen within its episode) the watch on the newest unverified
    /// landing post of `repo`'s `branch`, for `principal`.
    ///
    /// # Errors
    /// Why nothing was opened.
    fn poll_now(&self, db: &Db, repo: &str, branch: &str, principal: &str) -> Result<(), String>;
    /// What the poller knows of `repo`'s `branch`.
    fn status(&self, repo: &str, branch: &str) -> PollStatus;
    /// The `origin` URL of `repo`'s host checkout (through its root mount, under the host's
    /// `~/repos`), or `None` when it has none. Evidence only: a proposal and a cross-check.
    ///
    /// # Errors
    /// Why the checkout could not be read.
    fn origin(&self, db: &Db, repo: &str) -> Result<Option<String>, String>;
}

/// A shared [`CiPoll`], cloned onto every backend.
#[derive(Clone)]
pub struct CiPollHook(pub Arc<dyn CiPoll>);

impl std::fmt::Debug for CiPollHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CiPollHook")
    }
}

#[cfg(test)]
mod tests;
