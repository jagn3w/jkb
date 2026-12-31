//! Remote mode: `jkb` in a process that must not open a database (design r3.2 H2).
//!
//! Set `JKB_REMOTE=http://<host>:<port>` (or bare `<host>:<port>`) and every command either reaches the knowledge base through
//! `jkb serve` or is refused — before it has done anything. It is for the dev container, because a
//! process on the container's kernel opening the host's `jkb.db` corrupts it. The container has set
//! it since the cutover (tasks S6.5), with no database of its own; `.container/README.md` records
//! the path and what checks it.
//!
//! **The table is a `match`, not a list.** [`support`] names every [`Command`] with no wildcard arm,
//! so adding a subcommand does not compile until somebody decides whether it may run remotely. A
//! list with a test that every subcommand appears would say the same thing one build later.

use std::path::PathBuf;

use anyhow::{bail, Result};

use super::exec_cli::ExecCmd;
use super::onboard::OnboardCmd;
use super::rbac_cli::RoleCmd;
use super::{
    CheckCmd, Cli, Command, CommandsCmd, DesignCmd, NsCmd, StagingCmd, TaskCmd, TaskReviewCmd,
};

/// How a command behaves with `JKB_REMOTE` set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// Served through the daemon.
    Ported,
    /// Needs no database at all, so it runs here as usual.
    NoDatabase,
    /// Refused, with the reason.
    Refused(&'static str),
}

const HOST_ONLY: &str =
    "it acts on the host itself (host files, services or processes), so it runs \
                         on the host, never through the daemon";
const NOT_YET: &str = "not ported to the daemon yet; run it on the host";

