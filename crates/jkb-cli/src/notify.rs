//! `jkb notify hook`: the Claude Code hook's client of the notification machine (design r3.2 N1,
//! `openspec/changes/jkb-message-queue/design-r3.md`; the machine itself is
//! [`jkb_core::notify`]).
//!
//! **The hook decides nothing and performs nothing.** It reads the hook payload, sends what it
//! observed to `jkb serve` — one `notify.event`, plus a `session.*` request at a session's start and
//! end — and exits. The daemon runs the lifecycle table
//! against its own record of the session and puts the effects on the `claude/notify` queue, where
//! the notifier on the Mac picks them up. So a hook in the dev container — which cannot reach the
//! Mac's notification centre, and must never open the host's database — works exactly as one on the
//! host does.
//!
//! **It never opens a database** (`tests/cli.rs` `notify_needs_no_database`). It runs after every
//! tool call: opening one costs ~110 ms, and a database a newer migration has locked this binary out
//! of would stop every withdrawal. When the daemon cannot be reached, notifications stop — the
//! stated residual of design R1 — and the hook stays silent.
//!
//! **Silent and bounded, whatever happens.** A hook's stdout lands in the transcript, and a hook that
//! blocks holds up the session, so: at most [`CONNECT`] to connect and [`TOTAL`] per request, nothing
//! on stdout, and every failure appended to `~/.jkb/logs/notify-hook.log` instead of reported.
//!
//! **The one thing only the producer can do is probe a pid** — the daemon cannot see a container's
//! processes. So at `SessionStart` the hook asks the daemon which notifications are on screen
//! (`notify.open_sessions`), decides for each whether its session is provably gone ([`verdict`]), and
//! tells the daemon (`notify.gone`). That sweep is the only route by which a killed session's
//! Alerts-style notification — which waits for ever by design — comes down.
//!
//! **It also feeds the session registry** (tasks S6.4, [`jkb_core::claude_session`];
//! docs/daemon-and-messaging.md, "The session registry"): `SessionStart` sends `session.started`,
//! `SessionEnd` sends `session.ended`, every `notify.event` marks its process running, and the same
//! sweep ends the processes it proves gone (`session.list`, `session.gone`) — the only way a killed
//! `claude` or a restarted container, which send no `SessionEnd` (measured), is ever recorded as ended.
//! `jkb notify sweep` runs that same sweep on request, with no session starting (the app runs it in
//! the container at its start and from the Sessions tab's *Check again*).
//!
//! **And what the session is called** (the Sessions design's name ladder): the main agent's prompt,
//! turn end and start send `session.observe` last — the prompt's first line, and Claude Code's own
//! title from the payload's `session_title` or the transcript ([`title`]).

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use jkb_api::{ApiError, Backend, ErrorCode, GoneRow, HookEvent, Inbox, Request, Response};
use jkb_fsm::Fact;

use crate::NotifyCmd;

mod owner;
mod title;

pub(crate) use owner::{owner_id, owner_in};

/// How long the hook waits to connect to the daemon.
pub const CONNECT: Duration = Duration::from_millis(200);

/// How long one request may take. `SessionStart` — a start and a sweep — starts no request once this
/// has passed since the hook began, so it is bounded by about twice this (a request started just before
/// the deadline runs its own full `TOTAL`), once per session. `SessionEnd`'s own, shorter limit is
/// [`SESSION_END_SECOND_REQUEST`]. A failed connect's retries and their pauses fit inside it
/// (`RemoteBackend` holds the whole request to one deadline), so a request is bounded by this however
/// its connects went.
pub const TOTAL: Duration = Duration::from_secs(1);

/// `SessionEnd`'s hooks get 1.5 s by default (Claude Code's hooks documentation), and it sends two
/// requests: the second starts only this soon after the hook began (measured from [`hook`]'s first
/// line, so the shim's and this binary's start-up come on top), because it may itself take a full
/// [`TOTAL`] — 0.3 + 1.0 s leaves 200 ms for start-up inside the budget. That margin is assumed, not
/// measured (docs/daemon-and-messaging.md). A warm round trip on the host is a few milliseconds. A hook killed at the budget logs nothing, so this is what keeps a slow end
/// visible in the log instead.
pub const SESSION_END_SECOND_REQUEST: Duration = Duration::from_millis(300);

/// The log grows to this, then starts again beside its predecessor (`.1`).
const LOG_CAP_BYTES: u64 = 256 * 1024;

/// Run a `jkb notify` verb. `hook` never fails: it logs its failures rather than returning them.
///
/// # Errors
/// `sessions`: the daemon could not be reached or refused. `sweep`: the daemon could not be reached,
/// or a step of the sweep failed or ran out of time (each is printed on stderr first).
pub fn run(cmd: &NotifyCmd, json: bool) -> Result<()> {
    match cmd {
        NotifyCmd::Events => {
            for (name, _) in HOOK_EVENTS {
                println!("{name}");
            }
        }
        NotifyCmd::Topic => println!("{}", jkb_core::notify::TOPIC),
        NotifyCmd::Hook => hook(),
        NotifyCmd::Sessions { all, live_ids } => sessions(*all, *live_ids, json)?,
        NotifyCmd::Sweep => sweep_now(json)?,
    }
    Ok(())
}

