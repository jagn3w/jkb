//! The work board: its filters and facets, its order (the work queue's), its caps, the unreadable
//! strip, and the pure rules by proptest.

use proptest::prelude::*;

use jkb_types::{ItemId, TaskStatus};

use super::{
    board, facets, filter, order, repo_of_task, strategy_base, Board, BoardFilter, Candidate,
    Claimed, Lane, OrderBy, OrderKey, PlanFilter, QueuePlace, MAX_SETTLED,
};
use crate::design::{self, Author};
use crate::plan;
use crate::queue::{self, ProposedEntry, Scope};
use crate::roles::Role;
use crate::task::{self, NewTask, Under};
use crate::workflow::store::{self as wf, Actor};
use crate::workflow::WorkflowEvent;
use crate::{claim, containment, item, ns, Db};

fn db() -> Db {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        for repo in ["repos/app", "repos/web"] {
            ns::ensure(c, m, repo)?;
        }
        Ok(())
    })
    .unwrap();
    db
}

/// A design in `repo` with one plan of `steps` steps: `(design uid, plan uid, step uids)`.
fn plan_in(db: &Db, repo: &str, title: &str, steps: usize) -> (String, String, Vec<String>) {
    let (repo, title) = (repo.to_owned(), title.to_owned());
    db.write_txn("t", move |c, m| {
        let d = design::create(c, m, &repo, &title, "Body.", &Author::operator())?.uid;
        let steps: Vec<String> = (0..steps).map(|i| format!("step {i}")).collect();
        let p = plan::create(c, m, &d, &title, &steps)?;
        Ok((d, p.uid, p.steps.into_iter().map(|s| s.uid).collect()))
    })
    .unwrap()
}

fn id(db: &Db, uid: &str) -> ItemId {
    let uid = uid.to_owned();
    db.read(move |c| item::id_for_uid(c, &uid))
        .unwrap()
        .unwrap()
}

fn task_under(db: &Db, uid: &str, parent: &str) -> ItemId {
    let parent = id(db, parent);
    let uid = uid.to_owned();
    db.write_txn("t", move |c, m| {
        task::create(c, m, &NewTask::new(uid.clone(), uid, Under::Parent(parent)))
    })
    .unwrap()
}

fn inbox_task(db: &Db, uid: &str, repo: &str) -> ItemId {
    let (uid, repo) = (uid.to_owned(), repo.to_owned());
    db.write_txn("t", move |c, m| {
        task::create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of(repo)))
    })
    .unwrap()
}

/// A task under no design, homed at `home`: what a pre-guard build left.
fn loose_task(db: &Db, uid: &str, home: &str) -> ItemId {
    let (uid, home) = (uid.to_owned(), home.to_owned());
    db.write_txn("t", move |c, m| {
        let mut t = NewTask::new(uid.clone(), uid, Under::inbox_of("app"));
        t.home = home;
        let id = task::create(c, m, &t)?;
        task::make_loose(c, m, id)?;
        Ok(id)
    })
    .unwrap()
}

fn set_status(db: &Db, id: ItemId, status: TaskStatus) {
    db.write_txn("t", move |c, m| task::set_status(c, m, id, status))
        .unwrap();
}

fn fire(db: &Db, id: ItemId, event: WorkflowEvent) {
    let moved = db
        .write_txn("t", move |c, m| {
            wf::fire(c, m, id, event, &Actor::operator(), None, None, None)
        })
        .unwrap();
    assert!(matches!(moved, wf::Moved::To { .. }), "{moved:?}");
}

fn read(db: &Db, roles: &[Role], f: BoardFilter) -> Board {
    let roles = roles.to_vec();
    db.read(move |c| board(c, &roles, &f)).unwrap()
}

fn in_repo(repo: &str) -> BoardFilter {
    BoardFilter {
        repo: Some(repo.to_owned()),
        ..BoardFilter::default()
    }
}

fn uids(b: &Board) -> Vec<String> {
    b.cards.iter().map(|c| c.hold.uid.clone()).collect()
}

fn accept_order(db: &Db, scope: Scope, order: &[&str]) {
    let entries: Vec<ProposedEntry> = order
        .iter()
        .map(|u| ProposedEntry {
            uid: (*u).to_owned(),
            reason: "r".to_owned(),
        })
        .collect();
    db.write_txn("t", move |c, m| {
        let seq = queue::show(c, &scope)?.seq;
        let v = queue::propose(c, m, &scope, seq, entries, "claude")?;
        let p = v.proposal.as_ref().map_or(0, |p| p.seq);
        queue::accept(c, m, &scope, p)
    })
    .unwrap();
}

// -------------------------------------------------------------------------------------------------
// Columns, cards and moves
// -------------------------------------------------------------------------------------------------

