//! The work queue: what it ranks, its facts, its views, its writes and their undo, and the ordering
//! invariants by proptest.

use std::collections::{BTreeMap, HashSet};

use proptest::prelude::*;

use jkb_types::{EdgeType, ItemId, TaskStatus};

use super::order::{self, assign_keys, is_key, key_between, merge, spread};
use super::{
    accept, move_to, pin, prompt, propose, reject, show, show_all, unpin, ProposedEntry, Scope,
    StaleWhy,
};
use crate::design::{self, Author};
use crate::plan;
use crate::task::{self, NewTask, Under};
use crate::{edge, item, ns, reviews, Db, Error};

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

fn repo(r: &str) -> Scope {
    Scope::Repo(r.to_owned())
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

fn set_status(db: &Db, id: ItemId, status: TaskStatus) {
    db.write_txn("t", move |c, m| task::set_status(c, m, id, status))
        .unwrap();
}

fn view(db: &Db, scope: Scope) -> super::QueueView {
    db.read(move |c| show(c, &scope)).unwrap()
}

fn uids(v: &super::QueueView) -> Vec<String> {
    v.entries.iter().map(|e| e.uid.clone()).collect()
}

fn entries(uids: &[&str]) -> Vec<ProposedEntry> {
    uids.iter()
        .map(|u| ProposedEntry {
            uid: (*u).to_owned(),
            reason: format!("because {u}"),
        })
        .collect()
}

fn do_propose(
    db: &Db,
    scope: Scope,
    against: u64,
    order: &[&str],
) -> crate::Result<super::QueueView> {
    let e = entries(order);
    db.write_txn("t", move |c, m| propose(c, m, &scope, against, e, "claude"))
}

fn metadata(db: &Db, scope: &Scope) -> Option<String> {
    let uid = scope.uid();
    db.read(move |c| {
        Ok(
            c.query_row("SELECT metadata FROM items WHERE uid = ?1", [&uid], |r| {
                r.get(0)
            })
            .ok(),
        )
    })
    .unwrap()
}

fn changelog_len(db: &Db) -> i64 {
    db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM changelog", [], |r| r.get(0))?))
        .unwrap()
}

// -------------------------------------------------------------------------------------------------
// What is rankable, and the facts
// -------------------------------------------------------------------------------------------------

/// A plan entry carries the live sessions launched on it, though they hold nothing; another plan's
/// entry does not.
#[test]
fn a_plan_entry_carries_the_live_sessions_launched_on_it() {
    let db = db();
    let (d, launched_plan, steps) = plan_in(&db, "app", "Launched plan", 1);
    task_under(&db, "task:l-1", &steps[0]);
    let (_, quiet, steps) = plan_in(&db, "app", "Quiet plan", 1);
    task_under(&db, "task:q-1", &steps[0]);
    crate::work_state::tests::launched(
        &db,
        &d,
        "11111111-aaaa-4bbb-8ccc-000000000001",
        design::Launch::Play,
        &launched_plan,
        Some(true),
    );
    let v = view(&db, repo("app"));
    let work = |uid: &str| {
        v.entries
            .iter()
            .find(|e| e.uid == uid)
            .and_then(|e| e.plan_work.clone())
            .unwrap()
    };
    let w = work(&launched_plan);
    assert_eq!(w.sessions.len(), 1, "{w:?}");
    assert_eq!(
        w.sessions[0].session,
        "11111111-aaaa-4bbb-8ccc-000000000001"
    );
    assert_eq!(
        (w.active, w.claimed, w.waiting),
        (0, 0, 1),
        "a launch alone is no claim"
    );
    assert!(work(&quiet).sessions.is_empty());
}

#[test]
fn rankable_takes_live_plans_and_open_inbox_tasks_of_the_repo_only() {
    let db = db();
    let (_, draft, _) = plan_in(&db, "app", "Draft plan", 0);
    let (_, live, steps) = plan_in(&db, "app", "Live plan", 1);
    task_under(&db, "task:live-1", &steps[0]);
    let (_, archived, steps) = plan_in(&db, "app", "Archived plan", 1);
    let done = task_under(&db, "task:arch-1", &steps[0]);
    set_status(&db, done, TaskStatus::Done);
    let (retired_design, retired, _) = plan_in(&db, "app", "Retired plan", 0);
    db.write_txn("t", move |c, m| {
        design::retire(c, m, &retired_design).map(|_| ())
    })
    .unwrap();
    let (_, other, _) = plan_in(&db, "web", "Web plan", 0);
    inbox_task(&db, "task:inbox-open", "app");
    let closed = inbox_task(&db, "task:inbox-done", "app");
    set_status(&db, closed, TaskStatus::Cancelled);

    let all = db.read(super::rankable_all).unwrap();
    let app: Vec<&str> = all["app"].iter().map(|r| r.uid.as_str()).collect();
    assert!(
        app.contains(&draft.as_str()),
        "a draft plan is rankable: {app:?}"
    );
    assert!(app.contains(&live.as_str()));
    assert!(app.contains(&"task:inbox-open"));
    assert!(!app.contains(&archived.as_str()), "an archived plan is not");
    assert!(
        !app.contains(&retired.as_str()),
        "a retired design's plan is not"
    );
    assert!(!app.contains(&other.as_str()), "another repo's plan is not");
    assert!(
        !app.contains(&"task:inbox-done"),
        "a finished inbox task is not"
    );
    assert!(
        !app.iter().any(|u| plan::is_triage_plan_uid(u)),
        "the Open work plan itself is not: {app:?}"
    );
    assert_eq!(all["web"].len(), 1);
}

#[test]
fn a_milestone_reads_sprints_done_tasks_done_for_one_sprint_and_no_tasks_yet() {
    let db = db();
    let (_, two, two_steps) = plan_in(&db, "app", "Two", 2);
    let done = task_under(&db, "task:t1", &two_steps[0]);
    set_status(&db, done, TaskStatus::Done);
    task_under(&db, "task:t2", &two_steps[1]);
    let (_, one, one_steps) = plan_in(&db, "app", "One", 1);
    let cancelled = task_under(&db, "task:o1", &one_steps[0]);
    set_status(&db, cancelled, TaskStatus::Cancelled);
    task_under(&db, "task:o2", &one_steps[0]);
    // A subtask is not one of the sprint's tasks.
    task_under(&db, "task:o2-sub", "task:o2");
    let (_, empty, _) = plan_in(&db, "app", "Empty", 2);
    let v = view(&db, repo("app"));
    let state = |uid: &str| {
        v.entries
            .iter()
            .find(|e| e.uid == uid)
            .map(|e| e.state.clone())
            .unwrap()
    };
    assert_eq!(state(&two), "1 of 2 sprints done");
    assert_eq!(state(&one), "1 of 2 tasks done", "not \"0 of 1\"");
    assert_eq!(state(&empty), "no tasks yet");
}

#[test]
fn facts_count_steps_tasks_must_fixes_and_only_outside_dependents() {
    let db = db();
    let (_, a, a_steps) = plan_in(&db, "app", "A", 2);
    let a1 = task_under(&db, "task:a1", &a_steps[0]);
    let a2 = task_under(&db, "task:a2", &a_steps[1]);
    set_status(&db, a1, TaskStatus::Done);
    let (_, b, b_steps) = plan_in(&db, "app", "B", 1);
    let b1 = task_under(&db, "task:b1", &b_steps[0]);
    // b1 depends on a2 (outside A: counts); a2's sibling depending on it inside A would not.
    let a3 = task_under(&db, "task:a3", &a_steps[1]);
    db.write_txn("t", move |c, m| {
        edge::link(c, m, b1, a2, EdgeType::DependsOn, None)?;
        edge::link(c, m, a3, a2, EdgeType::DependsOn, None)?;
        Ok(())
    })
    .unwrap();
    // A must-fix finding found in a2, and a minor one that does not count.
    let fix = task_under(&db, "task:fix", &b_steps[0]);
    let nit = task_under(&db, "task:nit", &b_steps[0]);
    db.write_txn("t", move |c, m| {
        task::set_priority(c, m, fix, Some(1))?;
        task::set_priority(c, m, nit, Some(3))?;
        reviews::link_findings(c, m, a2, &[fix, nit])?;
        Ok(())
    })
    .unwrap();

    let all = db.read(super::rankable_all).unwrap();
    let fa = &all["app"].iter().find(|r| r.uid == a).unwrap().facts;
    assert_eq!((fa.steps_total, fa.steps_done), (2, 1));
    assert_eq!(
        (fa.tasks_total, fa.tasks_done),
        (3, 1),
        "a1 (done), a2, a3: the tasks filed directly under the sprints"
    );
    assert_eq!(fa.open, 2, "a2 and a3");
    assert_eq!(fa.unblocks, 1, "only b1, outside A");
    assert_eq!(fa.unblocks_entries, vec![b.clone()]);
    assert_eq!(fa.must_fix, 1, "the p1 finding, not the p3");
    let fb = &all["app"].iter().find(|r| r.uid == b).unwrap().facts;
    assert_eq!(fb.unblocks, 0);
    assert_eq!(fb.best_priority, Some(1));
}

/// `finished` counts a plan's done and cancelled tasks; landing one more moves one task from
/// `unfinished()` to `finished`, and makes the queue stale for exactly the reason it did before the
/// field. The ranking prompt never reads it.
#[test]
fn finished_counts_done_and_cancelled_tasks_and_changes_neither_staleness_nor_the_prompt() {
    let db = db();
    let (_, p, steps) = plan_in(&db, "app", "P", 2);
    let done = task_under(&db, "task:done", &steps[0]);
    let gone = task_under(&db, "task:gone", &steps[0]);
    let open = task_under(&db, "task:open", &steps[1]);
    task_under(&db, "task:also", &steps[1]);
    set_status(&db, done, TaskStatus::Done);
    set_status(&db, gone, TaskStatus::Cancelled);
    let facts_of = |db: &Db| {
        let all = db.read(super::rankable_all).unwrap();
        all["app"]
            .iter()
            .find(|r| r.uid == p)
            .unwrap()
            .facts
            .clone()
    };
    let before = facts_of(&db);
    assert_eq!(before.finished, 2, "the done and the cancelled task");
    assert_eq!(before.unfinished(), 2);
    let v = do_propose(&db, repo("app"), 0, &[&p]).unwrap();
    let seq = v.proposal.unwrap().seq;
    db.write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
        .unwrap();
    assert!(!view(&db, repo("app")).stale);

    set_status(&db, open, TaskStatus::Done);
    let after = facts_of(&db);
    assert_eq!(after.finished, before.finished + 1);
    assert_eq!(after.unfinished(), before.unfinished() - 1);
    let v = view(&db, repo("app"));
    let why: Vec<(String, StaleWhy)> = v
        .stale_because
        .iter()
        .map(|r| (r.uid.clone(), r.why))
        .collect();
    assert_eq!(why, [(p.clone(), StaleWhy::Changed)]);
    for f in [&before, &after] {
        let unset = super::Facts {
            finished: 0,
            ..f.clone()
        };
        assert_eq!(
            super::facts_line(f, super::EntryKind::Plan),
            super::facts_line(&unset, super::EntryKind::Plan),
            "the prompt's facts line does not read `finished`"
        );
    }
    inbox_task(&db, "task:inbox", "app");
    let all = db.read(super::rankable_all).unwrap();
    let inbox = all["app"].iter().find(|r| r.uid == "task:inbox").unwrap();
    assert_eq!(inbox.facts.finished, 0, "a task entry counts none");
}

// -------------------------------------------------------------------------------------------------
// Views and staleness
// -------------------------------------------------------------------------------------------------

#[test]
fn new_entries_are_appended_unranked_and_an_accept_clears_the_staleness() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    let (_, p2, _) = plan_in(&db, "app", "Two", 0);
    let v = view(&db, repo("app"));
    assert!(v.stale, "never ranked");
    assert!(v.entries.iter().all(|e| e.unranked));
    assert_eq!(uids(&v), vec![p1.clone(), p2.clone()], "oldest first");

    let v = do_propose(&db, repo("app"), 0, &[&p2, &p1]).unwrap();
    let seq = v.proposal.as_ref().unwrap().seq;
    assert_eq!(
        uids(&v),
        vec![p1.clone(), p2.clone()],
        "a proposal changes no order"
    );
    let v = db
        .write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
        .unwrap();
    assert_eq!(uids(&v), vec![p2.clone(), p1.clone()]);
    assert!(!v.stale, "{:?}", v.stale_because);
    assert_eq!(v.entries[0].reason, format!("because {p2}"));
    assert_eq!(v.entries[0].moved_from, None, "it was unranked: new");

    // A plan added makes it stale, naming the plan, appended unranked.
    let (_, p3, steps3) = plan_in(&db, "app", "Three", 1);
    let v = view(&db, repo("app"));
    assert!(v.stale);
    assert_eq!(v.stale_because[0].uid, p3);
    assert_eq!(v.stale_because[0].why, StaleWhy::Added);
    assert!(v.entries[2].unranked);
    let _ = steps3;
}

