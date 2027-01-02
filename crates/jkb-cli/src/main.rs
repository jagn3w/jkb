//! `jkb` — command-line interface for the jkb knowledge base (Section 12).
//!
//! Thin edge over the library crates: `clap` parses subcommands, each wires to
//! `jkb-core`/`-ingest`/`-search`/`-sync`, and results print as human lines or
//! `--json`. Errors collapse into `anyhow` here (libraries use `thiserror`).
//! Read/task/query commands default their namespace scope to the mount covering the
//! current directory (design D19), overridable with `--global`.

mod agent_cli;
mod agent_worktrees;
mod archive;
mod atomic;
mod board_cli;
mod check_cli;
mod ci_cli;
mod ci_poll;
mod closed_stdout;
mod code_cli;
mod commands;
mod design_cli;
mod design_export;
mod doctor;
mod edit_hook;
mod exec_cli;
mod gate_cli;
mod git_audit;
mod gitrepo;
mod harness;
mod hook_retry;
mod inv_cli;
mod item_cli;
mod land_cli;
mod message_board_cli;
mod mq_cli;
mod notify;
mod onboard;
mod ops_cli;
mod output;
mod owner;
mod pr;
mod pr_cli;
mod presence;
mod queue_cli;
mod rbac_cli;
mod reconcile_cli;
mod remote;
mod repo;
mod review;
mod scratch;
mod scrub;
mod service;
mod session;
mod session_cli;
mod staging;
mod staging_ready;
mod stop;
mod task_cli;
// The bash the shell-oracle tests run in, shared by `rbac_cli` and `worktree_ops`.
#[cfg(test)]
mod test_bash;
mod timeline_cli;
mod trace_cli;
mod transcripts;
// The ui's generated copy of Rust's wire values, and the test holding it to them.
#[cfg(test)]
mod ui_wire;
mod worktree_ops;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use jkb_api::kb::SearchRoute;

use jkb_core::{edge, mount, ns, nstype, tag, task, undo, view, Db};
use jkb_embed::{OllamaConfig, OllamaEmbedder};
use jkb_fsm::Fact;
use jkb_ingest::Pipeline;
use jkb_types::{ConflictPolicy, Embedder, SyncMode};

/// A local-first, agent-native knowledge base.
#[derive(Parser)]
#[command(name = "jkb", version, about)]
struct Cli {
    /// Path to the jkb database (default: `$JKB_DB` or `~/.jkb/jkb.db`).
    #[arg(long, global = true)]
    db: Option<PathBuf>,
    /// Emit machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Ignore ambient (cwd-based) namespace scoping.
    #[arg(long, global = true)]
    global: bool,
    #[command(subcommand)]
    command: Command,
}

/// `jkb notify` verbs.
#[derive(Subcommand)]
enum NotifyCmd {
    /// Read a hook payload on stdin and send it to `jkb serve`, which decides what the notification
    /// does; at `SessionStart`, withdraw what provably-gone sessions left. What the hook shim calls.
    /// Silent: failures go to `~/.jkb/logs/notify-hook.log`.
    Hook,
    /// Print the Claude Code hook events this command answers to, for the registration
    /// cross-check in `scripts/tests/notify-hook.test.sh`.
    Events,
    /// Print the queue topic notifications are sent on, for `scripts/setup.sh` (which creates it) and
    /// `scripts/build-notifier.sh` (whose agent subscribes to it) — so the name is spelled once.
    Topic,
    /// List the Claude Code sessions the daemon's registry holds, one line per process holding one:
    /// the live ones, or with `--all` the ended ones too. Asked of `jkb serve`, like the hook.
    Sessions {
        /// Include ended rows, most recently seen first.
        #[arg(long)]
        all: bool,
        /// Print only the ids of sessions recent enough to be treated as running, one per line —
        /// exactly what the transcript sweep must not archive. `.container/run.sh` reads this so
        /// the rule lives once: the reaper applies the same function to rows it reads itself.
        #[arg(long, conflicts_with = "all")]
        live_ids: bool,
    },
    /// Run the `SessionStart` sweep now, with no session starting: end the registry rows of this
    /// instance whose process is provably gone (a killed `claude` sends no `SessionEnd`), and withdraw
    /// their notifications. Prints each session whose process row it ended, one per line (a session
    /// another process still holds stays live); `--json`: `{"ended": [...]}`.
    /// Judges only this instance's rows, so run it where they live (the app runs it in the container).
    Sweep,
}

#[derive(Subcommand)]
enum Command {
    /// Ingest a file or URL into the knowledge base.
    Ingest {
        /// Path to a local file, or an http(s) URL (rendered via a headless browser).
        path: String,
        /// Namespace to place the document under (default: ambient or `inbox`).
        #[arg(long)]
        ns: Option<String>,
    },
    /// Run a structured query and list the matching items.
    Query {
        /// Query DSL terms, e.g. `kind:task is:ready ns:tasks/**`. `phase:<p>[,<p>…]` matches a
        /// task's workflow phase (`design`, `design_review`, `implement`, `review`,
        /// `systemic_review`, `landable`, `landed`, `cancelled`; no workflow yet is `design`), and
        /// `-phase:…` excludes those phases. `is:unplanned` is every open task no execution plan's
        /// step reaches, and `-is:unplanned` its complement. A term that starts with `-` reads as a
        /// flag, so put the terms after `--`: `jkb query -- kind:task -is:unplanned`.
        #[arg(required = true, num_args = 1..)]
        terms: Vec<String>,
        /// Maximum number of results.
        #[arg(long)]
        limit: Option<usize>,
        /// Print only the number of matches (ignores `--limit`).
        #[arg(long)]
        count: bool,
    },
    /// Search (vector / fts / hybrid), optionally with neighbour context.
    Search {
        /// Query DSL terms; `~"…"` is the vector term, bare words are FTS.
        #[arg(required = true, num_args = 1..)]
        terms: Vec<String>,
        /// Which route to use (default: hybrid; fts with `JKB_REMOTE` set, since the daemon embeds
        /// no query text).
        #[arg(long, value_enum)]
        route: Option<RouteArg>,
        /// Maximum number of hits.
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Expand each hit into ±N neighbour chunks.
        #[arg(long)]
        context: Option<usize>,
    },
    /// Namespace browsing and moves.
    Ns {
        #[command(subcommand)]
        cmd: NsCmd,
    },
    /// Tag facet browsing and renames.
    Tag {
        #[command(subcommand)]
        cmd: TagCmd,
    },
    /// File-sync mounts: create one (bind a namespace to a directory) or list them.
    Mount {
        #[command(subcommand)]
        cmd: MountCmd,
    },
    /// Set a repo up to be developed with jkb, and say what is missing: `jkb onboard <dir>`
    /// previews the setup (`--apply` runs it, on the host), then `jkb onboard prompt <dir>` prints
    /// what the drafting session starts from. Also `status`, `inventory` and `new`.
    Onboard(onboard::OnboardArgs),
    /// Reconcile a mount (one-shot, or `--watch`). With no namespace, all mounts.
    Sync {
        /// The mounted namespace (omit to reconcile every mount).
        ns: Option<String>,
        /// Keep watching for changes until interrupted (Ctrl-C).
        #[arg(long)]
        watch: bool,
        /// Override the mount's conflict policy for THIS RUN only, to get a stuck file
        /// moving without editing the mount.
        #[arg(long, value_enum, conflicts_with = "watch")]
        conflict: Option<PolicyArg>,
    },
    /// Staging branches: what is in flight, and where it will land.
    ///
    /// A staging branch is the branch a batch of tasks lands on before it reaches trunk —
    /// the same thing `/task-swarm` calls its integration branch. It is derived from the land
    /// targets recorded for branches, plus git; the branch itself is never stored (D38.1).
    Staging {
        #[command(subcommand)]
        cmd: StagingCmd,
    },
    /// Running Claude Code sessions: send them work, and a session's landing gate.
    Session {
        #[command(subcommand)]
        cmd: SessionCmd,
    },
    /// A repository's settings jkb keeps: the branches no landing may target.
    Repo {
        #[command(subcommand)]
        cmd: RepoCmd,
    },
    /// Check runs: record that a check command ran on this checkout's exact tree, and whether a
    /// recorded run may be reused instead of running it again.
    Check {
        #[command(subcommand)]
        cmd: CheckCmd,
    },
    /// One commit's CI on the forge, as the host's poller reads it: show it, or wait for it to
    /// finish. The forge's token stays on the host.
    Ci {
        #[command(subcommand)]
        cmd: CiCmd,
    },
    /// Install/print the sync watcher as an OS service (launchd/systemd).
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
    /// Install jkb's bundled Claude Code slash commands (`/jkb-…`) for this machine.
    Commands {
        #[command(subcommand)]
        cmd: CommandsCmd,
    },
    /// Task DAG: quick-add and the ready frontier.
    Task {
        #[command(subcommand)]
        cmd: TaskCmd,
    },
    /// Saved views.
    View {
        #[command(subcommand)]
        cmd: ViewCmd,
    },
    /// Revert the last (or a named) transaction.
    Undo {
        /// The transaction id to undo (default: the most recent).
        txn: Option<i64>,
    },
    /// Embed content-bearing items whose vector is missing or out of date (needs the embedder).
    ///
    /// An item is out of date when its text changed after its vector was written; an edited
    /// document is re-chunked and its vector re-derived from its new chunks.
    Index {
        /// Remove derived-index rows whose item is gone, instead of embedding. Needs no
        /// embedder, so it works offline.
        #[arg(long, conflicts_with_all = ["all", "rebuild"])]
        sweep: bool,
        /// Re-embed every content item, replacing each vector in place. Old vectors serve until
        /// replaced, and an interrupted run is finished by a plain `jkb index`.
        #[arg(long, conflicts_with = "rebuild")]
        all: bool,
        /// Delete this model's vectors, then re-embed every content item. Vector search finds
        /// nothing until each is replaced; an interrupted run is finished by a plain `jkb index`.
        #[arg(long)]
        rebuild: bool,
    },
    /// Health checks, integrity, and backup.
    ///
    /// Prints its whole report, then exits non-zero while any open task is under no plan step
    /// (or when the daemon is too old to say). Its other findings are reported and exit 0.
    Doctor {
        /// Write a consistent copy of the database to this path first (replaced if it exists).
        #[arg(long)]
        backup: Option<PathBuf>,
        /// Apply repairs: clear claims whose owner process no longer exists.
        #[arg(long)]
        fix: bool,
    },
    /// Decide what a Claude Code notification hook event should do, from the payload on stdin.
    ///
    /// Runs before the database is opened, because it needs none and fires after every tool call
    /// (design N7).
    Notify {
        #[command(subcommand)]
        cmd: NotifyCmd,
    },
    /// Run the MCP server over stdio (read + audited write tools).
    Mcp,
    /// Roles and grants: who may do what, and the tokens that say so (design D52).
    Role {
        #[command(subcommand)]
        cmd: rbac_cli::RoleCmd,
    },
    /// The agent message board: a topic per task, a channel per point under discussion, posts whose
    /// author jkb records, and waits woken as posts arrive.
    Board {
        #[command(subcommand)]
        cmd: message_board_cli::BoardCmd,
    },
    /// A task's workflow: its phase, who acts next, and the steps each role may take (design D52).
    Workflow {
        #[command(subcommand)]
        cmd: rbac_cli::WorkflowCmd,
    },
    /// Harness attestation: the Claude Code hook that tells jkb serve which agent made a tool call.
    Attest {
        #[command(subcommand)]
        cmd: rbac_cli::AttestCmd,
    },
    /// Run requests: ask the operator to run one command where this session's sandbox cannot
    /// reach — on the host, or in the dev container outside the agent's sandbox — and wait for its
    /// output and exit status (the Executions design).
    Exec {
        #[command(subcommand)]
        cmd: exec_cli::ExecCmd,
    },
    /// What Code Factory's Code tab reads of git, on the host: a repository's worktrees, a
    /// checkout's changed files against a verified base, one file's two sides. Opens no database.
    Code {
        #[command(subcommand)]
        cmd: code_cli::CodeCmd,
    },
    /// The personal-identifier scan of what a push publishes: `jkb scrub pre-push`, which the
    /// repository's pre-push hook runs. Opens no database.
    Scrub {
        #[command(subcommand)]
        cmd: scrub::ScrubCmd,
    },
    /// The message queue: topics, sends, NDJSON subscriptions (design r3.2 Q6).
    Mq {
        #[command(subcommand)]
        cmd: mq_cli::MqCmd,
    },
    /// Serve the knowledge base's operations over HTTP for processes that must not open the
    /// database themselves — the dev container's `jkb` (design r3.2 H3). Runs on the host, usually as
    /// the `com.jkb.serve` service; writes a fresh bearer token beside the database each start.
    Serve {
        /// Where to listen. An unspecified address (0.0.0.0, ::) is refused.
        #[arg(long, default_value = jkb_daemon::DEFAULT_ADDR)]
        addr: std::net::SocketAddr,
        /// Where to write the token (default: `~/.jkb/daemon/<port>/token`, whichever database is
        /// served; refused on a filesystem shared with another kernel, such as the dev container's
        /// view of the host's `~/.jkb`).
        #[arg(long)]
        token_file: Option<PathBuf>,
    },
    /// List the direct children of a namespace (sub-namespaces + items homed there) —
    /// the lazy tree-expansion primitive for the UI. Omit `path` for top-level namespaces.
    Ls {
        /// The namespace whose children to list (default: top-level namespaces).
        path: Option<String>,
        /// Show terminal (`done`/`cancelled`) tasks, and count `chunk` items in the
        /// per-folder totals. Chunks are always reachable by expanding their document.
        #[arg(short = 'a', long)]
        all: bool,
        /// Long format: kind, status, and namespace/uid per row.
        #[arg(short = 'l', long)]
        long: bool,
        /// Recurse into sub-namespaces (depth-first).
        #[arg(short = 'R', long)]
        recursive: bool,
        /// Sort by most-recently-updated instead of by name.
        #[arg(short = 't', long)]
        time: bool,
    },
    /// Literal-substring content search over a namespace subtree (grep semantics). Exit 0
    /// if any item matched, 1 if none. `[path]` scopes the search (default: ambient/cwd).
    Grep {
        /// The substring to find (literal, not a regex).
        pattern: String,
        /// Namespace subtree to search (default: ambient scope, or everything with --global).
        path: Option<String>,
        /// Case-insensitive matching.
        #[arg(short = 'i', long)]
        ignore_case: bool,
        /// List only the matching items' uids, not the matching lines.
        #[arg(short = 'l', long = "files-with-matches")]
        names_only: bool,
        /// Print only a count of matching items.
        #[arg(short = 'c', long)]
        count: bool,
    },
    /// Print an item's full content to stdout (like `cat`). A convenience over
    /// `item show --preview` for piping a task/note/document body to a tool or an agent.
    Cat {
        /// The item uid.
        uid: String,
    },
    /// Recursive namespace tree (like `tree`), with a leaf count per folder. One call maps
    /// a whole subtree so an agent can orient before drilling in. Omit `path` for the roots.
    Tree {
        /// The namespace to root the tree at (default: top-level roots).
        path: Option<String>,
        /// Show terminal (`done`/`cancelled`) items, and count `chunk` items in the
        /// per-folder totals. Chunks are always reachable by expanding their document.
        #[arg(short = 'a', long)]
        all: bool,
        /// Maximum depth to descend (default: 4; deeper folders show `…`). Raise for more.
        #[arg(long)]
        depth: Option<usize>,
    },
    /// Structured item search by kind/tag/status over a namespace subtree — the typed
    /// complement to `grep`'s text search. Sugar over the query DSL with familiar flags.
    Find {
        /// Namespace subtree to search (default: ambient scope, or all with --global).
        path: Option<String>,
        /// Restrict to a kind (e.g. `task`, `document`, `note`).
        #[arg(long)]
        kind: Option<String>,
        /// Require a tag `facet=value` (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Restrict to a task status (e.g. `open`, `done`).
        #[arg(long)]
        status: Option<String>,
        /// Maximum number of results.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// The most-recently-updated items in a subtree — what changed lately. Sugar for a
    /// time-sorted listing so an agent can catch up quickly.
    Recent {
        /// Namespace subtree (default: ambient scope, or everything with --global).
        path: Option<String>,
        /// How many to show (default: 20).
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Compact metadata for one item (kind, namespace, tags, sizes, timestamps) — the quick
    /// `stat`, without the body. Use `jkb cat`/`item show` for content.
    Stat {
        /// The item uid.
        uid: String,
    },
    /// Print a one-page cheat-sheet of the agent-facing command surface (verbs, flags,
    /// exit-code and `--json` conventions). Start here when driving jkb from an agent.
    Guide,
    /// Inspect items (generic, kind-aware).
    Item {
        #[command(subcommand)]
        cmd: ItemCmd,
    },
    /// Walk the typed edge graph out from one item — the traversal read. Reconstructs
    /// context an item's own body doesn't carry: what it depends on, what killed it, what
    /// it answers. `--edge` narrows to specific edge types (repeatable).
    Related {
        /// The item uid to start from.
        uid: String,
        /// Only follow these edge types (repeatable; default: any).
        #[arg(long = "edge")]
        edges: Vec<String>,
        /// How many hops to walk (default 1 = direct neighbours).
        #[arg(long, default_value_t = 1)]
        depth: usize,
        /// Which way to follow edges.
        #[arg(long, value_enum, default_value_t = DirArg::Both)]
        direction: DirArg,
    },
    /// Investigations: open-ended, multi-agent knowledge work over a typed namespace
    /// (frontier / confirmed core / tombstones). Run `jkb inv ls` to see yours.
    Inv {
        #[command(subcommand)]
        cmd: InvCmd,
    },
    /// Design documents (D53.4): CRDT text you edit by quote against the version you read, with
    /// spans that are approved, staged and implemented. Start with `jkb design cat <uid>`.
    Design {
        #[command(subcommand)]
        cmd: DesignCmd,
    },
    /// The lifecycle timeline, read from the transition logs, claims, review rounds, landings and the
    /// session registry: which sessions hold which tasks (and which have stalled), one task's path
    /// through its strategy, one plan's progress over time. What Code Factory's Executions tab draws.
    Timeline {
        #[command(subcommand)]
        cmd: TimelineCmd,
    },
    /// Agent tracing: where each agent's wall time goes — model turns, tool calls, builds and tests,
    /// waits on run requests and on the operator — read from the activity spool
    /// (`~/.jkb/logs/trace`) and jkb's own records. `jkb trace status` is the coordinator's view
    /// before it starts or routes an agent; `jkb trace report` answers where the time went.
    Trace {
        #[command(subcommand)]
        cmd: trace_cli::TraceCmd,
    },
    /// The work queue: each repo's plans and Open work tasks in the order to work them, and a
    /// global queue interleaving the repos. Claude proposes the order with a reason per entry
    /// (`jkb queue prompt`, then `jkb queue propose`); the operator accepts it, pins and moves.
    /// Start with `jkb queue show`.
    Queue {
        #[command(subcommand)]
        cmd: QueueCmd,
    },
    /// The content-addressed blob archive. File sync stores the bytes of every version it
    /// settles and blobs are never deleted, so this is a complete history of every synced
    /// file — the recovery path when a sync has written a wrong version over your work.
    Blob {
        #[command(subcommand)]
        cmd: BlobCmd,
    },
    /// A synced file's history: each version of it that sync settled, newest first. Pair with
    /// `jkb blob cat <hash>` to read or diff any of them. Bytes sync archived before
    /// overwriting the file are in the blob store but not linked to it, so they are not listed
    /// here: find them with `jkb blob ls --contains`.
    History {
        /// The file path (or its `file://` uri).
        path: String,
    },
}

#[derive(Subcommand)]
enum BlobCmd {
    /// List stored blobs, newest first. `--contains` searches their bytes, which is how you
    /// find the version of a file that still has a line you remember.
    Ls {
        /// Only blobs whose bytes contain this text.
        #[arg(long)]
        contains: Option<String>,
        /// Maximum number of blobs (default 20).
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Write a blob's raw bytes to stdout (pipe it to a file or `diff`).
    Cat {
        /// The blake3 hash (a unique prefix is enough).
        hash: String,
    },
}

/// Which work queue a `jkb queue` verb names: `--repo`, else `--global`, else the ambient repo.
#[derive(clap::Args, Debug, Clone, Default)]
struct QueueWhich {
    /// The repo's queue (default: the repo you are in).
    #[arg(long, conflicts_with = "global")]
    repo: Option<String>,
    /// The global queue, which interleaves every repo's.
    #[arg(long)]
    global: bool,
}

#[derive(Subcommand)]
enum QueueCmd {
    /// A queue in order: position, pin and moved marks, kind, title and reason, then what made it
    /// stale. With `--all-repos`, the global queue and every repo's.
    Show {
        #[command(flatten)]
        which: QueueWhich,
        /// Every queue: the global one and each repo's.
        #[arg(long, conflicts_with_all = ["repo", "global"])]
        all_repos: bool,
    },
    /// The ranking prompt: the entries with their facts, the pins, why it is stale, and the exact
    /// `jkb queue propose` command to submit an order with.
    Prompt {
        #[command(flatten)]
        which: QueueWhich,
    },
    /// Propose an order (Claude's): every entry once, best first, each with a one-line reason. It
    /// changes no order until the operator accepts it.
    Propose {
        #[command(flatten)]
        which: QueueWhich,
        /// The queue's version the proposal was made against (`jkb queue show` prints it).
        #[arg(long)]
        against: u64,
        /// One entry, in order: `<uid>=<reason>`. Repeat it once per entry.
        #[arg(long = "entry", value_name = "UID=REASON")]
        entries: Vec<String>,
        /// Read the entries from stdin instead, as JSON: `[{"uid": …, "reason": …}, …]`.
        #[arg(long, conflicts_with = "entries")]
        stdin: bool,
    },
    /// Accept the pending proposal you read (the operator's): name its number.
    Accept {
        #[command(flatten)]
        which: QueueWhich,
        /// The proposal's number, as `jkb queue show` printed it.
        #[arg(long)]
        proposal: u64,
    },
    /// Reject the pending proposal (the operator's).
    Reject {
        #[command(flatten)]
        which: QueueWhich,
        /// The proposal's number.
        #[arg(long)]
        proposal: u64,
    },
    /// Pin an entry where it is (the operator's): no accepted proposal moves it until unpinned.
    Pin {
        /// The entry.
        uid: String,
        #[command(flatten)]
        which: QueueWhich,
        /// The queue's version you read (default: the version now).
        #[arg(long)]
        expected: Option<u64>,
    },
    /// Unpin an entry (the operator's): it stays where it is until the next accepted proposal.
    Unpin {
        /// The entry.
        uid: String,
        #[command(flatten)]
        which: QueueWhich,
        /// The queue's version you read (default: the version now).
        #[arg(long)]
        expected: Option<u64>,
    },
    /// Move an entry to a position, from 1, and pin it there (the operator's): a bump.
    Move {
        /// The entry.
        uid: String,
        #[command(flatten)]
        which: QueueWhich,
        /// Its new position, from 1.
        #[arg(long)]
        to: usize,
        /// The queue's version you read (default: the version now).
        #[arg(long)]
        expected: Option<u64>,
    },
}

#[derive(Subcommand)]
enum TimelineCmd {
    /// Every live session and every session holding a claim: its claims, newest event, and whether
    /// it has stalled (claims held, not ended, no event for 30 minutes); then the claims no session
    /// is attributed (a process's `host:pid`, say).
    Sessions,
    /// One session's tasks and the events it fired, oldest first (500 a page).
    Session {
        /// The Claude Code session id.
        session: String,
        /// Continue after a page: the `next` it printed.
        #[arg(long)]
        after: Option<String>,
    },
    /// One task's workflow and status moves, claim and review rounds merged in time order (500 a
    /// page), the phase edges it visited, and where its work landed.
    Task {
        /// The task.
        uid: String,
        /// Continue after a page: the `next` it printed.
        #[arg(long)]
        after: Option<String>,
    },
    /// A plan's open, in-progress, done and cancelled counts at each moment they changed.
    Plan {
        /// The plan.
        uid: String,
    },
    /// Sessions named by their work (the task they claim, their design prompt, their branch, or
    /// their repo and start time), each with the tasks it holds — phase, and the strategy each runs
    /// with who approves designs and who lands — and its agents with their roles and bound tasks.
    /// Every live session when none is named. A session whose directory is on this machine has its
    /// branch and repo read from its checkout.
    Summary {
        /// Claude Code session ids.
        sessions: Vec<String>,
    },
    /// Name a session: the first rung of its name, over the task it claims and Claude's own title,
    /// kept with the session. With no name, clears it. The operator's alone.
    Rename {
        /// The Claude Code session id.
        session: String,
        /// The name, as words; none clears it.
        name: Vec<String>,
    },
    /// Show a session's "work autonomously" toggle, or (the operator) switch it `on` or `off`. While
    /// it is on, jkb reminds the session through its inbox when it has sat idle with ready work in
    /// the repo: never in a turn, never while a subagent or run request runs, at most once in 30
    /// minutes, backing off to four hours while the frontier stays the same, and at most 24 a day.
    Autonomy {
        /// The Claude Code session id.
        session: String,
        /// `on` or `off`; omitted, only show where it stands.
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
        /// How long it must sit idle before a reminder, in minutes (5 to 240; default 15).
        #[arg(long = "idle-after", value_name = "MIN")]
        idle_after: Option<u32>,
        /// The repo whose ready tasks it is reminded of (default: the one its tasks record).
        #[arg(long)]
        repo: Option<String>,
    },
}

#[derive(Subcommand)]
enum SessionCmd {
    /// Show a session's landing gate, or (the operator) set it: `local` runs the full gate on every
    /// landing (the default); `ci` runs the fast gate locally, or none when the head carries a
    /// recorded, passing fast-tier run, and leaves the full set to CI when the staging branch is
    /// pushed. Every landing but a full one onto a staging branch whose CI is red is refused.
    Gate {
        /// The Claude Code session id; omitted, a session's own call reads its own gate.
        #[arg(long)]
        session: Option<String>,
        /// `local` or `ci`; omit to show it. Setting it is the operator's, and names `--session`.
        #[arg(value_parser = ["local", "ci"])]
        gate: Option<String>,
    },
    /// Set a strategy on a session, scoped to repositories (the operator's alone): while set, the
    /// session's main agent may approve designs and land the tasks of those repositories as that
    /// strategy lets the coordinator, on top of what each task's own strategy lets it. It widens,
    /// never narrows; a task the operator pinned by hand, one another session holds, and a design
    /// waiting on an operator decision are left to their own strategy. Nothing is written to any
    /// task: clearing it takes effect at the next act.
    Strategy {
        /// The Claude Code session id.
        session: String,
        /// A preset or definition name (`jkb workflow strategies` lists them); omit with `--clear`.
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        strategy: Option<String>,
        /// A repository it applies in, by key (repeatable; at least one).
        #[arg(
            long = "repo",
            required_unless_present = "clear",
            conflicts_with = "clear"
        )]
        repos: Vec<String>,
        /// Clear the session's strategy (the app default).
        #[arg(long)]
        clear: bool,
        /// Only say what it would widen now; write nothing.
        #[arg(long)]
        preview: bool,
    },
    /// Send tasks to a running session instead of starting a second one on them (Code Factory's
    /// Send to): jkb records each as sent to it and delivers an operator request naming them. A plan
    /// step or a plan is its unfinished tasks. Refused for a session that is not running, one whose
    /// repository jkb does not record (it holds no task that names one), a task in another
    /// repository, or one another session is on. The operator's alone.
    Send {
        /// The running session's id.
        session: String,
        /// Tasks, plan steps or plans, by uid.
        #[arg(required = true)]
        targets: Vec<String>,
        /// A note for the session, delivered verbatim (at most 2,000 characters).
        #[arg(long)]
        note: Option<String>,
    },
}

#[derive(Subcommand)]
enum DesignCmd {
    /// List the designs (the ambient repo's, or `--repo`'s; `--all` for every repo's).
    Ls {
        /// Only this repo's designs (`designs/<repo>`).
        #[arg(long)]
        repo: Option<String>,
        /// Every repo's designs.
        #[arg(long, conflicts_with = "repo")]
        all: bool,
        /// The retired designs instead (`jkb design retire`).
        #[arg(long)]
        retired: bool,
    },
    /// Retire a design and every design nested under it (operator): it leaves `ls`, the Design
    /// tab and `export --all`, and keeps its text, spans, plans and threads. Refused while a task
    /// under it is not done or cancelled, or while a namespace maps its new tasks to one of its
    /// steps (`jkb ns step <path> --clear`). `jkb design restore` or `jkb undo` takes it back.
    Retire {
        /// The design.
        uid: String,
    },
    /// Restore a retired design and every design nested under it (operator). Refused under a
    /// retired parent: restore the parent.
    Restore {
        /// The design.
        uid: String,
    },
    /// Create a design under `designs/<repo>` (the ambient repo unless `--repo`).
    Create {
        /// Its title.
        #[arg(num_args = 1.., required = true)]
        title: Vec<String>,
        /// The repo it designs.
        #[arg(long)]
        repo: Option<String>,
        /// Its first text.
        #[arg(long, conflicts_with = "stdin")]
        body: Option<String>,
        /// Read its first text from stdin, less one trailing newline (a heredoc's).
        #[arg(long)]
        stdin: bool,
        /// The task this write is for: anyone but the operator writes design text only for a task,
        /// as its phase and strategy allow. An agent bound to its task may leave it out.
        #[arg(long)]
        task: Option<String>,
    },
    /// Print a design's text with span markers (`⟦<span> STATE⟧ … ⟦/<span>⟧`) and the version
    /// token an edit takes as `--base`. Quote text without the markers.
    Cat {
        /// The design.
        uid: String,
        /// The text alone: no markers, no header.
        #[arg(long)]
        plain: bool,
    },
    /// Write a design's approved text to its `docs/` file (D55.6): every PROPOSED range left out,
    /// no span markers, under a header naming the design, its version and the body's blake3.
    /// `--to` records the file once; `--all` re-renders every design of the repo that has one.
    /// `--check` opens no database: it fails on any `docs/` file whose header's hash no longer
    /// matches its body (a hand edit). `--check --against-db` also compares with the live designs.
    Export {
        /// The design (omit with `--all` or `--check`).
        #[arg(
            required_unless_present_any = ["all", "check"],
            conflicts_with_all = ["all", "check"]
        )]
        uid: Option<String>,
        /// Where its export goes, under `docs/` (relative to the current directory); recorded in
        /// the design, so later exports need not repeat it.
        #[arg(long, requires = "uid")]
        to: Option<String>,
        /// Every design that has a doc target, of the repo this checkout's root is mounted as.
        #[arg(long, conflicts_with = "check")]
        all: bool,
        /// The repo this checkout is, which must agree with the mount covering its root: a design
        /// is exported only into its own repo's checkout. Checked, never chosen by this flag.
        #[arg(long)]
        repo: Option<String>,
        /// Write nothing; fail if a generated `docs/` file was edited since it was exported (its
        /// body no longer matches the blake3 its header records). Opens no database and reaches
        /// no daemon, so it runs the same in `scripts/check.sh`, CI and a fresh clone.
        #[arg(long)]
        check: bool,
        /// With `--check`: also compare each generated file with its design's render now, and
        /// report a design whose doc target has no file. Needs the database (or the daemon).
        #[arg(long, requires = "check")]
        against_db: bool,
    },
    /// Flag a design history: its text stays in jkb (the Design tab shows it), but it is left out
    /// of its parent's export together with every design under it, so `docs/` carries the current
    /// state only. `--off` clears the flag. `jkb undo` takes either back.
    History {
        /// The design.
        uid: String,
        /// Clear the flag: export it inside its parent again.
        #[arg(long)]
        off: bool,
    },
    /// Grant a task a record edit of one design: the task's designer may then write that design,
    /// replacing its approved words as pending changes the span's reviewer settles. Only a caller
    /// held to no task may grant (the coordinator's session or the operator), and only within one
    /// repository. It also tags the task `record=<design>`; the tag alone confers nothing. `jkb
    /// undo` takes a grant back.
    GrantRecord {
        /// The design that holds the passage (nested or not): exactly this design is granted.
        design: String,
        /// The task to grant it to.
        #[arg(long)]
        task: String,
    },
    /// Record files a design was made from, each with the blake3 of its content now (D55.5).
    Source {
        /// The design.
        uid: String,
        /// The files, relative to the current directory and inside the repository.
        #[arg(required = true, num_args = 1..)]
        paths: Vec<String>,
    },
    /// Edit by quote. The quote is matched in the version `--base` names (the token `jkb design
    /// cat` printed), and the edit merges with everything written since; it is refused only
    /// when the quoted text was deleted since, or the base predates a compaction.
    #[command(group(clap::ArgGroup::new("target").required(true).args(["find", "insert_after", "span"])))]
    Edit {
        /// The design.
        uid: String,
        /// The version token you read the quote at.
        #[arg(long)]
        base: String,
        /// Replace this quote's text with `--replace`. A quote may begin with `-` (a list item).
        #[arg(long, requires = "replace", allow_hyphen_values = true)]
        find: Option<String>,
        /// Insert `--text` right after this quote. A quote may begin with `-`.
        #[arg(long, requires = "text", allow_hyphen_values = true)]
        insert_after: Option<String>,
        /// Replace this span's whole text with `--replace`; the span then covers it.
        #[arg(long, requires = "replace")]
        span: Option<String>,
        /// Which match of the quote, from 1, when it occurs more than once.
        #[arg(long)]
        occurrence: Option<usize>,
        /// The new text (empty with `--find` deletes the quote). `-` reads it from stdin, less one
        /// trailing newline (a heredoc's; a second one stays).
        #[arg(long, allow_hyphen_values = true)]
        replace: Option<String>,
        /// The text `--insert-after` inserts. `-` reads it from stdin, less one trailing newline (a
        /// heredoc's; a second one stays).
        #[arg(long, allow_hyphen_values = true)]
        text: Option<String>,
        /// The task this write is for: anyone but the operator writes design text only for a task,
        /// as its phase and strategy allow. An agent bound to its task may leave it out.
        #[arg(long)]
        task: Option<String>,
    },
    /// Make a span over a quote (matched in `--base`), to be approved by `--reviewer`.
    Span {
        /// The design.
        uid: String,
        /// The version token you read the quote at.
        #[arg(long)]
        base: String,
        /// The quote the span covers. It may begin with `-` (a list item).
        #[arg(long, allow_hyphen_values = true)]
        find: String,
        /// Which match, from 1.
        #[arg(long)]
        occurrence: Option<usize>,
        /// Who approves it: `operator` (default) or `claude`.
        #[arg(long, default_value = "operator")]
        reviewer: String,
        /// The task this write is for: anyone but the operator writes design text only for a task,
        /// as its phase and strategy allow. An agent bound to its task may leave it out.
        #[arg(long)]
        task: Option<String>,
    },
    /// A design's spans and their states: PROPOSED, APPROVED, STAGED, IMPLEMENTED.
    Spans {
        /// The design.
        uid: String,
    },
    /// Approve a design's changes as you read them: every change still pending of those `jkb
    /// design cat` showed at `--base`, new text included (it gets a span naming you as its
    /// reviewer), or `--change` one of them. Each change is held to the reviewer its passage names,
    /// and refused if it changed since `--base`, so you re-read. Naming a span approves that span.
    Approve {
        /// The design — or a span to approve that span alone.
        uid: String,
        /// The version token `jkb design cat` printed when you read it. Refused when the words
        /// changed since: an approval is of the words you read, never of the latest.
        #[arg(long)]
        base: String,
        /// Approve this one change: its handle, as `jkb design cat` printed it under `changes:` —
        /// new text's (`new.<client>.<clock>`) included, which gives the text a span naming you as
        /// its reviewer.
        #[arg(long, conflicts_with = "find")]
        change: Option<String>,
        /// Approve exactly these words of the design (the operator's alone): the span that is
        /// exactly them, or a new span over them. A quote crossing a span's edge is refused.
        #[arg(long)]
        find: Option<String>,
        /// Which match of `--find`, from 1.
        #[arg(long, requires = "find")]
        occurrence: Option<usize>,
    },
    /// Nest a design under another design of its repo: the sidebar shows it there, and the
    /// parent's export inlines it.
    Mv {
        /// The design to nest.
        uid: String,
        /// The design it goes under.
        #[arg(long)]
        under: String,
        /// The task this write is for: anyone but the operator writes design text only for a task,
        /// as its phase and strategy allow. An agent bound to its task may leave it out.
        #[arg(long)]
        task: Option<String>,
    },
    /// Split a design into child designs, one per heading of `--level` (2: `##`), against the
    /// version you read. Approved spans keep their approval and their plan steps; the parent's
    /// export still writes the whole text to its one `docs/` file.
    Split {
        /// The design.
        uid: String,
        /// The version token `jkb design cat` printed.
        #[arg(long)]
        base: String,
        /// The heading level to split at.
        #[arg(long, default_value_t = 2)]
        level: usize,
        /// The task this write is for: anyone but the operator writes design text only for a task,
        /// as its phase and strategy allow. An agent bound to its task may leave it out.
        #[arg(long)]
        task: Option<String>,
    },
    /// Stage an approved span into a milestone's sprint.
    Stage {
        /// The span.
        span: String,
        /// The sprint.
        step: String,
    },
    /// What a peer at `--since` (a base64 state vector) lacks, as one base64 Yjs update.
    State {
        /// The design.
        uid: String,
        /// The peer's state vector, base64; omitted for the whole document.
        #[arg(long)]
        since: Option<String>,
    },
    /// Merge a Yjs v1 update (base64) — what the editor sends.
    Apply {
        /// The design.
        uid: String,
        /// The update, base64; `-` reads it from stdin.
        update: String,
        /// The task this write is for: anyone but the operator writes design text only for a task,
        /// as its phase and strategy allow. An agent bound to its task may leave it out.
        #[arg(long)]
        task: Option<String>,
    },
    /// Fold a design's updates into one snapshot (operator). Versions read before it can no
    /// longer be edited against.
    Compact {
        /// The design.
        uid: String,
    },
    /// Print the prompt a Claude session over a design is started with.
    Prompt {
        #[command(subcommand)]
        what: DesignPromptCmd,
    },
    /// Milestones: a design's goals, each served by sprints in order — finishable batches of up to
    /// 10 tasks — with the spans staged into them and their tasks. `plan` is the older name.
    #[command(name = "milestone", visible_alias = "plan")]
    Plan {
        #[command(subcommand)]
        what: DesignPlanCmd,
    },
    /// Comment threads on a design's text: the operator starts and resolves them; Claude replies.
    Thread {
        #[command(subcommand)]
        what: DesignThreadCmd,
    },
}

