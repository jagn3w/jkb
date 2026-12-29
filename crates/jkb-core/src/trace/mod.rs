//! Agent tracing, the read side: where every agent's wall time goes.
//!
//! Two producers append neutral records ([`jkb_types::trace`]) to an NDJSON spool under
//! `~/.jkb/logs/trace/`: a harness's activity feed (model turns, tool calls, prompts, agent runs) and
//! the dev scripts (build processes, gate steps and test binaries, pool samples, waits). This module
//! folds that spool and jkb's own tables (transitions, bindings, run requests, the session registry)
//! into traces at read time. It owns no table, like `timeline.rs`, and it is harness-neutral: it
//! names no harness and knows no harness's log format, which is the adapter's.
//!
//! - [`spool`]: reading (bounded and strict: the spool is agent-writable), writing and pruning.
//! - [`fold`]: attribution of builds to tool calls, agents, the wall-time partition, and the task
//!   and session traces.
//! - [`report`]: the report answering where the time went.
//! - [`status`]: the coordinator's view of the agents running now.

pub mod fold;
pub mod report;
pub mod spool;
pub mod status;

#[cfg(test)]
mod tests;

use std::fmt::Write as _;

use jkb_types::trace::Body;

pub use fold::{AgentTrace, Breakdown, ProcNode, Trace};
pub use report::{human_ms, Report};

/// Tool calls shorter than this, with no build under them, are counted rather than listed in a
/// waterfall.
const LIST_TOOLS_FROM_MS: i64 = 10_000;

fn proc_line(out: &mut String, n: &ProcNode, depth: usize) {
    let indent = "  ".repeat(depth);
    let r = &n.record;
    if let Body::Proc(p) = &r.body {
        let pkgs = if p.packages.is_empty() {
            if p.workspace {
                "workspace".to_owned()
            } else {
                String::new()
            }
        } else {
            p.packages.join(",")
        };
        let _ = writeln!(
            out,
            "{indent}{} {} {} {} {} {}{}",
            p.script,
            p.cmd,
            pkgs,
            p.target_pool.as_deref().unwrap_or("-"),
            report::bucket(p),
            human_ms(r.end_or_start() - r.common.start_ms),
            if p.exit == 0 {
                String::new()
            } else {
                format!(" exit {}", p.exit)
            }
        );
    }
    for s in &n.steps {
        if let Body::Step(st) = &s.body {
            let _ = writeln!(
                out,
                "{indent}  {} {}{}",
                st.name,
                human_ms(s.end_or_start() - s.common.start_ms),
                match (st.passed, st.failed) {
                    (Some(p), Some(f)) if f > 0 => format!(" ({p} passed, {f} failed)"),
                    (Some(p), _) => format!(" ({p} passed)"),
                    _ => st
                        .exit
                        .filter(|e| *e != 0)
                        .map_or(String::new(), |e| format!(" exit {e}")),
                }
            );
        }
    }
    for c in &n.children {
        proc_line(out, c, depth + 1);
    }
}

fn breakdown_line(b: &Breakdown) -> String {
    let mut s = String::new();
    for (name, ms) in b.parts() {
        if ms > 0 {
            let _ = write!(s, " {name} {}", human_ms(ms));
        }
    }
    s
}

/// A trace as an indented waterfall: phases, then each agent with its time split and its tool
/// calls and builds, then run requests, then what could not be attributed.
#[must_use]
#[allow(clippy::too_many_lines)] // one waterfall: phases, agents, their tools and builds, run requests
pub fn render(t: &Trace, now: i64) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}{}",
        t.subject,
        t.title
            .as_ref()
            .map_or(String::new(), |x| format!(" — {x}"))
    );
    if !t.phases.is_empty() {
        out.push_str("phases:");
        for p in &t.phases {
            let _ = write!(
                out,
                " {} {}",
                p.phase,
                human_ms(p.end_ms.unwrap_or(now) - p.start_ms)
            );
        }
        out.push('\n');
    }
    if t.agents.is_empty() {
        out.push_str("no agent activity recorded\n");
    }
    for a in &t.agents {
        let who = match &a.agent_id {
            None => format!("main agent of {}", a.session),
            Some(id) => format!(
                "{} {id} (session {})",
                a.agent_type.as_deref().unwrap_or("subagent"),
                a.session
            ),
        };
        let _ = writeln!(
            out,
            "{who}: {}{}{}",
            human_ms(a.breakdown.wall_ms),
            if a.ended { "" } else { " (no end recorded)" },
            breakdown_line(&a.breakdown)
        );
        let _ = writeln!(
            out,
            "  {} turn(s): tokens in {} cache-read {} cache-write {} out {}",
            a.turns.len(),
            a.tokens.input,
            a.tokens.cache_read,
            a.tokens.cache_write,
            a.tokens.out
        );
        let mut quiet = 0;
        for tool in &a.tools {
            let r = &tool.record;
            let d = r.end_or_start() - r.common.start_ms;
            if tool.procs.is_empty() && d < LIST_TOOLS_FROM_MS {
                quiet += 1;
                continue;
            }
            if let Body::Tool(tc) = &r.body {
                let _ = writeln!(
                    out,
                    "  +{} {} {} {}{}",
                    human_ms(r.common.start_ms - a.start_ms),
                    tc.tool,
                    tc.command_kind.as_deref().unwrap_or(""),
                    human_ms(d),
                    if tc.error { " error" } else { "" }
                );
            }
            for p in &tool.procs {
                proc_line(&mut out, p, 2);
            }
        }
        if quiet > 0 {
            let _ = writeln!(out, "  and {quiet} shorter tool call(s)");
        }
    }
    for (r, procs) in &t.run_requests {
        let _ = writeln!(
            out,
            "run request #{} ({}, {}): waited {} for the operator's Run{}",
            r.id,
            r.agent_type.as_deref().unwrap_or("main agent"),
            r.state,
            human_ms(r.wait_ms(now)),
            match (r.started_ms, r.ended_ms) {
                (Some(s), Some(e)) => format!(", ran {}", human_ms(e - s)),
                (Some(s), None) => format!(", running {}", human_ms(now - s)),
                _ => String::new(),
            }
        );
        for p in procs {
            proc_line(&mut out, p, 1);
        }
    }
    if !t.unattributed.is_empty() {
        let _ = writeln!(out, "unattributed builds ({}):", t.unattributed.len());
        for p in &t.unattributed {
            proc_line(&mut out, p, 1);
        }
    }
    if t.skipped > 0 {
        let _ = writeln!(out, "{} unreadable spool line(s)", t.skipped);
    }
    out
}
