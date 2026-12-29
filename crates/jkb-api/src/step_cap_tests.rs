//! The step cap, steering and bulk re-homing over the wire: `task.add`/`task.move` refused with
//! `step_full`, `task.move_many` (all or nothing, one undo, a dry run that is the real run rolled
//! back), `task.suggest_step`, and `kb.health`'s overloaded steps.

use jkb_core::plan;
use jkb_core::{containment, item, Db};
use jkb_types::ItemId;
use serde_json::json;

use super::{ApiError, Backend, ErrorCode, LocalBackend, Request, Response};

fn call(b: &LocalBackend, r: serde_json::Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r)).expect("request parses"))
}

/// A design in repo `t` titled `title` with one plan of `steps`: the steps' uids.
fn steps(db: &Db, title: &str, steps: &[&str]) -> Vec<String> {
    let title = title.to_owned();
    let steps: Vec<String> = steps.iter().map(|s| (*s).to_owned()).collect();
    db.write_txn("t", move |c, m| {
        let d = jkb_core::design::create(
            c,
            m,
            "t",
            &title,
            "Body.",
            &jkb_core::design::Author::operator(),
        )?
        .uid;
        let p = plan::create(c, m, &d, "Plan", &steps)?;
        Ok(p.steps.into_iter().map(|s| s.uid).collect())
    })
    .unwrap()
}

fn add(b: &LocalBackend, text: &str, under: &str) -> Result<String, ApiError> {
    match call(b, json!({ "op": "task.add", "text": text, "under": under }))? {
        Response::Added { added } => Ok(added.uid),
        other => panic!("{other:?}"),
    }
}

fn id_of(db: &Db, uid: &str) -> ItemId {
    let uid = uid.to_owned();
    db.read(move |c| item::id_for_uid(c, &uid))
        .unwrap()
        .unwrap()
}

fn parent_of(db: &Db, uid: &str) -> Option<String> {
    let id = id_of(db, uid);
    db.read(move |c| {
        Ok(match containment::parent(c, id)? {
            Some(p) => item::get(c, p)?.map(|m| m.uid),
            None => None,
        })
    })
    .unwrap()
}

fn changelog_rows(db: &Db) -> i64 {
    db.read(|c| Ok(c.query_row("SELECT count(*) FROM changelog", [], |r| r.get(0))?))
        .unwrap()
}

/// A backend with a design whose plan has a full step, `a` and `b` (three tasks under `a`).
struct Fixture {
    db: Db,
    b: LocalBackend,
    full: String,
    a: String,
    to: String,
    tasks: Vec<String>,
}

fn fixture() -> Fixture {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    crate::test_repo::mount(&db);
    let s = steps(&db, "Area", &["full", "first", "second"]);
    for i in 0..plan::SPRINT_OPEN_CAP {
        add(&b, &format!("filler {i}"), &s[0]).unwrap();
    }
    let tasks = (0..3)
        .map(|i| add(&b, &format!("mover {i}"), &s[1]).unwrap())
        .collect();
    Fixture {
        db,
        b,
        full: s[0].clone(),
        a: s[1].clone(),
        to: s[2].clone(),
        tasks,
    }
}

