//! The work board: every task of a repo (or of every repo) by workflow phase, as `task.board` reads
//! it — one answer the Code Factory work manager's Board and List views both draw, and `jkb task
//! board` prints.
//!
//! **Nothing here writes.** Columns are workflow phases ([`Phase::ALL`] up to `landable`; `landed`
//! and `cancelled` are one folded strip). Each card carries the moves its caller could make from its
//! phase ([`workflow::moves`], the rule `workflow.show` reads too), and a move is a `workflow.fire`,
//! where the strategy decides again.
//!
//! **Filters are applied here, in one function** ([`filter`]), so the CLI, the app and any other
//! client filter the same way. The facets — what the pickers offer, with counts — are counted over
//! the repo's cards before the other filters ([`facets`]).
//!
//! **Order is the work queue's** ([`order`]): a card takes its queue entry's position (its plan's, or
//! for a task in its repo's triage step, its top task's), then its step's number in the plan, then
//! its place in the step's containment walk. Cards with no entry come after, by priority then age.
//! The board never reorders anything itself: reordering is the queue's move.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use jkb_fsm::State as _;
use jkb_types::{Error as TypeError, ItemId, TaskStatus};

use crate::design;
use crate::plan::snapshot::Snapshot;
use crate::plan::{self, TaskRef};
pub use crate::plan::{repo_from, repo_of_task, repos_of_tasks};
use crate::roles::Role;
use crate::timeline::{self, Hold};
use crate::work_state::{self, WorkState};
use crate::workflow::store::{self as wf, CURRENT_PHASE_SQL};
use crate::workflow::{self, MoveOption, Phase, WorkflowEvent};
use crate::{item, queue, reviews, tag, Error, Result};

/// The most unsettled cards one answer carries (and the default).
pub const MAX_CARDS: usize = 500;
/// The most settled (landed or cancelled) cards one answer carries.
pub const MAX_SETTLED: usize = 50;
/// The column of a card whose strategy cannot be read: it has no phase to stand in.
pub const UNREADABLE: &str = "unreadable";

fn invalid(why: impl Into<String>) -> Error {
    Error::Types(TypeError::Validation(why.into()))
}

// -------------------------------------------------------------------------------------------------
// The request
// -------------------------------------------------------------------------------------------------

/// Which cards by their claim.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Claimed {
    /// Every card.
    #[default]
    Any,
    /// Only cards some principal holds the claim of.
    Claimed,
    /// Only cards no one holds.
    Unclaimed,
}

/// Which cards by their plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum PlanFilter {
    /// Every card.
    #[default]
    Any,
    /// Only the cards under this plan's steps.
    Plan(String),
    /// Only the cards under no plan: a one-off under a design, or a task under no design.
    NoPlan,
}

/// What `task.board` shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct BoardFilter {
    /// One repo, or every repo (`None`).
    pub repo: Option<String>,
    /// One plan, or no plan.
    pub plan: PlanFilter,
    /// One plan step, by uid.
    pub step: Option<String>,
    /// One strategy, by name: `name@2` and `default:name` match `name` ([`strategy_base`]).
    pub strategy: Option<String>,
    /// By claim.
    pub claimed: Claimed,
    /// Include the landed and cancelled cards (at most [`MAX_SETTLED`]).
    pub settled: bool,
    /// At most this many unsettled cards (at most [`MAX_CARDS`], the default).
    pub limit: Option<usize>,
    /// One lane ([`Lane`]): what unfolding a lane on the board reads.
    pub lane: Option<Lane>,
    /// One work state, by its word ([`WorkState::as_str`]: `active`, `claimed`, `waiting`).
    pub state: Option<String>,
    /// Skip this many unsettled cards first: the next page after "N more not shown".
    pub offset: usize,
}

/// The lane a card is in when the board is grouped by plan step: **the one rule**, so the CLI
/// (`jkb task board --by-step`) and the app group alike.
///
/// - [`Lane::Step`]: the task sits under a step of a real plan.
/// - [`Lane::OpenWork`]: the task is in its repo's Open work inbox and has entered the workflow
///   (it has a recorded workflow move, or has been claimed).
/// - [`Lane::NoPlan`]: every other task: under no plan, or in the Open work inbox and never
///   designed, claimed or moved (most are older than the workflow).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Lane {
    /// One step of a real plan.
    Step {
        /// The plan's uid.
        plan: String,
        /// The step's uid.
        step: String,
    },
    /// The Open work inbox, started tasks only.
    OpenWork,
    /// Under no plan, or in the Open work inbox untouched.
    NoPlan,
}

impl Lane {
    /// The lane of a task sitting at `place` (`None`: under no design), which `entered` says has
    /// entered the workflow (a recorded workflow move, or a claim, now or before).
    fn of(place: Option<&Place>, entered: bool) -> Self {
        let plan = place.and_then(|p| p.plan.as_ref());
        let step = place.and_then(|p| p.step.as_ref());
        match (plan, step) {
            (Some(_), Some(step)) if plan::is_triage_step_uid(&step.uid) => {
                if entered {
                    Self::OpenWork
                } else {
                    Self::NoPlan
                }
            }
            (Some((plan, _)), Some(step)) => Self::Step {
                plan: plan.clone(),
                step: step.uid.clone(),
            },
            _ => Self::NoPlan,
        }
    }
}