/// Whether `command` may run in remote mode. Exhaustive on purpose — see the module doc.
#[must_use]
#[allow(clippy::too_many_lines)] // a flat table: one arm per command, no wildcard, by design
pub const fn support(command: &Command) -> Support {
    match command {
        Command::Notify { .. }
        | Command::Guide
        | Command::Commands { .. }
        | Command::Attest { .. }
        | Command::Exec {
            cmd:
                ExecCmd::Pin { .. }
                | ExecCmd::Base { .. }
                | ExecCmd::Diff { .. }
                // The container's forwarder builds its own client, with the container credential.
                | ExecCmd::Forward { .. }
                // ...and so does its land runner; the land gate talks to nothing.
                | ExecCmd::LandRunner { .. }
                | ExecCmd::LandGate,
        }
        // Git and the files themselves (the Code tab's host reads).
        | Command::Code { .. }
        // Git, git's ref lines on stdin and the embedded scanner: the pre-push hook's scan.
        | Command::Scrub { .. }
        // Git and a verified base, like `exec base`.
        | Command::Staging {
            cmd: StagingCmd::Ready { .. },
        } => Support::NoDatabase,
        Command::Serve { .. } => {
            Support::Refused("the daemon runs on the host, next to the database")
        }
        Command::Mount { .. }
        | Command::Sync { .. }
        | Command::Service { .. }
        // Setting a repo up binds its checkout (`jkb onboard <dir>`, `onboard new`), as `mount` does.
        | Command::Onboard(super::onboard::OnboardArgs {
            cmd: None | Some(OnboardCmd::New { .. }),
            ..
        })
        // Writes the credential to this host's own filesystem.
        | Command::Role {
            cmd: RoleCmd::RotateContainer { .. },
        }
        // It embeds with the host's model (tasks F5).
        | Command::Index { .. }
        // A repair and a copy of the database change the host (design-s6-4.md I); the report does not.
        | Command::Doctor {
            fix: true, ..
        }
        | Command::Doctor {
            backup: Some(_), ..
        }
        | Command::Task {
            // A sweep over every task; and breaking a land lease is the host operator's escape:
            // nothing here can prove its holder gone.
            cmd: TaskCmd::Mirror
                | TaskCmd::Land {
                    break_lock: true,
                    ..
                },
        } => Support::Refused(HOST_ONLY),
        // The queue, and the agent read set (tasks S6.1). `ops_cli::handles` names the same reads for
        // dispatch; `the_ported_reads_are_the_ones_ops_cli_handles` holds the two together.
        // The store half through `onboard.status`; the checkout read here.
        Command::Onboard(_)
        | Command::Mq { .. }
        // A run request is a record: the daemon takes the requester from the caller's ticket, and
        // runs nothing (the Executions design).
        | Command::Exec { .. }
        // Roles and workflows are ops; the daemon enforces who may run which.
        | Command::Role { .. }
        | Command::Workflow { .. }
        // The board's ops: the daemon records the author and holds every rule.
        | Command::Board { .. }
        | Command::Query { .. }
        | Command::Search { .. }
        | Command::Find { .. }
        | Command::Recent { .. }
        | Command::Ls { .. }
        | Command::Tree { .. }
        | Command::Grep { .. }
        | Command::Cat { .. }
        // Parsed here, stored there (tasks S6.3): the daemon is sent only the extracted text.
        | Command::Ingest { .. }
        | Command::Doctor { .. }
        // git here, the tasks and findings through the ops (stage 5); a landing is an op the
        // daemon admits and the container's land runner runs.
        | Command::Staging { .. }
        // A session's landing gate, read by anyone; setting it and sending a session work are the
        // operator's (the daemon refuses others).
        | Command::Session { .. }
        // The daemon refuses everyone but the operator.
        | Command::Repo { .. }
        // git and the check itself here, the record through the ops.
        | Command::Check { .. }
        // git here, the watch and its reads through the ops (the daemon's poller holds the token).
        | Command::Ci { .. }
        // Any item, the edge walk and the sync archive (stage 5).
        | Command::Stat { .. }
        | Command::Item { .. }
        | Command::Related { .. }
        | Command::Blob { .. }
        | Command::History { .. }
        | Command::Inv { .. }
        // Every design read and write is an op (D53.4); `--stdin` reads only this process's stdin.
        | Command::Design { .. }
        // Reads over the transition logs, claims and the session registry.
        | Command::Timeline { .. }
        // Reads over the activity spool and the same records; `status` reads this machine's build
        // pools here, and `hook` never reaches remote mode (`main` runs it first).
        | Command::Trace { .. }
        // Every queue read and write is an op; `--stdin` reads only this process's stdin.
        | Command::Queue { .. }
        // Every tool an op; a file or URL is read here and only its text sent (design-s6-4.md K).
        | Command::Mcp
        | Command::Ns {
            cmd: NsCmd::Ls { .. } | NsCmd::Mv { .. } | NsCmd::Step { .. },
        }
        | Command::Task {
            cmd:
                TaskCmd::Next { .. }
                | TaskCmd::Show { .. }
                | TaskCmd::Subtasks { .. }
                | TaskCmd::Why { .. }
                | TaskCmd::Unplanned { .. }
                | TaskCmd::SuggestStep { .. }
                | TaskCmd::Board { .. }
                // The task-mutate set (tasks S6.2); `jkb_api::tasks` refuses the writes that would
                // have this host's sync write a file outside the container's view.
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
                // The session verbs (tasks S6.4): git here, the database through the ops — the
                // worktree-removal records and the sweep lease included (stage 3).
                | TaskCmd::Start { .. }
                | TaskCmd::Work { .. }
                | TaskCmd::Abandon { .. }
                | TaskCmd::Sessions
                // The land lock is a lease, and a gate is run, never stored, from here (stage 4).
                | TaskCmd::Land {
                    break_lock: false,
                    ..
                }
                | TaskCmd::Landed { .. }
                // A review's findings and its record, and crash recovery, probed here (stage 5).
                | TaskCmd::Review { .. }
                | TaskCmd::Reclaim { .. }
                // `gh` and git here, the history through the ops (stage 5).
                | TaskCmd::Pr { .. }
                | TaskCmd::CloseMerged { .. }
                // git here, the tasks and the close through the ops.
                | TaskCmd::Reconcile { .. }
                | TaskCmd::Gate {
                    cmd: None,
                    clear: false,
                },
        } => Support::Ported,
        // A stored gate is a command the host runs later (decision A): a client reads it, and runs it
        // where it is, but never stores one.
        Command::Task {
            cmd: TaskCmd::Gate { .. },
        } => Support::Refused(
            "a stored gate is a shell command the host runs, so only the host stores one; run \
             `jkb task gate` with a command on the host",
        ),
        Command::Ns { .. }
        | Command::Tag { .. }
        | Command::Task { .. }
        | Command::View { .. }
        => Support::Refused(NOT_YET),
        // It reverts any transaction, the host's own included (design-s6-4.md J).
        Command::Undo { .. } => Support::Refused(
            "it reverts any transaction, the host's own included, so it runs only on the host",
        ),
    }
}

