//! The task-mutate set's commands (tasks S6.2): `task add`/`set`/`edit`/`tag`/`depend`/`undepend`/
//! `place`/`unplace`/`bind`/`claim`/`release`, and `task why`.
//!
//! Each goes through [`Ops`], so through a `LocalBackend` on the host and `jkb serve` from the dev
//! container; the write itself is `jkb_api::tasks`'s, and only what cannot happen on the serving side
//! happens here — reading stdin, asking the terminal, choosing this process's owner id. The renderings
//! are the ones these commands printed before they were ported.

use anyhow::{bail, Context as _, Result};
use jkb_api::tasks::{AddAsk, TagMode};
use jkb_api::{Request, Response};

use super::ops_cli::{unexpected, Ops};
use super::{TaskCmd, TaskReviewCmd, TaskTagCmd};

/// Run one of the task writes [`super::ops_cli::handles`] names.
///
/// # Errors
/// The op's refusal, a local input error, or a verb this module does not handle.
#[allow(clippy::too_many_lines)] // a flat verb dispatcher: one arm per verb, as in `jkb_api`
pub fn run(ops: &Ops<'_>, cmd: TaskCmd) -> Result<()> {
    match cmd {
        // The session verbs served in both modes (tasks S6.4): their git work is done here, their
        // database work through the ops.
        TaskCmd::Start {
            uid,
            branch,
            onto,
            repo,
            owner,
        } => crate::session_cli::start(
            &crate::session_cli::Kb::from_ops(ops),
            &uid,
            crate::session_cli::StartWhere {
                branch,
                onto,
                repo,
                owner,
            },
            ops.json,
        ),
        TaskCmd::Gate {
            cmd: None,
            clear: false,
        } => crate::session_cli::gate(&crate::session_cli::Kb::from_ops(ops), ops.json),
        // On the host the old file store beside the database is listed for the operator
        // (`archive::Stores`); a client of `jkb serve` has none.
        TaskCmd::Work { uid, onto } => {
            let kb = crate::session_cli::Kb::from_ops(ops);
            let stores = crate::archive::Stores::new(kb, ops.db_path);
            crate::session_cli::work(&kb, &stores, &uid, onto.as_deref(), ops.json)
        }
        TaskCmd::Abandon {
            uid,
            force,
            delete_branch,
        } => {
            let kb = crate::session_cli::Kb::from_ops(ops);
            let stores = crate::archive::Stores::new(kb, ops.db_path);
            crate::session_cli::abandon(&kb, &stores, &uid, force, delete_branch, ops.json)
        }
        TaskCmd::Land {
            uid,
            gate,
            no_gate,
            keep_worktree,
            no_review,
            gate_on_host,
            break_lock,
        } => {
            let kb = crate::session_cli::Kb::from_ops(ops);
            let stores = crate::archive::Stores::new(kb, ops.db_path);
            crate::cmd_task_land(
                &kb,
                &stores,
                ops.db,
                uid.as_deref(),
                crate::LandFlags {
                    gate,
                    no_gate,
                    keep_worktree,
                    no_review,
                    gate_on_host,
                    break_lock,
                },
                ops.json,
            )
        }
        TaskCmd::Landed {
            branch,
            onto,
            check,
            head,
        } => crate::cmd_task_landed(
            &crate::session_cli::Kb::from_ops(ops),
            &branch,
            &onto,
            check,
            head.as_deref(),
            ops.json,
        ),
        TaskCmd::Review { cmd } => {
            let kb = crate::session_cli::Kb::from_ops(ops);
            match cmd {
                TaskReviewCmd::File {
                    findings,
                    from,
                    task,
                } => crate::review::file_cmd(&kb, &findings, &from, task, ops.json),
                TaskReviewCmd::Record {
                    branch,
                    sha,
                    findings,
                } => crate::review::record_cmd(&kb, branch, sha, &findings, ops.json),
            }
        }
        TaskCmd::Pr { uid, number } => crate::pr_cli::pr(
            &crate::session_cli::Kb::from_ops(ops),
            &uid,
            number,
            ops.json,
        ),
        TaskCmd::CloseMerged { repo, dry_run } => crate::pr_cli::close_merged(
            &crate::session_cli::Kb::from_ops(ops),
            repo,
            dry_run,
            ops.json,
        ),
        TaskCmd::Reclaim { keep } => {
            crate::doctor::reclaim(&crate::session_cli::Kb::from_ops(ops), &keep, ops.json)
        }
        TaskCmd::Sessions => {
            let kb = crate::session_cli::Kb::from_ops(ops);
            let stores = crate::archive::Stores::new(kb, ops.db_path);
            crate::session_cli::sessions(&kb, &stores, ops.json)
        }
        TaskCmd::Add {
            text,
            body,
            backlog,
            sync,
            managed,
            under,
            home,
        } => add(
            ops,
            &text.join(" "),
            body_arg(body, &mut std::io::stdin())?.as_deref(),
            &AddFlags {
                backlog,
                sync,
                managed,
            },
            under.as_deref(),
            home.as_deref(),
        ),
        TaskCmd::Set {
            uid,
            status,
            priority,
            due,
        } => {
            applied(
                ops,
                Request::TaskSet {
                    uid: uid.clone(),
                    status,
                    priority,
                    due,
                },
            )?;
            report(ops.json, &uid, "updated");
            Ok(())
        }
        TaskCmd::Edit {
            uid,
            text,
            stdin,
            append,
            expected,
            expected_file,
        } => edit(
            ops,
            &uid,
            &text,
            stdin,
            append,
            crate::item_cli::expected_base(expected, expected_file.as_deref())?,
        ),
        TaskCmd::Tag { cmd } => {
            let (uid, facet_value, mode) = match cmd {
                TaskTagCmd::Add { uid, facet_value } => (uid, facet_value, TagMode::Add),
                TaskTagCmd::Set { uid, facet_value } => (uid, facet_value, TagMode::Set),
                TaskTagCmd::Rm { uid, facet_value } => (uid, facet_value, TagMode::Rm),
            };
            applied(
                ops,
                Request::TaskTag {
                    uid: uid.clone(),
                    facet_value,
                    mode,
                },
            )?;
            report(
                ops.json,
                &uid,
                if mode == TagMode::Rm {
                    "untagged"
                } else {
                    "tagged"
                },
            );
            Ok(())
        }
        TaskCmd::Depend { uid, dep } => {
            applied(
                ops,
                Request::TaskDepend {
                    uid: uid.clone(),
                    dep,
                },
            )?;
            report(ops.json, &uid, "depends_on set");
            Ok(())
        }
        TaskCmd::Undepend { uid, dep } => {
            applied(
                ops,
                Request::TaskUndepend {
                    uid: uid.clone(),
                    dep,
                },
            )?;
            report(ops.json, &uid, "depends_on removed");
            Ok(())
        }
        TaskCmd::Place { uid, ns, home } => {
            applied(
                ops,
                Request::TaskPlace {
                    uid: uid.clone(),
                    ns,
                    home,
                },
            )?;
            report(ops.json, &uid, "placed");
            Ok(())
        }
        TaskCmd::Move { uid, under } => {
            let moved = match ops.call(Request::TaskMove {
                uid: uid.clone(),
                under,
            })? {
                Response::TaskMoved { moved } => moved,
                other => return unexpected("task.move", &other),
            };
            if ops.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "uid": uid,
                        "moved": moved.moved,
                        "from": moved.from,
                        "under": moved.under,
                    })
                );
            } else if !moved.moved {
                println!("unchanged: {uid} is already under {}", moved.under);
            } else if let Some(from) = &moved.from {
                println!("moved {uid} from {from} to {}", moved.under);
            } else {
                println!("moved {uid} under {}", moved.under);
            }
            Ok(())
        }
        TaskCmd::Unplace { uid, ns } => {
            let removed = match ops.call(Request::TaskUnplace {
                uid: uid.clone(),
                ns: ns.clone(),
            })? {
                Response::Unplaced { removed } => removed,
                other => return unexpected("task.unplace", &other),
            };
            if ops.json {
                println!("{}", serde_json::json!({ "uid": uid, "removed": removed }));
            } else {
                println!("unplaced {uid} from {ns} ({removed} mirror(s) removed)");
            }
            Ok(())
        }
        TaskCmd::Bind { uid, managed, sync } => {
            let sync = match (managed, sync) {
                (_, Some(uri)) => Some(uri),
                (true, None) => None,
                (false, None) => bail!("pass --managed or --sync <uri>"),
            };
            applied(
                ops,
                Request::TaskBind {
                    uid: uid.clone(),
                    sync,
                },
            )?;
            report(ops.json, &uid, "bound");
            Ok(())
        }
        TaskCmd::Claim { uid, owner } => claim(ops, &uid, owner, true),
        TaskCmd::Release { uid, owner } => claim(ops, &uid, owner, false),
        TaskCmd::Why { uid } => why(ops, &uid),
        TaskCmd::Unplanned { repo } => unplanned(ops, repo),
        TaskCmd::Board {
            repo,
            all_repos,
            plan,
            no_plan,
            step,
            strategy,
            claimed,
            unclaimed,
            settled,
        } => {
            // Outside a repo every repo's tasks are listed, as `jkb design ls` lists designs; an
            // ambient lookup that fails is an error, never a reason to list everything.
            let repo = if all_repos {
                None
            } else {
                match repo {
                    Some(r) => Some(r),
                    None => ops.ambient_repo()?,
                }
            };
            let claimed = match (claimed, unclaimed) {
                (true, _) => Some(jkb_api::tasks::BoardClaimed::Claimed),
                (_, true) => Some(jkb_api::tasks::BoardClaimed::Unclaimed),
                _ => None,
            };
            crate::board_cli::board(
                ops,
                Request::TaskBoard {
                    repo,
                    plan,
                    no_plan,
                    step,
                    strategy,
                    claimed,
                    settled,
                    limit: None,
                },
            )
        }
        _ => bail!("internal: a task subcommand the op set does not handle"),
    }
}

