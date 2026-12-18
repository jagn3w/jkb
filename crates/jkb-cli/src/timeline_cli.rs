//! `jkb timeline …`: the lifecycle timeline the Executions tab draws, as a client of the
//! `timeline.*` ops — the same answer on the host and through `jkb serve`.

use anyhow::Result;
use jkb_api::{Request, Response};
use std::path::Path;

use jkb_core::timeline::{Event, SessionCard, SessionHint, SessionSummary};

use crate::ops_cli::{unexpected, Ops};
use crate::TimelineCmd;

/// Run one `jkb timeline` subcommand.
///
/// # Errors
/// The op's refusal, or an answer of the wrong shape.
pub fn run(ops: &Ops<'_>, cmd: TimelineCmd) -> Result<()> {
    match cmd {
        TimelineCmd::Sessions => sessions(ops),
        TimelineCmd::Session { session, after } => session_of(ops, session, after),
        TimelineCmd::Task { uid, after } => task(ops, uid, after),
        TimelineCmd::Plan { uid } => plan(ops, uid),
        TimelineCmd::Summary { sessions } => summary(ops, sessions),
        TimelineCmd::Rename { session, name } => rename(ops, session, &name.join(" ")),
    }
}

/// `jkb timeline rename`: `session.rename`, then what the session is now called.
fn rename(ops: &Ops<'_>, session: String, name: &str) -> Result<()> {
    match ops.call(Request::SessionRename {
        session: session.clone(),
        name: name.to_owned(),
    })? {
        Response::Applied {} => {}
        other => return unexpected("session.rename", &other),
    }
    let card = summaries(
        ops,
        vec![SessionHint {
            session,
            ..SessionHint::default()
        }],
    )?;
    if ops.json {
        return print_json(&card.first().map(|c| &c.name));
    }
    if let Some(c) = card.first() {
        println!("{}", c.name.label(when));
    }
    Ok(())
}

fn print_json(value: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// A Unix-ms time as `YYYY-MM-DD HH:MM:SSZ`.
fn when(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (y, m, d) = crate::archive::civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02}Z",
        h = rem / 3600,
        mi = (rem % 3600) / 60,
        s = rem % 60
    )
}

/// A duration in Unix ms, coarsely: `45s`, `12m`, `3h05m`, `2d04h`.
fn span(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86_400 => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
        _ => format!("{}d{:02}h", s / 86_400, (s % 86_400) / 3600),
    }
}

fn summary_line(s: &SessionSummary) -> String {
    let last = s.last_event_ms.map_or_else(|| "no events".to_owned(), when);
    let stalled = match (s.stalled, s.stalled_for_ms) {
        (true, Some(q)) => format!("  STALLED {}", span(q)),
        (true, None) => "  STALLED".to_owned(),
        _ => String::new(),
    };
    format!(
        "{}  [{}]  claims {}  last {last}{stalled}",
        s.session, s.state, s.claims
    )
}

fn event_line(e: &Event) -> String {
    let mut parts = vec![format!(
        "{}  {:<8} {}",
        when(e.at_ms),
        e.source.as_str(),
        e.event
    )];
    match (&e.from, &e.to) {
        (Some(f), Some(t)) => parts.push(format!("{f} -> {t}")),
        (None, Some(t)) => parts.push(format!("-> {t}")),
        _ => {}
    }
    parts.extend(e.task.clone());
    if let Some(actor) = &e.actor {
        parts.push(match &e.role {
            Some(role) => format!("by {actor} ({role})"),
            None => format!("by {actor}"),
        });
    }
    if let Some(detail) = &e.detail {
        parts.push(format!("[{detail}]"));
    }
    parts.join("  ")
}

fn more(next: Option<&String>) {
    if let Some(next) = next {
        println!("… more: --after {next}");
    }
}

fn sessions(ops: &Ops<'_>) -> Result<()> {
    let overview = match ops.call(Request::TimelineSessions {})? {
        Response::TimelineSessions { overview } => overview,
        other => return unexpected("timeline.sessions", &other),
    };
    if ops.json {
        return print_json(&overview);
    }
    if overview.sessions.is_empty() {
        println!("(no live sessions and no session holds a claim)");
    }
    for s in &overview.sessions {
        println!("{}", summary_line(s));
        if let Some(cwd) = &s.cwd {
            println!("    {cwd}");
        }
    }
    if !overview.unattributed.is_empty() {
        println!();
        println!("unattributed holders:");
        for h in &overview.unattributed {
            let since = h
                .claimed_at_ms
                .map_or_else(String::new, |at| format!("  since {}", when(at)));
            println!("  {}  {}  by {}{since}", h.uid, h.title, h.owner);
        }
    }
    Ok(())
}

