//! The operator-only design kinds through the store: the gate in [`super::Current::authorize`], and
//! the three readers that must agree with it (`fire`, `moves`, `next_actor`).

use jkb_types::ItemId;

use super::{current, declare, fire, set_strategy, Actor, Moved};
use crate::roles::Role;
use crate::task::{create, NewTask};
use crate::workflow::approvals::briefed;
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

/// A task under `strategy` whose body is `body`, at `design`.
fn task_with(
    c: &rusqlite::Connection,
    m: &crate::store::WriteMeta,
    strategy: &str,
    body: Option<String>,
) -> crate::Result<ItemId> {
    let mut spec = NewTask::new("task:k", "K", crate::task::Under::inbox_of("t"));
    spec.body = body;
    let id = create(c, m, &spec)?;
    set_strategy(c, m, id, strategy, &Actor::operator())?;
    Ok(id)
}

fn submit(
    c: &rusqlite::Connection,
    m: &crate::store::WriteMeta,
    id: ItemId,
    declared: Option<&[Reason]>,
) -> crate::Result<Moved> {
    fire(
        c,
        m,
        id,
        WorkflowEvent::SubmitDesign,
        &as_role(Role::Designer),
        None,
        None,
        declared,
    )
}

/// A task under `strategy`, its briefed design submitted by its designer with `declared`.
fn submitted(db: &Db, strategy: &'static str, declared: Option<Vec<Reason>>) -> ItemId {
    db.write_txn("test", move |c, m| {
        let id = create(
            c,
            m,
            &NewTask {
                body: Some(briefed("Design: Approve: read it once.")),
                ..NewTask::new("task:k", "K", crate::task::Under::inbox_of("t"))
            },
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

/// `event` fired by `role` with a written reason.
fn fire_with(db: &Db, id: ItemId, event: WorkflowEvent, role: Role, reason: &'static str) -> Moved {
    db.write_txn("test", move |c, m| {
        fire(c, m, id, event, &as_role(role), Some(reason), None, None)
    })
    .unwrap()
}

/// The designer resubmits the design it was sent back, declaring `none`.
fn resubmit_none(db: &Db, id: ItemId) {
    let moved = db
        .write_txn("test", move |c, m| {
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
    assert!(
        matches!(
            moved,
            Moved::To {
                to: Phase::DesignReview,
                ..
            }
        ),
        "{moved:?}"
    );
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
        let Moved::Refused(why) = fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Coordinator)
        else {
            panic!("approve_design on `{words}` moved");
        };
        assert!(why.contains(words), "{why}");
        assert!(why.contains("only the operator"), "{why}");
        assert!(why.contains("may still send it back"), "{why}");
        let cur = db.read(move |c| current(c, id)).unwrap();
        assert_eq!(cur.phase, Phase::DesignReview);
        // The preview says the same before the click: approving is refused, and sending it back is
        // allowed with a reason. The operator is who acts next.
        let preview = moves(&cur, &[Role::Coordinator]);
        let approve = preview
            .iter()
            .find(|m| m.event == WorkflowEvent::ApproveDesign)
            .unwrap();
        assert!(!approve.allowed);
        assert!(approve.refusal.as_deref().unwrap().contains(words));
        let reject = preview
            .iter()
            .find(|m| m.event == WorkflowEvent::RejectDesign)
            .unwrap();
        assert!(reject.allowed, "{reject:?}");
        assert!(reject.needs_reason, "{reject:?}");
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
    // Nor send back: the strategy gives the coordinator no design decisions at all.
    let Moved::Refused(why) = fire_with(
        &db,
        id,
        WorkflowEvent::RejectDesign,
        Role::Coordinator,
        "not yet",
    ) else {
        panic!()
    };
    assert!(!why.contains("whatever this task's strategy"), "{why}");
    // Without a reason it meets the same refusal, never a demand for a reason it could not use;
    // and the preview agrees with what fire does.
    let Moved::Refused(bare) = fire_as(&db, id, WorkflowEvent::RejectDesign, Role::Coordinator)
    else {
        panic!()
    };
    assert_eq!(bare, why);
    let cur = db.read(move |c| current(c, id)).unwrap();
    let reject = moves(&cur, &[Role::Coordinator])
        .into_iter()
        .find(|m| m.event == WorkflowEvent::RejectDesign)
        .unwrap();
    assert!(!reject.allowed && !reject.needs_reason, "{reject:?}");
    assert_eq!(
        db.read(move |c| current(c, id)).unwrap().phase,
        Phase::DesignReview
    );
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

#[test]
fn a_coordinator_sends_back_an_operator_decision_design_and_it_returns_to_the_operator() {
    for kind in [
        Some(vec![Reason::Security]),
        Some(vec![Reason::Cost]),
        Some(vec![Reason::Reversal]),
        Some(vec![Reason::Flagged]),
        None,
    ] {
        let db = Db::open_in_memory().unwrap();
        let id = submitted(&db, "coordinated", kind.clone());
        let before = db.read(move |c| current(c, id)).unwrap().operator_only();
        assert!(!before.is_empty(), "{kind:?}");
        let moved = fire_with(
            &db,
            id,
            WorkflowEvent::RejectDesign,
            Role::Coordinator,
            "split the config read out",
        );
        assert!(
            matches!(
                moved,
                Moved::To {
                    to: Phase::Design,
                    ..
                }
            ),
            "{kind:?}: {moved:?}"
        );
        let cur = db.read(move |c| current(c, id)).unwrap();
        let row = cur.history.last().unwrap();
        assert_eq!(row.event, "reject_design");
        assert_eq!(
            row.decisions,
            Some(before.iter().map(|k| k.as_str().to_owned()).collect()),
            "the send-back carries the kinds forward"
        );

        // The revised design declares none, and still waits for the operator.
        resubmit_none(&db, id);
        let cur = db.read(move |c| current(c, id)).unwrap();
        assert_eq!(cur.phase, Phase::DesignReview);
        for k in &before {
            assert!(cur.operator_only().contains(k), "{kind:?}: {k:?} dropped");
        }
        assert_eq!(cur.next_actor(None).0, Role::Operator, "{kind:?}");
        assert!(
            matches!(
                fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Coordinator),
                Moved::Refused(_)
            ),
            "{kind:?}"
        );
        assert!(matches!(
            fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Operator),
            Moved::To {
                to: Phase::Implement,
                ..
            }
        ));
        // A send-back is not an approval to revisit.
        let listed = db
            .read(move |c| {
                crate::workflow::approvals::list(
                    c,
                    &crate::workflow::approvals::Filter::default(),
                    &[Role::Operator],
                )
            })
            .unwrap();
        // The operator's own approval is not listed either, so the feed is empty.
        assert!(listed.is_empty(), "{listed:?}");
    }
}

#[test]
fn a_coordinator_send_back_after_an_operator_send_back_stays_a_reversal() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "coordinated", Some(Vec::new()));
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::RejectDesign, Role::Operator),
        Moved::To { .. }
    ));
    resubmit_none(&db, id);
    let cur = db.read(move |c| current(c, id)).unwrap();
    assert_eq!(cur.operator_only(), vec![Reason::Reversal]);
    assert!(matches!(
        fire_with(
            &db,
            id,
            WorkflowEvent::RejectDesign,
            Role::Coordinator,
            "answer the operator's note fully",
        ),
        Moved::To { .. }
    ));
    resubmit_none(&db, id);
    let cur = db.read(move |c| current(c, id)).unwrap();
    // The newest design decision is now the coordinator's, so only the carried kind keeps it.
    assert!(crate::workflow::decisions::derived_reversal(&cur.history).is_none());
    assert!(
        cur.operator_only().contains(&Reason::Reversal),
        "{:?}",
        cur.operator_only()
    );
    let Moved::Refused(why) = fire_as(&db, id, WorkflowEvent::ApproveDesign, Role::Coordinator)
    else {
        panic!("the coordinator approved a reversal")
    };
    assert!(why.contains("reverses an operator decision"), "{why}");
}

