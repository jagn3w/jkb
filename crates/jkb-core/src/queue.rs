//! The work queue: an ordering of the plans and standalone backlog tasks that already exist, one
//! per repo, plus a global queue that interleaves them.
//!
//! **What is deterministic and what is proposed.** Claude proposes only two things: the order of a
//! queue's entries and a one-line reason for each ([`propose`], which records the proposal and
//! changes no order). The operator accepts or rejects a proposal and pins, unpins and moves entries.
//! Everything else here is deterministic code: which entries are rankable ([`facts::rankable_all`],
//! from the graph), the facts each carries, whether a queue is stale and why, merging an accepted
//! proposal with the pins ([`order::merge`]), what moved, dropping entries that landed, appending new
//! entries unranked, the refusals, and the ranking prompt's text ([`prompt`]).
//!
//! **Storage.** One item per queue (`kind = 'work_queue'`, uid `queue:<repo>`, or `queue:*` for the
//! global queue), placed in `_sys/queues`, created on demand. Its whole state is the item's
//! `metadata` JSON ([`Stored`]), and every write replaces it through [`item::set_metadata`], so each
//! write is one items-update changelog row and `jkb undo` restores the previous queue.
//!
//! - Order is a **position key per entry** ([`order::key_between`]): a move rewrites one entry's key,
//!   so concurrent moves could later merge entry by entry.
//! - Entries name work by stable identity: a plan or task by uid, a repo by its canonical remote when
//!   one is recorded (namespace `repos/<repo>`'s `remote` metadata), the local name for display. Each
//!   stored entry keeps its title and state as last seen, so an entry whose item is not on this
//!   machine is shown as a **stub**, never dropped. One whose item is here but no longer rankable
//!   (landed, archived, retired) is dropped from the answer, and from the stored order at the next
//!   write.
//! - The global queue stores its own **entries**; their keys give the interleaving, and each repo's
//!   order is imposed on them when the queue is read ([`order::global_order`]). Restricted to any
//!   one repo, the global order is that repo's order; a global move that would reorder two entries
//!   of one repo is refused, naming the repo's queue. A global pin or move belongs to the entry: a
//!   repo reorder moves a pinned entry only as far as the repo's order forces.
//! - Every attribute of an entry (its pin, what moved, its reason) is read by its uid, never by its
//!   position, and a position key says only where it sits.
//!
//! **Re-rank trigger.** Staleness is derived on every read — an entry added or gone, or an entry's
//! unfinished-task count changed since the last accept — so no writer elsewhere has to tell the queue.

pub mod facts;
pub mod order;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use jkb_types::{Error as TypeError, ItemId, PlacementRole};

use crate::plan::snapshot::Snapshot;
use crate::store::WriteMeta;
use crate::work_state::{self, PlanWork, WorkState, Worker};
use crate::{item, ns, placement, Error, Result};

pub use facts::{rankable_all, EntryKind, Facts, Rankable};

/// The item kind of a work queue.
pub const KIND: &str = "work_queue";
/// Where the queue items are placed.
pub const NAMESPACE: &str = "_sys/queues";
/// The namespace metadata key on `repos/<repo>` holding the repo's canonical remote (its forge URL).
pub const REMOTE_KEY: &str = "remote";
/// The longest reason, in characters: one line.
pub const MAX_REASON_CHARS: usize = 300;
/// The most entries one proposal names.
pub const MAX_PROPOSAL_ENTRIES: usize = 2000;

fn invalid(why: impl Into<String>) -> Error {
    TypeError::Validation(why.into()).into()
}

fn not_found(why: impl Into<String>) -> Error {
    TypeError::NotFound(why.into()).into()
}

/// Which queue.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    /// One repo's queue, by its local name.
    Repo(String),
    /// The global queue: the interleaving of every repo's.
    Global,
}

impl Scope {
    /// The queue named by a request: a repo, or the global queue — exactly one.
    ///
    /// # Errors
    /// Both or neither named, or a repo name that is not one namespace segment.
    pub fn of(repo: Option<&str>, global: bool) -> Result<Self> {
        match (repo, global) {
            (Some(_), true) => Err(invalid("name a repo's queue or the global queue, not both")),
            (None, false) => Err(invalid("name a repo's queue (repo) or the global queue")),
            (None, true) => Ok(Self::Global),
            (Some(r), false) => {
                let ok = !r.is_empty()
                    && r.trim() == r
                    && r != "*"
                    && !r.contains('/')
                    && !r.chars().any(char::is_control);
                if ok {
                    Ok(Self::Repo(r.to_owned()))
                } else {
                    Err(invalid(format!("`{r}` is not a repo name")))
                }
            }
        }
    }

    /// The queue item's uid.
    #[must_use]
    pub fn uid(&self) -> String {
        match self {
            Self::Repo(r) => format!("queue:{r}"),
            Self::Global => "queue:*".to_owned(),
        }
    }

    /// The repo, for a repo's queue.
    #[must_use]
    pub fn repo(&self) -> Option<&str> {
        match self {
            Self::Repo(r) => Some(r),
            Self::Global => None,
        }
    }

    /// What a message calls it.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Repo(r) => format!("{r}'s queue"),
            Self::Global => "the global queue".to_owned(),
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Stored state
// -------------------------------------------------------------------------------------------------

/// A queue's stored state: the item's `metadata`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    /// Bumped by every write: the version token pins, moves and proposals name.
    #[serde(default)]
    pub seq: u64,
    /// The repo's canonical remote, when one is recorded (a repo's queue only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// The ranked entries, by uid; the order is their keys'.
    #[serde(default)]
    pub entries: BTreeMap<String, StoredEntry>,
    /// The last accept.
    #[serde(default)]
    pub accepted: Option<Accepted>,
    /// The pending proposal.
    #[serde(default)]
    pub proposal: Option<Proposal>,
}

/// One ranked entry as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredEntry {
    /// Its position key.
    pub key: String,
    /// Why it is where it is (Claude's words, from the accepted proposal).
    #[serde(default)]
    pub reason: String,
    /// Pinned by the operator: no accepted proposal moves it.
    #[serde(default)]
    pub pinned: bool,
    /// Its position before the last accept or move.
    #[serde(default)]
    pub moved_from: Option<usize>,
    /// Its repo's local name.
    #[serde(default)]
    pub repo: String,
    /// Its repo's canonical remote, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// Plan or task.
    #[serde(default)]
    pub kind: EntryKind,
    /// Its title, as last seen: what a stub shows.
    #[serde(default)]
    pub title: String,
    /// Its state, as last seen: what a stub shows.
    #[serde(default)]
    pub state: String,
}

/// The last accept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    /// The queue's seq the accept wrote.
    pub seq: u64,
    /// When.
    pub at: String,
    /// Each entry's unfinished-task count then: a different count now marks the queue stale.
    #[serde(default)]
    pub seen: BTreeMap<String, usize>,
    /// The order the accept wrote, by uid: what the global queue's staleness is judged against.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
}

