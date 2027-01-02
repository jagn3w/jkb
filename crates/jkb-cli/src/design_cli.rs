//! `jkb design …` (design D53.4–5) as a client of the `design.*` ops: the same answer on the host and
//! through `jkb serve`, and what the Code Factory app calls for the same work.
//!
//! The edit loop an agent runs is `jkb design cat <uid>` — the text with span markers and a version
//! token — then `jkb design edit <uid> --base <token> --find <quote> --replace <text>`, the quote
//! copied from what `cat` printed. The edit is resolved in the version the token names and merged
//! over anything written since.

use anyhow::{bail, Context as _, Result};
use jkb_api::designs::plans::{Plan, PlanTask};
use jkb_api::designs::{DesignDoc, EditAsk, PromptAsk, Settled, Span, Thread, Written};
use jkb_api::{Request, Response};

use crate::ops_cli::{unexpected, Ops};
use crate::{DesignCmd, DesignPlanCmd, DesignPromptCmd, DesignThreadCmd};

/// The text `value` names: itself, or stdin for `-`, less one trailing newline
/// ([`without_final_newline`]).
fn text_arg(value: String) -> Result<String> {
    if value != "-" {
        return Ok(value);
    }
    let mut buf = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf).context("reading stdin")?;
    Ok(without_final_newline(buf))
}

/// `text` without exactly one trailing newline (`\n` or `\r\n`), never more. A heredoc or `echo`
/// ends what it writes with a newline the operator did not type as text, so keeping it put a blank
/// line after every inserted passage; a second newline is one they did type, and stays.
fn without_final_newline(mut text: String) -> String {
    if text.ends_with("\r\n") {
        text.truncate(text.len() - 2);
    } else if text.ends_with('\n') {
        text.truncate(text.len() - 1);
    }
    text
}

/// The repo a design lives under: as given, or the ambient one ([`Ops::ambient_repo`]).
pub(crate) fn repo_of(ops: &Ops<'_>, repo: Option<String>) -> Result<String> {
    if let Some(repo) = repo {
        return Ok(repo);
    }
    ops.ambient_repo()?
        .context("not inside a mounted repo — name one with --repo")
}

fn written(ops: &Ops<'_>, op: &str, request: Request) -> Result<Written> {
    match ops.call(request)? {
        Response::DesignWritten { written } => Ok(written),
        other => unexpected(op, &other),
    }
}

fn span_answer(ops: &Ops<'_>, op: &str, request: Request) -> Result<Span> {
    match ops.call(request)? {
        Response::DesignSpan { span, warnings } => {
            for w in warnings {
                eprintln!("warning: {w}");
            }
            Ok(*span)
        }
        other => unexpected(op, &other),
    }
}

fn print_written(ops: &Ops<'_>, w: &Written) -> Result<()> {
    if ops.json {
        println!("{}", serde_json::to_string_pretty(w)?);
        return Ok(());
    }
    match w.seq {
        Some(seq) => println!("{}: update {seq}", w.uid),
        None => println!("{}: nothing changed", w.uid),
    }
    if let Some(span) = &w.span {
        println!("span:    {span}");
    }
    println!("version: {}", w.version);
    for c in &w.changes {
        print_change(c);
    }
    for span in &w.gone {
        println!("gone:    {span} — it covered nothing any more, so it was removed");
    }
    for task in &w.noted {
        println!("noted:   {task} — the text its sprint stages has a proposed change");
    }
    for span in &w.demoted {
        println!(
            "demoted: {span} — its anchors no longer hold its approved words, so it is PROPOSED \
             again until re-approved"
        );
    }
    Ok(())
}

fn print_span(ops: &Ops<'_>, s: &Span) -> Result<()> {
    if ops.json {
        println!("{}", serde_json::to_string_pretty(s)?);
        return Ok(());
    }
    let anchored = if s.anchored { "" } else { " (unanchored)" };
    println!(
        "{}  {}{anchored}  reviewer={}{}",
        s.uid,
        s.state,
        s.reviewer,
        s.approved_by
            .as_deref()
            .map(|b| format!("  approved_by={b}"))
            .unwrap_or_default()
    );
    for step in &s.steps {
        println!("  staged into {step}");
    }
    if s.demoted {
        for p in &s.pieces {
            // Every piece of a demoted span is PROPOSED; its provenance says which words changed.
            let how = if p.removed {
                "removed"
            } else if p.added {
                "added"
            } else {
                "unchanged"
            };
            println!("  {how:<11} {:?}", p.text);
        }
    } else if !s.text.is_empty() {
        println!("  {:?}", s.text);
    }
    for c in &s.changes {
        print_change(c);
    }
    Ok(())
}