fn session_of(ops: &Ops<'_>, session: String, after: Option<String>) -> Result<()> {
    let timeline = match ops.call(Request::TimelineSession {
        session,
        after,
        before: None,
        newest: false,
        limit: None,
    })? {
        Response::TimelineSession { timeline } => timeline,
        other => return unexpected("timeline.session", &other),
    };
    if ops.json {
        return print_json(&timeline);
    }
    println!("{}", summary_line(&timeline.summary));
    for t in &timeline.tasks {
        let held = if t.holds_claim { "holds" } else { "     " };
        let agents = if t.bound_agents.is_empty() {
            String::new()
        } else {
            format!("  agents {}", t.bound_agents.join(", "))
        };
        println!(
            "  {held}  {}  [{}]  {}{agents}",
            t.uid,
            t.status.as_deref().unwrap_or("-"),
            t.title
        );
    }
    println!();
    for e in &timeline.events {
        println!("{}", event_line(e));
    }
    more(timeline.next.as_ref());
    Ok(())
}

fn task(ops: &Ops<'_>, uid: String, after: Option<String>) -> Result<()> {
    let view = match ops.call(Request::TimelineTask { uid, after })? {
        Response::TimelineTask { task } => task,
        other => return unexpected("timeline.task", &other),
    };
    if ops.json {
        return print_json(&view);
    }
    let t = &view.timeline;
    println!(
        "{}  [{}]  {}",
        t.uid,
        t.status.as_deref().unwrap_or("-"),
        t.title
    );
    println!(
        "  strategy {} ({}), phase {}",
        t.strategy.as_deref().unwrap_or(&view.graph.strategy),
        view.graph.graph,
        view.graph.phase.as_deref().unwrap_or("-")
    );
    if let Some(c) = &t.claim {
        let since = c
            .claimed_at_ms
            .map_or_else(String::new, |at| format!(" since {}", when(at)));
        println!("  held by {}{since}", c.owner);
    }
    if t.landing.state != "none" {
        println!(
            "  {} {} -> {}{}",
            t.landing.state,
            t.landing.branch.as_deref().unwrap_or("-"),
            t.landing.onto.as_deref().unwrap_or("-"),
            t.landing
                .pr
                .map_or_else(String::new, |p| format!("  PR #{p}"))
        );
    }
    for v in &t.visited {
        println!("  took {} --{}--> {}  x{}", v.from, v.event, v.to, v.count);
    }
    println!();
    for e in &t.events {
        println!("{}", event_line(e));
    }
    more(t.next.as_ref());
    Ok(())
}

fn plan(ops: &Ops<'_>, uid: String) -> Result<()> {
    let plan = match ops.call(Request::TimelinePlan { uid })? {
        Response::TimelinePlan { plan } => plan,
        other => return unexpected("timeline.plan", &other),
    };
    if ops.json {
        return print_json(&plan);
    }
    println!("{}  {}  ({} tasks)", plan.uid, plan.title, plan.tasks);
    println!("  when                   open  in-progress  done  cancelled");
    for p in &plan.points {
        println!(
            "  {}  {:>4}  {:>11}  {:>4}  {:>9}",
            when(p.at_ms),
            p.open,
            p.in_progress,
            p.done,
            p.cancelled
        );
    }
    Ok(())
}

fn summaries(ops: &Ops<'_>, sessions: Vec<SessionHint>) -> Result<Vec<SessionCard>> {
    match ops.call(Request::SessionSummary { sessions })? {
        Response::SessionSummaries { sessions } => Ok(sessions),
        other => unexpected("session.summary", &other),
    }
}

/// What a session's checkout says, when its directory is on this machine: its branch and repo key
/// (the main checkout's directory name, what `jkb task work` tags `repo=` with). Read with jkb's own
/// git; a directory git cannot read says nothing.
fn read_checkout(cwd: &str) -> (Option<String>, Option<String>) {
    let dir = Path::new(cwd);
    if !dir.is_dir() {
        return (None, None);
    }
    let branch = crate::gitrepo::current_branch(dir).ok().flatten();
    let repo = crate::gitrepo::main_root(dir)
        .ok()
        .flatten()
        .and_then(|root| crate::gitrepo::key(&root).ok().flatten());
    (branch, repo)
}

