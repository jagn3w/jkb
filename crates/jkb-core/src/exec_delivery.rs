//! Whether a run request's result has reached the session that filed it (the "session that files a
//! run request hears its result" design).
//!
//! **One row per request, made with it** ([`crate::exec::request`] calls [`create`] in its own
//! transaction), in `exec_delivery`. Its state moves only here, and each move is one compare-and-set:
//!
//! | from → to | function |
//! |---|---|
//! | (new) → `waiting` | [`create`] |
//! | `waiting`/`failed`, or `sending` with a lapsed lease → `sending`, for the forwarder | [`claim_for_socket`] |
//! | `sending` → `delivered` (via `socket`) or `failed` | [`report`] |
//! | anything not `delivered` and not under a live lease → `sending`, for [`HOOK_LEASE_MS`] | [`take_for_hook`] |
//! | `sending` → `delivered` (via `hook`) | [`ack_hook`] |
//!
//! A row reaches `delivered` once, and nothing moves it out. A deliverer that claims and then dies
//! loses nothing: the lease lapses, and the hook path or the next claim picks the row up, because a
//! claim is not delivery until [`report`] or [`ack_hook`] says the message went out. The hook's take is
//! two-phase for that reason: the daemon can commit a take after the hook's client has given up, or
//! the hook can die before it prints, and a take that marked the rows delivered at once lost them both
//! times. The cost is the other direction: a hook that printed and then lost its ack hands the result
//! over again once the lease lapses — said twice rather than never.
//!
//! **When a result is due.** Its request is terminal, ended within [`WINDOW_MS`], and is not an
//! ending `settle` wrote by age alone while its runner may still report its own
//! ([`crate::exec::SETTLED_INTERRUPT`]). A row a subagent filed is due for the session's socket only
//! once that subagent is gone ([`agent_gone`]) or [`SUBAGENT_GRACE_MS`] after the request ended — the
//! socket reaches the main agent, and the subagent hears it from its own next tool call until then.
//! And it is due for **a** forwarder's socket only while its session has a live process with an inbox
//! in that forwarder's container boot (`host#boot`): a result with no socket there to post to is left
//! `waiting` for the hook path, not claimed and failed — and never claimed by another container's
//! forwarder, which would fail it for want of a socket and cost the right one its push.
//!
//! **Two kinds, one machine** (V050). A row is a run request's result (`exec_result`, keyed by its
//! request, the subject of everything above) or an **operator request** (`operator_request`): the
//! operator's "take these tasks" sent from Code Factory's Send to ([`crate::assignments::send`]),
//! whose body jkb built at the send and whose session is the one it was sent to. What tells a
//! session it is the operator's is the header jkb adds when it hands the request over, from the
//! row's kind ([`frame_request`]); every other text handed over has that header [`defuse`]d. A request moves
//! through the same states, under the same leases and attempt limit, by the same functions; it is due
//! at once (it waits for no run and no subagent), for the main agent only, and only while a task of it
//! is still `sent` — so a withdrawn or undone send is never handed over. On the wire a result is
//! `exec-<n>` and a request `send-<n>` ([`Ref`]). A request that fails its last socket attempt is
//! withdrawn ([`report`]), and so is one still undelivered past [`WINDOW_MS`]
//! ([`crate::exec::settle`]), so nothing stays falsely sent.
//!
//! **A chain's result** (V056) is a third kind, `exec_chain_result`, keyed by its chain: a chain's
//! steps have no `exec_result` rows, and the chain's row is due only once the chain has ended and no
//! step of it is still running (or holds a provisional interrupt), so its session hears once — at the
//! end, or on a stop — with every step's outcome in one message ([`crate::exec::chain_delivery_text`]).
//! On the wire it is `exec-chain-<n>` ([`Ref::Chain`]); it moves through the same states, by the same
//! functions, under the same subagent and inbox rules as a result.
//!
//! **An autonomy nudge** (V059) is a fourth kind, `autonomy_nudge`: jkb's reminder to a session the
//! operator switched to work autonomously that it sits idle while work is ready
//! ([`crate::autonomy`]). [`due`] makes it, by calling
//! [`crate::autonomy::evaluate`] first; it carries its session, text and making time
//! as an operator request does, is due only within
//! [`crate::autonomy::NUDGE_TTL_MS`] and while its session is still switched on since
//! before it was made, and is checked again at the claim ([`claim_for_socket`]). It goes out on the
//! socket only: the hook never takes one, so it never lands in the operator's next prompt. On the
//! wire it is `nudge-<n>` ([`Ref::Nudge`]), framed by [`frame_nudge`].
//!
//! **An operator notice** is a fifth kind, in its own table, `operator_notices` (exec's V2): what
//! tells a running session that the operator changed something it depends on — a workflow fire on a
//! task it acts on, its strategy, autonomy or landing gate, the agent-type map or an agent template
//! ([`crate::operator_notice`], which fills [`crate::workflow::notice::OPERATOR_CHANGES`]). Made by
//! [`create_notice`] in the operator's write's own transaction, it rides this machine — the same
//! states, leases, attempt limit and functions — but not this table: `exec_delivery` is named by
//! pinned cross-layer reads (layering's T6), so no migration may rebuild it to widen its kind CHECK,
//! and those reads join it on a request, which a notice does not have. Each function here has one
//! more statement for it, against `operator_notices`, under the same constants. A notice is due at
//! once, for the main agent only, by socket or hook (the change is the operator's own, so finding it
//! in the operator's next prompt is harmless), within [`NOTICE_TTL_MS`]; [`due`] prunes it once it
//! is older than that. On the wire it is `notice-<n>` ([`Ref::Notice`]), framed by
//! [`frame_notice`], whose header — like a nudge's — has no defusing privilege: a notice reports a
//! fact jkb's gates already enforce, and grants nothing.
//!
//! Like `exec_output` and `claude_sessions`, this is observation: not changelogged, and `jkb undo`
//! never reaches it.

use rusqlite::{params, Connection, OptionalExtension};

use crate::claude_session;
use crate::exec::{self, chain, ExecRow, LATEST_END_MS, SETTLED_INTERRUPT};
use crate::{Result, WriteMeta};

/// A result undelivered this long after its request ended is never pushed: a day past
/// [`LATEST_END_MS`], the latest a result can become due. `jkb exec status` still shows it.
pub const WINDOW_MS: i64 = LATEST_END_MS + 24 * 60 * 60 * 1000;
// A provisional interrupt is held until `created_at + LATEST_END_MS`; the window must outlast that.
const _: () = assert!(WINDOW_MS > LATEST_END_MS);

/// How long after its request ended a subagent's result waits for that subagent's own next tool call
/// before the session's socket may carry it: ten minutes.
pub const SUBAGENT_GRACE_MS: i64 = 10 * 60 * 1000;

/// The most socket attempts a result gets; past them only the hook path delivers it.
pub const MAX_ATTEMPTS: i64 = 5;

/// The longest error [`report`] records, in characters.
pub const MAX_ERROR_CHARS: usize = 500;

/// How long the hook's [`take_for_hook`] holds what it handed over for its [`ack_hook`]: past it, the
/// rows are taken again — the hook is bounded by Claude Code's 10-second hook timeout.
pub const HOOK_LEASE_MS: i64 = 30_000;

/// The most ids one [`due`] returns.
pub const MAX_DUE: usize = 256;

/// The longest lease [`claim_for_socket`] grants: five minutes. A post is one local socket write, and
/// a forwarder that claims and dies must not keep the hook path off the row for longer than this.
pub const MAX_SOCKET_LEASE_MS: i64 = 5 * 60 * 1000;

/// The wire prefix of an operator request's delivery id, as `exec-` is a run request's.
pub const REQUEST_PREFIX: &str = "send-";

