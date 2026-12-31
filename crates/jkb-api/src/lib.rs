//! Typed operations over the knowledge base (design r3.2 H4, `openspec/changes/jkb-message-queue/`).
//!
//! **The op enum is the allowlist.** A process that must not open `jkb.db` itself — the dev
//! container, once stage 3's daemon exists — reaches the knowledge base only through a [`Request`],
//! and an operation that is not a variant cannot be asked for. An op is admissible only if it is
//! pure database work: nothing here makes the process that serves it read or write a file, fetch a
//! URL or run a command. Adding a variant is a code change reviewed against design H4's exclusion
//! table.
//!
//! **One dispatch.** [`LocalBackend`] serves requests in-process against a [`Db`]; the host CLI
//! uses it directly, and the daemon will be `LocalBackend` behind HTTP. So a request cannot be
//! answered one way locally and another way remotely.
//!
//! **Version skew is the normal state** between a container's `jkb` and the host's: an unknown op
//! or an unknown request field is refused (`deny_unknown_fields`), response fields are only ever
//! added, and an op never changes meaning — a changed meaning is a new op name.
//!
//! Stage 2 shipped the message-queue ops (`mq.*`), stage 5 the notification ops (`notify.*`), stage
//! 6.1 the agent read set (`kb.*`, `task.ready`/`show`/`subtasks`, in [`kb`]), 6.2 the task-mutate
//! set, 6.3 `ingest.text`, and 6.4 the Claude Code session registry (`session.*`), fed by the hook.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jkb_core::claude_session;
use jkb_core::mq::{self, Created, Draft, QueueError, Start, TopicSpec};
use jkb_core::notify::{self, NotifEvent, Observation};
use jkb_core::Db;
use jkb_types::Embedder;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod check;
pub mod ci_poll;
pub mod claims;
pub mod designs;
pub mod exec;
pub mod health;
pub mod ingest;
pub mod inv;
pub mod items;
pub mod kb;
pub mod land;
pub mod message_board;
pub mod namespaces;
pub mod onboard;
pub mod prs;
pub mod queue;
pub mod rbac;
pub mod removals;
pub mod review;
pub mod review_gate;
pub mod scrub;
pub mod send;
pub mod sessions;
pub mod staging;
pub mod tasks;
pub mod timeline;
pub mod workflows;

/// This crate's directory, read at run time from the `CARGO_MANIFEST_DIR` that `cargo test` sets.
///
/// Not the compile-time `env!` form: the build directory is shared across checkouts, so a test
/// binary compiled in one worktree is reused by another, and a baked path keeps naming the first
/// one — after that worktree is deleted, every test reading a repo file through it fails `NotFound`.
#[cfg(test)]
pub(crate) fn manifest_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo test sets CARGO_MANIFEST_DIR"),
    )
}

/// A file of the repository, by its path from the repository root: the one way this crate's tests
/// read outside its directory. Pass a string literal: `dev-scripts.test.sh` case22 reads every call
/// and holds `crates/fast-tier-inputs` to them, so the fast tier tests this crate when one changes.
#[cfg(test)]
pub(crate) fn repo_file(path: &str) -> std::path::PathBuf {
    manifest_dir().join("../..").join(path)
}

