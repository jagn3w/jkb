//! `jkb serve`: [`jkb_api`] operations over HTTP/1.1.
//!
//! ```text
//! GET  /v1/hello                → {"protocol","schema_version","supported_schema","ops"}
//! POST /v1/op[?wait_ms=N]       → a jkb_api::Response, or a jkb_api::ApiError with a 4xx/5xx status
//! POST /v1/op/keyed             → the same, for a request carrying an Idempotency-Key (required)
//! ```
//!
//! All require `Authorization: Bearer <token>`. On `/v1/op/keyed` a repeat of a key by the same
//! caller is answered with the first one's answer rather than run again ([`crate::idempotency`]; keys
//! live in memory, so a restart forgets them); `/v1/op` ignores the header. `wait_ms` applies to `mq.poll` only (any other op
//! ignores it): an empty answer is held until a message arrives or the wait (capped) runs out — woken
//! at once by a send this daemon served, and at worst every 250 ms for one another process wrote
//! (the host CLI opens the database directly). At most one long-poll per group is held at a time; a
//! second is refused `busy`.
//!
//! **Before authentication nothing is bounded by the token**, so the transport is: at most
//! [`ServeConfig::max_connections`] open connections (one past that is closed on accept), request
//! headers within [`ServeConfig::read_timeout`] — idle keep-alive connections included, since hyper
//! runs that timer for every head it waits on — a body within the same timeout, and a connection
//! that has not presented the token within that timeout is closed whatever it is doing (a client
//! that pipelines requests and never reads the answers stops hyper's header timer). A refusal before
//! authentication also closes its connection.

use std::collections::HashSet;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use jkb_api::rbac::Caller;
use jkb_api::{ApiError, Backend as _, ErrorCode, LocalBackend, ReadLane, Request, Response};
use jkb_core::Db;
use serde_json::json;
use tokio::sync::{watch, Notify, Semaphore};

use crate::idempotency::{Begin, Key, Peek, Running, Store};
pub use crate::telemetry::{slow_sql_threshold, SLOW_SQL_DEFAULT_MS};
use crate::telemetry::{OpsLog, Trace, Watchdog};
use crate::token;

/// How a daemon is configured.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// Where to listen. An unspecified address (`0.0.0.0`, `::`) is refused.
    pub addr: SocketAddr,
    /// Where the bearer token is written.
    pub token_path: PathBuf,
    /// Largest accepted request body.
    pub max_body_bytes: usize,
    /// Concurrent operations, excluding long-polls.
    pub max_ops: usize,
    /// Concurrent long-polls — a separate budget, so subscribers cannot starve a hook's request.
    pub max_polls: usize,
    /// Concurrent `ingest.text` requests — a fourth budget, in place of an op permit as a read's is. One
    /// capture of a body at the cap holds the single writer for about half a second (measured by the
    /// stage-6.3 review with a loopback test, release build, Linux dev container: a ~1 MiB ingest 457 ms,
    /// a topic create issued during it waiting up to 472 ms; with two in flight, up to 841 ms), and the
    /// notification hook's writes have 1 s. So one at a time: two left a hook write most of its deadline.
    pub max_ingests: usize,
    /// Concurrent read-set requests (`Request::is_agent_read`) — a third budget. The reads run one at a time
    /// on the reader connection, so a burst of them otherwise held every op permit while queued and a
    /// hook's write was refused `busy`.
    pub max_reads: usize,
    /// Concurrent reads on EACH heavy lane (`Request::read_lane` is `Summary`, `Board`, `History` or
    /// `Designs`: `session.summary`, `task.board`, `timeline.*` and `trace.*`, and `design.list` with
    /// `review`) — each lane's own budget, in place
    /// of a read permit. A lane's reads run one at a time on its connection, so a burst of a polling
    /// client's summaries is refused `busy` past this rather than using up the agent reads' permits or
    /// another heavy lane's: with one budget shared, four queued summaries refused the board.
    pub max_lane_reads: usize,
    /// How long one op on each read lane may run, counted from dispatch, before its read is stopped
    /// and answered `read_timeout` ([`jkb_api::TimeBudgets`]). [`jkb_api::TimeBudgets::SERVE`] unless
    /// a test sets another.
    pub time_budgets: jkb_api::TimeBudgets,
    /// About how many bytes of JSON one read may answer with ([`jkb_api::kb::Budget`]); past it the
    /// answer is cut short and marked `truncated`.
    pub read_budget_bytes: usize,
    /// Longest a long-poll is held.
    pub max_wait: Duration,
    /// How often a long-poll re-checks for a message written by another process (the host CLI
    /// opens the database directly, so this daemon hears about only its own sends).
    pub poll_floor: Duration,
    /// Open connections, authenticated or not. One past this is closed as soon as it is accepted.
    pub max_connections: usize,
    /// How long a client may take to send a request's headers, or its body, or to authenticate a new
    /// connection — and how long an idle keep-alive connection is kept.
    pub read_timeout: Duration,
    /// How often a daemon whose database could not be opened tries again, on a request.
    pub reopen_every: Duration,
    /// How long a response write may make no progress before its connection is closed. A response
    /// body keeps the permit its request ran under until it is written ([`Held`]), and hyper has no
    /// write timeout of its own — so without this a client that stopped reading kept a permit until
    /// the daemon restarted, and enough of them refused the notification hook's every request.
    pub write_stall: Duration,
    /// How long the answer to a request that carried an `Idempotency-Key` is kept for a resend of it
    /// ([`crate::idempotency`]).
    pub idempotency_ttl: Duration,
    /// How many keyed requests are remembered at most; past it the oldest answers go first.
    pub idempotency_entries: usize,
    /// How many bytes of keyed answers are kept at most; past it the oldest go first.
    pub idempotency_bytes: usize,
    /// The largest answer recorded for a resend. A larger one is served, and its key recorded as done
    /// with no answer: a resend is told `unavailable`, "the op ran", rather than the store holding an
    /// answer of up to a read's whole budget.
    pub idempotency_max_answer: usize,
    /// Longest a resend waits for its original, still running, to answer. Its client's own deadline
    /// is usually shorter; this bounds a waiter whose client went away unnoticed.
    pub duplicate_wait: Duration,
    /// The host's CI poller, installed on every backend this daemon builds: `jkb serve` gives one,
    /// a test daemon none.
    pub ci_poll: Option<jkb_api::ci_poll::CiPollHook>,
    /// The host's landing scanner, installed on every backend this daemon builds: `jkb serve` gives
    /// one, a test daemon none (and then refuses `staging.land` of a repository switched on).
    pub land_scan: Option<jkb_api::scrub::LandScanHook>,
    /// Where each op's line goes ([`crate::telemetry`]): its arrival, name, outcome and timings, and
    /// the watchdog's lines too. `None` (the default) keeps no op log; `jkb serve` names
    /// `~/.jkb/logs/serve-ops.log`.
    pub ops_log: Option<crate::log::LogFile>,
    /// About how large the op log grows before it is rolled over to `<name>.1`.
    pub ops_log_cap: u64,
    /// How long one job may hold the writer (or the reader) before the watchdog logs it.
    pub stall_after: Duration,
    /// How often the watchdog looks.
    pub watch_every: Duration,
    /// A statement on any of the daemon's connections that runs longer than this is written to the op
    /// log as a `slow_sql` line ([`crate::telemetry`]): the op, the time, the prepared text without
    /// its values. `None` (the default, as for a test daemon) writes none, as does a daemon with no op
    /// log. `jkb serve` reads it from `JKB_SLOW_SQL_MS` ([`slow_sql_threshold`]: 250 ms unless set).
    pub slow_sql: Option<Duration>,
    /// The root of the check-result drops this daemon collects from `<it>/<its port>`
    /// ([`crate::check_drops`]). `None` (the default, as for a test daemon) collects none; `jkb
    /// serve` names [`jkb_core::check_run::results_root`].
    pub check_drops: Option<PathBuf>,
    /// How often the collector rescans, sweeps and retries a missing directory.
    pub check_drops_tick: Duration,
}

impl ServeConfig {
    /// The defaults for `addr` and `token_path`.
    #[must_use]
    pub const fn new(addr: SocketAddr, token_path: PathBuf) -> Self {
        Self {
            addr,
            token_path,
            max_body_bytes: crate::MAX_BODY_BYTES,
            max_ops: 64,
            max_polls: 32,
            max_reads: 16,
            max_lane_reads: 4,
            time_budgets: jkb_api::TimeBudgets::SERVE,
            max_ingests: 1,
            read_budget_bytes: 16 * 1024 * 1024,
            max_wait: Duration::from_secs(30),
            poll_floor: Duration::from_millis(250),
            max_connections: 256,
            read_timeout: Duration::from_secs(10),
            reopen_every: Duration::from_secs(5),
            write_stall: Duration::from_secs(10),
            idempotency_ttl: Duration::from_mins(10),
            idempotency_entries: 4096,
            idempotency_bytes: 64 * 1024 * 1024,
            idempotency_max_answer: 1024 * 1024,
            duplicate_wait: Duration::from_mins(1),
            ci_poll: None,
            land_scan: None,
            ops_log: None,
            ops_log_cap: 8 * 1024 * 1024,
            stall_after: Duration::from_secs(5),
            watch_every: Duration::from_millis(250),
            slow_sql: None,
            check_drops: None,
            check_drops_tick: Duration::from_mins(1),
        }
    }
}

/// Why the daemon could not start.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// `0.0.0.0` / `::` would expose the knowledge base beyond this machine.
    #[error(
        "refusing to listen on {0}: an unspecified address exposes the knowledge base on every \
         interface; name the one address to bind"
    )]
    Unspecified(SocketAddr),
    /// Another process holds the address. Named apart from [`ServeError::Io`] because the cause is
    /// outside jkb and the bare OS message sends nobody to it: measured on the Mac (2026-09-14), a
    /// VS Code window attached to the dev container forwarded the container's port 7117 to the
    /// host's loopback, and `com.jkb.serve` crash-looped on "Address already in use" for as long as
    /// the window stayed open.
    #[error(
        "{0} is already in use by another process, so jkb serve cannot listen there. Find it with \
         `lsof -nP -iTCP:{port} -sTCP:LISTEN`; a VS Code window forwarding the dev container's port \
         {port} to this host is one measured cause (stop forwarding it in the Ports view)",
        port = .0.port()
    )]
    AddrInUse(SocketAddr),
    /// Binding or runtime setup failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The token could not be written.
    #[error(transparent)]
    Token(#[from] token::TokenError),
}

/// A running daemon. [`Handle::shutdown`] stops it and waits; dropping the handle stops it too,
/// without waiting for the server thread.
pub struct Handle {
    /// The address actually bound (useful with port 0).
    pub addr: SocketAddr,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    idem: Option<Arc<Mutex<Store<Answer>>>>,
    waiting: Option<Arc<AtomicUsize>>,
    /// The ingest budget and its size, for [`Handle::ingests_running`].
    ingests: Option<(Arc<Semaphore>, usize)>,
    /// The agent-read permits and their count, for [`Handle::reads_running`].
    reads: Option<(Arc<Semaphore>, usize)>,
    /// The daemon's state, for [`Handle::read_lanes`].
    state: Weak<State>,
}

/// The connections a daemon's read lanes are served on ([`Handle::read_lanes`]).
pub struct ReadLanes {
    /// The agent reads' (`jkb_api::ReadLane::Agent`).
    pub agent: Db,
    /// The summary lane's (`jkb_api::ReadLane::Summary`).
    pub summary: Db,
    /// The board lane's (`jkb_api::ReadLane::Board`).
    pub board: Db,
    /// The history lane's (`jkb_api::ReadLane::History`).
    pub history: Db,
    /// The designs lane's (`jkb_api::ReadLane::Designs`).
    pub designs: Db,
    /// Admission's: the grants, a token's principal, the schema version.
    pub control: Db,
}

