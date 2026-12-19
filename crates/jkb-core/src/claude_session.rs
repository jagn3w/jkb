//! The Claude Code session registry (tasks S6.4, `openspec/changes/jkb-message-queue/design-s6-4.md`).
//!
//! A verb that finds a claim or a lock held by a Claude Code session asks here whether that session has
//! ended. What was measured decides the shape (the table in the design): a `SessionEnd` proves an end,
//! but a killed `claude` or a restarted container sends none, so **only an ended session is evidence**
//! — a live one is a claim nobody has disproved yet, and a session with no rows is unknown.
//!
//! **A row is a process holding a session**, keyed by (session, pid, instance). `claude --resume` runs
//! an id in a new process, possibly while another process still runs it, so a session is
//! [`SessionState::Live`] while any of its rows is live, and one process's end or proven death ends
//! only its own row. A row-per-session design let the later process's exit mark a session ended that
//! the earlier one was still running (stage-1 review).
//!
//! The hook feeds it:
//! - `SessionStart` makes this process's row live, reviving it if it had ended ([`started`]). It does
//!   **not** end the process's rows for other sessions: after `/clear` or `/resume` a lost `SessionEnd`
//!   therefore leaves the old session live until the process exits, which costs a `--force`. Ending
//!   them would assume one process runs one session at a time, and a process hosting several (the
//!   Agent SDK) would then have a running session recorded as ended — the one answer that is evidence.
//!   Of the two ways to be wrong, the recoverable one is chosen (stage-1 review, round 2);
//! - every other hook event marks the process seen ([`seen`]), which repairs a start that was lost
//!   (daemon busy or restarting) — otherwise a resumed session could run for hours recorded as ended,
//!   since nothing else ever makes a row live. It carries the process's inbox as a start does, so a
//!   row an event created can still be posted results;
//! - `SessionEnd` ends the row ([`ended`]);
//! - the `SessionStart` sweep ends the rows whose process it proved gone ([`gone`]).
//!
//! Like `notify_sessions`, this is observation rather than content: not changelogged, and never
//! touched by `jkb undo`.
//!
//! What a session is called — the operator's name for it, Claude's title and the first message — is
//! kept per session beside it, in [`names`], and pruned with it. The strategy the operator chose for
//! a session's work is kept beside it too, in [`strategy`] — changelogged, as the operator's
//! decision rather than observation, and not pruned.

use rusqlite::{params, Connection, OptionalExtension};

use crate::notify::{check_owner_and_instance, check_session};
use crate::{Result, WriteMeta};

pub mod names;
pub mod roles;
pub mod strategy;

/// A session none of whose rows has been seen for this long is deleted, whole, when another session
/// starts. Deleting it makes it unknown, which licenses nothing — the safe direction for a record nobody
/// can prove anything about any more (a rebuilt container's sessions, whose hostname never recurs).
/// Whole sessions only: deleting one stale live row beside a recent ended one would turn a live session
/// into an ended one, the single answer that is evidence (stage-1 review, round 2).
pub const PRUNE_AFTER_MS: i64 = 90 * 24 * 60 * 60 * 1000;

/// How stale a live row's `seen_at` may get before [`seen`] rewrites it. `seen` runs on every tool call,
/// and a write per call on the daemon's one writer buys nothing: the prune works in days.
pub const SEEN_REFRESH_MS: i64 = 60 * 60 * 1000;

/// The most rows one [`list`] page returns.
pub const LIST_CAP: usize = 1000;

/// The longest working directory kept, in bytes; a longer one is cut.
pub const MAX_CWD_BYTES: usize = 4096;

const MAX_WORD_BYTES: usize = 32;

/// The word recorded for a start source or end reason that is absent or not a short snake-case word.
pub const UNKNOWN: &str = "unknown";

/// The end reason a sweep records for a process it proved gone.
pub const GONE: &str = "gone";