/// What opens every operator request as jkb hands it over: `[jkb operator request send-<n>]`
/// ([`frame_request`]). jkb adds it from the delivery's kind, at the hand-over, and no stored text
/// carries it; every other text jkb hands over through the same channels is [`defuse`]d.
pub const REQUEST_MARK: &str = "[jkb operator request";

/// What [`defuse`] puts in place of a [`REQUEST_MARK`] it finds in text that is not one.
const DEFUSED_MARK: &str = "[quoted jkb operator request";

/// The wire prefix of an autonomy nudge's delivery id.
pub const NUDGE_PREFIX: &str = "nudge-";

/// What opens every autonomy nudge as jkb hands it over: `[jkb autonomy nudge nudge-<n>]`
/// ([`frame_nudge`]). Unlike [`REQUEST_MARK`] it has no defusing privilege: a nudge carries no
/// instruction, so a forged one can only make a session read its frontier again.
pub const AUTONOMY_MARK: &str = "[jkb autonomy nudge";

/// The wire prefix of an operator notice's delivery id.
pub const NOTICE_PREFIX: &str = "notice-";

/// What opens every operator notice as jkb hands it over: `[jkb operator notice notice-<n>]`
/// ([`frame_notice`]). Like [`AUTONOMY_MARK`] it has no defusing privilege: a notice reports a change
/// jkb's gates already enforce, so a forged one buys nothing.
pub const NOTICE_MARK: &str = "[jkb operator notice";

/// How long after it was made an operator notice may still be handed over: 24 hours. Past it, it is
/// never handed over (`jkb workflow show` and the session's history still hold the fact), and the
/// next [`due`] deletes it.
pub const NOTICE_TTL_MS: i64 = 24 * 60 * 60 * 1000;

/// Operator notice `id`'s message as a session reads it: `[jkb operator notice notice-<n>]` then its
/// `body`, [`defuse`]d. The one place the header is written.
#[must_use]
pub fn frame_notice(id: i64, body: &str) -> String {
    format!(
        "{NOTICE_MARK} {}] {}",
        Ref::Notice(id).wire_id(),
        defuse(body)
    )
}

/// Autonomy nudge `id`'s message as a session reads it: `[jkb autonomy nudge nudge-<n>]` then its
/// `body`, [`defuse`]d. The one place the header is written.
#[must_use]
pub fn frame_nudge(id: i64, body: &str) -> String {
    format!(
        "{AUTONOMY_MARK} {}] {}",
        Ref::Nudge(id).wire_id(),
        defuse(body)
    )
}

/// Operator request `id`'s message as a session reads it: `[jkb operator request send-<n>]` then
/// its `body`, [`defuse`]d. The one place the header is written.
#[must_use]
pub fn frame_request(id: i64, body: &str) -> String {
    format!(
        "{REQUEST_MARK} {}] {}",
        Ref::Request(id).wire_id(),
        defuse(body)
    )
}

/// `text` with every [`REQUEST_MARK`] (in any letter case) turned into a quotation of one, so text
/// that is not the operator's request — a run's output, a task's title, a note, a peer's message —
/// can never open with jkb's header. Idempotent.
#[must_use]
pub fn defuse(text: &str) -> String {
    // ASCII lowering keeps every byte offset, so a match in `lower` is a char boundary in `text`.
    let lower = text.to_ascii_lowercase();
    let mark = REQUEST_MARK.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(k) = lower[at..].find(&mark) {
        out.push_str(&text[at..at + k]);
        out.push_str(DEFUSED_MARK);
        at += k + mark.len();
    }
    out.push_str(&text[at..]);
    out
}

/// A delivery, as the forwarder and the hook name it: a run request's result by its request, or an
/// operator request by its delivery row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ref {
    /// A run request's result: the request's id.
    Result(i64),
    /// An operator request: its delivery row's id.
    Request(i64),
    /// A chain's result: the chain's id.
    Chain(i64),
    /// An autonomy nudge: its delivery row's id.
    Nudge(i64),
    /// An operator notice: its `operator_notices` row's id.
    Notice(i64),
}

impl Ref {
    /// The wire id: `exec-<n>`, `send-<n>`, `exec-chain-<n>`, `nudge-<n>` or `notice-<n>`.
    #[must_use]
    pub fn wire_id(self) -> String {
        match self {
            Self::Result(id) => exec::wire_id(id),
            Self::Request(id) => format!("{REQUEST_PREFIX}{id}"),
            Self::Chain(id) => chain::wire_id(id),
            Self::Nudge(id) => format!("{NUDGE_PREFIX}{id}"),
            Self::Notice(id) => format!("{NOTICE_PREFIX}{id}"),
        }
    }

    /// The delivery a wire id names: `send-<n>`, `exec-chain-<n>`, `nudge-<n>`, `notice-<n>`, else a
    /// run request's (`exec-<n>` or a bare number).
    ///
    /// # Errors
    /// A validation error for anything else.
    pub fn parse(s: &str) -> Result<Self> {
        if chain::is_chain_id(s) {
            return chain::parse_id(s).map(Self::Chain);
        }
        if let Some(digits) = s.strip_prefix(NOTICE_PREFIX) {
            return positive(digits).map(Self::Notice).ok_or_else(|| {
                jkb_types::Error::Validation(format!(
                    "{s:?} is not an operator notice id (`{NOTICE_PREFIX}<n>`)"
                ))
                .into()
            });
        }
        if let Some(digits) = s.strip_prefix(NUDGE_PREFIX) {
            return digits
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && digits.bytes().all(|b| b.is_ascii_digit()))
                .map(Self::Nudge)
                .ok_or_else(|| {
                    jkb_types::Error::Validation(format!(
                        "{s:?} is not an autonomy nudge id (`{NUDGE_PREFIX}<n>`)"
                    ))
                    .into()
                });
        }
        match s.strip_prefix(REQUEST_PREFIX) {
            Some(digits) => digits
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && digits.bytes().all(|b| b.is_ascii_digit()))
                .map(Self::Request)
                .ok_or_else(|| {
                    jkb_types::Error::Validation(format!(
                        "{s:?} is not an operator request id (`{REQUEST_PREFIX}<n>`)"
                    ))
                    .into()
                }),
            None => exec::parse_id(s).map(Self::Result),
        }
    }
}

/// `digits` as a positive id: ASCII digits only, no sign.
fn positive(digits: &str) -> Option<i64> {
    digits
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && digits.bytes().all(|b| b.is_ascii_digit()))
}

macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $( $(#[$vdoc:meta])* $variant:ident => $s:literal ),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
        pub enum $name {
            #[default]
            $( $(#[$vdoc])* $variant, )+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[ $( Self::$variant, )+ ];

            /// The stored spelling.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $s, )+
                }
            }

            /// The value `s` spells, if any.
            #[must_use]
            pub fn parse(s: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == s)
            }
        }
    };
}

words! {
    /// Where a result's delivery stands.
    DeliveryState {
        /// Not yet handed to anyone.
        Waiting => "waiting",
        /// A deliverer claimed it and is posting it, until its lease lapses.
        Sending => "sending",
        /// It reached the session. Final.
        Delivered => "delivered",
        /// The last socket attempt failed.
        Failed => "failed",
    }
}

words! {
    /// How a result was delivered.
    Via {
        /// The session's inbox socket, by the container's forwarder.
        Socket => "socket",
        /// The attest hook's context injection, on the session's next event.
        Hook => "hook",
        /// Made before delivery was recorded: counted as delivered by the migration.
        Backfill => "backfill",
    }
}

