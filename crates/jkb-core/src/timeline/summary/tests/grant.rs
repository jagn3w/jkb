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
