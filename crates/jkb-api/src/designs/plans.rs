//! `design.plan*` and the *Play* prompts (design D53.6), over [`jkb_core::plan`].
//!
//! A plan, its steps and their tasks are items and edges; these ops carry the engine's view of
//! them. *Play* is a prompt the app starts Claude with — built here, never by the app (D53.5: "the
//! prompt is CLI output, not app string-building") — and `jkb design prompt play|task` prints the
//! same text.

use std::fmt::Write as _;

use jkb_core::design;
use jkb_core::workflow::store as workflow;
use jkb_core::WriteMeta;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{invalid, Span};
use crate::{ApiError, ErrorCode};

/// A task under a plan's step, or a one-off under the design.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanTask {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its status.
    pub status: Option<String>,
    /// Its priority.
    pub priority: Option<i64>,
    /// 0 for a step's own task, 1 for its subtask, ….
    pub depth: u32,
    /// Who holds its claim.
    pub claimed_by: Option<String>,
    /// The workflow strategy it runs: the name it was pinned to, or `default:<name>`.
    pub strategy: String,
    /// The tasks a review of which filed this one (its `found_in` edges): empty for anything but a
    /// review finding. Defaulted, so an older daemon's answer decodes as none.
    #[serde(default)]
    pub found_in: Vec<jkb_core::plan::TaskRef>,
}

impl From<jkb_core::plan::PlanTask> for PlanTask {
    fn from(t: jkb_core::plan::PlanTask) -> Self {
        Self {
            uid: t.uid,
            title: t.title,
            status: t.status,
            priority: t.priority,
            depth: t.depth,
            claimed_by: t.claimed_by,
            strategy: t.strategy,
            found_in: t.found_in,
        }
    }
}

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// Its uid: what `jkb design stage <span> <step>` and `jkb task add --under` name.
    pub uid: String,
    /// What it is.
    pub text: String,
    /// The spans staged into it.
    pub spans: Vec<Span>,
    /// A span staged into it has a pending change: words no one has reviewed in the text it
    /// builds from (derived, never stored). Absent from a daemon older than the field.
    #[serde(default)]
    pub changed_since_staged: bool,
    /// Its tasks, depth first.
    pub tasks: Vec<PlanTask>,
    /// It holds at least one task and every one is done or cancelled: the rule the plan's
    /// `archived` is built from. Absent from a daemon older than the field.
    #[serde(default)]
    pub finished: bool,
    /// How many open tasks are filed directly under it: its size, shown against `cap`. 0 from a
    /// daemon older than the field.
    #[serde(default)]
    pub open: usize,
    /// The open-task cap a filing here is held to; `None` for a repo's triage step (never capped)
    /// and from a daemon older than the field, which a client reads as "show no size".
    #[serde(default)]
    pub cap: Option<usize>,
}

/// An execution plan, as `design.plan` and `design.plans` answer it. A plan is shown to people as a
/// milestone, and a step as a sprint; the op names and these keys keep the older words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The design it plans.
    pub design: String,
    /// Every task under it is terminal, and it has at least one (derived, never stored).
    pub archived: bool,
    /// Its steps, in order.
    pub steps: Vec<Step>,
}

impl From<jkb_core::plan::PlanView> for Plan {
    fn from(p: jkb_core::plan::PlanView) -> Self {
        Self {
            uid: p.uid,
            title: p.title,
            design: p.design,
            archived: p.archived,
            steps: p
                .steps
                .into_iter()
                .map(|s| Step {
                    uid: s.uid,
                    text: s.text,
                    spans: s.spans.into_iter().map(Span::from).collect(),
                    changed_since_staged: s.changed_since_staged,
                    tasks: s.tasks.into_iter().map(PlanTask::from).collect(),
                    finished: s.finished,
                    open: s.open,
                    cap: s.cap,
                })
                .collect(),
        }
    }
}

/// `design.plans`' answer: the plans, how many archived ones were left out, and the one-offs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanList {
    /// The design.
    pub uid: String,
    /// Its plans, in creation order.
    pub plans: Vec<Plan>,
    /// How many archived plans were left out (0 when `all`).
    pub hidden: usize,
    /// Tasks directly under the design.
    pub tasks: Vec<PlanTask>,
}