/// A request's delivery row.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Delivery {
    /// The request.
    pub request_id: i64,
    /// The subagent that filed it, or `None` for the main agent (or a fold across agents).
    pub agent_id: Option<String>,
    /// When that subagent stopped (Unix ms).
    pub agent_gone_at: Option<i64>,
    /// Where it stands.
    pub state: DeliveryState,
    /// A `sending` row's lease.
    pub lease_until: Option<i64>,
    /// How it was delivered.
    pub via: Option<Via>,
    /// When it was delivered (Unix ms).
    pub delivered_at: Option<i64>,
    /// Failed socket attempts so far.
    pub attempts: i64,
    /// When the last socket attempt was reported (Unix ms).
    pub last_attempt_at: Option<i64>,
    /// Why the last socket attempt failed.
    pub last_error: Option<String>,
}

fn corrupt(id: i64, what: &str, value: &str) -> crate::Error {
    crate::mq::QueueError::Corrupt(format!(
        "exec delivery {id} has {what} {value:?}, which this jkb does not know"
    ))
    .into()
}

/// Request `id`'s delivery row.
///
/// # Errors
/// A database error, or a row this jkb cannot read.
pub fn get(conn: &Connection, id: i64) -> Result<Option<Delivery>> {
    get_by(
        conn,
        id,
        "SELECT request_id, agent_id, agent_gone_at, state, lease_until, via, delivered_at, \
                attempts, last_attempt_at, last_error \
         FROM exec_delivery WHERE request_id = ?1 AND kind = 'exec_result'",
    )
}

/// Chain `id`'s delivery row; its [`Delivery::request_id`] is the chain's id.
///
/// # Errors
/// A database error, or a row this jkb cannot read.
pub fn get_chain(conn: &Connection, id: i64) -> Result<Option<Delivery>> {
    get_by(
        conn,
        id,
        "SELECT chain_id, agent_id, agent_gone_at, state, lease_until, via, delivered_at, \
                attempts, last_attempt_at, last_error \
         FROM exec_delivery WHERE chain_id = ?1 AND kind = 'exec_chain_result'",
    )
}

fn get_by(conn: &Connection, id: i64, sql: &str) -> Result<Option<Delivery>> {
    let raw = conn
        .prepare_cached(sql)?
        .query_row([id], |r| {
            Ok((
                Delivery {
                    request_id: r.get(0)?,
                    agent_id: r.get(1)?,
                    agent_gone_at: r.get(2)?,
                    state: DeliveryState::Waiting,
                    lease_until: r.get(4)?,
                    via: None,
                    delivered_at: r.get(6)?,
                    attempts: r.get(7)?,
                    last_attempt_at: r.get(8)?,
                    last_error: r.get(9)?,
                },
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })
        .optional()?;
    let Some((mut d, state, via)) = raw else {
        return Ok(None);
    };
    d.state = DeliveryState::parse(&state).ok_or_else(|| corrupt(id, "state", &state))?;
    d.via = via
        .as_deref()
        .map(|v| Via::parse(v).ok_or_else(|| corrupt(id, "via", v)))
        .transpose()?;
    Ok(Some(d))
}

/// Make request `id`'s row, `waiting`, for `agent_id`. Only [`crate::exec::request`] calls this, in
/// the request's own transaction.
///
/// # Errors
/// A database error (a second row for one request among them).
pub(crate) fn create(conn: &Connection, id: i64, agent_id: Option<&str>) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO exec_delivery (kind, request_id, agent_id, state) \
         VALUES ('exec_result', ?1, ?2, 'waiting')",
    )?
    .execute(params![id, agent_id])?;
    Ok(())
}

/// Make chain `id`'s row, `waiting`, for `agent_id`. Only [`crate::exec::chain::request`] calls this,
/// in the chain's own transaction.
///
/// # Errors
/// A database error (a second row for one chain among them).
pub(crate) fn create_chain(conn: &Connection, id: i64, agent_id: Option<&str>) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO exec_delivery (kind, chain_id, agent_id, state) \
         VALUES ('exec_chain_result', ?1, ?2, 'waiting')",
    )?
    .execute(params![id, agent_id])?;
    Ok(())
}

/// An identical chain from `agent_id` folded into chain `id`: as [`fold`] for a request.
///
/// # Errors
/// A database error.
pub(crate) fn fold_chain(conn: &Connection, id: i64, agent_id: Option<&str>) -> Result<()> {
    conn.prepare_cached(
        "UPDATE exec_delivery SET agent_id = NULL \
         WHERE chain_id = ?1 AND agent_id IS NOT NULL AND agent_id IS NOT ?2",
    )?
    .execute(params![id, agent_id])?;
    Ok(())
}

/// An identical request from `agent_id` folded into `id`: unless the same agent filed both, the
/// result goes to the session — its main agent — not to either agent.
///
/// # Errors
/// A database error.
pub(crate) fn fold(conn: &Connection, id: i64, agent_id: Option<&str>) -> Result<()> {
    conn.prepare_cached(
        "UPDATE exec_delivery SET agent_id = NULL \
         WHERE request_id = ?1 AND agent_id IS NOT NULL AND agent_id IS NOT ?2",
    )?
    .execute(params![id, agent_id])?;
    Ok(())
}

/// The condition, over `r` (`exec_requests`) and `d` (`exec_delivery`), that `r`'s result can be
/// delivered at `?1`: terminal, ended within [`WINDOW_MS`] (`?2`), and not an ending `settle` wrote by
/// age alone while the runner may still report its own (`?3` is [`SETTLED_INTERRUPT`], `?4`
/// [`LATEST_END_MS`]). Not yet delivered, and not under a live lease (the lease rule).
const DELIVERABLE: &str = "r.state IN ('finished', 'declined', 'refused', 'expired') \
     AND r.ended_at IS NOT NULL AND r.ended_at > ?1 - ?2 \
     AND NOT (r.state = 'finished' AND r.outcome = 'interrupted' AND r.note IS ?3 \
              AND r.created_at + ?4 > ?1) \
     AND d.state <> 'delivered' AND NOT (d.state = 'sending' AND d.lease_until > ?1)";

/// [`DELIVERABLE`] for a chain, over `r` (`exec_chains`) and `d`: the chain ended — finished,
/// stopped, declined or expired — within [`WINDOW_MS`] (`?2`), no step of it is still running or
/// holds an ending `settle` wrote by age alone while its runner may still report its own (`?3`,
/// `?4`), and the lease rule. The same parameters as [`DELIVERABLE`], so [`SOCKET_DUE`] and
/// [`AGENT_OF_TAKE`] apply to it unchanged.
const CHAIN_DELIVERABLE: &str = "r.state IN ('finished', 'stopped', 'declined', 'expired') \
     AND r.ended_at IS NOT NULL AND r.ended_at > ?1 - ?2 \
     AND NOT EXISTS (SELECT 1 FROM exec_requests s WHERE s.chain_id = r.id \
                     AND (s.state = 'running' \
                          OR (s.state = 'finished' AND s.outcome = 'interrupted' AND s.note IS ?3 \
                              AND s.created_at + ?4 > ?1))) \
     AND d.state <> 'delivered' AND NOT (d.state = 'sending' AND d.lease_until > ?1)";

/// The condition, over `d`, that operator request `d` can be delivered at `?1`: sent within
/// [`WINDOW_MS`] (`?2`), a task of it still `sent`, not yet delivered and not under a live lease.
const REQUEST_DELIVERABLE: &str = "d.kind = 'operator_request' AND d.created_at > ?1 - ?2 \
     AND EXISTS (SELECT 1 FROM task_assignments a WHERE a.delivery_id = d.id AND a.state = 'sent') \
     AND d.state <> 'delivered' AND NOT (d.state = 'sending' AND d.lease_until > ?1)";

