//! A session's strategy as a live, scoped grant read at the act ([`super::current_for`]): when it
//! applies, what it widens, what it records, and that it never narrows.

use jkb_rbac::Decision;
use jkb_types::ItemId;
use proptest::prelude::*;

use super::{current, current_for, define, fire, set_strategy, Actor, Caller, GrantMiss, Moved};
use crate::claude_session::strategy as session_strategy;
use crate::roles::Role;
use crate::task::{create, NewTask, Under};
use crate::workflow::decisions::Reason;
use crate::workflow::strategy::{
    preset, Attributes, StrategySpec, Toggles, GRANT_KEEPS, GRANT_WIDENS, PRESETS, TOGGLES,
};
use crate::workflow::{GraphId, Phase, WorkflowEvent};
use crate::{claim, Db};

const S: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const T: &str = "22222222-aaaa-4bbb-8ccc-000000000002";
const WIDE: &str = "agent-designs-agent-lands";

/// A knowledge base that knows the repositories `jkb` and `other`, and defines [`WIDE`]: the
/// coordinator approves designs and lands.
fn kb() -> Db {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("operator", |c, m| {
        crate::ns::ensure(c, m, "repos/jkb")?;
        crate::ns::ensure(c, m, "repos/other")?;
        define(c, m, WIDE, "The coordinator designs and lands.", &wide())?;
        Ok(())
    })
    .unwrap();
    db
}

fn wide() -> StrategySpec {
    StrategySpec {
        graph: GraphId::DesignGate,
        toggles: Toggles {
            approves_design: vec![Role::Operator, Role::Coordinator],
            lands: vec![Role::Operator, Role::Coordinator],
            edits_design: vec![Phase::DesignReview],
        },
        attributes: Attributes::default(),
    }
}

fn task(db: &Db, uid: &str, repo: &str) -> ItemId {
    let (uid, repo) = (uid.to_owned(), repo.to_owned());
    db.write_txn("test", move |c, m| {
        create(
            c,
            m,
            &NewTask {
                body: Some(crate::workflow::approvals::briefed(
                    "Design: Approve: read it once.",
                )),
                ..NewTask::new(uid.clone(), uid, Under::inbox_of(repo))
            },
        )
    })
    .unwrap()
}

fn set(db: &Db, session: &str, strategy: Option<&str>, repos: &[&str]) {
    let (session, strategy) = (session.to_owned(), strategy.map(str::to_owned));
    let repos: Vec<String> = repos.iter().map(|r| (*r).to_owned()).collect();
    db.write_txn("operator", move |c, m| {
        session_strategy::set(
            c,
            m,
            &session,
            strategy.as_deref(),
            &repos,
            &Actor::operator(),
        )
    })
    .unwrap();
}

/// `session`'s main agent, a coordinator.
fn main_agent(session: &str) -> Actor {
    Actor {
        roles: vec![Role::Coordinator],
        principal: format!("session:{session}"),
        session: Some(session.to_owned()),
    }
}

fn designer() -> Actor {
    Actor {
        roles: vec![Role::Designer],
        principal: "designer@d1".to_owned(),
        session: None,
    }
}

fn fire_as(db: &Db, id: ItemId, event: WorkflowEvent, actor: &Actor) -> Moved {
    let actor = actor.clone();
    db.write_txn("test", move |c, m| {
        fire(c, m, id, event, &actor, None, None, None)
    })
    .unwrap()
}

/// `id` submitted by its designer, declaring `declared` (`None`: declaring nothing).
fn submit(db: &Db, id: ItemId, declared: Option<Vec<Reason>>) {
    let moved = db
        .write_txn("test", move |c, m| {
            fire(
                c,
                m,
                id,
                WorkflowEvent::SubmitDesign,
                &designer(),
                None,
                None,
                declared.as_deref(),
            )
        })
        .unwrap();
    assert!(matches!(moved, Moved::To { .. }), "{moved:?}");
}

fn for_session(db: &Db, id: ItemId, session: &'static str) -> super::Current {
    db.read(move |c| {
        current_for(
            c,
            id,
            &Caller {
                session: Some(session),
                landing_repo: None,
            },
        )
    })
    .unwrap()
}

