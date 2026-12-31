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
//! decision rather than observation, and not pruned. So is its "work autonomously" toggle, in
//! [`autonomy`], whose turn record ([`turn_prompt`], [`turn_stop`], [`turn_idle`]) and nudges are observation, pruned
//! with the session.

use rusqlite::{params, Connection, OptionalExtension};

use crate::notify::{check_owner_and_instance, check_session};
use crate::{Result, WriteMeta};

// The sessions extension's own migration sequence, recorded in its own history table. It is
// machine-generated, so the pedantic lints are relaxed for just this module (as `migrate.rs` does).
#[allow(clippy::pedantic)]
mod embedded {
    refinery::embed_migrations!("src/claude_session/migrations"); // harness-leak: the module's own directory
}

/// Sessions as an extension: the Claude Code session registry and what hangs off it (names, roles,
/// strategies, turns, subagents), notification sessions, session gates and worktree removals. The
/// autonomy toggle and its nudges are exec's ([`crate::autonomy`]).
pub static EXTENSION: crate::extension::Extension = crate::extension::Extension {
    name: "sessions",
    requires: &[
        &crate::mq::EXTENSION,
        &crate::design::EXTENSION,
        &crate::task::EXTENSION,
    ],
    migrations: Some(crate::extension::Migrations {
        runner: embedded::migrations::runner,
    }),
    tables: &[
        crate::extension::TableSpec::new("claude_sessions"),
        crate::extension::TableSpec::new("claude_session_names"),
        crate::extension::TableSpec::new("claude_session_roles"),
        crate::extension::TableSpec::new("claude_session_strategies"),
        crate::extension::TableSpec::new("claude_session_turns"),
        crate::extension::TableSpec::new("claude_subagent_activity"),
        crate::extension::TableSpec::new("claude_subagent_ends"),
        crate::extension::TableSpec::new("notify_sessions"),
        crate::extension::TableSpec::new("session_transcript_pulse"),
        crate::extension::TableSpec::new("branch_history"),
        crate::extension::TableSpec::new("session_gates"),
        crate::extension::TableSpec::new("worktree_removals"),
    ],
    entities: &[
        &strategy::CLAUDE_SESSION_STRATEGIES_SPEC,
        &crate::session_gate::SESSION_GATES_SPEC,
        &crate::branch_history::BRANCH_HISTORY_SPEC,
    ],
    kinds: &[],
    predicates: &[],
    namespace_types: &[],
    undo: &[],
    on_item_removed: None,
    provides: &[
        crate::extension::Provide::new(
            &crate::task::LIVENESS,
            &(&Provider as &dyn crate::task::Liveness),
        ),
        crate::extension::Provide::new(
            &crate::workflow::store::SESSION_FACTS,
            &(&Provider as &dyn crate::workflow::store::SessionFacts),
        ),
    ],
};

/// What sessions answers through the slots work declares.
struct Provider;

impl crate::task::Liveness for Provider {
    fn owner_alive(&self, conn: &crate::Conn<'_>, owner: &str) -> Result<Option<jkb_fsm::Fact>> {
        owner_alive(conn, &jkb_types::AgentId::parse(owner))
    }
}

impl crate::workflow::store::SessionFacts for Provider {
    fn claimant_sessions(&self, conn: &crate::Conn<'_>, owner: &str) -> Result<Vec<String>> {
        crate::timeline::claimant_sessions(conn, owner)
    }

    fn grant(
        &self,
        conn: &crate::Conn<'_>,
        session: &str,
    ) -> Result<Option<crate::workflow::store::GrantRow>> {
        strategy::row(conn, session)
    }

    fn display_name(&self, conn: &crate::Conn<'_>, session: &str) -> Result<Option<String>> {
        let names = names::get(conn, session)?;
        Ok(names.operator.or(names.claude_title))
    }

    fn principal_sessions(&self, conn: &crate::Conn<'_>, actor: &str) -> Result<Vec<String>> {
        crate::timeline::principal_sessions(conn, actor)
    }
}