#[derive(Subcommand)]
enum DesignThreadCmd {
    /// A design's threads, in text order, with their comments.
    Ls {
        /// The design.
        uid: String,
    },
    /// Start a thread on quoted words (the operator's).
    Start {
        /// The design.
        uid: String,
        /// The version token `jkb design cat` printed.
        #[arg(long)]
        base: String,
        /// The words it is about.
        #[arg(long)]
        find: String,
        /// Which match of `--find`, from 1.
        #[arg(long)]
        occurrence: Option<usize>,
        /// The first comment (`-` reads it from stdin, less one trailing newline).
        #[arg(long)]
        text: String,
    },
    /// Reply in a thread.
    Reply {
        /// The thread.
        thread: String,
        /// The reply (`-` reads it from stdin, less one trailing newline).
        #[arg(long)]
        text: String,
    },
    /// Resolve a thread (the operator's).
    Resolve {
        /// The thread.
        thread: String,
    },
}

#[derive(Subcommand)]
enum DesignPlanCmd {
    /// A design's milestones, each with its sprints and their size against the cap, and its one-off
    /// tasks. A milestone whose tasks are all done or cancelled is archived, and listed only with
    /// `--all`.
    Ls {
        /// The design.
        uid: String,
        /// Archived milestones too.
        #[arg(long)]
        all: bool,
    },
    /// Create a milestone under a design, with its sprints in order. A milestone is a goal several
    /// sprints serve; when one fills, add the next sprint to it (`sprint`, `split`), never a new
    /// milestone for the same goal.
    Create {
        /// The design.
        uid: String,
        /// The milestone's title: the goal.
        #[arg(num_args = 1.., required = true)]
        title: Vec<String>,
        /// A sprint, in order (repeat): a finishable batch of up to 10 tasks toward the milestone.
        #[arg(long = "sprint", visible_alias = "step")]
        steps: Vec<String>,
    },
    /// Append a sprint to a milestone. Stage approved spans into it with `jkb design stage`, and add
    /// its tasks with `jkb task add … --under <sprint>`.
    #[command(name = "sprint", visible_alias = "step")]
    Step {
        /// The milestone.
        plan: String,
        /// What the sprint is.
        #[arg(num_args = 1.., required = true)]
        text: Vec<String>,
    },
    /// One milestone: its sprints, the spans each stages, and their tasks.
    Show {
        /// The milestone.
        plan: String,
    },
    /// Cut a full sprint in two: a new sprint right after it in the same milestone, the named tasks
    /// (each filed directly under it, at most 10) moved into the new one, and the spans it stages
    /// staged into both, in one transaction (one `jkb undo` reverts it). Prints the milestone
    /// afterwards, the new sprint marked `(new)`.
    Split {
        /// The sprint to split.
        step: String,
        /// What the new sprint is.
        #[arg(num_args = 1.., required = true)]
        text: Vec<String>,
        /// A task to move into the new sprint (repeat, or give several).
        #[arg(
            long = "move",
            value_name = "UID",
            num_args = 1..,
            required_unless_present = "stdin",
            conflicts_with = "stdin"
        )]
        moves: Vec<String>,
        /// Read the tasks to move from stdin, one task uid per line, instead of `--move`.
        #[arg(long)]
        stdin: bool,
        /// Show the milestone the split would leave, and write nothing: the real split, rolled back.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum DesignPromptCmd {
    /// Discuss a selection: the design, the version read, and the selected text as the quote (and
    /// occurrence) an edit names it by. What the app's *Discuss* starts Claude with.
    Discuss {
        /// The design.
        uid: String,
        /// The selection, as UTF-16 offsets `<start>..<end>` into the text at `--base`.
        #[arg(long)]
        range: String,
        /// The version token the selection was made in (the current version when omitted).
        #[arg(long)]
        base: Option<String>,
    },
    /// *Play* an execution plan: the plan, its steps, their tasks, the spans they stage, and the
    /// workflow strategy the work runs under. What the app's *Play* starts Claude with.
    ///
    /// Refused while any of its tasks is being worked on, or held by a session that has not ended:
    /// the refusal names who. `--only-waiting` starts only the tasks nobody holds; `--take-over`
    /// takes a task over from the ended session holding it.
    Play {
        /// The plan (or give `--step`).
        #[arg(required_unless_present = "step", conflicts_with = "step")]
        plan: Option<String>,
        /// Only this step of its plan: the plan's prompt, restricted to the step's tasks.
        #[arg(long)]
        step: Option<String>,
        /// The workflow strategy the operator chose for the plan's tasks. It pins nothing (pin with
        /// `jkb workflow set`; the app's Play pins first): the prompt names any open task not on
        /// it. Omitted, each task keeps its own strategy (the default while unpinned).
        #[arg(long)]
        strategy: Option<String>,
        /// Start only the tasks nobody holds, when part of the plan is already in flight.
        #[arg(long)]
        only_waiting: bool,
        /// Take this task over from the ended session holding it (repeatable). Operator only.
        #[arg(long = "take-over", value_name = "UID")]
        take_over: Vec<String>,
    },
    /// *Play* one task: what it is, where it sits in its design, and the strategy it runs. Refused
    /// while it is being worked on or held by a session that has not ended.
    Task {
        /// The task.
        uid: String,
        /// Take it over from the ended session holding it. Operator only.
        #[arg(long)]
        take_over: bool,
    },
    /// A *New prompt*: a session on a design started with your own words, after how to read and
    /// edit the design. What the app's *New prompt* starts Claude with.
    New {
        /// The design.
        uid: String,
        /// What to ask (`-` reads stdin, less one trailing newline); omitted, Claude reads the
        /// design and asks you.
        text: Vec<String>,
    },
    /// Record the Claude Code session a launch is about to start, BEFORE it starts: one prompt per
    /// session, contained by its design, so the Prompts pane can resume it. Recording a session
    /// again moves its cwd.
    Record {
        /// The design.
        uid: String,
        /// The pre-minted session uuid the launch passes to `claude --session-id`, lowercase.
        #[arg(long)]
        session: String,
        /// Where the session starts — where `claude --resume` must run (this directory when
        /// omitted).
        #[arg(long)]
        cwd: Option<String>,
        /// What starts it: `discuss`, `play`, `task` or `new`.
        #[arg(long)]
        launch: String,
        /// The plan a `play`, or the task a `task`, is started on (one of this design's); none
        /// for `discuss` and `new`.
        #[arg(long)]
        subject: Option<String>,
        /// The passage a `discuss` is started on; its start is recorded and names the session.
        /// None for the other launches.
        #[arg(long)]
        quote: Option<String>,
        /// Its title, as the Prompts pane lists it.
        #[arg(long)]
        title: String,
    },
    /// A design's recorded prompts, newest first, each with the command that resumes it. Without a
    /// design, every live design's prompts in the ambient repo (or `--repo`'s), each naming its
    /// design.
    Ls {
        /// The design.
        uid: Option<String>,
        /// Every live design's prompts in this repo (`designs/<repo>`) instead of one design's.
        #[arg(long, conflicts_with = "uid")]
        repo: Option<String>,
    },
    /// The prompt a Claude Code session was recorded with — the design it worked — or nothing
    /// (exit 0, `(none)`) when no launch recorded it.
    Of {
        /// The session id.
        session: String,
    },
}