/// `jkb notify sweep`: the `SessionStart` sweep, asked for (the session registry design, "A sweep
/// can be asked for, not only run at a start"). The hook's own [`sweep`] — the same verdicts, the
/// same compare-and-set `session.gone`, the same budget measured from this command's start, the same
/// paging — with no session to exempt, because none is starting.
fn sweep_now(json: bool) -> Result<()> {
    let began = Instant::now();
    let url = crate::remote::daemon_url();
    // The hook's client: the container credential outside the sandbox, the hook's deadlines.
    let backend = crate::remote::client(&url, crate::remote::Purpose::Hook)
        .map_err(|e| anyhow::anyhow!("{}", e.message))?;
    let instance = instance();
    let swept = sweep(
        &Edge {
            began,
            backend: &backend,
            // A sweep sends nothing in its own name: no owner, no inbox.
            owner: String::new(),
            resume: resume_path(&instance),
            instance,
            inbox: None,
            probe: &crate::owner::pid_alive,
        },
        None,
    );
    print!("{}", swept_text(&swept, json)?);
    for failure in &swept.failures {
        eprintln!("jkb notify sweep: {failure}");
    }
    if swept.failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!(
            "the sweep did not finish cleanly ({} failure(s) above)",
            swept.failures.len()
        )
    }
}

/// What `jkb notify sweep` prints: each session whose process row it ended, once, one per line, or
/// `{"ended": [...]}`. A row, not necessarily the session: another process may still hold it.
fn swept_text(swept: &Swept, json: bool) -> Result<String> {
    let mut ended: Vec<&str> = Vec::new();
    for s in &swept.ended {
        if !ended.contains(&s.as_str()) {
            ended.push(s);
        }
    }
    if json {
        return Ok(format!(
            "{}\n",
            serde_json::to_string(&serde_json::json!({ "ended": ended }))?
        ));
    }
    let mut out = String::new();
    for s in ended {
        out.push_str(s);
        out.push('\n');
    }
    Ok(out)
}

/// `jkb notify sessions`: the session registry, as the daemon holds it.
/// List the registry's sessions, or just the ids the transcript sweep must hold.
///
/// **`live_ids` exists so the sweep's keep list has one implementation.** `.container/run.sh` used to
/// take this command's `--json` and pull `.[].session` out with `jq` — a second answer to "which
/// sessions count", in another language, which went on handing out ids from rows that had been open
/// for months after the reaper's own answer learned not to. The rule is
/// [`crate::transcripts::live_ids`] and both callers apply it.
fn sessions(all: bool, live_ids: bool, json: bool) -> Result<()> {
    let url = crate::remote::daemon_url();
    let backend = crate::remote::client(&url, crate::remote::Purpose::Hook)
        .map_err(|e| anyhow::anyhow!("{}", e.message))?;
    let mut sessions: Vec<jkb_api::ClaudeSession> = Vec::new();
    let mut after = None;
    loop {
        match backend.call(Request::SessionList { all, after }) {
            Ok(Response::ClaudeSessions {
                sessions: page,
                next,
            }) => {
                sessions.extend(page);
                match next {
                    Some(next) => after = Some(next),
                    None => break,
                }
            }
            Ok(other) => anyhow::bail!("session.list: unexpected {other:?}"),
            Err(e) => anyhow::bail!("session.list: {}", e.message),
        }
    }
    let sessions = keep_latest(sessions);
    if live_ids {
        for id in crate::transcripts::live_ids(
            sessions.into_iter().map(|s| (s.session, s.seen_at)),
            jkb_core::mq::now_ms(),
        ) {
            println!("{id}");
        }
        return Ok(());
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&sessions)?);
        return Ok(());
    }
    for s in &sessions {
        println!("{}", session_line(s));
    }
    Ok(())
}

/// The rows of every page, each once. A row written between two pages can come back on a later one
/// (docs/daemon-and-messaging.md): its later copy is kept, in its later place. One pass, so a registry of many
/// pages costs linear time.
fn keep_latest(rows: Vec<jkb_api::ClaudeSession>) -> Vec<jkb_api::ClaudeSession> {
    let mut seen = std::collections::HashSet::new();
    let mut kept: Vec<_> = rows
        .into_iter()
        .rev()
        .filter(|r| seen.insert((r.session.clone(), r.pid.clone(), r.instance.clone())))
        .collect();
    kept.reverse();
    kept
}

/// One process's hold on a session, on one line: id, state, process and where it runs.
fn session_line(s: &jkb_api::ClaudeSession) -> String {
    // STALENESS IS PART OF THE STATE. A row with no end record prints as "live" here, and
    // `--live-ids` on this same command excludes it once nothing has been seen of it for
    // `LIVE_SEEN_WITHIN_MS` — so an operator checking why a transcript was archived read a listing
    // that flatly contradicted the keep list, with nothing in the output to tell the two apart.
    // Nothing closes a container session's row, so "live" here is routinely months old.
    let unseen_ms = jkb_core::mq::now_ms().saturating_sub(s.seen_at);
    let how = match (&s.end_reason, &s.start_source) {
        (Some(reason), _) => format!("ended ({reason})"),
        (None, _) if unseen_ms >= crate::transcripts::LIVE_SEEN_WITHIN_MS => {
            format!("open, unseen {}h", unseen_ms / 3_600_000)
        }
        (None, Some(source)) => format!("live ({source})"),
        (None, None) => "live (seen)".to_owned(),
    };
    let pid = if s.pid.is_empty() { "?" } else { &s.pid };
    format!(
        "{}  {how}  pid {pid} on {}  inbox {}  {}",
        s.session,
        s.instance,
        if s.inbox { "yes" } else { "no" },
        s.cwd
    )
}

