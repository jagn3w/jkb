//! Execution plans (design D53.6): how a design's approved words become tasks.
//!
//! **Words.** A plan is shown to people as a **milestone** — a goal under a design that several
//! sprints serve — and a step as a **sprint**: an ordered, finishable batch of about 5 to 10 tasks
//! toward it, held to [`SPRINT_OPEN_CAP`]. The hierarchy is design (or goal) > milestone > sprint >
//! task. The item kinds (`exec_plan`, `plan_step`), the uid prefixes (`plan:`, `step:`), the op
//! names and the Rust identifiers here keep the older words: they are identities, cited in task
//! bodies and the changelog, and renaming them buys no behaviour. A full sprint is cut by adding a
//! sprint to the same milestone ([`add_step`], or [`split_step`]), never a new milestone.
//!
//! A plan is an item (`kind = 'exec_plan'`) contained by its design; its **steps** are items
//! (`kind = 'plan_step'`) contained by the plan, in order — each a sprint, a finishable batch of
//! tasks named in natural language. A span is staged into a step by a `stages` edge
//! ([`stage`]), and the work is ordinary tasks contained under a step (`jkb task add …
//! --under <step>`). **Every new task is under a step** ([`homes_tasks`], checked in
//! `task::create`); one with no plan of its own is captured in its repo's Open work › Inbox step
//! ([`triage_step`]). A task under the design directly (a one-off) is only ever one an older build
//! wrote, and is still listed.
//!
//! Nothing here is stored that the graph already says. Which tasks a plan has is containment; which
//! spans a step implements is the `stages` edges; and **archived** — a plan every one of whose
//! steps has tasks, all terminal ([`StepTasks::finished`]) — is derived on every read, so a
//! reopened task brings its plan back without a write.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use jkb_types::{EdgeType, ItemId, TaskStatus};

use crate::design::{
    self, design_id, invalid, mint, not_found, span_views, step_kind, SpanView, KIND, STEP_KIND,
};
use crate::store::WriteMeta;
use crate::workflow::store as workflow;
use crate::{claim, containment, item, Result};

pub(crate) mod snapshot;
pub mod suggest;

pub use crate::design::PLAN_KIND;
/// The longest step or plan title, in bytes: a sprint names a batch of tasks, not a specification.
pub const MAX_STEP_BYTES: usize = 4096;
/// The most steps one plan holds.
pub const MAX_STEPS: usize = 64;

/// A task under a plan's step (or a one-off under the design), as the Tasks pane lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanTask {
    /// Its uid.
    pub uid: String,
    /// Its title (the first line of its content).
    pub title: String,
    /// Its status.
    pub status: Option<String>,
    /// Its priority.
    pub priority: Option<i64>,
    /// How deep under its step it is: 0 for a step's own task, 1 for that task's subtask, ….
    pub depth: u32,
    /// Who holds its claim, if anyone.
    pub claimed_by: Option<String>,
    /// The workflow strategy it runs (D52): the name it was pinned to, or `default:<name>`.
    pub strategy: String,
    /// The tasks a review of which filed this one: the destinations of its `found_in` edges
    /// ([`jkb_types::EdgeType::FoundIn`]), empty for anything but a review finding. Display only —
    /// the Tasks pane lists a finding under the task it was found in.
    pub found_in: Vec<TaskRef>,
}

/// A task named by uid and title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRef {
    /// Its uid.
    pub uid: String,
    /// Its title (the first line of its content).
    pub title: String,
}

/// The `found_in` destinations of each of `ids` ([`jkb_types::EdgeType::FoundIn`]), as uid and
/// title, keyed by source: one batched edge read and one batched item read.
///
/// # Errors
/// A database error.
pub fn found_in_of(
    conn: &Connection,
    ids: &[ItemId],
) -> Result<std::collections::HashMap<ItemId, Vec<TaskRef>>> {
    let edges = crate::edge::edges_from_many(conn, ids, EdgeType::FoundIn)?;
    let dsts: Vec<ItemId> = edges.values().flatten().copied().collect();
    let metas = item::get_many(conn, &dsts)?;
    Ok(edges
        .into_iter()
        .map(|(src, dsts)| {
            let refs = dsts
                .iter()
                .filter_map(|d| metas.get(d))
                .map(|m| TaskRef {
                    uid: m.uid.clone(),
                    title: item::title_of(m),
                })
                .collect();
            (src, refs)
        })
        .collect())
}

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepView {
    /// Its uid — what `jkb design stage <span> <step>` and `jkb task add --under` name.
    pub uid: String,
    /// What the step is, in words.
    pub text: String,
    /// The spans staged into it, in text order.
    pub spans: Vec<SpanView>,
    /// **Changed since staged** (D53.5): a span staged into it has a pending change — words no one
    /// has reviewed in the text it builds from. Derived from the spans' changes, never stored;
    /// approving the change or sending it back clears it.
    pub changed_since_staged: bool,
    /// Its tasks, depth first in containment order.
    pub tasks: Vec<PlanTask>,
    /// It holds at least one task and every one is terminal: [`step_tasks`]' `finished`, the count
    /// the plan's `archived` is built from.
    pub finished: bool,
    /// How many open tasks are filed directly under it ([`open_tasks_of_step`]): its size, as a
    /// sprint row shows it against `cap`.
    pub open: usize,
    /// The open-task cap a filing here is held to ([`SPRINT_OPEN_CAP`]); `None` for a repo's triage
    /// step, which is never capped. Carried on the view so no client restates the number.
    pub cap: Option<usize>,
}

/// A plan with its steps and their tasks. A plan is shown to people as a **milestone**, and a step
/// as a **sprint**; the item kinds, uids, op names and these types keep the older words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanView {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The design it plans.
    pub design: String,
    /// Every task its steps list is terminal (and it has at least one): hidden from listings
    /// unless asked, shown in the history drawer. Derived, never stored, from the same walk as
    /// `steps[*].tasks`.
    pub archived: bool,
    /// Its steps, in order.
    pub steps: Vec<StepView>,
}

impl PlanView {
    /// Every task under the plan's steps, in step order.
    pub fn tasks(&self) -> impl Iterator<Item = &PlanTask> {
        self.steps.iter().flat_map(|s| s.tasks.iter())
    }
}

/// A design's plans and its one-off tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plans {
    /// The plans, in creation order: the live ones, and the archived ones too when asked.
    pub plans: Vec<PlanView>,
    /// How many archived plans the listing left out (0 when they were asked for).
    pub hidden: usize,
    /// Tasks contained directly under the design (one-offs), depth first.
    pub tasks: Vec<PlanTask>,
}

impl Plans {
    /// How many of the listed tasks are not terminal ([`TaskStatus::is_terminal_str`]), across
    /// every listed plan's steps and the one-offs: the open-task count the Tasks pane shows. An
    /// archived plan holds only terminal tasks, so listing it or not leaves the count unchanged.
    ///
    /// [`TaskStatus::is_terminal_str`]: jkb_types::TaskStatus::is_terminal_str
    #[must_use]
    pub fn open_tasks(&self) -> u64 {
        let open = self
            .plans
            .iter()
            .flat_map(PlanView::tasks)
            .chain(&self.tasks)
            .filter(|t| !jkb_types::TaskStatus::is_terminal_str(t.status.as_deref()))
            .count();
        u64::try_from(open).unwrap_or(u64::MAX)
    }
}

fn clean(what: &str, text: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(invalid(format!("a {what} needs some text")));
    }
    if text.len() > MAX_STEP_BYTES {
        return Err(invalid(format!(
            "a {what} is at most {MAX_STEP_BYTES} bytes — a sprint names a batch of tasks, and its \
             detail belongs in its tasks"
        )));
    }
    Ok(text.to_owned())
}

/// An item's id and kind by uid, refused unless it is a `kind`.
fn item_of_kind(conn: &Connection, uid: &str, kind: &str, what: &str) -> Result<ItemId> {
    let id = item::id_for_uid(conn, uid)?.ok_or_else(|| not_found(format!("no {what} `{uid}`")))?;
    let found = item::get(conn, id)?.map(|m| m.kind).unwrap_or_default();
    if found != kind {
        return Err(invalid(format!(
            "`{uid}` is a {found}, not a {what} ({kind})"
        )));
    }
    Ok(id)
}

/// Make an item of `kind` and contain it under `parent`, after its existing children.
fn contained_item(
    conn: &Connection,
    meta: &WriteMeta,
    parent: ItemId,
    uid: &str,
    kind: &str,
    content: &str,
) -> Result<ItemId> {
    let id = item::upsert(
        conn,
        meta,
        &item::NewItem {
            uid: uid.to_owned(),
            kind: kind.to_owned(),
            content: Some(content.to_owned()),
            content_hash: None,
            mime: None,
        },
    )?;
    let position = i64::try_from(containment::children(conn, parent)?.len()).unwrap_or(i64::MAX);
    containment::contain(conn, meta, id, parent, position)?;
    Ok(id)
}

/// Create an execution plan titled `title` under design `design`, with `steps` in order.
///
/// # Errors
/// An unknown design, an empty or oversized title or step, more than [`MAX_STEPS`] steps, or a
/// database error.
pub fn create(
    conn: &Connection,
    meta: &WriteMeta,
    design: &str,
    title: &str,
    steps: &[String],
) -> Result<PlanView> {
    let design_item = design_id(conn, design)?;
    let title = clean("milestone title", title)?;
    if steps.len() > MAX_STEPS {
        return Err(invalid(format!("a plan has at most {MAX_STEPS} steps")));
    }
    let steps = steps
        .iter()
        .map(|s| clean("sprint", s))
        .collect::<Result<Vec<_>>>()?;
    let uid = mint("plan", &title)?;
    let plan = contained_item(conn, meta, design_item, &uid, PLAN_KIND, &title)?;
    for text in &steps {
        contained_item(conn, meta, plan, &mint("step", text)?, STEP_KIND, text)?;
    }
    show(&crate::Conn::of(conn, meta), &uid)
}

/// Append a step to plan `plan`.
///
/// # Errors
/// An unknown plan, an empty or oversized step, a plan already at [`MAX_STEPS`], or a database
/// error.
pub fn add_step(conn: &Connection, meta: &WriteMeta, plan: &str, text: &str) -> Result<PlanView> {
    let plan_item = item_of_kind(conn, plan, PLAN_KIND, "milestone")?;
    let text = clean("sprint", text)?;
    if step_items(conn, plan_item)?.len() >= MAX_STEPS {
        return Err(invalid(format!(
            "plan {plan} already has {MAX_STEPS} steps"
        )));
    }
    contained_item(
        conn,
        meta,
        plan_item,
        &mint("step", &text)?,
        STEP_KIND,
        &text,
    )?;
    show(&crate::Conn::of(conn, meta), plan)
}

