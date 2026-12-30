//! `jkb attest pulse`: the sampler that tells the Work floor whether a live agent's transcript is
//! growing (its signal C), run where the transcripts are.
//!
//! The host daemon cannot see the dev container's transcripts, so this loop runs beside the
//! container's hook machinery. Every [`TICK`] it lists the sessions the registry says are live, finds
//! each one's main transcript (`<projects>/<project>/<session>.jsonl`) and its subagents'
//! (`<session dir>/subagents/agent-<id>.jsonl`, the layout [`super::feed`] reads), and **stats** them:
//! size and modification time are the only things it learns of a file, and the only things that
//! cross to the daemon. No transcript is ever opened. [`Fs`] is the whole of its access to the disk,
//! so a test's fake proves it.
//!
//! It sends `session.pulse` only for a transcript whose growing-or-quiet reading changed, plus one
//! heartbeat per [`HEARTBEAT_MS`] while one keeps growing — on a ten-agent swarm, about ten tiny writes a
//! minute.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use jkb_api::{Backend, Request, Response};
use jkb_core::claude_session::Pulse; // harness-leak: the registry's pulse row, written for this adapter
use jkb_core::work_floor::WORKING_WITHIN_MS;

/// How often the transcripts are stated.
pub const TICK: Duration = Duration::from_secs(15);
/// The most often one growing transcript is reported again with no change of state: inside
/// [`WORKING_WITHIN_MS`] with a tick to spare, so a steadily growing transcript never reads as quiet.
pub const HEARTBEAT_MS: i64 = 60 * 1000;

/// What the sampler may ask of the disk: a directory's entry names and a file's size and
/// modification time. Nothing reads a file's bytes.
pub trait Fs {
    /// The names in `dir`, or none when it cannot be listed.
    fn list(&self, dir: &Path) -> Vec<String>;
    /// `path`'s size in bytes and modification time (Unix ms), when it is a file.
    fn stat(&self, path: &Path) -> Option<(u64, i64)>;
}

/// The real disk.
pub struct RealFs;

impl Fs for RealFs {
    fn list(&self, dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn stat(&self, path: &Path) -> Option<(u64, i64)> {
        let m = std::fs::metadata(path).ok()?;
        if !m.is_file() {
            return None;
        }
        let mtime = m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some((m.len(), i64::try_from(mtime.as_millis()).ok()?))
    }
}

/// An id fit for a path component: what the harness mints is hex and dashes.
fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// One transcript's reading: its session, its subagent (`None` for the main agent's), its size and
/// its modification time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// The session.
    pub session: String,
    /// The subagent, or `None` for the main transcript.
    pub agent_id: Option<String>,
    /// Size in bytes.
    pub size: u64,
    /// Modification time (Unix ms).
    pub mtime_ms: i64,
}

/// Every transcript of `sessions` under the projects directory `projects`, stated.
pub fn read_all(fs: &dyn Fs, projects: &Path, sessions: &[String]) -> Vec<Reading> {
    let mut out = Vec::new();
    let project_dirs: Vec<PathBuf> = fs
        .list(projects)
        .into_iter()
        .map(|p| projects.join(p))
        .collect();
    for session in sessions.iter().filter(|s| safe_id(s)) {
        for dir in &project_dirs {
            let Some((size, mtime_ms)) = fs.stat(&dir.join(format!("{session}.jsonl"))) else {
                continue;
            };
            out.push(Reading {
                session: session.clone(),
                agent_id: None,
                size,
                mtime_ms,
            });
            let subagents = dir.join(session).join("subagents");
            for name in fs.list(&subagents) {
                let Some(id) = name
                    .strip_prefix("agent-")
                    .and_then(|n| n.strip_suffix(".jsonl"))
                    .filter(|id| safe_id(id))
                else {
                    continue;
                };
                if let Some((size, mtime_ms)) = fs.stat(&subagents.join(&name)) {
                    out.push(Reading {
                        session: session.clone(),
                        agent_id: Some(id.to_owned()),
                        size,
                        mtime_ms,
                    });
                }
            }
            break;
        }
    }
    out
}

/// What the sampler last sent of one transcript.
#[derive(Debug, Clone, Copy)]
struct Sent {
    size: u64,
    mtime_ms: i64,
    growing: bool,
    at_ms: i64,
}

/// The sampler's memory: what it last sent of each transcript, so it sends only changes.
#[derive(Debug, Default)]
pub struct Sampler {
    sent: HashMap<(String, Option<String>), Sent>,
}