/// `jkb timeline summary`: asked once to learn each session's directory, then again with what each
/// checkout on this machine says — the op never reads a checkout, so its caller does.
fn summary(ops: &Ops<'_>, sessions: Vec<String>) -> Result<()> {
    let hints = |ids: Vec<String>| -> Vec<SessionHint> {
        ids.into_iter()
            .map(|session| SessionHint {
                session,
                ..SessionHint::default()
            })
            .collect()
    };
    let mut cards = summaries(ops, hints(sessions))?;
    let read: Vec<SessionHint> = cards
        .iter()
        .map(|c| {
            let (branch, repo) = c.summary.cwd.as_deref().map_or((None, None), read_checkout);
            SessionHint {
                session: c.summary.session.clone(),
                branch,
                repo,
            }
        })
        .collect();
    if read.iter().any(|h| h.branch.is_some() || h.repo.is_some()) {
        cards = summaries(ops, read)?;
    }
    if ops.json {
        return print_json(&cards);
    }
    if cards.is_empty() {
        println!("(no live sessions)");
    }
    for c in &cards {
        print_card(c);
    }
    Ok(())
}

fn print_card(c: &SessionCard) {
    println!("{}", c.name.label(when));
    println!("  {}", summary_line(&c.summary));
    if let Some(b) = &c.branch {
        println!("  branch {b}");
    }
    if let Some(p) = &c.prompt {
        println!("  prompt {p}");
    }
    for h in &c.holds {
        let how = if h.claimed { "holds" } else { "bound" };
        println!(
            "  {how}  {} — {}  [{} / {}]",
            h.uid,
            h.title,
            h.status.as_deref().unwrap_or("-"),
            h.phase.as_deref().unwrap_or("-")
        );
        match (&h.strategy, &h.unreadable) {
            (Some(s), _) => {
                let pinned = if s.pinned { "" } else { ", not pinned yet" };
                println!("      strategy {}{pinned}: {}", s.name, s.describe);
                println!("      phases {}", s.phases.join(" → "));
                for t in &s.toggles {
                    println!("      {}: {}", t.label, t.roles.join(", "));
                }
                println!(
                    "      systemic review after {} rounds of must-fixes in one {}",
                    s.repeated_rounds, s.repeated_scope
                );
            }
            (None, Some(why)) => println!("      strategy unreadable: {why}"),
            (None, None) => {}
        }
    }
    for a in &c.agents {
        let who = match (&a.agent_id, &a.agent_type) {
            (None, _) => "main agent".to_owned(),
            (Some(id), Some(t)) => format!("{t}@{id}"),
            (Some(id), None) => format!("untyped@{id}"),
        };
        let role = match (&a.role, a.role_from.as_str()) {
            (Some(r), "credential") => format!(
                "{r} (credential{})",
                a.grant.map_or_else(String::new, |g| format!(" grant:{g}"))
            ),
            (Some(r), "container_default") => format!(
                "{r} (assumed: the container credential{}, no tool call in flight)",
                a.grant.map_or_else(String::new, |g| format!(" grant:{g}"))
            ),
            (Some(r), from) => format!("{r} ({from})"),
            (None, _) => "no role".to_owned(),
        };
        let task = a
            .task
            .as_deref()
            .map_or_else(String::new, |t| format!("  bound to {t}"));
        let last = a
            .last_event_ms
            .map_or_else(String::new, |at| format!("  last {}", when(at)));
        let live = if a.live { "  [in a tool call]" } else { "" };
        println!("  agent {who}: {role}{task}{last}{live}");
    }
}

#[cfg(test)]
mod tests {
    use super::{span, when};

    #[test]
    fn times_print_as_utc_and_durations_coarsely() {
        assert_eq!(when(0), "1970-01-01 00:00:00Z");
        assert_eq!(when(1_800_000_000_000), "2027-01-15 08:00:00Z");
        assert_eq!(span(45_000), "45s");
        assert_eq!(span(31 * 60_000), "31m");
        assert_eq!(span(3_900_000), "1h05m");
        assert_eq!(span(2 * 86_400_000 + 4 * 3_600_000), "2d04h");
    }
}
