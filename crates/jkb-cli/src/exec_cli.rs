//! `jkb exec`: a session asks the operator to run one command for it, somewhere its own sandbox
//! cannot reach, and waits for the answer (the Executions design).
//!
//! The request is a record ([`jkb_core::exec`]), made through the `exec.*` ops: the argv as a list
//! (run without a shell), the directory's real path, the target, a reason, and the tree pin of the
//! directory's repository, computed here with jkb's hooks-off git ([`crate::gitrepo::tree_pin`]).
//! Nothing here runs the command — the operator's runner does, after reading exactly what would run.
//!
//! `jkb exec request` waits by default: it follows the request's topic (`exec.follow`), writes the
//! output to stdout as it arrives, and exits with the run's status. The topic is a hint; the answer is always
//! confirmed with `exec.status` before it is acted on.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context as _, Result};
use clap::{Subcommand, ValueEnum};
use jkb_api::exec::{ExecAsk, ExecDescription, ExecView, Pin};
use jkb_api::{ApiError, Backend, ErrorCode, Request, Response};

/// Exit status for a declined request.
pub const EXIT_DECLINED: i32 = 77;
/// Exit status for a refused request.
pub const EXIT_REFUSED: i32 = 78;
/// Exit status for an expired request.
pub const EXIT_EXPIRED: i32 = 79;
/// Exit status for a run that timed out or was interrupted (as `timeout(1)`).
pub const EXIT_TIMED_OUT: i32 = 124;

/// Where a request runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TargetArg {
    /// On the host.
    Host,
    /// In the dev container, outside the agent's sandbox.
    Container,
}

impl TargetArg {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Container => "container",
        }
    }
}