/// Whether `command` does work here that the daemon's RBAC cannot judge: it reads a file the caller
/// NAMES and sends on only what it read, or it runs a command the caller WROTE.
///
/// RBAC judges the op, never which file fed it or what an inline gate does: whether `jkb ingest
/// ~/repos/other/.env` or `jkb task land x --gate 'cat …'` may run is a question about ingesting or
/// landing. The attestation hook therefore never approves a line carrying one
/// (`rbac_cli::attestation`): an approval overrides the session's own rules, a read rule among
/// them, so the line is deferred to those rules -- the user's decision (2026-10-02), the same one
/// that took the readers off `HARMLESS`. Reading jkb's own state -- the checkout's git, the
/// container credential, a gate the host stored -- is not this: the caller names none of it.
///
/// Exhaustive like [`support`], for the same reason: a new subcommand does not compile until
/// somebody decides. The one wildcard is inside `task`, whose verbs are task ops; a new `task` verb
/// that reads a named file or runs a given command has to be added here by hand.
#[must_use]
pub fn beyond_rbac(command: &Command) -> bool {
    match command {
        // A file is read and parsed here; a URL is rendered, which reads no local file.
        Command::Ingest { path, .. } => !jkb_ingest::is_url(path),
        // Its `ingest_path` tool reads a file here, named in a request on stdin this cannot see.
        Command::Mcp
        // `design source` reads and hashes the files the caller names.
        | Command::Design {
            cmd: DesignCmd::Source { .. },
        }
        // Prints the files, and the git, of the directory the caller names.
        | Command::Code { .. }
        // Reads the checkout the caller names: its docs, notes, TODO lines and git config.
        | Command::Onboard(_)
        // A check run runs a command the caller wrote, exactly like an inline gate: the attest hook
        // must never approve it, so the session's own rules judge the wrapped command. A recorded
        // report comes from stdin, treated like `task review file -`, as a file the caller names.
        | Command::Check {
            cmd: CheckCmd::Run { .. } | CheckCmd::Record { .. },
        } => true,
        // The review result, from a file -- or from stdin with `-`, which an approved line can fill
        // only from `echo`, with text the model wrote: a redirect, or any other command piping in,
        // is never approved. A `--clean` round reads nothing at all.
        Command::Task {
            cmd: TaskCmd::Review {
                cmd: TaskReviewCmd::File { from, .. },
            },
        } => from.as_ref().is_some_and(|f| f.as_os_str() != "-"),
        // An inline gate is a shell command the caller wrote, run here with `sh -c`. Landing on the
        // gate the host stored names nothing, and stays approvable.
        Command::Task {
            cmd: TaskCmd::Land { gate, .. },
        } => gate.is_some(),
        // `design export --to` writes the design's render to a file the caller names (and records
        // it as the design's target). Every other `design` verb is an op on the design alone:
        // `export` without `--to` writes the target the design already holds, and `--check` reads
        // only the checkout's `docs/`.
        Command::Design {
            cmd: DesignCmd::Export { to, .. },
        } => to.is_some(),
        Command::Task { .. }
        // Reads only the pushing checkout's git and git's ref lines, and answers a verdict: it names no
        // file and runs no command the caller wrote.
        | Command::Scrub { .. }
        // Refused with `JKB_REMOTE` set ([`support`]): they would read here, but never run here.
        | Command::Mount { .. }
        | Command::Sync { .. }
        | Command::Service { .. }
        | Command::Serve { .. }
        | Command::Index { .. }
        | Command::Undo { .. }
        // Name no local file to read.
        | Command::Query { .. }
        | Command::Search { .. }
        | Command::Ns { .. }
        | Command::Tag { .. }
        // `staging land --repo` asks git only for the repository's main root and the branch's tip;
        // `staging ci fetch` asks the daemon's CI poller, naming only the repository's key.
        | Command::Staging { .. }
        | Command::Session { .. }
        | Command::Repo { .. }
        // `show`, `reuse` and `waive` read only the checkout's git (run and record are above).
        | Command::Check { .. }
        // Reads only the checkout's git, for the branch's tip.
        | Command::Ci { .. }
        | Command::Commands { .. }
        | Command::View { .. }
        | Command::Doctor { .. }
        | Command::Notify { .. }
        | Command::Role { .. }
        // A post's body is read from stdin, which an approved line fills only from a here-doc or
        // `echo` -- text the model wrote, like `task edit --stdin`.
        | Command::Board { .. }
        | Command::Workflow { .. }
        | Command::Attest { .. }
        | Command::Mq { .. }
        // Hashes the files of the repository it names, and sends only the digest; what runs is
        // decided by the operator, who reads the request.
        | Command::Exec { .. }
        | Command::Ls { .. }
        | Command::Grep { .. }
        | Command::Cat { .. }
        | Command::Tree { .. }
        | Command::Find { .. }
        | Command::Recent { .. }
        | Command::Stat { .. }
        | Command::Guide
        | Command::Item { .. }
        | Command::Related { .. }
        | Command::Inv { .. }
        | Command::Design { .. }
        | Command::Timeline { .. }
        | Command::Trace { .. }
        | Command::Queue { .. }
        | Command::Blob { .. }
        | Command::History { .. } => false,
    }
}