#[derive(Subcommand)]
enum InvCmd {
    /// List every investigation and its strategy type.
    Ls,
    /// Create a typed investigation and seed its goal unit. `<path>` may be a bare name
    /// (homed at `memory/<repo>/<name>` from the ambient repo, or `memory/<name>` outside
    /// one) or an explicit `memory/…` path.
    New {
        /// The strategy type (`jkb inv ls` prints what is available).
        #[arg(value_name = "TYPE")]
        type_name: String,
        /// The investigation name, or an explicit `memory/…` namespace path.
        path: String,
        /// The root intent. The acceptance predicate is appended for `--accept` presets.
        #[arg(long, num_args = 1..)]
        goal: Vec<String>,
        /// Acceptance preset for `conjecture-attack`: prove / disprove / either.
        #[arg(long)]
        accept: Option<String>,
        /// The goal unit's kind (default: the strategy's own goal kind).
        #[arg(long = "goal-kind")]
        goal_kind: Option<String>,
    },
    /// List the verbs the investigation's strategy provides.
    Verbs {
        /// The investigation namespace.
        ns: String,
    },
    /// List the unit kinds and edge types the investigation's strategy uses.
    Kinds {
        /// The investigation namespace.
        ns: String,
    },
    /// The ranked frontier: live, unblocked units — the work queue. Start here.
    Frontier {
        /// The investigation namespace.
        ns: String,
        /// Include units another agent has already claimed.
        #[arg(long)]
        all: bool,
        /// Maximum number of units.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// The tombstones: dead ends and what killed each — read this BEFORE starting work.
    Tombstones {
        /// The investigation namespace.
        ns: String,
    },
    /// The confirmed core: settled results, the current best model.
    Core {
        /// The investigation namespace.
        ns: String,
    },
    /// The anti-retread check for one unit: dead ends in its neighbourhood.
    Retread {
        /// The unit uid about to be worked on.
        uid: String,
        /// How many hops to search for prior attempts (default 2).
        #[arg(long, default_value_t = 2)]
        depth: usize,
    },
    /// The signed-evidence balance for a unit, itemized by contributing edge.
    Evidence {
        /// The unit uid.
        uid: String,
    },
    /// (Re)write the state-digest reflection unit — the default cold-start read.
    Digest {
        /// The investigation namespace.
        ns: String,
        /// Print the digest without writing the reflection unit.
        #[arg(long)]
        dry_run: bool,
    },
    /// Recompute every unit's resolution from its edges, and report what changed.
    Rollup {
        /// The investigation namespace.
        ns: String,
    },
    /// Apply a strategy verb: the normal way to add to an investigation.
    Do {
        /// The investigation namespace.
        ns: String,
        /// The verb (see `jkb inv verbs <ns>`).
        verb: String,
        /// The new unit's body text.
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        /// The unit this verb acts on.
        #[arg(long = "on")]
        target: Option<String>,
        /// Weight for a signed evidence edge (`supports`/`contradicts`).
        #[arg(long)]
        weight: Option<f64>,
        /// Extra `facet=value` tag (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
    /// Add a unit of an explicit kind, with explicit edges — the escape hatch under `do`.
    Add {
        /// The investigation namespace.
        ns: String,
        /// The unit kind (see `jkb inv kinds <ns>`).
        kind: String,
        /// The unit's body text.
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        /// An edge from the new unit as `<type>:<target-uid>` (repeatable).
        #[arg(long = "edge")]
        edges: Vec<String>,
        /// Weight applied to the edges (signed evidence).
        #[arg(long)]
        weight: Option<f64>,
        /// A `facet=value` tag (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
    /// Link two existing units — including `equivalent_in_strength_to`, the anti-progress
    /// edge, which is a judgement about two existing statements rather than a new unit.
    Link {
        /// The source unit uid.
        src: String,
        /// The edge type.
        edge: String,
        /// The destination unit uid.
        dst: String,
        /// Weight (signed evidence edges only).
        #[arg(long)]
        weight: Option<f64>,
    },
    /// Set a unit's `promise=` rank (the frontier ordering knob).
    Promise {
        /// The unit uid.
        uid: String,
        /// The rank; higher sorts first.
        value: f64,
    },
    /// Set a unit's resolution: unresolved / success / `dead_end` / superseded / abandoned.
    /// A dead end is retained, never deleted — link what killed it so it teaches.
    Resolve {
        /// The unit uid.
        uid: String,
        /// The resolution.
        resolution: String,
    },
    /// Check whether a blocked route may be reopened: only a materially new mechanism,
    /// invariant, construction, or obstruction qualifies (`conjecture-attack`).
    Reopen {
        /// The blocked route's uid.
        route: String,
        /// The uid of the new mechanism/invariant/construction/obstruction.
        #[arg(long)]
        mechanism: String,
    },
    /// Mark observations stale because the code moved (`debugging`): every observation whose
    /// `commit-range=` is not `--window` is excluded from the frontier — never deleted.
    Stale {
        /// The investigation namespace.
        ns: String,
        /// The current commit range, e.g. `def456..HEAD`.
        #[arg(long)]
        window: String,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum DirArg {
    /// Follow edges away from the item ("what does this point at").
    Out,
    /// Follow edges into the item ("what points at this").
    In,
    /// Both directions.
    Both,
}

impl From<DirArg> for edge::Direction {
    fn from(d: DirArg) -> Self {
        match d {
            DirArg::Out => edge::Direction::Out,
            DirArg::In => edge::Direction::In,
            DirArg::Both => edge::Direction::Both,
        }
    }
}

#[derive(Subcommand)]
enum ItemCmd {
    /// Show one item's details + content. Text-like kinds (task/text/note/markdown) show
    /// in full; heavy kinds (pdf/image) show a bounded preview. `--preview N` caps either.
    Show {
        /// The item uid.
        uid: String,
        /// Max preview characters. Default: unbounded for text-like kinds, 800 otherwise.
        #[arg(long)]
        preview: Option<usize>,
    },
    /// Delete an item and everything that cascades with it (placements, edges, tags, its
    /// binding). Recorded in full, so `jkb undo` puts it all back. Refuses by default to
    /// delete investigation memory (a `dead_end`/`superseded` tombstone, or a unit an edge
    /// records as killed) or a synced-file-backed item that sync would just recreate.
    Rm {
        /// The item uid.
        uid: String,
        /// Delete anyway, past the memory / synced-file guards.
        #[arg(long)]
        force: bool,
    },
    /// Replace (or `--append` to) any item's content.
    Edit {
        /// The item uid.
        uid: String,
        /// New content (omit and pass `--stdin` to read from stdin).
        #[arg(num_args = 0..)]
        text: Vec<String>,
        /// Read the new content from stdin instead of the trailing args.
        #[arg(long)]
        stdin: bool,
        /// Append to the existing content (blank-line separated) instead of replacing.
        #[arg(long)]
        append: bool,
        /// Replace only while the content is still exactly this — what you read before editing.
        /// Refused as stale (exit non-zero, nothing written) if it changed since.
        #[arg(long, conflicts_with = "append", allow_hyphen_values = true)]
        expected: Option<String>,
        /// `--expected`, read from this file (its bytes exactly).
        #[arg(long, conflicts_with_all = ["append", "expected"])]
        expected_file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum MountCmd {
    /// Bind a namespace subtree to a directory for file sync.
    Create {
        /// Namespace to mount.
        ns: String,
        /// Backing directory.
        dir: PathBuf,
        /// Sync direction (default `bidirectional`; kept as-is when re-running).
        #[arg(long, value_enum)]
        mode: Option<ModeArg>,
        /// File-format serializer (default `document`; kept as-is when re-running).
        #[arg(long)]
        serializer: Option<String>,
        /// Include glob (e.g. `**/*.md`). Kept as-is when re-running; clear with
        /// `--no-include`.
        #[arg(long, conflicts_with = "no_include")]
        include: Option<String>,
        /// Drop the stored include glob, syncing every file under the directory.
        #[arg(long)]
        no_include: bool,
        /// Exclude glob. Kept as-is when re-running; clear with `--no-exclude`.
        #[arg(long, conflicts_with = "no_exclude")]
        exclude: Option<String>,
        /// Drop the stored exclude glob.
        #[arg(long)]
        no_exclude: bool,
        /// Conflict policy (default `manual`; kept as-is when re-running).
        #[arg(long, value_enum)]
        policy: Option<PolicyArg>,
    },
    /// List all mounts (namespace → serializer → backing directory).
    Ls,
}

#[derive(Subcommand)]
enum StagingCmd {
    /// List staging branches and the tasks landing on each.
    Ls {
        /// Include branches already merged into trunk (hidden by default: a spent batch
        /// must never be offered as a land target).
        #[arg(long)]
        all: bool,
    },
    /// Land a reviewed branch on a staging branch, as jkb's own operation: jkb admits it (the tasks'
    /// strategy lets you land, the head has a clean last review round, the target is the staging
    /// branch the tasks were started onto and never a default or protected branch, one landing per
    /// repository at a time) and the dev container's land runner runs jkb's merge queue on it. Waits
    /// for the result and exits with the queue's status, unless `--no-wait`.
    Land {
        /// The branch to land.
        branch: String,
        /// The staging branch to land it on.
        #[arg(long)]
        onto: String,
        /// The head to land: a full commit id. The branch's tip when omitted; the queue stalls if
        /// the branch moves after this.
        #[arg(long)]
        head: Option<String>,
        /// Any directory of the repository the tasks are in (default: this one). Nothing need be
        /// checked out there: the land runner lands in a clone of its own, and moves the staging
        /// branch in by a compare-and-swap (fast-forwarding a clean worktree that holds it).
        #[arg(long)]
        repo: Option<PathBuf>,
        /// How long the landing may run: `90s`, `45m`, `2h` (default 45m, at most 2h).
        #[arg(long, value_parser = exec_cli::parse_timeout)]
        timeout: Option<i64>,
        /// Print the landing's id and return at once; the session is told the result when it ends.
        #[arg(long)]
        no_wait: bool,
        /// The gate to run: `full` (always allowed), `fast` (only for a session whose landing gate
        /// is `ci`, or the operator), or `recorded` (as `fast`, and only when the head carries a
        /// recorded, passing fast-tier run: no gate runs). Default: the session's landing gate
        /// decides, and a `ci` session's landing is `recorded` when such a run exists, `fast`
        /// otherwise.
        #[arg(long, value_parser = ["fast", "full", "recorded"])]
        gate: Option<String>,
    },
    /// Whether a staging branch, as the forge has it, contains the repository's default branch as
    /// the forge has it — what a pull request from it needs, or the pull request opens with
    /// conflicts on whatever the default branch changed since the staging branch was cut. Both tips
    /// are the ones `jkb exec base` verifies (`--clone`, `--trust`, `--offline` as there), never
    /// this repository's own `origin/*` refs; a local branch that differs from the forge's (not
    /// pushed yet) is refused, since the pull request is opened from the forge's. When the branch
    /// lacks the default branch, names the commits it lacks, the files they touch, those the branch
    /// changed too, and the remedy: merge the default branch in, run the fast tier, push, and check
    /// again. Read only: fetches, pushes and merges nothing and writes no ref; opens no database.
    /// Exits 0 when the branch contains the default branch, 1 when it does not or that cannot be
    /// told. With `--json`, one object: `{branch, tip, forge, local, base, contains: true}`; with
    /// `contains: false`, also `merge_base`, `behind`, `commits` (`[{sha, subject, merge,
    /// files}]`), `commits_truncated`, `files`, `both_changed`, `remedy`; or `{branch, refused:
    /// {reason, message}}` (`no_repo`, `unverified`, `not_on_forge`, `local_differs`,
    /// `base_absent`, `tip_absent`, `unrelated`).
    Ready {
        /// The staging branch, read from the forge; this repository's `refs/heads/<branch>`, when
        /// it has one, must be at the same commit.
        branch: String,
        /// Any directory of the repository (default: this one).
        #[arg(long)]
        repo: Option<PathBuf>,
        /// A clean clone of the same remote, consulted when the remote cannot be asked. Its remote
        /// is trusted.
        #[arg(long)]
        clone: Option<PathBuf>,
        /// A remote URL the operator trusts. The repository's `origin` must be one of these or the
        /// clone's, or the default branch is unverified and nothing is asked of the network.
        #[arg(long)]
        trust: Vec<String>,
        /// Ask nothing of the network: the clean clone's `origin/main` and `origin/<branch>`, or
        /// unverified.
        #[arg(long)]
        offline: bool,
    },
    /// The staging branch's CI ledger: what CI said about its landings.
    Ci {
        #[command(subcommand)]
        cmd: StagingCiCmd,
    },
    /// Retire a staging branch that shares no history with trunk (it was cut before the history was
    /// rewritten, so nothing on it can land): for each unfinished task whose land target is it, clear
    /// that target, drop a `branch=` that shares no history either, release a claim whose session has
    /// ended, and reopen it at its approved design. Finished tasks are left as the branch's history.
    /// Says what it would do and writes nothing unless `--apply`; refuses a branch that shares history
    /// with trunk, which is a land-target move, not a retirement. The coordinator's and the
    /// operator's. With `--json`, the op's answer: `{repo, branch, applied, tasks: [{uid, title,
    /// cleared_target, dropped_branch, released_claim, status_from, status_to}], refused}`.
    Retire {
        /// The staging branch.
        branch: String,
        /// Any directory of the repository (default: this one).
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Write. Without it, only say what would be written.
        #[arg(long)]
        apply: bool,
    },
}

#[derive(Subcommand)]
enum StagingCiCmd {
    /// Ask the host's CI poller to read CI on `<branch>`'s unverified landings now, and show the
    /// state it leaves. The poller in `jkb serve` also runs on its own, woken by each landing.
    Fetch {
        /// The staging branch.
        branch: String,
    },
}

#[derive(Subcommand)]
enum CiCmd {
    /// Show what is known of a commit's CI: its verdict, runs and failing jobs, and the host
    /// poller's watch on it. Reads only: it opens no watch and makes no forge call.
    Show {
        /// The branch whose local tip to read (default: the current branch).
        branch: Option<String>,
        /// The commit to read instead of a branch's tip.
        #[arg(long)]
        commit: Option<String>,
    },
    /// Watch a commit's CI until it finishes, after a push: exits 0 when it is green (settled by a
    /// poll after this wait began), 1 when it is red, 2 when it is unknown (no CI ran, the watch
    /// expired or was refused, no forge pinned, the repository moved), with the reason. Run it in
    /// the background.
    Wait {
        /// The branch whose local tip to watch (default: the current branch).
        branch: Option<String>,
        /// The commit to watch instead of a branch's tip.
        #[arg(long)]
        commit: Option<String>,
        /// How long to wait: `90s`, `45m`, `2h` (default and most 2h).
        #[arg(long, value_parser = exec_cli::parse_timeout)]
        timeout: Option<i64>,
    },
}

#[derive(Subcommand)]
enum CheckCmd {
    /// Run a check command and record its result against this checkout's exact tree: the commit,
    /// its tree, whether the checkout was clean, the exit status, how long it took, and the tail of
    /// a failing run's output. Exits with the command's own status. A command may append per-step
    /// results to the file `$JKB_CHECK_STEPS` names, one JSON object per line:
    /// `{"name": …, "status": "pass"|"fail"|"skip", "secs": …, "detail": …}`.
    Run {
        /// Record the merge-base with this ref, which a diff-scoped check's coverage depends on.
        #[arg(long)]
        base: Option<String>,
        /// The task the run is for (an implementer or reviewer records only for its own, which it
        /// defaults to once bound to it).
        #[arg(long)]
        task: Option<String>,
        /// The command, after `--`: run directly, never through a shell.
        #[arg(last = true, required = true, num_args = 1..)]
        argv: Vec<String>,
    },
    /// Whether a recorded run of exactly this command, on exactly this tree and merge-base, may be
    /// reused instead of running it again: exit 0 to reuse, 1 to run it. A reused run replaces a
    /// reviewer's re-run, never the landing gate. For a run that recorded a scope, the command is
    /// run once more in plan mode (`$JKB_CHECK_PLAN_ONLY=1`, which builds and tests nothing) to ask
    /// what this checkout's change reaches, and only when its program is a `scripts/check.sh`.
    Reuse {
        /// The ref the run measured its merge-base against.
        #[arg(long)]
        base: Option<String>,
        /// The command, after `--`, exactly as it was run.
        #[arg(last = true, required = true, num_args = 1..)]
        argv: Vec<String>,
    },
    /// The recorded runs on a commit and its tree (default HEAD), local and CI side by side, newest
    /// first.
    Show {
        /// A commit, branch or tree.
        target: Option<String>,
        /// The repo key (default: this checkout's repository).
        #[arg(long)]
        repo: Option<String>,
        /// Print each failing run's output tail.
        #[arg(long)]
        excerpt: bool,
    },
    /// Record a run from a JSON report on stdin: for the host's CI fetchers, and by hand.
    Record {
        /// Read the report from stdin.
        #[arg(long, conflicts_with = "file")]
        stdin: bool,
        /// Record a result `jkb check run` saved because it could not be posted or dropped for
        /// `jkb serve`: a drop file (posted with its own finish key) or an unallocated report
        /// (recorded under this call's credential). The file is deleted once recorded.
        #[arg(long, value_name = "PATH")]
        file: Option<PathBuf>,
    },
    /// Waive a failing CI job's run, or take the waiver back. The operator's.
    Waive {
        /// The run's id.
        id: i64,
        /// Take the waiver back.
        #[arg(long)]
        clear: bool,
    },
}

#[derive(Subcommand)]
enum RepoCmd {
    /// Protect a branch of this repository from every landing (`jkb staging land`), beyond the
    /// default branches every repository has (main, master, trunk, develop), or stop protecting it.
    /// With no branch, list the protected ones. The operator's.
    Protect {
        /// The branch.
        branch: Option<String>,
        /// Stop protecting it.
        #[arg(long, requires = "branch")]
        unprotect: bool,
        /// The repo key (default: this directory's repository).
        #[arg(long)]
        repo: Option<String>,
    },
    /// Show whether `staging.land` scans what each landing brings for personal identifiers, or, with
    /// `--on`/`--off`, switch it. An advisory early warning, off by default: the pre-push scan
    /// (`jkb scrub pre-push`) is the guarantee. The operator's.
    Scrub {
        /// The repo key (default: this directory's repository).
        repo: Option<String>,
        /// Scan every landing of the repository.
        #[arg(long, conflicts_with = "off")]
        on: bool,
        /// Stop scanning its landings.
        #[arg(long)]
        off: bool,
    },
    /// Show a repository's land profile — which gate a landing runs (`jkb`: jkb's own queue;
    /// `command`: the stored gate, `jkb task gate`, run offline after a fetch; `none`: landed
    /// unverified) and what its jails get; with `--kind` or `--clear`, store or clear it. The
    /// operator's alone, on the host, to show as well as to change: the daemon refuses everyone else.
    LandProfile {
        /// The repo key.
        repo: String,
        /// The gate a landing runs: jkb, command or none.
        #[arg(long, value_name = "jkb|command|none", conflicts_with = "clear")]
        kind: Option<String>,
        /// A dependency fetcher over one directory's lockfile (repeatable): `<dir>` is relative to
        /// the repository's root, and `.` is the root itself (`pnpm:.`).
        #[arg(long, value_name = "bundler:<dir>|pnpm:<dir>", requires = "kind")]
        fetch: Vec<String>,
        /// Where the head pins a tool's version (repeatable).
        #[arg(
            long,
            value_name = "ruby=<file>|node=<file>|pnpm=<file>",
            requires = "kind"
        )]
        pin: Vec<String>,
        /// A service the gate needs the image to provide (repeatable).
        #[arg(long, value_name = "postgres", requires = "kind")]
        needs: Vec<String>,
        /// Clear the stored profile: landings run jkb's own queue.
        #[arg(long)]
        clear: bool,
    },
    /// Show which forge repository this repository is pinned to, and what its checkout's origin
    /// proposes (never used). With `--set` or `--clear`, the operator pins or unpins it, on the
    /// host: `--set` looks the forge's id for the repository up from the host first.
    Forge {
        /// The repo key (default: this directory's repository).
        repo: Option<String>,
        /// Pin it to `github:<owner>/<name>`.
        #[arg(long, value_name = "github:<owner>/<name>", conflicts_with = "clear")]
        set: Option<String>,
        /// The repository moved to a new forge repository, whose pull request numbers restart:
        /// record a forge epoch with the pin, so no pull request number recorded so far is looked
        /// up there. Required when the pin's GitHub id changes; refused when it does not.
        #[arg(long, requires = "set", conflicts_with = "clear")]
        moved: bool,
        /// Clear the pin (its forge epochs stay).
        #[arg(long)]
        clear: bool,
    },
}

#[derive(Subcommand)]
enum NsCmd {
    /// List namespaces (children of `scope`, or top-level if omitted).
    Ls { scope: Option<String> },
    /// Create one or more (nested) namespaces if absent. Idempotent — safe to re-run,
    /// e.g. to scaffold the standard roots (`repos tasks media references memory`).
    Mk {
        #[arg(required = true, num_args = 1..)]
        paths: Vec<String>,
    },
    /// Move a subtree to a new path.
    Mv { from: String, to: String },
    /// Remove an empty namespace (no child namespaces or item placements).
    Rm { path: String },
    /// Map a namespace — a tasks.md section's, a file's or a mount's — to the sprint a new task
    /// homed there with no `--under` is filed under (else its repo's Open work › Inbox). A synced
    /// file's top-level tasks still in that Inbox move to the mapped sprint on its next import.
    Step {
        /// The namespace path.
        path: String,
        /// The sprint's uid (`jkb design milestone ls <design>` lists them).
        #[arg(required_unless_present = "clear")]
        step: Option<String>,
        /// Remove the mapping.
        #[arg(long, conflicts_with = "step")]
        clear: bool,
    },
    /// Show or set a namespace's type. A type states what may live in the namespace
    /// (enforced on every write) and, for an investigation strategy, the verbs that
    /// drive it. Inherited by the whole subtree. With no `<type>`, shows the current one.
    Type {
        /// The namespace path. Omit with `--list`.
        path: Option<String>,
        /// The type to apply; omit to show the current one.
        type_name: Option<String>,
        /// List every registered namespace type and exit.
        #[arg(long, conflicts_with_all = ["path", "type_name"])]
        list: bool,
        /// Remove the namespace's own type, reverting it to untyped (it then inherits its
        /// nearest typed ancestor's, if any). Items already placed are untouched.
        #[arg(long, conflicts_with_all = ["type_name", "list"])]
        clear: bool,
    },
}

#[derive(Subcommand)]
enum TagCmd {
    /// List declared facets.
    Ls,
    /// Rename a facet across all applications.
    Rename { old: String, new: String },
}

#[derive(Subcommand)]
enum TaskCmd {
    /// Quick-add a task: `"text" !p1 @2026-07-15 +ns #facet=value ^dep-uid`.
    ///
    /// Every new task is filed under a sprint (a plan step): the one `--under` names; else the
    /// sprint its home namespace is mapped to (`jkb ns step`); else the Open work › Inbox of the
    /// repo its home names (`repos/<repo>/…`); else that of the repo you are in. It is refused only
    /// when none of these gives a sprint, or when the sprint named already holds 10 open tasks and
    /// no `--over-cap` reason is given.
    Add {
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        /// The task's body, stored after its title (`-` reads it from stdin). The title is at most
        /// 72 characters, after the quick-add modifiers are taken out; the detail goes here.
        #[arg(long)]
        body: Option<String>,
        /// Home the task in the ambient mount's backlog (`tasks/<mount>/.backlog`, e.g.
        /// `tasks/repos/jkb/.backlog`)
        /// instead of its inbox; filed in the same Open work › Inbox step. Outside a repo (with
        /// `--under`), confirms a global `tasks/.backlog`.
        #[arg(long)]
        backlog: bool,
        /// File it under `<uid>`: a sprint, or a task under one (`jkb design milestone ls
        /// <design>` lists the sprints). Under a task it is a subtask: the parent leaves the ready
        /// frontier until every subtask is terminal, so a task too big for one branch is split into the
        /// pieces that get worked. Defaults the new task's home to the parent's.
        #[arg(long)]
        under: Option<String>,
        /// Home the task in this namespace, taken **verbatim**.
        ///
        /// The quick-add `+<ns>` form is re-tokenized on whitespace along with the rest of
        /// the line, so a namespace containing a space (which `ns::normalize` permits, and
        /// which a synced directory named `my change` produces) creates a different, wrong
        /// namespace and swallows the remainder into the title. Pass the path here when it
        /// comes from a picker rather than from a person typing.
        #[arg(long)]
        home: Option<String>,
        /// Why it belongs in an `--under` sprint that already holds its cap of open tasks
        /// (recorded on the task as `over-cap=<why>`). Without it such a filing is refused, with
        /// the sprints it best matches (`jkb task suggest-sprint`) and the milestone to add a sprint
        /// to.
        #[arg(long, value_name = "WHY")]
        over_cap: Option<String>,
    },
    /// The sprints a task best matches, best first: its words and the files it names, scored
    /// against each sprint's text, its milestone and design titles, and the tasks it was founded
    /// with. Deterministic, with no model call. Full, triage, archived and retired sprints are never
    /// suggested; when only full ones match, it names the milestone to add a sprint to.
    #[command(name = "suggest-sprint", visible_alias = "suggest-step")]
    SuggestStep {
        /// The task's title words (omit with `--uid`).
        #[arg(num_args = 0..)]
        text: Vec<String>,
        /// Its body too (`-` reads it from stdin).
        #[arg(long)]
        body: Option<String>,
        /// Score this existing task instead (its title and body), leaving its own step out: where
        /// it might be moved to.
        #[arg(long, conflicts_with_all = ["text", "body"])]
        uid: Option<String>,
        /// Only this repo's sprints (default: every repo's).
        #[arg(long)]
        repo: Option<String>,
        /// At most this many (default 3, at most 10).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// List the ready frontier (optionally scoped/filtered by DSL terms).
    Next {
        #[arg(num_args = 0..)]
        terms: Vec<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Show a single task in full: metadata and untruncated content.
    Show {
        /// The task uid (the `task:` prefix is optional).
        uid: String,
    },
    /// Edit a task's metadata: any of `--status` / `--priority` / `--due`.
    Set {
        /// The task uid (the `task:` prefix is optional).
        uid: String,
        /// New status (`open`/`in_progress`/`needs_review`/`done`/`cancelled`;
        /// `blocked` is derived and rejected).
        #[arg(long)]
        status: Option<String>,
        /// New priority (lower is more important).
        #[arg(long)]
        priority: Option<i64>,
        /// New ISO due date, e.g. `2026-07-15`.
        #[arg(long)]
        due: Option<String>,
    },
    /// Edit a task's body text: replace it, or `--append` to it. Content comes from
    /// the trailing args, or from stdin with `--stdin` (handy for multi-line notes).
    Edit {
        /// The task uid (the `task:` prefix is optional).
        uid: String,
        /// The new content (omit and pass `--stdin` to read it from stdin).
        #[arg(num_args = 0..)]
        text: Vec<String>,
        /// Read the new content from stdin instead of the trailing args.
        #[arg(long)]
        stdin: bool,
        /// Append to the existing content (blank-line separated) instead of replacing.
        #[arg(long)]
        append: bool,
        /// Replace only while the content is still exactly this — what you read before editing.
        /// Refused as stale (exit non-zero, nothing written) if it changed since.
        #[arg(long, conflicts_with = "append", allow_hyphen_values = true)]
        expected: Option<String>,
        /// `--expected`, read from this file (its bytes exactly).
        #[arg(long, conflicts_with_all = ["append", "expected"])]
        expected_file: Option<PathBuf>,
    },
    /// Add or remove a `facet=value` tag on a task.
    Tag {
        #[command(subcommand)]
        cmd: TaskTagCmd,
    },
    /// Add a `depends_on` edge (cycle-guarded): `<uid>` now depends on `<dep>`.
    Depend {
        /// The dependent task uid.
        uid: String,
        /// The dependency task uid it should wait on.
        dep: String,
    },
    /// Remove a `depends_on` edge from `<uid>` to `<dep>`.
    Undepend {
        /// The dependent task uid.
        uid: String,
        /// The dependency task uid to detach.
        dep: String,
    },
    /// Record the staging branch a task's work lands on, without claiming or starting it: the note
    /// `jkb task start --onto` writes. Refused for a default branch, a protected one, a session
    /// branch and a finished task; the operator's or a coordinator's. `jkb undo` takes it back.
    LandTarget {
        /// The task uid.
        uid: String,
        /// The staging branch its work lands on.
        #[arg(long)]
        onto: String,
    },
    /// Place a task under a namespace: a reference mirror, or its primary `--home`.
    Place {
        /// The task uid.
        uid: String,
        /// The namespace path to place it under.
        ns: String,
        /// Make this the task's sole primary home (default: a reference mirror).
        #[arg(long)]
        home: bool,
    },
    /// Move an existing task under another parent: a task, or a milestone's sprint.
    ///
    /// Replaces its parent (one transaction; `jkb undo` restores the old one) and leaves its
    /// placements and binding alone. The new parent must be a sprint or a task under one. A
    /// synced file's line moves only from a top-level line to a parent outside its file — to
    /// re-indent it, edit the file.
    ///
    /// Several uids (or `--stdin`, one per line) move in one transaction, all or nothing, and one
    /// `jkb undo` reverts them all; `--dry-run` runs the moves and rolls them back, printing what
    /// they would do.
    Move {
        /// The task uids.
        #[arg(num_args = 0..)]
        uids: Vec<String>,
        /// The new parent: a task uid or a sprint uid.
        #[arg(long)]
        under: String,
        /// Read the task uids from stdin, one per line, after any given here.
        #[arg(long)]
        stdin: bool,
        /// Write nothing: report what the moves would do.
        #[arg(long)]
        dry_run: bool,
        /// Why they belong in a sprint that already holds its cap of open tasks (recorded on each
        /// as `over-cap=<why>`).
        #[arg(long, value_name = "WHY")]
        over_cap: Option<String>,
    },
    /// Remove a task's reference (mirror) placement under a namespace (inverse of `place`).
    Unplace {
        /// The task uid.
        uid: String,
        /// The namespace path whose mirror to remove.
        ns: String,
    },
    /// Detach a task from a file it is still bound to: `--managed` (not written to any repo).
    Bind {
        /// The task uid.
        uid: String,
        /// Bind as `managed:` — not written to any repo.
        #[arg(long)]
        managed: bool,
    },
    /// Claim a task for an owner (defaults to this process), atomically starting it.
    Claim {
        /// The task uid.
        uid: String,
        /// The liveness-checkable owner id (default: through an attested call, its Claude
        /// session, the only owner `jkb serve` then accepts; else `JKB_AGENT_ID`, else
        /// `host:pid`).
        #[arg(long)]
        owner: Option<String>,
    },
    /// List a task's subtasks. Emits the same shape as `jkb ls`, so a tree can expand a
    /// parent into its children with the same parser it uses for a namespace.
    Subtasks {
        /// The parent task uid.
        uid: String,
        /// Include terminal (`done`/`cancelled`) subtasks.
        #[arg(short = 'a', long)]
        all: bool,
    },
    /// Start work: claim the task and record the branch and repo it is being done on, so
    /// `jkb task close-merged` can close it once that branch lands. Both default from the
    /// git repo in the current directory. Starting a swarm group's lead (`swarm-lead=`) starts
    /// every unfinished task of the group with the same owner and branch, or nothing.
    Start {
        /// The task uid.
        uid: String,
        /// The branch (default: the current branch here).
        #[arg(long)]
        branch: Option<String>,
        /// The branch this one was cut from and will land on. Recorded as `--branch`'s land
        /// target, and it is what the cut point is measured against — without it only the
        /// branch's own tip can be measured, which reads as "nothing has happened here" on a
        /// branch that already has commits.
        #[arg(long)]
        onto: Option<String>,
        /// The repo key (default: the basename of this git repo's root).
        #[arg(long)]
        repo: Option<String>,
        /// The liveness-checkable owner id (default: through an attested call, its Claude
        /// session, the only owner `jkb serve` then accepts; else `JKB_AGENT_ID`, else
        /// `host:pid`).
        #[arg(long)]
        owner: Option<String>,
    },
    /// Open an isolated session for a task: its own git worktree and branch, claimed so no
    /// other terminal — or swarm run — starts the same task. Re-running returns the same
    /// session, so it is safe to invoke from a button.
    Work {
        /// The task uid.
        uid: String,
        /// The branch this session's work will land on (default: the branch you are on, or
        /// a new one cut from trunk and named after this task).
        #[arg(long)]
        onto: Option<String>,
    },
    /// Land a session: rebase its branch onto the target, run the gate on the result, and only
    /// on green fast-forward the target, mark the task done and clean the session up. Serialized
    /// per repo.
    Land {
        /// The task uid.
        #[arg(required_unless_present = "break_lock")]
        uid: Option<String>,
        /// The command that verifies the integrated result (remembered for this repo).
        #[arg(long)]
        gate: Option<String>,
        /// Land without running a gate.
        #[arg(long, conflicts_with = "gate")]
        no_gate: bool,
        /// Keep the session worktree and branch after landing.
        #[arg(long)]
        keep_worktree: bool,
        /// Land without a recorded review. The waiver is recorded on the task, so a
        /// bypass is visible rather than invisible.
        #[arg(long)]
        no_review: bool,
        /// Run the gate here on the host rather than in the dev container, where it runs by default
        /// for a checkout the container shares — it is the candidate's own, container-written code
        /// (design D52.12). Recorded on the task.
        #[arg(long, conflicts_with = "no_gate")]
        gate_on_host: bool,
        /// Drop this repo's land lease, whoever holds it, and land nothing — for a holder that is
        /// gone for good but cannot be proven so (another machine, a session never seen to end).
        /// Host only.
        #[arg(long, conflicts_with_all = ["gate", "no_gate", "keep_worktree", "no_review", "gate_on_host"])]
        break_lock: bool,
    },
    /// File a code review's findings, and record that it ran so `task land` can require one.
    Review {
        #[command(subcommand)]
        cmd: TaskReviewCmd,
    },
    /// Drop a session without landing it: remove the worktree, and release the claim and
    /// reopen the task unless it has already finished or someone else has claimed it. The
    /// branch is kept unless you ask for it to go.
    Abandon {
        /// The task uid.
        uid: String,
        /// Discard uncommitted changes in the session worktree.
        #[arg(long)]
        force: bool,
        /// Also delete the session branch (its commits are lost).
        #[arg(long)]
        delete_branch: bool,
    },
    /// List the task sessions in flight in this repo.
    Sessions,
    /// Show, set, or clear the command that verifies a landing in this repo.
    Gate {
        /// The command to remember (omit to show the current one).
        cmd: Option<String>,
        /// Forget this repo's gate command.
        #[arg(long, conflicts_with = "cmd")]
        clear: bool,
    },
    /// Close tasks whose work is proven to have landed, and whose subtasks are all terminal;
    /// anything else is reported with the reason.
    ///
    /// Two proofs, in this order: a landing **jkb itself recorded** (`jkb task land`, or the
    /// merge queue's `jkb task landed`), and otherwise a recorded pull request in state `MERGED`.
    /// The first is what a locally-grafted branch has, since there is no pull request to ask
    /// about. Either is **spent** once the task has been put back to work since — a reopened task
    /// is not closed again on the strength of the landing it was reopened from.
    ///
    /// Works with merge-commit, squash and rebase merges alike, and needs no cut point, because
    /// it asks GitHub about an id rather than asking the commit graph about a branch name.
    CloseMerged {
        /// Only consider tasks tagged with this repo (default: this git repo's key).
        #[arg(long)]
        repo: Option<String>,
        /// Report what would close without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Propose tasks that look already done, judged against this checkout's trunk; change nothing
    /// unless `--confirm` names tasks to close.
    ///
    /// **Likely landed**: the task's reviewed commit (its review record's head, else a legacy
    /// `reviewed=` tag, shown as unverified) is an ancestor of trunk. **Likely obsolete**: every
    /// `path:line` its body names is gone at trunk, or none of the code it quotes is left in those
    /// files — a hint to check by hand, never closed from here. What git could not answer is listed
    /// as unprobed, never as "not landed".
    ///
    /// `--confirm <uid>...` probes each named task again and closes it only if it is a likely-landed
    /// proposal now, recording the reviewed commit on the transition (`jkb task why`). Closing is
    /// a landing, so it is for whoever may land the task: the operator, or a coordinator where the
    /// task's strategy lets one. Unlike `close-merged`, this is never run by a hook: a commit on
    /// trunk is evidence a person confirms, not proof.
    Reconcile {
        /// The repository (default: this git repo's key); it must be this checkout's.
        #[arg(long)]
        repo: Option<String>,
        /// Close these proposals.
        #[arg(long, num_args = 1.., value_name = "UID")]
        confirm: Vec<String>,
    },
    /// Record that a branch was grafted onto another — for the merge queue, which is bash and
    /// cannot write the record directly the way `jkb task land` does.
    ///
    /// A landing event is a **trusted** fact — readers act on it without re-deriving anything
    /// from refs — and this verb verifies nothing of its own: the caller performed the graft and
    /// gated it, and is reporting what it did. That is why the recorded event is
    /// `observed_landed` and not `land`, whose guard asks whether jkb *may perform* a graft that
    /// here has already happened. Run by hand for work that did not land, it records a falsehood,
    /// so it is the merge queue's verb rather than a general one.
    ///
    /// A task on the branch that was never started, or was abandoned, has no landing recorded:
    /// it is named on stderr, and the verb exits non-zero after recording the rest.
    Landed {
        /// The branch that was grafted.
        branch: String,
        /// The branch it was grafted onto.
        #[arg(long)]
        onto: String,
        /// Record nothing: exit non-zero unless every open task on the branch could be recorded as
        /// landed — a reviewer approved the branch's head (a clean recorded round of exactly that
        /// commit, or the operator's waiver of it) and this caller may land it. The merge queue
        /// asks this before it grafts, so an unapproved head never reaches the base.
        #[arg(long)]
        check: bool,
        /// The commit of `branch` that was grafted (or, with `--check`, would be), instead of the
        /// branch's tip read now — so a commit made after the queue read the branch is not
        /// recorded as the head that landed. A full commit id.
        #[arg(long)]
        head: Option<String>,
        /// The gate the graft ran (`fast` or `full`). With `--check`, a `fast` landing onto a
        /// staging branch whose CI is red is refused with exit 4.
        #[arg(long, value_parser = ["fast", "full"])]
        gate: Option<String>,
        /// The commit the graft left `--onto` at: what CI runs on when the branch is pushed.
        #[arg(long, conflicts_with = "check")]
        post: Option<String>,
        /// How long the graft's gate ran, in seconds.
        #[arg(long, conflicts_with = "check")]
        gate_secs: Option<u64>,
    },
    /// Decline a task the operator sent this session (Code Factory's Send to), saying why: it is
    /// no longer sent to this session, and the operator sees the reason. Only the session it was
    /// sent to may.
    Decline {
        /// The task uid.
        uid: String,
        /// Why it is declined.
        #[arg(long)]
        reason: String,
    },
    /// Release a task's claim held by an owner (defaults to this process).
    Release {
        /// The task uid.
        uid: String,
        /// The owner id whose claim to release (default: through an attested call, its Claude
        /// session, the only owner `jkb serve` then accepts; else `JKB_AGENT_ID`, else
        /// `host:pid`).
        #[arg(long)]
        owner: Option<String>,
    },
    /// Archive session worktrees a landing could not move, and delete aged-out archives. Also
    /// compacts the message queue (idle groups, consumed-and-expired messages); `--dry-run` skips
    /// the compaction, and a database that cannot be opened stops only the compaction.
    ///
    /// A session cannot remove its OWN worktree — Claude Code protects a project's `.claude`
    /// policy files from the agent whose policy they are, and the refusal propagates up to the
    /// directory containing them — so `land` records what it could not move and this finishes
    /// the job from anywhere else. Disposal is a rename into `<repo>/.jkb/archive`, never a
    /// delete; the delete happens here, once an archive is past `--retain-days`.
    Reap {
        /// Delete archives older than this many days.
        #[arg(long, default_value_t = archive::RETAIN_DAYS)]
        retain_days: u64,
        /// Report what would happen and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Drop the sweep's lease when its holder is gone for good.
        ///
        /// There is no automatic escape and there should not be: a holder on another host
        /// cannot be probed, and breaking a live sweeper's lock is what the lock prevents. A
        /// container killed mid-sweep and then rebuilt leaves one nothing can ever clear.
        #[arg(long)]
        break_lock: bool,
        /// Also delete this repo's local `worktree-agent-*` branches that Claude Code left behind
        /// when it removed an agent's worktree — only those checked out nowhere and whose every
        /// commit is already in trunk. Run from inside the repo; with `--dry-run`, lists them.
        #[arg(long, conflicts_with = "watch")]
        agent_branches: bool,
        /// Also remove this repo's spent Claude Code agent worktrees (`.claude/worktrees/agent-*`):
        /// clean, unlocked, ordinarily linked, inactive for `--min-age-hours`, and not in flight —
        /// held by a claim, a running subagent or a jkb session, or named by `--keep`. Never
        /// forced, never a `git worktree prune`, and the branches are kept. Run from inside the repo,
        /// on the host (the sandbox cannot write `.git/worktrees`); with `--dry-run`, lists them.
        #[arg(long, conflicts_with = "watch")]
        agent_worktrees: bool,
        /// An agent worktree in flight, by directory name (`agent-<id>`) or agent id: never removed
        /// by `--agent-worktrees` (repeatable).
        #[arg(long, requires = "agent_worktrees")]
        keep: Vec<String>,
        /// Keep an agent worktree whose git state (HEAD, index, reflog) changed within this many
        /// hours.
        #[arg(long, default_value_t = 24, requires = "agent_worktrees")]
        min_age_hours: u64,
        /// Keep sweeping, for the installed service. Ctrl-C stops it.
        #[arg(long)]
        watch: bool,
        /// Seconds between sweeps under `--watch`.
        #[arg(long, default_value_t = 900)]
        interval_secs: u64,
    },
    /// Reclaim claims whose owner is **proven** gone (the deterministic crash-recovery scan).
    /// Keeps every other claim — one whose owner is alive, one in `--keep`, and one whose owner
    /// cannot be established at all, which is reported and never cleared, since treating an
    /// unobtainable answer as "dead" frees a live agent's task. A live coordinator passes its
    /// own owner so it never reclaims its own in-flight work.
    Reclaim {
        /// Owner id(s) to always preserve (repeatable), e.g. this run's own owner.
        #[arg(long)]
        keep: Vec<String>,
    },
    /// Ensure every task homed outside `tasks/` has a `tasks/…` mirror (symbolic link),
    /// so `tasks/**` is the complete task index. Idempotent; sync does this automatically.
    Mirror,
    /// Show how a task reached its current state: every lifecycle transition, who applied it,
    /// and the evidence each one fired on.
    ///
    /// The read this area most obviously lacked. Fourteen must-fix findings in the
    /// `staging-workflow` corpus are a task held in some state with no way to see why, and each
    /// one was a debugging session; the history makes it one command.
    Why {
        /// The task uid.
        uid: String,
    },
    /// List the open tasks no sprint reaches, grouped by repo — the set `jkb doctor` counts and
    /// `is:unplanned` matches. Each escaped the write-side rule that files every task under a
    /// sprint; `jkb task move <uid> --under <sprint>` plans one.
    Unplanned {
        /// Only this repo's (`repo=` key, the segment after `repos/`).
        #[arg(long)]
        repo: Option<String>,
    },
    /// The work board: a repo's tasks by workflow phase, one block per phase, each task with its
    /// claim holder and what it waits on. Moving one is `jkb workflow fire <uid> <event> --from
    /// <phase>`.
    Board {
        /// Only this repo's tasks (default: the repo you are in; every repo's outside one).
        #[arg(long, conflicts_with = "all_repos")]
        repo: Option<String>,
        /// Every repo's tasks.
        #[arg(long)]
        all_repos: bool,
        /// Only the tasks under this milestone's sprints.
        #[arg(long, visible_alias = "milestone", conflicts_with = "no_plan")]
        plan: Option<String>,
        /// Only the tasks under no milestone.
        #[arg(long)]
        no_plan: bool,
        /// Only the tasks under this sprint.
        #[arg(long, visible_alias = "sprint")]
        step: Option<String>,
        /// Only the tasks running this strategy (`name@2` matches `name`).
        #[arg(long)]
        strategy: Option<String>,
        /// Only the claimed tasks.
        #[arg(long, conflicts_with = "unclaimed")]
        claimed: bool,
        /// Only the unclaimed tasks.
        #[arg(long)]
        unclaimed: bool,
        /// Also list the most recently landed and cancelled tasks.
        #[arg(long)]
        settled: bool,
        /// Group by sprint instead of by stage: one block per sprint of a real milestone (queue
        /// order), then Open work (started tasks in the Open work inbox), then No plan.
        #[arg(long)]
        by_step: bool,
    },
    /// Show or record the pull request that will prove this task's work landed.
    ///
    /// With no number, discovers it from the task's branch and records what it finds. The number
    /// is what is kept: it is minted by GitHub and never reused within one forge repository, so
    /// once recorded, a branch that is deleted, renamed or reused cannot change the answer. A
    /// number recorded before the repository moved (`jkb repo forge --moved`) is not consulted.
    Pr {
        /// The task uid.
        uid: String,
        /// The pull request number (omit to discover it from the task's branch).
        number: Option<i64>,
    },
}

#[derive(Subcommand)]
enum TaskReviewCmd {
    /// File a review's findings as tasks under a namespace of their own, one section per severity
    /// (`must-fix` blocks landing). Reads the reviewer workflow's result — a JSON object with a
    /// `findings` array of `{severity, summary, file, line, scenario, fix}` — from a file, or from
    /// stdin with `-`.
    ///
    /// The findings are filed under the reviewed task's plan step, beside it: the task this caller
    /// is bound to, else the one `--task` names, else (neither, or a task under no step) the repo's
    /// Open work › Inbox.
    ///
    /// A round that found nothing is `--clean`, with no result to write: the same filing an empty
    /// result from one reviewer that came back makes, through the same op.
    File {
        /// The namespace to file them under, e.g. `repos/<repo>/codereviews/<folder>`, which must be
        /// new; or the parent `repos/<repo>/codereviews`, below which the round gets a fresh
        /// namespace of its own (`<date>-<branch>-<n>`, printed).
        #[arg(long)]
        findings: String,
        /// The workflow's result, as JSON (`-` for stdin). Required unless `--clean`.
        #[arg(long, required_unless_present = "clean")]
        from: Option<PathBuf>,
        /// File a clean round: one reviewer read the whole change, came back, and found nothing.
        /// Files the one "clean review" item an empty result files; refused with `--from`.
        #[arg(long, conflicts_with = "from")]
        clean: bool,
        /// The task this review is of, when this caller is bound to none: its findings go under that
        /// task's plan step. A caller bound to a task files for that task only.
        #[arg(long)]
        task: Option<String>,
    },
    /// Record a review against a branch: tags every task working that branch with the
    /// reviewed SHA and the findings namespace, and moves `in_progress` to `needs_review`.
    Record {
        /// The reviewed branch (default: the current branch here).
        #[arg(long)]
        branch: Option<String>,
        /// The reviewed HEAD (default: this branch's HEAD).
        #[arg(long)]
        sha: Option<String>,
        /// The namespace holding the review's findings, or the parent `file` was given: then the
        /// round this caller filed below it most recently for a task of `--branch`, and has not
        /// recorded yet.
        #[arg(long)]
        findings: String,
    },
}

#[derive(Subcommand)]
enum TaskTagCmd {
    /// Apply `facet=value` to a task.
    Add {
        /// The task uid.
        uid: String,
        /// The tag as `facet=value`.
        facet_value: String,
    },
    /// Make `facet=value` the facet's **only** value, replacing any others.
    ///
    /// Use for facets with one true answer — `branch=`, `repo=` — where a second value is a
    /// contradiction rather than extra information (design D36.6).
    Set {
        /// The task uid.
        uid: String,
        /// The tag as `facet=value`.
        facet_value: String,
    },
    /// Remove `facet=value` from a task.
    Rm {
        /// The task uid.
        uid: String,
        /// The tag as `facet=value`.
        facet_value: String,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Print the service units for this platform (a dry run of `install`), each under a comment
    /// naming the file `install` writes it to.
    Print,
    /// Write the service unit and print the command to activate it.
    Install,
    /// Remove the installed service unit.
    Uninstall,
    /// Print every unit `install` writes, one per line as `label<TAB>path<TAB>role` — what setup.sh
    /// activates, so neither the list nor the paths are copied into it by hand.
    Units,
    /// Print where `jkb serve` writes its token for this database (it does so once it is listening).
    TokenPath,
    /// Print the address the `com.jkb.serve` unit listens on, as a `JKB_REMOTE` URL.
    ServeUrl,
}

#[derive(Subcommand)]
enum CommandsCmd {
    /// Write the bundled slash commands into the Claude Code commands directory.
    Install,
    /// Remove the bundled slash commands.
    Uninstall,
    /// List the bundled commands and their install location (a dry run).
    List,
}

#[derive(Subcommand)]
enum ViewCmd {
    /// Save (or overwrite) a named view from DSL terms.
    Save {
        name: String,
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
    },
    /// List saved views.
    Ls,
    /// Run a saved view.
    Run { name: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum RouteArg {
    Vector,
    Fts,
    Hybrid,
}

impl From<RouteArg> for SearchRoute {
    fn from(r: RouteArg) -> Self {
        match r {
            RouteArg::Vector => Self::Vector,
            RouteArg::Fts => Self::Fts,
            RouteArg::Hybrid => Self::Hybrid,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Import,
    Export,
    Bidirectional,
}

impl From<ModeArg> for SyncMode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Import => SyncMode::Import,
            ModeArg::Export => SyncMode::Export,
            ModeArg::Bidirectional => SyncMode::Bidirectional,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum PolicyArg {
    DiskWins,
    KbWins,
    Manual,
}

impl From<PolicyArg> for ConflictPolicy {
    fn from(p: PolicyArg) -> Self {
        match p {
            PolicyArg::DiskWins => ConflictPolicy::DiskWins,
            PolicyArg::KbWins => ConflictPolicy::KbWins,
            PolicyArg::Manual => ConflictPolicy::Manual,
        }
    }
}

fn main() {
    closed_stdout::install();
    if let Err(err) = run(Cli::parse()) {
        if closed_stdout::is_stdout_closed(&err) {
            std::process::exit(closed_stdout::EXIT_STATUS);
        }
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

/// `words` (a `jkb` call's first two non-option words) as `<sub>[.<sub2>]`, keeping only words that
/// are real subcommands of this CLI: agent tracing's command token, which must never carry an
/// argument. `None` when the first is no subcommand.
pub(crate) fn jkb_subcommands(words: &[&str]) -> Option<String> {
    use clap::CommandFactory as _;
    let root = Cli::command();
    let first = root.find_subcommand(words.first()?)?;
    let name = first.get_name().to_owned();
    match words.get(1).and_then(|w| first.find_subcommand(w)) {
        Some(second) => Some(format!("{name}.{}", second.get_name())),
        None => Some(name),
    }
}

#[allow(clippy::too_many_lines)] // a flat command dispatcher; one arm per subcommand
fn run(cli: Cli) -> Result<()> {
    // THE ORDER, in one place. (1) `notify`, in every mode — the one dispatch, not one per mode.
    // (2) Remote mode, before anything else with a side effect. (3) Everything that opens a database.
    //
    // (1) `notify` touches no database in any mode, so it is safe ahead of remote mode — its only
    // writes are its own log and the daemon-unreachable marker. It must be: `open_db` verifies the migrations and spawns the writer thread — 110 ms
    // against the real database — and `notify hook` runs after EVERY tool call, the cost design N7
    // measured and rejected; and when a newer branch's migration locks an older binary out of the
    // database, `open_db` fails and nothing would ever withdraw. Ahead of remote mode because remote
    // mode's refusals (`JKB_DB` beside `JKB_REMOTE`) exit before the hook can log, onto a stderr
    // the shim discards — every notification lost silently (stage-5 review).
    if let Command::Notify { cmd } = &cli.command {
        return notify::run(cmd, cli.json);
    }
    // The attestation hook, likewise: the harness runs it on every tool call, and it talks only to
    // `jkb serve`, with the container's credential.
    if let Command::Attest { cmd } = &cli.command {
        rbac_cli::attest(cmd);
        // ...and the one jkb the dev container runs outside the agent's sandbox, from the operator's
        // kit, on every tool call. So it is where the bundled commands and subagent types reach the
        // container's Claude config: remote mode below never installs them, and the sandbox denies
        // the agent's own writes there. A stamp read when nothing changed; silent, so the hook's
        // stdout stays its protocol.
        commands::ensure_installed();
        return Ok(());
    }

    // The trace hook, likewise: the harness runs it at every turn's end, and it writes only the
    // activity spool under `~/.jkb/logs`, never a database.
    if let Command::Trace {
        cmd: trace_cli::TraceCmd::Hook,
    } = &cli.command
    {
        trace_cli::hook();
        return Ok(());
    }

    // The dev container's forwarder, likewise: it talks only to `jkb serve`, with the container's
    // credential, and runs outside the sandbox from the entrypoint's supervise loop.
    if let Command::Exec {
        cmd: exec_cli::ExecCmd::Forward { once },
    } = &cli.command
    {
        return exec_cli::forward::run_cli(*once);
    }
    // ...and its land runner, the same way.
    if let Command::Exec {
        cmd:
            exec_cli::ExecCmd::LandRunner {
                once,
                rehearse,
                jail_check,
            },
    } = &cli.command
    {
        return exec_cli::land_runner::cli(*once, *rehearse, jail_check.as_deref());
    }
    // ...and the land gate it starts as `jkb-land`, which talks to nothing at all.
    if let Command::Exec {
        cmd: exec_cli::ExecCmd::LandGate,
    } = &cli.command
    {
        return exec_cli::land_runner::gate_cli();
    }

    // The generated-docs drift check (D55.6, amended): it reads only the checkout's `docs/`, so it
    // runs ahead of remote mode and opens no database — `scripts/check.sh` and CI run it, and a gate
    // must not migrate, depend on or be refused by whatever store the machine holds. Not even
    // `commands::ensure_installed`, which writes the user's Claude config.
    if let Command::Design {
        cmd:
            DesignCmd::Export {
                check: true,
                against_db: false,
                repo,
                ..
            },
    } = &cli.command
    {
        return design_export::check_files(repo.as_deref(), cli.json);
    }

    // `jkb exec pin`, `base` and `diff` are git and a hash: no database, no daemon, in any mode
    // (Code Factory runs `base` and `diff` on the host).
    if let Command::Exec { cmd } = &cli.command {
        if let Some(done) = exec_cli::no_database(cmd, cli.json) {
            return done;
        }
    }
    // `jkb code` is git and the files themselves, likewise: Code Factory's Code tab runs it on the
    // host.
    if let Command::Code { cmd } = &cli.command {
        return code_cli::run(cmd, cli.json);
    }
    // `jkb scrub pre-push` is git and the embedded scanner, likewise: the pre-push hook runs it on the
    // host, and in the container (where it finds no denylist and refuses).
    if let Command::Scrub { cmd } = &cli.command {
        scrub::run(cmd);
        return Ok(());
    }
    // `jkb staging ready` is git and a verified base, likewise.
    if let Command::Staging {
        cmd: StagingCmd::Ready { .. },
    } = &cli.command
    {
        return staging_ready_cli(&cli.command, cli.json);
    }

    // (2) With JKB_REMOTE set this process must never open a database — on the dev container's
    // kernel that is the host's `jkb.db`, which a process on each side of the bind corrupts — so
    // every other command either goes to the daemon or is refused here, at dispatch, before it has
    // run git, written a file or opened anything.
    if let Some(remote) = remote::target() {
        return remote::run(cli, &remote);
    }
    // A caller given a ticket or a role token is served as that principal (D52.3), and only `jkb serve`
    // holds the tickets and checks every op — so it goes there, through the same table of what may run
    // remotely, rather than opening the database as the operator.
    if remote::scoped_token().is_some() {
        return remote::run(cli, &remote::daemon_url());
    }

    // Keep the bundled Claude Code commands/workflows fresh in the user's config dir
    // (best-effort, silent). Skipped for explicit `jkb commands …` so it never fights the
    // user's own install/uninstall.
    if !matches!(cli.command, Command::Commands { .. }) {
        commands::ensure_installed();
    }

    let db_path = cli.db.clone().unwrap_or_else(default_db_path);
    // THE SWEEP OPENS THE DATABASE PER PASS, never before the loop. `open_db` runs the migrations,
    // which refuse outright when the shared `~/.jkb/jkb.db` carries one this binary does not know —
    // routine across branches here. The host's `com.jkb.reap` unit is whichever binary `setup.sh`
    // last installed, so an open up front turned the one process that finishes every deferred
    // landing into a launchd restart-loop, with the only symptom in reap.log. The sweep's records
    // were beside the database for that reason; they are in it now (tasks S6.4 stage 3), so each
    // pass opens it (`reap_once`), as the queue's compaction does (`compact_queue`), and a failure is
    // reported and never stops the service.
    if let Command::Task {
        cmd: cmd @ TaskCmd::Reap { .. },
    } = cli.command
    {
        let TaskCmd::Reap {
            retain_days,
            dry_run,
            break_lock,
            agent_branches,
            agent_worktrees,
            keep,
            min_age_hours,
            watch,
            interval_secs,
        } = cmd
        else {
            unreachable!("matched above")
        };
        return cmd_task_reap(
            &db_path,
            ReapFlags {
                retain_days,
                dry_run,
                break_lock,
                watch,
                interval_secs,
            },
            RepoAsks {
                agent_branches,
                agent_worktrees: agent_worktrees.then_some((keep, min_age_hours)),
            },
            cli.json,
        );
    }
    // The daemon opens the database itself, so that a database it cannot serve still gets a daemon
    // that says why rather than a supervisor restart-loop — see `cmd_serve`.
    if let Command::Serve { addr, token_file } = cli.command {
        // Its error too goes to serve.log under launchd, so it is stamped like every other line.
        if let Err(err) = cmd_serve(&db_path, addr, token_file) {
            jkb_daemon::log::err(&format!("error: {err:#}"));
            std::process::exit(1);
        }
        return Ok(());
    }
    // `jkb service` writes and describes units; it reads no rows. Opened first, a database a newer jkb
    // migrated stopped setup.sh at `service install` — so it never started the daemon that would
    // have said `schema_newer`, and reported the watcher as unwritable instead.
    if let Command::Service { cmd } = cli.command {
        return match cmd {
            ServiceCmd::Print => service::print(&db_path),
            ServiceCmd::Install => service::install(&db_path),
            ServiceCmd::Uninstall => service::uninstall(&db_path),
            ServiceCmd::Units => service::units(&db_path),
            ServiceCmd::ServeUrl => {
                // The unit passes no `--addr`, so it listens on serve's default.
                println!("http://{}", jkb_daemon::DEFAULT_ADDR);
                Ok(())
            }
            ServiceCmd::TokenPath => {
                // The unit passes no `--addr`, so its token is keyed by serve's default port.
                let port = jkb_daemon::DEFAULT_ADDR
                    .parse::<std::net::SocketAddr>()
                    .map_or(7117, |a| a.port());
                println!("{}", service::serve_token_path(port).display());
                Ok(())
            }
        };
    }
    let db = match open_db(&db_path) {
        Ok(db) => db,
        Err(e) => {
            // `jkb mq`'s `--json` rule covers a database that will not open too: a scripted producer
            // branches on `schema_newer` whichever side of the open it meets it on.
            if let Command::Mq { cmd } = &cli.command {
                if cli.json {
                    let code = mq_cli::open_failure_code(&e);
                    mq_cli::print_failure(cmd, &mq_cli::refused(code, format!("{e:#}")));
                }
            }
            return Err(e);
        }
    };
    let json = cli.json;
    let global = cli.global;

    match cli.command {
        // Dispatched above, before the database is opened — this arm is the correct answer if
        // that ever stops happening, not a silent fallthrough to the database path. Which of the
        // two runs is pinned by `notify_needs_no_database` in tests/cli.rs, so the fast path is
        // load-bearing rather than an optimisation someone can quietly drop.
        Command::Notify { cmd } => notify::run(&cmd, json),
        // Ahead of every other arm, and asked through the same predicate remote mode dispatches on:
        // a read ported later is then served by its op here too, rather than by an arm below that
        // still compiles.
        cmd if ops_cli::handles(&cmd) => local_ops(&db, &db_path, cmd, global, json),
        Command::Query { .. }
        | Command::Search { .. }
        | Command::Find { .. }
        | Command::Recent { .. }
        | Command::Ls { .. }
        | Command::Tree { .. }
        | Command::Grep { .. }
        | Command::Cat { .. }
        | Command::Ingest { .. } => {
            anyhow::bail!("internal: a read-set command missed ops_cli's dispatch")
        }
        Command::Ns { cmd } => cmd_ns(&db, cmd, json),
        Command::Tag { cmd } => cmd_tag(&db, cmd, json),
        Command::Mount { cmd } => cmd_mount(&db, cmd, json),
        Command::Onboard(args) => onboard::run(
            &jkb_api::LocalBackend::new(db.clone()).with_actor("cli"),
            Some(&onboard::Host { db: &db }),
            args,
            json,
        ),
        Command::Sync {
            ns,
            watch,
            conflict,
        } => cmd_sync(
            &db,
            ns.as_deref(),
            watch,
            conflict.map(ConflictPolicy::from),
        ),
        Command::Staging { .. }
        | Command::Session { .. }
        | Command::Repo { .. }
        | Command::Check { .. }
        | Command::Ci { .. }
        | Command::Stat { .. }
        | Command::Item { .. }
        | Command::Related { .. }
        | Command::Blob { .. }
        | Command::History { .. }
        | Command::Inv { .. }
        | Command::Design { .. }
        | Command::Timeline { .. }
        | Command::Trace { .. }
        | Command::Queue { .. } => {
            anyhow::bail!("internal: a command served as an op missed ops_cli's dispatch")
        }
        Command::Commands { cmd } => match cmd {
            CommandsCmd::Install => commands::install(),
            CommandsCmd::Uninstall => commands::uninstall(),
            CommandsCmd::List => commands::list(),
        },
        Command::Task { cmd } => cmd_task(&db, &db_path, cmd, json),
        Command::View { cmd } => cmd_view(&db, cmd, json),
        Command::Undo { txn } => cmd_undo(&db, txn),
        Command::Index {
            sweep,
            all,
            rebuild,
        } => cmd_index(&db, sweep, all, rebuild),
        Command::Doctor { backup, fix } => {
            let backend = jkb_api::LocalBackend::new(db.clone()).with_actor("cli");
            doctor::run(
                &session_cli::Kb::new(&backend),
                Some(&doctor::Host {
                    db: &db,
                    path: &db_path,
                }),
                backup.as_deref(),
                fix,
                json,
            )
        }
        Command::Mcp => jkb_mcp::run_stdio(jkb_mcp::Tools {
            backend: std::sync::Arc::new(
                jkb_api::LocalBackend::new(db)
                    .with_actor("mcp")
                    .with_embedder(embedder()?),
            ),
        }),
        Command::Mq { cmd } => {
            mq_cli::run(&jkb_api::LocalBackend::new(db).with_actor("cli"), cmd, json)
        }
        Command::Exec { cmd } => {
            exec_cli::run(&jkb_api::LocalBackend::new(db).with_actor("cli"), cmd, json)
        }
        Command::Role { cmd } => {
            rbac_cli::role(&jkb_api::LocalBackend::new(db).with_actor("cli"), cmd, json)
        }
        Command::Board { cmd } => {
            message_board_cli::run(&jkb_api::LocalBackend::new(db).with_actor("cli"), cmd, json)
        }
        Command::Workflow { cmd } => {
            rbac_cli::workflow(&jkb_api::LocalBackend::new(db).with_actor("cli"), cmd, json)
        }
        Command::Attest { .. } => unreachable!("dispatched before the database is opened"),
        Command::Serve { .. }
        | Command::Service { .. }
        | Command::Code { .. }
        | Command::Scrub { .. } => {
            unreachable!("dispatched before the database is opened")
        }
        Command::Guide => {
            cmd_guide();
            Ok(())
        }
    }
}

// ---- shared helpers -------------------------------------------------------

fn default_db_path() -> PathBuf {
    if let Ok(p) = std::env::var("JKB_DB") {
        return PathBuf::from(p);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_owned());
    PathBuf::from(home).join(".jkb").join("jkb.db")
}

fn open_db(path: &Path) -> Result<Db> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating db directory {}", parent.display()))?;
        }
    }
    Db::open_with(path, &[jkb_index::register], jkb_core::EXTENSIONS)
        .with_context(|| format!("opening {}", path.display()))
}

fn embedder() -> Result<Arc<dyn Embedder + Send + Sync>> {
    let e = OllamaEmbedder::new(OllamaConfig::default())?;
    Ok(Arc::new(e))
}

/// The agent read set on this host (`ops_cli`): through a `LocalBackend` over `db`, the same op
/// `jkb serve` answers the dev container with, so the two cannot list different things.
fn local_ops(db: &Db, db_path: &Path, command: Command, global: bool, json: bool) -> Result<()> {
    let mut backend = jkb_api::LocalBackend::new(db.clone()).with_actor("cli");
    // Only a search or an ingest embeds; building the embedder is not a cost `ls` should pay.
    if matches!(command, Command::Search { .. } | Command::Ingest { .. }) {
        backend = backend.with_embedder(embedder()?);
    }
    ops_cli::Ops::new(&backend, global, json, false)
        .with_local(db, db_path)
        .run(command)
}

/// Confirm a global `tasks/.backlog` fallback when `--backlog` is used outside any repo
/// (design D26.4). Returns `true` only on interactive assent; when stdin is not a TTY
/// (non-interactive/headless) it returns `false` so the caller errors instead of silently
/// creating a global backlog task.
fn confirm_global_backlog() -> Result<bool> {
    use std::io::{IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return Ok(false);
    }
    print!("Not inside a mounted repo. Home this task at the global `tasks/.backlog`? [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes"))
}

// ---- commands -------------------------------------------------------------

// ---- `jkb related` + `jkb inv …` (investigations, design Dmem.5/Dmem.9) ----

/// Parse repeated `facet=value` arguments.
/// The cheat-sheet itself. A constant rather than a literal inside [`cmd_guide`], because it is
/// **data**: as a function body it counted against `clippy::too_many_lines`, so every line added
/// to the guide was priced against a limit that has nothing to say about a block of text.
///
/// Mirrored by the root `AGENTS.md`. Keep the two in step — an agent reads whichever it meets
/// first, and a command documented in only one of them is a command half the readers never learn.
const GUIDE: &str = r#"jkb — agent quickstart

CONVENTIONS
  --json      every read command emits machine-readable JSON; parse that, not the text.
  --global    ignore the cwd-based ambient namespace scope (search/list everything).
  exit codes  `grep` exits 1 when nothing matched (0 = found). Lookups of a missing uid
              error (nonzero). Everything else is 0 on success.
  namespaces  the KB is a virtual filesystem: `repos/<repo>/…`, `tasks/…`, `media/`,
              `references/`, `memory/`. Items are "files"; typed edges + tags cross-cut.

ORIENT (read-only)
  jkb tree [path]              map a subtree (folders + per-folder counts), one call.
  jkb ls [path] [-l -R -t -a]  list a namespace's children (long / recursive / by-time / all).
  jkb recent [path]           most-recently-updated items — what changed lately.
  jkb find [path] --kind K --tag f=v --status S   structured search (typed; → query DSL).
  jkb grep <pat> [path] [-i -l -c]   literal-substring content search; exit 1 on no match.
  jkb query "<DSL>"           full query DSL (kind: tag: status: phase: ns: is:ready due<= …).
  jkb search "<terms>" --route hybrid   ranked vector/FTS retrieval (needs the embedder).
      Pick by what you already know: `find`/`query` when you know the KIND/TAG/STATUS,
      `grep` for a LITERAL string in content, `search` for fuzzy/semantic ranking.

READ ONE ITEM
  jkb cat <uid>               the raw body to stdout (pipe it, no metadata).
  jkb stat <uid>              compact metadata (kind, namespace, tags, timestamps).
  jkb item show <uid>         metadata + a (bounded) body preview.

TASKS
  jkb task add "text !p1 @2026-07-15 +ns #facet=value"   quick-add.
  jkb task next [DSL]         the ready frontier (unblocked, by priority then due).
  jkb task set <uid> --status open|in_progress|needs_review|done|cancelled
  jkb task show <uid>         the full task body.

WORKING A TASK IN PARALLEL (each session is its own git worktree)
  jkb task work <uid>         open (or return to) this task's session: its own checkout and
                              branch `task/<session>`, claimed so nothing else starts it.
                              Work and COMMIT inside the printed worktree, nowhere else.
                              --onto <branch> names the STAGING branch it lands on; omit it
                              and jkb joins the batch in flight, or cuts one from trunk.
  jkb task land <uid>         rebase the session onto its target, run the repo's gate, and
                              only on green advance the target, mark the task done and ARCHIVE the session (moved to
                              .jkb/archive, deleted after 30 days — never deleted here). Serial:
                              one land at a time, so a red gate means YOUR branch broke it.
                              REFUSES a task with no recorded review, or whose review left a
                              must-fix finding open — anything at priority <= 1, so !p0 blocks
                              as well as !p1 — or whose NEWEST round found any must-fix (fixing
                              them is not a review of the fix: run another round). --no-review
                              (operator only) records a waiver. The gate runs in the dev
                              container for a checkout under ~/repos; --gate-on-host is recorded.
  jkb task abandon <uid>      drop the session and reopen the task (the branch is kept).
  jkb task reap               finish landings that could not move their own worktree, delete
                              archives past 30 days, and compact the message queue. A session may not unlink its own
                              .claude policy files, so it cannot archive itself — land records
                              it and this, run anywhere else, finishes it. The watcher service
                              installed by `jkb service install` runs it on a timer.
  jkb task sessions           what is in flight here, with uncommitted work and commits ahead.
  jkb task gate ["<cmd>"]     show or set the command that verifies a landing in this repo.
      If you are inside a session, land is the human's call — commit, and say you are done.

WORKFLOW AND ROLES (who does what next, and who may — design D52)
  jkb workflow next [<uid>]   the phase, the role that acts next, and the one thing to do.
                              Omit <uid> for the task this branch is for.
  jkb workflow show <uid>     the strategy, what you may fire, the permission matrix, history.
  jkb workflow fire <uid> <event> [--reason …]
                              submit_design, approve_design, submit_work, submit_systemic,
                              systemic_redesign (both need --reason), rework, cancel, reopen.
  jkb workflow observe <uid>  after a review round: take the step the round calls for —
                              landable, back to implement, or on to a systemic review.
  jkb role grant <role> --task <uid> --export
                              a token for a worker you spawn (coordinator: worker roles only).
  jkb role whoami             who this caller is. Spawn workers with an explicit agent type
                              (subagent_type / agentType): a generic one holds no role.

STAGING BRANCHES (where a batch lands before trunk — the swarm's integration branch)
  jkb staging ls [--all]      every staging branch and the tasks landing on it: each task's state
                              (implementing / review / landed / dropped), its commits, and how
                              many must-fix findings its review left open. `dropped` is a
                              cancelled task, never folded into `landed`. --all shows merged ones.
  jkb task review record --findings <ns>
                              record that a review ran against the current branch, so `land`
                              can require one. /jkb-review does this for you.
  jkb task review file --findings <ns> --clean
                              file a review round that found nothing (no result file to
                              write); then record it as above.
  jkb task tag set <uid> <f>=<v>
                              make <v> the facet's ONLY value (add appends). Use for the
                              single-answer facets: repo=. Writing branch= also records where
                              that branch was cut, but prefer `task start`, which can be told
                              the branch it lands ON.
  jkb task start <uid> [--branch B] [--onto S]
                              claim it and record the branch, the repo and where B lands.
                              Prefer it to tagging branch= by hand.
  jkb task decline <uid> --reason <why>
                              decline a task the operator sent this session (a message headed
                              `[jkb operator request send-<n>]`); the operator reads why.
  jkb task why <uid>          how this task reached its state: every transition, who applied it,
                              and the evidence each one fired on. Run this FIRST when a task
                              is stuck.
  jkb task pr <uid> [number]  record (or discover, from the branch) the pull request that will
                              prove this task's work landed. `close-merged` closes a task on a
                              landing jkb recorded, else on that PR having MERGED — and neither
                              counts once the task has been put back to work since. Anything it
                              cannot prove is reported with the reason. No verb takes a sha.

RECOVERY (the archive nothing else exposes)
  jkb history <path>          each version of a file that sync settled, newest first. Not
                              the bytes it archived before overwriting the file: those are
                              stored with no link to it, so find them with `blob ls --contains`.
  jkb blob ls --contains "…"  find the version still carrying a line you remember.
  jkb blob cat <hash>         write those bytes to stdout (pipe to a file or `diff`).
      File sync stores the bytes of every version it settles and blobs are never deleted,
      so a bad write that already landed on disk is recoverable.

REPO ONBOARDING
  jkb onboard <dir> [--apply]
                              what a repo still needs to be developed with jkb, and (on the host,
                              with --apply) the missing setup; then `jkb onboard prompt <dir>`
                              starts the drafting session. `status`, `inventory`, `new` too.
                              It writes nothing into the repo; task lists are migrated, not synced.

GRAPH
  jkb related <uid> [--edge T] [--depth N] [--direction out|in|both]
      Walk the typed edges out from an item — the context its own body doesn't carry
      (what it depends on, what killed it, what it answers).

INVESTIGATIONS (open-ended work with durable state — `memory/…`)
  An investigation is a typed namespace holding a graph of units. Orient by reading three
  buckets, in this order:
    1. jkb inv digest <ns>          the state digest: all three buckets + the "done" test.
    2. jkb inv tombstones <ns>      dead ends + WHAT KILLED EACH. Read before working.
    3. jkb inv frontier <ns>        live, unblocked units, ranked — pick work here.
  Then, before starting on a unit:
       jkb inv retread <uid>        has anything near this already been ruled out?
       jkb related <uid>            how does it connect to the goal?
  Recording what you learn (each write is audited + undoable):
       jkb inv verbs <ns>           the strategy's verbs — the normal way to add units.
       jkb inv do <ns> <verb> "text" [--on <uid>] [--weight N] [--tag f=v]
       jkb inv evidence <uid>       the signed supports/contradicts balance for a unit.
       jkb inv link <src> <edge> <dst>          an edge no verb covers.
       jkb inv resolve <uid> <resolution>       unresolved|success|dead_end|superseded|abandoned
  Starting one:
       jkb inv ls                   your investigations and their strategy types.
       jkb inv new <type> <name> --goal "…" [--accept prove|disprove|either]
  A dead end is NEVER deleted: resolve it `dead_end` and link what killed it (`refutes`,
  `rules_out`). That graveyard is the memory — it is what stops the next agent re-treading.

WRITE (all audited + undoable)
  jkb item edit <uid> [--append] <text>   replace/append an item's content.
  jkb item rm <uid> [--force]             delete an item + its cascade; `jkb undo` restores
                                          it. Refuses tombstones and synced-file items.
  jkb task tag add <uid> facet=value      apply a tag (additive; `tag set` replaces).
  jkb task depend <uid> <dep-uid>         add a dependency edge (`undepend` removes it).
  jkb undo                                revert the last change.

Tips: prefer `find`/`query` (structured) over `grep` when you know the kind/tag; add
`--json` and parse; scope with a path or rely on the ambient cwd namespace.
"#;

/// `jkb guide` — a one-page cheat-sheet of the agent-facing command surface.
fn cmd_guide() {
    print!("{GUIDE}");
}

/// The item's primary (home) namespace path, if placed.
fn cmd_ns(db: &Db, cmd: NsCmd, json: bool) -> Result<()> {
    match cmd {
        NsCmd::Ls { .. } | NsCmd::Mv { .. } | NsCmd::Step { .. } => {
            anyhow::bail!("internal: an ns verb served as an op missed ops_cli's dispatch")
        }
        NsCmd::Mk { paths } => {
            let to_make = paths.clone();
            db.write_txn("cli", move |conn, meta| {
                for p in &to_make {
                    ns::ensure(conn, meta, p)?;
                }
                Ok(())
            })?;
            for p in &paths {
                report(json, p, "namespace ready");
            }
        }
        NsCmd::Rm { path } => {
            let p = path.clone();
            db.write_txn("cli", move |conn, meta| ns::remove(conn, meta, &p))?;
            report(json, &path, "removed namespace");
        }
        NsCmd::Type {
            path,
            type_name,
            list,
            clear,
        } => cmd_ns_type(db, path, type_name, list, clear, json)?,
    }
    Ok(())
}

/// `jkb ns type` — show, set, or list namespace types (design D33).
fn cmd_ns_type(
    db: &Db,
    path: Option<String>,
    type_name: Option<String>,
    list: bool,
    clear: bool,
    json: bool,
) -> Result<()> {
    if list {
        return list_namespace_types(json);
    }
    let path = path.context("`jkb ns type` needs a <path> (or `--list`)")?;

    if clear {
        let p = path.clone();
        let had = db.write_txn("cli", move |conn, meta| {
            let Some(id) = ns::get(conn, &p)? else {
                return Ok(None);
            };
            let had = ns::get_type_by_id(conn, id)?;
            if had.is_some() {
                ns::clear_type(conn, meta, id)?;
            }
            Ok(had)
        })?;
        match had {
            Some(name) => report(json, &path, &format!("cleared type `{name}`")),
            None => report(json, &path, "already untyped"),
        }
        return Ok(());
    }

    let Some(type_name) = type_name else {
        // Show: report the namespace's OWN type and, separately, the one it inherits, so
        // "why is this enforced here?" is answerable without walking the tree by hand.
        let (exists, own, effective) = {
            let (p1, p2, p3) = (path.clone(), path.clone(), path.clone());
            db.read(move |conn| {
                Ok((
                    ns::get(conn, &p1)?.is_some(),
                    ns::get_type(conn, &p2)?,
                    ns::effective_type(conn, &p3)?,
                ))
            })?
        };
        // A namespace that does not exist must not read as "untyped" — that is the answer a
        // typo gets, and it looks exactly like a valid one.
        anyhow::ensure!(
            exists,
            "namespace `{path}` does not exist (create it with `jkb ns mk {path}`)"
        );
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ns": path,
                    "type": own,
                    "effective_type": effective.as_ref().map(|(_, t)| t),
                    "inherited_from": effective.as_ref().map(|(src, _)| src),
                }))?
            );
        } else if let Some((source, name)) = effective {
            let ty = nstype::resolve(db.registry(), &name)?;
            if source == path {
                println!("{path}: {name} — {}", ty.about());
            } else {
                println!("{path}: {name} (inherited from {source}) — {}", ty.about());
            }
        } else {
            println!("{path}: untyped");
        }
        return Ok(());
    };

    // Reject an unknown type before opening a transaction, so the error names what IS
    // available rather than leaving a namespace typed with something unresolvable.
    let ty = nstype::resolve(db.registry(), &type_name)?;
    let (p, t) = (path.clone(), type_name.clone());
    db.write_txn("cli", move |conn, meta| {
        let id = ns::ensure(conn, meta, &p)?;
        ns::set_type(conn, meta, id, &t)
    })?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ns": path, "type": ty.name(),
            }))?
        );
    } else {
        println!("{path}: {} — {}", ty.name(), ty.about());
    }
    Ok(())
}

/// `jkb ns type --list` — every registered type, grouped by role.
fn list_namespace_types(json: bool) -> Result<()> {
    let registry = jkb_core::in_tree_registry()?;
    let rows = nstype::AVAILABLE
        .iter()
        .map(|name| nstype::resolve(&registry, name))
        .collect::<Result<Vec<_>, _>>()?;
    if json {
        let arr: Vec<_> = rows
            .iter()
            .map(|ty| {
                serde_json::json!({
                    "type": ty.name(),
                    "role": match ty.role() {
                        nstype::TypeRole::Investigation => "investigation",
                        nstype::TypeRole::Contract => "contract",
                    },
                    "about": ty.about(),
                    "accepts": ty.accepted_kinds(),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&arr)?);
        return Ok(());
    }
    for (role, label) in [
        (nstype::TypeRole::Investigation, "investigation strategies"),
        (nstype::TypeRole::Contract, "contracts"),
    ] {
        println!("{label}:");
        for ty in rows.iter().filter(|t| t.role() == role) {
            println!("  {:<18} {}", ty.name(), ty.about());
        }
    }
    Ok(())
}

fn cmd_tag(db: &Db, cmd: TagCmd, json: bool) -> Result<()> {
    match cmd {
        TagCmd::Ls => {
            let facets = db.read(|c| tag::facets(c))?;
            if json {
                let arr: Vec<_> = facets
                    .iter()
                    .map(|(f, k)| serde_json::json!({"facet": f, "value_kind": k}))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&arr)?);
            } else if facets.is_empty() {
                println!("(no facets)");
            } else {
                for (f, k) in facets {
                    println!("{f} ({k})");
                }
            }
        }
        TagCmd::Rename { old, new } => {
            let (old2, new2) = (old.clone(), new.clone());
            let n = db.write_txn("cli", move |conn, meta| {
                tag::rename_facet(conn, meta, &old2, &new2)
            })?;
            println!("renamed facet {old} -> {new} ({n} application(s))");
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_mount(db: &Db, cmd: MountCmd, json: bool) -> Result<()> {
    match cmd {
        MountCmd::Create {
            ns,
            dir,
            mode,
            serializer,
            include,
            no_include,
            exclude,
            no_exclude,
            policy,
        } => cmd_mount_create(
            db,
            &ns,
            &dir,
            MountEdit {
                mode: mode.map(Into::into),
                serializer,
                include: FieldEdit::from_flags(include, no_include),
                exclude: FieldEdit::from_flags(exclude, no_exclude),
                policy: policy.map(Into::into),
            },
        ),
        MountCmd::Ls => cmd_mount_ls(db, json),
    }
}

/// `mount ls` — list every mount as `namespace → serializer → backing directory`.
fn cmd_mount_ls(db: &Db, json: bool) -> Result<()> {
    let mounts = db.read(|c| mount::all(c))?;
    if json {
        let v: Vec<_> = mounts
            .iter()
            .map(|(path, m)| {
                serde_json::json!({
                    "namespace": path,
                    "serializer": m.serializer,
                    "backing": m.backing_uri,
                    "sync_mode": m.sync_mode,
                    "conflict_policy": m.conflict_policy,
                    "include_glob": m.include_glob,
                    "exclude_glob": m.exclude_glob,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else if mounts.is_empty() {
        println!("(no mounts)");
    } else {
        // The globs and the policy decide which files a sync will touch and what it does when
        // both sides changed. Listing only the serializer and directory made a mount whose
        // include glob had been dropped look identical to one that still had it.
        for (path, m) in &mounts {
            let retired = if mount::retired(&m.serializer).is_some() {
                ": retired"
            } else {
                ""
            };
            println!("{path}  [{}{retired}]  {}", m.serializer, m.backing_uri);
            println!(
                "    mode={}  policy={}  include={}  exclude={}",
                m.sync_mode,
                m.conflict_policy,
                m.include_glob.as_deref().unwrap_or("(none)"),
                m.exclude_glob.as_deref().unwrap_or("(none)"),
            );
        }
    }
    Ok(())
}

/// What a `mount create` invocation asked to change. Every field distinguishes "not
/// mentioned" from "set to this", because `mount create` doubles as the update command and a
/// re-run that silently reset the fields you did not name is how a mount's include glob was
/// once dropped — after which the `tasks` serializer discovered every file in the tree and
/// overwrote 62 of them.
struct MountEdit {
    mode: Option<SyncMode>,
    serializer: Option<String>,
    include: FieldEdit,
    exclude: FieldEdit,
    policy: Option<ConflictPolicy>,
}

/// An optional field's requested change: leave it, set it, or clear it. A bare `Option`
/// cannot express all three, and collapsing "leave" onto "clear" is the whole bug.
enum FieldEdit {
    Keep,
    Set(String),
    Clear,
}

impl FieldEdit {
    fn from_flags(value: Option<String>, clear: bool) -> Self {
        match (value, clear) {
            (Some(v), _) => Self::Set(v),
            (None, true) => Self::Clear,
            (None, false) => Self::Keep,
        }
    }

    /// Resolve against what the mount already stores.
    fn apply(&self, current: Option<String>) -> Option<String> {
        match self {
            Self::Keep => current,
            Self::Set(v) => Some(v.clone()),
            Self::Clear => None,
        }
    }
}

fn cmd_mount_create(db: &Db, ns_path: &str, dir: &Path, edit: MountEdit) -> Result<()> {
    let abs = std::fs::canonicalize(dir)
        .with_context(|| format!("resolving mount directory {}", dir.display()))?;
    // The backing path is stored verbatim in the `file://` uri and later resolved for sync,
    // so a lossy conversion (U+FFFD for non-UTF-8 bytes) would silently point the mount at a
    // different/nonexistent directory. Reject such paths outright rather than corrupting the
    // mount.
    let abs_str = abs.to_str().ok_or_else(|| {
        anyhow::anyhow!("mount directory path is not valid UTF-8: {}", abs.display())
    })?;
    let backing = format!("file://{abs_str}");
    let ns_path = ns_path.to_owned();
    let ns_display = ns_path.clone();

    // Read what the mount already is, so an update only changes what was actually named.
    let existing = {
        let ns_path = ns_path.clone();
        db.read(move |conn| match ns::get(conn, &ns_path)? {
            Some(id) => mount::get(conn, id),
            None => Ok(None),
        })?
    };

    let mode = edit.mode.unwrap_or_else(|| {
        existing
            .as_ref()
            .and_then(|m| SyncMode::from_db_str(&m.sync_mode))
            .unwrap_or(SyncMode::Bidirectional)
    });
    let serializer = edit
        .serializer
        .or_else(|| existing.as_ref().map(|m| m.serializer.clone()))
        .unwrap_or_else(|| "document".to_owned());
    // Resolved before anything is written: a name this build cannot sync — unknown, or retired —
    // would otherwise make a mount whose every sync refuses.
    if let Err(e) = jkb_sync::resolve(&serializer) {
        anyhow::bail!("{e}");
    }
    let include = edit
        .include
        .apply(existing.as_ref().and_then(|m| m.include_glob.clone()));
    let exclude = edit
        .exclude
        .apply(existing.as_ref().and_then(|m| m.exclude_glob.clone()));
    let policy = edit.policy.unwrap_or_else(|| {
        existing
            .as_ref()
            .and_then(|m| ConflictPolicy::from_db_str(&m.conflict_policy))
            .unwrap_or(ConflictPolicy::Manual)
    });

    let updating = existing.is_some();
    let (ser, inc, exc) = (serializer.clone(), include.clone(), exclude.clone());
    db.write_txn("cli", move |conn, meta| {
        let ns_id = ns::ensure(conn, meta, &ns_path)?;
        mount::create(
            conn,
            meta,
            ns_id,
            &backing,
            mode,
            &ser,
            inc.as_deref(),
            exc.as_deref(),
            policy,
        )
    })?;
    let verb = if updating { "updated mount" } else { "mounted" };
    println!("{verb} {ns_display} -> {}", abs.display());
    // Print the resulting configuration, not just the path: an update that silently kept or
    // dropped a glob is exactly the failure this command now guards against, so the answer
    // has to be visible at the moment it is decided.
    println!(
        "  serializer={serializer}  mode={}  policy={}  include={}  exclude={}",
        mode.as_str(),
        policy.as_str(),
        include.as_deref().unwrap_or("(none)"),
        exclude.as_deref().unwrap_or("(none)"),
    );
    Ok(())
}

fn cmd_sync(
    db: &Db,
    ns_path: Option<&str>,
    watch: bool,
    conflict: Option<ConflictPolicy>,
) -> Result<()> {
    let debounce = std::time::Duration::from_millis(300);
    if watch {
        let stop = Arc::new(AtomicBool::new(false));
        let handler_stop = Arc::clone(&stop);
        stop::on_stop(move |_| handler_stop.store(true, Ordering::Relaxed))?;
        if let Some(ns) = ns_path {
            println!("watching {ns} (Ctrl-C to stop)…");
            jkb_sync::watch(db, ns, debounce, &stop)?;
        } else {
            println!("watching all mounts (Ctrl-C to stop)…");
            jkb_sync::watch_all(db, debounce, &stop)?;
        }
        println!("stopped watching");
        return Ok(());
    }

    let mut failed = 0usize;
    if let Some(ns) = ns_path {
        failed += report_sync(db, ns, conflict)?;
    } else {
        // `--conflict` is a per-run override for unwedging ONE stuck file. Applied across
        // every mount it silently resolves every conflict in the KB the same way, and
        // `kb_wins` overwrites disk bytes that were never blobbed — unrecoverable, unlike a
        // bad import. Requiring the namespace keeps the blast radius the size of the
        // intention.
        anyhow::ensure!(
            conflict.is_none(),
            "--conflict needs a namespace: it resolves conflicts destructively, and across \
             every mount `kb_wins` would overwrite disk edits that no blob holds. Name the \
             mount you are unwedging, e.g. `jkb sync <ns> --conflict disk-wins`."
        );
        let targets = jkb_sync::sync_targets(db)?;
        if targets.live.is_empty() && targets.retired.is_empty() {
            println!("no mounts configured");
        }
        // A retired mount reads and writes nothing, so it is named once rather than synced; it
        // still fails the run, as it is a mount nothing syncs until `jkb doctor --fix`.
        if !targets.retired.is_empty() {
            println!(
                "not synced: {} mount(s) use a retired serializer ({}); jkb doctor lists them and \
                 jkb doctor --fix unbinds them",
                targets.retired.len(),
                targets.retired.join(", ")
            );
            failed += targets.retired.len();
        }
        for ns in targets.live {
            // No `?`. The loop is total by construction: a mount that fails is reported and
            // counted, and every later mount still reconciles. Pass 12 moved the raise out of
            // `report_sync` and left the `?` here, so the abort it was fixing simply moved up
            // one level — the whole point is that no single mount can end the run.
            match report_sync(db, &ns, conflict) {
                Ok(n) => failed += n,
                Err(e) => {
                    // A whole mount, counted as one — the closing line says "file(s) or
                    // mount(s)" rather than pretending to know how many files were behind it.
                    println!("sync {ns}: FAILED: {e:#}");
                    failed += 1;
                }
            }
        }
    }
    // Every mount has been reconciled by now; only the exit code is left to decide.
    anyhow::ensure!(
        failed == 0,
        "{failed} file(s) or mount(s) need attention; see the lines above"
    );
    Ok(())
}

/// Reconcile one mount and print its summary.
fn report_sync(db: &Db, ns_path: &str, conflict: Option<ConflictPolicy>) -> Result<usize> {
    use jkb_sync::Outcome::{
        Conflict, Created, Exported, Failed, Imported, Merged, Normalized, Refused,
        ResolvedFromDisk, ResolvedFromKb, Skipped, UpToDate,
    };
    let report = jkb_sync::sync_with_policy(db, ns_path, conflict)?;
    println!(
        "sync {ns_path}: {} created, {} imported, {} exported, {} merged, {} normalized, \
         {} conflicts, {} resolved, {} up-to-date, {} skipped, {} refused, {} failed",
        report.count(Created),
        report.count(Imported),
        report.count(Exported),
        report.count(Merged),
        report.count(Normalized),
        report.count(Conflict),
        report.count(ResolvedFromDisk) + report.count(ResolvedFromKb),
        report.count(UpToDate),
        report.count(Skipped),
        report.count(Refused),
        report.count(Failed),
    );
    for path in report.conflicts() {
        println!("  conflict: {}", path.display());
    }
    // A policy resolution throws one side's edits away. Say which side won, per file, so a
    // destructive resolution is visible at the moment it happens rather than discovered later.
    for (path, how) in report.resolved() {
        println!("  RESOLVED {} — {how}", path.display());
    }
    // A refusal wrote nothing, so it must be visible or the file silently stops syncing.
    for (path, reason) in report.refused() {
        println!("  REFUSED {}: {reason}", path.display());
    }
    let failures = report.failed();
    for (path, err) in &failures {
        println!("  FAILED {}: {err}", path.display());
    }
    // "Unhealthy" is asked of the ONE authority that already answers it: the journal. Listing
    // outcomes by hand meant two definitions that disagreed — the exit code counted `Failed`
    // while `jkb doctor` reads `sync_state.status`, so a file left completely
    // unsynced by a `Conflict` or `Refused` exited 0 and was simultaneously reported as needing
    // attention. `/review-log` chains `jkb mount create … && jkb sync "$ns"`, so a zero there
    // let a run record a review over nothing.
    //
    // Counted from this mount's own files, so one mount's stuck file does not make another
    // mount's summary look bad.
    // Keyed with `jkb-sync`'s own spelling. Hand-rebuilding `file://{path}` here made the exit
    // code depend on a cross-crate string convention with no owner — and a third copy in this
    // file already canonicalizes, so the spellings had already diverged.
    let paths: std::collections::HashSet<String> = report
        .results
        .iter()
        .map(|r| jkb_sync::file_uri(&r.path))
        .collect();
    let flagged = db.read(move |conn| {
        Ok(jkb_core::sync_state::needs_attention(conn)?
            .into_iter()
            .filter(|s| paths.contains(&s.uri))
            .count())
    })?;
    // The UNION, not the replacement. The journal is the better authority — it is what
    // `jkb doctor` reads, so the two can no longer disagree — but flagging a failure is itself a
    // database write, and the failures that matter most (disk full, a lost write-lock race) are
    // exactly the ones that cannot perform it. Counting only journal rows meant those printed
    // FAILED and still exited 0. A per-file failure must never need a successful write to be
    // visible.
    let unhealthy = flagged.max(failures.len());
    // COUNTED, not raised. A failed file must not leave a zero exit — `/review-log` chains
    // `jkb mount create … && jkb sync "$ns"`, and a silent zero let a run record a review over
    // zero imported findings — but raising here aborted the all-mounts loop, so one bad file in
    // the first mount silently skipped every mount after it. That is exactly what `reconcile_all`
    // forbids one level down ("a per-file failure is a RESULT, not a run-ending error"),
    // reinstated at mount granularity. The caller reconciles everything, then decides.
    Ok(unhealthy)
}

fn cmd_task(db: &Db, db_path: &Path, cmd: TaskCmd, json: bool) -> Result<()> {
    match cmd {
        TaskCmd::Next { .. }
        | TaskCmd::Show { .. }
        | TaskCmd::Subtasks { .. }
        | TaskCmd::Why { .. }
        | TaskCmd::Unplanned { .. }
        | TaskCmd::SuggestStep { .. }
        | TaskCmd::Board { .. }
        | TaskCmd::Add { .. }
        | TaskCmd::Set { .. }
        | TaskCmd::Edit { .. }
        | TaskCmd::Tag { .. }
        | TaskCmd::Depend { .. }
        | TaskCmd::Undepend { .. }
        | TaskCmd::LandTarget { .. }
        | TaskCmd::Place { .. }
        | TaskCmd::Move { .. }
        | TaskCmd::Unplace { .. }
        | TaskCmd::Bind { .. }
        | TaskCmd::Claim { .. }
        | TaskCmd::Release { .. }
        | TaskCmd::Decline { .. }
        | TaskCmd::Start { .. }
        | TaskCmd::Work { .. }
        | TaskCmd::Abandon { .. }
        | TaskCmd::Sessions
        | TaskCmd::Land {
            break_lock: false, ..
        }
        | TaskCmd::Landed { .. }
        | TaskCmd::Review { .. }
        | TaskCmd::Reclaim { .. }
        | TaskCmd::Pr { .. }
        | TaskCmd::CloseMerged { .. }
        | TaskCmd::Reconcile { .. } => {
            anyhow::bail!("internal: a task verb served as an op missed ops_cli's dispatch")
        }
        TaskCmd::Mirror => cmd_task_mirror(db, json)?,
        cmd @ (TaskCmd::Gate { .. }
        | TaskCmd::Land {
            break_lock: true, ..
        }) => {
            cmd_task_session(db, db_path, cmd, json)?;
        }
        TaskCmd::Reap {
            retain_days,
            dry_run,
            break_lock,
            agent_branches,
            agent_worktrees,
            keep,
            min_age_hours,
            watch,
            interval_secs,
        } => cmd_task_reap(
            db_path,
            ReapFlags {
                retain_days,
                dry_run,
                break_lock,
                watch,
                interval_secs,
            },
            RepoAsks {
                agent_branches,
                agent_worktrees: agent_worktrees.then_some((keep, min_age_hours)),
            },
            json,
        )?,
    }
    Ok(())
}

/// Ensure every task homed outside `tasks/` has a `tasks/…` mirror (the task index).
/// Idempotent; `jkb sync` does this automatically, so this is a one-shot migration for
/// tasks created before the mirror existed.
fn cmd_task_mirror(db: &Db, json: bool) -> Result<()> {
    let added = db.write_txn("cli", |c, m| task::ensure_all_mirrors(c, m))?;
    if json {
        println!("{}", serde_json::json!({ "mirrors_added": added }));
    } else {
        println!("added {added} tasks/ mirror(s)");
    }
    Ok(())
}

/// `task landed <branch> --onto <target>` — the merge queue reporting a graft it performed.
///
/// **It does not verify the graft, and no longer claims to.** The predecessor refused unless the
/// work was demonstrably in the target, judged from the commit graph; that inference is gone, and
/// with it the check. What remains is a trusted report from a caller that ran the graft itself and
/// gated it — `scripts/merge-queue.sh`, whose own REVIEWER is a stricter gate than `task land`'s
/// (D38). Recorded as `observed_landed`, which is the event for a landing jkb did not perform
/// through `task land`.
///
/// # Errors
/// Errors if either name is not usable as a git ref, if this is not a git repository, or if no
/// task in it records `branch`.
pub(crate) fn cmd_task_landed(
    kb: &session_cli::Kb<'_>,
    branch: &str,
    onto: &str,
    check: bool,
    pinned: Option<&str>,
    tier: &LandedTier,
    json: bool,
) -> Result<()> {
    gitrepo::valid_ref(branch)?;
    let gate = tier.checked()?;
    gitrepo::valid_ref(onto)?;
    let ctx = repo::repo_ctx()?;
    // The branch's own tip, read **before** anything else could move it: what a person reading
    // the history needs to recognize which work this was.
    let head = match pinned {
        Some(sha) => {
            anyhow::ensure!(
                sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()),
                "--head takes a full commit id, not `{sha}`"
            );
            Some(sha.to_owned())
        }
        None => gitrepo::branch_ref(&ctx.root, branch, gitrepo::Prefer::Local)?
            .and_then(|r| gitrepo::rev_commit(&ctx.root, &r).transpose())
            .transpose()?,
    };

    // Every task recorded on this branch. The queue lands a whole group at once, so this is
    // many-to-one by nature — and it needs no per-branch record to find them, because a task's
    // own facets say which branch it is on.
    let by_branch = kb.by_branch(&ctx.key)?;
    let uids: Vec<String> = by_branch
        .get(branch)
        .into_iter()
        .flatten()
        .map(|t| t.uid.clone())
        .collect();
    anyhow::ensure!(
        !uids.is_empty(),
        "no task in {} records branch={branch}, so there is nothing to record a landing for",
        ctx.key
    );

    if check {
        return check_landing(
            kb,
            &ctx.key,
            &uids,
            branch,
            onto,
            head.as_deref(),
            gate,
            json,
        );
    }

    let mut recorded = Vec::new();
    let mut not_closed = Vec::new();
    let mut refused = Vec::new();
    let mut already = Vec::new();
    for uid in &uids {
        // `task.landed` states `landed_elsewhere` — the merge queue performed and gated the graft
        // itself (D38), which is why this is `observed_landed` and not `land`, whose guard asks
        // whether jkb may *perform* it. A guard's refusal still records the landing, as an entry
        // that moves nothing; an event the task's state does not define (an abandoned task, which
        // keeps `branch=`) records nothing. See `jkb_api::sessions::landed`.
        let outcome = kb.landed(
            uid,
            jkb_api::sessions::Landed {
                gate,
                post: tier.post.clone(),
                gate_secs: tier.gate_secs,
                repo: Some(ctx.key.clone()),
                ..jkb_api::sessions::Landed::new(branch, onto, head.clone())
            },
        )?;
        match outcome {
            session_cli::Verdict::Recorded => recorded.push(uid.clone()),
            session_cli::Verdict::Held(why) => not_closed.push((uid.clone(), why)),
            session_cli::Verdict::Already => already.push(uid.clone()),
            session_cli::Verdict::Refused(why) => {
                refused.push(uid.clone());
                not_closed.push((uid.clone(), why));
            }
        }
    }

    if json {
        println!(
            "{}",
            serde_json::json!({
                "repo": ctx.key, "branch": branch, "onto": onto, "head": head,
                "landed": recorded,
                "already": already,
                "held": not_closed.iter().map(|(uid, why)| serde_json::json!({
                    "uid": uid, "reason": why,
                })).collect::<Vec<_>>(),
            })
        );
    } else {
        if !recorded.is_empty() {
            println!("recorded: {branch} landed on {onto}");
        }
        for uid in &recorded {
            println!("  {uid}");
        }
        if !already.is_empty() {
            println!("already landed:");
        }
        for uid in &already {
            println!("  {uid}");
        }
        // Reported rather than swallowed: a task the queue could not close is one the queue's
        // caller will otherwise believe is done. The commonest reason is open subtasks, which is
        // D34.4's rule holding — a merged branch is evidence, not proof that the work finished.
        for (uid, why) in &not_closed {
            eprintln!("  {uid} not closed — {why}");
        }
    }
    // Every task refused outright — a caller the strategy does not let land, say — recorded
    // nothing at all, and is a failure to say so, not `recorded:` over nothing (review round 5). A
    // guard's refusal still recorded the landing, so a branch of held parents is not this.
    anyhow::ensure!(
        refused.len() < uids.len(),
        "nothing on {branch} was recorded as landed on {onto}: every one of its tasks was refused (the reasons are above)"
    );
    fail_on_unrecorded(kb, &not_closed, &refused, branch, onto)
}

/// Fail `jkb task landed` for every held task (`not_closed` but not `refused`, which has its own
/// failure above) still `open` after its answer: nothing at all was
/// recorded for it. The lifecycle defines no landing from `open`, so `transition::observed` wrote no
/// row — a task on this branch that was never started (an ad-hoc group's non-lead, twice on
/// 2027-01-01) or was abandoned, which the queue's caller would otherwise believe landed. Asked after
/// the others are recorded; a held parent (its refused row is in its history) is not this.
fn fail_on_unrecorded(
    kb: &session_cli::Kb<'_>,
    not_closed: &[(String, String)],
    refused: &[String],
    branch: &str,
    onto: &str,
) -> Result<()> {
    let mut unrecorded = Vec::new();
    for (uid, _) in not_closed.iter().filter(|(uid, _)| !refused.contains(uid)) {
        if kb.facts(uid)?.status == "open" {
            unrecorded.push(uid.as_str());
        }
    }
    for uid in &unrecorded {
        eprintln!(
            "{uid} not recorded: it carries branch={branch} but was never started (or was \
             abandoned), so this landing does not speak for it. If its work is on {branch}, start \
             it (`jkb task start {uid} --branch {branch} --onto {onto}`) and run this again; \
             otherwise remove its branch= tag"
        );
    }
    anyhow::ensure!(
        unrecorded.is_empty(),
        "{} task(s) on {branch} recorded nothing; see above",
        unrecorded.len()
    );
    Ok(())
}

/// `jkb task landed --check`: whether a reviewer approved `branch` at `head` — the rule `jkb serve`
/// asks of a landing a non-operator records ([`jkb_api::review_gate::landing_with`] over the
/// branch's [`jkb_api::review_gate::branch_state`]), asked here of every caller, the operator
/// included, since the merge queue grafts before it records. Who may *record* the landing is not
/// asked: under a strategy where only the operator lands, the queue still grafts and the operator
/// records it afterwards. A branch whose every task is finished or already landed exactly here is
/// the queue's re-run, and passes.
#[allow(clippy::too_many_arguments)]
fn check_landing(
    kb: &session_cli::Kb<'_>,
    repo: &str,
    uids: &[String],
    branch: &str,
    onto: &str,
    head: Option<&str>,
    gate: Option<jkb_types::Gate>,
    json: bool,
) -> Result<()> {
    let here = jkb_api::sessions::LiveLanding::Grafted {
        branch: branch.to_owned(),
        onto: onto.to_owned(),
    };
    let mut states = Vec::new();
    let mut pending = false;
    for uid in uids {
        let facts = kb.facts(uid)?;
        pending |= !facts.terminal && facts.landed.as_deref() != Some(&here);
        states.push(facts.review);
    }
    let review = jkb_api::review_gate::branch_state(&states, head);
    let refusal = if pending {
        let found = review::findings_via(kb, &review.namespaces)?;
        jkb_api::review_gate::landing_with(&found, &review, head).short()
    } else {
        None
    };
    if json {
        println!(
            "{}",
            serde_json::json!({
                "branch": branch, "onto": onto, "head": head,
                "may_land": refusal.is_none(), "reason": refusal,
            })
        );
    }
    if let Some(why) = refusal {
        anyhow::bail!("{branch} may not land on {onto}: {why}");
    }
    // A landing that runs less than the full gate onto a staging branch CI found red is paused: its
    // own exit status, so the merge queue tells it apart from an unapproved head. A full landing (the
    // fix) is never refused here, nor one that names no tier (the queue always names one).
    if pending && gate.is_some_and(|g| g != jkb_types::Gate::Full) {
        let state = match kb.call(jkb_api::Request::StagingCiState {
            repo: repo.to_owned(),
            branch: onto.to_owned(),
        })? {
            jkb_api::Response::StagingCi { state } => state,
            other => anyhow::bail!("unexpected answer to staging.ci.state: {other:?}"),
        };
        if let Some(red) = &state.red {
            eprintln!(
                "error: {branch} may not land on {onto} on the fast gate: {}",
                jkb_core::staging::red_reason(onto, red)
            );
            std::process::exit(gate_cli::STAGING_RED_EXIT);
        }
        if let Some(w) = state.main_warning() {
            eprintln!("warning: {w}");
        }
    }
    Ok(())
}

/// What `jkb task landed` records of the graft's gate.
pub(crate) struct LandedTier {
    /// `--gate`.
    pub(crate) gate: Option<String>,
    /// `--post`.
    pub(crate) post: Option<String>,
    /// `--gate-secs`.
    pub(crate) gate_secs: Option<u64>,
}

impl LandedTier {
    /// The gate named, with `--post` checked to be a full commit id.
    fn checked(&self) -> Result<Option<jkb_types::Gate>> {
        if let Some(post) = &self.post {
            anyhow::ensure!(
                matches!(post.len(), 40 | 64) && post.bytes().all(|b| b.is_ascii_hexdigit()),
                "--post takes a full commit id, not `{post}`"
            );
        }
        self.gate
            .as_deref()
            .map(|g| jkb_types::Gate::parse(g).with_context(|| format!("`{g}` is not a gate")))
            .transpose()
    }
}

/// The host-only session verbs: configure the gate that guards a landing (design D36.5), and break a
/// repo's land lease. The other session verbs are served as ops (`task_cli`), in both modes.
fn cmd_task_session(db: &Db, db_path: &Path, cmd: TaskCmd, json: bool) -> Result<()> {
    let backend = jkb_api::LocalBackend::new(db.clone()).with_actor("cli");
    let kb = session_cli::Kb::new(&backend);
    match cmd {
        TaskCmd::Land {
            break_lock: true, ..
        } => cmd_task_land(
            &kb,
            &archive::Stores::new(kb, Some(db_path)),
            Some(db),
            None,
            LandFlags {
                gate: None,
                no_gate: false,
                keep_worktree: false,
                no_review: false,
                gate_on_host: false,
                break_lock: true,
            },
            json,
        ),
        // Storing a gate is a host command (decision A), so it is done here, against the database,
        // and never through an op. Showing one is served as an op in both modes.
        TaskCmd::Gate { cmd, clear } => {
            let ctx = repo::repo_ctx()?;
            if clear {
                session::set_gate(db, &ctx.key, None)?;
            } else if let Some(cmd) = &cmd {
                session::set_gate(db, &ctx.key, Some(cmd))?;
            }
            session_cli::gate(&kb, json)
        }
        _ => unreachable!("cmd_task_mutate routes only session subcommands here"),
    }
}

/// `task land` — the merge queue for one session (design D36.4).
/// The flags of `task land`, grouped so the signature stays under the bool-argument lint.
#[allow(clippy::struct_excessive_bools)] // a command's flags, not state
pub(crate) struct LandFlags {
    pub(crate) gate: Option<String>,
    pub(crate) no_gate: bool,
    pub(crate) keep_worktree: bool,
    pub(crate) no_review: bool,
    pub(crate) gate_on_host: bool,
    pub(crate) break_lock: bool,
}

impl LandFlags {
    /// The switches this landing states to the daemon, which refuses each to anyone but the
    /// operator (`jkb_api::rbac::authorize`). `--break-lock` is not one: it lands nothing, and its
    /// op, `lease.break`, is the operator's already. `--keep-worktree` skips no check.
    pub(crate) fn bypass(&self) -> jkb_api::sessions::LandBypass {
        jkb_api::sessions::LandBypass {
            no_gate: self.no_gate,
            no_review: self.no_review,
            gate_on_host: self.gate_on_host,
            inline_gate: self.gate.is_some(),
            // Not a flag: `cmd_task_land` sets it once the gate is resolved.
            no_gate_found: false,
        }
    }
}

/// What `land` needs from the task and its session once every precondition has held.
struct Preflight {
    sess: session::Session,
    branch: String,
    onto: String,
    ahead: usize,
    /// Where the graft runs — decided once, here, so the checkout the preflight judged dirty is the
    /// one `land_checkouts` advances (`staging::land_target_in`).
    graft: session::GraftPlace,
}

/// Everything `land` checks before the review gate: it must be landable *at all*, and nothing
/// here has moved a branch, so a refusal leaves the repo exactly as it was.
///
/// These are the same conditions `staging::land_blocker` reports per row (design D38.8) —
/// this is the authority, and the row renders the verdict this side computes rather than
/// re-deriving it from a projection that cannot express half of them.
///
/// Runs with the land lock already held, which is what lets these be checked **once**: a target
/// checkout found clean here is still the one the graft a moment later goes into, so the second
/// dirty check that used to sit on the other side of the lock closed no window and was simply a
/// second wording of one rule.
fn land_preflight(
    kb: &session_cli::Kb<'_>,
    ctx: &repo::RepoCtx,
    uid: &str,
    facts: &jkb_api::sessions::TaskState,
) -> Result<Preflight> {
    let tags = &facts.tags;
    // The task's own pipeline state, mapped by the one function that does that — so the
    // terminal arm of `land_blocker` below is the arm that actually fires here, rather than a
    // second bail beside it saying the same thing in its own words.
    let state = staging::State::from_status(&facts.status);
    anyhow::ensure!(
        !repo::facet_values(tags, repo::FACET_BRANCH).is_empty(),
        "{uid} has no session — run `jkb task work {uid}` first"
    );
    // A missing worktree is NOT bailed on here. `land_blocker` below already judges it, and
    // judges it better — it distinguishes a swarm task being built elsewhere from an abandoned
    // checkout, and tells the first not to run `jkb task work` (which would cut a second branch
    // and detach it from its group). A bail here made that arm unreachable from the one command
    // it is the authority for, so the In Flight row and `land` explained the same task
    // differently.
    //
    // Session and branch together, through the one rule the In Flight row uses. Sharing the
    // existence *predicate* was not enough: the row preferred a recorded branch that resolves
    // while this took whichever came first, so the one shared blocker explained the same task two
    // opposite ways — and this side's advice, `jkb task work`, cuts a second branch and detaches
    // the task from its batch.
    //
    // That includes an adopted Claude Code checkout proven gone, whose registration still holds
    // the branch (`repo::resolve_work`): it lands as any session whose checkout went away does, the
    // disposal's already-gone arm dropping that registration or naming the host command.
    let repo::Work {
        session: sess,
        branch,
        ..
    } = repo::work_for(ctx, tags)?;
    let branch = branch.context("this task records no branch")?;
    // Where this task's work lands, from its own history — the last time anybody said so.
    let onto = facts
        .land_target
        .clone()
        .context("this session records no land target — re-run `jkb task work` with --onto")?;
    // The same question the session paths ask, and materialised for the same reason: the land
    // path checks the target out, so a target that exists only on `origin/` is usable — refusing
    // it meant `land` rejected a branch it would itself have created a moment later.
    //
    // This **writes** — it can create a local ref — which is worth saying out loud in something
    // called a preflight. It is confined to `cmd_task_land`, this function's only caller, which
    // materialises the same branch moments later anyway; the listing surfaces use
    // `staging::land_blocker`, which reads and never creates.
    anyhow::ensure!(
        gitrepo::adopt_remote(&ctx.root, &onto)?,
        "the land target {onto} no longer exists"
    );
    // Everything from here is `staging::land_blocker` — the ONE derivation of "may this
    // land", which the In Flight row renders verbatim. It was restated per surface twice, and
    // each time a row claimed "Landable" for a task this command then refused: the uncommitted
    // session, the empty branch, the dirty target checkout, the review gate. Assembling the
    // facts is this side's job; judging them is not.
    //
    // ONE question about the work branch, asked the same way the listing asks it: does it exist
    // here — counting a remote-tracking copy — and under what name? Asking `has_branch` here while
    // the row asked remote-inclusively made the one shared blocker print two opposite explanations
    // for the same task: the row said it is being built elsewhere, the command said its worktree
    // was abandoned and told the owner to open a new session, which detaches it from its group.
    // The resolved ref is also what the count is taken with — a bare remote-only name resolves to
    // nothing, and `ahead_count` refuses rather than answering zero.
    // BOTH operands resolved through the same map. The work branch was, and the land target was
    // still passed as a bare name — so a target living only as `origin/<onto>` aborted the command
    // with a raw git error before any of the graceful refusals below, while `staging ls` counted
    // the identical pair without trouble. `adopt_remote` above has just materialised it locally,
    // so the map is re-read rather than reused from before that.
    let refs = gitrepo::branch_refs(&ctx.root)?;
    let work_ref = refs.get(&branch);
    let onto_ref = refs.get(&onto);
    let ahead = match (work_ref, onto_ref) {
        (Some(work), Some(target)) => gitrepo::ahead_count(&ctx.root, target, work)?,
        _ => gitrepo::Ahead::Count(0),
    };
    // NOT collapsed here any more. `target_dirty_reason` takes the `Option` and says what an
    // unanswered `git worktree list` means for a landing — which is a refusal, because the
    // checkout the graft would land in cannot even be identified. Collapsed to an empty list it
    // reported the target CLEAN, and the bespoke argument written here for why that was safe was
    // the second such argument in the tree for one value; one helper stating it once is the fix.
    let worktrees = gitrepo::worktrees(&ctx.root)?;
    // The SAME silence reaches `land_blocker` twice: through `target_dirty` below, and — four
    // arms earlier — through `sess`, because `repo::work_for` -> `session::discover` collapses
    // this failed listing to "no sessions". The second route answered first, so the refusal
    // added beside `target_dirty` could not fire and the operator was told to run `jkb task
    // work`, which cuts a second branch and detaches the task from its batch.
    let listing_failed = worktrees
        .is_none()
        .then(|| staging::worktree_listing_refusal(&ctx.root));
    let mut dirty_cache = BTreeMap::new();
    // Where the graft runs decides which checkout the landing advances, so it is decided before the
    // dirty check and handed on to `land_checkouts` rather than asked a second time there.
    let graft = session::graft_place(&ctx.root, &std::env::current_dir()?, &onto)?;
    if let Some(why) = own_session_landing_refusal(ctx, uid, sess.as_ref(), &graft)? {
        anyhow::bail!("{why}");
    }
    let target_dirty = staging::target_dirty_reason(
        worktrees.as_deref(),
        &ctx.root,
        &onto,
        graft.is_own(),
        &mut dirty_cache,
    )?;
    // Three-valued: `land_blocker` requires it PROVEN clean, so a session checkout git cannot
    // read refuses here — before the graft — instead of at `archive::dispose`, which runs after
    // it and leaves the task frozen over work already in the target.
    let dirty = match &sess {
        Some(s) => gitrepo::is_dirty(&s.worktree, &ctx.root)?,
        None => Fact::No,
    };
    // The same question the machine's `land` guard asks, asked **before** the graft. Both read
    // `containment`, which is where the answer lives (D35), so the row, the command and the
    // machine cannot disagree about which parents are held.
    let open_subtasks = facts.open_subtasks;
    // Unplanned work: this task's own refuses (in `land_blocker`), the rest of the repo is warned
    // about here — printed whether or not the land then goes ahead, and before anything moves. A
    // finished task is not asked: `land_blocker`'s terminal arm refuses it first.
    let unplanned = if state.is_terminal() {
        None
    } else {
        staging::unplanned_facts(
            kb,
            &staging::unplanned_repo(&ctx.key),
            std::slice::from_ref(&facts.uid),
        )
        .remove(&facts.uid)
    };
    if let Some(warning) = unplanned.as_ref().and_then(staging::UnplannedFact::warning) {
        eprintln!("warning: {warning}");
    }
    if let Some(reason) = staging::land_blocker(&staging::LandFacts {
        state,
        open_subtasks,
        worktree: sess.as_ref().map(|s| s.worktree.as_path()),
        dirty,
        commits: ahead,
        branch_exists: work_ref.is_some(),
        target_dirty: target_dirty.as_deref(),
        listing_failed: listing_failed.as_deref(),
        unplanned: unplanned.as_ref(),
        // The review is enforced a moment later by `review::enforce`, which renders the same
        // verdict at length and is where `--no-review` records a waiver instead of refusing.
        verdict: None,
    }) {
        // A tree that is only MISSING files is not work in progress, and the two want opposite
        // advice: "commit them in the session first" over 152 deletions commits the wreckage of a
        // part-way removal. Said as an extra sentence rather than by changing `land_blocker`,
        // which is the one shared rule the In Flight row renders too — the verdict is identical,
        // only the remedy differs, and only when the difference is observable.
        // Only onto the refusal it explains. `land_blocker` returns ONE reason, and appending a
        // `git restore .` remedy to "it has no commits" or "its review left a must-fix open" is
        // advice about a different problem — the tree being deletions-only is a fact about the
        // dirt, and the dirt is only what was refused when the reason says so.
        // From `Deletions::caveat`, the ONE wording — not a second one written here. This arm used
        // to match `Only(n)` and fall through everything else to silence, so an unanswered probe
        // (`Deletions::Unknown`) read exactly like ordinary work and the operator was told to
        // commit what may be a part-way removal: the collapse `archive::verdict_pending` had just
        // been corrected for, still in place at the site of the incident that motivated it.
        // The session is carried THROUGH the probe rather than re-matched after it. Written as
        // `match (d.caveat(), &sess)` there was an arm for `sess` being `None`, which cannot
        // happen — the probe only runs inside `sess.as_ref().map(..)` — so it was a branch no
        // input reaches wearing the costume of a safeguard.
        let hint = match sess
            .as_ref()
            .filter(|_| dirty.is_yes() && reason.contains("uncommitted changes"))
            .map(|s| (s, gitrepo::deletions_only(&s.worktree, &ctx.root)))
        {
            // The sentence is `Deletions::refusal_suffix`'s, shared with `jkb task abandon`.
            Some((s, Ok(d))) => d.refusal_suffix(&s.worktree),
            _ => String::new(),
        };
        anyhow::bail!("{uid} cannot land. {reason}{hint}");
    }
    // Unreachable: `land_blocker` refuses `worktree: None` above. Written as an error rather
    // than an `expect` so the no-panic rule holds even if that arm is ever weakened.
    let sess = sess.context("this task has no session worktree")?;
    // A count, here: `land_blocker` refuses `Unrelated` above.
    let ahead = ahead
        .count()
        .context("this task's branch shares no history with its target")?;
    Ok(Preflight {
        sess,
        branch,
        onto,
        ahead,
        graft,
    })
}

///
/// Served as ops in both modes (tasks S6.4 stage 4): its git work runs here, its database work
/// through `kb`. `store` is this process's own database, when it has one — the only way a gate is
/// stored (decision A); a client of `jkb serve` runs the gate it is given or finds, and stores none.
pub(crate) fn cmd_task_land(
    kb: &session_cli::Kb<'_>,
    stores: &archive::Stores<'_>,
    store: Option<&Db>,
    uid: Option<&str>,
    flags: LandFlags,
    json: bool,
) -> Result<()> {
    let bypass = flags.bypass();
    let LandFlags {
        gate: gate_flag,
        no_gate,
        keep_worktree,
        no_review,
        gate_on_host,
        break_lock,
    } = flags;
    let gate_flag = gate_flag.as_deref();
    let ctx = repo::repo_ctx()?;
    if break_lock {
        return break_land_lease(kb, &ctx.key, json);
    }
    let uid = uid.context("a task to land")?;
    // Asked before anything moves: a task this client may not write would otherwise be grafted and
    // its session disposed of, and only then refused its record — landed, in progress, sessionless.
    let facts = kb.facts_for_write(uid)?;

    // The lock is taken **before** anything is checked, not just before the graft.
    //
    // It used to be taken afterwards, which left a window between deciding the target checkout was
    // clean and grafting into it — and the answer was a second, independently worded dirty check
    // on the other side of the lock. That does not close the window, it moves it: the second check
    // has exactly the same gap to the graft. What actually closes it is checking under the lock,
    // so there is now one rule (`staging::target_dirty_reason`, shared with the In Flight row)
    // evaluated once. A redundant guard that reads as protection is worse than none.
    //
    // Acquiring costs nothing here: it fails fast rather than waiting, and every other precondition
    // below is equally worth serialising against a concurrent land.
    //
    // `.jkb/` is excluded first, in `.git/info/exclude` exactly as `task work` does it — local to this
    // clone, never their committed `.gitignore` (D36.2) — because a land may create `.jkb/base` and
    // `.jkb/archive` in a repo where `task work` has never run. The lock itself is a database lease
    // now, and leaves nothing on disk.
    session::ensure_excluded(&ctx.root)?;
    let _lock = session_cli::LandLease::acquire(kb, &ctx.key, session_cli::LockFor::Land)?;

    let Preflight {
        sess,
        branch,
        onto,
        ahead,
        graft,
    } = land_preflight(kb, &ctx, uid, &facts)?;

    // The review gate (design D38.5), before the graft: a refusal must not have moved a
    // branch first. Concerns and nits do not block — only must-fix findings do. A waiver is
    // only *owed* here; it is written after the landing actually happens, so a land that then
    // fails on the graft or the gate build leaves no waiver for something that never occurred.
    // The switches go with the question: waiving the review gate, skipping or replacing the gate
    // and running it on the host are the operator's alone (D52.4), refused by the daemon's one
    // dispatch before anything moves — for whoever this client authenticates as, the container
    // credential a terminal in the container holds included.
    //
    // The gate is resolved here, before the question, because finding none is stated too: a
    // landing with no gate given, stored or detected goes ungated exactly as `--no-gate` does.
    let resolved_gate = session::resolve_gate(store, kb, &ctx.root, &ctx.key, gate_flag, no_gate)?;
    let bypass = jkb_api::sessions::LandBypass {
        no_gate_found: resolved_gate.1 == session::GateSource::None,
        ..bypass
    };
    let head = refuse_unless_may_land(kb, &ctx, &facts.uid, &branch, &onto, bypass)?;
    let waiver_owed = review::enforce(kb, uid, &facts.review, no_review, json)?;

    // GRAFT, GATE, THEN ADVANCE — the order `scripts/merge-queue.sh` settled on — in two
    // checkouts. The graft and the gate happen in `.jkb/graft`, jkb's own, always detached and
    // reset at the start of every landing; the gate sees exactly what `onto` becomes. Only a green
    // gate touches `target_dir`, the checkout holding `onto` (the operator's, else `.jkb/base`),
    // by a compare-and-swap against the tip the graft rebased onto; it is never detached, so no
    // landing, finished or interrupted, changes what branch anyone's checkout is on. This used to
    // fast-forward `onto` first and rewind it with `reset --hard` on red, so for the whole gate
    // `onto` named commits that had passed nothing, and an interrupted gate left it there.
    let (target_dir, graft_dir) = land_checkouts(&ctx, &onto, &graft)?;
    let gate_place = gate_place_for(kb, uid, &head, &graft_dir, no_gate, gate_on_host)?;
    let (outcome, pre) = gitrepo::graft(&graft_dir, &branch, &onto)?;
    let grafted = match outcome {
        gitrepo::Graft::Rebased { grafted } => grafted,
        gitrepo::Graft::Conflict => anyhow::bail!(
            "{branch} does not rebase cleanly onto {onto} — nothing changed. Rebase it where \
             the context is: cd {} && git rebase {onto}, fix the conflict, then land again",
            sess.worktree.display()
        ),
    };

    // Everything between the graft and the verdict, in one place, so that every way out of it
    // that is not green — a red gate, a gate that could not be spawned — is reported as leaving
    // `onto` where it was. None of them has moved anything but the graft tree, which the next
    // landing resets. (The gate lookup ran before the graft, above.)
    let gated = (|| -> Result<_> {
        let (gate, source) = resolved_gate;
        if !json {
            println!(
                "gate: {} ({})",
                gate.as_deref().unwrap_or("(none)"),
                source.label()
            );
        }
        let mut verdict = Verdict::Green;
        if let Some(cmd) = &gate {
            if let (session::GatePlace::Container { name, .. }, false) = (&gate_place, json) {
                println!("gate: running in the dev container `{name}`");
            }
            let (passed, output) = session::run_gate(&graft_dir, cmd, &gate_place, json)?;
            if !passed {
                verdict = Verdict::Red { output };
            }
        }
        Ok((gate, source, verdict))
    })();
    let (gate, source) = conclude_graft(
        &PendingGraft {
            target_dir: target_dir.as_deref(),
            root: &ctx.root,
            onto: &onto,
            branch: &branch,
            pre: &pre,
            grafted: &grafted,
            session: &sess.worktree,
        },
        gated,
    )?;

    settle_landing(
        kb,
        stores,
        &facts.uid,
        &ctx,
        &sess,
        Landed {
            uid,
            branch: &branch,
            onto: &onto,
            grafted: &grafted,
            ahead,
            gate: gate.as_deref(),
            gate_source: source.label(),
            keep_worktree,
            waiver: waiver_owed.then_some(head.as_str()),
            head: head.as_str(),
            bypass,
        },
        json,
    )
}

/// The refusal for a worker landing, from inside the sandbox, the very session it stands in — said
/// before the review gate and before anything moves.
///
/// A session is never the graft tree of its own landing (`OwnWorktree::refusal` has no exception
/// for it), so such a landing falls back to `.jkb/graft`, which `git worktree add` cannot make
/// while `.git/worktrees` is read-only. Left to that, it failed only at `land_checkouts`, after the
/// review gate, with a sentence about graft trees rather than the remedy. On the host `.jkb/graft`
/// can be made, and the landing goes ahead there as ever.
///
/// # Errors
/// Returns an error if `git` cannot be executed.
fn own_session_landing_refusal(
    ctx: &repo::RepoCtx,
    uid: &str,
    sess: Option<&session::Session>,
    graft: &session::GraftPlace,
) -> Result<Option<String>> {
    let (
        session::GraftPlace::Jkb {
            refused: Some(_), ..
        },
        Some(sess),
    ) = (graft, sess)
    else {
        return Ok(None);
    };
    let Some(own) = session::own_worktree(&ctx.root, &std::env::current_dir()?)? else {
        return Ok(None);
    };
    if !session::same_path(&own.path, &sess.worktree)
        || !session::worktree_registry_refused(&ctx.root)
    {
        return Ok(None);
    }
    Ok(Some(format!(
        "nothing was changed: `{}` is the session being landed, and a landing does not graft in the \
         session it lands — the gate would run in, and a failure would strand, the worktree you are \
         working in; `.jkb/graft` cannot be made in here (`.git/worktrees` is read-only in the \
         sandbox). Commit your work and leave the landing to the coordinator's merge queue, or to \
         the operator: `jkb task land {uid}` from the host, or from another clean worktree that is \
         detached or on Claude Code's own `{}*` branch.",
        own.path.display(),
        session::AGENT_BRANCH_PREFIX,
    )))
}

/// What a landing's gate said. No gate at all is `Green`: `--no-gate`, or none found, which the
/// gate line printed before it says.
enum Verdict {
    Green,
    /// Red, with the gate's output when it was captured (`--json`).
    Red {
        output: Option<String>,
    },
}

/// A graft [`gitrepo::graft`] left detached in `.jkb/graft`, awaiting its gate's verdict.
struct PendingGraft<'a> {
    /// The checkout holding `onto`, which a green verdict advances; `None` when there is none and
    /// the verdict moves the ref itself (`gitrepo::advance_ref`).
    target_dir: Option<&'a Path>,
    /// The repository's main root, where a ref-only advance runs.
    root: &'a Path,
    onto: &'a str,
    branch: &'a str,
    /// `onto`'s tip when the graft rebased onto it — what the advance compares against.
    pre: &'a str,
    grafted: &'a str,
    /// The session worktree, where a red gate is reproduced.
    session: &'a Path,
}

/// The gate's verdict on a detached graft, acted on: green puts `onto` on the graft — only if its
/// checkout is still on `onto` at `pre` — and anything else leaves everything where it was, with
/// nothing to undo: `onto` never moved and no checkout changed branch. The graft tree is left as
/// it is; the next landing resets it. Returns the gate and where it came from, for the landing's
/// record.
///
/// `gated` is the gate's run: `Err` when it could not be resolved or spawned.
fn conclude_graft(
    g: &PendingGraft<'_>,
    gated: Result<(Option<String>, session::GateSource, Verdict)>,
) -> Result<(Option<String>, session::GateSource)> {
    let PendingGraft {
        target_dir,
        root,
        onto,
        branch,
        pre,
        grafted,
        session,
    } = *g;
    match gated {
        Err(e) => Err(e.context(format!(
            "the landing stopped before its gate passed — {onto} never moved."
        ))),
        Ok((gate, _, Verdict::Red { output })) => {
            let tail = output
                .map(|o| format!("\n{}", tail_lines(&o, 20)))
                .unwrap_or_default();
            anyhow::bail!(
                "gate failed on the integrated result — {onto} never moved (still {}), {branch} \
                 untouched. Reproduce in the session (cd {} && {}) and land again.{tail}",
                &pre[..pre.len().min(8)],
                session.display(),
                gate.as_deref().unwrap_or_default()
            );
        }
        Ok((gate, source, Verdict::Green)) => {
            // Green: put `onto` on the gated commit — only if it is still where the graft found it.
            // In its checkout when it has one; else the ref itself, checked out nowhere.
            let advanced = match target_dir {
                Some(dir) => gitrepo::advance(dir, onto, pre, grafted)?,
                None => gitrepo::advance_ref(root, onto, pre, grafted)?,
            };
            if let gitrepo::Advance::Refused { why } = advanced {
                anyhow::bail!(
                    "{branch} rebased onto {onto} cleanly and PASSED the gate, but {onto} was not \
                     advanced onto the result: {why}\n\nNothing was landed and the branch is fine \
                     — rebasing it will not help. Land again; if it repeats, look at what else is \
                     writing to {onto} (`git worktree list`, a running watcher, a held index.lock \
                     in {})",
                    target_dir.unwrap_or(root).display()
                );
            }
            Ok((gate, source))
        }
    }
}

/// Whether this caller may land `uid` from `branch` onto `onto` at all — asked with the payload the
/// record will carry, and answered by the daemon's own `task.land` authorization, BEFORE the graft
/// moves `onto` and before the gate runs a caller-supplied command. Until this, the Land permission
/// was first asked by the record itself, after both: a caller the strategy does not let land got
/// its branch grafted, its gate run and its session archived, and was refused only the record —
/// landed in git, not in jkb.
///
/// Returns the branch's head — read here, so the head this asks about is the head that lands — as a
/// whole object id, the only head `task.ran_on_host` and `task.review_waive` accept; a branch with
/// none is refused before anything moves ([`archive::landing_head`]). Read as `refs/heads/<branch>`,
/// never the bare name, which git resolves to a same-named TAG first — so the head authorized and
/// recorded was not the head that lands — and a git that does not answer refuses the landing rather
/// than reading as "no head".
fn refuse_unless_may_land(
    kb: &session_cli::Kb<'_>,
    ctx: &repo::RepoCtx,
    uid: &str,
    branch: &str,
    onto: &str,
    bypass: jkb_api::sessions::LandBypass,
) -> Result<String> {
    let head = archive::landing_head(&ctx.root, branch)?;
    kb.land_check(
        uid,
        &jkb_api::sessions::Landed {
            bypass,
            repo: Some(ctx.key.clone()),
            ..jkb_api::sessions::Landed::new(branch, onto, Some(head.clone()))
        },
    )?;
    Ok(head)
}

/// `task land --break-lock`: drop this repo's land lease, whoever holds it.
fn break_land_lease(kb: &session_cli::Kb<'_>, repo_key: &str, json: bool) -> Result<()> {
    let broken = session_cli::LandLease::break_held(kb, repo_key)?;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "repo": repo_key,
                "broken_holder": broken.as_ref().map(|(raw, _)| raw),
            })
        );
    } else {
        match broken {
            Some((_, holder)) => println!("broke {repo_key}'s land lease held by {holder}"),
            None => println!("no land lease was held for {repo_key}"),
        }
    }
    Ok(())
}

/// What a successful graft produced, for the bookkeeping that follows it.
#[derive(Clone, Copy)]
struct Landed<'a> {
    uid: &'a str,
    branch: &'a str,
    onto: &'a str,
    grafted: &'a str,
    ahead: usize,
    gate: Option<&'a str>,
    gate_source: &'a str,
    keep_worktree: bool,
    /// The branch HEAD to record as `review-waived=`, when `--no-review` carried this land.
    waiver: Option<&'a str>,
    /// The branch's **own tip** at the moment of the graft, recorded as `landed_head`.
    ///
    /// `graft` rebases a detached HEAD, so the branch ref still points here afterwards — which is
    /// what lets a later reader tell this landing from one belonging to a namesake branch cut
    /// under the same name after the fact. Always a whole object id: a branch with no head is
    /// refused before the graft ([`archive::landing_head`]).
    head: &'a str,
    /// The switches the landing ran with, stated again in its record.
    bypass: jkb_api::sessions::LandBypass,
}

/// Where a landing's gate runs, settled BEFORE the graft so a refusal — no container to run the
/// candidate's code in — has moved nothing (D52.12). Asked of `.jkb/graft`, where the gate runs,
/// once it exists: the placement is decided on its canonical path. Running it on the host instead
/// is the operator's call, recorded on the task first: the op is operator-only, so a caller that
/// may not make it is refused here too.
fn gate_place_for(
    kb: &session_cli::Kb<'_>,
    uid: &str,
    head: &str,
    graft_dir: &Path,
    no_gate: bool,
    gate_on_host: bool,
) -> Result<session::GatePlace> {
    if no_gate {
        return Ok(session::GatePlace::Here);
    }
    let place = session::gate_place(graft_dir, gate_on_host)?;
    if gate_on_host {
        kb.ran_on_host(uid, head)?;
    }
    Ok(place)
}

/// Mark the task done, free the claim, and dispose of the session (design D36.4).
fn settle_landing(
    kb: &session_cli::Kb<'_>,
    stores: &archive::Stores<'_>,
    task_uid: &str,
    ctx: &repo::RepoCtx,
    sess: &session::Session,
    landed: Landed<'_>,
    json: bool,
) -> Result<()> {
    // The waiver first, in its own transaction, because it describes something that has
    // **already** happened: the commits are on the target before this function is called.
    // Written together with the status below, it was lost every time the dirty-session guard
    // bailed — the override had landed, and nothing anywhere recorded that the review gate was
    // skipped, which is precisely the state `--no-review` records a facet to avoid (D38.5). It
    // is also recorded for a task somebody finished during the gate: the waived landing is what
    // it describes, not the status.
    if let Some(sha) = landed.waiver {
        kb.review_waive(task_uid, sha)?;
    }

    // Is the session still there at all? `git status` in a directory that no longer exists
    // exits non-zero, and `gitrepo::git` maps that to `Ok(None)` — so `is_dirty` answers
    // "clean" for a vanished worktree and the disposal below then fails on it. A concurrent
    // `jkb task abandon` removes exactly this directory, so the case is real, and "gone" is
    // the one state where disposal has nothing left to do.
    // `is_no()`, for the reason every absence in the disposal path is asked that way: a stat
    // error is not a removal. Read as one, this skipped both the guard below and the disposal, so
    // a checkout that was still there ended up orphaned — on disk with no record naming it.
    // `Unknown` leaves `disposed_already` false, and the guard below then keeps the session and
    // says so, which is what it already does for a tree it cannot read.
    let disposed_already = presence::present_under(&sess.worktree, &ctx.root)
        .fact()
        .is_no();

    // The session was verified clean in `land_preflight`, but that was before a graft and a
    // gate build that can run for minutes — long enough for the agent sitting in the session
    // to write a file. Every disposal below is destructive (`reset --hard`, `worktree
    // remove`), so the check is taken **again**, here, against the state we are about to
    // discard. The landing itself already happened and is not undone by this; the session is
    // simply kept, with its work, for the person to deal with.
    // `is_no()`, not `!is_yes()`: a checkout git cannot read is not a clean one, and every
    // disposal below this line is destructive. The session is kept instead, which is exactly
    // what this guard does for a genuinely dirty tree.
    anyhow::ensure!(
        disposed_already || gitrepo::is_dirty(&sess.worktree, &ctx.root)?.is_no(),
        "{branch} landed on {onto} — the commits are there — but {} has uncommitted changes \
         written since the landing began, so the session is kept exactly as it is rather than \
         reset over them. Deal with them, then close the task with \
         `jkb task set {uid} --status done` and drop the session with \
         `jkb task abandon {uid} --force`.",
        sess.worktree.display(),
        branch = landed.branch,
        onto = landed.onto,
        uid = landed.uid,
    );

    let disposal = dispose_session(stores, ctx, sess, &landed, disposed_already)?;

    // Landed: the task is done, the claim is free, and the session branch is a duplicate of
    // commits now in `onto`.
    //
    // The status is re-read **inside** the transaction: `land_preflight` checked it before a
    // multi-minute gate, and nothing serializes a `jkb task set --status cancelled` against a
    // land (the land lease only excludes a second land, or an abandon). Writing `Done` over a cancellation made
    // this the one transition the guard exists to prevent. Same reasoning as `review::record`.
    // Whether the status was left as somebody else set it during the gate. Reported, not
    // returned as an error: the session's disposal has already RUN by this point (archived, or
    // deferred to the reaper), so bailing left the claim held on a worktree that may no longer
    // exist — freed only by `doctor --fix` — and said nothing about what had just been done to it.
    // THE PLAN IS APPLIED LAST, after every fallible git step above has succeeded. That is the
    // rule that makes a git failure survivable: a landing whose session could not be disposed of
    // leaves the task where it was, and the verb is simply re-runnable. The incident this
    // replaces set the status, cleared the claim, and *then* asked git to remove a worktree git
    // refused to remove — a task `done`, unclaimed, with a live session.
    //
    // The status is re-read **inside** the transaction: `land_preflight` checked it before a
    // multi-minute gate, and nothing serializes a `jkb task set --status cancelled` against a
    // land (the land lease only excludes a second land, or an abandon). The machine has no `land` from `cancelled`,
    // so a cancellation that arrived during the gate is not overwritten — and it says so rather
    // than being silently skipped.
    //
    // `done` is deliberately *not* symmetrical: it has a self-loop, because a verb must survive
    // its own second run (`Defect::Unrepeatable`). Nothing is lost by that here — the plan
    // re-asserts the status it already has and re-releases a freed claim — and re-landing is
    // refused far earlier anyway, by `staging::land_blocker`, before any graft happens.
    // Through `task.land`, which states the facts this command established — the graft, the green
    // gate, the disposal — and re-reads the status in its own transaction.
    let outcome = kb.land(
        task_uid,
        jkb_api::sessions::Landed {
            bypass: landed.bypass,
            repo: Some(ctx.key.clone()),
            ..jkb_api::sessions::Landed::new(
                landed.branch,
                landed.onto,
                Some(landed.head.to_owned()),
            )
        },
    )?;
    let kept_status = outcome.refusal.map(|why| (outcome.status, why));
    if let Some((status, why)) = &kept_status {
        eprintln!(
            "{}",
            kept_status_note(landed.uid, landed.onto, status, why, &disposal)
        );
    }

    // ASKED OF GIT, once, after everything that could have removed it — the same rule
    // `cmd_task_abandon` already applies, and folded into the same one value so no two lines can
    // disagree. `land` always plans the deletion (its branch is a duplicate of commits now in the
    // target), and this used to be derived from WHICH DISPOSAL ARM RAN: `Archived` asserted
    // `branch_deleted: true` even though `dispose` only `eprintln!`s when `git branch -D` fails,
    // and `Deferred` — every landing in the container, where a session cannot archive its own
    // checkout — reported a live branch with no mention of the reaper that will delete it. The
    // operator then reaches for `git branch -D` and git refuses, because the deferred worktree
    // still holds it.
    // `has_branch` answers a `Fact`, and only a PROVEN absence is a deletion. It used to collapse
    // any non-zero git exit to `false`, so an unreadable `packed-refs` printed "removed its
    // branch" — the one direction that costs something, because it stops the operator looking.
    // `Err` — git not executable at all — is the same unestablished answer, so it is spelled as
    // one rather than as a fourth arm that has to be kept in step with the other three.
    let branch_fate = branch_fate(
        // `land` always plans the deletion: its branch is a duplicate of commits now in the
        // target. `archive::Plan { delete_branch: true }`, a few lines above.
        true,
        gitrepo::has_branch(&ctx.root, landed.branch).unwrap_or(Fact::Unknown),
        match &disposal {
            Disposal::Deferred(d) => d.will_be_swept(),
            _ => false,
        },
    );
    report_landing(
        &landed,
        sess,
        &disposal,
        branch_fate,
        kept_status.as_ref(),
        json,
    );
    Ok(())
}

/// The note for a landing whose `land` transition was refused (the task was cancelled during the
/// gate), saying what became of the session on the arm that actually ran. It once said "its
/// session has been disposed of" on every arm, which the deferred arm — a session landing itself,
/// whose tree is still where it was — contradicts.
fn kept_status_note(uid: &str, onto: &str, status: &str, why: &str, disposal: &Disposal) -> String {
    let session = match disposal {
        Disposal::AlreadyGone { .. } => "its session was already gone",
        Disposal::Archived { .. } => "its session has been archived",
        Disposal::Deferred(_) => {
            "its session could not be archived from in here and is still where it was"
        }
        Disposal::Kept => "its session was kept, as asked",
    };
    format!("note: {uid} was left `{status}` — {why} Its commits are on {onto}, and {session}.")
}

/// Say what happened, never what was intended. Two claims here were once simply false:
/// `"{uid} is done"` after a status the transaction deliberately left as `cancelled`, and
/// "removed session and its branch" in the arm that had only run `git worktree prune` because
/// somebody else had already removed the directory.
fn report_landing(
    landed: &Landed<'_>,
    sess: &session::Session,
    disposal: &Disposal,
    branch_fate: BranchFate,
    kept_status: Option<&(String, String)>,
    json: bool,
) {
    let status = kept_status.map_or("done", |(s, _)| s.as_str());
    if json {
        println!(
            "{}",
            serde_json::json!({
                "uid": landed.uid, "landed": true, "branch": landed.branch, "onto": landed.onto,
                "commits": landed.ahead, "gate": landed.gate, "gate_source": landed.gate_source,
                "session_removed": disposal.session_gone(), "status": status,
                "branch_deleted": branch_fate == BranchFate::Deleted,
                "branch_owed_to_reaper": branch_fate == BranchFate::OwedToTheReaper,
                "session_archived": match &disposal {
                    Disposal::Archived { dest, .. } => Some(dest.display().to_string()),
                    _ => None,
                },
                // Git still registers the disposed checkout, so it still holds the branch: the
                // host-side remedy, the same sentence the human report prints on stderr.
                "registration_kept": disposal.registration_kept(),
                "session_deferred": match &disposal {
                    Disposal::Deferred(d) => Some(d.why.clone()),
                    _ => None,
                },
                // Whether anything WILL finish it, from the same verdict the sweep executes.
                // A consumer that saw only the reason could not tell a deferral in hand from one
                // nothing can act on.
                "session_deferred_sweepable": match &disposal {
                    Disposal::Deferred(d) => Some(d.will_be_swept()),
                    _ => None,
                },
            })
        );
    } else {
        println!(
            "landed: {} → {} ({} commit(s)); {} is {status}",
            landed.branch, landed.onto, landed.ahead, landed.uid
        );
        match &disposal {
            Disposal::AlreadyGone { unregistered: None } => {
                println!("  session was already gone; dropped its registration");
            }
            Disposal::AlreadyGone {
                unregistered: Some(_),
            } => {
                println!(
                    "  session was already gone; git still registers it — the note above says \
                     what to run on the host"
                );
            }
            Disposal::Archived { dest, .. } => {
                println!(
                    "  archived session {} to {} (deleted after {} days)",
                    sess.name,
                    dest.display(),
                    archive::RETAIN_DAYS
                );
            }
            // Said plainly rather than buried: the landing is complete, and what is left is a
            // directory somebody else will move. Reading this as a failure is what sent the last
            // operator to re-run a land that had nothing left to do.
            // DERIVED, never asserted. This used to promise unconditionally that `jkb task
            // reap` would finish the job — while for a tree that could not answer git for
            // itself, no sweep could act on the record at all, and the operator was sent to run
            // a command that would report the same hold for ever.
            Disposal::Deferred(d) => {
                println!(
                    "  session {} could not be archived from in here ({}), so {}. The landing is \
                     done.",
                    sess.name,
                    d.why,
                    d.outlook()
                );
            }
            Disposal::Kept => println!("  kept session {} and its branch", sess.name),
        }
        // The branch, said separately and from what git reports — the disposal arms above say
        // what happened to the DIRECTORY, which is a different question.
        match branch_fate {
            BranchFate::Deleted => println!("  removed its branch {}", landed.branch),
            BranchFate::OwedToTheReaper => println!(
                "  its branch {} is still checked out by the deferred session; `jkb task reap` \
                 deletes it once the tree is archived",
                landed.branch
            ),
            BranchFate::Kept => println!("  branch {} is still there", landed.branch),
            BranchFate::Absent => {}
        }
    }
}

/// What one `task reap` invocation was asked for.
#[derive(Clone, Copy)]
struct ReapFlags {
    retain_days: u64,
    dry_run: bool,
    break_lock: bool,
    watch: bool,
    interval_secs: u64,
}

/// What `task reap --agent-branches` did with the `worktree-agent-*` branches Claude Code left.
#[derive(Debug, Default, PartialEq, Eq)]
struct AgentSweep {
    /// Deleted — or, under `--dry-run`, what would be.
    deleted: Vec<String>,
    /// Judged spent and then not deleted, with why.
    kept: Vec<(String, String)>,
}

/// Delete the spent agent branches of the repo `cwd` is in (`session::spent_agent_branches`): each
/// by a compare-and-delete at the tip it was judged at, so a commit that arrived since is kept with
/// it. Under `dry_run`, only lists them.
///
/// The cleanup Claude Code does not do: it removes an unchanged agent's worktree when the agent
/// stops and leaves its branch. `update-ref` rather than `git branch -D`, which in the sandbox also
/// tries to edit the read-only `.git/config`.
fn sweep_agent_branches(cwd: &Path, dry_run: bool) -> Result<AgentSweep> {
    let root = gitrepo::main_root(cwd)?
        .context("--agent-branches sweeps the git repository you run it in, and this is not one")?;
    let trunk = gitrepo::trunk(&root)?.context(
        "could not determine this repo's trunk, so no agent branch can be established as merged",
    )?;
    let mut out = AgentSweep::default();
    for b in session::spent_agent_branches(&root, &trunk)? {
        if dry_run || gitrepo::delete_branch_at(&root, &b.name, &b.tip)? {
            out.deleted.push(b.name);
        } else {
            out.kept.push((
                b.name,
                "git refused the delete — it moved since it was judged merged, or its ref is \
                 locked; it is kept"
                    .to_owned(),
            ));
        }
    }
    Ok(out)
}

/// The halves of `task reap` that work on the repository it runs in, as asked.
struct RepoAsks {
    /// `--agent-branches`.
    agent_branches: bool,
    /// `--agent-worktrees`, with its `--keep` list and `--min-age-hours`.
    agent_worktrees: Option<(Vec<String>, u64)>,
}

/// What the repository halves of `task reap` did, carried into its one report.
#[derive(Default)]
struct RepoSweeps {
    branches: Option<AgentSweep>,
    worktrees: Option<agent_worktrees::Sweep>,
}

impl RepoSweeps {
    /// The human lines of both halves, worktrees first (the order they ran in).
    fn lines(&self, dry_run: bool) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(w) = &self.worktrees {
            out.extend(agent_worktrees::lines(w, dry_run));
        }
        if let Some(b) = &self.branches {
            out.extend(agent_sweep_lines(b, dry_run));
        }
        out
    }

    /// The error a removal git refused makes of the whole run, once everything is reported.
    fn failure(&self) -> Option<anyhow::Error> {
        let failed = self.worktrees.as_ref().map_or(0, |w| w.failed.len());
        (failed > 0).then(|| {
            anyhow::anyhow!(
                "{failed} agent worktree removal(s) did not complete; each is reported above with why"
            )
        })
    }
}

/// Remove the spent agent worktrees of the repo `cwd` is in ([`agent_worktrees::sweep`]).
fn sweep_agent_worktrees(
    cwd: &Path,
    db_path: &Path,
    dry_run: bool,
    keep: Vec<String>,
    min_age_hours: u64,
) -> Result<agent_worktrees::Sweep> {
    let root = gitrepo::main_root(cwd)?.context(
        "--agent-worktrees sweeps the git repository you run it in, and this is not one",
    )?;
    let in_flight = agent_worktrees::InFlight::read(db_path, open_db);
    agent_worktrees::sweep(
        &root,
        &agent_worktrees::Options {
            dry_run,
            keep,
            min_age: std::time::Duration::from_secs(min_age_hours.saturating_mul(3600)),
            here: cwd.to_path_buf(),
        },
        &in_flight,
    )
}

/// An [`AgentSweep`] as the report's `agent_branches` object.
fn agent_sweep_json(a: &AgentSweep) -> serde_json::Value {
    serde_json::json!({
        "deleted": a.deleted,
        "kept": a.kept.iter()
            .map(|(branch, why)| serde_json::json!({ "branch": branch, "reason": why }))
            .collect::<Vec<_>>(),
    })
}

/// The human lines for an [`AgentSweep`].
fn agent_sweep_lines(a: &AgentSweep, dry_run: bool) -> Vec<String> {
    let verb = if dry_run { "would delete" } else { "deleted" };
    let mut out: Vec<String> = a
        .deleted
        .iter()
        .map(|b| format!("{verb} agent branch {b} (merged into trunk, checked out nowhere)"))
        .chain(
            a.kept
                .iter()
                .map(|(b, why)| format!("kept agent branch {b}: {why}")),
        )
        .collect();
    if out.is_empty() {
        out.push("no spent agent branches".to_owned());
    }
    out
}

/// `task reap` — archive worktrees a landing could not move, then delete archives past the
/// retention window (design D49).
///
/// Takes the database **path** rather than a handle, and opens it per pass (`reap_once`), so a
/// database this binary cannot open fails a pass rather than the service. The records need no repo
/// context, so one service sweeps every repo on the machine. `--agent-branches` and
/// `--agent-worktrees` are the halves that do need a repo — the one this runs in
/// ([`sweep_agent_branches`], [`sweep_agent_worktrees`]) — and are never the service's.
fn cmd_task_reap(db_path: &Path, flags: ReapFlags, asks: RepoAsks, json: bool) -> Result<()> {
    // First, because they are the halves that need a repository: run outside one, they refuse
    // before the sweep below has done anything. Worktrees before branches: a worktree removed here
    // leaves its branch checked out nowhere, which is what the branch sweep asks.
    let cwd = std::env::current_dir()?;
    let mut sweeps = RepoSweeps::default();
    if let Some((keep, min_age_hours)) = asks.agent_worktrees {
        sweeps.worktrees = Some(sweep_agent_worktrees(
            &cwd,
            db_path,
            flags.dry_run,
            keep,
            min_age_hours,
        )?);
    }
    if asks.agent_branches {
        sweeps.branches = Some(sweep_agent_branches(&cwd, flags.dry_run)?);
    }
    let swept = reap_records(db_path, flags, json, &sweeps);
    // THE DELETIONS ALREADY MADE ARE REPORTED WHATEVER BECAME OF THE REST. They happened before the
    // record sweep, so an error there must not be the only thing printed: the branches and
    // worktrees are gone, and saying nothing about them leaves the operator looking for them.
    if let Err(e) = &swept {
        if sweeps.branches.is_some() || sweeps.worktrees.is_some() {
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "dry_run": flags.dry_run,
                        "agent_branches": sweeps.branches.as_ref().map(agent_sweep_json),
                        "agent_worktrees": sweeps.worktrees.as_ref().map(agent_worktrees::to_json),
                        "error": format!("{e:#}"),
                    })
                );
            } else {
                for line in sweeps.lines(flags.dry_run) {
                    println!("{line}");
                }
            }
        }
    }
    swept?;
    sweeps.failure().map_or(Ok(()), Err)
}

