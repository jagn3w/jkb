//! Task workflows: the phases a piece of work passes through, who may move it, and what the path
//! forward is (design D52.5, `openspec/changes/jkb-rbac-workflows/`).
//!
//! A second axis over a task, beside its lifecycle status ([`crate::lifecycle`]): the lifecycle says
//! whether the task is claimed, in review or landed; the workflow says *which kind of work* is owed
//! next — a design, an implementation, a review round, a systemic review — and therefore which role
//! acts. `in_progress` spans design, implementation and review alike, which is why the two are not
//! one machine.
//!
//! **A strategy is a composition** ([`strategy`]): an execution **graph** (a `&'static` table below,
//! walked by `jkb-fsm`'s checks like every other machine here), permission **toggles** the operator
//! chooses, and **attributes** the graph's guards read. Named strategies are presets over that, and
//! the operator can define more without code.
//!
//! **This module is pure**, like [`crate::lifecycle`]: guards read [`WorkflowFacts`], which
//! [`store::observe`] gathers, so every rule is exercisable from a literal.

pub mod agents;
pub mod approvals;
pub mod decisions;
pub mod notice;
pub mod store;
pub mod strategy;

use jkb_fsm::{
    all_of, require_no, require_yes, Denial, Dest, Event, EventKind, Fact, Machine, State,
    Stateful, Transition, Verdict,
};
use jkb_types::TaskStatus;

/// The longest description accepted, in characters: an agent template's, a strategy definition's or
/// an agent set's.
pub const MAX_DESCRIBE_CHARS: usize = 500;

/// The one rule a description meets, wherever it is written: non-empty once trimmed, and at most
/// [`MAX_DESCRIBE_CHARS`] characters. Agent templates, strategy definitions and agent sets all call
/// it, so the three cannot drift apart.
///
/// # Errors
/// [`crate::Error::Types`] for an empty or over-long description.
pub fn validate_describe(describe: &str) -> crate::Result<()> {
    if describe.trim().is_empty() || describe.chars().count() > MAX_DESCRIBE_CHARS {
        return Err(crate::Error::Types(jkb_types::Error::Validation(format!(
            "a description of 1 to {MAX_DESCRIBE_CHARS} characters"
        ))));
    }
    Ok(())
}

/// Where a task's work stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// The design is being gathered and written.
    Design,
    /// The design waits for whoever the strategy says approves it.
    DesignReview,
    /// The code is being written — first, or again after a review found must-fixes.
    Implement,
    /// A review round is owed, or its result is being observed.
    Review,
    /// Review keeps finding the same areas: the systemic cause is being looked for.
    SystemicReview,
    /// The last round came back clean; the work waits for whoever the strategy says lands.
    Landable,
    /// It landed. Settled.
    Landed,
    /// It will not be done. Settled.
    Cancelled,
}

impl State for Phase {
    const ALL: &'static [Self] = &[
        Self::Design,
        Self::DesignReview,
        Self::Implement,
        Self::Review,
        Self::SystemicReview,
        Self::Landable,
        Self::Landed,
        Self::Cancelled,
    ];
    const NOUN: &'static str = "a workflow";

    fn name(self) -> &'static str {
        match self {
            Self::Design => "design",
            Self::DesignReview => "design_review",
            Self::Implement => "implement",
            Self::Review => "review",
            Self::SystemicReview => "systemic_review",
            Self::Landable => "landable",
            Self::Landed => "landed",
            Self::Cancelled => "cancelled",
        }
    }

    fn is_settled(self) -> bool {
        matches!(self, Self::Landed | Self::Cancelled)
    }
}

impl Phase {
    /// The stored name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.name()
    }

    /// Parse a stored or typed name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.name() == name)
    }
}

impl serde::Serialize for Phase {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for Phase {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let name = String::deserialize(d)?;
        Self::parse(&name)
            .ok_or_else(|| serde::de::Error::custom(format!("no workflow phase `{name}`")))
    }
}