fn landing(db: &Db, id: ItemId, session: &'static str, repo: &'static str) -> super::Current {
    db.read(move |c| {
        current_for(
            c,
            id,
            &Caller {
                session: Some(session),
                landing_repo: Some(repo),
            },
        )
    })
    .unwrap()
}

fn claim_for(db: &Db, id: ItemId, session: &str) {
    let owner = format!("claude-session:{session}");
    db.write_txn("test", move |c, m| {
        assert!(claim::claim(c, m, id, &owner)?);
        Ok(())
    })
    .unwrap();
}

fn release_for(db: &Db, id: ItemId, session: &str) {
    let owner = format!("claude-session:{session}");
    db.write_txn("test", move |c, m| claim::release(c, m, id, &owner))
        .unwrap();
}

fn rows(db: &Db, id: ItemId) -> usize {
    db.read(move |c| Ok(super::history(c, id)?.len())).unwrap()
}

/// With the grant, S's main agent approves an unclaimed, unpinned jkb design at `design_review`; the
/// row's `via` names S, the strategy and the scope, and the approvals feed lists it. The task's own
/// strategy stays `design-reviewed`: its first move pinned that, never the grant.
#[test]
fn a_grant_lets_the_sessions_main_agent_approve_and_records_via() {
    let db = kb();
    set(&db, S, Some(WIDE), &["jkb"]);
    let id = task(&db, "task:a", "jkb");
    submit(&db, id, Some(Vec::new()));
    let moved = fire_as(&db, id, WorkflowEvent::ApproveDesign, &main_agent(S));
    assert!(
        matches!(
            moved,
            Moved::To {
                to: Phase::Implement,
                ..
            }
        ),
        "{moved:?}"
    );
    let history = db.read(move |c| super::history(c, id)).unwrap();
    let approve = history
        .iter()
        .find(|r| r.event == "approve_design")
        .unwrap();
    let via = approve.via.as_ref().expect("the grant's use is recorded");
    assert_eq!(
        (
            via.session.as_str(),
            via.source.as_str(),
            via.repos.as_slice()
        ),
        (S, "agent-designs-agent-lands@1", &["jkb".to_owned()][..])
    );
    assert!(
        history
            .iter()
            .filter(|r| r.event != "approve_design")
            .all(|r| r.via.is_none()),
        "only the act the grant admitted carries it"
    );
    let cur = db.read(move |c| current(c, id)).unwrap();
    assert_eq!(cur.source, "default:design-reviewed");
    assert_eq!(cur.own, preset("design-reviewed").unwrap());
    let listed = db
        .read(|c| {
            crate::workflow::approvals::list(
                c,
                &crate::workflow::approvals::Filter::default(),
                &[Role::Operator],
            )
        })
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].via.as_ref(), Some(via));
    assert_eq!(listed[0].strategy.name, "design-reviewed");
    assert!(via.describe().contains("scope: jkb"), "{}", via.describe());
}

/// With no grant, the same approval is refused and nothing is recorded.
#[test]
fn without_a_grant_the_main_agent_is_refused() {
    let db = kb();
    let id = task(&db, "task:a", "jkb");
    submit(&db, id, Some(Vec::new()));
    let before = rows(&db, id);
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, &main_agent(S)),
        Moved::Refused(_)
    ));
    assert_eq!(rows(&db, id), before);
    assert!(!for_session(&db, id, S)
        .may_land(&[Role::Coordinator])
        .is_allowed());
}