#[test]
fn a_card_sits_in_its_phase_column_with_its_place_and_moves() {
    let db = db();
    let (d, p, steps) = plan_in(&db, "app", "Ship it", 2);
    let a = task_under(&db, "task:a", &steps[1]);
    fire(&db, a, WorkflowEvent::SubmitDesign);
    let b = read(&db, &[Role::Designer], in_repo("app"));
    assert_eq!(
        b.columns,
        vec![
            "design",
            "design_review",
            "implement",
            "review",
            "systemic_review",
            "landable"
        ]
    );
    let card = b.cards.iter().find(|c| c.hold.uid == "task:a").unwrap();
    assert_eq!(card.column, "design_review");
    assert_eq!(card.hold.phase.as_deref(), Some("design_review"));
    assert_eq!(card.repo.as_deref(), Some("app"));
    assert_eq!(card.design.as_ref().unwrap().uid, d);
    assert_eq!(card.plan.as_ref().unwrap().uid, p);
    let step = card.step.as_ref().unwrap();
    assert_eq!((step.uid.as_str(), step.number), (steps[1].as_str(), 2));
    assert_eq!(
        card.next_role, "operator",
        "design-reviewed: the operator approves"
    );
    // The designer may not approve: it is listed, refused, naming who may.
    let approve = card
        .moves
        .iter()
        .find(|m| m.event == WorkflowEvent::ApproveDesign)
        .unwrap();
    assert!(!approve.allowed);
    assert!(approve.refusal.as_deref().unwrap().contains("operator"));
    // The operator may.
    let b = read(&db, &[Role::Operator], in_repo("app"));
    let card = b.cards.iter().find(|c| c.hold.uid == "task:a").unwrap();
    assert!(card.moves.iter().all(|m| m.allowed), "{:?}", card.moves);
}

#[test]
fn a_card_and_workflow_show_agree_on_the_moves() {
    // The board's moves are `workflow::moves`, the same call `workflow.show`'s `may_fire` filters
    // (pinned end to end in jkb-api); here: the card carries exactly that call's answer.
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "P", 1);
    let a = task_under(&db, "task:a", &steps[0]);
    for roles in [
        vec![Role::Operator],
        vec![Role::Designer],
        vec![Role::Implementer],
    ] {
        let b = read(&db, &roles, in_repo("app"));
        let card = b.cards.iter().find(|c| c.hold.uid == "task:a").unwrap();
        let r = roles.clone();
        let direct = db
            .read(move |c| Ok(crate::workflow::moves(&wf::current(c, a)?, &r)))
            .unwrap();
        assert_eq!(card.moves, direct);
    }
}

#[test]
fn a_task_marked_done_is_settled_whatever_its_phase_says() {
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "P", 1);
    let done = task_under(&db, "task:done", &steps[0]);
    let gone = task_under(&db, "task:gone", &steps[0]);
    task_under(&db, "task:live", &steps[0]);
    set_status(&db, done, TaskStatus::Done);
    set_status(&db, gone, TaskStatus::Cancelled);
    let b = read(&db, &[Role::Operator], in_repo("app"));
    assert_eq!(
        uids(&b),
        vec!["task:live"],
        "settled ones are not asked for"
    );
    assert_eq!(
        (b.settled_counts.landed, b.settled_counts.cancelled),
        (1, 1)
    );
    let b = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            settled: true,
            ..in_repo("app")
        },
    );
    let columns: Vec<(&str, &str)> = b
        .cards
        .iter()
        .map(|c| (c.hold.uid.as_str(), c.column.as_str()))
        .collect();
    assert!(columns.contains(&("task:done", "landed")), "{columns:?}");
    assert!(columns.contains(&("task:gone", "cancelled")), "{columns:?}");
    assert_eq!(
        b.cards[0].hold.uid, "task:live",
        "unsettled cards come first"
    );
    assert_eq!(
        (b.settled_counts.landed, b.settled_counts.cancelled),
        (1, 1)
    );
}

#[test]
fn an_unreadable_strategy_goes_to_its_own_strip_with_no_moves() {
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "P", 1);
    let t = task_under(&db, "task:odd", &steps[0]);
    db.write_txn("t", move |c, m| {
        c.execute(
            "INSERT INTO workflow_transitions
                 (txn_id, item_id, at, event, from_phase, to_phase, role, actor, spec)
             VALUES (?1, ?2, 'now', 'set_strategy', 'design', 'design', 'operator', 'operator',
                     '{\"graph\":\"direct\",\"from_the_future\":1}')",
            rusqlite::params![m.txn_id, t.get()],
        )?;
        Ok(())
    })
    .unwrap();
    let b = read(&db, &[Role::Operator], in_repo("app"));
    assert!(b.cards.is_empty(), "{:?}", uids(&b));
    assert_eq!(b.unreadable.len(), 1);
    let card = &b.unreadable[0];
    assert_eq!(card.column, super::UNREADABLE);
    assert!(card.moves.is_empty());
    assert!(card.next_role.is_empty());
    assert!(card.hold.unreadable.is_some());
    assert_eq!(b.total, 1);
    assert!(b.facets.strategies.is_empty(), "counted in no facet");
}

// -------------------------------------------------------------------------------------------------
// Filters and facets
// -------------------------------------------------------------------------------------------------