/// Everything `task reap` does after the agent-branch sweep: the records, the archives and the
/// queue's compaction — `repo` rides along into the one report.
fn reap_records(db_path: &Path, flags: ReapFlags, json: bool, repo: &RepoSweeps) -> Result<()> {
    let ReapFlags {
        retain_days,
        dry_run,
        break_lock,
        watch,
        interval_secs,
    } = flags;
    if break_lock {
        let db = open_db(db_path)?;
        let backend = jkb_api::LocalBackend::new(db).with_actor("reap");
        let stores = archive::Stores::new(session_cli::Kb::new(&backend), Some(db_path));
        // `--dry-run` promises to change nothing, and this ran before that was consulted — so
        // `--dry-run --break-lock` removed a live sweeper's lock while saying it would not.
        // On stderr under `--json`, whose stdout is the one report document.
        let say = |line: String| {
            if json {
                eprintln!("{line}");
            } else {
                println!("{line}");
            }
        };
        if dry_run {
            say(match archive::lock_holder(&stores)? {
                Some(holder) => format!("would break the sweep lease held by {holder}"),
                None => "no sweep lease is held".to_owned(),
            });
        } else {
            say(match archive::break_lock(&stores)? {
                Some(holder) => format!("broke the sweep lease held by {holder}"),
                None => "no sweep lease was held".to_owned(),
            });
        }
    }
    if !watch {
        let report = reap_once(db_path, retain_days, dry_run)?;
        let compaction = (!dry_run).then(|| compact_queue(db_path));
        report_reap(&report, dry_run, json, compaction.as_ref(), repo);
        return Ok(());
    }
    // The service form. SIGINT or SIGTERM stops it, the same shared-flag shape `sync --watch` uses.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&stop);
    let _ = stop::on_stop(move |_| flag.store(true, std::sync::atomic::Ordering::SeqCst));
    // Never zero: a sweep every 0 seconds is a busy loop that would keep a laptop awake.
    let interval = std::time::Duration::from_secs(interval_secs.max(60));
    // What the last sweep could only observe, so an unchanged observation is not re-printed. A
    // held cross-boundary record never changes, and a service that restates it every quarter hour
    // is a log nobody reads the rest of; saying it once, and again when it changes, is the whole
    // of the signal.
    let mut last_observed = String::new();
    let mut last_compaction_failure = String::new();
    let mut last_sweep_failure = String::new();
    let mut last_git_audit = String::new();
    let mut last_transcript_failure = String::new();
    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
        // Repository config that could make this host run code (D52.11, layer 3): said, and
        // notified, when the set of findings changes — posted when one appears, withdrawn when
        // the last is gone.
        if !dry_run {
            git_audit_pass(db_path, &mut last_git_audit, json);
        }
        // The queue's compaction rides the same timer (design r3.2 Q3). Work done is always
        // printed — two passes that each reaped one message are two events, not a repeat. Only a
        // FAILURE is silenced while unchanged, for the same reason as the sweep's silence below.
        if !dry_run {
            let c = compact_queue(db_path);
            match &c {
                Compaction::Failed(why) if *why == last_compaction_failure => {}
                Compaction::Failed(why) => {
                    last_compaction_failure.clone_from(why);
                    print_compaction(&c, json);
                }
                Compaction::Did(_) => {
                    last_compaction_failure.clear();
                    print_compaction(&c, json);
                }
                Compaction::Quiet => last_compaction_failure.clear(),
            }
        }
        // THE DEV CONTAINER'S TRANSCRIPTS, on the same tick and by the same argument as the queue's
        // compaction above: this is the one long-lived process on the host already sweeping on a
        // timer, and a container over the Bash sandbox's argv limit fails every tool call at spawn
        // with nothing in the message naming transcripts. `.container/run.sh` sweeps at container
        // START and that was the only trigger, while transcripts are created continuously — the
        // container that produced the failure reached 1,182 of them without ever being recreated.
        // Silent when there is no Docker, no such container or a stopped one, which is every host
        // not using the dev container. Never fatal: it is somebody else's container.
        if !dry_run {
            sweep_container_transcripts(db_path, json, &mut last_transcript_failure);
        }
        match reap_once(db_path, retain_days, dry_run) {
            // Silence when there is nothing to say: this runs every quarter hour for ever, and a
            // log that says "nothing to do" 96 times a day is a log nobody reads the rest of.
            Ok(r) if r.is_empty() && r.observed() == last_observed => last_sweep_failure.clear(),
            Ok(r) => {
                last_sweep_failure.clear();
                last_observed = r.observed();
                report_reap(&r, dry_run, json, None, &RepoSweeps::default());
            }
            // A sweep that failed must not stop the service — the next one may well succeed, and
            // this is the process that finishes every deferred landing on the machine. Said once
            // while it stays the same, as the compaction's failure is: a database a newer jkb
            // migrated fails every pass until that jkb's `setup.sh` replaces this one.
            Err(e) => {
                let why = format!("{e:#}");
                if why != last_sweep_failure {
                    eprintln!("reap: {why}");
                    last_sweep_failure = why;
                }
            }
        }
        // Slept in slices so Ctrl-C is answered promptly rather than up to `interval` later.
        let deadline = std::time::Instant::now() + interval;
        while std::time::Instant::now() < deadline
            && !stop.load(std::sync::atomic::Ordering::SeqCst)
        {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    Ok(())
}

/// One pass of the git-config scan over `~/repos` ([`git_audit`]). Never fails the service.
fn git_audit_pass(db_path: &Path, last: &mut String, json: bool) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let findings = git_audit::scan(&home.join(jkb_daemon::CLIENT_FILE_ROOT));
    let now = git_audit::summary(&findings);
    if now == *last {
        return;
    }
    for f in &findings {
        let line = format!("git-audit: {}: {}", f.dir.display(), f.why);
        if json {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    }
    let sent = open_db(db_path).and_then(|db| git_audit::notify(&db, &findings));
    match sent {
        Ok(()) => *last = now,
        Err(e) => eprintln!("git-audit: could not post its notification: {e:#}"),
    }
}

/// The session ids this machine currently believes are live.
///
/// **Read per tick, never cached.** A session that started since the last sweep is exactly the one
/// most at risk, since it is also the most recently written. A database this binary cannot open —
/// one a newer `jkb` migrated, routine across branches here — yields an EMPTY list, and that is the
/// direction worth being careful about: empty means the sweep falls back to its recency window and
/// its floor, which protect less precisely but do protect.
///
/// **Paged to exhaustion** — see the body. "One page is enough, `LIST_CAP` is 1000" was this
/// function's own reasoning until the listing's `seen_at ASC` order was read: past the cap one page
/// does not truncate the keep list, it inverts it.
fn live_sessions(db_path: &Path) -> Vec<String> {
    let Ok(db) = open_db(db_path) else {
        return Vec::new();
    };
    let now = jkb_core::mq::now_ms();
    // PAGED TO EXHAUSTION, and the ordering is why this is not a detail. The live listing is
    // `seen_at ASC` — least recently seen first, which is what a liveness sweep wants to probe — so
    // the FIRST page is the oldest rows, exactly the ones `live_ids` discards, while the session
    // running right now has the largest `seen_at` and sits on the last page. Taking one page and
    // dropping `next` therefore did not merely truncate the keep list: past `LIST_CAP` it INVERTED
    // it, returning empty and sweeping a live container with no protection at all, silently
    // (`Quiet` prints nothing). Both other readers of this API already page, and one of them carries
    // a comment about this identical defect having been found here before.
    let mut rows: Vec<(String, i64)> = Vec::new();
    let mut after = None;
    loop {
        // A read that fails mid-listing yields what it has: fewer protected sessions is the same
        // direction as no registry at all, which the recency window and the floor still cover.
        let cursor = after.take();
        let Ok(page) =
            db.read(move |conn| jkb_core::claude_session::list(conn, false, cursor.as_ref()))
        else {
            break;
        };
        rows.extend(page.rows.into_iter().map(|r| (r.session, r.seen_at)));
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    transcripts::live_ids(rows, now)
}

/// One line about the container's transcripts, in whichever shape the caller reads.
///
/// **`--json` means a document on stdout, as the compaction beside it already emits.** This printed
/// prose to stderr under `--json` — so a machine consumer of the tick recorded a queue compaction
/// and never a sweep, never an over-budget container, and never a daemon it could not reach. The
/// human shape keeps stderr for the bad news, which is where a supervisor log wants it.
fn say_transcripts(json: bool, line: &str, bad: bool) {
    if json {
        println!(
            "{}",
            serde_json::json!({ "transcripts": { "ok": !bad, "message": line } })
        );
    } else if bad {
        eprintln!("transcripts: {line}");
    } else {
        println!("transcripts: {line}");
    }
}

/// A failure message's STANDING-CONDITION key: its digit runs masked.
///
/// The reaper says a failure once while it stays the same, and compares whole sentences. The sweep's
/// over-budget message embeds a byte count re-derived from the tree every run — and a tree is over
/// budget *precisely while transcripts are being created*, which is the premise of this whole
/// trigger. So the number moved every tick, no two sentences were equal, and the "said once"
/// property never held in the one state it was written for: 96 near-identical lines a day.
fn standing_key(why: &str) -> String {
    let mut out = String::with_capacity(why.len());
    let mut in_digits = false;
    for c in why.chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('#');
                in_digits = true;
            }
        } else {
            in_digits = false;
            out.push(c);
        }
    }
    out
}

