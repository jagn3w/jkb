//! The bash the crate's shell-oracle tests run their fixtures in (`rbac_cli` and `worktree_ops`),
//! resolved once for both so the rule of which bash counts lives in one place.
//!
//! A bash 4 or newer is wanted: some fixtures use bash-4 syntax (`&>>`), and macOS ships bash 3.2
//! as `/bin/bash`, where such a row is a syntax error that measures nothing.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A bash new enough for every fixture, else `/bin/bash`, with whether it is. `/bin/bash`,
/// Homebrew's bash, `/usr/local/bin/bash` and `/usr/bin/bash` are tried first, then each bash on
/// the caller's `PATH`; the tests' own runs of bash still clear their environment, so which bash
/// is found is the only thing taken from the caller.
pub(crate) fn test_bash() -> &'static (PathBuf, bool) {
    static FOUND: OnceLock<(PathBuf, bool)> = OnceLock::new();
    FOUND.get_or_init(|| {
        let mut candidates: Vec<PathBuf> = [
            "/bin/bash",
            "/opt/homebrew/bin/bash",
            "/usr/local/bin/bash",
            "/usr/bin/bash",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        if let Some(path) = std::env::var_os("PATH") {
            candidates.extend(std::env::split_paths(&path).map(|d| d.join("bash")));
        }
        resolve_bash(candidates)
    })
}

/// The first of `candidates` that is a file and reports a major version of 4 or more, with
/// `true`; else `/bin/bash` with `false`. The version is what the candidate itself prints for
/// `${BASH_VERSINFO[0]}` under an empty environment, parsed as a number, so a candidate that
/// fails to run, prints nothing or prints `3` is passed over alike.
pub(crate) fn resolve_bash(candidates: impl IntoIterator<Item = PathBuf>) -> (PathBuf, bool) {
    let major = |bash: &Path| -> Option<u32> {
        let out = std::process::Command::new(bash)
            .args(["-c", "printf '%s' \"${BASH_VERSINFO[0]}\""])
            .env_clear()
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        std::str::from_utf8(&out.stdout).ok()?.trim().parse().ok()
    };
    candidates
        .into_iter()
        .find(|b| b.is_file() && major(b).is_some_and(|m| m >= 4))
        .map_or_else(|| (PathBuf::from("/bin/bash"), false), |b| (b, true))
}
