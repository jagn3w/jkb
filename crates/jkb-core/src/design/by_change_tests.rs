//! Approving a design by its changes ([`super::approve_design`]): the whole design as read, one
//! change by its handle, new text given its span, and every refusal the version read implies.

use super::{
    add_span, approve, approve_design, create, edit, read, spans, Approver, Change,
    ChangesApproved, DesignText, Edit, Reviewer, Settled, SpanState,
};
use crate::{Db, Result};

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

fn design(db: &Db, body: &str) -> String {
    let body = body.to_owned();
    db.write_txn("t", move |c, m| {
        create(
            c,
            m,
            "jkb",
            "Factory",
            &body,
            &crate::design::Author::operator(),
        )
    })
    .unwrap()
    .uid
}

fn cat(db: &Db, uid: &str) -> DesignText {
    let uid = uid.to_owned();
    db.read(move |c| read(c, &uid)).unwrap()
}

fn token(db: &Db, uid: &str) -> String {
    cat(db, uid).version.token()
}

/// A span over `quote`, approved by the operator at the version read now.
fn approved_span(db: &Db, uid: &str, quote: &str, reviewer: Reviewer) -> String {
    let (u, base, quote) = (uid.to_owned(), token(db, uid), quote.to_owned());
    let span = db
        .write_txn("t", move |c, m| {
            add_span(
                c,
                m,
                &u,
                &base,
                &quote,
                None,
                reviewer,
                &crate::design::Author::operator(),
            )
        })
        .unwrap()
        .span
        .unwrap();
    let (s, base) = (span.clone(), token(db, uid));
    db.write_txn("t", move |c, m| {
        approve(c, m, &s, &base, &Approver::Operator)
    })
    .unwrap();
    span
}

fn replace(db: &Db, uid: &str, find: &str, with: &str) {
    let (u, base) = (uid.to_owned(), token(db, uid));
    let e = Edit::Replace {
        find: find.to_owned(),
        occurrence: None,
        with: with.to_owned(),
    };
    db.write_txn("t", move |c, m| {
        edit(c, m, &u, &base, &e, &crate::design::Author::operator())
    })
    .unwrap();
}

fn insert_after(db: &Db, uid: &str, find: &str, text: &str) {
    let (u, base) = (uid.to_owned(), token(db, uid));
    let e = Edit::InsertAfter {
        find: find.to_owned(),
        occurrence: None,
        text: text.to_owned(),
    };
    db.write_txn("t", move |c, m| {
        edit(c, m, &u, &base, &e, &crate::design::Author::operator())
    })
    .unwrap();
}

fn approve_at(
    db: &Db,
    uid: &str,
    base: &str,
    change: Option<&str>,
    who: Approver,
) -> Result<Settled<ChangesApproved>> {
    let (u, base, change) = (uid.to_owned(), base.to_owned(), change.map(str::to_owned));
    db.write_txn("t", move |c, m| {
        approve_design(c, m, &u, &base, change.as_deref(), &who)
    })
}

fn changes(db: &Db, uid: &str) -> Vec<Change> {
    cat(db, uid)
        .spans
        .into_iter()
        .flat_map(|s| s.changes)
        .collect()
}

/// How many non-whitespace units read PROPOSED.
fn proposed(db: &Db, uid: &str) -> u64 {
    cat(db, uid).state_counts().proposed
}

