//! The Workflows tab's ops (design D53.7): agent templates (`workflow.agents`, `workflow.agent`,
//! `workflow.agent_copy`, `workflow.agent_set`) over [`jkb_core::workflow::agents`], and a strategy's
//! machines as data (`workflow.graph`).
//!
//! `jkb workflow agent list|show|copy|set|export` and `jkb workflow show --graph` are the CLI for the
//! same ops. The graph is read from the compiled `jkb-fsm` tables ([`jkb_fsm::Machine::table`]) and
//! the strategy's permission table, so what the app draws is the table, never a second copy of it.

use std::collections::BTreeMap;

use jkb_core::roles::Role;
use jkb_core::workflow::agents::{self, Agent, AgentPermissions, Edit, Listed, Pick, Source};
use jkb_core::workflow::store as wf;
use jkb_core::workflow::strategy::{Controls, StrategySpec, ToggleDef, TOGGLES};
use jkb_core::workflow::{Phase, WorkflowEvent};
use jkb_core::{task, WriteMeta};
use jkb_fsm::Table;
use jkb_rbac::{Grants as _, Permission as _};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::rbac::{OpPermission, OP_GRANTS};
use crate::{ApiError, ErrorCode};

fn invalid(why: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Invalid, why)
}

/// An agent template as the ops answer it.
#[allow(clippy::struct_excessive_bools)] // an answer's independent flags, not state
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentView {
    /// Its name.
    pub name: String,
    /// The version shown: the packaged file's, or the operator copy's.
    pub version: i64,
    /// `packaged` (read-only) or `operator` (an editable copy).
    pub source: Source,
    /// The agent set it belongs to (`task-swarm`, `code-review`, `subagents`). The field keeps the
    /// name `workflow` so the wire does not break between app and daemon.
    pub workflow: String,
    /// The D52 role its calls act as.
    pub role: String,
    /// The jkb op classes that role may run (`jkb role matrix`): the half of its permissions jkb
    /// enforces.
    pub role_ops: Vec<String>,
    /// A piece other templates include, not an agent the graph draws.
    pub fragment: bool,
    /// One line on what it does.
    pub describe: String,
    /// The prompt, with `{{placeholders}}`.
    pub template: String,
    /// The placeholders the prompt names.
    pub placeholders: Vec<String>,
    /// Where it runs, on which model, and the most it may change: the half the coordinator
    /// enforces.
    pub permissions: AgentPermissions,
    /// The agents it hands its result to.
    pub hands_off_to: Vec<String>,
    /// What a copy was made from (`packaged:<name>@<v>` or `<name>@<v>`).
    pub based_on: Option<String>,
    /// When this copy's version was written.
    pub defined_at: Option<String>,
    /// The packaged template's version, when there is one of this name.
    pub packaged_version: Option<i64>,
    /// An operator copy is overriding the packaged template of its name.
    pub overrides_packaged: bool,
    /// The copy was taken from an older packaged version than the one in this jkb.
    pub behind_packaged: bool,
    /// The packaged version of this name the template in effect is built on, following a copy's
    /// chain of copies back to it (`agents::packaged_base`); `None` when it is built on none.
    /// What `jkb workflow agent export` checks the target file against.
    #[serde(default)]
    pub packaged_base: Option<i64>,
    /// The copy in effect says exactly what the packaged template says: nothing to contribute.
    #[serde(default)]
    pub matches_packaged: bool,
}

impl AgentView {
    /// The template this view shows, as [`jkb_core::workflow::agents`] takes it — what `jkb workflow
    /// agent export` writes into the packaged-templates file.
    ///
    /// # Errors
    /// [`ErrorCode::Invalid`] for a role this jkb does not know.
    pub fn to_agent(&self) -> Result<Agent, ApiError> {
        Ok(Agent {
            name: self.name.clone(),
            version: self.version,
            source: self.source,
            def: agents::AgentDef {
                workflow: self.workflow.clone(),
                role: Role::parse(&self.role)?,
                fragment: self.fragment,
                describe: self.describe.clone(),
                template: self.template.clone(),
                permissions: self.permissions.clone(),
                hands_off_to: self.hands_off_to.clone(),
            },
            based_on: self.based_on.clone(),
            defined_at: self.defined_at.clone(),
        })
    }
}

fn role_ops(role: Role) -> Vec<String> {
    OP_GRANTS
        .grants
        .iter()
        .find(|g| g.role == role)
        .map(|g| g.permits.iter().map(|p| p.name().to_owned()).collect())
        .unwrap_or_default()
}