/// A task the operator pinned by hand runs its pin: with S's grant, `design-reviewed` by hand is
/// refused both acts, and `coordinated` by hand gets coordinated's own toggles only (approve, but
/// never land).
#[test]
fn a_hand_pin_is_never_widened() {
    let db = kb();
    set(&db, S, Some(WIDE), &["jkb"]);
    let pinned = |strategy: &'static str| {
        let id = task(&db, &format!("task:{strategy}"), "jkb");
        db.write_txn("operator", move |c, m| {
            set_strategy(c, m, id, strategy, &Actor::operator())
        })
        .unwrap();
        submit(&db, id, Some(Vec::new()));
        id
    };
    let reviewed = pinned("design-reviewed");
    let cur = for_session(&db, reviewed, S);
    assert_eq!(cur.skipped.as_ref().unwrap().miss, GrantMiss::HandPinned);
    assert_eq!(cur.spec, cur.own);
    assert!(matches!(
        fire_as(&db, reviewed, WorkflowEvent::ApproveDesign, &main_agent(S)),
        Moved::Refused(_)
    ));
    let coordinated = pinned("coordinated");
    let cur = for_session(&db, coordinated, S);
    assert!(!cur.may_land(&[Role::Coordinator]).is_allowed());
    assert!(matches!(
        fire_as(
            &db,
            coordinated,
            WorkflowEvent::ApproveDesign,
            &main_agent(S)
        ),
        Moved::To { .. }
    ));
    let history = db.read(move |c| super::history(c, coordinated)).unwrap();
    assert!(
        history.iter().all(|r| r.via.is_none()),
        "its own strategy let it"
    );
}

/// A design that touches an operator decision — declared, undeclared, or revisited — is approved by
/// the operator alone under any grant. Once the operator has approved it, the session's grant may
/// land it (the operator's change to the design: only the design approval stays with the operator).
#[test]
fn operator_decisions_keep_the_approval_but_not_the_landing() {
    let db = kb();
    set(&db, S, Some(WIDE), &["jkb"]);
    for (uid, declared) in [
        ("task:security", Some(vec![Reason::Security])),
        ("task:undeclared", None),
    ] {
        let id = task(&db, uid, "jkb");
        submit(&db, id, declared);
        let cur = for_session(&db, id, S);
        assert_eq!(
            cur.skipped.as_ref().unwrap().miss,
            GrantMiss::OperatorDecisions,
            "{uid}"
        );
        match fire_as(&db, id, WorkflowEvent::ApproveDesign, &main_agent(S)) {
            Moved::Refused(why) => {
                assert!(why.contains("allowed: operator"), "{uid}: {why}");
                assert!(why.contains("operator decision"), "{uid}: {why}");
            }
            other => panic!("{uid}: {other:?}"),
        }
        assert!(!cur.may_land(&[Role::Coordinator]).is_allowed());
        // The operator approves it: the grant applies again, and may land it.
        assert!(matches!(
            fire_as(&db, id, WorkflowEvent::ApproveDesign, &Actor::operator()),
            Moved::To { .. }
        ));
        let cur = landing(&db, id, S, "jkb");
        assert!(cur.skipped.is_none(), "{uid}: {:?}", cur.skipped);
        assert!(cur.may_land(&[Role::Coordinator]).is_allowed(), "{uid}");
        assert!(cur.land_via(&[Role::Coordinator]).is_some(), "{uid}");
    }
    // A revisit sends it back to the operator: the grant applies to nothing until the operator
    // decides again.
    let id = task(&db, "task:revisited", "jkb");
    submit(&db, id, Some(Vec::new()));
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, &Actor::operator()),
        Moved::To { .. }
    ));
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::RevisitDesign, &Actor::operator()),
        Moved::To { .. }
    ));
    let cur = for_session(&db, id, S);
    assert_eq!(cur.skipped.unwrap().miss, GrantMiss::OperatorDecisions);
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, &main_agent(S)),
        Moved::Refused(_)
    ));
}

/// A claim carries nothing: S's grant applies while the task is unclaimed or S holds it, never while
/// T does; T (no grant) is refused throughout; and no claim or release writes a workflow row.
#[test]
fn a_released_claim_carries_nothing() {
    let db = kb();
    set(&db, S, Some(WIDE), &["jkb"]);
    let id = task(&db, "task:a", "jkb");
    submit(&db, id, Some(Vec::new()));
    let before = rows(&db, id);
    claim_for(&db, id, S);
    assert!(for_session(&db, id, S).via.is_some(), "S holds it");
    release_for(&db, id, S);
    claim_for(&db, id, T);
    let cur = for_session(&db, id, S);
    assert_eq!(cur.skipped.as_ref().unwrap().miss, GrantMiss::HeldElsewhere);
    assert!(!cur.may_land(&[Role::Coordinator]).is_allowed());
    assert!(!for_session(&db, id, T)
        .may_land(&[Role::Coordinator])
        .is_allowed());
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, &main_agent(T)),
        Moved::Refused(_)
    ));
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, &main_agent(S)),
        Moved::Refused(_)
    ));
    assert_eq!(rows(&db, id), before, "claims and releases append nothing");
    release_for(&db, id, T);
    assert!(
        for_session(&db, id, S).via.is_some(),
        "unclaimed again, in scope"
    );
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, &main_agent(S)),
        Moved::To { .. }
    ));
}