#[test]
fn task_add_into_a_full_step_is_refused_as_step_full_and_a_reason_records_it() {
    let f = fixture();
    let e = add(&f.b, "late", &f.full).unwrap_err();
    assert_eq!(e.code, ErrorCode::StepFull, "{e:?}");
    assert!(e.message.contains("--over-cap"), "{e:?}");
    let wire = serde_json::to_value(&e).unwrap();
    assert_eq!(wire["code"], "step_full");
    let uid = match call(
        &f.b,
        json!({ "op": "task.add", "text": "urgent", "under": f.full,
                "over_cap_reason": "the rest of the sweep" }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let id = id_of(&f.db, &uid);
    let tags =
        f.db.read(move |c| jkb_core::tag::applications(c, id))
            .unwrap();
    assert!(tags.contains(&(
        plan::FACET_OVER_CAP.to_owned(),
        "the rest of the sweep".to_owned()
    )));
    // A move into it is held to the same rule.
    let e = call(
        &f.b,
        json!({ "op": "task.move", "uid": f.tasks[0], "under": f.full }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::StepFull, "{e:?}");
}

#[test]
fn task_move_without_a_reason_serializes_as_before() {
    let mv = Request::TaskMove {
        uid: "u".into(),
        under: "p".into(),
        over_cap_reason: None,
    };
    assert_eq!(
        serde_json::to_value(&mv).unwrap(),
        json!({ "op": "task.move", "uid": "u", "under": "p" })
    );
    let add = serde_json::to_value(Request::TaskAdd(crate::tasks::AddAsk {
        text: "x".into(),
        ..crate::tasks::AddAsk::default()
    }))
    .unwrap();
    assert!(add.get("over_cap_reason").is_none(), "{add}");
    // And an older client's request, with none, still reads.
    let old: Request =
        serde_json::from_value(json!({ "op": "task.move", "uid": "u", "under": "p" })).unwrap();
    assert_eq!(old, mv);
}

fn move_many(f: &Fixture, uids: &[&str], under: &str, dry_run: bool) -> Result<Response, ApiError> {
    call(
        &f.b,
        json!({ "op": "task.move_many", "uids": uids, "under": under, "dry_run": dry_run }),
    )
}

#[test]
fn move_many_dry_run_writes_nothing_and_reports_what_the_real_run_reports() {
    let f = fixture();
    let uids: Vec<&str> = f.tasks.iter().map(String::as_str).collect();
    let before = changelog_rows(&f.db);
    let parents: Vec<_> = f.tasks.iter().map(|t| parent_of(&f.db, t)).collect();
    let Response::TasksMoved { moved: dry } = move_many(&f, &uids, &f.to, true).unwrap() else {
        panic!("a dry run answers with its moves")
    };
    assert!(dry.dry_run);
    assert_eq!(changelog_rows(&f.db), before, "nothing was written");
    let after: Vec<_> = f.tasks.iter().map(|t| parent_of(&f.db, t)).collect();
    assert_eq!(after, parents, "every parent is unchanged");
    let Response::TasksMoved { moved: real } = move_many(&f, &uids, &f.to, false).unwrap() else {
        panic!()
    };
    assert!(!real.dry_run);
    assert_eq!(dry.moves, real.moves, "the dry run is the real run");
    for t in &f.tasks {
        assert_eq!(parent_of(&f.db, t).as_deref(), Some(f.to.as_str()));
    }
    assert!(real
        .moves
        .iter()
        .all(|m| m.moved.moved && m.moved.from.as_deref() == Some(&f.a)));
}

#[test]
fn move_many_is_all_or_nothing() {
    let f = fixture();
    let before = changelog_rows(&f.db);
    // The last is no task: the batch fails naming it, and the first two did not move.
    let e = move_many(&f, &[&f.tasks[0], &f.tasks[1], "task:nope"], &f.to, false).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
    assert!(e.message.starts_with("task:nope"), "{e:?}");
    assert_eq!(changelog_rows(&f.db), before);
    assert_eq!(parent_of(&f.db, &f.tasks[0]).as_deref(), Some(f.a.as_str()));
    // Into a full step, with no reason: refused as one would be.
    let e = move_many(&f, &[&f.tasks[0]], &f.full, false).unwrap_err();
    assert_eq!(e.code, ErrorCode::StepFull, "{e:?}");
    // Nothing, and too many.
    assert_eq!(
        move_many(&f, &[], &f.to, false).unwrap_err().code,
        ErrorCode::Invalid
    );
    let many: Vec<String> = (0..=crate::tasks::MAX_MOVE_MANY)
        .map(|i| format!("task:x{i}"))
        .collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert_eq!(
        move_many(&f, &many, &f.to, false).unwrap_err().code,
        ErrorCode::Invalid
    );
}

#[test]
fn move_many_is_one_undo() {
    let f = fixture();
    let uids: Vec<&str> = f.tasks.iter().map(String::as_str).collect();
    move_many(&f, &uids, &f.to, false).unwrap();
    f.db.write_txn("t", jkb_core::undo::undo_last).unwrap();
    for t in &f.tasks {
        assert_eq!(
            parent_of(&f.db, t).as_deref(),
            Some(f.a.as_str()),
            "one undo puts every task back"
        );
    }
}

#[test]
fn suggest_step_answers_the_best_steps_and_scores_an_existing_task() {
    let f = fixture();
    steps(&f.db, "Doctor", &["doctor reports overloaded steps"]);
    let Response::StepsSuggested { steps: found, .. } = call(
        &f.b,
        json!({ "op": "task.suggest_step", "text": "doctor misses overloaded steps" }),
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(
        found[0].text, "doctor reports overloaded steps",
        "{found:?}"
    );
    assert_eq!(found[0].design_title, "Doctor");
    assert!(
        found.iter().all(|s| s.uid != f.full),
        "a full step is never suggested"
    );
    // An existing task: its own step is left out.
    let Response::StepsSuggested { steps: found, .. } = call(
        &f.b,
        json!({ "op": "task.suggest_step", "uid": f.tasks[0] }),
    )
    .unwrap() else {
        panic!()
    };
    assert!(found.iter().all(|s| s.uid != f.a), "{found:?}");
    for bad in [
        json!({ "op": "task.suggest_step", "text": "" }),
        json!({ "op": "task.suggest_step", "text": "x", "uid": f.tasks[0] }),
    ] {
        assert_eq!(call(&f.b, bad).unwrap_err().code, ErrorCode::Invalid);
    }
}

#[test]
fn suggest_step_names_the_full_sprints_apart_and_an_older_answer_has_none() {
    let f = fixture();
    // Every filler under the full step says "filler", so a text about fillers matches it alone.
    let Response::StepsSuggested { steps, full } = call(
        &f.b,
        json!({ "op": "task.suggest_step", "text": "another filler" }),
    )
    .unwrap() else {
        panic!()
    };
    assert!(steps.iter().all(|s| s.uid != f.full), "{steps:?}");
    assert_eq!(full.first().map(|s| s.uid.as_str()), Some(f.full.as_str()));
    assert_eq!(full[0].plan_title, "Plan");
    let old: Response = serde_json::from_value(json!({
        "result": "steps_suggested", "steps": []
    }))
    .unwrap();
    assert_eq!(
        old,
        Response::StepsSuggested {
            steps: Vec::new(),
            full: Vec::new()
        }
    );
}

fn plan_of(r: Response) -> crate::designs::plans::Plan {
    match r {
        Response::DesignPlan { plan } => *plan,
        other => panic!("{other:?}"),
    }
}

#[test]
fn plan_split_step_dry_run_writes_nothing_and_matches_the_real_run() {
    let f = fixture();
    let ask = |dry_run: bool| {
        json!({ "op": "design.plan_split_step", "step": f.a, "text": "first, part two",
                "uids": [f.tasks[1], f.tasks[2]], "dry_run": dry_run })
    };
    let before = changelog_rows(&f.db);
    let preview = plan_of(call(&f.b, ask(true)).unwrap());
    assert_eq!(changelog_rows(&f.db), before, "a dry run writes nothing");
    assert_eq!(parent_of(&f.db, &f.tasks[1]).as_deref(), Some(f.a.as_str()));
    let texts = |p: &crate::designs::plans::Plan| -> Vec<String> {
        p.steps.iter().map(|s| s.text.clone()).collect()
    };
    assert_eq!(
        texts(&preview),
        ["full", "first", "first, part two", "second"]
    );
    let real = plan_of(call(&f.b, ask(false)).unwrap());
    assert_eq!(texts(&real), texts(&preview), "the preview is the real run");
    assert_eq!(
        (real.steps[1].open, real.steps[2].open),
        (1, 2),
        "{:?}",
        real.steps
    );
    assert_eq!(real.steps[2].cap, Some(plan::SPRINT_OPEN_CAP));
    assert_eq!(
        parent_of(&f.db, &f.tasks[1]).as_deref(),
        Some(real.steps[2].uid.as_str())
    );
    // Bounds: none, and more than the cap.
    let none = json!({ "op": "design.plan_split_step", "step": f.a, "text": "x", "uids": [] });
    assert_eq!(call(&f.b, none).unwrap_err().code, ErrorCode::Invalid);
    let many: Vec<String> = (0..=plan::SPRINT_OPEN_CAP)
        .map(|i| format!("task:n{i}"))
        .collect();
    let many = json!({ "op": "design.plan_split_step", "step": f.a, "text": "x", "uids": many });
    assert_eq!(call(&f.b, many).unwrap_err().code, ErrorCode::Invalid);
    let unknown =
        json!({ "op": "design.plan_split_step", "step": f.a, "text": "x", "uids": ["task:nope"] });
    assert_eq!(call(&f.b, unknown).unwrap_err().code, ErrorCode::NotFound);
}

#[test]
fn plan_split_step_is_classified_like_plan_step() {
    let split = Request::DesignPlanSplitStep {
        step: "step:x".into(),
        text: "t".into(),
        uids: vec!["task:x".into()],
        dry_run: false,
    };
    let step = Request::DesignPlanStep {
        plan: "plan:x".into(),
        text: "t".into(),
    };
    assert_eq!(split.permission(), step.permission());
    assert!(split.mutates());
    let preview = Request::DesignPlanSplitStep {
        step: "step:x".into(),
        text: "t".into(),
        uids: vec!["task:x".into()],
        dry_run: true,
    };
    assert!(
        !preview.mutates(),
        "the dry run is the real run, rolled back"
    );
}

#[test]
fn a_plan_without_open_and_cap_decodes_as_showing_no_size() {
    let step: crate::designs::plans::Step = serde_json::from_value(json!({
        "uid": "step:x", "text": "x", "spans": [], "tasks": []
    }))
    .unwrap();
    assert_eq!((step.open, step.cap), (0, None));
    let facts: jkb_core::queue::Facts = serde_json::from_value(json!({
        "steps_total": 1, "steps_done": 0, "open": 0, "in_progress": 0, "needs_review": 0,
        "must_fix": 0, "unblocks": 0, "unblocks_entries": [], "best_priority": null,
        "created_at": "", "changed_since_staged": false
    }))
    .unwrap();
    assert_eq!((facts.tasks_total, facts.tasks_done), (0, 0));
}

#[test]
fn health_reports_steps_at_the_cap_largest_first() {
    let f = fixture();
    let Response::Health { health } = call(&f.b, json!({ "op": "kb.health" })).unwrap() else {
        panic!()
    };
    let loads = health.overloaded_steps.expect("reported");
    assert_eq!(loads.len(), 1, "{loads:?}");
    assert_eq!(loads[0].uid, f.full);
    assert_eq!(loads[0].open, plan::SPRINT_OPEN_CAP);
    assert!(!loads[0].triage);
    // One more, with a reason, and a bigger triage step: largest first.
    call(
        &f.b,
        json!({ "op": "task.add", "text": "why", "under": f.full, "over_cap_reason": "why" }),
    )
    .unwrap();
    for i in 0..plan::SPRINT_OPEN_CAP + 5 {
        add(&f.b, &format!("inbox {i}"), "step:inbox@t").unwrap();
    }
    let Response::Health { health } = call(&f.b, json!({ "op": "kb.health" })).unwrap() else {
        panic!()
    };
    let loads = health.overloaded_steps.unwrap();
    let got: Vec<(&str, usize, usize, bool)> = loads
        .iter()
        .map(|l| (l.uid.as_str(), l.open, l.over_cap, l.triage))
        .collect();
    assert_eq!(
        got,
        vec![
            ("step:inbox@t", plan::SPRINT_OPEN_CAP + 5, 0, true),
            (f.full.as_str(), plan::SPRINT_OPEN_CAP + 1, 1, false),
        ]
    );
}
