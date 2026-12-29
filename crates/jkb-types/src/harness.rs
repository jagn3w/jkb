//! The harness seam: the vocabulary jkb uses for the agent harness its sessions run under, and the
//! traits an adapter implements to speak a harness's own formats.
//!
//! This mirrors the [`crate::Embedder`] seam: the vocabulary and the traits live here, with no I/O,
//! and each implementation lives with the crate that runs it (the one adapter is a module of
//! `jkb-cli`, the only crate that runs hooks). Everything else in jkb works with the neutral values
//! below, never with a harness's payloads: an [`EventCodec`] reads a hook payload into a
//! [`HookEnvelope`] and a [`HarnessEvent`], and renders a [`HookReply`] back into the bytes the
//! harness reads.
//!
//! **Nothing here names a harness.** No type, variable or path below is any one harness's: a
//! harness's identifier is a [`HarnessId`] string the adapter supplies, a delivery address is a
//! [`DeliveryTarget`] whose shape the adapter owns, and which environment variables matter is the
//! adapter's business ([`HookEnv`]).
//!
//! **Each optional capability has one degradation rule**, stated on its accessor in [`Harness`]:
//! a harness without it still works, and jkb degrades the one way named there.
//!
//! **Model is not harness.** Which model ran is a [`ModelRef`], a property of an agent run or a
//! model turn, never of a harness: one harness can run several models, and another can call other
//! providers.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A harness's identifier, as its adapter spells it. A newtype so a harness id cannot be crossed
/// with a session id or an agent type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HarnessId(String);

impl HarnessId {
    /// The id `id`.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The id as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HarnessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One session, named by the harness that holds it: a session id means something only together with
/// its harness, so two harnesses can share one database.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionRef {
    /// The harness holding the session.
    pub harness: HarnessId,
    /// The harness's id for the session.
    pub session: String,
}

/// An agent inside a session: a subagent, as the harness names it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentRef {
    /// The harness's id for the agent.
    pub id: String,
    /// The agent's type (the template it was started from), when the harness says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// The agent that started it, when the harness names one. `None` is the session's main agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// What holds a session, and so what its liveness is asked of. Opaque to everything but the
/// harness's [`SessionLiveness`]: one harness runs a process per session, another one long-lived
/// server holding every session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Holder {
    /// A process, by its pid and the instance (`host[#boot][/pidns]`) where that pid means it.
    Process {
        /// The process id.
        pid: u32,
        /// Where `pid` means this process.
        instance: String,
    },
    /// A server holding the session, by its endpoint and the instance it runs in.
    Server {
        /// How the server is reached.
        endpoint: String,
        /// Where the endpoint means this server.
        instance: String,
    },
}

/// Which model ran: `provider/model#variant`. A property of an agent run or a turn, never of a
/// harness.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelRef {
    /// Who serves the model (`anthropic`, say).
    pub provider: String,
    /// The model's name at that provider.
    pub model: String,
    /// A variant of the model, when the provider names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

impl ModelRef {
    /// Read `provider/model[#variant]`. `None` for anything else: no `/`, or an empty provider,
    /// model or variant.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let (provider, rest) = s.split_once('/')?;
        let (model, variant) = match rest.split_once('#') {
            Some((m, v)) => (m, Some(v)),
            None => (rest, None),
        };
        if provider.is_empty() || model.is_empty() || variant.is_some_and(str::is_empty) {
            return None;
        }
        Some(Self {
            provider: provider.to_owned(),
            model: model.to_owned(),
            variant: variant.map(str::to_owned),
        })
    }
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.provider, self.model)?;
        if let Some(v) = &self.variant {
            write!(f, "#{v}")?;
        }
        Ok(())
    }
}

/// What a tool call does, as far as jkb's hooks care.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// A shell command.
    Shell {
        /// The command line as the agent wrote it.
        command: String,
        /// The agent asked for it to run in the background.
        background: bool,
    },
    /// A tool that writes files.
    Edit {
        /// The files it writes.
        paths: Vec<PathBuf>,
    },
    /// A tool that only reads.
    Read,
    /// A tool that starts another agent.
    Spawn {
        /// The type of agent it starts, when the call names one.
        agent_type: Option<String>,
        /// The agent runs in the background.
        background: bool,
    },
    /// Any other tool, by its name.
    Other(String),
}