/// Something that happens to a task's workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkflowEvent {
    /// The design is written.
    SubmitDesign,
    /// The design is approved.
    ApproveDesign,
    /// The design is sent back.
    RejectDesign,
    /// The implementation is ready for a review round.
    SubmitWork,
    /// The systemic review found a code-pattern fix: back to implementation.
    SubmitSystemic,
    /// The systemic review found that the design itself must change — something that changes how
    /// the operator understands the system (operator decision 6). Back to design.
    SystemicRedesign,
    /// A landable task needs more work after all.
    Rework,
    /// It will not be done.
    Cancel,
    /// Pick a landed or cancelled task back up — the operator's alone, and only once the task itself is
    /// back to work (`jkb task set <uid> --status open`), or the next observe would put it straight
    /// back. Never reconciled: a lifecycle reopened by anyone else, or by a synced checkbox, leaves the
    /// workflow parked where the operator acts next.
    Reopen,
    /// The operator names the phase directly. [`Dest::Stated`], so excluded from liveness.
    Override,
    /// The operator asks to see a design someone else approved again, before anything is built on it
    /// (`workflow.revisit`): back to `design_review`, where only the operator may decide it
    /// ([`decisions::Reason::Revisit`]). The operator's alone: [`strategy::BASE`] grants the operator
    /// every event, and no toggle controls this one.
    RevisitDesign,
    /// A new review round found no must-fix.
    ReviewPassed,
    /// A new review round found must-fixes in areas the previous rounds did not.
    ReviewFailed,
    /// A new review round found must-fixes in the same area as the rounds before it.
    ReviewRepeated,
    /// The task's lifecycle recorded a landing.
    ObservedLanded,
    /// The task's lifecycle says it was cancelled.
    ObservedCancelled,
}

impl Event for WorkflowEvent {
    const ALL: &'static [Self] = &[
        Self::SubmitDesign,
        Self::ApproveDesign,
        Self::RejectDesign,
        Self::SubmitWork,
        Self::SubmitSystemic,
        Self::SystemicRedesign,
        Self::Rework,
        Self::Cancel,
        Self::Reopen,
        Self::Override,
        Self::RevisitDesign,
        Self::ReviewPassed,
        Self::ReviewFailed,
        Self::ReviewRepeated,
        Self::ObservedLanded,
        Self::ObservedCancelled,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::SubmitDesign => "submit_design",
            Self::ApproveDesign => "approve_design",
            Self::RejectDesign => "reject_design",
            Self::SubmitWork => "submit_work",
            Self::SubmitSystemic => "submit_systemic",
            Self::SystemicRedesign => "systemic_redesign",
            Self::Rework => "rework",
            Self::Cancel => "cancel",
            Self::Reopen => "reopen",
            Self::Override => "override",
            Self::RevisitDesign => "revisit_design",
            Self::ReviewPassed => "review_passed",
            Self::ReviewFailed => "review_failed",
            Self::ReviewRepeated => "review_repeated",
            Self::ObservedLanded => "observed_landed",
            Self::ObservedCancelled => "observed_cancelled",
        }
    }

    fn kind(self) -> EventKind {
        match self {
            Self::ReviewPassed
            | Self::ReviewFailed
            | Self::ReviewRepeated
            | Self::ObservedLanded
            | Self::ObservedCancelled => EventKind::Reconciled,
            _ => EventKind::Applied,
        }
    }
}

/// A workflow event is also a permission: who may fire it ([`strategy::Strategy::permissions`]).
impl jkb_rbac::Permission for WorkflowEvent {
    const ALL: &'static [Self] = <Self as Event>::ALL;

    fn name(self) -> &'static str {
        <Self as Event>::name(self)
    }
}

impl WorkflowEvent {
    /// The stored name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        <Self as Event>::name(self)
    }

    /// Parse a stored or typed name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        <Self as Event>::ALL
            .iter()
            .copied()
            .find(|e| e.as_str() == name)
    }

    /// Whether the event must carry a written reason. The systemic reviewer's choice between
    /// [`Self::SubmitSystemic`] and [`Self::SystemicRedesign`] decides whether the operator sees the
    /// fix, so the reason is on record for them to judge afterwards; an override is the operator's
    /// own, and says why.
    #[must_use]
    pub const fn needs_reason(self) -> bool {
        matches!(
            self,
            Self::SubmitSystemic | Self::SystemicRedesign | Self::Override
        )
    }

    /// Whether the event is the operator's own hand on the graph rather than a step of its path: an
    /// `override`, which names its phase, and a `revisit_design`, which only the operator fires. A
    /// phase reached only by these is not one the graph reaches by itself
    /// ([`GraphId::reaches_unforced`]).
    #[must_use]
    pub const fn forced(self) -> bool {
        matches!(self, Self::Override | Self::RevisitDesign)
    }
}

