//! What the work queue ranks, and the facts each entry carries: derived from the graph on every
//! read, never stored. Facts are inputs for Claude's reasons and context for the operator; they
//! never decide an order.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use jkb_types::{ItemId, TaskStatus};

use crate::design::{self, export, plan};
use crate::{item, reviews, Result};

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
}

/// One rankable entry and the tasks it holds, while the facts are being counted.
struct Building {
    entry: Rankable,
    tasks: HashSet<ItemId>,
}

/// Whether `design` or any design it is nested in is retired.
fn under_retired(conn: &Connection, design: ItemId) -> Result<bool> {
    let mut at = Some(design);
    while let Some(d) = at {
        if design::retired_item(conn, d)? {
            return Ok(true);
        }
        at = design::tree::parent_of(conn, d)?;
    }
    Ok(false)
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

fn task_ids(conn: &Connection, tasks: &[&plan::PlanTask]) -> Result<HashSet<ItemId>> {
    let mut out = HashSet::new();
    for t in tasks {
        if let Some(id) = item::id_for_uid(conn, &t.uid)? {
            out.insert(id);
        }
    }
    Ok(out)
}

fn created_at(conn: &Connection, uid: &str) -> Result<String> {
    Ok(match item::id_for_uid(conn, uid)? {
        Some(id) => item::get(conn, id)?
            .map(|m| m.created_at)
            .unwrap_or_default(),
        None => String::new(),
    })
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
pub fn rankable_all(conn: &Connection) -> Result<BTreeMap<String, Vec<Rankable>>> {
    let mut built: Vec<Building> = Vec::new();
    for d in design::list(conn, None, false)? {
        let Some(repo) = d.namespace.as_deref().and_then(export::repo_in) else {
            continue;
        };
        let did = design::design_id(conn, &d.uid)?;
        if under_retired(conn, did)? {
            continue;
        }
        for p in plan::list(conn, &d.uid, false)?.plans {
            if plan::is_triage_plan_uid(&p.uid) {
                inbox_entries(conn, &p, &d.uid, &repo, &mut built)?;
                continue;
            }
            let mut facts = Facts {
                steps_total: p.steps.len(),
                steps_done: p
                    .steps
                    .iter()
                    .filter(|s| {
                        !s.tasks.is_empty()
                            && s.tasks
                                .iter()
                                .all(|t| TaskStatus::is_terminal_str(t.status.as_deref()))
                    })
                    .count(),
                changed_since_staged: p.steps.iter().any(|s| s.changed_since_staged),
                created_at: created_at(conn, &p.uid)?,
                ..Facts::default()
            };
            let tasks: Vec<&plan::PlanTask> = p.tasks().collect();
            for t in &tasks {
                count(&mut facts, t.status.as_deref(), t.priority);
            }
            built.push(Building {
                tasks: task_ids(conn, &tasks)?,
                entry: Rankable {
                    uid: p.uid.clone(),
                    kind: EntryKind::Plan,
                    title: p.title.clone(),
                    design: Some(d.uid.clone()),
                    repo: repo.clone(),
                    facts,
                },
            });
        }
    }
    cross_entry_facts(conn, &mut built)?;
    let mut out: BTreeMap<String, Vec<Rankable>> = BTreeMap::new();
    for b in built {
        out.entry(b.entry.repo.clone()).or_default().push(b.entry);
    }
    Ok(out)
}

/// The unfinished tasks directly under an Open work plan's Inbox step, each with its subtasks.
fn inbox_entries(
    conn: &Connection,
    p: &plan::PlanView,
    design: &str,
    repo: &str,
    built: &mut Vec<Building>,
) -> Result<()> {
    for step in p.steps.iter().filter(|s| plan::is_triage_step_uid(&s.uid)) {
        let mut i = 0;
        while i < step.tasks.len() {
            let root = &step.tasks[i];
            let mut end = i + 1;
            while end < step.tasks.len() && step.tasks[end].depth > root.depth {
                end += 1;
            }
            if root.depth == 0 && !TaskStatus::is_terminal_str(root.status.as_deref()) {
                let tree: Vec<&plan::PlanTask> = step.tasks[i..end].iter().collect();
                let mut facts = Facts {
                    created_at: created_at(conn, &root.uid)?,
                    ..Facts::default()
                };
                for t in &tree {
                    count(&mut facts, t.status.as_deref(), t.priority);
                }
                built.push(Building {
                    tasks: task_ids(conn, &tree)?,
                    entry: Rankable {
                        uid: root.uid.clone(),
                        kind: EntryKind::Task,
                        title: root.title.clone(),
                        design: Some(design.to_owned()),
                        repo: repo.to_owned(),
                        facts,
                    },
                });
            }
            i = end;
        }
    }
    Ok(())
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
    let mut stmt = conn.prepare_cached(concat!(
        "SELECT e.src_item_id, e.dst_item_id, s.priority FROM edges e
           JOIN items s ON s.id = e.src_item_id
          WHERE e.type = 'found_in' AND s.kind = 'task' AND ",
        jkb_types::sql_not_terminal!("s.status")
    ))?;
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