/// A proposal: Claude's order and reasons, waiting for the operator.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    /// Its version: what accept and reject name.
    pub seq: u64,
    /// When.
    pub at: String,
    /// Who proposed it.
    pub by: String,
    /// The queue's seq it was made against.
    pub against: u64,
    /// The proposed order with a reason for each.
    pub entries: Vec<ProposedEntry>,
}

/// One entry of a proposal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedEntry {
    /// The entry.
    pub uid: String,
    /// Why it goes there: one line citing the facts.
    #[serde(default)]
    pub reason: String,
}

// -------------------------------------------------------------------------------------------------
// Views
// -------------------------------------------------------------------------------------------------

/// A queue as it reads now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueView {
    /// The repo, for a repo's queue; `None` for the global queue.
    pub repo: Option<String>,
    /// The global queue.
    #[serde(default)]
    pub global: bool,
    /// The repo's canonical remote, when recorded.
    #[serde(default)]
    pub remote: Option<String>,
    /// The version token a pin, move or proposal names.
    pub seq: u64,
    /// Work was added or landed since the last accept (or nothing was ever accepted).
    pub stale: bool,
    /// What made it stale.
    pub stale_because: Vec<StaleReason>,
    /// The entries, in order.
    pub entries: Vec<ViewEntry>,
    /// The pending proposal, as a diff against the order now.
    pub proposal: Option<ProposalView>,
    /// When the order was last accepted.
    #[serde(default)]
    pub accepted_at: Option<String>,
}

/// Why a queue is stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleWhy {
    /// A new entry, not yet ranked.
    Added,
    /// A ranked entry that landed, was archived or retired: dropped.
    Gone,
    /// Its unfinished-task count changed since the last accept.
    Changed,
    /// Its repo's queue reordered it since the global order was written (global queue only).
    Reordered,
}

impl StaleWhy {
    /// The snake-case word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Gone => "gone",
            Self::Changed => "changed",
            Self::Reordered => "reordered",
        }
    }
}

/// One stale reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleReason {
    /// The entry.
    pub uid: String,
    /// Its title (as last seen, for one that is gone).
    pub title: String,
    /// What happened to it.
    pub why: StaleWhy,
}

/// One entry of a queue, as read now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewEntry {
    /// The plan's or task's uid.
    pub uid: String,
    /// Plan or task.
    pub kind: EntryKind,
    /// Its title.
    pub title: String,
    /// The design it is in (`None` for a stub).
    pub design: Option<String>,
    /// Its repo's local name.
    pub repo: String,
    /// Its repo's canonical remote, when known.
    #[serde(default)]
    pub remote: Option<String>,
    /// Its position, from 0.
    pub position: usize,
    /// Pinned: no accepted proposal moves it.
    pub pinned: bool,
    /// Not yet placed by an accepted ranking: listed after the ranked ones, oldest first.
    pub unranked: bool,
    /// Its item is on this machine (`false`: a stub, shown from what was recorded).
    pub here: bool,
    /// Why it is where it is.
    pub reason: String,
    /// Its position before the last accept or move.
    pub moved_from: Option<usize>,
    /// Its state in words: a task's status, a plan's progress as a milestone
    /// ([`milestone_progress`]).
    pub state: String,
    /// Its facts (`None` for a stub).
    pub facts: Option<Facts>,
    /// A task entry's work state ([`crate::work_state`]): being worked on now, claimed, or waiting.
    /// `None` for a plan and a stub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkState>,
    /// A plan entry's unfinished tasks by work state, and who is on them. `None` for a task and a
    /// stub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_work: Option<PlanWork>,
}

/// A pending proposal as a diff: every entry's position now and where accepting would put it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalView {
    /// What accept and reject name.
    pub seq: u64,
    /// When.
    pub at: String,
    /// Who proposed it.
    pub by: String,
    /// The queue's seq it was made against.
    pub against: u64,
    /// Every entry, in the proposed order.
    pub entries: Vec<ProposalRow>,
}

/// One row of a proposal's diff.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalRow {
    /// The entry.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// The proposed reason (or the reason it has now, for an entry the proposal left out).
    pub reason: String,
    /// The proposal names it.
    pub proposed: bool,
    /// Pinned: it stays where it is.
    pub pinned: bool,
    /// Its position now.
    pub position_now: usize,
    /// Its position if the proposal is accepted.
    pub position_proposed: usize,
}

/// Every queue: the global one, and each repo's that has entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queues {
    /// The global queue.
    pub global: QueueView,
    /// Each repo's queue, by repo name.
    pub queues: Vec<QueueView>,
}

// -------------------------------------------------------------------------------------------------
// Reading
// -------------------------------------------------------------------------------------------------

/// Everything a view is computed from: the rankable entries, every stored queue, and which stored
/// uids that are no longer rankable are still on this machine.
struct World {
    rankable: BTreeMap<String, Vec<Rankable>>,
    /// Every unfinished task's work state.
    work: HashMap<ItemId, WorkState>,
    /// The live sessions launched on each plan or task, by its uid ([`work_state::launched_live`]).
    launched: HashMap<String, Vec<Worker>>,
    stored: BTreeMap<String, Stored>,
    global: Stored,
    present: HashSet<String>,
    remotes: BTreeMap<String, Option<String>>,
}

fn parse_stored(uid: &str, raw: &str) -> Result<Stored> {
    serde_json::from_str(raw)
        .map_err(|e| invalid(format!("queue {uid} has unreadable metadata: {e}")))
}

/// Every repo's canonical remote, from each `repos/<repo>` namespace's metadata: one statement.
fn remotes(conn: &Connection) -> Result<HashMap<String, String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT substr(path, 7), json_extract(metadata, '$.' || ?1) FROM namespaces
          WHERE path LIKE 'repos/%' AND instr(substr(path, 7), '/') = 0
            AND json_valid(metadata)",
    )?;
    let rows = stmt
        .query_map([REMOTE_KEY], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<rusqlite::types::Value>>(1)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(repo, v)| match v {
            Some(rusqlite::types::Value::Text(t)) if !t.is_empty() => Some((repo, t)),
            _ => None,
        })
        .collect())
}

