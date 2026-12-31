//! The registry's rules: what a start, a sighting, an end and a sweep verdict do, and above all that
//! one process's end or death never ends a session another process still holds.

use super::{
    ended, gone, holders, list, seen, started, state, Ended, HolderRow, Process, SessionState,
    GONE, LIST_CAP, MAX_CWD_BYTES, PRUNE_AFTER_MS, SEEN_REFRESH_MS, UNKNOWN,
};
use crate::mq::QueueError;
use crate::{Db, Error};

const T0: i64 = 1_800_000_000_000;

fn p<'a>(session: &'a str, pid: &'a str, instance: &'a str) -> Process<'a> {
    Process {
        session,
        pid,
        instance,
    }
}

/// Owned copies, for a closure the writer thread runs.
fn own(p: &Process<'_>) -> (String, String, String) {
    (
        p.session.to_owned(),
        p.pid.to_owned(),
        p.instance.to_owned(),
    )
}

fn try_start(
    db: &Db,
    proc_: &Process<'_>,
    dir: &str,
    source: &str,
    now: i64,
) -> crate::Result<SessionState> {
    let (s, i, n) = own(proc_);
    let (dir, source) = (dir.to_owned(), source.to_owned());
    db.write_txn("t", move |c, m| {
        started(c, m, &p(&s, &i, &n), &dir, &source, now)
    })
}

fn start(db: &Db, proc_: &Process<'_>, source: &str, now: i64) -> SessionState {
    try_start(db, proc_, "/w/repo", source, now).unwrap()
}

fn see(db: &Db, proc_: &Process<'_>, now: i64) {
    let (s, i, n) = own(proc_);
    db.write_txn("t", move |c, m| {
        seen(c, m, &p(&s, &i, &n), "/w/seen", None, now)
    })
    .unwrap();
}

fn end(db: &Db, proc_: &Process<'_>, reason: &str, now: i64) -> Ended {
    let (s, i, n) = own(proc_);
    let reason = reason.to_owned();
    db.write_txn("t", move |c, m| ended(c, m, &p(&s, &i, &n), &reason, now))
        .unwrap()
}

fn prove_gone(db: &Db, proc_: &Process<'_>, now: i64) -> bool {
    let (s, i, n) = own(proc_);
    db.write_txn("t", move |c, m| gone(c, m, &p(&s, &i, &n), now))
        .unwrap()
}

fn st(db: &Db, session: &str) -> SessionState {
    let s = session.to_owned();
    db.read(move |c| state(c, &s)).unwrap()
}

fn rows(db: &Db, session: &str) -> Vec<HolderRow> {
    let s = session.to_owned();
    db.read(move |c| holders(c, &s)).unwrap()
}

fn one(db: &Db, session: &str) -> HolderRow {
    let mut r = rows(db, session);
    assert_eq!(r.len(), 1, "{r:?}");
    r.remove(0)
}

fn live(db: &Db) -> Vec<(String, String)> {
    db.read(|c| list(c, false, None))
        .unwrap()
        .rows
        .into_iter()
        .map(|r| (r.session, r.pid))
        .collect()
}

/// The measured lifecycle for one process: start, end, a second end keeping the first reason, and a
/// `--resume` bringing the session back to live.
#[test]
fn a_session_starts_ends_and_is_revived_by_a_resume() {
    let db = Db::open_in_memory().unwrap();
    let a = p("s1", "10", "h");
    assert_eq!(st(&db, "s1"), SessionState::Unknown);
    assert_eq!(
        start(&db, &a, "startup", T0),
        SessionState::Unknown,
        "state before"
    );
    assert_eq!(st(&db, "s1"), SessionState::Live);
    let r = one(&db, "s1");
    assert_eq!(
        (
            r.started_at,
            r.start_source.as_deref(),
            r.seen_at,
            r.cwd.as_str()
        ),
        (Some(T0), Some("startup"), T0, "/w/repo")
    );

    assert_eq!(end(&db, &a, "prompt_input_exit", T0 + 1), Ended::Recorded);
    assert_eq!(st(&db, "s1"), SessionState::Ended);
    assert_eq!(
        end(&db, &a, "other", T0 + 2),
        Ended::AlreadyEnded,
        "a second end keeps the first reason"
    );
    let r = one(&db, "s1");
    assert_eq!(
        (r.ended_at, r.end_reason.as_deref()),
        (Some(T0 + 1), Some("prompt_input_exit"))
    );

    assert_eq!(start(&db, &a, "resume", T0 + 3), SessionState::Ended);
    let r = one(&db, "s1");
    assert_eq!(
        (r.ended_at, r.end_reason, r.start_source.as_deref()),
        (None, None, Some("resume"))
    );
    assert_eq!(
        start(&db, &a, "compact", T0 + 4),
        SessionState::Live,
        "a compaction finds it live"
    );
}

/// **The race the per-process rows exist for.** Two processes hold one id — `claude --resume` in a
/// second terminal — and the end or proven death of either leaves the session live while the other
/// runs. Only when both have ended is the session ended.
#[test]
fn one_process_ending_leaves_a_session_another_still_holds() {
    let db = Db::open_in_memory().unwrap();
    let first = p("s1", "10", "h#b1");
    let second = p("s1", "20", "h#b1");
    start(&db, &first, "startup", T0);
    assert_eq!(start(&db, &second, "resume", T0 + 1), SessionState::Live);

    assert_eq!(end(&db, &second, "other", T0 + 2), Ended::Recorded);
    assert_eq!(st(&db, "s1"), SessionState::Live, "the first still runs it");
    assert!(
        !prove_gone(&db, &p("s1", "10", "h#b2"), T0 + 2),
        "the same pid in another boot is another process"
    );
    assert_eq!(st(&db, "s1"), SessionState::Live);

    assert!(prove_gone(&db, &first, T0 + 3));
    assert_eq!(st(&db, "s1"), SessionState::Ended);
    let reasons: Vec<Option<String>> = rows(&db, "s1").into_iter().map(|r| r.end_reason).collect();
    assert_eq!(reasons, [Some(GONE.to_owned()), Some("other".to_owned())]);
    assert!(
        !prove_gone(&db, &first, T0 + 4),
        "a row already ended is not ended again"
    );
    assert_eq!(
        rows(&db, "s1")[0].ended_at,
        Some(T0 + 3),
        "and keeps when it ended"
    );
}