#[test]
fn a_task_landing_and_a_plan_archiving_make_the_queue_stale() {
    let db = db();
    let (_, p1, s1) = plan_in(&db, "app", "One", 1);
    let t1 = task_under(&db, "task:t1", &s1[0]);
    task_under(&db, "task:t1b", &s1[0]);
    let (_, p2, s2) = plan_in(&db, "app", "Two", 1);
    let t2 = task_under(&db, "task:t2", &s2[0]);
    let v = do_propose(&db, repo("app"), 0, &[&p1, &p2]).unwrap();
    let seq = v.proposal.unwrap().seq;
    db.write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
        .unwrap();
    assert!(!view(&db, repo("app")).stale);

    set_status(&db, t1, TaskStatus::Done);
    let v = view(&db, repo("app"));
    assert!(v.stale);
    assert_eq!(v.stale_because[0].uid, p1);
    assert_eq!(v.stale_because[0].why, StaleWhy::Changed);

    // Plan Two archives: dropped from the answer, named as gone.
    set_status(&db, t2, TaskStatus::Done);
    let v = view(&db, repo("app"));
    assert_eq!(uids(&v), vec![p1.clone()]);
    assert!(v
        .stale_because
        .iter()
        .any(|r| r.uid == p2 && r.why == StaleWhy::Gone));
}

#[test]
fn an_entry_whose_item_is_not_here_is_kept_as_a_stub() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    let v = do_propose(&db, repo("app"), 0, &[&p1]).unwrap();
    let seq = v.proposal.unwrap().seq;
    db.write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
        .unwrap();
    // Another machine's entry: recorded in the stored state, its item absent here.
    let scope = repo("app");
    let raw = metadata(&db, &scope).unwrap();
    let mut stored: super::Stored = serde_json::from_str(&raw).unwrap();
    stored.entries.insert(
        "plan:elsewhere".to_owned(),
        super::StoredEntry {
            key: "z".to_owned(),
            repo: "app".to_owned(),
            title: "Their plan".to_owned(),
            state: "2 of 3 steps done".to_owned(),
            ..super::StoredEntry::default()
        },
    );
    let qid = id(&db, &scope.uid());
    db.write_txn("t", move |c, m| {
        item::set_metadata(c, m, qid, &serde_json::to_value(&stored).unwrap())
    })
    .unwrap();
    let v = view(&db, repo("app"));
    let stub = v
        .entries
        .iter()
        .find(|e| e.uid == "plan:elsewhere")
        .unwrap();
    assert!(!stub.here);
    assert_eq!(stub.title, "Their plan");
    assert_eq!(stub.state, "2 of 3 steps done");
    assert!(stub.facts.is_none());
    // A write keeps it.
    let v = db
        .write_txn("t", move |c, m| pin(c, m, &repo("app"), &p1, v.seq))
        .unwrap();
    assert!(v.entries.iter().any(|e| e.uid == "plan:elsewhere"));
}

// -------------------------------------------------------------------------------------------------
// Writes, refusals and undo
// -------------------------------------------------------------------------------------------------

#[test]
fn propose_accept_then_undo_restores_the_previous_metadata_exactly() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    let (_, p2, _) = plan_in(&db, "app", "Two", 0);
    let v = do_propose(&db, repo("app"), 0, &[&p2, &p1]).unwrap();
    let before = metadata(&db, &repo("app")).unwrap();
    let rows = changelog_len(&db);
    let seq = v.proposal.unwrap().seq;
    db.write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
        .unwrap();
    assert_eq!(changelog_len(&db), rows + 1, "one items update per write");
    db.write_txn("t", |c, m| crate::undo::undo_last(c, m).map(|_| ()))
        .unwrap();
    assert_eq!(metadata(&db, &repo("app")).unwrap(), before);
}

