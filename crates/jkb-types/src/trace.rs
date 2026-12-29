//! Agent tracing's neutral vocabulary: the records an activity spool holds, and the capability a
//! harness implements to produce them ([`ActivityFeed`]).
//!
//! A record is one line of NDJSON under `~/.jkb/logs/trace/<day>/`: a `kind`, the fields every record
//! shares ([`Common`]) and the kind's own ([`Body`]). Two producers write them — a harness's activity
//! feed (model turns, tool calls, prompts, agent runs) and the dev scripts (build processes, gate
//! steps and test binaries, pool samples, waits) — and `jkb_core::trace` reads them back.
//!
//! **Nothing personal or secret.** A record carries no command text, no argument other than a crate
//! name, no path, no prompt text, no tool input or output, no token or ticket, and no user name. A
//! shell command a harness ran is classified into a [`CommandKind`] token instead.
//!
//! **Harness-neutral.** No type here names a harness: a model is a field of [`Turn`], not of the
//! harness, and what a harness's log looks like is the business of its adapter, which implements
//! [`ActivityFeed`].

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The record format's version, every line's `"v"`.
pub const RECORD_VERSION: u32 = 1;

/// The fields every record carries. Ids and parents are `OpenTelemetry`-shaped (16 hex digits), so an
/// OTLP export later is a mapping, not a redesign.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Common {
    /// This record's id: 16 lowercase hex digits.
    pub id: String,
    /// The record this one nests under (a gate step under its `check.sh` process).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The harness that produced it, for a feed's records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// The harness session it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The subagent it belongs to; absent for a session's main agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// The run request it ran under (`JKB_EXEC_REQUEST`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_request: Option<i64>,
    /// When it started (Unix ms).
    pub start_ms: i64,
    /// When it ended (Unix ms); absent for a mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<i64>,
    /// Where the data came from when more than one producer can write it (`log`, `otel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// One model request: its tokens and its time.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    /// The harness's id for the request: the natural key turns are de-duplicated on.
    pub request_id: String,
    /// The model that answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Input tokens not read from or written to the cache.
    #[serde(rename = "in")]
    pub input: u64,
    /// Input tokens read from the cache.
    pub cache_read: u64,
    /// Input tokens written to the cache.
    pub cache_write: u64,
    /// Output tokens.
    pub out: u64,
}

/// One tool call, from its request to its result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    /// The harness's id for the call: the natural key.
    pub tool_use_id: String,
    /// The tool's name.
    pub tool: String,
    /// Whether its result was an error.
    pub error: bool,
    /// A shell call's [`CommandKind`] token, never its text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_kind: Option<String>,
    /// The subagent an agent-spawning call started, when its result names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_agent: Option<String>,
}

/// A prompt from the operator to a main agent: a timestamp only (`start_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prompt {}

/// A subagent's run, first to last activity.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRun {
    /// Its type, as the harness names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
}

/// Pressure-stall time a process saw (`/proc/pressure`), in ms over its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Psi {
    /// Some task waited for a CPU.
    pub cpu_some_ms: u64,
    /// Some task waited for I/O.
    pub io_some_ms: u64,
    /// Every task waited for I/O.
    pub io_full_ms: u64,
}

/// How many builds were running in the container when a process started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Concurrent {
    /// Every live build, this one excluded.
    pub all: u32,
    /// Those in the same build pool.
    pub same_pool: u32,
}

/// One run of a dev-script cargo wrapper.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proc {
    /// The wrapper (`test.sh`, `check.sh`).
    pub script: String,
    /// The cargo subcommand it ran (`test`, `build`), or `-` for none.
    pub cmd: String,
    /// The crates it named with `-p`.
    #[serde(default)]
    pub packages: Vec<String>,
    /// Whether it named none: a whole-workspace run.
    pub workspace: bool,
    /// The build pool's directory name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_pool: Option<String>,
    /// The target directory's filesystem type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_fs: Option<String>,
    /// The working directory's filesystem type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd_fs: Option<String>,
    /// The checkout's branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Its exit status.
    pub exit: i32,
    /// Its children's CPU time (user + system).
    #[serde(default)]
    pub cpu_ms: u64,
    /// Pressure-stall time over its run, where the kernel reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub psi: Option<Psi>,
    /// The one-minute load average at its start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loadavg1: Option<f64>,
    /// Builds running when it started.
    #[serde(default)]
    pub concurrent: Concurrent,
    /// Build units this run rebuilt (`.fingerprint` entries newer than its start).
    #[serde(default)]
    pub rebuilt_units: u64,
    /// Build units in the pool.
    #[serde(default)]
    pub total_units: u64,
    /// Time cargo waited on its own build-directory lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_wait_ms: Option<u64>,
    /// The pool's size from its size cache (KB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_kb: Option<u64>,
    /// The pool's budget (GB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_budget_gb: Option<u64>,
    /// Time spent waiting for the pool's shared lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_lock_wait_ms: Option<u64>,
    /// Whether this run cleaned the pool, and so built cold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_cleaned: Option<bool>,
    /// What the clean freed (GB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_freed_gb: Option<u64>,
    /// Free space on the host disk (GB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_free_gb: Option<u64>,
    /// Free space in Docker's VM disk (GB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_free_gb: Option<u64>,
}

/// A step inside a process: a gate step (`gate:<name>`) or a test binary (`test-binary:<name>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// `gate:<step>` or `test-binary:<binary>`.
    pub name: String,
    /// Its exit status, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    /// Tests passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passed: Option<u32>,
    /// Tests failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<u32>,
}