/// Which of `uids` are on this machine, or were and have been deleted here (their creation is in
/// the changelog): an entry naming one is not a stub of another machine's work. Only an item this
/// knowledge base never held is one.
///
/// The changelog is asked only about the uids **not** in `items` — none, the usual case, means no
/// changelog statement at all — and that question is served by the partial expression index
/// `idx_changelog_item_insert_uid` (V048): [`KNOWN_DELETED_SQL`]'s expression and `WHERE` are the
/// index's text, which a test pins with `EXPLAIN QUERY PLAN`. Before it, every read scanned every
/// item-insert row of the changelog (the queue's cold-cache 10 s).
fn known_here(conn: &Connection, uids: &[&String]) -> Result<HashSet<String>> {
    if uids.is_empty() {
        return Ok(HashSet::new());
    }
    let want = serde_json::to_string(uids)
        .map_err(|e| invalid(format!("stored uids do not serialize: {e}")))?;
    let mut stmt = conn
        .prepare_cached("SELECT uid FROM items WHERE uid IN (SELECT value FROM json_each(?1))")?;
    let mut known = stmt
        .query_map([want], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let rest: Vec<&&String> = uids
        .iter()
        .filter(|u| !known.contains(u.as_str()))
        .collect();
    if rest.is_empty() {
        return Ok(known);
    }
    let rest = serde_json::to_string(&rest)
        .map_err(|e| invalid(format!("stored uids do not serialize: {e}")))?;
    let mut stmt = conn.prepare_cached(KNOWN_DELETED_SQL)?;
    let deleted = stmt
        .query_map([rest], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    known.extend(deleted);
    Ok(known)
}

/// The uids of `?1` (a JSON array) whose item was inserted here: the changelog arm of
/// [`known_here`]. Its expression and `WHERE` match `idx_changelog_item_insert_uid` exactly, and it
/// names the index (`INDEXED BY`), so `SQLite` must use it or refuse the statement — the planner
/// otherwise prefers the `entity_type` index on a store with no statistics, a scan of every insert.
pub(crate) const KNOWN_DELETED_SQL: &str = "SELECT json_extract(after, '$.uid')
   FROM changelog INDEXED BY idx_changelog_item_insert_uid
  WHERE entity_type = 'items' AND op = 'insert'
    AND json_extract(after, '$.uid') IN (SELECT value FROM json_each(?1))";

fn load_world(conn: &crate::Conn<'_>) -> Result<World> {
    let snap = Snapshot::read(conn)?;
    // No harness tickets here: a queue read marks no worker as in a tool call.
    let work = work_state::of_tasks(conn, &snap, &[])?;
    let launched = work_state::launched_live(conn, &[])?;
    load_world_in(conn, &snap, work, launched)
}

/// [`load_world`] over a graph already read.
fn load_world_in(
    conn: &Connection,
    snap: &Snapshot,
    work: HashMap<ItemId, WorkState>,
    launched: HashMap<String, Vec<Worker>>,
) -> Result<World> {
    let rankable = facts::rankable_in(conn, snap)?;
    let mut stmt =
        conn.prepare_cached("SELECT uid, metadata FROM items WHERE kind = ?1 ORDER BY uid")?;
    let rows = stmt
        .query_map([KIND], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stored = BTreeMap::new();
    let mut global = Stored::default();
    for (uid, raw) in rows {
        let s = parse_stored(&uid, &raw)?;
        match uid.strip_prefix("queue:") {
            Some("*") => global = s,
            Some(repo) if !repo.is_empty() => {
                stored.insert(repo.to_owned(), s);
            }
            _ => {}
        }
    }
    let mut uids: Vec<&String> = stored
        .values()
        .chain(std::iter::once(&global))
        .flat_map(|s| s.entries.keys())
        .collect();
    uids.sort();
    uids.dedup();
    let present = known_here(conn, &uids)?;
    let recorded_remotes = remotes(conn)?;
    let mut remotes = BTreeMap::new();
    for repo in rankable.keys().chain(stored.keys()) {
        if !remotes.contains_key(repo) {
            let recorded = stored.get(repo).and_then(|s| s.remote.clone());
            remotes.insert(
                repo.clone(),
                recorded_remotes.get(repo).cloned().or(recorded),
            );
        }
    }
    Ok(World {
        rankable,
        work,
        launched,
        stored,
        global,
        present,
        remotes,
    })
}

/// A plan's progress in words, as a milestone reads: "n of m sprints done" with two sprints or
/// more; with one, the sprint count says nothing ("0 of 1"), so its tasks are counted instead;
/// and "no tasks yet" for a milestone whose sprints hold none.
#[must_use]
pub fn milestone_progress(f: &Facts) -> String {
    if f.tasks_total == 0 {
        "no tasks yet".to_owned()
    } else if f.steps_total >= 2 {
        format!("{} of {} sprints done", f.steps_done, f.steps_total)
    } else {
        format!("{} of {} tasks done", f.tasks_done, f.tasks_total)
    }
}

fn state_of(r: &Rankable) -> String {
    match r.kind {
        EntryKind::Plan => milestone_progress(&r.facts),
        EntryKind::Task => {
            if r.facts.in_progress > 0 {
                "in progress".to_owned()
            } else if r.facts.needs_review > 0 {
                "needs review".to_owned()
            } else {
                "open".to_owned()
            }
        }
    }
}

fn sorted(entries: &BTreeMap<String, StoredEntry>) -> Vec<(&String, &StoredEntry)> {
    let mut v: Vec<_> = entries.iter().collect();
    v.sort_by(|a, b| a.1.key.cmp(&b.1.key).then_with(|| a.0.cmp(b.0)));
    v
}

/// A repo's queue as it reads now: the stored order with gone entries dropped and stubs kept, then
/// the rankable entries it does not hold, unranked, oldest first.
fn repo_view(world: &World, repo: &str) -> QueueView {
    let empty = Stored::default();
    let stored = world.stored.get(repo).unwrap_or(&empty);
    let rankable: &[Rankable] = world.rankable.get(repo).map_or(&[], Vec::as_slice);
    let by_uid: HashMap<&str, &Rankable> = rankable.iter().map(|r| (r.uid.as_str(), r)).collect();
    let remote = world.remotes.get(repo).cloned().flatten();
    let mut entries = Vec::new();
    for (uid, s) in sorted(&stored.entries) {
        if let Some(r) = by_uid.get(uid.as_str()) {
            entries.push(live_entry(r, s, remote.as_deref(), world));
        } else if !world.present.contains(uid) {
            entries.push(stub_entry(uid, s));
        }
        // An item here that this repo no longer ranks is dropped: `staleness` names it gone when
        // an accept or the operator had placed it.
    }
    let mut new: Vec<&Rankable> = rankable
        .iter()
        .filter(|r| !stored.entries.contains_key(&r.uid))
        .collect();
    new.sort_by(|a, b| {
        a.facts
            .created_at
            .cmp(&b.facts.created_at)
            .then_with(|| a.uid.cmp(&b.uid))
    });
    for r in new {
        entries.push(live_entry(
            r,
            &StoredEntry::default(),
            remote.as_deref(),
            world,
        ));
    }
    let ranking = Ranking::of(stored);
    for e in &mut entries {
        e.unranked = !ranking.placed(&e.uid);
    }
    let because = staleness(stored, &entries, None);
    for (i, e) in entries.iter_mut().enumerate() {
        e.position = i;
    }
    let proposal = stored
        .proposal
        .as_ref()
        .map(|p| proposal_view(p, &entries, None));
    QueueView {
        repo: Some(repo.to_owned()),
        global: false,
        remote,
        seq: stored.seq,
        stale: !because.is_empty(),
        stale_because: because,
        entries,
        proposal,
        accepted_at: stored.accepted.as_ref().map(|a| a.at.clone()),
    }
}

/// The entries whose unfinished-task count differs from the one the last accept saw.
fn changed_counts(stored: &Stored, entries: &[ViewEntry], because: &mut Vec<StaleReason>) {
    let Some(accepted) = &stored.accepted else {
        return;
    };
    for e in entries {
        let (Some(f), Some(seen)) = (&e.facts, accepted.seen.get(&e.uid)) else {
            continue;
        };
        if f.unfinished() != *seen {
            because.push(StaleReason {
                uid: e.uid.clone(),
                title: e.title.clone(),
                why: StaleWhy::Changed,
            });
        }
    }
}

fn live_entry(r: &Rankable, s: &StoredEntry, remote: Option<&str>, world: &World) -> ViewEntry {
    let work = &world.work;
    let (task_work, plan_work) = match r.kind {
        EntryKind::Task => (
            Some(
                r.tasks
                    .first()
                    .and_then(|t| work.get(t))
                    .cloned()
                    .unwrap_or(WorkState::Waiting),
            ),
            None,
        ),
        EntryKind::Plan => {
            let mut w = PlanWork::of(&r.tasks, work);
            w.sessions = world.launched.get(&r.uid).cloned().unwrap_or_default();
            (None, Some(w))
        }
    };
    ViewEntry {
        work: task_work,
        plan_work,
        uid: r.uid.clone(),
        kind: r.kind,
        title: r.title.clone(),
        design: r.design.clone(),
        repo: r.repo.clone(),
        remote: remote.map(str::to_owned),
        position: 0,
        pinned: s.pinned,
        unranked: false,
        here: true,
        reason: s.reason.clone(),
        moved_from: s.moved_from,
        state: state_of(r),
        facts: Some(r.facts.clone()),
    }
}

fn stub_entry(uid: &str, s: &StoredEntry) -> ViewEntry {
    ViewEntry {
        uid: uid.to_owned(),
        kind: s.kind,
        title: if s.title.is_empty() {
            uid.to_owned()
        } else {
            s.title.clone()
        },
        design: None,
        repo: s.repo.clone(),
        remote: s.remote.clone(),
        position: 0,
        pinned: s.pinned,
        unranked: false,
        here: false,
        reason: s.reason.clone(),
        moved_from: s.moved_from,
        state: s.state.clone(),
        facts: None,
        work: None,
        plan_work: None,
    }
}

/// Every repo's order, as the global queue interleaves them.
fn repo_orders(views: &BTreeMap<String, QueueView>) -> BTreeMap<String, Vec<String>> {
    views
        .iter()
        .map(|(r, v)| (r.clone(), v.entries.iter().map(|e| e.uid.clone()).collect()))
        .collect()
}

fn repo_views(world: &World) -> BTreeMap<String, QueueView> {
    world
        .rankable
        .keys()
        .chain(world.stored.keys())
        .map(|r| (r.clone(), repo_view(world, r)))
        .collect()
}

/// **The one rule** for whether an entry is placed: ranked by an accepted proposal, or put where it
/// is by the operator. Its uid is in the order the last accept wrote, or it is pinned (a move pins).
/// A position key says only where an entry sits: pins, moves and every global write key entries
/// nobody ranked, so nothing infers "ranked" from holding one. Every reader asks this: each view's
/// `unranked`, accept's `moved_from` (through `unranked`), and [`staleness`]'s added and gone.
struct Ranking<'a> {
    accepted: HashSet<&'a str>,
    entries: &'a BTreeMap<String, StoredEntry>,
}

impl<'a> Ranking<'a> {
    fn of(stored: &'a Stored) -> Self {
        let accepted = stored.accepted.as_ref().map_or_else(HashSet::new, |a| {
            a.order.iter().map(String::as_str).collect()
        });
        Self {
            accepted,
            entries: &stored.entries,
        }
    }

    /// Whether `uid` is placed: in the last accept's order, or pinned in the stored entries. Both
    /// read by uid; nothing about the view's positions enters it.
    fn placed(&self, uid: &str) -> bool {
        self.accepted.contains(uid) || self.pinned(uid)
    }

    /// Whether the operator pinned `uid`.
    fn pinned(&self, uid: &str) -> bool {
        self.entries.get(uid).is_some_and(|s| s.pinned)
    }
}

/// Why a queue is stale, judged against its last accept and never against the stored keys, which a
/// pin, a move or any global write hands out, so only an accept clears it. One function for both
/// scopes:
/// - an entry not placed ([`Ranking`]) is new;
/// - one the last accept ranked, or the operator pinned, that is no longer listed is gone;
/// - in the global queue (`orders`), one whose place within its repo differs from the accepted
///   order's was reordered by that repo's queue (a global move never reorders a repo);
/// - one whose unfinished-task count changed since the accept.
fn staleness(
    stored: &Stored,
    entries: &[ViewEntry],
    orders: Option<&BTreeMap<String, Vec<String>>>,
) -> Vec<StaleReason> {
    let reason = |e: &ViewEntry, why| StaleReason {
        uid: e.uid.clone(),
        title: e.title.clone(),
        why,
    };
    let mut because: Vec<StaleReason> = entries
        .iter()
        .filter(|e| e.unranked)
        .map(|e| reason(e, StaleWhy::Added))
        .collect();
    let ranking = Ranking::of(stored);
    let listed: HashSet<&str> = entries.iter().map(|e| e.uid.as_str()).collect();
    let mut held: Vec<&str> = ranking.accepted.iter().copied().collect();
    held.extend(
        stored
            .entries
            .iter()
            .filter(|(_, s)| s.pinned)
            .map(|(u, _)| u.as_str()),
    );
    held.sort_unstable();
    held.dedup();
    for uid in held.into_iter().filter(|u| !listed.contains(u)) {
        because.push(StaleReason {
            uid: uid.to_owned(),
            title: stored
                .entries
                .get(uid)
                .map_or_else(|| uid.to_owned(), |s| s.title.clone()),
            why: StaleWhy::Gone,
        });
    }
    if let (Some(orders), Some(accepted)) = (orders, &stored.accepted) {
        let by_uid: HashMap<&str, &ViewEntry> =
            entries.iter().map(|e| (e.uid.as_str(), e)).collect();
        for order in orders.values() {
            let then: Vec<&String> = accepted
                .order
                .iter()
                .filter(|u| order.contains(u))
                .collect();
            let now: Vec<&String> = order
                .iter()
                .filter(|u| accepted.order.contains(u))
                .collect();
            for (a, b) in now.iter().zip(&then) {
                if a != b {
                    if let Some(e) = by_uid.get(a.as_str()) {
                        because.push(reason(e, StaleWhy::Reordered));
                    }
                }
            }
        }
    }
    changed_counts(stored, entries, &mut because);
    because
}

/// The global queue's stored entries, as [`order::global_order`] reads them.
fn global_entries(stored: &Stored) -> Vec<order::GlobalEntry> {
    stored
        .entries
        .iter()
        .map(|(uid, s)| order::GlobalEntry {
            uid: uid.clone(),
            key: s.key.clone(),
            pinned: s.pinned,
        })
        .collect()
}

/// The global queue as it reads now: its stored entries, with every repo's order now imposed.
fn global_view(world: &World, views: &BTreeMap<String, QueueView>) -> QueueView {
    let stored = &world.global;
    let orders = repo_orders(views);
    let placed = order::global_order(&global_entries(stored), &orders);
    let ranking = Ranking::of(stored);
    let by_uid: HashMap<&str, &ViewEntry> = views
        .values()
        .flat_map(|v| v.entries.iter())
        .map(|e| (e.uid.as_str(), e))
        .collect();
    let mut entries = Vec::new();
    for (uid, _) in &placed {
        let Some(base) = by_uid.get(uid.as_str()) else {
            continue;
        };
        // Every attribute by uid, from this queue's own stored entry: never from a position.
        let mut e = (*base).clone();
        let own = stored.entries.get(uid);
        e.pinned = ranking.pinned(uid);
        e.moved_from = own.and_then(|s| s.moved_from);
        e.unranked = !ranking.placed(uid);
        if let Some(own) = own.filter(|s| !s.reason.is_empty()) {
            e.reason.clone_from(&own.reason);
        }
        entries.push(e);
    }
    let because = staleness(stored, &entries, Some(&orders));
    for (i, e) in entries.iter_mut().enumerate() {
        e.position = i;
    }
    let proposal = stored
        .proposal
        .as_ref()
        .map(|p| proposal_view(p, &entries, Some(&orders)));
    QueueView {
        repo: None,
        global: true,
        remote: None,
        seq: stored.seq,
        stale: !because.is_empty(),
        stale_because: because,
        entries,
        proposal,
        accepted_at: stored.accepted.as_ref().map(|a| a.at.clone()),
    }
}

/// The order accepting `proposal` would give `entries`: by index into `entries`. For the global
/// queue (`orders`), the merged order is given spread keys and passed through
/// [`order::global_order`] with each entry's own pin, so each repo keeps its own order.
fn merged(
    proposal: &[ProposedEntry],
    entries: &[ViewEntry],
    orders: Option<&BTreeMap<String, Vec<String>>>,
) -> Vec<usize> {
    let current: Vec<(String, bool)> = entries.iter().map(|e| (e.uid.clone(), e.pinned)).collect();
    let uids: Vec<String> = proposal.iter().map(|p| p.uid.clone()).collect();
    let perm = order::merge(&current, &uids);
    let Some(orders) = orders else {
        return perm;
    };
    let stored: Vec<order::GlobalEntry> = perm
        .iter()
        .zip(order::spread(perm.len()))
        .map(|(&i, key)| order::GlobalEntry {
            uid: entries[i].uid.clone(),
            key,
            pinned: entries[i].pinned,
        })
        .collect();
    let index: HashMap<&str, usize> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| (e.uid.as_str(), i))
        .collect();
    order::global_order(&stored, orders)
        .iter()
        .filter_map(|(uid, _)| index.get(uid.as_str()).copied())
        .collect()
}

fn proposal_view(
    p: &Proposal,
    entries: &[ViewEntry],
    orders: Option<&BTreeMap<String, Vec<String>>>,
) -> ProposalView {
    let reasons: HashMap<&str, &str> = p
        .entries
        .iter()
        .map(|e| (e.uid.as_str(), e.reason.as_str()))
        .collect();
    let perm = merged(&p.entries, entries, orders);
    ProposalView {
        seq: p.seq,
        at: p.at.clone(),
        by: p.by.clone(),
        against: p.against,
        entries: perm
            .iter()
            .enumerate()
            .map(|(to, &i)| {
                let e = &entries[i];
                let named = reasons.get(e.uid.as_str());
                ProposalRow {
                    uid: e.uid.clone(),
                    title: e.title.clone(),
                    reason: named.map_or_else(|| e.reason.clone(), |r| (*r).to_owned()),
                    proposed: named.is_some(),
                    pinned: e.pinned,
                    position_now: i,
                    position_proposed: to,
                }
            })
            .collect(),
    }
}

/// One queue as it reads now.
///
/// # Errors
/// Unreadable stored state, or a database error.
pub fn show(conn: &crate::Conn<'_>, scope: &Scope) -> Result<QueueView> {
    let world = load_world(conn)?;
    Ok(view_in(&world, scope))
}

fn view_in(world: &World, scope: &Scope) -> QueueView {
    match scope {
        Scope::Repo(r) => repo_view(world, r),
        Scope::Global => global_view(world, &repo_views(world)),
    }
}

/// Every queue: the global one, and each repo's that has entries, by repo name.
///
/// # Errors
/// Unreadable stored state, or a database error.
pub fn show_all(conn: &crate::Conn<'_>) -> Result<Queues> {
    let snap = Snapshot::read(conn)?;
    let work = work_state::of_tasks(conn, &snap, &[])?;
    let launched = work_state::launched_live(conn, &[])?;
    show_all_in(conn, &snap, work, launched)
}

/// [`show_all`] over a graph already read: what the board reads its queue places through, so the
/// board and its queue share one read of the graph.
///
/// # Errors
/// Unreadable stored state, or a database error.
///
/// `work` is every unfinished task's work state ([`work_state::of_tasks`]), which the caller has
/// already derived for its own use (the board), so it is derived once a read; `launched` likewise
/// ([`work_state::launched_live`]).
pub(crate) fn show_all_in(
    conn: &Connection,
    snap: &Snapshot,
    work: HashMap<ItemId, WorkState>,
    launched: HashMap<String, Vec<Worker>>,
) -> Result<Queues> {
    let world = load_world_in(conn, snap, work, launched)?;
    let views = repo_views(&world);
    let global = global_view(&world, &views);
    Ok(Queues {
        global,
        queues: views
            .into_values()
            .filter(|v| !v.entries.is_empty() || v.proposal.is_some())
            .collect(),
    })
}

// -------------------------------------------------------------------------------------------------
// Writing
// -------------------------------------------------------------------------------------------------

fn now(conn: &Connection) -> Result<String> {
    Ok(
        conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
            r.get(0)
        })?,
    )
}