/// What a session's card and its registry need of exec: its open sends, its autonomy toggle and
/// nudges, and the pruning of the nudges of a session that is gone.
pub trait SessionExec: Sync {
    /// Every task sent to a session and not yet taken or withdrawn: its session and when.
    ///
    /// # Errors
    /// A database error.
    fn open_sends(
        &self,
        conn: &crate::Conn<'_>,
    ) -> Result<std::collections::HashMap<jkb_types::ItemId, (String, i64)>>;

    /// Where each card's autonomy toggle stands at `now_ms`, one per card in order.
    ///
    /// # Errors
    /// A database error.
    fn autonomy_watches(
        &self,
        conn: &crate::Conn<'_>,
        cards: &[crate::timeline::SessionCard],
        now_ms: i64,
    ) -> Result<Vec<autonomy_view::Watch>>;

    /// `session`'s autonomy nudges and toggle changes, newest first.
    ///
    /// # Errors
    /// A database error.
    fn autonomy_history(
        &self,
        conn: &crate::Conn<'_>,
        session: &str,
    ) -> Result<Vec<autonomy_view::HistoryEntry>>;

    /// **The one write:** delete the nudges of every session the registry no longer has, except
    /// `keep`'s, in the caller's transaction. Observation, so not changelogged.
    ///
    /// # Errors
    /// A database error.
    fn prune_nudges(&self, conn: &crate::Conn<'_>, meta: &WriteMeta, keep: &str) -> Result<()>;
}

/// The slot sessions declares and exec fills. **Absent:** no open sends, every card's autonomy
/// `None`, no autonomy events, and pruning deletes nothing — none of which can be otherwise without
/// exec, whose tables hold rows only when it is registered.
pub static SESSION_EXEC: crate::extension::Slot<dyn SessionExec> =
    crate::extension::Slot::new("session_exec");

pub mod autonomy_view;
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
    meta: &WriteMeta,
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
    // So do its transcripts' pulses (observation).
    conn.prepare_cached(
        "DELETE FROM session_transcript_pulse \
         WHERE session NOT IN (SELECT session FROM claude_sessions) AND session <> ?1", // harness-leak: the registry table, beside its siblings
    )?
    .execute([p.session])?;
    // So do its turns and its nudges (observation); its autonomy toggle, the operator's decision, is
    // kept, as its strategy is. The nudges are exec's, pruned through its slot.
    conn.prepare_cached(
        "DELETE FROM claude_session_turns \
         WHERE session NOT IN (SELECT session FROM claude_sessions) AND session <> ?1",
    )?
    .execute([p.session])?;
    if let Some(exec) = meta.registry().get(&SESSION_EXEC) {
        exec.prune_nudges(&crate::Conn::of(conn, meta), meta, p.session)?;
    }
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

/// Subagent `agent_id` of `session` finished: Claude Code's `SubagentStop`, or the `PostToolUse` of
/// its run-ending call (its `SubagentHandback`, `exec.inbox.take` with `ends_run`), which arrives after
/// the stop and also stands in for a stop that was lost. The latest end wins, so either order gives
/// the same end: a subagent continued after it finished stops again, and that stop moves its end
/// forward.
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

/// `session`'s main agent took a prompt at `now` (`UserPromptSubmit`): its turn is open until its
/// next [`turn_stop`]. Only the main agent fires it — a subagent fires neither — so this is the
/// "a turn is in progress" fact [`autonomy`] never nudges into. Observation, not changelogged: one
/// write per turn, none per tool call.
///
/// # Errors
/// A validation error for a malformed session; a database error.
pub fn turn_prompt(conn: &Connection, _meta: &WriteMeta, session: &str, now: i64) -> Result<()> {
    check_session(session)?;
    conn.prepare_cached(
        "INSERT INTO claude_session_turns (session, prompt_at) VALUES (?1, ?2) \
         ON CONFLICT(session) DO UPDATE SET \
             prompt_at = max(coalesce(claude_session_turns.prompt_at, ?2), ?2)",
    )?
    .execute(params![session, now])?;
    Ok(())
}

/// `session`'s main agent ended its turn at `now` (`Stop`): see [`turn_prompt`].
///
/// # Errors
/// A validation error for a malformed session; a database error.
pub fn turn_stop(conn: &Connection, _meta: &WriteMeta, session: &str, now: i64) -> Result<()> {
    check_session(session)?;
    conn.prepare_cached(
        "INSERT INTO claude_session_turns (session, stop_at) VALUES (?1, ?2) \
         ON CONFLICT(session) DO UPDATE SET \
             stop_at = max(coalesce(claude_session_turns.stop_at, ?2), ?2)",
    )?
    .execute(params![session, now])?;
    Ok(())
}

/// `session`'s main agent sat at an empty prompt at `now` (the idle-prompt `Notification`,
/// [`crate::notify::is_idle_prompt`]): a turn still open is closed at `now`. Claude Code fires no `Stop`
/// when the operator interrupts a turn, so without this an interrupted turn read as in progress
/// until the next prompt, and [`autonomy`] never nudged the session it was switched on for. A turn
/// already closed keeps its `Stop` time, which is when it went quiet; `now` is later than the
/// interrupt (the notification comes after the prompt has sat idle), so the idle time it starts is
/// never longer than the truth.
///
/// # Errors
/// A validation error for a malformed session; a database error.
pub fn turn_idle(conn: &Connection, _meta: &WriteMeta, session: &str, now: i64) -> Result<()> {
    check_session(session)?;
    conn.prepare_cached(
        "UPDATE claude_session_turns SET stop_at = ?2 \
         WHERE session = ?1 AND prompt_at IS NOT NULL AND prompt_at <= ?2 \
           AND (stop_at IS NULL OR stop_at < prompt_at)",
    )?
    .execute(params![session, now])?;
    Ok(())
}

/// One transcript's size and modification time, as the sampler read them (the Work floor's signal C).
/// Nothing of the file's content: these two numbers are all that cross.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pulse {
    /// The session whose transcript it is.
    pub session: String,
    /// The subagent, or `None` for the session's main transcript.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Its size in bytes.
    pub size: u64,
    /// Its modification time (Unix ms).
    pub mtime_ms: i64,
}