/// The Claude Code hook events this command answers to, and the ONE place they are spelled.
///
/// `SessionStart` maps to no machine event — it drives the sweep over records other sessions
/// left — but it belongs here because the question this table answers is "which registrations
/// must exist", and a name that drifts out of `.claude/settings.json` or the shim is silent in
/// the worst way: renaming the `SessionStart` literal alone disabled the sweep permanently with
/// every check still green. `jkb notify events` prints it so
/// `scripts/tests/notify-hook.test.sh` can diff all three spellings instead of two.
const HOOK_EVENTS: &[(&str, Option<HookEvent>)] = &[
    ("Notification", Some(HookEvent::Needed)),
    ("PostToolUse", Some(HookEvent::ToolFinished)),
    ("UserPromptSubmit", Some(HookEvent::UserActed)),
    ("Stop", Some(HookEvent::TurnEnded)),
    ("SessionEnd", Some(HookEvent::SessionEnded)),
    ("SessionStart", None),
];

/// What a payload asks of the daemon: requests, in order, and then perhaps the sweep. Nothing at all
/// for an event we do not act on.
#[derive(Debug, Default, PartialEq)]
struct Ask {
    requests: Vec<Request>,
    sweep: bool,
    /// The payload's session, sanitized, or empty.
    session: String,
    /// What the payload says of the session's name, sent as `session.observe` once [`handle`] has
    /// read Claude's title from the transcript (I/O, so not here).
    naming: Option<Naming>,
}

/// What a payload tells of its session's name (the Sessions design's name ladder, rungs 4 and 5).
#[derive(Debug, Default, PartialEq)]
struct Naming {
    /// `UserPromptSubmit`'s prompt, its first line only: the store keeps the session's first.
    first_message: Option<String>,
    /// The payload's `session_title`: the operator's `/rename` inside Claude.
    title: Option<String>,
    /// The transcript, where Claude's generated title is ([`title`]).
    transcript: Option<PathBuf>,
}

impl Naming {
    /// The `session.observe` this asks for, with Claude's title: the payload's, else the transcript's.
    /// `None` when there is nothing to say.
    fn request(self, session: &str) -> Option<Request> {
        let claude_title = self.title.or_else(|| {
            self.transcript
                .as_deref()
                .and_then(|p| title::from_transcript(p, session))
        });
        (self.first_message.is_some() || claude_title.is_some()).then(|| Request::SessionObserve {
            session: session.to_owned(),
            first_message: self.first_message,
            claude_title,
        })
    }
}

/// The payload's field naming the hook event, read by [`ask`] and by the log's [`LogContext`].
const EVENT_FIELD: &str = "hook_event_name";

/// The payload, read into what it asks for. `owner` and `instance` are handed in, resolved at the
/// edge, so this is a pure function of its arguments.
///
/// A payload that names no session sends nothing addressed to one, but `SessionStart` still sweeps:
/// the sweep is about other sessions.
fn ask(raw: &str, owner: &str, instance: &str, inbox: Option<&Inbox>) -> Result<Ask> {
    let payload: serde_json::Value =
        serde_json::from_str(raw).context("the hook payload is not JSON")?;
    let field = |k: &str| {
        payload
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned()
    };
    let Some((_, event)) = HOOK_EVENTS.iter().find(|(n, _)| *n == field(EVENT_FIELD)) else {
        return Ok(Ask::default());
    };
    let session = jkb_core::notify::sanitize(&field("session_id"));
    // Claude Code names these; an absent one is still an event worth recording.
    let word = |k: &str| {
        let w = field(k);
        if w.is_empty() {
            "unknown".to_owned()
        } else {
            w
        }
    };
    let mut out = Ask {
        requests: Vec::new(),
        sweep: event.is_none(),
        session: session.clone(),
        naming: None,
    };
    if session.is_empty() {
        return Ok(out);
    }
    // The main agent's prompts, turns and starts carry what the session is called; a subagent's
    // (`agent_id`) are its own work, never the session's name.
    let names_session = matches!(
        event,
        None | Some(HookEvent::UserActed | HookEvent::TurnEnded)
    ) && field("agent_id").is_empty();
    if names_session {
        let nonempty = |v: String| (!v.trim().is_empty()).then_some(v);
        let naming = Naming {
            first_message: (*event == Some(HookEvent::UserActed))
                .then(|| field("prompt"))
                .and_then(|p| jkb_core::claude_session::names::one_line(&p)),
            title: nonempty(field("session_title")),
            transcript: nonempty(field("transcript_path")).map(PathBuf::from),
        };
        out.naming = (naming != Naming::default()).then_some(naming);
    }
    match event {
        None => out.requests.extend(session_start_request(
            &payload,
            owner,
            instance,
            inbox.cloned(),
        )),
        Some(event) => {
            out.requests.push(Request::NotifyEvent {
                session: session.clone(),
                event: *event,
                tool: field("tool_name"),
                message: field("message"),
                cwd: field("cwd"),
                owner: owner.to_owned(),
                instance: instance.to_owned(),
                // Every event but the end makes the process's row live, and may be what creates it:
                // the row must then carry the inbox, or results reach the session only on the
                // operator's next prompt. The end's row is about to be ended; it needs none.
                inbox: if *event == HookEvent::SessionEnded {
                    None
                } else {
                    inbox.cloned()
                },
            });
            if *event == HookEvent::SessionEnded {
                out.requests.push(Request::SessionEnded {
                    session: session.clone(),
                    reason: word("reason"),
                    pid: owner.to_owned(),
                    instance: instance.to_owned(),
                });
            }
        }
    }
    Ok(out)
}

