//! The title limit ([`super::MAX_TITLE_CHARS`]): held where a title is born (`task::create`) and where
//! an edit changes one (`item::edit_content`), never where a title already exists.

use proptest::prelude::*;

use super::{create, NewTask, TitleSource, Under, MAX_TITLE_CHARS, TITLE_REFUSAL};
use crate::item::{self, ContentEdit};
use crate::Db;
use jkb_types::ItemId;

fn add(db: &Db, spec: NewTask) -> crate::Result<ItemId> {
    db.write_txn("t", move |c, m| create(c, m, &spec))
}

fn spec(uid: &str, title: &str) -> NewTask {
    NewTask::new(uid, title, Under::inbox_of("t"))
}

fn content(db: &Db, id: ItemId) -> String {
    db.read(move |c| item::get_content(c, id))
        .unwrap()
        .unwrap_or_default()
}

/// How many items and changelog rows there are: a refused create must leave both as they were.
fn written(db: &Db) -> (i64, i64) {
    db.read(|c| {
        let items: i64 = c.query_row("SELECT count(*) FROM items", [], |r| r.get(0))?;
        let logged: i64 = c.query_row("SELECT count(*) FROM changelog", [], |r| r.get(0))?;
        Ok((items, logged))
    })
    .unwrap()
}

fn edit(db: &Db, id: ItemId, text: &str, append: bool) -> crate::Result<bool> {
    let text = text.to_owned();
    db.write_txn("t", move |c, m| {
        let e = if append {
            ContentEdit::Append(&text)
        } else {
            ContentEdit::Replace {
                text: &text,
                expected: None,
            }
        };
        item::edit_content(c, m, id, &e, None, &|_| None)
    })
}

#[test]
fn a_title_of_72_characters_is_created_and_73_is_refused_with_nothing_written() {
    let db = Db::open_in_memory().unwrap();
    add(&db, spec("task:ok", &"a".repeat(MAX_TITLE_CHARS))).unwrap();
    let before = written(&db);
    let e = add(&db, spec("task:long", &"a".repeat(MAX_TITLE_CHARS + 1))).unwrap_err();
    let msg = e.to_string();
    assert!(msg.contains("at most 72 characters (73 given)"), "{msg}");
    assert!(msg.contains(TITLE_REFUSAL), "{msg}");
    assert_eq!(
        written(&db),
        before,
        "the refused create left nothing behind"
    );
}

#[test]
fn the_limit_counts_characters_not_bytes() {
    let db = Db::open_in_memory().unwrap();
    add(&db, spec("task:e", &"é".repeat(MAX_TITLE_CHARS))).unwrap();
    add(&db, spec("task:cjk", &"漢".repeat(MAX_TITLE_CHARS))).unwrap();
    add(&db, spec("task:cjk2", &"漢".repeat(MAX_TITLE_CHARS + 1))).unwrap_err();
}

#[test]
fn a_body_is_stored_after_a_blank_line_and_the_title_stays_the_title() {
    let db = Db::open_in_memory().unwrap();
    let id = add(
        &db,
        NewTask {
            body: Some("the detail\nand more".to_owned()),
            ..spec("task:b", "the title")
        },
    )
    .unwrap();
    assert_eq!(content(&db, id), "the title\n\nthe detail\nand more");
    let meta = db.read(move |c| item::get(c, id)).unwrap().unwrap();
    assert_eq!(item::title_of(&meta), "the title");
}

#[test]
fn a_title_of_two_lines_with_a_body_is_refused() {
    let db = Db::open_in_memory().unwrap();
    let before = written(&db);
    let e = add(
        &db,
        NewTask {
            body: Some("b".to_owned()),
            ..spec("task:two", "one\ntwo")
        },
    )
    .unwrap_err();
    assert!(e.to_string().contains("one line"), "{e}");
    assert_eq!(written(&db), before);
}

#[test]
fn an_existing_title_is_not_judged_and_new_is_the_default() {
    let db = Db::open_in_memory().unwrap();
    let long = "x".repeat(300);
    let id = add(
        &db,
        NewTask {
            title_source: TitleSource::Existing,
            ..spec("task:file", &long)
        },
    )
    .unwrap();
    assert_eq!(content(&db, id), long);
    assert_eq!(spec("u", "t").title_source, TitleSource::New);
    assert_eq!(TitleSource::default(), TitleSource::New);
}

#[test]
fn an_edit_is_refused_only_when_it_changes_a_task_s_title_to_a_long_one() {
    let db = Db::open_in_memory().unwrap();
    let short = add(&db, spec("task:s", "short")).unwrap();
    let long = "y".repeat(300);
    let held = add(
        &db,
        NewTask {
            title_source: TitleSource::Existing,
            ..spec("task:l", &long)
        },
    )
    .unwrap();
    let over = "z".repeat(MAX_TITLE_CHARS + 1);
    let e = edit(&db, short, &over, false).unwrap_err();
    assert!(e.to_string().contains("at most 72 characters"), "{e}");
    assert_eq!(content(&db, short), "short", "nothing was written");
    // A replace that moves the long line below a short title is a new, short title: allowed.
    edit(&db, short, &format!("short\n\n{over}"), false).unwrap();
    // An append to a long title it already has.
    edit(&db, held, "more", true).unwrap();
    // A replace that keeps that title and changes only the body.
    let kept = format!("{long}\n\nnew body");
    edit(&db, held, &kept, false).unwrap();
    assert_eq!(content(&db, held), kept);
    // A note is no task: its first line is not a title.
    let note = db
        .write_txn("t", |c, m| {
            item::upsert(
                c,
                m,
                &item::NewItem {
                    uid: "note:n".to_owned(),
                    kind: "note".to_owned(),
                    content: Some("n".to_owned()),
                    content_hash: None,
                    mime: None,
                },
            )
        })
        .unwrap();
    edit(&db, note, &over, false).unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Whatever title a creator hands `NewTask::new`, no task is stored with a title over the limit:
    /// `create` refuses it, or stores one within it.
    #[test]
    fn no_new_task_is_stored_with_a_title_over_the_limit(title in "\\PC{0,100}(\n\\PC{0,20})?") {
        let db = Db::open_in_memory().unwrap();
        if let Ok(id) = add(&db, spec("task:p", &title)) {
            let stored = content(&db, id);
            prop_assert!(item::first_nonblank(&stored).chars().count() <= MAX_TITLE_CHARS);
        }
    }
}