/// The daemon address from [`REMOTE_VAR`], if remote mode is on, as a URL. `host:port` with no
/// scheme is taken as `http://host:port` — the shape of `jkb serve --addr`, and the one the dev
/// container sets, because `.container/container.json`'s comment stripper (`lib.sh` `dc_strip`)
/// cannot tell a URL's `//` from a comment.
#[must_use]
pub fn target() -> Option<String> {
    target_from(std::env::var(REMOTE_VAR).ok())
}

/// The variable that switches remote mode on. `.container/check-config.sh` reads the name from this
/// line and holds `container.json`'s `containerEnv` to it, because a rename here with the config
/// left behind puts every `jkb` in the container back on a database of its own — or, since
/// the cutover dropped that database, on none — silently. The notification hook's address drifted
/// that way once, as `JKB_DAEMON_URL` in the code and nothing in the config. It is not the only
/// spelling: the refusal messages below, `scripts/lib.sh`'s activation probe and its stub test name
/// `JKB_REMOTE` literally, and a rename must change them too.
pub const REMOTE_VAR: &str = "JKB_REMOTE";

fn target_from(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .map(|v| {
            if v.contains("://") {
                v
            } else {
                format!("http://{v}")
            }
        })
}

/// Where `jkb serve` is, for a process that talks to it without being in remote mode — the
/// notification hook, which never opens a database in any mode: remote mode's daemon when
/// [`REMOTE_VAR`] is set (the dev container's case), else the address `jkb serve` binds by default,
/// the host's own loopback.
#[must_use]
pub fn daemon_url() -> String {
    daemon_url_from(target())
}

fn daemon_url_from(target: Option<String>) -> String {
    target.unwrap_or_else(|| format!("http://{}", jkb_daemon::DEFAULT_ADDR))
}

/// The file whose recent modification means the daemon at `url` was just unreachable, shared by
/// every client of that daemon in this home so a burst of short-lived processes pays one connect
/// timeout. Keyed by port like the token: one marker per home let a daemon that was down on one port
/// make every client of another — a permission prompt's hook among them — give up untried.
#[must_use]
pub fn down_marker(url: &str) -> PathBuf {
    home().join(format!(".cache/jkb/remote-unreachable-{}", port_of(url)))
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// The token file for the daemon at `url`: `JKB_REMOTE_TOKEN_FILE`, else where a `jkb serve` on that
/// URL's port writes it (`~/.jkb/daemon/<port>/token`) — the same function it uses, not a copy. Only a
/// hook or the forwarder falls back to the default; a command or `jkb mcp` reads it only when named
/// ([`client`]).
#[must_use]
pub fn token_file(url: &str) -> PathBuf {
    std::env::var_os(TOKEN_FILE_VAR)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| super::service::serve_token_path(port_of(url)))
}

/// Where every client [`client`] builds logs a call that timed out: `~/.jkb/logs/client-timeouts.log`,
/// beside the daemon's `serve-ops.log` — the one directory the dev container shares with the host, so
/// the container's clients and the host's daemon write their sides of a stall to the same place.
/// Never written through a link ([`jkb_daemon::log::LogFile`]): the container can write there.
#[must_use]
pub fn timeout_log() -> jkb_daemon::log::LogFile {
    jkb_daemon::log::LogFile::under_home(&home(), "client-timeouts.log")
}

/// The variable the attestation hook sets on a tool call's command: that call's ticket (D52.9).
pub const ATTEST_VAR: &str = "JKB_ATTEST";

/// The variable a role grant's holder sets: its token (`jkb role grant`).
pub const AGENT_TOKEN_VAR: &str = "JKB_AGENT_TOKEN";

/// The dev container's credential, where it is on this machine.
#[must_use]
pub fn container_credential() -> PathBuf {
    home().join(jkb_daemon::CONTAINER_CREDENTIAL)
}

/// The scoped token this process was given, if any: a harness ticket before a role token.
#[must_use]
pub fn scoped_token() -> Option<String> {
    [ATTEST_VAR, AGENT_TOKEN_VAR]
        .iter()
        .find_map(|v| std::env::var(v).ok())
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

/// Who a client is, which decides the credential it presents (D52.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// A `jkb` command — run by a person or by a model's tool call. Its ticket or role token if it was
    /// given one; else the container credential if it can read it (a person at a container terminal
    /// can; the model's sandboxed tools cannot); else the token file only if `JKB_REMOTE_TOKEN_FILE`
    /// names it, and otherwise none: the client is refused ([`no_credential`]).
    Command,
    /// A hook the Claude Code harness runs, outside the sandbox: the container credential if there is
    /// one, else the token file. Never an inherited ticket: a hook is the harness, not a tool call.
    Hook,
    /// `jkb exec forward`, the dev container's forwarder: outside the sandbox, like a hook, so the
    /// container credential if there is one, else the token file — never an inherited ticket. Long
    /// lived, so the ordinary deadlines and no down marker: an outage is waited out, not skipped.
    Forwarder,
    /// `jkb mcp`: one long-lived process serving every agent of a session, so it must not hold the
    /// container's ceiling on their behalf. Only a role token the operator configured, else the token
    /// file `JKB_REMOTE_TOKEN_FILE` names, and otherwise none: refused, like a command.
    Mcp,
}