impl Handle {
    /// Stop accepting, and wait for the server thread to end.
    ///
    /// # Errors
    /// What the server thread panicked with, if it did.
    pub fn shutdown(mut self) -> Result<(), String> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.join_thread()
    }

    /// Block until the server thread ends (it ends only on [`Handle::shutdown`] from elsewhere, or a
    /// fatal runtime error).
    ///
    /// # Errors
    /// What the server thread panicked with, if it did.
    pub fn join(mut self) -> Result<(), String> {
        self.join_thread()
    }

    /// How many keyed requests are running now ([`crate::idempotency`]) — for tests that must order
    /// a resend after its original by what the daemon has seen, not by a sleep.
    #[must_use]
    pub fn keyed_in_progress(&self) -> usize {
        self.idem
            .as_ref()
            .and_then(|idem| idem.lock().ok().map(|idem| idem.in_progress()))
            .unwrap_or(0)
    }

    /// How many resends are waiting on their original now — for tests, as
    /// [`Handle::keyed_in_progress`].
    #[must_use]
    pub fn keyed_waiting(&self) -> usize {
        self.waiting
            .as_ref()
            .map_or(0, |waiting| waiting.load(Ordering::SeqCst))
    }

    /// How many `ingest.text` requests hold an ingest permit now — for tests, as
    /// [`Handle::keyed_in_progress`].
    #[must_use]
    pub fn ingests_running(&self) -> usize {
        self.ingests
            .as_ref()
            .map_or(0, |(budget, size)| size - budget.available_permits())
    }

    /// How many agent-read permits are held now ([`ServeConfig::max_reads`]) — by a read still
    /// running or by an answer not yet written — for tests, as [`Handle::keyed_in_progress`].
    #[must_use]
    pub fn reads_running(&self) -> usize {
        self.reads
            .as_ref()
            .map_or(0, |(budget, size)| size - budget.available_permits())
    }

    /// The connections the read lanes are served on now, or `None` while the database is not open —
    /// for tests that hold one lane and show what does not wait on it, as
    /// [`Handle::keyed_in_progress`].
    #[must_use]
    pub fn read_lanes(&self) -> Option<ReadLanes> {
        let state = self.state.upgrade()?;
        let serving = state.serving.lock().ok()?;
        match &*serving {
            Serving::Ready(backend, _) => Some(ReadLanes {
                agent: backend.reads().clone(),
                summary: backend.lane(ReadLane::Summary).clone(),
                board: backend.lane(ReadLane::Board).clone(),
                history: backend.lane(ReadLane::History).clone(),
                designs: backend.lane(ReadLane::Designs).clone(),
                control: backend.control().clone(),
            }),
            Serving::Failed { .. } => None,
        }
    }

    /// Whether the server thread has ended. Nothing but [`Handle::shutdown`] asks it to, so while
    /// this handle is held, an ended thread is a daemon that stopped serving on its own.
    #[must_use]
    pub fn has_ended(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }

    fn join_thread(&mut self) -> Result<(), String> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        thread
            .join()
            .map_err(|panic| crate::log::panic_text(panic.as_ref()))
    }
}

/// Opens the database, for a daemon that starts, or keeps trying to start, without one.
pub type Opener = Box<dyn Fn() -> Result<Db, ApiError> + Send + Sync>;

enum Serving {
    /// Boxed: the backend is several handles large, and a failed open's state is one error.
    Ready(Box<LocalBackend>, Db),
    /// The last open failed, `at` then; every request gets `why` until a retry succeeds.
    Failed {
        why: ApiError,
        at: std::time::Instant,
    },
}

struct State {
    serving: Mutex<Serving>,
    /// `None` for a daemon handed an open database, which has nothing to retry.
    opener: Option<Opener>,
    /// One re-open at a time — held by the blocking open itself, so a cancelled request cannot let a
    /// second open start beside it.
    opening: Arc<tokio::sync::Mutex<()>>,
    reopen_every: Duration,
    token: String,
    ops: Arc<Semaphore>,
    polls: Arc<Semaphore>,
    reads: Arc<Semaphore>,
    /// Each heavy lane's permits ([`ServeConfig::max_lane_reads`]), in [`ReadLane`]'s order past the
    /// agent's: summary, board, history, designs.
    lane_reads: [Arc<Semaphore>; 4],
    /// Each read lane's time budget, for a backend built on a re-open.
    time_budgets: jkb_api::TimeBudgets,
    ingests: Arc<Semaphore>,
    read_budget_bytes: usize,
    /// The host's CI poller and landing scanner, for a backend built on a re-open.
    hooks: Hooks,
    /// The `(topic, group)` pairs with a long-poll held right now.
    polling: Mutex<HashSet<(String, String)>>,
    sent: Notify,
    max_body: usize,
    max_wait: Duration,
    poll_floor: Duration,
    read_timeout: Duration,
    /// The harness tickets this daemon minted (D52.9) — in memory, shared by every request's backend,
    /// and kept across a database re-open.
    tickets: jkb_api::rbac::SharedTickets,
    /// The CI watch credentials `ci.watch` minted through this daemon — in memory like the tickets,
    /// and shared by every request's backend.
    watch_credentials: jkb_api::rbac::SharedWatchCredentials,
    /// Which bearer tokens name a live grant, for authenticating before the body is read.
    grants: Mutex<GrantCache>,
    /// The keyed requests' answers, for a resend ([`crate::idempotency`]).
    idem: Arc<Mutex<Store<Answer>>>,
    /// How many resends are waiting on their original ([`Handle::keyed_waiting`]).
    waiting: Arc<AtomicUsize>,
    max_recorded_answer: usize,
    duplicate_wait: Duration,
    /// The op log, when one is kept ([`ServeConfig::ops_log`]).
    ops_log: Option<OpsLog>,
    /// [`ServeConfig::slow_sql`], for the backend a re-open builds.
    slow_sql: Option<Duration>,
}

/// The live grants' token hashes, so a bearer that is neither the root token nor a ticket is
/// recognized without a database read per request (D52.3). A hit is only admission: every call
/// resolves its principal from the database again, so a revocation is never served stale — and a
/// call refused `Unauthorized` evicts its hash and closes the connection, so a revoked holder cannot
/// keep riding the cache past the read timeout and the op permits. A grant this daemon serves lets the
/// next miss refresh at once. A miss refreshes it at most once per [`GRANT_REFRESH`] — claimed under the
/// lock, so a burst of misses costs **one** read, on the reader connection rather than ahead of the
/// hooks' writes; the misses that arrive during it are answered as misses. A grant the host CLI wrote
/// directly may wait out one interval.
#[derive(Default)]
struct GrantCache {
    hashes: HashSet<String>,
    refreshed: Option<std::time::Instant>,
}

/// How often a miss may re-read the grants.
const GRANT_REFRESH: Duration = Duration::from_secs(1);

/// Bind, write a fresh token, and serve on a background thread.
///
/// The token is written only after the bind succeeds, so a client that finds a new token finds a
/// daemon behind it.
///
/// # Errors
/// [`ServeError::Unspecified`] for `0.0.0.0`/`::`, [`ServeError::AddrInUse`] when another process
/// holds the address, another I/O error binding, or a token write failure.
pub fn spawn(db: Db, cfg: &ServeConfig) -> Result<Handle, ServeError> {
    start(Source::Db(db), Listen::Addr(cfg.addr), cfg)
}

/// Like [`spawn`], serving on `listener`, a socket the caller has already bound; `cfg.addr` is
/// ignored. A caller that keeps a [`std::net::TcpListener::try_clone`] of `listener` holds the port
/// across [`Handle::shutdown`] and a later `spawn_listening` on another clone: the socket is never
/// closed, so no other process can take the port in between, and a connection that arrives between
/// the two daemons waits in the backlog for the second.
///
/// # Errors
/// [`ServeError::Unspecified`] when `listener` is bound to `0.0.0.0`/`::` (the refusal [`spawn`]
/// applies), an I/O error reading its address or handing it to the runtime, or a token write
/// failure.
pub fn spawn_listening(
    db: Db,
    listener: std::net::TcpListener,
    cfg: &ServeConfig,
) -> Result<Handle, ServeError> {
    start(Source::Db(db), Listen::Held(listener), cfg)
}

/// Like [`spawn`], opening the database with `open` — and serving even when that fails. Exiting
/// would put a supervisor into a restart loop and leave clients with `unavailable` and no reason.
/// Instead every request is answered with the open's error (`schema_newer` for a database a newer
/// jkb migrated), and the open is tried again on a request at most every
/// [`ServeConfig::reopen_every`] — so a failure that passes (a lock held past the busy timeout during
/// a long write, say) ends without anyone restarting the daemon. Not every failure is retried: the
/// token must still be writable at start, and `open` decides what counts as the database (the CLI's
/// creates a missing one).
///
/// # Errors
/// As [`spawn`]; a failed open is not one.
pub fn spawn_opening(open: Opener, cfg: &ServeConfig) -> Result<Handle, ServeError> {
    start(Source::Opener(open), Listen::Addr(cfg.addr), cfg)
}

/// Where the daemon listens.
enum Listen {
    /// Bind this address ([`spawn`], [`spawn_opening`]).
    Addr(SocketAddr),
    /// Serve on a socket the caller already bound ([`spawn_listening`]).
    Held(std::net::TcpListener),
}

impl Listen {
    /// [`ServeError::Unspecified`] for `0.0.0.0`/`::`, whether it is the address to bind or the one
    /// a held socket is bound to: a held socket cannot expose more than a bound one.
    fn refuse_unspecified(&self) -> Result<(), ServeError> {
        let asked = match self {
            Self::Addr(addr) => *addr,
            Self::Held(held) => held.local_addr()?,
        };
        if asked.ip().is_unspecified() {
            return Err(ServeError::Unspecified(asked));
        }
        Ok(())
    }
}

/// Where the database being served comes from.
enum Source {
    /// Already open ([`spawn`]).
    Db(Db),
    /// Opened by the daemon, and re-opened while that fails ([`spawn_opening`]).
    Opener(Opener),
}

/// Where a client's task writes may have this host's sync write files: `$HOME/`[`crate::CLIENT_FILE_ROOT`],
/// the one host directory the dev container binds. No `$HOME` leaves no root, which refuses every
/// file-backed write.
fn client_file_roots() -> jkb_api::tasks::FileRoots {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let roots = jkb_api::tasks::FileRoots::new(
        home.iter()
            .map(|home| home.join(crate::CLIENT_FILE_ROOT))
            .collect(),
    );
    match home {
        Some(home) => roots.with_home(home),
        None => roots,
    }
}

/// The backend serving `db`: every read's answer bounded to `read_budget_bytes`, and the read set on a
/// connection of its own
/// ([`LocalBackend::with_reader`]), so a client's long read does not hold up the writes behind it — a
/// notification hook's among them — with each heavy lane and admission on connections of their own
/// ([`LocalBackend::with_lane`], [`LocalBackend::with_control`]), and every read op stopped past its
/// lane's time budget ([`LocalBackend::with_time_budgets`]). A reader that will not open costs that
/// separation, not the daemon.
///
/// With `slow_sql` (the op log and a threshold), every one of those connections — the writer and
/// each reader — writes a `slow_sql` line for a statement that runs past the threshold.
fn backend_for(
    db: &Db,
    read_budget_bytes: usize,
    time_budgets: jkb_api::TimeBudgets,
    hooks: &Hooks,
    slow_sql: Option<(&OpsLog, Duration)>,
) -> LocalBackend {
    let watch = |lane: &Db| {
        if let Some((log, after)) = slow_sql {
            crate::telemetry::watch_slow_sql(lane, after, log);
        }
    };
    watch(db);
    let mut backend = LocalBackend::new(db.clone())
        .with_actor("serve")
        .with_read_budget(read_budget_bytes)
        .with_time_budgets(time_budgets)
        .with_file_roots(client_file_roots());
    if let Some(hook) = &hooks.ci_poll {
        hook.0.attach(db);
        backend = backend.with_ci_poll(hook.clone());
    }
    if let Some(hook) = &hooks.land_scan {
        backend = backend.with_land_scan(hook.clone());
    }
    // Six read-only connections, each with its own thread: the agent reads, one per heavy kind of
    // whole-picture read (`ReadLane::Summary`, `Board`, `History`, `Designs`), and the daemon's own admission
    // reads (the grants, a token's principal, the schema version), so no read queues behind a long one
    // of another kind. Measured 2026-12-24 (`serve-ops.log`): with one reader, `session.summary` held
    // it 9-28 s under a land run's load, and every fresh role token's first call timed out behind it in
    // its grant read; on one shared batch connection, a 22 s summary then held up the board and the
    // timelines (2026-12-25). Measured on a 370 MB WAL database, a cheap read on its own connection
    // stayed under 5 ms while eight heavy readers ran on others: queueing on one connection is the
    // stall, and a connection per kind removes it. It does not add disk bandwidth or page cache, so a
    // heavy read still slows others' IO; the time budget bounds that. Each costs a thread and a page
    // cache (about 2 MB).
    let reader = |lane: &str| {
        db.reader()
            .map_err(|e| {
                crate::log::err(&format!(
                    "jkb serve: the {lane} reads share another connection, which a long read holds \
                     up: {e}"
                ));
            })
            .ok()
    };
    if let Some(r) = reader("agent") {
        watch(&r);
        backend = backend.with_reader(r);
    }
    for lane in ReadLane::ALL.into_iter().filter(|l| l.is_heavy()) {
        if let Some(r) = reader(lane.name()) {
            watch(&r);
            backend = backend.with_lane(lane, r);
        }
    }
    if let Some(r) = reader("control") {
        watch(&r);
        backend = backend.with_control(r);
    }
    backend
}