/// The most pulses one [`pulse`] stores.
pub const MAX_PULSES: usize = 256;

/// The longest subagent id a pulse names.
const MAX_AGENT_ID_BYTES: usize = 128;

/// Store `pulses` at `now`: each transcript's size and modification time, and — when either moved
/// since the stored reading — that it grew, at its modification time. A reading equal to the stored
/// one refreshes only when it was seen. Every write moves the row's rowid past every other row's, so
/// the table's `max(rowid)` is the Work floor's "a pulse changed" lookup
/// (`crate::work_floor::seq`). Answers how many rows were written.
///
/// Observation, not changelogged (`session_transcript_pulse`), and pruned with its session.
///
/// # Errors
/// A validation error for more than [`MAX_PULSES`], a malformed session, an empty or overlong agent
/// id, or a negative time; or a database error.
pub fn pulse(conn: &Connection, _meta: &WriteMeta, pulses: &[Pulse], now: i64) -> Result<usize> {
    if pulses.len() > MAX_PULSES {
        return Err(crate::mq::QueueError::Invalid {
            what: "pulses",
            why: format!("at most {MAX_PULSES} a call"),
        }
        .into());
    }
    for p in pulses {
        check_session(&p.session)?;
        if let Some(a) = &p.agent_id {
            if a.is_empty() || a.len() > MAX_AGENT_ID_BYTES {
                return Err(crate::mq::QueueError::Invalid {
                    what: "agent_id",
                    why: format!("a subagent's id is 1 to {MAX_AGENT_ID_BYTES} bytes"),
                }
                .into());
            }
        }
        if p.mtime_ms < 0 {
            return Err(crate::mq::QueueError::Invalid {
                what: "mtime_ms",
                why: "a modification time is not before 1970".to_owned(),
            }
            .into());
        }
    }
    let mut written = 0;
    for p in pulses {
        let size = i64::try_from(p.size).unwrap_or(i64::MAX);
        written += conn
            .prepare_cached(
                "INSERT INTO session_transcript_pulse \
                     (session, agent_id, size, mtime_ms, grew_at_ms, seen_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5) \
                 ON CONFLICT(session, agent_id) DO UPDATE SET \
                     grew_at_ms = CASE WHEN excluded.size <> session_transcript_pulse.size \
                                         OR excluded.mtime_ms <> session_transcript_pulse.mtime_ms \
                                       THEN excluded.mtime_ms \
                                       ELSE session_transcript_pulse.grew_at_ms END, \
                     size = excluded.size, mtime_ms = excluded.mtime_ms, \
                     seen_at_ms = excluded.seen_at_ms, \
                     rowid = (SELECT max(rowid) + 1 FROM session_transcript_pulse)",
            )?
            .execute(params![
                p.session,
                p.agent_id.as_deref().unwrap_or(""),
                size,
                p.mtime_ms,
                now
            ])?;
    }
    Ok(written)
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
    /// When it was last heard from: its newest hook event, to within [`SUBAGENT_SEEN_REFRESH_MS`]
    /// (Unix ms). What the session summary's quiet bound reads, never what ends or reopens it.
    pub last_seen: i64,
}