/// One process's hold on a session, as the registry keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolderRow {
    /// The session id.
    pub session: String,
    /// The `claude` process, or empty when the hook had none it could trust.
    pub pid: String,
    /// Where `pid` means something: `host[#boot][/pidns]`.
    pub instance: String,
    /// The working directory, as the hook reported it.
    pub cwd: String,
    /// When this process last started the session (Unix ms), or `None` when it was first seen otherwise.
    pub started_at: Option<i64>,
    /// When this process first started the session (Unix ms): kept by a later start of the same pid
    /// (a compaction, a `/clear`), so it is the process's start, not its last one. Taken anew only
    /// when the row cannot name its process — an empty pid starting other than by `compact` or
    /// `clear`, or a row a sweep proved [`GONE`]. `None` when it was first seen otherwise.
    pub process_started_at: Option<i64>,
    /// How it last started (`startup`, `resume`, `clear`, `compact`, …).
    pub start_source: Option<String>,
    /// The last event from this process (Unix ms), refreshed at most every [`SEEN_REFRESH_MS`].
    pub seen_at: i64,
    /// When it ended (Unix ms), or `None` while live.
    pub ended_at: Option<i64>,
    /// Why (`prompt_input_exit`, `clear`, `resume`, `other`, …, or [`GONE`]).
    pub end_reason: Option<String>,
    /// Whether this process registered its inbox socket. Never the token: that leaves the database
    /// only through [`inbox_targets`].
    pub has_inbox: bool,
}

impl HolderRow {
    /// Whether this process's hold has ended.
    #[must_use]
    pub const fn ended(&self) -> bool {
        self.ended_at.is_some()
    }
}

/// A session's state, from all its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// No row: nothing is known, and nothing is licensed.
    Unknown,
    /// Some process still holds it, as far as anyone has shown.
    Live,
    /// Every process that held it has ended — the one answer that is evidence. Never the answer for a
    /// session with a pid-less row: processes the hook could not name share that one row, so its end
    /// is only one of theirs.
    Ended,
}

impl SessionState {
    /// The snake-case name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Live => "live",
            Self::Ended => "ended",
        }
    }
}

/// Which process an event is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Process<'a> {
    /// The session id, already [`crate::notify::sanitize`]d.
    pub session: &'a str,
    /// The `claude` process, or empty.
    pub pid: &'a str,
    /// Where `pid` means something.
    pub instance: &'a str,
}

impl Process<'_> {
    /// The identity checks the notification ops use — including that a pid needs its instance.
    fn check(&self) -> Result<()> {
        check_session(self.session)?;
        check_owner_and_instance(self.pid, self.instance)
    }
}

/// What an end did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// This process's hold is now ended.
    Recorded,
    /// It had already ended; the first reason stands.
    AlreadyEnded,
}

impl Ended {
    /// The snake-case name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recorded => "recorded",
            Self::AlreadyEnded => "already_ended",
        }
    }
}

/// A start source or end reason. Claude Code names them and may add more, and neither decides anything,
/// so an unusual one is recorded as [`UNKNOWN`] rather than refused: a refused start is the one lost
/// write that leaves a running session recorded as ended until its next event.
fn word(w: &str) -> &str {
    let ok = !w.is_empty()
        && w.len() <= MAX_WORD_BYTES
        && w.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        w
    } else {
        UNKNOWN
    }
}

/// A working directory as stored: cut to [`MAX_CWD_BYTES`] at a character boundary, and each control
/// character replaced by `?`, because it is only shown — one per line, where a newline would forge a row
/// and an escape would reach the terminal (stage-1 review, round 4).
fn cwd(c: &str) -> String {
    let mut end = c.len().min(MAX_CWD_BYTES);
    while !c.is_char_boundary(end) {
        end -= 1;
    }
    c[..end]
        .chars()
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect()
}

const COLUMNS: &str = "session, pid, instance, cwd, started_at, start_source, seen_at, ended_at, \
                       end_reason, inbox_socket IS NOT NULL, process_started_at";

fn row_to_holder(r: &rusqlite::Row<'_>) -> rusqlite::Result<HolderRow> {
    Ok(HolderRow {
        session: r.get(0)?,
        pid: r.get(1)?,
        instance: r.get(2)?,
        cwd: r.get(3)?,
        started_at: r.get(4)?,
        start_source: r.get(5)?,
        seen_at: r.get(6)?,
        ended_at: r.get(7)?,
        end_reason: r.get(8)?,
        has_inbox: r.get(9)?,
        process_started_at: r.get(10)?,
    })
}

