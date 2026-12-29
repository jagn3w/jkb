//! Authorship, the task-held passage check and self-approval (the strategy-held design edits
//! design): who wrote each word is recorded per stored update and survives compaction; a held
//! author writes only its task's design and replaces only its task's words; and an approval by one
//! of a change's own authors is refused, marked or allowed by the strictest policy of the tasks the
//! words were written for.

// The fixtures name principals and tasks by one letter (`a`, `b`, `t`, `u`), as the design does, and
// a forged update's yrs imports sit beside the steps that use them.
#![allow(clippy::many_single_char_names, clippy::items_after_statements)]

use jkb_types::ItemId;
use proptest::prelude::*;
use yrs::Text as _;

use super::*;
use crate::plan::{self, stage};
use crate::roles::Role;
use crate::task::{self, NewTask, Under};
use crate::workflow::store::{self as wf, Actor};
use crate::workflow::strategy::{preset, SelfApproval};
use crate::{item, ns, Db};

/// A design in repo `app` whose whole body is one span naming Claude as its reviewer, approved by the
/// operator, with a two-step plan and a task under each step: T under the first, U under the second.
struct World {
    db: Db,
    design: String,
    design_id: ItemId,
    span: String,
    steps: [ItemId; 2],
    t: ItemId,
    u: ItemId,
}

const BODY: &str = "w0 w1 w2 w3 w4 w5 w6 w7";

fn world() -> World {
    world_with(true)
}

/// [`world`], its span approved by the operator or — with `approved` false — left PROPOSED.
fn world_with(approved: bool) -> World {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| ns::ensure(c, m, "repos/app").map(|_| ()))
        .unwrap();
    let (design, design_id, steps, t, u) = db
        .write_txn("t", |c, m| {
            let d = create(c, m, "app", "Authored", BODY, &Author::operator())?.uid;
            let p = plan::create(c, m, &d, "Plan", &["one".to_owned(), "two".to_owned()])?;
            let s0 = item::id_for_uid(c, &p.steps[0].uid)?.unwrap();
            let s1 = item::id_for_uid(c, &p.steps[1].uid)?.unwrap();
            let t = task::create(c, m, &NewTask::new("task:t", "T", Under::Parent(s0)))?;
            let u = task::create(c, m, &NewTask::new("task:u", "U", Under::Parent(s1)))?;
            Ok((d.clone(), design_id(c, &d)?, [s0, s1], t, u))
        })
        .unwrap();
    let w = World {
        db,
        design,
        design_id,
        span: String::new(),
        steps,
        t,
        u,
    };
    let span = w
        .write(|c, m, uid| {
            add_span(
                c,
                m,
                uid,
                &read(&crate::Conn::of(c, m), uid)?.version.token(),
                BODY,
                None,
                Reviewer::Claude,
                &Author::operator(),
            )
        })
        .unwrap()
        .span
        .unwrap();
    if approved {
        let base = w.token();
        let s = span.clone();
        w.db.write_txn("t", move |c, m| {
            approve(c, m, &s, &base, &Approver::Operator)
        })
        .unwrap();
    }
    World { span, ..w }
}

