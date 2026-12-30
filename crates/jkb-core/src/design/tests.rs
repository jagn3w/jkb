//! Design documents: the version-token edit, the CRDT merge, undo as a forward update, and span
//! state derivation (D53.4–5).

use jkb_types::{ItemId, TaskStatus};
use yrs::Text as _;

use super::*;
use crate::plan::{self, stage};
use crate::{containment, task, Db};

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

fn create(db: &Db, body: &str) -> String {
    let body = body.to_owned();
    db.write_txn("t", move |c, m| {
        super::create(
            c,
            m,
            "jkb",
            "Code Factory",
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

fn text(db: &Db, uid: &str) -> String {
    cat(db, uid).text
}

fn edit_at(db: &Db, uid: &str, base: &str, e: Edit) -> Result<Written> {
    let (uid, base) = (uid.to_owned(), base.to_owned());
    db.write_txn("t", move |c, m| {
        super::edit(c, m, &uid, &base, &e, &crate::design::Author::operator())
    })
}

fn replace(find: &str, with: &str) -> Edit {
    Edit::Replace {
        find: find.to_owned(),
        occurrence: None,
        with: with.to_owned(),
    }
}

fn insert_after(find: &str, text: &str) -> Edit {
    Edit::InsertAfter {
        find: find.to_owned(),
        occurrence: None,
        text: text.to_owned(),
    }
}

fn span(db: &Db, uid: &str, quote: &str, reviewer: Reviewer) -> Result<String> {
    let (uid, base, quote) = (uid.to_owned(), token(db, uid), quote.to_owned());
    db.write_txn("t", move |c, m| {
        add_span(
            c,
            m,
            &uid,
            &base,
            &quote,
            None,
            reviewer,
            &crate::design::Author::operator(),
        )
    })
    .map(|w| w.span.unwrap())
}

/// The design a span belongs to.
fn design_of_span(db: &Db, span: &str) -> String {
    let span = span.to_owned();
    db.read(move |c| span_item(c, &span).map(|(_, _, d)| d))
        .unwrap()
}

/// Approve `span` at the version the reviewer reads now.
fn approve_as(db: &Db, span: &str, who: Approver) -> Result<SpanView> {
    let base = token(db, &design_of_span(db, span));
    approve_at(db, span, &base, who)
}

fn approve_at(db: &Db, span: &str, base: &str, who: Approver) -> Result<SpanView> {
    let (span, base) = (span.to_owned(), base.to_owned());
    db.write_txn("t", move |c, m| approve(c, m, &span, &base, &who))
}

/// An app peer holding the design as it is now.
fn peer_of(db: &Db, uid: &str) -> Crdt {
    let u = uid.to_owned();
    let (state, _) = db.read(move |c| super::state(c, &u, None)).unwrap();
    let peer = Crdt::new();
    peer.apply(&state).unwrap();
    peer
}

fn apply_bytes(db: &Db, uid: &str, bytes: Vec<u8>) -> Result<Written> {
    let u = uid.to_owned();
    db.write_txn("t", move |c, m| {
        apply(c, m, &u, &bytes, &crate::design::Author::operator())
    })
}

fn view_of(db: &Db, design: &str, span: &str) -> SpanView {
    let design = design.to_owned();
    db.read(move |c| spans(c, &design))
        .unwrap()
        .into_iter()
        .find(|v| v.uid == span)
        .unwrap()
}

fn rows(db: &Db, uid: &str) -> i64 {
    let uid = uid.to_owned();
    db.read(move |c| {
        Ok(c.query_row(
            "SELECT COUNT(*) FROM design_updates u JOIN items i ON i.id = u.design_id
              WHERE i.uid = ?1",
            [uid],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

fn undo_last(db: &Db) -> usize {
    db.write_txn("t", crate::undo::undo_last).unwrap()
}

#[test]
fn a_design_reads_back_its_body_with_a_version_token_that_round_trips() {
    let db = db();
    let uid = create(&db, "Hello world.");
    let doc = cat(&db, &uid);
    assert_eq!(doc.text, "Hello world.");
    assert_eq!(doc.title, "Code Factory");
    assert_eq!(doc.version.seq, 1);
    assert_eq!(Version::parse(&doc.version.token()).unwrap(), doc.version);
    let listed = db.read(|c| list(c, Some("jkb"), false)).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].namespace.as_deref(), Some("designs/jkb"));
    assert!(db
        .read(|c| list(c, Some("other"), false))
        .unwrap()
        .is_empty());
}

/// The point of D53.4's correction: an edit resolved against the version Claude read merges with an
/// edit the operator made since, even inside one paragraph, and neither is lost.
#[test]
fn an_edit_against_an_old_version_merges_with_a_newer_edit_to_the_same_paragraph() {
    let db = db();
    let uid = create(&db, "The app reads the database. It writes nothing.");
    let base = token(&db, &uid);
    // The operator, since: a word added near the start of the paragraph.
    edit_at(&db, &uid, &base, replace("The app", "The desktop app")).unwrap();
    // Claude, against the version it read: a change near the end of the same paragraph.
    let w = edit_at(
        &db,
        &uid,
        &base,
        replace("writes nothing", "writes through ops"),
    )
    .unwrap();
    assert_eq!(w.seq, Some(3));
    assert_eq!(
        text(&db, &uid),
        "The desktop app reads the database. It writes through ops."
    );
}

#[test]
fn a_quote_missing_or_ambiguous_in_the_base_is_refused_and_occurrence_picks_one() {
    let db = db();
    let uid = create(&db, "one two one two");
    let base = token(&db, &uid);
    let e = edit_at(&db, &uid, &base, replace("three", "x")).unwrap_err();
    assert!(e.to_string().contains("not in the version you read"), "{e}");
    let e = edit_at(&db, &uid, &base, replace("one", "x")).unwrap_err();
    assert!(e.to_string().contains("occurs 2 times"), "{e}");
    let e = edit_at(
        &db,
        &uid,
        &base,
        Edit::Replace {
            find: "one".into(),
            occurrence: Some(3),
            with: "x".into(),
        },
    )
    .unwrap_err();
    assert!(e.to_string().contains("--occurrence 3"), "{e}");
    edit_at(
        &db,
        &uid,
        &base,
        Edit::Replace {
            find: "one".into(),
            occurrence: Some(2),
            with: "ONE".into(),
        },
    )
    .unwrap();
    assert_eq!(text(&db, &uid), "one two ONE two");
}

/// The quote is matched in the base, never in the latest text: text that only exists now is not a
/// quote Claude can have read.
#[test]
fn a_quote_is_matched_in_the_version_read_not_the_latest() {
    let db = db();
    let uid = create(&db, "alpha");
    let base = token(&db, &uid);
    edit_at(&db, &uid, &base, insert_after("alpha", " beta")).unwrap();
    let e = edit_at(&db, &uid, &base, replace("beta", "gamma")).unwrap_err();
    assert!(e.to_string().contains("not in the version you read"), "{e}");
}

#[test]
fn an_edit_to_text_deleted_after_the_base_is_refused_and_writes_nothing() {
    let db = db();
    let uid = create(&db, "keep this. drop this.");
    let base = token(&db, &uid);
    edit_at(&db, &uid, &base, replace(" drop this.", "")).unwrap();
    let before = rows(&db, &uid);
    let e = edit_at(&db, &uid, &base, replace("drop", "lose")).unwrap_err();
    assert!(
        e.to_string().contains("deleted after the version you read"),
        "{e}"
    );
    assert_eq!(rows(&db, &uid), before);
    assert_eq!(text(&db, &uid), "keep this.");
}

#[test]
fn a_token_from_another_design_or_a_future_seq_is_refused() {
    let db = db();
    let a = create(&db, "aaa");
    let b = create(&db, "bbb");
    edit_at(&db, &b, &token(&db, &b), insert_after("bbb", "!")).unwrap();
    // Same seq shape as `a`'s, but `b`'s state vector.
    let mut foreign = cat(&db, &b).version;
    foreign.seq = 1;
    let e = edit_at(&db, &a, &foreign.token(), replace("aaa", "x")).unwrap_err();
    assert!(
        e.to_string().contains("not a version of this design"),
        "{e}"
    );
    let mut ahead = cat(&db, &a).version;
    ahead.seq = 9;
    let e = edit_at(&db, &a, &ahead.token(), replace("aaa", "x")).unwrap_err();
    assert!(
        e.to_string().contains("not a version of this design"),
        "{e}"
    );
    assert!(edit_at(&db, &a, "garbage", replace("aaa", "x")).is_err());
}

#[test]
fn a_base_older_than_the_last_compaction_is_refused_and_a_fresh_one_works() {
    let db = db();
    let uid = create(&db, "first");
    let old = token(&db, &uid);
    edit_at(&db, &uid, &old, insert_after("first", " second")).unwrap();
    let u = uid.clone();
    let done = db.write_txn("t", move |c, m| compact(c, m, &u)).unwrap();
    assert_eq!(
        done,
        Compacted {
            through: 2,
            removed: 2
        }
    );
    assert_eq!(rows(&db, &uid), 0);
    assert_eq!(text(&db, &uid), "first second");
    let e = edit_at(&db, &uid, &old, replace("first", "1st")).unwrap_err();
    assert!(e.to_string().contains("compaction"), "{e}");
    let w = edit_at(&db, &uid, &token(&db, &uid), replace("first", "1st")).unwrap();
    assert_eq!(w.seq, Some(3), "a seq after a compaction continues past it");
    assert_eq!(text(&db, &uid), "1st second");
    // A compaction alone is bookkeeping: a bare undo reaches past it to the edit, and the edit,
    // folded into the snapshot now, is refused by name rather than reverted on a guess.
    let u = uid.clone();
    db.write_txn("t", move |c, m| compact(c, m, &u)).unwrap();
    let e = db.write_txn("t", crate::undo::undo_last).unwrap_err();
    assert!(e.to_string().contains("compaction"), "{e}");
    assert_eq!(text(&db, &uid), "1st second");
}

/// A compaction deletes update rows, and the changelog names an update by its id: an id handed out
/// again would have `jkb undo` of the compacted update revert a newer one in its place.
#[test]
fn an_update_id_is_never_reused_after_a_compaction() {
    let db = db();
    let uid = create(&db, "abc");
    let create_txn: i64 = db
        .read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
        .unwrap();
    let u = uid.clone();
    db.write_txn("t", move |c, m| compact(c, m, &u)).unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("abc", "def")).unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, create_txn))
        .unwrap_err();
    assert!(e.to_string().contains("compaction"), "{e}");
    assert_eq!(text(&db, &uid), "abcdef");
}

#[test]
fn undoing_a_compacted_update_is_refused_by_name() {
    let db = db();
    let uid = create(&db, "x");
    edit_at(&db, &uid, &token(&db, &uid), insert_after("x", "y")).unwrap();
    let txn: i64 = db
        .read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
        .unwrap();
    let u = uid.clone();
    db.write_txn("t", move |c, m| compact(c, m, &u)).unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, txn))
        .unwrap_err();
    assert!(e.to_string().contains("compaction"), "{e}");
}

/// D53.4: `jkb undo` of an update is a NEW update that reverts it, never a deleted row — and it
/// reverts only that update, keeping what was written after it.
#[test]
fn undo_appends_a_forward_update_and_keeps_later_edits() {
    let db = db();
    let uid = create(&db, "The plan is short.");
    let base = token(&db, &uid);
    edit_at(&db, &uid, &base, replace("short", "long")).unwrap();
    let txn: i64 = db
        .read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
        .unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("plan", " (v2)")).unwrap();
    assert_eq!(text(&db, &uid), "The plan (v2) is long.");
    let before = rows(&db, &uid);
    db.write_txn("t", move |c, m| crate::undo::undo(c, m, txn))
        .unwrap();
    assert_eq!(text(&db, &uid), "The plan (v2) is short.");
    assert_eq!(
        rows(&db, &uid),
        before + 1,
        "undo deleted history instead of appending"
    );
}

#[test]
fn a_bare_undo_reverts_the_last_edit_including_a_pure_deletion() {
    let db = db();
    let uid = create(&db, "Keep. Remove me. Keep.");
    edit_at(&db, &uid, &token(&db, &uid), replace("Remove me. ", "")).unwrap();
    assert_eq!(text(&db, &uid), "Keep. Keep.");
    undo_last(&db);
    assert_eq!(text(&db, &uid), "Keep. Remove me. Keep.");
}

#[test]
fn undoing_the_create_removes_the_design() {
    let db = db();
    let uid = create(&db, "body");
    undo_last(&db);
    let u = uid.clone();
    assert!(db.read(move |c| read(c, &u)).is_err());
}

/// An app peer's update: written by a `yrs` document that loaded the state, as the editor's `yjs`
/// does — merged, stored once, and refused when it builds on text the table never got.
#[test]
fn an_editor_update_merges_once_and_one_with_missing_dependencies_is_refused() {
    let db = db();
    let uid = create(&db, "abc");
    let u = uid.clone();
    let (state, _) = db.read(move |c| super::state(c, &u, None)).unwrap();
    let peer = Crdt::new();
    peer.apply(&state).unwrap();
    let ((), first) = peer
        .change(|txn, body, _| {
            body.insert(txn, 3, "d");
            Ok(())
        })
        .unwrap();
    let ((), second) = peer
        .change(|txn, body, _| {
            body.insert(txn, 4, "e");
            Ok(())
        })
        .unwrap();
    let (first, second) = (first.unwrap(), second.unwrap());
    let apply_it = |bytes: Vec<u8>| {
        let u = uid.clone();
        db.write_txn("t", move |c, m| {
            apply(c, m, &u, &bytes, &crate::design::Author::operator())
        })
    };
    let e = apply_it(second.clone()).unwrap_err();
    assert!(e.to_string().contains("does not have"), "{e}");
    assert!(apply_it(first.clone()).unwrap().seq.is_some());
    assert_eq!(
        apply_it(first).unwrap().seq,
        None,
        "a re-sent update was stored twice"
    );
    apply_it(second).unwrap();
    assert_eq!(text(&db, &uid), "abcde");
    assert!(apply_it(vec![1, 2, 3]).is_err());
}

#[test]
fn every_update_is_announced_on_the_designs_topic() {
    let db = db();
    let uid = create(&db, "abc");
    let name = topic(&uid);
    assert!(name.starts_with("design/design."));
    let msgs = db
        .read(move |c| crate::mq::tail(c, &name, 10, crate::mq::now_ms()))
        .unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].payload["seq"], 1);
    let bytes = STANDARD
        .decode(msgs[0].payload["update"].as_str().unwrap())
        .unwrap();
    let peer = Crdt::new();
    peer.apply(&bytes).unwrap();
    assert_eq!(peer.text(), "abc");
}

#[test]
fn state_since_a_peers_vector_is_what_it_lacks() {
    let db = db();
    let uid = create(&db, "abc");
    let u = uid.clone();
    let (full, v1) = db.read(move |c| super::state(c, &u, None)).unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("abc", "def")).unwrap();
    let u = uid.clone();
    let sv = v1.state_vector.clone();
    let (delta, v2) = db.read(move |c| super::state(c, &u, Some(&sv))).unwrap();
    assert_eq!(v2.seq, 2);
    let peer = Crdt::new();
    peer.apply(&full).unwrap();
    peer.apply(&delta).unwrap();
    assert_eq!(peer.text(), "abcdef");
}

/// Offsets are UTF-16 in Yjs, and a byte-offset document puts a quote after an emoji in the wrong
/// place: this edits after one, and anchors a span over one.
#[test]
fn quotes_after_multibyte_text_resolve_to_the_right_characters() {
    let db = db();
    let uid = create(&db, "naïve 🦀 crab — ok");
    edit_at(&db, &uid, &token(&db, &uid), replace("crab", "Ferris")).unwrap();
    assert_eq!(text(&db, &uid), "naïve 🦀 Ferris — ok");
    let s = span(&db, &uid, "🦀 Ferris", Reviewer::Operator).unwrap();
    assert_eq!(view_of(&db, &uid, &s).text, "🦀 Ferris");
    let rendered = render(&cat(&db, &uid));
    assert_eq!(
        rendered,
        format!("naïve ⟦{s} PROPOSED⟧🦀 Ferris⟦/{s}⟧ — ok")
    );
}

#[test]
fn new_text_and_an_unapproved_span_read_as_proposed() {
    let db = db();
    let uid = create(&db, "Alpha beta gamma.");
    let s = span(&db, &uid, "beta", Reviewer::Operator).unwrap();
    let v = view_of(&db, &uid, &s);
    assert_eq!(v.state, SpanState::Proposed);
    assert!(!v.demoted);
    assert_eq!((v.start, v.end), (6, 10));
}

// ---- A change is the difference between the text and its approved words (D53.5) ---------------

/// The pending changes of `span`.
fn changes_of(db: &Db, uid: &str, span: &str) -> Vec<Change> {
    view_of(db, uid, span).changes
}

/// The one pending change of `span`.
fn one_change(db: &Db, uid: &str, span: &str) -> Change {
    let changes = changes_of(db, uid, span);
    let [c] = &changes[..] else {
        panic!("one change: {changes:?}");
    };
    c.clone()
}

fn approve_change_at(
    db: &Db,
    span: &str,
    word: &str,
    base: &str,
    who: Approver,
) -> Result<Settled<ChangesApproved>> {
    let (span, word, base) = (span.to_owned(), word.to_owned(), base.to_owned());
    db.write_txn("t", move |c, m| {
        approve_change(c, m, &span, &word, &base, &who)
    })
}

/// Approve change `c` as the reviewer reads it now.
fn approve_now(db: &Db, uid: &str, c: &Change) -> Result<Settled<ChangesApproved>> {
    approve_change_at(db, &c.span, &c.word, &token(db, uid), Approver::Operator)
}

fn send_back_now(db: &Db, uid: &str, c: &Change) -> Result<Settled<(String, Written)>> {
    let (span, word, base) = (c.span.clone(), c.word.clone(), token(db, uid));
    db.write_txn("t", move |cn, m| {
        send_back(
            cn,
            m,
            &span,
            &word,
            &base,
            &crate::design::Author::operator(),
        )
    })
}

/// The design's approved text, as its export writes it.
fn approved(db: &Db, uid: &str) -> String {
    export::approved_text(&cat(db, uid))
}

/// A design holding `body` with one approved span over all of it.
fn approved_design(db: &Db, body: &str) -> (String, String) {
    let uid = create(db, body);
    let s = span(db, &uid, body, Reviewer::Operator).unwrap();
    approve_as(db, &s, Approver::Operator).unwrap();
    (uid, s)
}

fn gone(db: &Db, span: &str) -> bool {
    let s = span.to_owned();
    db.read(move |c| item::id_for_uid(c, &s)).unwrap().is_none()
}

/// D53.5: an insertion inside an approved span is a pending change, not a split and not a
/// demotion — one span, still APPROVED, its new words PROPOSED — while text typed at its edge stays
/// outside it. Approving the change makes the words approved.
#[test]
fn an_insertion_inside_an_approved_span_is_a_change_and_one_at_its_edge_is_outside() {
    let db = db();
    let uid = create(&db, "Intro. The app never opens the database. Outro.");
    let s = span(
        &db,
        &uid,
        "The app never opens the database.",
        Reviewer::Operator,
    )
    .unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    for e in [
        insert_after("Intro. ", "Note: "),
        insert_after("database.", " Ever."),
    ] {
        let w = edit_at(&db, &uid, &token(&db, &uid), e).unwrap();
        assert!(w.demoted.is_empty() && w.changes.is_empty(), "{w:?}");
    }
    let v = view_of(&db, &uid, &s);
    assert_eq!(v.text, "The app never opens the database.");
    assert!(v.changes.is_empty());

    let w = edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        insert_after("never ", "directly "),
    )
    .unwrap();
    assert!(w.demoted.is_empty(), "{w:?}");
    assert_eq!(span_count(&db, &uid), 1, "nothing splits");
    let [c] = &w.changes[..] else {
        panic!("the write names its change: {w:?}");
    };
    assert_eq!((c.removed.as_str(), c.added.as_str()), ("", "directly "));
    let v = view_of(&db, &uid, &s);
    assert_eq!(v.state, SpanState::Approved);
    assert_eq!(v.changes, vec![c.clone()]);
    let pieces: Vec<(&str, SpanState, bool)> = v
        .pieces
        .iter()
        .map(|p| (p.text.as_str(), p.state, p.added))
        .collect();
    assert_eq!(
        pieces,
        [
            ("The app never ", SpanState::Approved, false),
            ("directly ", SpanState::Proposed, true),
            ("opens the database.", SpanState::Approved, false),
        ]
    );
    assert_eq!(
        render(&cat(&db, &uid)),
        format!(
            "Intro. Note: ⟦{s} APPROVED⟧The app never ⟦+⟧directly ⟦/+⟧opens the database.⟦/{s}⟧ \
             Ever. Outro."
        )
    );
    // The export never writes the added words.
    assert_eq!(approved(&db, &uid), "The app never opens the database.");
    let Settled::Now(done) = approve_now(&db, &uid, c).unwrap() else {
        panic!("approved now");
    };
    assert_eq!(done.spans[0].uid, s);
    let v = view_of(&db, &uid, &s);
    assert!(v.changes.is_empty(), "{v:?}");
    assert!(v.pieces.iter().all(|p| p.state == SpanState::Approved));
    assert_eq!(
        approved(&db, &uid),
        "The app never directly opens the database."
    );
}

/// A replacement is one change: the removed words, struck through where they were (a zero-width
/// PROPOSED piece that keeps their text), beside the added ones. The span stays APPROVED, the export
/// keeps the approved words until the change is approved, and approving it publishes the new ones.
#[test]
fn a_replacement_is_one_change_of_its_removed_and_added_words() {
    let db = db();
    let (uid, s) = approved_design(&db, "It must never write.");
    let w = edit_at(&db, &uid, &token(&db, &uid), replace("never", "always")).unwrap();
    assert!(w.demoted.is_empty(), "{w:?}");
    let c = one_change(&db, &uid, &s);
    assert_eq!(w.changes, vec![c.clone()]);
    assert_eq!((c.removed.as_str(), c.added.as_str()), ("never", "always"));
    let v = view_of(&db, &uid, &s);
    assert_eq!(
        (v.text.as_str(), v.state),
        ("It must always write.", SpanState::Approved)
    );
    let removed: Vec<(&str, SpanState, u32, u32)> = v
        .pieces
        .iter()
        .filter(|p| p.removed)
        .map(|p| (p.text.as_str(), p.state, p.start, p.end))
        .collect();
    assert_eq!(removed.len(), 1, "{v:?}");
    assert_eq!((removed[0].0, removed[0].1), ("never", SpanState::Proposed));
    assert_eq!(removed[0].2, removed[0].3, "a removal has no width");
    assert!(
        render(&cat(&db, &uid)).contains("⟦-\"never\"⟧"),
        "{}",
        render(&cat(&db, &uid))
    );
    assert_eq!(approved(&db, &uid), "It must never write.");
    approve_now(&db, &uid, &c).unwrap();
    assert!(changes_of(&db, &uid, &s).is_empty());
    assert_eq!(approved(&db, &uid), "It must always write.");
}

/// Sending a change back is an ordinary text write — the added words deleted, the removed ones
/// written back — which the one rule reads as approved: nothing to approve afterwards.
#[test]
fn sending_a_change_back_restores_the_words_and_needs_no_approval() {
    for (find, with) in [
        ("never", "always"),
        ("must ", ""),
        ("write", "write, ever"),
        ("It", "He"),
        ("write.", "read."),
        ("It must never write.", "Something else entirely."),
    ] {
        let db = db();
        let (uid, s) = approved_design(&db, "It must never write.");
        edit_at(&db, &uid, &token(&db, &uid), replace(find, with)).unwrap();
        let c = one_change(&db, &uid, &s);
        let read = token(&db, &uid);
        let Settled::Now((design, w)) = send_back_now(&db, &uid, &c).unwrap() else {
            panic!("{find:?}: sent back now");
        };
        assert_eq!(design, uid);
        assert!(w.changes.is_empty(), "{find:?}: {w:?}");
        assert_eq!(text(&db, &uid), "It must never write.", "{find:?}");
        let v = view_of(&db, &uid, &s);
        assert_eq!(
            (v.text.as_str(), v.state),
            ("It must never write.", SpanState::Approved),
            "{find:?}: {v:?}"
        );
        assert!(v.changes.is_empty(), "{find:?}: {v:?}");
        assert!(
            v.pieces
                .iter()
                .all(|p| p.state == SpanState::Approved && !p.removed),
            "{find:?}: {v:?}"
        );
        assert_eq!(approved(&db, &uid), "It must never write.", "{find:?}");
        // The handle is settled: asked again at the version it was read at, it answers so.
        let (sp, word, base) = (c.span.clone(), c.word.clone(), read.clone());
        let again = db
            .write_txn("t", move |cn, m| {
                send_back(cn, m, &sp, &word, &base, &crate::design::Author::operator())
            })
            .unwrap();
        assert_eq!(again, Settled::Already, "{find:?}");
        assert_eq!(
            approve_change_at(&db, &c.span, &c.word, &read, Approver::Operator).unwrap(),
            Settled::Already,
            "{find:?}"
        );
    }
}

/// **The edge rule**: replacing a span's first words, its last words or all of them lands the new
/// text just outside its anchors in Yjs (an insertion goes before the tombstones at its index), so
/// the write widens the anchor over it. The change is the span's, whole, and approving it approves
/// exactly the new words.
#[test]
fn replacing_the_first_last_or_every_word_keeps_the_change_in_the_span() {
    for (find, with, after) in [
        ("It", "He", "He must never write."),
        ("write.", "read.", "It must never read."),
        ("It must never write.", "Something else.", "Something else."),
        ("It must", "We may", "We may never write."),
    ] {
        let db = db();
        let uid = create(&db, "Head. It must never write. Tail.");
        let s = span(&db, &uid, "It must never write.", Reviewer::Operator).unwrap();
        approve_as(&db, &s, Approver::Operator).unwrap();
        let w = edit_at(&db, &uid, &token(&db, &uid), replace(find, with)).unwrap();
        let v = view_of(&db, &uid, &s);
        assert_eq!(v.text, after, "{find:?}: {v:?}");
        let c = one_change(&db, &uid, &s);
        assert_eq!(
            (c.removed.as_str(), c.added.as_str()),
            (find, with),
            "{find:?}: {v:?}"
        );
        assert_eq!(w.changes, vec![c.clone()], "{find:?}");
        assert!(v.start <= c.start && c.end <= v.end, "{find:?}: {v:?}");
        assert_eq!(approved(&db, &uid), "It must never write.", "{find:?}");
        approve_now(&db, &uid, &c).unwrap();
        assert_eq!(approved(&db, &uid), after, "{find:?}");
        let v = view_of(&db, &uid, &s);
        assert!(
            v.changes.is_empty() && v.state == SpanState::Approved,
            "{v:?}"
        );
    }
}

/// Undoing an edit needs no approval: `jkb undo` puts the words back as new characters, inside the
/// span (the edge rule holds for an undo too), and a change whose removed text equals its added
/// text is no change. A first, last or middle word; a replacement or a deletion.
#[test]
fn undoing_an_edit_inside_approved_text_needs_no_approval() {
    for (find, with) in [
        ("It", "He"),
        ("write.", "read."),
        ("never", "always"),
        ("never ", ""),
        ("It ", ""),
        ("It must never write.", ""),
    ] {
        let db = db();
        let uid = create(&db, "Head. It must never write. Tail.");
        let s = span(&db, &uid, "It must never write.", Reviewer::Operator).unwrap();
        approve_as(&db, &s, Approver::Operator).unwrap();
        edit_at(&db, &uid, &token(&db, &uid), replace(find, with)).unwrap();
        assert_eq!(changes_of(&db, &uid, &s).len(), 1, "{find:?}");
        undo_last(&db);
        assert_eq!(
            text(&db, &uid),
            "Head. It must never write. Tail.",
            "{find:?}"
        );
        let v = view_of(&db, &uid, &s);
        assert_eq!(
            (v.text.as_str(), v.state),
            ("It must never write.", SpanState::Approved),
            "{find:?}: {v:?}"
        );
        assert!(v.changes.is_empty(), "{find:?}: {v:?}");
        assert_eq!(approved(&db, &uid), "It must never write.", "{find:?}");
    }
}