/// `jkb exec …`.
#[derive(Debug, Subcommand)]
pub enum ExecCmd {
    /// Ask the operator to run one command, and wait for its output and exit status.
    ///
    /// The command is argv, run without a shell: a pipeline names `sh -c '<script>'` explicitly, so
    /// the operator sees a shell is involved. Exits with the command's status (128+n for a signal,
    /// 124 for a timeout); 77 if the operator declined (the note is printed), 78 if it was refused,
    /// 79 if it expired.
    Request {
        /// Where it runs: `host`, or `container` (outside the agent's sandbox).
        #[arg(long, value_enum)]
        target: TargetArg,
        /// The directory it runs in.
        #[arg(long)]
        dir: PathBuf,
        /// How long it may run: `90s`, `15m`, `2h` (default 15m, at most 2h).
        #[arg(long, value_parser = parse_timeout)]
        timeout: Option<i64>,
        /// One sentence for the operator: why the session needs this.
        #[arg(long, default_value = "")]
        reason: String,
        /// Print the request id and return at once. The session is told the result when it ends (a
        /// message, or context on its next tool call); `jkb exec status --wait <id>` re-attaches in the
        /// foreground.
        #[arg(long)]
        no_wait: bool,
        /// The program and its arguments, after `--`.
        #[arg(last = true, required = true, num_args = 1..)]
        argv: Vec<String>,
    },
    /// Ask the operator to run several commands in order, as one chain: one card lists every step in
    /// full, one Run approves them all, and a step's failure stops the rest.
    ///
    /// Reads one JSON object on stdin — no shell anywhere, each argv a list:
    /// `{"steps": [{"target": "host"|"container", "dir": "<path>", "argv": ["prog", "arg", …],
    /// "timeout": "15m", "pin": "filed"|"base"}, …]}`. Two to eight steps; their timeouts and the
    /// gaps between them total two hours at most. `pin` is `filed` by default: the step's tree is
    /// pinned now, as `jkb exec request` pins it. `base` is for a step after one that changes the tree
    /// (a pull): it runs only on a clean checkout of the verified base commit the operator sees at
    /// Run. The first step is always `filed`. A `jkb design approve` is never a step: ask for it on
    /// its own. Unknown fields are refused.
    ///
    /// Waits by default, printing each step's output under a line naming it, and exits with the code
    /// of the step that stopped the chain (as `jkb exec request` exits), or 0 when every step exited 0.
    Chain {
        /// Read the chain from stdin (required: the only way a chain is given).
        #[arg(long, required = true)]
        stdin: bool,
        /// One sentence for the operator: why the session needs these.
        #[arg(long, default_value = "")]
        reason: String,
        /// Print the chain id and return at once; the session is told the result when it ends.
        #[arg(long)]
        no_wait: bool,
    },
    /// A request's state, and its output once it ran.
    Status {
        /// `exec-<n>`.
        id: String,
        /// Re-attach: follow the request to its end, as `jkb exec request` does — its output to
        /// stdout, and the result message last — and exit with its status. It does not mark the
        /// result delivered. Held to the ordinary per-call ticket and its 10-minute backstop: for a
        /// longer wait, the message the session is sent when the request ends is the mechanism.
        #[arg(long)]
        wait: bool,
    },
    /// Decline a pending request, with a note saying what to ask for instead (the operator's).
    Decline {
        /// `exec-<n>`.
        id: String,
        /// What the session should ask for instead.
        #[arg(long)]
        note: String,
    },
    /// Withdraw a pending request this session made and no longer needs: it expires, and the
    /// operator is never asked about it. Prints the request as `status` does. Exits 0, or 79 if it
    /// had already expired; a request already run, declined or refused is an error. Only the session
    /// that asked may withdraw it (a coordinator, its subagents' too); the operator declines instead.
    Withdraw {
        /// `exec-<n>`.
        id: String,
    },
    /// Run requests: every session's for the operator, a session's own for it.
    List {
        /// Only requests in this state (`pending`, `running`, `finished`, …).
        #[arg(long)]
        state: Option<String>,
        /// Only this Claude Code session's requests.
        #[arg(long)]
        session: Option<String>,
    },
    /// What a request's command names, looked up now: each span (its design, its words in the
    /// version the command names and now, and whether it is approved), design and task (its title,
    /// status and phase) its arguments name, exactly as written. What Code Factory summarizes a
    /// request's command from.
    Describe {
        /// `exec-<n>`.
        id: String,
    },
    /// Push each run request's result into the inbox socket of the session that filed it: the dev
    /// container's forwarder, which its entrypoint starts and supervises as the pinned
    /// `$JKB_HOOK_BIN exec forward`, outside the agent's sandbox and with the container credential.
    /// Runs until a re-pin replaces its binary. Not for a tool call: the sandbox can read neither the
    /// credential nor another session's socket.
    Forward {
        /// One sweep — post what is due now — and exit.
        #[arg(long)]
        once: bool,
    },
    /// Run the landings jkb admitted (`jkb staging land`): the dev container's land runner, which its
    /// entrypoint starts and supervises as the pinned `$JKB_HOOK_BIN exec land-runner`, outside the
    /// agent's sandbox and with the container credential. It exports each reviewed head from the
    /// repository, has the land gate (`exec land-gate`, a second uid) run jkb's own merge queue over a
    /// clone no agent can write, and moves the verified result in. Runs until a re-pin replaces its
    /// binary. Not for a tool call.
    LandRunner {
        /// One sweep — run what is pending now — and exit.
        #[arg(long)]
        once: bool,
        /// Instead, measure the trust base and print one word: a PATH, whether a process in the
        /// gate's jail can read it (`unreadable`, `readable`, `home-readable`, `no-jail`); `userns`,
        /// whether a nested user namespace starts in that jail (`ok`, `no-userns`, `no-jail`); `ui`,
        /// whether the image's Electron opens a sandboxed window on a display there (`ok`,
        /// `no-display: <why>`, `no-electron`, `no-sandbox`, `no-jail`);
        /// `trust`, every path the runner relies on (`ok`, or what is untrusted); `trust:<path>`, that
        /// one path (`trusted` or why not). What `verify.sh` asks in the running image.
        #[arg(long, conflicts_with_all = ["once", "rehearse"])]
        jail_check: Option<String>,
        /// Instead, rehearse one whole landing and exit, naming the stage that failed (status 1):
        /// a throwaway repository under ~/repos, a knowledge base of its own in memory, and one
        /// reviewed commit, landed through this runner's own jail, gate, firewall raise and move-in.
        /// Touches no real staging branch and no real knowledge base. Every runner rehearses once
        /// when it starts (container start, every re-pin); this is the same rehearsal on demand,
        /// and like the runner it needs the runner's lock, so it runs only while no runner does
        /// (while one does, it fails naming the lock: nothing was rehearsed).
        #[arg(long, conflicts_with = "once")]
        rehearse: bool,
    },
    /// The land gate, uid `jkb-land`, which the land runner starts through its one sudoers rule:
    /// reads a landing's header and pack on stdin, gates it in the land area with jkb's own merge
    /// queue inside a jail, and leaves the result for the runner. Not for anyone else to run.
    LandGate,
    /// The tree pin of the repository containing a directory — what a request would record — and the
    /// `.gitignore` files it applied. Opens no database.
    Pin {
        /// The directory.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Instead, the pin of a clean checkout of this commit (a full object id): what a chain's
        /// `base` step is pinned to at Run. Its objects are copied from the directory's repository,
        /// or from `--objects-from`, and re-verified.
        #[arg(long, conflicts_with = "against")]
        commit: Option<String>,
        /// Another repository to copy the commit's objects from (the clean clone the base came from).
        #[arg(long, requires = "commit")]
        objects_from: Vec<PathBuf>,
        /// A clean checkout of main (the host's own clone) whose `.gitignore` set the pinned tree's
        /// must equal: any difference is printed and exits 1, because the ignore rules decide what
        /// the pin leaves out and must be main's.
        #[arg(long)]
        against: Option<PathBuf>,
    },
    /// The base a request's diff is read against: the default branch of the directory's `origin`,
    /// verified on the host with `git ls-remote` — or, when that fails, read from `--clone`, a clone
    /// of the same remote the container cannot write. Opens no database. With `--json`, one object:
    /// `{dir, base: {sha, ref, source, url, fetched_at_ms, remote_error}}`, `{dir, unverified:
    /// {message}}`, or `{dir, repo: null}`. `fetched_at_ms`: for a base from the clone, when it last
    /// fetched (or null). `remote_error`: for a base from the clone read because the remote was
    /// asked and did not answer, why (null otherwise).
    Base {
        /// The directory.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// A clean clone of the same remote, consulted when the remote cannot be asked. Its remote
        /// is trusted.
        #[arg(long)]
        clone: Option<PathBuf>,
        /// A remote URL the operator trusts (Code Factory passes `~/.jkb/trusted-remotes`). The
        /// directory's `origin` must be one of these or the clone's, or the base is unverified and
        /// nothing is asked of the network.
        #[arg(long)]
        trust: Vec<String>,
        /// Ask nothing of the network: the clean clone's `origin/main`, or unverified. For work
        /// nobody is watching (Code Factory's preview prefetch), which must never prompt.
        #[arg(long)]
        offline: bool,
    },
    /// The tree a request's pin covers, diffed against a verified base commit (`jkb exec base`):
    /// tracked changes and untracked files alike, read as the pin reads them. Opens no database.
    /// With `--json`, one object: `{dir, top, base, pin, files, files_truncated, patch, truncated}`,
    /// `{dir, repo: null}`, or `{dir, refused: {reason, message}}` (`tree_changed`, `unpinnable`).
    Diff {
        /// The directory.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// The base commit: a full object id.
        #[arg(long)]
        base: String,
        /// Another repository to copy the base's objects from when the directory's has none (the
        /// clean clone the base came from).
        #[arg(long)]
        objects_from: Vec<PathBuf>,
        /// The most bytes of patch printed; past it the patch is cut and `truncated` is set.
        #[arg(long, default_value_t = DIFF_MAX_BYTES)]
        max: usize,
        /// A program path to ask about: `program_pinned` says whether the pin covers it.
        #[arg(long)]
        program: Option<PathBuf>,
    },
}

/// `jkb exec diff`'s default cap: 2 MiB of patch.
pub const DIFF_MAX_BYTES: usize = 2 * 1024 * 1024;

/// `90s`, `15m`, `2h`, or bare seconds, as milliseconds.
pub(crate) fn parse_timeout(s: &str) -> Result<i64, String> {
    let (digits, unit) = match s.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => s.split_at(i),
        None => (s, "s"),
    };
    let n: i64 = digits
        .parse()
        .map_err(|_| format!("{s:?} is not a duration like 90s, 15m or 2h"))?;
    let scale = match unit {
        "s" => 1000,
        "m" => 60 * 1000,
        "h" => 60 * 60 * 1000,
        _ => return Err(format!("{s:?}: the unit is s, m or h")),
    };
    n.checked_mul(scale)
        .ok_or_else(|| format!("{s:?} is too long"))
}

/// Whether this process runs in the dev container — so the paths it names are the container's.
pub(crate) fn dir_side() -> TargetArg {
    if crate::session::in_container() {
        TargetArg::Container
    } else {
        TargetArg::Host
    }
}