/// The queue item for `scope`: found by uid, or created on demand in [`NAMESPACE`].
///
/// # Errors
/// A uid taken by an item of another kind, or a database error.
pub fn ensure(conn: &Connection, meta: &WriteMeta, scope: &Scope) -> Result<ItemId> {
    let uid = scope.uid();
    if let Some(id) = item::id_for_uid(conn, &uid)? {
        let kind = item::get(conn, id)?.map(|m| m.kind).unwrap_or_default();
        if kind != KIND {
            return Err(invalid(format!("`{uid}` is a {kind}, not a work queue")));
        }
        return Ok(id);
    }
    let title = match scope {
        Scope::Repo(r) => format!("Work queue: {r}"),
        Scope::Global => "Work queue: every repo".to_owned(),
    };
    let id = item::upsert(
        conn,
        meta,
        &item::NewItem {
            uid,
            kind: KIND.to_owned(),
            content: Some(title),
            content_hash: None,
            mime: None,
        },
    )?;
    let ns_id = ns::ensure(conn, meta, NAMESPACE)?;
    placement::place(conn, meta, id, ns_id, PlacementRole::Primary, 0)?;
    Ok(id)
}

/// The stored entries a view's order gives, keyed where `keys` has a key: entries with none stay
/// unranked. `reason` picks what each stores as its reason.
fn rebuild(
    entries: &[ViewEntry],
    keys: &[Option<String>],
    reason: impl Fn(&ViewEntry) -> String,
) -> BTreeMap<String, StoredEntry> {
    entries
        .iter()
        .zip(keys)
        .filter_map(|(e, k)| {
            k.as_ref().map(|k| {
                (
                    e.uid.clone(),
                    StoredEntry {
                        key: k.clone(),
                        reason: reason(e),
                        pinned: e.pinned,
                        moved_from: e.moved_from,
                        repo: e.repo.clone(),
                        remote: e.remote.clone(),
                        kind: e.kind,
                        title: e.title.clone(),
                        state: e.state.clone(),
                    },
                )
            })
        })
        .collect()
}