/// Two deletions, in either order, are one pending removal: the removed words keep their order
/// (Yjs tombstones), so the change, `design cat` and the export read them as they were, and sending
/// the change back puts them back in that order.
#[test]
fn two_deletions_in_either_order_are_one_removal_in_the_words_order() {
    for order in [["two ", "three "], ["three ", "two "]] {
        let db = db();
        let (uid, s) = approved_design(&db, "one two three four");
        for find in order {
            edit_at(&db, &uid, &token(&db, &uid), replace(find, "")).unwrap();
        }
        assert_eq!(text(&db, &uid), "one four");
        let c = one_change(&db, &uid, &s);
        assert_eq!((c.removed.as_str(), c.added.as_str()), ("two three ", ""));
        assert_eq!(approved(&db, &uid), "one two three four", "{order:?}");
        let marked = render(&cat(&db, &uid));
        assert!(
            marked.contains("one ⟦-\"two \"⟧⟦-\"three \"⟧four")
                || marked.contains("one ⟦-\"two three \"⟧four"),
            "{order:?}: {marked}"
        );
        send_back_now(&db, &uid, &c).unwrap();
        assert_eq!(text(&db, &uid), "one two three four", "{order:?}");
        assert!(changes_of(&db, &uid, &s).is_empty(), "{order:?}");
    }
}

/// An approved span whose words are all removed stays, at no width, as its own pending removal —
/// still exported — until the removal is approved, when it is gone; a handle to it then answers
/// settled, never "not found".
#[test]
fn an_approved_span_emptied_is_its_pending_removal_until_approved() {
    let db = db();
    let uid = create(&db, "Keep. Drop this. End.");
    let keep = span(&db, &uid, "Keep.", Reviewer::Operator).unwrap();
    let s = span(&db, &uid, "Drop this.", Reviewer::Operator).unwrap();
    approve_as(&db, &keep, Approver::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let w = edit_at(&db, &uid, &token(&db, &uid), replace("Drop this. ", "")).unwrap();
    assert!(w.gone.is_empty(), "{w:?}");
    let v = view_of(&db, &uid, &s);
    assert_eq!(
        (v.start, v.end, v.state),
        (6, 6, SpanState::Approved),
        "{v:?}"
    );
    let c = one_change(&db, &uid, &s);
    assert_eq!(c.removed, "Drop this.");
    assert_eq!(approved(&db, &uid), "Keep. Drop this.");
    let Settled::Now(done) = approve_now(&db, &uid, &c).unwrap() else {
        panic!("approved now");
    };
    assert_eq!(done.gone, vec![s.clone()]);
    assert!(gone(&db, &s));
    assert_eq!(approved(&db, &uid), "Keep.");
    assert_eq!(approve_now(&db, &uid, &c).unwrap(), Settled::Already);
    assert_eq!(send_back_now(&db, &uid, &c).unwrap(), Settled::Already);
}

/// A span never approved goes in the same write that leaves it covering nothing; so does one whose
/// approval no longer held (its anchors moved off its words), staged or not — it never becomes a
/// removal of words no one approved, and the export never publishes them.
#[test]
fn an_emptied_span_whose_approval_does_not_hold_is_gone_in_the_same_write() {
    let db = db();
    let uid = create(&db, "One. Two. Three.");
    let never = span(&db, &uid, "Two.", Reviewer::Operator).unwrap();
    let w = edit_at(&db, &uid, &token(&db, &uid), replace("Two. ", "")).unwrap();
    assert_eq!(w.gone, vec![never.clone()]);
    assert!(gone(&db, &never));

    // Approved and staged, then demoted by its anchors moving over other text, then emptied.
    let s = span(&db, &uid, "Three.", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let p = new_plan(&db, &uid, &["build"]).unwrap();
    stage_into(&db, &s, &p.steps[0].uid).unwrap();
    let w = reanchor(&db, &uid, &s, 0, 4).unwrap();
    assert_eq!(w.demoted, vec![s.clone()]);
    let w = edit_at(&db, &uid, &token(&db, &uid), replace("One.", "")).unwrap();
    assert_eq!(w.gone, vec![s.clone()], "{w:?}");
    assert_eq!(approved(&db, &uid), "");
}

/// A span is never made — nor approved — over a pending removal: the emptied span sits at a point,
/// and a range holding that point strictly inside overlaps it.
#[test]
fn a_span_is_not_made_over_a_pending_removal() {
    let db = db();
    let uid = create(&db, "Alpha beta gamma.");
    let s = span(&db, &uid, "beta", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    edit_at(&db, &uid, &token(&db, &uid), replace("beta", "")).unwrap();
    assert_eq!(text(&db, &uid), "Alpha  gamma.");
    let e = span(&db, &uid, "Alpha  gamma.", Reviewer::Operator).unwrap_err();
    assert!(e.to_string().contains("overlap"), "{e}");
    let e = approve_sel(&db, &uid, quote("Alpha  gamma."), Approver::Operator).unwrap_err();
    assert!(e.to_string().contains("overlap"), "{e}");
    // Beside it is fine.
    span(&db, &uid, "Alpha ", Reviewer::Operator).unwrap();
    span(&db, &uid, " gamma.", Reviewer::Operator).unwrap();
}

/// Only the reviewer a span names approves its changes: the operator's span is the operator's
/// alone; a span naming Claude takes a Claude principal (or the operator). Sending back is a write.
#[test]
fn only_the_spans_reviewer_approves_its_change() {
    let db = db();
    let uid = create(&db, "Mine here. Yours there.");
    let mine = span(&db, &uid, "Mine here.", Reviewer::Operator).unwrap();
    let yours = span(&db, &uid, "Yours there.", Reviewer::Claude).unwrap();
    approve_as(&db, &mine, Approver::Operator).unwrap();
    approve_as(&db, &yours, Approver::Claude("session:x".into())).unwrap();
    edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        replace("Mine here.", "Mine now."),
    )
    .unwrap();
    edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        replace("Yours there.", "Yours then."),
    )
    .unwrap();
    let (m, y) = (one_change(&db, &uid, &mine), one_change(&db, &uid, &yours));
    let claude = || Approver::Claude("session:x".into());
    let e = approve_change_at(&db, &m.span, &m.word, &token(&db, &uid), claude()).unwrap_err();
    assert!(e.to_string().contains("only the operator"), "{e}");
    assert!(matches!(
        approve_change_at(&db, &y.span, &y.word, &token(&db, &uid), claude()).unwrap(),
        Settled::Now(_)
    ));
    assert_eq!(
        view_of(&db, &uid, &yours).approved_by.as_deref(),
        Some("session:x")
    );
    assert!(matches!(
        approve_now(&db, &uid, &m).unwrap(),
        Settled::Now(_)
    ));
}

/// Approval is of the change the reviewer read: one edited since its base is refused, and a word
/// that is not a change's is a malformed handle.
#[test]
fn a_change_is_approved_only_as_it_was_read() {
    let db = db();
    let (uid, s) = approved_design(&db, "It must never write.");
    edit_at(&db, &uid, &token(&db, &uid), replace("never", "always")).unwrap();
    let read = token(&db, &uid);
    let c = one_change(&db, &uid, &s);
    edit_at(&db, &uid, &token(&db, &uid), replace("always", "seldom")).unwrap();
    let e = approve_change_at(&db, &c.span, &c.word, &read, Approver::Operator).unwrap_err();
    assert!(
        e.to_string()
            .contains("not the change in the version you read"),
        "{e}"
    );
    let e = approve_change_at(&db, &s, "not-a-word", &read, Approver::Operator).unwrap_err();
    assert!(e.to_string().contains("not a change's word"), "{e}");
    assert_eq!(approved(&db, &uid), "It must never write.");
    // Approving the span approves every change in it, as read.
    let v = approve_as(&db, &s, Approver::Operator).unwrap();
    assert!(v.changes.is_empty(), "{v:?}");
    assert_eq!(approved(&db, &uid), "It must seldom write.");
}

/// Every handle a write names resolves: each change in `Written::changes` approves by its span and
/// word at the version the write answered.
#[test]
fn every_change_a_write_names_resolves_by_its_handle() {
    let db = db();
    let (uid, s) = approved_design(&db, "aaa bbb ccc ddd eee");
    let peer = peer_of(&db, &uid);
    let ((), u) = peer
        .change(|txn, body, _| {
            body.remove_range(txn, 16, 3); // "eee"
            body.insert(txn, 16, "EEE");
            body.remove_range(txn, 8, 4); // "ccc "
            body.insert(txn, 4, "XX "); // before "bbb"
            Ok(())
        })
        .unwrap();
    let w = apply_bytes(&db, &uid, u.unwrap()).unwrap();
    assert_eq!(text(&db, &uid), "aaa XX bbb ddd EEE");
    assert_eq!(w.changes.len(), 3, "{w:?}");
    assert_eq!(w.changes, changes_of(&db, &uid, &s));
    let base = w.version.token();
    for c in &w.changes {
        assert!(
            matches!(
                approve_change_at(&db, &c.span, &c.word, &base, Approver::Operator).unwrap(),
                Settled::Now(_)
            ),
            "{c:?}"
        );
    }
    assert_eq!(approved(&db, &uid), "aaa XX bbb ddd EEE");
}

/// A peer's insertion made against a copy from before the approval is a change all the same.
#[test]
fn a_peers_concurrent_insertion_is_a_change() {
    let db = db();
    let uid = create(&db, "Alpha beta gamma.");
    let s = span(&db, &uid, "Alpha beta gamma.", Reviewer::Operator).unwrap();
    let peer = peer_of(&db, &uid);
    approve_as(&db, &s, Approver::Operator).unwrap();
    let ((), u) = peer
        .change(|txn, body, _| {
            body.insert(txn, 6, "BETA ");
            Ok(())
        })
        .unwrap();
    let w = apply_bytes(&db, &uid, u.unwrap()).unwrap();
    assert!(w.demoted.is_empty(), "{w:?}");
    let c = one_change(&db, &uid, &s);
    assert_eq!((c.removed.as_str(), c.added.as_str()), ("", "BETA "));
    assert_eq!(view_of(&db, &uid, &s).state, SpanState::Approved);
}

/// **A change inside staged text reaches the plan**: the step it is staged into reads changed since
/// staged while the change is pending, the write that first marks it notes each open task under
/// the step once, and approving the change (or sending it back) clears the mark — the span still
/// STAGED, its new words with it.
#[test]
fn a_change_in_staged_text_marks_its_step_and_notes_its_open_tasks_once() {
    let db = db();
    let (uid, s) = approved_design(&db, "Build the thing carefully.");
    let p = new_plan(&db, &uid, &["build"]).unwrap();
    let step = p.steps[0].uid.clone();
    stage_into(&db, &s, &step).unwrap();
    let open = task_under(&db, step_id(&db, &step), "task:build");
    let finished = task_under(&db, step_id(&db, &step), "task:built");
    set_status(&db, finished, TaskStatus::Done);
    let marked = |db: &Db| plans_of(db, &uid, true).plans[0].steps[0].changed_since_staged;
    assert!(!marked(&db));

    let w = edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        insert_after("thing ", "very "),
    )
    .unwrap();
    assert_eq!(w.noted, vec!["task:build".to_owned()]);
    assert!(marked(&db));
    let note = db
        .read(move |c| item::get_content(c, open))
        .unwrap()
        .unwrap_or_default();
    assert!(
        note.contains(&uid) && note.contains("proposed change"),
        "{note}"
    );
    assert_eq!(view_of(&db, &uid, &s).state, SpanState::Staged);
    // Already marked: a second change notes no one again.
    let w = edit_at(&db, &uid, &token(&db, &uid), replace("Build", "Make")).unwrap();
    assert!(w.noted.is_empty(), "{w:?}");

    for c in changes_of(&db, &uid, &s) {
        approve_now(&db, &uid, &c).unwrap();
    }
    assert!(!marked(&db));
    let v = view_of(&db, &uid, &s);
    assert_eq!(v.state, SpanState::Staged);
    assert_eq!(v.text, "Make the thing very carefully.");

    // A change sent back clears the mark too.
    edit_at(&db, &uid, &token(&db, &uid), replace("very ", "")).unwrap();
    assert!(marked(&db));
    send_back_now(&db, &uid, &one_change(&db, &uid, &s)).unwrap();
    assert!(!marked(&db));
}

/// **A move is one change**: one write removing approved words here and writing them there pairs
/// the removal with the insertion, and either handle settles both — into another approved span, or
/// into text no span covers, which approving gives a span of its own carrying the approval and the
/// staging. Sending it back undoes both. Editing either half lapses the pairing.
#[test]
fn a_move_is_one_change_settled_by_either_handle() {
    // Into another approved span.
    let db = db();
    let uid = create(&db, "Alpha beta. Gamma delta.");
    let x = span(&db, &uid, "Alpha beta.", Reviewer::Operator).unwrap();
    let y = span(&db, &uid, "Gamma delta.", Reviewer::Operator).unwrap();
    approve_as(&db, &x, Approver::Operator).unwrap();
    approve_as(&db, &y, Approver::Operator).unwrap();
    // Remove `len` units at `from`, then write `words` at `to` (an offset after the removal).
    let mv = |db: &Db, from: u32, len: u32, to: u32, words: &str| {
        let peer = peer_of(db, &uid);
        let words = words.to_owned();
        let ((), u) = peer
            .change(|txn, body, _| {
                body.remove_range(txn, from, len);
                body.insert(txn, to, &words);
                Ok(())
            })
            .unwrap();
        apply_bytes(db, &uid, u.unwrap()).unwrap()
    };
    // " beta" out of X, into Y after "Gamma".
    mv(&db, 5, 5, 12, " beta");
    assert_eq!(text(&db, &uid), "Alpha. Gamma beta delta.");
    let (from, to) = (one_change(&db, &uid, &x), one_change(&db, &uid, &y));
    assert_eq!(
        from.moved
            .as_ref()
            .map(|m| (m.span.clone(), m.word.clone())),
        Some((Some(y.clone()), to.word.clone()))
    );
    assert_eq!(
        to.moved.as_ref().map(|m| (m.span.clone(), m.word.clone())),
        Some((Some(x.clone()), from.word.clone()))
    );
    let Settled::Now(done) = approve_now(&db, &uid, &to).unwrap() else {
        panic!("approved now");
    };
    assert_eq!(done.spans.len(), 2, "{done:?}");
    assert!(changes_of(&db, &uid, &x).is_empty() && changes_of(&db, &uid, &y).is_empty());
    assert_eq!(approved(&db, &uid), "Alpha. Gamma beta delta.");
    assert_eq!(approve_now(&db, &uid, &from).unwrap(), Settled::Already);

    // Sent back by the removal's handle: both halves undone.
    mv(&db, 12, 5, 5, " beta");
    assert_eq!(text(&db, &uid), "Alpha beta. Gamma delta.");
    let from = one_change(&db, &uid, &y);
    assert!(from.moved.is_some(), "{from:?}");
    send_back_now(&db, &uid, &from).unwrap();
    assert_eq!(text(&db, &uid), "Alpha. Gamma beta delta.");
    assert!(changes_of(&db, &uid, &x).is_empty() && changes_of(&db, &uid, &y).is_empty());

    // Editing one half lapses the pairing: the two are reviewed apart.
    mv(&db, 12, 5, 5, " beta");
    edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        insert_after("Alpha beta", "!"),
    )
    .unwrap();
    assert!(changes_of(&db, &uid, &y)[0].moved.is_none());
}

/// A move into text no span covers: approving it makes a span over the moved words, approved by the
/// same reviewer and staged into the same steps as the words were.
#[test]
fn a_move_into_uncovered_text_gives_the_words_a_span_of_their_own() {
    let db = db();
    let uid = create(&db, "Alpha beta. Free text.");
    let x = span(&db, &uid, "Alpha beta.", Reviewer::Operator).unwrap();
    approve_as(&db, &x, Approver::Operator).unwrap();
    let p = new_plan(&db, &uid, &["build"]).unwrap();
    let step = p.steps[0].uid.clone();
    stage_into(&db, &x, &step).unwrap();
    let peer = peer_of(&db, &uid);
    let ((), u) = peer
        .change(|txn, body, _| {
            body.remove_range(txn, 5, 5);
            body.insert(txn, 17, " beta");
            Ok(())
        })
        .unwrap();
    apply_bytes(&db, &uid, u.unwrap()).unwrap();
    assert_eq!(text(&db, &uid), "Alpha. Free text. beta");
    let from = one_change(&db, &uid, &x);
    let moved = from.moved.clone().unwrap();
    assert_eq!((moved.span, moved.start, moved.end), (None, 17, 22));
    let Settled::Now(done) = approve_now(&db, &uid, &from).unwrap() else {
        panic!("approved now");
    };
    let [made] = &done.made[..] else {
        panic!("one span made: {done:?}");
    };
    let v = view_of(&db, &uid, made);
    assert_eq!(
        (v.text.as_str(), v.state, v.reviewer),
        (" beta", SpanState::Staged, Reviewer::Operator)
    );
    assert_eq!(v.steps, vec![step]);
    assert!(changes_of(&db, &uid, &x).is_empty());
}

/// The review-round-1 setup: "one two three" with "two " deleted (its transaction answered), a span
/// over "one three" approved, then `jkb undo` of the deletion putting "two " back inside it.
/// Answers (design, span, the approval's transaction).
fn undo_puts_text_back_inside_an_approved_span(db: &Db) -> (String, String, i64) {
    let uid = create(db, "one two three");
    edit_at(db, &uid, &token(db, &uid), replace("two ", "")).unwrap();
    let last_txn = |db: &Db| -> i64 {
        db.read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
            .unwrap()
    };
    let deleted = last_txn(db);
    let s = span(db, &uid, "one three", Reviewer::Operator).unwrap();
    approve_as(db, &s, Approver::Operator).unwrap();
    let approved = last_txn(db);
    db.write_txn("t", move |c, m| crate::undo::undo(c, m, deleted))
        .unwrap();
    assert_eq!(text(db, &uid), "one two three");
    (uid, s, approved)
}

/// No span reads approved — nothing is left APPROVED on an approval that no longer holds.
fn nothing_approved(db: &Db, uid: &str) -> Vec<SpanView> {
    let u = uid.to_owned();
    let views = db.read(move |c| spans(c, &u)).unwrap();
    assert!(
        views.iter().all(|v| v.state == SpanState::Proposed),
        "{views:?}"
    );
    views
}

/// `jkb undo` never splits: undoing a deletion puts the words back as new characters, and inside an
/// approved span they are a pending change like any other — one span, still approved.
#[test]
fn an_undo_that_puts_text_back_inside_an_approved_span_is_a_change() {
    let db = db();
    let (uid, s, _) = undo_puts_text_back_inside_an_approved_span(&db);
    let views = db.read({
        let u = uid.clone();
        move |c| spans(c, &u)
    });
    let views = views.unwrap();
    assert_eq!(views.len(), 1, "{views:?}");
    assert_eq!(views[0].uid, s);
    assert_eq!(views[0].text, "one two three");
    assert_eq!(views[0].state, SpanState::Approved);
    let c = one_change(&db, &uid, &s);
    assert_eq!((c.removed.as_str(), c.added.as_str()), ("", "two "));
}

/// Review round 1 of the insertion split: an undo's split was logged in the undo's own
/// transaction, so a bare `jkb undo` after it took back that split instead of the approval before
/// it. The undo logs nothing of its own, so the bare undo walks past it to the approval.
#[test]
fn a_bare_undo_after_an_undo_that_put_text_back_revokes_the_approval_before_it() {
    let db = db();
    let (uid, s, _) = undo_puts_text_back_inside_an_approved_span(&db);
    undo_last(&db);
    let views = nothing_approved(&db, &uid);
    assert_eq!(views.len(), 1, "{views:?}");
    assert!(
        views[0].approved_by.is_none(),
        "the approval stands: {views:?}"
    );
    assert_eq!(views[0].uid, s);
}

/// Undoing the approval after such an undo leaves nothing approved.
#[test]
fn undoing_the_approval_after_an_undo_that_put_text_back_leaves_nothing_approved() {
    let db = db();
    let (uid, _, approved) = undo_puts_text_back_inside_an_approved_span(&db);
    db.write_txn("t", move |c, m| crate::undo::undo(c, m, approved))
        .unwrap();
    let views = nothing_approved(&db, &uid);
    assert!(views.iter().all(|v| v.approved_by.is_none()), "{views:?}");
}

#[test]
fn a_deletion_inside_an_approved_span_is_a_pending_removal_of_the_words() {
    let db = db();
    let (uid, s) = approved_design(&db, "It must not write.");
    let w = edit_at(&db, &uid, &token(&db, &uid), replace("not ", "")).unwrap();
    assert!(w.demoted.is_empty(), "{w:?}");
    let v = view_of(&db, &uid, &s);
    assert_eq!(
        (v.text.as_str(), v.state),
        ("It must write.", SpanState::Approved)
    );
    let removed: Vec<&str> = v
        .pieces
        .iter()
        .filter(|p| p.removed)
        .map(|p| p.text.as_str())
        .collect();
    assert_eq!(removed, vec!["not "]);
    assert_eq!(approved(&db, &uid), "It must not write.");
}

fn span_count(db: &Db, uid: &str) -> usize {
    let uid = uid.to_owned();
    db.read(move |c| spans(c, &uid)).unwrap().len()
}

#[test]
fn only_the_reviewer_a_span_names_approves_it() {
    let db = db();
    let uid = create(&db, "one. two.");
    let mine = span(&db, &uid, "one.", Reviewer::Operator).unwrap();
    let e = approve_as(&db, &mine, Approver::Claude("session:x".into())).unwrap_err();
    assert!(e.to_string().contains("only the operator"), "{e}");
    let claudes = span(&db, &uid, "two.", Reviewer::Claude).unwrap();
    let v = approve_as(&db, &claudes, Approver::Claude("session:x".into())).unwrap();
    assert_eq!(v.approved_by.as_deref(), Some("session:x"));
}

#[test]
fn spans_do_not_overlap() {
    let db = db();
    let uid = create(&db, "one two three");
    span(&db, &uid, "one two", Reviewer::Operator).unwrap();
    let e = span(&db, &uid, "two three", Reviewer::Operator).unwrap_err();
    assert!(e.to_string().contains("overlap"), "{e}");
    span(&db, &uid, "three", Reviewer::Operator).unwrap();
}

#[test]
fn replacing_a_spans_text_reanchors_it_over_the_new_words() {
    let db = db();
    let uid = create(&db, "before [old words] after");
    let s = span(&db, &uid, "old words", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let w = edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        Edit::Span {
            span: s.clone(),
            with: "new text".into(),
        },
    )
    .unwrap();
    assert!(w.demoted.is_empty(), "{w:?}");
    assert_eq!(text(&db, &uid), "before [new text] after");
    let v = view_of(&db, &uid, &s);
    assert_eq!(
        (v.text.as_str(), v.state),
        ("new text", SpanState::Approved)
    );
    let c = one_change(&db, &uid, &s);
    assert_eq!(
        (c.removed.as_str(), c.added.as_str()),
        ("old words", "new text")
    );
}

fn task_under(db: &Db, step: ItemId, uid: &str) -> ItemId {
    let uid = uid.to_owned();
    db.write_txn("t", move |c, m| {
        let t = task::create(
            c,
            m,
            &task::NewTask::new(uid, "do it", crate::task::Under::inbox_of("t")),
        )?;
        // Written raw, so a test can build what the guards refuse (a task under a plan or a design).
        task::make_loose(c, m, t)?;
        containment::contain(c, m, t, step, 0)?;
        Ok(t)
    })
    .unwrap()
}

fn stage_into(db: &Db, span: &str, step: &str) -> Result<SpanView> {
    let (span, step) = (span.to_owned(), step.to_owned());
    db.write_txn("t", move |c, m| stage(c, m, &span, &step))
}

/// STAGED and IMPLEMENTED are derived from the graph, never set: a reopened task takes IMPLEMENTED
/// back with no write to the span at all.
#[test]
fn staged_and_implemented_are_derived_from_edges_and_task_status() {
    let db = db();
    let uid = create(&db, "Build the scaffold.");
    let sp = span(&db, &uid, "Build the scaffold.", Reviewer::Operator).unwrap();
    let plan = new_plan(&db, &uid, &["scaffold"]).unwrap();
    let step_uid = plan.steps[0].uid.clone();
    let st = step_id(&db, &step_uid);
    let err = stage_into(&db, &sp, &step_uid).unwrap_err();
    assert!(err.to_string().contains("approve it first"), "{err}");
    approve_as(&db, &sp, Approver::Operator).unwrap();
    let err = stage_into(&db, &sp, &uid).unwrap_err();
    assert!(err.to_string().contains("not a sprint"), "{err}");
    assert_eq!(
        stage_into(&db, &sp, &step_uid).unwrap().state,
        SpanState::Staged
    );
    // A step with no tasks under it has implemented nothing.
    assert_eq!(view_of(&db, &uid, &sp).state, SpanState::Staged);
    let parent = task_under(&db, st, "task:a");
    let child = task_under(&db, parent, "task:b");
    let set = |t: ItemId, status: TaskStatus| {
        db.write_txn("t", move |c, m| task::set_status(c, m, t, status))
            .unwrap();
    };
    set(parent, TaskStatus::Done);
    assert_eq!(
        view_of(&db, &uid, &sp).state,
        SpanState::Staged,
        "a nested task is open"
    );
    set(child, TaskStatus::Done);
    let v = view_of(&db, &uid, &sp);
    assert_eq!(v.state, SpanState::Implemented);
    assert_eq!(v.steps, vec![step_uid.clone()]);
    set(child, TaskStatus::Open);
    assert_eq!(view_of(&db, &uid, &sp).state, SpanState::Staged);
}

#[test]
fn undoing_a_span_removes_its_anchor_and_its_item() {
    let db = db();
    let uid = create(&db, "abc def");
    let s = span(&db, &uid, "def", Reviewer::Operator).unwrap();
    undo_last(&db);
    let u = uid.clone();
    assert!(db.read(move |c| spans(c, &u)).unwrap().is_empty());
    let s2 = s.clone();
    assert!(db
        .read(move |c| item::id_for_uid(c, &s2))
        .unwrap()
        .is_none());
    // …and the document no longer anchors it either.
    let u = uid.clone();
    let id = db.read(move |c| design_id(c, &u)).unwrap();
    let anchors = db
        .read(move |c| {
            let (doc, _) = load(c, id)?;
            Ok(doc.anchors(&s).is_some())
        })
        .unwrap();
    assert!(!anchors);
}