/// Refuse, before pinning, a host run of a container directory the host cannot see: only `~/repos`
/// is shared. The rule is the op's ([`jkb_core::exec::check_reachable`]), asked here too so the
/// refusal comes before the pin's walk: one copy of it, which every other client of `exec.request`
/// meets as well.
fn check_visible(dir: &str, side: TargetArg, target: TargetArg) -> Result<()> {
    let exec = |t: TargetArg| match t {
        TargetArg::Container => jkb_core::exec::ExecTarget::Container,
        TargetArg::Host => jkb_core::exec::ExecTarget::Host,
    };
    jkb_core::exec::check_reachable(dir, exec(side), exec(target))
        .map_err(|e| anyhow::anyhow!("{e}"))
}

fn call(backend: &dyn Backend, request: Request) -> Result<Response> {
    backend.call(request).map_err(|e| anyhow::anyhow!("{e}"))
}

fn expect_view(r: Response) -> Result<ExecView> {
    match r {
        Response::ExecRequest { request } => Ok(request),
        other => bail!("unexpected response: {other:?}"),
    }
}

/// Run `cmd`.
///
/// # Errors
/// A refused op, an unreadable directory, or a pin that cannot be computed.
#[allow(clippy::too_many_lines)] // one arm per verb, like `mq_cli::run`
pub fn run(backend: &dyn Backend, cmd: ExecCmd, json: bool) -> Result<()> {
    match cmd {
        ExecCmd::Pin {
            dir,
            against,
            commit: None,
            ..
        } => pin(&dir, against.as_deref(), json),
        ExecCmd::Pin {
            dir,
            commit: Some(commit),
            objects_from,
            ..
        } => pin_commit(&dir, &commit, &objects_from, json),
        ExecCmd::Chain {
            stdin: _,
            reason,
            no_wait,
        } => {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin().lock(), &mut text)
                .context("reading the chain from stdin")?;
            let code = chain(backend, &text, reason, no_wait, json)?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        ExecCmd::Base {
            dir,
            clone,
            trust,
            offline,
        } => base(&dir, clone.as_deref(), &trust, offline, json),
        ExecCmd::Diff {
            dir,
            base,
            objects_from,
            max,
            program,
        } => diff(&dir, &base, &objects_from, max, program.as_deref(), json),
        ExecCmd::Request {
            target,
            dir,
            timeout,
            reason,
            no_wait,
            argv,
        } => {
            let dir = std::fs::canonicalize(&dir)
                .with_context(|| format!("resolving {}", dir.display()))?;
            let side = dir_side();
            let dir_text = dir
                .to_str()
                .with_context(|| format!("{} is not valid UTF-8", dir.display()))?
                .to_owned();
            check_visible(&dir_text, side, target)?;
            let pin = crate::gitrepo::tree_pin(&dir)?;
            let ask = ExecAsk {
                target: target.as_str().to_owned(),
                dir: dir_text,
                dir_side: side.as_str().to_owned(),
                argv,
                reason,
                pin: pin.map(Pin::from),
                timeout_ms: timeout,
            };
            let (view, folded) = match call(backend, Request::ExecRequest(ask))? {
                Response::ExecRequested { request, folded } => (request, folded),
                other => bail!("unexpected response: {other:?}"),
            };
            if no_wait {
                if json {
                    println!(
                        "{}",
                        serde_json::json!({ "request": view, "folded": folded })
                    );
                } else {
                    println!("{}{}", view.id, if folded { " (folded)" } else { "" });
                }
                eprintln!("jkb exec: you will be told when {} ends", view.id);
                return Ok(());
            }
            eprintln!(
                "jkb exec: asked the operator to run this ({}{}); waiting for the answer",
                view.id,
                if folded {
                    ", folded into an identical pending request"
                } else {
                    ""
                }
            );
            let stdout = std::io::stdout();
            let stderr = std::io::stderr();
            let code = wait(
                backend,
                &view,
                &mut stdout.lock(),
                &mut stderr.lock(),
                Duration::from_millis(500),
            )
            .with_context(|| {
                format!(
                    "stopped waiting for {id}; it is still recorded — read its outcome with `jkb \
                     exec status {id}`",
                    id = view.id
                )
            })?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        ExecCmd::Status { id, wait } if jkb_core::exec::chain::is_chain_id(&id) => {
            let stdout = std::io::stdout();
            let stderr = std::io::stderr();
            let view = expect_chain(call(backend, Request::ExecChainStatus { id })?)?;
            if !wait {
                if json {
                    println!("{}", serde_json::to_string_pretty(&view)?);
                } else {
                    print_chain(&view, &mut stdout.lock())?;
                }
                return Ok(());
            }
            let code = chain_wait(
                backend,
                &view,
                &mut stdout.lock(),
                &mut stderr.lock(),
                Duration::from_millis(500),
            )?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        ExecCmd::Status { id, wait: true } => {
            let stdout = std::io::stdout();
            let stderr = std::io::stderr();
            let code = status_wait(backend, &id, json, &mut stdout.lock(), &mut stderr.lock())?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        ExecCmd::Status { id, wait: false } => {
            let view = expect_view(call(backend, Request::ExecStatus { id })?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                print_view(&view, &mut std::io::stdout().lock())?;
            }
            Ok(())
        }
        // Dispatched before any database or daemon client is made (`forward::run_cli`): it builds
        // its own, with the container credential.
        ExecCmd::Forward { .. } => {
            bail!("internal: jkb exec forward reached the ordinary dispatch")
        }
        ExecCmd::LandRunner { .. } | ExecCmd::LandGate => {
            bail!("internal: jkb exec land-runner or land-gate reached the ordinary dispatch")
        }
        ExecCmd::Decline { id, note } if jkb_core::exec::chain::is_chain_id(&id) => {
            let view = expect_chain(call(backend, Request::ExecChainDecline { id, note })?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                println!("{} declined", view.id);
            }
            Ok(())
        }
        ExecCmd::Withdraw { id } if jkb_core::exec::chain::is_chain_id(&id) => {
            let view = expect_chain(call(backend, Request::ExecChainWithdraw { id })?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                print_chain(&view, &mut std::io::stdout().lock())?;
            }
            Ok(())
        }
        ExecCmd::Decline { id, note } => {
            let view = expect_view(call(backend, Request::ExecDecline { id, note })?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                println!("{} declined", view.id);
            }
            Ok(())
        }
        ExecCmd::Withdraw { id } => {
            let code = withdraw(backend, &id, json, &mut std::io::stdout().lock())?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        ExecCmd::Describe { id } => {
            let d = match call(backend, Request::ExecDescribe { id })? {
                Response::ExecDescribed { description } => description,
                other => bail!("unexpected response: {other:?}"),
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&d)?);
            } else {
                print_description(&d, &mut std::io::stdout().lock())?;
            }
            Ok(())
        }
        ExecCmd::List { state, session } => {
            let mut after = None;
            let mut all = Vec::new();
            loop {
                match call(
                    backend,
                    Request::ExecList {
                        state: state.clone(),
                        session: session.clone(),
                        after,
                        newest_first: false,
                    },
                )? {
                    Response::ExecRequests { requests, next } => {
                        all.extend(requests);
                        match next {
                            Some(n) => after = Some(n),
                            None => break,
                        }
                    }
                    other => bail!("unexpected response: {other:?}"),
                }
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&all)?);
            } else if all.is_empty() {
                println!("no run requests");
            } else {
                for v in &all {
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        v.id,
                        v.state,
                        v.kind,
                        v.target,
                        v.session,
                        v.argv
                            .iter()
                            .map(|a| format!("{a:?}"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    );
                }
            }
            Ok(())
        }
    }
}

/// `jkb exec describe`'s human form: the argv, then each reference it names.
fn print_description(d: &ExecDescription, out: &mut dyn Write) -> Result<()> {
    writeln!(
        out,
        "{}  {}",
        d.id,
        d.argv
            .iter()
            .map(|a| format!("{a:?}"))
            .collect::<Vec<_>>()
            .join(" ")
    )?;
    for s in &d.spans {
        writeln!(
            out,
            "  span {} {} in {} ({}){}",
            s.uid,
            s.state,
            s.design,
            s.design_title,
            if s.anchored { "" } else { " [unanchored]" }
        )?;
        writeln!(out, "    now: {:?}", s.text)?;
        for v in &s.at {
            let words = v.text.as_deref().map_or_else(
                || "(not anchored in it)".to_owned(),
                |t| {
                    if t == s.text {
                        "unchanged since".to_owned()
                    } else {
                        format!("{t:?} (changed since)")
                    }
                },
            );
            writeln!(out, "    at {}: {words}", v.version)?;
        }
        if let Some(by) = &s.approved_by {
            writeln!(
                out,
                "    approved by {by}{}",
                s.approved_at
                    .as_deref()
                    .map_or_else(String::new, |at| format!(" at {at}"))
            )?;
        }
    }
    for g in &d.designs {
        writeln!(out, "  design {}  {}", g.uid, g.title)?;
    }
    for t in &d.tasks {
        writeln!(
            out,
            "  task {}  [{} / {}]  {}",
            t.uid,
            t.status.as_deref().unwrap_or("-"),
            t.phase.as_deref().unwrap_or("-"),
            t.title
        )?;
    }
    Ok(())
}

/// `jkb exec withdraw <id>`: withdraw request `id` and print it (as `jkb exec status` does, or its
/// JSON view) on `out`. Returns 0 when this call withdrew it, and [`EXIT_EXPIRED`] when it had
/// already expired — the same end, reached before — printing it as it is now.
///
/// # Errors
/// A refused op: not the session's request, the operator (who declines instead), or a request that
/// ran or was answered.
pub fn withdraw(backend: &dyn Backend, id: &str, json: bool, out: &mut dyn Write) -> Result<i32> {
    let (view, code) = match backend.call(Request::ExecWithdraw { id: id.to_owned() }) {
        Ok(r) => (expect_view(r)?, 0),
        Err(e) if e.code == ErrorCode::Stale => {
            let now = expect_view(call(backend, Request::ExecStatus { id: id.to_owned() })?)?;
            if now.state != "expired" {
                bail!("{e}");
            }
            (now, EXIT_EXPIRED)
        }
        Err(e) => bail!("{e}"),
    };
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&view)?)?;
    } else {
        print_view(&view, out)?;
    }
    Ok(code)
}

