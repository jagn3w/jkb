//! One read of the design graph that the work queue, the board and the work states share: the
//! containment table, every design, plan, step and task with the facts they read, in a **fixed
//! number of batched statements** whatever the size of the graph.
//!
//! Before it, the queue's [`crate::queue::rankable_all`] asked the database per design (its id, a
//! retired walk two statements a level), per plan (its creation time, its steps, each step's
//! tasks), and per task (its id, its claim, its strategy): on the order of a thousand statements a
//! read, every one of them on the writer thread when a queue write re-read the view. Everything a
//! reader needs from the graph is here instead; the walks are over the maps, never statements.
//!
//! The one exception is a step's **changed since staged** ([`Snapshot::changed_steps`]): it needs a
//! design's spans read against its text, so it costs one span analysis per design that stages a span
//! into one of its own steps — bounded by the designs, never by the tasks or entries.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::Connection;

use jkb_types::{EdgeType, TaskStatus};

use crate::design::{self, KIND, RETIRED, STEP_KIND};
use crate::plan;
use crate::{item, Result};

/// The deepest containment walk followed: containment is a tree, so this only stops a corrupted
/// table from recursing without end (the bound `plan::tasks_below` keeps).
const MAX_DEPTH: u32 = 64;

/// The kind of a task item.
const TASK_KIND: &str = "task";

/// Every containment edge, in each parent's child order: a walk of `idx_containment_parent` alone,
/// which carries the child (the table's rowid), so it neither sorts nor reads a row.
pub(crate) const CONTAINMENT_SQL: &str = "SELECT parent_item_id, child_item_id
       FROM containment INDEXED BY idx_containment_parent
      ORDER BY parent_item_id, position, child_item_id";

/// The kind of every item that is not a chunk (`?1`): two ranges of `idx_items_kind_status` either
/// side of it, read from the index alone. A chunk is the one kind that grows with the ingested
/// text, and the only one this leaves out.
const KINDS_SQL: &str =
    "SELECT id, kind FROM items INDEXED BY idx_items_kind_status WHERE kind < ?1
     UNION ALL
     SELECT id, kind FROM items INDEXED BY idx_items_kind_status WHERE kind > ?1";

/// The designs, plans and steps (`?1`-`?3`), with their content when `?4`: few, and their content is
/// what a plan view names them by.
const GRAPH_NODES_SQL: &str = "SELECT id, uid, kind,
            CASE WHEN NOT ?4 THEN '' ELSE COALESCE(content, '') END,
            status, priority, created_at, resolution
       FROM items WHERE kind IN (?1, ?2, ?3)";

/// Every task's node, read from `idx_items_task_graph` (V066) alone: a task's body sits before the
/// columns read here, so a read of its row walks the body's overflow pages.
const TASKS_SQL: &str = "SELECT id, uid, status, priority, created_at, resolution
       FROM items INDEXED BY idx_items_task_graph WHERE kind = 'task'";

/// One item of a kind the graph reads (design, plan, step, task).
#[derive(Debug, Clone, Default)]
pub(crate) struct Node {
    /// Its uid.
    pub uid: String,
    /// Its kind.
    pub kind: String,
    /// Its content — kept for designs, plans and steps only (a task's body can be long; its title is
    /// read for the few tasks that need one).
    pub content: String,
    /// Its status (tasks).
    pub status: Option<String>,
    /// Its priority (tasks).
    pub priority: Option<i64>,
    /// When it was created.
    pub created_at: String,
    /// Its resolution: a retired design's is [`RETIRED`].
    pub resolution: Option<String>,
}

/// A task in a step's (or a design's) tasks-only walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Walked {
    /// The task.
    pub id: i64,
    /// Its depth under the walk's root: 0 for the root's own task.
    pub depth: u32,
    /// The top task above it (itself at the top).
    pub top: i64,
}

/// The design graph, read once.
pub(crate) struct Snapshot {
    /// Each parent's children in containment order, with their kinds.
    children: HashMap<i64, Vec<(i64, String)>>,
    /// Each child's parent.
    parent: HashMap<i64, i64>,
    /// Every design, plan, step and task.
    nodes: HashMap<i64, Node>,
    /// Each design's primary namespace.
    design_ns: HashMap<i64, Option<String>>,
    /// The items `task.review_file` filed.
    review_filed: HashSet<i64>,
    /// The steps a span of their own design is staged into, with a pending change.
    changed: HashSet<i64>,
}

