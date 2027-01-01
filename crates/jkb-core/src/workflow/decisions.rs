//! Operator-only design kinds: the decisions a design may touch that only the operator approves,
//! whatever the task's strategy lets the coordinator do. The coordinator may still send such a
//! design back for revision, with a written reason; its send-back carries the kinds forward, so
//! the revised design waits for the operator again.
//!
//! A designer declares the kinds its design touches when it submits (`submit_design --decisions`),
//! and anyone acting on the workflow may add one later ([`super::store::declare`]). Both are rows of
//! the workflow log, which is append-only and never changelogged, so no `task_write` holder can strip
//! a kind and `jkb undo` cannot take one back. A tag or the design's own "Operator decisions:" text
//! is never read: either is a rule the coordinator would merely agree to keep.
//!
//! **One pure function decides** ([`operator_only`]), over a task's history. The gate
//! ([`super::store::Current::authorize`]), the move preview ([`super::moves`]) and "who acts next"
//! ([`super::store::Current::next_actor`]) all read it, so none can disagree.

use jkb_types::Error as TypeError;

use super::store::WorkflowRow;
use super::{Phase, WorkflowEvent};
use crate::{Error, Result};

/// Why a design is the operator's to approve. Sorted in declaration order, which is the order a
/// refusal names them in.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reason {
    /// It touches a security boundary: credentials, the sandbox or jail, the firewall, or who may land
    /// or publish a branch.
    Security,
    /// It adds cost or infrastructure: a container image, a new user or service, a real increase in
    /// disk or gate time.
    Cost,
    /// It reverses an operator decision: declared by the designer for one recorded outside this
    /// task's log, or derived from the log ([`operator_only`]).
    Reversal,
    /// It changes a surface the operator has flagged: today the Work tab, Workflows and Agents &
    /// rules.
    Flagged,
    /// The operator asked to see this design again (`workflow.revisit`): recorded by jkb itself,
    /// never declared by a designer.
    Revisit,
    /// Its submission declared nothing, so it counts as touching every kind: a forgotten flag fails
    /// toward the operator.
    Undeclared,
    /// A kind this binary does not know, written by a newer one. Unknown means stricter.
    Other(String),
}

/// The kinds a designer may declare, in the order a listing names them.
pub const DECLARABLE: &[Reason] = &[
    Reason::Security,
    Reason::Cost,
    Reason::Reversal,
    Reason::Flagged,
];

/// The word that declares no kind at all (`--decisions none`), which stands alone.
pub const NONE: &str = "none";

impl Reason {
    /// The stored name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Security => "security",
            Self::Cost => "cost",
            Self::Reversal => "reversal",
            Self::Flagged => "flagged",
            Self::Revisit => "revisit",
            Self::Undeclared => "undeclared",
            Self::Other(name) => name,
        }
    }

    /// Read a stored name: a name this binary does not know is [`Reason::Other`], never dropped.
    #[must_use]
    pub fn from_stored(name: &str) -> Self {
        match name {
            "security" => Self::Security,
            "cost" => Self::Cost,
            "reversal" => Self::Reversal,
            "flagged" => Self::Flagged,
            "revisit" => Self::Revisit,
            "undeclared" => Self::Undeclared,
            other => Self::Other(other.to_owned()),
        }
    }

    /// One sentence on what it means, as the clause of a refusal ("it touches …").
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Security => "it touches security boundaries (credentials, the sandbox, the \
                               firewall, or who may land or publish branches)"
                .to_owned(),
            Self::Cost => "it adds cost or infrastructure (a container image, a new user or \
                           service, or a real increase in disk or gate time)"
                .to_owned(),
            Self::Reversal => "it reverses an operator decision".to_owned(),
            Self::Flagged => "it changes a surface the operator has flagged (the Work tab, \
                              Workflows, or Agents & rules)"
                .to_owned(),
            Self::Revisit => "the operator asked to see this design again".to_owned(),
            Self::Undeclared => "its submission declared no operator decisions (`--decisions`), \
                                 so it counts as touching them"
                .to_owned(),
            Self::Other(name) => {
                format!("it touches `{name}`, an operator decision this jkb does not know")
            }
        }
    }
}