/// The variables Claude Code exports to every hook, `SessionStart` included, naming this process's
/// inbox socket and its token.
pub const INBOX_SOCKET_VAR: &str = crate::harness::claude_code::delivery::SOCKET_VAR;
/// See [`INBOX_SOCKET_VAR`].
pub const INBOX_TOKEN_VAR: &str = crate::harness::claude_code::delivery::TOKEN_VAR;

/// This process's inbox, from the hook's environment: both variables, or none.
#[must_use]
pub fn inbox_from_env() -> Option<Inbox> {
    let socket = std::env::var(INBOX_SOCKET_VAR).ok()?;
    let token = std::env::var(INBOX_TOKEN_VAR).ok()?;
    (!socket.is_empty() && !token.is_empty()).then_some(Inbox { socket, token })
}

/// The `session.started` a `SessionStart` payload asks for — the ONE builder, which both
/// `jkb notify hook` (the project's notification shim) and the managed `jkb attest hook` call, so a
/// session in a repository whose settings run no notification hook still registers its process and
/// its inbox. `None` when the payload names no session. The upsert is idempotent and keeps an inbox a
/// start without one would otherwise leave out, so two callers are safe.
#[must_use]
pub fn session_start_request(
    payload: &serde_json::Value,
    owner: &str,
    instance: &str,
    inbox: Option<Inbox>,
) -> Option<Request> {
    let field = |k: &str| payload.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let session = jkb_core::notify::sanitize(field("session_id"));
    if session.is_empty() {
        return None;
    }
    let source = match field("source") {
        "" => "unknown",
        s => s,
    };
    Some(Request::SessionStarted {
        session,
        source: source.to_owned(),
        pid: owner.to_owned(),
        instance: instance.to_owned(),
        cwd: field("cwd").to_owned(),
        inbox,
    })
}

/// Where this process's pids mean something, as `host[#boot][/pidns]`:
///
/// * `host` — the machine's name;
/// * `boot` — in the dev container, the container's boot: the pid namespace its entrypoint recorded
///   in the marker (`JKB_NS_MARKER`, `.container/README.md`, "The discriminator is namespace
///   identity");
/// * `pidns` — the pid namespace **this process** is in (`/proc/self/ns/pid`), where there is one.
///
/// The boot is what lets a sweep prove a whole container instance gone: a container keeps its
/// hostname across `docker stop`/`start` but its entrypoint writes a new marker, and one container
/// runs one boot at a time — so a record from the same host with a different boot names processes
/// that no longer exist anywhere. The marker is readable from nested sandboxes too (`bwrap --bind / /`),
/// so every process of a boot agrees on it.
///
/// **The process's own namespace is what makes a pid probe sound.** A nested sandbox shares the
/// hostname and the marker but not the pid namespace — measured in the Bash sandbox,
/// `/proc/self/ns/pid` was `pid:[4026532823]` while the marker said `pid:[4026532556]` — so without
/// it a `claude` started in a sandbox would have read the outer sessions' records as its own
/// instance, probed their pids in a namespace where they do not exist, and withdrawn every live
/// prompt in the container. With it, two instances are equal only when a pid means the same process
/// in both. (Found by the stage-5 review.)
pub(crate) fn instance() -> String {
    let boot = std::env::var_os("JKB_NS_MARKER").and_then(|p| std::fs::read_to_string(p).ok());
    let pidns = std::fs::read_link("/proc/self/ns/pid")
        .ok()
        .map(|l| l.to_string_lossy().into_owned());
    instance_from(&crate::owner::hostname(), boot.as_deref(), pidns.as_deref())
}

/// The instance string, from its parts. Each part is cleaned of control characters and of the two
/// separators, and bounded, so the whole stays inside the daemon's 150-byte limit.
pub(crate) fn instance_from(host: &str, marker: Option<&str>, pidns: Option<&str>) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_control() && *c != '#' && *c != '/')
            .take(48)
            .collect()
    };
    let mut out = clean(host);
    if let Some(boot) = marker
        .and_then(|m| m.lines().find_map(|l| l.strip_prefix("pid=")))
        .map(clean)
        .filter(|b| !b.is_empty())
    {
        out.push('#');
        out.push_str(&boot);
    }
    if let Some(ns) = pidns.map(clean).filter(|n| !n.is_empty()) {
        out.push('/');
        out.push_str(&ns);
    }
    out
}

/// Whether an instance names neither a boot nor a pid namespace — the macOS host, whose instance is its
/// hostname alone. The dev container always records both, and a Linux host its namespace. An empty
/// instance names nothing, so it is not the host either: a pid recorded without one must never be
/// probed here (stage-1 review, round 2).
fn is_bare(instance: &str) -> bool {
    !instance.is_empty() && !instance.contains(['#', '/'])
}

/// Whether a pid recorded in `theirs` means the same process here, in `mine`.
///
/// Equal instances do — never empty ones, which name nothing. So do two bare ones, even with different
/// names: a bare instance is the machine
/// `jkb serve` runs on — its clients are that host and its containers — and that machine's name changes
/// under it (macOS renames the host on a network change), which would otherwise leave a session that
/// ended under the new name recorded live for ever (stage-1 review).
fn same_pid_space(theirs: &str, mine: &str) -> bool {
    !theirs.is_empty() && !mine.is_empty() && (theirs == mine || (is_bare(theirs) && is_bare(mine)))
}

