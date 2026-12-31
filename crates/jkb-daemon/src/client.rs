//! [`RemoteBackend`]: the [`jkb_api::Backend`] a process that must not open `jkb.db` uses to reach
//! `jkb serve`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use jkb_api::{ApiError, Backend, ErrorCode, Request, Response};

use crate::token;

/// How long an unreachable daemon is remembered, so a burst of short-lived `jkb` processes (a hook
/// per tool call) pays one connect timeout rather than one each.
pub const UNREACHABLE_FOR: Duration = Duration::from_secs(5);

/// The pauses before each retry of a request whose CONNECT failed: two more tries, about 100 ms and
/// then about 300 ms apart, before the daemon is counted unreachable.
///
/// Measured: the dev container reaching the host daemon at `host.docker.internal:7117`, one TCP
/// connection per call, saw 1–3 isolated connect failures in each of two bursts of 400 and 600
/// sequential `jkb design ls` — every one followed at once by successes, the daemon's pid unchanged.
/// About 0.5% of connects fail transiently (most likely Docker Desktop's port forwarding) while the
/// daemon stays up, and marking it down on the first one failed every client — the per-tool-call
/// attest hook among them — untried for [`UNREACHABLE_FOR`].
///
/// A failed connect is retried whatever the request: no byte reached the daemon, so nothing can be
/// applied twice. A request that connected is resent at most once, and only when it carries an
/// idempotency key ([`ATTEMPT_TIMEOUT`]). Retries and their pauses fit inside the request's own
/// deadline, never beyond it (`send_retrying_connect`).
pub const CONNECT_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(100), Duration::from_millis(300)];

/// How long the first attempt of a keyed call may go unanswered after connecting before it is
/// abandoned and sent once more, with the same `Idempotency-Key`, for the rest of the call's deadline.
///
/// Measured: Claude Code's sandbox proxy stalls about 1 in 200 requests to `jkb serve` for 10–30 s —
/// the request connects and no answer comes back — while a warm answer takes milliseconds. Without a
/// key a resend could apply a write twice, so the client waited out its whole 30 s op timeout. A keyed
/// call goes to `POST /v1/op/keyed`, where the daemon runs the op once and answers every attempt of
/// the key with that one answer (`crate::idempotency`), so the resend is safe.
///
/// - **At most two attempts.** Whatever jkb serve answers the second — a success, `busy`,
///   `unauthorized`, anything — is the call's answer.
/// - **Version skew by construction.** A `jkb serve` older than keys answers the keyed route
///   `bad_request` "no such endpoint" without running the op; the call then makes one unkeyed attempt
///   on `/v1/op`, as before keys existed, never resent.
/// - **Not every call is keyed** ([`RemoteBackend::budget`]): a long op, and a call whose whole
///   deadline is shorter than this (a hook's), make one unkeyed attempt.
///
/// **Residual:** the daemon keeps keys in memory only, so an attempt applied just before a daemon
/// restart and resent after it is applied twice.
pub const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);

/// The header naming a logical call (the daemon's `server::IDEMPOTENCY_KEY`).
const IDEMPOTENCY_KEY: &str = crate::server::IDEMPOTENCY_KEY;

/// The route a keyed call is sent to (the daemon's `server::KEYED_PATH`).
const KEYED_PATH: &str = crate::server::KEYED_PATH;

/// What one call may spend, from [`RemoteBackend::budget`] — the one place it is decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Budget {
    /// How long the daemon may hold an `mq.poll` with nothing to hand over.
    wait: Duration,
    /// The whole call, every attempt and pause included.
    total: Duration,
    /// How long the first attempt may go unanswered before the call is sent once more, keyed; `None`
    /// for a call that is not keyed, and never resent after it connected.
    resend_after: Option<Duration>,
}

/// A fresh 128-bit `Idempotency-Key`, hex. `None` when the system has no randomness to give, and the
/// call is then sent without one — and so never resent after it connected.
fn idempotency_key() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).ok()?;
    Some(bytes.iter().fold(String::with_capacity(32), |mut s, b| {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
        s
    }))
}

/// An answer as read: its status, and its body or the error reading it.
type Read = (reqwest::StatusCode, reqwest::Result<bytes::Bytes>);

fn read(resp: reqwest::blocking::Response) -> Read {
    let status = resp.status();
    (status, resp.bytes())
}

/// What hyper's error says when a write of the request to the connection failed — its headers or its
/// body: hyper reports every failed flush of the request so, and a reset while reading the answer as
/// an I/O error instead. hyper exposes no predicate for it, so its text is matched; the tests
/// `a_reset_while_the_body_is_written_falls_back` and `a_reset_after_the_body_was_sent_is_not_a_fallback`
/// pin both sides of it against the locked hyper.
const HYPER_WRITE_FAILED: &str = "error writing a body to connection";

/// Whether a send failed writing its request because the peer had closed the connection, so the
/// daemon cannot have read the whole body, and so cannot have run the op: it parses and runs a
/// request only once its body is read. What a `jkb serve` older than keys does to a large keyed
/// request: it refuses the unknown route before reading the body, and if it closes with the rest
/// unread its kernel resets the connection, so a client still writing gets an error in place of the
/// `no such endpoint`. Two errors say so:
///
/// - `EPIPE`, which only a write gets, wherever it is in the chain (8 of 40 calls over loopback with
///   a 600 KB body to a real `jkb serve` asked for a route it lacks).
/// - `ECONNRESET`, but only as the cause of hyper's [`HYPER_WRITE_FAILED`]: a write that failed left
///   its own bytes undelivered, so the body never arrived whole. This is how the reset reached the
///   merge queue's gate and a loaded fast-tier run, and 88 of 100 resets of a 1 MB write in
///   `a_reset_while_the_body_is_written_falls_back` (Linux, loopback); the call was `unavailable`
///   each time before it was accepted.
///
/// A reset reaching the client's read of the answer is never one, though hyper reads while it
/// writes, so a reset mid-write can reach the read first (the other 12 of those 100): the client
/// cannot tell it from a reset after the daemon read the whole request, ran it and lost only the
/// answer, so falling back could run the op twice. That call is `unavailable`.
fn body_write_broken(e: &reqwest::Error) -> bool {
    let mut parent: Option<&(dyn std::error::Error + 'static)> = None;
    let mut source = std::error::Error::source(e);
    while let Some(err) = source {
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::BrokenPipe => return true,
                std::io::ErrorKind::ConnectionReset
                    if parent
                        .and_then(|p| p.downcast_ref::<hyper::Error>())
                        .is_some_and(|h| h.to_string() == HYPER_WRITE_FAILED) =>
                {
                    return true
                }
                _ => {}
            }
        }
        parent = Some(err);
        source = err.source();
    }
    false
}

/// `e` and every error under it, joined by `: ` — reqwest's own text stops at "error sending request
/// for url (…)", which says nothing of whether the connect was refused, timed out, or connected and
/// went unanswered, and so nothing of why a call failed. A cause already in the text above it is
/// not repeated.
fn with_causes(e: &(dyn std::error::Error + 'static)) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let line = cause.to_string();
        if !text.contains(&line) {
            text.push_str(": ");
            text.push_str(&line);
        }
        source = cause.source();
    }
    text
}