#[test]
fn a_superseded_accept_is_stale_and_writes_nothing() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    let (_, p2, _) = plan_in(&db, "app", "Two", 0);
    let first = do_propose(&db, repo("app"), 0, &[&p2, &p1]).unwrap();
    let old = first.proposal.unwrap().seq;
    do_propose(&db, repo("app"), first.seq, &[&p1, &p2]).unwrap();
    let before = metadata(&db, &repo("app"));
    let rows = changelog_len(&db);
    let e = db
        .write_txn("t", move |c, m| accept(c, m, &repo("app"), old))
        .unwrap_err();
    assert!(matches!(e, Error::Stale(_)), "{e:?}");
    assert_eq!(metadata(&db, &repo("app")), before);
    assert_eq!(changelog_len(&db), rows);
    // Reject likewise names the proposal it read.
    let e = db
        .write_txn("t", move |c, m| reject(c, m, &repo("app"), old))
        .unwrap_err();
    assert!(matches!(e, Error::Stale(_)), "{e:?}");
}

#[test]
fn a_pin_or_move_against_the_wrong_version_is_stale() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    let e = db
        .write_txn("t", {
            let p1 = p1.clone();
            move |c, m| pin(c, m, &repo("app"), &p1, 7)
        })
        .unwrap_err();
    assert!(matches!(e, Error::Stale(_)), "{e:?}");
    let e = db
        .write_txn("t", move |c, m| move_to(c, m, &repo("app"), &p1, 0, 7))
        .unwrap_err();
    assert!(matches!(e, Error::Stale(_)), "{e:?}");
    assert_eq!(metadata(&db, &repo("app")), None, "nothing was created");
}

#[test]
fn a_proposal_naming_a_stranger_a_duplicate_or_leaving_out_a_pin_is_refused() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    let (_, p2, _) = plan_in(&db, "app", "Two", 0);
    let (_, web, _) = plan_in(&db, "web", "Web", 0);
    for bad in [
        vec![p1.as_str(), web.as_str()],
        vec![p1.as_str(), p1.as_str()],
    ] {
        let e = do_propose(&db, repo("app"), 0, &bad).unwrap_err();
        assert!(
            matches!(e, Error::Types(jkb_types::Error::Validation(_))),
            "{e:?}"
        );
    }
    let v = db
        .write_txn("t", {
            let p2 = p2.clone();
            move |c, m| pin(c, m, &repo("app"), &p2, 0)
        })
        .unwrap();
    let e = do_propose(&db, repo("app"), v.seq, &[&p1]).unwrap_err();
    assert!(e.to_string().contains("pinned"), "{e}");
    // Against an older version: stale.
    let e = do_propose(&db, repo("app"), 0, &[&p1, &p2]).unwrap_err();
    assert!(matches!(e, Error::Stale(_)), "{e:?}");
}

#[test]
fn a_move_pins_and_survives_the_next_accept_until_unpinned() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    let (_, p2, _) = plan_in(&db, "app", "Two", 0);
    let (_, p3, _) = plan_in(&db, "app", "Three", 0);
    let v = do_propose(&db, repo("app"), 0, &[&p1, &p2, &p3]).unwrap();
    let seq = v.proposal.unwrap().seq;
    let v = db
        .write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
        .unwrap();
    let rows = changelog_len(&db);
    let v = db
        .write_txn("t", {
            let p3 = p3.clone();
            move |c, m| move_to(c, m, &repo("app"), &p3, 0, v.seq)
        })
        .unwrap();
    assert_eq!(changelog_len(&db), rows + 1);
    assert_eq!(uids(&v), vec![p3.clone(), p1.clone(), p2.clone()]);
    assert!(v.entries[0].pinned);
    assert_eq!(v.entries[0].moved_from, Some(2));
    // Claude proposes p3 last; the pin holds it first.
    let v = do_propose(&db, repo("app"), v.seq, &[&p2, &p1, &p3]).unwrap();
    let seq = v.proposal.as_ref().unwrap().seq;
    let row = &v.proposal.as_ref().unwrap().entries[0];
    assert_eq!((row.uid.as_str(), row.pinned), (p3.as_str(), true));
    let v = db
        .write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
        .unwrap();
    assert_eq!(uids(&v), vec![p3.clone(), p2.clone(), p1.clone()]);
    // Unpinned, the next accept may move it.
    let v = db
        .write_txn("t", {
            let p3 = p3.clone();
            move |c, m| unpin(c, m, &repo("app"), &p3, v.seq)
        })
        .unwrap();
    assert!(!v.entries[0].pinned);
    let v = do_propose(&db, repo("app"), v.seq, &[&p2, &p1, &p3]).unwrap();
    let seq = v.proposal.unwrap().seq;
    let v = db
        .write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
        .unwrap();
    assert_eq!(uids(&v), vec![p2, p1, p3]);
}

#[test]
fn a_move_rewrites_only_the_moved_entrys_key() {
    let db = db();
    let ps: Vec<String> = (0..4)
        .map(|i| plan_in(&db, "app", &format!("P{i}"), 0).1)
        .collect();
    let order: Vec<&str> = ps.iter().map(String::as_str).collect();
    let v = do_propose(&db, repo("app"), 0, &order).unwrap();
    let seq = v.proposal.unwrap().seq;
    let v = db
        .write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
        .unwrap();
    let keys = |db: &Db| -> BTreeMap<String, String> {
        let s: super::Stored = serde_json::from_str(&metadata(db, &repo("app")).unwrap()).unwrap();
        s.entries.into_iter().map(|(u, e)| (u, e.key)).collect()
    };
    let before = keys(&db);
    let moved = ps[3].clone();
    db.write_txn("t", move |c, m| {
        move_to(c, m, &repo("app"), &moved, 1, v.seq)
    })
    .unwrap();
    let after = keys(&db);
    for p in &ps[..3] {
        assert_eq!(before[p], after[p], "{p} kept its key");
    }
    assert_ne!(before[&ps[3]], after[&ps[3]]);
}

// -------------------------------------------------------------------------------------------------
// The global queue
// -------------------------------------------------------------------------------------------------

#[test]
fn the_global_queue_interleaves_and_refuses_a_move_that_reorders_one_repo() {
    let db = db();
    let (_, a1, _) = plan_in(&db, "app", "A1", 0);
    let (_, a2, _) = plan_in(&db, "app", "A2", 0);
    let (_, w1, _) = plan_in(&db, "web", "W1", 0);
    for (r, order) in [
        ("app", vec![a1.as_str(), a2.as_str()]),
        ("web", vec![w1.as_str()]),
    ] {
        let v = do_propose(&db, repo(r), 0, &order).unwrap();
        let seq = v.proposal.unwrap().seq;
        let scope = repo(r);
        db.write_txn("t", move |c, m| accept(c, m, &scope, seq))
            .unwrap();
    }
    let g = view(&db, Scope::Global);
    assert_eq!(g.entries.len(), 3);
    // Propose W1 first: allowed (app keeps its order).
    let g = do_propose(&db, Scope::Global, g.seq, &[&w1, &a1, &a2]).unwrap();
    let seq = g.proposal.unwrap().seq;
    let g = db
        .write_txn("t", move |c, m| accept(c, m, &Scope::Global, seq))
        .unwrap();
    assert_eq!(uids(&g), vec![w1.clone(), a1.clone(), a2.clone()]);
    assert!(!g.stale, "{:?}", g.stale_because);
    // Proposing a2 before a1 is refused, naming app's queue.
    let e = do_propose(&db, Scope::Global, g.seq, &[&a2, &a1, &w1]).unwrap_err();
    assert!(e.to_string().contains("queue:app"), "{e}");
    // So is moving a2 above a1.
    let e = db
        .write_txn("t", {
            let a2 = a2.clone();
            move |c, m| move_to(c, m, &Scope::Global, &a2, 0, g.seq)
        })
        .unwrap_err();
    assert!(e.to_string().contains("queue:app"), "{e}");
    // Moving w1 between them is fine.
    let g = db
        .write_txn("t", {
            let w1 = w1.clone();
            move |c, m| move_to(c, m, &Scope::Global, &w1, 1, g.seq)
        })
        .unwrap();
    assert_eq!(uids(&g), vec![a1.clone(), w1.clone(), a2.clone()]);

    // Reordering app's own queue flows into the global view, keeping the interleaving.
    let v = view(&db, repo("app"));
    let v = db
        .write_txn("t", {
            let a2 = a2.clone();
            move |c, m| move_to(c, m, &repo("app"), &a2, 0, v.seq)
        })
        .unwrap();
    assert_eq!(uids(&v), vec![a2.clone(), a1.clone()]);
    let g = view(&db, Scope::Global);
    assert_eq!(uids(&g), vec![a2.clone(), w1, a1.clone()]);
    assert!(
        g.stale,
        "a repo's reorder marks the global queue out of date"
    );
    assert!(g.stale_because.iter().all(|r| r.why == StaleWhy::Reordered));

    let all = db.read(show_all).unwrap();
    assert_eq!(all.queues.len(), 2);
    assert_eq!(all.global.entries.len(), 3);
}

