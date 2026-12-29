use jkb_types::ItemId;

use super::{get, grant, preview, row, set, Widen};
use crate::roles::Role;
use crate::task::{create, NewTask, Under};
use crate::timeline::{summaries, SessionHint};
use crate::workflow::store::{self as wf, Actor, Moved};
use crate::workflow::{Phase, WorkflowEvent};
use crate::{claim, undo, Db};

const S1: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const S2: &str = "22222222-aaaa-4bbb-8ccc-000000000002";

/// A knowledge base that knows the repositories `jkb` and `other`.
fn db() -> Db {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("operator", |c, m| {
        crate::ns::ensure(c, m, "repos/jkb")?;
        crate::ns::ensure(c, m, "repos/other")?;
        Ok(())
    })
    .unwrap();
    db
}

fn task(db: &Db, uid: &str, repo: &str) -> ItemId {
    let (uid, repo) = (uid.to_owned(), repo.to_owned());
    db.write_txn("test", move |c, m| {
        create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of(repo)))
    })
    .unwrap()
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

fn choose(db: &Db, session: &str, strategy: Option<&str>, repos: &[&str]) -> Vec<Widen> {
    let (session, strategy, repos) = (
        session.to_owned(),
        strategy.map(str::to_owned),
        strings(repos),
    );
    db.write_txn("operator", move |c, m| {
        set(
            c,
            m,
            &session,
            strategy.as_deref(),
            &repos,
            &Actor::operator(),
        )
    })
    .unwrap()
}

fn choose_err(db: &Db, actor: Actor, strategy: Option<&str>, repos: &[&str]) -> String {
    let (strategy, repos) = (strategy.map(str::to_owned), strings(repos));
    db.write_txn("operator", move |c, m| {
        set(c, m, S1, strategy.as_deref(), &repos, &actor)
    })
    .unwrap_err()
    .to_string()
}

/// `id` submitted with no operator decision: waiting at `design_review`.
fn submitted(db: &Db, id: ItemId) {
    let moved = db
        .write_txn("test", move |c, m| {
            wf::fire(
                c,
                m,
                id,
                WorkflowEvent::SubmitDesign,
                &Actor {
                    roles: vec![Role::Designer],
                    principal: "designer@d".to_owned(),
                    session: None,
                },
                None,
                None,
                Some(&[]),
            )
        })
        .unwrap();
    assert!(matches!(moved, Moved::To { .. }), "{moved:?}");
}

fn claim_for(db: &Db, id: ItemId, session: &str) {
    let owner = format!("claude-session:{session}");
    db.write_txn("test", move |c, m| {
        claim::claim(c, m, id, &owner).map(|_| ())
    })
    .unwrap();
}

fn uids(w: &[Widen]) -> Vec<&str> {
    w.iter().map(|w| w.uid.as_str()).collect()
}

fn card_of(db: &Db, session: &str) -> crate::timeline::SessionCard {
    let session = session.to_owned();
    db.read(move |c| {
        summaries(
            c,
            &[SessionHint {
                session: session.clone(),
                ..SessionHint::default()
            }],
            &[],
            0,
        )
    })
    .unwrap()
    .remove(0)
}

/// Setting a session's strategy is the operator's alone, needs a scope of repositories jkb knows,
/// and writes nothing for a refused call.
#[test]
fn only_the_operator_sets_it_and_only_with_a_known_scope() {
    let db = db();
    for role in [Role::Coordinator, Role::Implementer, Role::Reviewer] {
        let actor = Actor {
            roles: vec![role],
            principal: format!("session:{S1}"),
            session: Some(S1.to_owned()),
        };
        let e = choose_err(&db, actor, Some("autonomous"), &["jkb"]);
        assert!(e.contains("only the operator"), "{e}");
    }
    let e = choose_err(&db, Actor::operator(), Some("autonomous"), &[]);
    assert!(e.contains("at least one repository"), "{e}");
    assert!(e.contains("jkb, other"), "names what jkb knows: {e}");
    let e = choose_err(&db, Actor::operator(), Some("autonomous"), &["nowhere"]);
    assert!(e.contains("no repository `nowhere`"), "{e}");
    let e = choose_err(&db, Actor::operator(), Some("no-such"), &["jkb"]);
    assert!(e.contains("no strategy `no-such`"), "{e}");
    let e = choose_err(&db, Actor::operator(), None, &["jkb"]);
    assert!(e.contains("takes no repositories"), "{e}");
    assert_eq!(db.read(|c| get(c, S1)).unwrap(), None);
}

/// A set records the strategy, its snapshot and its scope, and pins nothing to any task: the
/// session's held task keeps the history it had.
#[test]
fn setting_records_a_grant_and_pins_nothing() {
    let db = db();
    let held = task(&db, "task:held", "jkb");
    claim_for(&db, held, S1);
    let before = db.read(move |c| wf::history(c, held)).unwrap();
    choose(&db, S1, Some("autonomous"), &["JKB", "jkb"]);
    let g = db.read(|c| grant(c, S1)).unwrap().expect("a usable grant");
    assert_eq!(g.source, "autonomous");
    assert_eq!(g.repos, ["jkb"], "resolved to its key, each once");
    assert_eq!(
        g.spec,
        crate::workflow::strategy::preset("autonomous").unwrap()
    );
    assert_eq!(db.read(move |c| wf::history(c, held)).unwrap(), before);
    let cur = db.read(move |c| wf::current(c, held)).unwrap();
    assert_eq!(cur.source, "default:design-reviewed");
}