impl serde::Serialize for WorkflowEvent {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for WorkflowEvent {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let name = String::deserialize(d)?;
        Self::parse(&name)
            .ok_or_else(|| serde::de::Error::custom(format!("no workflow event `{name}`")))
    }
}

/// One move a caller could make on a task's workflow from where it stands: an applied event the
/// task's graph takes from its phase to a fixed phase, with the caller's verdict.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MoveOption {
    /// The event.
    pub event: WorkflowEvent,
    /// The phase it goes to.
    pub to: Phase,
    /// Whether it must carry a written reason from this caller ([`store::Current::needs_reason`]).
    pub needs_reason: bool,
    /// Whether the caller's roles may fire it under the task's strategy.
    pub allowed: bool,
    /// Why not, when refused: the strategy's denial, naming the roles that may.
    pub refusal: Option<String>,
}

/// **The one rule** for what a caller may do to a task's workflow from where it stands: every
/// applied event the task's graph moves from its phase to a fixed phase (`Dest::To`), in event
/// order, each with `roles`' verdict ([`store::Current::authorize`]: the strategy, then the
/// operator-only design kinds).
/// Refused events are listed too, so a surface can say why before anything is sent.
///
/// Never listed: a reconciled event (only observation fires one), an `override` (its destination
/// is stated by the caller, not the graph), and an event the phase only absorbs as a no-op.
/// `workflow.show`'s `may_fire` is this filtered to the allowed, and the work board's moves are
/// this, so the two cannot disagree. A preview: guards are not run here, and [`store::fire`]
/// checks the role again and decides.
#[must_use]
pub fn moves(current: &store::Current, roles: &[crate::roles::Role]) -> Vec<MoveOption> {
    let machine = current.spec.graph.machine();
    <WorkflowEvent as Event>::ALL
        .iter()
        .copied()
        .filter(|e| e.kind() == EventKind::Applied)
        .filter_map(|e| match machine.accepts(current.phase, e) {
            jkb_fsm::Acceptance::Moves(to) => Some((e, to)),
            _ => None,
        })
        .map(|(event, to)| {
            let (allowed, refusal) = match current.authorize(roles, event) {
                jkb_rbac::Decision::Allow => (true, None),
                jkb_rbac::Decision::Deny(no) => (false, Some(no.to_string())),
            };
            MoveOption {
                event,
                to,
                needs_reason: current.needs_reason(roles, event),
                allowed,
                refusal,
            }
        })
        .collect()
}

/// Everything a workflow guard may look at.
#[derive(Debug, Clone)]
pub struct WorkflowFacts {
    /// The phase — the machine's state.
    pub phase: Phase,
    /// The phase an `override` names.
    pub stated: Option<Phase>,
    /// The task's lifecycle status.
    pub task_status: TaskStatus,
    /// A landing transition speaks for the work — **not** `status = done`, which a synced checkbox
    /// can write (H4).
    pub landed: Fact,
    /// A review round was filed after the task last entered `review`.
    pub new_round: Fact,
    /// The newest round found at least one must-fix.
    pub last_round_must_fix: Fact,
    /// The newest rounds (as many as the strategy's `repeated_area` attribute says) all found
    /// must-fixes in a shared area.
    pub repeated_areas: Fact,
    /// Building has begun since the design was last approved: an implementer was bound to the task,
    /// or its lifecycle moved ([`store::observe_facts`]). What `revisit_design` must not find.
    pub building: Fact,
}

impl WorkflowFacts {
    /// Facts about a task at `phase` where nothing has been observed.
    #[must_use]
    pub const fn at(phase: Phase) -> Self {
        Self {
            phase,
            stated: None,
            task_status: TaskStatus::Open,
            landed: Fact::No,
            new_round: Fact::No,
            last_round_must_fix: Fact::No,
            repeated_areas: Fact::No,
            building: Fact::No,
        }
    }
}

impl Stateful<Phase> for WorkflowFacts {
    fn state(&self) -> Phase {
        self.phase
    }
}

/// A workflow machine. Workflows plan no effects of their own: what a move entails beyond the log
/// row (revoking a settled task's worker grants) is done by [`store`], once, for every move.
pub type WorkflowMachine = Machine<Phase, WorkflowEvent, WorkflowFacts, ()>;