impl Snapshot {
    /// Read the graph: seven statements, plus one span analysis per design that stages a span into
    /// one of its own steps.
    ///
    /// # Errors
    /// A database error, or a design whose text does not load.
    pub(crate) fn read(conn: &crate::Conn<'_>) -> Result<Self> {
        let mut snap = Self::read_graph(conn, true)?;
        snap.changed = snap.read_changed(conn)?;
        Ok(snap)
    }

    /// The graph's statements, with each design's, plan's and step's content when `content` (a
    /// test reads it without, to compare the nodes with the reference read's).
    ///
    /// None of them reads an item's row for a chunk or a task: containment is read from its covering
    /// index ([`CONTAINMENT_SQL`]), a child's kind from the kind index of every item that is not a
    /// chunk ([`KINDS_SQL`]), and the tasks from their covering index ([`TASKS_SQL`]). Before, one
    /// join loaded an item row per contained chunk only to read its kind, and the node read walked
    /// every task body's overflow pages to reach the columns stored after it: in a store of four
    /// onboarded repositories, seconds a read, and the page cache every other statement waited on.
    fn read_graph(conn: &Connection, content: bool) -> Result<Self> {
        // Every item that is not a chunk, with its kind: a child missing here is a chunk, since
        // `containment.child_item_id` references `items` (foreign keys on), so every child is an
        // item.
        let kinds: HashMap<i64, String> = conn
            .prepare_cached(KINDS_SQL)?
            .query_map([item::CHUNK_KIND], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut children: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
        let mut parent = HashMap::new();
        {
            let mut stmt = conn.prepare_cached(CONTAINMENT_SQL)?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (p, child) = row?;
                let kind = kinds
                    .get(&child)
                    .map_or(item::CHUNK_KIND, String::as_str)
                    .to_owned();
                parent.insert(child, p);
                children.entry(p).or_default().push((child, kind));
            }
        }
        let mut nodes = HashMap::new();
        {
            let mut stmt = conn.prepare_cached(GRAPH_NODES_SQL)?;
            let rows = stmt.query_map(
                rusqlite::params![KIND, plan::PLAN_KIND, STEP_KIND, content],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        Node {
                            uid: r.get(1)?,
                            kind: r.get(2)?,
                            content: r.get(3)?,
                            status: r.get(4)?,
                            priority: r.get(5)?,
                            created_at: r.get(6)?,
                            resolution: r.get(7)?,
                        },
                    ))
                },
            )?;
            for row in rows {
                let (id, node) = row?;
                nodes.insert(id, node);
            }
            let mut stmt = conn.prepare_cached(TASKS_SQL)?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    Node {
                        uid: r.get(1)?,
                        kind: TASK_KIND.to_owned(),
                        content: String::new(),
                        status: r.get(2)?,
                        priority: r.get(3)?,
                        created_at: r.get(4)?,
                        resolution: r.get(5)?,
                    },
                ))
            })?;
            for row in rows {
                let (id, node) = row?;
                nodes.insert(id, node);
            }
        }
        let design_ns: HashMap<i64, Option<String>> = {
            let mut stmt = conn.prepare_cached(
                "SELECT i.id, (SELECT n.path FROM placements p JOIN namespaces n ON n.id = p.namespace_id
                                WHERE p.item_id = i.id AND p.role = 'primary' LIMIT 1)
                   FROM items i WHERE i.kind = ?1",
            )?;
            let rows = stmt
                .query_map([KIND], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            rows
        };
        let review_filed: HashSet<i64> = {
            let mut stmt = conn.prepare_cached("SELECT DISTINCT item_id FROM review_filings")?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            rows
        };
        Ok(Self {
            children,
            parent,
            nodes,
            design_ns,
            review_filed,
            changed: HashSet::new(),
        })
    }

    /// The steps a span of their own design is staged into that has a pending change: the
    /// `changed_since_staged` the plan view derives ([`plan::StepView`]), from one edge read and one
    /// span analysis per design that stages into its own plans.
    fn read_changed(&self, conn: &crate::Conn<'_>) -> Result<HashSet<i64>> {
        let mut stmt =
            conn.prepare_cached("SELECT src_item_id, dst_item_id FROM edges WHERE type = ?1")?;
        let edges = stmt
            .query_map([EdgeType::Stages.as_str()], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // The design whose spans the plan view filters for a step: the step's plan's design.
        let mut designs: Vec<i64> = Vec::new();
        for (span, step) in edges {
            let owner = self.parent_of(span);
            let step_design = self.parent_of(step).and_then(|p| self.parent_of(p));
            if let (Some(a), Some(b)) = (owner, step_design) {
                if a == b && !designs.contains(&a) {
                    designs.push(a);
                }
            }
        }
        let mut out = HashSet::new();
        for d in designs {
            let Some(node) = self.nodes.get(&d).filter(|n| n.kind == KIND) else {
                continue;
            };
            let steps_of_design: HashMap<&str, i64> = self
                .of_kind(d, plan::PLAN_KIND)
                .flat_map(|p| self.of_kind(p, STEP_KIND))
                .filter_map(|s| self.nodes.get(&s).map(|n| (n.uid.as_str(), s)))
                .collect();
            for span in design::spans(conn, &node.uid)? {
                if span.changes.is_empty() {
                    continue;
                }
                for step_uid in &span.steps {
                    if let Some(&s) = steps_of_design.get(step_uid.as_str()) {
                        out.insert(s);
                    }
                }
            }
        }
        Ok(out)
    }

    /// The item containing `id`.
    pub(crate) fn parent_of(&self, id: i64) -> Option<i64> {
        self.parent.get(&id).copied()
    }

    /// The node `id`, when it is a design, plan, step or task.
    pub(crate) fn node(&self, id: i64) -> Option<&Node> {
        self.nodes.get(&id)
    }

    /// Every task's id, in id order.
    pub(crate) fn task_ids(&self) -> impl Iterator<Item = i64> + '_ {
        let mut ids: Vec<i64> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.kind == "task")
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids.into_iter()
    }

    /// `(uid, content)` of a design, plan or step; empty for anything else.
    pub(crate) fn name(&self, id: i64) -> (String, String) {
        self.nodes
            .get(&id)
            .map(|n| (n.uid.clone(), n.content.clone()))
            .unwrap_or_default()
    }

    /// `(uid, title)` of a design, plan or step: its title as every listing reads it.
    pub(crate) fn titled(&self, id: i64) -> (String, String) {
        let (uid, content) = self.name(id);
        let title = item::title_from(&uid, Some(&content));
        (uid, title)
    }

    /// The children of `parent` of `kind`, in containment order.
    pub(crate) fn of_kind<'a>(
        &'a self,
        parent: i64,
        kind: &'a str,
    ) -> impl Iterator<Item = i64> + 'a {
        self.children
            .get(&parent)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter(move |(_, k)| k == kind)
            .map(|(id, _)| *id)
    }

    /// Every design, by id, with its primary namespace.
    pub(crate) fn designs(&self) -> &HashMap<i64, Option<String>> {
        &self.design_ns
    }

    /// Whether design `id` is retired.
    pub(crate) fn retired(&self, id: i64) -> bool {
        self.nodes
            .get(&id)
            .is_some_and(|n| n.resolution.as_deref() == Some(RETIRED.as_str()))
    }

    /// Whether design `id`, or any design it is nested in, is retired: the walk `rankable_all`
    /// skips a design by.
    pub(crate) fn under_retired(&self, id: i64) -> bool {
        let mut at = Some(id);
        let mut depth = 0;
        while let Some(d) = at {
            if self.retired(d) {
                return true;
            }
            depth += 1;
            if depth > MAX_DEPTH {
                return false;
            }
            at = self
                .parent_of(d)
                .filter(|p| self.nodes.get(p).is_some_and(|n| n.kind == KIND));
        }
        false
    }

    /// The tasks under `parent`, depth first in containment order, through tasks only — the walk
    /// the Plans tab lists a step's tasks by (`plan::tasks_below`).
    pub(crate) fn tasks_below(&self, parent: i64) -> Vec<Walked> {
        let mut out = Vec::new();
        self.walk(parent, 0, None, &mut out);
        out
    }

    fn walk(&self, parent: i64, depth: u32, top: Option<i64>, out: &mut Vec<Walked>) {
        if depth > MAX_DEPTH {
            return;
        }
        for child in self.of_kind(parent, "task") {
            let t = top.unwrap_or(child);
            out.push(Walked {
                id: child,
                depth,
                top: t,
            });
            self.walk(child, depth + 1, Some(t), out);
        }
    }

    /// Whether step `step`'s work is over: it has tasks at any depth through items of any kind, all
    /// terminal, a terminal review filing not counted — [`plan::StepTasks::finished`] over the maps.
    pub(crate) fn step_finished(&self, step: i64) -> bool {
        let mut stack: Vec<(i64, u32)> = vec![(step, 0)];
        let mut seen = HashSet::new();
        let (mut count, mut terminal) = (0usize, 0usize);
        while let Some((at, depth)) = stack.pop() {
            if depth > MAX_DEPTH {
                continue;
            }
            for (child, kind) in self
                .children
                .get(&at)
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                if !seen.insert(*child) {
                    continue;
                }
                stack.push((*child, depth + 1));
                if kind != "task" {
                    continue;
                }
                let status = self.nodes.get(child).and_then(|n| n.status.as_deref());
                let is_terminal = TaskStatus::is_terminal_str(status);
                if is_terminal && self.review_filed.contains(child) {
                    continue;
                }
                count += 1;
                if is_terminal {
                    terminal += 1;
                }
            }
        }
        count > 0 && terminal == count
    }

    /// Whether step `step` has a pending change in a span staged into it.
    pub(crate) fn changed_since_staged(&self, step: i64) -> bool {
        self.changed.contains(&step)
    }
}