/// The scope: a task of another repository gets no grant, and its refusal names the scope; a jkb
/// task landed into another repository gets none either; a legacy row (no scope) grants nothing.
#[test]
fn the_scope_bounds_the_task_and_the_landing() {
    let db = kb();
    set(&db, S, Some(WIDE), &["jkb"]);
    let theirs = task(&db, "task:theirs", "other");
    submit(&db, theirs, Some(Vec::new()));
    let cur = for_session(&db, theirs, S);
    assert_eq!(
        cur.skipped.as_ref().unwrap().miss,
        GrantMiss::OutOfScope(Some("other".to_owned()))
    );
    match fire_as(&db, theirs, WorkflowEvent::ApproveDesign, &main_agent(S)) {
        Moved::Refused(why) => {
            assert!(why.contains("scope: jkb"), "{why}");
            assert!(why.contains("other"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    let ours = task(&db, "task:ours", "jkb");
    let cur = landing(&db, ours, S, "other");
    assert_eq!(
        cur.skipped.as_ref().unwrap().miss,
        GrantMiss::LandingOutOfScope("other".to_owned())
    );
    assert!(!cur.may_land(&[Role::Coordinator]).is_allowed());
    // Any case of the key is the key.
    assert!(landing(&db, ours, S, "JKB")
        .may_land(&[Role::Coordinator])
        .is_allowed());

    // A row V040 wrote: no scope, no spec.
    db.write_txn("test", |c, _| {
        c.execute(
            "INSERT INTO claude_session_strategies (session, strategy, set_at)
             VALUES (?1, 'agent-designs-agent-lands', 'x')",
            [T],
        )?;
        Ok(())
    })
    .unwrap();
    let cur = for_session(&db, ours, T);
    assert!(matches!(
        cur.skipped.as_ref().unwrap().miss,
        GrantMiss::Unusable(_)
    ));
    assert_eq!(cur.spec, cur.own);
}

/// The repository key a task is scoped by (`plan::repo_of_task`) is the key a landing states
/// (`protected::resolve_repo`), so one scope entry covers both (the design's OQ6).
#[test]
fn the_task_s_repository_and_the_landing_s_are_one_key() {
    let db = kb();
    let id = task(&db, "task:a", "jkb");
    let (of_task, landed) = db
        .read(move |c| {
            Ok((
                crate::plan::repo_of_task(c, id)?,
                crate::protected::resolve_repo(c, "jkb")?
                    .as_str()
                    .to_owned(),
            ))
        })
        .unwrap();
    assert_eq!(of_task.as_deref(), Some(landed.as_str()));
}

/// Live revocation: a grant cleared before the act is a refusal at the act.
#[test]
fn a_cleared_grant_takes_effect_at_the_next_act() {
    let db = kb();
    set(&db, S, Some(WIDE), &["jkb"]);
    let id = task(&db, "task:a", "jkb");
    submit(&db, id, Some(Vec::new()));
    assert!(for_session(&db, id, S).via.is_some());
    set(&db, S, None, &[]);
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, &main_agent(S)),
        Moved::Refused(_)
    ));
}

/// Callers: an actor naming no session (a subagent, a grant token, the container credential) gets
/// no grant, and the operator needs none.
#[test]
fn only_a_session_s_main_agent_gets_the_grant() {
    let db = kb();
    set(&db, S, Some(WIDE), &["jkb"]);
    let id = task(&db, "task:a", "jkb");
    submit(&db, id, Some(Vec::new()));
    let nobody = Actor {
        session: None,
        ..main_agent(S)
    };
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, &nobody),
        Moved::Refused(_)
    ));
    let cur = db.read(move |c| current_for(c, id, &Caller::NONE)).unwrap();
    assert!(cur.via.is_none() && cur.skipped.is_none());
    assert!(matches!(
        fire_as(&db, id, WorkflowEvent::ApproveDesign, &Actor::operator()),
        Moved::To { .. }
    ));
    let history = db.read(move |c| super::history(c, id)).unwrap();
    assert!(
        history.iter().all(|r| r.via.is_none()),
        "the operator needs no grant"
    );
}

