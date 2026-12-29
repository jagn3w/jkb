//! `jkb trace …`: where agents' wall time goes. `task`, `session` and `report` are clients of the
//! `trace.*` ops (the daemon reads the host side of `~/.jkb/logs`); `status` is the coordinator's
//! view, the store's half from `trace.status` and the machine's half (build pools, disks, pressure,
//! live builds) read here, where the builds run; `hook` is the harness hook that folds an agent's
//! activity into the spool.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::Subcommand;
use jkb_api::{Request, Response};
use jkb_core::trace::status::AgentsNow;
use jkb_core::trace::{self, human_ms, spool};
use jkb_types::trace::{FeedCursor, HookKind};
use serde::Serialize;

use crate::ops_cli::{unexpected, Ops};

#[derive(Subcommand)]
pub enum TraceCmd {
    /// One task's trace as a waterfall: its workflow phases, the agents that spoke for it with their
    /// time split (builds, model, other tools, waiting on a run request, waiting on the operator,
    /// idle), their tool calls and the builds under them, and its run requests.
    Task {
        /// The task.
        uid: String,
    },
    /// One session's trace as a waterfall: every agent of it, its run requests and its builds.
    Session {
        /// The session id.
        session: String,
    },
    /// Where the agents' wall time went: per agent type, cold against warm builds, filesystem and
    /// CPU contention, the slowest test binaries and gate steps, builds per task, and the build
    /// pools.
    Report {
        /// How far back: `<n>d`, `<n>h` or `<n>m` (at most 30 days).
        #[arg(long, default_value = "7d")]
        since: String,
    },
    /// The coordinator's view, read before starting or routing an agent: each build pool's size
    /// against its budget and whether a build holds it, free disk on the host and VM disks, CPU and
    /// I/O pressure, the agents running now (type, task, pool, elapsed, last activity, tokens), and
    /// the run requests waiting on the operator.
    Status,
    /// The harness hook (`Stop`, `SubagentStop`, `SessionEnd`): fold the agent's new activity into
    /// the spool. Always exits 0 with nothing on stdout; failures go to
    /// `~/.jkb/logs/trace-hook.log`. `JKB_TRACE=0` turns it off.
    Hook,
}

/// Run one `jkb trace` subcommand (all but `hook`, which `main` runs before any database).
///
/// # Errors
/// The op's refusal, or an answer of the wrong shape.
pub fn run(ops: &Ops<'_>, cmd: TraceCmd) -> Result<()> {
    let now = jkb_core::mq::now_ms();
    match cmd {
        TraceCmd::Task { uid } => {
            let t = match ops.call(Request::TraceTask { uid })? {
                Response::Trace { trace } => trace,
                other => return unexpected("trace.task", &other),
            };
            print_trace(ops, &t, now)
        }
        TraceCmd::Session { session } => {
            let t = match ops.call(Request::TraceSession { session })? {
                Response::Trace { trace } => trace,
                other => return unexpected("trace.session", &other),
            };
            print_trace(ops, &t, now)
        }
        TraceCmd::Report { since } => {
            let since_ms = now - parse_since(&since)?;
            let mut r = match ops.call(Request::TraceReport { since_ms })? {
                Response::TraceReport { report } => report,
                other => return unexpected("trace.report", &other),
            };
            if crate::harness::activity_feed().is_none() {
                r.harnesses_without_feed
                    .push(crate::harness::configured_name());
            }
            if ops.json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                print!("{}", trace::report::render(&r));
            }
            Ok(())
        }
        TraceCmd::Status => {
            let store = match ops.call(Request::TraceStatus {})? {
                Response::TraceStatus { status } => status,
                other => return unexpected("trace.status", &other),
            };
            let machine = machine();
            if ops.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "machine": machine,
                        "agents": store.agents,
                        "pending": store.pending,
                        "skipped": store.skipped,
                    }))?
                );
            } else {
                print!("{}", render_status(&machine, &store, now));
            }
            Ok(())
        }
        TraceCmd::Hook => {
            hook();
            Ok(())
        }
    }
}

fn print_trace(ops: &Ops<'_>, t: &trace::Trace, now: i64) -> Result<()> {
    if ops.json {
        println!("{}", serde_json::to_string_pretty(t)?);
    } else {
        print!("{}", trace::render(t, now));
    }
    Ok(())
}

