//! A strategy: an execution graph, permission toggles and attributes (design D52.5).
//!
//! The operator's clarification is the shape of this module: *who lands is set per strategy, but a
//! strategy can have an execution graph, and permission toggles, maybe other attributes in the
//! future.* So a [`StrategySpec`] composes three independent parts, and named strategies are
//! [`presets`](PRESETS) over it rather than hand-written tables:
//!
//! * **the graph** — [`GraphId`], a checkable `&'static` table;
//! * **toggles** — [`Toggles`], each a grant the operator chooses, bounded by a [domain](TOGGLES)
//!   so no toggle can hand an operator-only power to a worker;
//! * **attributes** — [`Attributes`], knobs the graph's guards read.
//!
//! A spec is serialized with `deny_unknown_fields` and every field defaulted: adding a toggle or an
//! attribute is additive, and an older binary that meets one it does not know **refuses** the task
//! rather than ignoring it — an ignored toggle could only ever mean a laxer policy than was chosen.

use jkb_rbac::{Decision, Grant, Grants as _, OwnedTable, Requirement, RoleBased, RoleTable};
use serde::{Deserialize, Serialize};

use super::{GraphId, Phase, WorkflowEvent};
use crate::roles::Role;
use crate::{Error, Result};

impl Serialize for Role {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Role {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let name = String::deserialize(d)?;
        Self::parse(&name).map_err(serde::de::Error::custom)
    }
}

/// The grants the operator chooses. Each role-valued toggle lists roles **beyond the operator**, who
/// always holds everything; an empty list means the operator alone. A phase-valued toggle
/// ([`ToggleValue::Phases`]) lists the phases its one holder acts in; empty means never.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Toggles {
    /// Who may `approve_design` / `reject_design`.
    pub approves_design: Vec<Role>,
    /// Who may land the task (the `task.land` op).
    pub lands: Vec<Role>,
    /// The phases where the coordinator may write this task's design text. Empty: never. A spec
    /// stored before this toggle existed reads empty, the strictest value.
    pub edits_design: Vec<Phase>,
}

impl Default for Toggles {
    fn default() -> Self {
        Self {
            approves_design: vec![Role::Operator],
            lands: vec![Role::Operator],
            edits_design: Vec::new(),
        }
    }
}

/// What a toggle controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Controls {
    /// These workflow events.
    Events(&'static [WorkflowEvent]),
    /// Landing — an op, not a workflow event.
    Land,
    /// Writing a task's design text — the design ops' text writes, decided by
    /// [`StrategySpec::may_edit_design`].
    DesignText,
}

/// What a toggle's value is, and the values it may ever take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleValue {
    /// A list of roles, drawn from `domain`.
    Roles {
        /// The roles it may name.
        domain: &'static [Role],
    },
    /// A list of phases where `holder` holds the toggle, drawn from `domain`.
    Phases {
        /// The one role the toggle grants.
        holder: Role,
        /// The phases it may name.
        domain: &'static [Phase],
    },
}

/// A toggle's declaration: its name, what it controls, which values it may ever take, and the phase
/// it acts in (a toggle whose graph never reaches that phase says nothing, and is refused).
#[derive(Debug, Clone, Copy)]
pub struct ToggleDef {
    /// The spec field and CLI flag.
    pub name: &'static str,
    /// What it grants, in a few plain words (`approves designs`): how
    /// [`StrategySpec::changes_from`] names it.
    pub label: &'static str,
    /// What it grants.
    pub controls: Controls,
    /// Its value's kind and domain.
    pub value: ToggleValue,
    /// The phase it acts in, if it acts in only one.
    pub acts_in: Option<Phase>,
}

impl ToggleDef {
    /// The roles it may ever grant: a role-valued toggle's domain, or a phase-valued toggle's
    /// holder with the operator, who holds every toggle.
    #[must_use]
    pub fn role_domain(&self) -> Vec<Role> {
        match self.value {
            ToggleValue::Roles { domain } => domain.to_vec(),
            ToggleValue::Phases { holder, .. } => {
                let mut out = vec![Role::Operator];
                if holder != Role::Operator {
                    out.push(holder);
                }
                out
            }
        }
    }