/// An instance string's host and boot.
fn host_and_boot(instance: &str) -> (&str, Option<&str>) {
    let without_ns = instance.split_once('/').map_or(instance, |(head, _)| head);
    match without_ns.split_once('#') {
        Some((host, boot)) => (host, Some(boot)),
        None => (without_ns, None),
    }
}

/// Whether the session a record names — by its `owner` pid and the `instance` that pid belongs to —
/// is provably gone, as seen from this process. The notification record and the registry row ask the
/// same question of the same two fields.
///
/// * **The same instance** — same host, boot and pid namespace, or both the bare host
///   ([`same_pid_space`]): its owner pid means the same process here, so probe it — by the kernel,
///   with `EPERM` counted as alive ([`crate::owner::pid_alive`]).
/// * **Another boot of this same container** — same host, both with a boot, the boots differ: every
///   process of that boot is gone, whatever namespace either side is in.
/// * **Anything else** — the host from a container, another container, a nested sandbox of this
///   boot, a record with no owner — is [`Fact::Unknown`]: nothing here can establish it, and
///   `Unknown` never withdraws.
pub(crate) fn verdict(
    owner: &str,
    instance: &str,
    mine: &str,
    probe: impl Fn(u32) -> Fact,
) -> Fact {
    let Ok(pid) = owner.parse::<u32>() else {
        return Fact::Unknown;
    };
    if same_pid_space(instance, mine) {
        return match probe(pid) {
            Fact::No => Fact::No,
            _ => Fact::Unknown,
        };
    }
    match (host_and_boot(instance), host_and_boot(mine)) {
        ((their_host, Some(theirs)), (my_host, Some(ours)))
            if their_host == my_host && theirs != ours =>
        {
            Fact::No
        }
        _ => Fact::Unknown,
    }
}

/// Everything a hook invocation touches outside its arguments, resolved once at the edge.
struct Edge<'a> {
    /// When the hook began: what every time limit is measured from.
    began: Instant,
    backend: &'a dyn Backend,
    owner: String,
    instance: String,
    /// This process's inbox, from the environment.
    inbox: Option<Inbox>,
    probe: &'a dyn Fn(u32) -> Fact,
    /// Where a sweep that runs out of time leaves the registry page it was on, for the next sweep from
    /// this instance to resume at ([`resume_path`]); `None` keeps nothing, and every sweep starts at
    /// the first page.
    resume: Option<PathBuf>,
}

/// Where a sweep from `instance` keeps the page to resume at: beside the hook's log, one file per
/// instance — the host and every container boot page the same registry, but each judges only its own
/// rows, and one's place in the listing is not another's. `None` for an empty instance, which judges
/// nothing.
fn resume_path(instance: &str) -> Option<PathBuf> {
    if instance.is_empty() {
        return None;
    }
    let name: String = instance
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    Some(log_path().with_file_name(format!("notify-sweep.{name}.cursor")))
}

/// The page a previous sweep stopped on, if it left one.
fn resume_from(path: Option<&Path>) -> Option<String> {
    let cursor = std::fs::read_to_string(path?).ok()?;
    let cursor = cursor.trim();
    (!cursor.is_empty()).then(|| cursor.to_owned())
}