/// The one place a client of `jkb serve` is built, and so the one place that chooses what it
/// authenticates as — the rule every call site would otherwise have to remember.
///
/// # Errors
/// An [`jkb_api::ApiError`] if the HTTP client cannot be built.
pub fn client(
    url: &str,
    purpose: Purpose,
) -> Result<jkb_daemon::client::RemoteBackend, jkb_api::ApiError> {
    let backend = jkb_daemon::client::RemoteBackend::new(url, token_file(url))?
        .with_timeout_log(timeout_log());
    // A token file named outright is a deliberate choice, and outranks the credential found by
    // default.
    let named_file = std::env::var_os(TOKEN_FILE_VAR).is_some_and(|v| !v.is_empty());
    let container = || {
        if named_file {
            return None;
        }
        std::fs::read_to_string(container_credential())
            .ok()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
    };
    let chosen = match purpose {
        Purpose::Command => scoped_token().or_else(container),
        Purpose::Hook | Purpose::Forwarder => container(),
        Purpose::Mcp => scoped_token(),
    };
    let backend = match chosen {
        Some(t) => backend.with_token(t),
        // A command or `jkb mcp` with no credential of its own never falls back to the daemon's
        // token file unless it was named: that file is the daemon's operator's, and a client that
        // reaches for it is one whose own credential went missing. In the dev container it does not
        // exist, and the fallback failed a tool call whose ticket the attestation hook could not
        // mint — a transient failure to reach jkb serve — with "no daemon token … is jkb serve
        // running on the host?" while the daemon was up.
        None if !named_file && matches!(purpose, Purpose::Command | Purpose::Mcp) => {
            return Err(no_credential(url, purpose));
        }
        None => backend,
    };
    // A hook holds up the tool call or the turn that fired it, so every hook client gets the hooks'
    // deadlines and the shared down marker here — not at each hook, where the attestation hook once
    // went without them and a busy daemon stalled every Bash call for its whole timeout.
    Ok(match purpose {
        Purpose::Hook => backend
            .with_deadlines(crate::notify::CONNECT, crate::notify::TOTAL)?
            .with_down_marker(down_marker(url)),
        Purpose::Command | Purpose::Mcp | Purpose::Forwarder => backend,
    })
}

/// Why a command or `jkb mcp` has no credential to present to the daemon at `url` — what it lacks,
/// and, for a command, the usual cause: a tool call whose ticket the attestation hook failed to mint,
/// which the hook logs.
fn no_credential(url: &str, purpose: Purpose) -> jkb_api::ApiError {
    let message = if purpose == Purpose::Mcp {
        format!(
            "jkb mcp has no credential for jkb serve at {url}: no role token ({AGENT_TOKEN_VAR}) and \
             no {TOKEN_FILE_VAR} — remote mode never falls back to the daemon's own token file"
        )
    } else {
        format!(
            "this jkb call has no credential for jkb serve at {url}: no harness ticket \
             ({ATTEST_VAR}), no role token ({AGENT_TOKEN_VAR}), no readable container credential \
             ({}) and no {TOKEN_FILE_VAR} — remote mode never falls back to the daemon's own token \
             file. In a Claude Code tool call the attestation hook mints the ticket, and it could not \
             for this call; why is in {} (usually jkb serve was briefly out of reach). Run the \
             command again",
            container_credential().display(),
            crate::rbac_cli::attest_log().display()
        )
    };
    jkb_api::ApiError::with_code(jkb_api::ErrorCode::Unauthorized, message)
}

/// The variable that names the token file outright ([`token_file`]).
pub const TOKEN_FILE_VAR: &str = "JKB_REMOTE_TOKEN_FILE";

/// The land runner's client (`jkb exec land-runner`): it authenticates with `credential`, the
/// container credential its caller read through the land runner's trust base, and nothing else —
/// no token file is named, so none is ever read in its place.
///
/// # Errors
/// An [`jkb_api::ApiError`] if `credential` is empty or the HTTP client cannot be built.
pub fn land_runner_client(
    url: &str,
    credential: String,
) -> Result<jkb_daemon::client::RemoteBackend, jkb_api::ApiError> {
    if credential.is_empty() {
        return Err(jkb_api::ApiError::with_code(
            jkb_api::ErrorCode::Unauthorized,
            "the container credential is empty",
        ));
    }
    Ok(jkb_daemon::client::RemoteBackend::new(url, PathBuf::new())?.with_token(credential))
}