#[test]
fn undoing_an_approval_takes_it_back() {
    let db = db();
    let uid = create(&db, "abc def");
    let s = span(&db, &uid, "def", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    undo_last(&db);
    let v = view_of(&db, &uid, &s);
    assert_eq!(v.state, SpanState::Proposed);
    assert!(v.approved_by.is_none());
}

#[test]
fn a_design_with_a_document_cannot_be_removed_even_with_force() {
    let db = db();
    let uid = create(&db, "body");
    let u = uid.clone();
    let e = db
        .write_txn("t", move |c, m| {
            let id = design_id(c, &u)?;
            item::remove(c, m, id, true)
        })
        .unwrap_err();
    assert!(e.to_string().contains("design"), "{e}");
    assert!(e.to_string().contains("jkb design retire"), "{e}");
}

#[test]
fn a_revert_restores_deleted_text_beside_text_written_after_it() {
    // Pure CRDT: delete a word, write next to where it was, revert the delete.
    let doc = Crdt::new();
    doc.change(|txn, body, _| {
        body.insert(txn, 0, "one two three");
        Ok(())
    })
    .unwrap();
    let ((), delete) = doc
        .change(|txn, body, _| {
            body.remove_range(txn, 4, 4);
            Ok(())
        })
        .unwrap();
    doc.change(|txn, body, _| {
        body.insert(txn, 4, "2 ");
        Ok(())
    })
    .unwrap();
    assert_eq!(doc.text(), "one 2 three");
    let revert = doc.revert(&delete.unwrap()).unwrap().unwrap();
    let peer = Crdt::new();
    peer.apply(&doc.encode_state()).unwrap();
    assert_eq!(doc.text(), peer.text());
    assert!(doc.text().contains("two "), "{}", doc.text());
    assert!(doc.text().contains("2 "), "{}", doc.text());
    // The revert is an ordinary update: a peer that had the delete merges it to the same text.
    let other = Crdt::new();
    other.apply(&peer.encode_state()).unwrap();
    assert_eq!(other.text(), doc.text());
    assert!(!revert.is_empty());
}

/// A subscriber joins a design's topic before anything is written to it, so the topic exists from
/// the design's creation — even one created with no text, whose first update comes later.
#[test]
fn a_design_has_its_topic_from_creation_even_with_no_text() {
    let db = db();
    let uid = create(&db, "");
    let name = topic(&uid);
    let n = name.clone();
    db.write_txn("t", move |c, m| {
        mq::group_create(c, m, &n, "app", mq::Start::FromNow, mq::now_ms())
    })
    .unwrap();
    let peer = Crdt::new();
    let ((), update) = peer
        .change(|txn, body, _| {
            body.insert(txn, 0, "first words");
            Ok(())
        })
        .unwrap();
    let (u, bytes) = (uid.clone(), update.unwrap());
    let w = db
        .write_txn("t", move |c, m| {
            apply(c, m, &u, &bytes, &crate::design::Author::operator())
        })
        .unwrap();
    assert_eq!(w.seq, Some(1));
    let msgs = db
        .read(move |c| mq::tail(c, &name, 10, mq::now_ms()))
        .unwrap();
    assert_eq!(msgs.len(), 1);
}

fn discuss(db: &Db, uid: &str, base: Option<String>, start: u32, end: u32) -> Result<Discussion> {
    let u = uid.to_owned();
    db.read(move |c| discussion(c, &u, base.as_deref(), start, end))
}

#[test]
fn a_discussion_resolves_its_range_in_the_version_read_into_the_quote_an_edit_names() {
    let db = db();
    let uid = create(&db, "the cat and the cat");
    let base = token(&db, &uid);
    // Written after the selection was made: the range still means what the editor showed.
    edit_at(&db, &uid, &base, insert_after("and", " a dog")).unwrap();
    let d = discuss(&db, &uid, Some(base.clone()), 16, 19).unwrap();
    assert_eq!(d.quote, "cat");
    assert_eq!((d.occurrence, d.occurrences), (Some(2), 2));
    assert_eq!(d.version.token(), base);
    assert_eq!(d.title, "Code Factory");
    // What the prompt tells Claude to run lands on exactly those words, merged over the later edit.
    edit_at(
        &db,
        &uid,
        &base,
        Edit::Replace {
            find: d.quote,
            occurrence: d.occurrence,
            with: "bird".to_owned(),
        },
    )
    .unwrap();
    assert_eq!(text(&db, &uid), "the cat and a dog the bird");
    // A quote that occurs once needs no occurrence; no base reads the current version.
    let d = discuss(&db, &uid, None, 12, 17).unwrap();
    assert_eq!(
        (d.quote.as_str(), d.occurrence, d.occurrences),
        ("a dog", None, 1)
    );
}

#[test]
fn a_discussion_is_refused_for_a_range_no_quote_could_name() {
    let db = db();
    let uid = create(&db, "aaa 🦀 end");
    let refused = |start, end, why: &str| {
        let e = discuss(&db, &uid, None, start, end).unwrap_err();
        assert!(e.to_string().contains(why), "{start}..{end}: {e}");
    };
    refused(2, 2, "empty");
    refused(3, 99, "past the end");
    // The crab is two UTF-16 units: a range ending between them splits it.
    refused(4, 5, "splits a character");
    // "aa" at 1 overlaps the match at 0, so `--find aa` could never reach it.
    refused(1, 3, "overlaps an earlier occurrence");
    let d = discuss(&db, &uid, None, 4, 6).unwrap();
    assert_eq!(d.quote, "🦀");
    // A version this design never reached.
    let future = format!("9{}", token(&db, &uid));
    let e = discuss(&db, &uid, Some(future), 0, 1).unwrap_err();
    assert!(e.to_string().contains("not a version"), "{e}");
}

#[test]
fn a_discussion_names_the_spans_its_range_touches_with_their_states() {
    let db = db();
    let uid = create(&db, "alpha beta gamma");
    let beta = span(&db, &uid, "beta", Reviewer::Claude).unwrap();
    approve_as(&db, &beta, Approver::Operator).unwrap();
    let d = discuss(&db, &uid, None, 3, 8).unwrap();
    assert_eq!(d.quote, "ha be");
    assert_eq!(d.spans.len(), 1);
    assert_eq!(d.spans[0].uid, beta);
    assert_eq!(d.spans[0].state, SpanState::Approved);
    assert_eq!(d.spans[0].reviewer, Reviewer::Claude);
    assert!(discuss(&db, &uid, None, 0, 5).unwrap().spans.is_empty());
}

// ---- execution plans (D53.6) ---------------------------------------------------------------

fn new_plan(db: &Db, design: &str, steps: &[&str]) -> Result<plan::PlanView> {
    let design = design.to_owned();
    let steps: Vec<String> = steps.iter().map(|s| (*s).to_owned()).collect();
    db.write_txn("t", move |c, m| {
        plan::create(c, m, &design, "Ship it", &steps)
    })
}

fn plans_of(db: &Db, design: &str, all: bool) -> plan::Plans {
    let design = design.to_owned();
    db.read(move |c| plan::list(c, &design, all)).unwrap()
}

fn step_id(db: &Db, uid: &str) -> ItemId {
    let uid = uid.to_owned();
    db.read(move |c| item::id_for_uid(c, &uid))
        .unwrap()
        .unwrap()
}

fn set_status(db: &Db, t: ItemId, status: TaskStatus) {
    db.write_txn("t", move |c, m| task::set_status(c, m, t, status))
        .unwrap();
}

#[test]
fn a_plan_is_contained_by_its_design_with_its_steps_in_order() {
    let db = db();
    let uid = create(&db, "Build it.");
    let p = new_plan(&db, &uid, &["scaffold", " database ", "frontend"]).unwrap();
    assert!(p.uid.starts_with("plan:ship-it-"), "{}", p.uid);
    assert_eq!(p.design, uid);
    assert_eq!(p.title, "Ship it");
    let texts: Vec<&str> = p.steps.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, ["scaffold", "database", "frontend"]);
    assert!(
        !p.archived,
        "a plan with no tasks is a draft, not finished work"
    );
    let plan_uid = p.uid.clone();
    let p = db
        .write_txn("t", move |c, m| plan::add_step(c, m, &plan_uid, "deploy"))
        .unwrap();
    assert_eq!(p.steps.len(), 4);
    assert_eq!(p.steps[3].text, "deploy");
    assert_eq!(plans_of(&db, &uid, false).plans, vec![p]);
}

#[test]
fn a_plan_refuses_what_is_not_a_design_and_empty_steps() {
    let db = db();
    let uid = create(&db, "x");
    let e = new_plan(&db, "design:nope", &["a"]).unwrap_err();
    assert!(e.to_string().contains("no design"), "{e}");
    let e = new_plan(&db, &uid, &["a", "  "]).unwrap_err();
    assert!(e.to_string().contains("needs some text"), "{e}");
    let many: Vec<&str> = std::iter::repeat_n("s", plan::MAX_STEPS + 1).collect();
    assert!(new_plan(&db, &uid, &many).is_err());
    let p = new_plan(&db, &uid, &["a"]).unwrap();
    let step = p.steps[0].uid.clone();
    let e = db
        .write_txn("t", move |c, m| plan::add_step(c, m, &step, "b"))
        .unwrap_err();
    assert!(e.to_string().contains("not a milestone"), "{e}");
    assert_eq!(
        plans_of(&db, &uid, true).plans.len(),
        1,
        "the refused plans wrote nothing"
    );
}

/// Archived is derived on every read: every task under the plan terminal (and at least one), and
/// a reopened task brings the plan back with no write to it.
#[test]
fn a_plan_whose_tasks_are_all_terminal_is_archived_and_hidden_unless_asked() {
    let db = db();
    let uid = create(&db, "x");
    let p = new_plan(&db, &uid, &["one", "two"]).unwrap();
    let (s1, s2) = (step_id(&db, &p.steps[0].uid), step_id(&db, &p.steps[1].uid));
    let parent = task_under(&db, s1, "task:a");
    let child = task_under(&db, parent, "task:b");
    let other = task_under(&db, s2, "task:c");
    let listed = plans_of(&db, &uid, false);
    let tasks: Vec<(&str, u32)> = listed.plans[0]
        .tasks()
        .map(|t| (t.uid.as_str(), t.depth))
        .collect();
    assert_eq!(tasks, [("task:a", 0), ("task:b", 1), ("task:c", 0)]);
    let t = &listed.plans[0].steps[0].tasks[0];
    assert_eq!(t.status.as_deref(), Some("open"));
    assert!(t.strategy.starts_with("default:"), "{}", t.strategy);
    assert_eq!(t.claimed_by, None);

    set_status(&db, parent, TaskStatus::Done);
    set_status(&db, other, TaskStatus::Cancelled);
    assert!(
        !plans_of(&db, &uid, false).plans[0].archived,
        "a nested task is open"
    );
    set_status(&db, child, TaskStatus::Done);
    let hidden = plans_of(&db, &uid, false);
    assert!(hidden.plans.is_empty());
    assert_eq!(hidden.hidden, 1);
    let all = plans_of(&db, &uid, true);
    assert_eq!(all.hidden, 0);
    assert!(all.plans[0].archived);
    let shown = p.uid.clone();
    assert!(db.read(move |c| plan::show(c, &shown)).unwrap().archived);
    set_status(&db, child, TaskStatus::Open);
    assert!(!plans_of(&db, &uid, false).plans[0].archived);
}

/// Archived and the listing are one walk: a task the steps do not reach (here contained by the plan
/// itself, which `task::add_subtask` refuses — this test writes the row directly) is neither listed
/// nor counted.
#[test]
fn archived_is_judged_on_exactly_the_tasks_the_plan_lists() {
    let db = db();
    let uid = create(&db, "x");
    let p = new_plan(&db, &uid, &["one"]).unwrap();
    let listed = task_under(&db, step_id(&db, &p.steps[0].uid), "task:a");
    let _stray = task_under(&db, step_id(&db, &p.uid), "task:stray");
    set_status(&db, listed, TaskStatus::Done);
    let all = plans_of(&db, &uid, true);
    let uids: Vec<&str> = all.plans[0].tasks().map(|t| t.uid.as_str()).collect();
    assert_eq!(uids, ["task:a"], "the stray task is not listed");
    assert!(
        all.plans[0].archived,
        "so it cannot hold the plan open either"
    );
}

#[test]
fn a_task_cannot_be_made_a_subtask_of_a_plan_a_span_or_a_design() {
    let db = db();
    let uid = create(&db, "Scaffold the app.");
    let p = new_plan(&db, &uid, &["one"]).unwrap();
    let sp = span(&db, &uid, "Scaffold the app.", Reviewer::Operator).unwrap();
    // A design is no longer a parent either: a one-off under it is in no plan.
    for parent in [p.uid.clone(), sp, uid.clone()] {
        let pid = step_id(&db, &parent);
        let e = db
            .write_txn("t", move |c, m| {
                let t = task::create(
                    c,
                    m,
                    &task::NewTask::new("task:x", "x", crate::task::Under::inbox_of("t")),
                )?;
                task::add_subtask(c, m, pid, t)
            })
            .unwrap_err();
        assert!(e.to_string().contains("under no sprint"), "{parent}: {e}");
    }
    // A step still takes one.
    let step = step_id(&db, &p.steps[0].uid);
    db.write_txn("t", move |c, m| {
        let t = task::create(
            c,
            m,
            &task::NewTask::new("task:ok", "x", crate::task::Under::inbox_of("t")),
        )?;
        task::add_subtask(c, m, step, t)
    })
    .unwrap();
}

#[test]
fn a_task_lists_its_claim_holder() {
    let db = db();
    let uid = create(&db, "x");
    let p = new_plan(&db, &uid, &["one"]).unwrap();
    let t = task_under(&db, step_id(&db, &p.steps[0].uid), "task:a");
    db.write_txn("t", move |c, m| crate::claim::claim(c, m, t, "agent-1"))
        .unwrap();
    let listed = plans_of(&db, &uid, false);
    assert_eq!(
        listed.plans[0].steps[0].tasks[0].claimed_by.as_deref(),
        Some("agent-1")
    );
}

#[test]
fn a_step_lists_the_spans_staged_into_it_and_a_task_knows_its_place() {
    let db = db();
    let uid = create(&db, "Scaffold the app. Then the database.");
    let p = new_plan(&db, &uid, &["scaffold", "database"]).unwrap();
    let sp = span(&db, &uid, "Scaffold the app.", Reviewer::Operator).unwrap();
    approve_as(&db, &sp, Approver::Operator).unwrap();
    stage_into(&db, &sp, &p.steps[0].uid).unwrap();
    let shown = plans_of(&db, &uid, false).plans.remove(0);
    let staged: Vec<&str> = shown.steps[0]
        .spans
        .iter()
        .map(|s| s.uid.as_str())
        .collect();
    assert_eq!(staged, [sp.as_str()]);
    assert!(shown.steps[1].spans.is_empty());

    let step = step_id(&db, &p.steps[0].uid);
    let parent = task_under(&db, step, "task:p");
    let child = task_under(&db, parent, "task:q");
    let place = db
        .read(move |c| plan::place_of(c, child))
        .unwrap()
        .expect("under a design");
    assert_eq!(place.design.0, uid);
    assert_eq!(
        place.plan.as_ref().map(|p| p.0.as_str()),
        Some(p.uid.as_str())
    );
    assert_eq!(place.step.as_ref().map(|s| s.1.as_str()), Some("scaffold"));
    assert_eq!(place.spans.len(), 1);

    // A one-off: directly under the design, listed beside the plans, with no step.
    let u = uid.clone();
    let d = db.read(move |c| design_id(c, &u)).unwrap();
    let one_off = task_under(&db, d, "task:one-off");
    assert_eq!(
        plans_of(&db, &uid, false)
            .tasks
            .iter()
            .map(|t| t.uid.as_str())
            .collect::<Vec<_>>(),
        ["task:one-off"]
    );
    let place = db
        .read(move |c| plan::place_of(c, one_off))
        .unwrap()
        .unwrap();
    assert!(place.plan.is_none() && place.step.is_none());
    // A task under no design has no place.
    let loose = db
        .write_txn("t", |c, m| {
            let loose = task::create(
                c,
                m,
                &task::NewTask::new("task:loose", "x", crate::task::Under::inbox_of("t")),
            )?;
            task::make_loose(c, m, loose)?;
            Ok(loose)
        })
        .unwrap();
    assert!(db
        .read(move |c| plan::place_of(c, loose))
        .unwrap()
        .is_none());
}

/// `jkb task show`'s ancestry: a task's step (numbered in its plan), the plan, the design, and the
/// design's root when the plan belongs to a nested design; a subtask reports its parent's.
#[test]
fn a_task_knows_its_step_plan_design_and_root() {
    let db = db();
    let root = create_in(&db, "jkb", "Factory", "The whole app.");
    let child = create_in(&db, "jkb", "Storage", "Where it lives.");
    nest_under(&db, &child, &root).unwrap();
    let p = new_plan(&db, &child, &["scaffold", "database"]).unwrap();
    let step = step_id(&db, &p.steps[1].uid);
    let parent = task_under(&db, step, "task:p");
    let sub = task_under(&db, parent, "task:q");
    for t in [parent, sub] {
        let a = db
            .read(move |c| plan::ancestry_of(c, t))
            .unwrap()
            .expect("under a step");
        let s = a.step.expect("a step");
        assert_eq!(s.step.uid, p.steps[1].uid);
        assert_eq!(s.step.text, "database");
        assert_eq!(s.number, 2);
        assert_eq!(
            (s.plan.uid.as_str(), s.plan.text.as_str()),
            (p.uid.as_str(), "Ship it")
        );
        assert_eq!(
            (a.design.uid.as_str(), a.design.text.as_str()),
            (child.as_str(), "Storage")
        );
        let r = a.root.expect("the plan's design is nested");
        assert_eq!(
            (r.uid.as_str(), r.text.as_str()),
            (root.as_str(), "Factory")
        );
    }

    // A plan of a top-level design: no root beside it.
    let p2 = new_plan(&db, &root, &["only"]).unwrap();
    let top = task_under(&db, step_id(&db, &p2.steps[0].uid), "task:top");
    let a = db
        .read(move |c| plan::ancestry_of(c, top))
        .unwrap()
        .unwrap();
    assert_eq!(a.design.uid, root);
    assert!(a.root.is_none());
    assert_eq!(a.step.map(|s| s.number), Some(1));

    // A one-off under the design: the design, no step.
    let r = root.clone();
    let d = db.read(move |c| design_id(c, &r)).unwrap();
    let one_off = task_under(&db, d, "task:one-off");
    let a = db
        .read(move |c| plan::ancestry_of(c, one_off))
        .unwrap()
        .unwrap();
    assert!(a.step.is_none());
    assert_eq!(a.design.uid, root);

    // Under nothing: no ancestry, and no error.
    let loose = db
        .write_txn("t", |c, m| {
            let loose = task::create(
                c,
                m,
                &task::NewTask::new("task:loose", "x", crate::task::Under::inbox_of("t")),
            )?;
            task::make_loose(c, m, loose)?;
            Ok(loose)
        })
        .unwrap();
    assert!(db
        .read(move |c| plan::ancestry_of(c, loose))
        .unwrap()
        .is_none());
}

#[test]
fn undoing_a_plan_takes_back_the_plan_and_its_steps() {
    let db = db();
    let uid = create(&db, "x");
    let p = new_plan(&db, &uid, &["a", "b"]).unwrap();
    undo_last(&db);
    assert!(plans_of(&db, &uid, true).plans.is_empty());
    let step = p.steps[0].uid.clone();
    assert!(db
        .read(move |c| item::id_for_uid(c, &step))
        .unwrap()
        .is_none());
}

const SESSION: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

fn ask(design: &str, session: &str, cwd: &str) -> prompts::RecordPrompt {
    prompts::RecordPrompt {
        design: design.to_owned(),
        session: session.to_owned(),
        cwd: cwd.to_owned(),
        launch: Launch::Discuss,
        subject: None,
        quote: None,
        title: "Discuss · Code Factory".to_owned(),
    }
}

fn record(db: &Db, a: prompts::RecordPrompt) -> Result<PromptRecord> {
    db.write_txn("t", move |c, m| prompts::record(c, m, &a))
        .map(|r| r.prompt)
}

fn wrote(db: &Db, a: prompts::RecordPrompt) -> bool {
    db.write_txn("t", move |c, m| prompts::record(c, m, &a))
        .unwrap()
        .wrote
}

fn prompts_of(db: &Db, design: &str) -> Vec<PromptRecord> {
    let design = design.to_owned();
    db.read(move |c| prompts::list(c, &design)).unwrap()
}

#[test]
fn a_prompt_is_recorded_under_its_design_by_its_session_uuid() {
    let db = db();
    let uid = create(&db, "x");
    let p = record(&db, ask(&uid, SESSION, "/repos/jkb")).unwrap();
    assert_eq!(p.uid, format!("prompt:{SESSION}"));
    assert_eq!(
        p.session, SESSION,
        "stored as claude --session-id was given it"
    );
    assert_eq!(p.design, uid);
    assert_eq!(p.cwd, "/repos/jkb");
    assert_eq!(p.launch, Launch::Discuss);
    assert_eq!(p.subject, None);
    assert_eq!(p.title, "Discuss · Code Factory");
    let prompt_uid = p.uid.clone();
    let id = db
        .read(move |c| item::id_for_uid(c, &prompt_uid))
        .unwrap()
        .unwrap();
    let design_uid = uid.clone();
    let design_item = db.read(move |c| design_id(c, &design_uid)).unwrap();
    assert_eq!(
        db.read(move |c| containment::parent(c, id)).unwrap(),
        Some(design_item),
        "contained by its design (n:1)"
    );
    assert_eq!(prompts_of(&db, &uid), vec![p.clone()]);

    // Announced on the design's topic, after the update its body was written by.
    let name = topic(&uid);
    let msgs = db
        .read(move |c| crate::mq::tail(c, &name, 10, crate::mq::now_ms()))
        .unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].kind, "update");
    assert_eq!(msgs[1].kind, "prompt");
    assert_eq!(msgs[1].payload["design"], uid.as_str());
    assert_eq!(msgs[1].payload["prompt"], p.uid.as_str());
    // Recording it again from the same place writes nothing, so announces nothing.
    assert!(!wrote(&db, ask(&uid, SESSION, "/repos/jkb")));
    let name = topic(&uid);
    assert_eq!(
        db.read(move |c| crate::mq::tail(c, &name, 10, crate::mq::now_ms()))
            .unwrap()
            .len(),
        2
    );
}

/// A *Discuss* records the start of the passage it was started on — whitespace folded, cut to
/// `MAX_QUOTE_START_CHARS` — so the session can be named by it; it stays as first recorded, and no
/// other launch names a quote.
#[test]
fn a_discuss_records_the_start_of_its_quote() {
    let db = db();
    let uid = create(&db, "x");
    let mut a = ask(&uid, SESSION, "/repos/jkb");
    let long = format!("  The  parser\n reads {}", "a".repeat(100));
    a.quote = Some(long);
    let p = record(&db, a).unwrap();
    let q = p.quote.clone().unwrap();
    assert!(q.starts_with("The parser reads aaa"), "{q}");
    assert!(q.ends_with('…'), "{q}");
    assert_eq!(q.chars().count(), prompts::MAX_QUOTE_START_CHARS);
    assert_eq!(
        prompts_of(&db, &uid),
        vec![p.clone()],
        "read back as recorded"
    );

    // Recorded again (a terminal restarted elsewhere): the quote stays as first recorded.
    let mut again = ask(&uid, SESSION, "/elsewhere");
    again.quote = Some("Another passage".to_owned());
    assert_eq!(record(&db, again).unwrap().quote, p.quote);

    // A short quote is kept whole; a blank one is no quote.
    let s2 = "1f8fad5b-d9cb-469f-a165-70867728950e";
    let mut short = ask(&uid, s2, "/repos/jkb");
    short.quote = Some("Short".to_owned());
    assert_eq!(record(&db, short).unwrap().quote.as_deref(), Some("Short"));
    let s3 = "2f8fad5b-d9cb-469f-a165-70867728950e";
    let mut blank = ask(&uid, s3, "/repos/jkb");
    blank.quote = Some(" \n ".to_owned());
    assert_eq!(record(&db, blank).unwrap().quote, None);

    // Only a Discuss is started on a quote.
    let s4 = "3f8fad5b-d9cb-469f-a165-70867728950e";
    let mut new = ask(&uid, s4, "/repos/jkb");
    new.launch = Launch::New;
    new.quote = Some("Text".to_owned());
    let err = record(&db, new).unwrap_err();
    assert!(err.to_string().contains("only a `discuss`"), "{err}");
}

#[test]
fn a_session_resolves_to_the_prompt_it_was_recorded_with() {
    let db = db();
    let uid = create(&db, "x");
    let of = |session: &'static str| db.read(move |c| prompts::of_session(c, session)).unwrap();
    assert_eq!(of(SESSION), None, "nothing recorded yet");
    let p = record(&db, ask(&uid, SESSION, "/repos/jkb")).unwrap();
    assert_eq!(of(SESSION), Some(p.clone()));
    assert_eq!(
        of("0F8FAD5B-D9CB-469F-A165-70867728950E"),
        Some(p),
        "found from any case of the uuid"
    );
    assert_eq!(
        of("not-a-uuid"),
        None,
        "a session no launch could have recorded is no prompt, not an error"
    );
    assert_eq!(of("00000000-0000-0000-0000-000000000000"), None);
}

#[test]
fn a_session_is_one_prompt_and_rerecording_it_moves_only_its_cwd() {
    let db = db();
    let uid = create(&db, "x");
    assert!(wrote(&db, ask(&uid, SESSION, "/repos/jkb")));
    let first = record(&db, ask(&uid, SESSION, "/repos/jkb")).unwrap();
    let mut again = ask(&uid, SESSION, "/Users/me/repos/jkb");
    again.title = "Something else".to_owned();
    let moved = record(&db, again).unwrap();
    assert_eq!(moved.uid, first.uid);
    assert_eq!(moved.cwd, "/Users/me/repos/jkb");
    assert_eq!(moved.title, first.title, "the first launch named it");
    assert_eq!(prompts_of(&db, &uid).len(), 1);
    undo_last(&db);
    assert_eq!(
        prompts_of(&db, &uid)[0].cwd,
        "/repos/jkb",
        "the move is undone"
    );

    let other = create(&db, "y");
    let err = record(&db, ask(&other, SESSION, "/repos/jkb")).unwrap_err();
    assert!(
        err.to_string().contains("already recorded for design"),
        "{err}"
    );
    assert!(prompts_of(&db, &other).is_empty());
}

#[test]
fn a_prompt_refuses_what_resume_could_not_use() {
    let db = db();
    let uid = create(&db, "x");
    for (session, cwd, title, why) in [
        ("not-a-uuid", "/r", "t", "not a lowercase session uuid"),
        (
            "0f8fad5b-d9cb-469f-a165-70867728950",
            "/r",
            "t",
            "not a lowercase session uuid",
        ),
        (
            "0f8fad5b-d9cb-469f-a165-70867728950g",
            "/r",
            "t",
            "not a lowercase session uuid",
        ),
        // Another spelling is refused, not rewritten: claude was handed the caller's spelling.
        (
            "0F8FAD5B-D9CB-469F-A165-70867728950E",
            "/r",
            "t",
            "not a lowercase session uuid",
        ),
        (
            " 0f8fad5b-d9cb-469f-a165-70867728950e",
            "/r",
            "t",
            "not a lowercase session uuid",
        ),
        (SESSION, "repos/jkb", "t", "absolute path"),
        (SESSION, "/r\0x", "t", "absolute path"),
        (SESSION, "/r", "  \n", "needs a title"),
    ] {
        let mut a = ask(&uid, session, cwd);
        a.title = title.to_owned();
        let err = record(&db, a).unwrap_err();
        assert!(err.to_string().contains(why), "{session} {cwd:?}: {err}");
    }
    let mut a = ask(&uid, SESSION, "/r");
    a.launch = Launch::Task;
    a.subject = Some("task:nope".to_owned());
    assert!(record(&db, a)
        .unwrap_err()
        .to_string()
        .contains("task:nope"));
    assert!(record(&db, ask("design:nope", SESSION, "/r")).is_err());
    assert!(Launch::parse("bogus")
        .unwrap_err()
        .to_string()
        .contains("bogus"));
    assert!(
        prompts_of(&db, &uid).is_empty(),
        "nothing refused was written"
    );

    let plan = new_plan(&db, &uid, &["a"]).unwrap();
    let mut a = ask(&uid, SESSION, "/r");
    a.launch = Launch::Play;
    a.subject = Some(plan.uid.clone());
    a.title = format!("{}\nsecond line", "é".repeat(300));
    let p = record(&db, a).unwrap();
    assert_eq!(p.launch, Launch::Play);
    assert_eq!(p.subject.as_deref(), Some(plan.uid.as_str()));
    assert_eq!(p.title.chars().count(), prompts::MAX_TITLE_CHARS);
    assert!(p.title.ends_with('…') && !p.title.contains('\n'));
}

