//! The harnesses jkb runs agents under, and what each can do ([`jkb_types::harness::Harness`]).
//!
//! Claude Code is the one harness ([`claude_code`]); [`fake`] is the test double that drives the
//! same flows in jkb's own tests. Which harness is configured is `$JKB_HARNESS`, else Claude Code.

pub mod claude_code;
#[cfg(test)]
pub mod fake;

use jkb_types::harness::{Harness, HarnessId, HookEnv};
use jkb_types::trace::ActivityFeed;

/// The configured harness's name: `$JKB_HARNESS`, else Claude Code, the only one there is.
#[must_use]
pub fn configured_name() -> String {
    std::env::var("JKB_HARNESS")
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| claude_code::feed::HARNESS.to_owned())
}

/// The harness with id `id`, if jkb has one.
#[must_use]
pub fn by_id(id: &HarnessId) -> Option<&'static dyn Harness> {
    (id.as_str() == claude_code::feed::HARNESS).then_some(&claude_code::CLAUDE_CODE as &dyn Harness)
}

/// The configured harness ([`configured_name`]), or `None` when that names no harness jkb has.
#[must_use]
pub fn configured() -> Option<&'static dyn Harness> {
    by_id(&HarnessId::new(configured_name()))
}

/// The configured harness's activity feed, if it has one.
#[must_use]
pub fn activity_feed() -> Option<&'static dyn ActivityFeed> {
    configured().and_then(Harness::activity_feed)
}

/// The session this process runs in, as the configured harness reads it from the environment.
#[must_use]
pub fn caller_session() -> Option<String> {
    // `vars_os`, not `vars`, which panics on a variable that is not UTF-8: such a one is skipped.
    let vars = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let env = HookEnv {
        vars,
        ..HookEnv::default()
    };
    configured()?.events().caller_session_from_env(&env)
}