/// The client a single-purpose credential is presented through: a check run's end
/// (`check.finish`, with the record credential its `check.begin` was answered) or `jkb ci wait`'s
/// reads (`ci.state`, with the watch credential `ci.watch` answered). It authenticates with `token`
/// and nothing else — never the tool call's ticket, a role token, the container credential or a
/// token file, so what it does is only ever what that credential was minted for.
///
/// # Errors
/// An [`jkb_api::ApiError`] if `token` is neither credential or the HTTP client cannot be built.
pub fn credential_client(
    url: &str,
    token: &str,
) -> Result<jkb_daemon::client::RemoteBackend, jkb_api::ApiError> {
    if !token.starts_with(jkb_api::rbac::CHECK_RECORD_PREFIX)
        && !token.starts_with(jkb_api::rbac::CI_WATCH_PREFIX)
    {
        return Err(jkb_api::ApiError::with_code(
            jkb_api::ErrorCode::Unauthorized,
            "a check run is finished with its record credential alone, and a CI watch is read \
             with its watch credential alone",
        ));
    }
    Ok(jkb_daemon::client::RemoteBackend::new(url, PathBuf::new())?
        .with_token(token.to_owned())
        .with_down_marker(down_marker(url)))
}

/// The port a client of `url` connects to (`http://host:port[/…]`) — and so the port its token and
/// down marker are keyed by. A URL naming none gets its **scheme's** default, 80 or 443, because that
/// is where the HTTP client connects: defaulting to serve's port sent the real daemon's token to
/// whatever listened on :80 (stage-5 review). Such a daemon has no token at `daemon/80/token`, so the
/// failure names the path.
pub(crate) fn port_of(url: &str) -> u16 {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let authority = rest.split('/').next().unwrap_or_default();
    // An IPv6 literal's colons are inside its brackets.
    let after_host = authority
        .rsplit_once(']')
        .map_or(authority, |(_, tail)| tail);
    after_host
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
        .unwrap_or(if scheme.eq_ignore_ascii_case("https") {
            443
        } else {
            80
        })
}

/// The command as typed, for the refusal message: its first `words` arguments that are not flags.
/// `--db`, the one global flag taking a value, is refused before this is asked.
fn subcommand_name(args: impl Iterator<Item = String>, words: usize) -> String {
    let name: Vec<String> = args.filter(|a| !a.starts_with('-')).take(words).collect();
    if name.is_empty() {
        "this command".to_owned()
    } else {
        name.join(" ")
    }
}