/// Whether jkb serve refused a request `busy`: nothing ran.
fn is_busy((status, bytes): &Read) -> bool {
    *status == reqwest::StatusCode::SERVICE_UNAVAILABLE
        && bytes
            .as_ref()
            .ok()
            .and_then(|b| serde_json::from_slice::<ApiError>(b).ok())
            .is_some_and(|e| e.code == ErrorCode::Busy)
}

/// The answer a keyed call gives when its resend was refused as if nothing ran — while its first
/// attempt, which connected, is unaccounted for. `unavailable`, never `busy`: a caller told `busy`
/// retries under a fresh key, and the write lands twice.
fn first_may_have_applied() -> Read {
    let refusal = ApiError::with_code(
        ErrorCode::Unavailable,
        "jkb serve did not answer the first attempt, and refused the resend; the first attempt may \
         have applied",
    );
    (
        reqwest::StatusCode::SERVICE_UNAVAILABLE,
        Ok(bytes::Bytes::from(
            serde_json::to_vec(&refusal).unwrap_or_default(),
        )),
    )
}

/// Whether jkb serve refused the keyed route as an endpoint it does not have — a daemon older than
/// keys, which did not run the op.
fn no_such_endpoint((status, bytes): &Read) -> bool {
    *status == reqwest::StatusCode::BAD_REQUEST
        && bytes
            .as_ref()
            .ok()
            .and_then(|b| serde_json::from_slice::<ApiError>(b).ok())
            .is_some_and(|e| {
                e.code == ErrorCode::BadRequest && e.message.starts_with("no such endpoint")
            })
}

/// Serves requests by calling a `jkb serve` daemon over HTTP.
pub struct RemoteBackend {
    base: String,
    token_file: PathBuf,
    token: Mutex<Option<String>>,
    /// A token given outright — a role grant or a harness ticket (D52.3) — sent in place of the
    /// token file's, and never re-read: it does not rotate with the daemon.
    fixed: Option<String>,
    client: reqwest::blocking::Client,
    /// The client's connect timeout, which a retry must have room for before its deadline.
    connect: Duration,
    poll_wait: Duration,
    /// How long a request may take beyond any long-poll wait.
    op_timeout: Duration,
    /// [`ATTEMPT_TIMEOUT`], shortened by tests.
    attempt_timeout: Duration,
    down_marker: Option<PathBuf>,
    /// Where a timed-out call is logged ([`RemoteBackend::with_timeout_log`]).
    timeout_log: Option<crate::log::LogFile>,
}

/// About how large the clients' timeout log grows before it is rolled over to `<name>.1`.
pub const TIMEOUT_LOG_CAP: u64 = 1024 * 1024;

fn http_client(connect: Duration) -> Result<reqwest::blocking::Client, ApiError> {
    reqwest::blocking::Client::builder()
        .connect_timeout(connect)
        .build()
        .map_err(|e| ApiError::with_code(ErrorCode::Internal, e.to_string()))
}