/// `agent` as the ops answer it; `standing` is how its name stands against the packaged template of
/// that name (`Listed`'s flags), whichever version `agent` is.
fn view(agent: Agent, standing: &Listed) -> Result<AgentView, ApiError> {
    let placeholders = agents::placeholders(&agent.def.template)?;
    let (packaged_version, overrides_packaged, behind_packaged) = (
        standing.packaged_version,
        standing.overrides_packaged,
        standing.behind_packaged,
    );
    let (packaged_base, matches_packaged) = (standing.packaged_base, standing.matches_packaged);
    Ok(AgentView {
        role_ops: role_ops(agent.def.role),
        role: agent.def.role.as_str().to_owned(),
        name: agent.name,
        version: agent.version,
        source: agent.source,
        workflow: agent.def.workflow,
        fragment: agent.def.fragment,
        describe: agent.def.describe,
        template: agent.def.template,
        placeholders,
        permissions: agent.def.permissions,
        hands_off_to: agent.def.hands_off_to,
        based_on: agent.based_on,
        defined_at: agent.defined_at,
        packaged_version,
        overrides_packaged,
        behind_packaged,
        packaged_base,
        matches_packaged,
    })
}

fn listed_view(l: &Listed) -> Result<AgentView, ApiError> {
    view(l.agent.clone(), l)
}

/// `workflow.agents`: every template, each as the one in effect.
///
/// # Errors
/// A database error, or a stored row this jkb cannot read.
pub fn list(conn: &Connection) -> Result<Vec<AgentView>, ApiError> {
    agents::list(conn)?.iter().map(listed_view).collect()
}

/// An agent set as `workflow.agents` answers it beside the templates: its name (what templates'
/// `workflow` field names) and one sentence on what it is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSetView {
    /// Its name.
    pub name: String,
    /// One sentence on what it is for.
    pub describe: String,
}

/// Every agent set, in the packaged file's order ([`agents::agent_sets`]).
///
/// # Errors
/// [`ErrorCode::Invalid`] if the compiled-in templates file is malformed, which a test refuses
/// before it can ship.
pub fn agent_sets() -> Result<Vec<AgentSetView>, ApiError> {
    Ok(agents::agent_sets()?
        .iter()
        .map(|s| AgentSetView {
            name: s.name.clone(),
            describe: s.describe.clone(),
        })
        .collect())
}

/// Every role a template may act as, as stored: what `workflow.agents` answers beside the
/// templates, so a client offers the roles this jkb knows rather than a copy of the list.
#[must_use]
pub fn role_names() -> Vec<String> {
    <Role as jkb_rbac::Role>::ALL
        .iter()
        .map(|r| r.as_str().to_owned())
        .collect()
}

/// `workflow.agent`: one template — the one in effect, the packaged one, or a version of the copy —
/// and, given `vars`, its prompt filled in.
///
/// # Errors
/// [`ErrorCode::Invalid`] for an unknown name or version, both `packaged` and `version`, or `vars`
/// that do not fill the template exactly.
pub fn show(
    conn: &Connection,
    name: &str,
    packaged: bool,
    version: Option<i64>,
    vars: Option<&BTreeMap<String, String>>,
) -> Result<(AgentView, Option<String>), ApiError> {
    let pick = match (packaged, version) {
        (true, Some(_)) => {
            return Err(invalid(
                "name either the packaged template or a version of the copy, not both",
            ))
        }
        (true, None) => Pick::Packaged,
        (false, Some(v)) => Pick::Version(v),
        (false, None) => Pick::Effective,
    };
    let agent = agents::resolve(conn, name, pick)?;
    let rendered = vars
        .map(|v| agents::render(&agent.def.template, v))
        .transpose()?;
    // The flags describe the name, whichever version is shown: read for this name alone, so another
    // template's unreadable row cannot refuse this one.
    Ok((view(agent, &agents::standing(conn, name)?)?, rendered))
}