/// A verdict with no pid proves nothing: nothing was probed. And a pid-less end is never evidence that
/// the session ended: every process the hook could not name shares that row, so a second one — a
/// `--resume` of the same id — may still be running.
#[test]
fn a_pid_less_process_never_proves_a_session_ended() {
    let db = Db::open_in_memory().unwrap();
    let blind = p("s1", "", "h");
    start(&db, &blind, "startup", T0);
    assert!(!prove_gone(&db, &blind, T0 + 1));
    assert_eq!(st(&db, "s1"), SessionState::Live);
    assert_eq!(end(&db, &blind, "clear", T0 + 2), Ended::Recorded);
    assert_eq!(
        one(&db, "s1").end_reason.as_deref(),
        Some("clear"),
        "still recorded"
    );
    assert_eq!(st(&db, "s1"), SessionState::Unknown, "but not evidence");

    // Beside named processes too: they all ended, the pid-less row cannot say it has.
    start(&db, &p("s2", "10", "h"), "startup", T0);
    end(&db, &p("s2", "", "h"), "other", T0 + 1);
    end(&db, &p("s2", "10", "h"), "other", T0 + 2);
    assert_eq!(st(&db, "s2"), SessionState::Unknown);
}

/// A process whose start was never seen (it began before the hook shipped) still has its end recorded
/// — that is evidence — and a verdict about an unknown process creates nothing.
#[test]
fn an_end_with_no_start_is_still_evidence() {
    let db = Db::open_in_memory().unwrap();
    assert!(!prove_gone(&db, &p("never", "10", "h"), T0));
    assert_eq!(st(&db, "never"), SessionState::Unknown);
    assert_eq!(end(&db, &p("old", "10", "h"), "other", T0), Ended::Recorded);
    assert_eq!(st(&db, "old"), SessionState::Ended);
    let r = one(&db, "old");
    assert_eq!((r.started_at, r.seen_at, r.ended_at), (None, T0, Some(T0)));
    assert!(live(&db).is_empty());
}

/// **A lost start is repaired by the next event.** A process that is seen — any hook event — is live:
/// a session nobody saw start becomes known, and an ended row (its revival start was lost, or a sweep
/// wrongly proved it gone) comes back. A known live row is refreshed only once it is stale, so a tool
/// call changes nothing.
#[test]
fn any_event_from_a_process_makes_it_live() {
    let db = Db::open_in_memory().unwrap();
    let a = p("s1", "10", "h");
    see(&db, &a, T0);
    assert_eq!(st(&db, "s1"), SessionState::Live);
    let r = one(&db, "s1");
    assert_eq!(
        (r.started_at, r.start_source, r.seen_at, r.cwd.as_str()),
        (None, None, T0, "/w/seen")
    );

    end(&db, &a, "prompt_input_exit", T0 + 1);
    see(&db, &a, T0 + 2);
    assert_eq!(st(&db, "s1"), SessionState::Live, "revived");
    assert_eq!(one(&db, "s1").seen_at, T0 + 2);

    see(&db, &a, T0 + 2 + SEEN_REFRESH_MS - 1);
    assert_eq!(one(&db, "s1").seen_at, T0 + 2, "fresh enough: untouched");
    see(&db, &a, T0 + 3 + SEEN_REFRESH_MS);
    assert_eq!(
        one(&db, "s1").seen_at,
        T0 + 3 + SEEN_REFRESH_MS,
        "stale: refreshed"
    );

    start(&db, &a, "startup", T0 + 5 + SEEN_REFRESH_MS);
    see(&db, &a, T0 + 6 + 2 * SEEN_REFRESH_MS);
    let r = one(&db, "s1");
    assert_eq!(
        (r.start_source.as_deref(), r.cwd.as_str()),
        (Some("startup"), "/w/repo"),
        "a sighting keeps what the start recorded"
    );
}

/// The sweep's listing is the live rows, least recently seen first; `all` adds the ended ones, most
/// recent first.
#[test]
fn the_listing_is_the_live_rows_least_recently_seen_first() {
    let db = Db::open_in_memory().unwrap();
    start(&db, &p("b", "1", "h"), "startup", T0 + 2);
    start(&db, &p("a", "2", "h"), "startup", T0 + 1);
    start(&db, &p("c", "3", "h"), "startup", T0 + 3);
    end(&db, &p("c", "3", "h"), "other", T0 + 4);
    assert_eq!(
        live(&db),
        [
            ("a".to_owned(), "2".to_owned()),
            ("b".to_owned(), "1".to_owned())
        ]
    );
    let all: Vec<String> = db
        .read(|c| list(c, true, None))
        .unwrap()
        .rows
        .into_iter()
        .map(|r| r.session)
        .collect();
    assert_eq!(all, ["c", "b", "a"]);
}