/// The condition, over `d`, that autonomy nudge `d` can be delivered at `?1`: made within
/// [`crate::autonomy::NUDGE_TTL_MS`] (`?2`), its session still switched on since
/// before it was made (so a nudge made before an off/on cycle is never handed over), not yet
/// delivered and not under a live lease.
const NUDGE_DELIVERABLE: &str = "d.kind = 'autonomy_nudge' AND d.created_at > ?1 - ?2 \
     AND EXISTS (SELECT 1 FROM claude_session_autonomy t \
                 WHERE t.session = d.session AND t.since <= d.created_at) \
     AND d.state <> 'delivered' AND NOT (d.state = 'sending' AND d.lease_until > ?1)";

/// The condition, over `d` (`operator_notices`), that operator notice `d` can be delivered at `?1`:
/// made within [`NOTICE_TTL_MS`] (`?2`), not yet delivered and not under a live lease.
const NOTICE_DELIVERABLE: &str = "d.created_at > ?1 - ?2 \
     AND d.state <> 'delivered' AND NOT (d.state = 'sending' AND d.lease_until > ?1)";

/// The condition that session `{session}` has a live process with an inbox in the forwarder's boot
/// `?7`, and that a failed row (`d`) has had fewer than `?6` attempts and the inbox was registered
/// after the last one (it was resumed): both kinds' socket rule, over whichever column names the
/// session. The boot match is [`claude_session::inbox_targets`]'s, so what is due is exactly what has
/// a target.
macro_rules! inbox_due {
    ($session:literal) => {
        concat!(
            "(d.state <> 'failed' OR d.attempts < ?6) \
             AND EXISTS (SELECT 1 FROM claude_sessions s WHERE s.session = ",
            $session,
            " AND s.ended_at IS NULL AND s.inbox_socket IS NOT NULL AND s.inbox_token IS NOT NULL \
               AND (s.instance = ?7 OR substr(s.instance, 1, length(?7) + 1) = ?7 || '/') \
               AND (d.state <> 'failed' OR s.started_at > d.last_attempt_at))"
        )
    };
}

/// The condition, beyond [`DELIVERABLE`], that the result is due for the socket of the forwarder of
/// container boot `?7` (`host#boot`): a subagent's only once it is gone or past its grace (`?5`); and
/// the inbox rule ([`inbox_due!`]).
const SOCKET_DUE: &str = concat!(
    "(d.agent_id IS NULL OR d.agent_gone_at IS NOT NULL OR r.ended_at + ?5 <= ?1) AND ",
    inbox_due!("r.session")
);

/// [`SOCKET_DUE`] for an operator request: due at once, to the session it was sent to.
const REQUEST_SOCKET_DUE: &str = inbox_due!("d.session");

/// The results due at `?1` for the socket of the forwarder of boot `?7`, oldest first, at most `?8`
/// ([`due`]'s first arm). Its `r.ended_at` terms search `idx_exec_requests_ended` (exec V3), the
/// delivery window's rows, never the ledger. It is ordered by `+r.id`, the same order as `r.id`
/// but one no index gives: by plain `r.id`, `SQLite` walked every undelivered row of
/// `exec_delivery_open` (which keeps a result that lapsed undelivered for good), or, with the
/// requests forced outer, every request in rowid order to skip the sort.
fn due_results_sql() -> String {
    format!(
        "SELECT r.id FROM exec_requests r JOIN exec_delivery d ON d.request_id = r.id \
         WHERE d.state <> 'delivered' AND {DELIVERABLE} AND {SOCKET_DUE} \
         ORDER BY +r.id LIMIT ?8"
    )
}

/// The operator requests due at `?1` for the socket of the forwarder of boot `?7`, oldest first, at
/// most `?3` ([`due`]'s requests arm). Its `kind` and `created_at` terms search
/// `idx_exec_delivery_open_kind` (exec V3), whose predicate [`REQUEST_DELIVERABLE`] repeats.
fn due_requests_sql() -> String {
    format!(
        "SELECT d.id FROM exec_delivery d \
         WHERE {REQUEST_DELIVERABLE} AND {REQUEST_SOCKET_DUE} ORDER BY d.id LIMIT ?3"
    )
}

/// The autonomy nudges due at `?1` for the socket of the forwarder of boot `?7`, oldest first, at
/// most `?3` ([`due`]'s nudges arm): as [`due_requests_sql`], over [`NUDGE_DELIVERABLE`].
fn due_nudges_sql() -> String {
    format!(
        "SELECT d.id FROM exec_delivery d \
         WHERE {NUDGE_DELIVERABLE} AND {REQUEST_SOCKET_DUE} ORDER BY d.id LIMIT ?3"
    )
}