/// The position keys a view's entries hold in this queue's stored entries, by uid, `None` for one
/// never stored. A key is position only; whether an entry is ranked is [`Ranking`]'s.
fn keys_of(world: &World, scope: &Scope, view: &QueueView) -> Vec<Option<String>> {
    let stored = match scope {
        Scope::Repo(r) => world.stored.get(r),
        Scope::Global => Some(&world.global),
    };
    view.entries
        .iter()
        .map(|e| {
            stored
                .and_then(|s| s.entries.get(&e.uid))
                .map(|s| s.key.clone())
        })
        .collect()
}

/// Write `scope`'s queue: `f` changes the stored state, given the view now and its keys; the seq is
/// bumped and the whole state written as one items update. Answers the queue as it reads after.
fn write(
    conn: &Connection,
    meta: &WriteMeta,
    scope: &Scope,
    f: impl FnOnce(&World, &QueueView, &mut Vec<Option<String>>, &mut Stored, &str) -> Result<()>,
) -> Result<QueueView> {
    let id = ensure(conn, meta, scope)?;
    let mut world = load_world(&crate::Conn::of(conn, meta))?;
    let view = view_in(&world, scope);
    // Every write, in both scopes, stores the whole view it read: the keys already ascending in view
    // order are kept and the rest given keys between their neighbours (`order::materialize`), so a
    // read after the write shows what the write showed. Storing a key changes no attribute: whether
    // an entry is ranked, pinned or moved is read by uid (`Ranking`, `StoredEntry`).
    let mut keys: Vec<Option<String>> = order::materialize(&keys_of(&world, scope, &view))
        .into_iter()
        .map(Some)
        .collect();
    let mut stored = match scope {
        Scope::Repo(r) => world.stored.get(r).cloned().unwrap_or_default(),
        Scope::Global => world.global.clone(),
    };
    if let Scope::Repo(r) = scope {
        stored.remote = world.remotes.get(r).cloned().flatten();
    }
    let at = now(conn)?;
    f(&world, &view, &mut keys, &mut stored, &at)?;
    stored.seq += 1;
    let value = serde_json::to_value(&stored)
        .map_err(|e| invalid(format!("queue state does not serialize: {e}")))?;
    item::set_metadata(conn, meta, id, &value)?;
    // The view after the write, from the world already read and the state just written: a queue
    // write changes no plan, task or remote, so nothing else the view reads has moved. A second
    // load here held the writer thread — on which every jkb write waits — for a whole second read.
    match scope {
        Scope::Repo(r) => {
            world.stored.insert(r.clone(), stored);
        }
        Scope::Global => world.global = stored,
    }
    Ok(view_in(&world, scope))
}

