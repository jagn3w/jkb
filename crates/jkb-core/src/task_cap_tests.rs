//! The step cap ([`crate::plan::check_step_capacity`]): a plan step holding
//! [`SPRINT_OPEN_CAP`] open tasks directly refuses another without a reason, in `task::create` and in
//! `task::move_under`, the one place each filing goes through.

use jkb_types::{ItemId, TaskStatus};

use super::{create, move_under, set_status, Moved, NewTask, OverCap, Under};
use crate::plan::{self, FACET_OVER_CAP, SPRINT_OPEN_CAP};
use crate::{containment, item, ns, tag, Db};

struct Fixture {
    db: Db,
    /// A step filled to the cap.
    full: ItemId,
    /// A step with room.
    roomy: ItemId,
}

/// A design in repo `app` with a two-step plan, the first step filled with [`SPRINT_OPEN_CAP`] open
/// tasks.
fn fixture() -> Fixture {
    let db = Db::open_in_memory().unwrap();
    let (full, roomy) = db
        .write_txn("t", |c, m| {
            ns::ensure(c, m, "repos/app")?;
            let d = crate::design::create(
                c,
                m,
                "app",
                "Factory",
                "Build it.",
                &crate::design::Author::operator(),
            )?
            .uid;
            let p = plan::create(
                c,
                m,
                &d,
                "Ship it",
                &["full".to_owned(), "roomy".to_owned()],
            )?;
            let full = item::id_for_uid(c, &p.steps[0].uid)?.unwrap();
            let roomy = item::id_for_uid(c, &p.steps[1].uid)?.unwrap();
            for i in 0..SPRINT_OPEN_CAP {
                create(
                    c,
                    m,
                    &NewTask::new(format!("task:f{i}"), format!("f{i}"), Under::Parent(full)),
                )?;
            }
            Ok((full, roomy))
        })
        .unwrap();
    Fixture { db, full, roomy }
}

fn add(db: &Db, uid: &str, under: Under, over: OverCap) -> crate::Result<ItemId> {
    let mut spec = NewTask::new(uid, uid, under);
    spec.over_cap = over;
    db.write_txn("t", move |c, m| create(c, m, &spec))
}

fn tags(db: &Db, id: ItemId) -> Vec<(String, String)> {
    db.read(move |c| tag::applications(c, id)).unwrap()
}

fn mv(db: &Db, child: ItemId, parent: ItemId, over: OverCap) -> crate::Result<Moved> {
    db.write_txn("t", move |c, m| move_under(c, m, child, parent, &over))
}

fn open(db: &Db, step: ItemId) -> usize {
    db.read(move |c| plan::open_tasks_of_step(c, step)).unwrap()
}

#[test]
fn the_eleventh_open_task_in_a_sprint_is_refused() {
    assert_eq!(
        SPRINT_OPEN_CAP, 10,
        "the top of the operator's 'about 5 to 10'"
    );
    let f = fixture();
    assert_eq!(open(&f.db, f.full), SPRINT_OPEN_CAP);
    let e = add(&f.db, "task:late", Under::Parent(f.full), OverCap::Refuse).unwrap_err();
    let plan_uid = match &e {
        crate::Error::StepFull {
            step_uid,
            step_text,
            plan_uid,
            plan_title,
            open,
            cap,
        } => {
            assert!(step_uid.starts_with("step:"), "{step_uid}");
            assert_eq!(step_text, "full");
            assert!(plan_uid.starts_with("plan:"), "{plan_uid}");
            assert_eq!(plan_title, "Ship it");
            assert_eq!((*open, *cap), (SPRINT_OPEN_CAP, SPRINT_OPEN_CAP));
            plan_uid.clone()
        }
        other => panic!("expected StepFull, got {other:?}"),
    };
    let text = e.to_string();
    assert!(
        text.starts_with("sprint `step:")
            && text.contains("(`full`, in milestone `Ship it`)")
            && text.contains("(cap 10)")
            && text.contains("jkb task suggest-sprint")
            && text.contains(&format!("jkb design milestone sprint {plan_uid} <text>"))
            && text.contains("jkb design milestone split step:")
            && text.contains("--over-cap"),
        "the refusal names every remedy: {text}"
    );
    let found = f.db.read(|c| item::id_for_uid(c, "task:late")).unwrap();
    assert_eq!(found, None, "nothing was written");
    // The step with room still takes one.
    add(&f.db, "task:fits", Under::Parent(f.roomy), OverCap::Refuse).unwrap();
}