fn applied(ops: &Ops<'_>, request: Request) -> Result<()> {
    let op = request.op();
    match ops.call(request)? {
        Response::Applied {} => Ok(()),
        other => unexpected(op, &other),
    }
}

/// `{"uid","action"}` under `--json`, else `action: uid`.
fn report(json: bool, uid: &str, action: &str) {
    if json {
        println!("{}", serde_json::json!({"uid": uid, "action": action}));
    } else {
        println!("{action}: {uid}");
    }
}

/// `jkb task add`'s binding and backlog flags.
#[allow(clippy::struct_excessive_bools)] // the command's flags, not state
pub(crate) struct AddFlags {
    pub(crate) backlog: bool,
    pub(crate) sync: bool,
    pub(crate) managed: bool,
}

/// `--body`'s text: `-` reads it from `stdin` (for a multi-line note a person types), its trailing
/// whitespace dropped; anything else is the body itself.
fn body_arg(body: Option<String>, stdin: &mut dyn std::io::Read) -> Result<Option<String>> {
    match body.as_deref() {
        Some("-") => {
            let mut buf = String::new();
            stdin
                .read_to_string(&mut buf)
                .context("reading the task body from stdin")?;
            Ok(Some(buf.trim_end().to_owned()))
        }
        _ => Ok(body),
    }
}