impl RemoteBackend {
    /// A backend for the daemon at `base` (e.g. `http://127.0.0.1:7117`), authenticating with the
    /// token in `token_file`.
    ///
    /// # Errors
    /// An [`ErrorCode::Internal`] error if the HTTP client cannot be built.
    pub fn new(base: &str, token_file: PathBuf) -> Result<Self, ApiError> {
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            token_file,
            token: Mutex::new(None),
            fixed: None,
            client: http_client(Duration::from_secs(1))?,
            connect: Duration::from_secs(1),
            poll_wait: Duration::from_secs(2),
            op_timeout: Duration::from_secs(30),
            attempt_timeout: ATTEMPT_TIMEOUT,
            down_marker: None,
            timeout_log: None,
        })
    }

    /// Tighter deadlines, for a caller that must not be held up — a Claude Code hook, which runs on
    /// every tool call and blocks the session while it runs: at most `connect` to connect and `total`
    /// for a whole request (beyond any long-poll wait).
    ///
    /// # Errors
    /// An [`ErrorCode::Internal`] error if the HTTP client cannot be rebuilt.
    pub fn with_deadlines(mut self, connect: Duration, total: Duration) -> Result<Self, ApiError> {
        self.client = http_client(connect)?;
        self.connect = connect;
        self.op_timeout = total;
        Ok(self)
    }

    /// How long an `mq.poll` may be held by the daemon when it has nothing to hand over.
    #[must_use]
    pub const fn with_poll_wait(mut self, wait: Duration) -> Self {
        self.poll_wait = wait;
        self
    }

    /// A file whose recent modification means "the daemon was unreachable just now": touched on a
    /// failed connect, removed on success, and consulted before trying, across processes.
    #[must_use]
    pub fn with_down_marker(mut self, marker: PathBuf) -> Self {
        self.down_marker = Some(marker);
        self
    }

    /// Log every call that times out to `path` — size-capped ([`TIMEOUT_LOG_CAP`]) and stamped as
    /// `serve.log` and the daemon's op log are ([`crate::log`]), so a client's timeout can be set beside
    /// the daemon's line for the same moment. A line names the op and how long the call had waited,
    /// never its token or body: `<stamp> pid <n> jkb client: <op> timed out after <ms> ms (<which>)`.
    /// Never written through a link ([`crate::log::LogFile`]).
    #[must_use]
    pub fn with_timeout_log(mut self, log: crate::log::LogFile) -> Self {
        self.timeout_log = Some(log);
        self
    }

    /// Log that `op`'s call timed out `waited` after it began, at the step `which` names.
    fn timed_out(&self, op: &str, waited: Duration, which: &str) {
        if let Some(log) = &self.timeout_log {
            crate::log::append_capped(
                log,
                TIMEOUT_LOG_CAP,
                &crate::log::line(&format!(
                    "jkb client: {op} timed out after {} ms ({which})",
                    waited.as_millis()
                )),
            );
        }
    }

    /// Authenticate with `token` instead of the token file's: a role grant, the dev container's
    /// credential, or a harness ticket. The daemon serves the caller it names, held to its role.
    #[must_use]
    pub fn with_token(mut self, token: String) -> Self {
        self.fixed = Some(token);
        self
    }

    fn token(&self, fresh: bool) -> Result<String, ApiError> {
        if let Some(t) = &self.fixed {
            return Ok(t.clone());
        }
        let mut cached = self
            .token
            .lock()
            .map_err(|_| ApiError::with_code(ErrorCode::Internal, "token lock poisoned"))?;
        if fresh || cached.is_none() {
            *cached = Some(token::read(&self.token_file).map_err(|e| {
                ApiError::with_code(
                    ErrorCode::Unavailable,
                    format!("no daemon token ({e}); is jkb serve running on the host?"),
                )
            })?);
        }
        cached
            .clone()
            .ok_or_else(|| ApiError::with_code(ErrorCode::Internal, "no token"))
    }

    fn recently_unreachable(&self) -> bool {
        self.down_marker
            .as_ref()
            .and_then(|m| std::fs::metadata(m).ok())
            .and_then(|meta| meta.modified().ok())
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .is_some_and(|age| age < UNREACHABLE_FOR)
    }

    fn mark_unreachable(&self, down: bool) {
        let Some(marker) = &self.down_marker else {
            return;
        };
        if down {
            if let Some(dir) = marker.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(marker, b"");
        } else {
            let _ = std::fs::remove_file(marker);
        }
    }

    /// What `request` may spend: its long-poll wait, its whole deadline, and whether it is keyed —
    /// how long its first attempt may go unanswered before it is sent once more. The one place an op's
    /// budget is decided, so no call site can forget it.
    ///
    /// Unkeyed, one attempt with the whole deadline: an op that does not mutate, which a resend could
    /// not apply twice and whose answer is not worth recording; a **long** op — one given more than the plain
    /// [`RemoteBackend::with_deadlines`] total, `mq.poll`, which the daemon may hold for its wait, and
    /// `ingest.text`, whose capture of a body at the cap holds the writer about half a second and whose
    /// resend could only queue behind it — and a call whose whole deadline is no longer than the
    /// attempt budget (a hook's, whose `TOTAL` is 1 s), which would have no time to resend.
    fn budget(&self, request: &Request) -> Budget {
        let wait = match request {
            Request::MqPoll { .. } => self.poll_wait,
            _ => Duration::ZERO,
        };
        let total = wait + self.op_timeout;
        let long = total > self.op_timeout || matches!(request, Request::IngestText(_));
        // Only an op that mutates is keyed (`Request::mutates`, the one place ops are classed so): a
        // resent read could not apply anything twice, and its answer — up to a read's whole budget —
        // would crowd the writes' out of the daemon's store.
        let mutates = request.mutates();
        Budget {
            wait,
            total,
            resend_after: (mutates && !long && self.attempt_timeout < total)
                .then_some(self.attempt_timeout),
        }
    }

    /// Send `request`, keyed with `key` when it is one to resend ([`ATTEMPT_TIMEOUT`]): to the keyed
    /// route for at most the attempt budget, and once more, with the same key, for the rest of the
    /// deadline if that attempt connected and went unanswered. A daemon without the keyed route gets
    /// one unkeyed attempt instead.
    fn send(&self, request: &Request, token: &str, key: Option<&str>) -> Result<Read, ApiError> {
        let budget = self.budget(request);
        let began = Instant::now();
        let deadline = began + budget.total;
        let left = || deadline.saturating_duration_since(Instant::now());
        let url = if budget.wait.is_zero() {
            format!("{}/v1/op", self.base)
        } else {
            format!("{}/v1/op?wait_ms={}", self.base, budget.wait.as_millis())
        };
        // Refused here, before any of it is sent: the daemon refuses a body past its cap by closing the
        // connection mid-upload, and a body many times the cap then read as a daemon out of reach.
        let body = serde_json::to_vec(request)
            .map_err(|e| ApiError::with_code(ErrorCode::Internal, e.to_string()))?;
        if body.len() > crate::MAX_BODY_BYTES {
            return Err(ApiError::with_code(
                ErrorCode::TooLarge,
                format!(
                    "a {}-byte request, more than the {} bytes jkb serve accepts in one",
                    body.len(),
                    crate::MAX_BODY_BYTES
                ),
            ));
        }
        // Shared, so each attempt's copy is a reference count rather than the body again.
        let body = bytes::Bytes::from(body);
        let unkeyed = |left: Duration| {
            self.client
                .post(&url)
                .bearer_auth(token)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.clone())
                .timeout(left)
        };
        let keyed_url = format!("{}{KEYED_PATH}", self.base);
        let keyed = |key: &str, timeout: Duration| {
            self.client
                .post(&keyed_url)
                .bearer_auth(token)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .header(IDEMPOTENCY_KEY, key)
                .body(body.clone())
                .timeout(timeout)
        };
        let op = request.op();
        let (sent, connected) = match (key, budget.resend_after) {
            (Some(key), Some(after)) => {
                self.send_keyed(&left, after, |left| keyed(key, left), unkeyed, &|| {
                    self.timed_out(op, began.elapsed(), "first keyed attempt; sent once more");
                })
            }
            _ => (self.send_retrying_connect(left(), unkeyed).map(read), false),
        };
        match &sent {
            Err(e) if e.is_timeout() => {
                let which = if e.is_connect() {
                    "connecting"
                } else {
                    "no answer"
                };
                self.timed_out(op, began.elapsed(), which);
            }
            Ok((_, Err(e))) if e.is_timeout() => {
                self.timed_out(op, began.elapsed(), "the answer's body stalled");
            }
            _ => {}
        }
        sent.map_err(|e| {
            // Only a failed CONNECT means the daemon is out of reach — refused, or the connect
            // timeout, which reqwest reports as a connect error. A request that connected and
            // then ran past its deadline reached a daemon that is busy (a write lock held by
            // another process), and marking that down made every other client — a hook for a
            // permission prompt among them — give up without trying for the next few seconds.
            // A connect error here is the last attempt's: its retries ran out, or the deadline left
            // no room for another — and it counts only if no earlier attempt connected.
            let message = format!(
                "cannot reach jkb serve at {}: {}",
                self.base,
                with_causes(&e)
            );
            if e.is_connect() && !connected {
                self.mark_unreachable(true);
                ApiError::daemon_down(message)
            } else {
                ApiError::with_code(ErrorCode::Unavailable, message)
            }
        })
    }

    /// A keyed call's attempts — `keyed` builds one with its timeout, `unkeyed` the fallback — and
    /// whether any of them reached the daemon:
    ///
    /// 1. To the keyed route for at most `after`.
    /// 2. If the keyed route is not there — `no such endpoint` from a `jkb serve` older than keys, or
    ///    the body cut off mid-write ([`body_write_broken`]), since such a daemon refuses an unknown
    ///    route before reading the body — one unkeyed attempt for the rest of the deadline. Nothing
    ///    ran: an endpoint the daemon does not have runs nothing.
    /// 3. If it connected and timed out — sending, or reading its answer's body — once more under the
    ///    same key for the rest of the deadline. From here the first attempt is unaccounted for: it
    ///    may have applied. So an answer to the resend that would say "nothing ran" — `busy`, `no such
    ///    endpoint` (a daemon replaced by an older one), a body cut off mid-write — is not relayed, and
    ///    nothing falls back: the call is `unavailable`, "the first attempt may have applied"
    ///    ([`first_may_have_applied`]). Any other answer is final.
    ///
    /// `resending` is called as the first attempt is abandoned for the second: a timeout the call's
    /// own answer does not show.
    fn send_keyed(
        &self,
        left: &dyn Fn() -> Duration,
        after: Duration,
        keyed: impl Fn(Duration) -> reqwest::blocking::RequestBuilder,
        unkeyed: impl Fn(Duration) -> reqwest::blocking::RequestBuilder,
        resending: &dyn Fn(),
    ) -> (reqwest::Result<Read>, bool) {
        let fallback = || self.send_retrying_connect(left(), &unkeyed).map(read);
        match self.send_retrying_connect(left(), |left| keyed(left.min(after))) {
            Ok(resp) => match read(resp) {
                answer if no_such_endpoint(&answer) => return (fallback(), true),
                // Answered, and its body stalled: as a stalled answer, resent.
                (_, Err(e)) if e.is_timeout() && !left().is_zero() => {}
                answer => return (Ok(answer), true),
            },
            Err(e) if body_write_broken(&e) => return (fallback(), true),
            Err(e) if e.is_timeout() && !e.is_connect() && !left().is_zero() => {}
            Err(e) => return (Err(e), false),
        }
        resending();
        // Connected and unanswered past the attempt budget: abandoned, and sent once more under the
        // same key.
        match self.send_retrying_connect(left(), &keyed).map(read) {
            Ok(answer) if no_such_endpoint(&answer) || is_busy(&answer) => {
                (Ok(first_may_have_applied()), true)
            }
            Err(e) if body_write_broken(&e) => (Ok(first_may_have_applied()), true),
            other => (other, true),
        }
    }

    /// Send the request `build` makes, building and sending it again after each of
    /// [`CONNECT_RETRY_DELAYS`] while the failure is a failed connect — and only then: any other
    /// error, a timeout after connecting among them, is returned at once. The one place the retry
    /// rule lives.
    ///
    /// The whole of it, retries and their pauses included, is held to ONE deadline, `budget` from
    /// now: `build` is handed the time left, for the attempt's own timeout, and a retry whose pause
    /// and connect timeout would not fit before the deadline is not made. Each attempt given a fresh
    /// budget ran a hook's request to about twice its `TOTAL` — past Claude Code's `SessionEnd`
    /// budget — when a failed connect was followed by a slow answer.
    fn send_retrying_connect(
        &self,
        budget: Duration,
        build: impl Fn(Duration) -> reqwest::blocking::RequestBuilder,
    ) -> reqwest::Result<reqwest::blocking::Response> {
        let deadline = Instant::now() + budget;
        let mut delays = CONNECT_RETRY_DELAYS.iter();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match build(left).send() {
                Err(e) if e.is_connect() => match delays.next() {
                    Some(delay) if Instant::now() + *delay + self.connect <= deadline => {
                        std::thread::sleep(*delay);
                    }
                    // Out of retries, or of room for one: later pauses are only longer.
                    _ => return Err(e),
                },
                other => return other,
            }
        }
    }

    /// `GET /v1/hello`: the daemon's protocol, schema and op list.
    ///
    /// # Errors
    /// [`ErrorCode::Unavailable`] when unreachable, or the daemon's refusal.
    pub fn hello(&self) -> Result<serde_json::Value, ApiError> {
        let token = self.token(false)?;
        let url = format!("{}/v1/hello", self.base);
        let resp = self
            .send_retrying_connect(Duration::from_secs(5), |left| {
                self.client.get(&url).bearer_auth(&token).timeout(left)
            })
            .map_err(|e| ApiError::with_code(ErrorCode::Unavailable, e.to_string()))?;
        decode(read(resp)).map_err(|(e, _)| e)
    }

    /// One request, decoded, with the down marker kept honest: set when jkb serve did not answer
    /// (no connection, or something in the way answered instead), cleared when it did.
    fn attempt(
        &self,
        request: &Request,
        token: &str,
        key: Option<&str>,
    ) -> Result<Response, ApiError> {
        let result = decode(self.send(request, token, key)?);
        self.mark_unreachable(matches!(result, Err((_, Answered::NotJkb))));
        result.map_err(|(e, answered)| match answered {
            Answered::NotJkb => ApiError::daemon_down(e.message),
            Answered::Jkb | Answered::Cut => e,
        })
    }
}