/// A session's state, from all its rows.
///
/// A session with a pid-less row is never [`SessionState::Ended`]: every process the hook could not
/// name, on one instance, shares that row, so one of them ending ends it for all — the false end the
/// per-process rows exist to prevent (stage-1 review, round 3). Such a session is live while any row is,
/// and unknown after.
///
/// # Errors
/// A database error.
pub fn state(conn: &Connection, session: &str) -> Result<SessionState> {
    let (rows, live, blind): (i64, i64, i64) = conn
        .prepare_cached(
            "SELECT count(*), count(*) FILTER (WHERE ended_at IS NULL), \
                    count(*) FILTER (WHERE pid = '') \
             FROM claude_sessions WHERE session = ?1",
        )?
        .query_row([session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(match (rows, live, blind) {
        (0, _, _) => SessionState::Unknown,
        (_, 0, 0) => SessionState::Ended,
        (_, 0, _) => SessionState::Unknown,
        _ => SessionState::Live,
    })
}

impl SessionState {
    /// Whether the session is still there, as a claim's liveness asks it
    /// ([`jkb_types::Liveness::Registry`]): `Yes` while a process row is live, `No` once every row
    /// has ended, `Unknown` with no row — and for a session whose pid-less row has ended ([`state`]
    /// says why that is not an end).
    #[must_use]
    pub const fn alive(self) -> jkb_fsm::Fact {
        match self {
            Self::Live => jkb_fsm::Fact::Yes,
            Self::Ended => jkb_fsm::Fact::No,
            Self::Unknown => jkb_fsm::Fact::Unknown,
        }
    }
}

/// Whether the holder of a claim is still there, when the registry is what proves it: `Some` for a
/// [`jkb_types::AgentId::ClaudeSession`] owner ([`SessionState::alive`]), `None` for every other
/// shape, which only a probe where the owner lives can answer.
///
/// # Errors
/// A database error.
pub fn owner_alive(conn: &Connection, owner: &jkb_types::AgentId) -> Result<Option<jkb_fsm::Fact>> {
    match owner.liveness() {
        jkb_types::Liveness::Registry { session } => Ok(Some(state(conn, &session)?.alive())),
        jkb_types::Liveness::Process { .. }
        | jkb_types::Liveness::Worktree(_)
        | jkb_types::Liveness::External => Ok(None),
    }
}

/// Every process that has held `session`, most recently seen first.
///
/// # Errors
/// A database error.
pub fn holders(conn: &Connection, session: &str) -> Result<Vec<HolderRow>> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM claude_sessions WHERE session = ?1 \
             ORDER BY seen_at DESC, pid, instance"
        ))?
        .query_map([session], row_to_holder)?
        .collect::<rusqlite::Result<_>>()?)
}

fn holder(conn: &Connection, p: &Process<'_>) -> Result<Option<HolderRow>> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM claude_sessions \
             WHERE session = ?1 AND pid = ?2 AND instance = ?3"
        ))?
        .query_row(params![p.session, p.pid, p.instance], row_to_holder)
        .optional()?)
}

/// The one rule for an upsert's inbox, shared by every writer that can create or refresh a row
/// ([`started_with_inbox`], [`seen`]): a carried inbox (`excluded`) replaces the row's, and none keeps
/// it, so a writer that has no inbox — a hook whose `jkb` predates inboxes, a caller not trusted with
/// one — never erases a registered one. The two halves move together: an [`Inbox`] is both or neither.
macro_rules! keep_inbox_sql {
    () => {
        "inbox_socket = coalesce(excluded.inbox_socket, claude_sessions.inbox_socket), \
         inbox_token = coalesce(excluded.inbox_token, claude_sessions.inbox_token)"
    };
}

/// The longest inbox socket path or token kept, in bytes.
pub const MAX_INBOX_BYTES: usize = 512;

/// A `claude` process's inbox: the socket its `CLAUDE_CODE_MESSAGING_SOCKET` names, and the token
/// its `CLAUDE_CODE_MESSAGING_TOKEN` holds. Built only through [`Inbox::new`], which validates both.
#[derive(Clone, PartialEq, Eq)]
pub struct Inbox {
    socket: String,
    token: String,
}

/// Never the token: a `Debug` of a target or an error lands in logs.
impl std::fmt::Debug for Inbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbox")
            .field("socket", &self.socket)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl Inbox {
    /// An inbox, if both halves are well-formed: the socket an absolute path of at most
    /// [`MAX_INBOX_BYTES`] with no control character, the token 1 to [`MAX_INBOX_BYTES`] printable
    /// ASCII characters.
    ///
    /// # Errors
    /// A validation error naming the half that is malformed — never its value, which is a secret.
    pub fn new(socket: &str, token: &str) -> Result<Self> {
        let bad = |why: &str| -> crate::Error { jkb_types::Error::Validation(why.into()).into() };
        if !socket.starts_with('/')
            || socket.len() > MAX_INBOX_BYTES
            || socket.chars().any(char::is_control)
        {
            return Err(bad(
                "an inbox socket is an absolute path of at most 512 bytes, with no control character",
            ));
        }
        if token.is_empty()
            || token.len() > MAX_INBOX_BYTES
            || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(bad("an inbox token is 1 to 512 printable ASCII characters"));
        }
        Ok(Self {
            socket: socket.to_owned(),
            token: token.to_owned(),
        })
    }

    /// The socket's path.
    #[must_use]
    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// The token.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }
}

