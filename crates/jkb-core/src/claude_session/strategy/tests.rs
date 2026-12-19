use rusqlite::{params, Connection};

use super::{changes, changes_from, get, inherit, inherit_on_claim, set, set_from, Change, Vouch};
use crate::roles::Role;
use crate::task::{create, NewTask, Under};
use crate::timeline::{summaries, SessionHint};
use crate::workflow::store::{self as wf, Actor, PinFrom};
use crate::workflow::strategy::preset;
use crate::{claim, undo, Db, WriteMeta};
use jkb_types::ItemId;

const S1: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const S2: &str = "22222222-aaaa-4bbb-8ccc-000000000002";

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

fn task(db: &Db, uid: &str) -> ItemId {
    let uid = uid.to_owned();
    db.write_txn("test", move |c, m| {
        create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of("t")))
    })
    .unwrap()
}

fn owner(session: &str) -> String {
    format!("session:12@{session}:/tmp/wt")
}

/// `owner` claims `id` in a call `vouch` vouches for, as a claim op does: the claim, then the
/// inheritance, in one transaction.
fn claim_by(db: &Db, id: ItemId, owner: &str, vouch: Vouch) {
    let who = owner.to_owned();
    db.write_txn("test", move |c, m| {
        assert!(claim::claim(c, m, id, &who)?);
        inherit_on_claim(c, m, id, &vouch)
    })
    .unwrap();
}

/// `session`'s main agent claims `id` with its own worktree owner.
fn claim_as(db: &Db, id: ItemId, session: &str) {
    claim_by(db, id, &owner(session), Vouch::Session(session.to_owned()));
}

fn bind(db: &Db, session: &str, agent: &str, id: ItemId) {
    let (session, agent) = (session.to_owned(), agent.to_owned());
    db.write_txn("test", move |c, _| {
        c.execute(
            "INSERT INTO agent_bindings (session, agent_id, item_id, bound_at) VALUES (?1, ?2, ?3, 'x')",
            params![session, agent, id.get()],
        )?;
        Ok(())
    })
    .unwrap();
}

fn choose(db: &Db, session: &str, strategy: Option<&str>) -> Vec<Change> {
    let (session, strategy) = (session.to_owned(), strategy.map(str::to_owned));
    db.write_txn("operator", move |c, m| {
        set(c, m, &session, strategy.as_deref(), &Actor::operator())
    })
    .unwrap()
}

fn pin_by_hand(db: &Db, id: ItemId, name: &str) {
    let name = name.to_owned();
    db.write_txn("operator", move |c, m| {
        wf::set_strategy(c, m, id, &name, &Actor::operator())
    })
    .unwrap();
}

fn runs(db: &Db, id: ItemId) -> (String, PinFrom) {
    db.read(move |c| {
        let cur = wf::current(c, id)?;
        Ok((cur.source.clone(), cur.from()))
    })
    .unwrap()
}

fn uids(c: &[Change]) -> Vec<&str> {
    c.iter().map(|c| c.uid.as_str()).collect()
}

fn with(db: &Db, f: impl FnOnce(&Connection, &WriteMeta) + Send + 'static) {
    db.write_txn("test", move |c, m| {
        f(c, m);
        Ok(())
    })
    .unwrap();
}