/// What approving changes did.
fn print_settled(ops: &Ops<'_>, s: &Settled) -> Result<()> {
    for w in &s.warnings {
        eprintln!("warning: {w}");
    }
    if ops.json {
        println!("{}", serde_json::to_string_pretty(s)?);
        return Ok(());
    }
    if s.already {
        println!("nothing to approve: every change you read is settled already");
        return Ok(());
    }
    // Passages by their words, never their span ids: the reviewer approves text (`--json` has them).
    for v in &s.spans {
        let new = if s.made.contains(&v.uid) {
            "  (new text)"
        } else {
            ""
        };
        let mut words: String = v.text.chars().take(60).collect();
        if words.len() < v.text.len() {
            words.push('…');
        }
        println!("approved: {words:?}  {}{new}", v.state);
        for c in &v.changes {
            print_change(c);
        }
    }
    if !s.gone.is_empty() {
        println!(
            "removed:  {} passage(s) whose words' removal was approved",
            s.gone.len()
        );
    }
    Ok(())
}

/// One pending change: its handle, and what it removes and adds.
fn print_change(c: &jkb_api::designs::Change) {
    println!(
        "change:  {} — PROPOSED until approved or sent back",
        c.handle
    );
    if !c.removed.is_empty() {
        println!("  removes {:?}", c.removed);
    }
    if !c.added.is_empty() {
        println!("  adds    {:?}", c.added);
    }
    if let Some(m) = &c.moved {
        match &m.span {
            Some(span) => println!("  moved   with {span} {}, settled together", m.word),
            None => println!("  moved   to text no span covers ({}..{})", m.start, m.end),
        }
    }
}

/// A run of new text no span covers, under `changes:` as [`print_change`] prints a span's change:
/// its handle, and its first 60 characters.
fn print_new_text(handle: &str, text: &str) {
    println!("change:  {handle} — new text, PROPOSED until approved or sent back");
    let mut shown: String = text.chars().take(60).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    println!("  adds    {shown:?}");
}

/// `<start>..<end>`, UTF-16 offsets.
fn parse_range(range: &str) -> Result<(u32, u32)> {
    let (start, end) = range
        .split_once("..")
        .with_context(|| format!("--range {range:?}: expected <start>..<end>"))?;
    let num = |s: &str| {
        s.trim()
            .parse::<u32>()
            .with_context(|| format!("--range {range:?}: {s:?} is not an offset"))
    };
    Ok((num(start)?, num(end)?))
}

fn print_doc(ops: &Ops<'_>, d: &DesignDoc, plain: bool) -> Result<()> {
    if ops.json {
        println!("{}", serde_json::to_string_pretty(d)?);
    } else if plain {
        print!("{}", d.text);
    } else {
        println!("design:  {} — {}", d.uid, d.title);
        println!("version: {}", d.version);
        println!();
        println!("{}", d.marked);
        let changes: Vec<_> = d.spans.iter().flat_map(|s| &s.changes).collect();
        let new_text: Vec<_> = d
            .unapproved
            .iter()
            .filter_map(|u| u.handle.as_deref().map(|h| (h, u.text.as_str())))
            .collect();
        if !changes.is_empty() || !new_text.is_empty() {
            println!();
            println!(
                "changes: (approve one with `jkb design approve {} --base <version> --change \
                 <handle>`, or all with no --change)",
                d.uid
            );
            for c in changes {
                print_change(c);
            }
            for (handle, text) in new_text {
                print_new_text(handle, text);
            }
        }
    }
    Ok(())
}

fn plan_answer(ops: &Ops<'_>, op: &str, request: Request) -> Result<Plan> {
    match ops.call(request)? {
        Response::DesignPlan { plan } => Ok(*plan),
        other => unexpected(op, &other),
    }
}

fn print_task(t: &PlanTask, indent: &str) {
    let depth = "  ".repeat(usize::try_from(t.depth).unwrap_or(0));
    let claim = t
        .claimed_by
        .as_deref()
        .map(|c| format!("  claimed_by={c}"))
        .unwrap_or_default();
    println!(
        "{indent}{depth}[{}] {}  {}  strategy={}{claim}",
        t.status.as_deref().unwrap_or("?"),
        t.uid,
        t.title,
        t.strategy
    );
}