/// The host's hooks [`backend_for`] installs on every backend: the CI poller and the landing scanner.
#[derive(Clone, Default)]
struct Hooks {
    ci_poll: Option<jkb_api::ci_poll::CiPollHook>,
    land_scan: Option<jkb_api::scrub::LandScanHook>,
}

impl Hooks {
    fn of(cfg: &ServeConfig) -> Self {
        Self {
            ci_poll: cfg.ci_poll.clone(),
            land_scan: cfg.land_scan.clone(),
        }
    }
}

/// The op log and threshold [`backend_for`] installs the `slow_sql` line with: both, or none.
fn slow_sql(log: Option<&OpsLog>, after: Option<Duration>) -> Option<(&OpsLog, Duration)> {
    log.zip(after)
}

/// The first open for [`Source::Opener`]: a failure is served, not returned.
fn first_open(
    open: &Opener,
    read_budget_bytes: usize,
    time_budgets: jkb_api::TimeBudgets,
    hooks: &Hooks,
    slow_sql: Option<(&OpsLog, Duration)>,
) -> Serving {
    match open() {
        Ok(db) => Serving::Ready(
            Box::new(backend_for(
                &db,
                read_budget_bytes,
                time_budgets,
                hooks,
                slow_sql,
            )),
            db,
        ),
        Err(why) => {
            crate::log::err(&format!("jkb serve: {}; retrying on requests", why.message));
            Serving::Failed {
                why,
                at: std::time::Instant::now(),
            }
        }
    }
}

/// Raise this process's soft descriptor limit toward its hard one (launchd's default soft limit is
/// 256), and return how many connections that leaves room for beside the database's own files.
fn connection_budget(wanted: usize) -> usize {
    use rustix::process::{getrlimit, setrlimit, Resource};
    const RESERVE: u64 = 64;
    let mut limit = getrlimit(Resource::Nofile);
    let target = limit.maximum.map_or(4096, |hard| hard.min(4096));
    if limit.current.is_some_and(|soft| soft < target) {
        limit.current = Some(target);
        let _ = setrlimit(Resource::Nofile, limit);
    }
    let soft = getrlimit(Resource::Nofile).current.unwrap_or(u64::MAX);
    let room = usize::try_from(soft.saturating_sub(RESERVE)).unwrap_or(usize::MAX);
    wanted.min(room.max(8))
}

/// Whether an accept failure is the process running out of something, which every accept will hit
/// until something is released — rather than one connection's own failure (a peer that reset before
/// it was accepted), after which the next accept may well succeed.
fn out_of_resources(e: &std::io::Error) -> bool {
    use rustix::io::Errno;
    matches!(
        Errno::from_io_error(e),
        Some(Errno::MFILE | Errno::NFILE | Errno::NOBUFS | Errno::NOMEM)
    )
}

/// What a daemon starts serving with, the opener it keeps for a re-open, and its op log (opened
/// first, so the backend's connections can write their `slow_sql` lines to it).
fn initial(source: Source, cfg: &ServeConfig) -> (Serving, Option<Opener>, Option<OpsLog>) {
    let hook = &Hooks::of(cfg);
    let ops_log = open_ops_log(cfg);
    let slow = slow_sql(ops_log.as_ref(), cfg.slow_sql);
    let (serving, opener) = match source {
        Source::Db(db) => (
            Serving::Ready(
                Box::new(backend_for(
                    &db,
                    cfg.read_budget_bytes,
                    cfg.time_budgets,
                    hook,
                    slow,
                )),
                db,
            ),
            None,
        ),
        Source::Opener(open) => (
            first_open(&open, cfg.read_budget_bytes, cfg.time_budgets, hook, slow),
            Some(open),
        ),
    };
    (serving, opener, ops_log)
}

/// Listen as `listen` says on `runtime`: the listener, and the address it holds (a port 0
/// resolved).
fn bind(
    runtime: &tokio::runtime::Runtime,
    listen: Listen,
) -> Result<(tokio::net::TcpListener, SocketAddr), ServeError> {
    let listener = match listen {
        Listen::Addr(addr) => runtime
            .block_on(tokio::net::TcpListener::bind(addr))
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::AddrInUse => ServeError::AddrInUse(addr),
                _ => ServeError::Io(e),
            })?,
        Listen::Held(held) => {
            held.set_nonblocking(true)?;
            // `from_std` registers the socket with the runtime's reactor, so it must run inside it.
            runtime.block_on(async { tokio::net::TcpListener::from_std(held) })?
        }
    };
    let bound = listener.local_addr()?;
    Ok((listener, bound))
}

/// Bind, then open, then write the token. The database is opened only once the port is held: a
/// daemon that cannot listen (another process on the port, restarted by its supervisor for as long
/// as that lasts) must not open and migrate the database on every attempt, nor log a "retrying on
/// requests" it will never serve.
fn start(source: Source, listen: Listen, cfg: &ServeConfig) -> Result<Handle, ServeError> {
    listen.refuse_unspecified()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("jkb-serve")
        .build()?;
    let (listener, addr) = bind(&runtime, listen)?;
    let (serving, opener, ops_log) = initial(source, cfg);
    let token = token::mint()?;
    token::write(&cfg.token_path, &token)?;
    let idem = Arc::new(Mutex::new(Store::new(
        cfg.idempotency_ttl,
        cfg.idempotency_entries,
        cfg.idempotency_bytes,
    )));
    let waiting = Arc::new(AtomicUsize::new(0));
    let ingests = Arc::new(Semaphore::new(cfg.max_ingests));
    let reads = Arc::new(Semaphore::new(cfg.max_reads));
    let state = Arc::new(State {
        serving: Mutex::new(serving),
        opener,
        opening: Arc::new(tokio::sync::Mutex::new(())),
        reopen_every: cfg.reopen_every,
        token,
        ops: Arc::new(Semaphore::new(cfg.max_ops)),
        polls: Arc::new(Semaphore::new(cfg.max_polls)),
        reads: Arc::clone(&reads),
        lane_reads: [(); 4].map(|()| Arc::new(Semaphore::new(cfg.max_lane_reads))),
        time_budgets: cfg.time_budgets,
        ingests: Arc::clone(&ingests),
        read_budget_bytes: cfg.read_budget_bytes,
        hooks: Hooks::of(cfg),
        polling: Mutex::new(HashSet::new()),
        sent: Notify::new(),
        max_body: cfg.max_body_bytes,
        max_wait: cfg.max_wait,
        poll_floor: cfg.poll_floor,
        read_timeout: cfg.read_timeout,
        tickets: Arc::default(),
        watch_credentials: Arc::default(),
        grants: Mutex::default(),
        idem: Arc::clone(&idem),
        waiting: Arc::clone(&waiting),
        max_recorded_answer: cfg.idempotency_max_answer,
        duplicate_wait: cfg.duplicate_wait,
        ops_log,
        slow_sql: cfg.slow_sql,
    });
    spawn_watchdog(Arc::downgrade(&state), cfg.stall_after, cfg.watch_every);
    spawn_check_drops(&state, cfg, addr.port());
    let weak_state = Arc::downgrade(&state);
    let connections = Arc::new(Semaphore::new(connection_budget(cfg.max_connections)));
    let (read_timeout, write_stall) = (cfg.read_timeout, cfg.write_stall);
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("jkb-serve-accept".to_owned())
        .spawn(move || {
            runtime.block_on(async move {
                loop {
                    tokio::select! {
                        _ = &mut stop_rx => break,
                        accepted = listener.accept() => {
                            let stream = match accepted {
                                Ok((stream, _)) => stream,
                                // Out of descriptors fails every accept at once until one closes:
                                // back off rather than spin a core. A connection's own failure is
                                // not a reason to slow everyone else's accept.
                                Err(e) => {
                                    if out_of_resources(&e) {
                                        tokio::time::sleep(Duration::from_millis(100)).await;
                                    }
                                    continue;
                                }
                            };
                            // Over the cap: dropping the stream closes it.
                            let Ok(slot) = Arc::clone(&connections).try_acquire_owned() else {
                                continue;
                            };
                            tokio::spawn(serve_connection(
                                stream,
                                Arc::clone(&state),
                                slot,
                                read_timeout,
                                write_stall,
                            ));
                        }
                    }
                }
            });
        })?;
    Ok(Handle {
        idem: Some(idem),
        waiting: Some(waiting),
        ingests: Some((ingests, cfg.max_ingests)),
        reads: Some((reads, cfg.max_reads)),
        state: weak_state,
        addr,
        stop: Some(stop_tx),
        thread: Some(thread),
    })
}

/// Start collecting the check-result drops of `port` under the root `cfg` names, if it names one.
fn spawn_check_drops(state: &Arc<State>, cfg: &ServeConfig, port: u16) {
    if let Some(root) = &cfg.check_drops {
        crate::check_drops::spawn(
            crate::check_drops::Collector::new(root.clone(), port),
            cfg.check_drops_tick,
            DropsDaemon(Arc::downgrade(state)),
        );
    }
}

/// The daemon as the check-drop collector sees it: gone once its state is.
struct DropsDaemon(Weak<State>);

impl crate::check_drops::Daemon for DropsDaemon {
    fn serving(&self) -> crate::check_drops::Serving {
        use crate::check_drops::Serving as S;
        let Some(state) = self.0.upgrade() else {
            return S::Gone;
        };
        let Ok(serving) = state.serving.lock() else {
            return S::Down;
        };
        match &*serving {
            Serving::Ready(_, db) => S::Up(db.clone()),
            Serving::Failed { .. } => S::Down,
        }
    }

    fn log(&self, line: &str) {
        crate::log::err(line);
        if let Some(log) = self.0.upgrade().and_then(|s| s.ops_log.clone()) {
            log.write(line);
        }
    }
}

/// Start the watchdog on the database threads of the daemon whose state `state` is
/// ([`crate::telemetry`]): it ends with the daemon, when the state is gone. Its lines go to stderr —
/// `serve.log` under launchd — and to the op log.
fn spawn_watchdog(state: Weak<State>, after: Duration, every: Duration) {
    use crate::telemetry::{late_wake, Thread};
    let started = std::thread::Builder::new()
        .name("jkb-serve-watchdog".to_owned())
        .spawn(move || {
            let mut dogs = Thread::ALL.map(|thread| Watchdog::new(thread, after));
            loop {
                let slept = Instant::now();
                std::thread::sleep(every);
                let now = Instant::now();
                let Some(state) = state.upgrade() else { return };
                let mut lines: Vec<String> =
                    late_wake(every, now.duration_since(slept).saturating_sub(every))
                        .into_iter()
                        .collect();
                let watched = state
                    .serving
                    .lock()
                    .ok()
                    .and_then(|serving| match &*serving {
                        Serving::Ready(backend, db) => Some(lane_snapshots(backend, db)),
                        Serving::Failed { .. } => None,
                    });
                if let Some(snaps) = watched {
                    for (dog, snap) in dogs.iter_mut().zip(snaps) {
                        lines.extend(snap.map(|s| dog.observe(s, now)).unwrap_or_default());
                    }
                }
                for line in lines {
                    crate::log::err(&line);
                    if let Some(log) = &state.ops_log {
                        log.write(&line);
                    }
                }
            }
        });
    if let Err(e) = started {
        crate::log::err(&format!("jkb serve: no writer watchdog: {e}"));
    }
}