/// The listing is paged, so a registry nobody pruned cannot make the sweep's one read unbounded — and
/// a page that was cut says where to continue, in both orders, so no row is skipped or repeated.
#[test]
fn the_listing_is_paged() {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, _| {
        for i in 0..=LIST_CAP {
            c.execute(
                "INSERT INTO claude_sessions (session, pid, instance, cwd, seen_at) \
                 VALUES (?1, '1', 'h', '', ?2)",
                rusqlite::params![format!("s{i:04}"), T0 + i64::try_from(i % 7).unwrap()],
            )?;
        }
        Ok(())
    })
    .unwrap();
    for all in [false, true] {
        let first = db.read(move |c| list(c, all, None)).unwrap();
        assert_eq!(first.rows.len(), LIST_CAP, "all={all}");
        let next = first.next.clone().expect("a cut page says where to go on");
        let second = db.read(move |c| list(c, all, Some(&next))).unwrap();
        assert_eq!((second.rows.len(), second.next), (1, None), "all={all}");
        let mut seen: Vec<String> = first
            .rows
            .iter()
            .chain(&second.rows)
            .map(|r| r.session.clone())
            .collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), LIST_CAP + 1, "every row once, all={all}");
    }
    // Rows alike in `seen_at` and session, told apart only by pid and instance, across the cut: the
    // cursor must carry all four.
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, _| {
        for i in 0..=LIST_CAP {
            c.execute(
                "INSERT INTO claude_sessions (session, pid, instance, cwd, seen_at) \
                 VALUES ('s', ?1, ?2, '', ?3)",
                rusqlite::params![(i / 2).to_string(), ["a", "b"][i % 2], T0],
            )?;
        }
        Ok(())
    })
    .unwrap();
    for all in [false, true] {
        let first = db.read(move |c| list(c, all, None)).unwrap();
        let next = first.next.clone().expect("cut");
        let second = db.read(move |c| list(c, all, Some(&next))).unwrap();
        let mut keys: Vec<(String, String)> = first
            .rows
            .iter()
            .chain(&second.rows)
            .map(|r| (r.pid.clone(), r.instance.clone()))
            .collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), LIST_CAP + 1, "every row once, all={all}");
    }
    let whole = db.read(|c| list(c, false, None)).unwrap();
    assert!(whole.next.is_some());
    db.write_txn("t", |c, _| {
        c.execute(
            "DELETE FROM claude_sessions WHERE pid = '0' AND instance = 'a'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        db.read(|c| list(c, false, None)).unwrap().next,
        None,
        "an uncut page has no cursor"
    );
}

/// Rows of many sessions sharing one `seen_at` across a page cut, with ended rows among them, are each
/// returned once and in the listing's order, in both orders: the tie-break columns the index carries
/// continue the page where the cursor left it.
#[test]
fn rows_sharing_a_seen_at_across_the_cut_are_each_listed_once_in_order() {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, _| {
        // 1600 rows, 1066 of them live: both orders are cut once. The cut falls inside the second
        // `seen_at`, which every row from the 500th shares.
        for i in 0..1600_usize {
            let ended = i % 3 == 0;
            c.execute(
                "INSERT INTO claude_sessions (session, pid, instance, cwd, seen_at, ended_at, \
                 end_reason) VALUES (?1, ?2, 'h', '', ?3, ?4, ?5)",
                rusqlite::params![
                    // Distinct, and out of insertion order.
                    format!("s{:04}", (i * 7919) % 2000),
                    (i % 2).to_string(),
                    T0 + i64::from(i >= 500),
                    ended.then_some(T0),
                    ended.then_some("other"),
                ],
            )?;
        }
        Ok(())
    })
    .unwrap();
    for all in [false, true] {
        let mut got: Vec<(i64, String, String)> = Vec::new();
        let mut after = None;
        let mut pages = 0;
        loop {
            pages += 1;
            let page = db.read(move |c| list(c, all, after.as_ref())).unwrap();
            got.extend(
                page.rows
                    .iter()
                    .map(|r| (r.seen_at, r.session.clone(), r.pid.clone())),
            );
            match page.next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        let mut want: Vec<(i64, String, String)> = db
            .read(move |c| {
                let filter = if all { "1" } else { "ended_at IS NULL" };
                let rows = c
                    .prepare(&format!(
                        "SELECT seen_at, session, pid FROM claude_sessions WHERE {filter}"
                    ))?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .unwrap();
        want.sort();
        if all {
            want.reverse();
        }
        assert_eq!(pages, 2, "the listing is cut once, all={all}");
        assert_eq!(got, want, "each row once, in order, all={all}");
    }
}

/// The registry's table, for the listing tests' own reads and plan checks.
const REGISTRY: &str = "claude_sessions"; // harness-leak: the registry table the listing reads

/// **A first page is the live rows or every row, in the listing's order, whatever their `seen_at`**,
/// down to rows seen at the extremes of `i64`. Checked against an unbounded reference read of a
/// registry of live and ended rows, in both orders.
#[test]
fn a_first_page_lists_every_row_its_order_names_and_nothing_else() {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, _| {
        for i in 0..40_i64 {
            let ended = i % 3 == 1;
            let seen = match i {
                0 | 1 => i64::MIN,
                2 | 3 => i64::MAX,
                _ => T0 + (i * 13) % 7,
            };
            c.execute(
                &format!(
                    "INSERT INTO {REGISTRY} (session, pid, instance, cwd, seen_at, ended_at, \
                     end_reason) VALUES (?1, ?2, 'h', '', ?3, ?4, ?5)"
                ),
                rusqlite::params![
                    format!("s{:02}", (i * 17) % 40),
                    (i % 2).to_string(),
                    seen,
                    ended.then_some(T0),
                    ended.then_some("other"),
                ],
            )?;
        }
        Ok(())
    })
    .unwrap();
    for all in [false, true] {
        let page = db.read(move |c| list(c, all, None)).unwrap();
        assert_eq!(page.next, None, "all={all}");
        let got: Vec<(i64, String, String, bool)> = page
            .rows
            .iter()
            .map(|r| {
                (
                    r.seen_at,
                    r.session.clone(),
                    r.pid.clone(),
                    r.ended_at.is_none(),
                )
            })
            .collect();
        // Whole by design: the suite audit allows this label's scans (`plan_audit::suite`).
        let mut want: Vec<(i64, String, String, bool)> =
            crate::activity::labelled(crate::plan_audit::suite::TABLE_DUMP, || {
                db.read(move |c| {
                    let filter = if all { "1" } else { "ended_at IS NULL" };
                    let rows = c
                        .prepare(&format!(
                            "SELECT seen_at, session, pid, ended_at IS NULL FROM {REGISTRY} \
                             WHERE {filter}"
                        ))?
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok(rows)
                })
                .unwrap()
            })
            .0;
        want.sort();
        if all {
            want.reverse();
        }
        assert_eq!(want.len(), if all { 40 } else { 27 }, "all={all}");
        assert!(
            want.iter().any(|w| w.0 == i64::MIN) && want.iter().any(|w| w.0 == i64::MAX),
            "the extremes are listed, all={all}"
        );
        assert_eq!(got, want, "all={all}");
    }
}

/// The texts [`list`] runs, through the one fn that composes them.
fn listing_texts() -> Vec<((bool, bool), String)> {
    [(false, false), (false, true), (true, false), (true, true)]
        .into_iter()
        .map(|(all, resumed)| ((all, resumed), super::list_sql(all, resumed)))
        .collect()
}

/// **Every listing page reads an index in order, with no sort, and is bounded**: before the indexes
/// every page read and sorted the whole registry on the writer, which held it 0.4-8.3 s under load. A
/// resumed page is a range seek from its cursor; a first page is an index walk its `LIMIT` stops.
/// Runs the exact texts `list` runs, so an edit to the statement that loses the index (an `OR` escape,
/// a changed filter) or drops a first page's `LIMIT` fails here.
#[test]
fn every_listing_page_seeks_an_index_and_never_sorts() {
    let db = Db::open_in_memory().unwrap();
    for ((all, resumed), sql) in listing_texts() {
        let text = sql.clone();
        let plan: Vec<String> = db
            .read(move |c| {
                let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {text}"))?;
                // The plan does not depend on the values, only on the text.
                let nulls = vec![rusqlite::types::Null; stmt.parameter_count()];
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(nulls), |r| r.get::<_, String>(3))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .unwrap();
        let index = if all {
            "idx_claude_sessions_seen"
        } else {
            "idx_claude_sessions_live_seen"
        };
        assert!(
            plan.iter()
                .any(|d| d.contains(&format!("USING INDEX {index}"))),
            "all={all} resumed={resumed} does not use {index}: {plan:#?}"
        );
        if resumed {
            assert!(
                plan.iter()
                    .any(|d| d.starts_with(&format!("SEARCH {REGISTRY}"))
                        && d.contains(&format!("USING INDEX {index} ("))),
                "a resumed page must seek its cursor, all={all}: {plan:#?}"
            );
        } else {
            // A first page walks the index from its start, which the suite audit allows
            // (`plan_audit::suite`) because its `LIMIT` stops the walk: drop the `LIMIT` and the
            // page reads the whole registry, so the `LIMIT` is pinned here.
            assert!(
                sql.ends_with(" LIMIT ?1"),
                "a first page must be bounded by its LIMIT, all={all}: {sql}"
            );
            assert_eq!(
                plan,
                [format!("SCAN {REGISTRY} USING INDEX {index}")],
                "a first page walks {index} in order and nothing else, all={all}"
            );
        }
        assert!(
            !plan.iter().any(|d| d.contains("TEMP B-TREE")),
            "all={all} resumed={resumed} sorts: {plan:#?}"
        );
        assert!(
            !plan.iter().any(|d| d == "SCAN claude_sessions"),
            "all={all} resumed={resumed} scans the table: {plan:#?}"
        );
    }
}

/// A second, independent check of the plans: a listing page, run through `list` itself over a
/// registry of live and ended rows, makes `SQLite` sort nothing.
#[test]
fn a_listing_page_sorts_nothing() {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, _| {
        for i in 0..6000_i64 {
            let ended = i % 2 == 1;
            c.execute(
                "INSERT INTO claude_sessions (session, pid, instance, cwd, seen_at, ended_at, \
                 end_reason) VALUES (?1, '1', 'h', '', ?2, ?3, ?4)",
                rusqlite::params![
                    format!("s{i:05}"),
                    T0 + (i * 37) % 4001,
                    ended.then_some(T0),
                    ended.then_some("other"),
                ],
            )?;
        }
        Ok(())
    })
    .unwrap();
    for all in [false, true] {
        let sorts = db
            .read(move |c| {
                let first = list(c, all, None)?;
                let next = first.next.expect("a cut page");
                let second = list(c, all, Some(&next))?;
                assert_eq!(second.rows.len(), LIST_CAP, "all={all}");
                let sorts: Vec<i32> = [false, true]
                    .into_iter()
                    .map(|resumed| {
                        c.prepare_cached(&super::list_sql(all, resumed))
                            .map(|s| s.get_status(rusqlite::StatementStatus::Sort))
                    })
                    .collect::<rusqlite::Result<_>>()?;
                Ok(sorts)
            })
            .unwrap();
        assert_eq!(sorts, [0, 0], "a listing page sorted, all={all}");
    }
}

/// **A start never ends a session it is not about**, even one the same process held: a process may
/// host several sessions (the Agent SDK), and ending one of them would record a running session as
/// ended. The cost, chosen deliberately: after `/clear` with its `SessionEnd` lost, the old session
/// stays live until its process is proved gone.
#[test]
fn a_start_never_ends_another_session_of_the_same_process() {
    let db = Db::open_in_memory().unwrap();
    start(&db, &p("a", "10", "h"), "startup", T0);
    start(&db, &p("b", "10", "h"), "clear", T0 + 1);
    assert_eq!(st(&db, "a"), SessionState::Live);
    assert_eq!(st(&db, "b"), SessionState::Live);
    assert!(prove_gone(&db, &p("a", "10", "h"), T0 + 2));
    assert!(prove_gone(&db, &p("b", "10", "h"), T0 + 2));
    assert_eq!(
        st(&db, "a"),
        SessionState::Ended,
        "once the process is gone, both end"
    );
}

/// Sessions none of whose rows was seen within the prune age go when another session starts — live,
/// ended, or known only by their end — and the rest stay. **Whole sessions only**: a session with one
/// stale live row and one recent ended row keeps both, since deleting the live one alone would turn it
/// into an ended session. The starting session is never pruned out from under its own start.
#[test]
fn a_start_prunes_whole_sessions_not_seen_within_the_prune_age() {
    let db = Db::open_in_memory().unwrap();
    let now = T0 + PRUNE_AFTER_MS;
    start(&db, &p("old-live", "1", "gone-host"), "startup", T0 - 1);
    start(&db, &p("old-ended", "2", "h"), "startup", T0 - 5);
    end(&db, &p("old-ended", "2", "h"), "other", T0 - 1);
    end(&db, &p("old-end-only", "3", "h"), "other", T0 - 1);
    start(&db, &p("recent", "4", "h"), "startup", T0 + 1);
    start(&db, &p("mixed", "7", "idle-host"), "startup", T0 - 1);
    end(&db, &p("mixed", "8", "h"), "other", T0 + 1);
    start(&db, &p("idle", "5", "h"), "startup", T0 - 10);

    assert_eq!(
        start(&db, &p("idle", "6", "h"), "resume", now),
        SessionState::Live,
        "the session starting keeps its idle row"
    );
    for gone_ in ["old-live", "old-ended", "old-end-only"] {
        assert_eq!(st(&db, gone_), SessionState::Unknown, "{gone_} was pruned");
    }
    assert_eq!(st(&db, "recent"), SessionState::Live, "seen within the age");
    assert_eq!(
        st(&db, "mixed"),
        SessionState::Live,
        "a stale live row is kept beside a recent ended one"
    );
    assert_eq!(rows(&db, "mixed").len(), 2);
    assert_eq!(rows(&db, "idle").len(), 2);
}

/// Identity is refused when malformed, with the notification ops' own rule; what is only shown is
/// normalised instead, because refusing a start is what leaves a running session recorded as ended.
#[test]
fn identity_is_refused_and_the_rest_normalised() {
    let db = Db::open_in_memory().unwrap();
    let long_instance = "h".repeat(151);
    for (bad, why) in [
        (p("", "1", "h"), "empty id"),
        (p("a/b", "1", "h"), "unsanitized id"),
        (p("s", "-1", "h"), "not a pid"),
        (p("s", "123456789012345678901", "h"), "long pid"),
        (p("s", "1", "h\n"), "control in instance"),
        (p("s", "1", &long_instance), "long instance"),
        (
            p("s", "1", ""),
            "a pid with no instance to mean something in",
        ),
    ] {
        let err = try_start(&db, &bad, "/w", "startup", T0).unwrap_err();
        assert!(
            matches!(err, Error::Queue(QueueError::Invalid { .. })),
            "{why}: {err}"
        );
        let (s, i, n) = own(&bad);
        let err = db
            .write_txn("t", move |c, m| ended(c, m, &p(&s, &i, &n), "other", T0))
            .unwrap_err();
        assert!(matches!(err, Error::Queue(_)), "{why}: {err}");
    }
    assert!(db.read(|c| list(c, true, None)).unwrap().rows.is_empty());
    try_start(&db, &p("s", "", ""), "/w", "startup", T0).expect("no pid needs no instance");
    db.write_txn("t", |c, _| {
        c.execute("DELETE FROM claude_sessions", [])?;
        Ok(())
    })
    .unwrap();

    let wide = "é".repeat(MAX_CWD_BYTES); // two bytes each
    for (source, recorded) in [
        ("", UNKNOWN),
        ("Startup", UNKNOWN),
        ("resume-fork", UNKNOWN),
        (&*"x".repeat(33), UNKNOWN),
        ("startup_2", "startup_2"),
    ] {
        try_start(&db, &p("s", "1", "h"), &wide, source, T0).unwrap();
        let r = one(&db, "s");
        assert_eq!(r.start_source.as_deref(), Some(recorded), "{source:?}");
        assert_eq!(r.cwd.len(), MAX_CWD_BYTES, "cut at a character boundary");
        assert!(r.cwd.chars().all(|c| c == 'é'));
    }
    try_start(
        &db,
        &p("s", "1", "h"),
        "/w/a\nfake  ended (gone)\u{1b}[2J",
        "startup",
        T0,
    )
    .unwrap();
    assert_eq!(
        one(&db, "s").cwd,
        "/w/a?fake  ended (gone)?[2J",
        "control characters replaced"
    );
    end(&db, &p("s", "1", "h"), "Other!", T0 + 1);
    assert_eq!(one(&db, "s").end_reason.as_deref(), Some(UNKNOWN));
}

fn start_with(db: &Db, proc_: &Process<'_>, inbox: Option<(&str, &str)>, now: i64) {
    let (s, i, n) = own(proc_);
    let inbox = inbox.map(|(sock, tok)| super::Inbox::new(sock, tok).unwrap());
    db.write_txn("t", move |c, m| {
        super::started_with_inbox(c, m, &p(&s, &i, &n), "/w", "startup", inbox.as_ref(), now)
    })
    .unwrap();
}

fn targets(db: &Db, session: &str, host_boot: &str) -> Vec<(String, String)> {
    let (s, hb) = (session.to_owned(), host_boot.to_owned());
    db.read(move |c| super::inbox_targets(c, &s, &hb))
        .unwrap()
        .into_iter()
        .map(|t| (t.pid, t.inbox.socket().to_owned()))
        .collect()
}

#[test]
fn a_start_records_its_inbox_and_a_later_start_without_one_keeps_it() {
    let db = Db::open_in_memory().unwrap();
    let a = p("s1", "10", "h#b/ns1");
    start_with(&db, &a, Some(("/tmp/cc-socks/1.sock", "tok1")), T0);
    assert!(one(&db, "s1").has_inbox);
    start_with(&db, &a, None, T0 + 1);
    assert!(
        one(&db, "s1").has_inbox,
        "a start with no inbox never erases one"
    );
    assert_eq!(
        targets(&db, "s1", "h#b"),
        vec![("10".to_owned(), "/tmp/cc-socks/1.sock".to_owned())]
    );
    start(&db, &p("s2", "11", "h#b/ns1"), "startup", T0);
    assert!(!one(&db, "s2").has_inbox);
    let listed = db.read(|c| list(c, true, None)).unwrap().rows;
    assert_eq!(
        listed.iter().map(|r| r.has_inbox).collect::<Vec<_>>(),
        vec![true, false]
    );
}

fn see_with(db: &Db, proc_: &Process<'_>, inbox: Option<(&str, &str)>, now: i64) {
    let (s, i, n) = own(proc_);
    let inbox = inbox.map(|(sock, tok)| super::Inbox::new(sock, tok).unwrap());
    db.write_txn("t", move |c, m| {
        seen(c, m, &p(&s, &i, &n), "/w", inbox.as_ref(), now)
    })
    .unwrap();
}

/// The row the forwarder needs is the one the process's events keep live, whoever created it: a row
/// first written by an event (its start lost, or sent under another pid) carries the event's inbox,
/// and an event or a start without one never erases it.
#[test]
fn a_row_an_event_created_has_its_inbox_and_nothing_without_one_erases_it() {
    let db = Db::open_in_memory().unwrap();
    let a = p("s1", "10", "h#b/ns1");
    see_with(&db, &a, Some(("/tmp/cc-socks/1.sock", "tok1")), T0);
    assert!(one(&db, "s1").has_inbox, "the event's inbox is recorded");
    assert_eq!(
        targets(&db, "s1", "h#b"),
        vec![("10".to_owned(), "/tmp/cc-socks/1.sock".to_owned())],
        "the forwarder finds it"
    );
    see_with(&db, &a, None, T0 + SEEN_REFRESH_MS + 1);
    assert!(one(&db, "s1").has_inbox, "an event with no inbox keeps it");
    start_with(&db, &a, None, T0 + SEEN_REFRESH_MS + 2);
    assert!(one(&db, "s1").has_inbox, "a start with no inbox keeps it");
    end(&db, &a, "exit", T0 + SEEN_REFRESH_MS + 3);
    see_with(&db, &a, None, T0 + SEEN_REFRESH_MS + 4);
    assert_eq!(
        targets(&db, "s1", "h#b").len(),
        1,
        "a revival without an inbox keeps the one it had"
    );
}

/// A live row first seen without an inbox takes one from its next event at once — not only once
/// `seen_at` is stale — while an event repeating the inbox the row already has writes nothing.
#[test]
fn an_event_adds_an_inbox_to_a_live_row_at_once_and_a_repeat_writes_nothing() {
    let db = Db::open_in_memory().unwrap();
    let a = p("s1", "10", "h#b/ns1");
    see_with(&db, &a, None, T0);
    assert!(!one(&db, "s1").has_inbox);
    see_with(&db, &a, Some(("/s/1", "tok1")), T0 + 1);
    assert!(one(&db, "s1").has_inbox, "added inside the refresh window");
    assert_eq!(one(&db, "s1").seen_at, T0 + 1);
    see_with(&db, &a, Some(("/s/1", "tok1")), T0 + 2);
    assert_eq!(one(&db, "s1").seen_at, T0 + 1, "the same inbox: no write");
    see_with(&db, &a, Some(("/s/2", "tok2")), T0 + 3);
    assert_eq!(
        targets(&db, "s1", "h#b"),
        vec![("10".to_owned(), "/s/2".to_owned())],
        "a new inbox replaces the old"
    );
}

#[test]
fn inbox_targets_are_this_boots_live_processes_newest_first() {
    let db = Db::open_in_memory().unwrap();
    start_with(&db, &p("s1", "10", "h#b/ns1"), Some(("/s/old", "t")), T0);
    start_with(
        &db,
        &p("s1", "11", "h#b/ns2"),
        Some(("/s/new", "t")),
        T0 + 5,
    );
    start_with(&db, &p("s1", "12", "h#b"), Some(("/s/bare", "t")), T0 + 1);
    start_with(
        &db,
        &p("s1", "13", "h#old/ns1"),
        Some(("/s/rebuilt", "t")),
        T0 + 9,
    );
    start_with(
        &db,
        &p("s1", "14", "h#bb/ns1"),
        Some(("/s/prefix", "t")),
        T0 + 9,
    );
    start_with(
        &db,
        &p("s1", "15", "h#b/ns3"),
        Some(("/s/ended", "t")),
        T0 + 9,
    );
    end(&db, &p("s1", "15", "h#b/ns3"), "exit", T0 + 10);
    let got: Vec<String> = targets(&db, "s1", "h#b")
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    assert_eq!(got, vec!["/s/new", "/s/bare", "/s/old"]);
}

/// Starts in the same millisecond come back last-recorded first, whatever their pids — and a revived
/// row counts as recorded at its revival, not at its first insert.
#[test]
fn inbox_targets_order_a_same_tick_tie_by_the_last_recorded_start() {
    let db = Db::open_in_memory().unwrap();
    start_with(&db, &p("s1", "9", "h#b/ns1"), Some(("/s/a", "t")), T0);
    start_with(&db, &p("s1", "10", "h#b/ns1"), Some(("/s/b", "t")), T0);
    start_with(&db, &p("s1", "11", "h#b/ns1"), Some(("/s/c", "t")), T0);
    let got = |db: &Db| -> Vec<String> {
        targets(db, "s1", "h#b")
            .into_iter()
            .map(|(_, s)| s)
            .collect()
    };
    assert_eq!(got(&db), vec!["/s/c", "/s/b", "/s/a"]);
    end(&db, &p("s1", "9", "h#b/ns1"), "exit", T0);
    start_with(&db, &p("s1", "9", "h#b/ns1"), Some(("/s/a", "t")), T0);
    assert_eq!(
        got(&db),
        vec!["/s/a", "/s/c", "/s/b"],
        "a revival is newest"
    );
}

#[test]
fn a_malformed_inbox_is_refused_without_naming_its_value() {
    for (sock, tok) in [
        ("relative.sock", "t"),
        ("/s\n", "t"),
        ("/s", ""),
        ("/s", "tok en"),
        ("/s", "secret\u{7f}"),
    ] {
        let e = super::Inbox::new(sock, tok).unwrap_err();
        assert!(!e.to_string().contains("secret"), "{e}");
    }
    assert!(super::Inbox::new(&format!("/{}", "a".repeat(600)), "t").is_err());
    assert!(super::Inbox::new("/s", &"t".repeat(513)).is_err());
}

#[test]
fn an_inbox_and_a_target_never_show_their_token() {
    let db = Db::open_in_memory().unwrap();
    let inbox = super::Inbox::new("/tmp/cc-socks/1.sock", "sekrit-token").unwrap();
    assert!(!format!("{inbox:?}").contains("sekrit"));
    assert!(format!("{inbox:?}").contains("/tmp/cc-socks/1.sock"));
    start_with(&db, &p("s1", "10", "h#b"), Some(("/s", "sekrit-token")), T0);
    let targets = db.read(|c| super::inbox_targets(c, "s1", "h#b")).unwrap();
    assert_eq!(targets[0].inbox.token(), "sekrit-token");
    assert!(!format!("{targets:?}").contains("sekrit"));
}

/// A claim made through an attested call lives by the registry: live while its session has a live
/// process row, gone once every row has ended, unknown with none — and a subagent's claim is its
/// session's, so its own stop does not free it. The lifecycle reads the same answer, so a take-over
/// needs the session proven ended.
#[test]
fn a_claude_session_claim_lives_while_its_session_does() {
    use jkb_fsm::Fact;
    use jkb_types::AgentId;
    let db = Db::open_in_memory().unwrap();
    let main = AgentId::claude_session("s1", None).unwrap();
    let sub = AgentId::claude_session("s1", Some("sub-1")).unwrap();
    let alive = |db: &Db, id: &AgentId| {
        let id = id.clone();
        db.read(move |c| super::owner_alive(c, &id)).unwrap()
    };
    assert_eq!(
        alive(&db, &main),
        Some(Fact::Unknown),
        "no row: nothing is known"
    );
    start(&db, &p("s1", "10", "h"), "startup", T0);
    start(&db, &p("s1", "11", "h"), "resume", T0);
    db.write_txn("t", |c, m| {
        super::subagent_ended(c, m, "s1", "sub-1", T0 + 1)
    })
    .unwrap();
    for id in [&main, &sub] {
        assert_eq!(
            alive(&db, id),
            Some(Fact::Yes),
            "a subagent's stop frees nothing"
        );
    }
    end(&db, &p("s1", "10", "h"), "other", T0 + 2);
    assert_eq!(
        alive(&db, &sub),
        Some(Fact::Yes),
        "one process of two ended"
    );
    end(&db, &p("s1", "11", "h"), "other", T0 + 3);
    for id in [&main, &sub] {
        assert_eq!(alive(&db, id), Some(Fact::No), "every process has ended");
    }
    for other in ["host:1", "agent:x", "session:1:/w"] {
        let id = AgentId::parse(other);
        assert_eq!(
            alive(&db, &id),
            None,
            "{other} is not the registry's to answer"
        );
    }

    // The lifecycle reads it: a task held by an ended session's claim is observed as owner-gone.
    let task = db
        .write_txn("t", |c, m| {
            crate::task::create(
                c,
                m,
                &crate::task::NewTask::new("task:x", "x", crate::task::Under::inbox_of("t")),
            )
        })
        .unwrap();
    db.write_txn("t", move |c, _| {
        c.execute(
            "UPDATE items SET claimant_id = 'claude-session:s1:sub-1' WHERE id = ?1",
            [task.get()],
        )?;
        Ok(())
    })
    .unwrap();
    let facts = db.read(move |c| crate::task::observe(c, task)).unwrap();
    assert_eq!(facts.owner_alive, Fact::No);
    start(&db, &p("s1", "12", "h"), "resume", T0 + 4);
    let facts = db.read(move |c| crate::task::observe(c, task)).unwrap();
    assert_eq!(
        facts.owner_alive,
        Fact::Yes,
        "a resumed session holds it again"
    );
}

/// **A process's start is its first one.** The hook sends `session.started` for every source, so a
/// compaction or a `/clear` moves `started_at` to it; `process_started_at` stays at the process's
/// first start, which is what the Sessions summary judges earlier work by. It is taken anew only
/// where the row cannot name its process: a pid a sweep proved gone (it can be reused), or an
/// untrusted empty pid starting other than by `compact` or `clear`.
#[test]
fn a_process_keeps_its_first_start_across_a_compaction_and_a_clear() {
    let db = Db::open_in_memory().unwrap();
    let a = p("s1", "10", "h");
    let starts = |db: &Db, s: &str| {
        let r = one(db, s);
        (r.started_at, r.process_started_at)
    };
    start(&db, &a, "startup", T0);
    assert_eq!(starts(&db, "s1"), (Some(T0), Some(T0)));
    start(&db, &a, "compact", T0 + 1);
    assert_eq!(
        starts(&db, "s1"),
        (Some(T0 + 1), Some(T0)),
        "a compaction is the same process"
    );
    // `/clear` ends the row and starts it again from the same pid.
    end(&db, &a, "clear", T0 + 2);
    start(&db, &a, "clear", T0 + 3);
    assert_eq!(
        starts(&db, "s1"),
        (Some(T0 + 3), Some(T0)),
        "a clear is the same process"
    );
    // A row first seen by another event takes its first start when one comes.
    see(&db, &p("s2", "20", "h"), T0);
    assert_eq!(starts(&db, "s2"), (None, None));
    start(&db, &p("s2", "20", "h"), "compact", T0 + 4);
    assert_eq!(starts(&db, "s2"), (Some(T0 + 4), Some(T0 + 4)));

    // A pid proved gone can come back as another process.
    assert!(prove_gone(&db, &a, T0 + 5));
    start(&db, &a, "resume", T0 + 6);
    assert_eq!(starts(&db, "s1"), (Some(T0 + 6), Some(T0 + 6)));

    // An empty pid names no process: a startup or resume is a new one, a compaction is not.
    let blind = p("s3", "", "h");
    start(&db, &blind, "startup", T0);
    start(&db, &blind, "compact", T0 + 1);
    assert_eq!(starts(&db, "s3"), (Some(T0 + 1), Some(T0)));
    start(&db, &blind, "resume", T0 + 2);
    assert_eq!(starts(&db, "s3"), (Some(T0 + 2), Some(T0 + 2)));
}

/// A subagent is running from its first activity until an end at or after its latest activity; one
/// active again after its end runs again.
#[test]
fn running_subagents_are_those_active_since_their_latest_end() {
    use super::{running_subagents, subagent_active, subagent_ended};
    let db = Db::open_in_memory().unwrap();
    let s = "sess-run";
    db.write_txn("t", move |c, m| {
        subagent_active(c, m, s, "a-live", Some("implementer"), T0)?;
        subagent_active(c, m, s, "a-done", None, T0)?;
        subagent_ended(c, m, s, "a-done", T0 + 10)?;
        subagent_active(c, m, s, "a-back", None, T0)?;
        subagent_ended(c, m, s, "a-back", T0 + 10)?;
        subagent_active(c, m, s, "a-back", None, T0 + 20)
    })
    .unwrap();
    let running = db.read(|c| running_subagents(c)).unwrap();
    assert_eq!(running, vec!["a-back".to_owned(), "a-live".to_owned()]);
}

fn active(db: &Db, session: &str, agent: &str, now: i64) {
    let (s, a) = (session.to_owned(), agent.to_owned());
    db.write_txn("t", move |c, m| {
        super::subagent_active(c, m, &s, &a, None, now)
    })
    .unwrap();
}

fn stopped(db: &Db, session: &str, agent: &str, now: i64) {
    let (s, a) = (session.to_owned(), agent.to_owned());
    db.write_txn("t", move |c, m| super::subagent_ended(c, m, &s, &a, now))
        .unwrap();
}

fn running(db: &Db) -> Vec<String> {
    db.read(|c| super::running_subagents(c)).unwrap()
}

fn end_of(db: &Db, session: &str, agent: &str) -> Option<i64> {
    let s = session.to_owned();
    db.read(move |c| super::subagent_ends(c, &s))
        .unwrap()
        .get(agent)
        .copied()
}

/// A subagent never outlives its process, even while a later process of the session is live: the
/// coordinator resumed after a container rebuild. The subagents whose last activity is before the
/// new process started end with the old process; one active after the new start runs on.
#[test]
fn a_subagent_ends_with_its_process_while_a_later_process_holds_the_session() {
    let db = Db::open_in_memory().unwrap();
    let old = p("s1", "10", "h#b1");
    let new = p("s1", "20", "h#b2");
    start(&db, &old, "startup", T0);
    active(&db, "s1", "s1-a", T0 + 1);
    active(&db, "s1", "s1-b", T0 + 2);
    start(&db, &new, "resume", T0 + 5);
    active(&db, "s1", "s1-c", T0 + 6);
    assert!(prove_gone(&db, &old, T0 + 10));
    assert_eq!(running(&db), vec!["s1-c".to_owned()]);
    assert_eq!(end_of(&db, "s1", "s1-a"), Some(T0 + 10));
    assert_eq!(end_of(&db, "s1", "s1-b"), Some(T0 + 10));
    assert_eq!(
        end_of(&db, "s1", "s1-c"),
        None,
        "active after the new process started"
    );
}

/// A subagent continued after its stop (a `SendMessage`) by the later process records activity again,
/// past that process's start, so the old process's end leaves it running.
#[test]
fn a_subagent_continued_by_the_later_process_keeps_running() {
    let db = Db::open_in_memory().unwrap();
    let old = p("s1", "10", "h#b1");
    let new = p("s1", "20", "h#b2");
    start(&db, &old, "startup", T0);
    active(&db, "s1", "agent", T0 + 1);
    stopped(&db, "s1", "agent", T0 + 2);
    start(&db, &new, "resume", T0 + 5);
    active(&db, "s1", "agent", T0 + 7);
    assert!(prove_gone(&db, &old, T0 + 10));
    assert_eq!(running(&db), vec!["agent".to_owned()]);
}

/// A live pid-less row may have run anything: while one is live, another row's end ends nothing.
#[test]
fn a_live_pid_less_row_keeps_every_subagent() {
    let db = Db::open_in_memory().unwrap();
    let old = p("s1", "10", "h#b1");
    start(&db, &old, "startup", T0);
    active(&db, "s1", "agent", T0 + 1);
    start(&db, &p("s1", "", "h#b2"), "resume", T0 + 5);
    assert!(prove_gone(&db, &old, T0 + 10));
    assert_eq!(running(&db), vec!["agent".to_owned()]);
}

/// The backfill (V049) ends exactly the subagents the rule would have ended: the ghosts of a dead
/// process under a later live one, at that process's end — not one active after the live start, not
/// one beside a live pid-less row, not one already stopped.
#[test]
fn the_backfill_ends_exactly_the_ghosts() {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, _| {
        c.execute_batch(&format!(
            "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, seen_at,
                                          ended_at, end_reason, process_started_at) VALUES
               ('g', '10', 'h#b1', '/w', {t0}, {t0}, {t10}, 'gone', {t0}),
               ('g', '20', 'h#b2', '/w', {t5}, {t5}, NULL, NULL, {t5}),
               ('p', '10', 'h#b1', '/w', {t0}, {t0}, {t10}, 'gone', {t0}),
               ('p', '', 'h#b2', '/w', {t5}, {t5}, NULL, NULL, {t5});
             INSERT INTO claude_subagent_activity (session, agent_id, started_at, last_active) VALUES
               ('g', 'ghost', {t0}, {t1}),
               ('g', 'later', {t6}, {t6}),
               ('g', 'done', {t0}, {t1}),
               ('p', 'kept', {t0}, {t1});
             INSERT INTO claude_subagent_ends (session, agent_id, ended_at) VALUES ('g', 'done', {t2});",
            t0 = T0,
            t1 = T0 + 1,
            t2 = T0 + 2,
            t5 = T0 + 5,
            t6 = T0 + 6,
            t10 = T0 + 10,
        ))?;
        c.execute_batch(include_str!(
            "../migrations/V049__subagents_end_with_their_process.sql"
        ))?;
        Ok(())
    })
    .unwrap();
    assert_eq!(end_of(&db, "g", "ghost"), Some(T0 + 10));
    assert_eq!(
        end_of(&db, "g", "done"),
        Some(T0 + 2),
        "its own stop is kept"
    );
    assert_eq!(end_of(&db, "g", "later"), None);
    assert_eq!(end_of(&db, "p", "kept"), None);
    assert_eq!(running(&db), vec!["kept".to_owned(), "later".to_owned()]);
}

