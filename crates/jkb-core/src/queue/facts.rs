//! What the work queue ranks, and the facts each entry carries: derived from the graph on every
//! read, never stored. Facts are inputs for Claude's reasons and context for the operator; they
//! never decide an order.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use jkb_types::{ItemId, TaskStatus};

use crate::design::{self, export};
use crate::plan;
use crate::plan::snapshot::{Snapshot, Walked};
use crate::{item, reviews, Result};

/// Every unfinished finding (`src`), the task it was found in (`dst`) and its priority: each
/// unfinished task read from `idx_items_task_graph` (V066), never its row, then its `found_in` edges
/// by their source index. Without the index named, `SQLite` read every task's row for its priority,
/// walking each long body's overflow pages.
pub(crate) const FINDINGS_SQL: &str = concat!(
    "SELECT e.src_item_id, e.dst_item_id, s.priority FROM edges e
       JOIN items s INDEXED BY idx_items_task_graph ON s.id = e.src_item_id
      WHERE e.type = 'found_in' AND s.kind = 'task' AND ",
    jkb_types::sql_not_terminal!("s.status")
);

/// What an entry is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// An execution plan (a roadmap plan is one too).
    #[default]
    Plan,
    /// A standalone backlog task: one directly under its repo's Open work › Inbox step.
    Task,
}

impl EntryKind {
    /// The snake-case word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Task => "task",
        }
    }
}

/// An entry's facts, computed from the graph.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facts {
    /// The plan's steps (0 for a task).
    pub steps_total: usize,
    /// Its steps whose tasks are all finished (a step with no tasks is not done).
    pub steps_done: usize,
    /// Its tasks (and subtasks) that are open.
    pub open: usize,
    /// … in progress.
    pub in_progress: usize,
    /// … awaiting review.
    pub needs_review: usize,
    /// Open must-fix review findings (`!p0`/`!p1`) found in its tasks.
    pub must_fix: usize,
    /// Open tasks outside the entry that depend on a task inside it.
    pub unblocks: usize,
    /// The queue entries those dependents belong to, by uid.
    pub unblocks_entries: Vec<String>,
    /// The best (lowest) priority among its unfinished tasks.
    pub best_priority: Option<i64>,
    /// When the plan or task was created.
    pub created_at: String,
    /// A step's staged text has a pending change no one has reviewed.
    pub changed_since_staged: bool,
    /// Its tasks (and subtasks) under the plan's steps that are done or cancelled (0 for a task
    /// entry): what a client's "show finished" control names. Not read by [`Facts::unfinished`],
    /// staleness or the ranking prompt.
    #[serde(default)]
    pub finished: usize,
    /// The tasks filed directly under the plan's steps (its sprints), subtasks not counted (0 for a
    /// task entry): what a one-sprint milestone's progress reads instead of "0 of 1 sprints".
    /// Defaulted, so an older daemon's answer decodes as 0.
    #[serde(default)]
    pub tasks_total: usize,
    /// … of those, the ones done or cancelled.
    #[serde(default)]
    pub tasks_done: usize,
}

impl Facts {
    /// Its unfinished tasks: what "work added or landed" is measured by.
    #[must_use]
    pub const fn unfinished(&self) -> usize {
        self.open + self.in_progress + self.needs_review
    }
}

/// One entry the queue may rank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rankable {
    /// The plan's or task's uid.
    pub uid: String,
    /// Plan or task.
    pub kind: EntryKind,
    /// Its title.
    pub title: String,
    /// The design it is in.
    pub design: Option<String>,
    /// Its repo.
    pub repo: String,
    /// Its facts.
    pub facts: Facts,
    /// Its tasks (and subtasks): a task entry's own first, then its subtasks in order.
    pub tasks: Vec<ItemId>,
}

/// One rankable entry and the tasks it holds, while the facts are being counted.
struct Building {
    entry: Rankable,
    tasks: HashSet<ItemId>,
    /// The tasks in walk order (a task entry's own first).
    order: Vec<ItemId>,
}

fn count(facts: &mut Facts, status: Option<&str>, priority: Option<i64>) {
    match status.and_then(TaskStatus::from_manual_str) {
        Some(TaskStatus::Open) | None => facts.open += 1,
        Some(TaskStatus::InProgress) => facts.in_progress += 1,
        Some(TaskStatus::NeedsReview) => facts.needs_review += 1,
        Some(_) => return,
    }
    if let Some(p) = priority {
        facts.best_priority = Some(facts.best_priority.map_or(p, |b| b.min(p)));
    }
}

