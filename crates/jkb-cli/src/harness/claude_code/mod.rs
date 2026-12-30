//! The Claude Code adapter: everything that knows Claude Code's own formats, behind
//! [`jkb_types::harness::Harness`].

pub mod delivery;
pub mod events;
pub mod feed;
pub mod holder;
pub mod liveness;
pub mod pulse;
pub mod workspace;

use jkb_types::harness::{
    Delivery, EventCodec, Harness, HarnessId, Installer, Launcher, SessionLiveness, Workspace,
};
use jkb_types::trace::ActivityFeed;

/// Claude Code.
pub struct ClaudeCode {
    feed: feed::ClaudeCodeFeed,
}

/// The one Claude Code harness.
pub static CLAUDE_CODE: ClaudeCode = ClaudeCode {
    feed: feed::ClaudeCodeFeed::new(crate::jkb_subcommands),
};

/// Claude Code's harness id.
#[must_use]
pub fn id() -> HarnessId {
    HarnessId::new(feed::HARNESS)
}

impl Harness for ClaudeCode {
    fn id(&self) -> HarnessId {
        id()
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn events(&self) -> &dyn EventCodec {
        &events::Codec
    }

    fn workspace(&self) -> &dyn Workspace {
        &workspace::Places
    }

    fn liveness(&self) -> Option<&dyn SessionLiveness> {
        Some(&liveness::ProcessProbe)
    }

    fn delivery(&self) -> Option<&dyn Delivery> {
        Some(&delivery::InboxSocket)
    }

    /// Not yet behind the seam: `workflow/agents.rs` still renders `.claude/agents` itself.
    fn installer(&self) -> Option<&dyn Installer> {
        None
    }

    /// Not yet behind the seam: the app still spells the `claude` command line itself.
    fn launcher(&self) -> Option<&dyn Launcher> {
        None
    }

    fn activity_feed(&self) -> Option<&dyn ActivityFeed> {
        Some(&self.feed)
    }
}

#[cfg(test)]
mod codec_tests;
#[cfg(test)]
mod tests;