/// How many cards one lane holds: what a folded lane shows instead of its cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneFacet {
    /// The lane.
    pub lane: Lane,
    /// Its cards, in the repo and settled scope.
    pub count: usize,
}

/// One plan of the board's scope, with every step (a step with no open task too): what the Plans
/// view and the lanes draw, since the cards alone only know the steps that hold one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanOutline {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its design's uid.
    pub design: String,
    /// Its steps, in order.
    pub steps: Vec<StepRef>,
    /// The live sessions launched on it ([`work_state::launched_live`]): on it whether or not they
    /// hold a claim now, so its Execute can say before the click why it would be refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<work_state::Worker>,
}

// -------------------------------------------------------------------------------------------------
// The answer
// -------------------------------------------------------------------------------------------------

/// A plan step a card sits under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRef {
    /// Its uid.
    pub uid: String,
    /// Its words.
    pub text: String,
    /// Its place among its plan's steps, from 1.
    pub number: usize,
    /// Whether it is finished: it holds at least one task and every one is done or cancelled
    /// (`Snapshot::step_finished`). An empty step is not finished: it is work still to plan.
    #[serde(default)]
    pub finished: bool,
}

/// A card's place in the work queue: its entry's positions, from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuePlace {
    /// In its repo's queue.
    pub repo_position: usize,
    /// In the global queue.
    pub global_position: usize,
}

/// One task on the board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    /// The task, in the session summary's shape ([`timeline::hold`]); `claimed` means some
    /// principal holds its claim.
    pub hold: Hold,
    /// The column it is drawn in: its phase, `landed` or `cancelled` for a settled task (by its
    /// phase, else by its status: a task marked done or cancelled is settled whatever its phase
    /// says), or [`UNREADABLE`].
    pub column: String,
    /// Its priority (`!p<n>`), when it has one.
    pub priority: Option<i64>,
    /// Who holds its claim.
    pub claimed_by: Option<String>,
    /// Its repo ([`repo_of_task`]).
    pub repo: Option<String>,
    /// The design it sits under.
    pub design: Option<TaskRef>,
    /// The plan it sits under.
    pub plan: Option<TaskRef>,
    /// The plan step it sits under.
    pub step: Option<StepRef>,
    /// Who acts next ([`wf::Current::next_actor`]); empty when its strategy cannot be read.
    pub next_role: String,
    /// What the caller could do from its phase ([`workflow::moves`]); empty when its strategy
    /// cannot be read.
    pub moves: Vec<MoveOption>,
    /// Its queue entry's positions; `None` for a card no queue entry holds.
    pub queue: Option<QueuePlace>,
    /// Its lane when the board is grouped by plan step ([`Lane`]).
    pub lane: Lane,
    /// Where it stands now ([`work_state`]); `None` for a settled card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkState>,
}

/// How many settled cards match, by column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledCounts {
    /// Landed (or done).
    pub landed: usize,
    /// Cancelled.
    pub cancelled: usize,
}

impl SettledCounts {
    fn count(&mut self, cancelled: bool) {
        if cancelled {
            self.cancelled += 1;
        } else {
            self.landed += 1;
        }
    }
}

/// A plan the repo's cards sit under, and how many.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanFacet {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
    /// Its cards.
    pub count: usize,
}

/// A plan step the repo's cards sit under, and how many.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepFacet {
    /// Its uid.
    pub uid: String,
    /// Its words.
    pub text: String,
    /// Its plan's uid.
    pub plan: String,
    /// Its cards.
    pub count: usize,
}

/// A strategy the repo's cards run, and how many.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyFacet {
    /// Its name ([`strategy_base`]).
    pub name: String,
    /// Its cards.
    pub count: usize,
}

/// What the pickers offer: the values present among the repo's cards (the settled ones only when
/// asked for), with counts, before the plan, step, strategy and claim filters. Each facet's values
/// partition those cards (`plans` with `no_plan`; `steps` the planned ones), except that a card
/// whose strategy cannot be read is in none of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facets {
    /// The plans.
    pub plans: Vec<PlanFacet>,
    /// The cards under no plan.
    pub no_plan: usize,
    /// The steps.
    pub steps: Vec<StepFacet>,
    /// The strategies.
    pub strategies: Vec<StrategyFacet>,
    /// The claimed cards.
    pub claimed: usize,
    /// The unclaimed cards.
    pub unclaimed: usize,
    /// The cards in each lane ([`Lane`]), every card counted, an unreadable one too: what a folded
    /// lane shows.
    #[serde(default)]
    pub lanes: Vec<LaneFacet>,
}