/// One tick's worth of the dev container's transcripts, and what reaches the log.
///
/// Extracted from the watch loop for length, but it earns a name anyway: the interesting thing here
/// is the reporting rule, which is the loop's own — say what CHANGED. A container that is not there,
/// or had nothing to do, says nothing at all, because this runs every quarter hour for ever.
fn sweep_container_transcripts(db_path: &Path, json: bool, last_failure: &mut String) {
    report_container_sweep(
        transcripts::sweep_dev_container(
            &transcripts::dev_container_name(),
            &live_sessions(db_path),
        ),
        json,
        last_failure,
    );
}

/// What one outcome does to the log and to the dedup state.
///
/// **Taken as a value, so all five variants can be driven.** The testability seam stopped one level
/// below this, at `sweep_with`, leaving the rule its own doc calls "the interesting thing here"
/// executed by nothing: that the quiet outcomes CLEAR the remembered failure, and that the dedup
/// compares the standing key while printing the full message. The second is the one that can go
/// wrong in silence — compare the key, store the raw sentence, and the log is noisy again.
fn report_container_sweep(outcome: transcripts::Sweep, json: bool, last_failure: &mut String) {
    match outcome {
        transcripts::Sweep::Absent | transcripts::Sweep::Quiet => last_failure.clear(),

        transcripts::Sweep::Said(line) => {
            last_failure.clear();
            say_transcripts(json, &line, false);
        }
        // Said ONCE while it stays the same, as the compaction's and the reap's own failures are:
        // over budget is a standing condition rather than an event, and it would otherwise be 96
        // identical lines a day in a log whose whole discipline is that a line means something.
        //
        // `Unreachable` is the same shape and shares the arm. It is also the one case where SILENCE
        // would be the defect: "there may be a container over budget and I could not find out" is
        // not the fact `Absent` reports, which is that there is no container here at all.
        transcripts::Sweep::Unreachable(why) | transcripts::Sweep::Failed(why) => {
            // Compared on the KEY and printed in full: the operator wants this run's numbers, the
            // log wants one line per condition rather than one per tick.
            let key = standing_key(&why);
            if key != *last_failure {
                say_transcripts(json, &why, true);
                *last_failure = key;
            }
        }
    }
}