/// `p` started its session (or resumed it, cleared into it, compacted): its row is live. Its rows for
/// other sessions are left alone (the module doc says why). Also prunes sessions not seen for
/// [`PRUNE_AFTER_MS`]. Returns the session's state **before** — a revival is
/// [`SessionState::Ended`], a compaction or a second process joining a running session
/// [`SessionState::Live`].
///
/// # Errors
/// A validation error for a malformed session, pid or instance; or a database error.
pub fn started(
    conn: &Connection,
    meta: &WriteMeta,
    p: &Process<'_>,
    dir: &str,
    source: &str,
    now: i64,
) -> Result<SessionState> {
    started_with_inbox(conn, meta, p, dir, source, None, now)
}

/// [`started`], recording `inbox` as this process's. A start that carries none keeps the inbox the row
/// already has — a second `session.started` from the same process, sent by a hook whose `jkb`
/// predates inboxes, never erases one. Who may set an inbox is the caller's to decide (`jkb-api` honours
/// one only from the harness or the session itself).
///
/// # Errors
/// As [`started`].
pub fn started_with_inbox(
    conn: &Connection,
    _meta: &WriteMeta,
    p: &Process<'_>,
    dir: &str,
    source: &str,
    inbox: Option<&Inbox>,
    now: i64,
) -> Result<SessionState> {
    p.check()?;
    conn.prepare_cached(
        "DELETE FROM claude_sessions WHERE session IN ( \
             SELECT session FROM claude_sessions GROUP BY session HAVING max(seen_at) < ?1 \
         ) AND session <> ?2",
    )?
    .execute(params![now.saturating_sub(PRUNE_AFTER_MS), p.session])?;
    names::prune(conn, now.saturating_sub(PRUNE_AFTER_MS), p.session)?;
    // A subagent's end and its activity go with its session: none is kept for a session the registry
    // no longer has.
    conn.prepare_cached(
        "DELETE FROM claude_subagent_ends \
         WHERE session NOT IN (SELECT session FROM claude_sessions) AND session <> ?1",
    )?
    .execute([p.session])?;
    conn.prepare_cached(
        "DELETE FROM claude_subagent_activity \
         WHERE session NOT IN (SELECT session FROM claude_sessions) AND session <> ?1",
    )?
    .execute([p.session])?;
    let before = state(conn, p.session)?;
    conn.prepare_cached(concat!(
        "INSERT INTO claude_sessions \
             (session, pid, instance, cwd, started_at, start_source, seen_at, inbox_socket, \
              inbox_token, process_started_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5, ?7, ?8, ?5) \
         ON CONFLICT(session, pid, instance) DO UPDATE SET cwd = excluded.cwd, \
             rowid = (SELECT max(rowid) + 1 FROM claude_sessions), \
             process_started_at = CASE \
                 WHEN claude_sessions.process_started_at IS NULL \
                   OR claude_sessions.end_reason = ?9 \
                   OR (claude_sessions.pid = '' \
                       AND excluded.start_source NOT IN ('compact', 'clear')) \
                 THEN excluded.started_at ELSE claude_sessions.process_started_at END, \
             started_at = excluded.started_at, start_source = excluded.start_source, \
             seen_at = excluded.seen_at, ended_at = NULL, end_reason = NULL, ",
        keep_inbox_sql!()
    ))?
    .execute(params![
        p.session,
        p.pid,
        p.instance,
        cwd(dir),
        now,
        word(source),
        inbox.map(Inbox::socket),
        inbox.map(Inbox::token),
        GONE,
    ])?;
    Ok(before)
}