/// `design.plan_create`.
///
/// # Errors
/// The engine's refusal.
pub fn create(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    title: &str,
    steps: &[String],
) -> Result<Plan, ApiError> {
    Ok(jkb_core::plan::create(conn, meta, uid, title, steps)?.into())
}

/// `design.plan_step`.
///
/// # Errors
/// The engine's refusal.
pub fn add_step(
    conn: &Connection,
    meta: &WriteMeta,
    plan: &str,
    text: &str,
) -> Result<Plan, ApiError> {
    Ok(jkb_core::plan::add_step(conn, meta, plan, text)?.into())
}

/// The most tasks one `design.plan_split_step` moves: the new sprint starts empty, so more would
/// only fill it past the cap again.
pub const MAX_SPLIT_MOVES: usize = jkb_core::plan::SPRINT_OPEN_CAP;

/// Why `design.plan_split_step` wrote nothing.
#[derive(Debug)]
pub enum SplitFailure {
    /// Refused.
    Refused(ApiError),
    /// A dry run: the split ran and succeeded, and the transaction is failed with the plan it
    /// produced so it is rolled back — the preview is the real run, so the two cannot disagree.
    DryRun(Box<Plan>),
}

impl From<ApiError> for SplitFailure {
    fn from(e: ApiError) -> Self {
        Self::Refused(e)
    }
}

impl From<jkb_core::Error> for SplitFailure {
    fn from(e: jkb_core::Error) -> Self {
        Self::Refused(e.into())
    }
}

/// `design.plan_split_step`: cut sprint `step` in two, moving `uids` (1 to [`MAX_SPLIT_MOVES`]
/// tasks, as uids or bare slugs, each filed directly under `step`) into a new sprint with text
/// `text` right after it ([`jkb_core::plan::split_step`]), in one transaction. With `dry_run` the
/// split runs and the transaction is then failed with [`SplitFailure::DryRun`], which the dispatch
/// answers with.
///
/// # Errors
/// No tasks or more than [`MAX_SPLIT_MOVES`], an unknown task, the engine's refusal, or
/// [`SplitFailure::DryRun`] for a dry run that would succeed.
pub fn split_step(
    conn: &Connection,
    meta: &WriteMeta,
    step: &str,
    text: &str,
    uids: &[String],
    dry_run: bool,
) -> Result<Plan, SplitFailure> {
    if uids.is_empty() || uids.len() > MAX_SPLIT_MOVES {
        return Err(invalid(format!(
            "a split moves 1 to {MAX_SPLIT_MOVES} tasks into the new sprint ({} given); a sprint \
             with nothing to move in is `design.plan_step`",
            uids.len()
        ))
        .into());
    }
    let mut tasks = Vec::with_capacity(uids.len());
    for uid in uids {
        let id = jkb_core::task::resolve_ref(conn, uid)?
            .ok_or_else(|| ApiError::with_code(ErrorCode::NotFound, format!("no task `{uid}`")))?;
        tasks.push(id);
    }
    let plan: Plan = jkb_core::plan::split_step(conn, meta, step, text, &tasks)?.into();
    if dry_run {
        return Err(SplitFailure::DryRun(Box::new(plan)));
    }
    Ok(plan)
}

/// `design.plan`.
///
/// # Errors
/// An unknown plan.
pub fn show(conn: &jkb_core::Conn<'_>, plan: &str) -> Result<Plan, ApiError> {
    Ok(jkb_core::plan::show(conn, plan)?.into())
}

/// `design.plans`.
///
/// # Errors
/// An unknown design.
pub fn list(conn: &jkb_core::Conn<'_>, uid: &str, all: bool) -> Result<PlanList, ApiError> {
    let listed = jkb_core::plan::list(conn, uid, all)?;
    Ok(PlanList {
        uid: uid.to_owned(),
        plans: listed.plans.into_iter().map(Plan::from).collect(),
        hidden: listed.hidden,
        tasks: listed.tasks.into_iter().map(PlanTask::from).collect(),
    })
}

