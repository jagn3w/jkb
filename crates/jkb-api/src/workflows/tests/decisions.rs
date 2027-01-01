//! Operator-only design kinds and Approved without you, through the backend under `coordinated`:
//! `workflow.fire --decisions`, `workflow.declare`, `workflow.show`'s `operator_only`,
//! `workflow.approvals` and `workflow.revisit`.

use jkb_core::workflow::approvals::{Approval, Outcome};
use jkb_types::EdgeType;

use super::*;

/// The lead under `coordinated`, its design submitted by a designer declaring `decisions`.
fn submitted(decisions: Option<&[&str]>) -> Swarm {
    let s = Swarm::at_design();
    ok(
        &s.kb.op,
        json!({ "op": "workflow.set", "uid": s.lead, "strategy": "coordinated" }),
    );
    let des = || s.as_agent(Some(("d1", "jkb-designer")));
    ok(&des(), json!({ "op": "role.bind", "uid": s.lead }));
    // A design that declares an operator decision opens with the decision brief.
    ok(
        &s.kb.op,
        json!({ "op": "task.edit", "uid": s.lead, "text": briefed(), "append": true }),
    );
    let mut fire = json!({ "op": "workflow.fire", "uid": s.lead, "event": "submit_design" });
    if let Some(d) = decisions {
        fire["decisions"] = json!(d);
    }
    let m = Swarm::moved(ok(&des(), fire));
    assert!(m.moved && m.phase == "design_review", "{m:?}");
    s
}

/// A Design section carrying the decision brief: each of jkb's brief labels in order, then the build
/// detail.
fn briefed() -> String {
    use jkb_core::workflow::approvals::{BRIEF, BUILD};
    let mut text = String::from("Design: Approve: read it once.\n");
    for label in BRIEF {
        text.push_str(label);
        text.push_str("\nWhat the part says.\n");
    }
    text.push_str(BUILD);
    text.push_str("\nThe files.\n");
    text
}

