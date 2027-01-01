//! Pushing back on a change ([`super::pushback`]): *Request changes* leaves the text as written and
//! starts a thread on it in the same write; *Undo* writes the approved words back (or removes new
//! text) and starts the note's thread on what is left.

use super::pushback::{beside, request_changes, undo_change, Target, Undone, NO_NOTE};
use super::{
    add_span, approve, create, edit, read, threads, Approver, Change, DesignText, Edit, Reviewer,
    Settled,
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

fn approved_span(db: &Db, uid: &str, quote: &str) -> String {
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
                Reviewer::Operator,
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

fn changes(db: &Db, uid: &str) -> Vec<Change> {
    cat(db, uid)
        .spans
        .into_iter()
        .flat_map(|s| s.changes)
        .collect()
}

fn as_target(c: &Change) -> Target {
    Target::Change {
        span: c.span.clone(),
        word: c.word.clone(),
    }
}

fn request(
    db: &Db,
    uid: &str,
    base: &str,
    target: Option<Target>,
    note: Option<&str>,
) -> Result<Settled<Vec<String>>> {
    let (u, b, n) = (uid.to_owned(), base.to_owned(), note.map(str::to_owned));
    db.write_txn("t", move |c, m| {
        request_changes(c, m, &u, &b, target.as_ref(), n.as_deref(), "operator")
    })
}

fn undo(
    db: &Db,
    uid: &str,
    base: &str,
    target: Target,
    note: Option<&str>,
) -> Result<Settled<Undone>> {
    let (u, b, n) = (uid.to_owned(), base.to_owned(), note.map(str::to_owned));
    db.write_txn("t", move |c, m| {
        undo_change(
            c,
            m,
            &u,
            &b,
            &target,
            n.as_deref(),
            &crate::design::Author::operator(),
        )
    })
}

fn threads_of(db: &Db, uid: &str) -> Vec<threads::Thread> {
    let uid = uid.to_owned();
    db.read(move |c| threads::list(c, &uid)).unwrap()
}

/// `(start, end)` of `quote` in `text`, in UTF-16 units.
fn at(text: &str, quote: &str) -> (u32, u32) {
    let byte = text.find(quote).unwrap();
    let start = u32::try_from(text[..byte].encode_utf16().count()).unwrap();
    (
        start,
        start + u32::try_from(quote.encode_utf16().count()).unwrap(),
    )
}

#[test]
fn requesting_changes_leaves_the_text_pending_and_starts_a_thread_on_its_added_words() {
    let db = db();
    let uid = design(&db, "It writes via ops. It reads rows.");
    approved_span(&db, &uid, "It writes via ops. It reads rows.");
    replace(&db, &uid, "via ops", "via the daemon");
    let before = cat(&db, &uid);
    let [c] = changes(&db, &uid).try_into().unwrap();

    let Settled::Now(started) = request(
        &db,
        &uid,
        &before.version.token(),
        Some(as_target(&c)),
        Some("  Say which daemon.  "),
    )
    .unwrap() else {
        panic!("started nothing");
    };
    assert_eq!(started.len(), 1);
    // The text is exactly as written, and the change is still pending.
    assert_eq!(cat(&db, &uid).text, before.text);
    assert_eq!(changes(&db, &uid), vec![c.clone()]);
    let [t] = threads_of(&db, &uid).try_into().unwrap();
    assert_eq!(t.uid, started[0]);
    assert_eq!(t.quote, c.added);
    assert_eq!(t.comments[0].text, "Say which daemon.");
    assert_eq!(t.comments[0].by, "operator");
}

#[test]
fn a_removal_alone_gets_its_thread_beside_the_removed_words_and_no_note_says_so() {
    let db = db();
    let uid = design(&db, "It reads rows quickly. Done.");
    approved_span(&db, &uid, "It reads rows quickly. Done.");
    replace(&db, &uid, " quickly", "");
    let [c] = changes(&db, &uid).try_into().unwrap();
    assert_eq!(c.added, "");

    request(&db, &uid, &token(&db, &uid), Some(as_target(&c)), None).unwrap();
    let [t] = threads_of(&db, &uid).try_into().unwrap();
    assert_eq!(t.quote, "rows");
    assert_eq!(t.comments[0].text, NO_NOTE);
    assert_eq!(changes(&db, &uid).len(), 1);
}

#[test]
fn new_text_takes_a_request_for_changes_too_but_approved_text_is_not_new() {
    let db = db();
    let uid = design(&db, "Approved words.");
    approved_span(&db, &uid, "Approved words.");
    insert_after(&db, &uid, "Approved words.", "\n\nA fresh line.");
    let doc = cat(&db, &uid);
    let fresh = at(&doc.text, "A fresh line.");

    request(
        &db,
        &uid,
        &doc.version.token(),
        Some(Target::NewText {
            start: fresh.0,
            end: fresh.1,
        }),
        Some("Why?"),
    )
    .unwrap();
    assert_eq!(cat(&db, &uid).text, doc.text);
    let [t] = threads_of(&db, &uid).try_into().unwrap();
    assert_eq!(t.quote, "A fresh line.");

    let approved = at(&doc.text, "Approved");
    let e = request(
        &db,
        &uid,
        &doc.version.token(),
        Some(Target::NewText {
            start: approved.0,
            end: approved.1,
        }),
        None,
    )
    .unwrap_err();
    assert!(e.to_string().contains("not new text"), "{e}");
}

#[test]
fn requesting_changes_on_all_threads_every_change_read_in_one_write_or_none() {
    let db = db();
    let uid = design(&db, "Intro.\n\nThe app writes via ops.");
    approved_span(&db, &uid, "The app writes via ops.");
    replace(&db, &uid, "via ops", "via the daemon");
    let read = token(&db, &uid);
    // Edited after the read: the whole request is refused, and no thread is left behind.
    replace(&db, &uid, "the daemon", "jkb serve");
    let e = request(&db, &uid, &read, None, Some("all")).unwrap_err();
    // A typed refusal, worded by the change's words: a span is never named to the reviewer.
    assert!(matches!(e, crate::Error::Stale(_)), "{e:?}");
    assert!(!e.to_string().contains("span:"), "{e}");
    assert!(e.to_string().contains("\"via ops\" → "), "{e}");
    assert!(threads_of(&db, &uid).is_empty());

    let read = token(&db, &uid);
    let Settled::Now(started) = request(&db, &uid, &read, None, Some("Tighten these.")).unwrap()
    else {
        panic!("started nothing");
    };
    // "Intro." (new text) and the replacement.
    let quotes: Vec<String> = threads_of(&db, &uid).into_iter().map(|t| t.quote).collect();
    assert_eq!(started.len(), 2, "{quotes:?}");
    assert!(quotes.contains(&"Intro.".to_owned()), "{quotes:?}");
    assert!(quotes.contains(&"via jkb serve".to_owned()), "{quotes:?}");
    assert_eq!(changes(&db, &uid).len(), 1);
}

#[test]
fn undo_writes_the_approved_words_back_and_its_note_is_a_thread_on_them() {
    let db = db();
    let uid = design(&db, "It writes via ops. It reads rows.");
    approved_span(&db, &uid, "It writes via ops. It reads rows.");
    replace(&db, &uid, "via ops", "via the daemon");
    let [c] = changes(&db, &uid).try_into().unwrap();
    let read = token(&db, &uid);

    let Settled::Now(done) = undo(&db, &uid, &read, as_target(&c), Some("Keep ops.")).unwrap()
    else {
        panic!("undid nothing");
    };
    assert_eq!(cat(&db, &uid).text, "It writes via ops. It reads rows.");
    assert!(changes(&db, &uid).is_empty());
    let [t] = threads_of(&db, &uid).try_into().unwrap();
    assert_eq!(done.thread.as_deref(), Some(t.uid.as_str()));
    assert_eq!(t.quote, c.removed);
    assert_eq!(t.comments[0].text, "Keep ops.");
    // Settled: the same handle, read at the same version, answers so — and writes nothing.
    assert_eq!(
        undo(&db, &uid, &read, as_target(&c), None).unwrap(),
        Settled::Already
    );
}

#[test]
fn undoing_an_insertion_puts_its_note_beside_the_place_it_left() {
    let db = db();
    let uid = design(&db, "It reads rows. Done.");
    approved_span(&db, &uid, "It reads rows. Done.");
    replace(&db, &uid, "reads rows", "reads many rows");
    let [c] = changes(&db, &uid).try_into().unwrap();
    undo(&db, &uid, &token(&db, &uid), as_target(&c), Some("No.")).unwrap();
    assert_eq!(cat(&db, &uid).text, "It reads rows. Done.");
    let [t] = threads_of(&db, &uid).try_into().unwrap();
    assert!(!t.quote.is_empty() && "It reads rows. Done.".contains(&t.quote));
}

#[test]
fn undoing_new_text_removes_it_and_without_a_note_starts_no_thread() {
    let db = db();
    let uid = design(&db, "Approved words.");
    approved_span(&db, &uid, "Approved words.");
    insert_after(&db, &uid, "Approved words.", " Fresh tail.");
    let doc = cat(&db, &uid);
    let fresh = at(&doc.text, "Fresh tail.");
    let Settled::Now(done) = undo(
        &db,
        &uid,
        &doc.version.token(),
        Target::NewText {
            start: fresh.0,
            end: fresh.1,
        },
        None,
    )
    .unwrap() else {
        panic!("undid nothing");
    };
    assert_eq!(done.thread, None);
    assert_eq!(cat(&db, &uid).text, "Approved words. ");
    assert!(threads_of(&db, &uid).is_empty());

    // With a note, the thread is on the words before the place.
    insert_after(&db, &uid, "Approved words. ", "Again.");
    let doc = cat(&db, &uid);
    let again = at(&doc.text, "Again.");
    undo(
        &db,
        &uid,
        &doc.version.token(),
        Target::NewText {
            start: again.0,
            end: again.1,
        },
        Some("Not this."),
    )
    .unwrap();
    let [t] = threads_of(&db, &uid).try_into().unwrap();
    assert_eq!(t.quote, "words.");
}

#[test]
fn undo_refuses_to_remove_approved_words_as_new_text() {
    let db = db();
    let uid = design(&db, "Approved words.");
    approved_span(&db, &uid, "Approved words.");
    let doc = cat(&db, &uid);
    let e = undo(
        &db,
        &uid,
        &doc.version.token(),
        Target::NewText { start: 0, end: 8 },
        None,
    )
    .unwrap_err();
    assert!(e.to_string().contains("not new text"), "{e}");
    assert_eq!(cat(&db, &uid).text, doc.text);
}

#[test]
fn beside_is_the_word_before_a_place_or_at_the_start_the_word_after() {
    assert_eq!(beside("It reads rows.", 8).unwrap(), (3, 8));
    assert_eq!(beside("It reads  rows.", 10).unwrap(), (3, 8));
    assert_eq!(beside("  First words", 0).unwrap(), (2, 7));
    assert!(beside("   ", 1).is_err());
    // UTF-16: a crab before the place is one word of two units.
    assert_eq!(beside("a 🦀 b", 4).unwrap(), (2, 4));
}

/// The `new.…` handle's word of the one run of new text `cat` lists.
fn new_word(db: &Db, uid: &str) -> Target {
    let doc = cat(db, uid);
    let handles: Vec<String> = doc
        .unapproved
        .into_iter()
        .filter_map(|u| u.handle)
        .collect();
    let [handle] = &handles[..] else {
        panic!("one run of new text: {handles:?}");
    };
    Target::NewWord {
        word: handle.strip_prefix("new.").unwrap().to_owned(),
    }
}

#[test]
fn new_text_takes_a_request_for_changes_and_an_undo_by_its_handle() {
    let db = db();
    let uid = design(&db, "Approved words.");
    approved_span(&db, &uid, "Approved words.");
    insert_after(&db, &uid, "Approved words.", " Fresh tail.");
    let doc = cat(&db, &uid);
    let target = new_word(&db, &uid);

    request(
        &db,
        &uid,
        &doc.version.token(),
        Some(target.clone()),
        Some("Why?"),
    )
    .unwrap();
    assert_eq!(cat(&db, &uid).text, doc.text);
    let [t] = threads_of(&db, &uid).try_into().unwrap();
    assert_eq!(t.quote, "Fresh tail.");

    let read = token(&db, &uid);
    let Settled::Now(done) = undo(&db, &uid, &read, target.clone(), None).unwrap() else {
        panic!("undid nothing");
    };
    assert_eq!(done.thread, None);
    assert_eq!(cat(&db, &uid).text, "Approved words. ");
    // Undone: the same handle at the same read answers so, for either pushback.
    assert_eq!(
        undo(&db, &uid, &read, target.clone(), None).unwrap(),
        Settled::Already
    );
    assert_eq!(
        request(&db, &uid, &read, Some(target), None).unwrap(),
        Settled::Already
    );
}