impl World {
    fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Connection, &WriteMeta, &str) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let uid = self.design.clone();
        self.db.write_txn("t", move |c, m| f(c, m, &uid))
    }

    fn token(&self) -> String {
        let uid = self.design.clone();
        self.db
            .read(move |c| read(c, &uid))
            .unwrap()
            .version
            .token()
    }

    fn doc(&self) -> DesignText {
        let uid = self.design.clone();
        self.db.read(move |c| read(c, &uid)).unwrap()
    }

    fn edit_as(&self, who: &Author, e: Edit) -> Result<Written> {
        let (base, who) = (self.token(), who.clone());
        self.write(move |c, m, uid| edit(c, m, uid, &base, &e, &who))
    }

    fn approve_all(&self, who: &str) -> Result<Settled<ChangesApproved>> {
        let (base, who) = (self.token(), Approver::Claude(who.to_owned()));
        self.write(move |c, m, uid| approve_design(c, m, uid, &base, None, &who))
    }

    fn approve_all_as(&self, who: Approver) -> Result<Settled<ChangesApproved>> {
        let base = self.token();
        self.write(move |c, m, uid| approve_design(c, m, uid, &base, None, &who))
    }

    fn pin(&self, task: ItemId, strategy: &str) {
        let s = strategy.to_owned();
        self.db
            .write_txn("t", move |c, m| {
                let op = Actor {
                    roles: vec![Role::Operator],
                    principal: "operator".into(),
                    session: None,
                };
                wf::set_strategy(c, m, task, &s, &op).map(|_| ())
            })
            .unwrap();
    }

    /// Define `allowing`: the default preset, allowing a self-approval.
    fn define_allowing(&self) {
        self.db
            .write_txn("t", |c, m| {
                let mut spec = preset("design-reviewed").unwrap();
                spec.attributes.self_approval = SelfApproval::Allow;
                wf::define(
                    c,
                    m,
                    "allowing",
                    "Lets an author approve its own change.",
                    &spec,
                )
                .map(|_| ())
            })
            .unwrap();
    }

    fn authors_of(&self, quote: &str) -> Vec<String> {
        let (design, quote, uid) = (self.design_id, quote.to_owned(), self.design.clone());
        self.db
            .read(move |c| {
                let (doc, _) = load(c, design_id(c, &uid)?)?;
                let text = doc.text();
                let at = text.find(&quote).unwrap();
                let s = crdt::byte_to_utf16(&text, at)?;
                let e = crdt::byte_to_utf16(&text, at + quote.len())?;
                let mut ids = yrs::IdSet::new();
                for id in doc.ids(s, e) {
                    ids.insert(id, 1);
                }
                Ok(authors(c, design, &ids)?
                    .into_iter()
                    .map(|(p, _)| p)
                    .collect())
            })
            .unwrap()
    }

    fn authorship_rows(&self) -> i64 {
        let id = self.design_id;
        self.db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM design_authorship WHERE design_id = ?1",
                    [id.get()],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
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

#[test]
fn every_append_records_its_author_and_compaction_keeps_the_record() {
    let w = world();
    // The creation (seq 0) and its body, the span's anchors: three rows so far.
    assert_eq!(w.authorship_rows(), 3);
    let a = held("designer@a", w.t);
    w.edit_as(&a, insert("w1", " Z1")).unwrap();
    assert_eq!(w.authorship_rows(), 4);
    assert_eq!(w.authors_of("Z1"), ["designer@a"]);
    assert_eq!(w.authors_of("w0"), ["operator"]);
    // An apply records its writer too.
    let (state, _) = {
        let uid = w.design.clone();
        w.db.read(move |c| super::state(c, &uid, None)).unwrap()
    };
    let peer = Crdt::new();
    peer.apply(&state).unwrap();
    let len = crdt::utf16_len(&peer.text()).unwrap();
    let ((), update) = peer
        .change(|txn, body, _| {
            body.insert(txn, len, " Z9");
            Ok(())
        })
        .unwrap();
    let (update, b) = (update.unwrap(), held("designer@b", w.u));
    w.write(move |c, m, uid| apply(c, m, uid, &update, &b))
        .unwrap();
    assert_eq!(w.authors_of("Z9"), ["designer@b"]);
    // An undo is the operator's forward update: a row added, none deleted.
    let before = w.authorship_rows();
    w.db.write_txn("t", crate::undo::undo_last).unwrap();
    assert_eq!(w.authorship_rows(), before + 1);
    assert_eq!(w.authors_of("w0"), ["operator"]);
    let uid = w.design.clone();
    w.db.write_txn("t", move |c, m| compact(c, m, &uid))
        .unwrap();
    assert_eq!(
        w.authorship_rows(),
        before + 1,
        "a compaction deletes no authorship"
    );
    assert_eq!(w.authors_of("Z1"), ["designer@a"]);
}

/// A caller of `design.apply` chooses its Yjs client id, so it can write under another writer's. The
/// record is per stored update and per principal: the forger is added as an author, never put in
/// another's place.
#[test]
fn an_apply_forging_another_writers_client_id_records_both_principals() {
    let w = world();
    let b = held("designer@b", w.u);
    w.edit_as(&b, insert("w2", " XYZ")).unwrap();
    let uid = w.design.clone();
    let (state, _) = w.db.read(move |c| super::state(c, &uid, None)).unwrap();
    use yrs::updates::decoder::Decode as _;
    use yrs::{GetString as _, IndexedSequence as _, ReadTxn as _, Transact as _};
    // B's client id: the one its words were written under.
    let client = {
        let doc = yrs::Doc::new();
        let body = doc.get_or_insert_text("body");
        let mut txn = doc.transact_mut();
        txn.apply_update(yrs::Update::decode_v1(&state).unwrap())
            .unwrap();
        let text = body.get_string(&txn);
        let at = crdt::byte_to_utf16(&text, text.find("XYZ").unwrap()).unwrap();
        body.sticky_index(&txn, at, yrs::Assoc::After)
            .and_then(|s| s.id().copied())
            .unwrap()
            .client
    };
    // The forger's document writes under B's client id: it deletes B's words and adds its own.
    let forged = yrs::Doc::with_client_id(client.get());
    let body = forged.get_or_insert_text("body");
    {
        let mut txn = forged.transact_mut();
        txn.apply_update(yrs::Update::decode_v1(&state).unwrap())
            .unwrap();
    }
    let before = forged.transact().state_vector();
    {
        let mut txn = forged.transact_mut();
        let text = body.get_string(&txn);
        let at = crdt::byte_to_utf16(&text, text.find(" XYZ").unwrap()).unwrap();
        body.remove_range(&mut txn, at, 4);
        let end = crdt::utf16_len(&body.get_string(&txn)).unwrap();
        body.insert(&mut txn, end, " QQ");
    }
    let update = forged.transact().encode_state_as_update_v1(&before);
    // Unheld, so only the record is under test here.
    let a = Author::for_principal("designer@a", None, false);
    w.write(move |c, m, uid| apply(c, m, uid, &update, &a))
        .unwrap();
    assert_eq!(w.authors_of("QQ"), ["designer@a"], "the forger, not B");
    // B inserted the removed words, A deleted them: both are their authors.
    let design = w.design_id;
    let removed = w
        .db
        .read(move |c| {
            let rows = c
                .prepare("SELECT principal, inserted, deleted FROM design_authorship WHERE design_id = ?1")?
                .query_map([design.get()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, Vec<u8>>(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    let b_inserted = {
        use yrs::updates::decoder::Decode as _;
        removed
            .iter()
            .filter(|(p, _, _)| p == "designer@b")
            .map(|(_, i, _)| yrs::IdSet::decode_v1(i).unwrap())
            .fold(yrs::IdSet::new(), |a, b| a.merge(&b))
    };
    let got = w.db.read(move |c| authors(c, design, &b_inserted)).unwrap();
    let names: Vec<&str> = got.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(names, ["designer@b", "designer@a"]);
}

#[test]
fn a_held_author_replaces_its_tasks_words_and_inserts_anywhere_in_its_design() {
    let w = world();
    let a = held("designer@a", w.t);
    // An insertion anywhere in T's design.
    w.edit_as(&a, insert("w5", " A5")).unwrap();
    // Words written for T, replaced.
    w.edit_as(&a, replace("A5", "A6")).unwrap();
    // Words staged into T's step, replaced: the whole span is staged into step one.
    let (s, step) = (w.span.clone(), w.steps[0]);
    w.db.write_txn("t", move |c, m| {
        let step_uid = item::get(c, step)?.unwrap().uid;
        stage(c, m, &s, &step_uid).map(|_| ())
    })
    .unwrap();
    w.edit_as(&a, replace("w3", "W3")).unwrap();
    assert!(w.doc().text.contains("W3"));
}

#[test]
fn a_held_author_is_refused_another_tasks_words_unstaged_words_and_another_design() {
    let w = world();
    let (a, b) = (held("designer@a", w.t), held("designer@b", w.u));
    w.edit_as(&b, insert("w2", " B2")).unwrap();
    let e = refusal(w.edit_as(&a, replace("B2", "A2")));
    assert!(e.contains("is not its task's"), "{e}");
    assert!(e.contains("B2"), "the refusal names the quote: {e}");
    // The operator's words, unstaged.
    let e = refusal(w.edit_as(&a, replace("w4", "A4")));
    assert!(e.contains("is not its task's"), "{e}");
    // Words staged into U's step are U's, not T's.
    let (s, step) = (w.span.clone(), w.steps[1]);
    w.db.write_txn("t", move |c, m| {
        let step_uid = item::get(c, step)?.unwrap().uid;
        stage(c, m, &s, &step_uid).map(|_| ())
    })
    .unwrap();
    let e = refusal(w.edit_as(&a, replace("w4", "A4")));
    assert!(e.contains("is not its task's"), "{e}");
    w.edit_as(&b, replace("w4", "B4")).unwrap();
    // Any edit of a design that is not T's.
    let other =
        w.db.write_txn("t", |c, m| {
            create(c, m, "app", "Elsewhere", "Other text.", &Author::operator())
        })
        .unwrap()
        .uid;
    let (base, a2) = (
        {
            let o = other.clone();
            w.db.read(move |c| read(c, &o)).unwrap().version.token()
        },
        a.clone(),
    );
    let e = refusal(w.db.write_txn("t", move |c, m| {
        edit(c, m, &other, &base, &insert("Other", " A"), &a2)
    }));
    assert!(e.contains("is not its design"), "{e}");
    // The operator is held to nothing.
    w.edit_as(&Author::operator(), replace("B4", "O4")).unwrap();
}

/// A record task is placed under a sprint of the design its record edit targets, or of a design
/// that one is nested under: the designer held to it writes the nested design as it would its
/// step's own (inserting anywhere, replacing only its task's words), and is still refused a
/// design nested under another.
#[test]
fn a_held_designer_writes_a_design_nested_under_its_steps_design() {
    let w = world();
    let a = held("designer@a", w.t);
    let parent = w.design.clone();
    let (nested, elsewhere_child) =
        w.db.write_txn("t", move |c, m| {
            let op = Author::operator();
            let nested = create(c, m, "app", "Nested", "n0 n1 n2", &op)?.uid;
            tree::nest(c, m, &nested, &parent, &op)?;
            let other = create(c, m, "app", "Elsewhere", "Other text.", &op)?.uid;
            let child = create(c, m, "app", "Elsewhere child", "e0 e1", &op)?.uid;
            tree::nest(c, m, &child, &other, &op)?;
            Ok((nested, child))
        })
        .unwrap();
    let edit_in = |uid: &str, who: &Author, e: Edit| {
        let (uid, who) = (uid.to_owned(), who.clone());
        w.db.write_txn("t", move |c, m| {
            let base = read(c, &uid)?.version.token();
            edit(c, m, &uid, &base, &e, &who)
        })
    };
    // Inserted anywhere in the nested design, and its own words replaced.
    edit_in(&nested, &a, insert("n1", " A1")).unwrap();
    edit_in(&nested, &a, replace("A1", "A2")).unwrap();
    // The operator's unstaged words there are not its task's: it inserts beside them instead.
    let e = refusal(edit_in(&nested, &a, replace("n2", "A3")));
    assert!(e.contains("is not its task's"), "{e}");
    // A design nested under another design is not its design.
    let e = refusal(edit_in(&elsewhere_child, &a, insert("e0", " A")));
    assert!(e.contains("is not its design"), "{e}");
    let nested_text = w.db.read(move |c| read(c, &nested)).unwrap().text;
    assert!(nested_text.contains("A2"), "{nested_text}");
}

#[test]
fn a_held_author_retracts_only_a_change_written_for_its_task() {
    let w = world();
    let (a, b) = (held("designer@a", w.t), held("designer@b", w.u));
    w.edit_as(&b, insert("w2", " B2")).unwrap();
    let change = w.doc().spans[0].changes[0].clone();
    let target = pushback::Target::Change {
        span: change.span.clone(),
        word: change.word.clone(),
    };
    let (base, t2, a2) = (w.token(), target.clone(), a.clone());
    let e =
        refusal(w.write(move |c, m, uid| pushback::undo_change(c, m, uid, &base, &t2, None, &a2)));
    assert!(
        e.contains("may retract only a change written for it"),
        "{e}"
    );
    let base = w.token();
    w.write(move |c, m, uid| pushback::undo_change(c, m, uid, &base, &target, None, &b))
        .unwrap();
    assert!(!w.doc().text.contains("B2"));
}

/// A design made for a task — its creation names the task — is that task's to write: the designer
/// whose deliverable is a new design creates it, then edits and spans it.
#[test]
fn a_design_made_for_a_task_is_that_tasks_to_edit_and_span() {
    let w = world();
    let a = held("designer@a", w.t);
    let a2 = a.clone();
    let made =
        w.db.write_txn("t", move |c, m| {
            create(c, m, "app", "New for T", "First words.", &a2)
        })
        .unwrap()
        .uid;
    let base = {
        let m = made.clone();
        w.db.read(move |c| read(c, &m)).unwrap().version.token()
    };
    let (m2, a3, b2) = (made.clone(), a.clone(), base.clone());
    w.db.write_txn("t", move |c, m| {
        edit(c, m, &m2, &b2, &replace("First", "Opening"), &a3)
    })
    .unwrap();
    let base = {
        let m = made.clone();
        w.db.read(move |c| read(c, &m)).unwrap().version.token()
    };
    let (m2, a3) = (made.clone(), a.clone());
    w.db.write_txn("t", move |c, m| {
        add_span(
            c,
            m,
            &m2,
            &base,
            "Opening words.",
            None,
            Reviewer::Claude,
            &a3,
        )
    })
    .unwrap();
    // Not U's.
    let b = held("designer@b", w.u);
    let base = {
        let m = made.clone();
        w.db.read(move |c| read(c, &m)).unwrap().version.token()
    };
    let e = refusal(w.db.write_txn("t", move |c, m| {
        edit(c, m, &made, &base, &insert("Opening", " B"), &b)
    }));
    assert!(e.contains("is not its design"), "{e}");
}

#[test]
fn refuse_turns_an_author_away_on_every_approve_path() {
    let w = world();
    let a = held("designer@a", w.t);
    w.edit_as(&a, insert("w1", " A1")).unwrap();
    // All changes.
    let e = refusal(w.approve_all("designer@a"));
    assert!(
        e.contains("refuses a change approved by its own author"),
        "{e}"
    );
    assert!(e.contains("design-reviewed"), "names the strategy: {e}");
    // One change, by its handle.
    let c = w.doc().spans[0].changes[0].clone();
    let (base, h) = (w.token(), c.handle());
    let e = refusal(w.write(move |c, m, uid| {
        approve_design(
            c,
            m,
            uid,
            &base,
            Some(&h),
            &Approver::Claude("designer@a".into()),
        )
    }));
    assert!(e.contains("own author"), "{e}");
    // The span, approved whole.
    let (base, s) = (w.token(), w.span.clone());
    let e = refusal(w.db.write_txn("t", move |c, m| {
        approve(c, m, &s, &base, &Approver::Claude("designer@a".into()))
    }));
    assert!(e.contains("own author"), "{e}");
    // New text no span covers, given its span by the approval.
    let free = Author::for_principal("designer@a", None, false);
    let uid = w.design.clone();
    w.db.write_txn("t", move |c, m| {
        let base = read(c, &uid)?.version.token();
        let len = crdt::utf16_len(&read(c, &uid)?.text)?;
        let _ = len;
        edit(
            c,
            m,
            &uid,
            &base,
            &insert("w7", "\n\nTrailing words."),
            &free,
        )
    })
    .unwrap();
    let e = refusal(w.approve_all("designer@a"));
    assert!(e.contains("own author"), "{e}");
    // Someone else approves it all.
    assert!(matches!(w.approve_all("reviewer@r"), Ok(Settled::Now(_))));
}

#[test]
fn mark_allows_the_author_and_a_non_author_confirms_it() {
    let w = world();
    w.pin(w.t, "autonomous");
    let a = held("designer@a", w.t);
    w.edit_as(&a, insert("w1", " A1")).unwrap();
    let Settled::Now(done) = w.approve_all("designer@a").unwrap() else {
        panic!("approved nothing");
    };
    assert_eq!(done.confirmed, 0);
    let marks = w.doc().self_approved;
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert_eq!(marks[0].approved_by, "designer@a");
    assert_eq!(marks[0].authors, ["designer@a"]);
    assert_eq!(marks[0].added, " A1");
    assert!(
        w.doc().spans[0].changes.is_empty(),
        "a marked change is approved"
    );
    // The author approving again clears nothing.
    assert!(matches!(w.approve_all("designer@a"), Ok(Settled::Already)));
    assert_eq!(w.doc().self_approved.len(), 1);
    // Someone else's approval confirms it.
    let Settled::Now(done) = w.approve_all("reviewer@r").unwrap() else {
        panic!("confirmed nothing");
    };
    assert_eq!(done.confirmed, 1);
    assert!(w.doc().self_approved.is_empty());
}

#[test]
fn the_operator_is_exempt_and_always_confirms() {
    let w = world();
    // The operator's own change, approved by the operator.
    w.edit_as(&Author::operator(), insert("w1", " O1")).unwrap();
    assert!(matches!(
        w.approve_all_as(Approver::Operator),
        Ok(Settled::Now(_))
    ));
    w.pin(w.t, "autonomous");
    w.edit_as(&held("designer@a", w.t), insert("w2", " A2"))
        .unwrap();
    w.approve_all("designer@a").unwrap();
    assert_eq!(w.doc().self_approved.len(), 1);
    let Settled::Now(done) = w.approve_all_as(Approver::Operator).unwrap() else {
        panic!()
    };
    assert_eq!(done.confirmed, 1);
}

#[test]
fn a_change_spanning_two_tasks_takes_the_stricter_policy_and_no_task_takes_the_default() {
    let w = world();
    w.define_allowing();
    w.pin(w.t, "allowing");
    // U stays on the default, which refuses.
    let a = Author::for_principal("designer@a", Some(w.t), false);
    let a_for_u = Author::for_principal("designer@a", Some(w.u), false);
    w.edit_as(&a, insert("w1", " A1")).unwrap();
    w.edit_as(&a_for_u, insert("A1", " A2")).unwrap();
    assert_eq!(
        w.doc().spans[0].changes.len(),
        1,
        "one change, written for two tasks"
    );
    let e = refusal(w.approve_all("designer@a"));
    assert!(e.contains("own author"), "{e}");
    // Allowed alone: T allows.
    let w = world();
    w.define_allowing();
    w.pin(w.t, "allowing");
    w.edit_as(
        &Author::for_principal("designer@a", Some(w.t), false),
        insert("w1", " A1"),
    )
    .unwrap();
    assert!(matches!(w.approve_all("designer@a"), Ok(Settled::Now(_))));
    assert!(w.doc().self_approved.is_empty(), "allow leaves no trace");
    // Words written for no task take the default strategy's policy: refuse.
    let w = world();
    w.edit_as(
        &Author::for_principal("session:s", None, true),
        insert("w1", " S1"),
    )
    .unwrap();
    let e = refusal(w.approve_all("session:s"));
    assert!(e.contains("own author"), "{e}");
}

#[test]
fn undoing_a_marked_approval_takes_its_mark_away() {
    let w = world();
    w.pin(w.t, "autonomous");
    w.edit_as(&held("designer@a", w.t), insert("w1", " A1"))
        .unwrap();
    w.approve_all("designer@a").unwrap();
    assert_eq!(w.doc().self_approved.len(), 1);
    w.db.write_txn("t", crate::undo::undo_last).unwrap();
    assert!(w.doc().self_approved.is_empty());
    assert_eq!(
        w.doc().spans[0].changes.len(),
        1,
        "the change is pending again"
    );
    // A confirmation is undone too.
    w.approve_all("designer@a").unwrap();
    w.approve_all("reviewer@r").unwrap();
    assert!(w.doc().self_approved.is_empty());
    w.db.write_txn("t", crate::undo::undo_last).unwrap();
    assert_eq!(w.doc().self_approved.len(), 1);
}

#[test]
fn a_marked_approved_removal_keeps_its_snapshot_until_confirmed() {
    let w = world();
    w.pin(w.t, "autonomous");
    let a = held("designer@a", w.t);
    w.edit_as(&a, insert("w1", " A1")).unwrap();
    w.approve_all_as(Approver::Operator).unwrap();
    w.edit_as(&a, replace(" A1", "")).unwrap();
    w.approve_all("designer@a").unwrap();
    let marks = w.doc().self_approved;
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert_eq!(
        (marks[0].added.as_str(), marks[0].removed.as_str()),
        ("", " A1")
    );
    assert!(!w.doc().text.contains("A1"));
    w.approve_all("reviewer@r").unwrap();
    assert!(w.doc().self_approved.is_empty());
}

/// New text approved by its author is given its span by the approval and marked whole, by that span;
/// another reviewer confirms it by naming the span where a change's handle would go.
#[test]
fn a_passage_approved_whole_by_its_author_is_confirmed_by_its_span() {
    let w = world();
    w.pin(w.t, "autonomous");
    let free = Author::for_principal("designer@a", Some(w.t), false);
    w.edit_as(&free, insert("w7", "\n\nTrailing words."))
        .unwrap();
    w.approve_all("designer@a").unwrap();
    let marks = w.doc().self_approved;
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert!(
        !marks[0].handle.contains('.'),
        "marked by its span: {}",
        marks[0].handle
    );
    let (base, h) = (w.token(), marks[0].handle.clone());
    let Settled::Now(done) = w
        .write(move |c, m, uid| {
            approve_design(
                c,
                m,
                uid,
                &base,
                Some(&h),
                &Approver::Claude("reviewer@r".into()),
            )
        })
        .unwrap()
    else {
        panic!("confirmed nothing")
    };
    assert_eq!(done.confirmed, 1);
    assert!(w.doc().self_approved.is_empty());
}

/// A split moves words, and re-attributes none: a held author splits only sections whose words are
/// all its task's, and in the children every carried word keeps the principal and task that wrote it.
#[test]
fn a_split_keeps_each_moved_words_authorship_and_holds_its_removal_to_the_passage() {
    let w = world();
    let (a, b) = (held("designer@a", w.t), held("designer@b", w.u));
    let body = "# Top\n\n## One\n\nw0 w1.\n\n## Two\n\nx0 x1.";
    let edit_in = |who: &Author, uid: &str, e: Edit| {
        let (who, uid) = (who.clone(), uid.to_owned());
        w.db.write_txn("t", move |c, m| {
            let base = read(c, &uid)?.version.token();
            edit(c, m, &uid, &base, &e, &who)
        })
    };
    let d =
        w.db.write_txn("t", move |c, m| {
            Ok(create(c, m, "app", "Splits", body, &Author::operator())?.uid)
        })
        .unwrap();
    // Nested under the world's design, so it is T's and U's design too.
    let (dd, world_design) = (d.clone(), w.design.clone());
    w.db.write_txn("t", move |c, m| {
        tree::nest(c, m, &dd, &world_design, &Author::operator()).map(|_| ())
    })
    .unwrap();
    edit_in(&b, &d, insert("w1", " U1")).unwrap();
    edit_in(&a, &d, insert("x1", " T1")).unwrap();
    let split_as = |who: &Author| {
        let (who, d) = (who.clone(), d.clone());
        w.db.write_txn("t", move |c, m| {
            let base = read(c, &d)?.version.token();
            tree::split(c, m, &d, &base, 2, &who)
        })
    };
    // T may not take out sections holding words that are not its task's.
    let e = refusal(split_as(&a));
    assert!(e.contains("is not its task's"), "{e}");
    // The operator splits; each moved word keeps its writer and task.
    let done = split_as(&Author::operator()).unwrap();
    let (one, two) = (done.children[0].uid.clone(), done.children[1].uid.clone());
    let authors_in = |uid: &str, quote: &str| {
        let (uid, quote) = (uid.to_owned(), quote.to_owned());
        w.db.read(move |c| {
            let design = design_id(c, &uid)?;
            let (doc, _) = load(c, design)?;
            let text = doc.text();
            let at = text.find(&quote).unwrap();
            let (s, e) = (
                crdt::byte_to_utf16(&text, at)?,
                crdt::byte_to_utf16(&text, at + quote.len())?,
            );
            let mut ids = yrs::IdSet::new();
            for id in doc.ids(s, e) {
                ids.insert(id, 1);
            }
            authors(c, design, &ids)
        })
        .unwrap()
    };
    assert_eq!(
        authors_in(&one, "U1"),
        [("designer@b".to_owned(), Some(w.u))]
    );
    assert_eq!(
        authors_in(&two, "T1"),
        [("designer@a".to_owned(), Some(w.t))]
    );
    assert_eq!(authors_in(&one, "w0"), [("operator".to_owned(), None)]);
    // U's words are still refused to T in the child; T's own are T's to replace.
    let e = refusal(edit_in(&a, &one, replace("U1", "A1")));
    assert!(e.contains("is not its task's"), "{e}");
    edit_in(&a, &two, replace("T1", "T2")).unwrap();
    edit_in(&b, &one, replace("U1", "U2")).unwrap();
}

/// Approving a PROPOSED passage whole lets go every word deleted in it, so a principal who only
/// deleted words there is one of its authors: a coordinator that deletes "not " and then approves
/// the passage is refused under refuse.
#[test]
fn a_principal_who_only_deleted_words_in_a_passage_does_not_approve_it_whole() {
    let w = world();
    let d =
        w.db.write_txn("t", |c, m| {
            Ok(create(
                c,
                m,
                "app",
                "Claims",
                "It is not good.",
                &Author::operator(),
            )?
            .uid)
        })
        .unwrap();
    let base = {
        let d = d.clone();
        w.db.read(move |c| read(c, &d)).unwrap().version.token()
    };
    let span = {
        let d = d.clone();
        w.db.write_txn("t", move |c, m| {
            add_span(
                c,
                m,
                &d,
                &base,
                "It is not good.",
                None,
                Reviewer::Claude,
                &Author::operator(),
            )
        })
        .unwrap()
        .span
        .unwrap()
    };
    let coordinator = Author::for_principal("session:c", None, false);
    {
        let (d, who) = (d.clone(), coordinator.clone());
        w.db.write_txn("t", move |c, m| {
            let base = read(c, &d)?.version.token();
            edit(c, m, &d, &base, &replace("not ", ""), &who)
        })
        .unwrap();
    }
    let approve_as = |who: &str| {
        let (d, s, who) = (d.clone(), span.clone(), Approver::Claude(who.to_owned()));
        w.db.write_txn("t", move |c, m| {
            let base = read(c, &d)?.version.token();
            approve(c, m, &s, &base, &who)
        })
    };
    let e = refusal(approve_as("session:c"));
    assert!(e.contains("own author"), "{e}");
    approve_as("reviewer@r").unwrap();
}

/// The policies a proptest case pins T and U to.
fn policy_name(p: SelfApproval) -> &'static str {
    match p {
        SelfApproval::Allow => "allowing",
        SelfApproval::Mark => "autonomous",
        SelfApproval::Refuse => "design-reviewed",
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// **The self-approval invariant.** Three principals — one writing for T, one for U, one for no
    /// task — insert or delete words at distinct places in a passage, and after each edit one of them
    /// approves everything pending. The passage starts approved (each edit is a change of its own) or
    /// PROPOSED (its first approval takes it whole: every word in it, the operator's included, and
    /// every word deleted in it so far). An approval is refused or marked exactly when the approver inserted or deleted one
    /// of the ids it approves, and then by the strictest policy of the tasks those ids were written
    /// for (the default strategy's, refuse, for words written for no task).
    #[test]
    fn an_approval_is_refused_or_marked_iff_its_approver_wrote_a_change_it_approves(
        pt in prop::sample::select(SelfApproval::ALL.to_vec()),
        pu in prop::sample::select(SelfApproval::ALL.to_vec()),
        approved_first in any::<bool>(),
        ops in prop::collection::vec((any::<bool>(), 0usize..3, 0usize..3), 1..6),
        // Never after the last word: text added there lands outside the passage, as new text.
        places in Just((0usize..7).collect::<Vec<_>>()).prop_shuffle(),
    ) {
        let w = world_with(approved_first);
        w.define_allowing();
        w.pin(w.t, policy_name(pt));
        w.pin(w.u, policy_name(pu));
        let labels = ["p-t", "p-u", "p-none"];
        let writers = [
            Author::for_principal(labels[0], Some(w.t), false),
            Author::for_principal(labels[1], Some(w.u), false),
            Author::for_principal(labels[2], None, false),
        ];
        // The operator wrote the passage, for no task: approving it whole takes in its words too,
        // under the default strategy's policy.
        const OPERATOR: usize = 3;
        let policy = [pt, pu, SelfApproval::Refuse, SelfApproval::Refuse];
        // The model: who wrote each edit still pending; whether the passage is still PROPOSED (its
        // next approval takes it whole); and each unconfirmed mark's approver and authors.
        let mut pending: Vec<usize> = Vec::new();
        let mut whole = !approved_first;
        let mut marks: Vec<(usize, Vec<usize>)> = Vec::new();
        for (n, (deletes, writer, approver)) in ops.into_iter().enumerate() {
            let at = places[n];
            let e = if deletes {
                replace(&format!("w{at}"), "")
            } else {
                insert(&format!("w{at}"), &format!(" Z{n}"))
            };
            w.edit_as(&writers[writer], e).unwrap();
            pending.push(writer);
            // What each approval of this round admits: the whole passage at once (its authors every
            // pending writer), or each pending edit on its own (its author its writer).
            let admitted: Vec<Vec<usize>> = if whole {
                let mut all = pending.clone();
                all.push(OPERATOR);
                vec![all]
            } else {
                pending.iter().map(|p| vec![*p]).collect()
            };
            let mut refused = false;
            let mut new_marks: Vec<(usize, Vec<usize>)> = Vec::new();
            for authors in &admitted {
                if !authors.contains(&approver) {
                    continue;
                }
                let p = authors
                    .iter()
                    .map(|a| policy[*a])
                    .fold(SelfApproval::Allow, SelfApproval::strictest);
                match p {
                    SelfApproval::Refuse => refused = true,
                    SelfApproval::Mark => {
                        let mut a = authors.clone();
                        a.sort_unstable();
                        a.dedup();
                        new_marks.push((approver, a));
                    }
                    SelfApproval::Allow => {}
                }
            }
            let got = w.approve_all(labels[approver]);
            if refused {
                prop_assert!(got.is_err(), "{:?}", got);
            } else {
                prop_assert!(got.is_ok(), "{:?}", got);
                // Approving everything confirms each mark the approver is not an author of.
                marks.retain(|(_, authors)| authors.contains(&approver));
                marks.extend(new_marks);
                pending.clear();
                whole = false;
            }
            let got: Vec<String> = w
                .doc()
                .self_approved
                .into_iter()
                .map(|m| m.approved_by)
                .collect();
            let want: Vec<String> = marks.iter().map(|(a, _)| labels[*a].to_owned()).collect();
            prop_assert_eq!(got, want);
        }
    }
}

// ---- without work ------------------------------------------------------------------------------

impl World {
    /// [`World::write`] through a meta whose registry is design's alone: no `TASK_PASSAGE`.
    fn write_without_work<T: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Connection, &WriteMeta, &str) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.write(move |c, m, uid| {
            let below = WriteMeta::for_test_with(
                m.txn_id,
                "t",
                crate::Registry::new(&[&super::EXTENSION])?,
            );
            f(c, &below, uid)
        })
    }
}

/// `TASK_PASSAGE` absent, it fails closed: a held author keeps only the designs made for its own
/// task, so an edit of the design its task's plan step belongs to is refused, which work admits.
#[test]
fn without_work_a_held_author_is_refused_its_plans_design() {
    let w = world();
    let a = held("designer@a", w.t);
    let (base, who) = (w.token(), a.clone());
    let e =
        refusal(w.write_without_work(move |c, m, uid| {
            edit(c, m, uid, &base, &insert("w5", " A5"), &who)
        }));
    assert!(e.contains("is not its design"), "{e}");
    w.edit_as(&a, insert("w5", " A5")).unwrap();
}

/// `TASK_PASSAGE` absent, it fails closed: a self-approval is refused, under no strategy, even
/// where the task's own strategy would mark it.
#[test]
fn without_work_a_self_approval_is_refused() {
    let w = world();
    w.pin(w.t, "autonomous");
    let a = held("designer@a", w.t);
    w.edit_as(&a, insert("w1", " A1")).unwrap();
    let (base, who) = (w.token(), Approver::Claude("designer@a".to_owned()));
    let e = refusal(
        w.write_without_work(move |c, m, uid| approve_design(c, m, uid, &base, None, &who)),
    );
    assert!(
        e.contains("refuses a change approved by its own author"),
        "{e}"
    );
    assert!(e.contains(super::self_approval::NO_WORKFLOW), "{e}");
    let Settled::Now(_) = w.approve_all("designer@a").unwrap() else {
        panic!("approved nothing");
    };
}