/// `workflow.agent_copy` (operator), with `edit` applied to the copied text in the same write — how
/// a first save of an edited packaged template is one validated op.
///
/// # Errors
/// As [`agents::copy`]; [`ErrorCode::Invalid`] for an unknown role.
pub fn copy(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &str,
    from: &str,
    packaged: bool,
    as_name: Option<&str>,
    edit: Option<AgentEdit>,
) -> Result<AgentView, ApiError> {
    let edit = edit.map(AgentEdit::into_core).transpose()?;
    let old_version = newest_version(conn, as_name.unwrap_or(from))?;
    let agent = agents::copy(conn, meta, from, packaged, as_name, edit)?;
    told(
        conn,
        meta,
        principal,
        &agent.name,
        old_version,
        agent.version,
    )?;
    let name = agent.name.clone();
    Ok(show(conn, &name, false, Some(agent.version), None)?.0)
}

/// The newest operator copy of `name`'s version, or `None` when the packaged template (or nothing)
/// is in effect.
fn newest_version(conn: &Connection, name: &str) -> Result<Option<i64>, ApiError> {
    Ok(agents::versions(conn, name)?.last().map(|a| a.version))
}

/// Every live session hears that the operator changed template `name`, `old_version` ->
/// `new_version`, in the write's own transaction: which of them use it cannot be told.
fn told(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &str,
    name: &str,
    old_version: Option<i64>,
    new_version: i64,
) -> Result<(), ApiError> {
    jkb_core::workflow::notice::post(
        conn,
        meta,
        jkb_core::mq::now_ms(),
        principal,
        &jkb_core::workflow::notice::Change::AgentTemplate {
            name: name.to_owned(),
            old_version,
            new_version,
        },
    )?;
    Ok(())
}

/// What `workflow.agent_set` changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentEdit {
    /// The prompt.
    #[serde(default)]
    pub template: Option<String>,
    /// The role.
    #[serde(default)]
    pub role: Option<String>,
    /// The description.
    #[serde(default)]
    pub describe: Option<String>,
    /// The permissions, whole.
    #[serde(default)]
    pub permissions: Option<AgentPermissions>,
    /// The hand-offs, whole.
    #[serde(default)]
    pub hands_off_to: Option<Vec<String>>,
}

impl AgentEdit {
    fn into_core(self) -> Result<Edit, ApiError> {
        Ok(Edit {
            template: self.template,
            role: self.role.as_deref().map(Role::parse).transpose()?,
            describe: self.describe,
            permissions: self.permissions,
            hands_off_to: self.hands_off_to,
        })
    }
}

/// `workflow.agent_set` (operator): edit an operator copy, appending a version when anything
/// changed. Answers the copy as it stands, and whether it wrote.
///
/// # Errors
/// As [`agents::set`]; [`ErrorCode::Invalid`] for an unknown role.
pub fn set(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &str,
    name: &str,
    edit: AgentEdit,
) -> Result<(AgentView, bool), ApiError> {
    let old_version = newest_version(conn, name)?;
    let (agent, wrote) = agents::set(conn, meta, name, edit.into_core()?)?;
    if wrote {
        told(conn, meta, principal, name, old_version, agent.version)?;
    }
    Ok((show(conn, name, false, Some(agent.version), None)?.0, wrote))
}

// -------------------------------------------------------------------------------------------
// The machines, as data
// -------------------------------------------------------------------------------------------

/// A state of a drawn machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphState {
    /// Its name.
    pub name: String,
    /// Objects start here.
    pub initial: bool,
    /// At rest: nothing is owed.
    pub settled: bool,
    /// Waiting on a person.
    pub awaits_input: bool,
    /// Who acts next here, under the strategy (the workflow machine only).
    pub next_role: Option<String>,
    /// What they do (`<uid>` stands for the task).
    pub next_step: Option<String>,
    /// The roles that may make this state's main-path move under the strategy: the roles of the
    /// [`MachineView::spine`] edge leaving it, or [`Self::next_role`] where that edge is jkb's own
    /// observation. Empty off the spine, at its end, and on the lifecycle machine.
    #[serde(default)]
    pub actors: Vec<String>,
    /// The same under the default strategy ([`GraphView::default`]), so a client marks a step this
    /// strategy changes without mapping toggles to phases itself. Empty where the default's graph
    /// has no main-path move from this state, or the default is unreadable.
    #[serde(default)]
    pub default_actors: Vec<String>,
}