/// `task.board`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    /// The repo it shows, or `None` for every repo.
    pub repo: Option<String>,
    /// The columns, in phase order: the unsettled phases.
    pub columns: Vec<String>,
    /// The cards, in board order: the unsettled ones by [`order`], then the settled ones (when
    /// asked), most recently settled first.
    pub cards: Vec<Card>,
    /// The cards whose strategy cannot be read: no phase is guessed, so they have no moves.
    pub unreadable: Vec<Card>,
    /// How many settled cards match, whether or not they were asked for.
    pub settled_counts: SettledCounts,
    /// How many cards match, before the caps.
    pub total: usize,
    /// How many matching cards the caps left out.
    pub truncated: usize,
    /// What the pickers offer.
    pub facets: Facets,
    /// Why the work queue could not be read, when it could not: every card is then unranked, in
    /// priority-then-age order, and a client says so rather than showing that order as the queue's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_unreadable: Option<String>,
    /// Every plan in the board's repo scope with all of its steps, in queue order: what the Plans
    /// view draws, and the lanes a step with no card still has.
    #[serde(default)]
    pub plans: Vec<PlanOutline>,
    /// How many unsettled cards were skipped before these ([`BoardFilter::offset`]).
    #[serde(default)]
    pub offset: usize,
    /// How many plans [`Board::plans`] leaves out as finished (every step finished): what a
    /// client's "show finished" control names. 0 when the settled work was asked for, since the
    /// finished plans are then in `plans`.
    #[serde(default)]
    pub finished_plans: usize,
}

// -------------------------------------------------------------------------------------------------
// Pure rules
// -------------------------------------------------------------------------------------------------

/// A strategy identity's name, as a filter matches it: `default:` and a definition's `@<version>`
/// dropped, so `name@2` and `default:name` both read `name` (the app's `strategyName`).
#[must_use]
pub fn strategy_base(identity: &str) -> &str {
    let rest = identity.strip_prefix("default:").unwrap_or(identity);
    match rest.rsplit_once('@') {
        Some((name, v))
            if !name.is_empty() && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) =>
        {
            name
        }
        _ => rest,
    }
}

/// What [`filter`] and [`facets`] read of one card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Its repo.
    pub repo: Option<String>,
    /// Its plan's uid.
    pub plan: Option<String>,
    /// Its plan's title.
    pub plan_title: String,
    /// Its step's uid.
    pub step: Option<String>,
    /// Its step's words.
    pub step_text: String,
    /// Its strategy's name ([`strategy_base`]); `None` when it cannot be read.
    pub strategy: Option<String>,
    /// Some principal holds its claim.
    pub claimed: bool,
    /// Landed or cancelled.
    pub settled: bool,
    /// Its lane ([`Lane`]).
    pub lane: Lane,
    /// Its work state's word ([`WorkState::as_str`]); `None` for a settled card.
    pub work: Option<&'static str>,
}

impl Candidate {
    /// A card's filter facts from where it sits; its strategy is read later, if at all.
    fn of(
        place: Option<&Place>,
        repo: Option<String>,
        claimed: bool,
        settled: bool,
        lane: Lane,
    ) -> Self {
        let plan = place.and_then(|p| p.plan.as_ref());
        let step = place.and_then(|p| p.step.as_ref());
        Self {
            repo,
            plan: plan.map(|(uid, _)| uid.clone()),
            plan_title: plan.map(|(_, title)| title.clone()).unwrap_or_default(),
            step: step.map(|s| s.uid.clone()),
            step_text: step.map(|s| s.text.clone()).unwrap_or_default(),
            strategy: None,
            claimed,
            settled,
            lane,
            work: None,
        }
    }
}

/// Whether the card is in the repo and settled scope: the base the facets count.
fn in_scope(c: &Candidate, f: &BoardFilter) -> bool {
    f.repo.as_ref().is_none_or(|r| c.repo.as_ref() == Some(r)) && (f.settled || !c.settled)
}

/// **The one filter**: whether `c` shows under `f`.
#[must_use]
pub fn filter(c: &Candidate, f: &BoardFilter) -> bool {
    in_scope(c, f)
        && match &f.plan {
            PlanFilter::Any => true,
            PlanFilter::Plan(p) => c.plan.as_ref() == Some(p),
            PlanFilter::NoPlan => c.plan.is_none(),
        }
        && f.step.as_ref().is_none_or(|s| c.step.as_ref() == Some(s))
        && f.strategy
            .as_deref()
            .is_none_or(|s| c.strategy.as_deref() == Some(strategy_base(s)))
        && match f.claimed {
            Claimed::Any => true,
            Claimed::Claimed => c.claimed,
            Claimed::Unclaimed => !c.claimed,
        }
        && f.lane.as_ref().is_none_or(|l| *l == c.lane)
        && f.state.as_deref().is_none_or(|s| c.work == Some(s))
}