/// The connection each of the daemon's database threads is: [`Thread::ALL`]'s, in its order.
fn lane_threads<'a>(
    backend: &'a LocalBackend,
    db: &'a Db,
) -> [(crate::telemetry::Thread, &'a Db); 7] {
    use crate::telemetry::Thread;
    Thread::ALL.map(|thread| {
        let lane = match thread {
            Thread::Writer => db,
            Thread::Reader => backend.reads(),
            Thread::Summary => backend.lane(ReadLane::Summary),
            Thread::Board => backend.lane(ReadLane::Board),
            Thread::History => backend.lane(ReadLane::History),
            Thread::Designs => backend.lane(ReadLane::Designs),
            Thread::Control => backend.control(),
        };
        (thread, lane)
    })
}

/// What each of the daemon's database threads is doing — the writer, the agent reader, the
/// summary, board, history and designs readers and the control connection, in [`Thread::ALL`]'s
/// order — each
/// read once: a lane whose connection would not open is served on another's thread
/// ([`backend_for`]), so it has no snapshot of its own and no watchdog of its own.
///
/// [`Thread::ALL`]: crate::telemetry::Thread::ALL
fn lane_snapshots(backend: &LocalBackend, db: &Db) -> [Option<jkb_core::activity::Snapshot>; 7] {
    let lanes = lane_threads(backend, db);
    let mut out = [None; 7];
    for (i, (_, lane)) in lanes.iter().enumerate() {
        let shared = lanes[..i]
            .iter()
            .any(|(_, earlier)| std::ptr::eq(earlier.activity(), lane.activity()));
        if !shared {
            out[i] = Some(lane.activity().snapshot());
        }
    }
    out
}

/// The op log `cfg` names, its thread started; none when it names none, or the thread would not start
/// (said on stderr: the daemon serves without it).
fn open_ops_log(cfg: &ServeConfig) -> Option<OpsLog> {
    let log = cfg.ops_log.as_ref()?;
    OpsLog::start(crate::log::RollingFile::new(log.clone(), cfg.ops_log_cap))
        .map_err(|e| crate::log::err(&format!("jkb serve: no op log: {e}")))
        .ok()
}

/// An answer as it goes back to the client — what a keyed request's resend is sent again.
#[derive(Clone)]
struct Answer {
    status: StatusCode,
    body: Bytes,
    /// Close the connection after it.
    close: bool,
    /// The refusal's code, for the op log; `None` for an answer that is not one.
    code: Option<ErrorCode>,
}

/// How a response's request ended, carried to the op log as a response extension (never sent):
/// `None` for an answer, the code of a refusal.
#[derive(Clone, Copy)]
struct Outcome(Option<ErrorCode>);

impl Answer {
    fn json(status: StatusCode, body: &serde_json::Value) -> Self {
        Self {
            status,
            body: Bytes::from(body.to_string()),
            close: false,
            code: None,
        }
    }

    /// A served answer: status 200 with the body [`served`] serialized on the blocking thread.
    fn ok(body: Bytes) -> Self {
        Self {
            status: StatusCode::OK,
            body,
            close: false,
            code: None,
        }
    }

    fn refusal(e: &ApiError) -> Self {
        Self {
            code: Some(e.code),
            ..Self::json(status_for(e.code), &json!(e))
        }
    }

    fn response(self) -> hyper::Response<Full<Bytes>> {
        let mut builder = hyper::Response::builder()
            .status(self.status)
            .header("content-type", "application/json");
        if self.close {
            builder = builder.header(hyper::header::CONNECTION, "close");
        }
        let mut response = builder
            .body(Full::new(self.body))
            .unwrap_or_else(|_| hyper::Response::new(Full::new(Bytes::new())));
        response.extensions_mut().insert(Outcome(self.code));
        response
    }
}

fn reply(status: StatusCode, body: &serde_json::Value) -> hyper::Response<Full<Bytes>> {
    Answer::json(status, body).response()
}

/// A request body as read: whole, or past the limit.
enum Body {
    Read(Bytes),
    TooLarge,
}

/// How far past the limit an oversized body is still read, as a multiple of it, before the refusal
/// goes out regardless.
const DRAIN_FACTOR: usize = 8;

/// Read `body`, up to `max` bytes. Past `max` the rest is read and **discarded** — to
/// [`DRAIN_FACTOR`] times `max`, under the caller's read timeout — before the 413 is answered:
/// answering first left the upload unread, the socket closed with data in it, and the reset that
/// sends can make the client's kernel drop the 413 before the client reads it. The client then saw a
/// transport error instead of the refusal (`raw_http_is_held_to_the_same_rules`, flaky on macOS
/// under the land gate's load; not reproduced on Linux in 72 parallel runs).
async fn read_body(mut body: Incoming, max: usize) -> Result<Body, hyper::Error> {
    let mut read = Vec::new();
    let mut seen = 0usize;
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else {
            continue;
        };
        seen = seen.saturating_add(data.len());
        if seen > max.saturating_mul(DRAIN_FACTOR) {
            break;
        }
        if seen <= max {
            read.extend_from_slice(&data);
        }
    }
    Ok(if seen > max {
        Body::TooLarge
    } else {
        Body::Read(Bytes::from(read))
    })
}

/// A refusal before authentication: the answer, and the connection closed after it, so an
/// unauthenticated client cannot hold a slot by sending refused requests down a kept-alive connection.
fn refuse_and_close(e: &ApiError) -> hyper::Response<Full<Bytes>> {
    Answer {
        close: true,
        ..Answer::refusal(e)
    }
    .response()
}

fn refuse(e: &ApiError) -> hyper::Response<Full<Bytes>> {
    Answer::refusal(e).response()
}

/// The HTTP status for an error code. The body always carries the code, so a client decides on the
/// code; the status is for people and proxies.
#[must_use]
pub const fn status_for(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::BadRequest => StatusCode::BAD_REQUEST,
        ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
        ErrorCode::NoSuchTopic | ErrorCode::NoSuchGroup | ErrorCode::NotFound => {
            StatusCode::NOT_FOUND
        }
        ErrorCode::Unsupported => StatusCode::NOT_IMPLEMENTED,
        ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        // A full plan step is the filing's conflict with the step's state, never a server fault.
        ErrorCode::TopicConflict | ErrorCode::Stale | ErrorCode::InFlight | ErrorCode::StepFull => {
            StatusCode::CONFLICT
        }
        ErrorCode::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::Invalid | ErrorCode::AckBeyondEnd | ErrorCode::CorruptPayload => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        ErrorCode::QueueFull => StatusCode::TOO_MANY_REQUESTS,
        // A stopped read is a refusal of the same transient kind as `busy`; the code tells them apart.
        ErrorCode::Busy
        | ErrorCode::SchemaNewer
        | ErrorCode::Unavailable
        | ErrorCode::ReadTimeout => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// The bearer token a request presents, trimmed.
fn bearer(req: &hyper::Request<Incoming>) -> Option<String> {
    req.headers()
        .get(hyper::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Who `given` authenticates as: the operator for the root token (compared in constant time), a
/// token-holding caller for a live ticket, record credential, CI watch credential or grant, or
/// nobody. A read of the
/// grants is counted in `trace`, so a request refused after one says where its time went.
async fn authenticate(
    state: &Arc<State>,
    given: &str,
    trace: &Trace,
) -> Result<Option<Caller>, ApiError> {
    if token::matches(&state.token, given) {
        return Ok(Some(Caller::Operator));
    }
    if given.starts_with(jkb_api::rbac::TICKET_PREFIX) {
        return Ok(state
            .tickets
            .contains(given)
            .then(|| Caller::Token(given.to_owned())));
    }
    // A check run's finish key, while its row is running, within its day: one that does not parse
    // as `c_<id>_<64 hex>` is a miss with no read; one that does costs one primary-key read, on the
    // control connection like the grants'.
    if given.starts_with(jkb_api::rbac::CHECK_RECORD_PREFIX) {
        let Some(run_id) = jkb_core::check_run::parse_finish_key(given) else {
            return Ok(None);
        };
        let hash = jkb_core::roles::token_hash(given);
        let (backend, _) = ready(state).await?;
        let live = blocking_read(
            "serve.finish_key",
            backend.control(),
            move |c| jkb_core::check_run::finish_key_live(c, run_id, &hash),
            trace,
        )
        .await?;
        return Ok(live.then(|| Caller::Token(given.to_owned())));
    }
    // A CI watch credential, until its watch's episode ends (and a grace) or its session releases
    // it; it reads its own commit's `ci.state` alone.
    if given.starts_with(jkb_api::rbac::CI_WATCH_PREFIX) {
        return Ok(state
            .watch_credentials
            .contains(given)
            .then(|| Caller::Token(given.to_owned())));
    }
    let hash = jkb_core::roles::token_hash(given);
    let lock = || {
        state
            .grants
            .lock()
            .map_err(|_| ApiError::with_code(ErrorCode::Internal, "grant cache poisoned"))
    };
    {
        let mut cache = lock()?;
        if cache.hashes.contains(&hash) {
            return Ok(Some(Caller::Token(given.to_owned())));
        }
        if cache
            .refreshed
            .is_some_and(|at| at.elapsed() < GRANT_REFRESH)
        {
            return Ok(None);
        }
        // Claimed before the read, so every miss arriving while it runs is answered as a miss
        // rather than starting a read of its own.
        cache.refreshed = Some(std::time::Instant::now());
    }
    let read = async {
        let (backend, _) = ready(state).await?;
        // On the control connection, which serves no op: on the agent reader it queued behind a
        // client's long read, and a fresh role token's first call timed out there.
        blocking_read(
            "serve.grants",
            backend.control(),
            |c| jkb_core::roles::live_by_hash(c),
            trace,
        )
        .await
    };
    let live = match read.await {
        Ok(live) => live,
        Err(e) => {
            // Released, so the next miss tries again rather than every token waiting out the
            // interval behind a read that never came back.
            lock()?.refreshed = None;
            return Err(e);
        }
    };
    let mut cache = lock()?;
    cache.hashes = live.into_iter().map(|(h, _)| h).collect();
    Ok(cache
        .hashes
        .contains(&hash)
        .then(|| Caller::Token(given.to_owned())))
}

/// The header a client names a logical call with, the same on each of its attempts.
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";

/// The route a keyed call is sent to: `/v1/op`'s, with an [`IDEMPOTENCY_KEY`] required
/// ([`crate::idempotency`]). A route of its own so that a `jkb serve` older than keys refuses a keyed
/// call `no such endpoint` without running it, rather than ignoring the header and running a resend
/// twice — version skew is handled by construction. `/v1/op` ignores the header.
pub const KEYED_PATH: &str = "/v1/op/keyed";

/// The request's `Idempotency-Key` on the keyed route, where one is required: 1–128 visible ASCII
/// characters. `None` on any other route, which ignores the header.
fn idempotency_key(
    req: &hyper::Request<Incoming>,
    keyed_route: bool,
) -> Result<Option<String>, ApiError> {
    if !keyed_route {
        return Ok(None);
    }
    let Some(value) = req.headers().get(IDEMPOTENCY_KEY) else {
        return Err(ApiError::bad_request(format!(
            "{KEYED_PATH} needs an Idempotency-Key header"
        )));
    };
    value
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|k| !k.is_empty() && k.len() <= 128 && k.bytes().all(|b| b.is_ascii_graphic()))
        .map(|k| Some(k.to_owned()))
        .ok_or_else(|| {
            ApiError::bad_request("an Idempotency-Key must be 1 to 128 visible ASCII characters")
        })
}

/// The request body's hash, so a key reused for a different request is refused rather than answered
/// with the first one's result. Within one process `DefaultHasher::new` is the same function each time.
fn fingerprint(body: &[u8]) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::hash::DefaultHasher::new();
    body.hash(&mut h);
    h.finish()
}

fn wait_ms(req: &hyper::Request<Incoming>) -> u64 {
    req.uri()
        .query()
        .into_iter()
        .flat_map(|q| q.split('&'))
        .find_map(|kv| kv.strip_prefix("wait_ms="))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Run `f` on a blocking thread with its database jobs labelled `label`
/// ([`jkb_core::activity::labelled`], what the watchdog names a stall by), and say how long it ran and
/// how long its jobs queued.
async fn blocking<T: Send + 'static>(
    label: &'static str,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<(T, jkb_core::activity::Waited, Duration), tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || {
        let began = Instant::now();
        let (out, waited) = jkb_core::activity::labelled(label, f);
        (out, waited, began.elapsed())
    })
    .await
}

/// Read `f` on a blocking thread, its jobs labelled `label` ([`blocking`]), and count how long it ran
/// and queued in `trace` — every read a request makes, so none of its time goes unaccounted.
async fn blocking_read<T: Send + 'static>(
    label: &'static str,
    db: &Db,
    f: impl FnOnce(&jkb_core::Conn<'_>) -> jkb_core::Result<T> + Send + 'static,
    trace: &Trace,
) -> Result<T, ApiError> {
    let db = db.clone();
    let (read, waited, ran) = blocking(label, move || db.read(f).map_err(ApiError::from))
        .await
        .map_err(|e| ApiError::with_code(ErrorCode::Internal, e.to_string()))?;
    trace.ran(ran, waited);
    read
}