/// The grant is a snapshot: redefining its strategy later never widens a running session.
#[test]
fn redefining_the_strategy_does_not_change_a_set_grant() {
    let db = kb();
    db.write_txn("operator", |c, m| {
        let mut narrow = wide();
        narrow.toggles.lands = vec![Role::Operator];
        define(c, m, "mine", "Mine.", &narrow)?;
        Ok(())
    })
    .unwrap();
    set(&db, S, Some("mine"), &["jkb"]);
    db.write_txn("operator", |c, m| {
        define(c, m, "mine", "Mine, wider.", &wide())?;
        Ok(())
    })
    .unwrap();
    let id = task(&db, "task:a", "jkb");
    let cur = landing(&db, id, S, "jkb");
    assert_eq!(cur.via.as_ref().unwrap().source, "mine@1");
    assert!(!cur.may_land(&[Role::Coordinator]).is_allowed());
}

/// Every toggle is handled by `union`: each is either widened or kept, never both, never neither.
#[test]
fn every_toggle_is_placed_by_union() {
    for t in TOGGLES {
        let widened = GRANT_WIDENS.contains(&t.name);
        let kept = GRANT_KEEPS.contains(&t.name);
        assert!(
            widened ^ kept,
            "toggle `{}` is not placed by `union`",
            t.name
        );
    }
    assert_eq!(GRANT_WIDENS.len() + GRANT_KEEPS.len(), TOGGLES.len());
}

fn roles_in(domain: &'static [Role]) -> impl Strategy<Value = Vec<Role>> {
    proptest::sample::subsequence(domain.to_vec(), 0..=domain.len()).prop_shuffle()
}

fn toggles() -> impl Strategy<Value = Toggles> {
    const ROLES: &[Role] = &[Role::Operator, Role::Coordinator];
    const PHASES: &[Phase] = &[
        Phase::DesignReview,
        Phase::Implement,
        Phase::Review,
        Phase::SystemicReview,
        Phase::Landable,
    ];
    (
        roles_in(ROLES),
        roles_in(ROLES),
        proptest::sample::subsequence(PHASES.to_vec(), 0..=PHASES.len()),
    )
        .prop_map(|(approves_design, lands, edits_design)| Toggles {
            approves_design,
            lands,
            edits_design,
        })
}

proptest! {
    /// `union` never narrows: every role a widened toggle names stays named, nothing the grant does
    /// not name is added, and a kept toggle is the task's own exactly.
    #[test]
    fn union_never_narrows(own in toggles(), grant in toggles()) {
        let merged = own.union(&grant);
        for name in GRANT_WIDENS {
            for r in own.get(name) {
                prop_assert!(merged.get(name).contains(r), "{name} dropped {r:?}");
            }
            for r in merged.get(name) {
                prop_assert!(own.get(name).contains(r) || grant.get(name).contains(r));
            }
        }
        prop_assert_eq!(&merged.edits_design, &own.edits_design);
        prop_assert_eq!(merged.union(&grant), merged.clone(), "idempotent");
    }
}