#[test]
fn approving_a_design_approves_every_change_read_and_gives_new_text_its_span() {
    let db = db();
    let uid = design(&db, "Intro.\n\nThe app writes via ops.\n\nTail.");
    let span = approved_span(&db, &uid, "The app writes via ops.", Reviewer::Operator);
    replace(&db, &uid, "via ops", "via the daemon");
    insert_after(&db, &uid, "Tail.", "\n\nA new paragraph.\n");
    assert_eq!(changes(&db, &uid).len(), 1);
    assert!(proposed(&db, &uid) > 0);

    let base = token(&db, &uid);
    let Settled::Now(done) = approve_at(&db, &uid, &base, None, Approver::Operator).unwrap() else {
        panic!("approved nothing");
    };
    assert_eq!(proposed(&db, &uid), 0, "{:?}", cat(&db, &uid));
    assert!(changes(&db, &uid).is_empty());
    // "Intro." and "Tail.\n\nA new paragraph." — each run trimmed, the blank lines between spans
    // no change at all.
    assert_eq!(done.made.len(), 2, "{done:?}");
    let views = cat(&db, &uid).spans;
    let made: Vec<_> = views
        .iter()
        .filter(|v| done.made.contains(&v.uid))
        .collect();
    let texts: Vec<&str> = made.iter().map(|v| v.text.as_str()).collect();
    assert_eq!(texts, ["Intro.", "Tail.\n\nA new paragraph."]);
    assert!(made
        .iter()
        .all(|v| v.reviewer == Reviewer::Operator && v.state == SpanState::Approved));
    assert!(done.spans.iter().any(|v| v.uid == span));
    // Nothing left: the same read answers so, never re-approving.
    assert_eq!(
        approve_at(&db, &uid, &base, None, Approver::Operator).unwrap(),
        Settled::Already
    );
}

#[test]
fn new_text_approved_by_claude_names_claude_and_an_operator_change_refuses_it_all() {
    let db = db();
    let uid = design(&db, "Kept words.");
    let who = || Approver::Claude("coordinator".to_owned());
    let base = token(&db, &uid);
    let Settled::Now(done) = approve_at(&db, &uid, &base, None, who()).unwrap() else {
        panic!("approved nothing");
    };
    let [v] = &done.spans[..] else {
        panic!("one span: {done:?}");
    };
    assert_eq!(
        (v.reviewer, v.state, v.approved_by.as_deref()),
        (Reviewer::Claude, SpanState::Approved, Some("coordinator"))
    );

    // A change in a passage naming the operator is the operator's: Claude's approval of the whole
    // design is refused, and nothing of it — not the new text either — is written.
    let other = design(&db, "Operator words.");
    approved_span(&db, &other, "Operator words.", Reviewer::Operator);
    replace(&db, &other, "words", "terms");
    insert_after(&db, &other, "terms.", " More.");
    let base = token(&db, &other);
    let before = cat(&db, &other);
    let err = approve_at(&db, &other, &base, None, who()).unwrap_err();
    assert!(err.to_string().contains("operator"), "{err}");
    assert_eq!(cat(&db, &other), before);
}

#[test]
fn a_change_handle_names_the_same_change_after_others_are_approved() {
    let db = db();
    let uid = design(&db, "One two three four five.");
    approved_span(&db, &uid, "One two three four five.", Reviewer::Operator);
    replace(&db, &uid, "two", "2");
    replace(&db, &uid, "four", "4");
    let base = token(&db, &uid);
    let read = changes(&db, &uid);
    let [first, second] = &read[..] else {
        panic!("two changes: {read:?}");
    };
    // The second first, then the first — with the same read, as a reviewer walking the list does.
    // Approving one does not move the version, so a list position would now name another change.
    let Settled::Now(done) =
        approve_at(&db, &uid, &base, Some(&second.handle()), Approver::Operator).unwrap()
    else {
        panic!("approved nothing");
    };
    assert_eq!(done.spans[0].changes.len(), 1);
    assert_eq!(done.spans[0].changes[0].handle(), first.handle());
    assert_eq!(token(&db, &uid), base, "an approval writes no text");
    assert_eq!(
        approve_at(&db, &uid, &base, Some(&second.handle()), Approver::Operator).unwrap(),
        Settled::Already,
        "a settled handle answers so"
    );
    approve_at(&db, &uid, &base, Some(&first.handle()), Approver::Operator).unwrap();
    assert!(changes(&db, &uid).is_empty());
    assert_eq!(proposed(&db, &uid), 0);

    // A handle of another design's span is refused, never approved through this one.
    let other = design(&db, "Elsewhere words.");
    approved_span(&db, &other, "Elsewhere words.", Reviewer::Operator);
    replace(&db, &other, "words", "terms");
    let theirs = changes(&db, &other).remove(0).handle();
    let err = approve_at(
        &db,
        &uid,
        &token(&db, &uid),
        Some(&theirs),
        Approver::Operator,
    )
    .unwrap_err();
    assert!(err.to_string().contains("not of"), "{err}");
    let err = approve_at(&db, &uid, &base, Some("nonsense"), Approver::Operator).unwrap_err();
    assert!(err.to_string().contains("handle"), "{err}");
}