/// What the work-state derivation asks of a graph ([`crate::work_state`]): an item's container, a
/// node, and the tasks. [`Snapshot`] answers it for the whole graph; [`UpGraph`] for a few tasks'
/// ancestors only, and offers nothing else, so a partial graph cannot be used where a whole one is
/// needed (a step's tasks, a plan's children, a name).
pub(crate) trait TaskGraph {
    /// The item containing `id`.
    fn parent_of(&self, id: i64) -> Option<i64>;
    /// The node `id`, when it is a design, plan, step or task.
    fn node(&self, id: i64) -> Option<&Node>;
    /// Every task's id the graph holds, in id order.
    fn task_ids(&self) -> Vec<i64>;
}

impl TaskGraph for Snapshot {
    fn parent_of(&self, id: i64) -> Option<i64> {
        Self::parent_of(self, id)
    }

    fn node(&self, id: i64) -> Option<&Node> {
        Self::node(self, id)
    }

    fn task_ids(&self) -> Vec<i64> {
        Self::task_ids(self).collect()
    }
}

/// The deepest walk up a task's containers that [`UpGraph`] reads, and that the derivation's walk to
/// a task's plan follows: one bound, so the walk never asks past what was read.
pub(crate) const UP_DEPTH: u32 = 128;

/// The containers of the seeds (`?1`, a JSON array of ids), at any depth up to [`UP_DEPTH`]: each
/// edge `(child, parent)` on the way up. Containment's child is its rowid, so each step is one
/// primary-key search, whatever the number of edges in the store.
pub(crate) const UP_CLOSURE_SQL: &str = "WITH RECURSIVE up(id, depth) AS (
            SELECT value, 0 FROM json_each(?1)
            UNION
            SELECT c.parent_item_id, up.depth + 1 FROM up JOIN containment c ON c.child_item_id = up.id
             WHERE up.depth < ?2)
     SELECT c.child_item_id, c.parent_item_id FROM up JOIN containment c ON c.child_item_id = up.id";