/// A *Play* names one of this design's plans, a task's *Play* one of its tasks, and a *Discuss* or
/// *New prompt* nothing: the pane lists the subject under the design, so it must be the design's.
#[test]
fn a_prompt_subject_is_the_launchs_kind_and_this_designs() {
    let db = db();
    let uid = create(&db, "x");
    let other = create(&db, "y");
    let plan = new_plan(&db, &uid, &["a"]).unwrap();
    let step = step_id(&db, &plan.steps[0].uid);
    let mine = task_under(&db, step, "task:mine");
    // A one-off, directly under the design.
    let design_uid = uid.clone();
    let design_item = db.read(move |c| design_id(c, &design_uid)).unwrap();
    task_under(&db, design_item, "task:direct");
    let theirs = new_plan(&db, &other, &["b"]).unwrap();
    let their_step = step_id(&db, &theirs.steps[0].uid);
    task_under(&db, their_step, "task:theirs");
    db.write_txn("t", |c, m| {
        task::create(
            c,
            m,
            &task::NewTask::new("task:loose", "x", crate::task::Under::inbox_of("t")),
        )
    })
    .unwrap();

    let try_record = |launch: Launch, subject: &str| {
        let mut a = ask(&uid, SESSION, "/r");
        a.launch = launch;
        a.subject = Some(subject.to_owned());
        record(&db, a).map(|_| ()).map_err(|e| e.to_string())
    };
    for (launch, subject, why) in [
        (Launch::Play, theirs.uid.as_str(), "not this design's"),
        (Launch::Task, "task:theirs", "not this design's"),
        (Launch::Task, "task:loose", "not this design's"),
        (Launch::Play, "task:mine", "is a task"),
        (Launch::Task, plan.uid.as_str(), "is a exec_plan"),
        (Launch::Play, uid.as_str(), "is a design"),
        (Launch::Discuss, plan.uid.as_str(), "names no subject"),
        (Launch::New, "task:mine", "names no subject"),
    ] {
        let err = try_record(launch, subject).unwrap_err();
        assert!(err.contains(why), "{launch:?} {subject}: {err}");
    }
    // A Play and a task's Play are started on something: naming nothing is refused by name.
    for launch in [Launch::Play, Launch::Task] {
        for subject in [None, Some("  ")] {
            let mut a = ask(&uid, SESSION, "/r");
            a.launch = launch;
            a.subject = subject.map(str::to_owned);
            let err = record(&db, a).unwrap_err().to_string();
            assert!(err.contains("name it with a subject"), "{launch:?}: {err}");
        }
    }
    assert!(
        prompts_of(&db, &uid).is_empty(),
        "nothing refused was written"
    );

    try_record(Launch::Task, "task:mine").unwrap();
    // The task then leaves the design: recording the session again (the terminal's toggle) still
    // moves its cwd, since a re-record writes only that and its subject was checked when first
    // recorded.
    db.write_txn("t", move |c, m| {
        containment::contain(c, m, mine, their_step, 0)
    })
    .unwrap();
    let mut again = ask(&uid, SESSION, "/Users/me/r");
    again.launch = Launch::Task;
    again.subject = Some("task:mine".to_owned());
    let moved = record(&db, again).unwrap();
    assert_eq!(moved.cwd, "/Users/me/r");
    assert_eq!(moved.subject.as_deref(), Some("task:mine"));
    for (session, launch, subject) in [
        (
            "11111111-2222-3333-4444-555555555555",
            Launch::Task,
            "task:direct",
        ),
        (
            "22222222-2222-3333-4444-555555555555",
            Launch::Play,
            plan.uid.as_str(),
        ),
    ] {
        let mut a = ask(&uid, session, "/r");
        a.launch = launch;
        a.subject = Some(subject.to_owned());
        record(&db, a).unwrap();
    }
    assert_eq!(prompts_of(&db, &uid).len(), 3);
}

#[test]
fn prompts_list_newest_first_and_undo_takes_one_back() {
    let db = db();
    let uid = create(&db, "x");
    let a = record(&db, ask(&uid, SESSION, "/r")).unwrap();
    let b = record(&db, ask(&uid, "11111111-2222-3333-4444-555555555555", "/r")).unwrap();
    // A plan contained by the same design is not one of its prompts.
    new_plan(&db, &uid, &["a"]).unwrap();
    assert_eq!(prompts_of(&db, &uid), vec![b.clone(), a.clone()]);
    undo_last(&db); // the plan
    undo_last(&db); // b
    assert_eq!(prompts_of(&db, &uid), vec![a]);
    let gone = b.uid;
    assert!(db
        .read(move |c| item::id_for_uid(c, &gone))
        .unwrap()
        .is_none());
}

// ---- export (D55.5–6) ---------------------------------------------------------------------------

fn exported(db: &Db, uid: &str) -> Exported {
    let uid = uid.to_owned();
    db.read(move |c| export::export(c, &uid)).unwrap()
}

/// The body after the generated header, which must parse, name `uid` and hash the body.
fn exported_body(db: &Db, uid: &str) -> String {
    let file = exported(db, uid).text;
    let generated = export::parse(&file);
    let export::Generated::File {
        uid: named, body, ..
    } = generated
    else {
        panic!("not a generated file: {file}");
    };
    assert_eq!(named, uid);
    assert!(generated.intact(), "the header hashes the body: {file}");
    body.to_owned()
}

fn exported_repo(db: &Db, uid: &str) -> Option<String> {
    let id = {
        let uid = uid.to_owned();
        db.read(move |c| design_id(c, &uid)).unwrap()
    };
    db.read(move |c| export::repo_of(c, id)).unwrap()
}

fn set_target(db: &Db, uid: &str, path: &str) -> Result<i64> {
    let (uid, path) = (uid.to_owned(), path.to_owned());
    db.write_txn("t", move |c, m| {
        export::set_doc_target(c, m, &uid, &path)?;
        Ok(m.txn_id)
    })
}

fn changelog_rows(db: &Db) -> i64 {
    db.read(|c| Ok(c.query_row("SELECT count(*) FROM changelog", [], |r| r.get(0))?))
        .unwrap()
}

fn undo_txn(db: &Db, txn: i64) -> Result<usize> {
    db.write_txn("t", move |c, m| crate::undo::undo(c, m, txn))
}

/// D55.6: only approved words reach the file. Uncovered text, an unapproved span, and words edited
/// into an approved span after its approval (which demote the whole span) are all PROPOSED and left
/// out; no span markers.
#[test]
fn an_export_is_the_approved_text_alone_under_a_header_naming_the_version() {
    let db = db();
    let uid = create(
        &db,
        "Intro, not decided.\n## D1\nDecided.\n## D2\nPending.\n",
    );
    assert_eq!(
        exported_body(&db, &uid),
        "",
        "nothing approved, nothing exported"
    );
    let d1 = span(&db, &uid, "## D1\nDecided.\n", Reviewer::Operator).unwrap();
    span(&db, &uid, "## D2\nPending.\n", Reviewer::Operator).unwrap();
    approve_as(&db, &d1, Approver::Operator).unwrap();
    assert_eq!(exported_body(&db, &uid), "## D1\nDecided.\n");
    let file = exported(&db, &uid);
    assert!(!file.text.contains('⟦'), "no span markers: {}", file.text);
    assert_eq!(
        file.text.lines().next().unwrap(),
        export::header(&uid, &cat(&db, &uid).version, "## D1\nDecided.\n")
    );
    // Words of the approved span replaced since its approval are a pending change: the export
    // keeps the approved words until it is approved (D53.5)...
    edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        replace("Decided.", "Decided maybe."),
    )
    .unwrap();
    assert_eq!(exported_body(&db, &uid), "## D1\nDecided.\n");
    // ...and the header names the new version, so a file rendered before reads as drift.
    assert_eq!(
        exported(&db, &uid).text.lines().next().unwrap(),
        export::header(&uid, &cat(&db, &uid).version, "## D1\nDecided.\n")
    );
}

/// D53.5: the export writes each approved span's approved words — never a pending change's added
/// words, always its removed ones, where they were — so an edit in approved text changes the export
/// only once it is approved, with no hole or doubled space in between.
#[test]
fn a_pending_change_leaves_the_export_as_approved_until_it_is_approved() {
    for (edit, what, after) in [
        (replace("not ", ""), "a deletion", "We must log tokens.\n"),
        (
            replace("not", "always"),
            "a replacement",
            "We must always log tokens.\n",
        ),
        (
            replace("must not", "must never"),
            "an insertion with a removal",
            "We must never log tokens.\n",
        ),
        (
            insert_after("must", " never"),
            "an insertion, space after",
            "We must never not log tokens.\n",
        ),
        (
            insert_after("We ", "really "),
            "an insertion, space before",
            "We really must not log tokens.\n",
        ),
    ] {
        let db = db();
        let uid = create(&db, "Kept.\nWe must not log tokens.\n");
        let kept = span(&db, &uid, "Kept.\n", Reviewer::Operator).unwrap();
        let rule = span(&db, &uid, "We must not log tokens.\n", Reviewer::Operator).unwrap();
        approve_as(&db, &kept, Approver::Operator).unwrap();
        approve_as(&db, &rule, Approver::Operator).unwrap();
        assert_eq!(exported_body(&db, &uid), "Kept.\nWe must not log tokens.\n");
        let w = edit_at(&db, &uid, &token(&db, &uid), edit).unwrap();
        assert!(w.demoted.is_empty(), "{what}: {w:?}");
        assert_eq!(
            exported_body(&db, &uid),
            "Kept.\nWe must not log tokens.\n",
            "{what}: the approved words, as approved"
        );
        approve_as(&db, &rule, Approver::Operator).unwrap();
        assert_eq!(
            exported_body(&db, &uid),
            format!("Kept.\n{after}"),
            "{what}"
        );
    }
}

/// A span whose anchors were moved off its words is demoted and left out of the export whole.
#[test]
fn a_demoted_span_is_not_exported_at_all() {
    let db = db();
    let uid = create(&db, "Kept.\nWe must not log tokens.\n");
    let kept = span(&db, &uid, "Kept.\n", Reviewer::Operator).unwrap();
    let rule = span(&db, &uid, "We must not ", Reviewer::Operator).unwrap();
    approve_as(&db, &kept, Approver::Operator).unwrap();
    approve_as(&db, &rule, Approver::Operator).unwrap();
    let w = reanchor(&db, &uid, &rule, 6, 10).unwrap();
    assert_eq!(w.demoted, vec![rule]);
    assert_eq!(exported_body(&db, &uid), "Kept.\n");
}

/// Skipped PROPOSED text between two approved spans leaves at most a paragraph break (a blank line
/// in it), else a line break or a space, and never its words, so spans quoted without their trailing newline do not run together.
#[test]
fn a_skipped_gap_keeps_its_line_breaks_between_spans() {
    let db = db();
    let uid = create(
        &db,
        "## D1\nDecided.\n\n## D2\nPending.\n\n## D3\nAlso decided. Draft. Kept.\n",
    );
    for quote in ["## D1\nDecided.", "## D3\nAlso decided.", "Kept."] {
        let s = span(&db, &uid, quote, Reviewer::Operator).unwrap();
        approve_as(&db, &s, Approver::Operator).unwrap();
    }
    assert_eq!(
        exported_body(&db, &uid),
        "## D1\nDecided.\n\n## D3\nAlso decided. Kept.\n"
    );
}

/// Two approved paragraphs with only the blank line between them uncovered stay two paragraphs,
/// whether their spans include their trailing newline or not.
#[test]
fn two_approved_paragraphs_stay_two_paragraphs() {
    for quotes in [["Para one.", "Para two."], ["Para one.\n", "Para two.\n"]] {
        let db = db();
        let uid = create(&db, "Para one.\n\nPara two.\n");
        for quote in quotes {
            let s = span(&db, &uid, quote, Reviewer::Operator).unwrap();
            approve_as(&db, &s, Approver::Operator).unwrap();
        }
        assert_eq!(
            exported_body(&db, &uid),
            "Para one.\n\nPara two.\n",
            "{quotes:?}"
        );
    }
}

/// A span that ends in the indentation of a list item's continuation still leaves exactly one blank
/// line before the next approved paragraph, not that indentation and two more line breaks.
#[test]
fn a_span_ending_in_indentation_leaves_exactly_one_blank_line() {
    let db = db();
    let uid = create(&db, "- one\n  cont.\n\n  draft\n\n- two\n");
    for quote in ["- one\n  cont.\n\n  ", "- two\n"] {
        let s = span(&db, &uid, quote, Reviewer::Operator).unwrap();
        approve_as(&db, &s, Approver::Operator).unwrap();
    }
    assert_eq!(exported_body(&db, &uid), "- one\n  cont.\n\n- two\n");
}

/// The no-blank-line twin: a span ending in the next line's indentation, with one line skipped,
/// leaves the list tight — no indentation before the next item's line.
#[test]
fn a_span_ending_in_indentation_keeps_a_tight_list_tight() {
    let db = db();
    let uid = create(&db, "- one\n  cont.\n  draft\n- two\n");
    for quote in ["- one\n  cont.\n  ", "- two\n"] {
        let s = span(&db, &uid, quote, Reviewer::Operator).unwrap();
        approve_as(&db, &s, Approver::Operator).unwrap();
    }
    assert_eq!(exported_body(&db, &uid), "- one\n  cont.\n- two\n");
}

/// Skipping one whole line adds nothing when the output already ends one, so a table keeps its
/// rows together: no blank line where a PROPOSED row was.
#[test]
fn a_skipped_table_row_leaves_no_blank_line() {
    let db = db();
    let uid = create(&db, "| a |\n| b |\n| c |\n");
    for quote in ["| a |\n", "| c |\n"] {
        let s = span(&db, &uid, quote, Reviewer::Operator).unwrap();
        approve_as(&db, &s, Approver::Operator).unwrap();
    }
    assert_eq!(exported_body(&db, &uid), "| a |\n| c |\n");
}