/// Parse a declaration as a caller sends it: one or more of [`DECLARABLE`]'s names, or [`NONE`]
/// alone, which declares no kind (`Ok(vec![])`).
///
/// # Errors
/// [`Error::Types`] for an empty list, an unknown kind (the error lists the kinds), or `none`
/// beside another kind.
pub fn parse_declared(names: &[String]) -> Result<Vec<Reason>> {
    let kinds = || {
        DECLARABLE
            .iter()
            .map(Reason::as_str)
            .chain([NONE])
            .collect::<Vec<_>>()
            .join(", ")
    };
    let names: Vec<&str> = names
        .iter()
        .flat_map(|n| n.split(','))
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .collect();
    if names.is_empty() {
        return Err(invalid(format!(
            "name the operator decisions the design touches, or `{NONE}` (kinds: {})",
            kinds()
        )));
    }
    if names.contains(&NONE) {
        if names.len() > 1 {
            return Err(invalid(format!(
                "`{NONE}` stands alone: a design that touches no operator decision names no kind \
                 beside it (got `{}`)",
                names.join(",")
            )));
        }
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for name in names {
        let Some(kind) = DECLARABLE.iter().find(|k| k.as_str() == name) else {
            return Err(invalid(format!(
                "no operator decision `{name}` (kinds: {})",
                kinds()
            )));
        };
        if !out.contains(kind) {
            out.push(kind.clone());
        }
    }
    out.sort();
    Ok(out)
}

/// Refuse a declaration on any event but `submit_design`, the only one that declares.
///
/// # Errors
/// [`Error::Types`] when `event` is not `submit_design`.
pub fn check_declaring_event(event: WorkflowEvent) -> Result<()> {
    if event == WorkflowEvent::SubmitDesign {
        Ok(())
    } else {
        Err(invalid(format!(
            "only submit_design declares operator decisions (not `{}`); `jkb workflow declare` \
             adds one later",
            event.as_str()
        )))
    }
}

/// The stored form of a declaration: a JSON array of kind names.
#[must_use]
pub fn to_stored(kinds: &[Reason]) -> String {
    serde_json::Value::Array(
        kinds
            .iter()
            .map(|k| serde_json::Value::String(k.as_str().to_owned()))
            .collect(),
    )
    .to_string()
}

/// Read a stored declaration. Anything but an array of strings is kept as one unknown kind: a value
/// this binary cannot read means stricter, never nothing.
#[must_use]
pub fn from_stored(json: &str) -> Vec<String> {
    match serde_json::from_str::<Vec<String>>(json) {
        Ok(names) => names,
        Err(_) => vec![json.to_owned()],
    }
}

/// Whether a stored role label (`operator`, or comma-joined roles) holds the operator role. A
/// session acting with the operator role counts as the operator.
#[must_use]
pub fn is_operator_role(role: &str) -> bool {
    role.split(',').any(|r| r.trim() == "operator")
}

/// Whether `row` is a design decision: an `approve_design` or a `reject_design`.
#[must_use]
pub fn is_design_decision(row: &WorkflowRow) -> bool {
    row.event == WorkflowEvent::ApproveDesign.as_str()
        || row.event == WorkflowEvent::RejectDesign.as_str()
}

/// Whether `row` is the operator's design decision.
#[must_use]
pub fn is_operator_decision(row: &WorkflowRow) -> bool {
    is_design_decision(row) && is_operator_role(&row.role)
}

/// **The one rule**: why only the operator may approve the design `history` belongs to, sorted and
/// each once. Empty when the strategy decides alone.
///
/// * The **window** is the rows after the newest operator decision (all rows when there is none).
/// * **Declared** kinds are the union of the `decisions` of every row in the window, so a kind
///   sticks until the operator decides, and a resubmission declaring `none` cannot launder it. A
///   coordinator's send-back records the kinds this returned as its own `decisions`
///   ([`super::store::fire`]), so an `undeclared` or derived `reversal` kind sticks the same way.
/// * **Undeclared**: the row in the window that last *entered* `design_review` declared nothing (a
///   submission without `--decisions`, an override, a row written before declarations existed).
/// * **Reversal** is also derived: the newest design decision in the whole history, whoever made it,
///   is the operator's, and the design was opened again since (a row after it entered `design` or
///   `design_review`). An answer to the operator's notes, or a redesign of what the operator
///   approved, goes back to the operator. A coordinator's approval later redesigned is not one.
#[must_use]
pub fn operator_only(history: &[WorkflowRow]) -> Vec<Reason> {
    let start = history
        .iter()
        .rposition(is_operator_decision)
        .map_or(0, |i| i + 1);
    let window = &history[start..];
    let mut out: Vec<Reason> = window
        .iter()
        .filter_map(|r| r.decisions.as_ref())
        .flatten()
        .map(|n| Reason::from_stored(n))
        .collect();
    let entered = window.iter().rev().find(|r| {
        r.to_phase == Phase::DesignReview.as_str()
            && r.from_phase.as_deref() != Some(Phase::DesignReview.as_str())
    });
    if entered.is_some_and(|r| r.decisions.is_none()) {
        out.push(Reason::Undeclared);
    }
    if derived_reversal(history).is_some() {
        out.push(Reason::Reversal);
    }
    out.sort();
    out.dedup();
    out
}

/// The operator's decision row that makes the design a derived reversal ([`operator_only`]), if
/// there is one.
#[must_use]
pub fn derived_reversal(history: &[WorkflowRow]) -> Option<&WorkflowRow> {
    let i = history.iter().rposition(is_design_decision)?;
    let decision = &history[i];
    if !is_operator_role(&decision.role) {
        return None;
    }
    let reopened = history[i + 1..].iter().any(|r| {
        r.from_phase.as_deref() != Some(r.to_phase.as_str())
            && (r.to_phase == Phase::Design.as_str() || r.to_phase == Phase::DesignReview.as_str())
    });
    // The decision itself may be the one that reopened it: a reject sends the design back.
    let rejected = decision.event == WorkflowEvent::RejectDesign.as_str();
    (reopened || rejected).then_some(decision)
}

/// The refusal a non-operator's `approve_design` meets on a design with `reasons` ([`operator_only`]
/// over `history`), naming every kind and saying the design may still be sent back.
#[must_use]
pub fn refusal(history: &[WorkflowRow], reasons: &[Reason]) -> String {
    let clauses: Vec<String> = reasons
        .iter()
        .map(|r| match (r, derived_reversal(history)) {
            (Reason::Reversal, Some(row)) => format!(
                "{} (the operator's last design decision on this task was {} at {})",
                r.describe(),
                if row.event == WorkflowEvent::ApproveDesign.as_str() {
                    "an approval"
                } else {
                    "a send-back"
                },
                row.at
            ),
            _ => r.describe(),
        })
        .collect();
    format!(
        "only the operator may approve this design, whatever this task's strategy lets the \
         coordinator do: {}; the coordinator may still send it back for revision (`reject_design \
         --reason …`)",
        clauses.join("; ")
    )
}

fn invalid(msg: impl Into<String>) -> Error {
    Error::Types(TypeError::Validation(msg.into()))
}

#[cfg(test)]
mod tests;