/// A sprint's size against the cap, as a milestone listing prints it: `3 of 10 open`, `10 of 10
/// open, full` at or over the cap, and `3 open` for an uncapped (triage) sprint or a daemon too old
/// to say.
fn sprint_size(step: &jkb_api::designs::plans::Step) -> String {
    match step.cap {
        Some(cap) if step.open >= cap => format!("{} of {cap} open, full", step.open),
        Some(cap) => format!("{} of {cap} open", step.open),
        None => format!("{} open", step.open),
    }
}

fn print_plan(p: &Plan) {
    print_plan_marked(p, None);
}

/// [`print_plan`], with the sprint `new` (when given) marked `(new)`.
fn print_plan_marked(p: &Plan, new: Option<&str>) {
    let archived = if p.archived { "  (archived)" } else { "" };
    println!("milestone {}  {}{archived}", p.uid, p.title);
    for (n, step) in p.steps.iter().enumerate() {
        let mark = if new == Some(step.uid.as_str()) {
            "  (new)"
        } else {
            ""
        };
        println!(
            "  sprint {}. {}  {}  ({}){mark}",
            n + 1,
            step.text,
            step.uid,
            sprint_size(step)
        );
        for s in &step.spans {
            println!("       stages {} {}", s.uid, s.state);
        }
        for t in &step.tasks {
            print_task(t, "       ");
        }
    }
}

/// `jkb design plan …` (D53.6).
fn print_thread(t: &Thread) {
    let place = if t.anchored {
        format!("[{}, {})", t.start, t.end)
    } else {
        "detached".to_owned()
    };
    println!("{}  {}  {place}  {:?}", t.uid, t.status, t.quote);
    for c in &t.comments {
        println!("  {} ({}): {}", c.by, c.at, c.text);
    }
}

fn thread_cmd(ops: &Ops<'_>, what: DesignThreadCmd) -> Result<()> {
    let one = |op: &str, request: Request| -> Result<()> {
        match ops.call(request)? {
            Response::DesignThread { thread } => {
                if ops.json {
                    println!("{}", serde_json::to_string_pretty(&thread)?);
                } else {
                    print_thread(&thread);
                }
                Ok(())
            }
            other => unexpected(op, &other),
        }
    };
    match what {
        DesignThreadCmd::Ls { uid } => match ops.call(Request::DesignThreads { uid })? {
            Response::DesignThreadList { threads, .. } => {
                if ops.json {
                    println!("{}", serde_json::to_string_pretty(&threads)?);
                } else if threads.is_empty() {
                    println!("(no threads)");
                } else {
                    threads.iter().for_each(print_thread);
                }
                Ok(())
            }
            other => unexpected("design.threads", &other),
        },
        DesignThreadCmd::Start {
            uid,
            base,
            find,
            occurrence,
            text,
        } => one(
            "design.thread_start",
            Request::DesignThreadStart {
                uid,
                base,
                find: Some(find),
                occurrence,
                start: None,
                end: None,
                text: text_arg(text)?,
            },
        ),
        DesignThreadCmd::Reply { thread, text } => one(
            "design.thread_reply",
            Request::DesignThreadReply {
                thread,
                text: text_arg(text)?,
            },
        ),
        DesignThreadCmd::Resolve { thread } => one(
            "design.thread_resolve",
            Request::DesignThreadResolve { thread },
        ),
    }
}

/// `jkb design milestone split`: `design.plan_split_step`, the tasks from `--move` and (with
/// `stdin`) one uid a line from stdin, printing the milestone afterwards with the new sprint — the
/// one right after `step` — marked `(new)`.
fn split_cmd(
    ops: &Ops<'_>,
    step: &str,
    text: &str,
    moves: Vec<String>,
    stdin: bool,
    dry_run: bool,
) -> Result<()> {
    let mut uids = moves;
    if stdin {
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
        uids.extend(
            buf.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned),
        );
    }
    if uids.is_empty() {
        bail!("name the tasks to move into the new sprint (`--move <uid>…`, or `--stdin`)");
    }
    let plan = plan_answer(
        ops,
        "design.plan_split_step",
        Request::DesignPlanSplitStep {
            step: step.to_owned(),
            text: text.to_owned(),
            uids,
            dry_run,
        },
    )?;
    if ops.json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    let new = plan
        .steps
        .iter()
        .position(|s| s.uid == step)
        .and_then(|i| plan.steps.get(i + 1))
        .map(|s| s.uid.clone());
    if dry_run {
        println!("dry run: nothing was written; the split would leave:");
    }
    print_plan_marked(&plan, new.as_deref());
    Ok(())
}