/// The hint a too-long title's refusal gets here: how this surface gives a body.
const BODY_HINT: &str =
    "a task title is one short line: give the detail with `--body <text>` (`--body -` reads it \
     from stdin)";

pub(crate) fn add(
    ops: &Ops<'_>,
    text: &str,
    body: Option<&str>,
    flags: &AddFlags,
    under: Option<&str>,
    home: Option<&str>,
) -> Result<()> {
    let ask = |global_backlog: bool| -> Result<Response> {
        ops.call(Request::TaskAdd(AddAsk {
            text: text.to_owned(),
            home: home.map(str::to_owned),
            under: under.map(str::to_owned),
            backlog: flags.backlog,
            global_backlog,
            sync: flags.sync,
            managed: flags.managed,
            cwd: std::env::current_dir()?.to_string_lossy().into_owned(),
            client_home: std::env::var("HOME").unwrap_or_default(),
            body: body.map(str::to_owned),
            ..AddAsk::default()
        }))
        .map_err(|e| {
            // The refusal says the rest goes in the body; this is how to give one here.
            if format!("{e:#}").contains(jkb_core::task::TITLE_REFUSAL) {
                e.context(BODY_HINT)
            } else {
                e
            }
        })
    };
    // The op decides whether `--backlog` needs the user's assent to use the global backlog, once
    // everything else about the request has validated; only the asking happens here.
    let added = match ask(false)? {
        Response::Added { added } => added,
        Response::NeedsGlobalBacklogAssent {} => {
            if !super::confirm_global_backlog()? {
                bail!("--backlog needs an ambient repo; run inside a mounted repo or use `+<ns>`");
            }
            match ask(true)? {
                Response::Added { added } => added,
                other => return unexpected("task.add", &other),
            }
        }
        other => return unexpected("task.add", &other),
    };
    if ops.json {
        println!(
            "{}",
            serde_json::json!({"id": added.id, "uid": added.uid, "home": added.home,
                "binding": added.binding.as_deref().unwrap_or("managed:")})
        );
    } else {
        println!(
            "added task {} (item {}) at {}",
            added.uid, added.id, added.home
        );
        if added.binding.is_some() {
            if ops.remote {
                println!("  synced binding — the host's sync writes it to the file");
            } else {
                println!("  synced binding — run `jkb sync` to write it to the file");
            }
        }
    }
    Ok(())
}