    /// The phases a phase-valued toggle may name; empty for a role-valued one.
    #[must_use]
    pub const fn phase_domain(&self) -> &'static [Phase] {
        match self.value {
            ToggleValue::Phases { domain, .. } => domain,
            ToggleValue::Roles { .. } => &[],
        }
    }
}

/// Every toggle. A new one is a row here, a field in [`Toggles`], an arm in [`Toggles::get`] (and
/// [`Toggles::phases`] for a phase-valued one), and a test; nothing that asks a permission changes.
pub const TOGGLES: &[ToggleDef] = &[
    ToggleDef {
        name: "approves_design",
        label: "approves designs",
        controls: Controls::Events(&[WorkflowEvent::ApproveDesign, WorkflowEvent::RejectDesign]),
        value: ToggleValue::Roles {
            domain: &[Role::Operator, Role::Coordinator],
        },
        acts_in: Some(Phase::DesignReview),
    },
    ToggleDef {
        name: "lands",
        label: "lands",
        controls: Controls::Land,
        value: ToggleValue::Roles {
            domain: &[Role::Operator, Role::Coordinator],
        },
        acts_in: None,
    },
    // `design` stays out of the domain: that phase is the designer's. `landed` and `cancelled` stay
    // out: a settled task is the operator's.
    ToggleDef {
        name: "edits_design",
        label: "edits designs",
        controls: Controls::DesignText,
        value: ToggleValue::Phases {
            holder: Role::Coordinator,
            domain: &[
                Phase::DesignReview,
                Phase::Implement,
                Phase::Review,
                Phase::SystemicReview,
                Phase::Landable,
            ],
        },
        acts_in: None,
    },
];

impl Toggles {
    /// The roles the toggle named `name` grants: a role-valued toggle's list, or — for a
    /// phase-valued one — its holder when it names any phase, and nobody when it names none.
    #[must_use]
    pub fn get(&self, name: &str) -> &[Role] {
        match name {
            "approves_design" => &self.approves_design,
            "lands" => &self.lands,
            "edits_design" if !self.edits_design.is_empty() => &[Role::Coordinator],
            _ => &[],
        }
    }

    /// The phases the phase-valued toggle named `name` lists; empty for a role-valued one.
    #[must_use]
    pub fn phases(&self, name: &str) -> &[Phase] {
        match name {
            "edits_design" => &self.edits_design,
            _ => &[],
        }
    }

    /// Set the role-valued toggle named `name`.
    ///
    /// # Errors
    /// [`Error::Types`] for a toggle that does not exist, or one whose value is phases.
    pub fn set(&mut self, name: &str, roles: Vec<Role>) -> Result<()> {
        match name {
            "approves_design" => self.approves_design = roles,
            "lands" => self.lands = roles,
            "edits_design" => {
                return Err(invalid(
                    "toggle `edits_design` names phases, not roles — set it with its phases",
                ))
            }
            _ => return Err(no_toggle(name)),
        }
        Ok(())
    }

    /// Set the phase-valued toggle named `name`.
    ///
    /// # Errors
    /// [`Error::Types`] for a toggle that does not exist, or one whose value is roles.
    pub fn set_phases(&mut self, name: &str, phases: Vec<Phase>) -> Result<()> {
        match name {
            "edits_design" => self.edits_design = phases,
            "approves_design" | "lands" => {
                return Err(invalid(format!(
                    "toggle `{name}` names roles, not phases — set it with its roles"
                )))
            }
            _ => return Err(no_toggle(name)),
        }
        Ok(())
    }

    /// These toggles widened by a session's grant (`grant`, the toggles of the strategy the operator
    /// set on the session): each toggle [`GRANT_WIDENS`] names is the union of both role lists, in
    /// declaration order and each role once; every toggle [`GRANT_KEEPS`] names stays this one's.
    /// Never narrower than `self`. Destructured, so a toggle added to [`Toggles`] does not compile
    /// until it is placed here, and a test sweeps [`TOGGLES`] against the two lists.
    #[must_use]
    pub fn union(&self, grant: &Self) -> Self {
        let Self {
            approves_design,
            lands,
            edits_design,
        } = self;
        let merge = |own: &[Role], more: &[Role]| {
            let mut out = own.to_vec();
            for r in more {
                if !out.contains(r) {
                    out.push(*r);
                }
            }
            out
        };
        Self {
            approves_design: merge(approves_design, &grant.approves_design),
            lands: merge(lands, &grant.lands),
            edits_design: edits_design.clone(),
        }
    }
}