/// How stale a subagent's [`SubagentActivity::last_seen`] may grow before a hook event of its rewrites
/// it: one write a minute per running subagent, however many tool calls it makes, against a quiet
/// bound of half an hour (`timeline::SUBAGENT_QUIET_AFTER_MS`).
pub const SUBAGENT_SEEN_REFRESH_MS: i64 = 60 * 1000;

/// The existing row has no activity since its latest end. Parameters: `?1` session, `?2` agent id. An
/// end equal to the activity counts as idle, so a row V051 ended at its activity is reopened by the
/// next one.
const IDLE_SINCE_END: &str = "EXISTS (SELECT 1 FROM claude_subagent_ends e \
       WHERE e.session = ?1 AND e.agent_id = ?2 \
         AND e.ended_at >= claude_subagent_activity.last_active)";

/// Subagent `agent_id` of `session`, of type `agent_type` where the hook event names one, is active at
/// `now`: Claude Code's `SubagentStart`, or a hook event of one of its tool calls other than the one
/// that ends its run (its `SubagentHandback`, whose `PostToolUse` is its end: [`subagent_ended`]). Its
/// first record is its start, so a subagent is known, with its type, before it binds to a task or files
/// anything.
///
/// It runs while its activity is later than its latest end ([`subagent_ended`]), so one continued
/// after it finished (a `SendMessage` to a finished agent, which Claude Code resumes from its
/// transcript) runs again from its first activity after that end, until its next stop. The activity
/// moves only forward, and only when that reading would change: a subagent already running since its
/// latest end is not rewritten by its every tool call. A type, once heard, is kept; a later event that
/// names another replaces it. When it was last heard from (`last_seen`) moves forward too, but only
/// once it is [`SUBAGENT_SEEN_REFRESH_MS`] old, so a running subagent costs one write a minute.
/// Observation, not changelogged (`claude_subagent_activity`).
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
             (session, agent_id, agent_type, started_at, last_active, last_seen) \
         VALUES (?1, ?2, ?3, ?4, ?4, ?4) \
         ON CONFLICT(session, agent_id) DO UPDATE SET \
             agent_type = coalesce(?3, claude_subagent_activity.agent_type), \
             last_active = CASE WHEN {IDLE_SINCE_END} \
                 THEN max(claude_subagent_activity.last_active, ?4) \
                 ELSE claude_subagent_activity.last_active END, \
             last_seen = max(claude_subagent_activity.last_seen, ?4) \
         WHERE {IDLE_SINCE_END} \
            OR (?3 IS NOT NULL AND claude_subagent_activity.agent_type IS NOT ?3) \
            OR claude_subagent_activity.last_seen <= ?4 - ?5"
    ))?
    .execute(params![
        session,
        agent_id,
        agent_type,
        now,
        SUBAGENT_SEEN_REFRESH_MS
    ])?;
    Ok(())
}

