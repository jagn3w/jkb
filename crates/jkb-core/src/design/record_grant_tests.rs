//! Record-edit grants (`record_grant`): a recorded tie of one task to one design, which admits the
//! task's held designer to exactly that design and, in it, to its approved words — always as pending
//! changes the span's reviewer settles. A `record=` tag confers nothing.

#![allow(clippy::many_single_char_names)]

use jkb_types::{ItemId, TaskStatus};

use super::record_grant::{grant, granted_for, Granted, RECORD_FACET};
use super::*;
use crate::plan::{self, stage};
use crate::task::{self, NewTask, Under};
use crate::{item, ns, tag, Db};

/// Design A (the sprint's, with T and U under its two steps) and design B (the record's, one approved
/// span staged into B's own finished sprint), both in repo `app`; P is B's parent, C its sibling, N
/// nested under B.
struct World {
    db: Db,
    t: ItemId,
    u: ItemId,
    a: String,
    b: String,
    b_id: ItemId,
    p: String,
    c: String,
    n: String,
}

const B_BODY: &str = "r0 r1 r2 r3";

fn world() -> World {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| ns::ensure(c, m, "repos/app").map(|_| ()))
        .unwrap();
    let op = Author::operator();
    let (t, u, a, b, p, cc, n) = db
        .write_txn("t", move |c, m| {
            let a = create(c, m, "app", "Sprint design", "a0 a1 a2", &op)?.uid;
            let pl = plan::create(c, m, &a, "Plan", &["one".to_owned(), "two".to_owned()])?;
            let s0 = item::id_for_uid(c, &pl.steps[0].uid)?.unwrap();
            let s1 = item::id_for_uid(c, &pl.steps[1].uid)?.unwrap();
            let t = task::create(c, m, &NewTask::new("task:t", "T", Under::Parent(s0)))?;
            let u = task::create(c, m, &NewTask::new("task:u", "U", Under::Parent(s1)))?;
            let p = create(c, m, "app", "Parent", "p0 p1", &op)?.uid;
            let b = create(c, m, "app", "Recorded", B_BODY, &op)?.uid;
            tree::nest(c, m, &b, &p, &op)?;
            let cc = create(c, m, "app", "Sibling", "c0 c1", &op)?.uid;
            tree::nest(c, m, &cc, &p, &op)?;
            let n = create(c, m, "app", "Nested", "n0 n1", &op)?.uid;
            tree::nest(c, m, &n, &b, &op)?;
            Ok((t, u, a, b, p, cc, n))
        })
        .unwrap();
    // B's body is one span, approved by the operator and staged into B's own sprint, whose one task
    // is done: IMPLEMENTED, in a sprint that is neither T's nor U's.
    let b2 = b.clone();
    let b_id = db
        .write_txn("t", move |c, m| {
            let op = Author::operator();
            let base = read(&crate::Conn::of(c, m), &b2)?.version.token();
            let reviewer = Reviewer::Claude; // harness-leak: a reviewer kind, not the harness
            let span = add_span(c, m, &b2, &base, B_BODY, None, reviewer, &op)?
                .span
                .unwrap();
            let base = read(&crate::Conn::of(c, m), &b2)?.version.token();
            approve(c, m, &span, &base, &Approver::Operator)?;
            let pl = plan::create(c, m, &b2, "B plan", &["b one".to_owned()])?;
            let step = item::id_for_uid(c, &pl.steps[0].uid)?.unwrap();
            let v = task::create(c, m, &NewTask::new("task:v", "V", Under::Parent(step)))?;
            task::set_status(c, m, v, TaskStatus::Done)?;
            stage(c, m, &span, &pl.steps[0].uid)?;
            design_id(c, &b2)
        })
        .unwrap();
    World {
        db,
        t,
        u,
        a,
        b,
        b_id,
        p,
        c: cc,
        n,
    }
}

fn held(label: &str, task: ItemId) -> Author {
    Author::for_principal(label, Some(task), true)
}

fn insert(after: &str, text: &str) -> Edit {
    Edit::InsertAfter {
        find: after.to_owned(),
        occurrence: None,
        text: text.to_owned(),
    }
}