/// `p` sent a hook event other than its start or end: it is running, so its row is live. Inserts or
/// revives the row; a live row's `seen_at` is refreshed only once it is [`SEEN_REFRESH_MS`] old, so the
/// common case — every tool call of a known session — changes nothing.
///
/// `inbox` is recorded as this process's exactly as a start records it, and none keeps the one the row
/// has: a row an event created — its start lost, or sent under another pid — must still be one the
/// forwarder can post results to ([`inbox_targets`]). A live row whose inbox is already this one is
/// not written. Who may set an inbox is the caller's to decide, as for [`started_with_inbox`].
///
/// # Errors
/// A validation error for a malformed session, pid or instance; or a database error.
pub fn seen(
    conn: &Connection,
    _meta: &WriteMeta,
    p: &Process<'_>,
    dir: &str,
    inbox: Option<&Inbox>,
    now: i64,
) -> Result<()> {
    p.check()?;
    conn.prepare_cached(concat!(
        "INSERT INTO claude_sessions (session, pid, instance, cwd, seen_at, inbox_socket, \
             inbox_token) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?7, ?8) \
         ON CONFLICT(session, pid, instance) DO UPDATE SET seen_at = excluded.seen_at, \
             ended_at = NULL, end_reason = NULL, ",
        keep_inbox_sql!(),
        " WHERE claude_sessions.ended_at IS NOT NULL OR claude_sessions.seen_at < ?6 \
             OR claude_sessions.inbox_socket IS NOT coalesce(?7, claude_sessions.inbox_socket) \
             OR claude_sessions.inbox_token IS NOT coalesce(?8, claude_sessions.inbox_token)"
    ))?
    .execute(params![
        p.session,
        p.pid,
        p.instance,
        cwd(dir),
        now,
        now.saturating_sub(SEEN_REFRESH_MS),
        inbox.map(Inbox::socket),
        inbox.map(Inbox::token),
    ])?;
    Ok(())
}

/// `p` reported its session ended. Ends only `p`'s row; a process never seen starting is recorded as
/// ended all the same — that is still evidence about it.
///
/// # Errors
/// A validation error for a malformed session, pid or instance; or a database error.
pub fn ended(
    conn: &Connection,
    _meta: &WriteMeta,
    p: &Process<'_>,
    reason: &str,
    now: i64,
) -> Result<Ended> {
    p.check()?;
    if holder(conn, p)?.is_some_and(|h| h.ended()) {
        return Ok(Ended::AlreadyEnded);
    }
    conn.prepare_cached(
        "INSERT INTO claude_sessions (session, pid, instance, cwd, seen_at, ended_at, end_reason) \
         VALUES (?1, ?2, ?3, '', ?4, ?4, ?5) \
         ON CONFLICT(session, pid, instance) DO UPDATE SET seen_at = excluded.seen_at, \
             ended_at = excluded.ended_at, end_reason = excluded.end_reason",
    )?
    .execute(params![p.session, p.pid, p.instance, now, word(reason)])?;
    end_open_subagents(conn, p, now)?;
    Ok(Ended::Recorded)
}

/// Subagent `agent_id` of `session` finished: Claude Code's `SubagentStop`. The latest end wins: a
/// subagent continued after it finished stops again, and that stop moves its end forward.
/// Observation, not changelogged (`claude_subagent_ends`); the session card counts a subagent as
/// running while its activity is later than its latest end ([`subagent_active`]), and never once its
/// session has ended.
///
/// # Errors
/// A validation error for a malformed session or an empty agent id; or a database error.
pub fn subagent_ended(
    conn: &Connection,
    _meta: &WriteMeta,
    session: &str,
    agent_id: &str,
    now: i64,
) -> Result<()> {
    check_subagent(session, agent_id)?;
    conn.prepare_cached(
        "INSERT INTO claude_subagent_ends (session, agent_id, ended_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(session, agent_id) DO UPDATE \
             SET ended_at = max(claude_subagent_ends.ended_at, excluded.ended_at)",
    )?
    .execute(params![session, agent_id, now])?;
    Ok(())
}

/// When each of `session`'s subagents finished, by agent id: its latest recorded `SubagentStop`, or
/// the end its session's last process end gave it.
///
/// # Errors
/// A database error.
pub fn subagent_ends(
    conn: &Connection,
    session: &str,
) -> Result<std::collections::HashMap<String, i64>> {
    conn.prepare_cached("SELECT agent_id, ended_at FROM claude_subagent_ends WHERE session = ?1")?
        .query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()
        .map_err(Into::into)
}

/// When a subagent was seen active, as [`subagent_active`] recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentActivity {
    /// Its type, as the newest hook event that named one reported it.
    pub agent_type: Option<String>,
    /// When it was first seen: its start, else the first of its tool calls jkb heard (Unix ms).
    pub started_at: i64,
    /// Its first activity after its latest end, else its first activity: it runs while this is later
    /// than that end (Unix ms).
    pub last_active: i64,
}

