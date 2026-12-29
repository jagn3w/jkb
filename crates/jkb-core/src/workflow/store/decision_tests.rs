//! The operator-only design kinds through the store: the gate in [`super::Current::authorize`], and
//! the three readers that must agree with it (`fire`, `moves`, `next_actor`).

use jkb_types::ItemId;

use super::{current, declare, fire, set_strategy, Actor, Moved};
use crate::roles::Role;
use crate::task::{create, NewTask};
use crate::workflow::decisions::Reason;
use crate::workflow::{moves, Phase, WorkflowEvent};
use crate::Db;

fn as_role(role: Role) -> Actor {
    Actor {
        roles: vec![role],
        principal: format!("test-{}", role.as_str()),
        session: None,
    }
}

/// A task under `strategy`, submitted by its designer with `declared`.
fn submitted(db: &Db, strategy: &'static str, declared: Option<Vec<Reason>>) -> ItemId {
    db.write_txn("test", move |c, m| {
        let id = create(
            c,
            m,
            &NewTask::new("task:k", "K", crate::task::Under::inbox_of("t")),
        )?;
        set_strategy(c, m, id, strategy, &Actor::operator())?;
        let moved = fire(
            c,
            m,
            id,
            WorkflowEvent::SubmitDesign,
            &as_role(Role::Designer),
            None,
            None,
            declared.as_deref(),
        )?;
        assert!(matches!(moved, Moved::To { .. }), "{moved:?}");
        Ok(id)
    })
    .unwrap()
}

fn fire_as(db: &Db, id: ItemId, event: WorkflowEvent, role: Role) -> Moved {
    db.write_txn("test", move |c, m| {
        fire(c, m, id, event, &as_role(role), None, None, None)
    })
    .unwrap()
}

#[test]
fn a_coordinator_approves_a_design_that_touches_none() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "coordinated", Some(Vec::new()));
    let cur = db.read(move |c| current(c, id)).unwrap();
    assert!(cur.operator_only().is_empty());
    assert_eq!(cur.next_actor(None).0, Role::Coordinator);
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Coordinator),
        Moved::To {
            to: Phase::Implement,
            ..
        }
    ));
}

#[test]
fn each_kind_is_the_operators_whatever_the_strategy_lets_the_coordinator_do() {
    for (kind, words) in [
        (Some(vec![Reason::Security]), "security boundaries"),
        (Some(vec![Reason::Cost]), "cost or infrastructure"),
        (
            Some(vec![Reason::Reversal]),
            "reverses an operator decision",
        ),
        (
            Some(vec![Reason::Flagged]),
            "a surface the operator has flagged",
        ),
        (None, "declared no operator decisions"),
    ] {
        let db = Db::open_in_memory().unwrap();
        let id = submitted(&db, "coordinated", kind);
        for event in [WorkflowEvent::ApproveDesign, WorkflowEvent::RejectDesign] {
            let Moved::Refused(why) = fire_as(&db, id, event, Role::Coordinator) else {
                panic!("{event:?} on `{words}` moved");
            };
            assert!(why.contains(words), "{why}");
            assert!(why.contains("only the operator"), "{why}");
        }
        let cur = db.read(move |c| current(c, id)).unwrap();
        assert_eq!(cur.phase, Phase::DesignReview);
        // The preview says the same before the click, and the operator is who acts next.
        for m in moves(&cur, &[Role::Coordinator]) {
            if matches!(
                m.event,
                WorkflowEvent::ApproveDesign | WorkflowEvent::RejectDesign
            ) {
                assert!(!m.allowed);
                assert!(m.refusal.as_deref().unwrap().contains(words));
            }
        }
        assert_eq!(cur.next_actor(None).0, Role::Operator);
        assert!(moves(&cur, &[Role::Operator]).iter().all(|m| m.allowed));
        assert!(matches!(
            fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Operator),
            Moved::To {
                to: Phase::Implement,
                ..
            }
        ));
    }
}

#[test]
fn under_design_reviewed_nothing_changes() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "design-reviewed", Some(vec![Reason::Security]));
    let Moved::Refused(why) = fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Coordinator)
    else {
        panic!()
    };
    // The strategy's own refusal, unchanged: it never let the coordinator approve.
    assert!(!why.contains("whatever this task's strategy"), "{why}");
    assert_eq!(
        db.read(move |c| current(c, id)).unwrap().next_actor(None).0,
        Role::Operator
    );
}