/// A transition of a drawn machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    /// From.
    pub from: String,
    /// The event.
    pub event: String,
    /// To; `None` where the caller names the destination (an operator override).
    pub to: Option<String>,
    /// An observation the facts decide, rather than an act.
    pub reconciled: bool,
    /// It has a guard.
    pub guarded: bool,
    /// It plans effects.
    pub planned: bool,
    /// The roles the strategy lets fire it (the workflow machine's acts only; an observation is
    /// anyone's, and its guard decides).
    pub roles: Vec<String>,
    /// Who fires it, in one word or list, for every surface to print the same: `observed` (the
    /// facts decide), `applied` (jkb applies it as part of the op that moves it, whose own grant
    /// decides), the roles (a workflow act, the lifecycle's `land` per the strategy's `lands`
    /// toggle, its `override` per who holds `task.set --status`), or `no one`.
    pub fired_by: String,
    /// What its guard checks, in plain words; `None` for an unguarded row. The workflow machine's
    /// review guards read the strategy's `repeated_area`.
    #[serde(default)]
    pub guard: Option<String>,
    /// The command that fires it, `<uid>` standing for the task (`jkb workflow fire <uid> <event>`,
    /// or `jkb workflow observe <uid>` for an observation); the workflow machine only.
    #[serde(default)]
    pub command: Option<String>,
}

/// One machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineView {
    /// Its states, in declaration order.
    pub states: Vec<GraphState>,
    /// Its transitions, in declaration order.
    pub transitions: Vec<GraphEdge>,
    /// The states an object passes when nothing goes back, in order: the workflow machine's
    /// [`jkb_core::workflow::GraphId::phases`], the lifecycle's [`jkb_core::lifecycle::SPINE`]. Its
    /// last state is the success ending; every other settled state is a side ending. Empty from a
    /// daemon that predates it.
    #[serde(default)]
    pub spine: Vec<String>,
}

/// `workflow.graph`'s answer: a strategy's workflow machine and the task lifecycle machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphView {
    /// The strategy drawn: a preset, `name@version`, or a task's own source.
    pub strategy: String,
    /// Its execution graph.
    pub graph: String,
    /// One sentence on the graph: why a strategy would run it ([`jkb_core::workflow::GraphId::describe`]).
    pub describe: String,
    /// The phases it passes through, as one arrow line ([`jkb_core::workflow::GraphId::path`]);
    /// empty from a daemon that predates the field.
    #[serde(default)]
    pub path: String,
    /// The strategy's spec.
    pub spec: serde_json::Value,
    /// The task named, when one was.
    pub task: Option<String>,
    /// That task's workflow phase.
    pub phase: Option<String>,
    /// That task's lifecycle status.
    pub status: Option<String>,
    /// The workflow machine (phases), with who may act where.
    pub workflow: MachineView,
    /// The task lifecycle machine (statuses).
    pub lifecycle: MachineView,
    /// Every role, with the jkb op classes it may run under this strategy (`rbac::role_decision`:
    /// `jkb role matrix`, plus `land` for the roles the strategy's `lands` toggle names): the
    /// permissions a phase's actor holds, whether or not an agent template acts as it.
    #[serde(default)]
    pub role_ops: BTreeMap<String, Vec<String>>,
    /// The strategy an unpinned task runs ([`wf::default_strategy`]): [`DEFAULT_PRESET`] or the
    /// operator's `default` definition, as `name@version`. Empty from a daemon that predates it.
    ///
    /// [`DEFAULT_PRESET`]: jkb_core::workflow::strategy::DEFAULT_PRESET
    #[serde(default)]
    pub default: String,
    /// What this strategy changes from [`Self::default`], one line each
    /// ([`StrategySpec::changes_from`]); empty when it is the default's spec. A client meeting an
    /// answer without the field (an older daemon) treats the changes as unknown.
    #[serde(default)]
    pub changes_from_default: Vec<String>,
}

/// What a machine's rows say beyond the table: per event, who may fire it (`None` for an event no
/// role fires, which jkb applies), what its guard checks, and the command that fires it.
struct Rows<R, G, C> {
    roles: R,
    guard: G,
    command: C,
}