/// Whether a count is zero: a field an older daemon does not know is left out of a request then.
#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One operation. Serialized with an `"op"` tag, e.g. `{"op":"mq.send","topic":"t",…}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
pub enum Request {
    /// Create a topic (idempotent for an identical spec).
    #[serde(rename = "mq.topic_create")]
    MqTopicCreate {
        /// The topic.
        topic: String,
        /// Its spec; omitted fields take the defaults.
        #[serde(default)]
        spec: SpecInput,
    },
    /// Send a message.
    #[serde(rename = "mq.send")]
    MqSend {
        /// The topic.
        topic: String,
        /// What the message is about.
        key: String,
        /// What consumers dispatch on.
        kind: String,
        /// The body.
        payload: Value,
        /// Overrides the topic's default TTL.
        #[serde(default)]
        ttl_ms: Option<i64>,
        /// Who sent it.
        producer: String,
    },
    /// Create a consumer group (an existing one keeps its position).
    #[serde(rename = "mq.group_create")]
    MqGroupCreate {
        /// The topic.
        topic: String,
        /// The group.
        group: String,
        /// Start before everything the topic holds, instead of after it.
        #[serde(default)]
        from_start: bool,
    },
    /// Messages after the group's position.
    #[serde(rename = "mq.poll")]
    MqPoll {
        /// The topic.
        topic: String,
        /// The group.
        group: String,
        /// At most this many.
        max: usize,
        /// The consumer's fetch position: read after this seq when it is past the committed
        /// position (messages handed on but not yet acked).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<i64>,
    },
    /// Commit the group's position through `seq`.
    #[serde(rename = "mq.ack")]
    MqAck {
        /// The topic.
        topic: String,
        /// The group.
        group: String,
        /// The seq to commit through.
        seq: i64,
    },
    /// Remove a consumer group (a consumer leaving for good); idempotent.
    #[serde(rename = "mq.group_delete")]
    MqGroupDelete {
        /// The topic.
        topic: String,
        /// The group.
        group: String,
    },
    /// Remove idle groups and reap consumed, expired messages.
    #[serde(rename = "mq.compact")]
    MqCompact {
        /// Ignore each topic's compaction interval.
        #[serde(default)]
        force: bool,
    },
    /// Every topic's holdings and groups.
    ///
    /// An EMPTY STRUCT variant, not a unit one: serde ignores extra keys on a unit variant of an
    /// internally tagged enum even under `deny_unknown_fields`, so `{"op":"mq.inspect","topic":…}`
    /// parsed and answered for every topic. Every field-less op must be written this way.
    #[serde(rename = "mq.inspect")]
    MqInspect {},
    /// The newest messages a topic holds, oldest first, without touching any group.
    #[serde(rename = "mq.tail")]
    MqTail {
        /// The topic.
        topic: String,
        /// At most this many.
        limit: usize,
    },
    /// One Claude Code hook event, as the hook observed it. The daemon runs the notification
    /// machine against its record of the session and sends the effects on `claude/notify` — and,
    /// for every event but `session_ended`, records the process as running in the session registry
    /// ([`jkb_core::claude_session::seen`]), which repairs a `session.started` that was lost.
    #[serde(rename = "notify.event")]
    NotifyEvent {
        /// The session id, sanitized to `[A-Za-z0-9_-]` (anything else is refused).
        session: String,
        /// What happened.
        event: HookEvent,
        /// The tool that just finished (`PostToolUse`), if any.
        #[serde(default)]
        tool: String,
        /// The notification text (`Notification`), if any.
        #[serde(default)]
        message: String,
        /// The session's working directory.
        #[serde(default)]
        cwd: String,
        /// The `claude` process's pid, or empty when the hook had none it could trust. A pid is refused
        /// without its `instance` (`jkb_core::notify::check_owner_and_instance`).
        #[serde(default)]
        owner: String,
        /// Where `owner` means something: `host[#boot][/pidns]`, built by `jkb notify hook`.
        #[serde(default)]
        instance: String,
        /// This process's inbox, from the hook's environment, recorded on the row this event makes live
        /// exactly as `session.started` records one, and honoured from the same callers: a row an event
        /// created (its start lost, or sent under another pid) must still be one results can be posted
        /// to. None keeps the row's. Omitted when absent, so a hook with no inbox sends what an older
        /// daemon accepts; a daemon older than this field refuses it as unknown, and the hook sends the
        /// event again without it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inbox: Option<Inbox>,
    },
    /// Every notification the daemon holds a record of, for a producer's `SessionStart` sweep.
    #[serde(rename = "notify.open_sessions")]
    NotifyOpenSessions {},
    /// A producer judged the session gone from its record: withdraw the notification, but only if
    /// the record still names the owner and instance that judgement was made from.
    #[serde(rename = "notify.gone")]
    NotifyGone {
        /// The session.
        session: String,
        /// The record's owner pid, as the producer read it.
        owner: String,
        /// The record's instance, as the producer read it.
        instance: String,
    },
    /// A Claude Code session started, resumed, was cleared into or compacted
    /// ([`jkb_core::claude_session`]): this process holds it.
    #[serde(rename = "session.started")]
    SessionStarted {
        /// The session id, sanitized to `[A-Za-z0-9_-]` (anything else is refused).
        session: String,
        /// The payload's `source` (`startup`, `resume`, `clear`, `compact`, …).
        source: String,
        /// The `claude` process's pid, or empty when the hook had none it could trust. Refused without
        /// its `instance`.
        #[serde(default)]
        pid: String,
        /// Where `pid` means something: `host[#boot][/pidns]`.
        #[serde(default)]
        instance: String,
        /// The session's working directory.
        #[serde(default)]
        cwd: String,
        /// This process's inbox, from the hook's environment — honoured only from the harness (the
        /// operator or the container's credential) or the session's own ticket, so no session can
        /// point another's results at a socket it controls. A start without one keeps the inbox the
        /// process already registered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inbox: Option<Inbox>,
    },
    /// A Claude Code session ended, as its own process reported: that process's hold ends. The session
    /// stays live while another process holds it.
    #[serde(rename = "session.ended")]
    SessionEnded {
        /// The session id.
        session: String,
        /// The payload's `reason` (`prompt_input_exit`, `clear`, `resume`, `other`, …).
        reason: String,
        /// The reporting `claude` process's pid, or empty.
        #[serde(default)]
        pid: String,
        /// Where `pid` means something.
        #[serde(default)]
        instance: String,
    },
    /// A producer proved a process gone: end its hold on the session, if still live.
    #[serde(rename = "session.gone")]
    SessionGone {
        /// The session id.
        session: String,
        /// The pid the producer probed, as `session.list` reported it.
        pid: String,
        /// Its instance, as `session.list` reported it.
        instance: String,
    },
    /// Many `session.gone` in one request and one transaction: a sweep's verdicts on a listing page,
    /// so a registry holding thousands of provably gone rows is ended in a round trip per page rather
    /// than per row. Each row is the same compare-and-set as `session.gone`. At most
    /// `jkb_core::claude_session::LIST_CAP` rows.
    #[serde(rename = "session.gone_many")]
    SessionGoneMany {
        /// The processes proved gone, each as `session.list` reported it.
        rows: Vec<GoneRow>,
    },
    /// The session registry, one row per process holding a session: the live rows, least recently
    /// seen first (what a sweep probes), or every one — a page at a time.
    #[serde(rename = "session.list")]
    SessionList {
        /// Include ended rows, most recently seen first.
        #[serde(default)]
        all: bool,
        /// Continue after this: the `next` of the previous page, sent back as it came, with the same
        /// `all`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    /// What the hook read of a session's name ([`jkb_core::claude_session::names::observe`]): the
    /// first line of a prompt, kept only for the session's first, and Claude Code's own title for it,
    /// which replaces the one recorded. Either may be absent. Honoured only from whoever may vouch for
    /// the session (the operator, the container credential, or the session's own ticket).
    #[serde(rename = "session.observe")]
    SessionObserve {
        /// The session id.
        session: String,
        /// The first line of the prompt the operator just sent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        first_message: Option<String>,
        /// Claude Code's title for the session, as the payload or the transcript gives it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claude_title: Option<String>,
    },
    /// The operator names a session ([`jkb_core::claude_session::names::rename`]): the first rung of
    /// its name, kept with the session. An empty name clears it. The operator's alone.
    #[serde(rename = "session.rename")]
    SessionRename {
        /// The session id.
        session: String,
        /// The name; empty clears it.
        #[serde(default)]
        name: String,
    },
    /// The operator sends tasks to a running session ([`send::send`]), instead of starting a second
    /// session on them: each is recorded as sent to it, and jkb delivers an operator request naming
    /// them (the run-request results' delivery: its socket or its hook). Refused for a session that
    /// is not running, a task in another repository, or one another session is on. The operator's
    /// alone.
    #[serde(rename = "session.send")]
    SessionSend(send::SendAsk),
    #[serde(rename = "session.role")]
    /// Register the role a Claude Code session's main agent acts as — the app's Discuss and New
    /// prompt sessions, as `designer` for their design — before it starts. Its tickets then resolve
    /// to it, capped by what the minting credential may grant. The operator's alone, and not
    /// changelogged, like a grant ([`jkb_core::claude_session::roles`]).
    SessionRole {
        /// The session id.
        session: String,
        /// The role: `designer`, or any other the minting credential may grant.
        role: String,
        /// Its scope, one of two: the design it writes (and every design nested under it) …
        #[serde(default, skip_serializing_if = "Option::is_none")]
        design: Option<String>,
        /// … or a repo whose designs (`designs/<repo>`, made before or after) it writes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
    },
    /// The operator sets a strategy on a session, scoped to repositories
    /// ([`jkb_core::claude_session::strategy::set`]): a live grant, read at each gated act, that
    /// widens who approves designs and who lands for that session's main agent on tasks in scope
    /// ([`jkb_core::workflow::store::current_for`]). Nothing is written to any task. The operator's
    /// alone, like `workflow.set`. With `preview`, nothing is written: the answer names what it would
    /// widen now, for the confirmation.
    #[serde(rename = "session.strategy")]
    SessionStrategy {
        /// The session id.
        session: String,
        /// A preset or definition name; absent (or empty) for the app default, which clears the
        /// session's strategy.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strategy: Option<String>,
        /// The repository keys it applies in: at least one with a strategy, none with the app
        /// default.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repos: Vec<String>,
        /// Only say what setting it would widen.
        #[serde(default)]
        preview: bool,
    },
    /// A session's "work autonomously" toggle ([`jkb_core::autonomy`]): without
    /// `on`, where it stands (`watch`); with `on`, the operator switches it on or off. While it is
    /// on, jkb reminds the session through its inbox when it sits idle with ready work. Setting it is
    /// the operator's alone, checked again in the callee.
    #[serde(rename = "session.autonomy")]
    SessionAutonomy {
        /// The session id.
        session: String,
        /// Switch it on (`true`) or off (`false`); absent, only read it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<bool>,
        /// How long it must sit idle before a nudge, in minutes (5 to 240; 15 when absent).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idle_after_min: Option<u32>,
        /// The repo whose frontier it is reminded of; absent, the one its tasks record.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
    },
    /// A session's landing gate ([`jkb_core::session_gate::get`]): `local` (the full gate, and the
    /// default) or `ci` (the fast gate, with the full set left to CI).
    #[serde(rename = "session.gate.get")]
    SessionGateGet {
        /// The session id; absent, the calling session's own (a ticket names it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// Set a session's landing gate ([`jkb_core::session_gate::set`]). The operator's: `ci` weakens
    /// the local landing gate.
    #[serde(rename = "session.gate.set")]
    SessionGateSet {
        /// The session id.
        session: String,
        /// The gate.
        gate: jkb_types::SessionGate,
    },
    /// The namespace of the mount holding a working directory — what an unscoped read defaults to.
    #[serde(rename = "kb.ambient")]
    KbAmbient {
        /// The client's working directory, absolute, in its own filesystem.
        cwd: String,
        /// The client's `$HOME`, so a directory under it is looked up under the server's
        /// ([`kb::ambient`]). Empty for none.
        #[serde(default)]
        home: String,
    },
    /// The items a query DSL matches.
    #[serde(rename = "kb.query")]
    KbQuery {
        /// The query DSL.
        dsl: String,
        /// The scope when the DSL names none.
        #[serde(default)]
        default_scope: Option<String>,
        /// At most this many (ignored with `count`).
        #[serde(default)]
        limit: Option<usize>,
        /// Answer how many instead of which.
        #[serde(default)]
        count: bool,
        /// The order to list in, applied before `limit`.
        #[serde(default)]
        order: kb::QueryOrder,
    },
    /// The children of a namespace or container.
    #[serde(rename = "kb.ls")]
    KbLs {
        /// The namespace path or item uid; top level when absent.
        #[serde(default)]
        path: Option<String>,
        /// Include terminal items and chunks.
        #[serde(default)]
        all: bool,
        /// Descend into every namespace below.
        #[serde(default)]
        recursive: bool,
    },
    /// A subtree.
    #[serde(rename = "kb.tree")]
    KbTree {
        /// The namespace path or item uid; top level when absent.
        #[serde(default)]
        path: Option<String>,
        /// Include terminal items and chunks.
        #[serde(default)]
        all: bool,
        /// Levels to descend; at most [`kb::MAX_TREE_DEPTH`], which is also what absent asks for.
        #[serde(default)]
        depth: Option<usize>,
    },
    /// An item's full content.
    #[serde(rename = "kb.cat")]
    KbCat {
        /// The item.
        uid: String,
    },
    /// Items whose content holds a literal pattern, with the matching lines.
    #[serde(rename = "kb.grep")]
    KbGrep {
        /// The literal pattern.
        pattern: String,
        /// The namespace subtree to search; everywhere when absent.
        #[serde(default)]
        scope: Option<String>,
        /// Fold case (Unicode).
        #[serde(default)]
        ignore_case: bool,
        /// Lines, names only, or a count.
        #[serde(default)]
        mode: kb::GrepMode,
    },
    /// Ranked search.
    #[serde(rename = "kb.search")]
    KbSearch {
        /// The query DSL.
        dsl: String,
        /// The scope when the DSL names none.
        #[serde(default)]
        default_scope: Option<String>,
        /// The route; a backend without an embedder serves only `fts`.
        route: kb::SearchRoute,
        /// At most this many hits (at most [`kb::MAX_SEARCH_LIMIT`]).
        limit: usize,
        /// ±N neighbour chunks per hit (at most [`kb::MAX_SEARCH_CONTEXT`]).
        #[serde(default)]
        context: Option<usize>,
    },
    /// The ready frontier.
    #[serde(rename = "task.ready")]
    TaskReady {
        /// Query DSL: every predicate narrows the frontier (`kind` is forced to `task`, and a `~`
        /// vector term is not applied).
        dsl: String,
        /// The scope when the DSL names none.
        #[serde(default)]
        default_scope: Option<String>,
        /// At most this many.
        #[serde(default)]
        limit: Option<usize>,
    },
    /// A task in full.
    #[serde(rename = "task.show")]
    TaskShow {
        /// A task uid or bare slug.
        uid: String,
    },
    /// A task's subtasks.
    #[serde(rename = "task.subtasks")]
    TaskSubtasks {
        /// A task uid or bare slug.
        uid: String,
        /// Include terminal subtasks.
        #[serde(default)]
        all: bool,
    },
    /// A task's whole transition history.
    #[serde(rename = "task.why")]
    TaskWhy {
        /// A task uid or bare slug.
        uid: String,
    },
    /// Create a task from a quick-add line.
    #[serde(rename = "task.add")]
    TaskAdd(tasks::AddAsk),
    /// Set a task's status, priority or due date.
    #[serde(rename = "task.set")]
    TaskSet {
        /// A task uid or bare slug.
        uid: String,
        /// `open`/`in_progress`/`needs_review`/`done`/`cancelled`.
        #[serde(default)]
        status: Option<String>,
        /// The priority.
        #[serde(default)]
        priority: Option<i64>,
        /// The due date.
        #[serde(default)]
        due: Option<String>,
    },
    /// Replace or append to a task's body.
    #[serde(rename = "task.edit")]
    TaskEdit {
        /// A task uid or bare slug.
        uid: String,
        /// The text.
        text: String,
        /// Append rather than replace.
        #[serde(default)]
        append: bool,
        /// For a replace: the body the edit was made against. Written only while the body is still
        /// exactly this, else refused as [`ErrorCode::Stale`]. Left off the wire when unset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected: Option<String>,
    },
    /// Add, set or remove a `facet=value` tag.
    #[serde(rename = "task.tag")]
    TaskTag {
        /// A task uid or bare slug.
        uid: String,
        /// `facet=value`.
        facet_value: String,
        /// Add, set or remove.
        mode: tasks::TagMode,
    },
    /// Make a task depend on another.
    #[serde(rename = "task.depend")]
    TaskDepend {
        /// The dependent task.
        uid: String,
        /// What it depends on.
        dep: String,
    },
    /// Remove a dependency.
    #[serde(rename = "task.undepend")]
    TaskUndepend {
        /// The dependent task.
        uid: String,
        /// What it depended on.
        dep: String,
    },
    /// Place a task under a namespace.
    #[serde(rename = "task.place")]
    TaskPlace {
        /// A task uid or bare slug.
        uid: String,
        /// The namespace.
        ns: String,
        /// As its primary home rather than a mirror.
        #[serde(default)]
        home: bool,
    },
    /// Move an existing task under another parent: a task or an execution plan's step.
    #[serde(rename = "task.move")]
    TaskMove {
        /// A task uid or bare slug.
        uid: String,
        /// The new parent, as a uid or bare slug.
        under: String,
        /// Why the task belongs in a plan step already at its open-task cap
        /// ([`jkb_core::plan::SPRINT_OPEN_CAP`]), recorded as an `over-cap=` tag. Left off the
        /// wire when unset, so a request that gives none still reads on an older `jkb serve`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        over_cap_reason: Option<String>,
    },
    /// Move many tasks under one parent in one transaction, all or nothing ([`tasks::move_many`]);
    /// with `dry_run`, the real moves, rolled back.
    #[serde(rename = "task.move_many")]
    TaskMoveMany {
        /// The tasks, as uids or bare slugs (1 to [`tasks::MAX_MOVE_MANY`]).
        uids: Vec<String>,
        /// The new parent, as a uid or bare slug.
        under: String,
        /// As for `task.move`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        over_cap_reason: Option<String>,
        /// Report what the moves would do, and write nothing.
        #[serde(default)]
        dry_run: bool,
    },
    /// The plan steps a task's text best matches ([`tasks::suggest_step`]): a deterministic lexical
    /// score, a read.
    #[serde(rename = "task.suggest_step")]
    TaskSuggestStep {
        /// The task's title (or quick-add line). Empty when `uid` is given.
        #[serde(default)]
        text: String,
        /// Its body.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        /// Score this existing task (its title and body) instead, leaving its own step out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uid: Option<String>,
        /// Only this repo's designs' steps.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        /// At most this many (default 3, at most 10).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// Remove a task's mirror placement.
    #[serde(rename = "task.unplace")]
    TaskUnplace {
        /// A task uid or bare slug.
        uid: String,
        /// The namespace.
        ns: String,
    },
    /// Bind a task to `managed:` storage.
    #[serde(rename = "task.bind")]
    TaskBind {
        /// A task uid or bare slug.
        uid: String,
        /// A file uri. Binding a task to a file was the retired `tasks` serializer's, so any value is
        /// refused, naming the retirement; kept on the wire for a client one build older.
        #[serde(default)]
        sync: Option<String>,
    },
    /// Claim a task for an owner.
    #[serde(rename = "task.claim")]
    TaskClaim {
        /// A task uid or bare slug.
        uid: String,
        /// The owner id.
        owner: String,
    },
    /// A session's agent declines a task the operator sent it ([`send::decline`]), saying why. Only
    /// the session it was sent to: the caller must speak for a session.
    #[serde(rename = "task.decline")]
    TaskDecline {
        /// A task uid or bare slug.
        uid: String,
        /// Why it is declined.
        reason: String,
    },
    /// Release an owner's claim.
    #[serde(rename = "task.release")]
    TaskRelease {
        /// A task uid or bare slug.
        uid: String,
        /// The owner id.
        owner: String,
    },
    /// Store a document whose text the client extracted, and chunk it.
    #[serde(rename = "ingest.text")]
    IngestText(ingest::IngestAsk),
    /// What the session verbs read about a task ([`sessions::facts`]).
    #[serde(rename = "task.facts")]
    TaskFacts {
        /// The task (a uid or bare slug).
        uid: String,
    },
    /// A repo's tasks by every branch they record ([`sessions::by_branch`]).
    #[serde(rename = "task.by_branch")]
    TaskByBranch {
        /// The repo key.
        repo: String,
    },
    /// `jkb task start`'s write: take the claim, record where the work is, note it
    /// ([`sessions::start`]).
    #[serde(rename = "task.start")]
    TaskStart(sessions::StartAsk),
    /// Record where a task's work lands: the operator's (or a coordinator's) pick of a staging
    /// branch, the note `jkb task start --onto` writes ([`land::set_target`]).
    #[serde(rename = "task.land_target")]
    TaskLandTarget {
        /// A task uid or bare slug.
        uid: String,
        /// The staging branch.
        onto: String,
    },
    /// `jkb task work`'s claim ([`sessions::take`]).
    #[serde(rename = "task.take")]
    TaskTake(sessions::TakeAsk),
    /// Record where a claim holder's work is ([`sessions::locate`]).
    #[serde(rename = "task.locate")]
    TaskLocate {
        /// The task.
        uid: String,
        /// The owner that must hold the claim.
        owner: String,
        /// Where.
        place: sessions::Place,
    },
    /// `jkb task abandon`'s write: release the judged claim and reopen ([`sessions::abandon`]).
    #[serde(rename = "task.abandon")]
    TaskAbandon {
        /// The task.
        uid: String,
        /// The claim the caller read before its git work, or `None` for none.
        #[serde(default)]
        observed: Option<String>,
    },
    /// The gate command stored for a repo — read-only ([`sessions::gate`]).
    #[serde(rename = "repo.gate")]
    RepoGate {
        /// The repo key.
        repo: String,
    },
    /// Whether a Claude Code session is live, ended or unknown to the registry.
    #[serde(rename = "session.state")]
    SessionState {
        /// The session id.
        session: String,
    },
    /// Ask the operator to run one command, as an attested session ([`exec`]).
    #[serde(rename = "exec.request")]
    ExecRequest(exec::ExecAsk),
    /// A run request and its output ([`exec::status`]).
    #[serde(rename = "exec.status")]
    ExecStatus {
        /// `exec-<n>`.
        id: String,
    },
    /// Run requests, a page at a time ([`exec::list`]).
    #[serde(rename = "exec.list")]
    ExecList {
        /// Only requests in this state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<String>,
        /// Only this session's requests.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// Continue from this: the `next` of the previous page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<i64>,
        /// Newest first: pages run down from the newest request, and `after` is the id to continue
        /// below.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        newest_first: bool,
    },
    /// What the references in a run request's argv name now: its spans (design, words now and in
    /// the versions it names, approval), designs and tasks ([`exec::describe`]).
    #[serde(rename = "exec.describe")]
    ExecDescribe {
        /// `exec-<n>`.
        id: String,
    },
    /// A run request's messages after seq `after` — how its requester follows it. The topic is
    /// reserved: no `mq.*` op reads it ([`exec::follow`]).
    #[serde(rename = "exec.follow")]
    ExecFollow {
        /// `exec-<n>`.
        id: String,
        /// Continue after this seq: the last one already read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<i64>,
        /// At most this many (at most 256).
        max: usize,
    },
    /// Hand the attest hook every run-request result due for one agent of a session
    /// ([`jkb_core::exec_delivery::take_for_hook`]), so a session hears its result on its next tool
    /// call, prompt or start: each is held for the hook under a lease, and its message returned. The
    /// hook acknowledges what it printed with `exec.inbox.ack`; what it never acknowledges is handed
    /// over again when the lease lapses. The dev container's credential's, and the operator's, alone.
    #[serde(rename = "exec.inbox.take")]
    ExecInboxTake {
        /// The Claude Code session.
        session: String,
        /// The subagent the hook event came from; absent for the main agent, which is handed its own
        /// results and those of subagents that have stopped (or ended their request long enough ago).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        /// Also list the session's requests still pending or running — what a session reminded after
        /// a compaction or a resume is told.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        open: bool,
        /// The hook event is the `PostToolUse` of the subagent's run-ending call (its
        /// `SubagentHandback`): with `agent_id`, the subagent's end, as `attest.release` records it at
        /// its `SubagentStop`, and never its activity, so the call that ends a run cannot revive it.
        /// Nothing is handed over: the agent's due results fall to the session. Without `agent_id`, a
        /// plain take. Absent (an older hook) is false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ends_run: bool,
    },
    /// The attest hook printed what `exec.inbox.take` handed it: those results are delivered
    /// ([`jkb_core::exec_delivery::ack_hook`]).
    #[serde(rename = "exec.inbox.ack")]
    ExecInboxAck {
        /// The Claude Code session.
        session: String,
        /// The requests whose messages were printed (`exec-<n>`), as `exec.inbox.take` named them.
        ids: Vec<String>,
    },
    /// The run requests whose results are due for the sockets of one dev container's forwarder
    /// (`jkb exec forward`): ids only — no token, no text ([`jkb_core::exec_delivery::due`]). Settles
    /// expiries first. The dev container's credential's, and the operator's, alone.
    #[serde(rename = "exec.inbox.due")]
    ExecInboxDue {
        /// The forwarder's container boot, `host#boot` ([`exec::check_boot`]).
        instance: String,
        /// At most this many (at most [`jkb_core::exec_delivery::MAX_DUE`]).
        max: usize,
    },
    /// Claim one due result for a socket post, under a lease: its message and the session's inbox
    /// targets in the forwarder's boot ([`jkb_core::exec_delivery::claim_for_socket`]) — the one op
    /// that returns an inbox token — or `not_found` when it is not due, or another deliverer holds it.
    /// The dev container's credential's, and the operator's, alone.
    #[serde(rename = "exec.inbox.claim")]
    ExecInboxClaim {
        /// `exec-<n>`.
        id: String,
        /// The forwarder's container boot, `host#boot`.
        instance: String,
        /// How long the claim holds (at most [`jkb_core::exec_delivery::MAX_SOCKET_LEASE_MS`]).
        lease_ms: i64,
    },
    /// How a claimed result's socket post went ([`jkb_core::exec_delivery::report`]): delivered, or
    /// failed with why. The dev container's credential's, and the operator's, alone.
    #[serde(rename = "exec.inbox.report")]
    ExecInboxReport {
        /// `exec-<n>`.
        id: String,
        /// Whether a target took the post.
        ok: bool,
        /// Why every target failed, when none did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Start running a pending request — the operator's runner (`jkb_core::exec::begin`).
    ///
    /// `recomputed_pin` is **not an echo of the request's pin**: the runner computes it itself, on
    /// the host, at the moment of Run, with `jkb-cli`'s `gitrepo::tree_pin` over the request's
    /// directory. `begin` refuses the request (`tree_changed`) when it differs from the stored one —
    /// which is the only thing standing between what was reviewed and what runs, so sending back
    /// the pin `exec.status` reported would wave every change through.
    #[serde(rename = "exec.begin")]
    ExecBegin {
        /// `exec-<n>`.
        id: String,
        /// The pin the runner computed at Run; absent for a directory outside any repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recomputed_pin: Option<exec::Pin>,
        /// The verified base commit the runner re-pins the request onto: its directory is now
        /// exactly a clean checkout of it, and `recomputed_pin` is that checkout's pin, as the
        /// operator's review showed it (`jkb_core::exec::begin`'s re-pin). Absent: any difference
        /// from the stored pin refuses the request, as ever.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repin_base: Option<String>,
        /// Who runs it.
        runner: String,
    },
    /// Decline a pending request with a note for the session.
    #[serde(rename = "exec.decline")]
    ExecDecline {
        /// `exec-<n>`.
        id: String,
        /// What to ask for instead.
        note: String,
    },
    /// Withdraw a pending request the caller's own session made and no longer needs: it expires
    /// (`withdrawn`), and its session is told as of any expiry ([`exec::withdraw`]). An attested
    /// session's alone; the operator declines instead.
    #[serde(rename = "exec.withdraw")]
    ExecWithdraw {
        /// `exec-<n>`.
        id: String,
    },
    /// File a chain of run requests, as an attested session ([`exec::chain`]): one card, one Run,
    /// its steps run in order and a failure stops it.
    #[serde(rename = "exec.chain.request")]
    ExecChainRequest(exec::chain::ChainAskWire),
    /// A chain, its steps and its result message.
    #[serde(rename = "exec.chain.status")]
    ExecChainStatus {
        /// `exec-chain-<n>`.
        id: String,
    },
    /// Chains, a page at a time.
    #[serde(rename = "exec.chain.list")]
    ExecChainList {
        /// Only chains in this state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<String>,
        /// Only this session's chains.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// Continue from this: the `next` of the previous page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<i64>,
        /// Newest first.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        newest_first: bool,
    },
    /// Approve a whole chain — the operator's, from Code Factory's Run alone (its renderer's op
    /// channel refuses it): every step still pending, each `base` step pinned to a clean checkout of
    /// `base_sha`, the verified base the review showed.
    #[serde(rename = "exec.chain.approve")]
    ExecChainApprove {
        /// `exec-chain-<n>`.
        id: String,
        /// The verified base commit; required exactly when a step is `base`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_sha: Option<String>,
        /// Each `base` step's pin.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        base_pins: Vec<exec::chain::BasePinWire>,
    },
    /// Decline a whole pending chain with a note for the session.
    #[serde(rename = "exec.chain.decline")]
    ExecChainDecline {
        /// `exec-chain-<n>`.
        id: String,
        /// What to ask for instead.
        note: String,
    },
    /// Withdraw a pending chain the caller's own session filed.
    #[serde(rename = "exec.chain.withdraw")]
    ExecChainWithdraw {
        /// `exec-chain-<n>`.
        id: String,
    },
    /// Stop an approved chain: the running step finishes, and the rest never run.
    #[serde(rename = "exec.chain.stop")]
    ExecChainStop {
        /// `exec-chain-<n>`.
        id: String,
    },
    /// Refuse a pending request: it cannot run as approved.
    #[serde(rename = "exec.refuse")]
    ExecRefuse {
        /// `exec-<n>`.
        id: String,
        /// `tree_changed`, `audit_refused` or `dir_gone`.
        reason: String,
    },
    /// Record that a running request ended — its runner's.
    #[serde(rename = "exec.finish")]
    ExecFinish {
        /// `exec-<n>`.
        id: String,
        /// Who ran it.
        runner: String,
        /// `exited`, `signalled`, `timed_out` or `interrupted`.
        outcome: String,
        /// The exit status, or the signal number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_status: Option<i64>,
        /// The last bytes of output (at most 256 KiB), base64.
        #[serde(default)]
        tail_b64: String,
        /// Every byte the run produced.
        total_bytes: i64,
        /// Where the full output is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        log_path: Option<String>,
        /// A landing's result, as its land runner judged it: required on a landing, refused on a run
        /// request ([`land::check_result`]). The daemon records a landing from this, never from the
        /// output's last line, which the candidate's code writes into.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        land_result: Option<jkb_core::exec::land::LandResult>,
    },
    /// Publish one chunk of a running request's output on its topic — its runner's.
    #[serde(rename = "exec.output")]
    ExecOutput {
        /// `exec-<n>`.
        id: String,
        /// Who runs it.
        runner: String,
        /// The bytes (at most 47 KiB), base64.
        chunk_b64: String,
    },
    /// Land one reviewed branch on one staging branch, as jkb's own operation ([`land::admit`]):
    /// admitted by the tasks' strategy, the review gate and a staging-only target, then run by the dev
    /// container's land runner. Answered with the queued landing, a run-request row of kind `land`.
    #[serde(rename = "staging.land")]
    StagingLand(land::LandAsk),
    /// A staging branch's CI state ([`jkb_core::staging::ci_state`]): its landings, how far CI
    /// has verified them, and whether it is red.
    #[serde(rename = "staging.ci.state")]
    StagingCiState {
        /// The repo key.
        repo: String,
        /// The staging branch.
        branch: String,
    },
    /// Ask the host's CI poller ([`ci_poll::CiPoll`]) to look at a staging branch now, and answer
    /// with its CI state afterwards. It only asks the host to look sooner: the forge's token stays
    /// on the host.
    #[serde(rename = "staging.ci.poll")]
    StagingCiPoll {
        /// The repo key.
        repo: String,
        /// The staging branch.
        branch: String,
    },
    /// Open, reopen or join the host poller's watch on one commit ([`ci_poll::CiPoll::watch`]),
    /// after clearing the commit's settle, and answer a CI watch credential
    /// ([`rbac::WatchCredential`]) with the open's time and the episode's end
    /// ([`Response::CiWatching`]). Admitted to the roles `staging.ci.poll` is. **Any** `ci.watch` may
    /// open a new episode once the last expired, within the per-day limit; `staging.ci.poll` never
    /// does. A backend with no poller refuses it.
    #[serde(rename = "ci.watch")]
    CiWatch {
        /// The repo key.
        repo: String,
        /// The commit, 40 hex digits.
        commit: String,
        /// The branch it was pushed to, when named.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    /// One commit's CI, as the ledger says it and the poller's watch knows it
    /// ([`ci_poll::CommitCi`]). A pure read: it opens no watch, extends none, and makes no forge
    /// call. The one op a CI watch credential runs, for its own commit.
    #[serde(rename = "ci.state")]
    CiState {
        /// The repo key.
        repo: String,
        /// The commit, 40 hex digits.
        commit: String,
    },
    /// The landings pending for a land runner, after settling expiries
    /// ([`jkb_core::exec::land::due`], which also records the poll as the runner's check-in, so
    /// `staging.land` can refuse while no runner is alive); with `starting`, first ending as interrupted every landing a
    /// runner of the same container host left running ([`jkb_core::exec::land::recover`]). The dev
    /// container's credential's alone — the operator's too is refused ([`land::check_runner`]).
    #[serde(rename = "exec.land.due")]
    ExecLandDue {
        /// The runner's container boot, `host#boot` ([`exec::check_boot`]).
        instance: String,
        /// At most this many.
        max: usize,
        /// The runner is starting: end what an earlier runner of this host left running.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        starting: bool,
    },
    /// Claim a pending landing for the land runner of a container boot: it runs under
    /// `land@<host#boot>` from here ([`jkb_core::exec::land::claim`]). The dev container's
    /// credential's alone.
    #[serde(rename = "exec.land.claim")]
    ExecLandClaim {
        /// `exec-<n>`.
        id: String,
        /// The runner's container boot, `host#boot`.
        instance: String,
    },
    /// Protect a branch of a repository from every landing, or stop protecting it, and answer the
    /// protected set ([`jkb_core::protected`]); with no branch, only answer it. The operator's.
    #[serde(rename = "repo.protect")]
    RepoProtect {
        /// The repo key.
        repo: String,
        /// The branch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// Stop protecting it instead.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unprotect: bool,
    },
    /// Switch `staging.land`'s advisory personal-identifier scan on or off for a repository, and
    /// answer the setting ([`jkb_core::land_scrub`]); with neither, only answer it. The operator's: it
    /// decides which landings the host's scanner may refuse.
    #[serde(rename = "repo.scrub")]
    RepoScrub {
        /// The repo key.
        repo: String,
        /// On or off; absent, only answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<bool>,
    },
    /// Store a repository's land profile, or clear it, and answer what the repository stores
    /// ([`jkb_core::land_profile`]); with neither, only answer it. The operator's: a profile decides
    /// what a landing's jails get, so no container may write one.
    #[serde(rename = "repo.land_profile")]
    RepoLandProfile {
        /// The repo key.
        repo: String,
        /// The profile to store, validated by `LandProfile::parse`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        set: Option<serde_json::Value>,
        /// Clear the stored profile instead (an absent profile is `jkb`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear: bool,
    },
    /// Pin a repository's forge identity, or clear it ([`jkb_core::repo_forge::set`]): which forge
    /// repository, and the forge's numeric id for it, the host's CI poller chooses URLs and tokens
    /// by. The operator's alone; `jkb repo forge --set` looks the id up from the host first.
    #[serde(rename = "repo.forge")]
    RepoForge {
        /// The repo key.
        repo: String,
        /// The pin, or `None` to clear it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        set: Option<ci_poll::ForgePinAsk>,
    },
    /// A repository's forge pin, and what the host checkout's `origin` proposes (never used).
    #[serde(rename = "repo.forge.show")]
    RepoForgeShow {
        /// The repo key.
        repo: String,
    },
    /// Record one check run ([`check::record`]): a command run on an exact tree, or a CI job. The
    /// recorder and its role are the caller's, never the body's.
    #[serde(rename = "check.record")]
    CheckRecord(jkb_types::check::CheckRunReport),
    /// Begin a local check run ([`check::begin`]): authorized as `check.record` would be, its row
    /// allocated `running` with the run's identity frozen, and answered with the single-use finish
    /// key ([`Response::CheckBegun`]) that can only fill that row, within a day. A run outlives the
    /// harness ticket it began under, a `jkb serve` restart, and the agent that began it.
    #[serde(rename = "check.begin")]
    CheckBegin(jkb_types::check::CheckRunHead),
    /// Finish the run a record credential began ([`check::finish`]), presented as the bearer: the
    /// only op that credential authorizes, and the only caller that may run it. Answered with
    /// [`Response::CheckRecorded`].
    #[serde(rename = "check.finish")]
    CheckFinish(jkb_types::check::CheckRunTail),
    /// The recorded runs of a repo on a commit, a tree, or either, newest first
    /// ([`jkb_core::check_run::show`]).
    #[serde(rename = "check.show")]
    CheckShow {
        /// The repo key.
        repo: String,
        /// The commit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        /// The tree.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tree: Option<String>,
    },
    /// Whether a recorded run of `command` in `cwd` on `tree`, measured against `base`, may be reused
    /// instead of running the check again ([`jkb_core::check_run::reusable`]).
    #[serde(rename = "check.reuse")]
    CheckReuse {
        /// The repo key.
        repo: String,
        /// The tree.
        tree: String,
        /// The command, exactly as recorded.
        command: String,
        /// The run directory relative to the checkout root (`""` is the root).
        #[serde(default)]
        cwd: String,
        /// The merge-base with `--base`, when one was given.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
    },
    /// Waive a failing CI job's run, or take the waiver back ([`jkb_core::check_run::waive`]). The
    /// operator's.
    #[serde(rename = "check.waive")]
    CheckWaive {
        /// The run.
        id: i64,
        /// Take the waiver back instead.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear: bool,
    },
    /// Record a worktree disposal for the reap service ([`removals::add`]).
    #[serde(rename = "removal.add")]
    RemovalAdd {
        /// The record.
        removal: removals::Removal,
    },
    /// The worktree-removal records, a page at a time ([`removals::list`]).
    #[serde(rename = "removal.list")]
    RemovalList {
        /// Continue after this: the `next` of the previous page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<i64>,
    },
    /// A pending record's tree was archived ([`removals::archived`]).
    #[serde(rename = "removal.archived")]
    RemovalArchived {
        /// The record.
        id: i64,
        /// Where the tree went.
        archive: String,
        /// When (Unix seconds).
        at: i64,
    },
    /// Cancel pending records unless a sweep is in flight ([`removals::cancel`]).
    #[serde(rename = "removal.cancel")]
    RemovalCancel {
        /// The records.
        ids: Vec<i64>,
    },
    /// Cancel pending records of task `uid`'s checkout unless a sweep is in flight
    /// ([`removals::cancel_task`]): `removal.cancel` held to one task, so a caller held to one task
    /// may send it. A new op rather than a field on `removal.cancel`, because an op never changes
    /// shape.
    #[serde(rename = "removal.cancel_task")]
    RemovalCancelTask {
        /// The task whose checkout is being handed back. A caller held to one task is held to it:
        /// the scope check admits only its own task, and a record naming any other is skipped.
        uid: String,
        /// The records.
        ids: Vec<i64>,
    },
    /// Forget a record ([`removals::drop_record`]).
    #[serde(rename = "removal.drop")]
    RemovalDrop {
        /// The record.
        id: i64,
    },
    /// Who holds a lease ([`removals::lease_get`]).
    #[serde(rename = "lease.get")]
    LeaseGet {
        /// The lease.
        name: String,
    },
    /// Take a lease, compare-and-set ([`removals::lease_take`]).
    #[serde(rename = "lease.take")]
    LeaseTake {
        /// The lease.
        name: String,
        /// `<owner id> <nonce>`.
        holder: String,
        /// The holder the caller judged gone, replaced only while it still holds the lease.
        #[serde(default)]
        displace: Option<String>,
    },
    /// Release a lease the caller holds ([`removals::lease_release`]).
    #[serde(rename = "lease.release")]
    LeaseRelease {
        /// The lease.
        name: String,
        /// The holder, exactly as taken.
        holder: String,
    },
    /// Drop a lease whoever holds it — host only ([`removals::lease_break`]).
    #[serde(rename = "lease.break")]
    LeaseBreak {
        /// The lease.
        name: String,
    },
    /// `jkb task land`'s record ([`sessions::land`]).
    #[serde(rename = "task.land")]
    TaskLand {
        /// The task.
        uid: String,
        /// Where it landed.
        landed: sessions::Landed,
    },
    /// Whether `task.land` with exactly this payload would be admitted — asked by `jkb task land`
    /// before it grafts or runs the gate, and answered by the same [`rbac::authorize`] as the record
    /// itself, so there is one rule rather than a copy of it. Records nothing.
    ///
    /// It exists because the Land permission used to be asked only by `task.land`, at the very end:
    /// a caller who may not land got its branch grafted onto the target and its gate run, and was
    /// refused only the record — landed in git, not in jkb.
    #[serde(rename = "task.land_check")]
    TaskLandCheck {
        /// The task.
        uid: String,
        /// Where it would land — carried so a merge queue re-landing the same branch is admitted
        /// here exactly as `task.land` admits it.
        landed: sessions::Landed,
    },
    /// A landing the merge queue performed, for one task ([`sessions::landed`]).
    #[serde(rename = "task.landed")]
    TaskLanded {
        /// The task.
        uid: String,
        /// Where it landed.
        landed: sessions::Landed,
    },
    /// The findings of a task's recorded reviews ([`sessions::review_findings`]).
    #[serde(rename = "task.review_findings")]
    TaskReviewFindings {
        /// The review namespaces.
        namespaces: Vec<String>,
    },
    /// File a review's findings as tasks ([`review::file`]).
    #[serde(rename = "task.review_file")]
    TaskReviewFile(review::FileAsk),
    /// Record a review against a branch ([`review::record`]).
    #[serde(rename = "task.review_record")]
    TaskReviewRecord(review::RecordAsk),
    /// Record that a landing waived the review gate (`jkb task land --no-review`) — in the task's
    /// review record, never a tag ([`jkb_core::reviews::waive`]).
    #[serde(rename = "task.review_waive")]
    TaskReviewWaive {
        /// The task.
        uid: String,
        /// The head the waived landing grafted: a whole object id, 40 or 64 lowercase hex digits
        /// (`review::whole_landed_head`), since the gate compares it with the head as a string.
        sha: String,
    },
    /// Record that a landing ran its gate on the host rather than in the dev container
    /// (`jkb task land --gate-on-host`; [`jkb_core::reviews::gate_on_host`]). Operator only.
    #[serde(rename = "task.ran_on_host")]
    TaskRanOnHost {
        /// The task.
        uid: String,
        /// The head whose gate ran on the host: a whole object id, as for `task.review_waive`.
        sha: String,
    },
    /// Mint a role grant ([`rbac::grant`]); its token is answered once, and only its hash kept.
    #[serde(rename = "role.grant")]
    RoleGrant {
        /// The role.
        role: String,
        /// The task it is scoped to.
        #[serde(default)]
        task: Option<String>,
        /// Who it is handed to.
        agent: String,
    },
    /// Revoke a grant and everything it minted ([`rbac::revoke`]).
    #[serde(rename = "role.revoke")]
    RoleRevoke {
        /// The grant.
        id: i64,
    },
    /// The grants and the agent-type map ([`rbac::list`]).
    #[serde(rename = "role.list")]
    RoleList {
        /// Only those scoped to this task.
        #[serde(default)]
        task: Option<String>,
        /// Revoked ones too.
        #[serde(default)]
        all: bool,
    },
    /// Who the caller is ([`rbac::whoami`]).
    #[serde(rename = "role.whoami")]
    RoleWhoami {},
    /// Bind an attested subagent to the task it works on — first bind wins, and it cannot hop
    /// ([`rbac::authorize`] does the binding; the op itself does nothing more).
    #[serde(rename = "role.bind")]
    RoleBind {
        /// The task.
        uid: String,
        /// The board channel of the task's topic an advocate or judge posts in — first bind wins, as
        /// for the task ([`jkb_core::message_board::bind`]). Left out of the request when absent, so
        /// a plain bind is what a daemon older than the field accepts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
        /// The option an advocate argues: its identity on the board, first bind wins.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option: Option<String>,
    },
    /// Post to the message board as the caller ([`jkb_core::message_board::post`]). **No author and
    /// no round field**: both are the callee's, from the principal and the channel, and
    /// `deny_unknown_fields` refuses a request carrying either.
    #[serde(rename = "board.post")]
    BoardPost {
        /// The topic: a task reference.
        topic: String,
        /// The channel; none is the caller's bound channel, else `main`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
        /// The text.
        body: String,
        /// A case's or rebuttal's option, or a judgement's recommendation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option: Option<String>,
        /// A rebuttal's stance: `rebuttal`, `answer` or `concession`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stance: Option<String>,
        /// A question's addressee; none asks every option.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
        /// A judgement's citations: every case and rebuttal of the channel.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<i64>,
        /// The options a channel's creating post declares (the coordinator's or operator's).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        options: Option<Vec<String>>,
        /// The round cap a channel's creating post declares.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_rounds: Option<i64>,
        /// The kind: only the operator chooses; anyone else's must be its role's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
    },
    /// A topic's posts, one channel's or every channel's ([`jkb_core::message_board::read`]).
    #[serde(rename = "board.read")]
    BoardRead {
        /// The topic: a task reference.
        topic: String,
        /// One channel; none reads them all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
        /// Only this kind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// Only this round: `current` or a number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<String>,
        /// Only posts after this id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<i64>,
    },
    /// Every topic, or one task's, with its channels and counts
    /// ([`jkb_core::message_board::topics`]).
    #[serde(rename = "board.topics")]
    BoardTopics {
        /// Only this task's topic.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
    },
    /// Whether a wait's condition holds on one channel, for the caller
    /// ([`jkb_core::message_board::check`]) — what `jkb board wait` asks after every wake-up.
    #[serde(rename = "board.check")]
    BoardCheck {
        /// The topic: a task reference.
        topic: String,
        /// The channel.
        channel: String,
        /// `responses`, `judge` or `closed`; none is the caller's role's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<String>,
        /// Met by this many posts after `after` instead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<usize>,
        /// Posts after this id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<i64>,
    },
    /// Map a Claude Code agent type to a role, or clear it (operator; [`rbac::map`]).
    #[serde(rename = "role.map")]
    RoleMap {
        /// The agent definition's `name`.
        agent_type: String,
        /// The role; none clears the mapping.
        #[serde(default)]
        role: Option<String>,
    },
    /// Replace the dev container's credential (operator; [`jkb_core::roles::rotate_container`]).
    #[serde(rename = "role.rotate_container")]
    RoleRotateContainer {
        /// The credential written now: kept, and answered back, when it still names the live
        /// container grant — so a re-run of setup does not revoke every worker minted from it.
        #[serde(default)]
        keep: Option<String>,
    },
    /// A task's workflow: phase, strategy, who acts next ([`rbac::show`]).
    #[serde(rename = "workflow.show")]
    WorkflowShow {
        /// The task.
        uid: String,
    },
    /// Fire a workflow event ([`rbac::fire`]).
    #[serde(rename = "workflow.fire")]
    WorkflowFire {
        /// The task.
        uid: String,
        /// The event.
        event: String,
        /// Why — required by the events that decide who sees the work next.
        #[serde(default)]
        reason: Option<String>,
        /// The phase an `override` names.
        #[serde(default)]
        to: Option<String>,
        /// The phase the caller read the task in: when given, nothing fires unless the task is
        /// still there ([`rbac::fire`]). Left out of the request when absent, so a daemon that
        /// predates the field understands an asker that does not send it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// The operator decisions a `submit_design` declares its design touches
        /// ([`jkb_core::workflow::decisions`]): kinds, or `["none"]`. Only `submit_design` takes
        /// it; leaving it out declares nothing, which counts as touching them. Left out of the
        /// request when absent, like `from`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decisions: Option<Vec<String>>,
        /// The digest of the governing design the caller read (`workflow.show`'s `design.digest`):
        /// an `approve_design` or `reject_design` naming one is refused, as stale, once the design
        /// has changed ([`rbac::fire`]). Left out of the request when absent, like `from`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        design_digest: Option<String>,
    },
    /// Take the one reconciliation that applies ([`rbac::observe`]).
    #[serde(rename = "workflow.observe")]
    WorkflowObserve {
        /// The task.
        uid: String,
    },
    /// Add operator decisions to a task's design after it was submitted ([`rbac::declare`]):
    /// add-only, so it can only narrow who approves it.
    #[serde(rename = "workflow.declare")]
    WorkflowDeclare {
        /// The task.
        uid: String,
        /// The kinds to add ([`jkb_core::workflow::decisions::DECLARABLE`]).
        decisions: Vec<String>,
    },
    /// The designs approved without the operator, newest first ([`rbac::approvals`]).
    #[serde(rename = "workflow.approvals")]
    WorkflowApprovals {
        /// Only those this Claude Code session approved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// Only those on this task.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        /// Only rows after this one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_row: Option<i64>,
        /// At most this many (default 50, at most 500).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// Every design waiting on the operator, in any session or none, newest submission first
    /// ([`rbac::waiting`]).
    #[serde(rename = "workflow.waiting")]
    WorkflowWaiting {},
    /// Revisit a design approved without the operator (operator; [`rbac::revisit`]): back to
    /// `design_review` before anything is built, else a change task filed against it.
    #[serde(rename = "workflow.revisit")]
    WorkflowRevisit {
        /// The task.
        uid: String,
        /// The `approve_design` row read: refused when a newer approval exists.
        approval: i64,
        /// The operator's note.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Pin a task to a strategy (operator; [`jkb_core::workflow::store::set_strategy`]).
    #[serde(rename = "workflow.set")]
    WorkflowSet {
        /// The task.
        uid: String,
        /// A preset or definition name.
        strategy: String,
    },
    /// Define or redefine a strategy (operator; [`rbac::define`]).
    #[serde(rename = "workflow.define")]
    WorkflowDefine {
        /// Its name.
        name: String,
        /// One sentence on why to choose it: required, and refused when empty
        /// ([`jkb_core::workflow::validate_describe`]).
        describe: String,
        /// Its spec, as JSON.
        spec: Value,
    },
    /// The presets and definitions ([`rbac::strategies`]).
    #[serde(rename = "workflow.strategies")]
    WorkflowStrategies {},
    /// A strategy's workflow machine and the task lifecycle machine, as data
    /// ([`workflows::graph`]): a task's own strategy, a named one, or the default.
    #[serde(rename = "workflow.graph")]
    WorkflowGraph {
        /// The task whose strategy to draw.
        #[serde(default)]
        uid: Option<String>,
        /// The strategy to draw.
        #[serde(default)]
        strategy: Option<String>,
    },
    /// Every role under a named strategy or the default: its op classes, grants, acts, phases,
    /// toggles and mapped agent types ([`workflows::roles`]).
    #[serde(rename = "workflow.roles")]
    WorkflowRoles {
        /// The strategy to read the roles under.
        #[serde(default)]
        strategy: Option<String>,
    },
    /// Every agent template, each as the one in effect ([`workflows::list`]).
    #[serde(rename = "workflow.agents")]
    WorkflowAgents {},
    /// One agent template, optionally filled in ([`workflows::show`]).
    #[serde(rename = "workflow.agent")]
    WorkflowAgent {
        /// Its name.
        name: String,
        /// The packaged template, whatever overrides it.
        #[serde(default)]
        packaged: bool,
        /// This version of the operator copy.
        #[serde(default)]
        version: Option<i64>,
        /// Fill its placeholders with these values: every one, and nothing else.
        #[serde(default)]
        vars: Option<std::collections::BTreeMap<String, String>>,
    },
    /// Copy a template into an operator copy (operator; [`workflows::copy`]).
    #[serde(rename = "workflow.agent_copy")]
    WorkflowAgentCopy {
        /// The template to copy.
        from: String,
        /// Copy the packaged text even when a copy overrides it.
        #[serde(default)]
        packaged: bool,
        /// The copy's name; by default `from`, which then overrides the packaged template.
        #[serde(default, rename = "as")]
        as_name: Option<String>,
        /// An edit applied to the copied text in the same write, validated with it: a refused edit
        /// leaves no copy.
        #[serde(default)]
        edit: Option<workflows::AgentEdit>,
    },
    /// Edit an operator copy (operator; [`workflows::set`]).
    #[serde(rename = "workflow.agent_set")]
    WorkflowAgentSet {
        /// The copy.
        name: String,
        /// What changes.
        edit: workflows::AgentEdit,
    },
    /// The designs, or one repo's ([`designs::list`]).
    #[serde(rename = "design.list")]
    DesignList {
        /// Only this repo's (`designs/<repo>`).
        #[serde(default)]
        repo: Option<String>,
        /// Each design's characters per span state too (reads every document). Never sent when
        /// false, so a client newer than the daemon still lists against one that predates it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        review: bool,
        /// The retired designs instead of the live ones. Never sent when false, like `review`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        retired: bool,
    },
    /// Retire a design and every design nested under it (operator; [`designs::retire`]).
    #[serde(rename = "design.retire")]
    DesignRetire {
        /// The design.
        uid: String,
    },
    /// Restore a retired design and every design nested under it (operator;
    /// [`designs::restore`]).
    #[serde(rename = "design.restore")]
    DesignRestore {
        /// The design.
        uid: String,
    },
    /// Create a design under `designs/<repo>` ([`designs::create`]).
    #[serde(rename = "design.create")]
    DesignCreate {
        /// The repo it designs.
        repo: String,
        /// Its title.
        title: String,
        /// Its first text.
        #[serde(default)]
        body: String,
        /// The design of the same repo it is nested under, in the same transaction: a refused
        /// nesting creates nothing, since a design cannot be removed once made. Never sent when
        /// absent, so a client still creates a top-level design against a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        under: Option<String>,
        /// The task this write is for (`--task`): a caller other than the operator writes a design's
        /// text only for a task, as its phase and strategy allow. An attested caller bound to a task
        /// that sends none writes for its binding. Never sent when absent, so a client still writes
        /// against a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// Nest a design under another design of its repo ([`designs::nest`]).
    #[serde(rename = "design.move")]
    DesignMove {
        /// The design to nest.
        uid: String,
        /// The design it goes under.
        under: String,
        /// The task this write is for (`--task`): a caller other than the operator writes a design's
        /// text only for a task, as its phase and strategy allow. An attested caller bound to a task
        /// that sends none writes for its binding. Never sent when absent, so a client still writes
        /// against a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// Split a design's sections into child designs, carrying their approvals
    /// ([`designs::split`]).
    #[serde(rename = "design.split")]
    DesignSplit {
        /// The design.
        uid: String,
        /// The version token the caller read.
        base: String,
        /// The heading level to split at (2: `##`).
        #[serde(default = "designs::default_split_level")]
        level: usize,
        /// The task this write is for (`--task`): a caller other than the operator writes a design's
        /// text only for a task, as its phase and strategy allow. An attested caller bound to a task
        /// that sends none writes for its binding. Never sent when absent, so a client still writes
        /// against a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// A design's text, spans and version token ([`designs::cat`]).
    #[serde(rename = "design.cat")]
    DesignCat {
        /// The design.
        uid: String,
    },
    /// A design rendered for its doc target, or every design with one ([`designs::export`]).
    #[serde(rename = "design.export")]
    DesignExport {
        /// The design; omitted for every design that has a doc target.
        #[serde(default)]
        uid: Option<String>,
        /// With no `uid`: only this repo's (`designs/<repo>`).
        #[serde(default)]
        repo: Option<String>,
    },
    /// Record where a design's export is written ([`designs::set_target`]).
    #[serde(rename = "design.target")]
    DesignTarget {
        /// The design.
        uid: String,
        /// Relative to the repository root, under `docs/`.
        path: String,
    },
    /// Flag a design history, or clear the flag ([`designs::set_history`]): a history design is
    /// left out of its parent's export, together with everything under it.
    #[serde(rename = "design.history")]
    DesignHistory {
        /// The design.
        uid: String,
        /// `true` to flag it, `false` to clear the flag.
        history: bool,
    },
    /// Grant a task a record edit of one design ([`designs::grant_record`]): the task's held
    /// designer may then write that design and replace its approved words, as pending changes the
    /// span's reviewer settles. Shared, so a principal held to a task never grants one.
    #[serde(rename = "design.grant_record")]
    DesignGrantRecord {
        /// The design.
        design: String,
        /// The task.
        task: String,
    },
    /// Record files a design was made from ([`designs::add_sources`]).
    #[serde(rename = "design.sources")]
    DesignSources {
        /// The design.
        uid: String,
        /// Each path, with the blake3 of its content now.
        sources: Vec<designs::Source>,
    },
    /// What a peer lacks, as one Yjs update ([`designs::state`]).
    #[serde(rename = "design.state")]
    DesignState {
        /// The design.
        uid: String,
        /// The peer's state vector, base64; omitted for the whole document.
        #[serde(default)]
        since: Option<String>,
    },
    /// A design's spans and their derived states ([`designs::spans`]).
    #[serde(rename = "design.spans")]
    DesignSpans {
        /// The design.
        uid: String,
    },
    /// A design's comment threads, in text order ([`designs::threads`]).
    #[serde(rename = "design.threads")]
    DesignThreads {
        /// The design.
        uid: String,
    },
    /// Start a comment thread on selected words — the operator's ([`designs::thread_start`]).
    #[serde(rename = "design.thread_start")]
    DesignThreadStart {
        /// The design.
        uid: String,
        /// The version token the words were selected in.
        base: String,
        /// The words, by quote …
        #[serde(default)]
        find: Option<String>,
        /// … and which match.
        #[serde(default)]
        occurrence: Option<usize>,
        /// Or by UTF-16 start, as an editor's selection is.
        #[serde(default)]
        start: Option<u32>,
        /// And end.
        #[serde(default)]
        end: Option<u32>,
        /// The first comment.
        text: String,
    },
    /// Reply in a thread ([`designs::thread_reply`]).
    #[serde(rename = "design.thread_reply")]
    DesignThreadReply {
        /// The thread.
        thread: String,
        /// The reply.
        text: String,
    },
    /// Resolve a thread — the operator's ([`designs::thread_resolve`]).
    #[serde(rename = "design.thread_resolve")]
    DesignThreadResolve {
        /// The thread.
        thread: String,
    },
    /// Approve exactly the selected words — the operator's ([`designs::approve_selection`]).
    #[serde(rename = "design.approve_selection")]
    DesignApproveSelection {
        /// The design.
        uid: String,
        /// The version token the words were selected in.
        base: String,
        /// The words, by quote …
        #[serde(default)]
        find: Option<String>,
        /// … and which match.
        #[serde(default)]
        occurrence: Option<usize>,
        /// Or by UTF-16 start.
        #[serde(default)]
        start: Option<u32>,
        /// And end.
        #[serde(default)]
        end: Option<u32>,
    },
    /// Merge an editor's Yjs v1 update ([`designs::apply`]).
    #[serde(rename = "design.apply")]
    DesignApply {
        /// The design.
        uid: String,
        /// The update, base64.
        update: String,
        /// The task this write is for (`--task`): a caller other than the operator writes a design's
        /// text only for a task, as its phase and strategy allow. An attested caller bound to a task
        /// that sends none writes for its binding. Never sent when absent, so a client still writes
        /// against a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// Edit by quote, resolved against the version read ([`designs::edit`]).
    #[serde(rename = "design.edit")]
    DesignEdit {
        /// The design.
        uid: String,
        /// The version token the quote was read at.
        base: String,
        /// What to do.
        edit: designs::EditAsk,
        /// The task this write is for (`--task`): a caller other than the operator writes a design's
        /// text only for a task, as its phase and strategy allow. An attested caller bound to a task
        /// that sends none writes for its binding. Never sent when absent, so a client still writes
        /// against a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// Make a span over a quote, resolved against the version read ([`designs::span`]).
    #[serde(rename = "design.span")]
    DesignSpan {
        /// The design.
        uid: String,
        /// The version token the quote was read at.
        base: String,
        /// The quote.
        find: String,
        /// Which match, from 1.
        #[serde(default)]
        occurrence: Option<usize>,
        /// Who approves it: `operator` (the default) or `claude`.
        #[serde(default)]
        reviewer: Option<String>,
        /// The task the span is made for: a caller held to one task spans only that task's design.
        /// Never sent when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// Approve a span, as the reviewer it names, at the version the reviewer read
    /// ([`designs::approve`]).
    #[serde(rename = "design.approve")]
    DesignApprove {
        /// The span.
        span: String,
        /// The version token the reviewer read the span at (`design.cat`'s `version`). Refused when
        /// the span's words changed since (D53.4: read-version, never read-latest).
        base: String,
    },
    /// Approve one pending change to approved text, as the reviewer its span names, at the version
    /// the reviewer read ([`designs::approve_change`]).
    #[serde(rename = "design.approve_change")]
    DesignApproveChange {
        /// The span it changes.
        span: String,
        /// The change's word (`design.cat`'s `changes[].word`).
        change: String,
        /// The version token the change was read at. Refused when the change differs now.
        base: String,
    },
    /// Approve a design by its changes, as read at `base` ([`designs::approve_changes`]): the one
    /// change `change` names by its handle, or — without it — every change still pending of those
    /// read, each run of new text no span covers given a span naming the approver.
    #[serde(rename = "design.approve_changes")]
    DesignApproveChanges {
        /// The design.
        uid: String,
        /// The version token the changes were read at (`design.cat`'s `version`).
        base: String,
        /// One change's handle (`design.cat`'s `changes[].handle`); absent: all of them.
        #[serde(default)]
        change: Option<String>,
    },
    /// Send one pending change back — its added words deleted, its removed words written back —
    /// as an ordinary text write ([`designs::send_back`]).
    #[serde(rename = "design.send_back")]
    DesignSendBack {
        /// The span it changes.
        span: String,
        /// The change's word.
        change: String,
        /// The version token the change was read at. Refused when the change differs now.
        base: String,
        /// The task this write is for, as every design text write names one (`design.undo_change`'s
        /// field). Never sent when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// Request changes on a change (D53.5, "Pushing back on a change is a comment, not a revert"):
    /// the text is left as written and stays pending, and a comment thread holding `note` starts on
    /// it in the same write ([`designs::request_changes`]). Without `change`, `start` and `end`:
    /// on every change still pending of those read at `base`, all in one write or none.
    #[serde(rename = "design.request_changes")]
    DesignRequestChanges {
        /// The design.
        uid: String,
        /// The version token the changes were read at.
        base: String,
        /// One change to approved text, by its handle (`design.cat`'s `changes[].handle`) …
        #[serde(default)]
        change: Option<String>,
        /// … or new text, by its UTF-16 start in the version read …
        #[serde(default)]
        start: Option<u32>,
        /// … and end.
        #[serde(default)]
        end: Option<u32>,
        /// The reviewer's note; a thread says "Changes requested." without one.
        #[serde(default)]
        note: Option<String>,
    },
    /// Undo a change: write it back to its approved words, or remove new text, as an ordinary text
    /// write; a `note` becomes a comment thread on what is left, in the same write
    /// ([`designs::undo_change`]).
    #[serde(rename = "design.undo_change")]
    DesignUndoChange {
        /// The design.
        uid: String,
        /// The version token the change was read at. Refused when it differs now.
        base: String,
        /// A change to approved text, by its handle …
        #[serde(default)]
        change: Option<String>,
        /// … or new text, by its UTF-16 start in the version read …
        #[serde(default)]
        start: Option<u32>,
        /// … and end.
        #[serde(default)]
        end: Option<u32>,
        /// The reviewer's note: starting a thread is the operator's, so a note asks for it.
        #[serde(default)]
        note: Option<String>,
        /// The task this write is for (`--task`): a caller other than the operator writes a design's
        /// text only for a task, as its phase and strategy allow. An attested caller bound to a task
        /// that sends none writes for its binding. Never sent when absent, so a client still writes
        /// against a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// Stage an approved span into a plan step ([`designs::stage`]).
    #[serde(rename = "design.stage")]
    DesignStage {
        /// The span.
        span: String,
        /// The plan step.
        step: String,
    },
    /// Create an execution plan under a design, with its steps in order
    /// ([`designs::plans::create`]).
    #[serde(rename = "design.plan_create")]
    DesignPlanCreate {
        /// The design.
        uid: String,
        /// The plan's title.
        title: String,
        /// Its steps, in order.
        #[serde(default)]
        steps: Vec<String>,
    },
    /// Append a step to an execution plan ([`designs::plans::add_step`]). A plan is shown as a
    /// milestone and a step as a sprint: this adds a sprint to a milestone.
    #[serde(rename = "design.plan_step")]
    DesignPlanStep {
        /// The plan.
        plan: String,
        /// What the step is.
        text: String,
    },
    /// Cut a sprint (plan step) in two: a new step right after it in the same plan, the named
    /// tasks moved under it, its `stages` edges copied, in one transaction
    /// ([`designs::plans::split_step`]).
    #[serde(rename = "design.plan_split_step")]
    DesignPlanSplitStep {
        /// The step to split.
        step: String,
        /// What the new step is.
        text: String,
        /// The tasks to move into it, each filed directly under `step` (1 to
        /// [`designs::plans::MAX_SPLIT_MOVES`]).
        uids: Vec<String>,
        /// Report the plan the split would leave, and write nothing.
        #[serde(default)]
        dry_run: bool,
    },
    /// One execution plan: its steps, their tasks and staged spans ([`designs::plans::show`]).
    #[serde(rename = "design.plan")]
    DesignPlan {
        /// The plan.
        plan: String,
    },
    /// A design's execution plans and one-off tasks ([`designs::plans::list`]).
    #[serde(rename = "design.plans")]
    DesignPlans {
        /// The design.
        uid: String,
        /// Include archived plans (every task terminal).
        #[serde(default)]
        all: bool,
    },
    /// A prompt for a Claude session over a design: *Discuss* a selection, or *Play* a plan or a
    /// task ([`designs::prompt`]).
    #[serde(rename = "design.prompt")]
    DesignPrompt {
        /// Which prompt, over what.
        ask: designs::PromptAsk,
    },
    /// Record the Claude Code session a launch is about to start on a design, before it starts
    /// ([`designs::prompts::record`]).
    #[serde(rename = "design.prompt_record")]
    DesignPromptRecord {
        /// The design.
        uid: String,
        /// The pre-minted session uuid (`claude --session-id`).
        session: String,
        /// The absolute directory the session starts in, where it is resumed.
        cwd: String,
        /// What started it: `discuss`, `play`, `task` or `new`.
        launch: String,
        /// The plan or task it is started on.
        #[serde(default)]
        subject: Option<String>,
        /// The passage a *Discuss* is started on; its start is recorded, and names the session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quote: Option<String>,
        /// Its title.
        title: String,
    },
    /// A design's recorded prompts, newest first ([`designs::prompts::list`]) — or, given `repo`
    /// instead, every live design's prompts in that repo in one read
    /// ([`designs::prompts::list_repo`]), each naming its design. Exactly one of the two.
    #[serde(rename = "design.prompts")]
    DesignPrompts {
        /// The design.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uid: Option<String>,
        /// The repo (`designs/<repo>`), in place of `uid`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
    },
    /// The prompt a Claude Code session was recorded with, if any — the link from a session back to
    /// the design it worked ([`designs::prompts::of_session`], D53.9).
    #[serde(rename = "design.prompt_of")]
    DesignPromptOf {
        /// The session id.
        session: String,
    },
    /// The sessions at work: every live session and every session holding a claim, each with its
    /// claim count, newest event and stalled flag, and the claims no session is attributed
    /// ([`timeline::sessions`]).
    #[serde(rename = "timeline.sessions")]
    TimelineSessions {},
    /// One session's tasks and the events it fired, one page ([`timeline::session`]).
    #[serde(rename = "timeline.session")]
    TimelineSession {
        /// The Claude Code session id.
        session: String,
        /// The previous page's `next`, paging oldest first.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        /// The previous newest-first page's `next`: the page before it, newest first. Implies
        /// `newest`; refused with `after`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        /// Page newest first, with the session's run requests and design prompt among its events.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        newest: bool,
        /// At most this many events on a newest-first page (clamped to the page cap); absent, a
        /// whole page. A first paint asks for a short one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// One task's path through its strategy, its claim, review rounds and landing, one page, with
    /// the strategy's graph ([`timeline::task`]).
    #[serde(rename = "timeline.task")]
    TimelineTask {
        /// The task.
        uid: String,
        /// The previous page's `next`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    /// A plan's open, in-progress, done and cancelled counts over time ([`timeline::plan`]).
    #[serde(rename = "timeline.plan")]
    TimelinePlan {
        /// The plan.
        uid: String,
    },
    /// One task's agent trace: its phases, the agents that spoke for it with their turns, tool calls
    /// and builds, and its run requests ([`jkb_core::trace::fold::task_trace`]).
    #[serde(rename = "trace.task")]
    TraceTask {
        /// The task.
        uid: String,
    },
    /// One session's agent trace ([`jkb_core::trace::fold::session_trace`]).
    #[serde(rename = "trace.session")]
    TraceSession {
        /// The session id.
        session: String,
    },
    /// Where the agents' wall time went since `since_ms` ([`jkb_core::trace::report::report`]).
    #[serde(rename = "trace.report")]
    TraceReport {
        /// From when (Unix ms).
        since_ms: i64,
    },
    /// The agents running now and the run requests waiting on the operator
    /// ([`jkb_core::trace::status::agents_now`]): the coordinator's view, the store's half.
    #[serde(rename = "trace.status")]
    TraceStatus {},
    /// Sessions named by their work, with the tasks each holds (phase and strategy) and its agents
    /// (role and bound task) — every live session when none is named ([`timeline::summary`]).
    #[serde(rename = "session.summary")]
    SessionSummary {
        /// The sessions, each with the branch and repo its caller read from its checkout.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sessions: Vec<jkb_core::timeline::SessionHint>,
    },
    /// Retire a staging branch that shares no history with trunk ([`staging::retire`]): clear its
    /// unfinished tasks' land target, drop their unrelated `branch=`, release claims of ended sessions
    /// and reopen them. Dry-run unless `apply`.
    #[serde(rename = "staging.retire")]
    StagingRetire(staging::RetireAsk),
    /// Record whether each of a repository's staging branches shares history with trunk, as the
    /// caller's git read it ([`staging::record_history`]): the fact `work.floor` files a lane under
    /// the repository's retired branches by. Written only where the answer changed.
    #[serde(rename = "staging.history")]
    StagingHistory(staging::HistoryAsk),
    /// The Work floor: the open work landing on each repository's staging branches, who is on each
    /// card and whether they are moving, and what landed in the last day as a count
    /// ([`jkb_core::work_floor::floor`]). Every session's, or one session's; answered `unchanged` when
    /// `since_seq` is still current, after two indexed lookups.
    #[serde(rename = "work.floor")]
    WorkFloor(jkb_core::work_floor::FloorAsk),
    /// Fold a design's updates into its snapshot (operator; [`jkb_core::design::compact`]).
    #[serde(rename = "design.compact")]
    DesignCompact {
        /// The design.
        uid: String,
    },
    /// Mint a harness attestation ticket for one tool call (the container credential only;
    /// [`rbac::mint_ticket`]).
    #[serde(rename = "attest.mint")]
    AttestMint {
        /// The Claude Code session.
        session: String,
        /// The subagent, when one made the call.
        #[serde(default)]
        agent_id: Option<String>,
        /// Its type.
        #[serde(default)]
        agent_type: Option<String>,
        /// The tool call.
        tool_use_id: String,
        /// The blake3 hex of the command the ticket is for, as the hook normalized it: a ticket
        /// parked with the same agent and digest is handed back instead of a fresh one
        /// ([`rbac::Tickets::park`]). An older hook sends none, and is never handed one back.
        #[serde(default)]
        command_digest: Option<String>,
    },
    /// Park the ticket of a tool call the harness denied: it authenticates nothing until the same
    /// agent's retry of the same command mints it back ([`rbac::Tickets::park`]). Answered with
    /// [`Response::TicketsReleased`], counting the tickets parked.
    #[serde(rename = "attest.park")]
    AttestPark {
        /// The session.
        session: String,
        /// The denied tool call.
        tool_use_id: String,
    },
    /// Release tickets: one tool call's, one subagent's, or a whole session's ([`rbac::Tickets::release`]).
    #[serde(rename = "attest.release")]
    AttestRelease {
        /// The session.
        session: String,
        /// Only this subagent's.
        #[serde(default)]
        agent_id: Option<String>,
        /// Only this tool call's.
        #[serde(default)]
        tool_use_id: Option<String>,
    },
    /// A subagent of a session is active: Claude Code's `SubagentStart`, as the attest hook heard it
    /// ([`jkb_core::claude_session::subagent_active`]). Recorded so the session card counts it, with
    /// its type, from its start, and counts one continued after it finished as running again.
    /// `attest.mint` and `exec.inbox.take` record the same for a subagent's tool calls. Answered with
    /// [`Response::Active`].
    #[serde(rename = "attest.may_edit")]
    /// Whether the agent making a tool call in `session` may edit files with the harness's editing
    /// tools ([`rbac::may_edit`]): what the container's `PreToolUse` hook asks on `Edit`, `Write` and
    /// `NotebookEdit` outside the memory store and scratch space. The container credential's alone.
    AttestMayEdit {
        /// The session.
        session: String,
        /// The subagent, when a subagent makes the call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        /// Its type, as the hook event names it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_type: Option<String>,
    },
    #[serde(rename = "attest.active")]
    AttestActive {
        /// The session.
        session: String,
        /// The subagent.
        agent_id: String,
        /// Its type, as the hook event names it.
        #[serde(default)]
        agent_type: Option<String>,
    },
    /// Live transcripts' sizes and modification times, from the sampler where the transcripts are
    /// (`jkb attest pulse`): the Work floor's signal C ([`jkb_core::claude_session::pulse`]). The
    /// container credential's alone, as every hook record is. Nothing of any transcript's content.
    #[serde(rename = "session.pulse")]
    SessionPulse {
        /// Each transcript whose growing-or-quiet reading changed, or whose heartbeat is due.
        pulses: Vec<jkb_core::claude_session::Pulse>,
    },
    /// A page of the held task claims ([`claims::claims`]).
    #[serde(rename = "task.claims")]
    TaskClaims {
        /// The previous page's `next`.
        #[serde(default)]
        after: Option<i64>,
    },
    /// Free the claims of owners the client proved gone ([`claims::reclaim`]).
    #[serde(rename = "task.reclaim")]
    TaskReclaim {
        /// The owners.
        dead: Vec<String>,
    },
    /// The database side of `jkb doctor` ([`health::health`]).
    #[serde(rename = "kb.health")]
    KbHealth {},
    /// A repo's tasks with a land target, for `jkb staging ls` ([`staging::staging`]).
    #[serde(rename = "task.staging")]
    TaskStaging {
        /// The repo key.
        repo: String,
        /// Spent batches too.
        #[serde(default)]
        all: bool,
    },
    /// The open tasks no plan step reaches, by repo ([`tasks::unplanned`]).
    #[serde(rename = "task.unplanned")]
    TaskUnplanned {
        /// Only this repo's.
        #[serde(default)]
        repo: Option<String>,
        /// At most this many tasks listed per repo (at most [`tasks::MAX_UNPLANNED`]); each
        /// repo's count is its full count.
        #[serde(default)]
        limit: Option<usize>,
        /// Tasks to split the answer for ([`tasks::OwnUnplanned`]): each one's own unplanned work
        /// (itself, its subtree, the findings `found_in` it), and the rest of the listed scope.
        /// What `jkb task land` refuses on and warns about. Left out of the request when empty, so
        /// an asker that does not split is understood by a daemon that predates the field.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        of: Vec<String>,
    },
    /// The work board ([`tasks::board`]): a repo's tasks (or every repo's) by workflow phase, with
    /// the moves the caller could make on each.
    #[serde(rename = "task.board")]
    TaskBoard {
        /// Only this repo's tasks; every repo's when absent.
        #[serde(default)]
        repo: Option<String>,
        /// Only the tasks under this plan's steps.
        #[serde(default)]
        plan: Option<String>,
        /// Only the tasks under no plan (a one-off under a design, or a task under no design).
        #[serde(default)]
        no_plan: bool,
        /// Only the tasks under this plan step.
        #[serde(default)]
        step: Option<String>,
        /// Only the tasks running this strategy (`name@2` matches `name`).
        #[serde(default)]
        strategy: Option<String>,
        /// `any` (the default), `claimed` or `unclaimed`.
        #[serde(default)]
        claimed: Option<jkb_core::board::Claimed>,
        /// Include the landed and cancelled tasks (at most [`jkb_core::board::MAX_SETTLED`]).
        #[serde(default)]
        settled: bool,
        /// At most this many unsettled tasks (at most [`jkb_core::board::MAX_CARDS`]).
        #[serde(default)]
        limit: Option<usize>,
        /// Only the tasks in this lane ([`jkb_core::board::Lane`]): what unfolding a lane reads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<jkb_core::board::Lane>,
        /// Only the tasks in this work state: `active`, `claimed` or `waiting`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<String>,
        /// Skip this many unsettled tasks first: the next page.
        #[serde(default, skip_serializing_if = "is_zero")]
        offset: usize,
    },
    /// A work queue as it reads now ([`jkb_core::queue::show`]): a repo's (`repo`), the global one
    /// (`global`), or with neither, every queue ([`queue::Queues`]).
    #[serde(rename = "queue.show")]
    QueueShow {
        /// This repo's queue.
        #[serde(default)]
        repo: Option<String>,
        /// The global queue.
        #[serde(default)]
        global: bool,
    },
    /// The ranking prompt for a queue ([`jkb_core::queue::prompt`]): built here, never in a client.
    #[serde(rename = "queue.prompt")]
    QueuePrompt {
        /// This repo's queue.
        #[serde(default)]
        repo: Option<String>,
        /// The global queue.
        #[serde(default)]
        global: bool,
    },
    /// Record a proposed order for a queue ([`jkb_core::queue::propose`]); changes no order.
    #[serde(rename = "queue.propose")]
    QueuePropose {
        /// This repo's queue.
        #[serde(default)]
        repo: Option<String>,
        /// The global queue.
        #[serde(default)]
        global: bool,
        /// The queue's version the proposal was made against.
        against: u64,
        /// The proposed order, each with its reason.
        entries: Vec<queue::ProposedEntry>,
    },
    /// Accept a queue's pending proposal, by its seq ([`jkb_core::queue::accept`]).
    #[serde(rename = "queue.accept")]
    QueueAccept {
        /// This repo's queue.
        #[serde(default)]
        repo: Option<String>,
        /// The global queue.
        #[serde(default)]
        global: bool,
        /// The proposal read.
        proposal: u64,
    },
    /// Reject a queue's pending proposal, by its seq ([`jkb_core::queue::reject`]).
    #[serde(rename = "queue.reject")]
    QueueReject {
        /// This repo's queue.
        #[serde(default)]
        repo: Option<String>,
        /// The global queue.
        #[serde(default)]
        global: bool,
        /// The proposal read.
        proposal: u64,
    },
    /// Pin a queue entry where it is ([`jkb_core::queue::pin`]).
    #[serde(rename = "queue.pin")]
    QueuePin {
        /// This repo's queue.
        #[serde(default)]
        repo: Option<String>,
        /// The global queue.
        #[serde(default)]
        global: bool,
        /// The entry.
        uid: String,
        /// The queue's version read.
        expected: u64,
    },
    /// Unpin a queue entry ([`jkb_core::queue::unpin`]).
    #[serde(rename = "queue.unpin")]
    QueueUnpin {
        /// This repo's queue.
        #[serde(default)]
        repo: Option<String>,
        /// The global queue.
        #[serde(default)]
        global: bool,
        /// The entry.
        uid: String,
        /// The queue's version read.
        expected: u64,
    },
    /// Move a queue entry to a position, pinning it there ([`jkb_core::queue::move_to`]).
    #[serde(rename = "queue.move")]
    QueueMove {
        /// This repo's queue.
        #[serde(default)]
        repo: Option<String>,
        /// The global queue.
        #[serde(default)]
        global: bool,
        /// The entry.
        uid: String,
        /// Its new position, from 0.
        to: usize,
        /// The queue's version read.
        expected: u64,
    },
    /// A repo's onboarding state, the store half ([`onboard::status`]).
    #[serde(rename = "onboard.status")]
    OnboardStatus {
        /// The repo key.
        repo: String,
    },
    /// Any item's details ([`items::show`]).
    #[serde(rename = "item.show")]
    ItemShow {
        /// The item's uid.
        uid: String,
        /// How many characters of its content to carry.
        #[serde(default)]
        preview: Option<usize>,
    },
    /// Delete an item ([`items::remove`]).
    #[serde(rename = "item.rm")]
    ItemRm {
        /// The item's uid.
        uid: String,
        /// Past the memory and synced-file guards.
        #[serde(default)]
        force: bool,
    },
    /// The items an item's edges reach ([`items::related`]).
    #[serde(rename = "kb.related")]
    KbRelated {
        /// The start item's uid.
        uid: String,
        /// The edge types to follow; any when empty.
        #[serde(default)]
        edges: Vec<String>,
        /// How many edges deep.
        depth: usize,
        /// Which way.
        #[serde(default)]
        direction: items::Direction,
    },
    /// The sync archive's blobs ([`items::blobs`]).
    #[serde(rename = "kb.blobs")]
    KbBlobs {
        /// Only blobs holding this text.
        #[serde(default)]
        contains: Option<String>,
        /// At most this many.
        limit: usize,
    },
    /// One archived blob's text ([`items::blob_text`]).
    #[serde(rename = "kb.blob")]
    KbBlob {
        /// A unique hash prefix.
        prefix: String,
    },
    /// An investigation read ([`inv::read`]).
    #[serde(rename = "inv.read")]
    InvRead(inv::InvRead),
    /// An investigation write ([`inv::write`]).
    #[serde(rename = "inv.write")]
    InvWrite(inv::InvWrite),
    /// What a task's history says about its landing ([`prs::facts`]).
    #[serde(rename = "task.pr_facts")]
    TaskPrFacts {
        /// A task uid or bare slug.
        uid: String,
    },
    /// A repo's unfinished tasks ([`prs::open_in_repo`]).
    #[serde(rename = "task.open_in_repo")]
    TaskOpenInRepo {
        /// The repo key.
        repo: String,
    },
    /// Record a task's pull request ([`prs::record`]).
    #[serde(rename = "task.pr_record")]
    TaskPrRecord {
        /// A task uid or bare slug.
        uid: String,
        /// The pull request's number.
        number: i64,
    },
    /// Record that no pull request is headed by a task's branch ([`prs::record_absent`]).
    #[serde(rename = "task.pr_absent")]
    TaskPrAbsent {
        /// A task uid or bare slug.
        uid: String,
        /// The branch asked about.
        branch: String,
        /// Its remote-tracking tip when asked; absent when it had none.
        #[serde(default)]
        remote_head: Option<String>,
    },
    /// Close a task whose work merged ([`prs::close_merged`]).
    #[serde(rename = "task.close_merged")]
    TaskCloseMerged {
        /// A task uid or bare slug.
        uid: String,
        /// Whether the client established that it merged.
        merged: prs::Merged,
        /// The landing history the client judged it from.
        observed: prs::Observed,
        /// The pull request that proved it.
        #[serde(default)]
        pr: Option<i64>,
        /// The commit the evidence rests on, recorded as the transition's `ref_commit`
        /// (`jkb task reconcile`). Absent from an older client, which means what it always did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<String>,
        /// Judge only.
        #[serde(default)]
        dry_run: bool,
    },
    /// A namespace's children, or the top level ([`namespaces::list`]).
    #[serde(rename = "ns.list")]
    NsList {
        /// The parent; the top level when absent.
        #[serde(default)]
        scope: Option<String>,
    },
    /// Move a namespace subtree ([`namespaces::mv`]).
    #[serde(rename = "ns.mv")]
    NsMv {
        /// The subtree.
        from: String,
        /// Its new path.
        to: String,
    },
    /// Map a namespace to the plan step a new task homed under it is filed under, or clear the
    /// mapping ([`jkb_core::plan::map_namespace`]).
    #[serde(rename = "ns.step")]
    NsStep {
        /// The namespace: a tasks.md section's, a file's or a mount's.
        path: String,
        /// The plan step's uid; `None` clears the mapping.
        #[serde(default)]
        step: Option<String>,
    },
    /// The chunks around an item ([`kb::context`]).
    #[serde(rename = "kb.context")]
    KbContext {
        /// The item's id.
        item: i64,
        /// How many chunks either side.
        n: usize,
    },
    /// Every saved view ([`kb::views`]).
    #[serde(rename = "view.list")]
    ViewList {},
    /// A saved view's items ([`kb::run_view`]).
    #[serde(rename = "view.run")]
    ViewRun {
        /// The view.
        name: String,
        /// At most this many.
        #[serde(default)]
        limit: Option<usize>,
    },
    /// A synced file's versions ([`items::history`]).
    #[serde(rename = "kb.history")]
    KbHistory {
        /// The file, absolute in the client's filesystem.
        path: String,
        /// The client's `$HOME`.
        #[serde(default)]
        home: String,
    },
}

/// A hook event on the wire. `session_gone` is deliberately not one: only `notify.gone` asserts it,
/// with the owner it probed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// `Notification`.
    Needed,
    /// `PostToolUse`.
    ToolFinished,
    /// `UserPromptSubmit`.
    UserActed,
    /// `Stop`.
    TurnEnded,
    /// `SessionEnd`.
    SessionEnded,
}

impl From<HookEvent> for NotifEvent {
    fn from(e: HookEvent) -> Self {
        match e {
            HookEvent::Needed => Self::Needed,
            HookEvent::ToolFinished => Self::ToolFinished,
            HookEvent::UserActed => Self::UserActed,
            HookEvent::TurnEnded => Self::TurnEnded,
            HookEvent::SessionEnded => Self::SessionEnded,
        }
    }
}

/// A notification record as `notify.open_sessions` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifySession {
    /// The session.
    pub session: String,
    /// The tool the prompt named, or empty.
    pub tool: String,
    /// The owner pid the hook recorded, or empty.
    pub owner: String,
    /// Where that pid means something: `host[#boot][/pidns]`.
    pub instance: String,
    /// When the record was last written (Unix ms).
    pub updated_at: i64,
    /// Where the notification stands: `awaiting_user` (no tool named — the idle prompt, and the
    /// Code Factory's needs-input dot, D53.9) or `awaiting_tool` (a permission prompt naming
    /// `tool`). Derived by [`notify::SessionRecord::state`], never by a reader. Empty from a daemon
    /// that predates it.
    #[serde(default)]
    pub state: String,
}

/// A `claude` process's inbox, as `session.started` carries it: the socket and token from the hook's
/// `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inbox {
    /// The socket's absolute path.
    pub socket: String,
    /// The token that authenticates a post to it.
    pub token: String,
}

/// Never the token: a `Debug` of a request lands in logs.
impl std::fmt::Debug for Inbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbox")
            .field("socket", &self.socket)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// The inbox a request may record for `session`'s process: the one it carries, but only from whoever
/// may vouch for the session (the operator, the container's credential, the session's own ticket), so
/// no session can point another's results at a socket it controls. A malformed one is dropped, never a
/// refused request — the start or event it rides on is what keeps a running session recorded as live.
/// The one gate for every op that carries an inbox (`session.started`, `notify.event`).
fn honoured_inbox(
    principal: &rbac::Principal,
    session: &str,
    inbox: Option<Inbox>,
) -> Option<claude_session::Inbox> {
    inbox
        .filter(|_| exec::vouches_for_end(principal, session))
        .and_then(|i| claude_session::Inbox::new(&i.socket, &i.token).ok())
}

/// Subagent `agent_id` of `session` is active at `now`, of `agent_type` where the hook event names one
/// ([`claude_session::subagent_active`]): its start, or a hook event of one of its tool calls. A read
/// first, so a subagent already running since its latest end and heard from within the minute — every
/// tool call after its first, but one a minute — opens no write transaction. An empty id names no subagent and records nothing. Returns whether it
/// wrote.
fn record_active(
    db: &Db,
    actor: &str,
    session: &str,
    agent_id: &str,
    agent_type: Option<&str>,
    now: i64,
) -> Result<bool, ApiError> {
    if agent_id.is_empty() {
        return Ok(false);
    }
    let (s, a, t) = (
        session.to_owned(),
        agent_id.to_owned(),
        agent_type.map(str::to_owned),
    );
    if !db.read(move |c| claude_session::subagent_activity_due(c, &s, &a, t.as_deref(), now))? {
        return Ok(false);
    }
    let (s, a, t) = (
        session.to_owned(),
        agent_id.to_owned(),
        agent_type.map(str::to_owned),
    );
    db.write_txn(actor, move |c, m| {
        claude_session::subagent_active(c, m, &s, &a, t.as_deref(), now)
    })?;
    Ok(true)
}

/// [`record_active`] where the activity rides on another op (`attest.mint`, `exec.inbox.take`):
/// best-effort. The record is observation, so a write error or a session id it refuses is logged to
/// stderr (the daemon's log) and the op it rides on goes ahead — never a minted ticket handed to no
/// one, nor a take refused before its results are handed over.
fn note_active(
    db: &Db,
    actor: &str,
    session: &str,
    agent_id: &str,
    agent_type: Option<&str>,
    now: i64,
) {
    if let Err(e) = record_active(db, actor, session, agent_id, agent_type, now) {
        eprintln!(
            "jkb: recording subagent {agent_id} of session {session} active failed: {}",
            e.message
        );
    }
}

/// One process a `session.gone_many` proved gone, as `session.list` reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoneRow {
    /// The session id.
    pub session: String,
    /// The pid the producer probed.
    pub pid: String,
    /// Where that pid means something.
    pub instance: String,
}

/// One process's hold on a Claude Code session, as `session.list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeSession {
    /// The session id.
    pub session: String,
    /// The `claude` process, or empty when the hook had none it could trust.
    pub pid: String,
    /// Where `pid` means something: `host[#boot][/pidns]`.
    pub instance: String,
    /// Its working directory, as the hook reported it.
    pub cwd: String,
    /// When this process last started it (Unix ms); absent when it was first seen otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    /// How it last started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_source: Option<String>,
    /// The last event from this process (Unix ms), refreshed at most hourly.
    pub seen_at: i64,
    /// When it ended (Unix ms); absent while live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    /// Why it ended (`gone` when a sweep proved it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<String>,
    /// Whether this process registered its inbox socket. Never the token, which no listing carries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inbox: bool,
}

impl From<jkb_core::claude_session::HolderRow> for ClaudeSession {
    fn from(r: jkb_core::claude_session::HolderRow) -> Self {
        Self {
            session: r.session,
            pid: r.pid,
            instance: r.instance,
            cwd: r.cwd,
            started_at: r.started_at,
            start_source: r.start_source,
            seen_at: r.seen_at,
            ended_at: r.ended_at,
            end_reason: r.end_reason,
            inbox: r.has_inbox,
        }
    }
}

/// Where a `session.list` page ended, as the daemon encodes it into the opaque `next` string. A string
/// on the wire, not an object, so a newer daemon can change what it holds without an older client —
/// which only sends it back — failing to decode the page around it (stage-1 review, round 4).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionCursor {
    seen_at: i64,
    session: String,
    pid: String,
    instance: String,
}

impl SessionCursor {
    fn encode(c: &jkb_core::claude_session::Cursor) -> String {
        serde_json::json!({
            "seen_at": c.seen_at,
            "session": c.session,
            "pid": c.pid,
            "instance": c.instance,
        })
        .to_string()
    }

    fn decode(s: &str) -> Result<jkb_core::claude_session::Cursor, ApiError> {
        let c: Self = serde_json::from_str(s).map_err(|e| {
            ApiError::with_code(
                ErrorCode::Invalid,
                format!("`after` is not a cursor this daemon issued: {e}"),
            )
        })?;
        Ok(jkb_core::claude_session::Cursor {
            seen_at: c.seen_at,
            session: c.session,
            pid: c.pid,
            instance: c.instance,
        })
    }
}

/// A Claude Code session's state, as `session.state` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStateIs {
    /// No row: nothing is known.
    Unknown,
    /// Some process still holds it.
    Live,
    /// Every process that held it has ended.
    Ended,
}

impl From<claude_session::SessionState> for SessionStateIs {
    fn from(s: claude_session::SessionState) -> Self {
        match s {
            claude_session::SessionState::Unknown => Self::Unknown,
            claude_session::SessionState::Live => Self::Live,
            claude_session::SessionState::Ended => Self::Ended,
        }
    }
}

/// A topic spec as a request carries it: every field optional, defaults from [`TopicSpec`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecInput {
    /// Size cap in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<i64>,
    /// Message cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_messages: Option<i64>,
    /// Default TTL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_ttl_ms: Option<i64>,
    /// Idle period after which a group is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_idle_ms: Option<i64>,
    /// Minimum time between unforced compactions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_every_ms: Option<i64>,
}

impl SpecInput {
    /// The full spec, defaults filled in.
    #[must_use]
    pub fn resolve(&self) -> TopicSpec {
        let d = TopicSpec::default();
        TopicSpec {
            queue_type: d.queue_type,
            max_bytes: self.max_bytes.unwrap_or(d.max_bytes),
            max_messages: self.max_messages.unwrap_or(d.max_messages),
            default_ttl_ms: self.default_ttl_ms.or(d.default_ttl_ms),
            group_idle_ms: self.group_idle_ms.unwrap_or(d.group_idle_ms),
            compact_every_ms: self.compact_every_ms.unwrap_or(d.compact_every_ms),
        }
    }
}

/// A message as a response carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Queue-assigned order.
    pub seq: i64,
    /// What it is about.
    pub key: String,
    /// What to dispatch on.
    pub kind: String,
    /// The body.
    pub payload: Value,
    /// Who sent it.
    pub producer: String,
    /// When it was enqueued (Unix ms).
    pub enqueued_at: i64,
    /// When it expires (Unix ms), if ever.
    pub expires_at: Option<i64>,
    /// Whether it had expired when read. Delivered anyway.
    pub expired: bool,
    /// Only from `mq.tail`: the stored payload does not parse and `payload` is its raw text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
}

impl From<mq::Delivered> for Message {
    fn from(d: mq::Delivered) -> Self {
        Self {
            seq: d.seq,
            key: d.key,
            kind: d.kind,
            payload: d.payload,
            producer: d.producer,
            enqueued_at: d.enqueued_at,
            expires_at: d.expires_at,
            expired: d.expired,
            unreadable: d.unreadable,
        }
    }
}

/// A group as `mq.inspect` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// The group.
    pub name: String,
    /// Committed position.
    pub position: i64,
    /// Messages after it.
    pub backlog: i64,
    /// Created (Unix ms).
    pub created_at: i64,
    /// Last poll (Unix ms).
    pub last_poll_at: Option<i64>,
    /// Last ack (Unix ms).
    pub last_ack_at: Option<i64>,
}

/// A topic as `mq.inspect` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Topic {
    /// The topic.
    pub name: String,
    /// Queue type.
    pub queue_type: String,
    /// Size cap in bytes.
    pub max_bytes: i64,
    /// Message cap.
    pub max_messages: i64,
    /// Default TTL.
    pub default_ttl_ms: Option<i64>,
    /// Group idle period.
    pub group_idle_ms: i64,
    /// Compaction interval.
    pub compact_every_ms: i64,
    /// Messages held.
    pub messages: i64,
    /// Bytes held.
    pub bytes: i64,
    /// Newest seq held.
    pub newest_seq: Option<i64>,
    /// Last compaction (Unix ms).
    pub compacted_at: Option<i64>,
    /// Oldest message not consumed by every group (Unix ms).
    pub oldest_unconsumed_at: Option<i64>,
    /// Its groups.
    pub groups: Vec<Group>,
}

impl From<mq::TopicReport> for Topic {
    fn from(t: mq::TopicReport) -> Self {
        Self {
            name: t.name,
            queue_type: t.spec.queue_type.as_str().to_owned(),
            max_bytes: t.spec.max_bytes,
            max_messages: t.spec.max_messages,
            default_ttl_ms: t.spec.default_ttl_ms,
            group_idle_ms: t.spec.group_idle_ms,
            compact_every_ms: t.spec.compact_every_ms,
            messages: t.messages,
            bytes: t.bytes,
            newest_seq: t.newest_seq,
            compacted_at: t.compacted_at,
            oldest_unconsumed_at: t.oldest_unconsumed_at,
            groups: t
                .groups
                .into_iter()
                .map(|g| Group {
                    name: g.name,
                    position: g.position,
                    backlog: g.backlog,
                    created_at: g.created_at,
                    last_poll_at: g.last_poll_at,
                    last_ack_at: g.last_ack_at,
                })
                .collect(),
        }
    }
}

/// Which read connection serves a read op ([`Request::read_lane`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadLane {
    /// The agent read set: reads whose cost is what they name (`kb.*`, `task.show`, …), served on
    /// [`LocalBackend::reads`].
    Agent,
    /// `session.summary`, a polling client's whole-picture read of every live session, served on
    /// its own connection ([`LocalBackend::lane`]) so a slow one queues only behind other summaries.
    Summary,
    /// `task.board`, the Work tab's board, on its own connection.
    Board,
    /// `timeline.*` and `trace.*`, opened from the same overlay, sharing one connection.
    History,
    /// `design.list` with `review`, the Design tab's sidebar review bars, which read every design's
    /// document: on its own connection. The plain listing stays on [`ReadLane::Agent`].
    Designs,
}

impl ReadLane {
    /// Every lane, the agent's first.
    pub const ALL: [Self; 5] = [
        Self::Agent,
        Self::Summary,
        Self::Board,
        Self::History,
        Self::Designs,
    ];

    /// The lane's name, as `jkb serve`'s op log and its busy and stall messages say it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Summary => "summary",
            Self::Board => "board",
            Self::History => "history",
            Self::Designs => "designs",
        }
    }

    /// Whether the lane serves one heavy kind of read on a connection of its own: every lane but
    /// the agent's.
    #[must_use]
    pub const fn is_heavy(self) -> bool {
        !matches!(self, Self::Agent)
    }

    /// How long `jkb serve` lets one op on this lane run, counted from dispatch, before its read is
    /// stopped and answered [`ErrorCode::ReadTimeout`] ([`TimeBudgets::SERVE`]). Under the clients'
    /// own 30 s (`RemoteBackend`'s op timeout, the app's `DEFAULT_TIMEOUT_MS`), so a client hears the
    /// typed error rather than its own timeout: 25 s for an agent read, 15 s for a heavy lane's, which
    /// is above `session.summary`'s median (4.3 s) and below the 18-22 s runs that stalled the app.
    #[must_use]
    pub const fn time_budget(self) -> Duration {
        match self {
            Self::Agent => Duration::from_secs(25),
            Self::Summary | Self::Board | Self::History | Self::Designs => Duration::from_secs(15),
        }
    }
}

/// One read time budget per [`ReadLane`] ([`LocalBackend::with_time_budgets`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeBudgets {
    /// [`ReadLane::Agent`]'s.
    pub agent: Duration,
    /// [`ReadLane::Summary`]'s.
    pub summary: Duration,
    /// [`ReadLane::Board`]'s.
    pub board: Duration,
    /// [`ReadLane::History`]'s.
    pub history: Duration,
    /// [`ReadLane::Designs`]'s.
    pub designs: Duration,
}

impl TimeBudgets {
    /// `jkb serve`'s default: each lane's [`ReadLane::time_budget`].
    pub const SERVE: Self = Self {
        agent: ReadLane::Agent.time_budget(),
        summary: ReadLane::Summary.time_budget(),
        board: ReadLane::Board.time_budget(),
        history: ReadLane::History.time_budget(),
        designs: ReadLane::Designs.time_budget(),
    };

    /// `lane`'s budget.
    #[must_use]
    pub const fn for_lane(&self, lane: ReadLane) -> Duration {
        match lane {
            ReadLane::Agent => self.agent,
            ReadLane::Summary => self.summary,
            ReadLane::Board => self.board,
            ReadLane::History => self.history,
            ReadLane::Designs => self.designs,
        }
    }
}

impl Request {
    /// Every op name, as `GET /v1/hello` advertises them.
    pub const OPS: &'static [&'static str] = &[
        "mq.topic_create",
        "mq.send",
        "mq.group_create",
        "mq.poll",
        "mq.ack",
        "mq.group_delete",
        "mq.compact",
        "mq.inspect",
        "mq.tail",
        "notify.event",
        "notify.open_sessions",
        "notify.gone",
        "session.started",
        "session.ended",
        "session.gone",
        "session.gone_many",
        "session.list",
        "session.observe",
        "session.rename",
        "session.send",
        "session.role",
        "session.strategy",
        "session.autonomy",
        "session.gate.get",
        "session.gate.set",
        "kb.ambient",
        "kb.query",
        "kb.ls",
        "kb.tree",
        "kb.cat",
        "kb.grep",
        "kb.search",
        "task.ready",
        "task.show",
        "task.subtasks",
        "task.why",
        "task.add",
        "task.set",
        "task.edit",
        "task.tag",
        "task.depend",
        "task.undepend",
        "task.place",
        "task.move",
        "task.move_many",
        "task.suggest_step",
        "task.unplace",
        "task.bind",
        "task.claim",
        "task.decline",
        "task.release",
        "ingest.text",
        "task.facts",
        "task.by_branch",
        "task.start",
        "task.land_target",
        "task.take",
        "task.locate",
        "task.abandon",
        "repo.gate",
        "session.state",
        "exec.request",
        "exec.status",
        "exec.list",
        "exec.describe",
        "exec.follow",
        "exec.inbox.take",
        "exec.inbox.ack",
        "exec.inbox.due",
        "exec.inbox.claim",
        "exec.inbox.report",
        "exec.begin",
        "exec.decline",
        "exec.withdraw",
        "exec.chain.request",
        "exec.chain.status",
        "exec.chain.list",
        "exec.chain.approve",
        "exec.chain.decline",
        "exec.chain.withdraw",
        "exec.chain.stop",
        "exec.refuse",
        "exec.finish",
        "exec.output",
        "staging.land",
        "staging.ci.state",
        "staging.ci.poll",
        "ci.watch",
        "ci.state",
        "exec.land.due",
        "exec.land.claim",
        "repo.protect",
        "repo.scrub",
        "repo.land_profile",
        "repo.forge",
        "repo.forge.show",
        "check.record",
        "check.begin",
        "check.finish",
        "check.show",
        "check.reuse",
        "check.waive",
        "removal.add",
        "removal.list",
        "removal.archived",
        "removal.cancel",
        "removal.cancel_task",
        "removal.drop",
        "lease.get",
        "lease.take",
        "lease.release",
        "lease.break",
        "task.land",
        "task.land_check",
        "task.landed",
        "task.review_findings",
        "task.review_file",
        "task.review_record",
        "task.review_waive",
        "task.ran_on_host",
        "role.grant",
        "role.revoke",
        "role.list",
        "role.whoami",
        "role.bind",
        "board.post",
        "board.read",
        "board.topics",
        "board.check",
        "role.map",
        "role.rotate_container",
        "workflow.show",
        "workflow.fire",
        "workflow.observe",
        "workflow.declare",
        "workflow.approvals",
        "workflow.waiting",
        "workflow.revisit",
        "workflow.set",
        "workflow.define",
        "workflow.strategies",
        "workflow.graph",
        "workflow.roles",
        "workflow.agents",
        "workflow.agent",
        "workflow.agent_copy",
        "workflow.agent_set",
        "design.list",
        "design.retire",
        "design.restore",
        "design.create",
        "design.move",
        "design.split",
        "design.cat",
        "design.export",
        "design.target",
        "design.history",
        "design.grant_record",
        "design.sources",
        "design.state",
        "design.spans",
        "design.threads",
        "design.thread_start",
        "design.thread_reply",
        "design.thread_resolve",
        "design.approve_selection",
        "design.apply",
        "design.edit",
        "design.span",
        "design.approve",
        "design.approve_change",
        "design.approve_changes",
        "design.send_back",
        "design.request_changes",
        "design.undo_change",
        "design.stage",
        "design.plan_create",
        "design.plan_step",
        "design.plan_split_step",
        "design.plan",
        "design.plans",
        "design.prompt",
        "design.prompt_record",
        "design.prompts",
        "design.prompt_of",
        "timeline.sessions",
        "timeline.session",
        "timeline.task",
        "timeline.plan",
        "trace.task",
        "trace.session",
        "trace.report",
        "trace.status",
        "session.summary",
        "staging.retire",
        "staging.history",
        "work.floor",
        "design.compact",
        "attest.mint",
        "attest.park",
        "attest.release",
        "attest.may_edit",
        "attest.active",
        "session.pulse",
        "task.claims",
        "task.reclaim",
        "kb.health",
        "task.staging",
        "task.unplanned",
        "task.board",
        "queue.show",
        "queue.prompt",
        "queue.propose",
        "queue.accept",
        "queue.reject",
        "queue.pin",
        "queue.unpin",
        "queue.move",
        "onboard.status",
        "item.show",
        "item.rm",
        "kb.related",
        "kb.blobs",
        "kb.blob",
        "inv.read",
        "inv.write",
        "task.pr_facts",
        "task.open_in_repo",
        "task.pr_record",
        "task.pr_absent",
        "task.close_merged",
        "ns.list",
        "ns.mv",
        "ns.step",
        "kb.context",
        "view.list",
        "view.run",
        "kb.history",
    ];

    /// This request's op name — the `"op"` tag it serializes with. Exhaustive, so a new op must be
    /// named here; `every_op_names_its_own_wire_tag_and_is_advertised` checks [`Request::OPS`]
    /// against the tags serde accepts and each op's name against the tag it serializes with.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one arm per op, like `permission`
    pub const fn op(&self) -> &'static str {
        match self {
            Self::MqTopicCreate { .. } => "mq.topic_create",
            Self::MqSend { .. } => "mq.send",
            Self::MqGroupCreate { .. } => "mq.group_create",
            Self::MqPoll { .. } => "mq.poll",
            Self::MqAck { .. } => "mq.ack",
            Self::MqGroupDelete { .. } => "mq.group_delete",
            Self::MqCompact { .. } => "mq.compact",
            Self::MqInspect {} => "mq.inspect",
            Self::MqTail { .. } => "mq.tail",
            Self::NotifyEvent { .. } => "notify.event",
            Self::NotifyOpenSessions {} => "notify.open_sessions",
            Self::NotifyGone { .. } => "notify.gone",
            Self::SessionStarted { .. } => "session.started",
            Self::SessionEnded { .. } => "session.ended",
            Self::SessionGone { .. } => "session.gone",
            Self::SessionGoneMany { .. } => "session.gone_many",
            Self::SessionObserve { .. } => "session.observe",
            Self::SessionRename { .. } => "session.rename",
            Self::SessionSend(_) => "session.send",
            Self::SessionStrategy { .. } => "session.strategy",
            Self::SessionAutonomy { .. } => "session.autonomy",
            Self::SessionGateGet { .. } => "session.gate.get",
            Self::SessionGateSet { .. } => "session.gate.set",
            Self::SessionRole { .. } => "session.role",
            Self::SessionList { .. } => "session.list",
            Self::KbAmbient { .. } => "kb.ambient",
            Self::KbQuery { .. } => "kb.query",
            Self::KbLs { .. } => "kb.ls",
            Self::KbTree { .. } => "kb.tree",
            Self::KbCat { .. } => "kb.cat",
            Self::KbGrep { .. } => "kb.grep",
            Self::KbSearch { .. } => "kb.search",
            Self::TaskReady { .. } => "task.ready",
            Self::TaskShow { .. } => "task.show",
            Self::TaskSubtasks { .. } => "task.subtasks",
            Self::TaskWhy { .. } => "task.why",
            Self::TaskAdd(_) => "task.add",
            Self::TaskSet { .. } => "task.set",
            Self::TaskEdit { .. } => "task.edit",
            Self::TaskTag { .. } => "task.tag",
            Self::TaskDepend { .. } => "task.depend",
            Self::TaskUndepend { .. } => "task.undepend",
            Self::TaskPlace { .. } => "task.place",
            Self::TaskMove { .. } => "task.move",
            Self::TaskMoveMany { .. } => "task.move_many",
            Self::TaskSuggestStep { .. } => "task.suggest_step",
            Self::TaskUnplace { .. } => "task.unplace",
            Self::TaskBind { .. } => "task.bind",
            Self::TaskClaim { .. } => "task.claim",
            Self::TaskRelease { .. } => "task.release",
            Self::TaskDecline { .. } => "task.decline",
            Self::IngestText(_) => "ingest.text",
            Self::TaskFacts { .. } => "task.facts",
            Self::TaskByBranch { .. } => "task.by_branch",
            Self::TaskStart(_) => "task.start",
            Self::TaskLandTarget { .. } => "task.land_target",
            Self::TaskTake(_) => "task.take",
            Self::TaskLocate { .. } => "task.locate",
            Self::TaskAbandon { .. } => "task.abandon",
            Self::RepoGate { .. } => "repo.gate",
            Self::SessionState { .. } => "session.state",
            Self::RemovalAdd { .. } => "removal.add",
            Self::RemovalList { .. } => "removal.list",
            Self::RemovalArchived { .. } => "removal.archived",
            Self::RemovalCancel { .. } => "removal.cancel",
            Self::RemovalCancelTask { .. } => "removal.cancel_task",
            Self::RemovalDrop { .. } => "removal.drop",
            Self::LeaseGet { .. } => "lease.get",
            Self::LeaseTake { .. } => "lease.take",
            Self::LeaseRelease { .. } => "lease.release",
            Self::LeaseBreak { .. } => "lease.break",
            Self::TaskLand { .. } => "task.land",
            Self::TaskLandCheck { .. } => "task.land_check",
            Self::TaskLanded { .. } => "task.landed",
            Self::TaskReviewFindings { .. } => "task.review_findings",
            Self::TaskReviewFile(_) => "task.review_file",
            Self::TaskReviewRecord(_) => "task.review_record",
            Self::TaskReviewWaive { .. } => "task.review_waive",
            Self::TaskRanOnHost { .. } => "task.ran_on_host",
            Self::RoleGrant { .. } => "role.grant",
            Self::RoleRevoke { .. } => "role.revoke",
            Self::RoleList { .. } => "role.list",
            Self::RoleWhoami {} => "role.whoami",
            Self::RoleBind { .. } => "role.bind",
            Self::BoardPost { .. } => "board.post",
            Self::BoardRead { .. } => "board.read",
            Self::BoardTopics { .. } => "board.topics",
            Self::BoardCheck { .. } => "board.check",
            Self::RoleMap { .. } => "role.map",
            Self::RoleRotateContainer { .. } => "role.rotate_container",
            Self::WorkflowShow { .. } => "workflow.show",
            Self::WorkflowFire { .. } => "workflow.fire",
            Self::WorkflowObserve { .. } => "workflow.observe",
            Self::WorkflowDeclare { .. } => "workflow.declare",
            Self::WorkflowApprovals { .. } => "workflow.approvals",
            Self::WorkflowWaiting {} => "workflow.waiting",
            Self::WorkflowRevisit { .. } => "workflow.revisit",
            Self::WorkflowSet { .. } => "workflow.set",
            Self::WorkflowDefine { .. } => "workflow.define",
            Self::WorkflowStrategies {} => "workflow.strategies",
            Self::WorkflowGraph { .. } => "workflow.graph",
            Self::WorkflowRoles { .. } => "workflow.roles",
            Self::WorkflowAgents {} => "workflow.agents",
            Self::WorkflowAgent { .. } => "workflow.agent",
            Self::WorkflowAgentCopy { .. } => "workflow.agent_copy",
            Self::WorkflowAgentSet { .. } => "workflow.agent_set",
            Self::DesignList { .. } => "design.list",
            Self::DesignCreate { .. } => "design.create",
            Self::DesignMove { .. } => "design.move",
            Self::DesignSplit { .. } => "design.split",
            Self::DesignCat { .. } => "design.cat",
            Self::DesignExport { .. } => "design.export",
            Self::DesignTarget { .. } => "design.target",
            Self::DesignHistory { .. } => "design.history",
            Self::DesignGrantRecord { .. } => "design.grant_record",
            Self::DesignSources { .. } => "design.sources",
            Self::DesignState { .. } => "design.state",
            Self::DesignSpans { .. } => "design.spans",
            Self::DesignThreads { .. } => "design.threads",
            Self::DesignThreadStart { .. } => "design.thread_start",
            Self::DesignThreadReply { .. } => "design.thread_reply",
            Self::DesignThreadResolve { .. } => "design.thread_resolve",
            Self::DesignApproveSelection { .. } => "design.approve_selection",
            Self::DesignApply { .. } => "design.apply",
            Self::DesignEdit { .. } => "design.edit",
            Self::DesignSpan { .. } => "design.span",
            Self::DesignApprove { .. } => "design.approve",
            Self::DesignApproveChange { .. } => "design.approve_change",
            Self::DesignApproveChanges { .. } => "design.approve_changes",
            Self::DesignSendBack { .. } => "design.send_back",
            Self::DesignRequestChanges { .. } => "design.request_changes",
            Self::DesignUndoChange { .. } => "design.undo_change",
            Self::DesignStage { .. } => "design.stage",
            Self::DesignPlanCreate { .. } => "design.plan_create",
            Self::DesignPlanStep { .. } => "design.plan_step",
            Self::DesignPlanSplitStep { .. } => "design.plan_split_step",
            Self::DesignPlan { .. } => "design.plan",
            Self::DesignPlans { .. } => "design.plans",
            Self::DesignPrompt { .. } => "design.prompt",
            Self::DesignPromptRecord { .. } => "design.prompt_record",
            Self::DesignPrompts { .. } => "design.prompts",
            Self::DesignPromptOf { .. } => "design.prompt_of",
            Self::TimelineSessions {} => "timeline.sessions",
            Self::TimelineSession { .. } => "timeline.session",
            Self::TimelineTask { .. } => "timeline.task",
            Self::TimelinePlan { .. } => "timeline.plan",
            Self::TraceTask { .. } => "trace.task",
            Self::TraceSession { .. } => "trace.session",
            Self::TraceReport { .. } => "trace.report",
            Self::TraceStatus {} => "trace.status",
            Self::SessionSummary { .. } => "session.summary",
            Self::WorkFloor(_) => "work.floor",
            Self::StagingRetire(_) => "staging.retire",
            Self::StagingHistory(_) => "staging.history",
            Self::DesignCompact { .. } => "design.compact",
            Self::DesignRetire { .. } => "design.retire",
            Self::DesignRestore { .. } => "design.restore",
            Self::AttestMint { .. } => "attest.mint",
            Self::AttestPark { .. } => "attest.park",
            Self::AttestRelease { .. } => "attest.release",
            Self::AttestActive { .. } => "attest.active",
            Self::SessionPulse { .. } => "session.pulse",
            Self::AttestMayEdit { .. } => "attest.may_edit",
            Self::TaskClaims { .. } => "task.claims",
            Self::TaskReclaim { .. } => "task.reclaim",
            Self::KbHealth {} => "kb.health",
            Self::TaskStaging { .. } => "task.staging",
            Self::TaskUnplanned { .. } => "task.unplanned",
            Self::TaskBoard { .. } => "task.board",
            Self::QueueShow { .. } => "queue.show",
            Self::QueuePrompt { .. } => "queue.prompt",
            Self::QueuePropose { .. } => "queue.propose",
            Self::QueueAccept { .. } => "queue.accept",
            Self::QueueReject { .. } => "queue.reject",
            Self::QueuePin { .. } => "queue.pin",
            Self::QueueUnpin { .. } => "queue.unpin",
            Self::QueueMove { .. } => "queue.move",
            Self::OnboardStatus { .. } => "onboard.status",
            Self::ItemShow { .. } => "item.show",
            Self::ItemRm { .. } => "item.rm",
            Self::KbRelated { .. } => "kb.related",
            Self::KbBlobs { .. } => "kb.blobs",
            Self::KbBlob { .. } => "kb.blob",
            Self::InvRead(_) => "inv.read",
            Self::InvWrite(_) => "inv.write",
            Self::KbHistory { .. } => "kb.history",
            Self::NsList { .. } => "ns.list",
            Self::NsMv { .. } => "ns.mv",
            Self::NsStep { .. } => "ns.step",
            Self::KbContext { .. } => "kb.context",
            Self::ViewList {} => "view.list",
            Self::ViewRun { .. } => "view.run",
            Self::TaskPrFacts { .. } => "task.pr_facts",
            Self::TaskOpenInRepo { .. } => "task.open_in_repo",
            Self::TaskPrRecord { .. } => "task.pr_record",
            Self::TaskPrAbsent { .. } => "task.pr_absent",
            Self::TaskCloseMerged { .. } => "task.close_merged",
            Self::ExecRequest(_) => "exec.request",
            Self::ExecStatus { .. } => "exec.status",
            Self::ExecList { .. } => "exec.list",
            Self::ExecDescribe { .. } => "exec.describe",
            Self::ExecFollow { .. } => "exec.follow",
            Self::ExecInboxTake { .. } => "exec.inbox.take",
            Self::ExecInboxAck { .. } => "exec.inbox.ack",
            Self::ExecInboxDue { .. } => "exec.inbox.due",
            Self::ExecInboxClaim { .. } => "exec.inbox.claim",
            Self::ExecInboxReport { .. } => "exec.inbox.report",
            Self::ExecBegin { .. } => "exec.begin",
            Self::ExecDecline { .. } => "exec.decline",
            Self::ExecWithdraw { .. } => "exec.withdraw",
            Self::ExecChainRequest(_) => "exec.chain.request",
            Self::ExecChainStatus { .. } => "exec.chain.status",
            Self::ExecChainList { .. } => "exec.chain.list",
            Self::ExecChainApprove { .. } => "exec.chain.approve",
            Self::ExecChainDecline { .. } => "exec.chain.decline",
            Self::ExecChainWithdraw { .. } => "exec.chain.withdraw",
            Self::ExecChainStop { .. } => "exec.chain.stop",
            Self::ExecRefuse { .. } => "exec.refuse",
            Self::ExecFinish { .. } => "exec.finish",
            Self::ExecOutput { .. } => "exec.output",
            Self::StagingLand(_) => "staging.land",
            Self::StagingCiState { .. } => "staging.ci.state",
            Self::StagingCiPoll { .. } => "staging.ci.poll",
            Self::CiWatch { .. } => "ci.watch",
            Self::CiState { .. } => "ci.state",
            Self::ExecLandDue { .. } => "exec.land.due",
            Self::ExecLandClaim { .. } => "exec.land.claim",
            Self::RepoProtect { .. } => "repo.protect",
            Self::RepoScrub { .. } => "repo.scrub",
            Self::RepoLandProfile { .. } => "repo.land_profile",
            Self::RepoForge { .. } => "repo.forge",
            Self::RepoForgeShow { .. } => "repo.forge.show",
            Self::CheckRecord(_) => "check.record",
            Self::CheckBegin(_) => "check.begin",
            Self::CheckFinish(_) => "check.finish",
            Self::CheckShow { .. } => "check.show",
            Self::CheckReuse { .. } => "check.reuse",
            Self::CheckWaive { .. } => "check.waive",
        }
    }

