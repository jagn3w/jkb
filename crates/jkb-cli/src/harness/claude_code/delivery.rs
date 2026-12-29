//! Pushing a message into a running Claude Code session: its inbox socket.
//!
//! **The post.** One connection per target: the auth line, then the body ([`inbox_body`]), each one
//! newline-terminated line, and the connection closed — the socket writes nothing back (experiment
//! E1, Claude Code 2.1.317), so there is no reply to wait for, and a message the session holds
//! after accepting it cannot be seen from here.
//!
//! **The target** is `{"socket": …, "token": …}`: the two variables Claude Code exports to every hook
//! ([`SOCKET_VAR`], [`TOKEN_VAR`]). The token is minted per session, the one kind of credential a
//! [`DeliveryTarget`] may hold.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use jkb_api::exec::InboxTarget;
use jkb_types::harness::{Delivery, DeliveryOutcome, DeliveryTarget};
use serde_json::{json, Value};

/// The variable naming a Claude Code process's inbox socket.
pub const SOCKET_VAR: &str = "CLAUDE_CODE_MESSAGING_SOCKET";
/// The variable naming its token.
pub const TOKEN_VAR: &str = "CLAUDE_CODE_MESSAGING_TOKEN";

/// The longest a post's connect, or any one of its writes, may block on a session's socket.
const POST_TIMEOUT: Duration = Duration::from_secs(5);

/// Claude Code's inbox socket.
pub struct InboxSocket;

impl Delivery for InboxSocket {
    fn deliver(&self, target: &DeliveryTarget, body: &str) -> DeliveryOutcome {
        let Some(t) = inbox_target(target) else {
            return DeliveryOutcome::Unreachable(
                "the delivery target names no inbox socket and token".to_owned(),
            );
        };
        match post(&t, body) {
            Ok(()) => DeliveryOutcome::Delivered,
            Err(why) => DeliveryOutcome::Unreachable(why),
        }
    }
}

/// The delivery target of an inbox.
#[must_use]
pub fn target(t: &InboxTarget) -> DeliveryTarget {
    DeliveryTarget::new(json!({ "socket": t.socket, "token": t.token }))
}

/// The inbox a delivery target names: both a non-empty socket and token, or none.
#[must_use]
pub fn inbox_target(t: &DeliveryTarget) -> Option<InboxTarget> {
    let field = |k: &str| {
        t.as_value()
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Some(InboxTarget {
        socket: field("socket")?,
        token: field("token")?,
    })
}

/// The body version-1 posts ([`jkb_core::exec::INBOX_BODY_VERSION`]): `text` as a user message, one
/// JSON line. Measured as E1 on Claude Code 2.1.317 (2026-11-25): this shape is routed to the
/// session's queue and starts a turn; `{"type":"message",…}` and `{"text":…}` are dropped.
#[must_use]
pub fn inbox_body(text: &str) -> Vec<u8> {
    // Spelled out rather than built as a `json!` map, which serializes its keys sorted: the bytes are
    // the measured line's, key order included.
    let content = Value::String(text.to_owned());
    format!(r#"{{"type":"user","message":{{"role":"user","content":{content}}}}}"#)
        .into_bytes()
        .into_iter()
        .chain([b'\n'])
        .collect()
}

/// The auth line a post opens with: optional on Linux (E1), sent because the protocol names it.
#[must_use]
pub fn auth_line(token: &str) -> Vec<u8> {
    let token = Value::String(token.to_owned());
    format!(r#"{{"type":"auth","token":{token}}}"#)
        .into_bytes()
        .into_iter()
        .chain([b'\n'])
        .collect()
}

/// Post `text` to `target`: connect, write the auth line and the body, close. Never waits for a
/// reply — the socket sends none. Neither the connect nor a write blocks longer than
/// [`POST_TIMEOUT`].
///
/// # Errors
/// Why the post failed, naming the socket and never the token.
pub fn post(target: &InboxTarget, text: &str) -> std::result::Result<(), String> {
    post_within(target, text, POST_TIMEOUT)
}

/// [`post`], with its timeout an argument so a test can wait it out quickly.
pub(crate) fn post_within(
    target: &InboxTarget,
    text: &str,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let fail = |what: &str, e: std::io::Error| format!("{}: {what}: {e}", target.socket);
    let mut s = connect(Path::new(&target.socket), timeout).map_err(|e| fail("connect", e))?;
    let mut bytes = auth_line(&target.token);
    bytes.extend(inbox_body(text));
    s.write_all(&bytes).map_err(|e| fail("write", e))?;
    s.flush().map_err(|e| fail("flush", e))?;
    // The whole message is out; closing ends the connection the way the protocol's single line
    // does. A failed shutdown after a complete write does not unsend it.
    let _ = s.shutdown(std::net::Shutdown::Write);
    Ok(())
}

/// Connect to the Unix socket at `path`, the connect and every later write bounded by `timeout`.
///
/// NOT `UnixStream::connect`, which blocks with no limit: Linux makes a connect to a listener whose
/// backlog is full wait for room, for as long as the socket's send timeout, and that cannot be set
/// on a `UnixStream` until it is connected. A session that has stopped accepting (suspended, or
/// wedged) fills its backlog with this forwarder's own posts, and the next connect would then hold
/// the forwarder forever. So the socket is made first, its send timeout (`SO_SNDTIMEO`, which also
/// bounds each write) set, and only then connected: a full backlog fails with `EAGAIN` after
/// `timeout`.
fn connect(path: &Path, timeout: Duration) -> std::io::Result<std::os::unix::net::UnixStream> {
    use rustix::net::{self, sockopt, AddressFamily, SocketType};
    #[cfg(not(target_vendor = "apple"))]
    let fd = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        net::SocketFlags::CLOEXEC,
        None,
    )?;
    // No `SOCK_CLOEXEC` on macOS: set at once, and the forwarder spawns nothing meanwhile.
    #[cfg(target_vendor = "apple")]
    let fd = {
        let fd = net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
        rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
        fd
    };
    sockopt::set_socket_timeout(&fd, sockopt::Timeout::Send, Some(timeout))?;
    net::connect(&fd, &net::SocketAddrUnix::new(path)?)?;
    Ok(std::os::unix::net::UnixStream::from(fd))
}