/// Refuse a database a newer jkb has migrated. Every write already refuses it inside its own
/// transaction (`jkb_core::Db::write_txn`); this answers reads the same way, and is asked before
/// every re-poll of a long-poll too, which can outlive the migration that makes it stale. Counted in
/// `trace` as the op's own time, under the op's name.
async fn current_schema(db: &Db, op: &'static str, trace: &Trace) -> Result<(), ApiError> {
    blocking_read(op, db, jkb_core::refuse_newer_schema, trace).await
}

/// Holds a group's one long-poll slot; released on drop, including when the client goes away.
struct PollSlot<'a> {
    polling: &'a Mutex<HashSet<(String, String)>>,
    key: (String, String),
}

impl<'a> PollSlot<'a> {
    fn take(
        polling: &'a Mutex<HashSet<(String, String)>>,
        topic: &str,
        group: &str,
    ) -> Option<Self> {
        let key = (topic.to_owned(), group.to_owned());
        let mut held = polling.lock().ok()?;
        held.insert(key.clone()).then(|| Self { polling, key })
    }
}

impl Drop for PollSlot<'_> {
    fn drop(&mut self) {
        if let Ok(mut held) = self.polling.lock() {
            held.remove(&self.key);
        }
    }
}

fn busy(why: &str) -> hyper::Response<Full<Bytes>> {
    refuse(&ApiError::with_code(ErrorCode::Busy, why))
}

/// The database to serve with, re-opening it if the last open failed long enough ago.
async fn ready(state: &Arc<State>) -> Result<(LocalBackend, Db), ApiError> {
    let current = |state: &State| -> Result<(LocalBackend, Db), (ApiError, bool)> {
        let serving = state.serving.lock().map_err(|_| {
            (
                ApiError::with_code(ErrorCode::Internal, "state lock poisoned"),
                false,
            )
        })?;
        match &*serving {
            Serving::Ready(backend, db) => Ok((LocalBackend::clone(backend), db.clone())),
            Serving::Failed { why, at } => Err((
                why.clone(),
                state.opener.is_some() && at.elapsed() >= state.reopen_every,
            )),
        }
    };
    match current(state) {
        Ok(ready) => return Ok(ready),
        Err((why, false)) => return Err(why),
        Err((_, true)) => {}
    }
    let one_at_a_time = Arc::clone(&state.opening).lock_owned().await;
    // Another request may have re-opened, or failed again, while this one waited.
    match current(state) {
        Ok(ready) => return Ok(ready),
        Err((why, false)) => return Err(why),
        Err((_, true)) => {}
    }
    // The open, the state it leaves and the guard all live in the blocking task: if this request is
    // cancelled (its client went away), the open still finishes, records its result, and only then
    // lets the next one start.
    let opener_state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let _one_at_a_time = one_at_a_time;
        let opened = match &opener_state.opener {
            Some(open) => open(),
            None => Err(ApiError::with_code(ErrorCode::Internal, "no opener")),
        };
        let mut serving = opener_state
            .serving
            .lock()
            .map_err(|_| ApiError::with_code(ErrorCode::Internal, "state lock poisoned"))?;
        match opened {
            Ok(db) => {
                crate::log::err("jkb serve: the database opened; serving");
                let backend = backend_for(
                    &db,
                    opener_state.read_budget_bytes,
                    opener_state.time_budgets,
                    &opener_state.hooks,
                    slow_sql(opener_state.ops_log.as_ref(), opener_state.slow_sql),
                );
                *serving = Serving::Ready(Box::new(backend.clone()), db.clone());
                Ok((backend, db))
            }
            Err(why) => {
                *serving = Serving::Failed {
                    why: why.clone(),
                    at: std::time::Instant::now(),
                };
                Err(why)
            }
        }
    })
    .await
    .map_err(|e| ApiError::with_code(ErrorCode::Internal, e.to_string()))?
}

/// A stream whose writes fail with `TimedOut` once one has made no progress for its deadline — the
/// write timeout hyper does not have ([`ServeConfig::write_stall`]). The failed write ends the
/// connection, which drops the response body and the permit it holds.
struct WriteDeadline<S> {
    inner: S,
    stall: Duration,
    /// Armed by a write that could not proceed; cleared by one that did.
    stalled: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
}

impl<S> WriteDeadline<S> {
    const fn new(inner: S, stall: Duration) -> Self {
        Self {
            inner,
            stall,
            stalled: None,
        }
    }

