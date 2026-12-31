//! A session card's per-hold grant is [`crate::workflow::store::current_for`]'s answer for the
//! session's main agent, though the card answers it from what it already read.

use rusqlite::params;

use super::{bind, claim, hint, one, with, MIN, S1, S2, T0};
use crate::claude_session::strategy as session_strategy;
use crate::roles::Role;
use crate::task::{create, NewTask, Under};
use crate::timeline::summary;
use crate::workflow::store::{self as wf, Actor};
use crate::workflow::WorkflowEvent;
use crate::Db;
use jkb_types::ItemId;

/// A knowledge base that knows the repositories `jkb` and `other`.
fn kb() -> Db {
    let db = Db::open_in_memory().unwrap();
    with(&db, |c, m| {
        crate::ns::ensure(c, m, "repos/jkb").unwrap();
        crate::ns::ensure(c, m, "repos/other").unwrap();
    });
    db
}

/// A task homed in `repo`'s inbox.
fn task(db: &Db, uid: &str, repo: &str) -> ItemId {
    let (uid, repo) = (uid.to_owned(), repo.to_owned());
    db.write_txn("test", move |c, m| {
        create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of(repo)))
    })
    .unwrap()
}

/// The card's grants for S1, each beside the one `current_for` gives, by uid.
fn compared(
    db: &Db,
) -> Vec<(
    String,
    Option<summary::HoldGrant>,
    Option<summary::HoldGrant>,
)> {
    let card = one(db, hint(S1), Vec::new());
    card.holds
        .into_iter()
        .map(|h| {
            let uid = h.uid.clone();
            let want = db
                .read(move |c| {
                    let id = crate::item::id_for_uid(c, &uid)?.unwrap();
                    summary::hold_grant(c, id, S1)
                })
                .unwrap();
            (h.uid, h.grant, want)
        })
        .collect()
}

/// Over a mixed set of holds — in scope (claimed, and only bound), out of the scope's repository,
/// claimed by another session, pinned by hand, and touching an operator decision — each hold's grant
/// on S1's card is `current_for`'s for S1's main agent; and so again once S1's choice grants nothing.
#[test]
fn a_card_s_grants_are_current_for_s_answers() {
    let db = kb();
    let claimed = task(&db, "task:claimed", "jkb");
    let bound_only = task(&db, "task:bound-only", "jkb");
    let elsewhere_repo = task(&db, "task:other-repo", "other");
    let held_by_s2 = task(&db, "task:held-by-s2", "jkb");
    let pinned = task(&db, "task:pinned", "jkb");
    let operator_only = task(&db, "task:operator-only", "jkb");
    with(&db, move |c, m| {
        for (i, id) in [claimed, elsewhere_repo, pinned, operator_only]
            .into_iter()
            .enumerate()
        {
            claim(c, id, S1, T0 + i64::try_from(i).unwrap() * MIN);
        }
        claim(c, held_by_s2, S2, T0);
        bind(c, S1, "s1-implementer", bound_only);
        bind(c, S1, "s1-reviewer", held_by_s2);
        wf::set_strategy(c, m, pinned, "design-reviewed", &Actor::operator()).unwrap();
        // Submitted declaring nothing: undeclared, so the operator decides it.
        let designer = Actor {
            roles: vec![Role::Designer],
            principal: "designer@d1".to_owned(),
            session: None,
        };
        wf::fire(
            c,
            m,
            operator_only,
            WorkflowEvent::SubmitDesign,
            &designer,
            None,
            None,
            None,
        )
        .unwrap();
        session_strategy::set(
            c,
            m,
            S1,
            Some("autonomous"),
            &["jkb".to_owned()],
            &Actor::operator(),
        )
        .unwrap();
    });

    let rows = compared(&db);
    assert_eq!(rows.len(), 6, "every hold is on the card: {rows:#?}");
    for (uid, got, want) in &rows {
        assert_eq!(got, want, "{uid}");
    }
    // The fixture shows each answer, or it proves nothing.
    let why = |uid: &str| {
        let (_, got, _) = rows.iter().find(|(u, _, _)| u == uid).unwrap();
        let g = got.as_ref().unwrap();
        (g.applies, g.why.clone())
    };
    assert_eq!(why("task:claimed"), (true, None));
    assert_eq!(why("task:bound-only"), (true, None));
    assert_eq!(
        why("task:other-repo"),
        (false, Some("out_of_scope".to_owned()))
    );
    assert_eq!(
        why("task:held-by-s2"),
        (false, Some("held_elsewhere".to_owned()))
    );
    assert_eq!(why("task:pinned"), (false, Some("hand_pinned".to_owned())));
    assert_eq!(
        why("task:operator-only"),
        (false, Some("operator_decisions".to_owned()))
    );

    // A choice made before scopes existed grants nothing, on the card as at the act.
    with(&db, |c, _| {
        c.execute(
            "UPDATE claude_session_strategies SET scope = NULL WHERE session = ?1",
            params![S1],
        )
        .unwrap();
    });
    let rows = compared(&db);
    for (uid, got, want) in &rows {
        assert_eq!(got, want, "{uid}");
        assert_eq!(
            got.as_ref().and_then(|g| g.why.as_deref()),
            Some("unusable"),
            "{uid}"
        );
    }
}