/// Who produced an error.
enum Answered {
    /// jkb serve itself: the body is its `ApiError`.
    Jkb,
    /// Something else — a proxy between here and the host saying the daemon is down, say.
    NotJkb,
    /// An answer whose body could not be read — it stalled, or the connection dropped mid-way.
    Cut,
}

fn decode<T: serde::de::DeserializeOwned>(
    (status, bytes): Read,
) -> Result<T, (ApiError, Answered)> {
    // The answer began, so something was reached: not a daemon out of reach, and the down marker is
    // left alone, like any slow answer.
    let bytes = bytes.map_err(|e| {
        (
            ApiError::with_code(ErrorCode::Unavailable, e.to_string()),
            Answered::Cut,
        )
    })?;
    if status.is_success() {
        return serde_json::from_slice(&bytes).map_err(|e| {
            (
                ApiError::with_code(ErrorCode::Internal, format!("unreadable response: {e}")),
                Answered::Jkb,
            )
        });
    }
    match serde_json::from_slice::<ApiError>(&bytes) {
        Ok(e) => Err((e, Answered::Jkb)),
        // Not jkb serve's answer, so not a refusal of the request: the daemon is out of reach.
        Err(_) => Err((
            ApiError::with_code(
                ErrorCode::Unavailable,
                format!(
                    "HTTP {status} from something other than jkb serve (a proxy?): {}",
                    String::from_utf8_lossy(&bytes)
                        .chars()
                        .take(200)
                        .collect::<String>()
                ),
            ),
            Answered::NotJkb,
        )),
    }
}

impl Backend for RemoteBackend {
    fn schema_newer_clears(&self) -> bool {
        true
    }

    fn call(&self, request: Request) -> Result<Response, ApiError> {
        if self.recently_unreachable() {
            return Err(ApiError::daemon_down(format!(
                "jkb serve at {} was unreachable less than {}s ago",
                self.base,
                UNREACHABLE_FOR.as_secs()
            )));
        }
        // The token rotates each time the daemon starts: one retry with a freshly read token, and only
        // when jkb serve itself said `unauthorized` (not any 401), so a wrong token is never retried
        // in a loop. jkb serve writes its token before it answers anything, so a re-read after its
        // refusal finds the new daemon's token or none newer: the one re-read is the whole re-auth,
        // on every call — a waiter that crosses several restarts re-reads at each.
        // One key for the whole call, every attempt of it: the daemon answers a repeat from the first
        // one's answer (`crate::idempotency`). Only a call that may be resent is keyed.
        let key = self
            .budget(&request)
            .resend_after
            .and_then(|_| idempotency_key());
        let key = key.as_deref();
        let held = self.token(false)?;
        match self.attempt(&request, &held, key) {
            // A fixed token does not rotate, so there is nothing fresher to retry with.
            Err(e) if e.code == ErrorCode::Unauthorized && self.fixed.is_none() => {
                let fresh = self.token(true)?;
                if fresh == held {
                    // Resending the token just refused would only be refused again.
                    return Err(self.refused_again(e, "holds no newer token to retry with"));
                }
                self.attempt(&request, &fresh, key).map_err(|e| {
                    if e.code == ErrorCode::Unauthorized {
                        self.refused_again(e, "was re-read, and its token was refused too")
                    } else {
                        e
                    }
                })
            }
            other => other,
        }
    }
}