#[test]
fn the_prompt_names_every_entry_its_facts_the_pins_and_the_command() {
    let db = db();
    let (_, p1, s1) = plan_in(&db, "app", "One", 1);
    task_under(&db, "task:x", &s1[0]);
    let (_, p2, _) = plan_in(&db, "app", "Two", 0);
    let v = db
        .write_txn("t", {
            let p2 = p2.clone();
            move |c, m| pin(c, m, &repo("app"), &p2, 0)
        })
        .unwrap();
    let text = db.read(|c| prompt(c, &repo("app"))).unwrap();
    for uid in [&p1, &p2] {
        assert!(text.contains(uid.as_str()), "{text}");
    }
    assert!(text.contains("sprints 0/1 done"), "{text}");
    assert!(text.contains("1 open"), "{text}");
    assert!(
        text.contains(&format!("{p2} at 2")) || text.contains(&format!("{p2} at 1")),
        "{text}"
    );
    assert!(
        text.contains(&format!("jkb queue propose --repo app --against {}", v.seq)),
        "{text}"
    );
}

#[test]
fn a_scope_names_exactly_one_queue() {
    assert!(Scope::of(None, false).is_err());
    assert!(Scope::of(Some("app"), true).is_err());
    assert!(Scope::of(Some("a/b"), false).is_err());
    assert!(Scope::of(Some("*"), false).is_err());
    assert_eq!(Scope::of(None, true).unwrap().uid(), "queue:*");
    assert_eq!(Scope::of(Some("app"), false).unwrap().uid(), "queue:app");
}

// -------------------------------------------------------------------------------------------------
// The pure rules
// -------------------------------------------------------------------------------------------------

#[test]
fn keys_between_the_ends_and_spread_are_well_formed_and_ascending() {
    assert_eq!(key_between(None, None).as_deref(), Some("V"));
    assert_eq!(key_between(Some("V"), Some("V")), None);
    assert_eq!(key_between(Some("W"), Some("V")), None);
    assert_eq!(
        key_between(Some("V0"), None),
        None,
        "a trailing zero is no key"
    );
    let s = spread(500);
    assert!(s.iter().all(|k| is_key(k)));
    assert!(s.windows(2).all(|w| w[0] < w[1]));
    let mut keys = vec![Some("V".to_owned()), None, None, Some("W".to_owned())];
    assign_keys(&mut keys, 2);
    let k: Vec<String> = keys.into_iter().flatten().collect();
    assert_eq!(k.len(), 4);
    assert!(k.windows(2).all(|w| w[0] < w[1]), "{k:?}");
    // No room between equal keys: everything is respread, in order.
    let mut keys = vec![Some("V".to_owned()), None, Some("V".to_owned())];
    assign_keys(&mut keys, 1);
    let k: Vec<String> = keys.into_iter().flatten().collect();
    assert!(k.windows(2).all(|w| w[0] < w[1]), "{k:?}");
}

#[test]
fn merge_keeps_pins_fills_the_proposal_and_appends_what_it_left_out() {
    let cur: Vec<(String, bool)> = ["a", "b", "c", "d", "e"]
        .iter()
        .enumerate()
        .map(|(i, u)| ((*u).to_owned(), i == 1))
        .collect();
    let out = merge(&cur, &["e".to_owned(), "a".to_owned()]);
    let names: Vec<&str> = out.iter().map(|&i| cur[i].0.as_str()).collect();
    assert_eq!(names, vec!["e", "b", "a", "c", "d"]);
}

fn key_strategy() -> impl Strategy<Value = String> {
    "[0-9A-Za-z]{0,5}[1-9A-Za-z]"
}

/// Repo orders (each a shuffle of its own uids), and the stored global entries: some of the listed
/// uids, and one no repo lists, each with a distinct key and a random pin.
type World = (BTreeMap<String, Vec<String>>, Vec<order::GlobalEntry>);

fn world_strategy() -> impl Strategy<Value = World> {
    prop::collection::vec(0usize..6, 1..4)
        .prop_flat_map(|sizes| {
            sizes
                .iter()
                .enumerate()
                .map(|(r, n)| {
                    Just((0..*n).map(|i| format!("r{r}-{i}")).collect::<Vec<_>>()).prop_shuffle()
                })
                .collect::<Vec<_>>()
        })
        .prop_flat_map(|orders| {
            let repos: BTreeMap<String, Vec<String>> = orders
                .into_iter()
                .enumerate()
                .map(|(r, o)| (format!("r{r}"), o))
                .collect();
            let n = repos.values().map(Vec::len).sum::<usize>() + 1;
            (
                Just(repos),
                prop::collection::vec((any::<bool>(), any::<bool>(), 0u32..1000), n),
            )
        })
        .prop_map(|(repos, picks)| {
            let pool: Vec<String> = repos
                .values()
                .flatten()
                .cloned()
                .chain(std::iter::once("gone".to_owned()))
                .collect();
            let mut chosen: Vec<(u32, usize, bool)> = picks
                .iter()
                .enumerate()
                .filter(|(_, (stored, _, _))| *stored)
                .map(|(i, (_, pinned, rank))| (*rank, i, *pinned))
                .collect();
            chosen.sort_unstable();
            let keys = spread(chosen.len());
            let stored = chosen
                .into_iter()
                .zip(keys)
                .map(|((_, i, pinned), key)| order::GlobalEntry {
                    uid: pool[i].clone(),
                    key,
                    pinned,
                })
                .collect();
            (repos, stored)
        })
}

/// Whether every pin of repo `repo` has a key above the pins its repo ranks before it: no pin of
/// that repo can be moved by another.
fn pins_in_key_order(world: &World, repo: &str) -> bool {
    let (repos, stored) = world;
    let keys: Vec<&str> = repos[repo]
        .iter()
        .filter_map(|u| stored.iter().find(|e| &e.uid == u && e.pinned))
        .map(|e| e.key.as_str())
        .collect();
    keys.windows(2).all(|w| w[0] < w[1])
}