fn plan_cmd(ops: &Ops<'_>, what: DesignPlanCmd) -> Result<()> {
    let plan = match what {
        DesignPlanCmd::Ls { uid, all } => {
            let list = match ops.call(Request::DesignPlans { uid, all })? {
                Response::DesignPlans { list } => list,
                other => return unexpected("design.plans", &other),
            };
            if ops.json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.plans.is_empty() {
                println!("(no milestones)");
            }
            for p in &list.plans {
                print_plan(p);
            }
            if list.hidden > 0 {
                println!(
                    "({} archived milestone(s) not shown — every task done or cancelled; --all \
                     lists them)",
                    list.hidden
                );
            }
            if !list.tasks.is_empty() {
                println!("one-off tasks:");
                for t in &list.tasks {
                    print_task(t, "  ");
                }
            }
            return Ok(());
        }
        DesignPlanCmd::Create { uid, title, steps } => plan_answer(
            ops,
            "design.plan_create",
            Request::DesignPlanCreate {
                uid,
                title: title.join(" "),
                steps,
            },
        )?,
        DesignPlanCmd::Step { plan, text } => plan_answer(
            ops,
            "design.plan_step",
            Request::DesignPlanStep {
                plan,
                text: text.join(" "),
            },
        )?,
        DesignPlanCmd::Show { plan } => {
            plan_answer(ops, "design.plan", Request::DesignPlan { plan })?
        }
        DesignPlanCmd::Split {
            step,
            text,
            moves,
            stdin,
            dry_run,
        } => return split_cmd(ops, &step, &text.join(" "), moves, stdin, dry_run),
    };
    if ops.json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
    } else {
        print_plan(&plan);
    }
    Ok(())
}