#[test]
fn a_coordinator_send_back_of_an_operator_decision_design_needs_a_reason() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "coordinated", Some(vec![Reason::Security]));
    for reason in [None, Some("  ")] {
        let e = db
            .write_txn("test", move |c, m| {
                fire(
                    c,
                    m,
                    id,
                    WorkflowEvent::RejectDesign,
                    &as_role(Role::Coordinator),
                    reason,
                    None,
                    None,
                )
            })
            .unwrap_err();
        assert!(matches!(e, crate::Error::Types(_)), "{e:?}");
        assert!(e.to_string().contains("--reason"), "{e}");
        assert!(e.to_string().contains("the operator reads it"), "{e}");
        assert_eq!(
            db.read(move |c| current(c, id)).unwrap().phase,
            Phase::DesignReview
        );
    }
    // A holder the strategy does not let decide designs meets the strategy's refusal, not a demand
    // for a reason.
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::RejectDesign, Role::Designer),
        Moved::Refused(_)
    ));
    // The operator's own send-back needs none.
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::RejectDesign, Role::Operator),
        Moved::To {
            to: Phase::Design,
            ..
        }
    ));
    // Nor does the coordinator's send-back of a design that touches no operator decision.
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "coordinated", Some(Vec::new()));
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::RejectDesign, Role::Coordinator),
        Moved::To {
            to: Phase::Design,
            ..
        }
    ));
}