/// The toggles a session's grant widens ([`Toggles::union`]): who approves designs, and who lands.
pub const GRANT_WIDENS: &[&str] = &["approves_design", "lands"];

/// The toggles a session's grant never touches: they stay the task's own ([`Toggles::union`]).
pub const GRANT_KEEPS: &[&str] = &["edits_design"];

fn no_toggle(name: &str) -> Error {
    invalid(format!(
        "no toggle `{name}` (toggles: {})",
        TOGGLES
            .iter()
            .map(|t| t.name)
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

pub use jkb_types::SelfApproval;

/// What counts as "the same area" for [`RepeatedArea`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AreaScope {
    /// The same file.
    File,
    /// The same directory.
    Directory,
}

impl AreaScope {
    /// The area in a sentence: `file` or `directory`.
    #[must_use]
    pub const fn unit(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
        }
    }
}

/// When must-fixes count as repeating (operator decision 3: the same file in two consecutive
/// rounds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepeatedArea {
    /// The granularity of an area.
    pub scope: AreaScope,
    /// How many consecutive rounds must share one.
    pub rounds: u32,
}

impl Default for RepeatedArea {
    fn default() -> Self {
        Self {
            scope: AreaScope::File,
            rounds: 2,
        }
    }
}

/// The most consecutive rounds `repeated_area` may ask for.
pub const MAX_REPEATED_ROUNDS: u32 = 10;

/// Knobs the graph's guards read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Attributes {
    /// When review findings count as repeating an area.
    pub repeated_area: RepeatedArea,
    /// What a design change approved by its own author gets. A spec stored before this attribute
    /// existed reads `refuse`, the strictest value.
    pub self_approval: SelfApproval,
}

/// A strategy, as stored: which graph, which toggles, which attributes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategySpec {
    /// The execution graph.
    pub graph: GraphId,
    /// The operator's grants.
    #[serde(default)]
    pub toggles: Toggles,
    /// The guards' knobs.
    #[serde(default)]
    pub attributes: Attributes,
}

/// The preset every task runs when nothing else is set (operator decision 1).
pub const DEFAULT_PRESET: &str = "design-reviewed";

/// A named preset.
pub struct Preset {
    /// Its name.
    pub name: &'static str,
    /// One sentence on why to choose it. It does not say which is the default: pickers mark that,
    /// and an operator's `default` definition replaces [`DEFAULT_PRESET`].
    pub describe: &'static str,
    /// Its spec.
    pub spec: fn() -> StrategySpec,
}

/// The presets.
pub const PRESETS: &[Preset] = &[
    Preset {
        name: "design-reviewed",
        describe: "The operator approves each design and lands each task.",
        spec: || StrategySpec {
            graph: GraphId::DesignGate,
            toggles: Toggles::default(),
            attributes: Attributes::default(),
        },
    },
    Preset {
        name: "coordinated",
        describe: "The coordinator may approve designs; the operator lands each task.",
        spec: || StrategySpec {
            graph: GraphId::DesignGate,
            toggles: Toggles {
                approves_design: vec![Role::Operator, Role::Coordinator],
                lands: vec![Role::Operator],
                edits_design: vec![Phase::DesignReview],
            },
            attributes: Attributes::default(),
        },
    },
    Preset {
        name: "autonomous",
        describe: "No design review; the coordinator may land.",
        spec: || StrategySpec {
            graph: GraphId::Direct,
            toggles: Toggles {
                approves_design: vec![Role::Operator],
                lands: vec![Role::Operator, Role::Coordinator],
                edits_design: vec![Phase::Implement],
            },
            // With no design review, refusing would need a second Claude principal for every
            // design change, and allowing would leave no trace.
            attributes: Attributes {
                self_approval: SelfApproval::Mark,
                ..Attributes::default()
            },
        },
    },
];

/// The preset named `name`.
#[must_use]
pub fn preset(name: &str) -> Option<StrategySpec> {
    PRESETS.iter().find(|p| p.name == name).map(|p| (p.spec)())
}