/// Every repo's rankable entries, by repo, with their facts:
/// - every live plan whose design's repo is that repo, except its Open work plan — a draft with no
///   tasks included, a plan of a retired design (or one nested in a retired design) not;
/// - every unfinished task directly under that repo's Open work › Inbox step, its subtasks with it.
///
/// Each repo's entries come in design order, then plan order, then the Inbox's tasks in order: the
/// order a new entry is listed in before any ranking places it is the view's (by age).
///
/// # Errors
/// A database error.
pub fn rankable_all(conn: &crate::Conn<'_>) -> Result<BTreeMap<String, Vec<Rankable>>> {
    rankable_in(conn, &Snapshot::read(conn)?)
}

/// [`rankable_all`] over a graph already read: a fixed number of statements whatever its size (the
/// task titles of the Inbox entries in one batch, and the two cross-entry reads).
///
/// # Errors
/// A database error.
pub(crate) fn rankable_in(
    conn: &Connection,
    snap: &Snapshot,
) -> Result<BTreeMap<String, Vec<Rankable>>> {
    // `design::list`'s order and filter: live designs by uid.
    let mut designs: Vec<(i64, &str, Option<&str>)> = snap
        .designs()
        .iter()
        .filter(|(id, _)| !snap.retired(**id))
        .filter_map(|(id, ns)| snap.node(*id).map(|n| (*id, n.uid.as_str(), ns.as_deref())))
        .collect();
    designs.sort_by(|a, b| a.1.cmp(b.1));
    let mut built: Vec<Building> = Vec::new();
    let mut inbox_roots: Vec<(usize, i64)> = Vec::new();
    for (did, duid, ns) in designs {
        let Some(repo) = ns.and_then(export::repo_in) else {
            continue;
        };
        if snap.under_retired(did) {
            continue;
        }
        for pid in snap.of_kind(did, plan::PLAN_KIND) {
            let steps: Vec<i64> = snap.of_kind(pid, design::STEP_KIND).collect();
            // `plan::list`'s archived plans are left out: every step finished, and at least one.
            if !steps.is_empty() && steps.iter().all(|&s| snap.step_finished(s)) {
                continue;
            }
            let (puid, ptitle) = snap.name(pid);
            if plan::is_triage_plan_uid(&puid) {
                for &step in &steps {
                    let (suid, _) = snap.name(step);
                    if plan::is_triage_step_uid(&suid) {
                        inbox_entries(snap, step, duid, &repo, &mut built, &mut inbox_roots);
                    }
                }
                continue;
            }
            let walks: Vec<Vec<Walked>> = steps.iter().map(|&s| snap.tasks_below(s)).collect();
            let status = |t: &Walked| snap.node(t.id).and_then(|n| n.status.as_deref());
            let mut facts = Facts {
                steps_total: steps.len(),
                steps_done: walks
                    .iter()
                    .filter(|w| {
                        !w.is_empty() && w.iter().all(|t| TaskStatus::is_terminal_str(status(t)))
                    })
                    .count(),
                changed_since_staged: steps.iter().any(|&s| snap.changed_since_staged(s)),
                created_at: snap
                    .node(pid)
                    .map(|n| n.created_at.clone())
                    .unwrap_or_default(),
                ..Facts::default()
            };
            let mut tasks = HashSet::new();
            let mut order = Vec::new();
            for t in walks.iter().flatten() {
                let node = snap.node(t.id);
                let terminal = TaskStatus::is_terminal_str(status(t));
                if terminal {
                    facts.finished += 1;
                }
                if t.depth == 0 {
                    facts.tasks_total += 1;
                    if terminal {
                        facts.tasks_done += 1;
                    }
                }
                count(&mut facts, status(t), node.and_then(|n| n.priority));
                if tasks.insert(ItemId::new(t.id)) {
                    order.push(ItemId::new(t.id));
                }
            }
            built.push(Building {
                tasks,
                order,
                entry: Rankable {
                    uid: puid,
                    kind: EntryKind::Plan,
                    title: ptitle,
                    design: Some(duid.to_owned()),
                    repo: repo.clone(),
                    facts,
                    tasks: Vec::new(),
                },
            });
        }
    }
    // The Inbox entries' titles: their first content lines, read in one batch.
    let ids: Vec<ItemId> = inbox_roots.iter().map(|(_, id)| ItemId::new(*id)).collect();
    let metas = item::get_many(conn, &ids)?;
    for (i, id) in inbox_roots {
        if let Some(m) = metas.get(&ItemId::new(id)) {
            built[i].entry.title = item::title_of(m);
        }
    }
    cross_entry_facts(conn, &mut built)?;
    let mut out: BTreeMap<String, Vec<Rankable>> = BTreeMap::new();
    for mut b in built {
        b.entry.tasks = b.order;
        out.entry(b.entry.repo.clone()).or_default().push(b.entry);
    }
    Ok(out)
}