fn edit(
    ops: &Ops<'_>,
    uid: &str,
    text: &[String],
    stdin: bool,
    append: bool,
    expected: Option<String>,
) -> Result<()> {
    let text = if stdin {
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)
            .context("reading task content from stdin")?;
        buf.trim_end().to_owned()
    } else if text.is_empty() {
        bail!("provide new content as arguments, or pass --stdin");
    } else {
        text.join(" ")
    };
    let file_backed = match ops.call(Request::TaskEdit {
        uid: uid.to_owned(),
        text,
        append,
        expected,
    })? {
        Response::Edited { file_backed } => file_backed,
        other => return unexpected("task.edit", &other),
    };
    report(ops.json, uid, if append { "appended" } else { "edited" });
    if file_backed && !ops.json {
        if ops.remote {
            eprintln!("note: this is a file-backed task; the host's sync propagates the edit to its file.");
        } else {
            eprintln!(
                "note: this is a file-backed task; run `jkb sync` to propagate the edit to its file."
            );
        }
    }
    Ok(())
}

fn claim(ops: &Ops<'_>, uid: &str, owner: Option<String>, acquire: bool) -> Result<()> {
    let owner = match owner {
        Some(o) => o,
        None => crate::session_cli::Kb::from_ops(ops).default_owner()?,
    };
    let ok = if acquire {
        match ops.call(Request::TaskClaim {
            uid: uid.to_owned(),
            owner: owner.clone(),
        })? {
            Response::Claimed { claimed } => {
                // A refusal is reported, not raised: the caller asked whether it could have the task,
                // and "no, because …" is an answer. The swarm reads the boolean.
                if let Some(why) = &claimed.refusal {
                    eprintln!("{why}");
                }
                claimed.acquired
            }
            other => return unexpected("task.claim", &other),
        }
    } else {
        match ops.call(Request::TaskRelease {
            uid: uid.to_owned(),
            owner: owner.clone(),
        })? {
            Response::Released { released } => released,
            other => return unexpected("task.release", &other),
        }
    };
    let key = if acquire { "acquired" } else { "released" };
    if ops.json {
        println!(
            "{}",
            serde_json::json!({"uid": uid, "owner": owner, key: ok})
        );
    } else {
        match (acquire, ok) {
            (true, true) => println!("claimed {uid} for {owner} (now in_progress)"),
            // The machine's own sentence has already gone to stderr.
            (true, false) => println!("{uid} was not claimed (see above)"),
            (false, true) => println!("released {uid} (was held by {owner})"),
            (false, false) => println!("{uid} was not claimed by {owner}"),
        }
    }
    Ok(())
}