fn show(b: &LocalBackend, uid: &str) -> crate::rbac::WorkflowView {
    match ok(b, json!({ "op": "workflow.show", "uid": uid })) {
        Response::Workflow { workflow } => *workflow,
        other => panic!("{other:?}"),
    }
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its ask inline
fn approvals(b: &LocalBackend, ask: Value) -> Vec<Approval> {
    let mut r = json!({ "op": "workflow.approvals" });
    for (k, v) in ask.as_object().unwrap() {
        r[k] = v.clone();
    }
    match ok(b, r) {
        Response::Approvals { approvals } => approvals,
        other => panic!("{other:?}"),
    }
}

fn revisit(s: &Swarm, b: &LocalBackend, row: i64) -> Result<Response, ApiError> {
    call(
        b,
        json!({ "op": "workflow.revisit", "uid": s.lead, "approval": row, "note": "look again" }),
    )
}

#[test]
fn a_declared_kind_waits_for_the_operator_whatever_the_strategy_lets_the_coordinator_do() {
    let s = submitted(Some(&["security", "flagged"]));
    let coord = s.as_agent(None);
    let v = show(&coord, &s.lead);
    let kinds: Vec<_> = v.operator_only.iter().map(|k| k.kind.as_str()).collect();
    assert_eq!(kinds, ["security", "flagged"]);
    assert_eq!(v.next_role, "operator");
    assert!(
        !v.may_fire.contains(&"approve_design".to_owned()),
        "{:?}",
        v.may_fire
    );
    assert!(v
        .history
        .last()
        .unwrap()
        .ends_with("[operator decisions: security, flagged]"));
    let m = Swarm::moved(
        s.coordinator(json!({ "op": "workflow.fire", "uid": s.lead, "event": "approve_design" })),
    );
    assert!(!m.moved);
    let why = m.refusal.unwrap();
    assert!(
        why.contains("security boundaries") && why.contains("flagged"),
        "{why}"
    );
    // Neither the body's text nor a tag is the record.
    ok(
        &s.as_agent(None),
        json!({ "op": "task.tag", "uid": s.lead, "facet_value": "operator-decision=none", "mode": "set" }),
    );
    let m = Swarm::moved(
        s.coordinator(json!({ "op": "workflow.fire", "uid": s.lead, "event": "approve_design" })),
    );
    assert!(!m.moved, "{m:?}");
    s.operator_fires("approve_design", None);
}

#[test]
fn a_coordinator_sends_back_a_declared_design_and_the_operator_still_approves() {
    let s = submitted(Some(&["security", "flagged"]));
    let v = show(&s.as_agent(None), &s.lead);
    assert!(
        v.may_fire.contains(&"reject_design".to_owned()),
        "{:?}",
        v.may_fire
    );
    assert!(
        !v.may_fire.contains(&"approve_design".to_owned()),
        "{:?}",
        v.may_fire
    );
    // A send-back without a reason is refused before anything moves: the operator reads it.
    let e = call(
        &s.as_agent(None),
        json!({ "op": "workflow.fire", "uid": s.lead, "event": "reject_design" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("--reason"), "{e:?}");
    assert_eq!(s.phase(), "design_review");
    let m = Swarm::moved(s.coordinator(json!({ "op": "workflow.fire", "uid": s.lead,
        "event": "reject_design", "reason": "split the firewall change out" })));
    assert!(m.moved && m.phase == "design", "{m:?}");
    // The operator sees the send-back, its reason and the kinds it carries.
    let last = show(&s.kb.op, &s.lead).history.pop().unwrap();
    assert!(last.contains("reject_design"), "{last}");
    assert!(last.contains("split the firewall change out"), "{last}");
    assert!(
        last.contains("[operator decisions: security, flagged]"),
        "{last}"
    );
    // The revised design declares none, and still waits for the operator.
    let m = Swarm::moved(ok(
        &s.as_agent(Some(("d1", "jkb-designer"))),
        json!({ "op": "workflow.fire", "uid": s.lead, "event": "submit_design",
                "decisions": ["none"] }),
    ));
    assert!(m.moved && m.phase == "design_review", "{m:?}");
    let v = show(&s.as_agent(None), &s.lead);
    assert_eq!(v.next_role, "operator");
    let kinds: Vec<_> = v.operator_only.iter().map(|k| k.kind.as_str()).collect();
    assert_eq!(kinds, ["security", "flagged"]);
    let m = Swarm::moved(
        s.coordinator(json!({ "op": "workflow.fire", "uid": s.lead, "event": "approve_design" })),
    );
    assert!(!m.moved, "{m:?}");
    s.operator_fires("approve_design", None);
}

#[test]
fn a_design_declaring_none_is_the_coordinators_to_approve() {
    let s = submitted(Some(&["none"]));
    let v = show(&s.as_agent(None), &s.lead);
    assert!(v.operator_only.is_empty());
    assert_eq!(v.next_role, "coordinator");
    assert!(v.may_fire.contains(&"approve_design".to_owned()));
    assert!(v
        .history
        .last()
        .unwrap()
        .ends_with("[operator decisions: none]"));
    s.fire("approve_design");
}

#[test]
fn an_undeclared_submission_counts_as_touching_them() {
    let s = submitted(None);
    let v = show(&s.as_agent(None), &s.lead);
    let kinds: Vec<_> = v.operator_only.iter().map(|k| k.kind.as_str()).collect();
    assert_eq!(kinds, ["undeclared"]);
}

#[test]
fn a_bad_declaration_is_invalid() {
    let s = Swarm::at_design();
    for (event, decisions, says) in [
        (
            "submit_design",
            json!(["budget"]),
            "no operator decision `budget`",
        ),
        ("submit_design", json!(["none", "security"]), "stands alone"),
        ("cancel", json!(["none"]), "only submit_design declares"),
    ] {
        let e = call(
            &s.kb.op,
            json!({ "op": "workflow.fire", "uid": s.lead, "event": event, "decisions": decisions }),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
        assert!(e.message.contains(says), "{e:?}");
    }
    assert_eq!(s.phase(), "design", "nothing moved");
}

#[test]
fn a_coordinator_declares_to_escalate_and_cannot_declare_none() {
    let s = submitted(Some(&["none"]));
    ok(
        &s.as_agent(None),
        json!({ "op": "workflow.declare", "uid": s.lead, "decisions": ["cost"] }),
    );
    let v = show(&s.kb.op, &s.lead);
    assert_eq!(v.operator_only[0].kind, "cost");
    assert_eq!(v.phase, "design_review");
    let e = call(
        &s.as_agent(None),
        json!({ "op": "workflow.declare", "uid": s.lead, "decisions": ["none"] }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
}

/// The feed lists the coordinator's approval with what Revisit would do, and the operator's Revisit
/// sends it back before anything is built.
#[test]
fn revisit_before_building_returns_the_design_to_the_operator() {
    let s = submitted(Some(&["none"]));
    s.fire("approve_design");
    let feed = approvals(&s.kb.op, json!({ "session": "swarm" }));
    assert_eq!(feed.len(), 1, "{feed:?}");
    let a = &feed[0];
    assert_eq!(a.task.uid, s.lead);
    assert_eq!(a.session.as_deref(), Some("swarm"));
    assert_eq!(a.strategy.name, "coordinated");
    assert_eq!(a.phase.as_str(), "implement");
    assert_eq!(a.revisit.outcome, Some(Outcome::Returned));
    assert!(a.revisit.allowed);
    // The coordinator reads the same feed, and may not revisit.
    let theirs = approvals(&s.as_agent(None), json!({ "task": s.lead }));
    assert!(!theirs[0].revisit.allowed && theirs[0].revisit.refusal.is_some());
    let e = revisit(&s, &s.as_agent(None), a.row).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");

    match revisit(&s, &s.kb.op, a.row).unwrap() {
        Response::Revisited { revisited } => {
            assert_eq!(revisited.outcome, Outcome::Returned);
            assert_eq!(revisited.uid, s.lead);
            assert_eq!(revisited.phase.as_str(), "design_review");
        }
        other => panic!("{other:?}"),
    }
    let m = Swarm::moved(
        s.coordinator(json!({ "op": "workflow.fire", "uid": s.lead, "event": "approve_design" })),
    );
    assert!(m
        .refusal
        .unwrap()
        .contains("asked to see this design again"));
    assert_eq!(show(&s.kb.op, &s.lead).operator_only[0].kind, "revisit");
    // The approval it read is no longer the newest once the operator approves: stale.
    s.operator_fires("approve_design", None);
    let e = revisit(&s, &s.kb.op, a.row).unwrap_err();
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
}

/// Once an implementer is bound, Revisit files a change task and leaves the original — its phase,
/// its binding — alone.
#[test]
fn revisit_after_building_files_a_change_task() {
    let s = submitted(Some(&["none"]));
    ok(
        &s.kb.op,
        json!({ "op": "task.tag", "uid": s.lead, "facet_value": format!("repo={REPO}"), "mode": "set" }),
    );
    s.fire("approve_design");
    let imp = s.as_agent(Some(("i1", "jkb-implementer")));
    ok(&imp, json!({ "op": "role.bind", "uid": s.lead }));
    let a = approvals(&s.kb.op, json!({ "session": "swarm" })).remove(0);
    assert!(a.building, "{a:?}");
    assert_eq!(a.revisit.outcome, Some(Outcome::ChangeTask));
    let revisited = match revisit(&s, &s.kb.op, a.row).unwrap() {
        Response::Revisited { revisited } => revisited,
        other => panic!("{other:?}"),
    };
    assert_eq!(revisited.outcome, Outcome::ChangeTask);
    assert_ne!(revisited.uid, s.lead);
    let (original, change) = match (
        ok(&s.kb.op, json!({ "op": "task.show", "uid": s.lead })),
        ok(&s.kb.op, json!({ "op": "task.show", "uid": revisited.uid })),
    ) {
        (Response::Task { task: o, .. }, Response::Task { task: c, .. }) => (o, c),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        serde_json::to_value(&change.place).unwrap()["step"],
        serde_json::to_value(&original.place).unwrap()["step"]
    );
    assert!(change
        .item
        .tags
        .iter()
        .any(|t| t.facet == "repo" && t.value == REPO));
    let (lead, uid) = (s.lead.clone(), revisited.uid.clone());
    let derived =
        s.kb.db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &uid)?.unwrap();
                let lead = jkb_core::item::id_for_uid(c, &lead)?.unwrap();
                Ok(jkb_core::edge::edges_from(c, id, EdgeType::DerivedFrom)? == vec![lead])
            })
            .unwrap();
    assert!(derived);
    assert_eq!(show(&s.kb.op, &revisited.uid).phase, "design");
    assert_eq!(s.phase(), "implement", "the original carries on");
    // The implementer is still bound to it, and still works on it.
    s.implementer_works();
    // The change task's design comes to the operator, whatever it declares.
    let kinds = show(&s.kb.op, &revisited.uid).operator_only;
    assert_eq!(kinds[0].kind, "revisit");
}

#[test]
fn revisit_refuses_a_cancelled_task() {
    let s = submitted(Some(&["none"]));
    s.fire("approve_design");
    let a = approvals(&s.kb.op, json!({})).remove(0);
    ok(
        &s.kb.op,
        json!({ "op": "task.set", "uid": s.lead, "status": "cancelled" }),
    );
    let feed = approvals(&s.kb.op, json!({ "task": s.lead }));
    assert!(!feed[0].revisit.allowed && feed[0].revisit.outcome.is_none());
    let e = revisit(&s, &s.kb.op, a.row).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("cancelled"), "{e:?}");
    let e = call(
        &s.kb.op,
        json!({ "op": "workflow.approvals", "limit": 501 }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
}

fn waiting(b: &LocalBackend) -> Vec<jkb_core::workflow::approvals::WaitingDesign> {
    match ok(b, json!({ "op": "workflow.waiting" })) {
        Response::Waiting { designs } => designs,
        other => panic!("{other:?}"),
    }
}

/// `workflow.waiting` answers the operator with every design whose next actor is the operator: one
/// declaring a kind under `coordinated` is listed with its kinds, one declaring none is not.
#[test]
fn workflow_waiting_lists_the_designs_only_the_operator_may_decide() {
    let s = submitted(Some(&["security", "flagged"]));
    let found = waiting(&s.kb.op);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].task.uid, s.lead);
    assert_eq!(found[0].operator_only, ["security", "flagged"]);
    assert_eq!(found[0].submitted_by.split('@').nth(1), Some("d1"));

    let s = submitted(Some(&["none"]));
    assert!(
        waiting(&s.kb.op).is_empty(),
        "the coordinator may approve it"
    );
}