#[test]
fn a_task_s_repo_is_its_design_s_else_its_namespace_s() {
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "P", 1);
    // Homed in web's namespace, but under app's design: app's. `task::create` refuses that home
    // under app's step, so each is re-homed into web after it is filed, as a task homed before that
    // rule (or moved since) would be.
    let rehome = |c: &rusqlite::Connection, m: &crate::WriteMeta, t: ItemId| {
        let web = ns::ensure(c, m, "tasks/repos/web/inbox")?;
        crate::placement::set_primary(c, m, t, web, 0)
    };
    let planned = db
        .write_txn("t", {
            let parent = id(&db, &steps[0]);
            move |c, m| {
                let t = task::create(
                    c,
                    m,
                    &NewTask::new("task:planned", "planned", Under::Parent(parent)),
                )?;
                rehome(c, m, t)?;
                Ok(t)
            }
        })
        .unwrap();
    // A subtask of the planned task: its design is two containers up.
    let sub = db
        .write_txn("t", move |c, m| {
            let t = task::create(
                c,
                m,
                &NewTask::new("task:sub", "sub", Under::Parent(planned)),
            )?;
            rehome(c, m, t)?;
            Ok(t)
        })
        .unwrap();
    let loose = loose_task(&db, "task:loose", "tasks/repos/web/inbox");
    let nowhere = loose_task(&db, "task:nowhere", "tasks/inbox");
    let repos = db
        .read(move |c| {
            Ok((
                repo_of_task(c, planned)?,
                repo_of_task(c, sub)?,
                repo_of_task(c, loose)?,
                repo_of_task(c, nowhere)?,
            ))
        })
        .unwrap();
    assert_eq!(
        repos,
        (
            Some("app".to_owned()),
            Some("app".to_owned()),
            Some("web".to_owned()),
            None
        )
    );
    // Read together, each task's answer is its own.
    let together = db
        .read(move |c| super::repos_of_tasks(c, &[planned, sub, loose, nowhere, planned]))
        .unwrap();
    assert_eq!(together.len(), 4);
    assert_eq!(together[&sub], Some("app".to_owned()));
    assert_eq!(together[&loose], Some("web".to_owned()));
    assert_eq!(together[&nowhere], None);
    // The board reads the same rule in batch.
    let b = read(&db, &[Role::Operator], BoardFilter::default());
    for c in &b.cards {
        let id = id(&db, &c.hold.uid);
        let one = db.read(move |conn| repo_of_task(conn, id)).unwrap();
        assert_eq!(c.repo, one, "{}", c.hold.uid);
    }
    assert_eq!(
        uids(&read(&db, &[Role::Operator], in_repo("app"))),
        vec!["task:planned", "task:sub"]
    );
    assert_eq!(
        uids(&read(&db, &[Role::Operator], in_repo("web"))),
        vec!["task:loose"]
    );
    assert_eq!(b.cards.len(), 4, "every repo, and none");
}

#[test]
fn the_filters_narrow_and_the_facets_count_before_them() {
    let db = db();
    let (_, p1, s1) = plan_in(&db, "app", "One", 2);
    let (_, p2, s2) = plan_in(&db, "app", "Two", 1);
    let a = task_under(&db, "task:a", &s1[0]);
    task_under(&db, "task:b", &s1[1]);
    let c = task_under(&db, "task:c", &s2[0]);
    inbox_task(&db, "task:inbox", "app");
    loose_task(&db, "task:loose", "tasks/repos/app/inbox");
    // A versioned definition on c; a claim on a.
    db.write_txn("t", move |conn, m| {
        let spec = crate::workflow::strategy::preset("coordinated").unwrap();
        wf::define(conn, m, "team", "For the team.", &spec)?;
        wf::define(conn, m, "team", "For the team, again.", &spec)?;
        wf::set_strategy(conn, m, c, "team", &Actor::operator())?;
        claim::claim(conn, m, a, "someone")?;
        Ok(())
    })
    .unwrap();
    let ops = [Role::Operator];
    let only = |f: BoardFilter| uids(&read(&db, &ops, f));

    let mut all = only(in_repo("app"));
    all.sort();
    assert_eq!(
        all,
        vec!["task:a", "task:b", "task:c", "task:inbox", "task:loose"]
    );
    let mut got = only(BoardFilter {
        plan: PlanFilter::Plan(p1.clone()),
        ..in_repo("app")
    });
    got.sort();
    assert_eq!(got, vec!["task:a", "task:b"]);
    // The inbox task is under Open work's plan; only the loose one is under no plan.
    assert_eq!(
        only(BoardFilter {
            plan: PlanFilter::NoPlan,
            ..in_repo("app")
        }),
        vec!["task:loose"]
    );
    assert_eq!(
        only(BoardFilter {
            step: Some(s1[1].clone()),
            ..in_repo("app")
        }),
        vec!["task:b"]
    );
    for name in ["team", "team@2", "team@1", "default:team"] {
        assert_eq!(
            only(BoardFilter {
                strategy: Some(name.to_owned()),
                ..in_repo("app")
            }),
            vec!["task:c"],
            "{name}"
        );
    }
    assert_eq!(
        only(BoardFilter {
            claimed: Claimed::Claimed,
            ..in_repo("app")
        }),
        vec!["task:a"]
    );
    assert_eq!(
        only(BoardFilter {
            claimed: Claimed::Unclaimed,
            ..in_repo("app")
        })
        .len(),
        4
    );

    // Facets count the repo's cards whatever the other filters are.
    let b = read(
        &db,
        &ops,
        BoardFilter {
            step: Some(s1[1].clone()),
            claimed: Claimed::Claimed,
            ..in_repo("app")
        },
    );
    assert_eq!(b.total, 0);
    let f = &b.facets;
    let plan_count = |uid: &str| f.plans.iter().find(|p| p.uid == uid).map(|p| p.count);
    assert_eq!(plan_count(&p1), Some(2));
    assert_eq!(plan_count(&p2), Some(1));
    assert_eq!(plan_count(&plan::triage_plan_uid("app")), Some(1));
    assert_eq!(f.no_plan, 1);
    assert_eq!((f.claimed, f.unclaimed), (1, 4));
    let strategies: Vec<(&str, usize)> = f
        .strategies
        .iter()
        .map(|s| (s.name.as_str(), s.count))
        .collect();
    assert_eq!(strategies, vec![("design-reviewed", 4), ("team", 1)]);
    let step = f.steps.iter().find(|s| s.uid == s1[0]).unwrap();
    assert_eq!((step.plan.as_str(), step.count), (p1.as_str(), 1));
}