/// A *Play* prompt (`play` for a plan, `task` for one task), and what it was built from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPrompt {
    /// `play` or `task`.
    pub kind: String,
    /// The plan or the task.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The design it belongs to (a task under none has none).
    pub design: Option<String>,
    /// The strategy the prompt names, as a task pinned to it reports it (`name@version` for a
    /// definition): for a plan, the one the operator chose (`None` when none was — each task then
    /// runs its own); for a task, the one it runs (`default:<name>` when unpinned).
    pub strategy: Option<String>,
    /// The prompt itself: what the session is started with.
    pub prompt: String,
}

/// How a *Play* prompt is narrowed: to one step (Execute on a step), and to the tasks it may start
/// (the waiting ones, when the plan is partly in flight and the operator chose to start only those).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Narrow {
    /// Only this step, by uid.
    pub step: Option<String>,
    /// Only these tasks, by uid; `None` for every task.
    pub only: Option<std::collections::HashSet<String>>,
    /// The live sessions launched on the work that this one starts alongside (with `only`): named
    /// in the prompt, so the new session knows another is working the plan.
    pub alongside: Vec<jkb_core::work_state::Worker>,
}

impl Narrow {
    /// The narrowing of an ask: its step, and the guard's tasks (and the sessions it starts
    /// alongside) when it started only the waiting ones.
    #[must_use]
    pub fn of(step: Option<String>, guarded: Guarded, only_waiting: bool) -> Self {
        let mut alongside: Vec<jkb_core::work_state::Worker> = Vec::new();
        if only_waiting {
            for (_, w) in guarded.sessions {
                if !alongside.iter().any(|o| o.session == w.session) {
                    alongside.push(w);
                }
            }
        }
        Self {
            step,
            only: only_waiting.then_some(guarded.tasks),
            alongside,
        }
    }
}

/// What [`guard_plan`] let through: the uids the prompt names, and the live sessions launched on
/// the work, by the uid each was launched on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Guarded {
    /// The uids the prompt names ([`super::execute_guard`]'s answer).
    pub tasks: std::collections::HashSet<String>,
    /// The live sessions launched on the plan or on one of its target tasks.
    pub sessions: Vec<(String, jkb_core::work_state::Worker)>,
}

/// The live sessions launched on each of `subjects`, by subject, in `subjects`' order.
fn launched_on(
    conn: &Connection,
    subjects: &[&str],
) -> Result<Vec<(String, jkb_core::work_state::Worker)>, ApiError> {
    let mut launched = jkb_core::work_state::launched_live(conn, &[])?;
    let mut out = Vec::new();
    for s in subjects {
        for w in launched.remove(*s).unwrap_or_default() {
            out.push(((*s).to_owned(), w));
        }
    }
    Ok(out)
}

/// The plan a step belongs to, by uid.
///
/// # Errors
/// [`ErrorCode::NotFound`] for an unknown step, [`ErrorCode::Invalid`] for an item that is not one.
pub fn plan_of_step(conn: &Connection, step: &str) -> Result<String, ApiError> {
    let missing = || ApiError::with_code(ErrorCode::NotFound, format!("no step `{step}`"));
    let id = jkb_core::item::id_for_uid(conn, step)?.ok_or_else(missing)?;
    let meta = jkb_core::item::get(conn, id)?.ok_or_else(missing)?;
    if meta.kind != design::STEP_KIND {
        return Err(invalid(format!(
            "`{step}` is a {}, not a sprint",
            meta.kind
        )));
    }
    let plan = jkb_core::containment::parent(conn, id)?.ok_or_else(missing)?;
    Ok(jkb_core::item::get(conn, plan)?.ok_or_else(missing)?.uid)
}