/// The preview names what the grant would widen — the session's held tasks, and unclaimed in-scope
/// tasks waiting at `design_review` or `landable` — with who acts there now and after; it writes
/// nothing, and the set answers the same.
#[test]
fn the_preview_names_what_widens_and_writes_nothing() {
    let db = db();
    let waiting = task(&db, "task:waiting", "jkb");
    submitted(&db, waiting);
    let theirs = task(&db, "task:theirs", "other");
    submitted(&db, theirs);
    let elsewhere = task(&db, "task:elsewhere", "jkb");
    submitted(&db, elsewhere);
    claim_for(&db, elsewhere, S2);
    // Unclaimed at `design`: nothing waits on an approval or a landing there.
    task(&db, "task:idle", "jkb");

    let repos = strings(&["jkb"]);
    let shown = db
        .read(move |c| preview(c, S1, Some("coordinated"), &repos))
        .unwrap();
    assert_eq!(uids(&shown), ["task:waiting"], "{shown:?}");
    assert_eq!(shown[0].phase, Phase::DesignReview);
    assert_eq!(
        (shown[0].now, shown[0].after),
        (Role::Operator, Role::Coordinator)
    );
    assert_eq!(
        db.read(|c| row(c, S1)).unwrap(),
        None,
        "a preview writes nothing"
    );

    let done = choose(&db, S1, Some("coordinated"), &["jkb"]);
    assert_eq!(done, shown);
    // A grant of the default adds nothing, so widens nothing.
    let repos = strings(&["jkb"]);
    assert!(db
        .read(move |c| preview(c, S1, Some("design-reviewed"), &repos))
        .unwrap()
        .is_empty());
}

/// The choice is the operator's decision, changelogged with every column: `jkb undo` takes back a
/// set, a change of it (restoring the earlier strategy, scope, snapshot and source), and a clearing.
#[test]
fn undo_restores_the_previous_row_with_every_column() {
    let db = db();
    let undo_last = |db: &Db| {
        db.write_txn("test", undo::undo_last).unwrap();
    };
    choose(&db, S1, Some("autonomous"), &["jkb"]);
    undo_last(&db);
    assert_eq!(db.read(|c| row(c, S1)).unwrap(), None);

    choose(&db, S1, Some("autonomous"), &["jkb"]);
    let first = db.read(|c| row(c, S1)).unwrap().unwrap();
    choose(&db, S1, Some("coordinated"), &["jkb", "other"]);
    undo_last(&db);
    assert_eq!(db.read(|c| row(c, S1)).unwrap().unwrap(), first);

    choose(&db, S1, None, &[]);
    assert_eq!(db.read(|c| row(c, S1)).unwrap(), None);
    undo_last(&db);
    assert_eq!(db.read(|c| row(c, S1)).unwrap().unwrap(), first);
}

/// A row written before scopes existed, or one whose scope names a key this binary does not know,
/// grants nothing; the card shows it as needing a scope.
#[test]
fn a_legacy_or_unknown_scope_grants_nothing() {
    let db = db();
    db.write_txn("test", |c, _| {
        c.execute(
            "INSERT INTO claude_session_strategies (session, strategy, set_at)
             VALUES (?1, 'autonomous', 'x')",
            [S1],
        )?;
        c.execute(
            "INSERT INTO claude_session_strategies (session, strategy, set_at, scope, spec, source)
             VALUES (?1, 'autonomous', 'x', '{\"repos\":[\"jkb\"],\"plans\":[\"p\"]}', ?2,
                     'autonomous')",
            rusqlite::params![
                S2,
                crate::workflow::strategy::preset("autonomous")
                    .unwrap()
                    .to_json()
                    .unwrap()
            ],
        )?;
        Ok(())
    })
    .unwrap();
    for s in [S1, S2] {
        let r = db.read(move |c| row(c, s)).unwrap().unwrap();
        assert!(r.grant.is_err(), "{s}: {r:?}");
        assert_eq!(db.read(move |c| grant(c, s)).unwrap(), None);
    }
    let g = card_of(&db, S1).grant.expect("the card shows the choice");
    assert!(g.inert.unwrap().contains("grants nothing"));
    assert!(g.repos.is_empty());
}

/// The card carries the grant and, for each held task, whether it applies or why not.
#[test]
fn the_card_says_where_the_grant_applies() {
    let db = db();
    let ours = task(&db, "task:ours", "jkb");
    let theirs = task(&db, "task:theirs", "other");
    for id in [ours, theirs] {
        claim_for(&db, id, S1);
    }
    choose(&db, S1, Some("autonomous"), &["jkb"]);
    let card = card_of(&db, S1);
    assert_eq!(card.strategy.as_deref(), Some("autonomous"));
    assert_eq!(card.grant.as_ref().unwrap().repos, ["jkb"]);
    let of = |uid: &str| {
        card.holds
            .iter()
            .find(|h| h.uid == uid)
            .and_then(|h| h.grant.clone())
            .unwrap()
    };
    let applies = of("task:ours");
    assert!(applies.applies);
    let lands = applies.toggles.iter().find(|t| t.name == "lands").unwrap();
    assert!(lands.roles.contains(&"coordinator".to_owned()));
    let not = of("task:theirs");
    assert!(!not.applies);
    assert_eq!(not.why.as_deref(), Some("out_of_scope"));
    // No grant, no per-task answer.
    assert!(card_of(&db, S2).holds.iter().all(|h| h.grant.is_none()));
}