/// Run `cli` in remote mode against the daemon at `remote`.
///
/// # Errors
/// A refusal (for `--db` or `JKB_DB`, or a command that may not run remotely), or the command's own
/// error.
#[allow(clippy::too_many_lines)] // a flat command dispatcher; one arm per subcommand, as in main.rs
pub fn run(cli: Cli, remote: &str) -> Result<()> {
    // A refusal here is a `jkb mq` verb's failure too, so it keeps that verb's `--json` rule.
    let refuse = |message: String| {
        let err = super::mq_cli::refused(jkb_api::ErrorCode::BadRequest, message);
        if let (true, Command::Mq { cmd }) = (cli.json, &cli.command) {
            super::mq_cli::print_failure(cmd, &err);
        }
        Err(err)
    };
    if cli.db.is_some() {
        return refuse(format!(
            "--db is refused with JKB_REMOTE set: this process reaches the knowledge base through \
             jkb serve at {remote} and must not open a database itself"
        ));
    }
    // The same refusal for the environment's way of naming one. Nothing below reads it, but a
    // process configured with both is configured two ways at once — the dev container's interim
    // JKB_DB left in place beside JKB_REMOTE, say — and silently obeying one hides that the other
    // is still set for every tool that is not jkb.
    if std::env::var_os("JKB_DB").is_some_and(|v| !v.is_empty()) {
        return refuse(format!(
            "JKB_DB is set alongside JKB_REMOTE: this process reaches the knowledge base through \
             jkb serve at {remote} and must not name a database itself; unset one of them"
        ));
    }
    match support(&cli.command) {
        Support::Refused(why) => {
            // `task` is served in part, so a refusal names the verb: "jkb task: not available" read
            // as if `jkb task next` were refused too.
            let words = if matches!(cli.command, Command::Task { .. }) {
                2
            } else {
                1
            };
            bail!(
                "jkb {}: not available with JKB_REMOTE set — {why}",
                subcommand_name(std::env::args().skip(1), words)
            )
        }
        Support::NoDatabase => match cli.command {
            Command::Guide => {
                super::cmd_guide();
                Ok(())
            }
            Command::Commands { cmd } => match cmd {
                CommandsCmd::Install => super::commands::install(),
                CommandsCmd::Uninstall => super::commands::uninstall(),
                CommandsCmd::List => super::commands::list(),
            },
            Command::Attest { cmd } => {
                super::rbac_cli::attest(&cmd);
                Ok(())
            }
            Command::Exec {
                cmd: ExecCmd::Forward { once },
            } => super::exec_cli::forward::run_cli(once),
            Command::Exec {
                cmd:
                    ExecCmd::LandRunner {
                        once,
                        rehearse,
                        jail_check,
                    },
            } => super::exec_cli::land_runner::cli(once, rehearse, jail_check.as_deref()),
            Command::Exec {
                cmd: ExecCmd::LandGate,
            } => super::exec_cli::land_runner::gate_cli(),
            Command::Code { cmd } => super::code_cli::run(&cmd, cli.json),
            Command::Scrub { cmd } => {
                super::scrub::run(&cmd);
                Ok(())
            }
            command @ Command::Staging {
                cmd: StagingCmd::Ready { .. },
            } => super::staging_ready_cli(&command, cli.json),
            Command::Exec { cmd } => match super::exec_cli::no_database(&cmd, cli.json) {
                Some(done) => done,
                None => bail!("internal: a NoDatabase exec command with no remote dispatch"),
            },
            _ => bail!("internal: a NoDatabase command with no remote dispatch"),
        },
        Support::Ported => {
            let purpose = if matches!(cli.command, Command::Mcp) {
                Purpose::Mcp
            } else {
                Purpose::Command
            };
            let backend = match client(remote, purpose) {
                Ok(backend) => backend.with_down_marker(down_marker(remote)),
                Err(e) => {
                    let err = super::mq_cli::refused(e.code, e.message);
                    // The same `--json` rule `mq_cli::run` applies once it has a backend.
                    if let (true, Command::Mq { cmd }) = (cli.json, &cli.command) {
                        super::mq_cli::print_failure(cmd, &err);
                    }
                    return Err(err);
                }
            };
            match cli.command {
                Command::Mq { cmd } => super::mq_cli::run(&backend, cmd, cli.json),
                Command::Exec { cmd } => super::exec_cli::run(&backend, cmd, cli.json),
                Command::Role { cmd } => super::rbac_cli::role(&backend, cmd, cli.json),
                Command::Board { cmd } => super::message_board_cli::run(&backend, cmd, cli.json),
                Command::Workflow { cmd } => super::rbac_cli::workflow(&backend, cmd, cli.json),
                Command::Onboard(args) => super::onboard::run(&backend, None, args, cli.json),
                Command::Mcp => jkb_mcp::run_stdio(jkb_mcp::Tools {
                    backend: std::sync::Arc::new(backend),
                }),
                command if super::ops_cli::handles(&command) => {
                    super::ops_cli::Ops::new(&backend, cli.global, cli.json, true).run(command)
                }
                _ => bail!("internal: a Ported command with no remote dispatch"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::{daemon_url_from, port_of, subcommand_name, support, target_from, Support};
    use crate::Cli;

    #[test]
    fn the_token_is_found_by_the_port_the_url_names() {
        assert_eq!(port_of("http://host.docker.internal:7117"), 7117);
        assert_eq!(port_of("http://127.0.0.1:7200/"), 7200);
        assert_eq!(port_of("127.0.0.1:7300"), 7300);
        assert_eq!(port_of("http://[::1]:7400"), 7400);
        assert_eq!(
            port_of("http://localhost"),
            80,
            "no port: where the client connects, not serve's default"
        );
        assert_eq!(port_of("https://h/"), 443);
        assert_eq!(
            port_of("http://[::1]"),
            80,
            "a v6 literal's colons are not a port"
        );
        assert_ne!(
            super::down_marker("http://127.0.0.1:7117"),
            super::down_marker("http://127.0.0.1:7200"),
            "one daemon being down says nothing about another"
        );
    }

    #[test]
    fn a_remote_address_without_a_scheme_is_http() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(target_from(s("http://r:1")).as_deref(), Some("http://r:1"));
        assert_eq!(
            target_from(s("https://r:1")).as_deref(),
            Some("https://r:1")
        );
        assert_eq!(target_from(s(" c:2 ")).as_deref(), Some("http://c:2"));
        assert_eq!(target_from(s("  ")), None, "an empty setting is no setting");
        assert_eq!(target_from(None), None);
        assert_eq!(
            daemon_url_from(target_from(s("c:2"))),
            "http://c:2",
            "the hook posts where remote mode would"
        );
        assert_eq!(
            daemon_url_from(target_from(None)),
            format!("http://{}", jkb_daemon::DEFAULT_ADDR),
            "no remote mode: this host's own daemon"
        );
    }

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("jkb").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn only_database_free_and_ported_commands_run_remotely() {
        assert_eq!(
            support(&parse(&["mq", "topic", "ls"]).command),
            Support::Ported
        );
        assert_eq!(support(&parse(&["guide"]).command), Support::NoDatabase);
        for host_only in [
            vec!["sync"],
            vec!["mount", "ls"],
            vec!["service", "install"],
            vec!["serve"],
            vec!["doctor", "--fix"],
            vec!["doctor", "--backup", "/tmp/x.db"],
            vec!["undo"],
            vec!["task", "mirror"],
        ] {
            assert!(
                matches!(support(&parse(&host_only).command), Support::Refused(_)),
                "{host_only:?} must be refused remotely"
            );
        }
        for ported in [
            vec!["doctor"],
            vec!["task", "reclaim"],
            vec!["task", "review", "record", "--findings", "r"],
            vec!["task", "review", "file", "--findings", "r", "--from", "-"],
            vec!["task", "review", "file", "--findings", "r", "--clean"],
        ] {
            assert_eq!(
                support(&parse(&ported).command),
                Support::Ported,
                "{ported:?}"
            );
        }
    }

    #[test]
    fn a_refusal_names_as_many_words_as_it_is_asked_for() {
        let args = |v: &[&str]| {
            v.iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>()
                .into_iter()
        };
        assert_eq!(
            subcommand_name(args(&["--json", "task", "add", "x"]), 2),
            "task add"
        );
        assert_eq!(subcommand_name(args(&["sync", "--watch"]), 1), "sync");
        assert_eq!(subcommand_name(args(&["--json"]), 2), "this command");
    }

    #[test]
    fn the_ported_reads_are_the_ones_ops_cli_handles() {
        for args in [
            vec!["query", "kind:task"],
            vec!["search", "x"],
            vec!["find", "--kind", "task"],
            vec!["recent"],
            vec!["ls"],
            vec!["tree"],
            vec!["grep", "x"],
            vec!["cat", "u"],
            vec!["ingest", "notes.md"],
            vec!["task", "next"],
            vec!["task", "show", "u"],
            vec!["task", "subtasks", "u"],
            vec!["task", "add", "x"],
            vec!["task", "set", "u", "--priority", "1"],
            vec!["task", "why", "u"],
            vec!["task", "claim", "u"],
            vec!["task", "bind", "u", "--managed"],
            vec!["task", "start", "u"],
            vec!["task", "gate"],
            vec!["task", "gate", "make test"],
            vec!["task", "gate", "--clear"],
            vec!["task", "work", "u"],
            vec!["task", "abandon", "u"],
            vec!["task", "sessions"],
            vec!["task", "reclaim"],
            vec!["task", "review", "record", "--findings", "r"],
            vec!["task", "review", "file", "--findings", "r", "--from", "-"],
            vec!["task", "review", "file", "--findings", "r", "--clean"],
            vec!["doctor"],
            vec!["doctor", "--fix"],
            vec!["staging", "ls"],
            vec!["related", "u"],
            vec!["blob", "ls"],
            vec!["blob", "cat", "abcd"],
            vec!["history", "x.md"],
            vec!["item", "rm", "u"],
            vec!["inv", "ls"],
            vec!["task", "pr", "u"],
            vec!["task", "close-merged"],
            vec!["task", "reconcile"],
            vec!["task", "reconcile", "--confirm", "u"],
            vec!["ns", "ls"],
            vec!["ns", "mv", "a", "b"],
            vec!["mcp"],
            vec!["inv", "do", "memory/x", "hypothesize", "t"],
            vec!["task", "mirror"],
            vec!["stat", "u"],
            vec!["ns", "ls"],
            vec!["item", "show", "u"],
            vec!["mq", "topic", "ls"],
            vec!["guide"],
            vec!["trace", "status"],
            vec!["trace", "task", "u"],
            vec!["trace", "session", "s"],
            vec!["trace", "report", "--since", "1d"],
        ] {
            let command = parse(&args).command;
            // The queue and the MCP server are dispatched by their own modules, not `ops_cli`.
            let is_mq = matches!(command, crate::Command::Mq { .. } | crate::Command::Mcp);
            assert_eq!(
                support(&command) == Support::Ported,
                is_mq || crate::ops_cli::handles(&command),
                "{args:?}: remote mode serves exactly the commands something dispatches"
            );
        }
    }
}