/// The existing row has no activity since its latest end. Parameters: `?1` session, `?2` agent id.
const IDLE_SINCE_END: &str = "EXISTS (SELECT 1 FROM claude_subagent_ends e \
       WHERE e.session = ?1 AND e.agent_id = ?2 \
         AND e.ended_at >= claude_subagent_activity.last_active)";

/// Subagent `agent_id` of `session`, of type `agent_type` where the hook event names one, is active at
/// `now`: Claude Code's `SubagentStart`, or a hook event of one of its tool calls. Its first record is
/// its start, so a subagent is known, with its type, before it binds to a task or files anything.
///
/// It runs while its activity is later than its latest end ([`subagent_ended`]), so one continued
/// after it finished (a `SendMessage` to a finished agent, which Claude Code resumes from its
/// transcript) runs again from its first activity after that end, until its next stop. The activity
/// moves only forward, and only when that reading would change: a subagent already running since its
/// latest end is not rewritten by its every tool call. A type, once heard, is kept; a later event that
/// names another replaces it. Observation, not changelogged (`claude_subagent_activity`).
///
/// # Errors
/// A validation error for a malformed session or an empty agent id; or a database error.
pub fn subagent_active(
    conn: &Connection,
    _meta: &WriteMeta,
    session: &str,
    agent_id: &str,
    agent_type: Option<&str>,
    now: i64,
) -> Result<()> {
    check_subagent(session, agent_id)?;
    let agent_type = agent_type.filter(|t| !t.is_empty());
    conn.prepare_cached(&format!(
        "INSERT INTO claude_subagent_activity \
             (session, agent_id, agent_type, started_at, last_active) \
         VALUES (?1, ?2, ?3, ?4, ?4) \
         ON CONFLICT(session, agent_id) DO UPDATE SET \
             agent_type = coalesce(?3, claude_subagent_activity.agent_type), \
             last_active = CASE WHEN {IDLE_SINCE_END} \
                 THEN max(claude_subagent_activity.last_active, ?4) \
                 ELSE claude_subagent_activity.last_active END \
         WHERE {IDLE_SINCE_END} \
            OR (?3 IS NOT NULL AND claude_subagent_activity.agent_type IS NOT ?3)"
    ))?
    .execute(params![session, agent_id, agent_type, now])?;
    Ok(())
}

/// Whether [`subagent_active`] would write anything for these arguments — no row yet, none since the
/// subagent's latest end, or a type the row does not hold: a plain read, so a hook event of a
/// subagent already running since its latest end opens no write transaction.
///
/// # Errors
/// A database error.
pub fn subagent_activity_due(
    conn: &Connection,
    session: &str,
    agent_id: &str,
    agent_type: Option<&str>,
) -> Result<bool> {
    let agent_type = agent_type.filter(|t| !t.is_empty());
    let current: bool = conn
        .prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM claude_subagent_activity \
              WHERE session = ?1 AND agent_id = ?2 AND NOT {IDLE_SINCE_END} \
                AND (?3 IS NULL OR claude_subagent_activity.agent_type IS ?3))"
        ))?
        .query_row(params![session, agent_id, agent_type], |r| r.get(0))?;
    Ok(!current)
}

/// Every subagent of `session` jkb has seen active ([`subagent_active`]), by agent id.
///
/// # Errors
/// A database error.
pub fn subagent_activity(
    conn: &Connection,
    session: &str,
) -> Result<std::collections::HashMap<String, SubagentActivity>> {
    conn.prepare_cached(
        "SELECT agent_id, agent_type, started_at, last_active FROM claude_subagent_activity \
         WHERE session = ?1",
    )?
    .query_map([session], |r| {
        Ok((
            r.get(0)?,
            SubagentActivity {
                agent_type: r.get(1)?,
                started_at: r.get(2)?,
                last_active: r.get(3)?,
            },
        ))
    })?
    .collect::<rusqlite::Result<_>>()
    .map_err(Into::into)
}