/// `jkb exec status <id> --wait`: re-attach to request `id` — pending, running or ended — and follow
/// it to its end through [`wait`], which starts at the beginning of its topic and so prints whatever
/// output was streamed, or the tail of a request already ended. Ends with the result message the push
/// and the hook deliver ([`jkb_core::exec::delivery_text`], read back from `exec.status`), on `err`; with
/// `json`, prints only the final view, on `out`. Returns the exit status [`exit_code`] gives.
///
/// # Errors
/// A refused read, or the waiter's deadline.
pub fn status_wait(
    backend: &dyn Backend,
    id: &str,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let view = expect_view(call(backend, Request::ExecStatus { id: id.to_owned() })?)?;
    let mut sink = std::io::sink();
    let followed: &mut dyn Write = if json { &mut sink } else { &mut *out };
    let code =
        wait(backend, &view, followed, err, Duration::from_millis(500)).with_context(|| {
            format!(
                "stopped waiting for {id}; it is still recorded — read its outcome with `jkb exec \
             status {id}`",
                id = view.id
            )
        })?;
    let last = expect_view(call(
        backend,
        Request::ExecStatus {
            id: view.id.clone(),
        },
    )?)?;
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&last)?)?;
    } else if let Some(text) = &last.delivery_text {
        writeln!(err, "\n{text}")?;
    }
    Ok(code)
}

/// Why `jkb exec pin` could not pin a directory, when the cause is identified, for a runner that
/// must answer the request ([`pin_refusal`]). The first two are `exec.refuse` reasons of the same
/// names; an unpinnable tree is a pin the host cannot reproduce, which refuses the request too
/// (`tree_changed`). A fault that is none of these — a permission error, git not running, a full
/// temporary directory — is **not** classified: the runner reports it and refuses nothing, because a
/// refusal consumes the request under a reason that would be false.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinRefusal {
    /// The directory does not exist (`ENOENT`), or a component of it is not a directory (`ENOTDIR`).
    DirGone,
    /// The hooks-off git audit's own finding: a key or a layout it refuses, or a config git cannot
    /// read at all ([`crate::gitrepo::ConfigUnreadable`]).
    AuditRefused,
    /// [`crate::gitrepo::NotPinnable`]: a tree the pin refuses to cover, or a repository with no
    /// commit.
    Unpinnable,
    /// [`crate::gitrepo::SandboxMasked`]: the caller's sandbox masks an entry of the tree with a
    /// `/dev/null` placeholder, so it can never be pinned from there. Told apart from
    /// [`Self::Unpinnable`] so the refusal comes with its remedy, at filing rather than at the pin.
    SandboxMasked,
}