/// [`TASKS_SQL`] for the ids of `?1` only: a search of `idx_items_task_graph` per id.
pub(crate) const UP_TASKS_SQL: &str = "SELECT id, uid, status, priority, created_at, resolution
       FROM items INDEXED BY idx_items_task_graph WHERE kind = 'task'
        AND id IN (SELECT value FROM json_each(?1))";

/// The designs, plans and steps (`?2`-`?4`) among the ids of `?1`, without content: a primary-key
/// search per id. The unary `+` keeps the kind term off `idx_items_kind_status`, whose range the
/// planner would otherwise read row by row.
pub(crate) const UP_NODES_SQL: &str =
    "SELECT id, uid, kind, status, priority, created_at, resolution
       FROM items WHERE id IN (SELECT value FROM json_each(?1)) AND +kind IN (?2, ?3, ?4)";

/// A few tasks' ancestors: what [`crate::work_state::for_tasks`] derives from. It holds each seed,
/// every container above it, and the edges between them, and nothing of the rest of the graph: no
/// chunk edge, no other task, no design's namespace. It implements [`TaskGraph`] and nothing more.
pub(crate) struct UpGraph {
    /// Each read item's container.
    parent: HashMap<i64, i64>,
    /// The designs, plans, steps and tasks among the seeds and their containers.
    nodes: HashMap<i64, Node>,
}