#[test]
fn the_caps_keep_the_first_cards_and_count_the_rest() {
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "P", 1);
    for i in 0..5 {
        task_under(&db, &format!("task:t{i}"), &steps[0]);
    }
    let b = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            limit: Some(2),
            ..in_repo("app")
        },
    );
    assert_eq!(uids(&b), vec!["task:t0", "task:t1"]);
    assert_eq!((b.total, b.truncated), (5, 3));
    // Settled ones: the most recently settled, at most MAX_SETTLED.
    let (_, _, more) = plan_in(&db, "app", "Q", 1);
    for i in 0..=MAX_SETTLED {
        let t = task_under(&db, &format!("task:s{i}"), &more[0]);
        set_status(&db, t, TaskStatus::Done);
    }
    let b = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            settled: true,
            ..in_repo("app")
        },
    );
    let settled: Vec<&str> = b
        .cards
        .iter()
        .filter(|c| c.column == "landed")
        .map(|c| c.hold.uid.as_str())
        .collect();
    assert_eq!(settled.len(), MAX_SETTLED);
    assert_eq!(settled[0], format!("task:s{MAX_SETTLED}"), "newest first");
    assert_eq!(b.truncated, 1);
    assert_eq!(b.settled_counts.landed, MAX_SETTLED + 1);
    assert!(db
        .read(|c| board(
            c,
            &[],
            &BoardFilter {
                limit: Some(0),
                ..BoardFilter::default()
            }
        ))
        .is_err());
}

// -------------------------------------------------------------------------------------------------
// Order
// -------------------------------------------------------------------------------------------------

#[test]
fn cards_follow_the_queue_then_step_then_containment_then_priority_and_age() {
    let db = db();
    let (_, p1, s1) = plan_in(&db, "app", "One", 2);
    let (_, p2, s2) = plan_in(&db, "app", "Two", 1);
    // In plan One: step 2's task first by age, then step 1's with a subtask.
    let late = task_under(&db, "task:one-step2", &s1[1]);
    let parent = task_under(&db, "task:one-step1", &s1[0]);
    task_under(&db, "task:one-step1-sub", "task:one-step1");
    task_under(&db, "task:one-step1-next", &s1[0]);
    task_under(&db, "task:two", &s2[0]);
    inbox_task(&db, "task:inbox", "app");
    task_under(&db, "task:inbox-sub", "task:inbox");
    // Unranked: a loose task with a priority comes before one without.
    let urgent = loose_task(&db, "task:loose-p1", "tasks/repos/app/inbox");
    loose_task(&db, "task:loose-none", "tasks/repos/app/inbox");
    db.write_txn("t", move |c, m| task::set_priority(c, m, urgent, Some(1)))
        .unwrap();
    let _ = (late, parent);

    accept_order(&db, Scope::Repo("app".into()), &[&p2, "task:inbox", &p1]);
    let b = read(&db, &[Role::Operator], in_repo("app"));
    assert_eq!(
        uids(&b),
        vec![
            "task:two",
            "task:inbox",
            "task:inbox-sub",
            "task:one-step1",
            "task:one-step1-sub",
            "task:one-step1-next",
            "task:one-step2",
            "task:loose-p1",
            "task:loose-none",
        ]
    );
    let two = &b.cards[0];
    assert_eq!(two.queue.map(|q| q.repo_position), Some(0));
    assert!(b.cards.iter().rev().take(2).all(|c| c.queue.is_none()));

    // Every repo: the global queue's order, which restricted to one repo is that repo's.
    let (_, w, ws) = plan_in(&db, "web", "Web", 1);
    task_under(&db, "task:web", &ws[0]);
    let _ = w;
    let all = read(&db, &[Role::Operator], BoardFilter::default());
    let app_only: Vec<String> = all
        .cards
        .iter()
        .filter(|c| c.repo.as_deref() == Some("app"))
        .map(|c| c.hold.uid.clone())
        .collect();
    assert_eq!(
        app_only,
        uids(&read(&db, &[Role::Operator], in_repo("app")))
    );
}

