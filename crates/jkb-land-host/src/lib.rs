//! The binary's own handle on the land runner's trust base: everything only the host wiring
//! (`jkb-cli`'s `exec_cli::land_runner`) may do, in a crate the runner (`jkb-land`) does not depend on
//! and so cannot name.
//!
//! - [`Host`]: the token the trust base's host-only constructors ask for (`Policy::image`,
//!   `Launcher::bwrap`, `jail::harden_env`). Making one installs the admissions lookup, so every entry
//!   into the runner — it cannot reach those constructors without one — installs it first.
//! - The admissions lookup ([`Admission`], [`admitted`]): what each landing the daemon admitted may
//!   move, filled from the daemon's own claim replies. The trust base asks it before every branch move;
//!   the runner can neither install one nor read it.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

/// What the daemon admitted a landing to move: its repository's key and its staging branch, as the
/// daemon's own claim reply named them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    /// The repository key.
    pub repo: String,
    /// The staging branch.
    pub onto: String,
}

/// The lookup: a landing id (`exec-<n>`) to what it may move.
pub type Admissions = Box<dyn Fn(&str) -> Option<Admission> + Send + Sync>;

/// A lookup that admits nothing: what every entry that moves no branch installs (`--jail-check`, the
/// gate), so no code it runs can install a permissive one.
#[must_use]
pub fn deny_all() -> Admissions {
    Box::new(|_| None)
}

static ADMISSIONS: OnceLock<Admissions> = OnceLock::new();

/// The binary's capability over the trust base. Only a crate that depends on this one can make one,
/// and the runner does not. Neither `Clone`, `Copy` nor `Default`, and the trust base hands none out.
#[derive(Debug)]
pub struct Host {
    _private: (),
}

/// [`Host::new`] found a lookup installed already: this process has been entered once before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlreadyInstalled;

impl std::fmt::Display for AlreadyInstalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the land runner's admissions lookup is installed already")
    }
}

impl std::error::Error for AlreadyInstalled {}

impl Host {
    /// Install `admissions` — once per process — and hand back the token. Every entry into the runner
    /// calls this first, so the lookup is in place before any runner code runs.
    ///
    /// # Errors
    /// One is installed already.
    pub fn new(admissions: Admissions) -> Result<Self, AlreadyInstalled> {
        ADMISSIONS.set(admissions).map_err(|_| AlreadyInstalled)?;
        Ok(Self { _private: () })
    }

    /// A test's token (the `testing` feature): installs nothing. Never in the runner.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn for_tests() -> Self {
        Self { _private: () }
    }
}

#[cfg(feature = "testing")]
thread_local! {
    static THREAD_ADMISSIONS: std::cell::RefCell<Option<Admissions>> =
        const { std::cell::RefCell::new(None) };
}

/// A test's admissions, for this thread alone (the `testing` feature): each end-to-end test runs its
/// own daemon on its own thread. Never in the runner.
#[cfg(feature = "testing")]
pub fn install_admissions_for_this_thread(lookup: Admissions) {
    THREAD_ADMISSIONS.with(|a| *a.borrow_mut() = Some(lookup));
}

/// What `landing` may move, as the installed lookup says; `None` when nothing is installed.
#[must_use]
pub fn admitted(landing: &str) -> Option<Admission> {
    #[cfg(feature = "testing")]
    if let Some(a) = THREAD_ADMISSIONS.with(|a| a.borrow().as_ref().map(|f| f(landing))) {
        return a;
    }
    ADMISSIONS.get().and_then(|f| f(landing))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_lookup_is_installed_once_and_nothing_is_admitted_without_one() {
        assert!(
            super::admitted("exec-1").is_none(),
            "admitted with nothing installed"
        );
        assert!(super::Host::new(super::deny_all()).is_ok());
        let again = super::Host::new(Box::new(|_| {
            Some(super::Admission {
                repo: "r".to_owned(),
                onto: "staging".to_owned(),
            })
        }));
        assert_eq!(
            again.err(),
            Some(super::AlreadyInstalled),
            "the lookup was replaced"
        );
        assert!(super::admitted("exec-1").is_none());
    }
}