proptest! {
    #[test]
    fn a_key_between_two_keys_is_strictly_between(a in key_strategy(), b in key_strategy()) {
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        prop_assume!(lo != hi);
        let k = key_between(Some(&lo), Some(&hi)).unwrap();
        prop_assert!(is_key(&k));
        prop_assert!(lo < k && k < hi, "{lo} < {k} < {hi}");
        let after = key_between(Some(&hi), None).unwrap();
        prop_assert!(is_key(&after) && hi < after);
        let before = key_between(None, Some(&lo)).unwrap();
        prop_assert!(is_key(&before) && before < lo);
    }

    /// For any order, pin set and proposal over the same entries, the merge is a permutation of
    /// them and every pinned entry is where it was.
    #[test]
    fn merge_is_a_permutation_with_every_pin_in_place(
        pins in prop::collection::vec(any::<bool>(), 0..12),
        picks in prop::collection::vec(0usize..14, 0..20),
    ) {
        let cur: Vec<(String, bool)> = pins.iter().enumerate().map(|(i, p)| (format!("e{i}"), *p)).collect();
        let proposal: Vec<String> = picks.iter().map(|i| format!("e{i}")).collect();
        let out = merge(&cur, &proposal);
        let mut sorted = out.clone();
        sorted.sort_unstable();
        prop_assert_eq!(sorted, (0..cur.len()).collect::<Vec<_>>());
        for (i, (_, pinned)) in cur.iter().enumerate() {
            if *pinned {
                prop_assert_eq!(out[i], i);
            }
        }
    }

    /// The global order lists every entry of every repo exactly once; restricted to any repo it is
    /// that repo's order; two pinned entries of different repos, neither moved by a pin of its own
    /// repo, keep their key order; and deriving it again from the keys a write stores
    /// (`materialize`) gives the same order.
    #[test]
    fn the_global_order_keeps_repo_orders_and_pins_and_is_a_fixpoint(world in world_strategy()) {
        let (repos, stored) = &world;
        let out = order::global_order(stored, repos);
        let all: Vec<&String> = out.iter().map(|(u, _)| u).collect();
        let unique: HashSet<&String> = all.iter().copied().collect();
        prop_assert_eq!(unique.len(), all.len());
        prop_assert_eq!(all.len(), repos.values().map(Vec::len).sum::<usize>());
        for (r, o) in repos {
            let mine: Vec<String> = out.iter().filter(|(_, rr)| rr == r).map(|(u, _)| u.clone()).collect();
            prop_assert_eq!(&mine, o);
        }
        prop_assert!(order::breaks_repo_order(&out, repos).is_none());

        let at = |uid: &str| out.iter().position(|(u, _)| u == uid).unwrap();
        let repo_of = |uid: &str| out.iter().find(|(u, _)| u == uid).map(|(_, r)| r.clone()).unwrap();
        let pins: Vec<&order::GlobalEntry> = stored
            .iter()
            .filter(|e| e.pinned && repos.values().any(|o| o.contains(&e.uid)))
            .collect();
        for p in &pins {
            for q in &pins {
                let (rp, rq) = (repo_of(&p.uid), repo_of(&q.uid));
                if rp != rq && p.key < q.key && pins_in_key_order(&world, &rp) && pins_in_key_order(&world, &rq) {
                    prop_assert!(at(&p.uid) < at(&q.uid), "{} before {}: {out:?}", p.uid, q.uid);
                }
            }
        }

        let existing: Vec<Option<String>> = out
            .iter()
            .map(|(u, _)| stored.iter().find(|e| &e.uid == u).map(|e| e.key.clone()))
            .collect();
        let keys = order::materialize(&existing);
        prop_assert!(keys.windows(2).all(|w| w[0] < w[1]), "{keys:?}");
        let again: Vec<order::GlobalEntry> = out
            .iter()
            .zip(keys)
            .map(|((u, _), key)| order::GlobalEntry {
                uid: u.clone(),
                key,
                pinned: stored.iter().any(|e| &e.uid == u && e.pinned),
            })
            .collect();
        prop_assert_eq!(order::global_order(&again, repos), out);
    }

    /// The order accept stores: a merge with the pins in place, given spread keys and passed through
    /// the global order, keeps every repo's order.
    #[test]
    fn a_merged_global_order_keeps_every_repos_order(
        world in world_strategy(),
        pins in prop::collection::vec(any::<bool>(), 0..20),
        shuffle in Just(()).prop_perturb(|(), mut rng| rng.next_u64()),
    ) {
        let (repos, _) = &world;
        let flat: Vec<(String, String)> = repos.iter().flat_map(|(r, o)| o.iter().map(move |u| (u.clone(), r.clone()))).collect();
        let cur: Vec<(String, bool)> = flat.iter().enumerate().map(|(i, (u, _))| (u.clone(), pins.get(i).copied().unwrap_or(false))).collect();
        let mut proposal: Vec<String> = flat.iter().map(|(u, _)| u.clone()).collect();
        let n = proposal.len();
        if n > 1 {
            let mut s = shuffle;
            for i in (1..n).rev() {
                s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                proposal.swap(i, usize::try_from(s % (i as u64 + 1)).unwrap_or(0));
            }
        }
        let perm = merge(&cur, &proposal);
        let stored: Vec<order::GlobalEntry> = perm
            .iter()
            .zip(spread(perm.len()))
            .map(|(&i, key)| order::GlobalEntry { uid: cur[i].0.clone(), key, pinned: cur[i].1 })
            .collect();
        let out = order::global_order(&stored, repos);
        for (r, o) in repos {
            let mine: Vec<String> = out.iter().filter(|(_, rr)| rr == r).map(|(u, _)| u.clone()).collect();
            prop_assert_eq!(&mine, o);
        }
        prop_assert_eq!(out.len(), flat.len());
    }
}

fn accept_now(db: &Db, scope: Scope, order: &[&str]) -> super::QueueView {
    let v = view(db, scope.clone());
    let v = do_propose(db, scope.clone(), v.seq, order).unwrap();
    let seq = v.proposal.unwrap().seq;
    db.write_txn("t", move |c, m| accept(c, m, &scope, seq))
        .unwrap()
}

/// A global move past entries with no global position yet moves, and reads back moved: every
/// global write stores the whole interleaving it read.
#[test]
fn a_global_move_past_unpositioned_entries_reads_back_moved() {
    let db = db();
    let (_, a1, _) = plan_in(&db, "app", "A1", 0);
    let (_, a2, _) = plan_in(&db, "app", "A2", 0);
    let (_, w1, _) = plan_in(&db, "web", "W1", 0);
    let g = view(&db, Scope::Global);
    assert_eq!(uids(&g), vec![a1.clone(), a2.clone(), w1.clone()]);
    let moved = db
        .write_txn("t", {
            let w1 = w1.clone();
            move |c, m| move_to(c, m, &Scope::Global, &w1, 1, g.seq)
        })
        .unwrap();
    assert_eq!(uids(&moved), vec![a1.clone(), w1.clone(), a2.clone()]);
    assert_eq!(
        uids(&view(&db, Scope::Global)),
        vec![a1.clone(), w1.clone(), a2.clone()]
    );

    // After a global accept, an entry a repo adds has no global position; a move past it holds too.
    accept_now(&db, Scope::Global, &[&a1, &w1, &a2]);
    let (_, a3, _) = plan_in(&db, "app", "A3", 0);
    let (_, w2, _) = plan_in(&db, "web", "W2", 0);
    let g = view(&db, Scope::Global);
    assert_eq!(
        uids(&g),
        vec![a1.clone(), w1.clone(), w2.clone(), a2.clone(), a3.clone()]
    );
    let g = db
        .write_txn("t", {
            let w2 = w2.clone();
            move |c, m| move_to(c, m, &Scope::Global, &w2, 4, g.seq)
        })
        .unwrap();
    assert_eq!(uids(&g), vec![a1, w1, a2, a3, w2]);
    assert_eq!(uids(&view(&db, Scope::Global)), uids(&g));
}

/// Only a global accept clears a repo's reorder from the global queue's staleness: a proposal and
/// its rejection, or a pin, rewrite the stored slots but leave it stale.
#[test]
fn only_a_global_accept_clears_a_reorder() {
    let db = db();
    let (_, a1, _) = plan_in(&db, "app", "A1", 0);
    let (_, a2, _) = plan_in(&db, "app", "A2", 0);
    let (_, w1, _) = plan_in(&db, "web", "W1", 0);
    accept_now(&db, repo("app"), &[&a1, &a2]);
    accept_now(&db, repo("web"), &[&w1]);
    let g = accept_now(&db, Scope::Global, &[&a1, &w1, &a2]);
    assert!(!g.stale, "{:?}", g.stale_because);
    let v = view(&db, repo("app"));
    db.write_txn("t", {
        let a2 = a2.clone();
        move |c, m| move_to(c, m, &repo("app"), &a2, 0, v.seq)
    })
    .unwrap();
    let reordered =
        |g: &super::QueueView| g.stale_because.iter().any(|r| r.why == StaleWhy::Reordered);
    let g = view(&db, Scope::Global);
    assert!(reordered(&g), "{:?}", g.stale_because);
    let g = do_propose(&db, Scope::Global, g.seq, &[&a2, &w1, &a1]).unwrap();
    let seq = g.proposal.as_ref().unwrap().seq;
    let g = db
        .write_txn("t", move |c, m| reject(c, m, &Scope::Global, seq))
        .unwrap();
    assert!(
        reordered(&g),
        "a reject keeps it stale: {:?}",
        g.stale_because
    );
    let g = db
        .write_txn("t", {
            let w1 = w1.clone();
            move |c, m| pin(c, m, &Scope::Global, &w1, g.seq)
        })
        .unwrap();
    assert!(reordered(&g), "a pin keeps it stale: {:?}", g.stale_because);
    let g = accept_now(&db, Scope::Global, &[&a2, &w1, &a1]);
    assert!(!g.stale, "{:?}", g.stale_because);
}