    /// Whether this op is in the agent read set (`kb.*`, `task.ready`/`show`/`subtasks`/`why`, and the
    /// session verbs' reads `task.facts`/`by_branch`/`review_findings` and `repo.gate`) — the one
    /// place that says so. [`LocalBackend`] serves it on its reader and within its read budget, and
    /// `jkb serve` counts it against its read permits, from this answer; no dispatch arm chooses.
    ///
    /// **Not "every op that does not write".** The reader serves one call at a time, and what queues
    /// there is a client's reads — a grep over the whole knowledge base among them. The queue's and the
    /// notification hook's own reads (`mq.inspect`, `mq.tail`, `notify.open_sessions`, `session.list`) are short and
    /// latency-bound — a `SessionStart` sweep has 1 s — so they stay on the writer, which otherwise runs
    /// only writes (`ingest.text`, the longest, under the daemon's own small budget); classing them by "does not write" put the sweep behind a container's grep (stage-6.1 review).
    /// Exhaustive, so a new op must say. A write classed here fails against the daemon's `query_only`
    /// reader rather than writing somewhere unguarded (`every_op_is_served_on_the_connection_its_class_names`).
    ///
    /// [`Request::read_lane`] says which read lane serves it.
    #[must_use]
    pub const fn is_agent_read(&self) -> bool {
        self.read_lane().is_some()
    }