#[test]
fn an_unreadable_queue_leaves_every_card_unranked() {
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "P", 1);
    let a = task_under(&db, "task:a", &steps[0]);
    let b_ = task_under(&db, "task:b", &steps[0]);
    db.write_txn("t", move |c, m| task::set_priority(c, m, b_, Some(0)))
        .unwrap();
    let _ = a;
    db.write_txn("t", |c, m| {
        let id = item::upsert(
            c,
            m,
            &item::NewItem {
                uid: "queue:app".to_owned(),
                kind: queue::KIND.to_owned(),
                content: None,
                content_hash: None,
                mime: None,
            },
        )?;
        c.execute(
            "UPDATE items SET metadata = '{not json' WHERE id = ?1",
            [id.get()],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(
        db.read(queue::show_all).is_err(),
        "the queue cannot be read"
    );
    let b = read(&db, &[Role::Operator], in_repo("app"));
    assert!(b.cards.iter().all(|c| c.queue.is_none()));
    assert_eq!(uids(&b), vec!["task:b", "task:a"], "by priority, then age");
    // Never silently: the answer says why the order is not the queue's.
    let why = b.queue_unreadable.expect("the reason is carried");
    assert!(why.contains("queue:app"), "{why}");
}

#[test]
fn a_readable_queue_carries_no_reason() {
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "P", 1);
    task_under(&db, "task:a", &steps[0]);
    assert_eq!(
        read(&db, &[Role::Operator], in_repo("app")).queue_unreadable,
        None
    );
}

/// A settled card's only move is `reopen`, and only where it moves the card: a task marked done
/// whose workflow never left `design`, or that sits at `implement`, has none; one whose workflow
/// settled at `cancelled` offers `reopen` alone.
#[test]
fn a_settled_card_offers_only_a_reopen_that_moves_it() {
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "P", 1);
    let at_design = task_under(&db, "task:at-design", &steps[0]);
    let at_implement = task_under(&db, "task:at-implement", &steps[0]);
    let parked = task_under(&db, "task:parked", &steps[0]);
    fire(&db, at_implement, WorkflowEvent::SubmitDesign);
    fire(&db, at_implement, WorkflowEvent::ApproveDesign);
    set_status(&db, at_design, TaskStatus::Done);
    set_status(&db, at_implement, TaskStatus::Done);
    fire(&db, parked, WorkflowEvent::Cancel);
    let b = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            settled: true,
            ..in_repo("app")
        },
    );
    let card = |uid: &str| b.cards.iter().find(|c| c.hold.uid == uid).unwrap();
    let design = card("task:at-design");
    assert_eq!(design.column, "landed");
    assert_eq!(design.hold.phase.as_deref(), Some("design"));
    assert!(design.moves.is_empty(), "{:?}", design.moves);
    let implement = card("task:at-implement");
    assert_eq!(implement.column, "landed");
    assert!(implement.moves.is_empty(), "{:?}", implement.moves);
    let cancelled = card("task:parked");
    assert_eq!(cancelled.column, "cancelled");
    let events: Vec<(WorkflowEvent, &str)> = cancelled
        .moves
        .iter()
        .map(|m| (m.event, m.to.as_str()))
        .collect();
    assert_eq!(events, vec![(WorkflowEvent::Reopen, "implement")]);
}

#[test]
fn the_containment_walk_matches_the_plans_tab() {
    // The board's one walk of the containment table puts each task where `plan::list` lists it,
    // in the same order, so the plan › step a card names is the Plans tab's.
    let db = db();
    let (d, _, steps) = plan_in(&db, "app", "P", 2);
    task_under(&db, "task:x", &steps[1]);
    task_under(&db, "task:y", &steps[0]);
    task_under(&db, "task:y-sub", "task:y");
    task_under(&db, "task:z", &steps[0]);
    // A one-off directly under the design.
    let design_id = id(&db, &d);
    let one_off = db
        .write_txn("t", move |c, m| {
            let id = task::create(
                c,
                m,
                &NewTask::new("task:once", "once", Under::inbox_of("app")),
            )?;
            containment::uncontain(c, m, id)?;
            containment::contain(c, m, id, design_id, 0)?;
            Ok(id)
        })
        .unwrap();
    let _ = one_off;
    let listed = db.read(move |c| plan::list(c, &d, true)).unwrap();
    let b = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            plan: PlanFilter::Plan(listed.plans[0].uid.clone()),
            ..in_repo("app")
        },
    );
    let expected: Vec<String> = listed.plans[0].tasks().map(|t| t.uid.clone()).collect();
    assert_eq!(uids(&b), expected);
    for c in &b.cards {
        let step = c.step.as_ref().unwrap();
        let place = db
            .read({
                let tid = id(&db, &c.hold.uid);
                move |conn| plan::ancestry_of(conn, tid)
            })
            .unwrap()
            .unwrap()
            .step
            .unwrap();
        assert_eq!(
            (step.uid.as_str(), step.number),
            (place.step.uid.as_str(), place.number)
        );
    }
    let once = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            plan: PlanFilter::NoPlan,
            ..in_repo("app")
        },
    );
    assert_eq!(uids(&once), vec!["task:once"]);
    assert_eq!(
        once.cards[0].design.as_ref().map(|d| d.title.as_str()),
        Some("P")
    );
}

// -------------------------------------------------------------------------------------------------
// The pure rules
// -------------------------------------------------------------------------------------------------

fn lane_of(b: &Board, uid: &str) -> Lane {
    b.cards
        .iter()
        .find(|c| c.hold.uid == uid)
        .map_or_else(|| panic!("{uid} is on the board"), |c| c.lane.clone())
}