impl Sampler {
    /// The pulses to send for `readings` at `now`: each transcript first seen, each whose growing
    /// state changed (it grew within [`WORKING_WITHIN_MS`], or stopped), and each still growing whose
    /// last report is [`HEARTBEAT_MS`] old. A transcript no longer read (its session ended) is
    /// forgotten. Call [`Self::sent`] once they were stored.
    #[must_use]
    pub fn due(&self, readings: &[Reading], now: i64) -> Vec<Pulse> {
        readings
            .iter()
            .filter(|r| {
                let growing = now.saturating_sub(r.mtime_ms) < WORKING_WITHIN_MS;
                match self.sent.get(&(r.session.clone(), r.agent_id.clone())) {
                    None => true,
                    Some(s) => {
                        s.growing != growing
                            || (growing
                                && (s.size, s.mtime_ms) != (r.size, r.mtime_ms)
                                && now.saturating_sub(s.at_ms) >= HEARTBEAT_MS)
                    }
                }
            })
            .map(|r| Pulse {
                session: r.session.clone(),
                agent_id: r.agent_id.clone(),
                size: r.size,
                mtime_ms: r.mtime_ms,
            })
            .collect()
    }

    /// Record that `pulses` were stored at `now`, and forget every transcript not in `readings`.
    pub fn sent(&mut self, readings: &[Reading], pulses: &[Pulse], now: i64) {
        self.sent.retain(|k, _| {
            readings
                .iter()
                .any(|r| r.session == k.0 && r.agent_id == k.1)
        });
        for p in pulses {
            self.sent.insert(
                (p.session.clone(), p.agent_id.clone()),
                Sent {
                    size: p.size,
                    mtime_ms: p.mtime_ms,
                    growing: now.saturating_sub(p.mtime_ms) < WORKING_WITHIN_MS,
                    at_ms: now,
                },
            );
        }
    }
}

/// The sessions the registry says are live, every page.
fn live_sessions(backend: &dyn Backend) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut after = None;
    loop {
        match backend
            .call(Request::SessionList { all: false, after })
            .map_err(|e| anyhow::anyhow!("session.list: {}", e.message))?
        {
            Response::ClaudeSessions { sessions, next } => {
                out.extend(
                    sessions
                        .into_iter()
                        .filter(|s| s.ended_at.is_none())
                        .map(|s| s.session),
                );
                match next {
                    Some(n) => after = Some(n),
                    None => return Ok(out),
                }
            }
            other => anyhow::bail!("session.list answered {other:?}"),
        }
    }
}

/// The harness's projects directory: `$CLAUDE_CONFIG_DIR/projects`, else `~/.claude/projects`.
fn projects_dir() -> Result<PathBuf> {
    if let Some(base) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|b| !b.is_empty()) {
        return Ok(PathBuf::from(base).join("projects"));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".claude").join("projects"))
}

/// One sample: read, send what is due, remember it. Answers how many pulses were stored.
///
/// # Errors
/// The registry or the daemon refusing; the sampler then remembers nothing, so the next tick
/// sends the same again.
pub fn tick(
    backend: &dyn Backend,
    fs: &dyn Fs,
    projects: &Path,
    sampler: &mut Sampler,
    now: i64,
) -> Result<usize> {
    let sessions = live_sessions(backend)?;
    let readings = read_all(fs, projects, &sessions);
    let due = sampler.due(&readings, now);
    let stored = if due.is_empty() {
        0
    } else {
        for chunk in due.chunks(jkb_core::claude_session::MAX_PULSES) {
            match backend
                .call(Request::SessionPulse {
                    pulses: chunk.to_vec(),
                })
                .map_err(|e| anyhow::anyhow!("session.pulse: {}", e.message))?
            {
                Response::Pulsed { .. } => {}
                other => anyhow::bail!("session.pulse answered {other:?}"),
            }
        }
        due.len()
    };
    sampler.sent(&readings, &due, now);
    Ok(stored)
}

/// `jkb attest pulse [--once]`: sample until killed (or once), against `jkb serve`, with the
/// container credential.
///
/// # Errors
/// The daemon client cannot be built, or — with `once` — the sample failed. A failing tick of the
/// loop is logged and retried at the next.
pub fn run_cli(once: bool) -> Result<()> {
    let backend = crate::remote::client(
        &crate::remote::daemon_url(),
        crate::remote::Purpose::Forwarder,
    )
    .map_err(|e| anyhow::anyhow!("building the daemon client: {}", e.message))?;
    let projects = projects_dir()?;
    let mut sampler = Sampler::default();
    let mut err = std::io::stderr();
    loop {
        match tick(
            &backend,
            &RealFs,
            &projects,
            &mut sampler,
            jkb_core::mq::now_ms(),
        ) {
            Ok(_) if once => return Ok(()),
            Ok(_) => {}
            Err(e) if once => return Err(e),
            Err(e) => {
                let _ = writeln!(err, "jkb attest pulse: {e:#}");
            }
        }
        std::thread::sleep(TICK);
    }
}

#[cfg(test)]
mod tests;