#[test]
fn under_the_direct_graph_the_kinds_are_recorded_and_nothing_waits() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "autonomous", Some(vec![Reason::Cost]));
    let cur = db.read(move |c| current(c, id)).unwrap();
    assert_eq!(cur.phase, Phase::Implement);
    let row = cur.history.last().unwrap();
    assert_eq!(row.event, "submit_design");
    assert_eq!(row.decisions, Some(vec!["cost".to_owned()]));
}

#[test]
fn only_submit_design_declares() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "coordinated", Some(Vec::new()));
    let e = db
        .write_txn("test", move |c, m| {
            fire(
                c,
                m,
                id,
                WorkflowEvent::ApproveDesign,
                &Actor::operator(),
                None,
                None,
                Some(&[]),
            )
        })
        .unwrap_err()
        .to_string();
    assert!(e.contains("only submit_design declares"), "{e}");
}

#[test]
fn a_declaration_only_adds_and_nothing_a_coordinator_holds_strips_one() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "coordinated", Some(Vec::new()));
    // A coordinator escalates a design it thinks the operator should see.
    db.write_txn("test", move |c, m| {
        declare(c, m, id, &[Reason::Flagged], &as_role(Role::Coordinator))
    })
    .unwrap();
    let cur = db.read(move |c| current(c, id)).unwrap();
    assert_eq!(cur.operator_only(), vec![Reason::Flagged]);
    assert_eq!(
        cur.phase,
        Phase::DesignReview,
        "a declaration moves nothing"
    );
    // Nothing to declare is refused rather than recorded.
    assert!(db
        .write_txn("test", move |c, m| declare(
            c,
            m,
            id,
            &[],
            &as_role(Role::Coordinator)
        ))
        .is_err());
    // A tag, and the design text, are not the record.
    db.write_txn("test", move |c, m| {
        crate::tag::apply(c, m, id, "operator-decision", "none")?;
        crate::item::set_content(
            c,
            m,
            id,
            "K\n\nDesign:\n\nOperator decisions:\n- none\n",
            None,
        )
    })
    .unwrap();
    // `jkb undo` of the escalation's transaction cannot take it back: the log is not changelogged.
    let txn = db
        .write_txn("test", move |c, m| {
            declare(c, m, id, &[Reason::Security], &as_role(Role::Coordinator))?;
            Ok(m.txn_id)
        })
        .unwrap();
    let _ = db.write_txn("test", move |c, m| crate::undo::undo(c, m, txn));
    let cur = db.read(move |c| current(c, id)).unwrap();
    assert_eq!(cur.operator_only(), vec![Reason::Security, Reason::Flagged]);
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Coordinator),
        Moved::Refused(_)
    ));
    // Nor can a coordinator override its way out: `override` is the operator's.
    let e = db
        .write_txn("test", move |c, m| {
            fire(
                c,
                m,
                id,
                WorkflowEvent::Override,
                &as_role(Role::Coordinator),
                Some("out of review"),
                Some(Phase::Implement),
                None,
            )
        })
        .unwrap();
    assert!(matches!(e, Moved::Refused(_)), "{e:?}");
}

#[test]
fn a_redesign_of_what_the_operator_approved_goes_back_to_the_operator() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "coordinated", Some(Vec::new()));
    fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Operator);
    db.write_txn("test", move |c, m| {
        fire(
            c,
            m,
            id,
            WorkflowEvent::Override,
            &Actor::operator(),
            Some("redesign"),
            Some(Phase::Design),
            None,
        )?;
        fire(
            c,
            m,
            id,
            WorkflowEvent::SubmitDesign,
            &as_role(Role::Designer),
            None,
            None,
            Some(&[]),
        )
    })
    .unwrap();
    let Moved::Refused(why) = fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Coordinator)
    else {
        panic!()
    };
    assert!(why.contains("reverses an operator decision"), "{why}");
    assert!(why.contains("an approval at"), "{why}");
}

/// A row written before V043 reads no declaration: a design already waiting is undeclared.
#[test]
fn a_row_from_before_the_column_is_undeclared() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "coordinated", Some(Vec::new()));
    db.write_txn("test", move |c, _| {
        c.execute(
            "UPDATE workflow_transitions SET decisions = NULL WHERE item_id = ?1",
            [id.get()],
        )?;
        Ok(())
    })
    .unwrap();
    let cur = db.read(move |c| current(c, id)).unwrap();
    assert_eq!(cur.operator_only(), vec![Reason::Undeclared]);
}