/// `jkb task unplanned`: the `task.unplanned` read, by repo.
fn unplanned(ops: &Ops<'_>, repo: Option<String>) -> Result<()> {
    let list = match ops.call(Request::TaskUnplanned {
        repo,
        limit: None,
        of: Vec::new(),
    })? {
        Response::Unplanned { list } => list,
        other => return unexpected("task.unplanned", &other),
    };
    if ops.json {
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    if list.count == 0 {
        println!("no unplanned tasks: every open task is under a plan step");
        return Ok(());
    }
    println!("{} unplanned task(s):", list.count);
    for group in &list.repos {
        let name = group.repo.as_deref().unwrap_or("(in no repo)");
        if group.tasks.len() < group.count {
            println!(
                "\n{name} ({}, the first {} listed):",
                group.count,
                group.tasks.len()
            );
        } else {
            println!("\n{name} ({}):", group.count);
        }
        for t in &group.tasks {
            let status = t.task.status.as_deref().unwrap_or("?");
            let ns = t.namespace.as_deref().unwrap_or("-");
            println!("  [{status:^12}] {} — {} ({ns})", t.task.uid, t.task.title);
        }
    }
    println!("\nplan one with `jkb task move <uid> --under <step>`");
    Ok(())
}

fn why(ops: &Ops<'_>, uid: &str) -> Result<()> {
    let entries = match ops.call(Request::TaskWhy {
        uid: uid.to_owned(),
    })? {
        Response::History { entries, .. } => entries,
        other => return unexpected("task.why", &other),
    };
    if ops.json {
        let arr: Vec<_> = entries
            .iter()
            .map(|r| {
                serde_json::json!({
                    "at": r.at,
                    "txn": r.txn,
                    "event": r.event,
                    "from": r.from,
                    "to": r.to,
                    "agent": r.agent,
                    "branch": r.branch,
                    "onto": r.onto,
                    "pr": r.pr,
                    "evidence": r.evidence
                        .as_deref()
                        .and_then(|e| serde_json::from_str::<serde_json::Value>(e).ok()),
                })
            })
            .collect();
        println!("{}", serde_json::json!({"uid": uid, "history": arr}));
        return Ok(());
    }
    if entries.is_empty() {
        // Distinguished from "nothing happened": a task created before this history existed has none.
        println!(
            "no recorded transitions — this task predates the lifecycle history, or has \
                  not moved since"
        );
        return Ok(());
    }
    for r in &entries {
        let from = r.from.as_deref().unwrap_or("?");
        print!("{}  {from} -> {}  {}", r.at, r.to, r.event);
        if let Some(a) = &r.agent {
            print!("  by {a}");
        }
        if let Some(b) = &r.branch {
            print!("  on {b}");
        }
        if let Some(o) = &r.onto {
            print!("  onto {o}");
        }
        if let Some(n) = r.pr {
            print!("  #{n}");
        }
        println!();
        if let Some(e) = &r.evidence {
            // Only the facts that were established are worth printing.
            if let Ok(serde_json::Value::Object(map)) = serde_json::from_str(e) {
                let shown: Vec<String> = map
                    .iter()
                    .filter(|(_, v)| !matches!(v.as_str(), None | Some("unknown")))
                    .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("?")))
                    .collect();
                if !shown.is_empty() {
                    println!("      {}", shown.join(" "));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use jkb_api::LocalBackend;

    use super::super::ops_cli::Ops;
    use crate::Cli;

    /// The one task's content in `db`.
    fn only_content(db: &jkb_core::Db) -> String {
        db.read(|c| {
            Ok(c.query_row(
                "SELECT content FROM items WHERE kind = 'task' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )?)
        })
        .unwrap()
    }

    fn task_add(db: &jkb_core::Db, extra: &[&str]) -> anyhow::Result<()> {
        let backend = LocalBackend::new(db.clone());
        let ops = Ops::new(&backend, false, true, false);
        let mut argv = vec![
            "jkb",
            "task",
            "add",
            "--managed",
            "--home",
            "tasks/repos/t/inbox",
        ];
        argv.extend_from_slice(extra);
        ops.run(Cli::try_parse_from(argv).unwrap().command)
    }

    /// `--body` gives the body at filing time, stored after a blank line.
    #[test]
    fn task_add_takes_a_body() {
        let db = crate::known_repo_t_db();
        task_add(&db, &["t", "--body", "b"]).unwrap();
        assert_eq!(only_content(&db), "t\n\nb");
    }

    /// `--body -` reads it from stdin, its trailing newline dropped; any other value is the body.
    #[test]
    fn body_dash_reads_stdin() {
        let mut stdin = std::io::Cursor::new("b\nsecond line\n");
        assert_eq!(
            super::body_arg(Some("-".to_owned()), &mut stdin)
                .unwrap()
                .as_deref(),
            Some("b\nsecond line")
        );
        let mut unread = std::io::Cursor::new("not read");
        assert_eq!(
            super::body_arg(Some("b".to_owned()), &mut unread)
                .unwrap()
                .as_deref(),
            Some("b")
        );
        assert_eq!(super::body_arg(None, &mut unread).unwrap(), None);
        let db = crate::known_repo_t_db();
        let backend = LocalBackend::new(db.clone());
        let ops = Ops::new(&backend, false, true, false);
        let body = super::body_arg(Some("-".to_owned()), &mut std::io::Cursor::new("b\n")).unwrap();
        let flags = super::AddFlags {
            backlog: false,
            sync: false,
            managed: true,
        };
        super::add(
            &ops,
            "t",
            body.as_deref(),
            &flags,
            None,
            Some("tasks/repos/t/inbox"),
        )
        .unwrap();
        assert_eq!(only_content(&db), "t\n\nb");
    }

    /// An over-long title is refused, and the message names the limit and how to give a body here.
    #[test]
    fn an_over_long_title_names_the_limit_and_body() {
        let db = crate::known_repo_t_db();
        let e = task_add(&db, &[&"x".repeat(73)]).unwrap_err();
        let msg = format!("{e:#}");
        assert!(msg.contains("at most 72 characters"), "{msg}");
        assert!(msg.contains("--body"), "{msg}");
    }
}
