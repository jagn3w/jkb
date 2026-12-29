//! `FakeHarness`: the test double that keeps the harness seam honest. jkb's tests drive the same
//! flows through it as through the real adapter, so a flow that only works with one harness's
//! formats fails here.
//!
//! Its payload is a [`FakePayload`] as JSON, and its reply is the [`HookReply`] as JSON (empty for
//! [`HookReply::Pass`]). Every optional capability can be left out, to test the degradation its
//! accessor names.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use jkb_fsm::Fact;
use jkb_types::harness::{
    AgentRef, Delivery, DeliveryOutcome, DeliveryTarget, EventCodec, Harness, HarnessEvent,
    HarnessId, Holder, HookEnv, HookEnvelope, HookReply, Installer, Launcher, ParseError,
    SessionLiveness, SessionRef, Workspace,
};
use jkb_types::trace::ActivityFeed;
use serde::{Deserialize, Serialize};

/// The fake's id.
pub const FAKE: &str = "fake";

/// The variable the fake reads a caller's session from.
pub const SESSION_VAR: &str = "FAKE_SESSION";

/// The fake's hook payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FakePayload {
    /// The session.
    pub session: String,
    /// The subagent, if any.
    #[serde(default)]
    pub agent: Option<AgentRef>,
    /// The working directory.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// The holding server's endpoint: the fake's sessions are held by a server, never a process.
    #[serde(default)]
    pub server: Option<String>,
    /// Where pushed messages go, when it takes them.
    #[serde(default)]
    pub delivery: Option<serde_json::Value>,
    /// The event.
    pub event: HarnessEvent,
}

/// The fake.
#[derive(Default)]
pub struct FakeHarness {
    /// Its delivery, when it has one: every message delivered, recorded.
    pub delivery: Option<Recorder>,
    /// Its liveness, when it has one: this fact for every holder.
    pub liveness: Option<Fixed>,
    /// Where its agents work.
    pub places: FakePlaces,
}

impl FakeHarness {
    /// The fake with every optional capability it has.
    #[must_use]
    pub fn full() -> Self {
        Self {
            delivery: Some(Recorder::default()),
            liveness: Some(Fixed(Fact::Unknown)),
            places: FakePlaces(Some(PathBuf::from(".fake/worktrees"))),
        }
    }
}

/// A delivery that records what it was given, or refuses everything with `refuse`.
#[derive(Default)]
pub struct Recorder {
    /// What it delivered: each target and body.
    pub got: Mutex<Vec<(DeliveryTarget, String)>>,
    /// What it answers: `None` delivers.
    pub refuse: Option<String>,
}

impl Delivery for Recorder {
    fn deliver(&self, target: &DeliveryTarget, body: &str) -> DeliveryOutcome {
        if let Some(why) = &self.refuse {
            return DeliveryOutcome::Refused(why.clone());
        }
        self.got
            .lock()
            .unwrap()
            .push((target.clone(), body.to_owned()));
        DeliveryOutcome::Delivered
    }
}

/// A liveness that answers one fact for every holder.
pub struct Fixed(pub Fact);

impl SessionLiveness for Fixed {
    fn probe(&self, _holder: &Holder, _here: &str) -> Fact {
        self.0
    }
}

/// The fake's codec.
pub struct FakeCodec;

impl EventCodec for FakeCodec {
    fn parse(&self, raw: &[u8], env: &HookEnv) -> Result<(HookEnvelope, HarnessEvent), ParseError> {
        let p: FakePayload =
            serde_json::from_slice(raw).map_err(|e| ParseError::Unreadable(e.to_string()))?;
        if p.session.is_empty() {
            return Err(ParseError::NoSession);
        }
        let envelope = HookEnvelope {
            session: SessionRef {
                harness: HarnessId::new(FAKE),
                session: p.session,
            },
            agent: p.agent,
            cwd: p.cwd,
            holder: p.server.map(|endpoint| Holder::Server {
                endpoint,
                instance: env.instance.clone(),
            }),
            delivery: p.delivery.map(DeliveryTarget::new),
        };
        Ok((envelope, p.event))
    }

    fn render(&self, _event: &HarnessEvent, reply: &HookReply) -> Vec<u8> {
        match reply {
            HookReply::Pass => Vec::new(),
            other => serde_json::to_vec(other).unwrap_or_default(),
        }
    }

    fn caller_session_from_env(&self, env: &HookEnv) -> Option<String> {
        env.vars.get(SESSION_VAR).filter(|s| !s.is_empty()).cloned()
    }
}

/// The fake's places: agent worktrees under each checkout's `.0`, when set; no scratch root; no
/// allowlist.
#[derive(Default)]
pub struct FakePlaces(pub Option<PathBuf>);

impl Workspace for FakePlaces {
    fn agent_worktree_root(&self, repo: &Path) -> Option<PathBuf> {
        self.0.as_ref().map(|w| repo.join(w))
    }

    fn scratch_root(&self, _uid: u32) -> Option<PathBuf> {
        None
    }

    fn edit_allow_roots(&self, _home: &Path) -> Vec<PathBuf> {
        Vec::new()
    }
}

impl Harness for FakeHarness {
    fn id(&self) -> HarnessId {
        HarnessId::new(FAKE)
    }

    fn display_name(&self) -> &'static str {
        "Fake"
    }

    fn events(&self) -> &dyn EventCodec {
        &FakeCodec
    }

    fn workspace(&self) -> &dyn Workspace {
        &self.places
    }

    fn liveness(&self) -> Option<&dyn SessionLiveness> {
        self.liveness.as_ref().map(|l| l as &dyn SessionLiveness)
    }

    fn delivery(&self) -> Option<&dyn Delivery> {
        self.delivery.as_ref().map(|d| d as &dyn Delivery)
    }

    fn installer(&self) -> Option<&dyn Installer> {
        None
    }

    fn launcher(&self) -> Option<&dyn Launcher> {
        None
    }

    fn activity_feed(&self) -> Option<&dyn ActivityFeed> {
        None
    }
}