/// Choosing pins at once every task the session holds that has not landed, and names what each ran;
/// a task another session holds, a landed one, a cancelled one and one the operator pinned by hand are
/// left alone.
#[test]
fn choosing_pins_the_sessions_unlanded_tasks_and_says_what_they_ran() {
    let db = db();
    let fresh = task(&db, "task:fresh");
    let by_hand = task(&db, "task:by-hand");
    let landed = task(&db, "task:landed");
    let theirs = task(&db, "task:theirs");
    let elsewhere = task(&db, "task:elsewhere");
    let bound = task(&db, "task:bound");
    for id in [fresh, by_hand, landed] {
        claim_as(&db, id, S1);
    }
    pin_by_hand(&db, by_hand, "coordinated");
    with(&db, move |c, _| {
        c.execute(
            "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase, role, actor)
             VALUES ('x', ?1, 'x', 'observed_landed', 'landable', 'landed', '', 'lifecycle')",
            [landed.get()],
        )
        .unwrap();
    });
    claim_as(&db, theirs, S2);
    // Bound to one of S1's agents, but claimed by S2: S2 holds it.
    bind(&db, S1, "ag1", elsewhere);
    claim_as(&db, elsewhere, S2);
    // Bound to one of S1's agents and claimed by nobody: S1 holds it.
    bind(&db, S1, "ag2", bound);

    let preview = db.read(|c| changes(c, S1, Some("autonomous"))).unwrap();
    assert_eq!(
        uids(&preview),
        ["task:fresh", "task:bound"],
        "a task you pinned by hand is never moved, even one no session ever pinned"
    );
    assert_eq!(preview[0].from, "design-reviewed");
    assert_eq!(preview[0].from_source, PinFrom::Default);

    let done = choose(&db, S1, Some("autonomous"));
    assert_eq!(done, preview, "what is pinned is what the preview named");
    assert_eq!(
        runs(&db, by_hand),
        ("coordinated".to_owned(), PinFrom::Operator)
    );
    for id in [fresh, bound] {
        assert_eq!(
            runs(&db, id),
            ("autonomous".to_owned(), PinFrom::Session(S1.to_owned()))
        );
    }
    assert_eq!(runs(&db, theirs).1, PinFrom::Default);
    assert_eq!(runs(&db, elsewhere).1, PinFrom::Default);
    assert_eq!(
        db.read(|c| get(c, S1)).unwrap().as_deref(),
        Some("autonomous")
    );
    let spec = db
        .read(move |c| wf::current(c, fresh)?.spec.to_json())
        .unwrap();
    assert_eq!(spec, preset("autonomous").unwrap().to_json().unwrap());

    // Choosing the same again changes nothing.
    assert!(db
        .read(|c| changes(c, S1, Some("autonomous")))
        .unwrap()
        .is_empty());

    // The card says what the session chose, and where each task's strategy came from.
    let card = db
        .read(|c| {
            summaries(
                c,
                &[SessionHint {
                    session: S1.to_owned(),
                    ..SessionHint::default()
                }],
                &[],
                0,
            )
        })
        .unwrap()
        .remove(0);
    assert_eq!(card.strategy.as_deref(), Some("autonomous"));
    let fresh_hold = card.holds.iter().find(|h| h.uid == "task:fresh").unwrap();
    let facts = fresh_hold.strategy.as_ref().unwrap();
    assert_eq!(
        (facts.from.as_str(), facts.from_session.as_deref()),
        ("session", Some(S1))
    );
}

/// A task the session files or claims later, with no strategy of its own yet, runs the session's;
/// one pinned already, or claimed by another session, does not.
#[test]
fn a_task_the_session_later_files_or_claims_inherits_its_strategy() {
    let db = db();
    choose(&db, S1, Some("coordinated"));

    let claimed = task(&db, "task:claimed");
    claim_as(&db, claimed, S1);
    assert_eq!(
        runs(&db, claimed),
        ("coordinated".to_owned(), PinFrom::Session(S1.to_owned()))
    );

    // A bound subagent's claim, vouched for by its session's ticket.
    let by_agent = task(&db, "task:by-agent");
    bind(&db, S1, "ag1", by_agent);
    claim_by(&db, by_agent, "agent:ag1", Vouch::Session(S1.to_owned()));
    assert_eq!(runs(&db, by_agent).1, PinFrom::Session(S1.to_owned()));

    // The operator's own call: the owner names the session.
    let by_operator = task(&db, "task:by-operator");
    claim_by(&db, by_operator, &owner(S1), Vouch::Operator);
    assert_eq!(runs(&db, by_operator).1, PinFrom::Session(S1.to_owned()));

    // A grant token vouches for no session: nothing is inherited.
    let by_grant = task(&db, "task:by-grant");
    claim_by(&db, by_grant, &owner(S1), Vouch::Nobody);
    assert_eq!(runs(&db, by_grant).1, PinFrom::Default);

    let filed = task(&db, "task:filed");
    assert!(db
        .write_txn("test", move |c, m| inherit(c, m, S1, filed))
        .unwrap());
    assert_eq!(runs(&db, filed).1, PinFrom::Session(S1.to_owned()));

    let pinned = task(&db, "task:pinned");
    pin_by_hand(&db, pinned, "autonomous");
    claim_as(&db, pinned, S1);
    assert_eq!(
        runs(&db, pinned),
        ("autonomous".to_owned(), PinFrom::Operator)
    );

    let other = task(&db, "task:other");
    claim_as(&db, other, S2);
    assert_eq!(runs(&db, other).1, PinFrom::Default);
    assert!(!db
        .write_txn("test", move |c, m| inherit(c, m, S2, other))
        .unwrap());
}