/// The agent ids of every subagent, of any session, that is running as [`subagent_active`] defines it:
/// active later than its latest end, or with no end at all. A subagent whose session's last process
/// ended was given an end then, so this is not every subagent ever seen.
///
/// # Errors
/// A database error.
pub fn running_subagents(conn: &Connection) -> Result<Vec<String>> {
    conn.prepare_cached(
        "SELECT DISTINCT a.agent_id FROM claude_subagent_activity a \
         WHERE NOT EXISTS (SELECT 1 FROM claude_subagent_ends e \
               WHERE e.session = a.session AND e.agent_id = a.agent_id \
                 AND e.ended_at >= a.last_active) \
         ORDER BY a.agent_id",
    )?
    .query_map([], |r| r.get(0))?
    .collect::<rusqlite::Result<_>>()
    .map_err(Into::into)
}

/// A subagent's session and id are well formed.
fn check_subagent(session: &str, agent_id: &str) -> Result<()> {
    check_session(session)?;
    if agent_id.is_empty() {
        return Err(crate::mq::QueueError::Invalid {
            what: "agent_id",
            why: "a subagent's id is not empty".to_owned(),
        }
        .into());
    }
    Ok(())
}

/// A producer proved `p` gone — no such process exists any more. Ends `p`'s row if it is live; a pid-less
/// process was never probed, so nothing is ended for one. Returns whether a row ended.
///
/// # Errors
/// A validation error for a malformed session, pid or instance; or a database error.
pub fn gone(conn: &Connection, _meta: &WriteMeta, p: &Process<'_>, now: i64) -> Result<bool> {
    p.check()?;
    if p.pid.is_empty() {
        return Ok(false);
    }
    let changed = conn
        .prepare_cached(
            "UPDATE claude_sessions SET ended_at = ?1, end_reason = ?2, seen_at = ?1 \
             WHERE session = ?3 AND pid = ?4 AND instance = ?5 AND ended_at IS NULL",
        )?
        .execute(params![now, GONE, p.session, p.pid, p.instance])?;
    if changed > 0 {
        end_open_subagents(conn, p, now)?;
    }
    Ok(changed > 0)
}

/// Process `p` of a session ended at `now`. When it was the session's last live named process, every
/// subagent of the session still running has ended with it: one with no recorded end, and one active
/// again since its latest end ([`subagent_active`]). A subagent never outlives the process that ran
/// it, and none is left to have run it. Its `SubagentStop` (fail-open, so it can be lost) is the usual
/// record; this is the one that cannot be lost, so a resume, by a new process or by the same one
/// reviving its row, brings no subagent back until it is active again. A subagent that finished and
/// stayed finished keeps its end; only its own later stop moves it forward ([`subagent_ended`]).
///
/// While any other row of the session is live, nothing is written: jkb does not know which process ran
/// which subagent, and the sweep ends a dead process's row late, often after a resume has started new
/// subagents. The last one's end ends them all. A live pid-less row counts as a holder too — the stance
/// [`state`] takes: every process the hook could not name shares it, so while it is live nothing is
/// known about who still runs what. The subagents are the ones the session's records name: bound to a
/// task, filing a run request, or seen active. A pid-less row's own end proves nothing about which ran
/// what, and records nothing.
///
/// The cost: a pid-less row is never swept ([`gone`] ends only named rows); while one is live the write
/// is skipped, and its own end writes nothing. So in a session with a pid-less row, stop-less subagents
/// end at the last named row's end only if the pid-less row ended first; otherwise only their own stop
/// ends them, since such a session never reads ended either ([`state`] says live, then unknown).
fn end_open_subagents(conn: &Connection, p: &Process<'_>, now: i64) -> Result<()> {
    if p.pid.is_empty() {
        return Ok(());
    }
    let others_live: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM claude_sessions \
              WHERE session = ?1 AND ended_at IS NULL)",
        )?
        .query_row([p.session], |r| r.get(0))?;
    if others_live {
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO claude_subagent_ends (session, agent_id, ended_at) \
         SELECT ?1, agent_id, ?2 FROM ( \
             SELECT agent_id FROM agent_bindings WHERE session = ?1 \
             UNION \
             SELECT d.agent_id FROM exec_delivery d JOIN exec_requests r ON r.id = d.request_id \
              WHERE r.session = ?1 AND d.agent_id IS NOT NULL \
             UNION \
             SELECT agent_id FROM claude_subagent_activity WHERE session = ?1 \
         ) WHERE length(agent_id) > 0 \
         ON CONFLICT(session, agent_id) DO UPDATE \
             SET ended_at = max(claude_subagent_ends.ended_at, excluded.ended_at) \
           WHERE claude_subagent_ends.ended_at < ( \
               SELECT a.last_active FROM claude_subagent_activity a \
                WHERE a.session = ?1 AND a.agent_id = claude_subagent_ends.agent_id)",
    )?
    .execute(params![p.session, now])?;
    Ok(())
}