/// Cut sprint (plan step) `step` in two: a new step with text `text` goes into the same plan right
/// after it, and each of `tasks` — every one filed directly under `step` — moves under the new one.
/// Answers the plan afterwards; the new step is the one after `step`.
///
/// - The plan's children are re-contained in order with the new step inserted, each through
///   [`containment::contain`] (changelogged, and a no-op where the position is unchanged), so the
///   later steps' order follows it and `jkb undo` restores it.
/// - Every `stages` edge into `step` is copied to the new step, so a span staged into the old sprint
///   stays STAGED until both sprints are done: a split never marks a span IMPLEMENTED early, and the
///   moved tasks keep counting toward it.
/// - Each task moves by [`crate::task::move_under`] with [`crate::task::OverCap::Refuse`]: the new
///   step starts empty, so only a split moving more than [`SPRINT_OPEN_CAP`] tasks is refused, which
///   would be the oversize again.
///
/// It all runs in the caller's one transaction, so a single `jkb undo` reverts the whole split.
///
/// # Errors
/// An unknown step or one that is not a plan step; a repo's triage step (move its tasks out with
/// `jkb task move` instead); a step no plan contains; a plan already at [`MAX_STEPS`]; no tasks,
/// a task named twice, or one not directly under `step`; an empty or oversized `text`; any
/// refusal of the moves; or a database error.
pub fn split_step(
    conn: &Connection,
    meta: &WriteMeta,
    step: &str,
    text: &str,
    tasks: &[ItemId],
) -> Result<PlanView> {
    let step_item = item_of_kind(conn, step, STEP_KIND, "sprint")?;
    if is_triage_step_uid(step) {
        return Err(invalid(format!(
            "`{step}` is a repo's triage sprint (Open work \u{203a} Inbox), which is never capped \
             and is not a batch: move its tasks to the sprint each belongs to with `jkb task move \
             <uid>… --under <sprint>` instead of splitting it"
        )));
    }
    if tasks.is_empty() {
        return Err(invalid(format!(
            "name the tasks of `{step}` to move into the new sprint (`--move <uid>…`); a sprint \
             with nothing to move in is `jkb design milestone sprint <milestone> <text>`"
        )));
    }
    let text = clean("sprint", text)?;
    let no_plan = || invalid(format!("sprint {step} is contained by no milestone"));
    let plan_item = containment::parent(conn, step_item)?.ok_or_else(no_plan)?;
    let plan_uid = item::get(conn, plan_item)?
        .filter(|m| m.kind == PLAN_KIND)
        .map(|m| m.uid)
        .ok_or_else(no_plan)?;
    if step_items(conn, plan_item)?.len() >= MAX_STEPS {
        return Err(invalid(format!(
            "plan {plan_uid} already has {MAX_STEPS} steps, so `{step}` cannot be split in it"
        )));
    }
    let mut seen = std::collections::HashSet::new();
    for &task in tasks {
        let meta_of = item::get(conn, task)?;
        let uid = meta_of
            .as_ref()
            .map_or_else(|| format!("item {task}"), |m| m.uid.clone());
        if !seen.insert(task) {
            return Err(invalid(format!("`{uid}` is named twice")));
        }
        let is_task = meta_of.is_some_and(|m| m.kind == "task");
        if !is_task || containment::parent(conn, task)? != Some(step_item) {
            return Err(invalid(format!(
                "`{uid}` is not a task filed directly under `{step}`: a split moves only the \
                 sprint's own tasks (a subtask moves with its parent)"
            )));
        }
    }
    let new_step = item::upsert(
        conn,
        meta,
        &item::NewItem {
            uid: mint("step", &text)?,
            kind: STEP_KIND.to_owned(),
            content: Some(text),
            content_hash: None,
            mime: None,
        },
    )?;
    // The plan's children in order, the new step right after the old; each re-contained at its
    // index, which writes only where a position changes.
    let mut order = containment::children(conn, plan_item)?;
    let at = order
        .iter()
        .position(|c| *c == step_item)
        .map_or(order.len(), |i| i + 1);
    order.insert(at, new_step);
    for (i, child) in order.iter().enumerate() {
        let position = i64::try_from(i).unwrap_or(i64::MAX);
        containment::contain(conn, meta, *child, plan_item, position)?;
    }
    let spans: Vec<ItemId> = conn
        .prepare_cached("SELECT src_item_id FROM edges WHERE dst_item_id = ?1 AND type = ?2")?
        .query_map(params![step_item.get(), EdgeType::Stages.as_str()], |r| {
            r.get::<_, i64>(0).map(ItemId::new)
        })?
        .collect::<rusqlite::Result<_>>()?;
    for span in &spans {
        crate::edge::link(conn, meta, *span, new_step, EdgeType::Stages, None)?;
    }
    for &task in tasks {
        crate::task::move_under(conn, meta, task, new_step, &crate::task::OverCap::Refuse)?;
    }
    design::announce_spans(conn, meta, &spans)?;
    show(&crate::Conn::of(conn, meta), &plan_uid)
}