fn check_seq(scope: &Scope, expected: u64, stored: &Stored) -> Result<()> {
    if expected == stored.seq {
        return Ok(());
    }
    Err(Error::Stale(format!(
        "{} is at version {}, not {expected}: it changed since you read it — re-read it \
         (`jkb queue show`) and try again",
        scope.label(),
        stored.seq
    )))
}

fn position_of(view: &QueueView, scope: &Scope, uid: &str) -> Result<usize> {
    view.entries
        .iter()
        .position(|e| e.uid == uid)
        .ok_or_else(|| {
            not_found(format!(
                "`{uid}` is not an entry of {} (`jkb queue show` lists them)",
                scope.label()
            ))
        })
}

/// The reason a write stores: a repo's queue keeps each entry's own; the global queue only a reason
/// a global accept gave it.
fn stored_reason<'a>(scope: &'a Scope, prev: &'a Stored) -> impl Fn(&ViewEntry) -> String + 'a {
    move |e: &ViewEntry| match scope {
        Scope::Repo(_) => e.reason.clone(),
        Scope::Global => prev
            .entries
            .get(&e.uid)
            .map(|s| s.reason.clone())
            .unwrap_or_default(),
    }
}

/// Record Claude's proposed order for `scope`, made against version `against`: it replaces any
/// earlier proposal and changes no order until the operator accepts it.
///
/// # Errors
/// [`Error::Stale`] when the queue is no longer at `against`; a validation error for an entry that is
/// not in the queue, one named twice, a pinned entry left out, a reason over one line, a global
/// proposal that reorders two entries of one repo (naming that repo's queue), or an empty proposal.
pub fn propose(
    conn: &Connection,
    meta: &WriteMeta,
    scope: &Scope,
    against: u64,
    entries: Vec<ProposedEntry>,
    by: &str,
) -> Result<QueueView> {
    write(conn, meta, scope, |world, view, keys, stored, at| {
        check_seq(scope, against, stored)?;
        let entries = check_proposal(world, scope, view, entries)?;
        let rebuilt = rebuild(&view.entries, keys, stored_reason(scope, stored));
        stored.entries = rebuilt;
        stored.proposal = Some(Proposal {
            seq: stored.seq + 1,
            at: at.to_owned(),
            by: by.to_owned(),
            against,
            entries,
        });
        Ok(())
    })
}