/// The lane rule: a real plan's step, the Open work inbox once started, and No plan for the rest —
/// an Open work task nobody has designed, claimed or moved is in No plan.
#[test]
fn each_card_is_in_its_plan_step_open_work_or_no_plan_lane() {
    let db = db();
    let (_, p, steps) = plan_in(&db, "app", "Ship", 2);
    task_under(&db, "task:planned", &steps[0]);
    inbox_task(&db, "task:legacy", "app");
    let started = inbox_task(&db, "task:started", "app");
    loose_task(&db, "task:loose", "repos/app");
    let b = read(&db, &[Role::Operator], in_repo("app"));
    assert_eq!(
        lane_of(&b, "task:planned"),
        Lane::Step {
            plan: p.clone(),
            step: steps[0].clone()
        }
    );
    assert_eq!(lane_of(&b, "task:legacy"), Lane::NoPlan);
    assert_eq!(lane_of(&b, "task:started"), Lane::NoPlan);
    assert_eq!(lane_of(&b, "task:loose"), Lane::NoPlan);

    // A claim, even one given up again, is the task entering the workflow.
    db.write_txn("t", move |c, m| {
        claim::claim(c, m, started, "someone")?;
        claim::release(c, m, started, "someone")
    })
    .unwrap();
    let after = read(&db, &[Role::Operator], in_repo("app"));
    assert_eq!(lane_of(&after, "task:started"), Lane::OpenWork);
    assert_eq!(lane_of(&after, "task:legacy"), Lane::NoPlan);
    // Grouping changes no facet but the lanes', which count every card once.
    assert_eq!(after.facets.plans, b.facets.plans);
    assert_eq!(after.facets.no_plan, b.facets.no_plan);
    let lanes: usize = after.facets.lanes.iter().map(|l| l.count).sum();
    assert_eq!(lanes, after.total);
}

/// Unfolding a lane reads only it, and the next page starts where the last stopped.
#[test]
fn a_lane_filter_reads_one_lane_and_an_offset_pages_it() {
    let db = db();
    for i in 0..5 {
        inbox_task(&db, &format!("task:old-{i}"), "app");
    }
    let (_, _, steps) = plan_in(&db, "app", "Ship", 1);
    task_under(&db, "task:planned", &steps[0]);
    let f = BoardFilter {
        lane: Some(Lane::NoPlan),
        limit: Some(2),
        ..in_repo("app")
    };
    let first = read(&db, &[Role::Operator], f.clone());
    assert_eq!(first.total, 5, "only the No plan lane");
    assert_eq!(first.cards.len(), 2);
    assert_eq!(first.truncated, 3);
    let next = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            offset: 2,
            ..f.clone()
        },
    );
    assert_eq!(next.offset, 2);
    assert_eq!(next.cards.len(), 2);
    assert_eq!(next.truncated, 1, "what is left after this page");
    assert!(uids(&next).iter().all(|u| !uids(&first).contains(u)));
    let no_plan = first
        .facets
        .lanes
        .iter()
        .find(|l| l.lane == Lane::NoPlan)
        .unwrap();
    assert_eq!(
        no_plan.count, 5,
        "a folded lane's count is what unfolding it reads"
    );
}

/// The Plans view's outline names every step, the ones with no open task too.
#[test]
fn the_plan_outline_lists_every_step_even_an_empty_one() {
    let db = db();
    let (d, p, steps) = plan_in(&db, "app", "Ship", 3);
    task_under(&db, "task:one", &steps[0]);
    plan_in(&db, "web", "Elsewhere", 1);
    let b = read(&db, &[Role::Operator], in_repo("app"));
    assert_eq!(b.plans.len(), 1, "only this repo's plans: {:?}", b.plans);
    assert_eq!(b.plans[0].uid, p);
    assert_eq!(b.plans[0].design, d);
    assert_eq!(
        b.plans[0]
            .steps
            .iter()
            .map(|s| s.uid.clone())
            .collect::<Vec<_>>(),
        steps
    );
}

/// A step is finished exactly when it holds a task and every one is done or cancelled: an empty step
/// is work still to plan, and one open task keeps it live. A card's step says the same as the
/// outline's.
#[test]
fn a_step_is_finished_only_when_it_has_tasks_all_done_or_cancelled() {
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "Ship", 3);
    let done = task_under(&db, "task:done", &steps[0]);
    let gone = task_under(&db, "task:gone", &steps[0]);
    let landed = task_under(&db, "task:landed", &steps[1]);
    task_under(&db, "task:open", &steps[1]);
    set_status(&db, done, TaskStatus::Done);
    set_status(&db, gone, TaskStatus::Cancelled);
    set_status(&db, landed, TaskStatus::Done);
    let b = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            settled: true,
            ..in_repo("app")
        },
    );
    let finished: Vec<bool> = b.plans[0].steps.iter().map(|s| s.finished).collect();
    assert_eq!(finished, [true, false, false], "finished, one open, empty");
    let card_step = |uid: &str| {
        b.cards
            .iter()
            .find(|c| c.hold.uid == uid)
            .and_then(|c| c.step.as_ref())
            .map(|s| s.finished)
    };
    assert_eq!(card_step("task:done"), Some(true));
    assert_eq!(card_step("task:open"), Some(false));
}

