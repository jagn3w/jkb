//! `operator_only` over literal histories: every kind, the window, stickiness, and the derived
//! reversal.

use super::{operator_only, parse_declared, refusal, Reason};
use crate::workflow::store::WorkflowRow;

/// A history built one row at a time, each a move (or a non-moving row) by `role`.
#[derive(Default)]
struct H(Vec<WorkflowRow>);

impl H {
    fn row(mut self, event: &str, from: &str, to: &str, role: &str, d: Option<&[&str]>) -> Self {
        let id = i64::try_from(self.0.len()).unwrap() + 1;
        self.0.push(WorkflowRow {
            id,
            at: format!("2026-12-19T00:00:{id:02}Z"),
            event: event.to_owned(),
            from_phase: Some(from.to_owned()),
            to_phase: to.to_owned(),
            role: role.to_owned(),
            actor: role.to_owned(),
            round_mark: None,
            reason: None,
            spec: None,
            evidence: None,
            decisions: d.map(|d| d.iter().map(|s| (*s).to_owned()).collect()),
            via: None,
        });
        self
    }

    fn submit(self, d: Option<&[&str]>) -> Self {
        self.row("submit_design", "design", "design_review", "designer", d)
    }

    fn approve(self, role: &str) -> Self {
        self.row("approve_design", "design_review", "implement", role, None)
    }

    fn reject(self, role: &str) -> Self {
        self.row("reject_design", "design_review", "design", role, None)
    }

    fn only(&self) -> Vec<Reason> {
        operator_only(&self.0)
    }
}

#[test]
fn each_declared_kind_is_operator_only() {
    for (name, kind) in [
        ("security", Reason::Security),
        ("cost", Reason::Cost),
        ("reversal", Reason::Reversal),
        ("flagged", Reason::Flagged),
        ("revisit", Reason::Revisit),
    ] {
        assert_eq!(H::default().submit(Some(&[name])).only(), vec![kind]);
    }
    assert_eq!(
        H::default().submit(Some(&["flagged", "security"])).only(),
        vec![Reason::Security, Reason::Flagged],
        "sorted"
    );
}

#[test]
fn none_yields_nothing_and_no_declaration_is_undeclared() {
    assert!(H::default().submit(Some(&[])).only().is_empty());
    assert_eq!(H::default().submit(None).only(), vec![Reason::Undeclared]);
    // A task never submitted is nothing to decide.
    assert!(H::default().only().is_empty());
}

#[test]
fn an_override_into_design_review_is_undeclared() {
    let h = H::default().submit(Some(&[])).approve("coordinator").row(
        "override",
        "implement",
        "design_review",
        "operator",
        None,
    );
    assert_eq!(h.only(), vec![Reason::Undeclared]);
}

#[test]
fn a_kind_this_binary_does_not_know_counts() {
    assert_eq!(
        H::default().submit(Some(&["budget"])).only(),
        vec![Reason::Other("budget".to_owned())]
    );
}

#[test]
fn an_operator_approval_redesigned_is_a_derived_reversal() {
    let h = H::default()
        .submit(Some(&[]))
        .approve("operator")
        .row("submit_work", "implement", "review", "implementer", None)
        .row(
            "systemic_redesign",
            "systemic_review",
            "design",
            "systemic_reviewer",
            None,
        )
        .submit(Some(&[]));
    assert_eq!(h.only(), vec![Reason::Reversal]);
    let why = refusal(&h.0, &h.only());
    assert!(why.contains("reverses an operator decision"), "{why}");
    assert!(why.contains("an approval at 2026-12-19T00:00:02Z"), "{why}");
}

#[test]
fn an_operator_send_back_resubmitted_is_a_derived_reversal() {
    let h = H::default()
        .submit(Some(&[]))
        .reject("operator")
        .submit(Some(&[]));
    assert_eq!(h.only(), vec![Reason::Reversal]);
    assert!(refusal(&h.0, &h.only()).contains("a send-back"));
}

#[test]
fn a_coordinator_approval_redesigned_is_no_reversal() {
    let h = H::default()
        .submit(Some(&[]))
        .approve("coordinator")
        .row(
            "systemic_redesign",
            "systemic_review",
            "design",
            "systemic_reviewer",
            None,
        )
        .submit(Some(&[]));
    assert!(h.only().is_empty(), "{:?}", h.only());
    // Nor is an operator approval the task simply went on from.
    let h = H::default().submit(Some(&[])).approve("operator").row(
        "submit_work",
        "implement",
        "review",
        "implementer",
        None,
    );
    assert!(h.only().is_empty(), "{:?}", h.only());
}

#[test]
fn a_kind_sticks_until_the_operator_decides() {
    // Declared, sent back by an override, resubmitted as `none`: still the operator's.
    let h = H::default()
        .submit(Some(&["security"]))
        .row("override", "design_review", "design", "operator", None)
        .submit(Some(&[]));
    assert_eq!(h.only(), vec![Reason::Security]);
    // A later declaration adds to the submission's.
    let h = H::default().submit(Some(&["cost"])).row(
        "declare",
        "design_review",
        "design_review",
        "coordinator",
        Some(&["flagged"]),
    );
    assert_eq!(h.only(), vec![Reason::Cost, Reason::Flagged]);
    // The operator's approval does: the window starts after it.
    let h = H::default().submit(Some(&["security"])).approve("operator");
    assert!(h.only().is_empty(), "{:?}", h.only());
    // A session acting with the operator role is the operator.
    let h = H::default()
        .submit(Some(&["security"]))
        .approve("coordinator,operator");
    assert!(h.only().is_empty(), "{:?}", h.only());
}

#[test]
fn a_declaration_parses_strictly() {
    let p = |s: &[&str]| parse_declared(&s.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    assert_eq!(p(&["none"]).unwrap(), Vec::<Reason>::new());
    assert_eq!(
        p(&["flagged,security", "security"]).unwrap(),
        vec![Reason::Security, Reason::Flagged]
    );
    let e = p(&["none,security"]).unwrap_err().to_string();
    assert!(e.contains("stands alone"), "{e}");
    let e = p(&["budget"]).unwrap_err().to_string();
    assert!(e.contains("no operator decision `budget`"), "{e}");
    assert!(e.contains("security, cost, reversal, flagged, none"), "{e}");
    // jkb records `revisit` itself; no designer declares it.
    assert!(p(&["revisit"]).is_err());
    assert!(p(&[]).is_err());
}

#[test]
fn a_send_back_row_carrying_kinds_keeps_them_until_the_operator_decides() {
    let h = H::default()
        .submit(None)
        .row(
            "reject_design",
            "design_review",
            "design",
            "coordinator",
            Some(&["undeclared"]),
        )
        .submit(Some(&[]));
    assert_eq!(h.only(), vec![Reason::Undeclared]);
    // Without the carried kind the resubmission would launder it.
    assert!(H::default()
        .submit(None)
        .reject("coordinator")
        .submit(Some(&[]))
        .only()
        .is_empty());
    assert!(h.approve("operator").only().is_empty());
}