/// `s` as one shell word: itself when nothing in it is special, else single-quoted.
fn shell_word(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ':'));
    if plain {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Print a prompt's text, or the whole answer under `--json`.
fn print_prompt<T: serde::Serialize>(ops: &Ops<'_>, answer: &T, text: &str) -> Result<()> {
    if ops.json {
        println!("{}", serde_json::to_string_pretty(answer)?);
    } else {
        print!("{text}");
    }
    Ok(())
}

/// `jkb design prompt record` (D53.6): the launch's own record of the session it is about to
/// start, its cwd the directory it runs in unless named.
fn record_prompt(ops: &Ops<'_>, request: Request) -> Result<()> {
    match ops.call(request)? {
        Response::DesignPromptRecorded { prompt, .. } => {
            if ops.json {
                println!("{}", serde_json::to_string_pretty(&prompt)?);
            } else {
                println!("{}  {}  {}", prompt.uid, prompt.launch, prompt.cwd);
            }
            Ok(())
        }
        other => unexpected("design.prompt_record", &other),
    }
}

/// `jkb design prompt ls` (D53.6): a design's prompts, newest first, each with how to resume it —
/// or, with no design, every live design's prompts in the repo (`--repo`, else the ambient one),
/// each naming its design.
fn list_prompts(ops: &Ops<'_>, uid: Option<String>, repo: Option<String>) -> Result<()> {
    let repo = match (&uid, repo) {
        (Some(_), _) => None,
        (None, Some(r)) => Some(r),
        (None, None) => Some(ops.ambient_repo()?.ok_or_else(|| {
            anyhow::anyhow!("not inside a repo: name a design, or the repo with --repo")
        })?),
    };
    let by_repo = repo.is_some();
    let (uid, repo, prompts) = match ops.call(Request::DesignPrompts { uid, repo })? {
        Response::DesignPrompts { uid, repo, prompts } => (uid, repo, prompts),
        other => return unexpected("design.prompts", &other),
    };
    if ops.json {
        let listing = match (uid, repo) {
            (Some(uid), _) => serde_json::json!({ "uid": uid, "prompts": prompts }),
            (None, repo) => serde_json::json!({ "repo": repo, "prompts": prompts }),
        };
        println!("{}", serde_json::to_string_pretty(&listing)?);
        return Ok(());
    }
    if prompts.is_empty() {
        println!("(no prompts)");
    }
    for p in &prompts {
        let subject = p
            .subject
            .as_deref()
            .map(|s| format!("  on {s}"))
            .unwrap_or_default();
        println!(
            "{}  [{}]  {}{subject}  {}",
            p.created_at, p.launch, p.title, p.uid
        );
        if by_repo {
            println!("    design: {}", p.design);
        }
        println!(
            "    resume: cd {} && claude --resume {}",
            shell_word(&p.cwd),
            p.session
        );
    }
    Ok(())
}

/// `jkb design prompt of` (D53.9): the prompt a session was recorded with, which names its design.
fn prompt_of(ops: &Ops<'_>, session: String) -> Result<()> {
    let (session, prompt) = match ops.call(Request::DesignPromptOf { session })? {
        Response::DesignPromptOf { session, prompt } => (session, prompt),
        other => return unexpected("design.prompt_of", &other),
    };
    if ops.json {
        let answer = serde_json::json!({ "session": session, "prompt": prompt });
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    match prompt {
        None => println!("(none)"),
        Some(p) => {
            println!("{}  [{}]  {}  {}", p.design, p.launch, p.title, p.uid);
            println!(
                "    resume: cd {} && claude --resume {}",
                shell_word(&p.cwd),
                p.session
            );
        }
    }
    Ok(())
}

/// `jkb design prompt …`: build a prompt a session starts with, record a session, or list them.
fn prompt_cmd(ops: &Ops<'_>, what: DesignPromptCmd) -> Result<()> {
    let ask = match what {
        DesignPromptCmd::Record {
            uid,
            session,
            cwd,
            launch,
            subject,
            quote,
            title,
        } => {
            let cwd = match cwd {
                Some(c) => c,
                None => std::env::current_dir()
                    .context("reading the current directory")?
                    .to_str()
                    .context("the current directory is not UTF-8")?
                    .to_owned(),
            };
            return record_prompt(
                ops,
                Request::DesignPromptRecord {
                    uid,
                    session,
                    cwd,
                    launch,
                    // A launch script passes an empty subject for a session on the design itself.
                    subject: subject.filter(|s| !s.trim().is_empty()),
                    quote: quote.filter(|q| !q.trim().is_empty()),
                    title,
                },
            );
        }
        DesignPromptCmd::Ls { uid, repo } => return list_prompts(ops, uid, repo),
        DesignPromptCmd::Of { session } => return prompt_of(ops, session),
        DesignPromptCmd::Discuss { uid, range, base } => {
            let (start, end) = parse_range(&range)?;
            PromptAsk::Discuss {
                uid,
                base,
                start,
                end,
            }
        }
        DesignPromptCmd::Play {
            plan,
            step,
            strategy,
            only_waiting,
            take_over,
        } => match (plan, step) {
            (_, Some(step)) => PromptAsk::Step {
                step,
                strategy,
                only_waiting,
                take_over,
            },
            (Some(plan), None) => PromptAsk::Play {
                plan,
                strategy,
                only_waiting,
                take_over,
            },
            (None, None) => bail!("name a plan, or a step with --step"),
        },
        DesignPromptCmd::Task { uid, take_over } => PromptAsk::Task {
            take_over: if take_over {
                vec![uid.clone()]
            } else {
                Vec::new()
            },
            uid,
        },
        DesignPromptCmd::New { uid, text } => {
            let text = if text.len() == 1 && text[0] == "-" {
                text_arg("-".to_owned())?
            } else {
                text.join(" ")
            };
            PromptAsk::New { uid, text }
        }
    };
    match ops.call(Request::DesignPrompt { ask })? {
        Response::DesignPrompt { prompt } => print_prompt(ops, &prompt, &prompt.prompt),
        Response::DesignWorkPrompt { prompt } => print_prompt(ops, &prompt, &prompt.prompt),
        Response::DesignNewPrompt { prompt } => print_prompt(ops, &prompt, &prompt.prompt),
        other => unexpected("design.prompt", &other),
    }
}

/// `jkb design retire` and `jkb design restore`: the designs the op touched, the one named first.
fn retire_or_restore(ops: &Ops<'_>, op: &str, request: Request) -> Result<()> {
    let designs = match ops.call(request)? {
        Response::Designs { designs } => designs,
        other => return unexpected(op, &other),
    };
    if ops.json {
        println!("{}", serde_json::to_string_pretty(&designs)?);
        return Ok(());
    }
    let verb = if op == "design.retire" {
        "retired"
    } else {
        "restored"
    };
    for d in &designs {
        println!(
            "{verb} {}  {}{}",
            d.uid,
            d.title,
            d.doc_target
                .as_deref()
                .map(|t| format!("  (exports to {t})"))
                .unwrap_or_default()
        );
    }
    if verb == "retired" && designs.iter().any(|d| d.doc_target.is_some()) {
        println!(
            "its generated file stays in docs/ until you `git rm` it; `jkb design export --check \
             --against-db` names it"
        );
    }
    Ok(())
}

/// `  <words>/<budget> words` for a design exported to `target`, rendered now; `None` when its
/// export is refused (the listing still lists it, and `jkb design export` says why).
fn export_size(ops: &Ops<'_>, uid: &str, target: &str) -> Option<String> {
    let Ok(Response::DesignExports { exports }) = ops.call(Request::DesignExport {
        uid: Some(uid.to_owned()),
        repo: None,
    }) else {
        return None;
    };
    let text = &exports.first()?.text;
    let jkb_core::design::export::Generated::File { body, .. } =
        jkb_core::design::export::parse(text)
    else {
        return None;
    };
    let (n, budget) = (
        jkb_core::design::export::words(body),
        jkb_core::design::export::word_budget(target),
    );
    let over = if n > budget { ", over budget" } else { "" };
    Some(format!("  {n}/{budget} words{over}"))
}

/// `jkb design …`.
///
/// # Errors
/// The op's refusal, or unreadable stdin.
#[allow(clippy::too_many_lines)] // one arm per subcommand
pub(crate) fn run(ops: &Ops<'_>, cmd: DesignCmd, global: bool) -> Result<()> {
    match cmd {
        DesignCmd::Ls { repo, all, retired } => {
            let repo = if all || global {
                None
            } else {
                // Outside a repo every design is listed; an ambient lookup that fails is an error,
                // never a reason to list everything.
                match repo {
                    Some(r) => Some(r),
                    None => ops.ambient_repo()?,
                }
            };
            let designs = match ops.call(Request::DesignList {
                repo,
                review: false,
                retired,
            })? {
                Response::Designs { designs } => designs,
                other => return unexpected("design.list", &other),
            };
            if ops.json {
                println!("{}", serde_json::to_string_pretty(&designs)?);
            } else if designs.is_empty() {
                println!(
                    "{}",
                    if retired {
                        "(no retired designs)"
                    } else {
                        "(no designs)"
                    }
                );
            } else {
                for d in designs {
                    let size = d
                        .doc_target
                        .as_deref()
                        .and_then(|t| export_size(ops, &d.uid, t))
                        .unwrap_or_default();
                    println!(
                        "{}  {}  [{}] seq={}{}{}{}{}",
                        d.uid,
                        d.title,
                        d.namespace.unwrap_or_default(),
                        d.seq,
                        d.parent.map(|p| format!("  under {p}")).unwrap_or_default(),
                        d.doc_target
                            .map(|t| format!("  exports to {t}"))
                            .unwrap_or_default(),
                        size,
                        if d.history {
                            "  history (not exported)"
                        } else {
                            ""
                        }
                    );
                }
            }
            Ok(())
        }
        DesignCmd::Retire { uid } => {
            retire_or_restore(ops, "design.retire", Request::DesignRetire { uid })
        }
        DesignCmd::Restore { uid } => {
            retire_or_restore(ops, "design.restore", Request::DesignRestore { uid })
        }
        DesignCmd::Create {
            title,
            repo,
            body,
            stdin,
            task,
        } => {
            let repo = repo_of(ops, repo)?;
            let body = if stdin {
                text_arg("-".to_owned())?
            } else {
                body.unwrap_or_default()
            };
            let design = match ops.call(Request::DesignCreate {
                repo,
                title: title.join(" "),
                body,
                under: None,
                task,
            })? {
                Response::DesignCreated { design } => design,
                other => return unexpected("design.create", &other),
            };
            if ops.json {
                println!("{}", serde_json::to_string_pretty(&design)?);
            } else {
                println!("{}", design.uid);
            }
            Ok(())
        }
        DesignCmd::Cat { uid, plain } => match ops.call(Request::DesignCat { uid })? {
            Response::DesignText { design } => print_doc(ops, &design, plain),
            other => unexpected("design.cat", &other),
        },
        DesignCmd::Edit {
            uid,
            base,
            find,
            insert_after,
            span,
            occurrence,
            replace,
            text,
            task,
        } => {
            let edit = match (find, insert_after, span) {
                (Some(find), None, None) => EditAsk::Replace {
                    find,
                    occurrence,
                    with: text_arg(replace.context("--find needs --replace")?)?,
                },
                (None, Some(find), None) => EditAsk::InsertAfter {
                    find,
                    occurrence,
                    text: text_arg(text.context("--insert-after needs --text")?)?,
                },
                (None, None, Some(span)) => {
                    if occurrence.is_some() {
                        bail!("--occurrence picks a quote's match; --span names its text exactly");
                    }
                    EditAsk::Span {
                        span,
                        with: text_arg(replace.context("--span needs --replace")?)?,
                    }
                }
                _ => bail!("give exactly one of --find, --insert-after or --span"),
            };
            let w = written(
                ops,
                "design.edit",
                Request::DesignEdit {
                    uid,
                    base,
                    edit,
                    task,
                },
            )?;
            print_written(ops, &w)
        }
        DesignCmd::Span {
            uid,
            base,
            find,
            occurrence,
            reviewer,
            task,
        } => {
            let w = written(
                ops,
                "design.span",
                Request::DesignSpan {
                    uid,
                    base,
                    find,
                    occurrence,
                    reviewer: Some(reviewer),
                    task,
                },
            )?;
            print_written(ops, &w)
        }
        DesignCmd::Spans { uid } => {
            let spans = match ops.call(Request::DesignSpans { uid })? {
                Response::DesignSpans { spans } => spans,
                other => return unexpected("design.spans", &other),
            };
            if ops.json {
                println!("{}", serde_json::to_string_pretty(&spans)?);
            } else if spans.is_empty() {
                println!("(no spans — all of the text is PROPOSED)");
            } else {
                for s in &spans {
                    print_span(ops, s)?;
                }
            }
            Ok(())
        }
        DesignCmd::Approve {
            uid,
            base,
            change: None,
            find: None,
            ..
        } if uid.starts_with("span:") => {
            let s = span_answer(
                ops,
                "design.approve",
                Request::DesignApprove { span: uid, base },
            )?;
            print_span(ops, &s)
        }
        DesignCmd::Approve {
            uid,
            base,
            change,
            find: None,
            ..
        } => match ops.call(Request::DesignApproveChanges { uid, base, change })? {
            Response::DesignSettled { settled } => print_settled(ops, &settled),
            other => unexpected("design.approve_changes", &other),
        },
        DesignCmd::Approve {
            uid,
            base,
            find: Some(find),
            occurrence,
            ..
        } => {
            let s = span_answer(
                ops,
                "design.approve_selection",
                Request::DesignApproveSelection {
                    uid,
                    base,
                    find: Some(find),
                    occurrence,
                    start: None,
                    end: None,
                },
            )?;
            print_span(ops, &s)
        }
        DesignCmd::Mv { uid, under, task } => {
            match ops.call(Request::DesignMove { uid, under, task })? {
                Response::DesignMeta { design } => {
                    if ops.json {
                        println!("{}", serde_json::to_string_pretty(&design)?);
                    } else {
                        // A move always names a parent; there is no un-nesting yet (`--top` is not built).
                        println!(
                            "{}  {}  nested under {}",
                            design.uid,
                            design.title,
                            design.parent.unwrap_or_default()
                        );
                    }
                    Ok(())
                }
                other => unexpected("design.move", &other),
            }
        }
        DesignCmd::Split {
            uid,
            base,
            level,
            task,
        } => {
            match ops.call(Request::DesignSplit {
                uid,
                base,
                level,
                task,
            })? {
                Response::DesignSplit { split } => {
                    if ops.json {
                        println!("{}", serde_json::to_string_pretty(&split)?);
                    } else {
                        println!(
                            "split {} into {} designs; {} spans moved, {} approvals carried",
                            split.parent.uid,
                            split.children.len(),
                            split.moved,
                            split.carried
                        );
                        for c in &split.children {
                            println!("  {}  {}", c.uid, c.title);
                        }
                    }
                    Ok(())
                }
                other => unexpected("design.split", &other),
            }
        }
        DesignCmd::Stage { span, step } => {
            let s = span_answer(ops, "design.stage", Request::DesignStage { span, step })?;
            print_span(ops, &s)
        }
        DesignCmd::State { uid, since } => match ops.call(Request::DesignState { uid, since })? {
            Response::DesignUpdate {
                update,
                version,
                seq,
                ..
            } => {
                if ops.json {
                    println!(
                        "{}",
                        serde_json::json!({ "update": update, "version": version, "seq": seq })
                    );
                } else {
                    println!("version: {version}");
                    println!("{update}");
                }
                Ok(())
            }
            other => unexpected("design.state", &other),
        },
        DesignCmd::Apply { uid, update, task } => {
            let update = text_arg(update)?.trim().to_owned();
            let w = written(
                ops,
                "design.apply",
                Request::DesignApply { uid, update, task },
            )?;
            print_written(ops, &w)
        }
        DesignCmd::Export {
            uid,
            to,
            all: _,
            repo,
            check,
            against_db,
        } => crate::design_export::run(
            ops,
            crate::design_export::ExportArgs {
                uid,
                to,
                repo,
                check,
                against_db,
            },
        ),
        DesignCmd::Source { uid, paths } => crate::design_export::source(ops, uid, &paths),
        DesignCmd::GrantRecord { design, task } => {
            let (design, task, granted) =
                match ops.call(Request::DesignGrantRecord { design, task })? {
                    Response::RecordGranted {
                        design,
                        task,
                        granted,
                    } => (design, task, granted),
                    other => return unexpected("design.grant_record", &other),
                };
            if ops.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({ "design": design, "task": task, "granted": granted })
                    )?
                );
            } else if granted {
                println!("granted {design} to {task}");
            } else {
                println!("already granted {design} to {task}");
            }
            Ok(())
        }
        DesignCmd::History { uid, off } => {
            let design = match ops.call(Request::DesignHistory { uid, history: !off })? {
                Response::DesignMeta { design } => design,
                other => return unexpected("design.history", &other),
            };
            if ops.json {
                println!("{}", serde_json::to_string_pretty(&design)?);
            } else if design.history {
                println!(
                    "{}  {}: history — left out of its parent's export, with everything under it",
                    design.uid, design.title
                );
            } else {
                println!(
                    "{}  {}: not history — exported inside its parent",
                    design.uid, design.title
                );
            }
            Ok(())
        }
        DesignCmd::Prompt { what } => prompt_cmd(ops, what),
        DesignCmd::Plan { what } => plan_cmd(ops, what),
        DesignCmd::Thread { what } => thread_cmd(ops, what),
        DesignCmd::Compact { uid } => {
            match ops.call(Request::DesignCompact { uid: uid.clone() })? {
                Response::DesignCompacted { through, removed } => {
                    if ops.json {
                        println!(
                            "{}",
                            serde_json::json!({ "uid": uid, "through": through, "removed": removed })
                        );
                    } else {
                        println!("{uid}: compacted through update {through} ({removed} folded)");
                    }
                    Ok(())
                }
                other => unexpected("design.compact", &other),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_range, without_final_newline};

    /// Text read from stdin loses exactly the one newline a heredoc or `echo` ends it with.
    #[test]
    fn stdin_text_loses_one_final_newline() {
        let cases = [
            ("a passage\n", "a passage"),
            ("a passage\n\n", "a passage\n"),
            ("a passage", "a passage"),
            ("a passage\r\n", "a passage"),
            ("a passage\r\n\r\n", "a passage\r\n"),
            ("two\nlines\n", "two\nlines"),
            ("\n", ""),
            ("", ""),
            ("a passage\r", "a passage\r"),
        ];
        for (read, kept) in cases {
            assert_eq!(without_final_newline(read.to_owned()), kept, "{read:?}");
        }
    }

    #[test]
    fn a_range_is_two_utf16_offsets() {
        assert_eq!(parse_range("3..8").unwrap(), (3, 8));
        assert_eq!(parse_range(" 0 .. 12 ").unwrap(), (0, 12));
        for bad in ["3", "3..", "..8", "a..b", "-1..2", "3-8"] {
            assert!(parse_range(bad).is_err(), "{bad}");
        }
    }

    /// The launch script passes a *Discuss*'s passage as one `--quote=<value>` word, so a passage
    /// that starts with `-` (a list item) is the quote's value, never read as a flag.
    #[test]
    fn a_quote_starting_with_a_dash_is_a_value() {
        use crate::{Command, DesignCmd, DesignPromptCmd};
        let cli = <crate::Cli as clap::Parser>::try_parse_from([
            "jkb",
            "design",
            "prompt",
            "record",
            "design:x",
            "--session",
            "0f8fad5b-d9cb-469f-a165-70867728950e",
            "--launch",
            "discuss",
            "--subject",
            "",
            "--title",
            "Discuss · x",
            "--quote=- a list item",
        ])
        .unwrap();
        let Command::Design {
            cmd:
                DesignCmd::Prompt {
                    what: DesignPromptCmd::Record { quote, .. },
                },
        } = cli.command
        else {
            panic!("not a prompt record");
        };
        assert_eq!(quote.as_deref(), Some("- a list item"));
    }
}