// -------------------------------------------------------------------------------------------
// Guards
// -------------------------------------------------------------------------------------------

/// Neither landed nor cancelled: the review reconciliations must not compete with the observed
/// ends, so each asserts the task is still live.
fn live(f: &WorkflowFacts) -> Verdict<WorkflowEvent> {
    all_of([
        require_no(f.landed, || Denial::new("The work has already landed.")),
        require_no(Fact::from(f.task_status == TaskStatus::Cancelled), || {
            Denial::new("The task is cancelled.")
        }),
    ])
}

fn fresh_round(f: &WorkflowFacts) -> Verdict<WorkflowEvent> {
    require_yes(f.new_round, || {
        Denial::new(
            "No review round has been filed since the work was submitted. Run one \
             (`/jkb-review`), then observe again.",
        )
    })
}

fn review_passed(f: &WorkflowFacts) -> Verdict<WorkflowEvent> {
    all_of([
        live(f),
        fresh_round(f),
        require_no(f.last_round_must_fix, || {
            Denial::new("The newest round found must-fix findings.")
        }),
    ])
}

fn review_failed(f: &WorkflowFacts) -> Verdict<WorkflowEvent> {
    all_of([
        live(f),
        fresh_round(f),
        require_yes(f.last_round_must_fix, || {
            Denial::new("The newest round found no must-fix.")
        }),
        require_no(f.repeated_areas, || {
            Denial::new("The must-fixes repeat an area the rounds before found.")
        }),
    ])
}

fn review_repeated(f: &WorkflowFacts) -> Verdict<WorkflowEvent> {
    all_of([
        live(f),
        fresh_round(f),
        require_yes(f.last_round_must_fix, || {
            Denial::new("The newest round found no must-fix.")
        }),
        require_yes(f.repeated_areas, || {
            Denial::new("The must-fixes do not repeat an area.")
        }),
    ])
}

fn observed_landed(f: &WorkflowFacts) -> Verdict<WorkflowEvent> {
    require_yes(f.landed, || {
        Denial::new("No landing is recorded for this work (a `done` checkbox is not a landing).")
    })
}

fn observed_cancelled(f: &WorkflowFacts) -> Verdict<WorkflowEvent> {
    all_of([
        require_yes(Fact::from(f.task_status == TaskStatus::Cancelled), || {
            Denial::new("The task is not cancelled.")
        }),
        require_no(f.landed, || Denial::new("The work landed.")),
    ])
}

/// The lifecycle put the task back to work: no landing speaks for it and its status is not terminal.
/// What a workflow `reopen` needs. *Round 2:* this also drove an `observed_reopened` reconciliation,
/// which let a coordinator reopen a landed task — `task set --status open`, then any observe — when
/// reopening is the operator's.
fn reopened(f: &WorkflowFacts) -> Verdict<WorkflowEvent> {
    all_of([
        require_no(f.landed, || {
            Denial::new(
                "A landing still speaks for this work. Reopen the task itself first (`jkb task set \
                 <uid> --status open`): the workflow follows the task's lifecycle, or the next observe \
                 would put it straight back.",
            )
        }),
        require_no(Fact::from(f.task_status.is_terminal()), || {
            Denial::new(
                "The task is still finished or cancelled. Reopen the task itself first (`jkb task set \
                 <uid> --status open`).",
            )
        }),
    ])
}

/// Nothing is built on the approved design yet: what sending it back to `design_review` needs, so a
/// running implementer is never pulled out from under. Decided inside the write transaction, never
/// by the screen that offered the move.
fn not_building(f: &WorkflowFacts) -> Verdict<WorkflowEvent> {
    require_no(f.building, || {
        Denial::new(
            "Building has begun since the design was approved (an implementer is bound to the task, \
             or its lifecycle moved): revisit it with a change task instead (`jkb workflow revisit`).",
        )
    })
}

fn stated(f: &WorkflowFacts) -> Option<Phase> {
    f.stated
}