/// One tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The harness's id for the call, when it gives one.
    pub id: Option<String>,
    /// The tool's name, as the harness spells it.
    pub tool: String,
    /// What the call does.
    pub kind: ToolKind,
    /// The call's input exactly as the harness sent it, opaque to jkb: an adapter that rewrites the
    /// call ([`HookReply::ShellEnv`]) starts from it, so every field jkb does not read survives.
    pub input: serde_json::Value,
}

/// How a session started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartSource {
    /// A new session.
    Startup,
    /// A session taken up again.
    Resume,
    /// The conversation was cleared.
    Clear,
    /// The context was compacted.
    Compact,
    /// Anything else, as the harness spelled it (`unknown` when it said nothing).
    Other(String),
}

impl StartSource {
    /// The source as the session registry records it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Startup => "startup",
            Self::Resume => "resume",
            Self::Clear => "clear",
            Self::Compact => "compact",
            Self::Other(s) => s,
        }
    }
}

/// Why a session asks for the operator's attention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// A tool call waits on the operator's permission.
    NeedsPermission,
    /// The session is idle, waiting for input.
    Idle,
    /// Anything else, as the harness spelled it.
    Other(String),
}

/// What a hook payload says happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessEvent {
    /// A session started.
    SessionStarted {
        /// How.
        source: StartSource,
    },
    /// A session ended. Optional: a harness may never send it, and a killed session sends nothing,
    /// which is why liveness is probed ([`SessionLiveness`]).
    SessionEnded {
        /// Why, as the harness said (`unknown` when it did not).
        reason: String,
    },
    /// The operator sent a prompt.
    Prompt {
        /// Its first line, when it has one.
        first_line: Option<String>,
    },
    /// The harness's own title for the session.
    TitleObserved {
        /// The title.
        title: String,
    },
    /// A tool call is about to run: the one event a reply can allow, deny or rewrite.
    ToolBefore(ToolCall),
    /// A tool call ran.
    ToolAfter {
        /// The call.
        call: ToolCall,
        /// It failed.
        failed: bool,
    },
    /// A tool call was denied by the harness's own permission rules.
    ToolDenied(ToolCall),
    /// A subagent started.
    AgentStarted(AgentRef),
    /// A subagent stopped. Only a `final` stop ends it: a harness whose agents go idle and resume
    /// says `final: false`, and that stop releases nothing.
    AgentStopped {
        /// The agent.
        agent: AgentRef,
        /// The agent will run no more.
        r#final: bool,
    },
    /// The session asks for the operator.
    Attention {
        /// Why.
        kind: AttentionKind,
        /// What it says, when it says something.
        message: Option<String>,
    },
    /// The agent's turn ended.
    TurnEnded,
}

/// A hook's verdict on a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    /// Run it without asking.
    Allow,
    /// Refuse it, saying why.
    Deny {
        /// What the agent is told.
        reason: String,
    },
    /// Ask the operator.
    Ask {
        /// What the operator is told, when there is something to say.
        reason: Option<String>,
    },
}

/// What a hook answers an event with. The adapter renders it ([`EventCodec::render`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookReply {
    /// No opinion: the harness carries on as if the hook were not there.
    Pass,
    /// A verdict on a [`HarnessEvent::ToolBefore`] call.
    Decide(Decision),
    /// Add these variables to a [`ToolKind::Shell`] call's environment, with the verdict that goes
    /// with them (`None` leaves the verdict to the harness's own rules, which then judge the rewritten
    /// call). The reply says what to add; each adapter applies it its own way.
    ShellEnv {
        /// The variables, in order.
        env: Vec<(String, String)>,
        /// The verdict, if any.
        decision: Option<Decision>,
    },
    /// Put this text into the model's context at this event.
    Context(String),
}

/// Where a running session takes a message pushed to it: a shape the adapter owns and only it reads.
///
/// **It never holds a long-lived secret**: only a credential the harness mints for that one session
/// may be kept in it. Its `Debug` prints nothing of it, so a log line cannot leak one.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeliveryTarget(serde_json::Value);

impl DeliveryTarget {
    /// The target `value`, in the adapter's own shape.
    #[must_use]
    pub fn new(value: serde_json::Value) -> Self {
        Self(value)
    }