impl UpGraph {
    /// Read the ancestors of `seeds`: three statements, each a keyed search.
    ///
    /// # Errors
    /// A database error.
    pub(crate) fn read(conn: &Connection, seeds: &BTreeSet<i64>) -> Result<Self> {
        let mut parent = HashMap::new();
        let mut ids: BTreeSet<i64> = seeds.clone();
        {
            let mut stmt = conn.prepare_cached(UP_CLOSURE_SQL)?;
            let rows = stmt.query_map(
                rusqlite::params![crate::sql::json_ids(seeds.iter().copied()), UP_DEPTH],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )?;
            for row in rows {
                let (child, p) = row?;
                parent.insert(child, p);
                ids.insert(p);
            }
        }
        let ids = crate::sql::json_ids(ids.iter().copied());
        let mut nodes = HashMap::new();
        {
            let mut stmt = conn.prepare_cached(UP_TASKS_SQL)?;
            let rows = stmt.query_map([&ids], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    Node {
                        uid: r.get(1)?,
                        kind: TASK_KIND.to_owned(),
                        content: String::new(),
                        status: r.get(2)?,
                        priority: r.get(3)?,
                        created_at: r.get(4)?,
                        resolution: r.get(5)?,
                    },
                ))
            })?;
            for row in rows {
                let (id, node) = row?;
                nodes.insert(id, node);
            }
            let mut stmt = conn.prepare_cached(UP_NODES_SQL)?;
            let rows = stmt.query_map(
                rusqlite::params![ids, KIND, plan::PLAN_KIND, STEP_KIND],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        Node {
                            uid: r.get(1)?,
                            kind: r.get(2)?,
                            content: String::new(),
                            status: r.get(3)?,
                            priority: r.get(4)?,
                            created_at: r.get(5)?,
                            resolution: r.get(6)?,
                        },
                    ))
                },
            )?;
            for row in rows {
                let (id, node) = row?;
                nodes.insert(id, node);
            }
        }
        Ok(Self { parent, nodes })
    }
}

impl TaskGraph for UpGraph {
    fn parent_of(&self, id: i64) -> Option<i64> {
        self.parent.get(&id).copied()
    }

    fn node(&self, id: i64) -> Option<&Node> {
        self.nodes.get(&id)
    }