/// `next` answers who acts in a state and what they do. A row's guard is described only where the
/// row has one, here rather than in each machine's closure.
fn machine_view<R, G, C>(
    table: &Table,
    spine: Vec<String>,
    next: impl Fn(&str) -> Option<(String, String)>,
    rows: &Rows<R, G, C>,
) -> MachineView
where
    R: Fn(&str) -> Option<Vec<String>>,
    G: Fn(&str) -> Option<String>,
    C: Fn(&str) -> Option<String>,
{
    MachineView {
        states: table
            .states
            .iter()
            .map(|s| {
                let (next_role, next_step) = next(s.name).unzip();
                GraphState {
                    name: s.name.to_owned(),
                    initial: s.initial,
                    settled: s.settled,
                    awaits_input: s.awaits_input,
                    next_role,
                    next_step,
                    actors: Vec::new(),
                    default_actors: Vec::new(),
                }
            })
            .collect(),
        transitions: table
            .transitions
            .iter()
            .map(|t| {
                let fired = if t.reconciled {
                    None
                } else {
                    (rows.roles)(t.event)
                };
                let fired_by = match &fired {
                    _ if t.reconciled => "observed".to_owned(),
                    None => "applied".to_owned(),
                    Some(r) if r.is_empty() => "no one".to_owned(),
                    Some(r) => r.join(", "),
                };
                GraphEdge {
                    from: t.from.to_owned(),
                    event: t.event.to_owned(),
                    to: t.to.map(str::to_owned),
                    reconciled: t.reconciled,
                    guarded: t.guarded,
                    planned: t.planned,
                    roles: fired.unwrap_or_default(),
                    fired_by,
                    guard: if t.guarded {
                        (rows.guard)(t.event)
                    } else {
                        None
                    },
                    command: (rows.command)(t.event),
                }
            })
            .collect(),
        spine,
    }
}

/// Who makes each main-path move of `view`, by the state it leaves: the roles of the acts from it to
/// the next spine state, or its `next_role` where only jkb's own observation makes that move.
fn spine_actors(view: &MachineView) -> BTreeMap<String, Vec<String>> {
    view.spine
        .windows(2)
        .map(|pair| {
            let (from, to) = (&pair[0], &pair[1]);
            let mut roles: Vec<String> = Vec::new();
            for t in &view.transitions {
                if t.from == *from && t.to.as_deref() == Some(to.as_str()) && !t.reconciled {
                    for r in &t.roles {
                        if !roles.contains(r) {
                            roles.push(r.clone());
                        }
                    }
                }
            }
            if roles.is_empty() {
                roles.extend(
                    view.states
                        .iter()
                        .find(|s| s.name == *from)
                        .and_then(|s| s.next_role.clone()),
                );
            }
            (from.clone(), roles)
        })
        .collect()
}

/// Fill each state's [`GraphState::actors`] from `view`'s own spine, and its
/// [`GraphState::default_actors`] from `default`'s (the default strategy's workflow machine).
fn with_actors(mut view: MachineView, default: Option<&MachineView>) -> MachineView {
    let own = spine_actors(&view);
    let theirs = default.map(spine_actors).unwrap_or_default();
    for s in &mut view.states {
        s.actors = own.get(&s.name).cloned().unwrap_or_default();
        s.default_actors = theirs.get(&s.name).cloned().unwrap_or_default();
    }
    view
}

/// The strategy's workflow machine: who acts in each phase, who may fire each act, what each guard
/// checks under the strategy's attributes, and the command that fires each event.
fn workflow_view(spec: &StrategySpec) -> MachineView {
    machine_view(
        &spec.graph.machine().table(),
        spec.graph
            .phases()
            .iter()
            .map(|p| p.as_str().to_owned())
            .collect(),
        |state| {
            Phase::parse(state).map(|p| {
                let (role, step) = spec.next_actor(p);
                (role.as_str().to_owned(), step.to_owned())
            })
        },
        &Rows {
            roles: |event: &str| {
                WorkflowEvent::parse(event).map(|e| {
                    <Role as jkb_rbac::Role>::ALL
                        .iter()
                        .filter(|r| spec.authorize(&[**r], e).is_allowed())
                        .map(|r| r.as_str().to_owned())
                        .collect()
                })
            },
            guard: |event: &str| {
                WorkflowEvent::parse(event)
                    .and_then(|e| e.describe_guard(&spec.attributes.repeated_area))
            },
            command: |event: &str| WorkflowEvent::parse(event).map(WorkflowEvent::command),
        },
    )
}

