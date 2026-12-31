//! The operator's changes, as the sessions they affect are told of them (the "tell the coordinator
//! when the operator approves or rejects a design" design, and its storage amendment).
//!
//! An operator write that alters how a running session works — a workflow fire on a task, a task's
//! or a session's strategy, a session's autonomy or landing gate, the agent-type map, an agent
//! template — calls [`post`] inside its own write, with the before-state it already reads for the
//! changelog. **The callee calls it, never its caller**, and every callee at every level calls this
//! one function, so no caller chooses between a direct call and the slot, and the "nothing changed"
//! check sits in one place.
//!
//! Work declares the [`OPERATOR_CHANGES`] slot and exec fills it ([`crate::operator_notice`]): exec
//! decides whether the caller is the operator, which sessions are told, and how, and writes its
//! `operator_notices` rows, which its delivery machine hands over ([`crate::exec_delivery`]).

use jkb_types::{ItemId, SessionGate};
use rusqlite::Connection;

use super::{Phase, WorkflowEvent};
use crate::roles::Role;
use crate::{Result, WriteMeta};

/// A session's autonomy toggle, as a notice names it: the repo it works in and its idle time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomyFacts {
    /// The repo key the toggle reads the frontier of.
    pub repo: String,
    /// How long the session may sit idle before it is nudged (ms).
    pub idle_after_ms: i64,
}

/// What the operator changed, old and new.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A workflow event moved a task: every operator fire that moved one, `revisit_design` among
    /// them.
    Workflow {
        /// The task.
        task: ItemId,
        /// The event.
        event: WorkflowEvent,
        /// From.
        from: Phase,
        /// To.
        to: Phase,
        /// The operator's reason, when they gave one.
        reason: Option<String>,
    },
    /// A task's own strategy: the source it ran before (`None` when it could not be read), and the
    /// one it runs now.
    TaskStrategy {
        /// The task.
        task: ItemId,
        /// Before.
        old: Option<String>,
        /// After.
        new: String,
    },
    /// A session's autonomy toggle: `None` is off.
    SessionAutonomy {
        /// The session.
        session: String,
        /// Before.
        old: Option<AutonomyFacts>,
        /// After.
        new: Option<AutonomyFacts>,
    },
    /// A session's strategy and its scope of repositories: `None` is the app default.
    SessionStrategy {
        /// The session.
        session: String,
        /// Before.
        old: Option<(String, Vec<String>)>,
        /// After.
        new: Option<(String, Vec<String>)>,
    },
    /// A session's landing gate.
    SessionGate {
        /// The session.
        session: String,
        /// Before.
        old: SessionGate,
        /// After.
        new: SessionGate,
    },
    /// An agent template's operator copy: the version in effect before (`None` for the packaged
    /// template, or none of this name), and the one written.
    AgentTemplate {
        /// The template.
        name: String,
        /// Before.
        old_version: Option<i64>,
        /// After.
        new_version: i64,
    },
    /// The role an attested agent type holds: `None` is unmapped.
    RoleMap {
        /// The agent type.
        agent_type: String,
        /// Before.
        old: Option<Role>,
        /// After.
        new: Option<Role>,
    },
}

impl Change {
    /// The `operator_notices.change` value for this change.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Workflow { .. } => "workflow",
            Self::TaskStrategy { .. } => "task_strategy",
            Self::SessionAutonomy { .. } => "session_autonomy",
            Self::SessionStrategy { .. } => "session_strategy",
            Self::SessionGate { .. } => "session_gate",
            Self::AgentTemplate { .. } => "agent_template",
            Self::RoleMap { .. } => "role_map",
        }
    }

    /// Whether old and new are the same: nothing changed, so nobody is told.
    #[must_use]
    pub fn unchanged(&self) -> bool {
        match self {
            Self::Workflow { from, to, .. } => from == to,
            Self::TaskStrategy { old, new, .. } => old.as_deref() == Some(new.as_str()),
            Self::SessionAutonomy { old, new, .. } => old == new,
            Self::SessionStrategy { old, new, .. } => old == new,
            Self::SessionGate { old, new, .. } => old == new,
            Self::AgentTemplate {
                old_version,
                new_version,
                ..
            } => *old_version == Some(*new_version),
            Self::RoleMap { old, new, .. } => old == new,
        }
    }
}

/// What a higher layer does with an operator's change, in the change's own transaction: exec tells
/// the sessions it affects.
pub trait OperatorChanges: Sync {
    /// `principal` made `change` at `now`, in `meta`'s transaction. Returns how many sessions are
    /// told: none unless `principal` is the operator.
    ///
    /// # Errors
    /// A database error, which fails the change.
    fn changed(
        &self,
        conn: &crate::Conn<'_>,
        meta: &WriteMeta,
        now: i64,
        principal: &str,
        change: &Change,
    ) -> Result<usize>;
}

/// The operator-changes slot, which work declares and exec fills. **Absent:** no session is told,
/// and the change itself is written as before, which is safe: without exec there is no delivery
/// machine to carry a notice, and `jkb workflow show` and the changelog still hold the fact.
pub static OPERATOR_CHANGES: crate::extension::Slot<dyn OperatorChanges> =
    crate::extension::Slot::new("operator_changes");

/// `principal` made `change` at `now`: tell the sessions it affects, through [`OPERATOR_CHANGES`].
/// The one entry point every callee calls, inside its own write. `0` when nothing changed (without
/// asking the slot), when the slot is empty, or when `principal` is not the operator.
///
/// # Errors
/// A database error, which fails the change.
pub fn post(
    conn: &Connection,
    meta: &WriteMeta,
    now: i64,
    principal: &str,
    change: &Change,
) -> Result<usize> {
    if change.unchanged() {
        return Ok(0);
    }
    match meta.registry().get(&OPERATOR_CHANGES) {
        Some(changes) => {
            changes.changed(&crate::Conn::of(conn, meta), meta, now, principal, change)
        }
        None => Ok(0),
    }
}