#[test]
fn a_reason_files_past_the_cap_and_records_it_as_an_over_cap_tag() {
    let f = fixture();
    let id = add(
        &f.db,
        "task:urgent",
        Under::Parent(f.full),
        OverCap::Reason("  belongs with the rest of the sweep ".to_owned()),
    )
    .unwrap();
    assert_eq!(
        tags(&f.db, id),
        vec![(
            FACET_OVER_CAP.to_owned(),
            "belongs with the rest of the sweep".to_owned()
        )]
    );
    assert_eq!(open(&f.db, f.full), SPRINT_OPEN_CAP + 1);
    // One transaction: `jkb undo` takes the task and its tag back together.
    f.db.write_txn("t", crate::undo::undo_last).unwrap();
    let (gone, tagged) =
        f.db.read(move |c| {
            let gone = item::get(c, id)?.is_none();
            let tagged = !tag::applications(c, id)?.is_empty();
            Ok((gone, tagged))
        })
        .unwrap();
    assert!(gone, "the task is undone");
    assert!(!tagged, "and its tag with it");
    assert_eq!(open(&f.db, f.full), SPRINT_OPEN_CAP);
}

#[test]
fn an_exempt_filing_passes_the_cap_and_records_nothing() {
    let f = fixture();
    let id = add(
        &f.db,
        "task:finding",
        Under::Parent(f.full),
        OverCap::Exempt,
    )
    .unwrap();
    assert!(tags(&f.db, id).is_empty());
    assert_eq!(open(&f.db, f.full), SPRINT_OPEN_CAP + 1, "it still counts");
}

#[test]
fn a_reason_under_the_cap_records_nothing() {
    let f = fixture();
    let id = add(
        &f.db,
        "task:roomy",
        Under::Parent(f.roomy),
        OverCap::Reason("why".to_owned()),
    )
    .unwrap();
    assert!(tags(&f.db, id).is_empty(), "nothing was over the cap");
}

#[test]
fn terminal_tasks_do_not_count_toward_the_cap() {
    let f = fixture();
    f.db.write_txn("t", |c, m| {
        let first = item::id_for_uid(c, "task:f0")?.unwrap();
        let second = item::id_for_uid(c, "task:f1")?.unwrap();
        set_status(c, m, first, TaskStatus::Done)?;
        set_status(c, m, second, TaskStatus::Cancelled)
    })
    .unwrap();
    assert_eq!(open(&f.db, f.full), SPRINT_OPEN_CAP - 2);
    add(&f.db, "task:a", Under::Parent(f.full), OverCap::Refuse).unwrap();
    add(&f.db, "task:b", Under::Parent(f.full), OverCap::Refuse).unwrap();
    assert!(matches!(
        add(&f.db, "task:c", Under::Parent(f.full), OverCap::Refuse),
        Err(crate::Error::StepFull { .. })
    ));
}

#[test]
fn the_triage_step_is_never_capped() {
    let f = fixture();
    let inbox =
        f.db.write_txn("t", |c, m| plan::triage_step(c, m, "app"))
            .unwrap();
    for i in 0..=SPRINT_OPEN_CAP {
        add(
            &f.db,
            &format!("task:in{i}"),
            Under::Parent(inbox),
            OverCap::Refuse,
        )
        .unwrap();
    }
    assert_eq!(open(&f.db, inbox), SPRINT_OPEN_CAP + 1);
}

#[test]
fn a_subtask_of_a_task_in_a_full_step_is_not_capped() {
    let f = fixture();
    let parent =
        f.db.read(|c| item::id_for_uid(c, "task:f0"))
            .unwrap()
            .unwrap();
    let sub = add(&f.db, "task:sub", Under::Parent(parent), OverCap::Refuse).unwrap();
    assert_eq!(
        f.db.read(move |c| containment::parent(c, sub)).unwrap(),
        Some(parent)
    );
    assert_eq!(
        open(&f.db, f.full),
        SPRINT_OPEN_CAP,
        "a subtask is not counted"
    );
}