/// The deliveries due at `now` for the socket of the forwarder of container boot `host_boot`, results
/// then chains, requests, notices and nudges, oldest first, at most `max` (capped at [`MAX_DUE`]). What the forwarder sweeps: no
/// token, no text. Settles expiries first, as every exec function taking `meta` does, so an expired
/// request is due without waiting for another exec op.
///
/// # Errors
/// A database error.
pub fn due(
    conn: &Connection,
    meta: &WriteMeta,
    host_boot: &str,
    now: i64,
    max: usize,
) -> Result<Vec<Ref>> {
    exec::settle(conn, meta, now)?;
    // The nudges of the sessions switched to work autonomously are made here, by the sweep that
    // hands them over: the one callee every forwarder sweep already calls.
    crate::autonomy::evaluate(conn, meta, host_boot, now)?;
    let max = i64::try_from(max.min(MAX_DUE)).unwrap_or(0);
    let mut out: Vec<Ref> = conn
        .prepare_cached(&due_results_sql())?
        .query_map(
            params![
                now,
                WINDOW_MS,
                SETTLED_INTERRUPT,
                LATEST_END_MS,
                SUBAGENT_GRACE_MS,
                MAX_ATTEMPTS,
                host_boot,
                max
            ],
            |r| r.get(0).map(Ref::Result),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let left = max - i64::try_from(out.len()).unwrap_or(max);
    if left > 0 {
        out.extend(
            conn.prepare_cached(&format!(
                "SELECT r.id FROM exec_chains r JOIN exec_delivery d ON d.chain_id = r.id \
                 WHERE d.state <> 'delivered' AND {CHAIN_DELIVERABLE} AND {SOCKET_DUE} \
                 ORDER BY r.id LIMIT ?8"
            ))?
            .query_map(
                params![
                    now,
                    WINDOW_MS,
                    SETTLED_INTERRUPT,
                    LATEST_END_MS,
                    SUBAGENT_GRACE_MS,
                    MAX_ATTEMPTS,
                    host_boot,
                    left
                ],
                |r| r.get(0).map(Ref::Chain),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    let left = max - i64::try_from(out.len()).unwrap_or(max);
    if left > 0 {
        out.extend(
            conn.prepare_cached(&due_requests_sql())?
                .query_map(
                    params![now, WINDOW_MS, left, 0, 0, MAX_ATTEMPTS, host_boot],
                    |r| r.get(0).map(Ref::Request),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    // Notices are bounded here, by the sweep that hands them over: one past its time to live is
    // never handed over again, so it is gone, delivered or not.
    conn.prepare_cached("DELETE FROM operator_notices WHERE created_at <= ?1 - ?2")?
        .execute(params![now, NOTICE_TTL_MS])?;
    let left = max - i64::try_from(out.len()).unwrap_or(max);
    if left > 0 {
        out.extend(
            conn.prepare_cached(&format!(
                "SELECT d.id FROM operator_notices d \
                 WHERE {NOTICE_DELIVERABLE} AND {REQUEST_SOCKET_DUE} ORDER BY d.id LIMIT ?3"
            ))?
            .query_map(
                params![now, NOTICE_TTL_MS, left, 0, 0, MAX_ATTEMPTS, host_boot],
                |r| r.get(0).map(Ref::Notice),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    let left = max - i64::try_from(out.len()).unwrap_or(max);
    if left > 0 {
        out.extend(
            conn.prepare_cached(&due_nudges_sql())?
                .query_map(
                    params![
                        now,
                        crate::autonomy::NUDGE_TTL_MS,
                        left,
                        0,
                        0,
                        MAX_ATTEMPTS,
                        host_boot
                    ],
                    |r| r.get(0).map(Ref::Nudge),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    Ok(out)
}

/// A delivery claimed for a socket post: its message, and where to post it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    /// What is handed over ([`Handed::text`] is the message).
    pub handed: Handed,
    /// The session's live processes with an inbox in the claiming boot, newest start first
    /// ([`claude_session::inbox_targets`]).
    pub targets: Vec<claude_session::Target>,
}

/// Claim `id` for a socket post by the forwarder of container boot `host_boot`, for `lease_ms`: the
/// message and its targets when this call won it — it was due ([`due`]'s rule) and nobody else holds
/// it — else `None`. A claim is not delivery: [`report`] says how the post went, and a claim never
/// reported lapses, so the hook path or the next claim takes the row.
///
/// # Errors
/// A validation error for a lease that is not positive or is longer than [`MAX_SOCKET_LEASE_MS`];
/// a database error.
pub fn claim_for_socket(
    conn: &crate::Conn<'_>,
    id: Ref,
    host_boot: &str,
    lease_ms: i64,
    now: i64,
) -> Result<Option<Claim>> {
    if !(1..=MAX_SOCKET_LEASE_MS).contains(&lease_ms) {
        return Err(jkb_types::Error::Validation(format!(
            "a lease of {lease_ms} ms is not 1 to {MAX_SOCKET_LEASE_MS} ms"
        ))
        .into());
    }
    let changed = match id {
        Ref::Result(n) => conn
            .prepare_cached(&format!(
                "UPDATE exec_delivery SET state = 'sending', lease_until = ?9 \
                 WHERE request_id = ?8 AND request_id IN ( \
                     SELECT r.id FROM exec_requests r JOIN exec_delivery d ON d.request_id = r.id \
                     WHERE r.id = ?8 AND {DELIVERABLE} AND {SOCKET_DUE})"
            ))?
            .execute(params![
                now,
                WINDOW_MS,
                SETTLED_INTERRUPT,
                LATEST_END_MS,
                SUBAGENT_GRACE_MS,
                MAX_ATTEMPTS,
                host_boot,
                n,
                now.saturating_add(lease_ms)
            ])?,
        Ref::Chain(n) => conn
            .prepare_cached(&format!(
                "UPDATE exec_delivery SET state = 'sending', lease_until = ?9 \
                 WHERE chain_id = ?8 AND chain_id IN ( \
                     SELECT r.id FROM exec_chains r JOIN exec_delivery d ON d.chain_id = r.id \
                     WHERE r.id = ?8 AND {CHAIN_DELIVERABLE} AND {SOCKET_DUE})"
            ))?
            .execute(params![
                now,
                WINDOW_MS,
                SETTLED_INTERRUPT,
                LATEST_END_MS,
                SUBAGENT_GRACE_MS,
                MAX_ATTEMPTS,
                host_boot,
                n,
                now.saturating_add(lease_ms)
            ])?,
        Ref::Request(n) => conn
            .prepare_cached(&format!(
                "UPDATE exec_delivery SET state = 'sending', lease_until = ?4 \
                 WHERE id = ?3 AND id IN ( \
                     SELECT d.id FROM exec_delivery d \
                     WHERE d.id = ?3 AND {REQUEST_DELIVERABLE} AND {REQUEST_SOCKET_DUE})"
            ))?
            .execute(params![
                now,
                WINDOW_MS,
                n,
                now.saturating_add(lease_ms),
                0,
                MAX_ATTEMPTS,
                host_boot
            ])?,
        Ref::Nudge(n) => {
            // Checked again here, so a session that went busy since the sweep made the nudge —
            // above all, a turn that opened — is handed nothing: the row waits and lapses.
            let made: Option<(String, i64)> = conn
                .prepare_cached(
                    "SELECT session, created_at FROM exec_delivery \
                     WHERE id = ?1 AND kind = 'autonomy_nudge'",
                )?
                .query_row([n], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            match made {
                Some((session, created_at))
                    if crate::autonomy::still_idle(conn, &session, created_at, now)? =>
                {
                    conn.prepare_cached(&format!(
                        "UPDATE exec_delivery SET state = 'sending', lease_until = ?4 \
                         WHERE id = ?3 AND id IN ( \
                             SELECT d.id FROM exec_delivery d \
                             WHERE d.id = ?3 AND {NUDGE_DELIVERABLE} AND {REQUEST_SOCKET_DUE})"
                    ))?
                    .execute(params![
                        now,
                        crate::autonomy::NUDGE_TTL_MS,
                        n,
                        now.saturating_add(lease_ms),
                        0,
                        MAX_ATTEMPTS,
                        host_boot
                    ])?
                }
                _ => 0,
            }
        }
        Ref::Notice(n) => claim_notice(conn, n, host_boot, lease_ms, now)?,
    };
    if changed == 0 {
        return Ok(None);
    }
    let handed = handed(conn, id)?;
    let targets = claude_session::inbox_targets(conn, handed.session(), host_boot)?;
    Ok(Some(Claim { handed, targets }))
}

/// [`claim_for_socket`]'s compare-and-set for operator notice `n`: how many rows it moved.
fn claim_notice(
    conn: &Connection,
    n: i64,
    host_boot: &str,
    lease_ms: i64,
    now: i64,
) -> Result<usize> {
    Ok(conn
        .prepare_cached(&format!(
            "UPDATE operator_notices SET state = 'sending', lease_until = ?4 \
             WHERE id = ?3 AND id IN ( \
                 SELECT d.id FROM operator_notices d \
                 WHERE d.id = ?3 AND {NOTICE_DELIVERABLE} AND {REQUEST_SOCKET_DUE})"
        ))?
        .execute(params![
            now,
            NOTICE_TTL_MS,
            n,
            now.saturating_add(lease_ms),
            0,
            MAX_ATTEMPTS,
            host_boot
        ])?)
}

/// Report how the socket post of claimed `id` went: `Ok` delivers it (via `socket`), `Err` records the
/// failure and counts the attempt. `false` when the row was not `sending` — the lease lapsed and
/// another deliverer took it, which is then that deliverer's to report. An operator request whose
/// last attempt failed is withdrawn ([`crate::assignments::withdraw_delivery`]), under `meta`.
///
/// # Errors
/// A database error.
pub fn report(
    conn: &Connection,
    meta: &WriteMeta,
    id: Ref,
    outcome: std::result::Result<(), &str>,
    now: i64,
) -> Result<bool> {
    let (table, key, n) = match id {
        Ref::Result(n) => (
            "exec_delivery",
            "request_id = ?1 AND kind = 'exec_result'",
            n,
        ),
        Ref::Request(n) => ("exec_delivery", "id = ?1 AND kind = 'operator_request'", n),
        Ref::Chain(n) => (
            "exec_delivery",
            "chain_id = ?1 AND kind = 'exec_chain_result'",
            n,
        ),
        Ref::Nudge(n) => ("exec_delivery", "id = ?1 AND kind = 'autonomy_nudge'", n),
        Ref::Notice(n) => ("operator_notices", "id = ?1", n),
    };
    let changed = match outcome {
        Ok(()) => conn
            .prepare_cached(&format!(
                "UPDATE {table} SET state = 'delivered', via = 'socket', delivered_at = ?2, \
                     lease_until = NULL \
                 WHERE {key} AND state = 'sending'"
            ))?
            .execute(params![n, now])?,
        Err(why) => {
            let why: String = why
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_ERROR_CHARS)
                .collect();
            let changed = conn
                .prepare_cached(&format!(
                    "UPDATE {table} SET state = 'failed', lease_until = NULL, last_error = ?3, \
                         attempts = attempts + 1, last_attempt_at = ?2 \
                     WHERE {key} AND state = 'sending'"
                ))?
                .execute(params![n, now, why])?;
            if let Ref::Request(n) = id {
                let attempts: i64 = conn
                    .prepare_cached(
                        "SELECT attempts FROM exec_delivery WHERE id = ?1 AND kind = 'operator_request'",
                    )?
                    .query_row([n], |r| r.get(0))
                    .optional()?
                    .unwrap_or(0);
                if changed > 0 && attempts >= MAX_ATTEMPTS {
                    crate::assignments::withdraw_delivery(
                        conn,
                        meta,
                        n,
                        &format!("not delivered: {why}"),
                    )?;
                }
            }
            changed
        }
    };
    Ok(changed > 0)
}

/// The condition that a row belongs to the agent a hook take speaks for (`?6`): that subagent's rows
/// alone, or — for the main agent (`?6` NULL) — the main agent's, those of subagents that are gone,
/// and those of any subagent whose request ended [`SUBAGENT_GRACE_MS`] (`?7`) ago or more: the
/// `SubagentStop` that marks a subagent gone is sent fail-open, and a lost one must not strand its
/// results.
const AGENT_OF_TAKE: &str = "CASE WHEN ?6 IS NULL \
     THEN (d.agent_id IS NULL OR d.agent_gone_at IS NOT NULL OR r.ended_at + ?7 <= ?1) \
     ELSE d.agent_id = ?6 END";

/// Whether [`take_for_hook`] could take anything for `session`'s `agent_id` at `now` — a read, so a
/// hook that runs on every tool call costs a write only when there is something to hand over. Counts
/// a pending request or chain past its expiry, a run past its timeout and grace, or an approved chain
/// whose next step missed its turn ([`chain::gap_exceeded_at`]), as a candidate: the take settles
/// those first.
///
/// # Errors
/// A database error.
pub fn any_for_hook(
    conn: &Connection,
    session: &str,
    agent_id: Option<&str>,
    now: i64,
) -> Result<bool> {
    let n: i64 = conn
        .prepare_cached(&format!(
            "SELECT count(*) FROM exec_requests r JOIN exec_delivery d ON d.request_id = r.id \
             WHERE r.session = ?5 AND d.state <> 'delivered' AND {AGENT_OF_TAKE} AND ( \
                 ({DELIVERABLE}) \
                 OR (r.state = 'pending' AND r.expires_at <= ?1) \
                 OR (r.state = 'running' AND r.started_at + r.timeout_ms + ?8 <= ?1))"
        ))?
        .query_row(
            params![
                now,
                WINDOW_MS,
                SETTLED_INTERRUPT,
                LATEST_END_MS,
                session,
                agent_id,
                SUBAGENT_GRACE_MS,
                exec::RUN_GRACE_MS
            ],
            |r| r.get(0),
        )?;
    if n > 0 {
        return Ok(true);
    }
    let chains: i64 = conn
        .prepare_cached(&format!(
            "SELECT count(*) FROM exec_chains r JOIN exec_delivery d ON d.chain_id = r.id \
             WHERE r.session = ?5 AND d.state <> 'delivered' AND {AGENT_OF_TAKE} AND ( \
                 ({CHAIN_DELIVERABLE}) \
                 OR (r.state = 'pending' AND r.expires_at <= ?1) \
                 OR EXISTS (SELECT 1 FROM exec_requests s WHERE s.chain_id = r.id \
                            AND s.state = 'running' AND s.started_at + s.timeout_ms + ?8 <= ?1))"
        ))?
        .query_row(
            params![
                now,
                WINDOW_MS,
                SETTLED_INTERRUPT,
                LATEST_END_MS,
                session,
                agent_id,
                SUBAGENT_GRACE_MS,
                exec::RUN_GRACE_MS
            ],
            |r| r.get(0),
        )?;
    Ok(chains > 0
        || gap_stop_for_hook(conn, session, agent_id, now)?
        || (agent_id.is_none()
            && (requests_for_hook(conn, session, now)? || notices_for_hook(conn, session, now)?)))
}

/// Whether `session` has an operator notice the hook could take at `now`: for the main agent only.
fn notices_for_hook(conn: &Connection, session: &str, now: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM operator_notices d \
             WHERE d.session = ?3 AND {NOTICE_DELIVERABLE})"
        ))?
        .query_row(params![now, NOTICE_TTL_MS, session], |r| r.get(0))?)
}

/// Whether one of `session`'s approved chains, undelivered and the hook's for `agent_id`, has missed
/// its next step's turn at `now`: the take's settle would stop it (`gap_exceeded`) and so make its
/// delivery due. Asks [`chain::gap_exceeded_at`], the rule settle itself applies, so the two cannot
/// drift.
fn gap_stop_for_hook(
    conn: &Connection,
    session: &str,
    agent_id: Option<&str>,
    now: i64,
) -> Result<bool> {
    let approved: Vec<(i64, i64, i64)> = conn
        .prepare_cached(&format!(
            "SELECT r.id, r.approved_at, r.expires_at FROM exec_chains r \
             JOIN exec_delivery d ON d.chain_id = r.id \
             WHERE r.session = ?5 AND r.state = 'approved' AND d.state <> 'delivered' \
             AND {AGENT_OF_TAKE} ORDER BY r.id"
        ))?
        .query_map(
            params![
                now,
                WINDOW_MS,
                SETTLED_INTERRUPT,
                LATEST_END_MS,
                session,
                agent_id,
                SUBAGENT_GRACE_MS
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    for (id, approved_at, expires_at) in approved {
        if chain::gap_exceeded_at(conn, id, approved_at, expires_at, now)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `session` has an operator request the hook could take at `now`: for the main agent only.
fn requests_for_hook(conn: &Connection, session: &str, now: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM exec_delivery d \
             WHERE d.session = ?3 AND {REQUEST_DELIVERABLE})"
        ))?
        .query_row(params![now, WINDOW_MS, session], |r| r.get(0))?)
}

/// Hand the hook everything of `session` due for `agent_id` (the main agent for `None`: its own
/// results, those of subagents that are gone, those past [`SUBAGENT_GRACE_MS`], the session's
/// operator requests and its operator notices): each moves to `sending` under a [`HOOK_LEASE_MS`]
/// lease in this one transaction, and is returned, requests, then notices, then results, oldest first
/// (so a request's header opens the hook's message) — a result with its row, its output and its
/// delivery, what [`crate::exec::delivery_text`] composes the message from. Delivered only by the
/// hook's [`ack_hook`] once it has printed them; unacknowledged, they are taken again when the lease
/// lapses. Settles expiries first, so a result is never held back for want of an exec op. A row under
/// a live lease is left to its holder.
///
/// # Errors
/// A database error.
pub fn take_for_hook(
    conn: &Connection,
    meta: &WriteMeta,
    session: &str,
    agent_id: Option<&str>,
    now: i64,
) -> Result<Vec<Handed>> {
    exec::settle(conn, meta, now)?;
    let mut ids: Vec<i64> = conn
        .prepare_cached(&format!(
            "UPDATE exec_delivery SET state = 'sending', lease_until = ?8 \
             WHERE request_id IN ( \
                 SELECT r.id FROM exec_requests r JOIN exec_delivery d ON d.request_id = r.id \
                 WHERE r.session = ?5 AND {DELIVERABLE} AND {AGENT_OF_TAKE}) \
             RETURNING request_id"
        ))?
        .query_map(
            params![
                now,
                WINDOW_MS,
                SETTLED_INTERRUPT,
                LATEST_END_MS,
                session,
                agent_id,
                SUBAGENT_GRACE_MS,
                now.saturating_add(HOOK_LEASE_MS)
            ],
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    ids.sort_unstable();
    let mut chains: Vec<i64> = conn
        .prepare_cached(&format!(
            "UPDATE exec_delivery SET state = 'sending', lease_until = ?8 \
             WHERE chain_id IN ( \
                 SELECT r.id FROM exec_chains r JOIN exec_delivery d ON d.chain_id = r.id \
                 WHERE r.session = ?5 AND {CHAIN_DELIVERABLE} AND {AGENT_OF_TAKE}) \
             RETURNING chain_id"
        ))?
        .query_map(
            params![
                now,
                WINDOW_MS,
                SETTLED_INTERRUPT,
                LATEST_END_MS,
                session,
                agent_id,
                SUBAGENT_GRACE_MS,
                now.saturating_add(HOOK_LEASE_MS)
            ],
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    chains.sort_unstable();
    // Operator requests first: the hook joins what it is handed into one message, and a request's
    // header counts only where it opens a block jkb framed — never behind a result's text.
    let mut refs: Vec<Ref> = Vec::new();
    if agent_id.is_none() {
        let mut requests: Vec<i64> = conn
            .prepare_cached(&format!(
                "UPDATE exec_delivery SET state = 'sending', lease_until = ?4 \
                 WHERE id IN (SELECT d.id FROM exec_delivery d \
                              WHERE d.session = ?3 AND {REQUEST_DELIVERABLE}) \
                 RETURNING id"
            ))?
            .query_map(
                params![now, WINDOW_MS, session, now.saturating_add(HOOK_LEASE_MS)],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        requests.sort_unstable();
        refs.extend(requests.into_iter().map(Ref::Request));
        // After the requests, so a `REQUEST_MARK` still opens the hook's message.
        let mut notices: Vec<i64> = conn
            .prepare_cached(&format!(
                "UPDATE operator_notices SET state = 'sending', lease_until = ?4 \
                 WHERE id IN (SELECT d.id FROM operator_notices d \
                              WHERE d.session = ?3 AND {NOTICE_DELIVERABLE}) \
                 RETURNING id"
            ))?
            .query_map(
                params![
                    now,
                    NOTICE_TTL_MS,
                    session,
                    now.saturating_add(HOOK_LEASE_MS)
                ],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        notices.sort_unstable();
        refs.extend(notices.into_iter().map(Ref::Notice));
    }
    refs.extend(ids.into_iter().map(Ref::Result));
    refs.extend(chains.into_iter().map(Ref::Chain));
    refs.into_iter().map(|r| handed(conn, r)).collect()
}

/// The hook printed what [`take_for_hook`] handed it: each of `ids` (of `session`) still `sending`
/// moves to `delivered` via `hook`. Returns how many moved — fewer when a lease lapsed and another
/// deliverer took a row, which is then that deliverer's.
///
/// # Errors
/// A database error.
pub fn ack_hook(conn: &Connection, session: &str, ids: &[Ref], now: i64) -> Result<usize> {
    let mut n = 0;
    for id in ids {
        n += match *id {
            Ref::Result(id) => conn
                .prepare_cached(
                    "UPDATE exec_delivery SET state = 'delivered', via = 'hook', delivered_at = ?3, \
                         lease_until = NULL \
                     WHERE request_id = ?1 AND state = 'sending' \
                       AND request_id IN (SELECT id FROM exec_requests WHERE session = ?2)",
                )?
                .execute(params![id, session, now])?,
            Ref::Request(id) => conn
                .prepare_cached(
                    "UPDATE exec_delivery SET state = 'delivered', via = 'hook', delivered_at = ?3, \
                         lease_until = NULL \
                     WHERE id = ?1 AND state = 'sending' AND kind = 'operator_request' \
                       AND session = ?2",
                )?
                .execute(params![id, session, now])?,
            Ref::Chain(id) => conn
                .prepare_cached(
                    "UPDATE exec_delivery SET state = 'delivered', via = 'hook', delivered_at = ?3, \
                         lease_until = NULL \
                     WHERE chain_id = ?1 AND state = 'sending' \
                       AND chain_id IN (SELECT id FROM exec_chains WHERE session = ?2)",
                )?
                .execute(params![id, session, now])?,
            // The hook never takes a nudge, so it has none to acknowledge.
            Ref::Nudge(_) => 0,
            Ref::Notice(id) => conn
                .prepare_cached(
                    "UPDATE operator_notices SET state = 'delivered', via = 'hook', \
                         delivered_at = ?3, lease_until = NULL \
                     WHERE id = ?1 AND state = 'sending' AND session = ?2",
                )?
                .execute(params![id, session, now])?,
        };
    }
    Ok(n)
}

/// A result handed over: what its message is composed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    /// The request.
    pub row: ExecRow,
    /// Its output, if it ran.
    pub output: Option<exec::Output>,
    /// Its delivery row.
    pub delivery: Delivery,
}

impl Taken {
    /// The message, through the one composer.
    #[must_use]
    pub fn text(&self) -> String {
        exec::delivery_text(&self.row, self.output.as_ref(), &self.delivery)
    }
}

/// An operator request handed over: the session it is for, and its text as jkb built it at the send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Its delivery row.
    pub id: i64,
    /// The session it was sent to.
    pub session: String,
    /// The message.
    pub body: String,
}

/// A chain's result handed over: what its one message is composed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainTaken {
    /// The chain, with its steps.
    pub chain: chain::ChainRow,
    /// Each step's output, in step order (`None` for a step that never ran).
    pub outputs: Vec<Option<exec::Output>>,
    /// Its delivery row.
    pub delivery: Delivery,
}

impl ChainTaken {
    /// The message, through the one composer of a chain's.
    #[must_use]
    pub fn text(&self) -> String {
        exec::chain_delivery_text(&self.chain, &self.outputs, &self.delivery)
    }
}

/// What a deliverer hands a session: a run request's result, a chain's, or an operator request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handed {
    /// A run request's result.
    Result(Box<Taken>),
    /// An operator request.
    Request(Request),
    /// A chain's result.
    Chain(Box<ChainTaken>),
    /// An autonomy nudge: its delivery row's id is [`Request::id`]. Only the socket carries one.
    Nudge(Request),
    /// An operator notice: its `operator_notices` row's id is [`Request::id`].
    Notice(Request),
}

impl Handed {
    /// The message.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Result(t) => defuse(&t.text()),
            Self::Request(r) => frame_request(r.id, &r.body),
            Self::Chain(c) => defuse(&c.text()),
            Self::Nudge(r) => frame_nudge(r.id, &r.body),
            Self::Notice(r) => frame_notice(r.id, &r.body),
        }
    }

    /// What the forwarder and the hook call it.
    #[must_use]
    pub fn id(&self) -> Ref {
        match self {
            Self::Result(t) => Ref::Result(t.row.id),
            Self::Request(r) => Ref::Request(r.id),
            Self::Chain(c) => Ref::Chain(c.chain.id),
            Self::Nudge(r) => Ref::Nudge(r.id),
            Self::Notice(r) => Ref::Notice(r.id),
        }
    }

    /// The session it goes to.
    #[must_use]
    pub fn session(&self) -> &str {
        match self {
            Self::Result(t) => &t.row.requester.session,
            Self::Request(r) | Self::Nudge(r) | Self::Notice(r) => &r.session,
            Self::Chain(c) => &c.chain.requester.session,
        }
    }

    /// The result, if it is one.
    #[must_use]
    pub fn result(&self) -> Option<&Taken> {
        match self {
            Self::Result(t) => Some(t),
            Self::Request(_) | Self::Chain(_) | Self::Nudge(_) | Self::Notice(_) => None,
        }
    }
}

fn handed(conn: &Connection, id: Ref) -> Result<Handed> {
    let (n, kind, what) = match id {
        Ref::Result(n) => return taken(conn, n).map(|t| Handed::Result(Box::new(t))),
        Ref::Chain(n) => return chain_taken(conn, n).map(|t| Handed::Chain(Box::new(t))),
        Ref::Request(n) => (n, "operator_request", "operator request"),
        Ref::Nudge(n) => (n, "autonomy_nudge", "autonomy nudge"),
        Ref::Notice(n) => return notice(conn, n).map(Handed::Notice),
    };
    let (session, body) = conn
        .prepare_cached("SELECT session, body FROM exec_delivery WHERE id = ?1 AND kind = ?2")?
        .query_row(params![n, kind], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .ok_or_else(|| {
            crate::Error::from(jkb_types::Error::NotFound(format!(
                "no {what} {}",
                id.wire_id()
            )))
        })?;
    let r = Request {
        id: n,
        session,
        body,
    };
    Ok(match id {
        Ref::Nudge(_) => Handed::Nudge(r),
        _ => Handed::Request(r),
    })
}

fn notice(conn: &Connection, id: i64) -> Result<Request> {
    let (session, body) = conn
        .prepare_cached("SELECT session, body FROM operator_notices WHERE id = ?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .ok_or_else(|| {
            crate::Error::from(jkb_types::Error::NotFound(format!(
                "no operator notice {}",
                Ref::Notice(id).wire_id()
            )))
        })?;
    Ok(Request { id, session, body })
}

fn taken(conn: &Connection, id: i64) -> Result<Taken> {
    let row = exec::get(conn, id)?.ok_or_else(|| {
        crate::Error::from(jkb_types::Error::NotFound(format!(
            "no run request {}",
            exec::wire_id(id)
        )))
    })?;
    let delivery = get(conn, id)?.unwrap_or_else(|| Delivery {
        request_id: id,
        ..Delivery::default()
    });
    Ok(Taken {
        output: exec::output_of(conn, id)?,
        row,
        delivery,
    })
}

/// Chain `id`'s result, with each step's output and the chain's delivery row.
///
/// # Errors
/// Not found; a database error.
pub fn chain_taken(conn: &Connection, id: i64) -> Result<ChainTaken> {
    let row = chain::get(conn, id)?.ok_or_else(|| {
        crate::Error::from(jkb_types::Error::NotFound(format!(
            "no chain {}",
            chain::wire_id(id)
        )))
    })?;
    let outputs = row
        .steps
        .iter()
        .map(|s| exec::output_of(conn, s.id))
        .collect::<Result<_>>()?;
    let delivery = get_chain(conn, id)?.unwrap_or_else(|| Delivery {
        request_id: id,
        ..Delivery::default()
    });
    Ok(ChainTaken {
        chain: row,
        outputs,
        delivery,
    })
}

/// Make the delivery row of an operator request to `session`, `waiting`: only
/// [`crate::assignments::send`] calls this, in the send's own transaction. Returns its id.
///
/// # Errors
/// A database error.
pub(crate) fn create_request(
    conn: &Connection,
    session: &str,
    body: &str,
    now: i64,
) -> Result<i64> {
    Ok(conn
        .prepare_cached(
            "INSERT INTO exec_delivery (kind, session, body, created_at, state) \
             VALUES ('operator_request', ?1, ?2, ?3, 'waiting') RETURNING id",
        )?
        .query_row(params![session, body, now], |r| r.get(0))?)
}

/// Make the delivery row of an autonomy nudge to `session`, `waiting`: only
/// [`crate::autonomy::evaluate`] calls this, in the sweep's own transaction. Returns
/// its id.
///
/// # Errors
/// A database error.
pub(crate) fn create_nudge(conn: &Connection, session: &str, body: &str, now: i64) -> Result<i64> {
    Ok(conn
        .prepare_cached(
            "INSERT INTO exec_delivery (kind, session, body, created_at, state) \
             VALUES ('autonomy_nudge', ?1, ?2, ?3, 'waiting') RETURNING id",
        )?
        .query_row(params![session, body, now], |r| r.get(0))?)
}

/// Make the row of an operator notice to `session`, `waiting`, of `change` (the `change` column's
/// value, [`crate::workflow::notice::Change::label`]): only [`crate::operator_notice`] calls this, in
/// the operator's write's own transaction. Returns its id.
///
/// # Errors
/// A database error.
pub(crate) fn create_notice(
    conn: &Connection,
    session: &str,
    change: &str,
    body: &str,
    now: i64,
) -> Result<i64> {
    Ok(conn
        .prepare_cached(
            "INSERT INTO operator_notices (session, change, body, created_at, state) \
             VALUES (?1, ?2, ?3, ?4, 'waiting') RETURNING id",
        )?
        .query_row(params![session, change, body, now], |r| r.get(0))?)
}

/// Operator notice `id`'s row: its session, where it stands, and how it was delivered.
///
/// # Errors
/// A database error, or a row this jkb cannot read.
pub fn notice_state(
    conn: &Connection,
    id: i64,
) -> Result<Option<(String, DeliveryState, Option<Via>)>> {
    let raw: Option<(String, String, Option<String>)> = conn
        .prepare_cached("SELECT session, state, via FROM operator_notices WHERE id = ?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    raw.map(|(session, state, via)| {
        let state = DeliveryState::parse(&state).ok_or_else(|| corrupt(id, "state", &state))?;
        let via = via
            .as_deref()
            .map(|v| Via::parse(v).ok_or_else(|| corrupt(id, "via", v)))
            .transpose()?;
        Ok((session, state, via))
    })
    .transpose()
}

/// Where operator request `id` stands, and why its last socket attempt failed, if it did.
///
/// # Errors
/// A database error.
pub fn request_state(
    conn: &Connection,
    id: i64,
) -> Result<Option<(DeliveryState, Option<String>)>> {
    let raw: Option<(String, Option<String>)> = conn
        .prepare_cached(
            "SELECT state, last_error FROM exec_delivery WHERE id = ?1 AND kind = 'operator_request'",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    raw.map(|(state, why)| {
        DeliveryState::parse(&state)
            .map(|s| (s, why))
            .ok_or_else(|| corrupt(id, "state", &state))
    })
    .transpose()
}

/// Subagent `agent_id` of `session` stopped: its undelivered results are due for the session's socket
/// at once. Returns how many rows it marked.
///
/// # Errors
/// A database error.
pub fn agent_gone(conn: &Connection, session: &str, agent_id: &str, now: i64) -> Result<usize> {
    Ok(conn
        .prepare_cached(
            "UPDATE exec_delivery SET agent_gone_at = ?3 \
             WHERE agent_id = ?2 AND agent_gone_at IS NULL \
               AND (request_id IN (SELECT id FROM exec_requests WHERE session = ?1) \
                    OR chain_id IN (SELECT id FROM exec_chains WHERE session = ?1))",
        )?
        .execute(params![session, agent_id, now])?)
}

/// `session`'s requests that are still open — pending or running — oldest first: what a session told
/// nothing since a compaction or a resume is reminded of.
///
/// # Errors
/// A database error, or a row this jkb cannot read.
pub fn open(conn: &Connection, session: &str) -> Result<Vec<ExecRow>> {
    let ids: Vec<i64> = conn
        .prepare_cached(
            "SELECT id FROM exec_requests WHERE session = ?1 AND state IN ('pending', 'running') \
             ORDER BY id LIMIT 100",
        )?
        .query_map([session], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    ids.into_iter()
        .filter_map(|id| exec::get(conn, id).transpose())
        .collect()
}

#[cfg(test)]
mod tests;