/// A file always ends in a newline, so an editor adding one is not drift.
#[test]
fn an_export_ends_in_a_newline() {
    let db = db();
    let uid = create(&db, "Decided, no newline");
    let s = span(&db, &uid, "Decided, no newline", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    assert_eq!(exported_body(&db, &uid), "Decided, no newline\n");
}

/// The header carries the body's hash, so whether a generated file was hand-edited is answered
/// from the file alone — no database.
#[test]
fn the_header_hashes_the_body_so_a_hand_edit_is_seen_without_a_database() {
    let db = db();
    let uid = create(&db, "Decided.\n");
    let s = span(&db, &uid, "Decided.\n", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let file = exported(&db, &uid).text;
    assert!(export::parse(&file).intact());
    let edited = format!("{file}A line nobody approved.\n");
    let parsed = export::parse(&edited);
    assert!(matches!(parsed, export::Generated::File { .. }));
    assert!(!parsed.intact(), "an added line");
    assert!(!export::parse(&file.replace("Decided", "Undecided")).intact());
    // The version token is information only: a design that moved on leaves the file intact.
    let (head, body) = file.split_once('\n').unwrap();
    let token = cat(&db, &uid).version.token();
    let moved = format!("{}\n{body}", head.replace(&token, "99.AAAA"));
    assert!(export::parse(&moved).intact());
}

#[test]
fn only_the_header_marks_a_generated_file() {
    let hash = export::body_hash("body");
    let generated =
        format!("<!-- generated from jkb design design:a-1, edit there (version 1.x, blake3 {hash}) -->\nbody");
    assert_eq!(export::generated_from(&generated), Some("design:a-1"));
    assert!(export::parse(&generated).intact());
    assert_eq!(export::parse("# Hand-written\n"), export::Generated::Hand);
    assert_eq!(export::parse(""), export::Generated::Hand);
    // Prose that mentions the header mid-line, or a fenced block that shows it, is hand-written.
    assert_eq!(
        export::parse("# T\nThe first line reads `<!-- generated from jkb design <uid>, …`.\n"),
        export::Generated::Hand
    );
    // Only the first line decides: a header pushed below it reads as hand-written (D55.6's
    // narrower guarantee — telling it from a doc that quotes the header needs a Markdown parser).
    assert_eq!(
        export::parse(&format!("# T\n```\n{generated}\n```\n")),
        export::Generated::Hand
    );
    assert_eq!(
        export::parse(&format!("\n{generated}")),
        export::Generated::Hand
    );
    // A first line that claims to be the header but does not read is never taken as hand-written:
    // trimmed by hand, no hash, a byte-order mark or indentation in front.
    for bad in [
        "<!-- generated from jkb design design:a-1, edit there -->\nbody".to_owned(),
        "<!-- generated from jkb design design:a-1, edit there (version 1.x) -->\nbody".to_owned(),
        format!("\u{feff}{generated}"),
        format!("  {generated}"),
        "<!-- generated from jkb design\nbody".to_owned(),
        generated.replace(&hash, "XYZ"),
    ] {
        assert!(
            matches!(export::parse(&bad), export::Generated::Malformed(_)),
            "{bad:?}"
        );
        assert_eq!(export::generated_from(&bad), None);
    }
}

/// The doc target is a `docs/` file, one design's alone, recorded and undoable.
#[test]
fn a_doc_target_is_a_docs_file_one_design_owns() {
    let db = db();
    let a = create(&db, "a");
    let b = create(&db, "b");
    for bad in [
        "/abs/docs/a.md",
        "docs/../x.md",
        "docs//a.md",
        "./docs/a.md",
        "README.md",
        "docs/",
        "",
    ] {
        assert!(set_target(&db, &a, bad).is_err(), "{bad:?} accepted");
    }
    set_target(&db, &a, "docs/a.md").unwrap();
    assert_eq!(exported(&db, &a).doc_target.as_deref(), Some("docs/a.md"));
    assert_eq!(exported(&db, &a).repo.as_deref(), Some("jkb"));
    let e = set_target(&db, &b, "docs/a.md").unwrap_err().to_string();
    assert!(e.contains(&a), "{e}");
    // A path is relative to the design's repo: another repo's design may use the same one.
    let web = db
        .write_txn("t", |c, m| {
            super::create(c, m, "web", "Web", "w", &crate::design::Author::operator())
        })
        .unwrap()
        .uid;
    set_target(&db, &web, "docs/a.md").unwrap();
    assert_eq!(exported(&db, &web).repo.as_deref(), Some("web"));
    // Setting it again is no write: no changelog row, so undo takes back the write before it.
    let rows = changelog_rows(&db);
    set_target(&db, &a, "docs/a.md").unwrap();
    assert_eq!(changelog_rows(&db), rows, "a repeat logs nothing");
    set_target(&db, &a, "docs/a2.md").unwrap();
    let listed = db.read(|c| list(c, Some("jkb"), false)).unwrap();
    let row = listed.iter().find(|d| d.uid == a).unwrap();
    assert_eq!(row.meta.doc_target.as_deref(), Some("docs/a2.md"));
    undo_last(&db);
    assert_eq!(exported(&db, &a).doc_target.as_deref(), Some("docs/a.md"));
    // `exports` renders exactly the designs that have a target.
    let all = db.read(|c| export::exports(c, Some("jkb"))).unwrap();
    assert_eq!(
        all.iter().map(|e| e.uid.as_str()).collect::<Vec<_>>(),
        vec![a.as_str()]
    );
}

/// Each key is its own write: undoing an older doc-target write keeps sources recorded since.
#[test]
fn undoing_a_doc_target_keeps_the_sources_recorded_after_it() {
    let db = db();
    let a = create(&db, "a");
    let target_txn = set_target(&db, &a, "docs/a.md").unwrap();
    let source = Source {
        path: "README.md".into(),
        blake3: crate::blob::hash_bytes(b"r"),
    };
    {
        let (a, source) = (a.clone(), source.clone());
        db.write_txn("t", move |c, m| export::add_sources(c, m, &a, &[source]))
            .unwrap();
    }
    undo_txn(&db, target_txn).unwrap();
    let meta = {
        let a = a.clone();
        db.read(move |c| export::meta(c, &a)).unwrap()
    };
    assert_eq!(meta.doc_target, None, "the target write is taken back");
    assert_eq!(meta.sources, vec![source], "the later sources are not");
}

/// Each target and source row records the transaction that last wrote it (as `design_updates`
/// does), so undo of a design's create can tell rows a later transaction wrote; an undo that puts
/// an older value back puts its writer back too.
#[test]
fn target_and_source_rows_record_their_writing_transaction() {
    let db = db();
    let a = create(&db, "a");
    let txns = |sql: &'static str| -> Vec<i64> {
        db.read(move |c| {
            Ok(c.prepare(sql)?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
    };
    let first = set_target(&db, &a, "docs/a.md").unwrap();
    let second = set_target(&db, &a, "docs/b.md").unwrap();
    assert_eq!(txns("SELECT txn_id FROM design_doc_targets"), vec![second]);
    undo_txn(&db, second).unwrap();
    assert_eq!(txns("SELECT txn_id FROM design_doc_targets"), vec![first]);
    let add = |bytes: &'static [u8]| {
        let a = a.clone();
        db.write_txn("t", move |c, m| {
            export::add_sources(
                c,
                m,
                &a,
                &[Source {
                    path: "README.md".into(),
                    blake3: crate::blob::hash_bytes(bytes),
                }],
            )?;
            Ok(m.txn_id)
        })
        .unwrap()
    };
    let recorded = add(b"r");
    let rehashed = add(b"r2");
    assert_eq!(txns("SELECT txn_id FROM design_sources"), vec![rehashed]);
    undo_txn(&db, rehashed).unwrap();
    assert_eq!(txns("SELECT txn_id FROM design_sources"), vec![recorded]);
}

/// Undoing a design's creation would cascade its doc target and sources away with the item, so it
/// is refused while a later transaction wrote either (`DESIGN_OWNED`; the rule is D47's in
/// docs/foundation.md). Each case on its own design, with no later text edit, so only the
/// export table can be what refuses it.
#[test]
fn undoing_a_designs_creation_is_refused_once_a_target_or_source_was_written_since() {
    let created_txn = |db: &Db, uid: &str| -> i64 {
        let uid = uid.to_owned();
        db.read(move |c| {
            Ok(c.query_row(
                "SELECT u.txn_id FROM design_updates u JOIN items i ON i.id = u.design_id
                  WHERE i.uid = ?1 AND u.seq = 1",
                [uid],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };
    // A target written since.
    let db = db();
    let uid = create(&db, "body");
    let created = created_txn(&db, &uid);
    set_target(&db, &uid, "docs/a.md").unwrap();
    let e = undo_txn(&db, created).unwrap_err().to_string();
    assert!(e.contains("design_doc_targets"), "{e}");
    assert_eq!(exported(&db, &uid).doc_target.as_deref(), Some("docs/a.md"));

    // A source written since.
    let db = self::db();
    let uid = create(&db, "body");
    let created = created_txn(&db, &uid);
    {
        let uid = uid.clone();
        db.write_txn("t", move |c, m| {
            export::add_sources(
                c,
                m,
                &uid,
                &[Source {
                    path: "README.md".into(),
                    blake3: crate::blob::hash_bytes(b"r"),
                }],
            )
        })
        .unwrap();
    }
    let e = undo_txn(&db, created).unwrap_err().to_string();
    assert!(e.contains("design_sources"), "{e}");
    let uid2 = uid.clone();
    assert_eq!(
        db.read(move |c| export::meta(c, &uid2))
            .unwrap()
            .sources
            .len(),
        1
    );
    // Once the later write is undone, the creation undoes.
    undo_last(&db);
    undo_txn(&db, created).unwrap();
}

/// An undo restoring an older target does not go through `set_doc_target`, so it can put two
/// designs of one repo on one file; the export of that repo then refuses, naming both, rather than
/// letting them overwrite each other.
#[test]
fn an_undo_that_puts_two_designs_on_one_file_fails_the_export() {
    let db = db();
    let a = create(&db, "a");
    let b = create(&db, "b");
    set_target(&db, &a, "docs/a.md").unwrap();
    let moved = set_target(&db, &a, "docs/a2.md").unwrap();
    set_target(&db, &b, "docs/a.md").unwrap();
    undo_txn(&db, moved).unwrap();
    let e = db
        .read(|c| export::exports(c, Some("jkb")))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains(&a) && e.contains(&b) && e.contains("docs/a.md"),
        "{e}"
    );
    // A single-design export refuses too, either design.
    for uid in [&a, &b] {
        let uid = uid.clone();
        let e = db
            .read(move |c| export::export(c, &uid))
            .unwrap_err()
            .to_string();
        assert!(e.contains("docs/a.md"), "{e}");
    }
}

/// `jkb ns mv` of a design into a repo where its target is taken does not go through
/// `set_doc_target`; the export then refuses, naming both.
#[test]
fn a_move_into_a_repo_where_the_path_is_taken_fails_the_export() {
    let db = db();
    let a = create(&db, "a");
    set_target(&db, &a, "docs/a.md").unwrap();
    let b = db
        .write_txn("t", |c, m| {
            super::create(c, m, "web", "B", "b", &crate::design::Author::operator())
        })
        .unwrap()
        .uid;
    set_target(&db, &b, "docs/a.md").unwrap();
    db.write_txn("t", |c, m| {
        crate::ns::move_subtree(c, m, "designs/web", "designs/jkb/web")
    })
    .unwrap();
    assert_eq!(exported_repo(&db, &b).as_deref(), Some("jkb"));
    let b2 = b.clone();
    let e = db
        .read(move |c| export::export(c, &b2))
        .unwrap_err()
        .to_string();
    assert!(e.contains(&a) && e.contains(&b), "{e}");
}

/// A design's repo is its namespace now, so one file per repo holds across `jkb ns mv`: the moved
/// design's target counts in the repo it moved to, and no longer in the one it left.
#[test]
fn doc_target_uniqueness_follows_a_namespace_move() {
    let db = db();
    let a = create(&db, "a");
    set_target(&db, &a, "docs/a.md").unwrap();
    db.write_txn("t", |c, m| {
        crate::ns::move_subtree(c, m, "designs/jkb", "designs/web")
    })
    .unwrap();
    assert_eq!(exported(&db, &a).repo.as_deref(), Some("web"));
    let b = db
        .write_txn("t", |c, m| {
            super::create(c, m, "web", "B", "b", &crate::design::Author::operator())
        })
        .unwrap()
        .uid;
    let e = set_target(&db, &b, "docs/a.md").unwrap_err().to_string();
    assert!(
        e.contains(&a),
        "the moved design holds the file in its new repo: {e}"
    );
    let c = create(&db, "c");
    set_target(&db, &c, "docs/a.md").unwrap();
}

/// D55.5: sources are recorded by path with their blake3; recording a path again re-hashes it, and
/// recording it unchanged is no write.
#[test]
fn sources_are_recorded_by_path_and_rehashed_in_place() {
    let db = db();
    let uid = create(&db, "x");
    let add = |sources: Vec<Source>| {
        let uid = uid.clone();
        db.write_txn("t", move |c, m| export::add_sources(c, m, &uid, &sources))
    };
    let src = |path: &str, bytes: &[u8]| Source {
        path: path.to_owned(),
        blake3: crate::blob::hash_bytes(bytes),
    };
    add(vec![
        src("docs/a.md", b"a"),
        src("openspec/x/design.md", b"x"),
    ])
    .unwrap();
    let rows = changelog_rows(&db);
    add(vec![src("docs/a.md", b"a")]).unwrap();
    assert_eq!(
        changelog_rows(&db),
        rows,
        "an unchanged source logs nothing"
    );
    add(vec![src("docs/a.md", b"a2")]).unwrap();
    let meta = {
        let uid = uid.clone();
        db.read(move |c| export::meta(c, &uid)).unwrap()
    };
    assert_eq!(
        meta.sources,
        vec![src("docs/a.md", b"a2"), src("openspec/x/design.md", b"x")]
    );
    let row = {
        let uid = uid.clone();
        db.read(move |c| row(c, &uid)).unwrap()
    };
    assert_eq!(row.meta, meta);
    // Undo re-hash: the old hash comes back, the other source stays.
    undo_last(&db);
    let meta = {
        let uid = uid.clone();
        db.read(move |c| export::meta(c, &uid)).unwrap()
    };
    assert_eq!(
        meta.sources,
        vec![src("docs/a.md", b"a"), src("openspec/x/design.md", b"x")]
    );
    assert!(add(vec![Source {
        path: "a.md".into(),
        blake3: "not-hex".into()
    }])
    .is_err());
    assert!(add(vec![src("../a.md", b"a")]).is_err());
}

// ---- review round 1 (subtask 3): approval attests to a range, read-version approval, the
// ---- applied delta, the create undo, derived-state gates ---------------------------------------

/// Re-anchor `span` over UTF-16 `[start, end)` as an app peer would, through `design.apply`.
fn reanchor(db: &Db, uid: &str, span: &str, start: u32, end: u32) -> Result<Written> {
    let peer = peer_of(db, uid);
    let ((), update) = peer
        .change(|txn, body, spans| Crdt::anchor(txn, body, spans, span, start, end))
        .unwrap();
    apply_bytes(db, uid, update.unwrap())
}

/// Must-fix 1: an approval attests to the words in the span, not to whatever the anchors cover
/// later. Moving an approved span's anchors over other text through `design.apply` makes that text
/// a pending change (D53.5) — never approved words — and moving them off its approved words demotes
/// it whole.
#[test]
fn moving_an_approved_spans_anchors_over_other_text_demotes_it() {
    let db = db();
    let uid = create(&db, "one. two. three.");
    let one = span(&db, &uid, "one.", Reviewer::Operator).unwrap();
    approve_as(&db, &one, Approver::Operator).unwrap();
    let w = reanchor(&db, &uid, &one, 0, 16).unwrap();
    assert!(w.demoted.is_empty(), "{w:?}");
    let v = view_of(&db, &uid, &one);
    assert_eq!(v.text, "one. two. three.");
    let c = one_change(&db, &uid, &one);
    assert_eq!((c.removed.as_str(), c.added.as_str()), ("", " two. three."));
    assert_eq!(approved(&db, &uid), "one.");
    // Shrinking the anchors off approved words demotes it too: they no longer hold what was read.
    let b = {
        let uid = create(&db, "alpha beta gamma");
        let b = span(&db, &uid, "alpha beta", Reviewer::Operator).unwrap();
        approve_as(&db, &b, Approver::Operator).unwrap();
        reanchor(&db, &uid, &b, 0, 5).unwrap();
        view_of(&db, &uid, &b)
    };
    assert_eq!(b.state, SpanState::Proposed, "{b:?}");
    // …and none of its pieces still draws as approved: the editor draws from the pieces.
    assert!(b.demoted);
    assert!(
        b.pieces.iter().all(|p| p.state == SpanState::Proposed),
        "{b:?}"
    );
}

/// Review changes, round 1: `read` says which unapproved text is new and which was edited since
/// its approval, so a screen listing them decides nothing itself — a passage edited since approval
/// cannot be undone as new text, and is not offered so.
#[test]
fn reading_a_design_says_which_unapproved_text_is_new_and_which_was_edited_since_approved() {
    let db = db();
    let uid = create(&db, "alpha beta gamma. Fresh.");
    let b = span(&db, &uid, "alpha beta", Reviewer::Operator).unwrap();
    approve_as(&db, &b, Approver::Operator).unwrap();
    reanchor(&db, &uid, &b, 0, 5).unwrap();
    let never = {
        let u = uid.clone();
        db.read(move |c| read(c, &u)).unwrap()
    };
    let said: Vec<(&str, bool, Option<&str>)> = never
        .unapproved
        .iter()
        .map(|u| (u.text.as_str(), u.edited, u.span.as_deref()))
        .collect();
    assert_eq!(
        said,
        [
            ("alpha", true, Some(b.as_str())),
            ("beta gamma. Fresh.", false, None)
        ]
    );
    // A span never approved is new text, though a span covers it.
    let fresh = span(&db, &uid, "Fresh.", Reviewer::Operator).unwrap();
    let u = uid.clone();
    let now = db.read(move |c| read(c, &u)).unwrap();
    assert!(
        now.unapproved
            .iter()
            .any(|u| u.span.as_deref() == Some(fresh.as_str()) && !u.edited),
        "{:?}",
        now.unapproved
    );
}

/// Must-fix 1: the overlap rule holds for a span written through `design.apply`, too.
#[test]
fn an_applied_update_that_makes_spans_overlap_is_refused() {
    let db = db();
    let uid = create(&db, "one. two. three.");
    span(&db, &uid, "one.", Reviewer::Operator).unwrap();
    let b = span(&db, &uid, "three.", Reviewer::Operator).unwrap();
    let before = rows(&db, &uid);
    let e = reanchor(&db, &uid, &b, 0, 16).unwrap_err();
    assert!(e.to_string().contains("overlap"), "{e}");
    assert_eq!(rows(&db, &uid), before, "a refused update was stored");
    // Re-anchoring clear of the other span is fine.
    reanchor(&db, &uid, &b, 5, 16).unwrap();
}

#[derive(Debug, Clone)]
enum Op {
    Insert(usize, char),
    Delete(usize, usize),
    Reanchor(usize, usize),
    Replace(usize, usize, char),
    SendBack,
    Undo,
}

fn op() -> impl proptest::strategy::Strategy<Value = Op> {
    use proptest::prelude::*;
    prop_oneof![
        3 => (0usize..64, prop::char::range('A', 'Z')).prop_map(|(p, c)| Op::Insert(p, c)),
        3 => (0usize..64, 1usize..4).prop_map(|(p, n)| Op::Delete(p, n)),
        1 => (0usize..64, 0usize..64).prop_map(|(a, b)| Op::Reanchor(a, b)),
        2 => (0usize..64, 1usize..4, prop::char::range('A', 'Z'))
            .prop_map(|(p, n, c)| Op::Replace(p, n, c)),
        1 => Just(Op::SendBack),
        2 => Just(Op::Undo),
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// The property that pins D53.5 ("A change is the difference between the text and its approved
    /// words"): **a span's attested words change only by an approval, and the export equals the
    /// attested text under any sequence of edits, peers and undos.** And no inserted text ever
    /// reads approved — it is a pending change — unless an undo puts back exactly the words taken.
    ///
    /// Every body character is distinct and every inserted one is upper case (the body has none),
    /// so the approved words are the quote: the export is the quote while the span's anchors hold
    /// its words, and nothing at all once they were moved off them (the span demoted).
    #[test]
    fn a_span_reads_approved_only_while_its_text_is_the_approved_words(
        len in 6usize..24,
        lo in 0usize..24,
        width in 1usize..8,
        ops in proptest::collection::vec(op(), 1..10),
    ) {
        // Distinct characters, so every quote is unique.
        let body: String = "abcdefghijklmnopqrstuvwxyz0123456789".chars().take(len).collect();
        let lo = lo % len;
        let hi = (lo + width).min(len);
        let quote = body[lo..hi].to_owned();
        let db = db();
        let uid = create(&db, &body);
        let s = span(&db, &uid, &quote, Reviewer::Operator).unwrap();
        approve_as(&db, &s, Approver::Operator).unwrap();
        let attestation = |db: &Db| {
            let s = s.clone();
            db.read(move |c| Ok(span_item(c, &s).ok().map(|(i, _, _)| i.metadata["approval"].clone())))
                .unwrap()
        };
        let signed = attestation(&db);
        let last_txn = |db: &Db| -> i64 {
            db.read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
                .unwrap()
        };
        let mut edits: Vec<i64> = Vec::new();
        let mut was_demoted = false;
        for o in ops {
            let now = text(&db, &uid);
            let n = u32::try_from(now.len()).unwrap();
            let wrote = match o {
                Op::Insert(p, c) => {
                    let p = u32::try_from(p).unwrap() % (n + 1);
                    let peer = peer_of(&db, &uid);
                    let ((), u) = peer
                        .change(|txn, body, _| {
                            body.insert(txn, p, &c.to_string());
                            Ok(())
                        })
                        .unwrap();
                    apply_bytes(&db, &uid, u.unwrap()).unwrap();
                    true
                }
                Op::Delete(p, k) if n > 0 => {
                    let p = u32::try_from(p).unwrap() % n;
                    let k = u32::try_from(k).unwrap().min(n - p);
                    let peer = peer_of(&db, &uid);
                    let ((), u) = peer
                        .change(|txn, body, _| {
                            body.remove_range(txn, p, k);
                            Ok(())
                        })
                        .unwrap();
                    apply_bytes(&db, &uid, u.unwrap()).unwrap();
                    true
                }
                Op::Reanchor(a, b) if n > 0 => {
                    let a = u32::try_from(a).unwrap() % n;
                    let b = u32::try_from(b).unwrap() % n;
                    let (a, b) = (a.min(b), a.max(b) + 1);
                    reanchor(&db, &uid, &s, a, b).is_ok()
                }
                Op::Replace(p, k, c) if n > 0 => {
                    // One write: the words at `p` deleted and a character written in their place —
                    // at a span's first or last word, the edge rule's case.
                    let p = u32::try_from(p).unwrap() % n;
                    let k = u32::try_from(k).unwrap().min(n - p);
                    let peer = peer_of(&db, &uid);
                    let ((), u) = peer
                        .change(|txn, body, _| {
                            body.remove_range(txn, p, k);
                            body.insert(txn, p, &c.to_string());
                            Ok(())
                        })
                        .unwrap();
                    apply_bytes(&db, &uid, u.unwrap()).unwrap();
                    true
                }
                Op::SendBack => {
                    let first = view_of(&db, &uid, &s).changes.first().cloned();
                    match first {
                        Some(c) => {
                            let sent = send_back_now(&db, &uid, &c).unwrap();
                            proptest::prop_assert!(matches!(sent, Settled::Now(_)));
                            proptest::prop_assert!(
                                !changes_of(&db, &uid, &s).iter().any(|d| d.word == c.word),
                                "the change sent back is still pending"
                            );
                            true
                        }
                        None => false,
                    }
                }
                Op::Undo => {
                    // The newest edit not yet undone: never the approval, which is not an edit.
                    if let Some(txn) = edits.pop() {
                        let _ = db.write_txn("t", move |c, m| crate::undo::undo(c, m, txn));
                    }
                    false
                }
                Op::Delete(..) | Op::Reanchor(..) | Op::Replace(..) => false,
            };
            if wrote {
                edits.push(last_txn(&db));
            }
            let exported = approved(&db, &uid);
            // A span whose approval no longer held (demoted) is gone once a write empties it.
            if attestation(&db).is_none() {
                proptest::prop_assert!(was_demoted, "an approved span went");
                proptest::prop_assert_eq!(exported, "");
                break;
            }
            // The attested words change only by an approval: no edit, peer or undo touches them.
            proptest::prop_assert_eq!(&attestation(&db), &signed);
            let v = view_of(&db, &uid, &s);
            was_demoted = v.demoted;
            if v.state == SpanState::Proposed {
                proptest::prop_assert!(v.demoted, "PROPOSED only when demoted: {:?}", v);
                proptest::prop_assert_eq!(exported, "");
            } else {
                proptest::prop_assert_eq!(&exported, &quote, "{:?}", v);
                // No inserted character reads approved.
                for p in &v.pieces {
                    proptest::prop_assert!(
                        p.state == SpanState::Proposed || !p.text.chars().any(|c| c.is_ascii_uppercase()),
                        "inserted text reads approved: {:?}", v
                    );
                }
            }
        }
    }
}

/// Must-fix 2: what `design.apply` stores is the change it made, so undoing a peer's full-state
/// update (sync step 2 carries the whole delete set) reverts only that change — the text deleted
/// long before stays deleted.
#[test]
fn undoing_a_full_state_update_reverts_only_what_it_changed() {
    let db = db();
    let uid = create(&db, "A B C");
    edit_at(&db, &uid, &token(&db, &uid), replace("B ", "")).unwrap();
    assert_eq!(text(&db, &uid), "A C");
    let peer = peer_of(&db, &uid);
    peer.change(|txn, body, _| {
        body.insert(txn, 3, "!");
        Ok(())
    })
    .unwrap();
    apply_bytes(&db, &uid, peer.encode_state()).unwrap();
    assert_eq!(text(&db, &uid), "A C!");
    undo_last(&db);
    assert_eq!(text(&db, &uid), "A C");
}

/// Must-fix 3: undoing a design's creation deletes the item, which would cascade every later update
/// away — refused once anything else wrote to the design; still allowed while nothing has.
#[test]
fn undoing_a_designs_creation_is_refused_once_it_was_written_since() {
    let db = db();
    let uid = create(&db, "body");
    let u = uid.clone();
    let created: i64 = db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT u.txn_id FROM design_updates u JOIN items i ON i.id = u.design_id
                  WHERE i.uid = ?1 AND u.seq = 1",
                [u],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("body", " more")).unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, created))
        .unwrap_err();
    assert!(e.to_string().contains("design_updates"), "{e}");
    assert_eq!(text(&db, &uid), "body more");
}

/// Must-fix 4: an approval is of the version the reviewer read. A span changed since is refused;
/// a change elsewhere in the design is not the span's and does not stop it.
#[test]
fn approval_is_at_the_version_read_and_refused_when_the_span_changed_since() {
    let db = db();
    let uid = create(&db, "Store it in Postgres. Other.");
    let s = span(&db, &uid, "Store it in Postgres.", Reviewer::Operator).unwrap();
    let read = token(&db, &uid);
    edit_at(&db, &uid, &token(&db, &uid), replace("Postgres", "MongoDB")).unwrap();
    let e = approve_at(&db, &s, &read, Approver::Operator).unwrap_err();
    assert!(e.to_string().contains("changed since"), "{e}");
    assert_eq!(view_of(&db, &uid, &s).state, SpanState::Proposed);

    let read = token(&db, &uid);
    edit_at(&db, &uid, &token(&db, &uid), replace("Other.", "Else.")).unwrap();
    let v = approve_at(&db, &s, &read, Approver::Operator).unwrap();
    assert_eq!(v.state, SpanState::Approved);
    assert_eq!(v.text, "Store it in MongoDB.");
    assert!(approve_at(&db, &s, "nonsense", Approver::Operator).is_err());
}

/// A span whose anchors a peer removed reads PROPOSED, and `stage` agrees with that derived state.
#[test]
fn an_unanchored_approved_span_is_not_staged() {
    let db = db();
    let uid = create(&db, "one. two.");
    let s = span(&db, &uid, "one.", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let plan = new_plan(&db, &uid, &["s"]).unwrap();
    let peer = peer_of(&db, &uid);
    let sp = s.clone();
    let ((), u) = peer
        .change(|txn, _, spans| {
            yrs::Map::remove(spans, txn, &sp);
            Ok(())
        })
        .unwrap();
    apply_bytes(&db, &uid, u.unwrap()).unwrap();
    let v = view_of(&db, &uid, &s);
    assert!(!v.anchored);
    assert_eq!(v.state, SpanState::Proposed);
    let e = stage_into(&db, &s, &plan.steps[0].uid).unwrap_err();
    assert!(e.to_string().contains("PROPOSED"), "{e}");
}

/// A span never approved whose words were all deleted covers nothing, so it is gone; brought back
/// by `jkb undo` (which removes no span, and puts the words back as new characters beside it) it
/// covers no words, and an approval attests to words, so it is refused.
#[test]
fn a_span_with_no_words_is_not_approved() {
    let db = db();
    let uid = create(&db, "aXb");
    let s = span(&db, &uid, "X", Reviewer::Operator).unwrap();
    let w = edit_at(&db, &uid, &token(&db, &uid), replace("X", "")).unwrap();
    assert_eq!(w.gone, vec![s.clone()]);
    let e = approve_at(&db, &s, &token(&db, &uid), Approver::Operator).unwrap_err();
    assert!(e.to_string().contains("no span"), "{e}");
    undo_last(&db);
    assert_eq!(text(&db, &uid), "aXb");
    let v = view_of(&db, &uid, &s);
    assert_eq!(v.start, v.end, "{v:?}");
    let e = approve_as(&db, &s, Approver::Operator).unwrap_err();
    assert!(e.to_string().contains("covers no words"), "{e}");
}

/// IMPLEMENTED needs every staged step to have tasks, all done: one step's finished work does not
/// stand in for another step's.
#[test]
fn implemented_needs_tasks_done_under_every_staged_step() {
    let db = db();
    let uid = create(&db, "Do both.");
    let s = span(&db, &uid, "Do both.", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let plan = new_plan(&db, &uid, &["one", "two"]).unwrap();
    stage_into(&db, &s, &plan.steps[0].uid).unwrap();
    stage_into(&db, &s, &plan.steps[1].uid).unwrap();
    let t1 = task_under(&db, step_id(&db, &plan.steps[0].uid), "task:one");
    set_status(&db, t1, TaskStatus::Done);
    assert_eq!(view_of(&db, &uid, &s).state, SpanState::Staged);
    let t2 = task_under(&db, step_id(&db, &plan.steps[1].uid), "task:two");
    set_status(&db, t2, TaskStatus::Done);
    assert_eq!(view_of(&db, &uid, &s).state, SpanState::Implemented);
}

/// A span is staged only into a step of its own design's plans.
#[test]
fn a_span_is_not_staged_into_another_designs_plan() {
    let db = db();
    let mine = create(&db, "Mine.");
    let s = span(&db, &mine, "Mine.", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let other = create(&db, "Theirs.");
    let theirs = new_plan(&db, &other, &["x"]).unwrap();
    let e = stage_into(&db, &s, &theirs.steps[0].uid).unwrap_err();
    assert!(e.to_string().contains("another design"), "{e}");
    let own = new_plan(&db, &mine, &["y"]).unwrap();
    stage_into(&db, &s, &own.steps[0].uid).unwrap();
}

/// An approval and a staging are announced on the design's topic, so a subscriber redraws states.
#[test]
fn approving_and_staging_are_announced_on_the_designs_topic() {
    let db = db();
    let uid = create(&db, "Announce me.");
    let s = span(&db, &uid, "Announce me.", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let plan = new_plan(&db, &uid, &["s"]).unwrap();
    stage_into(&db, &s, &plan.steps[0].uid).unwrap();
    let name = topic(&uid);
    let msgs = db
        .read(move |c| crate::mq::tail(c, &name, 50, crate::mq::now_ms()))
        .unwrap();
    let states: Vec<&str> = msgs
        .iter()
        .filter(|m| m.kind == "span")
        .map(|m| m.payload["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["APPROVED", "STAGED"]);
}

/// Past `COMPACT_AT` rows a write folds the older ones away, keeping the newest `COMPACT_KEEP`: the
/// text is unchanged and the newest update can still be undone.
#[test]
fn a_long_editing_session_is_compacted_as_it_goes() {
    let db = db();
    let uid = create(&db, "x");
    let n = usize::try_from(COMPACT_AT).unwrap() + 4;
    for _ in 0..n {
        edit_at(&db, &uid, &token(&db, &uid), insert_after("x", "y")).unwrap();
    }
    assert!(rows(&db, &uid) <= COMPACT_AT, "{}", rows(&db, &uid));
    let expect = format!("x{}", "y".repeat(n));
    assert_eq!(text(&db, &uid), expect);
    undo_last(&db);
    assert_eq!(text(&db, &uid), format!("x{}", "y".repeat(n - 1)));
}

#[test]
fn a_span_with_no_width_renders_its_open_marker_before_its_close() {
    let db = db();
    let uid = create(&db, "aXb");
    let s = span(&db, &uid, "X", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    edit_at(&db, &uid, &token(&db, &uid), replace("X", "")).unwrap();
    assert_eq!(
        render(&cat(&db, &uid)),
        format!("a⟦{s} APPROVED⟧⟦-\"X\"⟧⟦/{s}⟧b")
    );
}

// ---- review round 2 ----------------------------------------------------------------------------

/// The overlap rule holds for `jkb undo` too: reverting an update that shrank a span, after a
/// neighbour was added in the room it made, would lay the span back over the neighbour.
#[test]
fn undoing_an_anchor_shrinking_update_over_a_newer_neighbour_is_refused() {
    let db = db();
    let uid = create(&db, "one. two. three.");
    let a = span(&db, &uid, "one. two.", Reviewer::Operator).unwrap();
    reanchor(&db, &uid, &a, 0, 4).unwrap();
    let shrink: i64 = db
        .read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
        .unwrap();
    let b = span(&db, &uid, "two.", Reviewer::Operator).unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, shrink))
        .unwrap_err();
    assert!(e.to_string().contains("overlap"), "{e}");
    let (va, vb) = (view_of(&db, &uid, &a), view_of(&db, &uid, &b));
    assert!(va.end <= vb.start, "{va:?} {vb:?}");
}

fn span_messages(db: &Db, uid: &str) -> Vec<String> {
    let name = topic(uid);
    db.read(move |c| crate::mq::tail(c, &name, 50, crate::mq::now_ms()))
        .unwrap()
        .into_iter()
        .filter(|m| m.kind == "span")
        .map(|m| m.payload["state"].as_str().unwrap().to_owned())
        .collect()
}

/// `jkb undo` of an approval or a staging is announced like the approval or staging was, so an
/// open editor does not keep drawing the reverted state.
#[test]
fn undoing_an_approval_or_a_staging_is_announced() {
    let db = db();
    let uid = create(&db, "Announce me.");
    let s = span(&db, &uid, "Announce me.", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let plan = new_plan(&db, &uid, &["s"]).unwrap();
    stage_into(&db, &s, &plan.steps[0].uid).unwrap();
    undo_last(&db);
    assert_eq!(view_of(&db, &uid, &s).state, SpanState::Approved);
    let plan_txn: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT MAX(txn_id) FROM changelog WHERE entity_type = 'items' AND op = 'update'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    db.write_txn("t", move |c, m| crate::undo::undo(c, m, plan_txn))
        .unwrap();
    assert_eq!(view_of(&db, &uid, &s).state, SpanState::Proposed);
    assert_eq!(
        span_messages(&db, &uid),
        ["APPROVED", "STAGED", "APPROVED", "PROPOSED"]
    );
}

/// `archived` and IMPLEMENTED read one per-step count: a plan with a step holding no tasks is not
/// archived, so it is never hidden while a span staged into that step is still STAGED.
#[test]
fn a_plan_with_an_empty_step_is_not_archived() {
    let db = db();
    let uid = create(&db, "Do both.");
    let s = span(&db, &uid, "Do both.", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let p = new_plan(&db, &uid, &["one", "two"]).unwrap();
    stage_into(&db, &s, &p.steps[1].uid).unwrap();
    let t = task_under(&db, step_id(&db, &p.steps[0].uid), "task:one");
    set_status(&db, t, TaskStatus::Done);
    assert_eq!(view_of(&db, &uid, &s).state, SpanState::Staged);
    let listed = plans_of(&db, &uid, true);
    assert!(!listed.plans[0].archived);
    let finished: Vec<bool> = listed.plans[0].steps.iter().map(|s| s.finished).collect();
    assert_eq!(finished, [true, false], "the empty step is not finished");
    let t2 = task_under(&db, step_id(&db, &p.steps[1].uid), "task:two");
    set_status(&db, t2, TaskStatus::Done);
    assert_eq!(view_of(&db, &uid, &s).state, SpanState::Implemented);
    let listed = plans_of(&db, &uid, true);
    assert!(listed.plans[0].archived);
    assert!(
        listed.plans[0].steps.iter().all(|s| s.finished),
        "archived is every step finished"
    );
}

/// Approval over text with surrogate pairs before and inside the span: the attested ids are
/// counted in UTF-16 units, as a string item's clock is, so an edit outside keeps it APPROVED and
/// one inside demotes it.
#[test]
fn approval_counts_surrogate_pairs_in_utf16_units() {
    let db = db();
    // Several items, each with surrogate pairs, before and inside the span: an offset counted in
    // anything but UTF-16 units lands on the wrong item's ids.
    let uid = create(&db, "head. Keep Ferris here. tail");
    edit_at(&db, &uid, &token(&db, &uid), insert_after("head.", " 🦀🦀")).unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("tail", " 🦀")).unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("Keep", " 🦀")).unwrap();
    edit_at(&db, &uid, &token(&db, &uid), replace("head.", "🦀 head.")).unwrap();
    assert_eq!(
        text(&db, &uid),
        "🦀 head. 🦀🦀 Keep 🦀 Ferris here. tail 🦀"
    );
    let s = span(&db, &uid, "Keep 🦀 Ferris here.", Reviewer::Operator).unwrap();
    let v = approve_as(&db, &s, Approver::Operator).unwrap();
    assert_eq!(v.state, SpanState::Approved, "{v:?}");
    assert_eq!(v.text, "Keep 🦀 Ferris here.");
    edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        insert_after("🦀 head.", " 🦀🦀"),
    )
    .unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("tail 🦀", " 🦀")).unwrap();
    let v = view_of(&db, &uid, &s);
    assert_eq!(v.state, SpanState::Approved, "{v:?}");
    assert_eq!(v.text, "Keep 🦀 Ferris here.");
    let w = edit_at(&db, &uid, &token(&db, &uid), insert_after("Keep 🦀", "🦀")).unwrap();
    assert!(w.demoted.is_empty(), "{w:?}");
    // The change is exactly the inserted pair: an offset counted in anything but UTF-16 units lands
    // elsewhere, and would leave an approved word in the change or the pair outside it.
    let c = one_change(&db, &uid, &s);
    assert_eq!((c.removed.as_str(), c.added.as_str()), ("", "🦀"));
    let v = view_of(&db, &uid, &s);
    let pieces: Vec<(&str, SpanState)> = v
        .pieces
        .iter()
        .map(|p| (p.text.as_str(), p.state))
        .collect();
    assert_eq!(
        pieces,
        [
            ("Keep 🦀", SpanState::Approved),
            ("🦀", SpanState::Proposed),
            (" Ferris here.", SpanState::Approved),
        ]
    );
    approve_now(&db, &uid, &c).unwrap();
    assert_eq!(approved(&db, &uid), "Keep 🦀🦀 Ferris here.");
    // A replacement beside a pair: the change holds exactly the words replaced and written.
    edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        replace(" Ferris", " Ferris🦀"),
    )
    .unwrap();
    let c = one_change(&db, &uid, &s);
    assert_eq!(
        (c.removed.as_str(), c.added.as_str()),
        (" Ferris", " Ferris🦀")
    );
    assert_eq!(approved(&db, &uid), "Keep 🦀🦀 Ferris here.");
}

// ---- review rounds 3-4: the design-only creation guard -----------------------------------------

/// A later edit that was itself undone no longer holds the design's creation: undo the edit (its
/// forward revert is no work of its own), then the creation undoes.
#[test]
fn a_designs_creation_is_undone_once_the_later_edits_are_undone() {
    let db = db();
    let uid = create(&db, "");
    let made: i64 = db
        .read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
        .unwrap();
    let peer = Crdt::new();
    let ((), u) = peer
        .change(|txn, body, _| {
            body.insert(txn, 0, "later words");
            Ok(())
        })
        .unwrap();
    apply_bytes(&db, &uid, u.unwrap()).unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, made))
        .unwrap_err();
    assert!(e.to_string().contains("design_updates"), "{e}");
    undo_last(&db);
    db.write_txn("t", move |c, m| crate::undo::undo(c, m, made))
        .unwrap();
    let u = uid.clone();
    assert!(db.read(move |c| read(c, &u)).is_err());
}

/// A compaction is never undone, so a compacted design keeps its creation.
#[test]
fn a_compacted_designs_creation_is_not_undone() {
    let db = db();
    let uid = create(&db, "body");
    let made: i64 = db
        .read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
        .unwrap();
    let u = uid.clone();
    db.write_txn("t", move |c, m| compact(c, m, &u)).unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, made))
        .unwrap_err();
    assert!(e.to_string().contains("compacted"), "{e}");
}

/// The compaction refusal comes first: it is permanent, so the refusal must not name a later
/// transaction to undo instead (that would undo the user's own edits for nothing).
#[test]
fn a_compacted_designs_refusal_comes_before_naming_later_work() {
    let db = db();
    let uid = create(&db, "body");
    let made: i64 = db
        .read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
        .unwrap();
    let u = uid.clone();
    db.write_txn("t", move |c, m| compact(c, m, &u)).unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("body", " more")).unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, made))
        .unwrap_err()
        .to_string();
    assert!(e.contains("compacted"), "{e}");
    assert!(!e.contains("undo transaction"), "{e}");
}

