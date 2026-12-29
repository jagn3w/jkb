//! The plain types a session card shows of its "work autonomously" toggle: what the Sessions tab
//! reads, without the logic that makes them. The toggle and its nudges are exec's
//! ([`crate::autonomy`]), which fills these in; sessions holds only their shape, so a card names
//! them without depending on exec.

use serde::{Deserialize, Serialize};

/// What the operator set when switching a session on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// The repo whose frontier the session is reminded of.
    pub repo: String,
    /// How long it must sit idle before a nudge (ms), [`crate::autonomy::IDLE_AFTER_MIN_MS`] to [`crate::autonomy::IDLE_AFTER_MAX_MS`].
    pub idle_after_ms: i64,
}

/// Where a session's toggle stands, as the Sessions tab shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watch {
    /// It is on.
    pub on: bool,
    /// `off`, `watching` or `nudged` (a nudge made within [`crate::autonomy::MIN_GAP_MS`]).
    pub state: String,
    /// What it was set to, while on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    /// When it was switched on (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    /// Why it is not nudging now, in plain words: what [`crate::autonomy::decide`] says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// When a nudge may next be made, when time alone decides it (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<i64>,
    /// When the newest nudge since it was switched on was made (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_nudge_ms: Option<i64>,
    /// How many nudges were made since it was switched on, in the last 24 hours.
    #[serde(default)]
    pub nudges_today: usize,
    /// A live process of the session has an inbox jkb can post to: without one (a host session, or
    /// one not running) a nudge has no way in, and the switch says so.
    #[serde(default)]
    pub inbox: bool,
}

impl Watch {
    /// A session switched off, with an inbox or not.
    #[must_use]
    pub fn off(inbox: bool) -> Self {
        Self {
            on: false,
            state: "off".to_owned(),
            settings: None,
            since: None,
            why: None,
            next_at: None,
            last_nudge_ms: None,
            nudges_today: 0,
            inbox,
        }
    }
}

/// One History entry of a session's toggle ([`crate::autonomy::history`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// Unique among a session's entries: a nudge's row id doubled, a changelog entry's doubled plus
    /// one.
    pub id: i64,
    /// When (Unix ms).
    pub at_ms: i64,
    /// `nudge`, `autonomy_on`, `autonomy_changed` or `autonomy_off`.
    pub event: String,
    /// A line of context.
    pub detail: String,
    /// Who: `jkb` for a nudge, the changelog's actor for a toggle change.
    pub actor: String,
}