/// `7d`, `12h`, `30m` as ms, at most 30 days. Anything else is a usage error, never a panic: the
/// unit is split off by character, and the count is multiplied with overflow checked.
fn parse_since(s: &str) -> Result<i64> {
    let usage = || anyhow::anyhow!("--since is `{s}`: give <n>d, <n>h or <n>m");
    let (n, unit_ms) = [('d', 86_400_000_i64), ('h', 3_600_000), ('m', 60_000)]
        .into_iter()
        .find_map(|(unit, ms)| s.strip_suffix(unit).map(|n| (n, ms)))
        .ok_or_else(usage)?;
    let n: i64 = n.parse().map_err(|_| usage())?;
    let cap = i64::from(spool::RETAIN_DAYS_DEFAULT) * 86_400_000;
    match n.checked_mul(unit_ms) {
        Some(ms) if ms > 0 && ms <= cap => Ok(ms),
        _ => anyhow::bail!(
            "--since is `{s}`: more than nothing and at most {} days, the spool's retention",
            spool::RETAIN_DAYS_DEFAULT
        ),
    }
}

// ---------------------------------------------------------------------------------------------
// The machine's half of the coordinator's view
// ---------------------------------------------------------------------------------------------

/// A build running now, from its live marker (`<spool>/live/<start_ms>.<pid>.<id>`), held by its
/// wrapper for as long as it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveBuild {
    /// Its wrapper's process, in the namespace it ran in.
    pub pid: u32,
    /// When it started (Unix ms).
    pub start_ms: i64,
    /// Its pool.
    pub pool: Option<String>,
    /// Its session.
    pub session: Option<String>,
    /// Its branch.
    pub branch: Option<String>,
    /// Its wrapper.
    pub script: String,
}

/// A build pool now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PoolNow {
    /// Its directory name.
    pub pool: String,
    /// Its size, from the guard's size cache (never a `du` here).
    pub kb: Option<u64>,
    /// When that size was measured (Unix s).
    pub measured_at: Option<i64>,
    /// Its budget (GB).
    pub budget_gb: u64,
    /// Whether a build holds its lock now.
    pub held: bool,
    /// The builds running in it.
    pub builds: Vec<LiveBuild>,
}

/// Pressure-stall averages (`/proc/pressure/<resource>`): the `some` line's avg10 and avg60.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Pressure {
    /// 10-second average (%).
    pub avg10: f64,
    /// 60-second average (%).
    pub avg60: f64,
}

/// The machine's half of the coordinator's view.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Machine {
    /// Whether this is the dev container (pools exist only there).
    pub in_container: bool,
    /// The build pools.
    pub pools: Vec<PoolNow>,
    /// Builds running in no known pool.
    pub other_builds: Vec<LiveBuild>,
    /// Free space on the host disk (GB), seen through the repos mount.
    pub host_free_gb: Option<u64>,
    /// Free space in Docker's VM disk (GB), under `~/.cargo`.
    pub vm_free_gb: Option<u64>,
    /// CPU pressure.
    pub cpu: Option<Pressure>,
    /// I/O pressure.
    pub io: Option<Pressure>,
    /// The one-minute load average.
    pub loadavg1: Option<f64>,
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// The spool the hook writes, as a [`spool::Root`]: `$JKB_TRACE_DIR` (the environment's, so trusted
/// as named, and made if missing), else `~/.jkb/logs/trace` with no link followed below the home.
fn spool_root() -> std::io::Result<spool::Root> {
    if let Some(d) = std::env::var_os("JKB_TRACE_DIR").filter(|d| !d.is_empty()) {
        let d = PathBuf::from(d);
        std::fs::create_dir_all(&d)?;
        return spool::Root::new(&d, Path::new(""));
    }
    let home = home().ok_or_else(|| std::io::Error::other("no HOME, so no spool"))?;
    spool::Root::under_home(&home)
}