impl PinRefusal {
    /// The wire name, in `jkb exec pin --json`'s `refused.reason`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirGone => "dir_gone",
            Self::AuditRefused => "audit_refused",
            Self::Unpinnable => "unpinnable",
            Self::SandboxMasked => "sandbox_masked",
        }
    }
}

/// Whether an error of type `T` is anywhere in `e`'s chain.
pub(crate) fn in_chain<T: std::error::Error + 'static>(e: &anyhow::Error) -> bool {
    e.chain().any(<dyn std::error::Error>::is::<T>)
}

/// Whether the audit's error `e` is its own finding rather than a fault on the way. The rule
/// `git_audit`'s `kind_of` reads the same chain by: an `io::Error` in it is git not running or a
/// path not readable, which judged nothing — except [`crate::gitrepo::ConfigUnreadable`], a config
/// git could not parse, which is no more trustworthy than a planted one. The findings themselves are
/// built with no `io::Error` beneath them.
fn is_audit_finding(e: &anyhow::Error) -> bool {
    in_chain::<crate::gitrepo::ConfigUnreadable>(e) || !in_chain::<std::io::Error>(e)
}

/// `dir` resolved, audited, and pinned — or why not: the [`PinRefusal`] when its cause is
/// identified, `None` for a fault. The audit is asked on its own first, though every git call
/// [`crate::gitrepo::pin_tree`] makes asks it again, so that its refusal is told apart from a tree
/// that cannot be pinned.
fn pin_refusal(
    dir: &Path,
) -> Result<(PathBuf, Option<crate::gitrepo::PinnedTree>), (Option<PinRefusal>, anyhow::Error)> {
    let dir = std::fs::canonicalize(dir).map_err(|e| {
        let gone = matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        );
        (
            gone.then_some(PinRefusal::DirGone),
            anyhow::Error::new(e).context(format!("resolving {}", dir.display())),
        )
    })?;
    crate::gitrepo::audit_repo_config(&dir)
        .map_err(|e| (is_audit_finding(&e).then_some(PinRefusal::AuditRefused), e))?;
    let tree = crate::gitrepo::pin_tree(&dir).map_err(|e| (pin_tree_refusal(&e), e))?;
    Ok((dir, tree))
}

/// The [`PinRefusal`] a [`crate::gitrepo::pin_tree`] error is, if any: the masked entry first, since
/// a [`crate::gitrepo::SandboxMasked`] carries a [`crate::gitrepo::NotPinnable`] beneath it.
fn pin_tree_refusal(e: &anyhow::Error) -> Option<PinRefusal> {
    if in_chain::<crate::gitrepo::SandboxMasked>(e) {
        Some(PinRefusal::SandboxMasked)
    } else if in_chain::<crate::gitrepo::NotPinnable>(e) {
        Some(PinRefusal::Unpinnable)
    } else {
        None
    }
}

/// The one object `jkb exec pin --json` prints when it could not pin `dir`: `{"dir", "refused":
/// {"reason", "message"}}` for an identified cause, `{"dir", "error": {"message"}}` for a fault. The
/// runner refuses a request only on `refused` (Code Factory's `parsePinOutput`).
fn pin_failure_json(
    dir: &Path,
    reason: Option<PinRefusal>,
    e: &anyhow::Error,
) -> serde_json::Value {
    let message = format!("{e:#}");
    match reason {
        Some(r) => serde_json::json!({
            "dir": dir,
            "refused": { "reason": r.as_str(), "message": message },
        }),
        None => serde_json::json!({ "dir": dir, "error": { "message": message } }),
    }
}

/// `jkb exec pin`: run before any database or daemon is reached.
///
/// With `--json`, a directory that cannot be pinned still prints one object on stdout
/// ([`pin_failure_json`]) before the command fails, so a runner reads why from the output rather
/// than from the wording of an error ([`PinRefusal`]).
///
/// # Errors
/// An unreadable directory, or a pin that cannot be computed.
pub fn pin(dir: &Path, against: Option<&Path>, json: bool) -> Result<()> {
    let (dir, tree) = match pin_refusal(dir) {
        Ok(v) => v,
        Err((reason, e)) => {
            if json {
                println!("{}", pin_failure_json(dir, reason, &e));
            }
            return Err(e);
        }
    };
    // The `.gitignore` files that decided what the pin leaves out — the set the host holds to main's.
    let ignores: Vec<String> = tree
        .as_ref()
        .map(|t| {
            t.gitignores
                .keys()
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .collect()
        })
        .unwrap_or_default();
    let drift: Option<Vec<String>> = match (against, tree.as_ref()) {
        (Some(main), Some(t)) => {
            let main = std::fs::canonicalize(main)
                .with_context(|| format!("resolving {}", main.display()))?;
            let main_tree = crate::gitrepo::pin_tree(&main)?
                .with_context(|| format!("{} is in no repository", main.display()))?;
            Some(
                crate::gitrepo::ignore_rules_drift(&t.gitignores, &main_tree.gitignores)
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            )
        }
        _ => None,
    };
    let pin = tree.map(|t| Pin::from(t.pin));
    if json {
        println!(
            "{}",
            serde_json::json!({ "dir": dir, "pin": pin, "gitignores": ignores, "ignore_drift": drift })
        );
    } else {
        match pin {
            Some(p) => {
                println!("head {} (a label only)\nchanges {}", p.head, p.changes);
                for g in &ignores {
                    println!("ignore rules {g}");
                }
            }
            None => println!("{} is in no repository: no pin", dir.display()),
        }
        for d in drift.iter().flatten() {
            println!("this tree {d} relative to main");
        }
    }
    if drift.is_some_and(|d| !d.is_empty()) {
        bail!("this request changes the ignore rules; land that change first");
    }
    Ok(())
}

/// `jkb exec pin --commit <sha>`: the pin of a clean checkout of `commit`, its objects copied from
/// `dir`'s repository or `objects_from` ([`crate::gitrepo::pin_commit`]). Run before any database or
/// daemon is reached. With `--json`, `{"dir", "commit", "pin"}`.
///
/// # Errors
/// An unreadable directory, a commit that is not a full id or is in none of the repositories, or a
/// pin that cannot be computed.
pub fn pin_commit(dir: &Path, commit: &str, objects_from: &[PathBuf], json: bool) -> Result<()> {
    let dir = std::fs::canonicalize(dir).with_context(|| format!("resolving {}", dir.display()))?;
    let mut sources = Vec::new();
    if let Some(top) = crate::gitrepo::root(&dir)? {
        sources.push(top);
    }
    for p in objects_from {
        sources
            .push(std::fs::canonicalize(p).with_context(|| format!("resolving {}", p.display()))?);
    }
    let pin = Pin::from(crate::gitrepo::pin_commit(commit, &sources)?);
    if json {
        println!(
            "{}",
            serde_json::json!({ "dir": dir, "commit": commit, "pin": pin })
        );
    } else {
        println!(
            "head {} (a clean checkout of it)\nchanges {}",
            pin.head, pin.changes
        );
    }
    Ok(())
}