/// The unfinished tasks directly under an Open work plan's Inbox step, each with its subtasks. Each
/// entry's title is filled in later, in one batch (`inbox_roots`: its index and the root task).
fn inbox_entries(
    snap: &Snapshot,
    step: i64,
    design: &str,
    repo: &str,
    built: &mut Vec<Building>,
    inbox_roots: &mut Vec<(usize, i64)>,
) {
    let walk = snap.tasks_below(step);
    let mut i = 0;
    while i < walk.len() {
        let root = walk[i];
        let mut end = i + 1;
        while end < walk.len() && walk[end].depth > root.depth {
            end += 1;
        }
        let root_node = snap.node(root.id);
        let root_status = root_node.and_then(|n| n.status.as_deref());
        if root.depth == 0 && !TaskStatus::is_terminal_str(root_status) {
            let mut facts = Facts {
                created_at: root_node.map(|n| n.created_at.clone()).unwrap_or_default(),
                ..Facts::default()
            };
            let mut tasks = HashSet::new();
            let mut order = Vec::new();
            for t in &walk[i..end] {
                let n = snap.node(t.id);
                count(
                    &mut facts,
                    n.and_then(|n| n.status.as_deref()),
                    n.and_then(|n| n.priority),
                );
                if tasks.insert(ItemId::new(t.id)) {
                    order.push(ItemId::new(t.id));
                }
            }
            inbox_roots.push((built.len(), root.id));
            built.push(Building {
                tasks,
                order,
                entry: Rankable {
                    uid: root_node.map(|n| n.uid.clone()).unwrap_or_default(),
                    kind: EntryKind::Task,
                    title: String::new(),
                    design: Some(design.to_owned()),
                    repo: repo.to_owned(),
                    facts,
                    tasks: Vec::new(),
                },
            });
        }
        i = end;
    }
}

/// The facts that look across entries: what each unblocks, and its open must-fix findings.
fn cross_entry_facts(conn: &Connection, built: &mut [Building]) -> Result<()> {
    let mut owner: HashMap<ItemId, usize> = HashMap::new();
    for (i, b) in built.iter().enumerate() {
        for t in &b.tasks {
            owner.insert(*t, i);
        }
    }
    // Open tasks that depend on something: (dependent, dependency).
    let mut stmt = conn.prepare_cached(concat!(
        "SELECT e.src_item_id, e.dst_item_id FROM edges e JOIN items s ON s.id = e.src_item_id
          WHERE e.type = 'depends_on' AND s.kind = 'task' AND ",
        jkb_types::sql_not_terminal!("s.status")
    ))?;
    let deps = stmt
        .query_map([], |r| Ok((ItemId::new(r.get(0)?), ItemId::new(r.get(1)?))))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut dependents: Vec<HashSet<ItemId>> = vec![HashSet::new(); built.len()];
    let mut named: Vec<Vec<String>> = vec![Vec::new(); built.len()];
    for (src, dst) in deps {
        let Some(&e) = owner.get(&dst) else { continue };
        if built[e].tasks.contains(&src) {
            continue;
        }
        dependents[e].insert(src);
        if let Some(&other) = owner.get(&src) {
            let uid = built[other].entry.uid.clone();
            if !named[e].contains(&uid) {
                named[e].push(uid);
            }
        }
    }
    // Unfinished findings and the tasks they were found in.
    let mut stmt = conn.prepare_cached(FINDINGS_SQL)?;
    let findings = stmt
        .query_map([], |r| {
            Ok((
                ItemId::new(r.get(0)?),
                ItemId::new(r.get(1)?),
                r.get::<_, Option<i64>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut must_fix: Vec<HashSet<ItemId>> = vec![HashSet::new(); built.len()];
    for (finding, origin, priority) in findings {
        if !reviews::is_must_fix(priority) {
            continue;
        }
        if let Some(&e) = owner.get(&origin) {
            must_fix[e].insert(finding);
        }
    }
    for (i, b) in built.iter_mut().enumerate() {
        b.entry.facts.unblocks = dependents[i].len();
        named[i].sort();
        b.entry.facts.unblocks_entries = std::mem::take(&mut named[i]);
        b.entry.facts.must_fix = must_fix[i].len();
    }
    Ok(())
}