#[test]
fn under_default_is_never_capped() {
    let f = fixture();
    // A namespace mapped to the full step, as a synced section is: its imports are filed there by
    // default, not by a caller's choice.
    let step_uid =
        f.db.read(move |c| Ok(item::get(c, f.full)?.unwrap().uid))
            .unwrap();
    f.db.write_txn("t", move |c, m| {
        ns::ensure(c, m, "tasks/repos/app/sync")?;
        plan::map_namespace(c, m, "tasks/repos/app/sync", Some(&step_uid))
    })
    .unwrap();
    let mut spec = NewTask::new("task:imported", "imported", Under::inbox_of("app"));
    spec.home = "tasks/repos/app/sync".to_owned();
    let id =
        f.db.write_txn("t", move |c, m| create(c, m, &spec))
            .unwrap();
    assert_eq!(
        f.db.read(move |c| containment::parent(c, id)).unwrap(),
        Some(f.full)
    );
}

#[test]
fn a_blank_or_overlong_reason_is_refused() {
    let f = fixture();
    for reason in ["", "   ", &"x".repeat(plan::MAX_OVER_CAP_REASON_BYTES + 1)] {
        for step in [f.full, f.roomy] {
            let e = add(
                &f.db,
                "task:bad",
                Under::Parent(step),
                OverCap::Reason(reason.to_owned()),
            )
            .unwrap_err();
            assert!(
                matches!(e, crate::Error::Types(jkb_types::Error::Validation(_))),
                "{e:?}"
            );
        }
    }
    add(
        &f.db,
        "task:ok",
        Under::Parent(f.full),
        OverCap::Reason("x".repeat(plan::MAX_OVER_CAP_REASON_BYTES)),
    )
    .unwrap();
}

#[test]
fn move_under_into_a_full_step_needs_a_reason() {
    let f = fixture();
    let t = add(&f.db, "task:mover", Under::Parent(f.roomy), OverCap::Refuse).unwrap();
    assert!(matches!(
        mv(&f.db, t, f.full, OverCap::Refuse),
        Err(crate::Error::StepFull { .. })
    ));
    assert_eq!(
        f.db.read(move |c| containment::parent(c, t)).unwrap(),
        Some(f.roomy),
        "a refused move leaves it where it was"
    );
    assert!(matches!(
        mv(
            &f.db,
            t,
            f.full,
            OverCap::Reason("part of the sweep".to_owned())
        ),
        Ok(Moved::Moved { .. })
    ));
    assert_eq!(
        tags(&f.db, t),
        vec![(FACET_OVER_CAP.to_owned(), "part of the sweep".to_owned())]
    );
}

#[test]
fn a_move_that_keeps_the_step_is_never_refused() {
    let f = fixture();
    let (top, sub) =
        f.db.write_txn("t", |c, m| {
            let top = item::id_for_uid(c, "task:f0")?.unwrap();
            // A subtask of a task in the full step (never capped).
            let sub = create(c, m, &NewTask::new("task:sub", "sub", Under::Parent(top)))?;
            Ok((top, sub))
        })
        .unwrap();
    // Unchanged: already there.
    let f1 =
        f.db.read(|c| item::id_for_uid(c, "task:f1"))
            .unwrap()
            .unwrap();
    assert_eq!(
        mv(&f.db, f1, f.full, OverCap::Refuse).unwrap(),
        Moved::Unchanged
    );
    // From a task under the full step up to the step itself: the step does not change.
    assert!(matches!(
        mv(&f.db, sub, f.full, OverCap::Refuse),
        Ok(Moved::Moved { from: Some(p) }) if p == top
    ));
    assert!(tags(&f.db, sub).is_empty());
}