/// The items `parent` contains, of `kind`, in containment order: `(id, uid, content)`.
fn children_of_kind(
    conn: &Connection,
    parent: ItemId,
    kind: &str,
) -> Result<Vec<(ItemId, String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.uid, COALESCE(i.content, '') FROM containment c
           JOIN items i ON i.id = c.child_item_id
          WHERE c.parent_item_id = ?1 AND i.kind = ?2 ORDER BY c.position, i.id",
    )?;
    let rows = stmt
        .query_map(params![parent.get(), kind], |r| {
            Ok((ItemId::new(r.get(0)?), r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn step_items(conn: &Connection, plan: ItemId) -> Result<Vec<(ItemId, String, String)>> {
    children_of_kind(conn, plan, STEP_KIND)
}

/// The tasks under `parent`, depth first in containment order, each with what it was found in.
fn tasks_under(conn: &Connection, parent: ItemId) -> Result<Vec<PlanTask>> {
    let mut rows = Vec::new();
    tasks_below(conn, parent, 0, &mut rows)?;
    let ids: Vec<ItemId> = rows.iter().map(|(id, _)| *id).collect();
    let mut found_in = found_in_of(conn, &ids)?;
    Ok(rows
        .into_iter()
        .map(|(id, mut t)| {
            t.found_in = found_in.remove(&id).unwrap_or_default();
            t
        })
        .collect())
}

/// The tasks under `parent`, depth first in containment order, from depth `depth`.
fn tasks_below(
    conn: &Connection,
    parent: ItemId,
    depth: u32,
    out: &mut Vec<(ItemId, PlanTask)>,
) -> Result<()> {
    // Containment is a tree (one parent per child, and no item contains itself), so this ends; the
    // depth bound only stops a corrupted table from recursing without end.
    if depth > 64 {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.uid, i.content, i.status, i.priority FROM containment c
           JOIN items i ON i.id = c.child_item_id
          WHERE c.parent_item_id = ?1 AND i.kind = 'task' ORDER BY c.position, i.id",
    )?;
    let rows = stmt
        .query_map([parent.get()], |r| {
            Ok((
                ItemId::new(r.get(0)?),
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, uid, content, status, priority) in rows {
        out.push((
            id,
            PlanTask {
                title: item::title_from(&uid, content.as_deref()),
                claimed_by: claim::holder(conn, id)?,
                strategy: workflow::current(conn, id)?.source,
                uid,
                status,
                priority,
                depth,
                found_in: Vec::new(),
            },
        ));
        tasks_below(conn, id, depth + 1, out)?;
    }
    Ok(())
}

/// The view of plan `plan_item`, with `spans` the design's spans (for what each step stages).
fn view(
    conn: &Connection,
    plan_item: ItemId,
    uid: String,
    title: String,
    design: &str,
    spans: &[SpanView],
) -> Result<PlanView> {
    let mut steps = Vec::new();
    // Per step, by the same count IMPLEMENTED reads ([`step_tasks`]): every step has tasks, all
    // terminal. A plan with an empty step is a draft, not finished work.
    let mut archived = true;
    for (step, step_uid, text) in step_items(conn, plan_item)? {
        let finished = step_tasks(conn, step)?.finished();
        archived &= finished;
        let tasks = tasks_under(conn, step)?;
        let staged: Vec<SpanView> = spans
            .iter()
            .filter(|s| s.steps.contains(&step_uid))
            .cloned()
            .collect();
        let open = open_tasks_of_step(conn, step)?;
        let cap = (!is_triage_step_uid(&step_uid)).then_some(SPRINT_OPEN_CAP);
        steps.push(StepView {
            changed_since_staged: staged.iter().any(|s| !s.changes.is_empty()),
            spans: staged,
            uid: step_uid,
            text,
            tasks,
            finished,
            open,
            cap,
        });
    }
    // Judged from the steps alone, as the view lists tasks: a task contained by the plan itself (only
    // a pre-guard build could write one, `task::add_subtask` refuses a plan as a parent) is neither
    // listed nor counted, so it does not hold the plan open.
    archived &= !steps.is_empty();
    Ok(PlanView {
        uid,
        title,
        design: design.to_owned(),
        archived,
        steps,
    })
}

/// `WITH RECURSIVE under(id) AS (…)`: every item contained, at any depth, under the containment
/// children `$roots` selects. **The walk** of what a step holds: [`step_tasks`] (behind a span's
/// IMPLEMENTED and a plan's `archived`) runs it from one step. [`UNPLANNED_SQL`] asks the same
/// question of one task from the other end (is a step among its containers?), and the proptest in
/// `triage_tests` holds the two to one answer, so what a plan counts as its work and what the
/// unplanned read counts as homed cannot disagree.
///
/// It goes down through items of any kind. `tasks_under`, which lists a step's tasks, goes down
/// through tasks only; the two differ only for a task under a non-task item under a step.
/// Containment is a tree (`child_item_id` is its primary key), and `UNION` rather than `UNION ALL`
/// ends the recursion even on a corrupted cycle.
macro_rules! under_steps {
    ($($roots:tt)+) => {
        concat!(
            "WITH RECURSIVE under(id) AS (",
            $($roots)+,
            " UNION SELECT c.child_item_id FROM containment c JOIN under u ON c.parent_item_id = u.id)"
        )
    };
}

/// The roots of the every-step walk: each item a plan step contains directly. The downward form of
/// [`homes_tasks`] and of [`UNPLANNED_SQL`] the tests hold them to.
#[cfg(test)]
macro_rules! every_step_roots {
    () => {
        concat!(
            "SELECT child_item_id FROM containment WHERE parent_item_id IN (SELECT id FROM items WHERE kind = '",
            step_kind!(),
            "')"
        )
    };
}

/// *"Item `i` is an unplanned task"*: a task, not terminal, and contained at no depth under any
/// plan step. A task under a plan directly, a design's one-off, and a task homed only by namespace
/// (an inbox, a `.backlog`, a review's findings, a synced `tasks.md`) are all unplanned: where a
/// task is placed plays no part.
///
/// It walks **up** from each unfinished task, one containment row per level (`child_item_id` is
/// containment's primary key), to see whether a plan step is among its containers. Before, it
/// walked down from every step, reading every item any plan has ever held, finished work included,
/// on every evaluation: work that grew with history, for an answer about the open tasks. A finished
/// task now costs one entry of the covering kind index the status filter reads. Measured on 4,000
/// tasks under a step, 800 of them unfinished, beside 20,000 chunks (release build), `is:unplanned` took
/// 3.7 ms and 134,443 VM steps that way, 0.75 ms and 47,223 this way. `UNION` rather than
/// `UNION ALL` ends the walk on a corrupted cycle, so it reaches exactly the containers the
/// downward walk would ([`UNPLANNED_DOWNWARD_SQL`] is the reference the tests hold it to).
///
/// Binds **no parameter**, so it can sit among the query DSL's anonymous `?` bindings (a `?1` here
/// would renumber every later one), and it is never NULL: `sql_not_terminal!` is NULL-safe and
/// `NOT EXISTS` is never NULL. Behind both `is:unplanned` and [`unplanned`].
pub(crate) const UNPLANNED_SQL: &str = concat!(
    "(i.kind = 'task' AND ",
    jkb_types::sql_not_terminal!("i.status"),
    " AND NOT EXISTS (WITH RECURSIVE up(id) AS (",
    "SELECT parent_item_id FROM containment WHERE child_item_id = i.id",
    " UNION SELECT c.parent_item_id FROM containment c JOIN up u ON c.child_item_id = u.id)",
    " SELECT 1 FROM up WHERE up.id IN (SELECT id FROM items WHERE kind = '",
    step_kind!(),
    "')))"
);

/// [`UNPLANNED_SQL`] as it was, walking down from every step: the reference its tests hold the
/// upward walk to.
#[cfg(test)]
pub(crate) const UNPLANNED_DOWNWARD_SQL: &str = concat!(
    "(i.kind = 'task' AND ",
    jkb_types::sql_not_terminal!("i.status"),
    " AND i.id NOT IN (",
    under_steps!(every_step_roots!()),
    " SELECT id FROM under))"
);

/// The query DSL's `is:unplanned` (negated `-is:unplanned`, its exact complement, so `kind:task
/// status:open -is:unplanned` is the planned open work): [`UNPLANNED_SQL`], the walk a plan's
/// `archived` uses, from every step. It binds no parameter and takes no argument.
pub static UNPLANNED_PREDICATE: crate::extension::QueryPredicate =
    crate::extension::QueryPredicate {
        name: "unplanned",
        check: |arg| {
            if arg.is_empty() {
                Ok(())
            } else {
                Err(crate::Error::Types(jkb_types::Error::Validation(
                    "`unplanned` takes no argument: write `is:unplanned` or `-is:unplanned`"
                        .to_owned(),
                )))
            }
        },
        sql: UNPLANNED_SQL,
        bind: |_| Vec::new(),
    };

/// Whether `parent` may hold a task: a plan step, or a task with a plan step among its containers
/// at any depth (through items of any kind). **The one rule** behind `task::create`, `add_subtask`,
/// `set_container` and `move_under`, and behind the tasks.md import's question of whether a task
/// already placed is in a plan. A child of a parent it accepts is one [`UNPLANNED_SQL`] counts as
/// planned. Whether the step's design is retired plays no part: retirement is a fact that changes
/// after a task is placed, so a write-time gate on it would refuse every later re-assertion of a
/// placement it once allowed. What could file *new* work into a retired design unasked — a
/// namespace mapped to one of its steps — is closed where the mapping is read instead:
/// [`mapped_step`] refuses a mapping into a retired design as stale. (`design::retire` refusing
/// while a namespace maps into the tree, and [`map_namespace`] refusing a retired design's step,
/// are the early refusals; `jkb undo` can get past both.)
///
/// It walks **up** from `parent` — one indexed lookup per level, since `child_item_id` is
/// containment's primary key — rather than down from every step, as the unplanned read once did:
/// the two ask the same question ("is a step a proper ancestor?") from opposite ends. Measured on a
/// synthetic store the size of the real one (233 steps, 3,560 tasks all planned, release build), the
/// downward walk cost 6.3 ms a call, over the 5 ms a write on the one writer thread may spend on it;
/// this one cost 0.08 ms for a task three levels deep, being bounded by the parent's depth. The
/// proptest in `triage_tests` holds the two to the same answer ([`HOMES_TASKS_DOWNWARD_SQL`]) and to
/// the unplanned read.
///
/// # Errors
/// A database error.
pub fn homes_tasks(conn: &Connection, parent: ItemId) -> Result<bool> {
    // The nearest step: `parent` itself, or for a task the closest step above it. The depth bound
    // only stops a corrupted (cyclic) table from recursing without end.
    let step: Option<i64> = conn
        .prepare_cached(concat!(
            "WITH RECURSIVE up(id, depth) AS (
               SELECT parent_item_id, 1 FROM containment WHERE child_item_id = ?1
               UNION ALL SELECT c.parent_item_id, u.depth + 1 FROM containment c
                 JOIN up u ON c.child_item_id = u.id WHERE u.depth < 1024)
             SELECT CASE p.kind WHEN '",
            step_kind!(),
            "' THEN p.id WHEN 'task' THEN (
                 SELECT u.id FROM up u JOIN items a ON a.id = u.id WHERE a.kind = '",
            step_kind!(),
            "' ORDER BY u.depth LIMIT 1) END
               FROM items p WHERE p.id = ?1"
        ))?
        .query_row([parent.get()], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(step.is_some())
}

/// [`homes_tasks`] asked from the other end, by the every-step walk [`UNPLANNED_DOWNWARD_SQL`]
/// runs: the oracle the proptest holds the upward walks to.
#[cfg(test)]
pub(crate) const HOMES_TASKS_DOWNWARD_SQL: &str = concat!(
    under_steps!(every_step_roots!()),
    " SELECT EXISTS (SELECT 1 FROM items p WHERE p.id = ?1 AND (p.kind = '",
    step_kind!(),
    "' OR (p.kind = 'task' AND p.id IN (SELECT id FROM under))))"
);

/// The refusal for a task's container written to `uid`, a `kind` under no plan step: the same
/// words on every surface.
pub(crate) fn unplanned_parent(uid: &str, kind: &str) -> crate::Error {
    let plan_it = if kind == "task" {
        format!(", or plan `{uid}` first (`jkb task move {uid} --under <sprint>`)")
    } else {
        String::new()
    };
    invalid(format!(
        "`{uid}` is a {kind} under no sprint, so a task under it would be in no milestone: add it \
         under a sprint or a task under one (`--under <sprint>`; `jkb design milestone ls \
         <design>` lists a design's milestones and their sprints){plan_it}"
    ))
}

/// Why a new task nothing files under a step is refused: no `--under`, and no repo to fall back to.
pub const NO_REPO: &str = "a new task is filed under a sprint, and nothing names one here: \
outside a mounted repo there is no Open work inbox to fall back to. Pass `--under <sprint>` (`jkb \
design ls --repo <repo>`, then `jkb design milestone ls <design>`, lists the sprints), or run it \
inside a mounted repo, where it lands in that repo's Open work \u{203a} Inbox";

fn no_repo() -> crate::Error {
    invalid(NO_REPO)
}

/// The title of every repo's triage design, and of its one plan.
pub const TRIAGE_TITLE: &str = "Open work";
/// The text of the triage plan's one step.
pub const TRIAGE_STEP_TEXT: &str = "Inbox";
/// The triage design's body.
const TRIAGE_BODY: &str = "Where work is captured before it is planned: `jkb task add` with no \
`--under`, `--backlog`, review findings about pre-existing code, and synced tasks.md tasks whose \
section maps to no sprint land in Open work \u{203a} Inbox. Triage moves each to the sprint of \
the milestone it belongs to (`jkb task move <uid> --under <sprint>`) or cancels it.";
/// The namespace metadata key mapping a namespace (and everything under it) to a plan step, by uid.
pub const PLAN_STEP_KEY: &str = "plan_step";

/// The uid of repo `repo`'s triage design. Minted uids are `<prefix>:<slug>-<hex>`, and a slug never
/// holds `@`, so these fixed ones cannot collide with a minted one.
#[must_use]
pub fn triage_design_uid(repo: &str) -> String {
    format!("{KIND}:open-work@{repo}")
}

/// The uid of repo `repo`'s triage plan.
#[must_use]
pub fn triage_plan_uid(repo: &str) -> String {
    format!("plan:open-work@{repo}")
}

/// The uid of repo `repo`'s triage step, where a task with no plan of its own is filed.
#[must_use]
pub fn triage_step_uid(repo: &str) -> String {
    format!("step:inbox@{repo}")
}

/// Whether `uid` names a repo's triage plan ([`triage_plan_uid`]): Open work, where tasks with no plan
/// of their own wait to be triaged — a place, not a piece of work.
#[must_use]
pub fn is_triage_plan_uid(uid: &str) -> bool {
    uid.strip_prefix("plan:open-work@")
        .is_some_and(|repo| !repo.is_empty())
}

/// Whether `uid` names a repo's triage step ([`triage_step_uid`]).
#[must_use]
pub fn is_triage_step_uid(uid: &str) -> bool {
    uid.strip_prefix("step:inbox@")
        .is_some_and(|repo| !repo.is_empty())
}

/// The item `uid`, when it exists: refused unless it is a `kind` contained by `parent` (when one is
/// given), so a mismatched tree is named rather than built beside.
fn triage_level(
    conn: &Connection,
    uid: &str,
    kind: &str,
    parent: Option<ItemId>,
) -> Result<Option<ItemId>> {
    let Some(id) = item::id_for_uid(conn, uid)? else {
        return Ok(None);
    };
    let found = item::get(conn, id)?.map(|m| m.kind).unwrap_or_default();
    if found != kind {
        return Err(invalid(format!(
            "`{uid}` is a {found}, not the {kind} the Open work triage tree needs there"
        )));
    }
    if let Some(parent) = parent {
        if containment::parent(conn, id)? != Some(parent) {
            return Err(invalid(format!(
                "`{uid}` is not where the Open work triage tree keeps it (under `{}`): move it back \
                 or remove it",
                item::get(conn, parent)?.map(|m| m.uid).unwrap_or_default()
            )));
        }
    }
    Ok(Some(id))
}

/// Repo `repo`'s triage step, `step:inbox@<repo>`: found by uid, or created on demand — the design
/// "Open work" at `designs/<repo>`, its plan "Open work", and that plan's step "Inbox" — one level
/// at a time, each verified to be the kind it should be where it should be. Runs inside the
/// caller's transaction, which `write_txn` begins `IMMEDIATE`, and `items.uid` is unique, so two
/// creators never build two trees.
///
/// # Errors
/// A repo that is not one namespace segment, a uid of the tree that names the wrong kind or sits in
/// the wrong place, or a database error.
pub fn triage_step(conn: &Connection, meta: &WriteMeta, repo: &str) -> Result<ItemId> {
    let design_uid = triage_design_uid(repo);
    let design = if let Some(id) = triage_level(conn, &design_uid, KIND, None)? {
        id
    } else {
        design::create_as(
            conn,
            meta,
            &design_uid,
            repo,
            TRIAGE_TITLE,
            TRIAGE_BODY,
            &design::Author::operator(),
        )?;
        design_id(conn, &design_uid)?
    };
    let plan_uid = triage_plan_uid(repo);
    let plan = match triage_level(conn, &plan_uid, PLAN_KIND, Some(design))? {
        Some(id) => id,
        None => contained_item(conn, meta, design, &plan_uid, PLAN_KIND, TRIAGE_TITLE)?,
    };
    let step_uid = triage_step_uid(repo);
    match triage_level(conn, &step_uid, STEP_KIND, Some(plan))? {
        Some(id) => Ok(id),
        None => contained_item(conn, meta, plan, &step_uid, STEP_KIND, TRIAGE_STEP_TEXT),
    }
}

/// The step a new task homed at `home` is filed under when it names none, in order: the nearest
/// namespace at or above `home` whose metadata maps it to a step ([`PLAN_STEP_KEY`]); else the
/// triage step of the repo `home` names ([`crate::mount::repo_of_namespace`]), refused when this
/// knowledge base does not know that repo; else that of `ambient_repo`; else refused.
///
/// # Errors
/// A mapping to a uid that is gone or not a plan step, or to a step of a retired design (a nested
/// design counts as retired when an enclosing one is) — each named, with how to clear it — a home
/// naming a repo this knowledge base does not know, no repo to fall back to, a malformed home, or a
/// database error.
pub fn step_for_home(
    conn: &Connection,
    meta: &WriteMeta,
    home: &str,
    ambient_repo: Option<&str>,
) -> Result<ItemId> {
    if let Some(step) = mapped_step(conn, home)? {
        return Ok(step);
    }
    let normalized = crate::ns::normalize(home)?;
    if let Some(repo) = crate::mount::repo_of_namespace(&normalized) {
        known_repo(conn, &repo, &normalized)?;
        return triage_step(conn, meta, &repo);
    }
    match ambient_repo {
        Some(repo) => triage_step(conn, meta, repo),
        None => Err(no_repo()),
    }
}

/// The parent a `--under` reference names: whatever [`crate::task::resolve_ref`] finds, else — for
/// a repo's triage step, `step:inbox@<repo>`, of a repo this knowledge base knows — that step,
/// created on demand ([`triage_step`]). So `--under step:inbox@<repo>` works before anything has
/// been filed there, as filing with no `--under` from inside the repo does. `None` for any other
/// reference that names nothing.
///
/// # Errors
/// A triage step of a repo this knowledge base does not know (not found, naming the repo and how to
/// list the repos it does know), a triage tree of the wrong shape, or a database error.
pub fn resolve_parent_ref(
    conn: &Connection,
    meta: &WriteMeta,
    reference: &str,
) -> Result<Option<ItemId>> {
    if let Some(id) = crate::task::resolve_ref(conn, reference)? {
        return Ok(Some(id));
    }
    let Some(repo) = reference
        .strip_prefix("step:inbox@")
        .filter(|_| is_triage_step_uid(reference))
    else {
        return Ok(None);
    };
    if !knows_repo(conn, repo)? {
        return Err(not_found(format!(
            "no item with uid {reference}: this knowledge base does not know repo `{repo}` (there \
             is no `repos/{repo}`), so it has no triage step. Check the repo name: `jkb design ls \
             --repo {repo}` lists that repo's designs, and `jkb design ls --all` every repo's"
        )));
    }
    triage_step(conn, meta, repo).map(Some)
}

/// Whether this knowledge base knows repo `repo`: it has a `repos/<repo>` namespace or an Open work
/// design for it. What [`step_for_home`] holds a home naming a repo to before filing there, so a
/// surface with its own remedy (a review's filing) can ask first and say it in its own words.
///
/// # Errors
/// A database error.
pub fn knows_repo(conn: &Connection, repo: &str) -> Result<bool> {
    Ok(crate::ns::get(conn, &format!("repos/{repo}"))?.is_some()
        || item::id_for_uid(conn, &triage_design_uid(repo))?.is_some())
}

/// Refuse to build an Open work tree for repo `repo`, named by home `home`, that this knowledge base
/// does not know: no `repos/<repo>` namespace and no Open work design for it. A mistyped
/// `+repos/<repo>/…` would otherwise create a whole design for a repo that does not exist. Checked
/// before anything of the capture is written, so the home's own namespace has not made
/// `repos/<repo>` yet. The ambient repo needs no check: it is the repo of the mount the caller stands
/// in, whose namespace exists.
fn known_repo(conn: &Connection, repo: &str, home: &str) -> Result<()> {
    if knows_repo(conn, repo)? {
        return Ok(());
    }
    let path = format!("repos/{repo}");
    Err(invalid(format!(
        "`{home}` names repo `{repo}`, which this knowledge base does not know (there is no \
         `{path}`): check the repo name, or file the task under a sprint with `--under <sprint>`"
    )))
}

/// Map namespace `path` — a tasks.md section's, a file's or a mount's — to plan step `step`, or with
/// `None` clear its mapping: a new task homed there or below with no step of its own is filed under
/// that step ([`step_for_home`]). The key is merged into the namespace's metadata, never replacing
/// it, so its `type` and a file's section keys survive. Answers the step it was mapped to before.
///
/// # Errors
/// A `step` that is no plan step or a step of a retired design, a malformed path, a namespace that
/// does not exist, or a database error.
pub fn map_namespace(
    conn: &Connection,
    meta: &WriteMeta,
    path: &str,
    step: Option<&str>,
) -> Result<Option<String>> {
    let path = crate::ns::normalize(path)?;
    if let Some(step) = step {
        let id = item_of_kind(conn, step, STEP_KIND, "sprint")?;
        refuse_retired_step(conn, step, id)?;
    }
    // Never created here: a mistyped path would be made and mapped while the real one stayed not.
    let id = crate::ns::get(conn, &path)?.ok_or_else(|| {
        not_found(format!(
            "no namespace `{path}` (a mount, a synced file or a section names one; `jkb ns mk \
             {path}` makes it)"
        ))
    })?;
    let mut md = crate::ns::get_metadata(conn, id)?
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    let Some(map) = md.as_object_mut() else {
        return Ok(None);
    };
    let before = match step {
        Some(step) => map.insert(PLAN_STEP_KEY.to_owned(), serde_json::json!(step)),
        None => map.remove(PLAN_STEP_KEY),
    };
    let before = before.and_then(|v| v.as_str().map(str::to_owned));
    if before.as_deref() != step {
        crate::ns::set_metadata(conn, meta, id, &md)?;
    }
    Ok(before)
}

/// Refuse a mapping to step `uid` (item `step`) while its design is retired: a new task filed there
/// would be in a plan no listing shows. `design::retire` refuses while a namespace maps into the
/// tree, so between them no *write* makes a mapping into a retired design. `jkb undo` still can — it
/// restores a namespace's metadata or a design's resolution straight from the changelog (undo a
/// `--clear` after a retire, or a restore after a mapping) — so these two are early refusals, and
/// the rule itself is asked where a mapping is read: [`mapped_step`].
fn refuse_retired_step(conn: &Connection, uid: &str, step: ItemId) -> Result<()> {
    if let Some(d) = retired_design_of_step(conn, step)? {
        return Err(invalid(format!(
            "`{uid}` is a sprint of design {d}, which is retired: a task filed there would be in a \
             milestone no listing shows. Map the namespace to a sprint of a live design, or restore \
             {d} first (`jkb design restore {d}`)"
        )));
    }
    Ok(())
}

/// The uid of the nearest retired design at or above plan step `step`'s design (step → plan →
/// design, then up through the designs it is nested in), if any. A step under no design answers
/// `None`.
pub(crate) fn retired_design_of_step(conn: &Connection, step: ItemId) -> Result<Option<String>> {
    let design = match containment::parent(conn, step)? {
        Some(plan) => containment::parent(conn, plan)?,
        None => None,
    };
    let mut at = match design {
        Some(d) if item::get(conn, d)?.is_some_and(|m| m.kind == KIND) => Some(d),
        _ => None,
    };
    while let Some(design) = at {
        if design::retired_item(conn, design)? {
            return Ok(item::get(conn, design)?.map(|m| m.uid));
        }
        at = design::tree::parent_of(conn, design)?;
    }
    Ok(None)
}

/// The step the nearest namespace at or above `home` is mapped to ([`PLAN_STEP_KEY`]), if any.
///
/// # Errors
/// A mapping that names no plan step, or a step of a retired design (a nested design counts as
/// retired when an enclosing one is) — each refused, naming the namespace and how to clear it — a
/// malformed home, or a database error.
pub fn mapped_step(conn: &Connection, home: &str) -> Result<Option<ItemId>> {
    let mut cur = Some(crate::ns::normalize(home)?);
    while let Some(path) = cur {
        if let Some(ns_id) = crate::ns::get(conn, &path)? {
            let uid = crate::ns::get_metadata(conn, ns_id)?.and_then(|m| {
                m.get(PLAN_STEP_KEY)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            });
            if let Some(uid) = uid {
                let found = match item::id_for_uid(conn, &uid)? {
                    Some(id) => item::get(conn, id)?.map(|m| (id, m.kind)),
                    None => None,
                };
                let why = match found {
                    Some((id, kind)) if kind == STEP_KIND => {
                        // Asked here, where the mapping is used, not only where it is written:
                        // `jkb undo` can bring back a mapping into a retired design (see
                        // `refuse_retired_step`).
                        let Some(d) = retired_design_of_step(conn, id)? else {
                            return Ok(Some(id));
                        };
                        return Err(invalid(format!(
                            "`{path}` maps its tasks to `{uid}`, a sprint of design {d}, which is \
                             retired: a task filed there would be in a milestone no listing shows. \
                             Clear the stale mapping (`jkb ns step {path} --clear`) or map it to a \
                             live design's sprint (`jkb ns step {path} <sprint>`), or restore {d} \
                             (`jkb design restore {d}`)"
                        )));
                    }
                    Some((_, kind)) => format!("is a {kind}, not a sprint"),
                    None => "no longer exists".to_owned(),
                };
                return Err(invalid(format!(
                    "`{path}` maps its tasks to `{uid}`, which {why}: map it to a sprint (`jkb ns \
                     step {path} <sprint>`) or clear the mapping (`jkb ns step {path} --clear`)"
                )));
            }
        }
        cur = path.rsplit_once('/').map(|(parent, _)| parent.to_owned());
    }
    Ok(None)
}

/// A task no execution plan's step reaches ([`UNPLANNED_SQL`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnplannedTask {
    /// Its id.
    pub id: ItemId,
    /// Its uid.
    pub uid: String,
    /// Its title (the first line of its content).
    pub title: String,
    /// Its primary placement's namespace, if it has one.
    pub namespace: Option<String>,
    /// The repo that namespace is in ([`crate::mount::repo_of_namespace`], the one derivation);
    /// `None` outside `repos/` and `tasks/repos/`.
    pub repo: Option<String>,
    /// Its status (never terminal).
    pub status: Option<String>,
    /// Its priority.
    pub priority: Option<i64>,
}

/// [`unplanned_first`]'s statement. The unplanned set, its order and its limit are taken from
/// `idx_items_task_graph` (V066) alone; only the rows of the tasks it lists are then read, for their
/// titles. Before, the filter read every unfinished task's row (and so its body) to decide whether it
/// was planned.
pub(crate) fn unplanned_first_sql() -> String {
    format!(
        "SELECT i.id, i.uid, i.content, i.status, i.priority,
                (SELECT n.path FROM placements p JOIN namespaces n ON n.id = p.namespace_id
                  WHERE p.item_id = i.id
                  ORDER BY (p.role = 'primary') DESC, p.position LIMIT 1)
           FROM items i
          WHERE i.id IN (SELECT i.id FROM items i INDEXED BY idx_items_task_graph
                          WHERE {UNPLANNED_SQL}
                          ORDER BY i.priority IS NULL, i.priority, i.id
                          LIMIT ?1)
          ORDER BY i.priority IS NULL, i.priority, i.id"
    )
}

/// Every unplanned task ([`UNPLANNED_SQL`]), most urgent first: by priority (none last), then by
/// age. `kb.health` (`jkb doctor`), `is:unplanned` and the `task.unplanned` read all count this set.
///
/// # Errors
/// A database error.
pub fn unplanned(conn: &Connection) -> Result<Vec<UnplannedTask>> {
    unplanned_first(conn, None)
}

/// The first `limit` of [`unplanned`], in its order, reading only those rows (`None`: all of
/// them). A caller that lists a capped page — `kb.health` — takes the page here and the total from
/// [`unplanned_count`], rather than reading and titling every unplanned task's content to keep a
/// few hundred.
///
/// # Errors
/// A database error.
pub fn unplanned_first(conn: &Connection, limit: Option<usize>) -> Result<Vec<UnplannedTask>> {
    let sql = unplanned_first_sql();
    // SQLite reads a negative LIMIT as no limit.
    let limit = limit.map_or(-1, |n| i64::try_from(n).unwrap_or(i64::MAX));
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt
        .query_map([limit], |r| {
            let uid: String = r.get(1)?;
            let content: Option<String> = r.get(2)?;
            let namespace: Option<String> = r.get(5)?;
            Ok(UnplannedTask {
                id: ItemId::new(r.get(0)?),
                title: item::title_from(&uid, content.as_deref()),
                uid,
                status: r.get(3)?,
                priority: r.get(4)?,
                repo: namespace
                    .as_deref()
                    .and_then(crate::mount::repo_of_namespace),
                namespace,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// How many tasks [`unplanned`] would return, counted without reading them.
///
/// # Errors
/// A database error.
pub fn unplanned_count(conn: &Connection) -> Result<usize> {
    let sql = format!("SELECT COUNT(*) FROM items i WHERE {UNPLANNED_SQL}");
    let n: i64 = conn.prepare_cached(&sql)?.query_row([], |r| r.get(0))?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// [`own_work`]'s walk: two recursive arms, each a keyed search from the items reached so far —
/// containment's children by `idx_containment_parent`, the `found_in` edges filed against them by
/// `idx_edges_dst`. Before, one arm joined the walk to a union of every containment row and every
/// `found_in` edge, which `SQLite` read whole at each step: every chunk's edge, for one task's
/// subtree.
pub(crate) const OWN_WORK_SQL: &str = "WITH RECURSIVE own(id) AS (
         SELECT ?1
         UNION
         SELECT c.child_item_id FROM containment c JOIN own o ON c.parent_item_id = o.id
         UNION
         SELECT e.src_item_id FROM edges e JOIN own o ON e.dst_item_id = o.id WHERE e.type = ?2
     )
     SELECT id FROM own";

/// A task's **own work**: the task itself, everything contained under it at any depth, and every
/// item a `found_in` edge files against any of those ([`jkb_types::EdgeType::FoundIn`] — a review
/// finding found in it or in one of its subtasks), closed under both, so a finding's own subtasks
/// are its work too. What `jkb task land` refuses to land while any of it is unplanned: work the
/// lander owns and can move, as against the rest of the repo, which it is only warned about.
///
/// One walk down containment and back along `found_in`, with `UNION` so a cycle (which neither
/// table should hold) ends rather than recursing.
///
/// # Errors
/// A database error.
pub fn own_work(conn: &Connection, task: ItemId) -> Result<std::collections::HashSet<ItemId>> {
    let mut stmt = conn.prepare_cached(OWN_WORK_SQL)?;
    let ids = stmt
        .query_map(params![task.get(), EdgeType::FoundIn.as_str()], |r| {
            r.get::<_, i64>(0).map(ItemId::new)
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// The tasks contained under a plan step, at any depth: how many, how many are `done`, and how
/// many are terminal (`done` or `cancelled`). **The one count** behind both a span's IMPLEMENTED
/// and a plan's `archived`, so the two cannot disagree about what a step holds — they once did, a
/// plan counting all its tasks at once while IMPLEMENTED counted per step, and a plan with an empty
/// step was archived while a span staged into that step stayed STAGED.
///
/// **A review finding that has reached a terminal status is left out**: findings are filed under
/// the reviewed task's step, beside it, and a refuted finding cancelled would otherwise keep the
/// step from ever being IMPLEMENTED, while each round's done "clean review" item would pad it. An
/// open finding counts and is not done, so it keeps the step (and its plan) open. A finding is an
/// item `task.review_file` filed (`review_filings`), never one merely tagged `finding=review`: a
/// tag is content a synced file can write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StepTasks {
    count: i64,
    done: i64,
    terminal: i64,
}

impl StepTasks {
    /// The step implemented what was staged into it: it has tasks, all `done`. A cancelled task
    /// implemented nothing, and a step with no tasks implemented nothing (vacuous truth refused).
    pub(crate) fn implemented(self) -> bool {
        self.count > 0 && self.done == self.count
    }

    /// The step's work is over: it has tasks, all terminal. Cancelled counts as over — nothing is
    /// left to do — which is why this is not [`StepTasks::implemented`].
    pub(crate) fn finished(self) -> bool {
        self.count > 0 && self.terminal == self.count
    }
}

/// What [`StepTasks`] counts for `step`.
///
/// # Errors
/// A database error.
pub(crate) fn step_tasks(conn: &Connection, step: ItemId) -> Result<StepTasks> {
    Ok(conn
        .prepare_cached(concat!(
            under_steps!("SELECT child_item_id FROM containment WHERE parent_item_id = ?1"),
            "
             SELECT COUNT(*), COALESCE(SUM(i.status IS ?2), 0),
                    COALESCE(SUM(i.status IN ",
            jkb_types::sql_terminal_list!(),
            "), 0)
               FROM under u JOIN items i ON i.id = u.id
              WHERE i.kind = 'task'
                AND NOT (COALESCE(i.status IN ",
            jkb_types::sql_terminal_list!(),
            ", 0) AND i.id IN (SELECT item_id FROM review_filings))",
        ))?
        .query_row(
            // `done` is its own count (a step is IMPLEMENTED only by landed work); the
            // terminal count comes from the shared terminal-set fragment above.
            params![step.get(), TaskStatus::Done.as_str()],
            |r| {
                Ok(StepTasks {
                    count: r.get(0)?,
                    done: r.get(1)?,
                    terminal: r.get(2)?,
                })
            },
        )?)
}

/// The design a plan step belongs to: its plan's container. What [`super::stage`] holds a span to —
/// a span staged into another design's plan would derive STAGED and IMPLEMENTED from tasks no view
/// of its own design connects to it.
///
/// # Errors
/// A step no plan contains, a plan no design contains, or a database error.
pub(crate) fn design_of_step(conn: &Connection, step: ItemId, step_uid: &str) -> Result<ItemId> {
    let plan = containment::parent(conn, step)?
        .ok_or_else(|| invalid(format!("sprint {step_uid} is contained by no milestone")))?;
    let meta = item::get(conn, plan)?
        .ok_or_else(|| invalid(format!("sprint {step_uid}'s milestone is gone")))?;
    if meta.kind != PLAN_KIND {
        return Err(invalid(format!(
            "sprint {step_uid} is contained by a {}, not a milestone",
            meta.kind
        )));
    }
    Ok(design_of(conn, plan, &meta.uid)?.0)
}

/// The design a plan belongs to: its container.
fn design_of(conn: &Connection, plan_item: ItemId, plan: &str) -> Result<(ItemId, String)> {
    let parent = containment::parent(conn, plan_item)?
        .ok_or_else(|| invalid(format!("plan {plan} is contained by no design")))?;
    let meta =
        item::get(conn, parent)?.ok_or_else(|| invalid(format!("plan {plan}'s design is gone")))?;
    if meta.kind != KIND {
        return Err(invalid(format!(
            "plan {plan} is contained by a {}, not a design",
            meta.kind
        )));
    }
    Ok((parent, meta.uid))
}

/// One plan, archived or not.
///
/// # Errors
/// An unknown plan, one no design contains, or a database error.
pub fn show(conn: &crate::Conn<'_>, plan: &str) -> Result<PlanView> {
    let plan_item = item_of_kind(conn, plan, PLAN_KIND, "milestone")?;
    let (_, design) = design_of(conn, plan_item, plan)?;
    let title = item::get(conn, plan_item)?
        .and_then(|m| m.content)
        .unwrap_or_default();
    let spans = design::spans(conn, &design)?;
    view(conn, plan_item, plan.to_owned(), title, &design, &spans)
}

/// A design's plans — the archived ones only with `all` — and its one-off tasks.
///
/// # Errors
/// An unknown design, or a database error.
pub fn list(conn: &crate::Conn<'_>, design: &str, all: bool) -> Result<Plans> {
    let design_item = design_id(conn, design)?;
    let spans = design::spans(conn, design)?;
    let mut plans = Vec::new();
    let mut hidden = 0;
    for (id, uid, title) in children_of_kind(conn, design_item, PLAN_KIND)? {
        let v = view(conn, id, uid, title, design, &spans)?;
        if v.archived && !all {
            hidden += 1;
        } else {
            plans.push(v);
        }
    }
    let tasks = tasks_under(conn, design_item)?;
    Ok(Plans {
        plans,
        hidden,
        tasks,
    })
}

/// Where a task sits in a design: the design, and the plan and step when it is under one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPlace {
    /// The design's uid and title.
    pub design: (String, String),
    /// The plan's uid and title, when the task is under a step.
    pub plan: Option<(String, String)>,
    /// The step's uid and text, when the task is under one.
    pub step: Option<(String, String)>,
    /// The spans its step stages.
    pub spans: Vec<SpanView>,
}

/// An item a task sits under: its uid and its text (a design's or plan's title, a step's words).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// Its uid.
    pub uid: String,
    /// Its content, as stored.
    pub text: String,
}

/// The plan step a task sits under, with where it falls in its plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepPlace {
    /// The step.
    pub step: Named,
    /// Its place among its plan's steps, from 1.
    pub number: usize,
    /// The plan it is a step of.
    pub plan: Named,
}

/// What a task sits under, for `jkb task show`: the step and plan when it is under one, the design,
/// and the root of the design's tree when that design is nested under another. Read by
/// [`ancestry_of`] without loading the design's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ancestry {
    /// The plan step, when the task (or a task it is a subtask of) is under one.
    pub step: Option<StepPlace>,
    /// The design whose plan (or whose one-off) the task is.
    pub design: Named,
    /// The top of `design`'s tree ([`design::tree::root_of`]); `None` when `design` is the top.
    pub root: Option<Named>,
}

/// The first step and the design above `task`, found by walking its containers up: the one walk
/// [`place_of`] and [`ancestry_of`] share.
struct Climb {
    step: Option<(ItemId, Named)>,
    design: (ItemId, Named),
}

fn named(meta: item::ItemMeta) -> Named {
    Named {
        uid: meta.uid,
        text: meta.content.unwrap_or_default(),
    }
}

fn climb(conn: &Connection, task: ItemId) -> Result<Option<Climb>> {
    let mut step: Option<(ItemId, Named)> = None;
    let mut at = task;
    // Bounded like `tasks_under`: a tree ends, a corrupted table should not spin.
    for _ in 0..128 {
        let Some(parent) = containment::parent(conn, at)? else {
            return Ok(None);
        };
        let Some(meta) = item::get(conn, parent)? else {
            return Ok(None);
        };
        match meta.kind.as_str() {
            STEP_KIND if step.is_none() => step = Some((parent, named(meta))),
            KIND => {
                return Ok(Some(Climb {
                    step,
                    design: (parent, named(meta)),
                }))
            }
            _ => {}
        }
        at = parent;
    }
    Ok(None)
}

/// The nearest plan step above task `task`, walking its containers up — the same walk as
/// [`ancestry_of`] and [`place_of`], so the step `jkb task show` names is this one. Never the task's
/// immediate container when that is a task: a review's findings are filed here, beside the task
/// rather than as a subtask of it or of any task above it, where they would hold that task off the
/// ready frontier and its landing. `None` for a task under no step, or under no design.
///
/// # Errors
/// A database error.
pub fn step_of(conn: &Connection, task: ItemId) -> Result<Option<ItemId>> {
    Ok(climb(conn, task)?.and_then(|c| c.step).map(|(id, _)| id))
}

/// The design task `task` is contained under, and its nearest plan step — the same walk as
/// [`step_of`]. `None` for a task under no design.
///
/// # Errors
/// A database error.
pub(crate) fn home_of(conn: &Connection, task: ItemId) -> Result<Option<(ItemId, Option<ItemId>)>> {
    Ok(climb(conn, task)?.map(|c| (c.design.0, c.step.map(|(id, _)| id))))
}

/// The plan task `task` sits under: the plan of its nearest plan step ([`step_of`]), as uid and title
/// (the first line of the plan's content). `None` for a task under no step, or a step no plan holds.
///
/// # Errors
/// A database error.
pub fn plan_of(conn: &Connection, task: ItemId) -> Result<Option<TaskRef>> {
    let Some(step) = step_of(conn, task)? else {
        return Ok(None);
    };
    let Some(plan) = containment::parent(conn, step)? else {
        return Ok(None);
    };
    Ok(item::get(conn, plan)?
        .filter(|m| m.kind == PLAN_KIND)
        .map(|m| TaskRef {
            title: item::title_of(&m),
            uid: m.uid,
        }))
}

/// The plan `step` is a step of, and its number in that plan from 1; `None` for a step no plan
/// contains.
fn plan_of_step(conn: &Connection, step: ItemId) -> Result<Option<(Named, usize)>> {
    let Some(plan) = containment::parent(conn, step)? else {
        return Ok(None);
    };
    let Some(meta) = item::get(conn, plan)?.filter(|m| m.kind == PLAN_KIND) else {
        return Ok(None);
    };
    let number = step_items(conn, plan)?
        .iter()
        .position(|(id, _, _)| *id == step)
        .map_or(0, |i| i + 1);
    Ok(Some((named(meta), number)))
}

/// What task `task` sits under — its plan step, that step's plan, the design, and the design's
/// root — walking its containers up, so a subtask reports its parent's step. `None` for a task
/// under no design.
///
/// # Errors
/// A database error.
pub fn ancestry_of(conn: &Connection, task: ItemId) -> Result<Option<Ancestry>> {
    let Some(Climb { step, design }) = climb(conn, task)? else {
        return Ok(None);
    };
    let step = match step {
        Some((id, step)) => {
            plan_of_step(conn, id)?.map(|(plan, number)| StepPlace { step, number, plan })
        }
        None => None,
    };
    let root_id = design::tree::root_of(conn, design.0)?;
    let root = if root_id == design.0 {
        None
    } else {
        item::get(conn, root_id)?.map(named)
    };
    Ok(Some(Ancestry {
        step,
        design: design.1,
        root,
    }))
}

/// The design (and plan step) task `task` is contained under, walking its containers up; `None`
/// for a task under no design.
///
/// # Errors
/// A database error.
pub fn place_of(conn: &crate::Conn<'_>, task: ItemId) -> Result<Option<TaskPlace>> {
    let Some(Climb { step, design }) = climb(conn, task)? else {
        return Ok(None);
    };
    let (design_item, design) = design;
    let Some((step_id, step)) = step else {
        return Ok(Some(TaskPlace {
            design: (design.uid, design.text),
            plan: None,
            step: None,
            spans: Vec::new(),
        }));
    };
    let plan = plan_of_step(conn, step_id)?.map(|(p, _)| (p.uid, p.text));
    let (doc, _) = design::load(conn, design_item)?;
    let spans = span_views(conn, design_item, &doc)?
        .into_iter()
        .filter(|s| s.steps.contains(&step.uid))
        .collect();
    Ok(Some(TaskPlace {
        design: (design.uid, design.text),
        plan,
        step: Some((step.uid, step.text)),
        spans,
    }))
}

/// The most open tasks a plan step — a **sprint**, as people are shown it — holds directly before a
/// new one filed there needs a reason ([`check_step_capacity`]). A sprint is an ordered, finishable
/// batch of about 5 to 10 tasks toward its milestone's goal (a plan is shown as a milestone); one
/// that only accumulates — every task filed under the sprint of whatever surfaced it — stops
/// grouping anything, and its milestone's progress stops meaning anything. 10 is the top of the
/// operator's "about 5 to 10": the 11th open task is refused. The one constant: the refusal,
/// `kb.health`'s oversized sprints and every plan view's `cap` read it, so no surface restates it.
pub const SPRINT_OPEN_CAP: usize = 10;
/// The facet a task filed past the cap carries, its value the reason given.
pub const FACET_OVER_CAP: &str = "over-cap";
/// The longest over-cap reason, in bytes.
pub const MAX_OVER_CAP_REASON_BYTES: usize = 200;

/// How many open tasks are filed **directly** under plan step `step`: its containment children of
/// kind `task` whose status is not terminal (NULL-safe). Subtasks are not counted — splitting a task
/// is not drift. One indexed count (`idx_containment_parent`), so it fits a write's budget on the
/// writer thread: measured at 0.29 ms a call on a synthetic store the size of the real one (233
/// steps, 3,560 tasks, release build, a loaded machine; `task::cap_tests::step_cap_cost`), against
/// the writer's 5 ms.
///
/// # Errors
/// A database error.
pub fn open_tasks_of_step(conn: &Connection, step: ItemId) -> Result<usize> {
    let n: i64 = conn
        .prepare_cached(concat!(
            "SELECT COUNT(*) FROM containment c JOIN items i ON i.id = c.child_item_id
              WHERE c.parent_item_id = ?1 AND i.kind = 'task' AND ",
            jkb_types::sql_not_terminal!("i.status")
        ))?
        .query_row([step.get()], |r| r.get(0))?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// How many non-terminal tasks design `design` holds: its one-offs and the tasks under its plans'
/// steps, subtasks included, depth first through tasks as [`list`] lists them, and never a nested
/// child design's. [`Plans::open_tasks`] in one `COUNT`, without building a plan view: what the
/// design list's review bars read per design. Archived plans are counted too; they hold only
/// terminal tasks, so the number is the one `list(design, false)` gives.
///
/// # Errors
/// A database error.
pub fn open_task_count(conn: &Connection, design: ItemId) -> Result<u64> {
    let n: i64 = conn
        .prepare_cached(concat!(
            "WITH RECURSIVE
               roots(id) AS (
                 SELECT c.child_item_id FROM containment c
                   JOIN items t ON t.id = c.child_item_id AND t.kind = 'task'
                  WHERE c.parent_item_id = ?1
                 UNION
                 SELECT c3.child_item_id FROM containment c1
                   JOIN items p ON p.id = c1.child_item_id AND p.kind = ?2
                   JOIN containment c2 ON c2.parent_item_id = p.id
                   JOIN items s ON s.id = c2.child_item_id AND s.kind = ?3
                   JOIN containment c3 ON c3.parent_item_id = s.id
                   JOIN items t ON t.id = c3.child_item_id AND t.kind = 'task'
                  WHERE c1.parent_item_id = ?1
               ),
               below(id, depth) AS (
                 SELECT id, 0 FROM roots
                 UNION
                 SELECT c.child_item_id, b.depth + 1 FROM containment c
                   JOIN below b ON c.parent_item_id = b.id
                   JOIN items t ON t.id = c.child_item_id AND t.kind = 'task'
                  WHERE b.depth < 64
               )
             SELECT COUNT(DISTINCT b.id) FROM below b JOIN items i ON i.id = b.id WHERE ",
            jkb_types::sql_not_terminal!("i.status")
        ))?
        .query_row(params![design.get(), PLAN_KIND, STEP_KIND], |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// **The one rule** of the step cap, behind `task::create` and `task::move_under`: may a task be
/// filed directly under `parent`? Only a plan step is judged — a task parent makes a subtask, and a
/// repo's triage step ([`is_triage_step_uid`]) is the operator's to empty — and only once it holds
/// [`SPRINT_OPEN_CAP`] open tasks ([`open_tasks_of_step`]). Then [`OverCap::Refuse`] is refused,
/// [`OverCap::Reason`] passes and answers the reason, which the caller records as the tag
/// `over-cap=<reason>` in the same transaction, and [`OverCap::Exempt`] passes and records nothing.
///
/// A reason is held to being non-blank and at most [`MAX_OVER_CAP_REASON_BYTES`] wherever it is
/// given, so a malformed one is refused the same way under the cap and over it.
///
/// [`OverCap::Refuse`]: crate::task::OverCap::Refuse
/// [`OverCap::Reason`]: crate::task::OverCap::Reason
/// [`OverCap::Exempt`]: crate::task::OverCap::Exempt
///
/// # Errors
/// [`crate::Error::StepFull`] for a full step and no reason; a validation error for a blank or
/// overlong reason; otherwise a database error.
pub fn check_step_capacity(
    conn: &Connection,
    parent: ItemId,
    over: &crate::task::OverCap,
) -> Result<Option<String>> {
    use crate::task::OverCap;
    let reason = match over {
        OverCap::Reason(r) => {
            let r = r.trim();
            if r.is_empty() {
                return Err(invalid(
                    "an over-cap reason with some text: say why this task belongs in a full step",
                ));
            }
            if r.len() > MAX_OVER_CAP_REASON_BYTES {
                return Err(invalid(format!(
                    "an over-cap reason of at most {MAX_OVER_CAP_REASON_BYTES} bytes ({} given)",
                    r.len()
                )));
            }
            Some(r.to_owned())
        }
        OverCap::Refuse | OverCap::Exempt => None,
    };
    let Some(step) = item::get(conn, parent)? else {
        return Ok(None);
    };
    if step.kind != STEP_KIND || is_triage_step_uid(&step.uid) {
        return Ok(None);
    }
    let open = open_tasks_of_step(conn, parent)?;
    if open < SPRINT_OPEN_CAP {
        return Ok(None);
    }
    match over {
        OverCap::Refuse => {
            let plan = plan_of_step(conn, parent)?.map(|(p, _)| p);
            Err(crate::Error::StepFull {
                step_text: item::first_nonblank(step.content.as_deref().unwrap_or_default())
                    .to_owned(),
                step_uid: step.uid,
                plan_uid: plan.as_ref().map(|p| p.uid.clone()).unwrap_or_default(),
                plan_title: plan
                    .map(|p| item::first_nonblank(&p.text).to_owned())
                    .unwrap_or_default(),
                open,
                cap: SPRINT_OPEN_CAP,
            })
        }
        OverCap::Reason(_) => Ok(reason),
        OverCap::Exempt => Ok(None),
    }
}

/// A plan step (a sprint) at or over [`SPRINT_OPEN_CAP`] open tasks, as `kb.health` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepLoad {
    /// The step's uid.
    pub uid: String,
    /// Its text.
    pub title: String,
    /// Its design's uid (empty for a step under no design).
    pub design: String,
    /// Its design's title (empty for a step under no design).
    pub design_title: String,
    /// Its plan's (milestone's) title (empty for a step no plan holds).
    pub plan_title: String,
    /// How many open tasks are filed directly under it.
    pub open: usize,
    /// How many of those carry an `over-cap=` reason.
    pub over_cap: usize,
    /// It is a repo's triage step: never capped, the operator's to empty.
    pub triage: bool,
}

/// Every plan step holding at least [`SPRINT_OPEN_CAP`] open tasks directly — triage steps included,
/// marked as such — largest first, then by uid. One grouped count over containment.
///
/// # Errors
/// A database error.
pub fn overloaded_steps(conn: &Connection) -> Result<Vec<StepLoad>> {
    let mut stmt = conn.prepare_cached(concat!(
        "SELECT s.id, s.uid, COALESCE(s.content, ''), COUNT(*),
                COALESCE(SUM(EXISTS (SELECT 1 FROM tag_applications t
                                      WHERE t.item_id = i.id AND t.facet = ?2)), 0)
           FROM items s
           JOIN containment c ON c.parent_item_id = s.id
           JOIN items i ON i.id = c.child_item_id
          WHERE s.kind = '",
        step_kind!(),
        "' AND i.kind = 'task' AND ",
        jkb_types::sql_not_terminal!("i.status"),
        " GROUP BY s.id HAVING COUNT(*) >= ?1
          ORDER BY COUNT(*) DESC, s.uid"
    ))?;
    let cap = i64::try_from(SPRINT_OPEN_CAP).unwrap_or(i64::MAX);
    let rows = stmt
        .query_map(params![cap, FACET_OVER_CAP], |r| {
            Ok((
                ItemId::new(r.get(0)?),
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, uid, title, open, over_cap) in rows {
        let (design, design_title) = match design_of_step(conn, id, &uid) {
            Ok(d) => item::get(conn, d)?
                .map(|m| {
                    let title = item::first_nonblank(m.content.as_deref().unwrap_or_default());
                    (m.uid.clone(), title.to_owned())
                })
                .unwrap_or_default(),
            Err(_) => (String::new(), String::new()),
        };
        let plan_title = plan_of_step(conn, id)?
            .map(|(p, _)| item::first_nonblank(&p.text).to_owned())
            .unwrap_or_default();
        out.push(StepLoad {
            triage: is_triage_step_uid(&uid),
            uid,
            title,
            design,
            design_title,
            plan_title,
            open: usize::try_from(open).unwrap_or(0),
            over_cap: usize::try_from(over_cap).unwrap_or(0),
        });
    }
    Ok(out)
}

/// Stage an approved span into a plan step: a `stages` edge (D53.6). STAGED is derived from it.
///
/// # Errors
/// An unknown span or step, a span whose derived state is PROPOSED (not, or no longer, approved),
/// or a database error.
pub fn stage(
    conn: &Connection,
    meta: &WriteMeta,
    span_uid: &str,
    step_uid: &str,
) -> Result<SpanView> {
    let (span, design, design_uid) = design::span_item(conn, span_uid)?;
    let step = item::id_for_uid(conn, step_uid)?
        .ok_or_else(|| not_found(format!("no sprint `{step_uid}`")))?;
    let kind = item::get(conn, step)?.map(|m| m.kind).unwrap_or_default();
    if kind != STEP_KIND {
        return Err(invalid(format!(
            "`{step_uid}` is a {kind}, not a sprint ({STEP_KIND})"
        )));
    }
    if design::tree::root_of(conn, design_of_step(conn, step, step_uid)?)?
        != design::tree::root_of(conn, design)?
    {
        return Err(invalid(format!(
            "sprint {step_uid} belongs to another design's milestone: a span is staged only into \
             a sprint of its own design's tree ({design_uid})"
        )));
    }
    let current = design::span_now(&crate::Conn::of(conn, meta), &span, design)?;
    if current.state == design::SpanState::Proposed {
        return Err(invalid(format!(
            "span {span_uid} is PROPOSED: only approved words are staged — approve it first (`jkb \
             design approve {span_uid} --base <token>`)"
        )));
    }
    crate::edge::link(conn, meta, span.id, step, EdgeType::Stages, None)?;
    let staged = design::span_now(&crate::Conn::of(conn, meta), &span, design)?;
    design::announce_span(conn, meta, &design_uid, &staged)?;
    Ok(staged)
}

/// The namespaces whose metadata maps their new tasks ([`PLAN_STEP_KEY`]) to a plan step
/// anywhere under `design` — its own plans' or a nested design's — by path.
pub(crate) fn namespaces_mapped_into(conn: &Connection, design: ItemId) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(concat!(
        "WITH RECURSIVE under(id) AS (
             SELECT child_item_id FROM containment WHERE parent_item_id = ?1
             UNION
             SELECT c.child_item_id FROM containment c JOIN under u ON c.parent_item_id = u.id
         )
         SELECT n.path FROM namespaces n
          WHERE json_valid(n.metadata)
            AND json_extract(n.metadata, '$.' || ?2) IN (
                SELECT i.uid FROM under u JOIN items i ON i.id = u.id WHERE i.kind = '",
        step_kind!(),
        "')
          ORDER BY n.path",
    ))?;
    let paths = stmt
        .query_map(params![design.get(), PLAN_STEP_KEY], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(paths)
}

/// A task's repo from what it sits under: when it is under a design (`under_design` is that
/// design's primary namespace), the design's repo — the segment after `designs/`, none for a design
/// placed nowhere — else its own namespace's ([`crate::mount::repo_of_namespace`]). **The one rule**
/// [`repo_of_task`] and [`crate::board`] both read.
#[must_use]
pub fn repo_from(
    under_design: Option<Option<&str>>,
    task_namespace: Option<&str>,
) -> Option<String> {
    match under_design {
        Some(design_namespace) => design_namespace.and_then(design::export::repo_in),
        None => task_namespace.and_then(crate::mount::repo_of_namespace),
    }
}

/// The repo `task` belongs to: its design's repo when it sits under a design, else its
/// namespace's ([`repo_from`]). `None` for a task under neither. It answers for a plan step too
/// (the walk starts at the item itself): a step's repo is its design's.
///
/// # Errors
/// A database error.
pub fn repo_of_task(conn: &Connection, task: ItemId) -> Result<Option<String>> {
    Ok(repos_of_tasks(conn, &[task])?.remove(&task).flatten())
}

/// [`repo_of_task`] for each of `tasks`, in one statement however many there are or however deep
/// they sit: each task's containers walked up to the nearest design (the walk
/// [`home_of`] makes, bounded alike), that design's primary namespace, and the task's own
/// first namespace. Every task named is in the answer.
///
/// # Errors
/// A database error.
pub fn repos_of_tasks(
    conn: &Connection,
    tasks: &[ItemId],
) -> Result<HashMap<ItemId, Option<String>>> {
    if tasks.is_empty() {
        return Ok(HashMap::new());
    }
    let ids = serde_json::to_string(&tasks.iter().map(|t| t.get()).collect::<Vec<_>>())
        .map_err(|e| invalid(format!("task ids do not serialize: {e}")))?;
    // `up` is each task's containers, nearest first, stopping past the first design (as
    // `home_of`'s walk returns there) and at a container with no item row.
    let mut stmt = conn.prepare_cached(
        "WITH RECURSIVE
           up(task, at, depth, kind) AS (
             SELECT j.value, j.value, 0, NULL FROM json_each(?1) j
             UNION ALL
             SELECT up.task, c.parent_item_id, up.depth + 1, i.kind
               FROM up
               JOIN containment c ON c.child_item_id = up.at
               JOIN items i ON i.id = c.parent_item_id
              WHERE up.depth < 128 AND (up.kind IS NULL OR up.kind <> ?2)
           ),
           homes(task, design) AS (
             SELECT task, at FROM up WHERE depth > 0 AND kind = ?2
           )
         SELECT j.value, h.design,
                (SELECT n.path FROM placements p JOIN namespaces n ON n.id = p.namespace_id
                  WHERE p.item_id = h.design AND p.role = 'primary' LIMIT 1),
                (SELECT n.path FROM placements p JOIN namespaces n ON n.id = p.namespace_id
                  WHERE p.item_id = j.value
                  ORDER BY (p.role = 'primary') DESC, p.position LIMIT 1)
           FROM json_each(?1) j LEFT JOIN homes h ON h.task = j.value",
    )?;
    let rows = stmt.query_map(rusqlite::params![ids, design::KIND], |r| {
        Ok((
            ItemId::new(r.get(0)?),
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (task, design, design_ns, task_ns) = row?;
        let under_design = design.map(|_| design_ns.as_deref());
        out.insert(task, repo_from(under_design, task_ns.as_deref()));
    }
    Ok(out)
}

#[cfg(test)]
mod open_tasks_tests {
    use super::{PlanTask, PlanView, Plans, StepView};

    fn task(uid: &str, status: Option<&str>) -> PlanTask {
        PlanTask {
            uid: uid.to_owned(),
            title: uid.to_owned(),
            status: status.map(str::to_owned),
            priority: None,
            depth: 0,
            claimed_by: None,
            strategy: "default:design-reviewed".to_owned(),
            found_in: Vec::new(),
        }
    }

    fn plan(uid: &str, archived: bool, steps: Vec<Vec<PlanTask>>) -> PlanView {
        PlanView {
            uid: uid.to_owned(),
            title: uid.to_owned(),
            design: "design:d".to_owned(),
            archived,
            steps: steps
                .into_iter()
                .enumerate()
                .map(|(i, tasks)| StepView {
                    uid: format!("step:{uid}-{i}"),
                    text: "s".to_owned(),
                    spans: Vec::new(),
                    changed_since_staged: false,
                    finished: false,
                    open: 0,
                    cap: None,
                    tasks,
                })
                .collect(),
        }
    }

    #[test]
    fn open_tasks_counts_plans_and_one_offs_and_skips_done_and_cancelled() {
        let plans = Plans {
            plans: vec![
                plan(
                    "plan:a",
                    false,
                    vec![
                        vec![task("t1", Some("open")), task("t2", Some("done"))],
                        vec![
                            task("t3", Some("in_progress")),
                            task("t4", Some("cancelled")),
                        ],
                    ],
                ),
                plan(
                    "plan:b",
                    false,
                    vec![vec![task("t5", Some("needs_review"))]],
                ),
            ],
            hidden: 0,
            tasks: vec![task("t6", Some("open")), task("t7", Some("done"))],
        };
        // t1, t3, t5 (needs_review is not terminal) and the one-off t6.
        assert_eq!(plans.open_tasks(), 4);
    }

    #[test]
    fn an_archived_only_listing_has_no_open_tasks() {
        let plans = Plans {
            plans: vec![plan(
                "plan:old",
                true,
                vec![vec![
                    task("t1", Some("done")),
                    task("t2", Some("cancelled")),
                ]],
            )],
            hidden: 0,
            tasks: Vec::new(),
        };
        assert_eq!(plans.open_tasks(), 0);
        let empty = Plans {
            plans: Vec::new(),
            hidden: 1,
            tasks: Vec::new(),
        };
        assert_eq!(empty.open_tasks(), 0);
    }
}

#[cfg(test)]
mod bounded_read_tests {
    use std::collections::BTreeSet;

    use rusqlite::{params, Connection};

    use jkb_types::{EdgeType, ItemId, TaskStatus};

    use super::{unplanned_first, unplanned_first_sql, UNPLANNED_SQL};
    use crate::design::{self, Author};
    use crate::task::{self, NewTask, Under};
    use crate::{containment, ns, reviews, Db};

    /// [`super::own_work`]'s walk before: one arm over the union of every containment row and every
    /// `found_in` edge. The reference the keyed walk must equal.
    const OLD_OWN_WORK_SQL: &str = "WITH RECURSIVE own(id) AS (
             SELECT ?1
             UNION
             SELECT r.child FROM (
                 SELECT parent_item_id AS parent, child_item_id AS child FROM containment
                 UNION ALL
                 SELECT dst_item_id, src_item_id FROM edges WHERE type = ?2
             ) r JOIN own o ON r.parent = o.id
         )
         SELECT id FROM own";

    /// [`unplanned_first`]'s statement before, the reference.
    fn old_unplanned_sql() -> String {
        format!(
            "SELECT i.id, i.uid, i.content, i.status, i.priority,
                    (SELECT n.path FROM placements p JOIN namespaces n ON n.id = p.namespace_id
                      WHERE p.item_id = i.id
                      ORDER BY (p.role = 'primary') DESC, p.position LIMIT 1)
               FROM items i WHERE {UNPLANNED_SQL}
              ORDER BY i.priority IS NULL, i.priority, i.id
              LIMIT ?1"
        )
    }

    /// A step with tasks, subtasks and findings under it, tasks that escaped every step (with and
    /// without a priority, one finished, one with a subtask and a finding of its own, one with a long
    /// body), and a document of chunks. Every task's id.
    fn fixture() -> (Db, Vec<ItemId>) {
        let db = Db::open_in_memory().unwrap();
        let ids = db
            .write_txn("t", |c, m| {
                ns::ensure(c, m, "repos/app")?;
                let d = design::create(c, m, "app", "D", "Body.", &Author::operator())?.uid;
                let p = super::create(c, m, &d, "P", &["s".to_owned()])?;
                let step = crate::item::id_for_uid(c, &p.steps[0].uid)?.unwrap();
                let mut ids = Vec::new();
                let mut new = |c: &Connection, m, uid: &str, under: Under| {
                    let id =
                        task::create(c, m, &NewTask::new(uid.to_owned(), uid.to_owned(), under))?;
                    ids.push(id);
                    Ok::<_, crate::Error>(id)
                };
                let planned = new(c, m, "task:planned", Under::Parent(step))?;
                let sub = new(c, m, "task:planned-sub", Under::Parent(planned))?;
                let finding = new(c, m, "task:planned-finding", Under::Parent(step))?;
                reviews::link_findings(c, m, sub, &[finding])?;
                let mut loose = Vec::new();
                for i in 0..5 {
                    let id = new(c, m, &format!("task:loose-{i}"), Under::Parent(step))?;
                    containment::uncontain(c, m, id)?;
                    loose.push(id);
                }
                task::set_priority(c, m, loose[1], Some(2))?;
                task::set_priority(c, m, loose[3], Some(1))?;
                task::set_status(c, m, loose[4], TaskStatus::Done)?;
                let body = format!("Loose\n\n{}", "a long body ".repeat(2_000));
                crate::item::set_content(c, m, loose[2], &body, None)?;
                let loose_sub = new(c, m, "task:loose-sub", Under::Parent(planned))?;
                containment::uncontain(c, m, loose_sub)?;
                containment::contain(c, m, loose_sub, loose[0], 0)?;
                let loose_finding = new(c, m, "task:loose-finding", Under::Parent(step))?;
                reviews::link_findings(c, m, loose[0], &[loose_finding])?;
                // A finding filed against a finding: its own work too.
                let deeper = new(c, m, "task:deeper-finding", Under::Parent(step))?;
                reviews::link_findings(c, m, loose_finding, &[deeper])?;
                c.execute(
                    "INSERT INTO items (uid, kind, content) VALUES ('document:d', 'document', 'd')",
                    [],
                )?;
                let doc = c.last_insert_rowid();
                for k in 0..3 {
                    c.execute(
                        "INSERT INTO items (uid, kind, content) VALUES (?1, 'chunk', 'text')",
                        [format!("chunk:d-{k}")],
                    )?;
                    let chunk = c.last_insert_rowid();
                    containment::contain(c, m, ItemId::new(chunk), ItemId::new(doc), k)?;
                }
                Ok(ids)
            })
            .unwrap();
        (db, ids)
    }

    fn own(c: &Connection, sql: &str, task: ItemId) -> BTreeSet<i64> {
        c.prepare(sql)
            .unwrap()
            .query_map(params![task.get(), EdgeType::FoundIn.as_str()], |r| {
                r.get(0)
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn plan_lines(c: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let nulls = std::iter::repeat_n(rusqlite::types::Null, stmt.parameter_count());
        stmt.query_map(rusqlite::params_from_iter(nulls), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The keyed walk reaches exactly what the whole-table walk reached, from every task; and it
    /// searches containment and the edges by key, never scanning either.
    #[test]
    fn own_work_matches_the_whole_table_walk_and_searches_by_key() {
        let (db, ids) = fixture();
        db.read(move |c| {
            let mut grew = false;
            for id in &ids {
                let want = own(c, OLD_OWN_WORK_SQL, *id);
                assert_eq!(own(c, super::OWN_WORK_SQL, *id), want, "task {id}");
                grew |= want.len() > 2;
            }
            assert!(
                grew,
                "no task's own work reached past a child: the fixture proves nothing"
            );
            let plan = plan_lines(c, super::OWN_WORK_SQL);
            assert!(
                plan.iter()
                    .any(|l| l.contains("SEARCH c USING COVERING INDEX idx_containment_parent")),
                "the containment arm: {plan:#?}"
            );
            assert!(
                plan.iter()
                    .any(|l| l.starts_with("SEARCH e USING INDEX idx_edges_dst")),
                "the found_in arm: {plan:#?}"
            );
            assert!(
                !plan.iter().any(|l| l.starts_with("SCAN containment")
                    || l.starts_with("SCAN edges")
                    || l.starts_with("SCAN c")
                    || l.starts_with("SCAN e")),
                "the walk scans a table: {plan:#?}"
            );
            Ok(())
        })
        .unwrap();
    }

    type Row = (
        i64,
        String,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<String>,
    );

    fn rows(c: &Connection, sql: &str, limit: i64) -> Vec<Row> {
        c.prepare(sql)
            .unwrap()
            .query_map([limit], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The unplanned listing answers what the row-by-row filter answered, in its order, at every
    /// limit; its filter reads the task index alone, and only the listed tasks' rows are read.
    #[test]
    fn unplanned_first_matches_the_row_filter_and_filters_by_the_task_index() {
        let (db, _) = fixture();
        db.read(|c| {
            let (old, new) = (old_unplanned_sql(), unplanned_first_sql());
            let all = rows(c, &old, -1);
            assert!(all.len() >= 4, "the fixture's unplanned tasks: {all:#?}");
            for limit in [-1, 0, 1, 2, 3, 100] {
                assert_eq!(rows(c, &new, limit), rows(c, &old, limit), "limit {limit}");
            }
            assert_eq!(unplanned_first(c, None)?.len(), all.len());
            let plan = plan_lines(c, &new);
            assert!(
                plan.iter()
                    .any(|l| l.starts_with("SCAN i USING COVERING INDEX idx_items_task_graph")),
                "the unplanned filter: {plan:#?}"
            );
            assert!(
                plan.iter()
                    .any(|l| l.starts_with("SEARCH i USING INTEGER PRIMARY KEY")),
                "the listed rows: {plan:#?}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|l| l.contains("USING INDEX idx_items_kind_status")),
                "the unplanned filter reads a kind range row by row: {plan:#?}"
            );
            Ok(())
        })
        .unwrap();
    }

    /// Every item's id that `pred` (over `i`) holds for, and that its negation holds for.
    fn split(c: &Connection, pred: &str) -> (Vec<i64>, Vec<i64>) {
        let ids = |sql: String| -> Vec<i64> {
            c.prepare(&sql)
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        (
            ids(format!(
                "SELECT i.id FROM items i WHERE {pred} ORDER BY i.id"
            )),
            ids(format!(
                "SELECT i.id FROM items i WHERE NOT {pred} ORDER BY i.id"
            )),
        )
    }

    /// **The upward walk answers as the downward one did**: over the fixture's planned, loose and
    /// finished tasks, subtasks, findings and chunks, plus a task under a note under a step, a task
    /// under a plan directly, and two tasks containing each other (a corrupted cycle, which must
    /// end and count as unplanned), the unplanned predicate and its negation hold for exactly the
    /// items the every-step walk's did.
    #[test]
    fn the_unplanned_walk_answers_as_the_every_step_walk_did() {
        let (db, _) = fixture();
        db.write_txn("t", |c, m| {
            let step = c.query_row(
                "SELECT id FROM items WHERE kind = 'plan_step' LIMIT 1",
                [],
                |r| r.get::<_, i64>(0),
            )?;
            let plan = c.query_row(
                "SELECT id FROM items WHERE kind = 'exec_plan' LIMIT 1",
                [],
                |r| r.get::<_, i64>(0),
            )?;
            let raw = |uid: &str, kind: &str, status: Option<&str>| -> crate::Result<ItemId> {
                c.execute(
                    "INSERT INTO items (uid, kind, status) VALUES (?1, ?2, ?3)",
                    params![uid, kind, status],
                )?;
                Ok(ItemId::new(c.last_insert_rowid()))
            };
            let note = raw("note:under-step", "note", None)?;
            let under_note = raw("task:under-note", "task", Some("open"))?;
            let under_plan = raw("task:under-plan", "task", Some("open"))?;
            let (a, b) = (
                raw("task:cycle-a", "task", Some("open"))?,
                raw("task:cycle-b", "task", Some("in_progress"))?,
            );
            containment::contain(c, m, note, ItemId::new(step), 0)?;
            containment::contain(c, m, under_note, note, 0)?;
            containment::contain(c, m, under_plan, ItemId::new(plan), 0)?;
            for (child, parent) in [(a, b), (b, a)] {
                c.execute(
                    "INSERT INTO containment (child_item_id, parent_item_id) VALUES (?1, ?2)",
                    params![child.get(), parent.get()],
                )?;
            }
            Ok(())
        })
        .unwrap();
        db.read(|c| {
            let (planless, rest) = split(c, UNPLANNED_SQL);
            assert_eq!(
                (planless.clone(), rest),
                split(c, super::UNPLANNED_DOWNWARD_SQL)
            );
            let uids: Vec<String> = planless
                .iter()
                .map(|id| {
                    c.query_row("SELECT uid FROM items WHERE id = ?1", [id], |r| r.get(0))
                        .unwrap()
                })
                .collect();
            for uid in [
                "task:under-plan",
                "task:cycle-a",
                "task:cycle-b",
                "task:loose-0",
            ] {
                assert!(uids.contains(&uid.to_owned()), "{uid} in {uids:?}");
            }
            for uid in ["task:under-note", "task:planned", "task:planned-sub"] {
                assert!(!uids.contains(&uid.to_owned()), "{uid} in {uids:?}");
            }
            Ok(())
        })
        .unwrap();
    }

    /// A store with one step holding `planned` finished tasks and three open ones, and two open
    /// tasks under no step.
    fn history(path: &std::path::Path, planned: usize) {
        let db = Db::open(path).unwrap();
        db.write_txn("t", move |c, m| {
            ns::ensure(c, m, "repos/app")?;
            let d = design::create(c, m, "app", "D", "Body.", &Author::operator())?.uid;
            let p = super::create(c, m, &d, "P", &["s".to_owned()])?;
            let step = crate::item::id_for_uid(c, &p.steps[0].uid)?.unwrap();
            for i in 0..planned + 5 {
                let uid = format!("task:t{i}");
                let id = task::create(c, m, &NewTask::new(uid.clone(), uid, Under::Parent(step)))?;
                if i < planned {
                    task::set_status(c, m, id, TaskStatus::Done)?;
                } else if i >= planned + 3 {
                    containment::uncontain(c, m, id)?;
                }
            }
            Ok(())
        })
        .unwrap();
    }

    /// **The plan pin, and its cost**: the unplanned read searches containment by its key, a level
    /// at a time up from each unfinished task, and walks no step's whole content. A finished task
    /// costs it one entry of the covering kind index it filters by status, never a walk: on four
    /// times the finished work under the step it does at most a few steps more per task added, and
    /// a small part of what the every-step walk, which read every item the step held, grew by.
    #[test]
    fn the_unplanned_walk_is_keyed_and_does_not_walk_finished_work() {
        const ADDED: i64 = 180;
        let dir = tempfile::tempdir().unwrap();
        let (base, grown) = (dir.path().join("base.db"), dir.path().join("grown.db"));
        history(&base, 60);
        history(&grown, 60 + 180);
        let work = |path: &std::path::Path, sql: &'static str| -> i64 {
            crate::plan_audit::steps(path, move |c| {
                let n: i64 = c
                    .query_row(
                        &format!("SELECT count(*) FROM items i WHERE {sql}"),
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(n, 2, "the two tasks under no step");
            })
            .values()
            .sum()
        };
        let new = work(&grown, UNPLANNED_SQL) - work(&base, UNPLANNED_SQL);
        let old = work(&grown, super::UNPLANNED_DOWNWARD_SQL)
            - work(&base, super::UNPLANNED_DOWNWARD_SQL);
        assert!(
            new <= ADDED * 6,
            "the walk grew by {new} VM steps for {ADDED} finished tasks"
        );
        assert!(
            old >= new * 4,
            "the every-step walk grew by {old}, this one by {new}: the fixture proves nothing"
        );
        let db = Db::open(&base).unwrap();
        let plan = db
            .read(|c| {
                Ok(plan_lines(
                    c,
                    &format!("SELECT count(*) FROM items i WHERE {UNPLANNED_SQL}"),
                ))
            })
            .unwrap();
        assert!(
            plan.iter()
                .any(|l| l == "SEARCH containment USING INTEGER PRIMARY KEY (rowid=?)"),
            "the walk's first level: {plan:#?}"
        );
        assert!(
            plan.iter().all(|l| !l.contains("MATERIALIZE")
                && !l.contains("idx_containment_parent")
                && !l.starts_with("SCAN containment")
                && !l.starts_with("SCAN c ")
                && !l.starts_with("SCAN i")),
            "the walk reads a step's content, or a table whole: {plan:#?}"
        );
    }
}