/// Leave `after` for the next sweep to resume at, or — with `None`, a sweep that reached the last
/// page — nothing, so the next one starts at the first page again. Best-effort: a cursor that cannot
/// be kept costs a sweep from the start, never a wrong verdict, because every end is a
/// compare-and-set.
fn leave_resume(path: Option<&Path>, after: Option<&str>) {
    let Some(path) = path else { return };
    match after {
        Some(cursor) => {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, cursor);
        }
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// One hook invocation. Returns the failures to log — never an error, because nothing a hook can
/// return reaches anyone but the session it would disturb.
fn handle(raw: &str, edge: &Edge<'_>) -> Vec<String> {
    let started = edge.began;
    let mut ask = match ask(raw, &edge.owner, &edge.instance, edge.inbox.as_ref()) {
        Ok(ask) => ask,
        Err(e) => return vec![stamped("payload", started, &format!("{e:#}"))],
    };
    // Last, after the event and the registry's start: the name is the least urgent thing a hook
    // sends, and an older daemon that refuses the op costs only a logged line.
    if let Some(observe) = ask.naming.take().and_then(|n| n.request(&ask.session)) {
        ask.requests.push(observe);
    }
    // The first request always goes; a later one only while it can still finish inside the event's
    // budget.
    let last_start = if ask.sweep {
        TOTAL
    } else {
        SESSION_END_SECOND_REQUEST
    };
    let mut failures = Vec::new();
    for (i, request) in ask.requests.into_iter().enumerate() {
        let op = request.op();
        if i > 0 && started.elapsed() >= last_start {
            failures.push(stamped(op, started, "out of time; not sent"));
            continue;
        }
        if let Err(e) = call_with_inbox_fallback(edge.backend, request) {
            failures.push(failure(op, started, &e));
        }
    }
    if ask.sweep {
        failures.extend(sweep(edge, Some(&ask.session)).failures);
    }
    failures
}

/// Sends `request`; if a daemon older than its `inbox` field refuses it as unknown
/// (`deny_unknown_fields`), sends it once more without the inbox. The event and the start must still be
/// recorded there — a lost one is what leaves a running session recorded as ended — and an older
/// daemon could not have kept the inbox anyway. Only that refusal is retried: anything else would hit
/// the second request too.
pub(crate) fn call_with_inbox_fallback(
    backend: &dyn Backend,
    mut request: Request,
) -> Result<Response, ApiError> {
    let refused = match backend.call(request.clone()) {
        Err(e)
            if e.code == ErrorCode::BadRequest && e.message.contains("unknown field `inbox`") =>
        {
            e
        }
        other => return other,
    };
    match &mut request {
        Request::NotifyEvent { inbox, .. } | Request::SessionStarted { inbox, .. }
            if inbox.is_some() =>
        {
            *inbox = None;
        }
        _ => return Err(refused),
    }
    backend.call(request)
}

/// A failure of `op`, stamped with how far into the hook's budget it came ([`stamped`]).
fn failure(op: &str, began: Instant, e: &ApiError) -> String {
    stamped(op, began, &format!("{:?}: {}", e.code, e.message))
}

/// `<op> +<elapsed>ms: <what>` — every failure the hook or a sweep reports, stamped where it is pushed
/// with the time since `began`, so a connect timeout (about [`CONNECT`]), a request deadline (about
/// [`TOTAL`]) and an instant refusal can be told apart in the log.
fn stamped(op: &str, began: Instant, what: &str) -> String {
    format!("{op} +{}ms: {what}", began.elapsed().as_millis())
}

/// What a sweep did: the sessions whose row it ended, in order, and what failed.
#[derive(Debug, Default)]
struct Swept {
    ended: Vec<String>,
    failures: Vec<String>,
}

const OUT_OF_TIME: &str = "the sweep ran out of time; the next session resumes it";

/// The `SessionStart` sweep, over what provably-gone processes left: their notifications are withdrawn,
/// and their registry rows ended. It starts no request once [`TOTAL`] has passed since the hook began,
/// so the invocation ends within about twice that; whatever is left is swept by the next session to
/// start.
///
/// What each verdict was computed from goes back with its request: the daemon acts only if the record
/// still names that owner in that instance, so a session resumed since the listing is spared.
///
/// **The starting session's own registry rows are never judged** (`starting`). It is running — this is
/// its start — so an earlier process of it proved dead (it was killed, then resumed) must not leave it
/// recorded as ended if its own `session.started` was just lost (stage-1 review). A later sweep, from
/// another session, ends that row, by which time this process's own row is live. An asked-for sweep
/// (`jkb notify sweep`) has no session starting, so it passes `None` and exempts none.
///
/// Returns the sessions whose row it ended (a `session.gone` the daemon answered `ended`), in order,
/// and its failures.
fn sweep(edge: &Edge<'_>, starting: Option<&str>) -> Swept {
    let started = edge.began;
    let mut failures = Vec::new();
    let mut ended = Vec::new();
    let out_of_time = |failures: &mut Vec<String>, op: &str| {
        let late = started.elapsed() >= TOTAL;
        if late {
            failures.push(stamped(op, started, OUT_OF_TIME));
        }
        late
    };
    let done = |failures: Vec<String>, ended: Vec<String>| Swept { ended, failures };

    if out_of_time(&mut failures, "notify.open_sessions") {
        return done(failures, ended);
    }
    match edge.backend.call(Request::NotifyOpenSessions {}) {
        Ok(Response::Sessions { sessions }) => {
            for record in sessions {
                if verdict(&record.owner, &record.instance, &edge.instance, edge.probe) != Fact::No
                {
                    continue;
                }
                if out_of_time(&mut failures, "notify.gone") {
                    return done(failures, ended);
                }
                if let Err(e) = edge.backend.call(Request::NotifyGone {
                    session: record.session,
                    owner: record.owner,
                    instance: record.instance,
                }) {
                    failures.push(failure("notify.gone", started, &e));
                }
            }
        }
        Ok(other) => failures.push(stamped(
            "notify.open_sessions",
            started,
            &format!("unexpected {other:?}"),
        )),
        Err(e) => failures.push(failure("notify.open_sessions", started, &e)),
    }

    sweep_registry(edge, starting, &mut failures, &mut ended, &out_of_time);
    done(failures, ended)
}

/// The registry half of [`sweep`]: end the rows of processes provably gone, pushing each session whose
/// row the daemon ended onto `ended`.
fn sweep_registry(
    edge: &Edge<'_>,
    starting: Option<&str>,
    failures: &mut Vec<String>,
    ended: &mut Vec<String>,
    out_of_time: &dyn Fn(&mut Vec<String>, &str) -> bool,
) {
    // Page by page, so rows this process can never judge — another container's, the host's from here,
    // pid-less ones — cannot fill the one page and hide one it could (stage-1 review, round 2).
    //
    // **From where the last sweep stopped**, not from the first page. The listing is least recently
    // seen first, so rows no sweep here can judge — every earlier container's, for up to the registry's
    // 90 days — sort ahead of this instance's, and a sweep that began at the first page every time spent
    // its whole budget paging past them (measured: tens of thousands of such rows, and the hook log
    // saying "ran out of time" at every start while this container's dead rows were never reached).
    //
    // The listing is walked as a circle: a sweep that resumed mid-listing goes round to the first page
    // once it reaches the last, and stops at the first page holding a row seen no earlier than the
    // first row it listed — where it came in. So one with the time for it covers every row once, and
    // a run of short ones covers every row in turn. The order is by `seen_at`, which is all a client
    // can compare: the cursor is opaque.
    let resume = edge.resume.as_deref();
    let mut after = resume_from(resume);
    let resumed = after.is_some();
    let mut came_in: Option<i64> = None;
    let mut wrapped = false;
    let mut many = true;
    loop {
        if out_of_time(failures, "session.list") {
            leave_resume(resume, after.as_deref());
            return;
        }
        let page = edge.backend.call(Request::SessionList {
            all: false,
            after: after.clone(),
        });
        let (sessions, next) = match page {
            Ok(Response::ClaudeSessions { sessions, next }) => (sessions, next),
            Ok(other) => {
                failures.push(stamped(
                    "session.list",
                    edge.began,
                    &format!("unexpected {other:?}"),
                ));
                return;
            }
            Err(e) => {
                failures.push(failure("session.list", edge.began, &e));
                // A kept cursor the daemon cannot read names no page: start again from the first.
                if after.is_some() && matches!(e.code, ErrorCode::Invalid | ErrorCode::BadRequest) {
                    leave_resume(resume, None);
                }
                return;
            }
        };
        if resumed && !wrapped && came_in.is_none() {
            came_in = sessions.first().map(|r| r.seen_at);
        }
        let round = wrapped && came_in.is_some_and(|at| sessions.iter().any(|r| r.seen_at >= at));
        let gone: Vec<GoneRow> = sessions
            .into_iter()
            .filter(|row| {
                starting != Some(row.session.as_str())
                    && verdict(&row.pid, &row.instance, &edge.instance, edge.probe) == Fact::No
            })
            .map(|row| GoneRow {
                session: row.session,
                pid: row.pid,
                instance: row.instance,
            })
            .collect();
        if !end_rows(edge, gone, &mut many, failures, ended, out_of_time) {
            leave_resume(resume, after.as_deref());
            return;
        }
        match next {
            // Round to where it came in: every row has been judged once.
            _ if round => {
                leave_resume(resume, None);
                return;
            }
            Some(next) => after = Some(next),
            None if resumed && !wrapped => {
                wrapped = true;
                after = None;
            }
            None => {
                leave_resume(resume, None);
                return;
            }
        }
    }
}

/// End `gone` — one page's provably gone rows — pushing each session whose row the daemon ended onto
/// `ended`. All in one `session.gone_many` while `many` holds; a daemon older than that op refuses it
/// as a request it cannot read, and then `many` is cleared and these rows, and every later page's, go
/// as one `session.gone` each. Returns `false` when it stopped because the time ran out.
fn end_rows(
    edge: &Edge<'_>,
    gone: Vec<GoneRow>,
    many: &mut bool,
    failures: &mut Vec<String>,
    ended: &mut Vec<String>,
    out_of_time: &dyn Fn(&mut Vec<String>, &str) -> bool,
) -> bool {
    if gone.is_empty() {
        return true;
    }
    if *many {
        if out_of_time(failures, "session.gone_many") {
            return false;
        }
        let sessions: Vec<String> = gone.iter().map(|r| r.session.clone()).collect();
        match edge
            .backend
            .call(Request::SessionGoneMany { rows: gone.clone() })
        {
            Ok(Response::SessionGoneMany { ended: flags }) => {
                // A row the daemon did not end moved since the listing (the compare-and-set refused):
                // it stands.
                ended.extend(
                    sessions
                        .into_iter()
                        .zip(flags)
                        .filter_map(|(s, e)| e.then_some(s)),
                );
                return true;
            }
            Err(e) if e.code == ErrorCode::BadRequest => *many = false,
            Ok(other) => {
                failures.push(stamped(
                    "session.gone_many",
                    edge.began,
                    &format!("unexpected {other:?}"),
                ));
                return true;
            }
            Err(e) => {
                failures.push(failure("session.gone_many", edge.began, &e));
                return true;
            }
        }
    }
    for row in gone {
        if out_of_time(failures, "session.gone") {
            return false;
        }
        match edge.backend.call(Request::SessionGone {
            session: row.session.clone(),
            pid: row.pid,
            instance: row.instance,
        }) {
            Ok(Response::SessionGone { ended: true }) => ended.push(row.session),
            // The row moved since the listing (the compare-and-set refused): it stands.
            Ok(Response::SessionGone { ended: false }) => {}
            Ok(other) => failures.push(stamped(
                "session.gone",
                edge.began,
                &format!("unexpected {other:?}"),
            )),
            Err(e) => failures.push(failure("session.gone", edge.began, &e)),
        }
    }
    true
}

/// Decide and send. This is what the hook shim calls.
fn hook() {
    let began = Instant::now();
    let mut raw = String::new();
    let read = std::io::stdin().read_to_string(&mut raw);
    let log = log_path();
    let instance = instance();
    let ctx = LogContext::new(&raw, instance.clone(), began);
    if let Err(e) = read {
        append_log(
            &log,
            &ctx,
            &[stamped(
                "payload",
                began,
                &format!("reading the hook payload: {e}"),
            )],
        );
        return;
    }
    let url = crate::remote::daemon_url();
    // Deadlines and the down marker come with every hook client (`remote::client`).
    let backend = match crate::remote::client(&url, crate::remote::Purpose::Hook) {
        Ok(b) => b,
        Err(e) => {
            append_log(&log, &ctx, &[failure("client", began, &e)]);
            return;
        }
    };
    let owner = owner_in(&instance, owner_id);
    let failures = handle(
        &raw,
        &Edge {
            began: ctx.began,
            backend: &backend,
            owner,
            resume: resume_path(&instance),
            instance,
            inbox: inbox_from_env(),
            probe: &crate::owner::pid_alive,
        },
    );
    append_log(&log, &ctx, &failures);
}

fn log_path() -> PathBuf {
    std::env::var_os("HOME")
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
        .join(".jkb/logs/notify-hook.log")
}

/// Who wrote a log line: the hook event, the process, and the instance it sent — so a line from a
/// real session's hook can be told from anything else that ran `jkb notify hook` (a sandboxed writer
/// shows a pid namespace other than the container marker's), computed once per invocation.
struct LogContext {
    /// The payload's event name ([`EVENT_FIELD`]), `-` when there is none.
    event: String,
    pid: u32,
    /// The instance the hook sends ([`instance`]), `-` when empty.
    instance: String,
    /// When the hook began: what each failure's elapsed time is measured from.
    began: Instant,
}

/// How much of a payload's event name a log line keeps.
const EVENT_CAP_CHARS: usize = 40;

/// A log line is cut to this many bytes, the cut marked with an ellipsis, so a batch stays one small
/// write.
const LINE_CAP_BYTES: usize = 2048;

impl LogContext {
    /// The context for a hook reading `raw`. The event is read leniently, apart from the payload's own
    /// parse, so a payload that cannot be read still gets an attributable line.
    fn new(raw: &str, instance: String, began: Instant) -> Self {
        let event = serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|v| {
                v.get(EVENT_FIELD)
                    .and_then(serde_json::Value::as_str)
                    .map(token)
            })
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| "-".to_owned());
        let instance = if instance.is_empty() {
            "-".to_owned()
        } else {
            instance
        };
        LogContext {
            event,
            pid: std::process::id(),
            instance,
            began,
        }
    }
}