/// [`super::execute_guard`] over a plan's unfinished tasks (one step's, with `step`), and the live
/// sessions launched on the plan (a step's launch names its plan, so it counts for every step) or
/// on one of those tasks.
///
/// # Errors
/// As [`super::execute_guard`], and an unknown plan.
pub fn guard_plan(
    conn: &jkb_core::Conn<'_>,
    meta: Option<&WriteMeta>,
    plan: &str,
    step: Option<&str>,
    only_waiting: bool,
    take_over: &[String],
) -> Result<Guarded, ApiError> {
    let view: Plan = jkb_core::plan::show(conn, plan)?.into();
    let mut tasks = Vec::new();
    for s in &view.steps {
        if step.is_some_and(|w| w != s.uid) {
            continue;
        }
        for t in &s.tasks {
            if let Some(id) = jkb_core::item::id_for_uid(conn, &t.uid)? {
                tasks.push((t.uid.clone(), id));
            }
        }
    }
    let subjects: Vec<&str> = std::iter::once(view.uid.as_str())
        .chain(tasks.iter().map(|(u, _)| u.as_str()))
        .collect();
    let sessions = launched_on(conn, &subjects)?;
    let tasks = super::execute_guard(
        conn,
        meta,
        &tasks,
        sessions.clone(),
        only_waiting,
        take_over,
    )?;
    Ok(Guarded { tasks, sessions })
}

/// [`super::execute_guard`] over one task, and the live sessions launched on it or on its plan: a
/// plan's live coordinator refuses a single task's Execute, whose answer is to send the task to it.
///
/// # Errors
/// As [`super::execute_guard`], and an unknown task.
pub fn guard_task(
    conn: &jkb_core::Conn<'_>,
    meta: Option<&WriteMeta>,
    reference: &str,
    take_over: &[String],
) -> Result<(), ApiError> {
    let missing = || ApiError::with_code(ErrorCode::NotFound, format!("no task `{reference}`"));
    let id = jkb_core::task::resolve_ref(conn, reference)?.ok_or_else(missing)?;
    let uid = jkb_core::item::get(conn, id)?.ok_or_else(missing)?.uid;
    let plan = jkb_core::work_state::plan_of(conn, id)?;
    let subjects: Vec<&str> = std::iter::once(uid.as_str())
        .chain(plan.as_deref())
        .collect();
    let sessions = launched_on(conn, &subjects)?;
    super::execute_guard(conn, meta, &[(uid, id)], sessions, false, take_over).map(|_| ())
}

/// The longest span text a prompt quotes in full; `jkb design cat` has all of it.
const QUOTE_MAX_CHARS: usize = 400;

/// A span's text on one line, quoted, cut at [`QUOTE_MAX_CHARS`].
fn quoted(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= QUOTE_MAX_CHARS {
        format!("{flat:?}")
    } else {
        let cut: String = flat.chars().take(QUOTE_MAX_CHARS).collect();
        format!("{cut:?}…")
    }
}

fn task_line(t: &PlanTask) -> String {
    let indent = "  ".repeat(usize::try_from(t.depth).unwrap_or(0));
    let claim = t
        .claimed_by
        .as_deref()
        .map(|c| format!("; claimed by {c}"))
        .unwrap_or_default();
    format!(
        "{indent}- [{}] {} — {} (strategy: {}{claim})",
        t.status.as_deref().unwrap_or("?"),
        t.uid,
        t.title,
        t.strategy
    )
}