fn check_proposal(
    world: &World,
    scope: &Scope,
    view: &QueueView,
    entries: Vec<ProposedEntry>,
) -> Result<Vec<ProposedEntry>> {
    if entries.is_empty() {
        return Err(invalid("a proposal names at least one entry"));
    }
    if entries.len() > MAX_PROPOSAL_ENTRIES {
        return Err(invalid(format!(
            "a proposal names at most {MAX_PROPOSAL_ENTRIES} entries"
        )));
    }
    let known: HashMap<&str, &ViewEntry> =
        view.entries.iter().map(|e| (e.uid.as_str(), e)).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in entries {
        let reason = p.reason.trim().to_owned();
        if reason.contains('\n') || reason.chars().count() > MAX_REASON_CHARS {
            return Err(invalid(format!(
                "the reason for `{}` is one line of at most {MAX_REASON_CHARS} characters",
                p.uid
            )));
        }
        if !known.contains_key(p.uid.as_str()) {
            return Err(invalid(format!(
                "`{}` is not an entry of {}: propose only what `jkb queue show` lists (a plan or \
                 Open work task that landed, was archived or is in another repo is not rankable)",
                p.uid,
                scope.label()
            )));
        }
        if !seen.insert(p.uid.clone()) {
            return Err(invalid(format!("`{}` is named twice", p.uid)));
        }
        out.push(ProposedEntry { uid: p.uid, reason });
    }
    for e in view.entries.iter().filter(|e| e.pinned) {
        if !seen.contains(&e.uid) {
            return Err(invalid(format!(
                "`{}` is pinned at position {} and the proposal leaves it out: list every pinned \
                 entry (its position is kept whatever you propose)",
                e.uid,
                e.position + 1
            )));
        }
    }
    if matches!(scope, Scope::Global) {
        let orders = repo_orders(&repo_views(world));
        let named: Vec<(String, String)> = out
            .iter()
            .map(|p| (p.uid.clone(), known[p.uid.as_str()].repo.clone()))
            .collect();
        if let Some((repo, uid)) = order::breaks_repo_order(&named, &orders) {
            return Err(invalid(format!(
                "the proposal puts `{uid}` ahead of an entry of repo {repo} that its queue \
                 (queue:{repo}) ranks before it: the global queue keeps each repo's own order, so \
                 reorder within a repo in that repo's queue (`jkb queue propose --repo {repo}`)"
            )));
        }
    }
    Ok(out)
}

/// The pending proposal of `stored`, refused unless its seq is `proposal`.
fn pending(scope: &Scope, stored: &Stored, proposal: u64) -> Result<Proposal> {
    match &stored.proposal {
        Some(p) if p.seq == proposal => Ok(p.clone()),
        Some(p) => Err(Error::Stale(format!(
            "{}'s pending proposal is {}, not {proposal}: read it (`jkb queue show`) before \
             accepting or rejecting it",
            scope.label(),
            p.seq
        ))),
        None => Err(Error::Stale(format!(
            "{} has no pending proposal (proposal {proposal} was accepted, rejected or replaced)",
            scope.label()
        ))),
    }
}

/// Accept proposal `proposal` — the one the operator read, never a newer one: pinned entries keep
/// their positions, the proposal fills the rest in its order with its reasons, entries it left out
/// follow in their order now, and each entry's previous position is kept as what moved.
///
/// # Errors
/// [`Error::Stale`] unless the pending proposal is `proposal`; a database error.
pub fn accept(
    conn: &Connection,
    meta: &WriteMeta,
    scope: &Scope,
    proposal: u64,
) -> Result<QueueView> {
    write(conn, meta, scope, |world, view, _keys, stored, at| {
        let p = pending(scope, stored, proposal)?;
        let orders = matches!(scope, Scope::Global).then(|| repo_orders(&repo_views(world)));
        let perm = merged(&p.entries, &view.entries, orders.as_ref());
        let reasons: HashMap<&str, &str> = p
            .entries
            .iter()
            .map(|e| (e.uid.as_str(), e.reason.as_str()))
            .collect();
        let prev_reason = stored_reason(scope, stored);
        let mut ordered: Vec<ViewEntry> = Vec::new();
        for &i in &perm {
            // The entry keeps its own pin; what moved is its own position before the accept.
            let mut e = view.entries[i].clone();
            e.moved_from = (!view.entries[i].unranked).then_some(i);
            e.reason = reasons
                .get(e.uid.as_str())
                .map_or_else(|| prev_reason(&view.entries[i]), |r| (*r).to_owned());
            ordered.push(e);
        }
        drop(prev_reason);
        let keys: Vec<Option<String>> =
            order::spread(ordered.len()).into_iter().map(Some).collect();
        stored.entries = rebuild(&ordered, &keys, |e| e.reason.clone());
        stored.accepted = Some(Accepted {
            seq: stored.seq + 1,
            at: at.to_owned(),
            seen: ordered
                .iter()
                .filter_map(|e| e.facts.as_ref().map(|f| (e.uid.clone(), f.unfinished())))
                .collect(),
            order: ordered.iter().map(|e| e.uid.clone()).collect(),
        });
        stored.proposal = None;
        Ok(())
    })
}

/// Reject proposal `proposal`: it is dropped, and the order is unchanged.
///
/// # Errors
/// [`Error::Stale`] unless the pending proposal is `proposal`; a database error.
pub fn reject(
    conn: &Connection,
    meta: &WriteMeta,
    scope: &Scope,
    proposal: u64,
) -> Result<QueueView> {
    write(conn, meta, scope, |_, view, keys, stored, _| {
        pending(scope, stored, proposal)?;
        let rebuilt = rebuild(&view.entries, keys, stored_reason(scope, stored));
        stored.entries = rebuilt;
        stored.proposal = None;
        Ok(())
    })
}

/// Pin `uid` where it is, against version `expected`: no accepted proposal moves it until it is
/// unpinned. Entries listed before it are given positions where they stand, and stay unranked.
///
/// # Errors
/// [`Error::Stale`] when the queue is not at `expected`; not found for an entry not in the queue.
pub fn pin(
    conn: &Connection,
    meta: &WriteMeta,
    scope: &Scope,
    uid: &str,
    expected: u64,
) -> Result<QueueView> {
    write(conn, meta, scope, |_, view, keys, stored, _| {
        check_seq(scope, expected, stored)?;
        let at = position_of(view, scope, uid)?;
        let mut entries = view.entries.clone();
        entries[at].pinned = true;
        let rebuilt = rebuild(&entries, keys, stored_reason(scope, stored));
        stored.entries = rebuilt;
        Ok(())
    })
}

/// Unpin `uid`, against version `expected`: it stays where it is, and the next accepted proposal may
/// move it.
///
/// # Errors
/// [`Error::Stale`] when the queue is not at `expected`; not found for an entry not in the queue; a
/// validation error for one that is not pinned.
pub fn unpin(
    conn: &Connection,
    meta: &WriteMeta,
    scope: &Scope,
    uid: &str,
    expected: u64,
) -> Result<QueueView> {
    write(conn, meta, scope, |_, view, keys, stored, _| {
        check_seq(scope, expected, stored)?;
        let at = position_of(view, scope, uid)?;
        if !view.entries[at].pinned {
            return Err(invalid(format!(
                "`{uid}` is not pinned in {}",
                scope.label()
            )));
        }
        let mut entries = view.entries.clone();
        entries[at].pinned = false;
        let rebuilt = rebuild(&entries, keys, stored_reason(scope, stored));
        stored.entries = rebuilt;
        Ok(())
    })
}