/// The facets of `cands` under `f`: counted over the cards in `f`'s repo and settled scope,
/// before its other filters. A card whose strategy cannot be read is counted in none.
#[must_use]
pub fn facets<'a>(cands: impl IntoIterator<Item = &'a Candidate>, f: &BoardFilter) -> Facets {
    let mut out = Facets::default();
    let mut plans: BTreeMap<&str, PlanFacet> = BTreeMap::new();
    let mut steps: BTreeMap<&str, StepFacet> = BTreeMap::new();
    let mut strategies: BTreeMap<&str, usize> = BTreeMap::new();
    let mut lanes: BTreeMap<&Lane, usize> = BTreeMap::new();
    for c in cands {
        if !in_scope(c, f) {
            continue;
        }
        *lanes.entry(&c.lane).or_default() += 1;
        let Some(strategy) = c.strategy.as_deref() else {
            continue;
        };
        *strategies.entry(strategy).or_default() += 1;
        if c.claimed {
            out.claimed += 1;
        } else {
            out.unclaimed += 1;
        }
        match c.plan.as_deref() {
            Some(p) => {
                plans
                    .entry(p)
                    .or_insert_with(|| PlanFacet {
                        uid: p.to_owned(),
                        title: c.plan_title.clone(),
                        count: 0,
                    })
                    .count += 1;
                if let Some(s) = c.step.as_deref() {
                    steps
                        .entry(s)
                        .or_insert_with(|| StepFacet {
                            uid: s.to_owned(),
                            text: c.step_text.clone(),
                            plan: p.to_owned(),
                            count: 0,
                        })
                        .count += 1;
                }
            }
            None => out.no_plan += 1,
        }
    }
    out.plans = plans.into_values().collect();
    out.steps = steps.into_values().collect();
    out.strategies = strategies
        .into_iter()
        .map(|(name, count)| StrategyFacet {
            name: name.to_owned(),
            count,
        })
        .collect();
    out.lanes = lanes
        .into_iter()
        .map(|(lane, count)| LaneFacet {
            lane: lane.clone(),
            count,
        })
        .collect();
    out
}

/// Which queue's positions [`order`] follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderBy {
    /// One repo's queue.
    Repo,
    /// The global queue.
    Global,
}

/// What [`order`] reads of one card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderKey {
    /// Its queue entry's positions.
    pub queue: Option<QueuePlace>,
    /// Its step's number in its plan (0 for none).
    pub step_number: usize,
    /// Its place in its step's (or its design's) containment walk, depth first: a subtask follows
    /// its parent.
    pub position: usize,
    /// Its priority.
    pub priority: Option<i64>,
    /// When it was created.
    pub created_at: String,
    /// Its row id: the last tie-break.
    pub id: i64,
}

/// **The board's order**, as a permutation of `keys`: cards with a queue entry by its position
/// (`by`'s queue), then their step's number, then their containment place; then the cards with no
/// entry, by priority (none last), then age. Positions come from the queue's own read, never worked
/// out here.
#[must_use]
pub fn order(keys: &[OrderKey], by: OrderBy) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..keys.len()).collect();
    let pos = |k: &OrderKey| {
        k.queue.map(|q| match by {
            OrderBy::Repo => q.repo_position,
            OrderBy::Global => q.global_position,
        })
    };
    idx.sort_by(|&a, &b| {
        let (ka, kb) = (&keys[a], &keys[b]);
        match (pos(ka), pos(kb)) {
            (Some(pa), Some(pb)) => pa
                .cmp(&pb)
                .then(ka.step_number.cmp(&kb.step_number))
                .then(ka.position.cmp(&kb.position))
                .then(ka.id.cmp(&kb.id)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => (ka.priority.is_none(), ka.priority)
                .cmp(&(kb.priority.is_none(), kb.priority))
                .then_with(|| ka.created_at.cmp(&kb.created_at))
                .then(ka.id.cmp(&kb.id)),
        }
    });
    idx
}

// -------------------------------------------------------------------------------------------------
// Reading
// -------------------------------------------------------------------------------------------------

/// Where a task sits under a design, from one walk of the containment table.
#[derive(Debug, Clone, Default)]
struct Place {
    design: Option<(String, String)>,
    design_ns: Option<String>,
    plan: Option<(String, String)>,
    step: Option<StepRef>,
    position: usize,
    /// The step's top task above it (itself at the top): a triage step's queue entry.
    root: String,
}

/// Every task under a design, with where it sits: the walk of the shared graph read
/// ([`Snapshot`]).
fn places(snap: &Snapshot) -> HashMap<i64, Place> {
    let mut out = HashMap::new();
    let uid_of = |id: i64| snap.node(id).map(|n| n.uid.clone()).unwrap_or_default();
    for (&design_id, ns) in snap.designs() {
        let design = Some(snap.titled(design_id));
        for plan_id in snap.of_kind(design_id, plan::PLAN_KIND) {
            let plan = Some(snap.titled(plan_id));
            for (i, step_id) in snap.of_kind(plan_id, design::STEP_KIND).enumerate() {
                let (step_uid, text) = snap.name(step_id);
                let finished = snap.step_finished(step_id);
                for (position, t) in snap.tasks_below(step_id).into_iter().enumerate() {
                    out.insert(
                        t.id,
                        Place {
                            design: design.clone(),
                            design_ns: ns.clone(),
                            plan: plan.clone(),
                            step: Some(StepRef {
                                uid: step_uid.clone(),
                                text: text.clone(),
                                number: i + 1,
                                finished,
                            }),
                            position,
                            root: uid_of(t.top),
                        },
                    );
                }
            }
        }
        for (position, t) in snap.tasks_below(design_id).into_iter().enumerate() {
            out.insert(
                t.id,
                Place {
                    design: design.clone(),
                    design_ns: ns.clone(),
                    position,
                    root: uid_of(t.top),
                    ..Place::default()
                },
            );
        }
    }
    out
}

/// One task as the first read finds it.
struct Row {
    id: ItemId,
    status: Option<String>,
    priority: Option<i64>,
    created_at: String,
    claimant: Option<String>,
    claimed_at_ms: Option<i64>,
    namespace: Option<String>,
    settled_at: String,
}

