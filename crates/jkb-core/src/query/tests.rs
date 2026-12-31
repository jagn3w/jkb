//! The query engine's statement-level behaviour: what [`Query::evaluate`] runs, not only what it
//! answers (the answers are `tests/query.rs`'s).

use std::sync::{Arc, Mutex};

use rusqlite::trace::{TraceEvent, TraceEventCodes};
use rusqlite::Connection;

use super::{parse, Query, Scope};
use crate::task::{create, NewTask, Under};
use crate::WriteMeta;

/// A store holding a task in `books/2025` and one in `misc`, and an empty namespace `empty`.
fn store() -> Connection {
    let conn = crate::db::open_in_memory().unwrap();
    let meta = WriteMeta::for_test(1, "t");
    for (uid, home) in [("t:a", "books/2025"), ("t:b", "misc")] {
        let mut spec = NewTask::new(uid, uid, Under::inbox_of("t"));
        home.clone_into(&mut spec.home);
        create(&conn, &meta, &spec).unwrap();
    }
    crate::ns::ensure(&conn, &meta, "empty").unwrap();
    conn
}

/// `f`'s answer, and the text of every statement it ran on `conn`.
fn traced<T>(conn: &mut Connection, f: impl FnOnce(&Connection) -> T) -> (T, Vec<String>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    conn.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |e: TraceEvent<'_>| {
            if let TraceEvent::Stmt(_, sql) = e {
                sink.lock().unwrap().push(sql.to_owned());
            }
        }),
    )
    .unwrap();
    let out = f(conn);
    conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
        .unwrap();
    let seen = seen.lock().unwrap().clone();
    (out, seen)
}

fn query(dsl: &str) -> Query {
    parse(&crate::in_tree_registry().unwrap(), dsl).unwrap()
}

/// The scopes that resolve to no namespace: a missing path, a missing subtree, and a union of
/// both.
fn nowhere() -> [Scope; 3] {
    [
        Scope::Exact("gone".to_owned()),
        Scope::Subtree("gone".to_owned()),
        Scope::Union(vec![
            Scope::Exact("gone".to_owned()),
            Scope::Subtree("also/gone".to_owned()),
        ]),
    ]
}

/// The filters each scope is tried under: none, a column, a tag, the frontier, text, a limit.
const FILTERS: [&str; 6] = [
    "",
    "kind:task",
    "-tag:size=small",
    "is:ready",
    "\"word\"",
    "kind:task limit:1",
];

/// **A scope that resolves to no namespace runs no statement over items**: its query answers
/// nothing without reading `items` at all, whatever else it filters on. The only statements are
/// the scope's own namespace reads.
#[test]
fn a_scope_that_resolves_to_no_namespace_reads_no_items() {
    let mut conn = store();
    for scope in nowhere() {
        for dsl in FILTERS {
            let q = Query {
                scope: scope.clone(),
                ..query(dsl)
            };
            let (ids, ran) = traced(&mut conn, |c| q.evaluate(c).unwrap());
            assert!(ids.is_empty(), "{scope:?} {dsl:?}: {ids:?}");
            assert!(
                !ran.iter().any(|s| s.contains("FROM items")),
                "{scope:?} {dsl:?} ran a statement over items: {ran:#?}"
            );
        }
    }
}

/// **The early answer is the statement's**: a scope that resolves to no namespace answers what a
/// scope of one empty namespace answers through the statement (nothing), and a scope that resolves
/// to namespaces still runs it: a union with a missing part answers as its present part does.
#[test]
fn a_scope_that_resolves_to_no_namespace_answers_as_the_statement_does() {
    let mut conn = store();
    let books = Scope::Subtree("books".to_owned());
    for dsl in FILTERS {
        let base = query(dsl);
        let scoped = |scope: Scope| Query {
            scope,
            ..base.clone()
        };
        let (empty, ran) = traced(&mut conn, |c| {
            scoped(Scope::Exact("empty".to_owned()))
                .evaluate(c)
                .unwrap()
        });
        assert!(
            ran.iter().any(|s| s.contains("FROM items")),
            "{dsl:?}: the empty namespace's answer is the statement's: {ran:#?}"
        );
        for scope in nowhere() {
            assert_eq!(scoped(scope).evaluate(&conn).unwrap(), empty, "{dsl:?}");
        }
        let in_books = scoped(books.clone()).evaluate(&conn).unwrap();
        let union = scoped(Scope::Union(vec![
            Scope::Exact("gone".to_owned()),
            books.clone(),
        ]))
        .evaluate(&conn)
        .unwrap();
        assert_eq!(union, in_books, "{dsl:?}");
    }
    let found = Query {
        scope: books,
        ..query("kind:task")
    }
    .evaluate(&conn)
    .unwrap();
    assert_eq!(
        found.len(),
        1,
        "the union's pin needs a scope that finds a row"
    );
}

/// A query refused for what it asks is refused whatever its scope: the early answer comes after
/// every check.
#[test]
fn a_scope_that_resolves_to_no_namespace_still_refuses_a_bad_query() {
    let conn = store();
    let mut q = Query {
        scope: Scope::Exact("gone".to_owned()),
        ..Query::default()
    };
    q.tags = (0..=super::MAX_TAG_TERMS)
        .map(|n| super::TagPred {
            facet: "f".to_owned(),
            op: super::CmpOp::Eq,
            value: n.to_string(),
        })
        .collect();
    assert!(q.evaluate(&conn).is_err());
}