    fn task_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.kind == TASK_KIND)
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rusqlite::{params, Connection};

    use super::{
        Snapshot, TaskGraph, UpGraph, CONTAINMENT_SQL, GRAPH_NODES_SQL, KINDS_SQL, TASKS_SQL,
        UP_CLOSURE_SQL, UP_NODES_SQL, UP_TASKS_SQL,
    };
    use crate::design::{KIND, STEP_KIND};
    use crate::plan;
    use crate::Db;

    /// The one join the graph read made before, kept as the reference the split read must equal.
    const OLD_CONTAINMENT_SQL: &str = "SELECT c.parent_item_id, c.child_item_id, i.kind
       FROM containment c JOIN items i ON i.id = c.child_item_id
      ORDER BY c.parent_item_id, c.position, c.child_item_id";

    /// The one node read the graph made before, kept as the reference.
    const OLD_NODES_SQL: &str = "SELECT id, uid, kind,
            CASE WHEN kind = 'task' OR NOT ?4 THEN '' ELSE COALESCE(content, '') END,
            status, priority, created_at, resolution
       FROM items WHERE kind IN (?1, ?2, ?3, 'task')";

    type Children = HashMap<i64, Vec<(i64, String)>>;

    /// `children` and `parent` as the old join built them.
    fn old_graph(c: &Connection) -> (Children, HashMap<i64, i64>) {
        let mut children: Children = HashMap::new();
        let mut parent = HashMap::new();
        let mut stmt = c.prepare(OLD_CONTAINMENT_SQL).unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        for row in rows {
            let (p, child, kind): (i64, i64, String) = row.unwrap();
            parent.insert(child, p);
            children.entry(p).or_default().push((child, kind));
        }
        (children, parent)
    }

    /// Every node field the old read gave, by id, for `content` on or off.
    type Fields = (
        String,
        String,
        String,
        Option<String>,
        Option<i64>,
        String,
        Option<String>,
    );

    fn old_nodes(c: &Connection, content: bool) -> HashMap<i64, Fields> {
        let mut stmt = c.prepare(OLD_NODES_SQL).unwrap();
        let rows = stmt
            .query_map(params![KIND, plan::PLAN_KIND, STEP_KIND, content], |r| {
                Ok((
                    r.get(0)?,
                    (
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ),
                ))
            })
            .unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    fn new_nodes(snap: &Snapshot) -> HashMap<i64, Fields> {
        snap.nodes
            .iter()
            .map(|(id, n)| {
                (
                    *id,
                    (
                        n.uid.clone(),
                        n.kind.clone(),
                        n.content.clone(),
                        n.status.clone(),
                        n.priority,
                        n.created_at.clone(),
                        n.resolution.clone(),
                    ),
                )
            })
            .collect()
    }

    /// An item of `kind`, with a body and the task columns a node reads.
    fn put(c: &Connection, id: i64, kind: &str, long: bool) {
        let body = if long {
            "a long task body ".repeat(2_000)
        } else {
            format!("Item {id}")
        };
        let task = kind == "task";
        c.execute(
            "INSERT INTO items (id, uid, kind, content, status, priority, resolution)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                format!("{kind}:i{id}"),
                kind,
                body,
                (task && id % 3 != 0).then_some("open"),
                (task && id % 2 == 0).then_some(id % 4),
                (kind == KIND && id % 2 == 0).then_some("superseded"),
            ],
        )
        .unwrap();
    }

    fn contain(c: &Connection, child: i64, parent: i64, position: i64) {
        c.execute(
            "INSERT INTO containment (child_item_id, parent_item_id, position) VALUES (?1, ?2, ?3)",
            params![child, parent, position],
        )
        .unwrap();
    }

    /// Assert the split read equals the old statements on `db`, with and without content.
    fn assert_same(db: &Db) {
        db.read(|c| {
            let (children, parent) = old_graph(c);
            for content in [true, false] {
                let snap = Snapshot::read_graph(c, content).unwrap();
                assert_eq!(snap.children, children, "children (content {content})");
                assert_eq!(snap.parent, parent, "parent (content {content})");
                assert_eq!(new_nodes(&snap), old_nodes(c, content), "nodes ({content})");
            }
            Ok(())
        })
        .unwrap();
    }

    /// The fixed tree: a design over a plan over two steps, tasks and subtasks under them, a
    /// document with chunks, a task contained under a chunk, a note under a step, and a chunk under
    /// a task.
    #[test]
    fn read_graph_matches_the_join() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, _| {
            for (id, kind) in [
                (1, KIND),
                (2, plan::PLAN_KIND),
                (3, STEP_KIND),
                (4, STEP_KIND),
                (5, "task"),
                (6, "task"),
                (7, "task"),
                (8, "document"),
                (9, "chunk"),
                (10, "chunk"),
                (11, "chunk"),
                (12, "task"),
                (13, "note"),
                (14, "chunk"),
                (15, KIND),
            ] {
                put(c, id, kind, id == 6);
            }
            for (child, parent, pos) in [
                (2, 1, 0),
                (4, 2, 1),
                (3, 2, 1),
                (5, 3, 0),
                (6, 5, 0),
                (7, 3, 0),
                (11, 8, 2),
                (9, 8, 0),
                (10, 8, 1),
                (12, 9, 0),
                (13, 4, 0),
                (14, 7, 0),
                (15, 1, 0),
            ] {
                contain(c, child, parent, pos);
            }
            Ok(())
        })
        .unwrap();
        assert_same(&db);
        // The fixture holds every shape, or it proves nothing.
        db.read(|c| {
            let snap = Snapshot::read_graph(c, true).unwrap();
            assert_eq!(snap.children[&8].len(), 3, "the document's chunks");
            assert_eq!(snap.children[&9], [(12, "task".to_owned())]);
            assert_eq!(snap.children[&7], [(14, "chunk".to_owned())]);
            assert_eq!(snap.children[&4], [(13, "note".to_owned())]);
            assert_eq!(
                snap.children[&2],
                [(3, STEP_KIND.to_owned()), (4, STEP_KIND.to_owned())]
            );
            Ok(())
        })
        .unwrap();
    }

    const KINDS: [&str; 8] = [
        KIND,
        plan::PLAN_KIND,
        STEP_KIND,
        "task",
        "chunk",
        "document",
        "note",
        "a_kind",
    ];

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

        /// Over random containment trees of mixed kinds, the split read is the join.
        #[test]
        fn read_graph_matches_the_join_on_any_tree(
            items in proptest::collection::vec(
                (0..KINDS.len(), proptest::option::of((0..64_usize, 0..3_i64)), proptest::prelude::any::<bool>()),
                1..40,
            ),
        ) {
            let db = Db::open_in_memory().unwrap();
            db.write_txn("t", move |c, _| {
                for (i, (kind, up, long)) in items.iter().enumerate() {
                    let id = i64::try_from(i).unwrap() + 1;
                    put(c, id, KINDS[*kind], *long);
                    // A parent among the items before: containment stays a tree.
                    if let Some((p, pos)) = up {
                        if i > 0 {
                            let parent = i64::try_from(p % i).unwrap() + 1;
                            contain(c, id, parent, *pos);
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
            assert_same(&db);
        }
    }

    /// The same node fields for tasks with long bodies and NULL status, priority and resolution.
    #[test]
    fn task_nodes_are_unchanged() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, _| {
            for id in 1..=9 {
                put(c, id, "task", id % 2 == 1);
            }
            put(c, 10, KIND, true);
            Ok(())
        })
        .unwrap();
        db.read(|c| {
            let old = old_nodes(c, true);
            assert!(
                old.values()
                    .any(|f| f.3.is_none() && f.4.is_none() && f.6.is_none()),
                "the fixture has a task with no status, priority or resolution"
            );
            let snap = Snapshot::read_graph(c, true).unwrap();
            assert_eq!(new_nodes(&snap), old);
            Ok(())
        })
        .unwrap();
    }

    fn plan_of(c: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let nulls = std::iter::repeat_n(rusqlite::types::Null, stmt.parameter_count());
        stmt.query_map(rusqlite::params_from_iter(nulls), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// **The plan pins.** The containment walk, the kinds and the task nodes are read from their
    /// indexes alone: no statement looks an item row up by its id.
    #[test]
    fn the_graph_reads_touch_no_item_row() {
        let db = Db::open_in_memory().unwrap();
        db.read(|c| {
            let containment = plan_of(c, CONTAINMENT_SQL);
            assert_eq!(
                containment,
                ["SCAN containment USING COVERING INDEX idx_containment_parent"],
                "the containment walk"
            );
            let kinds = plan_of(c, KINDS_SQL);
            let searches: Vec<&String> = kinds.iter().filter(|l| l.starts_with("SEARCH")).collect();
            assert_eq!(searches.len(), 2, "the two kind ranges: {kinds:#?}");
            assert!(
                searches
                    .iter()
                    .all(|l| l
                        .starts_with("SEARCH items USING COVERING INDEX idx_items_kind_status")),
                "the kind ranges: {kinds:#?}"
            );
            let tasks = plan_of(c, TASKS_SQL);
            assert_eq!(
                tasks,
                ["SCAN items USING COVERING INDEX idx_items_task_graph"],
                "the task nodes"
            );
            for (name, lines) in [
                ("containment", &containment),
                ("kinds", &kinds),
                ("tasks", &tasks),
            ] {
                assert!(
                    !lines
                        .iter()
                        .any(|l| l.contains("USING INTEGER PRIMARY KEY")),
                    "{name} looks an item row up: {lines:#?}"
                );
            }
            // The designs, plans and steps are few, and read with their content.
            assert!(plan_of(c, GRAPH_NODES_SQL)
                .iter()
                .all(|l| !l.contains("idx_items_task_graph")));
            Ok(())
        })
        .unwrap();
    }

    /// What `graph` says of `task`: its node's fields, and the plan and step the derivation walks
    /// it up to.
    fn walk_of<G: TaskGraph>(
        graph: &G,
        task: i64,
    ) -> (Option<Fields>, (Option<String>, Option<String>)) {
        let node = graph.node(task).map(|n| {
            (
                n.uid.clone(),
                n.kind.clone(),
                String::new(),
                n.status.clone(),
                n.priority,
                n.created_at.clone(),
                n.resolution.clone(),
            )
        });
        (node, crate::work_state::plan_and_step(graph, task))
    }

    /// Assert, for every task in `db`, that the walk over its ancestors alone is the walk over the
    /// whole graph, and that the ancestors hold the task and only tasks the whole graph holds.
    fn assert_walks_agree(db: &Db) {
        db.read(|c| {
            let snap = Snapshot::read(c).unwrap();
            let all: Vec<i64> = TaskGraph::task_ids(&snap);
            for &t in &all {
                let up = UpGraph::read(c, &std::collections::BTreeSet::from([t])).unwrap();
                assert_eq!(walk_of(&up, t), walk_of(&snap, t), "task {t}");
                let ids = up.task_ids();
                assert!(
                    ids.contains(&t),
                    "task {t} is not among its own graph's tasks"
                );
                assert!(
                    ids.iter().all(|i| all.contains(i)),
                    "task {t}'s graph holds a task the whole graph does not: {ids:?}"
                );
            }
            Ok(())
        })
        .unwrap();
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

        /// Over random containment trees of mixed kinds, each task's ancestors walk as the whole
        /// graph does: the same node, the same plan and step.
        #[test]
        fn up_graph_walks_as_the_snapshot_does(
            items in proptest::collection::vec(
                (0..KINDS.len(), proptest::option::of((0..64_usize, 0..3_i64))),
                1..40,
            ),
        ) {
            let db = Db::open_in_memory().unwrap();
            db.write_txn("t", move |c, _| {
                for (i, (kind, up)) in items.iter().enumerate() {
                    let id = i64::try_from(i).unwrap() + 1;
                    put(c, id, KINDS[*kind], false);
                    if let Some((p, pos)) = up {
                        if i > 0 {
                            let parent = i64::try_from(p % i).unwrap() + 1;
                            contain(c, id, parent, *pos);
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
            assert_walks_agree(&db);
        }
    }

    /// The fixed tree of [`read_graph_matches_the_join`]: tasks under steps under a plan, a subtask,
    /// a task under a chunk and a chunk under a task.
    #[test]
    fn up_graph_walks_the_fixed_tree_as_the_snapshot_does() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, _| {
            for (id, kind) in [
                (1, KIND),
                (2, plan::PLAN_KIND),
                (3, STEP_KIND),
                (5, "task"),
                (6, "task"),
                (8, "document"),
                (9, "chunk"),
                (12, "task"),
            ] {
                put(c, id, kind, id == 6);
            }
            for (child, parent) in [(2, 1), (3, 2), (5, 3), (6, 5), (9, 8), (12, 9)] {
                contain(c, child, parent, 0);
            }
            Ok(())
        })
        .unwrap();
        assert_walks_agree(&db);
        db.read(|c| {
            let up = UpGraph::read(c, &std::collections::BTreeSet::from([6])).unwrap();
            assert_eq!(
                crate::work_state::plan_and_step(&up, 6),
                (
                    Some(format!("{}:i2", plan::PLAN_KIND)),
                    Some(format!("{STEP_KIND}:i3"))
                )
            );
            Ok(())
        })
        .unwrap();
    }

    /// **The plan pins** of the ancestors' reads: each a keyed search, none a walk of containment
    /// or of every task.
    #[test]
    fn the_up_graph_reads_are_keyed_searches() {
        let db = Db::open_in_memory().unwrap();
        db.read(|c| {
            let closure = plan_of(c, UP_CLOSURE_SQL);
            assert!(
                closure
                    .iter()
                    .any(|l| l == "SEARCH c USING INTEGER PRIMARY KEY (rowid=?)"),
                "the closure: {closure:#?}"
            );
            assert!(
                !closure
                    .iter()
                    .any(|l| l.starts_with("SCAN c") || l.starts_with("SCAN containment")),
                "the closure walks containment: {closure:#?}"
            );
            assert_eq!(
                plan_of(c, UP_TASKS_SQL)
                    .iter()
                    .filter(|l| l.starts_with("SEARCH") || l.starts_with("SCAN items"))
                    .collect::<Vec<_>>(),
                ["SEARCH items USING COVERING INDEX idx_items_task_graph (id=?)"],
                "the tasks"
            );
            assert!(
                UP_TASKS_SQL.starts_with(TASKS_SQL),
                "the tasks read is TASKS_SQL keyed"
            );
            let nodes = plan_of(c, UP_NODES_SQL);
            assert!(
                nodes
                    .iter()
                    .any(|l| l == "SEARCH items USING INTEGER PRIMARY KEY (rowid=?)"),
                "the designs, plans and steps: {nodes:#?}"
            );
            assert!(
                !nodes.iter().any(|l| l.contains("idx_items_kind_status")),
                "the designs, plans and steps range the kind index: {nodes:#?}"
            );
            Ok(())
        })
        .unwrap();
    }
}