    /// The adapter's value.
    #[must_use]
    pub fn as_value(&self) -> &serde_json::Value {
        &self.0
    }
}

impl fmt::Debug for DeliveryTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeliveryTarget(..)")
    }
}

/// How a push into a session went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryOutcome {
    /// The session took it.
    Delivered,
    /// The session was reached and would not take it, saying why.
    Refused(String),
    /// The session could not be reached, and why (never a credential).
    Unreachable(String),
}

/// Everything a hook payload says beside its event: who, where, and how to reach the session.
#[derive(Debug, Clone, PartialEq)]
pub struct HookEnvelope {
    /// The session.
    pub session: SessionRef,
    /// The subagent the event belongs to; `None` for the session's main agent.
    pub agent: Option<AgentRef>,
    /// The session's working directory, when the payload names it.
    pub cwd: Option<PathBuf>,
    /// What holds the session, when the adapter could name it from the hook's environment.
    pub holder: Option<Holder>,
    /// Where the session takes pushed messages, when the harness says.
    pub delivery: Option<DeliveryTarget>,
}

/// One process, as the edge read it: enough to walk a hook's parent chain.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcEntry {
    /// Its parent's pid.
    pub ppid: u32,
    /// Its `comm`: the name it was executed by.
    pub comm: String,
    /// What its executable resolves to, when that can be read.
    pub exe: Option<PathBuf>,
}

/// What an adapter may read of a hook's surroundings, resolved at the edge so parsing is a function
/// of its arguments. Which variables matter is the adapter's business: this names none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HookEnv {
    /// The hook process's environment variables.
    pub vars: BTreeMap<String, String>,
    /// Where this process's pids mean something (`host[#boot][/pidns]`); empty names nowhere, and a
    /// holder is then never named.
    pub instance: String,
    /// This runs in jkb's dev container.
    pub container: bool,
    /// The hook process's own pid.
    pub pid: u32,
    /// Its parent's pid.
    pub parent: u32,
    /// The processes above the hook that the edge read, by pid. Empty where there is no process
    /// table to read.
    pub procs: BTreeMap<u32, ProcEntry>,
}

/// Why a payload could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// It is not JSON, or not the harness's payload shape at all.
    #[error("the hook payload is not readable: {0}")]
    Unreadable(String),
    /// It names no event.
    #[error("the hook payload names no event")]
    NoEvent,
    /// It names no session.
    #[error("the hook payload names no session")]
    NoSession,
    /// A field its event needs is missing.
    #[error("the hook payload's {event} names no {field}")]
    Missing {
        /// The event.
        event: String,
        /// The missing field.
        field: &'static str,
    },
    /// An event jkb does not act on.
    #[error("jkb does not act on the hook event {0}")]
    Unhandled(String),
}

/// A subagent template, as an [`Installer`] renders it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentTemplate {
    /// Its name, which is its agent type on every harness.
    pub name: String,
    /// What it is for.
    pub description: String,
    /// Its instructions.
    pub prompt: String,
}

/// A command template, as an [`Installer`] renders it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandTemplate {
    /// Its name.
    pub name: String,
    /// What it is for.
    pub description: String,
    /// Its body.
    pub body: String,
}

/// What a session is started with ([`Launcher::start`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LaunchSpec {
    /// The session id to start it under, when the harness lets the caller choose.
    pub session_id: Option<String>,
    /// Where it starts.
    pub cwd: Option<PathBuf>,
    /// Its first prompt.
    pub prompt: Option<String>,
}

/// One agent harness, and what it can do.
///
/// [`Harness::events`] and [`Harness::workspace`] are required. Every other capability is optional,
/// and its accessor names the one way jkb degrades without it.
pub trait Harness: Send + Sync {
    /// Its id, which every row it writes records.
    fn id(&self) -> HarnessId;

    /// Its name, where the harness itself is the subject of a screen or a notification.
    fn display_name(&self) -> &'static str;

    /// How its hook payloads are read and its replies written. Required.
    fn events(&self) -> &dyn EventCodec;

    /// Where its agents work. Required.
    fn workspace(&self) -> &dyn Workspace;

    /// How a session's liveness is proven. Without it, every session's liveness is `Unknown`, which
    /// licenses nothing: no session is ever ended, and no claim freed, on its account.
    fn liveness(&self) -> Option<&dyn SessionLiveness>;