/// The `jkb exec` verbs that open no database — `pin`, `base`, `diff` — run here, before any database
/// or daemon is reached, in any mode; `None` for any other verb.
#[must_use]
pub fn no_database(cmd: &ExecCmd, json: bool) -> Option<Result<()>> {
    Some(match cmd {
        ExecCmd::Pin {
            dir,
            against,
            commit: None,
            ..
        } => pin(dir, against.as_deref(), json),
        ExecCmd::Pin {
            dir,
            commit: Some(commit),
            objects_from,
            ..
        } => pin_commit(dir, commit, objects_from, json),
        ExecCmd::Base {
            dir,
            clone,
            trust,
            offline,
        } => base(dir, clone.as_deref(), trust, *offline, json),
        ExecCmd::Diff {
            dir,
            base,
            objects_from,
            max,
            program,
        } => diff(dir, base, objects_from, *max, program.as_deref(), json),
        _ => return None,
    })
}

/// `jkb exec base`: run before any database or daemon is reached.
///
/// # Errors
/// An unreadable directory, the audit's refusal, or git not running. A base that cannot be verified
/// is an answer (`unverified`), not an error.
pub fn base(
    dir: &Path,
    clone: Option<&Path>,
    trust: &[String],
    offline: bool,
    json: bool,
) -> Result<()> {
    let dir = std::fs::canonicalize(dir).with_context(|| format!("resolving {}", dir.display()))?;
    let clone = clone.map(std::fs::canonicalize).transpose()?;
    let find = if offline {
        crate::gitrepo::trusted_base_offline
    } else {
        crate::gitrepo::trusted_base
    };
    match find(&dir, clone.as_deref(), trust) {
        Ok(Some(b)) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({ "dir": dir, "base": {
                        "sha": b.sha, "ref": b.ref_name, "source": b.source.as_str(), "url": b.url,
                        "fetched_at_ms": b.fetched_at_ms, "remote_error": b.remote_error,
                    } })
                );
            } else {
                println!(
                    "{} {} (from {}, {})",
                    b.sha,
                    b.ref_name,
                    b.url,
                    b.source.as_str()
                );
            }
            Ok(())
        }
        Ok(None) => {
            if json {
                println!("{}", serde_json::json!({ "dir": dir, "repo": null }));
            } else {
                println!("{} is in no repository: no base", dir.display());
            }
            Ok(())
        }
        Err(e) if e.is::<crate::gitrepo::BaseUnverified>() => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({ "dir": dir, "unverified": { "message": e.to_string() } })
                );
            } else {
                println!("base unverified: {e}");
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// `jkb exec diff`: run before any database or daemon is reached.
///
/// # Errors
/// An unreadable directory, a malformed base, a base with no objects here, the audit's refusal, or
/// git failing. With `--json` an identified refusal (the tree moved, or cannot be pinned) is printed
/// as one object before the command fails.
pub fn diff(
    dir: &Path,
    base: &str,
    objects_from: &[PathBuf],
    max: usize,
    program: Option<&Path>,
    json: bool,
) -> Result<()> {
    let dir = std::fs::canonicalize(dir).with_context(|| format!("resolving {}", dir.display()))?;
    let objects_from = objects_from
        .iter()
        .map(std::fs::canonicalize)
        .collect::<std::io::Result<Vec<_>>>()
        .context("resolving --objects-from")?;
    let d = match crate::gitrepo::tree_diff(&dir, base, &objects_from, max, program) {
        Ok(Some(d)) => d,
        Ok(None) => {
            if json {
                println!("{}", serde_json::json!({ "dir": dir, "repo": null }));
            } else {
                println!("{} is in no repository: no diff", dir.display());
            }
            return Ok(());
        }
        Err(e) => {
            let reason = if in_chain::<crate::gitrepo::TreeMoved>(&e) {
                Some("tree_changed")
            } else if in_chain::<crate::gitrepo::NotPinnable>(&e) {
                Some("unpinnable")
            } else {
                None
            };
            if let (true, Some(r)) = (json, reason) {
                println!(
                    "{}",
                    serde_json::json!({ "dir": dir, "refused": { "reason": r, "message": format!("{e:#}") } })
                );
            }
            return Err(e);
        }
    };
    if json {
        let files: Vec<serde_json::Value> = d
            .files
            .iter()
            .map(|(status, path)| serde_json::json!({ "status": status, "path": path }))
            .collect();
        println!(
            "{}",
            serde_json::json!({
                "dir": dir, "top": d.top, "base": d.base, "pin": Pin::from(d.pin),
                "files": files, "files_truncated": d.files_truncated,
                "patch": d.patch, "truncated": d.truncated, "program_pinned": d.program_pinned,
            })
        );
    } else {
        for (status, path) in &d.files {
            println!("{status}\t{path:?}");
        }
        print!("{}", escape_for_terminal(&d.patch));
        if d.program_pinned == Some(false) {
            println!("[jkb: the program is outside the pin: it can change before Run]");
        }
        if d.truncated {
            println!("\n[jkb: the diff is longer than {max} bytes and was cut here]");
        }
    }
    Ok(())
}

/// Text from a repository as a terminal may be handed it: every control character but a newline
/// and a tab (C0, DEL, C1), and every bidi or invisible formatting character, as `\u{…}`, so file
/// content cannot move the cursor, erase lines or reorder what the operator reads.
fn escape_for_terminal(text: &str) -> String {
    jkb_core::exec::escape(text, true)
}

/// A request, for a person: every argument on its own line, escaped.
#[allow(clippy::too_many_lines)] // one line per field of the view, in order
fn print_view(v: &ExecView, out: &mut dyn Write) -> Result<()> {
    writeln!(out, "{}  {}", v.id, v.state)?;
    writeln!(out, "kind     {}", v.kind)?;
    if let Some(l) = &v.land {
        writeln!(
            out,
            "landing  {} onto {} at {} (repo {})",
            escape_for_terminal(&l.branch),
            escape_for_terminal(&l.onto),
            l.head,
            escape_for_terminal(&l.repo)
        )?;
        for t in &l.tasks {
            writeln!(
                out,
                "  task   {} (strategy {})",
                escape_for_terminal(&t.uid),
                escape_for_terminal(&t.strategy)
            )?;
        }
        // Admission facts: the tier it was admitted on, and the run that vouched for a recorded one.
        match l.gate {
            Some(g) => writeln!(out, "gate     {}", g.as_str())?,
            None => writeln!(out, "gate     full (no tier was recorded at admission)")?,
        }
        match (&l.gate, &l.check_run) {
            (_, Some(run)) => writeln!(
                out,
                "check    run #{} (base {})",
                run.id,
                escape_for_terminal(&run.base)
            )?,
            (Some(jkb_types::Gate::Recorded), None) => {
                writeln!(
                    out,
                    "check    none named (a recorded landing should name one)"
                )?;
            }
            _ => {}
        }
        if let Some(o) = &l.outcome {
            writeln!(out, "queue    {o}")?;
        }
        // Stored, runner-reported text: newlines escaped too, so it can never forge a next line.
        if let Some(d) = &l.detail {
            writeln!(out, "detail   {}", jkb_core::exec::escape(d, false))?;
        }
        if let (Some(pre), Some(post)) = (&l.pre, &l.post) {
            writeln!(out, "tips     {pre} -> {post}")?;
        }
        for u in &l.recorded {
            writeln!(out, "recorded {}", escape_for_terminal(u))?;
        }
        for u in &l.unrecorded {
            writeln!(
                out,
                "LANDED, UNRECORDED {} — {}",
                escape_for_terminal(&u.uid),
                escape_for_terminal(&u.why)
            )?;
        }
    }
    writeln!(out, "target   {} (dir is the {}'s)", v.target, v.dir_side)?;
    writeln!(out, "dir      {:?}", v.dir)?;
    writeln!(out, "argv")?;
    for a in &v.argv {
        writeln!(out, "  {a:?}")?;
    }
    if !v.reason.is_empty() {
        writeln!(out, "reason   {:?}", v.reason)?;
    }
    writeln!(
        out,
        "asked by {} ({}{}){}",
        v.session,
        v.role,
        v.agent_type
            .as_deref()
            .map(|t| format!(", {t}"))
            .unwrap_or_default(),
        v.task
            .as_deref()
            .map(|t| format!(" for {t}"))
            .unwrap_or_default()
    )?;
    match &v.pin {
        Some(p) => writeln!(out, "pin      {} + {}", p.head, p.changes)?,
        None => writeln!(out, "pin      none (the directory is in no repository)")?,
    }
    // A request re-pinned at Run: `pin` is the one it ran on, and the one it was filed with is kept.
    if let Some(p) = &v.filed_pin {
        writeln!(out, "filed pin {} + {}", p.head, p.changes)?;
    }
    if let Some(base) = &v.repin_base {
        writeln!(
            out,
            "re-pinned onto verified {base}: its tree changed after it was filed, and it ran on a \
             clean checkout of that base"
        )?;
    }
    writeln!(out, "timeout  {}s", v.timeout_ms / 1000)?;
    if let Some(r) = &v.refuse_reason {
        writeln!(out, "refused  {r}")?;
    }
    if let Some(r) = &v.expire_reason {
        writeln!(out, "expired  {}", r.replace('_', " "))?;
    }
    if let Some(n) = &v.note {
        writeln!(out, "note     {n}")?;
    }
    if let Some(o) = &v.outcome {
        writeln!(
            out,
            "outcome  {o}{}",
            v.exit_status.map(|s| format!(" {s}")).unwrap_or_default()
        )?;
    }
    if let Some(o) = &v.output {
        if let Some(p) = &o.log_path {
            writeln!(out, "log      {p}")?;
        }
        let tail = jkb_api::exec::bytes("tail", &o.tail_b64).unwrap_or_default();
        if !tail.is_empty() {
            writeln!(
                out,
                "output{}",
                if o.truncated {
                    " (the last 256 KiB)"
                } else {
                    ""
                }
            )?;
            out.write_all(&tail)?;
            if !tail.ends_with(b"\n") {
                writeln!(out)?;
            }
        }
    }
    Ok(())
}

/// Whether `v` ended by `settle`'s age rule alone ([`jkb_core::exec::SETTLED_INTERRUPT`]) — an
/// ending the recorded runner's own late report replaces, so a waiter does not act on it while the
/// runner can still answer.
fn is_provisional(v: &ExecView) -> bool {
    v.state == "finished"
        && v.outcome.as_deref() == Some("interrupted")
        && v.note.as_deref() == Some(jkb_core::exec::SETTLED_INTERRUPT)
}

/// The exit status a terminal request makes `jkb exec request` exit with.
#[must_use]
pub fn exit_code(v: &ExecView) -> Option<i32> {
    let status = || v.exit_status.and_then(|s| i32::try_from(s).ok());
    match v.state.as_str() {
        "finished" => Some(match v.outcome.as_deref() {
            Some("exited") => status().unwrap_or(1),
            Some("signalled") => 128 + status().unwrap_or(0),
            _ => EXIT_TIMED_OUT,
        }),
        "declined" => Some(EXIT_DECLINED),
        "refused" => Some(EXIT_REFUSED),
        // A chain step its stopped chain never reached.
        "expired" | "not_run" => Some(EXIT_EXPIRED),
        _ => None,
    }
}

/// Whether a refusal is worth waiting out.
fn transient(e: &ApiError) -> bool {
    matches!(e.code, ErrorCode::Busy | ErrorCode::Unavailable)
}

/// Retry `f` while it is refused transiently.
fn retrying<T>(interval: Duration, mut f: impl FnMut() -> Result<T, ApiError>) -> Result<T> {
    let mut pause = interval;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if transient(&e) => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_secs(5));
            }
            Err(e) => bail!("{e}"),
        }
    }
}

