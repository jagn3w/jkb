//! Cutting a sprint in two ([`plan::split_step`]) and the size a sprint row shows against the cap
//! ([`plan::StepView`]'s `open` and `cap`).

use jkb_types::{ItemId, TaskStatus};

use super::{Approver, Author, Reviewer, SpanState};
use crate::plan;
use crate::task::{self, NewTask, OverCap, Under};
use crate::{containment, item, ns, Db};

fn db() -> Db {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| ns::ensure(c, m, "repos/app").map(|_| ()))
        .unwrap();
    db
}

/// A design in repo `app` holding `body`, with a plan of `steps`: `(design uid, plan uid, step
/// uids)`.
fn planned(db: &Db, body: &str, steps: &[&str]) -> (String, String, Vec<String>) {
    let body = body.to_owned();
    let steps: Vec<String> = steps.iter().map(|s| (*s).to_owned()).collect();
    db.write_txn("t", move |c, m| {
        let d = super::create(c, m, "app", "Factory", &body, &Author::operator())?.uid;
        let p = plan::create(c, m, &d, "Ship it", &steps)?;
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

fn add(db: &Db, uid: &str, parent: ItemId) -> ItemId {
    let mut spec = NewTask::new(uid, uid, Under::Parent(parent));
    spec.over_cap = OverCap::Exempt;
    db.write_txn("t", move |c, m| task::create(c, m, &spec))
        .unwrap()
}

fn split(db: &Db, step: &str, text: &str, tasks: &[ItemId]) -> crate::Result<plan::PlanView> {
    let (step, text, tasks) = (step.to_owned(), text.to_owned(), tasks.to_vec());
    db.write_txn("t", move |c, m| {
        plan::split_step(c, m, &step, &text, &tasks)
    })
}

fn show(db: &Db, plan_uid: &str) -> plan::PlanView {
    let p = plan_uid.to_owned();
    db.read(move |c| plan::show(c, &p)).unwrap()
}

fn texts(v: &plan::PlanView) -> Vec<&str> {
    v.steps.iter().map(|s| s.text.as_str()).collect()
}

fn parent(db: &Db, child: ItemId) -> Option<ItemId> {
    db.read(move |c| containment::parent(c, child)).unwrap()
}

/// An approved span over the whole of design `design`'s `body`, staged into step `step`.
fn staged_span(db: &Db, design: &str, body: &str, step: &str) -> String {
    let token = |db: &Db| {
        let d = design.to_owned();
        db.read(move |c| super::read(c, &d))
            .unwrap()
            .version
            .token()
    };
    let (d, base, quote) = (design.to_owned(), token(db), body.to_owned());
    let span = db
        .write_txn("t", move |c, m| {
            super::add_span(
                c,
                m,
                &d,
                &base,
                &quote,
                None,
                Reviewer::Operator,
                &Author::operator(),
            )
        })
        .unwrap()
        .span
        .unwrap();
    let (s, base) = (span.clone(), token(db));
    db.write_txn("t", move |c, m| {
        super::approve(c, m, &s, &base, &Approver::Operator)
    })
    .unwrap();
    let (s, st) = (span.clone(), step.to_owned());
    db.write_txn("t", move |c, m| plan::stage(c, m, &s, &st))
        .unwrap();
    span
}

fn span_view(db: &Db, design: &str, span: &str) -> super::SpanView {
    let d = design.to_owned();
    db.read(move |c| super::spans(c, &d))
        .unwrap()
        .into_iter()
        .find(|v| v.uid == span)
        .unwrap()
}

#[test]
fn split_inserts_the_new_sprint_after_the_old_and_renumbers_the_rest() {
    let db = db();
    let (_, p, steps) = planned(&db, "Build it.", &["alpha", "beta", "gamma"]);
    let a = id(&db, &steps[0]);
    let t1 = add(&db, "task:t1", a);
    let t2 = add(&db, "task:t2", a);
    let t3 = add(&db, "task:t3", a);
    let v = split(&db, &steps[0], "alpha, part two", &[t2, t3]).unwrap();
    assert_eq!(texts(&v), ["alpha", "alpha, part two", "beta", "gamma"]);
    assert_eq!(v.steps[0].uid, steps[0]);
    assert_eq!(v.steps[2].uid, steps[1]);
    assert_eq!(v.steps[3].uid, steps[2]);
    let new = id(&db, &v.steps[1].uid);
    assert_eq!(parent(&db, t1), Some(a));
    assert_eq!(parent(&db, t2), Some(new));
    assert_eq!(parent(&db, t3), Some(new));
    assert_eq!((v.steps[0].open, v.steps[1].open), (1, 2));
    // What a later read sees is the same order.
    assert_eq!(texts(&show(&db, &p)), texts(&v));
    // The moved tasks name the new sprint as their step.
    assert_eq!(db.read(move |c| plan::step_of(c, t2)).unwrap(), Some(new));
}

#[test]
fn split_copies_stages_edges() {
    let db = db();
    let body = "Build the scaffold.";
    let (d, _, steps) = planned(&db, body, &["scaffold"]);
    let a = id(&db, &steps[0]);
    let done = add(&db, "task:done", a);
    let open = add(&db, "task:open", a);
    db.write_txn("t", move |c, m| {
        task::set_status(c, m, done, TaskStatus::Done)
    })
    .unwrap();
    let span = staged_span(&db, &d, body, &steps[0]);
    let v = split(&db, &steps[0], "scaffold, the rest", &[open]).unwrap();
    let new = v.steps[1].uid.clone();
    let sv = span_view(&db, &d, &span);
    assert!(
        sv.steps.contains(&steps[0]) && sv.steps.contains(&new),
        "staged into both sprints: {:?}",
        sv.steps
    );
    assert_eq!(
        sv.state,
        SpanState::Staged,
        "the old sprint's tasks are all done, but the new sprint holds an open one"
    );
    assert_eq!(v.steps[1].spans.len(), 1, "the new sprint lists the span");
    db.write_txn("t", move |c, m| {
        task::set_status(c, m, open, TaskStatus::Done)
    })
    .unwrap();
    assert_eq!(span_view(&db, &d, &span).state, SpanState::Implemented);
}

#[test]
fn split_moves_only_direct_tasks_and_refuses_others() {
    let db = db();
    let (_, p, steps) = planned(&db, "Build it.", &["alpha", "beta"]);
    let (a, b) = (id(&db, &steps[0]), id(&db, &steps[1]));
    let top = add(&db, "task:top", a);
    let sub = add(&db, "task:sub", top);
    let elsewhere = add(&db, "task:elsewhere", b);
    for (tasks, says) in [
        (vec![sub], "not a task filed directly under"),
        (vec![elsewhere], "not a task filed directly under"),
        (vec![a], "not a task filed directly under"),
        (vec![top, top], "named twice"),
        (vec![], "name the tasks"),
    ] {
        let e = split(&db, &steps[0], "alpha 2", &tasks).unwrap_err();
        assert!(e.to_string().contains(says), "{tasks:?}: {e}");
    }
    assert!(
        split(&db, &steps[0], "   ", &[top]).is_err(),
        "a blank text"
    );
    assert!(
        split(&db, "task:top", "x", &[sub]).is_err(),
        "a task is not a sprint"
    );
    assert_eq!(
        texts(&show(&db, &p)),
        ["alpha", "beta"],
        "nothing was written"
    );
    assert_eq!(parent(&db, top), Some(a));
    // The subtask moves with its parent.
    let v = split(&db, &steps[0], "alpha 2", &[top]).unwrap();
    let new = id(&db, &v.steps[1].uid);
    assert_eq!((parent(&db, top), parent(&db, sub)), (Some(new), Some(top)));
}

#[test]
fn split_refuses_the_triage_sprint_and_a_full_plan() {
    let db = db();
    let inbox = db
        .write_txn("t", |c, m| plan::triage_step(c, m, "app"))
        .unwrap();
    let t = add(&db, "task:inbox", inbox);
    let e = split(&db, "step:inbox@app", "more inbox", &[t]).unwrap_err();
    assert!(e.to_string().contains("triage sprint"), "{e}");
    assert!(e.to_string().contains("jkb task move"), "{e}");

    let names: Vec<String> = (0..plan::MAX_STEPS).map(|i| format!("s{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let (_, p, steps) = planned(&db, "Build it.", &refs);
    let t = add(&db, "task:full", id(&db, &steps[0]));
    let e = split(&db, &steps[0], "one more", &[t]).unwrap_err();
    assert!(e.to_string().contains("already has 64 steps"), "{e}");
    assert_eq!(show(&db, &p).steps.len(), plan::MAX_STEPS);
}

#[test]
fn split_refuses_moving_more_than_the_cap_into_the_new_sprint() {
    let db = db();
    let (_, p, steps) = planned(&db, "Build it.", &["alpha"]);
    let a = id(&db, &steps[0]);
    let tasks: Vec<ItemId> = (0..=plan::SPRINT_OPEN_CAP)
        .map(|i| add(&db, &format!("task:t{i}"), a))
        .collect();
    let e = split(&db, &steps[0], "alpha 2", &tasks).unwrap_err();
    assert!(matches!(e, crate::Error::StepFull { .. }), "{e:?}");
    assert_eq!(show(&db, &p).steps.len(), 1, "the refusal wrote nothing");
    assert!(split(&db, &steps[0], "alpha 2", &tasks[..plan::SPRINT_OPEN_CAP]).is_ok());
}

#[test]
fn split_is_one_undo() {
    let db = db();
    let body = "Build the scaffold.";
    let (design, plan_uid, steps) = planned(&db, body, &["alpha", "beta"]);
    let alpha = id(&db, &steps[0]);
    let t1 = add(&db, "task:t1", alpha);
    let t2 = add(&db, "task:t2", alpha);
    let span = staged_span(&db, &design, body, &steps[0]);
    let split_view = split(&db, &steps[0], "alpha 2", &[t2]).unwrap();
    let new_uid = split_view.steps[1].uid.clone();
    db.write_txn("t", crate::undo::undo_last).unwrap();
    let after = show(&db, &plan_uid);
    assert_eq!(texts(&after), ["alpha", "beta"], "the order is restored");
    assert_eq!(
        (parent(&db, t1), parent(&db, t2)),
        (Some(alpha), Some(alpha))
    );
    assert_eq!(
        db.read(move |c| item::id_for_uid(c, &new_uid)).unwrap(),
        None,
        "the new sprint is gone"
    );
    assert_eq!(span_view(&db, &design, &span).steps, vec![steps[0].clone()]);
    assert_eq!(
        db.read(move |c| plan::step_of(c, t2)).unwrap(),
        Some(alpha),
        "the moved task's parent_of edge is back too"
    );
}

#[test]
fn step_view_reports_open_and_cap_and_none_for_triage() {
    let db = db();
    let (_, p, steps) = planned(&db, "Build it.", &["alpha"]);
    let a = id(&db, &steps[0]);
    add(&db, "task:o1", a);
    let done = add(&db, "task:o2", a);
    let top = add(&db, "task:o3", a);
    add(&db, "task:o3-sub", top);
    db.write_txn("t", move |c, m| {
        task::set_status(c, m, done, TaskStatus::Done)
    })
    .unwrap();
    let v = show(&db, &p);
    assert_eq!(
        (v.steps[0].open, v.steps[0].cap),
        (2, Some(plan::SPRINT_OPEN_CAP)),
        "o1 and o3: neither the done task nor the subtask"
    );
    let inbox = db
        .write_txn("t", |c, m| plan::triage_step(c, m, "app"))
        .unwrap();
    add(&db, "task:in", inbox);
    let triage = show(&db, "plan:open-work@app");
    assert_eq!((triage.steps[0].open, triage.steps[0].cap), (1, None));
}
