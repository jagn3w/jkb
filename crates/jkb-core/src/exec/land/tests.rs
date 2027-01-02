//! Landings as run-request rows: the schema ties a landing to its kind, one landing per repository,
//! no notification, no app-side Run, and only a land runner reports on one.

use super::{
    claim, due, holder, recover, request, runner_alive, script_blake3, set_result, LandResult,
    LandTask, Landing, RunnerSeen, Verdict, MERGE_QUEUE_SCRIPT, RECOVERED, RUNNER_LIVE_MS,
};
use crate::exec::{
    begin, decline, finish, get, output, refuse, withdraw, ExecKind, ExecState, ExpireReason,
    Finished, Outcome, RefuseReason, Requester,
};
use crate::mq::{self, TopicSpec};
use crate::{Db, Error};

const T0: i64 = 1_800_000_000_000;

/// A database a land runner polled at [`T0`], so a landing filed within [`RUNNER_LIVE_MS`] of it is
/// admitted: what every test of what follows admission starts from.
fn open() -> Db {
    let db = Db::open_in_memory().unwrap();
    poll(&db, "poller#b0", T0);
    db
}

fn poll(db: &Db, boot: &str, now: i64) -> Vec<i64> {
    let boot = boot.to_owned();
    db.write_txn("t", move |c, m| due(c, m, &boot, 10, now))
        .unwrap()
}

fn count(db: &Db, sql: &'static str) -> i64 {
    db.read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
        .unwrap()
}

fn coordinator() -> Requester {
    Requester {
        session: "s1".to_owned(),
        agent_type: None,
        agent_id: None,
        role: "coordinator".to_owned(),
        task: None,
    }
}

fn landing(repo: &str) -> Landing {
    Landing::admitted(
        repo,
        "swarm-task/x",
        "staging",
        "/home/vscode/repos/jkb",
        &"ab".repeat(20),
        vec![LandTask {
            uid: "task:x".to_owned(),
            strategy: "autonomous".to_owned(),
            via: None,
        }],
    )
}

fn file(db: &Db, repo: &str, now: i64) -> crate::Result<crate::exec::ExecRow> {
    let l = landing(repo);
    db.write_txn("t", move |c, m| {
        request(c, m, &coordinator(), &l, None, now)
    })
}

fn row(db: &Db, id: i64) -> crate::exec::ExecRow {
    db.read(move |c| get(c, id)).unwrap().unwrap()
}

fn is_stale(e: &Error) -> bool {
    matches!(e, Error::Stale(_))
}

fn is_invalid(e: &Error) -> bool {
    matches!(e, Error::Types(jkb_types::Error::Validation(_)))
}

fn done<'a>(runner: &'a str, tail: &'a [u8], status: i64) -> Finished<'a> {
    Finished {
        runner,
        outcome: Outcome::Exited,
        exit_status: Some(status),
        tail,
        total_bytes: i64::try_from(tail.len()).unwrap(),
        log_path: None,
    }
}

#[test]
fn the_embedded_queue_is_the_script_and_its_hash_is_stable() {
    assert!(MERGE_QUEUE_SCRIPT.starts_with("#!/usr/bin/env bash"));
    assert!(MERGE_QUEUE_SCRIPT.contains("MQ_APPROVED_HEAD"));
    assert_eq!(script_blake3(), script_blake3());
    assert_eq!(script_blake3().len(), 64);
}

#[test]
fn a_landing_is_a_pending_land_row_with_jkb_s_argv() {
    let db = open();
    let r = file(&db, "jkb", T0).unwrap();
    assert_eq!(r.kind, ExecKind::Land);
    assert_eq!(r.state, ExecState::Pending);
    assert_eq!(
        r.ask.argv[0],
        format!("jkb-merge-queue@{}", script_blake3())
    );
    assert_eq!(
        r.ask.argv[1..],
        ["swarm-task/x", "staging", "/home/vscode/repos/jkb"]
    );
    assert_eq!(r.ask.pin, None);
    assert_eq!(r.ask.timeout_ms, Some(super::DEFAULT_TIMEOUT_MS));
    assert_eq!(r.land.as_ref().unwrap().repo, "jkb");
}