fn replace(find: &str, with: &str) -> Edit {
    Edit::Replace {
        find: find.to_owned(),
        occurrence: None,
        with: with.to_owned(),
    }
}

fn refusal(r: Result<impl std::fmt::Debug>) -> String {
    r.unwrap_err().to_string()
}

impl World {
    fn edit_in(&self, uid: &str, who: &Author, e: Edit) -> Result<Written> {
        let (uid, who) = (uid.to_owned(), who.clone());
        self.db.write_txn("t", move |c, m| {
            let base = read(&crate::Conn::of(c, m), &uid)?.version.token();
            edit(c, m, &uid, &base, &e, &who)
        })
    }

    fn grant(&self, task: &str, design: &str) -> Result<Granted> {
        let (task, design) = (task.to_owned(), design.to_owned());
        self.db
            .write_txn("t", move |c, m| grant(c, m, &task, &design))
    }

    fn text(&self, uid: &str) -> DesignText {
        let uid = uid.to_owned();
        self.db.read(move |c| read(c, &uid)).unwrap()
    }

    fn designs_of(&self, task: ItemId) -> Vec<ItemId> {
        self.db.read(move |c| designs_of_task(c, task)).unwrap()
    }

    fn changelog_rows(&self) -> i64 {
        self.db
            .read(|c| Ok(c.query_row("SELECT count(*) FROM changelog", [], |r| r.get(0))?))
            .unwrap()
    }
}

/// The hole a tag-as-grant would open: a held designer may tag its own task, so the tag must admit
/// nothing. T, tagged `record=B` with no grant, is refused B exactly as before.
#[test]
fn a_record_tag_without_a_grant_admits_nothing() {
    let w = world();
    let (t, b) = (w.t, w.b.clone());
    w.db.write_txn("t", move |c, m| tag::apply(c, m, t, RECORD_FACET, &b))
        .unwrap();
    let e = refusal(w.edit_in(&w.b, &held("designer@a", w.t), insert("r1", " A")));
    assert!(e.contains("is not its design"), "{e}");
    assert!(e.contains("granted to it as a record edit"), "{e}");
}

/// A grant admits exactly its design: not its sibling, its parent, or a design nested under it.
#[test]
fn a_grant_admits_exactly_its_design() {
    let w = world();
    let a = held("designer@a", w.t);
    assert_eq!(w.grant("task:t", &w.b).unwrap(), Granted::New);
    w.edit_in(&w.b, &a, insert("r1", " A1")).unwrap();
    assert!(w.text(&w.b).text.contains("A1"));
    for other in [&w.c, &w.p, &w.n] {
        let e = refusal(w.edit_in(other, &a, insert("0", " A")));
        assert!(e.contains("is not its design"), "{other}: {e}");
    }
    // The sprint's own design is still T's.
    w.edit_in(&w.a, &a, insert("a1", " A")).unwrap();
}

/// With the grant, approved words of B — IMPLEMENTED, staged into B's own finished sprint — are
/// replaced as one pending change holding the removal and the insertion; the author cannot approve
/// it, so its span's reviewer settles it. Without the grant, the same replace is refused.
#[test]
fn a_grant_replaces_approved_words_as_a_pending_change_for_the_reviewer() {
    let w = world();
    let a = held("designer@a", w.t);
    // Granted to U, not T: T is still refused B itself.
    w.grant("task:u", &w.b).unwrap();
    let e = refusal(w.edit_in(&w.b, &a, replace("r1", "R1")));
    assert!(e.contains("is not its design"), "{e}");
    // Granted to T.
    w.grant("task:t", &w.b).unwrap();
    w.edit_in(&w.b, &a, replace("r1", "R1")).unwrap();
    let doc = w.text(&w.b);
    let changes: Vec<&Change> = doc.spans.iter().flat_map(|s| &s.changes).collect();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].removed, "r1");
    assert_eq!(changes[0].added, "R1");
    // Its own author may not approve it (the default strategy refuses a self-approval).
    let who = Approver::Claude("designer@a".into()); // harness-leak: a reviewer kind, not the harness
    let uid = w.b.clone();
    let e = refusal(w.db.write_txn("t", move |c, m| {
        let base = read(&crate::Conn::of(c, m), &uid)?.version.token();
        approve_design(c, m, &uid, &base, None, &who)
    }));
    assert!(e.contains("own author"), "{e}");
    // The approved text is unchanged until the reviewer settles it.
    let span = &doc.spans[0];
    assert_eq!(span.changes.len(), 1);
}