/// The refusal names the newest later transaction — the one `jkb undo` takes back next.
#[test]
fn a_designs_creation_refusal_names_the_newest_later_transaction() {
    let db = db();
    let uid = create(&db, "a");
    let made: i64 = db
        .read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
        .unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("a", "b")).unwrap();
    edit_at(&db, &uid, &token(&db, &uid), insert_after("ab", "c")).unwrap();
    let newest: i64 = db
        .read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM design_updates", [], |r| r.get(0))?))
        .unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, made))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains(&format!("undo transaction {newest} first")),
        "{e}"
    );
}

/// A `stages` edge written around `design.stage` (`jkb inv link <span> stages <step>`) into another
/// design's plan does not make the span STAGED: the state counts only its own design's steps.
#[test]
fn a_stages_edge_into_another_designs_plan_does_not_stage_the_span() {
    let db = db();
    let mine = create(&db, "Mine.");
    let s = span(&db, &mine, "Mine.", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    let other = create(&db, "Theirs.");
    let theirs = new_plan(&db, &other, &["x"]).unwrap();
    let (span_id, step) = (step_id(&db, &s), step_id(&db, &theirs.steps[0].uid));
    db.write_txn("t", move |c, m| {
        edge::link(c, m, span_id, step, EdgeType::Stages, None)
    })
    .unwrap();
    let v = view_of(&db, &mine, &s);
    assert_eq!(v.state, SpanState::Approved);
    assert!(v.steps.is_empty(), "{v:?}");
}

// ---- nesting and split (operator feedback, 2026-10-11) -----------------------------------------

fn create_in(db: &Db, repo: &str, title: &str, body: &str) -> String {
    let (repo, title, body) = (repo.to_owned(), title.to_owned(), body.to_owned());
    db.write_txn("t", move |c, m| {
        super::create(
            c,
            m,
            &repo,
            &title,
            &body,
            &crate::design::Author::operator(),
        )
    })
    .unwrap()
    .uid
}

fn nest_under(db: &Db, uid: &str, under: &str) -> Result<DesignRow> {
    let (uid, under) = (uid.to_owned(), under.to_owned());
    db.write_txn("t", move |c, m| {
        tree::nest(c, m, &uid, &under, &crate::design::Author::operator())
    })
}

fn split_at(db: &Db, uid: &str, base: &str, level: usize) -> Result<tree::Split> {
    let (uid, base) = (uid.to_owned(), base.to_owned());
    db.write_txn("t", move |c, m| {
        tree::split(c, m, &uid, &base, level, &crate::design::Author::operator())
    })
}

fn listed(db: &Db) -> Vec<DesignRow> {
    db.read(|c| list(c, None, false)).unwrap()
}

/// The export's body: everything after its one header line.
fn tree_export_body(db: &Db, uid: &str) -> String {
    let uid = uid.to_owned();
    let text = db.read(move |c| export::export(c, &uid)).unwrap().text;
    text.split_once('\n')
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default()
}

const SPLIT_BODY: &str = "# Title\n\nIntro.\n\n## Alpha\n\nAlpha text.\n\n## Beta\n\nBeta text.\n";

#[test]
fn a_split_moves_each_section_into_a_child_and_carries_approvals_and_stages() {
    let db = db();
    let uid = create(&db, SPLIT_BODY);
    let intro = span(&db, &uid, "Intro.", Reviewer::Operator).unwrap();
    approve_as(&db, &intro, Approver::Operator).unwrap();
    let alpha = span(&db, &uid, "## Alpha\n\nAlpha text.", Reviewer::Operator).unwrap();
    approve_as(&db, &alpha, Approver::Operator).unwrap();
    let beta = span(&db, &uid, "## Beta\n\nBeta text.", Reviewer::Claude).unwrap();
    let plan = new_plan(&db, &uid, &["build"]).unwrap();
    let step = plan.steps[0].uid.clone();
    stage_into(&db, &alpha, &step).unwrap();
    let t = task_under(&db, step_id(&db, &step), "task:alpha");
    db.write_txn("t", move |c, m| task::set_status(c, m, t, TaskStatus::Done))
        .unwrap();
    assert_eq!(view_of(&db, &uid, &alpha).state, SpanState::Implemented);
    let body_before = tree_export_body(&db, &uid);

    let split = split_at(&db, &uid, &token(&db, &uid), 2).unwrap();
    assert_eq!(
        split
            .children
            .iter()
            .map(|c| c.title.as_str())
            .collect::<Vec<_>>(),
        ["Alpha", "Beta"]
    );
    assert_eq!((split.moved, split.carried), (2, 1));
    assert_eq!(text(&db, &uid), "# Title\n\nIntro.\n\n");
    let (a, b) = (&split.children[0].uid, &split.children[1].uid);
    assert_eq!(text(&db, a), "## Alpha\n\nAlpha text.");
    assert_eq!(text(&db, b), "## Beta\n\nBeta text.");
    // The approval and the plan step came along: still IMPLEMENTED, now in the child.
    let v = view_of(&db, a, &alpha);
    assert_eq!(v.state, SpanState::Implemented);
    assert_eq!(v.steps, vec![step.clone()]);
    assert_eq!(v.approved_by.as_deref(), Some("operator"));
    assert_eq!(design_of_span(&db, &alpha), *a);
    // An unapproved span moves, as PROPOSED, keeping its reviewer.
    let vb = view_of(&db, b, &beta);
    assert_eq!(
        (vb.state, vb.reviewer),
        (SpanState::Proposed, Reviewer::Claude)
    );
    // The parent keeps what was not in a section.
    assert_eq!(view_of(&db, &uid, &intro).state, SpanState::Approved);
    // The listing nests the children; the parent's export is the text it was before the split.
    let rows = listed(&db);
    let parent_of = |u: &str| {
        rows.iter()
            .find(|r| r.uid == u)
            .and_then(|r| r.parent.clone())
    };
    assert_eq!(parent_of(a).as_deref(), Some(uid.as_str()));
    assert_eq!(parent_of(&uid), None);
    assert_eq!(tree_export_body(&db, &uid), body_before);
}

#[test]
fn a_split_never_cuts_a_span_and_splits_only_the_version_read() {
    let db = db();
    let uid = create(&db, SPLIT_BODY);
    let stale = token(&db, &uid);
    let across = span(&db, &uid, "Intro.\n\n## Alpha", Reviewer::Operator).unwrap();
    let err = split_at(&db, &uid, &stale, 2).unwrap_err();
    assert!(
        err.to_string()
            .contains("changed after the version you read"),
        "{err}"
    );
    let err = split_at(&db, &uid, &token(&db, &uid), 2).unwrap_err();
    assert!(err.to_string().contains(&across), "{err}");
    assert!(err.to_string().contains("never cuts a span"), "{err}");
    let err = split_at(&db, &uid, &token(&db, &uid), 4).unwrap_err();
    assert!(err.to_string().contains("no level-4 heading"), "{err}");
    assert_eq!(
        text(&db, &uid),
        SPLIT_BODY,
        "a refused split writes nothing"
    );
    assert_eq!(listed(&db).len(), 1);
}

#[test]
fn headings_inside_a_code_fence_are_not_split_at() {
    let db = db();
    let uid = create(
        &db,
        "# T\n\n```\n## not a heading\n```\n\n## Real\n\nText.\n",
    );
    let s = split_at(&db, &uid, &token(&db, &uid), 2).unwrap();
    assert_eq!(s.children.len(), 1);
    assert_eq!(s.children[0].title, "Real");
    assert!(text(&db, &uid).contains("## not a heading"));
}

/// `jkb undo` refuses a split by name and moves nothing: undone text is new text to the CRDT, so
/// the moved spans could not be put back on the words they covered.
#[test]
fn undo_refuses_a_split_by_name_and_moves_nothing() {
    let db = db();
    let uid = create(&db, SPLIT_BODY);
    let alpha = span(&db, &uid, "## Alpha\n\nAlpha text.", Reviewer::Operator).unwrap();
    approve_as(&db, &alpha, Approver::Operator).unwrap();
    let s = split_at(&db, &uid, &token(&db, &uid), 2).unwrap();
    let err = db.write_txn("t", crate::undo::undo_last).unwrap_err();
    assert!(err.to_string().contains("a split is not undone"), "{err}");
    assert_eq!(listed(&db).len(), 3);
    assert_eq!(text(&db, &uid), "# Title\n\nIntro.\n\n");
    assert_eq!(
        view_of(&db, &s.children[0].uid, &alpha).state,
        SpanState::Approved
    );
}

#[test]
fn a_design_nests_only_under_a_design_of_its_repo_and_never_under_itself() {
    let db = db();
    let a = create_in(&db, "jkb", "A", "a");
    let b = create_in(&db, "jkb", "B", "b");
    let other = create_in(&db, "zed", "Z", "z");
    assert_eq!(
        nest_under(&db, &b, &a).unwrap().parent.as_deref(),
        Some(a.as_str())
    );
    assert!(nest_under(&db, &b, &other)
        .unwrap_err()
        .to_string()
        .contains("own repo"));
    assert!(nest_under(&db, &a, &b).is_err(), "a cycle is refused");
    assert!(nest_under(&db, &a, &a).is_err());
    // Nesting again under the same parent changes nothing.
    assert_eq!(
        nest_under(&db, &b, &a).unwrap().parent.as_deref(),
        Some(a.as_str())
    );
}

#[test]
fn a_child_stages_into_its_roots_plans_and_never_into_another_tree() {
    let db = db();
    let root = create_in(&db, "jkb", "Root", "root");
    let child = create_in(&db, "jkb", "Child", "child words");
    let stranger = create_in(&db, "jkb", "Stranger", "s");
    nest_under(&db, &child, &root).unwrap();
    let sp = span(&db, &child, "child words", Reviewer::Operator).unwrap();
    approve_as(&db, &sp, Approver::Operator).unwrap();
    let ours = new_plan(&db, &root, &["build"]).unwrap().steps[0]
        .uid
        .clone();
    let theirs = new_plan(&db, &stranger, &["build"]).unwrap().steps[0]
        .uid
        .clone();
    let err = stage_into(&db, &sp, &theirs).unwrap_err();
    assert!(
        err.to_string().contains("another design's milestone"),
        "{err}"
    );
    assert_eq!(
        stage_into(&db, &sp, &ours).unwrap().state,
        SpanState::Staged
    );
}

#[test]
fn undoing_a_nest_puts_the_design_back_at_the_top() {
    let db = db();
    let a = create_in(&db, "jkb", "A", "a");
    let b = create_in(&db, "jkb", "B", "b");
    nest_under(&db, &b, &a).unwrap();
    undo_last(&db);
    let rows = listed(&db);
    assert_eq!(rows.iter().find(|r| r.uid == b).unwrap().parent, None);
}

fn last_txn(db: &Db) -> i64 {
    db.read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
        .unwrap()
}

/// A split keeps the export only when its sections are the design's tail; text after them (a
/// higher heading) or existing children would come out reordered, so both are refused.
#[test]
fn a_split_is_refused_where_the_export_would_come_out_reordered() {
    let db = db();
    let body = "## X\n\nx intro\n\n### X1\n\nx1\n\n## Y\n\ny intro\n\n### Y1\n\ny1\n";
    let uid = create(&db, body);
    let err = split_at(&db, &uid, &token(&db, &uid), 3).unwrap_err();
    assert!(
        err.to_string().contains("text after a level-3 section"),
        "{err}"
    );
    let parent = create_in(&db, "jkb", "P", SPLIT_BODY);
    let kid = create_in(&db, "jkb", "K", "k");
    nest_under(&db, &kid, &parent).unwrap();
    let err = split_at(&db, &parent, &token(&db, &parent), 2).unwrap_err();
    assert!(
        err.to_string().contains("already has child designs"),
        "{err}"
    );
    assert_eq!(text(&db, &uid), body);
}

#[test]
fn a_nest_never_strands_a_staged_span_or_exports_a_design_twice() {
    let db = db();
    let uid = create(&db, SPLIT_BODY);
    let alpha = span(&db, &uid, "## Alpha\n\nAlpha text.", Reviewer::Operator).unwrap();
    approve_as(&db, &alpha, Approver::Operator).unwrap();
    let step = new_plan(&db, &uid, &["build"]).unwrap().steps[0]
        .uid
        .clone();
    stage_into(&db, &alpha, &step).unwrap();
    let s = split_at(&db, &uid, &token(&db, &uid), 2).unwrap();
    let other = create_in(&db, "jkb", "Other", "o");
    let err = nest_under(&db, &s.children[0].uid, &other).unwrap_err();
    assert!(err.to_string().contains(&alpha), "{err}");
    let targeted = create_in(&db, "jkb", "T", "t");
    let t = targeted.clone();
    db.write_txn("t", move |c, m| {
        export::set_doc_target(c, m, &t, "docs/t.md")
    })
    .unwrap();
    let err = nest_under(&db, &targeted, &other).unwrap_err();
    assert!(err.to_string().contains("doc target of its own"), "{err}");
}

/// An approval made before a split is not undone over it. Undoing it used to write the span's
/// pre-split `metadata` (its old `metadata.design` included) over the split's, so the span named a
/// design that no longer held it. The split is a later write to the same column, so the approval's
/// undo waits for the split's — and a split is never undone, so the refusal stands and the span stays
/// approved in the design it now lives in.
#[test]
fn undoing_an_approval_made_before_a_split_waits_for_the_split() {
    let db = db();
    let uid = create(&db, SPLIT_BODY);
    let alpha = span(&db, &uid, "## Alpha\n\nAlpha text.", Reviewer::Operator).unwrap();
    approve_as(&db, &alpha, Approver::Operator).unwrap();
    let approved_in = last_txn(&db);
    let s = split_at(&db, &uid, &token(&db, &uid), 2).unwrap();
    let split_in = last_txn(&db);
    let err = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, approved_in))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(&format!("Undo transaction {split_in} first")),
        "{err}"
    );
    let child = &s.children[0].uid;
    assert_eq!(design_of_span(&db, &alpha), *child);
    assert_eq!(view_of(&db, child, &alpha).state, SpanState::Approved);
    assert!(
        db.write_txn("t", move |c, m| crate::undo::undo(c, m, split_in))
            .is_err(),
        "a split is not undone, so nothing clears the way for the approval's undo"
    );
}

#[test]
fn a_nested_design_sorts_after_every_existing_child() {
    let db = db();
    let pa = create_in(&db, "jkb", "P", "p");
    let qa = create_in(&db, "jkb", "Q", "q");
    let da = create_in(&db, "jkb", "D", "d");
    let ba = create_in(&db, "jkb", "B", "b");
    let ca = create_in(&db, "jkb", "C", "c");
    nest_under(&db, &ba, &pa).unwrap();
    nest_under(&db, &ca, &pa).unwrap();
    nest_under(&db, &ba, &qa).unwrap();
    nest_under(&db, &da, &pa).unwrap();
    let pid = {
        let pa = pa.clone();
        db.read(move |x| design_id(x, &pa)).unwrap()
    };
    let kids: Vec<String> = db
        .read(move |x| tree::children_of(x, pid))
        .unwrap()
        .into_iter()
        .map(|(_, u)| u)
        .collect();
    assert_eq!(kids, vec![ca, da]);
}

/// A design that brings its own plan along keeps its staged spans: the plan moves with it.
#[test]
fn a_design_nests_with_its_own_plan_and_its_spans_stay_staged() {
    let db = db();
    let parent = create_in(&db, "jkb", "P", "p");
    let b = create_in(&db, "jkb", "B", "b words");
    let sp = span(&db, &b, "b words", Reviewer::Operator).unwrap();
    approve_as(&db, &sp, Approver::Operator).unwrap();
    let step = new_plan(&db, &b, &["build"]).unwrap().steps[0].uid.clone();
    stage_into(&db, &sp, &step).unwrap();
    nest_under(&db, &b, &parent).unwrap();
    assert_eq!(view_of(&db, &b, &sp).state, SpanState::Staged);
}

/// A root's span staged into a plan of a child is stranded when that child leaves: refused.
#[test]
fn a_child_carrying_a_plan_its_root_stages_into_cannot_leave() {
    let db = db();
    let root = create_in(&db, "jkb", "R", "root words");
    let child = create_in(&db, "jkb", "C", "c");
    let other = create_in(&db, "jkb", "P", "p");
    nest_under(&db, &child, &root).unwrap();
    let sp = span(&db, &root, "root words", Reviewer::Operator).unwrap();
    approve_as(&db, &sp, Approver::Operator).unwrap();
    let step = new_plan(&db, &child, &["build"]).unwrap().steps[0]
        .uid
        .clone();
    stage_into(&db, &sp, &step).unwrap();
    let err = nest_under(&db, &child, &other).unwrap_err();
    assert!(err.to_string().contains(&sp), "{err}");
    assert_eq!(
        view_of(&db, &root, &sp).state,
        SpanState::Staged,
        "nothing moved"
    );
}

#[test]
fn a_nested_design_takes_no_doc_target_of_its_own() {
    let db = db();
    let root = create_in(&db, "jkb", "R", "r");
    let child = create_in(&db, "jkb", "C", "c");
    nest_under(&db, &child, &root).unwrap();
    let c = child.clone();
    let err = db
        .write_txn("t", move |x, m| {
            export::set_doc_target(x, m, &c, "docs/c.md")
        })
        .unwrap_err();
    assert!(err.to_string().contains("exported twice"), "{err}");
}

/// A span staged into two plans, one of which the move takes out of its tree, still reads STAGED
/// through the other — but the first plan would stop counting it, so the move is refused.
#[test]
fn a_move_that_takes_away_one_of_two_stagings_is_refused() {
    let db = db();
    let root = create_in(&db, "jkb", "R", "r");
    let child = create_in(&db, "jkb", "C", "c words");
    let other = create_in(&db, "jkb", "P", "p");
    nest_under(&db, &child, &root).unwrap();
    let sp = span(&db, &child, "c words", Reviewer::Operator).unwrap();
    approve_as(&db, &sp, Approver::Operator).unwrap();
    let in_root = new_plan(&db, &root, &["r"]).unwrap().steps[0].uid.clone();
    let in_child = new_plan(&db, &child, &["c"]).unwrap().steps[0].uid.clone();
    stage_into(&db, &sp, &in_root).unwrap();
    stage_into(&db, &sp, &in_child).unwrap();
    let err = nest_under(&db, &child, &other).unwrap_err();
    assert!(err.to_string().contains(&sp), "{err}");
    assert_eq!(view_of(&db, &child, &sp).steps.len(), 2, "nothing moved");
}

// ---- comment threads and approving a selection (operator feedback, 2026-10-11) -----------------

fn quote(find: &str) -> threads::Words {
    threads::Words::Quote {
        find: find.to_owned(),
        occurrence: None,
    }
}

fn start_thread(db: &Db, uid: &str, words: threads::Words, text: &str) -> Result<threads::Thread> {
    let (uid, base, text) = (uid.to_owned(), token(db, uid), text.to_owned());
    db.write_txn("t", move |c, m| {
        threads::start(c, m, &uid, &base, &words, "operator", &text)
    })
}

fn threads_of(db: &Db, uid: &str) -> Vec<threads::Thread> {
    let uid = uid.to_owned();
    db.read(move |c| threads::list(c, &uid)).unwrap()
}

#[test]
fn a_thread_follows_its_words_and_takes_replies_until_resolved() {
    let db = db();
    let uid = create(&db, "Intro.\n\nThe disputed claim.\n");
    let t = start_thread(&db, &uid, quote("disputed claim"), "Is this measured?").unwrap();
    assert_eq!(
        (t.quote.as_str(), t.status.as_str()),
        ("disputed claim", "open")
    );
    // Text written before it moves the anchor, not the words.
    edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        insert_after("Intro.", " More intro."),
    )
    .unwrap();
    let (tid, u) = (t.uid.clone(), uid.clone());
    db.write_txn("t", move |c, m| {
        threads::reply(c, m, &tid, "claude", "Yes, see the test.")
    })
    .unwrap();
    let ts = threads_of(&db, &u);
    assert_eq!(ts.len(), 1);
    assert_eq!(ts[0].quote, "disputed claim");
    assert_eq!(
        ts[0]
            .comments
            .iter()
            .map(|c| (c.by.as_str(), c.text.as_str()))
            .collect::<Vec<_>>(),
        [
            ("operator", "Is this measured?"),
            ("claude", "Yes, see the test.")
        ]
    );
    let tid = t.uid.clone();
    db.write_txn("t", move |c, m| threads::resolve(c, m, &tid, "operator"))
        .unwrap();
    let tid = t.uid.clone();
    let err = db
        .write_txn("t", move |c, m| {
            threads::reply(c, m, &tid, "claude", "late")
        })
        .unwrap_err();
    assert!(err.to_string().contains("resolved"), "{err}");
    // A thread is never a span: the text's states are untouched, and spans may cover its words.
    assert!(cat(&db, &uid).spans.is_empty());
    span(&db, &uid, "The disputed claim.", Reviewer::Operator).unwrap();
}

#[test]
fn a_thread_on_deleted_words_reads_detached_and_undo_takes_a_thread_back() {
    let db = db();
    let uid = create(&db, "Keep. Drop this. Keep.");
    let t = start_thread(
        &db,
        &uid,
        threads::Words::Range { start: 6, end: 16 },
        "why?",
    )
    .unwrap();
    assert_eq!(t.quote, "Drop this.");
    edit_at(&db, &uid, &token(&db, &uid), replace(" Drop this.", "")).unwrap();
    let ts = threads_of(&db, &uid);
    assert!(!ts[0].anchored);
    assert_eq!(ts[0].started_on, "Drop this.");
    let other = start_thread(&db, &uid, quote("Keep."), "x");
    assert!(
        other.is_err(),
        "an ambiguous quote is refused like an edit's"
    );
    let t2 = start_thread(
        &db,
        &uid,
        threads::Words::Range { start: 0, end: 5 },
        "fine",
    )
    .unwrap();
    assert_eq!(threads_of(&db, &uid).len(), 2);
    undo_last(&db);
    let left: Vec<String> = threads_of(&db, &uid).into_iter().map(|t| t.uid).collect();
    assert_eq!(left, vec![t.uid]);
    let _ = t2;
}

fn approve_sel(db: &Db, uid: &str, words: threads::Words, who: Approver) -> Result<SpanView> {
    let (uid, base) = (uid.to_owned(), token(db, uid));
    db.write_txn("t", move |c, m| {
        approve_selection(c, m, &uid, &base, &words, &who)
    })
}

#[test]
fn approving_a_selection_approves_its_span_or_makes_one_and_never_cuts_one() {
    let db = db();
    let uid = create(&db, "First words. Second words. Third words.");
    let s = span(&db, &uid, "Second words.", Reviewer::Operator).unwrap();
    let v = approve_sel(&db, &uid, quote("Second words."), Approver::Operator).unwrap();
    assert_eq!((v.uid.as_str(), v.state), (s.as_str(), SpanState::Approved));
    let made = approve_sel(&db, &uid, quote("First words."), Approver::Operator).unwrap();
    assert_eq!(
        (made.text.as_str(), made.state),
        ("First words.", SpanState::Approved)
    );
    assert_eq!(made.reviewer, Reviewer::Operator);
    let err = approve_sel(&db, &uid, quote("words. Third"), Approver::Operator).unwrap_err();
    assert!(err.to_string().contains("crosses the edge"), "{err}");
    let err = approve_sel(
        &db,
        &uid,
        quote("Third words."),
        Approver::Claude("c".into()),
    )
    .unwrap_err();
    assert!(err.to_string().contains("operator's"), "{err}");
    assert_eq!(cat(&db, &uid).spans.len(), 2, "a refusal makes no span");
}

/// Approving a selection read at an old version never approves words written inside it since.
#[test]
fn approving_a_selection_refuses_words_inserted_inside_it_since_it_was_read() {
    let db = db();
    let uid = create(&db, "alpha beta gamma");
    let read = token(&db, &uid);
    edit_at(&db, &uid, &token(&db, &uid), insert_after("beta", " EVIL")).unwrap();
    let (u, r) = (uid.clone(), read.clone());
    let err = db
        .write_txn("t", move |c, m| {
            approve_selection(c, m, &u, &r, &quote("beta gamma"), &Approver::Operator)
        })
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("changed after the version you read"),
        "{err}"
    );
    assert!(
        cat(&db, &uid).spans.is_empty(),
        "the refusal takes the span back"
    );
    // Selected at that old version, words nobody touched since are still approvable.
    let (u, r) = (uid.clone(), read);
    let v = db
        .write_txn("t", move |c, m| {
            approve_selection(c, m, &u, &r, &quote("alpha"), &Approver::Operator)
        })
        .unwrap();
    assert_eq!((v.text.as_str(), v.state), ("alpha", SpanState::Approved));
}

#[test]
fn a_split_is_refused_while_an_open_thread_sits_on_text_it_would_move() {
    let db = db();
    let uid = create(&db, SPLIT_BODY);
    let t = start_thread(&db, &uid, quote("Alpha text."), "why?").unwrap();
    let err = split_at(&db, &uid, &token(&db, &uid), 2).unwrap_err();
    assert!(err.to_string().contains(&t.uid), "{err}");
    let tid = t.uid.clone();
    db.write_txn("t", move |c, m| threads::resolve(c, m, &tid, "operator"))
        .unwrap();
    assert_eq!(
        split_at(&db, &uid, &token(&db, &uid), 2)
            .unwrap()
            .children
            .len(),
        2
    );
}

#[test]
fn undoing_a_reply_is_announced_on_the_designs_topic() {
    let db = db();
    let uid = create(&db, "Some words.");
    let t = start_thread(&db, &uid, quote("words"), "why?").unwrap();
    let tid = t.uid.clone();
    db.write_txn("t", move |c, m| {
        threads::reply(c, m, &tid, "claude", "because")
    })
    .unwrap();
    undo_last(&db);
    let name = topic(&uid);
    let msgs = db
        .read(move |c| crate::mq::tail(c, &name, 50, crate::mq::now_ms()))
        .unwrap();
    let last = msgs.last().unwrap();
    assert_eq!(
        (last.kind.as_str(), last.payload["what"].as_str()),
        ("thread", Some("undone"))
    );
    assert_eq!(
        threads_of(&db, &uid)[0].comments.len(),
        1,
        "the reply is gone"
    );
}