/// The plan prompt's strategy sentence: what the open tasks actually run under the pick (naming any
/// not on it), or that no strategy was chosen. `picked` is as a pinned task reports it.
fn strategy_lines(p: &mut String, view: &Plan, picked: Option<&str>, default: &str) {
    if let Some(chosen) = picked {
        // What the tasks run is read, not assumed: this prompt pins nothing (the app pins before it
        // asks; `jkb design prompt play --strategy` does not), so a task the pins missed is named.
        let off: Vec<&PlanTask> = view
            .steps
            .iter()
            .flat_map(|s| s.tasks.iter())
            .filter(|t| {
                !jkb_types::TaskStatus::is_terminal_str(t.status.as_deref()) && t.strategy != chosen
            })
            .collect();
        if off.is_empty() {
            let _ = writeln!(
                p,
                "Workflow strategy: {chosen}. The operator chose it for this plan, and its open \
                 tasks run under it."
            );
        } else {
            let _ = writeln!(
                p,
                "Workflow strategy: {chosen}. The operator chose it for this plan, but these open \
                 tasks are not pinned to it and run their own until the operator pins them: {}.",
                off.iter()
                    .map(|t| format!("{} ({})", t.uid, t.strategy))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        let _ = writeln!(
            p,
            "A task you add runs the default ({default}) until the operator pins it, so name the \
             tasks you add when you finish."
        );
    } else {
        let _ = writeln!(
            p,
            "Workflow strategy: no choice for this plan — each task runs its own, named beside it \
             (`default:{default}` when unpinned). A task you add runs the default ({default}) until \
             the operator pins it, so name the tasks you add when you finish."
        );
    }
}

/// The plan prompt's note when it starts only the waiting tasks: that the rest is in flight, and
/// which live sessions are already running the plan alongside this one.
fn in_flight_lines(p: &mut String, narrow: &Narrow) {
    if narrow.only.is_none() {
        return;
    }
    let _ = writeln!(
        p,
        "Part of this plan is already in flight in other sessions: work only the tasks listed \
         below, which nobody holds, and leave every other task of the plan alone."
    );
    for w in &narrow.alongside {
        let _ = writeln!(
            p,
            "Session '{}' ({}) is already running this plan: it is another session, not this one, \
             and the work it holds or takes is its own.",
            w.session_name, w.session
        );
    }
}

/// The *Play* prompt for a plan (D53.6): the plan, its steps, their tasks, the spans they stage,
/// and the workflow strategy the work runs under — `strategy` when the operator chose one, said to
/// cover only the open tasks actually pinned to it (any other is named); with none, each task's own
/// (the default for an unpinned one), and the prompt claims no choice. Pins nothing.
///
/// # Errors
/// An unknown plan or strategy.
pub fn play_prompt(
    conn: &jkb_core::Conn<'_>,
    plan: &str,
    strategy: Option<&str>,
    narrow: &Narrow,
) -> Result<WorkPrompt, ApiError> {
    let mut view: Plan = jkb_core::plan::show(conn, plan)?.into();
    if let Some(step) = &narrow.step {
        view.steps.retain(|s| &s.uid == step);
    }
    if let Some(only) = &narrow.only {
        for s in &mut view.steps {
            s.tasks.retain(|t| only.contains(&t.uid));
        }
    }
    let design_title = jkb_core::item::get(conn, design::design_id(conn, &view.design)?)?
        .and_then(|m| m.content)
        .unwrap_or_default();
    let (default, _) = workflow::default_strategy(conn)?;
    // The pick as a task pinned to it reports it (`resolve_strategy`'s name: `name@version` for a
    // definition), so it is compared with each task's strategy by one identity.
    let picked = strategy
        .map(|name| workflow::resolve_strategy(conn, name).map(|(n, _)| n))
        .transpose()?;
    let mut p = String::new();
    let _ = writeln!(
        p,
        "The operator pressed Play on the milestone \"{}\" ({}) of the design \"{}\" ({}) in \
         Code Factory: work it.",
        view.title, view.uid, design_title, view.design
    );
    if let Some(step) = view.steps.first().filter(|_| narrow.step.is_some()) {
        let _ = writeln!(
            p,
            "Work only its sprint \"{}\" ({}): the operator pressed Execute on that sprint, not on \
             the whole milestone.",
            step.text, step.uid
        );
    }
    in_flight_lines(&mut p, narrow);
    let _ = writeln!(p);
    strategy_lines(&mut p, &view, picked.as_deref(), &default);
    if view.archived {
        let _ = writeln!(
            p,
            "Every task of this plan is already done or cancelled (it is archived): ask the \
             operator what is left before adding work."
        );
    }
    let _ = writeln!(p);
    if view.steps.is_empty() {
        let _ = writeln!(
            p,
            "It has no sprints yet — add them with `jkb design milestone sprint {} <text>`.",
            view.uid
        );
    } else {
        let _ = writeln!(p, "Its sprints, in order:");
    }
    for (n, step) in view.steps.iter().enumerate() {
        let _ = writeln!(p);
        let _ = writeln!(p, "{}. {} ({})", n + 1, step.text, step.uid);
        if step.spans.is_empty() {
            let _ = writeln!(p, "   Stages no span of the design yet.");
        } else {
            let _ = writeln!(
                p,
                "   Stages these spans of the design (what it implements):"
            );
            for s in &step.spans {
                let _ = writeln!(p, "   - {} {}: {}", s.uid, s.state, quoted(&s.text));
            }
        }
        if step.tasks.is_empty() {
            let _ = writeln!(p, "   Tasks: none yet.");
        } else {
            let _ = writeln!(p, "   Tasks:");
            for t in &step.tasks {
                let _ = writeln!(p, "   {}", task_line(t));
            }
        }
    }
    let _ = writeln!(p);
    let _ = writeln!(
        p,
        "Read the design first: `jkb design cat {}`; the milestone as it stands: `jkb design \
         milestone show {}`. Work the sprints in order. A sprint with no tasks needs them: `jkb task \
         add \"<title>\" --under <sprint uid>`, one per piece of work a branch can carry, and at \
         most {cap} open in one sprint; when a sprint fills, add the next with `jkb design milestone \
         sprint` rather than a reason to go over. Take each task through its \
         lifecycle under its strategy — `jkb task show <uid>`, `jkb task work <uid>` for its own \
         worktree, `jkb task land <uid>` when its gate allows — and never mark one done by hand. \
         Change the design's text only when the operator asks: the staged spans are what this \
         milestone implements.",
        view.design,
        view.uid,
        cap = jkb_core::plan::SPRINT_OPEN_CAP,
    );
    Ok(WorkPrompt {
        kind: "play".to_owned(),
        uid: view.uid,
        title: view.title,
        design: Some(view.design),
        strategy: picked,
        prompt: p,
    })
}

/// The *Play* prompt for one task (D53.6): what it is, where it sits in its design, and the
/// strategy it runs. The session it starts is in the task's own worktree (`jkb task work`).
///
/// # Errors
/// An unknown task, or an item that is not one.
pub fn task_prompt(conn: &jkb_core::Conn<'_>, reference: &str) -> Result<WorkPrompt, ApiError> {
    let missing = || ApiError::with_code(ErrorCode::NotFound, format!("no task `{reference}`"));
    let id = jkb_core::task::resolve_ref(conn, reference)?.ok_or_else(missing)?;
    let meta = jkb_core::item::get(conn, id)?.ok_or_else(missing)?;
    if meta.kind != "task" {
        return Err(invalid(format!(
            "`{reference}` is a {}, not a task",
            meta.kind
        )));
    }
    let title = jkb_core::item::title_from(&meta.uid, meta.content.as_deref());
    let strategy = workflow::current(conn, id)?.source;
    let place = jkb_core::plan::place_of(conn, id)?;
    let uid = meta.uid;
    let mut p = String::new();
    let _ = writeln!(
        p,
        "The operator pressed Play on the task \"{title}\" ({uid}) in Code Factory: work it. This \
         session is in the task's own worktree, opened by `jkb task work {uid}`."
    );
    let _ = writeln!(p);
    let _ = writeln!(
        p,
        "Status: {}. Workflow strategy: {strategy} — its gates decide what you may do next.",
        meta.status.as_deref().unwrap_or("?")
    );
    if let Some(place) = &place {
        let _ = writeln!(p);
        let _ = writeln!(
            p,
            "It belongs to the design \"{}\" ({}).",
            place.design.1, place.design.0
        );
        if let (Some(plan), Some(step)) = (&place.plan, &place.step) {
            let _ = writeln!(
                p,
                "It is work for the sprint \"{}\" ({}) of the milestone \"{}\" ({}).",
                step.1, step.0, plan.1, plan.0
            );
        }
        if !place.spans.is_empty() {
            let _ = writeln!(p, "That step stages these spans of the design:");
            for s in &place.spans {
                let _ = writeln!(p, "- {} {}: {}", s.uid, s.state.as_str(), quoted(&s.text));
            }
        }
    }
    let _ = writeln!(p);
    let design_read = place
        .as_ref()
        .map(|pl| format!(", and the design with `jkb design cat {}`", pl.design.0))
        .unwrap_or_default();
    let _ = writeln!(
        p,
        "Read the task with `jkb task show {uid}`{design_read}. Implement it here, verify it with \
         the repo's own checks, and take it through its lifecycle under its strategy (`jkb task \
         land {uid}` when its gate allows). Never mark it done by hand."
    );
    Ok(WorkPrompt {
        kind: "task".to_owned(),
        design: place.map(|pl| pl.design.0),
        uid,
        title,
        strategy: Some(strategy),
        prompt: p,
    })
}