/// Every preset or definition the task runs, under every grant: the effective toggles are a
/// superset of the task's own, and are the task's own exactly when any condition fails — out of
/// scope, hand-pinned, held by another session, or an undecided operator decision — or when the
/// caller names no session.
#[test]
fn the_effective_strategy_is_a_superset_and_equal_when_any_condition_fails() {
    let mut names: Vec<&str> = PRESETS.iter().map(|p| p.name).collect();
    names.push(WIDE);
    for own in &names {
        for granted in &names {
            let db = kb();
            set(&db, S, Some(granted), &["jkb"]);
            let make = |uid: &str, repo: &str| {
                let id = task(&db, uid, repo);
                let own = (*own).to_owned();
                db.write_txn("test", move |c, m| {
                    // A pin like a first move's, of `own`: not by hand.
                    let (source, spec) = super::resolve_strategy(c, &own)?;
                    super::append(
                        c,
                        m,
                        id,
                        "pin_strategy",
                        Some(Phase::Design),
                        Phase::Design,
                        &Actor::operator(),
                        Some(&source),
                        Some(&spec.to_json()?),
                        None,
                        None,
                        None,
                    )
                })
                .unwrap();
                id
            };
            let applies = make("task:applies", "jkb");
            let cur = for_session(&db, applies, S);
            assert!(
                cur.via.is_some(),
                "{own} under {granted}: {:?}",
                cur.skipped
            );
            for name in GRANT_WIDENS {
                for r in cur.own.toggles.get(name) {
                    assert!(cur.spec.toggles.get(name).contains(r), "{own}/{granted}");
                }
            }
            assert_eq!(cur.spec.graph, cur.own.graph);
            assert_eq!(cur.spec.attributes, cur.own.attributes);
            assert_eq!(cur.spec.toggles.edits_design, cur.own.toggles.edits_design);

            let out_of_scope = make("task:out", "other");
            let by_hand = make("task:by-hand", "jkb");
            let own_name = (*own).to_owned();
            db.write_txn("operator", move |c, m| {
                set_strategy(c, m, by_hand, &own_name, &Actor::operator())
            })
            .unwrap();
            let held = make("task:held", "jkb");
            claim_for(&db, held, T);
            let decided = make("task:decisions", "jkb");
            db.write_txn("test", move |c, m| {
                super::declare(c, m, decided, &[Reason::Security], &Actor::operator())
            })
            .unwrap();
            for id in [out_of_scope, by_hand, held, decided] {
                let cur = for_session(&db, id, S);
                assert!(cur.via.is_none(), "{own}/{granted}");
                assert_eq!(cur.spec, cur.own, "{own}/{granted}");
            }
            let none = db
                .read(move |c| current_for(c, applies, &Caller::NONE))
                .unwrap();
            assert_eq!(none.spec, none.own, "{own}/{granted}: no session, no grant");
            // The landing's repository too.
            let elsewhere = landing(&db, applies, S, "other");
            assert_eq!(elsewhere.spec, elsewhere.own, "{own}/{granted}");
        }
    }
}

/// A grant that widens only lands lets the main agent land, and `may_land`'s answer for every other
/// role is unchanged: it widens the coordinator, never another role.
#[test]
fn a_grant_widens_the_coordinator_alone() {
    let db = kb();
    set(&db, S, Some(WIDE), &["jkb"]);
    let id = task(&db, "task:a", "jkb");
    let cur = landing(&db, id, S, "jkb");
    for role in [
        Role::Designer,
        Role::Implementer,
        Role::Reviewer,
        Role::SystemicReviewer,
    ] {
        assert!(
            matches!(cur.may_land(&[role]), Decision::Deny(_)),
            "{role:?}"
        );
    }
    assert!(cur.may_land(&[Role::Coordinator]).is_allowed());
}

/// `SESSION_FACTS` absent, it fails closed: no grant applies, so a session's main agent reads the
/// task's own pin — what sessions widens with the grant.
#[test]
fn without_sessions_no_grant_widens_a_task() {
    let db = kb();
    set(&db, S, Some(WIDE), &["jkb"]);
    let id = task(&db, "task:a", "jkb");
    claim_for(&db, id, S);
    assert!(for_session(&db, id, S).via.is_some(), "sessions widens it");
    let (own, below) = db
        .read(move |c| {
            let registry = crate::Registry::new(&[&crate::task::EXTENSION])?;
            let caller = Caller {
                session: Some(S),
                landing_repo: None,
            };
            Ok((
                current(c, id)?,
                current_for(&crate::Conn::new(c, &registry), id, &caller)?,
            ))
        })
        .unwrap();
    assert!(below.via.is_none() && below.skipped.is_none(), "{below:?}");
    assert_eq!(below.spec, own.spec);
    assert_eq!(below.source, own.source);
}