/// Where a session's results can be posted: one live process's inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The process's pid, as recorded.
    pub pid: String,
    /// Its instance.
    pub instance: String,
    /// Its inbox.
    pub inbox: Inbox,
}

/// The live processes of `session` with an inbox whose instance is of `host_boot` (`host#boot`, an
/// instance's part before its `/pidns`), newest start first. A rebuilt container's rows never match:
/// its boot differs. The only reader of a token.
///
/// Two starts in the same millisecond are ordered by which was recorded last: [`started_with_inbox`]
/// gives every start — a revival included — the table's next rowid, so `rowid DESC` means "newest"
/// where `started_at` cannot tell. Ordering such a tie by pid ranked them by an unrelated number, and
/// the API's forwarder test saw the older inbox first in most runs.
///
/// # Errors
/// A database error, or a stored inbox that no longer validates.
pub fn inbox_targets(conn: &Connection, session: &str, host_boot: &str) -> Result<Vec<Target>> {
    let rows: Vec<(String, String, String, String)> = conn
        .prepare_cached(
            "SELECT pid, instance, inbox_socket, inbox_token FROM claude_sessions \
             WHERE session = ?1 AND ended_at IS NULL \
               AND inbox_socket IS NOT NULL AND inbox_token IS NOT NULL \
               AND (instance = ?2 OR substr(instance, 1, length(?2) + 1) = ?2 || '/') \
             ORDER BY started_at IS NULL, started_at DESC, rowid DESC",
        )?
        .query_map(params![session, host_boot], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    rows.into_iter()
        .map(|(pid, instance, socket, token)| {
            Ok(Target {
                pid,
                instance,
                inbox: Inbox::new(&socket, &token)?,
            })
        })
        .collect()
}

/// Where a [`list`] page ended: the last row it returned, in the listing's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    /// The row's `seen_at`.
    pub seen_at: i64,
    /// The row's session.
    pub session: String,
    /// The row's pid.
    pub pid: String,
    /// The row's instance.
    pub instance: String,
}

/// One page of rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// At most [`LIST_CAP`].
    pub rows: Vec<HolderRow>,
    /// Where to continue, when there are more.
    pub next: Option<Cursor>,
}

/// A page of rows, after `after`: the live ones, least recently seen first — what a sweep probes, and
/// the likeliest to be gone come first — or, with `all`, every one, most recently seen first.
///
/// The pages are keyset-ordered on (`seen_at`, session, pid, instance), so rows that do not change
/// between two pages are each returned once. A row written between pages moves: its `seen_at` rises, so
/// in the live order it may be returned again (harmless to a sweep, whose verdicts are compare-and-set)
/// and in the `all` order it may be skipped — `jkb notify sessions --all` is a listing, not a snapshot.
///
/// # Errors
/// A database error.
pub fn list(conn: &Connection, all: bool, after: Option<&Cursor>) -> Result<Page> {
    let (filter, cmp, dir) = if all {
        ("1", "<", "DESC")
    } else {
        ("ended_at IS NULL", ">", "ASC")
    };
    let sql = format!(
        "SELECT {COLUMNS} FROM claude_sessions \
         WHERE {filter} AND (?1 = 0 OR (seen_at, session, pid, instance) {cmp} (?2, ?3, ?4, ?5)) \
         ORDER BY seen_at {dir}, session {dir}, pid {dir}, instance {dir} LIMIT ?6"
    );
    let fetch = i64::try_from(LIST_CAP + 1).unwrap_or(i64::MAX);
    let (seen_at, session, pid, instance) = after.map_or((0, "", "", ""), |c| {
        (
            c.seen_at,
            c.session.as_str(),
            c.pid.as_str(),
            c.instance.as_str(),
        )
    });
    let mut rows: Vec<HolderRow> = conn
        .prepare_cached(&sql)?
        .query_map(
            params![after.is_some(), seen_at, session, pid, instance, fetch],
            row_to_holder,
        )?
        .collect::<rusqlite::Result<_>>()?;
    let next = if rows.len() > LIST_CAP {
        rows.truncate(LIST_CAP);
        rows.last().map(|r| Cursor {
            seen_at: r.seen_at,
            session: r.session.clone(),
            pid: r.pid.clone(),
            instance: r.instance.clone(),
        })
    } else {
        None
    };
    Ok(Page { rows, next })
}

#[cfg(test)]
mod tests;