    /// How long this op may run before `jkb serve`'s op log says it ran over (`over_budget_ms`, and
    /// `jkb doctor`'s serve-load report): a soft budget, which stops nothing (a read's hard stop is
    /// its lane's [`ReadLane::time_budget`]). 1 s on the writer and the agent lane, 5 s on the heavy
    /// lanes (`session.summary`'s median ran 4.3 s on 2026-12-25), and none for `mq.poll`, which may
    /// be a long-poll whose time is waiting (whether it waits is the request's header, not its body).
    /// A per-op override is an arm here, added when an op proves it needs one.
    #[must_use]
    pub const fn budget(&self) -> Option<Duration> {
        match self {
            Self::MqPoll { .. } => None,
            _ => match self.read_lane() {
                Some(lane) if lane.is_heavy() => Some(Duration::from_secs(5)),
                _ => Some(Duration::from_secs(1)),
            },
        }
    }

    /// Which read lane serves this op: [`ReadLane::Summary`], [`ReadLane::Board`],
    /// [`ReadLane::History`] or [`ReadLane::Designs`] for the polling clients' whole-picture reads,
    /// one lane per heavy kind (`design.list` by its `review` flag),
    /// [`ReadLane::Agent`] for the rest of the agent read set ([`Request::is_agent_read`]), `None` for
    /// an op served on the writer — the one place that says so. [`LocalBackend`] serves each lane on its
    /// own connection under its own time budget, and `jkb serve` gives each its own permits.
    ///
    /// **The heavy lanes are classed by cost, not by "does not write".** Their ops cost what the
    /// database holds, not what they name, and their callers are polling clients (Code Factory's
    /// Sessions tab, its Work board, its timelines and traces): `session.summary` ran 9-28 s under a
    /// land run's load (`jkb serve` op log, 2026-12-24) and every agent read, and every token's
    /// admission, queued behind it on the one reader. On one shared batch connection a 22 s summary
    /// then held up the board and the timelines too, so each heavy kind has a lane of its own: a slow
    /// op delays only ops of its own kind. Fixed by name, not routed by recent run time, so the first
    /// slow run of an op cannot stall its neighbours while routing learns.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one arm per op, like `permission`
    pub const fn read_lane(&self) -> Option<ReadLane> {
        match self {
            // A take-over writes (the reclaims): served on the writer.
            Self::DesignPrompt { ask } if ask.takes_over() => None,
            Self::SessionSummary { .. } => Some(ReadLane::Summary),
            Self::TaskBoard { .. } => Some(ReadLane::Board),
            // The sidebar's review bars read every design's document; the plain listing does not.
            Self::DesignList { review: true, .. } => Some(ReadLane::Designs),
            Self::TimelineSessions {}
            | Self::TimelineSession { .. }
            | Self::TimelineTask { .. }
            | Self::TimelinePlan { .. }
            | Self::TraceTask { .. }
            | Self::TraceSession { .. }
            | Self::TraceReport { .. }
            | Self::TraceStatus {} => Some(ReadLane::History),
            // Not a heavy read: its full answer reads the open work alone, and a re-read of a quiet
            // floor is two indexed lookups. Served beside the agent reads, never behind a summary.
            Self::WorkFloor(_)
            | Self::KbAmbient { .. }
            | Self::KbQuery { .. }
            | Self::KbLs { .. }
            | Self::KbTree { .. }
            | Self::KbCat { .. }
            | Self::KbGrep { .. }
            | Self::KbSearch { .. }
            | Self::TaskReady { .. }
            | Self::TaskShow { .. }
            | Self::TaskSubtasks { .. }
            | Self::TaskWhy { .. }
            | Self::TaskFacts { .. }
            | Self::TaskByBranch { .. }
            | Self::TaskReviewFindings { .. }
            | Self::TaskClaims { .. }
            | Self::TaskStaging { .. }
            | Self::TaskUnplanned { .. }
            // A scan of every step's founding tasks: on the reader, never the writer thread.
            | Self::TaskSuggestStep { .. }
            | Self::QueueShow { .. }
            | Self::QueuePrompt { .. }
            | Self::OnboardStatus { .. }
            | Self::ItemShow { .. }
            | Self::KbRelated { .. }
            | Self::KbBlobs { .. }
            | Self::KbBlob { .. }
            | Self::KbHistory { .. }
            | Self::InvRead(_)
            | Self::TaskPrFacts { .. }
            | Self::TaskOpenInRepo { .. }
            | Self::NsList { .. }
            | Self::KbContext { .. }
            | Self::ViewList {}
            | Self::ViewRun { .. }
            | Self::RepoGate { .. }
            | Self::CheckShow { .. }
            | Self::CheckReuse { .. }
            | Self::SessionGateGet { .. }
            | Self::StagingCiState { .. }
            // The ledger's rows of one commit, and the poller's memory of its watch.
            | Self::CiState { .. }
            // The pin is one metadata read; the proposal is the host poller's `git config` read.
            | Self::RepoForgeShow { .. }
            | Self::RoleList { .. }
            | Self::RoleWhoami {}
            | Self::WorkflowShow { .. }
            | Self::WorkflowStrategies {}
            | Self::WorkflowApprovals { .. }
            | Self::WorkflowWaiting {}
            | Self::WorkflowGraph { .. }
            | Self::WorkflowRoles { .. }
            | Self::WorkflowAgents {}
            | Self::WorkflowAgent { .. }
            | Self::DesignList { .. }
            | Self::DesignCat { .. }
            | Self::DesignExport { .. }
            | Self::DesignState { .. }
            | Self::DesignSpans { .. }
            | Self::DesignThreads { .. }
            | Self::DesignPlan { .. }
            | Self::DesignPlans { .. }
            | Self::DesignPrompt { .. }
            | Self::DesignPrompts { .. }
            | Self::DesignPromptOf { .. }
            // A plain read of the request's own row and the items its argv names.
            | Self::ExecDescribe { .. }
            // A plain read of the request's own topic, with no group to touch.
            | Self::ExecFollow { .. }
            // Indexed reads of one task's topic, or the list of topics.
            | Self::BoardRead { .. }
            | Self::BoardTopics { .. }
            | Self::BoardCheck { .. } => Some(ReadLane::Agent),
            Self::MqTopicCreate { .. }
            | Self::MqSend { .. }
            | Self::MqGroupCreate { .. }
            | Self::MqPoll { .. }
            | Self::MqAck { .. }
            | Self::MqGroupDelete { .. }
            | Self::MqCompact { .. }
            | Self::MqInspect {}
            | Self::MqTail { .. }
            | Self::NotifyEvent { .. }
            | Self::NotifyOpenSessions {}
            | Self::NotifyGone { .. }
            | Self::SessionStarted { .. }
            | Self::SessionEnded { .. }
            | Self::SessionGone { .. }
            | Self::SessionGoneMany { .. }
            | Self::SessionList { .. }
            | Self::SessionObserve { .. }
            | Self::SessionRename { .. }
            | Self::SessionSend(_)
            | Self::SessionStrategy { .. }
            // Its read and its set both, on the writer: the set writes, and the read is short.
            | Self::SessionAutonomy { .. }
            | Self::SessionGateSet { .. }
            | Self::StagingCiPoll { .. }
            // Its one write clears the commit's settle.
            | Self::CiWatch { .. }
            | Self::SessionRole { .. }
            | Self::AttestMayEdit { .. }
            | Self::TaskAdd(_)
            | Self::TaskSet { .. }
            | Self::TaskEdit { .. }
            | Self::TaskTag { .. }
            | Self::TaskDepend { .. }
            | Self::TaskUndepend { .. }
            | Self::TaskPlace { .. }
            | Self::TaskMove { .. }
            // One write transaction, the dry run's included: it is the real run, rolled back.
            | Self::TaskMoveMany { .. }
            | Self::TaskUnplace { .. }
            | Self::TaskBind { .. }
            | Self::TaskClaim { .. }
            | Self::TaskRelease { .. }
            | Self::TaskDecline { .. }
            | Self::IngestText(_)
            | Self::TaskStart(_)
            | Self::TaskLandTarget { .. }
            // Its dry run too: one function plans and applies, so the two cannot disagree.
            | Self::StagingRetire(_)
            | Self::StagingHistory(_)
            | Self::TaskTake(_)
            | Self::TaskLocate { .. }
            | Self::TaskAbandon { .. }
            | Self::SessionState { .. }
            // The sweep's reads, short and on its clock, like `session.list`.
            | Self::RemovalList { .. }
            | Self::LeaseGet { .. }
            | Self::RemovalAdd { .. }
            | Self::RemovalArchived { .. }
            | Self::RemovalCancel { .. }
            | Self::RemovalCancelTask { .. }
            | Self::RemovalDrop { .. }
            | Self::LeaseTake { .. }
            | Self::LeaseRelease { .. }
            | Self::LeaseBreak { .. }
            | Self::TaskLand { .. }
            // Records nothing itself, but its admission can bind an attested subagent to the task.
            | Self::TaskLandCheck { .. }
            | Self::TaskLanded { .. }
            | Self::TaskReviewFile(_)
            | Self::TaskReviewRecord(_)
            | Self::TaskReviewWaive { .. }
            | Self::TaskRanOnHost { .. }
            | Self::RoleGrant { .. }
            | Self::RoleRevoke { .. }
            // Its admission writes the binding, so it is served on the writer.
            | Self::RoleBind { .. }
            | Self::BoardPost { .. }
            | Self::RoleMap { .. }
            | Self::RoleRotateContainer { .. }
            | Self::WorkflowFire { .. }
            | Self::WorkflowObserve { .. }
            | Self::WorkflowDeclare { .. }
            | Self::WorkflowRevisit { .. }
            | Self::WorkflowSet { .. }
            | Self::WorkflowDefine { .. }
            | Self::WorkflowAgentCopy { .. }
            | Self::WorkflowAgentSet { .. }
            // In memory, and a subagent's release also marks its run-request results due: the writer.
            // A mint and an `attest.active` record a subagent's activity when it changes.
            | Self::AttestMint { .. }
            | Self::AttestPark { .. }
            | Self::AttestRelease { .. }
            | Self::AttestActive { .. }
            // An observation write, one row a transcript.
            | Self::SessionPulse { .. }
            | Self::TaskReclaim { .. }
            // FTS5's integrity check is an `INSERT`, which the `query_only` reader refuses.
            | Self::KbHealth {}
            | Self::ItemRm { .. }
            | Self::InvWrite(_)
            | Self::TaskPrRecord { .. }
            | Self::TaskPrAbsent { .. }
            | Self::TaskCloseMerged { .. }
            | Self::NsMv { .. }
            | Self::NsStep { .. }
            | Self::DesignCreate { .. }
            | Self::DesignMove { .. }
            | Self::DesignSplit { .. }
            | Self::DesignThreadStart { .. }
            | Self::DesignThreadReply { .. }
            | Self::DesignThreadResolve { .. }
            | Self::DesignApproveSelection { .. }
            | Self::DesignApply { .. }
            | Self::DesignEdit { .. }
            | Self::DesignSpan { .. }
            | Self::DesignApprove { .. }
            | Self::DesignApproveChange { .. }
            | Self::DesignApproveChanges { .. }
            | Self::DesignSendBack { .. }
            | Self::DesignRequestChanges { .. }
            | Self::DesignUndoChange { .. }
            | Self::DesignStage { .. }
            | Self::DesignPlanCreate { .. }
            | Self::DesignPlanStep { .. }
            // One write transaction, the dry run's included: it is the real run, rolled back.
            | Self::DesignPlanSplitStep { .. }
            | Self::DesignPromptRecord { .. }
            | Self::DesignTarget { .. }
            | Self::DesignHistory { .. }
            | Self::DesignGrantRecord { .. }
            | Self::DesignSources { .. }
            | Self::DesignCompact { .. }
            | Self::DesignRetire { .. }
            | Self::DesignRestore { .. }
            // Every exec op settles expiries in its own transaction, the reads too, so all are
            // served on the writer.
            | Self::ExecRequest(_)
            | Self::ExecStatus { .. }
            | Self::ExecList { .. }
            // A read first, and a write only when something is due — on the writer, since it may
            // write, and the hook that sends it must not wait behind a long read.
            | Self::ExecInboxTake { .. }
            | Self::ExecInboxAck { .. }
            // The forwarder's sweep settles expiries; its claim and report write.
            | Self::ExecInboxDue { .. }
            | Self::ExecInboxClaim { .. }
            | Self::ExecInboxReport { .. }
            | Self::ExecBegin { .. }
            | Self::ExecDecline { .. }
            | Self::ExecWithdraw { .. }
            | Self::ExecChainRequest(_)
            | Self::ExecChainStatus { .. }
            | Self::ExecChainList { .. }
            | Self::ExecChainApprove { .. }
            | Self::ExecChainDecline { .. }
            | Self::ExecChainWithdraw { .. }
            | Self::ExecChainStop { .. }
            | Self::ExecRefuse { .. }
            | Self::ExecFinish { .. }
            | Self::QueuePropose { .. }
            | Self::QueueAccept { .. }
            | Self::QueueReject { .. }
            | Self::QueuePin { .. }
            | Self::QueueUnpin { .. }
            | Self::QueueMove { .. }
            | Self::ExecOutput { .. }
            // A landing is a run-request row, and its ops settle expiries as every exec op does.
            | Self::StagingLand(_)
            | Self::ExecLandDue { .. }
            | Self::ExecLandClaim { .. }
            | Self::RepoProtect { .. }
            | Self::RepoScrub { .. }
            | Self::RepoLandProfile { .. }
            | Self::RepoForge { .. }
            | Self::CheckRecord(_)
            | Self::CheckBegin(_)
            | Self::CheckFinish(_)
            | Self::CheckWaive { .. } => None,
        }
    }

    /// Whether this op changes anything — the database, or the daemon's own state (its tickets) — so
    /// that running it twice is not the same as running it once. The one place that says so: a
    /// `jkb serve` client keys, and may resend, only an op that mutates
    /// (`jkb_daemon::client::RemoteBackend`); a resent read needs no record of its first answer, and
    /// its answer (up to a read's whole budget) would only crowd the writes' out of the daemon's.
    ///
    /// The agent read set ([`Request::is_agent_read`]) does not mutate — the daemon serves it on a
    /// `query_only` connection — and neither do the reads it leaves on the writer, named here. Not RBAC's
    /// `Read` class: its `Hook` class mixes the queue's and the hooks' reads with their writes.
    /// `mq.poll` records the poll, so it mutates. A new op outside the read set counts as mutating
    /// until it is named here: keying a read only costs a recorded answer, while not keying a write
    /// could apply it twice.
    #[must_use]
    pub const fn mutates(&self) -> bool {
        !self.is_agent_read()
            && !matches!(
                self,
                Self::MqInspect {}
                    | Self::MqTail { .. }
                    | Self::NotifyOpenSessions {}
                    | Self::SessionList { .. }
                    | Self::SessionState { .. }
                    | Self::RemovalList { .. }
                    | Self::LeaseGet { .. }
                    // An FTS5 integrity check: an `INSERT` that changes nothing.
                    | Self::KbHealth {}
                    // The real moves, rolled back.
                    | Self::TaskMoveMany { dry_run: true, .. }
                    // The real split, rolled back.
                    | Self::DesignPlanSplitStep { dry_run: true, .. }
                    // Reads that expire what came due: twice is the same as once.
                    | Self::ExecStatus { .. }
                    | Self::ExecList { .. }
                    | Self::ExecChainStatus { .. }
                    | Self::ExecChainList { .. }
                    | Self::ExecInboxDue { .. }
            )
    }
}