    /// `result` as a write's outcome: progress disarms the deadline; no progress arms it, and past it
    /// is an error.
    fn judge<T>(
        &mut self,
        result: std::task::Poll<std::io::Result<T>>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<T>> {
        use std::future::Future as _;
        if result.is_ready() {
            self.stalled = None;
            return result;
        }
        let stall = self.stall;
        let deadline = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(stall)));
        if deadline.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the client stopped reading its response",
            )));
        }
        std::task::Poll::Pending
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for WriteDeadline<S> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for WriteDeadline<S> {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let result = std::pin::Pin::new(&mut this.inner).poll_write(cx, buf);
        this.judge(result, cx)
    }

    fn poll_write_vectored(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let result = std::pin::Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        this.judge(result, cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let result = std::pin::Pin::new(&mut this.inner).poll_flush(cx);
        this.judge(result, cx)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// A permit shared by everything that must finish before it is released.
type Permit = Arc<tokio::sync::OwnedSemaphorePermit>;

/// A response body that keeps its request's permit until hyper has written it, or dropped it for a
/// client that went away. An answer is in memory until then — up to a read's whole budget — so it
/// counts against the budget that admitted it: released when the handler returned, 256 connections
/// that asked for large reads and never read the socket held every answer with every permit free.
///
/// **Handed to hyper in [`Held::CHUNK`] frames.** hyper pulls a body's next frame only once its write
/// buffer has room, but it takes a whole frame when it does: given the answer as one frame it copied
/// all of it into its buffer at once and dropped the body — and the permit — before a byte was sent,
/// which a loopback test measured as the permit coming straight back for a client that never read.
struct Held {
    body: Full<Bytes>,
    /// What of the body's data has not been handed over yet.
    rest: Bytes,
    _permit: Option<Permit>,
}

impl Held {
    const CHUNK: usize = 64 * 1024;

    const fn new(body: Full<Bytes>, permit: Option<Permit>) -> Self {
        Self {
            body,
            rest: Bytes::new(),
            _permit: permit,
        }
    }
}

impl hyper::body::Body for Held {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Infallible>>> {
        let this = self.get_mut();
        loop {
            if !this.rest.is_empty() {
                let n = this.rest.len().min(Self::CHUNK);
                return std::task::Poll::Ready(Some(Ok(hyper::body::Frame::data(
                    this.rest.split_to(n),
                ))));
            }
            match std::pin::Pin::new(&mut this.body).poll_frame(cx) {
                std::task::Poll::Ready(Some(Ok(frame))) => match frame.into_data() {
                    Ok(data) => this.rest = data,
                    Err(frame) => return std::task::Poll::Ready(Some(Ok(frame))),
                },
                other => return other,
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.rest.is_empty() && self.body.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        let inner = self.body.size_hint();
        let rest = self.rest.len() as u64;
        let mut hint = hyper::body::SizeHint::new();
        hint.set_lower(inner.lower() + rest);
        if let Some(upper) = inner.upper() {
            hint.set_upper(upper + rest);
        }
        hint
    }
}

/// One accepted connection, served until it closes. It has `read_timeout` to present the token,
/// whatever it does meanwhile; one that has not is dropped, which closes it. `slot` is its place under
/// the connection cap, released when it ends.
async fn serve_connection(
    stream: tokio::net::TcpStream,
    state: Arc<State>,
    slot: tokio::sync::OwnedSemaphorePermit,
    read_timeout: Duration,
    write_stall: Duration,
) {
    let _slot = slot;
    let authed = Arc::new(AtomicBool::new(false));
    let service = {
        let authed = Arc::clone(&authed);
        service_fn(move |req| respond(Arc::clone(&state), Arc::clone(&authed), req))
    };
    let conn = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(read_timeout)
        .serve_connection(
            TokioIo::new(WriteDeadline::new(stream, write_stall)),
            service,
        );
    tokio::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => {}
        () = tokio::time::sleep(read_timeout) => {
            if authed.load(Ordering::SeqCst) {
                let _ = conn.await;
            }
        }
    }
}

/// One request's response, its body holding the permit the request ran under ([`Held`]).
async fn respond(
    state: Arc<State>,
    authed: Arc<AtomicBool>,
    req: hyper::Request<Incoming>,
) -> Result<hyper::Response<Held>, Infallible> {
    let mut permit = None;
    // Written to the op log when dropped: when the answer is built, or when this future is dropped
    // because the client went away first — the request a hang leaves unanswered still gets its line.
    let trace = Trace::new(state.ops_log.clone());
    let response = handle(state, authed, req, &mut permit, &trace).await?;
    if let Some(Outcome(code)) = response.extensions().get::<Outcome>() {
        trace.outcome(*code);
    }
    Ok(response.map(|body| Held::new(body, permit)))
}

/// `GET /v1/hello`'s answer.
async fn hello(db: &Db, trace: &Trace) -> hyper::Response<Full<Bytes>> {
    match blocking_read("hello", db, |c| jkb_core::applied_schema_version(c), trace).await {
        Ok(schema) => reply(
            StatusCode::OK,
            &json!({
                "protocol": crate::PROTOCOL_VERSION,
                "schema_version": schema,
                "supported_schema": jkb_core::supported_schema_version(),
                "ops": Request::OPS,
            }),
        ),
        Err(e) => refuse(&e),
    }
}

/// `held` is left holding the permit the request ran under, for the response body to keep.
async fn handle(
    state: Arc<State>,
    authed: Arc<AtomicBool>,
    req: hyper::Request<Incoming>,
    held: &mut Option<Permit>,
    trace: &Arc<Trace>,
) -> Result<hyper::Response<Full<Bytes>>, Infallible> {
    let route = (req.method().clone(), req.uri().path().to_owned());
    if !matches!(
        (&route.0, route.1.as_str()),
        (&Method::GET, "/v1/hello") | (&Method::POST, "/v1/op" | KEYED_PATH)
    ) {
        return Ok(refuse_and_close(&ApiError::bad_request(format!(
            "no such endpoint: {} {}",
            route.0, route.1
        ))));
    }
    let wrong = || refuse_and_close(&ApiError::with_code(ErrorCode::Unauthorized, WRONG_BEARER));
    let Some(given) = bearer(&req) else {
        return Ok(wrong());
    };
    let caller = match authenticate(&state, &given, trace).await {
        Ok(Some(caller)) => caller,
        Ok(None) => {
            if let Some(key) = replay_key(&state, &given, &req, route.1 == KEYED_PATH) {
                return Ok(replay_only(&state, key, req, &given).await);
            }
            return Ok(dead_bearer(&given).map_or_else(wrong, |e| refuse_and_close(&e)));
        }
        Err(e) => return Ok(refuse_and_close(&e)),
    };
    authed.store(true, Ordering::SeqCst);
    // Scoped by the token presented, hashed, so one caller's key never returns another's answer.
    let key = idempotency_key(&req, route.1 == KEYED_PATH)
        .map(|key| key.map(|key| (jkb_core::roles::token_hash(&given), key)));
    let (backend, db) = match ready(&state).await {
        Ok(serving) => serving,
        Err(refusal) => return Ok(refuse(&refusal)),
    };
    // This request's backend: the caller it authenticated as, and the daemon's one ticket store and
    // record-credential store.
    let backend = backend
        .with_tickets(Arc::clone(&state.tickets))
        .with_watch_credentials(Arc::clone(&state.watch_credentials))
        .with_caller(caller);
    // Every request past authentication holds an op permit from here — through the schema read, the
    // body and the parse — so authenticated clients cannot pile up unbounded work before the budget
    // is asked. A long-poll trades it for a poll permit once it is known to be one. The one exemption
    // is a keyed request whose key this caller already has recorded (`admission`): it reads its body
    // without a permit, then is replayed or waits on its original holding none — or, if the record
    // expired meanwhile, takes an op permit to run.
    let Ok(op_permit) = admission(&state, &route.0, &key) else {
        return Ok(busy("the daemon is at its concurrency limit; retry"));
    };
    if route.0 == Method::GET {
        trace.op("hello");
        // On the control connection: a client's hello waits on no op's queue.
        return Ok(hello(backend.control(), trace).await);
    }
    let asked_wait = Duration::from_millis(wait_ms(&req)).min(state.max_wait);
    let body = match tokio::time::timeout(
        state.read_timeout,
        read_body(req.into_body(), state.max_body),
    )
    .await
    {
        Ok(Ok(Body::Read(bytes))) => bytes,
        Ok(Ok(Body::TooLarge)) => {
            return Ok(refuse(&ApiError::with_code(
                ErrorCode::TooLarge,
                format!("request body refused: larger than {} bytes", state.max_body),
            )))
        }
        Ok(Err(e)) => {
            return Ok(refuse_and_close(&ApiError::bad_request(format!(
                "request body could not be read: {e}"
            ))))
        }
        Err(_) => {
            return Ok(refuse(&ApiError::bad_request(format!(
                "request body not received within {}s",
                state.read_timeout.as_secs()
            ))))
        }
    };
    let request: Request = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return Ok(refuse(&ApiError::bad_request(e.to_string()))),
    };
    trace.op(request.op());
    trace.budget(request.budget());
    trace.lane(request.read_lane());
    let op = Op {
        state: Arc::clone(&state),
        backend,
        db,
        request,
        asked_wait,
        admitted: op_permit,
        given,
        trace: Arc::clone(trace),
    };
    Ok(match key {
        // A long-poll is never keyed: see `Op::is_long_poll`.
        Ok(Some(_)) if op.is_long_poll() => refuse(&ApiError::bad_request(format!(
            "a long-poll is not keyed: send it to /v1/op, not {KEYED_PATH}"
        ))),
        Ok(Some(key)) => serve_keyed(state, op, key, &body, held).await,
        Ok(None) => op.serve(held).await,
        Err(refusal) => refuse(&refusal),
    })
}

/// The refusal of a bearer that authenticates nothing.
const WRONG_BEARER: &str = "missing or wrong bearer token (it is rotated each time jkb serve \
                            starts; a role token may have been revoked, a ticket released)";

/// The refusal of a check run's finish key or a ticket that no longer authenticates, which says what
/// to do; `None` for any other bearer, which keeps the generic text. Decided from the prefix alone, so
/// it discloses nothing about any row or ticket.
fn dead_bearer(given: &str) -> Option<ApiError> {
    if given.starts_with(jkb_api::rbac::CHECK_RECORD_PREFIX) {
        return Some(ApiError::with_code(
            ErrorCode::Unauthorized,
            jkb_api::rbac::DEAD_FINISH_KEY,
        ));
    }
    // A ticket dies with its tool call or at its backstop, never by `jkb serve` rotating its own
    // token, so the generic text sent whoever lost one looking for a restart that did not happen.
    given
        .starts_with(jkb_api::rbac::TICKET_PREFIX)
        .then(|| ApiError::with_code(ErrorCode::Unauthorized, jkb_api::rbac::dead_ticket()))
}

/// The recorded key a request whose bearer did not authenticate may be answered from, replay-only
/// ([`replay_only`]): only a ticket (`t_`) or a finish key (`c_`) — never a grant, so a revoked grant
/// replays nothing — on [`KEYED_PATH`], with a well-formed key that is recorded under that very
/// token's hash. All of it is decided from the headers: a stranger's body is never read.
fn replay_key(
    state: &State,
    given: &str,
    req: &hyper::Request<Incoming>,
    keyed_route: bool,
) -> Option<Key> {
    let bearer_kind = given.starts_with(jkb_api::rbac::TICKET_PREFIX)
        || given.starts_with(jkb_api::rbac::CHECK_RECORD_PREFIX);
    if !(bearer_kind && keyed_route && req.method() == Method::POST) {
        return None;
    }
    let key = idempotency_key(req, true).ok().flatten()?;
    let key = (jkb_core::roles::token_hash(given), key);
    state
        .idem
        .lock()
        .is_ok_and(|idem| idem.contains(&key))
        .then_some(key)
}

/// Answer a resend whose bearer has died since its first attempt from that attempt's record, and
/// nothing else: it builds no op, takes no permit, and only peeks the store ([`Store::peek`]), which
/// cannot insert — so no op can run. It leaves the connection unauthenticated, and closes it after its
/// one answer. A record gone meanwhile is the bearer's refusal.
async fn replay_only(
    state: &Arc<State>,
    key: Key,
    req: hyper::Request<Incoming>,
    given: &str,
) -> hyper::Response<Full<Bytes>> {
    let refused = || {
        dead_bearer(given)
            .unwrap_or_else(|| ApiError::with_code(ErrorCode::Unauthorized, WRONG_BEARER))
    };
    let body = match tokio::time::timeout(
        state.read_timeout,
        read_body(req.into_body(), state.max_body),
    )
    .await
    {
        Ok(Ok(Body::Read(bytes))) => bytes,
        Ok(Ok(Body::TooLarge)) => {
            return refuse_and_close(&ApiError::with_code(
                ErrorCode::TooLarge,
                format!("request body refused: larger than {} bytes", state.max_body),
            ))
        }
        Ok(Err(_)) | Err(_) => return refuse_and_close(&refused()),
    };
    let peeked = state
        .idem
        .lock()
        .ok()
        .map(|mut idem| idem.peek(&key, fingerprint(&body), Instant::now()));
    let answer = match peeked {
        None => Answer::refusal(&ApiError::with_code(
            ErrorCode::Internal,
            "idempotency store poisoned",
        )),
        Some(Peek::Replay(answer)) => answer,
        Some(Peek::Wait(original)) => {
            await_original(original, state.duplicate_wait, &state.waiting).await
        }
        Some(Peek::Mismatch) => Answer::refusal(&ApiError::bad_request(
            "this Idempotency-Key was first used for a different request",
        )),
        Some(Peek::Absent) => Answer::refusal(&refused()),
    };
    Answer {
        close: true,
        ..answer
    }
    .response()
}

/// The op permit a request is admitted under — or none, for a resend of a key this caller already has
/// recorded, which is answered from that record or waits on it and so must never be refused `busy`
/// here: a client told `busy` retries under a fresh key, and the write lands twice. `Err` is `busy`.
fn admission(
    state: &State,
    method: &Method,
    key: &Result<Option<Key>, ApiError>,
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>, ()> {
    if let (&Method::POST, Ok(Some(key))) = (method, key) {
        let known = state.idem.lock().is_ok_and(|idem| idem.contains(key));
        if known {
            return Ok(None);
        }
    }
    Arc::clone(&state.ops)
        .try_acquire_owned()
        .map(Some)
        .map_err(|_| ())
}

/// Serve a request that carried an `Idempotency-Key` ([`crate::idempotency`]): run it once, and
/// answer a resend of it from what that run answered.
async fn serve_keyed(
    state: Arc<State>,
    op: Op,
    key: Key,
    body: &[u8],
    held: &mut Option<Permit>,
) -> hyper::Response<Full<Bytes>> {
    let begun = state
        .idem
        .lock()
        .ok()
        .map(|mut idem| idem.begin(key.clone(), fingerprint(body), Instant::now()));
    match begun {
        None => refuse(&ApiError::with_code(
            ErrorCode::Internal,
            "idempotency store poisoned",
        )),
        Some(Begin::Replay(answer)) => answer.response(),
        Some(Begin::Mismatch) => refuse(&ApiError::bad_request(
            "this Idempotency-Key was first used for a different request",
        )),
        Some(Begin::Wait(original)) => {
            // Waiting is no work: the permit goes back for others.
            drop(op);
            await_original(original, state.duplicate_wait, &state.waiting)
                .await
                .response()
        }
        Some(Begin::Run(running)) => {
            // Spawned, so the answer is recorded and its waiters woken even if this client goes away
            // mid-op — dropped with the handler, the entry would stay in progress for good.
            let recording = Recording {
                idem: Arc::clone(&state.idem),
                key,
                running: Some(running),
                started: AtomicBool::new(false),
                max_answer: state.max_recorded_answer,
            };
            let ran = tokio::spawn(async move {
                let ran = op
                    .run(|| recording.started.store(true, Ordering::SeqCst))
                    .await;
                // Refused before it ran: `recording` is dropped unfinished, so a resend runs it.
                if let Ok((answer, _)) = &ran {
                    recording.finish(answer);
                }
                ran
            })
            .await;
            match ran {
                Ok(Ok((answer, permit))) => {
                    *held = Some(permit);
                    answer.response()
                }
                Ok(Err(refused)) => refused.response(),
                Err(e) => refuse(&ApiError::with_code(ErrorCode::Internal, e.to_string())),
            }
        }
    }
}

/// A keyed request's entry while its op runs. Finished, it records the answer — or, past
/// `max_answer`, a refusal saying the op ran — and hands the answer to the waiters. Dropped unfinished
/// — refused before the op ran, or the op did not finish — the entry is forgotten, so a resend runs the
/// op: left in progress, every resend of the key would wait on an answer that never comes. Its
/// waiters hear `busy` when the op never `started`, and `unavailable` when it did: it may have applied.
struct Recording {
    idem: Arc<Mutex<Store<Answer>>>,
    key: Key,
    running: Option<Running<Answer>>,
    /// Set once the op has its permit and begins.
    started: AtomicBool,
    max_answer: usize,
}

impl Recording {
    fn finish(mut self, answer: &Answer) {
        let Some(running) = self.running.take() else {
            return;
        };
        let recorded = if answer.body.len() > self.max_answer {
            Answer::refusal(&ApiError::with_code(
                ErrorCode::Unavailable,
                "the op ran, but its answer was too large to record, so it cannot be replayed",
            ))
        } else {
            answer.clone()
        };
        if let Ok(mut idem) = self.idem.lock() {
            let bytes = recorded.body.len();
            idem.finish(&self.key, running.id, recorded, bytes, Instant::now());
        }
        let _ = running.tx.send(Some(answer.clone()));
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            if let Ok(mut idem) = self.idem.lock() {
                idem.abandon(&self.key, running.id);
            }
            if self.started.load(Ordering::SeqCst) {
                let _ = running.tx.send(Some(Answer::refusal(&ApiError::with_code(
                    ErrorCode::Unavailable,
                    "the first attempt with this Idempotency-Key started and did not finish; it \
                     may have applied",
                ))));
            }
        }
    }
}

/// The answer of a keyed request's original, for a resend that arrived while it ran: waited for up to
/// `limit`. An original refused before it ran shares nothing, and the resend is told to retry.
///
/// Counted in `waiting` while it waits. Out of time, the answer is `unavailable`, not `busy`: the
/// original is still running and may yet apply, which `busy` — nothing ran — would deny.
async fn await_original(
    mut original: watch::Receiver<Option<Answer>>,
    limit: Duration,
    waiting: &AtomicUsize,
) -> Answer {
    struct Waiting<'a>(&'a AtomicUsize);
    impl Drop for Waiting<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    waiting.fetch_add(1, Ordering::SeqCst);
    let _waiting = Waiting(waiting);
    let refusal = |code, why: &str| Answer::refusal(&ApiError::with_code(code, why));
    match tokio::time::timeout(limit, original.wait_for(Option::is_some)).await {
        Ok(Ok(answer)) => answer
            .clone()
            .unwrap_or_else(|| refusal(ErrorCode::Internal, "no answer")),
        Ok(Err(_)) => refusal(
            ErrorCode::Busy,
            "the first attempt with this Idempotency-Key was refused before it ran; retry",
        ),
        Err(_) => refusal(
            ErrorCode::Unavailable,
            "the first attempt with this Idempotency-Key is still running and may yet apply; its \
             answer did not come in time",
        ),
    }
}

/// A parsed op, authenticated and admitted, ready to run.
struct Op {
    state: Arc<State>,
    backend: LocalBackend,
    db: Db,
    request: Request,
    asked_wait: Duration,
    /// The op permit it was admitted under, traded by [`permit_for`] for the one it runs under. `None`
    /// for a resend of a key already known, admitted without one so that it never meets the op
    /// permit's `busy` ([`admission`]); taken now if it must run after all.
    admitted: Option<tokio::sync::OwnedSemaphorePermit>,
    given: String,
    /// This request's line in the op log.
    trace: Arc<Trace>,
}

impl Op {
    /// Run it: its answer and the permit it ran under, for the response body to keep — or the refusal
    /// when it was not run (a busy budget, a newer schema) or did not finish (it panicked), which a
    /// keyed request does not record.
    ///
    /// `started` is called once the op has its permit and begins.
    async fn run(self, started: impl FnOnce()) -> Result<(Answer, Permit), Answer> {
        let Self {
            state,
            backend,
            db,
            request,
            asked_wait,
            admitted,
            given,
            trace,
        } = self;
        let admitted = match admitted {
            Some(permit) => permit,
            None => Arc::clone(&state.ops).try_acquire_owned().map_err(|_| {
                Answer::refusal(&ApiError::with_code(
                    ErrorCode::Busy,
                    "the daemon is at its concurrency limit; retry",
                ))
            })?,
        };
        let (permit, _slot, wait) = permit_for(&state, &request, asked_wait, admitted)
            .map_err(|refusal| Answer::refusal(&refusal))?;
        let permit: Permit = Arc::new(permit);
        started();
        trace.began();
        match serve_op(&state, &backend, &db, request, wait, &permit, &trace).await {
            Ok(served) => Ok((answer(&state, &given, served), permit)),
            Err(NotRun(e)) => Err(answer(&state, &given, Err(e))),
        }
    }

    /// Whether it is a long-poll: never keyed — refused on the keyed route — so that it is served on
    /// its handler's own future, and a client that hangs up frees its group's slot and its poll permit
    /// at once ([`PollSlot`]).
    fn is_long_poll(&self) -> bool {
        is_long_poll(&self.request, self.asked_wait)
    }

    /// Run it, as a request without a key is: `held` is left holding the permit it ran under.
    async fn serve(self, held: &mut Option<Permit>) -> hyper::Response<Full<Bytes>> {
        match self.run(|| {}).await {
            Ok((answer, permit)) => {
                *held = Some(permit);
                answer.response()
            }
            Err(refused) => refused.response(),
        }
    }
}

/// The reply to a served op, keeping the grant cache honest on the way: a grant this daemon served
/// lets the next miss refresh at once, and a token admitted from the cache that then failed to resolve
/// is evicted and its connection closed.
fn answer(state: &State, given: &str, served: Result<Served, ApiError>) -> Answer {
    match served {
        Ok(served) => {
            // A grant this daemon just minted must authenticate on the very next request: its miss
            // may refresh at once. The set is kept — emptying it on every grant or revocation made
            // every live token miss, and the misses during that refresh were refused. A revoked
            // token needs nothing here: its next call fails to resolve and is evicted below.
            if served.granted {
                if let Ok(mut cache) = state.grants.lock() {
                    cache.refreshed = None;
                }
            }
            Answer::ok(served.body)
        }
        // The token was admitted and then did not resolve: revoked since the cache last read,
        // or a ticket released. Its hash goes, and so does the connection.
        Err(e) if e.code == ErrorCode::Unauthorized => {
            if let Ok(mut cache) = state.grants.lock() {
                cache.hashes.remove(&jkb_core::roles::token_hash(given));
            }
            Answer {
                close: true,
                ..Answer::refusal(&e)
            }
        }
        Err(e) => Answer::refusal(&e),
    }
}

/// Whether `request` is a long-poll: an `mq.poll` asked to wait.
fn is_long_poll(request: &Request, asked_wait: Duration) -> bool {
    matches!(request, Request::MqPoll { .. }) && !asked_wait.is_zero()
}

/// The permit a parsed request runs under, traded for its `op_permit` once its class is known, with
/// its long-poll slot and wait: a long-poll waits under the poll budget, one per group; a read
/// (`Request::is_agent_read`) queues on its lane's reader connection, so it waits under its lane's
/// budget (a heavy lane's own, else the read budget) rather than holding an op permit a hook's write
/// needs; an `ingest.text` takes its own small budget the same way; anything else keeps the op permit.
fn permit_for<'s>(
    state: &'s State,
    request: &Request,
    asked_wait: Duration,
    op_permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<
    (
        tokio::sync::OwnedSemaphorePermit,
        Option<PollSlot<'s>>,
        Duration,
    ),
    ApiError,
> {
    let busy = |why: String| ApiError::with_code(ErrorCode::Busy, why);
    match request {
        Request::MqPoll { topic, group, .. } if is_long_poll(request, asked_wait) => {
            let Ok(poll_permit) = Arc::clone(&state.polls).try_acquire_owned() else {
                return Err(busy(
                    "the daemon is at its long-poll limit; retry".to_owned(),
                ));
            };
            let Some(slot) = PollSlot::take(&state.polling, topic, group) else {
                return Err(busy(format!(
                    "group {group} on {topic} already has a long-poll in progress; one at a time \
                     per group"
                )));
            };
            drop(op_permit);
            Ok((poll_permit, Some(slot), asked_wait))
        }
        _ if request.read_lane().is_some_and(ReadLane::is_heavy) => {
            let (permits, what) = match request.read_lane() {
                Some(ReadLane::Summary) => (&state.lane_reads[0], "session.summary"),
                Some(ReadLane::Board) => (&state.lane_reads[1], "task.board"),
                Some(ReadLane::Designs) => (&state.lane_reads[3], "design.list review"),
                _ => (&state.lane_reads[2], "timeline.*, trace.*"),
            };
            let Ok(lane_permit) = Arc::clone(permits).try_acquire_owned() else {
                let lane = request.read_lane().map_or("-", ReadLane::name);
                return Err(busy(format!(
                    "the daemon is at its limit of {lane}-lane reads ({what}); retry"
                )));
            };
            drop(op_permit);
            Ok((lane_permit, None, Duration::ZERO))
        }
        _ if request.is_agent_read() => {
            let Ok(read_permit) = Arc::clone(&state.reads).try_acquire_owned() else {
                return Err(busy("the daemon is at its read limit; retry".to_owned()));
            };
            drop(op_permit);
            Ok((read_permit, None, Duration::ZERO))
        }
        Request::IngestText(_) => {
            let Ok(ingest_permit) = Arc::clone(&state.ingests).try_acquire_owned() else {
                return Err(busy("the daemon is at its ingest limit; retry".to_owned()));
            };
            drop(op_permit);
            Ok((ingest_permit, None, Duration::ZERO))
        }
        _ => Ok((op_permit, None, Duration::ZERO)),
    }
}

/// Serve `request` on a blocking thread, which holds `permit` until the call returns. Not the awaiting
/// future: hyper drops that when its client goes away, and a permit released then let a client that
/// connects, asks for a long read and hangs up grow the reader's queue without bound while the
/// budget read empty.
///
/// The response is serialized there too, under the same permit ([`served`]): a large one (a
/// `kb.cat` of megabytes) cost the async worker most of a second, stalling every other connection on
/// it. The response itself is dropped there as well.
///
/// The outer error is an op that did not finish — it panicked — which a keyed request does not record,
/// so a resend runs it again rather than being answered with the panic for the key's lifetime.
async fn call(
    backend: &LocalBackend,
    request: Request,
    permit: Permit,
    trace: &Trace,
) -> Result<Result<Served, ApiError>, NotRun> {
    let backend = backend.clone();
    let (served, waited, ran) = blocking(request.op(), move || {
        let _permit = permit;
        #[cfg(test)]
        tests::maybe_panic(&request);
        backend.call(request).and_then(|response| served(&response))
    })
    .await
    .map_err(|e| NotRun(ApiError::with_code(ErrorCode::Internal, e.to_string())))?;
    trace.ran(ran, waited);
    Ok(served)
}

/// A refusal of an op that did not run, or did not finish: a keyed request does not record it.
struct NotRun(ApiError);

/// A response as the async side gets it: serialized once, on the blocking thread that ran its op, with
/// the few facts the async side reads off it. It holds no [`Response`], so nothing there can serialize
/// one again on a worker.
struct Served {
    /// The response's JSON, from `serde_json::to_vec`.
    body: Bytes,
    /// It is a `Granted`: [`answer`] lets the grant cache's next miss refresh at once.
    granted: bool,
    /// [`Response::announces_a_send`]: [`serve_op`] wakes the long-polls.
    announces_a_send: bool,
    /// It is a poll that found no messages: [`serve_op`]'s long-poll waits and polls again.
    empty_poll: bool,
}

/// Serialize `response` once, and read the facts [`Served`] carries off it. A response that fails to
/// serialize is an internal refusal, not a panic.
fn served(response: &Response) -> Result<Served, ApiError> {
    let granted = matches!(response, Response::Granted { .. });
    let announces_a_send = response.announces_a_send();
    let empty_poll = matches!(response, Response::Messages { messages } if messages.is_empty());
    let body = serde_json::to_vec(response).map_err(|e| {
        ApiError::with_code(
            ErrorCode::Internal,
            format!("the answer could not be serialized: {e}"),
        )
    })?;
    Ok(Served {
        body: Bytes::from(body),
        granted,
        announces_a_send,
        empty_poll,
    })
}

async fn serve_op(
    state: &Arc<State>,
    backend: &LocalBackend,
    db: &Db,
    request: Request,
    wait: Duration,
    permit: &Permit,
    trace: &Trace,
) -> Result<Result<Served, ApiError>, NotRun> {
    let op = request.op();
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        // Registered BEFORE the poll, so a send that lands between the poll and the wait still wakes
        // it. `notified()` alone registers nothing until first polled — `enable` is what makes it a
        // waiter now; without it such a send was missed and only the floor delivered it.
        let woken = state.sent.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        current_schema(db, op, trace).await.map_err(NotRun)?;
        let served = match call(backend, request.clone(), Arc::clone(permit), trace).await? {
            Ok(served) => served,
            Err(e) => return Ok(Err(e)),
        };
        if served.announces_a_send {
            state.sent.notify_waiters();
        }
        if !served.empty_poll || tokio::time::Instant::now() >= deadline || wait.is_zero() {
            return Ok(Ok(served));
        }
        tokio::select! {
            () = woken => {}
            () = tokio::time::sleep(state.poll_floor) => {}
            () = tokio::time::sleep_until(deadline) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use rustix::io::Errno;

    /// A served answer's body is its response serialized once, and the facts the async side reads
    /// off it travel beside it: a grant, a send, an empty poll.
    #[test]
    fn a_served_answer_is_the_response_serialized_once() {
        use jkb_api::Response;

        let grant = Response::Granted {
            grant: jkb_api::rbac::GrantInfo {
                id: 7,
                role: "implementer".to_owned(),
                agent: "jkb-implementer@x".to_owned(),
                task: Some("task:t".to_owned()),
                parent: Some(1),
                granted_at: "2026-12-31T00:00:00Z".to_owned(),
                revoked_at: None,
                grantable: true,
            },
            token: "jkbt_secret".to_owned(),
        };
        let sent = Response::Sent { seq: 42 };
        let empty = Response::Messages { messages: vec![] };
        let large = Response::Content {
            content: "x\"y\n".repeat(1 << 20),
        };
        for (response, granted, announces, empty_poll) in [
            (grant, true, false, false),
            (sent, false, true, false),
            (empty, false, false, true),
            (large, false, false, false),
        ] {
            let served = super::served(&response).unwrap();
            let back: Response = serde_json::from_slice(&served.body).unwrap();
            assert_eq!(back, response, "the body parses back to the response");
            assert_eq!(served.granted, granted, "granted, for {response:?}");
            assert_eq!(
                served.announces_a_send, announces,
                "announces_a_send, for {response:?}"
            );
            assert_eq!(
                served.empty_poll, empty_poll,
                "empty_poll, for {response:?}"
            );
        }
    }

    /// A full plan step's refusal is a 409 the client reads as a refusal, not a 500 it retries or
    /// reports as the daemon's fault.
    #[test]
    fn a_full_step_is_a_conflict_not_a_server_error() {
        use hyper::StatusCode;
        use jkb_api::ErrorCode;
        assert_eq!(super::status_for(ErrorCode::StepFull), StatusCode::CONFLICT);
        assert_eq!(super::status_for(ErrorCode::InFlight), StatusCode::CONFLICT);
        assert_eq!(
            super::status_for(ErrorCode::Internal),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    /// A `task.add` with this text panics on the daemon's blocking thread, counted in [`PANICS`].
    const PANIC_TEXT: &str = "__jkb_serve_test_panic__";
    static PANICS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    /// A `task.add` with this text is held on the daemon's blocking thread, once there, for
    /// [`SLOW_FOR`] (and then panics, if it says so too); [`STARTED`] records its text when it gets
    /// there, so each test waits on its own request.
    const SLOW_TEXT: &str = "__jkb_serve_test_slow__";
    const SLOW_FOR: std::time::Duration = std::time::Duration::from_millis(600);
    static STARTED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    /// Whether a request whose text holds `marker` has reached the blocking thread.
    fn started(marker: &str) -> bool {
        STARTED.lock().unwrap().iter().any(|t| t.contains(marker))
    }

    /// The test hook in [`super::call`].
    pub(super) fn maybe_panic(request: &jkb_api::Request) {
        let text = format!("{request:?}");
        if text.contains(SLOW_TEXT) {
            STARTED.lock().unwrap().push(text.clone());
            std::thread::sleep(SLOW_FOR);
        }
        if text.contains(PANIC_TEXT) {
            PANICS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            panic!("the op panicked, as the test asked");
        }
    }

    /// Wait, up to 5 s, for `done`.
    fn wait_until(done: impl Fn() -> bool) {
        let started = std::time::Instant::now();
        while !done() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "never happened"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// A keyed write whose client hangs up while the op runs is still recorded — it runs on a task of
    /// its own, not the handler hyper drops — so a resend gets its answer rather than applying the
    /// write again.
    #[test]
    fn a_keyed_write_whose_client_hung_up_is_answered_to_its_resend() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let db = jkb_core::Db::open(dir.path().join("jkb.db")).unwrap();
        // The repo `t` the requests' homes name is one this knowledge base knows.
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let token_path = dir.path().join("token");
        let cfg = super::ServeConfig::new("127.0.0.1:0".parse().unwrap(), token_path.clone());
        let handle = super::spawn(db.clone(), &cfg).unwrap();
        let token = crate::token::read(&token_path).unwrap();
        let body = serde_json::json!({ "op": "task.add", "text": format!("{SLOW_TEXT} hung-up"), "home": "tasks/repos/t/inbox" })
            .to_string();
        let mut raw = std::net::TcpStream::connect(handle.addr).unwrap();
        write!(
            raw,
            "POST /v1/op/keyed HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {token}\r\n\
             idempotency-key: k\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             \r\n{body}",
            body.len()
        )
        .unwrap();
        wait_until(|| started("hung-up"));
        drop(raw);
        let tasks = || -> i64 {
            db.read(|c| {
                Ok(
                    c.query_row("SELECT count(*) FROM items WHERE kind = 'task'", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap()
        };
        wait_until(|| tasks() == 1);
        wait_until(|| handle.keyed_in_progress() == 0);
        let resent = reqwest::blocking::Client::new()
            .post(format!("http://{}/v1/op/keyed", handle.addr))
            .bearer_auth(&token)
            .header("content-type", "application/json")
            .header("idempotency-key", "k")
            .body(body)
            .send()
            .unwrap();
        assert_eq!(resent.status().as_u16(), 200);
        assert!(resent.text().unwrap().contains("added"));
        assert_eq!(tasks(), 1, "applied once");
        handle.shutdown().unwrap();
    }

    use super::{
        backend_for, call, connection_budget, out_of_resources, Handle, Held, WriteDeadline,
    };

    /// A server thread that ended on its own is visible to the one holding its handle — ended, and
    /// with what it panicked with — so `jkb serve` can exit non-zero instead of sitting on, or
    /// reporting a clean stop, after it stopped serving.
    #[test]
    fn a_server_thread_that_ends_on_its_own_is_seen_and_its_panic_returned() {
        let (stop, _) = tokio::sync::oneshot::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let handle = Handle {
            idem: None,
            waiting: None,
            ingests: None,
            reads: None,
            state: std::sync::Weak::new(),
            addr: "127.0.0.1:1".parse().unwrap(),
            stop: Some(stop),
            thread: Some(std::thread::spawn(move || {
                let _ = go_rx.recv();
                panic!("the accept loop broke");
            })),
        };
        assert!(!handle.has_ended());
        go_tx.send(()).unwrap();
        let started = std::time::Instant::now();
        while !handle.has_ended() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "never ended"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(handle.join(), Err("the accept loop broke".to_owned()));
    }

    /// A writer the test opens and shuts.
    struct Gate(std::sync::Arc<std::sync::atomic::AtomicBool>);

    impl tokio::io::AsyncWrite for Gate {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self.0.load(std::sync::atomic::Ordering::SeqCst) {
                std::task::Poll::Ready(Ok(buf.len()))
            } else {
                std::task::Poll::Pending
            }
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// One `poll_write` of a byte, as its `Poll`.
    async fn write(w: &mut WriteDeadline<Gate>) -> std::task::Poll<std::io::Result<usize>> {
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(tokio::io::AsyncWrite::poll_write(
                std::pin::Pin::new(&mut *w),
                cx,
                b"x",
            ))
        })
        .await
    }

    /// The write deadline measures one stall, not a connection's life: progress disarms it. Without
    /// that, a slow reader making progress, or a keep-alive connection whose earlier answer once had
    /// to wait, was closed the next time a write waited at all.
    #[test]
    fn a_write_deadline_is_reset_by_progress_and_fires_on_a_stall() {
        use std::sync::atomic::Ordering;
        use std::task::Poll;
        // Paused: the sleeps below advance a test clock exactly, so the margins are not at the mercy of a
        // loaded machine.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let open = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut w = WriteDeadline::new(
                Gate(std::sync::Arc::clone(&open)),
                std::time::Duration::from_millis(300),
            );
            assert!(
                write(&mut w).await.is_pending(),
                "a blocked write arms the deadline"
            );
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            open.store(true, Ordering::SeqCst);
            assert!(
                matches!(write(&mut w).await, Poll::Ready(Ok(1))),
                "progress"
            );
            open.store(false, Ordering::SeqCst);
            assert!(write(&mut w).await.is_pending());
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            // 400 ms since the first stall began, 200 ms into this one.
            assert!(
                write(&mut w).await.is_pending(),
                "the earlier stall's deadline was not carried over"
            );
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            match write(&mut w).await {
                Poll::Ready(Err(e)) => assert_eq!(e.kind(), std::io::ErrorKind::TimedOut),
                other => panic!("a stall past the deadline: {other:?}"),
            }
        });
    }

    /// A permit is released only when everything its request started has finished: the call on its
    /// blocking thread, though the client and its handler are gone, and the body hyper writes.
    #[test]
    fn a_permit_outlives_a_cancelled_request_until_its_call_returns() {
        let dir = tempfile::tempdir().unwrap();
        let db = jkb_core::Db::open(dir.path().join("jkb.db")).unwrap();
        // The repo `t` the requests' homes name is one this knowledge base knows.
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let backend = backend_for(
            &db,
            1024 * 1024,
            jkb_api::TimeBudgets::SERVE,
            &super::Hooks::default(),
            None,
        );
        let reads = backend.reads().clone();
        let (held, holding) = std::sync::mpsc::channel();
        let blocker = std::thread::spawn(move || {
            reads
                .read(move |_| {
                    held.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(600));
                    Ok(())
                })
                .unwrap();
        });
        holding.recv().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let budget = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        runtime.block_on(async {
            let permit = std::sync::Arc::new(budget.clone().try_acquire_owned().unwrap());
            let queued = tokio::spawn({
                let backend = backend.clone();
                async move {
                    call(
                        &backend,
                        jkb_api::Request::KbLs {
                            path: None,
                            all: false,
                            recursive: false,
                        },
                        permit,
                        &super::Trace::new(None),
                    )
                    .await
                }
            });
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            queued.abort();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            assert_eq!(
                budget.available_permits(),
                0,
                "the client went away, but its read is still queued on the reader"
            );
        });
        blocker.join().unwrap();
        runtime.block_on(async {
            for _ in 0..50 {
                if budget.available_permits() == 1 {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("the permit was never released after the read ran");
        });

        let permit = std::sync::Arc::new(budget.clone().try_acquire_owned().unwrap());
        let body = Held::new(
            http_body_util::Full::new(bytes::Bytes::from_static(b"answer")),
            Some(permit),
        );
        assert_eq!(
            budget.available_permits(),
            0,
            "held while the body is unwritten"
        );
        drop(body);
        assert_eq!(budget.available_permits(), 1);
    }

    /// The daemon serves the read set on a connection of its own — the `query_only` one, so a write
    /// through it is refused — rather than on the writer every notification waits on.
    #[test]
    fn the_daemon_s_reads_are_served_apart_from_its_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db = jkb_core::Db::open(dir.path().join("jkb.db")).unwrap();
        // The repo `t` the requests' homes name is one this knowledge base knows.
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let backend = backend_for(
            &db,
            1024,
            jkb_api::TimeBudgets::SERVE,
            &super::Hooks::default(),
            None,
        );
        let refused = backend
            .reads()
            .write_txn("t", |c, _| {
                c.execute("DELETE FROM notify_sessions", [])?;
                Ok(())
            })
            .unwrap_err();
        assert!(refused.to_string().contains("readonly"), "{refused}");
    }

    /// A keyed op that panics records nothing: a resend runs it again, rather than waiting forever on
    /// an entry left in progress or being answered with the panic for the key's lifetime.
    #[test]
    fn a_keyed_op_that_panics_runs_again_on_its_resend() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let db = jkb_core::Db::open(dir.path().join("jkb.db")).unwrap();
        // The repo `t` the requests' homes name is one this knowledge base knows.
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let token_path = dir.path().join("token");
        let cfg = super::ServeConfig::new("127.0.0.1:0".parse().unwrap(), token_path.clone());
        let handle = super::spawn(db, &cfg).unwrap();
        let token = crate::token::read(&token_path).unwrap();
        let http = reqwest::blocking::Client::new();
        let send = || {
            http.post(format!("http://{}/v1/op/keyed", handle.addr))
                .bearer_auth(&token)
                .header("content-type", "application/json")
                .header("idempotency-key", "k")
                .body(serde_json::json!({ "op": "task.add", "text": PANIC_TEXT , "home": "tasks/repos/t/inbox" }).to_string())
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .unwrap()
                .status()
                .as_u16()
        };
        let before = PANICS.load(Ordering::SeqCst);
        assert_eq!(send(), 500);
        assert_eq!(handle.keyed_in_progress(), 0, "nothing left running");
        assert_eq!(send(), 500);
        assert_eq!(PANICS.load(Ordering::SeqCst) - before, 2, "the resend ran");
        handle.shutdown().unwrap();
    }

    /// A resend waiting on an original that started and then did not finish — it panicked — is told
    /// `unavailable`, "may have applied", not `busy`: something ran.
    #[test]
    fn a_waiter_on_an_original_that_started_and_failed_is_told_it_may_have_applied() {
        let dir = tempfile::tempdir().unwrap();
        let db = jkb_core::Db::open(dir.path().join("jkb.db")).unwrap();
        // The repo `t` the requests' homes name is one this knowledge base knows.
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let token_path = dir.path().join("token");
        let cfg = super::ServeConfig::new("127.0.0.1:0".parse().unwrap(), token_path.clone());
        let handle = super::spawn(db, &cfg).unwrap();
        let token = crate::token::read(&token_path).unwrap();
        let text = format!("{SLOW_TEXT} {PANIC_TEXT} started-then-failed");
        let send = || {
            let resp = reqwest::blocking::Client::new()
                .post(format!("http://{}/v1/op/keyed", handle.addr))
                .bearer_auth(&token)
                .header("content-type", "application/json")
                .header("idempotency-key", "k")
                .body(serde_json::json!({ "op": "task.add", "text": text , "home": "tasks/repos/t/inbox" }).to_string())
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .unwrap();
            (resp.status().as_u16(), resp.text().unwrap())
        };
        let (first, second) = std::thread::scope(|s| {
            let first = s.spawn(send);
            wait_until(|| started("started-then-failed"));
            let second = s.spawn(send);
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_eq!(first.0, 500, "{first:?}");
        assert_eq!(second.0, 503, "{second:?}");
        assert!(
            second.1.contains("unavailable") && second.1.contains("may have applied"),
            "{second:?}"
        );
        handle.shutdown().unwrap();
    }

    #[test]
    fn only_running_out_of_something_slows_the_accept_loop() {
        let err = |e: Errno| std::io::Error::from_raw_os_error(e.raw_os_error());
        for e in [Errno::MFILE, Errno::NFILE, Errno::NOBUFS, Errno::NOMEM] {
            assert!(out_of_resources(&err(e)), "{e:?}");
        }
        for e in [Errno::CONNABORTED, Errno::CONNRESET, Errno::INTR] {
            assert!(
                !out_of_resources(&err(e)),
                "{e:?}: one connection's failure"
            );
        }
    }

    #[test]
    fn the_connection_cap_leaves_room_for_the_database_under_the_descriptor_limit() {
        use rustix::process::{getrlimit, Resource};
        let budget = connection_budget(usize::MAX);
        let limit = getrlimit(Resource::Nofile);
        if let Some(soft) = limit.current {
            let target = limit.maximum.map_or(4096, |hard| hard.min(4096));
            assert!(
                soft >= target,
                "the soft limit was raised: {soft} < {target}"
            );
            assert!(u64::try_from(budget).unwrap() <= soft.saturating_sub(64).max(8));
        }
        assert_eq!(connection_budget(3), 3, "a smaller cap is kept");
    }
}