/// An entry that another repo now ranks leaves its old repo's queue rather than staying there as a
/// stub, so the global queue lists it once.
#[test]
fn an_entry_moved_to_another_repo_leaves_the_old_repos_queue() {
    let db = db();
    let t = inbox_task(&db, "task:wanders", "app");
    inbox_task(&db, "task:stays", "web");
    accept_now(&db, repo("app"), &["task:wanders"]);
    let web_inbox = id(&db, &plan::triage_step_uid("web"));
    db.write_txn("t", move |c, m| {
        task::move_under(c, m, t, web_inbox, &task::OverCap::Refuse).map(|_| ())
    })
    .unwrap();
    let app = view(&db, repo("app"));
    assert!(app.entries.is_empty(), "{:?}", uids(&app));
    assert!(app
        .stale_because
        .iter()
        .any(|r| r.uid == "task:wanders" && r.why == StaleWhy::Gone));
    let all = uids(&view(&db, Scope::Global));
    assert_eq!(
        all.iter().filter(|u| *u == "task:wanders").count(),
        1,
        "{all:?}"
    );
}

/// An item deleted here is dropped, not kept as another machine's stub.
#[test]
fn a_deleted_item_is_dropped_not_kept_as_a_stub() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    let (_, p2, _) = plan_in(&db, "app", "Two", 0);
    accept_now(&db, repo("app"), &[&p1, &p2]);
    let gone = id(&db, &p2);
    db.write_txn("t", move |c, m| item::remove(c, m, gone, true).map(|_| ()))
        .unwrap();
    let v = view(&db, repo("app"));
    assert_eq!(uids(&v), vec![p1]);
    assert!(v
        .stale_because
        .iter()
        .any(|r| r.uid == p2 && r.why == StaleWhy::Gone));
}

/// The entry `uid` of `v`.
fn entry_of<'a>(v: &'a super::QueueView, uid: &str) -> &'a super::ViewEntry {
    v.entries
        .iter()
        .find(|e| e.uid == uid)
        .unwrap_or_else(|| panic!("{uid} is not listed: {:?}", uids(v)))
}

/// `uid` reads as nobody has placed it: marked new, and named as added.
fn assert_new(v: &super::QueueView, uid: &str, after: &str) {
    assert!(
        entry_of(v, uid).unranked,
        "after {after}, {uid} is still new"
    );
    assert!(
        v.stale_because
            .iter()
            .any(|r| r.uid == uid && r.why == StaleWhy::Added),
        "after {after}, {uid} is still listed as added: {:?}",
        v.stale_because
    );
}

/// In a repo's queue, a proposal, a rejection, and a pin that gives a new entry a position all leave
/// it new; the next accept gives it no previous position. Holding a position key is not being ranked.
#[test]
fn a_repo_write_that_positions_a_new_entry_leaves_it_new() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    accept_now(&db, repo("app"), &[&p1]);
    let (_, p2, _) = plan_in(&db, "app", "Two", 0);
    let (_, p3, _) = plan_in(&db, "app", "Three", 0);
    let v = view(&db, repo("app"));
    assert_new(&v, &p2, "nothing");

    let v = do_propose(&db, repo("app"), v.seq, &[&p3, &p2, &p1]).unwrap();
    assert_new(&v, &p2, "a proposal");
    let seq = v.proposal.as_ref().unwrap().seq;
    let v = db
        .write_txn("t", move |c, m| reject(c, m, &repo("app"), seq))
        .unwrap();
    assert_new(&v, &p2, "a rejection");
    // Pinning p3 positions every entry up to it, p2 among them.
    let v = db
        .write_txn("t", {
            let p3 = p3.clone();
            move |c, m| pin(c, m, &repo("app"), &p3, v.seq)
        })
        .unwrap();
    assert_new(&v, &p2, "a pin past it");
    assert!(!entry_of(&v, &p3).unranked, "the pinned entry is placed");
    // A move past it, likewise.
    let v = db
        .write_txn("t", {
            let p3 = p3.clone();
            move |c, m| move_to(c, m, &repo("app"), &p3, 0, v.seq)
        })
        .unwrap();
    assert_new(&v, &p2, "a move past it");

    let v = accept_now(&db, repo("app"), &[&p3, &p2, &p1]);
    assert_eq!(entry_of(&v, &p2).moved_from, None, "new: it had no place");
    assert!(entry_of(&v, &p1).moved_from.is_some());
    assert!(!v.stale, "{:?}", v.stale_because);
}

/// In the global queue, where every write positions the whole interleaving, a proposal, a rejection
/// and a move past a new entry all leave it new; the next accept gives it no previous position.
#[test]
fn a_global_write_that_positions_a_new_entry_leaves_it_new() {
    let db = db();
    let (_, a1, _) = plan_in(&db, "app", "A1", 0);
    let (_, w1, _) = plan_in(&db, "web", "W1", 0);
    accept_now(&db, Scope::Global, &[&w1, &a1]);
    let (_, a2, _) = plan_in(&db, "app", "A2", 0);
    let (_, w2, _) = plan_in(&db, "web", "W2", 0);
    let g = view(&db, Scope::Global);
    assert_new(&g, &a2, "nothing");

    let g = do_propose(&db, Scope::Global, g.seq, &[&w1, &w2, &a1, &a2]).unwrap();
    assert_new(&g, &a2, "a proposal");
    let seq = g.proposal.as_ref().unwrap().seq;
    let g = db
        .write_txn("t", move |c, m| reject(c, m, &Scope::Global, seq))
        .unwrap();
    assert_new(&g, &a2, "a rejection");
    assert_new(&g, &w2, "a rejection");
    let g = db
        .write_txn("t", {
            let w2 = w2.clone();
            move |c, m| move_to(c, m, &Scope::Global, &w2, 3, g.seq)
        })
        .unwrap();
    assert_new(&g, &a2, "a move past it");
    assert!(!entry_of(&g, &w2).unranked, "the moved entry is placed");
    // Read back: the move held (round 1) and a2 is still new.
    let g = view(&db, Scope::Global);
    assert_eq!(uids(&g)[3], w2);
    assert_new(&g, &a2, "a re-read");

    let g = accept_now(&db, Scope::Global, &[&w1, &a1, &a2, &w2]);
    assert_eq!(entry_of(&g, &a2).moved_from, None, "new: it had no place");
    assert!(entry_of(&g, &a1).moved_from.is_some());
    assert!(!g.stale, "{:?}", g.stale_because);
}

/// The stored keys of `scope`'s queue, by uid.
fn stored_keys(db: &Db, scope: &Scope) -> BTreeMap<String, String> {
    let s: super::Stored = serde_json::from_str(&metadata(db, scope).unwrap()).unwrap();
    s.entries.into_iter().map(|(u, e)| (u, e.key)).collect()
}

fn pin_now(db: &Db, scope: Scope, uid: &str) -> super::QueueView {
    let v = view(db, scope.clone());
    let uid = uid.to_owned();
    db.write_txn("t", move |c, m| pin(c, m, &scope, &uid, v.seq))
        .unwrap()
}

fn move_now(db: &Db, scope: Scope, uid: &str, to: usize) -> super::QueueView {
    let v = view(db, scope.clone());
    let uid = uid.to_owned();
    db.write_txn("t", move |c, m| move_to(c, m, &scope, &uid, to, v.seq))
        .unwrap()
}

/// Round 1's twin in a repo's queue: a move past entries never stored reads back moved.
#[test]
fn a_repo_move_past_unpositioned_entries_reads_back_moved() {
    let db = db();
    let (_, p1, _) = plan_in(&db, "app", "One", 0);
    let (_, p2, _) = plan_in(&db, "app", "Two", 0);
    let (_, p3, _) = plan_in(&db, "app", "Three", 0);
    let moved = move_now(&db, repo("app"), &p3, 1);
    assert_eq!(uids(&moved), vec![p1.clone(), p3.clone(), p2.clone()]);
    assert_eq!(uids(&view(&db, repo("app"))), vec![p1, p3, p2]);
}