/// The grants every strategy shares — the ones that are not a choice. Toggles add to this.
pub static BASE: RoleTable<Role, WorkflowEvent> = RoleTable {
    grants: &[
        Grant {
            role: Role::Operator,
            permits: <WorkflowEvent as jkb_fsm::Event>::ALL,
        },
        Grant {
            role: Role::Coordinator,
            // Not `submit_design`, `submit_systemic` or `systemic_redesign`: a coordinator schedules
            // and never writes, so a design is a designer's to submit and a systemic finding a
            // systemic reviewer's. Held here rather than left to the coordinator's prompt.
            permits: &[
                WorkflowEvent::SubmitWork,
                WorkflowEvent::Rework,
                WorkflowEvent::Cancel,
            ],
        },
        Grant {
            role: Role::Designer,
            permits: &[WorkflowEvent::SubmitDesign],
        },
        Grant {
            role: Role::Implementer,
            permits: &[WorkflowEvent::SubmitWork],
        },
        Grant {
            role: Role::Reviewer,
            permits: &[],
        },
        Grant {
            role: Role::SystemicReviewer,
            permits: &[
                WorkflowEvent::SubmitSystemic,
                WorkflowEvent::SystemicRedesign,
            ],
        },
        // A deliberation is not a phase of the task's workflow: its roles fire nothing, and a judge
        // firing `approve_design` would be a judge approving.
        Grant {
            role: Role::Investigator,
            permits: &[],
        },
        Grant {
            role: Role::Advocate,
            permits: &[],
        },
        Grant {
            role: Role::Judge,
            permits: &[],
        },
    ],
};

fn invalid(msg: impl Into<String>) -> Error {
    Error::Types(jkb_types::Error::Validation(msg.into()))
}