impl WorkflowEvent {
    /// What this event's guard checks, in plain words, for a person reading the graph (the app's
    /// Lifecycle pane): `None` for an event no row guards. `area` is the strategy's
    /// `repeated_area` attribute, which the review guards read.
    ///
    /// Keyed by event because every guarded row of one event carries the same guard here, which
    /// `one_guard_per_event` pins; a row of the event that is unguarded (`implement --reopen-->
    /// implement`) checks nothing, so a caller shows this only for a guarded row.
    #[must_use]
    pub fn describe_guard(self, area: &strategy::RepeatedArea) -> Option<String> {
        let live = "the work has not landed and the task is not cancelled";
        let fresh = "a review round was filed since the work was submitted";
        let unit = area.scope.unit();
        let repeated = format!(
            "the newest {} rounds all flagged must-fixes in the same {unit}",
            area.rounds
        );
        Some(match self {
            Self::ReviewPassed => format!("{fresh} and found no must-fix; {live}"),
            Self::ReviewFailed => {
                format!("{fresh} and found must-fixes, but not {repeated}; {live}")
            }
            Self::ReviewRepeated => format!("{fresh} and found must-fixes, and {repeated}; {live}"),
            Self::ObservedLanded => {
                "a landing is recorded for the work (a `done` checkbox is not a landing)".to_owned()
            }
            Self::ObservedCancelled => {
                "the task is cancelled and its work has not landed".to_owned()
            }
            Self::Reopen => "the task itself is back to work: no landing speaks for it and its \
                             status is neither done nor cancelled (`jkb task set <uid> --status \
                             open` first)"
                .to_owned(),
            Self::RevisitDesign => "nothing is built on the design yet: no implementer has been \
                                    bound to the task and its lifecycle has not moved since the \
                                    design was approved"
                .to_owned(),
            Self::SubmitDesign
            | Self::ApproveDesign
            | Self::RejectDesign
            | Self::SubmitWork
            | Self::SubmitSystemic
            | Self::SystemicRedesign
            | Self::Rework
            | Self::Cancel
            | Self::Override => return None,
        })
    }

    /// The command that fires this event (`<uid>` stands for the task): `jkb workflow fire` for an
    /// act, with the reason or destination it needs; `jkb workflow observe` for an observation,
    /// which takes the one step the facts call for.
    #[must_use]
    pub fn command(self) -> String {
        match (jkb_fsm::Event::kind(self), self) {
            (EventKind::Reconciled, _) => "jkb workflow observe <uid>".to_owned(),
            (_, Self::Override) => {
                "jkb workflow fire <uid> override --to <phase> --reason <why>".to_owned()
            }
            (_, e) if e.needs_reason() => {
                format!("jkb workflow fire <uid> {} --reason <why>", e.as_str())
            }
            (_, e) => format!("jkb workflow fire <uid> {}", e.as_str()),
        }
    }
}

// -------------------------------------------------------------------------------------------
// Graphs
// -------------------------------------------------------------------------------------------

type Row = Transition<Phase, WorkflowEvent, WorkflowFacts, ()>;

const fn row(from: Phase, event: WorkflowEvent, to: Phase) -> Row {
    Transition {
        from,
        event,
        to: Dest::To(to),
        guard: None,
        plan: None,
    }
}

const fn guarded(
    from: Phase,
    event: WorkflowEvent,
    to: Phase,
    guard: fn(&WorkflowFacts) -> Verdict<WorkflowEvent>,
) -> Row {
    Transition {
        from,
        event,
        to: Dest::To(to),
        guard: Some(guard),
        plan: None,
    }
}

const fn override_from(from: Phase) -> Row {
    Transition {
        from,
        event: WorkflowEvent::Override,
        to: Dest::Stated {
            pick: stated,
            among: Phase::ALL,
        },
        guard: None,
        plan: None,
    }
}