/// Round 3: new work a repo ranks ahead of a globally pinned entry goes just before it, takes no
/// pin, reads new, and the pin stays on the entry the operator pinned.
#[test]
fn a_new_entry_ranked_ahead_of_a_global_pin_goes_just_before_it() {
    let db = db();
    let (_, a1, _) = plan_in(&db, "app", "A1", 0);
    let (_, w1, _) = plan_in(&db, "web", "W1", 0);
    accept_now(&db, repo("app"), &[&a1]);
    accept_now(&db, Scope::Global, &[&a1, &w1]);
    let g = pin_now(&db, Scope::Global, &a1);
    let a1_moved = entry_of(&g, &a1).moved_from;
    let (_, a0, _) = plan_in(&db, "app", "A0", 0);
    accept_now(&db, repo("app"), &[&a0, &a1]);

    let g = view(&db, Scope::Global);
    assert_eq!(uids(&g), vec![a0.clone(), a1.clone(), w1.clone()]);
    let e0 = entry_of(&g, &a0);
    assert!(!e0.pinned, "the pin is a1's, not its place's");
    assert!(e0.unranked);
    assert_eq!(e0.moved_from, None);
    assert!(g.stale);
    assert!(g
        .stale_because
        .iter()
        .any(|r| r.uid == a0 && r.why == StaleWhy::Added));
    let e1 = entry_of(&g, &a1);
    assert!(e1.pinned);
    assert_eq!(e1.moved_from, a1_moved, "a1 keeps its own moved_from");

    let g = accept_now(&db, Scope::Global, &[&a0, &a1, &w1]);
    assert_eq!(entry_of(&g, &a0).moved_from, None, "a0 was new");
    assert!(entry_of(&g, &a1).pinned);
}

/// From global [a1, w1, a2] with `pins`, app reorders to [a2, a1]: the global order it reads, and
/// which entries are pinned.
fn reorder_under_pins(pins: &[&str]) -> (Vec<String>, Vec<String>, BTreeMap<&'static str, String>) {
    let db = db();
    let (_, a1, _) = plan_in(&db, "app", "A1", 0);
    let (_, a2, _) = plan_in(&db, "app", "A2", 0);
    let (_, w1, _) = plan_in(&db, "web", "W1", 0);
    let names: BTreeMap<&'static str, String> =
        [("a1", a1.clone()), ("a2", a2.clone()), ("w1", w1.clone())].into();
    accept_now(&db, repo("app"), &[&a1, &a2]);
    let g = accept_now(&db, Scope::Global, &[&a1, &w1, &a2]);
    assert_eq!(uids(&g), vec![a1.clone(), w1.clone(), a2.clone()]);
    for p in pins {
        pin_now(&db, Scope::Global, &names[p]);
    }
    move_now(&db, repo("app"), &a2, 0);
    let g = view(&db, Scope::Global);
    for uid in [&a1, &a2] {
        assert!(
            g.stale_because
                .iter()
                .any(|r| &r.uid == uid && r.why == StaleWhy::Reordered),
            "{uid} is reordered: {:?}",
            g.stale_because
        );
    }
    let pinned = g
        .entries
        .iter()
        .filter(|e| e.pinned)
        .map(|e| e.uid.clone())
        .collect();
    (uids(&g), pinned, names)
}

/// A repo reorder moves a globally pinned entry only as far as its repo's order forces, and the
/// unpinned entries keep the repo's turns.
#[test]
fn a_repo_reorder_moves_a_pin_only_as_far_as_forced() {
    let name = |n: &BTreeMap<&'static str, String>, xs: &[&str]| -> Vec<String> {
        xs.iter().map(|x| n[x].clone()).collect()
    };
    let (order, pinned, n) = reorder_under_pins(&["a1"]);
    assert_eq!(
        order,
        name(&n, &["a2", "a1", "w1"]),
        "a2 goes just before the pinned a1"
    );
    assert_eq!(pinned, name(&n, &["a1"]));
    let (order, pinned, n) = reorder_under_pins(&[]);
    assert_eq!(
        order,
        name(&n, &["a2", "w1", "a1"]),
        "unpinned: the repo's turns are kept"
    );
    assert!(pinned.is_empty());
    let (order, pinned, n) = reorder_under_pins(&["a2"]);
    assert_eq!(
        order,
        name(&n, &["w1", "a2", "a1"]),
        "a1 goes just after the pinned a2"
    );
    assert_eq!(pinned, name(&n, &["a2"]));
    let (order, pinned, n) = reorder_under_pins(&["a1", "a2"]);
    assert_eq!(
        order,
        name(&n, &["a2", "a1", "w1"]),
        "a2 goes just before a1"
    );
    assert_eq!(pinned, name(&n, &["a2", "a1"]), "both stay pinned");
}

/// A global entry's reason, `moved_from` and pin stay with its uid when its repo reorders.
#[test]
fn attributes_follow_the_uid_through_a_repo_reorder() {
    let db = db();
    let (_, a1, _) = plan_in(&db, "app", "A1", 0);
    let (_, a2, _) = plan_in(&db, "app", "A2", 0);
    let (_, w1, _) = plan_in(&db, "web", "W1", 0);
    accept_now(&db, repo("app"), &[&a1, &a2]);
    accept_now(&db, Scope::Global, &[&a1, &w1, &a2]);
    move_now(&db, Scope::Global, &w1, 0);
    pin_now(&db, Scope::Global, &a2);
    let attrs = |g: &super::QueueView| -> BTreeMap<String, (String, Option<usize>, bool)> {
        g.entries
            .iter()
            .map(|e| (e.uid.clone(), (e.reason.clone(), e.moved_from, e.pinned)))
            .collect()
    };
    let before = attrs(&view(&db, Scope::Global));
    assert!(before[&w1].2 && before[&w1].1 == Some(1), "{before:?}");
    assert!(before[&a2].2);
    move_now(&db, repo("app"), &a2, 0);
    let g = view(&db, Scope::Global);
    assert_eq!(uids(&g)[..2], [w1.clone(), a2.clone()], "{:?}", uids(&g));
    let after = attrs(&g);
    for uid in [&a1, &w1] {
        assert_eq!(after[uid], before[uid], "{uid}'s attributes are its own");
    }
    // a2's reason is the global one it was given; the repo move did not touch the global queue.
    assert_eq!(after[&a2], before[&a2]);
}

/// A global move in a consistent queue rewrites the moved entry's key alone.
#[test]
fn a_global_move_rewrites_one_key() {
    let db = db();
    let (_, a1, _) = plan_in(&db, "app", "A1", 0);
    let (_, a2, _) = plan_in(&db, "app", "A2", 0);
    let (_, w1, _) = plan_in(&db, "web", "W1", 0);
    accept_now(&db, repo("app"), &[&a1, &a2]);
    accept_now(&db, Scope::Global, &[&a1, &w1, &a2]);
    let before = stored_keys(&db, &Scope::Global);
    let g = move_now(&db, Scope::Global, &w1, 2);
    assert_eq!(uids(&g), vec![a1.clone(), a2.clone(), w1.clone()]);
    let after = stored_keys(&db, &Scope::Global);
    assert_eq!(before[&a1], after[&a1]);
    assert_eq!(before[&a2], after[&a2]);
    assert_ne!(before[&w1], after[&w1]);
    assert_eq!(uids(&view(&db, Scope::Global)), vec![a1, a2, w1]);
}

// -------------------------------------------------------------------------------------------------
// The read path's cost: statements counted, never timed
// -------------------------------------------------------------------------------------------------

mod cost {
    use std::sync::{Arc, Mutex};

    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use rusqlite::Connection;

    use super::*;
    use crate::store::WriteMeta;