/// The spool this process reads: `$JKB_TRACE_DIR`, else `~/.jkb/logs/trace`.
fn spool_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("JKB_TRACE_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    home().map(|h| spool::dir_under(&h))
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Whole GB free on `path`'s filesystem, from `df -Pk` (no `statvfs`: that is `unsafe` FFI).
fn free_gb(path: &Path) -> Option<u64> {
    let out = std::process::Command::new("df")
        .arg("-Pk")
        .arg(path)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let kb: u64 = text
        .lines()
        .nth(1)?
        .split_whitespace()
        .nth(3)?
        .parse()
        .ok()?;
    Some(kb / 1024 / 1024)
}

fn pressure(dir: &Path, resource: &str) -> Option<Pressure> {
    let text = std::fs::read_to_string(dir.join(resource)).ok()?;
    let line = text.lines().find(|l| l.starts_with("some "))?;
    let field = |k: &str| -> Option<f64> {
        line.split_whitespace()
            .find_map(|w| w.strip_prefix(k))
            .and_then(|v| v.parse().ok())
    };
    Some(Pressure {
        avg10: field("avg10=")?,
        avg60: field("avg60=")?,
    })
}

/// Whether some process holds `lock` (asked by taking it exclusively without waiting, and letting
/// go at once).
fn lock_held(lock: &Path) -> bool {
    let Ok(f) = std::fs::OpenOptions::new().append(true).open(lock) else {
        return false;
    };
    match f.try_lock() {
        Ok(()) => {
            let _ = f.unlock();
            false
        }
        Err(_) => true,
    }
}

/// The live builds the dev scripts' markers name (`<spool>/live/<start_ms>.<pid>.<id>`): a marker
/// is live while its wrapper holds it locked, which holds across PID namespaces where a pid does not.
fn live_builds(spool: &Path) -> Vec<LiveBuild> {
    let Ok(entries) = std::fs::read_dir(spool.join("live")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(pid) = name.split('.').nth(1).and_then(|p| p.parse::<u32>().ok()) else {
            continue;
        };
        if !lock_held(&e.path()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(e.path()) else {
            continue;
        };
        let f: Vec<&str> = text.trim_end().split('\t').collect();
        let opt = |i: usize| {
            f.get(i)
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .map(|s| (*s).to_owned())
        };
        let Some(start_ms) = f.first().and_then(|s| s.parse().ok()) else {
            continue;
        };
        out.push(LiveBuild {
            pid,
            start_ms,
            pool: opt(1),
            session: opt(2),
            branch: opt(3),
            script: opt(4).unwrap_or_else(|| "?".to_owned()),
        });
    }
    out.sort_by_key(|b| (b.start_ms, b.pid));
    out
}

/// The machine's half of the coordinator's view, read here.
#[must_use]
pub fn machine() -> Machine {
    let marker = std::env::var_os("JKB_CONTAINER_MARKER")
        .map_or_else(|| PathBuf::from("/.dockerenv"), PathBuf::from);
    let in_container = marker.exists();
    let home = home();
    let mut builds = spool_dir().map(|d| live_builds(&d)).unwrap_or_default();
    let mut pools = Vec::new();
    if let (true, Some(home)) = (in_container, &home) {
        let state = std::env::var_os("XDG_CACHE_HOME")
            .filter(|x| !x.is_empty())
            .map_or_else(|| home.join(".cache"), PathBuf::from)
            .join("jkb-pools");
        let budget = env_u64("JKB_POOL_BUDGET_GB", 40);
        let mut names = vec!["target".to_owned()];
        for n in 1..=env_u64("JKB_TARGET_POOL_SIZE", 3) {
            names.push(format!("target-pool-{n}"));
        }
        for name in names {
            let cache = std::fs::read_to_string(state.join(format!("{name}.size"))).ok();
            let mut parts = cache.as_deref().unwrap_or("").split_whitespace();
            let measured_at = parts.next().and_then(|s| s.parse().ok());
            let kb = parts.next().and_then(|s| s.parse().ok());
            let (mine, rest): (Vec<LiveBuild>, Vec<LiveBuild>) = builds
                .into_iter()
                .partition(|b| b.pool.as_deref() == Some(&name));
            builds = rest;
            pools.push(PoolNow {
                held: lock_held(&state.join(format!("{name}.lock"))),
                pool: name,
                kb,
                measured_at,
                budget_gb: budget,
                builds: mine,
            });
        }
    }
    let psi = std::env::var_os("JKB_TRACE_PSI_DIR")
        .map_or_else(|| PathBuf::from("/proc/pressure"), PathBuf::from);
    let host_disk = std::env::var_os("JKB_HOST_DISK_PATH")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join("repos")));
    Machine {
        in_container,
        pools,
        other_builds: builds,
        host_free_gb: host_disk.as_deref().and_then(free_gb),
        vm_free_gb: home.as_ref().and_then(|h| free_gb(&h.join(".cargo"))),
        cpu: pressure(&psi, "cpu"),
        io: pressure(&psi, "io"),
        loadavg1: std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|t| t.split_whitespace().next().and_then(|v| v.parse().ok())),
    }
}