/// `LIVENESS` absent: a claim held by an ended session's agent reads `Unknown`, never `No` — what
/// sessions proves gone — and an owner whose liveness is unknown keeps its claim
/// (`lifecycle::claim_available`), so nothing is reclaimed.
#[test]
fn without_sessions_an_ended_sessions_claim_is_not_reclaimed() {
    use jkb_fsm::Fact;
    let db = Db::open_in_memory().unwrap();
    start(&db, &p("s1", "10", "h"), "startup", T0);
    end(&db, &p("s1", "10", "h"), "other", T0 + 1);
    let task = db
        .write_txn("t", |c, m| {
            crate::task::create(
                c,
                m,
                &crate::task::NewTask::new("task:x", "x", crate::task::Under::inbox_of("t")),
            )
        })
        .unwrap();
    db.write_txn("t", move |c, _| {
        c.execute(
            "UPDATE items SET claimant_id = 'claude-session:s1:sub-1' WHERE id = ?1",
            [task.get()],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        db.read(move |c| crate::task::observe(c, task))
            .unwrap()
            .owner_alive,
        Fact::No
    );
    let below = db
        .read(move |c| {
            let registry = crate::Registry::new(&[&crate::task::EXTENSION])?;
            crate::task::observe(&crate::Conn::new(c, &registry), task)
        })
        .unwrap();
    assert_eq!(below.owner_alive, Fact::Unknown);
}

/// **The plan pin** of a session's state: a search of the registry's state index (the extension's
/// V1), which holds every column it counts, so it reads no process row.
#[test]
fn a_session_s_state_is_read_from_its_index_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    drop(Db::open(&path).unwrap());
    let read = crate::plan_audit::plans(&path, |c| {
        state(c, "s").unwrap();
    });
    let lines: Vec<&String> = read.iter().flat_map(|(_, l)| l).collect();
    let want = "SEARCH claude_sessions USING COVERING INDEX idx_claude_sessions_state (session=?)"; // harness-leak: the registry index the read is pinned to
    assert!(
        lines.iter().any(|l| l.as_str() == want),
        "the state read: {read:#?}"
    );
}