    /// How a message is pushed into a running session. Without it, a run request's result waits for
    /// the session's next hook event that can carry [`HookReply::Context`], or is read with
    /// `jkb exec`; the forwarder posts nothing to it.
    fn delivery(&self) -> Option<&dyn Delivery>;

    /// How jkb's templates are written in its format. Without it, `jkb workflow agent install`
    /// refuses, naming the harness.
    fn installer(&self) -> Option<&dyn Installer>;

    /// How a session is started and resumed. Without it, the app offers no Resume.
    fn launcher(&self) -> Option<&dyn Launcher>;

    /// Its activity feed, for agent tracing. Without it, a trace has the dev-script, run-request and
    /// lifecycle records only, and `jkb trace report` says so.
    fn activity_feed(&self) -> Option<&dyn crate::trace::ActivityFeed>;
}

/// Reads a harness's hook payloads and writes its replies.
pub trait EventCodec {
    /// Read one hook payload.
    ///
    /// # Errors
    /// The payload is unreadable, names no event or session, lacks a field its event needs, or is an
    /// event jkb does not act on ([`ParseError`]).
    fn parse(&self, raw: &[u8], env: &HookEnv) -> Result<(HookEnvelope, HarnessEvent), ParseError>;

    /// The bytes that answer `event` with `reply`. [`HookReply::Pass`] is always empty, and a reply
    /// that does not fit the event (a verdict on anything but a tool call about to run) is rendered as
    /// `Pass`: a hook never answers something the harness did not ask.
    fn render(&self, event: &HarnessEvent, reply: &HookReply) -> Vec<u8>;

    /// The session the process with this environment runs in, if any: how a `jkb` command run by an
    /// agent finds its own session.
    fn caller_session_from_env(&self, env: &HookEnv) -> Option<String>;
}

/// Proves whether a session's holder is gone.
pub trait SessionLiveness {
    /// Whether `holder` is alive, seen from this process, whose instance is `here`. `No` only when
    /// its end is proven; anything that cannot be established is `Unknown`.
    fn probe(&self, holder: &Holder, here: &str) -> jkb_fsm::Fact;
}

/// Pushes a message into a running session.
pub trait Delivery {
    /// Deliver `body` to `target`.
    fn deliver(&self, target: &DeliveryTarget, body: &str) -> DeliveryOutcome;
}

/// Where a harness's agents work.
pub trait Workspace {
    /// Where the harness puts its agents' worktrees of the checkout at `repo`, if it keeps them in
    /// one place.
    fn agent_worktree_root(&self, repo: &Path) -> Option<PathBuf>;

    /// The scratch root the harness gives the processes of user `uid`, if it has one.
    fn scratch_root(&self, uid: u32) -> Option<PathBuf>;

    /// Beside the scratch root, the directories under `home` an agent may edit without asking.
    fn edit_allow_roots(&self, home: &Path) -> Vec<PathBuf>;
}

/// Writes jkb's templates in a harness's own format.
pub trait Installer {
    /// The files that install `t`: each path, relative to the checkout, and its bytes.
    fn render_agent(&self, t: &AgentTemplate) -> Vec<(PathBuf, Vec<u8>)>;

    /// The files that install `c`.
    fn render_command(&self, c: &CommandTemplate) -> Vec<(PathBuf, Vec<u8>)>;
}

/// Starts and resumes sessions.
pub trait Launcher {
    /// The argv that starts a session as `s` says.
    fn start(&self, s: &LaunchSpec) -> Vec<String>;

    /// The argv that resumes `session`, if the harness can.
    fn resume(&self, session: &str) -> Option<Vec<String>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_model_ref_reads_and_writes_provider_model_and_variant() {
        let m = ModelRef::parse("anthropic/opus#1m").unwrap();
        assert_eq!(
            m,
            ModelRef {
                provider: "anthropic".into(),
                model: "opus".into(),
                variant: Some("1m".into()),
            }
        );
        assert_eq!(m.to_string(), "anthropic/opus#1m");
        let plain = ModelRef::parse("openai/gpt").unwrap();
        assert_eq!(plain.variant, None);
        assert_eq!(plain.to_string(), "openai/gpt");
        for bad in ["", "opus", "/opus", "anthropic/", "anthropic/opus#", "#x"] {
            assert_eq!(ModelRef::parse(bad), None, "{bad:?}");
        }
    }