/// Without a grant, approved words of a design the task holds only by nesting are still held to the
/// old rule: replacing them is refused.
#[test]
fn without_a_grant_approved_words_of_a_placed_design_stay_refused() {
    let w = world();
    // T's sprint design A, approved here by the operator, words not staged into T's sprint.
    let a_uid = w.a.clone();
    w.db.write_txn("t", move |c, m| {
        let op = Author::operator();
        let base = read(&crate::Conn::of(c, m), &a_uid)?.version.token();
        let reviewer = Reviewer::Claude; // harness-leak: a reviewer kind, not the harness
        let span = add_span(c, m, &a_uid, &base, "a0 a1 a2", None, reviewer, &op)?
            .span
            .unwrap();
        let base = read(&crate::Conn::of(c, m), &a_uid)?.version.token();
        approve(c, m, &span, &base, &Approver::Operator).map(|_| ())
    })
    .unwrap();
    let e = refusal(w.edit_in(&w.a, &held("designer@a", w.t), replace("a1", "A1")));
    assert!(e.contains("is not its task's"), "{e}");
}

/// The grant never reaches another task's open proposal: U's pending words in B are refused to T,
/// and T may not retract U's change.
#[test]
fn a_grant_never_overwrites_or_retracts_another_tasks_pending_change() {
    let w = world();
    let (a, b) = (held("designer@a", w.t), held("designer@b", w.u));
    w.grant("task:t", &w.b).unwrap();
    w.grant("task:u", &w.b).unwrap();
    w.edit_in(&w.b, &b, insert("r2", " U9")).unwrap();
    let e = refusal(w.edit_in(&w.b, &a, replace("U9", "T9")));
    assert!(e.contains("insert beside it instead"), "{e}");
    assert!(e.contains("U9"), "{e}");
    let doc = w.text(&w.b);
    let change = doc
        .spans
        .iter()
        .flat_map(|s| &s.changes)
        .find(|c| c.added.contains("U9"))
        .unwrap()
        .clone();
    let target = pushback::Target::Change {
        span: change.span.clone(),
        word: change.word.clone(),
    };
    let uid = w.b.clone();
    let e = refusal(w.db.write_txn("t", move |c, m| {
        let base = read(&crate::Conn::of(c, m), &uid)?.version.token();
        pushback::undo_change(c, m, &uid, &base, &target, None, &a)
    }));
    assert!(
        e.contains("may retract only a change written for it"),
        "{e}"
    );
}

/// A task's scope counts the grants of the tasks in it, as it counts the designs made for them: a
/// grant to T's subtask S admits T's designer; an unrelated task's designer is not admitted.
#[test]
fn a_grant_to_a_task_in_scope_counts_and_an_unrelated_one_does_not() {
    let w = world();
    let t = w.t;
    w.db.write_txn("t", move |c, m| {
        task::create(c, m, &NewTask::new("task:s", "S", Under::Parent(t))).map(|_| ())
    })
    .unwrap();
    w.grant("task:s", &w.b).unwrap();
    assert!(w.designs_of(w.t).contains(&w.b_id));
    w.edit_in(&w.b, &held("designer@a", w.t), insert("r1", " A"))
        .unwrap();
    assert!(!w.designs_of(w.u).contains(&w.b_id));
    let e = refusal(w.edit_in(&w.b, &held("designer@b", w.u), insert("r1", " B")));
    assert!(e.contains("is not its design"), "{e}");
}

