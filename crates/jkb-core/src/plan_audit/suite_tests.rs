//! The suite audit end to end: through a `Db`, its tracer, and the caller that ran the statement.

use std::panic::{catch_unwind, AssertUnwindSafe};

use super::{findings, suite::SUITE, Allowed, Rule};
use crate::Db;

/// The panic `f` raised, as text.
fn panic_of(f: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(f)).expect_err("it should have panicked");
    match payload.downcast::<String>() {
        Ok(s) => *s,
        Err(p) => p
            .downcast::<&str>()
            .map_or_else(|_| "<not text>".to_owned(), |s| (*s).to_owned()),
    }
}

/// A full scan of a large table fails the test that ran it, in the caller's thread, naming the
/// rule, the table and the statement, and never the value bound to it.
#[test]
fn a_full_scan_of_a_large_table_fails_the_test_that_ran_it() {
    const SQL: &str = "SELECT id FROM changelog WHERE actor = ?1";
    let db = Db::open_in_memory().unwrap();
    let message = panic_of(|| {
        let _ = db.read(|c| {
            Ok(c.prepare_cached(SQL)?
                .query_map(["secret-actor"], |r| r.get::<_, i64>(0))?
                .count())
        });
    });
    assert!(message.contains("Scan on changelog"), "{message}");
    assert!(message.contains("SCAN changelog"), "{message}");
    assert!(message.contains(SQL), "{message}");
    assert!(
        message.contains("plan_audit/suite.rs"),
        "the remedy: {message}"
    );
    assert!(!message.contains("secret-actor"), "{message}");
}

/// A scan through a covering index passes, and so does a full scan an any-op allowance names.
#[test]
fn a_covering_or_allowlisted_scan_passes() {
    let db = Db::open_in_memory().unwrap();
    // `idx_changelog_txn` covers `txn_id`: a scan of the index, not of the table's rows, and no
    // finding — this read does not panic.
    let (n, plan) = db
        .read(|c| {
            let sql = "SELECT txn_id FROM changelog ORDER BY txn_id";
            let n = c
                .prepare_cached(sql)?
                .query_map([], |r| r.get::<_, i64>(0))?
                .count();
            Ok((n, crate::tracer::plan_lines(c, sql).unwrap()))
        })
        .unwrap();
    assert_eq!(n, 0);
    assert!(
        plan.iter()
            .any(|l| l.starts_with("SCAN changelog USING COVERING INDEX")),
        "the statement is not the covering scan this test means: {plan:?}"
    );
    // The pure rules with a `"*"` entry: it excuses the finding in any op.
    let plans = [(
        "SELECT id FROM items WHERE claimant_id IS NOT NULL".to_owned(),
        vec!["SCAN items".to_owned()],
    )];
    let any = [Allowed {
        op: "*",
        fragment: "WHERE claimant_id IS NOT NULL",
        table: "items",
        rule: Rule::Scan,
        why: "a test",
    }];
    assert!(findings("task.show", &plans, &any).is_empty());
    assert!(findings("kb.read", &plans, &any).is_empty());
    assert_eq!(findings("kb.read", &plans, &[]).len(), 1);
    let other_table = [Allowed {
        table: "changelog",
        ..any[0]
    }];
    assert_eq!(findings("kb.read", &plans, &other_table).len(), 1);
}

/// Opening a fresh file database runs every migration before its connection's tracer is installed:
/// none of their statements is traced, so none is audited.
#[test]
fn migrations_are_not_audited() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    assert_eq!(db.tracer.statements_seen(), 0, "a migration was traced");
    db.read(|c| {
        Ok(
            c.query_row("SELECT count(*) FROM namespaces WHERE id = ?1", [1], |r| {
                r.get::<_, i64>(0)
            })?,
        )
    })
    .unwrap();
    assert!(db.tracer.statements_seen() > 0, "the counter is blind");
}

/// Each distinct text is planned once per process, however many times and on however many `Db`s
/// it runs.
#[test]
fn each_text_is_explained_once_per_process() {
    const SQL: &str = "SELECT count(*) FROM namespaces WHERE id = ?1 AND ?1 = 'explained-once'";
    for _ in 0..2 {
        let db = Db::open_in_memory().unwrap();
        for _ in 0..3 {
            db.read(|c| {
                Ok(c.prepare_cached(SQL)?
                    .query_row([1], |r| r.get::<_, i64>(0))?)
            })
            .unwrap();
        }
    }
    assert_eq!(super::times_explained(SQL), 1);
}

/// A finding is raised in the caller's thread: the connection's thread lives on, and serves the
/// next job.
#[test]
fn a_finding_in_the_writer_reaches_the_caller_not_the_thread() {
    const SQL: &str = "SELECT id FROM changelog WHERE actor = ?1 AND op = ?2";
    let db = Db::open_in_memory().unwrap();
    let message = panic_of(|| {
        let _ = db.write_txn("t", |c, _| {
            Ok(c.prepare_cached(SQL)?
                .query_map(["a", "b"], |r| r.get::<_, i64>(0))?
                .count())
        });
    });
    assert!(message.contains("Scan on changelog"), "{message}");
    let next = db
        .read(|c| Ok(c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?))
        .unwrap();
    assert_eq!(next, 1, "the connection still serves");
}

/// Every allowance names a statement some crate still runs, and says why.
#[test]
fn every_suite_allowance_is_live_and_reasoned() {
    let crates = crate::manifest_dir().join("..");
    let mut sources = Vec::new();
    let mut stack = vec![crates];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "target") {
                    stack.push(path);
                }
            } else if path.extension().is_some_and(|e| e == "rs")
                && !path.ends_with("plan_audit/suite.rs")
            {
                sources.push(std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    for a in SUITE {
        assert!(
            !a.why.trim().is_empty(),
            "the allowance for `{}` says no why",
            a.fragment
        );
        assert!(
            !a.fragment.trim().is_empty() && !a.fragment.contains('\n'),
            "an allowance's fragment is one non-empty line: `{}`",
            a.fragment
        );
        assert!(
            sources.iter().any(|s| s.contains(a.fragment)),
            "no crate's source holds `{}` any more: drop its allowance",
            a.fragment
        );
    }
}

/// Every crate that depends on jkb-core turns the plan audit on for its tests, so a statement only
/// its tests run is audited too.
#[test]
fn every_crate_that_tests_the_store_turns_the_audit_on() {
    let crates = crate::manifest_dir().join("..");
    let mut checked = 0;
    for entry in std::fs::read_dir(&crates).unwrap() {
        let manifest = entry.unwrap().path().join("Cargo.toml");
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        let deps = text
            .lines()
            .filter(|l| l.trim_start().starts_with("jkb-core ="))
            .count();
        if deps == 0 {
            continue;
        }
        checked += 1;
        let dev = text
            .split_once("[dev-dependencies]")
            .map_or("", |(_, rest)| rest.split("\n[").next().unwrap_or(""));
        assert!(
            dev.lines().any(|l| l.trim_start().starts_with("jkb-core =")
                && l.contains("features = [\"plan-audit\"]")),
            "{} depends on jkb-core but does not turn its plan audit on for its tests: add \
             `jkb-core = {{ path = \"../jkb-core\", features = [\"plan-audit\"] }}` under \
             [dev-dependencies]",
            manifest.display()
        );
    }
    assert!(checked >= 8, "the scan found {checked} dependent crates");
}
