//! A strategy's self-approval policy: what a design change approved by its own author gets. Plain
//! data, kept here so the design layer can read the policy through a slot without depending on
//! the workflow that stores it (`jkb_core::workflow::strategy` re-exports it).

use serde::{Deserialize, Serialize};

/// What a design change approved by its own author gets — an approver among the principals who
/// inserted or deleted the words approved.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SelfApproval {
    /// Allowed, leaving no trace. The laxest.
    Allow,
    /// Allowed, but marked until someone else approves it too.
    Mark,
    /// Refused. The default, and the strictest.
    #[default]
    Refuse,
}

impl SelfApproval {
    /// Every value, laxest first.
    pub const ALL: &'static [Self] = &[Self::Allow, Self::Mark, Self::Refuse];

    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Mark => "mark",
            Self::Refuse => "refuse",
        }
    }

    /// The value named `name`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|v| v.as_str() == name)
    }

    /// The stricter of two: refuse over mark over allow.
    #[must_use]
    pub fn strictest(self, other: Self) -> Self {
        self.max(other)
    }
}