/// A claim's owner is the caller's to write, so it never decides whose strategy is inherited: a call
/// vouched for by S2 that names S1's worktree, or a subagent bound in S1, as the owner pins nothing —
/// not S1's strategy, and not S2's either.
#[test]
fn an_owner_naming_another_session_inherits_nothing() {
    let db = db();
    choose(&db, S1, Some("autonomous"));
    choose(&db, S2, Some("coordinated"));

    let forged = task(&db, "task:forged");
    claim_by(&db, forged, &owner(S1), Vouch::Session(S2.to_owned()));
    assert_eq!(runs(&db, forged).1, PinFrom::Default);

    let s1_agent = task(&db, "task:s1-agent");
    bind(&db, S1, "ag1", s1_agent);
    claim_by(&db, s1_agent, "agent:ag1", Vouch::Session(S2.to_owned()));
    assert_eq!(runs(&db, s1_agent).1, PinFrom::Default);

    // Released, it stays on the default: no pin was left behind.
    let who = owner(S1);
    db.write_txn("test", move |c, m| claim::release(c, m, forged, &who))
        .unwrap();
    assert_eq!(runs(&db, forged).1, PinFrom::Default);
}

/// A task the operator pinned by hand after the session's strategy pinned it is never re-pinned by
/// the session: not when the operator chooses again, nor when it is claimed again.
#[test]
fn a_task_pinned_by_hand_since_is_never_repinned() {
    let db = db();
    let a = task(&db, "task:a");
    claim_as(&db, a, S1);
    choose(&db, S1, Some("autonomous"));
    pin_by_hand(&db, a, "coordinated");

    assert!(db
        .read(|c| changes(c, S1, Some("design-reviewed")))
        .unwrap()
        .is_empty());
    assert!(choose(&db, S1, Some("design-reviewed")).is_empty());
    assert_eq!(runs(&db, a), ("coordinated".to_owned(), PinFrom::Operator));
}

/// "App default" clears the session's choice and pins the current default to its tasks; a task the
/// session files afterwards inherits nothing.
#[test]
fn app_default_clears_the_choice() {
    let db = db();
    let a = task(&db, "task:a");
    claim_as(&db, a, S1);
    choose(&db, S1, Some("autonomous"));

    let back = choose(&db, S1, None);
    assert_eq!(uids(&back), ["task:a"]);
    assert_eq!(back[0].from, "autonomous");
    assert_eq!(back[0].from_source, PinFrom::Session(S1.to_owned()));
    assert_eq!(db.read(|c| get(c, S1)).unwrap(), None);
    assert_eq!(
        runs(&db, a),
        ("default:design-reviewed".to_owned(), PinFrom::Default)
    );
    assert!(choose(&db, S1, None).is_empty(), "nothing left to change");

    let later = task(&db, "task:later");
    assert!(!db
        .write_txn("test", move |c, m| inherit(c, m, S1, later))
        .unwrap());
}

/// Choosing a session's strategy is the operator's alone: a coordinator — or any other role — is
/// refused, and nothing is written. An unknown strategy is refused too.
#[test]
fn only_the_operator_chooses_a_sessions_strategy() {
    let db = db();
    let a = task(&db, "task:a");
    claim_as(&db, a, S1);
    for role in [Role::Coordinator, Role::Implementer, Role::Reviewer] {
        let actor = Actor {
            roles: vec![role],
            principal: "session:x".to_owned(),
        };
        let e = db
            .write_txn("test", move |c, m| {
                set(c, m, S1, Some("autonomous"), &actor)
            })
            .unwrap_err();
        assert!(e.to_string().contains("only the operator"), "{e}");
    }
    let e = db
        .write_txn("test", move |c, m| {
            set(c, m, S1, Some("no-such"), &Actor::operator())
        })
        .unwrap_err();
    assert!(e.to_string().contains("no strategy `no-such`"), "{e}");
    assert_eq!(db.read(|c| get(c, S1)).unwrap(), None);
    assert_eq!(runs(&db, a).1, PinFrom::Default);
}

/// The choice is the operator's decision, changelogged: `jkb undo` takes back a choice, a change of
/// it, and a clearing of it.
#[test]
fn undo_takes_back_the_choice() {
    let db = db();
    let undo_last = |db: &Db| {
        db.write_txn("test", undo::undo_last).unwrap();
    };
    choose(&db, S1, Some("autonomous"));
    undo_last(&db);
    assert_eq!(db.read(|c| get(c, S1)).unwrap(), None);

    choose(&db, S1, Some("autonomous"));
    choose(&db, S1, Some("coordinated"));
    undo_last(&db);
    assert_eq!(
        db.read(|c| get(c, S1)).unwrap().as_deref(),
        Some("autonomous")
    );

    choose(&db, S1, None);
    undo_last(&db);
    assert_eq!(
        db.read(|c| get(c, S1)).unwrap().as_deref(),
        Some("autonomous")
    );
}