/// Move `uid` to position `to` (from 0, clamped to the end), against version `expected`, and pin it
/// there: a bump survives every later re-rank until it is unpinned. Only the moved entry's key is
/// rewritten (unranked entries it passes are given positions where they stand, and stay unranked).
///
/// # Errors
/// [`Error::Stale`] when the queue is not at `expected`; not found for an entry not in the queue; in
/// the global queue, a validation error for a move that would reorder two entries of one repo,
/// naming that repo's queue.
pub fn move_to(
    conn: &Connection,
    meta: &WriteMeta,
    scope: &Scope,
    uid: &str,
    to: usize,
    expected: u64,
) -> Result<QueueView> {
    write(conn, meta, scope, |world, view, keys, stored, _| {
        check_seq(scope, expected, stored)?;
        let from = position_of(view, scope, uid)?;
        let to = to.min(view.entries.len().saturating_sub(1));
        let mut entries = view.entries.clone();
        let mut moved = entries.remove(from);
        keys.remove(from);
        moved.pinned = true;
        moved.unranked = false;
        moved.moved_from = Some(from);
        entries.insert(to, moved);
        keys.insert(to, None);
        if matches!(scope, Scope::Global) {
            let orders = repo_orders(&repo_views(world));
            let named: Vec<(String, String)> = entries
                .iter()
                .map(|e| (e.uid.clone(), e.repo.clone()))
                .collect();
            if let Some((repo, _)) = order::breaks_repo_order(&named, &orders) {
                return Err(invalid(format!(
                    "moving `{uid}` to position {} would reorder two entries of repo {repo}: the \
                     global queue keeps each repo's own order, so reorder them in that repo's \
                     queue (queue:{repo}: `jkb queue move {uid} --repo {repo} --to <n>`)",
                    to + 1
                )));
            }
        }
        order::assign_keys(keys, to);
        let rebuilt = rebuild(&entries, keys, stored_reason(scope, stored));
        stored.entries = rebuilt;
        Ok(())
    })
}

// -------------------------------------------------------------------------------------------------
// The ranking prompt
// -------------------------------------------------------------------------------------------------

fn facts_line(f: &Facts, kind: EntryKind) -> String {
    let mut parts = Vec::new();
    if kind == EntryKind::Plan {
        parts.push(format!("sprints {}/{} done", f.steps_done, f.steps_total));
    }
    parts.push(format!(
        "tasks: {} open, {} in progress, {} awaiting review",
        f.open, f.in_progress, f.needs_review
    ));
    if f.must_fix > 0 {
        parts.push(format!("{} open must-fix findings", f.must_fix));
    }
    if f.unblocks > 0 {
        let whose = if f.unblocks_entries.is_empty() {
            String::new()
        } else {
            format!(" (in {})", f.unblocks_entries.join(", "))
        };
        parts.push(format!("unblocks {} tasks{whose}", f.unblocks));
    }
    if let Some(p) = f.best_priority {
        parts.push(format!("best priority !p{p}"));
    }
    if !f.created_at.is_empty() {
        parts.push(format!(
            "created {}",
            f.created_at.get(..10).unwrap_or(&f.created_at)
        ));
    }
    if f.changed_since_staged {
        parts.push("its design text changed since it was staged".to_owned());
    }
    parts.join("; ")
}

/// The ranking prompt for `scope`: the entries in their order now with their facts, the pins, why the
/// queue is stale, the instruction, and the exact command that submits a proposal. Built here — the
/// CLI prints it and the app passes it to Claude unchanged.
///
/// # Errors
/// Unreadable stored state, or a database error.
pub fn prompt(conn: &crate::Conn<'_>, scope: &Scope) -> Result<String> {
    let view = show(conn, scope)?;
    Ok(prompt_text(scope, &view))
}

/// One entry of the ranking prompt: its place, kind, uid, title and marks, its facts, its reason now.
fn prompt_entry(s: &mut String, scope: &Scope, e: &ViewEntry) {
    use std::fmt::Write as _;
    let mut marks = Vec::new();
    if e.pinned {
        marks.push("PINNED");
    }
    if e.unranked {
        marks.push("new, unranked");
    }
    if !e.here {
        marks.push("not on this machine");
    }
    let marks = if marks.is_empty() {
        String::new()
    } else {
        format!(" [{}]", marks.join(", "))
    };
    let repo = if matches!(scope, Scope::Global) {
        format!(" (repo {})", e.repo)
    } else {
        String::new()
    };
    let _ = writeln!(
        s,
        "{}. {} {} — {}{repo}{marks}",
        e.position + 1,
        e.kind.as_str(),
        e.uid,
        e.title
    );
    let _ = match &e.facts {
        Some(f) => writeln!(s, "   facts: {}", facts_line(f, e.kind)),
        None => writeln!(s, "   facts: none here (last seen: {})", e.state),
    };
    if !e.reason.is_empty() {
        let _ = writeln!(s, "   reason now: {}", e.reason);
    }
}

fn prompt_text(scope: &Scope, view: &QueueView) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let which = match scope {
        Scope::Repo(r) => format!("the work queue of repo {r}"),
        Scope::Global => "the global work queue, which interleaves every repo's queue".to_owned(),
    };
    let _ = writeln!(
        s,
        "Rank {which}: decide what the operator should work on first. You propose; the operator \
         accepts, pins and moves. Read only — change nothing but the proposal.\n"
    );
    let _ = writeln!(s, "Entries, in the order now (version {}):", view.seq);
    for e in &view.entries {
        prompt_entry(&mut s, scope, e);
    }
    let pins: Vec<String> = view
        .entries
        .iter()
        .filter(|e| e.pinned)
        .map(|e| format!("{} at {}", e.uid, e.position + 1))
        .collect();
    let _ = writeln!(s);
    if pins.is_empty() {
        let _ = writeln!(s, "Pinned: none.");
    } else {
        let _ = writeln!(
            s,
            "Pinned (these entries keep their place; list them anyway): {}.",
            pins.join(", ")
        );
    }
    if view.stale_because.is_empty() {
        let _ = writeln!(s, "Since the last accept: nothing changed.");
    } else {
        let why: Vec<String> = view
            .stale_because
            .iter()
            .map(|r| format!("{} {}", r.uid, r.why.as_str()))
            .collect();
        let _ = writeln!(s, "Since the last accept: {}.", why.join(", "));
    }
    if matches!(scope, Scope::Global) {
        let _ = writeln!(
            s,
            "\nThe global order is an interleaving: entries of one repo must stay in that repo's \
             order as listed above, and pinned entries keep their place. Decide only which repo's \
             next entry comes next, weighing what unblocks what across repos and urgency."
        );
    }
    let flag = match scope {
        Scope::Repo(r) => format!("--repo {r}"),
        Scope::Global => "--global".to_owned(),
    };
    let _ = writeln!(
        s,
        "\nPropose a full order, every entry once, best first, with one short reason per entry \
         that cites its facts (what it unblocks, regression or feature, size, open must-fixes, \
         priority, age). Submit it with one command, one --entry per entry in your order:\n\n  \
         jkb queue propose {flag} --against {} --entry '<uid>=<reason>' --entry '<uid>=<reason>' …\n\n\
         If the queue changed meanwhile the proposal is refused as stale: read it again with \
         `jkb queue prompt {flag}` and propose against the new version.",
        view.seq
    );
    s
}