    proptest! {
        #[test]
        fn a_model_ref_round_trips_through_its_text(
            provider in "[a-z0-9-]{1,12}",
            model in "[a-z0-9.-]{1,12}",
            variant in proptest::option::of("[a-z0-9]{1,6}"),
        ) {
            let m = ModelRef { provider, model, variant };
            prop_assert_eq!(ModelRef::parse(&m.to_string()), Some(m));
        }
    }

    /// A delivery target can hold a per-session credential, so no log line may print it.
    #[test]
    fn a_delivery_target_prints_nothing_of_itself() {
        let t = DeliveryTarget::new(serde_json::json!({ "token": "secret" }));
        assert!(!format!("{t:?}").contains("secret"));
        assert_eq!(t.as_value()["token"], "secret");
    }

    #[test]
    fn a_harness_id_is_its_text() {
        let id = HarnessId::new("h1");
        assert_eq!(id.as_str(), "h1");
        assert_eq!(id.to_string(), "h1");
        assert_eq!(serde_json::to_value(&id).unwrap(), serde_json::json!("h1"));
    }

    #[test]
    fn a_start_source_is_recorded_as_its_word() {
        assert_eq!(StartSource::Compact.as_str(), "compact");
        assert_eq!(StartSource::Other("unknown".into()).as_str(), "unknown");
    }

    /// Every event and reply crosses JSON and back: a test double's payloads are these values,
    /// serialized, so a variant serde cannot write would fail only when a test first sent it.
    #[test]
    fn every_event_and_reply_round_trips_through_json() {
        let call = ToolCall {
            id: Some("t1".into()),
            tool: "Shell".into(),
            kind: ToolKind::Shell {
                command: "ls".into(),
                background: false,
            },
            input: serde_json::json!({ "command": "ls" }),
        };
        let agent = AgentRef {
            id: "a1".into(),
            agent_type: Some("reviewer".into()),
            parent: None,
        };
        let events = [
            HarnessEvent::SessionStarted {
                source: StartSource::Other("x".into()),
            },
            HarnessEvent::SessionEnded {
                reason: "exit".into(),
            },
            HarnessEvent::Prompt { first_line: None },
            HarnessEvent::TitleObserved { title: "t".into() },
            HarnessEvent::ToolBefore(call.clone()),
            HarnessEvent::ToolAfter {
                call: ToolCall {
                    kind: ToolKind::Other("Web".into()),
                    ..call.clone()
                },
                failed: true,
            },
            HarnessEvent::ToolDenied(ToolCall {
                kind: ToolKind::Edit {
                    paths: vec!["/a".into()],
                },
                ..call.clone()
            }),
            HarnessEvent::AgentStarted(agent.clone()),
            HarnessEvent::AgentStopped {
                agent,
                r#final: false,
            },
            HarnessEvent::Attention {
                kind: AttentionKind::Other("x".into()),
                message: Some("m".into()),
            },
            HarnessEvent::TurnEnded,
        ];
        for e in events {
            let v = serde_json::to_value(&e).unwrap();
            assert_eq!(serde_json::from_value::<HarnessEvent>(v).unwrap(), e);
        }
        let replies = [
            HookReply::Pass,
            HookReply::Decide(Decision::Deny { reason: "r".into() }),
            HookReply::ShellEnv {
                env: vec![("K".into(), "v".into())],
                decision: Some(Decision::Ask { reason: None }),
            },
            HookReply::Context("c".into()),
        ];
        for r in replies {
            let v = serde_json::to_value(&r).unwrap();
            assert_eq!(serde_json::from_value::<HookReply>(v).unwrap(), r);
        }
    }

    /// A holder's kind is in its serialized form, so a stored one says which kind of probe it needs.
    #[test]
    fn a_holder_serializes_with_its_kind() {
        let h = Holder::Process {
            pid: 7,
            instance: "h#b".into(),
        };
        let v = serde_json::to_value(&h).unwrap();
        assert_eq!(v["kind"], "process");
        assert_eq!(serde_json::from_value::<Holder>(v).unwrap(), h);
    }
}