/// Follow `request` until it is answered: output to `out` as it arrives, the decision to `err`, and
/// the exit status the request ended with. The topic is read through `exec.follow` (it is reserved:
/// no queue operation reads it, so there is no consumer group to leave behind). Every ending is
/// confirmed with `exec.status`, and the topic is read to its end before returning, so no output
/// published before the end is missed. A chunk the topic dropped (it was full) shows as a gap in the
/// chunk numbers and is reported, naming the log that holds everything.
///
/// An ending `settle` wrote by age alone is provisional: the waiter keeps following until the
/// runner reports its own. Gives up at the latest a request can still end
/// ([`jkb_core::exec::LATEST_END_MS`] after it was made, and a minute): past that, nothing it waits
/// for can arrive, and a provisional ending is reported as it stands.
///
/// # Errors
/// A refusal that is not transient, or the deadline.
pub fn wait(
    backend: &dyn Backend,
    request: &ExecView,
    out: &mut dyn Write,
    err: &mut dyn Write,
    interval: Duration,
) -> Result<i32> {
    let latest = request
        .created_at
        .saturating_add(jkb_core::exec::LATEST_END_MS)
        .saturating_add(60_000);
    let mut s = Follow {
        after: 0,
        next_n: 0,
        printed: 0,
        gaps: Vec::new(),
    };
    let mut ended: Option<ExecView> = None;
    // The ending `settle` wrote by age alone, while the runner may still report its own.
    let mut provisional: Option<ExecView> = None;
    let mut announced_provisional = false;
    loop {
        if jkb_core::mq::now_ms() > latest {
            if let Some(view) = provisional {
                return finish(&view, &s, out, err);
            }
            bail!(
                "{} has not ended by the latest a request can end — the record is unreachable or \
                 stuck",
                request.id
            );
        }
        let polled = retrying(interval, || {
            backend.call(Request::ExecFollow {
                id: request.id.clone(),
                after: (s.after > 0).then_some(s.after),
                max: jkb_core::mq::MAX_BATCH,
            })
        })?;
        let Response::Messages { messages } = polled else {
            bail!("unexpected response to exec.follow: {polled:?}");
        };
        let got = !messages.is_empty();
        let mut announced_end = false;
        for m in &messages {
            s.after = m.seq;
            match m.kind.as_str() {
                "exec.output" => s.chunk(&m.payload, out, err)?,
                "exec.end" => announced_end = true,
                "exec.decision" => {
                    if m.payload["state"].as_str() == Some("running") {
                        writeln!(err, "jkb exec: the operator is running it")?;
                    } else {
                        announced_end = true;
                    }
                }
                _ => {}
            }
        }
        if let Some(view) = ended.take() {
            if !got {
                // Drained after the end: report it.
                return finish(&view, &s, out, err);
            }
            ended = Some(view);
            continue;
        }
        // Confirm with the row: on an announced ending, and on every idle read — a decision that
        // could not be published (a full topic) is still a fact the row holds.
        if announced_end || !got {
            let view = retrying(interval, || {
                backend.call(Request::ExecStatus {
                    id: request.id.clone(),
                })
            })
            .and_then(expect_view)?;
            if is_provisional(&view) {
                // Not the runner's word: it may only have been asleep. Keep following until it
                // reports, or until nothing more can arrive.
                if !announced_provisional {
                    writeln!(
                        err,
                        "jkb exec: {} went quiet past its timeout and was marked interrupted; \
                         waiting for its runner's own report",
                        view.id
                    )?;
                    announced_provisional = true;
                }
                provisional = Some(view);
            } else if exit_code(&view).is_some() {
                ended = Some(view);
                continue;
            }
        }
        if !got {
            std::thread::sleep(interval);
        }
    }
}