#[test]
fn the_schema_ties_a_landing_to_its_kind() {
    let db = open();
    let insert = |kind: &'static str, land: Option<&'static str>| {
        db.write_txn("t", move |c, _| {
            c.execute(
                "INSERT INTO exec_requests (created_at, expires_at, session, role, target, dir, \
                     dir_side, argv, reason, timeout_ms, state, kind, land) \
                 VALUES (1, 2, 's', 'r', 'container', '/w', 'container', '[\"x\"]', '', 1000, \
                     'pending', ?1, ?2)",
                rusqlite::params![kind, land],
            )?;
            Ok(())
        })
    };
    assert!(insert("land", None).is_err(), "a landing needs its land");
    assert!(
        insert("run", Some(r#"{"repo":"r"}"#)).is_err(),
        "a run request carries none"
    );
    assert!(insert("land", Some("[1]")).is_err(), "an object");
    assert!(
        insert("land", Some(r#"{"x":1}"#)).is_err(),
        "naming its repo"
    );
    assert!(insert("other", None).is_err(), "a known kind");
    insert("run", None).unwrap();
    insert("land", Some(r#"{"repo":"r"}"#)).unwrap();
}

#[test]
fn one_landing_per_repository_and_the_refusal_names_the_holder() {
    let db = open();
    let first = file(&db, "jkb", T0).unwrap();
    let e = file(&db, "jkb", T0 + 1).unwrap_err();
    assert!(is_stale(&e), "{e:?}");
    assert!(e.to_string().contains(&first.wire_id()), "{e}");
    // Another repository has its own slot.
    file(&db, "other", T0 + 2).unwrap();
    // Running holds it too.
    db.write_txn("t", move |c, m| claim(c, m, first.id, "box#b1", T0 + 3))
        .unwrap();
    assert!(is_stale(&file(&db, "jkb", T0 + 4).unwrap_err()));
    // Finished frees it.
    let runner = super::runner("box#b1");
    db.write_txn("t", move |c, m| {
        finish(
            c,
            m,
            first.id,
            &done(&runner, b"merge-queue: eject (exit 2)\n", 2),
            T0 + 5,
        )
    })
    .unwrap();
    assert_eq!(db.read(|c| holder(c, "jkb")).unwrap(), None);
    file(&db, "jkb", T0 + 6).unwrap();
}

/// The session that filed a landing may withdraw it while it waits, which frees the repository's slot
/// at once rather than after a day unclaimed; another session may not, and a claimed one is past it.
#[test]
fn the_filer_withdraws_its_pending_landing_and_frees_the_slot() {
    let db = open();
    let first = file(&db, "jkb", T0).unwrap();
    let e = db
        .write_txn("t", move |c, m| withdraw(c, m, first.id, "s2", T0 + 1))
        .unwrap_err();
    assert!(
        matches!(e, Error::Types(jkb_types::Error::NotFound(_))),
        "{e:?}"
    );
    let gone = db
        .write_txn("t", move |c, m| withdraw(c, m, first.id, "s1", T0 + 1))
        .unwrap();
    assert_eq!(gone.state, ExecState::Expired);
    assert_eq!(gone.expire_reason, Some(ExpireReason::Withdrawn));
    assert_eq!(db.read(|c| holder(c, "jkb")).unwrap(), None);
    let second = file(&db, "jkb", T0 + 2).unwrap();
    db.write_txn("t", move |c, m| claim(c, m, second.id, "box#b1", T0 + 3))
        .unwrap();
    assert!(is_stale(
        &db.write_txn("t", move |c, m| withdraw(c, m, second.id, "s1", T0 + 4))
            .unwrap_err()
    ));
}

#[test]
fn the_unique_index_holds_without_the_read_in_front_of_it() {
    let db = open();
    file(&db, "jkb", T0).unwrap();
    let e = db
        .write_txn("t", |c, _| {
            c.execute(
                "INSERT INTO exec_requests (created_at, expires_at, session, role, target, dir, \
                     dir_side, argv, reason, timeout_ms, state, kind, land) \
                 VALUES (1, 2, 's', 'r', 'container', '/w', 'container', '[\"y\"]', '', 1000, \
                     'pending', 'land', '{\"repo\":\"jkb\"}')",
                [],
            )?;
            Ok(())
        })
        .unwrap_err();
    assert!(e.to_string().contains("UNIQUE"), "{e}");
}

#[test]
fn a_landing_posts_no_notification() {
    let db = open();
    db.write_txn("t", |c, m| {
        mq::topic_create(c, m, crate::notify::TOPIC, &TopicSpec::default(), T0)?;
        mq::group_create(c, m, crate::notify::TOPIC, "g", mq::Start::FromStart, T0)
    })
    .unwrap();
    let r = file(&db, "jkb", T0).unwrap();
    db.write_txn("t", move |c, m| decline(c, m, r.id, "not tonight", T0 + 1))
        .unwrap();
    let posted = db
        .read(|c| mq::tail(c, crate::notify::TOPIC, 100, T0 + 2))
        .unwrap();
    assert!(posted.is_empty(), "{posted:?}");
}

#[test]
fn the_operator_declines_a_pending_landing_and_nothing_runs_it_app_side() {
    let db = open();
    let r = file(&db, "jkb", T0).unwrap();
    let e = db
        .write_txn("t", move |c, m| {
            begin(c, m, r.id, None, None, "app", T0 + 1)
        })
        .unwrap_err();
    assert!(
        is_invalid(&e) && e.to_string().contains("land runner"),
        "{e}"
    );
    let e = db
        .write_txn("t", move |c, m| {
            refuse(c, m, r.id, RefuseReason::DirGone, T0 + 1)
        })
        .unwrap_err();
    assert!(is_invalid(&e), "{e}");
    let declined = db
        .write_txn("t", move |c, m| decline(c, m, r.id, "not tonight", T0 + 2))
        .unwrap();
    assert_eq!(declined.state, ExecState::Declined);
    // A declined landing is not claimed.
    assert!(is_stale(
        &db.write_txn("t", move |c, m| claim(c, m, r.id, "box#b1", T0 + 3))
            .unwrap_err()
    ));
}

#[test]
fn only_a_land_runner_reports_on_a_landing_and_never_on_a_run_request() {
    let db = open();
    let r = file(&db, "jkb", T0).unwrap();
    let due_ids = poll(&db, "box#b1", T0 + 1);
    assert_eq!(due_ids, [r.id]);
    let claimed = db
        .write_txn("t", move |c, m| claim(c, m, r.id, "box#b1", T0 + 1))
        .unwrap();
    assert_eq!(claimed.state, ExecState::Running);
    assert_eq!(claimed.runner.as_deref(), Some("land@box#b1"));
    // A second claim loses.
    assert!(is_stale(
        &db.write_txn("t", move |c, m| claim(c, m, r.id, "box#b2", T0 + 2))
            .unwrap_err()
    ));
    // The operator's runner name cannot report on it.
    let e = db
        .write_txn("t", move |c, m| output(c, m, r.id, "app", b"x", T0 + 2))
        .unwrap_err();
    assert!(is_stale(&e), "{e}");
    let e = db
        .write_txn("t", move |c, m| {
            finish(c, m, r.id, &done("app", b"", 0), T0 + 2)
        })
        .unwrap_err();
    assert!(is_stale(&e), "{e}");
    // Nor another land runner.
    let e = db
        .write_txn("t", move |c, m| {
            finish(c, m, r.id, &done("land@box#b2", b"", 0), T0 + 2)
        })
        .unwrap_err();
    assert!(is_stale(&e), "{e}");
    // Its own runner reports.
    db.write_txn("t", move |c, m| {
        output(c, m, r.id, "land@box#b1", b"x\n", T0 + 3)
    })
    .unwrap();
    db.write_txn("t", move |c, m| {
        finish(
            c,
            m,
            r.id,
            &done("land@box#b1", b"merge-queue: landed (exit 0)\n", 0),
            T0 + 4,
        )
    })
    .unwrap();
    // A land runner claims no run request, and begins none.
    let run = db
        .write_txn("t", |c, m| {
            crate::exec::request(
                c,
                m,
                &coordinator(),
                &crate::exec::Ask {
                    target: crate::exec::ExecTarget::Container,
                    dir: "/home/vscode/repos/jkb".to_owned(),
                    dir_side: crate::exec::ExecTarget::Container,
                    argv: vec!["true".to_owned()],
                    reason: String::new(),
                    pin: None,
                    timeout_ms: None,
                },
                T0 + 5,
            )
        })
        .unwrap()
        .row;
    assert!(is_invalid(
        &db.write_txn("t", move |c, m| claim(c, m, run.id, "box#b1", T0 + 6))
            .unwrap_err()
    ));
    assert!(is_stale(
        &db.write_txn("t", move |c, m| begin(
            c,
            m,
            run.id,
            None,
            None,
            "land@box#b1",
            T0 + 6
        ))
        .unwrap_err()
    ));
}

#[test]
fn a_run_request_may_not_name_the_landing_program() {
    let db = open();
    let e = db
        .write_txn("t", |c, m| {
            crate::exec::request(
                c,
                m,
                &coordinator(),
                &crate::exec::Ask {
                    target: crate::exec::ExecTarget::Container,
                    dir: "/home/vscode/repos/jkb".to_owned(),
                    dir_side: crate::exec::ExecTarget::Container,
                    argv: vec![format!("jkb-merge-queue@{}", script_blake3())],
                    reason: String::new(),
                    pin: None,
                    timeout_ms: None,
                },
                T0,
            )
        })
        .unwrap_err();
    assert!(is_invalid(&e), "{e}");
}

#[test]
fn a_landing_a_dead_runner_left_running_ends_interrupted_at_the_next_start() {
    let db = open();
    let a = file(&db, "jkb", T0).unwrap();
    let b = file(&db, "other", T0).unwrap();
    db.write_txn("t", move |c, m| claim(c, m, a.id, "box#boot1", T0 + 1))
        .unwrap();
    // Another container's landing is not this one's to end.
    db.write_txn("t", move |c, m| {
        claim(c, m, b.id, "elsewhere#boot1", T0 + 1)
    })
    .unwrap();
    let ended = db
        .write_txn("t", |c, m| recover(c, m, "box", T0 + 2))
        .unwrap();
    assert_eq!(ended, [a.id]);
    let a = row(&db, a.id);
    assert_eq!(
        (a.state, a.outcome, a.note.as_deref()),
        (
            ExecState::Finished,
            Some(Outcome::Interrupted),
            Some(RECOVERED)
        )
    );
    assert!(RECOVERED.contains("Read the staging branch before anything else"));
    assert_eq!(row(&db, b.id).state, ExecState::Running);
    assert!(is_invalid(
        &db.write_txn("t", |c, m| recover(c, m, "box#boot2", T0 + 3))
            .unwrap_err()
    ));
}

#[test]
fn the_result_is_recorded_on_the_row_and_changelogged() {
    let db = open();
    let r = file(&db, "jkb", T0).unwrap();
    let l = db
        .write_txn("t", move |c, m| {
            set_result(c, m, r.id, |l| {
                l.verdict = Some(Verdict::Landed);
                l.recorded = vec!["task:x".to_owned()];
            })
        })
        .unwrap();
    assert!(l.landed());
    assert_eq!(row(&db, r.id).land.unwrap().recorded, ["task:x"]);
}

#[test]
fn a_result_records_only_a_landing_that_moved_or_had_nothing_to_move() {
    let pre = "11".repeat(20);
    let post = "22".repeat(20);
    let landed = |moved: bool, post: &str| LandResult {
        verdict: Verdict::Landed,
        queue_exit: Some(0),
        pre: Some(pre.clone()),
        graft: Some(post.to_owned()),
        post: Some(post.to_owned()),
        moved,
        detail: "landed".to_owned(),
        check_run: None,
    };
    assert!(landed(true, &post).records());
    // Landed in the gate, but the staging branch did not move: nothing to record.
    assert!(!landed(false, &post).records());
    // The "no new content" landing moves nothing and still records.
    assert!(landed(false, &pre).records());
    // Every other verdict records nothing, whatever its tips.
    for v in [
        Verdict::Eject,
        Verdict::Stall,
        Verdict::Requeue,
        Verdict::Error,
        Verdict::Refused,
        Verdict::TimedOut,
        Verdict::Interrupted,
    ] {
        let mut r = landed(false, &pre);
        r.verdict = v;
        assert!(!r.records(), "{v:?}");
    }
}

#[test]
fn a_malformed_result_is_refused() {
    let ok = LandResult::bare(Verdict::Eject, Some(2), "gate failed");
    assert!(super::check_result(&ok).is_ok());
    let mut r = ok.clone();
    r.pre = Some("nope".to_owned());
    assert!(
        super::check_result(&r).is_err(),
        "a tip that is not a commit id"
    );
    let mut r = ok.clone();
    r.moved = true;
    assert!(
        super::check_result(&r).is_err(),
        "an eject that moved the staging branch"
    );
    let r = LandResult::bare(Verdict::Landed, Some(0), "landed");
    assert!(super::check_result(&r).is_err(), "a landing with no tips");
    let mut r = ok.clone();
    r.detail = "two\nlines".to_owned();
    assert!(
        super::check_result(&r).is_err(),
        "a detail with a control character"
    );
    let mut r = ok;
    r.detail = "x".repeat(super::MAX_DETAIL_BYTES + 1);
    assert!(super::check_result(&r).is_err(), "an overlong detail");
}

#[test]
fn a_row_written_before_the_rename_still_reads() {
    // `repo_dir` was `worktree`: a row of the earlier shape still deserializes.
    let old = serde_json::json!({
        "repo": "jkb", "branch": "b", "onto": "staging", "worktree": "/home/vscode/repos/jkb",
        "head": "ab".repeat(20), "tasks": [{ "uid": "task:x", "strategy": "autonomous" }],
        "script_blake3": script_blake3()
    });
    let l: Landing = serde_json::from_value(old).unwrap();
    assert_eq!(l.repo_dir, "/home/vscode/repos/jkb");
    assert_eq!(l.verdict, None);
}

#[test]
fn with_no_runner_ever_polled_a_landing_is_refused_and_nothing_is_written() {
    let db = Db::open_in_memory().unwrap();
    assert_eq!(db.read(|c| runner_alive(c, T0)).unwrap(), RunnerSeen::Never);
    let e = file(&db, "jkb", T0).unwrap_err();
    assert!(is_stale(&e), "{e:?}");
    let msg = e.to_string();
    assert!(msg.contains("no land runner has checked in ever"), "{msg}");
    assert!(msg.contains("scripts/merge-queue.sh"), "{msg}");
    assert_eq!(count(&db, "SELECT count(*) FROM exec_requests"), 0);
    assert_eq!(count(&db, "SELECT count(*) FROM exec_delivery"), 0);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM mq_topics WHERE name LIKE 'exec/%'"
        ),
        0
    );
}

#[test]
fn a_poll_keeps_a_landing_admitted_for_the_live_window_and_no_longer() {
    let db = Db::open_in_memory().unwrap();
    poll(&db, "box#b1", T0);
    let first = file(&db, "jkb", T0 + RUNNER_LIVE_MS).unwrap();
    let e = file(&db, "other", T0 + RUNNER_LIVE_MS + 1).unwrap_err();
    assert!(is_stale(&e), "{e:?}");
    let msg = e.to_string();
    assert!(msg.contains("since 90 s ago (boot box#b1)"), "{msg}");
    assert!(
        !msg.contains("another landing"),
        "the runner is named, not the holder: {msg}"
    );
    assert_eq!(row(&db, first.id).state, ExecState::Pending);
}

#[test]
fn a_running_landing_keeps_the_runner_alive_while_it_is_in_a_gate() {
    let db = Db::open_in_memory().unwrap();
    poll(&db, "box#b1", T0);
    let a = file(&db, "jkb", T0).unwrap();
    db.write_txn("t", move |c, m| claim(c, m, a.id, "box#b1", T0 + 1))
        .unwrap();
    // Twenty minutes into the gate: no poll since, and a landing for another repository queues.
    let later = T0 + 20 * 60 * 1000;
    assert_eq!(
        db.read(move |c| runner_alive(c, later)).unwrap(),
        RunnerSeen::Running(a.id)
    );
    file(&db, "other", later).unwrap();
}

#[test]
fn any_host_s_fresh_poll_counts() {
    let db = Db::open_in_memory().unwrap();
    poll(&db, "old#b1", T0);
    poll(&db, "new#b1", T0 + RUNNER_LIVE_MS);
    let now = T0 + RUNNER_LIVE_MS + 1;
    assert_eq!(
        db.read(move |c| runner_alive(c, now)).unwrap(),
        RunnerSeen::Polled {
            boot: "new#b1".to_owned(),
            at: T0 + RUNNER_LIVE_MS
        }
    );
    file(&db, "jkb", now).unwrap();
}

#[test]
fn a_poll_keeps_one_row_per_host_with_its_latest_boot() {
    let db = Db::open_in_memory().unwrap();
    poll(&db, "box#b1", T0);
    poll(&db, "box#b2", T0 + 5);
    poll(&db, "other#b1", T0 + 6);
    assert_eq!(count(&db, "SELECT count(*) FROM land_runner_polls"), 2);
    let (boot, at): (String, i64) = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT boot, seen_at FROM land_runner_polls WHERE host = 'box'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!((boot.as_str(), at), ("box#b2", T0 + 5));
    // Liveness, not content: the poll writes no changelog entry.
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM changelog WHERE entity_type = 'land_runner_polls'"
        ),
        0
    );
}

#[test]
fn a_poll_with_a_malformed_boot_is_refused() {
    let db = Db::open_in_memory().unwrap();
    for boot in ["box", "#b1", "box#", "", "box#b1\n"] {
        let b = boot.to_owned();
        let e = db
            .write_txn("t", move |c, m| due(c, m, &b, 10, T0))
            .unwrap_err();
        assert!(is_invalid(&e), "{boot:?}: {e:?}");
    }
    assert_eq!(count(&db, "SELECT count(*) FROM land_runner_polls"), 0);
}

// ---- The landing reads' plans -------------------------------------------------------------------

/// Every landing read that once scanned the request ledger (or walked an index of it row by row),
/// which now searches `idx_exec_requests_land_state` (exec migration V4).
fn land_reads() -> [(&'static str, &'static str); 4] {
    [
        ("the pending landings", super::PENDING_SQL),
        ("the running landing", super::RUNNING_SQL),
        ("the landings to recover", super::RECOVER_SQL),
        ("the Work floor's landings", crate::work_floor::LANDINGS_SQL),
    ]
}

/// The index the landing reads search, dropped to read them as they planned before it.
const DROP_LAND_INDEX: &str = "DROP INDEX idx_exec_requests_land_state;";

/// A plan line reading the request ledger row by row: a `SCAN` of it not through a covering index.
fn scans_the_ledger(line: &str) -> bool {
    (line == "SCAN exec_requests" || line.starts_with("SCAN exec_requests "))
        && !line.contains("COVERING INDEX")
}

/// **The plan pins** of the landing reads: each searches `idx_exec_requests_land_state` and none
/// scans the ledger; with the index dropped, each scans it (the pending poll the whole table, the
/// others an index of running or open rows, row by row), so the pins can fail.
#[test]
fn the_landing_reads_search_their_index_and_scan_without_it() {
    let db = Db::open_in_memory().unwrap();
    let (with, without) = db
        .read(|c| {
            let plan = |sql: &str| crate::tracer::plan_lines(c, sql).unwrap();
            let with: Vec<_> = land_reads()
                .into_iter()
                .map(|(what, sql)| (what, plan(sql)))
                .collect();
            c.execute_batch(DROP_LAND_INDEX)?;
            let without: Vec<_> = land_reads()
                .into_iter()
                .map(|(what, sql)| (what, plan(sql)))
                .collect();
            Ok((with, without))
        })
        .unwrap();
    for (what, plan) in &with {
        assert!(
            plan.iter()
                .any(|l| l.starts_with("SEARCH exec_requests USING")
                    && l.contains("idx_exec_requests_land_state (state=?)")),
            "{what} does not search idx_exec_requests_land_state: {plan:#?}"
        );
        assert!(
            !plan
                .iter()
                .any(|l| scans_the_ledger(l) || l.contains("TEMP B-TREE")),
            "{what} scans the ledger or sorts: {plan:#?}"
        );
    }
    for (what, plan) in &without {
        assert!(
            plan.iter().any(|l| scans_the_ledger(l)),
            "{what} does not scan without its index, so its pin proves nothing: {plan:#?}"
        );
    }
}

/// A store of mixed run requests and landings, every state of each, landings on runners of two
/// hosts and run requests on runners named like a land runner, written as rows (no op makes most
/// of these mixes at will). Ids interleave the kinds, so an order or a limit that strays shows.
fn mixed_landings() -> Db {
    let db = Db::open_in_memory().unwrap();
    db.read(|c| {
        let states = [
            "pending", "running", "finished", "declined", "refused", "expired",
        ];
        for n in 1..=72_i64 {
            let state = states[usize::try_from(n % 6).unwrap()];
            let land = n % 4 != 0;
            let started = matches!(state, "running" | "finished").then_some(T0 + n);
            let runner = started.map(|_| {
                format!("{}{}#b{}", super::RUNNER_PREFIX, ["a", "b"][usize::try_from(n / 6 % 2).unwrap()], n % 4)
            });
            let ended = matches!(state, "finished" | "refused" | "declined" | "expired")
                .then_some(T0 + 2 * n);
            let outcome = (state == "finished").then_some("exited");
            let exit = (state == "finished").then_some(0);
            let refuse = (state == "refused").then_some("tree_changed");
            // One open landing per repository: every landing gets its own.
            let body = land.then(|| {
                serde_json::json!({
                    "repo": format!("repo-{n}"),
                    "branch": "swarm-task/x",
                    "onto": "staging",
                    "tasks": [{"uid": format!("task:{n}"), "strategy": "autonomous"}],
                })
                .to_string()
            });
            c.execute(
                "INSERT INTO exec_requests (id, created_at, expires_at, session, role, target, dir, \
                     dir_side, argv, reason, timeout_ms, state, refuse_reason, runner, started_at, \
                     ended_at, exit_status, outcome, kind, land) \
                 VALUES (?1, ?2, ?2 + 1, 's1', 'coordinator', 'container', '/w', 'container', \
                         json_array(?1), 'r', 60000, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                rusqlite::params![
                    n,
                    T0 + n,
                    state,
                    refuse,
                    runner,
                    started,
                    ended,
                    exit,
                    outcome,
                    if land { "land" } else { "run" },
                    body
                ],
            )?;
        }
        Ok(())
    })
    .unwrap();
    db
}

/// Every landing read on `c`, under each of its parameters, as text: the Work floor's sorted, as it
/// names no order (its rows go into a map by task).
fn read_landings(c: &rusqlite::Connection) -> Vec<(String, Vec<String>)> {
    use rusqlite::types::Value;
    let mut out = Vec::new();
    for (what, sql) in land_reads() {
        let params: Vec<Vec<Value>> = match sql {
            s if s == super::PENDING_SQL => [1, 3, 100].map(|l| vec![Value::Integer(l)]).to_vec(),
            s if s == super::RECOVER_SQL => ["a", "b", "c"]
                .map(|h| vec![Value::Text(format!("{}{h}#", super::RUNNER_PREFIX))])
                .to_vec(),
            _ => vec![vec![]],
        };
        for p in params {
            let rows: Vec<String> = c
                .prepare(sql)
                .unwrap()
                .query_map(rusqlite::params_from_iter(p.clone()), |r| {
                    let v: Value = r.get(0)?;
                    Ok(format!("{v:?}"))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let mut rows: Vec<String> = rows;
            if sql == crate::work_floor::LANDINGS_SQL {
                rows.sort();
            }
            out.push((format!("{what} {p:?}"), rows));
        }
    }
    out
}

/// **The landing reads answer as they did before their index**: on a store of mixed rows, under
/// each limit and host, each reads exactly the rows, in the order, it read without
/// `idx_exec_requests_land_state`.
#[test]
fn the_landing_reads_answer_as_before_their_index_on_mixed_rows() {
    let db = mixed_landings();
    let with = db.read(|c| Ok(read_landings(c))).unwrap();
    // The reference reads scan, by design: the suite audit allows this label's scans.
    let (before, _) = crate::activity::labelled(crate::plan_audit::suite::TABLE_DUMP, || {
        db.read(|c| {
            c.execute_batch(DROP_LAND_INDEX)?;
            Ok(read_landings(c))
        })
        .unwrap()
    });
    assert_eq!(with, before);
    for (what, rows) in &with {
        if !what.contains(&format!("{}c#", super::RUNNER_PREFIX)) {
            assert!(
                !rows.is_empty(),
                "{what} reads nothing, so it proves nothing"
            );
        }
    }
}