/// The task lifecycle machine, under the strategy. Two lifecycle acts have a role that fires them:
/// landing, which the strategy's `lands` toggle decides (what `rbac` checks `task.land` against),
/// and the operator's override, which is `task.set --status` and so whoever holds that op class.
/// Every other row jkb applies as part of the op that moves it.
fn lifecycle_view(spec: &StrategySpec) -> MachineView {
    machine_view(
        &jkb_core::lifecycle::machine().table(),
        jkb_core::lifecycle::SPINE
            .iter()
            .map(|s| s.as_str().to_owned())
            .collect(),
        |_| None,
        &Rows {
            roles: |event: &str| match event {
                "land" => Some(
                    <Role as jkb_rbac::Role>::ALL
                        .iter()
                        .filter(|r| {
                            crate::rbac::role_decision(spec, &[**r], OpPermission::Land)
                                .is_allowed()
                        })
                        .map(|r| r.as_str().to_owned())
                        .collect(),
                ),
                "override" => Some(
                    OP_GRANTS
                        .roles_for(OpPermission::TaskStatus)
                        .into_iter()
                        .map(|r| r.as_str().to_owned())
                        .collect(),
                ),
                _ => None,
            },
            guard: |event: &str| {
                jkb_core::lifecycle::TaskEvent::parse(event)
                    .and_then(jkb_core::lifecycle::TaskEvent::describe_guard)
                    .map(str::to_owned)
            },
            command: |_: &str| None,
        },
    )
}

/// The op classes `role` may run under `spec`, in [`OpPermission`]'s order, as the one dispatch
/// decides them by role alone ([`crate::rbac::role_decision`]): `land` by the strategy's `lands`
/// toggle, every other class by [`OP_GRANTS`]. What both `workflow.graph`'s `role_ops` and
/// `workflow.roles` answer, so the two views cannot disagree.
fn ops_under(spec: &StrategySpec, role: Role) -> Vec<OpPermission> {
    <OpPermission as jkb_rbac::Permission>::ALL
        .iter()
        .copied()
        .filter(|p| crate::rbac::role_decision(spec, &[role], *p).is_allowed())
        .collect()
}

/// `workflow.graph`: the machines of a task's strategy (`uid`), a named one (`strategy`), or the
/// default.
///
/// # Errors
/// [`ErrorCode::Invalid`] for both a task and a strategy, or an unknown strategy;
/// [`ErrorCode::NotFound`] for an unknown task; a database error.
pub fn graph(
    conn: &Connection,
    uid: Option<&str>,
    strategy: Option<&str>,
) -> Result<GraphView, ApiError> {
    let (source, spec, task, phase, status): (String, StrategySpec, _, _, _) = match (uid, strategy)
    {
        (Some(_), Some(_)) => {
            return Err(invalid(
                "name a task (its own strategy) or a strategy, not both",
            ))
        }
        (Some(uid), None) => {
            let id = task::resolve_ref(conn, uid)?.ok_or_else(|| {
                ApiError::with_code(ErrorCode::NotFound, format!("no task {uid}"))
            })?;
            let cur = wf::current(conn, id)?;
            let meta = jkb_core::item::get(conn, id)?.ok_or_else(|| {
                ApiError::with_code(ErrorCode::NotFound, format!("no task {uid}"))
            })?;
            (
                cur.source.clone(),
                cur.spec.clone(),
                Some(meta.uid),
                Some(cur.phase.as_str().to_owned()),
                meta.status,
            )
        }
        (None, strategy) => {
            let (source, spec) = named_or_default(conn, strategy)?;
            (source, spec, None, None, None)
        }
    };
    // The diff against the default is a gloss on the graph, not something it needs: a stored
    // `default` this jkb cannot read (a newer jkb's) leaves it unknown — what an older daemon
    // answers — rather than refusing a named or pinned strategy's machines. Where the graph itself
    // is the default's, its resolution above has already refused. Any other error is still one.
    let (default, changes_from_default, default_workflow) = match wf::default_strategy(conn) {
        Ok((default, default_spec)) => (
            default,
            spec.changes_from(&default_spec),
            Some(workflow_view(&default_spec)),
        ),
        Err(jkb_core::Error::Types(_)) => (String::new(), Vec::new(), None),
        Err(e) => return Err(e.into()),
    };
    let workflow = with_actors(workflow_view(&spec), default_workflow.as_ref());
    let lifecycle = lifecycle_view(&spec);
    Ok(GraphView {
        strategy: source,
        graph: spec.graph.as_str().to_owned(),
        describe: spec.graph.describe().to_owned(),
        path: spec.graph.path().to_owned(),
        spec: serde_json::to_value(&spec)
            .map_err(|e| ApiError::with_code(ErrorCode::Internal, e.to_string()))?,
        task,
        phase,
        status,
        workflow,
        lifecycle,
        role_ops: <Role as jkb_rbac::Role>::ALL
            .iter()
            .map(|r| {
                let ops = ops_under(&spec, *r)
                    .into_iter()
                    .map(|p| p.name().to_owned())
                    .collect();
                (r.as_str().to_owned(), ops)
            })
            .collect(),
        default,
        changes_from_default,
    })
}