#[test]
fn overloaded_steps_are_reported_largest_first() {
    let f = fixture();
    let inbox =
        f.db.write_txn("t", |c, m| plan::triage_step(c, m, "app"))
            .unwrap();
    for i in 0..=SPRINT_OPEN_CAP + 1 {
        add(
            &f.db,
            &format!("task:in{i}"),
            Under::Parent(inbox),
            OverCap::Refuse,
        )
        .unwrap();
    }
    add(
        &f.db,
        "task:why",
        Under::Parent(f.full),
        OverCap::Reason("why".to_owned()),
    )
    .unwrap();
    // Below the cap: not reported.
    add(&f.db, "task:r", Under::Parent(f.roomy), OverCap::Refuse).unwrap();
    let loads = f.db.read(|c| plan::overloaded_steps(c)).unwrap();
    let got: Vec<(bool, usize, usize)> = loads
        .iter()
        .map(|l| (l.triage, l.open, l.over_cap))
        .collect();
    assert_eq!(
        got,
        vec![
            (true, SPRINT_OPEN_CAP + 2, 0),
            (false, SPRINT_OPEN_CAP + 1, 1)
        ]
    );
    assert_eq!(loads[0].uid, "step:inbox@app");
    assert_eq!(loads[1].title, "full");
    assert!(loads[1].design.starts_with("design:"), "{:?}", loads[1]);
    assert_eq!(
        (loads[1].design_title.as_str(), loads[1].plan_title.as_str()),
        ("Factory", "Ship it")
    );
    assert_eq!(
        (loads[0].design_title.as_str(), loads[0].plan_title.as_str()),
        ("Open work", "Open work")
    );
}

/// Measured, not asserted (timing is the machine's): `open_tasks_of_step` and `suggest_steps` on a
/// synthetic store the size of the real one — 233 steps and 3,560 tasks. Run with
/// `./scripts/test.sh -p jkb-core --release -- --ignored step_cap_cost --nocapture`.
#[test]
#[ignore = "a measurement; run by hand in a release build"]
fn step_cap_cost() {
    let db = Db::open_in_memory().unwrap();
    let steps: Vec<ItemId> = db
        .write_txn("t", |c, m| {
            ns::ensure(c, m, "repos/app")?;
            let mut steps = Vec::new();
            for d in 0..47 {
                let uid = crate::design::create(
                    c,
                    m,
                    "app",
                    &format!("Design {d} widgets"),
                    "Body.",
                    &crate::design::Author::operator(),
                )?
                .uid;
                let names: Vec<String> = (0..5).map(|s| format!("stage {s} of area{d}")).collect();
                let p = plan::create(c, m, &uid, &format!("Plan {d}"), &names)?;
                for s in &p.steps {
                    steps.push(item::id_for_uid(c, &s.uid)?.unwrap());
                }
            }
            steps.truncate(233);
            for i in 0..3560 {
                let step = steps[i % steps.len()];
                let mut spec = NewTask::new(
                    format!("task:t{i}"),
                    format!("fix crates/jkb-x{}/src/f{}.rs thing {i}", i % 17, i % 29),
                    Under::Parent(step),
                );
                spec.over_cap = OverCap::Exempt;
                create(c, m, &spec)?;
            }
            Ok(steps)
        })
        .unwrap();
    let step = steps[7];
    // Timed inside one read, so the writer thread's round trip is not counted.
    let (per_count, per_suggest, found) = db
        .read(move |c| {
            let n = 200_u32;
            let t = std::time::Instant::now();
            for _ in 0..n {
                plan::open_tasks_of_step(c, step)?;
            }
            let per_count = t.elapsed() / n;
            let runs = 10_u32;
            let t = std::time::Instant::now();
            let mut found = 0;
            for _ in 0..runs {
                found = crate::plan::suggest::suggest_steps(
                    c,
                    Some("app"),
                    "area12 widgets broken in crates/jkb-x3/src/f4.rs",
                    3,
                )?
                .steps
                .len();
            }
            Ok((per_count, t.elapsed() / runs, found))
        })
        .unwrap();
    println!(
        "open_tasks_of_step: {per_count:?} a call; suggest_steps: {per_suggest:?} a call ({found} \
         found)"
    );
}