/// `s` as one space-free token for a log line: control characters and whitespace dropped, bounded.
fn token(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .take(EVENT_CAP_CHARS)
        .collect()
}

/// One log line, newline-terminated:
/// `<now_ms> <event> pid=<pid> instance=<instance> <failure>`, cut to [`LINE_CAP_BYTES`].
fn log_line(now: i64, ctx: &LogContext, failure: &str) -> String {
    let mut line = format!(
        "{now} {} pid={} instance={} {}",
        ctx.event,
        ctx.pid,
        ctx.instance,
        failure.replace(['\n', '\r'], " ")
    );
    if line.len() > LINE_CAP_BYTES {
        let ellipsis = '\u{2026}';
        let mut cut = LINE_CAP_BYTES - ellipsis.len_utf8();
        while !line.is_char_boundary(cut) {
            cut -= 1;
        }
        line.truncate(cut);
        line.push(ellipsis);
    }
    line.push('\n');
    line
}

/// Append failures, one line each, best-effort, **in one write**: the batch is formatted into one
/// buffer and written with a single `write_all` on the `O_APPEND` file, which POSIX keeps in one piece
/// for a regular file — so concurrent hooks never splice their lines together, as per-line writes did.
/// Past [`LOG_CAP_BYTES`] the log is moved aside to `.1` first (see [`rotate`]), so a daemon that
/// stays down — a failure per tool call — cannot fill the disk.
fn append_log(path: &Path, ctx: &LogContext, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(mut f) = open_log(path) else {
        return;
    };
    if f.metadata().is_ok_and(|m| m.len() >= LOG_CAP_BYTES) {
        if let Some(fresh) = rotate(path, &f) {
            f = fresh;
        }
    }
    let now = jkb_core::mq::now_ms();
    let batch: String = lines.iter().map(|l| log_line(now, ctx, l)).collect();
    let _ = f.write_all(batch.as_bytes());
}

