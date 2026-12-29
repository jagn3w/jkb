//! The coordinator's view, the part jkb's tables and the spool hold: the agents running now — their
//! type, task, start, last activity, tokens and model time so far — and the run requests waiting on
//! the operator's Run. The machine's part (build pools, disks, pressure) is read where the builds
//! run, by the caller.
//!
//! **Running** is the session registry's (a live process) and, for a subagent, the attest hook's:
//! active since its latest end (`claude_subagent_activity` against `claude_subagent_ends`). **Last
//! activity** is the newest of what each source saw: a tool call in flight now, the newest spool
//! record the feed folded, the hook's own activity mark, and the newest build its session ran.

use std::collections::HashMap;

use jkb_types::trace::{Body, Record};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::fold::{self, RunFilter, RunRequestSpan, Tokens};
use crate::claude_session;
use crate::timeline::LiveAgent;
use crate::Result;

/// An agent running now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningAgent {
    /// Its session.
    pub session: String,
    /// The subagent; `None` for the main agent.
    pub agent_id: Option<String>,
    /// Its type.
    pub agent_type: Option<String>,
    /// The task it is bound to.
    pub task: Option<String>,
    /// That task's `branch:` tag.
    pub branch: Option<String>,
    /// When it started (Unix ms).
    pub started_ms: i64,
    /// Its newest activity any source saw (Unix ms).
    pub last_active_ms: i64,
    /// Whether it is in a tool call jkb's attestation saw now.
    pub in_call: bool,
    /// Tokens of the turns the feed has folded so far.
    pub tokens: Tokens,
    /// Model time of those turns (ms).
    pub model_ms: i64,
    /// The build pool of its newest build, where one is known.
    pub pool: Option<String>,
}

/// The coordinator's view, from jkb's tables and the spool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentsNow {
    /// Running agents, longest-running first.
    pub agents: Vec<RunningAgent>,
    /// Run requests pending the operator's Run, oldest first.
    pub pending: Vec<RunRequestSpan>,
    /// Spool lines that could not be read.
    pub skipped: u64,
}

fn bound_tasks(conn: &Connection) -> Result<HashMap<(String, String), String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT b.session, b.agent_id, i.uid FROM agent_bindings b JOIN items i ON i.id = b.item_id",
    )?;
    let rows = stmt
        .query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(rows)
}

fn branch_of(conn: &Connection, uid: &str) -> Result<Option<String>> {
    let Some(id) = crate::item::id_for_uid(conn, uid)? else {
        return Ok(None);
    };
    Ok(crate::tag::applications(conn, id)?
        .into_iter()
        .find(|(f, _)| f == "branch")
        .map(|(_, v)| v))
}

/// One running agent before it is joined: session, subagent, type, started, last active (Unix ms).
type AgentKeyRow = (String, Option<String>, Option<String>, i64, i64);

/// The agents running at `now` and the pending run requests. `live` is who is in a tool call now
/// (the daemon's tickets); `records` the spool since the oldest running agent started.
///
/// # Errors
/// A database error.
#[allow(clippy::too_many_lines)] // the agents from three sources, joined to one row each
pub fn agents_now(
    conn: &Connection,
    records: &[Record],
    skipped: u64,
    live: &[LiveAgent],
    now: i64,
) -> Result<AgentsNow> {
    let mut sessions: HashMap<String, i64> = HashMap::new();
    for row in claude_session::list(conn, false, None)?.rows {
        let start = row
            .process_started_at
            .or(row.started_at)
            .unwrap_or(row.seen_at);
        let e = sessions.entry(row.session).or_insert(start);
        *e = (*e).min(start);
    }
    let tasks = bound_tasks(conn)?;
    let mut keys: Vec<AgentKeyRow> = Vec::new();
    let mut ids: Vec<&String> = sessions.keys().collect();
    ids.sort();
    for s in ids {
        let started = sessions[s];
        keys.push((s.clone(), None, None, started, started));
        let ends = claude_session::subagent_ends(conn, s)?;
        let mut subs: Vec<(String, claude_session::SubagentActivity)> =
            claude_session::subagent_activity(conn, s)?
                .into_iter()
                .collect();
        subs.sort_by(|a, b| a.0.cmp(&b.0));
        for (agent, act) in subs {
            if ends.get(&agent).is_some_and(|e| *e >= act.last_active) {
                continue;
            }
            keys.push((
                s.clone(),
                Some(agent),
                act.agent_type,
                act.started_at,
                act.last_active,
            ));
        }
    }
    let mut out = Vec::new();
    for (session, agent_id, agent_type, started_ms, mark) in keys {
        let mut a = RunningAgent {
            task: agent_id
                .as_ref()
                .and_then(|id| tasks.get(&(session.clone(), id.clone())).cloned()),
            branch: None,
            agent_type,
            started_ms,
            last_active_ms: mark,
            in_call: live
                .iter()
                .any(|l| l.session == session && l.agent_id == agent_id),
            tokens: Tokens::default(),
            model_ms: 0,
            pool: None,
            session,
            agent_id,
        };
        if let Some(t) = &a.task {
            a.branch = branch_of(conn, t)?;
        }
        let mut newest_build = i64::MIN;
        for r in records {
            let same_session = r.common.session.as_deref() == Some(a.session.as_str());
            if !same_session {
                continue;
            }
            match &r.body {
                Body::Proc(p) if r.common.start_ms >= a.started_ms => {
                    // A build of this session on this agent's branch (or the main agent's, when
                    // no branch is known) is its newest activity and names its pool.
                    let mine = match (&a.branch, &p.branch) {
                        (Some(b), Some(pb)) => b == pb,
                        (None, _) => a.agent_id.is_none(),
                        (Some(_), None) => false,
                    };
                    if mine && r.end_or_start() >= newest_build {
                        newest_build = r.end_or_start();
                        a.pool.clone_from(&p.target_pool);
                        a.last_active_ms = a.last_active_ms.max(newest_build);
                    }
                }
                _ if r.common.agent_id != a.agent_id => {}
                Body::Turn(t) => {
                    a.tokens.input += t.input;
                    a.tokens.cache_read += t.cache_read;
                    a.tokens.cache_write += t.cache_write;
                    a.tokens.out += t.out;
                    a.model_ms += (r.end_or_start() - r.common.start_ms).max(0);
                    a.last_active_ms = a.last_active_ms.max(r.end_or_start());
                }
                Body::Tool(_) | Body::Prompt(_) | Body::Agent(_) => {
                    a.last_active_ms = a.last_active_ms.max(r.end_or_start());
                }
                _ => {}
            }
        }
        if a.in_call {
            a.last_active_ms = now;
        }
        a.last_active_ms = a.last_active_ms.min(now);
        out.push(a);
    }
    out.sort_by(|x, y| {
        (x.started_ms, &x.session, &x.agent_id).cmp(&(y.started_ms, &y.session, &y.agent_id))
    });
    Ok(AgentsNow {
        agents: out,
        pending: fold::run_requests(conn, RunFilter::Pending)?,
        skipped,
    })
}