/// One sweep, with the database opened for it and closed after.
///
/// **Per sweep, not once for the service**, for the reason the queue's compaction is: the records are
/// in the database now (tasks S6.4 stage 3), and a database this binary cannot open — one a newer jkb
/// migrated, routine across branches here — must fail this pass, not the process. The service loop
/// reports the failure and tries again next interval, where exiting put launchd into a restart loop.
fn reap_once(db_path: &Path, retain_days: u64, dry_run: bool) -> Result<archive::Report> {
    let db = open_db(db_path)?;
    let backend = jkb_api::LocalBackend::new(db).with_actor("reap");
    let stores = archive::Stores::new(session_cli::Kb::new(&backend), Some(db_path));
    archive::reap(&stores, retain_days, dry_run)
}

/// `jkb serve`: run the daemon until Ctrl-C.
///
/// A database this build cannot open does not stop it. Exiting would put launchd/systemd into a
/// restart loop — the reap unit's history with a newer branch's migration — and leave every client
/// with `unavailable` and no hint. Instead it binds, writes the token, answers each request with the
/// reason — `schema_newer` when a newer jkb migrated the database (setup.sh restarts the daemon from
/// that jkb), `unavailable` for any other failure to open it — and tries the open again every few
/// seconds, so a failure that passes (a lock held past the busy timeout) needs no restart
/// (`jkb_daemon::server::spawn_opening`).
fn cmd_serve(
    db_path: &Path,
    addr: std::net::SocketAddr,
    token_file: Option<PathBuf>,
) -> Result<()> {
    let token_path = serve_token_for(
        token_file,
        addr.port(),
        std::env::var_os("JKB_NS_MARKER").is_some(),
        jkb_core::refuse_shared_filesystem,
    )?;
    // A panic's report goes to serve.log too, so it is stamped like every other line.
    jkb_daemon::log::install_panic_hook();
    // The stop request is heard BEFORE the daemon starts, so "listening" also means a SIGINT or
    // SIGTERM from then on is a clean stop — and one that comes while it starts is acted on as soon
    // as it has. SIGHUP keeps its inherited disposition (src/stop.rs: ignored under `nohup`).
    let (tx, rx) = std::sync::mpsc::channel::<&'static str>();
    let held = tx.clone();
    if let Err(e) = stop::on_stop(move |signal| {
        let _ = tx.send(signal);
    }) {
        // The daemon serves regardless; a signal then ends it as its default disposition says.
        jkb_daemon::log::err(&format!("jkb serve: no clean stop on a signal: {e:#}"));
    }
    let mut cfg = jkb_daemon::server::ServeConfig::new(addr, token_path.clone());
    // The host's CI poller (`ci_poll`): it polls only open watches, with the owner's token under
    // `~/.jkb/github-tokens`, which never leaves this process.
    let user_home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_owned()));
    let home = user_home.join(".jkb");
    let poller = Arc::new(ci_poll::Poller::host(&home));
    if let Err(e) = Arc::clone(&poller).spawn() {
        jkb_daemon::log::err(&format!("jkb serve: no CI poller: {e}"));
    }
    cfg.ci_poll = Some(jkb_api::ci_poll::CiPollHook(poller));
    // The advisory landing scan (`scrub`): for a repository the operator switched on, `staging.land`
    // scans what the landing brings with the scanner compiled into this binary, the denylist under
    // the host user's home never leaving this process.
    cfg.land_scan = Some(jkb_api::scrub::LandScanHook(Arc::new(
        scrub::HostLandScan::host(),
    )));
    // Each op's line and the writer watchdog's (`jkb_daemon::telemetry`), under `~/.jkb/logs`: unlike
    // `serve.log`, which sits beside the database, that directory is bound into the dev container, so
    // an agent there can read the daemon's side of a stall it saw. It can write there too, so the log
    // is reached below the home through no link (`jkb_daemon::log::LogFile`).
    cfg.ops_log = Some(jkb_daemon::log::LogFile::under_home(
        &user_home,
        "serve-ops.log",
    ));
    // The results a check run dropped because its `check.finish` failed, collected from
    // `~/.jkb/logs/check-results/<port>` (bound into the dev container) into their allocated rows.
    cfg.check_drops = jkb_core::check_run::results_root();
    // A statement past `JKB_SLOW_SQL_MS` (default 250, `0` for none) gets a `slow_sql` line there.
    cfg.slow_sql =
        jkb_daemon::server::slow_sql_threshold(std::env::var("JKB_SLOW_SQL_MS").ok().as_deref());
    let path = db_path.to_path_buf();
    let open: jkb_daemon::server::Opener = Box::new(move || {
        open_db(&path).map_err(|e| {
            jkb_api::ApiError::with_code(
                mq_cli::open_failure_code(&e),
                format!("jkb serve cannot open the database: {e:#}"),
            )
        })
    });
    let handle = jkb_daemon::server::spawn_opening(open, &cfg).context("starting jkb serve")?;
    // One line, flushed, that a supervisor log and a test can both read: the address actually
    // bound (a `:0` port is resolved) and where the token went. Every line is stamped
    // (`jkb_daemon::log`); a reader finds the address as the word starting `http://`.
    jkb_daemon::log::out(&format!(
        "jkb serve listening on http://{} (token: {})",
        handle.addr,
        token_path.display()
    ));
    // Wait for a signal — or for the server thread to end, which nothing here asked of it: a
    // daemon that stopped serving must not sit on as a process launchd counts as up, nor exit 0.
    // (`held` keeps the channel open when no handler could be installed.)
    let signal = loop {
        match rx.recv_timeout(SERVE_THREAD_CHECK) {
            Ok(signal) => break signal,
            Err(_) if !handle.has_ended() => {}
            Err(_) => {
                let why = match handle.join() {
                    Ok(()) => "ended without a stop request".to_owned(),
                    Err(panic) => format!("panicked: {panic}"),
                };
                anyhow::bail!("jkb serve: the server thread {why}; no longer serving");
            }
        }
    };
    drop(held);
    jkb_daemon::log::out(&format!("jkb serve: stopping on {signal}"));
    handle
        .shutdown()
        .map_err(|panic| anyhow::anyhow!("jkb serve: the server thread panicked: {panic}"))
}