/// A hand pin made before any session pinned the task is a hand pin all the same: neither choosing a
/// strategy for the session nor choosing the app default moves it.
#[test]
fn a_hand_pin_made_before_any_session_pin_is_never_moved() {
    let db = db();
    let pinned = task(&db, "task:pinned-first");
    pin_by_hand(&db, pinned, "coordinated");
    claim_as(&db, pinned, S1);
    assert_eq!(
        runs(&db, pinned),
        ("coordinated".to_owned(), PinFrom::Operator)
    );
    for strategy in [Some("autonomous"), None, Some("design-reviewed")] {
        assert!(db
            .read(move |c| changes(c, S1, strategy))
            .unwrap()
            .is_empty());
        assert!(choose(&db, S1, strategy).is_empty(), "{strategy:?}");
        assert_eq!(
            runs(&db, pinned),
            ("coordinated".to_owned(), PinFrom::Operator)
        );
    }
}

/// `session` holds `id` without inheriting its strategy (a grant token's claim): it stays on the app
/// default, beside the tasks that run the session's choice.
fn hold_on_default(db: &Db, id: ItemId, session: &str) {
    claim_by(db, id, &owner(session), Vouch::Nobody);
}

/// Moving one group onto the session's strategy moves that group only: the tasks that run that
/// strategy now, never the session's other tasks (the app default's among them).
#[test]
fn moving_one_group_moves_only_the_tasks_that_run_it() {
    let db = db();
    choose(&db, S1, Some("coordinated"));
    let on_coordinated = task(&db, "task:on-coordinated");
    claim_as(&db, on_coordinated, S1);
    let on_default = task(&db, "task:on-default");
    hold_on_default(&db, on_default, S1);
    assert_eq!(runs(&db, on_default).1, PinFrom::Default);

    // Unscoped, both would move; scoped to coordinated, only its task.
    let all = db.read(|c| changes(c, S1, Some("autonomous"))).unwrap();
    assert_eq!(uids(&all), ["task:on-coordinated", "task:on-default"]);
    let scoped = db
        .read(|c| changes_from(c, S1, Some("autonomous"), Some("coordinated")))
        .unwrap();
    assert_eq!(uids(&scoped), ["task:on-coordinated"]);
    let moved = db
        .write_txn("operator", move |c, m| {
            set_from(
                c,
                m,
                S1,
                Some("autonomous"),
                Some("coordinated"),
                &Actor::operator(),
            )
        })
        .unwrap();
    assert_eq!(moved, scoped, "what moves is what the scoped preview named");
    assert_eq!(runs(&db, on_coordinated).0, "autonomous");
    assert_eq!(
        runs(&db, on_default).1,
        PinFrom::Default,
        "the app default's group is not moved"
    );
    let none = db
        .read(|c| changes_from(c, S1, Some("autonomous"), Some("factory@1")))
        .unwrap();
    assert!(none.is_empty(), "a group no task runs moves nothing");
}

/// Scoped to one version of a definition, a move takes that version's tasks to the newest and leaves
/// the session's tasks on the app default alone.
#[test]
fn moving_an_older_version_moves_only_that_version() {
    let db = db();
    let define = |rounds: u32| {
        db.write_txn("operator", move |c, m| {
            let mut spec = preset("coordinated").unwrap();
            spec.attributes.repeated_area.rounds = rounds;
            wf::define(c, m, "mine", "Mine.", &spec)
        })
        .unwrap();
    };
    define(2);
    choose(&db, S1, Some("mine"));
    let on_v1 = task(&db, "task:v1");
    claim_as(&db, on_v1, S1);
    let on_default = task(&db, "task:default");
    hold_on_default(&db, on_default, S1);
    define(3);
    assert_eq!(runs(&db, on_v1).0, "mine@1");
    let moved = db
        .write_txn("operator", move |c, m| {
            set_from(c, m, S1, Some("mine"), Some("mine@1"), &Actor::operator())
        })
        .unwrap();
    assert_eq!(uids(&moved), ["task:v1"]);
    assert_eq!(runs(&db, on_v1).0, "mine@2");
    assert_eq!(
        runs(&db, on_default).1,
        PinFrom::Default,
        "the app default's group is not moved"
    );
}