/// The review bar's counts: non-whitespace characters per span state, a demoted span counted whole
/// as PROPOSED, blank space between spans weighing nothing.
#[test]
fn state_counts_weigh_each_state_by_its_non_whitespace_characters() {
    let db = db();
    let uid = create(&db, "Alpha.\n\nBeta words.\n\nLoose");
    let a = span(&db, &uid, "Alpha.", Reviewer::Operator).unwrap();
    approve_as(&db, &a, Approver::Operator).unwrap();
    let b = span(&db, &uid, "Beta words.", Reviewer::Operator).unwrap();
    approve_as(&db, &b, Approver::Operator).unwrap();
    let c = cat(&db, &uid).state_counts();
    assert_eq!(
        (c.approved, c.proposed, c.staged, c.implemented),
        (16, 5, 0, 0)
    );
    // Editing Beta is a change: its added words count as PROPOSED, the rest of it stays approved.
    edit_at(&db, &uid, &token(&db, &uid), replace("words", "texts")).unwrap();
    let c = cat(&db, &uid).state_counts();
    assert_eq!((c.approved, c.proposed), (11, 10));
}

// ---- retire and restore ------------------------------------------------------------------------

fn retire_it(db: &Db, uid: &str) -> Result<Vec<DesignRow>> {
    let uid = uid.to_owned();
    db.write_txn("t", move |c, m| retire(c, m, &uid))
}

fn restore_it(db: &Db, uid: &str) -> Result<Vec<DesignRow>> {
    let uid = uid.to_owned();
    db.write_txn("t", move |c, m| restore(c, m, &uid))
}

fn retired_listed(db: &Db) -> Vec<String> {
    db.read(|c| list(c, None, true))
        .unwrap()
        .into_iter()
        .map(|d| d.uid)
        .collect()
}

fn live_listed(db: &Db) -> Vec<String> {
    listed(db).into_iter().map(|d| d.uid).collect()
}

fn retired_now(db: &Db, uid: &str) -> bool {
    let uid = uid.to_owned();
    db.read(move |c| is_retired(c, &uid)).unwrap()
}

/// A parent with a child and a grandchild, all of repo `jkb`.
fn three_deep(db: &Db) -> (String, String, String) {
    let parent = create_in(db, "jkb", "Parent", "Parent text.");
    let child = create_in(db, "jkb", "Child", "Child text.");
    let grandchild = create_in(db, "jkb", "Grandchild", "Grandchild text.");
    nest_under(db, &child, &parent).unwrap();
    nest_under(db, &grandchild, &child).unwrap();
    (parent, child, grandchild)
}

/// Retiring takes the design and everything nested under it out of the listing, and `list(.., true)`
/// lists exactly them; the text is still read, and `row` says it is retired.
#[test]
fn a_retired_tree_leaves_the_listing_and_is_listed_as_retired() {
    let db = db();
    let (parent, child, grandchild) = three_deep(&db);
    let other = create_in(&db, "jkb", "Other", "x");
    let touched = retire_it(&db, &parent).unwrap();
    assert_eq!(
        touched.iter().map(|d| d.uid.clone()).collect::<Vec<_>>(),
        vec![parent.clone(), child.clone(), grandchild.clone()]
    );
    assert!(touched.iter().all(|d| d.retired));
    assert_eq!(live_listed(&db), vec![other.clone()]);
    let mut retired = retired_listed(&db);
    retired.sort();
    let mut want = vec![parent.clone(), child.clone(), grandchild.clone()];
    want.sort();
    assert_eq!(retired, want);
    assert!(listed(&db).iter().all(|d| !d.retired));
    assert!(retired_now(&db, &child));
    assert!(!retired_now(&db, &other));
    // Nothing moved: the text reads, and the nesting is kept.
    assert_eq!(text(&db, &child), "Child text.");
    let p = parent.clone();
    let row_of_parent = db.read(move |c| row(c, &p)).unwrap();
    assert!(row_of_parent.retired);
    let c2 = child.clone();
    assert_eq!(
        db.read(move |c| row(c, &c2)).unwrap().parent.as_deref(),
        Some(parent.as_str())
    );
    // Retiring twice is refused, by name.
    let e = retire_it(&db, &parent).unwrap_err();
    assert!(e.to_string().contains("already retired"), "{e}");
}

/// One `jkb undo` brings the whole tree back: the retire is one transaction of column writes.
#[test]
fn undoing_a_retire_restores_the_whole_tree_in_one_step() {
    let db = db();
    let (parent, child, grandchild) = three_deep(&db);
    let before = live_listed(&db);
    retire_it(&db, &parent).unwrap();
    assert!(live_listed(&db).is_empty());
    assert_eq!(
        undo_last(&db),
        3,
        "one entry per design, all in one transaction"
    );
    assert_eq!(live_listed(&db), before);
    for uid in [&parent, &child, &grandchild] {
        assert!(!retired_now(&db, uid), "{uid}");
    }
    assert!(retired_listed(&db).is_empty());
}

/// A child retired on its own stays retired when its parent's later retire is undone: the parent's
/// retire never wrote it.
#[test]
fn a_child_retired_first_is_not_part_of_its_parents_retire() {
    let db = db();
    let (parent, child, grandchild) = three_deep(&db);
    retire_it(&db, &child).unwrap();
    assert_eq!(live_listed(&db), vec![parent.clone()]);
    retire_it(&db, &parent).unwrap();
    assert_eq!(undo_last(&db), 1);
    assert_eq!(live_listed(&db), vec![parent.clone()]);
    assert!(retired_now(&db, &child) && retired_now(&db, &grandchild));
}

/// Refused while any task under the tree is open — under a step, a one-off, or in a nested design's
/// plan — naming each; done and cancelled tasks do not hold it, and stay contained.
#[test]
fn retiring_is_refused_while_a_task_under_the_tree_is_open_and_names_it() {
    let db = db();
    let (parent, child, _) = three_deep(&db);
    let plan = new_plan(&db, &child, &["build"]).unwrap();
    let step = step_id(&db, &plan.steps[0].uid);
    let t1 = task_under(&db, step, "task:under-step");
    let one_off = {
        let parent_id = step_id(&db, &parent);
        task_under(&db, parent_id, "task:one-off")
    };
    let e = retire_it(&db, &parent).unwrap_err().to_string();
    assert!(e.contains("task:under-step"), "{e}");
    assert!(e.contains("task:one-off"), "{e}");
    assert!(e.contains("2 task(s)"), "{e}");
    assert!(!retired_now(&db, &parent), "a refusal writes nothing");
    // Retiring the child alone names only what is under it.
    let e = retire_it(&db, &child).unwrap_err().to_string();
    assert!(
        e.contains("task:under-step") && !e.contains("task:one-off"),
        "{e}"
    );

    set_status(&db, t1, TaskStatus::InProgress);
    assert!(retire_it(&db, &parent).is_err(), "in progress is open");
    set_status(&db, t1, TaskStatus::Done);
    set_status(&db, one_off, TaskStatus::Cancelled);
    retire_it(&db, &parent).unwrap();
    assert!(retired_now(&db, &child));
    // The finished tasks stay where they were.
    let still = db.read(move |c| containment::parent(c, t1)).unwrap();
    assert_eq!(still, Some(step));
}

/// A refusal past the first ten tasks says how many more there are rather than listing them all.
#[test]
fn a_refused_retire_names_ten_tasks_and_counts_the_rest() {
    let db = db();
    let uid = create(&db, "x");
    let id = step_id(&db, &uid);
    for n in 0..12 {
        task_under(&db, id, &format!("task:t{n:02}"));
    }
    let e = retire_it(&db, &uid).unwrap_err().to_string();
    assert!(e.contains("12 task(s)") && e.contains("and 2 more"), "{e}");
    assert!(e.contains("task:t09") && !e.contains("task:t10"), "{e}");
}

/// Restoring brings a retired design and its tree back; it is refused for a design that is not
/// retired, and for one under a retired parent — the parent first.
#[test]
fn restore_is_refused_under_a_retired_parent_and_brings_back_the_tree() {
    let db = db();
    let (parent, child, grandchild) = three_deep(&db);
    let e = restore_it(&db, &parent).unwrap_err();
    assert!(e.to_string().contains("not retired"), "{e}");
    retire_it(&db, &parent).unwrap();
    let e = restore_it(&db, &child).unwrap_err().to_string();
    assert!(e.contains(&parent) && e.contains("restore"), "{e}");
    assert!(retired_now(&db, &child), "a refusal writes nothing");
    let back = restore_it(&db, &parent).unwrap();
    assert_eq!(back.len(), 3);
    assert!(back.iter().all(|d| !d.retired));
    for uid in [&parent, &child, &grandchild] {
        assert!(!retired_now(&db, uid), "{uid}");
    }
    assert!(retired_listed(&db).is_empty());
    // A restore is undone like any write.
    undo_last(&db);
    assert!(retired_now(&db, &grandchild));
}

/// Nothing is put under a retired design: a design nested or split under it would list with a
/// parent no listing shows.
#[test]
fn nothing_is_nested_or_split_under_a_retired_design() {
    let db = db();
    let parent = create_in(&db, "jkb", "Parent", SPLIT_BODY);
    let loose = create_in(&db, "jkb", "Loose", "x");
    retire_it(&db, &parent).unwrap();
    let e = nest_under(&db, &loose, &parent).unwrap_err().to_string();
    assert!(e.contains("retired"), "{e}");
    let base = token(&db, &parent);
    let e = split_at(&db, &parent, &base, 2).unwrap_err().to_string();
    assert!(e.contains("retired"), "{e}");
    assert_eq!(live_listed(&db), vec![loose]);
}

/// `item::remove` refuses a design by kind — an empty one (which once slipped through, its guard
/// asking only about a document) and a retired one alike, `force` or not — and says to retire it.
#[test]
fn an_empty_or_retired_design_is_refused_by_item_remove_which_says_retire() {
    let db = db();
    let empty = create(&db, "");
    let retired = create(&db, "words");
    retire_it(&db, &retired).unwrap();
    for uid in [&empty, &retired] {
        for force in [false, true] {
            let u = uid.clone();
            let e = db
                .write_txn("t", move |c, m| {
                    let id = design_id(c, &u)?;
                    item::remove(c, m, id, force)
                })
                .unwrap_err()
                .to_string();
            assert!(e.contains(&format!("jkb design retire {uid}")), "{e}");
        }
        let u = uid.clone();
        assert!(db.read(move |c| design_id(c, &u)).is_ok(), "still there");
    }
}

/// A retired design leaves `export --all`'s listing, and a retired child leaves its parent's export.
#[test]
fn a_retired_design_leaves_every_export() {
    let db = db();
    let parent = create_in(&db, "jkb", "Parent", "Parent words.");
    let child = create_in(&db, "jkb", "Child", "Child words.");
    for (uid, quote) in [(&parent, "Parent words."), (&child, "Child words.")] {
        let s = span(&db, uid, quote, Reviewer::Operator).unwrap();
        approve_as(&db, &s, Approver::Operator).unwrap();
    }
    nest_under(&db, &child, &parent).unwrap();
    let alone = create_in(&db, "jkb", "Alone", "y");
    for (uid, path) in [(&parent, "docs/p.md"), (&alone, "docs/a.md")] {
        let (u, p) = (uid.clone(), path.to_owned());
        db.write_txn("t", move |c, m| export::set_doc_target(c, m, &u, &p))
            .unwrap();
    }
    assert!(tree_export_body(&db, &parent).contains("Child words."));
    retire_it(&db, &child).unwrap();
    let body = tree_export_body(&db, &parent);
    assert!(
        body.contains("Parent words.") && !body.contains("Child words."),
        "{body}"
    );
    let all = |db: &Db| -> Vec<String> {
        db.read(|c| export::exports(c, Some("jkb")))
            .unwrap()
            .into_iter()
            .map(|e| e.uid)
            .collect()
    };
    let mut both = vec![parent.clone(), alone.clone()];
    both.sort();
    let mut now = all(&db);
    now.sort();
    assert_eq!(now, both);
    retire_it(&db, &alone).unwrap();
    assert_eq!(all(&db), vec![parent]);
}

/// A design's resolution is written only by `retire` and `restore`: `jkb inv resolve` (and every
/// other caller of the generic setter) is refused both ways — it would retire with no open-task
/// check and no tree, or restore a child under a retired parent — and names the design verbs.
#[test]
fn inv_resolve_cannot_retire_or_restore_a_design() {
    let db = db();
    let (parent, child, _) = three_deep(&db);
    let resolve = |uid: &str, to: &str| {
        let (uid, to) = (uid.to_owned(), to.to_owned());
        db.write_txn("t", move |c, m| {
            crate::investigation::resolve_unit(c, m, &uid, &to)
        })
    };
    let e = resolve(&parent, "abandoned").unwrap_err().to_string();
    assert!(e.contains(&format!("jkb design retire {parent}")), "{e}");
    assert!(!retired_now(&db, &parent), "a refusal writes nothing");
    retire_it(&db, &parent).unwrap();
    let e = resolve(&child, "unresolved").unwrap_err().to_string();
    assert!(e.contains(&format!("jkb design restore {child}")), "{e}");
    assert!(retired_now(&db, &child));
    // The generic setter itself refuses, whoever calls it.
    let p = parent.clone();
    let e = db
        .write_txn("t", move |c, m| {
            let id = design_id(c, &p)?;
            item::set_resolution(c, m, id, jkb_types::Resolution::Success)
        })
        .unwrap_err();
    assert!(e.to_string().contains("is a design"), "{e}");
}

/// Restore makes the whole tree live: a child retired on its own before its parent comes back with
/// the parent too (only `jkb undo` of the parent's retire leaves it retired).
#[test]
fn restoring_a_parent_restores_a_child_retired_before_it() {
    let db = db();
    let (parent, child, grandchild) = three_deep(&db);
    retire_it(&db, &child).unwrap();
    retire_it(&db, &parent).unwrap();
    let back = restore_it(&db, &parent).unwrap();
    assert_eq!(back.len(), 3);
    for uid in [&parent, &child, &grandchild] {
        assert!(!retired_now(&db, uid), "{uid}");
    }
    assert!(retired_listed(&db).is_empty());
}

/// The export op refuses a retired design, by uid as well as by `--all`: rendering it or pointing it
/// at a file is not asked of it until it is restored.
#[test]
fn a_retired_design_is_refused_by_export_and_by_set_doc_target() {
    let db = db();
    let uid = create_in(&db, "jkb", "Gone", "x");
    retire_it(&db, &uid).unwrap();
    let u = uid.clone();
    let e = db
        .read(move |c| export::export(c, &u))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("retired") && e.contains("jkb design restore"),
        "{e}"
    );
    let u = uid.clone();
    let e = db
        .write_txn("t", move |c, m| {
            export::set_doc_target(c, m, &u, "docs/g.md")
        })
        .unwrap_err()
        .to_string();
    assert!(e.contains("retired"), "{e}");
    restore_it(&db, &uid).unwrap();
    let u = uid.clone();
    db.read(move |c| export::export(c, &u)).unwrap();
}

/// The uids `dsl` selects, sorted.
fn dsl_uids(db: &Db, dsl: &str) -> Vec<String> {
    let dsl = dsl.to_owned();
    let mut uids = db
        .read(move |c| {
            let ids = crate::query::parse(crate::in_tree_registry_ref(), &dsl)?.evaluate(c)?;
            ids.into_iter()
                .map(|id| Ok(item::get(c, id)?.unwrap().uid))
                .collect::<Result<Vec<_>>>()
        })
        .unwrap();
    uids.sort();
    uids
}

fn unplanned_uids(db: &Db) -> Vec<String> {
    let mut uids: Vec<String> = db
        .read(|c| plan::unplanned(c))
        .unwrap()
        .into_iter()
        .map(|t| t.uid)
        .collect();
    uids.sort();
    uids
}

/// A task homed only by namespace, with no parent.
fn loose_task(db: &Db, uid: &str, home: &str) -> ItemId {
    let (uid, home) = (uid.to_owned(), home.to_owned());
    db.write_txn("t", move |c, m| {
        let mut t = task::NewTask::new(uid, "loose", crate::task::Under::inbox_of("t"));
        t.home = home;
        // Whatever repo the home names is one the knowledge base knows.
        if let Some(repo) = crate::mount::repo_of_namespace(&t.home) {
            crate::ns::ensure(c, m, &format!("repos/{repo}"))?;
        }
        let id = task::create(c, m, &t)?;
        task::make_loose(c, m, id)?;
        Ok(id)
    })
    .unwrap()
}

/// Unplanned is "contained at no depth under any step", whatever the namespace: a task under a
/// step or under a step's subtask is planned; one under the plan itself (only a pre-guard build
/// wrote one), a design one-off, and a task homed only by an inbox, a backlog or a review are not;
/// a terminal task is never unplanned. `-is:unplanned` is the exact complement, and the core read
/// agrees with the DSL.
#[test]
fn unplanned_is_every_open_task_no_step_reaches() {
    let db = db();
    let uid = create(&db, "x");
    let p = new_plan(&db, &uid, &["one"]).unwrap();
    let step = step_id(&db, &p.steps[0].uid);
    let under_step = task_under(&db, step, "task:step");
    let _under_subtask = task_under(&db, under_step, "task:sub");
    let _under_plan = task_under(&db, step_id(&db, &p.uid), "task:plan");
    let u = uid.clone();
    let design = db.read(move |c| design_id(c, &u)).unwrap();
    let _one_off = task_under(&db, design, "task:oneoff");
    loose_task(&db, "task:backlog", "tasks/repos/x/.backlog");
    loose_task(&db, "task:inbox", "tasks/repos/x/inbox");
    loose_task(&db, "task:finding", "repos/x/codereviews/r1/nit");
    let done = loose_task(&db, "task:done", "tasks/repos/x/.backlog");
    set_status(&db, done, TaskStatus::Done);
    let cancelled = loose_task(&db, "task:cancelled", "tasks/repos/x/.backlog");
    set_status(&db, cancelled, TaskStatus::Cancelled);

    let unplanned = [
        "task:backlog",
        "task:finding",
        "task:inbox",
        "task:oneoff",
        "task:plan",
    ];
    assert_eq!(dsl_uids(&db, "is:unplanned"), unplanned);
    assert_eq!(unplanned_uids(&db), unplanned);
    assert_eq!(
        dsl_uids(&db, "kind:task -is:unplanned"),
        ["task:cancelled", "task:done", "task:step", "task:sub"]
    );
    // The complement covers every item, the plan and its step included.
    let all = dsl_uids(&db, "");
    let mut both = dsl_uids(&db, "is:unplanned");
    both.extend(dsl_uids(&db, "-is:unplanned"));
    both.sort();
    assert_eq!(both, all);
    // It composes with scope, and with a bound term after it: the clause binds nothing, so the
    // tag's value is not shifted onto another placeholder.
    assert_eq!(
        dsl_uids(&db, "is:unplanned ns:tasks/repos/x/**"),
        ["task:backlog", "task:inbox"]
    );
    let backlog = step_id(&db, "task:backlog");
    db.write_txn("t", move |c, m| {
        crate::tag::apply(c, m, backlog, "size", "s")
    })
    .unwrap();
    assert_eq!(dsl_uids(&db, "is:unplanned tag:size=s"), ["task:backlog"]);
}

/// `archived` and unplanned read one walk: reopening a plan's only task brings the plan back and
/// leaves the task planned; closing it archives the plan, and the task is still not unplanned.
#[test]
fn archived_and_unplanned_agree_on_what_a_step_holds() {
    let db = db();
    let uid = create(&db, "x");
    let p = new_plan(&db, &uid, &["one"]).unwrap();
    let t = task_under(&db, step_id(&db, &p.steps[0].uid), "task:a");
    let sub = task_under(&db, t, "task:b");
    set_status(&db, sub, TaskStatus::Done);
    set_status(&db, t, TaskStatus::Done);
    assert!(plans_of(&db, &uid, true).plans[0].archived);
    assert!(unplanned_uids(&db).is_empty());
    set_status(&db, sub, TaskStatus::Open);
    assert!(!plans_of(&db, &uid, true).plans[0].archived, "reopened");
    assert!(unplanned_uids(&db).is_empty(), "and still planned");
}

#[test]
fn the_step_kind_literal_is_the_step_kind() {
    assert_eq!(STEP_KIND, step_kind!());
    assert_eq!(STEP_KIND, "plan_step");
}

/// `unplanned_first` reads a prefix of `unplanned`, in its order, and `unplanned_count` counts the
/// whole set without reading it: `kb.health` lists the page and reports the count, so the two must
/// agree with the full read for any cap, including one past the end and zero.
#[test]
fn unplanned_page_and_count_agree_with_the_full_read() {
    let db = db();
    for i in 0..5 {
        loose_task(&db, &format!("task:loose-{i}"), "tasks/repos/x/inbox");
    }
    let all: Vec<String> = db
        .read(|c| plan::unplanned(c))
        .unwrap()
        .into_iter()
        .map(|t| t.uid)
        .collect();
    assert_eq!(all.len(), 5);
    assert_eq!(db.read(|c| plan::unplanned_count(c)).unwrap(), 5);
    for cap in [0, 2, 5, 9] {
        let page: Vec<String> = db
            .read(move |c| plan::unplanned_first(c, Some(cap)))
            .unwrap()
            .into_iter()
            .map(|t| t.uid)
            .collect();
        assert_eq!(page, all[..cap.min(all.len())], "cap {cap}");
    }
    let uncapped: Vec<String> = db
        .read(|c| plan::unplanned_first(c, None))
        .unwrap()
        .into_iter()
        .map(|t| t.uid)
        .collect();
    assert_eq!(uncapped, all);
}

/// A span looked up by name: its design and its words now, its words in each named version of its
/// design (a token of another design, or no token at all, is left out), and its approval — so a
/// request to approve it can be shown as the words it would approve, flagged when they changed.
#[test]
fn a_span_looked_up_carries_its_words_now_and_in_each_version_named() {
    let db = db();
    let uid = create(&db, "Keep the parser strict. Never guess.");
    let other = create(&db, "Another design.");
    let s = span(&db, &uid, "Keep the parser strict.", Reviewer::Operator).unwrap();
    let read_at = token(&db, &uid);
    edit_at(&db, &uid, &read_at, replace("strict", "very strict")).unwrap();
    let foreign = token(&db, &other);

    let look = |versions: Vec<String>| {
        let s = s.clone();
        db.read(move |c| {
            let v: Vec<&str> = versions.iter().map(String::as_str).collect();
            lookup::span_lookup(c, &s, &v)
        })
        .unwrap()
        .unwrap()
    };
    let l = look(vec![read_at.clone(), foreign, "not-a-token".into()]);
    assert_eq!(l.design, uid);
    assert_eq!(l.design_title, "Code Factory");
    assert_eq!(l.state, "PROPOSED");
    assert_eq!(l.text, "Keep the parser very strict.");
    assert_eq!(
        l.at.len(),
        1,
        "only the token of its own design: {:?}",
        l.at
    );
    assert_eq!(l.at[0].version, read_at);
    assert_eq!(l.at[0].text.as_deref(), Some("Keep the parser strict."));
    assert_eq!(l.approved_by, None);

    approve_as(&db, &s, Approver::Operator).unwrap();
    let l = look(Vec::new());
    assert_eq!(l.state, "APPROVED");
    assert_eq!(l.approved_by.as_deref(), Some("operator"));
    assert_eq!(
        l.approved_version.as_deref(),
        Some(token(&db, &uid).as_str())
    );

    // Not a span, or nothing at all: no lookup, and no error.
    let (u, missing) = (uid.clone(), "span:nope".to_owned());
    assert!(db
        .read(move |c| lookup::span_lookup(c, &u, &[]))
        .unwrap()
        .is_none());
    assert!(db
        .read(move |c| lookup::span_lookup(c, &missing, &[]))
        .unwrap()
        .is_none());
    let (u, s2) = (uid.clone(), s.clone());
    assert_eq!(
        db.read(move |c| lookup::design_title(c, &u))
            .unwrap()
            .as_deref(),
        Some("Code Factory")
    );
    assert_eq!(
        db.read(move |c| lookup::design_title(c, &s2)).unwrap(),
        None
    );
}

/// A split re-attests each carried approval to the words its span covers, so a span with a pending
/// change would carry the change approved unread: the split is refused, writing nothing, until the
/// change is approved or sent back.
#[test]
fn a_split_is_refused_while_a_moving_span_has_a_pending_change() {
    let db = db();
    let uid = create(&db, SPLIT_BODY);
    let alpha = span(&db, &uid, "## Alpha\n\nAlpha text.", Reviewer::Operator).unwrap();
    approve_as(&db, &alpha, Approver::Operator).unwrap();
    edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        replace("Alpha text.", "Alpha words."),
    )
    .unwrap();
    let before = rows(&db, &uid);
    let e = split_at(&db, &uid, &token(&db, &uid), 2).unwrap_err();
    assert!(e.to_string().contains("pending change"), "{e}");
    assert_eq!(rows(&db, &uid), before, "a refused split writes nothing");
    send_back_now(&db, &uid, &one_change(&db, &uid, &alpha)).unwrap();
    let split = split_at(&db, &uid, &token(&db, &uid), 2).unwrap();
    assert_eq!(split.carried, 1);
}

// ---- review round 1: one span per inserted run; a handle answers settled only when it is -------

/// `body` with an approved span over each of `parts` (which, joined, are `body`'s middle).
fn adjacent(db: &Db, head: &str, parts: &[&str], tail: &str) -> (String, Vec<String>) {
    let body = format!("{head}{}{tail}", parts.concat());
    let uid = create(db, &body);
    let spans: Vec<String> = parts
        .iter()
        .map(|p| span(db, &uid, p, Reviewer::Operator).unwrap())
        .collect();
    for s in &spans {
        approve_as(db, s, Approver::Operator).unwrap();
    }
    (uid, spans)
}

/// Replace `find` with `with` as a peer would, through `design.apply`.
fn peer_replace(db: &Db, uid: &str, find: &str, with: &str) -> Result<Written> {
    let now = text(db, uid);
    let at = u32::try_from(now.find(find).unwrap()).unwrap();
    let len = crdt::utf16_len(find).unwrap();
    let peer = peer_of(db, uid);
    let with = with.to_owned();
    let ((), u) = peer
        .change(|txn, body, _| {
            body.remove_range(txn, at, len);
            if !with.is_empty() {
                body.insert(txn, at, &with);
            }
            Ok(())
        })
        .unwrap();
    apply_bytes(db, uid, u.unwrap())
}

/// Every pending change's added text across the design, in text order.
fn all_added(db: &Db, uid: &str) -> String {
    cat(db, uid)
        .spans
        .iter()
        .flat_map(|v| v.changes.iter().map(|c| c.added.clone()))
        .collect()
}