/// A grant admits the design's text, never its place among designs: moving B under T's own design
/// would bring everything nested under B into T's reach, so nesting and splitting it are refused.
#[test]
fn a_grant_admits_no_restructuring() {
    let w = world();
    let a = held("designer@a", w.t);
    w.grant("task:t", &w.b).unwrap();
    let (b, under, who) = (w.b.clone(), w.a.clone(), a.clone());
    let e = refusal(w.db.write_txn("t", move |c, m| tree::nest(c, m, &b, &under, &who)));
    assert!(e.contains("only as a record edit"), "{e}");
    let (b, who) = (w.b.clone(), a.clone());
    let e = refusal(w.db.write_txn("t", move |c, m| {
        let base = read(&crate::Conn::of(c, m), &b)?.version.token();
        tree::split(c, m, &b, &base, 2, &who)
    }));
    assert!(e.contains("only as a record edit"), "{e}");
    // The operator restructures as before.
    let (b, under) = (w.b.clone(), w.a.clone());
    w.db.write_txn("t", move |c, m| {
        tree::nest(c, m, &b, &under, &Author::operator()).map(|_| ())
    })
    .unwrap();
}

#[test]
fn a_second_grant_writes_nothing() {
    let w = world();
    assert_eq!(w.grant("task:t", &w.b).unwrap(), Granted::New);
    let before = w.changelog_rows();
    assert_eq!(w.grant("task:t", &w.b).unwrap(), Granted::Already);
    assert_eq!(
        w.changelog_rows(),
        before,
        "a second grant is no changelog row"
    );
}

#[test]
fn a_grant_sets_the_record_tag_when_absent() {
    let w = world();
    w.grant("task:t", &w.b).unwrap();
    let t = w.t;
    let tags = w.db.read(move |c| tag::applications(c, t)).unwrap();
    assert_eq!(
        tags.iter()
            .filter(|(f, v)| f == RECORD_FACET && *v == w.b)
            .count(),
        1,
        "{tags:?}"
    );
    // Already tagged: the grant writes no second application.
    let u = w.u;
    let b = w.b.clone();
    w.db.write_txn("t", move |c, m| tag::apply(c, m, u, RECORD_FACET, &b))
        .unwrap();
    w.grant("task:u", &w.b).unwrap();
    let tags = w.db.read(move |c| tag::applications(c, u)).unwrap();
    assert_eq!(tags.iter().filter(|(f, _)| f == RECORD_FACET).count(), 1);
}

#[test]
fn a_grant_is_refused_a_retired_a_history_and_another_repositorys_design() {
    let w = world();
    let c = w.c.clone();
    w.db.write_txn("t", move |conn, m| export::set_history(conn, m, &c, true))
        .unwrap();
    let e = refusal(w.grant("task:t", &w.c));
    assert!(e.contains("flagged history"), "{e}");
    let n = w.n.clone();
    w.db.write_txn("t", move |c, m| retire(c, m, &n).map(|_| ()))
        .unwrap();
    let e = refusal(w.grant("task:t", &w.n));
    assert!(e.contains("is retired"), "{e}");
    let other =
        w.db.write_txn("t", |c, m| {
            ns::ensure(c, m, "repos/elsewhere")?;
            Ok(create(c, m, "elsewhere", "Elsewhere", "e0", &Author::operator())?.uid)
        })
        .unwrap();
    let e = refusal(w.grant("task:t", &other));
    assert!(e.contains("`elsewhere`") && e.contains("`app`"), "{e}");
    assert!(e.contains("within one repository"), "{e}");
    // Neither end may be anything but a task and a design.
    let e = refusal(w.grant(&w.a, &w.b));
    assert!(e.contains("not a task"), "{e}");
    let e = refusal(w.grant("task:t", "task:u"));
    assert!(e.contains("not a design"), "{e}");
    assert!(w
        .db
        .read(|c| granted_for(c, ItemId::new(1)))
        .unwrap()
        .is_empty());
}

/// `jkb undo` of the grant's transaction removes the row, and with it the design from the task's.
#[test]
fn undoing_a_grant_takes_the_design_back() {
    let w = world();
    w.grant("task:t", &w.b).unwrap();
    assert!(w.designs_of(w.t).contains(&w.b_id));
    w.db.write_txn("t", crate::undo::undo_last).unwrap();
    assert!(!w.designs_of(w.t).contains(&w.b_id));
    let rows: i64 =
        w.db.read(|c| {
            Ok(
                c.query_row("SELECT count(*) FROM design_record_grants", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(rows, 0);
    let e = refusal(w.edit_in(&w.b, &held("designer@a", w.t), insert("r1", " A")));
    assert!(e.contains("is not its design"), "{e}");
}