/// A plan whose every step is finished is left out of the outlines and counted in
/// `finished_plans`; asked for the settled work, it is drawn and the count is 0.
#[test]
fn a_finished_plan_is_counted_when_left_out_and_drawn_when_asked_for() {
    let db = db();
    let (_, done_plan, done_steps) = plan_in(&db, "app", "Shipped", 1);
    let (_, live_plan, live_steps) = plan_in(&db, "app", "Shipping", 1);
    let t = task_under(&db, "task:shipped", &done_steps[0]);
    set_status(&db, t, TaskStatus::Done);
    task_under(&db, "task:shipping", &live_steps[0]);
    let off = read(&db, &[Role::Operator], in_repo("app"));
    let drawn: Vec<&str> = off.plans.iter().map(|p| p.uid.as_str()).collect();
    assert_eq!(drawn, [live_plan.as_str()]);
    assert_eq!(off.finished_plans, 1);
    let on = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            settled: true,
            ..in_repo("app")
        },
    );
    let mut drawn: Vec<String> = on.plans.iter().map(|p| p.uid.clone()).collect();
    drawn.sort();
    let mut both = vec![done_plan, live_plan];
    both.sort();
    assert_eq!(drawn, both);
    assert_eq!(on.finished_plans, 0, "the finished plan is in `plans` now");
    assert!(on.plans.iter().any(|p| p.steps.iter().all(|s| s.finished)));
}

/// A plan's outline carries the live sessions launched on it, so its Execute can say why before the
/// click.
#[test]
fn the_plan_outline_carries_the_live_sessions_launched_on_it() {
    let db = db();
    let (d, p, steps) = plan_in(&db, "app", "Ship", 1);
    task_under(&db, "task:one", &steps[0]);
    let b = read(&db, &[Role::Operator], in_repo("app"));
    assert!(b.plans[0].sessions.is_empty());
    crate::work_state::tests::launched(
        &db,
        &d,
        "11111111-aaaa-4bbb-8ccc-000000000001",
        design::Launch::Play,
        &p,
        Some(true),
    );
    let b = read(&db, &[Role::Operator], in_repo("app"));
    assert_eq!(b.plans[0].sessions.len(), 1);
    assert_eq!(
        b.plans[0].sessions[0].session,
        "11111111-aaaa-4bbb-8ccc-000000000001"
    );
}

/// A card carries its work state, and the state filter keeps only that state.
#[test]
fn a_card_carries_its_work_state_and_the_state_filter_keeps_one() {
    let db = db();
    let held = inbox_task(&db, "task:held", "app");
    inbox_task(&db, "task:free", "app");
    db.write_txn("t", move |c, m| claim::claim(c, m, held, "someone"))
        .unwrap();
    let b = read(&db, &[Role::Operator], in_repo("app"));
    let state = |uid: &str| {
        b.cards
            .iter()
            .find(|c| c.hold.uid == uid)
            .and_then(|c| c.work.as_ref())
            .map(crate::work_state::WorkState::as_str)
    };
    assert_eq!(state("task:held"), Some("claimed"));
    assert_eq!(state("task:free"), Some("waiting"));
    let waiting = read(
        &db,
        &[Role::Operator],
        BoardFilter {
            state: Some("waiting".into()),
            ..in_repo("app")
        },
    );
    assert_eq!(uids(&waiting), ["task:free"]);
    let bad = BoardFilter {
        state: Some("busy".into()),
        ..in_repo("app")
    };
    assert!(db.read(move |c| board(c, &[], &bad)).is_err());
}

#[test]
fn a_strategy_name_drops_its_default_mark_and_its_version() {
    assert_eq!(strategy_base("team@12"), "team");
    assert_eq!(strategy_base("default:design-reviewed"), "design-reviewed");
    assert_eq!(strategy_base("default:team@3"), "team");
    assert_eq!(strategy_base("coordinated"), "coordinated");
    assert_eq!(strategy_base("odd@name"), "odd@name");
}