#[test]
fn needs_reason_is_the_events_rule_plus_a_non_operators_send_back_of_an_operator_design() {
    let db = Db::open_in_memory().unwrap();
    let none = submitted(&db, "coordinated", Some(Vec::new()));
    let none = db.read(move |c| current(c, none)).unwrap();
    let db = Db::open_in_memory().unwrap();
    let decides = submitted(&db, "coordinated", Some(vec![Reason::Security]));
    let decides = db.read(move |c| current(c, decides)).unwrap();
    for roles in [
        vec![Role::Operator],
        vec![Role::Coordinator],
        vec![Role::Designer],
        vec![Role::Coordinator, Role::Operator],
    ] {
        for &event in <WorkflowEvent as jkb_fsm::Event>::ALL {
            let at = format!("{roles:?} {event:?}");
            assert_eq!(
                none.needs_reason(&roles, event),
                event.needs_reason(),
                "{at}"
            );
            // Only a send-back the strategy lets this holder make: the coordinator under
            // `coordinated`, not the designer.
            let extra = event == WorkflowEvent::RejectDesign && roles == [Role::Coordinator];
            assert_eq!(
                decides.needs_reason(&roles, event),
                event.needs_reason() || extra,
                "{at}"
            );
        }
    }
    assert!(!WorkflowEvent::RejectDesign.needs_reason());
    assert!(decides.needs_reason(&[Role::Coordinator], WorkflowEvent::RejectDesign));
    assert!(!decides.needs_reason(&[Role::Designer], WorkflowEvent::RejectDesign));
    assert!(!decides.needs_reason(&[Role::Operator], WorkflowEvent::RejectDesign));
}

#[test]
fn a_reasonless_send_back_the_graph_does_not_take_gets_the_graphs_answer() {
    let db = Db::open_in_memory().unwrap();
    let id = submitted(&db, "coordinated", Some(vec![Reason::Security]));
    assert!(matches!(
        fire_with(
            &db,
            id,
            WorkflowEvent::RejectDesign,
            Role::Coordinator,
            "split it",
        ),
        Moved::To {
            to: Phase::Design,
            ..
        }
    ));
    // At `design` the carried kinds still make it the operator's, but there is nothing to send back.
    let cur = db.read(move |c| current(c, id)).unwrap();
    assert_eq!(cur.phase, Phase::Design);
    assert!(!cur.operator_only().is_empty());
    assert!(!cur.needs_reason(&[Role::Coordinator], WorkflowEvent::RejectDesign));
    // The graph's answer (already sent back), not a demand for a reason.
    assert_eq!(
        fire_as(&db, id, WorkflowEvent::RejectDesign, Role::Coordinator),
        Moved::AlreadyThere(Phase::Design)
    );
}