impl RemoteBackend {
    /// `refusal`, which the token file's re-read could not get past, saying so: the file is the one
    /// source this client re-reads, so what it found there is the end of what it can try.
    fn refused_again(&self, mut refusal: ApiError, found: &str) -> ApiError {
        refusal.message = format!(
            "{} — the token file {} {found}",
            refusal.message,
            self.token_file.display()
        );
        refusal
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use jkb_api::{Backend as _, Request, Response};

    use super::RemoteBackend;

    /// What a stub does with a request it accepted, by its index.
    #[derive(Clone, Copy)]
    enum Then {
        /// Read the request and never answer.
        Swallow,
        /// Answer after this long.
        AnswerAfter(Duration),
        /// Refuse it `busy`, as jkb serve does.
        Busy,
        /// Refuse it `read_timeout` (503), as jkb serve does a read stopped past its lane's budget.
        ReadTimeout,
        /// A proxy's 502, not jkb serve's.
        Gateway,
        /// The headers and the start of the body, then nothing.
        HeadersThenStall,
        /// `no such endpoint`, as a `jkb serve` older than keys answers the keyed route.
        NoSuchEndpoint,
        /// The headers read and the body not, then the connection closed at once with the rest
        /// unread, so the kernel resets it while the client is still writing: the abortive close a
        /// `jkb serve` older than keys can make when it refuses a large keyed request unread.
        ResetMidBody,
        /// The whole request read but its last byte, then the connection closed with that byte
        /// unread — a reset once the client has written all of it and waits for the answer. Needs a
        /// body past the head's first read, which takes up to 8 KB of it.
        ResetAfterBody,
    }

    fn http(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// One request a stub saw: its path, and its `Idempotency-Key`.
    type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

    /// Read a request's head, up to its blank line: its lowercased text, and how many bytes of its
    /// body came with it.
    fn read_head(stream: &mut TcpStream) -> (String, usize) {
        let mut got = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
                return (head, got.len() - end - 4);
            }
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return (String::from_utf8_lossy(&got).to_ascii_lowercase(), 0),
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
        }
    }

    /// Read and discard `n` more bytes, or until the client stops sending.
    fn discard(stream: &mut TcpStream, n: usize) {
        let _ = std::io::copy(&mut (&*stream).take(n as u64), &mut std::io::sink());
    }