// -------------------------------------------------------------------------------------------
// The roles, as data
// -------------------------------------------------------------------------------------------

/// An op class and what holding it lets a role do ([`OpPermission::describe`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpClassView {
    /// Its name, as `jkb role matrix` prints it.
    pub name: String,
    /// One plain sentence on what it lets a role do.
    pub describe: String,
}

/// A strategy toggle ([`TOGGLES`]) and what this strategy sets it to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToggleView {
    /// The spec field and CLI flag (`approves_design`).
    pub name: String,
    /// What it grants, in a few plain words ([`ToggleDef::label`]).
    pub label: String,
    /// The workflow events it grants, or `["land"]` for landing, an op rather than an event.
    pub controls: Vec<String>,
    /// The roles it may ever name.
    pub domain: Vec<String>,
    /// The phase it acts in, if it acts in only one.
    pub acts_in: Option<String>,
    /// The roles this strategy names, as its spec stores them (the operator always holds it). For
    /// a phase-valued toggle, its holder when it names any phase.
    pub value: Vec<String>,
    /// For a phase-valued toggle (`edits_design`): the phases it may ever name. Empty for a
    /// role-valued one; absent from an older daemon.
    #[serde(default)]
    pub phase_domain: Vec<String>,
    /// For a phase-valued toggle: the phases this strategy names, where its holder holds it.
    #[serde(default)]
    pub phases: Vec<String>,
}

/// A toggle that can change what a role may do, and whether this strategy turns it on for the role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToggledBy {
    /// The toggle's name.
    pub toggle: String,
    /// The role holds what the toggle grants under this strategy.
    pub on: bool,
}

/// One role, under a strategy: what it may do in jkb, who grants it, and where it acts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleView {
    /// Its name.
    pub name: String,
    /// One sentence on what it is for ([`Role::describe`]).
    pub describe: String,
    /// The op classes it may run under this strategy (`ops_under`, the same answer as
    /// `workflow.graph`'s `role_ops`), each with its sentence.
    pub ops: Vec<OpClassView>,
    /// The roles it may grant ([`roles::GRANTABLE`]).
    pub may_grant: Vec<String>,
    /// The roles that may grant it.
    pub granted_by: Vec<String>,
    /// The workflow acts it may fire under this strategy ([`StrategySpec::authorize`]); an
    /// observation is anyone's, so none is listed.
    pub events: Vec<String>,
    /// It may land a task under this strategy ([`StrategySpec::may_land`]).
    pub lands: bool,
    /// The phases of the strategy's graph where it acts next ([`StrategySpec::next_actor`]).
    pub acts_next_in: Vec<String>,
    /// The phases of the strategy's graph with a row it may fire.
    pub fires_in: Vec<String>,
    /// The toggles that can name it, and whether this strategy does.
    pub toggled_by: Vec<ToggledBy>,
    /// The attested agent types the operator maps to it ([`roles::agent_type_map`]).
    pub agent_types: Vec<String>,
}

/// `workflow.roles`' answer: every role, in [`jkb_rbac::Role::ALL`]'s order, under one strategy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolesView {
    /// The strategy read: a preset or `name@version`.
    pub strategy: String,
    /// Every toggle, and what this strategy sets it to.
    pub toggles: Vec<ToggleView>,
    /// Every role, including those no agent template acts as.
    pub roles: Vec<RoleView>,
}

/// A named strategy (its newest version, or `name@version` for that exact one), or the default.
fn named_or_default(
    conn: &Connection,
    strategy: Option<&str>,
) -> Result<(String, StrategySpec), ApiError> {
    Ok(match strategy {
        Some(name) => wf::resolve_version(conn, name)?,
        None => wf::default_strategy(conn)?,
    })
}

/// Whether `role` holds what toggle `t` grants under `spec`, decided by the deciders the dispatch and
/// the workflow use rather than by reading the list: the operator holds every toggle whatever it lists.
fn toggle_on(spec: &StrategySpec, t: &ToggleDef, role: Role) -> bool {
    match t.controls {
        Controls::Land => {
            crate::rbac::role_decision(spec, &[role], OpPermission::Land).is_allowed()
        }
        Controls::Events(events) => events
            .iter()
            .all(|e| spec.authorize(&[role], *e).is_allowed()),
        // On when the role may write design text in some phase the toggle can name.
        Controls::DesignText => t
            .phase_domain()
            .iter()
            .any(|p| spec.may_edit_design(&[role], *p).is_allowed()),
    }
}