/// The roles a toggle's list grants, as a sentence names them: the operator, who always holds it,
/// then the listed roles in [`jkb_rbac::Role::ALL`]'s order, so an empty list, `[operator]` and a
/// reordering all read the same.
fn holders(roles: &[Role]) -> String {
    <Role as jkb_rbac::Role>::ALL
        .iter()
        .filter(|r| **r == Role::Operator || roles.contains(r))
        .map(|r| r.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The phases of a phase-valued toggle as a sentence names them, in [`Phase`]'s order, each once.
fn phase_list(phases: &[Phase]) -> Vec<&'static str> {
    <Phase as jkb_fsm::State>::ALL
        .iter()
        .filter(|p| phases.contains(p))
        .map(|p| p.as_str())
        .collect()
}

/// A toggle's value as [`StrategySpec::changes_from`] says it: who holds a role-valued toggle
/// ([`holders`]), or `coordinator in design_review, implement` — `never` when it names no phase —
/// for a phase-valued one.
fn toggle_value(t: &ToggleDef, toggles: &Toggles) -> String {
    match t.value {
        ToggleValue::Roles { .. } => holders(toggles.get(t.name)),
        ToggleValue::Phases { holder, .. } => {
            let phases = phase_list(toggles.phases(t.name));
            if phases.is_empty() {
                "never".to_owned()
            } else {
                format!("{} in {}", holder.as_str(), phases.join(", "))
            }
        }
    }
}

impl StrategySpec {
    /// One line per way this strategy differs from `base` (the default strategy, which each line
    /// names as `default`): its graph, then every [`TOGGLES`] row by its label, then each attribute.
    /// Empty when the two grant and check the same. What `workflow.graph` answers as
    /// `changes_from_default` and `jkb workflow show --graph` prints.
    #[must_use]
    pub fn changes_from(&self, base: &Self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.graph != base.graph {
            lines.push(format!(
                "graph: {} (default: {})",
                self.graph.as_str(),
                base.graph.as_str()
            ));
        }
        for t in TOGGLES {
            let (mine, theirs) = (
                toggle_value(t, &self.toggles),
                toggle_value(t, &base.toggles),
            );
            if mine != theirs {
                lines.push(format!("{}: {mine} (default: {theirs})", t.label));
            }
        }
        // Destructured, so an attribute added to `Attributes` does not compile until it is
        // compared here.
        let Attributes {
            repeated_area,
            self_approval,
        } = &self.attributes;
        if *self_approval != base.attributes.self_approval {
            lines.push(format!(
                "self-approval of a design change: {} (default: {})",
                self_approval.as_str(),
                base.attributes.self_approval.as_str()
            ));
        }
        let base_area = &base.attributes.repeated_area;
        if repeated_area != base_area {
            lines.push(format!(
                "must-fixes repeat after {} rounds in one {} (default: {} in one {})",
                repeated_area.rounds,
                repeated_area.scope.unit(),
                base_area.rounds,
                base_area.scope.unit()
            ));
        }
        lines
    }

    /// Refuse a spec that could not mean what it says (D52.5): a toggle naming a role outside its
    /// domain, a toggle whose graph never reaches the phase it acts in, an attribute out of range,
    /// or a resulting permission table with a defect.
    ///
    /// # Errors
    /// [`Error::Types`] naming the first problem.
    pub fn validate(&self) -> Result<()> {
        for t in TOGGLES {
            let roles = self.toggles.get(t.name);
            let domain = t.role_domain();
            if let Some(r) = roles.iter().find(|r| !domain.contains(r)) {
                return Err(invalid(format!(
                    "toggle `{}` may name only {} (not {})",
                    t.name,
                    domain
                        .iter()
                        .map(|r| r.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    r.as_str()
                )));
            }
            // A phase-valued toggle names phases of its domain, each one the graph reaches without
            // an operator override — the rule `acts_in` holds a role-valued toggle to.
            for &phase in self.toggles.phases(t.name) {
                if !t.phase_domain().contains(&phase) {
                    return Err(invalid(format!(
                        "toggle `{}` may name only the phases {} (not {})",
                        t.name,
                        phase_list(t.phase_domain()).join(", "),
                        phase.as_str()
                    )));
                }
                if !self.graph.reaches_unforced(phase) {
                    return Err(invalid(format!(
                        "toggle `{}` names `{}`, which the `{}` graph reaches only by an operator \
                         override — it would say nothing",
                        t.name,
                        phase.as_str(),
                        self.graph.as_str()
                    )));
                }
            }
            if let Some(phase) = t.acts_in {
                let beyond_operator = roles.iter().any(|r| *r != Role::Operator);
                if beyond_operator && !self.graph.reaches_unforced(phase) {
                    return Err(invalid(format!(
                        "toggle `{}` acts in `{}`, which the `{}` graph reaches only by an operator \
                         override — it would say nothing",
                        t.name,
                        phase.as_str(),
                        self.graph.as_str()
                    )));
                }
            }
        }
        let rounds = self.attributes.repeated_area.rounds;
        if !(2..=MAX_REPEATED_ROUNDS).contains(&rounds) {
            return Err(invalid(format!(
                "repeated_area.rounds of 2 to {MAX_REPEATED_ROUNDS} (got {rounds})"
            )));
        }
        let defects = self.permissions().check();
        if let Some(d) = defects.first() {
            return Err(invalid(format!("the strategy's permission table: {d}")));
        }
        Ok(())
    }

    /// Parse and validate a stored spec. An unknown field is refused — see the module doc.
    ///
    /// # Errors
    /// [`Error::Types`] for a spec this binary cannot read, or one that does not validate.
    pub fn from_json(json: &str) -> Result<Self> {
        let spec: Self = serde_json::from_str(json).map_err(|e| {
            invalid(format!(
                "this task's workflow strategy cannot be read by this jkb ({e}) — a newer jkb may \
                 have set it"
            ))
        })?;
        spec.validate()?;
        Ok(spec)
    }

    /// The stored form.
    ///
    /// # Errors
    /// Never in practice; serialization of this type cannot fail.
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|e| invalid(e.to_string()))
    }

    /// Who may fire which event: [`BASE`] plus the toggles.
    #[must_use]
    pub fn permissions(&self) -> OwnedTable<Role, WorkflowEvent> {
        let mut table = OwnedTable::from_table(&BASE);
        for t in TOGGLES {
            if let Controls::Events(events) = t.controls {
                for &role in self.toggles.get(t.name) {
                    for &e in events {
                        table = table.grant(role, e);
                    }
                }
            }
        }
        table
    }

    /// What firing `event` requires: observations are anyone's (their guards decide), everything
    /// else a role the effective table grants it to.
    #[must_use]
    pub fn requirement(event: WorkflowEvent) -> Requirement<WorkflowEvent> {
        match jkb_fsm::Event::kind(event) {
            jkb_fsm::EventKind::Reconciled => Requirement::Anyone,
            jkb_fsm::EventKind::Applied => Requirement::Permission(event),
        }
    }

    /// May a holder of `roles` fire `event` under this strategy?
    #[must_use]
    pub fn authorize(&self, roles: &[Role], event: WorkflowEvent) -> Decision {
        let table = self.permissions();
        RoleBased::new(&table).decide(roles, Self::requirement(event))
    }

    /// May a holder of `roles` land a task under this strategy? The operator always may.
    #[must_use]
    pub fn may_land(&self, roles: &[Role]) -> Decision {
        if roles
            .iter()
            .any(|r| *r == Role::Operator || self.toggles.lands.contains(r))
        {
            return Decision::Allow;
        }
        let mut allowed: Vec<&'static str> = vec![Role::Operator.as_str()];
        allowed.extend(
            self.toggles
                .lands
                .iter()
                .filter(|r| **r != Role::Operator)
                .map(|r| r.as_str()),
        );
        Decision::Deny(jkb_rbac::Refusal {
            reason: "this task's strategy does not let this caller land it".to_owned(),
            allowed_roles: allowed,
        })
    }

    /// May a holder of `roles` write the design text of a task at `phase` under this strategy? The
    /// operator always may; a designer in `design`, which is its phase; the coordinator in the
    /// phases [`Toggles::edits_design`] lists. Nobody else, ever. A pure table, so every role,
    /// phase and preset can be swept.
    #[must_use]
    pub fn may_edit_design(&self, roles: &[Role], phase: Phase) -> Decision {
        let allowed = roles.iter().any(|r| match r {
            Role::Operator => true,
            Role::Designer => phase == Phase::Design,
            Role::Coordinator => self.toggles.edits_design.contains(&phase),
            Role::Implementer
            | Role::Reviewer
            | Role::SystemicReviewer
            | Role::Investigator
            | Role::Advocate
            | Role::Judge => false,
        });
        if allowed {
            return Decision::Allow;
        }
        let mut who: Vec<&'static str> = vec![Role::Operator.as_str()];
        if phase == Phase::Design {
            who.push(Role::Designer.as_str());
        }
        if self.toggles.edits_design.contains(&phase) {
            who.push(Role::Coordinator.as_str());
        }
        Decision::Deny(jkb_rbac::Refusal {
            reason: format!(
                "this task is at `{}`, where its strategy does not let this caller write its design \
                 text",
                phase.as_str()
            ),
            allowed_roles: who,
        })
    }

    /// Who acts next at `phase`, and what they do — the answer `jkb workflow next` gives.
    #[must_use]
    pub fn next_actor(&self, phase: Phase) -> (Role, &'static str) {
        let first_non_operator = |roles: &[Role]| {
            roles
                .iter()
                .copied()
                .find(|r| *r != Role::Operator)
                .unwrap_or(Role::Operator)
        };
        match phase {
            Phase::Design => (
                Role::Designer,
                "write the design into the task, then `jkb workflow fire <uid> submit_design`",
            ),
            Phase::DesignReview => (
                first_non_operator(&self.toggles.approves_design),
                "read the design, then `jkb workflow fire <uid> approve_design` (or \
                 `reject_design`)",
            ),
            Phase::Implement => (
                Role::Implementer,
                "implement and commit, then `jkb workflow fire <uid> submit_work`",
            ),
            Phase::Review => (
                Role::Reviewer,
                "run a review round (`/jkb-review`), then `jkb workflow observe <uid>`",
            ),
            Phase::SystemicReview => (
                Role::SystemicReviewer,
                "find the systemic cause and record it, then `jkb workflow fire <uid> \
                 submit_systemic --reason …` — or `systemic_redesign --reason …` if the fix \
                 changes how the operator understands the system",
            ),
            Phase::Landable => (
                first_non_operator(&self.toggles.lands),
                "land it: `jkb task land <uid>`",
            ),
            Phase::Landed | Phase::Cancelled => (Role::Operator, "nothing: the task is settled"),
        }
    }
}