/// A graph's table: its own `submit_design` row, then every row every graph shares. A macro rather
/// than two copies, so the shared rows cannot drift between graphs — the twinned-rule defect this
/// repository keeps paying for.
macro_rules! graph {
    ($submit_design:expr) => {
        &[
            $submit_design,
            row(
                Phase::DesignReview,
                WorkflowEvent::ApproveDesign,
                Phase::Implement,
            ),
            row(
                Phase::DesignReview,
                WorkflowEvent::RejectDesign,
                Phase::Design,
            ),
            row(Phase::Implement, WorkflowEvent::SubmitWork, Phase::Review),
            guarded(
                Phase::Review,
                WorkflowEvent::ReviewPassed,
                Phase::Landable,
                review_passed,
            ),
            guarded(
                Phase::Review,
                WorkflowEvent::ReviewFailed,
                Phase::Implement,
                review_failed,
            ),
            guarded(
                Phase::Review,
                WorkflowEvent::ReviewRepeated,
                Phase::SystemicReview,
                review_repeated,
            ),
            row(
                Phase::SystemicReview,
                WorkflowEvent::SubmitSystemic,
                Phase::Implement,
            ),
            row(
                Phase::SystemicReview,
                WorkflowEvent::SystemicRedesign,
                Phase::Design,
            ),
            row(Phase::Landable, WorkflowEvent::Rework, Phase::Implement),
            guarded(
                Phase::Implement,
                WorkflowEvent::RevisitDesign,
                Phase::DesignReview,
                not_building,
            ),
            // Revisiting a design already waiting is nothing to do — declared, as `reopen`'s is.
            row(
                Phase::DesignReview,
                WorkflowEvent::RevisitDesign,
                Phase::DesignReview,
            ),
            // Every live phase can observe its end, be cancelled, and be overridden.
            guarded(
                Phase::Design,
                WorkflowEvent::ObservedLanded,
                Phase::Landed,
                observed_landed,
            ),
            guarded(
                Phase::DesignReview,
                WorkflowEvent::ObservedLanded,
                Phase::Landed,
                observed_landed,
            ),
            guarded(
                Phase::Implement,
                WorkflowEvent::ObservedLanded,
                Phase::Landed,
                observed_landed,
            ),
            guarded(
                Phase::Review,
                WorkflowEvent::ObservedLanded,
                Phase::Landed,
                observed_landed,
            ),
            guarded(
                Phase::SystemicReview,
                WorkflowEvent::ObservedLanded,
                Phase::Landed,
                observed_landed,
            ),
            guarded(
                Phase::Landable,
                WorkflowEvent::ObservedLanded,
                Phase::Landed,
                observed_landed,
            ),
            guarded(
                Phase::Design,
                WorkflowEvent::ObservedCancelled,
                Phase::Cancelled,
                observed_cancelled,
            ),
            guarded(
                Phase::DesignReview,
                WorkflowEvent::ObservedCancelled,
                Phase::Cancelled,
                observed_cancelled,
            ),
            guarded(
                Phase::Implement,
                WorkflowEvent::ObservedCancelled,
                Phase::Cancelled,
                observed_cancelled,
            ),
            guarded(
                Phase::Review,
                WorkflowEvent::ObservedCancelled,
                Phase::Cancelled,
                observed_cancelled,
            ),
            guarded(
                Phase::SystemicReview,
                WorkflowEvent::ObservedCancelled,
                Phase::Cancelled,
                observed_cancelled,
            ),
            guarded(
                Phase::Landable,
                WorkflowEvent::ObservedCancelled,
                Phase::Cancelled,
                observed_cancelled,
            ),
            row(Phase::Design, WorkflowEvent::Cancel, Phase::Cancelled),
            row(Phase::DesignReview, WorkflowEvent::Cancel, Phase::Cancelled),
            row(Phase::Implement, WorkflowEvent::Cancel, Phase::Cancelled),
            row(Phase::Review, WorkflowEvent::Cancel, Phase::Cancelled),
            row(
                Phase::SystemicReview,
                WorkflowEvent::Cancel,
                Phase::Cancelled,
            ),
            row(Phase::Landable, WorkflowEvent::Cancel, Phase::Cancelled),
            guarded(
                Phase::Landed,
                WorkflowEvent::Reopen,
                Phase::Implement,
                reopened,
            ),
            guarded(
                Phase::Cancelled,
                WorkflowEvent::Reopen,
                Phase::Implement,
                reopened,
            ),
            // Reopening a task already back at work is nothing to do — declared, because a guarded
            // row is never absorbed implicitly (`Machine::accepts`).
            row(Phase::Implement, WorkflowEvent::Reopen, Phase::Implement),

            override_from(Phase::Design),
            override_from(Phase::DesignReview),
            override_from(Phase::Implement),
            override_from(Phase::Review),
            override_from(Phase::SystemicReview),
            override_from(Phase::Landable),
            override_from(Phase::Landed),
            override_from(Phase::Cancelled),
        ]
    };
}