/// A build pool's size and the free disk, sampled.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolSample {
    /// The pool's directory name.
    pub pool: String,
    /// Its size (KB).
    pub kb: u64,
    /// Its budget (GB).
    pub budget_gb: u64,
    /// Free space on the host disk (GB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_free_gb: Option<u64>,
    /// Free space in Docker's VM disk (GB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_free_gb: Option<u64>,
}

/// Time blocked on something other than work.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    /// What it waited on (`land_lock_busy`).
    pub wait_kind: String,
    /// The branch holding the lock, for a land-lock wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_branch: Option<String>,
}

/// A record's own fields, by kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    /// A model request.
    Turn(Turn),
    /// A tool call.
    Tool(ToolCall),
    /// An operator prompt.
    Prompt(Prompt),
    /// A subagent's run.
    Agent(AgentRun),
    /// A dev-script wrapper run.
    Proc(Box<Proc>),
    /// A gate step or test binary.
    Step(Step),
    /// A build-pool sample.
    Pool(PoolSample),
    /// A wait.
    Wait(Wait),
}

impl Body {
    /// The `kind` the line carries.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Turn(_) => "turn",
            Self::Tool(_) => "tool",
            Self::Prompt(_) => "prompt",
            Self::Agent(_) => "agent",
            Self::Proc(_) => "proc",
            Self::Step(_) => "step",
            Self::Pool(_) => "pool",
            Self::Wait(_) => "wait",
        }
    }
}

/// One spool line: the shared fields and the kind's own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// The shared fields.
    #[serde(flatten)]
    pub common: Common,
    /// The kind and its fields.
    #[serde(flatten)]
    pub body: Body,
}

impl Record {
    /// The record's end, or its start for a mark.
    #[must_use]
    pub fn end_or_start(&self) -> i64 {
        self.common.end_ms.unwrap_or(self.common.start_ms)
    }
}

/// What a shell command a harness ran was, as one token: never its arguments, paths or text.
///
/// `script:<name>` for `./scripts/<name>.sh`, `jkb:<sub>[.<sub2>]` for a jkb call, `vcs:<sub>` for
/// version control, `pnpm`, or `other`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CommandKind(pub String);

impl CommandKind {
    /// Anything the classifier does not name.
    #[must_use]
    pub fn other() -> Self {
        Self("other".to_owned())
    }

    /// The token.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// When a harness's hook fired, in neutral terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookKind {
    /// A main agent's turn ended.
    TurnEnded,
    /// A subagent ended.
    AgentEnded,
    /// The session ended.
    SessionEnded,
}

/// A hook event, as a feed's adapter read it from its harness's payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEvent {
    /// When it fired.
    pub kind: HookKind,
    /// The session.
    pub session: String,
    /// The subagent, for [`HookKind::AgentEnded`].
    pub agent_id: Option<String>,
    /// Its type.
    pub agent_type: Option<String>,
    /// The harness's record of the main agent's activity, where the payload names one.
    pub main_log: Option<PathBuf>,
    /// The harness's record of the subagent's, for [`HookKind::AgentEnded`].
    pub agent_log: Option<PathBuf>,
}

/// How far a feed has read each log it folds: a byte offset per log, keyed by the log's name in the
/// session (`main`, or a subagent's id). The caller persists it between folds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeedCursor {
    /// Offset per log.
    pub offsets: BTreeMap<String, u64>,
    /// The tool calls each log left open: log → the call's id → the byte offset of the line that
    /// opened it. The next fold restores each from its line instead of re-reading the log from
    /// there, so a call that never ends (an agent killed mid-call) neither holds the offset back nor
    /// makes every later fold write again what an earlier one wrote.
    pub open: BTreeMap<String, BTreeMap<String, u64>>,
}

/// What one fold produced.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FeedBatch {
    /// The records.
    pub records: Vec<Record>,
    /// Lines or entries it could not read, counted rather than failed on.
    pub skipped: u64,
}

/// A harness's activity feed: what the harness recorded about its agents' work, folded into
/// neutral records. A harness without one still gets the dev-script, run-request and lifecycle
/// records; only model turns and tool calls are missing.
pub trait ActivityFeed {
    /// The harness's name, every record's `harness`.
    fn harness(&self) -> &'static str;

    /// Read a hook payload into a neutral event; `None` for one this feed does not fold on.
    fn hook_event(&self, payload: &str) -> Option<HookEvent>;

    /// Fold whatever the harness recorded since `cursor` for this hook event into neutral records,
    /// advancing `cursor`. Never fails the caller: a record it cannot read is counted in `skipped`.
    fn fold(&self, event: &HookEvent, cursor: &mut FeedCursor) -> FeedBatch;

    /// Classify a shell command the harness ran.
    fn command_kind(&self, command: &str) -> CommandKind;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_round_trips_with_its_kind_beside_the_shared_fields() {
        let r = Record {
            common: Common {
                id: "0123456789abcdef".into(),
                session: Some("s".into()),
                start_ms: 1,
                end_ms: Some(2),
                ..Common::default()
            },
            body: Body::Turn(Turn {
                request_id: "r".into(),
                model: Some("m".into()),
                input: 1,
                cache_read: 2,
                cache_write: 3,
                out: 4,
            }),
        };
        let line = serde_json::to_string(&r).unwrap();
        assert!(line.contains("\"kind\":\"turn\""), "{line}");
        assert!(line.contains("\"in\":1"), "{line}");
        let back: Record = serde_json::from_str(&line).unwrap();
        assert_eq!(back, r);
    }
}