    /// A stub HTTP server. Each request gets what `plan` says by its index (the last for any past the
    /// list) — except that an `old` stub, a `jkb serve` from before keys, answers the keyed route
    /// `no such endpoint` as that daemon does. The stub reads each request's whole body before it
    /// answers, a refusal included, as `jkb serve` does for a body past its limit: a stub that
    /// answered with the body unread would close with it unread, and the reset that sends can drop
    /// the answer before the client reads it — the reset is a stub of its own, [`Then::ResetMidBody`].
    fn stub(plan: Vec<Then>, old: bool) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Seen::default();
        let log = Arc::clone(&seen);
        let answer = serde_json::to_string(&Response::Position { position: 1 }).unwrap();
        let refusal = |code, why: &str| {
            serde_json::to_string(&jkb_api::ApiError::with_code(code, why)).unwrap()
        };
        let busy = refusal(jkb_api::ErrorCode::Busy, "at its concurrency limit");
        let read_timeout = refusal(
            jkb_api::ErrorCode::ReadTimeout,
            "session.summary ran past its 15 s read budget and was stopped",
        );
        let no_such = refusal(
            jkb_api::ErrorCode::BadRequest,
            "no such endpoint: POST /v1/op/keyed",
        );
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let (text, came) = read_head(&mut stream);
                let body = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|n| n.trim().parse::<usize>().ok())
                    .unwrap_or(0)
                    .saturating_sub(came);
                let path = text
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let key = text
                    .lines()
                    .find_map(|l| l.strip_prefix("idempotency-key:"))
                    .map(|k| k.trim().to_owned());
                let i = {
                    let mut log = log.lock().unwrap();
                    log.push((path.clone(), key));
                    log.len() - 1
                };
                let then = plan[i.min(plan.len() - 1)];
                match then {
                    Then::ResetMidBody => {
                        drop(stream);
                        continue;
                    }
                    Then::ResetAfterBody => {
                        discard(&mut stream, body.saturating_sub(1));
                        // Long enough for the client to finish writing and wait on the answer.
                        std::thread::sleep(Duration::from_millis(100));
                        drop(stream);
                        continue;
                    }
                    _ => discard(&mut stream, body),
                }
                if old && path == "/v1/op/keyed" {
                    let _ = stream.write_all(http("400 Bad Request", &no_such).as_bytes());
                    continue;
                }
                match then {
                    Then::ResetMidBody | Then::ResetAfterBody => unreachable!("answered above"),
                    Then::Swallow => held.push(stream),
                    Then::HeadersThenStall => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                              Content-Length: 100\r\n\r\n{\"pos",
                        );
                        held.push(stream);
                    }
                    Then::NoSuchEndpoint => {
                        let _ = stream.write_all(http("400 Bad Request", &no_such).as_bytes());
                    }
                    Then::Gateway => {
                        let _ = stream.write_all(http("502 Bad Gateway", "Bad Gateway").as_bytes());
                    }
                    Then::Busy => {
                        let _ = stream.write_all(http("503 Service Unavailable", &busy).as_bytes());
                    }
                    Then::ReadTimeout => {
                        let _ = stream
                            .write_all(http("503 Service Unavailable", &read_timeout).as_bytes());
                    }
                    Then::AnswerAfter(after) => {
                        let reply = http("200 OK", &answer);
                        std::thread::spawn(move || {
                            std::thread::sleep(after);
                            let _ = stream.write_all(reply.as_bytes());
                        });
                    }
                }
            }
        });
        (base, seen)
    }

    fn client(base: &str, dir: &tempfile::TempDir, attempt: Duration) -> RemoteBackend {
        let token = dir.path().join("token");
        crate::token::write(&token, "t").unwrap();
        let mut c = RemoteBackend::new(base, token).unwrap();
        c.attempt_timeout = attempt;
        c
    }

    fn ingest() -> Request {
        Request::IngestText(jkb_api::ingest::IngestAsk {
            text: "t".into(),
            mime: "text/plain".into(),
            namespace: "inbox".into(),
            raw: None,
        })
    }

    /// An op that mutates, so a call of it is keyed.
    fn write() -> Request {
        Request::MqAck {
            topic: "t".into(),
            group: "g".into(),
            seq: 1,
        }
    }

    fn poll() -> Request {
        Request::MqPoll {
            topic: "t".into(),
            group: "g".into(),
            max: 1,
            after: None,
        }
    }

    /// A call that could not reach the daemon says how: a refused connect and a request that connected
    /// and went unanswered read differently. reqwest's own text — "error sending request for url" —
    /// was all the attestation hook's log held for either, so a dropped ticket could not be traced to
    /// its cause.
    #[test]
    fn a_daemon_out_of_reach_is_reported_with_its_cause() {
        let dir = tempfile::tempdir().unwrap();
        let deadlines = |c: RemoteBackend| {
            c.with_deadlines(Duration::from_millis(200), Duration::from_millis(600))
                .unwrap()
        };
        let closed = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let refused = deadlines(client(&format!("http://{closed}"), &dir, Duration::MAX))
            .call(poll())
            .unwrap_err();
        assert_eq!(refused.code, jkb_api::ErrorCode::Unavailable);
        assert!(
            refused.message.contains("cannot reach jkb serve")
                && refused.message.to_ascii_lowercase().contains("refused"),
            "{}",
            refused.message
        );
        let (base, _) = stub(vec![Then::Swallow], false);
        let stalled = deadlines(client(&base, &dir, Duration::MAX))
            .call(write())
            .unwrap_err();
        assert!(
            stalled.message.contains("cannot reach jkb serve")
                && stalled.message.to_ascii_lowercase().contains("timed out"),
            "{}",
            stalled.message
        );
    }

    /// Only a daemon that is DOWN is reported so (`ApiError::daemon_down`): a refused connect, the
    /// down marker's short-circuit that follows it, and something other than jkb serve answering.
    /// A request that connected and went unanswered, and jkb serve's own `busy`, reached a daemon
    /// that is up — the case the attestation hook backs off for and the others it does not.
    #[test]
    fn only_a_daemon_out_of_reach_is_reported_down() {
        use jkb_api::ErrorCode;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("unreachable");
        let hook = |base: &str| {
            client(base, &dir, Duration::MAX)
                .with_deadlines(Duration::from_millis(200), Duration::from_millis(400))
                .unwrap()
                .with_down_marker(marker.clone())
        };
        let closed = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let refused = hook(&format!("http://{closed}"))
            .call(Request::NotifyOpenSessions {})
            .unwrap_err();
        assert!(refused.daemon_down, "{refused:?}");
        assert!(marker.exists());
        // The marker short-circuits the next call, which tries nothing.
        let (base, seen) = stub(vec![Then::AnswerAfter(Duration::ZERO)], false);
        let skipped = hook(&base)
            .call(Request::NotifyOpenSessions {})
            .unwrap_err();
        assert!(skipped.daemon_down, "{skipped:?}");
        assert!(
            skipped.message.contains("unreachable less than"),
            "{skipped:?}"
        );
        assert!(seen.lock().unwrap().is_empty());
        std::fs::remove_file(&marker).unwrap();

        for (name, then, code, down) in [
            (
                "stalled after connecting",
                Then::Swallow,
                ErrorCode::Unavailable,
                false,
            ),
            ("busy", Then::Busy, ErrorCode::Busy, false),
            // A read stopped past its budget is relayed, and not retried: resending at once would
            // repeat the same long read.
            (
                "read_timeout",
                Then::ReadTimeout,
                ErrorCode::ReadTimeout,
                false,
            ),
            ("a proxy's 502", Then::Gateway, ErrorCode::Unavailable, true),
        ] {
            let (base, seen) = stub(vec![then], false);
            let err = hook(&base)
                .call(Request::NotifyOpenSessions {})
                .unwrap_err();
            assert_eq!(err.code, code, "{name}: {err:?}");
            assert_eq!(err.daemon_down, down, "{name}: {err:?}");
            if code == ErrorCode::ReadTimeout {
                assert_eq!(seen.lock().unwrap().len(), 1, "{name}: sent once");
            }
            let _ = std::fs::remove_file(&marker);
        }
    }

    /// Every timeout is logged, stamped as `serve.log` is, with the op and how long the call had
    /// waited: a keyed call's abandoned first attempt, and a call that ran out of time. A call that
    /// was answered logs nothing, and no line holds the token or the request.
    #[test]
    fn each_timeout_is_logged_with_its_op_and_its_wait() {
        let dir = tempfile::tempdir().unwrap();
        let log = crate::log::LogFile::new(dir.path(), "logs/client-timeouts.log");
        let lines = || {
            std::fs::read_to_string(log.path())
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let (base, _) = stub(
            vec![Then::Swallow, Then::AnswerAfter(Duration::ZERO)],
            false,
        );
        let c = client(&base, &dir, Duration::from_millis(200)).with_timeout_log(log.clone());
        c.call(write()).unwrap();
        let said = lines();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].contains(" jkb client: mq.ack timed out after ")
                && said[0].ends_with(" ms (first keyed attempt; sent once more)"),
            "{said:?}"
        );
        let stamp = said[0].split(' ').next().unwrap();
        assert!(
            chrono::DateTime::parse_from_rfc3339(stamp).is_ok(),
            "{said:?}"
        );

        let (base, _) = stub(vec![Then::Swallow], false);
        let c = client(&base, &dir, Duration::MAX)
            .with_deadlines(Duration::from_millis(200), Duration::from_millis(300))
            .unwrap()
            .with_timeout_log(log.clone());
        c.call(Request::NotifyOpenSessions {}).unwrap_err();
        let said = lines();
        assert_eq!(said.len(), 2, "{said:?}");
        let waited: u64 = said[1]
            .split("timed out after ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .and_then(|ms| ms.parse().ok())
            .unwrap();
        assert!(
            said[1].contains("jkb client: notify.open_sessions timed out after")
                && said[1].ends_with("(no answer)")
                && (300..1300).contains(&waited),
            "{said:?}"
        );
        assert!(
            !said
                .iter()
                .any(|l| l.contains("Bearer") || l.contains("\"t\"")),
            "{said:?}"
        );
    }

    /// A stalled first attempt gets exactly one resend, on the keyed route under the same key, sent
    /// once the attempt budget runs out.
    #[test]
    fn a_stall_gets_one_resend_with_the_same_key_on_the_keyed_route() {
        let dir = tempfile::tempdir().unwrap();
        let attempt = Duration::from_millis(300);
        let (base, seen) = stub(
            vec![Then::Swallow, Then::AnswerAfter(Duration::ZERO)],
            false,
        );
        let c = client(&base, &dir, attempt);
        let started = Instant::now();
        assert_eq!(c.call(write()).unwrap(), Response::Position { position: 1 });
        let took = started.elapsed();
        assert!(
            took >= attempt && took < attempt + Duration::from_secs(1),
            "answered at about the attempt budget: {took:?}"
        );
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "{seen:?}");
        let key = seen[0].1.clone().expect("keyed");
        assert_eq!(key.len(), 32, "128 bits, hex: {key}");
        for (path, k) in &seen {
            assert_eq!(
                (path.as_str(), k.as_deref()),
                ("/v1/op/keyed", Some(key.as_str()))
            );
        }
    }

    /// A daemon from before keys refuses the keyed route `no such endpoint` without running the op;
    /// the call then makes one unkeyed attempt on `/v1/op`, never resent however slow.
    #[test]
    fn a_daemon_without_the_keyed_route_gets_one_unkeyed_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let attempt = Duration::from_millis(200);
        let (base, seen) = stub(vec![Then::AnswerAfter(attempt * 3)], true);
        let c = client(&base, &dir, attempt);
        assert_eq!(c.call(write()).unwrap(), Response::Position { position: 1 });
        std::thread::sleep(attempt * 2);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen.len(),
            2,
            "the refused keyed attempt and one fallback: {seen:?}"
        );
        assert_eq!(seen[0].0, "/v1/op/keyed");
        assert_eq!((seen[1].0.as_str(), seen[1].1.as_deref()), ("/v1/op", None));
    }

    /// An answer whose headers came and whose body stalled is resent under the same key, as a stalled
    /// answer is; and a body that will not read is not a daemon out of reach: no down marker.
    #[test]
    fn a_stalled_body_is_resent_and_never_marks_the_daemon_down() {
        let dir = tempfile::tempdir().unwrap();
        let attempt = Duration::from_millis(200);
        let (base, seen) = stub(
            vec![Then::HeadersThenStall, Then::AnswerAfter(Duration::ZERO)],
            false,
        );
        let c = client(&base, &dir, attempt);
        assert_eq!(c.call(write()).unwrap(), Response::Position { position: 1 });
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[0].1.is_some() && seen[1].1 == seen[0].1, "{seen:?}");

        let (base, _) = stub(vec![Then::HeadersThenStall], false);
        let marker = dir.path().join("unreachable");
        let c = client(&base, &dir, super::ATTEMPT_TIMEOUT)
            .with_deadlines(Duration::from_millis(200), Duration::from_millis(500))
            .unwrap()
            .with_down_marker(marker.clone());
        assert!(c.call(Request::NotifyOpenSessions {}).is_err());
        assert!(!marker.exists(), "an answer began: reached, not down");
    }

    /// A read is never keyed, nor resent: one unkeyed attempt on `/v1/op`, however slow — the queue's
    /// and the hooks' reads included (`mq.tail` answers up to a read's whole budget).
    #[test]
    fn a_read_is_never_keyed() {
        let dir = tempfile::tempdir().unwrap();
        let attempt = Duration::from_millis(200);
        for read in [
            Request::KbLs {
                path: None,
                all: false,
                recursive: false,
            },
            Request::MqInspect {},
            Request::MqTail {
                topic: "t".into(),
                limit: 1,
            },
        ] {
            let (base, seen) = stub(vec![Then::AnswerAfter(attempt * 3)], false);
            let c = client(&base, &dir, attempt);
            let name = format!("{read:?}");
            assert_eq!(
                c.call(read).unwrap(),
                Response::Position { position: 1 },
                "{name}"
            );
            assert_eq!(
                seen.lock().unwrap().clone(),
                vec![("/v1/op".to_owned(), None)],
                "{name}"
            );
        }
    }

    /// Once the first attempt connected and went unanswered, it is unaccounted for: it may have
    /// applied. A resend answered as if nothing ran — `busy`, or `no such endpoint` from a daemon
    /// replaced by an older one — is not relayed as such, and nothing falls back: the call is
    /// `unavailable`, after exactly two requests.
    #[test]
    fn a_resend_refused_as_if_nothing_ran_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let attempt = Duration::from_millis(200);
        for (name, then, says) in [
            ("busy", Then::Busy, "may have applied"),
            ("old daemon", Then::NoSuchEndpoint, "may have applied"),
            // A proxy's 502 never said "nothing ran": relayed as the unavailable it is.
            ("502", Then::Gateway, "other than jkb serve"),
        ] {
            let (base, seen) = stub(
                vec![Then::Swallow, then, Then::AnswerAfter(Duration::ZERO)],
                false,
            );
            let c = client(&base, &dir, attempt);
            let err = c.call(write()).unwrap_err();
            assert_eq!(err.code, jkb_api::ErrorCode::Unavailable, "{name}: {err:?}");
            assert!(err.message.contains(says), "{name}: {err:?}");
            std::thread::sleep(attempt * 2);
            let seen = seen.lock().unwrap().clone();
            assert_eq!(seen.len(), 2, "{name}: no third request: {seen:?}");
            assert!(
                seen.iter().all(|(p, _)| p == "/v1/op/keyed"),
                "{name}: {seen:?}"
            );
        }
    }

    /// A keyed write of `len` bytes of text: past every socket buffer between client and stub for a
    /// large `len`, so the client is still writing when the stub stops reading.
    fn large_write(len: usize) -> Request {
        serde_json::from_value(serde_json::json!({
            "op": "task.add", "text": "x".repeat(len), "home": "tasks/repos/t/inbox",
        }))
        .unwrap()
    }

    /// A large keyed write to a daemon without the keyed route, which reads the body and refuses it
    /// `no such endpoint`: nothing ran, and the call falls back to one unkeyed attempt on `/v1/op`,
    /// whose answer is the op's own. The stub reads the whole body before it refuses; a real `jkb
    /// serve` older than keys refuses with the body unread and resets, which
    /// `a_reset_while_the_body_is_written_falls_back` covers — this test once ran against a real
    /// daemon asked for a route it lacks, and so raced the 400 against that reset: where the reset
    /// came first it reached the client as `ECONNRESET` and the call was `unavailable` (the merge
    /// queue's gate, and round 19 of a loaded fast-tier run).
    #[test]
    fn a_large_write_to_a_daemon_without_the_keyed_route_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let (base, seen) = stub(vec![Then::AnswerAfter(Duration::ZERO)], true);
        let c = client(&base, &dir, Duration::from_secs(5));
        for round in 0..30 {
            assert_eq!(
                c.call(large_write(600 * 1024)).unwrap(),
                Response::Position { position: 1 },
                "round {round}"
            );
        }
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen.len(),
            60,
            "a refusal and one fallback a round: {seen:?}"
        );
        for pair in seen.chunks(2) {
            assert_eq!(pair[0].0, "/v1/op/keyed", "{seen:?}");
            assert_eq!((pair[1].0.as_str(), pair[1].1.as_deref()), ("/v1/op", None));
        }
    }

    /// A daemon that stops reading a large keyed write and closes — as a `jkb serve` older than keys
    /// can, refusing the unknown route with the body unread — resets the connection while the client
    /// is still writing. Where the reset reaches the client's write (`ECONNRESET` on the first write
    /// after it, `EPIPE` on any after that) the body never arrived whole, nothing ran, and the call
    /// falls back to one unkeyed attempt. Where it reaches the client's read of the answer first, the
    /// client cannot tell it from a reset after the whole request arrived, and the call is
    /// `unavailable` after the one request — never resent, never fallen back.
    ///
    /// Which one a round gets is a race this test cannot fix from outside: measured on Linux over
    /// loopback, 88 of 100 resets reached the write when idle, and about 1 in 11 with eight copies of
    /// this test running at once. So every round is held to one of the two sound outcomes, and rounds
    /// run until one fell back — at most `ROUNDS` of them, which at 1 in 11 leaves about a 1 in
    /// 10^12 chance of a false failure. Before `ECONNRESET` was accepted under hyper's write error,
    /// none of 100 idle rounds fell back.
    #[test]
    fn a_reset_while_the_body_is_written_falls_back() {
        const ROUNDS: usize = 300;
        let dir = tempfile::tempdir().unwrap();
        let fell_back = (0..ROUNDS).any(|round| {
            let (base, seen) = stub(
                vec![Then::ResetMidBody, Then::AnswerAfter(Duration::ZERO)],
                false,
            );
            let c = client(&base, &dir, Duration::from_secs(5));
            // Near the client's cap on a request, so the write is under way at the reset.
            let answer = c.call(large_write(crate::MAX_BODY_BYTES - 1024));
            std::thread::sleep(Duration::from_millis(50));
            let seen = seen.lock().unwrap().clone();
            assert_eq!(seen[0].0, "/v1/op/keyed", "round {round}: {seen:?}");
            match answer {
                Ok(answer) => {
                    assert_eq!(answer, Response::Position { position: 1 }, "round {round}");
                    assert_eq!(seen.len(), 2, "round {round}: one fallback: {seen:?}");
                    assert_eq!((seen[1].0.as_str(), seen[1].1.as_deref()), ("/v1/op", None));
                    true
                }
                Err(e) => {
                    assert_eq!(
                        e.code,
                        jkb_api::ErrorCode::Unavailable,
                        "round {round}: {e:?}"
                    );
                    assert_eq!(seen.len(), 1, "round {round}: nothing resent: {seen:?}");
                    false
                }
            }
        });
        assert!(fell_back, "no reset reached the write in {ROUNDS} rounds");
    }

    /// A reset once the whole request was written is not a cut-off body: the daemon may have read it
    /// all and run the op, and lost only the answer. So nothing falls back and nothing is resent —
    /// the call is `unavailable` after the one request. This pins the other side of
    /// `body_write_broken`'s `ECONNRESET`: accepted under hyper's write error, never under a read.
    #[test]
    fn a_reset_after_the_body_was_sent_is_not_a_fallback() {
        let dir = tempfile::tempdir().unwrap();
        for round in 0..5 {
            let (base, seen) = stub(
                vec![Then::ResetAfterBody, Then::AnswerAfter(Duration::ZERO)],
                false,
            );
            let c = client(&base, &dir, Duration::from_secs(5));
            // Larger than the stub's first read, so a byte of it is left to read when it closes.
            let err = c.call(large_write(64 * 1024)).unwrap_err();
            assert_eq!(
                err.code,
                jkb_api::ErrorCode::Unavailable,
                "round {round}: {err:?}"
            );
            assert!(
                err.message.contains("reset"),
                "round {round}: a reset, not a clean close: {err:?}"
            );
            std::thread::sleep(Duration::from_millis(200));
            let seen = seen.lock().unwrap().clone();
            assert_eq!(
                seen.len(),
                1,
                "round {round}: no fallback, no resend: {seen:?}"
            );
        }
    }

    /// A long-poll, an ingest and a hook's call are unkeyed and make one attempt: the long ops are
    /// answered after the attempt budget, and the hook's deadline is shorter than it.
    #[test]
    fn long_ops_and_hook_calls_are_unkeyed_with_one_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let attempt = Duration::from_millis(200);
        for (name, request) in [("ingest", ingest()), ("poll", poll())] {
            let (base, seen) = stub(vec![Then::AnswerAfter(attempt * 3)], false);
            let c = client(&base, &dir, attempt).with_poll_wait(Duration::from_secs(1));
            assert_eq!(
                c.call(request).unwrap(),
                Response::Position { position: 1 },
                "{name}"
            );
            let seen = seen.lock().unwrap().clone();
            assert_eq!(seen.len(), 1, "{name}: one attempt");
            assert!(
                seen[0].0.starts_with("/v1/op") && seen[0].0 != "/v1/op/keyed",
                "{name}"
            );
            assert_eq!(seen[0].1, None, "{name}: unkeyed");
        }

        // The hook's deadlines (`jkb-cli`'s `notify::CONNECT` 200 ms and `TOTAL` 1 s) with the default
        // attempt budget: unkeyed, one attempt, ended by the hook's TOTAL.
        let (base, seen) = stub(vec![Then::Swallow], false);
        let total = Duration::from_secs(1);
        let c = client(&base, &dir, super::ATTEMPT_TIMEOUT)
            .with_deadlines(Duration::from_millis(200), total)
            .unwrap();
        let started = Instant::now();
        assert!(c.call(Request::NotifyOpenSessions {}).is_err());
        let took = started.elapsed();
        assert!(
            took < total + Duration::from_millis(250),
            "took {took:?}, past the hook's {total:?}"
        );
        assert_eq!(
            seen.lock().unwrap().clone(),
            vec![("/v1/op".to_owned(), None)],
            "the hook: one unkeyed attempt"
        );
    }

    /// A call one of whose attempts connected does not mark the daemon down, even when its resend
    /// failed to connect: it reached a daemon, which is busy, not gone.
    #[test]
    fn a_call_that_connected_once_does_not_mark_the_daemon_down() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            // The first attempt: read and held unanswered; then the port closes, so the resend and
            // its retries fail to connect.
            let (mut op, _) = listener.accept().unwrap();
            let mut buf = [0u8; 8192];
            let _ = op.read(&mut buf);
            drop(listener);
            let _ = done_rx.recv();
        });
        let marker = dir.path().join("unreachable");
        let c = client(&base, &dir, Duration::from_millis(200)).with_down_marker(marker.clone());
        assert!(c.call(write()).is_err());
        done_tx.send(()).unwrap();
        server.join().unwrap();
        assert!(!marker.exists(), "an attempt connected: busy, not down");
    }

    /// End to end through a proxy that forwards the first attempt to a real `jkb serve` and loses its
    /// answer — the stall measured in the sandbox proxy, after the daemon applied the write. The
    /// resend gets the first attempt's answer, and the task exists once.
    #[test]
    fn a_write_whose_answer_was_lost_is_resent_and_applied_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = jkb_core::Db::open(dir.path().join("jkb.db")).unwrap();
        // The repo `t` the requests' homes name is one this knowledge base knows.
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let token = dir.path().join("daemon/token");
        let cfg = crate::server::ServeConfig::new("127.0.0.1:0".parse().unwrap(), token.clone());
        let daemon = crate::server::spawn(db.clone(), &cfg).unwrap();
        let upstream = daemon.addr;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let connections = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&connections);
        std::thread::spawn(move || {
            for (i, client) in listener.incoming().enumerate() {
                let Ok(client) = client else { return };
                *counted.lock().unwrap() += 1;
                let up = TcpStream::connect(upstream).unwrap();
                let (mut client_r, mut up_w) =
                    (client.try_clone().unwrap(), up.try_clone().unwrap());
                std::thread::spawn(move || std::io::copy(&mut client_r, &mut up_w));
                let (mut up_r, mut client_w) = (up, client);
                std::thread::spawn(move || {
                    if i == 0 {
                        // The answer is lost; the client's connection is kept open, unanswered.
                        let _ = std::io::copy(&mut up_r, &mut std::io::sink());
                        drop(client_w);
                    } else {
                        let _ = std::io::copy(&mut up_r, &mut client_w);
                    }
                });
            }
        });

        let mut c = RemoteBackend::new(&proxy, token).unwrap();
        c.attempt_timeout = Duration::from_millis(300);
        let request: Request = serde_json::from_value(
            serde_json::json!({ "op": "task.add", "text": "once" , "home": "tasks/repos/t/inbox" }),
        )
        .unwrap();
        let answer = c.call(request).unwrap();
        assert!(matches!(answer, Response::Added { .. }), "{answer:?}");
        assert!(
            *connections.lock().unwrap() >= 2,
            "the first attempt was resent"
        );
        let tasks: i64 = db
            .read(|c| {
                Ok(
                    c.query_row("SELECT count(*) FROM items WHERE kind = 'task'", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(tasks, 1, "applied once");
        daemon.shutdown().unwrap();
    }
}