/// How often `jkb serve` looks for a server thread that ended on its own, between signals.
const SERVE_THREAD_CHECK: std::time::Duration = std::time::Duration::from_millis(500);

/// The token path `jkb serve` writes: the one it was given, or the default for its port.
///
/// The default is refused in two cases, and an explicit `--token-file` in neither — it is the
/// caller's own decision.
///
/// * **Inside the dev container** (its image sets `JKB_NS_MARKER`), or **on a filesystem shared with
///   another kernel.** There `~/.jkb` IS the host's, through a bind, so a `jkb serve` run inside (an
///   agent's smoke test, say) replaced the host daemon's live token: the host daemon kept the old one
///   in memory, and every client — the Mac's notifier, every hook — was refused until it restarted.
///   The filesystem type alone misses a native-Linux engine, whose bind is the host's own ext4
///   (stage-5 review); the marker is the container saying what it is. Residual: another container,
///   with no marker, on a native-Linux bind.
/// * **Port 0.** The port is chosen at bind, so `daemon/0/token` is a path no client can derive, and
///   two such daemons would overwrite each other's.
fn serve_token_for(
    explicit: Option<PathBuf>,
    port: u16,
    in_container: bool,
    refuse: impl Fn(&Path) -> jkb_core::Result<()>,
) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    if port == 0 {
        anyhow::bail!(
            "jkb serve on port 0 has no default token path a client could find (the port is chosen \
             at bind); pass --token-file"
        );
    }
    let path = service::serve_token_path(port);
    if in_container {
        anyhow::bail!(
            "jkb serve would write its token to {}, and this is the dev container (JKB_NS_MARKER is \
             set), whose ~/.jkb is the host's — the host's jkb serve owns that token; run jkb serve \
             on the host, or pass --token-file",
            path.display()
        );
    }
    refuse(&path).with_context(|| {
        format!(
            "jkb serve would write its token to {}, which another kernel's jkb serve may own (the \
             dev container sees the host's ~/.jkb); run jkb serve on the host, or pass --token-file",
            path.display()
        )
    })?;
    Ok(path)
}

/// What one compaction pass of the message queue did.
enum Compaction {
    /// Nothing to reap or remove.
    Quiet,
    /// Reaped or removed something; the summary.
    Did(String),
    /// Could not run; why.
    Failed(String),
}

fn print_compaction(c: &Compaction, json: bool) {
    let (outcome, detail) = match c {
        Compaction::Quiet => return,
        Compaction::Did(d) => ("compacted", d),
        Compaction::Failed(d) => ("failed", d),
    };
    if json {
        println!(
            "{}",
            serde_json::json!({ "mq_compact": { "outcome": outcome, "detail": detail } })
        );
    } else {
        println!("mq compact: {detail}");
    }
}

/// One compaction pass of the message queue, for the reap service.
///
/// It opens the database itself and never lets that failure reach the sweep. The sweep deliberately
/// does not open the database — a schema this binary does not know would put the service into a
/// restart loop — and compaction must not reintroduce that dependency through the back door.
/// Compaction is a no-op for a topic compacted within its own interval, so asking every pass is
/// cheap; "every few days" is the queue's rule, not this timer's.
fn compact_queue(db_path: &Path) -> Compaction {
    use jkb_api::{Backend as _, Response};
    let db = match open_db(db_path) {
        Ok(db) => db,
        Err(e) => return Compaction::Failed(format!("not run ({e:#})")),
    };
    match jkb_api::LocalBackend::new(db)
        .with_actor("reap")
        .call(jkb_api::Request::MqCompact { force: false })
    {
        Ok(Response::Compacted {
            messages_reaped,
            groups_removed,
            ..
        }) if messages_reaped > 0 || groups_removed > 0 => Compaction::Did(format!(
            "reaped {messages_reaped} message(s), removed {groups_removed} idle group(s)"
        )),
        Ok(_) => Compaction::Quiet,
        Err(e) => Compaction::Failed(e.message),
    }
}

fn report_reap(
    r: &archive::Report,
    dry_run: bool,
    json: bool,
    compaction: Option<&Compaction>,
    repo: &RepoSweeps,
) {
    if json {
        let agent_branches = repo.branches.as_ref().map(agent_sweep_json);
        let agent_worktrees = repo.worktrees.as_ref().map(agent_worktrees::to_json);
        // The queue's compaction rides in the same object: a second JSON document after this one
        // made `jkb --json task reap`'s stdout neither JSON nor NDJSON.
        let mq_compact = match compaction {
            None | Some(Compaction::Quiet) => serde_json::Value::Null,
            Some(Compaction::Did(d)) => serde_json::json!({ "outcome": "compacted", "detail": d }),
            Some(Compaction::Failed(d)) => serde_json::json!({ "outcome": "failed", "detail": d }),
        };
        println!(
            "{}",
            serde_json::json!({
                "mq_compact": mq_compact,
                "dry_run": dry_run,
                "archived": r.archived.iter()
                    .map(|(uid, p)| serde_json::json!({ "uid": uid, "archive": p.display().to_string() }))
                    .collect::<Vec<_>>(),
                "held": r.held.iter()
                    .map(|(uid, why)| serde_json::json!({ "uid": uid, "reason": why }))
                    .collect::<Vec<_>>(),
                "deleted": r.deleted.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                "cleared": r.cleared,
                "kept_branches": r.kept_branches.iter()
                    .map(|(uid, why)| serde_json::json!({ "uid": uid, "reason": why }))
                    .collect::<Vec<_>>(),
                "registrations_kept": r.registrations_kept.iter()
                    .map(|(uid, remedy)| serde_json::json!({ "uid": uid, "remedy": remedy }))
                    .collect::<Vec<_>>(),
                                "skipped": r.skipped.as_ref().map(|h| serde_json::json!({
                    "lock": jkb_api::removals::SWEEP_LEASE,
                    "holder": h.holder,
                })),
                "old_records": r.old_records,
                "retained": r.retained.len(),
                "retained_bytes": r.retained.iter().map(|p| archive::dir_size(p)).sum::<u64>(),
                "agent_branches": agent_branches,
                "agent_worktrees": agent_worktrees,
            })
        );
        return;
    }
    for line in repo.lines(dry_run) {
        println!("{line}");
    }
    // Two verb forms rather than one prefix: a `{would}` prefix produces "would archived", and
    // this is the line an operator reads to decide whether to run it for real.
    let (archive_verb, delete_verb) = if dry_run {
        ("would archive", "would delete")
    } else {
        ("archived", "deleted")
    };
    for (uid, dest) in &r.archived {
        println!("{archive_verb} {uid} → {}", dest.display());
    }
    for path in &r.deleted {
        println!(
            "{delete_verb} {} (past the retention window)",
            path.display()
        );
    }
    for uid in &r.cleared {
        println!("cleared {uid} (nothing left to archive)");
    }
    // A plan the operator asked for that jkb declined to apply. Printed with the archive lines
    // rather than with the holds: the tree DID move, and only the branch survives.
    for (uid, why) in &r.kept_branches {
        println!("kept branch for {uid}: {why}");
    }
    // A registration git still holds for a checkout that did go: the tree moved, and only the
    // registration (and the branch it pins) is left, with the host command that drops it.
    for (uid, sentence) in &r.registrations_kept {
        println!("registration kept for {uid}: {sentence}");
    }
    // Held is the normal state when this is run from the session that owns the worktree, so it
    // says what would move it rather than reading as a failure.
    for (uid, why) in &r.held {
        println!("held {uid}: {why}");
    }
    for line in &r.old_records {
        println!("{line}");
    }
    if let Some(held) = &r.skipped {
        // Named in full: an owner on another host is Unknown and unknown frees nothing, so a lock
        // left by a container that has since been rebuilt is respected for ever by every sweep on
        // both sides. `--break-lock` is the way out, and it needs something to point at.
        println!(
            "another sweep holds the `{}` lease ({}); this one looked at nothing",
            jkb_api::removals::SWEEP_LEASE,
            if held.holder.is_empty() {
                "holder unknown"
            } else {
                &held.holder
            }
        );
        println!("  if that holder is gone for good: jkb task reap --break-lock");
    } else if r.is_empty() && r.retained.is_empty() {
        println!("nothing to reap");
    } else if !r.retained.is_empty() {
        // The size, because the alternative signal is a full disk: a session worktree carries the
        // repo's build output, which on a Rust repo is gigabytes, and it is kept for the whole
        // retention window. `--retain-days` is the knob if that matters more than the safety net.
        println!(
            "{} archive(s) still inside the retention window ({})",
            r.retained.len(),
            human_bytes(r.retained.iter().map(|p| archive::dir_size(p)).sum())
        );
    }
    if let Some(c) = compaction {
        print_compaction(c, false);
    }
}

/// What becomes of the session worktree once its commits are on the target.
///
/// Split out of [`settle_landing`] because it is the whole of the fallible half: everything here
/// runs BEFORE the task's plan is applied, so a refusal leaves the task exactly where it was and
/// the verb is re-runnable (D48).
fn dispose_session(
    stores: &archive::Stores<'_>,
    ctx: &repo::RepoCtx,
    sess: &session::Session,
    landed: &Landed<'_>,
    disposed_already: bool,
) -> Result<Disposal> {
    // Dispose of the session FIRST, because it is the fallible half. Doing it after the status
    // write left the task marked `done` with its claim freed and its worktree still there — a
    // state both escape hatches then refuse ("is done — there is nothing to land", "abandoning it
    // would reopen finished work"), recoverable only by hand-editing the status.
    //
    // DISPOSAL IS A RENAME, not a recursive delete. `git worktree remove` unlinks the tree and
    // stops at the first refusal, so landing from a sandboxed agent session — where Claude Code
    // protects the worktree's own `.claude` policy files from the agent whose policy they are —
    // gutted 152 files and then reported an error about the *directory*. `archive::stow` moves
    // the whole tree into `<repo>/.jkb/archive` in one atomic `rename`: it either happens or
    // nothing happens, and a worktree disposed of by mistake is still there to be moved back.
    // Deleting it is a separate, later decision, taken by `jkb task reap` once it has aged out.
    let mut disposal = Disposal::Kept;
    if disposed_already {
        // Somebody removed it — while the gate ran, or before the landing began (an adopted Claude
        // Code checkout archived from another session: `repo::resolve_work`). Nothing to
        // dispose of; its registration is dropped, by path, so git stops listing a worktree whose
        // directory is gone — or, where that cannot be done from here, the host-side command is
        // said, with the branch deletion it still holds.
        let unregistered =
            archive::unregister(&ctx.root, &sess.worktree, landed.branch, true, "is gone");
        if let Some(note) = &unregistered {
            eprintln!("note: {note}");
        } else if !landed.keep_worktree {
            // Its registration no longer holds the branch, and the branch is a duplicate of what
            // landed: deleted as `dispose` deletes it, only while still at the head that landed.
            let deleted = archive::delete_branch_planned(
                &ctx.root,
                landed.branch,
                Some(landed.head),
                archive::branch_tip(&ctx.root, landed.branch),
            );
            if let Some(note) = deleted.note(&ctx.root, landed.branch) {
                eprintln!("note: {note}");
            }
        }
        disposal = Disposal::AlreadyGone { unregistered };
    } else if landed.keep_worktree {
        // `graft` rebased a detached HEAD, so the branch ref still points at its pre-rebase
        // commits. Left there, the kept session reads as N commits ahead of a target that
        // already contains its work, and a second `land` re-runs the whole graft. Move it to
        // what actually landed; the worktree is verified clean just above, so nothing is lost.
        gitrepo::reset_hard(&sess.worktree, landed.grafted)?;
    } else {
        // THE RESET COMES FIRST, and the ordering is load-bearing rather than tidy. `graft`
        // rebased a detached HEAD, so the branch still points at its pre-rebase commits — left
        // there, a session this cannot archive reads as N commits ahead of a target that already
        // contains its work. Moving it is cosmetic; doing it AFTER `dispose` is not, because
        // `dispose` records the worktree's HEAD as the record's instance identity and the reset
        // changes exactly that. The reaper would then find a tree that is not on the commit the
        // record names, correctly conclude it is a different session reusing the name, and hold
        // it for ever — defeating the whole deferred path with a message that reads as a guard
        // working. Reset first and `dispose` records whatever HEAD actually is, in either arm.
        //
        // Best-effort: the worktree is verified clean above, so nothing is lost either way, and a
        // landing must not be undone by a cosmetic ref move.
        if let Err(reset) = gitrepo::reset_hard(&sess.worktree, landed.grafted) {
            eprintln!(
                "note: could not point {} at what landed: {reset}",
                landed.branch
            );
        }
        // The one disposal both `land` and `abandon` call — see `archive::dispose` for why that
        // matters. A landing's branch is a duplicate of commits now in the target, so it goes.
        match archive::dispose(
            stores,
            &ctx.root,
            &sess.worktree,
            landed.branch,
            landed.uid,
            archive::Plan {
                // A landing's branch is a duplicate of commits now in the target.
                delete_branch: true,
                // Verified clean a few lines above, and nothing has run since.
                accept_dirty: false,
            },
        )? {
            archive::Disposed::Archived {
                dest,
                branch_note,
                unregistered,
            } => {
                for note in branch_note.iter().chain(&unregistered) {
                    eprintln!("note: {note}");
                }
                disposal = Disposal::Archived { dest, unregistered };
            }
            archive::Disposed::Deferred(d) => disposal = Disposal::Deferred(d),
        }
    }

    Ok(disposal)
}

/// Bytes as a person reads them. Reported only — nothing decides on this number.
fn human_bytes(n: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let bytes = n as f64;
    for (unit, scale) in [("GB", 1e9), ("MB", 1e6), ("kB", 1e3)] {
        if bytes >= scale {
            return format!("{:.1} {unit}", bytes / scale);
        }
    }
    format!("{n} B")
}

/// What actually became of the session worktree. Three of these used to be one `bool`, which is
/// how "removed session and its branch" got printed by the arm that had only run `worktree prune`.
enum Disposal {
    /// Somebody else removed it. `unregistered`, when git's registration of it could not be
    /// dropped from here: the sentence with the host-side command (`archive::unregister`).
    AlreadyGone { unregistered: Option<String> },
    /// Moved into the repo's archive; the branch is deleted and the retention sweep owns it now.
    /// `unregistered` as for `AlreadyGone`: the archived checkout's registration was left behind.
    Archived {
        dest: PathBuf,
        unregistered: Option<String>,
    },
    /// Nothing moved — this process may not unlink the tree — and a record was left for the
    /// reaper. Carries the refusal AND the verdict on the record, because a report that says
    /// "`jkb task reap` will finish it" has to have asked the thing that decides that.
    Deferred(archive::Deferral),
    /// `--keep-worktree`: the session stays, by request.
    Kept,
}

impl Disposal {
    /// Whether the session directory is no longer where it was.
    fn session_gone(&self) -> bool {
        matches!(self, Self::AlreadyGone { .. } | Self::Archived { .. })
    }

    /// The host-side remedy for a registration of the disposed checkout git still holds, or `None`
    /// when nothing is owed — one value for the stderr note and the `--json` field.
    fn registration_kept(&self) -> Option<&str> {
        match self {
            Self::AlreadyGone { unregistered } | Self::Archived { unregistered, .. } => {
                unregistered.as_deref()
            }
            Self::Deferred(_) | Self::Kept => None,
        }
    }
}

/// The two checkouts a landing onto `onto` uses, by the `graft` place the preflight decided: the
/// one it advances `onto` in, and the graft checkout made ready for the graft and its gate.
///
/// Grafting in `.jkb/graft`, the target is [`land_dir_for`]'s: a checkout of `onto`, else
/// `.jkb/base`, made or switched. Grafting in the caller's own Claude Code worktree, it is a
/// checkout that already has `onto`, or none at all (`None`), and then the green gate moves the ref
/// itself (`gitrepo::advance_ref`): making or switching `.jkb/base` is a `.git/worktrees` write,
/// which inside the agent sandbox — the case this place exists for — cannot be made. Both choices
/// are `staging::land_target_in`'s, the one the preflight judged.
///
/// The caller's own worktree is ASKED AGAIN here, because the graft resets and cleans it and the
/// preflight's answer is from before the review gate: one that has picked up changes since is
/// refused rather than discarded.
fn land_checkouts(
    ctx: &repo::RepoCtx,
    onto: &str,
    graft: &session::GraftPlace,
) -> Result<(Option<PathBuf>, PathBuf)> {
    let ready = || -> Result<(Option<PathBuf>, PathBuf)> {
        let target_dir = match graft {
            session::GraftPlace::Own(own) => {
                let now = session::own_worktree(&ctx.root, own)?;
                if let Some(why) = now.as_ref().and_then(|o| o.refusal(Some(onto))) {
                    anyhow::bail!("nothing was changed: {why}");
                }
                existing_checkout_of(ctx, onto)?
            }
            session::GraftPlace::Jkb { .. } => Some(land_dir_for(ctx, onto)?),
        };
        gitrepo::prepare_graft_tree(&ctx.root, graft.dir(), onto)?;
        Ok((target_dir, graft.dir().to_path_buf()))
    };
    ready().map_err(|e| match graft {
        // `.jkb/graft` or `.jkb/base` could not be made BECAUSE the worktree registry refuses the
        // write — inside the sandbox it always does — so the operator is told why the worktree they
        // stand in was passed over, with its remedy. Any other failure is reported as itself: on
        // the host, advice to "land where `git worktree add` can run" is advice to be where they are.
        session::GraftPlace::Jkb {
            refused: Some(why), ..
        } if session::worktree_registry_refused(&ctx.root) => e.context(format!(
            "the landing did not graft in this worktree: {why}. Land from a clean worktree that \
             is detached or on Claude Code's own branch, or where `git worktree add` can run (the \
             host)."
        )),
        _ => e,
    })
}

/// A worktree that already has `onto` checked out — the only checkout a landing from the caller's
/// own Claude Code worktree advances `onto` in (`staging::land_target_in` with `own_graft`).
///
/// # Errors
/// Refuses when git cannot list the worktrees: "checked out nowhere" is what licenses moving the
/// ref without a checkout, so an unanswered listing is never read as it.
fn existing_checkout_of(ctx: &repo::RepoCtx, onto: &str) -> Result<Option<PathBuf>> {
    gitrepo::valid_ref(onto)?;
    let worktrees = gitrepo::worktrees(&ctx.root)?.with_context(|| {
        format!(
            "git could not list the worktrees of {}, so whether {onto} is checked out anywhere \
             cannot be established",
            ctx.root.display()
        )
    })?;
    staging::land_target_in(&worktrees, &ctx.root, onto, true)
        .map(|found| found.map(|d| d.path().to_owned()))
        .map_err(anyhow::Error::msg)
}

/// The checkout a landing advances `onto` in: wherever `onto` is already checked out, else a
/// checkout of it under `.jkb/base`. `git` refuses to check one branch out twice, so borrowing an
/// existing checkout is not an optimization — it is the only option when there is one. The graft
/// and its gate happen elsewhere, in `.jkb/graft` (`gitrepo::prepare_graft_tree`); this checkout
/// is only fast-forwarded, after a green gate, and never detached.
///
/// `.jkb/base` is **reused**, switched to whatever branch this land needs. `git worktree add`
/// refuses a path that already exists, so adding a second one would fail the moment a batch
/// landed onto a different branch than the last, and keep failing until the directory was
/// deleted by hand.
fn land_dir_for(ctx: &repo::RepoCtx, onto: &str) -> Result<PathBuf> {
    gitrepo::valid_ref(onto)?;
    // A DELIBERATE collapse of a listing git did not answer, and the safe direction here: every
    // arm it can select either borrows nothing or refuses. "No checkout of `onto`" means the land
    // cuts its own, which git refuses outright if the branch really is checked out somewhere; "no
    // registered `.jkb/base`" sends an existing one to the bail below. The land preflight
    // (`staging::target_dirty_reason`) has already refused a silent listing, under the lock.
    let worktrees = gitrepo::worktrees(&ctx.root)?.unwrap_or_default();
    // Spelled as jkb spells it rather than as the listing does, as it always was: the gate's
    // placement maps this path, and a listing may spell the same directory another way.
    let base = session::base_worktree(&ctx.root);
    match staging::land_dir_in(&worktrees, &ctx.root, onto) {
        Some(staging::LandDir::Checkout(dir)) => Ok(dir),
        Some(staging::LandDir::Base(_)) => {
            // It exists and holds some other branch (or none) — if it held `onto`, the lookup
            // would have answered `Checkout`. Reuse it: it is a cache, and switching keeps its
            // build artifacts.
            //
            // This is not a second copy of the land gate's dirty rule (that one lives in
            // `staging::target_dirty_reason` and is asked once, under the lock). It guards the
            // mutation on the *next* line: `git switch` across branches carries uncommitted
            // changes over, or refuses outright with a message about neither jkb nor the task.
            // Hence its own remedy, which is about this scratch checkout rather than about
            // landing.
            anyhow::ensure!(
                gitrepo::is_dirty(&base, &ctx.root)?.is_no(),
                "{} could not be established as clean — it is jkb's own scratch checkout, so \
                 commit or discard any changes, or remove it with `git worktree remove --force` \
                 and let jkb recreate it",
                base.display()
            );
            gitrepo::switch_to(&base, onto)?;
            Ok(base)
        }
        None => {
            anyhow::ensure!(
                !base.exists(),
                "{} exists but git does not know it as a worktree — look at it, then move it \
                 out of the way (not `git worktree prune`, which drops every checkout this side \
                 cannot see)",
                base.display()
            );
            if let Some(parent) = base.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            gitrepo::worktree_add(&ctx.root, &base, onto, onto)?;
            Ok(base)
        }
    }
}

/// The last `n` lines of `text` — enough of a failed gate to act on, without replaying the
/// whole build.
fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// What happened to a disposed session's branch. Shared by `land` and `abandon`, which asked the
/// same question two different ways until one of them started answering it from which code path
/// had run rather than from git.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BranchFate {
    /// Deletion was not asked for; it is still there.
    Kept,
    /// Deletion was not asked for and there is nothing there anyway — somebody removed it, or
    /// `dispose` did. Distinct from `Kept`, whose remedy (`git branch -D`) would error with
    /// "branch not found" on a branch that is already gone.
    Absent,
    /// Gone.
    Deleted,
    /// Asked for, and owed: the deferred worktree still has it checked out, so `git branch -D`
    /// would refuse. `jkb task reap` deletes it once the tree is archived.
    OwedToTheReaper,
}

/// The one rule, applied by both callers — which is what the enum above says it is for, and what
/// the two of them had stopped doing again.
///
/// `present` is three-valued and only a **proven** absence is a deletion. The arm that was wrong
/// is the other one: "asked to delete and not proven absent" was read as `OwedToTheReaper`
/// without asking whether anything had been deferred. In `abandon` nothing has been, in the only
/// case that reaches it — the branch is deleted right here when it is proven there, so arriving
/// undeleted with no record means the answer was `Unknown` — and the line it prints then promises
/// a deletion `jkb task reap` will never perform, because there is no record for it to act on.
///
/// **The reaper is owed something only when a record exists.** That is the fact the message is
/// about, so it is the fact the fate is derived from.
///
/// The two `bool`s are deliberately not adjacent: with `present` between them a transposition is
/// a type error rather than a silently wrong answer, which is the one thing a three-argument
/// signature of mostly-`bool` can do about its own worst failure mode.
fn branch_fate(asked_to_delete: bool, present: Fact, reaper_will_act: bool) -> BranchFate {
    if present.is_no() {
        // Nothing there. Which of the two got it there is not a distinction with a remedy, and
        // neither fate prints one; they differ only in what the JSON reports.
        return if asked_to_delete {
            BranchFate::Deleted
        } else {
            BranchFate::Absent
        };
    }
    // `reaper_will_act`, NOT merely "a record was written". A record the sweep is going to hold
    // — a tree it cannot identify — owes nobody anything, and saying otherwise sent an operator
    // to run `jkb task reap` for a branch no reap would ever delete. It comes from
    // `Deferral::will_be_swept`, i.e. from the verdict the sweep itself executes.
    if asked_to_delete && reaper_will_act {
        BranchFate::OwedToTheReaper
    } else {
        // `Unknown` lands here rather than on `Deleted`: reporting a deletion nobody observed is
        // the one direction that costs something, because it stops the operator looking. The
        // remedy this prints (`git branch -D`) merely errors on a branch that is already gone.
        BranchFate::Kept
    }
}

/// Worktrees a landing disposed of, or could not (design D49).
///
/// Reported by `doctor` because both halves are otherwise invisible: a deferred removal is a
/// session directory sitting where a completed landing left it, and an archive is disk that will
/// be deleted on a schedule nobody was told about. `--fix` runs the same sweep the service runs,
/// which is the whole point of the record living in the database rather than in a repo.
fn report_worktree_removals(db: &Db, db_path: &Path, fix: bool) {
    let backend = jkb_api::LocalBackend::new(db.clone()).with_actor("cli");
    let stores = archive::Stores::new(session_cli::Kb::new(&backend), Some(db_path));
    let store = match archive::entries(&stores) {
        Ok(s) => s,
        Err(e) => {
            println!("worktree removals: unknown ({e})");
            return;
        }
    };
    let legacy = store.legacy.lines();
    if store.records.is_empty() && store.rejected.is_empty() && legacy.is_empty() {
        println!("worktree removals: none pending");
        if fix {
            fix_worktree_removals(&stores);
        }
        return;
    }
    let archived: Vec<_> = store
        .records
        .iter()
        .filter(|(_, e)| e.archive.is_some())
        .collect();
    // THE GOVERNING records, and their verdicts, from the one read the sweep itself uses. Asking
    // `pending_verdict` per record was two-thirds of the rule: the sweep drops a record a later
    // disposal replaced BEFORE it evaluates anything, so a withdrawn record was getting a vote
    // here and re-printing advice the operator had already taken — and the count above it said
    // "2 awaiting archive" for one worktree.
    //
    // Asked of the `store` ALREADY READ, not of the path again. Two reads meant the archived count
    // and the pending count came from two views of one file, so a record a concurrent sweep
    // archived between them appeared in neither; and the second read's error was swallowed to an
    // empty list, which printed "0 awaiting archive" over a store full of deferred checkouts and
    // suppressed the `--fix` line with it.
    let pending = archive::pending_outlook_in(&store);
    // AWAITING AND HELD ARE COUNTED APART, and this is the surface `jkb task sessions` sends you
    // to. That listing was changed this round to stop saying "awaiting archive" about a record
    // nothing will ever move — `[awaiting archive]` is a promise that something is going to finish
    // this — and then the header here went on making exactly that promise, for three checkouts at
    // once, with the `--fix` line suppressed because every one of them was held.
    let (held, awaiting): (Vec<_>, Vec<_>) = pending
        .iter()
        .partition(|(_, v)| matches!(v, archive::Verdict::Hold(_)));
    println!(
        "worktree removals: {} awaiting archive, {} held, {} archived",
        awaiting.len(),
        held.len(),
        archived.len()
    );
    // WHY it has not moved, from the verdict the sweep executes. "not yet moved" beside "run
    // `jkb doctor --fix`" was true of a record waiting for the service and false of one no sweep
    // can act on — and the two rendered identically, so the operator ran the fix repeatedly
    // against a record it would report the same way for ever.
    for (e, verdict) in &pending {
        match verdict {
            archive::Verdict::Hold(b) => {
                println!(
                    "  {} — {} is HELD: {} — {}",
                    e.uid,
                    e.worktree.display(),
                    b.reason,
                    b.remedy.advice()
                );
                // SAID OUT LOUD when the way out destroys something. Every other remedy here is
                // recoverable — commit, restore, re-record, fix a permission — and exactly one
                // is not, so a reader skimming a list of holds must not have to recognise which
                // by its wording. jkb never takes this step itself; it is the operator's, and
                // the reason it is offered at all is that the tree could not be shown to be ours
                // (D34.4: where the reversible act is available, it wins).
                if b.remedy.is_destructive() {
                    println!("      this one is not reversible — jkb will not do it for you");
                }
            }
            _ => println!("  {} — {} not yet moved", e.uid, e.worktree.display()),
        }
    }
    for (_, e) in &archived {
        if let Some(dir) = &e.archive {
            println!("  {} — archived at {}", e.uid, dir.display());
        }
    }
    if !archived.is_empty() {
        // What the safety net costs, said out loud. A landed session's checkout carries the
        // repo's build output, so this is the number that decides whether 30 days is the right
        // window here — and the alternative way to learn it is a full disk.
        // Asked only of archives this machine can actually see. `dir_size` walks nothing for a
        // path that is not there and returns 0, so a container-written archive read as "0 B held"
        // on the host while occupying gigabytes of the same disk — a measurement that could not be
        // taken, reported as a measurement of none.
        let (seen, unseen): (Vec<_>, Vec<_>) = archived
            .iter()
            .filter_map(|(_, e)| e.archive.as_deref())
            .partition(|dir| dir.exists());
        // Only when there is something to have measured. With every archive on the other side of
        // the container bind, "0 B held until they age out" printed beside "1 whose size is
        // unknown" reads as "these occupy nothing" — a measurement of none where none was taken.
        if !seen.is_empty() {
            let bytes: u64 = seen.iter().copied().map(archive::dir_size).sum();
            println!("  {} held until they age out", human_bytes(bytes));
        }
        if !unseen.is_empty() {
            println!(
                "  and {} archive(s) whose size is unknown from here (their repo is not reachable)",
                unseen.len()
            );
        }
    }
    // The old file store: what an older jkb left there, for the operator to judge.
    for line in &legacy {
        println!("  {line}");
    }
    // Refused records were invisible here while `reap` reported them held — so a store holding
    // nothing BUT refused records read as "none pending", which is the one state a person needs
    // to be told about.
    for r in &store.rejected {
        println!("  {} — REFUSED: {} ({})", r.uid, r.why, r.marker);
    }
    if fix {
        fix_worktree_removals(&stores);
    } else if !awaiting.is_empty() {
        println!("  run `jkb doctor --fix` or `jkb task reap` (the watcher service runs it)");
    }
}

