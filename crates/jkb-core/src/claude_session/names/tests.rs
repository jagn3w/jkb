//! What a session is called: the operator's name, Claude's title and the first message, as the store
//! keeps them.

use super::{get, observe, one_line, rename, Names, MAX_NAME_CHARS};
use crate::claude_session::{started, Process, PRUNE_AFTER_MS};
use crate::Db;

const T0: i64 = 1_800_000_000_000;
const S: &str = "s1";

fn names(db: &Db, session: &'static str) -> Names {
    db.read(move |c| get(c, session)).unwrap()
}

fn see(db: &Db, first: Option<&'static str>, title: Option<&'static str>, now: i64) -> bool {
    db.write_txn("t", move |c, m| observe(c, m, S, first, title, now))
        .unwrap()
}

fn name(db: &Db, session: &'static str, n: &'static str) -> Option<String> {
    db.write_txn("t", move |c, m| rename(c, m, session, n, T0))
        .unwrap()
}

/// The first message is recorded once: a later message, however different, never replaces it — the
/// hook sends every prompt's first line, and only the first one names the session.
#[test]
fn the_first_message_is_recorded_once() {
    let db = Db::open_in_memory().unwrap();
    assert_eq!(names(&db, S), Names::default(), "no row: nothing known");
    assert!(see(&db, Some("\n\n  fix the lexer  \nthen more"), None, T0));
    assert!(!see(&db, Some("something else entirely"), None, T0 + 1));
    assert_eq!(
        names(&db, S).first_message.as_deref(),
        Some("fix the lexer")
    );
    // A title arriving later leaves it too.
    assert!(see(&db, Some("a third"), Some("Lexer fixes"), T0 + 2));
    let n = names(&db, S);
    assert_eq!(n.first_message.as_deref(), Some("fix the lexer"));
    assert_eq!(n.claude_title.as_deref(), Some("Lexer fixes"));
}

/// Claude's title is the newest one read (its own listing takes the newest record too); the same
/// title again writes nothing, and an event with no title keeps the one recorded.
#[test]
fn claudes_title_is_the_newest_and_the_same_one_writes_nothing() {
    let db = Db::open_in_memory().unwrap();
    assert!(see(&db, None, Some("First title"), T0));
    assert!(!see(&db, None, Some("First title"), T0 + 1), "unchanged");
    assert!(!see(&db, None, None, T0 + 2), "nothing to say");
    assert!(see(&db, None, Some("Renamed in Claude"), T0 + 3));
    assert!(!see(&db, None, Some("   "), T0 + 4), "blank is no title");
    assert_eq!(
        names(&db, S).claude_title.as_deref(),
        Some("Renamed in Claude")
    );
}

/// The operator's name is kept as one clean line, and an empty one clears it; the observed names are
/// untouched by a rename. A malformed session id is refused.
#[test]
fn a_rename_is_one_line_and_empty_clears_it() {
    let db = Db::open_in_memory().unwrap();
    see(&db, Some("hello"), Some("Title"), T0);
    assert_eq!(
        name(&db, S, " Parser\u{7} work \nsecond line"),
        Some("Parser work".into())
    );
    let n = names(&db, S);
    assert_eq!(n.operator.as_deref(), Some("Parser work"));
    assert_eq!(n.first_message.as_deref(), Some("hello"));
    assert_eq!(n.claude_title.as_deref(), Some("Title"));
    assert_eq!(name(&db, S, " \n "), None);
    assert_eq!(names(&db, S).operator, None);
    assert!(db
        .write_txn("t", |c, m| rename(c, m, "a/b", "x", T0))
        .is_err());
    assert!(db
        .write_txn("t", |c, m| observe(c, m, "", Some("x"), None, T0))
        .is_err());
}

/// What is only shown is cut, never refused.
#[test]
fn a_long_line_is_cut_to_fit() {
    let long = "é".repeat(MAX_NAME_CHARS + 50);
    let cut = one_line(&long).unwrap();
    assert_eq!(cut.chars().count(), MAX_NAME_CHARS);
    assert_eq!(one_line("\t\u{1b}[31m\n"), Some("[31m".into()));
    assert_eq!(one_line(""), None);
}

/// A start that prunes the registry's unseen sessions prunes their names with them — but never a
/// session the registry still holds, nor one named recently.
#[test]
fn names_are_pruned_with_their_session() {
    let db = Db::open_in_memory().unwrap();
    let start = |session: &'static str, now: i64| {
        db.write_txn("t", move |c, m| {
            started(
                c,
                m,
                &Process {
                    session,
                    pid: "1",
                    instance: "h",
                },
                "/w",
                "startup",
                now,
            )
        })
        .unwrap();
    };
    start("old", T0 - 1);
    start("kept", T0 + 10);
    for s in ["old", "kept", "unregistered-old"] {
        db.write_txn("t", move |c, m| rename(c, m, s, "n", T0 - 1))
            .unwrap();
    }
    db.write_txn("t", |c, m| rename(c, m, "unregistered-new", "n", T0 + 10))
        .unwrap();
    start("new", T0 + PRUNE_AFTER_MS);
    for (s, kept) in [
        ("old", false),
        ("unregistered-old", false),
        ("kept", true),
        ("unregistered-new", true),
    ] {
        assert_eq!(names(&db, s).operator.is_some(), kept, "{s}");
    }
}