fn gb(kb: u64) -> String {
    format!("{}.{}", kb / 1_048_576, (kb % 1_048_576) * 10 / 1_048_576)
}

fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}.{}k", n / 1_000, (n % 1_000) / 100),
        _ => format!("{}.{}M", n / 1_000_000, (n % 1_000_000) / 100_000),
    }
}

/// The pools, and the builds in and outside them.
fn render_pools(m: &Machine, now: i64, out: &mut String) {
    if m.in_container {
        out.push_str("build pools:\n");
        for p in &m.pools {
            let size =
                p.kb.map_or("? GB".to_owned(), |kb| format!("{} GB", gb(kb)));
            let state = match (p.held, p.builds.len()) {
                (false, 0) => "idle".to_owned(),
                (true, 0) => "held (a build outside the trace)".to_owned(),
                (_, n) => format!("{n} build(s)"),
            };
            // Over its budget: the next build to find it idle cleans it and starts cold.
            let over = match p.kb {
                Some(kb) if p.budget_gb > 0 && kb > p.budget_gb * 1_048_576 => {
                    ", over budget: the next idle build cleans it"
                }
                _ => "",
            };
            let _ = writeln!(
                out,
                "  {:<14} {:>9} of {} GB  {}{over}",
                p.pool, size, p.budget_gb, state
            );
            for b in &p.builds {
                let _ = writeln!(
                    out,
                    "    {} {} for {}",
                    b.script,
                    b.branch.as_deref().unwrap_or("-"),
                    human_ms(now - b.start_ms)
                );
            }
        }
    } else {
        out.push_str("build pools: none here (the dev container's only)\n");
    }
    for b in &m.other_builds {
        let _ = writeln!(
            out,
            "  build outside the pools: {} {} for {}",
            b.script,
            b.branch.as_deref().unwrap_or("-"),
            human_ms(now - b.start_ms)
        );
    }
}