fn phase_names(phases: &[Phase]) -> Vec<String> {
    phases.iter().map(|p| p.as_str().to_owned()).collect()
}

fn names(roles: &[Role]) -> Vec<String> {
    roles.iter().map(|r| r.as_str().to_owned()).collect()
}

/// `workflow.roles`: every role under a named strategy or the default — its op classes, who grants
/// it, the acts it may fire, whether it lands, the phases where it acts, the toggles that change it
/// and the agent types mapped to it. Agent templates are not joined here: each already names its role
/// in `workflow.agents`.
///
/// # Errors
/// [`ErrorCode::Invalid`] for an unknown strategy; a database error.
pub fn roles(conn: &Connection, strategy: Option<&str>) -> Result<RolesView, ApiError> {
    let (source, spec) = named_or_default(conn, strategy)?;
    let table = spec.graph.machine().table();
    let phases: Vec<Phase> = table
        .states
        .iter()
        .filter_map(|s| Phase::parse(s.name))
        .collect();
    let mapped = jkb_core::roles::agent_type_map(conn)?;
    let all = <Role as jkb_rbac::Role>::ALL;
    let view = |r: Role| {
        let may_fire = |event: &str| {
            WorkflowEvent::parse(event).is_some_and(|e| spec.authorize(&[r], e).is_allowed())
        };
        RoleView {
            name: r.as_str().to_owned(),
            describe: r.describe().to_owned(),
            ops: ops_under(&spec, r)
                .into_iter()
                .map(|p| OpClassView {
                    name: p.name().to_owned(),
                    describe: p.describe().to_owned(),
                })
                .collect(),
            may_grant: names(&jkb_core::roles::GRANTABLE.permissions_of(r)),
            granted_by: names(
                &all.iter()
                    .copied()
                    .filter(|g| jkb_core::roles::GRANTABLE.permits(*g, r))
                    .collect::<Vec<_>>(),
            ),
            events: <WorkflowEvent as jkb_fsm::Event>::ALL
                .iter()
                .filter(|e| {
                    jkb_fsm::Event::kind(**e) == jkb_fsm::EventKind::Applied
                        && spec.authorize(&[r], **e).is_allowed()
                })
                .map(|e| e.as_str().to_owned())
                .collect(),
            lands: spec.may_land(&[r]).is_allowed(),
            acts_next_in: phases
                .iter()
                .filter(|p| spec.next_actor(**p).0 == r)
                .map(|p| p.as_str().to_owned())
                .collect(),
            fires_in: phases
                .iter()
                .filter(|p| {
                    table
                        .transitions
                        .iter()
                        .any(|t| !t.reconciled && t.from == p.as_str() && may_fire(t.event))
                })
                .map(|p| p.as_str().to_owned())
                .collect(),
            toggled_by: TOGGLES
                .iter()
                .filter(|t| t.role_domain().contains(&r))
                .map(|t| ToggledBy {
                    toggle: t.name.to_owned(),
                    on: toggle_on(&spec, t, r),
                })
                .collect(),
            agent_types: mapped
                .iter()
                .filter(|(_, role)| *role == r)
                .map(|(t, _)| t.clone())
                .collect(),
        }
    };
    Ok(RolesView {
        strategy: source,
        toggles: TOGGLES
            .iter()
            .map(|t| ToggleView {
                name: t.name.to_owned(),
                label: t.label.to_owned(),
                controls: match t.controls {
                    Controls::Events(events) => {
                        events.iter().map(|e| e.as_str().to_owned()).collect()
                    }
                    Controls::Land => vec![OpPermission::Land.name().to_owned()],
                    Controls::DesignText => vec!["design_text".to_owned()],
                },
                domain: names(&t.role_domain()),
                acts_in: t.acts_in.map(|p| p.as_str().to_owned()),
                value: names(spec.toggles.get(t.name)),
                phase_domain: phase_names(t.phase_domain()),
                phases: phase_names(spec.toggles.phases(t.name)),
            })
            .collect(),
        roles: all.iter().map(|r| view(*r)).collect(),
    })
}

#[cfg(test)]
mod tests;