fn cand_strategy() -> impl Strategy<Value = Candidate> {
    (
        prop::option::of(0..3usize),
        prop::option::of(0..3usize),
        0..3usize,
        prop::option::of(0..3usize),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(
            |(repo, plan, step, strategy, claimed, settled, open_work)| Candidate {
                lane: match plan {
                    Some(p) => Lane::Step {
                        plan: format!("plan:{p}"),
                        step: format!("step:{p}-{step}"),
                    },
                    None if open_work => Lane::OpenWork,
                    None => Lane::NoPlan,
                },
                work: (!settled).then_some(if claimed { "claimed" } else { "waiting" }),
                repo: repo.map(|r| format!("r{r}")),
                plan: plan.map(|p| format!("plan:{p}")),
                plan_title: plan.map(|p| format!("Plan {p}")).unwrap_or_default(),
                step: plan.map(|p| format!("step:{p}-{step}")),
                step_text: String::new(),
                strategy: strategy.map(|s| format!("s{s}")),
                claimed,
                settled,
            },
        )
}

fn key_strategy() -> impl Strategy<Value = OrderKey> {
    (
        prop::option::of((0..5usize, 0..10usize)),
        0..4usize,
        0..6usize,
        prop::option::of(0..4i64),
        0..5u32,
        0..1000i64,
    )
        .prop_map(|(q, step_number, position, priority, age, id)| OrderKey {
            queue: q.map(|(r, g)| QueuePlace {
                repo_position: r,
                global_position: g,
            }),
            step_number,
            position,
            priority,
            created_at: format!("2026-01-0{age}"),
            id,
        })
}

proptest! {
    #[test]
    fn facets_partition_the_repo_s_cards(
        cands in prop::collection::vec(cand_strategy(), 0..40),
        repo in prop::option::of(0..3usize),
        settled in any::<bool>(),
    ) {
        let f = BoardFilter {
            repo: repo.map(|r| format!("r{r}")),
            settled,
            ..BoardFilter::default()
        };
        let base: Vec<&Candidate> = cands
            .iter()
            .filter(|c| filter(c, &f) && c.strategy.is_some())
            .collect();
        let fs = facets(&cands, &f);
        let total = base.len();
        prop_assert_eq!(fs.plans.iter().map(|p| p.count).sum::<usize>() + fs.no_plan, total);
        prop_assert_eq!(fs.strategies.iter().map(|s| s.count).sum::<usize>(), total);
        prop_assert_eq!(fs.claimed + fs.unclaimed, total);
        // The steps partition the planned cards, each under its own plan.
        prop_assert_eq!(
            fs.steps.iter().map(|s| s.count).sum::<usize>(),
            fs.plans.iter().map(|p| p.count).sum::<usize>()
        );
        // Each value's count is how many cards that value's filter shows.
        for p in &fs.plans {
            let g = BoardFilter { plan: PlanFilter::Plan(p.uid.clone()), ..f.clone() };
            prop_assert_eq!(base.iter().filter(|c| filter(c, &g)).count(), p.count);
        }
        for s in &fs.strategies {
            let g = BoardFilter { strategy: Some(s.name.clone()), ..f.clone() };
            prop_assert_eq!(base.iter().filter(|c| filter(c, &g)).count(), s.count);
        }
        // The lanes partition every card in scope, an unreadable one too, and each lane's count is
        // what its lane filter shows: a folded lane's count is the cards unfolding it reads.
        let scope = cands.iter().filter(|c| filter(c, &f)).count();
        prop_assert_eq!(fs.lanes.iter().map(|l| l.count).sum::<usize>(), scope);
        for l in &fs.lanes {
            let g = BoardFilter { lane: Some(l.lane.clone()), ..f.clone() };
            prop_assert_eq!(cands.iter().filter(|c| filter(c, &g)).count(), l.count);
        }
    }

    #[test]
    fn order_is_a_permutation_that_follows_the_queue(
        keys in prop::collection::vec(key_strategy(), 0..30),
        global in any::<bool>(),
    ) {
        let by = if global { OrderBy::Global } else { OrderBy::Repo };
        let perm = order(&keys, by);
        let mut sorted = perm.clone();
        sorted.sort_unstable();
        prop_assert_eq!(sorted, (0..keys.len()).collect::<Vec<_>>());
        let pos = |k: &OrderKey| k.queue.map(|q| if global { q.global_position } else { q.repo_position });
        // Ranked cards come first, by the queue's position, never against it.
        let mut seen_unranked = false;
        let mut last: Option<usize> = None;
        for &i in &perm {
            match pos(&keys[i]) {
                Some(p) => {
                    prop_assert!(!seen_unranked, "a ranked card after an unranked one");
                    if let Some(l) = last {
                        prop_assert!(l <= p);
                    }
                    last = Some(p);
                }
                None => seen_unranked = true,
            }
        }
    }
}

/// **The card read's plan pin, and its reference.** Every placed task's card facts come from
/// `idx_items_task_graph` (V066) alone, and are exactly what the read gave with no index named:
/// claimed and unclaimed tasks, with and without a priority, a long body, a finished one.
#[test]
fn every_card_fact_is_read_from_the_task_index() {
    let db = db();
    db.write_txn("t", |c, m| {
        for i in 0..6 {
            let uid = format!("task:card-{i}");
            let mut spec = NewTask::new(uid.clone(), uid, Under::inbox_of("app"));
            spec.home = "repos/app".to_owned();
            let id = task::create(c, m, &spec)?;
            if i % 2 == 0 {
                task::set_priority(c, m, id, Some(i))?;
                claim::claim(c, m, id, "agent:x")?;
            }
            if i == 3 {
                let body = format!("A title\n\n{}", "a long body ".repeat(2_000));
                item::set_content(c, m, id, &body, None)?;
            }
            if i == 5 {
                task::set_status(c, m, id, TaskStatus::Done)?;
            }
        }
        Ok(())
    })
    .unwrap();
    let new = super::rows_sql();
    let old = new.replace(" INDEXED BY idx_items_task_graph", "");
    assert_ne!(old, new);
    let (plan, got, want) = db
        .read(move |c| {
            type Card = (
                i64,
                String,
                Option<String>,
                Option<i64>,
                String,
                Option<String>,
                Option<i64>,
                Option<String>,
                String,
            );
            let read = |sql: &str| -> rusqlite::Result<Vec<Card>> {
                c.prepare(sql)?
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                        ))
                    })?
                    .collect()
            };
            let plan: Vec<String> = c
                .prepare(&format!("EXPLAIN QUERY PLAN {new}"))?
                .query_map([], |r| r.get::<_, String>(3))?
                .collect::<rusqlite::Result<_>>()?;
            Ok((plan, read(&new)?, read(&old)?))
        })
        .unwrap();
    assert_eq!(got, want);
    assert!(got.len() >= 6, "the fixture's cards: {got:#?}");
    assert!(got.iter().any(|c| c.5.is_some()), "a claimed card");
    assert!(
        plan.first()
            .is_some_and(|l| l == "SCAN i USING COVERING INDEX idx_items_task_graph"),
        "the card read: {plan:#?}"
    );
}
