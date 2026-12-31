//! The seam between `staging.land` admission and the host's personal-identifier scanner: the advisory
//! landing scan.
//!
//! For a repository the operator switched on ([`jkb_core::land_scrub`], `jkb repo scrub`), admission
//! asks the scanner about what the landing brings (`head ^onto`) before its write transaction, and
//! refuses on a finding. The scanner itself lives with the binary (`jkb-cli`'s `scrub`): it holds the
//! operator's denylist path and runs the scanner compiled into jkb, which this crate never sees. `jkb
//! serve` installs it ([`crate::LocalBackend::with_land_scan`]); a backend without one refuses the
//! landing of a repository that is switched on, and never admits it unscanned.
//!
//! **Advisory, never a guarantee.** `onto` is read from the repository's refs, which the dev container
//! writes, and a hostile land runner can move staging to other content; the push scan (the pre-push
//! hook, `jkb scrub pre-push`) is the only scan any record calls a guarantee. This one is an early stop
//! that saves rewriting history under several landings. And no output of it names a denylist entry's
//! number: [`ScanVerdict::Findings`] carries lines already redacted.

use std::sync::Arc;

use jkb_core::Db;

/// What admission asks the scanner: the landing's repository, its reviewed head, and the staging
/// branch it lands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandScanAsk {
    /// The repository key as the knowledge base registers it ([`jkb_core::protected::resolve_repo`]):
    /// the scanner finds the checkout from the daemon's own record of it, never from the request.
    pub repo: String,
    /// The head being landed: the oid admission requires a clean review round for.
    pub head: String,
    /// The staging branch's name, read in the repository's refs: the one input nothing verifies.
    pub onto: String,
}

/// What the scanner found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanVerdict {
    /// Nothing, over this many new commits.
    Clean {
        /// The commits scanned.
        commits: usize,
    },
    /// This many findings. `lines` are the scanner's own, with every value rule's kind printed as `a
    /// denylist entry`: no value and no entry number.
    Findings {
        /// How many.
        count: usize,
        /// The finding lines.
        lines: Vec<String>,
    },
}

/// The host's landing scanner, as admission drives it.
pub trait LandScan: Send + Sync {
    /// Scan what `ask`'s landing brings. Runs outside every transaction: it takes seconds, and the
    /// writer thread serializes every write.
    ///
    /// # Errors
    /// Why the scan could not run (no checkout, no denylist, a git failure, the time bound): the
    /// landing is refused.
    fn scan_landing(&self, db: &Db, ask: &LandScanAsk) -> Result<ScanVerdict, String>;
}

/// A shared [`LandScan`], cloned onto every backend.
#[derive(Clone)]
pub struct LandScanHook(pub Arc<dyn LandScan>);

impl std::fmt::Debug for LandScanHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LandScanHook")
    }
}

/// The refusal for a landing whose scan found something: the count and the lines (already redacted),
/// and what to do.
#[must_use]
pub fn findings_refusal(count: usize, lines: &[String]) -> String {
    let mut out = format!(
        "`staging.land` refused: a denylist entry matched in what this landing brings ({count} \
         finding(s); values are not printed). This scan is an early warning: the push scan is the \
         guarantee."
    );
    for line in lines {
        out.push_str("\n  ");
        out.push_str(line);
    }
    out.push_str(
        "\nEvery commit of the branch lands, so a later commit removing a value does not help: \
         rewrite the commits that add it, then ask again.",
    );
    out
}

/// The refusal for a landing whose scan could not run.
#[must_use]
pub fn could_not_run(repo: &str, why: &str) -> String {
    format!("`staging.land` refused: the personal-identifier scan of {repo} could not run: {why}")
}