/// `doctor --fix`'s sweep — the one the service runs.
fn fix_worktree_removals(stores: &archive::Stores<'_>) {
    match archive::reap(stores, archive::RETAIN_DAYS, false) {
        // The old store was listed a few lines above; once is enough.
        Ok(r) => report_reap(
            &archive::Report {
                old_records: Vec::new(),
                ..r
            },
            false,
            false,
            None,
            &RepoSweeps::default(),
        ),
        Err(e) => println!("  sweep failed: {e}"),
    }
}

/// The `doctor` lines for this repo's task sessions: each one, with the task it carries and how
/// to resume, land or drop it. Best-effort: `doctor` is often run outside a git repo entirely,
/// and that is not a fault to report.
///
/// Every session is listed, not just some subset flagged as neglected — nothing here can tell
/// a session you are working in from one you walked away from (design D36.6), and a report
/// that guesses would tell you to abandon the work you are doing.
fn report_sessions(kb: &session_cli::Kb<'_>) {
    let Ok(ctx) = repo::repo_ctx() else { return };
    let Ok(sessions) = session::discover(&ctx.root) else {
        return;
    };
    if sessions.is_empty() {
        return;
    }
    let by_branch = kb.by_branch(&ctx.key).unwrap_or_default();
    println!("task sessions: {} in flight", sessions.len());
    for s in &sessions {
        match by_branch
            .get(&s.branch)
            .and_then(|ts| session_cli::task_on(ts))
        {
            Some(t) => println!(
                "  {} — {uid}: resume with `cd {}`, land it with `jkb task land {uid}`, or drop \
                 it with `jkb task abandon {uid}`",
                s.name,
                s.worktree.display(),
                uid = t.uid
            ),
            // No task records this branch — a `task work` that stopped before recording where it
            // was, typically. The task's own `task work` or `task abandon` finds it through its claim.
            None => println!(
                "  {} — no task records {}; `jkb task work <uid>` resumes it, `jkb task abandon \
                 <uid>` drops it, for the task that opened it",
                s.name, s.branch
            ),
        }
    }
}

/// The `doctor` lines for directories under this repo's session roots (`session::session_roots`)
/// that git does not list as worktrees — directories nothing is tracking.
///
/// NOT the deferred-removal report: a removal record names a tree something will finish, and is
/// reported there. These have no record at all, so a directory a record names is left to that
/// report rather than counted twice.
///
/// REPORTED, NOT DELETED (D34.4). A directory git does not list may be a worktree whose
/// registration was lost while it still holds the only copy of real work. Only a provable stub —
/// empty, or an empty `.claude` and nothing else, what a hand-run `git worktree remove` leaves
/// from inside a sandboxed session — is removed, and only under `--fix`; a stub that refuses (the
/// session's own answers `EPERM`) is left and said so, never turned into a failure.
fn report_untracked_sessions(kb: &session_cli::Kb<'_>, fix: bool) {
    let Ok(ctx) = repo::repo_ctx() else { return };
    let Some(session::UntrackedReport {
        mut found,
        unreadable,
    }) = session::untracked(&ctx.root)
    else {
        return;
    };
    // One unreadable root is reported, and the others are still answered below.
    for root in &unreadable {
        println!(
            "untracked session directories: {} could not be read, so what is under it is unknown",
            root.display()
        );
    }
    if let Ok(store) = archive::entries(&archive::Stores::new(*kb, None)) {
        let recorded: Vec<&Path> = store
            .records
            .iter()
            .map(|(_, r)| r.worktree.as_path())
            .chain(store.rejected.iter().map(|r| r.entry.worktree.as_path()))
            .collect();
        found.retain(|u| !recorded.iter().any(|w| session::same_path(w, &u.path)));
    }
    if found.is_empty() {
        return;
    }
    println!(
        "untracked session directories: {} under .jkb/work or .claude/worktrees that git does not \
         list as a worktree",
        found.len()
    );
    for u in &found {
        let path = u.path.display();
        match (u.stub, fix) {
            (true, true) => match session::remove_stub(&u.path) {
                Ok(()) => println!("  {path} — removed (an empty stub)"),
                Err(e) => println!(
                    "  {path} — an empty stub, left: {e} (a session cannot remove its own \
                     directory; any other process can)"
                ),
            },
            (true, false) => println!(
                "  {path} — an empty stub (nothing in it but an empty .claude); `jkb doctor --fix` \
                 removes it"
            ),
            (false, _) => println!(
                "  {path} — holds files: it may be a worktree whose registration was lost; look \
                 before removing it — jkb will not"
            ),
        }
    }
}

/// Print a short human/JSON confirmation for a task mutation.
fn report(json: bool, uid: &str, action: &str) {
    if json {
        println!("{}", serde_json::json!({"uid": uid, "action": action}));
    } else {
        println!("{action}: {uid}");
    }
}

fn cmd_view(db: &Db, cmd: ViewCmd, json: bool) -> Result<()> {
    match cmd {
        ViewCmd::Save { name, query } => {
            let (name2, dsl) = (name.clone(), query.join(" "));
            db.write_txn("cli", move |conn, meta| {
                view::save(conn, meta, &name2, &dsl)
            })?;
            println!("saved view {name}");
        }
        ViewCmd::Ls => {
            let views = db.read(|c| view::list(c))?;
            if json {
                let arr: Vec<_> = views
                    .iter()
                    .map(|(n, q)| serde_json::json!({"name": n, "query": q}))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&arr)?);
            } else if views.is_empty() {
                println!("(no views)");
            } else {
                for (n, q) in views {
                    println!("{n}: {q}");
                }
            }
        }
        ViewCmd::Run { name } => {
            let name2 = name.clone();
            let ids = db.read(move |conn| view::run(conn, &name2))?;
            let items = output::fetch_items(db, &ids)?;
            output::print_items(&items, json);
        }
    }
    Ok(())
}

fn cmd_undo(db: &Db, txn: Option<i64>) -> Result<()> {
    // No vector sweep: see `cmd_item_rm`. Undoing an ingest leaves the chunks' vector rows
    // behind, and since D40 that is inert rather than the permanent corruption it once was.
    let n = db.write_txn("cli", move |conn, meta| match txn {
        Some(txn) => undo::undo(conn, meta, txn),
        None => undo::undo_last(conn, meta),
    })?;
    println!("reverted {n} change(s)");
    Ok(())
}

/// What [`sweep_stale`] repaired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Swept {
    /// The stale derived-index rows it removed.
    pub(crate) stale: jkb_index::StaleRows,
    /// How it raised the `items` id sequence, when that had fallen below an id already used.
    pub(crate) sequence: Option<jkb_core::id_sequence::SequenceRaise>,
}

/// Remove stale derived-index rows and raise the `items` id sequence past every id the store has
/// used, returning what changed.
///
/// The **one** cleanup, called from `jkb index --sweep` and `jkb doctor --fix`. Nothing sweeps
/// implicitly any more: before D40 every path that deleted an item had to sweep in its own
/// transaction or a new item inherited a dead embedding, and that obligation was discovered
/// one missed call site at a time over four review passes. `AUTOINCREMENT` removed the hazard,
/// which turns cleanup from an invariant every writer must uphold into housekeeping one verb
/// can do whenever it is convenient.
///
/// The sequence raise is here because `AUTOINCREMENT` is only as good as its sequence row: a
/// store restored from a partial copy can hold one below an id it once used. The highest vector
/// item id is the raise's floor, read BEFORE the sweep drops orphans (an orphan's id was used),
/// and all three steps are one transaction, so no insert falls between the reading and the raise.
fn sweep_stale(db: &Db) -> Result<Swept> {
    db.write_txn_with::<_, anyhow::Error, _>("cli", |conn, meta| {
        let floor = jkb_index::max_vector_item_id(conn)?;
        let stale = jkb_index::sweep_stale(conn)?;
        let sequence = jkb_core::id_sequence::raise_item_sequence(conn, meta, floor)?;
        Ok(Swept { stale, sequence })
    })
}

/// A sequence value as `jkb doctor` and `jkb index --sweep` print it: `missing` when there is no
/// row.
pub(crate) fn sequence_value(seq: Option<i64>) -> String {
    seq.map_or_else(|| "missing".to_owned(), |n| n.to_string())
}

fn cmd_index(db: &Db, sweep: bool, all: bool, rebuild: bool) -> Result<()> {
    // The on-demand half of the derived-index hygiene pair (design D40). `AUTOINCREMENT`
    // makes a leftover vector row harmless — its id is never reissued, so nothing can inherit
    // its embedding — but not absent, and an index that only grows is worth being able to
    // clean without running the whole of `doctor`. Deliberately its own flag rather than
    // something `index` always does: embedding needs a live embedder and this must not.
    if sweep {
        // Destructured exhaustively: a new derived index is a compile error here, not a
        // sweep this message silently under-reports.
        let Swept {
            stale: jkb_index::StaleRows { vectors },
            sequence,
        } = sweep_stale(db)?;
        if vectors == 0 {
            println!("index: no stale rows");
        } else {
            println!("index: removed {vectors} stale vector row(s)");
        }
        if let Some(raise) = sequence {
            println!(
                "index: raised the item id sequence from {} to {}",
                sequence_value(raise.from),
                raise.to
            );
        }
        return Ok(());
    }
    // Embed every content-bearing item whose vector is missing or out of date (D21): this
    // covers items created and edited by file sync, not just the ingest pipeline. Needs a live
    // embedder. What is out of date is derived from each vector's recorded provenance (V030),
    // so `--all` and `--rebuild` only forget that provenance and the ordinary pass does the rest
    // — committed per batch, so an interrupted run is finished by a plain `jkb index`.
    let embedder = embedder()?;
    if rebuild {
        let vector = jkb_index::VectorIndexer::new(embedder.clone());
        db.write_txn_with::<_, anyhow::Error, _>(
            "cli",
            move |conn, _meta| Ok(vector.clear(conn)?),
        )?;
    } else if all {
        db.write_txn_with::<_, anyhow::Error, _>("cli", |conn, _meta| {
            Ok(jkb_index::forget_sources(conn)?)
        })?;
    }
    let pipeline = Pipeline::new(embedder);
    let pending = pipeline.unembedded_count(db)?;
    if pending == 0 {
        println!("index: nothing to embed (every content item's vector is current)");
        return Ok(());
    }
    println!("index: embedding {pending} pending item(s)…");
    let report = pipeline.index_pending(db)?;
    println!(
        "index: {} vector(s) written — {} embedded, {} derived from chunks",
        report.total(),
        report.embedded,
        report.derived
    );
    if report.failed > 0 {
        // Report rather than fail: the run wrote everything it could, and the skipped items
        // stay pending so a later run retries them.
        eprintln!(
            "index: {} item(s) skipped; rerun to retry. first error: {}",
            report.failed,
            report.first_error.as_deref().unwrap_or("(none recorded)")
        );
    }
    Ok(())
}

/// The embedder half of `jkb doctor`: whether the model answers, and how much waits for it. Host-only:
/// `jkb serve` calls no model.
fn report_embedder(db: &Db) {
    let embed_status = match embedder().and_then(|e| e.health_check().map_err(Into::into)) {
        Ok(()) => "ok".to_owned(),
        Err(e) => format!("unavailable: {e}"),
    };
    println!("embedder: {embed_status}");
    match embedder().and_then(|e| Ok(Pipeline::new(e).unembedded_count(db)?)) {
        Ok(pending) => println!("items awaiting a vector (missing or stale): {pending}"),
        Err(e) => println!("items awaiting a vector (missing or stale): unknown ({e})"),
    }
}

// ---- small formatting helpers ---------------------------------------------

fn output_line(item: &output::DisplayItem) -> String {
    let ns = item
        .namespace
        .as_ref()
        .map_or(String::new(), |n| format!(" <{n}>"));
    let snip = item
        .snippet
        .as_deref()
        .filter(|s| !s.is_empty())
        .map_or(String::new(), |s| format!(" — {s}"));
    format!("{}{ns}{snip}", item.uid)
}

/// The first line of a body, for a one-line report ([`jkb_core::item::snippet`], the one copy).
fn first_line(content: &str) -> String {
    jkb_core::item::snippet(content, jkb_core::item::SNIPPET_CHARS)
}

/// `jkb staging ready`, in any mode and before any database: exits 1 unless the branch contains the
/// default branch.
///
/// # Errors
/// As [`staging_ready::run`]; `internal` for any other command.
pub(crate) fn staging_ready_cli(command: &Command, json: bool) -> Result<()> {
    let Command::Staging {
        cmd:
            StagingCmd::Ready {
                branch,
                repo,
                clone,
                trust,
                offline,
            },
    } = command
    else {
        anyhow::bail!("internal: staging_ready_cli given another command");
    };
    let base = staging_ready::BaseArgs {
        clone: clone.clone(),
        trust: trust.clone(),
        offline: *offline,
    };
    let code = staging_ready::run(repo.as_deref(), branch, &base, json)?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

/// `jkb staging ls` — the staging branches in this repo and what is landing on each.
///
/// The one read behind both the explorer's branch picker and its In Flight view (design
/// D38.2), so the two cannot disagree about what is live.
pub(crate) fn cmd_staging_ls(kb: &session_cli::Kb<'_>, all: bool, json: bool) -> Result<()> {
    let ctx = repo::repo_ctx()?;
    let rows = staging::collect(kb, &ctx, all)?;

    // Each branch's CI ledger. A daemon without the op leaves it out rather than failing the listing.
    let ci: Vec<Option<jkb_core::staging::CiState>> = rows
        .iter()
        .map(|s| {
            match kb.call(jkb_api::Request::StagingCiState {
                repo: ctx.key.clone(),
                branch: s.branch.clone(),
            }) {
                Ok(jkb_api::Response::StagingCi { state }) => Some(*state),
                _ => None,
            }
        })
        .collect();
    if json {
        let v: Vec<_> = rows
            .iter()
            .zip(&ci)
            .map(|(s, ci)| {
                serde_json::json!({
                    "branch": s.branch,
                    "merged": s.merged,
                    "ahead": s.ahead.count(),
                    "unrelated_history": s.ahead.is_unrelated(),
                    "checkout": s.checkout,
                    "ci": ci.as_ref().map(|c| gate_cli::ci_json(&ctx.root, c)),
                    "tasks": s.tasks.iter().map(|t| serde_json::json!({
                        "uid": t.uid,
                        "title": t.title,
                        "status": t.status,
                        "state": t.state.as_str(),
                        "branch": t.branch,
                        "worktree": t.worktree,
                        "dirty": t.dirty.as_str(),
                        "commits": t.commits.count(),
                        "unrelated_history": t.commits.is_unrelated(),
                        "reviewed": t.reviewed,
                        "review_nss": t.review_nss,
                        "review_waived": t.review_waived,
                        "open_must_fix": t.open_must_fix,
                        "review_ok": t.review_ok,
                        "land_blocked": t.land_blocked,
                        "land_note": t.land_note,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }

    if rows.is_empty() {
        println!("(no staging branches in {})", ctx.key);
        println!("one is created the first time you run `jkb task work <uid>`");
        return Ok(());
    }
    for (s, ci) in rows.iter().zip(&ci) {
        let merged = if s.merged { "  [merged]" } else { "" };
        let ahead = s.ahead.count().map_or_else(
            || "shares no history with trunk".to_owned(),
            |n| format!("{n} commit(s) vs trunk"),
        );
        println!("{}  {ahead} · {} task(s){merged}", s.branch, s.tasks.len());
        for line in ci.iter().flat_map(gate_cli::ci_lines) {
            println!("{line}");
        }
        for t in &s.tasks {
            let mut notes = vec![t.state.as_str().to_owned()];
            match t.commits.count() {
                Some(0) => {}
                Some(n) => notes.push(format!("{n} commit(s)")),
                None => notes.push("shares no history with this branch".to_owned()),
            }
            // Three-valued: an unreadable checkout is not the clean case, and saying nothing
            // about it would leave the row looking landable while `land_blocked` refuses it.
            match t.dirty {
                Fact::Yes => notes.push("uncommitted".to_owned()),
                Fact::Unknown => notes.push("unreadable checkout".to_owned()),
                Fact::No => {}
            }
            if t.open_must_fix > 0 {
                notes.push(format!("{} must-fix open", t.open_must_fix));
            } else if t.reviewed.is_some() && t.review_ok {
                // "reviewed" only when the gate would actually pass on it. A review whose
                // findings never reached the KB leaves `reviewed=` on the task and is refused
                // by the gate, so printing "reviewed" told a terminal user the opposite of
                // what `jkb task land` was about to do.
                notes.push("reviewed".to_owned());
            }
            if t.review_waived.is_some() {
                notes.push("review waived".to_owned());
            }
            println!("    {}  [{}]", truncate(&t.title, 60), notes.join(" · "));
            println!("      {}", t.uid);
            // The verdict itself, not just its symptoms: this is the same string the In
            // Flight tooltip shows, and without it the terminal listing was the one surface
            // that could not say why a landing would be refused.
            if let Some(reason) = &t.land_blocked {
                println!("      cannot land: {reason}");
            }
            if let Some(note) = &t.land_note {
                println!("      note: {note}");
            }
        }
    }
    Ok(())
}

/// Shorten `s` to `n` characters with an ellipsis, for one-line listings.
fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_owned();
    }
    let head: String = s.chars().take(n.saturating_sub(1)).collect();
    format!("{head}…")
}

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

/// A directory inside this checkout, to run git in: the crate's own, named so `dev-scripts.test.sh`
/// case22 can tell it from a read of the repository.
#[cfg(test)]
pub(crate) fn git_checkout() -> std::path::PathBuf {
    manifest_dir()
}

/// An in-memory database that knows repo `t` — its `repos/t` namespace exists, as a mount of it would
/// make — for the tests that add tasks homed in `t`.
#[cfg(test)]
pub(crate) fn known_repo_t_db() -> jkb_core::Db {
    let db = jkb_core::Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
    })
    .unwrap();
    db
}

#[cfg(test)]
mod tests {

    /// Each `task land` switch that skips a check is stated to the daemon as its own field, and an
    /// inline `--gate` as replacing the stored gate; `--keep-worktree` and `--break-lock` state none.
    #[test]
    fn each_land_switch_is_stated_to_the_daemon() {
        use jkb_api::sessions::LandBypass;
        let none = || super::LandFlags {
            gate: None,
            no_gate: false,
            keep_worktree: false,
            no_review: false,
            gate_on_host: false,
            break_lock: false,
        };
        let plain = LandBypass::default();
        assert_eq!(none().bypass(), plain);
        let cases: [(super::LandFlags, LandBypass); 6] = [
            (
                super::LandFlags {
                    no_gate: true,
                    ..none()
                },
                LandBypass {
                    no_gate: true,
                    ..plain
                },
            ),
            (
                super::LandFlags {
                    no_review: true,
                    ..none()
                },
                LandBypass {
                    no_review: true,
                    ..plain
                },
            ),
            (
                super::LandFlags {
                    gate_on_host: true,
                    ..none()
                },
                LandBypass {
                    gate_on_host: true,
                    ..plain
                },
            ),
            (
                super::LandFlags {
                    gate: Some("make check".into()),
                    ..none()
                },
                LandBypass {
                    inline_gate: true,
                    ..plain
                },
            ),
            (
                super::LandFlags {
                    keep_worktree: true,
                    ..none()
                },
                plain,
            ),
            (
                super::LandFlags {
                    break_lock: true,
                    ..none()
                },
                plain,
            ),
        ];
        for (flags, want) in cases {
            assert_eq!(flags.bypass(), want);
        }
    }

    /// The refused-land note says what became of the session on the arm that ran. On the deferred
    /// arm — a session landing itself — the tree is still where it was, and the note used to say
    /// it "has been disposed of".
    #[test]
    fn a_refused_land_note_says_what_became_of_the_session() {
        use super::{kept_status_note, Disposal};
        use crate::archive::{Deferral, Verdict};
        let deferred = Disposal::Deferred(Deferral {
            why: "permission denied".to_owned(),
            verdict: Verdict::Stow,
            unrecorded: None,
        });
        let note = kept_status_note("task:t", "main", "cancelled", "Cancelled.", &deferred);
        assert!(
            note.contains("is still where it was"),
            "deferred arm must say the session is still in place: {note}"
        );
        assert!(!note.contains("disposed of"), "{note}");
        assert!(note
            .starts_with("note: task:t was left `cancelled` — Cancelled. Its commits are on main"));

        let archived = kept_status_note(
            "task:t",
            "main",
            "cancelled",
            "Cancelled.",
            &Disposal::Archived {
                dest: std::path::PathBuf::from("/a"),
                unregistered: None,
            },
        );
        assert!(archived.contains("has been archived"), "{archived}");
        let gone = kept_status_note(
            "task:t",
            "main",
            "cancelled",
            "x",
            &Disposal::AlreadyGone { unregistered: None },
        );
        assert!(gone.contains("already gone"), "{gone}");
        let kept = kept_status_note("task:t", "main", "cancelled", "x", &Disposal::Kept);
        assert!(kept.contains("was kept"), "{kept}");
    }

    /// THE REPORTING RULE, driven for every outcome. Nothing executed it before: the seam stopped
    /// one level lower, at `sweep_with`, so the loop's own discipline — say what CHANGED — was
    /// asserted by no test at all.
    #[test]
    fn the_tick_remembers_a_condition_and_forgets_it_when_it_clears() {
        use crate::transcripts::Sweep;
        let mut last = String::new();

        // A standing failure is remembered by its key, not its sentence: the byte count moves every
        // tick, and comparing whole sentences meant a new line every quarter hour for ever.
        super::report_container_sweep(
            Sweep::Failed("80092 bytes over budget".to_owned()),
            false,
            &mut last,
        );
        let first = last.clone();
        assert!(!first.is_empty(), "a failure must be remembered");
        super::report_container_sweep(
            Sweep::Failed("80674 bytes over budget".to_owned()),
            false,
            &mut last,
        );
        assert_eq!(
            last, first,
            "the same condition with new numbers is one condition"
        );

        // ...and a tick that is fine CLEARS it, or the condition can never be reported again.
        super::report_container_sweep(Sweep::Quiet, false, &mut last);
        assert!(last.is_empty(), "a quiet tick forgets the failure");
        super::report_container_sweep(Sweep::Absent, false, &mut last);
        assert!(last.is_empty());
        super::report_container_sweep(Sweep::Said("archived 7".to_owned()), false, &mut last);
        assert!(
            last.is_empty(),
            "a tick that did something is not a failure"
        );

        // An unreachable daemon is a standing condition too, and shares the arm.
        super::report_container_sweep(
            Sweep::Unreachable("docker did not answer".to_owned()),
            false,
            &mut last,
        );
        assert!(
            !last.is_empty(),
            "an unreachable daemon must be remembered, not swallowed"
        );
    }

    /// The reaper says a standing condition ONCE. The sweep's over-budget sentence carries a byte
    /// count re-derived every run, and a tree is over budget precisely while transcripts are being
    /// created — so comparing whole sentences meant a new line every 15 minutes for ever, in the one
    /// state the "said once" rule was written for.
    #[test]
    fn a_standing_condition_is_one_condition_however_its_numbers_move() {
        let a = "transcript sweep: 80092 deny bytes remain after this sweep, over the 65536 byte budget";
        let b = "transcript sweep: 80674 deny bytes remain after this sweep, over the 65536 byte budget";
        assert_eq!(
            super::standing_key(a),
            super::standing_key(b),
            "the same condition with different numbers is one condition"
        );
        let other = "transcript sweep: 80092 file(s) could not be archived";
        assert_ne!(
            super::standing_key(a),
            super::standing_key(other),
            "a different condition is still a different condition"
        );
        assert!(
            super::standing_key(a).contains('#'),
            "the digits are what is masked"
        );
    }
    /// `jkb serve`'s default token path is refused where the refusal says so, and an explicit one is
    /// the caller's decision. The refusal itself is `jkb_core`'s shared-filesystem rule, measured in
    /// the dev container against the `~/.jkb` bind (FUSE).
    #[test]
    fn a_default_token_on_a_shared_filesystem_is_refused_and_an_explicit_one_is_not() {
        let shared = |p: &std::path::Path| -> jkb_core::Result<()> {
            Err(jkb_core::Error::SharedFilesystem {
                path: p.to_path_buf(),
                kind: "FUSE",
            })
        };
        let local = |_: &std::path::Path| -> jkb_core::Result<()> { Ok(()) };
        let err = super::serve_token_for(None, 7117, false, shared).unwrap_err();
        assert!(format!("{err:#}").contains("--token-file"), "{err:#}");
        assert!(super::serve_token_for(None, 7117, false, local)
            .unwrap()
            .ends_with(".jkb/daemon/7117/token"));
        let err = super::serve_token_for(None, 7117, true, local).unwrap_err();
        assert!(
            format!("{err:#}").contains("dev container"),
            "the container marker refuses on a local filesystem too (a native-Linux bind): {err:#}"
        );
        let err = super::serve_token_for(None, 0, false, local).unwrap_err();
        assert!(format!("{err:#}").contains("port 0"), "{err:#}");
        let given = std::path::PathBuf::from("/x/token");
        assert_eq!(
            super::serve_token_for(Some(given.clone()), 0, true, shared).unwrap(),
            given
        );
    }

    use super::GUIDE;
    use jkb_types::TaskStatus;

    /// The reaper is owed a branch only when there is a RECORD for it to act on.
    ///
    /// Round 8 made `has_branch` three-valued, correctly, and then derived the fate from
    /// `(asked_to_delete, present.is_no())` alone — so an `Unknown` with nothing deferred printed
    /// "branch X will be deleted when `jkb task reap` archives the checkout" about a checkout
    /// that had already been archived. Nothing would ever delete it, and the operator was told
    /// not to.
    ///
    /// Reachable exactly where the three-valued answer is: `cmd_task_abandon` deletes the branch
    /// itself when it is proven present, so the only way to reach the fate undeleted with no
    /// record is git failing to answer — an unreadable `packed-refs`, the state the round-8 test
    /// builds.
    #[test]
    fn a_branch_is_owed_to_the_reaper_only_when_a_record_will_reach_it() {
        use super::{branch_fate, BranchFate};
        use jkb_fsm::Fact;

        for present in [Fact::Yes, Fact::Unknown] {
            assert!(
                branch_fate(true, present, true) == BranchFate::OwedToTheReaper,
                "a deferred tree still holds the branch, and its record carries the plan"
            );
            assert!(
                branch_fate(true, present, false) == BranchFate::Kept,
                "with no record nothing will ever apply the plan, so promising the reaper will \
                 is telling the operator not to do the one thing left to do"
            );
            assert!(
                branch_fate(false, present, true) == BranchFate::Kept,
                "a deletion nobody asked for is not owed to anyone"
            );
        }
        // A proven absence is the only deletion, whatever else is true.
        for deferred in [true, false] {
            assert!(branch_fate(true, Fact::No, deferred) == BranchFate::Deleted);
            assert!(branch_fate(false, Fact::No, deferred) == BranchFate::Absent);
        }
    }

    /// Both `--status` enumerations name every status the CLI accepts.
    ///
    /// Neither agent-facing surface may advertise a verb the binary does not have.
    ///
    /// `jkb guide` is compiled into the binary and `AGENTS.md` sits at the repo root, so a verb
    /// deleted from `clap` leaves both untouched — and an agent following either runs a command
    /// that does not exist. `jkb task base` was deleted with the cut point and stayed in `GUIDE`
    /// for a whole branch; the class is what is closed here, not the instance.
    ///
    /// Checked by asking `clap` itself for the subcommand names, so this cannot drift.
    #[test]
    fn neither_agent_surface_advertises_a_verb_that_was_deleted() {
        use clap::CommandFactory;
        let task = super::Cli::command();
        let task = task
            .get_subcommands()
            .find(|c| c.get_name() == "task")
            .expect("`jkb task` exists");
        let verbs: Vec<&str> = task
            .get_subcommands()
            .map(clap::Command::get_name)
            .collect();
        assert!(verbs.contains(&"why") && verbs.contains(&"pr"), "{verbs:?}");

        let agents = std::fs::read_to_string(crate::repo_file("AGENTS.md"))
            .expect("AGENTS.md sits at the repo root");
        // Matched **anywhere on the line**, not at its start. Anchoring it to the start read
        // every one of `GUIDE`'s bare command lines and none of AGENTS.md's, where the same
        // commands are markdown bullets (`- ` + a backtick) — so half this guard was inert, and
        // inert in exactly the way that looks like a clean result. One surface reporting nothing
        // is indistinguishable from one with nothing to report.
        let mut checked = 0_usize;
        for (surface, text) in [("jkb guide", GUIDE), ("AGENTS.md", agents.as_str())] {
            let mut seen_here = 0_usize;
            for line in text.lines() {
                for (i, _) in line.match_indices("jkb task ") {
                    let rest = &line[i + "jkb task ".len()..];
                    let verb: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                        .collect();
                    // Placeholders and prose (`jkb task <uid>`, `jkb task ...`) carry no verb.
                    // A verb has to be the whole token, so `jkb task work-tree` is not read as
                    // `work`; anything else is skipped rather than guessed at.
                    if verb.is_empty()
                        || !rest[verb.len()..]
                            .chars()
                            .next()
                            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
                    {
                        continue;
                    }
                    seen_here += 1;
                    assert!(
                        verbs.contains(&verb.as_str()),
                        "{surface} advertises `jkb task {verb}`, which the binary does not have"
                    );
                }
            }
            // A surface this found no verb in is a surface this did not check, which is the
            // failure the anchoring bug produced silently for a whole branch.
            assert!(
                seen_here > 0,
                "{surface} yielded no `jkb task <verb>` to check"
            );
            checked += seen_here;
        }
        assert!(checked > 20, "only {checked} verb mentions were checked");
    }

    /// `GUIDE` declares `AGENTS.md` its mirror and nothing held the two in step: both omitted
    /// `cancelled`, while AGENTS.md's own landing section tells you to set exactly that to clear
    /// a must-fix and land. The set comes from `TaskStatus::ALL`, generated with the enum, so
    /// adding a status fails here rather than shipping a verb an agent never learns about.
    #[test]
    fn both_status_enumerations_name_every_status_the_cli_accepts() {
        let agents = std::fs::read_to_string(crate::repo_file("AGENTS.md"))
            .expect("AGENTS.md sits at the repo root");
        for (surface, text) in [("jkb guide", GUIDE), ("AGENTS.md", agents.as_str())] {
            // Anchored on the verb, not on `--status`: `jkb find --status S` is a different line
            // in both files and matching it first would make this test pass against nothing.
            let line = text
                .lines()
                .find(|l| l.contains("task set <uid> --status"))
                .unwrap_or_else(|| panic!("{surface} has no `task set <uid> --status` line"));
            for status in TaskStatus::ALL {
                assert!(
                    line.contains(status.as_str()),
                    "{surface} omits `{}` from `{line}`, so an agent reading it never learns \
                     that the status exists",
                    status.as_str()
                );
            }
        }
    }
}

#[cfg(test)]
mod sweep_tests {
    use std::sync::Arc;

    use jkb_core::item::{self, NewItem};
    use jkb_types::{Embedder, Result as TypesResult};

    /// A dim-16 offline embedder, as `tests/e2e.rs` uses: only the table's dimension matters here.
    struct Fake {
        model: String,
    }

    fn fake() -> Fake {
        Fake {
            model: "fake".to_owned(),
        }
    }

    impl Embedder for Fake {
        fn model(&self) -> &str {
            &self.model
        }
        fn dim(&self) -> usize {
            16
        }
        fn embed(&self, _text: &str) -> TypesResult<Vec<f32>> {
            Ok(vec![0.25; 16])
        }
        fn health_check(&self) -> TypesResult<()> {
            Ok(())
        }
        fn resolved_version(&self) -> TypesResult<Option<String>> {
            Ok(Some("fake".to_owned()))
        }
    }

    fn note(uid: &str) -> NewItem {
        NewItem {
            uid: uid.to_owned(),
            kind: "note".to_owned(),
            content: Some(uid.to_owned()),
            content_hash: None,
            mime: None,
        }
    }

    /// A store restored from a partial copy: a vector row for id 50 with no item and no changelog
    /// entry behind it, and a sequence below it. The sweep removes the orphan AND raises the
    /// sequence past its id — read before the orphan was dropped — so id 50 is never handed out.
    #[test]
    fn the_sweep_raises_the_sequence_past_an_orphan_vectors_id() {
        let db = jkb_core::Db::open_in_memory_with(&[jkb_index::register], jkb_core::EXTENSIONS)
            .unwrap();
        db.write_txn_with::<_, anyhow::Error, _>("t", |c, m| {
            let vector = jkb_index::VectorIndexer::new(Arc::new(fake()));
            vector.ensure_ready(c)?;
            let id = item::upsert(c, m, &note("n:live"))?;
            vector.upsert_vector(c, id, 0, &fake().embed("live")?)?;
            // The partial copy, in raw test SQL: no supported path writes either.
            let bytes: Vec<u8> = [0.5f32; 16].iter().flat_map(|f| f.to_le_bytes()).collect();
            c.execute(
                "INSERT INTO vec_items_16 (item_id, embedding) VALUES (50, ?1)",
                [bytes],
            )?;
            c.execute(
                "UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'items'",
                [id.get()],
            )?;
            Ok(())
        })
        .unwrap();

        let swept = super::sweep_stale(&db).unwrap();
        assert_eq!(swept.stale.vectors, 1, "the orphan was not swept");
        let raise = swept.sequence.expect("the sequence was not raised");
        assert_eq!(raise.to, 50);

        let next = db
            .write_txn("t", |c, m| item::upsert(c, m, &note("n:after")))
            .unwrap();
        assert!(next.get() > 50, "id {} reissued an orphan's id", next.get());
        assert_eq!(
            super::sweep_stale(&db).unwrap().sequence,
            None,
            "idempotent"
        );
    }
}