/// The coordinator's view as text.
#[must_use]
pub fn render_status(m: &Machine, s: &AgentsNow, now: i64) -> String {
    let mut out = String::new();
    render_pools(m, now, &mut out);
    let opt = |v: Option<u64>| v.map_or("?".to_owned(), |v| v.to_string());
    let _ = writeln!(
        out,
        "free disk: host {} GB, VM {} GB",
        opt(m.host_free_gb),
        opt(m.vm_free_gb)
    );
    let p = |x: Option<Pressure>| {
        x.map_or("?".to_owned(), |x| {
            format!("{:.0}% (10s) {:.0}% (60s)", x.avg10, x.avg60)
        })
    };
    let _ = writeln!(
        out,
        "pressure: cpu {}, io {}; load {}",
        p(m.cpu),
        p(m.io),
        m.loadavg1.map_or("?".to_owned(), |l| format!("{l:.1}"))
    );
    let _ = writeln!(out, "agents running ({}):", s.agents.len());
    for a in &s.agents {
        let who = match &a.agent_id {
            None => format!("main {}", a.session),
            Some(id) => format!("{} {id}", a.agent_type.as_deref().unwrap_or("subagent")),
        };
        let _ = writeln!(
            out,
            "  {who}  task {}  pool {}  up {}  last active {}  tokens in {} cached {} out {}  model {}",
            a.task.as_deref().unwrap_or("-"),
            a.pool.as_deref().unwrap_or("-"),
            human_ms(now - a.started_ms),
            if a.in_call {
                "now (in a tool call)".to_owned()
            } else {
                format!("{} ago", human_ms(now - a.last_active_ms))
            },
            tokens(a.tokens.input + a.tokens.cache_write),
            tokens(a.tokens.cache_read),
            tokens(a.tokens.out),
            human_ms(a.model_ms),
        );
    }
    let _ = writeln!(
        out,
        "run requests waiting on the operator ({}):",
        s.pending.len()
    );
    for r in &s.pending {
        let _ = writeln!(
            out,
            "  #{} {} {}  waiting {}",
            r.id,
            r.agent_type.as_deref().unwrap_or("main agent"),
            r.task.as_deref().unwrap_or("-"),
            human_ms(r.wait_ms(now))
        );
    }
    if s.skipped > 0 {
        let _ = writeln!(out, "{} unreadable spool line(s)", s.skipped);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// The hook
// ---------------------------------------------------------------------------------------------

/// The hook's log grows to this, then starts again beside its predecessor (`.1`).
const LOG_CAP_BYTES: u64 = 256 * 1024;
/// The most of a hook payload read.
const PAYLOAD_CAP: u64 = 1024 * 1024;

/// Append a line to the hook's log, `~/.jkb/logs/trace-hook.log`, rotating it at
/// [`LOG_CAP_BYTES`]. Best-effort, and through a [`spool::Root`], so never through a link.
fn log(what: &str) {
    let Some(root) = home().and_then(|h| spool::Root::new(&h, Path::new(".jkb/logs")).ok()) else {
        return;
    };
    let name = Path::new("trace-hook.log");
    if root.size(name).is_some_and(|n| n >= LOG_CAP_BYTES) {
        let _ = root.rename(name, Path::new("trace-hook.log.1"));
    }
    let line = jkb_daemon::log::line(&format!("trace hook: {what}"));
    let _ = root.append(name, format!("{line}\n").as_bytes());
}

/// The state file of one log's cursor, under the spool: `state/<session>.<log>.off`.
fn state_file(session: &str, log: &str) -> PathBuf {
    Path::new("state").join(format!("{session}.{log}.off"))
}

/// The state file of a tool call a log left open: `state/<session>.<log>.<call>.open`, holding the
/// offset of the line that opened it. Session, log and call ids hold no `.`, so the name splits back.
fn open_file(session: &str, log: &str, call: &str) -> PathBuf {
    Path::new("state").join(format!("{session}.{log}.{call}.open"))
}

/// The names of `session`'s state files.
fn state_names(root: &spool::Root, session: &str) -> Vec<String> {
    let prefix = format!("{session}.");
    let Ok(entries) = std::fs::read_dir(root.path().join("state")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| n.starts_with(&prefix))
        .collect()
}

/// Everything stored for `session`'s cursor: an offset per log and the calls each left open.
fn load_cursor(root: &spool::Root, session: &str) -> FeedCursor {
    let mut c = FeedCursor::default();
    let prefix = format!("{session}.");
    for name in state_names(root, session) {
        let Some(value) = root
            .read(&Path::new("state").join(&name))
            .ok()
            .flatten()
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|t| t.trim().parse::<u64>().ok())
        else {
            continue;
        };
        let rest = name.strip_prefix(&prefix).unwrap_or_default();
        if let Some(log) = rest.strip_suffix(".off") {
            c.offsets.insert(log.to_owned(), value);
        } else if let Some((log, call)) = rest.strip_suffix(".open").and_then(|r| r.split_once('.'))
        {
            c.open
                .entry(log.to_owned())
                .or_default()
                .insert(call.to_owned(), value);
        }
    }
    c
}

/// Store `cursor` for `session`, and drop the open calls it no longer holds.
fn store_cursor(root: &spool::Root, session: &str, cursor: &FeedCursor) -> std::io::Result<()> {
    for (log, off) in &cursor.offsets {
        root.replace(&state_file(session, log), off.to_string().as_bytes())?;
    }
    let mut kept = std::collections::BTreeSet::new();
    for (log, calls) in &cursor.open {
        for (call, at) in calls {
            let file = open_file(session, log, call);
            root.replace(&file, at.to_string().as_bytes())?;
            kept.insert(file);
        }
    }
    for name in state_names(root, session) {
        let file = Path::new("state").join(&name);
        // Only this hook writes these names, always in lower case.
        if file.extension() == Some("open".as_ref()) && !kept.contains(&file) {
            root.remove_tree(&file)?;
        }
    }
    Ok(())
}

/// `jkb trace hook`: read the payload on stdin, fold the agent's new activity into the spool, and
/// say nothing. Never fails: what goes wrong is logged.
pub fn hook() {
    if std::env::var("JKB_TRACE").is_ok_and(|v| v == "0") {
        return;
    }
    let mut payload = String::new();
    if std::io::stdin()
        .take(PAYLOAD_CAP)
        .read_to_string(&mut payload)
        .is_err()
    {
        log("the payload on stdin was not readable text");
        return;
    }
    let Some(feed) = crate::harness::activity_feed() else {
        return;
    };
    let Some(event) = feed.hook_event(&payload) else {
        return;
    };
    let root = match spool_root() {
        Ok(root) => root,
        Err(e) => {
            log(&format!("could not write the spool: {e}"));
            return;
        }
    };
    let now = jkb_core::mq::now_ms();
    let mut cursor = load_cursor(&root, &event.session);
    let batch = feed.fold(&event, &mut cursor);
    if let Err(e) = spool::append(&root, "feed", now, &batch.records) {
        log(&format!(
            "could not write the spool under {}: {e}",
            root.path().display()
        ));
        return;
    }
    if let Err(e) = store_cursor(&root, &event.session, &cursor) {
        log(&format!("could not store the cursor: {e}"));
    }
    if batch.skipped > 0 {
        log(&format!(
            "{} {}: {} line(s) of the harness's log could not be read",
            feed.harness(),
            event.session,
            batch.skipped
        ));
    }
    if event.kind == HookKind::SessionEnded {
        let days = std::env::var("JKB_TRACE_RETAIN_DAYS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(spool::RETAIN_DAYS_DEFAULT);
        let _ = spool::prune(&root, now, days);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jkb_core::trace::fold::{RunRequestSpan, Tokens};
    use jkb_core::trace::status::RunningAgent;

    const NOW: i64 = 1_800_000_000_000;
    const MIN: i64 = 60_000;

    #[test]
    fn since_takes_days_hours_and_minutes_and_refuses_the_rest_without_panicking() {
        assert_eq!(parse_since("7d").unwrap(), 7 * 86_400_000);
        assert_eq!(parse_since("12h").unwrap(), 12 * 3_600_000);
        assert_eq!(parse_since("30m").unwrap(), 30 * 60_000);
        assert_eq!(parse_since("30d").unwrap(), 30 * 86_400_000);
        for bad in [
            "",
            "d",
            "7",
            "7é",
            "é",
            "7x",
            "-1d",
            "0h",
            "31d",
            "9999999999999999d",
            "9223372036854775807m",
            "1.5d",
            " 7d",
        ] {
            assert!(parse_since(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_status_shows_pools_disks_pressure_agents_and_waiting_runs() {
        let build = LiveBuild {
            pid: 4,
            start_ms: NOW - 2 * MIN,
            pool: Some("target-pool-1".into()),
            session: None,
            branch: Some("swarm-task/x".into()),
            script: "test.sh".into(),
        };
        let pool = |name: &str, kb: Option<u64>, held: bool, builds: Vec<LiveBuild>| PoolNow {
            pool: name.into(),
            kb,
            measured_at: None,
            budget_gb: 40,
            held,
            builds,
        };
        let m = Machine {
            in_container: true,
            pools: vec![
                pool("target-pool-1", Some(10 * 1_048_576), true, vec![build]),
                pool("target-pool-2", Some(41 * 1_048_576), false, vec![]),
                pool("target-pool-3", None, true, vec![]),
            ],
            other_builds: vec![],
            host_free_gb: Some(420),
            vm_free_gb: Some(700),
            cpu: Some(Pressure {
                avg10: 12.4,
                avg60: 8.0,
            }),
            io: None,
            loadavg1: Some(3.25),
        };
        let agent = RunningAgent {
            session: "s".into(),
            agent_id: Some("a1".into()),
            agent_type: Some("jkb-implementer".into()),
            task: Some("task:x".into()),
            branch: Some("swarm-task/x".into()),
            started_ms: NOW - 30 * MIN,
            last_active_ms: NOW - 20 * MIN,
            in_call: false,
            tokens: Tokens {
                input: 1_000,
                cache_read: 2_500_000,
                cache_write: 500,
                out: 12_300,
            },
            model_ms: 5 * MIN,
            pool: Some("target-pool-1".into()),
        };
        let s = AgentsNow {
            agents: vec![agent],
            pending: vec![RunRequestSpan {
                id: 9,
                session: "s".into(),
                agent_type: None,
                task: None,
                state: "pending".into(),
                created_ms: NOW - 3 * MIN,
                started_ms: None,
                ended_ms: None,
            }],
            skipped: 0,
        };
        let text = render_status(&m, &s, NOW);
        let want = "\
build pools:
  target-pool-1    10.0 GB of 40 GB  1 build(s)
    test.sh swarm-task/x for 2m00s
  target-pool-2    41.0 GB of 40 GB  idle, over budget: the next idle build cleans it
  target-pool-3       ? GB of 40 GB  held (a build outside the trace)
free disk: host 420 GB, VM 700 GB
pressure: cpu 12% (10s) 8% (60s), io ?; load 3.2
agents running (1):
  jkb-implementer a1  task task:x  pool target-pool-1  up 30m00s  last active 20m00s ago  tokens in 1.5k cached 2.5M out 12.3k  model 5m00s
run requests waiting on the operator (1):
  #9 main agent -  waiting 3m00s
";
        assert_eq!(text, want, "\n{text}");
    }
}
