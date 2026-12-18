//! `jkb queue …`: the work queue, as a client of the `queue.*` ops — the same answer on the host and
//! through `jkb serve`, and what Code Factory's Queue tab calls.
//!
//! Execute is not a verb here: the line under each entry names what starts it, `jkb design prompt
//! play <plan>` for a plan and `jkb task work <uid>` for a task.

use anyhow::{bail, Context as _, Result};
use jkb_api::queue::{EntryKind, ProposedEntry, QueueView, Queues, Scope, ViewEntry};
use jkb_api::{Request, Response};

use crate::ops_cli::{unexpected, Ops};
use crate::{QueueCmd, QueueWhich};

/// The queue `which` names: `--repo`, `--global`, else the ambient repo's.
fn scope_of(ops: &Ops<'_>, which: QueueWhich) -> Result<Scope> {
    if which.global {
        return Ok(Scope::Global);
    }
    let repo = match which.repo {
        Some(r) => r,
        None => ops
            .ambient_repo()?
            .context("not inside a mounted repo — name one with --repo, or --global")?,
    };
    Ok(Scope::of(Some(&repo), false)?)
}

/// `(repo, global)`, as a request carries the scope.
fn fields(scope: &Scope) -> (Option<String>, bool) {
    match scope {
        Scope::Repo(r) => (Some(r.clone()), false),
        Scope::Global => (None, true),
    }
}

fn one(ops: &Ops<'_>, op: &str, request: Request) -> Result<QueueView> {
    match ops.call(request)? {
        Response::Queue { queue } => Ok(*queue),
        other => unexpected(op, &other),
    }
}

fn show_one(ops: &Ops<'_>, scope: &Scope) -> Result<QueueView> {
    let (repo, global) = fields(scope);
    one(ops, "queue.show", Request::QueueShow { repo, global })
}

/// `--entry <uid>=<reason>`, split at the first `=`.
fn parse_entry(raw: &str) -> Result<ProposedEntry> {
    let Some((uid, reason)) = raw.split_once('=') else {
        bail!("--entry {raw:?}: write it as <uid>=<reason>");
    };
    let uid = uid.trim();
    if uid.is_empty() {
        bail!("--entry {raw:?} names no uid");
    }
    Ok(ProposedEntry {
        uid: uid.to_owned(),
        reason: reason.trim().to_owned(),
    })
}

/// Run one `jkb queue` subcommand.
///
/// # Errors
/// The op's refusal, a malformed entry, or an answer of the wrong shape.
pub fn run(ops: &Ops<'_>, cmd: QueueCmd) -> Result<()> {
    match cmd {
        QueueCmd::Show { which, all_repos } => {
            if all_repos {
                let queues = match ops.call(Request::QueueShow {
                    repo: None,
                    global: false,
                })? {
                    Response::Queues { queues } => *queues,
                    other => return unexpected("queue.show", &other),
                };
                return print_all(ops, &queues);
            }
            let scope = scope_of(ops, which)?;
            print_view(ops, &show_one(ops, &scope)?)
        }
        QueueCmd::Prompt { which } => {
            let (repo, global) = fields(&scope_of(ops, which)?);
            match ops.call(Request::QueuePrompt { repo, global })? {
                Response::QueuePrompt { prompt } => {
                    if ops.json {
                        println!("{}", serde_json::to_string_pretty(&prompt)?);
                    } else {
                        print!("{prompt}");
                    }
                    Ok(())
                }
                other => unexpected("queue.prompt", &other),
            }
        }
        write => {
            let request = write_request(ops, write)?;
            let op = request.op();
            print_view(ops, &one(ops, op, request)?)
        }
    }
}

/// The entries a proposal names: `--entry`s in order, or a JSON list on stdin.
fn proposed(entries: &[String], stdin: bool) -> Result<Vec<ProposedEntry>> {
    let entries: Vec<ProposedEntry> = if stdin {
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf).context("reading stdin")?;
        serde_json::from_str(&buf)
            .context("stdin is not a JSON list of {\"uid\": …, \"reason\": …} entries")?
    } else {
        entries
            .iter()
            .map(|e| parse_entry(e))
            .collect::<Result<_>>()?
    };
    if entries.is_empty() {
        bail!("name the entries in order: --entry <uid>=<reason>, once per entry (or --stdin)");
    }
    Ok(entries)
}

/// The request one of the writes sends: a proposal (Claude's), or one of the operator's decisions.
fn write_request(ops: &Ops<'_>, cmd: QueueCmd) -> Result<Request> {
    Ok(match cmd {
        QueueCmd::Show { .. } | QueueCmd::Prompt { .. } => {
            bail!("internal: a read is not a queue write")
        }
        QueueCmd::Propose {
            which,
            against,
            entries,
            stdin,
        } => {
            let entries = proposed(&entries, stdin)?;
            let (repo, global) = fields(&scope_of(ops, which)?);
            Request::QueuePropose {
                repo,
                global,
                against,
                entries,
            }
        }
        QueueCmd::Accept { which, proposal } => {
            let (repo, global) = fields(&scope_of(ops, which)?);
            Request::QueueAccept {
                repo,
                global,
                proposal,
            }
        }
        QueueCmd::Reject { which, proposal } => {
            let (repo, global) = fields(&scope_of(ops, which)?);
            Request::QueueReject {
                repo,
                global,
                proposal,
            }
        }
        QueueCmd::Pin {
            uid,
            which,
            expected,
        } => {
            let scope = scope_of(ops, which)?;
            let expected = expected_or_now(ops, &scope, expected)?;
            let (repo, global) = fields(&scope);
            Request::QueuePin {
                repo,
                global,
                uid,
                expected,
            }
        }
        QueueCmd::Unpin {
            uid,
            which,
            expected,
        } => {
            let scope = scope_of(ops, which)?;
            let expected = expected_or_now(ops, &scope, expected)?;
            let (repo, global) = fields(&scope);
            Request::QueueUnpin {
                repo,
                global,
                uid,
                expected,
            }
        }
        QueueCmd::Move {
            uid,
            which,
            to,
            expected,
        } => {
            if to == 0 {
                bail!("--to counts from 1");
            }
            let scope = scope_of(ops, which)?;
            let expected = expected_or_now(ops, &scope, expected)?;
            let (repo, global) = fields(&scope);
            Request::QueueMove {
                repo,
                global,
                uid,
                to: to - 1,
                expected,
            }
        }
    })
}