/// The answer to a [`Request`]. Serialized with a `"result"` tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    /// A topic or group create: whether it was new.
    Created {
        /// `false` when it already existed.
        created: bool,
    },
    /// A group delete: whether there was such a group.
    GroupDeleted {
        /// `false` when there was none (already gone, or never made).
        deleted: bool,
    },
    /// A send: the assigned seq.
    Sent {
        /// The seq.
        seq: i64,
    },
    /// A poll or tail.
    Messages {
        /// In seq order.
        messages: Vec<Message>,
    },
    /// An ack: the position afterwards.
    Position {
        /// The committed position.
        position: i64,
    },
    /// A compaction.
    Compacted {
        /// Topics compacted.
        topics_compacted: usize,
        /// Topics skipped (compacted recently).
        topics_skipped: usize,
        /// Messages reaped.
        messages_reaped: usize,
        /// Groups removed.
        groups_removed: usize,
    },
    /// An inspect.
    Topics {
        /// By name.
        topics: Vec<Topic>,
    },
    /// A `notify.event` or `notify.gone`: what the notification machine did.
    Notified {
        /// The session's state afterwards (`absent`, `awaiting_tool`, `awaiting_user`).
        state: String,
        /// Whether a transition fired.
        moved: bool,
        /// The plan carried out, in order (`post`, `withdraw`, `remember`, `forget`).
        effects: Vec<String>,
        /// Why nothing moved, when something refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refusal: Option<String>,
        /// Messages sent — none when `claude/notify` has no consumer group.
        sent: usize,
    },
    /// A `notify.open_sessions`.
    Sessions {
        /// By session.
        sessions: Vec<NotifySession>,
    },
    /// A `session.started`.
    SessionStart {
        /// The session's state before: `unknown`, `live` (a compaction, or another process holds
        /// it too) or `ended` (a revival).
        was: String,
    },
    /// A `session.ended`.
    SessionEnd {
        /// `recorded`, or `already_ended` (the first reason stands).
        outcome: String,
    },
    /// A `session.gone`.
    SessionGone {
        /// Whether the process's hold was ended by it.
        ended: bool,
    },
    /// A `session.gone_many`.
    SessionGoneMany {
        /// Whether each row's hold was ended by it, in the order the rows were sent.
        ended: Vec<bool>,
    },
    /// A `session.list` page.
    ClaudeSessions {
        /// In the order asked for, at most `jkb_core::claude_session::LIST_CAP`.
        sessions: Vec<ClaudeSession>,
        /// Where the next page starts — opaque, to be sent back as `after`; absent when this page is the
        /// last.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<String>,
    },
    /// A `kb.ambient`.
    Ambient {
        /// The mount's namespace, or `None` outside every mount.
        namespace: Option<String>,
    },
    /// A `kb.query` or `task.ready` listing.
    Items {
        /// In the query's order.
        items: Vec<kb::ItemRow>,
        /// Cut short at the read's budget ([`kb::Budget`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A `kb.query` with `count`.
    Count {
        /// How many matched.
        count: usize,
    },
    /// A `kb.ls`.
    Listing {
        /// Depth-first.
        rows: Vec<kb::ListRow>,
        /// Cut short at the read's budget ([`kb::Budget`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A `kb.tree`.
    Tree {
        /// The top level.
        nodes: Vec<kb::TreeNode>,
        /// Cut short, at the read's budget ([`kb::Budget`]) or the node cap.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        /// Cut at [`kb::MAX_TREE_NODES`] — a cut no backend lifts, unlike the budget's.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        at_node_cap: bool,
    },
    /// A `task.subtasks`.
    Children {
        /// In containment order.
        children: Vec<kb::Child>,
        /// Cut short at the read's budget ([`kb::Budget`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A `kb.cat`.
    Content {
        /// The text; empty when the item has none.
        content: String,
    },
    /// A `kb.grep`.
    GrepHits {
        /// The answer.
        #[serde(flatten)]
        answer: kb::GrepAnswer,
    },
    /// A `kb.search`.
    SearchHits {
        /// Best first.
        hits: Vec<kb::SearchHit>,
        /// Cut short at the read's budget ([`kb::Budget`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        /// Orphan vector rows the scan dropped rather than return; absent (and so zero, from a
        /// server that predates it) when none were.
        #[serde(default, skip_serializing_if = "kb::OrphanVectors::is_clean")]
        orphan_vectors: kb::OrphanVectors,
    },
    /// A write that answers with nothing but its success (`task.set`, `edit`, `tag`, `depend`,
    /// `undepend`, `place`, `bind`).
    Applied {},
    /// A `board.post`: what was written.
    BoardPosted {
        /// The post.
        posted: jkb_core::message_board::Posted,
    },
    /// A `board.read`.
    BoardRead {
        /// The topic, with the channels and posts the read kept.
        board: jkb_core::message_board::BoardView,
    },
    /// A `board.topics`.
    BoardTopics {
        /// The topics.
        topics: Vec<jkb_core::message_board::TopicSummary>,
    },
    /// A `board.check`.
    BoardChecked {
        /// Whether the condition holds, where the deliberation stands, and the posts since.
        checked: jkb_core::message_board::Checked,
    },
    /// An `attest.may_edit`.
    MayEdit {
        /// The answer.
        may: rbac::MayEdit,
    },
    /// A `task.add`.
    Added {
        /// The task created.
        #[serde(flatten)]
        added: tasks::Added,
    },
    /// A `task.move`.
    TaskMoved {
        /// What it did.
        #[serde(flatten)]
        moved: tasks::Moved,
    },
    /// A `task.move_many`.
    TasksMoved {
        /// What the moves did, or with `dry_run` would do.
        #[serde(flatten)]
        moved: tasks::MovedMany,
    },
    /// A `task.suggest_step`.
    StepsSuggested {
        /// The best-matching steps, best first: never a full one.
        steps: Vec<tasks::SuggestedStep>,
        /// The best-matching steps already at the open-task cap, best first (at most 3): what
        /// names the milestone to add a sprint to. Empty from a daemon older than the field.
        #[serde(default)]
        full: Vec<tasks::SuggestedStep>,
    },
    /// A `task.unplace`.
    Unplaced {
        /// Mirror placements removed.
        removed: usize,
    },
    /// A `task.claim`.
    Claimed {
        /// The answer.
        #[serde(flatten)]
        claimed: tasks::Claimed,
    },
    /// `session.send`: what was sent, and the request carrying it.
    SessionSent {
        /// The send.
        sent: send::SendAnswer,
    },
    /// `task.decline`: whether the task was declined (`false`: it was not sent to this session).
    Declined {
        /// Whether it was.
        declined: bool,
    },
    /// A `task.release`.
    Released {
        /// Whether the owner held the claim and it was dropped.
        released: bool,
    },
    /// A `task.why`.
    History {
        /// Oldest first.
        entries: Vec<tasks::HistoryEntry>,
        /// Cut short at the read's budget ([`kb::Budget`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A `task.edit`.
    Edited {
        /// The task's content is written back to a file by the host's sync.
        file_backed: bool,
    },
    /// A `task.add` that created nothing: outside any repo, `backlog` needs the user's assent to use
    /// the global backlog. Ask, and send the request again with `global_backlog`.
    NeedsGlobalBacklogAssent {},
    /// An `ingest.text`.
    Ingested {
        /// What was stored.
        #[serde(flatten)]
        ingested: ingest::Ingested,
    },
    /// A `task.facts`.
    TaskState {
        /// The task as the session verbs see it.
        #[serde(flatten)]
        state: sessions::TaskState,
    },
    /// A `task.by_branch`.
    BranchTasks {
        /// By branch.
        tasks: std::collections::BTreeMap<String, Vec<sessions::BranchTask>>,
    },
    /// A `task.land_target`: the task, its land target now, and the one before.
    LandTargetSet(land::LandTargetSet),
    /// A `task.start` or `task.take`.
    Taken {
        /// `false` when the claim changed hands since the caller read it; nothing was written.
        taken: bool,
    },
    /// A `task.abandon`.
    Abandoned {
        /// What it did.
        #[serde(flatten)]
        abandoned: sessions::Abandoned,
    },
    /// A `repo.gate`.
    Gate {
        /// The stored command, if any.
        gate: Option<String>,
    },
    /// A `session.state`.
    SessionIs {
        /// The state — a closed set, so a state a newer daemon adds fails to decode rather than reading
        /// as some other one.
        state: SessionStateIs,
    },
    /// An `exec.request`.
    ExecRequested {
        /// The request — the existing one when folded.
        request: exec::ExecView,
        /// An identical pending request from the same session already existed, and this is it.
        folded: bool,
    },
    /// An `exec.status`, `exec.decline`, `exec.withdraw`, `exec.refuse` or `exec.finish`: the request
    /// now.
    ExecRequest {
        /// The request.
        request: exec::ExecView,
    },
    /// An `exec.begin`.
    ExecBegun {
        /// `running`, or `refused` (the pin differed) or `expired` (it came due): what the begin did.
        begun: String,
        /// The request now.
        request: exec::ExecView,
    },
    /// An `exec.chain.request`.
    ExecChainRequested {
        /// The chain — the existing one when folded.
        chain: exec::chain::ChainView,
        /// An identical pending chain from the same session already existed, and this is it.
        folded: bool,
    },
    /// An `exec.chain.status`, `.approve`, `.decline`, `.withdraw` or `.stop`: the chain now.
    ExecChain {
        /// The chain.
        chain: exec::chain::ChainView,
    },
    /// An `exec.chain.list` page.
    ExecChains {
        /// The chains.
        chains: Vec<exec::chain::ChainView>,
        /// Continue after this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<i64>,
    },
    /// An `exec.list` page.
    ExecRequests {
        /// The requests, oldest first.
        requests: Vec<exec::ExecView>,
        /// Continue after this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<i64>,
    },
    /// An `exec.inbox.take`.
    ExecInboxTaken {
        /// One message per result handed over, oldest first ([`jkb_core::exec::delivery_text`]).
        lines: Vec<String>,
        /// The requests those messages report (`exec-<n>`), in the same order: what the hook
        /// acknowledges with `exec.inbox.ack` once it has printed them.
        #[serde(default)]
        ids: Vec<String>,
        /// The session's requests still pending or running, when asked for.
        open: Vec<exec::OpenRequest>,
    },
    /// An `exec.inbox.ack`.
    ExecInboxAcked {
        /// How many were delivered by it — fewer than asked when a lease had lapsed.
        count: usize,
    },
    /// An `exec.inbox.due`.
    ExecInboxDue {
        /// The requests due (`exec-<n>`), oldest first.
        ids: Vec<String>,
    },
    /// An `exec.inbox.claim` this caller won.
    ExecInboxClaimed {
        /// The message to post ([`jkb_core::exec::delivery_text`]).
        text: String,
        /// Where to post it, newest process first.
        targets: Vec<exec::InboxTarget>,
    },
    /// An `exec.inbox.report`.
    ExecInboxReported {
        /// `false` when the claim had lapsed and another deliverer took the row.
        reported: bool,
    },
    /// An `exec.output`.
    ExecOutputSent {
        /// The chunk's seq on the request's topic; absent when the topic was full and the chunk was
        /// dropped (the row's tail and the log are the record, and a follower sees the gap).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
        /// Its 0-based number.
        n: i64,
    },
    /// A `check.record` or a `check.finish`: the run's id (an existing CI job's, when it was
    /// already recorded).
    CheckRecorded {
        /// The run.
        id: i64,
    },
    /// A `check.begin`: the single-use finish key that fills this run's allocated row, and nothing
    /// else. Kept in the memory of the process that began the run — never printed, put in the
    /// environment or handed to the check command; written only into the run's drop file when its
    /// post fails, for `jkb serve` to collect.
    CheckBegun {
        /// The finish key (`c_<run id>_<secret>`).
        token: String,
    },
    /// A `check.show`, newest first.
    CheckRuns {
        /// The finished runs.
        runs: Vec<jkb_types::check::CheckRun>,
        /// The rows `check.begin` allocated that hold no result yet: running, or abandoned. Absent
        /// from an older daemon's answer.
        #[serde(default)]
        unfinished: Vec<jkb_types::check::UnfinishedRun>,
    },
    /// A `check.reuse`.
    CheckReuse {
        /// The verdict.
        reuse: jkb_types::check::Reuse,
    },
    /// A `check.waive`: the run as it is now.
    CheckWaived {
        /// The run.
        run: Box<jkb_types::check::CheckRun>,
    },
    /// A `repo.protect`: the branches the repository protects now.
    RepoProtected {
        /// The repo key.
        repo: String,
        /// Its protected branches, beyond the default trunks every repository has.
        protected: Vec<String>,
    },
    /// A `repo.scrub`: whether the repository's landings are scanned now.
    RepoScrubbed {
        /// The repo key.
        repo: String,
        /// The setting.
        on: bool,
    },
    /// A `repo.land_profile`: what the repository stores now.
    RepoLandProfiled {
        /// The repo key.
        repo: String,
        /// Its land profile, or `None`: no profile stored, which is `jkb`'s own queue.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<jkb_types::exec::land::LandProfile>,
        /// Why the stored profile does not parse, when it does not (a landing is then refused).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
        /// Its stored gate, which a `command` profile runs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gate: Option<String>,
    },
    /// A `repo.forge` or `repo.forge.show`: the pin as it stands, and what `origin` proposes.
    RepoForge {
        /// The repo key.
        repo: String,
        /// The operator's pin, or `None`: no forge pinned.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pin: Option<ci_poll::ForgePin>,
        /// What the host checkout's `origin` proposes (`github:<owner>/<name>`): shown as "proposed
        /// from origin, not confirmed", and never used.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<String>,
        /// Why there is no proposal, when the host could not read one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal_error: Option<String>,
        /// The repository's forge moves, oldest first: pull request numbers recorded at or before
        /// each one's transition are an earlier repository's, and no lookup uses them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        epochs: Vec<ci_poll::ForgeEpochView>,
        /// A stored epoch does not parse, so every recorded pull request number is retired.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        epochs_malformed: bool,
    },
    /// A `removal.add`.
    RemovalAdded {
        /// The new record.
        id: i64,
    },
    /// A `removal.list` page.
    Removals {
        /// Oldest first.
        records: Vec<removals::RemovalRecord>,
        /// Where the next page starts, to be sent back as `after`; absent on the last page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<i64>,
    },
    /// A `removal.archived`, `removal.drop`, `lease.take` or `lease.release`: whether it changed
    /// anything. `false` is an answer — the record or the lease was not as the caller read it.
    Changed {
        /// Whether it did.
        changed: bool,
    },
    /// A `removal.cancel` or `removal.cancel_task`.
    RemovalsCancelled {
        /// What it did.
        #[serde(flatten)]
        cancelled: removals::Cancelled,
    },
    /// A `task.land` or `task.landed`.
    Landing {
        /// What it did.
        #[serde(flatten)]
        landing: sessions::Landing,
    },
    /// A `task.review_findings`.
    ReviewFindings {
        /// What the reviews hold.
        #[serde(flatten)]
        findings: sessions::ReviewFindings,
    },
    /// A `lease.get`.
    Lease {
        /// The lease, if anyone holds it.
        lease: Option<removals::LeaseHeld>,
    },
    /// A `lease.break`.
    LeaseBroken {
        /// The holder it displaced, if any.
        holder: Option<String>,
    },
    /// A `task.review_file`.
    ReviewFiled {
        /// What it filed.
        #[serde(flatten)]
        filed: review::Filed,
    },
    /// A `task.review_record`.
    ReviewRecorded {
        /// What it recorded.
        #[serde(flatten)]
        recording: review::Recording,
    },
    /// A `task.claims` page.
    Claims {
        /// The held claims.
        claims: Vec<claims::Claim>,
        /// The next page's cursor, when there is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<i64>,
    },
    /// A `task.reclaim`.
    Reclaimed {
        /// What it freed.
        #[serde(flatten)]
        reclaimed: claims::Reclaimed,
    },
    /// A `kb.health`.
    Health {
        /// What it found.
        #[serde(flatten)]
        health: health::Health,
    },
    /// An `onboard.status`.
    Onboarding {
        /// The repo's onboarding state, the store half.
        status: jkb_core::onboard::OnboardStatus,
    },
    /// A `task.unplanned`.
    Unplanned {
        /// The tasks, by repo.
        #[serde(flatten)]
        list: tasks::UnplannedList,
    },
    /// A `task.board`.
    Board {
        /// The board.
        board: Box<tasks::Board>,
    },
    /// One work queue: `queue.show` naming one, and every `queue.*` write.
    Queue {
        /// The queue as it reads now.
        queue: Box<queue::QueueView>,
    },
    /// Every work queue: `queue.show` naming none.
    Queues {
        /// The global queue and each repo's.
        #[serde(flatten)]
        queues: Box<queue::Queues>,
    },
    /// A `queue.prompt`.
    QueuePrompt {
        /// The ranking prompt.
        prompt: String,
    },
    /// A `task.staging`.
    StagingTasks {
        /// The tasks.
        tasks: Vec<staging::StagingTask>,
        /// Cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// An `item.show`.
    Item {
        /// The item.
        item: Box<items::ItemInfo>,
    },
    /// An `item.rm`.
    ItemRemoved {
        /// What went.
        #[serde(flatten)]
        removed: items::Removed,
    },
    /// A `kb.related`.
    Related {
        /// The items reached.
        rows: Vec<items::RelatedRow>,
        /// Cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        /// The walk stopped at [`items::MAX_RELATED_NODES`], which is the same everywhere.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        at_node_cap: bool,
    },
    /// A `kb.blobs`.
    Blobs {
        /// The blobs.
        blobs: Vec<items::BlobRow>,
        /// Cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A `kb.blob`.
    Blob {
        /// The blob's full hash.
        hash: String,
        /// Its text.
        text: String,
    },
    /// A `kb.history`.
    Versions {
        /// The file's journal uri.
        uri: String,
        /// Its versions, newest first.
        versions: Vec<items::Version>,
        /// Cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// An `inv.read` or `inv.write`.
    Inv {
        /// What it answered.
        answer: inv::InvAnswer,
        /// Cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A `task.pr_facts`.
    PrFacts {
        /// The facts.
        #[serde(flatten)]
        facts: prs::PrFacts,
    },
    /// A `task.open_in_repo`.
    Uids {
        /// The tasks.
        uids: Vec<String>,
        /// Cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A `kb.context`.
    Context {
        /// The chunks.
        chunks: Vec<kb::ContextLine>,
        /// Cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A `view.list`.
    Views {
        /// The views.
        views: Vec<kb::View>,
        /// Cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// An `ns.list`.
    Namespaces {
        /// The paths.
        paths: Vec<String>,
        /// Cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// An `ns.mv`.
    Moved {
        /// How many namespaces moved.
        count: usize,
    },
    /// An `ns.step`: the step the namespace was mapped to before.
    Mapped {
        /// The previous mapping, if any.
        before: Option<String>,
    },
    /// A `task.close_merged`.
    Closed {
        /// Why it was held, if it was.
        refusal: Option<String>,
    },
    /// A `task.show`.
    Task {
        /// The task.
        task: Box<kb::TaskDetail>,
        /// Its subtasks were cut short at the read's budget.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A `task.land_check` the caller passed: `task.land` with that payload would be admitted.
    /// A refusal is an error, like every other refused op.
    LandAdmitted {},
    /// A `role.grant` or `role.rotate_container`: the grant, and its token — answered this once.
    Granted {
        /// The grant.
        grant: rbac::GrantInfo,
        /// Its token.
        token: String,
    },
    /// A `role.revoke`.
    Revoked {
        /// How many grants it revoked (the grant and what it minted).
        count: usize,
    },
    /// A `role.list`.
    Grants {
        /// The listing.
        listing: rbac::GrantListing,
    },
    /// A `role.whoami`.
    WhoAmI {
        /// The caller.
        whoami: rbac::WhoAmI,
    },
    /// A `workflow.show`.
    Workflow {
        /// The task's workflow.
        workflow: Box<rbac::WorkflowView>,
    },
    /// A `workflow.fire` or `workflow.observe`.
    WorkflowMoved {
        /// What happened.
        outcome: rbac::WorkflowMove,
    },
    /// A `workflow.strategies`.
    Strategies {
        /// Presets, then definitions.
        strategies: Vec<rbac::StrategyInfo>,
        /// What a task with nothing pinned runs.
        default: String,
        /// The operator decisions a design may declare it touches, each with what it means
        /// ([`jkb_core::workflow::decisions::DECLARABLE`]): the app keeps no list of its own. Empty
        /// from a daemon that predates them.
        #[serde(default)]
        operator_kinds: Vec<rbac::OperatorKind>,
    },
    /// A `workflow.approvals`.
    Approvals {
        /// Newest first.
        approvals: Vec<jkb_core::workflow::approvals::Approval>,
    },
    /// A `workflow.waiting`.
    Waiting {
        /// Newest submission first.
        designs: Vec<jkb_core::workflow::approvals::WaitingDesign>,
    },
    /// A `workflow.revisit`.
    Revisited {
        /// What it did.
        revisited: jkb_core::workflow::approvals::Revisited,
    },
    /// A `workflow.define`.
    Defined {
        /// The new version.
        version: i64,
    },
    /// A `workflow.graph`.
    WorkflowGraph {
        /// The machines.
        graph: Box<workflows::GraphView>,
    },
    /// A `workflow.roles`.
    WorkflowRoles {
        /// Every role, under the strategy.
        roles: Box<workflows::RolesView>,
    },
    /// A `workflow.agents`.
    WorkflowAgents {
        /// Every template, as the one in effect.
        agents: Vec<workflows::AgentView>,
        /// Every role a template may act as, as stored ([`workflows::role_names`]).
        #[serde(default)]
        roles: Vec<String>,
        /// Every agent set, with its sentence ([`workflows::agent_sets`]); empty from a daemon that
        /// predates the field.
        #[serde(default)]
        agent_sets: Vec<workflows::AgentSetView>,
    },
    /// A `workflow.agent`, `workflow.agent_copy` or `workflow.agent_set`.
    WorkflowAgent {
        /// The template.
        agent: Box<workflows::AgentView>,
        /// Its prompt filled in, when values were given.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rendered: Option<String>,
        /// Whether anything was written (a copy always writes; an edit that changes nothing does
        /// not). `false` for a read.
        #[serde(default)]
        wrote: bool,
    },
    /// An `attest.mint`.
    Ticket {
        /// The ticket.
        token: String,
    },
    /// An `attest.release`, or an `attest.park`.
    TicketsReleased {
        /// How many were released (or parked).
        count: usize,
    },
    /// An `attest.active`.
    Active {
        /// Whether it changed what jkb knows of the subagent (its first sign, its first since its
        /// latest end, or a new type); otherwise nothing was written.
        recorded: bool,
    },
    /// A `design.list`.
    Designs {
        /// The designs, by uid.
        designs: Vec<designs::Design>,
    },
    /// A `design.create`.
    DesignCreated {
        /// The new design.
        design: designs::Design,
    },
    /// A `design.export`.
    DesignExports {
        /// The rendered designs, by uid.
        exports: Vec<designs::Export>,
    },
    /// A `design.split`.
    DesignSplit {
        /// What it made.
        split: designs::Split,
    },
    /// A `design.grant_record`.
    RecordGranted {
        /// The design.
        design: String,
        /// The task.
        task: String,
        /// `false` when the task already held the grant: nothing was written.
        granted: bool,
    },
    /// A `design.target`, `design.history`, `design.sources` or `design.move`: the design after it.
    DesignMeta {
        /// The design.
        design: designs::Design,
    },
    /// A `design.cat`.
    DesignText {
        /// The design at its current version.
        design: Box<designs::DesignDoc>,
    },
    /// A `design.state`.
    DesignUpdate {
        /// What the peer lacks, as one Yjs v1 update, base64.
        update: String,
        /// The version it brings the peer to.
        version: String,
        /// That version's seq.
        seq: i64,
        /// How many of its changes were approved by their own author and wait for someone else's
        /// approval. 0 from an older daemon.
        #[serde(default)]
        self_approved: usize,
    },
    /// A `design.spans`.
    DesignSpans {
        /// The spans, in text order.
        spans: Vec<designs::Span>,
    },
    /// A `design.thread_start`, `design.thread_reply` or `design.thread_resolve`: the thread after it.
    DesignThread {
        /// The thread.
        thread: Box<designs::Thread>,
    },
    /// A `design.threads`.
    DesignThreadList {
        /// The threads, in text order.
        threads: Vec<designs::Thread>,
        /// The version their offsets are into.
        version: String,
    },
    /// A `design.apply`, `design.edit` or `design.span`.
    DesignWritten {
        /// What it did.
        written: designs::Written,
    },
    /// A `design.approve_change`, `design.approve_changes` or `design.send_back`.
    DesignSettled {
        /// What it did.
        settled: designs::Settled,
    },
    /// A `design.request_changes` or `design.undo_change`.
    DesignPushed {
        /// What it did.
        pushed: designs::Pushed,
    },
    /// A `design.approve` or `design.stage`.
    DesignSpan {
        /// The span after it.
        span: Box<designs::Span>,
        /// What went wrong after the write without undoing it: an approval that stands, whose
        /// pending `jkb design approve` requests could not be declined.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        warnings: Vec<String>,
    },
    /// A `design.prompt` for *Discuss*.
    DesignPrompt {
        /// The prompt and what it was built from.
        prompt: Box<designs::Prompt>,
    },
    /// A `design.prompt` for *Play* (a plan or a task).
    DesignWorkPrompt {
        /// The prompt and what it was built from.
        prompt: Box<designs::plans::WorkPrompt>,
    },
    /// A `design.prompt` for *New prompt*.
    DesignNewPrompt {
        /// The prompt and what it was built from.
        prompt: Box<designs::prompts::NewPrompt>,
    },
    /// A `design.prompt_record`.
    DesignPromptRecorded {
        /// The prompt as recorded.
        prompt: Box<designs::prompts::DesignPrompt>,
        /// Whether anything was written — and so announced on the design's topic. A session
        /// recorded again from where it already was writes nothing.
        wrote: bool,
    },
    /// A `design.prompts`.
    DesignPrompts {
        /// The design, when asked by design.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uid: Option<String>,
        /// The repo, when asked by repo.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        /// Its prompts, newest first.
        prompts: Vec<designs::prompts::DesignPrompt>,
    },
    /// A `design.prompt_of`.
    DesignPromptOf {
        /// The session asked about.
        session: String,
        /// The prompt it was recorded with; absent when no launch recorded it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<Box<designs::prompts::DesignPrompt>>,
    },
    /// A `timeline.sessions`.
    TimelineSessions {
        /// The sessions and the unattributed claims.
        overview: Box<jkb_core::timeline::Overview>,
    },
    /// A `timeline.session`.
    TimelineSession {
        /// The session's timeline page.
        timeline: Box<jkb_core::timeline::SessionTimeline>,
    },
    /// A `timeline.task`.
    TimelineTask {
        /// The task's timeline page and its strategy's graph.
        task: Box<timeline::TaskView>,
    },
    /// A `timeline.plan`.
    TimelinePlan {
        /// The plan's change points.
        plan: Box<jkb_core::timeline::PlanTimeline>,
    },
    /// A `trace.task` or `trace.session`.
    Trace {
        /// The trace.
        trace: Box<jkb_core::trace::Trace>,
    },
    /// A `trace.report`.
    TraceReport {
        /// The report.
        report: Box<jkb_core::trace::Report>,
    },
    /// A `trace.status`.
    TraceStatus {
        /// The running agents and pending run requests.
        status: Box<jkb_core::trace::status::AgentsNow>,
    },
    /// A `session.pulse`.
    Pulsed {
        /// How many transcripts' readings were stored.
        stored: usize,
    },
    /// A `staging.retire`.
    StagingRetired {
        /// What was done, or would be.
        retired: staging::Retired,
    },
    /// A `staging.history`.
    StagingHistoryRecorded {
        /// How many branches' answers changed, and so were written.
        changed: usize,
    },
    /// A `work.floor`.
    WorkFloor {
        /// The floor, or that it is unchanged.
        floor: jkb_core::work_floor::FloorAnswer,
    },
    /// A `session.summary`.
    SessionSummaries {
        /// Each session, in the order asked (or by id, for every live one).
        sessions: Vec<jkb_core::timeline::SessionCard>,
    },
    /// A `session.gate.get` or `session.gate.set`: the session's landing gate.
    SessionGate {
        /// The session id.
        session: String,
        /// Its gate.
        gate: jkb_types::SessionGate,
    },
    /// A `staging.ci.state`.
    StagingCi {
        /// The state.
        state: Box<jkb_core::staging::CiState>,
    },
    /// A `ci.watch`: the credential that reads this commit's `ci.state` and nothing else — kept in
    /// the memory of the process that asked, never printed or written — and the watch's times.
    CiWatching {
        /// The watch credential (`w_…`).
        credential: String,
        /// When this open's clear of the settle committed (ms, the poller's clock): a green is
        /// accepted only from a poll and a settle later than this.
        opened_at: u64,
        /// When the watch's episode ends (ms). Nothing extends it.
        expires_at: u64,
    },
    /// A `ci.state`.
    CiCommit {
        /// The commit's CI.
        state: Box<ci_poll::CommitCi>,
    },
    /// A `session.strategy`: the session's strategy and scope now (for a preview, before the choice),
    /// and what it widens (or, for a preview, would widen).
    SessionStrategy {
        /// The session's strategy: a name, or `None` for the app default.
        strategy: Option<String>,
        /// The repositories it applies in; empty for the app default, and for a choice that grants
        /// nothing.
        #[serde(default)]
        repos: Vec<String>,
        /// When it was set; `None` for the app default.
        #[serde(default)]
        set_at: Option<String>,
        /// Whether it was written (`false` for a preview).
        applied: bool,
        /// The tasks it widens, each with who acts at its phase now and under the grant.
        widens: Vec<timeline::StrategyWiden>,
        /// Every repository jkb knows (`repos/<key>`), by key: what a scope may name, for a picker.
        #[serde(default)]
        known: Vec<String>,
    },
    /// A `session.autonomy`: where the session's "work autonomously" toggle stands now.
    SessionAutonomy {
        /// The session.
        session: String,
        /// Where it stands.
        watch: jkb_core::autonomy::Watch,
    },
    /// An `exec.describe`.
    ExecDescribed {
        /// What the request's argv names.
        description: Box<exec::ExecDescription>,
    },
    /// A `design.plan`, `design.plan_create`, `design.plan_step` or `design.plan_split_step`.
    DesignPlan {
        /// The plan after it.
        plan: Box<designs::plans::Plan>,
    },
    /// A `design.plans`.
    DesignPlans {
        /// The design's plans and one-off tasks.
        list: Box<designs::plans::PlanList>,
    },
    /// A `design.compact`.
    DesignCompacted {
        /// The snapshot covers every update through this seq.
        through: i64,
        /// How many update rows it replaced.
        removed: usize,
    },
}

impl Response {
    /// Whether this answer was cut short at its read's budget ([`kb::Budget`]) or, for a tree, its
    /// node cap — asked once by a client rather than remembered in each place it takes one apart.
    /// Exhaustive, so a new answer that can be cut must say.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one arm per answer, like `Request::permission`
    pub const fn truncated(&self) -> bool {
        match self {
            Self::Items { truncated, .. }
            | Self::Listing { truncated, .. }
            | Self::Tree { truncated, .. }
            | Self::Children { truncated, .. }
            | Self::SearchHits { truncated, .. }
            | Self::Task { truncated, .. }
            | Self::StagingTasks { truncated, .. }
            | Self::Inv { truncated, .. }
            | Self::Namespaces { truncated, .. }
            | Self::Context { truncated, .. }
            | Self::Views { truncated, .. }
            | Self::Uids { truncated, .. }
            | Self::Related { truncated, .. }
            | Self::Blobs { truncated, .. }
            | Self::Versions { truncated, .. }
            | Self::History { truncated, .. } => *truncated,
            Self::GrepHits { answer } => answer.truncated,
            // Capped per repo, and each repo's count says how many there are in all.
            Self::Unplanned { .. }
            | Self::Board { .. }
            | Self::Queue { .. }
            | Self::Queues { .. }
            | Self::QueuePrompt { .. }
            | Self::Onboarding { .. }
            | Self::Created { .. }
            | Self::Sent { .. }
            | Self::Messages { .. }
            | Self::Position { .. }
            | Self::Compacted { .. }
            | Self::Topics { .. }
            | Self::Notified { .. }
            | Self::Sessions { .. }
            | Self::SessionStart { .. }
            | Self::SessionEnd { .. }
            | Self::SessionGone { .. }
            | Self::SessionGoneMany { .. }
            | Self::ClaudeSessions { .. }
            | Self::Ambient { .. }
            | Self::Count { .. }
            | Self::Content { .. }
            | Self::Applied {}
            | Self::Added { .. }
            | Self::TaskMoved { .. }
            | Self::TasksMoved { .. }
            | Self::StepsSuggested { .. }
            | Self::Unplaced { .. }
            | Self::Claimed { .. }
            | Self::Released { .. }
            | Self::SessionSent { .. }
            | Self::Declined { .. }
            | Self::Edited { .. }
            | Self::Ingested { .. }
            | Self::TaskState { .. }
            | Self::BranchTasks { .. }
            | Self::LandTargetSet(_)
            | Self::StagingRetired { .. }
            | Self::StagingHistoryRecorded { .. }
            | Self::Pulsed { .. }
            | Self::Taken { .. }
            | Self::Abandoned { .. }
            | Self::Gate { .. }
            | Self::SessionIs { .. }
            | Self::RemovalAdded { .. }
            | Self::Removals { .. }
            | Self::Changed { .. }
            | Self::RemovalsCancelled { .. }
            | Self::Landing { .. }
            | Self::ReviewFindings { .. }
            | Self::ReviewFiled { .. }
            | Self::ReviewRecorded { .. }
            | Self::Reclaimed { .. }
            | Self::Health { .. }
            | Self::Claims { .. }
            | Self::PrFacts { .. }
            | Self::Closed { .. }
            | Self::Moved { .. }
            | Self::Mapped { .. }
            | Self::Item { .. }
            | Self::ItemRemoved { .. }
            | Self::Blob { .. }
            | Self::Lease { .. }
            | Self::LeaseBroken { .. }
            | Self::LandAdmitted {}
            | Self::Granted { .. }
            | Self::Revoked { .. }
            | Self::Grants { .. }
            | Self::WhoAmI { .. }
            | Self::Workflow { .. }
            | Self::WorkflowMoved { .. }
            | Self::Strategies { .. }
            | Self::Approvals { .. }
            | Self::Waiting { .. }
            | Self::Revisited { .. }
            | Self::Defined { .. }
            | Self::WorkflowGraph { .. }
            | Self::WorkflowRoles { .. }
            | Self::WorkflowAgents { .. }
            | Self::WorkflowAgent { .. }
            | Self::Ticket { .. }
            | Self::TicketsReleased { .. }
            | Self::Active { .. }
            | Self::MayEdit { .. }
            | Self::Designs { .. }
            | Self::DesignCreated { .. }
            | Self::DesignSplit { .. }
            | Self::DesignExports { .. }
            | Self::DesignMeta { .. }
            | Self::RecordGranted { .. }
            | Self::DesignText { .. }
            | Self::DesignUpdate { .. }
            | Self::DesignSpans { .. }
            | Self::DesignThread { .. }
            | Self::DesignThreadList { .. }
            | Self::DesignWritten { .. }
            | Self::DesignSettled { .. }
            | Self::DesignPushed { .. }
            | Self::DesignSpan { .. }
            | Self::DesignPrompt { .. }
            | Self::DesignWorkPrompt { .. }
            | Self::DesignNewPrompt { .. }
            | Self::DesignPromptRecorded { .. }
            | Self::DesignPrompts { .. }
            | Self::DesignPromptOf { .. }
            | Self::TimelineSessions { .. }
            | Self::TimelineSession { .. }
            | Self::TimelineTask { .. }
            | Self::TimelinePlan { .. }
            | Self::Trace { .. }
            | Self::TraceReport { .. }
            | Self::TraceStatus { .. }
            | Self::SessionSummaries { .. }
            | Self::WorkFloor { .. }
            | Self::SessionStrategy { .. }
            | Self::SessionAutonomy { .. }
            | Self::ExecDescribed { .. }
            | Self::DesignPlan { .. }
            | Self::DesignPlans { .. }
            | Self::DesignCompacted { .. }
            | Self::GroupDeleted { .. }
            | Self::NeedsGlobalBacklogAssent {}
            // One task's topic: a deliberation's few posts, each at most 64 KiB.
            | Self::BoardPosted { .. }
            | Self::BoardRead { .. }
            | Self::BoardTopics { .. }
            | Self::BoardChecked { .. }
            // A page with a `next` is a page, not a cut answer.
            | Self::ExecRequested { .. }
            | Self::ExecRequest { .. }
            | Self::ExecChainRequested { .. }
            | Self::ExecChain { .. }
            | Self::ExecChains { .. }
            | Self::ExecBegun { .. }
            | Self::ExecRequests { .. }
            | Self::ExecInboxTaken { .. }
            | Self::ExecInboxAcked { .. }
            | Self::ExecInboxDue { .. }
            | Self::ExecInboxClaimed { .. }
            | Self::ExecInboxReported { .. }
            | Self::ExecOutputSent { .. }
            | Self::RepoProtected { .. }
            | Self::RepoScrubbed { .. }
            | Self::RepoLandProfiled { .. }
            | Self::RepoForge { .. }
            | Self::CheckRecorded { .. }
            | Self::CheckBegun { .. }
            | Self::CheckRuns { .. }
            | Self::CheckReuse { .. }
            | Self::SessionGate { .. }
            | Self::StagingCi { .. }
            | Self::CiWatching { .. }
            | Self::CiCommit { .. }
            | Self::CheckWaived { .. } => false,
        }
    }

    /// Whether this answer reports a message put on a topic, so a daemon holding long-polls wakes
    /// them. Asked of what was DONE, not of the request's type: most `notify.event`s — every tool
    /// call from every session with nothing on screen — send nothing, and waking every subscriber for
    /// each made them all re-poll for no message. Exhaustive, so a new answer that can carry a send
    /// must say so; one the daemon did not announce is delivered only by its slower `data_version`
    /// floor.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one arm per answer, like `Request::permission`
    pub const fn announces_a_send(&self) -> bool {
        match self {
            // An approval or a staging is announced on its design's topic (`kind = "span"`); an
            // approval that already held writes nothing, and costs subscribers one spare poll. A
            // split stores updates to the design and each child, each announced on its topic.
            Self::Sent { .. }
            | Self::DesignSpan { .. }
            | Self::DesignSplit { .. }
            | Self::DesignThread { .. }
            // A run request's moves are announced on `exec/<n>`; every exec op may also expire
            // requests that came due, each announced on its own topic.
            | Self::ExecRequested { .. }
            | Self::ExecRequest { .. }
            | Self::ExecChainRequested { .. }
            | Self::ExecChain { .. }
            | Self::ExecChains { .. }
            | Self::ExecBegun { .. }
            | Self::ExecRequests { .. }
            | Self::ExecOutputSent { .. }
            // A post emits its `board.posted` wake-up on the `board` topic (best-effort: when the
            // queue refused it, subscribers spend one spare poll).
            | Self::BoardPosted { .. } => true,
            // A take that handed something over settled expiries first, which announces them; one that
            // found nothing — every tool call of every idle session — wrote nothing.
            Self::ExecInboxTaken { lines, .. } => !lines.is_empty(),
            // A sweep settled expiries first, which announces each; one that found nothing due — every
            // idle minute of every forwarder — is not announced, and an expiry it settled that is not
            // due for its sockets reaches subscribers by the daemon's `data_version` floor.
            Self::ExecInboxDue { ids } => !ids.is_empty(),
            Self::Notified { sent, .. } => *sent > 0,
            // Every stored design update is announced on `design/<uid>` (D53.4).
            Self::DesignWritten { written } => written.seq.is_some(),
            // An approval announces each span it moved; a send-back stores an update.
            Self::DesignSettled { settled } => !settled.already,
            // A thread started, and an undo's text write, are each announced on the design's topic.
            Self::DesignPushed { pushed } => !pushed.already,
            Self::DesignCreated { design } => design.seq > 0,
            // A recorded prompt is announced on its design's topic (D53.6), when it wrote.
            Self::DesignPromptRecorded { wrote, .. } => *wrote,
            Self::RepoProtected { .. }
            | Self::RepoScrubbed { .. }
            | Self::RepoLandProfiled { .. }
            | Self::RepoForge { .. }
            | Self::CheckRecorded { .. }
            | Self::CheckBegun { .. }
            | Self::CheckRuns { .. }
            | Self::CheckReuse { .. }
            | Self::CheckWaived { .. }
            | Self::SessionGate { .. }
            | Self::StagingCi { .. }
            | Self::CiWatching { .. }
            | Self::CiCommit { .. }
            | Self::Created { .. }
            | Self::ExecInboxAcked { .. }
            | Self::ExecInboxClaimed { .. }
            | Self::ExecInboxReported { .. }
            | Self::GroupDeleted { .. }
            | Self::Messages { .. }
            | Self::Position { .. }
            | Self::Compacted { .. }
            | Self::Topics { .. }
            | Self::Sessions { .. }
            | Self::SessionStart { .. }
            | Self::SessionEnd { .. }
            | Self::SessionGone { .. }
            | Self::SessionGoneMany { .. }
            | Self::ClaudeSessions { .. }
            | Self::Ambient { .. }
            | Self::Items { .. }
            | Self::Count { .. }
            | Self::Listing { .. }
            | Self::Tree { .. }
            | Self::Children { .. }
            | Self::Content { .. }
            | Self::GrepHits { .. }
            | Self::SearchHits { .. }
            | Self::Task { .. }
            | Self::StagingTasks { .. }
            | Self::Unplanned { .. }
            | Self::Board { .. }
            | Self::Queue { .. }
            | Self::Queues { .. }
            | Self::QueuePrompt { .. }
            | Self::Onboarding { .. }
            | Self::Related { .. }
            | Self::Blobs { .. }
            | Self::Versions { .. }
            | Self::Applied {}
            | Self::Added { .. }
            | Self::TaskMoved { .. }
            | Self::TasksMoved { .. }
            | Self::StepsSuggested { .. }
            | Self::Unplaced { .. }
            | Self::Claimed { .. }
            | Self::Released { .. }
            | Self::SessionSent { .. }
            | Self::Declined { .. }
            | Self::History { .. }
            | Self::Edited { .. }
            | Self::Ingested { .. }
            | Self::TaskState { .. }
            | Self::BranchTasks { .. }
            | Self::LandTargetSet(_)
            | Self::StagingRetired { .. }
            | Self::StagingHistoryRecorded { .. }
            | Self::Pulsed { .. }
            | Self::Taken { .. }
            | Self::Abandoned { .. }
            | Self::Gate { .. }
            | Self::SessionIs { .. }
            | Self::RemovalAdded { .. }
            | Self::Removals { .. }
            | Self::Changed { .. }
            | Self::RemovalsCancelled { .. }
            | Self::Landing { .. }
            | Self::ReviewFindings { .. }
            | Self::ReviewFiled { .. }
            | Self::ReviewRecorded { .. }
            | Self::Reclaimed { .. }
            | Self::Health { .. }
            | Self::Claims { .. }
            | Self::PrFacts { .. }
            | Self::Uids { .. }
            | Self::Closed { .. }
            | Self::Context { .. }
            | Self::Views { .. }
            | Self::Namespaces { .. }
            | Self::Moved { .. }
            | Self::Mapped { .. }
            | Self::Inv { .. }
            | Self::Item { .. }
            | Self::ItemRemoved { .. }
            | Self::Blob { .. }
            | Self::Lease { .. }
            | Self::LeaseBroken { .. }
            | Self::LandAdmitted {}
            | Self::Granted { .. }
            | Self::Revoked { .. }
            | Self::Grants { .. }
            | Self::WhoAmI { .. }
            | Self::Workflow { .. }
            | Self::WorkflowMoved { .. }
            | Self::Strategies { .. }
            | Self::Approvals { .. }
            | Self::Waiting { .. }
            | Self::Revisited { .. }
            | Self::Defined { .. }
            | Self::WorkflowGraph { .. }
            | Self::WorkflowRoles { .. }
            | Self::WorkflowAgents { .. }
            | Self::WorkflowAgent { .. }
            | Self::Ticket { .. }
            | Self::TicketsReleased { .. }
            | Self::Active { .. }
            | Self::MayEdit { .. }
            | Self::Designs { .. }
            | Self::DesignExports { .. }
            | Self::DesignMeta { .. }
            | Self::RecordGranted { .. }
            | Self::DesignText { .. }
            | Self::DesignUpdate { .. }
            | Self::DesignSpans { .. }
            | Self::DesignThreadList { .. }
            | Self::DesignPrompt { .. }
            | Self::DesignWorkPrompt { .. }
            | Self::DesignNewPrompt { .. }
            | Self::DesignPrompts { .. }
            | Self::DesignPromptOf { .. }
            | Self::TimelineSessions { .. }
            | Self::TimelineSession { .. }
            | Self::TimelineTask { .. }
            | Self::TimelinePlan { .. }
            | Self::Trace { .. }
            | Self::TraceReport { .. }
            | Self::TraceStatus { .. }
            | Self::SessionSummaries { .. }
            | Self::WorkFloor { .. }
            | Self::SessionStrategy { .. }
            | Self::SessionAutonomy { .. }
            | Self::ExecDescribed { .. }
            | Self::DesignPlan { .. }
            | Self::DesignPlans { .. }
            | Self::DesignCompacted { .. }
            | Self::NeedsGlobalBacklogAssent {}
            | Self::BoardRead { .. }
            | Self::BoardTopics { .. }
            | Self::BoardChecked { .. } => false,
        }
    }
}

impl From<notify::Applied> for Response {
    fn from(a: notify::Applied) -> Self {
        Self::Notified {
            state: a.state.as_str().to_owned(),
            moved: a.moved,
            effects: a.effects.iter().map(|e| e.as_str().to_owned()).collect(),
            refusal: a.refusal,
            sent: a.sent,
        }
    }
}

/// Declares an enum as written, attributes and all, plus its `ALL`: every variant in declaration
/// order, taken from the declaration itself so the list cannot miss one. [`ErrorCode`]'s, which
/// jkb-cli's `ui_wire` writes into the ui's generated module with serde's spelling of each.
macro_rules! enum_with_all {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident, )+
        }
    ) => {
        $(#[$meta])*
        pub enum $name {
            $( $(#[$vmeta])* $variant, )+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[ $( Self::$variant, )+ ];
        }
    };
}

enum_with_all! {
/// A stable error code, so a client in another process — or another version — can branch on it
/// without parsing a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorCode {
    /// No such topic.
    NoSuchTopic,
    /// A topic exists with a different spec.
    TopicConflict,
    /// No such group (never created, or removed after idling).
    NoSuchGroup,
    /// The topic is full and nothing may be reaped.
    QueueFull,
    /// Something over its size limit.
    TooLarge,
    /// A name, key, payload or spec value that is not allowed.
    Invalid,
    /// An ack past the newest message.
    AckBeyondEnd,
    /// A stored message whose payload does not parse; `seq` names it.
    CorruptPayload,
    /// The request itself could not be read.
    BadRequest,
    /// The database was locked by another writer for longer than the busy timeout, or the daemon is
    /// at its concurrency limit. Transient: retry.
    Busy,
    /// Served over HTTP without a valid bearer token (`jkb serve`).
    Unauthorized,
    /// The database has been migrated past what the serving `jkb` knows; rebuild the host's `jkb`.
    SchemaNewer,
    /// The daemon could not be reached (client-side: refused, timed out, or recently unreachable).
    Unavailable,
    /// The thing a read names does not exist (an item uid, say).
    NotFound,
    /// A request this backend does not serve in this form (a search route that embeds text, on a
    /// backend with no embedder).
    Unsupported,
    /// A write this backend's clients may not make: one that would have the host's sync write a file
    /// outside the directories they may cause host writes in ([`tasks::FileRoots`]).
    Forbidden,
    /// A write made against a read that no longer holds (a `task.edit` replace whose `expected`
    /// body is not the current one). Nothing was written: re-read, and apply the edit again.
    Stale,
    /// Work that is already in flight: a `design.prompt` that would start tasks somebody is working
    /// on, or that a live session holds ([`designs::InFlight`] says which, and who).
    InFlight,
    /// A task filed or moved under a plan step (a sprint) already at its open-task cap with no reason
    /// given ([`jkb_core::plan::SPRINT_OPEN_CAP`]). Nothing was written: file it under the
    /// sprint it belongs to (`task.suggest_step` lists the best matches), add a sprint to the
    /// milestone (`design.plan_step`, `design.plan_split_step`), or give an over-cap reason.
    StepFull,
    /// A read that ran past its lane's time budget on `jkb serve` and was stopped
    /// ([`TimeBudgets`]). Nothing was changed. Not retried by the client: resending at once repeats
    /// the same long read.
    ReadTimeout,
    /// Anything else: a database or internal failure.
    Internal,
    /// A code this build does not know, from a newer peer. Clients treat it like `internal`.
    #[serde(other)]
    Unknown,
}
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct ApiError {
    /// What kind of failure.
    pub code: ErrorCode,
    /// A human-readable account.
    pub message: String,
    /// The message concerned, for [`ErrorCode::CorruptPayload`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    /// Which tasks are in flight and who is on them, for [`ErrorCode::InFlight`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight: Option<Box<designs::InFlight>>,
    /// Set by a remote client, never sent: an [`ErrorCode::Unavailable`] for a daemon that is DOWN
    /// rather than slow — no connection could be made, something other than jkb serve answered, or
    /// it was found so moments ago and is not being tried ([`ApiError::daemon_down()`]). Retrying
    /// within seconds reaches nothing, so a caller that backs off for a slow answer need not.
    #[serde(skip)]
    pub daemon_down: bool,
}

impl ApiError {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            seq: None,
            in_flight: None,
            daemon_down: false,
        }
    }

    /// An [`ErrorCode::Unavailable`] for a daemon that is down, not slow: its `daemon_down` field set.
    #[must_use]
    pub fn daemon_down(message: impl Into<String>) -> Self {
        Self {
            daemon_down: true,
            ..Self::new(ErrorCode::Unavailable, message)
        }
    }

    /// An error for a request that could not be parsed.
    #[must_use]
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::BadRequest, message)
    }

    /// An error with this code and message.
    #[must_use]
    pub fn with_code(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }
}

/// Run a write to the task `uid` in one transaction. Every task write op but `task.add` goes through
/// here.
fn task_write<T: Send + 'static>(
    db: &Db,
    actor: &str,
    uid: String,
    op: impl FnOnce(&rusqlite::Connection, &jkb_core::WriteMeta, &str) -> Result<T, ApiError>
        + Send
        + 'static,
) -> Result<T, ApiError> {
    db.write_txn_with(actor, move |c, m| op(c, m, &uid))
}

impl From<jkb_core::Error> for ApiError {
    fn from(e: jkb_core::Error) -> Self {
        let message = e.to_string();
        let code = match &e {
            // Exhaustive on purpose (QueueError is not `#[non_exhaustive]`): a new refusal must
            // choose its wire code here rather than reach clients as `internal`.
            jkb_core::Error::Queue(q) => match q {
                QueueError::NoSuchTopic(_) => ErrorCode::NoSuchTopic,
                QueueError::TopicConflict(_) => ErrorCode::TopicConflict,
                QueueError::NoSuchGroup { .. } => ErrorCode::NoSuchGroup,
                QueueError::QueueFull { .. } => ErrorCode::QueueFull,
                QueueError::TooLarge { .. } => ErrorCode::TooLarge,
                QueueError::Invalid { .. } => ErrorCode::Invalid,
                QueueError::AckBeyondEnd { .. } => ErrorCode::AckBeyondEnd,
                QueueError::Corrupt(_) => ErrorCode::Internal,
                QueueError::CorruptPayload { seq, .. } => {
                    return Self {
                        code: ErrorCode::CorruptPayload,
                        message,
                        seq: Some(*seq),
                        in_flight: None,
                        daemon_down: false,
                    }
                }
            },
            jkb_core::Error::SchemaNewer { .. } => ErrorCode::SchemaNewer,
            jkb_core::Error::Stale(_) => ErrorCode::Stale,
            jkb_core::Error::StepFull { .. } => ErrorCode::StepFull,
            jkb_core::Error::ReadTimeout { .. } => ErrorCode::ReadTimeout,
            jkb_core::Error::Types(jkb_types::Error::Validation(_)) => ErrorCode::Invalid,
            jkb_core::Error::Types(jkb_types::Error::NotFound(_)) => ErrorCode::NotFound,
            jkb_core::Error::Sqlite(rusqlite::Error::SqliteFailure(f, _))
                if matches!(
                    f.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) =>
            {
                ErrorCode::Busy
            }
            _ => ErrorCode::Internal,
        };
        Self::new(code, message)
    }
}

/// Where requests are served. `LocalBackend` in-process; a remote one (stage 3) over HTTP.
pub trait Backend {
    /// Serve one request.
    ///
    /// # Errors
    /// An [`ApiError`] describing why the request failed.
    fn call(&self, request: Request) -> Result<Response, ApiError>;

    /// Whether a `schema_newer` refusal from this backend can clear while the caller keeps running.
    /// A remote daemon is restarted on the newer jkb by `setup.sh`, so it can; in-process it cannot —
    /// this process's own code is what is too old, and only exiting lets its supervisor start the
    /// newer binary.
    fn schema_newer_clears(&self) -> bool {
        false
    }

    /// Whether this backend embeds text, so a search may take the vector and hybrid routes. `jkb serve`
    /// does not (tasks F5), so its client defaults to FTS.
    fn embeds(&self) -> bool {
        false
    }

    /// Whether this backend runs in the caller's own process, so a source's raw bytes may travel with
    /// its text ([`ingest::IngestAsk::raw`]).
    fn in_process(&self) -> bool {
        false
    }

    /// Serve `request` as the holder of `token` rather than as this backend's own caller — how a
    /// check run's end presents the record credential its begin was answered. A backend that cannot
    /// refuses; a remote client is built for the credential instead (`jkb-cli`'s `remote.rs`).
    ///
    /// # Errors
    /// [`ErrorCode::Unauthorized`] by default; otherwise the call's own.
    fn call_with_bearer(&self, token: &str, request: Request) -> Result<Response, ApiError> {
        let _ = (token, request);
        Err(ApiError::with_code(
            ErrorCode::Unauthorized,
            "this backend serves only its own caller",
        ))
    }
}

/// Serves requests against a [`Db`] in this process.
#[derive(Clone)]
pub struct LocalBackend {
    db: Db,
    /// Where the read set (`kb.*`, `task.ready`/`show`/`subtasks`) is served: `db` unless
    /// [`LocalBackend::with_reader`] gave it a connection of its own.
    reads: Db,
    /// Where the heavy lanes ([`ReadLane::Summary`], [`ReadLane::Board`], [`ReadLane::History`],
    /// [`ReadLane::Designs`]) are served: each on `reads` unless [`LocalBackend::with_lane`] gave it
    /// a connection of its own.
    summary: Option<Db>,
    board: Option<Db>,
    history: Option<Db>,
    designs: Option<Db>,
    /// How long one op on each lane may run before its read is stopped ([`TimeBudgets`]); unlimited
    /// unless [`LocalBackend::with_time_budgets`] set them.
    time_budgets: Option<TimeBudgets>,
    /// Where a token caller is resolved and authorized ([`LocalBackend::admit`]), and where `jkb
    /// serve` reads the grants and the schema version: `reads` unless [`LocalBackend::with_control`]
    /// gave it a connection of its own. No op is dispatched to it, so its queue holds only those
    /// short indexed reads.
    control: Option<Db>,
    /// What each read may answer with ([`kb::Budget`]); unlimited unless
    /// [`LocalBackend::with_read_budget`] set one.
    budget: kb::Budget,
    /// Where a task write may cause the host's sync to write files ([`tasks::FileRoots`]); anywhere
    /// unless [`LocalBackend::with_file_roots`] set them.
    file_roots: Option<tasks::FileRoots>,
    /// Who the changelog records as making this backend's writes.
    actor: &'static str,
    embedder: Option<Arc<dyn Embedder + Send + Sync>>,
    /// Who is asking (D52.3): the operator unless [`LocalBackend::with_caller`] named a token, which is
    /// resolved and authorized on every call ([`rbac`]).
    caller: rbac::Caller,
    /// The harness tickets this process minted — a daemon's, shared by every per-request backend.
    tickets: Option<rbac::SharedTickets>,
    /// The CI watch credentials this process minted — a daemon's, shared by every per-request
    /// backend; otherwise this backend's and its clones'.
    watch_credentials: rbac::SharedWatchCredentials,
    /// The host's CI poller, when `jkb serve` installed one ([`LocalBackend::with_ci_poll`]).
    ci_poll: Option<ci_poll::CiPollHook>,
    /// The host's landing scanner, when `jkb serve` installed one ([`LocalBackend::with_land_scan`]).
    land_scan: Option<scrub::LandScanHook>,
}

/// How far back a trace op reads the spool: as long as the spool keeps it.
const fn trace_window_ms() -> i64 {
    jkb_core::trace::spool::RETAIN_DAYS_DEFAULT as i64 * 86_400_000
}

/// The agent-trace spool the `trace.*` ops read: `$JKB_TRACE_DIR`, else `~/.jkb/logs/trace` under
/// this process's home. Read per call rather than held by the backend, which `jkb serve` keeps in an
/// enum whose variants must stay close in size.
fn default_trace_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("JKB_TRACE_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| jkb_core::trace::spool::dir_under(std::path::Path::new(&h)))
}

/// The spool over `[since, until]`; an empty one when there is none. Read on the caller's thread,
/// before the fold's `read_with`: the files need no connection, and reading up to a month of them on
/// the shared reader would hold every other agent's read behind this one.
fn trace_spool(since: i64, until: i64) -> jkb_core::trace::spool::Loaded {
    default_trace_dir()
        .map(|d| jkb_core::trace::spool::load(&d, since, until))
        .unwrap_or_default()
}

impl LocalBackend {
    /// A backend over `db`, with no embedder: `kb.search` serves only the FTS route. What `jkb serve`
    /// runs, so a client's search never makes the host call a model.
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self {
            reads: db.clone(),
            summary: None,
            board: None,
            history: None,
            designs: None,
            time_budgets: None,
            control: None,
            db,
            budget: kb::Budget::UNLIMITED,
            file_roots: None,
            actor: "api",
            embedder: None,
            caller: rbac::Caller::Operator,
            tickets: None,
            watch_credentials: Arc::default(),
            ci_poll: None,
            land_scan: None,
        }
    }

    /// The same backend, serving `caller` rather than the operator: every call resolves its token to
    /// a principal and is refused what that principal's role, scope and task strategy do not allow.
    #[must_use]
    pub fn with_caller(mut self, caller: rbac::Caller) -> Self {
        self.caller = caller;
        self
    }

    /// The same backend, minting and resolving harness tickets in `tickets` — one store per daemon,
    /// shared by every request's backend.
    #[must_use]
    pub fn with_tickets(mut self, tickets: rbac::SharedTickets) -> Self {
        self.tickets = Some(tickets);
        self
    }

    /// The same backend, holding CI watch credentials in `watches` — one store per daemon, shared
    /// by every request's backend, so a credential minted on one request reads on another.
    #[must_use]
    pub fn with_watch_credentials(mut self, watches: rbac::SharedWatchCredentials) -> Self {
        self.watch_credentials = watches;
        self
    }

    /// The ticket store, if this backend has one.
    #[must_use]
    pub fn tickets(&self) -> Option<&rbac::SharedTickets> {
        self.tickets.as_ref()
    }

    /// Resolve this backend's caller and admit `request`, binding an attested subagent to its task on
    /// its first task-targeted write. The operator is admitted without a read.
    ///
    /// **A design write, and a local check run's begin or record, default their task from the
    /// caller's binding** ([`Request::defaulted_task_slot`]), here and only here: a caller held to a
    /// task that names none writes for that task, so a designer or an implementer never has to
    /// remember `--task`, while an unbound coordinator must name one. Answers the request as
    /// admitted.
    fn admit(
        &self,
        request: Request,
    ) -> Result<(rbac::Principal, Option<NewBinding>, Request), ApiError> {
        if self.caller == rbac::Caller::Operator {
            let operator = rbac::Principal::operator();
            rbac::hold_record_credential(&operator, &request)?;
            return Ok((operator, None, request));
        }
        let caller = self.caller.clone();
        let tickets = self.tickets.clone();
        let watches = Arc::clone(&self.watch_credentials);
        let req = request;
        // On the control connection: a token's admission is a few indexed reads, and queued on the
        // agent reader it waited behind whatever read held it — so a fresh role token's first call
        // (an `attest.mint`) timed out behind a client's long read.
        let (principal, admit, request) = self.control().read_with(move |c| {
            let mut req = req;
            let p = rbac::resolve(c, &caller, tickets.as_deref(), Some(&watches))?;
            if let (Some(scope), Some(slot)) = (p.scope, req.defaulted_task_slot()) {
                if slot.is_none() {
                    *slot = jkb_core::item::get(c, scope)?.map(|m| m.uid);
                }
            }
            let admit = rbac::authorize(c, &p, &req)?;
            Ok::<_, ApiError>((p, admit, req))
        })?;
        if let rbac::Admit::BindThenRun {
            session,
            agent_id,
            task,
        } = admit
        {
            let (s, a) = (session.clone(), agent_id.clone());
            let bound = self.db.write_txn(self.actor, move |c, m| {
                jkb_core::roles::bind_agent(c, m, &s, &a, task)
            })?;
            let fresh = match bound {
                jkb_core::roles::Bound::Elsewhere(_) => {
                    return Err(ApiError::with_code(
                        ErrorCode::Forbidden,
                        format!(
                            "`{}` refused: {} is already working on another task, and a worker \
                             does not hop",
                            request.op(),
                            principal.label
                        ),
                    ));
                }
                jkb_core::roles::Bound::NotATask => {
                    return Err(ApiError::with_code(
                        ErrorCode::Forbidden,
                        format!(
                            "`{}` refused: {} binds to a task only, and this names a plan, step, \
                             design or other item — run `jkb role attach <task uid>` for the task it \
                             works on",
                            request.op(),
                            principal.label
                        ),
                    ));
                }
                jkb_core::roles::Bound::Now(_) => Some(NewBinding {
                    session,
                    agent_id,
                    task,
                }),
                jkb_core::roles::Bound::To(_) => None,
            };
            let mut p = principal;
            p.scope = Some(task);
            return Ok((p, fresh, request));
        }
        Ok((principal, None, request))
    }

    /// The same backend, bounding every read's answer to about `bytes` of JSON, cut short and marked
    /// `truncated` past it. What `jkb serve` sets: a client's request, not the CLI, decides what is
    /// asked.
    #[must_use]
    pub const fn with_read_budget(mut self, bytes: usize) -> Self {
        self.budget = kb::Budget::new(bytes);
        self
    }

    /// The same backend, serving the read set on `reader` — a [`Db::reader`] of the same database.
    /// `Db` runs every call on one thread, so without this a long read (a wide grep, a deep tree) held
    /// up every write behind it, the notification hook's 1 s round trip among them. The reader is
    /// `query_only`, so a read op cannot write through it either.
    #[must_use]
    pub fn with_reader(mut self, reader: Db) -> Self {
        self.reads = reader;
        self
    }

    /// The same backend, recording its writes in the changelog as made by `actor` — `cli` for the host
    /// CLI, `serve` for the daemon's clients, so the audit trail says whether a change came from this
    /// host's command line or through `jkb serve`.
    #[must_use]
    pub const fn with_actor(mut self, actor: &'static str) -> Self {
        self.actor = actor;
        self
    }

    /// The same backend, refusing task writes that would have the host's sync write a file outside
    /// `roots` ([`tasks::FileRoots`]). What `jkb serve` sets: its clients are the dev container, which
    /// sees only `~/repos` of the host.
    #[must_use]
    pub fn with_file_roots(mut self, roots: tasks::FileRoots) -> Self {
        self.file_roots = Some(roots);
        self
    }

    /// The handle the read set is served on — `db` itself unless [`LocalBackend::with_reader`] was
    /// given one.
    #[must_use]
    pub const fn reads(&self) -> &Db {
        &self.reads
    }

    /// The same backend, serving the heavy lane `lane` on `reader` — another [`Db::reader`] of the
    /// same database, so that kind of whole-picture read queues apart from the agent reads and from
    /// the other heavy kinds. [`ReadLane::Agent`]'s connection is [`LocalBackend::with_reader`]'s.
    #[must_use]
    pub fn with_lane(mut self, lane: ReadLane, reader: Db) -> Self {
        match lane {
            ReadLane::Agent => self.reads = reader,
            ReadLane::Summary => self.summary = Some(reader),
            ReadLane::Board => self.board = Some(reader),
            ReadLane::History => self.history = Some(reader),
            ReadLane::Designs => self.designs = Some(reader),
        }
        self
    }

    /// The handle `lane` is served on: [`LocalBackend::reads`] for [`ReadLane::Agent`], and for a
    /// heavy lane [`LocalBackend::with_lane`] gave no connection of its own.
    #[must_use]
    pub fn lane(&self, lane: ReadLane) -> &Db {
        let own = match lane {
            ReadLane::Agent => None,
            ReadLane::Summary => self.summary.as_ref(),
            ReadLane::Board => self.board.as_ref(),
            ReadLane::History => self.history.as_ref(),
            ReadLane::Designs => self.designs.as_ref(),
        };
        own.unwrap_or(&self.reads)
    }

    /// The same backend, stopping a read op that runs past its lane's budget in `budgets`, counted
    /// from dispatch, and answering it [`ErrorCode::ReadTimeout`] ([`jkb_core::activity::read_deadline`]).
    /// What `jkb serve` sets ([`TimeBudgets::SERVE`]); unset, as for the host CLI, a read runs as long
    /// as it takes. Only a [`Db::reader`]'s connection can be stopped, so an op served on the writer,
    /// or on an in-memory database, is never cut short.
    #[must_use]
    pub const fn with_time_budgets(mut self, budgets: TimeBudgets) -> Self {
        self.time_budgets = Some(budgets);
        self
    }

    /// The same backend, admitting token callers on `reader` — another [`Db::reader`] of the same
    /// database, which no op is dispatched to — so authentication never queues behind a client's
    /// read. `jkb serve` reads the grants and the schema version on it too.
    #[must_use]
    pub fn with_control(mut self, reader: Db) -> Self {
        self.control = Some(reader);
        self
    }

    /// The handle admission is read on — [`LocalBackend::reads`] unless
    /// [`LocalBackend::with_control`] gave it one.
    #[must_use]
    pub fn control(&self) -> &Db {
        self.control.as_ref().unwrap_or(&self.reads)
    }

    /// The same backend, with the host's CI poller: `staging.ci.state` reports what it learned,
    /// `staging.ci.poll` opens a watch on the branch's newest unverified post.
    #[must_use]
    pub fn with_ci_poll(mut self, hook: ci_poll::CiPollHook) -> Self {
        self.ci_poll = Some(hook);
        self
    }

    /// The same backend, with the host's landing scanner: `staging.land` of a repository the
    /// operator switched on (`repo.scrub`) is scanned before it is admitted ([`scrub`]).
    #[must_use]
    pub fn with_land_scan(mut self, hook: scrub::LandScanHook) -> Self {
        self.land_scan = Some(hook);
        self
    }

    /// The same backend, embedding search text with `embedder` for the vector and hybrid routes.
    #[must_use]
    pub fn with_embedder(mut self, embedder: Arc<dyn Embedder + Send + Sync>) -> Self {
        self.embedder = Some(embedder);
        self
    }
}

impl LocalBackend {
    /// `staging.land`'s advisory scan ([`scrub`]): nothing for a repository the operator has not
    /// switched on; otherwise the host's scanner over what the landing brings, refusing on a finding,
    /// on a scan that could not run, and when this backend has no scanner, so a repository that is
    /// switched on is never admitted unscanned.
    fn land_scan_admits(&self, db: &Db, ask: &land::LandAsk) -> Result<(), ApiError> {
        let r = ask.repo.clone();
        let (on, key) = db.read(move |c| {
            let key = jkb_core::protected::resolve_repo(c, &r)?;
            let on = jkb_core::land_scrub::get(c, key.as_str())?;
            Ok((on, key.as_str().to_owned()))
        })?;
        if !on {
            return Ok(());
        }
        let Some(hook) = &self.land_scan else {
            return Err(ApiError::with_code(
                ErrorCode::Forbidden,
                format!(
                    "no scanner here: staging.land for {key} is admitted by the host's jkb serve"
                ),
            ));
        };
        let scan = scrub::LandScanAsk {
            repo: key.clone(),
            head: ask.head.clone(),
            onto: ask.onto.clone(),
        };
        match hook.0.scan_landing(db, &scan) {
            Ok(scrub::ScanVerdict::Clean { .. }) => Ok(()),
            Ok(scrub::ScanVerdict::Findings { count, lines }) => Err(ApiError::with_code(
                ErrorCode::Forbidden,
                scrub::findings_refusal(count, &lines),
            )),
            Err(why) => Err(ApiError::with_code(
                ErrorCode::Forbidden,
                scrub::could_not_run(&key, &why),
            )),
        }
    }

    /// `repo`'s `branch`'s CI state, with what the poller (if any) knows of it.
    fn ci_state(
        &self,
        db: &Db,
        repo: String,
        branch: String,
    ) -> Result<jkb_core::staging::CiState, ApiError> {
        let poll = self.ci_poll.as_ref().map(|h| h.0.status(&repo, &branch));
        let mut state = db.read(move |c| jkb_core::staging::ci_state(c, &repo, &branch))?;
        if let Some(p) = poll {
            p.fill(&mut state);
        }
        Ok(state)
    }

    /// `repo.forge`'s answer: `pin`, and what the host checkout's `origin` proposes — read by the
    /// host's poller, the one place with the checkout; never used for anything but this display.
    fn forge_answer(
        &self,
        db: &Db,
        repo: String,
        pin: Option<&jkb_types::forge::PinnedForge>,
        epochs: jkb_core::repo_forge::Epochs,
    ) -> Response {
        let (proposal, proposal_error) = match &self.ci_poll {
            None => (
                None,
                Some("no host poller here to read the checkout's origin".to_owned()),
            ),
            Some(hook) => match hook.0.origin(db, &repo) {
                Ok(origin) => match jkb_core::repo_forge::proposal(origin.as_deref()) {
                    Some(id) => (Some(id.to_string()), None),
                    None if origin.is_none() => {
                        (None, Some("the checkout has no origin".to_owned()))
                    }
                    None => (
                        None,
                        Some("the checkout's origin is not on GitHub".to_owned()),
                    ),
                },
                Err(why) => (None, Some(why)),
            },
        };
        Response::RepoForge {
            repo,
            pin: pin.map(ci_poll::ForgePin::from),
            proposal,
            proposal_error,
            epochs: epochs.list.into_iter().map(Into::into).collect(),
            epochs_malformed: epochs.malformed,
        }
    }
}

/// `repo` as the knowledge base registers it ([`jkb_core::protected::resolve_repo`]): `JKB` and `jkb`
/// are one watch, one episode count, one credential and one ledger.
fn registered_key(db: &Db, repo: &str) -> Result<String, ApiError> {
    let r = repo.to_owned();
    Ok(db
        .read(move |c| jkb_core::protected::resolve_repo(c, &r))?
        .as_str()
        .to_owned())
}

/// Refuse a commit that is not 40 hex digits: a watch and its credential name one commit exactly.
fn check_commit(commit: &str) -> Result<(), ApiError> {
    if commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ApiError::with_code(
            ErrorCode::Invalid,
            format!("a CI watch names a full 40-digit commit, not `{commit}`"),
        ))
    }
}

/// A binding [`LocalBackend::admit`] made for the call it admitted — undone if that call fails.
struct NewBinding {
    session: String,
    agent_id: String,
    task: jkb_types::ItemId,
}

impl Backend for LocalBackend {
    fn embeds(&self) -> bool {
        self.embedder.is_some()
    }

    fn in_process(&self) -> bool {
        true
    }

    fn call_with_bearer(&self, token: &str, request: Request) -> Result<Response, ApiError> {
        self.clone()
            .with_caller(rbac::Caller::Token(token.to_owned()))
            .call(request)
    }

    fn call(&self, request: Request) -> Result<Response, ApiError> {
        // One call at a time per attested subagent, from admission to the undo below.
        let agent_lock = match (&self.caller, &self.tickets) {
            (rbac::Caller::Token(t), Some(tickets)) => tickets.agent_lock(t)?,
            _ => None,
        };
        let _serial = agent_lock
            .as_ref()
            .map(|m| m.lock())
            .transpose()
            .map_err(|_| ApiError::with_code(ErrorCode::Internal, "agent lock poisoned"))?;
        let (principal, bound, request) = self.admit(request)?;
        let out = self.dispatch(request, &principal);
        // A binding this call made is kept only if the op it was made for ran: a first op refused
        // for any other reason (outside the file roots, malformed) must not leave the worker bound
        // for good to a task it never worked on.
        if out.is_err() {
            if let Some(b) = bound {
                self.db.write_txn(self.actor, move |c, m| {
                    jkb_core::roles::unbind_agent(c, m, &b.session, &b.agent_id, b.task)
                })?;
            }
        }
        out
    }
}

impl LocalBackend {
    /// Serve `request` on the connection its class names, under its lane's time budget when this
    /// backend has budgets. Chosen here, once, from the op's class ([`Request::read_lane`]) — no arm
    /// of [`LocalBackend::serve`] picks a connection or a budget.
    fn dispatch(
        &self,
        request: Request,
        principal: &rbac::Principal,
    ) -> Result<Response, ApiError> {
        let lane = request.read_lane();
        let db = lane.map_or(&self.db, |l| self.lane(l));
        match (self.time_budgets, lane) {
            (Some(budgets), Some(lane)) => {
                jkb_core::activity::read_deadline(budgets.for_lane(lane), || {
                    self.serve(db, request, principal)
                })
            }
            _ => self.serve(db, request, principal),
        }
    }

    #[allow(clippy::too_many_lines)] // a flat op dispatcher: one arm per op, as in the CLI's `run`
    fn serve(
        &self,
        db: &Db,
        request: Request,
        principal: &rbac::Principal,
    ) -> Result<Response, ApiError> {
        let now = mq::now_ms();
        let mut budget = self.budget;
        let actor = self.actor;
        let created = |c: Created| Response::Created {
            created: c == Created::New,
        };
        Ok(match request {
            Request::MqTopicCreate { topic, spec } => {
                let spec = spec.resolve();
                created(db.write_txn(actor, move |c, m| {
                    mq::topic_create(c, m, &topic, &spec, now)
                })?)
            }
            Request::MqSend {
                topic,
                key,
                kind,
                payload,
                ttl_ms,
                producer,
            } => {
                let draft = Draft {
                    key,
                    kind,
                    payload,
                    ttl_ms,
                    producer,
                };
                Response::Sent {
                    seq: db.write_txn(actor, move |c, m| mq::send(c, m, &topic, &draft, now))?,
                }
            }
            Request::MqGroupCreate {
                topic,
                group,
                from_start,
            } => {
                let start = if from_start {
                    Start::FromStart
                } else {
                    Start::FromNow
                };
                // The run-request index is reserved; its groups are the operator's and the
                // container forwarders' (`exec_index`). Anyone else is refused by `mq`, as for any
                // `exec/`.
                if exec_index(principal, &topic, &group) {
                    return Ok(created(db.write_txn(actor, move |c, m| {
                        jkb_core::exec::index_group_create(c, m, &group, start, now)
                    })?));
                }
                created(db.write_txn(actor, move |c, m| {
                    mq::group_create(c, m, &topic, &group, start, now)
                })?)
            }
            Request::MqPoll {
                topic,
                group,
                max,
                after,
            } => {
                // Asked with a read first: an idle subscriber polls several times a second, and a
                // poll that hands nothing over and has no touch due must not take the write lock.
                let (t, g) = (topic.clone(), group.clone());
                let index = exec_index(principal, &topic, &group);
                let needed = db.read(move |c| {
                    if index {
                        jkb_core::exec::index_poll_needed(c, &g, max, after, now)
                    } else {
                        mq::poll_needed(c, &t, &g, max, after, now)
                    }
                })?;
                if !needed {
                    return Ok(Response::Messages {
                        messages: Vec::new(),
                    });
                }
                Response::Messages {
                    messages: db
                        .write_txn(actor, move |c, m| {
                            if index {
                                jkb_core::exec::index_poll(c, m, &group, max, after, now)
                            } else {
                                mq::poll(c, m, &topic, &group, max, after, now)
                            }
                        })?
                        .into_iter()
                        .map(Message::from)
                        .collect(),
                }
            }
            Request::MqGroupDelete { topic, group } => {
                let index = exec_index(principal, &topic, &group);
                Response::GroupDeleted {
                    deleted: db.write_txn(actor, move |c, m| {
                        if index {
                            jkb_core::exec::index_group_delete(c, m, &group)
                        } else {
                            mq::group_delete(c, m, &topic, &group)
                        }
                    })?,
                }
            }
            Request::MqAck { topic, group, seq } => {
                let index = exec_index(principal, &topic, &group);
                Response::Position {
                    position: db.write_txn(actor, move |c, m| {
                        if index {
                            jkb_core::exec::index_ack(c, m, &group, seq, now)
                        } else {
                            mq::ack(c, m, &topic, &group, seq, now)
                        }
                    })?,
                }
            }
            Request::MqCompact { force } => {
                let r = db.write_txn(actor, move |c, m| mq::compact(c, m, now, force))?;
                Response::Compacted {
                    topics_compacted: r.topics_compacted,
                    topics_skipped: r.topics_skipped,
                    messages_reaped: r.messages_reaped,
                    groups_removed: r.groups_removed,
                }
            }
            Request::MqInspect {} => Response::Topics {
                topics: db
                    .read(|c| mq::inspect(c))?
                    .into_iter()
                    .map(Topic::from)
                    .collect(),
            },
            Request::MqTail { topic, limit } => Response::Messages {
                messages: db
                    .read(move |c| mq::tail(c, &topic, limit, now))?
                    .into_iter()
                    .map(Message::from)
                    .collect(),
            },
            Request::NotifyEvent {
                session,
                event,
                tool,
                message,
                cwd,
                owner,
                instance,
                inbox,
            } => {
                let running = event != HookEvent::SessionEnded;
                let inbox = honoured_inbox(principal, &session, inbox);
                let obs = Observation {
                    session,
                    event: event.into(),
                    finished_tool: tool,
                    message,
                    cwd,
                    owner,
                    instance,
                };
                db.write_txn(actor, move |c, m| {
                    let applied = notify::observe(c, m, &obs, now)?;
                    // After `observe`, which has refused anything malformed, so this cannot cost the
                    // notification its transaction on the same input.
                    if running {
                        let process = claude_session::Process {
                            session: &obs.session,
                            pid: &obs.owner,
                            instance: &obs.instance,
                        };
                        claude_session::seen(c, m, &process, &obs.cwd, inbox.as_ref(), now)?;
                    }
                    // The main agent's turns (a subagent fires neither): what keeps an autonomy
                    // nudge out of a turn in progress. Two writes a turn, none a tool call.
                    match event {
                        HookEvent::UserActed => {
                            claude_session::turn_prompt(c, m, &obs.session, now)?;
                        }
                        // An ended session has no turn open: a resumed one is not held back by the
                        // turn its last process died in.
                        HookEvent::TurnEnded | HookEvent::SessionEnded => {
                            claude_session::turn_stop(c, m, &obs.session, now)?;
                        }
                        // Claude Code fires no `Stop` for an interrupted turn; the idle prompt
                        // that follows is what closes it.
                        HookEvent::Needed if notify::is_idle_prompt(&obs.message) => {
                            claude_session::turn_idle(c, m, &obs.session, now)?;
                        }
                        HookEvent::Needed | HookEvent::ToolFinished => {}
                    }
                    Ok(applied)
                })?
                .into()
            }
            Request::NotifyOpenSessions {} => Response::Sessions {
                sessions: db
                    .read(|c| notify::open_sessions(c))?
                    .into_iter()
                    .map(|r| NotifySession {
                        state: r.state().as_str().to_owned(),
                        session: r.session,
                        tool: r.tool,
                        owner: r.owner,
                        instance: r.instance,
                        updated_at: r.updated_at,
                    })
                    .collect(),
            },
            Request::NotifyGone {
                session,
                owner,
                instance,
            } => db
                .write_txn(actor, move |c, m| {
                    notify::gone(c, m, &session, &owner, &instance, now)
                })?
                .into(),
            Request::SessionStarted {
                session,
                source,
                pid,
                instance,
                cwd,
                inbox,
            } => {
                let inbox = honoured_inbox(principal, &session, inbox);
                let was = db.write_txn(actor, move |c, m| {
                    let process = claude_session::Process {
                        session: &session,
                        pid: &pid,
                        instance: &instance,
                    };
                    claude_session::started_with_inbox(
                        c,
                        m,
                        &process,
                        &cwd,
                        &source,
                        inbox.as_ref(),
                        now,
                    )
                })?;
                Response::SessionStart {
                    was: was.as_str().to_owned(),
                }
            }
            Request::SessionEnded {
                session,
                reason,
                pid,
                instance,
            } => Response::SessionEnd {
                outcome: {
                    let vouched = exec::vouches_for_end(principal, &session);
                    db.write_txn(actor, move |c, m| {
                        let process = claude_session::Process {
                            session: &session,
                            pid: &pid,
                            instance: &instance,
                        };
                        let ended = claude_session::ended(c, m, &process, &reason, now)?;
                        if vouched {
                            jkb_core::exec::expire_if_ended(c, m, &session, now)?;
                        }
                        Ok(ended)
                    })?
                }
                .as_str()
                .to_owned(),
            },
            Request::SessionGone {
                session,
                pid,
                instance,
            } => {
                let vouched = exec::vouches_for_end(principal, &session);
                Response::SessionGone {
                    ended: db.write_txn(actor, move |c, m| {
                        let process = claude_session::Process {
                            session: &session,
                            pid: &pid,
                            instance: &instance,
                        };
                        let ended = claude_session::gone(c, m, &process, now)?;
                        if ended && vouched {
                            jkb_core::exec::expire_if_ended(c, m, &session, now)?;
                        }
                        Ok(ended)
                    })?,
                }
            }
            Request::SessionGoneMany { rows } => {
                if rows.len() > claude_session::LIST_CAP {
                    return Err(ApiError::with_code(
                        ErrorCode::TooLarge,
                        format!(
                            "`session.gone_many` takes at most {} rows, not {}",
                            claude_session::LIST_CAP,
                            rows.len()
                        ),
                    ));
                }
                // Each row exactly as its own `session.gone` would be: the same compare-and-set, and
                // the same vouching, per session.
                let vouched: Vec<bool> = rows
                    .iter()
                    .map(|r| exec::vouches_for_end(principal, &r.session))
                    .collect();
                Response::SessionGoneMany {
                    ended: db.write_txn(actor, move |c, m| {
                        rows.iter()
                            .zip(vouched)
                            .map(|(row, vouched)| {
                                let process = claude_session::Process {
                                    session: &row.session,
                                    pid: &row.pid,
                                    instance: &row.instance,
                                };
                                let ended = claude_session::gone(c, m, &process, now)?;
                                if ended && vouched {
                                    jkb_core::exec::expire_if_ended(c, m, &row.session, now)?;
                                }
                                Ok(ended)
                            })
                            .collect::<jkb_core::Result<Vec<bool>>>()
                    })?,
                }
            }
            Request::SessionObserve {
                session,
                first_message,
                claude_title,
            } => {
                // A first message is kept for ever, so only whoever may vouch for the session may
                // say what it was — never another session's ticket.
                if !exec::vouches_for_end(principal, &session) {
                    return Err(ApiError::with_code(
                        ErrorCode::Forbidden,
                        format!(
                            "`session.observe` refused: {} may not speak for session {session}",
                            principal.label
                        ),
                    ));
                }
                db.write_txn(actor, move |c, m| {
                    claude_session::names::observe(
                        c,
                        m,
                        &session,
                        first_message.as_deref(),
                        claude_title.as_deref(),
                        now,
                    )
                })?;
                Response::Applied {}
            }
            Request::SessionSend(ask) => {
                let by = actor.to_owned();
                Response::SessionSent {
                    sent: db.write_txn_with(actor, move |c, m| send::send(c, m, &by, &ask, now))?,
                }
            }
            Request::TaskDecline { uid, reason } => {
                let Some(session) = principal.session().map(str::to_owned) else {
                    return Err(ApiError::with_code(
                        ErrorCode::Forbidden,
                        "only the session a task was sent to declines it: this caller speaks for no session",
                    ));
                };
                Response::Declined {
                    declined: db.write_txn_with(actor, move |c, m| {
                        send::decline(c, m, &session, &uid, &reason)
                    })?,
                }
            }
            Request::SessionRename { session, name } => {
                db.write_txn(actor, move |c, m| {
                    claude_session::names::rename(c, m, &session, &name, now)
                })?;
                Response::Applied {}
            }
            Request::SessionRole {
                session,
                role,
                design,
                repo,
            } => {
                use jkb_core::claude_session::roles::{self as session_roles, SessionScope};
                let role = jkb_core::roles::Role::parse(role.trim())?;
                db.write_txn_with(actor, move |c, _| {
                    let scope = match (design.as_deref(), repo) {
                        (Some(d), None) => SessionScope::Design(jkb_core::design::design_id(c, d)?),
                        (None, Some(r)) => SessionScope::Repo(r),
                        _ => {
                            return Err(ApiError::with_code(
                                ErrorCode::Invalid,
                                "session.role takes exactly one scope: `design` (one design and \
                                 those nested under it) or `repo` (its designs)",
                            ))
                        }
                    };
                    session_roles::set(c, &session, role, &scope).map_err(ApiError::from)
                })?;
                Response::Applied {}
            }
            Request::SessionGateGet { session } => {
                let session =
                    match (session, &principal.kind) {
                        (Some(s), _) => s,
                        (None, rbac::PrincipalKind::Ticket(t)) => t.session.clone(),
                        (None, _) => return Err(ApiError::bad_request(
                            "`session.gate.get` needs a session: only a session's own call may \
                             leave it out",
                        )),
                    };
                let s = session.clone();
                Response::SessionGate {
                    gate: db.read(move |c| jkb_core::session_gate::get(c, &s))?,
                    session,
                }
            }
            Request::SessionGateSet { session, gate } => {
                let (s, a) = (session.clone(), principal.actor());
                Response::SessionGate {
                    gate: db.write_txn(actor, move |c, m| {
                        jkb_core::session_gate::set(c, m, &s, gate, &a)
                    })?,
                    session,
                }
            }
            Request::SessionStrategy {
                session,
                strategy,
                repos,
                preview,
            } => {
                let strategy = strategy
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let widens = if preview {
                    let (session, strategy) = (session.clone(), strategy.clone());
                    db.read(move |c| {
                        claude_session::strategy::preview(c, &session, strategy.as_deref(), &repos)
                    })?
                } else {
                    let (session, strategy) = (session.clone(), strategy.clone());
                    let a = principal.actor();
                    db.write_txn(actor, move |c, m| {
                        claude_session::strategy::set(
                            c,
                            m,
                            &session,
                            strategy.as_deref(),
                            &repos,
                            &a,
                        )
                    })?
                };
                let (row, known) = db.read(move |c| {
                    let known: Vec<String> = jkb_core::ns::children(c, "repos")?
                        .into_iter()
                        .filter_map(|(_, p)| p.strip_prefix("repos/").map(str::to_owned))
                        .collect();
                    Ok((claude_session::strategy::row(c, &session)?, known))
                })?;
                let (repos, set_at) = match &row {
                    Some(r) => (
                        r.grant
                            .as_ref()
                            .map(|g| g.repos.clone())
                            .unwrap_or_default(),
                        Some(r.set_at.clone()),
                    ),
                    None => (Vec::new(), None),
                };
                Response::SessionStrategy {
                    strategy: row.map(|r| r.strategy),
                    repos,
                    set_at,
                    applied: !preview,
                    widens: widens
                        .into_iter()
                        .map(timeline::StrategyWiden::from)
                        .collect(),
                    known,
                }
            }
            Request::SessionAutonomy {
                session,
                on,
                idle_after_min,
                repo,
            } => {
                use jkb_core::autonomy;
                if !jkb_types::is_session_id(&session) {
                    return Err(ApiError::with_code(
                        ErrorCode::Invalid,
                        format!("{session:?} is not a session id"),
                    ));
                }
                if let Some(on) = on {
                    let a = principal.actor();
                    let s = session.clone();
                    db.write_txn_with(actor, move |c, m| {
                        let settings = if on {
                            let repo =
                                match repo.map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()) {
                                    Some(r) => r,
                                    None => autonomy::default_repo(c, &s)?.ok_or_else(|| {
                                        ApiError::with_code(
                                            ErrorCode::Invalid,
                                            "the session's tasks record no one repo: pass `repo`, \
                                             the one its checkout is in",
                                        )
                                    })?,
                                };
                            Some(autonomy::Settings {
                                repo,
                                idle_after_ms: idle_after_min
                                    .map_or(autonomy::IDLE_AFTER_DEFAULT_MS, |m| {
                                        i64::from(m).saturating_mul(60_000)
                                    }),
                            })
                        } else {
                            None
                        };
                        autonomy::set(c, m, &a, &s, settings, now)?;
                        Ok::<_, ApiError>(())
                    })?;
                }
                let s = session.clone();
                Response::SessionAutonomy {
                    watch: db.read(move |c| autonomy::watch(c, &s, now))?,
                    session,
                }
            }
            Request::SessionList { all, after } => {
                let after = after.as_deref().map(SessionCursor::decode).transpose()?;
                let page = db.read(move |c| claude_session::list(c, all, after.as_ref()))?;
                Response::ClaudeSessions {
                    sessions: page.rows.into_iter().map(ClaudeSession::from).collect(),
                    next: page.next.as_ref().map(SessionCursor::encode),
                }
            }
            Request::KbAmbient { cwd, home } => {
                let server_home = std::env::var_os("HOME").map(std::path::PathBuf::from);
                Response::Ambient {
                    namespace: db
                        .read(move |c| kb::ambient(c, &cwd, &home, server_home.as_deref()))?,
                }
            }
            Request::KbQuery {
                dsl,
                default_scope,
                limit,
                count,
                order,
            } => {
                if count {
                    Response::Count {
                        count: db
                            .read(move |c| kb::query_count(c, &dsl, default_scope.as_deref()))?,
                    }
                } else {
                    let (items, truncated) = db.read(move |c| {
                        let items = kb::query_items(
                            c,
                            &dsl,
                            default_scope.as_deref(),
                            limit,
                            order,
                            &mut budget,
                        )?;
                        Ok((items, budget.exhausted()))
                    })?;
                    Response::Items { items, truncated }
                }
            }
            Request::KbLs {
                path,
                all,
                recursive,
            } => {
                let (rows, truncated) = db.read(move |c| {
                    let rows = kb::ls(c, path.as_deref(), all, recursive, &mut budget)?;
                    Ok((rows, budget.exhausted()))
                })?;
                Response::Listing { rows, truncated }
            }
            Request::KbTree { path, all, depth } => {
                let (nodes, cut) =
                    db.read(move |c| kb::tree(c, path.as_deref(), all, depth, &mut budget))?;
                Response::Tree {
                    nodes,
                    truncated: cut != kb::TreeCut::Whole,
                    at_node_cap: cut == kb::TreeCut::NodeCap,
                }
            }
            Request::KbCat { uid } => Response::Content {
                content: db.read_with(move |c| kb::cat(c, &uid))?,
            },
            Request::KbGrep {
                pattern,
                scope,
                ignore_case,
                mode,
            } => Response::GrepHits {
                answer: db.read_with(move |c| {
                    kb::grep(
                        c,
                        &pattern,
                        scope.as_deref(),
                        ignore_case,
                        mode,
                        &mut budget,
                    )
                })?,
            },
            Request::KbSearch {
                dsl,
                default_scope,
                route,
                limit,
                context,
            } => {
                let kb::Searched {
                    hits,
                    orphan_vectors,
                } = kb::search(
                    db,
                    self.embedder.as_ref(),
                    &kb::SearchAsk {
                        dsl,
                        default_scope,
                        route,
                        limit,
                        context,
                    },
                    &mut budget,
                )?;
                Response::SearchHits {
                    hits,
                    truncated: budget.exhausted(),
                    orphan_vectors,
                }
            }
            Request::TaskReady {
                dsl,
                default_scope,
                limit,
            } => {
                let (items, truncated) = db.read(move |c| {
                    let items = kb::ready(c, &dsl, default_scope.as_deref(), limit, &mut budget)?;
                    Ok((items, budget.exhausted()))
                })?;
                Response::Items { items, truncated }
            }
            Request::TaskShow { uid } => {
                let (task, truncated) = db.read_with(move |c| {
                    let task = kb::task_show(c, &uid, &mut budget)?;
                    Ok::<_, ApiError>((task, budget.exhausted()))
                })?;
                Response::Task {
                    task: Box::new(task),
                    truncated,
                }
            }
            Request::TaskWhy { uid } => {
                let (entries, truncated) = db.read_with(move |c| {
                    let entries = tasks::why(c, &uid, &mut budget)?;
                    Ok::<_, ApiError>((entries, budget.exhausted()))
                })?;
                Response::History { entries, truncated }
            }
            Request::TaskAdd(ask) => {
                let server_home = std::env::var_os("HOME").map(std::path::PathBuf::from);
                let scope = principal.scope;
                match db.write_txn_with(actor, move |c, m| {
                    tasks::add(c, m, &ask, server_home.as_deref(), scope)
                }) {
                    Ok(added) => Response::Added { added },
                    Err(tasks::AddFailure::NeedsGlobalBacklogAssent) => {
                        Response::NeedsGlobalBacklogAssent {}
                    }
                    Err(tasks::AddFailure::Refused(e)) => return Err(e),
                }
            }
            Request::TaskSet {
                uid,
                status,
                priority,
                due,
            } => {
                let roots = self.file_roots.clone();
                task_write(db, actor, uid, move |c, m, uid| {
                    tasks::set(
                        c,
                        m,
                        uid,
                        status.as_deref(),
                        priority,
                        due.as_deref(),
                        roots.as_ref(),
                    )
                })?;
                Response::Applied {}
            }
            Request::TaskEdit {
                uid,
                text,
                append,
                expected,
            } => {
                let roots = self.file_roots.clone();
                Response::Edited {
                    file_backed: task_write(db, actor, uid, move |c, m, uid| {
                        tasks::edit(
                            c,
                            m,
                            uid,
                            &text,
                            append,
                            expected.as_deref(),
                            roots.as_ref(),
                        )
                    })?,
                }
            }
            Request::TaskTag {
                uid,
                facet_value,
                mode,
            } => {
                let roots = self.file_roots.clone();
                task_write(db, actor, uid, move |c, m, uid| {
                    tasks::tag(c, m, uid, &facet_value, mode, roots.as_ref())
                })?;
                Response::Applied {}
            }
            Request::TaskDepend { uid, dep } => {
                let roots = self.file_roots.clone();
                task_write(db, actor, uid, move |c, m, uid| {
                    tasks::depend(c, m, uid, &dep, roots.as_ref())
                })?;
                Response::Applied {}
            }
            Request::TaskUndepend { uid, dep } => {
                let roots = self.file_roots.clone();
                task_write(db, actor, uid, move |c, m, uid| {
                    tasks::undepend(c, m, uid, &dep, roots.as_ref())
                })?;
                Response::Applied {}
            }
            Request::TaskPlace { uid, ns, home } => {
                let roots = self.file_roots.clone();
                let scope = principal.scope;
                task_write(db, actor, uid, move |c, m, uid| {
                    tasks::place(c, m, uid, &ns, home, roots.as_ref(), scope)
                })?;
                Response::Applied {}
            }
            Request::TaskMove {
                uid,
                under,
                over_cap_reason,
            } => {
                let roots = self.file_roots.clone();
                let scope = principal.scope;
                let over = jkb_core::task::OverCap::from_reason(over_cap_reason.as_deref());
                Response::TaskMoved {
                    moved: task_write(db, actor, uid, move |c, m, uid| {
                        tasks::move_under(c, m, uid, &under, &over, roots.as_ref(), scope)
                    })?,
                }
            }
            Request::TaskMoveMany {
                uids,
                under,
                over_cap_reason,
                dry_run,
            } => {
                let roots = self.file_roots.clone();
                let scope = principal.scope;
                let over = jkb_core::task::OverCap::from_reason(over_cap_reason.as_deref());
                match db.write_txn_with(actor, move |c, m| {
                    let ask = tasks::MoveMany {
                        uids: &uids,
                        under: &under,
                        over: &over,
                        dry_run,
                    };
                    tasks::move_many(c, m, &ask, roots.as_ref(), scope)
                }) {
                    Ok(moved) | Err(tasks::MoveManyFailure::DryRun(moved)) => {
                        Response::TasksMoved { moved }
                    }
                    Err(tasks::MoveManyFailure::Refused(e)) => return Err(e),
                }
            }
            Request::TaskSuggestStep {
                text,
                body,
                uid,
                repo,
                limit,
            } => {
                let (steps, full) = db.read_with(move |c| {
                    tasks::suggest_step(
                        c,
                        &text,
                        body.as_deref(),
                        uid.as_deref(),
                        repo.as_deref(),
                        limit,
                    )
                })?;
                Response::StepsSuggested { steps, full }
            }
            Request::TaskUnplace { uid, ns } => {
                let roots = self.file_roots.clone();
                Response::Unplaced {
                    removed: task_write(db, actor, uid, move |c, m, uid| {
                        tasks::unplace(c, m, uid, &ns, roots.as_ref())
                    })?,
                }
            }
            Request::TaskBind { uid, sync } => {
                let roots = self.file_roots.clone();
                task_write(db, actor, uid, move |c, m, uid| {
                    tasks::bind(c, m, uid, sync.as_deref(), roots.as_ref())
                })?;
                Response::Applied {}
            }
            Request::TaskClaim { uid, owner } => {
                principal.check_claim_owner(&owner, false)?;
                let roots = self.file_roots.clone();
                Response::Claimed {
                    claimed: task_write(db, actor, uid, move |c, m, uid| {
                        tasks::claim(c, m, uid, &owner, roots.as_ref())
                    })?,
                }
            }
            Request::TaskRelease { uid, owner } => {
                principal.check_claim_owner(&owner, true)?;
                let roots = self.file_roots.clone();
                Response::Released {
                    released: task_write(db, actor, uid, move |c, m, uid| {
                        tasks::release(c, m, uid, &owner, roots.as_ref())
                    })?,
                }
            }
            Request::IngestText(ask) => Response::Ingested {
                ingested: ingest::ingest(db, actor, self.embedder.as_ref(), &ask)?,
            },
            Request::TaskFacts { uid } => Response::TaskState {
                state: {
                    let roots = self.file_roots.clone();
                    db.read_with(move |c| sessions::facts(c, &uid, roots.as_ref()))?
                },
            },
            Request::TaskByBranch { repo } => Response::BranchTasks {
                tasks: db.read_with(move |c| sessions::by_branch(c, &repo))?,
            },
            Request::TaskStart(ask) => {
                if let Some(take) = &ask.take {
                    principal.check_claim_owner(&take.owner, true)?;
                }
                if let Some(kept) = &ask.keep {
                    principal.check_kept_holder(kept)?;
                }
                let roots = self.file_roots.clone();
                let uid = ask.uid.clone();
                Response::Taken {
                    taken: task_write(db, actor, uid, move |c, m, _| {
                        sessions::start(c, m, &ask, roots.as_ref())
                    })?,
                }
            }
            Request::TaskLandTarget { uid, onto } => {
                let roots = self.file_roots.clone();
                let who = principal.clone();
                Response::LandTargetSet(task_write(db, actor, uid, move |c, m, uid| {
                    land::set_target(c, m, &who, uid, &onto, roots.as_ref())
                })?)
            }
            Request::TaskTake(ask) => {
                principal.check_claim_owner(&ask.take.owner, true)?;
                let roots = self.file_roots.clone();
                let uid = ask.uid.clone();
                Response::Taken {
                    taken: task_write(db, actor, uid, move |c, m, _| {
                        sessions::take(c, m, &ask, roots.as_ref())
                    })?,
                }
            }
            Request::TaskLocate { uid, owner, place } => {
                let roots = self.file_roots.clone();
                Response::Taken {
                    taken: task_write(db, actor, uid, move |c, m, uid| {
                        sessions::locate(c, m, uid, &owner, &place, roots.as_ref())
                    })?,
                }
            }
            Request::TaskAbandon { uid, observed } => {
                let roots = self.file_roots.clone();
                Response::Abandoned {
                    abandoned: task_write(db, actor, uid, move |c, m, uid| {
                        sessions::abandon(c, m, uid, observed.as_deref(), roots.as_ref())
                    })?,
                }
            }
            Request::RepoGate { repo } => Response::Gate {
                gate: db.read_with(move |c| sessions::gate(c, &repo))?,
            },
            Request::SessionState { session } => {
                // Held to the rule every other `session.*` op applies, so a malformed id is refused
                // rather than answered `unknown`.
                if !jkb_types::is_session_id(&session) {
                    return Err(ApiError::with_code(
                        ErrorCode::Invalid,
                        format!("{session:?} is not a session id"),
                    ));
                }
                Response::SessionIs {
                    state: db.read(move |c| claude_session::state(c, &session))?.into(),
                }
            }
            Request::ExecRequest(ask) => {
                let requester = exec::requester(principal)?;
                let ask = ask.into_ask()?;
                db.write_txn_with(actor, move |c, m| {
                    let r = jkb_core::exec::request(c, m, &requester, &ask, now)?;
                    Ok::<_, ApiError>(Response::ExecRequested {
                        request: exec::view(c, r.row)?,
                        folded: r.folded,
                    })
                })?
            }
            Request::ExecStatus { id } => Response::ExecRequest {
                request: exec::status(db, actor, principal, &id, now)?,
            },
            Request::ExecList {
                state,
                session,
                after,
                newest_first,
            } => {
                let (requests, next) = exec::list(
                    db,
                    actor,
                    principal,
                    state.as_deref(),
                    session.as_deref(),
                    after,
                    newest_first,
                    now,
                )?;
                Response::ExecRequests { requests, next }
            }
            Request::ExecInboxTake {
                session,
                agent_id,
                open,
                ends_run,
            } => {
                // The run-ending call's `PostToolUse` arrives after the subagent's `SubagentStop`:
                // recorded as its end, never as activity, and in either order (the latest end wins,
                // and this writes no activity). Its tickets stay `SubagentStop`'s to release.
                if let Some(agent) = agent_id.clone().filter(|a| ends_run && !a.is_empty()) {
                    db.write_txn(actor, move |c, m| {
                        jkb_core::claude_session::subagent_ended(c, m, &session, &agent, now)?;
                        jkb_core::exec_delivery::agent_gone(c, &session, &agent, now)
                    })?;
                    Response::ExecInboxTaken {
                        lines: Vec::new(),
                        ids: Vec::new(),
                        open: Vec::new(),
                    }
                } else {
                    // Every tool call's `PostToolUse` sends this, so a subagent's activity is heard
                    // here whatever tools it runs; its type comes from its start or a Bash call's mint.
                    if let Some(agent) = &agent_id {
                        note_active(db, actor, &session, agent, None, now);
                    }
                    exec::inbox_take(db, actor, &session, agent_id, open, now)?
                }
            }
            Request::ExecInboxAck { session, ids } => Response::ExecInboxAcked {
                count: exec::inbox_ack(db, actor, &session, &ids, now)?,
            },
            Request::ExecInboxDue { instance, max } => Response::ExecInboxDue {
                ids: exec::inbox_due(db, actor, &instance, max, now)?,
            },
            Request::ExecInboxClaim {
                id,
                instance,
                lease_ms,
            } => exec::inbox_claim(db, actor, &id, &instance, lease_ms, now)?,
            Request::ExecInboxReport { id, ok, error } => Response::ExecInboxReported {
                reported: exec::inbox_report(db, actor, &id, ok, error.as_deref(), now)?,
            },
            Request::ExecDescribe { id } => Response::ExecDescribed {
                description: Box::new(exec::describe(db, principal, &id)?),
            },
            Request::ExecFollow { id, after, max } => Response::Messages {
                messages: exec::follow(db, principal, &id, after.unwrap_or(0), max, now)?
                    .into_iter()
                    .map(Message::from)
                    .collect(),
            },
            Request::ExecBegin {
                id,
                recomputed_pin,
                repin_base,
                runner,
            } => {
                let n = exec::id(&id)?;
                let pin = recomputed_pin.map(jkb_core::exec::TreePin::from);
                db.write_txn_with(actor, move |c, m| {
                    let begun = jkb_core::exec::begin(
                        c,
                        m,
                        n,
                        pin.as_ref(),
                        repin_base.as_deref(),
                        &runner,
                        now,
                    )?;
                    let (begun, row) = match begun {
                        jkb_core::exec::Begun::Running(r) => ("running", r),
                        jkb_core::exec::Begun::Refused(r) => ("refused", r),
                        jkb_core::exec::Begun::Expired(r) => ("expired", r),
                        jkb_core::exec::Begun::NotRun(r) => ("not_run", r),
                    };
                    Ok::<_, ApiError>(Response::ExecBegun {
                        begun: begun.to_owned(),
                        request: exec::view(c, row)?,
                    })
                })?
            }
            Request::ExecDecline { id, note } => {
                let n = exec::id(&id)?;
                db.write_txn_with(actor, move |c, m| {
                    let row = jkb_core::exec::decline(c, m, n, &note, now)?;
                    Ok::<_, ApiError>(Response::ExecRequest {
                        request: exec::view(c, row)?,
                    })
                })?
            }
            Request::ExecWithdraw { id } => Response::ExecRequest {
                request: exec::withdraw(db, actor, principal, &id, now)?,
            },
            Request::ExecChainRequest(ask) => exec::chain::request(db, actor, principal, ask, now)?,
            Request::ExecChainStatus { id } => Response::ExecChain {
                chain: exec::chain::status(db, actor, principal, &id, now)?,
            },
            Request::ExecChainList {
                state,
                session,
                after,
                newest_first,
            } => {
                let (chains, next) = exec::chain::list(
                    db,
                    actor,
                    principal,
                    state.as_deref(),
                    session.as_deref(),
                    after,
                    newest_first,
                    now,
                )?;
                Response::ExecChains { chains, next }
            }
            Request::ExecChainApprove {
                id,
                base_sha,
                base_pins,
            } => Response::ExecChain {
                chain: exec::chain::approve(db, actor, principal, &id, base_sha, base_pins, now)?,
            },
            Request::ExecChainDecline { id, note } => Response::ExecChain {
                chain: exec::chain::decline(db, actor, &id, note, now)?,
            },
            Request::ExecChainWithdraw { id } => Response::ExecChain {
                chain: exec::chain::withdraw(db, actor, principal, &id, now)?,
            },
            Request::ExecChainStop { id } => Response::ExecChain {
                chain: exec::chain::stop(db, actor, &id, now)?,
            },
            Request::ExecRefuse { id, reason } => {
                let n = exec::id(&id)?;
                let reason = exec::refuse_reason(&reason)?;
                db.write_txn_with(actor, move |c, m| {
                    let row = jkb_core::exec::refuse(c, m, n, reason, now)?;
                    Ok::<_, ApiError>(Response::ExecRequest {
                        request: exec::view(c, row)?,
                    })
                })?
            }
            Request::ExecFinish {
                id,
                runner,
                outcome,
                exit_status,
                tail_b64,
                total_bytes,
                log_path,
                land_result,
            } => {
                let n = exec::id(&id)?;
                let outcome = exec::outcome(&outcome)?;
                let tail = exec::bytes("tail_b64", &tail_b64)?;
                let p = principal.clone();
                let roots = self.file_roots.clone();
                // A landing's finish records its tasks' landings, in the requester's name: the
                // transaction is opened under it (`land::actor_of`).
                let txn_actor = db
                    .read(move |c| jkb_core::exec::get(c, n))?
                    .filter(|r| r.kind == jkb_core::exec::ExecKind::Land)
                    .map_or_else(|| actor.to_owned(), |r| land::actor_of(&r));
                db.write_txn_with(txn_actor, move |c, m| {
                    if let Some(row) = jkb_core::exec::get(c, n)? {
                        land::check_reporter(&p, &row, "exec.finish")?;
                        land::check_result(&row, land_result.as_ref())?;
                    }
                    let done = jkb_core::exec::Finished {
                        runner: &runner,
                        outcome,
                        exit_status,
                        tail: &tail,
                        total_bytes,
                        log_path: log_path.as_deref(),
                    };
                    let row = jkb_core::exec::finish(c, m, n, &done, now)?;
                    let row = match &land_result {
                        Some(result) if row.kind == jkb_core::exec::ExecKind::Land => {
                            land::record_finish(c, m, &row, result, roots.as_ref())?
                        }
                        _ => row,
                    };
                    Ok::<_, ApiError>(Response::ExecRequest {
                        request: exec::view(c, row)?,
                    })
                })?
            }
            Request::ExecOutput {
                id,
                runner,
                chunk_b64,
            } => {
                let n = exec::id(&id)?;
                let chunk = exec::bytes("chunk_b64", &chunk_b64)?;
                let p = principal.clone();
                let (seq, n) = db.write_txn_with(actor, move |c, m| {
                    if let Some(row) = jkb_core::exec::get(c, n)? {
                        land::check_reporter(&p, &row, "exec.output")?;
                    }
                    Ok::<_, ApiError>(jkb_core::exec::output(c, m, n, &runner, &chunk, now)?)
                })?;
                Response::ExecOutputSent { seq, n }
            }
            Request::StagingLand(ask) => {
                // The advisory scan, for a repository the operator switched on: after a read, outside
                // the write transaction (it takes seconds, and the writer serializes every write),
                // and before `admit`. A caller `admit` would refuse is refused first, so the scan is
                // no oracle for it.
                land::requester(principal)?;
                self.land_scan_admits(db, &ask)?;
                let p = principal.clone();
                db.write_txn_with(actor, move |c, m| {
                    let row = land::admit(c, m, &p, &ask, now)?;
                    Ok::<_, ApiError>(Response::ExecRequested {
                        request: exec::view(c, row)?,
                        folded: false,
                    })
                })?
            }
            Request::ExecLandDue {
                instance,
                max,
                starting,
            } => {
                land::check_runner(principal, "exec.land.due")?;
                exec::check_boot(&instance)?;
                if max == 0 || max > jkb_core::exec_delivery::MAX_DUE {
                    return Err(ApiError::with_code(
                        ErrorCode::Invalid,
                        format!("max is 1..={}, not {max}", jkb_core::exec_delivery::MAX_DUE),
                    ));
                }
                let ids = db.write_txn(actor, move |c, m| {
                    if starting {
                        let host = instance.split_once('#').map_or("", |(h, _)| h);
                        jkb_core::exec::land::recover(c, m, host, now)?;
                    }
                    jkb_core::exec::land::due(c, m, &instance, max, now)
                })?;
                Response::ExecInboxDue {
                    ids: ids.into_iter().map(jkb_core::exec::wire_id).collect(),
                }
            }
            Request::ExecLandClaim { id, instance } => {
                land::check_runner(principal, "exec.land.claim")?;
                exec::check_boot(&instance)?;
                let n = exec::id(&id)?;
                // A fast landing whose staging branch went red since admission is declined, in its
                // own committed transaction, and the claim refused: it never runs.
                let claimed = db.write_txn_with(actor, move |c, m| {
                    if let Some(why) = land::red_at_claim(c, n)? {
                        jkb_core::exec::decline(c, m, n, &why, now)?;
                        return Ok::<_, ApiError>(Err(why));
                    }
                    let row = jkb_core::exec::land::claim(c, m, n, &instance, now)?;
                    Ok(Ok(Response::ExecRequest {
                        request: exec::view(c, row)?,
                    }))
                })?;
                claimed.map_err(|why| ApiError::with_code(ErrorCode::Forbidden, why))?
            }
            Request::StagingCiState { repo, branch } => {
                sessions::check_name("repo key", &repo)?;
                sessions::check_name("staging branch", &branch)?;
                Response::StagingCi {
                    state: Box::new(self.ci_state(db, repo, branch)?),
                }
            }
            Request::StagingCiPoll { repo, branch } => {
                sessions::check_name("repo key", &repo)?;
                sessions::check_name("staging branch", &branch)?;
                let Some(hook) = &self.ci_poll else {
                    return Err(ApiError::with_code(
                        ErrorCode::Unavailable,
                        "no CI poller here: `staging.ci.poll` is answered by the host's `jkb serve`",
                    ));
                };
                hook.0
                    .poll_now(&self.db, &repo, &branch, &principal.label)
                    .map_err(|why| ApiError::with_code(ErrorCode::Forbidden, why))?;
                Response::StagingCi {
                    state: Box::new(self.ci_state(db, repo, branch)?),
                }
            }
            Request::CiWatch {
                repo,
                commit,
                branch,
            } => {
                sessions::check_name("repo key", &repo)?;
                check_commit(&commit)?;
                if let Some(b) = &branch {
                    sessions::check_name("branch", b)?;
                }
                let repo = registered_key(db, &repo)?;
                let Some(hook) = &self.ci_poll else {
                    return Err(ApiError::with_code(
                        ErrorCode::Unavailable,
                        "no CI poller here: `ci.watch` is answered by the host's `jkb serve`",
                    ));
                };
                // The credential is reserved first, under the caps' own lock: a refusal opens no
                // watch and clears no settle, and two calls at once cannot both pass a cap.
                let reservation = self.watch_credentials.reserve(principal, &repo, &commit)?;
                let ask = ci_poll::WatchAsk {
                    repo: repo.clone(),
                    commit: commit.clone(),
                    branch,
                    principal: principal.label.clone(),
                    opener: ci_poll::Opener::Watch,
                };
                let opened = match hook.0.watch(&self.db, &ask) {
                    Ok(opened) => opened,
                    Err(why) => {
                        self.watch_credentials.cancel(reservation)?;
                        return Err(ApiError::with_code(ErrorCode::Forbidden, why));
                    }
                };
                let remaining = std::time::Duration::from_millis(
                    opened.expires_at.saturating_sub(opened.opened_at),
                );
                self.watch_credentials.confirm(&reservation, remaining)?;
                Response::CiWatching {
                    credential: reservation.token,
                    opened_at: opened.opened_at,
                    expires_at: opened.expires_at,
                }
            }
            Request::CiState { repo, commit } => {
                sessions::check_name("repo key", &repo)?;
                check_commit(&commit)?;
                let repo = registered_key(db, &repo)?;
                // The watch first: a watch that reads closed here closed after its settle was
                // written, so the ledger read next already holds it.
                let watch = self
                    .ci_poll
                    .as_ref()
                    .and_then(|h| h.0.watch_view(&repo, &commit));
                let closed = watch.as_ref().is_none_or(|w| !w.open);
                let state = db.read(move |c| ci_poll::CommitCi::read(c, &repo, &commit))?;
                // Read through a watch credential, a closed (or gone) watch spends it: it lives on
                // for `CI_SPEND_GRACE`, so every waiter sharing it gets its last read, then dies.
                if let (rbac::PrincipalKind::CiWatch(_), rbac::Caller::Token(token)) =
                    (&principal.kind, &self.caller)
                {
                    if closed {
                        self.watch_credentials.spend(token)?;
                    }
                }
                Response::CiCommit {
                    state: Box::new(state.with_watch(watch)),
                }
            }
            Request::RepoProtect {
                repo,
                branch,
                unprotect,
            } => {
                sessions::check_name("repo key", &repo)?;
                let r = repo.clone();
                let protected = match branch {
                    Some(b) => db.write_txn(actor, move |c, m| {
                        jkb_core::protected::set(c, m, &r, &b, !unprotect)
                    })?,
                    None => db.read(move |c| jkb_core::protected::protected(c, &r))?,
                };
                Response::RepoProtected { repo, protected }
            }
            Request::RepoScrub { repo, on } => {
                sessions::check_name("repo key", &repo)?;
                let r = repo.clone();
                let on = match on {
                    Some(on) => {
                        db.write_txn(actor, move |c, m| jkb_core::land_scrub::set(c, m, &r, on))?
                    }
                    None => db.read(move |c| jkb_core::land_scrub::get(c, &r))?,
                };
                Response::RepoScrubbed { repo, on }
            }
            Request::RepoLandProfile { repo, set, clear } => {
                sessions::check_name("repo key", &repo)?;
                let r = repo.clone();
                let stored = match (set, clear) {
                    (Some(_), true) => {
                        return Err(ApiError::with_code(
                            ErrorCode::Invalid,
                            "`repo.land_profile` takes a profile to store or `clear`, not both",
                        ))
                    }
                    (Some(v), false) => {
                        let p = jkb_types::exec::land::LandProfile::parse(&v).map_err(|e| {
                            ApiError::with_code(
                                ErrorCode::Invalid,
                                format!("the land profile: {e}"),
                            )
                        })?;
                        db.write_txn(actor, move |c, m| {
                            jkb_core::land_profile::set(c, m, &r, Some(&p))
                        })?
                    }
                    (None, true) => db.write_txn(actor, move |c, m| {
                        jkb_core::land_profile::set(c, m, &r, None)
                    })?,
                    (None, false) => db.read(move |c| jkb_core::land_profile::get(c, &r))?,
                };
                let (profile, problem) = match stored.profile {
                    Some(Ok(p)) => (Some(p), None),
                    Some(Err(why)) => (None, Some(why)),
                    None => (None, None),
                };
                Response::RepoLandProfiled {
                    repo,
                    profile,
                    problem,
                    gate: stored.gate,
                }
            }
            Request::RepoForge { repo, set } => {
                sessions::check_name("repo key", &repo)?;
                let moved = set.as_ref().is_some_and(|a| a.moved);
                let forge = match set {
                    None => None,
                    Some(ask) => {
                        let id = jkb_types::forge::ForgeId::parse(&ask.forge)
                            .map_err(|why| ApiError::with_code(ErrorCode::Invalid, why))?;
                        if ask.repo_id == 0 {
                            return Err(ApiError::with_code(
                                ErrorCode::Invalid,
                                "a pin carries the forge's numeric id for the repository",
                            ));
                        }
                        Some((id, ask.repo_id))
                    }
                };
                let (r, by) = (repo.clone(), principal.label.clone());
                let (pin, epochs) = db.write_txn(actor, move |c, m| {
                    let pin = jkb_core::repo_forge::set(c, m, &r, forge, moved, &by)?;
                    Ok((pin, jkb_core::repo_forge::epochs(c, &r)?))
                })?;
                self.forge_answer(db, repo, pin.as_ref(), epochs)
            }
            Request::RepoForgeShow { repo } => {
                sessions::check_name("repo key", &repo)?;
                let r = repo.clone();
                let (pin, epochs) = db.read(move |c| {
                    Ok((
                        jkb_core::repo_forge::get(c, &r)?,
                        jkb_core::repo_forge::epochs(c, &r)?,
                    ))
                })?;
                self.forge_answer(db, repo, pin.as_ref(), epochs)
            }
            Request::CheckRecord(report) => {
                let p = principal.clone();
                Response::CheckRecorded {
                    id: db.write_txn_with(actor, move |c, m| check::record(c, m, &p, &report))?,
                }
            }
            Request::CheckBegin(head) => {
                let p = principal.clone();
                Response::CheckBegun {
                    token: db.write_txn_with(actor, move |c, m| check::begin(c, m, &p, &head))?,
                }
            }
            Request::CheckFinish(tail) => {
                // Admitted only to a finish key (`rbac::hold_record_credential`), which is this
                // backend's caller, and which names the one row it fills.
                let (rbac::PrincipalKind::CheckRecord(run_id), rbac::Caller::Token(key)) =
                    (&principal.kind, &self.caller)
                else {
                    return Err(ApiError::with_code(
                        ErrorCode::Unauthorized,
                        "`check.finish` is presented with the finish key `check.begin` answered",
                    ));
                };
                let (run_id, key) = (*run_id, key.clone());
                let via = if tail.from_file {
                    jkb_types::check::FinishedVia::File
                } else {
                    jkb_types::check::FinishedVia::Post
                };
                Response::CheckRecorded {
                    id: db.write_txn_with(actor, move |c, m| {
                        check::finish(c, m, run_id, &key, tail, via)
                    })?,
                }
            }
            Request::CheckShow { repo, commit, tree } => {
                if commit.is_none() && tree.is_none() {
                    return Err(ApiError::with_code(
                        ErrorCode::Invalid,
                        "`check.show` names a commit, a tree, or both",
                    ));
                }
                let (runs, unfinished) = db.read(move |c| {
                    let mut sel = Vec::new();
                    if let Some(commit) = commit.as_deref() {
                        sel.push(jkb_core::check_run::Selector::Commit(commit));
                    }
                    if let Some(tree) = tree.as_deref() {
                        sel.push(jkb_core::check_run::Selector::Tree(tree));
                    }
                    Ok((
                        jkb_core::check_run::show(c, &repo, &sel)?,
                        jkb_core::check_run::show_unfinished(c, &repo, &sel)?,
                    ))
                })?;
                Response::CheckRuns { runs, unfinished }
            }
            Request::CheckReuse {
                repo,
                tree,
                command,
                cwd,
                base,
            } => Response::CheckReuse {
                reuse: db.read(move |c| {
                    jkb_core::check_run::reusable(c, &repo, &tree, &command, &cwd, base.as_deref())
                })?,
            },
            Request::CheckWaive { id, clear } => {
                let who = principal.label.clone();
                Response::CheckWaived {
                    run: Box::new(db.write_txn(actor, move |c, m| {
                        jkb_core::check_run::waive(c, m, id, &who, clear)
                    })?),
                }
            }
            Request::RemovalAdd { removal } => {
                let roots = self.file_roots.clone();
                Response::RemovalAdded {
                    id: db.write_txn_with(actor, move |c, m| {
                        removals::add(c, m, removal, actor, roots.as_ref())
                    })?,
                }
            }
            Request::RemovalList { after } => {
                let (records, next) = db.read_with(move |c| removals::list(c, after))?;
                Response::Removals { records, next }
            }
            Request::RemovalArchived { id, archive, at } => {
                let roots = self.file_roots.clone();
                Response::Changed {
                    changed: db.write_txn_with(actor, move |c, m| {
                        removals::archived(c, m, id, &archive, at, roots.as_ref())
                    })?,
                }
            }
            Request::RemovalCancel { ids } => {
                let roots = self.file_roots.clone();
                Response::RemovalsCancelled {
                    cancelled: db.write_txn_with(actor, move |c, m| {
                        removals::cancel(c, m, &ids, roots.as_ref())
                    })?,
                }
            }
            Request::RemovalCancelTask { uid, ids } => {
                let roots = self.file_roots.clone();
                let scope = principal.scope;
                Response::RemovalsCancelled {
                    cancelled: db.write_txn_with(actor, move |c, m| {
                        removals::cancel_task(c, m, &uid, &ids, roots.as_ref(), scope)
                    })?,
                }
            }
            Request::TaskLand { uid, landed } => {
                let roots = self.file_roots.clone();
                let who = principal.clone();
                Response::Landing {
                    landing: task_write(db, actor, uid, move |c, m, uid| {
                        let via = sessions::via_for_landing(
                            &jkb_core::Conn::of(c, m),
                            &who,
                            uid,
                            &landed,
                        )?;
                        sessions::land_via(c, m, uid, &landed, roots.as_ref(), via.as_ref())
                    })?,
                }
            }
            // Admission asked who may land; this asks what `task.land` itself would refuse before
            // recording — the same function, so the answer cannot drift from the record's.
            Request::TaskLandCheck { uid, landed } => {
                let roots = self.file_roots.clone();
                db.read_with(move |c| sessions::land_check(c, &uid, &landed, roots.as_ref()))?;
                Response::LandAdmitted {}
            }
            Request::TaskLanded { uid, landed } => {
                let roots = self.file_roots.clone();
                let who = principal.clone();
                Response::Landing {
                    landing: task_write(db, actor, uid, move |c, m, uid| {
                        let via = sessions::via_for_landing(
                            &jkb_core::Conn::of(c, m),
                            &who,
                            uid,
                            &landed,
                        )?;
                        sessions::landed_via(c, m, uid, &landed, roots.as_ref(), via.as_ref())
                    })?,
                }
            }
            Request::TaskReviewFile(ask) => {
                let (who, scope) = (principal.label.clone(), principal.scope);
                Response::ReviewFiled {
                    filed: db
                        .write_txn_with(actor, move |c, m| review::file(c, m, &ask, &who, scope))?,
                }
            }
            Request::TaskReviewRecord(ask) => {
                let roots = self.file_roots.clone();
                Response::ReviewRecorded {
                    recording: {
                        let who = principal.label.clone();
                        let scope = principal.scope;
                        // Only the operator records a round its findings reached the KB for some
                        // other way than a filing (a mount): what a round holds becomes the scope
                        // of the task's workers.
                        let operator = principal.is_operator();
                        db.write_txn_with(actor, move |c, m| {
                            let source = if operator {
                                jkb_core::reviews::RoundSource::AnyNamespace
                            } else {
                                jkb_core::reviews::RoundSource::Filed(&who)
                            };
                            review::record(c, m, &ask, roots.as_ref(), &who, scope, source)
                        })?
                    },
                }
            }
            Request::TaskReviewWaive { uid, sha } => {
                review::whole_landed_head("task.review_waive", &sha)?;
                let roots = self.file_roots.clone();
                let who = principal.label.clone();
                db.write_txn_with(actor, move |c, m| {
                    let id = tasks::writable(c, &uid, roots.as_ref())?;
                    jkb_core::reviews::waive(c, m, id, &sha, &who).map_err(ApiError::from)
                })?;
                Response::Applied {}
            }
            Request::TaskRanOnHost { uid, sha } => {
                review::whole_landed_head("task.ran_on_host", &sha)?;
                let roots = self.file_roots.clone();
                let who = principal.label.clone();
                db.write_txn_with(actor, move |c, m| {
                    let id = tasks::writable(c, &uid, roots.as_ref())?;
                    jkb_core::reviews::gate_on_host(c, m, id, &sha, &who).map_err(ApiError::from)
                })?;
                Response::Applied {}
            }
            Request::RoleGrant { role, task, agent } => {
                let p = principal.clone();
                let (grant, token) = db.write_txn_with(actor, move |c, m| {
                    rbac::grant(c, m, &p, &role, task.as_deref(), &agent)
                })?;
                Response::Granted { grant, token }
            }
            Request::RoleRevoke { id } => {
                let p = principal.clone();
                Response::Revoked {
                    count: db.write_txn_with(actor, move |c, m| rbac::revoke(c, m, &p, id))?,
                }
            }
            Request::RoleList { task, all } => Response::Grants {
                listing: db.read_with(move |c| rbac::list(c, task.as_deref(), all))?,
            },
            Request::RoleWhoami {} => {
                let p = principal.clone();
                Response::WhoAmI {
                    whoami: db.read_with(move |c| rbac::whoami(c, &p))?,
                }
            }
            Request::RoleBind {
                uid,
                channel,
                option,
            } => {
                // The task's binding was made by `admit`; what is left is to say the task is one this
                // client may write at all, and to bind the board point it names, if any.
                let roots = self.file_roots.clone();
                let u = uid.clone();
                db.read_with(move |c| tasks::writable(c, &u, roots.as_ref()).map(|_| ()))?;
                if channel.is_some() || option.is_some() {
                    let p = principal.clone();
                    let point = jkb_core::roles::Point { channel, option };
                    db.write_txn_with(actor, move |c, m| {
                        message_board::bind(c, m, &p, &uid, &point)
                    })?;
                }
                Response::Applied {}
            }
            Request::BoardPost {
                topic,
                channel,
                body,
                option,
                stance,
                to,
                reads,
                options,
                max_rounds,
                kind,
            } => {
                let p = principal.clone();
                let ask = jkb_core::message_board::PostAsk {
                    topic,
                    channel,
                    body,
                    option,
                    stance,
                    to,
                    reads,
                    options,
                    max_rounds,
                    kind,
                };
                Response::BoardPosted {
                    posted: db.write_txn_with(actor, move |c, m| {
                        message_board::post(c, m, &p, &ask, now)
                    })?,
                }
            }
            Request::BoardRead {
                topic,
                channel,
                kind,
                round,
                after,
            } => Response::BoardRead {
                board: db.read_with(move |c| {
                    message_board::read(
                        c,
                        &topic,
                        channel.as_deref(),
                        kind.as_deref(),
                        round.as_deref(),
                        after,
                    )
                })?,
            },
            Request::BoardTopics { subject } => Response::BoardTopics {
                topics: db.read_with(move |c| message_board::topics(c, subject.as_deref()))?,
            },
            Request::BoardCheck {
                topic,
                channel,
                until,
                count,
                after,
            } => {
                let p = principal.clone();
                Response::BoardChecked {
                    checked: db.read_with(move |c| {
                        message_board::check(
                            c,
                            &p,
                            &topic,
                            &channel,
                            until.as_deref(),
                            count,
                            after,
                        )
                    })?,
                }
            }
            Request::RoleMap { agent_type, role } => {
                let p = principal.clone();
                db.write_txn_with(actor, move |c, m| {
                    rbac::map(c, m, &p, &agent_type, role.as_deref())
                })?;
                Response::Applied {}
            }
            Request::RoleRotateContainer { keep } => {
                let (grant, token) = db.write_txn_with(actor, move |c, m| {
                    if let Some(t) = keep {
                        if let Some(g) = jkb_core::roles::resolve(c, &t)? {
                            if g.container {
                                return Ok::<_, ApiError>((g, t));
                            }
                        }
                    }
                    let (row, token) = jkb_core::roles::rotate_container(c, m)?;
                    Ok((row, token))
                })?;
                let grant = db.read_with(move |c| {
                    rbac::list(c, None, false)
                        .map(|l| l.grants.into_iter().find(|g| g.id == grant.id))
                })?;
                let grant = grant.ok_or_else(|| {
                    ApiError::with_code(ErrorCode::Internal, "the new credential vanished")
                })?;
                Response::Granted { grant, token }
            }
            Request::WorkflowShow { uid } => {
                let p = principal.clone();
                Response::Workflow {
                    workflow: Box::new(db.read_with(move |c| rbac::show(c, &p, &uid))?),
                }
            }
            Request::WorkflowFire {
                uid,
                event,
                reason,
                to,
                from,
                decisions,
                design_digest,
            } => {
                let p = principal.clone();
                let roots = self.file_roots.clone();
                Response::WorkflowMoved {
                    outcome: db.write_txn_with(actor, move |c, m| {
                        tasks::writable(c, &uid, roots.as_ref())?;
                        rbac::fire(
                            c,
                            m,
                            &p,
                            &rbac::FireAsk {
                                uid: &uid,
                                event: &event,
                                reason: reason.as_deref(),
                                to: to.as_deref(),
                                from: from.as_deref(),
                                decisions: decisions.as_deref(),
                                design_digest: design_digest.as_deref(),
                            },
                        )
                    })?,
                }
            }
            Request::WorkflowDeclare { uid, decisions } => {
                let p = principal.clone();
                let roots = self.file_roots.clone();
                db.write_txn_with(actor, move |c, m| {
                    tasks::writable(c, &uid, roots.as_ref())?;
                    rbac::declare(c, m, &p, &uid, &decisions)
                })?;
                Response::Applied {}
            }
            Request::WorkflowApprovals {
                session,
                task,
                after_row,
                limit,
            } => {
                let p = principal.clone();
                Response::Approvals {
                    approvals: db.read_with(move |c| {
                        rbac::approvals(
                            c,
                            &p,
                            session.as_deref(),
                            task.as_deref(),
                            after_row,
                            limit,
                        )
                    })?,
                }
            }
            Request::WorkflowWaiting {} => Response::Waiting {
                designs: db.read_with(rbac::waiting)?,
            },
            Request::WorkflowRevisit {
                uid,
                approval,
                note,
            } => {
                let p = principal.clone();
                let roots = self.file_roots.clone();
                Response::Revisited {
                    revisited: db.write_txn_with(actor, move |c, m| {
                        tasks::writable(c, &uid, roots.as_ref())?;
                        rbac::revisit(c, m, &p, &uid, approval, note.as_deref())
                    })?,
                }
            }
            Request::WorkflowObserve { uid } => {
                let p = principal.clone();
                let roots = self.file_roots.clone();
                Response::WorkflowMoved {
                    outcome: db.write_txn_with(actor, move |c, m| {
                        tasks::writable(c, &uid, roots.as_ref())?;
                        rbac::observe(c, m, &p, &uid)
                    })?,
                }
            }
            Request::WorkflowSet { uid, strategy } => {
                let a = principal.actor();
                let roots = self.file_roots.clone();
                db.write_txn_with(actor, move |c, m| {
                    let id = tasks::writable(c, &uid, roots.as_ref())?;
                    jkb_core::workflow::store::set_strategy(c, m, id, &strategy, &a)
                        .map_err(ApiError::from)
                })?;
                Response::Applied {}
            }
            Request::WorkflowDefine {
                name,
                describe,
                spec,
            } => Response::Defined {
                version: db.write_txn_with(actor, move |c, m| {
                    rbac::define(c, m, &name, &describe, &spec)
                })?,
            },
            Request::WorkflowStrategies {} => {
                let (strategies, default) = db.read_with(|c| rbac::strategies(c))?;
                Response::Strategies {
                    strategies,
                    default,
                    operator_kinds: rbac::operator_kinds(),
                }
            }
            Request::WorkflowGraph { uid, strategy } => Response::WorkflowGraph {
                graph: Box::new(db.read_with(move |c| {
                    workflows::graph(c, uid.as_deref(), strategy.as_deref())
                })?),
            },
            Request::WorkflowRoles { strategy } => Response::WorkflowRoles {
                roles: Box::new(db.read_with(move |c| workflows::roles(c, strategy.as_deref()))?),
            },
            Request::WorkflowAgents {} => Response::WorkflowAgents {
                agents: db.read_with(|c| workflows::list(c))?,
                roles: workflows::role_names(),
                agent_sets: workflows::agent_sets()?,
            },
            Request::WorkflowAgent {
                name,
                packaged,
                version,
                vars,
            } => {
                let (agent, rendered) = db.read_with(move |c| {
                    workflows::show(c, &name, packaged, version, vars.as_ref())
                })?;
                Response::WorkflowAgent {
                    agent: Box::new(agent),
                    rendered,
                    wrote: false,
                }
            }
            Request::WorkflowAgentCopy {
                from,
                packaged,
                as_name,
                edit,
            } => Response::WorkflowAgent {
                agent: Box::new({
                    let p = principal.label.clone();
                    db.write_txn_with(actor, move |c, m| {
                        workflows::copy(c, m, &p, &from, packaged, as_name.as_deref(), edit)
                    })?
                }),
                rendered: None,
                wrote: true,
            },
            Request::WorkflowAgentSet { name, edit } => {
                let p = principal.label.clone();
                let (agent, wrote) =
                    db.write_txn_with(actor, move |c, m| workflows::set(c, m, &p, &name, edit))?;
                Response::WorkflowAgent {
                    agent: Box::new(agent),
                    rendered: None,
                    wrote,
                }
            }
            Request::DesignList {
                repo,
                review,
                retired,
            } => Response::Designs {
                designs: db
                    .read_with(move |c| designs::list(c, repo.as_deref(), review, retired))?,
            },
            Request::DesignRetire { uid } => Response::Designs {
                designs: db.write_txn_with(actor, move |c, m| designs::retire(c, m, &uid))?,
            },
            Request::DesignRestore { uid } => Response::Designs {
                designs: db.write_txn_with(actor, move |c, m| designs::restore(c, m, &uid))?,
            },
            Request::DesignCreate {
                repo,
                title,
                body,
                under,
                task,
            } => {
                let p = principal.clone();
                Response::DesignCreated {
                    design: db.write_txn_with(actor, move |c, m| {
                        let who = designs::writer(c, &p, task.as_deref())?;
                        designs::create(c, m, &repo, &title, &body, under.as_deref(), &who)
                    })?,
                }
            }
            Request::DesignMove { uid, under, task } => {
                let p = principal.clone();
                Response::DesignMeta {
                    design: db.write_txn_with(actor, move |c, m| {
                        let who = designs::writer(c, &p, task.as_deref())?;
                        designs::nest(c, m, &uid, &under, &who)
                    })?,
                }
            }
            Request::DesignSplit {
                uid,
                base,
                level,
                task,
            } => {
                let p = principal.clone();
                Response::DesignSplit {
                    split: db.write_txn_with(actor, move |c, m| {
                        let who = designs::writer(c, &p, task.as_deref())?;
                        designs::split(c, m, &uid, &base, level, &who)
                    })?,
                }
            }
            Request::DesignExport { uid, repo } => Response::DesignExports {
                exports: db
                    .read_with(move |c| designs::export(c, uid.as_deref(), repo.as_deref()))?,
            },
            Request::DesignTarget { uid, path } => Response::DesignMeta {
                design: db
                    .write_txn_with(actor, move |c, m| designs::set_target(c, m, &uid, &path))?,
            },
            Request::DesignHistory { uid, history } => Response::DesignMeta {
                design: db
                    .write_txn_with(actor, move |c, m| designs::set_history(c, m, &uid, history))?,
            },
            Request::DesignGrantRecord { design, task } => {
                let (d, t) = (design.clone(), task.clone());
                let granted =
                    db.write_txn_with(actor, move |c, m| designs::grant_record(c, m, &d, &t))?;
                Response::RecordGranted {
                    design,
                    task,
                    granted,
                }
            }
            Request::DesignSources { uid, sources } => Response::DesignMeta {
                design: db
                    .write_txn_with(actor, move |c, m| designs::add_sources(c, m, &uid, sources))?,
            },
            Request::DesignCat { uid } => Response::DesignText {
                design: Box::new(db.read_with(move |c| designs::cat(c, &uid))?),
            },
            Request::DesignState { uid, since } => {
                let (update, version, self_approved) = db.read_with(move |c| {
                    let (update, version) = designs::state(c, &uid, since.as_deref())?;
                    let marks = jkb_core::design::self_approval::mark_count(
                        c,
                        jkb_core::design::design_id(c, &uid)?,
                    )?;
                    Ok::<_, ApiError>((update, version, marks))
                })?;
                Response::DesignUpdate {
                    update,
                    seq: version.seq,
                    version: version.token(),
                    self_approved,
                }
            }
            Request::DesignThreads { uid } => {
                let (threads, version) = db.read_with(move |c| designs::threads(c, &uid))?;
                Response::DesignThreadList { threads, version }
            }
            Request::DesignThreadStart {
                uid,
                base,
                find,
                occurrence,
                start,
                end,
                text,
            } => {
                let words = designs::words(find, occurrence, start, end)?;
                let who = principal.clone();
                Response::DesignThread {
                    thread: Box::new(db.write_txn_with(actor, move |c, m| {
                        designs::thread_start(c, m, &uid, &base, &words, &who, &text)
                    })?),
                }
            }
            Request::DesignThreadReply { thread, text } => {
                let who = principal.clone();
                Response::DesignThread {
                    thread: Box::new(db.write_txn_with(actor, move |c, m| {
                        designs::thread_reply(c, m, &thread, &who, &text)
                    })?),
                }
            }
            Request::DesignThreadResolve { thread } => {
                let who = principal.clone();
                Response::DesignThread {
                    thread: Box::new(db.write_txn_with(actor, move |c, m| {
                        designs::thread_resolve(c, m, &thread, &who)
                    })?),
                }
            }
            Request::DesignApproveSelection {
                uid,
                base,
                find,
                occurrence,
                start,
                end,
            } => {
                let words = designs::words(find, occurrence, start, end)?;
                let who = principal.clone();
                let (span, warnings) =
                    designs::approve_then_end_requests(db, actor, principal, now, move |c, m| {
                        designs::approve_selection(c, m, &uid, &base, &words, &who)
                    })?;
                Response::DesignSpan {
                    span: Box::new(span),
                    warnings,
                }
            }
            Request::DesignSpans { uid } => Response::DesignSpans {
                spans: db.read_with(move |c| designs::spans(c, &uid))?,
            },
            Request::DesignApply { uid, update, task } => {
                let p = principal.clone();
                Response::DesignWritten {
                    written: db.write_txn_with(actor, move |c, m| {
                        let who = designs::writer(c, &p, task.as_deref())?;
                        designs::apply(c, m, &uid, &update, &who)
                    })?,
                }
            }
            Request::DesignEdit {
                uid,
                base,
                edit,
                task,
            } => {
                let p = principal.clone();
                Response::DesignWritten {
                    written: db.write_txn_with(actor, move |c, m| {
                        let who = designs::writer(c, &p, task.as_deref())?;
                        designs::edit(c, m, &uid, &base, edit, &who)
                    })?,
                }
            }
            Request::DesignSpan {
                uid,
                base,
                find,
                occurrence,
                reviewer,
                task,
            } => {
                let ask = designs::SpanAsk {
                    uid,
                    base,
                    find,
                    occurrence,
                    reviewer,
                };
                let p = principal.clone();
                Response::DesignWritten {
                    written: db.write_txn_with(actor, move |c, m| {
                        let who = designs::writer(c, &p, task.as_deref())?;
                        designs::span(c, m, &ask, &who)
                    })?,
                }
            }
            Request::DesignApprove { span, base } => {
                let who = principal.clone();
                let (span, warnings) =
                    designs::approve_then_end_requests(db, actor, principal, now, move |c, m| {
                        designs::approve(c, m, &span, &base, &who)
                    })?;
                Response::DesignSpan {
                    span: Box::new(span),
                    warnings,
                }
            }
            Request::DesignApproveChange { span, change, base } => {
                let who = principal.clone();
                Response::DesignSettled {
                    settled: db.write_txn_with(actor, move |c, m| {
                        designs::approve_change(c, m, &span, &change, &base, &who)
                    })?,
                }
            }
            Request::DesignApproveChanges { uid, base, change } => {
                let who = principal.clone();
                let mut settled = db.write_txn_with(actor, move |c, m| {
                    designs::approve_changes(c, m, &uid, &base, change.as_deref(), &who)
                })?;
                settled.warnings = designs::end_requests(db, actor, principal, now, &settled.spans);
                Response::DesignSettled { settled }
            }
            Request::DesignRequestChanges {
                uid,
                base,
                change,
                start,
                end,
                note,
            } => {
                let target = designs::push_target(change.as_deref(), start, end)?;
                let who = principal.clone();
                Response::DesignPushed {
                    pushed: db.write_txn_with(actor, move |c, m| {
                        designs::request_changes(
                            c,
                            m,
                            &uid,
                            &base,
                            target.as_ref(),
                            note.as_deref(),
                            &who,
                        )
                    })?,
                }
            }
            Request::DesignUndoChange {
                uid,
                base,
                change,
                start,
                end,
                note,
                task,
            } => {
                let target =
                    designs::push_target(change.as_deref(), start, end)?.ok_or_else(|| {
                        ApiError::with_code(
                        ErrorCode::Invalid,
                        "name the change to undo: `change` (its handle), or `start` and `end` for \
                         new text — there is no undo of every change",
                    )
                    })?;
                let p = principal.clone();
                Response::DesignPushed {
                    pushed: db.write_txn_with(actor, move |c, m| {
                        let who = designs::writer(c, &p, task.as_deref())?;
                        designs::undo_change(c, m, &uid, &base, &target, note.as_deref(), &who)
                    })?,
                }
            }
            Request::DesignSendBack {
                span,
                change,
                base,
                task,
            } => {
                let p = principal.clone();
                Response::DesignSettled {
                    settled: db.write_txn_with(actor, move |c, m| {
                        let who = designs::writer(c, &p, task.as_deref())?;
                        designs::send_back(c, m, &span, &change, &base, &who)
                    })?,
                }
            }
            Request::DesignStage { span, step } => Response::DesignSpan {
                span: Box::new(
                    db.write_txn_with(actor, move |c, m| designs::stage(c, m, &span, &step))?,
                ),
                warnings: Vec::new(),
            },
            Request::DesignPlanCreate { uid, title, steps } => Response::DesignPlan {
                plan: Box::new(db.write_txn_with(actor, move |c, m| {
                    designs::plans::create(c, m, &uid, &title, &steps)
                })?),
            },
            Request::DesignPlanStep { plan, text } => Response::DesignPlan {
                plan: Box::new(db.write_txn_with(actor, move |c, m| {
                    designs::plans::add_step(c, m, &plan, &text)
                })?),
            },
            Request::DesignPlanSplitStep {
                step,
                text,
                uids,
                dry_run,
            } => match db.write_txn_with(actor, move |c, m| {
                designs::plans::split_step(c, m, &step, &text, &uids, dry_run)
            }) {
                Ok(plan) => Response::DesignPlan {
                    plan: Box::new(plan),
                },
                Err(designs::plans::SplitFailure::DryRun(plan)) => Response::DesignPlan { plan },
                Err(designs::plans::SplitFailure::Refused(e)) => return Err(e),
            },
            Request::DesignPlan { plan } => Response::DesignPlan {
                plan: Box::new(db.read_with(move |c| designs::plans::show(c, &plan))?),
            },
            Request::DesignPlans { uid, all } => Response::DesignPlans {
                list: Box::new(db.read_with(move |c| designs::plans::list(c, &uid, all))?),
            },
            Request::DesignPrompt { ask } => {
                // Taking over an ended session's claims writes (the reclaims), in the one
                // transaction that builds the prompt; every other ask only reads.
                let answer = if ask.takes_over() {
                    db.write_txn_with(actor, move |c, m| designs::prompt(c, Some(m), &ask))?
                } else {
                    db.read_with(move |c| designs::prompt(c, None, &ask))?
                };
                match answer {
                    designs::PromptAnswer::Discuss(prompt) => Response::DesignPrompt {
                        prompt: Box::new(prompt),
                    },
                    designs::PromptAnswer::Work(prompt) => Response::DesignWorkPrompt {
                        prompt: Box::new(prompt),
                    },
                    designs::PromptAnswer::New(prompt) => Response::DesignNewPrompt {
                        prompt: Box::new(prompt),
                    },
                }
            }
            Request::DesignPromptRecord {
                uid,
                session,
                cwd,
                launch,
                subject,
                quote,
                title,
            } => {
                let (prompt, wrote) = db.write_txn_with(actor, move |c, m| {
                    designs::prompts::record(
                        c,
                        m,
                        designs::prompts::RecordAsk {
                            uid,
                            session,
                            cwd,
                            launch,
                            subject,
                            quote,
                            title,
                        },
                    )
                })?;
                Response::DesignPromptRecorded {
                    prompt: Box::new(prompt),
                    wrote,
                }
            }
            Request::DesignPrompts { uid, repo } => {
                let prompts = match (uid.clone(), repo.clone()) {
                    (Some(uid), None) => db.read_with(move |c| designs::prompts::list(c, &uid))?,
                    (None, Some(repo)) => {
                        db.read_with(move |c| designs::prompts::list_repo(c, &repo))?
                    }
                    _ => {
                        return Err(ApiError::with_code(
                            ErrorCode::Invalid,
                            "design.prompts takes exactly one of `uid` and `repo`",
                        ))
                    }
                };
                Response::DesignPrompts { uid, repo, prompts }
            }
            Request::DesignPromptOf { session } => {
                let prompt = db.read_with({
                    let session = session.clone();
                    move |c| designs::prompts::of_session(c, &session)
                })?;
                Response::DesignPromptOf {
                    session,
                    prompt: prompt.map(Box::new),
                }
            }
            Request::TimelineSessions {} => Response::TimelineSessions {
                overview: Box::new(db.read_with(move |c| timeline::sessions(c, now))?),
            },
            Request::TimelineSession {
                session,
                after,
                before,
                newest,
                limit,
            } => Response::TimelineSession {
                timeline: Box::new(db.read_with(move |c| {
                    let page = timeline::SessionPage::of(
                        after.as_deref(),
                        before.as_deref(),
                        newest,
                        limit,
                    )?;
                    timeline::session(c, &session, page, now)
                })?),
            },
            Request::TimelineTask { uid, after } => Response::TimelineTask {
                task: Box::new(db.read_with(move |c| timeline::task(c, &uid, after.as_deref()))?),
            },
            Request::TimelinePlan { uid } => Response::TimelinePlan {
                plan: Box::new(db.read_with(move |c| timeline::plan(c, &uid))?),
            },
            Request::TraceTask { uid } => {
                let spool = trace_spool(now - trace_window_ms(), now);
                Response::Trace {
                    trace: Box::new(db.read_with(move |c| {
                        jkb_core::trace::fold::task_trace(
                            c,
                            &spool.records,
                            spool.skipped,
                            &uid,
                            now,
                        )
                    })?),
                }
            }
            Request::TraceSession { session } => {
                if !jkb_types::is_session_id(&session) {
                    return Err(ApiError::bad_request(format!(
                        "`{session}` is not a session id"
                    )));
                }
                let spool = trace_spool(now - trace_window_ms(), now);
                Response::Trace {
                    trace: Box::new(db.read_with(move |c| {
                        jkb_core::trace::fold::session_trace(
                            c,
                            &spool.records,
                            spool.skipped,
                            &session,
                            now,
                        )
                    })?),
                }
            }
            Request::TraceReport { since_ms } => {
                if since_ms > now || now - since_ms > trace_window_ms() {
                    return Err(ApiError::bad_request(format!(
                        "trace.report reads at most the last {} days, ending now",
                        jkb_core::trace::spool::RETAIN_DAYS_DEFAULT
                    )));
                }
                let spool = trace_spool(since_ms, now);
                Response::TraceReport {
                    report: Box::new(db.read_with(move |c| {
                        jkb_core::trace::report::report(
                            c,
                            &spool.records,
                            spool.skipped,
                            since_ms,
                            now,
                        )
                    })?),
                }
            }
            Request::TraceStatus {} => {
                let live = match &self.tickets {
                    Some(t) => t.acting()?,
                    None => Vec::new(),
                };
                // Two days: a running agent's tokens so far, without reading the month.
                let spool = trace_spool(now - 2 * 86_400_000, now);
                Response::TraceStatus {
                    status: Box::new(db.read_with(move |c| {
                        jkb_core::trace::status::agents_now(
                            c,
                            &spool.records,
                            spool.skipped,
                            &live,
                            now,
                        )
                    })?),
                }
            }
            Request::SessionSummary { sessions } => {
                let live = match &self.tickets {
                    Some(t) => t.acting()?,
                    None => Vec::new(),
                };
                Response::SessionSummaries {
                    sessions: db.read_with(move |c| timeline::summary(c, &sessions, &live, now))?,
                }
            }
            Request::StagingRetire(ask) => {
                let retired = if ask.apply {
                    db.write_txn_with(actor, move |c, m| staging::retire(c, Some(m), &ask))?
                } else {
                    db.read_with(move |c| staging::retire(c, None, &ask))?
                };
                Response::StagingRetired { retired }
            }
            Request::StagingHistory(ask) => {
                let now = mq::now_ms();
                Response::StagingHistoryRecorded {
                    changed: db.write_txn_with(actor, move |c, m| {
                        staging::record_history(c, m, &ask, now)
                    })?,
                }
            }
            Request::WorkFloor(ask) => {
                let live = match &self.tickets {
                    Some(t) => t.acting()?,
                    None => Vec::new(),
                };
                Response::WorkFloor {
                    floor: db.read_with(move |c| {
                        jkb_core::work_floor::floor(c, &ask, &live, now).map_err(ApiError::from)
                    })?,
                }
            }
            Request::DesignCompact { uid } => {
                let done = db.write_txn_with(actor, move |c, m| {
                    jkb_core::design::compact(c, m, &uid).map_err(ApiError::from)
                })?;
                Response::DesignCompacted {
                    through: done.through,
                    removed: done.removed,
                }
            }
            Request::AttestMint {
                session,
                agent_id,
                tool_use_id,
                agent_type,
                command_digest,
            } => {
                let tickets = self.tickets.as_ref().ok_or_else(|| {
                    ApiError::with_code(
                        ErrorCode::Unsupported,
                        "attestation tickets are minted by jkb serve, not an in-process backend",
                    )
                })?;
                let token = rbac::mint_ticket(
                    tickets,
                    principal,
                    &session,
                    agent_id.as_deref(),
                    agent_type.as_deref(),
                    &tool_use_id,
                    command_digest.as_deref(),
                )?;
                // A Bash call's `PreToolUse`: the subagent is active from the start of the call, which
                // may run for minutes before its `PostToolUse`.
                if let Some(agent) = &agent_id {
                    note_active(db, actor, &session, agent, agent_type.as_deref(), now);
                }
                Response::Ticket { token }
            }
            Request::AttestMayEdit {
                session,
                agent_id,
                agent_type,
            } => {
                let p = principal.clone();
                Response::MayEdit {
                    may: db.read_with(move |c| {
                        rbac::may_edit(c, &p, &session, agent_id.as_deref(), agent_type.as_deref())
                    })?,
                }
            }
            Request::AttestActive {
                session,
                agent_id,
                agent_type,
            } => Response::Active {
                recorded: record_active(
                    db,
                    actor,
                    &session,
                    &agent_id,
                    agent_type.as_deref(),
                    now,
                )?,
            },
            Request::SessionPulse { pulses } => Response::Pulsed {
                stored: db.write_txn(actor, move |c, m| {
                    jkb_core::claude_session::pulse(c, m, &pulses, now)
                })?,
            },
            Request::AttestPark {
                session,
                tool_use_id,
            } => {
                let tickets = self.tickets.as_ref().ok_or_else(|| {
                    ApiError::with_code(
                        ErrorCode::Unsupported,
                        "attestation tickets are parked by jkb serve, not an in-process backend",
                    )
                })?;
                Response::TicketsReleased {
                    count: rbac::park_ticket(tickets, principal, &session, &tool_use_id)?,
                }
            }
            Request::AttestRelease {
                session,
                agent_id,
                tool_use_id,
            } => {
                // A subagent's stop, in the same op: its end, recorded for the session card — a
                // finished subagent no longer counts as one running (the Sessions design, "A helper
                // agent counts while it runs") — and its undelivered run-request results, which
                // become the session's to hear, at once.
                // An empty agent id names no subagent: like none, it records nothing (it would fail
                // `subagent_ended`'s validation).
                //
                // The end and the tickets are two steps, and neither failing skips the other: the
                // end first, its result held while the tickets are released, so a ticket-store error
                // cannot lose the end and a database error cannot leave a stopped subagent's
                // tickets live. The first error is the op's.
                let ended = match (agent_id.as_deref().filter(|a| !a.is_empty()), &tool_use_id) {
                    (Some(agent), None) => {
                        let (session, agent) = (session.clone(), agent.to_owned());
                        db.write_txn(actor, move |c, m| {
                            jkb_core::claude_session::subagent_ended(c, m, &session, &agent, now)?;
                            jkb_core::exec_delivery::agent_gone(c, &session, &agent, now)
                        })
                        .map(drop)
                    }
                    _ => Ok(()),
                };
                let released = match &self.tickets {
                    Some(t) => t.release(&session, agent_id.as_deref(), tool_use_id.as_deref()),
                    None => Ok(0),
                };
                // A subagent's stop, or the session's end, also ends its CI watch credentials:
                // `jkb ci wait` runs in the background past the call that started it, but not past
                // the agent. A check run's finish key is not touched: it is the row's, and outlives
                // the agent by up to a day.
                let watches = match tool_use_id {
                    None => self
                        .watch_credentials
                        .release(&session, agent_id.as_deref())
                        .map(drop),
                    Some(_) => Ok(()),
                };
                ended?;
                watches?;
                Response::TicketsReleased { count: released? }
            }
            Request::TaskClaims { after } => {
                let (claims, next) = db.read_with(move |c| claims::claims(c, after))?;
                Response::Claims { claims, next }
            }
            Request::TaskReclaim { dead } => {
                let roots = self.file_roots.clone();
                Response::Reclaimed {
                    reclaimed: db.write_txn_with(actor, move |c, m| {
                        // Served with file roots means served to a client of `jkb serve`, which runs
                        // here: this process's host is the daemon's.
                        let server_host = jkb_core::host::name();
                        let asker = match &roots {
                            Some(roots) => claims::Asker::Remote {
                                server_host: &server_host,
                                roots,
                            },
                            None => claims::Asker::Local,
                        };
                        claims::reclaim(c, m, &dead, asker)
                    })?,
                }
            }
            Request::OnboardStatus { repo } => Response::Onboarding {
                status: db.read_with(move |c| onboard::status(c, &repo))?,
            },
            Request::TaskUnplanned { repo, limit, of } => Response::Unplanned {
                list: db.read_with(move |c| tasks::unplanned(c, repo.as_deref(), limit, &of))?,
            },
            Request::TaskBoard {
                repo,
                plan,
                no_plan,
                step,
                strategy,
                claimed,
                settled,
                limit,
                lane,
                state,
                offset,
            } => {
                let mut filter = tasks::board_filter(
                    repo, plan, no_plan, step, strategy, claimed, settled, limit,
                )?;
                filter.lane = lane;
                filter.state = state;
                filter.offset = offset;
                let roles = principal.roles.clone();
                Response::Board {
                    board: Box::new(db.read_with(move |c| tasks::board(c, &roles, &filter))?),
                }
            }
            Request::QueueShow { repo, global } => {
                if repo.is_none() && !global {
                    Response::Queues {
                        queues: Box::new(
                            db.read_with(|c| jkb_core::queue::show_all(c).map_err(ApiError::from))?,
                        ),
                    }
                } else {
                    let scope = queue::scope(repo.as_deref(), global)?;
                    Response::Queue {
                        queue: Box::new(db.read_with(move |c| {
                            jkb_core::queue::show(c, &scope).map_err(ApiError::from)
                        })?),
                    }
                }
            }
            Request::QueuePrompt { repo, global } => {
                let scope = queue::scope(repo.as_deref(), global)?;
                Response::QueuePrompt {
                    prompt: db.read_with(move |c| {
                        jkb_core::queue::prompt(c, &scope).map_err(ApiError::from)
                    })?,
                }
            }
            Request::QueuePropose {
                repo,
                global,
                against,
                entries,
            } => {
                let scope = queue::scope(repo.as_deref(), global)?;
                let by = principal.actor().principal;
                queue_written(db.write_txn_with(actor, move |c, m| {
                    jkb_core::queue::propose(c, m, &scope, against, entries, &by)
                        .map_err(ApiError::from)
                })?)
            }
            Request::QueueAccept {
                repo,
                global,
                proposal,
            } => {
                let scope = queue::scope(repo.as_deref(), global)?;
                queue_written(db.write_txn_with(actor, move |c, m| {
                    jkb_core::queue::accept(c, m, &scope, proposal).map_err(ApiError::from)
                })?)
            }
            Request::QueueReject {
                repo,
                global,
                proposal,
            } => {
                let scope = queue::scope(repo.as_deref(), global)?;
                queue_written(db.write_txn_with(actor, move |c, m| {
                    jkb_core::queue::reject(c, m, &scope, proposal).map_err(ApiError::from)
                })?)
            }
            Request::QueuePin {
                repo,
                global,
                uid,
                expected,
            } => {
                let scope = queue::scope(repo.as_deref(), global)?;
                queue_written(db.write_txn_with(actor, move |c, m| {
                    jkb_core::queue::pin(c, m, &scope, &uid, expected).map_err(ApiError::from)
                })?)
            }
            Request::QueueUnpin {
                repo,
                global,
                uid,
                expected,
            } => {
                let scope = queue::scope(repo.as_deref(), global)?;
                queue_written(db.write_txn_with(actor, move |c, m| {
                    jkb_core::queue::unpin(c, m, &scope, &uid, expected).map_err(ApiError::from)
                })?)
            }
            Request::QueueMove {
                repo,
                global,
                uid,
                to,
                expected,
            } => {
                let scope = queue::scope(repo.as_deref(), global)?;
                queue_written(db.write_txn_with(actor, move |c, m| {
                    jkb_core::queue::move_to(c, m, &scope, &uid, to, expected)
                        .map_err(ApiError::from)
                })?)
            }
            Request::TaskStaging { repo, all } => {
                let (tasks, truncated) = db.read_with(move |c| {
                    let tasks = staging::staging(c, &repo, all, &mut budget)?;
                    Ok::<_, ApiError>((tasks, budget.exhausted()))
                })?;
                Response::StagingTasks { tasks, truncated }
            }
            Request::ItemShow { uid, preview } => Response::Item {
                item: Box::new(db.read_with(move |c| items::show(c, &uid, preview))?),
            },
            Request::ItemRm { uid, force } => {
                let roots = self.file_roots.clone();
                Response::ItemRemoved {
                    removed: db.write_txn_with(actor, move |c, m| {
                        items::remove(c, m, &uid, force, roots.as_ref())
                    })?,
                }
            }
            Request::KbRelated {
                uid,
                edges,
                depth,
                direction,
            } => {
                let (rows, truncated, at_node_cap) = db.read_with(move |c| {
                    let (rows, capped) =
                        items::related(c, &uid, &edges, depth, direction, &mut budget)?;
                    Ok::<_, ApiError>((rows, budget.exhausted(), capped))
                })?;
                Response::Related {
                    rows,
                    truncated,
                    at_node_cap,
                }
            }
            Request::KbBlobs { contains, limit } => {
                let (blobs, truncated) = db.read_with(move |c| {
                    let blobs = items::blobs(c, contains.as_deref(), limit, &mut budget)?;
                    Ok::<_, ApiError>((blobs, budget.exhausted()))
                })?;
                Response::Blobs { blobs, truncated }
            }
            Request::KbBlob { prefix } => {
                let (hash, text) = db.read_with(move |c| items::blob_text(c, &prefix))?;
                Response::Blob { hash, text }
            }
            Request::InvRead(ask) => {
                let (answer, truncated) = db.read_with(move |c| {
                    let answer = inv::read(c, &ask, &mut budget)?;
                    Ok::<_, ApiError>((answer, budget.exhausted()))
                })?;
                Response::Inv { answer, truncated }
            }
            Request::InvWrite(ask) => {
                let roots = self.file_roots.clone();
                Response::Inv {
                    answer: db.write_txn_with(actor, move |c, m| {
                        inv::write(c, m, &ask, roots.as_ref())
                    })?,
                    truncated: false,
                }
            }
            Request::TaskPrFacts { uid } => {
                let roots = self.file_roots.clone();
                Response::PrFacts {
                    facts: db.read_with(move |c| prs::facts(c, &uid, roots.as_ref()))?,
                }
            }
            Request::TaskOpenInRepo { repo } => {
                let (uids, truncated) = db.read_with(move |c| {
                    let uids = prs::open_in_repo(c, &repo, &mut budget)?;
                    Ok::<_, ApiError>((uids, budget.exhausted()))
                })?;
                Response::Uids { uids, truncated }
            }
            Request::TaskPrRecord { uid, number } => {
                let roots = self.file_roots.clone();
                task_write(db, actor, uid, move |c, m, uid| {
                    prs::record(c, m, uid, number, roots.as_ref())
                })?;
                Response::Applied {}
            }
            Request::TaskPrAbsent {
                uid,
                branch,
                remote_head,
            } => {
                let roots = self.file_roots.clone();
                task_write(db, actor, uid, move |c, m, uid| {
                    prs::record_absent(c, m, uid, &branch, remote_head.as_deref(), roots.as_ref())
                })?;
                Response::Applied {}
            }
            Request::TaskCloseMerged {
                uid,
                merged,
                observed,
                pr,
                head,
                dry_run,
            } => {
                let roots = self.file_roots.clone();
                let ask = prs::CloseAsk {
                    merged,
                    observed,
                    pr,
                    head,
                    dry_run,
                };
                Response::Closed {
                    refusal: task_write(db, actor, uid, move |c, m, uid| {
                        prs::close_merged(c, m, uid, &ask, roots.as_ref())
                    })?,
                }
            }
            Request::KbContext { item, n } => {
                let reads = db.clone();
                let chunks = kb::context(&reads, item, n, &mut budget)?;
                Response::Context {
                    chunks,
                    truncated: budget.exhausted(),
                }
            }
            Request::ViewList {} => {
                let (views, truncated) = db.read_with(move |c| {
                    let views = kb::views(c, &mut budget)?;
                    Ok::<_, ApiError>((views, budget.exhausted()))
                })?;
                Response::Views { views, truncated }
            }
            Request::ViewRun { name, limit } => {
                let (items, truncated) = db.read_with(move |c| {
                    let items = kb::run_view(c, &name, limit, &mut budget)?;
                    Ok::<_, ApiError>((items, budget.exhausted()))
                })?;
                Response::Items { items, truncated }
            }
            Request::NsList { scope } => {
                let (paths, truncated) = db.read_with(move |c| {
                    let paths = namespaces::list(c, scope.as_deref(), &mut budget)?;
                    Ok::<_, ApiError>((paths, budget.exhausted()))
                })?;
                Response::Namespaces { paths, truncated }
            }
            Request::NsMv { from, to } => {
                let roots = self.file_roots.clone();
                Response::Moved {
                    count: db.write_txn_with(actor, move |c, m| {
                        namespaces::mv(c, m, &from, &to, roots.as_ref())
                    })?,
                }
            }
            Request::NsStep { path, step } => Response::Mapped {
                before: db.write_txn(actor, move |c, m| {
                    jkb_core::plan::map_namespace(c, m, &path, step.as_deref())
                })?,
            },
            Request::KbHistory { path, home } => {
                let server_home = std::env::var_os("HOME").map(std::path::PathBuf::from);
                let (uri, versions, truncated) = db.read_with(move |c| {
                    let (uri, versions) =
                        items::history(c, &path, &home, server_home.as_deref(), &mut budget)?;
                    Ok::<_, ApiError>((uri, versions, budget.exhausted()))
                })?;
                Response::Versions {
                    uri,
                    versions,
                    truncated,
                }
            }
            Request::KbHealth {} => Response::Health {
                health: db.read_with(|c| health::health(c))?,
            },
            Request::TaskReviewFindings { namespaces } => Response::ReviewFindings {
                findings: db.read_with(move |c| sessions::review_findings(c, &namespaces))?,
            },
            Request::RemovalDrop { id } => {
                let roots = self.file_roots.clone();
                Response::Changed {
                    changed: db.write_txn_with(actor, move |c, m| {
                        removals::drop_record(c, m, id, roots.as_ref())
                    })?,
                }
            }
            Request::LeaseGet { name } => Response::Lease {
                lease: db.read_with(move |c| removals::lease_get(c, &name))?,
            },
            Request::LeaseTake {
                name,
                holder,
                displace,
            } => Response::Changed {
                changed: db.write_txn_with(actor, move |c, m| {
                    removals::lease_take(c, m, &name, &holder, displace.as_deref())
                })?,
            },
            Request::LeaseRelease { name, holder } => Response::Changed {
                changed: db.write_txn_with(actor, move |c, m| {
                    removals::lease_release(c, m, &name, &holder)
                })?,
            },
            Request::LeaseBreak { name } => {
                let roots = self.file_roots.clone();
                Response::LeaseBroken {
                    holder: db.write_txn_with(actor, move |c, m| {
                        removals::lease_break(c, m, &name, roots.as_ref())
                    })?,
                }
            }
            Request::TaskSubtasks { uid, all } => {
                let (children, truncated) = db.read_with(move |c| {
                    let children = kb::subtasks(c, &uid, all, &mut budget)?;
                    Ok::<_, ApiError>((children, budget.exhausted()))
                })?;
                Response::Children {
                    children,
                    truncated,
                }
            }
        })
    }
}

/// A `queue.*` write's answer: the queue as it reads after the write.
fn queue_written(queue: queue::QueueView) -> Response {
    Response::Queue {
        queue: Box::new(queue),
    }
}

/// Whether an `mq` group, poll or ack on `topic` is the operator's on the run-request index
/// ([`jkb_core::exec::INDEX_TOPIC`]): the one reserved topic a consumer group may be kept on, and
/// only by the operator. Anyone else's falls through to `mq`, which refuses every `exec/` topic.
/// Whether a queue op on `topic` for `group` by `principal` is one on the run-request index, served
/// through `jkb_core::exec`'s index functions: the operator's groups (Code Factory's live queue), and
/// a dev container forwarder's (`jkb exec forward`), which the container's own credential keeps
/// under [`jkb_core::exec::INBOX_GROUP_PREFIX`] — the one widening of the rule that `exec/` topics are
/// read by no queue op. Anyone else, any other group of the credential's, and every other `exec/`
/// topic fall through to `mq`, which refuses them as reserved.
fn exec_index(principal: &rbac::Principal, topic: &str, group: &str) -> bool {
    topic == jkb_core::exec::INDEX_TOPIC
        && (principal.is_operator()
            || (matches!(&principal.kind, rbac::PrincipalKind::Grant(g) if g.container)
                && group.starts_with(jkb_core::exec::INBOX_GROUP_PREFIX)))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod step_cap_tests;

/// The client the tests speak for stands in a checkout of repo `t`, as `jkb` run inside a mounted
/// repo does: a new task with no `--under` is filed in `t`'s Open work › Inbox, which is what a
/// task outside any repo cannot be.
#[cfg(test)]
pub(crate) mod test_repo {
    use serde_json::Value;

    /// Where repo `t` is checked out: the `cwd` a request is sent from.
    pub(crate) const DIR: &str = "/jkb-test/repo-t";

    /// `r`, sent from inside repo `t` when it is a `task.add` naming no `cwd` of its own — with `t`
    /// mounted in `b`'s database at [`DIR`] for it. A request that names a `cwd` (`/nowhere`, to
    /// stand outside every repo) is left as it is. Any other repo a request names is unknown until
    /// a test says otherwise ([`know`]), so a test can meet the refusal of a mistyped repo.
    pub(crate) fn in_repo(b: &super::LocalBackend, mut r: Value) -> Value {
        if r.get("op").and_then(Value::as_str) == Some("task.add") && r.get("cwd").is_none() {
            mount(&b.db);
            r["cwd"] = Value::from(DIR);
        }
        r
    }

    /// Make each of `repos` one the knowledge base knows, as one with them mounted does: its
    /// `repos/<repo>` namespace exists. Asked for by each test that files under a repo of its own.
    pub(crate) fn know(db: &jkb_core::Db, repos: &[&str]) {
        let repos: Vec<String> = repos.iter().map(|r| (*r).to_owned()).collect();
        db.write_txn("t", move |c, m| {
            for repo in &repos {
                jkb_core::ns::ensure(c, m, &format!("repos/{repo}"))?;
            }
            Ok(())
        })
        .unwrap();
    }

    /// Mount `repos/t` at [`DIR`] in `db`, once.
    pub(crate) fn mount(db: &jkb_core::Db) {
        mount_repo(db, "t", DIR);
    }

    /// Mount `repos/<repo>` at `dir` in `db`, once: a request sent with `cwd` `dir` stands in it.
    pub(crate) fn mount_repo(db: &jkb_core::Db, repo: &str, dir: &str) {
        let (path, uri) = (format!("repos/{repo}"), format!("file://{dir}"));
        db.write_txn("t", move |c, m| {
            let ns = jkb_core::ns::ensure(c, m, &path)?;
            if jkb_core::mount::get(c, ns)?.is_none() {
                jkb_core::mount::create(
                    c,
                    m,
                    ns,
                    &uri,
                    jkb_types::SyncMode::Bidirectional,
                    "document",
                    None,
                    None,
                    jkb_types::ConflictPolicy::Manual,
                )?;
            }
            Ok(())
        })
        .unwrap();
    }
}