/// **A design only the operator may decide says so on its hold** (`Hold::operator_only`, jkb's rule
/// `Current::operator_only`): a coordinator session claims a task, its designer binds and submits
/// declaring `security,cost`, and the coordinator releases. The card still holds it, not earlier, and
/// names the kinds, though the session's grant (which widens `approves_design` to the coordinator)
/// covers its repository: the grant misses with `operator_decisions`. A design declaring none has
/// none, and the grant applies; one declaring nothing is `undeclared`; once approved, none.
#[test]
fn a_hold_carries_why_only_the_operator_may_decide_its_design() {
    let db = kb();
    let touches = task(&db, "task:touches", "jkb");
    let none = task(&db, "task:none", "jkb");
    let undeclared = task(&db, "task:undeclared", "jkb");
    with(&db, move |c, m| {
        // A process started long before the fixture's writes, which the real clock stamps.
        c.execute(
            "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source,
                                          seen_at, process_started_at)
             VALUES (?1, '7', 'h', '/w', 1000000000000, 'startup', 1000000000000, 1000000000000)",
            params![S1],
        )
        .unwrap();
        session_strategy::set(
            c,
            m,
            S1,
            Some("autonomous"),
            &["jkb".to_owned()],
            &Actor::operator(),
        )
        .unwrap();
        for (id, agent, declared) in [
            (
                touches,
                "d1",
                Some(
                    &[
                        crate::workflow::decisions::Reason::Security,
                        crate::workflow::decisions::Reason::Cost,
                    ][..],
                ),
            ),
            (none, "d2", Some(&[][..])),
            (undeclared, "d3", None),
        ] {
            claim(c, id, S1, T0);
            bind(c, S1, agent, id);
            let designer = Actor {
                roles: vec![Role::Designer],
                principal: format!("designer@{agent}"),
                session: None,
            };
            wf::fire(
                c,
                m,
                id,
                WorkflowEvent::SubmitDesign,
                &designer,
                None,
                None,
                declared,
            )
            .unwrap();
            // The coordinator releases its claim on submit: the binding stays.
            c.execute(
                "UPDATE items SET claimant_id = NULL, claimed_at = NULL WHERE id = ?1",
                params![id.get()],
            )
            .unwrap();
        }
    });
    let card = one(&db, hint(S1), Vec::new());
    let hold = |uid: &str| card.holds.iter().find(|h| h.uid == uid).unwrap().clone();
    let t = hold("task:touches");
    assert!(!t.claimed && !t.earlier, "still the session's work: {t:#?}");
    assert_eq!(t.phase.as_deref(), Some("design_review"));
    assert_eq!(t.operator_only, ["security", "cost"]);
    assert_eq!(
        t.grant.as_ref().and_then(|g| g.why.as_deref()),
        Some("operator_decisions"),
        "the session's grant cannot cover it"
    );
    let n = hold("task:none");
    assert!(n.operator_only.is_empty());
    assert!(n.grant.as_ref().is_some_and(|g| g.applies));
    assert!(
        serde_json::to_value(&n)
            .unwrap()
            .get("operator_only")
            .is_none(),
        "absent when empty"
    );
    assert_eq!(hold("task:undeclared").operator_only, ["undeclared"]);

    // Approved: no longer in design review, so none.
    with(&db, move |c, m| {
        wf::fire(
            c,
            m,
            touches,
            WorkflowEvent::ApproveDesign,
            &Actor::operator(),
            None,
            None,
            None,
        )
        .unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    let t = card.holds.iter().find(|h| h.uid == "task:touches").unwrap();
    assert_eq!(t.phase.as_deref(), Some("implement"));
    assert!(t.operator_only.is_empty());
}