#[test]
fn a_change_edited_since_the_read_is_refused_as_stale() {
    let db = db();
    let uid = design(&db, "Alpha beta gamma.");
    approved_span(&db, &uid, "Alpha beta gamma.", Reviewer::Operator);
    replace(&db, &uid, "beta", "BETA");
    let base = token(&db, &uid);
    let handle = changes(&db, &uid).remove(0).handle();
    // The change grows after it was read: its words are no longer the words read.
    insert_after(&db, &uid, "BETA", "!");
    for change in [Some(handle.as_str()), None] {
        let err = approve_at(&db, &uid, &base, change, Approver::Operator).unwrap_err();
        assert!(
            err.to_string().contains("version you read"),
            "{change:?}: {err}"
        );
    }
    assert_eq!(changes(&db, &uid).len(), 1);
}

#[test]
fn new_text_typed_into_after_the_read_is_refused() {
    let db = db();
    let uid = design(&db, "Fresh text here.");
    let base = token(&db, &uid);
    insert_after(&db, &uid, "Fresh ", "unread ");
    let err = approve_at(&db, &uid, &base, None, Approver::Operator).unwrap_err();
    assert!(err.to_string().contains("version you read"), "{err}");
    let uid2 = uid.clone();
    assert!(
        db.read(move |c| spans(c, &uid2)).unwrap().is_empty(),
        "a refused approval makes no span"
    );
    // Read again, it is approved — the unread words with it, now read.
    let base = token(&db, &uid);
    approve_at(&db, &uid, &base, None, Approver::Operator).unwrap();
    assert_eq!(proposed(&db, &uid), 0);
}

#[test]
fn a_change_approved_since_the_read_is_passed_over() {
    let db = db();
    let uid = design(&db, "One two three.\n\nLoose words.");
    approved_span(&db, &uid, "One two three.", Reviewer::Operator);
    replace(&db, &uid, "two", "2");
    replace(&db, &uid, "three", "3");
    let base = token(&db, &uid);
    let first = changes(&db, &uid).remove(0).handle();
    approve_at(&db, &uid, &base, Some(&first), Approver::Operator).unwrap();
    let Settled::Now(done) = approve_at(&db, &uid, &base, None, Approver::Operator).unwrap() else {
        panic!("approved nothing");
    };
    assert_eq!(done.made.len(), 1, "{done:?}");
    assert_eq!(proposed(&db, &uid), 0);
}

#[test]
fn a_never_approved_span_is_approved_whole() {
    let db = db();
    let uid = design(&db, "Marked for Claude.");
    let (u, base) = (uid.clone(), token(&db, &uid));
    let span = db
        .write_txn("t", move |c, m| {
            add_span(
                c,
                m,
                &u,
                &base,
                "Marked for Claude.",
                None,
                Reviewer::Claude,
                &crate::design::Author::operator(),
            )
        })
        .unwrap()
        .span
        .unwrap();
    let base = token(&db, &uid);
    let Settled::Now(done) = approve_at(
        &db,
        &uid,
        &base,
        None,
        Approver::Claude("reviewer".to_owned()),
    )
    .unwrap() else {
        panic!("approved nothing");
    };
    assert!(done.made.is_empty(), "{done:?}");
    assert_eq!(done.spans[0].uid, span);
    assert_eq!(done.spans[0].state, SpanState::Approved);
}