/// Whether [`subagent_active`] would write anything for these arguments at `now` — no row yet, none
/// since the subagent's latest end, a type the row does not hold, or a `last_seen`
/// [`SUBAGENT_SEEN_REFRESH_MS`] old: a plain read, so a hook event of a subagent already running since
/// its latest end, and heard from within the minute, opens no write transaction.
///
/// # Errors
/// A database error.
pub fn subagent_activity_due(
    conn: &Connection,
    session: &str,
    agent_id: &str,
    agent_type: Option<&str>,
    now: i64,
) -> Result<bool> {
    let agent_type = agent_type.filter(|t| !t.is_empty());
    let current: bool = conn
        .prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM claude_subagent_activity \
              WHERE session = ?1 AND agent_id = ?2 AND NOT {IDLE_SINCE_END} \
                AND (?3 IS NULL OR claude_subagent_activity.agent_type IS ?3) \
                AND claude_subagent_activity.last_seen > ?4 - ?5)"
        ))?
        .query_row(
            params![session, agent_id, agent_type, now, SUBAGENT_SEEN_REFRESH_MS],
            |r| r.get(0),
        )?;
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
        "SELECT agent_id, agent_type, started_at, last_active, last_seen \
         FROM claude_subagent_activity WHERE session = ?1",
    )?
    .query_map([session], |r| {
        Ok((
            r.get(0)?,
            SubagentActivity {
                agent_type: r.get(1)?,
                started_at: r.get(2)?,
                last_active: r.get(3)?,
                last_seen: r.get(4)?,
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

/// Process `p` of a session ended at `now`: every subagent of the session it may have run has ended
/// with it — one with no recorded end, and one active again since its latest end
/// ([`subagent_active`]). A subagent never outlives the process that ran it. Its `SubagentStop`
/// (fail-open, so it can be lost) is the usual record; this is the one that cannot be lost, so a
/// resume, by a new process or by the same one reviving its row, brings no subagent back until it is
/// active again. A subagent that finished and stayed finished keeps its end; only its own later stop
/// moves it forward ([`subagent_ended`]).
///
/// **Which subagents it may have run.** jkb does not record which process ran which subagent, so the
/// evidence is the registry's own process starts: a subagent runs inside one process, and a process
/// that started after the subagent's last recorded activity cannot have run that activity. So when
/// `p` ends:
/// - while no other row of the session is live, every open subagent has ended (it was the last);
/// - while others are live, the open subagents whose last activity is earlier than the start
///   (`process_started_at`) of **every** live row have ended. A subagent continued later (a
///   `SendMessage`, a resume) records activity again, which moves its `last_active` past the new
///   process's start and keeps it running.
///
/// A live row with no recorded start, or a pid-less one, "may have run it": while one is live,
/// nothing is ended by another row's end — the stance [`state`] takes, since every process the hook
/// could not name shares a pid-less row. A pid-less row's own end proves nothing and records nothing.
/// No timeout stands in for any of this: before this rule, a coordinator resumed after a container
/// rebuild had a new live row, so the agents that died with the old container never got an end and
/// were counted running for ever.
///
/// The subagents are the ones the session's records name: bound to a task, filing a run request, or
/// seen active. One with no activity record has no last activity to compare, so only the last row's
/// end ends it (as before).
fn end_open_subagents(conn: &Connection, p: &Process<'_>, now: i64) -> Result<()> {
    if p.pid.is_empty() {
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO claude_subagent_ends (session, agent_id, ended_at) \
         SELECT ?1, c.agent_id, ?2 FROM ( \
             SELECT agent_id FROM agent_bindings WHERE session = ?1 \
             UNION \
             SELECT d.agent_id FROM exec_delivery d JOIN exec_requests r ON r.id = d.request_id \
              WHERE r.session = ?1 AND d.agent_id IS NOT NULL \
             UNION \
             SELECT agent_id FROM claude_subagent_activity WHERE session = ?1 \
         ) c WHERE length(c.agent_id) > 0 \
           AND (NOT EXISTS (SELECT 1 FROM claude_sessions l \
                             WHERE l.session = ?1 AND l.ended_at IS NULL) \
                OR (NOT EXISTS (SELECT 1 FROM claude_sessions l \
                                 WHERE l.session = ?1 AND l.ended_at IS NULL \
                                   AND (l.pid = '' OR l.process_started_at IS NULL)) \
                    AND EXISTS (SELECT 1 FROM claude_subagent_activity a \
                                 WHERE a.session = ?1 AND a.agent_id = c.agent_id \
                                   AND a.last_active < (SELECT min(l.process_started_at) \
                                         FROM claude_sessions l \
                                        WHERE l.session = ?1 AND l.ended_at IS NULL)))) \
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
    let fetch = i64::try_from(LIST_CAP + 1).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare_cached(&list_sql(all, after.is_some()))?;
    let rows = match after {
        None => stmt.query_map(params![first_page_bound(all), fetch], row_to_holder)?,
        Some(c) => stmt.query_map(
            params![c.seen_at, c.session, c.pid, c.instance, fetch],
            row_to_holder,
        )?,
    };
    let mut rows: Vec<HolderRow> = rows.collect::<rusqlite::Result<_>>()?;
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

/// The one statement a [`list`] page runs: the live order or every row (`all`), and a first page or
/// one continuing after a cursor (`resumed`).
///
/// Four texts, not one with a `?1 = 0 OR` escape: that disjunction stops `SQLite` from range-seeking
/// an index, so every page walked it from its start. Each text is a range seek on
/// `idx_claude_sessions_live_seen` (the live order; its filter is repeated verbatim, so the partial
/// index applies) or `idx_claude_sessions_seen` (`all`, walked backwards), with no sort. Before them
/// (V019 has only the primary key) every page read and sorted the whole registry on the writer,
/// measured at 0.4-8.3 s under a land run's load. A test plans every text this returns.
///
/// A first page is a range seek too: it bounds `seen_at` by [`first_page_bound`], which every row
/// meets, so it returns what an unbounded walk would, but plans as a `SEARCH` the plan audit can tell
/// from a scan of the registry. Without the bound the first page planned as `SCAN … USING INDEX`,
/// which `LIMIT` stopped early but which the audit cannot tell from a read of every row.
///
/// A first page binds `?1` (the bound) and `?2` (the limit); a resumed one binds the cursor as
/// `?1`-`?4` and the limit as `?5`.
fn list_sql(all: bool, resumed: bool) -> String {
    let (filter, cmp, bound, dir) = if all {
        ("WHERE", "<", "<=", "DESC")
    } else {
        ("WHERE ended_at IS NULL AND", ">", ">=", "ASC")
    };
    let (range, limit) = if resumed {
        (
            format!("(seen_at, session, pid, instance) {cmp} (?1, ?2, ?3, ?4)"),
            "?5",
        )
    } else {
        (format!("seen_at {bound} ?1"), "?2")
    };
    format!(
        "SELECT {COLUMNS} FROM claude_sessions {filter} {range} \
         ORDER BY seen_at {dir}, session {dir}, pid {dir}, instance {dir} LIMIT {limit}"
    )
}

/// The `seen_at` bound a first [`list`] page seeks from: the least `i64` for the live order
/// (ascending), the greatest for `all` (descending). `seen_at` is an `INTEGER NOT NULL` that only an
/// `i64` is ever bound to, and [`row_to_holder`] reads it as one, so every row the listing can return
/// meets the bound.
const fn first_page_bound(all: bool) -> i64 {
    if all {
        i64::MAX
    } else {
        i64::MIN
    }
}

#[cfg(test)]
mod tests;