/// `design-gate`: a written design waits in `design_review` for whoever the strategy's
/// `approves_design` toggle names.
static DESIGN_GATE: &[Row] = graph!(row(
    Phase::Design,
    WorkflowEvent::SubmitDesign,
    Phase::DesignReview
));

/// `direct`: a written design goes straight to implementation. `design_review` is reachable only by
/// `override`, and `approve_design` leaves it.
static DIRECT: &[Row] = graph!(row(
    Phase::Design,
    WorkflowEvent::SubmitDesign,
    Phase::Implement
));

/// Which execution graph a strategy runs.
///
/// A graph is always named with the word "graph" (`design-gate graph`), so it cannot be read as the
/// preset strategy of a similar name. `design-gate` was called `reviewed-design` until it was renamed
/// for being a near-anagram of the `design-reviewed` preset: stored pins and definitions still hold
/// the old name and are never rewritten, so it is read forever — by the serde alias here and by
/// [`GraphId::parse`] through [`GraphId::LEGACY_ALIASES`] — while every new write stores the new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GraphId {
    /// A design is reviewed before implementation starts.
    #[serde(rename = "design-gate", alias = "reviewed-design")]
    DesignGate,
    /// A design goes straight to implementation.
    Direct,
}

impl GraphId {
    /// Every graph, for the checks and for listing.
    pub const ALL: &'static [Self] = &[Self::DesignGate, Self::Direct];

    /// Former names still accepted on read, each with the graph it now means. Never written.
    pub const LEGACY_ALIASES: &'static [(&'static str, Self)] =
        &[("reviewed-design", Self::DesignGate)];

    /// The stored and typed name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DesignGate => "design-gate",
            Self::Direct => "direct",
        }
    }

    /// Parse a name: the current one, or a former one in [`Self::LEGACY_ALIASES`].
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|g| g.as_str() == name)
            .or_else(|| {
                Self::LEGACY_ALIASES
                    .iter()
                    .find(|(old, _)| *old == name)
                    .map(|&(_, g)| g)
            })
    }

    /// One sentence on what it is for: why a strategy would run it.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::DesignGate => "A written design waits for approval before implementation starts.",
            Self::Direct => "A written design goes straight to implementation.",
        }
    }

    /// The phases it passes through, as one arrow line.
    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Self::DesignGate => {
                "design → design review → implement ⇄ review (⇄ systemic review) → landable"
            }
            Self::Direct => "design → implement ⇄ review (⇄ systemic review) → landable",
        }
    }

    /// The phases a task passes through when nothing goes back, in order: the steps a session's
    /// *Agents & rules* view draws with the current phase marked. The loops [`GraphId::path`] names
    /// (review back to implement, systemic review) are not steps of their own; each consecutive pair
    /// is an edge of [`GraphId::machine`] (pinned by a test).
    #[must_use]
    pub const fn phases(self) -> &'static [Phase] {
        match self {
            Self::DesignGate => &[
                Phase::Design,
                Phase::DesignReview,
                Phase::Implement,
                Phase::Review,
                Phase::Landable,
                Phase::Landed,
            ],
            Self::Direct => &[
                Phase::Design,
                Phase::Implement,
                Phase::Review,
                Phase::Landable,
                Phase::Landed,
            ],
        }
    }

    /// The graph as a checkable machine.
    #[must_use]
    pub fn machine(self) -> WorkflowMachine {
        Machine {
            transitions: match self {
                Self::DesignGate => DESIGN_GATE,
                Self::Direct => DIRECT,
            },
            initial: Phase::Design,
        }
    }

    /// Whether this graph reaches `phase` other than by the operator's own hand
    /// ([`WorkflowEvent::forced`]: an override or a revisit) — what a toggle that only acts there
    /// needs, or it says nothing.
    #[must_use]
    pub fn reaches_unforced(self, phase: Phase) -> bool {
        let m = self.machine();
        let mut seen = vec![m.initial];
        let mut i = 0;
        while i < seen.len() {
            let from = seen[i];
            for t in m.transitions {
                if t.from == from && !t.event.forced() {
                    if let Dest::To(to) = t.to {
                        if !seen.contains(&to) {
                            seen.push(to);
                        }
                    }
                }
            }
            i += 1;
        }
        seen.contains(&phase)
    }
}

#[cfg(test)]
mod tests;