/// Where a [`wait`] is in a request's stream.
struct Follow {
    /// The last seq read.
    after: i64,
    /// The chunk number expected next.
    next_n: i64,
    /// How many chunks were printed.
    printed: i64,
    /// Ranges of chunk numbers that never arrived.
    gaps: Vec<(i64, i64)>,
}

impl Follow {
    fn chunk(
        &mut self,
        payload: &serde_json::Value,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<()> {
        let Some(n) = payload["n"].as_i64() else {
            return Ok(());
        };
        if n < self.next_n {
            return Ok(());
        }
        if n > self.next_n {
            self.gap(self.next_n, n - 1, err)?;
        }
        let b64 = payload["b64"].as_str().unwrap_or_default();
        if let Ok(bytes) = jkb_api::exec::bytes("chunk", b64) {
            out.write_all(&bytes)?;
            out.flush()?;
        }
        self.printed += 1;
        self.next_n = n + 1;
        Ok(())
    }

    fn gap(&mut self, from: i64, to: i64, err: &mut dyn Write) -> Result<()> {
        self.gaps.push((from, to));
        let what = if from == to {
            format!("chunk {from}")
        } else {
            format!("chunks {from}–{to}")
        };
        writeln!(
            err,
            "jkb exec: output {what} did not reach this stream (its topic was full); the run's log \
             holds all of it"
        )?;
        Ok(())
    }
}

/// Report a terminal request and return its exit status.
fn finish(view: &ExecView, s: &Follow, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let mut s = Follow {
        gaps: s.gaps.clone(),
        ..*s
    };
    let published = view.output.as_ref().map_or(0, |o| o.chunks);
    if s.next_n < published {
        s.gap(s.next_n, published - 1, err)?;
    }
    // Nothing reached this stream: the row's tail is what there is.
    if s.printed == 0 {
        if let Some(o) = &view.output {
            let tail = jkb_api::exec::bytes("tail", &o.tail_b64).unwrap_or_default();
            out.write_all(&tail)?;
            out.flush()?;
        }
    }
    let code = exit_code(view).unwrap_or(1);
    let log = view.output.as_ref().and_then(|o| o.log_path.as_deref());
    match view.state.as_str() {
        "declined" => writeln!(
            err,
            "jkb exec: {} was declined: {}",
            view.id,
            view.note.as_deref().unwrap_or("(no note)")
        )?,
        "refused" => writeln!(
            err,
            "jkb exec: {} was refused ({}); ask again — a new request is reviewed fresh",
            view.id,
            view.refuse_reason.as_deref().unwrap_or("unknown")
        )?,
        "expired" => writeln!(
            err,
            "jkb exec: {} {}",
            view.id,
            view.note.as_deref().unwrap_or("expired")
        )?,
        _ => {
            if let Some(note) = &view.note {
                writeln!(err, "jkb exec: {} {note}", view.id)?;
            }
            if !s.gaps.is_empty() {
                writeln!(
                    err,
                    "jkb exec: {} ended ({code}) with output missing from this stream; the full \
                     output is in {}",
                    view.id,
                    log.unwrap_or("the runner's log")
                )?;
            } else if let Some(p) = log {
                writeln!(
                    err,
                    "jkb exec: {} ended ({code}); full output in {p}",
                    view.id
                )?;
            }
        }
    }
    Ok(code)
}

mod chain;
pub mod forward;
pub mod land_runner;

use chain::expect_chain;
pub use chain::{chain, chain_wait, print_chain};

#[cfg(test)]
mod tests;