fn open_log(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

/// Move the over-cap log `full` — open, and measured through its descriptor — aside to `.1`, **at
/// most once per file**, and return the fresh log to write to; `None` when this hook does not rotate,
/// and it then writes to `full`, wherever that file now is.
///
/// Two hooks that both saw the file over its cap used to both rename the path: the second rename
/// moved the first one's fresh log over `.1`, losing the file just rotated. Now a hook rotates only
/// while it holds `full`'s exclusive `flock`, taken **non-blocking** — a hook that finds it held
/// writes and leaves, never waits past its budget — and only if the path still names the very file
/// (device and inode) it measured. Only a lock holder renames the path, so the path cannot change
/// between that check and the rename; once renamed it never names that file again, so a later
/// holder of the lock finds it gone and does not rotate. A hook that does not rotate writes to its
/// open descriptor, which follows the file to `.1`: its line is kept, at the cost of `.1` running a
/// few lines past the cap. A filesystem without `flock` falls back to the identity check alone.
fn rotate(path: &Path, full: &std::fs::File) -> Option<std::fs::File> {
    use rustix::fs::{flock, FlockOperation};
    use std::os::unix::fs::MetadataExt as _;
    // Any other error is a filesystem without locking: the identity check still narrows the race.
    if flock(full, FlockOperation::NonBlockingLockExclusive) == Err(rustix::io::Errno::WOULDBLOCK) {
        return None;
    }
    let measured = full.metadata().ok()?;
    let named = std::fs::metadata(path).ok()?;
    if (named.dev(), named.ino()) != (measured.dev(), measured.ino()) {
        return None; // another hook rotated it already
    }
    std::fs::rename(path, path.with_extension("log.1")).ok()?;
    // The lock goes when `full` is closed, after this hook has its fresh file.
    open_log(path).ok()
}

#[cfg(test)]
mod inbox_tests;
#[cfg(test)]
mod tests;