/// [`rows`]' statement.
fn rows_sql() -> String {
    format!(
        "SELECT i.id, i.uid, i.status, i.priority, i.created_at, i.claimant_id, {claimed},
                (SELECT n.path FROM placements p JOIN namespaces n ON n.id = p.namespace_id
                  WHERE p.item_id = i.id
                  ORDER BY (p.role = 'primary') DESC, p.position LIMIT 1),
                max(i.updated_at,
                    COALESCE((SELECT t.at FROM task_transitions t WHERE t.item_id = i.id
                               ORDER BY t.id DESC LIMIT 1), ''),
                    COALESCE((SELECT w.at FROM workflow_transitions w WHERE w.item_id = i.id
                               ORDER BY w.id DESC LIMIT 1), ''))
           FROM items i INDEXED BY idx_items_task_graph
          WHERE i.kind = 'task' AND EXISTS (SELECT 1 FROM placements p WHERE p.item_id = i.id)
          ORDER BY i.id",
        claimed = timeline::ms("i.claimed_at"),
    )
}

/// Every placed task's card facts. Read from `idx_items_task_graph` (V066) alone, which holds every
/// task column this takes: a task's body is stored before them, so a read of its row walks the
/// body's overflow pages (`every_card_fact_is_read_from_the_task_index` pins it).
fn rows(conn: &Connection) -> Result<Vec<Row>> {
    let sql = rows_sql();
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Row {
                id: ItemId::new(r.get(0)?),
                status: r.get(2)?,
                priority: r.get(3)?,
                created_at: r.get(4)?,
                claimant: r.get(5)?,
                claimed_at_ms: r.get(6)?,
                namespace: r.get(7)?,
                settled_at: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Every queue entry's positions, by entry uid. A queue that cannot be read (an entry's strategy a
/// newer jkb wrote, say) leaves every card unranked rather than failing the board.
///
/// Every entry the queue's own view lists has a place, ranked or not: the view lists the entries no
/// accept placed ([`queue::ViewEntry::unranked`], decided by the queue's one rule) after the placed
/// ones, and the board takes that order as it is. A triage step's entry is its top task, as the
/// queue lists it ([`entry_of`]).
///
/// The second value says why the queue could not be read, when it could not: the board still
/// loads, every card unranked, and says so ([`Board::queue_unreadable`]) — never silently.
fn queue_places(
    conn: &Connection,
    snap: &Snapshot,
    work: HashMap<ItemId, WorkState>,
    launched: HashMap<String, Vec<work_state::Worker>>,
) -> Result<(HashMap<String, QueuePlace>, Option<String>)> {
    let queues = match queue::show_all_in(conn, snap, work, launched) {
        Ok(q) => q,
        Err(Error::Types(e)) => return Ok((HashMap::new(), Some(e.to_string()))),
        Err(e) => return Err(e),
    };
    let global: HashMap<&str, usize> = queues
        .global
        .entries
        .iter()
        .map(|e| (e.uid.as_str(), e.position))
        .collect();
    let mut out = HashMap::new();
    for q in &queues.queues {
        for e in &q.entries {
            if let Some(&g) = global.get(e.uid.as_str()) {
                out.insert(
                    e.uid.clone(),
                    QueuePlace {
                        repo_position: e.position,
                        global_position: g,
                    },
                );
            }
        }
    }
    Ok((out, None))
}

/// The queue entry a card belongs to: its top task's in its repo's triage step, else its plan's.
fn entry_of(place: &Place) -> Option<&str> {
    let step = place.step.as_ref()?;
    if plan::is_triage_step_uid(&step.uid) {
        return Some(&place.root);
    }
    place.plan.as_ref().map(|(uid, _)| uid.as_str())
}

/// The column of a readable task: its phase, or for a settled one `landed`/`cancelled` — by its
/// phase, else by its status, since a task marked done or cancelled is settled whatever its
/// workflow says.
fn column_of(phase: Phase, status: Option<&str>) -> (String, bool) {
    if phase.is_settled() {
        return (phase.as_str().to_owned(), true);
    }
    match status.and_then(TaskStatus::from_db_str) {
        Some(TaskStatus::Done) => (Phase::Landed.as_str().to_owned(), true),
        Some(TaskStatus::Cancelled) => (Phase::Cancelled.as_str().to_owned(), true),
        _ => (phase.as_str().to_owned(), false),
    }
}

/// One task while the board is being built.
struct Building {
    row: Row,
    place: Option<Place>,
    current: std::result::Result<wf::Current, String>,
    column: String,
    cand: Candidate,
    key: OrderKey,
    work: Option<WorkState>,
}

/// Every task in `f`'s repo, with what the filters and the order read of it; the settled ones not
/// asked for are only counted, into the returned [`SettledCounts`], and their strategy is read only
/// when a strategy filter needs it (settled tasks are most of a long-lived database).
fn gather(conn: &crate::Conn<'_>, f: &BoardFilter) -> Result<Gathered> {
    let snap = Snapshot::read(conn)?;
    let all = rows(conn)?;
    let places = places(&snap);
    // Every unfinished task's work state, derived once for the cards and the queue alike.
    let work = work_state::of_tasks(conn, &snap, &[])?;
    // The live sessions launched on each plan, read once for the queue and the outlines alike.
    let launched = work_state::launched_live(conn, &[])?;
    let (queue, queue_unreadable) = queue_places(conn, &snap, work.clone(), launched.clone())?;
    let entered = entered_workflow(conn, &untouched_inbox(&all, &places))?;
    let phases = stored_phases(conn)?;

    let with_settled = with_settled(f);
    let mut settled_counts = SettledCounts::default();
    // First pass: the cards in scope, and which of them need their strategy read.
    let mut kept: Vec<(Row, Option<Place>, Candidate)> = Vec::new();
    for row in all {
        let place = places.get(&row.id.get()).cloned();
        let repo = repo_from(
            place.as_ref().map(|p| p.design_ns.as_deref()),
            row.namespace.as_deref(),
        );
        let stored = phases
            .get(&row.id.get())
            .and_then(|p| Phase::parse(p))
            .map(|p| column_of(p, row.status.as_deref()));
        let settled_guess = stored.as_ref().is_some_and(|(_, settled)| *settled)
            || TaskStatus::is_terminal_str(row.status.as_deref());
        let lane = Lane::of(
            place.as_ref(),
            row.claimant.is_some() || entered.contains(&row.id.get()),
        );
        let mut cand = Candidate::of(
            place.as_ref(),
            repo,
            row.claimant.is_some(),
            settled_guess,
            lane,
        );
        cand.work = work.get(&row.id).map(WorkState::as_str);
        if !in_scope(&cand, &with_settled) {
            continue;
        }
        // A settled task not asked for only counts towards the folded strip: its strategy is read
        // only when a strategy filter needs it (settled tasks are most of a long-lived database).
        if settled_guess && !f.settled && f.strategy.is_none() {
            if filter(&cand, &with_settled) {
                let cancelled = match &stored {
                    Some((column, _)) => column == Phase::Cancelled.as_str(),
                    None => row.status.as_deref() == Some(TaskStatus::Cancelled.as_str()),
                };
                settled_counts.count(cancelled);
            }
            continue;
        }
        kept.push((row, place, cand));
    }
    // Every kept card's workflow in one batched read, not three statements a card.
    let ids: Vec<ItemId> = kept.iter().map(|(r, _, _)| r.id).collect();
    let mut currents = wf::current_many(conn, &ids)?;
    let mut built: Vec<Building> = Vec::new();
    for (row, place, mut cand) in kept {
        let current = currents
            .remove(&row.id)
            .unwrap_or_else(|| Err("its workflow was not read".to_owned()));
        let column = match &current {
            Ok(c) => {
                let (column, settled) = column_of(c.phase, row.status.as_deref());
                cand.settled = settled;
                if settled {
                    cand.work = None;
                }
                cand.strategy = Some(strategy_base(&c.source).to_owned());
                column
            }
            Err(_) => UNREADABLE.to_owned(),
        };
        let key = OrderKey::of(place.as_ref(), &row, &queue);
        let work = if cand.settled {
            None
        } else {
            work.get(&row.id).cloned()
        };
        built.push(Building {
            row,
            place,
            current,
            column,
            cand,
            key,
            work,
        });
    }
    let (outlines, finished_plans) =
        outlines(&snap, f.repo.as_deref(), f.settled, &queue, &launched);
    Ok(Gathered {
        built,
        settled_counts,
        queue_unreadable,
        outlines,
        finished_plans,
    })
}

impl OrderKey {
    /// The order key of `row`, sitting at `place`, by the queue's places.
    fn of(place: Option<&Place>, row: &Row, queue: &HashMap<String, QueuePlace>) -> Self {
        Self {
            queue: place.and_then(entry_of).and_then(|e| queue.get(e).copied()),
            step_number: place
                .and_then(|p| p.step.as_ref().map(|s| s.number))
                .unwrap_or(0),
            position: place.map_or(0, |p| p.position),
            priority: row.priority,
            created_at: row.created_at.clone(),
            id: row.id.get(),
        }
    }
}

/// The phase as stored, read once for every task: what decides whether a task is settled before
/// its strategy is read (settled tasks are most of a long-lived database).
fn stored_phases(conn: &Connection) -> Result<HashMap<i64, String>> {
    let sql = format!("SELECT i.id, {CURRENT_PHASE_SQL} FROM items i WHERE i.kind = 'task'");
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The tasks whose lane depends on whether they entered the workflow: an unclaimed task in an Open
/// work inbox. The rest are asked nothing.
fn untouched_inbox(all: &[Row], places: &HashMap<i64, Place>) -> Vec<i64> {
    all.iter()
        .filter(|r| {
            r.claimant.is_none()
                && places
                    .get(&r.id.get())
                    .and_then(|p| p.step.as_ref())
                    .is_some_and(|s| plan::is_triage_step_uid(&s.uid))
        })
        .map(|r| r.id.get())
        .collect()
}

/// Which of `tasks` have entered the workflow: a recorded workflow move, or a claim ever (a claim
/// given up again is still in the changelog). What tells an Open work task someone started from one
/// nobody has touched ([`Lane::of`]). Both arms are index lookups by task, never a scan of the
/// changelog: `idx_changelog_entity` keys it by `(entity_type, entity_id)`, and the ids are passed
/// as text, the column's type, so the index serves them.
fn entered_workflow(conn: &Connection, tasks: &[i64]) -> Result<std::collections::HashSet<i64>> {
    if tasks.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let as_text: Vec<String> = tasks.iter().map(ToString::to_string).collect();
    let mut stmt = conn.prepare_cached(
        "SELECT item_id FROM workflow_transitions
          WHERE item_id IN (SELECT value FROM json_each(?1))
         UNION
         SELECT CAST(entity_id AS INTEGER) FROM changelog INDEXED BY idx_changelog_entity
          WHERE entity_type = 'items' AND op = 'claim'
            AND entity_id IN (SELECT value FROM json_each(?2))",
    )?;
    let ids = stmt
        .query_map(
            rusqlite::params![
                crate::sql::json_ids(tasks.iter().copied()),
                serde_json::to_string(&as_text).unwrap_or_else(|_| "[]".to_owned()),
            ],
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// Every plan in `repo` (every repo for `None`) with all its steps, in queue order (a plan no
/// queue holds after, by uid). As the queue lists them ([`queue`]): a retired design's plans are
/// not, nor a finished plan (every step finished) unless `settled` asks for the finished work too.
/// The Open work inbox's triage plan is not one: its tasks are the Open work and No plan lanes.
/// Also returns how many finished plans it left out.
fn outlines(
    snap: &Snapshot,
    repo: Option<&str>,
    settled: bool,
    queue: &HashMap<String, QueuePlace>,
    launched: &HashMap<String, Vec<work_state::Worker>>,
) -> (Vec<PlanOutline>, usize) {
    let mut out = Vec::new();
    let mut finished_plans = 0;
    for (&design_id, ns) in snap.designs() {
        if snap.retired(design_id) || snap.under_retired(design_id) {
            continue;
        }
        if repo.is_some_and(|r| repo_from(Some(ns.as_deref()), None).as_deref() != Some(r)) {
            continue;
        }
        let design_uid = snap
            .node(design_id)
            .map(|n| n.uid.clone())
            .unwrap_or_default();
        for plan_id in snap.of_kind(design_id, plan::PLAN_KIND) {
            let (uid, title) = snap.titled(plan_id);
            if plan::is_triage_plan_uid(&uid) {
                continue;
            }
            let ids: Vec<i64> = snap.of_kind(plan_id, design::STEP_KIND).collect();
            let finished: Vec<bool> = ids.iter().map(|&s| snap.step_finished(s)).collect();
            if !settled && !finished.is_empty() && finished.iter().all(|&f| f) {
                finished_plans += 1;
                continue;
            }
            let steps: Vec<StepRef> = ids
                .iter()
                .zip(finished)
                .enumerate()
                .map(|(i, (&step_id, finished))| {
                    let (uid, text) = snap.name(step_id);
                    StepRef {
                        uid,
                        text,
                        number: i + 1,
                        finished,
                    }
                })
                .collect();
            out.push(PlanOutline {
                sessions: launched.get(&uid).cloned().unwrap_or_default(),
                uid,
                title,
                design: design_uid.clone(),
                steps,
            });
        }
    }
    let by = if repo.is_some() {
        |q: &QueuePlace| q.repo_position
    } else {
        |q: &QueuePlace| q.global_position
    };
    out.sort_by(|a, b| {
        let pa = queue.get(&a.uid).map(by);
        let pb = queue.get(&b.uid).map(by);
        pa.is_none()
            .cmp(&pb.is_none())
            .then(pa.cmp(&pb))
            .then(a.uid.cmp(&b.uid))
    });
    (out, finished_plans)
}

/// What [`gather`] read.
struct Gathered {
    built: Vec<Building>,
    settled_counts: SettledCounts,
    queue_unreadable: Option<String>,
    outlines: Vec<PlanOutline>,
    finished_plans: usize,
}

/// What a shown card needs beyond its own row, read once for every card shown.
struct Shown {
    metas: HashMap<ItemId, item::ItemMeta>,
    tags: HashMap<ItemId, Vec<(String, String)>>,
    rounds: HashMap<ItemId, reviews::ReviewState>,
    /// Each card's history facts, read for every card at once, as a session's summary reads them.
    facts: HashMap<ItemId, timeline::HoldFacts>,
    describes: timeline::Describes,
}

impl Shown {
    fn read(conn: &Connection, ids: &[ItemId]) -> Result<Self> {
        Ok(Self {
            metas: item::get_many(conn, ids)?,
            tags: tag::applications_for(conn, ids)?,
            rounds: reviews::state_for(conn, ids)?,
            facts: timeline::HoldFacts::read_many(conn, ids)?,
            describes: timeline::Describes::default(),
        })
    }

    /// `b` as a card, its moves previewed for `roles`; `None` for a task gone since it was read.
    fn card(&self, conn: &Connection, roles: &[Role], b: &Building) -> Result<Option<Card>> {
        let Some(meta) = self.metas.get(&b.row.id) else {
            return Ok(None);
        };
        let claim = b.row.claimant.as_ref().map(|_| b.row.claimed_at_ms);
        let hold = timeline::hold(
            conn,
            b.row.id,
            meta,
            claim,
            &[],
            self.tags.get(&b.row.id),
            self.rounds.get(&b.row.id).map_or(0, |r| r.namespaces.len()),
            None,
            self.facts.get(&b.row.id).cloned().unwrap_or_default(),
            &self.describes,
        )?;
        let (next_role, moves) = match &b.current {
            Ok(c) => (
                c.next_actor(b.row.status.as_deref()).0.as_str().to_owned(),
                card_moves(c, roles, b.cand.settled),
            ),
            Err(_) => (String::new(), Vec::new()),
        };
        let place = b.place.as_ref();
        Ok(Some(Card {
            hold,
            column: b.column.clone(),
            claimed_by: b.row.claimant.clone(),
            priority: b.row.priority,
            repo: b.cand.repo.clone(),
            design: place
                .and_then(|p| p.design.clone())
                .map(|(uid, title)| TaskRef { uid, title }),
            plan: place
                .and_then(|p| p.plan.clone())
                .map(|(uid, title)| TaskRef { uid, title }),
            step: place.and_then(|p| p.step.clone()),
            next_role,
            moves,
            queue: b.key.queue,
            lane: b.cand.lane.clone(),
            work: b.work.clone(),
        }))
    }
}

/// A card's moves ([`workflow::moves`]). A settled card's only move is `reopen`, and only where it
/// moves the card: a task marked done or cancelled whose workflow never left, say, `design` has none
/// (no graph reopens from there), and one at `implement` would "reopen" to where it already is.
fn card_moves(current: &wf::Current, roles: &[Role], settled: bool) -> Vec<MoveOption> {
    let mut moves = workflow::moves(current, roles);
    if settled {
        moves.retain(|m| m.event == WorkflowEvent::Reopen && m.to != current.phase);
    }
    moves
}

/// `f` with the settled cards in scope: what the folded strip's counts are filtered by.
fn with_settled(f: &BoardFilter) -> BoardFilter {
    BoardFilter {
        settled: true,
        ..f.clone()
    }
}

/// The board under `f`, with each card's moves previewed for `roles`.
///
/// # Errors
/// A database error.
pub fn board(conn: &crate::Conn<'_>, roles: &[Role], f: &BoardFilter) -> Result<Board> {
    if f.limit == Some(0) {
        return Err(invalid("a limit of at least 1"));
    }
    if let Some(s) = f.state.as_deref() {
        if !["active", "claimed", "waiting"].contains(&s) {
            return Err(invalid(format!(
                "a work state of active, claimed or waiting, not `{s}`"
            )));
        }
    }
    let limit = f.limit.unwrap_or(MAX_CARDS).min(MAX_CARDS);
    let Gathered {
        built,
        mut settled_counts,
        queue_unreadable,
        outlines,
        finished_plans,
    } = gather(conn, f)?;
    let with_settled = with_settled(f);
    let facets = facets(built.iter().map(|b| &b.cand), f);
    let mut live = Vec::new();
    let mut settled = Vec::new();
    let mut unreadable = Vec::new();
    for (i, b) in built.iter().enumerate() {
        if !filter(&b.cand, &with_settled) {
            continue;
        }
        if b.current.is_ok() && b.cand.settled {
            settled_counts.count(b.column == Phase::Cancelled.as_str());
        }
        if !filter(&b.cand, f) {
            continue;
        }
        match (&b.current, b.cand.settled) {
            (Err(_), _) => unreadable.push(i),
            (Ok(_), true) => settled.push(i),
            (Ok(_), false) => live.push(i),
        }
    }
    let total = live.len() + settled.len() + unreadable.len();
    let keys: Vec<OrderKey> = live.iter().map(|&i| built[i].key.clone()).collect();
    let by = if f.repo.is_some() {
        OrderBy::Repo
    } else {
        OrderBy::Global
    };
    let mut live: Vec<usize> = order(&keys, by).into_iter().map(|k| live[k]).collect();
    let offset = f.offset.min(live.len());
    live.drain(..offset);
    let mut keep = limit;
    live.truncate(keep);
    keep -= live.len();
    unreadable.truncate(keep);
    settled.sort_by(|&a, &b| {
        built[b]
            .row
            .settled_at
            .cmp(&built[a].row.settled_at)
            .then(built[b].row.id.get().cmp(&built[a].row.id.get()))
    });
    settled.truncate(MAX_SETTLED);
    let truncated = total - offset - live.len() - settled.len() - unreadable.len();

    let ids: Vec<ItemId> = live
        .iter()
        .chain(&settled)
        .chain(&unreadable)
        .map(|&i| built[i].row.id)
        .collect();
    let shown = Shown::read(conn, &ids)?;
    let mut cards = Vec::new();
    for &i in live.iter().chain(&settled) {
        if let Some(c) = shown.card(conn, roles, &built[i])? {
            cards.push(c);
        }
    }
    let mut unreadable_cards = Vec::new();
    for &i in &unreadable {
        if let Some(c) = shown.card(conn, roles, &built[i])? {
            unreadable_cards.push(c);
        }
    }
    Ok(Board {
        repo: f.repo.clone(),
        columns: <Phase as jkb_fsm::State>::ALL
            .iter()
            .filter(|p| !jkb_fsm::State::is_settled(**p))
            .map(|p| p.as_str().to_owned())
            .collect(),
        cards,
        unreadable: unreadable_cards,
        settled_counts,
        total,
        truncated,
        facets,
        queue_unreadable,
        plans: outlines,
        offset,
        finished_plans,
    })
}