#[test]
fn submit_design_declaring_a_kind_needs_the_brief() {
    let db = Db::open_in_memory().unwrap();
    let id = db
        .write_txn("test", |c, m| {
            task_with(
                c,
                m,
                "coordinated",
                Some("Design:\nRead it once.\n\nOperator decisions:\n- flagged: x\n".into()),
            )
        })
        .unwrap();
    let e = db
        .write_txn("test", move |c, m| {
            submit(c, m, id, Some(&[Reason::Flagged]))
        })
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("a design the operator decides opens with the decision brief; this one lacks:"),
        "{e}"
    );
    for gap in [
        "the ask on the `Design:` line",
        "`Background:`",
        "`Open questions:`",
    ] {
        assert!(e.contains(gap), "{gap}: {e}");
    }
    let cur = db.read(move |c| current(c, id)).unwrap();
    assert_eq!(cur.phase, Phase::Design, "nothing moved");
    assert!(
        cur.history.iter().all(|r| r.event == "set_strategy"),
        "no workflow row: {:?}",
        cur.history
    );
    // A task with no design at all is refused the same way.
    let bare = db
        .write_txn("test", |c, m| {
            let id = create(
                c,
                m,
                &NewTask::new("task:b", "B", crate::task::Under::inbox_of("t")),
            )?;
            set_strategy(c, m, id, "coordinated", &Actor::operator())?;
            Ok(id)
        })
        .unwrap();
    let e = db
        .write_txn("test", move |c, m| {
            submit(c, m, bare, Some(&[Reason::Security]))
        })
        .unwrap_err()
        .to_string();
    assert!(e.contains("a `Design:` section"), "{e}");
    // The revised design carries the brief, and the same fire moves it.
    db.write_txn("test", move |c, m| {
        let body = crate::item::get_content(c, id)?.unwrap_or_default();
        let revised = briefed(
            "Design (revised; it replaces every earlier Design section above): Approve: read it once.",
        );
        crate::item::set_content(c, m, id, &format!("{body}\n\n{revised}"), None)
    })
    .unwrap();
    let moved = db
        .write_txn("test", move |c, m| {
            submit(c, m, id, Some(&[Reason::Flagged]))
        })
        .unwrap();
    assert!(
        matches!(
            moved,
            Moved::To {
                to: Phase::DesignReview,
                ..
            }
        ),
        "{moved:?}"
    );
}

#[test]
fn submit_design_declaring_none_or_nothing_needs_no_brief() {
    for declared in [Some(Vec::new()), None] {
        let db = Db::open_in_memory().unwrap();
        let given = declared.clone();
        let moved = db
            .write_txn("test", move |c, m| {
                let id = task_with(c, m, "coordinated", Some("Design:\nRead it once.\n".into()))?;
                submit(c, m, id, given.as_deref())
            })
            .unwrap();
        assert!(
            matches!(
                moved,
                Moved::To {
                    to: Phase::DesignReview,
                    ..
                }
            ),
            "{declared:?}: {moved:?}"
        );
    }
}

#[test]
fn only_the_governing_section_is_checked() {
    let db = Db::open_in_memory().unwrap();
    let body = format!(
        "{}\n\nDesign (revised; it replaces every earlier Design section above):\nRead it twice.\n",
        briefed("Design: Approve: read it once.")
    );
    let e = db
        .write_txn("test", move |c, m| {
            let id = task_with(c, m, "coordinated", Some(body))?;
            submit(c, m, id, Some(&[Reason::Cost]))
        })
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("`Background:`"),
        "the revision is what is read: {e}"
    );
}