    /// A store on disk with `n` queue entries in repo `app`: `n / 2` plans (one design each, one
    /// step, one task) and `n - n / 2` Inbox tasks, every one of them accepted into the order.
    fn store_with(n: usize) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jkb.db");
        let db = Db::open(&path).unwrap();
        db.write_txn("t", |c, m| ns::ensure(c, m, "repos/app").map(|_| ()))
            .unwrap();
        for i in 0..n / 2 {
            let (_, _, steps) = plan_in(&db, "app", &format!("plan {i}"), 1);
            task_under(&db, &format!("pt{i}"), &steps[0]);
        }
        for i in 0..n - n / 2 {
            inbox_task(&db, &format!("it{i}"), "app");
        }
        let v = view(&db, repo("app"));
        assert_eq!(v.entries.len(), n);
        let order: Vec<String> = uids(&v);
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        let p = do_propose(&db, repo("app"), v.seq, &order).unwrap();
        let seq = p.proposal.unwrap().seq;
        db.write_txn("t", move |c, m| accept(c, m, &repo("app"), seq))
            .unwrap();
        drop(db);
        (dir, path)
    }

    /// The statements `f` runs on `conn`, by their SQL text.
    fn traced<T>(conn: &mut Connection, f: impl FnOnce(&crate::Conn<'_>) -> T) -> (T, Vec<String>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        conn.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |e: TraceEvent<'_>| {
                if let TraceEvent::Stmt(_, sql) = e {
                    sink.lock().unwrap().push(sql.to_owned());
                }
            }),
        )
        .unwrap();
        let out = f(&crate::Conn::for_test(conn));
        conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
            .unwrap();
        let seen = seen.lock().unwrap().clone();
        (out, seen)
    }

    /// The most statements one read of every queue may run, whatever its size: measured at 26 on
    /// this fixture (the graph read, the stored queues, the known-here read, the remotes, the
    /// Inbox titles, the two cross-entry reads, the work-state evidence and the live sessions
    /// launched on each plan), pinned with a margin.
    const SHOW_ALL_BOUND: usize = 32;
    /// The most statements a board page of 10 cards may run: measured at 115 (the queue's 26, the
    /// task rows, the phases, one batched workflow read, and each shown card's own reads), pinned
    /// with a margin.
    const BOARD_BOUND: usize = 130;

    #[test]
    fn reading_every_queue_runs_the_same_statements_at_any_size() {
        let mut counts = Vec::new();
        for n in [50, 200] {
            let (_dir, path) = store_with(n);
            let mut conn = crate::db::open(&path, &crate::in_tree_registry().unwrap()).unwrap();
            let (q, sql) = traced(&mut conn, |c| show_all(c).unwrap());
            assert_eq!(q.queues[0].entries.len(), n);
            assert!(
                sql.len() <= SHOW_ALL_BOUND,
                "{} statements for {n} entries: {sql:#?}",
                sql.len()
            );
            counts.push(sql.len());
        }
        assert_eq!(
            counts[0], counts[1],
            "the statement count grew with the entries"
        );
    }

    /// `queue.show`, one queue in either scope: the same reads as every queue's ([`SHOW_ALL_BOUND`]),
    /// which none of its statements repeats per entry or per uid.
    #[test]
    fn showing_one_queue_runs_the_same_statements_at_any_size() {
        for scope in [repo("app"), Scope::Global] {
            let mut counts = Vec::new();
            for n in [50, 200] {
                let (_dir, path) = store_with(n);
                let mut conn = crate::db::open(&path, &crate::in_tree_registry().unwrap()).unwrap();
                let (v, sql) = traced(&mut conn, |c| show(c, &scope).unwrap());
                assert_eq!(v.entries.len(), n);
                assert!(
                    sql.len() <= SHOW_ALL_BOUND,
                    "{} statements for {n} entries of {scope:?}: {sql:#?}",
                    sql.len()
                );
                counts.push(sql.len());
            }
            assert_eq!(
                counts[0], counts[1],
                "the statement count of {scope:?} grew with the entries"
            );
        }
    }

    #[test]
    fn the_board_runs_the_same_statements_at_any_size() {
        let mut counts = Vec::new();
        for n in [50, 200] {
            let (_dir, path) = store_with(n);
            let mut conn = crate::db::open(&path, &crate::in_tree_registry().unwrap()).unwrap();
            // A fixed page of cards: what grows with the store is the graph, the queue and the
            // workflow reads, each batched; a shown card's own reads are bounded by the page.
            let f = crate::board::BoardFilter {
                repo: Some("app".to_owned()),
                limit: Some(10),
                ..crate::board::BoardFilter::default()
            };
            let (b, sql) = traced(&mut conn, |c| {
                crate::board::board(c, &[crate::roles::Role::Operator], &f).unwrap()
            });
            assert_eq!(b.total, n);
            assert!(
                sql.len() <= BOARD_BOUND,
                "{} statements for {n} cards: {sql:#?}",
                sql.len()
            );
            counts.push(sql.len());
        }
        assert_eq!(
            counts[0], counts[1],
            "the statement count grew with the cards"
        );
    }

    #[test]
    fn known_here_asks_the_changelog_nothing_when_every_uid_is_here() {
        let (_dir, path) = store_with(6);
        let mut conn = crate::db::open(&path, &crate::in_tree_registry().unwrap()).unwrap();
        let (_, sql) = traced(&mut conn, |c| show_all(c).unwrap());
        assert!(
            !sql.iter().any(|s| s.contains("FROM changelog")),
            "the changelog was read with every entry here: {sql:#?}"
        );
    }

    #[test]
    fn a_deleted_entry_is_found_through_the_changelog_index() {
        let db = Db::open_in_memory().unwrap();
        let plan = db
            .read(|c| {
                let rows: Vec<String> = c
                    .prepare(&format!(
                        "EXPLAIN QUERY PLAN {}",
                        super::super::KNOWN_DELETED_SQL
                    ))?
                    .query_map(["[\"x\"]"], |r| r.get::<_, String>(3))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .unwrap();
        assert!(
            plan.iter()
                .any(|d| d.contains("USING INDEX idx_changelog_item_insert_uid")),
            "the changelog arm does not use its index: {plan:#?}"
        );
    }

    #[test]
    fn a_queue_write_reads_the_graph_once() {
        let (_dir, path) = store_with(6);
        let mut conn = crate::db::open(&path, &crate::in_tree_registry().unwrap()).unwrap();
        let v = show(&crate::Conn::for_test(&conn), &repo("app")).unwrap();
        let first = v.entries[0].uid.clone();
        let (after, sql) = traced(&mut conn, |c| {
            let meta = WriteMeta::for_test(1_000_000, "t");
            pin(c, &meta, &repo("app"), &first, v.seq).unwrap()
        });
        let graph_reads = sql
            .iter()
            .filter(|s| *s == crate::plan::snapshot::CONTAINMENT_SQL)
            .count();
        assert_eq!(graph_reads, 1, "{sql:#?}");
        // The answer is the view a fresh read gives.
        assert_eq!(
            after,
            show(&crate::Conn::for_test(&conn), &repo("app")).unwrap()
        );
        assert!(after.entries[0].pinned);
    }
}

/// The query plan's detail lines of `sql`.
fn plan_lines(c: &rusqlite::Connection, sql: &str) -> Vec<String> {
    c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// **The findings read's plan pin, and its reference.** It reads each unfinished task from
/// `idx_items_task_graph` (V066), never its row, and answers exactly what it answered with no index
/// named: unfinished findings only, each with its priority.
#[test]
fn the_findings_read_uses_the_task_index_and_answers_as_before() {
    let db = db();
    let (_, _, steps) = plan_in(&db, "app", "A", 1);
    let origin = task_under(&db, "task:origin", &steps[0]);
    let open = task_under(&db, "task:open", &steps[0]);
    let none = task_under(&db, "task:none", &steps[0]);
    let done = task_under(&db, "task:done", &steps[0]);
    db.write_txn("t", move |c, m| {
        task::set_priority(c, m, open, Some(1))?;
        reviews::link_findings(c, m, origin, &[open, none, done])?;
        Ok(())
    })
    .unwrap();
    set_status(&db, done, TaskStatus::Done);
    let old = super::facts::FINDINGS_SQL.replace(" INDEXED BY idx_items_task_graph", "");
    assert_ne!(old, super::facts::FINDINGS_SQL);
    let (plan, got, want) = db
        .read(move |c| {
            let read = |sql: &str| -> rusqlite::Result<Vec<(i64, i64, Option<i64>)>> {
                let mut rows: Vec<_> = c
                    .prepare(sql)?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                rows.sort_unstable();
                Ok(rows)
            };
            Ok((
                plan_lines(c, super::facts::FINDINGS_SQL),
                read(super::facts::FINDINGS_SQL)?,
                read(&old)?,
            ))
        })
        .unwrap();
    assert_eq!(got, want);
    assert_eq!(got.len(), 2, "the two unfinished findings: {got:?}");
    assert!(
        got.iter().any(|(_, _, p)| p.is_some()),
        "a finding's priority"
    );
    assert!(
        plan.iter()
            .any(|l| l == "SCAN s USING COVERING INDEX idx_items_task_graph"),
        "the findings read: {plan:#?}"
    );
    assert!(
        !plan
            .iter()
            .any(|l| l.contains("USING INTEGER PRIMARY KEY") && l.starts_with("SEARCH s")),
        "the findings read loads a task's row: {plan:#?}"
    );
}
