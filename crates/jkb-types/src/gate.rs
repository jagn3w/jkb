//! A landing's gate tier, and the session setting that chooses it.
//!
//! A landing onto a staging branch runs one of two gates in the merge queue: [`Gate::Full`] (the build,
//! every test, every shell suite and the ui half) or [`Gate::Fast`] (the fast tier of `check.sh`
//! against the pre-graft base, plus the shell-suite floor count), with the full set left to CI. Which
//! one a coordinator's landings run is the operator's per-session choice, [`SessionGate`].

use serde::{Deserialize, Serialize};

/// The gate a landing runs in the merge queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gate {
    /// `check.sh --fast --base <pre>` and the suite-floor count; the full set is CI's.
    Fast,
    /// The build, every test, every shell suite and the ui half: what the queue always ran.
    Full,
}

impl Gate {
    /// The word the queue's `--gate` takes, and the stored form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Full => "full",
        }
    }

    /// The tier `s` names, or `None`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "fast" => Some(Self::Fast),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    /// The tier a stored value reads as: absent (a landing recorded before tiers existed) is `Full`,
    /// because that is the only gate the queue ran then.
    #[must_use]
    pub fn stored(s: Option<&str>) -> Self {
        s.and_then(Self::parse).unwrap_or(Self::Full)
    }
}

/// A session's landing gate: the operator's choice of which gate its landings run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionGate {
    /// The full gate, locally: the default, and what "no setting" means.
    #[default]
    Local,
    /// The fast gate locally; the full set runs on CI when the staging branch is pushed.
    Ci,
}

impl SessionGate {
    /// The stored and spoken form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Ci => "ci",
        }
    }

    /// The setting `s` names, or `None`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "local" => Some(Self::Local),
            "ci" => Some(Self::Ci),
            _ => None,
        }
    }

    /// The gate this setting gives a landing that asks for none.
    #[must_use]
    pub const fn gate(self) -> Gate {
        match self {
            Self::Local => Gate::Full,
            Self::Ci => Gate::Fast,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_round_trip() {
        for g in [Gate::Fast, Gate::Full] {
            assert_eq!(Gate::parse(g.as_str()), Some(g));
            assert_eq!(
                serde_json::to_string(&g).unwrap(),
                format!("\"{}\"", g.as_str())
            );
        }
        for s in [SessionGate::Local, SessionGate::Ci] {
            assert_eq!(SessionGate::parse(s.as_str()), Some(s));
            assert_eq!(
                serde_json::to_string(&s).unwrap(),
                format!("\"{}\"", s.as_str())
            );
        }
        assert_eq!(Gate::parse("Fast"), None);
        assert_eq!(SessionGate::parse(""), None);
    }

    #[test]
    fn an_absent_tier_reads_as_full_and_the_settings_map_to_tiers() {
        assert_eq!(Gate::stored(None), Gate::Full);
        assert_eq!(Gate::stored(Some("bogus")), Gate::Full);
        assert_eq!(Gate::stored(Some("fast")), Gate::Fast);
        assert_eq!(SessionGate::default(), SessionGate::Local);
        assert_eq!(SessionGate::Local.gate(), Gate::Full);
        assert_eq!(SessionGate::Ci.gate(), Gate::Fast);
    }
}