/// Review round 1, must-fix 1: replacing text across two or three adjacent approved spans — all of
/// it or part of each — is written, never refused as an overlap: the replacement goes to exactly
/// one span, and the approved words all stay in the export. `jkb undo` is never refused either and
/// keeps the export. (Undoing a replacement that emptied more than one span puts their words back
/// as one run, which only one of them can hold — its tombstones must stay inside it — so that span
/// reads the run as a change and the others keep their pending removals.)
#[test]
fn a_replacement_across_adjacent_spans_is_written_and_goes_to_one_span() {
    let cases: [(&[&str], &str, &str); 6] = [
        (
            &["First one. ", "Second two."],
            "First one. Second two.",
            "Hello.",
        ),
        (&["First one. ", "Second two."], "one. Second", "X"),
        (&["First one. ", "Second two."], "First one. Second", "Y"),
        (
            &["A one. ", "B two. ", "C three."],
            "A one. B two. C three.",
            "All.",
        ),
        (&["A one. ", "B two. ", "C three."], "one. B two. C", "mid"),
        (&["A one. ", "B two. ", "C three."], "B two. ", ""),
    ];
    for (parts, find, with) in cases {
        for by_peer in [false, true] {
            let what = format!("{find:?} -> {with:?}, peer {by_peer}");
            let db = db();
            let (uid, _) = adjacent(&db, "Head. ", parts, " Tail.");
            let middle = parts.concat();
            let w = if by_peer {
                peer_replace(&db, &uid, find, with)
            } else {
                edit_at(&db, &uid, &token(&db, &uid), replace(find, with))
            }
            .unwrap_or_else(|e| panic!("{what}: refused: {e}"));
            assert!(w.demoted.is_empty(), "{what}: {w:?}");
            assert_eq!(approved(&db, &uid), middle, "{what}");
            assert_eq!(
                all_added(&db, &uid),
                with,
                "{what}: {:?}",
                cat(&db, &uid).spans
            );
            undo_last(&db);
            assert_eq!(text(&db, &uid), format!("Head. {middle} Tail."), "{what}");
            let views = cat(&db, &uid).spans;
            assert!(
                views
                    .iter()
                    .all(|v| !v.demoted && v.state == SpanState::Approved),
                "{what}: {views:?}"
            );
            assert_eq!(approved(&db, &uid), middle, "{what}");
        }
    }
}

/// An emptied neighbour beside a span whose first or last word is replaced: the write is never
/// refused, the replacement goes to one span — the one whose removed words it was written beside,
/// which, when the neighbour's removed words lie between, is the neighbour — the approved words all
/// stay in the export, and undo puts both back approved.
#[test]
fn an_emptied_neighbour_beside_a_replaced_edge_word_never_refuses_the_write() {
    for (parts, emptied, find, with) in [
        (["One. ", "Two three."], "One. ", "Two", "2"),
        (["Two three.", " Four."], " Four.", "three.", "3."),
    ] {
        for by_peer in [false, true] {
            let what = format!("{find:?}, peer {by_peer}");
            let db = db();
            let (uid, _) = adjacent(&db, "Head. ", &parts, " Tail.");
            edit_at(&db, &uid, &token(&db, &uid), replace(emptied, "")).unwrap();
            let w = if by_peer {
                peer_replace(&db, &uid, find, with)
            } else {
                edit_at(&db, &uid, &token(&db, &uid), replace(find, with))
            }
            .unwrap_or_else(|e| panic!("{what}: refused: {e}"));
            assert!(w.demoted.is_empty(), "{what}: {w:?}");
            assert_eq!(all_added(&db, &uid), with, "{what}");
            assert_eq!(approved(&db, &uid), parts.concat(), "{what}");
            undo_last(&db);
            undo_last(&db);
            let views = cat(&db, &uid).spans;
            assert!(
                views.iter().all(|v| v.changes.is_empty()),
                "{what}: {views:?}"
            );
            assert_eq!(approved(&db, &uid), parts.concat(), "{what}");
        }
    }
}

/// Review round 1, must-fix 2: a handle answers settled only when the change it named at the
/// version read is settled. Edited since — another first word, or other words under the same one —
/// it is refused as stale, by `approve_change` and `send_back` alike; a word that named no change
/// in the version read is refused too.
#[test]
fn a_handle_is_settled_only_when_its_change_is() {
    let db = db();
    let (uid, s) = approved_design(&db, "It must never write.");
    edit_at(
        &db,
        &uid,
        &token(&db, &uid),
        insert_after("never ", "really "),
    )
    .unwrap();
    let read = token(&db, &uid);
    let c = one_change(&db, &uid, &s);
    // Its first word replaced: the change sits where it was under another first word.
    edit_at(&db, &uid, &token(&db, &uid), replace("really ", "eally ")).unwrap();
    let e = approve_change_at(&db, &s, &c.word, &read, Approver::Operator).unwrap_err();
    assert!(e.to_string().contains("not the change"), "{e}");
    let (sp, word, base) = (s.clone(), c.word.clone(), read.clone());
    let e = db
        .write_txn("t", move |cn, m| {
            send_back(cn, m, &sp, &word, &base, &crate::design::Author::operator())
        })
        .unwrap_err();
    assert!(e.to_string().contains("not the change"), "{e}");
    // Other words under the same first word.
    let read = token(&db, &uid);
    let c = one_change(&db, &uid, &s);
    edit_at(&db, &uid, &token(&db, &uid), insert_after("eal", "LY")).unwrap();
    let e = approve_change_at(&db, &s, &c.word, &read, Approver::Operator).unwrap_err();
    assert!(e.to_string().contains("not the change"), "{e}");
    // A word that named no change.
    let e = approve_change_at(&db, &s, "1.1", &token(&db, &uid), Approver::Operator).unwrap_err();
    assert!(e.to_string().contains("names no pending change"), "{e}");
    let (sp, base) = (s.clone(), token(&db, &uid));
    let e = db
        .write_txn("t", move |cn, m| {
            send_back(cn, m, &sp, "1.1", &base, &crate::design::Author::operator())
        })
        .unwrap_err();
    assert!(e.to_string().contains("names no pending change"), "{e}");
    // Settled — approved — is answered so, from the version it was read at.
    let read = token(&db, &uid);
    let c = one_change(&db, &uid, &s);
    assert!(matches!(
        approve_change_at(&db, &s, &c.word, &read, Approver::Operator).unwrap(),
        Settled::Now(_)
    ));
    assert_eq!(
        approve_change_at(&db, &s, &c.word, &read, Approver::Operator).unwrap(),
        Settled::Already
    );
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// Review round 1: over **adjacent approved spans** covering the whole body, no edit, peer
    /// replacement or undo is refused, and the export stays the approved body — whichever span a
    /// replacement goes to, each run of it goes to one.
    #[test]
    fn edits_across_adjacent_spans_are_never_refused_and_keep_the_export(
        cut in 1usize..9,
        ops in proptest::collection::vec(op(), 1..10),
    ) {
        let body = "abcdefghij";
        let db = db();
        let (uid, _) = adjacent(&db, "", &[&body[..cut], &body[cut..]], "");
        let last_txn = |db: &Db| -> i64 {
            db.read(|c| Ok(c.query_row("SELECT MAX(txn_id) FROM changelog", [], |r| r.get(0))?))
                .unwrap()
        };
        let mut edits: Vec<i64> = Vec::new();
        for o in ops {
            let n = u32::try_from(text(&db, &uid).len()).unwrap();
            let change = |db: &Db, p: u32, k: u32, c: Option<char>| {
                let peer = peer_of(db, &uid);
                let ((), u) = peer
                    .change(|txn, body, _| {
                        if k > 0 {
                            body.remove_range(txn, p, k);
                        }
                        if let Some(c) = c {
                            body.insert(txn, p, &c.to_string());
                        }
                        Ok(())
                    })
                    .unwrap();
                u.map(|u| apply_bytes(db, &uid, u))
            };
            let wrote = match o {
                Op::Insert(p, c) => {
                    let p = u32::try_from(p).unwrap() % (n + 1);
                    change(&db, p, 0, Some(c))
                }
                Op::Delete(p, k) | Op::Replace(p, k, _) if n > 0 => {
                    let p = u32::try_from(p).unwrap() % n;
                    let k = u32::try_from(k).unwrap().min(n - p);
                    let c = if let Op::Replace(_, _, c) = o { Some(c) } else { None };
                    change(&db, p, k, c)
                }
                Op::Undo => {
                    if let Some(txn) = edits.pop() {
                        db.write_txn("t", move |c, m| crate::undo::undo(c, m, txn))
                            .map_err(|e| proptest::test_runner::TestCaseError::fail(e.to_string()))?;
                    }
                    None
                }
                _ => None,
            };
            if let Some(w) = wrote {
                proptest::prop_assert!(w.is_ok(), "refused: {:?}", w);
                edits.push(last_txn(&db));
            }
            // Each span's approved words in order — what the export writes, its separators aside.
            let words: String = cat(&db, &uid)
                .spans
                .iter()
                .flat_map(|v| v.pieces.iter().filter(|p| !p.added).map(|p| p.text.clone()))
                .collect();
            proptest::prop_assert_eq!(words, body);
        }
    }
}

// ---- history flag and word budget ---------------------------------------------------------------

/// A design of repo `jkb` whose whole `body` is approved.
fn approved_titled(db: &Db, title: &str, body: &str) -> String {
    let uid = create_in(db, "jkb", title, body);
    let s = span(db, &uid, body, Reviewer::Operator).unwrap();
    approve_as(db, &s, Approver::Operator).unwrap();
    uid
}

fn flag_history(db: &Db, uid: &str, history: bool) -> Result<i64> {
    let uid = uid.to_owned();
    db.write_txn("t", move |c, m| {
        export::set_history(c, m, &uid, history)?;
        Ok(m.txn_id)
    })
}

fn history_now(db: &Db, uid: &str) -> bool {
    let uid = uid.to_owned();
    db.read(move |c| export::is_history(c, &uid)).unwrap()
}

/// A parent with children Alpha, History (with a grandchild under it) and Beta, each approved.
fn tree_with_history(db: &Db) -> (String, String) {
    let parent = approved_titled(db, "P", "Parent text.");
    let alpha = approved_titled(db, "A", "Alpha text.");
    let history = approved_titled(db, "H", "History text.");
    let grand = approved_titled(db, "G", "Grand text.");
    let beta = approved_titled(db, "B", "Beta text.");
    nest_under(db, &alpha, &parent).unwrap();
    nest_under(db, &history, &parent).unwrap();
    nest_under(db, &grand, &history).unwrap();
    nest_under(db, &beta, &parent).unwrap();
    (parent, history)
}

/// A child flagged history leaves its parent's export with its whole subtree, and the rest keeps its
/// order; clearing the flag puts it back where it was.
#[test]
fn a_history_child_is_left_out_of_its_parents_export() {
    let db = db();
    let (parent, history) = tree_with_history(&db);
    let whole = "Parent text.\n\nAlpha text.\n\nHistory text.\n\nGrand text.\n\nBeta text.\n";
    assert_eq!(tree_export_body(&db, &parent), whole);
    flag_history(&db, &history, true).unwrap();
    assert!(history_now(&db, &history));
    assert_eq!(
        tree_export_body(&db, &parent),
        "Parent text.\n\nAlpha text.\n\nBeta text.\n"
    );
    // The listing says so, and its text is still the design's.
    let row = listed(&db).into_iter().find(|d| d.uid == history).unwrap();
    assert!(row.meta.history);
    assert_eq!(text(&db, &history), "History text.");
    // Flagging twice is a no-op, writing nothing.
    let before = changelog_rows(&db);
    flag_history(&db, &history, true).unwrap();
    assert_eq!(changelog_rows(&db), before);
    flag_history(&db, &history, false).unwrap();
    assert!(!history_now(&db, &history));
    assert_eq!(tree_export_body(&db, &parent), whole);
}

/// A history design is never exported: neither rendered for a file nor given one; and a design that
/// has a doc target cannot be flagged, since its file would stop being exported.
#[test]
fn a_history_design_is_refused_as_an_export_target() {
    let db = db();
    let uid = approved_titled(&db, "Old", "Old text.");
    flag_history(&db, &uid, true).unwrap();
    let u = uid.clone();
    let e = db
        .read(move |c| export::export(c, &u))
        .unwrap_err()
        .to_string();
    assert!(e.contains("history") && e.contains("--off"), "{e}");
    let e = set_target(&db, &uid, "docs/old.md")
        .unwrap_err()
        .to_string();
    assert!(e.contains("history"), "{e}");
    flag_history(&db, &uid, false).unwrap();
    set_target(&db, &uid, "docs/old.md").unwrap();
    let e = flag_history(&db, &uid, true).unwrap_err().to_string();
    assert!(e.contains("docs/old.md"), "{e}");
    assert!(!history_now(&db, &uid));
    // A retired design is refused too, as for a doc target.
    let gone = approved_titled(&db, "Gone", "Gone text.");
    retire_it(&db, &gone).unwrap();
    let e = flag_history(&db, &gone, true).unwrap_err().to_string();
    assert!(e.contains("retired"), "{e}");
}

/// Flagging and clearing are each undone alone, and the undo restores the export.
#[test]
fn flagging_history_is_undoable_and_undo_restores_the_export() {
    let db = db();
    let (parent, history) = tree_with_history(&db);
    let whole = tree_export_body(&db, &parent);
    let flagged = flag_history(&db, &history, true).unwrap();
    let lean = tree_export_body(&db, &parent);
    assert_ne!(lean, whole);
    undo_txn(&db, flagged).unwrap();
    assert!(!history_now(&db, &history));
    assert_eq!(tree_export_body(&db, &parent), whole);
    flag_history(&db, &history, true).unwrap();
    let cleared = flag_history(&db, &history, false).unwrap();
    assert_eq!(tree_export_body(&db, &parent), whole);
    undo_txn(&db, cleared).unwrap();
    assert!(history_now(&db, &history));
    assert_eq!(tree_export_body(&db, &parent), lean);
}

/// Undoing a design's creation would cascade a later history flag away with the item, so it is
/// refused (`DESIGN_OWNED`), naming the table.
#[test]
fn undoing_a_designs_creation_is_refused_once_a_history_row_was_written_since() {
    let db = db();
    let uid = create(&db, "body");
    let created = {
        let uid = uid.clone();
        db.read(move |c| {
            Ok(c.query_row(
                "SELECT u.txn_id FROM design_updates u JOIN items i ON i.id = u.design_id
                  WHERE i.uid = ?1 AND u.seq = 1",
                [uid],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };
    flag_history(&db, &uid, true).unwrap();
    let e = undo_txn(&db, created).unwrap_err().to_string();
    assert!(e.contains("design_history"), "{e}");
    assert!(history_now(&db, &uid));
}

fn words_of(n: usize) -> String {
    vec!["w"; n].join(" ")
}

/// Over the budget, a file's problem names its words, the budget and by how much.
#[test]
fn an_export_over_budget_fails_check_naming_its_words() {
    let at = export::EXPORT_WORD_BUDGET;
    assert_eq!(export::budget_problem("docs/x.md", &words_of(at)), None);
    let p = export::budget_problem("docs/x.md", &words_of(at + 1)).unwrap();
    assert!(
        p.contains(&format!("{} words, budget {at}, over by 1", at + 1)),
        "{p}"
    );
    assert_eq!(export::words("  a\tb\n\nc  "), 3);
}

/// A ratcheted file may shrink but never grow past its cap.
#[test]
fn a_ratcheted_file_may_shrink_but_not_grow() {
    for (path, cap) in export::BUDGET_RATCHET {
        assert!(
            *cap > export::EXPORT_WORD_BUDGET,
            "{path}: a cap under the budget is no ratchet"
        );
        assert_eq!(export::word_budget(path), *cap);
        assert_eq!(export::budget_problem(path, &words_of(*cap)), None);
        assert_eq!(export::budget_problem(path, &words_of(cap - 1)), None);
        let p = export::budget_problem(path, &words_of(cap + 1)).unwrap();
        assert!(p.contains("over by 1") && p.contains("ratchet"), "{p}");
    }
}

/// A ratchet entry for a file now under the budget is stale: the pass that consolidated the file
/// deletes it, so the budget holds the file again.
#[test]
fn a_ratchet_entry_for_a_file_under_budget_is_reported_stale() {
    let (path, _) = export::BUDGET_RATCHET[0];
    let p = export::budget_problem(path, &words_of(export::EXPORT_WORD_BUDGET)).unwrap();
    assert!(p.contains("stale") && p.contains("BUDGET_RATCHET"), "{p}");
    assert_eq!(
        export::budget_problem("docs/unratcheted.md", &words_of(10)),
        None
    );
}

/// `jkb undo` runs the extensions' follow-up writes in registry order: on one transaction that
/// approved a span and moved a task, design's announcement is written before work's record of the
/// status it restored. Observed by triggers on the two tables, so it is the order of the writes,
/// not of the participants in a list.
#[test]
fn undo_announces_a_span_before_it_records_a_restored_task_status() {
    let db = db();
    let uid = create(&db, "One two three.");
    let s = span(&db, &uid, "One two three.", Reviewer::Operator).unwrap();
    let task = db
        .write_txn("t", |c, m| {
            task::create(
                c,
                m,
                &task::NewTask::new("task:order", "T", task::Under::inbox_of("t")),
            )
        })
        .unwrap();
    let base = token(&db, &uid);
    let both = db
        .write_txn("t", move |c, m| {
            approve(c, m, &s, &base, &Approver::Operator)?;
            task::set_status(c, m, task, TaskStatus::InProgress)?;
            Ok(m.txn_id)
        })
        .unwrap();
    db.write_txn("t", |c, _| {
        c.execute_batch(
            "CREATE TEMP TABLE written (n INTEGER PRIMARY KEY AUTOINCREMENT, what TEXT NOT NULL);
             CREATE TEMP TRIGGER announced AFTER INSERT ON main.mq_messages
               BEGIN INSERT INTO written (what) VALUES ('announce'); END;
             CREATE TEMP TRIGGER restored AFTER INSERT ON main.task_transitions
               BEGIN INSERT INTO written (what) VALUES ('status'); END;",
        )?;
        Ok(())
    })
    .unwrap();

    db.write_txn("t", move |c, m| crate::undo::undo(c, m, both))
        .unwrap();

    let written: Vec<String> = db
        .read(|c| {
            Ok(c.prepare("SELECT what FROM written ORDER BY n")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .unwrap();
    let last_announce = written.iter().rposition(|w| w == "announce");
    let first_status = written.iter().position(|w| w == "status");
    assert!(
        matches!((last_announce, first_status), (Some(a), Some(s)) if a < s),
        "design's announcements were not all written before work's status restores: {written:?}"
    );
}

/// `SPAN_PROGRESS` absent (design alone): a span staged into a plan step reads Approved, never
/// Staged, and a retire refused for a namespace mapped into its plan goes through — both are
/// work's facts. With work, the span reads Staged and the retire is refused.
#[test]
fn without_work_a_staged_span_reads_approved_and_no_namespace_maps_into_a_design() {
    let db = db();
    let uid = create(&db, "Build the scaffold.");
    let sp = span(&db, &uid, "Build the scaffold.", Reviewer::Operator).unwrap();
    let made = new_plan(&db, &uid, &["scaffold"]).unwrap();
    approve_as(&db, &sp, Approver::Operator).unwrap();
    let step = made.steps[0].uid.clone();
    assert_eq!(
        stage_into(&db, &sp, &step).unwrap().state,
        SpanState::Staged
    );
    let (u, s) = (uid.clone(), sp.clone());
    let below = db
        .read(move |c| {
            let design_only = crate::Registry::new(&[&super::EXTENSION])?;
            Ok(spans(&crate::Conn::new(c, &design_only), &u)?
                .into_iter()
                .find(|v| v.uid == s)
                .map(|v| v.state))
        })
        .unwrap();
    assert_eq!(below, Some(SpanState::Approved));

    db.write_txn("t", move |c, m| {
        let id = crate::ns::ensure(c, m, "tasks/mapped")?;
        plan::map_namespace(c, m, "tasks/mapped", Some(&step)).map(|_| id)
    })
    .unwrap();
    let u = uid.clone();
    let e = db
        .write_txn("t", move |c, m| retire(c, m, &u))
        .unwrap_err()
        .to_string();
    assert!(e.contains("tasks/mapped"), "{e}");
    let u = uid.clone();
    db.write_txn("t", move |c, m| {
        let design_only =
            WriteMeta::for_test_with(m.txn_id, "t", crate::Registry::new(&[&super::EXTENSION])?);
        retire(c, &design_only, &u)
    })
    .unwrap();
}

// ---- the design list's review counts -----------------------------------------------------------

/// `review_counts` is `read(..).state_counts()` without the rest of `read`.
fn counts_agree(db: &Db, uid: &str) {
    let u = uid.to_owned();
    let cheap = db.read(move |c| review_counts(c, &u)).unwrap();
    assert_eq!(cheap, cat(db, uid).state_counts(), "{uid}");
}

/// The cheap counts agree with the full read's for a design with no spans.
#[test]
fn review_counts_agree_with_the_full_read_with_no_spans() {
    let db = db();
    let bare = create(&db, "Loose text only, no spans.");
    counts_agree(&db, &bare);
}

/// The cheap counts agree with the full read's over uncovered text, approved, staged, implemented,
/// a demoted span and a pending change of added and removed words.
#[test]
fn review_counts_agree_with_the_full_read_in_every_state() {
    let db = db();

    let uid = create(
        &db,
        "Alpha one. Beta two. Gamma three. Delta four. Epsilon five.",
    );
    let alpha = span(&db, &uid, "Alpha one.", Reviewer::Operator).unwrap();
    let beta = span(&db, &uid, "Beta two.", Reviewer::Operator).unwrap();
    let gamma = span(&db, &uid, "Gamma three.", Reviewer::Operator).unwrap();
    let delta = span(&db, &uid, "Delta four.", Reviewer::Operator).unwrap();
    for s in [&alpha, &beta, &gamma, &delta] {
        approve_as(&db, s, Approver::Operator).unwrap();
    }
    counts_agree(&db, &uid);
    let plan = new_plan(&db, &uid, &["stage", "build"]).unwrap();
    stage_into(&db, &beta, &plan.steps[0].uid).unwrap();
    stage_into(&db, &gamma, &plan.steps[1].uid).unwrap();
    let open = task_under(&db, step_id(&db, &plan.steps[0].uid), "task:open");
    let built = task_under(&db, step_id(&db, &plan.steps[1].uid), "task:built");
    set_status(&db, built, TaskStatus::Done);
    let _ = open;
    assert_eq!(view_of(&db, &uid, &gamma).state, SpanState::Implemented);
    counts_agree(&db, &uid);
    // Demoted: its anchors moved off its approved words, onto the uncovered "Epsilon".
    let written = reanchor(&db, &uid, &delta, 46, 53).unwrap();
    assert_eq!(written.demoted, vec![delta.clone()]);
    counts_agree(&db, &uid);
    // A pending change: removed and added words inside an approved span.
    edit_at(&db, &uid, &token(&db, &uid), replace("one", "uno")).unwrap();
    assert!(!changes_of(&db, &uid, &alpha).is_empty());
    counts_agree(&db, &uid);
}

/// The cheap counts agree with the full read's over a move between two approved spans, and an
/// approved span emptied (its pending removal).
#[test]
fn review_counts_agree_with_the_full_read_over_a_move_and_an_emptied_span() {
    let db = db();
    let moved = create(&db, "Alpha beta. Gamma delta.");
    let x = span(&db, &moved, "Alpha beta.", Reviewer::Operator).unwrap();
    let y = span(&db, &moved, "Gamma delta.", Reviewer::Operator).unwrap();
    approve_as(&db, &x, Approver::Operator).unwrap();
    approve_as(&db, &y, Approver::Operator).unwrap();
    let peer = peer_of(&db, &moved);
    let ((), u) = peer
        .change(|txn, body, _| {
            body.remove_range(txn, 5, 5);
            body.insert(txn, 12, " beta");
            Ok(())
        })
        .unwrap();
    apply_bytes(&db, &moved, u.unwrap()).unwrap();
    assert!(one_change(&db, &moved, &x).moved.is_some());
    counts_agree(&db, &moved);

    // An approved span emptied: its pending removal.
    let emptied = create(&db, "Keep. Drop this. End.");
    let s = span(&db, &emptied, "Drop this.", Reviewer::Operator).unwrap();
    approve_as(&db, &s, Approver::Operator).unwrap();
    edit_at(
        &db,
        &emptied,
        &token(&db, &emptied),
        replace("Drop this. ", ""),
    )
    .unwrap();
    assert_eq!(
        view_of(&db, &emptied, &s).start,
        view_of(&db, &emptied, &s).end
    );
    counts_agree(&db, &emptied);
}

/// `open_task_count` is `plan::list(.., false).open_tasks()` in one query: one-offs and their
/// subtasks, planned tasks and theirs, an archived plan, a cancelled task, and never a nested child
/// design's tasks.
#[test]
fn open_task_count_agrees_with_the_plan_listing() {
    let db = db();
    let parent = create_in(&db, "jkb", "Parent", "Parent text.");
    let child = create_in(&db, "jkb", "Child", "Child text.");
    nest_under(&db, &child, &parent).unwrap();
    let agree = |uid: &str| {
        let u = uid.to_owned();
        let (cheap, full) = db
            .read(move |c| {
                let id = design_id(c, &u)?;
                Ok((
                    plan::open_task_count(c, id)?,
                    plan::list(c, &u, false)?.open_tasks(),
                ))
            })
            .unwrap();
        assert_eq!(cheap, full, "{uid}");
        cheap
    };
    assert_eq!(agree(&parent), 0);

    let design = step_id(&db, &parent);
    let one_off = task_under(&db, design, "task:one-off");
    task_under(&db, one_off, "task:one-off-sub");
    let p = new_plan(&db, &parent, &["first", "second"]).unwrap();
    let first = task_under(&db, step_id(&db, &p.steps[0].uid), "task:first");
    task_under(&db, first, "task:first-sub");
    let gone = task_under(&db, step_id(&db, &p.steps[1].uid), "task:gone");
    set_status(&db, gone, TaskStatus::Cancelled);
    let done = task_under(&db, step_id(&db, &p.steps[1].uid), "task:done");
    set_status(&db, done, TaskStatus::Done);
    // An archived plan: every task under it terminal.
    let old = new_plan(&db, &parent, &["old"]).unwrap();
    let finished = task_under(&db, step_id(&db, &old.steps[0].uid), "task:finished");
    set_status(&db, finished, TaskStatus::Done);
    assert_eq!(
        plans_of(&db, &parent, false).hidden,
        1,
        "the old plan is archived"
    );
    // The nested child's tasks are its own.
    let cp = new_plan(&db, &child, &["child step"]).unwrap();
    task_under(&db, step_id(&db, &cp.steps[0].uid), "task:child-own");
    task_under(&db, step_id(&db, &child), "task:child-one-off");

    assert_eq!(
        agree(&parent),
        4,
        "one-off, its subtask, first, its subtask"
    );
    assert_eq!(agree(&child), 2);
}

/// The design list's review bars cost one document load per design and never the pending-change
/// derivation: the full `read` they once built per design loaded it three times over.
#[test]
fn review_counts_load_each_document_once_and_skip_the_pending_derivation() {
    let db = db();
    let uids: Vec<String> = (0..3)
        .map(|i| {
            let uid = create_in(&db, "jkb", &format!("D{i}"), "Some words. More words.");
            let s = span(&db, &uid, "Some words.", Reviewer::Operator).unwrap();
            approve_as(&db, &s, Approver::Operator).unwrap();
            new_plan(&db, &uid, &["build"]).unwrap();
            uid
        })
        .collect();
    let (cheap, full) = db
        .read(move |c| {
            cost::take();
            for uid in &uids {
                review_counts(c, uid)?;
                plan::open_task_count(c, design_id(c, uid)?)?;
            }
            let cheap = cost::take();
            for uid in &uids {
                read(c, uid)?;
                plan::list(c, uid, false)?;
            }
            Ok((cheap, cost::take()))
        })
        .unwrap();
    assert_eq!(cheap, (3, 0), "one load per design, no pending derivation");
    assert!(
        full.0 > 3 && full.1 >= 3,
        "the counters see the full read: {full:?}"
    );
}