/// The version a pin or move names: the one given, else the queue's version now — the operator
/// typing the command has just read it.
fn expected_or_now(ops: &Ops<'_>, scope: &Scope, expected: Option<u64>) -> Result<u64> {
    match expected {
        Some(e) => Ok(e),
        None => Ok(show_one(ops, scope)?.seq),
    }
}

fn print_all(ops: &Ops<'_>, queues: &Queues) -> Result<()> {
    if ops.json {
        println!("{}", serde_json::to_string_pretty(queues)?);
        return Ok(());
    }
    print_text(&queues.global);
    for q in &queues.queues {
        println!();
        print_text(q);
    }
    Ok(())
}

fn print_view(ops: &Ops<'_>, v: &QueueView) -> Result<()> {
    if ops.json {
        println!("{}", serde_json::to_string_pretty(v)?);
        return Ok(());
    }
    print_text(v);
    Ok(())
}

/// The mark for what moved since the last accept or move: `↑2`, `↓1`, `new`, or nothing.
fn moved_mark(e: &ViewEntry) -> String {
    if e.unranked {
        return "new".to_owned();
    }
    match e.moved_from {
        Some(from) if from > e.position => format!("↑{}", from - e.position),
        Some(from) if from < e.position => format!("↓{}", e.position - from),
        _ => String::new(),
    }
}

/// What starts an entry's work, as a command: Execute in the app is the same.
fn execute_hint(e: &ViewEntry) -> String {
    match e.kind {
        EntryKind::Plan => format!("jkb design prompt play {}", e.uid),
        EntryKind::Task => format!("jkb task work {}", e.uid),
    }
}

fn print_text(v: &QueueView) {
    let name = v
        .repo
        .as_deref()
        .map_or_else(|| "global (every repo)".to_owned(), str::to_owned);
    let remote = v
        .remote
        .as_deref()
        .map(|r| format!(" ({r})"))
        .unwrap_or_default();
    println!("queue {name}{remote}  version {}", v.seq);
    if v.entries.is_empty() {
        println!("  (no plans or Open work tasks to rank)");
    }
    for e in &v.entries {
        let pin = if e.pinned { "pin" } else { "   " };
        let here = if e.here { "" } else { " (not on this machine)" };
        let repo = if v.global {
            format!("[{}] ", e.repo)
        } else {
            String::new()
        };
        println!(
            "{:>3}. {pin} {:<4} {:<4} {repo}{}{here}",
            e.position + 1,
            moved_mark(e),
            e.kind.as_str(),
            e.title
        );
        let reason = if e.reason.is_empty() {
            "(no reason yet)".to_owned()
        } else {
            e.reason.clone()
        };
        println!("            {reason}");
        println!("            {}  ·  {}", e.uid, execute_hint(e));
    }
    if v.stale {
        let why: Vec<String> = v
            .stale_because
            .iter()
            .map(|r| format!("{} {}", r.title, r.why.as_str()))
            .collect();
        println!(
            "stale: {} — re-rank with `jkb queue prompt`",
            why.join("; ")
        );
    }
    if let Some(p) = &v.proposal {
        println!(
            "proposal {} by {} at {} (against version {}):",
            p.seq, p.by, p.at, p.against
        );
        for r in &p.entries {
            let pin = if r.pinned { " (pinned)" } else { "" };
            println!(
                "  {:>3} ← {:>3}  {}{pin} — {}",
                r.position_proposed + 1,
                r.position_now + 1,
                r.title,
                r.reason
            );
        }
        println!(
            "accept with `jkb queue accept --proposal {}`, or reject with `jkb queue reject \
             --proposal {}`",
            p.seq, p.seq
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_splits_at_its_first_equals_sign() {
        let e = parse_entry("plan:a-1=unblocks b = c").unwrap();
        assert_eq!(e.uid, "plan:a-1");
        assert_eq!(e.reason, "unblocks b = c");
        assert!(parse_entry("plan:a").is_err());
        assert!(parse_entry("=why").is_err());
    }

    #[test]
    fn the_moved_mark_says_direction_and_distance() {
        let mut e = ViewEntry {
            position: 1,
            moved_from: Some(3),
            ..ViewEntry::default()
        };
        assert_eq!(moved_mark(&e), "↑2");
        e.moved_from = Some(0);
        assert_eq!(moved_mark(&e), "↓1");
        e.moved_from = Some(1);
        assert_eq!(moved_mark(&e), "");
        e.unranked = true;
        assert_eq!(moved_mark(&e), "new");
    }
}
